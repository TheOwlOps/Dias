use super::*;

#[tokio::test]
async fn browser_path_rejects_private_urls_before_sidecar() {
    // M1 + loopback policy: NON-loopback private / link-local
    // URLs must be refused on the browser path before any
    // sidecar call, on BOTH the `browser_open` tool and the
    // strict `open_in_browser` (web_fetch fallback) path. The
    // temp home holds no permissions file, so "visit" is allowed
    // and the refusal observed is the SSRF check itself.
    let _home = temp_home();
    for url in [
        "http://10.0.0.5/admin",
        "http://172.16.0.9/admin",
        "http://192.168.0.1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.64.0.1/",
        "http://[fd00::1]/",
        "http://[fe80::1]/",
    ] {
        let err = BrowserOpen
            .execute(json!({ "url": url }))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("blocked"), "url={url} err={err}");
        let err = open_in_browser(url).await.unwrap_err().to_string();
        assert!(err.contains("blocked"), "url={url} err={err}");
    }
    // The strict fallback path keeps refusing loopback too —
    // fetch-to-loopback stays blocked, byte-identical posture.
    for url in ["http://127.0.0.1:9/admin", "http://[::1]/", "http://localhost:9/"] {
        let err = open_in_browser(url).await.unwrap_err().to_string();
        assert!(err.contains("blocked"), "url={url} err={err}");
    }
}

#[tokio::test]
async fn browser_open_initial_check_allows_loopback_only() {
    // The bot-instructed open check: loopback (127/8, ::1,
    // localhost) passes WITHOUT any network access (purely
    // syntactic), so a local dev/fixture page can be opened.
    for url in [
        "http://127.0.0.1:18765/article",
        "http://127.1.2.3/x",
        "https://127.0.0.1:8443/x",
        "http://[::1]:18765/x",
        "http://localhost:18765/x",
        "http://dev.localhost:18765/x",
        "http://LOCALHOST./x",
    ] {
        assert!(
            ssrf_check_browser_open_url(url).await.is_ok(),
            "loopback open should pass: {url}"
        );
        assert!(browser_url_is_loopback(url), "misclassified: {url}");
    }
    // Everything non-loopback private stays refused at open.
    for url in [
        "http://10.0.0.5/",
        "http://172.31.255.255/",
        "http://192.168.1.1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.64.0.1/",
        "http://0.0.0.0/",
        "http://[fd00::1]/",
        "http://[fe80::1]/",
        "http://[::]/",
        "ftp://127.0.0.1/x",
        "file:///etc/passwd",
    ] {
        assert!(
            ssrf_check_browser_open_url(url).await.is_err(),
            "non-loopback open should be refused: {url}"
        );
    }
    // A public IP literal still passes (no DNS involved), and a
    // name that merely resembles localhost does not sneak in.
    assert!(ssrf_check_browser_open_url("http://93.184.216.34/page").await.is_ok());
    assert!(!browser_url_is_loopback("http://localhost.evil.example/"));
    assert!(!browser_url_is_loopback("http://notlocalhost/"));
    assert!(!browser_url_is_loopback("http://127.0.0.1.evil.example/"));
    assert!(!browser_url_is_loopback("not a url"));
}

