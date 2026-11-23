//! Integration test for the X DM tools (`tools/x_dm.rs`) against a
//! FAKE browser sidecar — no Chromium, no network, no X account.
//!
//! The seam: `x_dm` drives the process-wide browser manager
//! (`browser::manager()`), whose sidecar script resolves through
//! `resolve_sidecar_script`: the `BOOM_BROWSER_SIDECAR` env var wins
//! when the manager has no script override. This test binary is its
//! own process, so setting `BOOM_BROWSER_SIDECAR` (and `BOOM_HOME`)
//! before the first tool call points the global manager at the fake
//! script below for the whole run. Everything runs inside ONE test
//! function, sequentially: the manager is a `OnceLock` singleton and
//! the env is process-global.
//!
//! The fake speaks the sidecar's newline JSON-RPC, keeps an
//! in-memory "current page", and appends every `type`/`click` call
//! to a log file (path via the inherited `XDM_FAKE_LOG` env var) so
//! the test can assert exactly what the send flow dispatched.
//!
//! Run with:
//!   cargo test -p boom-core --test x_dm_fake_sidecar -- --nocapture --test-threads=1

use serde_json::{json, Value};

use boom_core::tools::x_dm::{XDmConversations, XDmRead, XDmSend};
use boom_core::tools::Tool;

/// Stateful fake sidecar: an inbox page with two conversations, one
/// thread page with a compose box + Send button, and a sent flag
/// that makes the just-sent text appear in the thread afterwards
/// (which is what makes `x_dm_send` report `confirmed: true`).
const FAKE_SIDECAR: &str = r#"
import readline from "node:readline";
import fs from "node:fs";

const LOG = process.env.XDM_FAKE_LOG || "";
const record = (obj) => { if (LOG) fs.appendFileSync(LOG, JSON.stringify(obj) + "\n"); };

const SENT_TEXT = () => state.sentText;

const state = { page: "list", sentText: null, sent: false };

function listSnapshot() {
  return {
    title: "Messages / X",
    url: "https://x.com/messages",
    text: "Messages\nAlice Example\nTeam Group",
    elements: [
      { ref: "e1", tag: "a", role: "link", label: "Alice Example\n2:34 PM\nHello there", href: "/messages/111-222" },
      { ref: "e2", tag: "a", role: "link", label: "Team Group\nNov 22\nStandup moved", href: "/messages/987654321" },
    ],
    element_count: 2,
  };
}

function threadSnapshot() {
  let text = "Hi Alice, are you there?\n2:34 PM\nYes I am here\n2:35 PM";
  if (state.sent && SENT_TEXT()) text += "\n" + SENT_TEXT() + "\n2:36 PM";
  return {
    title: "Alice Example / X",
    url: "https://x.com/messages/111-222",
    text,
    elements: [
      { ref: "compose-box", tag: "div", role: "textbox", label: "Message Alice Example", contenteditable: "true" },
      { ref: "send-btn", tag: "button", role: "button", label: "Send" },
    ],
    element_count: 2,
  };
}

function currentSnapshot() {
  return state.page === "thread" ? threadSnapshot() : listSnapshot();
}

const rl = readline.createInterface({ input: process.stdin });
rl.on("line", (line) => {
  let req;
  try { req = JSON.parse(line); } catch { return; }
  const { id, method, params } = req;
  const send = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");
  const ok = (result) => send({ jsonrpc: "2.0", id, result });
  if (method === "open") {
    const url = (params && params.url) || "";
    state.page = url.includes("/messages/") ? "thread" : "list";
    ok(currentSnapshot());
  } else if (method === "snapshot") {
    ok(currentSnapshot());
  } else if (method === "type") {
    record({ method: "type", ref: params && params.ref, text: params && params.text, submit: !!(params && params.submit) });
    if (params && params.ref === "compose-box") state.sentText = params.text;
    ok(currentSnapshot());
  } else if (method === "click") {
    record({ method: "click", ref: params && params.ref });
    if (params && params.ref === "send-btn") state.sent = true;
    ok(currentSnapshot());
  } else {
    send({ jsonrpc: "2.0", id, error: { code: -32601, message: "unknown method", data: { code: "METHOD_NOT_FOUND" } } });
  }
});
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn x_dm_tools_against_fake_sidecar() {
    let home = tempfile::tempdir().expect("temp BOOM_HOME");
    let script = home.path().join("fake-x-sidecar.mjs");
    std::fs::write(&script, FAKE_SIDECAR).expect("write fake sidecar");
    let log = home.path().join("calls.log");

    // Point the process-wide browser manager at the fake BEFORE any
    // tool call initializes it (the manager is a OnceLock singleton).
    std::env::set_var("BOOM_HOME", home.path());
    std::env::set_var("BOOM_BROWSER_SIDECAR", &script);
    std::env::set_var("XDM_FAKE_LOG", &log);

    // 1) Inbox list: the fake shows two conversations; the tool must
    //    return exactly those two ids, in page order.
    let out = XDmConversations
        .execute(json!({}))
        .await
        .expect("x_dm_conversations through the fake sidecar");
    assert_eq!(out["status"], "ready", "got: {out}");
    assert_eq!(out["count"], 2, "got: {out}");
    let ids: Vec<&str> = out["conversations"]
        .as_array()
        .expect("conversations array")
        .iter()
        .filter_map(|c| c["conversation_id"].as_str())
        .collect();
    assert_eq!(ids, vec!["111-222", "987654321"], "got: {out}");
    assert_eq!(out["conversations"][0]["label"], "Alice Example");

    // 2) Thread read: the parsed messages of the scripted thread.
    let out = XDmRead
        .execute(json!({ "conversation_id": "111-222" }))
        .await
        .expect("x_dm_read through the fake sidecar");
    assert_eq!(out["status"], "ready", "got: {out}");
    assert_eq!(out["conversation_id"], "111-222");
    assert_eq!(out["count"], 2, "got: {out}");
    assert_eq!(out["messages"][0]["text"], "Hi Alice, are you there?");
    assert_eq!(out["messages"][0]["time"], "2:34 PM");
    assert_eq!(out["messages"][1]["text"], "Yes I am here");
    assert_eq!(out["messages"][1]["time"], "2:35 PM");

    // 3) Send: type into the compose box, click Send, and the text
    //    visible in the thread afterwards makes it confirmed.
    let out = XDmSend
        .execute(json!({
            "conversation_id": "111-222",
            "text": "Integration hello from the fake sidecar",
        }))
        .await
        .expect("x_dm_send through the fake sidecar");
    assert_eq!(out["status"], "sent", "got: {out}");
    assert_eq!(out["confirmed"], true, "got: {out}");

    // The fake's call log proves the exact dispatches: one `type`
    // into the compose ref with the exact text, one `click` on the
    // Send button ref.
    let log_text = std::fs::read_to_string(&log).expect("fake sidecar call log");
    let calls: Vec<Value> = log_text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).expect("log line is JSON"))
        .collect();
    let type_call = calls
        .iter()
        .find(|c| c["method"] == "type")
        .expect("a type call was dispatched");
    assert_eq!(type_call["ref"], "compose-box", "log: {log_text}");
    assert_eq!(
        type_call["text"], "Integration hello from the fake sidecar",
        "log: {log_text}"
    );
    let click_call = calls
        .iter()
        .find(|c| c["method"] == "click")
        .expect("a click call was dispatched");
    assert_eq!(click_call["ref"], "send-btn", "log: {log_text}");
}
