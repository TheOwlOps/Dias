# ✅ Checklist nghiệm thu giao diện Group Bot — chuẩn enterprise

Checklist nghiệm thu (acceptance checklist) cho giao diện nhóm bot của Dias Desktop: mỗi dòng là một tiêu chí kiểm chứng được, kèm cách kiểm chứng và trạng thái đọc tĩnh tại thời điểm viết.

> **Phạm vi:** giao diện nhóm bot (bot group / team workspace) của Dias Desktop
> (`dias-desktop/`): sidebar danh sách group, tạo nhóm, quản lý nhóm, group chat
> workspace, composer, trạng thái stream, empty/onboarding, i18n, accessibility,
> responsive, light theme và hiệu năng render.
>
> **Cách dùng:** mỗi dòng là một tiêu chí nghiệm thu dạng checkbox. Tích `[x]`
> khi đã kiểm chứng **ở đúng cột "Cách kiểm chứng"** và đạt ngưỡng ghi trong
> tiêu chí. Cột "Trạng thái tĩnh" chỉ là kết quả đọc code tại thời điểm viết —
> **không thay thế** kiểm chứng runtime; mục nào ghi `Cần kiểm chứng runtime`
> thì chỉ được tích khi đã chạy app thật và quan sát đúng như mô tả.
>
> **Mẫu pattern tham chiếu:** checklist này học *pattern UX* của các team-chat
> nhiều agent (command header, inspector bền vững, roster theo trạng thái làm
> việc, feed điều phối) ở mức mô tả hành vi. Không sao chép mã nguồn, văn bản
> hay tài sản của bất kỳ sản phẩm bên thứ ba nào.
>
> **Nền tảng thiết kế bắt buộc (áp cho mọi mục):**
>
> | Hạng mục | Chuẩn Dias | Nguồn |
> |---|---|---|
> | Bảng màu | Monochrome xám–đen, chỉ dùng token: `--bg`, `--surface`, `--surface-2`, `--border`, `--text`, `--muted`, `--accent` (+ `--accent-hover`, `--success`, `--warning`, `--danger` vẫn là sắc xám) | `dias-desktop/src/tokens/theme.css` |
> | Token dark (mặc định) | `--bg #1a1a1a`, `--surface #1e1e1e`, `--surface-2 #262626`, `--border rgba(255,255,255,0.08)`, `--text #fafafa`, `--muted #a1a1aa`, `--accent #ffffff` | `dias-desktop/src/tokens/theme.css` |
> | Token light | `--bg #f7f7f7`, `--surface #ffffff`, `--surface-2 #ededed`, `--border rgba(0,0,0,0.1)`, `--text #0d0d0d`, `--muted #6f6f6f`, `--accent #0d0d0d` | `dias-desktop/src/tokens/theme.css` (`[data-theme="light"]`) |
> | Font hiển thị (display) | **Outfit** 600/700 — `--font-display` | `dias-desktop/src/tokens/theme.css`, `dias-desktop/index.html` |
> | Font nội dung (body) | **Work Sans** 400/500/600 — `--font-body` | `dias-desktop/src/tokens/theme.css`, `dias-desktop/index.html` |
> | Font mono | JetBrains Mono 400/500 — `--font-mono` | `dias-desktop/src/tokens/theme.css` |
> | Header chuẩn dự án | **48px** (`.tc-header`: `height/min-height: 48px`) | `dias-desktop/src/styles/teamchat.css` |
> | Group command header | **60px** (`.group-command-header`: `height/min-height: 60px`, ghi đè header chuẩn) | `dias-desktop/src/styles/teamchat.css` |
> | Bo góc | `--radius-card: 10px`, `--radius-control: 8px`, `--radius-pill: 999px`; composer group nổi dùng `border-radius: 22px`, inspector card `18px`–`20px` | `dias-desktop/src/tokens/theme.css`, `dias-desktop/src/styles/teamchat.css` |
>
> **Chú thích trạng thái tĩnh:**
> `ĐẠT (tĩnh)` = code hiện tại đã thể hiện đúng tiêu chí khi đọc tĩnh ·
> `MỘT PHẦN` = có một phần, còn thiếu điểm nêu trong tiêu chí ·
> `CHƯA CÓ` = không tìm thấy trong code hiện tại ·
> `Cần kiểm chứng runtime` = đọc tĩnh không kết luận được, phải chạy app.

## Bản đồ surface (đối chiếu trước khi nghiệm thu)

| Surface | File chính | CSS / lib đi kèm |
|---|---|---|
| Sidebar — hàng group + rail thu gọn | `dias-desktop/src/components/Sidebar.tsx` (`GroupRow`) | `dias-desktop/src/components/Sidebar.css`, `MemberAvatarStack` trong `dias-desktop/src/components/BotGroupManager.tsx` |
| Tạo nhóm | `NewGroupModal` trong `dias-desktop/src/components/BotGroupManager.tsx`, mở từ `dias-desktop/src/App.tsx` | `apiCreateGroup` trong `dias-desktop/src/lib/botGroups.ts` |
| Quản lý nhóm (trang quản lý) | `BotGroupManager.tsx` (`GroupListView`, `GroupDetailView`, `DeleteGroupModal`) | `dias-desktop/src/lib/botGroups.ts` |
| Group chat workspace | `dias-desktop/src/components/GroupChatView.tsx` | `dias-desktop/src/styles/teamchat.css` (khối `.group-*`) |
| Mention / nội dung tin nhắn group | `dias-desktop/src/components/GroupMessageParts.tsx` (`MentionDropdown`, `getMentionQuery`, `GroupMessageBody`) | `.tc-mention*`, `.tc-quote` trong `teamchat.css` |
| DM handoff card | `dias-desktop/src/components/DmHandoffCard.tsx` | `.dm-handoff-*`, `.dm-status-*` trong `teamchat.css` |
| Plan / Thoughts (chat 1:1 — chuẩn đối chiếu cho group) | `dias-desktop/src/components/PlanCard.tsx`, `dias-desktop/src/components/Thoughts.tsx` | `dias-desktop/src/components/ChatView.tsx` |
| API group | `dias-desktop/src/lib/botGroups.ts` | Backend: `braining/dias-core/src/server/routes/bot_groups.rs`, route đăng ký ở `braining/dias-core/src/server/mod.rs` |
| i18n | `dias-desktop/src/lib/language.tsx` + `dias-desktop/public/locales/{vi,en,zh,ja,ko,es,fr,de}.json` | 8 locale, xem mục 8 |
| Theme | `dias-desktop/src/lib/useTheme.ts` (`data-theme` trên `<html>`) | `dias-desktop/src/tokens/theme.css` |

> **Phân biệt hai khái niệm dễ nhầm:** `GroupManager.tsx` là quản lý *channel
> group* (mute/policy lệnh theo kênh) — **không** phải quản lý bot group.
> Mọi tiêu chí "quản lý nhóm" trong tài liệu này chỉ nghiệm thu trên
> `BotGroupManager.tsx` + inspector của `GroupChatView.tsx`.

---

## 1. Sidebar — danh sách group

Surface: `Sidebar.tsx` (`GroupRow`, danh sách hợp nhất group + bot), `Sidebar.css`.

- [ ] **Một danh sách hợp nhất, không có header thừa:** group và bot lẻ nằm
  trong cùng một `role="listbox"` (nhóm group đứng trước), không xuất hiện
  tiêu đề phân đoạn kiểu "GROUPS" trong list chính.
  *Kiểm chứng:* mở app, nhìn sidebar mở rộng; kiểm tra DOM: `nav.teammate-list`
  chứa cả `GroupRow` lẫn hàng bot.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `orderedEntries` gộp `filteredGroups` +
  `filtered` trong `Sidebar.tsx`.
- [ ] **Avatar stack:** mỗi hàng group hiển thị chồng avatar member, tối đa
  5 avatar, phần dư hiển thị chip `+N`; vòng ring tách các avatar khỏi nền
  (`ring-2 ring-[var(--surface)]`), lề chồng `-8px`.
  *Kiểm chứng:* tạo group 2, 5, 6 member; đếm avatar và chip `+N` (6 member →
  5 avatar + `+1`).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `MemberAvatarStack` (`slice(0, 5)`) trong
  `BotGroupManager.tsx`, sidebar gọi với `size={40}`.
- [ ] **Kích thước avatar nhất quán:** avatar stack ở sidebar là 40px; ở group
  command header là 38px; ở inspector roster là 36px (chief card 38px).
  *Kiểm chứng:* đo bằng DevTools trên 3 surface.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `size={40}` (`Sidebar.tsx`), `size={38}`
  (header + chief card), `size={36}` (roster) trong `GroupChatView.tsx`.
- [ ] **Tên group:** hiển thị đúng `group.name`, bị cắt ellipsis khi dài,
  `title` chứa tên đầy đủ; hàng đang chọn có class `active` và
  `aria-selected="true"`.
  *Kiểm chứng:* đặt tên group > chiều rộng sidebar; hover để xem tooltip;
  chọn/bỏ chọn group.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `GroupRow` dùng `role="option"`,
  `aria-selected={active}`, `title={group.name}`.
- [ ] **Preview dòng cuối:** có preview thì hiện nội dung tin nhắn cuối
  (cắt gọn 1 dòng) + thời gian tương đối (`formatSmartTime`); chưa có tin
  nhắn thì fallback về số member (đúng số ít/số nhiều theo locale:
  `sidebar.memberSingular` / `sidebar.memberPlural`).
  *Kiểm chứng:* group mới (chưa chat) → thấy số member; gửi 1 tin → preview
  đổi thành nội dung tin + thời gian.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `previewText` trong `GroupRow`; preview lấy
  qua `getGroupPreview` (`botGroups.ts`) do `App.tsx` nạp cho từng group.
- [ ] **Chief badge ở hàng sidebar:** hàng group phải cho biết nhóm có chief
  và chief là ai (badge/pill vương miện hoặc tương đương) mà không cần mở nhóm.
  *Kiểm chứng:* đặt chief cho một group, quay lại sidebar và tìm chỉ dấu chief
  trên hàng group đó.
  *Trạng thái tĩnh:* **CHƯA CÓ** — `GroupRow` trong `Sidebar.tsx` chỉ render
  avatar stack, tên, thời gian, preview; không đọc `chief_bot_id`. Chief chỉ
  thấy được trong command header và inspector (mục 4). Đây là gap đã biết —
  chỉ tích mục này khi đã bổ sung.
