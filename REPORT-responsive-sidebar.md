# REPORT — worker `gui-responsive-sidebar` (cụm 10 Responsive)

Branch: `worker/gui-responsive-sidebar` (từ `origin/main` @ 44c68ae). Không push, không merge.
File sửa duy nhất: `boom-desktop/src/components/Sidebar.css` — **+161 dòng, −0 dòng**
(append-only, 3 media block mới ở cuối file, từ dòng 371).
Không sửa file cấm (GroupChatView.tsx, teamchat.css, botGroups.ts, locales) và
không sửa Sidebar.tsx.

> **Lệch đường dẫn trong task:** task ghi `boom-desktop/src/styles/Sidebar.css`,
> nhưng file đó **không tồn tại**. File thật là
> `boom-desktop/src/components/Sidebar.css` (Sidebar.tsx `import "./Sidebar.css"`;
> worker `gui-light-sidebar` cũng sửa đúng file này). Đã làm trên file thật.

## 1. Touch — `@media (hover: none), (pointer: coarse)` (dòng 371)

Đo từ rule gốc trong chính file này / tokens/components.css:

| Target | Gốc | Sau (chỉ trong media touch) |
|---|---|---|
| `.teammate-item` (hàng bot/group) | 56px thực tế (padding 8+8 + avatar 40) — không có min-height bảo hiểm | `min-height: 48px` (khoá sàn ≥40px) |
| `.teammate-rail-item` | 52×52 | thêm `min-width/min-height: 48px` |
| `.teammate-icon-btn` (rename/delete trong hàng) | 26×26 | 40×40 |
| `.teammate-confirm-btn` (xoá/huỷ) | ~28px (padding 5px, font 12.5) | `min-height: 40px` |
| `.sidebar .icon-btn` (toggle/create — style ở tokens/components.css 34×34) | 34×34 | 40×40 |
| `.sidebar-footer .settings-btn` | padding 8px, không sàn chiều cao | `min-height: 40px` |
| `.sidebar-search input` | ~37px (padding 8px, font 13) | `min-height: 40px` |

Sticky-hover (kẹt trạng thái sau khi chạm):
- Reset `background: transparent` cho `:hover` của hàng/rail/icon-btn;
  `:not(.active):not(.teammate-item-danger)` giữ nguyên nền hàng đang chọn
  và tint danger của hàng xác nhận xoá (không cần khai lại màu — không dùng
  mã màu literal nào, chỉ token `var(--surface-2)` / `var(--muted)`).
- Phản hồi chạm chuyển sang `:active` (`background: var(--surface-2)`).
- `.teammate-hover-actions` (rename/delete): tắt reveal bằng `:hover`
  (`opacity: 0`), chỉ reveal bằng `:focus-within` — viết sau rule hover
  cùng specificity (0,3,0) nên thắng khi hàng vừa hover-kẹt vừa focus.
  Hàng được chạm thì được focus (row có `tabIndex={0}`) nên action vẫn
  với tới được trên touch, và biến mất khi focus rời đi.

## 2. Bề ngang hẹp — `@media (max-width: 1100px)` + `@media (max-width: 560px)`

Vấn đề thật đo được ở hàng group: `MemberAvatarStack`
(BotGroupManager.tsx:269, render trong `.teammate-avatar-wrap` của GroupRow,
Sidebar.tsx:338, `size={40}`) hiện tối đa 5 avatar, overlap −8px →
**40 + 4×32 = 168px**, có badge "+N" thì **+32 = 200px**. Hàng ở sidebar
260px có content-box 240px → chỉ còn ~60px (có badge: ~28px) cho tên +
preview dù meta đã có ellipsis.

Đã làm (chỉ trong 2 media block trên):
- Cap stack ở **104px** (= 3 avatar nguyên vẹn 40+32+32) bằng
  `.teammate-avatar-wrap:has(> div)` + `overflow: hidden`, và
  `.teammate-avatar-wrap > div { max-width: 100%; overflow: hidden; }`.
  `:has(> div)` là then chốt: stack là `<div>` con trực tiếp **duy nhất**
  (avatar bot đơn là `<span>` — BotAvatar.tsx:429), nên hàng bot không bị
  cap và chấm presence ở `right/bottom: -1px` không bị clip.
- `≤560px` (drawer mobile `w-[280px] max-w-[85vw]` trong App.tsx):
  cap stack còn **72px** (2 avatar) và ẩn `.teammate-time` để nhường chỗ
  cho tên nhóm.
- Cho phép co thật: `min-width: 0` cho wrapper `[data-sidebar-key]`,
  `.teammate-item`, `.teammate-name-row`, và (re-assert trong media)
  `.teammate-name-row .teammate-name` + `.teammate-preview` — flex item
  không có `min-width: 0` thì ellipsis ở rule gốc không bao giờ kích hoạt.
  (`.teammate-meta` và `.teammate-name` đã có `min-width: 0` ở rule gốc.)
