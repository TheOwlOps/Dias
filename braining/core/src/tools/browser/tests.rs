use super::*;

/// A fake sidecar speaking the same line protocol: canned snapshot,
/// a "flaky" method that kills the process on first sight of a
/// marker path (so the manager's restart + retry can succeed on
/// the second process), and a "dias" method answering with a
/// JSON-RPC error. Written to a temp dir per test.
const FAKE_SIDECAR: &str = r#"
import readline from "node:readline";
import fs from "node:fs";
const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let req;
  try { req = JSON.parse(line); } catch { return; }
  const { id, method, params } = req;
  const send = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");
  if (method === "snapshot") {
    send({ jsonrpc: "2.0", id, result: {
      title: "Fake Page", url: "fake://page", text: "hello fake",
      bot_id: (params && params.bot_id) || "default",
      elements: [{ ref: "e1", tag: "button", label: "OK" }], element_count: 1 } });
  } else if (method === "status") {
    send({ jsonrpc: "2.0", id, result: {
      bots: [{ bot_id: "fake-bot", tier: "hot", has_page: true, last_url: "fake://page" }],
      cold_bots: ["old-bot"], shards: 1, caps: { hot: 2, warm: 6 },
      counts: { hot: 1, warm: 0, cold: 1, live: 1 } } });
  } else if (method === "scroll") {
    send({ jsonrpc: "2.0", id, result: {
      title: "Fake Page", url: "fake://page", text: "hello fake after scroll",
      bot_id: (params && params.bot_id) || "default",
      elements: [{ ref: "e1", tag: "button", label: "OK" }], element_count: 1,
      scroll: { direction: (params && params.direction) || "down", amount: (params && params.amount) ?? null },
      change: {},
      correlation_id: "browser-rpc-" + id,
      echoed_method: method, echoed_params: params || {} } });
  } else if (method === "slow") {
    // Answers after 3s: used to prove other calls are NOT queued
    // behind an in-flight one at the manager level.
    setTimeout(() => send({ jsonrpc: "2.0", id, result: { ok: true, slow: true } }), 3000);
  } else if (method === "flaky") {
    const marker = params && params.marker;
    if (!fs.existsSync(marker)) {
      fs.writeFileSync(marker, "x");
      process.exit(3); // die without answering: transport failure
    }
    send({ jsonrpc: "2.0", id, result: { ok: true, note: "second process answered" } });
  } else if (method === "emit_frames") {
    // Unsolicited notifications (no id): one for another bot, then
    // one for fake-bot — both BEFORE the actual response.
    send({ jsonrpc: "2.0", method: "frame", params: { bot_id: "other-bot", jpeg_base64: "T1RIRVI=", width: 640, height: 480 } });
    send({ jsonrpc: "2.0", method: "frame", params: { bot_id: "fake-bot", jpeg_base64: "RkFLRQ==", width: 800, height: 600 } });
    send({ jsonrpc: "2.0", id, result: { ok: true } });
  } else if (method === "key") {
    send({ jsonrpc: "2.0", id, result: {
      title: "Fake Page", url: "fake://page", text: "hello fake after key",
      bot_id: (params && params.bot_id) || "default",
      elements: [{ ref: "e1", tag: "button", label: "OK" }], element_count: 1,
      key_pressed: (params && params.key) || null,
      correlation_id: "browser-rpc-" + id,
      echoed_method: method, echoed_params: params || {} } });
  } else if (method === "shard_cap") {
    // Appends every call to a log beside the script, so the test
    // can see what EACH sidecar generation was told (the log
    // survives the process, unlike the fake's memory).
    const logPath = new URL("./shard-caps.log", import.meta.url).pathname;
    fs.appendFileSync(logPath, JSON.stringify({ bot_id: (params && params.bot_id) || null, cap_mb: (params && params.cap_mb) ?? null }) + "\n");
    send({ jsonrpc: "2.0", id, result: { ok: true, bot_id: (params && params.bot_id) || null, cap_mb: (params && params.cap_mb) ?? null } });
  } else if (["view_start", "view_stop", "control_set", "help_set", "fill_login", "input", "purge"].includes(method)) {
    send({ jsonrpc: "2.0", id, result: { echoed_method: method, echoed_params: params || {} } });
  } else if (method === "dias") {
    send({ jsonrpc: "2.0", id, error: { code: -32001, message: "kadias happened", data: { code: "FAKE_ERROR" } } });
  } else if (method === "dias_id") {
    send({ jsonrpc: "2.0", id, error: { code: -32001, message: "dias with id", data: { code: "FAKE_CODE", correlation_id: "browser-rpc-99" } } });
  } else {
    send({ jsonrpc: "2.0", id, error: { code: -32601, message: "unknown method", data: { code: "METHOD_NOT_FOUND" } } });
  }
});
"#;

