# 🧰 Boom Tech Stack (English)

> 🌐 [Tiếng Việt](../vi/TECH_STACK.md) · **English** · [中文](../zh/TECH_STACK.md)

Every technology in Boom, component by component. Nothing decorative — each entry is on a real execution path.

---

## 🦉 Core — `crates/boom-core` (Rust 1.85)

| Crate | Version | Purpose |
|-------|---------|---------|
| [tokio](https://tokio.rs) | 1.x (full) | Async runtime — server, harness, channel polling |
| [axum](https://github.com/tokio-rs/axum) | 0.8 | HTTP server (`127.0.0.1:18080`) |
| [tower](https://github.com/tower-rs/tower) / tower-http | 0.5 / 0.6 | Middleware: CORS, body limits |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12 | HTTP client — **pure-Rust TLS** (`rustls-tls-native-roots`, no OpenSSL), honors `HTTP(S)_PROXY` |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.40 (bundled) | SQLite, amalgamation — zero system deps |
| [serde](https://serde.rs) / serde_json | 1.x | Serialization everywhere |
| [rustls](https://github.com/rustls/rustls) | 0.23 | TLS (IMAP/SMTP for email connector, HTTPS) |
| [async-imap](https://github.com/djc/async-imap) / [lettre](https://lettre.rs) | — | Email connector: IMAP inbox + SMTP send |
| [keyring](https://github.com/hwchen/keyring) | 4.x | OS keychain for secret storage (tier 1) |
| [aes-gcm](https://github.com/RustCrypto/AEADs) | — | AES-256-GCM encrypted secret fallback (tier 2) |
| [hmac](https://github.com/RustCrypto/MACs) / sha2 | — | Webhook signature verification |
| [thiserror](https://github.com/dtolnay/thiserror) / anyhow-style | 2.x | Error handling |
| [async-trait](https://github.com/dtolnay/async-trait) | 0.1 | Async traits (connectors, channels) |

**Why Rust?** One static binary, no runtime to install, memory-safe concurrency for the agent loops, and SQLite/TLS with no system dependencies — the desktop app installs with zero friction.

---

## 🖥️ Desktop — `desktop`

### Shell (Rust)

| Crate | Version | Purpose |
|-------|---------|---------|
| [tauri](https://tauri.app) | 2.12 | Native window, system tray, auto-updater |
| tauri-plugin-updater | 2.x | Signed auto-updates via `latest.json` |
| tauri-plugin-process / opener / log | 2.x | Process control, open URLs, logging |

### UI (TypeScript)

| Package | Version | Purpose |
|---------|---------|---------|
| [react](https://react.dev) | 18.3 | UI framework |
| [TypeScript](https://www.typescriptlang.org) | 5.x | Type safety |
| [@tauri-apps/api](https://tauri.app) | 2.12 | Frontend ↔ Rust bridge |
| [vite](https://vite.dev) | 5.x | Dev server & bundler |
| [tailwindcss](https://tailwindcss.com) | 3.x | Utility styling (+ custom CSS vars) |
| [lucide-react](https://lucide.dev) | 0.400 | Icons (monochrome set) |
| [react-markdown](https://github.com/remarkjs/react-markdown) + remark-gfm | 10.x | Chat markdown rendering |
| [@xyflow/react](https://reactflow.dev) | 12.x | DAG workflow viewer |

**Design language:** monochrome (`#1a1a1a` dark), iMessage-style chat, color reserved for bot avatars, brand logos, and the Boomi owl mascot.

---

## 📱 Mobile — `boom-mobile/android` (Kotlin)

| Technology | Purpose |
|------------|---------|
| [Kotlin](https://kotlinlang.org) 2.0 | Language |
| [Jetpack Compose](https://developer.android.com/jetpack/compose) | Declarative UI |
| [Gradle](https://gradle.org) | Build (`assembleDebug` → APK) |

Native Android UI; backend integration lands in a later milestone.

---

## 🌉 Zalo Personal Bridge — `channels/zalo-node` (Node)

| Package | Version | Purpose |
|---------|---------|---------|
| `zca-js` | ^2.0.0 | Unofficial Zalo personal API |
| `qrcode` / `pngjs` / `jsqr` | — | QR login + QR lookup |
| Node SEA | — | Standalone binary per OS (single executable) |

Ships **bundled in the desktop installer** (Tauri `externalBin`, next to the app executable — the Facebook Personal bridge ships the same way), so end users never download anything extra. The old lazy download from the `zalo-node-bridge-v1` GitHub release remains only as a last-resort fallback (spawn order: bundled → previously downloaded → dev `node server.js` → download). Speaks to the Rust core over `127.0.0.1:17890` (per-boot auth token).

---

## 🤖 LLM Providers (7)

| Provider | Models (Oct 2026) | Auth |
|----------|-------------------|------|
| **OpenAI** | `gpt-5.5`, `gpt-5.4`, `gpt-5.5-mini`, `gpt-4o`, `gpt-4o-mini` | API key |
| **Anthropic** | `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`, `claude-fable-5-1` | API key |
| **Google** | `gemini-3.1-pro`, `gemini-3.8-flash`, `gemini-3.6-flash`, `gemini-2.5-flash` | API key |
| **xAI** | `grok-4.7`, `grok-4.5`, `grok-4.3`, `grok-4.20`, `grok-build-0.1` | API key |
| **DeepSeek** | `deepseek-chat`, `deepseek-reasoner` | API key |
| **Ollama** | `llama3.3`, `qwen3`, `mistral-small3.1`, `gemma3`… | None (local) |
| **Custom** | any | API key + base URL (OpenAI-compatible) |

---

## 🔌 Connectors (18)

| ID | Service | Auth |
|----|---------|------|
| `gmail` | Gmail | OAuth2 (one-click) |
| `gcalendar` | Google Calendar | OAuth2 (one-click) |
| `gdrive` | Google Drive | OAuth2 (one-click) |
| `health` | Google Fit | OAuth2 (one-click) |
| `email` | Any IMAP/SMTP mailbox | Email + password / App Password |
| `github` | GitHub | OAuth2 / PAT |
| `spotify` | Spotify | OAuth2 |
| `social` | Social APIs | API key |
| `places` | Places search | API key |
| `flightaware` | FlightAware | API key |
| `duffel` | Duffel (flights) | API key |
| `ticketmaster` | Ticketmaster | API key |
| `canva` | Canva | OAuth2 |
| `finances` | Plaid (bank accounts) | OAuth2 |
| `meta_ads` | Meta Ads | OAuth2 |
| `shopify` | Shopify | OAuth2 |
| `stripe` | Stripe | API key |
| `tailscale` | Tailscale | API key |

Google connectors support **one-click login** via a built-in shared OAuth client (or bring your own).

---

## 📡 Channels (8 + bridge)

| Channel | Inbound | Outbound |
|---------|---------|----------|
| **Telegram** | `getUpdates` polling | `sendMessage` (+ media, reactions) |
| **Discord** | Polling (Message Content Intent) | Send / edit / react |
| **Messenger** | Webhook | Graph API send (+ Facebook OAuth) |
| **Slack** | — (honest 501) | `chat.postMessage` |
| **WhatsApp** | Webhook | Cloud API send |
| **Zalo OA** | Webhook | OA API send |
| **LINE** | Webhook (signature verified) | Push / reply |
| **Feishu** | — | Send |
| **Zalo Personal** | Bridge polling (5 s) | Send, @mentions, recall, reactions, groups |

---

## 🛠️ DevOps

| Tool | Purpose |
|------|---------|
| GitHub Actions | CI (`ci.yml`), desktop builds (`desktop.yml`), Android (`mobile.yml`), Zalo bridge (`zalo-bridge.yml`) |
| `devbox.json` | Reproducible dev env (Node 22, Rust) |
| `cargo test` | 760+ Rust unit tests |
| `tsc --noEmit` | TypeScript check for the desktop UI |
