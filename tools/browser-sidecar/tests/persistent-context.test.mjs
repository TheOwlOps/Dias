#!/usr/bin/env node
// Integration test for the persistent-context profile engine
// (chromium.launchPersistentContext over a per-bot user-data-dir).
// Drives the REAL server.mjs over stdio JSON-RPC. Proves:
//
//   A. RESTART SURVIVAL OF INDEXEDDB-ONLY STATE (the headline):
//      a token stored ONLY in IndexedDB (no cookie, no
//      localStorage) survives a FULL sidecar process kill
//      (SIGKILL of the whole process group — sidecar + Chromium)
//      and a fresh sidecar incarnation, because the bot's profile
//      is a real Chromium user-data-dir. A session cookie set
//      alongside it also survives: Chromium drops no-expiry
//      cookies when the process closes even with a persistent
//      profile, so this leg additionally proves the derived
//      storage-state.json snapshot + launch-time re-add works.
//
//   B. LEGACY MIGRATION: a bot dir crafted the pre-migration way
//      (only a storage-state.json with a cookie + a localStorage
//      origin, NO profile/ dir) is migrated on first open — the
//      cookie is present and the localStorage value readable on
//      the origin page afterwards; profile.json carries the
//      persistent_migrated_ms stamp; another bot does NOT see the
//      migrated state (isolation is not weakened by migration).
//
// Run with `npm test` in tools/browser-sidecar. Needs a Chromium in
// the Playwright cache (or DIAS_CHROMIUM_PATH). If none can launch,
// the test SKIPS loudly (banner + exit 0) instead of passing
// vacuously.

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

