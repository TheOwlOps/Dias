<p align="center">
  <img src="../assets/logo/boomi-logo.png" alt="Boom" width="72" />
</p>

# 📚 Boom documentation

Everything about running, extending, and understanding Boom — the desktop app
that gives every AI bot its own computer.

> [!NOTE]
> Most of these pages describe the current system (Rust core + Tauri
> desktop). A few are **design records and history** from Boom's earlier
> Python implementation; those carry a "Historical record" banner at the
> top and are labelled as such below.

> [!TIP]
> Working on Boom with an AI agent? Start with [AGENTS.md](../AGENTS.md) —
> the project guide written for agents and new contributors.

## 🚀 Start here

| Page | What it covers |
|---|---|
| [Project README](../README.md) | What Boom is, highlights, quick start |
| [Install (EN)](en/INSTALL.md) · [Cài đặt (VI)](vi/INSTALL.md) · [安装 (ZH)](zh/INSTALL.md) | Installing a release build |
| [Usage (EN)](en/USAGE.md) | Day-to-day use of the desktop app |
| [BUILD.md](BUILD.md) | Toolchain, dev loop, packaging a build |
| [DESKTOP_BUILD.md](DESKTOP_BUILD.md) | Desktop build specifics |

## 📖 Guides

| Page | What it covers |
|---|---|
| [channels.md](channels.md) | Connecting bots to chat platforms (Telegram, Discord, Slack, Zalo, …) |
| [SKILLS.md](SKILLS.md) | Skills: teaching bots new abilities, installing custom skills |
| [PLUGINS.md](PLUGINS.md) | Plugins and MCP servers |
| [docker-deploy.md](docker-deploy.md) | Running Boom's services in Docker |
| [CODE_SIGNING.md](CODE_SIGNING.md) | Signing release builds |

## 🔎 Reference

| Page | What it covers |
|---|---|
| [TOOLS.md](TOOLS.md) | The built-in tool set |
| [API.md](API.md) | The local HTTP API the desktop app serves |
| [Architecture (EN)](en/ARCHITECTURE.md) · [Kiến trúc (VI)](vi/ARCHITECTURE.md) · [架构 (ZH)](zh/ARCHITECTURE.md) | System architecture |
| [Tech stack (EN)](en/TECH_STACK.md) | Languages, frameworks, and runtime pieces |
| [Features (EN)](en/FEATURES.md) | Feature catalogue |
| [DEEPSEARCH.md](DEEPSEARCH.md) | How Boom bots run multi-hop web research |
| [working-mechanisms.md](working-mechanisms.md) | The bots' working discipline: delegation, memory, self-verification, group work |
| [MEMORY_AND_LEARNING_LOOP.md](MEMORY_AND_LEARNING_LOOP.md) | Bot memory and the per-bot learning loop (design specification) |

## 🏗️ Architecture & design notes

Current architecture lives in the language pages above
([Architecture (EN)](en/ARCHITECTURE.md)). The notes below are design
records from Boom's earlier Python implementation, kept for the record —
each carries a banner stating its status.

| Page | What it covers |
|---|---|
| [ARCHITECTURE.md](ARCHITECTURE.md) | Python-era architecture notes (historical record) |
| [BOOM_ARCHITECTURE.md](BOOM_ARCHITECTURE.md) | Mechanism design notes from the Python era (historical record) |
| [ARCHITECTURE_SPECS.md](ARCHITECTURE_SPECS.md) | Architecture & lifecycle specification (design record) |
| [GATEWAY_AND_CHANNELS.md](GATEWAY_AND_CHANNELS.md) | Gateway and channel design (design record) |
| [TOOLS_AND_EXECUTION.md](TOOLS_AND_EXECUTION.md) | Tool execution design (design record) |
| [EXTENSIBILITY_AND_ACP.md](EXTENSIBILITY_AND_ACP.md) | Extensibility and agent-client protocol notes (design record) |
| [INTEGRATION_NOTES.md](INTEGRATION_NOTES.md) | Integration test report from the Python era (historical record) |
| [Group UI integration notes](group-ui-integration-notes.md) · [changelog](group-ui-changelog.md) · [gap audit](group-ui-gap-audit.md) · [acceptance checklist](group-ui-enterprise-checklist.md) | Group-chat UI programme records |

## 🤝 Project

| Page | What it covers |
|---|---|
| [CONTRIBUTING.md](CONTRIBUTING.md) | How to contribute |
| [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md) | Code-signing policy |
| [SELF_REVIEW.md](SELF_REVIEW.md) | Internal review history (early Python-era notes; kept for the record) |

## 🌍 Languages

- [English](en/README.md)
- [Tiếng Việt](vi/README.md)
- [中文](zh/README.md)
