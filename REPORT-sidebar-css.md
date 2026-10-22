# REPORT — worker `sidebar-css` (cụm 1 Sidebar, fan-out UI group Boom)

- **Branch:** `worker/gui-sidebar-css` (tạo từ `origin/main` = `8947859` của `~/workspace/boom_git`)
- **Worktree:** `~/workspace/wt-gui-sidebar-css`
- **File tracked duy nhất đã sửa:** `boom-desktop/src/components/Sidebar.css` (+ file report này)
- **Không sửa:** `GroupChatView.tsx`, `styles/teamchat.css`, `lib/botGroups.ts`, `locales/*.json`, `Sidebar.tsx`, `BotGroupManager.tsx` — diff tự rà chỉ gồm 1 CSS + report.
- **Không push / không merge** (đúng kỷ luật worker).

## Thay đổi chính trong `Sidebar.css`

1. **Chief badge (mới) — `.teammate-chief-badge`**
   - Theo hợp đồng markup của worker `sidebar-tsx` như mô tả trong task: `display: inline-flex`, `align-items: center`, `gap: 4px`, pill (`border-radius: var(--radius-pill)`), `font-size: 11px` / `font-weight: 600`, `color: var(--muted)`, `background: var(--surface-2)`, `padding: 1px 7px`, `flex-shrink: 0`.
   - Ellipsis an toàn: `max-width: 112px`, `min-width: 0`, `overflow: hidden`, `text-overflow: ellipsis`, `white-space: nowrap` (+ `line-height: 1.4`).
   - Icon không co méo: `.teammate-chief-badge svg { flex-shrink: 0; }`.
   - Lưu ý: trên `origin/main` hiện tại chưa có markup dùng class này (grep `teammate-chief-badge` trong `src` = 0) — đây là class theo hợp đồng để worker TSX dùng khi tích hợp.

2. **Hover vs active phân biệt rõ hơn (vẫn monochrome)**
   - Hover giữ nguyên: `.teammate-item:hover { background: var(--surface-2); }`.
   - Active đổi: `background: color-mix(in srgb, var(--text) 8%, var(--surface-2))` + inset bar trái `box-shadow: inset 3px 0 0 var(--accent)` (trước: nền `var(--surface-2)` trùng hover + `inset 2px 0 0 var(--text)`).
   - Tên active rõ hơn: `.teammate-item.active .teammate-name { color: var(--text); font-weight: 700; }`.
   - Không đổi padding/kích thước hình học của `.teammate-item` (rule gốc giữ nguyên 100%; `box-shadow`/`font-weight` không đổi layout của hàng).

3. **Focus keyboard — `.teammate-item:focus-visible` (mới)**
   - `outline: 2px solid var(--accent); outline-offset: -2px;` — offset âm để ring không bị overflow của list cắt.

4. **Drag affordance**
   - Selector thực tế đã kiểm chứng bằng grep/read trong `Sidebar.tsx`: hàng drag là wrapper `<div data-sidebar-key={e.key}>` trong `.teammate-list` (Sidebar.tsx ~dòng 651), và chính wrapper đó nhận class `sidebar-dragging` khi đang kéo (~dòng 652, `dragKey === e.key`). CSS chạm tới được wrapper này.
   - `.teammate-list [data-sidebar-key] { cursor: grab; }` (giữ `border-radius: var(--radius-control)` hiện hữu).
   - `.teammate-list .sidebar-dragging { cursor: grabbing; opacity: 0.55; }` — opacity giữ nguyên như cũ.
   - Giới hạn đã biết: phần tử con `.teammate-item` tự đặt `cursor: pointer`, nên trên chính thân hàng con trỏ vẫn là `pointer`; `grab/grabbing` áp ở wrapper (khoảng trống/gutter của hàng và trạng thái drag của wrapper). Không nới selector xuống con vì sẽ ghi đè `cursor: default` của hàng editing/danger (`.teammate-item-editing` / `.teammate-item-danger`).

## CSS chết — đã xoá cả 6 ứng viên (bằng chứng grep)

Phương pháp: trước khi xoá, `grep -rn "<class>" boom-desktop/src` (mọi loại file) và `grep -rn` toàn `boom-desktop` (trừ `node_modules`); đối chiếu lại trên `HEAD` bằng `git grep`: mỗi class **chỉ xuất hiện đúng 1 chỗ — định nghĩa của chính nó trong `Sidebar.css`** — và **0 hit ngoài `Sidebar.css`**, không có chuỗi động/ghép class nào chứa các fragment này trong `Sidebar.tsx`/TSX (đã grep riêng `sidebar-section`, `sidebar-empty`, `teammate-avatar-new` trong `*.tsx` = 0).

| Class | Hit trong `*.tsx`/`*.ts` (trước xoá) | Hit ngoài `Sidebar.css` trên HEAD | Kết luận |
|---|---|---|---|
| `.sidebar-section-header` | 0 | 0 | Xoá |
| `.sidebar-section-title` | 0 | 0 | Xoá |
| `.sidebar-section-count` | 0 | 0 | Xoá |
| `.group-list` | 0 | 0 | Xoá |
| `.sidebar-empty-note` | 0 | 0 | Xoá |
| `.teammate-avatar-new` | 0 | 0 | Xoá |

- Kèm theo: comment mồ côi `/* Groups section … */` phía trên cụm section đã xoá cũng được gỡ.
- **Giữ lại** `.icon-btn-sm` (nằm xen giữa cụm trên): không nằm trong danh sách ứng viên được giao, nên không tự xoá dù grep cũng cho 0 usage trong `src`.
- Không class nào bị giữ lại vì "không chắc chắn" — cả 6 đều có bằng chứng 0 usage rõ ràng như bảng trên.

## Tuân thủ ràng buộc khác

- Chỉ dùng token `var()` hiện hữu trong `boom-desktop/src/tokens/theme.css` (`--muted`, `--surface-2`, `--accent`, `--text`, `--radius-pill`, `--radius-control`) — không bịa token mới, gu monochrome giữ nguyên.
- `#e5484d`: **không** token hoá / không đổi trong lượt này — số lần xuất hiện trước và sau đều là 8, diff không chạm các rule danger/error.
- `.teammate-rail-item` (bản collapsed) không đổi: task chỉ yêu cầu `.teammate-item`.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **PASS** (exit 0, không output lỗi). Worktree thiếu `node_modules` nên đã symlink tạm từ main tree (`~/workspace/boom_git/boom-desktop/node_modules`, thư mục ignored) để chạy, và **đã xoá symlink trước khi commit** — `git status` sạch, chỉ còn `Sidebar.css` (modified) + report này (untracked → sẽ commit).
- Tự rà diff: đúng 1 file CSS tracked thay đổi (+44 / −58 trước khi thêm report).

## Rủi ro

- **Hợp đồng badge:** nếu worker `sidebar-tsx` chốt tên class/markup khác với mô tả trong task (vd badge không phải phần tử chứa `svg` trực tiếp), badge sẽ không ăn style — cần đối chiếu khi tích hợp.
- **Chưa verify trực quan:** không chụp/chạy UI trong lượt này; độ tương phản active mới (`color-mix` 8%) là tinh tế theo yêu cầu — cần visual QA ở bước tích hợp để xác nhận đủ rõ ở cả dark/light.
- **Cursor drag:** như ghi ở mục 4 — affordance ở wrapper, thân hàng vẫn `pointer` do rule con; nếu muốn grab trên toàn hàng phải quyết ở khâu tích hợp (liên quan hàng editing/danger).
