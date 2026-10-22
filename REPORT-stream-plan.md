# REPORT — stream-plan (cụm 5 Stream states, Lát A: PlanCard)

- **Branch:** `worker/gui-stream-plan` (tạo từ `origin/main` @ `44c68ae` vào worktree riêng `~/workspace/wt-gui-stream-plan`). Không push/merge, không sửa main tree.
- **File tracked duy nhất sửa:** `boom-desktop/src/components/PlanCard.tsx`. Thêm duy nhất file này (`REPORT-stream-plan.md`) ở gốc worktree. Không sửa `GroupChatView.tsx`, `teamchat.css`, `lib/types.ts`, locales hay file khác.
- **Kiểm chứng type:** `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules symlink từ main tree, đã ignored, không commit) → **exit 0, không có output/lỗi**.

## Thay đổi (đúng thiết kế đã chốt)

1. **Map status → icon nội bộ** qua helper `stepIcon(status)` (nhãn nội bộ: done / in_progress / blocked / pending):
   - `done` → `CheckCircle2`
   - `in_progress` → `Loader2` với class spin sẵn có `thoughts-spin` (đúng pattern cũ trong chính file này và `Thoughts.tsx`; định nghĩa ở `grokchat.css`)
   - `blocked` → `Ban` (lucide-react 0.400.0, đã kiểm chứng export tồn tại trong `lucide-react.d.ts`)
   - còn lại (`pending`/khác) → `Circle`
   - Nhận diện blocked bằng so sánh chuỗi `(s.status as string) === "blocked"`, kèm comment trỏ nguồn backend `crates/boom-core/src/tools/plan.rs` (enum status của tool là `pending | in_progress | blocked | done`). **Không** sửa `lib/types.ts`: lát biên dịch với union hiện tại (`pending | in_progress | done`) và chạy đúng với dữ liệu runtime mang `blocked`, cũng như khi main agent nới union sau.
2. **Prop mới optional `live?: boolean`** (mặc định `false`, tương thích ngược hoàn toàn): khi `live`, header thêm spinner nhỏ `Loader2 size={12}` class `thoughts-spin` ngay cạnh progress và root thêm class `plan-card-live`.
3. **Key của step:** từ index thuần `key={i}` → `` key={`${i}-${s.text}`} ``.
4. **Progress:** tách thành biến `progress` (chuỗi `chat.planProgress` đã dịch, thay `{done}`/`{total}` như cũ) và gán `aria-label={progress}` cho span progress. Nếu có ≥1 step blocked, nối thêm số lượng blocked dạng số thuần: `${baseProgress} · ${blockedCount}` (không bịa key mới — xem mục i18n).
5. **Giữ nguyên:** rỗng → `null`; header `ListChecks` + `chat.planTitle`; class `plan-step-{status}` (nên step blocked tự nhận class `plan-step-blocked`); hành vi `compact` (`plan-card-compact`).

## Rà soát i18n (grep `boom-desktop/public/locales/en.json` trước khi dùng)

- `chat.planTitle` = `"Plan"` — **có** (dòng 93), giữ nguyên cách dùng cũ.
- `chat.planProgress` = `"{done}/{total} steps done"` — **có** (dòng 94), giữ nguyên.
- `chat.planBlocked` — **KHÔNG có** trong en.json. Không dùng, không bịa. Đây là **đề xuất riêng cho main agent**: thêm key `chat.planBlocked` (8 locale, giữ parity) để sau này thay hậu tố số thuần `· N` bằng nhãn dịch đầy đủ, đồng thời nới union `PlanStep.status` trong `lib/types.ts` thêm `"blocked"`.

## Bằng chứng ChatView không hồi quy (props/render mặc định)

- Hai call site duy nhất trong `ChatView.tsx` (không sửa file này): `<PlanCard steps={msg.plan} compact />` và `<PlanCard steps={sessionPlan} />` — cả hai **không truyền `live`**, nên `live=false`: không thêm class `plan-card-live`, không render spinner phụ; class root/head/steps và nội dung giữ nguyên như trước.
- Với các status thuộc union hiện tại (`pending`/`in_progress`/`done`), icon render ra y hệt cũ (cùng component, cùng size 13, cùng class spin cho `in_progress`).
- Khác biệt render mặc định duy nhất: span progress có thêm thuộc tính `aria-label` (không đổi giao diện/text hiển thị) và key React của step đổi (thuộc tính nội bộ React, không xuất hiện trong DOM). Text progress chỉ đổi khi dữ liệu thật có step `blocked` — trạng thái trước đây không thể biểu diễn trong union và từng rơi về icon `Circle`.

## Rủi ro / việc còn lại cho main agent

- Hậu tố blocked hiện là số thuần (`· N`) do chưa có key i18n — người dùng chưa thấy chữ "blocked"; chờ main agent thêm `chat.planBlocked` + nới union `PlanStep` trong `lib/types.ts`.
- Class hook `plan-card-live` chưa có CSS trong lát này (không được sửa file CSS theo kỷ luật lát); styling cho trạng thái live thuộc lát CSS/main agent.
- `aria-label` đặt trên `<span>` không có `role` — đúng yêu cầu thiết kế, nhưng một số screen reader có thể không đọc thuộc tính này trên phần tử tĩnh.
- Chưa verify bằng chạy UI thật/screenshot trong lát này; bằng chứng là `tsc` sạch + rà soát call site ở trên.