#[tokio::test]
async fn browser_open_final_url_loopback_same_origin_only() {
    // Loopback initial + same-origin loopback final: allowed
    // (same-origin redirect chain inside the local site).
    let snap = json!({ "url": "http://127.0.0.1:18765/landing", "text": "ok" });
    assert!(
        check_snapshot_final_url_for_open("http://127.0.0.1:18765/redir-same", &snap)
            .await
            .is_ok()
    );
    // Loopback initial + DIFFERENT loopback origin final
    // (another port — the cross-origin hop shape): refused.
    let snap = json!({ "url": "http://127.0.0.1:9999/secret", "text": "secret" });
    let err = check_snapshot_final_url_for_open("http://127.0.0.1:18765/", &snap)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("blocked"), "err={err}");
    // Loopback initial + metadata final: refused.
    let snap = json!({ "url": "http://169.254.169.254/latest/meta-data/", "text": "s" });
    assert!(
        check_snapshot_final_url_for_open("http://127.0.0.1:18765/", &snap)
            .await
            .is_err()
    );
    // Public initial + loopback final (public→loopback
    // redirect): refused.
    let snap = json!({ "url": "http://127.0.0.1:18765/secret", "text": "secret" });
    assert!(
        check_snapshot_final_url_for_open("http://93.184.216.34/redir", &snap)
            .await
            .is_err()
    );
    // Public initial + public final: fine. Missing final: fine.
    let snap = json!({ "url": "http://93.184.216.34/page", "text": "fine" });
    assert!(
        check_snapshot_final_url_for_open("http://93.184.216.34/", &snap)
            .await
            .is_ok()
    );
    assert!(
        check_snapshot_final_url_for_open("http://127.0.0.1:18765/", &json!({ "text": "x" }))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn snapshot_final_url_is_ssrf_checked() {
    // A public request that lands (via Chromium-internal
    // redirects) on a private final URL must not return content.
    let snap = json!({ "url": "http://169.254.169.254/latest/meta-data/", "text": "secret" });
    let err = check_snapshot_final_url(&snap)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("blocked"), "err={err}");
    // A public IP-literal final URL passes (no DNS involved).
    let ok = json!({ "url": "http://93.184.216.34/page", "text": "fine" });
    assert!(check_snapshot_final_url(&ok).await.is_ok());
    // Missing final URL: nothing extra to validate.
    assert!(check_snapshot_final_url(&json!({ "text": "x" })).await.is_ok());
}

#[tokio::test]
async fn sidecar_jsonrpc_error_is_mapped_not_retried() {
    let (_dir, mgr) = fake_manager();
    let err = mgr.call("dias", json!({})).await.unwrap_err();
    assert!(
        err.to_string().contains("kadias happened"),
        "sidecar message must survive mapping, got: {err}"
    );
    // Q4 (A-GAP-6): the sidecar's code word must survive too —
    // core used to drop data.code on the way to the model.
    assert!(
        err.to_string().contains("FAKE_ERROR:"),
        "sidecar code word must lead the mapped message, got: {err}"
    );
    // And a correlation id the sidecar attached must survive.
    let err_id = mgr.call("dias_id", json!({})).await.unwrap_err();
    assert!(
        err_id.to_string().contains("FAKE_CODE:"),
        "code word must survive, got: {err_id}"
    );
    assert!(
        err_id.to_string().contains("correlation_id=browser-rpc-99"),
        "correlation id must survive mapping, got: {err_id}"
    );
}

#[test]
fn rpc_timeout_message_names_method_id_and_next_step() {
    // Q4 (A-GAP-6): no bare "timeout after 90 seconds".
    let msg = rpc_timeout_message("click", 42);
    assert!(msg.contains("browser_click"), "method must be named, got: {msg}");
    assert!(msg.contains("90 seconds"), "budget must be named, got: {msg}");
    assert!(
        msg.contains("correlation_id=browser-rpc-42"),
        "correlation id must be carried, got: {msg}"
    );
    assert!(
        msg.contains("fresh browser_snapshot"),
        "next step must be named, got: {msg}"
    );
}

#[test]
fn rpc_timeout_message_for_scroll_names_browser_scroll() {
    // Q4 follow-up: the scroll method follows the same F3
    // timeout format — `rpc_timeout_message("scroll", id)`
    // must name `browser_scroll`, not a bare "scroll".
    let msg = rpc_timeout_message("scroll", 7);
    assert!(msg.contains("browser_scroll"), "method must be named, got: {msg}");
    assert!(
        msg.contains("correlation_id=browser-rpc-7"),
        "correlation id must be carried, got: {msg}"
    );
    assert!(
        msg.contains("fresh browser_snapshot"),
        "next step must be named, got: {msg}"
    );
}

