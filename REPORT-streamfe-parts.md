# REPORT — streamfe-parts (cụm 2, Group UI đợt 2)

- **Branch:** `worker/w2-streamfe-parts`, base `main @ 190a48f` (worktree `~/workspace/wt-w2-streamfe-parts`).
- **Thiết kế bám theo:** `worker/w2-streamfe-design @ 06646a5` — `REPORT-streamfe-design.md` §2.2, §5, §6 (bản chốt, gồm đính chính của coordinator: huỷ phần `[dm:]` trong RichText/tokenize).
- **Không đụng:** `GroupChatView.tsx`, `lib/botGroups.ts` (lát render/lib của worker khác), `BotGroupManager` default export, `components/GroupManager.tsx`, `tokenizeMentions`/`RichText`/`GroupMessageBody` (hành vi mention/quote/markdown giữ nguyên).

## Đã làm

### 1. `boom-desktop/src/components/GroupMessageParts.tsx` — component mới `GroupMessageStreamExtras` (§2.2)

- Export memo `GroupMessageStreamExtras({ message })`, đặt ngay sau `GroupMessageBody` cùng vùng, kèm comment lý do memo như tiền lệ `GroupMessageBody`/`RichText`.
- Render các block đã persist **trên** body (render slice mount trước `GroupMessageBody`), thứ tự **plan → thought → narration** khớp bubble stream (`GroupChatView` L892–907), tái dùng nguyên class `gc-stream-plan` / `gc-stream-plan-step is-{status}` / `gc-stream-thought` / `gc-stream-narration` — không dựng hệ class mới, không dùng `PlanCard` (theo khuyến nghị §2.2).
- Trả `null` khi message không có field nào (message cũ render y như hiện tại).
- Glyph step: tách hàm thuần export `planStepGlyph(status)` — `done "✓"` / `in_progress "▸"` / `pending "·"` theo đúng phép map của bubble stream, **bổ sung `blocked → "⊘"`** (bubble hiện tại nuốt `blocked` thành `"·"`).
- **Lệch chữ có chủ đích so với §2.2 (điểm integrator cần biết):** §2.2 ghi props `message: GroupMessage`, nhưng tại base `190a48f` type `GroupMessage` chưa có `plan/thought/narration` (lát `streamfe-lib` chưa land) → viết literal sẽ đỏ `tsc` trên branch độc lập. Props chốt là `message: GroupMessage & GroupStreamExtrasFields`, trong đó `GroupStreamExtrasFields` là interface export mới khai báo 3 field optional đúng shape §1.2(a). Mọi field đều optional nên `GroupMessage` thuần assignable được cả trước và sau khi lib land; sau khi lib land, intersection trùng shape parser, **không cần sửa lại file này**, và render slice cứ truyền `message={m}` như thiết kế.

### 2. `boom-desktop/src/styles/grokchat.css` — thought neo đuôi (§5) + plan blocked (§2.2)

- `.gc-stream-thought`: thêm đúng 3 declaration theo tiền lệ `.thoughts-live-thought` trong cùng file — `display: flex; flex-direction: column; justify-content: flex-end;` — giữ nguyên `max-height: 4.5em`, màu, italic. Buffer thought là **đuôi** reasoning (`slice(-1500)` phía producer, không đụng), nay tràn bị cắt ở đầu thay vì ở cuối: luôn thấy reasoning mới nhất, cả ở bubble live lẫn block persist (dùng chung class).
- Thêm `.gc-stream-plan-step.is-blocked { opacity: .75 }` ngay sau rule `.is-in_progress` (trước đó chỉ có `.is-done`/`.is-in_progress`).
- Đã kiểm tra `RichText`/`GroupMessageBody` theo brief gốc: **không có chỗ nào cắt thought** — thought không đi qua hai component này (render thẳng `{b.thought}` trong bubble), nên fix nằm hoàn toàn ở CSS như đính chính chốt.

### 3. `boom-desktop/src/styles/teamchat.css` — badge synthesis (§2.3) + hàng system (§3.2)

- `.group-synthesis-badge`: thêm ngay sau `.group-chief-badge`, copy nguyên cấu trúc pill (surface-2/muted, uppercase 9.5px) — không màu mới. Phần gắn badge vào `.tc-msg-head` + key i18n `group.synthesis` thuộc lát render.
- `.tc-msg--system`: hàng thông báo hệ thống căn giữa + muted 12.5px; có cả rule descendant `.tc-msg--system .tc-msg-body` và rule trên chính phần tử mang modifier (phủ cả hai cách render slice gắn class — lên row `.tc-msg` hoặc lên body). Phần phân loại `isSystem` + bỏ avatar/toolbar thuộc lát render.

### 4. Huỷ theo đính chính: marker `[dm:<id>]`

- **Không làm gì** với `tokenizeMentions`/`RichText`: theo §3.1 bản chốt, đường `[dm:]` đã nguyên vẹn end-to-end (backend persist với `bot_id: "__dm__"` → `DmHandoffCard`), phân loại chỉ dựa trên `bot_id`, quét text là đường vòng sai. Triệu chứng bong bóng "System" giả thuộc artefact SSE `phase: "handoff"` — cách sửa là nhánh `isSystem` ở lát render + class `.tc-msg--system` ở mục 3.

### 5. Test — `boom-desktop/src/components/GroupMessageParts.test.ts`

- Thêm `describe("planStepGlyph")` 4 test: `done → ✓`, `in_progress → ▸`, `blocked → ⊘`, `pending → ·`.
- Vitest chạy `environment: "node"` (không có DOM/testing-library trong repo) nên component render không unit-test được ở đây — hành vi mới test được ở tầng thuần là `planStepGlyph`; markup của `GroupMessageStreamExtras` chờ verify ở vòng tích hợp (render slice mount + chụp màn hình), cùng mức verify đã ghi cho các branch đợt 1.

## Kiểm chứng (số thật, chạy trong worktree này)

- `npx tsc --noEmit` → **sạch, exit 0**.
- `npm test` (vitest run) → **85/85 pass, 0 fail** — 3 file: `lib/botGroups.test.ts` 40, `components/GroupMessageParts.test.ts` 30 (26 cũ giữ nguyên + 4 mới), `lib/slashCommands.test.ts` 15.
- `node_modules`: symlink từ checkout chính (worktree không có sẵn).
- Chưa verify runtime/pixel: component chưa được mount (render slice chưa land) — đúng thứ tự an toàn §6 (lib → parts → render).

## Còn chờ lát khác (không thuộc branch này)

- `streamfe-lib`: field `plan/thought/narration/synthesis` trên `GroupMessage` + parser — land xong thì props của `GroupMessageStreamExtras` tự khớp, không cần sửa gì ở đây.
- `streamfe-render`: mount `<GroupMessageStreamExtras/>` trên `GroupMessageBody`, badge synthesis ở `.tc-msg-head`, nhánh `isSystem`, caret `bot_done`, key `group.synthesis` ×8 locale.
