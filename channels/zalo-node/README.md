# Dias Zalo Node bridge (zca-js)

A Zalo **Personal** channel bridge for Dias, written in Node on top of
the unofficial [`zca-js`](https://zca-js.tdung.com/) library. It
replaced Dias's former Python bridge, keeping the same HTTP contract,
same port, and same security model, and adds the full action surface popularised by
[monas-team/zaloclaw](https://github.com/monas-team/zaloclaw) (MIT;
this bridge is an independent implementation against the public
zca-js API, organised after zaloclaw's published action reference).

> ⚠️ **Unofficial API.** Zalo offers no API for personal accounts and
> its ToS does not allow automation. zca-js is reverse-engineered;
> Zalo may rate-limit or lock accounts that automate. Use a secondary
> account. This project is not affiliated with Zalo / VNG.

## Why a second bridge?

| | Python bridge (`zalo-personal`) | This bridge (`zalo-node`) |
| --- | --- | --- |
| Library | `zalo-api` (zlapi), polling every 5s | `zca-js`, real-time WebSocket listener |
| Actions | ~20 endpoints | the compat endpoints **plus 155 actions** (groups, friends, polls, reminders, quick messages, auto-reply, catalog…) |
| Runtime | Python (PyInstaller binary) | Node ≥ 20 (ESM; TypeScript sources compiled in place, see Development) |

The desktop app keeps working unchanged: it already speaks this HTTP
contract via `dias-desktop/src/lib/zaloPersonal.ts` and adopts any
bridge whose `instance_id` matches `$DIAS_HOME/.zalo_bridge_id`.

**Wired into the desktop:** the Tauri launcher lazy-downloads the
standalone build of this bridge (Node SEA single executable, see
`scripts/build-sea.mjs`) from the `zalo-node-bridge-v1` GitHub release
into `$DIAS_HOME/bin/zalo-node-bridge`, verifies its SHA256, and starts
it on demand. Dev checkouts fall back to `node channels/zalo-node/server.js`.
You can also run it manually as below — the desktop will adopt it on
port 17890 like any other bridge instance.

## Development (TypeScript)

Sources are being migrated to TypeScript module by module (so far
`src/util.ts` and `src/state.ts`; the rest are still plain ESM).
`tsc` emits `.js` in place, so the runtime layout — and the desktop's
`server.js` dev fallback — is unchanged. After editing a `.ts` file,
rebuild before running or testing:

```bash
npm run build       # tsc: src/*.ts -> src/*.js (in place)
npm run typecheck   # tsc --noEmit
npm test            # builds first, then runs the smoke tests
```

zca-js's bundled types are broken under `moduleResolution: NodeNext`
(its exports map re-exports a directory), so the bridge carries a
local shim for the used API surface in `src/types/zca-js.d.ts`.

## Run

```bash
cd channels/zalo-node
npm install
npm run build   # needed once (and after editing any .ts source)
DIAS_HOME=~/.dias node server.js
```

## Packaging (standalone binary)

```bash
npm run build:sea   # → dist/zalo-node-bridge-<platform>-<arch>
```

Bundles the bridge into a single Node SEA executable (no Node, no
node_modules on the target machine). `.github/workflows/zalo-bridge.yml`
builds the per-OS binaries and publishes them to the
`zalo-node-bridge-v1` release, which is where the desktop app
lazy-downloads from.

On first boot there are no saved credentials, so the bridge starts a
QR login: open `http://127.0.0.1:17890/qr` and scan it with the Zalo
app. Credentials are saved (mode 0600) to
`$DIAS_HOME/zalo_personal/credentials.json`; later boots log in
directly. The bridge prints `DIAS_ZALO_BRIDGE_TOKEN=<hex>` on stdout —
the per-boot token every POST must present as `X-Bridge-Token`.

Environment:

| Variable | Default | Meaning |
| --- | --- | --- |
| `DIAS_HOME` | `~/.dias` | Dias state directory |
| `DIAS_ZALO_BRIDGE_PORT` | `17890` | Listen port (127.0.0.1 only) |
| `DIAS_ZALO_WELCOME` | `Chào mừng {name} đã tham gia nhóm! 🎉` | Group-join welcome template (empty disables) |
| `DIAS_ZALO_PASSIVE` | — | `1` enables the passive group-history JSONL log (`recall-group-history`) |
| `DIAS_ZALO_AUTOLOGIN` | on | `0` boots the HTTP server without logging in (tests) |
| `DIAS_ZALO_LANGUAGE` | `vi` | zca-js language |
| `DIAS_ZALO_USER_AGENT` | Chrome/Windows UA | User agent for login |

## HTTP contract (compat)

Identical to the Python bridge: `GET /status`, `GET /qr`,
`GET /messages` (drain), `GET /events` (SSE), and POST `/send`,
`/react`, `/recall`, `/send-image`, `/send-file`, `/send-voice`,
`/send-sticker`, `/group/rename|avatar|add-deputy|kick|block`,
`GET /group/members`, `POST /find-user`, `GET /user-info`,
`POST /lookup-phone`, `/lookup-qr`, `/qr-lookup-image` (PNG only).
Success is `{"ok": true}`; errors are `{"error": "..."}` with the
same status codes (400/401/403/404/415/502/503).

Inbound messages keep the Python queue shape
`{id, thread_id, thread_type, author_id, text, ts}` (plus additive
`cli_msg_id` / `author_name`). Only text messages enter the queue —
same as the Python bridge.

**Deprecation note (BBP migration, design §10.2.4):** the legacy
`GET /messages`, `GET /events`, and the compat POSTs (`/send`,
`/react`, `/recall`, `/send-image`, `/send-file`, `/send-voice`,
`/send-sticker`, `/group/*`, …) are **deprecated, still supported** —
they keep their exact legacy semantics (including the destructive
drain of `/messages`) for existing consumers. New consumers should
use the BBP v1 surface below.

## Actions (new)

`GET /actions` lists the catalogue; `POST /action` executes:

```json
{ "action": "send", "threadId": "123456789", "message": "Hello", "isGroup": false }
→ { "ok": true, "result": { ... } }
```

155 actions covering zaloclaw's groups: messaging (16), friends
(17 + 2 deprecated), groups & invites (30), polls (6), reminders (6),
conversations (17), quick messages & auto-reply (8), profile &
account (13), block & access control (12 — the non-Zalo ones are
bridge-local lists enforced on inbound messages), catalog & products
(8, Business), notes & boards (4), account settings (3), utilities
(5), passive history (2), channel control (3), lookups (2), plus a
`raw` escape hatch that calls any zca-js `api` method by name.

Honesty rules baked in:

- Actions whose zca-js method could not be confirmed from the public
  docs dispatch through candidate method names; if the installed
  zca-js build exposes none of them, the action returns **501** with
  the names tried — never a fake success.
- Zalo-deprecated endpoints (`get-online-friends`, `get-close-friends`,
  `get-group-chat-history`) return **410** with an explanation.
- `self-update` (an OpenClaw concept) returns **501**.

## Security

Same model as the Python bridge: loopback bind only; `Host` header
must be the bridge's own loopback address (anti DNS-rebinding); POSTs
require the per-boot `X-Bridge-Token` and
`Content-Type: application/json`; per-boot `instance_id` file (0600)
for desktop adoption; credentials file 0600; attachment paths must
resolve inside `$DIAS_HOME`; request bodies capped at 64 KB; message
content is never logged (ids/types only).

## BBP v1 (dual-stack)

Alongside the legacy contract above, the bridge speaks **BBP v1**
(the Dias Bridge Protocol; manifest in `bridge.json`, implementation
in `src/bbp.ts`). The legacy routes are untouched — BBP is additive.

| Endpoint | Auth | Meaning |
| --- | --- | --- |
| `GET /bbp/v1/hello` | none (bootstrap, like `/status` + `/qr`) | `{bridge_id, bridge_version, protocol_versions, instance_id, manifest_version, login_state, capabilities_hash}` — deliberately **no account PII** (no uid/name); identity is only available via the authed `account.status` action |
| `GET /bbp/v1/events` | `X-Bridge-Token` | SSE stream of `EventEnvelope`s: replays the bounded ring buffer (500), then live events; a `meta.heartbeat` envelope is written every 15 s |
| `GET /bbp/v1/events/drain?after=<event_id>` | `X-Bridge-Token` | Bare JSON array of envelopes after the cursor (non-destructive; unknown/stale cursor returns the whole buffer) |
| `POST /bbp/v1/actions` | `X-Bridge-Token` + JSON | `{action_id, action, address?, params}` → `{status, retcode, data?, echo}`; every well-formed call answers HTTP 200 with the response envelope |

Implemented actions: `message.send`, `message.react`,
`message.delete`, `typing.start`, `conversation.get`,
`conversation.members`, `user.get`, `account.status`,
`account.logout`. Honestly unsupported (retcode 4001):
`message.edit`, `message.unreact` (no remove-reaction in the action
catalogue), `typing.stop` (zca-js typing is one-shot), `history.list`.

**Endpoint file:** after listen, the bridge writes
`$DIAS_HOME/zalo_personal/bbp-endpoint.json` (mode 0600) containing
`{port, instance_id, token}` so a supervisor that did not spawn the
process — including an adopted bridge — can find and authenticate to
it (design §9.2 mechanism 2).

## Tests

```bash
npm test   # node --test — boots the bridge offline, checks the contract
```

Live behaviour (real sends, group admin, polls…) requires scanning
the QR with a real Zalo account once; the smoke tests deliberately
cover everything that can be verified without one.
