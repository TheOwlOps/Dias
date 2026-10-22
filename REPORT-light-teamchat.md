# REPORT — Light theme wave 2: patch teamchat.css (cụm 5, Group UI đợt 2)

- **Vai trò:** worker code `light-teamchat` — chỉ sửa `boom-desktop/src/styles/teamchat.css`.
- **Base:** `main @ 190a48f`, worktree `~/workspace/wt-w2-light-teamchat`, branch `worker/w2-light-teamchat`. Chỉ commit branch này, không push/merge.
- **Thiết kế nguồn:** `git show worker/w2-light-design:REPORT-light-design.md`, mục kiểm kê L-01…L-12 + khung block light §1.5 (T1–T3 áp dụng ở đây). Lưu ý: file REPORT đó trên branch `worker/w2-light-design` **bị cụt thật ở dòng 87** (dòng cuối là literal `...[truncated 13029 chars]` — blob 19.181 B), nên §2–§5 (gồm bảng giá trị §4) không đọc được từ git; các hướng sửa L-01…L-12 và khung T1–T4 ở §1.1/§1.5 thì đầy đủ và là căn cứ của patch này.
- **PHỤ THUỘC TÍCH HỢP (quan trọng):** patch này chỉ *tham chiếu* `var(--shadow-raised)` / `var(--shadow-float)` — định nghĩa dark/light của hai biến thuộc branch `worker/w2-light-tokens` (tokens/theme.css). Tại thời điểm làm, branch đó chưa có diff so với base (đã kiểm `git diff 190a48f worker/w2-light-tokens` = rỗng) và trên main cũng chưa có hai biến này: **trước khi hai token được định nghĩa, các rule dưới đây rơi về `box-shadow: none` ngầm** (custom property chưa định nghĩa → declaration invalid at computed-value time). Khi tích hợp phải merge `light-tokens` trước/cùng branch này.

## 1. Năm box-shadow đen cứng → token (ở rule gốc, mọi theme)

| Dòng (base) | Selector | Trước | Sau | Mục |
|---|---|---|---|---|
| 391 | `.tc-mention-dropdown` | `0 12px 32px rgba(0,0,0,0.28)` | `var(--shadow-float)` | L-03 |
| 682 | `.group-command-avatar` | `0 8px 22px rgba(0,0,0,0.14)` | `var(--shadow-raised)` | L-04 |
| 826 | `.group-conversation .tc-composer-wrap` | `0 18px 42px rgba(0,0,0,0.16)` | `var(--shadow-float)` | L-01 |
| 889 | `.group-mission-card` | `0 14px 32px rgba(0,0,0,0.13)` | `var(--shadow-raised)` | L-05 |
| 1323 | `.group-inspector` trong `@media (max-width: 1180px)` | `0 24px 64px rgba(0,0,0,0.34)` | `var(--shadow-float)` | L-06 |

Ánh xạ float/raised đúng theo cột "Hướng sửa" của thiết kế (dropdown/composer/drawer = float; avatar/mission-card = raised). Ba ring shadow bằng `color-mix(var(--accent)…)` ở dòng 716/1214/1362 **không** nằm trong danh sách 5 shadow đen — giữ nguyên.

## 2. Block `[data-theme="light"]` mới ở cuối teamchat.css (L-12 — trước đây file có 0 block light)

Đặt trong teamchat.css theo khuyến nghị §1.5 của thiết kế (surface sở hữu CSS của nó), không đụng tokens/theme.css.

- **T1 — Composer group (L-01/L-02, P0 trắng-trên-trắng):**
  `[data-theme="light"] .group-conversation .tc-composer-wrap { background: var(--surface); }` — wrap thành trắng đặc, elevation do base `var(--shadow-float)` (token có giá trị light riêng), đúng công thức `.gc-composer` ở theme.css:88–95 (nền `#fff` + shadow mềm đã hiệu chỉnh light). Ô nhập `.tc-input` **giữ nguyên** `var(--bg)` ở base (không thêm rule trùng): cặp `#f7f7f7` lõm trong wrap `#ffffff` + border/shadow bao làm khung — phương án (a) thiết kế đã chấp thuận. Phương án (b) đảo cặp (input `var(--surface)` trên wrap `var(--bg)`) ghi trong comment của block, để dành chốt khi có screenshot như thiết kế yêu cầu.
