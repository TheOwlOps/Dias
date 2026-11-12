# Group UI — Integration Notes (fan-out đợt 2026-10-23) — BẢN CHỐT ĐỢT 1

> **TRẠNG THÁI: ĐÃ ĐÓNG — đợt 1.**
> Đợt fan-out Group UI ngày 2026-10-23 đã tích hợp xong trên `main`
> tại `190a48f`: **36/39 branch `worker/gui-*` đã vào main**; 3 branch
> manage (`worker/gui-manage-list`, `worker/gui-manage-detail`,
> `worker/gui-manage-settings-file`) **hoãn theo lệnh của Son lúc
> 02:30 cùng ngày** (tích hợp các cụm khác trước, cụm quản lý nhóm để
> sau) và giữ nguyên chờ quyết định — xem §4.1.
>
> Tài liệu này từ nay là **hồ sơ của đợt 1**, không còn là hướng dẫn
> merge đang sống. Bản gốc trước tích hợp (thứ tự merge đề xuất, patch
> nợ dạng chỉ dẫn) nằm trong lịch sử git của chính file này. Mọi hash
> trong bản chốt này đều đã đối chiếu bằng `git log` / `git cat-file`
> trên repo tại thời điểm chốt; hash không tồn tại trong repo không
> được ghi vào đây.
>
> Changelog hướng người dùng của toàn chương trình group UI nằm ở
> `docs/group-ui-changelog.md`. Repo: `TheOwlOps/Boom`, frontend ở
> `boom-desktop/`. Base của đợt fan-out: `44c68ae` (group chat thành
> team workspace).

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

Dãy dưới đây là thứ tự tích hợp đã xảy ra trên `main`, trích từ
`git log` (chỉ liệt kê các commit `integrate(gui):` mốc + commit chốt;
các commit gốc của worker nằm xen kẽ trong cùng khoảng và đều là
ancestor của `190a48f`):

| Thứ tự | Commit | Nội dung |
|---|---|---|
| Nền | `44c68ae` | Group chat thành team workspace (base của toàn bộ đợt fan-out) |
| 1 | `ccbdfde` | Test infra — vitest runner + npm test script (`worker/gui-tests-runner`) |
| 2 | `c2f27ce` | Unit test botGroups — parseGroup/findMentions, 40 case |
| 3 | `29fb7d4` | Slash command parser lib cho group composer |
| 4 | `b9f8370` | Group audience lib — tin nhắn nhóm chạm tới ai |
| 5 | `92cc19d` | Unit test mention + slash — 41 case, suite 81/81 |
| 6 | `3326145` | DM handoff card rebuild — status pill + CSS co-located (stacked: dm-status, dm-css) |
| 7 | `913d499` | Xoá block DM handoff CSS cũ khỏi teamchat.css (style đã chuyển sang DmHandoffCard.css) |
| 8 | `88b122e` | Group create wizard — chief picker + live team preview (stacked: create-chief, create-preview) |
| 9 | `4871ea7` | Group onboarding empty state (stacked: empty-boomi) |
| 10 | `f4b1a6e` | Plain empty state polish |
| 11 | `5316956` | BotGroupManager section — sidebar-avatar (MemberAvatarStack) |
| 12 | `e48160e` | Modal focus trap + focus restore trong ModalShell (a11y-dialogs; hunk NewGroupModal được wizard thay thế) |
| 13 | `321844e` | Responsive modal shell + wizard header (responsive-manager; giữ cấu trúc wizard, port class responsive) |
| 14 | `2b660f3` | GroupMessageParts — composer-mention |
| 15 | `ae33af3` | GroupMessageParts — a11y-mention |
| 16 | `a7a13c2` | GroupMessageParts — perf-mention |
| 17 | `6163707` | perf-avatar |
| 18 | `9eb054a` | sidebar-tsx |
| 19 | `3412b8a` | sidebar-css |
| 20 | `1c48103` | Memoized GroupRow + hoisted render constants (perf-sidebar; resolve conflict theo REPORT của branch) |
| 21 | `1c08248` | light-sidebar |
| 22 | `da59887` | responsive-sidebar |
| 23 | `2212b72` | Wire avatar grid + chief marker vào sidebar group rows và group header stack |
| 24 | `5457b08` | a11y-css |
| 25 | `628f872` | responsive-css |
| 26 | `713d281` | light-effects |
| 27 | `56adc10` | light-polish |
| 28 | `d62633f` | stream-plan (PlanCard) |
| 29 | `517cdc5` | stream-thoughts (Thoughts) |
| 30 | `1ba4a84` | stream-thinking (báo cáo audit BotThinking — xem §4.3) |
| 31 | `e4a52af` | Docs — visual-audit |
| 32 | `e9dfb95` | Docs — visual-handoff (chính tài liệu này ở bản gốc) |
| 33 | `8797d17` | Docs — visual-checklist |
| 34 | `c64bf34` | **Wire toàn bộ lib fan-out vào bề mặt thật** — xem §3 (audience hint, combobox, onboarding, wizard keys, định danh bot_id, PlanStep blocked, /help theo context, theme cold start, dọn code chết, locales 865×8) |
| 35 (đợt 1b) | `190a48f` | `DELETE /api/bot-groups/{id}/messages` — /new và /clear xoá history thật phía server |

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

