//! Adaptive element relocation for selector-driven extraction —
//! the self-healing half of `web_scrape`'s `extract` argument.
//!
//! Mechanism re-implemented in Rust from Scrapling's adaptive
//! parser design (Scrapling by Karim Shoair, BSD 3-Clause — see
//! `LICENSE` in https://github.com/D4Vinci/Scrapling; this module
//! implements the same mechanism, it does not copy the Python
//! code): when a selector matches an element, a multi-signal
//! *fingerprint* of that element is stored — tag, attributes, text,
//! the tag path from the document root, parent name/attributes/
//! text, and sibling tags. When a later scrape of the same site
//! finds the selector matching nothing (the site renamed classes,
//! added a wrapper, reordered siblings), every element of the new
//! page is scored against the stored fingerprint and the best
//! candidate at or above a similarity floor is used instead, with
//! the relocation disclosed in the result. The stored fingerprint
//! is then updated to the relocated element, so the memory tracks
//! the site's current markup.
//!
//! Deliberate deviations from the reference design, all in the
//! direction of *fewer* false positives:
//! - A candidate whose tag differs from the stored tag is never
//!   eligible, however similar everything else looks.
//! - When the stored element had text, a candidate whose text is
//!   nearly unrelated (ratio below [`TEXT_GATE`]) is never
//!   eligible — same-shaped boilerplate must not inherit a field.
//! - The acceptance floor defaults to [`DEFAULT_FLOOR`] (55%),
//!   above the reference's 40%: these scores feed a tool result
//!   an agent will quote, so a miss must be an honest miss.
//! - The element text signal uses the element's whole subtree
//!   text (capped), not only its direct text: Boom's extraction
//!   targets are often small containers (`<div class="price">`
//!   wrapping a `<span>`), whose direct text is empty. The
//!   parent's text signal stays direct-text, as in the reference.
//! - The similarity ratio is the difflib gestalt ratio (as the
//!   reference uses via `SequenceMatcher`), re-implemented here
//!   without CPython's `autojunk` heuristic; on sequences longer
//!   than ~200 elements the ratios can differ marginally.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::scrape::{attr, collapse_ws, text_content, Node};

/// Acceptance floor for relocation, in percent. Measured against
/// the mutation fixtures in `adaptive_tests`: a class-rename +
/// wrapper-insertion + sibling-reorder redesign scores ~65-70%
/// for a leaf field element, while unrelated same-tag elements
/// stay far below (and are usually excluded by the hard gates
/// before the floor is even consulted).
pub(crate) const DEFAULT_FLOOR: f64 = 55.0;

/// Minimum text similarity for a candidate when the stored
/// element had text. Below this the candidate is a different
/// piece of content wearing similar markup.
pub(crate) const TEXT_GATE: f64 = 0.35;

/// How much subtree text a fingerprint keeps for comparison.
const TEXT_CAP: usize = 240;

/// Attributes compared individually (on top of the whole-dict
/// comparison), as in the reference design: these carry identity
/// even through full structural change.
const KEY_ATTRS: [&str; 4] = ["class", "id", "href", "src"];

// ---------------------------------------------------------------------------
// Located elements: a tree walk carrying structural context
// ---------------------------------------------------------------------------

/// One element plus the context relocation needs: its ancestor
/// chain (top element first, `#root` excluded) and its parent
/// node (`#root` for top-level elements).
pub(crate) struct Located<'a> {
    pub node: &'a Node,
    pub ancestors: Vec<&'a Node>,
    pub parent_node: Option<&'a Node>,
}

impl Located<'_> {
    fn tag(&self) -> &str {
        match self.node {
            Node::Elem { tag, .. } => tag,
            Node::Text(_) => "",
        }
    }

    /// Tag path from the document's top element down to this one.
    fn path(&self) -> Vec<String> {
        let mut p: Vec<String> = self
            .ancestors
            .iter()
            .map(|n| match n {
                Node::Elem { tag, .. } => tag.clone(),
                Node::Text(_) => String::new(),
            })
            .collect();
        p.push(self.tag().to_string());
        p
    }
}

fn elem_children(node: &Node) -> Vec<&Node> {
    match node {
        Node::Elem { children, .. } => children
            .iter()
            .filter(|c| matches!(c, Node::Elem { .. }))
            .collect(),
        Node::Text(_) => Vec::new(),
    }
}

