# 🏗️ Boom Architecture (English)

> 🌐 [Tiếng Việt](../vi/ARCHITECTURE.md) · **English** · [中文](../zh/ARCHITECTURE.md)

How Boom is put together — from the repository layout down to a single chat turn.

---

## 📁 Repository Layout

```
Boom/
├── apps/
│   ├── boom-desktop/              # Tauri 2 + React 18 + TypeScript
│   │   ├── src/              # React UI (chat, sidebar, settings, panels)
│   │   ├── src-tauri/        # Rust shell: window, updater, backend boot
│   │   └── public/           # Boomi mascot videos, sounds, icons
│   └── mobile/
│       └── android/          # Kotlin + Jetpack Compose (native Android)
├── crates/
│   └── boom-core/            # 🦉 THE BRAIN — pure Rust, in-process
│       └── src/
│           ├── harness/      # ReAct loop, DAG scheduler, MASS swarm
│           ├── providers/    # LLM clients (OpenAI, Anthropic, Gemini…)
│           ├── connectors/   # 18 service integrations
│           ├── tools/        # 100+ built-in tools
│           ├── server/       # Axum HTTP API (:18080) + channels
│           ├── storage/      # SQLite persistence (bots, memory, sessions)
│           ├── proxy/        # Logging / retry / rate-limit wrapper
│           └── wiring.rs     # Dependency injection: builds the harness
├── channels/
│   └── zalo-personal/        # Python bridge (lazy-downloaded binary)
├── skills/                   # Agent skills (markdown playbooks)
└── docs/                     # ← you are here (vi / en / zh)
```

---

## 🧱 The Four Layers

```mermaid
flowchart TB
    subgraph L1["LAYER 1 — CHANNELS"]
        TG[Telegram] DC[Discord] SL[Slack]
        MS[Messenger] WA[WhatsApp] ZO[Zalo OA]
        LI[LINE] FE[Feishu] ZP[Zalo Personal<br/>via bridge]
    end
    subgraph L2["LAYER 2 — SERVER (Axum :18080)"]
        API[REST API<br/>/api/chat · /api/bots · /api/connectors…]
        AUTH[Per-install token auth<br/>CORS allowlist]
    end
    subgraph L3["LAYER 3 — BRAIN"]
        R[ReAct loop]
        D[DAG scheduler]
        M[MASS swarm]
        R --- D --- M
    end
    subgraph L4["LAYER 4 — TOOLS & CONNECTORS"]
        T[100+ tools<br/>shell · web · files · git…]
        C[18 connectors<br/>Gmail · GitHub · Stripe…]
    end
    L1 --> L2 --> L3 --> L4
    L4 --> LLM[LLM Providers<br/>OpenAI · Anthropic · Gemini · Grok · DeepSeek · Ollama]
```

### Layer 1 — Channels (`server/channels/`)
Real API implementations behind a `ChannelAdapter` trait:
- **Telegram** — `getMe` verify, `sendMessage`, `getUpdates` polling
- **Discord** — verify/send/poll (Message Content Intent required)
- **Messenger** — Graph API + Facebook OAuth login flow
- **Slack / WhatsApp / LINE / Zalo OA** — real verify + send; webhooks for inbound
- **Zalo Personal** — separate Python bridge (`channels/zalo-personal/`), QR login, auto-start, lazy-downloaded PyInstaller binary (~16–37 MB)

Channel tokens live in `$BOOM_HOME/channels/<id>.json` (0600).

### Layer 2 — Server (`server/`)
[Axum](https://github.com/tokio-rs/axum) HTTP API on `127.0.0.1:18080`:
- `POST /api/chat` — one turn (JSON or SSE stream)
- `GET/POST /api/bots` — bot CRUD
- `POST /api/bot-groups/*` — multi-agent groups
- `GET/POST /api/connectors/*` — OAuth flows & token management
- `POST /api/tools/run` — direct tool execution
- Auth: per-install 256-bit token (`$BOOM_HOME/.api_token`, 0600); `/api/health` stays public so the shell can detect the backend.

### Layer 3 — Brain (`harness/`)
One execution path, three strategies (auto-routed by heuristic):

| Strategy | Module | How it works |
|----------|--------|--------------|
| **ReAct** | `harness/react.rs` | Thought → Action → Observation loop, max N rounds |
| **DAG** | `harness/dag.rs` | Planner splits goal → task nodes → parallel execution with dependency resolution |
| **MASS** | `harness/mass.rs` | PLANNER / CODER / REVIEWER / CRITIC / LEARNER agents run in parallel, merged via labelled join |

### Layer 4 — Tools & Connectors
- **100+ tools** (`tools/`): shell, filesystem, web search/fetch, git, code edit, HTTP (with SSRF guard), cron, TTS…
- **18 connectors** (`connectors/`): each exposes tools (e.g. `gmail_send`, `github_create_issue`) once authenticated. Tokens encrypted: OS keychain first, AES-256-GCM file fallback.

---

## 💬 Anatomy of a Chat Turn

```mermaid
sequenceDiagram
    participant UI as Desktop / Channel
    participant S as Axum Server
    participant H as WiredHarness
    participant R as ReActLoop
    participant P as LLM Provider
    participant T as Tools

    UI->>S: POST /api/chat {prompt, bot_id}
    S->>H: run_turn(req)
    H->>R: loop(prompt, tools, memory)
    loop up to N rounds
        R->>P: chat(messages, tools)
        P-->>R: tool_calls / reply
        R->>T: execute(tool_calls)
        T-->>R: observations
    end
    R-->>H: TurnResult {reply}
    H->>S: persist messages
    S-->>UI: {reply} or SSE stream
```

1. **Ingress** — UI or channel adapter hits `/api/chat` (or the SSE variant).
2. **Context** — bot's system prompt + isolated memory + recent session messages are assembled.
3. **Loop** — ReAct iterates: LLM proposes tool calls → tools execute (with approval policy) → observations feed back.
4. **Persist** — user + assistant messages saved to SQLite (`sessions` / `messages` tables), scoped per bot.
5. **Respond** — final reply returned as JSON or streamed via SSE.

---

## 🗄️ Storage (`storage/`)

SQLite (`$BOOM_HOME/boom.db`), all secrets 0600:

| Table | Purpose |
|-------|---------|
| `bots` | Bot definitions (name, avatar, system prompt, `active`) |
| `bot_memories` | Per-bot isolated memory (`WHERE bot_id = ?`) |
| `sessions` / `messages` | Chat history per session |
| `bot_groups` | Multi-agent group definitions |
| `cron_jobs` | Scheduled tasks |

---

## 🔐 Security Model

- **Per-install API token** — every `/api/*` call needs `Authorization: Bearer` (desktop shell bypasses via trusted origin)
- **CORS allowlist** — only `tauri://`, `https://tauri.localhost`, `http://localhost:*`
- **Secrets** — OS keychain → AES-256-GCM file; never logged, never returned by APIs
- **SSRF guard** — blocks private networks, pins resolved IPs (no DNS-rebinding TOCTOU)
- **Tool policy** — dangerous tools go through an approval gate, not a denylist

---

## 📦 Build & Deploy

| Artifact | Built by | Output |
|----------|----------|--------|
| Desktop | `.github/workflows/desktop.yml` (Tauri) | `.msi` / `.dmg` / `.AppImage` + updater sigs |
| Android | `.github/workflows/mobile.yml` (Gradle) | `boom-android-debug.apk` |
| Zalo bridge | `.github/workflows/zalo-bridge.yml` (PyInstaller) | per-OS binary on `zalo-bridge-v1` release |

Auto-update: Tauri updater with signed `latest.json`.