- [ ] **Trạng thái hoạt động ở hàng sidebar:** khi một group đang có bot trả
  lời (stream), hàng group tương ứng phải có chỉ dấu đang hoạt động phân biệt
  được với trạng thái nghỉ.
  *Kiểm chứng:* mở group A, gửi tin; trong lúc stream, nhìn hàng group A ở
  sidebar (không nhìn vào vùng chat).
  *Trạng thái tĩnh:* **CHƯA CÓ** — `GroupRow` không nhận tín hiệu stream/
  working nào; trạng thái live chỉ tồn tại bên trong `GroupChatView.tsx`.
- [ ] **Tìm kiếm lọc được group:** gõ vào ô search sidebar lọc cả group theo
  tên (không phân biệt hoa/thường), độc lập với lọc bot.
  *Kiểm chứng:* gõ một phần tên group → chỉ còn group khớp (+ bot khớp nếu có).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `filteredGroups` lọc `g.name.toLowerCase()`.
- [ ] **Skeleton khi tải:** lúc `loadingGroups`, hiện 2 hàng skeleton
  (avatar tròn 40px + 2 dòng) và `aria-busy="true"` trên list; không nháy
  layout khi dữ liệu thật về.
  *Kiểm chứng:* reload app với backend chậm (throttle network) và quan sát.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về skeleton/`aria-busy`; độ nháy layout:
  Cần kiểm chứng runtime.
- [ ] **Kéo thả sắp xếp:** kéo một hàng group đổi thứ tự trong list hợp nhất,
  thứ tự được lưu (API sidebar order) và giữ nguyên sau reload; kéo thả bị
  tắt trong lúc đang search.
  *Kiểm chứng:* kéo, reload trang, so thứ tự; thử kéo khi đang có query search.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — logic drag + `getSidebarOrder`/
  `setSidebarOrder` trong `Sidebar.tsx`, `dragEnabled = query.trim() === ""`;
  tính bền sau reload: Cần kiểm chứng runtime.
- [ ] **Chế độ thu gọn (rail 68px):** sidebar thu gọn hiện rail group bằng nút
  icon `Users` 36px (không phải avatar stack), group đang chọn có `active`,
  `aria-label` + `title` là tên group.
  *Kiểm chứng:* bấm thu gọn sidebar, kiểm tra rail; hover từng nút.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — khối `.teammate-rail` trong `Sidebar.tsx`.
  Lưu ý khi nghiệm thu: rail **không** hiển thị avatar stack/chief — đừng
  đòi hỏi parity với hàng mở rộng ở surface này.
- [ ] **Tạo group từ sidebar:** menu `+` có mục "Create group"
  (`sidebar.createGroup`, `role="menuitem"`) mở đúng `NewGroupModal`.
  *Kiểm chứng:* bấm `+` → Create group → modal tạo nhóm xuất hiện.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — menu trong `Sidebar.tsx`, `onCreateGroup`
  nối tới `NewGroupModal` ở `App.tsx`.

## 2. Tạo nhóm — wizard

Surface: `NewGroupModal` trong `BotGroupManager.tsx`. **Lưu ý kiến trúc:**
hiện tại đây là **modal một màn hình duy nhất, không phải wizard nhiều bước**.
Các tiêu chí dưới đây nghiệm thu theo đúng hành vi hiện có; hai tiêu chí
chọn chief và preview đội hình là **gap đã biết** (xem trạng thái).

- [ ] **Mở modal:** modal có `role="dialog"`, `aria-modal="true"`,
  `aria-label` là tên chức năng; click ra backdrop đóng modal; nút đóng (X)
  có `aria-label` đóng.
  *Kiểm chứng:* mở modal từ sidebar và từ trang quản lý nhóm; click backdrop;
  kiểm tra thuộc tính ARIA bằng DevTools/accessibility tree.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `ModalShell` trong `BotGroupManager.tsx`.
  Riêng phím Escape: xem mục 9 (chưa có).
- [ ] **Đặt tên:** ô tên nhóm (`group.groupName`) được autofocus; để trống
  rồi bấm tạo → lỗi nội tuyến `group.nameRequired`, không gọi API.
  *Kiểm chứng:* mở modal (con trỏ phải nằm sẵn ở ô tên), bấm Create khi
  trống và khi chỉ có khoảng trắng.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `autoFocus` + kiểm tra `name.trim()` trong
  `NewGroupModal`.
- [ ] **Chọn member — cận dưới 2:** nút tạo bị `disabled` cho tới khi chọn
  đủ 2 bot (`selected.length < 2`); nhãn đếm hiển thị
  `(N selected — pick 2–6 bots)` theo key `group.sizeRule`.
  *Kiểm chứng:* chọn lần lượt 0, 1, 2 bot và quan sát nút tạo + nhãn đếm.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `NewGroupModal`.
- [ ] **Chọn member — cận trên 6:** không chọn được bot thứ 7; backend cũng
  chặn cùng giới hạn (không lách được bằng gọi API trực tiếp).
  *Kiểm chứng:* chọn đủ 6 rồi thử chọn thêm; gọi thẳng
  `POST /api/bot-groups` với 7 `bot_ids` và kỳ vọng bị từ chối.
  *Trạng thái tĩnh:* MỘT PHẦN — phía UI: `toggle` bỏ qua lặng lẽ khi đã đủ 6
  (không có thông báo "đã đủ 6" cho người dùng); phía backend: cần kiểm
  chứng runtime (route ở `braining/dias-core/src/server/routes/bot_groups.rs`).
- [ ] **Danh sách chọn member:** mỗi dòng là checkbox + avatar 24px + tên
  bot; vùng danh sách cuộn độc lập (`max-h-56 overflow-y-auto`); chưa có bot
  nào thì hiện `group.noBotsYet` thay vì danh sách trống.
  *Kiểm chứng:* mở modal với 0 bot và với >8 bot.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `NewGroupModal`.
- [ ] **Chọn chief ngay trong lúc tạo:** người tạo chọn được 1 member làm
  chief ngay trong modal, và chief đó được gửi kèm khi tạo.
  *Kiểm chứng:* tạo group và kiểm tra `chief_bot_id` của group vừa tạo.
  *Trạng thái tĩnh:* **CHƯA CÓ** — `NewGroupModal` không có control chọn
  chief; `apiCreateGroup(name, botIds)` chỉ gửi `{name, bot_ids}`
  (`botGroups.ts`). Hiện tại chief chỉ đặt được **sau** khi tạo, từ
  inspector (mục 3/4) qua `PUT /api/bot-groups/:id/chief`. Chỉ tích khi đã
  bổ sung vào luồng tạo.
- [ ] **Preview đội hình trước khi tạo:** trước khi bấm tạo, người dùng
  thấy bản xem trước đội hình đã chọn (avatar stack + danh sách tên, kèm
  chief nếu có) cập nhật theo lựa chọn.
  *Kiểm chứng:* chọn/bỏ chọn member và quan sát vùng preview.
  *Trạng thái tĩnh:* **CHƯA CÓ** — modal chỉ có nhãn đếm số lượng, không
  render `MemberAvatarStack` hay danh sách đội hình đã chọn ngoài chính
  các checkbox. Gap đã biết — chỉ tích khi đã bổ sung.
- [ ] **Trạng thái gửi:** khi đang tạo, cả hai nút bị vô hiệu, nút chính
  hiện `group.creating`; lỗi từ server hiện nội tuyến trong modal
  (`group.createFailed` hoặc thông điệp server), modal không tự đóng.
  *Kiểm chứng:* tạo nhóm khi backend tắt/chậm; tạo hai nhóm trùng tên (nếu
  backend có ràng buộc).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về disable + nhãn + lỗi nội tuyến; hành vi
  với backend lỗi: Cần kiểm chứng runtime.
- [ ] **Sau khi tạo thành công:** modal đóng, group mới xuất hiện trong
  sidebar và được mở ngay vào group chat của nó.
  *Kiểm chứng:* tạo group từ `App.tsx` (luồng sidebar) và từ trang quản lý.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `App.tsx`: `onCreated` → `loadGroups()`
  rồi `setActiveGroupId(group.id)`; `BotGroupManager`: mở thẳng detail.

## 3. Quản lý nhóm — settings, chief, members, danger zone

Surface: inspector trong `GroupChatView.tsx` (quản lý tại chỗ) và
`BotGroupManager.tsx` (`GroupDetailView`, trang quản lý). **Không có trang
Settings riêng cho bot group** — đừng nghiệm thu theo một surface không tồn tại.

- [ ] **Đổi tên nhóm (rename):** có control sửa tên group và lưu được.
  *Kiểm chứng:* tìm control rename trong inspector, trang quản lý và thử
  gọi API đổi tên.
  *Trạng thái tĩnh:* **CHƯA CÓ — backend chưa có API rename.** Bằng chứng:
  `botGroups.ts` không có hàm cập nhật tên; route backend chỉ có
  `POST/GET /api/bot-groups`, `GET/DELETE /api/bot-groups/{id}`,
  `POST /api/bot-groups/{id}/bots`, `DELETE …/bots/{bot_id}`,
  `POST …/message`, `PUT …/chief`, `POST …/messages/{msg_id}/reactions`,
  `GET …/dms` (`braining/dias-core/src/server/mod.rs`). Tên group hiện là
  text tĩnh ở mọi surface. **Tiêu chí này phải để trống cho tới khi có API
  rename (đề xuất `PATCH /api/bot-groups/{id}`) + UI đi kèm — không được
  tích dựa trên rename của bot lẻ trong `Sidebar.tsx`.**
