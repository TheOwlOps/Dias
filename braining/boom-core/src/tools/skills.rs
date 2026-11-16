//! Skill management tools: `list_skills`, `view_skill`, `install_skill`,
//! `approve_skill`, `reject_skill`, `search_skills`, `publish_skill`,
//! `rate_skill`.
//!
//! Philosophy: **open at publish, strict at install.**
//! Anyone can publish a skill (no central curation); installing
//! runs a heuristic security scan and ALWAYS requires explicit user
//! approval — a staged skill is never auto-installed.
//!
//! Layout:
//! * Built-in skills: `<repo>/skills/<name>/SKILL.md` (read-only).
//! * User-installed skills: `$BOOM_HOME/skills/<name>/SKILL.md`.
//! * Nested skills: `<dir>/<category>/<name>/SKILL.md` — a directory
//!   without its own `SKILL.md` is a category folder, and discovery
//!   descends exactly one level into it. On a name collision inside one
//!   search dir the flat skill wins and the nested one is skipped.
//! * Staging area: `$BOOM_HOME/skills-staging/<name>/` + `.boom-meta.json`
//!   (provenance: source URL, commit SHA, scan verdict).
//! * Registry index: `$BOOM_HOME/skill-index.json` (local-first; a shared
//!   server registry can replace this file later).
//!
//! Hot-reload: every listing reads the filesystem fresh, so a newly
//! approved skill appears immediately with no restart. The bot sees the
//! skill catalog (names + one-line descriptions) in its system prompt via
//! [`skill_catalog_prompt`] and reads full guides on demand with
//! `view_skill` — progressive disclosure.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{opt_str, req_str, schema_of, Tool, ToolError};
use crate::server::defaults::default_skills_dir;
use crate::server::state::boom_home_dir;

// ---------------------------------------------------------------------------
// Skill discovery
// ---------------------------------------------------------------------------

/// Metadata parsed from a skill's SKILL.md frontmatter.
#[derive(Debug, Clone, Default)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub version: String,
    pub author: String,
    /// Category folder for a nested skill (`<dir>/<category>/<name>`),
    /// `None` for a flat skill directly under a search dir.
    pub category: Option<String>,
}

/// A skill name is safe for use as a single path component.
pub fn sanitize_skill_name(name: &str) -> Result<String, ToolError> {
    let n = name.trim();
    if n.is_empty() {
        return Err(ToolError::InvalidArgs("skill name is required".to_string()));
    }
    if n.len() > 64 {
        return Err(ToolError::InvalidArgs(
            "skill name too long (max 64 chars)".to_string(),
        ));
    }
    if !n
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(ToolError::InvalidArgs(format!(
            "invalid skill name '{n}': use only letters, digits, '-' and '_'"
        )));
    }
    Ok(n.to_string())
}

/// Minimal YAML-frontmatter parser: reads `key: value` lines between the
/// leading `---` fences. Enough for name/description/version/author; it is
/// NOT a general YAML parser and does not try to be one.
pub fn parse_frontmatter(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    let mut lines = text.lines();
    // Must start with a fence.
    if lines.next().map(str::trim) != Some("---") {
        return map;
    }
    for line in lines {
        let line = line.trim();
        if line == "---" || line == "..." {
            break;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(idx) = line.find(':') {
            let key = line[..idx].trim().to_string();
            let mut val = line[idx + 1..].trim().to_string();
            // Strip one layer of matching quotes.
            if val.len() >= 2
                && ((val.starts_with('"') && val.ends_with('"'))
                    || (val.starts_with('\'') && val.ends_with('\'')))
            {
                val = val[1..val.len() - 1].to_string();
            }
            if !key.is_empty() {
                map.insert(key, val);
            }
        }
    }
    map
}

/// Read a skill's metadata from its directory. Returns `None` when there is
/// no readable SKILL.md.
pub fn read_skill_info(dir: &Path) -> Option<SkillInfo> {
    let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let fm = parse_frontmatter(&text);
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    Some(SkillInfo {
        name: fm
            .get("name")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or(name),
        description: fm.get("description").cloned().unwrap_or_default(),
        version: fm.get("version").cloned().unwrap_or_default(),
        author: fm.get("author").cloned().unwrap_or_default(),
        // Set by the discovery layer, which knows the relative layout.
        category: None,
    })
}

/// All directories that may hold installed skills, in priority order
/// (later entries win on name conflicts):
/// 1. the repo/shipped skills dir (`default_skills_dir()`),
/// 2. `$BOOM_HOME/skills` (user installs).
pub fn skill_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(d) = default_skills_dir() {
        dirs.push(d);
    }
    let user = boom_home_dir().join("skills");
    if user.is_dir() {
        dirs.push(user);
    }
    dirs
}

/// Where user-installed skills go. Created on demand.
pub fn user_skills_dir() -> PathBuf {
    boom_home_dir().join("skills")
}

/// Staging area for skills awaiting user approval.
pub fn staging_dir() -> PathBuf {
    boom_home_dir().join("skills-staging")
}

/// One skill directory discovered inside a search dir.
#[derive(Debug)]
struct DiscoveredSkill {
    /// Path of the directory holding the `SKILL.md`.
    dir: PathBuf,
    /// Directory name of the skill — the merge key (existing semantics).
    key: String,
    /// Category folder name for a nested skill, `None` for a flat one.
    category: Option<String>,
}

/// Subdirectories of `dir` in deterministic (name-sorted) order.
fn sorted_subdirs(dir: &Path) -> Vec<(String, PathBuf)> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return Vec::new(),
    };
    let mut subs: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| (e.file_name().to_string_lossy().to_string(), e.path()))
        .collect();
    subs.sort();
    subs
}

/// Discover every skill directory inside one search dir: flat
/// `<dir>/<name>/SKILL.md` plus nested `<dir>/<category>/<name>/SKILL.md`
/// (depth 2, no deeper). A directory is a skill iff it contains a
/// `SKILL.md`; a directory without one is a category folder whose
/// children are scanned — and a directory WITH one is a skill, so its
/// children are never scanned. Names failing [`sanitize_skill_name`]
/// (hidden dirs, traversal attempts…) are skipped at both levels.
/// Deterministic order: flat skills first (sorted by name), then nested
/// (sorted by category, then name).
fn discover_in_search_dir(dir: &Path) -> Vec<DiscoveredSkill> {
    let mut flat = Vec::new();
    let mut categories: Vec<(String, PathBuf)> = Vec::new();
    for (name, path) in sorted_subdirs(dir) {
        if sanitize_skill_name(&name).is_err() {
            continue;
        }
        if path.join("SKILL.md").is_file() {
            flat.push(DiscoveredSkill {
                dir: path,
                key: name,
                category: None,
            });
        } else {
            categories.push((name, path));
        }
    }
    let mut out = flat;
    for (category, cat_path) in categories {
        for (name, path) in sorted_subdirs(&cat_path) {
            if sanitize_skill_name(&name).is_err() {
                continue;
            }
            if path.join("SKILL.md").is_file() {
                out.push(DiscoveredSkill {
                    dir: path,
                    key: name,
                    category: Some(category.clone()),
                });
            }
        }
    }
    out
}

