# 🚀 Boom 使用指南

> 🌐 [Tiếng Việt](../vi/USAGE.md) · [English](../en/USAGE.md) · **中文**

Boom 的日常使用——聊天、管理机器人、连接服务与渠道、安排例行任务。

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 💬 聊天

1. 在左侧栏选一个 Bot（或点 **+** 新建）
2. 在输入框打字——聊天顶栏右侧的模型 pill 显示当前**供应商 + 模型**，点击即可在已配置的模型间切换，不用进 Settings
3. Composer 的 **+** 按钮可以添加文件/文件夹，并选择思考强度（Low / Medium / High）
4. Bot 思考时，界面只显示一行俏皮的状态提示；答案完成后完整呈现

### 快捷键

| 快捷键 | 动作 |
|---|---|
| `Enter` | 发送 |
| `Shift+Enter` | 换行 |
| `Esc` | 取消内联编辑 / 关闭下拉 |

---

## 🤖 管理 Bot

| 位置 | 可做的事 |
|---|---|
| **侧栏** | `+` → 新聊天 / 创建 Bot / 创建 Bot 群组 · 双击重命名 · 悬停 ✕ 删除 |
| **Bot 面板** | 点 Bot → **内联**编辑名字、描述、系统提示词；查看活动；设置/取消 Primary Bot |
| **Settings** | 只放系统与供应商配置——Bot 管理全部在侧栏 + 面板 |

## 👥 Bot 群组

1. 侧栏 **+** → **Create bot group**（一个对话框完成创建）
2. 拉 2–6 个 Bot，设一个 **👑 Chief-of-Staff** 负责分派与汇总
3. 聊天——Chief 负责分派，Bot 用 `[HANDOFF:@name]` 交接；机器人之间也能直接私信协作
4. 共享文件在 `$BOOM_HOME/workspace/`

> [!TIP]
> 还可以在 Bot 面板把某个机器人设为全队的 **Primary Bot**：你不在群里时，它负责把新工作通过私信分派给合适的队友并汇总结果。

---

## 🔌 连接服务

点击侧栏底部的连接入口，打开 **Connections** 对话框——每个连接器都是一张友好卡片（没有吓人的 snake_case 名字）：

- **Google**（Gmail/日历/云盘/Fit）：蓝色一键按钮 → 搞定
- **Email**：输入地址 + 应用专用密码 → 真实 IMAP 登录校验后才保存
- **GitHub / Spotify / Stripe……**：按卡片指引 OAuth 或 API Key

> [!NOTE]
> 灰点 = *未连接*——它的工具会拒绝运行，直到你连接。应用内 **Marketplace** 标签页的按钮也会打开同一个对话框，可从目录安装社区机器人、技能与 MCP 服务器。

## 📡 连接渠道

在 **Connections** 对话框的渠道分区（或渠道卡片）中连接：

| 渠道 | 需要什么 |
|---|---|
| Telegram | 从 [@BotFather](https://t.me/BotFather) 获取 Bot Token |
| Discord | Bot Token + 开启 Message Content Intent |
| Messenger | Facebook App + 主页（内置 OAuth） |
| Zalo 个人号 | 在桥接面板扫码（桥接随安装包捆绑） |

---

## ⏰ 例行任务（Routines）

直接跟 Bot 说：*"每个工作日早上 9 点提醒我查邮件"*——任务按计划运行，还能**把结果发到指定渠道**。除定时外，例行任务也可由事件触发：频道新消息、webhook、文件或网页变化。

## 🎯 进阶技巧

- 用顶栏的模型 pill **中途换模型**——不丢上下文，对比不同模型的回答
- **每个 Bot 的记忆**是自动的——谁的记忆归谁，互不可见
- **深色/浅色模式**在 Settings → Appearance；默认跟随系统
- **检查更新**在 Settings → About（签名自动更新器）

---

<p align="center"><sub>📚 <a href="README.md">中文主页</a> · <a href="../README.md">文档索引</a> · <a href="../../README.md">Boom README</a></sub></p>
