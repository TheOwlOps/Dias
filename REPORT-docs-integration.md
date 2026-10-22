# REPORT — docs-integration (cụm 8, Group UI đợt 2)

- **Vai:** worker docs. **Chỉ docs — không đụng code.**
- **Base:** `main @ 190a48f`. Worktree `wt-w2-docs-integration`,
  branch `worker/w2-docs-integration`. Không push/merge.
- **Nguồn thiết kế:** `REPORT-docs-design.md` ở branch
  `worker/w2-docs-design`, §3 (bảng trạng thái patch 3.2, quyết định
  3.3, khung changelog 3.4). Đã thực hiện đúng phạm vi §3 của thiết
  kế; Phần 1 (working-mechanisms) và Phần 2 (i18n interpolation) của
  thiết kế KHÔNG thuộc nhiệm vụ này — không làm.

## Deliverable

1. **`docs/group-ui-integration-notes.md` — bản CHỐT đợt 1** (viết lại
   trên file hiện có):
   - Header mới: khối "ĐÃ ĐÓNG — đợt 1", 36/39 branch vào main tại
     `190a48f`, 3 branch manage hoãn theo lệnh Son 2026-10-23 ~02:30.
   - §1 nguyên tắc tích hợp: giữ nguyên văn + 1 đoạn kết (thực tế đã
     tuân thủ; cảnh báo dedupe branch stacked đã xử lý đúng).
   - §2: thay thứ tự đề xuất bằng **thứ tự đã land thật** — bảng 35 mốc
     từ nền `44c68ae`, qua dãy `integrate(gui):` `ccbdfde` → `c64bf34`,
     tới đợt 1b `190a48f`; ghi rõ 3 branch không land.
   - §3: thay danh sách patch nợ bằng **bảng trạng thái từng patch**
     theo thiết kế 3.2: audience / slash-context / combobox /
     onboarding / locales (thêm key + xoá 6 key mồ côi + sửa
     `group.lastActive`) = ✅ ở `c64bf34`; GCV-1…GCV-9 tách hai nửa —
     phía component ✅, **phía dữ liệu (field plan/narration) ❌ nợ
     đợt 2**; preview endpoint ❌ nợ đợt 2; block light T1–T4 của
     teamchat = 🔶 một phần (không tự ghi ✅, theo đúng chỉ dẫn thiết
     kế); `dm.loadFailed`/`dm.notFound` = ⏸ **không thêm — quyết định
     đã chốt** (DmHandoffCard né key: icon + `role=alert` +
     `common.retry`).
   - §4: cập nhật 4 quyết định theo thiết kế 3.3 — BotThinking ✅ đã
     xoá (`c64bf34`); `/new` + `/help` ✅ làm thật (`c64bf34` +
     `190a48f`); manage ⏳ còn mở (hoãn theo lệnh Son); rename ⏳ còn
     mở, chưa có API ở tầng nào; phát sinh GroupManager (kênh): import
     chết đã dọn ở `c64bf34`, file còn trong cây, quyết định gộp đợt 2.
   - §5: giữ nguyên quy trình baseline; trạng thái ghi **chưa chốt** —
     ảnh verify tích hợp đã chụp nhưng chưa lưu baseline trong repo
     theo ma trận 4 tổ hợp.
   - Phụ lục inventory: giữ nguyên + cột "Landed ở" trỏ §2; 3 branch
     manage ghi rõ HOÃN.
2. **`docs/group-ui-changelog.md` — MỚI**: changelog toàn chương trình
   group UI cho release sau, giọng người dùng cuối, bám khung thiết
   kế 3.4 và commit thật (đợt nền team workspace; đợt 1: wizard, DM
   handoff, slash thật + audience hint, onboarding, sidebar, a11y /
   responsive / light, i18n; đợt 1b gộp vào mục slash — xoá history
   thật). **Không có hash nào trong thân changelog** (đã grep kiểm:
   0 token dạng hash). Mục "Đợt 2" để dạng khung checklist chưa điền
   kết quả, đủ 7 hạng mục theo thiết kế.

## Kiểm chứng (đã chạy thật trên worktree tại `190a48f`)

- **Mọi hash ghi trong integration-notes đều verify bằng
  `git cat-file -e <hash>^{commit}`**: toàn bộ token 7-ký-tự trích từ
  file bằng grep đã đối chiếu — **tất cả tồn tại trong repo**
  (gồm `44c68ae`, dãy `ccbdfde..c64bf34`, `190a48f`, và các hash trong
  bảng stacked giữ nguyên từ bản gốc như `2090ed7`, `e667c0e`…).
  Ba patch-id mà thiết kế §3.1 nhắc tới (dạng định danh patch, không
  phải commit) **không tồn tại dưới dạng commit trong repo nên không
  được ghi** vào tài liệu — đoạn kết §1 chỉ nói về cảnh báo dedupe
  bằng lời, không kèm các định danh đó.
- Locales: đếm lại cả 8 file ở `boom-desktop/public/locales/` tại
  `190a48f` — **865 key × 8 parity** đúng như ghi.
- 6 key mồ côi: kiểm trên `en.json` — cả 6 đều vắng mặt ✅.
- `dm.loadFailed` / `dm.notFound`: kiểm section `dm` trong `en.json` —
  vắng mặt ✅ (phân biệt rõ với `group.loadFailed` / `group.notFound`
  vốn tồn tại; đã ghi chú trong tài liệu để tránh nhầm).
- `GroupMessage` (`botGroups.ts`): vẫn không có field plan/narration ✅
  như trạng thái ❌ đã ghi; `getGroupPreview` (dòng 495) vẫn gọi detail
  full history ✅.
- BotThinking: file không còn, 0 tham chiếu trong `boom-desktop/src/` ✅.
- BotGroupManager default export: chỉ có named import
  (`NewGroupModal`, `DeleteGroupModal`, `MemberAvatarStack`) — xác
  nhận không mount ✅. Rename: grep `botGroups.ts` + route
  `bot_groups.rs` — không có API rename ✅.
- `git status`: chỉ 2 file docs thay đổi (1 sửa, 1 mới) + file REPORT
  này. Không đụng code; không đụng BotGroupManager default export hay
  `components/GroupManager.tsx`.

## Ngoài phạm vi / còn mở (không thuộc deliverable này)

- working-mechanisms.md (Phần 1 thiết kế) và i18n interpolation
  (Phần 2 thiết kế) là việc của worker khác trong cụm 8 đợt 2.
- 4 việc mở của đợt 2 giữ nguyên như §3/§4 bản chốt: quyết định
  manage, rename API, plan/narration persistence + preview endpoint,
  baseline screenshot.
