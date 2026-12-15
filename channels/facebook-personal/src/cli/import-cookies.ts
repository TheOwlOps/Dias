#!/usr/bin/env node
// Dias Facebook Personal — import a web session (the RELIABLE login).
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
// saved in ws3-fca appState format to the usual session path
// ($FB_APPSTATE_PATH | $DIAS_HOME/facebook_personal/appstate.json),
// mode 0600. Cookie values are never printed or logged.
//
// Status is a single JSON line on STDOUT (written via
// process.stdout.write directly); library logging is redirected to
// stderr. The pre-TS version redirected console.log itself and then
// used it for the status line, so the status silently went to
// stderr and callers reading stdout (login-browser's harvest) got
// nothing.

import * as fs from "fs";
import * as path from "path";
import { appStatePath, loginOptions } from "../config";
import { appStateOf, currentUserID, fbLogin } from "../lib";

console.log = (...a: unknown[]) => console.error(...a);

function say(obj: unknown): void {
  process.stdout.write(JSON.stringify(obj) + "\n");
}

interface BrowserCookie {
  name?: string;
  value?: string;
  domain?: string;
  path?: string;
}

function toAppState(cookies: BrowserCookie[]): unknown[] {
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

async function main(): Promise<void> {
  const file = process.argv[2];
  if (!file) {
    say({ status: "error", error: "usage: node import-cookies.js <cookies.json>" });
    process.exit(2);
  }
  let cookies: BrowserCookie[];
  try {
    cookies = JSON.parse(fs.readFileSync(file, "utf8")) as BrowserCookie[];
  } catch (e) {
    say({ status: "error", error: `cannot read cookies file: ${e instanceof Error ? e.message : String(e)}` });
    process.exit(2);
  }
  const names = new Set(cookies.map((c) => c.name));
  for (const required of ["c_user", "xs"]) {
    if (!names.has(required)) {
      say({
        status: "error",
        error: `cookies file is missing "${required}" — the export must include httpOnly cookies`,
      });
      process.exit(3);
    }
  }
  const appState = toAppState(cookies);
  const options = loginOptions({ listenEvents: false });

  const timer = setTimeout(() => {
    say({ status: "error", error: "validation login timed out after 60s" });
    process.exit(5);
  }, 60_000);

  fbLogin({ appState }, options, (err, api) => {
    clearTimeout(timer);
    if (err) {
      say({
        status: "error",
        error: `session rejected by Facebook: ${String(
          err && typeof err === "object" && "error" in err
            ? (err as { error: unknown }).error
            : err
        ).slice(0, 200)}`,
      });
      process.exit(1);
    }
    const p = appStatePath();
    fs.mkdirSync(path.dirname(p), { recursive: true });
    // Save the appState AS NORMALIZED BY THE LIBRARY (api.getAppState)
    // when the build exposes it — that is the shape future logins
    // expect; otherwise save the converted cookies (same cookie set).
    fs.writeFileSync(p, JSON.stringify(appStateOf(api, appState)), { mode: 0o600 });
    fs.chmodSync(p, 0o600);
    say({ status: "connected", user_id: currentUserID(api), appstate: p });
    process.exit(0);
  });
}

main().catch((e) => {
  say({ status: "error", error: String(e).slice(0, 300) });
  process.exit(1);
});
