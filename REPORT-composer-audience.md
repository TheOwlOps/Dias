# REPORT — composer-audience (cụm 6, Composer group)

- Branch: `worker/gui-composer-audience` (worktree `~/workspace/wt-gui-composer-audience`, tạo từ `origin/main` @ `44c68ae`)
- File tracked duy nhất tạo mới: `boom-desktop/src/lib/groupAudience.ts` (+ report này). Không sửa `GroupChatView.tsx`, `lib/botGroups.ts` (chỉ import đọc `findMentions` + type `BotRef`), `teamchat.css`, locales hay file nào khác. Không push/merge.
- Trạng thái wiring: **chưa wire** — module chưa được import ở đâu cả. Điều kiện tích hợp ghi ngay đầu file: main agent phải nối vào `GroupChatView` trong cùng đợt tích hợp; không merge riêng file này khi chưa dùng (no decorative code).

## API đã tạo (`boom-desktop/src/lib/groupAudience.ts`, thuần, không React, không fetch)

| Export | Ký hiệu |
|---|---|
| `effectiveChief` | `(members: BotRef[], chiefBotId: string \| null \| undefined) => BotRef \| null` |
| `GroupAudience` | `{kind:"fanout",sender,recipients} \| {kind:"mentions",targets} \| {kind:"chief",chief} \| {kind:"empty"}` |
| `deriveGroupAudience` | `(input: {fromBotId: string \| null \| undefined; text: string; members: BotRef[]; chiefBotId?: string \| null}) => GroupAudience` |
| `audienceHasIgnoredMentions` | `(a: GroupAudience, text: string, members: BotRef[]) => boolean` — giữ lại, không thừa: nó là dữ kiện duy nhất của nhánh fan-out mà `deriveGroupAudience` không lộ ra, và UI cần nó để cảnh báo "mention không áp dụng khi gửi như bot" thay vì im lặng gây hiểu lầm. |

## Đối chiếu routing backend (đọc trực tiếp trước khi code, không suy đoán)

Nguồn sự thật: `crates/boom-core/src/server/routes/bot_groups.rs` — `dispatch_group_message` (được `post_group_message` gọi), `crates/boom-core/src/storage/bot_groups.rs` — `BotGroupStore::effective_chief`, `crates/boom-core/src/groups/mod.rs` — `parse_mentions`.

| Nhánh | Backend thật | Lib này |
|---|---|---|
| 1. Fan-out | `dispatch_group_message`: `from_bot_id` có mặt → lặp `group.bot_ids` lọc `id != from_bot_id`, theo thứ tự nhóm; mention/chief không được xét trong nhánh này. | `fromBotId` tìm thấy trong `members` → `{kind:"fanout", sender, recipients: members trừ sender, giữ thứ tự members}`. |
| 2. Mentions | Chỉ khi `from_bot_id.is_none()`: roster = member resolve được từ storage, `parse_mentions(text, roster)`; rỗng → rơi xuống chief, không rỗng → `mentioned_flow` với đúng thứ tự mention, dedupe. | Không fan-out → `findMentions(text, members)` (hàm export sẵn của `./botGroups`, cùng hàm UI dùng lúc gửi; matching longest-name-first, case-insensitive, word-boundary, first-mention order, dedupe — khớp `parse_mentions`, kể cả việc `[HANDOFF:@x]` và email không tính là mention — đã kiểm bằng test runtime bên dưới). Rỗng → chief, có → `{kind:"mentions", targets}`. |
| 3. Chief | `chief_triage_flow`: `effective_chief(group)` rỗng → lỗi 400 "group has no bots to answer". | `effectiveChief(members, chiefBotId)` → `{kind:"chief", chief}`. |
| Chief hiệu dụng | `effective_chief`: `chief_bot_id` còn là member → nó; ngược lại `bot_ids.first()`; nhóm rỗng → `None`. | Giống hệt: designated còn trong `members` → nó; ngược lại `members[0]`; `members` rỗng → `null`, và `deriveGroupAudience` trả `{kind:"empty"}` trước mọi nhánh khi `members` rỗng. |

### Lựa chọn cho `fromBotId` không thuộc members (ghi rõ theo yêu cầu)

Nếu không tìm thấy sender trong `members`, hàm **rơi xuống nhánh mention/chief như user thường**, không bịa một fan-out cho sender không gọi tên được. Lý do: composer chỉ cho send-as bằng member, nên id lạ ở đây là state UI đã stale; dự đoán chief/mentions là dự đoán ít gây hiểu lầm nhất ở phía client. Đã ghi lựa chọn này cả trong docstring của `deriveGroupAudience` lẫn header file.

**Divergence phải biết khi tích hợp:** backend KHÁC ở điểm này — `post_group_message` chỉ 404 khi bot hoàn toàn không tồn tại, và ghi chú trong code nói sender có thể là bot ngoài nhóm ("the sender may be an external bot"); với sender ngoài nhóm đó, `dispatch_group_message` sẽ fan-out cho **toàn bộ** member. Đường đó không tới được từ group composer UI (đối tượng module này mô hình hoá), nhưng nếu sau này UI cho chọn sender ngoài nhóm thì phải sửa nhánh này trước.

### Giới hạn phạm vi (đã ghi trong header file)

Lib chỉ dự đoán **dispatch ban đầu**. Reply phụ thuộc nội dung bot trả lời không dự đoán được bằng hàm thuần: bot fan-out/mention có thể handoff 1 cấp, chief có thể delegate cho specialist rồi tổng hợp. UI phải diễn đạt kiểu "sẽ trả lời đầu tiên / sẽ nhận tin này", không khẳng định đây là toàn bộ người sẽ nói.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules là symlink ignored từ main tree, không commit): **exit 0, không output lỗi** — sạch.
- Kiểm chứng runtime bổ sung (không phải một phần của repo, bundle bằng esbuild ra `/tmp` rồi chạy node, 15 assertion): **15/15 PASS** — empty, chief mặc định/designated/stale-fallback, `effectiveChief` nhóm rỗng, mentions giữ thứ tự + dedupe, mention lạ → chief, fan-out trừ sender giữ thứ tự, fan-out nhóm 1 member → `recipients: []`, non-member `fromBotId` → mentions và → chief, `[HANDOFF:@…]` không tính là mention, `audienceHasIgnoredMentions` true/false đúng nhánh.

## Rủi ro / lưu ý tích hợp

1. Chưa wire vào `GroupChatView` (theo đúng kỷ luật đợt này) — merge riêng sẽ thành code chưa ai dùng; main agent nối UI trong cùng đợt tích hợp.
2. Divergence sender-ngoài-nhóm như trên: an toàn cho composer hiện tại, sai nếu mở send-as cho bot ngoài nhóm.
3. `findMentions` vs `parse_mentions`: hai regex độc lập nhưng tương đương trên các ca đã test (tên nhiều từ, hoa/thường, biên từ, handoff, email). Nếu backend đổi `parse_mentions`, phải đối chiếu lại cả hai phía — header file đã chỉ rõ cặp này.
4. `members` do caller cấp phải theo thứ tự `bot_ids` của nhóm và đã resolve (bot bị xoá khỏi storage mà vẫn còn trong `bot_ids` thì backend bỏ qua khi dựng roster, còn lib tin danh sách caller đưa): caller nên truyền đúng danh sách member đang hiển thị/resolve được.
