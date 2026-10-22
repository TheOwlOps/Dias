# REPORT — worker/gui-composer-slash (cụm 6, Composer group)

- **Branch:** `worker/gui-composer-slash`
- **Base:** `origin/main` @ `44c68ae` (worktree `~/workspace/wt-gui-composer-slash`, tạo mới từ `~/workspace/boom_git`)
- **File tracked duy nhất đã sửa:** `boom-desktop/src/lib/slashCommands.ts`
- **File thêm:** báo cáo này (`REPORT-composer-slash.md`, gốc worktree)
- **Không sửa:** `GroupChatView.tsx`, `ChatView.tsx`, `teamchat.css`, `lib/botGroups.ts`, `locales/*.json` hay bất kỳ file nào khác. `node_modules` trong worktree là symlink ignored → thư mục của main tree, không commit.

## Vấn đề đã chốt từ code thật (grep + đọc view trước khi sửa)

- `ChatView.tsx` thực thi cả 5 lệnh: `help`/`new`/`clear` client-side, `compact` qua `compactSession(...)`, `resume` qua `listSessions(...)`/`getSessionMessages(...)`.
- `GroupChatView.tsx` chỉ thực thi `help`/`new`/`clear`; lệnh khác rơi vào `slash.unknown`. Nhưng `/help` của group lại map trên toàn bộ `SLASH_COMMANDS` → liệt kê cả `compact`/`resume` mà group không chạy được (**nói dối**).
- Comment đầu file cũ nói `compact`/`resume` "deliberately NOT faked / NOT listed" — sai sự thật: chúng vẫn nằm trong `SLASH_COMMANDS` và đang chạy thật ở chat.

## Thay đổi trong `slashCommands.ts`

### 1. `contexts` trên từng lệnh

Thêm `export type SlashCommandContext = "chat" | "group"` và field bắt buộc
`contexts: Array<SlashCommandContext>` vào `SlashCommandDef`:

| name | contexts |
|---|---|
| `help` | `["chat", "group"]` |
| `new` | `["chat", "group"]` |
| `clear` | `["chat", "group"]` |
| `compact` | `["chat"]` |
| `resume` | `["chat"]` |

Không bịa lệnh mới — vẫn đúng 5 lệnh thật hiện có, đúng thứ tự cũ.

### 2. Comment đầu file

Viết lại cho khớp sự thật: cả 5 lệnh đều thật và đã implemented; `compact`/`resume` thao tác trên session đơn-bot đã persist (qua session API sẵn có) nên chỉ chạy ở chat, group không có session đó nên không được quảng cáo chúng; `SLASH_COMMANDS` là catalogue đầy đủ, view nên dùng `commandsForContext(ctx)` khi render `/help`/autocomplete cho một surface cụ thể.

### 3. API mới — `commandsForContext` + hằng tiện ích

```ts
export type SlashCommandContext = "chat" | "group";
export function commandsForContext(ctx: SlashCommandContext): SlashCommandDef[]
export const CHAT_SLASH_COMMANDS: SlashCommandDef[]   // = commandsForContext("chat"), 5 lệnh
export const GROUP_SLASH_COMMANDS: SlashCommandDef[]  // = commandsForContext("group"), help/new/clear
```

API gọn: `commandsForContext` là hàm chuẩn duy nhất (lọc `SLASH_COMMANDS` theo `contexts`, giữ thứ tự catalogue, **trả array mới mỗi lần gọi**, phần tử là các def dùng chung). Hai hằng là snapshot tiện ích tính một lần lúc load module cho caller không muốn gọi hàm; sửa `SLASH_COMMANDS` về sau không tự cập nhật hai hằng này — caller cần tính tươi thì gọi hàm.

### 4. API mới — `getSlashQuery(value, caret)`

```ts
export function getSlashQuery(value: string, caret: number): { query: string; start: number } | null
```

