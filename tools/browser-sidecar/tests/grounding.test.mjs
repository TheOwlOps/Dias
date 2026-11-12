#!/usr/bin/env node
// Integration test for the W1 grounding upgrades: drives the REAL
// server.mjs over stdio JSON-RPC against local fixture pages.
// Proves, end to end:
//   1. a ref whose node was REPLACED by a re-render is re-grounded
//      by its exact fingerprint and the click lands (flagged
//      `regrounded` on the result);
//   2. a ref whose element is GONE fails with ELEMENT_GONE;
//   3. a ref that now matches TWO identical elements fails with
//      ELEMENT_AMBIGUOUS (never a guessed target);
//   4. iframe content is snapshotted (frame marker), typed and
//      clicked in its own frame;
//   5. open shadow-DOM content is snapshotted (shadow marker) and
//      clickable;
//   6. action results carry a `change` summary — appeared labels
//      for a content-changing click, nothing_changed for a no-op;
//   7. snapshots flag elements_truncated when the cap bites.
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or BOOM_CHROMIUM_PATH); skips loudly if
// none can launch, like the other suites.

import { spawn } from "node:child_process";
import fs from "node:fs";
import http from "node:http";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const SIDECAR = path.join(here, "..", "server.mjs");
const RPC_TIMEOUT_MS = 45_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
function assert(cond, msg) {
  if (!cond) fail(msg);
}

// --- fixture pages ------------------------------------------------------------
const PAGES = {
  "/rerender.html": `<!doctype html><title>rerender</title><body>
<div id="list"></div><p id="status">idle</p>
<script>
  const names = ["Alpha", "Beta"];
  function render() {
    document.getElementById("list").innerHTML = names
      .map((n) => '<button class="item">Item ' + n + "</button>").join(" ");
    for (const b of document.querySelectorAll(".item")) {
      b.addEventListener("click", () => {
        document.getElementById("status").textContent = "clicked " + b.textContent;
      });
    }
  }
  render();
  setInterval(render, 1200);
</script></body>`,
  "/gone.html": `<!doctype html><title>gone</title><body>
<button id="victim">Victim button</button><p id="status">idle</p>
<script>
  setTimeout(() => {
    document.getElementById("victim").remove();
    document.getElementById("status").textContent = "victim removed";
  }, 900);
</script></body>`,
  "/dup.html": `<!doctype html><title>dup</title><body>
<div id="box"><button class="same">Same label</button></div><p id="status">idle</p>
<script>
  setTimeout(() => {
    document.getElementById("box").innerHTML =
      '<button class="same">Same label</button> <button class="same">Same label</button>';
  }, 900);
</script></body>`,
  "/frame-host.html": `<!doctype html><title>host</title><body>
<h1>Host</h1><iframe src="/frame.html" title="widget"></iframe></body>`,
  "/frame.html": `<!doctype html><title>frame</title><body>
<input id="code" aria-label="Frame code"><button id="v">Verify code</button>
<p id="fs">frame idle</p>
<script>
  document.getElementById("v").addEventListener("click", () => {
    document.getElementById("fs").textContent =
      "code accepted (" + document.getElementById("code").value + ")";
  });
</script></body>`,
  "/shadow.html": `<!doctype html><title>shadow</title><body>
<x-card></x-card><p id="status">idle</p>
<script>
  class C extends HTMLElement {
    constructor() {
      super();
      const r = this.attachShadow({ mode: "open" });
      r.innerHTML = '<button id="a">Shadow action</button>';
      r.getElementById("a").addEventListener("click", () => {
        document.getElementById("status").textContent = "shadow clicked";
      });
    }
  }
  customElements.define("x-card", C);
</script></body>`,
  "/change.html": `<!doctype html><title>change</title><body>
<button id="noop">No-op button</button>
<button id="add">Add panel</button>
<div id="zone"></div>
<script>
  document.getElementById("noop").addEventListener("click", () => {});
  document.getElementById("add").addEventListener("click", () => {
    document.getElementById("zone").innerHTML = "<button>Fresh panel button</button>";
  });
</script></body>`,
  "/many.html": `<!doctype html><title>many</title><body><script>
  for (let i = 0; i < 260; i++) {
    const a = document.createElement("a");
    a.href = "/x" + i; a.textContent = "Link " + i;
    document.body.appendChild(a);
  }
</script></body>`,
  "/dedupe.html": `<!doctype html><title>dedupe</title><body>
<nav><ul>
<li><a href="/a">Nav Alpha</a></li>
<li><a href="/b">Nav Beta</a></li>
<li><a href="/c">Nav Gamma</a></li>
</ul></nav>
<main><p>Some prose that stays visible.</p>
<p><label><input type="checkbox" id="agree" aria-label="Agree to terms"> Agree</label></p>
</main></body>`,
};
const pageServer = http.createServer((req, res) => {
  const body = PAGES[req.url];
  if (!body) { res.writeHead(404); res.end(); return; }
  res.writeHead(200, { "content-type": "text/html" });
  res.end(body);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process ----------------------------------------------------------
const boomHome = fs.mkdtempSync(path.join(os.tmpdir(), "boom-grounding-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
Object.assign(env, { BOOM_HOME: boomHome });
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
    try { msg = JSON.parse(line); } catch { continue; }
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
      reject(new Error(`rpc ${method} timed out`));
    }, RPC_TIMEOUT_MS);
    pending.set(id, { resolve, reject, timer });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
  });
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
function findRef(snap, label) {
  const el = (snap.elements || []).find((e) => (e.label || "").includes(label));
  return el ? el.ref : null;
}