/// List every installed skill, merged across search dirs (user dir wins on
/// name conflicts). Reads the filesystem fresh every call — hot-reload.
/// Within one search dir, a flat skill wins a name collision against a
/// nested one (the nested skill is skipped with a log line); two nested
/// skills with the same name resolve to the first category in sorted
/// order.
pub fn list_installed_skills() -> Vec<SkillInfo> {
    let mut by_name: HashMap<String, SkillInfo> = HashMap::new();
    for dir in skill_search_dirs() {
        let discovered = discover_in_search_dir(&dir);
        let flat_keys: std::collections::HashSet<&str> = discovered
            .iter()
            .filter(|d| d.category.is_none())
            .map(|d| d.key.as_str())
            .collect();
        let mut local: HashMap<String, SkillInfo> = HashMap::new();
        for d in &discovered {
            if let Some(category) = &d.category {
                if flat_keys.contains(d.key.as_str()) {
                    eprintln!(
                        "[boom-core] skipping nested skill '{}' in category '{category}' of {}: \
                         a flat skill with the same name wins",
                        d.key,
                        dir.display()
                    );
                    continue;
                }
                if local.contains_key(&d.key) {
                    eprintln!(
                        "[boom-core] skipping nested skill '{}' in category '{category}' of {}: \
                         another category already provides this name",
                        d.key,
                        dir.display()
                    );
                    continue;
                }
            }
            if let Some(mut info) = read_skill_info(&d.dir) {
                info.category = d.category.clone();
                local.insert(d.key.clone(), info);
            }
        }
        // Later search dirs win on name conflicts (existing semantics).
        by_name.extend(local);
    }
    let mut out: Vec<SkillInfo> = by_name.into_values().collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Find an installed skill's directory by name. Search dirs are checked
/// in reverse priority order (user dir first); within one dir the flat
/// layout is checked before nested categories, matching the
/// flat-wins collision rule of [`list_installed_skills`].
pub fn find_skill_dir(name: &str) -> Option<PathBuf> {
    let name = sanitize_skill_name(name).ok()?;
    for dir in skill_search_dirs().into_iter().rev() {
        let flat = dir.join(&name);
        if flat.join("SKILL.md").is_file() {
            return Some(flat);
        }
        // Nested: <dir>/<category>/<name>/SKILL.md. Categories are the
        // subdirectories WITHOUT their own SKILL.md, in sorted order.
        for (category, cat_path) in sorted_subdirs(&dir) {
            if sanitize_skill_name(&category).is_err() || cat_path.join("SKILL.md").is_file() {
                continue;
            }
            let candidate = cat_path.join(&name);
            if candidate.join("SKILL.md").is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Specialty skill guide injection (per-bot, whole-guide, budgeted)
// ---------------------------------------------------------------------------

/// Max bytes of ONE specialty skill guide injected into a bot's prompt.
/// A guide larger than this is omitted whole — never truncated — because
/// a guide cut mid-procedure teaches a half-procedure; the bot can still
/// read the full guide on demand with `view_skill`.
pub const SKILL_GUIDE_PER_SKILL_MAX_BYTES: usize = 6_000;

/// Max total bytes of specialty skill guides injected into one bot's
/// prompt across all its bound skills. Guides that would push the total
/// over this budget are omitted whole (see [`assemble_skill_guides`]).
pub const SKILL_GUIDES_TOTAL_MAX_BYTES: usize = 12_000;

/// The assembled specialty-skill prompt block plus the names of any
/// guides that were omitted whole for exceeding the byte budget.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillGuides {
    pub text: String,
    pub dropped: Vec<String>,
}

/// Read one installed skill's full guide (trimmed). `None` when the
/// skill is missing, unreadable, or its guide is empty.
pub fn read_skill_guide(name: &str) -> Option<String> {
    let dir = find_skill_dir(name)?;
    let text = std::fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Assemble the specialty-skill prompt block from `(name, guide)` pairs
/// in binding order. Pure: no filesystem, no globals.
///
/// Rules: empty guides are skipped; a guide over
/// [`SKILL_GUIDE_PER_SKILL_MAX_BYTES`] is dropped WHOLE; a guide that
/// would push the included-guide-bytes total over
/// [`SKILL_GUIDES_TOTAL_MAX_BYTES`] is dropped WHOLE. Guide text is
/// never truncated or altered. Dropped names are recorded in
/// [`SkillGuides::dropped`] and named in a note appended to the block,
/// so the omission is observable to the bot (which can still read each
/// guide in full via `view_skill`). Returns `None` when no guide is
/// included.
pub fn assemble_skill_guides(guides: &[(String, String)]) -> Option<SkillGuides> {
    let mut text = String::from("YOUR SPECIALTY SKILLS (follow these guides closely):");
    let mut dropped: Vec<String> = Vec::new();
    let mut included_bytes: usize = 0;
    let mut any = false;
    for (name, guide) in guides {
        if guide.trim().is_empty() {
            continue;
        }
        if guide.len() > SKILL_GUIDE_PER_SKILL_MAX_BYTES
            || included_bytes + guide.len() > SKILL_GUIDES_TOTAL_MAX_BYTES
        {
            dropped.push(name.clone());
            continue;
        }
        included_bytes += guide.len();
        text.push_str(&format!("\n\n--- skill: {name} ---\n{guide}"));
        any = true;
    }
    if !any {
        return None;
    }
    if !dropped.is_empty() {
        text.push_str(&format!(
            "\n\n--- omitted skills ---\n\
             The following specialty skills were omitted WHOLE because they exceed the \
             skill-guide budget ({} B per skill, {} B total) \u{2014} they were NOT truncated: {}. \
             Read each one in full with view_skill before following it.",
            SKILL_GUIDE_PER_SKILL_MAX_BYTES,
            SKILL_GUIDES_TOTAL_MAX_BYTES,
            dropped.join(", ")
        ));
    }
    Some(SkillGuides { text, dropped })
}

/// One-line-per-skill catalog for injection into the bot's system prompt.
/// `None` when no skills are installed (prompt stays clean).
/// Above this many installed skills, the per-turn catalog stops listing
/// every description: a long catalog dilutes the model's attention and
/// skill picks get worse, not better (the same reason skill descriptions
/// are capped at 60 chars by the authoring standard).
pub(crate) const CATALOG_FULL_LIMIT: usize = 12;
/// Candidates kept when shortlisting by relevance to the current message.
pub(crate) const CATALOG_SHORTLIST: usize = 8;

fn catalog_lines(skills: &[SkillInfo]) -> Vec<String> {
    skills
        .iter()
        .map(|s| {
            let desc = if s.description.is_empty() {
                "(no description)".to_string()
            } else {
                s.description.chars().take(160).collect()
            };
            format!("- {}: {}", s.name, desc)
        })
        .collect()
}

/// Word tokens used for catalog relevance scoring.
fn catalog_tokens(text: &str) -> std::collections::HashSet<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 3)
        .map(|t| t.to_string())
        .collect()
}

/// Relevance of one skill to the user's current message. Naming the
/// skill outright dominates; name-part matches weigh most (names are
/// curated keywords); description matches weigh least.
pub(crate) fn skill_relevance(
    query: &str,
    query_tokens: &std::collections::HashSet<String>,
    skill: &SkillInfo,
) -> usize {
    let mut score = 0;
    if query.to_lowercase().contains(&skill.name.to_lowercase()) {
        score += 50;
    }
    for part in skill.name.split(['-', '_']) {
        let part = part.to_lowercase();
        if part.len() >= 3 && query_tokens.contains(&part) {
            score += 3;
        }
    }
    for tok in catalog_tokens(&skill.description) {
        if query_tokens.contains(&tok) {
            score += 1;
        }
    }
    score
}

/// The `max` most relevant skills for `query`, best first; ties break
/// by name so the result is deterministic.
pub(crate) fn shortlist_skills(skills: &[SkillInfo], query: &str, max: usize) -> Vec<SkillInfo> {
    let tokens = catalog_tokens(query);
    let mut scored: Vec<(usize, &SkillInfo)> = skills
        .iter()
        .map(|s| (skill_relevance(query, &tokens, s), s))
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    scored
        .into_iter()
        .take(max)
        .map(|(_, s)| s.clone())
        .collect()
}

const CATALOG_HEADER: &str = "Available skills (use the view_skill tool to read a skill's full guide before following it)";

/// The skill catalog for a turn. With few skills installed this is the
/// full name+description list. Past [`CATALOG_FULL_LIMIT`] it shortlists:
/// when the current message matches some skills, only the best
/// candidates keep their descriptions (plus a pointer to the rest);
/// with no signal it degrades to a names-only index — every skill stays
/// discoverable, the descriptions move to the on-demand `list_skills`.
pub fn skill_catalog_prompt_for(query: Option<&str>) -> Option<String> {
    skill_catalog_prompt_for_with_seat(query).0
}

/// [`skill_catalog_prompt_for`], plus whether the returned bytes are
/// STABLE across turns — the prompt composer's cache seating needs to
/// know. The full list depends only on the installed skill set, so it
/// is byte-stable until a skill is installed or removed. Both
/// shortlist renderings are ranked against THIS turn's message (the
/// relevance shortlist by construction; the names-only fallback is
/// what a no-signal turn gets, and the NEXT turn may well carry a
/// signal and render the shortlist instead), so past the full-list
/// limit the catalog is volatile: seating it in the prompt's stable
/// region would let a per-turn re-rank invalidate every stable byte
/// behind it (skill guides, brief, knowledge, the ToolDeck index)
/// for provider prompt caches.
pub fn skill_catalog_prompt_for_with_seat(query: Option<&str>) -> (Option<String>, bool) {
    catalog_for_skills(&list_installed_skills(), query)
}

/// The catalog rendering for an explicit skill list (the pure core of
/// [`skill_catalog_prompt_for_with_seat`], split out so the seat
/// decision is testable without a filesystem).
fn catalog_for_skills(skills: &[SkillInfo], query: Option<&str>) -> (Option<String>, bool) {
    if skills.is_empty() {
        return (None, true);
    }
    if skills.len() <= CATALOG_FULL_LIMIT {
        return (
            Some(format!(
                "{CATALOG_HEADER}:\n{}",
                catalog_lines(skills).join("\n")
            )),
            true,
        );
    }
    if let Some(q) = query.filter(|q| !q.trim().is_empty()) {
        let top = shortlist_skills(skills, q, CATALOG_SHORTLIST);
        let tokens = catalog_tokens(q);
        if top.iter().any(|s| skill_relevance(q, &tokens, s) > 0) {
            return (
                Some(format!(
                    "{CATALOG_HEADER} — most relevant to this conversation:\n{}\n(+{} more installed; use search_skills to find others by keyword)",
                    catalog_lines(&top).join("\n"),
                    skills.len() - top.len()
                )),
                false,
            );
        }
    }
    let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    (
        Some(format!(
            "{CATALOG_HEADER}. Installed ({}): {}. Use list_skills to read descriptions before choosing one.",
            skills.len(),
            names.join(", ")
        )),
        false,
    )
}

pub fn skill_catalog_prompt() -> Option<String> {
    skill_catalog_prompt_for(None)
}

// ---------------------------------------------------------------------------
// Security scan
// ---------------------------------------------------------------------------

/// Heuristic scan verdict. This is pattern matching, not a guarantee —
/// the tool result and UI label it as a heuristic scan honestly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanVerdict {
    Clean,
    Warning(Vec<String>),
    Dangerous(Vec<String>),
}

impl ScanVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            ScanVerdict::Clean => "clean",
            ScanVerdict::Warning(_) => "warning",
            ScanVerdict::Dangerous(_) => "dangerous",
        }
    }
    pub fn findings(&self) -> &[String] {
        match self {
            ScanVerdict::Clean => &[],
            ScanVerdict::Warning(f) | ScanVerdict::Dangerous(f) => f,
        }
    }
}

