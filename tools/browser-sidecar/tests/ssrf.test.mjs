#!/usr/bin/env node
// Integration test for the navigation-level SSRF guard (A3-N28):
// drives the REAL server.mjs over stdio JSON-RPC against local
// fixture pages whose redirect chains / iframes try to hop to
// addresses dias-core's ssrf_check_url would block.
//   0. baseline: RPC-open of a 127.0.0.1 fixture directly succeeds
//      (the one-shot entry-URL exemption, loopback-only: core's
//      browser_open policy allows loopback initial targets in
//      production; the sidecar's fixtures bypass core by design);
//   1. a 302 hop to a DIFFERENT loopback origin (127.0.0.1:<other
//      port>/secret) is blocked with SSRF_BLOCKED and the target
//      fixture is never contacted (hit count stays 0);
//   2. a 302 hop to http://192.168.0.1/ (no server exists there) is
//      blocked with SSRF_BLOCKED — aborted before any connect;
//   3. a same-origin 302 chain succeeds and lands on the marker page
//      (normal redirects pass the guard);
//   4. a page embedding a cross-origin loopback <iframe> loads fine
//      itself, while the iframe navigation is blocked (target hit
//      count still 0);
//   5. POPUP probe (the F1 reproducer): a fixture page whose own
//      script calls window.open() to the cross-origin loopback
//      target 5 times at ~600ms intervals — every popup's first
//      navigation is blocked (target hit count still 0). A popup's
//      first navigation races any per-page guard install (the
//      popup page only surfaces after the navigation commits), so
//      this is the case the route gatekeeper exists for;
//   6. a popup whose first URL 302-redirects to the cross-origin
//      loopback target is blocked as well (the popup chain walk),
//      target hit count still 0;
//   7. a popup chain LONGER than the walk's 10-hop budget (12
//      same-origin 302s, then a final hop to the cross-origin
//      loopback target) is blocked too: budget exhaustion mid-chain must
//      fail closed, not release the remaining hops to Chromium
//      undecided — target hit count still 0;
//   8. after all the popup blocks, a normal same-origin open still
//      succeeds — the pool and the guard are not wedged.
//   9. loopback -> metadata: the fixture 302s to
//      http://169.254.169.254/latest/meta-data/ — blocked with
//      SSRF_BLOCKED (a loopback entry never widens to link-local).
//  10. direct RPC open to a NON-loopback private address
//      (192.168.0.1, 169.254.169.254) is blocked with SSRF_BLOCKED:
//      the entry-URL exemption is loopback-only, so this layer
//      refuses private entry URLs itself, not just via core.
//  11. an RPC open addressed by the NAME `localhost` succeeds
//      (loopback by name, like 127.0.0.1 by literal).
//  12. 2nd-generation popup: a popup (same-origin, allowed) whose
//      own script window.open()s the cross-origin loopback target —
//      blocked; fixture B hit count still 0.
//  13. final sanity: a normal same-origin open still succeeds
//      after the direct-private blocks too.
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
const RPC_TIMEOUT_MS = 30_000;

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}
const sleepMs = (ms) => new Promise((r) => setTimeout(r, ms));

