# REPORT — Light theme wave 2: light-dm (cụm 5, Group UI đợt 2)

- **Vai trò:** worker code `light-dm` — áp `--muted-strong` cho chữ muted
  fail contrast ở DM + các selector teamchat được thiết kế chỉ đích danh.
- **Base:** `main @ 190a48f`. Worktree `~/workspace/wt-w2-light-dm`,
  branch `worker/w2-light-dm`. Chỉ commit branch này, không push/merge.
- **File đã sửa (2):**
  `boom-desktop/src/components/DmHandoffCard.css`,
  `boom-desktop/src/styles/teamchat.css` (chỉ 3 selector ở bảng §2 dưới đây).

## 1. Lưu ý về nguồn thiết kế (đọc trước)

`REPORT-light-design.md` trên branch `worker/w2-light-design` **bị cắt
cụt trong chính file đã commit**: file dài 19.181 byte / 86 dòng và dòng
cuối là nguyên văn `...[truncated 13029 chars]` — toàn văn §2 và §4
**không tồn tại trong branch đó** để đọc.

Phạm vi làm việc ở đây được dựng lại từ phần còn đọc được + brief của
parent, và mọi con số đều được script ở §4 tái lập khớp tuyệt đối với
số của thiết kế:

- §0 (còn nguyên): 4 status DM ở light đều đạt ≥4,5:1; fail thật chỉ ở
  "pill nền chung muted trên `#f2f2f2` = 4,49:1" và "`--muted` trên
  `--surface-2` = 4,29:1 (§1.4/§2.4)".
- §1.4 (còn nguyên): bảng selector teamchat có chữ `--muted` trên
  `--surface-2`, và hướng sửa "thống nhất với §2.5: các nhãn nhỏ trên
  surface-2 dùng `--muted-strong` (§4) thay vì đổi `--muted` toàn cục".
- Brief parent: `--muted-strong` light = `#595959` (thiết kế §4), token
  do worker `light-tokens` định nghĩa ở `tokens/theme.css` — worker này
  chỉ tham chiếu biến, không định nghĩa.

## 2. Đã sửa — 4 khai báo, theo đúng chỉ định

| # | File / selector | Trước | Sau | Lý do |
|---|---|---|---|---|
| 1 | `DmHandoffCard.css` — `.dm-status-pill, .dm-handoff-card .dm-status` (rule nền chung của pill) | `color: var(--muted)` | `color: var(--muted-strong)` | muted trên nền pill `color-mix(surface-2 70%, surface)` = `#f2f2f2` ở light: 4,49:1 < 4,5 |
| 2 | `teamchat.css` — `.tc-mention-item-chief` (§1.4) | `color: var(--muted)` | `color: var(--muted-strong)` | muted trên `--surface-2` `#ededed`: 4,29:1 < 4,5 |
| 3 | `teamchat.css` — `.tc-mention-dropdown-hint kbd` (§1.4) | (không có `color` — kế thừa `--muted` từ `.tc-mention-dropdown-hint`) | thêm `color: var(--muted-strong)` | chữ kế thừa muted trên chip `kbd` nền `--surface-2`: 4,29:1 < 4,5. Chữ hint bên ngoài chip nằm trên `--surface` (5,02:1, đạt) nên giữ nguyên `--muted` |
| 4 | `teamchat.css` — `.group-chief-badge` (§1.4) | `color: var(--muted)` | `color: var(--muted-strong)` | muted trên `--surface-2`: 4,29:1 < 4,5 |

Mỗi chỗ đều kèm comment trong CSS ghi số contrast + điều kiện, để lần
đọc sau không ai "sửa lại" về `--muted`.

## 3. TUYỆT ĐỐI không đụng — đã kiểm chứng

- **4 màu status DM giữ nguyên từng chữ** (theo lệnh parent và đo đạc
  của thiết kế — cả 4 đều đã đạt): `is-replied` / `is-pending` /
  `is-timeout` / `is-failed` không có dòng nào trong diff.
  Về cascade: 4 rule status đều tự khai `color` với specificity cao
  hơn rule nền chung (`.dm-status-pill.is-*` 0-2-0 > `.dm-status-pill`
  0-1-0; legacy `.dm-handoff-card .dm-status.dm-status-*` 0-3-0 >
  0-2-0) nên việc đổi rule nền **không** rò sang status nào — đặc biệt
  `is-pending` vẫn là `var(--muted)` trên nền riêng sáng hơn của nó.
- **`tokens/theme.css` không sửa** — không định nghĩa `--muted-strong`
  ở bất cứ file nào trong patch này (assertion ở §5; token thuộc
  worker `light-tokens`).
- **`--muted` toàn cục không đổi** (đúng §2.5 của thiết kế).
- Không đụng `BotGroupManager` (default export),
  `components/GroupManager.tsx`, hay bất kỳ file nào khác:
  `git status` chỉ có 2 file CSS trên + REPORT này.

Các chữ muted còn lại trong `DmHandoffCard.css` đã tính và **đạt** nên
không đổi: `.dm-handoff-toggle` 5,02:1 (trên `--surface`),
`.dm-handoff-label` / `.dm-handoff-preview` / `.dm-handoff-meta` /
`.dm-handoff-loading` 4,94:1 (trên nền detail
`color-mix(bg 26%, surface)` = `#fdfdfd`).

