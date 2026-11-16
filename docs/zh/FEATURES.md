# ✨ Boom 功能

> 🌐 [Tiếng Việt](../vi/FEATURES.md) · [English](../en/FEATURES.md) · **中文**

Boom 的全部能力，按领域整理——从单个机器人到整支团队协作。

<img alt="Area: desktop" src="https://img.shields.io/badge/area-desktop-24c8db" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 🧠 核心引擎

所有回合都走同一条 agent 执行链路：ReAct 思考 → 行动 → 观察循环，按回合为模型挑选工具，配合历史摘要与供应商侧缓存，让长会话保持快速且经济。链路之上还有：

- **子代理** —— 主机器人可把子任务派给子代理并行处理，再汇总结果
- **循环防护** —— 基于进展信号与错误类型检测重复打转，自适应回合预算，避免空转烧钱
- **上下文管理** —— 历史摘要、Token 记账、轨迹日志、自愈重试

---

## 🤖 Bot——你的 AI 队友

- **自由创建 Bot**，每个有名字、自动分配的头像外观、描述与系统提示词
- **每台电脑归一个机器人** —— 持久工作区、独立的浏览器配置、文件与 shell
- **记忆隔离** —— 每个 Bot 独立记忆；Bot A 永远看不到 Bot B 的私有聊天，历史搜索同样按机器人与场景划分范围
- **内联管理** —— 在侧栏直接创建/重命名/删除；在右侧 Bot 面板编辑详情
- **1:1 会话** —— 与每个 Bot 的私聊线程，保留完整历史
- **Primary Bot** —— 你可以指定一个机器人担任全队的 Primary：它通过私信把工作分派给合适的队友，并汇总结果

### 👥 Bot 群组（多机器人）

- 每组 2–6 个 Bot，设一个 **👑 Chief-of-Staff** 负责分派与汇总
- **[HANDOFF:@name]** 标签让 Bot 相互交接任务
- **机器人私信** —— 机器人之间可一对一发消息协作（带每日上限与秘密防护）
- **共享工作区**（`$BOOM_HOME/workspace/`），`shared_write` / `shared_read` 工具（10 MiB 上限）
- 群聊 UI，消息标注发言 Bot

---

## 🔌 连接器——18 个服务

**Google 一键登录**（Gmail、日历、云盘、Fit）经内置共享 OAuth 客户端——零配置。也可用自己的客户端。

**密码登录**任意邮箱（IMAP/SMTP，`email` 连接器）——Gmail 需用应用专用密码。

| 分类 | 连接器 |
|---|---|
| 📧 通信 | Gmail、Email（IMAP/SMTP） |
| 📅 效率 | Google 日历、Google 云盘、GitHub、Canva |
| 💳 电商 | Stripe、Shopify、Meta Ads |
| 🏦 金融 | Plaid（银行账户） |
| 🎵 媒体 | Spotify |
| ✈️ 出行 | Duffel、FlightAware、Ticketmaster |
| 📍 数据 | Places、Social |
| 🏋️ 健康 | Google Fit |
| 🔒 网络 | Tailscale |

Token：系统钥匙串 → AES-256-GCM 加密文件。不打日志、不经 API 暴露。

---

## 📡 渠道——8 个平台 + 个人号桥接

| 渠道 | 发送 | 接收 | 备注 |
|---|---|---|---|
| Telegram | ✅ | ✅ 轮询 | 表情回应、媒体、贴纸 |
| Discord | ✅ | ✅ 轮询 | 需开启 Message Content Intent |
| Messenger | ✅ | ✅ Webhook | 内置 Facebook OAuth 登录 |
| Slack | ✅ | ⚠️ 受限 | `chat.postMessage` |
| WhatsApp | ✅ | ✅ Webhook | Cloud API |
| Zalo OA | ✅ | ✅ Webhook | 官方账号 API |
| LINE | ✅ | ✅ Webhook | 签名校验 |
| 飞书 | ✅ | —— | 仅发送 |
| Zalo 个人号 | ✅ | ✅ 桥接 | 扫码登录、@提及、撤回、群组 |

