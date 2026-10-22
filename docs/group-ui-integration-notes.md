# Group UI — Integration Handoff Notes (fan-out đợt 2026-10-23)

> Bàn giao cho integrator (main agent) merge nối tiếp các branch
> `worker/gui-*` vào `main`. Repo: `TheOwlOps/Boom`, frontend ở
> `boom-desktop/`. Base của mọi branch trong đợt này: `origin/main`
> tại `44c68ae` (group chat thành team workspace).
>
> **Cơ sở kiểm chứng của tài liệu này:** inventory branch/commit/file
> dưới đây được đối chiếu trực tiếp bằng `git log origin/main..<branch>`
> và `git diff --name-only origin/main...<branch>` ngày 2026-10-23.
> Những mục ghi rõ "đề xuất / chưa kiểm chứng" là chỉ dẫn cho
> integrator, KHÔNG phải sự thật đã verify — integrator phải tự đối
> chiếu với `REPORT-*.md` ở gốc từng worktree worker trước khi merge.

---

## 1. Nguyên tắc tích hợp

1. **Merge từng branch riêng lẻ, một lần một branch.** Sau MỖI branch:
   ```bash
   cd boom-desktop && npx tsc --noEmit
   ```
   tsc phải sạch (exit 0) mới merge branch tiếp theo. Không merge gộp
   nhiều branch rồi mới chạy tsc — khi vỡ sẽ không biết branch nào gây ra.
2. Branch nào có test (cụm `tests-*` land xong) thì chạy thêm test suite
   của cụm đó sau mỗi merge chạm vào file nó cover.
3. **Branch "stacked" — TUYỆT ĐỐI không merge lại branch gốc của
   dependency.** Các branch stacked đã cherry-pick commit của dependency
   vào (hash commit trong bản stacked KHÁC hash ở branch gốc, nội dung
   tương đương). Merge cả hai sẽ tạo commit trùng → xung đột ở đúng file
   của dependency và nguy cơ áp patch hai lần. Danh sách stacked đã
   kiểm chứng bằng `git log`:

   | Branch stacked | Đã chứa sẵn (không merge lại) | Bằng chứng (git log) |
   |---|---|---|
   | `worker/gui-create-wizard` (3 commit) | `worker/gui-create-chief` + `worker/gui-create-preview` | wizard chứa `2090ed7` ChiefPicker, `c4c7d5d` GroupCreatePreview, `0828ac6` wizard |
   | `worker/gui-dm-card` (3 commit) | `worker/gui-dm-status` + `worker/gui-dm-css` | dm-card chứa `bb8ccd5` DmStatusPill, `aa26f0a` DmHandoffCard.css, `f681f24` DmHandoffCard wiring |
   | `worker/gui-tests-botgroups` (2 commit) | `worker/gui-tests-runner` | chứa `dd8e405` vitest runner + `f83d2b4` 40 test botGroups |
   | `worker/gui-tests-mention` (2 commit) | `worker/gui-tests-runner` | chứa `594f464` vitest runner + `9af3a8a` 41 test mention/slash |
   | `worker/gui-manage-list` (2 commit) | `worker/gui-manage-settings-file` | chứa `e667c0e` GroupSettingsModal + commit GroupListView |
   | `worker/gui-manage-detail` (2 commit) | `worker/gui-manage-settings-file` | chứa `86cb029` GroupSettingsModal + commit GroupDetailView |
   | `worker/gui-empty-onboarding` (2 commit tính cả base) | `worker/gui-empty-boomi` | chứa `48ff699` BoomiEmptyState + `386cf1c` GroupOnboardingEmpty |

   Hệ quả thực tế:
   - Merge `create-wizard` ⇒ **bỏ qua** `create-chief`, `create-preview`.
   - Merge `dm-card` ⇒ **bỏ qua** `dm-status`, `dm-css`.
   - Merge MỘT trong hai branch `tests-*` là đã có vitest runner; merge
     branch tests thứ hai vẫn cần (nó mang test file riêng) nhưng commit
     runner sẽ trùng — ưu tiên merge `tests-runner` TRƯỚC (xem §2), khi đó
     hai branch tests còn lại rebase/merge sẽ chỉ còn commit test của mình.
     Nếu không rebase được, chấp nhận xử lý xung đột ở
     `boom-desktop/package.json`, `package-lock.json`, `vitest.config.ts`
     đúng một lần cho mỗi branch tests.
   - `manage-list` và `manage-detail` **cùng** chứa GroupSettingsModal:
     merge branch đầu tiên mang theo modal; branch thứ hai sẽ xung đột ở
     `boom-desktop/src/components/GroupSettingsModal.tsx` — giải quyết
     bằng cách giữ nguyên bản đã land (hai bản cùng một commit gốc
     `manage-settings-file`), chỉ lấy phần BotGroupManager.tsx của branch
     thứ hai. `manage-settings-file` standalone **không cần merge riêng**
     nếu đã merge một trong hai branch trên.
   - Merge `empty-onboarding` ⇒ **bỏ qua** `empty-boomi` (nhưng xem lưu ý
     ở §2: `empty-plain` là file khác, vẫn merge riêng).