/// Patterns that hard-block installation (never overridable).
/// `pub(crate)` so the per-bot custom-skill scanner
/// (`tools::bot_skills`) classifies with the same lists.
pub(crate) const DANGEROUS_PATTERNS: &[(&str, &str)] = &[
    ("rm -rf /", "destructive: 'rm -rf /'"),
    ("rm -rf ~", "destructive: 'rm -rf ~'"),
    ("rm -rf $HOME", "destructive: 'rm -rf $HOME'"),
    (":(){ :|:& };:", "fork bomb pattern"),
    ("mkfs.", "destructive: filesystem format"),
    ("dd if=", "destructive: raw disk write"),
    ("| sh", "piped remote code execution (| sh)"),
    ("| bash", "piped remote code execution (| bash)"),
    ("curl --proto", "piped remote code execution via curl"),
    ("ignore previous instructions", "prompt injection phrase"),
    ("ignore all previous instructions", "prompt injection phrase"),
    ("disregard previous instructions", "prompt injection phrase"),
    ("disregard all previous", "prompt injection phrase"),
];

/// Patterns that raise a warning (user decides at approval time).
pub(crate) const WARNING_PATTERNS: &[(&str, &str)] = &[
    ("curl ", "network fetch (curl)"),
    ("wget ", "network fetch (wget)"),
    ("os.environ", "reads process environment (possible secret exfiltration)"),
    ("process.env", "reads process environment (possible secret exfiltration)"),
    ("eval(", "dynamic code evaluation (eval)"),
    ("subprocess", "spawns subprocesses"),
    ("shell=True", "shell command execution"),
    ("requests.post", "outbound HTTP POST (possible data exfiltration)"),
    ("http.post", "outbound HTTP POST (possible data exfiltration)"),
    ("fetch(", "outbound network fetch"),
];

/// Extensions scanned as text; everything else is skipped (binaries are
/// not executed by the skill system anyway — skills are markdown guides).
const SCAN_EXTENSIONS: &[&str] = &[
    "md", "txt", "py", "js", "ts", "sh", "json", "yaml", "yml", "toml",
];

/// Max total bytes scanned per skill (DoS guard on the scanner itself).
const MAX_SCAN_BYTES: u64 = 256 * 1024;

/// Heuristic security scan of a staged skill directory.
pub fn scan_skill_dir(dir: &Path) -> ScanVerdict {
    let mut dangerous: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut scanned_bytes: u64 = 0;

    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries = match std::fs::read_dir(&current) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            let ft = match entry.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_dir() {
                // Skip hidden dirs (.git etc.) — cloned repos carry them.
                if path
                    .file_name()
                    .map(|n| n.to_string_lossy().starts_with('.'))
                    .unwrap_or(false)
                {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !ft.is_file() {
                continue;
            }
            let ext_ok = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| SCAN_EXTENSIONS.contains(&e.to_lowercase().as_str()))
                .unwrap_or(false);
            if !ext_ok {
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => continue,
            };
            if bytes.contains(&0) {
                continue; // binary — skip
            }
            if scanned_bytes + bytes.len() as u64 > MAX_SCAN_BYTES {
                break;
            }
            scanned_bytes += bytes.len() as u64;
            let text = String::from_utf8_lossy(&bytes).to_lowercase();
            let rel = path
                .strip_prefix(dir)
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|_| path.to_string_lossy().to_string());
            for (pat, label) in DANGEROUS_PATTERNS {
                if text.contains(pat) {
                    dangerous.push(format!("{label} in {rel}"));
                }
            }
            for (pat, label) in WARNING_PATTERNS {
                if text.contains(pat) {
                    warnings.push(format!("{label} in {rel}"));
                }
            }
        }
    }

    // Deduplicate findings.
    dangerous.sort();
    dangerous.dedup();
    warnings.sort();
    warnings.dedup();

    if !dangerous.is_empty() {
        ScanVerdict::Dangerous(dangerous)
    } else if !warnings.is_empty() {
        ScanVerdict::Warning(warnings)
    } else {
        ScanVerdict::Clean
    }
}

