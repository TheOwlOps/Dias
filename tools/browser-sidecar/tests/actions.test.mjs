// Browser-proficiency W3 integration test: native dialog
// hold/surface/resolve, popup adoption + tab_close, file upload,
// and the wait RPC — against local fixture pages, driving the real
// sidecar over stdio JSON-RPC like core does.
// Run: node tests/actions.test.mjs
import { spawn } from "node:child_process";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const serverPath = path.join(here, "..", "server.mjs");

const PAGES = {
  "/dialogs.html": `<!doctype html><title>Dialogs</title>
    <p id="out">no action yet</p>
    <button id="confirmBtn" onclick="document.getElementById('out').textContent = confirm('Reset everything? This cannot be undone.') ? 'reset done' : 'reset cancelled'">Reset data</button>
    <button id="promptBtn" onclick="var v = prompt('Your name?'); document.getElementById('out').textContent = v ? 'hello ' + v : 'no name'">Ask name</button>
    <button id="alertBtn" onclick="alert('Heads up!'); document.getElementById('out').textContent = 'alert closed'">Show alert</button>`,
  "/popup.html": `<!doctype html><title>Popup host</title>
    <a id="pop" href="/report.html" target="_blank">Open report</a>
    <p>host page</p>`,
  "/report.html": `<!doctype html><title>Quarterly report</title><p>Revenue grew.</p>`,
  "/upload.html": `<!doctype html><title>Upload doc</title>
    <form id="f"><label>Document <input id="file" type="file" name="doc"></label>
    <input id="other" type="text" name="other">
    <p id="sel">nothing selected</p></form>
    <script>document.getElementById('file').addEventListener('change', e => {
      document.getElementById('sel').textContent = 'selected: ' + (e.target.files[0] ? e.target.files[0].name : 'none');
    });</script>`,
  "/covered.html": `<!doctype html><title>Covered</title>
    <p id="out">account active</p>
    <button id="del" onclick="document.getElementById('out').textContent = 'account deleted'">Delete account</button>
    <div style="position:fixed;inset:0;background:rgba(20,20,20,.95);color:#fff;padding:40px;z-index:10">
      <p>We use cookies.</p>
      <button onclick="this.parentElement.remove()">Accept cookies</button>
    </div>`,
  "/slow.html": `<!doctype html><title>Slow app</title>
    <p id="state">Loading…</p>
    <script>setTimeout(() => {
      document.getElementById('state').textContent = 'Ready';
      var b = document.createElement('button'); b.textContent = 'Load results';
      b.addEventListener('click', () => { setTimeout(() => {
        document.body.insertAdjacentHTML('beforeend', '<p id="res">42 rows loaded</p>');
      }, 400); });
      document.body.appendChild(b);
    }, 1500);</script>`,
};

const httpServer = http.createServer((req, res) => {
  const page = PAGES[req.url];
  if (!page) {
    res.writeHead(404);
    res.end("nope");
    return;
  }
  res.writeHead(200, { "content-type": "text/html" });
  res.end(page);
});
await new Promise((r) => httpServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${httpServer.address().port}`;

const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-actions-test-"));
const env = { ...process.env };
for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "all_proxy"]) delete env[k];
env.DIAS_HOME = diasHome;
env.DIAS_BROWSER_SIDECAR_IDLE_MS = "0";

const child = spawn(process.execPath, [serverPath], { env, stdio: ["pipe", "pipe", "pipe"] });
let buf = "";
const pending = new Map();
let nextId = 1;
child.stdout.on("data", (d) => {
  buf += d.toString("utf8");
  let i;
  while ((i = buf.indexOf("\n")) >= 0) {
    const line = buf.slice(0, i);
    buf = buf.slice(i + 1);
    if (!line.trim()) continue;
    const msg = JSON.parse(line);
    if (msg.id !== undefined && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id);
      pending.delete(msg.id);
      if (msg.error) reject(msg.error);
      else resolve(msg.result);
    }
  }
});
child.stderr.on("data", () => {});
function rpc(method, params) {
  const id = nextId++;
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    setTimeout(() => {
      if (pending.has(id)) {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out`));
      }
    }, 30_000);
  });
}
const findRef = (snap, label, opts = {}) =>
  (snap.elements || []).find(
    (e) =>
      (!opts.tag || e.tag === opts.tag) &&
      (e.name === label || e.label === label || (e.text || "").includes(label)),
  )?.ref;

