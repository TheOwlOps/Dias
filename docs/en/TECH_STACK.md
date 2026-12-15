# 🧰 Dias Tech Stack

> 🌐 [Tiếng Việt](../vi/TECH_STACK.md) · **English** · [中文](../zh/TECH_STACK.md)

Every technology in Dias, component by component — for contributors who want to know which stack a change belongs to before they start.

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## <img src="../../assets/logo/diasi-icon.png" alt="Dias" width="28" /> Core — `braining/dias-core` (Rust)

| Crate | Version | Purpose |
|-------|---------|---------|
| [tokio](https://tokio.rs) | 1.x (full) | Async runtime — server, harness, channel polling |
| [axum](https://github.com/tokio-rs/axum) | 0.8 | HTTP server (`127.0.0.1`, port `DIAS_API_PORT`, default 18080) |
| [tower](https://github.com/tower-rs/tower) / tower-http | 0.5 / 0.6 | Middleware: CORS, body limits |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12 | HTTP client — **pure-Rust TLS** (`rustls-tls-native-roots`, no OpenSSL), honours `HTTP(S)_PROXY` |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.40 (bundled) | SQLite, amalgamation — zero system deps |
| [serde](https://serde.rs) / serde_json | 1.x | Serialisation everywhere |
| [rustls](https://github.com/rustls/rustls) | 0.23 (via tokio-rustls 0.26) | TLS (IMAP/SMTP for the email connector, HTTPS) |
| [lettre](https://lettre.rs) | 0.11 | Email connector: SMTP send (IMAP is handled in the connector module) |
| [keyring](https://github.com/hwchen/keyring) | 4.x | OS keychain for secret storage (tier 1) |
| [aes-gcm](https://github.com/RustCrypto/AEADs) | — | AES-256-GCM encrypted secret fallback (tier 2) |
| [hmac](https://github.com/RustCrypto/MACs) / sha2 | — | Webhook signature verification |
| [thiserror](https://github.com/dtolnay/thiserror) | 2.x | Error handling |
| [async-trait](https://github.com/dtolnay/async-trait) | 0.1 | Async traits (connectors, channels) |

> [!TIP]
> **Why Rust?** One in-process engine with no runtime to install, memory-safe concurrency for the agent loops, and SQLite/TLS with no system dependencies — the desktop app installs with zero friction.

The workspace also contains `braining/cli/` (command-line entry point), `braining/gateway/`, `braining/perf/` (search, chunker, hasher, text utilities), and `plugins/dias-mcp/` (the MCP plugin host).

---

## 🖥️ Desktop — `dias-desktop`

### Shell (Rust, `dias-desktop/src-tauri/`)

| Crate | Version | Purpose |
|-------|---------|---------|
| [tauri](https://tauri.app) | 2.12 | Native window, system tray, auto-updater |
| tauri-plugin-updater | 2.x | Signed auto-updates via `latest.json` |
| tauri-plugin-process / opener / log / deep-link | 2.x | Process control, open URLs, logging, deep links |

### UI (TypeScript, `dias-desktop/src/`)

| Package | Version | Purpose |
|---------|---------|---------|
| [react](https://react.dev) | 18.3 | UI framework |
| [TypeScript](https://www.typescriptlang.org) | 5.x | Type safety |
| [@tauri-apps/api](https://tauri.app) | 2.12 | Frontend ↔ Rust bridge |
| [vite](https://vite.dev) | 5.x | Dev server & bundler |
| [tailwindcss](https://tailwindcss.com) | 3.x | Utility styling (+ custom CSS vars in `src/tokens/theme.css`) |
| [lucide-react](https://lucide.dev) | 0.400 | Icons (monochrome set) |
| [react-markdown](https://github.com/remarkjs/react-markdown) + remark-gfm | 10.x / 4.x | Chat markdown rendering |

**Design language:** dark theme on near-black surfaces (`--bg: #000000`, panels `#0e0e0e`, raised surfaces `#1a1a1a`), colour reserved for bot avatars, brand logos, and the Diasi owl mascot. Interface copy ships as nested JSON in `dias-desktop/public/locales/` — **8 languages × 1,865 keys**.

---

## 📱 Mobile — `dias-mobile/`

| Technology | Purpose |
|------------|---------|
| PWA (`index.html`, `manifest.json`, `sw.js`) | Installable web client at the root of `dias-mobile/` |
| [Kotlin](https://kotlinlang.org) 2.0 | Language for the native app in `dias-mobile/android/` |
| [Jetpack Compose](https://developer.android.com/jetpack/compose) | Declarative UI |
| [Gradle](https://gradle.org) | Build (`assembleDebug` → APK; compileSdk 34, JDK 17) |

---

## 🌉 Personal Bridges — `channels/` (Node)

| Bridge | Stack | Purpose |
|--------|-------|---------|
| `channels/zalo-node` | `zca-js`, Node SEA | Zalo Personal accounts: QR login, send/receive, groups |
| `channels/facebook-personal` | Node | Facebook personal-account messaging |
| `channels/whatsapp-node` | Node | WhatsApp messaging |

The Zalo and Facebook Personal bridges ship **bundled in the desktop installer** (Tauri `externalBin`, next to the app executable), so end users never download anything extra.

---

## 🤖 LLM Providers

Dias talks to providers through `braining/dias-core/src/providers/`. Model lists are discovered from each provider at runtime, so new models appear without a Dias update.

| Provider | Auth |
|----------|------|
| **OpenAI** | API key |
| **Anthropic** | API key (plus OAuth sign-in flow) |
| **Google Gemini** | API key (plus OAuth sign-in flow) |
| **Antigravity** | OAuth sign-in |
| **Codex** | OAuth sign-in |
| **xAI** | API key |
| **DeepSeek** | API key |
| **Ollama** | None (local) |
| **Custom** | API key + base URL (OpenAI-compatible) |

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

## 📡 Channels (8 + bridges)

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
| **Zalo Personal** | Bridge (bundled) | Send, @mentions, recall, reactions, groups |

---

## 🛠️ DevOps

| Tool | Purpose |
|------|---------|
| GitHub Actions | CI (`ci.yml`), desktop builds (`desktop.yml`), Android (`mobile.yml`), releases (`release.yml`), Zalo bridge (`zalo-bridge.yml`) |
| `devbox.json` | Reproducible dev env (Node 22, Rust) |
| `cargo test -p dias-core` | Rust test suite for the core |
| `npm test` + `npm run typecheck` | Desktop UI tests and TypeScript check (run inside `dias-desktop/`) |

---

<p align="center"><sub>📚 <a href="README.md">English home</a> · <a href="../README.md">Documentation index</a> · <a href="../../README.md">Dias README</a></sub></p>
