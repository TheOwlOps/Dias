# 🏗️ Boom 架构（简体中文）

> 🌐 [Tiếng Việt](../vi/ARCHITECTURE.md) · [English](../en/ARCHITECTURE.md) · **中文**

Boom 是如何组装起来的——从仓库结构到一次完整的聊天。

---

## 📁 仓库结构

```
Boom/
├── apps/
│   ├── boom-desktop/              # Tauri 2 + React 18 + TypeScript
│   │   ├── src/              # React 界面（聊天、侧栏、设置、面板）
│   │   ├── src-tauri/        # Rust 外壳：窗口、更新器、后端启动
│   │   └── public/           # Boomi 吉祥物视频、音效、图标
│   └── mobile/
│       └── android/          # Kotlin + Jetpack Compose（原生安卓）
├── crates/
│   └── boom-core/            # 🦉 大脑——纯 Rust，进程内运行
│       └── src/
│           ├── harness/      # ReAct 循环、DAG 调度器、MASS 群体
│           ├── providers/    # LLM 客户端（OpenAI、Anthropic、Gemini…）
│           ├── connectors/   # 18 个服务集成
│           ├── tools/        # 100+ 内置工具
│           ├── server/       # Axum HTTP API（:18080）+ 渠道
│           ├── storage/      # SQLite 持久化（Bot、记忆、会话）
│           ├── proxy/        # 日志 / 重试 / 限流包装器
│           └── wiring.rs     # 依赖注入：组装 harness
├── channels/
│   └── zalo-personal/        # Python 桥接（自动下载二进制）
├── skills/                   # Agent 技能（markdown playbook）
└── docs/                     # ← 你在这里（vi / en / zh）
```

---

## 🧱 四层结构

```mermaid
flowchart TB
    subgraph L1["第 1 层——渠道"]
        TG[Telegram] DC[Discord] SL[Slack]
        MS[Messenger] WA[WhatsApp] ZO[Zalo OA]
        LI[LINE] FE[飞书] ZP[Zalo 个人号<br/>经由桥接]
    end
    subgraph L2["第 2 层——服务端（Axum :18080）"]
        API[REST API<br/>/api/chat · /api/bots · /api/connectors…]
        AUTH[按设备 Token 鉴权<br/>CORS 白名单]
    end
    subgraph L3["第 3 层——大脑"]
        R[ReAct 循环]
        D[DAG 调度器]
        M[MASS 群体]
        R --- D --- M
    end
    subgraph L4["第 4 层——工具与连接器"]
        T[100+ 工具<br/>shell · web · 文件 · git…]
        C[18 个连接器<br/>Gmail · GitHub · Stripe…]
    end
    L1 --> L2 --> L3 --> L4
    L4 --> LLM[LLM Provider<br/>OpenAI · Anthropic · Gemini · Grok · DeepSeek · Ollama]
```

### 第 1 层——渠道（`server/channels/`）
在 `ChannelAdapter` trait 之上实现真实 API：
- **Telegram** —— `getMe` 校验、`sendMessage` 发送、`getUpdates` 轮询
- **Discord** —— 校验/发送/轮询（需开启 Message Content Intent）
- **Messenger** —— Graph API + 内置 Facebook OAuth 登录
- **Slack / WhatsApp / LINE / Zalo OA** —— 真实校验与发送；Webhook 接收消息
- **Zalo 个人号** —— 独立 Python 桥接（`channels/zalo-personal/`），扫码登录、自启动、PyInstaller 二进制自动下载（~16–37 MB）

渠道 Token 存于 `$BOOM_HOME/channels/<id>.json`（0600 权限）。

