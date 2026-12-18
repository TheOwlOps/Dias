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
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine as _;
use serde_json::{json, Value};
use tokio::process::Command;

use super::browser::current_bot_id;
use super::{hide_console_window, opt_bool, opt_str, opt_u64, Tool, ToolError};
use crate::server::state::dias_home_dir;

const MAX_COORD: i64 = 16_384;
const MAX_SCREENSHOTS_PER_BOT: usize = 20;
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

/// On-demand full-screen PNG capture encoded as base64 for the Live Desktop View API.
/// Bypassed by kill-switch ONLY for owner UI preview? No, owner UI preview is read-only
/// and safe even while bot desktop actions are paused.
pub async fn capture_owner_preview_base64() -> Result<Value, ToolError> {
    let tmp = std::env::temp_dir().join(format!(
        "dias_desktop_preview_{}_{}.png",
        std::process::id(),
        now_epoch_millis()
    ));
    let (width, height) = capture_screen_png(&tmp, None).await?;
    let bytes = std::fs::read(&tmp)?;
    let _ = std::fs::remove_file(&tmp);
    Ok(json!({
        "image_base64": base64::engine::general_purpose::STANDARD.encode(&bytes),
        "mime": "image/png",
        "width": width,
        "height": height,
        "bytes": bytes.len(),
        "paused": is_desktop_paused(),
    }))
}

// ---------------------------------------------------------------------------
// Input validation & key translation
// ---------------------------------------------------------------------------

pub(crate) fn parse_screen_coord(args: &Value, key: &str) -> Result<i64, ToolError> {
    let v = args
        .get(key)
        .and_then(|n| {
            n.as_i64()
                .or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f.round() as i64))
        })
        .ok_or_else(|| ToolError::InvalidArgs(format!("missing or invalid integer '{key}'")))?;
    if !(0..=MAX_COORD).contains(&v) {
        return Err(ToolError::InvalidArgs(format!(
            "coordinate '{key}'={v} is out of bounds (0..={MAX_COORD})"
        )));
    }
    Ok(v)
}

/// Convert human-readable hotkey specs like `Ctrl+Shift+P`, `Alt+Tab`, `Enter`
/// into Windows `SendKeys` syntax (and validate the key spec).
pub(crate) fn parse_sendkeys_combo(raw: &str) -> Result<String, ToolError> {
    let spec = raw.trim();
    if spec.is_empty() || spec.len() > 64 {
        return Err(ToolError::InvalidArgs(
            "key must be a non-empty key name or combo (e.g. 'Enter', 'Ctrl+C', 'Alt+Tab')".into(),
        ));
    }
    let parts: Vec<&str> = spec
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        return Err(ToolError::InvalidArgs("empty key combination".into()));
    }
    let mut mods = String::new();
    let (mod_slice, key_part) = if parts.len() > 1 {
        (&parts[..parts.len() - 1], parts[parts.len() - 1])
    } else {
        (&[][..], parts[0])
    };
    for m in mod_slice {
        match m.to_lowercase().as_str() {
            "ctrl" | "control" => mods.push('^'),
            "alt" | "option" => mods.push('%'),
            "shift" => mods.push('+'),
            "win" | "windows" | "meta" | "super" | "cmd" => mods.push_str("{LWIN}"),
            other => {
                return Err(ToolError::InvalidArgs(format!(
                    "unknown key modifier '{other}' (use Ctrl, Alt, Shift)"
                )));
            }
        }
    }
    let mapped = match key_part.to_lowercase().as_str() {
        "win" | "windows" | "meta" | "super" | "cmd" => "{LWIN}".to_string(),
        "enter" | "return" => "{ENTER}".to_string(),
        "tab" => "{TAB}".to_string(),
        "esc" | "escape" => "{ESC}".to_string(),
        "backspace" | "bs" => "{BACKSPACE}".to_string(),
        "delete" | "del" => "{DELETE}".to_string(),
        "space" => " ".to_string(),
        "up" | "arrowup" => "{UP}".to_string(),
        "down" | "arrowdown" => "{DOWN}".to_string(),
        "left" | "arrowleft" => "{LEFT}".to_string(),
        "right" | "arrowright" => "{RIGHT}".to_string(),
        "home" => "{HOME}".to_string(),
        "end" => "{END}".to_string(),
        "pageup" | "pgup" => "{PGUP}".to_string(),
        "pagedown" | "pgdn" => "{PGDN}".to_string(),
        "f1" => "{F1}".to_string(),
        "f2" => "{F2}".to_string(),
        "f3" => "{F3}".to_string(),
        "f4" => "{F4}".to_string(),
        "f5" => "{F5}".to_string(),
        "f6" => "{F6}".to_string(),
        "f7" => "{F7}".to_string(),
        "f8" => "{F8}".to_string(),
        "f9" => "{F9}".to_string(),
        "f10" => "{F10}".to_string(),
        "f11" => "{F11}".to_string(),
        "f12" => "{F12}".to_string(),
        single if single.chars().count() == 1 => {
            let c = single.chars().next().unwrap();
            if "+^%~(){}[]".contains(c) {
                format!("{{{c}}}")
            } else {
                single.to_string()
            }
        }
        other => {
            return Err(ToolError::InvalidArgs(format!(
                "unsupported key '{other}' (use a single character or Enter/Tab/Esc/Backspace/Delete/Space/Up/Down/Left/Right/Home/End/PageUp/PageDown/F1..F12)"
            )));
        }
    };
    Ok(format!("{mods}{mapped}"))
}

fn screenshot_dir_at(home: &Path, bot_id: &str) -> PathBuf {
    let safe: String = bot_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let safe = if safe.is_empty() { "default" } else { &safe };
    home.join("bots").join(safe).join("screenshots")
}

pub(crate) fn prune_desktop_screenshots(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, SystemTime)> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("desktop_") && n.ends_with(".png"))
                .unwrap_or(false)
        })
        .map(|p| {
            let mtime = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            (p, mtime)
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by_key(|(_, ts)| *ts);
    let drop_n = files.len() - keep;
    for (p, _) in files.into_iter().take(drop_n) {
        let _ = std::fs::remove_file(p);
    }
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
// 1. desktop_screenshot
// ---------------------------------------------------------------------------

pub struct DesktopScreenshot;

#[async_trait]
impl Tool for DesktopScreenshot {
    fn name(&self) -> &str {
        "desktop_screenshot"
    }

    fn description(&self) -> &str {
        "Capture a DPI-aware PNG screenshot of the local OS desktop (full primary monitor, or an \
         optional crop `x`, `y`, `width`, `height`) so pixel coordinates match `desktop_click` 1:1 \
         on HiDPI displays. Pass `question` to run Dias's built-in Vision model on the capture in \
         the same call."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "x": { "type": "integer", "description": "Optional crop left pixel." },
                "y": { "type": "integer", "description": "Optional crop top pixel." },
                "width": { "type": "integer", "description": "Optional crop width in pixels." },
                "height": { "type": "integer", "description": "Optional crop height in pixels." },
                "question": {
                    "type": "string",
                    "description": "Optional visual question to analyze the captured desktop screenshot immediately."
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("screenshot")?;
        let bot_id = current_bot_id();
        let dir = screenshot_dir_at(&dias_home_dir(), &bot_id);
        std::fs::create_dir_all(&dir)?;
        let out_path = dir.join(format!("desktop_{}.png", now_epoch_millis()));

        let crop = match (
            args.get("x"),
            args.get("y"),
            args.get("width"),
            args.get("height"),
        ) {
            (Some(_), Some(_), Some(_), Some(_)) => Some((
                parse_screen_coord(&args, "x")?,
                parse_screen_coord(&args, "y")?,
                parse_screen_coord(&args, "width")?.max(1),
                parse_screen_coord(&args, "height")?.max(1),
            )),
            _ => None,
        };

        let (width, height) = capture_screen_png(&out_path, crop).await?;
        prune_desktop_screenshots(&dir, MAX_SCREENSHOTS_PER_BOT);
        let bytes = std::fs::read(&out_path)?;
        let mut resp = json!({
            "path": out_path.display().to_string(),
            "width": width,
            "height": height,
            "bytes": bytes.len(),
            "format": "png",
            "dpi_aware": true,
        });
        let question = opt_str(&args, "question", "").trim();
        if !question.is_empty() {
            let analysis =
                super::vision::analyze_image_bytes(&bytes, "image/png", question).await?;
            resp["analysis"] = Value::String(analysis);
        }
        Ok(resp)
    }
}

async fn capture_screen_png(
    path: &Path,
    crop: Option<(i64, i64, i64, i64)>,
) -> Result<(i64, i64), ToolError> {
    #[cfg(windows)]
    {
        let script = format!(
            "{WIN_DPI_PREAMBLE}\n{}",
            r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
$x = if ($env:DIAS_CX) { [int]$env:DIAS_CX } else { $bounds.X }
$y = if ($env:DIAS_CY) { [int]$env:DIAS_CY } else { $bounds.Y }
$w = if ($env:DIAS_CW) { [int]$env:DIAS_CW } else { $bounds.Width }
$h = if ($env:DIAS_CH) { [int]$env:DIAS_CH } else { $bounds.Height }
$bmp = New-Object System.Drawing.Bitmap($w, $h)
$g = [System.Drawing.Graphics]::FromImage($bmp)
$g.CopyFromScreen($x, $y, 0, 0, $bmp.Size)
$bmp.Save($env:DIAS_OUT, [System.Drawing.Imaging.ImageFormat]::Png)
$g.Dispose()
$bmp.Dispose()
Write-Output "$w,$h"
"#
        );
        let path_s = path.to_string_lossy().to_string();
        let (cx, cy, cw, ch) = match crop {
            Some((x, y, w, h)) => (x.to_string(), y.to_string(), w.to_string(), h.to_string()),
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        let raw = run_powershell(
            &script,
            &[
                ("DIAS_OUT", &path_s),
                ("DIAS_CX", &cx),
                ("DIAS_CY", &cy),
                ("DIAS_CW", &cw),
                ("DIAS_CH", &ch),
            ],
        )
        .await?;
        let mut it = raw.split(',');
        let w = it
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        let h = it
            .next()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0);
        Ok((w, h))
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("screencapture");
        cmd.arg("-x");
        if let Some((x, y, w, h)) = crop {
            cmd.arg("-R").arg(format!("{x},{y},{w},{h}"));
        }
        cmd.arg(path);
        let st = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.status())
            .await
            .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))??;
        if !st.success() {
            return Err(ToolError::Other(format!("screencapture exited with {st}")));
        }
        Ok((crop.map(|c| c.2).unwrap_or(0), crop.map(|c| c.3).unwrap_or(0)))
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let _ = crop;
        let st = Command::new("scrot").arg(path).status().await?;
        if !st.success() {
            return Err(ToolError::Other(format!("scrot exited with {st}")));
        }
        Ok((0, 0))
    }
}

