# ✨ Boom 功能（简体中文）

> 🌐 [Tiếng Việt](../vi/FEATURES.md) · [English](../en/FEATURES.md) · **中文**

Boom 的全部能力，按领域整理。

---

## 🧠 大脑——三种策略，一条链路

| 策略 | 触发时机 | 工作方式 |
|----------|--------------|----------|
| **⚡ ReAct** | 默认——日常聊天 | 思考 → 行动 → 观察循环，可调用工具 |
| **🕸️ DAG** | 多步骤目标 | 规划器拆成任务节点，按依赖并行执行 |
| **👥 MASS** | 难题 | 专家 Agent（规划/编码/评审/批判/学习）并行工作后汇总 |

策略路由基于启发式规则——不需要额外一次 LLM 调用。

**另内置：** 上下文压缩、Token 记账、轨迹日志、自愈重试。

---

## 🤖 Bot——你的 AI 队友

- **无限创建 Bot**，每个有名字、头像（8 种按哈希确定的 blob 变体）、描述、系统提示词
- **记忆隔离** —— 每个 Bot 独立 SQLite 记忆；Bot A 永远看不到 Bot B 的聊天
- **内联管理** —— 在侧栏直接创建/重命名/删除（VS Code 风格）；在右侧面板编辑详情
- **1:1 会话** —— `botmsg_<bot_id>` 线程，完整历史
- **像人一样说话** —— 温暖自然的语气，不机械

### 👥 Bot 群组（多 Agent）
- 每组 2–6 个 Bot，设一个 **👑 Chief-of-Staff** 负责分派
- **[HANDOFF:@name]** 标签让 Bot 相互交接任务（1 层深度）
- **共享工作区**（`$BOOM_HOME/workspace/`），`shared_write` / `shared_read` 工具（10 MiB 上限）
- 群聊 UI，消息标注发言 Bot

---

## 🔌 连接器——18 个服务

**Google 一键登录**（Gmail、日历、云盘、Fit）经内置共享 OAuth 客户端——零配置。也可用自己的客户端。

**密码登录**任意邮箱（IMAP/SMTP，`email` 连接器）——Gmail 需用应用专用密码。

| 分类 | 连接器 |
|----------|-----------|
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

## 📡 渠道——8 个平台 + Zalo 个人号

| 渠道 | 发送 | 接收 | 备注 |
|---------|-----|------|---------|
| Telegram | ✅ | ✅ 轮询 | 表情回应、媒体、贴纸 |
| Discord | ✅ | ✅ 轮询 | 需开启 Message Content Intent |
| Messenger | ✅ | ✅ Webhook | 内置 Facebook OAuth 登录 |
| Slack | ✅ | ⚠️ 诚实的 501 | `chat.postMessage` |
| WhatsApp | ✅ | ✅ Webhook | Cloud API |
| Zalo OA | ✅ | ✅ Webhook | 官方账号 API |
| LINE | ✅ | ✅ Webhook | 签名校验 |
| 飞书 | ✅ | —— | 仅发送 |
| Zalo 个人号 | ✅ | ✅ 桥接 | 扫码登录、@提及、撤回、群组 |

渠道操作同时也是 **Bot 工具**（`telegram_send`、`discord_send`……），Bot 可跨平台自主行动。

---

## 🛠️ 工具——100+ 内置

| 家族 | 示例 |
|--------|----------|
| 💻 Shell | `shell_run`（shlex 解析、目录隔离、黑名单） |
| 📁 文件 | 读/写/改/追加，安全路径解析 |
| 🌐 网页 | `web_search`、`web_fetch`、`web_extract`（SSRF 防护） |
| 📦 Git | status/diff/commit/push |
| ⏰ Cron | 定时任务，`deliver_to` 可把结果发到渠道 |
| 🎙️ 语音 | STT + TTS |
| 🖼️ 媒体 | 图像生成、OCR（中英）、视频分析 |
| 📊 文档 | XLSX（公式/图表）、PPTX、PDF 生成 |

未连接的连接器其工具显示灰点并拒绝运行——绝不虚报成功。

---

## 🔔 通知与音效

- **任务完成通知** —— Bot 做完事弹出浏览器通知
- **可爱音效** —— 欢快的双音 chime（`/sounds/notification.wav`），App 内合成
- 开关都在 **Settings → Notifications**

---

## 🎨 桌面体验

- **单色设计**（`#1a1a1a`）——色彩只留给 Bot 头像、品牌 Logo、Boomi 吉祥物
- **iMessage 风格聊天** —— Bot 在左、你在右，悬停显示时间
- **Provider + 模型切换器** —— 输入框内的紧凑小 pill（⚡ `GPT-5.5 ▾`）
- **Bot 面板** —— 弹簧动画、内联编辑、区块 staggered 入场
- **Boomi 吉祥物** —— 毛茸茸的猫头鹰机器人，有 idle/thinking/happy/talking/waving/sleeping 视频
- **自动更新** —— Tauri 签名更新器，后台检查

---

## 🛡️ 安全

- 按设备 API Token 保护所有 `/api/*`（health/OAuth 回调除外）
- CORS 白名单（仅 Tauri + localhost）
- Webhook HMAC 签名校验（Meta、LINE、Zalo）
- OAuth `state`（CSPRNG、一次性、10 分钟过期）
- 密钥存系统钥匙串 / AES-256-GCM，文件 0600
- SSRF 防护、防 DNS-rebinding