## 3. Trạng thái từng patch nợ ở file cấm (đối chiếu tại `190a48f`)

Đây là phần thay cho danh sách "patch còn nợ" của bản gốc. Trạng thái
đối chiếu trực tiếp với code/`git log` tại `190a48f` khi chốt.

| Patch (theo bản gốc) | Trạng thái | Bằng chứng |
|---|---|---|
| §3.1 Wire `groupAudience` vào GroupChatView (hint trên composer: fan-out / mentions / chief routing + cảnh báo mention bị bỏ qua) | ✅ ĐÃ LÀM | `c64bf34` (lib gốc: `b0da13b`, bản integrate `b9f8370`) |
| §3.1 Slash theo context cho `/help` (chỉ liệt kê lệnh group) | ✅ ĐÃ LÀM | `c64bf34` + lib slash theo context `3bf0013` / `29fb7d4` |
| §3.1 Combobox wiring (aria-controls/activedescendant, dùng chung helper filter+clamp với dropdown) | ✅ ĐÃ LÀM | `c64bf34`; helper ở `2b660f3` / `ae33af3` |
| §3.1 Wire `GroupOnboardingEmpty` làm empty state của group (kèm sample prompt) | ✅ ĐÃ LÀM | `c64bf34`; component ở `4871ea7` |
| §3.1 GCV-1…GCV-9 — **phía component** (PlanCard `blocked`, Thoughts narration, thay vai trò của BotThinking) | ✅ ĐÃ LÀM PHÍA COMPONENT | PlanCard `d62633f`; Thoughts `517cdc5`; audit/khuyến nghị BotThinking `1ba4a84`, xoá thật ở `c64bf34` |
| §3.1 GCV-1…GCV-9 — **phía dữ liệu** (plan/narration bền qua reload) | ❌ CHƯA LÀM — nợ đợt 2 | `GroupMessage` trong `boom-desktop/src/lib/botGroups.ts` tại `190a48f` vẫn chỉ có `id, bot_id, bot_name, text, created_at, reactions, images?` — chưa có field `plan`/`narration` (đã grep đối chiếu khi chốt). Reload vẫn mất plan/narration của lượt group. |
| §3.2 Xoá block DM cũ trong teamchat.css | ✅ ĐÃ LÀM | `913d499` |
| §3.2 Block light T1–T4 cho teamchat | 🔶 MỘT PHẦN | Cụm light đã land qua `1c08248` (light-sidebar), `713d281` (light-effects), `56adc10` (light-polish) + sửa theme áp ngay ở cold start trong `c64bf34`. Phần T1–T4 riêng của teamchat.css chưa được đối chiếu dứt điểm từng mục T khi chốt — **không ghi ✅**; đợt 2 đối chiếu lại từng T. |
| §3.3 Preview endpoint nhẹ thay `getGroupPreview` | ❌ CHƯA LÀM — nợ đợt 2 (backend + client) | `getGroupPreview` tại `190a48f` (`botGroups.ts:495`) vẫn gọi detail full history rồi lấy tin cuối. |
| §3.3 Field `plan`/`narration` cho `GroupMessage` | ❌ CHƯA LÀM — nợ đợt 2 | Như hàng GCV phía dữ liệu ở trên; cùng một việc. |
| §3.4 Thêm key locales create/onboard/planBlocked/audience (+ wizard step keys) | ✅ ĐÃ LÀM | `c64bf34` — locales đạt **865 key × 8 parity** (đã đếm lại cả 8 file tại `190a48f`: de/en/es/fr/ja/ko/vi/zh đều 865) |
| §3.4 Xoá 6 key mồ côi (`group.mentionHint`, `group.quickActions`, `sidebar.noGroups`, `sidebar.createBotAria`, `sidebar.newBotAria`, `sidebar.enterToCreate`) | ✅ ĐÃ LÀM | `c64bf34` — đã kiểm lại trên `en.json` tại `190a48f`: cả 6 key đều vắng mặt |
| §3.4 Sửa `group.lastActive` ở 7 locale | ✅ ĐÃ LÀM | `c64bf34` |
| §3.4 Thêm `dm.loadFailed` / `dm.notFound` | ⏸ **KHÔNG THÊM — quyết định đã chốt: không thêm** | Tại `190a48f`, section `dm` trong `en.json` vẫn không có hai key này (đã kiểm). DmHandoffCard né key riêng: dùng icon + `role=alert` + `common.retry`. Ghi thành quyết định đã chốt, không để dạng "đang thiếu". (Lưu ý phân biệt: `group.loadFailed` / `group.notFound` là key khác, có tồn tại, không thuộc quyết định này.) |
| (phát sinh trong `c64bf34`) Định danh user trong group thôi bám chuỗi hiển thị `"You"` | ✅ ĐÃ LÀM | `c64bf34` — nhận diện bằng `bot_id` |
| (phát sinh trong `c64bf34`) Wizard: step keys riêng + clear-selection + no-matches | ✅ ĐÃ LÀM | `c64bf34`; wizard gốc `88b122e` / `0828ac6` |

