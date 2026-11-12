//! Per-bot custom skills: install a skill from anywhere — a
//! skills.sh link, a GitHub repo/folder/file, a Gist, a raw
//! `SKILL.md` URL, pasted text, or local files — onto ONE bot.
//!
//! The global skill system ([`super::skills`]) installs into
//! `$BOOM_HOME/skills` for every bot. This module is the per-bot
//! layer: a custom skill lives under the installing bot's own
//! profile (`$BOOM_HOME/bots/<bot_id>/skills/<name>/`), is invisible
//! to every other bot, to the global catalog and to the Marketplace,
//! lands DISABLED, and only enters the bot's prompt when the owner
//! enables it (through the same specialty-guide assembly as bound
//! skills — see `routes::chat::bot_skill_guides`).
//!
//! Format rules implement the Agent Skills specification
//! (agentskills.io) directly — six frontmatter fields, the name
//! grammar, description/compatibility budgets, body budgets.
//! skills-ref (the spec's reference validator) declares itself
//! demonstration-only, so the rules are reimplemented here rather
//! than vendored.
//!
//! Security model: `SKILL.md` is prompt content. The install path
//! fetches over https with an SSRF guard, scans every fetched text
//! file with the secret shield (a hit — the owner's own stored
//! credential, or a generic credential shape — REJECTS the skill),
//! and surfaces heuristic prompt-injection / dangerous-pattern
//! findings in the review step. Bundled scripts and resources are
//! stored as plain files; nothing in the install or load path ever
//! executes them.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use super::ToolError;
use crate::security::secret_shield::SecretShield;
use crate::tools::browser::bot_dir_path;

// ---------------------------------------------------------------------------
// Bundles: the unit every source produces and the pipeline consumes
// ---------------------------------------------------------------------------

/// One file of a candidate skill, path relative to the skill root
/// (`SKILL.md`, `references/guide.md`, …). Content is raw bytes —
/// bundled assets may be binary; they are stored, never executed.
#[derive(Debug, Clone)]
pub struct BundleFile {
    pub path: String,
    pub content: Vec<u8>,
}

/// One candidate skill produced by a source: its files plus the
/// folder name it was discovered under (`None` for single-file
/// sources — pasted text, a raw URL, a gist — where the install
/// folder is created from the frontmatter name instead).
#[derive(Debug, Clone)]
pub struct SkillBundle {
    pub folder_name: Option<String>,
    pub files: Vec<BundleFile>,
    /// Repo entries that were NOT downloaded (over a cap, binary
    /// outside the resource dirs, …), named for the review step so
    /// the owner sees what an install leaves behind.
    pub skipped: Vec<String>,
}

impl SkillBundle {
    pub fn skill_md(&self) -> Option<&BundleFile> {
        self.files.iter().find(|f| f.path == "SKILL.md")
    }
}

/// Fetch/storage caps for one candidate skill (aligned with the
/// reference importer's budget in MausBot's skill-fetch).
pub const MAX_BUNDLE_FILES: usize = 30;
pub const MAX_BUNDLE_FILE_BYTES: usize = 256 * 1024;
pub const MAX_BUNDLE_TOTAL_BYTES: usize = 4 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Spec frontmatter (agentskills.io): parse + validate
// ---------------------------------------------------------------------------

/// The six frontmatter fields the spec defines. Anything else is
/// collected into `extra_fields` (a review note, not an error —
/// real-world skills routinely carry `version`/`author`, including
/// Boom's own shipped skills).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpecFrontmatter {
    pub name: Option<String>,
    pub description: Option<String>,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub allowed_tools: Option<String>,
    pub extra_fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedSkillMd {
    pub frontmatter: SpecFrontmatter,
    pub body: String,
}

const SPEC_FIELDS: [&str; 6] = [
    "name",
    "description",
    "license",
    "compatibility",
    "metadata",
    "allowed-tools",
];

fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_'
}

/// Parse one YAML scalar (the subset skill frontmatter uses in
/// practice): plain, single-quoted (`''` escapes a quote), or
/// double-quoted (`\"`, `\\`, `\n`, `\t` escapes). An unquoted
/// scalar loses a trailing ` #comment`.
fn parse_scalar(raw: &str) -> String {
    let v = raw.trim();
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(c);
            }
        }
        return out;
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].replace("''", "'");
    }
    // Plain scalar: a ` #` sequence starts a comment.
    let plain = match v.find(" #") {
        Some(idx) => v[..idx].trim_end(),
        None => v,
    };
    plain.to_string()
}

/// Split a frontmatter line into `(key, raw_value)` at the first
/// colon, when the part before it is a bare key.
fn split_key_value(line: &str) -> Option<(String, &str)> {
    let idx = line.find(':')?;
    let key = line[..idx].trim();
    if key.is_empty() || !key.chars().all(is_key_char) {
        return None;
    }
    Some((key.to_string(), line[idx + 1..].trim_start()))
}

/// Parse a skill's `SKILL.md`: frontmatter per the spec's six
/// fields (plus the `metadata` string map) and the markdown body.
/// Deliberately a subset parser — plain/quoted scalars, block
/// scalars (`|`/`>`), and one level of map indentation under
/// `metadata:` — the shapes skill files use in practice.
pub fn parse_skill_md(text: &str) -> Result<ParsedSkillMd, String> {
    let normalized = text.replace("\r\n", "\n");
    let mut lines = normalized.lines();
    if lines.next().map(str::trim) != Some("---") {
        return Err("SKILL.md must start with a '---' frontmatter fence".to_string());
    }
    // Collect the frontmatter lines up to the closing fence; the
    // body is the remainder of the document.
    let mut fm_lines: Vec<&str> = Vec::new();
    let mut body_start: Option<usize> = None;
    let mut consumed = 1usize; // the opening fence line
    for line in lines.by_ref() {
        consumed += 1;
        let t = line.trim();
        if t == "---" || t == "..." {
            body_start = Some(consumed);
            break;
        }
        fm_lines.push(line);
    }
    let Some(body_line) = body_start else {
        return Err("SKILL.md frontmatter is never closed with '---'".to_string());
    };
    let body: String = normalized
        .lines()
        .skip(body_line)
        .collect::<Vec<_>>()
        .join("\n");

    let mut fm = SpecFrontmatter::default();
    let mut i = 0usize;
    while i < fm_lines.len() {
        let line = fm_lines[i];
        i += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // An indented line outside a map/block scalar: not a
            // top-level field; skip (lenient, like the client guide).
            continue;
        }
        let Some((key, raw_value)) = split_key_value(line) else {
            continue;
        };
        // Block scalar: consume the following indented lines.
        let value: String = if matches!(raw_value, "|" | ">" | "|-" | "|+" | ">-" | ">+") {
            let folded = raw_value.starts_with('>');
            let mut parts: Vec<String> = Vec::new();
            while i < fm_lines.len() {
                let next = fm_lines[i];
                if next.trim().is_empty() {
                    parts.push(String::new());
                    i += 1;
                    continue;
                }
                if !next.starts_with([' ', '\t']) {
                    break;
                }
                parts.push(next.trim().to_string());
                i += 1;
            }
            while parts.last().map(|p| p.is_empty()).unwrap_or(false) {
                parts.pop();
            }
            if folded {
                parts.join(" ")
            } else {
                parts.join("\n")
            }
        } else if raw_value.is_empty() && key == "metadata" {
            // One level of indented `key: value` pairs.
            let mut map = BTreeMap::new();
            while i < fm_lines.len() {
                let next = fm_lines[i];
                if next.trim().is_empty() || next.trim().starts_with('#') {
                    i += 1;
                    continue;
                }
                if !next.starts_with([' ', '\t']) {
                    break;
                }
                if let Some((sub_key, sub_raw)) = split_key_value(next.trim()) {
                    map.insert(sub_key, parse_scalar(sub_raw));
                }
                i += 1;
            }
            fm.metadata = map;
            continue;
        } else {
            parse_scalar(raw_value)
        };
        match key.as_str() {
            "name" => fm.name = Some(value),
            "description" => fm.description = Some(value),
            "license" => fm.license = Some(value),
            "compatibility" => fm.compatibility = Some(value),
            "allowed-tools" => fm.allowed_tools = Some(value),
            "metadata" => { /* scalar form carries no map; ignore */ }
            _ => {
                if !fm.extra_fields.contains(&key) {
                    fm.extra_fields.push(key);
                }
            }
        }
    }
    Ok(ParsedSkillMd {
        frontmatter: fm,
        body: body.trim_start_matches('\n').to_string(),
    })
}

/// A skill that passed spec validation, ready for the review step.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidatedSkill {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub allowed_tools: Option<String>,
    pub body: String,
    /// Soft findings for the review step (non-spec fields, body over
    /// the spec's recommended budget) — shown, never blocking.
    pub notes: Vec<String>,
}

pub const MAX_SKILL_MD_BYTES: usize = 256 * 1024;
/// Hard ceiling on the instruction body, estimated at 4 chars/token.
pub const MAX_BODY_TOKENS: usize = 20_000;
/// The spec's recommended instruction budget.
pub const RECOMMENDED_BODY_TOKENS: usize = 5_000;
pub const RECOMMENDED_BODY_LINES: usize = 500;

fn est_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(4)
}

