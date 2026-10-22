# REPORT — worker/gui-create-wizard (cụm 2: Dialog tạo nhóm Boom)

## Kết quả

- Branch: `worker/gui-create-wizard`, tạo từ `origin/main` (`44c68ae`) trong
  worktree riêng `~/workspace/wt-gui-create-wizard`. Không push, không merge,
  không sửa main tree.
- File tracked duy nhất tự sửa: `boom-desktop/src/components/BotGroupManager.tsx`
  — CHỈ import block + hàm `NewGroupModal` (tự rà bằng script: khối ModalShell
  và toàn bộ phần từ DeleteGroupModal trở đi giống hệt base `44c68ae`; head
  trước ModalShell chỉ khác ở import). Không sửa `ModalShell`,
  `DeleteGroupModal`, `GroupListView`, `GroupDetailView`, `MemberAvatarStack`,
  `GroupChatView`/`teamchat.css`, `lib/botGroups.ts`, `locales/*.json`.
- Chữ ký props giữ nguyên: `NewGroupModal({ bots, onClose, onCreated })` —
  2 entry point (`App.tsx`, root của `BotGroupManager`) không đổi.

## Stacked dependencies (cherry-pick, theo đúng lệnh)

Branch này xếp chồng lên 2 commit của worker khác (ghi rõ: đây là stacked
dependencies, không phải việc của worker này):

- `831a32f` (branch `worker/gui-create-chief`, ChiefPicker) → cherry-pick
  thành `2090ed7` trên branch này.
- `2077d8d` (branch `worker/gui-create-preview`, GroupCreatePreview) →
  cherry-pick thành `c4c7d5d` trên branch này.

Cả hai cherry-pick sạch, không conflict. Khi tích hợp, main agent nên lấy
theo thứ tự chief → preview → wizard (hoặc bỏ qua 2 commit cherry-pick nếu
đã merge 2 branch gốc trước).

## Luồng wizard đã làm (4 bước, phương án A)

- Stepper `<ol>` phía trên nội dung: số thứ tự + nhãn bước, bước hiện tại có
  `aria-current="step"` trên `<li>`. Nhãn bước dùng key sẵn có gần nhất (xem
  mục i18n): Members / Group name / Chief / Create group.
- Bước 1 — Members: ô search lọc client-side theo tên trên `bots` prop
  (không fetch thêm); counter `n/6` + dòng `{n} selected — pick 2–6 bots`;
  bot chưa chọn bị `disabled` khi đã đủ 6 (hàng mờ, `cursor-not-allowed`)
  và hint `group.sizeRule` hiện khi chạm cap; nút clear-selection (icon X,
  chỉ hiện khi có lựa chọn) xoá toàn bộ `selected`. Nếu `bots.length < 2`:
  chỉ hiện empty-state `group.noBotsYet`, không render list/search chết.
- Bước 2 — Name: label có `htmlFor`, input có `id` (useId), `autoFocus`;
  Enter = Next khi hợp lệ; Next/Enter với tên rỗng thì hiện lỗi
  `group.nameRequired` trong `<p role="alert">` gắn vào field qua
  `aria-describedby` + `aria-invalid`, ở lại bước 2.
- Bước 3 — Chief: dùng `ChiefPicker` với `members` = các bot đã chọn theo
  đúng thứ tự chọn. Invariant do wizard giữ bằng effect trên `selected`:
  mặc định `chiefId = selected[0]`; bỏ chọn chief ở bước 1 → fallback
  `selected[0]` mới; chọn rỗng → `chiefId = null` và gate chặn Next/submit.
- Bước 4 — Review: dùng `GroupCreatePreview` (`name`, `members` theo thứ tự
  chọn, `chiefId`); `onEdit` nhảy về đúng bước (members→0, name→1, chief→2).
  Khi đang ở trạng thái lỗi chief (nhóm đã tạo ở server) thì ẩn các nút Edit
  để draft không lệch dữ liệu thật.
- Gate Next: bước 1 cần `2 ≤ n ≤ 6`; bước 2 cần `name.trim()` khác rỗng;
  bước 3 cần `chiefId ∈ selected`. Nút Next bị `disabled` khi gate chưa đạt
  (riêng bước Name vẫn bắt Enter để phơi lỗi field).
- Điều hướng: Back (từ bước 2 trở đi), Cancel (mọi bước), Next (bước 1–3),
  Create (bước 4). `ModalShell` nhận `maxWidth="max-w-2xl"`.

## Submit & lỗi chief (bước 4)

- Phase `idle | creating | setting-chief` (nhãn nút: `group.creating` khi
  POST, `group.saving` khi PUT chief). Guard `inFlightRef` chống
  double-submit; `create()` cũng tự chặn khi `createdGroupRef` đã có.
- `apiCreateGroup(name.trim(), selected)` — giữ NGUYÊN thứ tự chọn, không sort.
- Nếu `chiefId` khác `group.chief_bot_id` trả về → `apiSetGroupChief(group.id,
  chiefId)` rồi `onCreated(group từ PUT)`. Bằng nhau (hoặc chiefId null —
  gate đã chặn trước) → `onCreated(group từ POST)`.
- POST fail: hiện `role="alert"` với message lỗi (fallback
  `group.createFailed`), ở lại Review, bấm Create lại = POST lại (chưa có
  group nào được tạo).
