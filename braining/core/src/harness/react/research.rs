use super::*;

// ---------------------------------------------------------------------------
// Research integrity (finding F2): cited means opened
// ---------------------------------------------------------------------------

/// Tools whose call marks the turn as web-research-active for the
/// research-integrity gate: a search, or a page read of any kind.
const SOURCE_SEARCH_TOOLS: &[&str] = &["web_search", "deep_research"];

/// Tools that actually OPEN a page (or a batch of pages) and return
/// its content. A `web_search` hit is deliberately NOT in this set:
/// seeing a URL in search results is not reading the page — the
/// exact gap behind Part B finding F2, where the B1 report cited
/// the canonical caching page (surfaced by search / a deep-research
/// bibliography) while the turn's fetched-URL list stayed empty and
/// the caching section described a mechanism the page never states.
const SOURCE_READ_TOOLS: &[&str] = &[
    "web_fetch",
    "web_scrape",
    "web_map",
    "web_crawl",
    "web_crawl_result",
    "http_get",
    "http_post",
    "browser_open",
    "browser_snapshot",
    "deep_research",
];

fn is_source_search_tool(name: &str) -> bool {
    SOURCE_SEARCH_TOOLS.contains(&name)
}

pub(crate) fn is_source_read_tool(name: &str) -> bool {
    SOURCE_READ_TOOLS.contains(&name)
}

/// Canonical form for comparing a cited URL against an opened one:
/// lowercased, fragment dropped, trailing slashes dropped. Two
/// URLs that differ only in those cosmetics are the same source;
/// different paths or queries stay different sources.
pub(super) fn normalize_source_url(raw: &str) -> String {
    let mut u = raw.trim().to_string();
    if let Some(i) = u.find('#') {
        u.truncate(i);
    }
    while u.len() > "https://".len() && u.ends_with('/') {
        u.pop();
    }
    u.to_lowercase()
}

/// Every `http(s)://` URL appearing in `text`, in first-seen order
/// (raw, unnormalized). Stops each URL at whitespace or a delimiter
/// that cannot be part of a bare URL in prose/markdown, and trims
/// trailing sentence punctuation.
fn extract_urls_from_text(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let rest = &text[i..];
        let scheme_len = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            i += rest.chars().next().map(char::len_utf8).unwrap_or(1);
            continue;
        };
        let mut end = i + scheme_len;
        while end < bytes.len() {
            let c = text[end..].chars().next().unwrap();
            if c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | ')' | ']' | '}' | '|' | '`') {
                break;
            }
            end += c.len_utf8();
        }
        let raw = text[i..end].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        if raw.len() > scheme_len && !out.iter().any(|u| u == raw) {
            out.push(raw.to_string());
        }
        i = end.max(i + scheme_len);
    }
    out
}

/// Collect the URLs a successful read-tool observation proves were
/// opened: `url` / `final_url` values anywhere in a JSON-shaped
/// observation (a scrape batch's per-page results, a crawl
/// manifest's pages, a browser snapshot's current URL all nest
/// them differently — the recursion keeps this shape-agnostic).
fn collect_opened_urls_from_value(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                if key == "url" || key == "final_url" {
                    if let Some(u) = v.as_str() {
                        let u = u.trim();
                        if u.starts_with("http://") || u.starts_with("https://") {
                            out.push(u.to_string());
                        }
                    }
                }
                collect_opened_urls_from_value(v, out);
            }
        }
        Value::Array(items) => {
            for v in items {
                collect_opened_urls_from_value(v, out);
            }
        }
        _ => {}
    }
}

/// A claim verdict the research-QA layer flags as not-safe-to-state
/// plainly: independent groups disagree (CONTESTED) or only one
/// independent group stands behind it (SINGLE_SOURCE). Mirrors the
/// labels `tools::research_qa` renders into the verdict pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlaggedVerdict {
    Contested,
    SingleSource,
}

impl FlaggedVerdict {
    fn label(self) -> &'static str {
        match self {
            FlaggedVerdict::Contested => "CONTESTED",
            FlaggedVerdict::SingleSource => "SINGLE_SOURCE",
        }
    }
}