/// Walk the whole tree in document order, collecting every element
/// with its structural context.
pub(crate) fn locate_all<'a>(root: &'a Node) -> Vec<Located<'a>> {
    fn walk<'a>(
        node: &'a Node,
        ancestors: &mut Vec<&'a Node>,
        parent_node: Option<&'a Node>,
        out: &mut Vec<Located<'a>>,
    ) {
        for child in elem_children(node) {
            out.push(Located {
                node: child,
                ancestors: ancestors.clone(),
                parent_node,
            });
            ancestors.push(child);
            walk(child, ancestors, Some(child), out);
            ancestors.pop();
        }
    }
    let mut out = Vec::new();
    walk(root, &mut Vec::new(), Some(root), &mut out);
    out
}

// ---------------------------------------------------------------------------
// Fingerprints
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct AttrSet(pub Vec<(String, String)>);

impl AttrSet {
    fn get(&self, name: &str) -> Option<&str> {
        attr(&self.0, name)
    }
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct ParentPrint {
    pub tag: String,
    pub attributes: AttrSet,
    /// The parent's own (direct) text, collapsed — not its whole
    /// subtree, which would describe the page, not the parent.
    pub text: String,
}

/// The stored identity of one element: everything relocation is
/// allowed to remember about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Fingerprint {
    pub tag: String,
    pub attributes: AttrSet,
    /// Collapsed subtree text, capped at [`TEXT_CAP`] chars.
    pub text: String,
    pub path: Vec<String>,
    pub parent: Option<ParentPrint>,
    pub siblings: Vec<String>,
    /// Stored (as in the reference) but deliberately not scored:
    /// children churn when a site inserts an ad or a badge.
    pub children: Vec<String>,
}

/// Attributes as a fingerprint stores them: values trimmed,
/// empties dropped, sorted by name so dict comparisons are
/// deterministic.
fn cleaned_attrs(attrs: &[(String, String)]) -> AttrSet {
    let mut out: Vec<(String, String)> = attrs
        .iter()
        .map(|(k, v)| (k.clone(), v.trim().to_string()))
        .filter(|(_, v)| !v.is_empty())
        .collect();
    out.sort();
    out.dedup();
    AttrSet(out)
}

