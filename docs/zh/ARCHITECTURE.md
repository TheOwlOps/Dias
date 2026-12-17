# 🏗️ Dias 架构

> 🌐 [Tiếng Việt](../vi/ARCHITECTURE.md) · [English](../en/ARCHITECTURE.md) · **中文**

Dias 是如何组装起来的——从仓库结构到一轮完整的聊天。

<img alt="Area: core" src="https://img.shields.io/badge/area-core-orange" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 📁 仓库结构

```text
Dias/
├── apps/
│   ├── desktop/                   # Tauri 2 + React + TypeScript 桌面应用
│   │   ├── src/                       # React 界面（聊天、侧栏、设置、面板）
│   │   ├── src-tauri/                 # Rust 外壳：窗口、托盘、更新器
│   │   └── public/                    # 语言包、Diasi 吉祥物视频、音效、图标
│   ├── installer/                 # Windows (Tauri + NSIS)
│   └── mobile/                     # 移动端：根目录 PWA + android/ Kotlin 应用
│       └── android/                   # Kotlin + Jetpack Compose（原生安卓）
├── braining/
│   ├── core/                      # 核心——纯 Rust，进程内运行
│   │   └── src/
│   │       ├── harness/           # ReAct 循环、子代理、循环防护
│   │       ├── providers/         # LLM 客户端（OpenAI、Anthropic、Gemini…）
│   │       ├── connectors/        # 18 个服务集成
│   │       ├── tools/             # 150 个内置工具（注册表在 tools/mod.rs）
│   │       ├── server/            # Axum HTTP API + 渠道
│   │       ├── storage/           # SQLite 持久化（Bot、记忆、会话）
│   │       ├── groups/            # 群组、机器人私信、Primary Bot 映射
│   │       ├── security/          # 秘密防护罩
│   │       ├── ssh/               # 进程内 SSH 客户端与主机簿
│   │       └── proxy/             # 日志 / 重试 / 限流包装器
│   ├── cli/                       # 命令行入口
│   ├── agents/                    # CLI 智能体编排
│   └── video/                     # 视频分析
├── channels/                      # 独立桥接（Node）
│   ├── facebook-personal/         # Facebook 个人号桥接
│   ├── whatsapp-node/             # WhatsApp 桥接
│   └── zalo-node/                 # Zalo 个人号桥接
├── plugins/dias-mcp/              # MCP 插件
├── skills/                        # 61 个技能（SKILL.md playbook）
├── assets/logo/                   # 品牌素材
├── evals/                         # 能力评测
├── deploy/                        # 部署脚本
└── docs/                          # ← 你在这里（vi / en / zh）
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
    subgraph L2["第 2 层——服务端（Axum）"]
        API[REST API<br/>/api/chat · /api/bots · /api/connectors…]
        AUTH[Bearer Token 鉴权<br/>CORS 白名单]
    end
    subgraph L3["第 3 层——核心引擎"]
        R[ReAct 循环]
        SA[子代理]
        LG[循环防护]
        R --- SA --- LG
    end
    subgraph L4["第 4 层——工具与连接器"]
        T[150 个工具<br/>shell · web · 文件 · git…]
        C[18 个连接器<br/>Gmail · GitHub · Stripe…]
    end
    L1 --> L2 --> L3 --> L4
    L4 --> LLM[LLM Provider<br/>OpenAI · Anthropic · Gemini · xAI · DeepSeek · Ollama]
```

### 第 1 层——渠道（`server/channels/` + `channels/`）

在 `ChannelAdapter` trait 之上实现真实 API：

- **Telegram** —— `getMe` 校验、`sendMessage` 发送、`getUpdates` 轮询
- **Discord** —— 校验/发送/轮询（需开启 Message Content Intent）
- **Messenger** —— Graph API + 内置 Facebook OAuth 登录
- **Slack / WhatsApp / LINE / Zalo OA / 飞书** —— 真实校验与发送；入站消息走 Webhook 或长连接
- **个人号桥接** —— `channels/` 下的独立 Node 桥接（`facebook-personal`、`whatsapp-node`、`zalo-node`），随桌面应用分发，扫码登录

渠道 Token 存于 `$DIAS_HOME/channels/<id>.json`（0600 权限）。

### 第 2 层——服务端（`server/`）