fn fake_manager() -> (tempfile::TempDir, BrowserManager) {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-sidecar.mjs");
    std::fs::write(&script, FAKE_SIDECAR).unwrap();
    (dir, BrowserManager::with_script(script))
}

#[tokio::test]
async fn fake_sidecar_spawn_and_snapshot_roundtrip() {
    let (_dir, mgr) = fake_manager();
    let out = mgr.call("snapshot", json!({})).await.unwrap();
    assert_eq!(out["title"], "Fake Page");
    assert_eq!(out["elements"][0]["label"], "OK");
    // Second call reuses the same live process.
    let out2 = mgr.call("snapshot", json!({})).await.unwrap();
    assert_eq!(out2["url"], "fake://page");
}

#[tokio::test]
async fn calls_run_concurrently_not_behind_the_slot_lock() {
    // WS-A regression: the manager used to hold the sidecar slot
    // Mutex for the whole RPC, so the live view's view_start and
    // the status polls waited behind any in-flight bot call
    // (measured live: 71.9 s behind one slow navigation). A fast
    // call issued while a 3 s call is in flight must complete
    // long before the slow one.
    let (_dir, mgr) = fake_manager();
    let mgr = Arc::new(mgr);
    let slow_mgr = mgr.clone();
    let slow = tokio::spawn(async move { slow_mgr.call("slow", json!({})).await });
    // Give the slow call time to reach the sidecar.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = std::time::Instant::now();
    let out = mgr.call("status", json!({})).await.unwrap();
    let elapsed = started.elapsed();
    assert_eq!(out["shards"], 1);
    assert!(
        elapsed < Duration::from_secs(2),
        "status waited {elapsed:?} behind the in-flight slow call"
    );
    let slow_out = slow.await.unwrap().unwrap();
    assert_eq!(slow_out["slow"], true);
}

