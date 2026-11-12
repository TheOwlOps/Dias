# ✨ Boom Features (English)

> 🌐 [Tiếng Việt](../vi/FEATURES.md) · **English** · [中文](../zh/FEATURES.md)

Everything Boom can do, organized by area.

---

## 🧠 Brain — Three Strategies, One Path

| Strategy | When it kicks in | What happens |
|----------|------------------|--------------|
| **⚡ ReAct** | Default — everyday chat | Thought → Action → Observation loop with tools |
| **🕸️ DAG** | Multi-step goals | Planner splits the goal into task nodes, runs them in parallel respecting dependencies |
| **👥 MASS** | Hard problems | Specialist agents (Planner, Coder, Reviewer, Critic, Learner) work in parallel, results merged |

Routing is heuristic and rule-based — no extra LLM call just to pick a strategy.

**Also built in:** context compression, token accounting, trajectory logging, self-healing retries.

---

## 🤖 Bots — Your AI Teammates

- **Unlimited bots**, each with name, avatar (8 deterministic blob variants), description, and system prompt
- **Isolated memory** — per-bot SQLite memory; Bot A can never see Bot B's chats
- **Inline management** — create/rename/delete from the sidebar (VS Code style); edit details in the right panel
- **1:1 sessions** — `botmsg_<bot_id>` threads with full history
- **Human-like replies** — warm, conversational tone (not robotic)

### 👥 Bot Groups (multi-agent)
- 2–6 bots per group, with a **👑 Chief-of-Staff** bot that delegates
- **[HANDOFF:@name]** tags let bots pass work to each other (1 level deep)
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

Tokens: OS keychain → AES-256-GCM encrypted file. Never logged, never exposed via API.

---

## 📡 Channels — 8 Platforms + Zalo Personal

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

Channel ops are also **bot tools** (`telegram_send`, `discord_send`…) so bots can act across platforms autonomously.

---

## 🛠️ Tools — 100+ Built-in

| Family | Examples |
|--------|----------|
| 💻 Shell | `shell_run` (shlex-split, cwd-confined, blocklist) |
| 📁 Files | read/write/edit/append, safe path resolution |
| 🌐 Web | `web_search`, `web_fetch`, `web_extract` (SSRF-guarded) |
| 📦 Git | status/diff/commit/push helpers |
| ⏰ Cron | schedule jobs, `deliver_to` channel on completion |
| 🎙️ Voice | STT + TTS |
| 🖼️ Media | image gen, OCR (EN+VI), video analysis |
| 📊 Docs | XLSX (formulas/charts), PPTX, PDF generation |

Unconnected connectors' tools show a gray dot and refuse to run — no fake successes.

---

## 🔔 Notifications & Sound

- **Task completion notifications** — browser notification when the bot finishes
- **Cute sound** — a happy two-tone chime (`/sounds/notification.wav`), synthesized in-app
- Both toggles live in **Settings → Notifications**

---

## 🎨 Desktop Experience

- **Monochrome design** (`#1a1a1a`) — color only on avatars, brand logos, Boomi mascot
- **iMessage-style chat** — bot left, you right, hover timestamps
- **Provider + model switcher** — compact pill inside the composer (⚡ `GPT-5.5 ▾`)
- **Bot panel** — spring animations, inline editing, staggered sections
- **Boomi mascot** — fluffy owl robot with idle/thinking/happy/talking/waving/sleeping videos
- **Auto-update** — signed Tauri updater, background checks

---

## 🛡️ Security

- Per-install API token for all `/api/*` (except health/OAuth callbacks)
- CORS allowlist (Tauri + localhost only)
- Webhook HMAC signature verification (Meta, LINE, Zalo)
- OAuth `state` (CSPRNG, single-use, 10-min TTL)
- Secrets in OS keychain / AES-256-GCM, 0600 files
- SSRF guard with DNS-rebinding protection
