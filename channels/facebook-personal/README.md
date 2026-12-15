# Dias Facebook Personal Bridge

A **lightweight** bridge that lets Dias drive a **personal Facebook
account** — the same pattern as the Zalo Personal bridge
(`channels/zalo-node/`): a standalone process holds the account's
session and exposes actions; Dias itself never sees the password.
(Build output is `dist/server.js`; sources live in `src/`.)

```
Facebook (web/MQTT)  <-->  dist/server.js (ws3-fca)  <-->  Dias core (MCP stdio)
```

The bridge is TypeScript (`src/`), compiled with `npm run build`
into `dist/` (CommonJS). The old plain-JS layout is gone; so is
`login.js` — password login through the unofficial chat client is
dead against current Facebook (see Setup), so the file and its
`npm run login` script were removed rather than kept as a trap.

## Why an MCP server

Dias already ships an MCP client: any stdio MCP server listed in
`$DIAS_HOME/mcp.json` becomes tools the bots can call
(`mcp_<server>_<tool>`). This bridge is exactly that — no Dias core
changes needed. The bridge is Node because the only maintained
personal-account Facebook clients live in the JS ecosystem; the
Python equivalent (`fbchat`) is unmaintained.
## Why ws3-fca

Library survey (2026-10-26): the original `facebook-chat-api`
(Schmavery, ~1.9k stars) has been **archived since 2021** and current
Facebook breaks it; the community successor `@dongdev/fca-unofficial`
was archived in April 2026. The bridge therefore builds on
[**ws3-fca**](https://github.com/nethgraves/ws3-fca) (MIT) — a full
refactor of the FCA client that is still maintained (npm 3.5.2, May
2026), keeps the classic FCA surface (appState login, `sendMessage`,
`listenMqtt`, thread/user/group calls), and needs Node ≥ 22.
`src/lib.ts`
is the single seam to the library, so swapping forks later is a
one-file change. Dias's core stays Rust; the bridge is a separate,
optional process that is NOT bundled with the desktop app.

## Setup

```bash
cd channels/facebook-personal
npm install
npm run build   # tsc: src/ -> dist/

# 1) One-time session setup — COOKIE IMPORT (the supported path):
#    Log in once in a real browser (approve the two-step check on your
#    own device), export the facebook.com cookies (the export MUST
#    include the httpOnly cookies c_user and xs), then:
DIAS_HOME=~/.dias node dist/cli/import-cookies.js cookies.json
#    -> {"status":"connected","user_id":"..."} (session saved, mode 0600)
#    (or use the automated browser flow: node dist/cli/login-browser.js)
#
#    Why not the password? Password login through the unofficial chat
#    client is BROKEN against current Facebook: it answers
#    "Wrong username/password" even for a correct password (verified
#    2026-10-21 — the same credentials logged straight in on the web).
#    The old login.js password helper was removed in the TypeScript
#    rewrite for exactly this reason.

# 2) Register the bridge in Dias's MCP config ($DIAS_HOME/mcp.json):
DIAS_HOME=~/.dias npm run register
#    -> {"status":"registered","server":"facebook-personal",...}
#    (register-mcp merges the entry in place, pointing at
#    dist/server.js; other servers in mcp.json are preserved and the
#    file keeps mode 0600)
```

Then restart Dias (or refresh the MCP servers) and the tools appear
as `mcp_facebook-personal_fb_*`, available to bots whose
`allowed_tools` include them.

Session file: `$DIAS_HOME/facebook_personal/appstate.json`
(override with `FB_APPSTATE_PATH`). If Facebook expires the session,
tools say so — log in on the web again and rerun `import-cookies`.
After a successful login the bridge writes the library-refreshed
appState back to that file (Meta rotates cookies; the rotated set is
no longer lost on restart), and the inbound-event inbox persists
next to it as `inbox.json`.

## BBP v1 surface (additive)

Beside the MCP stdio server, the same process serves the BBP v1
channel protocol (`bridge.json`, `src/bbp.ts`) — the surface Dias's
core consumes to treat Facebook Personal as a real channel. It
shares the MCP server's session singleton (one login, one MQTT
listener) and never writes to stdout (the MCP transport).