4. **Các cặp branch chạm cùng một file (không stacked, xung đột thật —
   phải merge tuần tự và đọc diff khi resolve):**
   - `BotGroupManager.tsx`: `sidebar-avatar` (MemberAvatarStack),
     `manage-list` (GroupListView), `manage-detail` (GroupDetailView),
     `create-wizard` (NewGroupModal + a11y của ModalShell dùng chung).
   - `GroupMessageParts.tsx`: `composer-mention` (mention helpers) và
     `a11y-mention` (combobox semantics) — hai vùng khác nhau trong cùng
     file, merge tuần tự, chạy tsc + test mention sau branch thứ hai.
   - `Sidebar.css`: `sidebar-css` và `light-sidebar` — cùng hệ file,
     xem §2 bước Sidebar.
   - `BoomiEmptyState.tsx`: chỉ qua `empty-onboarding` (đã gồm boomi).

5. **Branch rỗng tại thời điểm viết tài liệu này** (0 commit trên
   `origin/main`, kiểm chứng bằng `git rev-list --count`): `gui-a11y-dialogs`,
   `gui-perf-sidebar`, `gui-responsive-manager`, `gui-responsive-sidebar`,
   `gui-visual-audit`, `gui-visual-checklist`. Merge chúng là no-op —
   integrator bỏ qua; nếu sau này chúng có commit, đối chiếu lại theo
   nguyên tắc ở §1. (Lưu ý: các branch này có thể được worker khác lấp
   đầy SAU khi tài liệu này được viết — luôn kiểm tra lại số commit
   trước khi merge.)

---

## 2. Thứ tự merge đề xuất (ít xung đột trước)

Thứ tự dưới đây là **đề xuất cho integrator** dựa trên đồ thị file ở §1,
không phải thứ tự đã được chạy thử. Đánh dấu ✅ = file/branch đã kiểm
chứng tồn tại thật trong repo ở base `44c68ae`.

### Bước 0 — Test infra (land đầu tiên để các bước sau có lưới an toàn)
1. `worker/gui-tests-runner` ✅ — vitest ^2 (2.1.9), `test` script,
   `boom-desktop/vitest.config.ts`, sửa `package.json`/`package-lock.json`.
2. `worker/gui-tests-botgroups` ✅ — `src/lib/botGroups.test.ts` (40 case:
   parseGroup + findMentions). Sau bước 0.1 chỉ còn commit test.
3. `worker/gui-tests-mention` ✅ — `GroupMessageParts.test.ts` +
   `slashCommands.test.ts` (41 test). Chạy test sau bước này: kỳ vọng
   toàn bộ test hiện có pass trên main chưa sửa.

### Bước 1 — Lib thuần (không JSX, không phụ thuộc component)
4. `worker/gui-composer-audience` ✅ — mới: `src/lib/groupAudience.ts`
   (dự đoán bot nào sẽ trả lời: fanout/mentions/chief/empty; mirror
   `dispatch_group_message` + `effective_chief`). **Chưa wire** vào
   GroupChatView — xem nợ patch ở §3.
5. `worker/gui-composer-slash` ✅ — sửa `src/lib/slashCommands.ts`:
   thêm trường `contexts` (compact/resume chỉ ở chat; help/new/clear ở
   mọi nơi), `commandsForContext`, `CHAT/GROUP_SLASH_COMMANDS`,
   `getSlashQuery`, `filterSlashCommands`. Chữ ký cũ giữ nguyên.

