//! Native OS-level Desktop Computer Use (`desktop_*` toolset).
//!
//! Unlike `browser_*` (which drives only the bot's own Chromium profile),
//! these seven tools let a bot see and control the local operating system's
//! native desktop windows (IDE, spreadsheets, terminals, native apps):
//! - `desktop_screenshot`: DPI-aware screen/region capture + optional Vision analysis
//! - `desktop_windows`: list visible windows (Win32 `EnumWindows`), or focus / minimize / maximize
//! - `desktop_ui_tree`: read Windows UI Automation accessibility tree (`name`, `control_type`, `center`)
//! - `desktop_click`: DPI-aware move, click, double-click, right-click, or scroll at `(x, y)`
//! - `desktop_drag`: smooth DPI-aware pointer drag from `(from_x, from_y)` to `(to_x, to_y)`
//! - `desktop_type`: type Unicode text or send OS hotkeys (`Ctrl+C`, `Alt+Tab`, `Enter`, ...)
//! - `desktop_clipboard`: read (secret-shield redacted) or write the OS clipboard
//!
//! Safety boundaries:
//! - Global Emergency Kill-Switch (`DESKTOP_KILL_SWITCH` atomic): when paused by
//!   the owner via API/HUD/hotkey, EVERY `desktop_*` action is immediately blocked.
//! - `$DIAS_HOME/desktop-permissions.json` maps `screenshot` / `windows` /
//!   `ui_tree` / `click` / `drag` / `type` / `clipboard` to `"allow"` or `"deny"`
//!   (missing file or key = allow; re-read on every call).
//! - All coordinates are strictly validated against finite screen bounds (`0..=16384`).
//! - Clipboard reads pass through Dias's known-value [`secret_shield`].
//! - Windows helpers run with `powershell -NoProfile -NonInteractive -STA`,
//!   `CREATE_NO_WINDOW`, and Per-Monitor DPI awareness so pixel coordinates match 1:1
//!   on 125%/150%/200% HiDPI displays.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::process::Command;

use super::browser::current_bot_id;
use super::{hide_console_window, opt_bool, opt_str, opt_u64, Tool, ToolError};
use crate::server::state::dias_home_dir;

mod accessibility;
mod capture;
mod input;
#[cfg(test)]
mod tests;

pub use accessibility::*;
pub use capture::*;
pub use input::*;

const HELPER_TIMEOUT_SECS: u64 = 20;

/// Global emergency kill-switch: when `true`, all `desktop_*` tools refuse immediately.
static DESKTOP_KILL_SWITCH: AtomicBool = AtomicBool::new(false);

pub const DESKTOP_PERMISSION_KEYS: &[&str] = &[
    "screenshot",
    "windows",
    "ui_tree",
    "click",
    "drag",
    "type",
    "clipboard",
];

pub fn is_desktop_paused() -> bool {
    DESKTOP_KILL_SWITCH.load(Ordering::SeqCst)
}

pub fn set_desktop_paused(paused: bool) -> bool {
    DESKTOP_KILL_SWITCH.store(paused, Ordering::SeqCst);
    paused
}

fn now_epoch_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Permission gate ($DIAS_HOME/desktop-permissions.json)
// ---------------------------------------------------------------------------

pub fn desktop_permissions_path_at(home: &Path) -> PathBuf {
    home.join("desktop-permissions.json")
}

pub fn load_desktop_permissions_at(home: &Path) -> Value {
    let raw_map: serde_json::Map<String, Value> = std::fs::read_to_string(desktop_permissions_path_at(home))
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut out = serde_json::Map::new();
    for k in DESKTOP_PERMISSION_KEYS {
        let mode = raw_map
            .get(*k)
            .and_then(Value::as_str)
            .filter(|s| s.eq_ignore_ascii_case("deny"))
            .map(|_| "deny")
            .unwrap_or("allow");
        out.insert((*k).to_string(), Value::String(mode.to_string()));
    }
    Value::Object(out)
}