// ---------------------------------------------------------------------------
// 2. desktop_windows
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
async fn open_start_apps(args: &Value) -> Result<Value, ToolError> {
    let names = start_names(args)?;
    let mut results = Vec::new();
    for (index, name) in names.iter().enumerate() {
        if crate::harness::cancel::is_cancelled() {
            break;
        }
        check_desktop_permission("windows")?;
        let progress = |status: &str| {
            let mut state = skydive_state().lock().unwrap();
            if state.0.active_for(super::browser::context_bot_id().as_deref()) {
                state.0.app_progress = Some(json!({
                    "name": name, "index": index + 1, "total": names.len(), "status": status, "at": now_epoch_millis() as u64
                }));
            }
        };
        progress("opening");
        // Resolve locally. Never pass a model-supplied path, command or AppID to the shell.
        let raw = run_powershell(r#"
$ErrorActionPreference = 'Stop'
$name = $env:DIAS_APP
$matchesFound = @(Get-StartApps | Where-Object { $_.Name -eq $name })
if ($matchesFound.Count -ne 1) { Write-Output 'unresolved'; exit }
$folder = (New-Object -ComObject Shell.Application).Namespace('shell:AppsFolder')
$item = $folder.ParseName($matchesFound[0].AppID)
if (!$item) { Write-Output 'unresolved'; exit }
$item.InvokeVerb()
for ($i = 0; $i -lt 20; $i++) {
    Start-Sleep -Milliseconds 200
    foreach ($p in Get-Process) {
        if ($p.MainWindowHandle -eq 0) { continue }
        $title = $p.MainWindowTitle
        if ($p.ProcessName -eq $name -or $title -eq $name -or $title.EndsWith(" - $name", [StringComparison]::OrdinalIgnoreCase)) {
            Write-Output 'visible'
            exit
        }
    }
}
Write-Output 'unverified'
"#, &[("DIAS_APP", name)]).await;
        let status = match raw.as_deref() {
            Ok("visible") => "visible",
            Ok("unresolved") => "unresolved",
            Ok("unverified") => "unverified",
            _ => "error",
        };
        progress(status);
        results.push(json!({"name": name, "status": status}));
    }
    Ok(json!({"apps": results, "ok": results.len() == names.len() && results.iter().all(|v| v["status"] == "visible")}))
}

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
            return open_start_apps(&args).await;
        }
        if !matches!(action.as_str(), "list" | "focus" | "minimize" | "maximize") {
            return Err(ToolError::InvalidArgs("unsupported window action".into()));
        }
        check_desktop_permission(if action == "list" { "windows_list" } else { "windows" })?;
        let title_filter = opt_str(&args, "title", "").trim().to_string();
        let pid_filter = args.get("pid").and_then(Value::as_u64);

        #[cfg(windows)]
        {
            let script = r#"
Add-Type @"
using System;
using System.Text;
using System.Collections.Generic;
using System.Runtime.InteropServices;
public class DiasWin {
    public delegate bool EnumProc(IntPtr hWnd, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc lpEnumFunc, IntPtr lParam);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hWnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hWnd, StringBuilder lpString, int nMaxCount);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hWnd, out uint lpdwProcessId);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr hWnd);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hWnd, int nCmdShow);
    public class WinInfo { public IntPtr Hwnd; public uint Pid; public string Title; }
    public static List<WinInfo> AllVisible() {
        var res = new List<WinInfo>();
        EnumWindows((h, l) => {
            if (!IsWindowVisible(h)) return true;
            var sb = new StringBuilder(512);
            if (GetWindowText(h, sb, 512) > 0) {
                uint pid;
                GetWindowThreadProcessId(h, out pid);
                res.Add(new WinInfo { Hwnd = h, Pid = pid, Title = sb.ToString() });
            }
            return true;
        }, IntPtr.Zero);
        return res;
    }
}
"@
$wins = [DiasWin]::AllVisible()
$action = $env:DIAS_ACTION
$needle = $env:DIAS_TITLE
$pidStr = $env:DIAS_PID
if ($action -eq "list") {
    $list = @()
    foreach ($w in $wins) {
        if ($needle -and ($w.Title -notlike "*$needle*")) { continue }
        $pname = ""
        try { $pname = (Get-Process -Id $w.Pid -ErrorAction Stop).ProcessName } catch {}
        $list += [PSCustomObject]@{ pid = [int]$w.Pid; process = $pname; title = $w.Title }
    }
    $list | Select-Object -First 40 | ConvertTo-Json -Compress
} else {
    $target = $null
    foreach ($w in $wins) {
        if ($pidStr -and ($w.Pid -eq [uint32]$pidStr)) { $target = $w; break }
        if ($needle -and ($w.Title -like "*$needle*")) { $target = $w; break }
    }
    if (-not $target) { Write-Error "no matching window found"; exit 1 }
    $h = $target.Hwnd
    if ($action -eq "minimize") { [DiasWin]::ShowWindow($h, 6) | Out-Null }
    elseif ($action -eq "maximize") { [DiasWin]::ShowWindow($h, 3) | Out-Null; [DiasWin]::SetForegroundWindow($h) | Out-Null }
    else { [DiasWin]::ShowWindow($h, 9) | Out-Null; [DiasWin]::SetForegroundWindow($h) | Out-Null }
    $pname = ""
    try { $pname = (Get-Process -Id $target.Pid -ErrorAction Stop).ProcessName } catch {}
    [PSCustomObject]@{ ok = $true; action = $action; pid = [int]$target.Pid; process = $pname; title = $target.Title } | ConvertTo-Json -Compress
}
"#;
            let pid_s = pid_filter.map(|p| p.to_string()).unwrap_or_default();
            let raw = run_powershell(
                script,
                &[
                    ("DIAS_ACTION", &action),
                    ("DIAS_TITLE", &title_filter),
                    ("DIAS_PID", &pid_s),
                ],
            )
            .await?;
            if action == "list" {
                let parsed: Value = if raw.is_empty() {
                    Value::Array(Vec::new())
                } else {
                    match serde_json::from_str::<Value>(&raw).unwrap_or(Value::Array(Vec::new())) {
                        Value::Array(a) => Value::Array(a),
                        single @ Value::Object(_) => Value::Array(vec![single]),
                        _ => Value::Array(Vec::new()),
                    }
                };
                return Ok(json!({ "windows": parsed }));
            }
            let parsed: Value =
                serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "ok": true }));
            Ok(parsed)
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
// 3. desktop_ui_tree (Accessibility / UI Automation tree)
// ---------------------------------------------------------------------------

pub struct DesktopUiTree;

#[async_trait]
impl Tool for DesktopUiTree {
    fn name(&self) -> &str {
        "desktop_ui_tree"
    }