#[tokio::test]
async fn shard_cap_override_is_reapplied_after_sidecar_respawn() {
    // The sidecar keeps cap overrides in its own process memory:
    // when it dies and respawns, the override must come back
    // from the manager's ledger, or a meeting bot silently
    // falls back to the stock cap. The fake logs every
    // shard_cap call it receives to a file that survives the
    // process, so the test sees each generation's view.
    let (dir, mgr) = fake_manager();
    let log_path = dir.path().join("shard-caps.log");
    let read_log = || -> Vec<Value> {
        std::fs::read_to_string(&log_path)
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    };
    mgr.set_shard_cap("fake-bot", Some(2048)).await.unwrap();
    assert_eq!(
        read_log(),
        vec![json!({ "bot_id": "fake-bot", "cap_mb": 2048 })]
    );
    // Kill the sidecar (flaky dies on first sight of the
    // marker); the manager respawns it for the retry — and the
    // new generation must be told the override again, BEFORE
    // the retried call is answered.
    let marker = dir.path().join("flaky-marker");
    let out = mgr
        .call("flaky", json!({ "marker": marker.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(out["note"], "second process answered");
    assert_eq!(
        read_log(),
        vec![
            json!({ "bot_id": "fake-bot", "cap_mb": 2048 }),
            json!({ "bot_id": "fake-bot", "cap_mb": 2048 }),
        ],
        "the respawned generation must receive the override again"
    );
    // Clearing removes the override from the ledger: the clear
    // itself is delivered, but a later respawn must NOT
    // resurrect it.
    mgr.set_shard_cap("fake-bot", None).await.unwrap();
    let marker2 = dir.path().join("flaky-marker-2");
    mgr.call("flaky", json!({ "marker": marker2.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(
        read_log(),
        vec![
            json!({ "bot_id": "fake-bot", "cap_mb": 2048 }),
            json!({ "bot_id": "fake-bot", "cap_mb": 2048 }),
            json!({ "bot_id": "fake-bot", "cap_mb": null }),
        ],
        "after a clear, a respawn must not re-apply anything"
    );
}

#[tokio::test]
async fn dead_sidecar_is_restarted_once_and_call_retried() {
    let (dir, mgr) = fake_manager();
    let marker = dir.path().join("flaky-marker");
    let out = mgr
        .call("flaky", json!({ "marker": marker.to_string_lossy() }))
        .await
        .unwrap();
    assert_eq!(out["note"], "second process answered");
}

#[tokio::test]
async fn sidecar_that_keeps_dying_surfaces_an_error() {
    let (dir, mgr) = fake_manager();
    // Marker inside a directory that does not exist: the fake's
    // writeFileSync throws, the process dies on BOTH attempts.
    let marker = dir.path().join("no-such-dir").join("marker");
    let err = mgr
        .call("flaky", json!({ "marker": marker.to_string_lossy() }))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("restart"),
        "expected the restart-exhausted error, got: {err}"
    );
}

#[tokio::test]
async fn bot_id_param_is_forwarded_to_the_sidecar() {
    let (_dir, mgr) = fake_manager();
    let out = mgr
        .call("snapshot", json!({ "bot_id": "bot-xyz" }))
        .await
        .unwrap();
    assert_eq!(out["bot_id"], "bot-xyz");
    // And without the param the fake's own default shows through.
    let out = mgr.call("snapshot", json!({})).await.unwrap();
    assert_eq!(out["bot_id"], "default");
}

#[tokio::test]
async fn status_call_maps_the_pool_payload_through() {
    let (_dir, mgr) = fake_manager();
    let out = mgr.call("status", json!({})).await.unwrap();
    assert_eq!(out["caps"]["hot"], 2);
    assert_eq!(out["caps"]["warm"], 6);
    assert_eq!(out["shards"], 1);
    assert_eq!(out["bots"][0]["bot_id"], "fake-bot");
    assert_eq!(out["bots"][0]["tier"], "hot");
    assert_eq!(out["cold_bots"][0], "old-bot");
    assert_eq!(out["counts"]["live"], 1);
}

/// A stub two-bot pool payload for the browser_status scoping
/// tests: every per-bot collection carries bot-a AND bot-b.
fn stub_pool_status() -> Value {
    json!({
        "bots": [
            { "bot_id": "bot-a", "tier": "hot", "has_page": true,
              "title": "A Page", "last_url": "https://a.example/",
              "last_help_resolution": { "outcome": "skipped", "reason": "a task", "at_ms": 7 } },
            { "bot_id": "bot-b", "tier": "hot", "has_page": true,
              "title": "B Secret", "last_url": "https://b.example/",
              "last_help_resolution": { "outcome": "done", "reason": "b secret task", "at_ms": 8 } }
        ],
        "cold_bots": ["bot-a", "bot-b"],
        "cold_details": [
            { "bot_id": "bot-a", "last_url": "https://a.example/old" },
            { "bot_id": "bot-b", "last_url": "https://b.example/old" }
        ],
        "help_requests": [
            { "bot_id": "bot-a", "reason": "a needs help", "since_ms": 1 },
            { "bot_id": "bot-b", "reason": "b needs help", "since_ms": 2 }
        ],
        "last_help_resolutions": [
            { "bot_id": "bot-a", "outcome": "skipped", "reason": "a task", "at_ms": 7 },
            { "bot_id": "bot-b", "outcome": "done", "reason": "b secret task", "at_ms": 8 }
        ],
        "control_held_bots": ["bot-a", "bot-b"],
        "downloads": [
            { "bot_id": "bot-a", "filename": "a.txt", "state": "saved" },
            { "bot_id": "bot-b", "filename": "b.txt", "state": "saved" }
        ],
        "shard_details": [
            { "pid": 111, "rss_mb": 10, "bots": ["bot-a", "bot-b"] }
        ],
        "shards": 1,
        "pool_rss_mb": 42,
        "pool_rss_budget_mb": 1024,
        "caps": { "hot": 2, "warm": 6 },
        "counts": { "hot": 2, "warm": 0, "cold": 2, "live": 2 }
    })
}

#[test]
fn browser_status_scoped_to_context_bot_shows_only_that_bot() {
    let out = browser_status_for_context(stub_pool_status(), Some("bot-a"));
    let text = serde_json::to_string(&out).unwrap();
    assert!(!text.contains("bot-b"), "no other bot id anywhere: {text}");
    assert!(!text.contains("B Secret"), "no other bot title: {text}");
    assert!(!text.contains("b.example"), "no other bot URL: {text}");
    assert!(!text.contains("b needs help"), "no other bot help: {text}");
    assert!(!text.contains("b secret task"), "no other bot resolution: {text}");
    // Every per-bot collection holds exactly bot-a's entry.
    assert_eq!(out["bots"].as_array().unwrap().len(), 1);
    assert_eq!(out["bots"][0]["bot_id"], "bot-a");
    // Wave 6: the bot's own last_help_resolution rides its
    // status entry through the scoping untouched.
    assert_eq!(out["bots"][0]["last_help_resolution"]["outcome"], "skipped");
    assert_eq!(out["bots"][0]["last_help_resolution"]["reason"], "a task");
    assert_eq!(out["cold_bots"], json!(["bot-a"]));
    assert_eq!(out["cold_details"].as_array().unwrap().len(), 1);
    assert_eq!(out["cold_details"][0]["bot_id"], "bot-a");
    assert_eq!(out["help_requests"].as_array().unwrap().len(), 1);
    assert_eq!(out["help_requests"][0]["bot_id"], "bot-a");
    assert_eq!(out["last_help_resolutions"].as_array().unwrap().len(), 1);
    assert_eq!(out["last_help_resolutions"][0]["bot_id"], "bot-a");
    assert_eq!(out["control_held_bots"], json!(["bot-a"]));
    assert_eq!(out["downloads"].as_array().unwrap().len(), 1);
    assert_eq!(out["downloads"][0]["bot_id"], "bot-a");
    // Shard detail names other bots → dropped in scoped mode.
    assert!(out.get("shard_details").is_none(), "scoped: {out}");
    // Pool-level aggregates are kept as-is.
    assert_eq!(out["shards"], 1);
    assert_eq!(out["pool_rss_mb"], 42);
    assert_eq!(out["pool_rss_budget_mb"], 1024);
    assert_eq!(out["caps"]["hot"], 2);
    assert_eq!(out["counts"]["live"], 2);
}

#[test]
fn browser_status_without_context_is_the_full_pool_unchanged() {
    let full = stub_pool_status();
    let out = browser_status_for_context(full.clone(), None);
    assert_eq!(out, full, "no context → byte-identical full pool");
}

#[tokio::test]
async fn frame_notifications_reach_the_right_bot_subscriber() {
    let (_dir, mgr) = fake_manager();
    // Subscribe BEFORE the sidecar emits: broadcast only reaches
    // live subscribers.
    let mut frames = mgr.subscribe_frames("fake-bot");
    let out = mgr.call("emit_frames", json!({})).await.unwrap();
    assert_eq!(out["ok"], true);
    let frame = tokio::time::timeout(Duration::from_secs(5), frames.next())
        .await
        .expect("a frame should arrive in time")
        .expect("the frame stream stays open");
    assert_eq!(frame.bot_id, "fake-bot");
    assert_eq!(frame.jpeg_base64, "RkFLRQ==");
    assert_eq!(frame.width, 800);
    assert_eq!(frame.height, 600);
    // The other-bot frame was filtered out — nothing else comes.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), frames.next())
            .await
            .is_err(),
        "frames for other bots must not be delivered"
    );
}

#[tokio::test]
async fn view_control_help_and_input_wrappers_forward() {
    let (_dir, mgr) = fake_manager();
    let out = mgr.view_start("bot-1").await.unwrap();
    assert_eq!(out["echoed_method"], "view_start");
    assert_eq!(out["echoed_params"]["bot_id"], "bot-1");
    let out = mgr.set_control("bot-1", true, None).await.unwrap();
    assert_eq!(out["echoed_method"], "control_set");
    assert_eq!(out["echoed_params"]["held"], true);
    // No outcome → no help_outcome field on the wire at all
    // (unmarked releases behave exactly as before Wave 6).
    assert!(out["echoed_params"].get("help_outcome").is_none());
    // Wave 6: a hand-back outcome is forwarded verbatim.
    let out = mgr
        .set_control("bot-1", false, Some("skipped"))
        .await
        .unwrap();
    assert_eq!(out["echoed_method"], "control_set");
    assert_eq!(out["echoed_params"]["held"], false);
    assert_eq!(out["echoed_params"]["help_outcome"], "skipped");
    let out = mgr
        .set_control("bot-1", false, Some("done"))
        .await
        .unwrap();
    assert_eq!(out["echoed_params"]["help_outcome"], "done");
    let out = mgr.set_help("bot-1", Some("stuck at 2FA")).await.unwrap();
    assert_eq!(out["echoed_method"], "help_set");
    assert_eq!(out["echoed_params"]["reason"], "stuck at 2FA");
    let out = mgr.set_help("bot-1", None).await.unwrap();
    assert!(out["echoed_params"]["reason"].is_null());
    let out = mgr
        .send_input("bot-1", json!({ "kind": "click", "x": 10, "y": 20 }))
        .await
        .unwrap();
    assert_eq!(out["echoed_method"], "input");
    assert_eq!(out["echoed_params"]["bot_id"], "bot-1");
    assert_eq!(out["echoed_params"]["kind"], "click");
    let out = mgr.view_stop("bot-1").await.unwrap();
    assert_eq!(out["echoed_method"], "view_stop");
}

#[test]
fn state_changing_classification_matches_the_design_table() {
    for name in [
        "browser_open",
        "browser_click",
        "browser_type",
        "browser_dialog",
        "browser_upload",
        "browser_scroll",
        "browser_close_tab",
        "browser_close",
        "browser_fill_saved_login",
    ] {
        assert!(browser_tool_is_state_changing(name), "{name} must be gated");
    }
    for name in ["browser_snapshot", "browser_status", "browser_wait"] {
        assert!(!browser_tool_is_state_changing(name), "{name} stays parallel");
    }
}

#[tokio::test]
async fn state_gate_serializes_one_bot_but_not_other_bots() {
    // Shared counters: how many gated sections are live for
    // bot-a, and in total, with their observed maxima.
    #[derive(Default)]
    struct Probe {
        in_a: usize,
        max_a: usize,
        in_all: usize,
        max_all: usize,
    }
    let probe = Arc::new(std::sync::Mutex::new(Probe::default()));
    let run = |bot: &'static str| {
        let probe = probe.clone();
        async move {
            with_browser_state_gate(bot, async {
                {
                    let mut p = probe.lock().unwrap();
                    p.in_all += 1;
                    p.max_all = p.max_all.max(p.in_all);
                    if bot == "gate-test-bot-a" {
                        p.in_a += 1;
                        p.max_a = p.max_a.max(p.in_a);
                    }
                }
                tokio::time::sleep(Duration::from_millis(90)).await;
                let mut p = probe.lock().unwrap();
                p.in_all -= 1;
                if bot == "gate-test-bot-a" {
                    p.in_a -= 1;
                }
            })
            .await
        }
    };
    let a1 = tokio::spawn(run("gate-test-bot-a"));
    let a2 = tokio::spawn(run("gate-test-bot-a"));
    let b1 = tokio::spawn(run("gate-test-bot-b"));
    a1.await.unwrap();
    a2.await.unwrap();
    b1.await.unwrap();
    let p = probe.lock().unwrap();
    assert_eq!(p.max_a, 1, "two turns of one bot never overlap inside the gate");
    assert!(p.max_all >= 2, "a different bot's call runs in parallel (max {})", p.max_all);
}

mod profiles;
mod navigation;

/// RAII guard pointing `$DIAS_HOME` at a fresh temp dir (the
/// fs.rs TestHome pattern) — permissions and the logins index are
/// read from there. One lock for the whole module: env is
/// process-global.
static HOME_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct TempHome {
    _dir: tempfile::TempDir,
    prev: Option<String>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

fn temp_home() -> TempHome {
    let guard = HOME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let prev = std::env::var("DIAS_HOME").ok();
    std::env::set_var("DIAS_HOME", dir.path());
    TempHome {
        _dir: dir,
        prev,
        _guard: guard,
    }
}

impl Drop for TempHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}
