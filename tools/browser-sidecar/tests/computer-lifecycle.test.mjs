#!/usr/bin/env node
// Integration test for the per-bot computer lifecycle additions:
// drives the REAL server.mjs over stdio JSON-RPC against a tiny local
// page that stores a marker in a cookie + localStorage. Proves:
//   (a) purge — a bot's profile dir is deleted, status lists the bot
//       neither live nor cold, a fresh open starts clean (no cookie),
//       and purging again (or purging a nonexistent bot) still
//       succeeds;
//   (b) restart-restore — a bot opens page A, the sidecar process is
//       SIGKILLed, a new sidecar starts with the same DIAS_HOME, and
//       a bare `snapshot` (no open) restores page A (seeded from the
//       persisted last_url in profile.json) with its storage state.
//
// Run directly: node tests/computer-lifecycle.test.mjs (also wired
// into `npm test`). Needs a Chromium in the Playwright cache (or
// DIAS_CHROMIUM_PATH). If none can launch, the test SKIPS loudly
// (banner + exit 0) instead of passing vacuously.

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
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// --- tiny state page ---------------------------------------------------------
// Same contract as pool.test.mjs: `?set=<v>` writes the marker into a
// cookie + localStorage; every view displays the current marker.
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>lifecycle test</title><body>
<div id="state">STATE pending</div>
<script>
  const q = new URLSearchParams(location.search);
  const v = q.get("set");
  if (v) {
    document.cookie = "dias_state=" + v + "; path=/";
    try { localStorage.setItem("dias_state", v); } catch (e) {}
  }
  let ls = "";
  try { ls = localStorage.getItem("dias_state") || ""; } catch (e) {}
  document.getElementById("state").textContent =
    "STATE cookie=[" + document.cookie + "] ls=[" + ls + "]";
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process harness ---------------------------------------------------
function startSidecar(diasHome, extraEnv = {}) {
  const env = { ...process.env };
  // The test page is loopback-only; the sandbox egress proxy must not
  // get involved, so the child runs with a proxy-free environment.
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, { DIAS_HOME: diasHome, ...extraEnv });
  // detached: the child leads its own process group, so the restart
  // scenario can SIGKILL the whole group (sidecar + its Chromium
  // shards) exactly like a hard host kill would strand them.
  const child = spawn(process.execPath, [SIDECAR], {
    env,
    stdio: ["pipe", "pipe", "inherit"],
    detached: true,
  });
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
  const rpc = (method, params = {}) =>
    new Promise((resolve, reject) => {
      const id = ++nextId;
      const timer = setTimeout(() => {
        pending.delete(id);
        reject(new Error(`rpc ${method} timed out after ${RPC_TIMEOUT_MS}ms`));
      }, RPC_TIMEOUT_MS);
      pending.set(id, { resolve, reject, timer });
      child.stdin.write(JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n");
    });
  const killGroup = (signal) => {
    try {
      process.kill(-child.pid, signal);
    } catch {}
  };
  const graceful = async () => {
    try {
      child.stdin.end();
    } catch {}
    await sleep(500);
    killGroup("SIGKILL");
  };
  return { child, rpc, killGroup, graceful };
}

