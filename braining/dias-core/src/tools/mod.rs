//! Core tool infrastructure: the [`Tool`] trait, [`ToolError`],
//! [`ToolRegistry`], and shared safety helpers (SSRF protection, arg parsing).
//!
//! This is the Rust port of the registration/dispatch side of
//! `agent/src/tools/registry.py`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

pub mod adaptive;
pub mod agent_run;
pub mod archive;
pub mod browser;
pub mod challenge_help;
pub mod channels;
pub mod code_exec;
pub mod data;
pub mod desktop;
pub mod discovery;
pub mod documents;
pub mod bot_admin;
pub mod brief;
pub mod dm;
pub mod work_submit;
pub mod primary_note;
pub mod notify_owner;
pub mod extract;
pub mod fs;
pub mod http;
mod mcp_adapter;
pub mod mcp_status;
pub mod mcp_tasks;
pub mod pages;
pub mod shared;
pub mod shell;
pub mod ssh;
pub mod bot_skills;
pub mod skills;
pub mod system;
pub mod crawl;
pub mod cron;
pub mod cua;
pub mod geolocate;
pub mod github;
pub mod goals;
pub mod hidden_instructions;
pub mod image;
pub mod json_schema;
pub mod knowledge;
pub mod link_inspect;
pub mod meeting;
pub mod teach;
pub mod lessons;
pub mod memory;
pub mod plan;
pub mod price_watch;
pub mod research;
pub mod research_qa;
pub mod retrieval;
pub mod scrape;
pub mod session_scope;
pub mod session_search;
pub mod speech;
pub mod video;
pub mod vision;
pub mod web;
pub mod web_harvest;
pub mod usage;
pub mod x_dm;
pub mod x_social;
pub mod youtube;

use crate::harness::council::RunCouncil;
use crate::harness::subagent::{
    SpawnSubagent, SubagentCancel, SubagentList, SubagentResult, SubagentStatus,
};

/// Errors a tool can return. Mirrors the failure envelopes the Python tools
/// produce (`{"error": ...}`) but as a typed enum.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// Caller supplied bad or missing arguments.
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    /// Filesystem / OS I/O failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Operation exceeded its deadline.
    #[error("timeout after {0} seconds")]
    Timeout(u64),
    /// HTTP request failed.
    #[error("http error: {0}")]
    Http(String),
    /// Referenced resource does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Request refused by a safety policy (SSRF, path traversal, blocklist…).
    #[error("blocked: {0}")]
    Blocked(String),
    /// Text/binary encoding problem.
    #[error("encoding error: {0}")]
    Encoding(String),
    /// Anything else.
    #[error("{0}")]
    Other(String),
}

/// On Windows, a console process spawned from the GUI app gets its
/// own black console window — the browser sidecar's node.exe sat on
/// the user's screen as an empty black rectangle.
/// CREATE_NO_WINDOW keeps every helper process headless.
/// No-op on other platforms.
pub(crate) fn hide_console_window(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
}

/// `std::process::Command` twin of `hide_console_window`.
pub(crate) fn hide_console_window_std(cmd: &mut std::process::Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
}

/// Current Unix timestamp in whole seconds.
pub(crate) fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Current Unix timestamp in milliseconds.
pub(crate) fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Check whether `bin` resolves to an executable file on `PATH`.
pub(crate) fn which_in_path(bin: &str) -> bool {
    let Ok(path_var) = std::env::var("PATH") else {
        return false;
    };
    #[cfg(windows)]
    let exts = ["", ".exe", ".cmd", ".bat"];
    #[cfg(not(windows))]
    let exts = [""];
    for dir in std::env::split_paths(&path_var) {
        for ext in exts {
            if dir.join(format!("{bin}{ext}")).is_file() {
                return true;
            }
        }
    }
    false
}

/// Every tool the agent can call.
///
/// * `name` — the stable identifier the model uses (e.g. `"file_read"`).
/// * `description` — short human/model readable description.
/// * `schema` — JSON-Schema object describing the accepted `args`.
/// * `execute` — run the tool; returns a JSON value on success.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn description(&self) -> &str;
    fn schema(&self) -> Value;
    async fn execute(&self, args: Value) -> Result<Value, ToolError>;
}

/// Registry of available tools. Port of `ToolRegistry` in `registry.py`.
#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<String, Arc<dyn Tool>>,
    toolsets: HashMap<String, Vec<String>>,
    /// MCP servers (optional). `mcp_*` tools are served dynamically from
    /// the manager's cache — see [`dias_mcp::McpManager`].
    mcp: Option<Arc<dias_mcp::McpManager>>,
}

