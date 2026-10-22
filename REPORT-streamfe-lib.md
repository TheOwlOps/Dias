# REPORT — streamfe-lib (cụm 2, Group UI đợt 2): field persist trên lib/botGroups.ts

- **Vai trò:** worker code `streamfe-lib`. **Base:** `main @ 190a48f`, branch `worker/w2-streamfe-lib`, worktree `~/workspace/wt-w2-streamfe-lib`. Không push/merge.
- **Thiết kế bám theo:** `REPORT-streamfe-design.md` §1 + §6 (lát S-L) bản chốt commit `06646a5` (branch `worker/w2-streamfe-design`), kèm đính chính của coordinator; contract JSON bám `REPORT-persist-design.md` §1: 5 field phẳng optional trên group message — `plan` / `thought` / `narration` / `synthesis` / `dm_id`, vắng mặt khi rỗng.
- **Chỉ sửa 2 file:** `boom-desktop/src/lib/botGroups.ts` + `boom-desktop/src/lib/botGroups.test.ts`. Không đụng `GroupChatView` / `GroupMessageParts` (lát khác), không đụng `BotGroupManager` default export / `components/GroupManager.tsx`.

## 1. Đã làm

### `lib/botGroups.ts`
- `import type { PlanStep } from "./types"` (union status `pending | in_progress | blocked | done` ở `lib/types.ts:181-184`, đã gồm `blocked`; `types.ts` không import ngược `botGroups` → không vòng lặp).
- `GroupMessage`: thêm 5 field optional — `plan?: PlanStep[]`, `thought?: string`, `narration?: string`, `synthesis?: boolean`, `dm_id?: string`.
- `GroupReply` (theo bản chốt §1.2d): thêm 4 field cùng shape — `plan?/thought?/narration?/synthesis?` (không có `dm_id`, đúng thiết kế).
- Helper lenient mới, đặt cạnh `stringList`/`optString`:
  - `optNonEmptyString(v)`: chỉ giữ string khác rỗng, còn lại `undefined` (không dùng `optString` vì nó trả `""`).
  - `parsePlanSteps(v)`: không phải mảng → `undefined`; entry không phải record có `text` string → loại; `status` ngoài union → ép `"pending"` (không vứt step); mảng sau lọc rỗng → `undefined`.
- `parseGroupMessage`: **export** (để test trực tiếp; chỉ thêm export, không đổi chữ ký) + map đủ 5 field bằng 2 helper trên; `synthesis` chỉ nhận đúng `true` (`=== true ? true : undefined`).
- `parseGroupReply`: map thêm 4 field bằng đúng 2 helper đó.
- `GroupMessageResult`: thêm `delegated?: boolean` (field backend đã gửi sẵn, frontend trước đây bỏ rơi).
- `parseGroupMessageResult`: đọc `delegated`; khi dựng `chief` thì gắn `synthesis` từ `delegated` — lát render chỉ đọc `result.chief.synthesis`, không cần biết `delegated`. Hàm này cũng được **export** (cùng lý do như `parseGroupMessage`: test trực tiếp được; thay đổi cộng thêm, an toàn).

### Chi tiết lệch nhỏ so với pseudocode §1.2(d) — có chủ đích
- Thiết kế viết `delegated: body.delegated === true` (boolean), nhưng chính test chốt ở §1.2(e) yêu cầu *thiếu `delegated` → `result.delegated === undefined`*. Code dùng mẫu ternary giống `synthesis` (`=== true ? true : undefined`) để thỏa cả hai: khi `true` thì `result.delegated === true`, khi thiếu/sai kiểu thì `undefined`.

### `lib/botGroups.test.ts` (+23 test, tổng file 64)
- `parseGroupMessage` — meta đầy đủ (5 field, plan gồm cả step `blocked`); meta từng phần (chỉ `thought`, chỉ `dm_id` trên message `__dm__`, chỉ `plan`); meta sai kiểu → mọi field `undefined`, không throw; `thought/narration/dm_id` rỗng/null/số/object → `undefined`; `synthesis` chỉ literal `true` mới giữ (`false`/`1`/`"true"` → `undefined`); plan không phải mảng/mảng rỗng/toàn entry hỏng → `undefined`, entry hỏng bị loại, status lạ/thiếu → `"pending"`; 1 field hỏng không kéo các field đúng sập theo; message không có field mới → bằng đúng shape cũ (tương thích ngược).
- `parseGroupMessageResult` — `delegated: true` → `result.delegated === true` và `result.chief.synthesis === true`; thiếu/`false`/sai kiểu → cả hai `undefined`; `delegated` vẫn báo khi không có chief reply; reply mang đủ 4 stream field khi hợp lệ và rớt sạch khi sai kiểu.

## 2. Kiểm chứng (chạy thật trong worktree)

- `npx tsc --noEmit` (boom-desktop, `node_modules` symlink từ cây chính): **sạch, exit 0**.
- `npm test` (vitest run): **3 test files passed, 105/105 tests passed** — trong đó `src/lib/botGroups.test.ts` **64 tests** (41 cũ + 23 mới), `GroupMessageParts.test.ts` 26, `slashCommands.test.ts` 15 giữ nguyên xanh.

## 3. Không làm (đúng phạm vi lát)

- Không đổi `GroupStreamStatus`, không kéo field mới vào `getGroupPreview` (theo §1.3 của thiết kế).
- Render block persist + badge synthesis trong `GroupChatView.tsx`/`GroupMessageParts.tsx` thuộc lát `streamfe-parts`/`streamfe-render`; lát này chỉ cung cấp shape + parser cho chúng.