- [ ] **Đặt chief từ inspector:** member chưa phải chief có nút vương miện
  (`aria-label` dạng "Set \<tên\> as chief"); bấm xong chief đổi ngay:
  pill chief ở command header, badge `group-chief-badge` ở roster và thẻ
  coordinator cùng cập nhật; lỗi hiện qua `group.setChiefFailed`.
  *Kiểm chứng:* đổi chief 2 lần liên tiếp, đối chiếu 3 vị trí hiển thị +
  reload trang để xác nhận đã lưu (`chief_bot_id` từ `parseGroup`).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `setChief` → `apiSetGroupChief`
  (`PUT …/chief`) trong `GroupChatView.tsx`; độ bền sau reload: Cần kiểm
  chứng runtime.
- [ ] **Chief mặc định hiệu dụng:** nhóm chưa từng đặt chief vẫn chạy được
  luồng chief (backend tự suy chief hiệu dụng) và UI không vỡ khi
  `chief_bot_id` là `null` (không hiện pill/badge rỗng).
  *Kiểm chứng:* tạo nhóm mới, gửi tin ngay khi chưa đặt chief.
  *Trạng thái tĩnh:* MỘT PHẦN — UI xử lý `null` an toàn (`chief` là
  `useMemo` có thể `null`, mọi chỗ render đều có điều kiện); chief hiệu
  dụng phía backend (`effective_chief` trong `bot_groups.rs`): Cần kiểm
  chứng runtime.
- [ ] **Thêm member:** trong inspector có select "Add a bot…" + nút Add;
  bot đã ở trong nhóm không xuất hiện trong select; khi không còn bot nào
  để thêm thì cả khối thêm biến mất; trần 6 member vẫn được tôn trọng
  (hiển thị `members.length/6` ở đầu mục Members).
  *Kiểm chứng:* thêm tới khi đủ 6; kiểm tra select và con số `N/6`.
  *Trạng thái tĩnh:* MỘT PHẦN — select/nút/`N/6`/ẩn-khi-hết-bot: ĐẠT (tĩnh)
  (`addableBots`, `group-add-bot`); việc chặn thêm vượt 6 ở UI inspector
  không thấy kiểm tra tường minh khi đọc tĩnh: Cần kiểm chứng runtime
  (kể cả gọi thẳng `POST …/bots`).
- [ ] **Gỡ member:** mỗi member có nút gỡ (`UserMinus`, `aria-label` rõ
  tên); khi đang gỡ, các nút gỡ bị disable và hàng đang gỡ hiện spinner;
  gỡ chief hiện tại không làm UI kẹt ở trạng thái chief cũ.
  *Kiểm chứng:* gỡ một member thường và gỡ chính chief; reload để đối chiếu.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về nút/spinner/disable (`removingId`);
  không có hộp xác nhận trước khi gỡ — nếu chuẩn doanh nghiệp của đợt
  nghiệm thu yêu cầu xác nhận, ghi nhận đây là thiếu sót thay vì tích.
  Hành vi chief sau khi bị gỡ: Cần kiểm chứng runtime.
- [ ] **Danger zone — xoá nhóm:** thao tác xoá nằm ở vị trí tách biệt và
  luôn qua modal xác nhận nêu rõ: tên nhóm, lịch sử hội thoại bị xoá, bot
  được giữ lại, **không hoàn tác được** (`group.deleteGroupSuffix`); nút
  xác nhận có trạng thái `group.deleting`; lỗi xoá hiện trong modal.
  *Kiểm chứng:* bấm icon thùng rác ở command header (và ở thẻ nhóm trong
  trang quản lý), đọc kỹ modal, huỷ một lần và xác nhận một lần.
  *Trạng thái tĩnh:* MỘT PHẦN — modal xác nhận đạt đủ nội dung trên
  (`DeleteGroupModal`); nhưng **chưa có "danger zone" dạng section có nhãn
  riêng**: điểm vào xoá hiện là icon thùng rác ở header/thẻ nhóm. Chỉ tích đầy
  đủ khi đợt nghiệm thu chấp nhận icon + modal thay cho section, hoặc khi
  đã bổ sung section danger zone trong inspector/trang quản lý.
- [ ] **Sau khi xoá:** group biến mất khỏi sidebar, view quay về trạng
  thái không-chọn-group, không còn hàng preview mồ côi.
  *Kiểm chứng:* xoá group đang mở từ cả hai điểm vào (header và trang quản lý).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `onDeleted` ở `App.tsx` +
  `GroupChatView.tsx`; Cần kiểm chứng runtime cho cả hai điểm vào.
- [ ] **Trang quản lý nhóm (list):** thẻ nhóm hiện tên, avatar stack, số
  member, thời gian tạo (tooltip là thời gian đầy đủ); click thẻ hoặc
  phím Enter mở nhóm; nút xoá trên thẻ không kích hoạt mở nhóm
  (`stopPropagation`).
  *Kiểm chứng:* mở trang quản lý, thử chuột và bàn phím, bấm nút xoá trên thẻ.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `GroupListView` (`role="button"`,
  `tabIndex={0}`, Enter để mở). Lưu ý: phím Space chưa mở nhóm khi đọc
  tĩnh — nếu yêu cầu chuẩn `role="button"` đầy đủ thì ghi nhận riêng.

## 4. Group chat workspace — command header, inspector, roster, coordination feed, DM handoff

Surface: `GroupChatView.tsx` + khối `.group-*` trong `teamchat.css`.

### 4.1 Command header (60px)

- [ ] **Chiều cao & bố cục:** header đúng **60px** (không phải 48px của
  header chuẩn), chứa: avatar stack 38px + tên nhóm + pill chief ở cụm
  trái; pill trạng thái mission + nút Members + nút xoá ở cụm phải;
  nền mờ `backdrop-filter: blur(14px)` trên nền `color-mix` của
  `--surface`.
  *Kiểm chứng:* DevTools đo `.group-command-header` = 60px; cuộn nội dung
  và quan sát hiệu ứng mờ.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-command-header` trong
  `teamchat.css`.
- [ ] **Pill chief:** khi có chief, hiện pill vương miện + tên chief
  (`.group-chief-pill`, `title` là `group.chiefTitle`); khi chưa có chief
  thì không hiện pill và header không lệch layout.
  *Kiểm chứng:* nhóm có chief / chưa đặt chief.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **Dòng trạng thái dưới tên:** hiện `AI team workspace · N member(s)`
  kèm chấm trạng thái; khi đang stream, chấm chuyển `is-live` (pulse) và
  xuất hiện nhãn `N working now`.
  *Kiểm chứng:* gửi một tin và quan sát header trong suốt lượt stream.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — điều kiện `sending || streamBots.length > 0`.
- [ ] **Pill mission:** nghỉ hiện `group.missionReady`, đang làm hiện
  `group.missionWorking` + `is-live`; hai trạng thái phân biệt được mà
  không chỉ dựa vào màu (có icon `Activity` + thay đổi nhãn chữ).
  *Kiểm chứng:* quan sát pill trước/trong/sau một lượt chat.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **Nút Members (inspector toggle):** là `button` có
  `aria-expanded` khớp trạng thái inspector, có class `is-active` khi mở,
  nhãn chữ "Members" (thu gọn thành icon-only ở ≤820px — xem mục 10).
  *Kiểm chứng:* bấm mở/đóng nhiều lần, kiểm tra `aria-expanded`.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).

### 4.2 Inspector (panel phải)

- [ ] **Bền vững & mặc định:** inspector rộng **324px** (`flex: 0 0 324px`),
  cuộn độc lập (`overflow-y: auto`), mặc định mở khi cửa sổ ≥1180px và
  đóng khi hẹp hơn; trạng thái mở được tính lại khi đổi group.
  *Kiểm chứng:* mở app ở 1440px và 1000px; chuyển qua lại hai group.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-inspector` + `membersOpen`
  khởi tạo từ `window.innerWidth >= 1180` trong `GroupChatView.tsx`.
- [ ] **Đầu inspector:** eyebrow `AI team workspace`, tiêu đề
  `group.overviewTitle` ("Team overview") bằng font display, nút đóng X
  có `aria-label`.
  *Kiểm chứng:* nhìn + accessibility tree.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **Thẻ mission + coordinator:** thẻ mission phản ánh cùng trạng thái
  live như pill header; bên trong có thẻ chief (avatar 38px, nhãn
  "chief", tên chief) và nút "Mention chief" chèn `@chief` vào composer
  và đưa focus về ô nhập.
  *Kiểm chứng:* bấm Mention chief khi composer đang trống và đang có chữ.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-mission-card`, `.group-coordinator`,
  `mentionMember` (kèm `requestAnimationFrame` focus).
- [ ] **Thống kê đội:** 3 ô thống kê — số member, tổng số tin nhắn
  (`messages.length`), số bot đang active (`streamBots.length`) — cập
  nhật trực tiếp khi có tin/stream mới, không cần reload.
  *Kiểm chứng:* gửi tin và đếm lại.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-stats`.
- [ ] **Đóng inspector không mất dữ liệu:** đóng/mở inspector không tải
  lại tin nhắn, không mất draft composer, không reset scroll.
  *Kiểm chứng:* gõ draft, cuộn lên giữa list, đóng/mở inspector.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime (state nằm cùng component nên
  theo thiết kế là giữ nguyên, nhưng phải quan sát thật).

### 4.3 Roster — trạng thái làm việc từng bot

- [ ] **Mỗi member một hàng:** avatar 36px + tên + badge chief (nếu là
  chief) + dòng trạng thái chữ; hàng có class `is-working` khi bot đang
  stream.
  *Kiểm chứng:* gửi tin không mention (luồng chief điều phối) và có
  mention; đối chiếu hàng nào sáng `is-working`.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-member-row`, `workingBotIds`
  suy từ `streamBots`.
- [ ] **Trạng thái không chỉ bằng màu:** bot đang làm hiện chữ
  `group.workingNow`, bot nghỉ hiện `group.ready`; đồng thời avatar đổi
  `status` (`online` khi làm / `idle` khi nghỉ).
  *Kiểm chứng:* đọc roster bằng mắt và bằng screen reader (trạng thái chữ
  phải đọc được).
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **Hành động trên hàng member:** các nút mention / đặt chief / gỡ
  chỉ hiện khi hover hoặc `focus-within` hàng (không che nội dung lúc
  nghỉ), vẫn với tới được bằng bàn phím, và mọi nút đều có `aria-label`
  chứa tên bot.
  *Kiểm chứng:* Tab qua roster; thử chỉ dùng bàn phím để mention một bot.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-member-actions` hiện theo
  `:hover`/`:focus-within` trong `teamchat.css`.
