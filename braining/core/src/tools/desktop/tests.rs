use super::*;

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
