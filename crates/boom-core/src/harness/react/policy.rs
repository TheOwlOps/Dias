//! Tool selection policy: which tools the agent may use.

use serde_json::Value;

use super::super::types::{ToolCall, ToolSchema};
use super::ToolPolicy;

pub struct AllowAllPolicy;

#[async_trait::async_trait]
impl ToolPolicy for AllowAllPolicy {
    async fn check(&self, _call: &ToolCall) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// ToolSelector — keyword-based schema pruning
// ---------------------------------------------------------------------------

/// One capability group: keywords that trigger it, plus how to find its tools.
#[derive(Debug, Clone)]
pub struct ToolGroup {
    pub name: &'static str,
    pub keywords: &'static [&'static str],
    pub prefixes: &'static [&'static str],
    pub tools: &'static [&'static str],
}

/// Always-visible core: generic, safe, useful for almost any prompt.
/// Every name here (and in the groups below) must exist in the real
/// tool catalog: `select` silently skips unknown names, so a stale
/// entry would quietly shrink the visible set instead of failing
/// loudly. `search_tools` is the runtime tool-discovery escape hatch:
/// it sits in the core set precisely so that when pruning hides a
/// tool the model needs, the model can search the full builtin
/// catalog, read the missing tool's input schema from the result,
/// and call it by name — no list here has to be corrected first.
const CORE_TOOLS: &[&str] = &[
    "remember_fact",
    "set_user_location",
    "get_current_location",
    "session_search",
    "learn_from_conversation",
    "spawn_subagent",
    "search_tools",
];

/// Fallback when no keyword matches: core + the most commonly useful tools.
const POPULAR_TOOLS: &[&str] = &[
    "file_read", "file_write", "shell_run", "process_list",
    "web_search", "web_fetch", "deep_research",
    "gcalendar_list", "gdrive_list",
];