/// Direct text of an element: its own text-node children only.
fn direct_text(node: &Node) -> String {
    match node {
        Node::Elem { children, .. } => {
            let raw: String = children
                .iter()
                .filter_map(|c| match c {
                    Node::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(" ");
            collapse_ws(&raw)
        }
        Node::Text(_) => String::new(),
    }
}

/// Subtree text, collapsed and capped (early exit once the cap is
/// reached — this runs per candidate during a relocation scan).
fn subtree_text_capped(node: &Node, cap: usize) -> String {
    fn collect(node: &Node, buf: &mut String, cap: usize) {
        if buf.chars().count() >= cap {
            return;
        }
        match node {
            Node::Text(t) => {
                buf.push_str(t);
                buf.push(' ');
            }
            Node::Elem { children, .. } => {
                for c in children {
                    collect(c, buf, cap);
                }
            }
        }
    }
    let mut buf = String::new();
    collect(node, &mut buf, cap);
    let collapsed = collapse_ws(&buf);
    collapsed.chars().take(cap).collect()
}

/// Capture the fingerprint of a located element.
pub(crate) fn capture(loc: &Located) -> Fingerprint {
    let attrs = match loc.node {
        Node::Elem { attrs, .. } => attrs,
        Node::Text(_) => return Fingerprint {
            tag: String::new(),
            attributes: AttrSet(Vec::new()),
            text: String::new(),
            path: Vec::new(),
            parent: None,
            siblings: Vec::new(),
            children: Vec::new(),
        },
    };
    let parent = loc.ancestors.last().map(|p| {
        let pattrs = match p {
            Node::Elem { attrs, .. } => attrs,
            Node::Text(_) => &[][..],
        };
        ParentPrint {
            tag: match p {
                Node::Elem { tag, .. } => tag.clone(),
                Node::Text(_) => String::new(),
            },
            attributes: cleaned_attrs(pattrs),
            text: direct_text(p),
        }
    });
    let siblings: Vec<String> = match loc.parent_node {
        Some(p) => {
            let mut out = Vec::new();
            for c in elem_children(p) {
                if !std::ptr::eq(c, loc.node) {
                    out.push(match c {
                        Node::Elem { tag, .. } => tag.clone(),
                        Node::Text(_) => String::new(),
                    });
                }
            }
            out
        }
        None => Vec::new(),
    };
    Fingerprint {
        tag: loc.tag().to_string(),
        attributes: cleaned_attrs(attrs),
        text: subtree_text_capped(loc.node, TEXT_CAP),
        path: loc.path(),
        parent,
        siblings,
        children: elem_children(loc.node)
            .iter()
            .map(|c| match c {
                Node::Elem { tag, .. } => tag.clone(),
                Node::Text(_) => String::new(),
            })
            .collect(),
    }
}

// ---------------------------------------------------------------------------
// Similarity — the difflib gestalt ratio + the reference scoring
// ---------------------------------------------------------------------------

/// Longest contiguous matching block of `a[a_lo..a_hi]` and
/// `b[b_lo..b_hi]`, computed with difflib's `b2j` method. Ties go
/// to the earliest block in `a`, then earliest in `b` (difflib's
/// tie-breaking). Returns (a_start, b_start, size).
fn longest_match<T: Eq + std::hash::Hash + Clone>(
    a: &[T],
    b: &[T],
    a_lo: usize,
    a_hi: usize,
    b_lo: usize,
    b_hi: usize,
    b2j: &HashMap<T, Vec<usize>>,
) -> (usize, usize, usize) {
    let (mut best_i, mut best_j, mut best_size) = (a_lo, b_lo, 0usize);
    let mut j2len: HashMap<usize, usize> = HashMap::new();
    for i in a_lo..a_hi {
        let mut new_j2len: HashMap<usize, usize> = HashMap::new();
        if let Some(js) = b2j.get(&a[i]) {
            for &j in js {
                if j < b_lo {
                    continue;
                }
                if j >= b_hi {
                    break;
                }
                let k = if j > 0 { j2len.get(&(j - 1)).copied().unwrap_or(0) } else { 0 } + 1;
                new_j2len.insert(j, k);
                if k > best_size {
                    best_i = i + 1 - k;
                    best_j = j + 1 - k;
                    best_size = k;
                }
            }
        }
        j2len = new_j2len;
    }
    (best_i, best_j, best_size)
}

/// difflib's `SequenceMatcher.ratio()`: `2 * matches / total`,
/// where matches come from recursively taking longest contiguous
/// matching blocks. Two empty sequences score 1.0.
pub(crate) fn seq_ratio<T: Eq + std::hash::Hash + Clone>(a: &[T], b: &[T]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let mut b2j: HashMap<T, Vec<usize>> = HashMap::new();
    for (j, item) in b.iter().enumerate() {
        b2j.entry(item.clone()).or_default().push(j);
    }
    let mut matches = 0usize;
    let mut queue = vec![(0usize, a.len(), 0usize, b.len())];
    while let Some((a_lo, a_hi, b_lo, b_hi)) = queue.pop() {
        let (i, j, size) = longest_match(a, b, a_lo, a_hi, b_lo, b_hi, &b2j);
        if size > 0 {
            matches += size;
            if a_lo < i && b_lo < j {
                queue.push((a_lo, i, b_lo, j));
            }
            if i + size < a_hi && j + size < b_hi {
                queue.push((i + size, a_hi, j + size, b_hi));
            }
        }
    }
    2.0 * matches as f64 / (a.len() + b.len()) as f64
}

/// Gestalt ratio over the characters of two strings.
pub(crate) fn str_ratio(a: &str, b: &str) -> f64 {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    seq_ratio(&av, &bv)
}

/// Attribute-set similarity: half for the key sequences matching,
/// half for the value sequences (the reference's `dict_diff`).
fn dict_diff(a: &AttrSet, b: &AttrSet) -> f64 {
    let a_keys: Vec<String> = a.0.iter().map(|(k, _)| k.clone()).collect();
    let b_keys: Vec<String> = b.0.iter().map(|(k, _)| k.clone()).collect();
    let a_vals: Vec<String> = a.0.iter().map(|(_, v)| v.clone()).collect();
    let b_vals: Vec<String> = b.0.iter().map(|(_, v)| v.clone()).collect();
    0.5 * seq_ratio(&a_keys, &b_keys) + 0.5 * seq_ratio(&a_vals, &b_vals)
}

/// How similar a candidate fingerprint is to the stored one, as a
/// percentage: the unweighted mean of the per-signal ratios —
/// tag equality, text ratio (when the original had text), the
/// attribute dict comparison (a full check even when both are
/// empty), individual ratios for class/id/href/src (when the
/// original had them), tag-path ratio, parent name / attributes /
/// text (when both have parents), and sibling-tag ratio (when
/// the original had siblings).
pub(crate) fn similarity(orig: &Fingerprint, cand: &Fingerprint) -> f64 {
    let mut score = 0.0f64;
    let mut checks = 0u32;

    score += if orig.tag == cand.tag { 1.0 } else { 0.0 };
    checks += 1;

    if !orig.text.is_empty() {
        score += str_ratio(&orig.text, &cand.text);
        checks += 1;
    }

    score += dict_diff(&orig.attributes, &cand.attributes);
    checks += 1;

    for name in KEY_ATTRS {
        if let Some(v) = orig.attributes.get(name) {
            score += str_ratio(v, cand.attributes.get(name).unwrap_or(""));
            checks += 1;
        }
    }

    score += seq_ratio(&orig.path, &cand.path);
    checks += 1;

    if let (Some(op), Some(cp)) = (&orig.parent, &cand.parent) {
        score += str_ratio(&op.tag, &cp.tag);
        checks += 1;
        score += dict_diff(&op.attributes, &cp.attributes);
        checks += 1;
        if !op.text.is_empty() {
            score += str_ratio(&op.text, &cp.text);
            checks += 1;
        }
    }

    if !orig.siblings.is_empty() {
        score += seq_ratio(&orig.siblings, &cand.siblings);
        checks += 1;
    }

    (score / checks as f64) * 100.0
}

/// Find the element in `located` that best matches the stored
/// fingerprint, applying the hard gates (same tag; text must not
/// be unrelated when the original had text) before the floor.
/// Returns the element and its score, or None when nothing
/// eligible reaches `floor`.
pub(crate) fn relocate<'a>(
    located: &[Located<'a>],
    orig: &Fingerprint,
    floor: f64,
) -> Option<(usize, f64)> {
    let mut best: Option<(usize, f64)> = None;
    for (idx, loc) in located.iter().enumerate() {
        if loc.tag() != orig.tag {
            continue;
        }
        let cand = capture(loc);
        if !orig.text.is_empty() && str_ratio(&orig.text, &cand.text) < TEXT_GATE {
            continue;
        }
        let score = similarity(orig, &cand);
        if score >= floor && best.map(|(_, s)| score > s).unwrap_or(true) {
            best = Some((idx, score));
        }
    }
    best
}

// ---------------------------------------------------------------------------
// CSS-lite selector engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Combinator {
    Descendant,
    Child,
}

#[derive(Debug, Clone, PartialEq)]
struct Compound {
    tag: Option<String>,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, Option<String>)>,
    nth_of_type: Option<usize>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Selector {
    /// Compounds left-to-right with the combinator joining each
    /// compound to its predecessor (None for the first).
    parts: Vec<(Option<Combinator>, Compound)>,
}

/// Parse a CSS-lite selector: compounds of `tag`, `#id`, `.class`,
/// `[attr]`, `[attr="value"]`, `:nth-of-type(n)` (and `*`), joined
/// by descendant (space) and child (`>`) combinators. Anything
/// richer (sibling combinators, other pseudo-classes) is an error
/// the caller can report, never a silent mis-parse.
pub(crate) fn parse_selector(src: &str) -> Result<Selector, String> {
    let src = src.trim();
    if src.is_empty() {
        return Err("empty selector".to_string());
    }
    // Tokenize into compound strings and combinators, respecting
    // brackets and quotes.
    let mut tokens: Vec<(Option<Combinator>, String)> = Vec::new();
    let mut cur = String::new();
    let mut pending: Option<Combinator> = None;
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut chars = src.chars().peekable();
    let flush = |cur: &mut String,
                 pending: &mut Option<Combinator>,
                 tokens: &mut Vec<(Option<Combinator>, String)>|
     -> Result<(), String> {
        let c = cur.trim().to_string();
        if c.is_empty() {
            return Err(format!("malformed selector '{src}': empty compound"));
        }
        tokens.push((pending.take(), c));
        cur.clear();
        Ok(())
    };
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            None if c == '[' => {
                depth += 1;
                cur.push(c);
            }
            None if c == ']' => {
                depth -= 1;
                if depth < 0 {
                    return Err(format!("malformed selector '{src}': unbalanced ']'"));
                }
                cur.push(c);
            }
            None if depth == 0 && c == '>' => {
                if !cur.trim().is_empty() {
                    flush(&mut cur, &mut pending, &mut tokens)?;
                } else if pending == Some(Combinator::Descendant) {
                    // "a > b": the whitespace before '>' already
                    // armed a descendant combinator; '>' replaces it.
                } else if tokens.is_empty() || pending.is_some() {
                    return Err(format!("malformed selector '{src}': dangling '>'"));
                }
                pending = Some(Combinator::Child);
            }
            None if depth == 0 && c.is_whitespace() => {
                if !cur.trim().is_empty() {
                    flush(&mut cur, &mut pending, &mut tokens)?;
                    pending = Some(Combinator::Descendant);
                }
            }
            None => cur.push(c),
        }
    }
    if quote.is_some() || depth != 0 {
        return Err(format!("malformed selector '{src}': unterminated quote or bracket"));
    }
    if !cur.trim().is_empty() {
        flush(&mut cur, &mut pending, &mut tokens)?;
    } else if pending.is_some() {
        return Err(format!("malformed selector '{src}': trailing combinator"));
    }
    if tokens.is_empty() {
        return Err(format!("malformed selector '{src}'"));
    }
    let mut parts = Vec::new();
    for (comb, text) in tokens {
        parts.push((comb, parse_compound(&text, src)?));
    }
    Ok(Selector { parts })
}

