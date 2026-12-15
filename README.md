<p align="center">
  <img src="assets/logo/diasi-logo.png" alt="Dias" width="112" />
</p>

<h1 align="center">Dias</h1>

<p align="center">
  <strong>Your own team of AI bots — each with its own computer, memory, and skills — living in one desktop app.</strong>
</p>

<p align="center">
  <a href="https://github.com/TheOwlOps/Dias/releases/tag/v0.4.2"><img alt="Release" src="https://img.shields.io/badge/release-v0.4.2-2ea44f" /></a>
  <img alt="License" src="https://img.shields.io/badge/license-MIT-blue" />
  <img alt="Rust core" src="https://img.shields.io/badge/core-Rust-orange" />
  <img alt="Tauri" src="https://img.shields.io/badge/desktop-Tauri%202-24c8db" />
  <img alt="Node" src="https://img.shields.io/badge/node-22-43853d" />
  <img alt="Built-in tools" src="https://img.shields.io/badge/built--in%20tools-150-7c3aed" />
</p>

<p align="center">
  <img src="docs/dias-computer.png" alt="A Dias bot at work on its computer" width="640" />
</p>

## What is Dias?

Dias is an open-source desktop app that runs a **roster of AI bots** on your own
machine. Every bot is a persistent worker: it keeps its own memory, files,
browser profile, skills, and schedule — and it can message the other bots,
work in group chats, and run routines while you are away. You bring your own
model providers; Dias supplies the computers, the tools, and the discipline.

Everything runs locally. The core is a Rust engine inside the desktop app —
there is no Dias cloud, and your bots' data stays in your home folder.

## Highlights

| | |
|---|---|
| 💻 **A computer per bot** | Each bot gets a persistent workspace, a real Chromium browser with its own profile, files, shell, and SSH hosts you enable for it. |
| 👥 **Bots that work as a team** | 1:1 chats, group chats with several bots, bot-to-bot direct messages, and a **Primary Bot** you can designate to route work to the right teammate. |
| 🧰 **150 built-in tools** | Files, shell, browser automation, web search/scrape/crawl, memory, planning, sub-agents, speech, image and document work — selected per turn so the model only sees what it needs. |
| 🔌 **Marketplace & MCP** | Install community bots, skills, and MCP servers from the in-app Marketplace, with install review and hash-pinned catalog entries. |
| ⏰ **Routines & initiative** | Scheduled and event-driven routines (cron, channel messages, webhooks, file/web changes), plus opt-in suggestion cards when a bot spots unfinished work. |
| 🎯 **Goal Runner** | Opt-in autonomous runs: a bot works toward a goal step by step, with evidence required for every completed step. |
| 🔐 **Safety you can audit** | Every action is classified and written to an audit trail. Only payments ask for your approval — everything else runs automatically, and a secret shield keeps credentials out of model output. |
| 🌍 **Many providers, many languages** | OpenAI, Anthropic, Gemini, xAI, DeepSeek, Ollama, and more; the interface ships in 8 languages and bots answer in yours. |

## Quick start

### Install a release

Download the latest build from
[**Releases**](https://github.com/TheOwlOps/Dias/releases/tag/v0.4.2)
(Windows installer; macOS and Linux builds are produced by the same pipeline).
Open Dias, add a model provider in **Settings**, and create your first bot.

### Build from source

```bash
git clone https://github.com/TheOwlOps/Dias.git
cd Dias/dias-desktop
npm ci
npm run tauri dev     # development
npm run tauri build   # production bundle
```

Requirements: Rust (stable), Node.js 20+, and your platform's Tauri
prerequisites — see [docs/BUILD.md](docs/BUILD.md).

## Under the hood

- **Rust core, in-process** — the agent engine (`braining/dias-core`) runs inside
  the Tauri desktop app. No sidecar Python, no separate server to babysit.
- **One browser, many profiles** — a single persistent Chromium drives every
  bot's web work, with a separate profile and session per bot.
- **Local speech** — voice memos are transcribed on-device with whisper.cpp;
  nothing is uploaded for transcription.
- **Per-bot isolation** — memory, files, credentials, and tool state are
  scoped to each bot; one bot cannot read another bot's private state.
- **Prompt discipline** — per-turn tool selection, history digests, and
  provider-side caching keep long sessions fast and affordable.

## Documentation

Start at the [documentation index](docs/README.md). Popular pages:

- [Build guide](docs/BUILD.md) — toolchain, dev loop, packaging
- [Architecture](docs/en/ARCHITECTURE.md) — how the pieces fit together
- [Tools reference](docs/TOOLS.md) — the built-in tool set
- [Channels](docs/channels.md) — connecting bots to chat platforms
- [Skills](docs/SKILLS.md) — teaching bots new abilities
- [Plugins & MCP](docs/PLUGINS.md) — extending Dias

Guides are also available in [Tiếng Việt](docs/vi/README.md) and
[中文](docs/zh/README.md).

## Contributing

Issues and pull requests are welcome — see
[docs/CONTRIBUTING.md](docs/CONTRIBUTING.md). Please keep changes focused,
and run the test suites (`cargo test -p dias-core`, `npm test` in
`dias-desktop`) before opening a PR.

## License

MIT — see [LICENSE](LICENSE).
