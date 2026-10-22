# REPORT — worker `sidebar-tsx` (cụm 1 Sidebar, fan-out UI group Boom)

- **Branch:** `worker/gui-sidebar-tsx` (worktree `~/workspace/wt-gui-sidebar-tsx`, tạo từ `origin/main` @ `8947859`)
- **File tracked duy nhất đã sửa:** `boom-desktop/src/components/Sidebar.tsx` (+49/−16)
- **Không sửa:** GroupChatView.tsx, styles/teamchat.css, lib/botGroups.ts, locales/*.json, Sidebar.css, BotGroupManager.tsx. Không push, không merge.
- **Dữ liệu:** chỉ dùng dữ liệu thật — `BotGroup.bot_ids` / `BotGroup.chief_bot_id`, `bots` (Bot), `GroupPreview`. Không fake data.

## Thay đổi trong Sidebar.tsx

1. **Member mapping giữ đủ avatar (GroupRow + rail):** tách helper dùng chung `groupMembers(group, bots): BotRef[]` — resolve `group.bot_ids` → bot, map giữ nguyên `avatar_variant` + `avatar_color` (trước đây bị vứt, khiến mọi member rơi về avatar hash theo id), `avatar_emoji` fallback `""`. GroupRow dùng helper này thay mapping cũ.
2. **Chief badge thật:** import `Crown` (lucide); khi `group.chief_bot_id` khớp một bot trong `bots`, render trong name row:
   `<span className="teammate-chief-badge" title={t("group.chiefTitle")}><Crown size={10}/>{chief.name}</span>`.
   Không tìm thấy chief → không render. Không thêm locale key (`group.chiefTitle` đã có sẵn ở cả 8 locale).
3. **aria-label giàu ngữ cảnh cho GroupRow:** `aria-label = "<tên group> — <previewText>"`, cộng ` — <time>` khi có preview/time. Giữ nguyên semantics cũ (`role="option"`, `aria-selected`, `title`, onClick).
4. **Rail thu gọn:** dùng `filteredGroups` thay `groups` (nhất quán với ô search khi quay lại trạng thái expanded→collapsed cùng query); thay icon `Users` generic bằng `<MemberAvatarStack bots={groupMembers(g, bots)} size={36} />` — API hiện tại trên origin/main, mapping member đúng field nhờ helper chung. Giữ nguyên click (`onSelectGroup`), `title`, `aria-label`.
5. **Loading/empty thận trọng:**
   - Bỏ cổng `!loadingGroups && !loadingBots` khỏi việc render `orderedEntries` — entries đã có luôn hiển thị, group không còn biến mất chỉ vì bots đang load (và ngược lại). Drag reorder/search không đổi (`orderedEntries`, `beginDrag`, `dragEnabled` nguyên vẹn).
   - Skeleton group: chỉ khi `loadingGroups && filteredGroups.length === 0`.
   - Skeleton bot: chỉ khi `loadingBots && filtered.length === 0`.
   - Empty state: chỉ khi `!loadingBots && !loadingGroups && orderedEntries.length === 0` — xét cả group + bot trong list hợp nhất (trước đây chỉ xét bots: có group mà chưa có bot vẫn hiện "no teammates").

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **PASS** (exit 0, không output lỗi). node_modules được symlink tạm từ `~/workspace/boom_git/boom-desktop/node_modules` (đã bị gitignore) chỉ để kiểm tra và **đã gỡ symlink trước khi commit** — worktree sạch, chỉ 2 file trong commit.
- `git diff` tự rà: chỉ `Sidebar.tsx` thay đổi đúng phạm vi được giao.

## Rủi ro / patch wiring còn lại cho coordinator

1. **`layout="grid"` (avatar worker):** branch này cố ý KHÔNG dùng prop `layout`/`chiefId` vì `MemberAvatarStack` trên origin/main chỉ nhận `{ bots, size }` — branch tự biên dịch độc lập. Sau khi branch avatar được tích hợp (API có `layout`/`chiefId`), coordinator cần patch wiring: GroupRow → `<MemberAvatarStack bots={members} size={40} layout="grid" chiefId={group.chief_bot_id ?? undefined} />` (và tương tự cho rail, size 36) nếu muốn lưới avatar + đánh dấu chief trong stack.
2. **CSS `.teammate-chief-badge`:** class này thuộc phạm vi worker sidebar-css (Sidebar.css) — file đó không được sửa ở branch này. Trước khi CSS đó land, badge vẫn render (Crown + tên chief) nhưng chưa có style riêng.
3. **`chief_bot_id` bị `parseGroup` làm rơi trên origin/main:** tại base `8947859`, `parseGroup` trong `lib/botGroups.ts` (file cấm sửa ở branch này) không copy `chief_bot_id` vào `BotGroup` trả về, nên dữ liệu group qua `getGroups()` chưa mang chief — badge chỉ hiện khi bản sửa parser (đã có ở commit group-workspace `44c68ae` theo tiến độ chung) được tích hợp. Code Sidebar đọc đúng field interface, không cần sửa thêm.
4. **Rail khi bots chưa load xong:** member chưa resolve được → `MemberAvatarStack` render rỗng (không còn placeholder `Users` như trước) trong lúc bots đang tải; tự hết khi `bots` về. Nếu muốn giữ placeholder trong khoảng này, coordinator cân nhắc fallback ở CSS/rail sau tích hợp.