### Bước 2 — Component mới độc lập (file mới, gần như không thể xung đột)
6. `worker/gui-create-wizard` ✅ (thay cho cả create-chief +
   create-preview) — mới: `src/components/group-create/ChiefPicker.tsx`,
   `src/components/group-create/GroupCreatePreview.tsx`; sửa
   NewGroupModal trong BotGroupManager.tsx thành wizard 4 bước.
7. `worker/gui-dm-card` ✅ (thay cho cả dm-status + dm-css) — mới:
   `src/components/DmStatusPill.tsx`, `src/components/DmHandoffCard.css`;
   sửa `DmHandoffCard.tsx` (load state machine + wiring pill). Sau bước
   này mới được xoá block DM cũ trong teamchat.css — xem §3.
8. `worker/gui-empty-onboarding` ✅ (thay cho empty-boomi) — sửa
   `BoomiEmptyState.tsx` (secondary action, children slot, error
   `role="alert"`); mới: `src/components/GroupOnboardingEmpty.tsx`.
9. `worker/gui-empty-plain` ✅ — sửa `EmptyState.tsx` cùng pattern
   (secondaryAction + children). File khác bước 8, không trùng.
10. `worker/gui-manage-settings-file` — CHỈ merge bước này nếu quyết
    định không merge manage-list/manage-detail ở bước 3; bình thường
    **bỏ qua** vì đã nằm trong cả hai branch đó (xem §1.3).

### Bước 3 — BotGroupManager.tsx, sửa theo section (tuần tự, tsc sau mỗi branch)
Mỗi branch dưới đây chỉ sửa một vùng của `BotGroupManager.tsx` (869 dòng
ở base). Thứ tự trong bước này nhằm để branch sửa vùng ít giao nhau land
trước:
11. `worker/gui-sidebar-avatar` ✅ — MemberAvatarStack: `max`/`chiefId`/
    grid layout + a11y. (Component này được GroupChatView và Sidebar
    import từ BotGroupManager — giữ nguyên export.)
12. `worker/gui-manage-list` ✅ — GroupListView: hàng chief hiệu lực
    (designated = pill đặc, fallback = pill đứt nét), nút Settings mở
    GroupSettingsModal; mang theo GroupSettingsModal (bước 10 bỏ qua).
13. `worker/gui-manage-detail` ✅ — GroupDetailView: nút Settings,
    badge chief designated/fallback, guard gỡ thành viên ở ≤2, lỗi
    member hiển thị trong panel. **Xung đột dự kiến** ở
    GroupSettingsModal.tsx — resolve theo §1.3.
14. (Đã land ở bước 2.6) phần wizard của `create-wizard` cũng sửa
    NewGroupModal/ModalShell trong cùng file này — đó là lý do wizard
    land TRƯỚC cụm này: ModalShell a11y (đóng bằng Escape/backdrop,
    aria của dialog) là nền mà GroupSettingsModal tự dựng shell riêng
    phải nhất quán theo; nếu resolve xung đột ở bước 13/14, giữ hành vi
    a11y của ModalShell bản wizard.

### Bước 4 — Nhóm stream (component riêng, độc lập với BotGroupManager)
15. `worker/gui-stream-plan` ✅ — `PlanCard.tsx`: trạng thái blocked,
    live indicator, khoá step ổn định. (Key `chat.planBlocked` còn nợ —
    xem §3.)
16. `worker/gui-stream-thoughts` ✅ — `Thoughts.tsx`: narration step trực
    tiếp tuỳ chọn, toggle live trung thực, icon lỗi, ẩn thời gian <100ms,
    không render list rỗng.

### Bước 5 — Sidebar (3+ branch cùng hệ file — merge TUẦN TỰ, kiểm tra sau mỗi branch)
17. `worker/gui-sidebar-tsx` ✅ — `Sidebar.tsx`: đủ field avatar thành
    viên, badge chief thật, aria-label nhóm giàu thông tin, rail stack
    theo nhóm đã lọc, loading/empty theo nguồn.
18. `worker/gui-sidebar-css` ✅ — `Sidebar.css`: badge chief, trạng thái
    active/focus/drag rõ hơn, xoá CSS chết.
