# Boom 🦉 — Documentation (English)

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/actions/workflows/ci.yml"><img src="https://github.com/TheOwlOps/Boom/actions/workflows/ci.yml/badge.svg" alt="CI"/></a>
  <img src="https://img.shields.io/badge/rust-1.85-orange.svg" alt="Rust 1.85"/>
  <img src="https://img.shields.io/badge/tauri-2.12-blue.svg" alt="Tauri 2.12"/>
  <img src="https://img.shields.io/badge/react-18-61dafb.svg" alt="React 18"/>
  <img src="https://img.shields.io/badge/kotlin-2.0-purple.svg" alt="Kotlin"/>
  <img src="https://img.shields.io/badge/license-MIT-yellow.svg" alt="MIT"/>
</p>

> 🌐 Available in: [Tiếng Việt](../vi/README.md) · **English** · [中文](../zh/README.md)

**Boom** is an open-source, multi-channel AI agent harness. Chat with it from Telegram, Discord, Slack, Messenger, WhatsApp, Zalo, LINE, or Feishu — or use the native desktop and mobile apps. It plans, codes, researches, and runs business operations autonomously, with a human in the approval loop for anything risky.

> **Harness, not a model.** Boom orchestrates frontier LLMs (OpenAI, Anthropic, Google, xAI, DeepSeek…) — think OpenClaw, rebuilt for multi-channel business operations.

---

## 📚 Documentation Index

| Document | Description |
|----------|-------------|
| [🏗️ Architecture](ARCHITECTURE.md) | System design, message flow, module map |
| [🧰 Tech Stack](TECH_STACK.md) | Every technology used, per component |
| [✨ Features](FEATURES.md) | Providers, connectors, channels, bots, groups |
| [📦 Installation](INSTALL.md) | Build & install on every platform |
| [🚀 Usage Guide](USAGE.md) | Daily workflows, tips & tricks |

---

## ⚡ 30-Second Overview

```mermaid
flowchart LR
    U[You] -->|chat| T[Telegram / Discord / Zalo / ...]
    U -->|chat| D[Desktop App]
    U -->|chat| M[Mobile App]
    T --> B[🦉 Boom Core<br/>Rust]
    D --> B
    M --> B
    B -->|ReAct / DAG / MASS| LLM[OpenAI · Anthropic · Gemini · Grok · ...]
    B -->|tools| C[18 Connectors<br/>Gmail · GitHub · Stripe · ...]
```

### Why Boom?

| | Boom | Typical chatbot |
|---|---|---|
| **Channels** | 8 messaging platforms + desktop + mobile | 1 web UI |
| **Brain** | ReAct + DAG + MASS unified planner | Single prompt chain |
| **Tools** | 100+ built-in tools + 18 service connectors | A few plugins |
| **Memory** | Per-bot isolated SQLite memory | Shared / none |
| **Privacy** | Self-hosted, keys stay on your machine | Cloud account required |
| **Cost** | Free & open-source (MIT) | Subscription |

---

## 🖥️ Screenshots

### Desktop — chat with your AI teammates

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

- **Left:** teammates & groups sidebar (VS Code-style inline bot management)
- **Center:** iMessage-style chat, provider/model switcher in the composer
- **Right:** bot panel — avatar, inline editing, tools & channels chips

---

## 🧩 Core Concepts

### 🤖 Bots
Create unlimited AI teammates. Each bot has its own **name, avatar, system prompt, and isolated memory** — Bot A can never read Bot B's conversations.

### 👥 Bot Groups
Put 2–6 bots in a group chat with a **Chief-of-Staff** bot that delegates work. Bots hand off to each other with `[HANDOFF:@name]` tags and share a workspace folder.

### 🔌 Connectors (18)
One-click OAuth or API-key login for Gmail, Google Calendar/Drive, GitHub, Spotify, Stripe, Shopify, Meta Ads, and more. Tokens are encrypted (OS keychain → AES-256-GCM fallback).

### 📡 Channels (8)
Telegram, Discord, Slack, Messenger, WhatsApp, Zalo OA, LINE, Feishu — real API implementations, no fakes. Plus **Zalo Personal** via a lazy-downloaded bridge binary.

### 🧠 Brain Strategies
| Strategy | Best for |
|----------|----------|
| **ReAct** (default) | Everyday chat, quick tasks |
| **DAG** | Multi-step plans run in parallel |
| **MASS** | Hard problems — specialist agents debate & merge |

---

## 🚀 Quick Start

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/desktop
npm install && npm run tauri dev
```

Then: **Settings → Providers** → paste an API key → chat. 🎉

Full instructions: [📦 Installation](INSTALL.md) · [🚀 Usage](USAGE.md)

---

## 🤝 Contributing

PRs welcome! See the root [CONTRIBUTING.md](../CONTRIBUTING.md). Please follow the **no decorative code** rule: every module must be wired into a real execution path.

## 📄 License

[MIT](../LICENSE) — free for personal and commercial use.