pub fn save_desktop_permissions_at(home: &Path, patch: &Value) -> Result<Value, String> {
    let obj = patch
        .as_object()
        .ok_or_else(|| "permissions payload must be a JSON object".to_string())?;
    let mut current = load_desktop_permissions_at(home)
        .as_object()
        .cloned()
        .unwrap_or_default();
    for (k, v) in obj {
        if !DESKTOP_PERMISSION_KEYS.contains(&k.as_str()) {
            continue;
        }
        let val = v.as_str().unwrap_or("allow");
        let normalized = if val.eq_ignore_ascii_case("deny") {
            "deny"
        } else {
            "allow"
        };
        current.insert(k.clone(), Value::String(normalized.to_string()));
    }
    let path = desktop_permissions_path_at(home);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let out = Value::Object(current);
    let body = serde_json::to_string_pretty(&out).map_err(|e| format!("encode error: {e}"))?;
    std::fs::write(&path, body).map_err(|e| format!("write error: {e}"))?;
    Ok(out)
}

pub(crate) fn check_desktop_permission_at(home: &Path, action: &str) -> Result<(), ToolError> {
    if is_desktop_paused() {
        return Err(ToolError::Blocked(
            "desktop control is paused by the owner's Emergency Kill-Switch. Wait until the owner resumes desktop control.".into(),
        ));
    }
    let path = desktop_permissions_path_at(home);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return Ok(());
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    if doc
        .get(action)
        .and_then(Value::as_str)
        .map(|s| s.trim().eq_ignore_ascii_case("deny"))
        .unwrap_or(false)
    {
        return Err(ToolError::Blocked(format!(
            "desktop action '{action}' is denied by {} (set \"{action}\": \"allow\" to enable)",
            path.display()
        )));
    }
    Ok(())
}

fn check_desktop_permission(action: &str) -> Result<(), ToolError> {
    let permission = if action == "windows_list" { "windows" } else { action };
    check_desktop_permission_at(&dias_home_dir(), permission)?;
    skydive_gate(action)
}

#[cfg(windows)]
const WIN_DPI_PREAMBLE: &str = r#"
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DiasDpi {
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr dpiContext);
    public static void Enable() {
        try { SetProcessDpiAwarenessContext((IntPtr)(-4)); } catch { try { SetProcessDPIAware(); } catch {} }
    }
}
"@
[DiasDpi]::Enable()
"#;

