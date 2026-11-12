# ✨ Tính năng Boom (Tiếng Việt)

> 🌐 **Tiếng Việt** · [English](../en/FEATURES.md) · [中文](../zh/FEATURES.md)

Mọi thứ Boom làm được, xếp theo từng mảng.

---

## 🧠 Não — Ba chiến lược, một đường chạy

| Chiến lược | Khi nào dùng | Chuyện gì xảy ra |
|----------|--------------|------------------|
| **⚡ ReAct** | Mặc định — chat hằng ngày | Vòng lặp Suy nghĩ → Hành động → Quan sát với tool |
| **🕸️ DAG** | Mục tiêu nhiều bước | Planner tách mục tiêu thành node công việc, chạy song song theo phụ thuộc |
| **👥 MASS** | Bài khó | Các agent chuyên gia (Planner, Coder, Reviewer, Critic, Learner) chạy song song, gộp kết quả |

Chọn chiến lược bằng heuristic rule-based — không tốn thêm 1 call LLM chỉ để chọn.

**Có sẵn thêm:** nén ngữ cảnh, đếm token, log quỹ đạo, tự thử lại khi lỗi.

---

## 🤖 Bot — Các trợ lý AI

- **Tạo bao nhiêu bot tùy thích**, mỗi bot có tên, avatar (8 kiểu blob theo hash), mô tả, system prompt
- **Trí nhớ độc lập** — mỗi bot nhớ riêng trên SQLite; bot A không bao giờ thấy chat của bot B
- **Quản lý inline** — tạo/sửa/xóa ngay từ sidebar (kiểu VS Code); sửa chi tiết ở panel phải
- **Session 1:1** — thread `botmsg_<bot_id>` có lịch sử đầy đủ
- **Nói như người** — giọng ấm, tự nhiên, không cụt lủn kiểu robot

### 👥 Nhóm bot (đa agent)
- 2–6 bot mỗi nhóm, có 1 bot **👑 Chief-of-Staff** điều phối
- Tag **[HANDOFF:@name]** để bot bàn giao việc cho nhau (sâu 1 tầng)
- **Workspace dùng chung** (`$BOOM_HOME/workspace/`) với tool `shared_write` / `shared_read` (giới hạn 10 MiB)
- UI chat nhóm, tin nhắn ghi rõ bot nào nói

---

## 🔌 Connector — 18 dịch vụ

**Đăng nhập Google 1-click** (Gmail, Lịch, Drive, Fit) qua OAuth client dùng chung có sẵn — không cần setup gì. Hoặc tự mang client riêng.

**Đăng nhập mật khẩu** cho mọi email qua IMAP/SMTP (connector `email`) — Gmail cần dùng App Password.

| Nhóm | Connector |
|----------|-----------|
| 📧 Liên lạc | Gmail, Email (IMAP/SMTP) |
| 📅 Năng suất | Google Calendar, Google Drive, GitHub, Canva |
| 💳 Thương mại | Stripe, Shopify, Meta Ads |
| 🏦 Tài chính | Plaid (tài khoản ngân hàng) |
| 🎵 Giải trí | Spotify |
| ✈️ Du lịch | Duffel, FlightAware, Ticketmaster |
| 📍 Dữ liệu | Places, Social |
| 🏋️ Sức khỏe | Google Fit |
| 🔒 Mạng | Tailscale |

Token: keychain của OS → file mã hóa AES-256-GCM. Không log, không lộ qua API.

---

## 📡 Kênh — 8 nền tảng + Zalo Personal

| Kênh | Gửi | Nhận | Ghi chú |
|---------|-----|------|---------|
| Telegram | ✅ | ✅ polling | Reaction, media, sticker |
| Discord | ✅ | ✅ polling | Cần bật Message Content Intent |
| Messenger | ✅ | ✅ webhook | Đăng nhập Facebook OAuth có sẵn |
| Slack | ✅ | ⚠️ 501 trung thực | `chat.postMessage` |
| WhatsApp | ✅ | ✅ webhook | Cloud API |
| Zalo OA | ✅ | ✅ webhook | Official Account API |
| LINE | ✅ | ✅ webhook | Verify chữ ký |
| Feishu | ✅ | — | Chỉ gửi |
| Zalo Personal | ✅ | ✅ bridge | Đăng nhập QR, @mention, thu hồi, nhóm |

Thao tác kênh cũng là **tool của bot** (`telegram_send`, `discord_send`…) để bot tự hành động đa nền tảng.

---

## 🛠️ Tool — 100+ có sẵn

| Họ | Ví dụ |
|--------|----------|
| 💻 Shell | `shell_run` (tách shlex, giới hạn thư mục, blocklist) |
| 📁 File | đọc/ghi/sửa/nối, resolve path an toàn |
| 🌐 Web | `web_search`, `web_fetch`, `web_extract` (có chặn SSRF) |
| 📦 Git | status/diff/commit/push |
| ⏰ Cron | hẹn giờ chạy việc, `deliver_to` gửi kết quả ra kênh |
| 🎙️ Giọng nói | STT + TTS |
| 🖼️ Media | tạo ảnh, OCR (Anh+Việt), phân tích video |
| 📊 Tài liệu | XLSX (công thức/biểu đồ), PPTX, PDF |

Tool của connector chưa kết nối hiện chấm xám và từ chối chạy — không báo thành công giả.

---

## 🔔 Thông báo & âm thanh

- **Thông báo hoàn thành** — notification trình duyệt khi bot làm xong việc
- **Âm thanh cute** — tiếng chime 2 nốt vui vẻ (`/sounds/notification.wav`), tự synth trong app
- Cả hai nút bật/tắt ở **Settings → Notifications**

---

## 🎨 Trải nghiệm desktop

- **Thiết kế monochrome** (`#1a1a1a`) — màu chỉ dành cho avatar bot, logo hãng, mascot Boomi
- **Chat kiểu iMessage** — bot bên trái, mình bên phải, hover hiện giờ
- **Nút chuyển provider + model** — pill gọn trong khung nhập (⚡ `GPT-5.5 ▾`)
- **Panel bot** — animation lò xo, sửa inline, các mục hiện so le
- **Mascot Boomi** — cú robot bông với video idle/thinking/happy/talking/waving/sleeping
- **Tự động cập nhật** — Tauri updater ký số, kiểm tra nền

---

## 🛡️ Bảo mật

- Token API theo máy cho mọi `/api/*` (trừ health/OAuth callback)
- CORS allowlist (chỉ Tauri + localhost)
- Verify chữ ký HMAC webhook (Meta, LINE, Zalo)
- OAuth `state` (CSPRNG, dùng 1 lần, hết hạn 10 phút)
- Secret trong keychain OS / AES-256-GCM, file 0600
- Chặn SSRF, chống DNS-rebinding
