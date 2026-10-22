# REPORT — a11y-css (cụm 9 Accessibility, worker `a11y-css`)

- **Branch:** `worker/gui-a11y-css` — worktree `~/workspace/wt-gui-a11y-css`, tạo từ `origin/main` (`44c68ae`).
- **File tracked duy nhất đã sửa:** `boom-desktop/src/styles/accessibility.css`. Không sửa component/CSS nào khác, không sửa `main.tsx`. File này + REPORT là toàn bộ commit.
- **Typecheck:** `npx tsc --noEmit` trong `boom-desktop` của worktree (dùng symlink ignored `node_modules` → main tree, không commit symlink): **sạch, exit 0, không output lỗi**. CSS không ảnh hưởng typecheck — chạy theo kỷ luật.
- **Kiểm chứng thêm:** parse CSS bằng PostCSS (bản trong `node_modules`): `POSTCSS_PARSE_OK`, 14 rule, 3 media block (`prefers-reduced-motion: reduce`, `prefers-contrast: more`, `forced-colors: active`). Kiểm chứng này bắt được 1 lỗi thật trước commit: comment chứa chuỗi `.typing-*/` làm đóng comment sớm (`*/`) — đã sửa wording và parse lại OK.

## Đọc trước khi sửa (không trùng/ngược rule đã có)

- `accessibility.css` cũ: focus ring có `border-radius: 6px`; reduced-motion là allowlist hẹp 6 class (`.msg-appear`, `.msg-enter`, `.typing-word`, `.typing-caret`, `.fade-in`, `.panel-slide-in-left`) với `animation/transition: none !important`; forced-colors chỉ có `:focus-visible` + `[aria-selected="true"]`.
- `tokens/theme.css`: dark mặc định trên `:root` (`--bg #1a1a1a`, `--surface-2 #262626`, `--muted #a1a1aa` / `--muted-rgb 161 161 170`, `--border rgba(255,255,255,0.08)`, `--accent #ffffff`); light trên `[data-theme="light"]` (`--surface-2 #ededed`, `--muted #6f6f6f` / `--muted-rgb 111 111 111`, `--border rgba(0,0,0,0.1)`, `--accent #0d0d0d`). Selector ở mục 3 dùng đúng hai cơ chế này. Comment đầu file cũ ghi sai accent light là `#09090b` — giá trị thật trong theme.css là `#0d0d0d`, đã sửa trong comment mới.
- `tokens/animations.css` đã có sẵn guard reduced-motion phổ quát riêng (duration `0.001ms`) **kèm** reset per-class (`opacity: 1`, `transform: none`, nền shimmer). Xem lựa chọn ở mục 1.

## Rule đã thêm/đổi

### 1. Reduced motion — guard phổ quát, file tự đứng được
Thay allowlist hẹp bằng đúng mẫu đã chốt trong `@media (prefers-reduced-motion: reduce)`:

```css
*, *::before, *::after {
  animation-duration: 0.01ms !important;
  animation-iteration-count: 1 !important;
  transition-duration: 0.01ms !important;
  scroll-behavior: auto !important;
}
```

- **Lựa chọn ghi rõ:** bỏ hẳn list `animation: none !important` cũ. Với duration 0.01ms + 1 iteration, animation kết thúc ở frame đầu — trạng thái cuối của fill `both`/`forwards` được giữ, không snap-back như `animation: none`. `animations.css` vẫn giữ reset per-class của riêng nó (opacity/transform/shimmer); phần đó **không** nhân bản sang đây — `accessibility.css` bảo đảm phần timing + scroll độc lập với `animations.css` và phủ cả class định nghĩa ở file component-local (`teamchat.css`, `grokchat.css`, `effects.css`…) lẫn phần tử/library lạ. Không phá rule nào ngoài ý đồ: block cũ trong chính file này là thứ duy nhất bị thay; các block reduced-motion per-file khác không thuộc file được sửa và vẫn nguyên.

### 2. Focus-visible — bỏ ép radius, ring thành dual-ring
- Bỏ `border-radius: 6px` khỏi `:focus-visible` (không còn ép méo control pill/tròn; radius do chính element giữ).
- Ring mới:

```css
:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: 2px;
  box-shadow: 0 0 0 4px var(--bg);
}
```

Halo `--bg` 4px nằm giữa outline `--accent` và fill của control, nên ring không chìm khi control tự nó fill `--accent` (nút primary). **Thứ tự khai báo đã kiểm tra:** trong file này `box-shadow` chỉ khai ở rule base `:focus-visible` này; hai rule sau (`.focus\:outline-none:focus-visible`, `input/textarea/select:focus-visible`) chỉ override `outline`/`outline-offset`, không đụng `box-shadow`, nên halo vẫn áp cho chúng qua cascade thay vì bị reset.