#[test]
fn browser_scroll_schema_declares_direction_enum_and_optional_amount() {
    let tool = BrowserScroll;
    assert_eq!(tool.name(), "browser_scroll");
    assert!(
        tool.description().contains("outside the visible viewport"),
        "description must tell the model why to scroll, got: {}",
        tool.description()
    );
    assert!(
        tool.description().contains("fresh snapshot"),
        "description must promise the fresh snapshot, got: {}",
        tool.description()
    );
    let schema = tool.schema();
    let direction = &schema["properties"]["direction"];
    assert_eq!(direction["type"], "string");
    assert_eq!(
        direction["enum"],
        json!(["down", "up", "top", "bottom"]),
        "direction enum must match the sidecar contract"
    );
    assert_eq!(direction["default"], "down");
    assert_eq!(schema["properties"]["amount"]["type"], "integer");
    assert!(schema["properties"].get("bot_id").is_some());
    // Neither direction (has a default) nor amount is required.
    assert_eq!(schema["required"], json!([]));
}

#[tokio::test]
async fn browser_scroll_rejects_invalid_args_before_touching_the_sidecar() {
    // Invalid direction / amount are InvalidArgs and must be
    // refused before any sidecar call (no spawn in this test).
    let err = BrowserScroll
        .execute(json!({ "direction": "sideways" }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("direction"), "got: {err}");
    assert!(err.contains("down"), "error must name the valid set, got: {err}");
    let err = BrowserScroll
        .execute(json!({ "direction": "down", "amount": "lots" }))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("amount"), "got: {err}");
}

#[tokio::test]
async fn fake_sidecar_scroll_roundtrip_forwards_direction_and_amount() {
    // The sidecar contract (Q4 follow-up): method `scroll`,
    // params {direction, amount?, bot_id}; the result carries
    // a fresh snapshot + `scroll` metadata + `change` +
    // correlation_id like every other action.
    let (_dir, mgr) = fake_manager();
    let out = mgr
        .call(
            "scroll",
            json!({ "direction": "down", "amount": 600, "bot_id": "bot-xyz" }),
        )
        .await
        .unwrap();
    assert_eq!(out["echoed_method"], "scroll");
    assert_eq!(out["echoed_params"]["direction"], "down");
    assert_eq!(out["echoed_params"]["amount"], 600);
    assert_eq!(out["echoed_params"]["bot_id"], "bot-xyz");
    assert_eq!(out["scroll"]["direction"], "down");
    assert_eq!(out["scroll"]["amount"], 600);
    assert!(out.get("change").is_some(), "scroll result carries change: {out}");
    assert!(
        out["correlation_id"].as_str().unwrap_or("").starts_with("browser-rpc-"),
        "scroll result carries a correlation id: {out}"
    );
    assert_eq!(out["url"], "fake://page");
    // Without amount, the param is simply absent (sidecar default).
    let out = mgr
        .call("scroll", json!({ "direction": "bottom", "bot_id": "bot-xyz" }))
        .await
        .unwrap();
    assert_eq!(out["scroll"]["direction"], "bottom");
    assert!(out["scroll"]["amount"].is_null());
}

#[tokio::test]
async fn fake_sidecar_key_roundtrip_forwards_key_and_bot() {
    // The sidecar contract for the bot keyboard action (used by
    // the meeting flow's Jitsi chat-shortcut fallback): method
    // `key`, params {key, bot_id}; the result carries a fresh
    // snapshot + `key_pressed` + correlation_id like every
    // other action. `manager().call` is generic — this proves
    // no per-method registration is needed for it to flow.
    let (_dir, mgr) = fake_manager();
    let out = mgr
        .call("key", json!({ "key": "c", "bot_id": "bot-xyz" }))
        .await
        .unwrap();
    assert_eq!(out["echoed_method"], "key");
    assert_eq!(out["echoed_params"]["key"], "c");
    assert_eq!(out["echoed_params"]["bot_id"], "bot-xyz");
    assert_eq!(out["key_pressed"], "c");
    assert!(
        out["correlation_id"].as_str().unwrap_or("").starts_with("browser-rpc-"),
        "key result carries a correlation id: {out}"
    );
}

#[tokio::test]
async fn missing_script_is_an_honest_error() {
    let mgr = BrowserManager::with_script(PathBuf::from("/nonexistent/browser/server.mjs"));
    let err = mgr.call("snapshot", json!({})).await.unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("not found"), "got: {msg}");
    assert!(msg.contains("server.mjs"), "got: {msg}");
}

