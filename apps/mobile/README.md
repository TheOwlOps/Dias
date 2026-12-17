# 📱 Dias Mobile (PWA)

<img alt="Area: mobile" src="https://img.shields.io/badge/area-mobile-24c8db" /> <img alt="Status: current" src="https://img.shields.io/badge/status-current-2ea44f" />

Giao diện mobile gọn nhẹ cho Dias: chat, xem trạng thái, xem logs.
**Không dependency, không build step** — HTML + CSS + vanilla JS thuần.

> [!NOTE]
> Thư mục này còn chứa app Android native ở `android/` (Kotlin +
> Jetpack Compose). File README này chỉ mô tả bản PWA ở thư mục gốc.

## Chạy thử (2 phút)

```bash
cd apps/mobile
python3 -m http.server 8080
```

Mở trên điện thoại (cùng Wi-Fi với máy chạy lệnh trên):

```
http://<IP-máy-tính>:8080
```

VD máy tính có IP `192.168.1.10` → mở `http://192.168.1.10:8080` trên điện thoại.

**Add to Home Screen:** mở bằng Chrome (Android) → menu ⋮ → *Add to Home screen*;
Safari (iOS) → nút Share → *Add to Home Screen*. App sẽ mở ở chế độ standalone,
có icon Dias.

## Trỏ app tới API của Dias

Sửa **1 biến duy nhất** ở đầu thẻ `<script>` trong `index.html`:

```js
const API_BASE = "";                       // cùng origin (mặc định)
const API_BASE = "http://192.168.1.10:18080"; // trỏ thẳng tới máy chạy API
```

> [!WARNING]
> **Giới hạn hiện tại — đọc trước khi dùng từ điện thoại.** API của Dias
> core chỉ bind `127.0.0.1:18080` (đổi cổng bằng `DIAS_API_PORT`) và bắt
> buộc token của bản cài (`$DIAS_HOME/.api_token`) trên mọi request.
> Bản PWA này **chưa có cơ chế gửi token**, và điện thoại cũng không với
> tới được một API chỉ bind loopback trên máy khác. Vì vậy PWA hiện dùng
> được khi API được phục vụ **cùng origin** qua một lớp trung gian bạn tự
> dựng trên cùng máy (reverse proxy gắn token), hoặc kèm bản self-host ở
> [`deploy/`](../../deploy/README.md). Bind loopback là lựa chọn an toàn có
> chủ đích của core, không phải lỗi của PWA.

## Các tab

| Tab | Gọi API | Ghi chú |
|-----|---------|---------|
| 💬 Chat | `POST /api/chat` `{prompt, strategy, session_id}` | 4 chiến lược: auto/react/dag/mass; session lưu ở localStorage; lịch sử 50 tin gần nhất lưu ở localStorage và khôi phục khi mở lại; 3 gợi ý lệnh mẫu khi chat trống (bấm là gửi); nút Gửi disable khi ô trống / đang chờ trả lời / mất kết nối; mất kết nối thì khóa ô nhập + báo rõ |
| 📊 Trạng thái | `GET /api/health`, `GET /api/channels/status` | Hiện đúng field API trả về (`status`, `version`, `model`) + trạng thái 8 kênh; 3 trạng thái kết nối (đang kiểm tra ≤8s / đã kết nối / mất kết nối) kèm lý do + nút Thử lại khi lỗi; lỗi kênh hiện kèm lý do (VD: HTTP 401 — cần token) |
| 🖥️ Logs | `GET /api/logs` (5s/lần) | Endpoint **có trong core hiện tại** (bộ nhớ log, tối đa 200 dòng); gateway cũ trả 404 → tab báo rõ + dừng tự làm mới; nút Tải lại thủ công; lỗi giống nhau chỉ ghi 1 dòng; xem log khi 404: trực tiếp output của tiến trình gateway trên máy chạy nó (không có file log riêng) |

Chấm tròn + chữ ở header ping `GET /api/health` mỗi 15s: xanh + "Đã kết nối", đỏ + "Mất kết nối", vàng + "Đang kiểm tra…".

## Cấu trúc

```
apps/mobile/
├── index.html      # toàn bộ UI của PWA (1 file)
├── manifest.json   # PWA manifest: name "Dias Mobile", theme dark, standalone
├── sw.js           # service worker: cache app shell, offline fallback
├── icons/          # icon 192/512 + maskable
├── android/        # app Android native (Kotlin + Jetpack Compose)
└── README.md       # file này
```

## Trung thực dữ liệu

App tuân thủ nguyên tắc của Dias: **không bịa dữ liệu**. API không có
uptime / số tools / số skills / logs — app hiển thị đúng những gì API trả về
và ghi chú rõ chỗ còn thiếu, thay vì vẽ số giả cho đẹp.

---

<p align="center"><sub>📚 <a href="../../docs/README.md">Documentation index</a> · <a href="../../README.md">Dias README</a></sub></p>