### 3. `@media (prefers-contrast: more)` — token override theo theme
```css
:root { --muted: #d4d4d8; --muted-rgb: 212 212 216; --border: rgba(255,255,255,0.35); }
[data-theme="light"] { --muted: #404040; --muted-rgb: 64 64 64; --border: rgba(0,0,0,0.4); }
```
Lý do/giá trị (tính tương phản trên `--surface-2`, bề mặt muted/border hay nằm nhất):
- Dark: `--muted #a1a1aa → #d4d4d8`: ~5.9:1 → **~10.2:1** (qua cả AAA cho normal text, vẫn nhạt hơn `--text #fafafa` nên thứ bậc muted còn nguyên).
- Light: `--muted #6f6f6f → #404040`: ~4.3:1 (dưới AA) → **~8.9:1**.
- `--muted-rgb` đổi đồng bộ vì Tailwind `muted` trong `tailwind.config.js` là `rgb(var(--muted-rgb) / <alpha>)` — chỉ đổi `--muted` thì utility vẫn dùng màu cũ.
- `--border`: dark `0.08 → 0.35`, light `0.10 → 0.40` alpha (blend trên surface-2: ~1.3:1 → ~3.2:1 dark / ~2.8:1 light) — viền card/panel nhìn rõ hẳn khi user đã xin thêm contrast.
- Chỉ 3 token này đổi; `--text`, `--accent`, `--surface*` không đụng, giữ gu monochrome.

### 4. `@media (forced-colors: active)` — mở rộng
Giữ nguyên 2 rule cũ (`:focus-visible` → `ButtonText`, `[aria-selected="true"]` → outline `SelectedItem`), thêm:
- `[role="option"][aria-selected="true"] { background-color: SelectedItem; color: SelectedItemText; }` — option được chọn có màu chọn hệ thống thật, không chỉ viền.
- `button, .dm-handoff-card, .group-mission-card, .plan-card, .gc-card { border: 1px solid ButtonText; }` — forced-colors tước box-shadow/nền tạo cạnh, nên trả lại border hệ thống cho nút + card tương tác chính.
- `.dm-status-replied, .dm-status-pending, .dm-status-timeout, .dm-status-failed { color: CanvasText; }` — bỏ phân biệt hue (teamchat.css tô xanh/vàng/đỏ) khi OS ép màu; nhãn/icon mang trạng thái.

Mọi selector đều đã grep xác nhận tồn tại trong codebase: `[role="option"]` + `aria-selected` ở `Sidebar.tsx`, `CommandPalette.tsx`, `GroupMessageParts.tsx`; `.dm-handoff-card` ở `DmHandoffCard.tsx`; `.group-mission-card` ở `GroupChatView.tsx`; `.plan-card` ở `PlanCard.tsx`; `.gc-card` ở `ChatView.tsx`; `.dm-status-*` ở `DmHandoffCard.tsx` (`className={dm-status dm-status-${dm.status}}`) và định nghĩa ở `teamchat.css:714-721` (đúng 4 biến thể trên). Không thêm selector đoán.

### 5. Comment đầu file — sửa "imported last"
Câu cũ *"Imported last in main.tsx so these rules win…"* là sai. Đã grep `main.tsx`: thứ tự import là `tokens/theme.css` → `tokens/animations.css` → `tokens/components.css` → `micro-interactions.css` → `loading.css` → `polish.css` → **`accessibility.css`** → `responsive.css` (cuối). Comment mới mô tả đúng: file thắng các style base/token đứng trước ở cùng specificity, **không** phải import cuối, và CSS component-local do component tự import vẫn có thể thắng ở cùng specificity. Không sửa `main.tsx`.

## Rủi ro cascade
- **Dual-ring `box-shadow`:** element nào tự có `box-shadow` quan trọng khi focus (vd drop-shadow của card/composer ở `teamchat.css`/`grokchat.css`, vốn là CSS component-local load sau) có thể ghi đè halo — khi đó ring còn outline 2px, không mất focus indicator, chỉ mất lớp halo. Ngược lại, `:focus-visible` ở file này cũng sẽ đè `box-shadow` thường (không `!important`) của trạng thái nghỉ trên element đang focus — đúng ý đồ (halo là một phần của ring), và shadow trở lại khi blur.
- **Reduced-motion phổ quát `!important`:** mạnh hơn block của `animations.css`/`responsive.css` về duration/iteration/transition/scroll (giá trị tương đương về hiệu ứng — đều ~0). Animation có ý nghĩa chức năng duy nhất dựa vào iteration vô hạn (spinner `.spin`, pulse) sẽ đứng sau 1 vòng ~0.01ms khi user bật reduce — đó là hành vi chuẩn của pattern này và đúng yêu cầu đã chốt.
- **`prefers-contrast: more`:** token override nằm trong `accessibility.css` — thắng định nghĩa ở `theme.css` nhờ thứ tự import (theme đứng trước), specificity của `:root`/`[data-theme="light"]` bằng nhau nên an toàn. Chỉ kích hoạt khi OS báo `more`, theme thường không đổi.
- **Forced-colors `button { border: 1px solid ButtonText }`:** mọi `button` có thêm border 1px trong mode này — nút vốn borderless sẽ to thêm tối đa 2px nếu không dùng `box-sizing: border-box` (Tailwind preflight trong theme.css đặt border-box toàn cục, nên nguy cơ xô layout thấp). Chỉ trong forced-colors, mode thường không đổi.
- Chưa verify bằng mắt trong forced-colors/prefers-contrast thật (cần Windows High Contrast / DevTools emulate) — các giá trị tương phản ở mục 3 là số tính từ hex token, không phải đo screenshot.
