# REPORT — a11y-dialogs (cụm 9 Accessibility, P0)

- Worker: `a11y-dialogs`, branch `worker/gui-a11y-dialogs` (từ `origin/main`, HEAD gốc `44c68ae`), worktree `~/workspace/wt-gui-a11y-dialogs`.
- File duy nhất đã sửa: `boom-desktop/src/components/BotGroupManager.tsx`, chỉ trong 3 section `ModalShell`, `NewGroupModal`, `DeleteGroupModal` (+ constant `FOCUSABLE_SELECTOR` và `useId` trong import của cùng file, phục vụ trực tiếp các section đó).
- Không chạm: `MemberAvatarStack`, `GroupListView`, `GroupDetailView` (kiểm chứng bằng `git diff` — diff chỉ nằm trong các section trên), và các file cấm sửa (`GroupChatView.tsx`, `styles/teamchat.css`, `lib/botGroups.ts`, `public/locales/*.json`). Không sửa `GroupSettingsModal` (không nằm trong file này). Không đổi layout/styling thị giác, không đổi logic submit/API, không thêm tính năng/dữ liệu giả.

## 1. ModalShell — Escape, focus trap, restore + initial focus

- Escape-to-close: listener `keydown` capture trên `document`; `Escape` → `stopPropagation()` + gọi `onClose` mới nhất qua ref (`onCloseRef`, vì caller truyền inline closure đổi identity mỗi render — nếu đưa `onClose` vào dependency của effect thì effect chạy lại và cướp focus).
- Focus trap cơ bản: cùng listener xử lý `Tab`/`Shift+Tab` — focus ở phần tử đầu + Shift+Tab thì vòng về cuối, ở phần tử cuối + Tab thì vòng về đầu, focus nằm ngoài panel thì kéo về trong panel; không có phần tử focusable nào thì `preventDefault()` và focus vào chính panel.
- Lưu/khôi phục focus: phần tử mở modal được capture bằng lazy `useState` initializer ngay ở lần render đầu tiên (trước khi DOM commit) — đọc `document.activeElement` trong effect là quá muộn với con có `autoFocus` (focus đã vào dialog, sẽ nhầm phần tử trong dialog là phần tử mở). Cleanup của effect (unmount) trả focus về phần tử đó nếu nó vẫn `isConnected` và không nằm trong panel.
- Initial focus: nếu focus đã ở trong dialog (vd input `autoFocus` sẵn có của `NewGroupModal` — giữ nguyên, không cướp), ngược lại focus phần tử focusable đầu tiên; không có thì focus panel. Panel nhận `ref` + `tabIndex={-1}` để làm fallback đó.
- Danh sách focusable: selector `a[href], button/textarea/input/select:not([disabled]), [tabindex]:not([tabindex="-1"])`, lọc bỏ `hidden`/input `type="hidden"`. Cố ý KHÔNG lọc bằng `offsetParent`/`getClientRects` (null/rỗng với ancestor `position: fixed` và dưới jsdom — sẽ loại nhầm mọi phần tử).
- ARIA dialog: giữ nguyên pattern sẵn có `role="dialog" aria-modal="true" aria-label={label}` trên backdrop. KHÔNG chuyển sang `aria-labelledby`: heading của từng modal con không đồng nhất với accessible name mong muốn (vd `DeleteGroupModal` heading là câu hỏi xoá, còn `label` là tiêu đề + tên nhóm), gán `labelledby` sẽ đổi accessible name của dialog. Ghi rõ đây là lựa chọn có chủ ý, không phải thiếu sót.

## 2. NewGroupModal — label liên kết + fieldset/legend

- Input tên nhóm: `<label htmlFor={nameId}>` + `<input id={nameId}>`, `nameId` từ `useId()` (React 18, duy nhất theo instance).
- Lỗi form: `<p role="alert" id={formErrorId}>`; input đồng thời nhận `aria-invalid` + `aria-describedby={formErrorId}` khi có lỗi (thuần ARIA, không đổi thị giác/logic).
- Lựa chọn thành viên: `<div>` + `<label>` bọc nhóm checkbox được thay bằng `<fieldset className="mb-4">` + `<legend>` giữ nguyên class text/spacing của label cũ (`mb-1 block text-xs text-[var(--muted)]`, gồm cả text đếm đã chọn/quy tắc số lượng). Tailwind preflight (`@tailwind base` trong `tokens/theme.css`) đã reset margin/padding/border của `fieldset`/`legend`, nên không kỳ vọng thay đổi thị giác. Các `<label>` bọc từng checkbox giữ nguyên như cũ.

## 3. DeleteGroupModal — lỗi role="alert"

- Vùng `deleteError`: thêm `role="alert"` (giữ nguyên class/nội dung). `ModalShell` không có vùng lỗi riêng; hai vùng lỗi còn lại trong phạm vi 3 component đã xử lý ở mục 2 — không còn thông báo lỗi nào khác trong 3 section này thiếu `role="alert"`.

## Giới hạn / xung đột đã ghi nhận (không bịa cách vòng)

- Focus trap là bản cơ bản cho MỘT modal tại một thời điểm — đúng với mọi call site hiện tại của `ModalShell` (chỉ `NewGroupModal`/`DeleteGroupModal`, không lồng nhau). Nếu sau này hai `ModalShell` lồng nhau thật, cả hai listener Escape đều bắn và cần cơ chế stack/top-most riêng — ngoài phạm vi việc này.
- Chưa verify bằng trình duyệt/screen reader thật: không mở app để kiểm tra thứ tự focus bằng mắt hay NVDA/VoiceOver trong lượt này. Mức verify đạt được là code + `tsc` (bên dưới); khuyến nghị vòng QA tích hợp kiểm tra tay: mở modal từ nút, Tab vòng đủ một lượt, Escape đóng và focus trở về đúng nút đã mở.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (symlink `node_modules` từ main tree để chạy, đã gỡ symlink trước commit; symlink vốn bị gitignore và không nằm trong commit): **PASS** (exit 0, không có output lỗi). Đã chạy lại sau lần sửa cuối cùng của file, kết quả vẫn PASS.
- `git diff` trước commit: 1 file, chỉ các section được phép sửa.
