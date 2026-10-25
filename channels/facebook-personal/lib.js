// Shared access to the chat library (ws3-fca).
//
// ws3-fca (https://github.com/nethgraves/ws3-fca, MIT) is the
// maintained successor of the archived facebook-chat-api: a full
// refactor that keeps the classic FCA surface —
// login(credentials, options, callback), api.sendMessage,
// api.listenMqtt, ... It exports `{ login }` where the original
// exported the function itself, so resolve both shapes here and
// keep the rest of the bridge library-agnostic.
//
// The two helpers tolerate builds whose api object lacks a method:
// callers decide whether a missing capability is fatal or degrades
// to an honest error.

"use strict";

const ws3 = require("ws3-fca");

const fbLogin = typeof ws3 === "function" ? ws3 : ws3.login;

function currentUserID(api) {
  if (api && typeof api.getCurrentUserID === "function") {
    return api.getCurrentUserID();
  }
  return (api && api.userID) || null;
}

/// The library-normalized appState when the build exposes it;
/// otherwise `fallback` (e.g. the cookies we just imported — the
/// same cookie set in plain appState shape).
function appStateOf(api, fallback) {
  if (api && typeof api.getAppState === "function") {
    try {
      const state = api.getAppState();
      if (Array.isArray(state) && state.length) return state;
    } catch {
      /* fall through to the fallback */
    }
  }
  return fallback;
}

module.exports = { fbLogin, currentUserID, appStateOf };
