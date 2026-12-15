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
 *   2. $DIAS_HOME/facebook_personal/appstate.json
 *   3. appstate.json next to the bridge root (dev fallback)
 */
export function appStatePath(): string {
  if (process.env.FB_APPSTATE_PATH) return process.env.FB_APPSTATE_PATH;
  if (process.env.DIAS_HOME) {
    return path.join(process.env.DIAS_HOME, "facebook_personal", "appstate.json");
  }
  // This file compiles to dist/config.js; the bridge root is one up.
  return path.join(__dirname, "..", "appstate.json");
}

export function diasHome(): string {
  return process.env.DIAS_HOME || path.join(os.homedir(), ".dias");
}

/**
 * Persisted inbound-event inbox. It lives NEXT TO the appState file,
 * which in the standard layout is exactly
 * $DIAS_HOME/facebook_personal/inbox.json; keeping it beside the
 * session means the FB_APPSTATE_PATH override (tests, custom
 * installs) moves the inbox with the session it belongs to.
 */
export function inboxPath(): string {
  return path.join(path.dirname(appStatePath()), "inbox.json");
}

/**
 * BBP v1 endpoint file (bridge-protocol-design §9.2 mechanism 2):
 * written by the BBP surface at listener boot (mode 0600) NEXT TO
 * the bridge's other state files — i.e. beside the appState file,
 * exactly like the inbox — announcing the bound loopback port, the
 * per-boot instance id and the per-boot bridge token. Mirrors the
 * Zalo/WhatsApp bridges' `bbp-endpoint.json`.
 */
export function bbpEndpointPath(): string {
  return path.join(path.dirname(appStatePath()), "bbp-endpoint.json");
}

/**
 * Port for the BBP HTTP listener: 17892 by default — the next
 * sequential bridge port after Zalo Personal (17890) and WhatsApp
 * Personal (17891), and the default the core's
 * builtin_facebook_personal manifest documents (§10.3 as amended:
 * the manifest's transport.default_port stays None because the
 * port is not core-assigned; the bridge announces the ACTUAL bound
 * port through bbp-endpoint.json). Overridable with
 * $DIAS_FACEBOOK_BRIDGE_PORT (the DIAS_<CHANNEL>_BRIDGE_PORT
 * convention of the other bridges; $FB_BBP_PORT is accepted as a
 * bridge-local alias). Port 0 is a valid override and means
 * "ephemeral" (tests).
 */
export function bbpPort(): number {
  const raw =
    process.env.DIAS_FACEBOOK_BRIDGE_PORT || process.env.FB_BBP_PORT;
  if (raw) {
    const n = Number(raw);
    if (Number.isFinite(n) && n >= 0 && n <= 65535) return Math.floor(n);
  }
  return 17892;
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
