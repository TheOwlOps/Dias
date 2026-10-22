# REPORT — Tests wizard + onboarding (cụm 6, Group UI đợt 2)

- **Vai trò / lát:** worker code `tests-wizard-onboarding` — lát 4+5 của thiết kế `worker/w2-tests-design:REPORT-tests-design.md` (§4a wizard + §4b onboarding).
- **Base:** `main @190a48f` — worktree `~/workspace/wt-w2-tests-wizard-onboarding`, branch `worker/w2-tests-wizard-onboarding`. Không push, không merge, không sửa cây main.

## Đã làm

### 1. Tách hàm thuần tối thiểu (§4a) — `boom-desktop/src/lib/groupWizard.ts` (mới)
- `GROUP_MIN_MEMBERS = 2`, `GROUP_MAX_MEMBERS = 6`.
- `groupWizardValidity({step, name, selected, chiefId})` trả đủ 6 field `membersValid / nameValid / chiefValid / atCap / canProceed / canSubmit`, biểu thức chép nguyên văn từ inline cũ (members 2–6, name trim, chief `!== null && selected.includes(chiefId)`, `atCap = length >= 6`, `canProceed` theo step 0/1/2 else `false`, `canSubmit = members && name && chief`).
- Không tách: `toggle()` (cap guard + header `/6` giữ nguyên literal), chief-invariant effect, `goNext()` — đúng ranh giới thiết kế.

### 2. `boom-desktop/src/components/BotGroupManager.tsx` — chỉ NewGroupModal
- Diff: **+3 / −7 dòng, 2 hunk**: (a) thêm 1 import `groupWizardValidity` từ `../lib/groupWizard`; (b) thay 7 dòng định nghĩa inline validity (dòng 238–244 cũ) bằng 2 dòng destructure gọi hàm mới.
- Giữ nguyên 100% call-site (`atCap`, `nameValid`, `canProceed`, `canSubmit` dùng y cũ; `membersValid`/`chiefValid` vẫn destructure đủ theo thiết kế dù chỉ dùng nội bộ trước đây) và hành vi.
- **Không đụng** default export / `GroupListView` / `GroupDetailView` / `GroupSettingsModal`, không đụng `components/GroupManager.tsx`.

### 3. `boom-desktop/src/lib/groupWizard.test.ts` (mới) — 22 case WZ-01..WZ-22
- Đúng ma trận §4a: biên members 1/2/6/7 (+0, +5 atCap), name trim (`""`/`"   "`/`" Team "`), chief null/thuộc/stale, `canProceed` cô lập theo step 0/1/2 + step 3/4 luôn `false` + loop phủ định WZ-18, `canSubmit` độc lập step (WZ-20) + loop hỏng-từng-field WZ-21, trùng id không dedupe (WZ-22). Case chuẩn assert `toEqual` toàn object; hằng số 2/6 assert trong WZ-03/WZ-04.

### 4. `boom-desktop/src/components/GroupOnboardingEmpty.test.tsx` (mới) — 20 case GO-01..GO-20
- SSR bằng `renderToStaticMarkup` (node env, không provider — `t()` trả key), đúng §4b; **không tách hàm chọn variant, không sửa component**.
- Phủ: title/description theo variant, CTA ẩn khi thiếu callback + secondary sống độc lập, animation `boomi-waving.mp4` (empty-chat) / `boomi-sleeping.mp4` (còn lại), progress `{count}` replace toàn cục / append ` {botCount}/2` / không note → không progress, members + chief line (chief stale ẩn), samples gate (variant + callback + list rỗng, `samplesNote` chết theo gate), steps `<ol>` / rỗng, quirk `showMembers` không gate variant + progress vẫn gate (GO-20).
- Chain import SSR chạy thẳng, **không cần fallback `vi.mock("../BotGroupManager")`** của §4.2.

## Kiểm chứng (số thật, chạy trong worktree, node_modules symlink từ cây main)

- `npx tsc --noEmit` — **sạch, exit 0**, không output lỗi.
- `npm test` (`vitest run`) — **toàn suite xanh: 5 test files passed, 123 tests passed** (81 cũ nguyên trạng: botGroups 40 + GroupMessageParts 26 + slashCommands 15; mới: groupWizard 22 + GroupOnboardingEmpty 20). Thời gian vitest ~30s.
- `git diff` BotGroupManager: chỉ 2 hunk trong `NewGroupModal` như trên; không sửa `vitest.config.ts`, không thêm dependency.

## Ngoài phạm vi / residual
- Click behaviour của onboarding (chip → `onSamplePrompt`, CTA → callback) không kiểm được bằng SSR — giữ nguyên ghi nhận của thiết kế §4b, không đổi hạ tầng.
