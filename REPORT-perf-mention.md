# REPORT — perf-mention (cụm 12: Hiệu năng render)

- **Worktree:** `~/workspace/wt-gui-perf-mention`
- **Branch:** `worker/gui-perf-mention` (tạo từ `origin/main` = `44c68ae`)
- **Phạm vi:** CHỈ 1 file source sửa: `boom-desktop/src/components/GroupMessageParts.tsx`
  + report này. Không sửa file cấm (`GroupChatView.tsx`, `teamchat.css`,
  `botGroups.ts`, `public/locales/*.json` đều nguyên vẹn), không push, không merge.
- **Không benchmark bịa:** đây là tối ưu tĩnh — không số liệu timing nào được
  tuyên bố; phần kiểm chứng dưới đây là kiểm chứng *tương đương hành vi*, không
  phải đo tốc độ.

## Lát 1 — Cache mention pattern theo `members` (WeakMap cấp module)

Hiện trạng trên `origin/main` (đúng như audit mô tả): mỗi lần gọi
`tokenizeMentions(text, members)` lại (a) sort copy của `members`, escape từng
tên, join thành alternation và `new RegExp(...)`, và (b) dựng lại
`Map<lowercaseName, BotRef>`. `RichText` gọi `tokenizeMentions` cho **từng dòng
của từng tin nhắn**, nên một lần render list = hàng trăm lần dựng lại cùng một
pattern/map, lặp lại ở mỗi keystroke / stream frame.

Đã làm:

- Thêm `mentionPattern(members)` + `mentionPatternCache: WeakMap<BotRef[], MentionPattern | null>`
  (không export). Entry gồm `source` (chuỗi regex) và `byName` (Map) — cả hai
  dựng **đúng công thức cũ**:
  - sort bản copy theo `name.length` giảm dần (sort ổn định, thứ tự gốc giữ
    nguyên khi bằng độ dài), `escapeRegExp` từng tên, join `"|"`;
  - `byName` dựng từ `members` **theo thứ tự gốc** (không phải bản sorted):
    trùng tên sau khi lowercase → phần tử **cuối** trong mảng thắng, y hệt
    `new Map(members.map(...))` cũ;
  - rỗng/`alt` rỗng (vd member duy nhất có tên `""`) → `null`, y hệt cũ.
- `tokenizeMentions` lấy pattern từ cache, phần thân còn lại (vòng `matchAll`,
  tách prefix thành token text riêng, canonical `@${member.name}`, **không
  dedupe, không đổi thứ tự token**) giữ nguyên từng dòng.
- `mentionRegex(members)` giữ nguyên chữ ký + hành vi, nay là wrapper mỏng
  trên cùng cache.

**Quyết định quan trọng — cache pattern, KHÔNG cache instance `RegExp`:**
mỗi lần gọi vẫn `new RegExp(pattern.source, "giu")` mới. Regex global mang
`lastIndex` khả biến và caller dùng cả `matchAll` lẫn `exec` (xem điểm xung
đột với composer-mention bên dưới); share một instance sẽ cho `lastIndex` rò
giữa các lần gọi chồng nhau. Phần đắt (sort/escape/join/Map) là phần cache lưu;
`new RegExp` từ source có sẵn là phần rẻ.

**Vì sao key theo reference mảng là đúng ở đây:** `GroupChatView` (đọc, không
sửa) dựng `members` bằng `useMemo(..., [group, botById])` — một mảng duy nhất
cho cả list, ổn định qua mọi re-render cho tới khi roster thật sự đổi; mảng mới
thì cache-miss và dựng entry mới, entry cũ được GC cùng mảng (WeakMap). Giả
định đi kèm (đã ghi trong comment code): caller coi mảng là immutable — đúng
giả định `useMemo`/`React.memo` vốn đã dựa vào; nếu ai mutate mảng tại chỗ,
pattern cũ sẽ được dùng tiếp, hệt như mutate một memo prop.

## Lát 2 — `React.memo` cho `RichText` và `GroupMessageBody`

- Cả hai đều chuyển `export function X(...)` → `export const X = memo(function X(...) {...})`,
  **props giữ nguyên từng chữ** (`RichText: {text, members}`;
  `GroupMessageBody: {text, members, markdown?}`), thân JSX giữ nguyên.
- Áp dụng được vì cấu trúc thật cho phép: hai component **không dùng hook,
  không dùng context**; `GroupMessageBody` chỉ thêm `ReactMarkdown`
  (`mdComponents` là hằng cấp module) và `PageLinkCards` (hàm thuần theo
  `text`, trong file `PageCard.tsx` — không sửa).
- Hiệu lực kỳ vọng (tĩnh, không đo): caller duy nhất là `GroupChatView` gọi
  `<GroupMessageBody text={m.text} members={members} markdown={!isYou} />` —
  với tin đã hoàn tất, cả 3 prop đều ổn định nên memo bỏ qua việc tách block,
  tokenize từng dòng và (với bot reply) parse markdown của tin đó khi list
  re-render vì tin khác đang stream hoặc vì gõ composer. Tin đang stream có
  `text` đổi thì vẫn re-render như cũ. `RichText` memo ở tầng dưới giúp các
  dòng không đổi của chính tin đang stream cũng bỏ qua tokenize lại.

## Không làm (theo đúng phạm vi chốt)