// --- tiny pages -------------------------------------------------------------
// /idb?set=<v>  — writes <v> into IndexedDB ONLY (plus a session
//                 cookie of the same value), then displays both.
// /idb          — displays the IndexedDB value + session cookie.
// /state        — displays document.cookie + localStorage dias_ls.
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname === "/idb") {
    res.end(`<!doctype html><title>idb page</title><body>
<div id="state">STATE pending</div>
<script>
  const v = new URLSearchParams(location.search).get("set");
  function render(idbVal) {
    document.getElementById("state").textContent =
      "STATE idb=[" + (idbVal || "") + "] cookie=[" + document.cookie + "]";
  }
  const openReq = indexedDB.open("dias-persist", 1);
  openReq.onupgradeneeded = () => openReq.result.createObjectStore("kv");
  openReq.onsuccess = () => {
    const db = openReq.result;
    if (v) {
      document.cookie = "dias_sess=" + v + "; path=/";
      const tx = db.transaction("kv", "readwrite");
      tx.objectStore("kv").put(v, "tok");
      tx.oncomplete = () => render(v);
      tx.onerror = () => render("WRITE-ERROR");
    } else {
      const g = db.transaction("kv").objectStore("kv").get("tok");
      g.onsuccess = () => render(g.result || "");
      g.onerror = () => render("READ-ERROR");
    }
  };
  openReq.onerror = () => render("OPEN-ERROR");
</script></body>`);
    return;
  }
  res.end(`<!doctype html><title>state page</title><body>
<div id="state">STATE pending</div>
<script>
  let ls = "";
  try { ls = localStorage.getItem("dias_ls") || ""; } catch (e) {}
  document.getElementById("state").textContent =
    "STATE cookie=[" + document.cookie + "] ls=[" + ls + "]";
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process harness (same shape as computer-lifecycle) -------------
function startSidecar(diasHome, extraEnv = {}) {
  const env = { ...process.env };
  for (const k of ["http_proxy", "https_proxy", "HTTP_PROXY", "HTTPS_PROXY"]) delete env[k];
  Object.assign(env, {
    DIAS_HOME: diasHome,
    DIAS_BROWSER_HOT_IDLE_MS: "600000",
    DIAS_BROWSER_WARM_IDLE_MS: "1200000",
    ...extraEnv,
  });
  // detached: the child leads its own process group, so the restart
  // scenario can SIGKILL the whole group (sidecar + its Chromium)
  // exactly like a hard host kill would strand them.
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
    console.log("so the persistent-context test did NOT run. Not a pass.");
    console.log("==============================================================");
    return true;
  }
  return false;
}

// Poll `snapshot` until its text contains `needle` (IndexedDB reads
// are async inside the page; the first snapshot can beat them).
async function snapshotUntil(rpc, botId, needle, timeoutMs = 12_000) {
  const deadline = Date.now() + timeoutMs;
  let snap = null;
  while (Date.now() < deadline) {
    snap = await rpc("snapshot", { bot_id: botId });
    if (snap.text.includes(needle)) return snap;
    await sleep(200);
  }
  return snap;
}

// --- A. IndexedDB + session cookie survive a full sidecar restart ------------
async function testRestartSurvival() {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-persist-test-"));
  const TOKEN = "idb-token-7f3a";
  const first = startSidecar(diasHome);
  try {
    let snap;
    try {
      snap = await first.rpc("open", { bot_id: "idbbot", url: `${base}/idb?set=${TOKEN}` });
    } catch (e) {
      if (skipIfNoChromium(e)) return false;
      throw e;
    }
    snap = await snapshotUntil(first.rpc, "idbbot", `idb=[${TOKEN}]`);
    if (!snap.text.includes(`idb=[${TOKEN}]`)) {
      fail(`the IndexedDB write never landed, got: ${snap.text}`);
    }
    if (!snap.text.includes(`dias_sess=${TOKEN}`)) {
      fail(`the session cookie was not set, got: ${snap.text}`);
    }
    // Leave the bot on the READ page (no ?set=): after the restart
    // the rehydration target must be this page, so a surviving
    // token can only come from storage, never from a re-write.
    snap = await first.rpc("open", { bot_id: "idbbot", url: `${base}/idb` });
    snap = await snapshotUntil(first.rpc, "idbbot", `idb=[${TOKEN}]`);
    if (!snap.text.includes(`idb=[${TOKEN}]`)) {
      fail(`the read page does not show the IndexedDB token, got: ${snap.text}`);
    }
    ok("bot stored its token in IndexedDB only (+ a session cookie)");

    // The derived snapshot must be on disk carrying the session
    // cookie as a session cookie (expires -1) — it is the restore
    // source for the cookie leg after the kill.
    const statePath = path.join(diasHome, "bots", "idbbot", "browser", "storage-state.json");
    const deadline = Date.now() + 15_000;
    let snapState = null;
    while (Date.now() < deadline) {
      try {
        snapState = JSON.parse(fs.readFileSync(statePath, "utf8"));
        break;
      } catch {
        await sleep(150);
      }
    }
    if (!snapState) fail(`derived snapshot ${statePath} never landed`);
    const sess = (snapState.cookies || []).find((c) => c.name === "dias_sess");
    if (!sess || !(sess.expires <= 0)) {
      fail(`derived snapshot should carry dias_sess as a session cookie, got: ${JSON.stringify(sess)}`);
    }
    if (!fs.existsSync(path.join(diasHome, "bots", "idbbot", "browser", "profile"))) {
      fail("the persistent profile dir was not created");
    }
    ok("derived snapshot carries the session cookie; profile dir exists on disk");
  } finally {
    // HARD kill of the whole group: no graceful close anywhere.
    first.killGroup("SIGKILL");
    await sleep(700);
  }

  const second = startSidecar(diasHome);
  try {
    // A bare snapshot rehydrates at the persisted last URL (/idb).
    const snap = await snapshotUntil(second.rpc, "idbbot", `idb=[${TOKEN}]`);
    if (!snap || !snap.text.includes(`idb=[${TOKEN}]`)) {
      fail(
        `IndexedDB token should survive a full sidecar restart, got: ${snap && snap.text}`
      );
    }
    ok("IndexedDB-only token survived a full sidecar process restart");
    if (!snap.text.includes(`dias_sess=${TOKEN}`)) {
      fail(`session cookie should be restored after restart, got: ${snap.text}`);
    }
    ok("session cookie restored after restart (derived-snapshot re-add)");
    return true;
  } finally {
    await second.graceful();
  }
}

// --- B. legacy storage-state migration ---------------------------------------
async function testLegacyMigration() {
  const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-migrate-test-"));
  // Craft the pre-migration profile by hand: ONLY storage-state.json.
  const browserDir = path.join(diasHome, "bots", "legacybot", "browser");
  fs.mkdirSync(browserDir, { recursive: true });
  const legacy = {
    cookies: [
      {
        name: "dias_legacy",
        value: "fromstate",
        domain: "127.0.0.1",
        path: "/",
        expires: Math.floor(Date.now() / 1000) + 365 * 24 * 3600,
        httpOnly: false,
        secure: false,
        sameSite: "Lax",
      },
    ],
    origins: [
      {
        origin: base,
        localStorage: [{ name: "dias_ls", value: "fromstate" }],
      },
    ],
  };
  fs.writeFileSync(path.join(browserDir, "storage-state.json"), JSON.stringify(legacy));

  const sc = startSidecar(diasHome);
  try {
    let snap;
    try {
      snap = await sc.rpc("open", { bot_id: "legacybot", url: `${base}/state` });
    } catch (e) {
      if (skipIfNoChromium(e)) return false;
      throw e;
    }
    if (!snap.text.includes("dias_legacy=fromstate")) {
      fail(`migrated cookie missing on the origin page, got: ${snap.text}`);
    }
    if (!snap.text.includes("ls=[fromstate]")) {
      fail(`migrated localStorage missing on the origin page, got: ${snap.text}`);
    }
    ok("legacy bot migrated: cookie + localStorage present on first open");

    if (!fs.existsSync(path.join(browserDir, "profile"))) {
      fail("migration did not create the persistent profile dir");
    }
    const meta = JSON.parse(fs.readFileSync(path.join(browserDir, "profile.json"), "utf8"));
    if (typeof meta.persistent_migrated_ms !== "number") {
      fail(`profile.json should carry the migration stamp, got: ${JSON.stringify(meta)}`);
    }
    ok("profile dir created and profile.json stamped persistent_migrated_ms");

    // Isolation after migration: a different bot sees none of it.
    snap = await sc.rpc("open", { bot_id: "freshbot", url: `${base}/state` });
    if (snap.text.includes("fromstate")) {
      fail(`freshbot leaked legacybot's migrated state, got: ${snap.text}`);
    }
    ok("another bot does not see the migrated state (isolation intact)");
    return true;
  } finally {
    await sc.graceful();
  }
}

try {
  const ranA = await testRestartSurvival();
  const ranB = ranA ? await testLegacyMigration() : false;
  pageServer.close();
  if (ranA && ranB) {
    console.log("\nPERSISTENT CONTEXT TEST PASSED");
  }
  process.exit(0);
} catch (e) {
  pageServer.close();
  fail(e && e.message ? e.message : String(e));
}