let failures = 0;
function check(name, cond, extra) {
  if (cond) console.log(`  ok ${name}`);
  else {
    failures++;
    console.log(`  FAIL ${name}${extra ? " — " + JSON.stringify(extra).slice(0, 200) : ""}`);
  }
}

try {
  // ---- dialogs: confirm surfaced, held, accepted ----
  console.log("[dialog confirm accept]");
  {
    const bot = "fx-act-confirm";
    let s = await rpc("open", { url: `${base}/dialogs.html`, bot_id: bot });
    const r = await rpc("click", { ref: findRef(s, "Reset data", { tag: "button" }), bot_id: bot });
    check("click result surfaces the dialog", r.dialog_pending === true && r.dialog && r.dialog.type === "confirm" && /Reset everything/.test(r.dialog.message), r.dialog);
    check("blocked page reports dialog stub, not stale refs", (r.elements || []).length === 0, r.element_count);
    // While the dialog is open, actions refuse cleanly.
    const blocked = await rpc("click", { ref: "e1", bot_id: bot }).catch((e) => e);
    check("action during dialog → DIALOG_PENDING", blocked && blocked.data && blocked.data.code === "DIALOG_PENDING", blocked);
    // A snapshot reports the pending dialog too.
    const stub = await rpc("snapshot", { bot_id: bot });
    check("snapshot during dialog is the stub", stub.dialog_pending === true, stub.dialog_pending);
    const done = await rpc("dialog", { accept: true, bot_id: bot });
    check("dialog accept → page sees confirm=true", (done.text || "").includes("reset done"), done.text);
    check("dialog_handled note present", done.dialog_handled && done.dialog_handled.action === "accepted", done.dialog_handled);
    const none = await rpc("dialog", { accept: true, bot_id: bot }).catch((e) => e);
    check("second dialog call → NO_DIALOG", none && none.data && none.data.code === "NO_DIALOG", none);
    await rpc("close", { bot_id: bot });
  }

  // ---- dialogs: confirm dismissed + prompt with text ----
  console.log("[dialog dismiss + prompt]");
  {
    const bot = "fx-act-prompt";
    let s = await rpc("open", { url: `${base}/dialogs.html`, bot_id: bot });
    await rpc("click", { ref: findRef(s, "Reset data", { tag: "button" }), bot_id: bot });
    const dis = await rpc("dialog", { accept: false, bot_id: bot });
    check("dismiss → page sees confirm=false", (dis.text || "").includes("reset cancelled"), dis.text);
    s = await rpc("snapshot", { bot_id: bot });
    const r2 = await rpc("click", { ref: findRef(s, "Ask name", { tag: "button" }), bot_id: bot });
    check("prompt dialog surfaces", r2.dialog && r2.dialog.type === "prompt", r2.dialog);
    const done = await rpc("dialog", { accept: true, text: "Son", bot_id: bot });
    check("prompt answer reaches the page", (done.text || "").includes("hello Son"), done.text);
    await rpc("close", { bot_id: bot });
  }

  // ---- popup adoption + tab_close ----
  console.log("[popup tab]");
  {
    const bot = "fx-act-popup";
    let s = await rpc("open", { url: `${base}/popup.html`, bot_id: bot });
    const r = await rpc("click", { ref: findRef(s, "Open report", { tag: "a" }), bot_id: bot });
    check("popup adopted as the working tab", !!r.new_tab && /report\.html/.test(r.new_tab.url || "") && /Quarterly report/.test(r.title || ""), { new_tab: r.new_tab, title: r.title });
    check("snapshot reports tabs_open ≥ 2", (r.tabs_open || 0) >= 2, r.tabs_open);
    const back = await rpc("tab_close", { bot_id: bot });
    check("tab_close returns to the opener", /Popup host/.test(back.title || "") && back.tab_closed === true, back.title);
    const none = await rpc("tab_close", { bot_id: bot }).catch((e) => e);
    check("tab_close on the base page → NO_TAB_TO_CLOSE", none && none.data && none.data.code === "NO_TAB_TO_CLOSE", none);
    await rpc("close", { bot_id: bot });
  }

  // ---- upload ----
  console.log("[upload]");
  {
    const bot = "fx-act-upload";
    const filePath = path.join(diasHome, "doc.txt");
    fs.writeFileSync(filePath, "quarterly numbers");
    let s = await rpc("open", { url: `${base}/upload.html`, bot_id: bot });
    const fileRef = (s.elements || []).find((e) => e.type === "file")?.ref;
    const textRef = (s.elements || []).find((e) => e.type === "text")?.ref;
    check("file input present in snapshot", typeof fileRef === "string", s.elements);
    const res = await rpc("upload", { ref: fileRef, path: filePath, bot_id: bot });
    check("upload lands and the page's change handler fires", (res.text || "").includes("selected: doc.txt") && res.uploaded && res.uploaded.file === "doc.txt", res.text);
    const bad = await rpc("upload", { ref: textRef, path: filePath, bot_id: bot }).catch((e) => e);
    check("upload into a text input → BAD_TARGET", bad && bad.data && bad.data.code === "BAD_TARGET", bad);
    const missing = await rpc("upload", { ref: fileRef, path: path.join(diasHome, "nope.txt"), bot_id: bot }).catch((e) => e);
    check("missing file → FILE_NOT_FOUND", missing && missing.data && missing.data.code === "FILE_NOT_FOUND", missing);
    await rpc("close", { bot_id: bot });
  }

  // ---- failure taxonomy: covered click gets a coded next step ----
  console.log("[failure taxonomy]");
  {
    const bot = "fx-act-covered";
    let s = await rpc("open", { url: `${base}/covered.html`, bot_id: bot });
    const err = await rpc("click", { ref: findRef(s, "Delete account", { tag: "button" }), bot_id: bot }).catch((e) => e);
    check("covered click → CLICK_COVERED with guidance", err && err.data && err.data.code === "CLICK_COVERED" && /covers the target/.test(err.message || ""), err && err.message);
    // Recovery the taxonomy enables: dismiss the banner, retry.
    s = await rpc("snapshot", { bot_id: bot });
    s = await rpc("click", { ref: findRef(s, "Accept cookies", { tag: "button" }), bot_id: bot });
    s = await rpc("click", { ref: findRef(s, "Delete account", { tag: "button" }), bot_id: bot });
    check("after dismissing the cover, the click lands", (s.text || "").includes("account deleted"), s.text);
    await rpc("close", { bot_id: bot });
  }

  // ---- wait + settle: async result inside the click's own snapshot ----
  console.log("[wait + settle]");
  {
    const bot = "fx-act-wait";
    let s = await rpc("open", { url: `${base}/slow.html`, bot_id: bot });
    const w = await rpc("wait", { text: "Load results", timeout_ms: 6000, bot_id: bot });
    check("wait finds late-rendered text", w.wait && w.wait.found === true, w.wait);
    const r = await rpc("click", { ref: findRef(w, "Load results", { tag: "button" }), bot_id: bot });
    check("click's settle catches the async result (no verify snapshot needed)", (r.text || "").includes("42 rows loaded"), (r.text || "").slice(0, 120));
    const w2 = await rpc("wait", { text: "never appears", timeout_ms: 1200, bot_id: bot });
    check("wait timeout reports found=false, no error", w2.wait && w2.wait.found === false, w2.wait);
    await rpc("close", { bot_id: bot });
  }
} finally {
  try {
    await rpc("shutdown", {});
  } catch {}
  child.kill("SIGKILL");
  httpServer.close();
  fs.rmSync(diasHome, { recursive: true, force: true });
}

if (failures > 0) {
  console.log(`ACTIONS TEST FAILED (${failures})`);
  process.exit(1);
}
console.log("ACTIONS INTEGRATION TEST PASSED");
