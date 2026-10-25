#!/usr/bin/env node
// Boom Facebook Personal — import a web session (the RELIABLE login).
//
// Why this exists: password login through the unofficial chat client
// is dead — Facebook's current login flow rejects it with a misleading
// "Wrong username/password" even when the password is correct
// (verified 2026-10-21 against a browser login that succeeded with
// the same credentials). The working pattern is the Zalo one: log in
// ONCE in a real browser (the owner approves the two-step check on
// their own device), export the facebook.com cookies, and let the
// bridge reuse that session as an appState file.
//
// Usage:
//   node import-cookies.js <cookies.json>
// where cookies.json is an array of browser cookies:
//   [{"name":"c_user","value":"...","domain":".facebook.com","path":"/","expires":...}, ...]
//
// The cookies are validated by actually logging in with them, then
// saved in ws3-fca appState format to the usual session
// path ($FB_APPSTATE_PATH | $BOOM_HOME/facebook_personal/appstate.json),
// mode 0600. Cookie values are never printed or logged.

"use strict";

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

function toAppState(cookies) {
  const now = new Date().toISOString();
  return cookies
    .filter((c) => c && c.name && typeof c.value === "string")
    .map((c) => ({
      key: c.name,
      value: c.value,
      domain: (c.domain || ".facebook.com").replace(/^\./, ""),
      path: c.path || "/",
      hostOnly: false,
      creation: now,
      lastAccessed: now,
    }));
}

async function main() {
  const file = process.argv[2];
  if (!file) {
    console.log(JSON.stringify({ status: "error", error: "usage: node import-cookies.js <cookies.json>" }));
    process.exit(2);
  }
  let cookies;
  try {
    cookies = JSON.parse(fs.readFileSync(file, "utf8"));
  } catch (e) {
    console.log(JSON.stringify({ status: "error", error: `cannot read cookies file: ${e.message}` }));
    process.exit(2);
  }
  const names = new Set(cookies.map((c) => c.name));
  for (const required of ["c_user", "xs"]) {
    if (!names.has(required)) {
      console.log(
        JSON.stringify({
          status: "error",
          error: `cookies file is missing "${required}" — the export must include httpOnly cookies`,
        })
      );
      process.exit(3);
    }
  }
  const appState = toAppState(cookies);
  const options = {
    logLevel: "silent",
    selfListen: false,
    listenEvents: false,
    updatePresence: false,
    userAgent:
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
      "(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36",
  };
  if (process.env.HTTPS_PROXY || process.env.https_proxy) {
    options.proxy = process.env.HTTPS_PROXY || process.env.https_proxy;
  }

  const timer = setTimeout(() => {
    console.log(JSON.stringify({ status: "error", error: "validation login timed out after 60s" }));
    process.exit(5);
  }, 60_000);

  login({ appState }, options, (err, api) => {
    clearTimeout(timer);
    if (err) {
      console.log(
        JSON.stringify({
          status: "error",
          error: `session rejected by Facebook: ${String(err.error || err).slice(0, 200)}`,
        })
      );
      process.exit(1);
    }
    const p = appStatePath();
    fs.mkdirSync(path.dirname(p), { recursive: true });
    // Save the appState AS NORMALIZED BY THE LIBRARY (api.getAppState)
    // when the build exposes it — that is the shape future logins
    // expect; otherwise save the converted cookies (same cookie set).
    fs.writeFileSync(p, JSON.stringify(appStateOf(api, appState)), { mode: 0o600 });
    fs.chmodSync(p, 0o600);
    console.log(
      JSON.stringify({ status: "connected", user_id: currentUserID(api), appstate: p })
    );
    process.exit(0);
  });
}

main().catch((e) => {
  console.log(JSON.stringify({ status: "error", error: String(e).slice(0, 300) }));
  process.exit(1);
});
