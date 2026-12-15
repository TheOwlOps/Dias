#!/usr/bin/env node
// Phase 5 — typed-password consent signal (DESIGN-SIGNAL §1b/§3).
// Drives the REAL server.mjs over stdio JSON-RPC against a local
// login fixture and proves:
//   a. type into a password field WITHOUT a prior classify_refs is
//      refused with PASSWORD_CONSENT_REQUIRED and dispatches ZERO
//      input (field stays empty, 0 input events);
//   b. classify_refs verdicts: password -> "password", username and
//      OTP (autocomplete=one-time-code) -> "other"; after classify,
//      typing the password lands;
//   c. typing the username WITHOUT classify lands (untouched);
//   d. typing the OTP field without classify lands (never gated);
//   e. toggle race: a field classified "other" that the page then
//      flips to type=password is refused at dispatch time;
//   f. perception-generation invalidation: a classify record made
//      before a hold->release cycle no longer authorizes the fill;
//      re-classify restores it;
//   g. batch type [username, password] without classify: username
//      lands, the password entry is ok:false with
//      PASSWORD_CONSENT_REQUIRED, the field stays empty;
//   h. classify_refs for a bot with no live page answers
//      live_page:false / unknown+no_live_page and does NOT hydrate
//      the bot (status shows no live/cold entry for it).
//   i. N1 regression: a field authored type="PASSWORD" (uppercase)
//      classifies password and fills after classify, but its filled
//      value must NOT appear in any snapshot element entry (the
//      snapshot omission uses the live type property, lowercased —
//      not the case-sensitive attribute); a plain text field on the
//      same page keeps surfacing its value.
//   j. N2 regression: a classify record is bound to the page URL it
//      was made on. Classify ref e2=password on page A, navigate to
//      page B where e2 is a DIFFERENT password field, then a direct
//      type with no fresh classify is refused (field empty, 0 input
//      events); classify on page B makes the same type land.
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
const BOT = "consentbot";
const GHOST = "consent-ghost";
const PASSWORD_TEXT = "TypedPass!42";

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}

