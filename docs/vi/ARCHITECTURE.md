# 🏗️ Kiến trúc Dias

> 🌐 **Tiếng Việt** · [English](../en/ARCHITECTURE.md) · [中文](../zh/ARCHITECTURE.md)

Cách Dias được lắp ráp — từ cấu trúc repo cho tới một lượt chat, với lõi Rust chạy ngay trong ứng dụng desktop.

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 📁 Cấu trúc repo

```text
Dias/
├── apps/
│   ├── desktop/                   # Tauri 2 + React + TypeScript
│   │   ├── src/                       # Giao diện React (chat, sidebar, settings, panel)
│   │   ├── src-tauri/                 # Vỏ Rust: cửa sổ, updater, khởi động lõi
│   │   └── public/                    # Locale UI (8 ngôn ngữ, JSON lồng nhau), âm thanh, icon
│   ├── installer/                 # Windows (Tauri + NSIS)
│   └── mobile/                     # PWA ở thư mục gốc + app Android
│       └── android/                   # Kotlin + Jetpack Compose (Android native)
├── braining/
│   ├── core/                      # BỘ NÃO — Rust, chạy in-process trong app desktop
│   │   └── src/
│   │       ├── harness/           # Vòng lặp agent, sub-agent, loop guard
│   │       ├── providers/         # Client LLM (OpenAI, Anthropic, Gemini…)
│   │       ├── connectors/        # 18 tích hợp dịch vụ
│   │       ├── tools/             # 150 công cụ tích hợp (registry ở tools/mod.rs)
│   │       ├── server/            # HTTP API Axum + kênh chat, routine, goal runner
│   │       ├── storage/           # Lưu trữ (bot, trí nhớ, session)
│   │       ├── groups/            # Group chat nhiều bot
│   │       ├── security/          # Khiên bí mật, phân loại hành động, audit
│   │       ├── ssh/               # Client SSH in-process, sổ host theo bot
│   │       └── proxy/             # Wrapper log / retry / rate-limit
│   ├── cli/                       # Công cụ dòng lệnh
│   ├── agents/                    # Điều phối agent CLI
│   └── video/                     # Phân tích video
├── channels/                      # Bridge độc lập cho kênh cá nhân
│   ├── facebook-personal/
│   ├── whatsapp-node/
│   └── zalo-node/
├── plugins/dias-mcp/              # Hạ tầng MCP dùng chung
├── skills/                        # 61 skill (mỗi skill một SKILL.md)
├── assets/logo/                   # Logo và nhận diện
├── evals/                         # Bộ kiểm tra năng lực
├── deploy/                        # Kịch bản triển khai
└── docs/                          # ← bạn đang ở đây (vi / en / zh)
```

---

## 🧱 Bốn tầng

```mermaid
flowchart TB
    subgraph L1["TẦNG 1 — KÊNH"]
        TG[Telegram] DC[Discord] SL[Slack]
        MS[Messenger] WA[WhatsApp] ZO[Zalo OA]
        LI[LINE] FE[Feishu] ZP[Kênh cá nhân<br/>qua bridge]
    end
    subgraph L2["TẦNG 2 — SERVER (Axum)"]
        API[REST API<br/>/api/chat · /api/bots · /api/connectors…]
        AUTH[Token auth theo máy<br/>CORS allowlist]
    end
    subgraph L3["TẦNG 3 — NÃO"]
        R[Vòng lặp agent]
        SA[Sub-agent]
        LG[Loop guard]
        R --- SA --- LG
    end
    subgraph L4["TẦNG 4 — TOOLS & CONNECTOR"]
        T[154 tool<br/>shell · web · file · git…]
        C[22 connector<br/>Gmail · GitHub · Stripe…]
    end
    L1 --> L2 --> L3 --> L4
    L4 --> LLM[LLM Provider<br/>OpenAI · Anthropic · Gemini · xAI · DeepSeek · Ollama]
```

### Tầng 1 — Kênh (`server/channels/`)

Triển khai API thật sau trait `ChannelAdapter`:

- **Telegram** — verify `getMe`, gửi `sendMessage`, polling `getUpdates`
- **Discord** — verify/gửi/poll (cần bật Message Content Intent)
- **Messenger** — Graph API + luồng đăng nhập Facebook OAuth
- **Slack / WhatsApp / LINE / Zalo OA** — verify + gửi thật; webhook nhận tin
- **Kênh cá nhân** — bridge độc lập trong `channels/` (`facebook-personal`, `whatsapp-node`, `zalo-node`), đăng nhập bằng phiên/QR ngay trên máy của bạn

Token kênh lưu ở `$DIAS_HOME/channels/<id>.json` (0600).

### Tầng 2 — Server (`server/`)

