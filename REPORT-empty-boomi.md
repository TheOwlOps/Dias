# REPORT — worker/gui-empty-boomi (cụm 7: Empty states + onboarding)

- **Branch:** `worker/gui-empty-boomi`, tạo từ `origin/main` = `44c68ae` trong worktree riêng `~/workspace/wt-gui-empty-boomi`. Không push/merge, không sửa main tree.
- **File tracked duy nhất sửa:** `boom-desktop/src/components/BoomiEmptyState.tsx` (+ file REPORT này, mới ở gốc worktree). Không đụng `GroupChatView.tsx`, `teamchat.css`, `lib/botGroups.ts`, `locales/*.json` hay file khác.

## Thay đổi (đúng Scope A của empty-design)

1. **Nút phụ optional** — props mới `secondaryActionLabel?: string` + `onSecondaryAction?: () => void`, có doc-comment. Chỉ render khi có **đủ cả cặp** (giống điều kiện nút chính `actionLabel && onAction`, qua `hasAction` / `hasSecondaryAction`). Cả hai nút nằm trong cùng một hàng: `<div className="flex flex-wrap gap-2 justify-center">`, hàng chỉ xuất hiện khi có ít nhất một nút hợp lệ.
   - Style nút phụ: file gốc chỉ có **một** pattern nút duy nhất — border/surface (`btn-hover … border border-[var(--border)] bg-[var(--surface-2)] … hover:bg-[var(--surface-hover)]`) — nên nút phụ dùng đúng pattern đó, không bịa màu/token mới. Nút chính giữ **nguyên chuỗi class byte-for-byte** (kể cả `mt-4` vẫn nằm trên nút, hàng flex không cộng margin), nên vị trí/khoảng cách của nút chính không đổi.
2. **Slot `children?: ReactNode`** — render **dưới** `description`, **trên** hàng nút, bọc `<div className="w-full max-w-[420px]">` (nới cho steps/avatar stack; `description` giữ nguyên `max-w-[300px]`). Doc-comment ghi rõ: slot chỉ cho hàng minh hoạ/steps ngắn hoặc avatar stack, **cấm** nhét form/list dài. Không truyền `children` → không render thêm gì.
3. **`role` suy từ animation** — trước đây cứng `role="status"` (đã kiểm chứng trong file gốc, dòng 39). Nay: `role={animation === "error" ? "alert" : "status"}`. `BoomiStatus` có `"error"` (BoomiAvatar.tsx:7) nên phép so sánh hợp lệ.
4. Không thêm icon/màu/CSS mới; class dùng lại đều đã có trong file (flex/gap/border/surface vars) hoặc đúng spec (`flex flex-wrap gap-2 justify-center`, `w-full max-w-[420px]`). Import mới duy nhất: `import type { ReactNode } from "react"` (type-only, không dependency mới).

## Tương thích ngược — call-site đã kiểm chứng

Tất cả call-site hiện tại đều **không** truyền `secondaryActionLabel` / `onSecondaryAction` / `children`, grep toàn `boom-desktop/src`:

| Call-site | Props đang dùng | Hành vi sau thay đổi |
|---|---|---|
| `Sidebar.tsx:707` | `sleeping`, size 48, cặp action (hoặc `undefined` cả cặp khi đang search) | Không đổi: role `status`, nút chính nguyên class; search-mode không nút → không có hàng nút |
| `ToolManager.tsx:369` | `error` + nút Retry | **Delta duy nhất có chủ đích theo spec 3:** role `status` → `alert` (đúng ngữ nghĩa lỗi + nút retry). Nội dung/nút không đổi |
| `ToolManager.tsx:380` | `idle`, không action | Không đổi |
| `Marketplace.tsx:414` | `idle`, không action | Không đổi |
| `Marketplace.tsx:438` | `idle`, không action | Không đổi |
| `BotGroupManager.tsx:375` | `sleeping` + cặp action | Không đổi (như Sidebar) |
| `GroupChatView.tsx:702` | `waving`, size 112, không action | Không đổi |
| `ChatView.tsx:15` | chỉ `import`, không render JSX nào (pre-existing) | Không ảnh hưởng |

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **sạch, exit 0, không output lỗi** (node_modules là symlink sang main tree, đã `git check-ignore` xác nhận ignored, không commit).
- `git diff` tự rà: chỉ `BoomiEmptyState.tsx` thay đổi như trên; không file tracked nào khác.

## Rủi ro / lưu ý

- Call-site có nút (Sidebar, BotGroupManager, ToolManager-error) nay có thêm một `<div>` bọc hàng nút trong DOM — hiển thị thị giác giữ nguyên vì class nút chính không đổi và `mt-4` vẫn ở trên nút; chỉ khác nếu có CSS/test nào chọn nút theo quan hệ cha-trực-tiếp (grep trong repo: không thấy selector/test nào như vậy).
- `role="alert"` ở trạng thái lỗi ToolManager sẽ được screen reader đọc ngay khi xuất hiện — đúng ý spec, nhưng là thay đổi hành vi a11y duy nhất chạm call-site cũ.
- `children` falsy (`""`, `0`) không render, nhất quán với pattern `{description && …}` sẵn có trong file.
