# 🔌 API Reference — Dias Core Server

The HTTP API served by Dias's Rust core: the Axum server in `braining/dias-core/src/server/` (route table in `server/mod.rs`, authentication in `server/auth.rs`). This is the API the desktop app, the mobile client, and scripts talk to.

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

> [!IMPORTANT]
> **Token authentication is required.** Every `/api/*` route that is not explicitly exempt (see [Authentication](#authentication)) requires the per-install token — `Authorization: Bearer <token>` or `X-Dias-Token: <token>`. The token is a random 256-bit secret generated once per install and stored at `$DIAS_HOME/.api_token` with file mode `0600`. A loopback bind alone is not authentication, and no `Origin` value bypasses the token check.

---

## Base URL and binding

```text
http://127.0.0.1:18080
```

| Setting | Value |
|---|---|
| Bind address | `127.0.0.1` only — never exposed to the external network by the server itself |
| Port | `DIAS_API_PORT` environment variable, default `18080` (`server::resolve_port`) |
| Implementation | Axum server in `braining/dias-core/src/server/`; binary `dias-core-server`, also embedded in-process by the desktop app |
| Request body cap | 12 MiB global cap (`MAX_BODY_BYTES`); JSON bodies must be a JSON object |
| Content-Type | JSON endpoints require `Content-Type: application/json`; a non-JSON content type, or a non-empty body with no content type, is rejected with `415` |

```mermaid
flowchart LR
    A["Client<br/>(desktop, mobile, script)"] -->|"Authorization: Bearer token"| B{"Auth gate<br/>server/auth.rs"}
    B -->|"exempt route"| C["Handler"]
    B -->|"valid token"| C
    B -->|"missing / invalid token"| D["401 unauthorized"]
    C --> E["AppState<br/>bots · tools · channels"]
```

---

## Authentication

Send the token on every non-exempt request, in either header form:

```bash
curl http://127.0.0.1:18080/api/tools \
  -H "Authorization: Bearer $(cat "$DIAS_HOME/.api_token")"
# or:
curl http://127.0.0.1:18080/api/tools \
  -H "X-Dias-Token: $(cat "$DIAS_HOME/.api_token")"
```

Rules, as implemented in `server/auth.rs`:

- The token is compared in constant time. An empty configured token authorizes nothing — the gate fails closed.
- Two owner `GET` routes consumed by browser primitives that cannot set headers also accept the token as a `?token=` query parameter, and only those two: `GET /api/browser/view` (an `EventSource`) and `GET /api/pages/{slug}` (a sandboxed iframe). Every other route ignores query-string tokens.
- Trusted origins (`tauri://`, `http://tauri.localhost`, `https://tauri.localhost`, `http://localhost`, `http://127.0.0.1`) matter only for CORS — never for authentication.
- `OPTIONS` preflight requests are answered by the CORS layer before authentication.

### Auth-exempt routes (no token required)

| Route shape | Why it is exempt |
|---|---|
| `GET /api/health`, `GET /api/version` | Liveness and version probes, so a shell can detect a running backend |
| `GET /api/connectors/{id}/oauth/callback`, `GET /api/channels/{id}/oauth/callback` | The provider redirects the user's browser here; the browser cannot send a custom header |
| `GET /api/oauth/{provider}/callback`, `GET /api/mcp/oauth/callback`, `GET /api/providers/antigravity/callback` | Provider OAuth callbacks (callback state is validated in the handler) |
| `GET`/`POST /api/channels/{id}/webhook` | Platform webhook ingress, verified by signature in the handler |
| `POST /api/routines/webhook/{token}` | The per-job secret in the path is the credential (hashed, constant-time compared in the handler) |

> [!WARNING]
> Anyone holding the token controls the bots on that install. Treat `$DIAS_HOME/.api_token` like a password: keep the `0600` mode, and do not paste it into issues, logs, or chat.

---

## Endpoint overview

The routes below are the stable core surface. The full route table lives in `braining/dias-core/src/server/mod.rs` — that file is the source of truth, and this document follows it.

| # | Method | Path | Description |
|---|---|---|---|
| 1 | GET | `/api/health` | Server status, version, model, uptime, tool/skill counts |
| 2 | GET | `/api/version` | Core version and data directory |
| 3 | GET | `/api/logs` | In-memory log buffer |
| 4 | GET | `/api/activity` | Recent activity derived from the log buffer |
| 5 | GET | `/api/sessions` | Persisted chat sessions |
| 6 | GET | `/api/channels/status` | Connection status of the known channels |
| 7 | GET | `/api/dag/status` | Node status of the most recent DAG run |
| 8 | GET | `/api/tools` | List the registered tools |
| 9 | GET | `/api/skills` | List installed skills |
| 10 | POST | `/api/chat` | Send one chat turn (JSON or SSE streaming) |
| 11 | POST | `/api/tools/run` | Run one tool |

### Route families

Beyond the core surface, the same router serves these families (paths verified against `server/mod.rs`):

| Family | Representative paths |
|---|---|
| Bots | `GET`/`POST /api/bots`, `GET`/`PUT`/`DELETE /api/bots/{id}`, `POST /api/bots/{id}/message`, `/api/bots/{id}/memory`, `/api/bots/{id}/lessons`, `/api/bots/{id}/goal`, `/api/bots/{id}/crons`, `/api/bots/{id}/custom-skills`, `/api/bots/{id}/primary`, `PUT /api/bots/{id}/super-agent`, `GET /api/bots/{id}/shift-reports`, `GET /api/bots/{id}/shift-reports/{report_id}`, `GET /api/bots/{id}/proactive-messages` |
| Bot groups and DMs | `/api/bot-groups`, `/api/bot-groups/{id}/message`, `/api/bot-groups/{id}/dms`, `/api/bot-dms`, `/api/groups`, `/api/groups/mute`, `/api/groups/policy` |
| Turns | `POST /api/turns/cancel`, `GET /api/turns/status` |
| Sessions and plans | `GET /api/sessions/{id}/messages`, `POST /api/sessions/{id}/compact`, `GET /api/plans/{session_id}` |
| Providers and usage | `/api/providers`, `/api/providers/config`, `/api/providers/test`, `/api/providers/{provider}/models`, `/api/usage/summary`, `/api/usage/bot`, `/api/usage/plan`, `/api/combos` |
| Skills | `/api/skills/marketplace`, `/api/skills/install`, `/api/skills/install-pack`, `/api/skills/registry`, `/api/skills/staging`, `/api/skills/{name}/readme` |
| Knowledge and pages | `/api/knowledge`, `/api/knowledge/ingest`, `DELETE /api/knowledge/{id}`, `/api/pages`, `GET`/`DELETE /api/pages/{slug}` |
| Channels | `/api/channels`, `/api/channels/{id}/connect`, `/api/channels/{id}/disconnect`, `/api/channels/{id}/test`, `/api/channels/{id}/binding`, `/api/channels/login-flows` |
| MCP | `/api/mcp/servers`, `/api/mcp/catalog`, `/api/mcp/install`, `/api/mcp/validate`, `/api/mcp/oauth/url`, `/api/mcp/dias-server` |
| Connectors and OAuth | `/api/connectors`, `/api/connectors/{id}/connect`, `/api/connectors/{id}/token`, `/api/connectors/{id}/oauth/url`, `/api/oauth/{provider}/status` |
| Marketplace | `GET /api/marketplace`, `/api/marketplace/install`, `/api/marketplace/installed`, `/api/marketplace/uninstall`, `/api/bot-templates` |
| Approvals and tickets | `/api/approvals`, `/api/approvals/decide`, `/api/approvals/auto-review`, `/api/tickets`, `/api/tickets/{id}/requeue`, `/api/tasks`, `/api/admission/decisions` |
| Browser and speech | `/api/browser/view`, `/api/browser/control`, `/api/browser/status`, `/api/browser/logins`, `/api/speech/status`, `/api/speech/transcribe`, `/api/speech/speak` |
| SSH | `/api/ssh/hosts`, `/api/ssh/hosts/{id}/test`, `/api/ssh/hosts/{id}/trust-key`, `/api/ssh/import-config` |
| External agents | `/api/agents`, `/api/agents/presets`, `/api/agents/{id}` |
| Settings and misc | `/api/settings/attention`, `/api/settings/initiative`, `/api/settings/proactive`, `/api/settings/messaging-between-bots`, `/api/sidebar/order`, `/api/updates/check`, `/api/proxy/stats`, `/api/proxy/logs` |

---

## 1. GET /api/health — Server status

Auth-exempt. `tools_count` and `skills_count` are counted live from the running registry and the skills directory.

**Response 200** — `application/json`:

| Field | Type | Description |
|---|---|---|
| `status` | string | Always `"ok"` |
| `version` | string | Core crate version (`CARGO_PKG_VERSION` of `dias-core`) |
| `configured` | boolean | Whether a harness model is configured |
| `model` | string | Model name, or `"unconfigured"` when no provider is configured |
| `uptime_sec` | integer | Seconds since server start |
| `tools_count` | integer | Number of tools in the live registry |
| `skills_count` | integer | Number of skill directories under the skills directory |
| `instance_id` | string | Random per-boot identity the desktop uses to verify port adoption |

**Example:**

```bash
curl http://127.0.0.1:18080/api/health
```

```json
{
  "status": "ok",
  "version": "0.1.0",
  "configured": true,
  "model": "…",
  "uptime_sec": 3600,
  "tools_count": 152,
  "skills_count": 61,
  "instance_id": "…"
}
```

> [!NOTE]
> The counts above are illustrative: `tools_count` reflects the live `ToolRegistry` (152 built-in tools at the time of writing — see [TOOLS.md](TOOLS.md)) and `skills_count` counts directories, so both move as the install changes.

---

## 2. GET /api/version — Version and data directory

Auth-exempt.

**Response 200:**

| Field | Type | Description |
|---|---|---|
| `version` | string | Core crate version |
| `data_dir` | string | Data directory (`$DIAS_HOME`, default `~/.dias`) — shown in Settings → About |

```bash
curl http://127.0.0.1:18080/api/version
```

---

## 3. GET /api/logs — Log buffer

Reads the in-memory log ring buffer (newest last in storage; the handler returns the requested window ending at the newest entry). The buffer keeps the newest 200 entries (`LOG_MAX`); each entry has `ts` (ISO-8601) and `msg` (truncated at 500 characters).

**Query params:**

| Param | Type | Default | Description |
|---|---|---|---|
| `limit` | integer | 50 | Number of log lines, clamped to 1–200 |
| `offset` | integer | 0 | Entries to skip from the newest end |

**Response 200:**

| Field | Type | Description |
|---|---|---|
| `logs` | array | Entries, each `{"ts": string, "msg": string}` |
| `total` | integer | Total entries currently buffered |
| `limit` / `offset` | integer | The effective window applied |

**Example:**

```bash
curl "http://127.0.0.1:18080/api/logs?limit=10" \
  -H "Authorization: Bearer $TOKEN"
```

---

## 4. GET /api/sessions — Session listing

Returns the persisted sessions from storage — this is a real listing, not a placeholder.

**Response 200:**

```json
{ "sessions": [ "…" ], "count": 1 }
```

Related routes: `GET /api/sessions/{id}/messages` returns one session's persisted history (oldest first), and `GET /api/sessions/{id}/last-turn` and `POST /api/sessions/{id}/compact` operate on the same session.

---

## 5. GET /api/channels/status — Channel status

Reports the known channel list — `telegram`, `discord`, `slack`, `whatsapp`, `line`, `feishu`, `zalo`, `messenger` (`KNOWN_CHANNELS` in `server/state.rs`) — with live connection state from the channel registry.

**Response 200:**

| Field | Type | Description |
|---|---|---|
| `channels` | array | Each item: `{"name": string, "connected": boolean, "detail": string \| null}` |

`detail` is a hint about the missing credential (for example `"TELEGRAM_BOT_TOKEN not set"`), or `null` when connected.

**Example:**

```bash
curl http://127.0.0.1:18080/api/channels/status \
  -H "Authorization: Bearer $TOKEN"
```

```json
{
  "channels": [
    {"name": "telegram", "connected": true, "detail": null},
    {"name": "discord", "connected": false, "detail": "discord token not given to the gateway daemon"}
  ]
}
```

> [!TIP]
> `GET /api/channels` returns the fuller channel records; `/api/channels/status` is the compact status view kept for the status surfaces.

---

## 6. GET /api/dag/status — DAG status

**Response 200:**

| Field | Type | Description |
|---|---|---|
| `nodes` | array | Each item: `{"id": string, "name": string, "status": string, "dependencies": string[]}` |

When the harness records no last-run state, the endpoint honestly returns `{"nodes": []}` rather than inventing data.

---

## 7. GET /api/tools — List tools

Lists the tools in the live registry (built-ins plus any MCP tools currently cached).

**Response 200:**

| Field | Type | Description |
|---|---|---|
| `tools` | array | Each item: `{"name": string, "description": string, "group": string}` — `group` is the toolset name, or `"other"` when unset |
| `count` | integer | Number of tools |

```bash
curl http://127.0.0.1:18080/api/tools \
  -H "Authorization: Bearer $TOKEN"
```

See [TOOLS.md](TOOLS.md) for how the registry is organised.

---

## 8. GET /api/skills — List skills

Lists installed skills, merged across the shipped `skills/` directory and `$DIAS_HOME/skills` (user installs win on name conflicts), read fresh on every call.

**Response 200:**

| Field | Type | Description |
|---|---|---|
| `skills` | array | Each item: `{"name": string, "description": string, "version": string, "author": string, "category": string \| null, "path": string}` — `category` is the folder name for a nested skill and `null` for a flat one |
| `count` | integer | Number of skills |

```bash
curl http://127.0.0.1:18080/api/skills \
  -H "Authorization: Bearer $TOKEN"
```

See [SKILLS.md](SKILLS.md) for the shipped catalog.

---

## 9. POST /api/chat — Send a chat turn

Runs one chat turn. Turns are locked **per session**: a second turn for the same session while one is running returns `429 "agent busy"`; other sessions proceed in parallel.

**Request body** — `application/json`:

| Field | Type | Required | Description |
|---|---|---|---|
| `prompt` | string | **required** | The question/command content |
| `strategy` | string | optional | One of: `auto`, `react`, `dag`, `mass`. Default: `"auto"` |
| `session_id` | string | optional | Session ID. If empty/missing, the server generates one |
| `bot_id` | string | optional | Bot to run the turn as; a plain client session ID combined with a `bot_id` is scoped per bot, so two bots never share one history |

**Response 200 (plain JSON)** — `application/json`:

| Field | Type | Description |
|---|---|---|
| `reply` | string | The agent's answer |
| `session_id` | string | The canonical session ID used (pass back for the next turn) |
| `strategy` | string | The strategy actually used |
| `errors` | object | Per-node secondary errors (usually `{}`) |

**Example:**

```bash
curl -X POST http://127.0.0.1:18080/api/chat \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $TOKEN" \
  -d '{"prompt": "Find the latest AI news", "strategy": "react", "session_id": "demo-1"}'
```

### SSE streaming

If the request has the header `Accept: text/event-stream`, the server responds with `Content-Type: text/event-stream` and these SSE events:

| Event | Payload | Description |
|---|---|---|
| `status` | `{"phase": "thinking"}` | Sent immediately when processing starts |
| `message` | `{"text": "..."}` | The full reply |
| `done` | `{"session_id": "...", "strategy": "...", "errors": {}}` | End of stream |
| `error` | `{"error": "chat turn failed"}` | When the turn fails |

```bash
curl -N -X POST http://127.0.0.1:18080/api/chat \
  -H "Content-Type: application/json" \
  -H "Accept: text/event-stream" \
  -H "Authorization: Bearer $TOKEN" \
  -d '{"prompt": "Hello"}'
```

```text
event: status
data: {"phase": "thinking"}

event: message
data: {"text": "Hello there!"}

event: done
data: {"session_id": "session_1729041000", "strategy": "react", "errors": {}}
```

---

## 10. POST /api/tools/run — Run one tool

Runs one tool from the registry. The call goes through the same permission-broker evaluation a bot turn gets, with the filesystem/shell root pinned to a dedicated sandbox workspace for this route (`$DIAS_HOME/bots/api_tools_run/machine/workspace`), so a trial run cannot read the core stores.

**Request body** — `application/json`:

| Field | Type | Required | Description |
|---|---|---|---|
| `tool` | string | **required** | Tool name (must exist in the registry). The alias `name` is also accepted |
| `args` | object | optional | Arguments passed to the tool. Default: `{}`. The aliases `arguments`, `input`, and `parameters` are also accepted |

**Response 200** — always HTTP 200 for a completed dispatch, distinguished by `ok`:

| Field | Type | Description |
|---|---|---|
| `ok` | boolean | `true` when the run finished without an exception |
| `result` | string | The result (stringified, truncated at 2000 characters) — only when `ok: true` |
| `error` | string | Error message (truncated at 500 characters) — only when `ok: false` |

**Example:**

```bash
curl -X POST http://127.0.0.1:18080/api/tools/run \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer $TOKEN" \
  -d '{"tool": "web_search", "args": {"query": "Dias AI"}}'
```

A tool disabled via the Marketplace is refused before it runs: `403 "tool is disabled: <name>"`.

---

## Common error codes

All errors return JSON of shape `{"error": "<message>"}`, never HTML:

| HTTP | When | Example message |
|---|---|---|
| 400 | Invalid request body | `"request body too large"`, `"request body is not valid JSON"`, `"request body must be a JSON object"`, `"prompt is required"`, `"strategy must be one of: auto, react, dag, mass"`, `"tool is required"`, `"args must be an object"` |
| 401 | Missing or invalid API token on a non-exempt route | `"unauthorized"` |
| 403 | Tool disabled via the Marketplace | `"tool is disabled: <name>"` |
| 404 | Path doesn't exist, or tool doesn't exist | `"not found"`, `"tool not found: <name>"` |
| 415 | Non-JSON content type on a JSON endpoint | `"unsupported media type: Content-Type must be application/json"` |
| 429 | The same session already has a turn running | `"agent busy"` |
| 500 | Internal processing error | `"failed to load session"`, `"chat turn failed"` |
| 503 | No LLM provider configured yet | `"no LLM provider configured"` |

---

## CORS

- CORS is an allowlist, not a wildcard: `Access-Control-Allow-Origin` is set only when the request `Origin` is a trusted origin (the desktop shell origins `tauri://`, `http://tauri.localhost`, `https://tauri.localhost`, or a local dev origin on `http://localhost` / `http://127.0.0.1`).
- Trusted origins affect CORS only. They never bypass token authentication.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