    fn description(&self) -> &str {
        "Inspect the OS Accessibility / UI Automation tree of the active desktop window (or a \
         window matched by `title` substring / `pid`), returning interactive elements with their \
         `name`, `control_type`, `automation_id`, bounding box, and clickable `center` `[x, y]`. \
         Pass the returned element_id to desktop_click_element; re-read after changes."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "title": {
                    "type": "string",
                    "description": "Optional window title substring (defaults to currently focused window)."
                },
                "pid": {
                    "type": "integer",
                    "description": "Optional exact process id to inspect."
                },
                "limit": {
                    "type": "integer",
                    "description": "Maximum UI elements to return (default 60, max 150)."
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("ui_tree")?;
        let title_filter = opt_str(&args, "title", "").trim().to_string();
        let pid_filter = args.get("pid").and_then(Value::as_u64);
        let limit = opt_u64(&args, "limit", 60).clamp(5, 150);

        #[cfg(windows)]
        {
            let script = format!(
                "{WIN_DPI_PREAMBLE}\n{}",
                r#"
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DiasFg {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
"@
$root = $null
$needle = $env:DIAS_TITLE
$pidStr = $env:DIAS_PID
$cap = [int]$env:DIAS_LIMIT
if ($needle -or $pidStr) {
    $desktop = [System.Windows.Automation.AutomationElement]::RootElement
    $wins = $desktop.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)
    for ($i = 0; $i -lt $wins.Count; $i++) {
        $w = $wins.Item($i)
        if ($pidStr -and ($w.Current.ProcessId -eq [int]$pidStr)) { $root = $w; break }
        if ($needle -and ($w.Current.Name -like "*$needle*")) { $root = $w; break }
    }
} else {
    $fg = [DiasFg]::GetForegroundWindow()
    if ($fg -ne [IntPtr]::Zero) {
        try { $root = [System.Windows.Automation.AutomationElement]::FromHandle($fg) } catch {}
    }
}
if (-not $root) {
    [PSCustomObject]@{ window = $null; elements = @() } | ConvertTo-Json -Compress
    exit 0
}
$winName = $root.Current.Name
$winPid = $root.Current.ProcessId
$all = $root.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition)
$els = @()
for ($i = 0; $i -lt $all.Count -and $els.Count -lt $cap; $i++) {
    try {
        $el = $all.Item($i)
        $c = $el.Current
        if ($c.IsOffscreen) { continue }
        $r = $c.BoundingRectangle
        if ($r.Width -le 1 -or $r.Height -le 1 -or [double]::IsInfinity($r.X) -or [double]::IsNaN($r.X)) { continue }
        $name = if ($c.Name) { $c.Name.Trim() } else { "" }
        $aid = if ($c.AutomationId) { $c.AutomationId.Trim() } else { "" }
        $ctype = $c.ControlType.ProgrammaticName -replace '^ControlType\.', ''
        if (-not $name -and -not $aid) { continue }
        $cx = [int][Math]::Round($r.X + $r.Width / 2.0)
        $cy = [int][Math]::Round($r.Y + $r.Height / 2.0)
        $els += [PSCustomObject]@{
            name = $name
            control_type = $ctype
            automation_id = $aid
            bounds = @([int]$r.X, [int]$r.Y, [int]$r.Width, [int]$r.Height)
            center = @($cx, $cy)
        }
    } catch {}
}
[PSCustomObject]@{
    window = [PSCustomObject]@{ title = $winName; pid = $winPid }
    count = $els.Count
    elements = $els
} | ConvertTo-Json -Depth 5 -Compress
"#
            );
            let pid_s = pid_filter.map(|p| p.to_string()).unwrap_or_default();
            let raw = run_powershell(
                &script,
                &[
                    ("DIAS_TITLE", &title_filter),
                    ("DIAS_PID", &pid_s),
                    ("DIAS_LIMIT", &limit.to_string()),
                ],
            )
            .await?;
            let mut parsed: Value = serde_json::from_str(&raw)
                .unwrap_or_else(|_| json!({ "window": null, "count": 0, "elements": [] }));
            // Addressable element ids for desktop_click_element.
            register_ui_elements(&mut parsed);
            Ok(parsed)
        }
        #[cfg(target_os = "macos")]
        {
            // Accessibility tree via JXA/System Events: frontmost
            // process, walk UI elements with position/size/role.
            let _ = (title_filter, pid_filter);
            let script = format!(
                r#"
const se = Application("System Events");
const proc = se.processes.whose({{ frontmost: true }})[0];
const win = proc.windows[0];
const cap = {limit};
let els = [];
function walk(el, depth) {{
  if (els.length >= cap || depth > 6) return;
  try {{
    const pos = el.position();
    const size = el.size();
    const name = (el.name() || el.description() || el.title() || "").toString().trim();
    const role = (el.role() || "").toString().replace("AX", "");
    if (name && size[0] > 1 && size[1] > 1) {{
      els.push({{
        name: name,
        control_type: role,
        automation_id: "",
        bounds: [Math.round(pos[0]), Math.round(pos[1]), Math.round(size[0]), Math.round(size[1])],
        center: [Math.round(pos[0] + size[0] / 2), Math.round(pos[1] + size[1] / 2)]
      }});
    }}
    const kids = el.uiElements();
    for (let i = 0; i < kids.length && els.length < cap; i++) walk(kids[i], depth + 1);
  }} catch (e) {{}}
}}
walk(win, 0);
JSON.stringify({{
  window: {{ title: (win.name() || "").toString(), pid: proc.unixId() }},
  count: els.length,
  elements: els
}});
"#
            );
            let raw = run_cmd_simple("osascript", &["-l", "JavaScript", "-e", &script]).await?;
            let mut parsed: Value = serde_json::from_str(raw.trim())
                .unwrap_or_else(|_| json!({ "window": null, "count": 0, "elements": [] }));
            register_ui_elements(&mut parsed);
            Ok(parsed)
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            // Accessibility tree via AT-SPI (python3 + gi). Falls
            // back to an empty tree with a note when AT-SPI is off.
            let _ = (title_filter, pid_filter);
            let script = format!(
                r#"
import json, sys
try:
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
except Exception as e:
    print(json.dumps({{"window": None, "count": 0, "elements": [], "note": f"AT-SPI unavailable: {{e}}"}}))
    sys.exit(0)
cap = {limit}
els = []
def walk(node, depth):
    if len(els) >= cap or depth > 8:
        return
    try:
        name = (node.get_name() or "").strip()
        role = node.get_role_name() or ""
        comp = node.get_component_iface()
        if name and comp:
            r = comp.get_extents(Atspi.CoordType.SCREEN)
            if r.width > 1 and r.height > 1:
                els.append({{
                    "name": name,
                    "control_type": role,
                    "automation_id": "",
                    "bounds": [r.x, r.y, r.width, r.height],
                    "center": [r.x + r.width // 2, r.y + r.height // 2],
                }})
        for i in range(node.get_child_count()):
            if len(els) >= cap:
                break
            walk(node.get_child_at_index(i), depth + 1)
    except Exception:
        pass
desktop = Atspi.get_desktop(0)
win_title = ""
for i in range(desktop.get_child_count()):
    app = desktop.get_child_at_index(i)
    for j in range(app.get_child_count()):
        win = app.get_child_at_index(j)
        try:
            states = win.get_state_set()
            if states.contains(Atspi.StateType.ACTIVE):
                win_title = win.get_name() or ""
                walk(win, 0)
                raise StopIteration
        except StopIteration:
            break
        except Exception:
            continue
    if els:
        break
print(json.dumps({{"window": {{"title": win_title, "pid": 0}}, "count": len(els), "elements": els}}))
"#
            );
            let raw = run_cmd_simple("python3", &["-c", &script]).await?;
            let mut parsed: Value = serde_json::from_str(raw.trim())
                .unwrap_or_else(|_| json!({ "window": null, "count": 0, "elements": [] }));
            register_ui_elements(&mut parsed);
            Ok(parsed)
        }
    }
}

/// Native X11 input engine (libX11/libXtst via ctypes): click,
/// drag, scroll, typing. No xdotool dependency.
#[cfg(all(not(windows), not(target_os = "macos")))]
const X11_INPUT_SCRIPT: &str = r##"
import ctypes, os, sys, time
x11 = ctypes.CDLL("libX11.so.6")
xtst = None
for name in (os.environ.get("DIAS_XTST", ""), "libXtst.so.6", "libXtst.so"):
    if not name:
        continue
    try:
        xtst = ctypes.CDLL(name); break
    except OSError:
        pass
x11.XOpenDisplay.restype = ctypes.c_void_p
dpy = x11.XOpenDisplay(os.environ.get("DISPLAY", ":0").encode())
if not dpy:
    print("no-display"); sys.exit(1)
root = x11.XDefaultRootWindow(ctypes.c_void_p(dpy))
x, y = int(os.environ["DIAS_X"]), int(os.environ["DIAS_Y"])
act = os.environ.get("DIAS_ACT", "click")
delta = int(os.environ.get("DIAS_DELTA", "-3"))
if not (act == "type" and x == 0 and y == 0):
    x11.XWarpPointer(ctypes.c_void_p(dpy), 0, root, 0, 0, 0, 0, x, y)
    x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.005)
def focus_under_pointer():
    win = root
    for _ in range(8):
        child = ctypes.c_ulong(0)
        x11.XQueryPointer(ctypes.c_void_p(dpy), win, ctypes.byref(ctypes.c_ulong(0)),
                          ctypes.byref(child), ctypes.byref(ctypes.c_int(0)),
                          ctypes.byref(ctypes.c_int(0)), ctypes.byref(ctypes.c_int(0)),
                          ctypes.byref(ctypes.c_int(0)), ctypes.byref(ctypes.c_uint(0)))
        if not child.value:
            break
        win = child.value
    globals()["_fw"]=win
    if win != root:
        x11.XSetInputFocus(ctypes.c_void_p(dpy), win, 1, 0)
        x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.01)
def button(btn):
    if xtst:
        xtst.XTestFakeButtonEvent(ctypes.c_void_p(dpy), btn, True, 0)
        x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.005)
        xtst.XTestFakeButtonEvent(ctypes.c_void_p(dpy), btn, False, 0)
    else:
        # XSendEvent fallback to the window under the pointer.
        child = ctypes.c_ulong(0); rx, ry = ctypes.c_int(0), ctypes.c_int(0)
        wx, wy = ctypes.c_int(0), ctypes.c_int(0); mask = ctypes.c_uint(0)
        x11.XQueryPointer(ctypes.c_void_p(dpy), root, ctypes.byref(ctypes.c_ulong(0)),
                          ctypes.byref(child), ctypes.byref(rx), ctypes.byref(ry),
                          ctypes.byref(wx), ctypes.byref(wy), ctypes.byref(mask))
        target = child.value or root
        class XButtonEvent(ctypes.Structure):
            _fields_ = [("type", ctypes.c_int), ("serial", ctypes.c_ulong),
                        ("send_event", ctypes.c_int), ("display", ctypes.c_void_p),
                        ("window", ctypes.c_ulong), ("root", ctypes.c_ulong),
                        ("subwindow", ctypes.c_ulong), ("time", ctypes.c_ulong),
                        ("x", ctypes.c_int), ("y", ctypes.c_int),
                        ("x_root", ctypes.c_int), ("y_root", ctypes.c_int),
                        ("state", ctypes.c_uint), ("button", ctypes.c_uint),
                        ("same_screen", ctypes.c_int)]
        for typ, mask_ in ((4, 0x4), (5, 0x8)):  # ButtonPress/Release
            ev = XButtonEvent(typ, 0, 1, dpy, target, root, 0, 0,
                              wx.value, wy.value, x, y, 0, btn, 1)
            x11.XSendEvent(ctypes.c_void_p(dpy), target, True, mask_, ctypes.byref(ev))
            x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.005)
def key_event(keysym, press):
    code = x11.XKeysymToKeycode(ctypes.c_void_p(dpy), keysym)
    if code:
        xtst.XTestFakeKeyEvent(ctypes.c_void_p(dpy), code, press, 0)
        x11.XFlush(ctypes.c_void_p(dpy))
        time.sleep(0.01)