* Binds 127.0.0.1 port **17892** by default (§10.3; override with
  `DIAS_FACEBOOK_BRIDGE_PORT` — `0` means ephemeral, used by tests)
  and announces the actual bound `{port, instance_id, token}` in
  `bbp-endpoint.json` (mode 0600) next to the session files at boot.
* `GET /bbp/v1/hello` (unauthenticated, no account PII),
  `GET /bbp/v1/events` (SSE) + `GET /bbp/v1/events/drain?after=<cursor>`,
  `POST /bbp/v1/actions` — every other route is token-gated
  (`X-Bridge-Token`, 401 before routing).
* Events come from an **independent ring buffer + cursor** fed by
  the same ingest fan-out as the MCP inbox: BBP draining never
  touches the inbox, and `fb_poll_messages` never advances the BBP
  cursor. The ring holds 2000 envelopes; if a consumer's cursor is
  evicted under churn, the drain response carries
  `X-BBP-Cursor-Evicted: true` (plus buffer first/last ids) and
  re-offers the surviving buffer — the core runner's persistent
  seen-id claim (5000 ids) absorbs any redelivered messages.
* When a saved appState exists, the surface establishes the session
  in the background at boot (same login options — connecting never
  marks the inbox read) so hello can report `connected`. With no
  appState, events yield nothing and actions fail with retcode
  5001 (`not_logged_in`). Disable the surface with
  `FB_BBP_DISABLED=1`.

## Tools

| Tool | What it does |
| --- | --- |
| `fb_status` | Is the session live, which user id, MQTT/listener liveness, last event time |
| `fb_profile` | Basic info for a user id (default: the account) |
| `fb_threads` | Recent Messenger threads (1:1 + groups) |
| `fb_thread_info` | Thread details: members, nicknames, admins (single id, or batch via `thread_ids`, max 10) |
| `fb_history` | Thread history: messages with reactions/mentions/quoted originals, plus `type: "event"` rows |
| `fb_send_message` | Send text, sticker, link, big emoji or location (mentions, quote-reply supported) |
| `fb_send_image` | Send an image file (path must be inside DIAS_HOME) |
| `fb_poll_messages` | Drain inbound events: messages, reactions, unsends, thread events, read receipts, typing |
| `fb_friends` | Friend list as the chat API exposes it |
| `fb_friend_requests` | Incoming friend requests (list only — accepting is not exposed) |
| `fb_create_group` | Create a group chat (if the library build supports it) |
| `fb_add_to_group` / `fb_remove_from_group` | Group membership admin |
| `fb_group_admin` | Promote/demote a group admin (sensitive) |
| `fb_rename_group` | Set a group thread's title |
| `fb_set_nickname` | Set a member's nickname in a thread |
| `fb_react` | React to a message |
| `fb_unsend` | Recall a sent message (fallback: delete for self) |
| `fb_pin_message` | Pin/unpin a message; `list` returns the library's raw payload |
| `fb_thread_theme` / `fb_thread_emoji` | Set or list thread themes; set the thread emoji |
| `fb_typing` | Show/hide the typing indicator |
| `fb_mark_read` | Deliberately mark a thread read, or everything seen (account-wide) |
| `fb_stickers_search` | Search the sticker catalogue (ids feed `fb_send_message`) |
| `fb_edit_message` | Edit a sent message — fire-and-forget, result says `confirmed: false` |
| `fb_share_contact` | Share a user's contact card into a thread |
| `fb_resolve_photo` | Resolve a photo id to its direct URL |
| `fb_logout` | End the session server-side and delete local session files (requires `confirm: true`) |

## Scope — honest limits

* **Messenger only.** The chat API cannot post to the profile feed or
  to Facebook Groups (the social kind); Meta discontinued the Groups
  API in 2024 and the unofficial chat client never covered feeds.
  Feed posting would need a cookie-based web (mbasic) client — not
  shipped in v0.1; if it lands it will be marked experimental.
* **Unofficial API.** `ws3-fca` is a reverse-engineered web
  client. Meta may rate-limit, checkpoint, or lock accounts that
  automate — **use a secondary/test account**, exactly like the Zalo
  Personal bridge advises. A datacenter IP makes checkpoints more
  likely at first login; approving the sign-in once usually settles it.
* **Security:** the server speaks stdio only (no network listener).
  The session file is mode 0600. Message bodies are never logged
  (stderr carries diagnostics only). The password exists only in the
  `login-browser` process memory during the one-time web login.
