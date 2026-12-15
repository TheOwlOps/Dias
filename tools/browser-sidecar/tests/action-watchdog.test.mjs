#!/usr/bin/env node
// Integration test for the Q4 per-action watchdogs (A-GAP-1/3/7/8):
// drives the REAL server.mjs over stdio JSON-RPC against a local
// fixture page.
//   T1. A genuinely hung element lookup (renderer frozen by an
//       infinite-loop click handler) is cut by the resolveRef
//       watchdog (DIAS_BROWSER_RESOLVE_TIMEOUT_MS, 1500ms here)
//       with ACTION_TIMEOUT + next-step guidance — well before the
//       75s outer CALL_TIMEOUT.
//   T2. The Enter keystroke watchdog (DIAS_BROWSER_KEY_PRESS_
//       TIMEOUT_MS=1) fires on a type+submit: the fill is kept and
//       the result carries submit_error naming ACTION_TIMEOUT.
//   T3. The screenshot watchdog (DIAS_BROWSER_SCREENSHOT_TIMEOUT_
//       MS=1) fails a capture with ACTION_TIMEOUT.
//   T4. The batch `type` total deadline (DIAS_BROWSER_BATCH_TYPE_
//       TIMEOUT_MS=1) stops the batch after the first field and
//       returns the filled fields as a partial result.
//   T5. The dialog accept watchdog (DIAS_BROWSER_DIALOG_TIMEOUT_
//       MS=1) fails a dialog resolve with OP_TIMEOUT.
//   T6. The queue-wait deadline (Q4 F2): a call queued behind a
//       wedged call is dropped at dequeue with QUEUE_TIMEOUT —
//       never run — when it waited longer than
//       DIAS_BROWSER_QUEUE_WAIT_TIMEOUT_MS (1000ms here).
//   T8. The no-change ladder (Q4 F4): clicking the no-op button
//       1x notes nothing_changed, 2x escalates the note, 3x is
//       refused with REPEATED_NO_CHANGE — and an interleaved
//       snapshot does NOT clear the streak (audit scenario 4).
//   T9. The same-error ladder (Q4 F4): clicking an unknown ref
//       1x fails BAD_REF, 2x escalates the message, 3x is refused
//       with REPEATED_SAME_ERROR; a fresh snapshot clears the
//       error streak, and the element works again after a real
//       remove/restore.
//   T10. Re-opening the same URL (Q4 F4 / B-G2): 1x notes
//       "already on this page", 2x escalates, 3x is refused with
//       REPEATED_NO_CHANGE.
//   T11. Waiting for the same unmet condition (Q4 F4 / B-G2): 1x
//       found:false, 2x escalates the note, 3x is refused with
//       REPEATED_NO_CHANGE.
//   T12. The same dialog reappearing (Q4 F4 / B-G2): the 2nd
//       consecutive alert stub carries repeat_note.
//   T13. A strict-state-only change (Q4 F4 / B-G7): clicking the
//       checkbox reports change.state_changed, not an empty {}.
//   F5. Correlation ids (Q4 F5 / C-G5): every queued-path result
//       echoes correlation_id (asserted in openFixture4), timeout
//       and queue-timeout errors carry it in data + message
//       (asserted in T6), and status recycles names the wedged
//       call's id + bot (asserted after T6).
//   T14. Scroll (Q4 follow-up, A-GAP-11): a long page scrolls for
//       real — the default step moves one viewport, an explicit
//       amount moves further and lazy below-fold content loads,
//       bottom/top land at the extremes, up moves back by the
//       requested amount; the result carries scroll metrics.
//   T15. The scroll no-change ladder: at the bottom, a scroll that
//       cannot move reports nothing_changed, a 2nd escalates, a
//       3rd is refused REPEATED_NO_CHANGE — an interleaved snapshot
//       does NOT clear the streak.
//   T16. Timeout retry (Q4 follow-up, A-GAP-5): a snapshot whose
//       renderer freezes for a bounded time (longer than one
//       attempt's deadline, shorter than two) succeeds on the
//       retry with retry_note and the SAME correlation id; a
//       permanently frozen snapshot fails with the timeout after
//       exactly 2 attempts (~2x the deadline); a frozen CLICK is
//       never retried (single dispatch, ~1x the deadline).
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or DIAS_CHROMIUM_PATH). If none can launch,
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
let clickHits = 0;
const pageServer = http.createServer((req, res) => {
  if (req.url.startsWith("/click-hit")) {
    clickHits += 1;
    res.writeHead(204);
    res.end();
    return;
  }
  if (req.url === "/long") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>long page</title><body>
<p>TOP-MARKER</p>
<div style="height:4200px"></div>
<div id="lazy"><p>placeholder</p></div>
<div style="height:200px"></div>
<script>
const io = new IntersectionObserver((es) => {
  for (const e of es) {
    if (e.isIntersecting) {
      document.getElementById("lazy").innerHTML =
        "<p>BELOW-FOLD-MARKER lazy content</p><button id='belowbtn'>Below fold action</button>";
      io.disconnect();
    }
  }
});
io.observe(document.getElementById("lazy"));
</script>
</body>`);
    return;
  }
  if (req.url === "/freeze-once") {
    // Arms a ONE-SHOT bounded renderer freeze: clicking the button
    // sets __freezeAt 4s ahead; the body.innerText getter (which
    // the snapshot collector reads) busy-loops 2200ms the first
    // time it is read after that moment, then disarms. The click's
    // own trailing snapshot reads innerText BEFORE __freezeAt, so
    // only the snapshot under test (sent after a sleep) freezes.
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>freeze once</title><body>
<button id="arm" onclick="window.__freezeAt=Date.now()+4000; window.__freezeDur=2200; window.__freezeArmed=true">Arm freeze once</button>
<p>freeze-once fixture body text</p>
<script>
(function () {
  const desc = Object.getOwnPropertyDescriptor(HTMLElement.prototype, "innerText");
  Object.defineProperty(document.body, "innerText", {
    configurable: true,
    get() {
      if (window.__freezeArmed && Date.now() >= window.__freezeAt) {
        window.__freezeArmed = false;
        const end = Date.now() + (window.__freezeDur || 2000);
        while (Date.now() < end) {}
      }
      return desc.get.call(this);
    },
    set(v) { desc.set.call(this, v); },
  });
})();
</script>
</body>`);
    return;
  }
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
<button id="freezecount" onclick="try{const x=new XMLHttpRequest();x.open('GET','/click-hit',false);x.send();}catch(e){} while(true){}">Freeze counted</button>
<button id="alertbtn" onclick="alert('hello dialog')">Show dialog</button>
<label for="field">Name</label><input id="field" type="text" name="username" aria-label="Name">
<label for="field2">City</label><input id="field2" type="text" name="city" aria-label="City">
<label for="focusfield">FocusFreeze</label><input id="focusfield" type="text" name="focusfreeze" aria-label="FocusFreeze" onfocus="while(true){}">
<label><input id="agree" type="checkbox" name="agree" aria-label="I agree"> I agree</label>
<span id="targetRow"><button id="goneBtn">Target button</button></span>
<button id="removeBtn" onclick="document.getElementById('goneBtn').remove()">Remove target</button>
<button id="restoreBtn" onclick="const b=document.createElement('button'); b.id='goneBtn'; b.textContent='Target button'; document.getElementById('targetRow').appendChild(b)">Restore target</button>
</body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