- `gap` hàng: `clamp(8px, 2.5vw, 12px)` thay vì cố định 12px.

## 3. Dọn CSS chết trong phạm vi media-query

**Số rule đã xoá: 0 — vì bản gốc của Sidebar.css không có bất kỳ
media-query nào.** Bằng chứng:

```
$ grep -n "@media" boom-desktop/src/components/Sidebar.css   # (trước khi sửa)
(không có kết quả; chỉ có 2 rule :hover thường ở dòng 316/326)
```

Không có media block nào tồn tại thì không có CSS chết *trong* media block
để xoá; các block media trong bản sửa là block mới của worker này và mọi
selector trong đó đều đối chiếu khớp DOM Sidebar.tsx (xem mục 5).

**CSS chết tìm thấy NGOÀI phạm vi được phép sửa (rule gốc, không nằm trong
media query) — KHÔNG xoá**, để integrator/main xử lý ở section gốc (và tránh
xung đột với worker sidebar-css / light-sidebar đang chạm cùng vùng file).
Bằng chứng: mỗi selector dưới đây cho **0 hit** trong toàn `src/`
(`grep -rn <selector> src --include="*.tsx" --include="*.ts" --include="*.css"`,
loại trừ chính Sidebar.css, exit 1), và 0 hit trong Sidebar.tsx:

- `.sidebar-section-header`
- `.sidebar-section-title`
- `.sidebar-section-count`
- `.icon-btn-sm` (khác `.icon-btn` đang dùng — đừng nhầm)
- `.group-list`
- `.sidebar-empty-note`
- `.teammate-avatar-new`

Mọi selector gốc còn lại đều có hit thật trong Sidebar.tsx (teammate-list/
item/meta/name/preview/rail/presence/name-row/time/item-editing/
item-danger/name-input/inline-error/hover-actions/icon-btn/row-actions/
confirm-btn, `[data-sidebar-key]`, `.sidebar-dragging`).

## 4. Vấn đề responsive của sidebar nằm NGOÀI file này (để main xử lý)

1. **`MemberAvatarStack` (BotGroupManager.tsx:269)** không có prop giới hạn
   số avatar / max-width; fix gốc rễ là thêm variant cho ngữ cảnh sidebar
   (vd hiện 3 + badge). CSS ở mục 2 chỉ là mitigation có chủ đích.
2. **`styles/responsive.css` @ ≤1100px:** cột desktop bị ép thành rail 52px
   và `.teammate-meta` bị ẩn, nhưng avatar stack của hàng group không được
   thu/ẩn — với cap 104px của worker này nó vẫn rộng hơn ô rail 52px.
   Thuộc phạm vi worker `gui-responsive-css` / responsive.css.
3. **`App.tsx`:** bề ngang sidebar cố định 260px / 68px (desktop) và drawer
   280px `max-w-[85vw]` (<768px) — không có nấc trung gian; mọi "hẹp" của
   sidebar đều xuất phát từ đây, không sửa được từ Sidebar.css.
4. **`tokens/components.css`:** `.icon-btn` 34px và `.settings-btn` /
   `.sidebar-search input` dưới 40px ở **mọi** nơi dùng khác ngoài
   `aside.sidebar`; override của worker này chỉ áp trong sidebar.
5. **7 selector chết ở mục 3** cần quyền sửa section gốc của Sidebar.css.
6. Skeleton rows trong Sidebar.tsx dùng inline style (`padding: "8px 12px"`,
   avatar 40) — không có class để media query bám vào; hiện chúng vẫn
   ≥40px nên chưa phải lỗi, chỉ là không điều khiển được bằng CSS.

## 5. Kiểm chứng

- Selector mới ↔ DOM: `.sidebar .icon-btn` (Sidebar.tsx: nút toggle/create
  trong cả 2 nhánh collapsed/expanded), `.sidebar-footer .settings-btn`
  (footer), `.sidebar-search input`, `.teammate-*` — tất cả grep thấy trong
  Sidebar.tsx; `:has(> div)` khớp cấu trúc GroupRow → MemberAvatarStack.
- CSS: ngoặc cân bằng 68/68; không có block `[data-theme="light"]` nào bị
  chạm (bản gốc chưa có block đó; diff thuần append +161/−0).
- **`npx tsc --noEmit` (trong boom-desktop của worktree): PASS** —
  exit 0, không output. (CSS-only change; tsc là cổng theo yêu cầu task.)
- Chưa verify pixel/screenshot trên thiết bị cảm ứng thật — đây là phân
  tích tĩnh + tính toán kích thước từ rule gốc; integrator nên kiểm tra
  drawer 360px và 320px sau khi merge.
