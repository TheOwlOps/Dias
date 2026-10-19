# 📦 Boom Installation (English)

> 🌐 [Tiếng Việt](../vi/INSTALL.md) · **English** · [中文](../zh/INSTALL.md)

## 🖥️ Option A — Download (recommended)

Grab the latest installer from [GitHub Releases](https://github.com/TheOwlOps/Boom/releases):

| OS | File |
|----|------|
| 🪟 Windows | `Boom_<version>_x64_en-US.msi` |
| 🍎 macOS (Apple Silicon) | `Boom_<version>_aarch64.dmg` |
| 🍎 macOS (Intel) | `Boom_<version>_x64.dmg` |
| 🐧 Linux | `Boom_<version>_amd64.AppImage` |

> **Windows SmartScreen:** the installer is signed for the Tauri updater, not for SmartScreen — click *More info → Run anyway*. This is expected for independent open-source apps.

No Python, no Node, no Docker needed. The Rust backend runs **in-process**.

---

## 🛠️ Option B — Build from source

### Prerequisites

| Tool | Version | Install |
|------|---------|---------|
| [Node.js](https://nodejs.org) | ≥ 20 | `nvm install 22` |
| [Rust](https://rustup.rs) | ≥ 1.85 | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| Git | any | — |
| *(optional)* [devbox](https://www.jetpack.io/devbox) | — | reproducible env: `devbox shell` |

### Desktop

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/desktop
npm install
npm run tauri dev      # dev window with hot reload
npm run tauri build    # → src-tauri/target/release/bundle/
```

### Android

```bash
cd boom-mobile/android
./gradlew assembleDebug   # → app/build/outputs/apk/debug/
```

Requires Android SDK + JDK 17.

### Zalo Personal bridge (optional)

Only needed for Zalo Personal accounts. The app **auto-downloads** the prebuilt binary on first use — or build manually:

```bash
cd channels/zalo-personal
pip install -r requirements.txt
pyinstaller bridge.spec   # → dist/
```

---

## ⚙️ First-run setup

1. Open Boom → **Settings → Providers**
2. Pick a provider (OpenAI, Anthropic, Google, xAI, DeepSeek, Ollama, Custom)
3. Paste your API key → **Save** → **Test**
4. *(Google services)* Use the blue **one-click login** — no client setup needed
5. Chat! 🎉

### Data locations

| What | Where |
|------|-------|
| Config & DB | `$BOOM_HOME` (`~/.boom`) — `boom.db`, `providers.json` (0600) |
| Connector tokens | `$BOOM_HOME/connectors/*.json` (0600) |
| Channel tokens | `$BOOM_HOME/channels/*.json` (0600) |
| API token | `$BOOM_HOME/.api_token` (0600) |
| Shared workspace | `$BOOM_HOME/workspace/` |

---

## 🔧 Troubleshooting

| Symptom | Fix |
|---------|-----|
| *Backend is not running* | Fully quit the app (tray → Quit), kill stray `Boom` processes, reopen |
| *Chat turn failed* | Check Settings → Providers → Test; the error message names the cause |
| *Ollama: connection refused* | Start Ollama: `ollama serve`, then `ollama pull llama3.3` |
| *Gmail login fails* | Use an **App Password**, not your Google password (requires 2-Step Verification) |
| *Zalo QR doesn't appear* | Settings → Channels → Zalo Personal → Start Bridge (downloads binary once) |
