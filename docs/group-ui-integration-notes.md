# 🗂️ Group UI — Integration Notes (fan-out đợt 2026-10-23) — BẢN CHỐT ĐỢT 1

<img alt="Status: completed record" src="https://img.shields.io/badge/status-completed%20record-2ea44f" />

> [!NOTE]
> **Completed programme record.** This document is the closed record of wave 1 of the group-UI programme (the 2026-10-23 fan-out, integrated on the main branch). It is kept as the record of that wave and is no longer a live merge guide.

> [!IMPORTANT]
> **TRẠNG THÁI: ĐÃ ĐÓNG — đợt 1.**
> Đợt fan-out Group UI ngày 2026-10-23 đã tích hợp xong trên nhánh chính: **36/39 branch `worker/gui-*` đã vào main**; 3 branch
> manage (`worker/gui-manage-list`, `worker/gui-manage-detail`,
> `worker/gui-manage-settings-file`) **hoãn theo lệnh của Son lúc
> 02:30 cùng ngày** (tích hợp các cụm khác trước, cụm quản lý nhóm để
> sau) và giữ nguyên chờ quyết định — xem §4.1.
>
> Tài liệu này từ nay là **hồ sơ của đợt 1**, không còn là hướng dẫn
> merge đang sống. Bản gốc trước tích hợp (thứ tự merge đề xuất, patch
> nợ dạng chỉ dẫn) nằm trong lịch sử git của chính file này. Mọi mục
> trong bản chốt này đều đã đối chiếu bằng `git log` / `git cat-file`
> trên repo tại thời điểm chốt.
>
> Changelog hướng người dùng của toàn chương trình group UI nằm ở
> `docs/group-ui-changelog.md`. Repo: `TheOwlOps/Boom`, frontend ở
> `boom-desktop/`. Base của đợt fan-out: commit group chat thành team workspace trên nhánh chính.

---

## 1. Nguyên tắc tích hợp (giữ nguyên văn — hồ sơ + dùng lại cho đợt 2)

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
   | `worker/gui-create-wizard` (3 commit) | `worker/gui-create-chief` + `worker/gui-create-preview` | wizard chứa ChiefPicker, GroupCreatePreview, wizard |
   | `worker/gui-dm-card` (3 commit) | `worker/gui-dm-status` + `worker/gui-dm-css` | dm-card chứa DmStatusPill, DmHandoffCard.css, DmHandoffCard wiring |
   | `worker/gui-tests-botgroups` (2 commit) | `worker/gui-tests-runner` | chứa vitest runner + 40 test botGroups |
   | `worker/gui-tests-mention` (2 commit) | `worker/gui-tests-runner` | chứa vitest runner + 41 test mention/slash |
   | `worker/gui-manage-list` (2 commit) | `worker/gui-manage-settings-file` | chứa GroupSettingsModal + commit GroupListView |
   | `worker/gui-manage-detail` (2 commit) | `worker/gui-manage-settings-file` | chứa GroupSettingsModal + commit GroupDetailView |
   | `worker/gui-empty-onboarding` (2 commit tính cả base) | `worker/gui-empty-boomi` | chứa BoomiEmptyState + GroupOnboardingEmpty |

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

5. **Branch rỗng tại thời điểm viết tài liệu gốc** (0 commit trên
   `origin/main`, kiểm chứng bằng `git rev-list --count`): `gui-a11y-dialogs`,
   `gui-perf-sidebar`, `gui-responsive-manager`, `gui-responsive-sidebar`,
   `gui-visual-audit`, `gui-visual-checklist`. Merge chúng là no-op —
   integrator bỏ qua; nếu sau này chúng có commit, đối chiếu lại theo
   nguyên tắc ở §1. (Lưu ý: các branch này có thể được worker khác lấp
   đầy SAU khi tài liệu gốc được viết — luôn kiểm tra lại số commit
   trước khi merge.)