// --- login fixture ----------------------------------------------------------
// Per-field input-event counters + values are mirrored into #readout
// on every input event, so snapshots (whose text carries the readout)
// prove exactly what was dispatched to each field.
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  if (req.url === "/pageA" || req.url === "/pageB") {
    // N2 fixtures: two pages whose ref namespaces collide — on both,
    // e1 is a text field and e2 is a password field, but they are
    // DIFFERENT fields on different URLs. Each page mirrors its
    // password field's input-event count + value into #readout.
    const p = req.url === "/pageA" ? "A" : "B";
    res.end(`<!doctype html><title>page ${p}</title><body>
<form>
  <p><input id="${p}-text" type="text" aria-label="${p} text"></p>
  <p><input id="${p}-pass" type="password" aria-label="${p} password" autocomplete="current-password"></p>
</form>
<div id="readout">pending</div>
<script>
  let n = 0;
  const el = document.getElementById("${p}-pass");
  function sync() {
    document.getElementById("readout").textContent =
      "EVENTS=" + n + " VALUE=[" + el.value + "]";
  }
  el.addEventListener("input", () => { n += 1; sync(); });
  sync();
</script></body>`);
    return;
  }
  if (req.url.startsWith("/upper")) {
    // N1 fixture: the password field's type ATTRIBUTE is authored
    // uppercase. The live DOM property normalizes to "password",
    // but a case-sensitive attribute compare does not.
    res.end(`<!doctype html><title>upper login</title><body>
<form id="upper-login">
  <p><input id="upper-user" type="text" aria-label="Upper user"></p>
  <p><input id="upper-pass" type="PASSWORD" aria-label="Upper password" autocomplete="current-password"></p>
</form></body>`);
    return;
  }
  res.end(`<!doctype html><title>consent login</title><body>
<form id="login">
  <p><input id="username" type="text" aria-label="Username" autocomplete="username"></p>
  <p><input id="password" type="password" aria-label="Password" autocomplete="current-password"></p>
  <p><input id="otp" type="text" aria-label="One-time code" autocomplete="one-time-code"></p>
  <p><input id="toggle" type="text" aria-label="Toggle field"></p>
</form>
<button id="flip" type="button">Flip toggle</button>
<div id="readout">pending</div>
<script>
  const counts = { username: 0, password: 0, otp: 0, toggle: 0 };
  function sync() {
    const v = (id) => document.getElementById(id).value;
    document.getElementById("readout").textContent =
      "C u=" + counts.username + " p=" + counts.password + " o=" + counts.otp + " t=" + counts.toggle +
      " V u=[" + v("username") + "] p=[" + v("password") + "] o=[" + v("otp") + "] t=[" + v("toggle") + "]";
  }
  for (const id of ["username", "password", "otp", "toggle"]) {
    document.getElementById(id).addEventListener("input", () => { counts[id] += 1; sync(); });
  }
  document.getElementById("flip").addEventListener("click", () => {
    document.getElementById("toggle").type = "password";
  });
  sync();
</script></body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process --------------------------------------------------------
const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-consent-type-test-"));
const env = { ...process.env };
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
    if (msg.method === "frame") continue;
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
function readout(snap) {
  const cm = /C u=(\d+) p=(\d+) o=(\d+) t=(\d+)/.exec(snap.text);
  const vm = /V u=\[([^\]]*)\] p=\[([^\]]*)\] o=\[([^\]]*)\] t=\[([^\]]*)\]/.exec(snap.text);
  if (!cm || !vm) fail(`readout missing from snapshot text: ${snap.text.slice(0, 300)}`);
  return {
    counts: { u: +cm[1], p: +cm[2], o: +cm[3], t: +cm[4] },
    values: { u: vm[1], p: vm[2], o: vm[3], t: vm[4] },
  };
}
function expectCode(err, code, what) {
  if (!err || !err.data || err.data.code !== code) {
    fail(`${what} should be refused with ${code}, got ${JSON.stringify(err)}`);
  }
}

// --- the actual test ----------------------------------------------------------
try {
  let snap;
  try {
    snap = await rpc("open", { bot_id: BOT, url: `${base}/login` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the consent-type integration test did NOT run.");
      console.log("This is not a pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  ok("setup: opened the login fixture");

  // (h) classify_refs with no live page: no hydration. (Run early,
  // while the ghost bot has certainly never browsed.)
  const ghost = await rpc("classify_refs", { bot_id: GHOST, refs: ["e1", "e2"] });
  if (ghost.live_page !== false) fail(`ghost classify should report live_page:false, got ${JSON.stringify(ghost)}`);
  if (!Array.isArray(ghost.fields) || ghost.fields.length !== 2) {
    fail(`ghost classify should return one entry per ref, got ${JSON.stringify(ghost.fields)}`);
  }
  for (const f of ghost.fields) {
    if (f.class !== "unknown" || f.reason !== "no_live_page") {
      fail(`ghost field should be unknown/no_live_page, got ${JSON.stringify(f)}`);
    }
  }
  const status = await rpc("status", {});
  if ((status.bots || []).some((b) => b.bot_id === GHOST)) {
    fail("classify_refs hydrated the ghost bot (it appears in status.bots)");
  }
  if ((status.cold_bots || []).includes(GHOST)) {
    fail("classify_refs created a profile for the ghost bot (it appears in cold_bots)");
  }
  ok("(h) classify_refs with no page open -> live_page:false, bot NOT hydrated");

  const userRef = refFor(snap, "Username");
  const passRef = refFor(snap, "Password");
  const otpRef = refFor(snap, "One-time code");

  // (a) type password WITHOUT classify -> refused, zero input.
  let err = await rpcErr("type", { bot_id: BOT, ref: passRef, text: PASSWORD_TEXT });
  expectCode(err, "PASSWORD_CONSENT_REQUIRED", "(a) type password without classify");
  snap = await rpc("snapshot", { bot_id: BOT });
  let ro = readout(snap);
  if (ro.values.p !== "" || ro.counts.p !== 0) {
    fail(`(a) refused password fill must dispatch zero input, readout: ${JSON.stringify(ro)}`);
  }
  ok("(a) password type without classify refused; field empty, 0 input events");

  // (c) type username WITHOUT classify -> lands (untouched).
  snap = await rpc("type", { bot_id: BOT, ref: refFor(snap, "Username"), text: "alice" });
  ro = readout(snap);
  if (ro.values.u !== "alice" || ro.counts.u === 0) {
    fail(`(c) username type without classify should land, readout: ${JSON.stringify(ro)}`);
  }
  ok("(c) username type without classify lands");

  // (d) type OTP without classify -> lands (never gated).
  snap = await rpc("type", { bot_id: BOT, ref: refFor(snap, "One-time code"), text: "123456" });
  ro = readout(snap);
  if (ro.values.o !== "123456" || ro.counts.o === 0) {
    fail(`(d) OTP type without classify should land, readout: ${JSON.stringify(ro)}`);
  }
  ok("(d) OTP type without classify lands");

  // (b) classify verdicts, then the password type lands.
  const cls = await rpc("classify_refs", {
    bot_id: BOT,
    refs: [refFor(snap, "Username"), refFor(snap, "Password"), refFor(snap, "One-time code")],
  });
  if (cls.live_page !== true) fail(`(b) classify should report live_page:true, got ${JSON.stringify(cls)}`);
  if (typeof cls.url !== "string" || !cls.url.includes("/login")) {
    fail(`(b) classify should carry the page url, got ${JSON.stringify(cls.url)}`);
  }
  const byRef = new Map(cls.fields.map((f) => [f.ref, f]));
  const cUser = byRef.get(refFor(snap, "Username"));
  const cPass = byRef.get(refFor(snap, "Password"));
  const cOtp = byRef.get(refFor(snap, "One-time code"));
  if (!cUser || cUser.class !== "other") fail(`(b) username should classify other, got ${JSON.stringify(cUser)}`);
  if (!cPass || cPass.class !== "password") fail(`(b) password should classify password, got ${JSON.stringify(cPass)}`);
  if (!cOtp || cOtp.class !== "other") fail(`(b) OTP should classify other (never gated), got ${JSON.stringify(cOtp)}`);
  ok("(b) classify verdicts: password=password, username=other, OTP=other");
  snap = await rpc("type", { bot_id: BOT, ref: refFor(snap, "Password"), text: PASSWORD_TEXT });
  ro = readout(snap);
  if (ro.values.p !== PASSWORD_TEXT || ro.counts.p === 0) {
    fail(`(b) password type after classify should land, readout: ${JSON.stringify(ro)}`);
  }
  ok("(b) password type after classify lands");

  // (e) toggle race: classified "other", page flips it to password,
  // dispatch must refuse.
  const clsT = await rpc("classify_refs", { bot_id: BOT, refs: [refFor(snap, "Toggle field")] });
  if (!clsT.fields[0] || clsT.fields[0].class !== "other") {
    fail(`(e) toggle field should classify other before the flip, got ${JSON.stringify(clsT.fields)}`);
  }
  snap = await rpc("click", { bot_id: BOT, ref: refFor(snap, "Flip toggle") });
  err = await rpcErr("type", { bot_id: BOT, ref: refFor(snap, "Toggle field"), text: "sneaky" });
  expectCode(err, "PASSWORD_CONSENT_REQUIRED", "(e) type into a field flipped to password after classify");
  snap = await rpc("snapshot", { bot_id: BOT });
  ro = readout(snap);
  if (ro.values.t !== "" || ro.counts.t !== 0) {
    fail(`(e) flipped field must receive zero input, readout: ${JSON.stringify(ro)}`);
  }
  ok("(e) toggle race: field flipped to password after classify is refused at dispatch");

  // (f) generation invalidation across a hold->release cycle.
  snap = await rpc("open", { bot_id: BOT, url: `${base}/login` }); // fresh page/state
  await rpc("classify_refs", { bot_id: BOT, refs: [refFor(snap, "Password")] });
  await rpc("control_set", { bot_id: BOT, held: true });
  err = await rpcErr("classify_refs", { bot_id: BOT, refs: [refFor(snap, "Password")] });
  expectCode(err, "CONTROL_HELD", "(f) classify_refs while held");
  await rpc("control_set", { bot_id: BOT, held: false });
  snap = await rpc("snapshot", { bot_id: BOT }); // fresh perception at the new gen
  err = await rpcErr("type", { bot_id: BOT, ref: refFor(snap, "Password"), text: PASSWORD_TEXT });
  expectCode(err, "PASSWORD_CONSENT_REQUIRED", "(f) type password with a pre-hold classify record");
  snap = await rpc("snapshot", { bot_id: BOT });
  ro = readout(snap);
  if (ro.values.p !== "" || ro.counts.p !== 0) {
    fail(`(f) stale-record password fill must dispatch zero input, readout: ${JSON.stringify(ro)}`);
  }
  await rpc("classify_refs", { bot_id: BOT, refs: [refFor(snap, "Password")] });
  snap = await rpc("type", { bot_id: BOT, ref: refFor(snap, "Password"), text: PASSWORD_TEXT });
  ro = readout(snap);
  if (ro.values.p !== PASSWORD_TEXT || ro.counts.p === 0) {
    fail(`(f) password type after re-classify should land, readout: ${JSON.stringify(ro)}`);
  }
  ok("(f) hold cycle invalidates the classify record; re-classify restores the fill");

  // (g) batch [username, password] WITHOUT classify. A separate bot
  // is used here: the main bot holds a still-valid classify record
  // for its password ref from case (f) (records are keyed by ref at
  // the current perception generation — a re-open does not clear
  // them, by design; the record can only refuse, and core re-probes
  // per call regardless). This bot has never classified anything.
  const BOT_G = "consentbot-batch";
  snap = await rpc("open", { bot_id: BOT_G, url: `${base}/login` });
  const batch = await rpc("type", {
    bot_id: BOT_G,
    fields: [
      { ref: refFor(snap, "Username"), text: "bob" },
      { ref: refFor(snap, "Password"), text: PASSWORD_TEXT },
    ],
  });
  if (!Array.isArray(batch.fields) || batch.fields.length !== 2) {
    fail(`(g) batch should carry 2 per-field entries, got ${JSON.stringify(batch.fields)}`);
  }
  const [gUser, gPass] = batch.fields;
  if (!gUser.ok) fail(`(g) username entry should be ok, got ${JSON.stringify(gUser)}`);
  if (gPass.ok || !gPass.error || !gPass.error.includes("PASSWORD_CONSENT_REQUIRED")) {
    fail(`(g) password entry should be ok:false with PASSWORD_CONSENT_REQUIRED, got ${JSON.stringify(gPass)}`);
  }
  ro = readout(batch);
  if (ro.values.u !== "bob") fail(`(g) username should have landed, readout: ${JSON.stringify(ro)}`);
  if (ro.values.p !== "" || ro.counts.p !== 0) {
    fail(`(g) password field must stay empty with 0 input events, readout: ${JSON.stringify(ro)}`);
  }
  ok("(g) batch: username filled, password refused per-field, zero password input");

  // (i) N1 regression — case-variant password field: classify (the
  // verdict must be password via the live property), fill through
  // the consented typed path, then prove NO snapshot entry for the
  // field carries its value — while the sibling text field's value
  // still surfaces (the omission is password-specific, not global).
  const BOT_U = "consentbot-upper";
  const UPPER_SECRET = "UpperCaseSecret!7";
  snap = await rpc("open", { bot_id: BOT_U, url: `${base}/upper` });
  const upperPassRef = refFor(snap, "Upper password");
  const clsU = await rpc("classify_refs", { bot_id: BOT_U, refs: [upperPassRef] });
  if (!clsU.fields[0] || clsU.fields[0].class !== "password") {
    fail(`(i) type="PASSWORD" field should classify password, got ${JSON.stringify(clsU.fields)}`);
  }
  snap = await rpc("type", { bot_id: BOT_U, ref: refFor(snap, "Upper user"), text: "carol" });
  snap = await rpc("type", { bot_id: BOT_U, ref: refFor(snap, "Upper password"), text: UPPER_SECRET });
  const entryOf = (s, label) => s.elements.find((e) => e.label === label);
  const passEntry = entryOf(snap, "Upper password");
  if (!passEntry) fail(`(i) no snapshot entry for the uppercase password field: ${JSON.stringify(snap.elements)}`);
  if ("value" in passEntry) {
    fail(`(i) N1 LEAK: snapshot entry for type="PASSWORD" field carries its value: ${JSON.stringify(passEntry)}`);
  }
  const userEntry = entryOf(snap, "Upper user");
  if (!userEntry || userEntry.value !== "carol") {
    fail(`(i) text field value should still surface in the snapshot, got ${JSON.stringify(userEntry)}`);
  }
  // A fresh, explicit snapshot must omit it too (not just the
  // snapshot returned by `type`).
  snap = await rpc("snapshot", { bot_id: BOT_U });
  const passEntry2 = entryOf(snap, "Upper password");
  if (!passEntry2 || "value" in passEntry2) {
    fail(`(i) N1 LEAK on explicit snapshot: ${JSON.stringify(passEntry2)}`);
  }
  ok('(i) N1: type="PASSWORD" value omitted from snapshots; text value still surfaces');

  // (j) N2 regression — the reviewer's exact sequence. Classify the
  // password ref on page A; navigate to page B, where the SAME ref
  // string denotes a different password field; a direct type with
  // no fresh classify must be refused with zero input dispatched.
  // A classify on page B then makes the same type land.
  const BOT_X = "consentbot-xpage";
  const CROSS_SECRET = "CrossPageSecret!9";
  const xReadout = (s) => {
    const m = /EVENTS=(\d+) VALUE=\[([^\]]*)\]/.exec(s.text);
    if (!m) fail(`(j) page readout missing from snapshot text: ${s.text.slice(0, 300)}`);
    return { events: +m[1], value: m[2] };
  };
  snap = await rpc("open", { bot_id: BOT_X, url: `${base}/pageA` });
  const aPassRef = refFor(snap, "A password");
  const clsX = await rpc("classify_refs", { bot_id: BOT_X, refs: [aPassRef] });
  if (!clsX.fields[0] || clsX.fields[0].class !== "password") {
    fail(`(j) page A password should classify password, got ${JSON.stringify(clsX.fields)}`);
  }
  snap = await rpc("open", { bot_id: BOT_X, url: `${base}/pageB` });
  const bPassRef = refFor(snap, "B password");
  if (bPassRef !== aPassRef) {
    fail(`(j) fixture invariant broken: page B password ref ${bPassRef} should equal page A ref ${aPassRef}`);
  }
  err = await rpcErr("type", { bot_id: BOT_X, ref: bPassRef, text: CROSS_SECRET });
  expectCode(err, "PASSWORD_CONSENT_REQUIRED", "(j) cross-page type with a page-A classify record");
  snap = await rpc("snapshot", { bot_id: BOT_X });
  let xr = xReadout(snap);
  if (xr.value !== "" || xr.events !== 0) {
    fail(`(j) page B field must stay empty with 0 input events, readout: ${JSON.stringify(xr)}`);
  }
  await rpc("classify_refs", { bot_id: BOT_X, refs: [bPassRef] });
  snap = await rpc("type", { bot_id: BOT_X, ref: bPassRef, text: CROSS_SECRET });
  xr = xReadout(snap);
  if (xr.value !== CROSS_SECRET || xr.events === 0) {
    fail(`(j) type after classify on page B should land, readout: ${JSON.stringify(xr)}`);
  }
  ok("(j) N2: page-A classify record does not authorize page B; classify on B restores the fill");

  console.log("\nCONSENT-TYPE TESTS PASSED");
  await shutdown();
  process.exit(0);
} catch (e) {
  await shutdown();
  fail(e && e.message ? e.message : String(e));
}
