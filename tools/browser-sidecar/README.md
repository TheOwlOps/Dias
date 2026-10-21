# Boom browser-automation sidecar

A persistent Node process that drives one headless Chromium through
[playwright-core](https://playwright.dev), spoken to over stdio with
line-delimited JSON-RPC 2.0. It backs Boom's `browser_*` builtin tools
(`crates/boom-core/src/tools/browser.rs`), which spawn it lazily, keep
it alive across calls, and restart it once if it dies. It is not a
user-facing entry point.

## Setup

```sh
npm install   # installs playwright-core only — no browser download
```

A Chromium executable is resolved at launch, in this order:

1. `$BOOM_CHROMIUM_PATH`
2. The Playwright browser cache (`~/.cache/ms-playwright` on Linux,
   `~/Library/Caches/ms-playwright` on macOS,
   `%LOCALAPPDATA%\ms-playwright` on Windows) — full `chromium-*`
   builds first, then `chromium_headless_shell-*`
3. Common system Chrome/Chromium installs

When `http_proxy`/`https_proxy` is set in the environment, Chromium
is routed through it; proxies whose URL carries credentials go through
a local CONNECT relay that attaches `Proxy-Authorization` preemptively
(Chromium itself only answers 407 challenges — the pattern proven in
`channels/facebook-personal/login-browser.js`).

## Protocol

Requests: `{"jsonrpc":"2.0","id":N,"method":"open","params":{...}}`
(one per line). Responses carry the matching `id` and either `result`
or `error: {code, message, data: {code}}`, where `data.code` is a
stable machine string (`CHROMIUM_NOT_FOUND`, `NO_PAGE`, `BAD_REF`,
`BAD_TARGET`, `NAV_FAILED`, `INVALID_PARAMS`, `INTERNAL`).

| Method     | Params                 | Result                                             |
| ---------- | ---------------------- | -------------------------------------------------- |
| `open`     | `{url}` (http/https)   | snapshot                                           |
| `snapshot` | `{}`                   | `{title, url, text, elements[], element_count}`    |
| `click`    | `{ref}`                | snapshot (after the click settles)                 |
| `type`     | `{ref, text, submit?}` | snapshot                                           |
| `close`    | `{}`                   | `{closed: true, was_open}` (process stays alive)   |

Snapshot `elements` are the visible interactive elements
(`a, button, input, textarea, select, [role=button], [contenteditable]`,
capped at 200) with refs `e1…eN`; the live handles are kept page-side
on `window.__boomRefs`, so refs stay valid until the next snapshot or
navigation. Page text is `document.body.innerText` capped at 8000
chars.

## v1 limits

- One browser, one page, one session — no tabs, no parallel sessions.
- No downloads, no file uploads, no screenshots.
- Refs are per-snapshot: any navigation or new snapshot invalidates
  refs from earlier snapshots (`BAD_REF` tells the caller to
  re-snapshot).
