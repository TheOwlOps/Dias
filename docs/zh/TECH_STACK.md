# 🧰 Boom 技术栈（简体中文）

> 🌐 [Tiếng Việt](../vi/TECH_STACK.md) · [English](../en/TECH_STACK.md) · **中文**

Boom 的全部技术，按组件划分。没有装饰性条目——每一项都在真实执行链路上。

---

## 🦉 核心 —— `crates/boom-core`（Rust 1.85）

| Crate | 版本 | 用途 |
|-------|---------|---------|
| [tokio](https://tokio.rs) | 1.x（full） | 异步运行时——服务端、harness、渠道轮询 |
| [axum](https://github.com/tokio-rs/axum) | 0.8 | HTTP 服务端（`127.0.0.1:18080`） |
| [tower](https://github.com/tower-rs/tower) / tower-http | 0.5 / 0.6 | 中间件：CORS、请求体限制 |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12 | HTTP 客户端——**纯 Rust TLS**（`rustls-tls-native-roots`，无需 OpenSSL），支持 `HTTP(S)_PROXY` |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.40（bundled） | SQLite 静态编译——零系统依赖 |
| [serde](https://serde.rs) / serde_json | 1.x | 全局序列化 |
| [rustls](https://github.com/rustls/rustls) | 0.23 | TLS（邮件连接器的 IMAP/SMTP、HTTPS） |
| [async-imap](https://github.com/djc/async-imap) / [lettre](https://lettre.rs) | —— | 邮件连接器：IMAP 收件 + SMTP 发件 |
| [keyring](https://github.com/hwchen/keyring) | 4.x | 系统钥匙串存密钥（第一层） |
| [aes-gcm](https://github.com/RustCrypto/AEADs) | —— | AES-256-GCM 加密文件备选（第二层） |
| [hmac](https://github.com/RustCrypto/MACs) / sha2 | —— | Webhook 签名校验 |
| [thiserror](https://github.com/dtolnay/thiserror) | 2.x | 错误处理 |
| [async-trait](https://github.com/dtolnay/async-trait) | 0.1 | 异步 trait（连接器、渠道） |

**为什么用 Rust？** 单个静态二进制、无需安装运行时、内存安全的并发 Agent 循环、SQLite/TLS 零系统依赖——桌面端装完即用，零摩擦。

---

## 🖥️ 桌面端 —— `desktop`

### 外壳（Rust）

| Crate | 版本 | 用途 |
|-------|---------|---------|
| [tauri](https://tauri.app) | 2.12 | 原生窗口、托盘、自动更新 |
| tauri-plugin-updater | 2.x | 经 `latest.json` 的签名自动更新 |
| tauri-plugin-process / opener / log | 2.x | 进程控制、打开链接、日志 |

### 界面（TypeScript）

| 包 | 版本 | 用途 |
|---------|---------|---------|
| [react](https://react.dev) | 18.3 | UI 框架 |
| [TypeScript](https://www.typescriptlang.org) | 5.x | 类型安全 |
| [@tauri-apps/api](https://tauri.app) | 2.12 | 前端 ↔ Rust 桥接 |
| [vite](https://vite.dev) | 5.x | 开发服务器与打包 |
| [tailwindcss](https://tailwindcss.com) | 3.x | 原子化样式（+ 自定义 CSS 变量） |
| [lucide-react](https://lucide.dev) | 0.400 | 图标（单色系） |
| [react-markdown](https://github.com/remarkjs/react-markdown) + remark-gfm | 10.x | 聊天 Markdown 渲染 |
| [@xyflow/react](https://reactflow.dev) | 12.x | DAG 工作流可视化 |

**设计语言：** 单色（深色 `#1a1a1a`），iMessage 风格聊天，色彩只留给 Bot 头像、品牌 Logo 和 Boomi 猫头鹰吉祥物。

---

## 📱 移动端 —— `boom-mobile/android`（Kotlin）

| 技术 | 用途 |
|------------|---------|
| [Kotlin](https://kotlinlang.org) 2.0 | 语言 |
| [Jetpack Compose](https://developer.android.com/jetpack/compose) | 声明式 UI |
| [Gradle](https://gradle.org) | 构建（`assembleDebug` → APK） |

原生安卓界面；后端集成在后续里程碑。

---

## 🌉 Zalo 个人号桥接 —— `channels/zalo-node`（Node）

| 包 | 版本 | 用途 |
|---------|---------|---------|
| `zca-js` | ^2.0.0 | Zalo 个人号非官方 API |
| `qrcode` / `pngjs` / `jsqr` | —— | 扫码登录 + QR 查询 |
| Node SEA | —— | 各系统独立二进制（单文件可执行） |

以**随桌面安装包捆绑**形式分发（Tauri `externalBin`，位于应用可执行文件旁——Facebook 个人号桥接同理），最终用户无需额外下载。原先从 GitHub `zalo-node-bridge-v1` release 自动下载的路径仅保留为最后兜底（启动顺序：捆绑版 → 先前已下载版 → 开发用 `node server.js` → 重新下载）。通过 `127.0.0.1:17890` 与 Rust 核心通信（每次启动独立鉴权 Token）。

---

## 🤖 LLM Provider（7 个）

| Provider | 模型（2026-10） | 登录方式 |
|----------|-------------------|----------|
| **OpenAI** | `gpt-5.5`、`gpt-5.4`、`gpt-5.5-mini`、`gpt-4o`、`gpt-4o-mini` | API Key |
| **Anthropic** | `claude-opus-5-5`、`claude-sonnet-5-5`、`claude-haiku-5-5`、`claude-fable-5-1` | API Key |
| **Google** | `gemini-3.1-pro`、`gemini-3.8-flash`、`gemini-3.6-flash`、`gemini-2.5-flash` | API Key |
| **xAI** | `grok-4.7`、`grok-4.5`、`grok-4.3`、`grok-4.20`、`grok-build-0.1` | API Key |
| **DeepSeek** | `deepseek-chat`、`deepseek-reasoner` | API Key |
| **Ollama** | `llama3.3`、`qwen3`、`mistral-small3.1`、`gemma3`… | 无（本地） |
| **Custom** | 任意 | API Key + Base URL（OpenAI 兼容） |

---

## 🔌 连接器（18 个）

| ID | 服务 | 登录方式 |
|----|---------|----------|
| `gmail` | Gmail | OAuth2（一键） |
| `gcalendar` | Google 日历 | OAuth2（一键） |
| `gdrive` | Google 云盘 | OAuth2（一键） |
| `health` | Google Fit | OAuth2（一键） |
| `email` | 任意 IMAP/SMTP 邮箱 | 邮箱 + 密码 / 应用专用密码 |
| `github` | GitHub | OAuth2 / PAT |
| `spotify` | Spotify | OAuth2 |
| `social` | 社交 API | API Key |
| `places` | 地点搜索 | API Key |
| `flightaware` | FlightAware | API Key |
| `duffel` | Duffel（机票） | API Key |
| `ticketmaster` | Ticketmaster | API Key |
| `canva` | Canva | OAuth2 |
| `finances` | Plaid（银行账户） | OAuth2 |
| `meta_ads` | Meta 广告 | OAuth2 |
| `shopify` | Shopify | OAuth2 |
| `stripe` | Stripe | API Key |
| `tailscale` | Tailscale | API Key |

Google 系连接器支持**一键登录**（内置共享 OAuth 客户端，也可用自己的）。

---

## 📡 渠道（8 个 + 桥接）

| 渠道 | 发送 | 接收 | 备注 |
|---------|-----|------|---------|
| **Telegram** | ✅ | ✅ 轮询 | 表情回应、媒体、贴纸 |
| **Discord** | ✅ | ✅ 轮询 | 需开启 Message Content Intent |
| **Messenger** | ✅ | ✅ Webhook | 内置 Facebook OAuth 登录 |
| **Slack** | ✅ | ⚠️ 诚实的 501 | `chat.postMessage` |
| **WhatsApp** | ✅ | ✅ Webhook | Cloud API |
| **Zalo OA** | ✅ | ✅ Webhook | 官方账号 API |
| **LINE** | ✅ | ✅ Webhook | 签名校验 |
| **飞书** | ✅ | —— | 仅发送 |
| **Zalo 个人号** | ✅ | ✅ 桥接 | 扫码登录、@提及、撤回、群组 |

渠道操作同时也是 **Bot 工具**（`telegram_send`、`discord_send`……），Bot 可跨平台自主行动。

---

## 🛠️ DevOps

| 工具 | 用途 |
|------|---------|
| GitHub Actions | CI（`ci.yml`）、桌面构建（`desktop.yml`）、安卓（`mobile.yml`）、Zalo 桥接（`zalo-bridge.yml`） |
| `devbox.json` | 可复现的开发环境（Node 22、Rust） |
| `cargo test` | 760+ Rust 单元测试 |
| `tsc --noEmit` | 桌面 UI 的 TypeScript 检查 |
