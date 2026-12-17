# 🧰 Dias 技术栈

> 🌐 [Tiếng Việt](../vi/TECH_STACK.md) · [English](../en/TECH_STACK.md) · **中文**

Dias 的全部技术，按组件划分。没有装饰性条目——每一项都在真实执行链路上。

<img alt="Area: reference" src="https://img.shields.io/badge/area-reference-0969da" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## <img src="../../assets/logo/diasi-icon.png" alt="Dias" width="28" /> 核心 —— `braining/core`（Rust）

| Crate | 版本 | 用途 |
|---|---|---|
| [tokio](https://tokio.rs) | 1.x（full） | 异步运行时——服务端、harness、渠道轮询 |
| [axum](https://github.com/tokio-rs/axum) | 0.8 | HTTP 服务端（`127.0.0.1`，端口 `DIAS_API_PORT`，默认 18080） |
| [tower](https://github.com/tower-rs/tower) / tower-http | 0.5 / 0.6 | 中间件：CORS、请求体限制 |
| [reqwest](https://github.com/seanmonstar/reqwest) | 0.12 | HTTP 客户端——**纯 Rust TLS**（`rustls-tls-native-roots`，无需 OpenSSL），支持系统代理 |
| [rusqlite](https://github.com/rusqlite/rusqlite) | 0.40（bundled） | SQLite 静态编译——零系统依赖 |
| [serde](https://serde.rs) / serde_json | 1.x | 全局序列化 |
| [rustls](https://github.com/rustls/rustls) | 0.23 | TLS（邮件连接器的 IMAP/SMTP、HTTPS） |
| [lettre](https://lettre.rs) | 0.11 | 邮件连接器：SMTP 发件（IMAP 收件由核心内的异步实现处理） |
| [keyring](https://github.com/hwchen/keyring) | 4.x | 系统钥匙串存密钥（第一层） |
| [aes-gcm](https://github.com/RustCrypto/AEADs) | 0.10 | AES-256-GCM 加密文件备选（第二层） |
| [hmac](https://github.com/RustCrypto/MACs) / sha2 | —— | Webhook 签名校验 |
| [thiserror](https://github.com/dtolnay/thiserror) | 2.x | 错误处理 |
| [async-trait](https://github.com/dtolnay/async-trait) | 0.1 | 异步 trait（连接器、渠道） |

> [!NOTE]
> **为什么用 Rust？** 单个静态二进制、无需安装运行时、内存安全的并发 Agent 循环、SQLite/TLS 零系统依赖——桌面端装完即用，零摩擦。同仓库还有 `braining/cli`（命令行入口）、`braining/agents`（CLI 智能体编排）与 `braining/video`（视频分析）。

---

## 🖥️ 桌面端 —— `dias-desktop/`

### 外壳（Rust，`src-tauri/`）

| Crate | 版本 | 用途 |
|---|---|---|
| [tauri](https://tauri.app) | 2.x | 原生窗口、托盘、自动更新 |
| tauri-plugin-updater | 2.x | 经 `latest.json` 的签名自动更新 |
| tauri-plugin-process / opener / log / deep-link | 2.x | 进程控制、打开链接、日志、深链 |

### 界面（TypeScript，`src/`）

| 包 | 版本 | 用途 |
|---|---|---|
| [react](https://react.dev) | 18.3 | UI 框架 |
| [TypeScript](https://www.typescriptlang.org) | 5.x | 类型安全 |
| [@tauri-apps/api](https://tauri.app) | 2.x | 前端 ↔ Rust 桥接 |
| [vite](https://vite.dev) | 5.x | 开发服务器与打包 |
| [tailwindcss](https://tailwindcss.com) | 3.x | 原子化样式（+ 自定义 CSS 变量） |
| [lucide-react](https://lucide.dev) | 0.400 | 图标（单色系） |
| [react-markdown](https://github.com/remarkjs/react-markdown) + remark-gfm | 10.x | 聊天 Markdown 渲染 |
| [mermaid](https://mermaid.js.org) | 12.x | 聊天内图表渲染 |

**设计语言：** Grok 式深色——背景 `#000000`、面板 `#0e0e0e`、浮层 `#1a1a1a`、文字 `#f5f5f5`；色彩只留给 Bot 头像、品牌 Logo 和 Diasi 猫头鹰吉祥物。界面语言包位于 `public/locales/`：8 种语言 × 1865 个键，嵌套 JSON。

---

## 📱 移动端 —— `dias-mobile/`

| 技术 | 用途 |
|---|---|
| PWA（根目录 `index.html` + `manifest.json` + `sw.js`） | 零构建的轻量移动界面：聊天、状态、日志 |
| [Kotlin](https://kotlinlang.org) 2.0（`android/`） | 原生安卓应用语言 |
| [Jetpack Compose](https://developer.android.com/jetpack/compose) | 声明式 UI |
| [Gradle](https://gradle.org) | 构建（`assembleDebug` → APK） |

---

## 🌉 个人号桥接 —— `channels/`（Node）

| 桥接 | 用途 |
|---|---|
| `zalo-node`（`zca-js`） | Zalo 个人号：扫码登录、@提及、撤回、群组 |
| `facebook-personal` | Facebook 个人号消息 |
| `whatsapp-node` | WhatsApp 消息 |

> [!TIP]
> 桥接以**随桌面安装包捆绑**形式分发，最终用户无需额外下载；从 GitHub release 自动下载仅保留为最后兜底。桥接通过本机回环地址与 Rust 核心通信，每次启动使用独立鉴权 Token。

---

## 🤖 LLM Provider

| Provider | 登录方式 |
|---|---|
| **OpenAI** | API Key |
| **Anthropic** | API Key / OAuth |
| **Google（Gemini）** | API Key / OAuth |
| **xAI** | API Key |
| **DeepSeek** | API Key |
| **Ollama** | 无（本地） |
| **Custom** | API Key + Base URL（OpenAI 兼容） |

> [!NOTE]
> 可用模型以各供应商的实时列表为准（Dias 会动态发现模型），本文不锁定具体型号清单。

---

## 🔌 连接器（18 个）

| ID | 服务 | 登录方式 |
|---|---|---|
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
|---|---|---|---|
| **Telegram** | ✅ | ✅ 轮询 | 表情回应、媒体、贴纸 |
| **Discord** | ✅ | ✅ 轮询 | 需开启 Message Content Intent |
| **Messenger** | ✅ | ✅ Webhook | 内置 Facebook OAuth 登录 |
| **Slack** | ✅ | ⚠️ 受限 | `chat.postMessage` |
| **WhatsApp** | ✅ | ✅ Webhook | Cloud API |
| **Zalo OA** | ✅ | ✅ Webhook | 官方账号 API |
| **LINE** | ✅ | ✅ Webhook | 签名校验 |
| **飞书** | ✅ | —— | 仅发送 |
| **Zalo 个人号** | ✅ | ✅ 桥接 | 扫码登录、@提及、撤回、群组 |

渠道操作同时也是 **Bot 工具**（`telegram_send`、`discord_send`……），Bot 可跨平台自主行动。

---

## 🛠️ DevOps

| 工具 | 用途 |
|---|---|
| GitHub Actions | CI（`ci.yml`）、桌面构建（`desktop.yml`）、安卓（`mobile.yml`）、Zalo 桥接（`zalo-bridge.yml`） |
| `devbox.json` | 可复现的开发环境（Node 22、Rust） |
| `cargo test -p dias-core` | Rust 核心测试套件 |
| `npm test` + `npm run typecheck` | 桌面端测试与 TypeScript 检查（在 `dias-desktop/` 中运行） |

---

<p align="center"><sub>📚 <a href="README.md">中文主页</a> · <a href="../README.md">文档索引</a> · <a href="../../README.md">Dias README</a></sub></p>
