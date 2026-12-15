#!/usr/bin/env node
// Integration test for `type` on real form controls: drives the
// REAL server.mjs over stdio JSON-RPC against a tiny local form
// page. Proves, end to end:
//   1. the snapshot lists a <select>'s options + selected label;
//   2. type sets a <select> by option LABEL (selectOption path);
//   3. type sets a <select> by option VALUE;
//   4. an unknown option fails with NO_SUCH_OPTION listing the
//      real options (so a model can retry in one step);
//   5. a batch `fields` call fills text + select + text in ONE
//      call, and a bad ref in the middle reports per-field failure
//      while the remaining fields still land;
//   6. a batch over the 12-field cap is rejected up front.
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or DIAS_CHROMIUM_PATH). If none can launch,
// the test SKIPS loudly (banner + exit 0) instead of passing vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 45_000;
const BOT = "formbot";

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}

// --- tiny form page ---------------------------------------------------------
// Values are mirrored into #readout by input/change listeners, and
// the snapshot itself carries each field's value — both are checked.
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>forms test</title><body>
<form id="f">
  <p><input id="name" aria-label="Full name" placeholder="Full name"></p>
  <p><select id="country" aria-label="Country">
    <option value="">-- choose --</option>
    <option value="vn">Vietnam</option>
    <option value="en">English</option>
    <option value="ja">Japanese</option>
  </select></p>
  <p><input id="city" aria-label="City" placeholder="City"></p>
</form>
<div id="readout">VALUES pending</div>
<script>
  function sync() {
    document.getElementById("readout").textContent =
      "VALUES name=[" + document.getElementById("name").value +
      "] country=[" + document.getElementById("country").value +
      "] city=[" + document.getElementById("city").value + "]";
  }
  for (const id of ["name", "country", "city"]) {
    document.getElementById(id).addEventListener("input", sync);
    document.getElementById(id).addEventListener("change", sync);
  }
  sync();
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-forms-test-"));
const env = { ...process.env };
// The test page is loopback-only; the sandbox egress proxy must not
// get involved, so the child runs with a proxy-free environment.
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, { DIAS_HOME: diasHome });
const child = spawn(process.execPath, [SIDECAR], { env, stdio: ["pipe", "pipe", "inherit"] });

