# 📦 Cài đặt Boom (Tiếng Việt)

> 🌐 **Tiếng Việt** · [English](../en/INSTALL.md) · [中文](../zh/INSTALL.md)

## 🖥️ Cách A — Tải về (khuyên dùng)

Tải bộ cài mới nhất ở [GitHub Releases](https://github.com/TheOwlOps/Boom/releases):

| OS | File |
|----|------|
| 🪟 Windows | `Boom_<version>_x64_en-US.msi` |
| 🍎 macOS (Apple Silicon) | `Boom_<version>_aarch64.dmg` |
| 🍎 macOS (Intel) | `Boom_<version>_x64.dmg` |
| 🐧 Linux | `Boom_<version>_amd64.AppImage` |

> **Windows SmartScreen:** bộ cài chỉ ký cho Tauri updater, chưa ký SmartScreen — bấm *More info → Run anyway*. Đây là chuyện bình thường với app open-source độc lập.

Không cần Python, Node, Docker gì hết. Backend Rust chạy **in-process** luôn.

---

## 🛠️ Cách B — Build từ source

### Cần có

| Công cụ | Phiên bản | Cài |
|------|---------|---------|
| [Node.js](https://nodejs.org) | ≥ 20 | `nvm install 22` |
| [Rust](https://rustup.rs) | ≥ 1.85 | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| Git | bản nào cũng được | — |
| *(tùy chọn)* [devbox](https://www.jetpack.io/devbox) | — | môi trường chuẩn: `devbox shell` |

### Desktop

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/desktop
npm install
npm run tauri dev      # cửa sổ dev, hot reload
npm run tauri build    # → src-tauri/target/release/bundle/
```

### Android

```bash
cd boom-mobile/android
./gradlew assembleDebug   # → app/build/outputs/apk/debug/
```

Cần Android SDK + JDK 17.

### Bridge Zalo Personal (tùy chọn)

Chỉ cần nếu dùng tài khoản Zalo cá nhân. App **tự tải** binary có sẵn khi dùng lần đầu — hoặc build tay:

```bash
cd channels/zalo-personal
pip install -r requirements.txt
pyinstaller bridge.spec   # → dist/
```

---

## ⚙️ Setup lần đầu

1. Mở Boom → **Settings → Providers**
2. Chọn provider (OpenAI, Anthropic, Google, xAI, DeepSeek, Ollama, Custom)
3. Dán API key → **Save** → **Test**
4. *(Dịch vụ Google)* Bấm nút xanh **đăng nhập 1-click** — không cần setup gì
5. Chat thôi! 🎉

### Dữ liệu nằm ở đâu

| Cái gì | Ở đâu |
|------|-------|
| Config & DB | `$BOOM_HOME` (`~/.boom`) — `boom.db`, `providers.json` (0600) |
| Token connector | `$BOOM_HOME/connectors/*.json` (0600) |
| Token kênh | `$BOOM_HOME/channels/*.json` (0600) |
| Token API | `$BOOM_HOME/.api_token` (0600) |
| Workspace dùng chung | `$BOOM_HOME/workspace/` |

---

## 🔧 Gỡ lỗi

| Hiện tượng | Cách fix |
|---------|-----|
| *Backend is not running* | Thoát hẳn app (tray → Quit), kill hết process `Boom`, mở lại |
| *Chat turn failed* | Vào Settings → Providers → Test; thông báo lỗi sẽ chỉ rõ nguyên nhân |
| *Ollama: connection refused* | Chạy Ollama: `ollama serve`, rồi `ollama pull llama3.3` |
| *Đăng nhập Gmail lỗi* | Dùng **App Password**, không phải mật khẩu Google (cần bật 2-Step Verification) |
| *QR Zalo không hiện* | Settings → Channels → Zalo Personal → Start Bridge (tải binary 1 lần) |
