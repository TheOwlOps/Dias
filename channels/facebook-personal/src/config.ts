// Single source of truth for bridge configuration.
//
// The pre-TS bridge copied appStatePath() into four files and the
// login options into three, and the copies had already drifted
// (forceLogin, listenEvents). Everything lives here now.

import * as os from "os";
import * as path from "path";
import type { FbLoginOptions } from "./types/ws3-fca-augment";
export const USER_AGENT =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
  "(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

/**
 * Session file location, first hit wins:
 *   1. $FB_APPSTATE_PATH
 *   2. $BOOM_HOME/facebook_personal/appstate.json
 *   3. appstate.json next to the bridge root (dev fallback)
 */
export function appStatePath(): string {
  if (process.env.FB_APPSTATE_PATH) return process.env.FB_APPSTATE_PATH;
  if (process.env.BOOM_HOME) {
    return path.join(process.env.BOOM_HOME, "facebook_personal", "appstate.json");
  }
  // This file compiles to dist/config.js; the bridge root is one up.
  return path.join(__dirname, "..", "appstate.json");
}

export function boomHome(): string {
  return process.env.BOOM_HOME || path.join(os.homedir(), ".boom");
}

/**
 * Persisted inbound-event inbox. It lives NEXT TO the appState file,
 * which in the standard layout is exactly
 * $BOOM_HOME/facebook_personal/inbox.json; keeping it beside the
 * session means the FB_APPSTATE_PATH override (tests, custom
 * installs) moves the inbox with the session it belongs to.
 */
export function inboxPath(): string {
  return path.join(path.dirname(appStatePath()), "inbox.json");
}

export function proxyFromEnv(): string | undefined {
  return process.env.HTTPS_PROXY || process.env.https_proxy || undefined;
}

/**
 * Login options for ws3-fca. autoMarkRead / autoMarkDelivery are set
 * EXPLICITLY to false: the library defaults both to true, which
 * would mark the owner's entire inbox read/delivered the moment the
 * bridge connects. The bridge only marks anything when a future tool
 * asks for it on purpose.
 */
export function loginOptions(overrides?: Partial<FbLoginOptions>): FbLoginOptions {
  const options: FbLoginOptions = {
    logLevel: "silent",
    selfListen: false,
    listenEvents: true,
    updatePresence: false,
    autoMarkRead: false,
    autoMarkDelivery: false,
    userAgent: USER_AGENT,
    ...overrides,
  };
  const proxy = proxyFromEnv();
  if (proxy) options.proxy = proxy;
  return options;
}
