# 🏗️ Kiến trúc Boom (Tiếng Việt)

> 🌐 **Tiếng Việt** · [English](../en/ARCHITECTURE.md) · [中文](../zh/ARCHITECTURE.md)

Cách Boom được lắp ráp — từ cấu trúc repo cho tới một lượt chat.

---

## 📁 Cấu trúc repo

```
Boom/
├── apps/
│   ├── boom-desktop/              # Tauri 2 + React 18 + TypeScript
│   │   ├── src/              # Giao diện React (chat, sidebar, settings, panel)
│   │   ├── src-tauri/        # Vỏ Rust: cửa sổ, updater, khởi động backend
│   │   └── public/           # Video mascot Boomi, âm thanh, icon
│   └── mobile/
│       └── android/          # Kotlin + Jetpack Compose (Android native)
├── crates/
│   └── boom-core/            # 🦉 BỘ NÃO — Rust thuần, chạy in-process
│       └── src/
│           ├── harness/      # Vòng lặp ReAct, lập lịch DAG, bầy MASS
│           ├── providers/    # Client LLM (OpenAI, Anthropic, Gemini…)
│           ├── connectors/   # 18 tích hợp dịch vụ
│           ├── tools/        # 100+ công cụ có sẵn
│           ├── server/       # HTTP API Axum (:18080) + channels
│           ├── storage/      # Lưu trữ SQLite (bot, trí nhớ, session)
│           ├── proxy/        # Wrapper log / retry / rate-limit
│           └── wiring.rs     # Tiêm phụ thuộc: dựng harness
├── channels/
│   └── zalo-personal/        # Bridge Python (binary tải tự động)
├── skills/                   # Skill cho agent (playbook markdown)
└── docs/                     # ← anh đang ở đây (vi / en / zh)
```

---

## 🧱 Bốn tầng

```mermaid
flowchart TB
    subgraph L1["TẦNG 1 — KÊNH"]
        TG[Telegram] DC[Discord] SL[Slack]
        MS[Messenger] WA[WhatsApp] ZO[Zalo OA]
        LI[LINE] FE[Feishu] ZP[Zalo Personal<br/>qua bridge]
    end
    subgraph L2["TẦNG 2 — SERVER (Axum :18080)"]
        API[REST API<br/>/api/chat · /api/bots · /api/connectors…]
        AUTH[Token auth theo máy<br/>CORS allowlist]
    end
    subgraph L3["TẦNG 3 — NÃO"]
        R[Vòng lặp ReAct]
        D[Lập lịch DAG]
        M[Bầy MASS]
        R --- D --- M
    end
    subgraph L4["TẦNG 4 — TOOLS & CONNECTOR"]
        T[100+ tool<br/>shell · web · file · git…]
        C[18 connector<br/>Gmail · GitHub · Stripe…]
    end
    L1 --> L2 --> L3 --> L4
    L4 --> LLM[LLM Provider<br/>OpenAI · Anthropic · Gemini · Grok · DeepSeek · Ollama]
```

### Tầng 1 — Kênh (`server/channels/`)
Triển khai API thật sau trait `ChannelAdapter`:
- **Telegram** — verify `getMe`, gửi `sendMessage`, polling `getUpdates`
- **Discord** — verify/gửi/poll (cần bật Message Content Intent)
- **Messenger** — Graph API + luồng đăng nhập Facebook OAuth
- **Slack / WhatsApp / LINE / Zalo OA** — verify + gửi thật; webhook nhận tin
- **Zalo Personal** — bridge Python riêng (`channels/zalo-personal/`), đăng nhập QR, tự khởi động, binary PyInstaller tải tự động (~16–37 MB)

Token kênh lưu ở `$BOOM_HOME/channels/<id>.json` (0600).