19. `worker/gui-light-sidebar` ✅ — `Sidebar.css` tiếp: parity light
    theme (hover/active bề mặt, vòng presence, danger theo token).
    **Phải merge sau 18** — cùng file; nếu đảo thứ tự, xung đột ở các
    rule bề mặt là chắc chắn.
20. `worker/gui-perf-avatar` ✅ — `BotAvatar.tsx`: React.memo, hoist
    STATUS_MOTIONS, useMemo/useCallback. Độc lập về file nhưng land ở
    đây để chung nhịp kiểm tra thị giác với Sidebar (nơi avatar render
    nhiều nhất).

### Bước 6 — CSS cụm (mỗi branch một file, trừ ghi chú ở bước 7 của §3)
21. (Đã land ở bước 2.7) `DmHandoffCard.css` qua dm-card.
22. `worker/gui-a11y-css` ✅ — `src/styles/accessibility.css`: guard
    reduced-motion toàn cục, focus hai vòng, mở rộng prefers-contrast
    và forced-colors.
23. `worker/gui-a11y-mention` ✅ — `GroupMessageParts.tsx`: combobox
    semantics cho MentionDropdown (id listbox/option ổn định, labelledby,
    clamp lựa chọn, status sr-only). Merge sau `composer-mention` nếu
    branch đó được tách riêng — trong inventory hiện tại hai branch này
    độc lập (không stacked), cùng sửa GroupMessageParts.tsx: merge cái
    nào trước cũng phải chạy test mention (bước 0.3) sau cái thứ hai.
    *Vị trí trong thứ tự này là đề xuất; điều bắt buộc là merge tuần tự,
    không song song.*
24. `worker/gui-responsive-css` ✅ — `src/styles/responsive.css`: sửa
    selector rail đã chết khớp DOM hiện tại của App.tsx, relief header
    nhóm ở 1180px/900px, khôi phục tên nhóm ở ≤800px, dropdown mention
    toàn chiều rộng ở ≤640px, target chạm cho pointer thô. *Bản thân
    REPORT của branch ghi rõ: phân tích tĩnh, chưa kiểm chứng pixel.*
25. `worker/gui-light-effects` ✅ — `src/styles/effects.css`: token hoá
    các màu trắng hard-code cho light theme.

### Bước 7 — Docs
26. Branch tài liệu (`worker/gui-visual-handoff`, chính tài liệu này) —
    merge cuối cùng, sau khi các mục nợ ở §3 đã được integrator xác
    nhận đúng/sai để sửa tài liệu nếu cần.

**Sau mỗi bước:** `npx tsc --noEmit`. **Sau các bước 0, 3, 5:** chạy
thêm test suite. **Sau bước 6:** làm vòng screenshot ở §5.

---

## 3. Patch còn nợ main agent ở các file worker không được sửa

Các file sau nằm ngoài phạm vi sửa của mọi worker trong đợt fan-out;
chỉ main agent/integrator mới áp các patch này. Nội dung từng patch lấy
từ bàn giao của các worker liên quan — integrator đối chiếu lại với
`REPORT-*.md` tương ứng trước khi áp; tài liệu này không tự kiểm chứng
được chi tiết từng patch GCV.

### 3.1 `boom-desktop/src/components/GroupChatView.tsx` (1.262 dòng ở base)
- **Wire `groupAudience`** (từ bước 1.4): hiển thị dự đoán "ai sẽ trả
  lời" ở composer/inspector theo kết quả của lib thuần — lib đã land
  nhưng chưa chỗ nào gọi.
- **Wire slash theo context** (từ bước 1.5): GroupChatView phải dùng
  `commandsForContext("group")` / `GROUP_SLASH_COMMANDS` thay cho
  `SLASH_COMMANDS` toàn cục — hiện tại handler `/help` trong
  GroupChatView lặp qua `SLASH_COMMANDS` không lọc context (kiểm chứng
  trong code base: nhánh `cmd.name === "help"` dùng thẳng
  `SLASH_COMMANDS.map(...)`).
- **Wire mention combobox**: nối các helper ở GroupMessageParts
  (filter/clamp/remove mention + semantics combobox của a11y-mention)
  vào composer thật của GroupChatView.
