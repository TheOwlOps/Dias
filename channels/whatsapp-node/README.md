# WhatsApp Personal bridge for Boom

A Node + TypeScript bridge that connects a **personal WhatsApp
account** to Boom over the BBP v1 protocol (`/bbp/v1/hello`,
`/bbp/v1/events` SSE + drain, `/bbp/v1/actions`), mirroring the Zalo
Personal bridge (`channels/zalo-node/`) as the reference
implementation. It uses [Baileys](https://github.com/WhiskeySockets/Baileys)
(`@whiskeysockets/baileys`, pinned `7.0.0-rc14`) — an unofficial,
WhatsApp-Web-style client.

`bridge.json` is the machine-readable manifest (id
`whatsapp-personal`, default port **17891**, state dir
`$BOOM_HOME/whatsapp_personal`). Its capabilities mirror the Rust
core's `whatsapp_personal_capabilities()` exactly and are pinned to
the in-code constants by a drift-guard test.

## ⚠️ Unofficial route — ban risk

This bridge logs in as a WhatsApp Web device on a real personal
account. That is **not** an official API: WhatsApp may restrict or
ban accounts that use unofficial clients, especially with bot-like
behaviour (bulk sends, messaging strangers, high volume).

The bridge reduces the risk; it cannot eliminate it:

* Every outbound send passes through a **pacer**: sends are
  serialized FIFO with a gap of **1200 ms + up to 800 ms random
  jitter**, and a **daily soft cap of 250 sends** — past the cap,
  sends fail loudly (BBP retcode `5003`, code `PACING_DAILY_CAP`)
  instead of going out.
* Nothing is sent automatically on login; there is no bulk or
  broadcast feature.

Use a number you can afford to lose, keep volume human, and prefer
the official WhatsApp Cloud channel for business messaging.

## The risk acknowledgement gate

Starting a **new** login is gated behind an explicit risk
acknowledgement:

* `account.ack_risk` (a BBP action, token-gated like every action)
  persists `<stateDir>/risk-ack.json` (mode 0600):
  `{ "acknowledged": true, "at": "<ISO timestamp>" }`.
* While that file is absent, `account.login.start`, `POST
  /login/start` and `POST /login/pairing` are refused with
  **retcode 3003** / code `RISK_NOT_ACKNOWLEDGED` — **no QR is
  generated and no socket login attempt starts**.
* A **restored** (already-paired) session is *not* gated: if the
  saved Baileys auth state is registered, the bridge reconnects on
  boot without any acknowledgement. The gate guards starting a new
  login only.
* `GET /status` exposes `risk_acknowledged` and `login_state`.

## Login

Two flows (both declared in `bridge.json`):

1. **QR** — `POST /login/start` (token + ack) starts a login
   session; when Baileys emits a QR, the bridge renders it to a PNG
   served at `GET /login/qr/<sessionId>`. The unguessable session
   id is the credential for that one route (the only token
   exemption besides hello) and the QR expires within **120 s**.
   Scan it in WhatsApp → *Linked devices*.
2. **Pairing code** — `POST /login/pairing` (token + ack) with
   `{ "phone": "<international number>" }` returns `{ code }` from
   Baileys `requestPairingCode`; enter it in *Linked devices → Link
   with phone number instead*.

On a successful link (including the normal `515 restartRequired`
socket restart right after pairing) the auth state under
`<stateDir>/auth/` (Baileys multi-file auth state) is the session:
it is persisted on `creds.update`, reloads on boot, and is wiped by
`account.logout` / `POST /logout`. A `401 loggedOut` close means the
saved state is dead — the bridge stops reconnecting and reports
`login_state: "logged_out"`; log in again (the ack persists, so no
re-acknowledgement is needed).

Reconnect policy (ported from the P2 spike's close classifier):
`401` → dead, stop; `515` → immediate socket restart with the same
auth; anything else → backoff reconnect (5 s → 15 s → 30 s → 60 s).

## HTTP surface & security

* Binds `127.0.0.1` only. Every request's `Host` must be the
  bridge's own loopback address, else 403.
* Every route except `GET /bbp/v1/hello` and the QR asset requires
  the per-boot `X-Bridge-Token`, checked **before routing** (unknown
  paths get 401, not 404). The token is printed once on stdout as
  `BOOM_BRIDGE_TOKEN=<64 hex>` and written to
  `<stateDir>/bbp-endpoint.json` (0600, atomic) with the port and
  instance id; `bridge-instance.json` sits beside it.
* `GET /status` (token-gated): `status`, `login_state`, `connected`,
  `error`, `qr_available`, `login_session_id`, `pairing_code`,
  `risk_acknowledged`, `instance_id`, `bridge`, `account`,
  `pacing`.
* CORS reflects only Tauri/loopback origins, never `*`. Request
  bodies are capped at 64 KiB. Message content is never logged.
* `hello` contains no account PII by construction (no phone, name
  or JID).

## Configuration (env)

| Env | Default | Meaning |
|---|---|---|
| `BOOM_HOME` | `~/.boom` | Boom home; state lives in `$BOOM_HOME/whatsapp_personal` (dir 0700) |
| `BOOM_WHATSAPP_BRIDGE_PORT` | `17891` | Listen port (`0` = ephemeral, for tests) |
| `BOOM_WHATSAPP_AUTOLOGIN` | on (`0` disables) | Reconnect a registered saved session on boot |
| `BOOM_WHATSAPP_FETCH_LATEST_VERSION` | off (`1` enables) | Fetch the latest WA version at socket creation instead of the pinned one |
| `HTTPS_PROXY` / `https_proxy` | — | When set, the socket uses an `HttpsProxyAgent` (fetch + WebSocket) |

The WhatsApp Web version is **pinned** (`[2, 3000, 1043857760]`,
the spike-proven value): fetching it at runtime worked in the spike
but took ~78 s through the development VM's proxy, so the fetch is
opt-in via the env above.

## Development

```sh
npm install
npm test        # tsc build + node --test (fake Baileys socket; no network)
npm start       # node server.js (after a build)
npm run build:sea   # single-executable build (scripts/build-sea.mjs)
```

Node ≥ 20. Source is TypeScript compiled in place to sibling `.js`
files (the Zalo bridge convention).

## Verification status

The full test suite runs against a **fake Baileys socket** and
covers the BBP contract, event mapping, pacing, classifier and ack
gate. Auth-state persistence was proven by the P2 spike (multi-file
auth state save/load round-trips byte-identically). **A live
WhatsApp pairing has not been performed from the development
environment** — the WebSocket to WhatsApp could not be established
through that VM's proxy in the spike — so the first real pairing is
user-gated and remains unverified.