- PUT chief fail: KHÔNG gọi lại POST. Giữ modal ở Review, vùng lỗi
  `role="alert"` = `group.setChiefFailed`, kèm 2 lựa chọn:
  - Thử lại đặt chief (`common.retry`): chỉ PUT lại bằng `createdGroupRef` +
    `chiefId` hiện tại; thành công → `onCreated(group từ PUT)`.
  - Tiếp tục với chief mặc định (nhãn `group.createGroup` — key sẵn có gần
    nhất, xem mục key thiếu): `onCreated(createdGroupRef.current)`.
- Đang saving: khoá toàn bộ input (search, checkbox, name, ChiefPicker qua
  prop `disabled`, ẩn Edit của preview), khoá X/Cancel/Back và backdrop —
  wizard tự bọc `onClose` thành `handleClose` (`if (!saving) onClose()`),
  không sửa ModalShell.

## i18n — key đã dùng (đã grep xác nhận có trong en.json; các key dùng chung
đã kiểm tra đủ 8 locale với setup.back/common.retry/common.create)

- Stepper + nhãn: `group.members`, `group.groupName`, `group.chief`,
  `group.createGroup`.
- Bước 1: `group.members`, `group.selected`, `group.sizeRule`,
  `group.noBotsYet`, `common.search` (placeholder + aria-label ô search).
- Bước 2: `group.groupName`, `group.groupNamePlaceholder`, `group.nameRequired`.
- Bước 3: qua ChiefPicker (`group.chiefTitle`, `group.noBotsYet`).
- Bước 4: qua GroupCreatePreview (`common.edit`, `group.member(s)`, …);
  lỗi: `group.createFailed`, `group.setChiefFailed`; nút: `common.retry`.
- Điều hướng: Back = `setup.back` ("Back" — key Back duy nhất đang có, cùng
  key SetupWizard dùng); Cancel = `group.cancel`; đóng = `group.close`;
  tiêu đề = `group.newBotGroup`; trạng thái lưu = `group.creating`,
  `group.saving`.
- Nút Next (bước 1–3): KHÔNG có key "Next" — nút hiển thị nhãn của bước đích
  (key bước kế tiếp trong 4 key stepper ở trên) + icon `ChevronRight`. Đây là
  lựa chọn có chủ đích để không hardcode chuỗi mới và không lộ raw key.

## Key CẦN THÊM (đề xuất cho main agent thêm vào cả 8 locale rồi thay vào)

- `group.create.stepMembers`, `group.create.stepName`, `group.create.stepChief`,
  `group.create.stepReview` — nhãn stepper chuẩn (hiện dùng tạm
  members/groupName/chief/createGroup; riêng `group.groupName` còn kéo theo
  dấu `*` trong nhãn stepper và nút Next).
- `common.next` ("Next") — cho nút Next đúng nghĩa thay nhãn bước đích.
- `common.back` ("Back") — thay `setup.back` mượn từ namespace setup.
- `common.continue` hoặc `group.create.continueWithDefaultChief` — cho nút
  "tiếp tục với chief mặc định" (hiện dùng tạm `group.createGroup`).
- Key cho clear-selection (hiện nút chỉ là icon X với `aria-label`/`title`
  mượn `group.cancel`) — đề xuất `group.create.clearSelection`.
- Key cho trạng thái search không khớp bot nào (hiện list lọc rỗng chỉ là
  khung trống, không có text) — đề xuất `group.create.noBotMatches`.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **sạch, exit 0,
  không output** — chạy thật 2 lần (trước và sau 2 tinh chỉnh cuối:
  aria-current lên `<li>`, ẩn Edit khi lỗi chief). Worktree thiếu
  `node_modules` nên đã symlink tạm từ main tree (`git check-ignore` xác
  nhận ignored), đã gỡ symlink trước commit, không commit node_modules.
- Tự rà diff: `git diff` chỉ 1 file `BotGroupManager.tsx` (+390/−69); script
  đối chiếu xác nhận ModalShell + mọi thứ từ DeleteGroupModal trở đi giống
  hệt base; mọi key `t("...")` trong NewGroupModal đều tồn tại trong en.json
  (script grep đối chiếu, 19 key — không key nào MISSING nên không lộ raw key).
- Chưa verify runtime trên app thật (không thuộc phạm vi worker này): luồng
  bấm wizard end-to-end và nhánh PUT chief fail cần main agent kiểm chứng
  khi tích hợp.

## Rủi ro / lưu ý tích hợp

- Stacked: branch chứa 2 commit cherry-pick của chief/preview (xem trên) —
  tránh merge trùng khi đã merge 2 branch gốc.
- Nhãn stepper/Next dùng key mượn (mục i18n) — đúng spec "không hardcode,
  không raw key", nhưng nên thay bằng key chuẩn khi main agent thêm locale.
- `group.noBotsYet` ("No bots exist yet…") cũng hiện khi `bots.length === 1`
  theo đúng spec (không list chết khi < 2 bot) — câu chữ hơi lệch ngữ cảnh
  1-bot; key riêng cho ca này nên được cân nhắc cùng đợt thêm key.
- Sau khi POST thành công mà PUT chief fail, nhóm ĐÃ tồn tại ở server dù
  modal chưa đóng — người dùng bấm Cancel lúc này (được phép vì hết saving)
  sẽ rời wizard trong khi nhóm đã tạo; đây là hệ quả đúng của thiết kế
  "không POST lại", main agent lưu ý khi kiểm chứng (danh sách nhóm sẽ có
  nhóm đó với chief mặc định).