function skipIfNoChromium(e) {
  if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
    console.log("\n==============================================================");
    console.log("SKIP: no Chromium could be launched in this environment,");
    console.log("so the computer-lifecycle test did NOT run. This is not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}

async function waitForFile(p, ms = 15_000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    if (fs.existsSync(p)) return true;
    await sleep(150);
  }
  return fs.existsSync(p);
}

// --- (a) purge -------------------------------------------------------------------
async function testPurge() {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-purge-test-"));
  const sc = startSidecar(diasHome);
  try {
    let snap;
    try {
      snap = await sc.rpc("open", { bot_id: "purgbot", url: `${base}/?set=alpha` });
    } catch (e) {
      if (skipIfNoChromium(e)) return false;
      throw e;
    }
    if (!snap.text.includes("alpha")) {
      fail(`purgbot's snapshot should show its marker, got: ${snap.text}`);
    }
    // Give the bot help/control records too: purge must drop those.
    // (help first — releasing control would clear the help request.)
    await sc.rpc("help_set", { bot_id: "purgbot", reason: "stuck on a test" });
    await sc.rpc("control_set", { bot_id: "purgbot", held: true });

    // Wait until the debounced save has landed the profile on disk,
    // so profile_removed is deterministic.
    const profileDirPath = path.join(diasHome, "bots", "purgbot", "browser");
    const statePath = path.join(profileDirPath, "storage-state.json");
    if (!(await waitForFile(statePath))) {
      fail(`purgbot never saved ${statePath}`);
    }
    ok("purgbot opened the page, set its marker, and saved its profile");

    const res = await sc.rpc("purge", { bot_id: "purgbot" });
    if (res.purged !== true || res.was_live !== true || res.profile_removed !== true) {
      fail(`purge result should be {purged:true, was_live:true, profile_removed:true}, got ${JSON.stringify(res)}`);
    }
    if (fs.existsSync(profileDirPath)) {
      fail(`profile dir ${profileDirPath} still exists after purge`);
    }
    ok("purge removed the on-disk profile dir and reported was_live/profile_removed");

    const st = await sc.rpc("status", {});
    if (st.bots.some((b) => b.bot_id === "purgbot")) fail("status still lists purgbot as live after purge");
    if (st.cold_bots.includes("purgbot")) fail("status still lists purgbot as cold after purge");
    if (st.help_requests.some((h) => h.bot_id === "purgbot")) fail("status still lists purgbot help request after purge");
    if (st.control_held_bots.includes("purgbot")) fail("status still lists purgbot control after purge");
    ok("status lists purgbot neither live nor cold, with no help/control records");

    // A fresh open of the same id starts clean: no cookie/localStorage.
    snap = await sc.rpc("open", { bot_id: "purgbot", url: `${base}/` });
    if (snap.text.includes("alpha")) {
      fail(`purgbot resurrected its purged state, got: ${snap.text}`);
    }
    ok("a fresh open after purge starts clean (no marker)");

    // Idempotent: purging again, and purging a bot that never
    // existed, both succeed quietly.
    const again = await sc.rpc("purge", { bot_id: "purgbot" });
    if (again.purged !== true) fail(`second purge should succeed, got ${JSON.stringify(again)}`);
    const ghost = await sc.rpc("purge", { bot_id: "never-existed" });
    if (ghost.purged !== true || ghost.was_live !== false || ghost.profile_removed !== false) {
      fail(`purging a nonexistent bot should succeed quietly, got ${JSON.stringify(ghost)}`);
    }
    ok("purge is idempotent (repeat purge + nonexistent bot both succeed)");
    return true;
  } finally {
    await sc.graceful();
  }
}

// --- (b) restart-restore -----------------------------------------------------------
async function testRestartRestore() {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-restart-test-"));
  const env = {
    DIAS_BROWSER_HOT_IDLE_MS: "600000",
    DIAS_BROWSER_WARM_IDLE_MS: "1200000",
  };
  const urlA = `${base}/page-a?set=alpha`;
  const urlB = `${base}/page-b`;
  const profileJson = path.join(diasHome, "bots", "restbot", "browser", "profile.json");

  const first = startSidecar(diasHome, env);
  try {
    let snap;
    try {
      // Page A sets the marker; page B (no set param) is where the
      // bot "leaves" its browser — B becomes the persisted last URL,
      // and only restored storage can make B show the marker.
      snap = await first.rpc("open", { bot_id: "restbot", url: urlA });
      if (!snap.text.includes("alpha")) fail(`page A should show the marker, got: ${snap.text}`);
      snap = await first.rpc("open", { bot_id: "restbot", url: urlB });
      if (!snap.text.includes("alpha")) {
        fail(`page B should show the marker carried by storage, got: ${snap.text}`);
      }
    } catch (e) {
      if (skipIfNoChromium(e)) return false;
      throw e;
    }
    // Wait until the debounced save persists BOTH the storage state
    // and profile.json carrying last_url = page B.
    let persisted = false;
    const deadline = Date.now() + 15_000;
    while (Date.now() < deadline) {
      try {
        const meta = JSON.parse(fs.readFileSync(profileJson, "utf8"));
        if (meta.last_url === urlB) {
          persisted = true;
          break;
        }
      } catch {}
      await sleep(150);
    }
    if (!persisted) fail(`profile.json never persisted last_url=${urlB}`);
    ok("restbot left its browser on page B; storage state + last_url are on disk");
  } finally {
    // HARD kill: no stdin close, no graceful shutdown — the exact
    // scenario that used to lose the bot's place.
    first.killGroup("SIGKILL");
    await sleep(700);
  }

  const second = startSidecar(diasHome, env);
  try {
    // No open: a bare snapshot must rehydrate the bot at page B with
    // its storage state intact.
    const snap = await second.rpc("snapshot", { bot_id: "restbot" });
    if (snap.url !== urlB) {
      fail(`restored snapshot should be at page B (${urlB}), got url: ${snap.url}`);
    }
    if (snap.title !== "lifecycle test") {
      fail(`restored snapshot should carry page B's title, got: ${JSON.stringify(snap.title)}`);
    }
    if (!snap.text.includes("alpha")) {
      fail(`restored page B should show the marker from persisted storage, got: ${snap.text}`);
    }
    ok("after a hard kill + restart, snapshot restored page B with its storage state");

    // Status truth: the live entry names the current page title.
    const st = await second.rpc("status", {});
    const entry = st.bots.find((b) => b.bot_id === "restbot");
    if (!entry) fail("status does not list restbot as live after restore");
    if (entry.title !== "lifecycle test") {
      fail(`status title should be "lifecycle test", got: ${JSON.stringify(entry.title)}`);
    }
    if (entry.last_url !== urlB) {
      fail(`status last_url should be page B, got: ${JSON.stringify(entry.last_url)}`);
    }
    ok("status reports the restored bot with its page title and last_url");
    return true;
  } finally {
    await second.graceful();
  }
}

try {
  const ranA = await testPurge();
  const ranB = ranA ? await testRestartRestore() : false;
  pageServer.close();
  if (ranA && ranB) {
    console.log("\nCOMPUTER LIFECYCLE TEST PASSED");
  }
  process.exit(0);
} catch (e) {
  pageServer.close();
  fail(e && e.message ? e.message : String(e));
}