- **T2 — Lớp nổi (L-04/L-05):**
  `.group-command-avatar` → `background: var(--surface)` (chip trắng hơn header một bậc thật thay vì chỉ nhờ shadow);
  `.group-mission-card` → `background: var(--surface)` (bỏ gradient 145deg mà đầu trắng hoà vào inspector 1,03:1; shadow đã là `var(--shadow-raised)` ở base).
- **T3 — Mặt phẳng workspace (L-07/L-08/L-09/L-11):**
  `.group-view` → vệt radial accent giảm 7% → **3%** (phương án cụ thể thiết kế nêu; vẫn cần kiểm bằng mắt/screenshot khi tích hợp — chưa verify thị giác);
  `.group-command-header` → `color-mix(in srgb, var(--surface) 92%, transparent)` (mức tối thiểu thiết kế chỉ định);
  `.group-inspector` → `background: var(--surface-sidebar, #efefef)` — đi xuống một tông xám như `.sidebar` light ở theme.css:84–86; dùng fallback `#efefef` vì token `--surface-sidebar` trong thiết kế chỉ là "dự phòng" ở §4 (chưa đọc được do REPORT cụt) — nếu light-tokens định nghĩa token này thì nó tự thắng, không thì giá trị vẫn đúng như thiết kế;
  `.group-stats > div` → `background: var(--bg)` đặc thay cho `color-mix(var(--bg) 58%, transparent)` (sau khi mission card đã đặc theo L-05).

## 3. Không làm (đúng kỷ luật brief)

- **L-10** (`.tc-msg:hover`): thiết kế kết luận "giữ token", phương án mạnh hơn là tuỳ chọn và cần screenshot → không đổi.
- **T4 / §1.4** (chữ `--muted` trên `--surface-2` ở `.tc-mention-item-chief`, `.tc-mention-dropdown-hint kbd`, `.group-chief-badge` → `--muted-strong`): không thuộc 3 hạng mục được giao cho branch này (shadow token / composer P0 / lớp color-mix sụp); token `--muted-strong` cũng thuộc §4 chưa đọc được. Ghi nhận để parent quyết phân công — chưa selector nào trong ba selector trên được sửa.
- Không đụng: vòng working tím (grokchat.css — chờ quyết định Son, mục D-1 của thiết kế), màu status DM (DmHandoffCard.css), `BotGroupManager`, `components/GroupManager.tsx`, `styles/grokchat.css`, `tokens/theme.css`. `git status` tại worktree: chỉ `teamchat.css` modified (+ REPORT này).

## 4. Kiểm chứng (lệnh + kết quả thật)

- `grep -n "box-shadow: 0 .*rgba(0, 0, 0" teamchat.css` → **NONE** (0 shadow đen cứng còn lại); `grep -n "shadow-raised|shadow-float"` → đúng 5 vị trí 391/682/826/889/1323.
- `grep -n 'data-theme="light"' teamchat.css` → 7 selector mới ở dòng 1402–1440 (+ comment gốc dòng 11).
- **Cú pháp CSS:** parse bằng PostCSS (parser thật, lấy từ `node_modules` của cây main qua `NODE_PATH`, không cài thêm gì):
  `NODE_PATH=~/workspace/boom_git/boom-desktop/node_modules node -e "postcss.parse(...)"` → **PARSE OK — 191 rules, 780 declarations**; kiểm phụ: cân bằng ngoặc `{`/`}` = 0, file 1.383 → 1.443 dòng.
- **Không chạy `npm run build`**: tại thời điểm kiểm, máy đang tải cao (load average 9,31 — nhiều worker đợt 2 chạy song song), và thay đổi chỉ nằm trong 1 file CSS đã qua parser thật + đối chiếu grep từng selector ở trên. Build đầy đủ + screenshot light (chốt L-02 phương án a/b, L-07 vệt 3%) là việc còn nợ ở khâu tích hợp — **chưa verify runtime/thị giác**, không tuyên bố đã verify.
