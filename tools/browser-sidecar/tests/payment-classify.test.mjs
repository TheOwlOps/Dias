#!/usr/bin/env node
// Payments-only policy (2026-11-07) — the classify_refs payment
// facts. Drives the REAL server.mjs over stdio JSON-RPC against a
// local checkout fixture and proves the probe reports, per ref:
//   a. a "Pay now" submit button inside a card form: label
//      "Pay now", is_submit_control true, form_has_card_fields true
//      (the two signals core's payment_click_decision parks on);
//   b. the card-number field itself: form_has_card_fields true,
//      class "other" (it is not a password field);
//   c. a plain button OUTSIDE any form: no card fields, not a
//      submit control;
//   d. a button in a NON-card form (newsletter): form_has_card_fields
//      false even though it is a submit control;
//   e. a bot with no live page: every field carries the new facts
//      at their defaults (label null, both booleans false).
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
const BOT = "paybot";
const GHOST = "pay-ghost";

function fail(msg) {
  console.error(`\nFAIL: ${msg}`);
  process.exit(1);
}
function ok(msg) {
  console.log(`ok - ${msg}`);
}

// --- checkout fixture ---------------------------------------------------------
const pageServer = http.createServer((req, res) => {
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>checkout</title><body>
<form id="checkout">
  <p><input id="ccnum" type="text" aria-label="Card number" autocomplete="cc-number"></p>
  <p><input id="ccexp" type="text" aria-label="Expiry" autocomplete="cc-exp"></p>
  <p><input id="cccsc" type="text" aria-label="Security code" autocomplete="cc-csc"></p>
  <p><button id="paynow" type="submit">Pay now</button></p>
</form>
<form id="newsletter">
  <p><input id="newsemail" type="email" aria-label="Email address"></p>
  <p><button id="subscribe" type="submit">Subscribe</button></p>
</form>
<button id="plain" type="button">Continue browsing</button>
</body>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const base = `http://127.0.0.1:${pageServer.address().port}`;

// --- sidecar process ----------------------------------------------------------
const diasHome = fs.mkdtempSync(path.join(os.tmpdir(), "dias-payment-classify-test-"));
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

function refFor(snap, label) {
  const el = snap.elements.find((e) => e.label === label);
  if (!el) fail(`no element labeled ${JSON.stringify(label)} in snapshot: ${JSON.stringify(snap.elements)}`);
  return el.ref;
}

// --- the actual test ------------------------------------------------------------
try {
  let snap;
  try {
    snap = await rpc("open", { bot_id: BOT, url: `${base}/checkout` });
  } catch (e) {
    if (e && e.data && e.data.code === "CHROMIUM_NOT_FOUND") {
      console.log("\n==============================================================");
      console.log("SKIP: no Chromium could be launched in this environment,");
      console.log("so the payment-classify integration test did NOT run.");
      console.log("This is not a pass.");
      console.log("==============================================================");
      await shutdown();
      process.exit(0);
    }
    throw e;
  }
  ok("setup: opened the checkout fixture");

  // (e) ghost bot defaults.
  const ghost = await rpc("classify_refs", { bot_id: GHOST, refs: ["e1"] });
  if (ghost.live_page !== false) fail(`ghost classify should report live_page:false, got ${JSON.stringify(ghost)}`);
  const gf = ghost.fields[0];
  if (gf.label !== null || gf.form_has_card_fields !== false || gf.is_submit_control !== false) {
    fail(`ghost field facts must default (label null, false, false), got ${JSON.stringify(gf)}`);
  }
  ok("(e) no live page -> payment facts at defaults");

  const payRef = refFor(snap, "Pay now");
  const ccRef = refFor(snap, "Card number");
  const subRef = refFor(snap, "Subscribe");
  const plainRef = refFor(snap, "Continue browsing");

  const res = await rpc("classify_refs", { bot_id: BOT, refs: [payRef, ccRef, subRef, plainRef] });
  if (res.live_page !== true) fail(`classify should report a live page, got ${JSON.stringify(res)}`);
  const byRef = new Map(res.fields.map((f) => [f.ref, f]));

  const pay = byRef.get(payRef);
  if (!pay) fail(`no classify result for the pay button: ${JSON.stringify(res.fields)}`);
  if (pay.label !== "Pay now") fail(`(a) pay button label should be "Pay now", got ${JSON.stringify(pay)}`);
  if (pay.is_submit_control !== true) fail(`(a) pay button must be a submit control, got ${JSON.stringify(pay)}`);
  if (pay.form_has_card_fields !== true) fail(`(a) pay button's form must report card fields, got ${JSON.stringify(pay)}`);
  ok("(a) Pay now submit in a card form: label + submit + card fields");

  const cc = byRef.get(ccRef);
  if (!cc) fail(`no classify result for the card field: ${JSON.stringify(res.fields)}`);
  if (cc.class !== "other") fail(`(b) card field class should be "other", got ${JSON.stringify(cc)}`);
  if (cc.form_has_card_fields !== true) fail(`(b) card field's form must report card fields, got ${JSON.stringify(cc)}`);
  ok("(b) card-number field: class other, form has card fields");

  const sub = byRef.get(subRef);
  if (!sub) fail(`no classify result for the subscribe button: ${JSON.stringify(res.fields)}`);
  if (sub.is_submit_control !== true) fail(`(d) subscribe is a submit control, got ${JSON.stringify(sub)}`);
  if (sub.form_has_card_fields !== false) fail(`(d) newsletter form must NOT report card fields, got ${JSON.stringify(sub)}`);
  ok("(d) submit in a non-card form: no card fields");

  const plain = byRef.get(plainRef);
  if (!plain) fail(`no classify result for the plain button: ${JSON.stringify(res.fields)}`);
  if (plain.label !== "Continue browsing") fail(`(c) plain button label mismatch, got ${JSON.stringify(plain)}`);
  if (plain.is_submit_control !== false) fail(`(c) type=button must not be a submit control, got ${JSON.stringify(plain)}`);
  if (plain.form_has_card_fields !== false) fail(`(c) formless button must not report card fields, got ${JSON.stringify(plain)}`);
  ok("(c) plain button outside any form: no submit, no card fields");

  console.log("\nPASS: payment-classify");
  await shutdown();
  process.exit(0);
} catch (e) {
  console.error(`\nFAIL: uncaught: ${e && e.stack ? e.stack : e}`);
  await shutdown();
  process.exit(1);
}
