# REPORT — light-effects (cụm 11, Scope C)

- **Worker / slug:** `light-effects`
- **Branch:** `worker/gui-light-effects`
- **Worktree:** `~/workspace/wt-gui-light-effects` (tạo từ `origin/main` của `~/workspace/boom_git`, base `44c68ae`)
- **File tracked duy nhất đã sửa:** `boom-desktop/src/styles/effects.css`
- **Không sửa:** `teamchat.css`, `polish.css`, `Sidebar.css`, `tokens/theme.css` hay bất kỳ file nào khác (chỉ thêm report này).
- **Nguyên tắc áp dụng:** thay hằng số màu theo-theme bằng `var(--text)` / `var(--accent)` / `var(--muted)` + `color-mix(in srgb, …)`; không đổi layout / animation / timing / geometry. Giá trị token đối chiếu `tokens/theme.css`: dark `--accent:#ffffff`, `--text:#fafafa`, `--muted:#a1a1aa`; light `--accent:#0d0d0d`, `--text:#0d0d0d`, `--muted:#6f6f6f`.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules symlink từ main tree, đã `.gitignore`, không commit): **exit 0, không có output lỗi** (chạy lại trên cây cuối sau mọi sửa đổi).
- Parse CSS bằng postcss (có sẵn trong `node_modules` của main tree):
  `POSTCSS_PARSE_OK rules=98 decls=280`, `color-mix occurrences=15`, không còn giá trị `rgba(255, 255, 255, …)` nào trong declaration values.
- Grep sau sửa (xem mục "Hằng số còn lại" bên dưới): `rgba(255, 255, 255` → **0 kết quả**.

## Thay đổi theo mục thiết kế đã chốt

### 1. §8 Scrollbar — token như `polish.css`
| Vị trí | Trước | Sau |
|---|---|---|
| `*` (Firefox) | `scrollbar-color: rgba(255,255,255,0.18) transparent` | `scrollbar-color: var(--muted) transparent` |
| `::-webkit-scrollbar-thumb` | `background: rgba(255,255,255,0.14)` | `background: color-mix(in srgb, var(--muted) 45%, transparent)` |
| `::-webkit-scrollbar-thumb:hover` | `background: rgba(255,255,255,0.28)` | `background: color-mix(in srgb, var(--muted) 80%, transparent)` |

Công thức thumb/hover sao đúng `polish.css` §1 (45% / 80% của `--muted`). Chỉ đổi màu: giữ nguyên `border-radius: 8px`, `border: 2px solid transparent`, `background-clip: padding-box` và transition cũ (không sao geometry `999px`/`content-box` của polish — ngoài phạm vi lát này).

### 2. §7 Skeleton shimmer — `var(--text)`
- `.skeleton-shimmer`: `rgba(255,255,255,0.06)` → `color-mix(in srgb, var(--text) 6%, transparent)`.
- `.skeleton-shimmer::after` (gradient vệt sáng): `0.10 / 0.22 / 0.10` → `color-mix(in srgb, var(--text) 10% / 22% / 10%, transparent)` (giữ nguyên các stop `transparent 20% / 80%`, góc và animation).

### 3. §2 Mesh blob — `var(--accent)`
- `--a`: `rgba(255,255,255,0.55)` → `color-mix(in srgb, var(--accent) 55%, transparent)`
- `--b`: `rgba(255,255,255,0.38)` → `color-mix(in srgb, var(--accent) 38%, transparent)`
- `--c`: `rgba(255,255,255,0.30)` → `color-mix(in srgb, var(--accent) 30%, transparent)`
- Stop cuối mỗi blob `rgba(255,255,255,0) 68%` → `transparent 68%`: ở alpha 0 hue không có tác dụng hiển thị, `transparent` tương đương pixel-by-pixel ở cả hai theme và loại bỏ nốt hằng số trắng.

### 4. §5 Glow — `var(--accent)` + override light cho shadow đen
- `.glow-hover { --glow-color }`: `rgba(255,255,255,0.45)` → `color-mix(in srgb, var(--accent) 45%, transparent)`.
- Variants (giữ nguyên tên selector, chỉ đổi giá trị):
  - `--green`: `0.50` → `color-mix(in srgb, var(--accent) 50%, transparent)`
  - `--pink`: `0.35` → `color-mix(in srgb, var(--accent) 35%, transparent)`
  - `--amber`: `0.30` → `color-mix(in srgb, var(--accent) 30%, transparent)`
- **Block light mới** (ngay sau variants): giá trị gốc trong file là hover `rgba(0,0,0,0.55)` / active `rgba(0,0,0,0.5)` — quá nặng trên nền sáng — nên giảm tương ứng còn **hover `rgba(0,0,0,0.18)`** và **active `rgba(0,0,0,0.12)`**, giữ nguyên geometry (`0 6px 20px -6px` / `0 2px 10px -4px`) và hạng tử glow `var(--glow-color)`:
  ```css
  [data-theme="light"] .glow-hover:hover  { box-shadow: 0 6px 20px -6px rgba(0,0,0,0.18), 0 0 18px -2px var(--glow-color); }
  [data-theme="light"] .glow-hover:active { box-shadow: 0 2px 10px -4px rgba(0,0,0,0.12), 0 0 8px -2px var(--glow-color); }
  ```
- Guard cascade kèm theo (trong cùng file, §9 `prefers-reduced-motion`): selector light mới có specificity (0,3,0) cao hơn `.glow-hover:hover` (0,2,0) của block reduced-motion cũ, nên hai selector light được lặp vào nhóm `box-shadow: none` của §9 để người dùng reduced-motion ở light theme vẫn không có shadow — giữ đúng hành vi cũ, không đổi timing/animation.

