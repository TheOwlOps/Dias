<p align="center">
  <img src="../../assets/logo/boomi-logo.png" alt="Boom" width="112" />
</p>

<h1 align="center">Boom</h1>

<p align="center">
  <strong>属于你自己的 AI 机器人团队——每个机器人都有自己的电脑、记忆和技能——全部装在一个桌面应用里。</strong>
</p>

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/releases/tag/v0.4.2"><img alt="版本" src="https://img.shields.io/badge/release-v0.4.2-2ea44f" /></a>
  <img alt="许可证" src="https://img.shields.io/badge/license-MIT-blue" />
  <img alt="Rust 核心" src="https://img.shields.io/badge/core-Rust-orange" />
  <img alt="Tauri" src="https://img.shields.io/badge/desktop-Tauri%202-24c8db" />
  <img alt="Node" src="https://img.shields.io/badge/node-22-43853d" />
  <img alt="内置工具" src="https://img.shields.io/badge/built--in%20tools-150-7c3aed" />
</p>

<p align="center">
  <img src="../../assets/boom-computer.png" alt="一个 Boom 机器人正在它的电脑上工作" width="640" />
</p>

## Boom 是什么？

Boom 是一个开源桌面应用，在你自己的机器上运行一支 **AI 机器人团队**。
每个机器人都是持久的工作者：它保有自己的记忆、文件、浏览器配置、技能和
日程——还能给其他机器人发消息、在群聊里协作、在你离开时运行例行任务。
模型供应商由你提供；Boom 提供电脑、工具和工作纪律。

一切都在本地运行。核心是桌面应用内的 Rust 引擎——没有 Boom 云，你的机器人
数据始终留在你的主目录里。

## 亮点

| | |
|---|---|
| 💻 **每个机器人一台电脑** | 每个机器人都有持久的工作区、带独立配置的真实 Chromium 浏览器、文件、shell，以及你为它启用的 SSH 主机。 |
| 👥 **像团队一样协作的机器人** | 一对一聊天、多机器人群聊、机器人之间的私信，以及一个由你指定的 **Primary Bot**，负责把工作分派给合适的队友。 |
| 🧰 **150 个内置工具** | 文件、shell、浏览器自动化、网页搜索/抓取/爬取、记忆、规划、子代理、语音、图像与文档处理——按回合挑选，模型只看到它需要的。 |
| 🔌 **Marketplace 与 MCP** | 通过应用内 Marketplace 安装社区机器人、技能和 MCP 服务器，带安装审查与哈希固定的目录条目。 |
| ⏰ **例行任务与主动性** | 按计划和事件触发的例行任务（cron、频道消息、webhook、文件/网页变化），以及机器人在发现未完成工作时给出的可选建议卡。 |
| 🎯 **Goal Runner** | 可选的自主运行：机器人一步步朝着目标推进，每个已完成步骤都必须有证据。 |
| 🔐 **可审计的安全** | 每个动作都被分类并写入审计记录。只有付款才需要你批准——其余一切自动运行，秘密防护罩让凭据不出现在模型输出中。 |
| 🌍 **多供应商、多语言** | OpenAI、Anthropic、Gemini、xAI、DeepSeek、Ollama 等；界面提供 8 种语言，机器人用你的语言回答。 |

## 快速开始

### 安装发行版

从 [**Releases**](https://github.com/TheOwlOps/Boom/releases/tag/v0.4.2)
下载最新构建（Windows 安装包；macOS 与 Linux 构建由同一流水线生成）。
打开 Boom，在 **Settings** 中添加模型供应商，然后创建你的第一个机器人。

### 从源码构建

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/boom-desktop
npm ci
npm run tauri dev     # 开发
npm run tauri build   # 生产打包
```

要求：Rust（stable）、Node.js 20+，以及你平台的 Tauri 前置条件——见
[BUILD.md](../BUILD.md)。

## 内部机制

- **Rust 核心，进程内运行** —— agent 引擎（`crates/boom-core`）运行在 Tauri
  桌面应用内部。没有 Python sidecar，也没有需要单独照看的服务器。
- **一个浏览器，多个配置** —— 单个持久 Chromium 驱动所有机器人的网页工作，
  每个机器人有独立的配置和会话。
- **本地语音** —— 语音留言在设备上用 whisper.cpp 转写；转写过程不上传任何内容。
- **按机器人隔离** —— 记忆、文件、凭据和工具状态都按机器人划分；一个机器人
  无法读取另一个机器人的私有状态。
- **提示纪律** —— 按回合挑选工具、历史摘要和供应商侧缓存，让长会话保持快速
  且经济。

## 文档

从[文档索引](../README.md)开始。常用页面：

- [构建指南](../BUILD.md) —— 工具链、开发循环、打包
- [架构](ARCHITECTURE.md) —— 各部分如何拼合
- [工具参考](../TOOLS.md) —— 内置工具集
- [频道](../channels.md) —— 把机器人连接到聊天平台
- [技能](../SKILLS.md) —— 教机器人新能力
- [插件与 MCP](../PLUGINS.md) —— 扩展 Boom

文档另有 [English](../en/README.md) 与 [Tiếng Việt](../vi/README.md) 版本。

## 贡献

欢迎提交 issue 和 pull request——见
[CONTRIBUTING.md](../CONTRIBUTING.md)。请保持改动聚焦，并在开 PR 前运行测试套件
（`cargo test -p boom-core`，以及 `boom-desktop` 中的 `npm test`）。

## 许可证

MIT —— 见 [LICENSE](../../LICENSE)。
