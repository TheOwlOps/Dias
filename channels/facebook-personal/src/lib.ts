// Shared access to the chat library (ws3-fca) — the single seam.
//
// ws3-fca (https://github.com/nethgraves/ws3-fca, MIT) is the
// maintained successor of the archived facebook-chat-api. It exports
// `{ login }` where the original exported the function itself, so
// both shapes are resolved here.
//
// This is the ONLY module that touches the library's raw exports:
// the require is cast once to the bridge-owned FbApi facade
// (src/types/ws3-fca-augment.d.ts), whose signatures were verified
// against the 3.5.2 runtime. Everything else in the bridge programs
// against the facade only.

import type { FbApi, FbLoginFn } from "./types/ws3-fca-augment";

// eslint-disable-next-line @typescript-eslint/no-require-imports
const ws3 = require("ws3-fca") as { login?: FbLoginFn } | FbLoginFn;

export const fbLogin: FbLoginFn =
  typeof ws3 === "function" ? ws3 : (ws3.login as FbLoginFn);

export function currentUserID(api: FbApi): string | null {
  if (typeof api.getCurrentUserID === "function") {
    return api.getCurrentUserID();
  }
  return api.userID || null;
}

/// The library-normalized appState when the build exposes it;
/// otherwise `fallback` (e.g. the cookies we just imported — the
/// same cookie set in plain appState shape).
export function appStateOf(api: FbApi, fallback: unknown): unknown {
  if (typeof api.getAppState === "function") {
    try {
      const state = api.getAppState();
      if (Array.isArray(state) && state.length) return state;
    } catch {
      /* fall through to the fallback */
    }
  }
  return fallback;
}