def type_text(text):
    shift = {"!": "1", "@": "2", "#": "3", "$": "4", "%": "5", "^": "6",
             "&": "7", "*": "8", "(": "9", ")": "0", "_": "-", "+": "=",
             "{": "[", "}": "]", "|": "\\", ":": ";", '"': "'", "<": ",",
             ">": ".", "?": "/", "~": "`"}
    for ch in text:
        if ch == "\n":
            key_event(0xFF0D, True); key_event(0xFF0D, False)
        elif ch == "\t":
            key_event(0xFF09, True); key_event(0xFF09, False)
        elif ch.isupper() or ch in shift:
            base = shift.get(ch, ch.lower())
            key_event(0xFFE1, True)
            key_event(ord(base), True); key_event(ord(base), False)
            key_event(0xFFE1, False)
        else:
            key_event(ord(ch), True); key_event(ord(ch), False)
        x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.004)
if act == "type":
    if x or y:
        button(1)
        time.sleep(0.05)
    x11.XAutoRepeatOff(ctypes.c_void_p(dpy))
    x11.XSync(ctypes.c_void_p(dpy), False)
    type_text(os.environ.get("DIAS_TEXT", ""))
    x11.XAutoRepeatOn(ctypes.c_void_p(dpy))
    x11.XFlush(ctypes.c_void_p(dpy))
elif act == "drag":
    x2, y2 = int(os.environ["DIAS_X2"]), int(os.environ["DIAS_Y2"])
    if xtst:
        xtst.XTestFakeButtonEvent(ctypes.c_void_p(dpy), 1, True, 0)
        x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.05)
        for i in range(1, 11):
            x11.XWarpPointer(ctypes.c_void_p(dpy), 0, root, 0, 0, 0, 0,
                             x + (x2 - x) * i // 10, y + (y2 - y) * i // 10)
            x11.XFlush(ctypes.c_void_p(dpy)); time.sleep(0.02)
        xtst.XTestFakeButtonEvent(ctypes.c_void_p(dpy), 1, False, 0)
elif act == "move":
    pass
elif act == "right_click":
    button(3)
elif act == "double_click":
    button(1); time.sleep(0.06); button(1)
elif act == "scroll":
    for _ in range(max(1, abs(delta))):
        button(4 if delta >= 0 else 5)
else:
    button(1)
x11.XFlush(ctypes.c_void_p(dpy))
print("ok-xtst" if xtst else "ok-xsend")
"##;

// ---------------------------------------------------------------------------
// 4. desktop_click
// ---------------------------------------------------------------------------

pub struct DesktopClick;

#[async_trait]
impl Tool for DesktopClick {
    fn name(&self) -> &str {
        "desktop_click"
    }

    fn description(&self) -> &str {
        "Move the OS mouse cursor to DPI-aware screen pixel `(x, y)` and perform `click`, \
         `double_click`, `right_click`, `move`, or `scroll` (using `scroll_delta`, positive=up, \
         negative=down). Use `desktop_screenshot` or `desktop_ui_tree` first for exact coordinates."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "x": { "type": "integer", "description": "Screen X pixel coordinate." },
                "y": { "type": "integer", "description": "Screen Y pixel coordinate." },
                "action": {
                    "type": "string",
                    "enum": ["click", "double_click", "right_click", "move", "scroll"],
                    "description": "Mouse action (default 'click')."
                },
                "scroll_delta": {
                    "type": "integer",
                    "description": "Wheel notches for action='scroll' (positive=up, negative=down; default -3)."
                }
            },
            "required": ["x", "y"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("click")?;
        let x = parse_screen_coord(&args, "x")?;
        let y = parse_screen_coord(&args, "y")?;
        #[cfg(windows)]
        let _movement = BotMovement::begin();
        let action = opt_str(&args, "action", "click").trim().to_lowercase();
        let scroll_delta = args
            .get("scroll_delta")
            .and_then(Value::as_i64)
            .unwrap_or(-3)
            .clamp(-20, 20);

        #[cfg(windows)]
        {
            let script = format!(
                "{WIN_DPI_PREAMBLE}\n{}",
                r#"
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DiasMouse {
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int X, int Y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint dwFlags, int dx, int dy, int dwData, UIntPtr dwExtraInfo);
}
"@
$x = [int]$env:DIAS_X
$y = [int]$env:DIAS_Y
$act = $env:DIAS_ACT
$delta = [int]$env:DIAS_DELTA
[DiasMouse]::SetCursorPos($x, $y) | Out-Null
Start-Sleep -Milliseconds 30
switch ($act) {
    "move" { }
    "right_click" {
        [DiasMouse]::mouse_event(0x0008, 0, 0, 0, [UIntPtr]::Zero)
        [DiasMouse]::mouse_event(0x0010, 0, 0, 0, [UIntPtr]::Zero)
    }
    "double_click" {
        [DiasMouse]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        [DiasMouse]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
        Start-Sleep -Milliseconds 60
        [DiasMouse]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        [DiasMouse]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    }
    "scroll" {
        [DiasMouse]::mouse_event(0x0800, 0, 0, $delta * 120, [UIntPtr]::Zero)
    }
    default {
        [DiasMouse]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
        [DiasMouse]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
    }
}
Write-Output "ok"
"#
            );
            run_powershell(
                &script,
                &[
                    ("DIAS_X", &x.to_string()),
                    ("DIAS_Y", &y.to_string()),
                    ("DIAS_ACT", &action),
                    ("DIAS_DELTA", &scroll_delta.to_string()),
                ],
            )
            .await?;
            Ok(json!({ "ok": true, "action": action, "x": x, "y": y, "dpi_aware": true }))
        }
        #[cfg(target_os = "macos")]
        {
            let _ = scroll_delta;
            let op = match action.as_str() {
                "move" => format!("m:{x},{y}"),
                "double_click" => format!("dc:{x},{y}"),
                "right_click" => format!("rc:{x},{y}"),
                _ => format!("c:{x},{y}"),
            };
            run_cmd_simple("cliclick", &[&op]).await?;
            Ok(json!({ "ok": true, "action": action, "x": x, "y": y }))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            // Native X11 input via libX11/libXtst (ctypes): no
            // xdotool dependency. XTest when available, XSendEvent
            // to the window under the pointer otherwise.
            let script = X11_INPUT_SCRIPT;
            let mut cmd = Command::new("python3");
            cmd.args(["-c", script])
                .env("DIAS_X", x.to_string())
                .env("DIAS_Y", y.to_string())
                .env("DIAS_ACT", &action)
                .env("DIAS_DELTA", scroll_delta.to_string());
            let out = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.output())
                .await
                .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))?
                .map_err(|e| ToolError::Other(format!("failed to run X11 input: {e}")))?;
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !out.status.success() || !stdout.starts_with("ok") {
                return Err(ToolError::Other(format!(
                    "X11 input failed: {stdout} {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            Ok(json!({ "ok": true, "action": action, "x": x, "y": y, "via": stdout }))
        }
    }
}

// ---------------------------------------------------------------------------
// 5. desktop_drag
// ---------------------------------------------------------------------------

pub struct DesktopDrag;

#[async_trait]
impl Tool for DesktopDrag {
    fn name(&self) -> &str {
        "desktop_drag"
    }

    fn description(&self) -> &str {
        "Press and smoothly drag the OS mouse cursor from `(from_x, from_y)` to `(to_x, to_y)` \
         (DPI-aware, for moving sliders, selecting text, or dragging files/windows)."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "from_x": { "type": "integer", "description": "Start screen X pixel." },
                "from_y": { "type": "integer", "description": "Start screen Y pixel." },
                "to_x": { "type": "integer", "description": "End screen X pixel." },
                "to_y": { "type": "integer", "description": "End screen Y pixel." },
                "steps": { "type": "integer", "description": "Interpolation steps (default 12, max 40)." }
            },
            "required": ["from_x", "from_y", "to_x", "to_y"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("drag")?;
        #[cfg(windows)]
        let _movement = BotMovement::begin();
        let fx = parse_screen_coord(&args, "from_x")?;
        let fy = parse_screen_coord(&args, "from_y")?;
        let tx = parse_screen_coord(&args, "to_x")?;
        let ty = parse_screen_coord(&args, "to_y")?;
        let steps = opt_u64(&args, "steps", 12).clamp(2, 40);

        #[cfg(windows)]
        {
            let script = format!(
                "{WIN_DPI_PREAMBLE}\n{}",
                r#"
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DiasDrag {
    [DllImport("user32.dll")] public static extern bool SetCursorPos(int X, int Y);
    [DllImport("user32.dll")] public static extern void mouse_event(uint dwFlags, int dx, int dy, int dwData, UIntPtr dwExtraInfo);
}
"@
$fx = [int]$env:DIAS_FX; $fy = [int]$env:DIAS_FY
$tx = [int]$env:DIAS_TX; $ty = [int]$env:DIAS_TY
$steps = [int]$env:DIAS_STEPS
[DiasDrag]::SetCursorPos($fx, $fy) | Out-Null
Start-Sleep -Milliseconds 30
[DiasDrag]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)
for ($i = 1; $i -le $steps; $i++) {
    $cx = [int][Math]::Round($fx + ($tx - $fx) * ($i / [double]$steps))
    $cy = [int][Math]::Round($fy + ($ty - $fy) * ($i / [double]$steps))
    [DiasDrag]::SetCursorPos($cx, $cy) | Out-Null
    Start-Sleep -Milliseconds 15
}
[DiasDrag]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)
Write-Output "ok"
"#
            );
            run_powershell(
                &script,
                &[
                    ("DIAS_FX", &fx.to_string()),
                    ("DIAS_FY", &fy.to_string()),
                    ("DIAS_TX", &tx.to_string()),
                    ("DIAS_TY", &ty.to_string()),
                    ("DIAS_STEPS", &steps.to_string()),
                ],
            )
            .await?;
            Ok(json!({ "ok": true, "from": [fx, fy], "to": [tx, ty], "steps": steps, "dpi_aware": true }))
        }
        #[cfg(target_os = "macos")]
        {
            let dd = format!("dd:{fx},{fy}");
            let du = format!("du:{tx},{ty}");
            run_cmd_simple("cliclick", &[&dd, &du]).await?;
            Ok(json!({ "ok": true, "from": [fx, fy], "to": [tx, ty], "steps": steps }))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            let mut cmd = Command::new("python3");
            cmd.args(["-c", X11_INPUT_SCRIPT])
                .env("DIAS_X", fx.to_string())
                .env("DIAS_Y", fy.to_string())
                .env("DIAS_X2", tx.to_string())
                .env("DIAS_Y2", ty.to_string())
                .env("DIAS_ACT", "drag");
            let out = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.output())
                .await
                .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))?
                .map_err(|e| ToolError::Other(format!("failed to run X11 drag: {e}")))?;
            if !out.status.success() {
                return Err(ToolError::Other(format!(
                    "X11 drag failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                )));
            }
            Ok(json!({ "ok": true, "from": [fx, fy], "to": [tx, ty], "steps": steps }))
        }
    }
}