#[cfg(windows)]
async fn run_powershell(script: &str, env_pairs: &[(&str, &str)]) -> Result<String, ToolError> {
    let mut cmd = Command::new("powershell");
    hide_console_window(&mut cmd);
    // A timed-out helper must not click later. UIA labels are decoded as UTF-8 below.
    cmd.kill_on_drop(true).args([
        "-NoProfile",
        "-NonInteractive",
        "-STA",
        "-ExecutionPolicy",
        "Bypass",
        "-Command",
        &format!("[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)\n{script}"),
    ]);
    for (k, v) in env_pairs {
        cmd.env(k, v);
    }
    let out = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))?
        .map_err(|e| ToolError::Other(format!("powershell spawn failed: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Err(ToolError::Other(format!(
            "desktop helper failed ({}): {}",
            out.status,
            if !stderr.is_empty() { stderr } else { stdout }
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(windows))]
async fn run_cmd_simple(bin: &str, args: &[&str]) -> Result<String, ToolError> {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    let out = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.output())
        .await
        .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))?
        .map_err(|e| ToolError::Other(format!("failed to run '{bin}': {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ToolError::Other(format!("'{bin}' failed: {stderr}")));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

// ---------------------------------------------------------------------------
// desktop_windows
// ---------------------------------------------------------------------------

#[cfg(windows)]
fn start_names(args: &Value) -> Result<Vec<&str>, ToolError> {
    let names = args["apps"].as_array().filter(|a| (1..=8).contains(&a.len()))
        .ok_or_else(|| ToolError::InvalidArgs("open requires 1–8 app names".into()))?;
    let mut unique: Vec<&str> = Vec::new();
    for name in names {
        let name = name.as_str().map(str::trim)
            .filter(|n| !n.is_empty() && n.len() <= 128 && !n.contains(['/', '\\', ':']) && !n.chars().any(char::is_control))
            .ok_or_else(|| ToolError::InvalidArgs("expected a Start app name".into()))?;
        if !unique.iter().any(|other| other.eq_ignore_ascii_case(name)) {
            unique.push(name);
        }
    }
    Ok(unique)
}

#[cfg(windows)]
pub(crate) mod win;

pub struct DesktopWindows;

#[async_trait]
impl Tool for DesktopWindows {
    fn name(&self) -> &str {
        "desktop_windows"
    }

    fn description(&self) -> &str {
        "List visible native OS desktop windows (title, process, pid) or focus / minimize / \
         maximize a window by `title` substring or `pid`."
    }

    fn schema(&self) -> Value {
        let schema = json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "focus", "minimize", "maximize"],
                    "description": "Window action (default 'list')."
                },
                "title": {
                    "type": "string",
                    "description": "Case-insensitive window title substring (for focus/minimize/maximize or filtering list)."
                },
                "pid": {
                    "type": "integer",
                    "description": "Exact process id to target (for focus/minimize/maximize)."
                }
            },
            "required": [],
            "additionalProperties": false
        });
        #[cfg(windows)]
        let schema = {
            let mut schema = schema;
            schema["properties"]["action"]["enum"] = json!(["list", "focus", "minimize", "maximize", "open"]);
            schema["properties"]["apps"] = json!({
                "type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 8,
                "description": "Use action open to launch one or more Windows Start apps in order. Exact display names, e.g. Calculator, Paint, Google Chrome. No paths or arguments."
            });
            schema
        };
        schema
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let action = opt_str(&args, "action", "list").trim().to_lowercase();
        #[cfg(windows)]
        if action == "open" {
            return win::open(&args).await;
        }
        if !matches!(action.as_str(), "list" | "focus" | "minimize" | "maximize") {
            return Err(ToolError::InvalidArgs("unsupported window action".into()));
        }
        check_desktop_permission(if action == "list" { "windows_list" } else { "windows" })?;
        let title_filter = opt_str(&args, "title", "").trim().to_string();
        let pid_filter = args.get("pid").and_then(Value::as_u64);

        #[cfg(windows)]
        {
            win::control(&action, &title_filter, pid_filter).await
        }
        #[cfg(target_os = "macos")]
        {
            if action == "list" {
                let raw = run_cmd_simple(
                    "osascript",
                    &[
                        "-e",
                        "tell application \"System Events\" to get {name, unix id} of every process whose background only is false",
                    ],
                )
                .await?;
                return Ok(json!({ "windows_raw": raw }));
            }
            let _ = pid_filter;
            let script = format!("tell application \"{}\" to activate", title_filter.replace('"', ""));
            run_cmd_simple("osascript", &["-e", &script]).await?;
            Ok(json!({ "ok": true, "action": action, "title": title_filter }))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            let _ = pid_filter;
            if action == "list" {
                let raw = run_cmd_simple("wmctrl", &["-lp"]).await?;
                let wins: Vec<Value> = raw
                    .lines()
                    .take(40)
                    .map(|l| json!({ "raw": l }))
                    .collect();
                return Ok(json!({ "windows": wins }));
            }
            run_cmd_simple("wmctrl", &["-a", &title_filter]).await?;
            Ok(json!({ "ok": true, "action": action, "title": title_filter }))
        }
    }
}

