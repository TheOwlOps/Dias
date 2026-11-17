#!/usr/bin/env node
// Integration test for the Q4 per-action watchdogs (A-GAP-1/3/7/8):
// drives the REAL server.mjs over stdio JSON-RPC against a local
// fixture page.
//   T1. A genuinely hung element lookup (renderer frozen by an
//       infinite-loop click handler) is cut by the resolveRef
//       watchdog (BOOM_BROWSER_RESOLVE_TIMEOUT_MS, 1500ms here)
//       with ACTION_TIMEOUT + next-step guidance — well before the
//       75s outer CALL_TIMEOUT.
//   T2. The Enter keystroke watchdog (BOOM_BROWSER_KEY_PRESS_
//       TIMEOUT_MS=1) fires on a type+submit: the fill is kept and
//       the result carries submit_error naming ACTION_TIMEOUT.
//   T3. The screenshot watchdog (BOOM_BROWSER_SCREENSHOT_TIMEOUT_
//       MS=1) fails a capture with ACTION_TIMEOUT.
//   T4. The batch `type` total deadline (BOOM_BROWSER_BATCH_TYPE_
//       TIMEOUT_MS=1) stops the batch after the first field and
//       returns the filled fields as a partial result.
//   T5. The dialog accept watchdog (BOOM_BROWSER_DIALOG_TIMEOUT_
//       MS=1) fails a dialog resolve with OP_TIMEOUT.
//   T6. The queue-wait deadline (Q4 F2): a call queued behind a
//       wedged call is dropped at dequeue with QUEUE_TIMEOUT —
//       never run — when it waited longer than
//       BOOM_BROWSER_QUEUE_WAIT_TIMEOUT_MS (1000ms here).
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or BOOM_CHROMIUM_PATH). If none can launch,
// the test SKIPS loudly instead of passing vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 30_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- fixture page ---------------------------------------------------------
// /slow delays its response 3s (a wedged navigation for the queue
// test); /marker counts hits so the test can prove a dropped call
// never ran.
let markerHits = 0;
const pageServer = http.createServer((req, res) => {
  if (req.url === "/slow") {
    setTimeout(() => {
      res.writeHead(200, { "content-type": "text/html" });
      res.end(`<!doctype html><title>slow</title><body>slow page</body>`);
    }, 3000);
    return;
  }
  if (req.url === "/marker") {
    markerHits += 1;
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>marker</title><body>marker page</body>`);
    return;
  }
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>watchdog fixture</title><body>
<button id="noop">Do nothing</button>
<button id="freeze" onclick="while(true){}">Freeze page</button>
<button id="alertbtn" onclick="alert('hello dialog')">Show dialog</button>
<label for="field">Name</label><input id="field" type="text" name="username" aria-label="Name">
<label for="field2">City</label><input id="field2" type="text" name="city" aria-label="City">
<label for="focusfield">FocusFreeze</label><input id="focusfield" type="text" name="focusfreeze" aria-label="FocusFreeze" onfocus="while(true){}">
</body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

function startSidecar(extraEnv) {
  const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-action-watchdog-test-"));
  const env = { ...process.env };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, { BOOM_HOME: boomHome, BOOM_BROWSER_SHUTDOWN_TIMEOUT_MS: "2000" }, extraEnv);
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
      entry.resolve(msg);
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
  async function stop() {
    try {
      child.kill("SIGKILL");
    } catch {}
  }
  return { rpc, stop };
}

function findRef(snap, labelPart) {
  const els = (snap && snap.elements) || [];
  const hit = els.find((e) => (e.label || "").includes(labelPart));
  return hit ? hit.ref : null;
}

// Snapshot inputs carry no label (their <label> elements are
// separate nodes), so inputs are found by position among text inputs.
function findInputRef(snap, index) {
  const els = (snap && snap.elements) || [];
  const inputs = els.filter((e) => e.tag === "input" && e.type === "text");
  return inputs[index] ? inputs[index].ref : null;
}

function skipNoChromium(res) {
  if (res && res.error && res.error.data && res.error.data.code === "CHROMIUM_NOT_FOUND") {
    console.log("\n==============================================================");
    console.log("SKIP: no Chromium could be launched in this environment,");
    console.log("so the action-watchdog integration test did NOT run. This is not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}

try {
  // --- Instance 1: real hang, resolve watchdog at 1500ms ---------------
  const s1 = startSidecar({ BOOM_BROWSER_RESOLVE_TIMEOUT_MS: "1500" });
  const warm = await s1.rpc("status", {});
  if (warm.error) fail(`warmup status should succeed, got: ${JSON.stringify(warm.error)}`);
  ok("sidecar 1 booted (warmup status answered)");

  const openRes = await s1.rpc("open", { bot_id: "wd1", url: `${base}/` });
  if (skipNoChromium(openRes)) {
    await s1.stop();
    pageServer.close();
    process.exit(0);
  }
  if (openRes.error) fail(`open fixture should succeed, got: ${JSON.stringify(openRes.error)}`);
  ok("fixture opened");
  // Drain the debounced state save `open` schedules (2s debounce):
  // on a frozen renderer a save's storageState() hangs the full
  // 15s OP_TIMEOUT on the shared queue, which would pollute the
  // timing assertion below with queue wait that is not the
  // watchdog's doing (pre-existing save behaviour, not F1).
  await sleep(3500);

  const snapRes = await s1.rpc("snapshot", { bot_id: "wd1" });
  if (snapRes.error) fail(`snapshot should succeed, got: ${JSON.stringify(snapRes.error)}`);
  const freezeRef = findRef(snapRes.result, "Freeze page");
  const noopRef = findRef(snapRes.result, "Do nothing");
  if (!freezeRef || !noopRef) fail(`fixture refs not found in snapshot: ${JSON.stringify(snapRes.result).slice(0, 400)}`);
  ok(`fixture refs resolved (freeze=${freezeRef}, noop=${noopRef})`);

  // T1: freeze the renderer, then a lookup must be cut at ~1.5s.
  const freezeRes = await s1.rpc("click", { bot_id: "wd1", ref: freezeRef });
  if (freezeRes.error) {
    // The click itself may already have failed if Playwright waited
    // on the wedged handler — either way the renderer should now
    // be frozen; the lookup below is the real assertion.
    console.log(`note - freeze click itself errored (acceptable): ${JSON.stringify(freezeRes.error).slice(0, 160)}`);
  } else {
    ok("freeze click dispatched (renderer now wedged)");
  }
  const started = Date.now();
  const noopRes = await s1.rpc("click", { bot_id: "wd1", ref: noopRef });
  const elapsed = Date.now() - started;
  if (!noopRes.error) fail(`click on a frozen page should have errored, got result`);
  if (!noopRes.error.data || noopRes.error.data.code !== "ACTION_TIMEOUT") {
    fail(`frozen lookup should fail with ACTION_TIMEOUT, got: ${JSON.stringify(noopRes.error)}`);
  }
  if (!noopRes.error.message.startsWith("ACTION_TIMEOUT:")) {
    fail(`ACTION_TIMEOUT message must lead with its code word, got: ${noopRes.error.message}`);
  }
  if (!/fresh browser_snapshot/.test(noopRes.error.message)) {
    fail(`ACTION_TIMEOUT must carry next-step guidance, got: ${noopRes.error.message}`);
  }
  if (elapsed < 1000 || elapsed > 10_000) {
    fail(`resolve watchdog should cut at ~1500ms, took ${elapsed}ms`);
  }
  ok(`frozen lookup cut with ACTION_TIMEOUT + guidance in ${elapsed}ms`);
  await s1.stop();

  // --- Instance 2: 1ms overrides for press/screenshot/batch/dialog ---
  const s2 = startSidecar({
    BOOM_BROWSER_KEY_PRESS_TIMEOUT_MS: "1",
    BOOM_BROWSER_SCREENSHOT_TIMEOUT_MS: "1",
    BOOM_BROWSER_BATCH_TYPE_TIMEOUT_MS: "1",
    BOOM_BROWSER_DIALOG_TIMEOUT_MS: "1",
  });
  const warm2 = await s2.rpc("status", {});
  if (warm2.error) fail(`warmup status (sidecar 2) should succeed, got: ${JSON.stringify(warm2.error)}`);
  const open2 = await s2.rpc("open", { bot_id: "wd2", url: `${base}/` });
  if (open2.error) fail(`open fixture (sidecar 2) should succeed, got: ${JSON.stringify(open2.error)}`);
  const snap2 = await s2.rpc("snapshot", { bot_id: "wd2" });
  if (snap2.error) fail(`snapshot (sidecar 2) should succeed, got: ${JSON.stringify(snap2.error)}`);
  const fieldRef = findInputRef(snap2.result, 0);
  const field2Ref = findInputRef(snap2.result, 1);
  const alertRef = findRef(snap2.result, "Show dialog");
  if (!fieldRef || !field2Ref || !alertRef) fail(`fixture refs not found (sidecar 2): ${JSON.stringify(snap2.result).slice(0, 400)}`);

  // T2: type+submit — the fill lands, the 1ms keystroke watchdog
  // fires, and the result keeps the fill (submit_error, no throw).
  const typeRes = await s2.rpc("type", { bot_id: "wd2", ref: fieldRef, text: "hello", submit: true });
  if (typeRes.error) fail(`type+submit should return a partial result, not throw: ${JSON.stringify(typeRes.error)}`);
  if (!typeRes.result.submit_error || !/ACTION_TIMEOUT/.test(typeRes.result.submit_error)) {
    fail(`type+submit should carry submit_error naming ACTION_TIMEOUT, got: ${JSON.stringify(typeRes.result).slice(0, 400)}`);
  }
  const filled = (typeRes.result.elements || []).find((e) => e.ref === fieldRef);
  if (!filled || filled.value !== "hello") {
    fail(`the fill must survive a submit timeout (value "hello"), got: ${JSON.stringify(filled)}`);
  }
  ok("keystroke watchdog fired; fill kept with submit_error ACTION_TIMEOUT");

  // T3: screenshot watchdog.
  const shotRes = await s2.rpc("screenshot", { bot_id: "wd2" });
  if (!shotRes.error || shotRes.error.data?.code !== "ACTION_TIMEOUT") {
    fail(`screenshot should fail with ACTION_TIMEOUT, got: ${JSON.stringify(shotRes).slice(0, 300)}`);
  }
  ok("screenshot watchdog fired with ACTION_TIMEOUT");

  // T4: batch deadline — first field fills, rest are skipped, and
  // the partial result (not a thrown error) comes back.
  const batchRes = await s2.rpc("type", {
    bot_id: "wd2",
    fields: [
      { ref: fieldRef, text: "batch-one" },
      { ref: field2Ref, text: "batch-two" },
    ],
  });
  if (batchRes.error) fail(`batch type should return a partial result, not throw: ${JSON.stringify(batchRes.error)}`);
  if (!batchRes.result.partial) {
    fail(`batch past its deadline must return partial:true, got: ${JSON.stringify(batchRes.result).slice(0, 400)}`);
  }
  const first = (batchRes.result.fields || []).find((f) => f.ref === fieldRef);
  if (!first || first.ok !== true) {
    fail(`first batch field must be filled before the deadline cut, got: ${JSON.stringify(batchRes.result.fields)}`);
  }
  const skipped = (batchRes.result.fields || []).find((f) => f.skipped);
  if (!skipped || !skipped.skipped.includes(field2Ref)) {
    fail(`second batch field must be reported skipped, got: ${JSON.stringify(batchRes.result.fields)}`);
  }
  ok("batch deadline returned a partial result (field 1 filled, field 2 skipped)");

  // T5: dialog accept watchdog.
  const clickAlert = await s2.rpc("click", { bot_id: "wd2", ref: alertRef });
  if (clickAlert.error) fail(`click opening a dialog should return a stub, got: ${JSON.stringify(clickAlert.error)}`);
  if (!clickAlert.result.dialog_pending) {
    fail(`click should report dialog_pending, got: ${JSON.stringify(clickAlert.result).slice(0, 300)}`);
  }
  const dlgRes = await s2.rpc("dialog", { bot_id: "wd2", accept: true });
  if (!dlgRes.error || !/OP_TIMEOUT/.test(dlgRes.error.message || "")) {
    fail(`dialog accept should fail with OP_TIMEOUT, got: ${JSON.stringify(dlgRes).slice(0, 300)}`);
  }
  ok("dialog accept watchdog fired with OP_TIMEOUT");
  await s2.stop();

  // --- Instance 2b: fill timeout routes through actionError (Q4 F3a)
  // A fill whose focus handler freezes the renderer: resolveRef
  // succeeds (the page is alive at lookup time), then fill() hangs
  // on its 10s Playwright timeout. Before F3a this surfaced as a
  // bare INTERNAL "type failed: ..."; now it must be ACTION_TIMEOUT
  // with next-step guidance. (Fresh bot: the freeze wedges its page.)
  const s2b = startSidecar({});
  const warm2b = await s2b.rpc("status", {});
  if (warm2b.error) fail(`warmup status (sidecar 2b) should succeed, got: ${JSON.stringify(warm2b.error)}`);
  const open2b = await s2b.rpc("open", { bot_id: "wd2b", url: `${base}/` });
  if (open2b.error) fail(`open fixture (sidecar 2b) should succeed, got: ${JSON.stringify(open2b.error)}`);
  const snap2b = await s2b.rpc("snapshot", { bot_id: "wd2b" });
  if (snap2b.error) fail(`snapshot (sidecar 2b) should succeed, got: ${JSON.stringify(snap2b.error)}`);
  const focusRef = findInputRef(snap2b.result, 2);
  if (!focusRef) fail(`FocusFreeze input not found: ${JSON.stringify(snap2b.result).slice(0, 400)}`);
  const fillStarted = Date.now();
  const fillRes = await s2b.rpc("type", { bot_id: "wd2b", ref: focusRef, text: "x" });
  const fillElapsed = Date.now() - fillStarted;
  if (!fillRes.error || fillRes.error.data?.code !== "ACTION_TIMEOUT") {
    fail(`frozen fill should fail with ACTION_TIMEOUT (not INTERNAL), got: ${JSON.stringify(fillRes).slice(0, 300)}`);
  }
  if (!/fresh snapshot/.test(fillRes.error.message || "")) {
    fail(`fill ACTION_TIMEOUT must carry next-step guidance, got: ${fillRes.error.message}`);
  }
  if (fillElapsed < 9000 || fillElapsed > 20_000) {
    fail(`fill timeout should fire at ~10s (Playwright fill timeout), took ${fillElapsed}ms`);
  }
  ok(`frozen fill surfaced as ACTION_TIMEOUT + guidance in ${fillElapsed}ms`);
  await s2b.stop();

  // --- Instance 3: queue-wait deadline (T6) ---------------------------
  // A 3s CALL_TIMEOUT wedges the queue; the call behind it waits
  // ~3s, past the 1000ms queue-wait deadline, so it must be
  // dropped at dequeue with QUEUE_TIMEOUT — and the marker page
  // must show zero hits, proving it never ran.
  const s3 = startSidecar({
    BOOM_BROWSER_CALL_TIMEOUT_MS: "3000",
    BOOM_BROWSER_QUEUE_WAIT_TIMEOUT_MS: "1000",
  });
  const warm3 = await s3.rpc("status", {});
  if (warm3.error) fail(`warmup status (sidecar 3) should succeed, got: ${JSON.stringify(warm3.error)}`);
  const slowP = s3.rpc("open", { bot_id: "wd3", url: `${base}/slow` });
  const queuedP = s3.rpc("open", { bot_id: "wd3", url: `${base}/marker` });
  const slowRes = await slowP;
  if (!slowRes.error || slowRes.error.data?.code !== "CALL_TIMEOUT") {
    fail(`slow open should fail with CALL_TIMEOUT, got: ${JSON.stringify(slowRes).slice(0, 300)}`);
  }
  ok("wedged open failed with CALL_TIMEOUT as expected");
  const queuedRes = await queuedP;
  if (!queuedRes.error || queuedRes.error.data?.code !== "QUEUE_TIMEOUT") {
    fail(`queued call should fail with QUEUE_TIMEOUT, got: ${JSON.stringify(queuedRes).slice(0, 300)}`);
  }
  if (!/did not execute/.test(queuedRes.error.message || "")) {
    fail(`QUEUE_TIMEOUT must say the action did not execute, got: ${queuedRes.error.message}`);
  }
  if (markerHits !== 0) {
    fail(`dropped call must never run (marker hits should be 0, got ${markerHits})`);
  }
  ok("queued call dropped with QUEUE_TIMEOUT before running (marker hits 0)");
  const status3 = await s3.rpc("status", {});
  if (status3.error) fail(`status after queue drop should succeed, got: ${JSON.stringify(status3.error)}`);
  ok("queue unblocked after the drop");
  await s3.stop();

  pageServer.close();
  console.log("\naction-watchdog: all checks passed");
} catch (e) {
  console.error(`\nFAIL (unexpected throw): ${e && e.stack ? e.stack : e}`);
  process.exit(1);
}
