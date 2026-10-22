# REPORT — worker/gui-visual-handoff (cụm 14: Visual QA + tài liệu)

## Đã làm
- Tạo worktree riêng `~/workspace/wt-gui-visual-handoff`, branch
  `worker/gui-visual-handoff` từ `origin/main` (`44c68ae`). Không push,
  không merge, không sửa main tree, không sửa code.
- Tạo đúng MỘT file mới theo nhiệm vụ:
  `docs/group-ui-integration-notes.md` — ghi chú bàn giao tích hợp đợt
  fan-out group UI, gồm đủ 5 mục được giao:
  1. Nguyên tắc merge từng branch + `npx tsc --noEmit` sau mỗi branch;
     cảnh báo branch stacked (kèm bảng bằng chứng hash commit).
  2. Thứ tự merge đề xuất ít-xung-đột-trước (test infra → lib thuần →
     component mới → BotGroupManager section-level → Sidebar → CSS →
     docs).
  3. Patch còn nợ ở file cấm sửa: GroupChatView.tsx (groupAudience,
     slash context, mention combobox, GCV-1…GCV-9), teamchat.css (xoá
     block DM ~L639–721 sau khi DmHandoffCard.css land; light T1–T4),
     botGroups.ts (preview endpoint thay getGroupPreview; field
     plan/narration cho GroupMessage), locales (thêm
     dm.loadFailed/dm.notFound, group.create.step*, chat.planBlocked,
     group.onboard.*; xoá 6 key mồ côi).
  4. Quyết định chờ Son/main agent: BotGroupManager remount-hay-xoá,
     rename group cần backend API, BotThinking mồ côi (xoá hoặc wire
     qua GCV-9), group /new giả + /help liệt kê compact/resume không
     implement.
  5. Cách lập screenshot baseline (repo chưa có baseline group UI nào):
     GroupChatView ở 1280px + 1000px, dark + light, trước/sau merge.

## Kiểm chứng đã thực hiện (đọc-only, trên main tree + git)
- Inventory toàn bộ branch `worker/gui-*` bằng `git log origin/main..<b>`
  và `git diff --name-only origin/main...<b>`: xác nhận quan hệ stacked
  create-wizard ⊃ {create-chief, create-preview}, dm-card ⊃
  {dm-status, dm-css}, tests-botgroups/tests-mention ⊃ tests-runner.
- PHÁT HIỆN BỔ SUNG ngoài brief: manage-list và manage-detail CÙNG chứa
  GroupSettingsModal của manage-settings-file (merge cả hai sẽ xung đột
  ở GroupSettingsModal.tsx — đã ghi cách resolve vào tài liệu);
  empty-onboarding chứa empty-boomi + GroupOnboardingEmpty.tsx thật;
  6 branch 0-commit (a11y-dialogs, perf-sidebar, responsive-manager,
  responsive-sidebar, visual-audit, visual-checklist) — đã ghi là no-op.
- teamchat.css: block DM bắt đầu đúng L639, `.dm-status-*` kết thúc
  ~L721 (grep).
- botGroups.ts: `getGroupPreview` gọi `apiGetGroupDetail` (full history)
  — xác nhận; `GroupMessage` chưa có plan/narration — xác nhận.
- locales en.json (JSON lồng, 845 key): 6 key mồ côi TỒN TẠI;
  dm.loadFailed/dm.notFound/group.create.step*/group.onboard.*/
  chat.planBlocked MISSING — xác nhận bằng script flatten.
- BotGroupManager không được mount (chỉ NewGroupModal/DeleteGroupModal/
  MemberAvatarStack được import) — xác nhận bằng grep.
- BotThinking không có importer nào ngoài chính nó — xác nhận bằng grep.
- GroupChatView: `/new`/`/clear` chỉ `setMessages([])`; `/help` dùng
  `SLASH_COMMANDS` không lọc context — xác nhận bằng đọc code.
- Không có rename-group API trong botGroups.ts (chỉ PUT chief) — xác nhận.

## Chưa kiểm chứng được (đã ghi rõ trong tài liệu là đề xuất/không phải sự thật đã verify)
- Nội dung cụ thể GCV-1…GCV-9 và block light T1–T4: không tìm thấy trong
  REPORT của các worktree đã quét; tài liệu chỉ dẫn integrator lấy
  nguyên văn từ worker sở hữu, cấm tự chế.
- Thứ tự merge ở mục 2 là đề xuất suy từ đồ thị file, chưa chạy thử merge thật.

## Kiểm chứng build
- tsc: n/a (docs-only) — theo kỷ luật nhiệm vụ, không chạy tsc, không sửa code.

## Commit
- Branch `worker/gui-visual-handoff`, 1 commit docs-only chứa
  `docs/group-ui-integration-notes.md` + file REPORT này. Không push.
