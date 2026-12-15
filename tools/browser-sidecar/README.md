# Dias browser-automation sidecar

A persistent Node process that drives headless Chromium through
[playwright-core](https://playwright.dev), spoken to over stdio with
line-delimited JSON-RPC 2.0. It backs Dias's `browser_*` builtin tools
(`braining/dias-core/src/tools/browser.rs`), which spawn it lazily, keep
it alive across calls, and restart it once if it dies. It is not a
user-facing entry point.

## Bot Browser v2: a per-bot pool

Since v2 the sidecar is a pool, built on one rule: **ownership is
permanent, liveness is rented.**

- **Every bot owns a profile on disk** at
  `$DIAS_HOME/bots/<bot_id>/browser/` (`storage-state.json` +
  a `profile.json` identity note). `$DIAS_HOME` resolves like the
  Rust side: the env var, else `~/.dias`.
- **Live resources are pooled**: a small array of Chromium processes
  ("shards", up to 6 contexts each) hosts one isolated `BrowserContext`
  per bot and one page per context. Shards launch lazily and close
  when empty. Bots never see each other's cookies or storage.
- **Tiers**: *hot* = page open, *warm* = context alive with the page
  closed, *cold* = nothing live, only the on-disk profile. A sweep
  cools idle bots down (defaults: hot → warm after 2 min idle,
  warm → cold after 5 min). Opening a page enforces the caps by
  cooling/evicting the least-recently-used *other* bot.
- **Caps** derive from total RAM (≤9 GB → hot 2 / warm 6;
  ≤17 GB → hot 4 / warm 12; otherwise hot 8 / warm 24) and can be
  overridden with `DIAS_BROWSER_HOT_CAP` / `DIAS_BROWSER_WARM_CAP`.
  Idle timeouts and the sweep interval are likewise overridable:
  `DIAS_BROWSER_HOT_IDLE_MS`, `DIAS_BROWSER_WARM_IDLE_MS`,
  `DIAS_BROWSER_SWEEP_MS`.
- **Persistence**: a bot's `storageState` (cookies + localStorage) is
  loaded when its context is created and saved whenever it cools,
  is evicted, is closed, and opportunistically (debounced) after
  navigations. Closing or evicting a bot never loses its logins.

**Honest limit**: storage state covers cookies + localStorage — the
login state of most sites. IndexedDB and service-worker state are
*not* captured; full persistent-context profiles are a later step.

## Setup

```sh
npm install   # installs playwright-core only — no browser download
npm test      # pool integration test (needs a Chromium, see below)
```

A Chromium executable is resolved at launch, in this order:

1. `$DIAS_CHROMIUM_PATH`
2. The Playwright browser cache (`~/.cache/ms-playwright` on Linux,
   `~/Library/Caches/ms-playwright` on macOS,
   `%LOCALAPPDATA%\ms-playwright` on Windows) — **headless-shell
   builds first** (the shell is ~30–40% lighter and its CDP
   screencast covers live view), then full `chromium-*` builds
3. Common system Chrome/Chromium installs

When `http_proxy`/`https_proxy` is set in the environment, Chromium
is routed through it (one shared relay for all shards); proxies whose
URL carries credentials go through a local CONNECT relay that
attaches `Proxy-Authorization` preemptively (Chromium itself only
answers 407 challenges — the pattern proven in
`channels/facebook-personal/login-browser.js`).

## Protocol

Requests: `{"jsonrpc":"2.0","id":N,"method":"open","params":{...}}`
(one per line). Responses carry the matching `id` and either `result`
or `error: {code, message, data: {code}}`, where `data.code` is a
stable machine string (`CHROMIUM_NOT_FOUND`, `NO_PAGE`, `BAD_REF`,
`BAD_TARGET`, `NAV_FAILED`, `INVALID_PARAMS`, `INTERNAL`,
`NO_SUCH_OPTION`).

Every method takes an optional `bot_id` (default `"default"`).

| Method        | Params                            | Result                                             |
| ------------- | --------------------------------- | -------------------------------------------------- |
| `open`        | `{bot_id?, url}` (http/https)     | snapshot                                           |
| `snapshot`    | `{bot_id?}`                       | `{title, url, text, elements[], element_count, bot_id}` |
| `click`       | `{bot_id?, ref}`                  | snapshot (after the click settles)                 |
| `type`        | `{bot_id?, ref, text, submit?}` or `{bot_id?, fields: [{ref, text}…≤12], submit?}` | snapshot (batch results on `fields`); a `<select>` target resolves `text` as option label → value → index via `selectOption`, else `NO_SUCH_OPTION` listing the options; snapshots list each select's `options` + `selected_label` |
| `close`       | `{bot_id?}`                       | `{closed: true, was_open}` — cools that bot fully, profile kept |
| `status`      | `{}`                              | `{bots[], cold_bots[], help_requests[], control_held_bots[], downloads[], shards, caps, counts}` |
| `view_start`  | `{bot_id?}`                       | `{viewing: true, bot_id}` — frames follow as notifications (below) |
| `view_stop`   | `{bot_id?}`                       | `{viewing: false, bot_id}`                         |
| `input`       | `{bot_id?, kind, ...}`            | `{ok: true, bot_id}` — human mouse/key input (below) |
| `control_set` | `{bot_id?, held}`                 | `{bot_id, held}` — the action barrier (below)      |
| `help_set`    | `{bot_id?, reason \| null}`       | `{bot_id, help}` — set/clear a help request        |
| `fill_login`  | `{bot_id?, username, password}`   | `{filled: true, bot_id, fields: ["username","password"]}` |

## Live view, takeover, help (v2)

**Screencast.** `view_start` runs a CDP `Page.startScreencast`
(jpeg, quality 55, ≤1280×800) on the bot's page — rehydrating and
reopening its last URL first if it was warm/cold. Every frame is
written to stdout as a *notification* (no `id`):

```json
{"jsonrpc":"2.0","method":"frame","params":{"bot_id":"...","jpeg_base64":"...","width":1138,"height":800}}
```

Each frame is acked (`screencastFrameAck`) so Chromium keeps
sending. Frames are emitted **only while viewing**; `view_stop`
stops the screencast. One CDP session per bot page is shared with
`input`. Input coordinates are CSS pixels of the page viewport —
the same space the screencast presents when the frame is unscaled.

**Input.** `input` with `kind: "mouse"` dispatches CDP
`Input.dispatchMouseEvent` — `action: down|up|move` (with `x`, `y`,
optional `button`) or `action: "wheel"` (with `deltaX`/`deltaY`).
`kind: "key"` dispatches a `keyDown`/`keyUp` pair for `key`
(`"Enter"`, `"Tab"`, `"a"`, …); pass `text` for printable input so
the character actually lands in a field.

**Action barrier.** `control_set {held: true}` means a human is
driving. While held, the bot methods `open`/`click`/`type` for that
bot are refused immediately with a JSON-RPC error
`{code: -32001, data: {code: "CONTROL_HELD"}}` — refused, never
queued; one driver at a time. `input`, `view_*`, `snapshot`,
`status` and `close` stay available. Control state is kept per bot
outside the live pool entries, so it survives the bot cooling;
`status` reports it per bot and pool-wide.

**Help requests.** A bot that hits a wall it should not pass alone
(2FA, a login wall) calls `help_set {reason}`; the request shows in
`status` as `help: {reason, since_ms}` per bot and in
`help_requests` pool-wide (it survives cooling too). It is cleared
by `help_set {reason: null}` or by `control_set {held: false}` —
releasing control implies the human resolved it. Taking control
(`held: true`) does *not* clear it.

**fill_login.** Fills the current page's login form — the first
visible `input[type=password]` and the nearest visible text/email
input before it — from values the caller supplies (the Rust side
gates this behind its own permission and feeds it from the vault).
**Secrecy rule:** the values are never logged and never included in
any result, snapshot or status; snapshots additionally omit the
values of password fields altogether, so a filled credential cannot
ride out in page state either. A page with no login form gets a
clean `NO_LOGIN_FORM` error.

**Downloads.** Every download a page starts is intercepted. The
policy file `$DIAS_HOME/browser-permissions.json` is re-read for
each event (`{"visit": ..., "submit": ..., "download": ...,
"fill_login": ...}`; missing file/keys = allow — `fill_login` is
the exception and is gated on the Rust side). `"download": "deny"`
cancels the download; otherwise it is saved into
`$DIAS_HOME/bots/<bot_id>/downloads/` (filename sanitized,
collisions deduped). The last 20 outcomes
(`{bot_id, filename, url, state: saved|denied|failed, path?}`) are
kept in `status.downloads`. A download error never crashes the pool.

Snapshot `elements` are the visible interactive elements
(`a, button, input, textarea, select, [role=button], [contenteditable]`,
capped at 200) with refs `e1…eN`, per bot page; the live handles are
kept page-side on `window.__diasRefs`, so refs stay valid until the
next snapshot or navigation on that bot's page. Page text is
`document.body.innerText` capped at 8000 chars.

A `snapshot`/`click`/`type` for a bot whose browser was released
rehydrates it — context restored from the saved state, page reopened
at its last URL. A bot that never opened anything gets an honest
`NO_PAGE` error.

## Memory watchdog (v3)

Caps bound the *number* of live bots and idle timeouts reclaim idle
memory, but neither measures actual memory: a pathological page or
slow Chromium growth inside a long-lived shard would be unbounded.
So shards are spawned **directly** (the pool owns an exact root PID
and kill handle) and attached with `chromium.connectOverCDP`;
Playwright's `launch()` does not expose the browser PID. Each
shard's profile dir is pool scratch (`$DIAS_HOME/browser-pool/
shard-<n>`, wiped at startup) — bot identity still lives only in
the per-bot storageState profiles, and bots always get fresh
isolated contexts, never the browser's default context. (A CDP
`browser.close()` only disconnects, so teardown also kills the
process tree if it lingers.)

Every sweep takes **one** process-table read (Linux: `/proc`
`VmRSS`; macOS: `ps`; Windows: one PowerShell CIM query) and sums
each shard's process-tree RSS. The pure decision function then
recycles **at most one shard per sweep**, by priority:

1. a shard over `DIAS_BROWSER_SHARD_RSS_CAP_MB` (default 600) —
   reason `shard_rss_cap`;
2. the pool over `DIAS_BROWSER_POOL_RSS_BUDGET_MB` (default 25% of
   RAM, floor 800) — the fattest shard, reason `pool_rss_budget`;
3. a shard older than `DIAS_BROWSER_SHARD_MAX_AGE_MS` (default 2h)
   with no hot bots — reason `shard_max_age`.

A shard hosting a bot a human is **driving** (control held) or
**watching** (active view) is never recycled. Recycling saves each
bot's state first (the same save as cooling), kills the tree, and
drops the shard; bots reopen lazily from profile + last URL, so a
recycle is invisible except a page reload. Where the process table
cannot be read, the watchdog stays inert and RSS reports as `null`
— it never guesses.

`status` exposes the measurements: `shard_details` (per shard:
`pid`, `rss_mb`, `age_ms`, `bots`; top-level `shards` stays a plain
count), `pool_rss_mb`, `pool_rss_budget_mb`, and `recycles`
(`total`, `last_at_ms`, `last_reason`). Note RSS is not PSS:
shared pages are counted once per process that maps them, so tree
RSS overstates unique memory — it is a bound, not an audit.

## v2 limits

- One page per bot — no tabs, no parallel sessions per bot.
- The screencast streams only while a view is open (there is no
  recording), at Chromium's own frame cadence — a static page sends
  few frames; input coordinates are the viewport's CSS pixels.
- No file uploads yet (downloads are handled, see above).
- Persisted state covers cookies + localStorage only (see above).
- Refs are per-snapshot: any navigation or new snapshot invalidates
  refs from earlier snapshots (`BAD_REF` tells the caller to
  re-snapshot).

## Tests

`npm test` runs three integration suites against the real sidecar
and local test pages. `tests/pool.test.mjs` proves per-bot
isolation, cold-tier persistence to the on-disk profile, and state
restoration after eviction. `tests/view.test.mjs` proves the v2
layer: screencast frames flow and stop on request; the action
barrier refuses bot actions with `CONTROL_HELD` while human
`input` still drives the page; help requests surface in `status`
and clear on control release; `fill_login` fills a form whose
submit carries the values, while the password never appears in any
sidecar output line; downloads are saved per bot and a
`download: deny` policy flips the next one to denied.
`tests/watchdog.test.mjs` proves the v3 layer in two scenarios:
with default caps, `status` shows a real per-shard pid + RSS
measurement; with a 1 MB shard cap, an over-cap shard is recycled
(reason recorded, bot state restored on reopen), a held bot's
shard is NOT recycled across multiple sweeps, and releasing
control lets the next sweeps recycle again. All suites need a
Chromium from the cache above; if none can launch they print a
loud SKIP banner instead of passing vacuously.
