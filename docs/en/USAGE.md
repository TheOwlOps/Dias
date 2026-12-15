# 🚀 Dias Usage Guide

> 🌐 [Tiếng Việt](../vi/USAGE.md) · **English** · [中文](../zh/USAGE.md)

Day-to-day Dias: chatting with bots, managing the roster, running groups, and connecting services and channels — for anyone who has Dias installed and wants to get work out of it.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 💬 Chatting

1. Pick a bot in the left sidebar (or create one with **+**)
2. Type in the composer — the model pill at the right of the chat header shows your active **provider + model**; click it to switch between configured models without opening Settings
3. While the bot works, a single status line under the conversation shows what it is doing; the full answer lands when the turn completes

### Keyboard shortcuts

| Shortcut | Action |
|----------|--------|
| `Enter` | Send |
| `Shift+Enter` | New line |
| `Esc` | Cancel inline edit / close dropdown |

---

## 🤖 Managing bots

| Where | What you can do |
|-------|-----------------|
| **Sidebar** | `+` → New chat / Create bot / Create bot group · double-click to rename · hover ✕ to delete |
| **Bot panel** | Click a bot → edit name and system prompt **inline**, set or clear the roster's **Primary Bot**, review per-bot activity and usage |
| **Connections dialog** | Open from the pill at the foot of the sidebar to manage connectors, channels, MCP servers, and SSH hosts in one place |

> [!TIP]
> Designate a **Primary Bot** when you want one front door for the whole roster: you talk to the primary, and it routes work to the right teammate over DM.

---

## 👥 Bot groups

1. Sidebar **+** → **Create bot group**
2. Add 2–6 bots and name a group lead
3. Chat — the lead coordinates, and bots hand off work with `[HANDOFF:@name]`
4. Shared files appear in `$DIAS_HOME/workspace/`
5. Bots can also message each other directly (DM) outside the group — daily caps and a kill switch keep it bounded

---

## 🔌 Connecting services

Open the **Connections dialog** from the pill at the foot of the sidebar — every connector is a friendly card:

- **Google** (Gmail/Calendar/Drive/Fit): blue one-click button → done
- **Email**: enter address + App Password → a real IMAP login verifies before saving
- **GitHub / Spotify / Stripe…**: OAuth or API key per the card's instructions

> [!NOTE]
> A grey dot means *not connected* — its tools refuse to run until you connect, and they say so instead of failing silently.

---

## 📡 Connecting channels

Channels live in the same Connections dialog:

| Channel | What you need |
|---------|---------------|
| Telegram | Bot token from [@BotFather](https://t.me/BotFather) |
| Discord | Bot token + enable Message Content Intent |
| Messenger | Facebook App + Page (OAuth built in) |
| Zalo Personal | Scan the QR code in the bridge panel |

---

## ⏰ Routines

Ask the bot: *"Remind me every weekday at 9am to check email"* — routines can run on a schedule or on events (a channel message, a webhook, a file or web change), and jobs can **deliver results to a channel** (`deliver_to`).

---

## 🎯 Pro tips

- **Switch models mid-chat** with the header model pill — change provider/model without losing the conversation
- **Per-bot memory** is automatic — each bot remembers its own conversations, and only its own
- **Dark/light mode** in Settings → Appearance; the UI follows your OS by default
- **Check for updates** in Settings → About (signed auto-updater)

---

<p align="center"><sub>📚 <a href="README.md">English home</a> · <a href="../README.md">Documentation index</a> · <a href="../../README.md">Dias README</a></sub></p>