let nextId = 0;
const pending = new Map();
let buf = "";
child.stdout.on("data", (chunk) => {
  buf += chunk;
  let idx;
  while ((idx = buf.indexOf("\n")) !== -1) {
    const line = buf.slice(0, idx);
    buf = buf.slice(idx + 1);
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue;
    }
    const entry = pending.get(msg.id);
    if (!entry) continue;
    pending.delete(msg.id);
    clearTimeout(entry.timer);
    if (msg.error) entry.reject(msg.error);
    else entry.resolve(msg.result);
  }
});
function rpc(method, params = {}) {
  return new Promise((resolve, reject) => {
    const id = ++nextId;
    const timer = setTimeout(() => {
      pending.delete(id);
      reject(new Error(`rpc ${method} timed out after ${RPC_TIMEOUT_MS}ms`));
    }, RPC_TIMEOUT_MS);
    pending.set(id, { resolve, reject, timer });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
}
async function shutdown() {
  try {
    child.stdin.end();
  } catch {}
  await new Promise((r) => setTimeout(r, 500));
  try {
    child.kill("SIGKILL");
  } catch {}
  pageServer.close();
}

// --- helpers ----------------------------------------------------------------
function refFor(snap, label) {
  const el = snap.elements.find((e) => e.label === label);
  if (!el) fail(`no element labeled ${JSON.stringify(label)} in snapshot: ${JSON.stringify(snap.elements)}`);
  return el.ref;
}
function elFor(snap, label) {
  return snap.elements.find((e) => e.label === label);
}

// --- the actual test ----------------------------------------------------------
try {
  let snap;
  try {
    snap = await rpc("open", { bot_id: BOT, url: `${base}/` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the forms integration test did NOT run. This is not a pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }

  // 1. Snapshot exposes the select's options + current selection.
  const sel = elFor(snap, "Country");
  if (!sel || sel.tag !== "select") fail(`Country element should be a <select>, got ${JSON.stringify(sel)}`);
  if (JSON.stringify(sel.options) !== JSON.stringify(["-- choose --", "Vietnam", "English", "Japanese"])) {
    fail(`select options mismatch: ${JSON.stringify(sel.options)}`);
  }
  if (sel.selected_label !== "-- choose --") {
    fail(`selected_label should start at the placeholder, got ${JSON.stringify(sel.selected_label)}`);
  }
  ok("snapshot lists the select's option labels and the selected label");

  // 2. Type by LABEL.
  snap = await rpc("type", { bot_id: BOT, ref: sel.ref, text: "English" });
  if (elFor(snap, "Country").value !== "en" || elFor(snap, "Country").selected_label !== "English") {
    fail(`after label-type the select should be en/English, got ${JSON.stringify(elFor(snap, "Country"))}`);
  }
  if (!snap.text.includes("country=[en]")) fail(`page readout should show country=[en], got: ${snap.text}`);
  ok("type set the select by option label (English -> en)");

  // 3. Type by VALUE.
  snap = await rpc("type", { bot_id: BOT, ref: refFor(snap, "Country"), text: "ja" });
  if (elFor(snap, "Country").value !== "ja" || elFor(snap, "Country").selected_label !== "Japanese") {
    fail(`after value-type the select should be ja/Japanese, got ${JSON.stringify(elFor(snap, "Country"))}`);
  }
  ok("type set the select by option value (ja -> Japanese)");

  // 4. Unknown option -> NO_SUCH_OPTION listing the real options.
  let err = null;
  try {
    await rpc("type", { bot_id: BOT, ref: refFor(snap, "Country"), text: "Klingon" });
  } catch (e) {
    err = e;
  }
  if (!err) fail("typing a nonexistent option should have failed");
  if (!err.data || err.data.code !== "NO_SUCH_OPTION") {
    fail(`expected NO_SUCH_OPTION, got ${JSON.stringify(err)}`);
  }
  if (!err.message.includes("Vietnam") || !err.message.includes("English") || !err.message.includes('"en"')) {
    fail(`NO_SUCH_OPTION message should list labels and values, got: ${err.message}`);
  }
  ok("unknown option rejected with NO_SUCH_OPTION listing the real options");

  // 5. Batch: text + BAD ref + select-by-label + text, in ONE call.
  snap = await rpc("open", { bot_id: BOT, url: `${base}/` }); // fresh values, fresh refs
  const batch = await rpc("type", {
    bot_id: BOT,
    fields: [
      { ref: refFor(snap, "Full name"), text: "Ada Lovelace" },
      { ref: "e999", text: "nobody" },
      { ref: refFor(snap, "Country"), text: "Vietnam" },
      { ref: refFor(snap, "City"), text: "Hanoi" },
    ],
  });
  if (!Array.isArray(batch.fields) || batch.fields.length !== 4) {
    fail(`batch result should carry 4 per-field entries, got ${JSON.stringify(batch.fields)}`);
  }
  const [f0, f1, f2, f3] = batch.fields;
  if (!f0.ok || f1.ok || !f2.ok || !f3.ok) {
    fail(`per-field results should be ok/fail/ok/ok, got ${JSON.stringify(batch.fields)}`);
  }
  if (!f1.error || !f1.error.includes("e999")) {
    fail(`the bad field's error should name the bad ref, got ${JSON.stringify(f1)}`);
  }
  if (elFor(batch, "Full name").value !== "Ada Lovelace") {
    fail(`batch field 1 did not land: ${JSON.stringify(elFor(batch, "Full name"))}`);
  }
  if (elFor(batch, "Country").value !== "vn") {
    fail(`batch select did not land: ${JSON.stringify(elFor(batch, "Country"))}`);
  }
  if (elFor(batch, "City").value !== "Hanoi") {
    fail(`batch field after the bad ref did not land: ${JSON.stringify(elFor(batch, "City"))}`);
  }
  if (!batch.text.includes("name=[Ada Lovelace]") || !batch.text.includes("country=[vn]") || !batch.text.includes("city=[Hanoi]")) {
    fail(`page readout should show all three values, got: ${batch.text}`);
  }
  ok("one batch call filled text+select+text; the bad ref failed per-field and the rest still landed");

  // 6. Batch over the cap is rejected before touching the page.
  err = null;
  try {
    await rpc("type", {
      bot_id: BOT,
      fields: Array.from({ length: 13 }, () => ({ ref: "e1", text: "x" })),
    });
  } catch (e) {
    err = e;
  }
  if (!err || !err.data || err.data.code !== "INVALID_PARAMS") {
    fail(`a 13-field batch should be INVALID_PARAMS, got ${JSON.stringify(err)}`);
  }
  ok("batch over the 12-field cap rejected with INVALID_PARAMS");

  console.log("\nFORMS INTEGRATION TEST PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