---

## 4. Trạng thái 4 quyết định §4 của bản gốc

### 4.1 BotGroupManager: remount hay xoá? — ⏳ CÒN MỞ (việc trung tâm của đợt 2)

Son chốt ngày 2026-10-23 ~02:30: **tích hợp các cụm khác trước, cụm
quản lý nhóm để sau.** Theo đó 3 branch manage
(`worker/gui-manage-list`, `worker/gui-manage-detail`,
`worker/gui-manage-settings-file`) giữ nguyên, chưa merge.

Sự thật tại `190a48f` (đã đối chiếu khi chốt): default export
`BotGroupManager` **không được mount ở đâu** — `App.tsx` chỉ import
`NewGroupModal` từ file này; `GroupChatView.tsx`, `Sidebar.tsx` và
`GroupOnboardingEmpty.tsx` chỉ import các named export
(`DeleteGroupModal`, `MemberAvatarStack`). Để bề mặt quản lý lơ lửng
vẫn là phương án tệ nhất theo nguyên tắc "No decorative code"; quyết
định remount-vào-bề-mặt-thật hay xoá-hẳn thuộc về Son/integrator đợt 2.

**Phát sinh liên quan — `components/GroupManager.tsx` (quản lý kênh):**
cùng cảnh chưa có bề mặt chạy thật. Import chết của nó trong
SettingsModal + docstring cũ đã được dọn ở `c64bf34`, nhưng file
component vẫn còn trong cây. Quyết định xoá hẳn hay gắn lại section
thật đang mở, gộp chung vào quyết định quản lý ở đợt 2.

### 4.2 Rename nhóm cần backend API — ⏳ CÒN MỞ

Tại `190a48f` vẫn **không có API rename nhóm ở bất kỳ tầng nào** (đã
grep đối chiếu `botGroups.ts` và route `bot_groups.rs` khi chốt: không
có hàm/endpoint rename). UI rename sẽ là giả — đợt 1 cố ý không làm.
Việc này phụ thuộc/kèm quyết định 4.1; muốn làm phải có việc backend
riêng (endpoint + client + UI), không giả lập ở client.

### 4.3 BotThinking mồ côi — ✅ ĐÃ QUYẾT = XOÁ

`BotThinking` (component mồ côi, status line bịa xoay vòng không gắn
trạng thái stream thật) đã bị **xoá ở `c64bf34`**, cùng `lib/useTheme`
và 3 selector chết của grokchat. Tại `190a48f` không còn file
`BotThinking` và không còn tham chiếu nào trong `boom-desktop/src/`
(đã kiểm khi chốt). Vai trò hiển thị trạng thái do PlanCard/Thoughts
thật đảm nhiệm (`d62633f`, `517cdc5`).

### 4.4 `/new` giả + `/help` sai — ✅ ĐÃ QUYẾT = LÀM THẬT

- `/help` trong group chỉ liệt kê lệnh đúng context group: wire ở
  `c64bf34` trên lib slash theo context (`3bf0013` / `29fb7d4`).
- `/new` và `/clear` giờ **xoá history thật phía server**:
  `DELETE /api/bot-groups/{id}/messages` ở `190a48f` (đợt 1b) —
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

1. **Thời điểm:** chụp "trước" ngay trên `main` ở `44c68ae` (trước merge
   đầu tiên của đợt này) và "sau" khi đã merge hết. Bỏ qua ảnh "trước"
   là mất khả năng phân biệt regression do đợt này gây ra với lỗi có sẵn.
2. **Bề mặt:** `GroupChatView` là bề mặt chính.
3. **Ma trận tối thiểu — 4 tổ hợp cho mỗi thời điểm (trước/sau):**

   | # | Viewport | Theme | Ghi chú |
   |---|---|---|---|
   | 1 | 1280px | dark | Khớp ảnh verify của `44c68ae` |
   | 2 | ≤1000px (dùng đúng 1000px) | dark | Inspector thành drawer overlay ở ≤1180px — kiểm tra cả trạng thái drawer đóng và mở |
   | 3 | 1280px | light | Chỉ có nghĩa SAU khi cụm light đã land |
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

