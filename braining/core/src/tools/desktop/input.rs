use super::*;

const MAX_COORD: i64 = 16_384;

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
// desktop_click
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
            win::pointer(x as i32, y as i32, &action, scroll_delta as i32).await?;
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
// desktop_drag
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
// desktop_type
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
// desktop_clipboard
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