// ---------------------------------------------------------------------------
// 6. desktop_type
// ---------------------------------------------------------------------------

pub struct DesktopType;

#[async_trait]
impl Tool for DesktopType {
    fn name(&self) -> &str {
        "desktop_type"
    }

    fn description(&self) -> &str {
        "Type literal Unicode `text` (optionally pressing Enter with `submit: true`) OR press an \
         OS keyboard shortcut via `key` (e.g. 'Enter', 'Ctrl+C', 'Ctrl+V', 'Alt+Tab', 'Ctrl+Shift+P', \
         'Win', 'Win+R', 'F5') into the currently focused desktop application."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Literal text to type (Unicode-safe via paste)." },
                "key": { "type": "string", "description": "Key or hotkey combo (e.g. 'Win', 'Win+R', 'Enter', 'Ctrl+S', 'Alt+Tab')." },
                "submit": { "type": "boolean", "description": "Press Enter after typing `text` (default false)." }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("type")?;
        let text = args.get("text").and_then(Value::as_str);
        let key = args
            .get("key")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let submit = opt_bool(&args, "submit", false);

        if text.is_none() && key.is_none() {
            return Err(ToolError::InvalidArgs(
                "desktop_type requires `text` and/or `key`".into(),
            ));
        }

        let sendkeys_combo = match key {
            Some(k) => Some(parse_sendkeys_combo(k)?),
            None => None,
        };

        #[cfg(windows)]
        {
            if let Some(t) = text {
                let script = r#"
Add-Type -AssemblyName System.Windows.Forms
[System.Windows.Forms.Clipboard]::SetText($env:DIAS_TEXT)
Start-Sleep -Milliseconds 40
[System.Windows.Forms.SendKeys]::SendWait("^v")
if ($env:DIAS_SUBMIT -eq "1") {
    Start-Sleep -Milliseconds 40
    [System.Windows.Forms.SendKeys]::SendWait("{ENTER}")
}
Write-Output "ok"
"#;
                run_powershell(
                    script,
                    &[
                        ("DIAS_TEXT", t),
                        ("DIAS_SUBMIT", if submit { "1" } else { "0" }),
                    ],
                )
                .await?;
            }
            if let Some(combo) = &sendkeys_combo {
                let script = r#"
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Runtime.InteropServices;
public class DiasKeyboard {
    [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);
}
"@
$keys = $env:DIAS_KEYS
$win = $keys.Contains("{LWIN}")
if ($win) { [DiasKeyboard]::keybd_event(0x5B, 0, 0, [UIntPtr]::Zero) }
try {
    $keys = $keys.Replace("{LWIN}", "")
    if ($keys) { [System.Windows.Forms.SendKeys]::SendWait($keys) }
} finally {
    if ($win) { [DiasKeyboard]::keybd_event(0x5B, 0, 2, [UIntPtr]::Zero) }
}
Write-Output "ok"
"#;
                run_powershell(script, &[("DIAS_KEYS", combo)]).await?;
            }
            Ok(json!({
                "ok": true,
                "typed_chars": text.map(|t| t.chars().count()).unwrap_or(0),
                "key": key,
                "submit": submit,
            }))
        }
        #[cfg(target_os = "macos")]
        {
            let _ = sendkeys_combo;
            if let Some(t) = text {
                let esc = t.replace('\\', "\\\\").replace('"', "\\\"");
                run_cmd_simple("osascript", &["-e", &format!("tell application \"System Events\" to keystroke \"{esc}\"")]).await?;
                if submit {
                    run_cmd_simple("osascript", &["-e", "tell application \"System Events\" to key code 36"]).await?;
                }
            }
            if let Some(k) = key {
                if k.eq_ignore_ascii_case("enter") || k.eq_ignore_ascii_case("return") {
                    run_cmd_simple("osascript", &["-e", "tell application \"System Events\" to key code 36"]).await?;
                }
            }
            Ok(json!({ "ok": true, "typed_chars": text.map(|t| t.chars().count()).unwrap_or(0), "key": key, "submit": submit }))
        }
        #[cfg(all(not(windows), not(target_os = "macos")))]
        {
            let _ = sendkeys_combo;
            let payload = format!(
                "{}{}{}",
                text.clone().unwrap_or_default(),
                if submit { "\n" } else { "" },
                match key.as_deref() {
                    Some("Return") | Some("Enter") => "\n",
                    Some("Tab") => "\t",
                    _ => "",
                }
            );
            if !payload.is_empty() {
                let mut cmd = Command::new("python3");
                cmd.args(["-c", X11_INPUT_SCRIPT])
                    .env("DIAS_X", "0")
                    .env("DIAS_Y", "0")
                    .env("DIAS_ACT", "type")
                    .env("DIAS_TEXT", &payload);
                let out = tokio::time::timeout(
                    Duration::from_secs(HELPER_TIMEOUT_SECS),
                    cmd.output(),
                )
                .await
                .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))?
                .map_err(|e| ToolError::Other(format!("failed to run X11 typing: {e}")))?;
                if !out.status.success() {
                    return Err(ToolError::Other(format!(
                        "X11 typing failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    )));
                }
            }
            Ok(json!({ "ok": true, "typed_chars": text.map(|t| t.chars().count()).unwrap_or(0), "key": key, "submit": submit }))
        }
    }
}

// ---------------------------------------------------------------------------
// 7. desktop_clipboard
// ---------------------------------------------------------------------------

pub struct DesktopClipboard;

#[async_trait]
impl Tool for DesktopClipboard {
    fn name(&self) -> &str {
        "desktop_clipboard"
    }

    fn description(&self) -> &str {
        "Read or write plain text on the local OS clipboard. Clipboard reads are automatically \
         scrubbed by Dias's secret shield so stored credentials never leak into model context."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["read", "write"],
                    "description": "Clipboard operation (default 'read')."
                },
                "text": {
                    "type": "string",
                    "description": "Text to place on the clipboard (for action='write')."
                }
            },
            "required": [],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_desktop_permission("clipboard")?;
        let action = opt_str(&args, "action", "read").trim().to_lowercase();

        #[cfg(windows)]
        {
            if action == "write" {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidArgs("action='write' requires `text`".into()))?;
                let script = r#"
Add-Type -AssemblyName System.Windows.Forms
[System.Windows.Forms.Clipboard]::SetText($env:DIAS_CLIP)
Write-Output "ok"
"#;
                run_powershell(script, &[("DIAS_CLIP", text)]).await?;
                return Ok(json!({ "ok": true, "action": "write", "chars": text.chars().count() }));
            }
            let script = r#"
Add-Type -AssemblyName System.Windows.Forms
if ([System.Windows.Forms.Clipboard]::ContainsText()) {
    [System.Windows.Forms.Clipboard]::GetText()
}
"#;
            let raw = run_powershell(script, &[]).await?;
            let capped: String = raw.chars().take(16_000).collect();
            let (redacted, hits) = crate::security::secret_shield::shield().redact(&capped);
            Ok(json!({
                "action": "read",
                "text": redacted,
                "redacted": !hits.is_empty(),
                "truncated": raw.chars().count() > 16_000,
            }))
        }
        #[cfg(not(windows))]
        {
            if action == "write" {
                let text = args
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| ToolError::InvalidArgs("action='write' requires `text`".into()))?;
                let bin = if cfg!(target_os = "macos") { "pbcopy" } else { "xclip" };
                let mut cmd = Command::new(bin);
                if !cfg!(target_os = "macos") {
                    cmd.args(["-selection", "clipboard"]);
                }
                cmd.stdin(std::process::Stdio::piped());
                let mut child = cmd.spawn()?;
                if let Some(mut stdin) = child.stdin.take() {
                    use tokio::io::AsyncWriteExt;
                    let _ = stdin.write_all(text.as_bytes()).await;
                }
                let _ = child.wait().await;
                return Ok(json!({ "ok": true, "action": "write", "chars": text.chars().count() }));
            }
            let raw = if cfg!(target_os = "macos") {
                run_cmd_simple("pbpaste", &[]).await?
            } else {
                run_cmd_simple("xclip", &["-selection", "clipboard", "-o"]).await?
            };
            let capped: String = raw.chars().take(16_000).collect();
            let (redacted, hits) = crate::security::secret_shield::shield().redact(&capped);
            Ok(json!({
                "action": "read",
                "text": redacted,
                "redacted": !hits.is_empty(),
                "truncated": raw.chars().count() > 16_000,
            }))
        }
    }
}


// ---------------------------------------------------------------------------
// Skydive streaming layer: continuous native screen frames + element
// registry. The bot does not guess pixels from a one-off screenshot:
// frames stream continuously (deduplicated by content hash) and UI
// elements are addressed by stable ids from the accessibility tree,
// resolved to their exact centers at click time.
// ---------------------------------------------------------------------------

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

/// One streamed desktop frame (PNG bytes shared, never copied per viewer).
#[derive(Clone)]
pub struct DesktopFrame {
    pub seq: u64,
    pub ts_ms: u64,
    pub width: u32,
    pub height: u32,
    pub png: Arc<Vec<u8>>,
}