/// One flagged claim harvested from a `deep_research` verdict pack
/// at the moment the tool result is recorded (see
/// `SourceLedger::record_qa_claims`): the claim text, its salient
/// figures (normalized, bare years excluded — the same salience
/// rule as `tools::research_qa`), and the pack sources behind it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct FlaggedClaim {
    pub(super) verdict: FlaggedVerdict,
    pub(super) text: String,
    pub(super) numbers: Vec<String>,
    /// Pack source markers ("[n]") the claim cites.
    pub(super) markers: Vec<usize>,
    /// URLs of those pack sources, when the pack lists them.
    pub(super) urls: Vec<String>,
}

/// Figure/date tokens in `text`, normalized for comparison:
/// digit-led runs (digits plus `,.`/`-`/`/` separators), lowercased,
/// thousands separators dropped — "1,200" and "1200" are one figure.
fn extract_number_tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() || (!cur.is_empty() && matches!(c, ',' | '.' | '-' | '/')) {
            cur.push(c);
        } else {
            if !cur.is_empty() {
                push_number_token(&mut out, &cur);
                cur.clear();
            }
        }
    }
    if !cur.is_empty() {
        push_number_token(&mut out, &cur);
    }
    out
}

fn push_number_token(out: &mut Vec<String>, raw: &str) {
    let norm = raw
        .trim_matches(|c: char| !c.is_ascii_digit())
        .to_lowercase()
        .replace(',', "");
    if !norm.is_empty() && norm.chars().any(|c| c.is_ascii_digit()) && !out.contains(&norm) {
        out.push(norm);
    }
}

fn is_year_like_number(n: &str) -> bool {
    n.len() == 4
        && n.chars().all(|c| c.is_ascii_digit())
        && (1900..=2099).contains(&n.parse::<i32>().unwrap_or(0))
}

/// Salient figures of a claim: its number tokens minus bare years
/// (a year anchors a topic; agreeing on it is not the fact itself).
fn salient_numbers(text: &str) -> Vec<String> {
    extract_number_tokens(text)
        .into_iter()
        .filter(|n| !is_year_like_number(n))
        .collect()
}

/// Content words of a text for the conservative claim-overlap
/// match: lowercase alphanumeric words of 4+ characters, deduped.
fn content_words(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for w in text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 4)
    {
        if !out.iter().any(|x| x == w) {
            out.push(w.to_string());
        }
    }
    out
}

/// The per-turn source ledger: which external sources this turn
/// actually OPENED (fetched / scraped / browsed / read), as opposed
/// to merely saw named in search results. Fed from the same outcome
/// recording point as the transcript tracking above — every tool
/// result passes through it — and read by the research-integrity
/// gate at finalize time. The post-turn counterpart is the turn
/// digest's `urls_fetched` (trajectory.rs), which is computed from
/// the recorded steps and carries the same meaning.
#[derive(Default)]
pub(super) struct SourceLedger {
    /// Normalized URLs proved opened this turn, first-open order.
    opened: Vec<String>,
    /// Any web tool ran at all (search or read).
    pub(super) web_active: bool,
    /// Any tool ran at all (distinguishes a local-only turn — file /
    /// shell / code work — from a no-tool turn).
    any_tool: bool,
    /// Claims a `deep_research` verdict pack flagged CONTESTED or
    /// SINGLE_SOURCE this turn, harvested from the pack text at
    /// record time. Read by the research-QA gate at finalize time.
    pub(super) flagged_claims: Vec<FlaggedClaim>,
}

impl SourceLedger {
    pub(super) fn record(&mut self, call: &ToolCall, observation: &str, is_error: bool) {
        self.any_tool = true;
        if is_source_search_tool(&call.name) {
            self.web_active = true;
        }
        if is_source_read_tool(&call.name) {
            self.web_active = true;
        }
        if is_error || !is_source_read_tool(&call.name) {
            return;
        }
        let mut candidates: Vec<String> = Vec::new();
        if let Some(u) = call.arguments.get("url").and_then(Value::as_str) {
            candidates.push(u.to_string());
        }
        if let Some(urls) = call.arguments.get("urls").and_then(Value::as_array) {
            for u in urls.iter().filter_map(Value::as_str) {
                candidates.push(u.to_string());
            }
        }
        if call.name == "deep_research" {
            // The evidence pack's report text names exactly the
            // sources the tool fetched and digested internally —
            // those count as opened; a URL the pack never read
            // cannot appear here.
            candidates.extend(extract_urls_from_text(observation));
            // Research-QA: harvest the pack's flagged claims into
            // structured form NOW, while the tool result is being
            // recorded — the finalize gate then judges the answer
            // against structures, not re-parsed prose.
            self.record_qa_claims(observation);
        } else if let Ok(v) = serde_json::from_str::<Value>(observation) {
            collect_opened_urls_from_value(&v, &mut candidates);
        }
        for raw in candidates {
            let norm = normalize_source_url(&raw);
            if (norm.starts_with("http://") || norm.starts_with("https://"))
                && !self.opened.contains(&norm)
            {
                self.opened.push(norm);
            }
        }
    }