### 5. Markdown (nửa sau file) — `var(--text)`
- `.msg-markdown tbody tr:nth-child(even) td`: `rgba(255,255,255,0.02)` → `color-mix(in srgb, var(--text) 2%, transparent)`.
- `.msg-markdown blockquote`: `rgba(255,255,255,0.06)` → `color-mix(in srgb, var(--text) 6%, transparent)`.

### 6. Hằng số cố ý giữ
Xem danh sách đầy đủ ở mục dưới. Tóm tắt: không có `rgba(0,0,0,…)` nào trong phần dùng chung `.msg-row` / `.msg-actions` (phần đó đã hoàn toàn dùng token `var(--surface-2)`, `var(--border)`, `var(--muted)`, `var(--text)`, `var(--accent)`, `var(--success)`); shadow đen duy nhất của file nằm ở §5 glow và được giữ cho dark, chỉ override ở light.

## Hằng số còn lại sau sửa + lý do giữ

Grep `rgba` trên file sau sửa cho đúng 5 dòng (+1 dòng comment mô tả giá trị cũ):

| Dòng* | Hằng số | Lý do giữ |
|---|---|---|
| §5 `.glow-hover:hover` | `rgba(0, 0, 0, 0.55)` | Shadow đen của dark/default — theme-agnostic cho dark và là giá trị gốc mục 4 yêu cầu giữ để light override giảm xuống 0.18. |
| §5 `.glow-hover:active` | `rgba(0, 0, 0, 0.5)` | Như trên; light override giảm xuống 0.12. |
| §5 block light `:hover` (mới) | `rgba(0, 0, 0, 0.18)` | Hằng số **mới có chủ đích** của override light (mục 4) — shadow đen nhạt là đúng bản chất trên nền sáng, không có token đen-alpha trong theme. |
| §5 block light `:active` (mới) | `rgba(0, 0, 0, 0.12)` | Như trên. |
| comment §5 | nhắc `rgba(0,0,0,0.55) / 0.5` | Chỉ là comment ghi lại giá trị gốc để đối chiếu, không phải declaration. |

\* Số dòng theo file sau sửa; đối chiếu bằng `grep -n rgba boom-desktop/src/styles/effects.css`.

- `rgba(255, 255, 255, …)`: **còn 0** — mọi hằng số trắng đã token hoá (19 occurrence trước sửa: mesh 6, glow 4, skeleton 4, scrollbar 3, markdown 2).
- Không có hex color nào trong file trước/sau sửa. Các keyword `transparent` / `currentColor` còn lại là theme-neutral, giữ nguyên.

## DARK giữ nguyên diện mạo — căn cứ

- Mesh + glow dùng `--accent`: dark `--accent = #ffffff` (đúng 255,255,255) với cùng % → kết quả từng pixel như cũ.
- Skeleton + markdown dùng `--text`: dark `--text = #fafafa` (250) thay cho trắng 255 — chênh ~2% luminance ở các lớp phủ alpha 2–22%, không phân biệt được bằng mắt; light thì `--text = #0d0d0d` nên các lớp phủ tự đảo thành đen mờ đúng ý đồ.
- Scrollbar: công thức mới sao verbatim `polish.css`, mà `main.tsx` đã nạp `polish.css` toàn cục và `polish.css` vốn thắng cascade scrollbar của `effects.css` trong app chính (header của polish.css ghi rõ chủ đích này) — nên thumb đang hiển thị thực tế ở dark không đổi; thay đổi chỉ làm `effects.css` tự đứng đúng khi xét riêng và sửa triệt để ở light (trước: trắng 14–28% gần như vô hình trên nền sáng; nay: `--muted` #6f6f6f ở 45%/80%).

## Nợ / rủi ro cascade

1. **Nợ tên variant glow (ghi nhận, không xử lý ở lát này):** `.glow-hover--green` / `--pink` / `--amber` đều resolve về cùng accent đơn sắc ở các mức 50%/35%/30% — tên gợi màu nhưng Boom là UI monochrome và cả ba giá trị gốc vốn đều là trắng. Đổi tên/xoá selector sẽ phá caller tiềm năng; cần một lát riêng rà soát caller (hiện grep trong `boom-desktop/src` không thấy caller nào dùng ba class variant này — chỉ `.glow-hover` gốc được dùng ở `SetupWizard.tsx`) rồi mới quyết đổi tên hoặc xoá.
2. **Thứ tự/specificity scrollbar:** `effects.css` dùng `::-webkit-scrollbar-thumb` còn `polish.css` dùng `*::-webkit-scrollbar-thumb` với geometry khác (`999px`/`content-box` vs `8px`/`padding-box`). Lát này chỉ thống nhất **công thức màu** theo chỉ đạo; geometry khác nhau giữa hai file vẫn như cũ — file nào thắng cascade thì màu nay cũng giống nhau ở cả hai theme, chỉ còn khác bo góc/clip như trước.
3. **Specificity block light glow:** `[data-theme="light"] .glow-hover:hover/:active` (0,3,0) thắng base (0,2,0) bất kể thứ tự nạp — đúng ý đồ — và đã được lặp vào §9 reduced-motion (xem mục 4) để không rò shadow cho reduced-motion. Không file CSS nào khác trong repo định nghĩa `.glow-hover` (đã grep), nên không có override ngoài file này.
4. **`color-mix`:** đã được dùng sẵn khắp `tokens/components.css` và `polish.css` trong cùng codebase — không đưa thêm yêu cầu trình duyệt mới.
5. Chưa verify bằng mắt (screenshot dark/light) trong lát này — kiểm chứng ở mức parse + tsc + đối chiếu token; nên gộp vào vòng visual QA của cụm Light theme trước khi release.
