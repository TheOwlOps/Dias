# REPORT — dm-card (cụm 4: DmHandoffCard)

- **Branch:** `worker/gui-dm-card` (worktree `~/workspace/wt-gui-dm-card`), tạo từ `origin/main` tại `44c68ae`. Không push/merge, không sửa main tree.
- **File tracked duy nhất được sửa trong phần việc của worker này:** `boom-desktop/src/components/DmHandoffCard.tsx` (+ report này ở gốc worktree).
- **Không sửa:** `teamchat.css`, `GroupChatView.tsx`, `lib/botGroups.ts`, `public/locales/*.json` hay file khác. Không thêm locale key nào.

## Stacked dependencies (cherry-pick, ghi riêng — không phải việc của worker này)

1. **DmStatusPill (bắt buộc):** commit gốc `ac8c816` trên `worker/gui-dm-status` → cherry-pick thành `bb8ccd5` trên branch này. Mang theo `boom-desktop/src/components/DmStatusPill.tsx` + `REPORT-dm-status.md` nguyên trạng của worker đó.
2. **DmHandoffCard.css (đã có sẵn khi bắt đầu):** commit gốc `b824ec9` trên `worker/gui-dm-css` → cherry-pick thành `aa26f0a` trên branch này. Mang theo `boom-desktop/src/components/DmHandoffCard.css` + `REPORT-dm-css.md` nguyên trạng.
   - **Trạng thái dependency CSS: ĐÃ GIẢI QUYẾT** — branch `worker/gui-dm-css` đã có commit tại thời điểm bắt đầu, nên đã cherry-pick thật thay vì chỉ ghi dependency. `DmHandoffCard.tsx` có `import "./DmHandoffCard.css";` và file đích tồn tại trong cây này.
   - Lưu ý tích hợp còn lại (thuộc main agent, ngoài phạm vi worker này, đã ghi trong `REPORT-dm-css.md`): xoá block DM legacy trong `boom-desktop/src/styles/teamchat.css` (dòng 639–721 ở base). Sheet mới thắng block cũ nhờ parent-qualified selectors cho tới khi block cũ bị xoá.

## i18n — kiểm chứng trước khi dùng

- `common.retry` **tồn tại trong cả 8 locale** (`boom-desktop/public/locales/*.json`, đã grep + parse JSON kiểm tra) — dùng làm nhãn nút Retry ở error state.
- `dm.loadFailed` / `dm.notFound` **chưa có** và **không được thêm** (đúng kỷ luật): không hardcode chuỗi UI mới nào.
  - Error state: icon `AlertTriangle` (`aria-hidden`) + `role="alert"` + preview text + nút retry nhãn `common.retry` — không cần chữ lỗi riêng.
  - Not-found state: chỉ hiện preview, không retry.
- Giữ nguyên toàn bộ key `dm.*` hiện có (`dm.collaborating`, `dm.loading`, `dm.task`, `dm.context`, `dm.reply`, `dm.depth`, và 4 key `dm.status*` nay do `DmStatusPill` dùng).

## Đã làm — `DmHandoffCard.tsx`

1. **Kiểu `BotDM` dùng chung, bỏ type nội bộ:** xoá object type inline cũ (`status: string`); state `dm` là `BotDM | null` với `import type { BotDM } from "../lib/botGroups"`. Import `DmStatusPill` và dùng thay ternary `statusLabel` cũ ở cả collapsed lẫn detail. Helper narrowing `isDmStatus(value: unknown): value is BotDM["status"]`: status lạ (không thuộc union `pending|replied|timeout|failed`) thì **không render pill, không ép Pending** như ternary cũ.
2. **Máy trạng thái tải:** `DmLoadState = idle | loading | ready | error | not-found | no-id`.
   - `no-id`: message không có marker `[dm:<id>]` → mở chỉ hiện preview, không fetch (khởi tạo state trực tiếp từ `dmId`).
   - Fetch bằng `apiGetGroupDms(groupId).find((d) => d.id === dmId)` như trước, qua wrapper **dedupe in-flight theo `groupId`**: `Map` module-level chỉ giữ promise đang bay, tự xoá entry khi promise settle (cả resolve lẫn reject) — **không cache kết quả**, các card cùng group mở đồng thời dùng chung 1 request.
   - **Guard thứ tự bằng ref:** `requestSeqRef` tăng ở mỗi lần fetch và khi unmount (cleanup `useEffect`); promise resolve muộn (toggle nhanh, request bị thay, đã unmount) bị bỏ, không setState muộn.
   - **Mỗi lần mở mà `dm.status === "pending"` thì fetch lại tươi** (không polling). Record đã fetch ở trạng thái khác được giữ nguyên khi đóng/mở; error không tự fetch lại khi mở (có nút Retry riêng), not-found không fetch lại khi mở (không retry-loop).
