# 🚀 Boom 使用指南（简体中文）

> 🌐 [Tiếng Việt](../vi/USAGE.md) · [English](../en/USAGE.md) · **中文**

## 💬 聊天

1. 在左侧栏选一个 Bot（或点 **+** 新建）
2. 在输入框打字——⚡ 小 pill 显示当前 **provider + 模型**；点它直接切换，不用进 Settings
3. Bot 思考时你会看到俏皮的状态行（*"Để em nghĩ chút…"*、*"Đang lục tung dữ liệu…"*）

### 快捷键

| 快捷键 | 动作 |
|----------|--------|
| `Enter` | 发送 |
| `Shift+Enter` | 换行 |
| `Esc` | 取消内联编辑 / 关闭下拉 |

---

## 🤖 管理 Bot

| 位置 | 可做的事 |
|-------|-------------|
| **侧栏** | `+` → 新聊天 / 创建 Bot / 创建 Bot 群组 · 双击重命名 · 悬停 ✕ 删除 |
| **右侧面板** | 点 Bot → **内联**编辑名字、描述、系统提示词（✎ → ✓） |
| **Settings** | 已移除——Bot 管理全部在侧栏 + 面板 |

## 👥 Bot 群组

1. 侧栏 **+** → **Create bot group**
2. 拉 2–6 个 Bot，设一个 **👑 Chief-of-Staff**
3. 聊天——Chief 负责分派，Bot 用 `[HANDOFF:@name]` 交接
4. 共享文件在 `$BOOM_HOME/workspace/`

---

## 🔌 连接服务

**Settings → Tools** ——每个连接器都是一张友好卡片（没有吓人的 snake_case 名字）：

- **Google**（Gmail/日历/云盘/Fit）：蓝色一键按钮 → 搞定
- **Email**：输入地址 + 应用专用密码 → 真实 IMAP 登录校验后才保存
- **GitHub / Spotify / Stripe……**：按卡片指引 OAuth 或 API Key

灰点 = *未连接*——它的工具会拒绝运行，直到你连接。

## 📡 连接渠道

**Settings → Tools → Channels 分区**（或渠道卡片）：

| 渠道 | 需要什么 |
|---------|---------------|
| Telegram | 从 [@BotFather](https://t.me/BotFather) 获取 Bot Token |
| Discord | Bot Token + 开启 Message Content Intent |
| Messenger | Facebook App + 主页（内置 OAuth） |
| Zalo 个人号 | 在桥接面板扫码 |

---

## ⏰ 定时任务（cron）

直接跟 Bot 说：*"每个工作日早上 9 点提醒我查邮件"*——或用代码创建。任务可**把结果发到指定渠道**（`deliver_to`）。

## 🎯 进阶技巧

- 用输入框小 pill **中途换模型**——不丢上下文对比 GPT-5.5 和 Claude
- **每个 Bot 的记忆**是自动的——谁的记忆归谁
- **深色/浅色模式**在 Settings → Appearance；默认跟随系统
- **检查更新**在 Settings → About（签名自动更新器）