try {
  // 1. re-grounding after re-render
  {
    const bot = "g-rerender";
    const s = await rpc("open", { url: `${base}/rerender.html`, bot_id: bot });
    const beta = findRef(s, "Item Beta");
    assert(beta, "Item Beta in first snapshot");
    await sleep(2600); // two re-render ticks: every node replaced
    const after = await rpc("click", { ref: beta, bot_id: bot });
    assert(after.text.includes("clicked Item Beta"), `re-grounded click landed (text: ${after.text.slice(0, 80)})`);
    assert(Array.isArray(after.regrounded) && after.regrounded.includes(beta), "result flags the regrounded ref");
    ok("stale ref re-grounded by fingerprint and clicked, flagged on the result");
  }
  // 2. ELEMENT_GONE
  {
    const bot = "g-gone";
    const s = await rpc("open", { url: `${base}/gone.html`, bot_id: bot });
    const victim = findRef(s, "Victim button");
    assert(victim, "victim in snapshot");
    await sleep(1300);
    let err = null;
    try { await rpc("click", { ref: victim, bot_id: bot }); } catch (e) { err = e; }
    assert(err && err.data && err.data.code === "ELEMENT_GONE", `gone element -> ELEMENT_GONE (got ${JSON.stringify(err)})`);
    ok("removed element fails with ELEMENT_GONE");
  }
  // 3. ELEMENT_AMBIGUOUS
  {
    const bot = "g-dup";
    const s = await rpc("open", { url: `${base}/dup.html`, bot_id: bot });
    const same = findRef(s, "Same label");
    assert(same, "Same label in snapshot");
    await sleep(1300);
    let err = null;
    try { await rpc("click", { ref: same, bot_id: bot }); } catch (e) { err = e; }
    assert(err && err.data && err.data.code === "ELEMENT_AMBIGUOUS", `duplicated element -> ELEMENT_AMBIGUOUS (got ${JSON.stringify(err)})`);
    ok("duplicated element fails with ELEMENT_AMBIGUOUS instead of a guess");
  }
  // 4. iframe snapshot + action
  {
    const bot = "g-frame";
    const s = await rpc("open", { url: `${base}/frame-host.html`, bot_id: bot });
    const code = (s.elements || []).find((e) => (e.label || "").includes("Frame code"));
    assert(code, "frame input present in snapshot");
    assert(code.frame, "frame element carries a frame marker");
    const typed = await rpc("type", { ref: code.ref, text: "Q-7", bot_id: bot });
    const verify = findRef(typed, "Verify code");
    assert(verify, "frame button present after type");
    const after = await rpc("click", { ref: verify, bot_id: bot });
    assert(after.text.includes("code accepted (Q-7)"), `frame action verified in snapshot text (${after.text.slice(0, 120)})`);
    ok("iframe elements snapshotted with frame marker, typed and clicked in-frame");
  }
  // 5. shadow DOM
  {
    const bot = "g-shadow";
    const s = await rpc("open", { url: `${base}/shadow.html`, bot_id: bot });
    const act = (s.elements || []).find((e) => (e.label || "").includes("Shadow action"));
    assert(act, "shadow button present in snapshot");
    assert(act.shadow === true, "shadow element carries shadow marker");
    const after = await rpc("click", { ref: act.ref, bot_id: bot });
    assert(after.text.includes("shadow clicked"), "shadow click landed");
    ok("open shadow DOM snapshotted with shadow marker and clickable");
  }
  // 6. change summary
  {
    const bot = "g-change";
    let s = await rpc("open", { url: `${base}/change.html`, bot_id: bot });
    const noop = findRef(s, "No-op button");
    s = await rpc("click", { ref: noop, bot_id: bot });
    assert(s.change && s.change.nothing_changed === true, `no-op click reports nothing_changed (${JSON.stringify(s.change)})`);
    const add = findRef(s, "Add panel");
    s = await rpc("click", { ref: add, bot_id: bot });
    assert(s.change && (s.change.appeared || []).includes("Fresh panel button"), `content click reports appeared label (${JSON.stringify(s.change)})`);
    ok("change summary: nothing_changed for no-op, appeared labels for real changes");
  }
  // 7. truncation flag
  {
    const bot = "g-many";
    const s = await rpc("open", { url: `${base}/many.html`, bot_id: bot });
    assert(s.elements_truncated === true, "260-link page flags elements_truncated");
    assert(s.element_count === 200, `element cap holds at 200 (got ${s.element_count})`);
    ok("snapshot truncation is flagged, not silent");
  }
  // 8. W2: text dedupe + checkbox state participates in the diff
  {
    const bot = "g-dedupe";
    const s = await rpc("open", { url: `${base}/dedupe.html`, bot_id: bot });
    assert(s.text.includes("Some prose that stays visible."), "prose survives text dedupe");
    const lines = s.text.split("\n").map((l) => l.trim());
    assert(!lines.includes("Nav Alpha") && !lines.includes("Nav Beta"), "standalone nav label lines are deduped out of text");
    assert((s.elements || []).some((e) => e.label === "Nav Alpha"), "nav labels still present as elements");
    const box = (s.elements || []).find((e) => e.type === "checkbox");
    assert(box && box.checked === false, "checkbox element reports checked=false");
    const after = await rpc("click", { ref: box.ref, bot_id: bot });
    const box2 = (after.elements || []).find((e) => e.type === "checkbox");
    assert(box2 && box2.checked === true, "checkbox element reports checked=true after toggle");
    assert(!(after.change && after.change.nothing_changed), "a checkbox toggle is NOT reported as nothing_changed");
    ok("text dedupe keeps prose, drops label lines; checkbox state is snapshot + diff visible");
  }
} finally {
  try { child.stdin.end(); } catch {}
  await sleep(400);
  try { child.kill(); } catch {}
  pageServer.close();
}
console.log("\nGROUNDING INTEGRATION TEST PASSED");
process.exit(0);