3. **Collapsed:**
   - Bỏ emoji 🤖 khỏi title; icon `MessagesSquare` giữ nguyên ở đầu toggle.
   - Route from→to tách từ `bot_name`: bỏ prefix 🤖, `split("→")` + trim + bỏ phần rỗng, nối lại bằng `" → "`; không tách được (ít hơn 2 phần) thì giữ nguyên tên đã làm sạch.
   - Preview (`previewText`) = text đã strip prefix `[dm:<id>]` và strip best-effort tiền tố backend `💬 Private DM (depth N):` (regex `^\s*(?:💬\s*)?Private DM \(depth \d+\):`, case-insensitive).
   - Thời gian dùng `<time dateTime={message.created_at} title={formatFullTime(...)}>{formatSmartTime(...)}</time>` — thêm import `formatFullTime` từ `lib/formatTime` (cùng mẫu `GroupChatView`).
   - **Status pill ở collapsed chỉ hiện khi đã có record fetch thật** (`dm !== null`, state còn giữ khi đóng) — không đoán Pending trước fetch.
4. **Expanded:**
   - Detail có `id={useId()}` + `role="region"`; nút toggle có `aria-controls={detailId}` (+ `aria-expanded` như trước).
   - Header detail (`dm-handoff-meta`): `dm.from_bot_name → dm.to_bot_name` từ record đã fetch + chip depth (`dm.depth: N`) + `DmStatusPill` (qua `isDmStatus`). Hàng status cũ (`dm-status dm-status-*` + nhãn) bị thay bởi pill ở header.
   - Thân giữ cấu trúc row cũ (`dm-handoff-row` / `dm-handoff-label` / `dm-handoff-reply`): task, context (khi có), reply (khi có) — text dài do `DmHandoffCard.css` lo (`pre-wrap`/`overflow-wrap: anywhere`/`min-width: 0`).
   - Loading: `role="status"` + spinner `Loader2` (`className="animate-spin"`, `aria-hidden`) + text `dm.loading`.
   - Error: `role="alert"` + icon + preview + nút Retry (`common.retry`, gọi lại `loadDm`).
   - Not-found: hiện preview, không nút retry, không vòng lặp.
5. **Giữ nguyên** props `{ groupId, message }`, hành vi mở/đóng cơ bản, `data-testid="dm-handoff-card"` và các class markup cũ mà CSS mới đã map (`dm-handoff-card/toggle/title/detail/row/label/reply/preview/meta/loading`, `tc-msg-time`).

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree → **exit 0, không output lỗi** (kể cả side-effect import `./DmHandoffCard.css` — không lỗi module CSS). `node_modules` được symlink (ignored) từ main tree để chạy tsc, đã gỡ symlink sau khi chạy, không commit.
- Tự rà diff trước commit: ngoài 2 commit cherry-pick dependency (ghi riêng ở trên), phần việc của worker này chỉ chạm `DmHandoffCard.tsx` + `REPORT-dm-card.md`.
- **Chưa verify runtime/live:** không chạy app thật trong worker này — hành vi fetch/dedupe/guard được rà bằng đọc code + typecheck, chưa có test tự động cho component này trong repo.

## Rủi ro / lưu ý cho bước tích hợp

- Block DM legacy trong `teamchat.css` vẫn còn (việc xoá thuộc main agent theo `REPORT-dm-css.md`); trước khi xoá, sheet mới vẫn thắng nhờ specificity.
- `useId()` sinh id chứa ký tự `:` — hợp lệ cho `id`/`aria-controls` trong HTML5/React, nhưng selector CSS thủ công nhắm vào id này cần escape; hiện không có selector nào làm vậy.
- Dedupe Map là module-level dùng chung mọi card: promise của một group đang bay sẽ được mọi card cùng group dùng chung (đúng ý dedupe); entry luôn bị xoá khi settle nên không rò rỉ cache.
- Khi refetch DM đang pending, detail tạm hiện loading thay cho record cũ; record cũ vẫn giữ ở state (collapsed pill không nhấp nháy mất) và được thay khi fetch mới về.