impl ToolRegistry {
    /// New registry pre-populated with every built-in tool.
    pub fn with_builtins() -> Self {
        let mut reg = Self::default();
        // Filesystem
        reg.register("file", fs::FileRead);
        reg.register("file", fs::FileWrite);
        reg.register("file", fs::FileEdit);
        reg.register("file", fs::FileAppend);
        reg.register("file", fs::FileInfo);
        reg.register("file", fs::FileDelete);
        reg.register("file", fs::FileCopy);
        reg.register("file", fs::FileMove);
        reg.register("file", fs::FileExists);
        reg.register("file", fs::DirList);
        reg.register("file", fs::Glob);
        reg.register("file", fs::Grep);
        // Archives (2026-11-15): native zip/tar handling — the
        // shell unpackers bots used to reach for are not guaranteed
        // to exist on a user's machine.
        reg.register("file", archive::ArchiveExtract);
        reg.register("file", archive::ArchiveCreate);
        // Shell
        reg.register("terminal", shell::ShellRun);
        reg.register("terminal", shell::ShellBg);
        reg.register("terminal", shell::ProcessList);
        reg.register("terminal", shell::ProcessOutput);
        reg.register("terminal", shell::ProcessKill);
        // SSH (host book + pooled in-process client, crate::ssh)
        reg.register("terminal", ssh::SshExec);
        reg.register("terminal", ssh::SshUpload);
        reg.register("terminal", ssh::SshDownload);
        // HTTP
        reg.register("web", http::HttpGet);
        reg.register("web", http::HttpPost);
        reg.register("web", http::DownloadFile);
        // Web research
        reg.register("web", web::WebSearch);
        reg.register("web", web::WebFetch);
        reg.register("web", research::DeepResearch);
        // YouTube, keyless (KEYLESS-REPLACEMENTS 2026-11-10): the
        // native replacement for the keyed YouTube MCP servers.
        reg.register("web", youtube::YoutubeVideo);
        reg.register("web", youtube::YoutubeTranscript);
        reg.register("web", youtube::YoutubeSearch);
        reg.register("web", youtube::YoutubeChannel);
        reg.register("web", youtube::YoutubePlaylist);
        reg.register("web", youtube::YoutubeComments);
        reg.register("web", github::GithubTrending);
        reg.register("web", link_inspect::LinkInspect::new());
        reg.register("web", scrape::WebScrape);
        reg.register("web", web_harvest::WebHarvest);
        // Deal Watcher: durable per-bot price watches with a
        // background checker (tools/price_watch.rs).
        reg.register("web", price_watch::PriceWatchTool);
        reg.register("web", crawl::WebMap);
        reg.register("web", crawl::WebCrawl);
        reg.register("web", crawl::WebCrawlStatus);
        reg.register("web", crawl::WebCrawlResult);
        reg.register("web", crawl::WebCrawlCancel);
        reg.register("media", image::GenerateImage);
        reg.register("media", vision::AnalyzeImage);
        // Video analysis (video-analysis, 2026-11-28): the thin
        // core wiring over the dias-video pipeline crate.
        reg.register("media", video::VideoAnalyze);
        reg.register("media", video::VideoAsk);
        // Speech: multi-engine TTS (Edge neural / Piper / OS
        // native / provider route), voice listing, and provider
        // STT (gated per provider kind).
        reg.register("speech", speech::SpeechSpeak);
        reg.register("speech", speech::SpeechVoices);
        reg.register("speech", speech::SpeechTranscribe);
        reg.register("planning", plan::UpdatePlan);
        // Durable per-bot goals: one active objective per bot,
        // injected into every turn's context until closed.
        reg.register("planning", goals::GoalSet);
        reg.register("planning", goals::GoalProgress);
        reg.register("planning", goals::GoalGet);
        // Scheduled jobs for bots (fired by the server cron scheduler)
        reg.register("cron", cron::CronAdd);
        reg.register("cron", cron::CronList);
        reg.register("cron", cron::CronRemove);
        reg.register("cron", cron::RoutineDraftTool);
        reg.register("knowledge", knowledge::IngestKnowledge);
        reg.register("knowledge", knowledge::SearchKnowledge);
        reg.register("knowledge", knowledge::ListKnowledge);
        reg.register("knowledge", knowledge::DeleteKnowledgeDoc);
        reg.register("memory", memory::RememberFact);
        reg.register("memory", memory::RecallFacts);
        reg.register("memory", memory::ForgetFact);
        // Closed learning loop: durable per-bot lessons, retrieved
        // task-relevantly into future turns (tools/lessons.rs).
        reg.register("memory", lessons::RecordLesson);
        reg.register("memory", lessons::ListLessons);
        reg.register("memory", memory::SetUserLocation);
        reg.register("memory", memory::GetCurrentLocation);
        // Standing per-bot brief (BRIEF.md): injected into every turn
        // like the memory block; bots maintain it with this tool
        // because the file tools cannot reach $DIAS_HOME.
        reg.register("memory", brief::BotBrief);
        reg.register("memory", session_search::SessionSearch);
        // Document generation (DOCX/XLSX full Unicode; PDF WinAnsi-only)
        reg.register("documents", documents::CreateDocx);
        reg.register("documents", documents::CreateXlsx);
        reg.register("documents", documents::CreatePdf);
        // Data
        reg.register("data", data::JsonParse);
        reg.register("data", data::JsonQuery);
        reg.register("data", data::Base64Encode);
        reg.register("data", data::Base64Decode);
        reg.register("data", data::HashSha256);
        reg.register("data", data::HashMd5);
        // Data files & exact math (2026-11-15): read_sheet closes
        // the create-only spreadsheet gap, sqlite_query inspects
        // local databases read-only, calculate replaces the
        // `python3 -c` arithmetic detour.
        reg.register("data", data::ReadSheet);
        reg.register("data", data::SqliteQuery);
        reg.register("data", data::Calculate);
        reg.register("data", code_exec::CodeExec);
        // System
        reg.register("system", system::EnvGet);
        reg.register("system", system::EnvList);
        reg.register("system", system::DateNow);
        reg.register("system", system::UuidNew);
        reg.register("system", system::MachineInfo);
        // The bot reads its OWN usage: identity
        // comes from the turn context, never from a tool argument.
        reg.register("system", usage::MyUsage);
        // Shared workspace (multi-agent groups)
        reg.register("shared", shared::SharedWrite);
        reg.register("shared", shared::SharedRead);
        // Bot-to-bot DM (multi-agent groups)
        reg.register("dm", dm::DmBot);
        // Work-contract submission: the structured result channel
        // of a contracted DM assignment (refuses outside one).
        reg.register("dm", work_submit::WorkSubmit);
        // Primary Bot role map: the designated primary's note writer
        // (executor refuses every non-primary caller server-side).
        reg.register("dm", primary_note::PrimaryNote);
        // Proactive Messages: a bot proactively messages its owner
        // (ledgered, capped, shield-checked — tools/notify_owner.rs).
        reg.register("dm", notify_owner::NotifyOwner);
        // Bots creating new focused teammate bots
        reg.register("bots", bot_admin::CreateBot);
        // Subagent delegation: fresh isolated turn for substantial subtasks.
        // Real execution is intercepted by the ReAct loop; the registry copy
        // exists for schema discovery and refuses direct dispatch honestly.
        reg.register("subagent", SpawnSubagent);
        // Council orchestration: also intercepted by the ReAct loop;
        // the registry copy exists for schema discovery and refuses
        // direct dispatch honestly.
        reg.register("subagent", RunCouncil);
        // Background subagent jobs: poll/list tools over the job store.
        // Unlike spawn_subagent these execute for real through the
        // registry — they only read process-wide job state.
        reg.register("subagent", SubagentStatus);
        reg.register("subagent", SubagentResult);
        reg.register("subagent", SubagentList);
        reg.register("subagent", SubagentCancel);
        // External-agent delegation: run one task on an owner-enabled CLI agent (crate dias_agents).
        reg.register("subagent", agent_run::AgentRun);
        // Skills: install/list/view/approve/reject + open registry
        // (search/publish/rate). Staged skills always need user approval.
        reg.register("skills", skills::ListSkills);
        reg.register("skills", skills::LearnFromConversation);
        // Teach-by-demonstration: draft a skill grounded in the
        // session's recorded turn digests (evidence, not recall).
        reg.register("skills", teach::SkillTeachFromSession);
        reg.register("skills", skills::ViewSkill);
        reg.register("skills", skills::InstallSkill);
        reg.register("skills", skills::InstallSkillPack);
        reg.register("skills", skills::ApproveSkill);
        reg.register("skills", skills::ApproveAllStagedSkills);
        reg.register("skills", skills::RejectSkill);
        reg.register("skills", skills::SearchSkills);
        reg.register("skills", skills::PublishSkill);
        reg.register("skills", skills::RateSkill);
        // Interactive report pages (bot-created HTML artifacts)
        reg.register("artifacts", pages::CreatePage);
        // Browser automation: a real headless Chromium driven through
        // the Node sidecar in tools/browser-sidecar/ (JS executes,
        // elements can be clicked/filled — the fetch tools cannot).
        // Bot Browser v2: a per-bot pool — each bot owns a persistent
        // profile (logins/cookies) on disk; live browsers are pooled.
        reg.register("browser", browser::BrowserOpen);
        reg.register("browser", browser::BrowserSnapshot);
        reg.register("browser", browser::BrowserScreenshot);
        reg.register("browser", browser::BrowserClick);
        reg.register("browser", browser::BrowserClickAt);
        reg.register("browser", browser::BrowserDrag);
        reg.register("browser", browser::BrowserKey);
        reg.register("browser", browser::BrowserType);
        reg.register("browser", browser::BrowserDialog);
        reg.register("browser", browser::BrowserUpload);
        reg.register("browser", browser::BrowserWait);
        reg.register("browser", browser::BrowserScroll);
        reg.register("browser", browser::BrowserCloseTab);
        reg.register("browser", browser::BrowserClose);
        reg.register("browser", browser::BrowserStatus);
        reg.register("browser", browser::BrowserRequestHelp);
        reg.register("browser", browser::BrowserFillSavedLogin);
        // Meetings: join a Meet/Zoom/Teams web meeting in the bot's
        // own browser, harvest caption/chat notes, leave + compile.
        reg.register("browser", meeting::MeetingJoin);
        reg.register("browser", meeting::MeetingStatus);
        reg.register("browser", meeting::MeetingLeave);
        // X (Twitter) DMs + public social tools through the bot's own browser profile —
        // no X API, no bridge process (tools/x_dm.rs, tools/x_social.rs).
        reg.register("social", x_dm::XDmConversations);
        reg.register("social", x_dm::XDmRead);
        reg.register("social", x_dm::XDmSend);
        reg.register("social", x_social::XSearch);
        reg.register("social", x_social::XTimeline);
        reg.register("social", x_social::XTrends);
        reg.register("social", x_social::XPost);
        // Native OS-level Desktop Computer Use (tools/desktop.rs):
        // screenshot + Vision, window control, mouse click/drag, keyboard/hotkeys, clipboard.
        reg.register("desktop", desktop::DesktopScreenshot);
        reg.register("desktop", desktop::DesktopWindows);
        reg.register("desktop", desktop::DesktopUiTree);
        reg.register("desktop", desktop::DesktopClick);
        reg.register("desktop", desktop::DesktopClickElement);
        reg.register("desktop", desktop::DesktopDrag);
        reg.register("desktop", desktop::DesktopType);
        reg.register("desktop", desktop::DesktopClipboard);
        reg.register("desktop", cua::CuaComputer);
        // Channel operations (Telegram, Discord, Messenger, Slack)
        channels::register_all(&mut reg);
        // Tool discovery LAST: `search_tools` searches a snapshot of
        // the catalog built so far (plus its own entry), so it can only
        // be registered once every other builtin exists. The snapshot
        // can never go stale: the builtin catalog is fixed when this
        // constructor returns — the registry is Arc-wrapped and never
        // mutated again (dynamic MCP tools are served separately and
        // are not builtins).
        let mut catalog = reg.catalog_infos();
        catalog.push(discovery::SearchTools::self_info());
        catalog.sort_by(|a, b| a.name.cmp(&b.name));
        reg.register(
            discovery::TOOLSET,
            discovery::SearchTools::new(Arc::new(catalog)),
        );
        reg
    }