fn parse_compound(text: &str, whole: &str) -> Result<Compound, String> {
    let err = |m: &str| format!("malformed selector '{whole}': {m}");
    let mut out = Compound {
        tag: None,
        id: None,
        classes: Vec::new(),
        attrs: Vec::new(),
        nth_of_type: None,
    };
    let b = text.as_bytes();
    let mut i = 0usize;
    let mut universal = false;
    // Optional leading tag name or '*'.
    if i < b.len() && (b[i].is_ascii_alphabetic() || b[i] == b'*') {
        let start = i;
        while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'_' | b'*')) {
            i += 1;
        }
        let t = &text[start..i];
        if t == "*" {
            universal = true;
        } else {
            out.tag = Some(t.to_lowercase());
        }
    }
    while i < b.len() {
        match b[i] {
            b'#' => {
                i += 1;
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'_')) {
                    i += 1;
                }
                if start == i {
                    return Err(err("empty #id"));
                }
                out.id = Some(text[start..i].to_string());
            }
            b'.' => {
                i += 1;
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'-' | b'_')) {
                    i += 1;
                }
                if start == i {
                    return Err(err("empty .class"));
                }
                out.classes.push(text[start..i].to_string());
            }
            b'[' => {
                let close = text[i..]
                    .find(']')
                    .map(|p| i + p)
                    .ok_or_else(|| err("unterminated [attr]"))?;
                let inner = text[i + 1..close].trim();
                if let Some(eq) = inner.find('=') {
                    let name = inner[..eq].trim().to_lowercase();
                    let mut val = inner[eq + 1..].trim();
                    if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
                        || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
                    {
                        val = &val[1..val.len() - 1];
                    }
                    if name.is_empty() {
                        return Err(err("empty attribute name"));
                    }
                    out.attrs.push((name, Some(val.to_string())));
                } else {
                    if inner.is_empty() {
                        return Err(err("empty [attr]"));
                    }
                    out.attrs.push((inner.to_lowercase(), None));
                }
                i = close + 1;
            }
            b':' => {
                let rest = &text[i..];
                let inner = rest
                    .strip_prefix(":nth-of-type(")
                    .and_then(|r| r.strip_suffix(')'))
                    .ok_or_else(|| {
                        err("only :nth-of-type(n) pseudo-class is supported")
                    })?;
                out.nth_of_type = Some(
                    inner
                        .trim()
                        .parse::<usize>()
                        .map_err(|_| err(":nth-of-type needs a positive integer"))?,
                );
                i = text.len();
            }
            _ => return Err(err(&format!("unexpected character '{}'", b[i] as char))),
        }
    }
    if !universal
        && out.tag.is_none()
        && out.id.is_none()
        && out.classes.is_empty()
        && out.attrs.is_empty()
        && out.nth_of_type.is_none()
    {
        return Err(err("empty compound"));
    }
    Ok(out)
}

