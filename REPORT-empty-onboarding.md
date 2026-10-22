# REPORT — worker/gui-empty-onboarding (cụm 7: Empty states + onboarding)

- **Branch:** `worker/gui-empty-onboarding`, worktree riêng `~/workspace/wt-gui-empty-onboarding`, tạo từ `origin/main` = `44c68ae` của `~/workspace/boom_git`. Không sửa main tree, không push/merge.
- **Stacked dependency (đã cherry-pick):** commit `8125a16` của branch `worker/gui-empty-boomi` (BoomiEmptyState: `children` slot + `secondaryActionLabel`/`onSecondaryAction` + role suy từ animation) — vào branch này thành `48ff699`. Commit đó mang theo cả `boom-desktop/src/components/BoomiEmptyState.tsx` và `REPORT-empty-boomi.md` của cụm empty-boomi; component dưới đây dựng trên đúng API đó (`children`, secondary action). Khi tích hợp, main agent cần bảo đảm `48ff699` (hoặc bản gốc `8125a16`) vào trước/nằm dưới commit của cụm này.
- **File tracked duy nhất tạo trong commit của cụm này:** `boom-desktop/src/components/GroupOnboardingEmpty.tsx` (+ REPORT này ở gốc worktree). Không sửa `BoomiEmptyState.tsx`, `GroupChatView.tsx`, `BotGroupManager.tsx`, `teamchat.css`, locales hay file khác. Chưa wire vào call-site nào — bảng wiring ở dưới dành cho main agent.

## Component: `GroupOnboardingEmpty`

Render-only: không fetch, không import API từ `lib/botGroups` (chỉ `import type { BotRef }`), không side effect. Chỉ Tailwind + token vars (`--text`, `--muted`, `--border`, `--surface-2`, `--surface-hover`), không CSS mới.

### Variant / animation / copy / CTA

| Variant | Animation | Title | Description | Primary CTA | Secondary CTA |
|---|---|---|---|---|---|
| `no-groups` | `sleeping` | `group.noBotGroupsYet` | `group.noBotGroupsDesc` | `onCreateGroup` → nhãn `group.newGroup` | `onCreateBot` → nhãn `sidebar.createBot` |
| `no-bots` | `sleeping` | `group.noBotsYet` | — | `onCreateBot` → nhãn `sidebar.createBot` | — |
| `needs-one-more` | `sleeping` | `group.noBotsYet` (xem lưu ý) | — | `onCreateBot` → nhãn `sidebar.createBot` | — |
| `empty-chat` | `waving` | `group.welcomeTo` + `groupName` (không có tên → `group.chat`) | `group.emptyChatDesc` | — (composer là hành động chính) | — |
| `no-members` | `sleeping` | `group.noMembersYet` | — | `onAddBot` → nhãn `group.add` | `onCreateBot` → nhãn `sidebar.createBot` |

- Mỗi variant tối đa **1 primary CTA**; CTA chỉ render khi có callback tương ứng — thiếu callback thì ẩn nút, không bao giờ để nút chết (kể cả `no-bots`/`needs-one-more` thiếu `onCreateBot`).
- CTA phụ đi qua slot secondary của BoomiEmptyState (chỉ render khi đủ cặp label + handler, do Boomi tự guard).
- Lưu ý `needs-one-more`: chưa có key riêng, spec chốt dùng chung `group.noBotsYet`; độ chính xác ("đã có 1 bot, cần thêm 1") do dòng tiến độ `needBotsNote` của caller gánh — xem mục i18n cần thêm ở dưới.

### Children (slot của BoomiEmptyState, render theo thứ tự, chỉ khi có dữ kiện thật)

1. **Avatar stack + chief:** khi `members` có phần tử thật — `MemberAvatarStack` (import từ `./BotGroupManager`), bọc `aria-label` = `group.teamWorkspace` / `group.members`; khi `chiefBotId` khớp một member thật thì thêm dòng Crown + tên chief + nhãn `group.chief`, `title` = `group.chiefTitle`. Không có member/chief thật → không render gì.
2. **Lưới steps:** chỉ khi `props.steps` có dữ liệu. Icon Lucide monochrome theo vị trí: `[Send, Crown, CheckCircle2, ListChecks, AtSign]` (xoay vòng nếu nhiều hơn 5 bước), mỗi bước là thẻ `border`/`--surface-2` gồm title + desc do caller truyền.
3. **Chips mẫu:** chỉ khi `variant === "empty-chat"` **và** có đủ `onSamplePrompt` + `samples`. Bấm chip chỉ gọi `onSamplePrompt(text)` để caller điền composer — **tuyệt đối không auto-send, không tạo dữ liệu giả**. `samplesNote` hiển thị phía trên chips khi caller truyền (chỉ trong block này, tránh note mồ côi ở variant khác).
4. **Dòng tiến độ bot:** chỉ cho `no-bots`/`needs-one-more` khi caller truyền `needBotsNote`. **Lựa chọn placeholder đã chốt:** nếu note chứa `{count}`, component thay mọi `{count}` bằng `botCount` (caller tự viết phần `/2` nếu muốn); nếu note **không** chứa placeholder, component render `` `${needBotsNote} ${botCount}/2` ``. Caller chọn 1 trong 2 cách, không trộn.

Không block nào có dữ kiện → `children` truyền xuống Boomi là `undefined`, không để lại wrapper rỗng.

### I18N — dependency cứng, xử lý theo giải pháp đã chốt

Key `group.onboard.*` **chưa tồn tại** (đã grep `en.json`: 0 key chứa `onboard`) và cụm này không được sửa locales, không hardcode chuỗi UI mới, không để raw key lộ. Vì vậy:

- Mọi copy mới (steps, samples + `samplesNote`, lý do thiếu bot `needBotsNote`) **nhận qua props** từ caller.
- Component chỉ tự dịch bằng key **đã grep-xác nhận tồn tại trong `boom-desktop/public/locales/en.json` của worktree** (giá trị EN đi kèm để đối chiếu):

| Key | EN |
|---|---|
| `group.noBotGroupsYet` | "No bot groups yet" |
| `group.noBotGroupsDesc` | "Group bots together and message the whole crew at once — every member replies in its own voice." |
| `group.emptyChatDesc` | "No messages yet — say hello and every member will reply in its own voice." |
| `group.chiefTitle` | "Chief of Staff — triages user messages" |
| `group.teamWorkspace` | "AI team workspace" |
| `group.newGroup` | "New Group" |
| `group.noBotsYet` | "No bots exist yet — create bots first, then group them." |
| `group.chief` | "chief" |
| `group.members` | "Members" |
| `group.welcomeTo` | "Welcome to" |
| `group.chat` | "Group chat" |
| `group.add` | "Add" |
| `group.noMembersYet` | "No members yet — add a bot below." |
| `sidebar.createBot` | "Create bot" |

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules là symlink sang main tree, `git check-ignore` xác nhận ignored, không commit): **sạch, exit 0, không output lỗi**. (Lần chạy đầu fail 1 lỗi thật: `String.replaceAll` vượt lib target của project — đã đổi sang `replace(/\{count\}/g, …)` và chạy lại sạch; ghi lại để main agent khỏi lặp lại khi wire.)
- Tự rà: `grep` các `t("…")` trong file khớp đúng 14 key ở bảng trên; không có chuỗi UI hardcode nào ngoài các giá trị props; `git status` trước commit chỉ có file component mới (+ REPORT khi commit).

## Wiring cho main agent (chưa làm ở cụm này)

| Call-site | Thay/bọc bằng | Props gợi ý |
|---|---|---|
| `GroupChatView.tsx` — empty state hiện tại (`BoomiEmptyState` waving, ~dòng 702) | `GroupOnboardingEmpty` variant `empty-chat` | `groupName={group?.name}`, `members={members}`, `chiefBotId={group?.chief_bot_id}`, `botCount={bots.length}`, `samples={[t("group.ph1"), …, t("group.ph4")]}` (key placeholder đã có) hoặc bộ samples onboarding riêng, `onSamplePrompt={(text) => setInput(text)}` (điền draft composer, **không** gọi send), `samplesNote` + `steps` từ key `group.onboard.*` khi đã thêm |
| `BotGroupManager.tsx` — `GroupListView`, nhánh `groups.length === 0` (`BoomiEmptyState` sleeping) | `GroupOnboardingEmpty` variant `no-groups` | `botCount={bots.length}`, `onCreateGroup={onNew}`, `onCreateBot` = mở luồng tạo bot của Sidebar/`CreateBotDialog` nếu caller muốn CTA phụ; `steps` từ `group.onboard.step*` khi đã thêm |
| `BotGroupManager.tsx` — `NewGroupModal`, vùng báo `group.noBotsYet` (~dòng 163) | `GroupOnboardingEmpty` variant theo số bot | `variant={botCount === 0 ? "no-bots" : "needs-one-more"}` (needs-one-more khi `botCount === 1`), `botCount`, `onCreateBot` = luồng tạo bot, `needBotsNote` từ `group.onboard.needBots` khi đã thêm (dạng có `{count}` hoặc không — xem lựa chọn placeholder ở trên) |
| Nhóm tồn tại nhưng 0 member (chi tiết nhóm / inspector `group.noMembersYet` ở `GroupChatView`) | `GroupOnboardingEmpty` variant `no-members` | `groupName`, `botCount`, `onAddBot` = mở selector add-bot hiện có của inspector, `onCreateBot` phụ khi không còn bot nào để thêm |

## Key i18n cần thêm sau (× 8 locale, parity như các đợt trước)

- `group.onboard.step1Title` / `group.onboard.step1Desc` — bước 1 (gửi một nhiệm vụ cho cả nhóm)
- `group.onboard.step2Title` / `group.onboard.step2Desc` — bước 2 (chief điều phối / @mention một bot)
- `group.onboard.step3Title` / `group.onboard.step3Desc` — bước 3 (nhận tổng hợp từ nhóm)
- `group.onboard.samplesNote` — chú thích phía trên chips mẫu ở `empty-chat`
- `group.onboard.needBots` — lý do thiếu bot cho `no-bots`/`needs-one-more`, nên chứa `{count}` (vd "Groups need at least 2 bots — you have {count}/2")
- `group.onboard.needsOneMoreTitle` (tuỳ chọn) — title riêng cho `needs-one-more` để bỏ việc dùng chung `group.noBotsYet`
- Mẫu prompt onboarding riêng (tuỳ chọn): `group.onboard.sample1`…`sample3` nếu không muốn dùng lại `group.ph1`–`ph4`

## Rủi ro / lưu ý

- **Chưa wire** nên chưa có kiểm chứng thị giác/live; component chỉ được bảo chứng bằng tsc + rà key. Main agent wire xong nên chụp màn hình từng variant như các cụm GUI khác.
- `MemberAvatarStack` import từ `BotGroupManager.tsx` kéo theo module đó (vốn đã được `GroupChatView` import sẵn — không thêm chu trình import mới: `BotGroupManager` không import file này).
- Title `needs-one-more` dùng chung `group.noBotsYet` là thoả hiệp bắt buộc vì dependency i18n cứng; hết thoả hiệp khi `group.onboard.needsOneMoreTitle` được thêm.
- Prop `botCount` là bắt buộc theo spec dù `empty-chat`/`no-groups`/`no-members` không hiển thị nó — caller luôn phải truyền số bot thật, tránh truyền hằng số giả.