/// Capability groups (English + Vietnamese keywords, matched
/// accent-insensitively). Tool names come from the real tool catalog.
const TOOL_GROUPS: &[ToolGroup] = &[
    ToolGroup {
        name: "filesystem",
        keywords: &["file", "doc", "read", "write", "ghi", "patch", "edit",
                    "sua", "folder", "thu muc", "directory", "path",
                    "duong dan", "append", "delete file", "xoa file", "rename"],
        prefixes: &["fs_"],
        tools: &["file_read", "file_write", "file_edit", "file_append",
                 "file_info"],
    },
    ToolGroup {
        name: "terminal",
        keywords: &["shell", "terminal", "command", "lenh", "chay", "run",
                    "exec", "execute", "process", "tien trinh", "script",
                    "console", "bash", "background job", "dich vu"],
        prefixes: &["shell_"],
        tools: &["process_list", "process_kill"],
    },
    ToolGroup {
        name: "git",
        keywords: &["git", "commit", "push", "pull", "branch", "merge", "repo",
                    "diff", "checkout", "stash", "nhanh"],
        prefixes: &["git_"],
        tools: &[],
    },
    ToolGroup {
        name: "web",
        keywords: &["web", "website", "trang web", "url", "link", "search",
                    "tim", "google", "internet", "mang", "scrape", "cao",
                    "crawl", "browser", "trinh duyet", "screenshot",
                    "chup man hinh", "tham khao", "youtube", "video"],
        prefixes: &["browser_", "youtube_"],
        tools: &["web_search", "web_fetch", "deep_research", "web_crawl",
                 "web_map", "web_scrape", "youtube_video", "youtube_transcript",
                 "youtube_search", "youtube_channel", "youtube_playlist",
                 "youtube_comments"],
    },
    ToolGroup {
        name: "code",
        keywords: &["code", "review", "debug", "test", "refactor", "ast",
                    "syntax", "dependency", "phu thuoc", "skill", "plugin",
                    "function", "class", "module", "lap trinh"],
        prefixes: &[],
        tools: &["list_skills", "view_skill", "install_skill", "search_skills",
                 "spawn_subagent"],
    },
    ToolGroup {
        name: "media",
        keywords: &["image", "anh", "picture", "photo", "ocr", "ve", "draw",
                    "captcha", "nhan dang", "chup anh", "speech", "voice",
                    "audio", "giong noi", "phien am", "transcribe"],
        prefixes: &[],
        tools: &["generate_image", "analyze_image", "speech_speak",
                 "speech_voices", "speech_transcribe"],
    },
    ToolGroup {
        name: "gmail",
        keywords: &["mail", "gmail", "email", "thu", "inbox", "hop thu",
                    "calendar", "lich", "drive", "tai lieu drive"],
        prefixes: &[],
        tools: &["gmail_search", "gmail_read", "gmail_send",
                 "gcalendar_list", "gcalendar_create",
                 "gdrive_list", "gdrive_download", "gdrive_upload"],
    },
    ToolGroup {
        name: "memory",
        keywords: &["memory", "nho", "remember", "quen", "learn", "hoc",
                    "recall", "person", "nguoi", "contact", "lien he",
                    "note", "ghi chu", "ban be", "brief", "vai tro"],
        prefixes: &[],
        tools: &["remember_fact", "session_search", "learn_from_conversation",
                 "recall_facts", "forget_fact", "set_user_location", "get_current_location",
                 "bot_brief"],
    },
    ToolGroup {
        name: "integrations",
        keywords: &["github", "issue", "pull request", "spotify", "music",
                    "am nhac", "weather", "thoi tiet", "news", "tin tuc",
                    "shopee", "tiki", "lazada", "mua sam", "shop", "gia",
                    "price", "san pham"],
        prefixes: &[],
        tools: &["github_issues", "github_search", "spotify_search",
                 "spotify_current", "spotify_play", "spotify_pause"],
    },
    ToolGroup {
        name: "cron",
        keywords: &["cron", "schedule", "lich trinh", "hen gio", "remind",
                    "nhac viec", "nhac toi", "daily", "hang ngay", "moi ngay",
                    "every day", "every morning", "recurring", "dinh ky",
                    "tu dong chay", "periodic", "routine"],
        prefixes: &["cron_"],
        tools: &["cron_add", "cron_list", "cron_remove", "routine_draft"],
    },
    ToolGroup {
        name: "artifacts",
        keywords: &["artifact", "document", "tai lieu", "markdown", "html",
                    "csv", "json", "report", "bao cao", "goal", "muc tieu",
                    "digest", "tom tat", "xuat file"],
        prefixes: &[],
        tools: &["create_page"],
    },
];

/// Lowercase + strip Vietnamese diacritics so "đọc" matches "doc".
/// (Rust std has no `unicodedata`; this covers the Vietnamese precomposed
/// range plus combining marks, which is all the selector needs.)
pub(crate) fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.to_lowercase().chars() {
        if ('\u{0300}'..='\u{036f}').contains(&c) {
            continue; // combining diacritical mark
        }
        out.push(match c {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ'
            | 'ă' | 'ằ' | 'ắ' | 'ặ' | 'ẳ' | 'ẵ' => 'a',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' => 'e',
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' => 'i',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ'
            | 'ơ' | 'ờ' | 'ớ' | 'ợ' | 'ở' | 'ỡ' => 'o',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' => 'u',
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' => 'y',
            'đ' => 'd',
            other => other,
        });
    }
    out
}

/// Select a small, prompt-relevant subset of tool schemas.
///
/// Keyword-based: fast (no model call), deterministic, easy to audit.
/// Always keeps core tools first; matched groups follow in definition order;
/// a keyword-less prompt falls back to core + popular tools.
#[derive(Debug, Clone)]
pub struct ToolSelector {
    core_tools: Vec<String>,
    groups: Vec<ToolGroup>,
    popular_tools: Vec<String>,
    /// Exclusive upper bound: `select` never returns more than
    /// `max_tools - 1` schemas (target: <40 per turn).
    max_tools: usize,
}

