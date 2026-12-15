// Bot `key` RPC integration test: a single keyboard press on the
// bot's page (the Jitsi chat-shortcut path — toolbar buttons there
// do not accept synthetic clicks, pressing "c" opens the panel),
// plus its validation and the untouched human-takeover gate.
// Against a local fixture page, driving the real sidecar over
// stdio JSON-RPC like core does.
// Run: node tests/key.test.mjs
import { spawn } from "node:child_process";
import http from "node:http";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const serverPath = path.join(here, "..", "server.mjs");

const PAGES = {
  "/keys.html": `<!doctype html><title>Keys</title>
    <p id="out">no key yet</p>
    <div id="panel" style="display:none">Chat panel open — send a message</div>
    <script>
      document.addEventListener("keydown", (e) => {
        document.getElementById("out").textContent = "last key: " + e.key;
        if (e.key === "c") document.getElementById("panel").style.display = "block";
      });
    </script>`,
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

const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-key-test-"));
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

let failures = 0;
function check(name, cond, extra) {
  if (cond) console.log(`  ok ${name}`);
  else {
    failures++;
    console.log(`  FAIL ${name}${extra ? " — " + JSON.stringify(extra).slice(0, 200) : ""}`);
  }
}

try {
  console.log("[key press]");
  {
    const bot = "fx-key-main";
    const s = await rpc("open", { url: `${base}/keys.html`, bot_id: bot });
    check("fixture opens without the panel", !(s.text || "").includes("Chat panel open"), (s.text || "").slice(0, 120));
    const r = await rpc("key", { key: "c", bot_id: bot });
    check("key result names the pressed key", r.key_pressed === "c", r.key_pressed);
    check("the press lands on the page (keydown handler ran)", (r.text || "").includes("last key: c"), (r.text || "").slice(0, 200));
    check("the shortcut's effect is visible in the returned snapshot", (r.text || "").includes("Chat panel open"), (r.text || "").slice(0, 200));
    const r2 = await rpc("key", { key: "x", bot_id: bot });
    check("a second, different key also lands", (r2.text || "").includes("last key: x"), (r2.text || "").slice(0, 200));
    await rpc("close", { bot_id: bot });
  }

  console.log("[key validation]");
  {
    const bot = "fx-key-main";
    await rpc("open", { url: `${base}/keys.html`, bot_id: bot });
    const empty = await rpc("key", { key: "", bot_id: bot }).catch((e) => e);
    check("empty key → INVALID_PARAMS", empty && empty.data && empty.data.code === "INVALID_PARAMS", empty);
    const missing = await rpc("key", { bot_id: bot }).catch((e) => e);
    check("missing key → INVALID_PARAMS", missing && missing.data && missing.data.code === "INVALID_PARAMS", missing);
    const bogus = await rpc("key", { key: "NotARealKeyName", bot_id: bot }).catch((e) => e);
    check("unknown key name is an error, not a silent no-op", Boolean(bogus && bogus.data && bogus.data.code), bogus);
    await rpc("close", { bot_id: bot });
  }

  console.log("[human input stays gated]");
  {
    const bot = "fx-key-main";
    const unheld = await rpc("input", { kind: "key", key: "c", bot_id: bot }).catch((e) => e);
    check("unheld human `input` is still INPUT_NOT_HELD", unheld && unheld.data && unheld.data.code === "INPUT_NOT_HELD", unheld);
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
  console.log(`KEY TEST FAILED (${failures})`);
  process.exit(1);
}
console.log("KEY INTEGRATION TEST PASSED");