> **Kết §1 (bổ sung khi chốt):** thực tế đợt 1 đã tuân thủ các nguyên
> tắc trên — merge tuần tự, tsc sau mỗi branch, và các cảnh báo dedupe
> đối với branch stacked ở mục 3 đã được xử lý đúng như cảnh báo (không
> branch gốc nào của một branch stacked bị merge lại).

---

## 2. Thứ tự ĐÃ LAND thật (thay cho thứ tự đề xuất của bản gốc)

Dãy dưới đây là thứ tự tích hợp đã xảy ra trên nhánh chính, trích từ
`git log` (chỉ liệt kê các mốc tích hợp + commit chốt;
các commit gốc của worker nằm xen kẽ trong cùng khoảng và đều là ancestor của commit chốt đợt 1):

| Thứ tự | Nội dung |
|---|---|
| Nền | Group chat thành team workspace (base của toàn bộ đợt fan-out) |
| 1 | Test infra — vitest runner + npm test script (`worker/gui-tests-runner`) |
| 2 | Unit test botGroups — parseGroup/findMentions, 40 case |
| 3 | Slash command parser lib cho group composer |
| 4 | Group audience lib — tin nhắn nhóm chạm tới ai |
| 5 | Unit test mention + slash — 41 case, suite 81/81 |
| 6 | DM handoff card rebuild — status pill + CSS co-located (stacked: dm-status, dm-css) |
| 7 | Xoá block DM handoff CSS cũ khỏi teamchat.css (style đã chuyển sang DmHandoffCard.css) |
| 8 | Group create wizard — chief picker + live team preview (stacked: create-chief, create-preview) |
| 9 | Group onboarding empty state (stacked: empty-boomi) |
| 10 | Plain empty state polish |
| 11 | BotGroupManager section — sidebar-avatar (MemberAvatarStack) |
| 12 | Modal focus trap + focus restore trong ModalShell (a11y-dialogs; hunk NewGroupModal được wizard thay thế) |
| 13 | Responsive modal shell + wizard header (responsive-manager; giữ cấu trúc wizard, port class responsive) |
| 14 | GroupMessageParts — composer-mention |
| 15 | GroupMessageParts — a11y-mention |
| 16 | GroupMessageParts — perf-mention |
| 17 | perf-avatar |
| 18 | sidebar-tsx |
| 19 | sidebar-css |
| 20 | Memoized GroupRow + hoisted render constants (perf-sidebar; resolve conflict theo REPORT của branch) |
| 21 | light-sidebar |
| 22 | responsive-sidebar |
| 23 | Wire avatar grid + chief marker vào sidebar group rows và group header stack |
| 24 | a11y-css |
| 25 | responsive-css |
| 26 | light-effects |
| 27 | light-polish |
| 28 | stream-plan (PlanCard) |
| 29 | stream-thoughts (Thoughts) |
| 30 | stream-thinking (báo cáo audit BotThinking — xem §4.3) |
| 31 | Docs — visual-audit |
| 32 | Docs — visual-handoff (chính tài liệu này ở bản gốc) |
| 33 | Docs — visual-checklist |
| 34 | **Wire toàn bộ lib fan-out vào bề mặt thật** — xem §3 (audience hint, combobox, onboarding, wizard keys, định danh bot_id, PlanStep blocked, /help theo context, theme cold start, dọn code chết, locales 865×8) |
| 35 (đợt 1b) | `DELETE /api/bot-groups/{id}/messages` — /new và /clear xoá history thật phía server |

**3 branch KHÔNG land (hoãn, giữ nguyên chờ quyết định — §4.1):**
`worker/gui-manage-list`, `worker/gui-manage-detail`,
`worker/gui-manage-settings-file`.

**Kết quả kiểm chứng của đợt tích hợp (theo ghi nhận tích hợp):**
tsc sạch; test frontend 81/81 (40 botGroups + 41 mention/slash);
vite build OK; suite Rust 1232 pass / 5 fail (5 ca skills là artifact
của layout integ-target, không phải regression của đợt này); chụp màn
hình đạt ở workspace, onboarding rỗng, mention/audience và wizard 4
bước — nhưng xem §5 về baseline.

