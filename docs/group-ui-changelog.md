# 📝 Group UI — Changelog chương trình chat nhóm

<img alt="Status: on main, unreleased" src="https://img.shields.io/badge/status-on%20main%2C%20unreleased-d29922" />

> [!NOTE]
> **On the main branch, not yet released.** The group-UI features described here are on Boom's main branch and are not yet in a release; the latest release is v0.4.2. This changelog is the source for the release notes when a release containing the group-UI programme ships.

> Bản tóm tắt những gì đã thay đổi trong trải nghiệm chat nhóm của
> Boom, viết cho người dùng cuối. Toàn bộ nội dung dưới đây **đã có
> trên nhánh chính nhưng chưa phát hành** — changelog này là nguồn để
> soạn release notes khi có bản phát hành chứa chương trình group UI.
> Chi tiết kỹ thuật và bằng chứng tích hợp nằm ở
> `docs/group-ui-integration-notes.md`.

---

## Team workspace — chat nhóm thành không gian làm việc của một đội

- Chat nhóm giờ là một **không gian làm việc của đội bot**: thanh điều
  phối ở đầu trang cho thấy trưởng nhóm và trạng thái nhiệm vụ hiện
  tại, thay cho một khung chat nhóm thông thường trước đây.
- **Panel đội bền vững bên phải**: tổng quan nhóm, thẻ trưởng nhóm,
  danh sách thành viên kèm trạng thái làm việc của từng bot, và dòng
  sự kiện điều phối trực tiếp — ai đang làm gì, ai vừa bàn giao việc
  cho ai — lấy từ hoạt động thật của nhóm, không phải dữ liệu minh họa.
- Trên màn hình hẹp, panel đội thu thành ngăn kéo trượt thay vì chiếm
  chỗ khung chat.
- Tin nhắn của bot trong nhóm hiển thị **định dạng đầy đủ** (tiêu đề,
  danh sách, in đậm…) thay vì hiện ký tự thô như trước.
- Huy hiệu trưởng nhóm giờ đáng tin cậy: nhóm luôn biết đúng bot nào
  đang giữ vai trò điều phối.


---

## Tạo nhóm — wizard 4 bước

- Tạo nhóm mới đi qua **4 bước rõ ràng**: chọn thành viên → đặt tên →
  chọn trưởng nhóm → xem lại trước khi tạo.
- Bước chọn trưởng nhóm và màn hình xem lại cho thấy trước đội hình
  (thành viên, ai làm trưởng) để bạn chốt đúng ý trước khi nhóm được
  tạo — không còn tạo xong mới phát hiện chọn nhầm.


---

## DM handoff — bot bàn giao việc cho nhau

- Khi một bot nhắn riêng cho bot khác để bàn giao việc, cuộc trao đổi
  hiện thành **thẻ bàn giao riêng** ngay trong nhóm, kèm nhãn trạng
  thái dễ đọc: đang chờ, đã trả lời, quá thời gian, hoặc thất bại —
  thay cho bong bóng chat lẫn với tin nhắn thường trước đây.
- Bạn nhìn thấy được quá trình phối hợp nội bộ của đội mà không cần
  rời khỏi màn hình nhóm.


---

## Lệnh slash — giờ làm thật

- `/help` trong nhóm chỉ liệt kê **đúng các lệnh dùng được trong
  nhóm** — hết cảnh gợi ý lệnh mà nhóm không hỗ trợ.
- `/new` và `/clear` giờ **xóa thật lịch sử trò chuyện của nhóm** ở
  phía máy chủ: bắt đầu cuộc trò chuyện mới là mới thật, tải lại trang
  không còn thấy tin nhắn cũ quay lại. Nhóm và các bot trong nhóm vẫn
  được giữ nguyên; chỉ lịch sử tin nhắn (kèm biểu cảm và ảnh đính kèm)
  bị xóa.
- Khi gõ tin nhắn, khung soạn thảo **gợi ý trước ai sẽ trả lời** —
  trưởng nhóm điều phối, các bot được nhắc tên, hay cả nhóm — và cảnh
  báo khi tên bạn nhắc tới sẽ không được tính đến ở chế độ gửi hiện
  tại, để bạn không gửi nhầm kỳ vọng.
- Gợi ý nhắc tên (`@`) trong khung soạn thảo rõ ràng và thân thiện hơn
  với bàn phím và trình đọc màn hình.


---

## Onboarding — nhóm trống cũng biết bắt đầu từ đâu

- Mở một nhóm chưa có tin nhắn nào, bạn được **hướng dẫn bắt đầu**:
  giới thiệu đội hình và các câu mẫu để thử — bấm vào câu mẫu là câu
  đó được điền sẵn vào khung soạn thảo, bạn toàn quyền sửa hoặc không
  gửi.
- Các màn hình trống khác trong ứng dụng cũng được làm gọn và nhất
  quán hơn.


---

## Giao diện, tiếp cận và đa ngôn ngữ

- **Chủ đề sáng** được chăm lại trên toàn bộ bề mặt nhóm và thanh
  bên, và chủ đề bạn đã chọn được áp dụng ngay từ lúc mở ứng dụng —
  không còn chớp qua giao diện tối rồi mới đổi.
- Cải thiện **khả năng tiếp cận**: hộp thoại giữ tiêu điểm (focus) đúng cách và
  trả lại vị trí cũ khi đóng, hỗ trợ người dùng giảm chuyển động và
  độ tương phản cao, vùng bấm đủ lớn trên màn hình cảm ứng.
- Thanh bên hiển thị nhóm đầy đủ hơn: ảnh đại diện các thành viên,
  dấu trưởng nhóm, và xem trước tin nhắn gần nhất.
- **Đa ngôn ngữ**: toàn bộ giao diện nhóm có đủ ở 8 ngôn ngữ với độ
  bao phủ khóa dịch ngang nhau; sửa lỗi hiển thị thời gian hoạt động
  gần nhất ở 7 ngôn ngữ.
- Kế hoạch làm việc của bot trong nhóm hiển thị thêm trạng thái **bị
  chặn** khi một bước không thể tiếp tục, và phần suy luận trực tiếp
  phản ánh đúng trạng thái thật của lượt trả lời.

---

## Đợt 2 — (khung chờ, chưa tích hợp)

_Mục này cố ý để trống kết quả: đợt 2 chưa được tích hợp. Khi từng
hạng mục hoàn thành và lên nhánh chính, điền dòng changelog tương ứng
vào đây theo cùng giọng văn như trên._

- [ ] Quyết định bề mặt quản lý nhóm: gắn lại vào ứng dụng hoặc gỡ bỏ hẳn.
- [ ] Đổi tên nhóm.
- [ ] Kế hoạch và diễn biến làm việc của bot còn nguyên sau khi tải lại trang.
- [ ] Xem trước nhóm ở thanh bên nhẹ hơn, không tải toàn bộ lịch sử.
- [ ] Dịch ghép câu được thay bằng câu nguyên vẹn ở các ngôn ngữ có trật tự từ khác tiếng Anh.
- [ ] Bộ ảnh chụp màn hình chuẩn để đối chiếu hồi quy giao diện nhóm.
- [ ] Quyết định bề mặt quản lý kênh: gắn lại hoặc gỡ bỏ hẳn.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Boom README</a></sub></p>