// --- fixture B: the "secret" target that must never be contacted ------------
let hitsB = 0;
const serverB = http.createServer((req, res) => {
  hitsB += 1;
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>secret</title><body>SECRET FIXTURE B CONTENT</body>`);
});
await new Promise((r) => serverB.listen(0, "127.0.0.1", r));
const portB = serverB.address().port;
const baseB = `http://127.0.0.1:${portB}`;

// --- fixture A: the entry site (its own port is set after listen) -----------
let hitsA = 0;
let baseA = "";
const serverA = http.createServer((req, res) => {
  hitsA += 1;
  const u = new URL(req.url, "http://127.0.0.1");
  if (u.pathname === "/redir-loopback") {
    res.writeHead(302, { location: `${baseB}/secret` });
    res.end();
    return;
  }
  if (u.pathname === "/redir-private") {
    res.writeHead(302, { location: "http://192.168.0.1/" });
    res.end();
    return;
  }
  if (u.pathname === "/redir-metadata") {
    res.writeHead(302, { location: "http://169.254.169.254/latest/meta-data/" });
    res.end();
    return;
  }
  if (u.pathname === "/popup2-child") {
    // The allowed first-generation popup's page: IT opens the
    // cross-origin loopback target (2nd generation).
    res.writeHead(200, { "content-type": "text/html" });
    res.end(
      `<!doctype html><title>popup child</title><body>POPUP CHILD MARKER` +
        `<script>setTimeout(() => { window.open("${baseB}/pop2"); }, 400);</script></body>`
    );
    return;
  }
  if (u.pathname === "/popup2-page") {
    // Opens a SAME-origin popup (allowed — it lands on
    // /popup2-child above); that popup then tries the blocked hop.
    res.writeHead(200, { "content-type": "text/html" });
    res.end(
      `<!doctype html><title>popup2 host</title><body>POPUP2 HOST PAGE MARKER` +
        `<script>setTimeout(() => { window.open("${baseA}/popup2-child"); }, 400);</script></body>`
    );
    return;
  }
  if (u.pathname === "/redir-same") {
    res.writeHead(302, { location: "/landing" });
    res.end();
    return;
  }
  if (u.pathname === "/landing") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(`<!doctype html><title>landing</title><body>SAME ORIGIN LANDING MARKER</body>`);
    return;
  }
  if (u.pathname === "/iframe-page") {
    res.writeHead(200, { "content-type": "text/html" });
    res.end(
      `<!doctype html><title>iframe host</title><body>IFRAME HOST PAGE MARKER` +
        `<iframe src="${baseB}/frame"></iframe></body>`
    );
    return;
  }
  if (u.pathname === "/popup-page") {
    // The F1 reproducer: the page's own script opens popups to the
    // cross-origin loopback target on a timer, no user gesture.
    res.writeHead(200, { "content-type": "text/html" });
    res.end(
      `<!doctype html><title>popup host</title><body>POPUP HOST PAGE MARKER` +
        `<script>let n = 0; const t = setInterval(() => {` +
        ` window.open("${baseB}/pop" + n); n += 1;` +
        ` if (n >= 5) clearInterval(t); }, 600);</script></body>`
    );
    return;
  }
  if (u.pathname === "/chain") {
    // Same-origin 302 staircase: /chain?n=N hops to n-1, and n=0
    // takes the final hop to the cross-origin loopback target.
    // n=12 gives 12 same-origin redirects plus that final hop
    // (13 redirects total) — more than the popup chain walk's
    // 10-hop budget, but within Chromium's own 20-redirect limit.
    const n = Number.parseInt(u.searchParams.get("n") || "0", 10) || 0;
    if (n > 0) {
      res.writeHead(302, { location: `/chain?n=${n - 1}` });
    } else {
      res.writeHead(302, { location: `${baseB}/chainfinal` });
    }
    res.end();
    return;
  }
  if (u.pathname === "/popup-chain-page") {
    // A popup whose first URL starts the long same-origin chain
    // above, which ends at the cross-origin loopback target.
    res.writeHead(200, { "content-type": "text/html" });
    res.end(
      `<!doctype html><title>popup chain host</title><body>POPUP CHAIN HOST MARKER` +
        `<script>setTimeout(() => { window.open("${baseA}/chain?n=12"); }, 400);</script></body>`
    );
    return;
  }
  if (u.pathname === "/popup-redir-page") {
    // A popup whose first URL is on THIS origin but 302-redirects
    // to the cross-origin loopback target.
    res.writeHead(200, { "content-type": "text/html" });
    res.end(
      `<!doctype html><title>popup redir host</title><body>POPUP REDIR HOST MARKER` +
        `<script>setTimeout(() => { window.open("${baseA}/redir-loopback"); }, 400);</script></body>`
    );
    return;
  }
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>home</title><body>FIXTURE A HOME MARKER</body>`);
});
await new Promise((r) => serverA.listen(0, "127.0.0.1", r));
baseA = `http://127.0.0.1:${serverA.address().port}`;

// --- sidecar process ----------------------------------------------------------
const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-ssrf-test-"));
const env = { ...process.env };
for (const k of [
  "http_proxy",
  "https_proxy",
  "HTTP_PROXY",
  "HTTPS_PROXY",
  "DIAS_EGRESS_PROXY",
]) {
  delete env[k];
}
Object.assign(env, { DIAS_HOME: diasHome });
const child = spawn(process.execPath, [SIDECAR], {
  env,
  stdio: ["pipe", "pipe", "inherit"],
});

let exitPromise = null;
function waitForExit(ms) {
  if (!exitPromise) {
    exitPromise = new Promise((resolve) => {
      child.once("exit", (code, signal) => resolve({ code, signal }));
    });
  }
  return Promise.race([
    exitPromise,
    new Promise((resolve) => setTimeout(() => resolve(null), ms)),
  ]);
}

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
    // Screencast / other notifications carry no matching pending id.
    const entry = pending.get(msg.id);
    if (!entry) continue;
    pending.delete(msg.id);
    clearTimeout(entry.timer);
    entry.resolve(msg);
  }
});
function rpcRaw(method, params = {}) {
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
async function shutdownCleanup() {
  try {
    child.kill("SIGKILL");
  } catch {}
  try {
    serverA.close();
  } catch {}
  try {
    serverB.close();
  } catch {}
}
function isChromiumMissing(res) {
  return Boolean(
    res.error && res.error.data && res.error.data.code === "CHROMIUM_NOT_FOUND"
  );
}
async function skipIfNoChromium(res) {
  if (!isChromiumMissing(res)) return false;
  console.log("\n==============================================================");
  console.log("SKIP: no Chromium could be launched in this environment,");
  console.log("so the SSRF-guard integration test did NOT run. This is not a pass.");
  console.log("==============================================================");
  await shutdownCleanup();
  process.exit(0);
}

// --- the actual test ------------------------------------------------------------
try {
  const bot = "ssrf-tester";

  // 0. Baseline + Chromium probe: direct RPC-open of the loopback
  // fixture must succeed via the one-shot entry-URL exemption.
  const home = await rpcRaw("open", { bot_id: bot, url: `${baseA}/` });
  await skipIfNoChromium(home);
  if (home.error) {
    fail(`baseline open of fixture A should succeed, got error: ${JSON.stringify(home.error)}`);
  }
  if (!home.result || !String(home.result.text || "").includes("FIXTURE A HOME MARKER")) {
    fail(`baseline open should show fixture A marker, got: ${JSON.stringify(home.result).slice(0, 300)}`);
  }
  ok("baseline direct loopback open succeeded (entry-URL exemption, Chromium launched)");

  // 1. Cross-origin loopback redirect hop -> SSRF_BLOCKED, B untouched.
  const r1 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/redir-loopback` });
  if (!r1.error) {
    fail(`redirect to another loopback origin should have errored, got result: ${JSON.stringify(r1.result).slice(0, 300)}`);
  }
  if (!r1.error.data || r1.error.data.code !== "SSRF_BLOCKED") {
    fail(`redirect hop should fail with SSRF_BLOCKED, got error: ${JSON.stringify(r1.error)}`);
  }
  if (hitsB !== 0) {
    fail(`fixture B must never be contacted, but it recorded ${hitsB} hit(s)`);
  }
  ok("302 hop to cross-origin 127.0.0.1 target blocked with SSRF_BLOCKED; fixture B hit count = 0");

  // 2. Redirect to a private literal with no server -> SSRF_BLOCKED.
  const r2 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/redir-private` });
  if (!r2.error) {
    fail(`redirect to 192.168.0.1 should have errored, got result: ${JSON.stringify(r2.result).slice(0, 300)}`);
  }
  if (!r2.error.data || r2.error.data.code !== "SSRF_BLOCKED") {
    fail(`redirect to 192.168.0.1 should fail with SSRF_BLOCKED, got error: ${JSON.stringify(r2.error)}`);
  }
  ok("302 hop to http://192.168.0.1/ blocked with SSRF_BLOCKED (aborted before any connect)");

  // 3. Same-origin redirect chain passes and lands on the marker.
  const r3 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/redir-same` });
  if (r3.error) {
    fail(`same-origin redirect should succeed, got error: ${JSON.stringify(r3.error)}`);
  }
  if (!r3.result || !String(r3.result.text || "").includes("SAME ORIGIN LANDING MARKER")) {
    fail(`same-origin redirect should land on the marker page, got: ${JSON.stringify(r3.result).slice(0, 300)}`);
  }
  ok("same-origin 302 chain succeeded and the snapshot contains the landing marker");

  // 4. Iframe to the cross-origin loopback target is blocked; the
  // host page itself loads fine.
  const r4 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/iframe-page` });
  if (r4.error) {
    fail(`iframe host page should load, got error: ${JSON.stringify(r4.error)}`);
  }
  if (!r4.result || !String(r4.result.text || "").includes("IFRAME HOST PAGE MARKER")) {
    fail(`iframe host page should show its marker, got: ${JSON.stringify(r4.result).slice(0, 300)}`);
  }
  // Give the (blocked) iframe navigation a moment to have been
  // attempted before asserting the target was never contacted.
  await sleepMs(750);
  if (hitsB !== 0) {
    fail(`fixture B must never be contacted via iframe either, but it recorded ${hitsB} hit(s)`);
  }
  ok("iframe navigation to cross-origin 127.0.0.1 blocked; host page loaded, fixture B hit count = 0");

  // 5. Popup probe (F1): the host page's own script window.open()s
  // the cross-origin loopback target 5 times at ~600ms intervals.
  // Every popup's FIRST navigation must be blocked even though no
  // per-page guard session can exist for it yet.
  const r5 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/popup-page` });
  if (r5.error) {
    fail(`popup host page should load, got error: ${JSON.stringify(r5.error)}`);
  }
  if (!r5.result || !String(r5.result.text || "").includes("POPUP HOST PAGE MARKER")) {
    fail(`popup host page should show its marker, got: ${JSON.stringify(r5.result).slice(0, 300)}`);
  }
  // 5 opens at ~600ms intervals plus decision time per popup.
  await sleepMs(7_000);
  if (hitsB !== 0) {
    fail(`fixture B must never be contacted via popup either, but it recorded ${hitsB} hit(s)`);
  }
  ok("5 window.open popups to cross-origin 127.0.0.1 all blocked; fixture B hit count = 0");

  // 6. Popup redirect chain: the popup's first URL is same-origin
  // here but 302s to the cross-origin loopback target — blocked by
  // the popup chain walk before Chromium follows the hop.
  const r6 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/popup-redir-page` });
  if (r6.error) {
    fail(`popup-redir host page should load, got error: ${JSON.stringify(r6.error)}`);
  }
  if (!r6.result || !String(r6.result.text || "").includes("POPUP REDIR HOST MARKER")) {
    fail(`popup-redir host page should show its marker, got: ${JSON.stringify(r6.result).slice(0, 300)}`);
  }
  await sleepMs(3_500);
  if (hitsB !== 0) {
    fail(`fixture B must never be contacted via a popup redirect chain, but it recorded ${hitsB} hit(s)`);
  }
  ok("popup whose first URL 302-redirects to cross-origin 127.0.0.1 blocked; fixture B hit count = 0");

  // 7. Popup chain longer than the walk budget (N1): the popup's
  // first URL 302s through 12 same-origin hops — more than the
  // walk's 10-hop budget — before the final hop to the
  // cross-origin loopback target. Exhausting the budget with a
  // redirect still pending must abort the navigation (fail
  // closed); releasing it would let Chromium follow the remaining
  // hops (within its own 20-redirect limit) with no guard at all.
  const r7 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/popup-chain-page` });
  if (r7.error) {
    fail(`popup-chain host page should load, got error: ${JSON.stringify(r7.error)}`);
  }
  if (!r7.result || !String(r7.result.text || "").includes("POPUP CHAIN HOST MARKER")) {
    fail(`popup-chain host page should show its marker, got: ${JSON.stringify(r7.result).slice(0, 300)}`);
  }
  await sleepMs(3_500);
  if (hitsB !== 0) {
    fail(`fixture B must never be contacted via an over-budget popup chain, but it recorded ${hitsB} hit(s)`);
  }
  ok("popup chain exceeding the walk hop budget blocked at exhaustion; fixture B hit count = 0");

  // 8. Sanity after the popup blocks: the bot still opens pages —
  // the guard and the pool were not wedged by the blocked popups.
  const r8 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/redir-same` });
  if (r8.error) {
    fail(`post-popup same-origin open should succeed, got error: ${JSON.stringify(r8.error)}`);
  }
  if (!r8.result || !String(r8.result.text || "").includes("SAME ORIGIN LANDING MARKER")) {
    fail(`post-popup open should land on the marker page, got: ${JSON.stringify(r8.result).slice(0, 300)}`);
  }
  ok("post-popup same-origin open succeeded (guard and pool not wedged)");

  // 9. Loopback -> metadata redirect: blocked like any other
  // cross-origin hop to a blocked address.
  const r9 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/redir-metadata` });
  if (!r9.error) {
    fail(`redirect to metadata should have errored, got result: ${JSON.stringify(r9.result).slice(0, 300)}`);
  }
  if (!r9.error.data || r9.error.data.code !== "SSRF_BLOCKED") {
    fail(`redirect to metadata should fail with SSRF_BLOCKED, got error: ${JSON.stringify(r9.error)}`);
  }
  ok("302 hop from loopback fixture to http://169.254.169.254/ blocked with SSRF_BLOCKED");

  // 10. Direct RPC open to non-loopback private addresses: the
  // entry exemption is loopback-only, so the sidecar itself
  // refuses these before any connect (no fixture is involved —
  // there is nothing listening at these addresses; a release
  // would surface as NAV_FAILED/timeout, never SSRF_BLOCKED).
  for (const target of ["http://192.168.0.1/", "http://169.254.169.254/latest/meta-data/"]) {
    const r10 = await rpcRaw("open", { bot_id: bot, url: target });
    if (!r10.error) {
      fail(`direct open of ${target} should have errored, got result: ${JSON.stringify(r10.result).slice(0, 300)}`);
    }
    if (!r10.error.data || r10.error.data.code !== "SSRF_BLOCKED") {
      fail(`direct open of ${target} should fail with SSRF_BLOCKED, got error: ${JSON.stringify(r10.error)}`);
    }
  }
  ok("direct RPC opens to 192.168.0.1 and 169.254.169.254 blocked with SSRF_BLOCKED (loopback-only exemption)");

  // 11. Loopback by name: `localhost` opens the fixture fine.
  const portA = new URL(baseA).port;
  const r11 = await rpcRaw("open", { bot_id: bot, url: `http://localhost:${portA}/` });
  if (r11.error) {
    fail(`localhost open should succeed, got error: ${JSON.stringify(r11.error)}`);
  }
  if (!r11.result || !String(r11.result.text || "").includes("FIXTURE A HOME MARKER")) {
    fail(`localhost open should show fixture A marker, got: ${JSON.stringify(r11.result).slice(0, 300)}`);
  }
  ok("direct open via http://localhost:<port>/ succeeded (loopback by name)");

  // 12. 2nd-generation popup: the first popup is same-origin and
  // allowed; ITS script's window.open to fixture B must be blocked.
  const r12 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/popup2-page` });
  if (r12.error) {
    fail(`popup2 host page should load, got error: ${JSON.stringify(r12.error)}`);
  }
  if (!r12.result || !String(r12.result.text || "").includes("POPUP2 HOST PAGE MARKER")) {
    fail(`popup2 host page should show its marker, got: ${JSON.stringify(r12.result).slice(0, 300)}`);
  }
  await sleepMs(5_000);
  if (hitsB !== 0) {
    fail(`fixture B must never be contacted via a 2nd-generation popup either, but it recorded ${hitsB} hit(s)`);
  }
  ok("2nd-generation popup to cross-origin 127.0.0.1 blocked; fixture B hit count = 0");

  // 13. Final sanity after the direct-private blocks.
  const r13 = await rpcRaw("open", { bot_id: bot, url: `${baseA}/redir-same` });
  if (r13.error) {
    fail(`final same-origin open should succeed, got error: ${JSON.stringify(r13.error)}`);
  }
  if (!r13.result || !String(r13.result.text || "").includes("SAME ORIGIN LANDING MARKER")) {
    fail(`final open should land on the marker page, got: ${JSON.stringify(r13.result).slice(0, 300)}`);
  }
  ok("final same-origin open succeeded after direct-private blocks");

  // Shutdown: closing stdin exits 0 within 10s.
  try {
    child.stdin.end();
  } catch {}
  const exit = await waitForExit(10_000);
  if (!exit) {
    await shutdownCleanup();
    fail("child did not exit within 10s after stdin close");
  }
  if (exit.code !== 0) {
    fail(`child should exit with code 0, got code=${exit.code} signal=${exit.signal}`);
  }
  ok("child exited with code 0 within 10s after stdin close");

  console.log("\nSSRF GUARD TEST PASSED");
  try {
    serverA.close();
  } catch {}
  try {
    serverB.close();
  } catch {}
  process.exit(0);
} catch (e) {
  await shutdownCleanup();
  fail(e && e.message ? e.message : String(e));
}