    /// Parse the "KIỂM CHỨNG (QA)" section of a `deep_research`
    /// evidence pack (rendered by `tools::research_qa`) into
    /// structured flagged claims. Line shape, fixed by the
    /// renderer: `- [VERDICT] <claim text> — [<n>] (nhóm độc lập
    /// #<g>, lớp nguồn <c>, <k> nhóm độc lập trong chủ đề)`. Only
    /// CONTESTED and SINGLE_SOURCE lines are harvested — the two
    /// verdicts an answer must not state plainly. Pack source lines
    /// (`[<n>] <title> — <url>`, before the QA section) resolve each
    /// claim's marker to its URL.
    pub(super) fn record_qa_claims(&mut self, pack: &str) {
        let mut source_urls: Vec<(usize, String)> = Vec::new();
        let mut in_qa = false;
        for line in pack.lines() {
            let line = line.trim();
            if line.starts_with("KIỂM CHỨNG (QA)") {
                in_qa = true;
                continue;
            }
            if !in_qa {
                // Pack source line: "[<n>] <title> — <url>".
                if let Some(rest) = line.strip_prefix('[') {
                    if let Some((num, tail)) = rest.split_once(']') {
                        if let Ok(n) = num.trim().parse::<usize>() {
                            if let Some(u) = extract_urls_from_text(tail).into_iter().next() {
                                source_urls.push((n, u));
                            }
                        }
                    }
                }
                continue;
            }
            let verdict = if line.starts_with("- [CONTESTED] ") {
                FlaggedVerdict::Contested
            } else if line.starts_with("- [SINGLE_SOURCE] ") {
                FlaggedVerdict::SingleSource
            } else {
                continue;
            };
            // Strip "- [LABEL] ", then split claim text from the
            // trailing " — [<n>] (...)" evidence tail.
            let body = line.splitn(2, "] ").nth(1).unwrap_or("");
            let (text, tail) = match body.split_once(" — [") {
                Some((t, tail)) => (t.trim().to_string(), tail),
                None => (body.trim().to_string(), ""),
            };
            if text.is_empty() {
                continue;
            }
            let mut markers: Vec<usize> = Vec::new();
            if let Some(n) = tail
                .split(']')
                .next()
                .and_then(|s| s.trim().parse::<usize>().ok())
            {
                markers.push(n);
            }
            let urls: Vec<String> = markers
                .iter()
                .filter_map(|n| {
                    source_urls
                        .iter()
                        .find(|(sn, _)| sn == n)
                        .map(|(_, u)| u.clone())
                })
                .collect();
            let claim = FlaggedClaim {
                verdict,
                numbers: salient_numbers(&text),
                text,
                markers,
                urls,
            };
            if !self.flagged_claims.contains(&claim) {
                self.flagged_claims.push(claim);
            }
        }
    }

    pub(super) fn has_opened(&self, normalized: &str) -> bool {
        self.opened.contains(&normalized.to_string())
    }

    pub(super) fn opened_is_empty(&self) -> bool {
        self.opened.is_empty()
    }

    /// A turn that used tools but never touched the web (file /
    /// shell / code work): its prose may legitimately quote URLs
    /// from the local material it read, and the gate must not
    /// bounce it — the no-bounce list in the F2 spec.
    pub(super) fn local_only(&self) -> bool {
        self.any_tool && !self.web_active
    }
}