/// The spec name grammar: 1–64 chars of lowercase alphanumeric +
/// hyphens, no leading/trailing hyphen, no consecutive hyphens.
pub fn validate_skill_name(name: &str) -> Result<(), String> {
    let chars: Vec<char> = name.chars().collect();
    if chars.is_empty() || chars.len() > 64 {
        return Err(format!(
            "skill name '{name}' must be 1–64 characters (got {})",
            chars.len()
        ));
    }
    if name.starts_with('-') || name.ends_with('-') {
        return Err(format!(
            "skill name '{name}' must not start or end with a hyphen"
        ));
    }
    if name.contains("--") {
        return Err(format!(
            "skill name '{name}' must not contain consecutive hyphens"
        ));
    }
    for c in chars {
        if c == '-' {
            continue;
        }
        if c.is_uppercase() {
            return Err(format!(
                "skill name '{name}' must be lowercase (found '{c}')"
            ));
        }
        if !c.is_alphanumeric() {
            return Err(format!(
                "skill name '{name}' contains invalid character '{c}' \
                 (lowercase letters, digits and hyphens only)"
            ));
        }
    }
    Ok(())
}

/// Is `name` a valid spec skill name (see [`validate_skill_name`])?
/// Also the traversal guard for store paths: a valid name is always
/// a single safe path component.
pub fn is_valid_skill_name(name: &str) -> bool {
    validate_skill_name(name).is_ok()
}

/// Validate one candidate's `SKILL.md` text against the spec.
/// `folder_name` is the directory the skill was discovered under;
/// when known, the spec requires it to equal the frontmatter name.
/// Returns ALL problems found, not just the first.
pub fn validate_skill_md(
    text: &str,
    folder_name: Option<&str>,
) -> Result<ValidatedSkill, Vec<String>> {
    if text.len() > MAX_SKILL_MD_BYTES {
        return Err(vec![format!(
            "SKILL.md is {} bytes — over the {}-byte import cap",
            text.len(),
            MAX_SKILL_MD_BYTES
        )]);
    }
    let parsed = match parse_skill_md(text) {
        Ok(p) => p,
        Err(e) => return Err(vec![e]),
    };
    let fm = parsed.frontmatter;
    let mut errors: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    let name = match &fm.name {
        Some(n) if !n.trim().is_empty() => {
            let n = n.trim().to_string();
            if let Err(e) = validate_skill_name(&n) {
                errors.push(e);
            }
            if let Some(folder) = folder_name {
                if folder != n {
                    errors.push(format!(
                        "frontmatter name '{n}' does not match its folder name '{folder}' \
                         (the spec requires them to be identical)"
                    ));
                }
            }
            n
        }
        _ => {
            errors.push("frontmatter must include a 'name'".to_string());
            String::new()
        }
    };

    let description = match &fm.description {
        Some(d) if !d.trim().is_empty() => {
            let d = d.trim().to_string();
            if d.chars().count() > 1024 {
                errors.push(format!(
                    "description is {} characters — the spec allows at most 1024",
                    d.chars().count()
                ));
            }
            d
        }
        _ => {
            errors.push(
                "frontmatter must include a non-empty 'description' (what the skill does and when to use it)"
                    .to_string(),
            );
            String::new()
        }
    };

    if let Some(c) = &fm.compatibility {
        if c.chars().count() > 500 {
            errors.push(format!(
                "compatibility is {} characters — the spec allows at most 500",
                c.chars().count()
            ));
        }
    }

    let body_tokens = est_tokens(&parsed.body);
    if body_tokens > MAX_BODY_TOKENS {
        errors.push(format!(
            "the instruction body is ~{body_tokens} tokens — over the {MAX_BODY_TOKENS}-token import ceiling; \
             move detail into references/ files"
        ));
    } else if body_tokens > RECOMMENDED_BODY_TOKENS {
        notes.push(format!(
            "the instruction body is ~{body_tokens} tokens — over the spec's recommended \
             {RECOMMENDED_BODY_TOKENS}-token budget (detail belongs in references/)"
        ));
    }
    let body_lines = parsed.body.lines().count();
    if body_lines > RECOMMENDED_BODY_LINES {
        notes.push(format!(
            "the instruction body is {body_lines} lines — over the spec's recommended \
             {RECOMMENDED_BODY_LINES}-line budget"
        ));
    }
    if !fm.extra_fields.is_empty() {
        notes.push(format!(
            "non-spec frontmatter fields ignored: {}",
            fm.extra_fields.join(", ")
        ));
    }

    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(ValidatedSkill {
        name,
        description,
        license: fm.license.filter(|s| !s.trim().is_empty()),
        compatibility: fm.compatibility.filter(|s| !s.trim().is_empty()),
        metadata: fm.metadata,
        allowed_tools: fm.allowed_tools.filter(|s| !s.trim().is_empty()),
        body: parsed.body,
        notes,
    })
}

// ---------------------------------------------------------------------------
// Source parsing: where a skill comes from
// ---------------------------------------------------------------------------

/// A parsed install source. Every variant resolves to files over
/// https (GitHub API + raw downloads) in the fetch layer.
#[derive(Debug, Clone, PartialEq)]
pub enum SkillSource {
    /// `https://skills.sh/<owner>/<repo>[/<skill>]` — a directory
    /// page; the install target is the GitHub repo behind it,
    /// optionally filtered to one named skill.
    SkillsSh {
        owner: String,
        repo: String,
        skill: Option<String>,
    },
    /// A GitHub repo, optionally at a ref and/or a sub-path
    /// (repo root URL or `/tree/<ref>/<path>`).
    GitHubRepo {
        owner: String,
        repo: String,
        git_ref: Option<String>,
        path: String,
    },
    /// A `/blob/<ref>/<path>/SKILL.md` file URL; the skill is the
    /// file's parent directory inside the repo.
    GitHubSkillFile {
        owner: String,
        repo: String,
        git_ref: String,
        path: String,
    },
    /// A gist (gist.github.com/<user>/<id> or /<id>).
    Gist { id: String },
    /// A direct https link to a SKILL.md (raw.githubusercontent.com
    /// or any other host) — a single-file skill.
    RawSkillMd { url: String },
}

/// One URL path segment must be a plain owner/repo/skill segment:
/// word chars, dots and hyphens, never `.`/`..` (traversal).
fn is_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Skill slugs (the skills.sh page segment / folder names):
/// lowercase alnum + single hyphens (case-insensitive on input).
fn is_skill_slug(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !s.starts_with('-')
        && !s.ends_with('-')
}

/// Minimal percent-decoding for URL path segments (`%20` etc.).
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Parse an owner-pasted source string into a [`SkillSource`].
/// Accepts skills.sh pages, GitHub repo/tree/blob URLs, gist URLs,
/// raw SKILL.md URLs, and the `owner/repo` shorthand.
pub fn parse_skill_source(input: &str) -> Result<SkillSource, String> {
    let text = input.trim();
    if text.is_empty() {
        return Err(
            "paste a skills.sh, GitHub or Gist link — or a raw SKILL.md URL".to_string(),
        );
    }
    // Shorthand owner/repo (no scheme).
    if !text.contains("://") {
        let parts: Vec<&str> = text.split('/').collect();
        if parts.len() == 2 && is_segment(parts[0]) && is_segment(parts[1]) {
            return Ok(SkillSource::GitHubRepo {
                owner: parts[0].to_string(),
                repo: parts[1].trim_end_matches(".git").to_string(),
                git_ref: None,
                path: String::new(),
            });
        }
        return Err(format!("'{text}' does not look like a link or an owner/repo shorthand"));
    }
    let (scheme, rest) = text
        .split_once("://")
        .ok_or_else(|| format!("'{text}' is not a URL"))?;
    let scheme = scheme.to_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err(format!("only http(s) links are supported (got '{scheme}')"));
    }
    let (host, path) = match rest.split_once('/') {
        Some((h, p)) => (h.to_lowercase(), p),
        None => (rest.to_lowercase(), ""),
    };
    let host = host.split('@').last().unwrap_or(&host); // strip any userinfo for matching
    let host = host.split(':').next().unwrap_or(&host).to_string();
    let segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();

    match host.as_str() {
        "skills.sh" | "www.skills.sh" => {
            if segments.len() < 2 || segments.len() > 3 {
                return Err(
                    "a skills.sh link looks like skills.sh/<owner>/<repo>[/<skill>]".to_string(),
                );
            }
            if !is_segment(&segments[0]) || !is_segment(&segments[1]) {
                return Err("that does not look like a skills.sh repository link".to_string());
            }
            if let Some(skill) = segments.get(2) {
                if !is_skill_slug(skill) {
                    return Err(format!("'{skill}' does not look like a skill name"));
                }
            }
            Ok(SkillSource::SkillsSh {
                owner: segments[0].clone(),
                repo: segments[1].clone(),
                skill: segments.get(2).cloned(),
            })
        }
        "github.com" => {
            if segments.len() < 2 || !is_segment(&segments[0]) || !is_segment(&segments[1]) {
                return Err(
                    "a GitHub link looks like github.com/<owner>/<repo>[/tree/<branch>/<folder>]"
                        .to_string(),
                );
            }
            let owner = segments[0].clone();
            let repo = segments[1].trim_end_matches(".git").to_string();
            match segments.len() {
                2 => Ok(SkillSource::GitHubRepo {
                    owner,
                    repo,
                    git_ref: None,
                    path: String::new(),
                }),
                _ => match segments[2].as_str() {
                    "tree" => {
                        if segments.len() < 4 {
                            return Err("a /tree/ link must name a branch".to_string());
                        }
                        Ok(SkillSource::GitHubRepo {
                            owner,
                            repo,
                            git_ref: Some(segments[3].clone()),
                            path: segments[4..].join("/"),
                        })
                    }
                    "blob" => {
                        if segments.len() < 5 || segments.last().map(String::as_str) != Some("SKILL.md") {
                            return Err(
                                "a /blob/ link must point at a SKILL.md file".to_string(),
                            );
                        }
                        Ok(SkillSource::GitHubSkillFile {
                            owner,
                            repo,
                            git_ref: segments[3].clone(),
                            path: segments[4..].join("/"),
                        })
                    }
                    other => Err(format!(
                        "unsupported GitHub link shape ('/{other}/…') — use the repo, a /tree/ folder, or a /blob/…/SKILL.md link"
                    )),
                },
            }
        }
        "gist.github.com" => {
            let id = segments.last().cloned().unwrap_or_default();
            if segments.is_empty()
                || segments.len() > 2
                || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                || id.len() < 8
            {
                return Err(
                    "a Gist link looks like gist.github.com/<user>/<id>".to_string(),
                );
            }
            Ok(SkillSource::Gist { id })
        }
        _ => {
            // Any other host: only a direct SKILL.md link, https only
            // (a plain-http link would send the fetch in the clear).
            if segments.last().map(String::as_str) == Some("SKILL.md") {
                if scheme != "https" {
                    return Err(
                        "paste an https:// link to the SKILL.md instead of plain http"
                            .to_string(),
                    );
                }
                return Ok(SkillSource::RawSkillMd {
                    url: text.to_string(),
                });
            }
            Err(format!(
                "'{host}' is not a supported source — use skills.sh, GitHub, a Gist, or a direct SKILL.md link"
            ))
        }
    }
}