## Phụ lục — Inventory branch đã kiểm chứng (rút gọn, giữ nguyên)

Nguồn: `git log`/`git diff` trên `origin/main` (`44c68ae`), 2026-10-23.
`REPORT-*.md` của từng worker nằm ở gốc worktree tương ứng
(`~/workspace/wt-gui-*/`), không nằm trong các branch này ngoài các file
REPORT đã commit kèm — integrator đọc REPORT trước khi merge branch đó.
Cột "landed ở commit" trỏ về bảng thứ tự đã land ở §2 của bản chốt này.

| Branch | Commit trên main | File sản phẩm chính | Landed ở |
|---|---|---|---|
| gui-tests-runner | 1 | package.json, vitest.config.ts | §2 #1 (`ccbdfde`) |
| gui-tests-botgroups | 2 (gồm runner) | src/lib/botGroups.test.ts | §2 #2 (`c2f27ce`) |
| gui-tests-mention | 2 (gồm runner) | GroupMessageParts.test.ts, slashCommands.test.ts | §2 #5 (`92cc19d`) |
| gui-composer-audience | 1 | src/lib/groupAudience.ts (mới) | §2 #4 (`b9f8370`), wire ở `c64bf34` |
| gui-composer-slash | 1 | src/lib/slashCommands.ts | §2 #3 (`29fb7d4`), wire ở `c64bf34` |
| gui-composer-mention | 1 | src/components/GroupMessageParts.tsx | §2 #14 (`2b660f3`) |
| gui-create-chief | 1 | src/components/group-create/ChiefPicker.tsx (mới) | qua gui-create-wizard (§2 #8) |
| gui-create-preview | 1 | src/components/group-create/GroupCreatePreview.tsx (mới) | qua gui-create-wizard (§2 #8) |
| gui-create-wizard | 3 (gồm chief+preview) | BotGroupManager.tsx + 2 file trên | §2 #8 (`88b122e`) |
| gui-dm-status | 1 | src/components/DmStatusPill.tsx (mới) | qua gui-dm-card (§2 #6) |
| gui-dm-css | 1 | src/components/DmHandoffCard.css (mới) | qua gui-dm-card (§2 #6) |
| gui-dm-card | 3 (gồm status+css) | DmHandoffCard.tsx + 2 file trên | §2 #6 (`3326145`) |
| gui-empty-boomi | 1 | src/components/BoomiEmptyState.tsx | qua gui-empty-onboarding (§2 #9) |
| gui-empty-onboarding | 2 (gồm boomi) | + src/components/GroupOnboardingEmpty.tsx (mới) | §2 #9 (`4871ea7`), wire ở `c64bf34` |
| gui-empty-plain | 1 | src/components/EmptyState.tsx | §2 #10 (`f4b1a6e`) |
| gui-manage-settings-file | 1 | src/components/GroupSettingsModal.tsx (mới) | **HOÃN — chưa land (§4.1)** |
| gui-manage-list | 2 (gồm settings-file) | BotGroupManager.tsx (GroupListView) + modal | **HOÃN — chưa land (§4.1)** |
| gui-manage-detail | 2 (gồm settings-file) | BotGroupManager.tsx (GroupDetailView) + modal | **HOÃN — chưa land (§4.1)** |
| gui-sidebar-avatar | 1 | BotGroupManager.tsx (MemberAvatarStack) | §2 #11 (`5316956`) |
| gui-sidebar-tsx | 1 | src/components/Sidebar.tsx | §2 #18 (`9eb054a`) |
| gui-sidebar-css | 1 | src/components/Sidebar.css | §2 #19 (`3412b8a`) |
| gui-light-sidebar | 1 | src/components/Sidebar.css | §2 #21 (`1c08248`) |
| gui-light-effects | 1 | src/styles/effects.css | §2 #26 (`713d281`) |
| gui-perf-avatar | 1 | src/components/BotAvatar.tsx | §2 #17 (`6163707`) |
| gui-stream-plan | 1 | src/components/PlanCard.tsx | §2 #28 (`d62633f`) |
| gui-stream-thoughts | 1 | src/components/Thoughts.tsx | §2 #29 (`517cdc5`) |
| gui-a11y-css | 1 | src/styles/accessibility.css | §2 #24 (`5457b08`) |
| gui-a11y-mention | 1 | src/components/GroupMessageParts.tsx | §2 #15 (`ae33af3`), wire ở `c64bf34` |
| gui-responsive-css | 1 | src/styles/responsive.css | §2 #25 (`628f872`) |
| gui-a11y-dialogs, gui-perf-sidebar, gui-responsive-manager, gui-responsive-sidebar, gui-visual-audit, gui-visual-checklist | 0 tại thời điểm viết bản gốc | — | đều đã land trong đợt (xem §2 #12, #13, #20, #22, #31, #33 tương ứng) |