struct StreamHub {
    tx: tokio::sync::broadcast::Sender<DesktopFrame>,
    latest: Mutex<Option<DesktopFrame>>,
    running: AtomicBool,
    error: Mutex<Option<String>>,
}

fn stream_hub() -> &'static StreamHub {
    static HUB: OnceLock<StreamHub> = OnceLock::new();
    HUB.get_or_init(|| {
        let (tx, _) = tokio::sync::broadcast::channel(8);
        StreamHub {
            tx,
            latest: Mutex::new(None),
            running: AtomicBool::new(false),
            error: Mutex::new(None),
        }
    })
}

/// Continuous native screen stream, Skydive-style: one long-lived
/// capture process (ffmpeg x11grab / gdigrab / avfoundation) emits
/// an MJPEG video stream; frames are parsed off the pipe and
/// broadcast as they arrive. No screenshot polling anywhere in
/// this path — if the capture process cannot start, the stream
/// reports the error instead of silently degrading to snapshots.
fn stream_capture_command() -> std::io::Result<Command> {
    let binary = dias_video::discover_ffmpeg().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "Set DIAS_FFMPEG_BIN to the ffmpeg executable")
    })?;
    let mut cmd = Command::new(binary);
    hide_console_window(&mut cmd);
    cmd.args(["-hide_banner", "-loglevel", "error", "-fflags", "nobuffer", "-flags", "low_delay", "-probesize", "32", "-analyzeduration", "0"]);
    #[cfg(windows)]
    cmd.args(["-f", "gdigrab", "-framerate", "30", "-i", "desktop"]);
    #[cfg(target_os = "macos")]
    cmd.args([
        "-f",
        "avfoundation",
        "-framerate",
        "30",
        "-capture_cursor",
        "1",
        "-i",
        "1:none",
    ]);
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let display = std::env::var("DISPLAY").unwrap_or_else(|_| ":0".into());
        cmd.args(["-f", "x11grab", "-framerate", "30", "-i", &display]);
    }
    cmd.args([
        "-vf",
        "scale='min(1920,iw)':-2",
        "-f",
        "mjpeg",
        "-q:v",
        "5",
        "-flush_packets",
        "1",
        "pipe:1",
    ]);
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    Ok(cmd)
}

/// Extract complete JPEG frames (SOI..EOI) from a byte buffer,
/// leaving any partial tail in place.
fn drain_jpeg_frames(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    loop {
        let Some(start) = buf.windows(2).position(|w| w == [0xFF, 0xD8]) else {
            // SOI may straddle two pipe reads.
            let partial = buf.last() == Some(&0xff);
            buf.clear();
            if partial {
                buf.push(0xff);
            }
            break;
        };
        if start > 0 {
            buf.drain(..start);
        }
        let Some(end) = buf
            .windows(2)
            .skip(2)
            .position(|w| w == [0xFF, 0xD9])
            .map(|p| p + 4)
        else {
            break;
        };
        frames.push(buf.drain(..end).collect());
    }
    frames
}

/// Width/height from a JPEG SOF0/SOF2 segment.
fn jpeg_dimensions(data: &[u8]) -> (u32, u32) {
    let mut i = 2usize;
    while i + 9 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        if marker == 0xC0 || marker == 0xC2 {
            let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            return (w, h);
        }
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD9).contains(&marker) {
            i += 2;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        i += 2 + len;
    }
    (0, 0)
}

pub fn subscribe_desktop_stream() -> tokio::sync::broadcast::Receiver<DesktopFrame> {
    let hub = stream_hub();
    let rx = hub.tx.subscribe();
    if !hub.running.swap(true, Ordering::SeqCst) {
        tokio::spawn(async move {
            use tokio::io::AsyncReadExt as _;
            let hub = stream_hub();
            let mut seq: u64 = 0;
            let mut last_hash: u64 = 0;
            let mut last_sent = std::time::Instant::now();
            'restart: loop {
                let mut child = match stream_capture_command().and_then(|mut cmd| cmd.spawn()) {
                    Ok(child) => child,
                    Err(e) => {
                        *hub.error.lock().unwrap() =
                            Some(format!("screen stream unavailable (ffmpeg): {e}"));
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        if hub.tx.receiver_count() == 0 {
                            break 'restart;
                        }
                        continue 'restart;
                    }
                };
                *hub.error.lock().unwrap() = None;
                let mut stdout = child.stdout.take().expect("piped stdout");
                let mut buf: Vec<u8> = Vec::with_capacity(1 << 20);
                let mut chunk = [0u8; 65536];
                loop {
                    if hub.tx.receiver_count() == 0 {
                        let _ = child.kill().await;
                        break 'restart;
                    }
                    match tokio::time::timeout(
                        Duration::from_secs(5),
                        stdout.read(&mut chunk),
                    )
                    .await
                    {
                        Ok(Ok(0)) | Ok(Err(_)) => break, // capture died: restart
                        Err(_) => break,                 // stalled: restart
                        Ok(Ok(n)) => {
                            buf.extend_from_slice(&chunk[..n]);
                            for jpeg in drain_jpeg_frames(&mut buf) {
                                let mut hasher = DefaultHasher::new();
                                jpeg.hash(&mut hasher);
                                let hash = hasher.finish();
                                // A new subscriber still needs a frame on an idle desktop.
                                if hash == last_hash && last_sent.elapsed() < Duration::from_secs(1) {
                                    continue;
                                }
                                last_sent = std::time::Instant::now();
                                last_hash = hash;
                                seq += 1;
                                let (width, height) = jpeg_dimensions(&jpeg);
                                let frame = DesktopFrame {
                                    seq,
                                    ts_ms: now_epoch_millis() as u64,
                                    width,
                                    height,
                                    png: Arc::new(jpeg),
                                };
                                *hub.latest.lock().unwrap() = Some(frame.clone());
                                let _ = hub.tx.send(frame);
                            }
                            if buf.len() > 8 << 20 {
                                buf.clear();
                            }
                        }
                    }
                }
                let _ = child.kill().await;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            hub.running.store(false, Ordering::SeqCst);
        });
    }
    rx
}

/// Why the screen stream is not flowing, if it isn't.
pub fn desktop_stream_error() -> Option<String> {
    stream_hub().error.lock().unwrap().clone()
}

/// The most recent streamed frame, if the stream has produced one.
pub fn latest_desktop_frame() -> Option<DesktopFrame> {
    stream_hub().latest.lock().unwrap().clone()
}

/// One addressable UI element from the latest accessibility snapshot.
#[derive(Clone)]
pub struct DesktopElement {
    pub id: String,
    pub name: String,
    pub control_type: String,
    pub automation_id: String,
    pub center: (i64, i64),
    pub bounds: [i64; 4],
}

struct ElementRegistry {
    bot_id: String,
    elements: Vec<DesktopElement>,
    captured_ms: u64,
}

fn element_registry() -> &'static Mutex<ElementRegistry> {
    static REG: OnceLock<Mutex<ElementRegistry>> = OnceLock::new();
    REG.get_or_init(|| {
        Mutex::new(ElementRegistry {
            bot_id: String::new(),
            elements: Vec::new(),
            captured_ms: 0,
        })
    })
}

