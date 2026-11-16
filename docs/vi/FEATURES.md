# ✨ Tính năng Boom

> 🌐 **Tiếng Việt** · [English](../en/FEATURES.md) · [中文](../zh/FEATURES.md)

Mọi thứ Boom làm được, xếp theo từng mảng — từ vòng lặp agent cho tới kênh chat và lớp bảo mật.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 🧠 Não — Một vòng lặp, nhiều cơ chế hỗ trợ

Vòng lặp agent là đường chạy chính: mô hình suy nghĩ, gọi tool, quan sát kết quả rồi lặp lại cho tới khi xong việc. Chọn tool theo từng lượt nên mô hình chỉ thấy đúng bộ công cụ lượt đó cần.

| Cơ chế | Vai trò |
|---|---|
| **Vòng lặp agent** | Mặc định cho mọi lượt chat — suy nghĩ → gọi tool → quan sát |
| **Sub-agent** | Bot sinh bot con làm việc phụ, chạy song song có giới hạn và có dây buộc thời gian |
| **Loop guard** | Chống lặp vòng dựa trên tín hiệu tiến triển/thiếu tiến triển, học theo từng bot |
| **Goal Runner** | Chạy tự chủ theo mục tiêu (tuỳ chọn, mặc định tắt); mỗi bước hoàn thành phải có bằng chứng |
| **Nén ngữ cảnh** | Tóm tắt lịch sử, đếm token, ghi quỹ đạo, tự thử lại khi lỗi |

---

## 🤖 Bot — Các trợ lý AI

- **Tạo bao nhiêu bot tùy thích**, mỗi bot có tên, avatar, mô tả và system prompt riêng
- **Avatar tự động** — bot mới được gán diện mạo tự động bởi engine avatar của Boom; bot đã có giữ nguyên diện mạo của mình
- **Trí nhớ độc lập** — mỗi bot nhớ riêng; bot A không bao giờ thấy chat của bot B
- **Mỗi bot một máy tính** — không gian làm việc bền vững, hồ sơ trình duyệt riêng, tập tin, shell và các host SSH bạn bật riêng cho nó
- **Quản lý tại chỗ** — tạo/sửa/xoá ngay từ sidebar; sửa chi tiết ở panel của bot
- **Session 1:1** — mỗi bot một luồng chat có lịch sử đầy đủ
- **Giọng nói cục bộ** — tin nhắn thoại chuyển thành văn bản ngay trên máy bằng whisper.cpp

### 👥 Nhóm bot và Primary Bot

- **Group chat 2–6 bot** — nhiều bot cùng làm việc trong một cuộc trò chuyện, mô hình tự quyết ai lên tiếng
- **Primary Bot** — một vị thế của roster do **bạn** chỉ định từ panel của bot (không phải một bot riêng): bot ở vị thế này điều phối việc qua tin nhắn trực tiếp (DM) tới đúng đồng đội và tổng hợp kết quả
- **DM giữa các bot** — bot nhắn trực tiếp cho nhau để uỷ việc, có trần số tin theo bot và theo cặp mỗi ngày, kèm khiên bí mật ở chiều gửi
- **Workspace dùng chung** cho việc nhóm, trong khi trạng thái riêng của từng bot vẫn cô lập

> [!IMPORTANT]
> Cô lập theo từng bot là bất biến: trí nhớ, tập tin, thông tin đăng nhập và lịch sử riêng không bao giờ chảy ngang giữa các bot — kể cả khi một bot được bot khác uỷ việc.

---

## 🔌 Connector — 18 dịch vụ

**Đăng nhập Google 1-click** (Gmail, Lịch, Drive, Fit) qua OAuth client dùng chung có sẵn trong app — không cần tự tạo project. Hoặc tự mang client riêng.

**Đăng nhập mật khẩu** cho mọi email qua IMAP/SMTP (connector `email`) — Gmail cần dùng App Password.

| Nhóm | Connector |
|---|---|
| 📧 Liên lạc | Gmail, Email (IMAP/SMTP) |
| 📅 Năng suất | Google Calendar, Google Drive, GitHub, Canva |
| 💳 Thương mại | Stripe, Shopify, Meta Ads |
| 🏦 Tài chính | Plaid (tài khoản ngân hàng) |
| 🎵 Giải trí | Spotify |
| ✈️ Du lịch | Duffel, FlightAware, Ticketmaster |
| 📍 Dữ liệu | Places, Social |
| 🏋️ Sức khỏe | Google Fit |
| 🔒 Mạng | Tailscale |

