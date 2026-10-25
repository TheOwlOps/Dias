# Boom Facebook Personal Bridge

A **lightweight** bridge that lets Boom drive a **personal Facebook
account** — the same pattern as the Zalo Personal bridge
(`channels/zalo-node/`): a standalone process holds the account's
session and exposes actions; Boom itself never sees the password.

```
Facebook (web/MQTT)  <-->  server.js (ws3-fca)  <-->  Boom core (MCP stdio)
```

## Why an MCP server

Boom already ships an MCP client: any stdio MCP server listed in
`$BOOM_HOME/mcp.json` becomes tools the bots can call
(`mcp_<server>_<tool>`). This bridge is exactly that — no Boom core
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
`listenMqtt`, thread/user/group calls), and needs Node ≥ 20. `lib.js`
is the single seam to the library, so swapping forks later is a
one-file change. Boom's core stays Rust; the bridge is a separate,
optional process that is NOT bundled with the desktop app.

## Setup

```bash
cd channels/facebook-personal
npm install

# 1) One-time session setup — COOKIE IMPORT (the supported path):
#    Log in once in a real browser (approve the two-step check on your
#    own device), export the facebook.com cookies (the export MUST
#    include the httpOnly cookies c_user and xs), then:
BOOM_HOME=~/.boom node import-cookies.js cookies.json
#    -> {"status":"connected","user_id":"..."} (session saved, mode 0600)
#
#    Why not the password? Password login through the unofficial chat
#    client is BROKEN against current Facebook: it answers
#    "Wrong username/password" even for a correct password (verified
#    2026-10-21 — the same credentials logged straight in on the web).
#    login.js is kept only as a legacy experiment; do not rely on it.

# 2) Register the bridge in Boom's MCP config ($BOOM_HOME/mcp.json):
BOOM_HOME=~/.boom npm run register
#    -> {"status":"registered","server":"facebook-personal",...}
#    (register-mcp.js merges the entry in place; other servers in
#    mcp.json are preserved and the file keeps mode 0600)
```

Then restart Boom (or refresh the MCP servers) and the tools appear
as `mcp_facebook-personal_fb_*`, available to bots whose
`allowed_tools` include them.

Session file: `$BOOM_HOME/facebook_personal/appstate.json`
(override with `FB_APPSTATE_PATH`). If Facebook expires the session,
tools say so — log in on the web again and rerun `import-cookies.js`.

## Tools

| Tool | What it does |
| --- | --- |
| `fb_status` | Is the session live, and which user id |
| `fb_profile` | Basic info for a user id (default: the account) |
| `fb_threads` | Recent Messenger threads (1:1 + groups) |
| `fb_thread_info` | Thread details: members, nicknames, admins |
| `fb_history` | Recent messages of a thread |
| `fb_send_message` | Send text (mentions, quote-reply supported) |
| `fb_send_image` | Send an image file (path must be inside BOOM_HOME) |
| `fb_poll_messages` | Drain inbound messages received while running |
| `fb_friends` | Friend list as the chat API exposes it |
| `fb_create_group` | Create a group chat (if the library build supports it) |
| `fb_add_to_group` / `fb_remove_from_group` | Group membership admin |
| `fb_rename_group` | Set a group thread's title |
| `fb_set_nickname` | Set a member's nickname in a thread |
| `fb_react` | React to a message |
| `fb_unsend` | Recall a sent message (fallback: delete for self) |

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
  `login.js` process memory during the one-time login.
