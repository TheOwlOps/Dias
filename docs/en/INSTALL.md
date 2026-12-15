# 📦 Dias Installation

> 🌐 [Tiếng Việt](../vi/INSTALL.md) · **English** · [中文](../zh/INSTALL.md)

How to install Dias — download a release build, or build the desktop app, the Android client, and the optional bridges from source.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 🖥️ Option A — Download (recommended)

Grab the latest installer from [GitHub Releases](https://github.com/TheOwlOps/Dias/releases) — the latest release is **v0.4.2**:

| OS | File |
|----|------|
| 🪟 Windows | `Dias_<version>_x64_en-US.msi` |
| 🍎 macOS (Apple Silicon) | `Dias_<version>_aarch64.dmg` |
| 🍎 macOS (Intel) | `Dias_<version>_x64.dmg` |
| 🐧 Linux | `Dias_<version>_amd64.AppImage` |

> [!WARNING]
> **Windows SmartScreen:** the installer is signed for the Tauri updater, not for SmartScreen — click *More info → Run anyway*. This is expected for independent open-source apps.

> [!NOTE]
> No Python, no Node, no Docker needed. The Rust core runs **in-process** inside the desktop app.

---

## 🛠️ Option B — Build from source

### Prerequisites

| Tool | Version | Install |
|------|---------|---------|
| [Node.js](https://nodejs.org) | 20+ (22 recommended) | `nvm install 22` |
| [Rust](https://rustup.rs) | stable | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| Git | any | — |
| *(optional)* [devbox](https://www.jetpack.io/devbox) | — | reproducible env: `devbox shell` |

Your platform also needs the standard Tauri prerequisites (system webview libraries) — see [BUILD.md](../BUILD.md).

### Desktop

```bash
git clone https://github.com/TheOwlOps/Dias.git
cd Dias/dias-desktop
npm ci
npm run tauri dev      # dev window with hot reload
npm run tauri build    # production bundle
```

### Android

```bash
cd dias-mobile/android
./gradlew assembleDebug   # → app/build/outputs/apk/debug/
```

Requires Android SDK + JDK 17. The PWA shell lives at the root of `dias-mobile/` (`index.html` + `manifest.json`).

### Zalo Personal bridge (optional)

Only needed for Zalo Personal accounts. The bridge ships **bundled in the desktop installer**, so end users normally do nothing. To build it manually:

```bash
cd channels/zalo-node
npm install
npm run build:sea   # → dist/
```

---

## ⚙️ First-run setup

1. Open Dias → **Settings → Providers**
2. Pick a provider (OpenAI, Anthropic, Google, xAI, DeepSeek, Ollama, Custom)
3. Paste your API key → **Save** → **Test**
4. *(Google services)* Use the blue **one-click login** — no client setup needed
5. Create your first bot from the sidebar and chat! 🎉

### Data locations

| What | Where |
|------|-------|
| Config & DB | `$DIAS_HOME` (default `~/.dias`) — `dias.db`, `providers.json` (0600) |
| Connector tokens | `$DIAS_HOME/connectors/*.json` (0600) |
| Channel tokens | `$DIAS_HOME/channels/*.json` (0600) |
| API token | `$DIAS_HOME/.api_token` (0600) |
| Shared workspace | `$DIAS_HOME/workspace/` |

---

## 🔧 Troubleshooting

| Symptom | Fix |
|---------|-----|
| *Backend is not running* | Fully quit the app (tray → Quit), kill stray `Dias` processes, reopen |
| *Chat turn failed* | Check Settings → Providers → Test; the error message names the cause |
| *Ollama: connection refused* | Start Ollama: `ollama serve`, then `ollama pull llama3.3` |
| *Gmail login fails* | Use an **App Password**, not your Google password (requires 2-Step Verification) |
| *Zalo QR doesn't appear* | Settings → Channels → Zalo Personal → Start Bridge |

---

<p align="center"><sub>📚 <a href="README.md">English home</a> · <a href="../README.md">Documentation index</a> · <a href="../../README.md">Dias README</a></sub></p>
