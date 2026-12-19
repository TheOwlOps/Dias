use super::*;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

// ---------------------------------------------------------------------------
// desktop_ui_tree (Accessibility / UI Automation tree)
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
            Ok(index_tree(&raw))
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
            Ok(index_tree(&raw))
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
            Ok(index_tree(&raw))
        }
    }
}

fn index_tree(raw: &str) -> Value {
    let mut tree = serde_json::from_str(raw.trim())
        .unwrap_or_else(|_| json!({ "window": null, "count": 0, "elements": [] }));
    register_ui_elements(&mut tree);
    tree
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
        let verified = capture::screen_changed(frame_before).await;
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
