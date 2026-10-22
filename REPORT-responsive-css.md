# REPORT — responsive-css (cụm 10 Responsive, Scope A)

- Branch: `worker/gui-responsive-css` (worktree `~/workspace/wt-gui-responsive-css`, từ `origin/main` @ `44c68ae`)
- File tracked duy nhất đã sửa: `boom-desktop/src/styles/responsive.css` (+178/−22)
- File khác: chỉ thêm report này. Không sửa GroupChatView.tsx, teamchat.css, Sidebar.css, App.tsx, locales.
- Typecheck: `npx tsc --noEmit` trong `boom-desktop` của worktree — **PASS, exit 0, không output** (node_modules symlink từ main tree, ignored, không commit). CSS không ảnh hưởng typecheck; chạy theo kỷ luật.
- Mức verify: **phân tích tĩnh only — CHƯA chạy UI, chưa verify pixel.** Mọi mục "cần kiểm tay" ở cuối là bắt buộc ở bước tích hợp.

## Đối chiếu DOM / class thật trước khi viết (nguồn)

- `App.tsx`: root `div.flex.h-dvh…` → `div.flex.min-h-0…` (hàng) → `div.hidden…w-[260px]/w-[68px]` (cột) → `<Sidebar>` render `aside.sidebar`. WelcomeGate trả fragment, LanguageProvider không thêm DOM. Cột có Tailwind `overflow-hidden`.
- Mobile drawer trong `App.tsx`: `div.fixed.inset-0` → `div.panel-slide-in-left.absolute…w-[280px]` → `aside.sidebar` — cùng độ sâu với cột desktop.
- `Sidebar.tsx`/`Sidebar.css`: `.teammate-hover-actions`, `.teammate-avatar-wrap`, `.teammate-item-editing`, `.teammate-item-danger` đều tồn tại thật (editing/danger là class phụ cạnh `.teammate-item`).
- `GroupChatView.tsx`/`teamchat.css`: `.group-command-header`, `.tc-header-name` (con của header), `.group-chief-pill`, `.group-mission-pill`, `.group-conversation`, `.tc-composer-wrap`, `.tc-input-wrap`, `.group-inspector-close`, `.group-member-actions button` đều tồn tại. Mention dropdown (`.tc-mention-dropdown`, `.tc-mention-item`) render trong `.tc-input-wrap` bởi `GroupMessageParts.tsx` (MentionDropdown).
- `DmHandoffCard.tsx`: `.dm-handoff-detail` chứa các `<span>` trần (task/context/status) + `.dm-handoff-label`/`.dm-handoff-reply` — selector `.dm-handoff-detail span` khớp.
- `SettingsModal.tsx`: panel là `div.flex.h-[85vh].w-full.max-w-5xl…`, con trực tiếp là `<aside class="flex w-60 shrink-0 flex-col border-r …">` — cả hai selector theo thiết kế đều khớp class thật hiện tại.
- Thứ tự cascade: `main.tsx` import App trước CSS của nó, nên CSS import qua component (teamchat.css, Sidebar.css) nạp trước; `responsive.css` được import cuối trong main.tsx → thắng khi specificity bằng nhau.

## Rule đã sửa / thêm

1. **Rail ≤1100px — sửa selector chết (mục 1).** Selector cũ `.h-dvh > div:has(> aside.sidebar):not(.absolute)` đòi `aside.sidebar` là con trực tiếp của hàng — sai cây DOM, toàn bộ block rail + rule transition + rule reduced-motion đều chết. Đã thay ở cả 3 nơi (17 lần xuất hiện selector mới) bằng `.h-dvh > div > div:has(> aside.sidebar):not(.absolute)`, kèm comment cảnh báo phụ thuộc cấu trúc App.tsx.
   - Chênh lệch so với selector được chốt literal: giữ thêm `:not(.absolute)` ở phần tử cuối. Lý do: không có nó, selector mới cũng khớp panel drawer mobile (cùng độ sâu, mang class `absolute`) và sẽ bóp drawer 280px còn 68px ở ≤1100px/≤768px. Đây là giữ đúng ý đồ `:not(.absolute)` của selector cũ. Nếu coordinator muốn literal tuyệt đối, bỏ `:not(.absolute)` — nhưng phải chấp nhận rủi ro drawer.
   - Giữ nguyên toàn bộ rule mirror `.sidebar-collapsed` cũ trong block.
   - Thêm: rail-scoped `.teammate-hover-actions { display: none }`; `.teammate-avatar-wrap { overflow: hidden; max-width: 40px }`; `.teammate-item-editing, .teammate-item-danger { position: absolute; width: 248px; z-index: 40; background: var(--surface) }`.
   - Bổ sung ngoài literal của thiết kế: `height: auto` cho hàng editing/danger — vì chúng cũng mang `.teammate-item` nên rule rail ở trên ép `height: 52px`; không gỡ thì overlay bị kẹp 52px. Đã ghi lý do trong comment tại chỗ.
