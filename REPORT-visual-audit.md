# REPORT — worker/gui-visual-audit (cụm 14: Visual QA + tài liệu)

- **Branch:** `worker/gui-visual-audit` (từ `origin/main` @ `44c68ae`), worktree `~/workspace/wt-gui-visual-audit`. Không push, không merge.
- **File tạo mới (duy nhất theo kỷ luật):** `docs/group-ui-gap-audit.md` (331 dòng) + file REPORT này ở gốc worktree.
- **Không sửa code.** Các file cấm (GroupChatView.tsx, teamchat.css, botGroups.ts, locales/*.json) chỉ đọc.
- **tsc: n/a (docs-only).**

## Nội dung audit (tĩnh, đọc code — không verdict pixel)

Báo cáo đối chiếu 3 surface group: (a) GroupChatView + teamchat.css, (b) BotGroupManager (GroupListView/GroupDetailView), (c) GroupManager trong SettingsModal. 16 gap: P0×3, P1×6, P2×7, mỗi gap có surface + bằng chứng file:line (đã đối chiếu lại line sau khi viết) + hướng xử lý đề xuất. Kết luận: thứ tự hợp nhất 6 bước, hợp nhất vào surface (a).

## Phát hiện lớn nhất

1. **(b) default export `BotGroupManager` không được mount ở đâu** — chỉ `NewGroupModal` (App.tsx:7), `DeleteGroupModal`/`MemberAvatarStack` (GroupChatView.tsx:51, Sidebar.tsx:9) được dùng. GroupListView/GroupDetailView là dead UI.
2. **(c) `GroupManager` còn tệ hơn task mô tả:** SettingsModal import nó (SettingsModal.tsx:44) nhưng `SettingsSection` không có id `groups`, SECTIONS không có mục, thân render không có nhánh nào — import chết, docstring SettingsModal.tsx:11,14 vẫn mô tả như đang sống. Tính năng mute/policy kênh ngoài hiện không có đường vào UI.
3. **Faux-bold xác nhận:** font load Outfit 600;700 + Work Sans 400;500;600 (index.html:18-19); teamchat.css dùng weight 650 ×5 (:792,811,1047,1180,1274) và 750 ×1 (:1107) — toàn bộ 650/750 của desktop đều nằm ở đây.
4. Header: chuẩn 48px (.tc-header, teamchat.css:26-39) vs group command header 60px (:740-749); overlay inspector hard-code top:68px (:1400).
5. Vòng working tím `rgba(168,130,255,0.75)` tại grokchat.css:636 (comment trong code tự nhận là ngoại lệ có chủ đích), lan sang group qua GroupChatView.tsx:862; màu hue DM status #4ade80/#fbbf24/#f87171 tại teamchat.css:718-721 — cả hai chưa có token trong theme.css.
6. Light theme: teamchat.css có 0 override `[data-theme="light"]`; shadow rgba(0,0,0,0.13–0.34) cứng + radial-gradient của .group-view đổi dấu theo theme — ghi là *suy luận từ CSS*, không phải verdict thị giác.
7. Repo không có screenshot baseline cho group UI (chỉ có evals/browser/results/baseline-20261022) — audit ghi rõ giới hạn này ở đầu tài liệu.

## Kiểm chứng đã làm

- Grep toàn `src/` cho mount points của cả 3 surface, cho `chief` (0 kết quả ở BotGroupManager/GroupManager), cho `var(--radius` (0 kết quả trong teamchat/grokchat), cho font-weight và hex cứng.
- Đọc đầy đủ: theme.css, teamchat.css, BotGroupManager.tsx, GroupManager.tsx, DmHandoffCard.tsx, index.html (font link), các đoạn liên quan của GroupChatView.tsx / SettingsModal.tsx / App.tsx / BotAvatar.tsx.
- Mọi trích dẫn file:line trong tài liệu đã được đối chiếu lại bằng grep/sed sau khi viết (sửa ~15 vị trí lệch dòng trong quá trình này).