### Tầng 2 — Server (`server/`)
HTTP API [Axum](https://github.com/tokio-rs/axum) trên `127.0.0.1:18080`:
- `POST /api/chat` — một lượt chat (JSON hoặc SSE stream)
- `GET/POST /api/bots` — CRUD bot
- `POST /api/bot-groups/*` — nhóm đa agent
- `GET/POST /api/connectors/*` — luồng OAuth & quản lý token
- `POST /api/tools/run` — chạy tool trực tiếp
- Auth: token 256-bit theo máy (`$BOOM_HOME/.api_token`, 0600); `/api/health` luôn mở để app phát hiện backend.

### Tầng 3 — Não (`harness/`)
Một đường chạy, ba chiến lược (tự chọn bằng heuristic):

| Chiến lược | Module | Cách chạy |
|----------|--------|-----------|
| **ReAct** | `harness/react.rs` | Vòng lặp Suy nghĩ → Hành động → Quan sát, tối đa N vòng |
| **DAG** | `harness/dag.rs` | Planner tách mục tiêu → node công việc → chạy song song theo phụ thuộc |
| **MASS** | `harness/mass.rs` | Các agent PLANNER / CODER / REVIEWER / CRITIC / LEARNER chạy song song, gộp kết quả |

### Tầng 4 — Tool & Connector
- **100+ tool** (`tools/`): shell, file, web search/fetch, git, sửa code, HTTP (có chặn SSRF), cron, TTS…
- **18 connector** (`connectors/`): mỗi cái mở thêm tool (ví dụ `gmail_send`, `github_create_issue`) sau khi đăng nhập. Token mã hóa: ưu tiên OS keychain, dự phòng file AES-256-GCM.

---

## 💬 Một lượt chat đi qua những đâu

```mermaid
sequenceDiagram
    participant UI as Desktop / Kênh
    participant S as Axum Server
    participant H as WiredHarness
    participant R as ReActLoop
    participant P as LLM Provider
    participant T as Tools

    UI->>S: POST /api/chat {prompt, bot_id}
    S->>H: run_turn(req)
    H->>R: loop(prompt, tools, memory)
    loop tối đa N vòng
        R->>P: chat(messages, tools)
        P-->>R: tool_calls / reply
        R->>T: execute(tool_calls)
        T-->>R: observations
    end
    R-->>H: TurnResult {reply}
    H->>S: lưu tin nhắn
    S-->>UI: {reply} hoặc SSE stream
```

1. **Vào** — UI hoặc adapter kênh gọi `/api/chat` (hoặc bản SSE).
2. **Ngữ cảnh** — system prompt của bot + trí nhớ riêng + lịch sử session được ráp lại.
3. **Vòng lặp** — ReAct chạy: LLM đề xuất gọi tool → tool chạy (qua cổng kiểm duyệt) → kết quả đưa ngược lại.
4. **Lưu** — tin nhắn user + assistant lưu vào SQLite (bảng `sessions` / `messages`), theo từng bot.
5. **Trả lời** — câu trả lời cuối trả về JSON hoặc stream qua SSE.

---

## 🗄️ Lưu trữ (`storage/`)

SQLite (`$BOOM_HOME/boom.db`), mọi secret 0600:

| Bảng | Dùng làm gì |
|-------|-------------|
| `bots` | Định nghĩa bot (tên, avatar, system prompt, `active`) |
| `bot_memories` | Trí nhớ riêng từng bot (`WHERE bot_id = ?`) |
| `sessions` / `messages` | Lịch sử chat theo session |
| `bot_groups` | Định nghĩa nhóm đa agent |
| `cron_jobs` | Tác vụ hẹn giờ |

---

## 🔐 Mô hình bảo mật

- **Token API theo máy** — mọi `/api/*` cần `Authorization: Bearer` (app desktop bypass qua trusted origin)
- **CORS allowlist** — chỉ `tauri://`, `https://tauri.localhost`, `http://localhost:*`
- **Secret** — OS keychain → file AES-256-GCM; không log, không trả qua API
- **Chặn SSRF** — chặn mạng private, ghim IP đã resolve (chống DNS-rebinding)
- **Cổng kiểm duyệt tool** — tool nguy hiểm phải qua approval, không dùng denylist

---

## 📦 Build & phát hành

| Sản phẩm | Build bởi | Đầu ra |
|----------|-----------|--------|
| Desktop | `.github/workflows/desktop.yml` (Tauri) | `.msi` / `.dmg` / `.AppImage` + chữ ký updater |
| Android | `.github/workflows/mobile.yml` (Gradle) | `boom-android-debug.apk` |
| Zalo bridge | `.github/workflows/zalo-bridge.yml` (PyInstaller) | binary theo OS trên release `zalo-bridge-v1` |

Tự động cập nhật: Tauri updater ký số qua `latest.json`.
