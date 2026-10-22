# REPORT — tests-audience (cụm 6, Group UI đợt 2)

- **Vai trò / lát:** worker code `tests-audience` — viết test frontend cho `lib/groupAudience.ts` theo ma trận thiết kế §1 của `worker/w2-tests-design:REPORT-tests-design.md`.
- **Base:** `main @190a48f` — worktree `~/workspace/wt-w2-tests-audience`, branch `worker/w2-tests-audience`. Không push, không merge, không sửa cây main.
- **Deliverable:** file MỚI `boom-desktop/src/lib/groupAudience.test.ts` (39 case). Không sửa `lib/groupAudience.ts`, không đụng `BotGroupManager` default export / `components/GroupManager.tsx`.

## Phạm vi đã làm — đúng 39 case theo thiết kế §1

| Hàm | Số case | ID |
|---|---|---|
| `deriveGroupAudience` | 23 | DA-01…DA-23: empty (2, empty chạy trước fanout/mentions) → fanout (6, gồm nhóm 1 member recipients rỗng, fanout phớt lờ mentions + chief) → fall-through `fromBotId` không phải member (5, gồm `""` như null, mention lạ rơi xuống chief) → mentions (7, gồm thứ tự lần-mention, dedupe/case-insensitive, longest-name DA-17, email không phải mention DA-20, mentions thắng chief) → chief (3, gồm loop null/undefined/`""` trong 1 it, chief stale fallback member đầu) |
| `effectiveChief` | 8 | EC-01…EC-08 (designated giữa/đầu, falsy skip gộp undefined+`""` trong 1 it, stale fallback, members rỗng → null ×2, 1 member fallback chính nó) |
| `audienceHasIgnoredMentions` | 8 | IM-01…IM-08 (IM-01…IM-04 qua `deriveGroupAudience` thật; IM-05…IM-08 bằng audience literal để cô lập cổng `kind`, gồm IM-08 pin hàm tra trên `members` truyền vào lúc gọi) |

Fixtures đúng §1.2: `ala/bot-a`, `bee/bot-b`, `cid/bot-c`, `alaList/bot-al "Ala List"`, `mail/bot-m`, `trio=[ala,bee,cid]`. Assert bằng `toEqual` trên toàn object kết quả; `toBe` ở DA-03/EC-01 để pin identity member object.

## Kiểm chứng (chạy thật trong worktree)

- `node_modules`: symlink từ `~/workspace/boom_git/boom-desktop/node_modules` (worktree không có sẵn).
- `npm test` (vitest run): **4 test files passed, 120 tests passed** = 81 cũ (botGroups 40 + slashCommands 15 + GroupMessageParts 26) + **39 mới (groupAudience 39/39)**. Duration 25.32s.
- `npx tsc --noEmit`: sạch (exit 0).

## Phát hiện

- **Không có case nào fail vì bug thật của lib.** Cả 39 case pass ngay lần chạy đầu; mọi expected trong ma trận thiết kế khớp hành vi thật của `groupAudience.ts` @190a48f (thứ tự nhánh empty → fanout → fall-through non-member → mentions → chief, dedupe/thứ tự/longest-name của `findMentions` ở tầng audience). Không sửa lib, không sửa expected.