- [ ] **Roster trống:** nhóm 0 member hiện `group.noMembersYet`, không
  hiện danh sách rỗng vỡ layout.
  *Kiểm chứng:* gỡ hết member (nếu backend cho phép) hoặc tạo dữ liệu test.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).

### 4.4 Coordination feed (hoạt động điều phối trực tiếp)

- [ ] **Vị trí & nội dung:** mục "Live coordination"
  (`group.activityTitle`) nằm trong inspector, hiện tối đa **6 tin gần
  nhất, mới nhất trước** (`messages.slice(-6).reverse()`), mỗi dòng có
  chấm đánh dấu, tên người gửi, thời gian tương đối và trích đoạn tối đa
  110 ký tự (bỏ markdown `**`, gộp xuống dòng).
  *Kiểm chứng:* gửi >6 tin và đối chiếu feed với transcript.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-activity-list`.
- [ ] **Phần live khi đang stream:** khi có bot đang stream, feed hiện
  thêm danh sách live riêng: avatar 28px + tên bot + tiến độ plan dạng
  `done/total` (nếu có plan) + trích đoạn narration/text tối đa 72 ký tự;
  đầu mục hiện bộ đếm `N active` với chấm `is-live`.
  *Kiểm chứng:* gửi một nhiệm vụ nhiều bước và quan sát feed trong lúc chạy.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.group-live-list`, `.group-live-row`.
- [ ] **Dòng handoff trong feed:** tin handoff DM (`bot_id === "__dm__"`)
  được đánh dấu riêng (`is-handoff`, chấm dùng `--accent`) và tiền tố kỹ
  thuật `[dm:<id>]` bị ẩn khỏi trích đoạn.
  *Kiểm chứng:* tạo một lượt có bot-to-bot DM, đối chiếu feed và transcript.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **Feed trống:** chưa có tin nào thì hiện `group.noMessagesYet`,
  không hiện list rỗng.
  *Kiểm chứng:* mở nhóm mới tạo.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).

### 4.5 Transcript & DM handoff card

- [ ] **Tin nhắn bot render markdown đầy đủ:** trả lời của bot trong
  group render qua `GroupMessageBody markdown` (đậm, list, code, bảng)
  giống chat 1:1 — không lộ ký tự `**` thô; tin của người dùng giữ
  renderer nhẹ (mention pill + quote).
  *Kiểm chứng:* yêu cầu một bot trả lời có heading/list/code/bảng.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `GroupMessageParts.tsx` dùng chung
  `mdComponents` của `MessageParts.tsx`.
- [ ] **Hành động trên tin nhắn:** hover/focus vào một tin hiện toolbar
  (Reply + 6 reaction nhanh 👍 ❤️ 😂 😮 😢 🎉); reaction đã chọn hiện dạng
  chip có số đếm, bấm lại để gỡ; mọi nút có `aria-label`/`title`.
  *Kiểm chứng:* chuột + bàn phím; reload để kiểm tra reaction đã lưu
  (API `…/messages/{msg_id}/reactions`).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về UI/API (`apiToggleReaction`); độ bền
  sau reload: Cần kiểm chứng runtime.
- [ ] **DM handoff card — trạng thái thu gọn:** sự kiện bot-to-bot DM
  hiện thành card viền dashed riêng (không phải bong bóng chat), tiêu đề
  dạng "🤖 \<A ↔ B\> đang phối hợp…" + thời gian, có
  `data-testid="dm-handoff-card"` và nút toggle `aria-expanded`.
  *Kiểm chứng:* tạo lượt có handoff; kiểm tra DOM/testid.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `DmHandoffCard.tsx`, `.dm-handoff-card`.
- [ ] **DM handoff card — mở rộng:** bấm mở mới tải chi tiết DM (lazy,
  qua `GET /api/bot-groups/:id/dms`), hiện task, context (nếu có),
  status, reply (nếu có) và `depth`; khi tải lỗi vẫn giữ được phần
  preview text thay vì card trắng.
  *Kiểm chứng:* mở card với backend bình thường và với API DM lỗi.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — fetch lười trong `toggle`, lỗi được nuốt
  có chủ đích và giữ preview; hành vi khi lỗi: Cần kiểm chứng runtime.
- [ ] **Nhãn trạng thái DM:** đủ 4 trạng thái `pending` / `replied` /
  `timeout` / `failed` với nhãn i18n riêng (`dm.status*`).
  *Kiểm chứng:* tạo các DM ở từng trạng thái (hoặc dữ liệu test).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về nhãn; việc đạt đủ 4 trạng thái thật:
  Cần kiểm chứng runtime. Lưu ý màu trạng thái: xem ngoại lệ ở mục 11.

## 5. Composer — mention, slash command theo context, audience indicator

Surface: composer trong `GroupChatView.tsx` (`.tc-composer-wrap` nổi),
`GroupMessageParts.tsx`, `botGroups.ts` (`findMentions`), `slashCommands.ts`.

- [ ] **Composer nổi (floating):** composer group là khối nổi có viền
  `--border`, bo góc 22px, bóng đổ, cách đáy/trái/phải 14px; ô nhập nền
  `--bg`; không dính phẳng vào đáy như composer thường.
  *Kiểm chứng:* đo margin/border-radius của `.group-conversation .tc-composer-wrap`.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `teamchat.css`.
- [ ] **Ô nhập tự giãn & draft:** textarea tự giãn tối đa 200px
  (`MAX_INPUT_PX`); Enter gửi, Shift+Enter xuống dòng; draft được lưu
  theo group (`group:<id>`) và khôi phục khi quay lại group đó, không rò
  sang group khác.
  *Kiểm chứng:* gõ nhiều dòng; gõ dở ở group A → sang group B → quay lại A.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `useDraft`, `autoresize`; khôi phục
  thực tế: Cần kiểm chứng runtime.
- [ ] **Placeholder xoay vòng:** khi ô trống và không đang gửi, placeholder
  xoay qua 4 gợi ý i18n (`group.ph1`–`ph4`, có gợi ý dùng `@`); khi đang
  gửi hiện `group.composerSending`.
  *Kiểm chứng:* để trống ô nhập ~một chu kỳ xoay; gửi tin và quan sát.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `useRotatingPlaceholder`.
- [ ] **Đính kèm ảnh:** nút `+` ảnh (`composer.addFile`) mở chọn file;
  ảnh >8MB bị báo `composer.imageTooLarge`, quá số lượng báo
  `composer.tooManyImages`; thumbnail đã chọn gỡ được từng cái trước khi gửi.
  *Kiểm chứng:* đính ảnh hợp lệ, ảnh >8MB, và nhiều ảnh liên tiếp.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về ngưỡng/thông điệp trong `addImageFiles`;
  Cần kiểm chứng runtime cho luồng gửi kèm ảnh thật.
- [ ] **Mention — mở picker:** gõ `@` (kể cả `@` trần, chưa gõ chữ) ở đầu
  dòng hoặc sau khoảng trắng/dấu mở ngoặc thì picker mở; gõ trong địa chỉ
  kiểu `bob@mail.com` thì **không** mở.
  *Kiểm chứng:* gõ `@`, `hello @`, `bob@mail.com` và so sánh.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `getMentionQuery` trong
  `GroupMessageParts.tsx` (regex yêu cầu biên trái, cho phép query rỗng).
- [ ] **Mention — lọc & hiển thị:** picker lọc theo tên chứa query
  (không phân biệt hoa/thường), mỗi dòng có avatar 28px + tên; member là
  chief có nhãn "chief" bên cạnh; danh sách rỗng (không khớp) thì picker
  biến mất thay vì hiện khung trống.
  *Kiểm chứng:* gõ query khớp 1, khớp nhiều, không khớp.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `MentionDropdown`.
- [ ] **Mention — bàn phím & chuột:** ↑/↓ di chuyển (có cuộn giữ dòng
  đang chọn trong tầm nhìn), Enter/Tab chọn, Esc đóng, hover chuột đồng
  bộ dòng đang chọn; chọn xong chèn `@Tên ` đúng vị trí con trỏ cũ và
  đặt lại con trỏ ngay sau mention.
  *Kiểm chứng:* thực hiện đủ 5 thao tác trên; chọn mention ở giữa câu.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `handleKeyDown` + `insertMention`
  trong `GroupChatView.tsx`. Riêng chuẩn combobox ARIA đầy đủ: xem mục 9.
- [ ] **Mention — hiển thị trong transcript:** `@Tên` của member thật
  render thành pill `.tc-mention` (kể cả tên dài chứa khoảng trắng —
  tên dài hơn được ưu tiên khớp trước); `@` không phải member giữ
  nguyên dạng text.
  *Kiểm chứng:* mention hai bot có tên là tiền tố của nhau; mention tên
  không tồn tại.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `tokenizeMentions` sắp xếp theo độ dài
  tên giảm dần.
- [ ] **Audience indicator — "Send as":** bên trái ô nhập có select
  `Send as` với lựa chọn mặc định `Everyone` và từng member
  (`As <tên>`); tin gửi đi mang danh tính đã chọn (tên người gửi trong
  transcript khớp lựa chọn).
  *Kiểm chứng:* gửi 1 tin dạng Everyone và 1 tin dạng một member cụ thể.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — select `fromBotId` → `from_bot_id` trong
  payload (`botGroups.ts`). Đây là chỉ dấu "phát ngôn thay ai" hiện có.
