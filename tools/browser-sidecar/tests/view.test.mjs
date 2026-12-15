#!/usr/bin/env node
// Integration test for the v2 live-view layer of the sidecar: drives
// the REAL server.mjs over stdio JSON-RPC against local test pages.
// Proves, end to end:
//   a. view_start streams screencast frame notifications (non-empty
//      JPEG), view_stop ends them;
//   b. the action barrier: while control is held, bot open/snapshot/
//      click/close are REFUSED with CONTROL_HELD, while human `input`
//      still drives the page (mouse click + key typing land);
//   c. help requests surface in status and clear when control is
//      released;
//   d. fill_login fills a login form from (fake) vault values; the
//      form submits what was filled; and the password string never
//      appears in ANY line the sidecar writes to stdout or stderr;
//   e. downloads are saved per bot and recorded, and a
//      browser-permissions.json "download":"deny" flips the next
//      download to denied (the file is re-read per event).
//
// Run with `npm test` in tools/browser-sidecar (runs after
// pool.test.mjs). Needs a Chromium in the Playwright cache; if none
// can launch, the test SKIPS loudly instead of passing vacuously.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 45_000;
const PASSWORD = "secret-123";

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- local test pages -------------------------------------------------------
let lastLogin = null;
const pageServer = http.createServer((req, res) => {
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname === "/dash") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>dash</title><body>
<button id="btn" style="position:fixed;left:8px;top:8px;width:200px;height:48px">PRESS ME</button>
<div id="state" style="margin-top:80px">NOT PRESSED</div>
<input id="txt" type="text" style="position:fixed;left:8px;top:120px;width:200px;height:30px">
<div id="clock">0</div>
<script>
  document.getElementById("btn").addEventListener("click", () => {
    document.getElementById("state").textContent = "PRESSED";
  });
  let n = 0;
  setInterval(() => { document.getElementById("clock").textContent = String(++n); }, 100);
</script></body>`);
    return;
  }
  if (u.pathname === "/login") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>login</title><body>
<form method="POST" action="/do-login">
  <input type="text" name="user" id="u">
  <input type="password" name="pass" id="p">
  <button type="submit">Sign in</button>
</form></body>`);
    return;
  }
  if (u.pathname === "/do-login" && req.method === "POST") {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const q = new URLSearchParams(body);
      lastLogin = { user: q.get("user"), pass: q.get("pass") };
      res.writeHead(200, { "content-type": "text/html" });
      res.end(`<!doctype html><title>done</title><body>LOGIN OK user=${lastLogin.user}</body>`);
    });
    return;
  }
  if (u.pathname === "/last-login") {
    res.writeHead(200, { "content-type": "application/json" });
    res.end(JSON.stringify(lastLogin));
    return;
  }
  if (u.pathname === "/dlpage") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>dl</title><body>
<button id="dl" style="position:fixed;left:8px;top:8px;width:200px;height:48px">Get file</button>
<script>
  document.getElementById("dl").addEventListener("click", () => {
    const a = document.createElement("a");
    a.href = "/file";
    a.download = "hello.txt";
    document.body.appendChild(a);
    a.click();
  });