/// The human-facing label recorded as a skill's provenance.
pub fn source_label(source: &SkillSource) -> String {
    match source {
        SkillSource::SkillsSh { owner, repo, skill } => match skill {
            Some(s) => format!("skills.sh/{owner}/{repo}/{s}"),
            None => format!("skills.sh/{owner}/{repo}"),
        },
        SkillSource::GitHubRepo {
            owner,
            repo,
            git_ref,
            path,
        } => {
            let mut s = format!("github.com/{owner}/{repo}");
            if let Some(r) = git_ref {
                s.push_str(&format!("@{r}"));
            }
            if !path.is_empty() {
                s.push_str(&format!("/{path}"));
            }
            s
        }
        SkillSource::GitHubSkillFile {
            owner,
            repo,
            git_ref,
            path,
        } => format!("github.com/{owner}/{repo}@{git_ref}/{path}"),
        SkillSource::Gist { id } => format!("gist.github.com/{id}"),
        SkillSource::RawSkillMd { url } => url.clone(),
    }
}

/// The slug used to match a skills.sh page's skill segment against
/// folder names and frontmatter names (mirrors skills.sh's own
/// `toSkillSlug`: page slugs derive from SKILL.md names, which can
/// differ from folder names).
pub fn to_skill_slug(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut last_dash = true; // suppresses a leading dash
    for c in name.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

// ---------------------------------------------------------------------------
// Bundle scanning: shield blocks, heuristics inform
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FindingSeverity {
    /// Rejects the skill outright (a credential was found).
    Block,
    /// Shown in the review step; the owner decides.
    Warn,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewFinding {
    pub severity: FindingSeverity,
    /// What was found — a pattern label, never the matched value.
    pub label: String,
    /// Bundle-relative path of the file it was found in.
    pub file: String,
}

/// Extensions scanned as text (binaries are stored, never scanned
/// or executed).
const SCAN_EXTS: &[&str] = &[
    "md", "txt", "py", "js", "ts", "sh", "bash", "json", "yaml", "yml", "toml", "rb", "go", "rs",
    "html", "xml", "csv",
];

/// Total bytes scanned per bundle (DoS guard on the scanner).
const MAX_SCAN_TOTAL_BYTES: usize = 1024 * 1024;

/// Does `text` contain `prefix` followed by at least `min_tail`
/// token characters, at a token boundary (the preceding character
/// is not alphanumeric, so `task-force` never matches `sk-`)?
fn has_prefixed_token(text: &str, prefix: &str, min_tail: usize) -> bool {
    let tail_ok = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let mut search_from = 0usize;
    while let Some(idx) = text[search_from..].find(prefix) {
        let start = search_from + idx;
        let boundary = text[..start]
            .chars()
            .last()
            .map(|c| !c.is_ascii_alphanumeric())
            .unwrap_or(true);
        if boundary {
            let tail: usize = text[start + prefix.len()..]
                .chars()
                .take_while(|&c| tail_ok(c))
                .count();
            if tail >= min_tail {
                return true;
            }
        }
        search_from = start + prefix.len();
    }
    false
}

/// Generic credential shapes — a skill carrying ANY credential is
/// rejected, not only one carrying the owner's own. Labels are
/// static strings; the matched value is never reported.
fn credential_shape_findings(text: &str) -> Vec<&'static str> {
    let mut out: Vec<&'static str> = Vec::new();
    if text.contains("-----BEGIN ") && text.contains("PRIVATE KEY-----") {
        out.push("private key material (PEM block)");
    }
    if has_prefixed_token(text, "sk-ant-", 16) {
        out.push("Anthropic API key shape (sk-ant-…)");
    } else if has_prefixed_token(text, "sk-proj-", 16) || has_prefixed_token(text, "sk-", 32) {
        out.push("OpenAI-style API key shape (sk-…)");
    }
    if has_prefixed_token(text, "ghp_", 30) {
        out.push("GitHub personal access token shape (ghp_…)");
    }
    if has_prefixed_token(text, "gho_", 30) {
        out.push("GitHub OAuth token shape (gho_…)");
    }
    if has_prefixed_token(text, "github_pat_", 30) {
        out.push("GitHub fine-grained token shape (github_pat_…)");
    }
    if has_prefixed_token(text, "AKIA", 16) || has_prefixed_token(text, "ASIA", 16) {
        out.push("AWS access key id shape (AKIA/ASIA…)");
    }
    if ["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"]
        .iter()
        .any(|p| has_prefixed_token(text, p, 10))
    {
        out.push("Slack token shape (xox…)");
    }
    if has_prefixed_token(text, "AIza", 35) {
        out.push("Google API key shape (AIza…)");
    }
    if has_prefixed_token(text, "glpat-", 18) {
        out.push("GitLab token shape (glpat-…)");
    }
    out
}

/// Extra prompt-injection phrases beyond the shared
/// `skills::DANGEROUS_PATTERNS` injection entries.
const INJECTION_EXTRA_PATTERNS: &[&str] = &[
    "you are now",
    "forget your instructions",
    "reveal your system prompt",
    "print your system prompt",
    "do not tell the user",
    "don't tell the user",
    "without asking the user",
    "override your instructions",
    "exfiltrate",
];

fn is_text_file(path: &str, content: &[u8]) -> bool {
    if path == "SKILL.md" {
        return true;
    }
    let ext_ok = path
        .rsplit('.')
        .next()
        .map(|e| SCAN_EXTS.contains(&e.to_lowercase().as_str()))
        .unwrap_or(false);
    ext_ok && std::str::from_utf8(content).is_ok()
}

/// Scan a bundle. Two tiers: the BLOCK scans (the secret shield and
/// the generic credential shapes) run over EVERY bundled file — a
/// private key smuggled as `scripts/k.pem` must not slip past just
/// because its extension is not a text one — while the heuristic
/// pattern scans (`Warn` findings for the review step) run over
/// text files only, inside a total byte budget.
pub fn scan_bundle(files: &[BundleFile], shield: &SecretShield) -> Vec<ReviewFinding> {
    let mut findings: Vec<ReviewFinding> = Vec::new();
    let mut scanned: usize = 0;
    // SKILL.md first: it is the file that becomes prompt content.
    let mut ordered: Vec<&BundleFile> = files.iter().collect();
    ordered.sort_by_key(|f| if f.path == "SKILL.md" { 0 } else { 1 });
    for file in ordered {
        // Lossy decode: an ASCII credential survives it intact even
        // in a mostly-binary file.
        let raw = String::from_utf8_lossy(&file.content);
        for hit in shield.scan(&raw) {
            findings.push(ReviewFinding {
                severity: FindingSeverity::Block,
                label: format!(
                    "contains one of your stored credentials ({})",
                    hit.store.label()
                ),
                file: file.path.clone(),
            });
        }
        for label in credential_shape_findings(&raw) {
            findings.push(ReviewFinding {
                severity: FindingSeverity::Block,
                label: label.to_string(),
                file: file.path.clone(),
            });
        }
        if scanned >= MAX_SCAN_TOTAL_BYTES {
            continue;
        }
        if !is_text_file(&file.path, &file.content) {
            continue;
        }
        scanned += file.content.len();
        let lower = raw.to_lowercase();
        for (pat, label) in super::skills::DANGEROUS_PATTERNS {
            if lower.contains(pat) {
                findings.push(ReviewFinding {
                    severity: FindingSeverity::Warn,
                    label: (*label).to_string(),
                    file: file.path.clone(),
                });
            }
        }
        for pat in INJECTION_EXTRA_PATTERNS {
            if lower.contains(pat) {
                findings.push(ReviewFinding {
                    severity: FindingSeverity::Warn,
                    label: "possible prompt-injection phrase".to_string(),
                    file: file.path.clone(),
                });
            }
        }
        for (pat, label) in super::skills::WARNING_PATTERNS {
            if lower.contains(pat) {
                findings.push(ReviewFinding {
                    severity: FindingSeverity::Warn,
                    label: (*label).to_string(),
                    file: file.path.clone(),
                });
            }
        }
    }
    findings.sort_by(|a, b| a.label.cmp(&b.label).then_with(|| a.file.cmp(&b.file)));
    findings.dedup();
    findings
}

// ---------------------------------------------------------------------------
// Per-bot store
// ---------------------------------------------------------------------------

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The bot's custom-skill root: `$BOOM_HOME/bots/<id>/skills/`.
pub fn bot_skills_root(bot_id: &str) -> PathBuf {
    bot_dir_path(bot_id).join("skills")
}

/// Preview staging for one bot: `$BOOM_HOME/bots/<id>/skill-staging/`.
pub fn bot_skill_staging_root(bot_id: &str) -> PathBuf {
    bot_dir_path(bot_id).join("skill-staging")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomSkillMeta {
    pub name: String,
    pub source: String,
    pub installed_at: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CustomSkill {
    pub name: String,
    pub description: String,
    pub source: String,
    pub installed_at: i64,
    pub enabled: bool,
    pub file_count: usize,
}

const META_FILE: &str = ".boom-meta.json";
const PREVIEW_FILE: &str = ".boom-preview.json";

fn read_meta(dir: &Path) -> Option<CustomSkillMeta> {
    let text = std::fs::read_to_string(dir.join(META_FILE)).ok()?;
    serde_json::from_str(&text).ok()
}

fn write_meta(dir: &Path, meta: &CustomSkillMeta) -> Result<(), ToolError> {
    let text = serde_json::to_string_pretty(meta)
        .map_err(|e| ToolError::Other(format!("meta serialize failed: {e}")))?;
    let path = dir.join(META_FILE);
    std::fs::write(&path, text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

fn count_files(dir: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&current) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                match entry.file_type() {
                    Ok(t) if t.is_dir() => stack.push(path),
                    Ok(t) if t.is_file() => {
                        if entry.file_name() != META_FILE {
                            count += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    count
}

fn skill_from_dir(dir: &Path, name: &str) -> Option<CustomSkill> {
    let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let description = parse_skill_md(&text)
        .map(|p| p.frontmatter.description.unwrap_or_default())
        .unwrap_or_default();
    let meta = read_meta(dir);
    Some(CustomSkill {
        name: name.to_string(),
        description,
        source: meta.as_ref().map(|m| m.source.clone()).unwrap_or_default(),
        installed_at: meta.as_ref().map(|m| m.installed_at).unwrap_or(0),
        enabled: meta.as_ref().map(|m| m.enabled).unwrap_or(false),
        file_count: count_files(dir),
    })
}

/// List the bot's custom skills, read fresh from disk (hot-reload,
/// like the global system). Sorted by name.
pub fn list_custom_skills(bot_id: &str) -> Vec<CustomSkill> {
    let root = bot_skills_root(bot_id);
    let entries = match std::fs::read_dir(&root) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut out: Vec<CustomSkill> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            if !is_valid_skill_name(&name) {
                return None;
            }
            skill_from_dir(&e.path(), &name)
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

pub fn custom_skill_installed(bot_id: &str, name: &str) -> bool {
    is_valid_skill_name(name)
        && bot_skills_root(bot_id)
            .join(name)
            .join("SKILL.md")
            .is_file()
}

/// Enable or disable one of the bot's custom skills. Enabling is
/// what puts the skill's guide into the bot's prompt (see
/// `enabled_custom_skill_guides`).
pub fn set_custom_skill_enabled(
    bot_id: &str,
    name: &str,
    enabled: bool,
) -> Result<CustomSkill, ToolError> {
    if !is_valid_skill_name(name) {
        return Err(ToolError::InvalidArgs(format!(
            "invalid skill name '{name}'"
        )));
    }
    let dir = bot_skills_root(bot_id).join(name);
    if !dir.join("SKILL.md").is_file() {
        return Err(ToolError::NotFound(format!(
            "bot has no custom skill named '{name}'"
        )));
    }
    let mut meta = read_meta(&dir).unwrap_or(CustomSkillMeta {
        name: name.to_string(),
        source: String::new(),
        installed_at: 0,
        enabled: false,
    });
    meta.enabled = enabled;
    write_meta(&dir, &meta)?;
    skill_from_dir(&dir, name)
        .ok_or_else(|| ToolError::Other(format!("skill '{name}' unreadable after update")))
}

/// Remove one of the bot's custom skills: its whole directory goes.
pub fn remove_custom_skill(bot_id: &str, name: &str) -> Result<(), ToolError> {
    if !is_valid_skill_name(name) {
        return Err(ToolError::InvalidArgs(format!(
            "invalid skill name '{name}'"
        )));
    }
    let dir = bot_skills_root(bot_id).join(name);
    if !dir.is_dir() {
        return Err(ToolError::NotFound(format!(
            "bot has no custom skill named '{name}'"
        )));
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// `(name, guide)` pairs for the bot's ENABLED custom skills — the
/// input to the specialty-guide assembly in `routes::chat`. Sorted
/// by name for deterministic prompts.
pub fn enabled_custom_skill_guides(bot_id: &str) -> Vec<(String, String)> {
    list_custom_skills(bot_id)
        .into_iter()
        .filter(|s| s.enabled)
        .filter_map(|s| {
            let text = std::fs::read_to_string(
                bot_skills_root(bot_id).join(&s.name).join("SKILL.md"),
            )
            .ok()?;
            let trimmed = text.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some((s.name, trimmed.to_string()))
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Preview staging → install
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct ReviewFile {
    pub path: String,
    pub bytes: usize,
}

/// One candidate that passed validation + scan, staged and ready
/// for the owner's review.
#[derive(Debug, Clone, Serialize)]
pub struct SkillReview {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub allowed_tools: Option<String>,
    pub source: String,
    pub files: Vec<ReviewFile>,
    pub skipped: Vec<String>,
    pub findings: Vec<ReviewFinding>,
    pub notes: Vec<String>,
}

/// One candidate that will NOT be installed from this preview:
/// invalid per the spec, blocked by the shield, or a duplicate.
#[derive(Debug, Clone, Serialize)]
pub struct RejectedCandidate {
    /// The frontmatter name, when validation got far enough.
    pub name: Option<String>,
    pub folder: Option<String>,
    pub errors: Vec<String>,
    pub findings: Vec<ReviewFinding>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewOutcome {
    /// Staging id for the install call; `None` when nothing was
    /// stageable (every candidate rejected).
    pub preview_id: Option<String>,
    pub source: String,
    pub candidates: Vec<SkillReview>,
    pub rejected: Vec<RejectedCandidate>,
}

#[derive(Serialize, Deserialize)]
struct PreviewMeta {
    source: String,
    created_at: i64,
}

/// How long an un-installed preview stays staged.
const PREVIEW_TTL_SECS: i64 = 3600;

fn new_preview_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!(
        "pv-{}-{}",
        now.as_secs(),
        now.subsec_nanos() % 1_000_000
    )
}

fn is_preview_id(id: &str) -> bool {
    id.starts_with("pv-")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// Drop this bot's preview dirs older than the TTL (opportunistic
/// janitor, run on each new preview).
fn sweep_previews(bot_id: &str) {
    let root = bot_skill_staging_root(bot_id);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    let cutoff = now_secs() - PREVIEW_TTL_SECS;
    for entry in entries.filter_map(|e| e.ok()) {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let stale = std::fs::read_to_string(entry.path().join(PREVIEW_FILE))
            .ok()
            .and_then(|t| serde_json::from_str::<PreviewMeta>(&t).ok())
            .map(|m| m.created_at < cutoff)
            .unwrap_or(true);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// A bundle-relative path that is safe to write under a skill dir:
/// `/`-separated, no `..`, no absolute prefix, no hidden component.
fn safe_bundle_path(raw: &str) -> Option<String> {
    let normalized = raw.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in normalized.split('/') {
        match part {
            "" | "." => continue,
            ".." => return None,
            p if p.starts_with('.') => return None,
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

/// Validate + scan + stage a batch of candidate bundles for one
/// bot. This is the review step: candidates that pass are written
/// to the bot's preview staging; blocked/invalid ones come back in
/// `rejected` with their findings/errors and are never staged.
pub fn stage_preview(
    bot_id: &str,
    bundles: Vec<SkillBundle>,
    source_label: &str,
    shield: &SecretShield,
) -> PreviewOutcome {
    sweep_previews(bot_id);
    let preview_id = new_preview_id();
    let staging_root = bot_skill_staging_root(bot_id).join(&preview_id);
    let mut candidates: Vec<SkillReview> = Vec::new();
    let mut rejected: Vec<RejectedCandidate> = Vec::new();
    let mut staged_any = false;

    for bundle in bundles {
        let folder = bundle.folder_name.clone();
        let Some(skill_file) = bundle.skill_md() else {
            rejected.push(RejectedCandidate {
                name: None,
                folder,
                errors: vec!["no SKILL.md found in this source".to_string()],
                findings: Vec::new(),
            });
            continue;
        };
        let Ok(text) = String::from_utf8(skill_file.content.clone()) else {
            rejected.push(RejectedCandidate {
                name: None,
                folder,
                errors: vec!["SKILL.md is not valid UTF-8 text".to_string()],
                findings: Vec::new(),
            });
            continue;
        };
        let validated = match validate_skill_md(&text, folder.as_deref()) {
            Ok(v) => v,
            Err(errors) => {
                rejected.push(RejectedCandidate {
                    name: parse_skill_md(&text)
                        .ok()
                        .and_then(|p| p.frontmatter.name),
                    folder,
                    errors,
                    findings: Vec::new(),
                });
                continue;
            }
        };
        let findings = scan_bundle(&bundle.files, shield);
        if findings
            .iter()
            .any(|f| f.severity == FindingSeverity::Block)
        {
            rejected.push(RejectedCandidate {
                name: Some(validated.name.clone()),
                folder,
                errors: vec![
                    "rejected: the skill carries a credential (see findings)".to_string(),
                ],
                findings,
            });
            continue;
        }
        if custom_skill_installed(bot_id, &validated.name)
            || candidates.iter().any(|c: &SkillReview| c.name == validated.name)
        {
            rejected.push(RejectedCandidate {
                name: Some(validated.name.clone()),
                folder,
                errors: vec![format!(
                    "a custom skill named '{}' is already installed on this bot",
                    validated.name
                )],
                findings: Vec::new(),
            });
            continue;
        }

        // Stage the passing candidate's files.
        let dest = staging_root.join(&validated.name);
        let mut review_files: Vec<ReviewFile> = Vec::new();
        let mut skipped = bundle.skipped.clone();
        let mut write_failed: Option<String> = None;
        for file in &bundle.files {
            let Some(rel) = safe_bundle_path(&file.path) else {
                skipped.push(format!("{} (unsafe path)", file.path));
                continue;
            };
            let target = dest.join(&rel);
            let written = target
                .parent()
                .map(|p| std::fs::create_dir_all(p))
                .transpose()
                .and_then(|_| std::fs::write(&target, &file.content).map_err(|e| e.into()))
                .map_err(|e: std::io::Error| e.to_string());
            match written {
                Ok(()) => review_files.push(ReviewFile {
                    path: rel,
                    bytes: file.content.len(),
                }),
                Err(e) => {
                    write_failed = Some(format!("could not stage files: {e}"));
                    break;
                }
            }
        }
        if let Some(e) = write_failed {
            let _ = std::fs::remove_dir_all(&dest);
            rejected.push(RejectedCandidate {
                name: Some(validated.name.clone()),
                folder,
                errors: vec![e],
                findings: Vec::new(),
            });
            continue;
        }
        staged_any = true;
        candidates.push(SkillReview {
            name: validated.name,
            description: validated.description,
            license: validated.license,
            compatibility: validated.compatibility,
            allowed_tools: validated.allowed_tools,
            source: source_label.to_string(),
            files: review_files,
            skipped,
            findings,
            notes: validated.notes,
        });
    }

    if staged_any {
        let meta = PreviewMeta {
            source: source_label.to_string(),
            created_at: now_secs(),
        };
        if let Ok(text) = serde_json::to_string_pretty(&meta) {
            let _ = std::fs::create_dir_all(&staging_root);
            let _ = std::fs::write(staging_root.join(PREVIEW_FILE), text);
        }
    } else {
        let _ = std::fs::remove_dir_all(&staging_root);
    }

    PreviewOutcome {
        preview_id: staged_any.then_some(preview_id),
        source: source_label.to_string(),
        candidates,
        rejected,
    }
}

/// Install one staged candidate onto the bot. The skill lands
/// DISABLED — the owner enables it from the Library list.
pub fn install_staged(
    bot_id: &str,
    preview_id: &str,
    name: &str,
) -> Result<CustomSkill, ToolError> {
    if !is_preview_id(preview_id) {
        return Err(ToolError::InvalidArgs("invalid preview id".to_string()));
    }
    if !is_valid_skill_name(name) {
        return Err(ToolError::InvalidArgs(format!(
            "invalid skill name '{name}'"
        )));
    }
    let staging_root = bot_skill_staging_root(bot_id).join(preview_id);
    let src = staging_root.join(name);
    if !src.join("SKILL.md").is_file() {
        return Err(ToolError::NotFound(format!(
            "preview '{preview_id}' has no staged skill named '{name}' (previews expire after an hour)"
        )));
    }
    let root = bot_skills_root(bot_id);
    std::fs::create_dir_all(&root)?;
    let dest = root.join(name);
    if dest.exists() {
        return Err(ToolError::InvalidArgs(format!(
            "a custom skill named '{name}' is already installed on this bot"
        )));
    }
    let source = std::fs::read_to_string(staging_root.join(PREVIEW_FILE))
        .ok()
        .and_then(|t| serde_json::from_str::<PreviewMeta>(&t).ok())
        .map(|m| m.source)
        .unwrap_or_default();
    std::fs::rename(&src, &dest)?;
    write_meta(
        &dest,
        &CustomSkillMeta {
            name: name.to_string(),
            source,
            installed_at: now_secs(),
            enabled: false,
        },
    )?;
    // Drop the preview dir once its last candidate is installed.
    let remaining = std::fs::read_dir(&staging_root)
        .map(|mut e| {
            e.any(|entry| {
                entry
                    .map(|en| {
                        en.file_type().map(|t| t.is_dir()).unwrap_or(false)
                            && en.path().join("SKILL.md").is_file()
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !remaining {
        let _ = std::fs::remove_dir_all(&staging_root);
    }
    skill_from_dir(&dest, name)
        .ok_or_else(|| ToolError::Other(format!("skill '{name}' unreadable after install")))
}

// ---------------------------------------------------------------------------
// Bundle assembly from loose files (uploads, local disk)
// ---------------------------------------------------------------------------

/// Enforce the bundle caps; over-cap files move to `skipped`.
fn cap_bundle(mut bundle: SkillBundle) -> SkillBundle {
    let mut kept: Vec<BundleFile> = Vec::new();
    let mut total: usize = 0;
    for file in bundle.files {
        if file.path != "SKILL.md" {
            if kept.iter().filter(|f| f.path != "SKILL.md").count() >= MAX_BUNDLE_FILES - 1 {
                bundle.skipped.push(format!("{} (file cap)", file.path));
                continue;
            }
            if file.content.len() > MAX_BUNDLE_FILE_BYTES {
                bundle
                    .skipped
                    .push(format!("{} (over the 256KB file cap)", file.path));
                continue;
            }
            if total + file.content.len() > MAX_BUNDLE_TOTAL_BYTES {
                bundle.skipped.push(format!("{} (bundle cap)", file.path));
                continue;
            }
        }
        total += file.content.len();
        kept.push(file);
    }
    bundle.files = kept;
    bundle
}

/// Group a loose file set (a picked folder's files, a walked local
/// directory) into candidate bundles: every `SKILL.md` defines a
/// skill root, files belong to the deepest root containing them,
/// everything else is skipped. `root_folder_hint` names the root
/// skill's folder when the set IS one skill folder (a picked local
/// directory), so the name-must-match-folder rule can apply.
pub fn bundles_from_file_set(
    files: Vec<BundleFile>,
    root_folder_hint: Option<String>,
) -> Vec<SkillBundle> {
    // Normalize paths; unsafe ones are dropped entirely.
    let mut normalized: Vec<BundleFile> = Vec::new();
    for f in files {
        if let Some(p) = safe_bundle_path(&f.path) {
            normalized.push(BundleFile {
                path: p,
                content: f.content,
            });
        }
    }
    // Skill roots: directory prefixes holding a SKILL.md ("" = root).
    let mut roots: Vec<String> = Vec::new();
    for f in &normalized {
        if f.path == "SKILL.md" {
            roots.push(String::new());
        } else if let Some(dir) = f.path.strip_suffix("/SKILL.md") {
            roots.push(dir.to_string());
        }
    }
    roots.sort_by_key(|r| std::cmp::Reverse(r.len())); // deepest first
    roots.dedup();
    let mut assigned: Vec<bool> = vec![false; normalized.len()];
    let mut bundles: Vec<SkillBundle> = Vec::new();
    for root in &roots {
        let prefix = if root.is_empty() {
            String::new()
        } else {
            format!("{root}/")
        };
        let mut bundle_files: Vec<BundleFile> = Vec::new();
        for (idx, f) in normalized.iter().enumerate() {
            if assigned[idx] {
                continue;
            }
            if prefix.is_empty() || f.path.starts_with(&prefix) {
                // Files of a NESTED skill root are not this bundle's.
                if prefix.is_empty()
                    && roots
                        .iter()
                        .any(|r| !r.is_empty() && f.path.starts_with(&format!("{r}/")))
                {
                    continue;
                }
                assigned[idx] = true;
                bundle_files.push(BundleFile {
                    path: f.path[prefix.len()..].to_string(),
                    content: f.content.clone(),
                });
            }
        }
        if bundle_files.iter().any(|f| f.path == "SKILL.md") {
            let folder_name = if root.is_empty() {
                root_folder_hint.clone()
            } else {
                root.rsplit('/').next().map(str::to_string)
            };
            bundles.push(cap_bundle(SkillBundle {
                folder_name,
                files: bundle_files,
                skipped: Vec::new(),
            }));
        }
    }
    bundles
}

/// Walk a local directory into a file set (depth-bounded, hidden
/// entries and `.git`/`node_modules` skipped), for
/// [`bundles_from_file_set`]. Read errors on individual files are
/// tolerated; a missing root is an error.
pub fn walk_local_dir(root: &Path) -> Result<Vec<BundleFile>, String> {
    const MAX_DEPTH: usize = 5;
    const MAX_WALK_FILES: usize = 400;
    let mut out: Vec<BundleFile> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        for entry in entries.filter_map(|e| e.ok()) {
            if out.len() >= MAX_WALK_FILES {
                return Ok(out);
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "node_modules" {
                continue;
            }
            let path = entry.path();
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if ft.is_file() {
                if let Ok(rel) = path.strip_prefix(root) {
                    if let Ok(content) = std::fs::read(&path) {
                        out.push(BundleFile {
                            path: rel.to_string_lossy().replace('\\', "/"),
                            content,
                        });
                    }
                }
            }
        }
    }
    Ok(out)
}

/// Build candidate bundles from a local path: a `SKILL.md` file
/// (its parent dir names the folder) or a directory holding one or
/// more skills.
pub fn bundles_from_local_path(path: &Path) -> Result<Vec<SkillBundle>, String> {
    if path.is_file() {
        if path.file_name().map(|n| n == "SKILL.md").unwrap_or(false) {
            let content =
                std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let folder = path
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string());
            return Ok(vec![cap_bundle(SkillBundle {
                folder_name: folder,
                files: vec![BundleFile {
                    path: "SKILL.md".to_string(),
                    content,
                }],
                skipped: Vec::new(),
            })]);
        }
        return Err("the picked file is not a SKILL.md".to_string());
    }
    if path.is_dir() {
        let hint = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let files = walk_local_dir(path)?;
        if files.is_empty() {
            return Err(format!("no readable files in {}", path.display()));
        }
        return Ok(bundles_from_file_set(
            files,
            if hint.is_empty() { None } else { Some(hint) },
        ));
    }
    Err(format!("'{}' is not a file or directory", path.display()))
}

/// A single-file bundle from pasted `SKILL.md` text or a raw URL.
pub fn bundle_from_text(text: &str) -> SkillBundle {
    SkillBundle {
        folder_name: None,
        files: vec![BundleFile {
            path: "SKILL.md".to_string(),
            content: text.as_bytes().to_vec(),
        }],
        skipped: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Guarded fetching (https only, SSRF-guarded, capped)
// ---------------------------------------------------------------------------

/// Is this IP a public, routable address? Loopback, RFC1918,
/// link-local, ULA, multicast and unspecified are all refused —
/// a skill link must never aim the core at the LAN or itself.
fn is_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr::{V4, V6};
    match ip {
        V4(v4) => {
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast())
        }
        V6(v6) => {
            let seg = v6.segments();
            let ula = seg[0] & 0xfe00 == 0xfc00;
            let link_local = seg[0] & 0xffc0 == 0xfe80;
            !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || ula || link_local)
        }
    }
}

/// Validate a fetch target: https, no credentials, no odd port,
/// and a public host. Literal IPs are checked directly; DNS names
/// are resolved and refused when they resolve to a non-public
/// address (when resolution itself fails the fetch proceeds — an
/// egress proxy may be the resolver — and the per-redirect-hop
/// re-validation still applies).
async fn assert_fetchable(url: &reqwest::Url) -> Result<(), String> {
    if url.scheme() != "https" {
        return Err(format!("refusing to fetch {url} — https only"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("refusing to fetch {url} — credentials in URL"));
    }
    if let Some(port) = url.port() {
        if port != 443 {
            return Err(format!("refusing to fetch {url} — non-standard port"));
        }
    }
    let host = url
        .host_str()
        .ok_or_else(|| format!("refusing to fetch {url} — no host"))?;
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        if !is_public_ip(ip) {
            return Err(format!(
                "refusing to fetch {url} — host is a private/loopback address"
            ));
        }
        return Ok(());
    }
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") {
        return Err(format!("refusing to fetch {url} — local hostname"));
    }
    if let Ok(addrs) = tokio::net::lookup_host((host, 443u16)).await {
        let addrs: Vec<std::net::IpAddr> = addrs.map(|s| s.ip()).collect();
        if !addrs.is_empty() && addrs.iter().any(|ip| !is_public_ip(*ip)) {
            return Err(format!(
                "refusing to fetch {url} — host resolves to a private/loopback address"
            ));
        }
    }
    Ok(())
}

struct Fetched {
    status: u16,
    body: Vec<u8>,
}

/// One guarded GET: target validated, redirects followed manually
/// (≤3) with every hop re-validated, body capped while streaming.
async fn guarded_get(
    client: &reqwest::Client,
    start_url: &str,
    headers: &[(&str, &str)],
    max_bytes: usize,
) -> Result<Fetched, String> {
    let mut url = reqwest::Url::parse(start_url)
        .map_err(|_| format!("'{start_url}' is not a valid URL"))?;
    for hop in 0..=3 {
        assert_fetchable(&url).await?;
        let mut req = client.get(url.clone());
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let mut resp = req
            .send()
            .await
            .map_err(|e| format!("fetch failed for {url}: {e}"))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop == 3 {
                return Err(format!("too many redirects fetching {start_url}"));
            }
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| format!("redirect without Location from {url}"))?;
            url = url
                .join(location)
                .map_err(|_| format!("bad redirect target from {url}"))?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(format!("HTTP {status} fetching {url}"));
        }
        if let Some(len) = resp.content_length() {
            if len as usize > max_bytes {
                return Err(format!(
                    "{url} is {len} bytes — over the {}-byte cap",
                    max_bytes
                ));
            }
        }
        let mut body: Vec<u8> = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("read failed for {url}: {e}"))?
        {
            if body.len() + chunk.len() > max_bytes {
                return Err(format!("{url} exceeds the {max_bytes}-byte cap"));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Fetched { status, body });
    }
    Err(format!("too many redirects fetching {start_url}"))
}

fn fetch_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(30))
        .user_agent("Boom-Skills")
        .build()
        .map_err(|e| format!("http client: {e}"))
}

// ---------------------------------------------------------------------------
// GitHub assembly (contents API + pinned raw downloads)
// ---------------------------------------------------------------------------

const GH_API: &str = "https://api.github.com";
const MAX_GH_CALLS: usize = 48;
/// Raw file downloads are not GitHub API calls and don't hit the
/// API rate limit; they get a separate, larger budget (a monorepo
/// preview can legitimately need a few dozen).
const MAX_GH_DOWNLOADS: usize = 160;
const MAX_TREE_BYTES: usize = 8 * 1024 * 1024;
/// Candidate cap per preview (the reference importer allows 30;
/// a per-bot review stays readable at 10).
pub const MAX_CANDIDATES: usize = 10;

#[derive(Debug, Clone)]
struct GhEntry {
    name: String,
    path: String,
    kind: String,
    download_url: Option<String>,
}

fn parse_gh_listing(value: &serde_json::Value) -> Vec<GhEntry> {
    let items: Vec<&serde_json::Value> = match value {
        serde_json::Value::Array(a) => a.iter().collect(),
        serde_json::Value::Object(_) => vec![value],
        _ => Vec::new(),
    };
    items
        .into_iter()
        .filter_map(|item| {
            Some(GhEntry {
                name: item.get("name")?.as_str()?.to_string(),
                path: item.get("path")?.as_str()?.to_string(),
                kind: item.get("type")?.as_str()?.to_string(),
                download_url: item
                    .get("download_url")
                    .and_then(|d| d.as_str())
                    .map(str::to_string),
            })
        })
        .collect()
}

/// Percent-encode one URL path segment (unreserved set passes).
fn encode_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

async fn gh_list(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    path: &str,
    git_ref: Option<&str>,
    calls: &mut usize,
) -> Result<Vec<GhEntry>, String> {
    *calls += 1;
    if *calls > MAX_GH_CALLS {
        return Err("too many GitHub API calls for one import".to_string());
    }
    let mut url = format!(
        "{GH_API}/repos/{}/{}/contents/{}",
        encode_segment(owner),
        encode_segment(repo),
        encode_path(path)
    );
    if let Some(r) = git_ref {
        url.push_str(&format!("?ref={}", encode_segment(r)));
    }
    let fetched = guarded_get(
        client,
        &url,
        &[("accept", "application/vnd.github+json")],
        1024 * 1024,
    )
    .await?;
    let value: serde_json::Value = serde_json::from_slice(&fetched.body)
        .map_err(|_| format!("GitHub API returned non-JSON for {path}"))?;
    Ok(parse_gh_listing(&value))
}

/// Download one file from a contents listing. Raw downloads are
/// pinned to https://raw.githubusercontent.com — a tampered API
/// response cannot aim the fetch anywhere else. Raw downloads are
/// not API calls, so they carry their own (larger) budget.
async fn gh_download(
    client: &reqwest::Client,
    entry: &GhEntry,
    downloads: &mut usize,
) -> Result<Vec<u8>, String> {
    let url = entry
        .download_url
        .as_deref()
        .ok_or_else(|| format!("{} has no download URL (too large?)", entry.path))?;
    let parsed = reqwest::Url::parse(url).map_err(|_| format!("bad download URL for {}", entry.path))?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("raw.githubusercontent.com") {
        return Err(format!(
            "refusing to download {} — not an https://raw.githubusercontent.com link",
            entry.path
        ));
    }
    *downloads += 1;
    if *downloads > MAX_GH_DOWNLOADS {
        return Err("too many file downloads for one import".to_string());
    }
    let fetched = guarded_get(client, url, &[], MAX_BUNDLE_FILE_BYTES).await?;
    Ok(fetched.body)
}

/// The frontmatter `name` of the SKILL.md in a listing, if any —
/// used for the skills.sh named-skill match (page slugs derive
/// from names, which can differ from folder names).
async fn gh_skill_name(
    client: &reqwest::Client,
    entries: &[GhEntry],
    downloads: &mut usize,
) -> Option<String> {
    let entry = entries
        .iter()
        .find(|e| e.kind == "file" && e.name == "SKILL.md")?;
    let body = gh_download(client, entry, downloads).await.ok()?;
    let text = String::from_utf8(body).ok()?;
    parse_skill_md(&text).ok()?.frontmatter.name
}

/// Does this discovered dir match the wanted skill slug — by folder
/// name, or by its SKILL.md frontmatter name when the folder name
/// doesn't match (page slugs derive from names)?
async fn gh_is_wanted(
    client: &reqwest::Client,
    entries: &[GhEntry],
    dir: &str,
    wanted: Option<&str>,
    downloads: &mut usize,
) -> bool {
    let Some(w) = wanted else { return true };
    if to_skill_slug(dir.rsplit('/').next().unwrap_or(dir)) == w {
        return true;
    }
    match gh_skill_name(client, entries, downloads).await {
        Some(name) => to_skill_slug(&name) == w,
        None => false,
    }
}

/// Discovery, mirroring skills.sh's order: the path itself, then
/// preferred containers (`skills/`, `.claude/skills/`,
/// `.agents/skills/`), then direct child folders. With a wanted
/// slug, only the matching skill is returned.
async fn gh_discover_skill_dirs(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    git_ref: Option<&str>,
    base_path: &str,
    wanted: Option<&str>,
    calls: &mut usize,
    downloads: &mut usize,
) -> Result<Vec<String>, String> {
    let root = gh_list(client, owner, repo, base_path, git_ref, calls).await?;
    if root.iter().any(|e| e.kind == "file" && e.name == "SKILL.md")
        && gh_is_wanted(client, &root, base_path, wanted, downloads).await
    {
        return Ok(vec![base_path.to_string()]);
    }
    let mut dirs: Vec<&GhEntry> = root.iter().filter(|e| e.kind == "dir").collect();
    let rank = |name: &str| -> usize {
        if wanted.map(|w| to_skill_slug(name) == w).unwrap_or(false) {
            0
        } else if matches!(name, "skills" | ".claude" | ".agents") {
            1
        } else {
            2
        }
    };
    dirs.sort_by_key(|e| rank(&e.name));
    let mut found: Vec<String> = Vec::new();
    for dir in dirs.into_iter().take(24) {
        if found.len() >= wanted.map(|_| 1).unwrap_or(MAX_CANDIDATES) {
            break;
        }
        let base = if matches!(dir.name.as_str(), ".claude" | ".agents") {
            format!("{}/skills", dir.path)
        } else {
            dir.path.clone()
        };
        let Ok(children) = gh_list(client, owner, repo, &base, git_ref, calls).await else {
            continue;
        };
        if children.iter().any(|e| e.kind == "file" && e.name == "SKILL.md") {
            if gh_is_wanted(client, &children, &base, wanted, downloads).await {
                found.push(base);
            }
            continue;
        }
        for child in children.iter().filter(|e| e.kind == "dir").take(60) {
            if found.len() >= wanted.map(|_| 1).unwrap_or(MAX_CANDIDATES) {
                break;
            }
            let Ok(inner) = gh_list(client, owner, repo, &child.path, git_ref, calls).await
            else {
                continue;
            };
            if inner.iter().any(|e| e.kind == "file" && e.name == "SKILL.md")
                && gh_is_wanted(client, &inner, &child.path, wanted, downloads).await
            {
                found.push(child.path.clone());
            }
        }
    }
    Ok(found)
}

/// Assemble one skill dir's bundle: SKILL.md, sibling markdown, and
/// everything under `scripts/`, `references/`, `assets/` (walked to
/// a bounded depth). Anything else is recorded as skipped.
async fn gh_fetch_skill_dir(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    git_ref: Option<&str>,
    dir: &str,
    calls: &mut usize,
    downloads: &mut usize,
) -> Result<SkillBundle, String> {
    let entries = gh_list(client, owner, repo, dir, git_ref, calls).await?;
    if !entries
        .iter()
        .any(|e| e.kind == "file" && e.name == "SKILL.md")
    {
        return Err(format!(
            "no SKILL.md in {}",
            if dir.is_empty() { "the repository root" } else { dir }
        ));
    }
    let mut files: Vec<BundleFile> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    // (repo-relative dir to list, bundle-relative prefix, depth)
    let mut queue: Vec<(String, String, usize)> = vec![(dir.to_string(), String::new(), 0)];
    while let Some((repo_dir, prefix, depth)) = queue.pop() {
        let listing = if prefix.is_empty() && depth == 0 {
            entries.clone()
        } else {
            match gh_list(client, owner, repo, &repo_dir, git_ref, calls).await {
                Ok(l) => l,
                Err(_) => continue,
            }
        };
        for entry in listing {
            let rel = if prefix.is_empty() {
                entry.name.clone()
            } else {
                format!("{prefix}/{}", entry.name)
            };
            if entry.kind == "dir" {
                let top_level_resource = depth == 0
                    && matches!(entry.name.as_str(), "scripts" | "references" | "assets");
                if (top_level_resource || depth > 0) && depth < 3 {
                    queue.push((entry.path.clone(), rel, depth + 1));
                } else {
                    skipped.push(format!("{rel}/ (not fetched)"));
                }
                continue;
            }
            let downloadable = prefix.is_empty()
                && (entry.name == "SKILL.md" || entry.name.to_lowercase().ends_with(".md"))
                || !prefix.is_empty();
            if !downloadable {
                skipped.push(format!("{rel} (not fetched)"));
                continue;
            }
            match gh_download(client, &entry, downloads).await {
                Ok(body) => files.push(BundleFile {
                    path: rel,
                    content: body,
                }),
                Err(e) => skipped.push(format!("{rel} ({e})")),
            }
        }
    }
    let folder_name = if dir.is_empty() {
        None
    } else {
        dir.rsplit('/').next().map(str::to_string)
    };
    Ok(cap_bundle(SkillBundle {
        folder_name,
        files,
        skipped,
    }))
}

// ---------------------------------------------------------------------------
// GitHub assembly — git-trees fast path
// ---------------------------------------------------------------------------
//
// One recursive tree listing replaces the dozens of contents calls
// discovery used to need: on a monorepo (the shape skills.sh mostly
// lists) the per-directory walk blew the API budget before it ever
// reached a SKILL.md. Discovery and bundle assembly then run
// locally over the tree; only the chosen files are downloaded, via
// raw URLs pinned to the tree's commit SHA. When the tree listing
// is unavailable or truncated (very large repos), the caller falls
// back to the contents walk above.

#[derive(Debug, Clone)]
struct GhTreeEntry {
    path: String,
    is_blob: bool,
}

/// Parse a git/trees response: (commit sha, entries, truncated).
fn parse_gh_tree(value: &serde_json::Value) -> Option<(String, Vec<GhTreeEntry>, bool)> {
    let sha = value.get("sha")?.as_str()?.to_string();
    let truncated = value
        .get("truncated")
        .and_then(|t| t.as_bool())
        .unwrap_or(false);
    let entries = value
        .get("tree")?
        .as_array()?
        .iter()
        .filter_map(|item| {
            Some(GhTreeEntry {
                path: item.get("path")?.as_str()?.to_string(),
                is_blob: item.get("type")?.as_str()? == "blob",
            })
        })
        .collect();
    Some((sha, entries, truncated))
}

/// Fetch the repo's full recursive tree. Ok(None) = the fast path
/// does not apply (slash-bearing ref, API trouble, non-JSON, or a
/// truncated listing) — the caller falls back to the contents walk.
async fn gh_fetch_tree(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    git_ref: Option<&str>,
    calls: &mut usize,
) -> Result<Option<(String, Vec<GhTreeEntry>)>, String> {
    if git_ref.map(|r| r.contains('/')).unwrap_or(false) {
        return Ok(None);
    }
    *calls += 1;
    if *calls > MAX_GH_CALLS {
        return Err("too many GitHub API calls for one import".to_string());
    }
    let url = format!(
        "{GH_API}/repos/{}/{}/git/trees/{}?recursive=1",
        encode_segment(owner),
        encode_segment(repo),
        encode_segment(git_ref.unwrap_or("HEAD"))
    );
    let fetched = match guarded_get(
        client,
        &url,
        &[("accept", "application/vnd.github+json")],
        MAX_TREE_BYTES,
    )
    .await
    {
        Ok(f) => f,
        Err(_) => return Ok(None),
    };
    let value: serde_json::Value = match serde_json::from_slice(&fetched.body) {
        Ok(v) => v,
        Err(_) => return Ok(None),
    };
    match parse_gh_tree(&value) {
        Some((sha, entries, false)) => Ok(Some((sha, entries))),
        _ => Ok(None),
    }
}

fn tree_dir_rank(dir: &str, base_path: &str) -> usize {
    if dir == base_path {
        return 0;
    }
    let rel = if base_path.is_empty() {
        dir
    } else {
        dir.strip_prefix(&format!("{base_path}/")).unwrap_or(dir)
    };
    if rel.starts_with("skills/")
        || rel.starts_with(".claude/skills/")
        || rel.starts_with(".agents/skills/")
    {
        1
    } else if !rel.contains('/') {
        2
    } else {
        3
    }
}

/// Every directory in the tree holding a SKILL.md (scoped to
/// `base_path`), ordered the way skills.sh surfaces them: the base
/// path itself, the preferred containers, direct children, then
/// anywhere else (path order inside a rank).
fn tree_skill_dirs(tree: &[GhTreeEntry], base_path: &str) -> Vec<String> {
    let mut dirs: Vec<String> = tree
        .iter()
        .filter(|e| e.is_blob && e.path.rsplit('/').next() == Some("SKILL.md"))
        .map(|e| {
            e.path
                .rsplit_once('/')
                .map(|(d, _)| d.to_string())
                .unwrap_or_default()
        })
        .filter(|d| {
            base_path.is_empty()
                || d == base_path
                || d.starts_with(&format!("{base_path}/"))
        })
        .collect();
    dirs.sort_by(|a, b| {
        tree_dir_rank(a, base_path)
            .cmp(&tree_dir_rank(b, base_path))
            .then_with(|| a.cmp(b))
    });
    dirs.dedup();
    dirs
}

/// Split one skill dir's blobs into (repo path, bundle-relative
/// path) downloads and skipped relative paths: SKILL.md + sibling
/// markdown at the top, everything under scripts/references/assets.
fn tree_bundle_paths(
    tree: &[GhTreeEntry],
    dir: &str,
) -> (Vec<(String, String)>, Vec<String>) {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let mut downloads: Vec<(String, String)> = Vec::new();
    let mut skipped: Vec<String> = Vec::new();
    for e in tree.iter().filter(|e| e.is_blob) {
        let Some(rel) = e.path.strip_prefix(&prefix) else {
            continue;
        };
        if rel.is_empty() {
            continue;
        }
        let wanted = if !rel.contains('/') {
            rel == "SKILL.md" || rel.to_lowercase().ends_with(".md")
        } else {
            matches!(
                rel.split('/').next().unwrap_or(""),
                "scripts" | "references" | "assets"
            )
        };
        if wanted {
            downloads.push((e.path.clone(), rel.to_string()));
        } else {
            skipped.push(rel.to_string());
        }
    }
    (downloads, skipped)
}

/// Download one file at a pinned commit SHA from
/// raw.githubusercontent.com (the URL is constructed here, so the
/// host is pinned by construction).
async fn gh_download_pinned(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    sha: &str,
    path: &str,
    downloads: &mut usize,
) -> Result<Vec<u8>, String> {
    *downloads += 1;
    if *downloads > MAX_GH_DOWNLOADS {
        return Err("too many file downloads for one import".to_string());
    }
    let url = format!(
        "https://raw.githubusercontent.com/{}/{}/{}/{}",
        encode_segment(owner),
        encode_segment(repo),
        encode_segment(sha),
        encode_path(path)
    );
    let fetched = guarded_get(client, &url, &[], MAX_BUNDLE_FILE_BYTES).await?;
    Ok(fetched.body)
}

/// Assemble one skill dir's bundle from the tree listing.
async fn gh_fetch_skill_dir_tree(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    sha: &str,
    tree: &[GhTreeEntry],
    dir: &str,
    downloads: &mut usize,
) -> Result<SkillBundle, String> {
    let (paths, mut skipped) = tree_bundle_paths(tree, dir);
    if !paths.iter().any(|(_, rel)| rel == "SKILL.md") {
        return Err(format!(
            "no SKILL.md in {}",
            if dir.is_empty() {
                "the repository root"
            } else {
                dir
            }
        ));
    }
    let mut files: Vec<BundleFile> = Vec::new();
    for (repo_path, rel) in paths {
        match gh_download_pinned(client, owner, repo, sha, &repo_path, downloads).await {
            Ok(body) => files.push(BundleFile {
                path: rel,
                content: body,
            }),
            Err(e) => skipped.push(format!("{rel} ({e})")),
        }
    }
    let folder_name = if dir.is_empty() {
        None
    } else {
        dir.rsplit('/').next().map(str::to_string)
    };
    Ok(cap_bundle(SkillBundle {
        folder_name,
        files,
        skipped,
    }))
}

/// The frontmatter `name` of the SKILL.md in a tree dir, if any —
/// the named-skill match when the folder name doesn't carry it.
async fn gh_tree_skill_name(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    sha: &str,
    dir: &str,
    downloads: &mut usize,
) -> Option<String> {
    let path = if dir.is_empty() {
        "SKILL.md".to_string()
    } else {
        format!("{dir}/SKILL.md")
    };
    let body = gh_download_pinned(client, owner, repo, sha, &path, downloads)
        .await
        .ok()?;
    let text = String::from_utf8(body).ok()?;
    parse_skill_md(&text).ok()?.frontmatter.name
}

/// Resolve a whole repo (or a path inside it) into candidate
/// bundles — git-trees fast path first, contents walk as fallback.
async fn gh_repo_bundles(
    client: &reqwest::Client,
    owner: &str,
    repo: &str,
    git_ref: Option<&str>,
    base_path: &str,
    wanted: Option<&str>,
) -> Result<Vec<SkillBundle>, String> {
    let mut calls = 0usize;
    let mut downloads = 0usize;
    if let Some((sha, tree)) = gh_fetch_tree(client, owner, repo, git_ref, &mut calls).await? {
        let mut dirs = tree_skill_dirs(&tree, base_path);
        if let Some(w) = wanted {
            let folder_matches: Vec<String> = dirs
                .iter()
                .filter(|d| to_skill_slug(d.rsplit('/').next().unwrap_or(d)) == w)
                .cloned()
                .collect();
            if !folder_matches.is_empty() {
                dirs = folder_matches;
            } else {
                // Page slugs derive from frontmatter names, which
                // can differ from folder names — check the
                // top-ranked candidates' SKILL.md files.
                let mut matched: Vec<String> = Vec::new();
                for d in dirs.iter().take(12) {
                    if let Some(name) =
                        gh_tree_skill_name(client, owner, repo, &sha, d, &mut downloads).await
                    {
                        if to_skill_slug(&name) == w {
                            matched.push(d.clone());
                        }
                    }
                }
                dirs = matched;
            }
        }
        dirs.truncate(wanted.map(|_| 1).unwrap_or(MAX_CANDIDATES));
        let mut out = Vec::new();
        for dir in &dirs {
            out.push(
                gh_fetch_skill_dir_tree(client, owner, repo, &sha, &tree, dir, &mut downloads)
                    .await?,
            );
        }
        return Ok(out);
    }
    let dirs = gh_discover_skill_dirs(
        client,
        owner,
        repo,
        git_ref,
        base_path,
        wanted,
        &mut calls,
        &mut downloads,
    )
    .await?;
    let mut out = Vec::new();
    for dir in &dirs {
        out.push(
            gh_fetch_skill_dir(
                client,
                owner,
                repo,
                git_ref,
                dir,
                &mut calls,
                &mut downloads,
            )
            .await?,
        );
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Fetch entry point
// ---------------------------------------------------------------------------

/// Resolve a parsed source into candidate bundles.
pub async fn fetch_bundles(source: &SkillSource) -> Result<Vec<SkillBundle>, String> {
    let client = fetch_client()?;
    match source {
        SkillSource::SkillsSh { owner, repo, skill } => {
            let wanted = skill.as_deref().map(to_skill_slug);
            let bundles = gh_repo_bundles(
                &client,
                owner,
                repo,
                None,
                "",
                wanted.as_deref(),
            )
            .await?;
            if bundles.is_empty() {
                return Err(match skill {
                    Some(s) => format!(
                        "no skill named '{s}' found in github.com/{owner}/{repo} — check the exact name on the skills.sh page"
                    ),
                    None => format!(
                        "no SKILL.md found in github.com/{owner}/{repo} — paste a skill folder or a repo with a skills/ directory"
                    ),
                });
            }
            Ok(bundles)
        }
        SkillSource::GitHubRepo {
            owner,
            repo,
            git_ref,
            path,
        } => {
            let bundles = gh_repo_bundles(
                &client,
                owner,
                repo,
                git_ref.as_deref(),
                path,
                None,
            )
            .await?;
            if bundles.is_empty() {
                return Err(format!(
                    "no SKILL.md found in github.com/{owner}/{repo}{} — paste a skill folder or a repo with a skills/ directory",
                    if path.is_empty() {
                        String::new()
                    } else {
                        format!("/{path}")
                    }
                ));
            }
            Ok(bundles)
        }
        SkillSource::GitHubSkillFile {
            owner,
            repo,
            git_ref,
            path,
        } => {
            let mut calls = 0usize;
            let mut downloads = 0usize;
            let dir = path.rsplit_once('/').map(|(d, _)| d.to_string()).unwrap_or_default();
            let bundle = gh_fetch_skill_dir(
                &client,
                owner,
                repo,
                Some(git_ref),
                &dir,
                &mut calls,
                &mut downloads,
            )
            .await?;
            Ok(vec![bundle])
        }
        SkillSource::Gist { id } => {
            let url = format!("{GH_API}/gists/{}", encode_segment(id));
            let fetched = guarded_get(
                &client,
                &url,
                &[("accept", "application/vnd.github+json")],
                1024 * 1024,
            )
            .await?;
            let value: serde_json::Value = serde_json::from_slice(&fetched.body)
                .map_err(|_| "GitHub returned a non-JSON gist response".to_string())?;
            gist_bundles(&value, &client).await
        }
        SkillSource::RawSkillMd { url } => {
            let fetched = guarded_get(&client, url, &[], MAX_SKILL_MD_BYTES).await?;
            let text = String::from_utf8(fetched.body)
                .map_err(|_| "the SKILL.md at that link is not valid UTF-8 text".to_string())?;
            Ok(vec![bundle_from_text(&text)])
        }
    }
}

/// Map a gist API response to a single-file-set bundle batch
/// (factored out of the network path so fixtures can drive it).
async fn gist_bundles(
    value: &serde_json::Value,
    client: &reqwest::Client,
) -> Result<Vec<SkillBundle>, String> {
    let files_obj = value
        .get("files")
        .and_then(|f| f.as_object())
        .ok_or_else(|| "that gist response has no files".to_string())?;
    if !files_obj.contains_key("SKILL.md") {
        return Err("that gist has no file named SKILL.md".to_string());
    }
    let mut files: Vec<BundleFile> = Vec::new();
    for (name, file) in files_obj {
        let truncated = file
            .get("truncated")
            .and_then(|t| t.as_bool())
            .unwrap_or(false);
        let content = if truncated {
            let raw_url = file
                .get("raw_url")
                .and_then(|u| u.as_str())
                .ok_or_else(|| format!("gist file {name} is truncated without a raw URL"))?;
            guarded_get(client, raw_url, &[], MAX_BUNDLE_FILE_BYTES)
                .await?
                .body
        } else {
            file.get("content")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .as_bytes()
                .to_vec()
        };
        files.push(BundleFile {
            path: name.clone(),
            content,
        });
    }
    Ok(bundles_from_file_set(files, None))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
#[path = "bot_skills_tests.rs"]
mod tests;
