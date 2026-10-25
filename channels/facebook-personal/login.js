#!/usr/bin/env node
// Boom Facebook Personal — one-time login helper.
//
// LEGACY / UNRELIABLE (verified 2026-10-21): password login through
// the unofficial chat client is broken against current Facebook — it
// returns "Wrong username/password" even for a correct password. The
// supported setup path is import-cookies.js (log in on the web once,
// import the session). This script is kept for completeness only.
//
// Logs a PERSONAL Facebook account in via the unofficial ws3-fca
// client and saves the resulting session (appState) so the
// MCP server (server.js) can reuse it without the password:
//
//   appState path (first hit wins):
//     1. $FB_APPSTATE_PATH
//     2. $BOOM_HOME/facebook_personal/appstate.json
//     3. ./appstate.json next to this script
//
// Credentials are read from the environment (FB_EMAIL / FB_PASSWORD)
// or, when stdin is not a TTY, from a JSON object on stdin:
//   {"email": "...", "password": "...", "code": "<2FA code if asked>"}
// The password is never written to disk or logged. Only the session
// cookies are saved, with mode 0600 — the same pattern the Zalo
// Personal bridge uses for its session.json.
//
// Output is a single JSON line on stdout describing the outcome:
//   {"status":"connected","user_id":"..."}
//   {"status":"needs_2fa"}                      -> rerun with a code
//   {"status":"checkpoint","detail":"..."}      -> approve the login
//        on facebook.com / the mobile app, then rerun
//   {"status":"error","error":"..."}

"use strict";

// facebook-chat-api logs through console.*; keep stdout clean.
const log = console.log;
console.log = (...a) => console.error(...a);

const fs = require("fs");
const path = require("path");
const { fbLogin: login, currentUserID, appStateOf } = require("./lib");

function appStatePath() {
  if (process.env.FB_APPSTATE_PATH) return process.env.FB_APPSTATE_PATH;
  if (process.env.BOOM_HOME) {
    return path.join(process.env.BOOM_HOME, "facebook_personal", "appstate.json");
  }
  return path.join(__dirname, "appstate.json");
}

function saveAppState(api) {
  const state = appStateOf(api, null);
  if (!state) {
    throw new Error("this ws3-fca build does not expose getAppState — cannot persist the session");
  }
  const p = appStatePath();
  fs.mkdirSync(path.dirname(p), { recursive: true });
  fs.writeFileSync(p, JSON.stringify(state), { mode: 0o600 });
  fs.chmodSync(p, 0o600);
  return p;
}

function readStdinJson() {
  return new Promise((resolve) => {
    if (process.stdin.isTTY) return resolve({});
    let buf = "";
    process.stdin.setEncoding("utf8");
    process.stdin.on("data", (d) => (buf += d));
    process.stdin.on("end", () => {
      try {
        resolve(buf.trim() ? JSON.parse(buf) : {});
      } catch {
        resolve({});
      }
    });
  });
}

async function main() {
  const fromStdin = await readStdinJson();
  const email = process.env.FB_EMAIL || fromStdin.email || "";
  const password = process.env.FB_PASSWORD || fromStdin.password || "";
  const code = process.env.FB_2FA_CODE || fromStdin.code || "";
  if (!email || !password) {
    log(JSON.stringify({ status: "error", error: "missing email/password" }));
    process.exit(2);
  }

  const options = {
    logLevel: "silent",
    selfListen: false,
    listenEvents: false,
    updatePresence: false,
    forceLogin: true,
    userAgent:
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
      "(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
  };
  if (process.env.HTTPS_PROXY || process.env.https_proxy) {
    options.proxy = process.env.HTTPS_PROXY || process.env.https_proxy;
  }

  const done = (err, api) => {
    if (err) {
      if (err.error === "login-approval") {
        if (code) {
          err.continue(code);
          return;
        }
        log(JSON.stringify({ status: "needs_2fa" }));
        process.exit(3);
      }
      const msg = String(err.error || err);
      if (/checkpoint/i.test(msg)) {
        log(JSON.stringify({ status: "checkpoint", detail: msg.slice(0, 300) }));
        process.exit(4);
      }
      log(JSON.stringify({ status: "error", error: msg.slice(0, 300) }));
      process.exit(1);
    }
    let p;
    try {
      p = saveAppState(api);
    } catch (e) {
      log(JSON.stringify({ status: "error", error: String(e.message || e).slice(0, 300) }));
      process.exit(1);
    }
    log(
      JSON.stringify({
        status: "connected",
        user_id: currentUserID(api),
        appstate: p,
      })
    );
    process.exit(0);
  };

  setTimeout(() => {
    log(JSON.stringify({ status: "error", error: "login timed out after 90s" }));
    process.exit(5);
  }, 90_000);

  login({ email, password }, options, done);
}

main().catch((e) => {
  log(JSON.stringify({ status: "error", error: String(e).slice(0, 300) }));
  process.exit(1);
});
