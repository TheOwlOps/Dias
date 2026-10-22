# REPORT — worker `light-polish` (cụm 11: Light theme parity)

- Worktree: `~/workspace/wt-gui-light-polish`, branch `worker/gui-light-polish` (từ `origin/main` @ `44c68ae`). Không push, không merge.
- File duy nhất đã sửa: `boom-desktop/src/styles/polish.css` (+107 / −3 dòng). Không đụng file cấm (`GroupChatView.tsx`, `teamchat.css`, `botGroups.ts`, `public/locales/*.json`), không đụng `effects.css` / `Sidebar.css`.
- **tsc: PASS** — `npx tsc --noEmit` trong `boom-desktop` của worktree, exit 0, không output lỗi (node_modules symlink từ main tree, đã gỡ trước commit).

---

## 1. Audit tĩnh — nói thẳng về phạm vi

**`polish.css` KHÔNG chứa selector riêng cho group.** Kiểm chứng bằng grep trên bản gốc:

```
grep -niE "group|team|chat|composer|dm|handoff" boom-desktop/src/styles/polish.css
→ hit duy nhất: dòng comment "Imported by components/ChatView.tsx" (không phải selector)
```

Toàn bộ selector thật của file chỉ là 4 primitive dùng chung: scrollbar toàn cục (`*::-webkit-scrollbar*`), `::selection`, tooltip (`.tip-wrap` / `.tip-bubble`), avatar fallback (`.avatar-fallback`).

**Giá trị của lát cắt này là parity cho primitive dùng chung** — mọi surface (kể cả group view, vì group dùng scrollbar/selection/tooltip/avatar của app) đều hưởng. **Lát cắt này KHÔNG fix group composer, KHÔNG fix DM/handoff card** — chúng nằm ở `teamchat.css` / `GroupChatView.tsx` (file cấm) và các file ngoài phạm vi. Không tuyên bố ngược lại.

### Primitive nào polish.css quản, primitive nào không

| Primitive | Trong polish.css? | Vị trí thật nếu ở nơi khác |
|---|---|---|
| Scrollbar | ✅ §1 (token-based, ghi đè theo cascade) | Còn 2 bản trùng khác: `effects.css` §8 (hard-code `rgba(255,255,255,…)`, tông tối) và `tokens/theme.css` (cuối file, `var(--muted)` + `opacity:.5`). Việc khử trùng/hard-code ở 2 file đó là của main agent / worker giữ file tương ứng. |
| `::selection` | ✅ §2 | Trùng thêm 1 bản ở `tokens/theme.css` (`background-color: var(--accent); color: var(--bg)` — token-based, nhất quán). |
| Focus ring | ❌ Không có `:focus-visible` toàn cục (chỉ có `.tip-wrap:focus-visible` để hiện tooltip) | `styles/accessibility.css` — `:focus-visible { outline: 2px solid var(--accent) }`, đã token-based và tự lật theo theme. Không cần và không nên thêm bản trùng vào polish.css. |
| Skeleton | ❌ Không có | `styles/effects.css` §7 `.skeleton-shimmer` (**hard-code trắng** `rgba(255,255,255,0.06/0.10/0.22)` — trên nền sáng sẽ trắng-trên-trắng, gần như vô hình: lỗi light-parity thật, thuộc file của worker khác/main agent); `styles/loading.css` `.sk-shimmer` (đã token-based, OK); `tokens/animations.css` `.skeleton-shimmer` và `tokens/components.css` `.skeleton` (main agent rà soát nếu cần). |

## 2. Cơ chế theme của dự án (đã kiểm chứng, không đoán)

- Cơ chế chuẩn: **`[data-theme="light"]` trên `<html>`** (`document.documentElement.dataset.theme`). Bằng chứng: `tokens/theme.css:53` định nghĩa lại toàn bộ token ramp dưới `[data-theme="light"]`, kèm 2 override mẫu `[data-theme="light"] .sidebar` và `[data-theme="light"] .gc-composer`; header của `styles/teamchat.css:11` cũng ghi "Light theme works through [data-theme="light"] on <html>".
- Block mới trong polish.css (§5) key đúng theo cơ chế này. **Không** dùng class `.light` (xem phát hiện nền ở §5 dưới — class đó không có CSS consumer nào).

## 3. Việc đã làm trong polish.css

### 3.1 Token hoá màu cứng

Trước khi sửa, gần như toàn file đã token hoá sẵn (scrollbar dùng `color-mix(var(--muted) …)`, selection/tooltip/avatar dùng `var(--accent)/--bg/--surface-2/--text`). **Màu cứng duy nhất trong toàn file là 1 chỗ:**