/// Bind ids to the window and target, not just the row in a changing tree.
pub fn register_ui_elements(tree: &mut Value) -> Vec<DesktopElement> {
    let mut window = DefaultHasher::new();
    tree["window"].hash(&mut window);
    let mut elements = Vec::new();
    if let Some(list) = tree.get_mut("elements").and_then(Value::as_array_mut) {
        for (i, el) in list.iter_mut().enumerate() {
            let mut target = window.clone();
            el.hash(&mut target);
            let id = format!("e{}-{:x}", i + 1, target.finish());
            let center = el
                .get("center")
                .and_then(Value::as_array)
                .map(|c| {
                    (
                        c.first().and_then(Value::as_i64).unwrap_or(0),
                        c.get(1).and_then(Value::as_i64).unwrap_or(0),
                    )
                })
                .unwrap_or((0, 0));
            let bounds = el
                .get("bounds")
                .and_then(Value::as_array)
                .map(|b| {
                    [
                        b.first().and_then(Value::as_i64).unwrap_or(0),
                        b.get(1).and_then(Value::as_i64).unwrap_or(0),
                        b.get(2).and_then(Value::as_i64).unwrap_or(0),
                        b.get(3).and_then(Value::as_i64).unwrap_or(0),
                    ]
                })
                .unwrap_or([0; 4]);
            elements.push(DesktopElement {
                id: id.clone(),
                name: el.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                control_type: el
                    .get("control_type")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                automation_id: el
                    .get("automation_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                center,
                bounds,
            });
            if let Some(obj) = el.as_object_mut() {
                obj.insert("element_id".to_string(), json!(id));
            }
        }
    }
    let mut reg = element_registry().lock().unwrap();
    reg.bot_id = current_bot_id();
    reg.elements = elements.clone();
    reg.captured_ms = now_epoch_millis() as u64;
    elements
}

/// A stale id or ambiguous label must never silently select a different control.
pub fn resolve_desktop_element(query: &str) -> Option<DesktopElement> {
    let reg = element_registry().lock().unwrap();
    let q = query.trim();
    if q.is_empty() || reg.bot_id != current_bot_id() {
        return None;
    }
    if let Some(el) = reg.elements.iter().find(|e| e.id == q) {
        return Some(el.clone());
    }
    if q.strip_prefix('e').and_then(|s| s.split_once('-')).is_some_and(|(row, hash)| {
        row.parse::<usize>().is_ok() && u64::from_str_radix(hash, 16).is_ok()
    }) {
        return None;
    }
    let mut matches = reg.elements.iter()
        .filter(|e| e.automation_id == q || e.name.eq_ignore_ascii_case(q));
    let el = matches.next()?;
    matches.next().is_none().then(|| el.clone())
}

/// Current element snapshot as JSON for the Skydive overlay.
pub fn desktop_elements_json() -> Value {
    let reg = element_registry().lock().unwrap();
    json!({
        "captured_ms": reg.captured_ms,
        "count": reg.elements.len(),
        "elements": reg.elements.iter().map(|e| json!({
            "element_id": e.id,
            "name": e.name,
            "control_type": e.control_type,
            "automation_id": e.automation_id,
            "bounds": e.bounds,
            "center": [e.center.0, e.center.1],
        })).collect::<Vec<_>>(),
    })
}

/// Age of the current element snapshot in milliseconds.
pub fn element_registry_age_ms() -> u64 {
    let reg = element_registry().lock().unwrap();
    (now_epoch_millis() as u64).saturating_sub(reg.captured_ms)
}

pub struct DesktopClickElement;

#[async_trait]
impl Tool for DesktopClickElement {
    fn name(&self) -> &str {
        "desktop_click_element"
    }

    fn description(&self) -> &str {
        "Click a UI element by its `element_id` (from desktop_ui_tree), automation_id, or exact \
         name — the exact center is resolved from the live accessibility tree, never guessed \
         from pixels. Refreshes the element snapshot first when it is stale. Prefer this over \
         desktop_click whenever the target is a named button, field, or menu item."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "element": {
                    "type": "string",
                    "description": "element_id from desktop_ui_tree, unique automation_id, or exact element name."
                },
                "action": {
                    "type": "string",
                    "enum": ["click", "double_click", "right_click", "move", "invoke", "focus", "set_value"],
                    "description": "Action (default 'click'). invoke/focus/set_value use native accessibility patterns without moving the mouse."
                },
                "value": {
                    "type": "string",
                    "description": "Text for action='set_value'."
                }
            },
            "required": ["element"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = opt_str(&args, "element", "").trim().to_string();
        if query.is_empty() {
            return Err(ToolError::InvalidArgs(
                "missing 'element' (element_id, automation_id, or name)".into(),
            ));
        }
        // Refresh the snapshot when stale so centers are live.
        if element_registry_age_ms() > 5_000 {
            DesktopUiTree.execute(json!({ "limit": 150 })).await?;
        }
        let element = resolve_desktop_element(&query).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "no UI element matches '{query}' — call desktop_ui_tree to list elements"
            ))
        })?;
        if let Some(kind) = skydive_sensitive_element(&element.name, &element.control_type) {
            skydive_audit("click_element", &format!("{}: {}", kind, element.name), false);
            return Err(ToolError::Blocked(format!(
                "Skydive safety gate: '{}' is a {kind}; pause and ask the owner to review before activating it.",
                element.name
            )));
        }
        let action = opt_str(&args, "action", "click").trim().to_lowercase();
        if !matches!(action.as_str(), "click" | "double_click" | "right_click" | "move" | "invoke" | "focus" | "set_value") {
            return Err(ToolError::InvalidArgs("unknown element action".into()));
        }
        let (x, y) = element.center;
        let frame_before = latest_desktop_frame();
        let clicked = if matches!(action.as_str(), "invoke" | "focus" | "set_value") {
            if action == "set_value" {
                check_desktop_permission_at(&dias_home_dir(), "type")?;
                if !args["value"].is_string() {
                    return Err(ToolError::InvalidArgs("set_value requires a string value".into()));
                }
            }
            check_desktop_permission("click")?;
            let value = opt_str(&args, "value", "");
            // An uncertain native result must not trigger a second physical click.
            if !native_element_action(&element, &action, &value).await? {
                return Err(ToolError::Other(format!(
                    "native {action} failed for '{}'; re-read desktop_ui_tree before retrying",
                    element.name
                )));
            }
            json!({ "ok": true, "native": true, "action": action })
        } else {
            DesktopClick
                .execute(json!({ "x": x, "y": y, "action": action }))
                .await?
        };
        {
            let mut state = skydive_state().lock().unwrap();
            if state.0.active {
                state.0.pointer = Some((x, y, now_epoch_millis() as u64));
            }
        }
        // Machine verification: the streamed screen must change.
        tokio::time::sleep(Duration::from_millis(350)).await;
        let frame_after = latest_desktop_frame();
        let verified = match (frame_before, frame_after) {
            (Some(a), Some(b)) => b.seq > a.seq && b.png != a.png,
            _ => false,
        };
        skydive_audit(
            "click_element",
            &format!("{} '{}' verified={verified}", element.id, element.name),
            true,
        );
        Ok(json!({
            "ok": true,
            "element_id": element.id,
            "name": element.name,
            "control_type": element.control_type,
            "center": [x, y],
            "verified_screen_changed": verified,
            "click": clicked,
        }))
    }
}