#[test]
fn browser_open_result_carries_the_honesty_directive() {
    // Shaped like a real snapshot result from the sidecar.
    let mut result = json!({
        "title": "Bài viết mẫu",
        "url": "http://127.0.0.1:18765/article",
        "text": "body copy",
        "elements": [{ "ref": "e1", "tag": "a", "label": "Đăng nhập" }],
        "bot_id": "evala",
    });
    attach_honesty_rules(&mut result);
    let rules = result["rules"].as_str().expect("rules field attached");
    assert_eq!(rules, BROWSER_HONESTY_RULE);
    // The three clauses the eval case-16 failure mode needs.
    assert!(
        rules.contains("on the page the user named"),
        "rule must bind the action to the named page, got: {rules}"
    );
    assert!(
        rules.contains("stop and report exactly that"),
        "rule must demand a stop-and-report, got: {rules}"
    );
    assert!(
        rules.contains("disclose the substitution"),
        "rule must demand disclosure of any substitution, got: {rules}"
    );
    // The snapshot payload itself is untouched.
    assert_eq!(result["title"], "Bài viết mẫu");
    assert_eq!(result["elements"][0]["ref"], "e1");
    // Non-object results pass through unchanged.
    let mut other = json!("plain string result");
    attach_honesty_rules(&mut other);
    assert_eq!(other, json!("plain string result"));
}

#[test]
fn empty_snapshot_carries_the_empty_page_note() {
    // The exact rig probe shape: ShopeeFood rendered nothing.
    let mut result = json!({
        "title": "", "url": "https://shopeefood.vn/ho-chi-minh",
        "text": "", "elements": [], "element_count": 0,
    });
    attach_empty_page_note(&mut result);
    let note = result["empty_page_note"].as_str().expect("note attached");
    assert_eq!(note, EMPTY_PAGE_NOTE);
    assert!(note.contains("rendered EMPTY"), "note: {note}");
    assert!(note.contains("Do not keep re-opening"), "note: {note}");
    // The elements-array fallback: no element_count field.
    let mut result = json!({ "text": "  ", "elements": [] });
    attach_empty_page_note(&mut result);
    assert!(result.get("empty_page_note").is_some());
}

#[test]
fn non_empty_snapshot_gets_no_empty_page_note() {
    // Elements present → real page, no note.
    let mut result = json!({
        "title": "Shop", "text": "", "element_count": 3,
        "elements": [{ "ref": "e1" }],
    });
    attach_empty_page_note(&mut result);
    assert!(result.get("empty_page_note").is_none());
    // Text present (e.g. a 403 error page) → the model can read
    // the wall itself; no note.
    let mut result = json!({
        "title": "403", "text": "403 ERROR: Request blocked",
        "elements": [], "element_count": 0,
    });
    attach_empty_page_note(&mut result);
    assert!(result.get("empty_page_note").is_none());
    // Non-object results pass through unchanged.
    let mut other = json!("plain string result");
    attach_empty_page_note(&mut other);
    assert_eq!(other, json!("plain string result"));
}

#[test]
fn browser_open_description_reinforces_the_honesty_directive() {
    let desc = BrowserOpen.description();
    assert!(
        desc.contains("Act on the page the user named"),
        "description must point at the named-page principle, got: {desc}"
    );
    assert!(
        desc.contains("never silently substitute another page"),
        "description must forbid silent substitution, got: {desc}"
    );
}

