# REPORT — light-tokens (cụm 5, Light theme wave 2, Group UI đợt 2)

- **Vai trò:** worker `light-tokens` — chỉ sửa `boom-desktop/src/tokens/theme.css`.
- **Base:** `main @ 190a48f`, worktree `~/workspace/wt-w2-light-tokens`, branch `worker/w2-light-tokens`. Không push/merge, không sửa cây main, không đụng các file cấm (BotGroupManager, GroupManager.tsx, teamchat.css, DmHandoffCard.css) — `git diff --stat` xác nhận chỉ 1 file: `boom-desktop/src/tokens/theme.css | 25 insertions(+)`.

## ⚠️ Vấn đề dữ kiện thiết kế (integrator cần biết)

`git show worker/w2-light-design:REPORT-light-design.md` (commit `0724ec2`) **không chứa §2–§5**: file đã commit bị cắt cụt giữa §1.5 — nội dung cuối file theo đúng byte là dòng `- Thứ tự` rồi ký tự literal `...[truncated 13029 chars]`. Đã kiểm chứng:

- `git show … | wc`/python: file 19.181 byte, heading cuối cùng là `### 1.5`, không có `## 4` (`find('## 4') = -1`), `b'[truncated' in data = True`.
- Grep toàn bộ ~70 branch trong repo (`git grep` từng branch) + các worktree design đợt 2 khác + `~/workspace/group-ui-fanout/`: tên `--shadow-raised`/`--muted-strong` chỉ xuất hiện trong chính file thiết kế bị cụt đó; **bảng giá trị §4 không tồn tại ở bất kỳ đâu trong repo**.

Vì vậy tên biến + vị trí đặt lấy đúng theo thiết kế (được nhắc nhất quán ở §0/§1), còn **giá trị dưới đây được suy ra từ các neo còn nguyên trong §0/§1 của chính báo cáo thiết kế** (kê ở từng token). Khi worker light-design giao lại §4 đầy đủ, integrator đối chiếu 6 giá trị này — nếu §4 khác, chỉ cần sửa đúng 6 dòng trong theme.css, mọi worker tham chiếu theo tên biến không ảnh hưởng.

Kiểm chứng phương pháp suy: phép tính WCAG trong báo cáo này cho `--muted #6f6f6f` trên `--surface-2 #ededed` = **4,29:1**, khớp chính xác số đo §1.4 của báo cáo thiết kế (4,29:1).

## Token đã thêm (đúng 3, ở cả 2 khối theme)

Đặt trong `:root` (dark mặc định) ngay sau nhóm màu ngữ nghĩa, và trong `[data-theme="light"]` tại vị trí tương ứng.

| Token | Dark (`:root`) | Light (`[data-theme="light"]`) | Neo thiết kế |
|---|---|---|---|
| `--muted-strong` | `#d4d4d8` | `#52525b` | §1.4/§2: nhãn nhỏ trên `--surface-2` cần ≥4,5:1; `--muted` light chỉ đạt 4,29:1 trên `#ededed`. Giá trị light đạt **6,60:1** trên `#ededed` (7,73:1 trên `--surface`, 7,22:1 trên `--bg`); dark đạt **10,24:1** trên `#262626`. Cả hai đều là bậc xám zinc đã có sẵn trong palette của file (`#d4d4d8` = `--success` dark, `#52525b` = `--success` light) — mạnh hơn `--muted` đúng một bậc, không thêm hue. |
| `--shadow-raised` | `0 8px 22px rgba(0, 0, 0, 0.14)` | `0 1px 2px rgba(16, 16, 16, 0.05), 0 8px 22px rgba(16, 16, 16, 0.08)` | §1 L-04/L-05: lớp "raised" = avatar chip (dark cứng hiện tại `0 8px 22px rgba(0,0,0,0.14)`) + mission card (`0 14px 32px …0.13`, cùng họ liều). Light theo dải shadow đã hiệu chỉnh sẵn trong app (`.gc-composer` light ở chính theme.css: 0,05–0,08, §1.3). |
| `--shadow-float` | `0 18px 42px rgba(0, 0, 0, 0.28)` | `0 1px 2px rgba(16, 16, 16, 0.06), 0 18px 42px rgba(16, 16, 16, 0.12)` | §1 L-01/L-03/L-06: lớp "float" = composer wrap (hình học dark `0 18px 42px`, liều 0,16), mention dropdown (liều 0,28), drawer overlay (0,34) — token dark giữ hình học composer + liều dropdown. §1 L-03 ghi rõ light của token này hạ alpha xuống **~0,10/0,14** → lớp chính 0,12 nằm giữa dải đó. |

**Không thêm** đúng như brief: `--status-working` (chờ quyết định D-1 của Son), `--glow`, `--surface-sidebar` (biến dự phòng §4 — chỉ thêm khi patch cần, hiện chưa cần). Grep xác nhận 0 xuất hiện.

## Kiểm chứng (lệnh + kết quả thật)

1. `grep -n "shadow-raised|shadow-float|muted-strong|status-working|--glow|--surface-sidebar" boom-desktop/src/tokens/theme.css`
   → 3 token có mặt tại dòng 29/35/36 (khối `:root`) và 82/87/90 (khối `[data-theme="light"]`); đếm `--<token>:` = **2 cho mỗi token**; token cấm = **0**.
2. `npm run build` trong `boom-desktop` của worktree (node_modules symlink từ `~/workspace/boom_git/boom-desktop/node_modules`, đã gỡ symlink + `dist/` sau khi build):
   → **PASS**, exit 0, `✓ built in 52.14s` (chỉ có warning chunk-size/dynamic-import có từ trước, không liên quan thay đổi này).
3. Grep CSS đã build (`dist/assets/*.css`) trước khi xoá: cả 6 định nghĩa đều xuất hiện nguyên giá trị (postcss rút `0.14` thành `.14`), gồm cả 2 giá trị light 2 lớp.