- Chỉ xét phần **trước caret** (`caret` được clamp vào `[0, value.length]`).
- Chỉ trả kết quả khi ký tự không-phải-khoảng-trắng đầu tiên của phần đó là `/` **và** sau `/` chưa có bất kỳ whitespace nào (`\s`: space/tab/newline…) — tức đang gõ tên lệnh; đã có space nghĩa là đang gõ args → `null`. `/` không ở đầu (sau trimStart) → `null`; input rỗng / caret đứng trước `/` → `null`.
- `start` = index của `/` trong `value` gốc (tính cả leading whitespace), để caller thay `value.slice(start, caret)` khi áp completion.
- **Lựa chọn về case:** `query` giữ **nguyên văn** text sau `/` như người dùng gõ (không lowercase, không trim) — việc khớp không phân biệt hoa/thường là trách nhiệm của `filterSlashCommands`.

Ví dụ đã kiểm chứng (smoke test chạy code thật sau transpile, không phải đọc chay): `("/",1)→{query:"",start:0}`; `("/HE",3)→{query:"HE",start:0}`; `("  /he",5)→{query:"he",start:2}`; `("/help me",5)→{query:"help",start:0}` nhưng caret 8 → `null`; `("hello /he",9)→null`; `("",0)→null`; `("/co\t",4)→null`.

### 5. API mới — `filterSlashCommands(query, ctx)`

```ts
export function filterSlashCommands(query: string, ctx: SlashCommandContext): SlashCommandDef[]
```

- Prefix match theo `name`, **không phân biệt hoa/thường** (query được lowercase ở đây; `name` vốn đã lowercase).
- `query` là mảnh tên lệnh trần như `getSlashQuery` trả về (không kèm `/`, không trim/strip gì thêm).
- Query rỗng → toàn bộ lệnh của `ctx` (hệ quả tự nhiên của `startsWith("")` trên `commandsForContext(ctx)`).
- Đã kiểm chứng: `("c","chat")→[clear,compact]`; `("C","group")→[clear]`; `("co","group")→[]`; `("RE","chat")→[resume]`; `("","group")→[help,new,clear]`.

## Tương thích ngược

- `SLASH_COMMANDS`: giữ nguyên tên export, thứ tự, và `name`/`descKey`/`usageKey` của cả 5 lệnh; chỉ **thêm** field `contexts`.
- `parseSlashCommand(input)` và `isSlashInput(input)`: giữ nguyên chữ ký **và nguyên văn implementation**.
- `ChatView.tsx` / `GroupChatView.tsx` hiện tại (chỉ dùng `SLASH_COMMANDS` + `parseSlashCommand`) vẫn biên dịch và chạy như cũ — `npx tsc --noEmit` toàn project đạt (xem dưới).
- `isSlashInput` — grep toàn `boom-desktop/src`: **0 caller** (chỉ có definition trong chính file này; `ChatView`/`GroupChatView` không dùng). Vẫn **giữ nguyên export** như API thư viện cho autocomplete tương lai, không xoá.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules symlink ignored từ main tree): **exit 0, không có output lỗi nào** (sạch).
- Smoke test logic: transpile riêng `slashCommands.ts` bằng TypeScript compiler của repo rồi chạy 16 ca `getSlashQuery`, 7 ca `filterSlashCommands`, cộng `parseSlashCommand`/`isSlashInput` cũ — kết quả khớp thiết kế ở mục 4–5 ở trên.
- Tự rà diff: `git diff` chỉ chạm `boom-desktop/src/lib/slashCommands.ts` (+111/−8); commit chỉ gồm file đó và báo cáo này.

## Rủi ro / việc còn lại cho khâu tích hợp

- **`/help` trong group vẫn liệt kê cả 5 lệnh cho tới khi view được nối:** worker này bị cấm sửa `GroupChatView.tsx`/`ChatView.tsx`, nên bản sửa ở đây chỉ cung cấp API đúng (`commandsForContext("group")` / `GROUP_SLASH_COMMANDS`). Người tích hợp cần đổi chỗ render help (và autocomplete sau này) của group sang API đó thì lỗi "nói dối" mới hết ở UI thật; hành vi thực thi lệnh của group không đổi (lệnh lạ vẫn `slash.unknown`).
- `contexts` là field **bắt buộc** mới trên `SlashCommandDef`: code nào ngoài repo tự dựng literal `SlashCommandDef` sẽ thiếu field và lỗi type — trong repo không có chỗ nào như vậy (grep: chỉ `slashCommands.ts` dựng def).
- `parseSlashCommand` không đổi: nó vẫn *parse* được `/compact`/`/resume` trong group (parse ≠ thực thi); việc từ chối vẫn thuộc view như hiện tại.
