# P2 SPIKE RESULTS — Baileys session-restore viability (WhatsApp Personal bridge)

**Verdict: VIABLE-WITH-CAVEATS.** Everything that can be proven without a live
WhatsApp connection is proven: the auth store round-trips across processes and
its registered-state restore branch consumes paired-looking state without
regenerating identity. The one thing this VM cannot prove is the live network
path — its egress proxy passes HTTPS (very slowly) but a WSS connection to
WhatsApp never completed here, so QR pairing and live session restore remain
user-gated on a real machine (see "Remaining user-gated step").

- Library: `@whiskeysockets/baileys` **7.0.0-rc14** (pinned in `package.json`),
  with `https-proxy-agent` 9.1.0 and `pino` 10.4.0.
- Runtime: Node **v24.22.1**.
- WA version observed live (run1-proxy fetch): `[2, 3000, 1043857760]`, `isLatest: true`.
- All runs used `useMultiFileAuthState` — the exact auth store the bridge will use.

## Per-item results

| # | Item | Verdict | Evidence |
|---|------|---------|----------|
| 1 | QR generation (network) | **NOT PROVEN on this VM** | `logs/run1-direct.log`, `logs/run1-proxy.log`, `logs/run2-proxy.log` — every socket attempt sat at `connecting`; no QR was ever emitted (no `logs/run2-proxy.qr.txt` exists). |
| 2 | Persistence round-trip (network-free) | **PROVEN** | `logs/persist-a.log` (`PERSIST_A PASS`), `logs/persist-b.log` (`PERSIST_B PASS`, 9/9 checks), `logs/persist-a.meta.json` |
| 3 | Registered-state restore branch (auth layer) | **PROVEN at the state layer only** | `logs/registered-load.log` (`REGISTERED_LOAD PASS`, 4/4 checks) |
| 4 | Logged-out classifier | **PROVEN (unit tests)** | `logs/test-run.log` — 6 pass / 0 fail |
| 5 | Network via this VM's egress proxy | **PARTIAL: HTTPS proven, WSS not established** | `logs/run1-proxy.log` (version fetch OK in ~78s), `logs/run2-proxy.log` (240s at `connecting`, no QR/open) |

### 1. QR generation — not proven here

Three bounded socket attempts, none emitted a QR:

- **run1-direct** (no proxy): `connecting`, timed out ~38s. This VM's direct
  egress is blocked; expected. (`logs/run1-direct.summary.json`)
- **run1-proxy** (https-proxy-agent): WA version fetch succeeded through the
  proxy (~78s), then the socket sat at `connecting` for its full 40s window.
  No QR, no open, `creds.update` never fired, nothing persisted
  (`credsJsonExistsAfter: false`). In-memory creds *were* generated
  (noiseKey/identityKey/signedPreKey/registrationId present).
- **run2-proxy** (version pinned to `[2,3000,1043857760]`, `connectTimeoutMs`
  raised to 120s, whole run bounded at 240s, persist-run auth dir): socket
  created at +426ms (pinning eliminated the 78s fetch), `connecting` at
  +443ms — and still `connecting` when the 240s bound hit. No QR, no open,
  `credsUpdates: 0`, no errors, no close before the bound.

Honest reading: WSS to WhatsApp could not be established through **this VM's**
egress proxy within 240s, while HTTPS through the same proxy works (slowly).
That is an environment limitation of the test VM, not a Baileys defect —
nothing in any log implicates the library. QR-over-network stays unproven
here; live pairing remains user-gated on a real machine.

### 2. Persistence round-trip — PROVEN

`src/persist.ts` drives the store exactly as the bridge will, with no network:

- **Process A** (`--mode write`, fresh dir `state/persist/auth`): loaded the
  fresh state, awaited `saveCreds()` **explicitly**, then wrote one `session`
  key and one `app-state-sync-key` key through `state.keys.set` and read both
  back in-process. Files on disk afterwards: `creds.json`,
  `session-spike-session-1.json`, `app-state-sync-key-spike-sync-key-1.json`.
  creds.json sha256: `94731f11a403ceeb83a35310d992878e42e14bcd3144042cd8e3cfd9facc57a7`;
  semantics: `registered: false`, noiseKey/identityKey present,
  `signedPreKey.keyId: 1`, `registrationId: 165`.
- **Process B** (`--mode read`, a separate process on the same dir): all 9
  assertions passed — creds.json sha256 identical, file list identical,
  semantic fields identical, identity-key fingerprint (sha256 of the private
  key material; material itself never logged) identical, both stored keys
  readable after restart, and the on-disk creds parse via `BufferJSON.reviver`
  with the same registrationId.

This is precisely the proof run1 could not reach: run1's socket never fired
`creds.update`, so `saveCreds()` was never triggered and nothing was written.

### 3. Registered-state restore branch — PROVEN at the state layer only