    /// Snapshot of the builtin catalog as discovery entries
    /// (name / toolset / description / input schema), sorted by name.
    /// Each tool registers under exactly one toolset, so the reverse
    /// map is a clean bijection (first wins defensively).
    fn catalog_infos(&self) -> Vec<discovery::CatalogTool> {
        let mut toolset_of: HashMap<&str, &str> = HashMap::new();
        for (toolset, names) in &self.toolsets {
            for name in names {
                toolset_of.entry(name.as_str()).or_insert(toolset.as_str());
            }
        }
        let mut infos: Vec<discovery::CatalogTool> = self
            .tools
            .values()
            .map(|t| discovery::CatalogTool {
                name: t.name().to_string(),
                toolset: toolset_of.get(t.name()).copied().unwrap_or("").to_string(),
                description: t.description().to_string(),
                input_schema: t.schema(),
            })
            .collect();
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        infos
    }

    /// Register one tool under a toolset name.
    pub fn register<T: Tool + 'static>(&mut self, toolset: &str, tool: T) {
        let name = tool.name().to_string();
        self.tools.insert(name.clone(), Arc::new(tool));
        self.toolsets
            .entry(toolset.to_string())
            .or_default()
            .push(name);
    }

    /// Attach an MCP manager. Its cached `mcp_*` tools — and the
    /// read-only `list_mcp_servers` introspection tool — become
    /// visible to [`get`](Self::get), [`tool_names`](Self::tool_names)
    /// and [`dispatch`](Self::dispatch) without a restart.
    pub fn set_mcp_manager(&mut self, manager: Arc<dias_mcp::McpManager>) {
        self.mcp = Some(manager);
    }

    /// Look up a tool by name (builtins first, then cached MCP tools).
    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        if let Some(tool) = self.tools.get(name) {
            return Some(tool.clone());
        }
        if name == "list_mcp_servers" {
            if let Some(mgr) = &self.mcp {
                return Some(Arc::new(mcp_status::McpServersTool::new(mgr.clone())));
            }
        }
        if name.starts_with("mcp_") {
            if let Some(mgr) = &self.mcp {
                if let Some(def) = mgr.get_tool_def(name) {
                    return Some(Arc::new(mcp_adapter::McpTool::new(mgr.clone(), def)));
                }
            }
        }
        None
    }

    /// All registered tool names, sorted (builtins + cached MCP tools).
    pub fn tool_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.tools.keys().cloned().collect();
        if let Some(mgr) = &self.mcp {
            names.push("list_mcp_servers".to_string());
            names.extend(mgr.cached_tools().into_iter().map(|d| d.dias_name));
        }
        names.sort();
        names.dedup();
        names
    }

    /// All registered toolset names, sorted.
    pub fn toolset_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.toolsets.keys().cloned().collect();
        names.sort();
        names
    }

    /// Tool names belonging to one toolset.
    pub fn tools_in_toolset(&self, toolset: &str) -> Vec<String> {
        self.toolsets.get(toolset).cloned().unwrap_or_default()
    }

    /// Dispatch a call by tool name. Returns the tool's JSON result, or an
    /// error envelope `{"error": ...}` for unknown tools — mirroring the
    /// Python registry's `dispatch`.
    pub async fn dispatch(&self, name: &str, args: Value) -> Value {
        match self.get(name) {
            Some(tool) => match tool.execute(args).await {
                Ok(v) => v,
                Err(e) => serde_json::json!({"error": e.to_string()}),
            },
            None => serde_json::json!({"error": format!("Tool '{name}' not found in registry.")}),
        }
    }

    /// Export every tool as an OpenAI-style function definition
    /// (`{name, description, parameters}`) for the model prompt.
    /// Includes cached MCP tools.
    pub fn function_definitions(&self) -> Vec<Value> {
        let mut defs: Vec<Value> = self
            .tool_names()
            .into_iter()
            .filter_map(|n| self.get(&n))
            .map(|t| {
                serde_json::json!({
                    "name": t.name(),
                    "description": t.description(),
                    "parameters": t.schema(),
                })
            })
            .collect();
        defs.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        defs
    }
}