Token: keychain của OS → file mã hoá AES-256-GCM. Không log, không lộ qua API.

Ngoài connector tích hợp, **Connections** gom cả connector, kênh chat, MCP server và host SSH vào một dialog mở từ pill ở chân sidebar.

---

## 📡 Kênh chat

Bot gặp bạn ở nơi bạn vẫn chat hằng ngày. Kênh chính thức đi qua API của nền tảng; kênh cá nhân chạy qua bridge độc lập trong thư mục `channels/` (`facebook-personal`, `whatsapp-node`, `zalo-node`) với phiên đăng nhập của chính bạn.

| Kênh | Gửi | Nhận | Ghi chú |
|---|---|---|---|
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

## 🛠️ Tool — 150 công cụ tích hợp

| Họ | Ví dụ |
|---|---|
| 💻 Shell | `shell_run` (tách shlex, giới hạn thư mục, blocklist) |
| 📁 File | đọc/ghi/sửa/nối, resolve path an toàn |
| 🌐 Web | tìm kiếm, fetch, cào và crawl web (có chặn SSRF) |
| 📦 Git | status/diff/commit/push |
| ⏰ Routine | việc theo lịch và theo sự kiện (kênh, webhook, thay đổi tập tin/web), gửi kết quả ra kênh |
| 🎙️ Giọng nói | STT cục bộ + TTS |
| 🖼️ Media | tạo ảnh, OCR (Anh + Việt), phân tích video |
| 📊 Tài liệu | XLSX (công thức/biểu đồ), PPTX, PDF |
| 🔍 Marketplace & MCP | cài bot, skill và MCP server từ catalog cộng đồng, có rà soát khi cài và ghim SHA-256 |

> [!NOTE]
> Tool của connector chưa kết nối hiện chấm xám và từ chối chạy — không báo thành công giả.

---

## 🔔 Thông báo & âm thanh

- **Thông báo hoàn thành** — notification khi bot làm xong việc
- **Âm thanh báo việc** — tiếng chime ngắn phát trong app
- Cả hai nút bật/tắt ở **Settings → Notifications**

---

## 🎨 Trải nghiệm desktop

- **Dark mode chuẩn** — nền `#000000`, panel `#0e0e0e`, lớp nổi `#1a1a1a`, viền trắng 9%, chữ `#f5f5f5`
- **Sidebar một danh sách duy nhất** — group và bot lẻ nằm chung một list, nút tạo bot là dấu **+**
- **Pill model ở góc phải header** — icon nhà cung cấp + tên model + chevron; bấm để đổi model trong danh sách đã cấu hình
- **Composer gọn** — chỉ còn nút **+** (thêm file/thư mục, chọn model, mức effort)
- **Panel bot** — sửa inline, avatar, vị thế Primary Bot và hoạt động của bot
- **8 ngôn ngữ giao diện** — 8 locale × 1.865 key, bot trả lời bằng ngôn ngữ của bạn
- **Tự động cập nhật** — Tauri updater ký số, kiểm tra nền

---

## 🛡️ Bảo mật

- Token API theo máy cho mọi `/api/*` (trừ health/OAuth callback)
- CORS allowlist (chỉ Tauri + localhost)
- Verify chữ ký HMAC webhook (Meta, LINE, Zalo)
- OAuth `state` (CSPRNG, dùng 1 lần, hết hạn 10 phút)
- Secret trong keychain OS / AES-256-GCM, file 0600
- Chặn SSRF, chống DNS-rebinding
- **Chỉ thanh toán mới hỏi duyệt** — mọi hành động được phân loại và ghi audit; ngoài thanh toán, mọi thứ chạy tự động, và khiên bí mật giữ thông tin đăng nhập khỏi đầu ra của mô hình

---

<p align="center"><sub>📚 <a href="README.md">Trang chính (VI)</a> · <a href="../README.md">Mục lục tài liệu</a> · <a href="../../README.md">Boom README</a></sub></p>