/// 1-based position of `node` among its parent's element children
/// with the same tag (for `:nth-of-type`).
fn nth_of_type(loc: &Located) -> Option<usize> {
    let parent = loc.parent_node?;
    let tag = loc.tag();
    let mut pos = 0usize;
    for c in elem_children(parent) {
        if let Node::Elem { tag: t, .. } = c {
            if t == tag {
                pos += 1;
            }
        }
        if std::ptr::eq(c, loc.node) {
            return Some(pos);
        }
    }
    None
}

fn compound_matches(comp: &Compound, loc: &Located) -> bool {
    let (tag, attrs) = match loc.node {
        Node::Elem { tag, attrs, .. } => (tag, attrs),
        Node::Text(_) => return false,
    };
    if let Some(t) = &comp.tag {
        if t != tag {
            return false;
        }
    }
    if let Some(id) = &comp.id {
        if attr(attrs, "id") != Some(id.as_str()) {
            return false;
        }
    }
    for class in &comp.classes {
        let has = attr(attrs, "class")
            .map(|c| c.split_whitespace().any(|x| x == class))
            .unwrap_or(false);
        if !has {
            return false;
        }
    }
    for (name, want) in &comp.attrs {
        match attr(attrs, name) {
            None => return false,
            Some(v) => {
                if let Some(w) = want {
                    if v != w {
                        return false;
                    }
                }
            }
        }
    }
    if let Some(n) = comp.nth_of_type {
        if nth_of_type(loc) != Some(n) {
            return false;
        }
    }
    true
}

