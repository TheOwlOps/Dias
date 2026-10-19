# 🚀 Hướng dẫn dùng Boom (Tiếng Việt)

> 🌐 **Tiếng Việt** · [English](../en/USAGE.md) · [中文](../zh/USAGE.md)

## 💬 Chat

1. Chọn bot ở sidebar trái (hoặc bấm **+** tạo mới)
2. Nhập tin nhắn — pill ⚡ hiện **provider + model** đang dùng; bấm vào để chuyển ngay không cần vào Settings
3. Lúc bot nghĩ, anh sẽ thấy các dòng trạng thái vui (*"Để em nghĩ chút…"*, *"Đang lục tung dữ liệu…"*)

### Phím tắt

| Phím | Làm gì |
|----------|--------|
| `Enter` | Gửi |
| `Shift+Enter` | Xuống dòng |
| `Esc` | Hủy sửa inline / đóng dropdown |

---

## 🤖 Quản lý bot

| Ở đâu | Làm được gì |
|-------|-------------|
| **Sidebar** | `+` → Chat mới / Tạo bot / Tạo nhóm bot · double-click để đổi tên · hover ✕ để xóa |
| **Panel phải** | Bấm vào bot → sửa tên, mô tả, system prompt **ngay tại chỗ** (✎ → ✓) |
| **Settings** | Đã bỏ — quản lý bot hoàn toàn ở sidebar + panel |

## 👥 Nhóm bot

1. Sidebar **+** → **Create bot group**
2. Thêm 2–6 bot, đặt 1 bot **👑 Chief-of-Staff**
3. Chat — chief điều phối, các bot bàn giao việc bằng `[HANDOFF:@name]`
4. File dùng chung nằm ở `$BOOM_HOME/workspace/`

---

## 🔌 Kết nối dịch vụ

**Settings → Tools** — mỗi connector là 1 thẻ thân thiện (không còn tên snake_case đáng sợ):

- **Google** (Gmail/Lịch/Drive/Fit): nút xanh 1-click → xong
- **Email**: nhập địa chỉ + App Password → đăng nhập IMAP thật để verify trước khi lưu
- **GitHub / Spotify / Stripe…**: OAuth hoặc API key theo hướng dẫn trên thẻ

Chấm xám = *chưa kết nối* — tool của nó từ chối chạy cho tới khi anh kết nối.

## 📡 Kết nối kênh

**Settings → Tools → mục Channels** (hoặc các thẻ kênh):

| Kênh | Cần gì |
|---------|---------------|
| Telegram | Token bot từ [@BotFather](https://t.me/BotFather) |
| Discord | Token bot + bật Message Content Intent |
| Messenger | Facebook App + Page (OAuth có sẵn) |
| Zalo Personal | Quét QR ở panel bridge |

---

## ⏰ Việc hẹn giờ (cron)

Cứ bảo bot: *"Nhắc anh mỗi sáng thứ 2–6 lúc 9h check email"* — hoặc tạo job bằng code. Job có thể **gửi kết quả ra kênh** (`deliver_to`).

## 🎯 Mẹo pro

- **Đổi model giữa chừng** bằng pill trong khung nhập — so GPT-5.5 với Claude mà không mất ngữ cảnh
- **Trí nhớ mỗi bot** là tự động — bot nào nhớ chuyện của bot đó
- **Dark/light mode** ở Settings → Appearance; mặc định theo OS
- **Check cập nhật** ở Settings → About (updater ký số)