HTTP API [Axum](https://github.com/tokio-rs/axum) trên `127.0.0.1`, cổng lấy từ biến `DIAS_API_PORT` (mặc định `18080`):

- `POST /api/chat` — một lượt chat (JSON hoặc SSE stream)
- `GET/POST /api/bots` — CRUD bot
- `POST /api/bot-groups/*` — nhóm đa agent
- `GET/POST /api/connectors/*` — luồng OAuth & quản lý token
- `POST /api/tools/run` — chạy tool trực tiếp
- Auth: token theo máy tại `$DIAS_HOME/.api_token` (0600), gửi qua `Authorization: Bearer`; `/api/health` luôn mở để app phát hiện backend.

### Tầng 3 — Não (`harness/`)

Vòng lặp agent là đường chạy chính của mọi lượt chat: mô hình đề xuất gọi tool, tool chạy qua lớp phân loại bảo mật, kết quả đưa ngược lại cho tới khi có câu trả lời cuối. Quanh vòng lặp này là các cơ chế kỷ luật làm việc:

| Cơ chế | Vai trò |
|---|---|
| **Sub-agent** | Bot sinh bot con cho việc phụ, sâu tối đa 2 tầng, có giới hạn thời gian chạy nền |
| **Loop guard** | Phát hiện bot lặp vòng dựa trên tín hiệu tiến triển, tự thích nghi theo từng bot |
| **Goal Runner** | Chạy tự chủ theo mục tiêu (tuỳ chọn, mặc định tắt theo bot); mỗi bước xong phải có bằng chứng |
| **Nén ngữ cảnh** | Tóm tắt lịch sử và chọn tool theo từng lượt để phiên dài vẫn nhanh và tiết kiệm |

### Tầng 4 — Tool & Connector

- **154 tool** (`tools/`, registry tại `tools/mod.rs`): shell, file, tìm kiếm/cào/crawl web, git, sửa code, HTTP (có chặn SSRF), routine, giọng nói…
- **22 connector** (`connectors/`): mỗi cái mở thêm tool (ví dụ `gmail_send`, `github_create_issue`) sau khi đăng nhập. Token mã hóa: ưu tiên OS keychain, dự phòng file AES-256-GCM.

---

## 💬 Một lượt chat đi qua những đâu

1. **Vào** — UI hoặc adapter kênh gọi `/api/chat` (hoặc bản SSE).
2. **Ngữ cảnh** — system prompt của bot + trí nhớ riêng + lịch sử session được ráp lại; bộ tool của lượt được chọn theo nhu cầu.
3. **Vòng lặp** — mô hình đề xuất gọi tool → tool chạy (qua lớp phân loại bảo mật) → kết quả đưa ngược lại.
4. **Lưu** — tin nhắn user + assistant lưu vào storage, theo phạm vi từng bot.
5. **Trả lời** — câu trả lời cuối trả về JSON hoặc stream qua SSE.

> [!NOTE]
> Lịch sử riêng của bạn chỉ được tìm kiếm ở lượt bạn hỏi trực tiếp. Lượt do bot khác uỷ việc, lượt group hay routine không chạm được vào vùng lịch sử đó — đây là ranh giới cô lập theo từng bot, áp dụng cả cho tìm kiếm session và dạy-bằng-minh-hoạ.

---

## 🗄️ Lưu trữ (`storage/`)

Dữ liệu nằm trong `$DIAS_HOME`, mọi secret đều 0600:

| Thành phần | Dùng làm gì |
|---|---|
| Định nghĩa bot | Tên, avatar, system prompt, vị thế Primary Bot của roster |
| Trí nhớ bot | Trí nhớ riêng từng bot — luôn truy vấn theo `bot_id` |
| `sessions` / `messages` | Lịch sử chat theo session |
| Nhóm bot | Định nghĩa group chat đa agent |
| Việc hẹn giờ | Routine theo lịch và theo sự kiện |

---

## 🔐 Mô hình bảo mật

- **Token API theo máy** — mọi `/api/*` cần `Authorization: Bearer` (app desktop đi qua origin đáng tin cậy của chính nó)
- **CORS allowlist** — chỉ `tauri://`, `https://tauri.localhost`, `http://localhost:*`
- **Secret** — OS keychain → file AES-256-GCM; không log, không trả qua API
- **Chặn SSRF** — chặn mạng private, ghim IP đã resolve (chống DNS-rebinding)
- **Phân loại hành động + audit** — mọi hành động đều được phân loại và ghi audit trail; chỉ hành động liên quan **thanh toán/tiền** mới dừng lại hỏi duyệt, mọi thứ khác chạy tự động
- **Khiên bí mật** — thông tin đăng nhập không lọt vào đầu ra của mô hình

---

## 📦 Build & phát hành

| Sản phẩm | Build bởi | Đầu ra |
|---|---|---|
| Desktop | `.github/workflows/desktop.yml` (Tauri) | `.msi` / `.dmg` / `.AppImage` + chữ ký updater |
| Android | `.github/workflows/mobile.yml` (Gradle) | APK từ `apps/mobile/android` |
| Bridge kênh | Đóng gói kèm bản cài desktop | Binary theo OS trong thư mục `channels/` |

Tự động cập nhật: Tauri updater ký số qua `latest.json`. Bản phát hành mới nhất là **v0.4.2**.

> [!TIP]
> Kiểm chứng nhanh sau khi sửa lõi: `cargo test -p dias-core`. Phía desktop: `npm test` và `npm run typecheck` trong `apps/desktop`.

---

<p align="center"><sub>📚 <a href="README.md">Trang chính (VI)</a> · <a href="../README.md">Mục lục tài liệu</a> · <a href="../../README.md">Dias README</a></sub></p>