/// Does the full selector match this element? The element itself
/// must match the last compound; ancestors are then consumed
/// right-to-left per the combinators. An ancestor at chain index
/// `k` is matched as a `Located` whose own ancestors are the
/// chain prefix above it.
fn selector_matches(sel: &Selector, loc: &Located, root: &Node) -> bool {
    fn matches_at(
        parts: &[(Option<Combinator>, Compound)],
        pi: usize,
        chain: &[&Node],
        pos: usize,
        root: &Node,
    ) -> bool {
        let here = Located {
            node: chain[pos],
            ancestors: chain[..pos].to_vec(),
            parent_node: if pos == 0 {
                Some(root)
            } else {
                Some(chain[pos - 1])
            },
        };
        if !compound_matches(&parts[pi].1, &here) {
            return false;
        }
        if pi == 0 {
            return true;
        }
        match parts[pi].0 {
            Some(Combinator::Child) => {
                pos > 0 && matches_at(parts, pi - 1, chain, pos - 1, root)
            }
            Some(Combinator::Descendant) => (0..pos)
                .rev()
                .any(|k| matches_at(parts, pi - 1, chain, k, root)),
            None => false,
        }
    }
    let mut chain: Vec<&Node> = loc.ancestors.clone();
    chain.push(loc.node);
    matches_at(&sel.parts, sel.parts.len() - 1, &chain, chain.len() - 1, root)
}

/// All elements matching `sel`, in document order.
pub(crate) fn find_all<'a>(root: &'a Node, located: &[Located<'a>], sel: &Selector) -> Vec<usize> {
    located
        .iter()
        .enumerate()
        .filter(|(_, loc)| selector_matches(sel, loc, root))
        .map(|(i, _)| i)
        .collect()
}

/// Generate a robust selector for an element, the reference's
/// way: anchor at the nearest ancestor-or-self with an `id`
/// (`#id > ...`), otherwise the full tag chain; a level carries
/// `:nth-of-type(n)` only when its parent has more than one child
/// with that tag. Classes are deliberately NOT used — they are
/// what churns.
pub(crate) fn generate_selector(loc: &Located) -> String {
    fn part(loc: &Located) -> String {
        let tag = loc.tag();
        if let Some(parent) = loc.parent_node {
            let same_tag = elem_children(parent)
                .iter()
                .filter(|c| matches!(c, Node::Elem { tag: t, .. } if t == tag))
                .count();
            if same_tag > 1 {
                if let Some(n) = nth_of_type(loc) {
                    return format!("{tag}:nth-of-type({n})");
                }
            }
        }
        tag.to_string()
    }
    // Chain from the top element down to this one, as Located
    // views (for nth-of-type at each level).
    let mut levels: Vec<Located> = Vec::new();
    for (k, anc) in loc.ancestors.iter().enumerate() {
        levels.push(Located {
            node: anc,
            ancestors: loc.ancestors[..k].to_vec(),
            // The top level's parent is #root, which the chain
            // doesn't carry (unless `loc` IS the top element, in
            // which case its parent_node points at #root and
            // nth-of-type still works). Unknown parent → the
            // level renders as a bare tag.
            parent_node: if k == 0 {
                if loc.ancestors.is_empty() {
                    loc.parent_node
                } else {
                    None
                }
            } else {
                Some(loc.ancestors[k - 1])
            },
        });
    }
    levels.push(Located {
        node: loc.node,
        ancestors: loc.ancestors.clone(),
        parent_node: loc.parent_node,
    });
    // Nearest id anchor, walking from the element upward.
    let mut anchor: Option<usize> = None;
    for (i, lvl) in levels.iter().enumerate().rev() {
        if let Node::Elem { attrs, .. } = lvl.node {
            if attr(attrs, "id").is_some() {
                anchor = Some(i);
                break;
            }
        }
    }
    match anchor {
        Some(a) => {
            let id = match levels[a].node {
                Node::Elem { attrs, .. } => attr(attrs, "id").unwrap_or_default(),
                Node::Text(_) => "",
            };
            let mut out = format!("#{id}");
            for lvl in &levels[a + 1..] {
                out.push_str(" > ");
                out.push_str(&part(lvl));
            }
            out
        }
        None => levels
            .iter()
            .map(|lvl| part(lvl))
            .collect::<Vec<_>>()
            .join(" > "),
    }
}