[Axum](https://github.com/tokio-rs/axum) HTTP API，监听 `127.0.0.1`，端口由环境变量 `DIAS_API_PORT` 决定（默认 `18080`）：

- `POST /api/chat` —— 一轮对话（JSON 或 SSE 流）
- `GET/POST /api/bots` —— Bot 的增删改查
- `POST /api/bot-groups/*` —— 多机器人群组
- `GET/POST /api/connectors/*` —— OAuth 流程与 Token 管理
- `POST /api/tools/run` —— 直接执行工具

> [!IMPORTANT]
> 鉴权：所有 `/api/*` 都需要 `Authorization: Bearer <token>`，Token 位于 `$DIAS_HOME/.api_token`（0600）。`/api/health` 保持公开，以便桌面外壳检测核心是否就绪。

### 第 3 层——核心引擎（`harness/`）

所有回合都走同一条 agent 执行链路：ReAct 思考 → 行动 → 观察循环，按回合挑选工具，配合历史摘要与供应商侧缓存保持长会话的成本可控。链路之上还有：

- **子代理**（`harness/subagent.rs`）—— 主机器人可派生子任务并行处理，结果汇总回主线
- **循环防护**（`harness/loop_guard.rs`）—— 基于进展信号检测重复打转，避免无意义地消耗回合
- **群组协作**（`groups/`）—— 多机器人群聊、机器人之间的私信，以及 Primary Bot 的分派映射

### 第 4 层——工具与连接器

- **150 个工具**（`tools/`，注册表在 `tools/mod.rs`）：shell、文件、网页搜索/抓取/爬取、git、浏览器自动化、记忆、规划、语音、图像与文档处理……
- **18 个连接器**（`connectors/`）：登录后各自开放工具（如 `gmail_send`、`github_create_issue`）。Token 加密存储：优先系统钥匙串，备选 AES-256-GCM 文件。

---

## 💬 一轮聊天的完整旅程

```mermaid
sequenceDiagram
    participant UI as 桌面端 / 渠道
    participant S as Axum 服务端
    participant H as Harness
    participant R as ReAct 循环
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
2. **组装上下文** —— Bot 的系统提示词 + 按机器人隔离的记忆 + 当前会话历史。
3. **循环** —— ReAct 迭代：LLM 提议工具调用 → 工具执行（动作被分类并写入审计记录）→ 观察结果回灌。
4. **持久化** —— 用户与助手消息存入 SQLite（`sessions` / `messages` 表），按 Bot 隔离。
5. **返回** —— 最终回复以 JSON 或 SSE 流返回。

---

## 🗄️ 存储（`storage/`）

SQLite（`$DIAS_HOME/dias.db`，未设置 `DIAS_HOME` 时为 `~/.dias/dias.db`），所有密钥文件 0600：

| 表 | 用途 |
|---|---|
| `bots` | Bot 定义（名称、头像、系统提示词） |
| `bot_memories` | 每个 Bot 的独立记忆（按 `bot_id` 划分） |
| `sessions` / `messages` | 按会话的聊天历史（另有 `messages_fts` 全文索引支撑会话搜索） |
| `bot_groups` / `bot_group_messages` | 多机器人群组定义与群消息 |
| `bot_dms` | 机器人之间的私信 |
| `providers` | 供应商配置（JSON） |
| `kv` | 通用键值存储 |

---

## 🔐 安全模型

- **本地 API Token** —— 所有 `/api/*` 需 `Authorization: Bearer`（Token 在 `$DIAS_HOME/.api_token`，0600）；API 只绑定 `127.0.0.1`，不对外暴露
- **CORS 白名单** —— 仅 `tauri://`、`https://tauri.localhost`、`http://localhost:*`
- **密钥** —— 系统钥匙串 → AES-256-GCM 文件；不打日志、不经 API 返回
- **秘密防护罩**（`security/secret_shield.rs`）—— 凭据与密钥不出现在模型输出中
- **SSRF 防护** —— 拦截内网地址，固定解析 IP（防 DNS-rebinding）
- **动作分类与审计** —— 每个动作都被分类并写入审计记录；只有涉及付款的动作才会停下来等你批准，其余自动运行

---

## 📦 构建与发布

| 产物 | 构建方 | 输出 |
|---|---|---|
| 桌面端 | `.github/workflows/desktop.yml`（Tauri） | `.msi` / `.dmg` / `.AppImage` + 更新签名 |
| 安卓 | `.github/workflows/mobile.yml`（Gradle） | APK |
| Zalo 桥接 | `.github/workflows/zalo-bridge.yml`（Node SEA） | 各系统二进制 |

自动更新：Tauri updater，经签名的 `latest.json`。最新发行版为 **v0.4.2**。

---


<p align="center"><sub>📚 <a href="README.md">中文主页</a> · <a href="../README.md">文档索引</a> · <a href="../../README.md">Dias README</a></sub></p>