</script></body>`);
    return;
  }
  if (u.pathname === "/file") {
    res.writeHead(200, {
      "content-type": "text/plain",
      "content-disposition": 'attachment; filename="hello.txt"',
    });
    res.end("hello download");
    return;
  }
  res.writeHead(404);
  res.end("nope");
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-view-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, {
  DIAS_HOME: diasHome,
  DIAS_BROWSER_HOT_CAP: "4",
  DIAS_BROWSER_WARM_CAP: "6",
  // Long idles: nothing may cool in the middle of this test.
  DIAS_BROWSER_HOT_IDLE_MS: "60000",
  DIAS_BROWSER_WARM_IDLE_MS: "120000",
  DIAS_BROWSER_SWEEP_MS: "5000",
});
const child = spawn(process.execPath, [SIDECAR], {
  env,
  stdio: ["pipe", "pipe", "pipe"],
});

let nextId = 0;
const pending = new Map();
const frames = []; // { at, params }
const rawOut = []; // every stdout line, verbatim
const rawErr = []; // every stderr line, verbatim
let buf = "";
child.stdout.on("data", (chunk) => {
  buf += chunk;
  let idx;
  while ((idx = buf.indexOf("\n")) !== -1) {
    const line = buf.slice(0, idx);
    buf = buf.slice(idx + 1);
    if (line.trim()) rawOut.push(line);
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue;
    }
    if (msg.method === "frame" && msg.params) {
      frames.push({ at: Date.now(), params: msg.params });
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
let errBuf = "";
child.stderr.on("data", (chunk) => {
  errBuf += chunk;
  let idx;
  while ((idx = errBuf.indexOf("\n")) !== -1) {
    const line = errBuf.slice(0, idx);
    errBuf = errBuf.slice(idx + 1);
    if (line.trim()) rawErr.push(line);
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
async function rpcErr(method, params = {}) {
  try {
    await rpc(method, params);
  } catch (e) {
    return e;
  }
  return null;
}
async function shutdown() {
  try {
    child.stdin.end();
  } catch {}
  await sleep(500);
  try {
    child.kill("SIGKILL");
  } catch {}
  pageServer.close();
}
async function waitFor(fn, timeoutMs, what) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const v = await fn();
    if (v) return v;
    await sleep(150);
  }
  fail(`timed out waiting for ${what}`);
}
function getJson(url) {
  return new Promise((resolve, reject) => {
    http
      .get(url, (res) => {
        let body = "";
        res.on("data", (c) => (body += c));
        res.on("end", () => resolve(JSON.parse(body)));
      })
      .on("error", reject);
  });
}

const BOT = "viewer";

// --- the actual test ----------------------------------------------------------
try {
  // Setup: the bot opens the dashboard page.
  let snap;
  try {
    snap = await rpc("open", { bot_id: BOT, url: `${base}/dash` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the view integration test did NOT run. Not a pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  ok("bot opened the dashboard page");

  // (a) Screencast: frames flow while viewing, stop when stopped.
  const viewStartAt = Date.now();
  await rpc("view_start", { bot_id: BOT });
  await waitFor(() => frames.length >= 1, 10_000, "the first screencast frame");
  const f0 = frames[0].params;
  if (!f0.jpeg_base64 || f0.jpeg_base64.length < 100) {
    fail("first frame's jpeg_base64 is empty or implausibly small");
  }
  if (!f0.jpeg_base64.startsWith("/9j/")) {
    fail("first frame does not look like a JPEG (base64 should start with /9j/)");
  }
  if (!(f0.width > 0 && f0.height > 0)) {
    fail(`frame dimensions missing: ${f0.width}x${f0.height}`);
  }
  await sleep(1500);
  await rpc("view_stop", { bot_id: BOT });
  const framesAtStop = frames.length;
  const viewMs = Date.now() - viewStartAt;
  const totalBytes = frames.reduce((n, f) => n + f.params.jpeg_base64.length, 0);
  ok(
    `screencast streamed ${framesAtStop} frames in ~${viewMs}ms ` +
      `(frame ${f0.width}x${f0.height}, avg ${Math.round(totalBytes / framesAtStop / 1024)} KB/frame)`
  );
  await sleep(600);
  const after1 = frames.length;
  await sleep(600);
  if (frames.length !== after1 || frames.length !== framesAtStop) {
    fail(`frames kept arriving after view_stop (${framesAtStop} -> ${frames.length})`);
  }
  ok("view_stop ended the frame stream");

  // (b) Barrier: bot actions refused while held; human input still lands.
  // The PRESS ME ref is captured BEFORE holding control: since the
  // A3-N48 fix, snapshot is itself behind the barrier (it can navigate
  // on rehydration), so no bot-side snapshot is possible while held.
  // Human-input landings made while held are therefore verified by a
  // snapshot taken after control is released (below, in (c)).
  snap = await rpc("snapshot", { bot_id: BOT });
  const btn = snap.elements.find((el) => el.label === "PRESS ME");
  if (!btn) fail("snapshot lost the PRESS ME button");
  await rpc("control_set", { bot_id: BOT, held: true });
  let err = await rpcErr("open", { bot_id: BOT, url: `${base}/login` });
  if (!err || err.code !== -32001 || !err.data || err.data.code !== "CONTROL_HELD") {
    fail(`open while held should be CONTROL_HELD (-32001), got ${JSON.stringify(err)}`);
  }
  err = await rpcErr("snapshot", { bot_id: BOT });
  if (!err || !err.data || err.data.code !== "CONTROL_HELD") {
    fail(`snapshot while held should be CONTROL_HELD, got ${JSON.stringify(err)}`);
  }
  err = await rpcErr("click", { bot_id: BOT, ref: btn.ref });
  if (!err || !err.data || err.data.code !== "CONTROL_HELD") {
    fail(`click while held should be CONTROL_HELD, got ${JSON.stringify(err)}`);
  }
  err = await rpcErr("close", { bot_id: BOT });
  if (!err || err.code !== -32001 || !err.data || err.data.code !== "CONTROL_HELD") {
    fail(`close while held should be CONTROL_HELD (-32001), got ${JSON.stringify(err)}`);
  }
  ok("while control is held, bot open/snapshot/click/close are refused with CONTROL_HELD");

  await rpc("input", { bot_id: BOT, kind: "mouse", action: "move", x: 100, y: 32 });
  await rpc("input", { bot_id: BOT, kind: "mouse", action: "down", x: 100, y: 32 });
  await rpc("input", { bot_id: BOT, kind: "mouse", action: "up", x: 100, y: 32 });

  await rpc("input", { bot_id: BOT, kind: "mouse", action: "down", x: 100, y: 135 });
  await rpc("input", { bot_id: BOT, kind: "mouse", action: "up", x: 100, y: 135 });
  for (const ch of ["h", "i"]) {
    await rpc("input", { bot_id: BOT, kind: "key", key: ch, text: ch });
  }

  // (c) Help requests: set -> visible in status -> released with control.
  await rpc("help_set", { bot_id: BOT, reason: "2fa wall" });
  let st = await rpc("status", {});
  let me = st.bots.find((b) => b.bot_id === BOT);
  if (!me || !me.help || me.help.reason !== "2fa wall" || typeof me.help.since_ms !== "number") {
    fail(`status should carry the help request, got ${JSON.stringify(me)}`);
  }
  if (!me.control_held) fail("status should report control_held for the bot");
  if (!st.help_requests.some((h) => h.bot_id === BOT && h.reason === "2fa wall")) {
    fail("status.help_requests should list the bot's request pool-wide");
  }
  ok("help request is visible in status (per-bot and pool-wide)");

  await rpc("control_set", { bot_id: BOT, held: false });
  st = await rpc("status", {});
  me = st.bots.find((b) => b.bot_id === BOT);
  if (!me || me.help !== null || me.control_held) {
    fail(`releasing control should clear help + held, got ${JSON.stringify(me)}`);
  }
  // Deferred verification of the human input made while held (see (b)).
  snap = await rpc("snapshot", { bot_id: BOT });
  if (!snap.text.includes("PRESSED")) {
    fail(`human input click should have pressed the button, page says: ${snap.text.slice(0, 200)}`);
  }
  ok("human input click landed on the page while the bot was locked out");
  const txt = snap.elements.find((el) => el.tag === "input");
  if (!txt || txt.value !== "hi") {
    fail(`key input should have typed "hi" into the field, got ${JSON.stringify(txt)}`);
  }
  ok("human key input typed into the focused field");
  snap = await rpc("open", { bot_id: BOT, url: `${base}/login` });
  ok("releasing control cleared the help request and bot actions work again");

  // (d) fill_login: values land in the form; the submit proves it;
  // the password never appears in anything the sidecar printed.
  const fillRes = await rpc("fill_login", {
    bot_id: BOT,
    username: "alice",
    password: PASSWORD,
  });
  if (!fillRes.filled || JSON.stringify(fillRes.fields) !== '["username","password"]') {
    fail(`fill_login result wrong: ${JSON.stringify(fillRes)}`);
  }
  snap = await rpc("snapshot", { bot_id: BOT });
  const submit = snap.elements.find((el) => el.label === "Sign in");
  if (!submit) fail("login page snapshot lost the Sign in button");
  snap = await rpc("click", { bot_id: BOT, ref: submit.ref });
  if (!snap.text.includes("LOGIN OK user=alice")) {
    fail(`after submit the page should greet alice, got: ${snap.text.slice(0, 200)}`);
  }
  const recorded = await getJson(`${base}/last-login`);
  if (!recorded || recorded.user !== "alice" || recorded.pass !== PASSWORD) {
    fail(`the server should have received the filled credentials, got ${JSON.stringify(recorded)}`);
  }
  ok("fill_login filled the form and the submit carried the vault values");

  // (e) Downloads: saved + recorded; policy deny flips the next one.
  await rpc("open", { bot_id: BOT, url: `${base}/dlpage` });
  snap = await rpc("snapshot", { bot_id: BOT });
  const dlBtn = snap.elements.find((el) => el.label === "Get file");
  if (!dlBtn) fail("download page snapshot lost the Get file button");
  await rpc("click", { bot_id: BOT, ref: dlBtn.ref });
  const saved = await waitFor(async () => {
    const s = await rpc("status", {});
    return s.downloads.find((d) => d.state === "saved" && d.filename === "hello.txt");
  }, 10_000, "a saved download record");
  const savedPath = path.join(diasHome, "bots", BOT, "downloads", "hello.txt");
  if (!fs.existsSync(savedPath) || fs.readFileSync(savedPath, "utf8") !== "hello download") {
    fail(`download should be saved intact at ${savedPath}`);
  }
  if (saved.bot_id !== BOT || !saved.path) {
    fail(`download record malformed: ${JSON.stringify(saved)}`);
  }
  ok("download saved into the bot's downloads dir and recorded in status");

  fs.writeFileSync(
    path.join(diasHome, "browser-permissions.json"),
    JSON.stringify({ download: "deny" })
  );
  snap = await rpc("snapshot", { bot_id: BOT });
  const dlBtn2 = snap.elements.find((el) => el.label === "Get file");
  await rpc("click", { bot_id: BOT, ref: dlBtn2.ref });
  await waitFor(async () => {
    const s = await rpc("status", {});
    return s.downloads.find((d) => d.state === "denied");
  }, 10_000, "a denied download record");
  ok('with browser-permissions.json {"download":"deny"}, the next download was cancelled + recorded');

  // (b, deferred) Close after release: control was released back in
  // (c), so the close that was refused while held now succeeds.
  const closeRes = await rpc("close", { bot_id: BOT });
  if (!closeRes.closed || closeRes.was_open !== true) {
    fail(`close after control release should be {closed:true, was_open:true}, got ${JSON.stringify(closeRes)}`);
  }
  ok("close works again after control is released");

  // Secrecy sweep: the fake password must not appear in ANY line the
  // sidecar emitted, on either stream, across the whole run.
  const leakOut = rawOut.filter((l) => l.includes(PASSWORD));
  const leakErr = rawErr.filter((l) => l.includes(PASSWORD));
  if (leakOut.length || leakErr.length) {
    fail(
      `the password leaked into sidecar output (stdout x${leakOut.length}, stderr x${leakErr.length})`
    );
  }
  ok("the password never appeared in any sidecar stdout/stderr line");

  console.log("\nVIEW INTEGRATION TEST PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