// ---------------------------------------------------------------------------
// Fingerprint store
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StoredPrint {
    /// The selector the user asked for (the store key's other
    /// half is the field name) — kept for disclosure/debugging;
    /// relocation always keys on the stored fingerprint.
    pub selector: String,
    pub print: Fingerprint,
    pub updated_at: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct FingerprintStore {
    entries: HashMap<String, StoredPrint>,
}

fn store_key(origin: &str, field: &str) -> String {
    format!("{origin}\n{field}")
}

impl FingerprintStore {
    /// Load the store at `path`; a missing or corrupt file is an
    /// empty store (the memory is a cache, never a hard failure).
    pub(crate) fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub(crate) fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, body).map_err(|e| e.to_string())
    }

    pub(crate) fn get(&self, origin: &str, field: &str) -> Option<&StoredPrint> {
        self.entries.get(&store_key(origin, field))
    }

    pub(crate) fn put(&mut self, origin: &str, field: &str, stored: StoredPrint) {
        self.entries.insert(store_key(origin, field), stored);
    }
}

/// Serializes load→extract→save cycles on a fingerprint store
/// file (store-race audit V4). Same-turn parallel `web_scrape`
/// calls with `extract` — and subagent children sharing the parent
/// bot's workspace — each loaded the same snapshot, learned their
/// own fingerprints into it, and the last save silently dropped
/// the others' learned entries. The whole cycle runs under this
/// guard in [`extract_fields_persisting`], the one composition
/// production uses.
static STORE_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn store_write_lock() -> std::sync::MutexGuard<'static, ()> {
    STORE_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// The production extraction cycle, serialized: load the store at
/// `store_path` (when a workspace is active), extract (learning
/// new fingerprints), and persist when anything was learned.
/// Returns the extracted fields plus the save error, if any —
/// a failed save never fails the extraction itself (the caller
/// discloses it, exactly as the unlocked composition did).
pub(crate) fn extract_fields_persisting(
    root: &Node,
    origin: &str,
    spec: &ExtractSpec,
    store_path: Option<&Path>,
    now_secs: u64,
) -> (Value, Option<String>) {
    let _guard = store_path.map(|_| store_write_lock());
    let mut store = store_path.map(FingerprintStore::load);
    let (fields, dirty) = extract_fields(root, origin, spec, store.as_mut(), now_secs);
    let mut save_error = None;
    if dirty {
        if let (Some(s), Some(p)) = (&store, store_path) {
            if let Err(e) = s.save(p) {
                save_error = Some(e);
            }
        }
    }
    (fields, save_error)
}

// ---------------------------------------------------------------------------
// The extraction driver
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FieldSpec {
    pub selector: String,
    pub attribute: Option<String>,
    pub multiple: bool,
}

pub(crate) type ExtractSpec = Vec<(String, FieldSpec)>;

/// Parse and validate the `extract` argument of `web_scrape`:
/// an object mapping field names to either a selector string or
/// `{selector, attribute?, multiple?}`. Selector syntax is
/// validated here so a bad spec fails before any fetch.
pub(crate) fn parse_extract_arg(v: &Value) -> Result<ExtractSpec, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "`extract` must be an object mapping field names to selectors".to_string())?;
    if obj.is_empty() {
        return Err("`extract` must name at least one field".to_string());
    }
    if obj.len() > 20 {
        return Err("`extract` supports at most 20 fields".to_string());
    }
    let mut out = Vec::new();
    for (field, spec) in obj {
        if field.trim().is_empty() {
            return Err("`extract` field names must not be empty".to_string());
        }
        let fs = match spec {
            Value::String(s) => FieldSpec {
                selector: s.clone(),
                attribute: None,
                multiple: false,
            },
            Value::Object(o) => {
                let selector = o
                    .get("selector")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("extract field '{field}': `selector` (string) is required"))?
                    .to_string();
                let attribute = o
                    .get("attribute")
                    .and_then(Value::as_str)
                    .map(|s| s.to_lowercase());
                let multiple = o
                    .get("multiple")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                FieldSpec {
                    selector,
                    attribute,
                    multiple,
                }
            }
            _ => {
                return Err(format!(
                    "extract field '{field}': value must be a selector string or an object with `selector`"
                ))
            }
        };
        parse_selector(&fs.selector)
            .map_err(|e| format!("extract field '{field}': {e}"))?;
        out.push((field.clone(), fs));
    }
    Ok(out)
}

fn field_value(loc: &Located, attribute: &Option<String>) -> Option<String> {
    match (loc.node, attribute) {
        (Node::Elem { attrs, .. }, Some(name)) => attr(attrs, name).map(|v| v.to_string()),
        (_, Some(_)) => None,
        _ => Some(collapse_ws(&text_content(loc.node))),
    }
}

