# 🚀 Boom Usage Guide (English)

> 🌐 [Tiếng Việt](../vi/USAGE.md) · **English** · [中文](../zh/USAGE.md)

## 💬 Chatting

1. Pick a bot in the left sidebar (or create one with **+**)
2. Type in the composer — the ⚡ pill shows your active **provider + model**; click it to switch without opening Settings
3. While the bot thinks, you'll see playful status lines (*"Để em nghĩ chút…"*, *"Đang lục tung dữ liệu…"*)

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
| **Right panel** | Click a bot → edit name, description, system prompt **inline** (✎ → ✓) |
| **Settings** | Removed — bots live entirely in sidebar + panel now |

## 👥 Bot groups

1. Sidebar **+** → **Create bot group**
2. Add 2–6 bots, set a **👑 Chief-of-Staff**
3. Chat — the chief delegates, bots hand off with `[HANDOFF:@name]`
4. Shared files appear in `$BOOM_HOME/workspace/`

---

## 🔌 Connecting services

**Settings → Tools** — every connector is a friendly card (no scary snake_case names):

- **Google** (Gmail/Calendar/Drive/Fit): blue one-click button → done
- **Email**: enter address + App Password → real IMAP login verifies before saving
- **GitHub / Spotify / Stripe…**: OAuth or API key per the card's instructions

A gray dot means *not connected* — its tools refuse to run until you connect.

## 📡 Connecting channels

**Settings → Tools → Channels section** (or the channel cards):

| Channel | What you need |
|---------|---------------|
| Telegram | Bot token from [@BotFather](https://t.me/BotFather) |
| Discord | Bot token + enable Message Content Intent |
| Messenger | Facebook App + Page (OAuth built in) |
| Zalo Personal | Scan QR in the bridge panel |

---

## ⏰ Scheduled tasks (cron)

Ask the bot: *"Remind me every weekday at 9am to check email"* — or create jobs programmatically. Jobs can **deliver results to a channel** (`deliver_to`).

## 🎯 Pro tips

- **Switch models mid-chat** with the composer pill — compare GPT-5.5 vs Claude without losing context
- **Per-bot memory** is automatic — each bot remembers its own conversations
- **Dark/light mode** in Settings → Appearance; the UI follows your OS by default
- **Check for updates** in Settings → About (signed auto-updater)