- [ ] **Audience indicator — ai sẽ trả lời:** trước khi gửi, người dùng
  phân biệt được hai chế độ: có `@mention` → chỉ bot được mention trả
  lời trực tiếp (bỏ qua điều phối của chief); không mention → chief tiếp
  nhận/điều phối. Sau khi bấm gửi, chỉ dấu "đang trả lời" nêu đúng tên
  các bot được mention (`group.typingOne`/`typingMany`).
  *Kiểm chứng:* gửi tin có mention và không mention; đối chiếu typing
  indicator + thứ tự/nội dung trả lời với kỳ vọng điều phối.
  *Trạng thái tĩnh:* MỘT PHẦN — hậu kiểm đạt: `findMentions` +
  `replyingNames` hiện đúng bot được mention, backend rẽ nhánh mention
  vs chief triage (`bot_groups.rs`). **Thiếu tiền kiểm:** composer chưa
  có nhãn/hint thường trực giải thích hai chế độ trả lời trước khi gửi
  (ngoài placeholder gợi ý). Chỉ tích đầy đủ khi đã có chỉ dấu đó hoặc
  đợt nghiệm thu chấp nhận hành vi hậu kiểm là đủ.
- [ ] **Slash command — chỉ chạy cục bộ:** lệnh `/…` được chặn ở client,
  không bao giờ bị gửi cho bot như một tin nhắn thường.
  *Kiểm chứng:* gửi `/help` và đối chiếu transcript + luồng mạng (không có
  lượt bot trả lời cho lệnh).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `parseSlashCommand` chạy đầu `send()`.
- [ ] **Slash command — theo context group:** trong group, `/help` liệt kê
  đúng các lệnh **thực sự chạy được trong group**; `/new` và `/clear`
  xoá transcript hiển thị tại chỗ.
  *Kiểm chứng:* gõ `/help`, `/new`, `/clear`, và từng lệnh còn lại trong
  danh sách help.
  *Trạng thái tĩnh:* **MỘT PHẦN / lệch context đã biết** — `GroupChatView`
  chỉ xử lý `help`, `new`, `clear`; mọi lệnh khác rơi vào
  `slash.unknown`. Nhưng `/help` lại liệt kê cả 5 lệnh từ
  `SLASH_COMMANDS` (`help`, `new`, `clear`, `compact`, `resume` —
  `slashCommands.ts`), nên `/compact` và `/resume` được quảng cáo mà
  bấm vào chỉ nhận "unknown" trong group (hai lệnh này chỉ có xử lý ở
  chat 1:1 `ChatView.tsx`). Không tích mục này cho tới khi help của
  group chỉ liệt kê lệnh chạy được, hoặc group xử lý đủ các lệnh đã liệt kê.
- [ ] **Slash command — không có autocomplete giả:** gõ `/` trong group
  không bật popup gợi ý lệnh nào (khác mention `@`); nghiệm thu không
  được đòi hỏi một popup chưa tồn tại, và không được ghi nhận là "đạt"
  nếu chỉ thấy help sau khi gửi.
  *Kiểm chứng:* gõ `/h` và dừng lại quan sát.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) theo nghĩa "không có popup" — không có
  dropdown slash nào trong `GroupChatView.tsx`/`GroupMessageParts.tsx`.
- [ ] **Trả lời/trích dẫn (reply quote):** nút Reply trên một tin mở
  thanh quote bar (tên + trích đoạn, có nút huỷ `aria-label` rõ ràng);
  tin gửi đi mang tiền tố blockquote `> Tên: …` và render lại thành
  khối quote trong transcript.
  *Kiểm chứng:* reply một tin dài >200 ký tự (phần quote bị cắt ở 200).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `.tc-quote-bar`, `replyTo` trong
  `GroupChatView.tsx`.
- [ ] **Nút gửi:** nút gửi `disabled` khi ô trống và không có đính kèm;
  bật lại ngay khi có chữ hoặc ảnh; có `aria-label` `group.sendMessage`.
  *Kiểm chứng:* gõ/xoá chữ, đính/gỡ ảnh.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `canSend`.

## 6. Stream states — plan card, thoughts, narration

Surface: bubble stream trực tiếp trong `GroupChatView.tsx`
(`streamBots`, `onStatus`), đối chiếu với `PlanCard.tsx`/`Thoughts.tsx`
của chat 1:1. **Lưu ý:** group **không** dùng hai component `PlanCard`/
`Thoughts` — group tự render inline (`.gc-stream-*`). Nghiệm thu theo
render inline; không ghi "đạt PlanCard" cho group.

- [ ] **Một bubble riêng cho mỗi bot đang stream:** mỗi bot có bubble
  riêng (avatar + tên) xuất hiện khi lượt bắt đầu và được cập nhật tại
  chỗ; các bot stream song song không ghi đè lẫn nhau.
  *Kiểm chứng:* gửi tin khiến ≥2 bot cùng trả lời.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — buffer theo `bot_id` (`buffers` Map).
- [ ] **Plan card (inline):** khi bot phát phase `plan`, bubble hiện
  checklist các bước với ký hiệu trạng thái: `✓` done, `▸` in-progress,
  `·` pending (class `is-<status>`); payload plan lỗi JSON thì giữ
  checklist cũ thay vì làm trắng bubble.
  *Kiểm chứng:* giao nhiệm vụ nhiều bước; quan sát checklist đổi trạng thái.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — khối `.gc-stream-plan` + `try/catch`
  quanh `JSON.parse` trong `onStatus`. Đối chiếu 1:1: `PlanCard.tsx`
  (icon `CheckCircle2`/`Loader2`/`Circle` + đếm `done/total`) là chuẩn
  của chat thường, group dùng ký hiệu chữ — chấp nhận được nếu đợt
  nghiệm thu xác nhận tính tương đương thông tin.
- [ ] **Thoughts (inline):** phase `reasoning_token` tích luỹ vào vùng
  thought của đúng bot đó, chỉ giữ **1500 ký tự cuối** (đuôi), hiển thị
  tách biệt với nội dung trả lời chính (`.gc-stream-thought`).
  *Kiểm chứng:* lượt suy luận dài; kiểm tra vùng thought không phình vô hạn.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `b.thought = (b.thought + detail).slice(-1500)`.
  Đối chiếu 1:1: `Thoughts.tsx` có timeline từng phase + tổng thời gian
  và tự thu gọn khi xong — group **không** có tương đương sau khi lượt
  kết thúc (xem tiêu chí "sau stream" bên dưới).
- [ ] **Narration (đoạn đã niêm phong):** khi có phase `segment_end`,
  phần text đã nói xong được chuyển lên vùng narration (các đoạn cách
  nhau một dòng trống), vùng text trực tiếp được làm trống để bắt đầu
  đoạn mới — nội dung không bị mất hay lặp.
  *Kiểm chứng:* lượt có gọi tool ở giữa (trước/sau tool là hai đoạn).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — xử lý `segment_end` trong `onStatus`.
- [ ] **Text trực tiếp + caret:** token (`phase: token`) chảy vào
  `.gc-stream-text` kèm caret nhấp nháy (`.gc-stream-caret`,
  `aria-hidden`); mood avatar đổi sang `speaking` khi có token,
  `working` khi `tool_call`/`searching`, `thinking` khi
  `thinking`/`reasoning`, `happy` khi `bot_done`.
  *Kiểm chứng:* quan sát avatar + caret qua một lượt đủ phase.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — ánh xạ phase→mood trong `onStatus`.
- [ ] **Sự kiện handoff giữa chừng:** phase `handoff` chèn ngay một dòng
  hệ thống "🤝 …" vào transcript tại thời điểm xảy ra, không chờ tới
  cuối lượt.
  *Kiểm chứng:* lượt có bot giao việc cho bot khác; ghi thời điểm dòng hiện.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — nhánh `handoff` trong `onStatus`.
- [ ] **Typing indicator trước bubble đầu tiên:** trước khi bot đầu tiên
  stream, hiện vùng thinking với avatar nhóm + chấm động và câu chữ
  đúng ngữ cảnh: tên bot được mention đang trả lời, hoặc
  `group.typingDefault` khi không mention.
  *Kiểm chứng:* gửi tin có/không mention trên mạng chậm.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — khối `.tc-thinking` + `ThinkingDots`.
- [ ] **Kết thúc lượt — chief tổng hợp:** nếu lượt đi qua chief và có
  `chief_reply`, câu trả lời tổng hợp của chief là tin chốt lượt và
  không bị trùng với một reply thường giống hệt của chính chief.
  *Kiểm chứng:* lượt không mention có specialist tham gia; đếm tin của chief.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — khử trùng theo `bot_id + text` trong
  `GroupChatView.tsx` khi ghép `result.chief`.
- [ ] **Kết thúc lượt — dọn trạng thái:** khi xong (kể cả khi lỗi),
  bubble stream biến mất, typing indicator tắt, pill mission quay về
  "Ready", lỗi gửi hiện banner `role="alert"` phía trên composer và
  người dùng gửi lại được.
  *Kiểm chứng:* một lượt thành công và một lượt khi backend ngắt giữa chừng.
  *Trạng thái tĩnh:* MỘT PHẦN — dọn dẹp nằm trong `try/finally` của
  `send()` khi đọc tĩnh; hành vi lỗi giữa chừng: Cần kiểm chứng runtime.
- [ ] **Sau stream không còn plan/thoughts để xem lại (khác biệt đã biết
  với 1:1):** ở chat 1:1, plan gắn vào tin trả lời (`PlanCard compact`)
  và thoughts thu gọn xem lại được (`Thoughts` + `turnMs`); ở group,
  plan/thought/narration inline **biến mất cùng bubble stream** khi lượt
  xong. Nghiệm thu phải ghi nhận đây là khác biệt hiện trạng — không
  tích "đạt parity với 1:1" cho group.
  *Kiểm chứng:* so sánh cùng một nhiệm vụ ở chat 1:1 và group sau khi xong.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) theo nghĩa "xác nhận khác biệt có thật" —
  `GroupChatView.tsx` không import `PlanCard`/`Thoughts`.

## 7. Empty state & onboarding

- [ ] **Group chat trống:** nhóm chưa có tin hiện `DiasiEmptyState`
  animation `waving`, kích thước 112, tiêu đề "Welcome to \<tên nhóm\>"
  và mô tả `group.emptyChatDesc`; không hiện skeleton hay list rỗng.
  *Kiểm chứng:* tạo nhóm mới và mở vào.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `GroupChatView.tsx`.