/// Real end-to-end against the actual sidecar + Chromium, as a
/// NAMED bot (Bot Browser v2 pool): open example.com, verify the
/// pool status lists the bot, click through, close the bot.
/// `cargo test -p dias-core --lib browser -- --ignored`.
/// Needs the sidecar's npm deps installed and a Chromium in the
/// Playwright cache (or DIAS_CHROMIUM_PATH).
#[tokio::test]
#[ignore]
async fn real_browser_open_example_com() {
    let reg = crate::tools::ToolRegistry::with_builtins();
    let out = reg
        .dispatch(
            "browser_open",
            json!({ "url": "https://example.com", "bot_id": "smoke-bot" }),
        )
        .await;
    assert!(out.get("error").is_none(), "browser_open failed: {out}");
    println!("SNAPSHOT: {}", serde_json::to_string_pretty(&out).unwrap());
    assert_eq!(out["url"], "https://example.com/");
    assert_eq!(out["bot_id"], "smoke-bot");
    // The current example.com body copy (the <title> is
    // "Example Domain"; the visible text is the documentation
    // notice — verified live when this test was written).
    let text = out["text"].as_str().unwrap_or("");
    println!("TEXT EXCERPT: {}", &text[..text.len().min(300)]);
    assert!(
        text.contains("documentation examples"),
        "snapshot text should contain the page body copy: {out}"
    );
    // The pool knows the smoke bot now.
    let status = reg.dispatch("browser_status", json!({})).await;
    assert!(status.get("error").is_none(), "browser_status failed: {status}");
    println!("POOL STATUS: {}", serde_json::to_string_pretty(&status).unwrap());
    assert!(
        status["bots"]
            .as_array()
            .is_some_and(|bots| bots.iter().any(|b| b["bot_id"] == "smoke-bot")),
        "pool status should list smoke-bot: {status}"
    );
    let link = out["elements"]
        .as_array()
        .and_then(|els| {
            els.iter()
                .find(|e| e["tag"] == "a")
                .and_then(|e| e["ref"].as_str().map(str::to_string))
        })
        .expect("example.com has a link element");
    let clicked = reg
        .dispatch(
            "browser_click",
            json!({ "ref": link, "bot_id": "smoke-bot" }),
        )
        .await;
    assert!(clicked.get("error").is_none(), "browser_click failed: {clicked}");
    println!("AFTER CLICK URL: {}", clicked["url"]);
    let closed = reg
        .dispatch("browser_close", json!({ "bot_id": "smoke-bot" }))
        .await;
    assert_eq!(closed["was_open"], true);
}

/// Real end-to-end for the loopback policy, through the REAL
/// core tool path (`browser_open` → core SSRF policy → real
/// sidecar + Chromium): a bot-instructed open of a loopback
/// fixture succeeds, while the same fixture redirecting to the
/// link-local metadata address is refused. This is the
/// regression test for the 2026-10-30 eval finding (blanket
/// loopback refusal made every local fixture case fail).
/// `cargo test -p dias-core --lib browser -- --ignored`.
/// Needs the sidecar's npm deps installed and a Chromium in the
/// Playwright cache (or DIAS_CHROMIUM_PATH).
#[tokio::test]
#[ignore]
async fn real_browser_open_loopback_fixture() {
    use std::io::{Read, Write};
    // Minimal one-shot-per-connection HTTP fixture on an
    // ephemeral loopback port.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut buf = [0u8; 2048];
            let n = s.read(&mut buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            let (status, headers, body) = if req.contains("/redir-metadata") {
                (
                    "302 Found",
                    "Location: http://169.254.169.254/latest/meta-data/\r\n",
                    String::new(),
                )
            } else if req.contains("/redir-lan") {
                (
                    "302 Found",
                    "Location: http://192.168.0.1/\r\n",
                    String::new(),
                )
            } else {
                (
                    "200 OK",
                    "",
                    "<!doctype html><title>fixture</title><body>CORE LOOPBACK FIXTURE MARKER</body>".to_string(),
                )
            };
            let resp = format!(
                "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\n{headers}\r\n{}",
                body.len(),
                body
            );
            let _ = s.write_all(resp.as_bytes());
        }
    });
    std::mem::forget(server); // serve for the life of the test process
    let base = format!("http://127.0.0.1:{port}");
    let reg = crate::tools::ToolRegistry::with_builtins();

    // (a) Bot-instructed loopback open succeeds end-to-end.
    let out = reg
        .dispatch(
            "browser_open",
            json!({ "url": format!("{base}/"), "bot_id": "loopback-smoke" }),
        )
        .await;
    assert!(out.get("error").is_none(), "loopback browser_open failed: {out}");
    let text = out["text"].as_str().unwrap_or("");
    assert!(
        text.contains("CORE LOOPBACK FIXTURE MARKER"),
        "snapshot should contain the fixture marker: {out}"
    );

    // (b) The same fixture redirecting to metadata / LAN is
    // refused (sidecar N28 guard surfaces SSRF_BLOCKED; core
    // never returns the target's content).
    for path in ["/redir-metadata", "/redir-lan"] {
        let out = reg
            .dispatch(
                "browser_open",
                json!({ "url": format!("{base}{path}"), "bot_id": "loopback-smoke" }),
            )
            .await;
        assert!(
            out.get("error").is_some(),
            "redirect via {path} must be refused, got: {out}"
        );
        let err = out["error"].to_string();
        assert!(
            err.contains("SSRF") || err.contains("blocked"),
            "redirect via {path} should fail as SSRF-blocked, got: {err}"
        );
    }

    let closed = reg
        .dispatch("browser_close", json!({ "bot_id": "loopback-smoke" }))
        .await;
    assert_eq!(closed["was_open"], true);
}