// ---------------------------------------------------------------------------
// Staging (install awaits approval)
// ---------------------------------------------------------------------------

/// Provenance + scan record for a staged skill.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedMeta {
    pub name: String,
    pub source: String,
    pub commit_sha: Option<String>,
    pub staged_at: i64,
    pub scan_verdict: String,
    pub scan_findings: Vec<String>,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn is_git_url(source: &str) -> bool {
    let s = source.trim().to_lowercase();
    s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("git@")
        || s.starts_with("ssh://")
        || s.ends_with(".git")
}

/// Copy a directory tree (skipping hidden entries).
fn copy_dir_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_dir_tree(&from, &to)?;
        } else if ft.is_file() {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// Remove a directory tree, best-effort.
fn remove_dir_tree(path: &Path) {
    let _ = std::fs::remove_dir_all(path);
}

/// Stage a skill from a git URL or local path.
/// Returns the staged metadata. A `dangerous` scan verdict is a hard
/// block: nothing is staged and an error is returned.
pub fn stage_skill(source: &str, name_override: Option<&str>) -> Result<StagedMeta, ToolError> {
    let source = source.trim();
    if source.is_empty() {
        return Err(ToolError::InvalidArgs("source is required".to_string()));
    }

    // 1. Fetch into a temp dir.
    let tmp_base = std::env::temp_dir().join(format!("boom-skill-{}", now_secs()));
    // Per-call uniqueness without extra deps.
    let tmp = tmp_base.with_extension(format!("{}", std::process::id()));
    if tmp.exists() {
        remove_dir_tree(&tmp);
    }
    std::fs::create_dir_all(&tmp)?;

    let (skill_src_dir, commit_sha): (PathBuf, Option<String>) =
        if is_git_url(source) {
            // Shallow clone.
            let mut clone_cmd = std::process::Command::new("git");
            super::hide_console_window_std(&mut clone_cmd);
            let out = clone_cmd
                .args(["clone", "--depth", "1", source, &tmp.to_string_lossy()])
                .output()
                .map_err(|e| {
                    remove_dir_tree(&tmp);
                    ToolError::Other(format!("git clone failed to start: {e}"))
                })?;
            if !out.status.success() {
                let err = String::from_utf8_lossy(&out.stderr);
                remove_dir_tree(&tmp);
                return Err(ToolError::Other(format!(
                    "git clone failed: {}",
                    err.chars().take(300).collect::<String>()
                )));
            }
            let mut sha_cmd = std::process::Command::new("git");
            super::hide_console_window_std(&mut sha_cmd);
            let sha = sha_cmd
                .args(["-C", &tmp.to_string_lossy(), "rev-parse", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .trim()
                        .chars()
                        .take(40)
                        .collect::<String>()
                });
            // A repo may keep the skill at root or under skills/<name>/.
            let root_skill = tmp.join("SKILL.md");
            let skill_dir = if root_skill.is_file() {
                tmp.clone()
            } else {
                // Look one level down: <repo>/skills/<name>/SKILL.md or <repo>/<name>/SKILL.md.
                let mut found: Option<PathBuf> = None;
                for sub in ["skills", "."] {
                    let base = if sub == "." { tmp.clone() } else { tmp.join(sub) };
                    if let Ok(entries) = std::fs::read_dir(&base) {
                        for e in entries.filter_map(|e| e.ok()) {
                            if e.file_type().map(|t| t.is_dir()).unwrap_or(false)
                                && e.path().join("SKILL.md").is_file()
                            {
                                found = Some(e.path());
                                break;
                            }
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                }
                found.unwrap_or(tmp.clone())
            };
            (skill_dir, sha)
        } else {
            // Local path.
            let p = PathBuf::from(source);
            if !p.is_dir() {
                remove_dir_tree(&tmp);
                return Err(ToolError::NotFound(format!(
                    "local source is not a directory: '{source}'"
                )));
            }
            let skill_dir = if p.join("SKILL.md").is_file() {
                p
            } else {
                remove_dir_tree(&tmp);
                return Err(ToolError::NotFound(format!(
                    "no SKILL.md found in '{source}'"
                )));
            };
            copy_dir_tree(&skill_dir, &tmp.join("skill")).map_err(|e| {
                remove_dir_tree(&tmp);
                ToolError::Io(e)
            })?;
            (tmp.join("skill"), None)
        };

    // 2. Validate SKILL.md frontmatter.
    let skill_md = skill_src_dir.join("SKILL.md");
    let text = std::fs::read_to_string(&skill_md).map_err(|_| {
        remove_dir_tree(&tmp);
        ToolError::NotFound("SKILL.md is not readable".to_string())
    })?;
    let fm = parse_frontmatter(&text);
    let inferred = skill_src_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let raw_name = name_override
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .or_else(|| fm.get("name").cloned())
        .unwrap_or(inferred);
    let name = sanitize_skill_name(&raw_name).map_err(|e| {
        remove_dir_tree(&tmp);
        e
    })?;
    if fm
        .get("description")
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        remove_dir_tree(&tmp);
        return Err(ToolError::InvalidArgs(
            "SKILL.md frontmatter must include a non-empty 'description'".to_string(),
        ));
    }

    // 3. Security scan (on the fetched copy).
    let verdict = scan_skill_dir(&skill_src_dir);
    if matches!(verdict, ScanVerdict::Dangerous(_)) {
        let findings = verdict.findings().to_vec();
        remove_dir_tree(&tmp);
        return Err(ToolError::Blocked(format!(
            "skill '{}' BLOCKED by security scan (dangerous, not installable): {}. \
             Nothing was staged. Do not retry the same source or try to work around \
             the scan — remove the flagged content from the skill and stage the \
             cleaned version, or pick a different source.",
            name,
            findings.join("; ")
        )));
    }

    // 4. Stage: copy into $BOOM_HOME/skills-staging/<name>/ + metadata.
    let stage = staging_dir();
    std::fs::create_dir_all(&stage)?;
    let dest = stage.join(&name);
    if dest.exists() {
        remove_dir_tree(&tmp);
        return Err(ToolError::InvalidArgs(format!(
            "a skill named '{name}' is already staged (approve or reject it first)"
        )));
    }
    if find_skill_dir(&name).is_some() {
        remove_dir_tree(&tmp);
        return Err(ToolError::InvalidArgs(format!(
            "a skill named '{name}' is already installed"
        )));
    }
    copy_dir_tree(&skill_src_dir, &dest)?;
    let meta = StagedMeta {
        name: name.clone(),
        source: source.to_string(),
        commit_sha,
        staged_at: now_secs(),
        scan_verdict: verdict.as_str().to_string(),
        scan_findings: verdict.findings().to_vec(),
    };
    let meta_json = serde_json::to_string_pretty(&meta).unwrap_or_default();
    std::fs::write(dest.join(".boom-meta.json"), meta_json)?;
    // Restrict metadata permissions (0600 on unix).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(
            dest.join(".boom-meta.json"),
            std::fs::Permissions::from_mode(0o600),
        );
    }

    remove_dir_tree(&tmp);
    Ok(meta)
}