- [ ] **Chưa có bot group nào (trang quản lý):** hiện `DiasiEmptyState`
  animation `sleeping`, tiêu đề `group.noBotGroupsYet`, mô tả
  `group.noBotGroupsDesc`, CTA "＋ New Group" mở đúng modal tạo nhóm.
  *Kiểm chứng:* tài khoản/môi trường chưa có group; bấm CTA.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `GroupListView`.
- [ ] **Sidebar khi chưa có group:** không có hàng group nào và không có
  empty-state riêng cho group trong list (chỉ còn hàng bot); lối tạo
  group duy nhất lúc này là menu `+`. Empty state `sleeping` cỡ 48 của
  sidebar hiện tại là của **danh sách bot** (`filtered.length === 0`),
  không phải của group — nghiệm thu không được tính nó cho group.
  *Kiểm chứng:* môi trường 0 group nhưng ≥1 bot; và 0 bot 0 group.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) theo nghĩa "xác nhận hiện trạng trên".
- [ ] **Empty state dùng đúng hệ hình:** mọi empty state group dùng
  mascot Diasi (`DiasiEmptyState`) hoặc primitive `EmptyState`
  (icon Lucide trong vòng tròn `--surface-2`), chỉ dùng token màu,
  có `role="status"` và animation vào `.fade-in`.
  *Kiểm chứng:* rà 3 vị trí: chat trống, quản lý trống, detail 0 member/
  0 tin trong `BotGroupManager.tsx` (vị trí cuối dùng icon
  `MessageSquare` + chữ, không dùng Diasi — ghi nhận như hiện trạng).
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `DiasiEmptyState.tsx`, `EmptyState.tsx`.
- [ ] **Trạng thái tải & lỗi có lối thoát:** tải tin hiện skeleton 3
  hàng kèm `role="status"`/`aria-busy`; lỗi tải hiện thẻ lỗi
  `role="alert"` + nút Retry tải lại được; lỗi không bị nuốt thành
  màn hình trống.
  *Kiểm chứng:* ngắt backend rồi mở group; bật lại và bấm Retry.
  *Trạng thái tĩnh:* ĐẠT (tĩnh); Cần kiểm chứng runtime cho chu trình lỗi→retry.
- [ ] **Onboarding cho người lần đầu vào group:** ngoài empty state,
  **chưa có** tour/hướng dẫn từng bước, thẻ gợi ý nhiệm vụ mẫu bấm được,
  hay giải thích cơ chế chief/mention trong lần mở đầu tiên. Gợi ý duy
  nhất hiện có là placeholder xoay vòng ở composer (mục 5).
  *Kiểm chứng:* tài khoản mới → tạo group đầu tiên → rà mọi bề mặt.
  *Trạng thái tĩnh:* **CHƯA CÓ** (onboarding riêng cho group) — không có
  surface onboarding group nào ngoài `WelcomeGate`/`SetupWizard` cấp
  app (không dạy về group). Chỉ tích khi đã bổ sung.

## 8. i18n — 8 locale

Surface: `language.tsx` (`Locale = vi | en | zh | ja | ko | es | fr | de`,
mặc định `vi`, lưu ở `localStorage` key `dias.locale`) +
`public/locales/*.json`.

- [ ] **Đủ 8 locale, parity tuyệt đối:** cả 8 file có đúng **845 khóa lá**
  và namespace `group` có đúng **136 khóa** ở mọi locale; thêm khóa mới
  phải thêm đồng thời vào cả 8 file.
  *Kiểm chứng:* chạy script đếm khóa lá đệ quy trên
  `dias-desktop/public/locales/*.json` và so sánh tập khóa giữa các file.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — đã đếm tại thời điểm viết: 845/845 và
  `group` 136/136 ở cả 8 locale.
- [ ] **Mọi chuỗi group đi qua `t()`:** tiêu đề, nút, `aria-label`,
  placeholder, thông báo lỗi của các surface mục 1–7 đều lấy từ khóa
  locale (`group.*`, `sidebar.*`, `slash.*`, `dm.*`, `composer.*`);
  đổi locale là đổi toàn bộ, không sót nhãn tiếng Anh/Việt cứng.
  *Kiểm chứng:* chuyển sang `de` và `ja`, rà lần lượt sidebar, modal tạo,
  header, inspector, composer, DM card.
  *Trạng thái tĩnh:* MỘT PHẦN — phần lớn đã qua `t()`; ngoại lệ cứng đã
  biết khi đọc tĩnh: fallback tên `"Group"`/`"You"`/`"Bot"`/`"System"`
  trong `GroupChatView.tsx`/`botGroups.ts`, và chuỗi cấp app
  `"Skip to content"`, `"Open sessions"`, `"Sessions"` trong `App.tsx`.
  Chỉ tích đầy đủ khi các ngoại lệ này được xử lý hoặc được chấp nhận
  bằng văn bản trong đợt nghiệm thu.
- [ ] **Số ít/số nhiều & câu ghép theo locale:** các vị trí nối chuỗi
  (số member, "X is/are replying", nhãn chief dạng tiền tố/hậu tố
  `setChiefPrefix`/`setChiefSuffix`) hiển thị ngữ pháp chấp nhận được ở
  cả 8 locale, không chỉ ở `en`/`vi`.
  *Kiểm chứng:* mỗi locale: 1 member vs nhiều member; 1 bot vs nhiều bot
  đang trả lời; mở `aria-label` của nút đặt chief.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime (cấu trúc khóa đã tách
  prefix/suffix khi đọc tĩnh, chất lượng dịch phải đọc thật).
- [ ] **Ngày giờ bản địa hoá:** thời gian tin/preview/activity dùng
  `formatSmartTime`/`formatFullTime` nhất quán; tooltip luôn cho xem
  thời gian đầy đủ.
  *Kiểm chứng:* hover thời gian ở transcript, thẻ nhóm và activity feed.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `lib/formatTime.ts` dùng ở cả 3 nơi.
- [ ] **Đổi locale không cần reload & giữ nguyên trạng thái:** đổi ngôn
  ngữ trong Settings khi đang mở một group: giữ nguyên group đang mở,
  draft composer và vị trí scroll.
  *Kiểm chứng:* thực hiện đúng kịch bản trên.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime (dict được fetch theo locale
  trong `LanguageProvider`, trạng thái giữ hay không phải quan sát thật).
- [ ] **Thiếu dict không vỡ app:** khi file locale tải lỗi, app vẫn hiển
  thị được (fallback theo cơ chế `t()` hiện tại) thay vì màn hình trắng.
  *Kiểm chứng:* chặn request `/locales/de.json` rồi chuyển sang `de`.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime.

## 9. Accessibility

Surface: `styles/accessibility.css` (import cuối trong `main.tsx`),
ARIA trong `GroupChatView.tsx`/`BotGroupManager.tsx`/`GroupMessageParts.tsx`.

- [ ] **Focus ring toàn cục:** mọi phần tử tương tác được có vòng focus
  `:focus-visible` 2px `solid var(--accent)`, offset 2px (1px cho
  input/textarea/select); không có phần tử nào bị xoá outline mà không
  thay thế — kể cả các nút dùng Tailwind `focus:outline-none`.
  *Kiểm chứng:* chỉ dùng Tab đi hết sidebar → header → transcript →
  composer → inspector ở cả dark và light.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `accessibility.css` có quy tắc bù cho
  `focus:outline-none`.
- [ ] **Skip link:** liên kết "Skip to content" ẩn cho tới khi focus,
  khi focus thì hiện ở góc trên-trái trên mọi lớp khác (`z-index: 100`)
  và nhảy tới `#dias-main`.
  *Kiểm chứng:* reload trang, bấm Tab đầu tiên.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `App.tsx` + `.skip-link`.
- [ ] **Vùng tin nhắn là log đọc được:** vùng transcript có
  `role="log"`, `aria-live="polite"`, `aria-label` là "Group messages";
  tin mới được screen reader thông báo mà không cướp focus.
  *Kiểm chứng:* bật screen reader (NVDA/VoiceOver), gửi tin và nghe.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về thuộc tính; trải nghiệm nghe thật:
  Cần kiểm chứng runtime.
- [ ] **Dialog — những gì đã có:** modal tạo/xoá nhóm có
  `role="dialog"`, `aria-modal="true"`, `aria-label`; ô tên nhóm được
  autofocus khi mở modal tạo.
  *Kiểm chứng:* accessibility tree + quan sát focus khi mở.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `ModalShell`, `NewGroupModal`.
- [ ] **Dialog — focus trap, Escape và trả focus (gap):** khi modal mở,
  Tab phải bị giữ trong modal; Esc phải đóng được; đóng modal phải trả
  focus về phần tử đã mở nó.
  *Kiểm chứng:* mở modal tạo nhóm, Tab vòng quanh, bấm Esc, kiểm tra
  focus sau khi đóng.
  *Trạng thái tĩnh:* **CHƯA CÓ** — `ModalShell`/`NewGroupModal`/
  `DeleteGroupModal` không có handler Escape, không có focus trap, không
  lưu/trả focus (chỉ có click backdrop để đóng và `autoFocus` ở ô tên).
  Đây là gap a11y quan trọng nhất của cụm group — không tích cho tới khi bổ sung.
- [ ] **Combobox mention — phần đã có:** textarea có
  `aria-expanded` khớp trạng thái picker và `aria-autocomplete="list"`;
  picker là `role="listbox"` có `aria-label`; từng dòng là
  `role="option"` với `aria-selected` khớp dòng đang highlight.
  *Kiểm chứng:* accessibility tree khi picker đóng/mở.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `GroupChatView.tsx`, `MentionDropdown`.
- [ ] **Combobox mention — phần còn thiếu (gap):** theo mẫu combobox
  đầy đủ, textarea cần `role="combobox"` và
  `aria-activedescendant` trỏ tới option đang active (option cần `id`
  ổn định). Hiện tại điều hướng bằng phím đã đúng về hành vi (mục 5)
  nhưng screen reader không được thông báo dòng active qua
  `aria-activedescendant`.
  *Kiểm chứng:* mở picker, dùng ↑/↓ với screen reader và nghe thông báo.
  *Trạng thái tĩnh:* **CHƯA CÓ** `role="combobox"`/`aria-activedescendant`/
  `id` cho option — ghi nhận gap; chỉ tích khi đã bổ sung hoặc đợt
  nghiệm thu chính thức chấp nhận mẫu listbox-điều-khiển-bằng-phím hiện tại.