- **GCV-1 … GCV-9 — stream patches**: chín patch cho đường stream của
  GroupChatView do cụm stream/composer bàn giao (gắn với PlanCard/
  Thoughts ở bước 4 và narration/plan data ở §3.3). *Chi tiết từng mã
  GCV nằm trong bàn giao của worker stream — tài liệu này không có
  trong tay nội dung cụ thể của GCV-1…GCV-9 tại thời điểm viết; integrator
  KHÔNG được tự chế nội dung cho các mã này, phải lấy nguyên văn từ
  REPORT của worker sở hữu.*

### 3.2 `boom-desktop/src/styles/teamchat.css` (1.447 dòng ở base)
- **Xoá block DM cũ ~L639–721** — đã kiểm chứng: block
  `/* ---- Bot-to-bot DM handoff card ---- */` bắt đầu tại L639
  (`.dm-handoff-card`) và các rule `.dm-status-*` kết thúc quanh L721.
  Chỉ xoá SAU KHI `DmHandoffCard.css` (bước 2.7, qua dm-card) đã land,
  nếu không card sẽ mất style trong khoảng giữa hai merge.
- **Thêm block light T1–T4**: bốn mục light-theme cho teamchat do cụm
  light bàn giao (đi cặp với light-sidebar bước 5.19 và light-effects
  bước 6.25). *Chi tiết T1–T4 lấy từ REPORT của worker light; chưa kiểm
  chứng được trong tài liệu này.*

### 3.3 `boom-desktop/src/lib/botGroups.ts` (496 dòng ở base)
- **Preview endpoint thay `getGroupPreview` tải full history** — đã
  kiểm chứng: `getGroupPreview` hiện tại (cuối file) gọi
  `apiGetGroupDetail(groupId)` rồi chỉ lấy message cuối — tức mỗi hàng
  preview ở sidebar tải TOÀN BỘ lịch sử của nhóm. Cần endpoint preview
  nhẹ ở backend + hàm client mới; bản vá này nợ cả hai phía, worker
  frontend không tự làm được.
- **Thêm field `plan` / `narration` cho `GroupMessage`** — đã kiểm
  chứng interface hiện tại chỉ có
  `id, bot_id, bot_name, text, created_at, reactions, images?`. Hai field
  mới là dữ liệu mà PlanCard/Thoughts (bước 4) và các patch GCV (§3.1)
  cần để hiển thị plan/narration thật thay vì suy diễn ở client; parser
  `parseGroupMessage` phải đọc chúng (mặc định an toàn khi backend chưa
  trả).

### 3.4 Locales — `boom-desktop/public/locales/*.json` (8 locale, 845 key ở en tại base)
Cấu trúc file là JSON lồng nhau (vd key phẳng `group.mentionHint` nằm ở
`group.mentionHint` trong cây lồng). Trạng thái dưới đây kiểm chứng trên
`en.json` ở base:
- **Thêm** (đang MISSING ở base — đã kiểm chứng):
  `dm.loadFailed`, `dm.notFound` (cho DmHandoffCard/DmStatusPill),
  `group.create.step*` (cho wizard 4 bước), `chat.planBlocked` (cho
  PlanCard), `group.onboard.*` (cho GroupOnboardingEmpty). Thêm đồng bộ
  cả 8 locale để giữ parity — đợt 44c68ae vừa chốt parity 845 key, thêm
  lệch locale là phá parity đó.
- **Xoá 6 key mồ côi** (đang TỒN TẠI ở base — đã kiểm chứng có trong
  `en.json`; integrator grep lại `src/` để chắc chắn không còn chỗ dùng
  trước khi xoá): `group.mentionHint`, `group.quickActions`,
  `sidebar.noGroups`, `sidebar.createBotAria`, `sidebar.newBotAria`,
  `sidebar.enterToCreate`. Xoá ở cả 8 locale trong cùng một commit.

---

## 4. Quyết định chờ Son / main agent (integrator không tự quyết)

