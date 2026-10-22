# REPORT — dm-css (cụm 4: DmHandoffCard CSS)

- **Branch:** `worker/gui-dm-css` (worktree `~/workspace/wt-gui-dm-css`)
- **Base:** `origin/main` tại `44c68ae`
- **File tracked duy nhất được tạo:** `boom-desktop/src/components/DmHandoffCard.css` (+ report này)
- **Không sửa:** `teamchat.css`, `DmHandoffCard.tsx`, hay bất kỳ file nào khác. Không push/merge.

## Đã map từ code hiện tại trước khi viết

`DmHandoffCard.tsx` đang render các class: `dm-handoff-card`, `dm-handoff-toggle`,
`dm-handoff-title`, `dm-handoff-detail`, `dm-handoff-row`, `dm-handoff-label`,
`dm-handoff-reply`, `dm-handoff-meta`, `dm-handoff-loading`, `dm-handoff-preview`,
và status theo mẫu legacy `dm-status dm-status-<status>` (status ∈ replied/pending/timeout/failed).
Block CSS cũ của các class này nằm ở `boom-desktop/src/styles/teamchat.css` dòng 639–721
(bản ở base trên): card `border: dashed`, status tô màu theo hue cứng — cả hai đều bị thay thế
bởi sheet mới (solid border, token monochrome, trạng thái phân biệt bằng border-style/cường độ/weight).
Class `tc-msg-time` dùng chung trong toggle là của teamchat, cố ý không định nghĩa lại ở đây.

## Selector chính trong file mới

- Card/layout: `.dm-handoff-card`, `.dm-handoff-card .dm-handoff-toggle` (+ `:hover`, `:focus-visible`),
  `.dm-handoff-card .dm-handoff-title`, `.dm-handoff-card .dm-handoff-detail` (có `border-top`),
  `.dm-handoff-card .dm-handoff-row`, `.dm-handoff-card .dm-handoff-label` (cột 64px ở desktop),
  `.dm-handoff-card .dm-handoff-reply`, `.dm-handoff-card .dm-handoff-meta`,
  `.dm-handoff-card .dm-handoff-loading` (+ `::after` skeleton, `@keyframes dm-handoff-pulse/shimmer`),
  `.dm-handoff-card .dm-handoff-preview`
- Status pill (mẫu mới): `.dm-status-pill` + `.is-replied` / `.is-pending` / `.is-timeout` / `.is-failed`
- Status legacy (markup TSX hiện tại, được style thành pill luôn để không phải chờ TSX):
  `.dm-handoff-card .dm-status` + `.dm-status-replied` / `.dm-status-pending` /
  `.dm-status-timeout` / `.dm-status-failed`
- Phân biệt trạng thái không dùng hue: pending = `border-style: dashed`; failed = `font-weight: 700`
  + border đậm nhất (`color-mix` 60% text); timeout = solid, cường độ trung gian (35%);
  replied = accent-mix (border 45% accent, nền 14% accent). Icon/label đi kèm ở TSX là tín hiệu chính.
- Card: `border: 1px solid var(--border)`, `border-radius: var(--radius-card)` (token = 10px,
  fallback 12px), nền `var(--surface)`; hover pha `var(--surface-2)` bằng `color-mix`;
  `focus-visible` outline 2px `var(--accent)`; text của task/context/reply/preview đều
  `white-space: pre-wrap` + `overflow-wrap: anywhere` + `min-width: 0` ở ô value.
- Responsive `@media (max-width: 520px)`: `.dm-handoff-row` xếp dọc (`flex-direction: column`),
  label bỏ cột cứng (`flex: none; min-width: 0; width: auto`), detail bỏ thụt trái 34px.
- `@media (prefers-reduced-motion: reduce)`: tắt toàn bộ `transition`/`animation` đã thêm.

## Kỷ luật màu — bằng chứng grep 0 hex

Chạy trên `boom-desktop/src/components/DmHandoffCard.css`:

- `grep -nE '#[0-9a-fA-F]{3,8}\b' DmHandoffCard.css` → **không có dòng nào** (exit 1);
  mạnh hơn: `grep -c '#'` → **0** (file không chứa ký tự `#` nào, không hex, không id selector).
- `grep -nE '\b(rgb|rgba|hsl|hsla)\(' DmHandoffCard.css` → **không có dòng nào**.
- Mọi màu chỉ qua `var(--bg/--surface/--surface-2/--border/--text/--muted/--accent)`,
  `color-mix(in srgb, …)` và `transparent`.

## Typecheck

- `npx tsc --noEmit` trong `boom-desktop` của worktree → **exit 0, không lỗi** (CSS không ảnh hưởng
  typecheck, vẫn chạy theo kỷ luật).
- `node_modules` của worktree được symlink (ignored) sang main tree để chạy tsc; symlink đã xoá sau
  khi chạy, không commit (git status trước commit chỉ có 2 file mới).
- Kiểm tra cú pháp phụ: parse file CSS bằng postcss (từ node_modules của main tree) → **OK, 30 rules**.

## Specificity / thứ tự import

Selector được qualify theo parent (`.dm-handoff-card .x`, specificity 0-2-0) nên thắng block cũ
single-class (0-1-0) trong `teamchat.css` kể cả khi thứ tự import chưa lý tưởng — không dùng
chiêu tăng specificity bẩn hơn mức này. Dù vậy, thứ tự import yêu cầu khi tích hợp vẫn là:
**sheet mới phải đến sau `teamchat.css` cho tới khi block cũ bị xoá** (sau khi xoá thì thứ tự không còn quan trọng).

## PATCH TÍCH HỢP CÒN LẠI (cho main agent — worker này không tự làm)

1. **Xoá block DM cũ trong `boom-desktop/src/styles/teamchat.css`:** xoá từ dòng comment
   `/* ---- Bot-to-bot DM handoff card (collapsed by default) ---- */` tới hết rule
   `.dm-status-timeout, .dm-status-failed { … }` (dòng 639–721 ở base `44c68ae`; gồm toàn bộ
   `.dm-handoff-*`, `.dm-status`, `.dm-status-*`). Không xoá các phần khác của file.
2. **Thêm import CSS** — chọn một trong hai, ưu tiên (a):
   a. Trong `DmHandoffCard.tsx` thêm `import "./DmHandoffCard.css";` (đúng convention của
      `BotPanel.tsx`/`Sidebar.tsx`/`BotAvatar.tsx`). Lưu ý: cách này an toàn tuyệt đối chỉ khi đã
      làm bước 1; nếu chưa xoá block cũ, specificity của sheet mới vẫn thắng như ghi ở trên.
   b. Hoặc trong `GroupChatView.tsx`, ngay **sau** `import "../styles/teamchat.css";` (dòng 62 ở base),
      thêm `import "../components/DmHandoffCard.css";` — dùng cách này nếu muốn tích hợp CSS
      trước khi xoá block cũ.
3. **(Tuỳ chọn, thuộc worker TSX/main, không chặn CSS này)** Đổi markup status trong
   `DmHandoffCard.tsx` từ `` `dm-status dm-status-${dm.status}` `` sang
   `` `dm-status-pill is-${dm.status}` `` kèm icon theo trạng thái. CSS mới đã style cả hai mẫu
   nên bước này làm lúc nào cũng được.