/// Native accessibility action on an element (invoke/focus/set_value)
/// without moving the mouse: UIA patterns on Windows, AX actions on
/// macOS, AT-SPI actions on Linux. Returns Ok(true) when the native
/// action ran; Ok(false) means the action was not confirmed.
async fn native_element_action(
    element: &DesktopElement,
    action: &str,
    value: &str,
) -> Result<bool, ToolError> {
    #[cfg(windows)]
    {
        let script = format!(
            "{WIN_DPI_PREAMBLE}\n{}",
            r#"
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName WindowsBase
$name = [string]$env:DIAS_EL_NAME
$aid = [string]$env:DIAS_EL_AID
$act = $env:DIAS_EL_ACT
$val = $env:DIAS_EL_VALUE
$point = [System.Windows.Point]::new([double]$env:DIAS_EL_X, [double]$env:DIAS_EL_Y)
$el = [System.Windows.Automation.AutomationElement]::FromPoint($point)
# The center can hit a child label. Never search unrelated windows by name.
while ($el) {
    $c = $el.Current
    if ("$($c.Name)".Trim() -ceq $name -and "$($c.AutomationId)".Trim() -ceq $aid -and
        $c.ControlType.ProgrammaticName -eq "ControlType.$env:DIAS_EL_TYPE") { break }
    $el = [System.Windows.Automation.TreeWalker]::RawViewWalker.GetParent($el)
}
if (-not $el) { Write-Output "not-found"; exit 0 }
try {
    switch ($act) {
        "invoke" {
            $p = $el.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
            $p.Invoke()
        }
        "focus" { $el.SetFocus() }
        "set_value" {
            $p = $el.GetCurrentPattern([System.Windows.Automation.ValuePattern]::Pattern)
            $p.SetValue($val)
        }
        default { Write-Output "unsupported"; exit 0 }
    }
    Write-Output "ok"
} catch { Write-Output "pattern-failed" }
"#
        );
        let raw = run_powershell(
            &script,
            &[
                ("DIAS_EL_NAME", &element.name),
                ("DIAS_EL_AID", &element.automation_id),
                ("DIAS_EL_TYPE", &element.control_type),
                ("DIAS_EL_X", &element.center.0.to_string()),
                ("DIAS_EL_Y", &element.center.1.to_string()),
                ("DIAS_EL_ACT", action),
                ("DIAS_EL_VALUE", value),
            ],
        )
        .await?;
        Ok(raw.trim() == "ok")
    }
    #[cfg(target_os = "macos")]
    {
        let name = element.name.replace('\\', "\\\\").replace('"', "\\\"");
        let val = value.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            r#"
const se = Application("System Events");
const proc = se.processes.whose({{ frontmost: true }})[0];
let done = "not-found";
function walk(el, depth) {{
  if (done === "ok" || depth > 6) return;
  try {{
    const n = (el.name() || el.description() || el.title() || "").toString().trim();
    if (n === "{name}") {{
      if ("{action}" === "invoke") {{ el.actions["AXPress"].perform(); done = "ok"; return; }}
      if ("{action}" === "focus") {{ el.focused = true; done = "ok"; return; }}
      if ("{action}" === "set_value") {{ el.value = "{val}"; done = "ok"; return; }}
    }}
    const kids = el.uiElements();
    for (let i = 0; i < kids.length; i++) walk(kids[i], depth + 1);
  }} catch (e) {{}}
}}
walk(proc.windows[0], 0);
done;
"#
        );
        let raw = run_cmd_simple("osascript", &["-l", "JavaScript", "-e", &script]).await?;
        Ok(raw.trim() == "ok")
    }
    #[cfg(all(not(windows), not(target_os = "macos")))]
    {
        let script = r#"
import os, sys
try:
    import gi
    gi.require_version("Atspi", "2.0")
    from gi.repository import Atspi
except Exception:
    print("unavailable"); sys.exit(0)
name = os.environ.get("DIAS_EL_NAME", "")
act = os.environ.get("DIAS_EL_ACT", "")
val = os.environ.get("DIAS_EL_VALUE", "")
result = "not-found"
def walk(node, depth):
    global result
    if result == "ok" or depth > 8:
        return
    try:
        if (node.get_name() or "").strip() == name:
            if act == "invoke":
                a = node.get_action_iface()
                if a and a.get_n_actions() > 0:
                    a.do_action(0); result = "ok"; return
            elif act == "focus":
                c = node.get_component_iface()
                if c and c.grab_focus():
                    result = "ok"; return
            elif act == "set_value":
                t = node.get_text_iface()
                if t:
                    t.set_text_contents(val); result = "ok"; return
        for i in range(node.get_child_count()):
            walk(node.get_child_at_index(i), depth + 1)
    except Exception:
        pass
desktop = Atspi.get_desktop(0)
for i in range(desktop.get_child_count()):
    walk(desktop.get_child_at_index(i), 0)
    if result == "ok":
        break
print(result)
"#;
        let mut cmd = Command::new("python3");
        cmd.args(["-c", script])
            .env("DIAS_EL_NAME", &element.name)
            .env("DIAS_EL_ACT", action)
            .env("DIAS_EL_VALUE", value);
        let out = tokio::time::timeout(Duration::from_secs(HELPER_TIMEOUT_SECS), cmd.output())
            .await
            .map_err(|_| ToolError::Timeout(HELPER_TIMEOUT_SECS))?
            .map_err(|e| ToolError::Other(format!("failed to run 'python3': {e}")))?;
        Ok(String::from_utf8_lossy(&out.stdout).trim() == "ok")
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

pub fn skydive_start(bot_id: &str, teach: bool) -> Value {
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


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_stream_frames_drain_and_dimensions() {
        let frame = |fill: u8| {
            let mut f = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 4, 0x38, 7, 0x80];
            f.extend([fill; 8]);
            f.extend([0xFF, 0xD9]);
            f
        };
        let mut buf = frame(1);
        buf.extend(frame(2));
        buf.extend([0xFF, 0xD8, 0x00]); // partial tail stays
        let frames = drain_jpeg_frames(&mut buf);
        assert_eq!(frames.len(), 2);
        assert_eq!(buf, vec![0xFF, 0xD8, 0x00]);
        assert_eq!(jpeg_dimensions(&frames[0]), (1920, 1080));
        let mut split = vec![0, 0xff];
        assert!(drain_jpeg_frames(&mut split).is_empty());
        split.extend_from_slice(&frames[0][1..]);
        assert_eq!(drain_jpeg_frames(&mut split), frames[..1]);
    }

    #[test]
    #[cfg(windows)]
    fn skydive_start_names_are_ordered_and_bounded() {
        assert_eq!(start_names(&json!({"apps": [" Paint ", "Calculator", "paint"]})).unwrap(), ["Paint", "Calculator"]);
        for apps in [json!([]), json!(["Zalo", "C:/tool.exe"]), json!([""]), json!(vec!["a"; 9])] {
            assert!(start_names(&json!({"apps": apps})).is_err());
        }
        assert_eq!(DesktopWindows.schema()["properties"]["action"]["enum"][4], "open");
    }

    #[test]
    #[cfg(windows)]
    fn skydive_takeover_ignores_jitter() {
        assert!(!takeover([-8, 0], [4, 0]));
        assert!(takeover([0, 0], [0, -13]));
    }

    #[test]
    fn skydive_policy_teach_rate_and_sensitive() {
        let mut session = SkydiveSession {
            active: true,
            teach: true,
            bot_id: "alpha".into(),
            ..Default::default()
        };
        assert!(session.active_for(Some("alpha")));
        assert!(!session.active_for(Some("beta")));
        assert!(!session.active_for(None));
        assert!(skydive_policy_check(&session, "click", &[], 0).is_err());
        assert!(skydive_policy_check(&session, "ui_tree", &[], 0).is_ok());
        assert!(skydive_policy_check(&session, "windows_list", &[], 0).is_ok());
        assert!(skydive_policy_check(&session, "windows", &[], 0).is_err());
        session.teach = false;
        let recent = vec![1_000u64; SKYDIVE_MAX_ACTIONS_PER_MINUTE];
        assert!(skydive_policy_check(&session, "click", &recent, 2_000).is_err());
        assert!(skydive_policy_check(&session, "click", &recent, 120_000).is_ok());
        session.active = false;
        assert!(!session.active_for(Some("alpha")));
        assert!(skydive_policy_check(&session, "click", &recent, 2_000).is_ok());
        assert_eq!(
            skydive_sensitive_element("Password", "Edit"),
            Some("password field")
        );
        assert!(skydive_sensitive_element("Send message", "Button").is_some());
        assert!(skydive_sensitive_element("Xóa file", "Button").is_some());
        assert!(skydive_sensitive_element("Save", "Button").is_none());
    }

    #[test]
    fn element_registry_resolves_by_id_automation_id_and_name() {
        let mut tree = json!({
            "window": { "title": "App", "pid": 1 },
            "count": 2,
            "elements": [
                { "name": "Save", "control_type": "Button", "automation_id": "saveBtn",
                  "bounds": [100, 200, 80, 32], "center": [140, 216] },
                { "name": "Search box", "control_type": "Edit", "automation_id": "",
                  "bounds": [300, 200, 200, 32], "center": [400, 216] }
            ]
        });
        let elements = register_ui_elements(&mut tree);
        assert_eq!(elements.len(), 2);
        let id = &elements[0].id;
        assert_eq!(tree["elements"][0]["element_id"], id.as_str());
        assert_eq!(resolve_desktop_element(id).unwrap().center, (140, 216));
        assert_eq!(&resolve_desktop_element("saveBtn").unwrap().id, id);
        assert_eq!(resolve_desktop_element("search box").unwrap().id, elements[1].id);
        tree["elements"][0]["name"] = json!("Search box");
        register_ui_elements(&mut tree);
        assert!(resolve_desktop_element(id).is_none());
        assert!(resolve_desktop_element("Search box").is_none());
        assert!(resolve_desktop_element("nope").is_none());
        assert!(element_registry_age_ms() < 5_000);
    }

    #[test]
    fn desktop_permissions_allow_by_default_and_block_on_deny() {
        let dir = std::env::temp_dir().join(format!("dias-desktop-perm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        set_desktop_paused(false);
        assert!(check_desktop_permission_at(&dir, "click").is_ok());

        let saved = save_desktop_permissions_at(&dir, &json!({"click": "deny", "ui_tree": "allow"}))
            .expect("save permissions");
        assert_eq!(saved["click"], "deny");
        assert_eq!(saved["ui_tree"], "allow");
        assert!(check_desktop_permission_at(&dir, "screenshot").is_ok());
        let err = check_desktop_permission_at(&dir, "click").unwrap_err();
        assert!(err.to_string().contains("denied"), "err={err}");

        // Kill-switch blocks even allowed actions immediately.
        set_desktop_paused(true);
        let ks_err = check_desktop_permission_at(&dir, "screenshot").unwrap_err();
        assert!(ks_err.to_string().contains("Kill-Switch"), "err={ks_err}");
        set_desktop_paused(false);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_coord_and_sendkeys_validation() {
        assert_eq!(parse_screen_coord(&json!({"x": 640}), "x").unwrap(), 640);
        assert!(parse_screen_coord(&json!({"x": -5}), "x").is_err());
        assert!(parse_screen_coord(&json!({"x": 99999}), "x").is_err());

        assert_eq!(parse_sendkeys_combo("Ctrl+C").unwrap(), "^c");
        assert_eq!(parse_sendkeys_combo("Ctrl+Shift+P").unwrap(), "^+p");
        assert_eq!(parse_sendkeys_combo("Alt+Tab").unwrap(), "%{TAB}");
        assert_eq!(parse_sendkeys_combo("Enter").unwrap(), "{ENTER}");
        assert_eq!(parse_sendkeys_combo("Win").unwrap(), "{LWIN}");
        assert_eq!(parse_sendkeys_combo("Windows+R").unwrap(), "{LWIN}r");
        assert_eq!(parse_sendkeys_combo("Win+Shift+S").unwrap(), "{LWIN}+s");
        assert!(parse_sendkeys_combo("BadMod+C").is_err());
        assert!(parse_sendkeys_combo("NotAKey").is_err());
    }

    #[test]
    fn prune_desktop_screenshots_caps_retention() {
        let dir = std::env::temp_dir().join(format!("dias-desktop-shots-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("desktop_{i}.png")), b"png").unwrap();
        }
        std::fs::write(dir.join("keep_other.png"), b"png").unwrap();
        prune_desktop_screenshots(&dir, 3);
        let remaining: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .collect();
        assert_eq!(remaining.len(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "live OS desktop verification"]
    async fn live_windows_desktop_tools_smoke() {
        set_desktop_paused(false);
        // 1. Capture real DPI-aware desktop screenshot PNG
        let shot = DesktopScreenshot
            .execute(json!({}))
            .await
            .expect("desktop_screenshot");
        let shot_path = shot["path"].as_str().expect("path");
        let width = shot["width"].as_i64().unwrap_or(0);
        let height = shot["height"].as_i64().unwrap_or(0);
        let bytes = std::fs::read(shot_path).expect("read screenshot png");
        assert!(width > 0 && height > 0, "dims={width}x{height}");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "not a valid PNG");
        let _ = std::fs::remove_file(shot_path);
        println!("[live desktop_screenshot] DPI-aware {width}x{height}, {} bytes OK", bytes.len());

        // 2. List visible OS windows (Win32 EnumWindows)
        let wins = DesktopWindows
            .execute(json!({ "action": "list" }))
            .await
            .expect("desktop_windows list");
        let arr = wins["windows"].as_array().expect("windows array");
        println!("[live desktop_windows] {} visible windows OK", arr.len());

        // 3. UI Automation accessibility tree
        let tree = DesktopUiTree
            .execute(json!({ "limit": 20 }))
            .await
            .expect("desktop_ui_tree");
        assert!(tree.get("elements").and_then(Value::as_array).is_some());
        println!("[live desktop_ui_tree] elements={} OK", tree["elements"].as_array().unwrap().len());

        // 4. Clipboard read (backup) -> write -> read back -> restore
        let orig = DesktopClipboard
            .execute(json!({ "action": "read" }))
            .await
            .expect("clipboard backup read");
        let orig_text = orig["text"].as_str().unwrap_or("").to_string();
        let marker = format!("dias-live-clipboard-verify-{}", std::process::id());
        DesktopClipboard
            .execute(json!({ "action": "write", "text": marker }))
            .await
            .expect("clipboard write");
        let readback = DesktopClipboard
            .execute(json!({ "action": "read" }))
            .await
            .expect("clipboard readback");
        assert_eq!(readback["text"].as_str(), Some(marker.as_str()));
        if !orig_text.is_empty() {
            let _ = DesktopClipboard
                .execute(json!({ "action": "write", "text": orig_text }))
                .await;
        }
        println!("[live desktop_clipboard] write->read roundtrip OK");

        // 5. Harmless pointer move verifying DPI-aware Win32 SetCursorPos
        let mv = DesktopClick
            .execute(json!({ "action": "move", "x": 64, "y": 64 }))
            .await
            .expect("desktop_click move");
        assert_eq!(mv["ok"], true);
        println!("[live desktop_click] DPI-aware move(64,64) OK");
    }
}
