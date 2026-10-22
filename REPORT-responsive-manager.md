# REPORT — worker/gui-responsive-manager (cụm 10 Responsive)

- Branch: `worker/gui-responsive-manager` (từ `origin/main` @ 44c68ae)
- File duy nhất sửa: `boom-desktop/src/components/BotGroupManager.tsx` — **chỉ className Tailwind**, không đổi logic/API/copy, không sửa CSS, không chạm `MemberAvatarStack` (định nghĩa nguyên vẹn trong diff), không chạm các file cấm (GroupChatView.tsx, teamchat.css, botGroups.ts, locales).
- Kiểm chứng: `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules symlink từ main tree, đã gỡ symlink trước commit) → **PASS, exit 0, không có output lỗi** (chạy 2 lần).
- Chưa verify trực quan bằng screenshot ở 320–480px (worker này không có bước render/browser trong phạm vi); các thay đổi là class utility thuần, rủi ro runtime ~0, nhưng main agent nên chụp kiểm khi tích hợp/remount.

## Đã làm

### 1. Container chính co đúng, hết tràn ngang do nội dung dài
- Root `BotGroupManager`, root/loading/error của `GroupListView` và `GroupDetailView`: thêm `min-w-0` (flex/grid item mặc định `min-width:auto` là nguyên nhân tràn khi tên nhóm/tin nhắn dài).
- Tên nhóm, tên bot, thông báo lỗi, meta: thêm `min-w-0 + break-words` (kèm `flex-1` ở nơi là flex child) thay vì đẩy tràn ngang; nút icon đi kèm thêm `shrink-0` để không bị bóp méo.
- Hàng member trong card nhóm: `flex-wrap` để avatar stack + nhãn số member rớt dòng khi hẹp thay vì tràn.

### 2. Grid list thích ứng
- `GroupListView` (cả grid thật lẫn skeleton loading): `grid-cols-1 sm:grid-cols-2` → `grid-cols-1 md:grid-cols-2`.
- Lý do đổi breakpoint: breakpoint Tailwind tính theo **viewport**, trong khi manager sống trong nội dung Settings bị trừ aside `w-60` (240px) + padding. Ở viewport 640–767px, `sm:grid-cols-2` đã lên 2 cột khi bề rộng thật của manager chỉ còn ~350–480px → card bị crushed. `md:` (768px) vẫn chưa lý tưởng tuyệt đối (xem Giới hạn) nhưng giảm rõ vùng crushed, và là class breakpoint chuẩn dự án đang dùng (Marketplace dùng `md:grid-cols-2`).

### 3. Hàng action wrap thay vì tràn
- Header list (reload / New Group), header detail (back / Delete), footer của `NewGroupModal` và `DeleteGroupModal`, banner lỗi (Retry), hàng add-bot (select + Add), composer (send-as select + input + nút Send): thêm `flex-wrap` (+ `gap-2` nơi trước đây chưa có), control chính thêm `min-w-0 flex-1 basis-40` để wrap có điểm gãy thật, nút bấm thêm `shrink-0`.
- Composer: select "send as" ở hẹp là `w-full max-w-full`, từ `sm:` trở lên khôi phục `w-auto max-w-36` như cũ; bubble tin nhắn `max-w-[85%]` ở hẹp, `sm:max-w-[80%]` như cũ.
- Ghi nhận: trong `BotGroupManager.tsx` **không có** nút Settings/Set chief — các nút đó nằm ở `GroupChatView.tsx` (file cấm sửa, thuộc worker khác). Hàng action tương ứng trong file này là Delete (header detail + card), remove-member, reload/New Group — tất cả đã được wrap ở trên.

### 4. ModalShell không vượt viewport
- Overlay đã có `p-4` (gutter 16px mỗi bên); panel: thêm `mx-auto min-w-0`, giữ `w-full` + `maxWidth` do caller truyền (`max-w-md` NewGroup, `max-w-sm` DeleteGroup) — panel không bao giờ rộng hơn viewport trừ gutter.
- Padding panel `p-5` → `p-4 sm:p-5`: ở 320px lấy lại 8px bề ngang cho nội dung, từ `sm:` giữ nguyên như cũ.

## Giới hạn còn lại — KHÔNG tuyên bố đã fix triệt để

1. **Aside `w-60` của SettingsModal (ngoài phạm vi, không sửa):** `SettingsModal.tsx:145` — `<aside className="flex w-60 shrink-0 flex-col …">`, không có breakpoint thu gọn/sập. Hệ quả tại viewport 320–480px: modal Settings `w-full max-w-5xl` trong overlay `p-4` → vùng nội dung = viewport − 32 (gutter) − 240 (aside) − 48 (padding `p-6` của vùng content) ≈ **0–160px**. Mọi mitigation trong manager (min-w-0, wrap, grid 1 cột) chỉ giúp nội dung **không tràn ngang và tự xếp dọc trong khoảng hẹp đó**, chứ không tạo thêm được bề rộng thật. Muốn fix triệt để phải sửa SettingsModal (aside sập thành icon-rail/overlay ở hẹp, hoặc giảm padding content) — việc của main agent/worker phụ trách SettingsModal, không nằm trong branch này.
2. **Manager hiện không được mount (quan trọng):** default export `BotGroupManager` **không được import/mount ở đâu trong App** — đã kiểm chứng bằng grep trên `boom-desktop/src`: chỉ có named export `NewGroupModal` được dùng (`App.tsx`, mount ở App.tsx:430), `DeleteGroupModal`/`MemberAvatarStack` được dùng ở `GroupChatView.tsx`/`Sidebar.tsx`; comment ở `SettingsModal.tsx:14` nhắc "Bot Groups: BotGroupManager" nhưng code SettingsModal không render nó. Do đó giá trị thực tế của đợt responsive này: (a) `ModalShell`/`NewGroupModal`/`DeleteGroupModal` hưởng lợi ngay vì đang được dùng thật; (b) phần `GroupListView`/`GroupDetailView`/root manager **chỉ có giá trị khi main agent quyết định remount** BotGroupManager (ví dụ vào section Bot Groups của Settings). Worker này **không tự remount** theo kỷ luật được giao.
3. Breakpoint grid vẫn tính theo viewport, không theo container (dự án chưa dùng container queries) — khi remount vào container rộng hơn Settings thì `md:grid-cols-2` vẫn an toàn, chỉ là lên 2 cột muộn hơn trước ở viewport 640–767px.