// ---------------------------------------------------------------------------
// Argument helpers
// ---------------------------------------------------------------------------

/// Extract a required string argument.
pub(crate) fn req_str(args: &Value, key: &str) -> Result<String, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ToolError::InvalidArgs(format!("missing required string argument '{key}'")))
}

/// Extract an optional string argument with a default.
pub(crate) fn opt_str<'a>(args: &'a Value, key: &str, default: &'a str) -> &'a str {
    args.get(key).and_then(Value::as_str).unwrap_or(default)
}

/// Extract an optional u64 argument with a default.
pub(crate) fn opt_u64(args: &Value, key: &str, default: u64) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(default)
}

/// Extract an optional bool argument with a default.
pub(crate) fn opt_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

/// Build a tiny JSON-Schema object from (name, type, description, required)
/// property tuples.
pub(crate) fn schema_of(props: &[(&str, &str, &str)], required: &[&str]) -> Value {
    let mut properties = serde_json::Map::new();
    for (name, ty, desc) in props {
        // Gemini-family APIs reject array properties without `items`;
        // Dias tool array params are string lists, so declare that.
        let mut prop = serde_json::json!({"type": ty, "description": desc});
        if *ty == "array" {
            prop["items"] = serde_json::json!({ "type": "string" });
        }
        properties.insert(name.to_string(), prop);
    }
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

// ---------------------------------------------------------------------------
// SSRF protection
// ---------------------------------------------------------------------------

/// IP ranges that must never be contacted by outbound HTTP tools.
/// Covers the task's list (127.0.0.0/8, 10.0.0.0/8, 172.16.0.0/12,
/// 192.168.0.0/16, ::1) plus CGNAT, link-local, multicast, unspecified and
/// the IPv6 unique-local range.
fn blocked_nets() -> Vec<ipnet::IpNet> {
    [
        "127.0.0.0/8",
        "10.0.0.0/8",
        "172.16.0.0/12",
        "192.168.0.0/16",
        "100.64.0.0/10",  // CGNAT (RFC 6598) — carrier-grade NAT, not public
        "169.254.0.0/16", // link-local
        "0.0.0.0/8",      // "this network"
        "224.0.0.0/4",    // multicast
        "::1/128",
        "fc00::/7",  // unique local
        "fe80::/10", // link local
        "ff00::/8",  // multicast
        "::/128",    // unspecified
    ]
    .iter()
    .map(|s| s.parse().expect("hardcoded net must parse"))
    .collect()
}

/// True if the IP must not be contacted.
pub(crate) fn ip_is_blocked(ip: &IpAddr) -> bool {
    blocked_nets().iter().any(|net| net.contains(ip))
}

/// Resolve `host` and reject the request if *any* resolved address is a
/// private/loopback/link-local address. Returns the port the URL implies.
///
/// This is the SSRF guard shared by `http_get`, `http_post` and `web_fetch`.
/// It is a fast pre-check with clear error messages; the hard enforcement
/// lives in the HTTP client's DNS resolver (`http::SsrfGuardResolver`),
/// which validates the *same* resolution whose addresses are used to open
/// the connection — closing the DNS-rebinding TOCTOU window between a
/// pre-check resolution and the client's own resolution at connect time.
/// Callers must also re-check every redirect hop (see `http.rs`).
pub(crate) async fn ssrf_check_url(url: &str) -> Result<(String, u16), ToolError> {
    let parsed: reqwest::Url = url
        .parse()
        .map_err(|e| ToolError::InvalidArgs(format!("invalid URL '{url}': {e}")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        other => {
            return Err(ToolError::Blocked(format!(
                "URL scheme '{other}' is not allowed (only http/https)"
            )))
        }
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| ToolError::InvalidArgs("URL has no host".to_string()))?
        .to_string();
    // Fast path: literal IP in the URL. `host_str()` keeps the
    // brackets on an IPv6 literal ("[::1]"), so strip them before
    // the parse — mirroring the browser sidecar's SSRF guard, which
    // strips brackets before its BlockList check. Without this the
    // parse fails and the URL falls into the DNS branch below,
    // which refuses it with a misleading "DNS resolution failed"
    // instead of the Blocked error (still fail-closed, but the
    // wrong category — and a public IPv6 literal could never pass).
    let literal_host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(&host);
    if let Ok(ip) = literal_host.parse::<IpAddr>() {
        if ip_is_blocked(&ip) {
            return Err(ToolError::Blocked(format!(
                "refusing to contact blocked IP address {ip}"
            )));
        }
    } else {
        // DNS resolution: block if ANY resolved address is private etc.
        let port = parsed.port_or_known_default().unwrap_or(443);
        let addrs = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|e| ToolError::Http(format!("DNS resolution failed for '{host}': {e}")))?;
        let mut any = false;
        for addr in addrs {
            any = true;
            if ip_is_blocked(&addr.ip()) {
                return Err(ToolError::Blocked(format!(
                    "host '{host}' resolves to blocked address {}",
                    addr.ip()
                )));
            }
        }
        if !any {
            return Err(ToolError::Http(format!("host '{host}' resolved to no addresses")));
        }
    }
    let port = parsed.port_or_known_default().unwrap_or(443);
    Ok((host, port))
}

// ---------------------------------------------------------------------------
// Test support (shared by module tests)
// ---------------------------------------------------------------------------

/// Test-only helpers. File and shell tests both consult `$DIAS_TOOL_ROOT`
/// (via `fs::tools_root`), which is process-global, so tests that touch it
/// must serialize on [`TestRoot`]'s lock.
#[cfg(test)]
pub(crate) mod test_support {
    use std::path::Path;
    use std::sync::{Mutex, MutexGuard};

    static LOCK: Mutex<()> = Mutex::new(());

    /// RAII guard: fresh temp dir as the tool root for the whole test.
    pub struct TestRoot {
        _guard: MutexGuard<'static, ()>,
        _dir: tempfile::TempDir,
    }

    impl TestRoot {
        pub fn new() -> Self {
            let guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = tempfile::tempdir().unwrap();
            std::env::set_var("DIAS_TOOL_ROOT", dir.path());
            Self { _guard: guard, _dir: dir }
        }

        pub fn path(&self) -> &Path {
            self._dir.path()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_ranges_cover_task_list() {
        for ip in [
            "127.0.0.1",
            "127.9.9.9",
            "10.0.0.1",
            "10.255.255.255",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.0.1",
            "192.168.1.100",
            "::1",
        ] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(ip_is_blocked(&ip), "{ip} should be blocked");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "93.184.216.34"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!ip_is_blocked(&ip), "{ip} should be allowed");
        }
        // 172.32.x.x is NOT in 172.16/12
        let ip: IpAddr = "172.32.0.1".parse().unwrap();
        assert!(!ip_is_blocked(&ip));
    }

    #[test]
    fn blocked_ranges_include_cgnat() {
        // 100.64.0.0/10 (RFC 6598 CGNAT) must be blocked: carrier NAT
        // space is not public internet.
        for ip in ["100.64.0.1", "100.100.100.100", "100.127.255.255"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(ip_is_blocked(&ip), "{ip} should be blocked");
        }
        // Just outside the range stays allowed.
        for ip in ["100.63.255.255", "100.128.0.1", "101.64.0.1"] {
            let ip: IpAddr = ip.parse().unwrap();
            assert!(!ip_is_blocked(&ip), "{ip} should be allowed");
        }
    }

    #[tokio::test]
    async fn ssrf_rejects_private_literal_and_scheme() {
        assert!(ssrf_check_url("http://127.0.0.1/x").await.is_err());
        assert!(ssrf_check_url("http://10.1.2.3/x").await.is_err());
        assert!(ssrf_check_url("http://192.168.1.1/x").await.is_err());
        assert!(ssrf_check_url("http://[::1]/x").await.is_err());
        // Bracketed IPv6 literals are judged as literals, not DNS
        // names: loopback is refused as Blocked (not "DNS failed")…
        let err = ssrf_check_url("http://[::1]/x").await.unwrap_err().to_string();
        assert!(err.contains("blocked"), "err={err}");
        // …and a public IPv6 literal passes without any DNS lookup.
        assert!(ssrf_check_url("http://[2606:4700:4700::1111]/x").await.is_ok());
        assert!(ssrf_check_url("ftp://example.com/x").await.is_err());
        assert!(ssrf_check_url("file:///etc/passwd").await.is_err());
    }

    #[tokio::test]
    async fn registry_dispatch_unknown_tool_errors() {
        let reg = ToolRegistry::with_builtins();
        assert_eq!(reg.tool_names().len(), 179); // +4 browser vision/coords + web_harvest + 8 desktop/cua + 4 x_social + code_exec
        let out = reg.dispatch("nope", serde_json::json!({})).await;
        assert!(out.get("error").is_some());
    }

    /// Gemini's function-declaration dialect requires an `items` schema
    /// on EVERY array-typed node; a single bare `{ "type": "array" }`
    /// anywhere in the catalog makes the provider reject the whole
    /// request with HTTP 400 ("...items: missing field"), silently
    /// killing every turn that carries the offending tool (this is how
    /// `create_xlsx`'s cell array went unnoticed — the tool itself
    /// worked, but group/1:1 turns died before the model ever ran).
    /// Walk every builtin schema recursively and lock the invariant.
    #[test]
    fn all_builtin_array_schemas_declare_items() {
        fn walk(tool: &str, path: &str, v: &Value, violations: &mut Vec<String>) {
            match v {
                Value::Object(map) => {
                    if map.get("type").and_then(Value::as_str) == Some("array")
                        && !map.contains_key("items")
                    {
                        violations.push(format!("{tool}: {path} is an array without `items`"));
                    }
                    for (k, child) in map {
                        walk(tool, &format!("{path}.{k}"), child, violations);
                    }
                }
                Value::Array(items) => {
                    for (i, child) in items.iter().enumerate() {
                        walk(tool, &format!("{path}[{i}]"), child, violations);
                    }
                }
                _ => {}
            }
        }
        let reg = ToolRegistry::with_builtins();
        let mut violations = Vec::new();
        for info in reg.catalog_infos() {
            walk(&info.name, "$", &info.input_schema, &mut violations);
        }
        assert!(
            violations.is_empty(),
            "array schemas missing `items` (Gemini rejects the whole request):\n{}",
            violations.join("\n")
        );
    }

    #[tokio::test]
    async fn search_tools_registry_finds_session_search_by_description() {
        // The escape hatch, end to end through registry dispatch: a
        // description-worded query (the model does not know the tool
        // name — that is the point) must surface `session_search` with
        // its toolset and full input schema.
        let reg = ToolRegistry::with_builtins();
        let out = reg
            .dispatch(
                "search_tools",
                serde_json::json!({"query": "search past conversations"}),
            )
            .await;
        let tools = out["tools"].as_array().expect("tools array in result");
        assert!(out["count"].as_u64().unwrap() > 0);
        let hit = tools
            .iter()
            .find(|t| t["name"] == "session_search")
            .expect("session_search must be discoverable by description");
        assert_eq!(hit["toolset"], "memory");
        assert_eq!(hit["input_schema"]["type"], "object");
        assert!(hit["input_schema"]["properties"].get("query").is_some());
    }

    #[tokio::test]
    async fn search_tools_registry_finds_itself_and_nonsense_is_empty() {
        let reg = ToolRegistry::with_builtins();
        let out = reg
            .dispatch("search_tools", serde_json::json!({"query": "search_tools"}))
            .await;
        let tools = out["tools"].as_array().expect("tools array in result");
        assert_eq!(tools[0]["name"], "search_tools");
        assert_eq!(tools[0]["toolset"], "discovery");

        let out = reg
            .dispatch("search_tools", serde_json::json!({"query": "zxqwv ukjplm"}))
            .await;
        assert_eq!(out["count"], 0);
        assert_eq!(out["tools"].as_array().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn function_definitions_cover_all_tools() {
        let reg = ToolRegistry::with_builtins();
        let defs = reg.function_definitions();
        assert_eq!(defs.len(), 179); // +4 browser vision/coords + web_harvest + 8 desktop/cua + 4 x_social + code_exec
        assert!(defs.iter().all(|d| d.get("parameters").is_some()));
    }

    #[test]
    fn all_tools_have_valid_tool_info_and_schemas() {
        let reg = ToolRegistry::with_builtins();
        assert_eq!(reg.tool_names().len(), 179); // +4 browser vision/coords + web_harvest + 8 desktop/cua + 4 x_social + code_exec
        for name in reg.tool_names() {
            let tool = reg.get(&name).unwrap_or_else(|| panic!("tool '{name}' missing"));
            assert!(!tool.name().is_empty(), "empty name");
            assert!(!tool.description().is_empty(), "empty description for {name}");
            // Schema must be a valid JSON-Schema object: type "object" with
            // a "properties" object, and every required key present in
            // properties.
            let schema = tool.schema();
            let obj = schema.as_object().unwrap_or_else(|| panic!("schema of {name} is not an object"));
            assert_eq!(
                obj.get("type").and_then(|t| t.as_str()),
                Some("object"),
                "schema of {name} must declare type: object"
            );
            let props = obj
                .get("properties")
                .and_then(|p| p.as_object())
                .unwrap_or_else(|| panic!("schema of {name} lacks properties object"));
            let required = obj
                .get("required")
                .and_then(|r| r.as_array())
                .cloned()
                .unwrap_or_default();
            // Empty properties is fine for arg-less tools (date_now,
            // uuid_new); otherwise every tool should document at least one
            // accepted argument.
            if props.is_empty() {
                assert!(
                    required.is_empty(),
                    "schema of {name} has no properties but requires args"
                );
            }
            for req in required {
                let key = req.as_str().unwrap_or_else(|| panic!("required entry of {name} not a string"));
                assert!(
                    props.contains_key(key),
                    "required arg '{key}' of {name} missing from properties"
                );
            }
        }
    }
}