// ---------------------------------------------------------------------------
// Skydive session policy — capability lives in machine-checkable
// mechanisms, not in trusting the model. When a Skydive session is
// active the core enforces, regardless of what the model asks:
// - teach mode: read-only (no click/drag/type/clipboard writes)
// - sensitive targets blocked: password fields, and elements whose
//   name implies send/delete/pay/submit need owner review first
// - rate limit: at most MAX_ACTIONS_PER_MINUTE desktop actions
// - every action audited to $DIAS_HOME/skydive-audit.jsonl
// - post-click verification: the streamed frame must change
// ---------------------------------------------------------------------------

pub const SKYDIVE_MAX_ACTIONS_PER_MINUTE: usize = 120;

#[cfg(windows)]
static BOT_MOVES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[cfg(windows)]
struct BotMovement;

#[cfg(windows)]
impl BotMovement {
    fn begin() -> Self {
        BOT_MOVES.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

#[cfg(windows)]
impl Drop for BotMovement {
    fn drop(&mut self) {
        BOT_MOVES.fetch_sub(1, Ordering::SeqCst);
    }
}

#[cfg(windows)]
fn takeover([x, y]: [i32; 2], point: [i32; 2]) -> bool {
    x.abs_diff(point[0]) > 12 || y.abs_diff(point[1]) > 12
}

#[cfg(windows)]
pub(crate) async fn watch_takeover() {
    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(point: *mut [i32; 2]) -> i32;
    }
    let mut origin = None;
    loop {
        let mut point = [0; 2];
        // SAFETY: POINT is two consecutive signed Windows LONGs.
        if BOT_MOVES.load(Ordering::SeqCst) != 0 || unsafe { GetCursorPos(&mut point) } == 0 {
            origin = None;
        } else {
            if takeover(*origin.get_or_insert(point), point) {
                set_desktop_paused(true);
                if let Some(signal) = crate::harness::cancel::current() {
                    signal.cancel();
                }
                return;
            }
        }
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[derive(Clone, Default)]
pub struct SkydiveSession {
    pub active: bool,
    pub teach: bool,
    pub bot_id: String,
    pub started_ms: u64,
    pub actions: u64,
    pub blocked: u64,
    pub pointer: Option<(i64, i64, u64)>,
    app_progress: Option<Value>,
    badge: Option<Arc<Vec<u8>>>,
    animate: bool,
}

fn skydive_state() -> &'static Mutex<(SkydiveSession, Vec<u64>)> {
    static STATE: OnceLock<Mutex<(SkydiveSession, Vec<u64>)>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new((SkydiveSession::default(), Vec::new())))
}

impl SkydiveSession {
    fn active_for(&self, bot_id: Option<&str>) -> bool {
        self.active && !self.bot_id.is_empty() && bot_id == Some(self.bot_id.as_str())
    }
}

pub(crate) fn skydive_teach_for(bot_id: Option<&str>) -> Option<bool> {
    let state = skydive_state().lock().unwrap();
    state.0.active_for(bot_id).then_some(state.0.teach)
}

pub fn skydive_start(bot_id: &str, teach: bool, badge: Option<&str>, animate: bool) -> Value {
    let badge = badge.filter(|s| s.len() == 240 * 48 * 4 / 3 * 4)
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok())
        .filter(|b| b.len() == 240 * 48 * 4).map(Arc::new);
    let mut state = skydive_state().lock().unwrap();
    state.0 = SkydiveSession {
        active: true,
        teach,
        bot_id: bot_id.to_string(),
        started_ms: now_epoch_millis() as u64,
        actions: 0,
        blocked: 0,
        pointer: None,
        app_progress: None,
        badge,
        animate,
    };
    state.1.clear();
    skydive_status_json_locked(&state.0)
}

pub fn skydive_stop() -> Value {
    let mut state = skydive_state().lock().unwrap();
    state.0.active = false;
    skydive_status_json_locked(&state.0)
}

pub fn skydive_set_teach(teach: bool) -> Value {
    let mut state = skydive_state().lock().unwrap();
    state.0.teach = teach;
    skydive_status_json_locked(&state.0)
}