## 4. Bảng contrast trước/sau (script tự tính, §5)

Công thức WCAG 2.x như thiết kế: tuyến tính hoá sRGB từng kênh,
`L = 0,2126R + 0,7152G + 0,0722B`, tỉ lệ `(L1+0,05)/(L2+0,05)`.
`color-mix` nội suy tuyến tính trong sRGB và **làm tròn về pixel
nguyên** như trình duyệt render — chi tiết này quyết định: nền pill
chưa làm tròn (242,4) cho 4,50:1 nhưng pixel render `#f2f2f2` (242)
cho 4,49:1, khớp số của thiết kế.

### Light — các chỗ đã sửa

| Chỗ | Trước | Sau | Ngưỡng |
|---|---|---|---|
| DM pill nền chung: `#6f6f6f` → `#595959` trên `#f2f2f2` | **4,49:1 FAIL** | **6,26:1 PASS** | 4,5:1 |
| `.tc-mention-item-chief`: muted → muted-strong trên `#ededed` | **4,29:1 FAIL** | **5,98:1 PASS** | 4,5:1 |
| `.tc-mention-dropdown-hint kbd`: (kế thừa) muted → muted-strong trên `#ededed` | **4,29:1 FAIL** | **5,98:1 PASS** | 4,5:1 |
| `.group-chief-badge`: muted → muted-strong trên `#ededed` | **4,29:1 FAIL** | **5,98:1 PASS** | 4,5:1 |

### Light — 4 status DM không đổi (script tái lập khớp số thiết kế)

| Status | Cặp màu | Kết quả (script = thiết kế) |
|---|---|---|
| replied | `--text #0d0d0d` trên `mix(accent 14%, surface)` `#dddddd` | 14,31:1 PASS |
| pending | `--muted #6f6f6f` trên `mix(surface-2 35%, surface)` `#f9f9f9` | 4,77:1 PASS |
| timeout | `--text #0d0d0d` trên `mix(muted 14%, surface)` `#ebebeb` | 16,30:1 PASS |
| failed | `--text #0d0d0d` trên `mix(muted 22%, surface)` `#dfdfdf` | 14,58:1 PASS |

### Dark — nền trước khi sửa (để đối chiếu, không phải mục tiêu)

`--muted` dark `#a1a1aa` trên nền pill dark `#242424` = 6,06:1 và trên
`--surface-2` dark `#262626` = 5,90:1 — dark vốn đã đạt; phần "sau" ở
dark phụ thuộc giá trị dark của `--muted-strong` do thiết kế §4 /
worker `light-tokens` định nghĩa (xem phụ thuộc ở §6).

## 5. Kiểm chứng đã chạy thật

Lệnh: `python3 /tmp/contrast_light_dm.py` (chỉ tính) và
`python3 /tmp/contrast_light_dm.py --check-files <DmHandoffCard.css>
<teamchat.css>` (tính + parse file thật sau sửa để assertion).
Script không commit vào repo (chỉ là công cụ đo); thuật toán + mọi
input hex đều ghi ở §4 và trong comment của từng hunk để tái lập được.

Kết quả assertion sau sửa — cả 6 đều `True`:

```
DM base pill uses muted-strong: True
DM is-pending still var(--muted): True | untouched vs replied/timeout/failed text: True
teamchat .tc-mention-item-chief muted-strong: True
teamchat .tc-mention-dropdown-hint kbd muted-strong: True
teamchat .group-chief-badge muted-strong: True
no --muted-strong definition in either file (token lives in theme.css): True
```

Kiểm chứng phụ đã chạy:

- `git diff` toàn bộ: chỉ 4 hunk ở đúng 4 selector trên, ngoài comment
  chỉ có 4 dòng `color:` thay đổi/thêm. Không dòng nào thuộc 4 status.
- `grep -n "muted-strong"` trên 2 file: 4 dòng `color: var(--muted-strong)`
  + các dòng comment; không có khai báo token.
- Đếm ngoặc CSS sau sửa: `DmHandoffCard.css` 34/34,
  `teamchat.css` 192/192 — cân bằng.
- Không chạy build/dev-server: thay đổi thuần khai báo màu trong CSS,
  mức verify là script contrast + parse/grep trên file thật (nêu rõ để
  không ai hiểu nhầm là đã verify bằng mắt trên UI).

## 6. Phụ thuộc / việc cho integrator

- **`--muted-strong` chưa có ở base `190a48f`** (khi kiểm tra, branch
  `worker/w2-light-tokens` vẫn đang ở đúng `190a48f`, chưa commit
  token). Patch này chỉ tham chiếu biến như được giao. Trước khi token
  đó được merge vào `tokens/theme.css` (dark + light, light =
  `#595959`), 4 khai báo trên chưa có hiệu lực (biến chưa định nghĩa
  → `color` không hợp lệ lúc tính, phần tử kế thừa màu cha). Thứ tự
  merge an toàn: `light-tokens` trước hoặc cùng đợt với branch này.
- Giá trị **dark** của `--muted-strong` nằm trong phần §4 đã mất của
  thiết kế (xem §1) — integrator đối chiếu với bản §4 đầy đủ nếu có
  nguồn khác; yêu cầu tối thiểu: contrast dark của 4 selector trên
  không thấp hơn nền dark đã đo ở §4 (5,90–6,06:1).
