# ✨ Boom Features

> 🌐 [Tiếng Việt](../vi/FEATURES.md) · **English** · [中文](../zh/FEATURES.md)

Everything Boom can do, organised by area — for owners deciding what to set up first and contributors looking for the right subsystem.

<img alt="Area: desktop" src="https://img.shields.io/badge/area-desktop-24c8db" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 🧠 The Agent Loop

Every turn runs through one agent loop (`braining/boom-core/src/harness/`): the model thinks, calls tools, reads the observations, and continues until the work is done.

| Mechanism | When it is used | What happens |
|-----------|-----------------|--------------|
| **Agent loop** | Default — every chat turn | Thought → Action → Observation, with per-turn tool selection |
| **Sub-agents** | Bounded subtasks | A bot spawns child agents that inherit its model, under depth and parallelism caps |
| **Council** | Work that benefits from cross-checking | The lead splits a goal into 2–8 tasks with acceptance criteria; results are synthesised into one answer |

**Also built in:** context compression and history digests, token accounting, trajectory logging, a progress-based loop guard, and self-healing retries.

---

## 🤖 Bots — Your AI Teammates

- **A roster of bots**, each with its own name, avatar, and system prompt
- **A computer per bot** — persistent workspace, files, shell, and a real Chromium browser with its own profile
- **Isolated memory** — per-bot memory and sessions; one bot cannot read another bot's private state
- **Inline management** — create bots from the sidebar; edit name and system prompt in the bot panel
- **1:1 sessions** — a dedicated thread per bot with full history
- **Skills** — 61 bundled skills in `skills/`, plus custom skills a bot can learn and the owner can enable per bot
- **Routines & initiative** — scheduled and event-driven routines, plus opt-in suggestion cards when a bot spots unfinished work
- **Goal Runner** — opt-in autonomous runs toward a goal, with evidence required for every completed step

### 👥 Bot Groups and Direct Messages

- Groups of 2–6 bots with a group lead that coordinates the work
- **[HANDOFF:@name]** tags let bots pass work to each other inside a group
- **Bot-to-bot DMs** — bots can message each other directly, with per-bot and per-pair daily caps and a kill switch
- **Primary Bot** — designate one bot as the roster's coordinator: you talk to it, and it routes work to the right teammate over DM
- **Shared workspace** (`$BOOM_HOME/workspace/`) with `shared_write` / `shared_read` tools (10 MiB cap)
- Group chat UI with per-bot message attribution

---

## 🔌 Connectors — 18 Services

**One-click Google login** (Gmail, Calendar, Drive, Fit) via a built-in shared OAuth client — no setup. Or bring your own client.

**Password login** for any email via IMAP/SMTP (`email` connector) — Gmail needs an App Password.

| Category | Connectors |
|----------|-----------|
| 📧 Communication | Gmail, Email (IMAP/SMTP) |
| 📅 Productivity | Google Calendar, Google Drive, GitHub, Canva |
| 💳 Commerce | Stripe, Shopify, Meta Ads |
| 🏦 Finance | Plaid (bank accounts) |
| 🎵 Media | Spotify |
| ✈️ Travel | Duffel, FlightAware, Ticketmaster |
| 📍 Data | Places, Social |
| 🏋️ Health | Google Fit |
| 🔒 Network | Tailscale |

Tokens: OS keychain → AES-256-GCM encrypted file. Never logged, never exposed via API, never shown to the model.

---

## 📡 Channels — 8 Platforms + Personal Bridges

| Channel | Send | Receive | Notes |
|---------|------|---------|-------|
| Telegram | ✅ | ✅ polling | Reactions, media, stickers |
| Discord | ✅ | ✅ polling | Needs Message Content Intent |
| Messenger | ✅ | ✅ webhook | Facebook OAuth login built in |
| Slack | ✅ | ⚠️ honest 501 | `chat.postMessage` |
| WhatsApp | ✅ | ✅ webhook | Cloud API |
| Zalo OA | ✅ | ✅ webhook | Official Account API |
| LINE | ✅ | ✅ webhook | Signature verified |
| Feishu | ✅ | — | Send only |
| Zalo Personal | ✅ | ✅ bridge | QR login, @mentions, recall, groups |

Standalone bridges also live in `channels/` for Facebook Personal and WhatsApp. Channel operations are also **bot tools** (`telegram_send`, `discord_send`…) so bots can act across platforms autonomously.

---

## 🛠️ Tools — 150 Built-in

The registry lives in `braining/boom-core/src/tools/mod.rs`; tools are selected per turn so the model only sees what it needs.

| Family | Examples |
|--------|----------|
| 💻 Shell & SSH | `shell_run`, background processes, SSH exec/upload/download to hosts you enable per bot |
| 📁 Files | read/write/edit/append, archives, safe path resolution |
| 🌐 Web | `web_search`, `web_fetch`, `web_scrape`, crawl/map, deep research (SSRF-guarded) |
| 📦 Git & GitHub | repository helpers and GitHub tools |
| ⏰ Routines | scheduled and event-driven jobs, results delivered to a channel |
| 🎙️ Voice | speech transcription on-device (whisper.cpp) + text-to-speech |
| 🖼️ Media | image generation and analysis, document work |
| 📊 Docs & data | DOCX/XLSX/PDF creation, spreadsheets, SQLite queries, calculations |

> [!NOTE]
> An unconnected connector's tools refuse to run and say why — Boom never reports a fake success.

---

## 🔔 Notifications & Sound

- **Task completion notifications** — a desktop notification when a bot finishes
- **Completion sound** — a short chime (`/sounds/notification.wav`), synthesised in-app
- Both toggles live in **Settings → Notifications**

---

## 🎨 Desktop Experience

- **Dark theme** — near-black surfaces (`#000000` background, `#0e0e0e` panels), with light mode available; the interface ships in **8 languages × 1,865 keys**
- **Chat layout** — bot messages left, yours right, hover timestamps
- **Model pill** — provider icon + model name at the right of the chat header; switch between configured models without opening Settings
- **Bot panel** — inline editing of name, system prompt, and per-bot options
- **Boomi mascot** — the owl companion with idle/thinking/happy/talking/waving/sleeping videos
- **Marketplace** — install community bots, skills, and MCP servers with install review and hash-pinned catalog entries
- **Auto-update** — signed Tauri updater, background checks

---

## 🛡️ Security

- Per-install API token for all `/api/*` (except health/OAuth callbacks); the API binds `127.0.0.1` only
- CORS allowlist (Tauri + localhost only)
- Webhook HMAC signature verification (Meta, LINE, Zalo)
- OAuth `state` (CSPRNG, single-use, 10-min TTL)
- Secrets in OS keychain / AES-256-GCM, 0600 files
- SSRF guard with DNS-rebinding protection
- **Payment-only approval** — every action is classified and audited; only payments and money movement ask for your approval, everything else runs automatically
- **Secret shield** — credentials are kept out of model output

---

<p align="center"><sub>📚 <a href="README.md">English home</a> · <a href="../README.md">Documentation index</a> · <a href="../../README.md">Boom README</a></sub></p>
