# REPORT — perf-sidebar (cụm 12: Hiệu năng render)

- **Branch:** `worker/gui-perf-sidebar`, tạo từ `origin/main` @ `44c68ae`.
- **Worktree:** `~/workspace/wt-gui-perf-sidebar`. Không push, không merge.
- **File sửa:** CHỈ `boom-desktop/src/components/Sidebar.tsx` (+120/−58).
  File cấm sửa (GroupChatView.tsx, teamchat.css, botGroups.ts, locales/*.json)
  không đụng. Không đổi hành vi người dùng nhìn thấy, không đổi cấu trúc JSX,
  không virtualization, không đổi logic loading/empty/drag/search.
- **Kiểm chứng:** `npx tsc --noEmit` trong `boom-desktop` của worktree
  (node_modules symlink từ main tree, đã gỡ symlink trước commit):
  **PASS** — exit 0, không có lỗi nào được in ra.
- **Bản chất:** đây là **tối ưu tĩnh** dựa trên phân tích tính ổn định của
  tham chiếu props. Không có benchmark đo trước/sau — không bịa số liệu.

## 1. Từng thay đổi

### 1.1. `React.memo` cho các row của danh sách hợp nhất (việc chính)

| Component | Trước | Sau |
|---|---|---|
| `GroupRow` | function thường | `const GroupRow = memo(function GroupRow …)` — so sánh props mặc định (shallow) |
| `TeammateRow` (bot row, cùng pattern) | function thường | `const TeammateRow = memo(function TeammateRow …)` — shallow mặc định |
| `RenameRow` (row con của TeammateRow) | function thường | `const RenameRow = memo(function RenameRow …)` — shallow mặc định |

Không custom comparator: mọi prop đều là primitive hoặc tham chiếu đơn lẻ
(xem §2), shallow mặc định là đủ và an toàn nhất (không nuốt update thật).

### 1.2. Ổn định tham chiếu để memo có tác dụng thật

- `GroupRow.members`: trước đây tính inline mỗi render (array mới mỗi lần).
  Nay bọc `useMemo(..., [group.bot_ids, bots])` — deps là đúng hai input mà
  phép tính cũ đọc; kết quả từng phần tử giữ nguyên công thức cũ
  (`{ id, name, avatar_emoji: ?? "" }`).
- `TeammateRow`: hai closure inline truyền cho `RenameRow` được thay bằng
  `handleRenameDone = useCallback(..., [onBotsChanged])` và
  `handleRenameCancel = useCallback(..., [])` — thân hàm y hệt cũ.
- Các handler trong `Sidebar` được `useCallback` hoá, thân hàm không đổi:
  - `startCreatingBot` — deps `[collapsed, onToggle]`.
  - `closeAnd` (factory đóng menu) — deps `[]` (chỉ dùng `setMenuOpen` ổn định).
  - `toggleMenu` mới — thay 2 closure inline `() => setMenuOpen(v => !v)`
    (nút menu ở cả hai nhánh collapsed/expanded), deps `[]`.
  - `beginDrag` — deps `[orderedEntries]` (closure `move` đọc `orderedEntries`
    làm fallback khi `dragOrderRef.current` rỗng; còn lại chỉ đọc ref/setState).
  - `onRowClickCapture` — deps `[]` (chỉ đọc `suppressClickRef`).
  - `handleQueryChange` — thay `onChange` inline của ô search, deps `[]`.
  - `handleBotCreated` / `handleCreateBotCancel` — props `onCreated`/`onCancel`
    của `CreateBotDialog`, deps `[onBotsChanged]` / `[]`.
  - `handleTemplatesDone` / `handleTemplatesCancel` — props `onDone`/`onCancel`
    của `BotTemplatePicker`, deps `[onBotsChanged]` / `[]`.
- Các danh sách đã lọc/sắp xếp vốn đã ổn định từ trước và **giữ nguyên**:
  `filtered`, `filteredGroups`, `baseEntries`, `orderedEntries` đều đã là
  `useMemo` trên origin/main — không cần sửa, chỉ ghi nhận chúng là nền để
  memo của row hoạt động (phần tử `group`/`bot` trong đó là cùng một object
  reference mà parent truyền vào).

### 1.3. Hoist hằng số ra khỏi component

Trước đây các object/array sau được cấp phát mới mỗi lần render; nay là
hằng số module (giá trị y hệt, chỉ đổi nơi khai báo):

- `SK_ROW_STYLE = { padding: "8px 12px" }` — dùng cho 2 hàng skeleton.
- `SK_META_STYLE = { flex: 1, minWidth: 0, display: "flex", flexDirection: "column", gap: 8 }`
  — dùng cho 2 khối meta skeleton (trước đây khai báo inline 2 lần).
- `SK_STACK_STYLE = { padding: "4px 2px" }` — khối skeleton bots.
- `DELETE_ERROR_STYLE = { color: "#e5484d" }` — dòng lỗi xoá bot trong TeammateRow.
- `GROUP_SKELETON_INDICES = [0, 1]`, `BOT_SKELETON_INDICES = [0, 1, 2, 3, 4]` —
  thay `Array.from({ length: 2 })` / `Array.from({ length: 5 })` trong các map
  skeleton. Key render không đổi (`gsk-${i}` và `i`, giá trị phần tử bằng đúng
  index cũ).

Import React thêm `memo, useCallback` (dòng 1).

## 2. Vì sao an toàn — tham chiếu props nào đã ổn định

Khi `Sidebar` tự re-render vì state nội bộ của chính nó (gõ phím vào ô
search — trường hợp audit nêu, mở/đóng menu, đổi `dragKey` khi kéo, mở dialog),
props từ parent **không thay đổi reference**, và:

- `GroupRow` nhận: `group` (phần tử của `groups`/`filteredGroups` — cùng
  object), `preview = groupPreviews[group.id]` (cùng object trong record),
  `active` (boolean), `bots` (prop truyền thẳng), `onSelect = onSelectGroup`
  (Sidebar truyền thẳng prop của mình, không bọc wrapper — trước đây cũng vậy).
  → Row không đổi dữ liệu sẽ bail out khỏi render.
- `TeammateRow` nhận: `bot` (cùng object), `active` (boolean),
  `onSelect = onSelectBot`, `onBotsChanged` — đều truyền thẳng, không wrapper.
- `RenameRow` nhận: `bot` + hai callback đã `useCallback` hoá ở §1.2.
- Không hook nào bị gọi có điều kiện: mọi `useCallback`/`useMemo` mới đều nằm
  trước mọi early-return trong component của chúng.
- Logic loading/empty/drag/search: **không một biểu thức điều kiện nào bị
  chạm** — diff chỉ đổi *thân* của các khối skeleton và *reference* của
  handler/style, không đổi điều kiện hiển thị, thứ tự, key hay nội dung text.

## 3. Giới hạn còn lại (nói thẳng, ngoài phạm vi file được phép sửa)

1. **`App.tsx` tạo lại handler mỗi render.** `sidebarProps` trong
   `App.tsx` (dòng ~266) là object literal với các closure inline
   (`onSelectBot`, `onSelectGroup`, `onBotsChanged`, `onToggle`…) được tạo mới
   mỗi lần App render. File này ngoài phạm vi (chỉ được sửa `Sidebar.tsx`).
   Hệ quả: khi App re-render (vd state ở tầng App thay đổi theo stream frame),
   các handler prop đổi identity và memo của row bị vô hiệu cho lượt đó.
   Memo trong branch này phát huy đầy đủ với các re-render xuất phát từ state
   nội bộ của Sidebar (gõ phím, menu, drag, dialog) và mỗi khi parent truyền
   reference ổn định. Muốn khép kín cả đường stream, integrator/chủ App cần
   `useCallback` cho các handler trong `sidebarProps` (hoặc `useMemo` cho cả
   object) ở `App.tsx` — **chưa làm, không thuộc branch này**.
2. **`GroupRow` vẫn nhận toàn bộ mảng `bots`.** Mỗi khi identity của `bots`
   đổi, mọi GroupRow đều re-render (cần mảng để resolve member). Đổi
   signature (vd truyền sẵn members) sẽ xung đột trực tiếp với pattern
   `groupMembers(group, bots)` của branch sidebar-tsx — giữ nguyên có chủ đích.
3. **Rail khi collapsed không được tách component.** Trên origin/main, các nút
   rail (bot/group) là JSX inline trong `Sidebar`, không phải component riêng.
   Tách chúng thành component memo sẽ là đổi cấu trúc JSX và đâm thẳng vào
   phần rail mà sidebar-tsx đang viết lại — cố ý không làm. Rail ngắn, render
   cùng Sidebar.
4. **`Logo` không được memo**: component này được định nghĩa trong file nhưng
   **không hề được dùng** trên origin/main — memo hoá code chết là code trang
   trí, để nguyên không đụng.
5. `MemberAvatarStack` (trong `BotGroupManager.tsx`, ngoài phạm vi sửa) chưa
   memo; phần kiểm soát được từ `Sidebar.tsx` là identity ổn định của mảng
   `bots` truyền xuống nhờ `useMemo` ở §1.2.

## 4. ⚠️ Điểm có thể xung đột khi merge với `worker/gui-sidebar-tsx`

Branch sidebar-tsx (từ cùng `origin/main`) sửa cùng file: thêm helper
`groupMembers`, chief badge trong GroupRow, viết lại rail collapsed, và đổi
điều kiện gating loading/empty. Các điểm chạm cụ thể:

1. **Khai báo `GroupRow` + khối `members` (xung đột chắc chắn).**
   - Bên này: `function GroupRow({` → `const GroupRow = memo(function GroupRow({`,
     dấu đóng `}` cuối component → `});`, và thân tính `members` được bọc
     `useMemo`.
   - Bên kia: giữ nguyên khai báo function, thay thân tính `members` bằng
     `const members = groupMembers(group, bots);` và thêm chief/aria-label.
   - **Cách gộp gợi ý:** giữ khung memo của branch này, bên trong thay thân
     `useMemo` bằng `groupMembers(group, bots)` với deps `[group, bots]`
     (helper đọc cả `group` nên deps theo `group` an toàn hơn
     `[group.bot_ids, bots]`).
2. **Vùng render danh sách/skeleton (xung đột kề cận).** Sidebar-tsx đổi các
   *điều kiện* quanh skeleton và `orderedEntries` (`filteredGroups.length === 0`,
   bỏ gating `!loadingGroups && !loadingBots`, điều kiện empty mới). Branch này
   không đổi điều kiện nào, chỉ đổi *thân* hai khối skeleton (map qua hằng số
   đã hoist + style hằng số) nằm ngay dưới các điều kiện đó — git có thể báo
   xung đột ở các dòng điều kiện lân cận. Khi gộp: giữ điều kiện của
   sidebar-tsx **và** thân skeleton của branch này.
3. **Rail collapsed (chạm nhẹ).** Sidebar-tsx đổi `groups` → `filteredGroups`
   trong rail và thay icon `Users` bằng `MemberAvatarStack`. Branch này chỉ
   đổi `onClick` của nút **menu** phía trên rail sang `toggleMenu` (khối khác,
   dòng khác) — khả năng tự merge được, integrator kiểm tra lại vùng collapsed.
4. **Dòng import.** Sidebar-tsx sửa dòng import lucide (thêm `Crown`) và dòng
   import `botGroups` (thêm `BotRef`); branch này chỉ sửa dòng import react
   (dòng 1, thêm `memo, useCallback`). Khác dòng — dự kiến tự merge, nhưng cả
   hai đều chạm vùng đầu file nên cần liếc qua khi merge.
5. **Không xung đột dự kiến:** `TeammateRow`/`RenameRow` (sidebar-tsx không
   đụng), các `useCallback` handler (`startCreatingBot`, `closeAnd`,
   `beginDrag`, dialog/search), và hằng số style hoist ở đầu file.

## 5. Không làm (theo đúng phạm vi)

- Không virtualization (danh sách ngắn).
- Không sửa file cấm; không sửa `App.tsx` (chỉ ghi nhận giới hạn ở §3.1).
- Không benchmark, không số liệu hiệu năng bịa.
