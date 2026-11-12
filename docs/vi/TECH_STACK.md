# 🧰 Công nghệ dùng trong Boom (Tiếng Việt)

> 🌐 **Tiếng Việt** · [English](../en/TECH_STACK.md) · [中文](../zh/TECH_STACK.md)

Mọi công nghệ trong Boom, chia theo từng thành phần. Không có gì trang trí — cái nào cũng nằm trên đường chạy thật.

---

## 🦉 Core — `crates/boom-core` (Rust 1.85)

| Crate | Phiên bản | Để làm gì |
|-------|-----------|-----------|
| [tokio](https://tokio.rs) | 1.x (full) | Runtime async — server, harness, polling kênh |
| [axum](https://github.com/tokio-rs/axum) | 0.8 | HTTP server (`127.0.0.1:18080`) |
| [tower](https://github.com/tower-rs/tower) / tower-http | 0.5 / 0.6 | Middleware: CORS, giới hạn body |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12 | HTTP client — **TLS thuần Rust** (`rustls-tls-native-roots`, không cần OpenSSL), tôn trọng `HTTP(S)_PROXY` |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.40 (bundled) | SQLite đóng gói sẵn — không phụ thuộc hệ thống |
| [serde](https://serde.rs) / serde_json | 1.x | Serialize mọi nơi |
| [rustls](https://github.com/rustls/rustls) | 0.23 | TLS (IMAP/SMTP cho connector email, HTTPS) |
| [async-imap](https://github.com/djc/async-imap) / [lettre](https://lettre.rs) | — | Connector email: đọc IMAP + gửi SMTP |
| [keyring](https://github.com/hwchen/keyring) | 4.x | Keychain của OS để lưu secret (tầng 1) |
| [aes-gcm](https://github.com/RustCrypto/AEADs) | — | File mã hóa AES-256-GCM dự phòng (tầng 2) |
| [hmac](https://github.com/RustCrypto/MACs) / sha2 | — | Verify chữ ký webhook |
| [thiserror](https://github.com/dtolnay/thiserror) | 2.x | Xử lý lỗi |
| [async-trait](https://github.com/dtolnay/async-trait) | 0.1 | Trait async (connector, channel) |

**Vì sao Rust?** Một binary tĩnh duy nhất, không cần cài runtime, concurrency an toàn bộ nhớ cho vòng lặp agent, SQLite/TLS không phụ thuộc hệ thống — app desktop cài là chạy, không ma sát.

---

## 🖥️ Desktop — `desktop`

### Vỏ app (Rust)

| Crate | Phiên bản | Để làm gì |
|-------|-----------|-----------|
| [tauri](https://tauri.app) | 2.12 | Cửa sổ native, system tray, tự động cập nhật |
| tauri-plugin-updater | 2.x | Auto-update ký số qua `latest.json` |
| tauri-plugin-process / opener / log | 2.x | Điều khiển process, mở URL, log |

### Giao diện (TypeScript)

| Package | Phiên bản | Để làm gì |
|---------|-----------|-----------|
| [react](https://react.dev) | 18.3 | Framework UI |
| [TypeScript](https://www.typescriptlang.org) | 5.x | An toàn kiểu |
| [@tauri-apps/api](https://tauri.app) | 2.12 | Cầu nối Frontend ↔ Rust |
| [vite](https://vite.dev) | 5.x | Dev server & bundler |
| [tailwindcss](https://tailwindcss.com) | 3.x | Style utility (+ CSS var riêng) |
| [lucide-react](https://lucide.dev) | 0.400 | Icon (bộ monochrome) |
| [react-markdown](https://github.com/remarkjs/react-markdown) + remark-gfm | 10.x | Render markdown trong chat |
| [@xyflow/react](https://reactflow.dev) | 12.x | Vẽ DAG workflow |

**Ngôn ngữ thiết kế:** monochrome (`#1a1a1a` dark), chat kiểu iMessage, màu chỉ dành cho avatar bot, logo hãng, và mascot cú Boomi.

---

## 📱 Mobile — `boom-mobile/android` (Kotlin)

| Công nghệ | Để làm gì |
|------------|-----------|
| [Kotlin](https://kotlinlang.org) 2.0 | Ngôn ngữ |
| [Jetpack Compose](https://developer.android.com/jetpack/compose) | UI khai báo |
| [Gradle](https://gradle.org) | Build (`assembleDebug` → APK) |

App Android native; tích hợp backend ở milestone sau.

---

## 🌉 Bridge Zalo Personal — `channels/zalo-node` (Node)

| Package | Phiên bản | Để làm gì |
|---------|-----------|-----------|
| `zca-js` | ^2.0.0 | API Zalo cá nhân (không chính thức) |
| `qrcode` / `pngjs` / `jsqr` | — | QR đăng nhập + tra QR |
| Node SEA | — | Đóng binary độc lập theo OS (single executable) |

Phân phối **đóng gói sẵn trong bộ cài desktop** (Tauri `externalBin`, đặt cạnh file chạy của app — bridge Facebook Personal cũng vậy) nên người dùng cuối không phải tải thêm gì. Đường tải tự động từ GitHub release `zalo-node-bridge-v1` chỉ còn là fallback cuối (thứ tự chạy: bản đóng gói → bản đã tải trước đó → `node server.js` cho dev → tải mới). Nói chuyện với Rust core qua `127.0.0.1:17890` (token auth theo mỗi lần khởi động).

---

## 🤖 LLM Provider (7)

| Provider | Model (10/2026) | Đăng nhập |
|----------|-----------------|-----------|
| **OpenAI** | `gpt-5.5`, `gpt-5.4`, `gpt-5.5-mini`, `gpt-4o`, `gpt-4o-mini` | API key |
| **Anthropic** | `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`, `claude-fable-5-1` | API key |
| **Google** | `gemini-3.1-pro`, `gemini-3.8-flash`, `gemini-3.6-flash`, `gemini-2.5-flash` | API key |
| **xAI** | `grok-4.7`, `grok-4.5`, `grok-4.3`, `grok-4.20`, `grok-build-0.1` | API key |
| **DeepSeek** | `deepseek-chat`, `deepseek-reasoner` | API key |
| **Ollama** | `llama3.3`, `qwen3`, `mistral-small3.1`, `gemma3`… | Không (local) |
| **Custom** | tùy ý | API key + base URL (chuẩn OpenAI) |

---

## 🔌 Connector (18)

| ID | Dịch vụ | Đăng nhập |
|----|---------|-----------|
| `gmail` | Gmail | OAuth2 (1-click) |
| `gcalendar` | Google Calendar | OAuth2 (1-click) |
| `gdrive` | Google Drive | OAuth2 (1-click) |
| `health` | Google Fit | OAuth2 (1-click) |
| `email` | Mọi hộp mail IMAP/SMTP | Email + mật khẩu / App Password |
| `github` | GitHub | OAuth2 / PAT |
| `spotify` | Spotify | OAuth2 |
| `social` | Social API | API key |
| `places` | Tìm địa điểm | API key |
| `flightaware` | FlightAware | API key |
| `duffel` | Duffel (vé máy bay) | API key |
| `ticketmaster` | Ticketmaster | API key |
| `canva` | Canva | OAuth2 |
| `finances` | Plaid (tài khoản ngân hàng) | OAuth2 |
| `meta_ads` | Meta Ads | OAuth2 |
| `shopify` | Shopify | OAuth2 |
| `stripe` | Stripe | API key |
| `tailscale` | Tailscale | API key |

Connector Google hỗ trợ **đăng nhập 1-click** qua OAuth client dùng chung có sẵn (hoặc tự mang client riêng).

---

## 📡 Kênh (8 + bridge)

| Kênh | Gửi | Nhận | Ghi chú |
|---------|-----|------|---------|
| **Telegram** | ✅ | ✅ polling | Reaction, media, sticker |
| **Discord** | ✅ | ✅ polling | Cần bật Message Content Intent |
| **Messenger** | ✅ | ✅ webhook | Đăng nhập Facebook OAuth có sẵn |
| **Slack** | ✅ | ⚠️ 501 trung thực | `chat.postMessage` |
| **WhatsApp** | ✅ | ✅ webhook | Cloud API |
| **Zalo OA** | ✅ | ✅ webhook | Official Account API |
| **LINE** | ✅ | ✅ webhook | Verify chữ ký |
| **Feishu** | ✅ | — | Chỉ gửi |
| **Zalo Personal** | ✅ | ✅ bridge | Đăng nhập QR, @mention, thu hồi, nhóm |

Thao tác kênh cũng là **tool của bot** (`telegram_send`, `discord_send`…) để bot tự hành động đa nền tảng.

---

## 🛠️ DevOps

| Công cụ | Để làm gì |
|------|-----------|
| GitHub Actions | CI (`ci.yml`), build desktop (`desktop.yml`), Android (`mobile.yml`), Zalo bridge (`zalo-bridge.yml`) |
| `devbox.json` | Môi trường dev tái lập được (Node 22, Rust) |
| `cargo test` | 760+ test Rust |
| `tsc --noEmit` | Kiểm tra TypeScript cho UI desktop |
