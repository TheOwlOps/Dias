<p align="center">
  <img src="assets/logo/boomi-logo.png" width="150" alt="Boom logo"/>
</p>

<h1 align="center">Boom</h1>

<p align="center">
  <strong>Your AI bots — each with its own computer — working for you across every chat channel.</strong><br/>
  Boom is an open-source, multi-channel AI agent app. Create a bot, give it a job, and talk to it in the desktop app or your usual messaging apps — it plans, browses, and finishes real work with 163 built-in tools.
</p>

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/releases/tag/v0.2.0"><img src="https://img.shields.io/badge/release-v0.2.0-blue.svg" alt="Latest release v0.2.0"/></a>
  <img src="https://img.shields.io/badge/rust-1.85-orange.svg" alt="Rust 1.85"/>
  <img src="https://img.shields.io/badge/node-22-green.svg" alt="Node 22"/>
  <img src="https://img.shields.io/badge/license-MIT-yellow.svg" alt="MIT License"/>
</p>

<p align="center">
  🌐 <a href="docs/vi/README.md">Tiếng Việt</a> · <strong>English</strong> · <a href="docs/zh/README.md">中文</a>
</p>

<p align="center">
  <img src="docs/boom-computer.png" width="100%" alt="Boom desktop: a bot answers in chat while you watch its own computer — a live browser — in the side panel"/>
</p>

## What it does

- **Bots & group chats** — Create bots with their own names, roles, and skills. Put them in group chats where they message each other and hand work off, instead of you relaying everything.
- **A computer for every bot** — Each bot gets its own virtual computer: a private browser whose sign-ins persist from task to task. Watch it work live, zoom in on what it's doing, and take control when it needs you — a login wall, 2FA, a CAPTCHA.
- **Your channels** — Telegram, Discord, Slack, WhatsApp (Cloud & personal), Zalo (OA & personal), Facebook & Messenger, LINE, Feishu, and email, all connected through one sign-in flow.
- **Your models** — Bring an API key or sign in with OAuth: OpenAI / ChatGPT, Anthropic / Claude, Google / Gemini & Antigravity, xAI, DeepSeek, Ollama, or any OpenAI-compatible endpoint.
- **MCP Marketplace** — Install MCP servers from the built-in catalog in one click, or import a config pasted from another app; every install is reviewed before it runs.
- **Routines** — Schedule recurring jobs and the bots run them on time, reporting back in chat.

## Get started

**Desktop (Windows)** — Download the installer from [Releases](https://github.com/TheOwlOps/Boom/releases/tag/v0.2.0), install, and open Boom like any other app. Installers are currently unsigned, so Windows SmartScreen may ask you to click *More info → Run anyway* ([why, and how to verify your download](docs/CODE_SIGNING.md)).

**Docker (run it 24/7)** — One image runs the whole stack on a home machine or a VPS:

```bash
docker compose up -d
```

See the [Docker deploy guide](docs/docker-deploy.md).

**Build from source** — Needs Node.js 20+ and Rust:

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/boom-desktop
npm install
npm run tauri dev
```

Full build guide: [docs/BUILD.md](docs/BUILD.md).

## Architecture

```text
You ──▶ desktop app · chat channels ──▶ Boom core (Rust, one binary)
                                            ├─ bots & group chats
                                            ├─ one virtual computer per bot
                                            └─ 163 tools + MCP servers
```

The Tauri + React desktop app runs the core in-process; the same core serves every channel and the Docker deployment. An Android app lives in `boom-mobile/`.

## Documentation

[Full documentation index](docs/README.md) · [Channels](docs/CHANNELS.md) · [Tools](docs/TOOLS.md) · [Contributing](docs/CONTRIBUTING.md)

## License

MIT — see [LICENSE](LICENSE).