- [ ] **Mọi nút icon đều có tên truy cập:** nút xoá nhóm, đóng inspector,
  mention/chief/remove trên roster, đính ảnh, gửi, đóng quote bar… đều
  có `aria-label` (hoặc text) chứa hành động + đối tượng khi cần.
  *Kiểm chứng:* rà bằng accessibility tree hoặc axe trên group view.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) khi rà tĩnh các nút trong
  `GroupChatView.tsx`; chạy axe thật: Cần kiểm chứng runtime.
- [ ] **Tương phản (contrast) — token chính:** đo/tính tỉ lệ: dark —
  `--text` trên `--bg` ≈ **16.67:1**, `--muted` trên `--bg` ≈ **6.79:1**,
  trên `--surface` ≈ **6.50:1**, trên `--surface-2` ≈ **5.90:1** (đều
  ≥4.5:1 cho chữ thường); light — `--text` trên `--bg` ≈ **18.14:1**,
  `--muted` trên `--bg` ≈ **4.69:1**, trên `--surface` ≈ **5.02:1**.
  *Kiểm chứng:* tính từ giá trị token trong `theme.css` hoặc đo bằng
  công cụ contrast trên app thật ở cả hai theme.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) theo tính toán từ token (WCAG relative
  luminance) tại thời điểm viết.
- [ ] **Tương phản — điểm biên cần soi riêng:** `--muted` trên
  `--surface-2` ở **light ≈ 4.29:1** — dưới ngưỡng 4.5:1 cho chữ thường.
  Mọi chữ nhỏ dùng `--muted` đặt trên nền `--surface-2` ở light (ví dụ
  nhãn phụ, chip) phải được soi: hoặc đạt ≥4.5:1 trên nền thực tế của
  nó, hoặc được phân loại là chữ lớn/phụ trợ theo WCAG và ghi rõ.
  *Kiểm chứng:* liệt kê các vị trí chữ `--muted` trên `--surface-2` ở
  light trong group view và đo từng vị trí.
  *Trạng thái tĩnh:* MỘT PHẦN — tỉ lệ token đã tính ở trên; phân loại
  từng vị trí: Cần kiểm chứng runtime. Không tích mục này bằng con số
  trung bình của cả theme.
- [ ] **Không truyền trạng thái chỉ bằng màu:** trạng thái làm việc của
  bot (chữ + icon, mục 4.3), trạng thái DM (nhãn chữ, mục 4.5), trạng
  thái mission (nhãn chữ đổi, mục 4.1) đều có kênh chữ/icon đi kèm.
  *Kiểm chứng:* bật mô phỏng mù màu (achromatopsia) trong DevTools và
  làm lại các kịch bản mục 4.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **Reduced motion:** với `prefers-reduced-motion: reduce`, pulse
  của chấm live/orb bị tắt, các animation xuất hiện tin nhắn/biến đổi
  sidebar bị tắt theo guard toàn cục; nội dung vẫn đầy đủ.
  *Kiểm chứng:* bật reduced motion ở OS/DevTools, gửi một lượt stream.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — media query trong `teamchat.css`,
  `responsive.css`, `accessibility.css`.
- [ ] **Forced colors (Windows High Contrast):** focus ring và trạng
  thái `aria-selected` vẫn thấy được (`ButtonText`/`SelectedItem`).
  *Kiểm chứng:* bật forced-colors trong DevTools/Windows và Tab qua UI.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `@media (forced-colors: active)` trong
  `accessibility.css`; Cần kiểm chứng runtime trên Windows thật.

## 10. Responsive

Surface: media query trong `teamchat.css` (1180px, 820px),
`styles/responsive.css` (1100px, 800px, 560px), layout `App.tsx`.

- [ ] **≥1180px — desktop đầy đủ:** sidebar 260px + hội thoại + inspector
  324px nằm trong luồng (không chồng lấp); command header đủ cả avatar
  stack, pill chief, pill mission.
  *Kiểm chứng:* cửa sổ 1440×900 và 1280×800, chụp màn hình đối chiếu.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **≤1180px — inspector thành drawer overlay:** inspector chuyển
  thành panel nổi `position: absolute` (top 68px, right/bottom 12px,
  rộng `min(330px, 100vw - 24px)`, bo góc 20px, bóng đổ đậm, `z-index: 45`),
  nổi **trên** hội thoại thay vì đẩy hẹp hội thoại; đóng bằng X hoặc
  nút Members.
  *Kiểm chứng:* thu cửa sổ xuống 1100px và 1000px, mở inspector.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `@media (max-width: 1180px)` trong
  `teamchat.css`. Lưu ý ngưỡng này (1180) khác ngưỡng sidebar (1100) —
  kiểm tra riêng cả hai.
- [ ] **≤1100px — sidebar thành rail:** cột sidebar bị ép về 68px, hàng
  teammate thành ô avatar 52px, ẩn search và phần meta (theo
  `responsive.css`), dù người dùng chưa bấm thu gọn.
  *Kiểm chứng:* cửa sổ ~1050px, đối chiếu với trạng thái thu gọn thủ công.
  *Trạng thái tĩnh:* ĐẠT (tĩnh).
- [ ] **≤820px — header group gọn:** ẩn avatar stack, pill chief và pill
  mission ở command header; nút Members chỉ còn icon 36px (ẩn chữ);
  composer thu margin về 8px, bo góc 18px; tên nhóm và các nút còn lại
  không tràn/trùng nhau.
  *Kiểm chứng:* cửa sổ 800px và 700px, mở một group có tên dài + chief.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `@media (max-width: 820px)` trong
  `teamchat.css`. Hệ quả cần chấp nhận khi tích: ở bề rộng này chief
  chỉ còn thấy trong inspector, không thấy ở header.
- [ ] **≤800px / ≤560px — lớp responsive chung:** `.tc-header` giảm
  padding và ẩn tên ở <800px; <560px: tin nhắn giảm gap/padding, nút
  gửi 34px, thời gian 10px — không phần tử nào tràn ngang.
  *Kiểm chứng:* cửa sổ 768px, 560px, 420px; cuộn ngang phải không xuất hiện.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `responsive.css`; kiểm tra tràn thực tế:
  Cần kiểm chứng runtime.
- [ ] **<768px — điều hướng di động của app:** sidebar desktop ẩn
  (`md:block`), thay bằng nút nổi mở drawer 280px (`role="dialog"`,
  `aria-modal`); mở một group trong drawer xong drawer đóng và group
  chat hiện đầy đủ.
  *Kiểm chứng:* cửa sổ 390px, mở drawer → chọn group → gửi tin.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `App.tsx`; Cần kiểm chứng runtime cho
  trọn luồng.
- [ ] **Nội dung dài không phá layout ở mọi bề rộng:** tên nhóm/tên bot/
  trích đoạn activity/feed được ellipsis hoặc `overflow-wrap: anywhere`
  đúng chỗ; bảng/code trong tin markdown cuộn trong khối của nó, không
  đẩy inspector/composer ra khỏi màn hình.
  *Kiểm chứng:* dữ liệu cực đoan (tên 60 ký tự, từ không khoảng trắng,
  bảng rộng, code dài) ở 1440px, 1000px, 700px.
  *Trạng thái tĩnh:* MỘT PHẦN — ellipsis/wrap đã có ở header, tên member,
  activity (khi đọc tĩnh); bộ dữ liệu cực đoan: Cần kiểm chứng runtime.

## 11. Light theme parity

Surface: `[data-theme="light"]` trong `theme.css`, `useTheme.ts`
(dark/light/system, lưu `localStorage` key `dias-theme`).

- [ ] **Chuyển theme:** đổi dark → light → system áp dụng ngay qua
  `data-theme` trên `<html>` mà không reload; lựa chọn giữ qua lần mở
  app sau; `system` đi theo `prefers-color-scheme` và tự đổi khi OS đổi.
  *Kiểm chứng:* đổi trong Settings, đóng/mở lại app, đổi theme OS.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) — `useTheme.ts`; Cần kiểm chứng runtime.
- [ ] **Parity bố cục:** ở light, mọi surface mục 1–6 giữ nguyên bố cục,
  kích thước, thứ tự và trạng thái (chỉ đổi giá trị token) — không có
  khối nào biến mất, vỡ bóng đổ hay mất viền. Riêng hai tinh chỉnh chỉ-
  light đã được thiết kế: sidebar nền `#efefef`, composer 1:1
  (`.gc-composer`) nền trắng + bóng mềm.
  *Kiểm chứng:* chụp cùng một group view ở dark và light, so sánh từng khối.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime (token đã định nghĩa đầy đủ
  khi đọc tĩnh; parity thị giác phải nhìn thật).
- [ ] **Phân tầng nền ở light:** canvas `#f7f7f7`, panel `#ffffff`,
  lớp phụ `#ededed` phân biệt được với nhau; viền `rgba(0,0,0,0.1)`
  thấy được trên nền trắng (đây là lỗi lịch sử: `--bg` và `--surface`
  từng cùng trắng khiến mọi lớp chảy thành một mặt phẳng).
  *Kiểm chứng:* light, nhìn sidebar/inspector/card/composer kề nhau.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về giá trị token; Cần kiểm chứng runtime
  cho cảm nhận phân tầng.
- [ ] **Inspector & composer group ở light:** inspector (nền
  `color-mix(--surface 54%, --bg)`), thẻ mission, roster, feed và
  composer nổi group vẫn đọc rõ, bóng đổ của composer/drawer inspector
  (≤1180px) vẫn đủ tách lớp trên nền sáng.
  *Kiểm chứng:* light ở 1440px và 1000px (inspector dạng drawer).
  *Trạng thái tĩnh:* Cần kiểm chứng runtime.
