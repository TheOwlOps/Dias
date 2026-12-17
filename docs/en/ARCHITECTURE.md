# 🏗️ Dias Architecture

> 🌐 [Tiếng Việt](../vi/ARCHITECTURE.md) · **English** · [中文](../zh/ARCHITECTURE.md)

How Dias is put together — from the repository layout down to a single chat turn. Written for contributors and anyone who wants to understand where a bot's work actually runs.

<img alt="Area: core" src="https://img.shields.io/badge/area-core-orange" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 📁 Repository Layout

```text
Dias/
├── apps/
│   ├── desktop/                   # Tauri 2 + React + TypeScript desktop app
│   │   ├── src/                       # React UI (chat, sidebar, settings, panels)
│   │   ├── src-tauri/                 # Rust shell: window, updater, core boot
│   │   └── public/                    # Mascot videos, sounds, icons, locale files
│   ├── installer/                 # Windows (Tauri + NSIS)
│   └── mobile/                     # Mobile client
│       ├── index.html                 # PWA at the root
│       └── android/                   # Kotlin + Jetpack Compose (native Android)
├── braining/
│   ├── core/                      # The engine — pure Rust, runs in-process
│   │   └── src/
│   │       ├── harness/           # Agent loop, sub-agents, council runs
│   │       ├── providers/         # LLM clients and OAuth sign-in flows
│   │       ├── connectors/        # 18 service integrations
│   │       ├── tools/             # 150 registered tools (registry: tools/mod.rs)
│   │       ├── server/            # Axum HTTP API + channel adapters
│   │       ├── storage/           # SQLite persistence (bots, memory, sessions)
│   │       ├── groups/            # Group chats, bot DMs, Primary Bot routing
│   │       ├── security/          # Secret shield and safety policy
│   │       ├── ssh/               # First-class SSH client and host book
│   │       ├── proxy/             # Logging / retry / rate-limit wrapper
│   │       └── wiring.rs          # Dependency injection: builds the harness
│   ├── cli/                       # Command-line entry point
│   ├── agents/                    # CLI agent orchestration
│   └── video/                     # Video analysis
├── channels/                      # Standalone bridges
│   ├── facebook-personal/         # Facebook personal-account bridge
│   ├── whatsapp-node/             # WhatsApp bridge (Node)
│   └── zalo-node/                 # Zalo Personal bridge (Node, zca-js)
├── plugins/dias-mcp/              # MCP plugin host
├── skills/                        # 61 bundled skills (SKILL.md playbooks)
├── assets/logo/                   # Brand assets
├── evals/                         # Capability and browser evaluations
├── deploy/                        # Deployment scripts and containers
└── docs/                          # ← you are here (vi / en / zh)
```

---

## 🧱 The Four Layers

```mermaid
flowchart TB
    subgraph L1["LAYER 1 — CHANNELS"]
        TG[Telegram] DC[Discord] SL[Slack]
        MS[Messenger] WA[WhatsApp] ZO[Zalo OA]
        LI[LINE] FE[Feishu] ZP[Zalo Personal via bridge]
    end
    subgraph L2["LAYER 2 — SERVER (Axum, 127.0.0.1:18080)"]
        API[REST API<br/>/api/chat · /api/bots · /api/connectors…]
        AUTH[Per-install token auth<br/>CORS allowlist]
    end
    subgraph L3["LAYER 3 — HARNESS"]
        R[Agent loop]
        SA[Sub-agents]
        CO[Council runs]
        R --- SA --- CO
    end
    subgraph L4["LAYER 4 — TOOLS & CONNECTORS"]
        T[154 tools<br/>shell · web · files · browser…]
        C[22 connectors<br/>Gmail · GitHub · Stripe…]
    end
    L1 --> L2 --> L3 --> L4
    L4 --> LLM[LLM Providers<br/>OpenAI · Anthropic · Gemini · xAI · DeepSeek · Ollama]
```

### Layer 1 — Channels (`server/channels/`)

Real API implementations behind a `ChannelAdapter` trait:

- **Telegram** — `getMe` verify, `sendMessage`, `getUpdates` polling
- **Discord** — verify/send/poll (Message Content Intent required)
- **Messenger** — Graph API + Facebook OAuth login flow
- **Slack / WhatsApp / LINE / Zalo OA** — real verify + send; webhooks for inbound
- **Zalo Personal** — separate Node bridge (`channels/zalo-node/`, zca-js), QR login, shipped bundled with the desktop installer

Channel tokens live in `$DIAS_HOME/channels/<id>.json` (0600).

### Layer 2 — Server (`server/`)