- Không virtualization cho list tin nhắn; không dedupe/không đổi thứ tự token.
- Không viết lại `MentionDropdown`, không thêm helper mention mới, không đổi
  chữ ký/hành vi export nào hiện hữu (`getMentionQuery`, `tokenizeMentions`,
  `RichText`, `GroupMessageBody`, `MentionDropdown`, `QUICK_EMOJIS`).
- Ghi chú tên gọi: task nhắc `parseGroupMentions` — trên `origin/main` file này
  **không có** export đó; hàm tách mention thật là `tokenizeMentions` (và
  `findMentions` nằm ở `botGroups.ts`). Lát này làm trên `tokenizeMentions`.
- Quan sát ngoài phạm vi (không sửa): `findMentions` trong `botGroups.ts`
  (file cấm sửa) cũng dựng regex/sort mỗi lần gọi — hạng mục riêng nếu muốn.

## Kiểm chứng — kết quả thật

### `npx tsc --noEmit` (trong `boom-desktop/` của worktree, node_modules symlink từ main tree, đã gỡ symlink trước commit)

- **PASS — exit 0, không output lỗi.** TypeScript 5.9.3, node v24.20.0.

### Tương đương hành vi (harness tạm, đã xoá trước commit — không nằm trong diff)

Harness esbuild bundle cả bản cũ (`git show origin/main:...GroupMessageParts.tsx`)
và bản mới, so sánh trực tiếp:

- `tokenizeMentions`: **195 case, 0 mismatch** — 8 bộ members (rỗng; 1 member;
  `Ala`/`Ala List`/`Bo` longest-first; `A+B`/`a+b` trùng lowercase khác id;
  `Ala`/`ALA` trùng case-insensitive; member tên `""`; tên unicode/dấu câu
  `Việt Bot`/`X.Y`/`Bo (Test)`; ba member trùng tên `Bo`/`Bo`/`bo`) × 24 text
  (gồm `"@ala"` → canonical `"@Ala"`, `"@Ala @Ala"` không dedupe, email
  `bob@mail.com`, biên ngoặc/khoảng trắng/dấu câu, `@` trần, tên lạ), mỗi case
  chạy **2 vòng liên tiếp + xen kẽ 2 mảng members khác nhau** để bắt lỗi cache
  hit và rò `lastIndex` — đều khớp bản cũ, và kết quả vòng 2 = vòng 1.
- Render: `renderToString` của `RichText`/`GroupMessageBody` bản cũ vs mới —
  **18 case, 0 mismatch** (quote block, đa dòng, markdown bật/tắt, text rỗng).
- Xác nhận `RichText.$$typeof` và `GroupMessageBody.$$typeof` đều là
  `Symbol(react.memo)`.

## Điểm có thể xung đột khi merge (với 2 branch sửa cùng file)

1. **Dòng import (đầu file):** lát này chỉ thêm `memo` vào
   `import { memo, useEffect, useRef } from "react"`. Cả a11y-mention lẫn
   composer-mention đều không đụng dòng này → kỳ vọng merge sạch.
2. **Vùng cache/`mentionRegex`/`tokenizeMentions` (nửa trên file):**
   a11y-mention không đụng vùng này; composer-mention cũng **không sửa** các
   hàm này mà chỉ *gọi* `mentionRegex([member])` trong helper mới
   `removeMentionOccurrence` → không xung đột văn bản. Xung đột *ngữ nghĩa*
   cần biết: helper đó truyền **mảng literal mới mỗi lần gọi** nên WeakMap
   luôn miss — chi phí bằng đúng trước đây (không hồi quy, chỉ không được lợi
   cache). Và nó dựa vào `mentionRegex` trả **RegExp mới mỗi lần** để
   `re.exec(...)` an toàn với `lastIndex` — lát này giữ đúng tính chất đó có
   chủ đích (xem Lát 1); nếu khi tích hợp ai đổi cache sang share instance
   RegExp thì helper của composer-mention sẽ gãy ngầm.
3. **Vùng `RichText`/`GroupMessageBody`:** lát này đổi dòng khai báo
   (function → `memo(function ...)`) và dấu đóng của `GroupMessageBody`
   (`}` → `});`). composer-mention chèn section helper mới **ngay sau**
   `GroupMessageBody` — ngữ cảnh quanh dấu đóng đó có thể xung đột văn bản
   khi merge 3 chiều. Cách giải quyết: giữ wrapper memo (kết thúc `});`) rồi
   đặt section helper của composer-mention sau nó; hai thay đổi không chồng
   lấp về hành vi. a11y-mention không đụng vùng này.
4. **`MentionDropdown` (nửa dưới file):** lát này **không sửa một dòng nào**
   trong `MentionDropdown`/`MentionDropdownProps` — toàn bộ thay đổi của
   a11y-mention (ids, `tabIndex={-1}`, clamp index…) nằm ở vùng này nên kỳ
   vọng merge sạch với lát này.
5. **Branch test (tests-mention):** import `tokenizeMentions`/`getMentionQuery`
   — chữ ký và hành vi giữ nguyên (đã đối chiếu 195 case ở trên, gồm các pin
   của branch đó: canonical `"@Ala"`, không dedupe, prefix là token riêng,
   longest-first, escape tên). Lưu ý duy nhất: `RichText`/`GroupMessageBody`
   nay là `MemoExoticComponent` — render qua JSX/`createElement` không đổi,
   nhưng assertion kiểu `Component.name`/gọi-thẳng-như-hàm (nếu sau này có)
   sẽ thấy wrapper memo.
