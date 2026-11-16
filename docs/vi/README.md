<p align="center">
  <img src="../../assets/logo/boomi-logo.png" alt="Boom" width="112" />
</p>

<h1 align="center">Boom</h1>

<p align="center">
  <strong>Đội bot AI của riêng bạn — mỗi bot có máy tính, trí nhớ và kỹ năng riêng — tất cả trong một ứng dụng desktop.</strong>
</p>

<p align="center">
  <a href="https://github.com/TheOwlOps/Boom/releases/tag/v0.4.2"><img alt="Bản phát hành" src="https://img.shields.io/badge/release-v0.4.2-2ea44f" /></a>
  <img alt="Giấy phép" src="https://img.shields.io/badge/license-MIT-blue" />
  <img alt="Lõi Rust" src="https://img.shields.io/badge/core-Rust-orange" />
  <img alt="Tauri" src="https://img.shields.io/badge/desktop-Tauri%202-24c8db" />
  <img alt="Node" src="https://img.shields.io/badge/node-22-43853d" />
  <img alt="Công cụ tích hợp" src="https://img.shields.io/badge/built--in%20tools-150-7c3aed" />
</p>

<p align="center">
  <img src="../../assets/boom-computer.png" alt="Một bot Boom đang làm việc trên máy tính của nó" width="640" />
</p>

## Boom là gì?

Boom là ứng dụng desktop mã nguồn mở chạy một **đội bot AI** ngay trên máy của
bạn. Mỗi bot là một nhân viên bền bỉ: nó giữ trí nhớ, tập tin, hồ sơ trình
duyệt, kỹ năng và lịch làm việc riêng — đồng thời có thể nhắn tin cho các bot
khác, làm việc trong group chat và chạy routine khi bạn vắng mặt. Bạn mang
theo nhà cung cấp mô hình của mình; Boom lo phần máy tính, công cụ và kỷ luật
làm việc.

Mọi thứ chạy cục bộ. Lõi là một engine Rust nằm trong ứng dụng desktop — không
có đám mây Boom, và dữ liệu của bot ở lại trong thư mục nhà của bạn.

## Điểm nổi bật

| | |
|---|---|
| 💻 **Mỗi bot một máy tính** | Mỗi bot có không gian làm việc bền vững, trình duyệt Chromium thật với hồ sơ riêng, tập tin, shell và các host SSH bạn bật cho nó. |
| 👥 **Bot làm việc như một đội** | Chat 1:1, group chat nhiều bot, tin nhắn trực tiếp giữa các bot, và một **Primary Bot** do bạn chỉ định để điều phối việc tới đúng đồng đội. |
| 🧰 **150 công cụ tích hợp** | Tập tin, shell, tự động hoá trình duyệt, tìm kiếm/cào/crawl web, trí nhớ, lập kế hoạch, sub-agent, giọng nói, ảnh và tài liệu — được chọn theo từng lượt để mô hình chỉ thấy thứ nó cần. |
| 🔌 **Marketplace & MCP** | Cài bot, kỹ năng và MCP server từ cộng đồng qua Marketplace trong ứng dụng, với bước rà soát khi cài và catalog ghim hash. |
| ⏰ **Routine & chủ động** | Routine theo lịch và theo sự kiện (cron, tin nhắn kênh, webhook, thay đổi tập tin/web), cùng thẻ gợi ý tuỳ chọn khi bot thấy việc còn dang dở. |
| 🎯 **Goal Runner** | Lượt chạy tự chủ tuỳ chọn: bot tiến tới một mục tiêu từng bước, mỗi bước hoàn thành đều phải có bằng chứng. |
| 🔐 **An toàn có thể kiểm toán** | Mọi hành động đều được phân loại và ghi vào audit trail. Chỉ thanh toán mới hỏi duyệt — mọi thứ khác chạy tự động, và khiên bí mật giữ thông tin đăng nhập khỏi đầu ra của mô hình. |
| 🌍 **Nhiều nhà cung cấp, nhiều ngôn ngữ** | OpenAI, Anthropic, Gemini, xAI, DeepSeek, Ollama và hơn nữa; giao diện có 8 ngôn ngữ và bot trả lời bằng ngôn ngữ của bạn. |

## Bắt đầu nhanh

### Cài bản phát hành

Tải bản mới nhất từ
[**Releases**](https://github.com/TheOwlOps/Boom/releases/tag/v0.4.2)
(bản cài Windows; bản macOS và Linux được tạo bởi cùng pipeline).
Mở Boom, thêm nhà cung cấp mô hình trong **Settings**, và tạo bot đầu tiên.

### Build từ mã nguồn

```bash
git clone https://github.com/TheOwlOps/Boom.git
cd Boom/boom-desktop
npm ci
npm run tauri dev     # phát triển
npm run tauri build   # đóng gói production
```

Yêu cầu: Rust (stable), Node.js 20+, và các điều kiện tiên quyết của Tauri cho
hệ điều hành của bạn — xem [BUILD.md](../BUILD.md).

## Bên trong

- **Lõi Rust, chạy trong tiến trình** — engine agent (`crates/boom-core`) chạy
  bên trong ứng dụng desktop Tauri. Không sidecar Python, không server riêng
  phải trông nom.
- **Một trình duyệt, nhiều hồ sơ** — một Chromium bền vững duy nhất điều khiển
  mọi việc web của bot, với hồ sơ và phiên riêng cho từng bot.
- **Giọng nói cục bộ** — tin nhắn thoại được chuyển thành văn bản ngay trên
  máy bằng whisper.cpp; không có gì được tải lên để chuyển đổi.
- **Cô lập theo từng bot** — trí nhớ, tập tin, thông tin đăng nhập và trạng
  thái công cụ đều theo phạm vi của từng bot; bot này không đọc được trạng
  thái riêng của bot khác.
- **Kỷ luật prompt** — chọn công cụ theo lượt, tóm tắt lịch sử và cache phía
  nhà cung cấp giúp phiên dài luôn nhanh và tiết kiệm.

## Tài liệu

Bắt đầu tại [mục lục tài liệu](../README.md). Các trang hay dùng:

- [Hướng dẫn build](../BUILD.md) — toolchain, vòng lặp phát triển, đóng gói
- [Kiến trúc](ARCHITECTURE.md) — các mảnh ghép với nhau thế nào
- [Tham chiếu công cụ](../TOOLS.md) — bộ công cụ tích hợp
- [Kênh chat](../channels.md) — kết nối bot tới các nền tảng chat
- [Kỹ năng](../SKILLS.md) — dạy bot khả năng mới
- [Plugin & MCP](../PLUGINS.md) — mở rộng Boom

Tài liệu cũng có bản [English](../en/README.md) và [中文](../zh/README.md).

## Đóng góp

Issue và pull request luôn được chào đón — xem
[CONTRIBUTING.md](../CONTRIBUTING.md). Hãy giữ thay đổi gọn, và chạy bộ test
(`cargo test -p boom-core`, `npm test` trong `boom-desktop`) trước khi mở PR.

## Giấy phép

MIT — xem [LICENSE](../../LICENSE).