1. **BotGroupManager: remount hay xoá?** Đã kiểm chứng: component
   default-export `BotGroupManager` hiện **không được mount** ở đâu cả —
   `App.tsx` chỉ import `NewGroupModal`, `GroupChatView.tsx` và
   `Sidebar.tsx` chỉ import `DeleteGroupModal`/`MemberAvatarStack` từ
   file này; SettingsModal chỉ nhắc tới nó trong comment. Các branch
   manage-list/manage-detail vừa đầu tư vào GroupListView/GroupDetailView
   trong chính file này. Cần quyết: (a) remount manager vào một bề mặt
   thật (settings/quản lý nhóm) để công sức đó có đường chạy, hoặc
   (b) xoá hẳn phần manager không dùng — theo nguyên tắc "No decorative
   code" của dự án, để nó lơ lửng là phương án tệ nhất. **Không merge
   bước 3 một cách máy móc trước khi có quyết định này** — nếu quyết
   định là xoá, thứ tự ở §2 thay đổi.
2. **Rename group cần backend API — hiện chưa có.** Đã kiểm chứng:
   `botGroups.ts` không có hàm rename; endpoint nhóm hiện có chỉ gồm
   chief (`PUT /api/bot-groups/:id/chief`) và member add/remove.
   GroupSettingsModal vì thế cố ý read-only phần tên. Muốn rename phải
   có quyết định + việc backend riêng; không được giả lập rename ở
   client.
3. **BotThinking.tsx là component mồ côi.** Đã kiểm chứng: không file
   nào import `BotThinking` ngoài chính nó; các status line của nó là
   chuỗi "vui" xoay vòng theo thời gian chờ (phase keys
   `chat.thinking*`…), không gắn với trạng thái stream thật. Lựa chọn:
   xoá, hoặc wire qua patch GCV-9 (§3.1) để nó hiển thị narration thật.
   Điều cấm: trang trí thêm cho nó khi nó vẫn không nằm trên đường
   chạy thật.
4. **Slash `/new` và `/help` trong group hiện là giả/không khớp** — đã
   kiểm chứng trong GroupChatView ở base: `/new` (và `/clear`) chỉ
   `setMessages([])` — xoá state local, không tạo phiên mới ở backend,
   tải lại trang là tin nhắn cũ quay về; `/help` liệt kê toàn bộ
   `SLASH_COMMANDS` gồm cả `compact`/`resume` mà nhánh xử lý của group
   không implement (rơi vào `slash.unknown`). Lib slash theo context
   (bước 1.5) sửa được phần `/help` khi wire (§3.1); riêng `/new` cần
   quyết định sản phẩm: implement thật ở backend, hay bỏ khỏi danh sách
   lệnh của group.

---

## 5. Lập screenshot baseline sau tích hợp

**Trạng thái hiện tại — đã kiểm chứng: repo KHÔNG có screenshot baseline
nào cho group UI.** (Các thư mục `evals/*/results/baseline-*` là baseline
của eval nghiên cứu/trình duyệt, không phải ảnh UI; ảnh chụp tay trong
lúc verify `44c68ae` không được lưu thành baseline trong repo.) Vì vậy
baseline phải được lập MỚI, theo quy trình:

1. **Thời điểm:** chụp "trước" ngay trên `main` ở `44c68ae` (trước merge
   đầu tiên của đợt này) và "sau" khi đã merge hết bước 0–6 ở §2. Bỏ qua
   ảnh "trước" là mất khả năng phân biệt regression do đợt này gây ra
   với lỗi có sẵn.
2. **Bề mặt:** `GroupChatView` là bề mặt chính (đây là view vừa được
   làm lại ở `44c68ae` và là nơi hầu hết patch nợ ở §3 sẽ chạm vào).
3. **Ma trận tối thiểu — 4 tổ hợp cho mỗi thời điểm (trước/sau):**

   | # | Viewport | Theme | Ghi chú |
   |---|---|---|---|
   | 1 | 1280px | dark | Khớp ảnh verify của `44c68ae` |
   | 2 | ≤1000px (dùng đúng 1000px) | dark | Inspector thành drawer overlay ở ≤1180px — kiểm tra cả trạng thái drawer đóng và mở |
   | 3 | 1280px | light | Chỉ có nghĩa SAU khi cụm light (bước 5.19, 6.25, §3.2 T1–T4) đã land |
   | 4 | ≤1000px (1000px) | light | Tổ hợp dễ vỡ nhất: responsive + light cùng lúc |

