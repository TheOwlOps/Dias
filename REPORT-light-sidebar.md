# REPORT — light-sidebar (cụm 11, Light theme Boom)

- **Branch:** `worker/gui-light-sidebar`
- **Worktree:** `~/workspace/wt-gui-light-sidebar`, tạo từ `origin/main` = `44c68ae`
- **File tracked duy nhất sửa:** `boom-desktop/src/components/Sidebar.css`
  (+ file này, `REPORT-light-sidebar.md`, ở gốc worktree)
- **Không sửa:** `tokens/theme.css`, `Sidebar.tsx`, `teamchat.css`, mọi file khác.
  Không viết lại rule `.sidebar` background (đã có ở theme.css), không đụng
  rule base hover/active chung, không đụng phần responsive.
- **Verify:** `npx tsc --noEmit` trong `boom-desktop` của worktree —
  **sạch, exit 0** (node_modules symlink ignored từ main tree, không commit).

## Kiểm chứng class thật (TSX + CSS) trước khi sửa

Cả 3 class trong thiết kế đều tồn tại thật — không phải bỏ class nào:

| Class | Sidebar.css (gốc) | Sidebar.tsx |
|---|---|---|
| `.teammate-item` (+ `.active`) | có | có |
| `.teammate-rail-item` (+ `.active`) | có | có |
| `.teammate-presence` | có (dòng 44) | có (dòng 270) |

## Thay đổi

### 1. Block light riêng ở CUỐI file (Scope A đã chốt)

```css
[data-theme="light"] .teammate-item:hover,
[data-theme="light"] .teammate-rail-item:hover { background: var(--surface); }

[data-theme="light"] .teammate-item.active,
[data-theme="light"] .teammate-rail-item.active {
  background: var(--surface);
  box-shadow: inset 2px 0 0 var(--text), 0 1px 2px rgba(0, 0, 0, 0.06);
}
```

Lý do (đã đối chiếu `tokens/theme.css`): `[data-theme="light"] .sidebar`
ép nền `#efefef`, trong khi hover/active gốc dùng `--surface-2`
(light = `#ededed`) — chênh 1 nấc, gần như vô hình. Selector
`[data-theme="light"] …` thắng rule gốc bằng specificity, không phụ
thuộc thứ tự import.

### 2. Presence ring khớp nền sidebar light

```css
[data-theme="light"] .teammate-presence { border-color: #efefef; }
```

`#efefef` lấy đúng từ `[data-theme="light"] .sidebar` trong
`tokens/theme.css` (có comment ghi nguồn ngay trên rule). Trước đó ring
dùng `var(--surface)` = trắng trong light, lệch tông so với nền sidebar.

### 3. Token hoá danger nội bộ Sidebar.css

- **Số chỗ (grep trước/sau):** trước có **8** occurrence `#e5484d`
  (các dòng gốc 233, 283, 284, 290, 291, 295, 321, 322 — thuộc
  `.teammate-inline-error`, `.teammate-icon-btn.danger:hover`,
  `.teammate-item-danger` ×3, `.teammate-item-danger:hover`,
  `.teammate-confirm-btn.danger` ×2). Đã thay **8/8** thành
  `var(--danger-action)`. Sau thay: `grep -o '#e5484d'` còn đúng **1**
  — chính là dòng định nghĩa token; `grep -o 'var(--danger-action)'` = **8**.
- **Nơi đặt token (ít xâm lấn nhất):** rule MỚI `.sidebar { --danger-action: #e5484d; }`
  ở đầu file. Mọi usage danger trong file đều nằm trong `aside.sidebar`
  của Sidebar.tsx, nên scope theo `.sidebar` là đủ và không rò ra
  global như `:root`, đồng thời không phải sửa bất kỳ rule sẵn có nào.
- **Override light:** `[data-theme="light"] .sidebar { --danger-action: #c62f33; }`
  ở block cuối file. Lưu ý kỹ thuật: override phải nhắm chính `.sidebar`
  (element mang token) — nếu chỉ đặt trên `[data-theme="light"]` (root)
  thì giá trị đặt trực tiếp trên `.sidebar` sẽ shadow giá trị thừa hưởng
  và override không có tác dụng. Specificity `0,2,0` > `0,1,0` nên thắng
  chắc chắn. `#c62f33` đậm hơn cho đủ contrast trên nền sáng.

## Ngoài scope — ghi nhận, không đụng

- `Sidebar.tsx` dòng 197: inline `style={{ color: "#e5484d" }}` — vẫn
  nguyên hex, theo đúng kỷ luật (chỉ sửa Sidebar.css).
- `Sidebar.css` còn 1 hex `#d13438` (hover của `.teammate-confirm-btn.danger`,
  tông đậm của danger) — khác hex được chỉ định token hoá, giữ nguyên;
  khi tích hợp có thể cân nhắc token `--danger-action-hover` sau.

## Tự rà diff

`git diff` chỉ gồm: (a) rule `.sidebar` đặt token ở đầu file,
(b) 8 thay thế `#e5484d` → `var(--danger-action)`,
(c) block light append ở cuối file. Không thay đổi nào khác.

## Rủi ro xung đột tích hợp

- **`worker/gui-sidebar-css`** (`e4c91db`, đã có diff 102 dòng trên
  Sidebar.css): sửa `.teammate-item.active`, thêm `:focus-visible`,
  xoá section groups/avatar-new, thêm chief badge, sửa block drag ở
  cuối file. Các hunk đó **không chồng** với 8 hunk danger của branch
  này. Điểm chạm duy nhất tiềm tàng: block drag ở cuối file là context
  ngay trước block light được append — merge 3 chiều nhiều khả năng tự
  qua, nếu conflict thì cũng nhỏ và giữ cả hai phía là xong.
- **`worker/gui-responsive-sidebar` / responsive-css:** tại thời điểm
  kiểm tra, branch `worker/gui-responsive-css` vẫn ở `44c68ae` (chưa có
  diff Sidebar.css). Nếu worker đó append media query ở cuối file hoặc
  sửa rule `.sidebar`, có thể chạm nhẹ với rule token ở đầu file / block
  append cuối file của branch này — đều là thêm mới, dễ hoà giải.
- Tổng thể: **rủi ro thấp–trung bình**, tập trung ở cuối file; không có
  hunk nào của branch này viết lại rule mà hai branch kia đang sửa.
