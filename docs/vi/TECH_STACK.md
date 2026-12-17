# 🧰 Công nghệ dùng trong Dias

> 🌐 **Tiếng Việt** · [English](../en/TECH_STACK.md) · [中文](../zh/TECH_STACK.md)

Mọi công nghệ trong Dias, chia theo từng thành phần. Không có gì trang trí — cái nào cũng nằm trên đường chạy thật.

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## <img src="../../assets/logo/diasi-icon.png" alt="Dias" width="28" /> Core — `braining/core` (Rust)

| Crate | Phiên bản | Để làm gì |
|---|---|---|
| [tokio](https://tokio.rs) | 1.x (full) | Runtime async — server, harness, polling kênh |
| [axum](https://github.com/tokio-rs/axum) | 0.8 | HTTP server (`127.0.0.1`, cổng `DIAS_API_PORT`, mặc định `18080`) |
| [tower](https://github.com/tower-rs/tower) / tower-http | 0.5 / 0.6 | Middleware: CORS, giới hạn body |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12 | HTTP client — **TLS thuần Rust** (`rustls-tls-native-roots`, không cần OpenSSL), tôn trọng `HTTP(S)_PROXY` |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.40 (bundled) | SQLite đóng gói sẵn — không phụ thuộc hệ thống |
| [serde](https://serde.rs) / serde_json | 1.x | Serialize mọi nơi |
| [rustls](https://github.com/rustls/rustls) | 0.23 | TLS (IMAP/SMTP cho connector email, HTTPS) |
| [async-imap](https://github.com/djc/async-imap) / [lettre](https://lettre.rs) | — | Connector email: đọc IMAP + gửi SMTP |
| [keyring](https://github.com/hwchen/keyring) | 4.x | Keychain của OS để lưu secret (tầng 1) |
| [aes-gcm](https://github.com/RustCrypto/AEADs) | — | File mã hoá AES-256-GCM dự phòng (tầng 2) |
| [hmac](https://github.com/RustCrypto/MACs) / sha2 | — | Verify chữ ký webhook |
| [thiserror](https://github.com/dtolnay/thiserror) | 2.x | Xử lý lỗi |
| [async-trait](https://github.com/dtolnay/async-trait) | 0.1 | Trait async (connector, channel) |

> [!NOTE]
> **Vì sao Rust?** Một binary tĩnh duy nhất, không cần cài runtime, concurrency an toàn bộ nhớ cho vòng lặp agent, SQLite/TLS không phụ thuộc hệ thống — app desktop cài là chạy, không ma sát.

Repo còn ba crate hỗ trợ: `braining/cli/` (công cụ dòng lệnh), `braining/agents/` (điều phối agent CLI) và `braining/video/` (phân tích video).

---

## 🖥️ Desktop — `dias-desktop`

### Vỏ app (Rust, `src-tauri/`)

| Crate | Phiên bản | Để làm gì |
|---|---|---|
| [tauri](https://tauri.app) | 2.x | Cửa sổ native, system tray, tự động cập nhật |
| tauri-plugin-updater | 2.x | Auto-update ký số qua `latest.json` |
| tauri-plugin-process / opener / log | 2.x | Điều khiển process, mở URL, log |

### Giao diện (TypeScript)

| Package | Phiên bản | Để làm gì |
|---|---|---|
| [react](https://react.dev) | 18.3 | Framework UI |
| [TypeScript](https://www.typescriptlang.org) | 5.x | An toàn kiểu |
| [@tauri-apps/api](https://tauri.app) | 2.x | Cầu nối Frontend ↔ Rust |
| [vite](https://vite.dev) | 5.x | Dev server & bundler |
| [tailwindcss](https://tailwindcss.com) | 3.x | Style utility (+ CSS var riêng) |
| [lucide-react](https://lucide.dev) | — | Icon |
| [react-markdown](https://github.com/remarkjs/react-markdown) + remark-gfm | — | Render markdown trong chat |

**Ngôn ngữ thiết kế:** dark mode nền `#000000`, panel `#0e0e0e`, lớp nổi `#1a1a1a`, viền trắng 9%, chữ `#f5f5f5`; màu nhấn dành cho avatar bot và logo hãng. Giao diện có **8 locale × 1.865 key** (JSON lồng nhau ở `dias-desktop/public/locales/`).

---

## 📱 Mobile — `dias-mobile/`

| Thành phần | Công nghệ | Để làm gì |
|---|---|---|
| PWA (thư mục gốc) | HTML + `manifest.json` + service worker (`sw.js`) | Bản web cài được trên điện thoại |
| App Android (`android/`) | [Kotlin](https://kotlinlang.org) + [Jetpack Compose](https://developer.android.com/jetpack/compose) | UI native |
| Build Android | [Gradle](https://gradle.org) | `assembleDebug` → APK |

---

## 🌉 Bridge kênh cá nhân — `channels/` (Node)

Ba bridge độc lập, mỗi bridge một thư mục:

| Bridge | Để làm gì |
|---|---|
| `channels/facebook-personal/` | Kênh Messenger cá nhân qua phiên đăng nhập của bạn |
| `channels/whatsapp-node/` | Kênh WhatsApp qua bridge Node |
| `channels/zalo-node/` | Kênh Zalo cá nhân (`zca-js`), đăng nhập QR |

Bridge Zalo dùng thêm `qrcode` / `pngjs` / `jsqr` cho luồng QR và Node SEA để đóng binary độc lập theo OS.

Phân phối **đóng gói sẵn trong bộ cài desktop** (Tauri `externalBin`, đặt cạnh file chạy của app) nên người dùng cuối không phải tải thêm gì. Đường tải tự động từ GitHub release chỉ còn là fallback cuối (thứ tự chạy: bản đóng gói → bản đã tải trước đó → `node server.js` cho dev → tải mới). Bridge nói chuyện với Rust core qua localhost kèm token auth theo mỗi lần khởi động.

---

## 🤖 LLM Provider

Dias không khoá vào một hãng mô hình nào — bạn mang provider của mình, cấu hình một lần trong **Settings**, và trong chat chỉ chọn lại từ danh sách đã cấu hình.

| Provider | Đăng nhập |
|---|---|
| **OpenAI** | API key |
| **Anthropic** | API key |
| **Google** | API key |
| **xAI** | API key |
| **DeepSeek** | API key |
| **Ollama** | Không cần key (chạy local) |
| **Custom** | API key + base URL (chuẩn OpenAI) |

> [!TIP]
> Danh sách model cụ thể thay đổi theo từng provider và theo thời điểm — app luôn lấy danh sách model sống từ provider đã kết nối thay vì gán cứng trong tài liệu.

---

## 🔌 Connector (18)

| ID | Dịch vụ | Đăng nhập |
|---|---|---|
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

Connector Google hỗ trợ **đăng nhập 1-click** qua OAuth client dùng chung có sẵn trong app (hoặc tự mang client riêng).

---

## 📡 Kênh (8 + bridge)

| Kênh | Gửi | Nhận | Ghi chú |
|---|---|---|---|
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
|---|---|
| GitHub Actions | CI (`ci.yml`), build desktop (`desktop.yml`), Android (`mobile.yml`), bridge Zalo (`zalo-bridge.yml`) |
| `devbox.json` | Môi trường dev tái lập được (Node 22, Rust) |
| `cargo test -p dias-core` | Bộ test của lõi Rust |
| `npm test` + `npm run typecheck` | Test và kiểm tra kiểu cho UI desktop (trong `dias-desktop`) |

---

<p align="center"><sub>📚 <a href="README.md">Trang chính (VI)</a> · <a href="../README.md">Mục lục tài liệu</a> · <a href="../../README.md">Dias README</a></sub></p>