2. **Group header relief (mục 2).** `@media (max-width: 1180px) .group-mission-pill { display: none }`; `@media (max-width: 900px) .group-chief-pill { display: none }`. Chỉ ẩn, không đổi layout.
3. **Tên group ≤800px (mục 3).** Trong block ≤800 thêm `.group-command-header .tc-header-name { display: block }` (specificity 0-2-0 > rule ẩn `.tc-header-name` 0-1-0 cùng file).
4. **Mention dropdown ≤640px (mục 4).** `.group-conversation .tc-input-wrap { position: static }`, `.group-conversation .tc-composer-wrap { position: relative }`, `.tc-mention-dropdown { left: 0; right: 0; min-width: 0; max-width: none; width: auto }`.
5. **Handoff + touch (mục 5).** Global `.dm-handoff-detail span { overflow-wrap: anywhere; min-width: 0 }`. Block mới `@media (pointer: coarse)`: `.tc-send { width: 40px; height: 40px }`, `.dm-handoff-toggle { min-height: 44px }`, `.tc-mention-item { padding: 10px }`, `.group-inspector-close { width: 36px; height: 36px }`, `.group-member-actions button { width: 36px; height: 36px }`. Đồng thời **bỏ rule `.tc-send { 34px }` trong block ≤560** (để lại comment): send ở mini dùng base 36px, coarse dùng 40px.
6. **SettingsModal ≤640px — mitigation TẠM (mục 6).** Trong block ≤640: `div[class*="max-w-5xl"] { flex-direction: column }` và `div[class*="max-w-5xl"] > aside { width: 100%; max-height: 34%; border-right: none; border-bottom: 1px solid var(--border) }`. Đã kiểm: selector còn khớp class thật trong SettingsModal.tsx (xem trên). Fix thật (layout responsive trong SettingsModal.tsx) nằm ngoài scope file này.
7. **Token vars only:** màu mới duy nhất là `var(--surface)` và `var(--border)`; rà diff không có hex/rgba cứng mới.

## Selector bị bỏ vì không khớp thực tế

- **Không có selector nào bị bỏ.** Mọi class trong thiết kế đều tồn tại trong code thật tại `44c68ae` (đã grep từng class: Sidebar.tsx/Sidebar.css, GroupChatView.tsx, GroupMessageParts.tsx, DmHandoffCard.tsx, SettingsModal.tsx, teamchat.css).
- Lưu ý: chuỗi selector cũ `.h-dvh > div:has(…)` vẫn xuất hiện 1 lần trong file — chỉ trong comment lịch sử giải thích vì sao nó chết, không phải rule sống.

## Rủi ro cascade / hành vi cần lưu ý

- **Overlay editing/danger có thể bị cắt:** cột sidebar trong App.tsx có `overflow-hidden` (Tailwind). Rule overlay theo thiết kế không tự gỡ được clipping của tổ tiên — hàng rename/delete ở rail ≤1100px có thể chỉ hiện phần trong 68px. Đây là rủi ro lớn nhất của đợt này; nếu kiểm tay thấy bị cắt, bước tích hợp cần quyết định (vd cho cột `overflow: visible` ở ≤1100px hoặc chuyển overlay sang portal) — nằm ngoài literal thiết kế nên không tự làm ở đây.
- Overlay không có `top/left`: dùng static position của hàng gốc; vị trí dọc phụ thuộc hàng đang sửa nằm ở đâu trong list cuộn (`.teammate-list` có `overflow-y: auto` — phần tử absolute thoát khỏi vùng cuộn của list, có thể lệch vị trí khi list đã cuộn).
- `.group-mission-pill`/`.group-chief-pill { display: none }` của file này (≤1180/≤900) chồng với rule của teamchat.css ở ≤820px (ẩn cả hai + avatar) — cùng chiều ẩn, không xung đột giá trị; responsive.css nạp sau nên thắng khi bằng specificity.
- `.tc-mention-dropdown` ở ≤640 thắng base teamchat (min-width 260px/max-width 340px) nhờ nạp sau + bằng specificity (0-1-0); nếu worker khác thêm rule mention có specificity cao hơn trong teamchat.css, phải đối chiếu lại.
- `div[class*="max-w-5xl"]` là attribute-substring: bất kỳ panel tương lai nào có class chứa `max-w-5xl` cũng sẽ bị stack ở ≤640px và nhận `max-width: min(920px, 94vw)` từ rule cũ. Hiện tại chỉ SettingsModal khớp (đã grep).
- Rail selector dùng `:has()` + cấu trúc 3 cấp: mọi thay đổi thứ bậc DOM trong App.tsx (thêm wrapper, bỏ row div) làm rail chết lặng lẽ như lần trước — comment cảnh báo đã đặt ngay tại selector.
- `.dm-handoff-detail span { min-width: 0 }` áp cả `.dm-handoff-label` (base có `min-width: 64px` trong teamchat.css, specificity 0-1-0 bằng nhau, responsive nạp sau → label có thể co dưới 64px). Đây là hệ quả của selector theo thiết kế; kiểm tay xem label có bị bóp xấu không, nếu có thì cần rule riêng phục hồi label ở bước tích hợp.

## Cần kiểm tay ở bước tích hợp (chưa verify)

1. Resize 1100px/1099px: sidebar desktop tự về rail 68px, avatar-only, không search/logo-word/footer lệch; mở rename + delete-confirm trong rail (điểm rủi ro clipping ở trên); drawer mobile ≤768px vẫn 280px.
2. Resize 1180px và 900px trong group chat: mission pill / chief pill biến mất đúng ngưỡng, header không nhảy layout.
3. ≤800px trong group chat: tên group vẫn hiện; trong chat 1-1: tên bot vẫn ẩn như cũ.
4. ≤640px: gõ `@` trong group composer — dropdown phủ ngang composer, không tràn màn hình; mở Settings — panel xếp dọc, aside cao tối đa 34%, nội dung cuộn được, nút đóng tới được.
5. Thiết bị/emulator pointer coarse: nút send 40px, handoff toggle ≥44px, mention item padding 10px, nút đóng inspector + nút member-actions 36px; mouse thường không bị phình theo.
6. Handoff card với task/context chứa chuỗi dài không khoảng trắng (URL/id): text bẻ dòng trong card, không tràn ngang trang.
7. Reduced-motion: cột sidebar không còn transition width.
