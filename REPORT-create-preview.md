# REPORT — worker/gui-create-preview (cụm 2: Dialog tạo nhóm Boom)

## Đã làm

- Tạo file tracked duy nhất:
  `boom-desktop/src/components/group-create/GroupCreatePreview.tsx`
  (+ REPORT này ở gốc worktree, theo đúng kỷ luật giao việc).
- Không sửa bất kỳ file nào khác: `BotGroupManager.tsx`, `GroupChatView.tsx`,
  `teamchat.css`, `lib/botGroups.ts`, `locales/*.json` đều nguyên vẹn
  (xác nhận bằng `git status` trước commit: chỉ 2 file mới).

## Component

- Export `GroupCreatePreview` + `GroupCreatePreviewProps`:
  `{ name: string; members: BotRef[]; chiefId: string | null; onEdit?: (target: "members" | "name" | "chief") => void }`.
- Thuần trình bày: không state, không fetch, không useEffect, không API call.
  Chỉ dùng `useLanguage()` để lấy chuỗi i18n (đúng pattern của mọi
  component nhóm hiện có).
- Hiển thị đúng dữ liệu thật từ props, không bịa field:
  - Tên: `name.trim()`; rỗng → trạng thái muted/italic dùng nhãn sẵn có
    `group.groupName` làm placeholder text (không bịa tên).
  - Roster: giữ NGUYÊN thứ tự `members` gốc (không sort — thứ tự `bot_ids`
    có ý nghĩa). Avatar từng member bằng `BotAvatar` trực tiếp (truyền đủ
    `botId` / `avatarVariant` / `color` / `name` / `emoji` từ `BotRef`),
    KHÔNG import `MemberAvatarStack` từ `BotGroupManager` (tránh circular).
  - Chief: hàng chief nhấn mạnh bằng `border-accent/50` + `bg-surface-2`,
    badge `Crown` + `t("group.chief")` (title = `group.chiefTitle`).
  - Footer: tổng số member (`group.member`/`group.members` theo số ít/nhiều,
    cùng pattern GroupChatView đang dùng) + tên chief khi `chiefId` khớp
    một member thật; `chiefId` không khớp member nào → không hiển thị chief.
  - Members rỗng → `group.noMembersYet` (key sẵn có).
- Chỉ Tailwind + token monochrome sẵn có của theme (`bg-surface`,
  `bg-surface-2`, `border-border`, `text-text`, `text-muted`,
  `border-accent/50`, `rounded-card`, `rounded-control`, `rounded-pill`).
  Không tạo file CSS mới.

## i18n — quyết định về nút Edit (báo rõ theo yêu cầu)

- Đã grep `public/locales/en.json`: key **`group.edit` KHÔNG tồn tại**
  (cũng không có component nào dùng `group.edit`).
- Nút Edit dùng key thật sẵn có **`common.edit`** ("Edit") — cùng pattern
  `McpManager.tsx` đang dùng cho nút sửa (Pencil icon + `t("common.edit")`).
  Không có chuỗi text nào bị bịa; `common.edit` và mọi key đã dùng
  (`group.groupName`, `group.members`, `group.member`, `group.chief`,
  `group.chiefTitle`, `group.noMembersYet`) đều xác nhận có đủ ở cả 8 locale
  (en/vi/zh/ja/ko/es/fr/de).
- Nút Edit chỉ render khi wizard truyền `onEdit`; có 3 nút theo đúng 3
  target: cạnh tên (`"name"`), ở header roster (`"members"`), ở footer
  (`"chief"`).

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **exit 0, không lỗi**
  (chạy 2 lần; lần đầu qua pipe nên chạy lại trực tiếp để lấy exit code thật).
  Worktree không có `node_modules` nên đã symlink ignored từ
  `~/workspace/boom_git/boom-desktop/node_modules` chỉ để kiểm tra —
  `git check-ignore` xác nhận bị ignore, không commit symlink/file lạ.
- `git status` trước commit: chỉ
  `boom-desktop/src/components/group-create/GroupCreatePreview.tsx` +
  `REPORT-create-preview.md`.

## Dependency wiring (cho bước tích hợp sau)

- Wizard tạo nhóm import:
  `import { GroupCreatePreview } from "../group-create/GroupCreatePreview";`
  (đường dẫn tương đối chỉnh theo vị trí file wizard) và truyền draft thật:
  `name` (string đang nhập), `members: BotRef[]` theo thứ tự chọn,
  `chiefId: string | null`, `onEdit` để nhảy về bước tương ứng.
- Component không phụ thuộc BotGroupManager/GroupChatView/teamchat.css;
  chỉ phụ thuộc `BotAvatar`, `lib/botGroups` (type `BotRef`),
  `lib/language` (`useLanguage`), `lucide-react` (`Crown`, `Pencil`).