---

## 3. Trạng thái từng patch nợ ở file cấm (đối chiếu khi chốt đợt 1)

Đây là phần thay cho danh sách "patch còn nợ" của bản gốc. Trạng thái
đối chiếu trực tiếp với code/`git log` khi chốt.

| Patch (theo bản gốc) | Trạng thái | Bằng chứng |
|---|---|---|
| §3.1 Wire `groupAudience` vào GroupChatView (hint trên composer: fan-out / mentions / chief routing + cảnh báo mention bị bỏ qua) | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1 (lib `groupAudience` và bản wire của nó) |
| §3.1 Slash theo context cho `/help` (chỉ liệt kê lệnh group) | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1 + lib slash theo context (§2 #3) |
| §3.1 Combobox wiring (aria-controls/activedescendant, dùng chung helper filter+clamp với dropdown) | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1; helper ở §2 #14, #15 |
| §3.1 Wire `GroupOnboardingEmpty` làm empty state của group (kèm sample prompt) | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1; component ở §2 #9 |
| §3.1 GCV-1…GCV-9 — **phía component** (PlanCard `blocked`, Thoughts narration, thay vai trò của BotThinking) | ✅ ĐÃ LÀM PHÍA COMPONENT | PlanCard (§2 #28); Thoughts (§2 #29); audit/khuyến nghị BotThinking (§2 #30), xoá thật ở commit tích hợp cuối đợt 1 |
| §3.1 GCV-1…GCV-9 — **phía dữ liệu** (plan/narration bền qua reload) | ❌ CHƯA LÀM — nợ đợt 2 | `GroupMessage` trong `boom-desktop/src/lib/botGroups.ts` khi chốt đợt 1 vẫn chỉ có `id, bot_id, bot_name, text, created_at, reactions, images?` — chưa có field `plan`/`narration` (đã grep đối chiếu khi chốt). Reload vẫn mất plan/narration của lượt group. |
| §3.2 Xoá block DM cũ trong teamchat.css | ✅ ĐÃ LÀM | Commit xoá block DM cũ (§2 #7) |
| §3.2 Block light T1–T4 cho teamchat | 🔶 MỘT PHẦN | Cụm light đã land qua light-sidebar (§2 #21), light-effects (§2 #26), light-polish (§2 #27) + sửa theme áp ngay ở cold start trong commit tích hợp cuối đợt 1. Phần T1–T4 riêng của teamchat.css chưa được đối chiếu dứt điểm từng mục T khi chốt — **không ghi ✅**; đợt 2 đối chiếu lại từng T. |
| §3.3 Preview endpoint nhẹ thay `getGroupPreview` | ❌ CHƯA LÀM — nợ đợt 2 (backend + client) | `getGroupPreview` khi chốt đợt 1 (`botGroups.ts`) vẫn gọi detail full history rồi lấy tin cuối. |
| §3.3 Field `plan`/`narration` cho `GroupMessage` | ❌ CHƯA LÀM — nợ đợt 2 | Như hàng GCV phía dữ liệu ở trên; cùng một việc. |
| §3.4 Thêm key locales create/onboard/planBlocked/audience (+ wizard step keys) | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1 — locales đạt **865 key × 8 parity** (đã đếm lại cả 8 file khi chốt: de/en/es/fr/ja/ko/vi/zh đều 865) |
| §3.4 Xoá 6 key mồ côi (`group.mentionHint`, `group.quickActions`, `sidebar.noGroups`, `sidebar.createBotAria`, `sidebar.newBotAria`, `sidebar.enterToCreate`) | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1 — đã kiểm lại trên `en.json` khi chốt: cả 6 key đều vắng mặt |
| §3.4 Sửa `group.lastActive` ở 7 locale | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1 |
| §3.4 Thêm `dm.loadFailed` / `dm.notFound` | ⏸ **KHÔNG THÊM — quyết định đã chốt: không thêm** | Khi chốt đợt 1, section `dm` trong `en.json` vẫn không có hai key này (đã kiểm). DmHandoffCard né key riêng: dùng icon + `role=alert` + `common.retry`. Ghi thành quyết định đã chốt, không để dạng "đang thiếu". (Lưu ý phân biệt: `group.loadFailed` / `group.notFound` là key khác, có tồn tại, không thuộc quyết định này.) |
| (phát sinh trong commit tích hợp cuối đợt 1) Định danh user trong group thôi bám chuỗi hiển thị `"You"` | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1 — nhận diện bằng `bot_id` |
| (phát sinh trong commit tích hợp cuối đợt 1) Wizard: step keys riêng + clear-selection + no-matches | ✅ ĐÃ LÀM | Commit tích hợp cuối đợt 1; wizard gốc ở §2 #8 |

---

## 4. Trạng thái 4 quyết định §4 của bản gốc

### 4.1 BotGroupManager: remount hay xoá? — ⏳ CÒN MỞ (việc trung tâm của đợt 2)

Son chốt ngày 2026-10-23 ~02:30: **tích hợp các cụm khác trước, cụm
quản lý nhóm để sau.** Theo đó 3 branch manage
(`worker/gui-manage-list`, `worker/gui-manage-detail`,
`worker/gui-manage-settings-file`) giữ nguyên, chưa merge.

Sự thật khi chốt đợt 1 (đã đối chiếu): default export
`BotGroupManager` **không được mount ở đâu** — `App.tsx` chỉ import
`NewGroupModal` từ file này; `GroupChatView.tsx`, `Sidebar.tsx` và
`GroupOnboardingEmpty.tsx` chỉ import các named export
(`DeleteGroupModal`, `MemberAvatarStack`). Để bề mặt quản lý lơ lửng
vẫn là phương án tệ nhất theo nguyên tắc "No decorative code"; quyết
định remount-vào-bề-mặt-thật hay xoá-hẳn thuộc về Son/integrator đợt 2.

**Phát sinh liên quan — `components/GroupManager.tsx` (quản lý kênh):**
cùng cảnh chưa có bề mặt chạy thật. Import chết của nó trong
SettingsModal + docstring cũ đã được dọn ở commit tích hợp cuối đợt 1, nhưng file
component vẫn còn trong cây. Quyết định xoá hẳn hay gắn lại section
thật đang mở, gộp chung vào quyết định quản lý ở đợt 2.

### 4.2 Rename nhóm cần backend API — ⏳ CÒN MỞ

Khi chốt đợt 1 vẫn **không có API rename nhóm ở bất kỳ tầng nào** (đã
grep đối chiếu `botGroups.ts` và route `bot_groups.rs` khi chốt: không
có hàm/endpoint rename). UI rename sẽ là giả — đợt 1 cố ý không làm.
Việc này phụ thuộc/kèm quyết định 4.1; muốn làm phải có việc backend
riêng (endpoint + client + UI), không giả lập ở client.

### 4.3 BotThinking mồ côi — ✅ ĐÃ QUYẾT = XOÁ

`BotThinking` (component mồ côi, status line bịa xoay vòng không gắn
trạng thái stream thật) đã bị **xoá ở commit tích hợp cuối đợt 1**, cùng `lib/useTheme`
và 3 selector chết của grokchat. Khi chốt đợt 1 không còn file
`BotThinking` và không còn tham chiếu nào trong `boom-desktop/src/`
(đã kiểm khi chốt). Vai trò hiển thị trạng thái do PlanCard/Thoughts
thật đảm nhiệm (§2 #28, #29).

### 4.4 `/new` giả + `/help` sai — ✅ ĐÃ QUYẾT = LÀM THẬT

- `/help` trong group chỉ liệt kê lệnh đúng context group: wire ở
  commit tích hợp cuối đợt 1 trên lib slash theo context (§2 #3).
- `/new` và `/clear` giờ **xoá history thật phía server**:
  `DELETE /api/bot-groups/{id}/messages` ở đợt 1b —
  storage `clear_messages` trên cả hai backend, dọn kèm reactions và
  ảnh đính kèm, có test storage phủ nhóm còn nguyên / history mất /
  nhóm lạ. Trước đó hai lệnh này chỉ `setMessages([])` ở client và
  history quay lại sau reload — giới hạn đó đã đóng.

---

## 5. Screenshot baseline — quy trình giữ nguyên, trạng thái: CHƯA CHỐT

**Trạng thái khi đóng đợt 1:** ảnh verify trong lúc tích hợp (1280px +
1000px; workspace, onboarding rỗng, mention/audience, wizard 4 bước)
đã được chụp và đạt, nhưng **chưa được lưu thành baseline trong
repo** theo ma trận 4 tổ hợp dưới đây. **Không được ghi là đã có
baseline.** Đợt 2 phải hoàn thành mục này.

**Repo không có screenshot baseline nào cho group UI** (các thư mục
`evals/*/results/baseline-*` là baseline của eval nghiên cứu/trình
duyệt, không phải ảnh UI). Quy trình lập baseline (giữ nguyên từ bản
gốc):

1. **Thời điểm:** chụp "trước" ngay trên nhánh chính (trước merge
   đầu tiên của đợt này) và "sau" khi đã merge hết. Bỏ qua ảnh "trước"
   là mất khả năng phân biệt regression do đợt này gây ra với lỗi có sẵn.
2. **Bề mặt:** `GroupChatView` là bề mặt chính.
3. **Ma trận tối thiểu — 4 tổ hợp cho mỗi thời điểm (trước/sau):**

   | # | Viewport | Theme | Ghi chú |
   |---|---|---|---|
   | 1 | 1280px | dark | Khớp ảnh verify trước đợt fan-out |
   | 2 | ≤1000px (dùng đúng 1000px) | dark | Inspector thành drawer overlay ở ≤1180px — kiểm tra cả trạng thái drawer đóng và mở |
   | 3 | 1280px | light | Chỉ có nghĩa SAU khi cụm light đã land |
   | 4 | ≤1000px (1000px) | light | Tổ hợp dễ vỡ nhất: responsive + light cùng lúc |

4. **Điều kiện chụp nhất quán:** cùng một server core + cùng dữ liệu
   nhóm mẫu (một nhóm có chief được chỉ định, ≥3 thành viên, có ít nhất
   một DM handoff và một plan đang chạy) cho cả trước/sau; cùng trạng
   thái stream (chụp khi stream đã settle, không chụp giữa chừng trừ
   khi chủ đích kiểm tra trạng thái live của PlanCard/Thoughts).
5. **Nơi lưu (đề xuất, integrator/Son chốt):** một thư mục baseline duy
   nhất trong repo, đặt tên theo viewport+theme, kèm ghi chú về thời điểm chụp trong cùng thư mục. Không rải ảnh vào thư mục tour
   hay research notes — baseline phải tìm lại được bằng một đường dẫn
   duy nhất.
6. **Tiêu chí dùng baseline:** sau mỗi đợt merge group UI tiếp theo,
   chụp lại đúng 4 tổ hợp và diff bằng mắt với baseline; khác biệt phải
   truy được về một branch/patch cụ thể, nếu không thì coi là regression
   và dừng merge tiếp.

---

## Phụ lục — Inventory branch đã kiểm chứng (rút gọn, giữ nguyên)

Nguồn: `git log`/`git diff` trên `origin/main`, 2026-10-23.
`REPORT-*.md` của từng worker nằm ở gốc worktree tương ứng
(`~/workspace/wt-gui-*/`), không nằm trong các branch này ngoài các file
REPORT đã commit kèm — integrator đọc REPORT trước khi merge branch đó.
Cột "landed ở" trỏ về bảng thứ tự đã land ở §2 của bản chốt này.

| Branch | Số commit trên main | File sản phẩm chính | Landed ở |
|---|---|---|---|
| gui-tests-runner | 1 | package.json, vitest.config.ts | §2 #1 |
| gui-tests-botgroups | 2 (gồm runner) | src/lib/botGroups.test.ts | §2 #2 |
| gui-tests-mention | 2 (gồm runner) | GroupMessageParts.test.ts, slashCommands.test.ts | §2 #5 |
| gui-composer-audience | 1 | src/lib/groupAudience.ts (mới) | §2 #4, wire ở commit tích hợp cuối đợt 1 |
| gui-composer-slash | 1 | src/lib/slashCommands.ts | §2 #3, wire ở commit tích hợp cuối đợt 1 |
| gui-composer-mention | 1 | src/components/GroupMessageParts.tsx | §2 #14 |
| gui-create-chief | 1 | src/components/group-create/ChiefPicker.tsx (mới) | qua gui-create-wizard (§2 #8) |
| gui-create-preview | 1 | src/components/group-create/GroupCreatePreview.tsx (mới) | qua gui-create-wizard (§2 #8) |
| gui-create-wizard | 3 (gồm chief+preview) | BotGroupManager.tsx + 2 file trên | §2 #8 |
| gui-dm-status | 1 | src/components/DmStatusPill.tsx (mới) | qua gui-dm-card (§2 #6) |
| gui-dm-css | 1 | src/components/DmHandoffCard.css (mới) | qua gui-dm-card (§2 #6) |
| gui-dm-card | 3 (gồm status+css) | DmHandoffCard.tsx + 2 file trên | §2 #6 |
| gui-empty-boomi | 1 | src/components/BoomiEmptyState.tsx | qua gui-empty-onboarding (§2 #9) |
| gui-empty-onboarding | 2 (gồm boomi) | + src/components/GroupOnboardingEmpty.tsx (mới) | §2 #9, wire ở commit tích hợp cuối đợt 1 |
| gui-empty-plain | 1 | src/components/EmptyState.tsx | §2 #10 |
| gui-manage-settings-file | 1 | src/components/GroupSettingsModal.tsx (mới) | **HOÃN — chưa land (§4.1)** |
| gui-manage-list | 2 (gồm settings-file) | BotGroupManager.tsx (GroupListView) + modal | **HOÃN — chưa land (§4.1)** |
| gui-manage-detail | 2 (gồm settings-file) | BotGroupManager.tsx (GroupDetailView) + modal | **HOÃN — chưa land (§4.1)** |
| gui-sidebar-avatar | 1 | BotGroupManager.tsx (MemberAvatarStack) | §2 #11 |
| gui-sidebar-tsx | 1 | src/components/Sidebar.tsx | §2 #18 |
| gui-sidebar-css | 1 | src/components/Sidebar.css | §2 #19 |
| gui-light-sidebar | 1 | src/components/Sidebar.css | §2 #21 |
| gui-light-effects | 1 | src/styles/effects.css | §2 #26 |
| gui-perf-avatar | 1 | src/components/BotAvatar.tsx | §2 #17 |
| gui-stream-plan | 1 | src/components/PlanCard.tsx | §2 #28 |
| gui-stream-thoughts | 1 | src/components/Thoughts.tsx | §2 #29 |
| gui-a11y-css | 1 | src/styles/accessibility.css | §2 #24 |
| gui-a11y-mention | 1 | src/components/GroupMessageParts.tsx | §2 #15, wire ở commit tích hợp cuối đợt 1 |
| gui-responsive-css | 1 | src/styles/responsive.css | §2 #25 |
| gui-a11y-dialogs, gui-perf-sidebar, gui-responsive-manager, gui-responsive-sidebar, gui-visual-audit, gui-visual-checklist | 0 tại thời điểm viết bản gốc | — | đều đã land trong đợt (xem §2 #12, #13, #20, #22, #31, #33 tương ứng) |

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Boom README</a></sub></p>
