//! Tool selection policy: which tools the agent may use.

use async_trait::async_trait;
use serde_json::Value;

use super::super::types::{LlmResponse, ParsedToolCall, ToolCall, ToolExecutor, ToolSchema};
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
/// `search_tools` is the escape hatch: if pruning ever hides a needed tool,
/// the model can still discover it by keyword at runtime.
const CORE_TOOLS: &[&str] = &[
    "search_tools",
    "list_toolsets",
    "memory",
    "session_search",
    "learn_from_conversation",
    "verify_text",
    "rewind",
    "spawn_subagent",
    "connector_status",
    "digest_preview",
];

/// Fallback when no keyword matches: core + the most commonly useful tools.
const POPULAR_TOOLS: &[&str] = &[
    "read_file", "write_file", "shell_run", "process_list", "process_start",
    "web_search", "web_fetch", "deep_search", "execute_code", "git_status",
    "code_review", "news_search", "weather_now", "calendar_list",
    "task_create", "task_list", "cron_list", "artifact_markdown",
    "goal_list", "db_query", "ocr_image", "drive_list", "shopee_search",
    "broadcast_send", "verify_code",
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
        tools: &["read_file", "write_file", "patch_file", "edit_file",
                 "append_file", "file_info"],
    },
    ToolGroup {
        name: "terminal",
        keywords: &["shell", "terminal", "command", "lenh", "chay", "run",
                    "exec", "execute", "process", "tien trinh", "script",
                    "console", "bash", "background job", "dich vu"],
        prefixes: &["shell_"],
        tools: &["sandbox_exec", "execute_code", "process_list", "process_poll",
                 "process_start", "process_kill"],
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
                    "chup man hinh", "tham khao"],
        prefixes: &["browser_"],
        tools: &["web_search", "web_fetch", "web_extract", "web_extract_many",
                 "deep_search", "deep_think", "crawl_site", "read_sitemap",
                 "scrape_basic", "scrape_list", "scrape_product",
                 "scrape_table", "watch_url"],
    },
    ToolGroup {
        name: "code",
        keywords: &["code", "review", "debug", "test", "refactor", "ast",
                    "syntax", "dependency", "phu thuoc", "skill", "plugin",
                    "function", "class", "module", "lap trinh"],
        prefixes: &[],
        tools: &["list_skills", "view_skill", "install_skill", "search_tools",
                 "list_toolsets", "spawn_subagent", "optimize_workflow",
                 "research_brief", "ast_parse", "ast_inspect", "fuzzy_patch",
                 "code_review", "dep_cycles", "dep_impact", "rewind",
                 "verify_code"],
    },
    ToolGroup {
        name: "media",
        keywords: &["image", "anh", "picture", "photo", "ocr", "ve", "draw",
                    "captcha", "nhan dang", "chup anh"],
        prefixes: &[],
        tools: &["ocr_image", "ocr_image_url", "ocr_image_queued",
                 "captcha_solve_image", "captcha_balance"],
    },
    ToolGroup {
        name: "gmail",
        keywords: &["mail", "gmail", "email", "thu", "inbox", "hop thu",
                    "calendar", "lich", "drive", "tai lieu drive"],
        prefixes: &[],
        tools: &["gmail_search", "gmail_read", "gmail_draft", "gmail_send",
                 "gmail_discard", "calendar_list", "calendar_create",
                 "calendar_delete", "drive_list", "drive_search",
                 "drive_download", "drive_upload"],
    },
    ToolGroup {
        name: "memory",
        keywords: &["memory", "nho", "remember", "quen", "learn", "hoc",
                    "recall", "person", "nguoi", "contact", "lien he",
                    "note", "ghi chu", "ban be"],
        prefixes: &[],
        tools: &["memory", "session_search", "learn_from_conversation",
                 "recall_learned", "forget_learning", "person_add",
                 "person_note", "person_get", "person_list", "person_search"],
    },
    ToolGroup {
        name: "cron",
        keywords: &["cron", "schedule", "lich", "hen gio", "hen", "trigger",
                    "remind", "nhac", "task", "job", "periodic", "dinh ky",
                    "moi ngay", "dinh gio"],
        prefixes: &[],
        tools: &["cron_add", "cron_list", "cron_remove", "cron_run",
                 "trigger_create", "trigger_list", "trigger_delete",
                 "trigger_toggle", "task_create", "task_list", "task_status",
                 "task_resume", "task_cancel"],
    },
    ToolGroup {
        name: "database",
        keywords: &["database", "sql", "db", "du lieu", "query", "truy van",
                    "table", "bang", "insert", "co so du lieu"],
        prefixes: &[],
        tools: &["db_query", "db_insert", "db_update"],
    },
    ToolGroup {
        name: "integrations",
        keywords: &["github", "issue", "pull request", "spotify", "music",
                    "am nhac", "weather", "thoi tiet", "news", "tin tuc",
                    "shopee", "tiki", "lazada", "mua sam", "shop", "gia",
                    "price", "san pham"],
        prefixes: &[],
        tools: &["github_list_issues", "github_get_issue", "github_list_prs",
                 "github_read_file", "github_search_code", "spotify_search",
                 "spotify_now_playing", "spotify_play", "spotify_pause",
                 "weather_now", "weather_daily", "news_headlines",
                 "news_search", "shopee_search", "shopee_product",
                 "tiki_search", "tiki_product", "lazada_search"],
    },
    ToolGroup {
        name: "security",
        keywords: &["secret", "key", "bao mat", "security", "auth", "audit",
                    "permission", "quyen", "sanitize", "rate limit",
                    "phan quyen"],
        prefixes: &[],
        tools: &["secret_scan", "sanitize_input", "check_rate_limit",
                 "audit_query", "audit_get", "authz_add_user",
                 "authz_assign_role", "authz_revoke_role", "authz_check",
                 "authz_list_users", "authz_create_role", "authz_list_roles"],
    },
    ToolGroup {
        name: "artifacts",
        keywords: &["artifact", "document", "tai lieu", "markdown", "html",
                    "csv", "json", "report", "bao cao", "goal", "muc tieu",
                    "digest", "tom tat", "xuat file"],
        prefixes: &[],
        tools: &["create_page", "artifact_markdown", "artifact_html", "artifact_csv",
                 "artifact_json", "goal_add", "goal_list", "goal_log",
                 "goal_pause", "goal_complete", "goal_get", "digest_preview"],
    },
    ToolGroup {
        name: "broadcast",
        keywords: &["broadcast", "channel", "kenh", "send message", "nhan tin",
                    "gui tin", "telegram", "gui hang loat"],
        prefixes: &[],
        tools: &["broadcast_send", "broadcast_history"],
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

