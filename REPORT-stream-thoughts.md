# REPORT — worker/gui-stream-thoughts (cụm 5 Stream states: Thoughts)

- Worktree: `~/workspace/wt-gui-stream-thoughts`, branch `worker/gui-stream-thoughts`, tạo từ `origin/main` (`44c68ae`).
- File tracked duy nhất sửa: `boom-desktop/src/components/Thoughts.tsx` (+ file REPORT này ở gốc worktree). Không sửa GroupChatView.tsx, teamchat.css, lib/types.ts, locales hay file khác. Không push/merge.
- Kiểm chứng: `npx tsc --noEmit` trong `boom-desktop` của worktree (symlink ignored `node_modules` từ main tree, không commit) → **sạch, exit 0, không output**.

## Thay đổi (đúng 6 mục thiết kế stream-design Lát B)

1. **Prop optional `narration?: string`** — khi `live && narration`, render thêm một `<li class="thoughts-step">` ở **cuối** `<ol>`, nội dung trong `<span class="thoughts-step-narration">` (đúng class sẵn có của step phase `narration`/`thought` trong file + `grokchat.css`), icon `CheckCircle2` trong `thoughts-step-icon` như mọi step, không có hậu tố thời gian (prop không mang `atMs`). Hoàn toàn tách khỏi khối `thoughts-live-thought` của `thoughtText`. Không truyền prop / không live → không render gì thêm.
2. **Sửa affordance chết khi live** — trước: `open = live || userOpen` nên bấm toggle lúc live không có tác dụng nhưng nút vẫn trông như bấm được. Nay khi live: `onClick={undefined}` (bỏ handler tường minh), `aria-expanded` giữ `true` (vì `open` vẫn true), `aria-disabled={true}`, con trỏ mặc định qua inline `style={{ cursor: "default" }}`. Khi không live: handler/aria/style y hệt cũ (`aria-disabled`/`style` là `undefined` → không render attribute).
   - Ghi chú CSS: đã grep `grokchat.css` — không có class sẵn nào đặt `cursor: default` cho `.thoughts-toggle` (chỉ có `.gc-*-btn:disabled`/`.gc-send:disabled` của component khác, không tái dùng được). Inline style trong chính Thoughts.tsx giải quyết không cần sửa CSS; **không cần CSS mới, không nợ CSS sau**.
3. **Icon lỗi `XCircle`** — helper `isErrorStep(s)`: `phase === "error"` → lỗi; `phase === "tool_result"` kèm `detail` kết thúc bằng `:error` → lỗi. Bằng chứng backend: harness phát `tool_result` thất bại với detail dạng `"<tool>:error"` (`crates/boom-core/src/harness/react.rs`, test `failed_tool_result_marks_error_in_detail` khẳng định `detail == "shell_run:error"`); tool thành công detail chỉ là tên tool thuần nên không false-positive với tool chứa chữ "error" trong tên. Áp đúng chỗ render icon duy nhất trong vòng map: spinner (live + step cuối) vẫn ưu tiên cao nhất, rồi `XCircle`, rồi `CheckCircle2` như cũ.
4. **Ẩn "+0.0s"** — span `thoughts-step-time` chỉ render khi `s.atMs >= 100`; các giá trị ≥100 giữ nguyên format `+{(atMs/1000).toFixed(1)}s`.
5. **Không render `<ol>` rỗng** — `<ol class="thoughts-steps">` chỉ render khi `steps.length > 0 || showNarration`. Trường hợp live + steps rỗng + không `thoughtText` + không `narration`: vẫn render header (giữ nhịp) và không có `<ol>` nào. Hệ quả phụ cùng quy tắc: live + steps rỗng + chỉ có `thoughtText` cũng bỏ `<ol>` rỗng vô nghĩa (trước đây hiện một vệt border-left trống).
6. **Giữ nguyên** `formatDuration`/`phaseLabel`, hành vi persisted (collapse khi xong lượt, summary `chat.thoughtsDoneIn`, toggle sau lượt), early-return `steps.length === 0 && !live → null`.

## i18n

Không dùng key mới nào. Đã grep `boom-desktop/public/locales/en.json`: mọi key file đang dùng (`chat.thinking`, `chat.thoughts`, `chat.thoughtsDoneIn`, `chat.thoughtsSeconds`, `chat.thoughtsMinutes`, `chat.phase_*`) đều đã tồn tại; thay đổi này không cần thêm text (narration là nội dung runtime, icon là lucide sẵn có `XCircle` — cùng icon các component khác trong repo đang import).

## Tương thích ngược với ChatView (caller duy nhất hiện tại)

- Persisted: `<Thoughts steps turnMs />` — không truyền prop mới, render/hành vi y hệt cũ, trừ hai thay đổi có chủ đích của thiết kế áp cả cho persisted: step lỗi hiện `XCircle` thay `CheckCircle2`, và step `atMs < 100` mất hậu tố `+0.0s`.
- Live: `<Thoughts live steps thoughtText liveLabel />` — không truyền `narration` → không có step narration mới. Khác biệt nhìn thấy được khi live: toggle không còn là affordance chết (không click được, cursor default, `aria-disabled`), và `<ol>` rỗng biến mất trong khoảng chờ step đầu tiên khi chỉ có `liveThought` (ChatView chỉ mount live Thoughts khi `liveSteps.length > 0 || liveThought`).

## Rủi ro / lưu ý

- Chưa có caller nào truyền `narration` — prop là hạ tầng chờ cụm stream wiring nối vào (đúng thiết kế Lát B, không phải code trang trí: spec chốt prop trước, caller nối sau). Muốn verify trực quan cần caller truyền narration hoặc test render thủ công.
- Nhận diện lỗi `tool_result` dựa trên quy ước detail `"<tool>:error"` của backend hiện tại; nếu backend đổi định dạng marker, cần sửa `isErrorStep` tương ứng (đã ghi rõ nguồn quy ước trong comment + REPORT này).
- Chưa chạy test render/browser trực quan trong worktree này; kiểm chứng ở mức `tsc --noEmit` sạch + rà diff đúng 1 file tracked.
