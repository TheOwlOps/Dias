# REPORT — worker/gui-create-chief (cụm 2: Dialog tạo nhóm Boom)

## Kết quả
- Branch: `worker/gui-create-chief`, tạo từ `origin/main` (`44c68ae`) trong worktree riêng `~/workspace/wt-gui-create-chief`. Không push, không merge, không sửa main tree.
- File tracked duy nhất được tạo: `boom-desktop/src/components/group-create/ChiefPicker.tsx` (kèm report này). Không sửa `BotGroupManager.tsx`, `GroupChatView.tsx`, `teamchat.css`, `lib/botGroups.ts`, `locales/*.json` hay file nào khác (tự rà: `git status` trước commit chỉ có 2 file mới này).

## API props (export `ChiefPicker`, kèm type `ChiefPickerProps`)
```ts
{ members: BotRef[]; value: string | null; onChange: (botId: string) => void; disabled?: boolean }
```
- `BotRef` import type từ `../../lib/botGroups` (không định nghĩa lại).
- Component thuần/controlled: không gọi API, không state chọn riêng, không tự set default/fallback chief — wizard sở hữu invariant chọn chief hợp lệ.

## Hành vi
- Mỗi member một hàng: radio + `BotAvatar` đủ field (`botId=id`, `avatarVariant=avatar_variant`, `color=avatar_color ?? undefined`, `name`, `emoji=avatar_emoji`, `size=28`, `status="idle"`) + tên + `Crown` (lucide, `aria-hidden`) chỉ khi selected.
- Hint tổng phía trên list: icon Crown nhỏ + `t("group.chiefTitle")` (key có sẵn, en: "Chief of Staff — triages user messages"); cùng chuỗi làm `aria-label` cho radiogroup.
- `value` không thuộc `members` (hoặc `null`): không hàng nào checked, không Crown, không crash, không tự chọn thay.
- `members` rỗng: hiện hint + text `t("group.noBotsYet")` (grep xác nhận key có sẵn: `public/locales/en.json` dòng 348, đã dùng ở `BotGroupManager.tsx`; `group.chiefTitle` ở dòng 297), không render radio nào nên không thể gọi `onChange`.
- `disabled`: mọi `<input type="radio">` đều `disabled`, container có `aria-disabled`, hàng mờ + `cursor-not-allowed`, không hover — khoá toàn bộ lựa chọn.
- Style: Tailwind + token vars monochrome (`--border`, `--surface-2`, `--text`, `--muted`); hàng selected dùng `bg-[var(--surface-2)]`, không màu hue nào.

## A11y — chọn input radio thật (cách ít lỗi nhất)
- Wrapper `role="radiogroup"`; mỗi lựa chọn là `<input type="radio">` thật trong `<label>` (click vùng hàng = chọn), chung `name` duy nhất theo instance (`useId`, đã strip `:`).
- Được miễn phí từ native radio: 1 tab stop cho cả group, phím mũi tên di chuyển/đổi chọn, Space chọn, trạng thái `checked` chuẩn cho assistive tech, `disabled` chuẩn. Không dùng button `role="radio"` vì phải tự chế `aria-checked` + roving tabindex, dễ lệch trạng thái.

## Kiểm chứng
- `npx tsc --noEmit` trong `boom-desktop` của worktree: **sạch, exit 0, không output** (chạy thật sau khi viết component). Worktree thiếu `node_modules` nên đã symlink tạm từ main tree (`boom_git/boom-desktop/node_modules`, thư mục ignored — `git check-ignore` xác nhận), đã gỡ symlink trước commit, không commit node_modules.
- Tự rà diff/phạm vi: chỉ 2 file mới (`ChiefPicker.tsx` + report này).

## Dependency / wiring
- Phụ thuộc vào: `react` (`useId`), `lucide-react` (`Crown` — cùng icon GroupChatView dùng cho chief), `../BotAvatar`, `../../lib/language` (`useLanguage`), type `../../lib/botGroups` (`BotRef`).
- Chưa được file nào import — đúng kỷ luật task (chỉ tạo 1 file tracked, không sửa wizard/manager). Đường nối cho bước tích hợp của cụm: wizard tạo nhóm import `{ ChiefPicker }` từ `components/group-create/ChiefPicker.tsx` và truyền `members` = các bot đã chọn, `value`/`onChange` do wizard giữ (wizard quyết định default/invariant, picker không tự quyết).
