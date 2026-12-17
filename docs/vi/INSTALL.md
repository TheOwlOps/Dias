# 📦 Cài đặt Dias

> 🌐 **Tiếng Việt** · [English](../en/INSTALL.md) · [中文](../zh/INSTALL.md)

Hai đường cài: tải bản phát hành cho nhanh, hoặc build từ mã nguồn ngay trong thư mục `apps/desktop`.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 🖥️ Cách A — Tải về (khuyên dùng)

Tải bộ cài mới nhất ở [GitHub Releases](https://github.com/TheOwlOps/Dias/releases) — bản phát hành hiện tại là **v0.4.2**:

| OS | File |
|---|---|
| 🪟 Windows | `Dias_<version>_x64_en-US.msi` |
| 🍎 macOS (Apple Silicon) | `Dias_<version>_aarch64.dmg` |
| 🍎 macOS (Intel) | `Dias_<version>_x64.dmg` |
| 🐧 Linux | `Dias_<version>_amd64.AppImage` |

> [!WARNING]
> **Windows SmartScreen:** bộ cài chỉ ký cho Tauri updater, chưa ký SmartScreen — bấm *More info → Run anyway*. Đây là chuyện bình thường với app open-source độc lập.

Không cần Python, Node hay Docker. Lõi Rust chạy **in-process** ngay trong app.

---

## 🛠️ Cách B — Build từ source

### Cần có

| Công cụ | Phiên bản | Cài |
|---|---|---|
| [Node.js](https://nodejs.org) | ≥ 20 | `nvm install 22` |
| [Rust](https://rustup.rs) | stable | `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \| sh` |
| Git | bản nào cũng được | — |
| *(tuỳ chọn)* [devbox](https://www.jetpack.io/devbox) | — | môi trường chuẩn: `devbox shell` |

Xem thêm [BUILD.md](../BUILD.md) cho điều kiện tiên quyết của Tauri theo từng hệ điều hành.

### Desktop

```bash
git clone https://github.com/TheOwlOps/Dias.git
cd Dias/apps/desktop
npm ci
npm run tauri dev      # cửa sổ dev, hot reload
npm run tauri build    # → src-tauri/target/release/bundle/
```

### Android

```bash
cd apps/mobile/android
./gradlew assembleDebug   # → app/build/outputs/apk/debug/
```

Cần Android SDK + JDK 17. `apps/mobile/` còn chứa bản PWA ở thư mục gốc của nó.

### Bridge kênh cá nhân (tuỳ chọn)

Chỉ cần nếu dùng tài khoản cá nhân ở các kênh có bridge trong `channels/` (`facebook-personal`, `whatsapp-node`, `zalo-node`). Bridge được đóng gói kèm bản cài desktop; khi build từ source, app tự tải binary có sẵn khi dùng lần đầu — hoặc build tay, ví dụ với Zalo:

```bash
cd channels/zalo-node
npm install
npm run build:sea   # → dist/
```

---

## ⚙️ Setup lần đầu

1. Mở Dias → **Settings → Providers**
2. Chọn provider (OpenAI, Anthropic, Google, xAI, DeepSeek, Ollama, Custom)
3. Dán API key → **Save** → **Test**
4. *(Dịch vụ Google)* Bấm nút **đăng nhập 1-click** — không cần tự tạo OAuth client
5. Tạo bot đầu tiên từ dấu **+** ở sidebar và chat thôi! 🎉

### Dữ liệu nằm ở đâu

| Cái gì | Ở đâu |
|---|---|
| Config & DB | `$DIAS_HOME` (`~/.dias`) — `dias.db`, `providers.json` (0600) |
| Token connector | `$DIAS_HOME/connectors/*.json` (0600) |
| Token kênh | `$DIAS_HOME/channels/*.json` (0600) |
| Token API | `$DIAS_HOME/.api_token` (0600) |
| Workspace dùng chung | `$DIAS_HOME/workspace/` |

> [!NOTE]
> API cục bộ của Dias bind `127.0.0.1` ở cổng `DIAS_API_PORT` (mặc định `18080`) và luôn yêu cầu Bearer token — dữ liệu của bot không rời khỏi máy của bạn.

---

## 🔧 Gỡ lỗi

| Hiện tượng | Cách fix |
|---|---|
| *Backend is not running* | Thoát hẳn app (tray → Quit), kill hết process `Dias`, mở lại |
| *Chat turn failed* | Vào Settings → Providers → Test; thông báo lỗi sẽ chỉ rõ nguyên nhân |
| *Ollama: connection refused* | Chạy Ollama: `ollama serve`, rồi `ollama pull llama3.3` |
| *Đăng nhập Gmail lỗi* | Với connector email IMAP, dùng **App Password**, không phải mật khẩu Google (cần bật 2-Step Verification). Connector Gmail chính dùng đăng nhập Google 1-click |
| *QR Zalo không hiện* | Mở dialog Connections → kênh Zalo Personal → Start Bridge (tải binary 1 lần) |

---

<p align="center"><sub>📚 <a href="README.md">Trang chính (VI)</a> · <a href="../README.md">Mục lục tài liệu</a> · <a href="../../README.md">Dias README</a></sub></p>