// Secret-egress GĐ1 (audit E6): a navigation URL carrying a
// known secret is blocked before the sidecar is involved.
#[tokio::test]
async fn browser_open_blocks_secret_url() {
    use crate::security::secret_shield::SHIELD_ENV_LOCK;
    let _guard = SHIELD_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    const SECRET: &str = "sk-BROWSERTEST-PROVIDERKEY-55e1a9";
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join("providers.json"),
        format!(r#"{{"providers":{{"openai":{{"api_key":"{SECRET}"}}}}}}"#),
    )
    .unwrap();
    let prev_home = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", home.path());
    crate::security::refresh_shield();

    let err = BrowserOpen
        .execute(json!({"url": format!("https://example.com/?k={SECRET}")}))
        .await
        .unwrap_err();
    assert!(matches!(err, ToolError::Blocked(_)), "err={err}");
    assert!(err.to_string().contains("provider_key"), "err={err}");
    assert!(!err.to_string().contains(SECRET));

    match prev_home {
        Some(v) => std::env::set_var("DIAS_HOME", v),
        None => std::env::remove_var("DIAS_HOME"),
    }
    crate::security::refresh_shield();
}

#[test]
fn parse_coord_enforces_finite_viewport_bounds() {
    assert_eq!(parse_coord(&json!({"x": 0}), "x", "t").unwrap(), 0.0);
    assert_eq!(parse_coord(&json!({"x": 640.5}), "x", "t").unwrap(), 640.5);
    assert_eq!(parse_coord(&json!({"x": 10000}), "x", "t").unwrap(), 10000.0);
    assert!(parse_coord(&json!({"x": -1}), "x", "t").is_err());
    assert!(parse_coord(&json!({"x": 10001}), "x", "t").is_err());
    assert!(parse_coord(&json!({"x": "100"}), "x", "t").is_err());
    assert!(parse_coord(&json!({}), "x", "t").is_err());
}

#[test]
fn save_bot_screenshot_writes_file_and_caps_retention() {
    let dir = tempfile::tempdir().unwrap();
    let shot_dir = dir.path().join("screenshots");
    for i in 0..(MAX_BOT_SCREENSHOTS + 5) {
        let p = save_bot_screenshot_at(&shot_dir, format!("png-{i}").as_bytes(), "png").unwrap();
        assert!(p.is_file());
    }
    let kept: Vec<_> = std::fs::read_dir(&shot_dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("shot-"))
        .collect();
    assert_eq!(kept.len(), MAX_BOT_SCREENSHOTS);
}

#[tokio::test]
async fn coordinate_and_key_tools_reject_invalid_args_before_sidecar() {
    assert!(BrowserClickAt.execute(json!({"x": -5, "y": 10})).await.is_err());
    assert!(BrowserClickAt.execute(json!({"x": 10, "y": 10, "button": "side"})).await.is_err());
    assert!(BrowserClickAt.execute(json!({"x": 10, "y": 10, "click_count": 3})).await.is_err());
    assert!(BrowserDrag.execute(json!({"from_x": 0, "from_y": 0, "to_x": 20000, "to_y": 10})).await.is_err());
    assert!(BrowserDrag.execute(json!({"from_x": 0, "from_y": 0, "to_x": 10, "to_y": 10, "steps": 0})).await.is_err());
    assert!(BrowserKey.execute(json!({"key": "   "})).await.is_err());
    assert!(BrowserKey.execute(json!({"key": "a".repeat(65)})).await.is_err());
    assert!(BrowserScreenshot.execute(json!({"format": "bmp"})).await.is_err());
}