fn skydive_status_json_locked(s: &SkydiveSession) -> Value {
    json!({
        "active": s.active,
        "teach": s.teach,
        "bot_id": s.bot_id,
        "started_ms": s.started_ms,
        "actions": s.actions,
        "blocked": s.blocked,
        "paused": is_desktop_paused(),
        "pointer": s.pointer,
        "app_progress": s.app_progress,
        "max_actions_per_minute": SKYDIVE_MAX_ACTIONS_PER_MINUTE,
    })
}

pub fn skydive_status_json() -> Value {
    let state = skydive_state().lock().unwrap();
    skydive_status_json_locked(&state.0)
}

/// Pure policy decision for one desktop action inside a session.
/// Returns Err(reason) when the machine gate blocks it.
pub fn skydive_policy_check(
    session: &SkydiveSession,
    action: &str,
    recent_action_ms: &[u64],
    now_ms: u64,
) -> Result<(), String> {
    if !session.active {
        return Ok(());
    }
    if action == "screenshot" {
        return Err(
            "Skydive is stream-only: read the live stream / accessibility tree, no screenshots."
                .into(),
        );
    }
    if session.teach && !matches!(action, "ui_tree" | "windows_list") {
        return Err(
            "Skydive teach mode is read-only: explain and point, do not act.".into(),
        );
    }
    let in_window = recent_action_ms
        .iter()
        .filter(|&&t| now_ms.saturating_sub(t) < 60_000)
        .count();
    if in_window >= SKYDIVE_MAX_ACTIONS_PER_MINUTE {
        return Err(format!(
            "Skydive rate limit: {SKYDIVE_MAX_ACTIONS_PER_MINUTE} desktop actions/minute reached; pause and report progress."
        ));
    }
    Ok(())
}

/// Elements the model may never activate without owner review:
/// password fields outright, send/delete/pay/submit by name.
pub fn skydive_sensitive_element(name: &str, control_type: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    if control_type.eq_ignore_ascii_case("password")
        || lower.contains("password")
        || lower.contains("mật khẩu")
    {
        return Some("password field");
    }
    const REVIEW_WORDS: &[&str] = &[
        "send", "gửi", "delete", "xóa", "remove", "pay", "thanh toán",
        "submit", "confirm payment", "place order", "đặt hàng",
    ];
    if REVIEW_WORDS.iter().any(|w| lower.contains(w)) {
        return Some("send/delete/pay/submit action");
    }
    None
}

fn skydive_audit(action: &str, detail: &str, allowed: bool) {
    let path = dias_home_dir().join("skydive-audit.jsonl");
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let line = json!({
        "ts_ms": now_epoch_millis() as u64,
        "action": action,
        "detail": detail,
        "allowed": allowed,
    })
    .to_string();
    use std::io::Write as _;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{line}");
    }
}

/// Gate every desktop action through the Skydive session policy.
/// Called from check_desktop_permission so no tool can bypass it.
pub fn skydive_gate(action: &str) -> Result<(), ToolError> {
    let now = now_epoch_millis() as u64;
    let mut state = skydive_state().lock().unwrap();
    if !state.0.active {
        return Ok(());
    }
    let decision = if state.0.active_for(super::browser::context_bot_id().as_deref()) {
        skydive_policy_check(&state.0, action, &state.1, now)
    } else {
        Err("Skydive is reserved for the selected bot.".into())
    };
    match decision {
        Ok(()) => {
            state.0.actions += 1;
            state.1.push(now);
            let cutoff = now.saturating_sub(60_000);
            state.1.retain(|&t| t >= cutoff);
            drop(state);
            skydive_audit(action, "", true);
            Ok(())
        }
        Err(reason) => {
            state.0.blocked += 1;
            drop(state);
            skydive_audit(action, &reason, false);
            Err(ToolError::Blocked(reason))
        }
    }
}