- [ ] **Ngoại lệ màu hue — phải liệt kê, không được bỏ qua:** toàn bộ
  giao diện group theo monochrome, **ngoại trừ** các màu hue đang cứng
  trong code: trạng thái DM `#4ade80` (replied, xanh lá), `#fbbf24`
  (pending, vàng), `#f87171` (timeout/failed, đỏ) ở `.dm-status-*`
  trong `teamchat.css`; và ngoài phạm vi group: `#e5484d` cho lỗi
  rename bot ở `Sidebar.tsx`. Ở cả hai theme các màu này giữ nguyên.
  Nghiệm thu phải quyết định rõ: chấp nhận ngoại lệ DM (trạng thái có
  kèm nhãn chữ) hay yêu cầu đưa về thang xám như token
  `--success/--warning/--danger`.
  *Kiểm chứng:* mở DM card ở 4 trạng thái, cả dark và light.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) theo nghĩa "ngoại lệ có thật và đã liệt
  kê" — mục này chỉ tích khi quyết định chấp nhận/từ chối đã được ghi lại.
- [ ] **Ảnh/mascot/emoji không bị đảo màu:** chuyển theme không áp
  filter đảo màu lên avatar bot, mascot Diasi hay ảnh đính kèm.
  *Kiểm chứng:* so sánh một tin có ảnh + empty state Diasi ở hai theme.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime (không thấy quy tắc filter
  theo theme khi đọc tĩnh).

## 12. Hiệu năng render

> Mọi ngưỡng đo trong mục này là **ngưỡng nghiệm thu** (đo trên app thật),
> không phải số liệu đã đo. Đọc tĩnh chỉ xác nhận được các cơ chế ở cột
> trạng thái; không mục nào trong mục 12 được tích chỉ bằng đọc code.

- [ ] **Stream không render theo từng token ở tầng React:** các sự kiện
  stream được đệm trong `Map` theo bot và xả xuống state tối đa **1 lần
  mỗi frame** (`requestAnimationFrame`), kể cả khi nhiều bot stream
  song song.
  *Kiểm chứng:* React DevTools Profiler / Performance: một lượt 3 bot
  stream đồng thời, đếm commit của `GroupChatView` theo giây.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về cơ chế (`scheduleFlush` + `streamRaf`,
  huỷ frame khi xong/lỗi); đạt ngưỡng thực tế: Cần kiểm chứng runtime.
- [ ] **Cuộn theo tin mới có điều kiện:** list chỉ tự cuộn xuống khi
  người dùng đang ở gần đáy (<80px, `NEAR_BOTTOM_PX`); đang đọc lịch sử
  ở trên thì stream/tin mới không giật vị trí cuộn.
  *Kiểm chứng:* cuộn lên giữa list, gửi tin, quan sát vị trí cuộn ở cả
  giai đoạn stream và khi tin chốt về.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về cơ chế (`nearBottomRef`); Cần kiểm
  chứng runtime.
- [ ] **Danh sách dài:** mở nhóm có **500 tin** (và một nhóm stress
  1.000 tin): cuộn mượt (không khựng rõ rệt), gõ composer không trễ,
  chuyển group khác rồi quay lại không treo.
  *Kiểm chứng:* dữ liệu test 500/1.000 tin, đo FPS khi cuộn bằng
  Performance panel; ghi lại con số đo được vào biên bản nghiệm thu.
  *Trạng thái tĩnh:* **Rủi ro đã biết** — `GroupChatView` render **toàn
  bộ** `messages` bằng `map`, **không có virtualization** nào trong
  group view/sidebar khi đọc tĩnh. Mục này chỉ tích bằng số đo thật;
  nếu không đạt, hạng mục khắc phục là virtualization hoặc phân trang
  lịch sử, không phải xoá bớt tiêu chí.
- [ ] **Feed inspector không kéo theo toàn bộ lịch sử:** coordination
  feed chỉ lấy 6 tin cuối (`slice(-6)`) và thống kê chỉ đếm trên state
  sẵn có — mở inspector ở nhóm rất dài không gây khựng riêng.
  *Kiểm chứng:* nhóm 1.000 tin, bấm mở/đóng inspector, đo thời gian phản hồi.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về cơ chế cắt 6 tin (`recentActivity`
  là `useMemo`); Cần kiểm chứng runtime.
- [ ] **Preview sidebar — chi phí N+1 đã biết:** mỗi lần nạp danh sách
  group, app gọi `getGroupPreview` cho **từng** group, và mỗi lần gọi
  tải **toàn bộ chi tiết + toàn bộ tin nhắn** của group đó về chỉ để lấy
  tin cuối (`App.tsx` dùng `Promise.all` trên mọi group). Với nhiều
  group đông tin, thời gian/số request nạp sidebar phải vẫn ở mức chấp
  nhận được của đợt nghiệm thu (ghi ngưỡng cụ thể vào biên bản, ví dụ
  sidebar tương tác được trong <2s ở 20 group × 500 tin trên máy chuẩn).
  *Kiểm chứng:* đếm request `GET /api/bot-groups/:id` khi mở app với
  bộ dữ liệu trên; đo thời gian tới khi sidebar dùng được.
  *Trạng thái tĩnh:* **Rủi ro đã biết** (cơ chế xác nhận từ code) —
  khắc phục đúng hướng là endpoint preview gọn phía backend, không phải
  bỏ preview. Chỉ tích bằng đo thật.
- [ ] **Tính toán dẫn xuất được memo hoá:** `botById`, `members`,
  `addableBots`, `chief`, `workingBotIds`, `recentActivity` và các list
  lọc/sắp xếp của sidebar là `useMemo`/`useCallback` — gõ một ký tự vào
  composer không tính lại toàn bộ roster/feed.
  *Kiểm chứng:* Profiler: gõ composer và xem các subtree roster/feed có
  render lại hàng loạt hay không.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về memo hoá nguồn; Cần kiểm chứng runtime
  bằng Profiler (component con chưa chắc đã được `memo` hoá).
- [ ] **Thought/narration bị chặn kích thước:** vùng thought của bubble
  stream chỉ giữ 1.500 ký tự cuối/bot; trích đoạn feed bị chặn 110 ký
  tự (activity) và 72 ký tự (live row) — lượt stream rất dài không làm
  DOM phình theo độ dài suy luận.
  *Kiểm chứng:* lượt suy luận dài bất thường, đo số node/kích thước DOM
  của bubble và inspector.
  *Trạng thái tĩnh:* ĐẠT (tĩnh) về các hằng số chặn trong
  `GroupChatView.tsx`.
- [ ] **Avatar không gây layout shift:** avatar ở mọi kích thước cố định
  (28/36/38/40px tuỳ surface) được giữ chỗ trước khi ảnh/emoji sẵn sàng;
  danh sách không nhảy khi avatar tải xong.
  *Kiểm chứng:* throttle mạng, mở nhóm nhiều member, quan sát CLS bằng
  Performance panel.
  *Trạng thái tĩnh:* Cần kiểm chứng runtime.

---

## Tổng hợp gap đã biết (không được tích thay bằng các mục trên)

| # | Gap | Mức | Mục liên quan | Bằng chứng |
|---|---|---|---|---|
| G1 | Modal nhóm chưa có focus trap / Escape / trả focus | Cao (a11y) | 9 | `ModalShell` trong `BotGroupManager.tsx` không có handler phím/trap |
| G2 | Mention chưa đủ mẫu combobox ARIA (`role="combobox"`, `aria-activedescendant`, `id` cho option) | Trung bình (a11y) | 9 | `GroupChatView.tsx`, `MentionDropdown` trong `GroupMessageParts.tsx` |
| G3 | Rename nhóm: **chưa có backend API** và chưa có UI | Cao (thiếu tính năng) | 3 | Không có route/UI rename trong `botGroups.ts`, `braining/dias-core/src/server/mod.rs` |
| G4 | Tạo nhóm chưa chọn được chief, chưa có preview đội hình; modal là một màn hình, chưa phải wizard nhiều bước | Trung bình | 2 | `NewGroupModal`, `apiCreateGroup(name, botIds)` |
| G5 | Hàng group ở sidebar chưa có chief badge và chưa có chỉ dấu đang hoạt động | Trung bình | 1 | `GroupRow` trong `Sidebar.tsx` |
| G6 | `/help` của group liệt kê `/compact`, `/resume` nhưng group không xử lý hai lệnh này (rơi vào "unknown") | Trung bình | 5 | `SLASH_COMMANDS` (`slashCommands.ts`) vs nhánh xử lý trong `GroupChatView.tsx` |
| G7 | Composer chưa có chỉ dấu thường trực về chế độ trả lời (mention trực tiếp vs chief điều phối) trước khi gửi | Thấp–Trung bình | 5 | `GroupChatView.tsx` (chỉ có chỉ dấu sau khi gửi) |
| G8 | Chưa có "danger zone" dạng section có nhãn; xoá nhóm đang là icon + modal xác nhận | Thấp | 3 | Header `GroupChatView.tsx`, `DeleteGroupModal` |
| G9 | `--muted` trên `--surface-2` ở light ≈ 4.29:1 (<4.5:1 cho chữ thường) — cần soi từng vị trí | Trung bình (a11y) | 9, 11 | Token trong `theme.css` |
| G10 | Màu trạng thái DM dùng hue cứng, lệch nguyên tắc monochrome | Thấp (cần quyết định) | 4, 11 | `.dm-status-*` trong `teamchat.css` |
| G11 | Chưa virtualization cho transcript dài; preview sidebar tốn N+1 request tải toàn bộ tin | Trung bình (hiệu năng) | 12 | `GroupChatView.tsx`, `getGroupPreview` + `App.tsx` |
| G12 | Chưa có onboarding riêng cho group (ngoài placeholder xoay vòng) | Thấp | 7 | Không có surface onboarding group ngoài empty state |

## Ký nghiệm thu

| Hạng mục | Kết quả |
|---|---|
| Người nghiệm thu / ngày | |
| Build / commit được nghiệm thu | |
| Môi trường (OS, kích thước cửa sổ, theme, locale) | |
| Số mục đạt / tổng số mục | |
| Gap còn mở (theo mã G1–G12) | |
| Quyết định: Đạt / Đạt có điều kiện / Chưa đạt | |

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