function startSidecar(extraEnv) {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-action-watchdog-test-"));
  const env = { ...process.env };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, { DIAS_HOME: diasHome, DIAS_BROWSER_SHUTDOWN_TIMEOUT_MS: "2000" }, extraEnv);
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
  const s1 = startSidecar({ DIAS_BROWSER_RESOLVE_TIMEOUT_MS: "1500" });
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
    DIAS_BROWSER_KEY_PRESS_TIMEOUT_MS: "1",
    DIAS_BROWSER_SCREENSHOT_TIMEOUT_MS: "1",
    DIAS_BROWSER_BATCH_TYPE_TIMEOUT_MS: "1",
    DIAS_BROWSER_DIALOG_TIMEOUT_MS: "1",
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
    DIAS_BROWSER_CALL_TIMEOUT_MS: "3000",
    DIAS_BROWSER_QUEUE_WAIT_TIMEOUT_MS: "1000",
  });
  const warm3 = await s3.rpc("status", {});
  if (warm3.error) fail(`warmup status (sidecar 3) should succeed, got: ${JSON.stringify(warm3.error)}`);
  const slowP = s3.rpc("open", { bot_id: "wd3", url: `${base}/slow` });
  const queuedP = s3.rpc("open", { bot_id: "wd3", url: `${base}/marker` });
  const slowRes = await slowP;
  if (!slowRes.error || slowRes.error.data?.code !== "CALL_TIMEOUT") {
    fail(`slow open should fail with CALL_TIMEOUT, got: ${JSON.stringify(slowRes).slice(0, 300)}`);
  }
  // Q4 F5 (C-G5): the timeout error carries the correlation id in
  // its data — and in the message, via the withDeadline label —
  // so the digest and the recycle trace join on one id. The rpc
  // ids in this block are deterministic: warmup status = 1, the
  // slow open = 2, the queued open = 3.
  if (slowRes.error.data?.correlation_id !== "browser-rpc-2") {
    fail(`CALL_TIMEOUT error data should carry correlation_id browser-rpc-2, got: ${JSON.stringify(slowRes.error.data)}`);
  }
  if (!/correlation_id=browser-rpc-2/.test(slowRes.error.message || "")) {
    fail(`CALL_TIMEOUT message should name its correlation id, got: ${slowRes.error.message}`);
  }
  ok("wedged open failed with CALL_TIMEOUT as expected");
  const queuedRes = await queuedP;
  if (!queuedRes.error || queuedRes.error.data?.code !== "QUEUE_TIMEOUT") {
    fail(`queued call should fail with QUEUE_TIMEOUT, got: ${JSON.stringify(queuedRes).slice(0, 300)}`);
  }
  if (queuedRes.error.data?.correlation_id !== "browser-rpc-3") {
    fail(`QUEUE_TIMEOUT error data should carry correlation_id browser-rpc-3, got: ${JSON.stringify(queuedRes.error.data)}`);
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
  // Q4 F5 (C-G5): status joins the timeout trace to the recycle
  // trace — the wedge teardown recorded this call's id and bot.
  const recycles3 = status3.result && status3.result.recycles;
  if (!recycles3 || recycles3.last_wedged_correlation_id !== "browser-rpc-2") {
    fail(`status recycles should name the wedged call browser-rpc-2, got: ${JSON.stringify(recycles3)}`);
  }
  if (recycles3.last_wedged_bot_id !== "wd3" || typeof recycles3.last_wedged_at_ms !== "number") {
    fail(`status recycles should name the wedged bot + time, got: ${JSON.stringify(recycles3)}`);
  }
  ok("status recycles joins the timeout to its teardown via browser-rpc-2 / wd3");
  await s3.stop();

  // --- Instance 4: the action-layer repeat ladder (Q4 F4) ---------
  // One sidecar, fresh bot per test — the tracker is per-bot, so a
  // fresh bot starts with a clean streak. Refs are re-issued on
  // every snapshot, so each click re-resolves its ref from the
  // latest snapshot; the ladder keys on the stable fingerprint,
  // not on the ref string (B-G5).
  const s4 = startSidecar({});
  const warm4 = await s4.rpc("status", {});
  if (warm4.error) fail(`warmup status (sidecar 4) should succeed, got: ${JSON.stringify(warm4.error)}`);
  async function openFixture4(botId) {
    const openRes = await s4.rpc("open", { bot_id: botId, url: `${base}/` });
    if (openRes.error) fail(`open fixture (${botId}) should succeed, got: ${JSON.stringify(openRes.error)}`);
    // Q4 F5 (C-G5): OK results echo the correlation id, so the
    // digest can join the action to its trace.
    if (typeof openRes.result.correlation_id !== "string" || !openRes.result.correlation_id.startsWith("browser-rpc-")) {
      fail(`open result should echo a correlation_id, got: ${JSON.stringify(openRes.result).slice(0, 200)}`);
    }
    const snapRes = await s4.rpc("snapshot", { bot_id: botId });
    if (snapRes.error) fail(`snapshot (${botId}) should succeed, got: ${JSON.stringify(snapRes.error)}`);
    if (typeof snapRes.result.correlation_id !== "string" || !snapRes.result.correlation_id.startsWith("browser-rpc-")) {
      fail(`snapshot result should echo a correlation_id, got: ${JSON.stringify(snapRes.result).slice(0, 200)}`);
    }
    return snapRes.result;
  }

  // T8: no-change ladder + snapshot interleave does not clear it.
  {
    const botId = "wd4a";
    let snap = await openFixture4(botId);
    let noopRef = findRef(snap, "Do nothing");
    if (!noopRef) fail("noop ref not found (T8)");
    const c1 = await s4.rpc("click", { bot_id: botId, ref: noopRef });
    if (c1.error) fail(`1st noop click should succeed, got: ${JSON.stringify(c1.error)}`);
    if (!c1.result.change || c1.result.change.nothing_changed !== true) {
      fail(`1st noop click should report nothing_changed, got: ${JSON.stringify(c1.result.change)}`);
    }
    noopRef = findRef(c1.result, "Do nothing");
    const snapMid = await s4.rpc("snapshot", { bot_id: botId });
    if (snapMid.error) fail(`interleaved snapshot should succeed, got: ${JSON.stringify(snapMid.error)}`);
    noopRef = findRef(snapMid.result, "Do nothing");
    const c2 = await s4.rpc("click", { bot_id: botId, ref: noopRef });
    if (c2.error) fail(`2nd noop click should succeed, got: ${JSON.stringify(c2.error)}`);
    if (!/2 times in a row/.test(c2.result.change?.note || "")) {
      fail(`2nd noop click should escalate the note, got: ${JSON.stringify(c2.result.change)}`);
    }
    noopRef = findRef(c2.result, "Do nothing");
    await s4.rpc("snapshot", { bot_id: botId });
    const c3 = await s4.rpc("click", { bot_id: botId, ref: noopRef });
    if (!c3.error || c3.error.data?.code !== "REPEATED_NO_CHANGE") {
      fail(`3rd noop click should be refused with REPEATED_NO_CHANGE, got: ${JSON.stringify(c3).slice(0, 300)}`);
    }
    if (!/different element/.test(c3.error.message || "")) {
      fail(`REPEATED_NO_CHANGE must tell the model to change element/approach, got: ${c3.error.message}`);
    }
    ok("no-change ladder: note, escalated note, REPEATED_NO_CHANGE refusal (snapshot interleave did not clear it)");
    // A changed outcome breaks the streak: toggle the checkbox,
    // then the noop click works again as a fresh 1st time.
    const chkSnap = await s4.rpc("snapshot", { bot_id: botId });
    const chkRef = findRef(chkSnap.result, "I agree");
    if (!chkRef) fail("checkbox ref not found (T8 reset)");
    const chkRes = await s4.rpc("click", { bot_id: botId, ref: chkRef });
    if (chkRes.error) fail(`checkbox click should succeed, got: ${JSON.stringify(chkRes.error)}`);
    if (chkRes.result.change?.nothing_changed) {
      fail(`checkbox click must change state, got: ${JSON.stringify(chkRes.result.change)}`);
    }
    const snapAfter = await s4.rpc("snapshot", { bot_id: botId });
    noopRef = findRef(snapAfter.result, "Do nothing");
    const c4 = await s4.rpc("click", { bot_id: botId, ref: noopRef });
    if (c4.error) fail(`noop click after a changed outcome should succeed, got: ${JSON.stringify(c4.error)}`);
    if (!c4.result.change?.nothing_changed || /2 times in a row/.test(c4.result.change?.note || "")) {
      fail(`noop click after reset must be a fresh 1st time, got: ${JSON.stringify(c4.result.change)}`);
    }
    ok("changed outcome resets the no-change streak");
  }

  // T9: same-error ladder + snapshot clears the error streak.
  {
    const botId = "wd4b";
    await openFixture4(botId);
    const e1 = await s4.rpc("click", { bot_id: botId, ref: "e999" });
    if (!e1.error || e1.error.data?.code !== "BAD_REF") {
      fail(`1st unknown-ref click should fail BAD_REF, got: ${JSON.stringify(e1).slice(0, 300)}`);
    }
    const e2 = await s4.rpc("click", { bot_id: botId, ref: "e999" });
    if (!e2.error || e2.error.data?.code !== "BAD_REF") {
      fail(`2nd unknown-ref click should fail BAD_REF, got: ${JSON.stringify(e2).slice(0, 300)}`);
    }
    if (!/failed the same way 2 times in a row/.test(e2.error.message || "")) {
      fail(`2nd identical error should escalate the message, got: ${e2.error.message}`);
    }
    const e3 = await s4.rpc("click", { bot_id: botId, ref: "e999" });
    if (!e3.error || e3.error.data?.code !== "REPEATED_SAME_ERROR") {
      fail(`3rd unknown-ref click should be refused with REPEATED_SAME_ERROR, got: ${JSON.stringify(e3).slice(0, 300)}`);
    }
    ok("same-error ladder: BAD_REF, escalated BAD_REF, REPEATED_SAME_ERROR refusal");
    // A fresh snapshot clears an ERROR streak (stale perception
    // may be back after a re-render): the next click fails again
    // as a fresh 1st time, not a refusal.
    await s4.rpc("snapshot", { bot_id: botId });
    const e4 = await s4.rpc("click", { bot_id: botId, ref: "e999" });
    if (!e4.error || e4.error.data?.code !== "BAD_REF" || /2 times in a row/.test(e4.error.message || "")) {
      fail(`click after a fresh snapshot must be a fresh BAD_REF (no escalation), got: ${JSON.stringify(e4).slice(0, 300)}`);
    }
    ok("fresh snapshot clears the error streak");
    // Real recovery: remove the target, restore it, click it with
    // its fresh ref — the tracker must not poison the element.
    const snapR = await s4.rpc("snapshot", { bot_id: botId });
    const removeRef = findRef(snapR.result, "Remove target");
    const restoreRef = findRef(snapR.result, "Restore target");
    if (!removeRef || !restoreRef) fail("remove/restore refs not found (T9)");
    const rm = await s4.rpc("click", { bot_id: botId, ref: removeRef });
    if (rm.error) fail(`remove click should succeed, got: ${JSON.stringify(rm.error)}`);
    // Refs are re-issued on every snapshot, so the restore ref
    // from before the removal is stale — resolve it fresh.
    const restoreRef2 = findRef(rm.result, "Restore target");
    if (!restoreRef2) fail("restore ref not found after removal (T9)");
    const rs = await s4.rpc("click", { bot_id: botId, ref: restoreRef2 });
    if (rs.error) fail(`restore click should succeed, got: ${JSON.stringify(rs.error)}`);
    const snapT = await s4.rpc("snapshot", { bot_id: botId });
    const targetRef = findRef(snapT.result, "Target button");
    if (!targetRef) fail("restored target ref not found (T9)");
    const tg = await s4.rpc("click", { bot_id: botId, ref: targetRef });
    if (tg.error) fail(`restored target click should succeed, got: ${JSON.stringify(tg.error)}`);
    ok("element works again after a real remove/restore");
  }

  // T10: re-opening the same URL.
  {
    const botId = "wd4c";
    await openFixture4(botId);
    const o1 = await s4.rpc("open", { bot_id: botId, url: `${base}/` });
    if (o1.error) fail(`1st re-open should succeed, got: ${JSON.stringify(o1.error)}`);
    if (!o1.result.change || o1.result.change.same_url !== true || o1.result.change.nothing_changed !== true) {
      fail(`1st re-open should report same_url + nothing_changed, got: ${JSON.stringify(o1.result.change)}`);
    }
    if (!/already on this page/.test(o1.result.change.note || "")) {
      fail(`1st re-open should note "already on this page", got: ${o1.result.change.note}`);
    }
    const o2 = await s4.rpc("open", { bot_id: botId, url: `${base}/` });
    if (o2.error) fail(`2nd re-open should succeed, got: ${JSON.stringify(o2.error)}`);
    if (!/2 times in a row/.test(o2.result.change?.note || "")) {
      fail(`2nd re-open should escalate the note, got: ${JSON.stringify(o2.result.change)}`);
    }
    const o3 = await s4.rpc("open", { bot_id: botId, url: `${base}/` });
    if (!o3.error || o3.error.data?.code !== "REPEATED_NO_CHANGE") {
      fail(`3rd re-open should be refused with REPEATED_NO_CHANGE, got: ${JSON.stringify(o3).slice(0, 300)}`);
    }
    ok("re-open ladder: same_url note, escalated note, REPEATED_NO_CHANGE refusal");
  }

  // T11: waiting for the same unmet condition.
  {
    const botId = "wd4d";
    await openFixture4(botId);
    const cond = { text: "zzz-never-appears", timeout_ms: 500 };
    const w1 = await s4.rpc("wait", { bot_id: botId, ...cond });
    if (w1.error) fail(`1st wait should succeed, got: ${JSON.stringify(w1.error)}`);
    if (w1.result.wait?.found !== false) {
      fail(`1st wait should report found:false, got: ${JSON.stringify(w1.result.wait)}`);
    }
    const w2 = await s4.rpc("wait", { bot_id: botId, ...cond });
    if (w2.error) fail(`2nd wait should succeed, got: ${JSON.stringify(w2.error)}`);
    if (!/waited for this condition 2 times in a row/.test(w2.result.change?.note || "")) {
      fail(`2nd wait should escalate the note, got: ${JSON.stringify(w2.result.change)}`);
    }
    const w3 = await s4.rpc("wait", { bot_id: botId, ...cond });
    if (!w3.error || w3.error.data?.code !== "REPEATED_NO_CHANGE") {
      fail(`3rd wait should be refused with REPEATED_NO_CHANGE, got: ${JSON.stringify(w3).slice(0, 300)}`);
    }
    ok("wait ladder: found:false, escalated note, REPEATED_NO_CHANGE refusal");
  }

  // T12: the same dialog reappearing.
  {
    const botId = "wd4e";
    let snap = await openFixture4(botId);
    let alertRef = findRef(snap, "Show dialog");
    if (!alertRef) fail("alert ref not found (T12)");
    const d1 = await s4.rpc("click", { bot_id: botId, ref: alertRef });
    if (d1.error) fail(`1st alert click should return a stub, got: ${JSON.stringify(d1.error)}`);
    if (!d1.result.dialog_pending) fail(`1st alert click should report dialog_pending, got: ${JSON.stringify(d1.result).slice(0, 300)}`);
    if (d1.result.repeat_note) fail(`1st dialog must not carry repeat_note, got: ${d1.result.repeat_note}`);
    const a1 = await s4.rpc("dialog", { bot_id: botId, accept: true });
    if (a1.error) fail(`1st dialog accept should succeed, got: ${JSON.stringify(a1.error)}`);
    snap = await s4.rpc("snapshot", { bot_id: botId });
    alertRef = findRef(snap.result, "Show dialog");
    const d2 = await s4.rpc("click", { bot_id: botId, ref: alertRef });
    if (d2.error) fail(`2nd alert click should return a stub, got: ${JSON.stringify(d2.error)}`);
    if (!/2 times in a row/.test(d2.result.repeat_note || "")) {
      fail(`2nd consecutive dialog stub should carry repeat_note, got: ${JSON.stringify(d2.result).slice(0, 300)}`);
    }
    const a2 = await s4.rpc("dialog", { bot_id: botId, accept: true });
    if (a2.error) fail(`2nd dialog accept should succeed, got: ${JSON.stringify(a2.error)}`);
    ok("dialog repeat: 2nd consecutive alert stub carries repeat_note");
  }

  // T13: strict-state-only change (B-G7).
  {
    const botId = "wd4f";
    const snap = await openFixture4(botId);
    const chkRef = findRef(snap, "I agree");
    if (!chkRef) fail("checkbox ref not found (T13)");
    const res = await s4.rpc("click", { bot_id: botId, ref: chkRef });
    if (res.error) fail(`checkbox click should succeed, got: ${JSON.stringify(res.error)}`);
    if (!res.result.change || res.result.change.state_changed !== true) {
      fail(`checkbox click should report change.state_changed, got: ${JSON.stringify(res.result.change)}`);
    }
    if (res.result.change.nothing_changed) {
      fail(`checkbox click must not report nothing_changed, got: ${JSON.stringify(res.result.change)}`);
    }
    ok("checkbox click reports change.state_changed (not an empty {})");
  }
  await s4.stop();

  // --- Instance 5: scroll (Q4 follow-up, A-GAP-11) -----------------
  const s5 = startSidecar({});
  const warm5 = await s5.rpc("status", {});
  if (warm5.error) fail(`warmup status (sidecar 5) should succeed, got: ${JSON.stringify(warm5.error)}`);

  // T14: real scrolling on a long page with lazy below-fold content.
  {
    const botId = "wd5a";
    const openRes = await s5.rpc("open", { bot_id: botId, url: `${base}/long` });
    if (openRes.error) fail(`open /long should succeed, got: ${JSON.stringify(openRes.error)}`);
    if (/BELOW-FOLD-MARKER/.test(openRes.result.text || "")) {
      fail("lazy below-fold content must NOT be loaded before any scrolling");
    }
    // Default amount: one viewport.
    const sc1 = await s5.rpc("scroll", { bot_id: botId, direction: "down" });
    if (sc1.error) fail(`scroll down (default) should succeed, got: ${JSON.stringify(sc1.error)}`);
    if (!sc1.result.scroll || sc1.result.scroll.before_y !== 0 || sc1.result.scroll.after_y < 800) {
      fail(`default scroll should move ~one viewport from 0, got: ${JSON.stringify(sc1.result.scroll)}`);
    }
    if (sc1.result.change?.nothing_changed) {
      fail(`a scroll that moved must not report nothing_changed, got: ${JSON.stringify(sc1.result.change)}`);
    }
    if (/BELOW-FOLD-MARKER/.test(sc1.result.text || "")) {
      fail("lazy content 4200px down must still be unloaded after one viewport of scrolling");
    }
    ok(`scroll down (default) moved the viewport: ${JSON.stringify(sc1.result.scroll)}`);
    // Explicit amount: far enough to reach the lazy block, which
    // must now actually load (IntersectionObserver fired).
    const sc2 = await s5.rpc("scroll", { bot_id: botId, direction: "down", amount: 4000 });
    if (sc2.error) fail(`scroll down (amount) should succeed, got: ${JSON.stringify(sc2.error)}`);
    if (!(sc2.result.scroll.after_y > sc2.result.scroll.before_y)) {
      fail(`amount scroll should move further down, got: ${JSON.stringify(sc2.result.scroll)}`);
    }
    if (!/BELOW-FOLD-MARKER/.test(sc2.result.text || "")) {
      fail(`snapshot after scrolling to the lazy block should contain BELOW-FOLD-MARKER, got text: ${String(sc2.result.text || "").slice(0, 200)}`);
    }
    if (!findRef(sc2.result, "Below fold action")) {
      fail("below-fold button should appear in the post-scroll snapshot elements");
    }
    ok("scroll down (amount=4000) loaded the lazy below-fold content into the snapshot");
    // Bottom: lands at the maximal scroll position.
    const sc3 = await s5.rpc("scroll", { bot_id: botId, direction: "bottom" });
    if (sc3.error) fail(`scroll bottom should succeed, got: ${JSON.stringify(sc3.error)}`);
    const m3 = sc3.result.scroll;
    if (!(m3.after_y + m3.viewport_h >= m3.page_h - 2)) {
      fail(`scroll bottom should land at the page end, got: ${JSON.stringify(m3)}`);
    }
    ok(`scroll bottom landed at the end: ${JSON.stringify(m3)}`);
    // Up by an explicit amount, then top back to 0.
    const sc4 = await s5.rpc("scroll", { bot_id: botId, direction: "up", amount: 500 });
    if (sc4.error) fail(`scroll up should succeed, got: ${JSON.stringify(sc4.error)}`);
    if (Math.abs(sc4.result.scroll.before_y - sc4.result.scroll.after_y - 500) > 1) {
      fail(`scroll up 500 should move up exactly 500px, got: ${JSON.stringify(sc4.result.scroll)}`);
    }
    const sc5 = await s5.rpc("scroll", { bot_id: botId, direction: "top" });
    if (sc5.error) fail(`scroll top should succeed, got: ${JSON.stringify(sc5.error)}`);
    if (sc5.result.scroll.after_y !== 0) {
      fail(`scroll top should land at y=0, got: ${JSON.stringify(sc5.result.scroll)}`);
    }
    ok("scroll up (amount=500) and scroll top behave");
  }

  // T15: the scroll no-change ladder at the bottom of the page.
  {
    const botId = "wd5b";
    const openRes = await s5.rpc("open", { bot_id: botId, url: `${base}/long` });
    if (openRes.error) fail(`open /long (T15) should succeed, got: ${JSON.stringify(openRes.error)}`);
    // Stabilize at the true bottom first: reaching the lazy block
    // loads it and GROWS the page (~21px), so the first scroll to
    // the end can be followed by one more small move. Keep
    // scrolling DOWN (the ladder key includes direction, so the
    // stabilization must use the same direction as the counted
    // scrolls) until a scroll reports no movement — every moved
    // scroll resets the streak, so that final no-move scroll is
    // count 1 of the ladder whatever happened before it.
    let n1 = null;
    for (let i = 0; i < 5 && !n1; i++) {
      const r = await s5.rpc("scroll", { bot_id: botId, direction: "down", amount: 5000 });
      if (r.error) fail(`scroll down to bottom (T15) should succeed, got: ${JSON.stringify(r.error)}`);
      if (r.result.change?.nothing_changed === true && r.result.scroll.after_y === r.result.scroll.before_y) n1 = r;
    }
    if (!n1) fail("page never stabilized at the bottom after 5 down scrolls (T15)");
    // An interleaved snapshot must NOT clear the no-change streak.
    const snapMid = await s5.rpc("snapshot", { bot_id: botId });
    if (snapMid.error) fail(`interleaved snapshot (T15) should succeed, got: ${JSON.stringify(snapMid.error)}`);
    const n2 = await s5.rpc("scroll", { bot_id: botId, direction: "down" });
    if (n2.error) fail(`2nd no-move scroll should succeed, got: ${JSON.stringify(n2.error)}`);
    if (!/2 times in a row/.test(n2.result.change?.note || "")) {
      fail(`2nd no-move scroll should escalate the note, got: ${JSON.stringify(n2.result.change)}`);
    }
    const n3 = await s5.rpc("scroll", { bot_id: botId, direction: "down" });
    if (!n3.error || n3.error.data?.code !== "REPEATED_NO_CHANGE") {
      fail(`3rd no-move scroll should be refused with REPEATED_NO_CHANGE, got: ${JSON.stringify(n3).slice(0, 300)}`);
    }
    ok("scroll no-change ladder: nothing_changed, escalated note, REPEATED_NO_CHANGE (snapshot interleave did not clear it)");
  }
  await s5.stop();

  // --- Instance 6: timeout retry succeeds (A-GAP-5) ----------------
  // Snapshot deadline 1500ms; the fixture freezes the renderer for
  // 2200ms exactly once, starting 4s after the arm click. Attempt 1
  // times out at 1500ms; the retry's collect runs once the freeze
  // ends (~2200ms) and succeeds inside its own 1500ms budget.
  // RPC ids are deterministic here: status=1, open=2, click=3,
  // snapshot=4 — the retried result must keep correlation browser-rpc-4.
  const s6 = startSidecar({ DIAS_BROWSER_SNAPSHOT_TIMEOUT_MS: "1500" });
  const warm6 = await s6.rpc("status", {});
  if (warm6.error) fail(`warmup status (sidecar 6) should succeed, got: ${JSON.stringify(warm6.error)}`);
  const open6 = await s6.rpc("open", { bot_id: "wd6", url: `${base}/freeze-once` });
  if (open6.error) fail(`open /freeze-once should succeed, got: ${JSON.stringify(open6.error)}`);
  const armRef = findRef(open6.result, "Arm freeze once");
  if (!armRef) fail(`arm button ref not found: ${JSON.stringify(open6.result).slice(0, 300)}`);
  const armRes = await s6.rpc("click", { bot_id: "wd6", ref: armRef });
  if (armRes.error) fail(`arm click should succeed (its snapshot precedes the freeze), got: ${JSON.stringify(armRes.error)}`);
  // Wait until the armed freeze window has begun (freeze starts
  // 4s after the arm click; the click returned ~1s after arming).
  await sleep(3600);
  const retryStarted = Date.now();
  const retryRes = await s6.rpc("snapshot", { bot_id: "wd6" });
  const retryElapsed = Date.now() - retryStarted;
  if (retryRes.error) fail(`snapshot over a bounded freeze should succeed via retry, got: ${JSON.stringify(retryRes.error)}`);
  if (!retryRes.result.retry_note || !/first attempt timed out \(ACTION_TIMEOUT\); retried once and succeeded/.test(retryRes.result.retry_note)) {
    fail(`retried snapshot should carry retry_note naming ACTION_TIMEOUT, got: ${JSON.stringify(retryRes.result).slice(0, 300)}`);
  }
  if (retryRes.result.correlation_id !== "browser-rpc-4") {
    fail(`retried snapshot must keep the original correlation id browser-rpc-4, got: ${retryRes.result.correlation_id}`);
  }
  if (!/freeze-once fixture body text/.test(retryRes.result.text || "")) {
    fail(`retried snapshot should carry the page text, got: ${String(retryRes.result.text || "").slice(0, 200)}`);
  }
  if (retryElapsed < 1400 || retryElapsed > 9000) {
    fail(`retried snapshot should take ~2.2s (one 1.5s timeout + a successful retry), took ${retryElapsed}ms`);
  }
  ok(`snapshot retried once after ACTION_TIMEOUT and succeeded with retry_note in ${retryElapsed}ms (correlation kept)`);
  await s6.stop();

  // --- Instance 7: retry exhausts; click is never retried ----------
  // RPC ids deterministic: status=1, open=2, snapshot=3, click=4
  // (bot wd7a), open=5, snapshot=6, click=7, snapshot=8 (bot wd7b).
  const s7 = startSidecar({
    DIAS_BROWSER_SNAPSHOT_TIMEOUT_MS: "1500",
    DIAS_BROWSER_ACTION_TIMEOUT_MS: "1500",
    DIAS_BROWSER_RESOLVE_TIMEOUT_MS: "1500",
  });
  const warm7 = await s7.rpc("status", {});
  if (warm7.error) fail(`warmup status (sidecar 7) should succeed, got: ${JSON.stringify(warm7.error)}`);

  // Click on a permanently freezing button: NOT whitelisted, so
  // exactly one dispatch (~1x the 1500ms action watchdog) and the
  // in-page hit marker fires exactly once.
  const open7a = await s7.rpc("open", { bot_id: "wd7a", url: `${base}/` });
  if (open7a.error) fail(`open fixture (wd7a) should succeed, got: ${JSON.stringify(open7a.error)}`);
  const snap7a = await s7.rpc("snapshot", { bot_id: "wd7a" });
  if (snap7a.error) fail(`snapshot (wd7a) should succeed, got: ${JSON.stringify(snap7a.error)}`);
  const countedRef = findRef(snap7a.result, "Freeze counted");
  if (!countedRef) fail("Freeze counted ref not found (instance 7)");
  const clickStarted = Date.now();
  const clickRes = await s7.rpc("click", { bot_id: "wd7a", ref: countedRef });
  const clickElapsed = Date.now() - clickStarted;
  if (!clickRes.error || clickRes.error.data?.code !== "ACTION_TIMEOUT") {
    fail(`frozen click should fail with ACTION_TIMEOUT, got: ${JSON.stringify(clickRes).slice(0, 300)}`);
  }
  if (clickElapsed < 1000 || clickElapsed > 2600) {
    fail(`frozen click must run exactly ONE attempt (~1500ms; a retry would take ~3000ms+), took ${clickElapsed}ms`);
  }
  const hitDeadline = Date.now() + 2500;
  while (clickHits < 1 && Date.now() < hitDeadline) await sleep(100);
  if (clickHits !== 1) {
    fail(`frozen click must dispatch exactly once (click-hit marker should be 1, got ${clickHits})`);
  }
  ok(`frozen click was NOT retried: one dispatch, ACTION_TIMEOUT in ${clickElapsed}ms, marker hits 1`);

  // Snapshot on a permanently frozen page: retried exactly once,
  // then the final timeout propagates (~2x the 1500ms deadline).
  const open7b = await s7.rpc("open", { bot_id: "wd7b", url: `${base}/` });
  if (open7b.error) fail(`open fixture (wd7b) should succeed, got: ${JSON.stringify(open7b.error)}`);
  const snap7b = await s7.rpc("snapshot", { bot_id: "wd7b" });
  if (snap7b.error) fail(`snapshot (wd7b) should succeed, got: ${JSON.stringify(snap7b.error)}`);
  const freezeRef7 = findRef(snap7b.result, "Freeze page");
  if (!freezeRef7) fail("Freeze page ref not found (instance 7)");
  const freezeClick7 = await s7.rpc("click", { bot_id: "wd7b", ref: freezeRef7 });
  if (freezeClick7.error) {
    console.log(`note - freeze click (wd7b) errored (acceptable): ${JSON.stringify(freezeClick7.error).slice(0, 160)}`);
  }
  const permStarted = Date.now();
  const permRes = await s7.rpc("snapshot", { bot_id: "wd7b" });
  const permElapsed = Date.now() - permStarted;
  if (!permRes.error || permRes.error.data?.code !== "ACTION_TIMEOUT") {
    fail(`permanently frozen snapshot should fail with ACTION_TIMEOUT after retries, got: ${JSON.stringify(permRes).slice(0, 300)}`);
  }
  if (permRes.error.data?.correlation_id !== "browser-rpc-8") {
    fail(`final timeout error should carry the original correlation_id browser-rpc-8, got: ${JSON.stringify(permRes.error.data)}`);
  }
  if (permElapsed < 2600 || permElapsed > 4200) {
    fail(`permanently frozen snapshot should take ~2 attempts (~3000ms; 1 attempt ~1500ms, 3 attempts ~4500ms), took ${permElapsed}ms`);
  }
  ok(`permanently frozen snapshot failed with ACTION_TIMEOUT after exactly 2 attempts in ${permElapsed}ms`);
  await s7.stop();

  pageServer.close();
  console.log("\naction-watchdog: all checks passed");
} catch (e) {
  console.error(`\nFAIL (unexpected throw): ${e && e.stack ? e.stack : e}`);
  process.exit(1);
}
