# Boom 🦉 — Tài liệu (Tiếng Việt)

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/actions/workflows/ci.yml"><img src="https://github.com/TheOwlOps/Boom/actions/workflows/ci.yml/badge.svg" alt="CI"/></a>
  <img src="https://img.shields.io/badge/rust-1.85-orange.svg" alt="Rust 1.85"/>
  <img src="https://img.shields.io/badge/tauri-2.12-blue.svg" alt="Tauri 2.12"/>
  <img src="https://img.shields.io/badge/react-18-61dafb.svg" alt="React 18"/>
  <img src="https://img.shields.io/badge/kotlin-2.0-purple.svg" alt="Kotlin"/>
  <img src="https://img.shields.io/badge/license-MIT-yellow.svg" alt="MIT"/>
</p>

> 🌐 Ngôn ngữ: **Tiếng Việt** · [English](../en/README.md) · [中文](../zh/README.md)

**Boom** là bộ khung AI agent đa kênh, mã nguồn mở. Anh chat với nó qua Telegram, Discord, Slack, Messenger, WhatsApp, Zalo, LINE, Feishu — hoặc dùng app desktop và mobile. Nó tự lên kế hoạch, code, nghiên cứu, vận hành công việc, còn việc gì rủi ro thì hỏi ý anh trước.

> **Khung chạy (harness), không phải model.** Boom điều phối các LLM hàng đầu (OpenAI, Anthropic, Google, xAI, DeepSeek…) — kiểu như OpenClaw nhưng làm lại cho vận hành đa kênh.

---

## 📚 Mục lục tài liệu

| Tài liệu | Mô tả |
|----------|-------|
| [🏗️ Kiến trúc](ARCHITECTURE.md) | Thiết kế hệ thống, luồng tin nhắn, bản đồ module |
| [🧰 Công nghệ](TECH_STACK.md) | Mọi công nghệ dùng trong từng thành phần |
| [✨ Tính năng](FEATURES.md) | Provider, connector, channel, bot, nhóm |
| [📦 Cài đặt](INSTALL.md) | Build & cài trên mọi nền tảng |
| [🚀 Hướng dẫn dùng](USAGE.md) | Workflow hằng ngày, mẹo hay |

---

## ⚡ Tổng quan 30 giây

```mermaid
flowchart LR
    U[Bạn] -->|chat| T[Telegram / Discord / Zalo / ...]
    U -->|chat| D[App Desktop]
    U -->|chat| M[App Mobile]
    T --> B[🦉 Boom Core<br/>Rust]
    D --> B
    M --> B
    B -->|ReAct / DAG / MASS| LLM[OpenAI · Anthropic · Gemini · Grok · ...]
    B -->|tools| C[18 Connector<br/>Gmail · GitHub · Stripe · ...]
```

### Vì sao chọn Boom?

| | Boom | Chatbot thường |
|---|---|---|
| **Kênh** | 8 nền tảng nhắn tin + desktop + mobile | 1 giao diện web |
| **Não** | Bộ lập kế hoạch hợp nhất ReAct + DAG + MASS | 1 chuỗi prompt đơn |
| **Công cụ** | 100+ tool có sẵn + 18 connector dịch vụ | Vài plugin lẻ |
| **Trí nhớ** | Mỗi bot nhớ riêng trên SQLite | Dùng chung / không có |
| **Riêng tư** | Tự host, key nằm trên máy anh | Phải có tài khoản cloud |
| **Chi phí** | Miễn phí, mã nguồn mở (MIT) | Trả phí thuê bao |

---

## 🖥️ Giao diện

### Desktop — chat với các trợ lý AI

```
┌─────────────────────────────────────────────────────────────┐
│ 🦉 Boom                                    [+][⌘K]  ● ● ●  │
├──────────────┬──────────────────────────────┬───────────────┤
│ 🔍 Search    │  ┌────────────────────────┐  │  ┌─────────┐  │
│              │  │ 🤖 Bot        10:24 ✓✓ │  │  │    🤖   │  │
│ 👤 Alice     │  │ Sure! Here's the...    │  │  │  Alice  │  │
│ 👤 Bob       │  └────────────────────────┘  │  │ AI Asst │  │
│              │        ┌──────────────────┐  │  │─────────│  │
│ GROUPS       │        │ You       10:25 ✓✓│  │  │ Tools   │  │
│ 👥 Support   │        │ Thanks!          │  │  │ Channels│  │
│              │        └──────────────────┘  │  └─────────┘  │
│ ⚙ Settings   │  [⚡ GPT-5.5 ▾][Message… ][➤] │               │
└──────────────┴──────────────────────────────┴───────────────┘
```

- **Trái:** sidebar teammate & nhóm (quản lý bot inline kiểu VS Code)
- **Giữa:** chat kiểu iMessage, nút chuyển provider/model ngay trong khung nhập
- **Phải:** panel bot — avatar, sửa inline, chip tools & channels

---

## 🧩 Khái niệm cốt lõi

### 🤖 Bot
Tạo bao nhiêu trợ lý AI tùy thích. Mỗi bot có **tên, avatar, system prompt và trí nhớ riêng** — bot A không bao giờ đọc được chat của bot B.

### 👥 Nhóm bot
Cho 2–6 bot vào chat nhóm với 1 bot **Chief-of-Staff** 👑 điều phối. Các bot bàn giao việc cho nhau bằng tag `[HANDOFF:@name]` và dùng chung thư mục workspace.

### 🔌 Connector (18)
Đăng nhập 1-click OAuth hoặc API key cho Gmail, Google Calendar/Drive, GitHub, Spotify, Stripe, Shopify, Meta Ads… Token được mã hóa (OS keychain → AES-256-GCM).

### 📡 Kênh (8)
Telegram, Discord, Slack, Messenger, WhatsApp, Zalo OA, LINE, Feishu — đều là API thật, không fake. Thêm **Zalo Personal** qua bridge binary tải tự động.

### 🧠 Chiến lược não
| Chiến lược | Dùng khi |
|----------|----------|
| **ReAct** (mặc định) | Chat hằng ngày, việc nhanh |
| **DAG** | Việc nhiều bước, chạy song song |
| **MASS** | Bài khó — các agent chuyên gia tranh luận & tổng hợp |

---

## 🚀 Bắt đầu nhanh

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/desktop
npm install && npm run tauri dev
```

Rồi vào **Settings → Providers** → dán API key → chat. 🎉

Chi tiết: [📦 Cài đặt](INSTALL.md) · [🚀 Hướng dẫn dùng](USAGE.md)

---

## 🤝 Đóng góp

Chào đón PR! Xem [CONTRIBUTING.md](../CONTRIBUTING.md). Nhớ quy tắc **no decorative code**: module nào cũng phải nằm trên đường chạy thật.

## 📄 Giấy phép

[MIT](../LICENSE) — miễn phí cho cả cá nhân và thương mại.
