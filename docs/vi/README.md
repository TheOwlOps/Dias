<p align="center">
  <img src="../../assets/logo/boomi-logo.png" width="150" alt="Logo Boom"/>
</p>

<h1 align="center">Boom</h1>

<p align="center">
  <strong>Các bot AI của bạn — mỗi bot một máy tính riêng — làm việc cho bạn trên mọi kênh chat.</strong><br/>
  Boom là ứng dụng AI agent đa kênh, mã nguồn mở. Tạo một bot, giao việc cho nó, rồi trò chuyện với nó ngay trong app desktop hoặc qua các ứng dụng nhắn tin bạn vẫn dùng — bot tự lên kế hoạch, duyệt web và hoàn thành công việc thật bằng 163 công cụ tích hợp.
</p>

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/releases/tag/v0.2.0"><img src="https://img.shields.io/badge/release-v0.2.0-blue.svg" alt="Bản phát hành mới nhất v0.2.0"/></a>
  <img src="https://img.shields.io/badge/rust-1.85-orange.svg" alt="Rust 1.85"/>
  <img src="https://img.shields.io/badge/node-22-green.svg" alt="Node 22"/>
  <img src="https://img.shields.io/badge/license-MIT-yellow.svg" alt="Giấy phép MIT"/>
</p>

<p align="center">
  🌐 <strong>Tiếng Việt</strong> · <a href="../en/README.md">English</a> · <a href="../zh/README.md">中文</a>
</p>

<p align="center">
  <img src="../boom-computer.png" width="100%" alt="Boom desktop: bot trả lời trong khung chat, còn bạn xem trực tiếp máy tính riêng của nó — một trình duyệt thật — ở panel bên"/>
</p>

## Boom làm được gì

- **Bot & chat nhóm** — Tạo bot với tên, vai trò và kỹ năng riêng. Cho chúng vào nhóm chat để tự nhắn tin, bàn giao việc cho nhau, thay vì bạn phải làm người chuyển tiếp.
- **Mỗi bot một máy tính** — Mỗi bot có một máy tính ảo riêng: một trình duyệt riêng với các phiên đăng nhập được lưu bền từ việc này sang việc khác. Bạn xem bot làm việc trực tiếp, phóng to để nhìn rõ thao tác, và cầm lái bất cứ khi nào bot cần bạn — tường đăng nhập, 2FA, CAPTCHA.
- **Các kênh của bạn** — Telegram, Discord, Slack, WhatsApp (Cloud & cá nhân), Zalo (OA & cá nhân), Facebook & Messenger, LINE, Feishu và email, tất cả kết nối qua một luồng đăng nhập thống nhất.
- **Model của bạn** — Dùng API key hoặc đăng nhập OAuth một chạm: OpenAI / ChatGPT, Anthropic / Claude, Google / Gemini & Antigravity, xAI, DeepSeek, Ollama, hoặc bất kỳ endpoint tương thích OpenAI nào.
- **MCP Marketplace** — Cài MCP server từ catalog có sẵn bằng một cú bấm, hoặc nhập cấu hình dán từ ứng dụng khác; mọi lượt cài đều được xem xét trước khi chạy.
- **Lịch trình (Routines)** — Hẹn việc định kỳ, bot tự chạy đúng giờ và báo lại ngay trong chat.

## Bắt đầu

**Desktop (Windows)** — Tải bản cài từ [Releases](https://github.com/TheOwlOps/Boom/releases/tag/v0.2.0), cài đặt và mở Boom như mọi ứng dụng khác. Bản cài hiện chưa có chữ ký số nên Windows SmartScreen có thể yêu cầu bấm *More info → Run anyway* ([vì sao, và cách kiểm tra file tải về](../CODE_SIGNING.md)).

**Docker (chạy 24/7)** — Một image chạy toàn bộ hệ thống trên máy ở nhà hoặc VPS:

```bash
docker compose up -d
```

Xem [hướng dẫn deploy Docker](../docker-deploy.md).

**Tự build từ mã nguồn** — Cần Node.js 20+ và Rust:

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/boom-desktop
npm install
npm run tauri dev
```

Hướng dẫn build đầy đủ: [BUILD.md](../BUILD.md).

## Kiến trúc

```text
Bạn ──▶ app desktop · các kênh chat ──▶ Boom core (Rust, một binary)
                                            ├─ bot & chat nhóm
                                            ├─ mỗi bot một máy tính ảo
                                            └─ 163 công cụ + MCP server
```

App desktop (Tauri + React) chạy core ngay trong tiến trình; cùng một core phục vụ mọi kênh và cả bản deploy Docker. App Android nằm ở thư mục `boom-mobile/`.

## Tài liệu

[Mục lục tài liệu đầy đủ](../README.md) · [Kênh](../CHANNELS.md) · [Công cụ](../TOOLS.md) · [Đóng góp](../CONTRIBUTING.md)

## Giấy phép

MIT — xem [LICENSE](../../LICENSE).