4. **Điều kiện chụp nhất quán:** cùng một server core + cùng dữ liệu
   nhóm mẫu (một nhóm có chief được chỉ định, ≥3 thành viên, có ít nhất
   một DM handoff và một plan đang chạy) cho cả trước/sau; cùng trạng
   thái stream (chụp khi stream đã settle, không chụp giữa chừng trừ
   khi chủ đích kiểm tra trạng thái live của PlanCard/Thoughts).
5. **Nơi lưu (đề xuất, integrator/Son chốt):** một thư mục baseline duy
   nhất trong repo, đặt tên theo viewport+theme, kèm ghi chú commit hash
   tại thời điểm chụp trong cùng thư mục. Không rải ảnh vào thư mục tour
   hay research notes — baseline phải tìm lại được bằng một đường dẫn
   duy nhất.
6. **Tiêu chí dùng baseline:** sau mỗi đợt merge group UI tiếp theo,
   chụp lại đúng 4 tổ hợp và diff bằng mắt với baseline; khác biệt phải
   truy được về một branch/patch cụ thể, nếu không thì coi là regression
   và dừng merge tiếp.

---

## Phụ lục — Inventory branch đã kiểm chứng (rút gọn)

Nguồn: `git log`/`git diff` trên `origin/main` (`44c68ae`), 2026-10-23.
`REPORT-*.md` của từng worker nằm ở gốc worktree tương ứng
(`~/workspace/wt-gui-*/`), không nằm trong các branch này ngoài các file
REPORT đã commit kèm — integrator đọc REPORT trước khi merge branch đó.

| Branch | Commit trên main | File sản phẩm chính |
|---|---|---|
| gui-tests-runner | 1 | package.json, vitest.config.ts |
| gui-tests-botgroups | 2 (gồm runner) | src/lib/botGroups.test.ts |
| gui-tests-mention | 2 (gồm runner) | GroupMessageParts.test.ts, slashCommands.test.ts |
| gui-composer-audience | 1 | src/lib/groupAudience.ts (mới) |
| gui-composer-slash | 1 | src/lib/slashCommands.ts |
| gui-composer-mention | 1 | src/components/GroupMessageParts.tsx |
| gui-create-chief | 1 | src/components/group-create/ChiefPicker.tsx (mới) |
| gui-create-preview | 1 | src/components/group-create/GroupCreatePreview.tsx (mới) |
| gui-create-wizard | 3 (gồm chief+preview) | BotGroupManager.tsx + 2 file trên |
| gui-dm-status | 1 | src/components/DmStatusPill.tsx (mới) |
| gui-dm-css | 1 | src/components/DmHandoffCard.css (mới) |
| gui-dm-card | 3 (gồm status+css) | DmHandoffCard.tsx + 2 file trên |
| gui-empty-boomi | 1 | src/components/BoomiEmptyState.tsx |
| gui-empty-onboarding | 2 (gồm boomi) | + src/components/GroupOnboardingEmpty.tsx (mới) |
| gui-empty-plain | 1 | src/components/EmptyState.tsx |
| gui-manage-settings-file | 1 | src/components/GroupSettingsModal.tsx (mới) |
| gui-manage-list | 2 (gồm settings-file) | BotGroupManager.tsx (GroupListView) + modal |
| gui-manage-detail | 2 (gồm settings-file) | BotGroupManager.tsx (GroupDetailView) + modal |
| gui-sidebar-avatar | 1 | BotGroupManager.tsx (MemberAvatarStack) |
| gui-sidebar-tsx | 1 | src/components/Sidebar.tsx |
| gui-sidebar-css | 1 | src/components/Sidebar.css |
| gui-light-sidebar | 1 | src/components/Sidebar.css |
| gui-light-effects | 1 | src/styles/effects.css |
| gui-perf-avatar | 1 | src/components/BotAvatar.tsx |
| gui-stream-plan | 1 | src/components/PlanCard.tsx |
| gui-stream-thoughts | 1 | src/components/Thoughts.tsx |
| gui-a11y-css | 1 | src/styles/accessibility.css |
| gui-a11y-mention | 1 | src/components/GroupMessageParts.tsx |
| gui-responsive-css | 1 | src/styles/responsive.css |
| gui-a11y-dialogs, gui-perf-sidebar, gui-responsive-manager, gui-responsive-sidebar, gui-visual-audit, gui-visual-checklist | 0 | — (chưa có công việc tại thời điểm viết) |