/// Run one `extract` spec over a parsed page. For each field:
/// evaluate the selector; on a hit, take the value and (re)store
/// the element's fingerprint; on a miss, try relocation against
/// the stored fingerprint and disclose the outcome either way.
/// Returns the `extracted` JSON object and whether the store
/// changed (so the caller can persist it).
pub(crate) fn extract_fields(
    root: &Node,
    origin: &str,
    spec: &ExtractSpec,
    mut store: Option<&mut FingerprintStore>,
    now_secs: u64,
) -> (Value, bool) {
    let located = locate_all(root);
    let mut out = serde_json::Map::new();
    let mut dirty = false;
    for (field, fs) in spec {
        let sel = match parse_selector(&fs.selector) {
            Ok(s) => s,
            Err(e) => {
                // parse_extract_arg validated already; this is a
                // belt-and-braces honest error, never a panic.
                out.insert(
                    field.clone(),
                    serde_json::json!({"value": Value::Null, "selector": fs.selector, "error": e}),
                );
                continue;
            }
        };
        let hits = find_all(root, &located, &sel);
        if !hits.is_empty() {
            let first = &located[hits[0]];
            let value = if fs.multiple {
                let vals: Vec<Value> = hits
                    .iter()
                    .filter_map(|i| field_value(&located[*i], &fs.attribute))
                    .map(Value::String)
                    .collect();
                Value::Array(vals)
            } else {
                match field_value(first, &fs.attribute) {
                    Some(v) => Value::String(v),
                    None => Value::Null,
                }
            };
            let mut entry = serde_json::json!({
                "value": value,
                "selector": fs.selector,
                "relocated": false,
            });
            if fs.multiple {
                entry["count"] = Value::from(hits.len());
            }
            if value.is_null() {
                if let Some(a) = &fs.attribute {
                    entry["error"] = Value::String(format!(
                        "the matched element has no attribute '{a}'"
                    ));
                }
            }
            if let Some(store) = store.as_deref_mut() {
                // A hit refreshes the memory: this is the element
                // the field means *now* (stored even when an
                // attribute value was absent — the element's
                // identity is what relocation needs later).
                store.put(
                    origin,
                    field,
                    StoredPrint {
                        selector: fs.selector.clone(),
                        print: capture(first),
                        updated_at: now_secs,
                    },
                );
                dirty = true;
            }
            out.insert(field.clone(), entry);
            continue;
        }
        // Miss: relocation against the stored fingerprint.
        let stored = store.as_deref().and_then(|s| s.get(origin, field));
        match stored {
            None => {
                out.insert(
                    field.clone(),
                    serde_json::json!({
                        "value": Value::Null,
                        "selector": fs.selector,
                        "error": "selector matched nothing, and no fingerprint is stored \
                                  for this field on this site yet (a successful match \
                                  must happen before relocation can heal a redesign)",
                    }),
                );
            }
            Some(stored) => {
                let orig = stored.print.clone();
                match relocate(&located, &orig, DEFAULT_FLOOR) {
                    Some((idx, score)) => {
                        let loc = &located[idx];
                        let value = field_value(loc, &fs.attribute);
                        let generated = generate_selector(loc);
                        let mut entry = serde_json::json!({
                            "value": value.clone().map(Value::String),
                            "selector": fs.selector,
                            "relocated": true,
                            "score": (score * 10.0).round() / 10.0,
                            "matched_selector": generated,
                        });
                        if value.is_none() {
                            if let Some(a) = &fs.attribute {
                                entry["error"] = Value::String(format!(
                                    "relocated element has no attribute '{a}'"
                                ));
                            }
                            entry["value"] = Value::Null;
                        } else if let Some(store) = store.as_deref_mut() {
                            // Self-heal: the memory now describes
                            // the element as it exists today.
                            store.put(
                                origin,
                                field,
                                StoredPrint {
                                    selector: fs.selector.clone(),
                                    print: capture(loc),
                                    updated_at: now_secs,
                                },
                            );
                            dirty = true;
                        }
                        out.insert(field.clone(), entry);
                    }
                    None => {
                        // Report the best score seen for honesty:
                        // recompute the top gated score.
                        let mut best = 0.0f64;
                        for loc in &located {
                            if loc.tag() == orig.tag {
                                let cand = capture(loc);
                                if orig.text.is_empty()
                                    || str_ratio(&orig.text, &cand.text) >= TEXT_GATE
                                {
                                    best = best.max(similarity(&orig, &cand));
                                }
                            }
                        }
                        out.insert(
                            field.clone(),
                            serde_json::json!({
                                "value": Value::Null,
                                "selector": fs.selector,
                                "error": format!(
                                    "selector matched nothing, and relocation found no \
                                     element at or above the {:.0}% similarity floor \
                                     (best candidate: {:.1}%) — the element appears \
                                     to be gone, not just moved",
                                    DEFAULT_FLOOR, best
                                ),
                            }),
                        );
                    }
                }
            }
        }
    }
    (Value::Object(out), dirty)
}

#[cfg(test)]
#[path = "adaptive_tests.rs"]
mod tests;