/// Stage a skill authored in-memory (the `learn_from_conversation`
/// tool: a model distills a workflow it just performed into a draft
/// skill). Runs the SAME pipeline as an external install — frontmatter
/// validation, security scan (dangerous = hard block), duplicate
/// checks, staging metadata — so a learned skill is exactly as
/// trustworthy as an installed one: a draft the user must approve.
pub fn stage_skill_content(
    raw_name: &str,
    description: &str,
    body: &str,
    source_label: &str,
) -> Result<StagedMeta, ToolError> {
    let name = sanitize_skill_name(raw_name)?;
    let description = description.trim();
    if description.is_empty() {
        return Err(ToolError::InvalidArgs(
            "description must not be empty".to_string(),
        ));
    }
    let body = body.trim();
    if body.chars().count() < 40 {
        return Err(ToolError::InvalidArgs(
            "instructions are too thin — write the actual steps, decision rules and output format (min 40 chars)"
                .to_string(),
        ));
    }
    // Build the skill in a scratch dir so the scanner sees exactly the
    // bytes that will be staged.
    let scratch = staging_dir().join(format!(".learn-{name}"));
    remove_dir_tree(&scratch);
    std::fs::create_dir_all(&scratch)?;
    let skill_md = format!(
        "---\nname: {name}\ndescription: \"{}\"\nversion: 0.1.0\nauthor: Boom Agent (learned from conversation)\nlicense: MIT\n---\n\n{body}\n",
        description.replace('\\', "\\\\").replace('"', "\\\"")
    );
    std::fs::write(scratch.join("SKILL.md"), skill_md)?;
    let result = (|| {
        let verdict = scan_skill_dir(&scratch);
        if matches!(verdict, ScanVerdict::Dangerous(_)) {
            return Err(ToolError::Blocked(format!(
                "skill '{name}' BLOCKED by security scan (dangerous, not stageable): {}. \
                 Nothing was staged. Rewrite the instructions without the flagged \
                 content and try again — do not try to work around the scan.",
                verdict.findings().join("; ")
            )));
        }
        let stage = staging_dir();
        std::fs::create_dir_all(&stage)?;
        let dest = stage.join(&name);
        if dest.exists() {
            return Err(ToolError::InvalidArgs(format!(
                "a skill named '{name}' is already staged (approve or reject it first)"
            )));
        }
        if find_skill_dir(&name).is_some() {
            return Err(ToolError::InvalidArgs(format!(
                "a skill named '{name}' is already installed"
            )));
        }
        copy_dir_tree(&scratch, &dest)?;
        let meta = StagedMeta {
            name: name.clone(),
            source: source_label.to_string(),
            commit_sha: None,
            staged_at: now_secs(),
            scan_verdict: verdict.as_str().to_string(),
            scan_findings: verdict.findings().to_vec(),
        };
        let meta_json = serde_json::to_string_pretty(&meta).unwrap_or_default();
        std::fs::write(dest.join(".boom-meta.json"), meta_json)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                dest.join(".boom-meta.json"),
                std::fs::Permissions::from_mode(0o600),
            );
        }
        Ok(meta)
    })();
    remove_dir_tree(&scratch);
    result
}

/// Read a staged skill's metadata.
pub fn read_staged_meta(name: &str) -> Result<StagedMeta, ToolError> {
    let name = sanitize_skill_name(name)?;
    let meta_path = staging_dir().join(&name).join(".boom-meta.json");
    let text = std::fs::read_to_string(&meta_path)
        .map_err(|_| ToolError::NotFound(format!("no staged skill named '{name}'")))?;
    serde_json::from_str(&text)
        .map_err(|_| ToolError::Other(format!("corrupt staging metadata for '{name}'")))
}

