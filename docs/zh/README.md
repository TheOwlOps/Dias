<p align="center">
  <img src="../../assets/logo/boomi-logo.png" width="150" alt="Boom 标志"/>
</p>

<h1 align="center">Boom</h1>

<p align="center">
  <strong>你的 AI 机器人——每个都拥有自己的一台电脑——在你的每个聊天渠道里为你工作。</strong><br/>
  Boom 是一款开源的多渠道 AI Agent 应用。创建一个机器人、给它派活，然后在桌面应用或你常用的聊天软件里和它对话——它会自己规划、浏览网页，并用 163 个内置工具把真实工作做完。
</p>

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/releases/tag/v0.2.0"><img src="https://img.shields.io/badge/release-v0.2.0-blue.svg" alt="最新版本 v0.2.0"/></a>
  <img src="https://img.shields.io/badge/rust-1.85-orange.svg" alt="Rust 1.85"/>
  <img src="https://img.shields.io/badge/node-22-green.svg" alt="Node 22"/>
  <img src="https://img.shields.io/badge/license-MIT-yellow.svg" alt="MIT 许可证"/>
</p>

<p align="center">
  🌐 <a href="../vi/README.md">Tiếng Việt</a> · <a href="../en/README.md">English</a> · <strong>中文</strong>
</p>

<p align="center">
  <img src="../boom-computer.png" width="100%" alt="Boom 桌面端：机器人在聊天中回复，你在侧栏实时观看它自己的电脑——一个真实的浏览器"/>
</p>

## 功能

- **机器人与群聊** — 创建拥有各自名字、角色和技能的机器人。把它们拉进群聊，让它们互相发消息、交接任务，而不是由你来回转达。
- **每个机器人一台电脑** — 每个机器人都有一台自己的虚拟电脑：一个独立的浏览器，登录状态在任务之间持久保存。你可以实时观看它工作、放大查看它的操作，并在它需要你时接管——登录墙、二次验证、验证码。
- **你的渠道** — Telegram、Discord、Slack、WhatsApp（云端版与个人版）、Zalo（OA 与个人版）、Facebook 与 Messenger、LINE、Feishu 以及电子邮件，全部通过统一的登录流程连接。
- **你的模型** — 使用 API Key，或一键 OAuth 登录：OpenAI / ChatGPT、Anthropic / Claude、Google / Gemini 与 Antigravity、xAI、DeepSeek、Ollama，或任意兼容 OpenAI 的端点。
- **MCP Marketplace** — 一键安装内置目录中的 MCP 服务器，或导入从其他应用粘贴来的配置；每次安装在运行前都会经过审核确认。
- **例行任务（Routines）** — 设定周期性任务，机器人会准时执行，并直接在聊天里汇报结果。

## 快速开始

**桌面端（Windows）** — 从 [Releases](https://github.com/TheOwlOps/Boom/releases/tag/v0.2.0) 下载安装包，安装后像普通应用一样打开 Boom。安装包目前尚未签名，Windows SmartScreen 可能会要求你点击 *More info → Run anyway*（[原因以及如何校验下载文件](../CODE_SIGNING.md)）。

**Docker（24/7 运行）** — 一个镜像即可在家用电脑或 VPS 上运行整套系统：

```bash
docker compose up -d
```

参见 [Docker 部署指南](../docker-deploy.md)。

**从源码构建** — 需要 Node.js 20+ 和 Rust：

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/boom-desktop
npm install
npm run tauri dev
```

完整构建指南：[BUILD.md](../BUILD.md)。

## 架构

```text
你 ──▶ 桌面应用 · 聊天渠道 ──▶ Boom core（Rust，单个二进制）
                                ├─ 机器人与群聊
                                ├─ 每个机器人一台虚拟电脑
                                └─ 163 个工具 + MCP 服务器
```

桌面应用（Tauri + React）在进程内运行 core；同一个 core 服务所有渠道与 Docker 部署。Android 应用位于 `boom-mobile/` 目录。

## 文档

[完整文档索引](../README.md) · [渠道](../CHANNELS.md) · [工具](../TOOLS.md) · [参与贡献](../CONTRIBUTING.md)

## 许可证

MIT ——见 [LICENSE](../../LICENSE)。
