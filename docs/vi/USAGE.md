# 🚀 Hướng dẫn dùng Boom

> 🌐 **Tiếng Việt** · [English](../en/USAGE.md) · [中文](../zh/USAGE.md)

Dùng Boom mỗi ngày: chat, quản lý bot, làm việc nhóm, kết nối dịch vụ và hẹn giờ cho bot làm việc thay bạn.

<img alt="Area: guides" src="https://img.shields.io/badge/area-guides-2ea44f" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

---

## 💬 Chat

1. Chọn bot ở sidebar trái (hoặc bấm **+** tạo mới)
2. Nhập tin nhắn — pill model ở **góc phải header** hiện icon provider + tên model đang dùng; bấm vào để đổi ngay trong danh sách model đã cấu hình, không cần vào Settings
3. Trong khung nhập, nút **+** mở thêm file/thư mục và chọn mức effort cho lượt

### Phím tắt

| Phím | Làm gì |
|---|---|
| `Enter` | Gửi |
| `Shift+Enter` | Xuống dòng |
| `Esc` | Huỷ sửa inline / đóng dropdown |

---

## 🤖 Quản lý bot

| Ở đâu | Làm được gì |
|---|---|
| **Sidebar** | Dấu `+` trần → Chat mới / Tạo bot / Tạo nhóm bot · double-click để đổi tên · hover ✕ để xoá |
| **Panel của bot** | Bấm vào bot → sửa tên, mô tả, system prompt **ngay tại chỗ** (✎ → ✓), đặt/gỡ vị thế Primary Bot |
| **Settings** | Chỉ giữ cấu hình hệ thống và provider — quản lý bot nằm ở sidebar + panel |

> [!NOTE]
> Sidebar là một danh sách duy nhất cho cả group lẫn bot lẻ — không chia mục riêng.

---

## 👥 Nhóm bot

1. Sidebar **+** → **Create bot group**
2. Thêm 2–6 bot vào nhóm
3. Chat trong group — các bot tự phối hợp, bot nào lên tiếng do ngữ cảnh quyết định
4. File dùng chung nằm ở `$BOOM_HOME/workspace/`

Để điều phối việc trên toàn roster, đặt một bot làm **Primary Bot** từ panel của bot đó: Primary nhận việc từ bạn qua chat riêng rồi uỷ việc qua DM tới đúng bot chuyên trách và tổng hợp kết quả về cho bạn.

---

## 🔌 Kết nối dịch vụ

Bấm **pill Connections ở chân sidebar** để mở dialog Connections — nơi gom connector, kênh chat, MCP server và host SSH:

- **Google** (Gmail/Lịch/Drive/Fit): nút 1-click → xong
- **Email**: nhập địa chỉ + App Password → đăng nhập IMAP thật để verify trước khi lưu
- **GitHub / Spotify / Stripe…**: OAuth hoặc API key theo hướng dẫn trên từng thẻ

> [!TIP]
> Chấm xám nghĩa là *chưa kết nối* — tool của dịch vụ đó từ chối chạy cho tới khi bạn kết nối.

Tab Marketplace ở sidebar đã thu thành **nút mở dialog** — cài bot, skill và MCP server từ catalog cộng đồng ngay trong dialog đó.

---

## 📡 Kết nối kênh

Cũng trong dialog **Connections**, ở phần kênh chat:

| Kênh | Cần gì |
|---|---|
| Telegram | Token bot từ [@BotFather](https://t.me/BotFather) |
| Discord | Token bot + bật Message Content Intent |
| Messenger | Facebook App + Page (OAuth có sẵn) |
| Zalo Personal | Quét QR ở panel bridge |

---

## ⏰ Việc hẹn giờ và routine

Cứ bảo bot: *"Nhắc anh mỗi sáng thứ 2–6 lúc 9h check email"* — bot tự tạo routine. Routine chạy theo lịch hoặc theo sự kiện (tin nhắn kênh, webhook, thay đổi tập tin/web) và có thể **gửi kết quả ra kênh** (`deliver_to`).

---

## 🎯 Mẹo pro

- **Đổi model giữa chừng** bằng pill ở header — đổi provider/model mà không mất ngữ cảnh
- **Trí nhớ mỗi bot** là tự động — bot nào nhớ chuyện của bot đó
- **Dark mode** là chuẩn giao diện của Boom; tuỳ chọn hiển thị nằm ở Settings → Appearance
- **Check cập nhật** ở Settings → About (updater ký số)

---

<p align="center"><sub>📚 <a href="README.md">Trang chính (VI)</a> · <a href="../README.md">Mục lục tài liệu</a> · <a href="../../README.md">Boom README</a></sub></p>