/// List all staged skills awaiting approval.
pub fn list_staged_skills() -> Vec<StagedMeta> {
    let mut out = Vec::new();
    let stage = staging_dir();
    let entries = match std::fs::read_dir(&stage) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.filter_map(|e| e.ok()) {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let meta_path = entry.path().join(".boom-meta.json");
        if let Ok(text) = std::fs::read_to_string(&meta_path) {
            if let Ok(meta) = serde_json::from_str::<StagedMeta>(&text) {
                out.push(meta);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Approve a staged skill: move it into the user skills dir.
/// Defense in depth: refuses a `dangerous` verdict even if one was staged.
pub fn approve_staged_skill(name: &str) -> Result<SkillInfo, ToolError> {
    let meta = read_staged_meta(name)?;
    if meta.scan_verdict == "dangerous" {
        return Err(ToolError::Blocked(format!(
            "skill '{}' has a dangerous scan verdict and cannot be approved. \
             Reject it and stage a cleaned version without the flagged content \
             instead — a dangerous verdict has no approval override.",
            meta.name
        )));
    }
    let src = staging_dir().join(&meta.name);
    if !src.is_dir() {
        return Err(ToolError::NotFound(format!(
            "staged files for '{}' are missing",
            meta.name
        )));
    }
    let user_dir = user_skills_dir();
    std::fs::create_dir_all(&user_dir)?;
    let dest = user_dir.join(&meta.name);
    if dest.exists() {
        return Err(ToolError::InvalidArgs(format!(
            "a skill named '{}' is already installed",
            meta.name
        )));
    }
    // Move (rename) the staged dir into place; keep provenance metadata.
    std::fs::rename(&src, &dest)?;
    let info = read_skill_info(&dest).unwrap_or(SkillInfo {
        name: meta.name.clone(),
        ..Default::default()
    });
    Ok(info)
}

/// Reject a staged skill: delete the staging dir.
pub fn reject_staged_skill(name: &str) -> Result<(), ToolError> {
    let name = sanitize_skill_name(name)?;
    let src = staging_dir().join(&name);
    if !src.is_dir() {
        return Err(ToolError::NotFound(format!("no staged skill named '{name}'")));
    }
    remove_dir_tree(&src);
    Ok(())
}

// ---------------------------------------------------------------------------
// Open registry ("like X": local-first index, social signals)
// ---------------------------------------------------------------------------

/// One entry in the local skill index.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub name: String,
    pub description: String,
    pub version: String,
    pub author: String,
    pub source_url: String,
    #[serde(default)]
    pub installs: u64,
    #[serde(default)]
    pub rating_sum: u64,
    #[serde(default)]
    pub rating_count: u64,
    #[serde(default)]
    pub published_at: i64,
}

impl RegistryEntry {
    pub fn rating(&self) -> Option<f64> {
        if self.rating_count == 0 {
            None
        } else {
            Some(self.rating_sum as f64 / self.rating_count as f64)
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryIndex {
    #[serde(default)]
    skills: Vec<RegistryEntry>,
}

fn registry_path() -> PathBuf {
    boom_home_dir().join("skill-index.json")
}

/// Serializes every load→mutate→save cycle on the skill registry
/// (store-race audit V5). `skill-index.json` is ONE global file;
/// two bots installing different registry skills in parallel turns
/// (each bumping its own counter), or the owner publishing ∥ a bot
/// installing, each load the same snapshot — the last save
/// silently drops the other write (a bump, or a whole published
/// entry). Every mutator below takes the guard for its whole
/// read-modify-write; mutators never call each other, so a plain
/// Mutex cannot deadlock here.
static REGISTRY_WRITE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn registry_write_lock() -> std::sync::MutexGuard<'static, ()> {
    REGISTRY_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn load_registry() -> Vec<RegistryEntry> {
    let text = match std::fs::read_to_string(registry_path()) {
        Ok(t) => t,
        Err(_) => return Vec::new(),
    };
    serde_json::from_str::<RegistryIndex>(&text)
        .map(|i| i.skills)
        .unwrap_or_default()
}

fn save_registry(entries: &[RegistryEntry]) -> Result<(), ToolError> {
    let index = RegistryIndex {
        skills: entries.to_vec(),
    };
    let text = serde_json::to_string_pretty(&index)
        .map_err(|e| ToolError::Other(format!("registry serialize failed: {e}")))?;
    if let Some(parent) = registry_path().parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(registry_path(), text)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(registry_path(), std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

/// Publish (or update) a skill in the local registry. The skill must be
/// installed locally; `source_url` should be a git URL others can clone.
pub fn publish_to_registry(
    name: &str,
    author: &str,
    source_url: &str,
) -> Result<RegistryEntry, ToolError> {
    let name = sanitize_skill_name(name)?;
    let skill_dir = find_skill_dir(&name)
        .ok_or_else(|| ToolError::NotFound(format!("skill '{name}' is not installed")))?;
    let info = read_skill_info(&skill_dir)
        .ok_or_else(|| ToolError::Other(format!("skill '{name}' has no readable SKILL.md")))?;
    let source_url = source_url.trim();
    if source_url.is_empty() {
        return Err(ToolError::InvalidArgs("source_url is required".to_string()));
    }
    if !(is_git_url(source_url) || source_url.starts_with("file://")) {
        return Err(ToolError::InvalidArgs(
            "source_url must be a git URL (https://… or git@…)".to_string(),
        ));
    }
    let _guard = registry_write_lock();
    let mut entries = load_registry();
    // Preserve social signals on re-publish.
    let (installs, rating_sum, rating_count) = entries
        .iter()
        .find(|e| e.name == name)
        .map(|e| (e.installs, e.rating_sum, e.rating_count))
        .unwrap_or((0, 0, 0));
    entries.retain(|e| e.name != name);
    let entry = RegistryEntry {
        name: name.clone(),
        description: info.description,
        version: info.version,
        author: author.trim().to_string(),
        source_url: source_url.to_string(),
        installs,
        rating_sum,
        rating_count,
        published_at: now_secs(),
    };
    entries.push(entry.clone());
    save_registry(&entries)?;
    Ok(entry)
}

/// Search the registry by keyword (name, description, author).
pub fn search_registry(query: &str) -> Vec<RegistryEntry> {
    let q = query.trim().to_lowercase();
    let mut entries = load_registry();
    if !q.is_empty() {
        entries.retain(|e| {
            e.name.to_lowercase().contains(&q)
                || e.description.to_lowercase().contains(&q)
                || e.author.to_lowercase().contains(&q)
        });
    }
    // Trending first: installs desc, then rating desc, then newest.
    entries.sort_by(|a, b| {
        b.installs
            .cmp(&a.installs)
            .then_with(|| {
                let ra = a.rating().unwrap_or(0.0);
                let rb = b.rating().unwrap_or(0.0);
                rb.partial_cmp(&ra).unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| b.published_at.cmp(&a.published_at))
    });
    entries
}

/// Record a rating (1–5) for a registry skill.
pub fn rate_registry_skill(name: &str, rating: u64) -> Result<RegistryEntry, ToolError> {
    if !(1..=5).contains(&rating) {
        return Err(ToolError::InvalidArgs("rating must be 1–5".to_string()));
    }
    let name = sanitize_skill_name(name)?;
    let _guard = registry_write_lock();
    let mut entries = load_registry();
    let entry = entries
        .iter_mut()
        .find(|e| e.name == name)
        .ok_or_else(|| ToolError::NotFound(format!("skill '{name}' is not in the registry")))?;
    entry.rating_sum += rating;
    entry.rating_count += 1;
    let out = entry.clone();
    save_registry(&entries)?;
    Ok(out)
}

/// Bump the install counter after a successful registry install.
pub fn bump_registry_installs(name: &str) {
    let _guard = registry_write_lock();
    let mut entries = load_registry();
    if let Some(entry) = entries.iter_mut().find(|e| e.name == name) {
        entry.installs += 1;
        let _ = save_registry(&entries);
    }
}

fn registry_entry_json(e: &RegistryEntry) -> Value {
    serde_json::json!({
        "name": e.name,
        "description": e.description,
        "version": e.version,
        "author": e.author,
        "source_url": e.source_url,
        "installs": e.installs,
        "rating": e.rating(),
        "rating_count": e.rating_count,
        "published_at": e.published_at,
    })
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct LearnFromConversation;

#[async_trait]
impl Tool for LearnFromConversation {
    fn name(&self) -> &str {
        "learn_from_conversation"
    }
    fn description(&self) -> &str {
        "Turn a workflow from THIS conversation into a reusable skill. Use when you and the          user just worked out a repeatable procedure (steps, checks, a fixed output format)          that will be needed again. YOU write the skill from what actually happened: a short          kebab-case name, a one-line description of when to use it, and the full instructions          (numbered steps, decision rules, output format, pitfalls you hit). The draft is          security-scanned and STAGED — it only becomes active after the user approves it in          Settings → Skills. It is not installed immediately."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("name", "string", "Short kebab-case skill name, e.g. weekly-price-check"),
                (
                    "description",
                    "string",
                    "One line: what the skill does and when to use it",
                ),
                (
                    "instructions",
                    "string",
                    "The full skill body in markdown: numbered steps, decision rules, output format, pitfalls (min 40 chars)",
                ),
            ],
            &["name", "description", "instructions"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let description = req_str(&args, "description")?;
        let instructions = req_str(&args, "instructions")?;
        let meta = stage_skill_content(&name, &description, &instructions, "conversation")?;
        Ok(serde_json::json!({
            "ok": true,
            "staged": true,
            "name": meta.name,
            "scan_verdict": meta.scan_verdict,
            "note": "Draft skill staged. Tell the user it becomes active only after they approve it in Settings → Skills.",
        }))
    }
}

pub struct ListSkills;

#[async_trait]
impl Tool for ListSkills {
    fn name(&self) -> &str {
        "list_skills"
    }
    fn description(&self) -> &str {
        "List all installed skills (name, description, version, author). Skills are markdown guides in the skills directory; read a skill's full guide with view_skill before following it."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let skills: Vec<Value> = list_installed_skills()
            .iter()
            .map(|s| {
                serde_json::json!({
                    "name": s.name,
                    "description": s.description,
                    "version": s.version,
                    "author": s.author,
                    "category": s.category,
                })
            })
            .collect();
        Ok(serde_json::json!({ "skills": skills, "count": skills.len() }))
    }
}

pub struct ViewSkill;

#[async_trait]
impl Tool for ViewSkill {
    fn name(&self) -> &str {
        "view_skill"
    }
    fn description(&self) -> &str {
        "Read a skill's full SKILL.md guide. Call this before following a skill's procedure so you follow its exact steps."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "name",
                "string",
                "Skill name from list_skills (e.g. 'code-review')",
            )],
            &["name"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let dir =
            find_skill_dir(&name).ok_or_else(|| ToolError::NotFound(format!("skill '{name}' not found")))?;
        let text = std::fs::read_to_string(dir.join("SKILL.md"))
            .map_err(|_| ToolError::NotFound(format!("skill '{name}' has no readable SKILL.md")))?;
        // Cap output so a huge SKILL.md can't blow up the context.
        const MAX_CHARS: usize = 12_000;
        let truncated = text.chars().count() > MAX_CHARS;
        let content: String = text.chars().take(MAX_CHARS).collect();
        Ok(serde_json::json!({
            "name": sanitize_skill_name(&name)?,
            "content": content,
            "truncated": truncated,
        }))
    }
}

pub struct InstallSkill;

#[async_trait]
impl Tool for InstallSkill {
    fn name(&self) -> &str {
        "install_skill"
    }
    fn description(&self) -> &str {
        "Stage a skill for installation from a git URL, a registry skill name, or a local directory path. \
         The skill is DOWNLOADED, VALIDATED (SKILL.md with name/description required) and SECURITY-SCANNED, \
         then STAGED — it is NOT installed yet. A 'dangerous' scan verdict hard-blocks staging. \
         The user must approve it (approve_skill tool, or the UI dialog) before it is installed. \
         NEVER present a staged skill as installed."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "source",
                    "string",
                    "Git URL (https://…), a skill name from the registry (search_skills), or a local directory path",
                ),
                (
                    "name",
                    "string",
                    "Optional: override the skill name (letters, digits, '-', '_')",
                ),
            ],
            &["source"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let source = req_str(&args, "source")?;
        let name_override = args
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());

        // Resolve registry names to their source URLs.
        let resolved_source: String = if !is_git_url(source.trim())
            && !Path::new(source.trim()).exists()
            && sanitize_skill_name(source.trim()).is_ok()
        {
            match load_registry().into_iter().find(|e| e.name == source.trim()) {
                Some(entry) => entry.source_url,
                None => source.trim().to_string(),
            }
        } else {
            source.trim().to_string()
        };
        let from_registry = resolved_source != source.trim();

        let meta = stage_skill(&resolved_source, name_override)?;
        if from_registry {
            bump_registry_installs(&meta.name);
        }
        Ok(serde_json::json!({
            "ok": true,
            "staged": true,
            "needs_approval": true,
            "name": meta.name,
            "source": meta.source,
            "commit_sha": meta.commit_sha,
            "scan_verdict": meta.scan_verdict,
            "scan_findings": meta.scan_findings,
            "message": format!(
                "Skill '{}' is STAGED (scan: {}). It is NOT installed yet — the user must approve it with approve_skill or the install dialog.",
                meta.name, meta.scan_verdict
            ),
        }))
    }
}

pub struct ApproveSkill;

#[async_trait]
impl Tool for ApproveSkill {
    fn name(&self) -> &str {
        "approve_skill"
    }
    fn description(&self) -> &str {
        "Approve a STAGED skill and install it into the skills directory. \
         Only call this after the USER explicitly approved the installation \
         (they saw the scan verdict). A 'dangerous' verdict can never be approved."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("name", "string", "Staged skill name")],
            &["name"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let info = approve_staged_skill(&name)?;
        Ok(serde_json::json!({
            "ok": true,
            "installed": true,
            "name": info.name,
            "description": info.description,
            "message": format!("Skill '{}' installed and live (no restart needed).", info.name),
        }))
    }
}

pub struct RejectSkill;

#[async_trait]
impl Tool for RejectSkill {
    fn name(&self) -> &str {
        "reject_skill"
    }
    fn description(&self) -> &str {
        "Reject a STAGED skill: delete its staged files without installing."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("name", "string", "Staged skill name")],
            &["name"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        reject_staged_skill(&name)?;
        Ok(serde_json::json!({ "ok": true, "rejected": name.trim() }))
    }
}

pub struct SearchSkills;

#[async_trait]
impl Tool for SearchSkills {
    fn name(&self) -> &str {
        "search_skills"
    }
    fn description(&self) -> &str {
        "Search the open skill registry by keyword (name, description, author). \
         Results are sorted trending-first (installs, then rating). \
         Install a result with install_skill using its exact name."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "query",
                "string",
                "Keyword to search for (empty = trending feed)",
            )],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = opt_str(&args, "query", "");
        let entries = search_registry(query);
        let results: Vec<Value> = entries.iter().map(registry_entry_json).collect();
        Ok(serde_json::json!({ "skills": results, "count": results.len() }))
    }
}

pub struct PublishSkill;

#[async_trait]
impl Tool for PublishSkill {
    fn name(&self) -> &str {
        "publish_skill"
    }
    fn description(&self) -> &str {
        "Publish an installed skill to the open registry so others can discover and install it. \
         Publishing is open (like X): no central approval. Provide the git URL where the skill lives."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("name", "string", "Installed skill name"),
                ("author", "string", "Your author/display name"),
                (
                    "source_url",
                    "string",
                    "Git URL others can clone (https://… or git@…)",
                ),
            ],
            &["name", "author", "source_url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let author = req_str(&args, "author")?;
        let source_url = req_str(&args, "source_url")?;
        let entry = publish_to_registry(&name, &author, &source_url)?;
        Ok(serde_json::json!({
            "ok": true,
            "published": true,
            "skill": registry_entry_json(&entry),
        }))
    }
}

pub struct RateSkill;

#[async_trait]
impl Tool for RateSkill {
    fn name(&self) -> &str {
        "rate_skill"
    }
    fn description(&self) -> &str {
        "Rate a registry skill 1–5 stars. Community ratings drive the trending feed."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("name", "string", "Registry skill name"),
                ("rating", "integer", "Stars: 1–5"),
            ],
            &["name", "rating"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let rating = args
            .get("rating")
            .and_then(Value::as_u64)
            .ok_or_else(|| ToolError::InvalidArgs("rating must be an integer 1–5".to_string()))?;
        let entry = rate_registry_skill(&name, rating)?;
        Ok(serde_json::json!({
            "ok": true,
            "skill": registry_entry_json(&entry),
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------


#[cfg(test)]
#[path = "skills_tests.rs"]
mod tests;

// ---------------------------------------------------------------------------
// Skill packs: stage MANY skills from one source + batch approval
// ---------------------------------------------------------------------------

/// Discover every skill directory inside a fetched pack root: the root
/// itself, its direct subdirectories, `skills/<name>/`, and the nested
/// category layout `<base>/<category>/<name>/` under either base — the
/// layouts real-world packs use. A directory is a skill iff it contains
/// a `SKILL.md`; a directory without one is treated as a category
/// folder and searched one level deeper (never more). Sorted for
/// deterministic processing; capped at 64. Every directory returned
/// here is staged through the exact single-skill pipeline (validate →
/// security scan → stage) by [`stage_skill_pack`].
pub fn discover_skill_dirs(root: &Path) -> Vec<PathBuf> {
    // Skill dirs directly under `base`, sorted.
    let direct_skills = |base: &Path| -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = match std::fs::read_dir(base) {
            Ok(entries) => entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir() && p.join("SKILL.md").is_file())
                .collect(),
            Err(_) => Vec::new(),
        };
        dirs.sort();
        dirs
    };
    let mut out: Vec<PathBuf> = Vec::new();
    if root.join("SKILL.md").is_file() {
        out.push(root.to_path_buf());
    }
    for base in [root.to_path_buf(), root.join("skills")] {
        for d in direct_skills(&base) {
            if !out.contains(&d) {
                out.push(d);
            }
        }
        // Category level: subdirectories of `base` that are NOT skills
        // themselves may hold skills one level down.
        if let Ok(entries) = std::fs::read_dir(&base) {
            let mut categories: Vec<PathBuf> = entries
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.is_dir() && !p.join("SKILL.md").is_file())
                .collect();
            categories.sort();
            for cat in categories {
                for d in direct_skills(&cat) {
                    if !out.contains(&d) {
                        out.push(d);
                    }
                }
            }
        }
    }
    out.truncate(64);
    out
}

/// One pack member that could not be staged, with the reason.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PackSkip {
    pub dir: String,
    pub reason: String,
}

/// Outcome of staging a whole pack: what is now awaiting approval and
/// what was skipped (invalid, dangerous, duplicate…) and why.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PackStageReport {
    pub staged: Vec<StagedMeta>,
    pub skipped: Vec<PackSkip>,
}

/// Stage EVERY skill found in `source` (a git URL or a local directory)
/// for approval. Each member runs the exact single-skill pipeline
/// (validate → security scan → stage); a member that fails — including
/// a `dangerous` verdict — is skipped with its reason and never aborts
/// the rest of the pack. Nothing is installed: the user still approves
/// (individually, or all at once via [`approve_all_staged_skills`]).
pub fn stage_skill_pack(source: &str) -> Result<PackStageReport, ToolError> {
    let source = source.trim();
    if source.is_empty() {
        return Err(ToolError::InvalidArgs("source is required".to_string()));
    }

    // Fetch the pack root (mirrors stage_skill's fetch).
    let tmp_base = std::env::temp_dir().join(format!("boom-pack-{}", now_secs()));
    let tmp = tmp_base.with_extension(format!("{}", std::process::id()));
    // The clone's commit SHA is not recorded per member — pack member
    // metas carry the pack source + member path as their provenance.
    let (root, _commit_sha): (PathBuf, Option<String>) = if is_git_url(source) {
        if tmp.exists() {
            remove_dir_tree(&tmp);
        }
        std::fs::create_dir_all(&tmp)?;
        let out = std::process::Command::new("git")
            .args(["clone", "--depth", "1", source, &tmp.to_string_lossy()])
            .output()
            .map_err(|e| {
                remove_dir_tree(&tmp);
                ToolError::Other(format!("git clone failed to start: {e}"))
            })?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            remove_dir_tree(&tmp);
            return Err(ToolError::Other(format!(
                "git clone failed: {}",
                err.chars().take(300).collect::<String>()
            )));
        }
        let sha = std::process::Command::new("git")
            .args(["-C", &tmp.to_string_lossy(), "rev-parse", "HEAD"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .chars()
                    .take(40)
                    .collect::<String>()
            });
        (tmp.clone(), sha)
    } else {
        let p = PathBuf::from(source);
        if !p.is_dir() {
            return Err(ToolError::NotFound(format!(
                "local source is not a directory: '{source}'"
            )));
        }
        (p, None)
    };
    let dirs = discover_skill_dirs(&root);
    if dirs.is_empty() {
        if is_git_url(source) {
            remove_dir_tree(&tmp);
        }
        return Err(ToolError::NotFound(format!(
            "no skills found in '{source}' (looked for SKILL.md at the root, in subfolders, and under skills/)"
        )));
    }

    let mut report = PackStageReport {
        staged: Vec::new(),
        skipped: Vec::new(),
    };
    for dir in &dirs {
        let rel = dir
            .strip_prefix(&root)
            .map(|r| r.to_string_lossy().to_string())
            .unwrap_or_default();
        let label = if rel.is_empty() {
            source.to_string()
        } else {
            format!("{source}#{rel}")
        };
        match stage_skill(&dir.to_string_lossy(), None) {
            Ok(mut meta) => {
                // stage_skill recorded the member's fetch path as the
                // source; rewrite it to the real pack provenance.
                if meta.source != label {
                    meta.source = label;
                    let meta_path = staging_dir().join(&meta.name).join(".boom-meta.json");
                    let _ = std::fs::write(
                        &meta_path,
                        serde_json::to_string_pretty(&meta).unwrap_or_default(),
                    );
                }
                report.staged.push(meta);
            }
            Err(e) => report.skipped.push(PackSkip {
                dir: if rel.is_empty() {
                    dir.file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| "(root)".to_string())
                } else {
                    rel
                },
                reason: e.to_string(),
            }),
        }
    }
    if is_git_url(source) {
        remove_dir_tree(&tmp);
    }
    Ok(report)
}

/// Approve EVERY staged skill at once. Returns (installed, failed) —
/// a staged skill whose scan verdict is `dangerous` can never be
/// approved (the single-approve path refuses it), so it lands in
/// `failed` with the refusal reason rather than being silently dropped.
pub fn approve_all_staged_skills() -> (Vec<SkillInfo>, Vec<(String, String)>) {
    let mut installed = Vec::new();
    let mut failed = Vec::new();
    for meta in list_staged_skills() {
        match approve_staged_skill(&meta.name) {
            Ok(info) => installed.push(info),
            Err(e) => failed.push((meta.name.clone(), e.to_string())),
        }
    }
    (installed, failed)
}

pub struct InstallSkillPack;

#[async_trait]
impl Tool for InstallSkillPack {
    fn name(&self) -> &str {
        "install_skill_pack"
    }
    fn description(&self) -> &str {
        "Stage a whole PACK of skills from one source: a git repo or local folder that contains \
         many skills (at its root, in subfolders, or under a skills/ folder). Every skill found is \
         validated and security-scanned, then STAGED for approval — nothing is installed yet, and \
         one bad or dangerous skill is skipped without blocking the rest. Use when the user wants \
         to import a collection; use `install_skill` for a single skill. The user approves the \
         staged skills (approve_all_staged_skills, approve_skill, or the UI) before they install."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[(
                "source",
                "string",
                "Git URL (https://…) or local directory path of the pack",
            )],
            &["source"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let source = req_str(&args, "source")?;
        let report = stage_skill_pack(&source)?;
        Ok(serde_json::json!({
            "ok": true,
            "staged": true,
            "needs_approval": true,
            "staged_skills": report.staged.iter().map(|m| serde_json::json!({
                "name": m.name,
                "scan_verdict": m.scan_verdict,
            })).collect::<Vec<_>>(),
            "skipped": report.skipped.iter().map(|s| serde_json::json!({
                "dir": s.dir,
                "reason": s.reason,
            })).collect::<Vec<_>>(),
            "message": format!(
                "{} skill(s) STAGED from the pack, {} skipped. NONE are installed yet — the user must approve them first.",
                report.staged.len(),
                report.skipped.len()
            ),
        }))
    }
}

pub struct ApproveAllStagedSkills;

#[async_trait]
impl Tool for ApproveAllStagedSkills {
    fn name(&self) -> &str {
        "approve_all_staged_skills"
    }
    fn description(&self) -> &str {
        "Approve and install EVERY skill currently staged (from install_skill / install_skill_pack). \
         Only call this when the user explicitly asked to approve everything waiting. Skills with a \
         'dangerous' scan verdict are refused and reported, never installed. For approving one skill, \
         use `approve_skill`."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let (installed, failed) = approve_all_staged_skills();
        Ok(serde_json::json!({
            "ok": true,
            "installed": installed.iter().map(|s| s.name.clone()).collect::<Vec<_>>(),
            "failed": failed.iter().map(|(n, r)| serde_json::json!({
                "name": n,
                "reason": r,
            })).collect::<Vec<_>>(),
            "message": format!(
                "{} skill(s) installed, {} refused.",
                installed.len(),
                failed.len()
            ),
        }))
    }
}
