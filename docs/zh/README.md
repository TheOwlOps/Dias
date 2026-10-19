# Boom 🦉 — 文档（简体中文）

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/actions/workflows/ci.yml"><img src="https://github.com/TheOwlOps/Boom/actions/workflows/ci.yml/badge.svg" alt="CI"/></a>
  <img src="https://img.shields.io/badge/rust-1.85-orange.svg" alt="Rust 1.85"/>
  <img src="https://img.shields.io/badge/tauri-2.12-blue.svg" alt="Tauri 2.12"/>
  <img src="https://img.shields.io/badge/react-18-61dafb.svg" alt="React 18"/>
  <img src="https://img.shields.io/badge/kotlin-2.0-purple.svg" alt="Kotlin"/>
  <img src="https://img.shields.io/badge/license-MIT-yellow.svg" alt="MIT"/>
</p>

> 🌐 语言：[Tiếng Việt](../vi/README.md) · [English](../en/README.md) · **中文**

**Boom** 是一个开源的多渠道 AI Agent 框架。通过 Telegram、Discord、Slack、Messenger、WhatsApp、Zalo、LINE、飞书与它聊天——或使用桌面端和移动端 App。它能自主规划、写代码、做研究、处理业务，遇到高风险操作会先请示你。

> **是框架（harness），不是模型。** Boom 负责编排前沿大模型（OpenAI、Anthropic、Google、xAI、DeepSeek……）——可以理解为面向多渠道业务重造的 OpenClaw。

---

## 📚 文档索引

| 文档 | 说明 |
|----------|-------|
| [🏗️ 架构](ARCHITECTURE.md) | 系统设计、消息流转、模块地图 |
| [🧰 技术栈](TECH_STACK.md) | 每个组件使用的技术明细 |
| [✨ 功能](FEATURES.md) | Provider、连接器、渠道、Bot、群组 |
| [📦 安装](INSTALL.md) | 全平台构建与安装指南 |
| [🚀 使用指南](USAGE.md) | 日常工作流与技巧 |

---

## ⚡ 30 秒总览

```mermaid
flowchart LR
    U[你] -->|聊天| T[Telegram / Discord / Zalo / ...]
    U -->|聊天| D[桌面端 App]
    U -->|聊天| M[移动端 App]
    T --> B[🦉 Boom Core<br/>Rust]
    D --> B
    M --> B
    B -->|ReAct / DAG / MASS| LLM[OpenAI · Anthropic · Gemini · Grok · ...]
    B -->|工具| C[18 个连接器<br/>Gmail · GitHub · Stripe · ...]
```

### 为什么选 Boom？

| | Boom | 普通聊天机器人 |
|---|---|---|
| **渠道** | 8 个消息平台 + 桌面 + 移动 | 1 个网页界面 |
| **大脑** | ReAct + DAG + MASS 统一规划器 | 单条 prompt 链 |
| **工具** | 100+ 内置工具 + 18 个服务连接器 | 几个零散插件 |
| **记忆** | 每个 Bot 独立 SQLite 记忆 | 共用 / 没有 |
| **隐私** | 自托管，密钥留在本机 | 需要云账号 |
| **费用** | 免费开源（MIT） | 订阅付费 |

---

## 🖥️ 界面预览

### 桌面端——与 AI 队友聊天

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

- **左：** 队友与群组侧栏（VS Code 风格的内联 Bot 管理）
- **中：** iMessage 风格聊天，输入框内可切换 provider/model
- **右：** Bot 面板——头像、内联编辑、工具与渠道标签

---

## 🧩 核心概念

### 🤖 Bot
创建无限个 AI 队友。每个 Bot 有**名字、头像、系统提示词和独立记忆**——Bot A 永远看不到 Bot B 的聊天记录。

### 👥 Bot 群组
把 2–6 个 Bot 拉进群聊，设一个 **👑 Chief-of-Staff** 负责分派。Bot 之间用 `[HANDOFF:@name]` 标签交接任务，共享一个 workspace 文件夹。

### 🔌 连接器（18 个）
Gmail、日历、云盘、GitHub、Spotify、Stripe、Shopify、Meta Ads 等，支持一键 OAuth 或 API Key 登录。Token 加密存储（系统钥匙串 → AES-256-GCM）。

### 📡 渠道（8 个）
Telegram、Discord、Slack、Messenger、WhatsApp、Zalo OA、LINE、飞书——全部真实 API 实现，绝无造假。另有 **Zalo 个人号**桥接（自动下载二进制）。

### 🧠 大脑策略
| 策略 | 适用场景 |
|----------|----------|
| **ReAct**（默认） | 日常聊天、快速任务 |
| **DAG** | 多步骤目标，并行执行 |
| **MASS** | 难题——专家 Agent 辩论后汇总 |

---

## 🚀 快速开始

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/desktop
npm install && npm run tauri dev
```

然后：**Settings → Providers** → 粘贴 API Key → 开始聊天 🎉

详细步骤：[📦 安装](INSTALL.md) · [🚀 使用指南](USAGE.md)

---

## 🤝 参与贡献

欢迎 PR！请看根目录 [CONTRIBUTING.md](../CONTRIBUTING.md)。请遵守 **no decorative code** 规则：每个模块都必须挂在真实执行链路上。

## 📄 许可证

[MIT](../LICENSE) ——个人与商业用途均免费。