- `.tip-bubble` — `box-shadow: 0 4px 12px rgba(0, 0, 0, 0.25)` → `color-mix(in srgb, var(--bg) 25%, transparent)`. Ở dark default `--bg` là xám gần đen (#1a1a1a) nên bóng đổ render thực tế như cũ (25% đen); ở light, §5 đổi nguồn suy bóng sang `--text` (gần đen trong ramp sáng) vì `--bg` lúc đó gần trắng, không đổ bóng thấy được.

Sau khi sửa: `grep -nE "#[0-9a-fA-F]{3,8}|rgba?\(|hsla?\("` trên polish.css → **không còn literal màu nào** (kể cả trong comment). Mọi màu mới chỉ qua `--bg/--surface/--surface-2/--border/--text/--muted/--accent` hoặc `color-mix` theo các token đó.

Bổ sung nhỏ trong cùng primitive (không phải màu): `*::-webkit-scrollbar-corner { background: transparent }` (bản gốc thiếu corner, phải nhờ effects.css) và `::-moz-selection` song sinh với `::selection` (thiếu thì Firefox dùng highlight mặc định không đơn sắc).

### 3.2 Block `[data-theme="light"]` mới (§5 của polish.css)

Nói chính xác về tình trạng trước: nhờ token ramp, **chưa có chỗ nào trong polish.css bị trắng-trên-trắng theo nghĩa đen**. Cái ramp không tự sửa được là **độ đậm tương phản** ở light:

- **Scrollbar WebKit:** thumb gốc là `--muted` 45% — trên nền tối đọc rõ, nhưng composite trên `--bg` gần trắng / `--surface` trắng của ramp sáng thì nhạt thành xám rất nhẹ, lại bị thu hẹp bởi border trong suốt 2px (content-box). §5 nâng lên 75% khi nghỉ, hover 55% theo `--text`, active 75% theo `--text`; track/corner giữ trong suốt.
- **Scrollbar Firefox:** `scrollbar-color` nâng thành `color-mix(in srgb, var(--muted) 80%, var(--text))` (đặc, đậm hơn) thay cho `--muted` thuần.
- **Selection:** khẳng định lại trong light — `background: var(--accent)`, chữ `var(--surface)` (trắng thuần trong ramp sáng) thay vì `--bg` (trắng ngà) để tương phản tối đa trên accent gần đen. Áp cho cả `::-moz-selection`.
- **Tooltip:** chữ → `var(--surface)`; bóng đổ → `color-mix(in srgb, var(--text) 25%, transparent)` (đúng cường độ 25% như bản gốc, nhưng suy từ token tối của ramp sáng).
- **Avatar fallback:** đĩa `--surface-2` (xám rất nhạt trong ramp sáng) đặt trên panel trắng gần như không có cạnh → thêm `box-shadow: inset 0 0 0 1px var(--border)` làm viền tóc, không đổi màu nền.

Dark mode giữ nguyên: mọi rule §5 đều gated bởi `[data-theme="light"]`, không selector nào chạm được dark; rule gốc chỉ đổi ở bóng đổ tooltip (tương đương thị giác như phân tích ở 3.1).

### 3.3 Sửa comment stale trong header file

Header cũ ghi "Imported by components/ChatView.tsx" — sai: `src/main.tsx:15` mới là nơi import polish.css (toàn cục); ChatView import `effects.css`. Đã sửa comment cho đúng thực tế và ghi cơ chế theme vào header. Chỉ là comment, không đổi hành vi.

## 4. Kiểm chứng

- `npx tsc --noEmit`: **PASS** (exit 0). Lưu ý trung thực: đây là file CSS thuần, tsc không kiểm tra nội dung CSS — tsc chỉ xác nhận cây TS không gãy. CSS đã được rà bằng grep (không literal màu, không selector group) và đếm ngoặc cân bằng (32/32). **Chưa verify bằng mắt ở light mode thật** (không chụp màn hình trong lát cắt này) — main agent nên soi trực quan 1 lượt khi tích hợp, đặc biệt độ đậm thumb 75%.

## 5. ⚠️ Phát hiện nền quan trọng — việc của MAIN AGENT (worker này không sửa, ngoài phạm vi file)

Hai vấn đề khiến **kể cả khi CSS light đã parity hoàn hảo, theme sáng vẫn có thể không xuất hiện**:

1. **Theme đã lưu không được áp ở cold start.** `applyTheme()` nằm trong `SettingsPage.tsx` (hàm nội bộ, chạy trong `useEffect` khi component mount). `SettingsPage` chỉ được mount bên trong `SettingsModal`, và `SettingsModal` trả `null` khi đóng (`if (!open) return null`). App khởi động không hề đọc `localStorage` để set `data-theme` (không có code áp theme nào trong `main.tsx` / `App.tsx` / `index.html`). Hệ quả: user chọn Light → đóng settings → mở lại app (hoặc reload) là quay về ramp tối mặc định cho tới khi mở lại modal Settings.
2. **Hai setter theme không thống nhất:**
   - `src/lib/useTheme.ts` — key `boom-theme`, hỗ trợ `"system"`, set `document.documentElement.dataset.theme`. **Chết**: grep toàn `src` không có bất kỳ import nào của `useTheme`/`applyTheme` từ file này (chỉ có định nghĩa).
   - `SettingsPage.tsx` — key `boom.theme` (`LS_THEME`), kiểu `Theme` chỉ `"dark" | "light"`, hàm `applyTheme` riêng: vừa set `root.dataset.theme = theme` vừa `root.classList.toggle("light", …)`. Class `.light` đó **không có CSS consumer nào trong toàn bộ CSS của app** (grep `\.light` trong mọi `.css` → 0 selector) — là hook chết, dễ gây hiểu nhầm rằng cơ chế là class-based.

   Hai key lưu trữ khác nhau (`boom-theme` ≠ `boom.theme`) nghĩa là kể cả khi revivie `useTheme` thì nó cũng không đọc được lựa chọn SettingsPage đã lưu.

Đề xuất cho main agent (chưa làm): chọn một nguồn sự thật duy nhất (gợi ý: giữ key `boom.theme` + setter của SettingsPage), áp theme ngay tại điểm khởi động trước render (main.tsx hoặc script nhỏ trong index.html để tránh flash), xoá `lib/useTheme.ts` chết hoặc nối nó về cùng key/setter, bỏ toggle class `.light` hoặc cho nó consumer thật.

---

*Không bịa dữ liệu/tính năng; không copy code/tài sản xAI — block light viết mới theo token của dự án, theo đúng pattern `[data-theme="light"] .x` mà `tokens/theme.css` đã dùng.*
