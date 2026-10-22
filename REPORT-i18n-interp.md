# REPORT — i18n-interp (cụm 8 cơ chế, Group UI đợt 2, PR-1 của thiết kế docs-design §2.4)

- **Vai:** worker code. **Base:** `main @ 190a48f`. **Branch:** `worker/w2-i18n-interp`
  (worktree `~/workspace/wt-w2-i18n-interp`). Chỉ commit branch mình — không push/merge.
- **Thiết kế nguồn:** `git show worker/w2-docs-design:REPORT-docs-design.md` §2.4
  (đã đọc trước khi code; file thật là `lib/language.tsx`).

## Đã làm (đúng phạm vi: 1 file nguồn + 1 file test)

### `boom-desktop/src/lib/language.tsx`
1. **`t(key, params?)`** — chữ ký context mở rộng thành
   `t: (key: string, params?: TranslateParams) => string`
   (`TranslateParams = Record<string, string | number>`, export mới).
   `params` tuỳ chọn → mọi call-site `t(key)` hiện tại biên dịch nguyên trạng.
   Context mặc định `t: (k) => k` giữ nguyên (TS cho phép hàm ít tham số hơn).
2. **`export function interpolate(template, params?)`** — hàm thuần theo đúng
   thuật toán thiết kế: regex single-pass `/\{([A-Za-z0-9_]+)\}/g` + callback
   `hasOwnProperty` → giá trị vừa chèn không bao giờ bị quét lại (tên bot chứa
   `{count}` không nở lần 2); placeholder thiếu param → **giữ nguyên** trên UI;
   param thừa → bỏ qua; `String(...)` cho param số; không params → trả template
   nguyên vẹn. `t` tra dict rồi gọi `interpolate(kết quả, params)` — key thiếu
   vẫn fallback về chính key như cũ (key dotted không có placeholder nên đi qua
   interpolate nguyên vẹn).
3. Comment đầu hàm ghi quy ước của thiết kế: **một key chỉ dùng MỘT cơ chế**
   tại call-site của nó (`t(key, params)` hoặc `.replace()` tay), không trộn.

### KHÔNG đụng (theo lệnh)
- Không sửa locale JSON nào, không migrate 17 fragment key (PR-2/PR-3 chờ main
  agent quyết), không sửa call-site nào — kể cả 11 call-site `.replace()` tay:
  chúng nhận template nguyên vẹn từ `t(key)` không params nên hành vi không đổi.
- Không đụng `BotGroupManager` default export, không đụng
  `components/GroupManager.tsx`.

## Test — `boom-desktop/src/lib/language.test.ts` (mới, 11 test)

Đặt cạnh các test lib hiện có (`botGroups.test.ts`, `slashCommands.test.ts`),
vitest node env, test hàm thuần `interpolate` đúng như thiết kế §2.4 đề xuất
(provider `t` là wrapper mỏng: tra dict → interpolate). Phủ:

- thay 1 param; nhiều param khác nhau; placeholder lặp → thay mọi vị trí;
- param số (kể cả `0`) không cần `String()` tay ở call-site;
- thiếu param → giữ nguyên `{name}`; param thừa → bỏ qua lặng lẽ;
- **single-pass:** giá trị chèn vào chứa `{count}` trong khi `count` cũng có
  param thật → giá trị giữ nguyên literal, chỉ placeholder gốc được thay;
- không params / `undefined` → nguyên chuỗi (đây là đường giữ tương thích
  ngược cho `.replace()` tay);
- template không placeholder + có params → nguyên vẹn (đường fallback key
  thiếu của `t`);
- brace ngoài mẫu `[A-Za-z0-9_]+` (`{}`, `{na-me}`, `{ name }`) không bị coi
  là placeholder;
- tương thích kiểu: hằng compile-time `tAssignableToLegacy` ép kiểu
  `TFn → (key: string) => string` (tsc fail nếu vỡ — bao cho 6 helper đang
  khai `t: (key) => string` ở Thoughts/ChannelAccordion/ChannelMonitor/
  SettingsModal/UsageCost) + `expectTypeOf` kiểm 2 dạng gọi.
  (Lưu ý: vitest bản trong repo chưa có `toBeAssignableTo` — đã thay bằng
  ép kiểu compile-time ở trên, kiểm bởi `tsc --noEmit`.)

## Kiểm chứng (số thật, chạy trong worktree; node_modules symlink từ cây main)

- `npx tsc --noEmit` → **sạch, 0 lỗi**.
- `npm test` (vitest run, toàn suite) → **4 test files, 92/92 pass**
  (baseline đợt 1 là 81 → +11 test mới của file này; 0 fail).