> [!NOTE]
> `channels/` 下还有 Facebook 个人号与 WhatsApp 的独立 Node 桥接，随桌面应用分发。渠道操作同时也是 **Bot 工具**（`telegram_send`、`discord_send`……），Bot 可跨平台自主行动。

---

## 🛠️ 工具——150 个内置

| 家族 | 示例 |
|---|---|
| 💻 Shell | `shell_run`（目录隔离、危险命令拦截） |
| 📁 文件 | 读/写/改/追加，安全路径解析 |
| 🌐 网页 | `web_search`、网页抓取与爬取（SSRF 防护） |
| 📦 Git | status/diff/commit/push |
| ⏰ 例行任务 | 定时与事件触发，结果可发送到指定渠道 |
| 🎙️ 语音 | 本地语音转写（whisper.cpp）+ TTS |
| 🖼️ 媒体 | 图像生成、OCR、视频分析 |
| 📊 文档 | XLSX（公式/图表）、PPTX、PDF 生成 |
| 🔑 SSH | 进程内 SSH 客户端——按机器人启用主机，连接分阶段诊断 |

未连接的连接器其工具会明确拒绝运行——绝不虚报成功。

---

## ⏰ 例行任务、主动性与目标

- **例行任务（Routines）** —— 按计划（cron）或事件触发：频道消息、webhook、文件/网页变化
- **主动性建议** —— 机器人发现未完成工作时给出可选建议卡，由你决定是否执行
- **Goal Runner** —— 可选开启的自主运行：机器人一步步朝着目标推进，每个已完成步骤都必须有证据；遇到需要真人处理的关卡会停下等你

---

## 🔌 Marketplace 与技能

- **Marketplace** —— 从应用内目录安装社区机器人、技能与 MCP 服务器，条目带哈希固定，安装前可审查
- **技能** —— 仓库内置 61 个 `SKILL.md` 技能包；也可从链接安装自定义技能，默认关闭、由你启用

---

## 🔔 通知与音效

- **任务完成通知** —— Bot 做完事弹出桌面通知
- **提示音效** —— App 内置的提示音（`public/sounds/`）
- 开关都在 **Settings → Notifications**

---

## 🎨 桌面体验

- **Grok 式深色主题** —— 背景 `#000000`、面板 `#0e0e0e`、浮层 `#1a1a1a`、文字 `#f5f5f5`，色彩只留给 Bot 头像与品牌元素
- **聊天界面** —— Bot 在左、你在右，悬停显示时间；思考过程收敛为一行状态提示，答案完整呈现
- **模型 pill** —— 位于聊天顶栏右侧（供应商图标 + 模型名），点击即可在已配置的模型间切换
- **Composer** —— 只保留 **+** 按钮：添加文件/文件夹、选择模型与思考强度
- **Bot 面板** —— 内联编辑系统提示词、查看活动、管理 Primary 位置
- **Boomi 吉祥物** —— 毛茸茸的猫头鹰机器人，有 idle/thinking/happy/talking/waving/sleeping 视频
- **多语言界面** —— 8 种语言 × 1865 个键，嵌套 JSON 语言包
- **自动更新** —— Tauri 签名更新器，后台检查

---

## 🛡️ 安全

- 本地 API Token 保护所有 `/api/*`（health 等公开端点除外），API 只绑定 `127.0.0.1`
- CORS 白名单（仅 Tauri + localhost）
- Webhook HMAC 签名校验（Meta、LINE、Zalo）
- OAuth `state`（CSPRNG、一次性、限时过期）
- 密钥存系统钥匙串 / AES-256-GCM，文件 0600
- SSRF 防护、防 DNS-rebinding
- **秘密防护罩** —— 凭据不出现在模型输出中
- **动作分类与审计** —— 每个动作都被分类并写入审计记录；只有付款才需要你批准，其余自动运行

---

<p align="center"><sub>📚 <a href="README.md">中文主页</a> · <a href="../README.md">文档索引</a> · <a href="../../README.md">Boom README</a></sub></p>