The persist auth dir was copied to `state/registered/auth` and its creds.json
edited (plain JSON handling) to `registered: true`,
`me: { id: "6281200000000@s.whatsapp.net", name: "Spike" }`.
`src/registered-load.ts` then loaded it with `useMultiFileAuthState`:
`creds.registered === true`, `creds.me.id` matches, noise/identity keys still
present, and **`registrationId` unchanged (165)** — Baileys' restore branch
consumes paired-looking state without regenerating identity keys.

**Boundary:** this proves the *state layer* only. It does **not** prove a live
session was restored — no socket was created in this step, and the server
handshake against WhatsApp is item 1's (unproven-here) problem.

### 4. Logged-out classifier — PROVEN (unit tests)

`test/classify.test.js` against `src/classify.ts`: **6 pass / 0 fail**
(`logs/test-run.log`). Covered: 401 `loggedOut` → `logged_out` verdict with
`stateDead: true`; 515 `restartRequired` → `restart`, state kept; 408
`timedOut` and 428 `connectionClosed` → `reconnect`; error without a status
code → `reconnect` (transient assumption); 500 `badSession` is **not**
classified `logged_out` (only 401 kills state). Tests use synthetic
Boom-shaped errors carrying the real `DisconnectReason` codes — a live 401
from WhatsApp's servers was not observed (no live session was ever
established on this VM), so the unit tests are the evidence for this item.
No classifier fix was needed; `classify.ts` is unchanged from the original
spike commit.

Execution note: `npm test` (build + `node --test`, exactly as specified)
passes end-to-end — see `logs/test-run.log` (`npm test exit=0`). Two earlier
attempts timed out in the `tsc` step while this VM was at load average
~47–68 from unrelated parallel workers; once the load dropped, the same
command completed in ~80s. The suite's own runtime once imports resolve is
milliseconds; the ~39s duration in the log is Baileys import time under
load.

### 5. Network via proxy — HTTPS proven, WSS not established

- HTTPS through the egress proxy **works**: run1-proxy's
  `fetchLatestBaileysVersion` returned `[2, 3000, 1043857760]`
  (`isLatest: true`) — but took **~78s** for that one small fetch.
- WSS through the same proxy **never completed**: not in run1-proxy's 40s
  socket window, and not in run2-proxy's 240s bound with a 120s connect
  timeout and the version fetch removed from the path.

## Remaining user-gated step (exact)

On a real user machine with normal (direct) egress:

1. Start the bridge/runner against an empty auth dir → it must emit a QR.
2. Scan the QR with the phone (WhatsApp → Linked devices) → pairing completes;
   `creds.update` fires and the paired creds are saved to disk.
3. Kill and restart the process → it must reconnect to `open` **without** a
   new QR, using only the saved auth state.

Only step 3 on a real connection proves live session restore end-to-end. It
cannot be done from this VM (see item 5) and no part of it is claimed here.

## Findings the bridge build must carry

- **Proxy support from env:** the bridge should accept a proxy agent from the
  environment (e.g. `HTTPS_PROXY`) when present and pass it as both the
  socket `agent` and `fetchAgent` to `makeWASocket` — the spike's run1/run2
  did exactly this. On user machines direct connection is the normal path;
  the proxy is an environment accommodation, never a requirement.
- **Pin/cache the WA version:** `fetchLatestBaileysVersion` cost ~78s through
  this proxy and sits on the connection critical path. With the version
  pinned, run2 created its socket in **426ms**. The bridge should pin a known
  version (refreshing it out-of-band) instead of fetching per connect.
- **`saveCreds` timing:** nothing reaches disk until `creds.update` fires and
  the handler awaits `saveCreds()` (or it is called explicitly). A socket
  stuck at `connecting` persists **nothing** (run1). The bridge must wire
  `creds.update → saveCreds()` from the start and must not treat a missing
  creds.json before first pairing as an error.
- **Timeout budgets:** Baileys' default `connectTimeoutMs` is 20s — too tight
  for slow/proxied networks. The spike's final run used 120s connect /
  240s overall and the socket *still* never left `connecting` here; a long
  `connecting` state should be surfaced as a network-path problem, not an
  auth problem, and the bridge should budget generously and back off rather
  than declaring the session dead. Only a 401 (`logged_out`, see classifier)
  may kill saved state.
- **Auth store:** `useMultiFileAuthState` is proven fit for the bridge's
  session persistence, including `state.keys` for session and
  app-state-sync keys across process restarts.

## Files

- Harness: `src/run.ts` (socket attempts; `--wa-version` / `--connect-timeout-ms`
  added by the finisher for run2), `src/persist.ts`, `src/registered-load.ts`,
  `src/classify.ts` (unchanged) + `test/classify.test.js` (unchanged).
- Logs: `logs/run1-direct.*`, `logs/run1-proxy.*`, `logs/run2-proxy.*`,
  `logs/persist-a.log`, `logs/persist-b.log`, `logs/persist-a.meta.json`,
  `logs/registered-load.log`, `logs/test-run.log`.
- `state/` (auth dirs, contains private key material) and `dist/` /
  `node_modules/` are gitignored and intentionally not committed.
