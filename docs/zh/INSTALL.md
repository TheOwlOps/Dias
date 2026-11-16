# 📦 Boom 安装

> 🌐 [Tiếng Việt](../vi/INSTALL.md) · [English](../en/INSTALL.md) · **中文**

把 Boom 装到你的机器上——下载发行版，或者从源码构建。

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 🖥️ 方式 A —— 下载安装（推荐）

从 [GitHub Releases](https://github.com/TheOwlOps/Boom/releases) 获取最新安装包（最新发行版 **v0.4.2**）：

| 系统 | 文件 |
|---|---|
| 🪟 Windows | `Boom_<version>_x64_en-US.msi` |
| 🍎 macOS（Apple Silicon） | `Boom_<version>_aarch64.dmg` |
| 🍎 macOS（Intel） | `Boom_<version>_x64.dmg` |
| 🐧 Linux | `Boom_<version>_amd64.AppImage` |

> [!WARNING]
> **Windows SmartScreen：** 安装包只为 Tauri 更新器签名，未做 SmartScreen 签名——点击 *更多信息 → 仍要运行*。独立开源软件常见情况。

不需要单独安装 Python、Node、Docker。Rust 核心**进程内**运行在桌面应用里。

---

## 🛠️ 方式 B —— 源码构建

### 前置要求

| 工具 | 版本 | 安装 |
|---|---|---|
| [Node.js](https://nodejs.org) | ≥ 20 | `nvm install 22` |
| [Rust](https://rustup.rs) | stable | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| Git | 任意 | —— |
| （可选）[devbox](https://www.jetpack.io/devbox) | —— | 可复现环境：`devbox shell` |

外加你所在平台的 Tauri 前置条件——见 [BUILD.md](../BUILD.md)。

### 桌面端

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/boom-desktop
npm ci
npm run tauri dev      # 开发窗口，热重载
npm run tauri build    # 生产打包
```

### 安卓

```bash
cd boom-mobile/android
./gradlew assembleDebug   # → app/build/outputs/apk/debug/
```

需要 Android SDK + JDK 17。`boom-mobile/` 根目录另有一个零构建的 PWA 界面，可直接用静态服务器打开试用。

### 个人号桥接（可选）

Zalo 个人号、Facebook 个人号等桥接位于 `channels/`（`zalo-node`、`facebook-personal`、`whatsapp-node`），随桌面安装包**捆绑分发**，最终用户无需额外下载。开发时手动构建：

```bash
cd channels/zalo-node
npm install
npm run build:sea   # → dist/
```

---

## ⚙️ 首次设置

1. 打开 Boom → **Settings → Providers**
2. 选择 Provider（OpenAI、Anthropic、Google、xAI、DeepSeek、Ollama、Custom）
3. 粘贴 API Key → **Save** → **Test**
4. （Google 服务）在 Connections 对话框中点蓝色**一键登录**——零配置
5. 创建你的第一个机器人，开始聊天！🎉

### 数据位置

| 内容 | 位置 |
|---|---|
| 配置与数据库 | `$BOOM_HOME`（默认 `~/.boom`）——`boom.db`、`providers.json`（0600） |
| 连接器 Token | `$BOOM_HOME/connectors/*.json`（0600） |
| 渠道 Token | `$BOOM_HOME/channels/*.json`（0600） |
| API Token | `$BOOM_HOME/.api_token`（0600） |
| 共享工作区 | `$BOOM_HOME/workspace/` |

---

## 🔧 故障排除

| 现象 | 解决方法 |
|---|---|
| *Backend is not running* | 彻底退出 App（托盘 → Quit），杀掉残留 `Boom` 进程，重开 |
| *Chat turn failed* | 去 Settings → Providers → Test；错误信息会指明原因 |
| *Ollama: connection refused* | 启动 Ollama：`ollama serve`，再 `ollama pull llama3.3` |
| *Gmail 登录失败* | 用**应用专用密码**，不是 Google 密码（需开启两步验证） |
| *Zalo 二维码不显示* | 在渠道面板重启桥接（桥接随安装包捆绑，无需下载） |

---

<p align="center"><sub>📚 <a href="README.md">中文主页</a> · <a href="../README.md">文档索引</a> · <a href="../../README.md">Boom README</a></sub></p>