### 第 2 层——服务端（`server/`）
[Axum](https://github.com/tokio-rs/axum) HTTP API，监听 `127.0.0.1:18080`：
- `POST /api/chat` —— 一轮对话（JSON 或 SSE 流）
- `GET/POST /api/bots` —— Bot 的增删改查
- `POST /api/bot-groups/*` —— 多 Agent 群组
- `GET/POST /api/connectors/*` —— OAuth 流程与 Token 管理
- `POST /api/tools/run` —— 直接执行工具
- 鉴权：按设备 256-bit Token（`$BOOM_HOME/.api_token`，0600）；`/api/health` 保持公开以便外壳检测后端。

### 第 3 层——大脑（`harness/`）
一条执行链路，三种策略（启发式自动路由）：

| 策略 | 模块 | 工作方式 |
|----------|--------|-----------|
| **ReAct** | `harness/react.rs` | 思考 → 行动 → 观察循环，最多 N 轮 |
| **DAG** | `harness/dag.rs` | 规划器把目标拆成任务节点，按依赖并行执行 |
| **MASS** | `harness/mass.rs` | PLANNER / CODER / REVIEWER / CRITIC / LEARNER 并行工作，标注合并 |

### 第 4 层——工具与连接器
- **100+ 工具**（`tools/`）：shell、文件、网页搜索/抓取、git、代码编辑、HTTP（带 SSRF 防护）、cron、TTS……
- **18 个连接器**（`connectors/`）：登录后各自开放工具（如 `gmail_send`、`github_create_issue`）。Token 加密：优先系统钥匙串，备选 AES-256-GCM 文件。

---

## 💬 一轮聊天的完整旅程

```mermaid
sequenceDiagram
    participant UI as 桌面端 / 渠道
    participant S as Axum 服务端
    participant H as WiredHarness
    participant R as ReActLoop
    participant P as LLM Provider
    participant T as 工具

    UI->>S: POST /api/chat {prompt, bot_id}
    S->>H: run_turn(req)
    H->>R: loop(prompt, tools, memory)
    loop 最多 N 轮
        R->>P: chat(messages, tools)
        P-->>R: tool_calls / reply
        R->>T: execute(tool_calls)
        T-->>R: observations
    end
    R-->>H: TurnResult {reply}
    H->>S: 持久化消息
    S-->>UI: {reply} 或 SSE 流
```

1. **入口** —— UI 或渠道适配器调用 `/api/chat`（或 SSE 版本）。
2. **组装上下文** —— Bot 的系统提示词 + 独立记忆 + 当前会话历史。
3. **循环** —— ReAct 迭代：LLM 提议工具调用 → 工具执行（经过审批策略）→ 观察结果回灌。
4. **持久化** —— 用户与助手消息存入 SQLite（`sessions` / `messages` 表），按 Bot 隔离。
5. **返回** —— 最终回复以 JSON 或 SSE 流返回。

---

## 🗄️ 存储（`storage/`）

SQLite（`$BOOM_HOME/boom.db`），所有密钥文件 0600：

| 表 | 用途 |
|-------|-------------|
| `bots` | Bot 定义（名称、头像、系统提示词、`active`） |
| `bot_memories` | 每个 Bot 的独立记忆（`WHERE bot_id = ?`） |
| `sessions` / `messages` | 按会话的聊天历史 |
| `bot_groups` | 多 Agent 群组定义 |
| `cron_jobs` | 定时任务 |

---

## 🔐 安全模型

- **按设备 API Token** —— 所有 `/api/*` 需 `Authorization: Bearer`（桌面外壳经可信来源绕过）
- **CORS 白名单** —— 仅 `tauri://`、`https://tauri.localhost`、`http://localhost:*`
- **密钥** —— 系统钥匙串 → AES-256-GCM 文件；不打日志、不经 API 返回
- **SSRF 防护** —— 拦截内网地址，固定解析 IP（防 DNS-rebinding）
- **工具审批** —— 危险工具走审批门，而非黑名单

---

## 📦 构建与发布

| 产物 | 构建方 | 输出 |
|----------|-----------|--------|
| 桌面端 | `.github/workflows/desktop.yml`（Tauri） | `.msi` / `.dmg` / `.AppImage` + 更新签名 |
| 安卓 | `.github/workflows/mobile.yml`（Gradle） | `boom-android-debug.apk` |
| Zalo 桥接 | `.github/workflows/zalo-bridge.yml`（PyInstaller） | 各系统二进制，发布于 `zalo-bridge-v1` |

自动更新：Tauri updater，经签名的 `latest.json`。