impl Default for ToolSelector {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolSelector {
    pub fn new() -> Self {
        Self {
            core_tools: CORE_TOOLS.iter().map(|s| s.to_string()).collect(),
            groups: TOOL_GROUPS.to_vec(),
            popular_tools: POPULAR_TOOLS.iter().map(|s| s.to_string()).collect(),
            max_tools: 40,
        }
    }

    pub fn with_max_tools(mut self, max_tools: usize) -> Self {
        self.max_tools = max_tools.max(2);
        self
    }

    /// Groups whose keywords appear in the prompt.
    pub fn matched_groups(&self, prompt: &str) -> Vec<&ToolGroup> {
        let text = normalize(prompt);
        if text.is_empty() {
            return Vec::new();
        }
        self.groups
            .iter()
            .filter(|g| {
                g.keywords
                    .iter()
                    .any(|kw| !kw.is_empty() && text.contains(&normalize(kw)))
            })
            .collect()
    }

    /// Pick the schemas relevant to `prompt`.
    ///
    /// Unknown tool names are skipped, so a stale catalog never breaks
    /// selection. Result length is always `< max_tools`.
    pub fn select(&self, prompt: &str, all_schemas: &[ToolSchema]) -> Vec<ToolSchema> {
        let cap = self.max_tools.saturating_sub(1);
        if cap < 1 || all_schemas.is_empty() {
            return Vec::new();
        }
        // name -> schema; first occurrence wins, definition order preserved.
        let mut index: std::collections::HashMap<&str, &ToolSchema> = std::collections::HashMap::new();
        for schema in all_schemas {
            index.entry(schema.name.as_str()).or_insert(schema);
        }

        let mut candidates: Vec<&str> =
            self.core_tools.iter().map(String::as_str).collect();
        let matched = self.matched_groups(prompt);
        if matched.is_empty() {
            candidates.extend(self.popular_tools.iter().map(String::as_str));
        } else {
            for group in matched {
                candidates.extend(group.tools.iter().copied());
                for prefix in group.prefixes {
                    candidates.extend(
                        index.keys().filter(|name| name.starts_with(prefix)).copied(),
                    );
                }
            }
        }

        let mut selected = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for name in candidates {
            if seen.insert(name) {
                if let Some(schema) = index.get(name) {
                    selected.push((*schema).clone());
                    if selected.len() >= cap {
                        break;
                    }
                }
            }
        }
        selected
    }

    /// Rough token estimate for a schema list: serialized chars / 4.
    pub fn estimate_tokens(schemas: &[ToolSchema]) -> usize {
        schemas
            .iter()
            .map(|s| serde_json::to_string(s).map(|j| j.len()).unwrap_or(0))
            .sum::<usize>()
            / 4
    }
}

/// Backward-compatible dispatch: with a selector return the pruned subset,
/// without one return the full schema list exactly as before.
pub fn select_or_all(
    selector: Option<&ToolSelector>,
    prompt: &str,
    all_schemas: &[ToolSchema],
) -> Vec<ToolSchema> {
    match selector {
        None => all_schemas.to_vec(),
        Some(sel) => sel.select(prompt, all_schemas),
    }
}

// ---------------------------------------------------------------------------
// TurnController — smart early exit (port of smart_turns.py)
// ---------------------------------------------------------------------------

/// Stable per-turn signature of a tool-call list: (name, canonical-args-json).
/// `serde_json::Map` is a `BTreeMap` by default, so `to_string` on a JSON
/// object already yields keys in sorted order — canonical like Python's
/// `json.dumps(args, sort_keys=True)`.
pub(crate) fn call_signature(tool_calls: &[(String, Value)]) -> Vec<(String, String)> {
    tool_calls
        .iter()
        .map(|(name, args)| {
            let args_key =
                serde_json::to_string(args).unwrap_or_else(|_| format!("{args:?}"));
            (name.clone(), args_key)
        })
        .collect()
}

pub(crate) fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}