[Axum](https://github.com/tokio-rs/axum) HTTP API bound to `127.0.0.1` only. The port comes from `DIAS_API_PORT` and defaults to `18080`:

- `POST /api/chat` — one turn (JSON or SSE stream)
- `GET/POST /api/bots` — bot CRUD
- `POST /api/bot-groups/*` — multi-agent groups
- `GET/POST /api/connectors/*` — OAuth flows & token management
- `POST /api/tools/run` — direct tool execution
- Auth: per-install token (`$DIAS_HOME/.api_token`, 0600), sent as `Authorization: Bearer …`; `/api/health` stays public so the shell can detect the backend.

### Layer 3 — Harness (`harness/`)

One execution path for every turn: the agent loop in `harness/react/` runs a Thought → Action → Observation cycle — the model proposes tool calls, Dias executes them under the safety policy, and the observations feed the next round. Two scaling mechanisms sit on top of the same loop:

| Mechanism | Module | How it works |
|-----------|--------|--------------|
| **Sub-agents** | `harness/subagent.rs` | A bot spawns child agents for bounded subtasks, with depth and parallelism caps |
| **Council** | `harness/council.rs` | The lead decomposes a goal into a small task graph (2–8 tasks with acceptance criteria); tasks run respecting dependencies and the lead synthesises the result |

Supporting pieces in the same module: a loop guard that detects stalled progress, cancellation, a watchdog, and trajectory logging.

### Layer 4 — Tools & Connectors

- **154 tools** (`tools/`, registered in `tools/mod.rs`): shell, filesystem, browser automation, web search/scrape/crawl, memory, planning, sub-agents, speech, image and document work. Tools are selected per turn, so the model only sees what the turn needs.
- **22 connectors** (`connectors/`): each exposes tools (e.g. `gmail_send`, `github_create_issue`) once authenticated. Tokens are held in the secret store and never shown to the model.

---

## 💬 Anatomy of a Chat Turn

1. **Ingress** — UI or channel adapter hits `/api/chat` (or the SSE variant).
2. **Context** — the bot's system prompt + isolated memory + recent session messages are assembled.
3. **Loop** — the agent loop iterates: the model proposes tool calls → tools execute (classified, audited; only payments pause for approval) → observations feed back.
4. **Persist** — user + assistant messages are saved to SQLite (`sessions` / `messages` tables), scoped per bot.
5. **Respond** — the final reply is returned as JSON or streamed via SSE.

---

## 🗄️ Storage (`storage/`)

SQLite (`$DIAS_HOME/dias.db`), with secret-bearing files at mode 0600:

| Table | Purpose |
|-------|---------|
| `bots` | Bot definitions (name, avatar, system prompt) |
| `bot_memories` | Per-bot isolated memory (`WHERE bot_id = ?`) |
| `sessions` / `messages` | Chat history per session |
| `bot_groups` / `bot_group_messages` | Multi-agent group definitions and history |
| `bot_dms` | Bot-to-bot direct-message threads |
| `providers` | Configured model providers |
| `kv` | Small key/value state |

---

## 🔐 Security Model

- **Per-install API token** — every `/api/*` call needs `Authorization: Bearer …`
- **Localhost only** — the API binds `127.0.0.1`; there is no Dias cloud
- **CORS allowlist** — only the Tauri shell origins and local dev origins
- **Secrets** — held in the secret store (OS keychain first, encrypted-file fallback); never logged, never returned by APIs, never shown to the model
- **Secret shield** — credentials are kept out of model output (`security/secret_shield.rs`)
- **Approval policy** — actions are classified and written to an audit trail; only payments and money movement pause for the owner's approval, everything else runs automatically
- **SSRF guard** — outbound fetches block private networks and pin resolved IPs

> [!NOTE]
> Per-bot isolation is structural, not cosmetic: memory, files, credentials, sessions, and history search are all scoped to the bot that owns them, on every surface (direct chat, group, DM, routine).

---

## 📦 Build & Deploy

| Artifact | Built by | Output |
|----------|----------|--------|
| Desktop | `.github/workflows/desktop.yml` (Tauri) | `.msi` / `.dmg` / `.AppImage` + updater signatures |
| Android | `.github/workflows/mobile.yml` (Gradle) | Debug APK from `apps/mobile/android` |
| Zalo bridge | `.github/workflows/zalo-bridge.yml` (Node SEA) | Per-OS binary, bundled into the desktop installer |

Auto-update: Tauri updater with signed `latest.json`. The latest release is **v0.4.2**.

---

<p align="center"><sub>📚 <a href="README.md">English home</a> · <a href="../README.md">Documentation index</a> · <a href="../../README.md">Dias README</a></sub></p>