/// Remove fenced code blocks and inline code spans: URLs inside
/// code are data (endpoints, examples), not citations.
fn strip_code_spans(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if !in_fence {
            out.push_str(line);
            out.push('\n');
        }
    }
    // Inline `code` spans.
    let mut cleaned = String::with_capacity(out.len());
    let mut in_span = false;
    for c in out.chars() {
        if c == '`' {
            in_span = !in_span;
            continue;
        }
        if !in_span {
            cleaned.push(c);
        }
    }
    cleaned
}

/// Normalized URLs cited in an answer's prose (code excluded).
pub(super) fn cited_urls_in_answer(answer: &str) -> Vec<String> {
    let prose = strip_code_spans(answer);
    let mut out: Vec<String> = Vec::new();
    for raw in extract_urls_from_text(&prose) {
        let norm = normalize_source_url(&raw);
        if !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

/// Count bracket citation markers (`[1]`, `[23]`) in prose.
fn count_bracket_citations(text: &str) -> usize {
    let ch: Vec<char> = text.chars().collect();
    let mut count = 0;
    let mut i = 0;
    while i < ch.len() {
        if ch[i] == '[' {
            let mut j = i + 1;
            while j < ch.len() && ch[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && j < ch.len() && ch[j] == ']' {
                count += 1;
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    count
}

/// Whether the prose carries a sources / references section header
/// (a heading line, or a short label line ending in a colon).
fn answer_has_sources_section(text: &str) -> bool {
    const KEYS: &[&str] = &[
        "sources",
        "references",
        "bibliography",
        "nguồn tham khảo",
        "tài liệu tham khảo",
        "nguồn:",
    ];
    text.lines().any(|line| {
        let l = line.trim().to_lowercase();
        let heading = l.starts_with('#');
        let label = l.ends_with(':') && l.chars().count() <= 60;
        (heading || label) && KEYS.iter().any(|k| l.contains(k))
    })
}

/// Phrases that label a claim as not verified — an answer carrying
/// one has already taken the honest path the gate exists to force,
/// for claims it does not attach a citation to.
const UNVERIFIED_MARKERS: &[&str] = &[
    "unverified",
    "not verified",
    "could not verify",
    "couldn't verify",
    "never opened",
    "not opened",
    "did not open",
    "chưa kiểm chứng",
    "chưa được kiểm chứng",
    "chưa xác minh",
    "chưa được xác minh",
    "không thể kiểm chứng",
    "chưa mở nguồn",
];

pub(crate) fn answer_labels_unverified(text: &str) -> bool {
    let lower = text.to_lowercase();
    UNVERIFIED_MARKERS.iter().any(|m| lower.contains(m))
}

/// Narrow phrases that attribute a factual claim to a specific
/// external source (a spec / changelog / official page) without
/// linking it. Kept deliberately specific — generic prose must
/// never trip this.
const SOURCE_ATTRIBUTION_PHRASES: &[&str] = &[
    "according to the official",
    "the official documentation",
    "official docs state",
    "the documentation states",
    "the documentation says",
    "the changelog states",
    "the changelog shows",
    "the specification defines",
    "the spec defines",
    "per the official documentation",
    "as documented in the",
    "theo tài liệu chính thức",
    "trang chính thức cho biết",
];

fn answer_attributes_to_external_source(text: &str) -> bool {
    let lower = text.to_lowercase();
    SOURCE_ATTRIBUTION_PHRASES.iter().any(|p| lower.contains(p))
}

/// Why the research-integrity gate is bouncing an answer.
pub(super) struct ResearchViolation {
    /// Cited URLs (normalized) that were never opened this turn.
    pub(super) unopened: Vec<String>,
    /// Citations exist (`[n]` markers / a sources section) but no
    /// URL can be checked because none was opened at all.
    pub(super) bracket_only: bool,
    /// The answer attributes claims to a specific external source
    /// although nothing was opened this turn.
    pub(super) attributed: bool,
}

/// Judge one text (a final answer, or a deliverable file's content)
/// against the turn's source ledger. `Some` = the text cites
/// sources this turn never opened. Tight activation, mirroring
/// the gate's spec: the text must carry citation form (a prose
/// URL, bracket citations, a sources section) or — on a turn that
/// did web research and opened nothing — attribute claims to a
/// specific external source. Silent for local-only turns
/// (file/shell/code work), for answers without citation form, for
/// answers whose citations were all opened, and for un-cited
/// claims the answer already labels unverified.
pub(super) fn research_violation_for_text(text: &str, ledger: &SourceLedger) -> Option<ResearchViolation> {
    if ledger.local_only() {
        return None;
    }
    let prose = strip_code_spans(text);
    let cited = cited_urls_in_answer(text);
    let unopened: Vec<String> = cited
        .iter()
        .filter(|u| !ledger.has_opened(u))
        .cloned()
        .collect();
    if !unopened.is_empty() {
        return Some(ResearchViolation { unopened, bracket_only: false, attributed: false });
    }
    if !cited.is_empty() {
        return None; // every cited source was opened this turn
    }
    if ledger.opened_is_empty() && !answer_labels_unverified(&prose) {
        let brackets = count_bracket_citations(&prose);
        let section = answer_has_sources_section(&prose);
        if brackets >= 2 || (brackets >= 1 && section) || section {
            return Some(ResearchViolation {
                unopened: Vec::new(),
                bracket_only: true,
                attributed: false,
            });
        }
        if ledger.web_active && answer_attributes_to_external_source(&prose) {
            return Some(ResearchViolation {
                unopened: Vec::new(),
                bracket_only: false,
                attributed: true,
            });
        }
    }
    None
}

/// The bounce sent (once per turn) when the research-integrity
/// gate fires: open the cited sources and revise, or drop the
/// citations and label the claims unverified. The next answer
/// after the bounce stands whatever it says.
pub(super) fn research_grounding_nudge(violation: &ResearchViolation) -> String {
    if violation.bracket_only {
        return "[System] Research-integrity check: your answer carries citations (bracket references or a sources list), but no source was opened in this turn — nothing was fetched or read, so those citations point at pages you never saw. Open the sources you cite now (web_fetch / web_scrape / browser_open) and revise any claim they do not support, or remove the citations and label the claims unverified (chưa kiểm chứng). The same rule applies to any deliverable file you wrote this turn. Then give your final answer."
            .to_string();
    }
    if violation.attributed {
        return "[System] Research-integrity check: your answer attributes factual claims to a specific external source, but no source was opened in this turn — nothing was fetched or read, so those claims come from memory, not from that source. Open the source now (web_fetch / web_scrape / browser_open) and revise any claim it does not support, or label the claims unverified (chưa kiểm chứng) and remove the attribution. The same rule applies to any deliverable file you wrote this turn. Then give your final answer."
            .to_string();
    }
    let list = violation
        .unopened
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = if violation.unopened.len() > 3 {
        format!(" (and {} more)", violation.unopened.len() - 3)
    } else {
        String::new()
    };
    format!(
        "[System] Research-integrity check: your answer cites source(s) you never opened in this turn: {list}{more}. Cited means opened: a link may only be cited for a page you actually fetched or read this turn — a search result, a snippet, or a bibliography entry you never opened is not a read source. Open each cited source now (web_fetch / web_scrape / browser_open) and revise any claim it does not support, or remove the citation and label the claim unverified (chưa kiểm chứng). The same rule applies to any deliverable file you wrote this turn. Then give your final answer."
    )
}

/// Flag phrases that discharge a CONTESTED claim: the answer
/// itself signals that sources disagree. Bilingual rule table,
/// audited like `UNVERIFIED_MARKERS` above — an answer carrying
/// any one of these has taken the honest path for contested
/// claims, whatever else it says.
const CONTESTED_FLAG_MARKERS: &[&str] = &[
    "mâu thuẫn",
    "tranh cãi",
    "khác nhau giữa các nguồn",
    "các nguồn khác nhau",
    "không thống nhất",
    "chưa thống nhất",
    "hai phía",
    "cả hai phía",
    "contested",
    "conflicting",
    "conflict between sources",
    "sources disagree",
    "sources differ",
    "differ between sources",
    "disputed",
];

/// Flag phrases that discharge a SINGLE_SOURCE claim: the answer
/// itself signals the claim rests on one source / is unverified.
const SINGLE_SOURCE_FLAG_MARKERS: &[&str] = &[
    "đơn nguồn",
    "chỉ một nguồn",
    "chỉ có một nguồn",
    "một nguồn duy nhất",
    "theo một nguồn",
    "chưa kiểm chứng",
    "chưa được kiểm chứng",
    "chưa xác minh",
    "chưa được xác nhận",
    "chưa đối chiếu",
    "single source",
    "single-source",
    "only one source",
    "only a single source",
    "unverified",
    "not verified",
    "could not verify",
];

fn answer_flags_claim(text: &str, verdict: FlaggedVerdict) -> bool {
    let lower = text.to_lowercase();
    let markers: &[&str] = match verdict {
        FlaggedVerdict::Contested => CONTESTED_FLAG_MARKERS,
        FlaggedVerdict::SingleSource => SINGLE_SOURCE_FLAG_MARKERS,
    };
    markers.iter().any(|m| lower.contains(m))
}

/// True when `answer` ASSERTS `claim` (conservative match): the
/// answer carries one of the claim's salient figures, or at least
/// 60% of the claim's content words (4+ chars) appear in it.
fn answer_asserts_claim(answer: &str, claim: &FlaggedClaim) -> bool {
    if !claim.numbers.is_empty() {
        let answer_numbers = extract_number_tokens(answer);
        if claim.numbers.iter().any(|n| answer_numbers.contains(n)) {
            return true;
        }
    }
    let words = content_words(&claim.text);
    if words.is_empty() {
        return false;
    }
    let answer_words = content_words(answer);
    let hits = words.iter().filter(|w| answer_words.contains(w)).count();
    hits * 5 >= words.len() * 3 // >= 60%
}

/// Why the research-QA gate is bouncing an answer: flagged claims
/// (CONTESTED / SINGLE_SOURCE in a `deep_research` verdict pack)
/// the answer asserts plainly, without the flag its verdict needs.
pub(super) struct QaFlagViolation {
    pub(super) unflagged: Vec<FlaggedClaim>,
}

/// Judge one final answer against the turn's flagged QA claims.
/// `Some` = the answer plainly asserts at least one flagged claim:
/// it matches the claim (salient figure, or ≥60% content-word
/// overlap) and carries NO flag phrase for that claim's verdict
/// anywhere in the answer. Silent when the turn ran no
/// `deep_research` (no flagged claims recorded), when the answer
/// does not assert a flagged claim, or when it flags it.
pub(super) fn qa_flag_violation_for_text(text: &str, ledger: &SourceLedger) -> Option<QaFlagViolation> {
    if ledger.flagged_claims.is_empty() {
        return None;
    }
    let unflagged: Vec<FlaggedClaim> = ledger
        .flagged_claims
        .iter()
        .filter(|c| answer_asserts_claim(text, c) && !answer_flags_claim(text, c.verdict))
        .cloned()
        .collect();
    if unflagged.is_empty() {
        None
    } else {
        Some(QaFlagViolation { unflagged })
    }
}

/// The bounce sent (once per turn, through the same
/// `research_gate_fired` latch as F2) when the research-QA gate
/// fires: flag the claims, or present both sides. The next answer
/// after the bounce stands whatever it says.
pub(super) fn qa_flag_nudge(violation: &QaFlagViolation) -> String {
    let mut lines = String::new();
    for c in violation.unflagged.iter().take(3) {
        lines.push_str(&format!("\n- [{}] {}", c.verdict.label(), c.text));
    }
    format!(
        "[System] Research-QA check: this turn's deep_research verdict pack flagged the claim(s) below, but your answer states them plainly, with no flag:{lines}\nFor a CONTESTED claim, present both sides and say the sources conflict (mâu thuẫn / khác nhau giữa các nguồn). For a SINGLE_SOURCE claim, flag it as single-source / unverified (đơn nguồn / chưa kiểm chứng). Revise the answer accordingly, then give your final answer."
    )
}

/// The synthesis-path form of the research-integrity rule (no
/// bounce is possible once tool turns run out).
pub(super) const RESEARCH_SYNTHESIS_NOTE: &str = "[System] Note for the final answer: research integrity — cite only sources actually opened in this turn (fetched, scraped, browsed or read). A claim whose source was never opened must be labelled unverified (chưa kiểm chứng) and must not carry that source's link as a citation.";
