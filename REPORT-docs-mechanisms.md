# REPORT — docs-mechanisms (cụm 8, Group UI đợt 2)

- **Vai:** worker docs. **Chỉ sửa `docs/working-mechanisms.md`** (+ file report này).
- **Base:** `main @ 190a48f`. **Branch:** `worker/w2-docs-mechanisms` (worktree `wt-w2-docs-mechanisms`). Không push/merge, không đụng code, không đụng `BotGroupManager` default export / `components/GroupManager.tsx`.
- **Đề cương nguồn:** `worker/w2-docs-design:REPORT-docs-design.md` §1 (đã đọc trọn §1.0–§1.2 trước khi viết).

## Đã làm

1. **Header / mốc release:** sửa lưu ý phát hành sai (v0.19.8) → restart **v0.1.0 tại `24308f6`** (tag `v0.1.0`). Đã đối chiếu thứ tự bằng `git log --first-parent`: `24308f6` đứng **trước** `44c68ae` (72 commit từ `24308f6` tới `190a48f`), và mọi commit §1–§7 đều là ancestor của `24308f6`. Câu chữ chốt trong tài liệu: §1–§7 thuộc cây v0.1.0; §8 group (`44c68ae`…`190a48f`) đã lên main, **chưa có release nào chứa nó** tính tới `190a48f`. Thêm dòng trỏ sang §8 và `docs/group-ui-integration-notes.md`.
2. **§1 bổ sung:** đoạn JobStore bền qua restart (`91fdd46`, `subjobs.json`, trần 200 job xong, job `running` lúc boot → `interrupted`, không resume) + hàng tương ứng ở bảng tổng (trước đây ghi ⏳).
3. **§3 plan gate → ✅ `21b5775`:** viết lại từ thì tương lai sang trạng thái thật (tiêm lại plan mở trên cả 3 đường lượt, cổng chặn 1 lần đọc lại plan tại thời điểm trả lời, subagent miễn cổng, bước `blocked` hiện trong tiêm lại nhưng không nuôi cổng — đối chiếu commit message + `tools/plan.rs`/`harness/react.rs`). Giới hạn thật giữ nguyên.
4. **§4 cron → ✅ `08a2a9c`** (merge `494b330`): `CronOutcome` trên job (ok/error/busy/skipped, trần excerpt 200 ký tự, lịch sử 20), sàn `every_minutes` = 5 ép 2 tầng, trần 10 job bật/bot, 5 `error` liên tiếp → tự tắt + `disabled_reason`, **`deliver_to`** `"<channel>:<chat_id>"` kiểm lúc thêm + kết quả giao ghi vào outcome (đảo ngược ghi chú cũ "không có deliver_to"). File: `tools/cron.rs`, `server/cron.rs`.
5. **§5 brief → ✅ `88e4671` — kèm sửa thiết kế:** bản ship là brief **theo bot** (`$BOOM_HOME/bots/<bot_id>/BRIEF.md`, tiêm sau khối memory, trần 4.000 ký tự, tool `bot_brief` get/set), **không** phải brief theo workspace như kế hoạch cũ — mục ghi rõ điểm khác này.
6. **§6 goals → ✅ `6cd4a12`:** kho `goals.json` theo bot, 1 goal active/bot ở v1, họ tool thật `goal_set`/`goal_progress`/`goal_get` (ghi rõ khác tên dự kiến `update_goal`), tiêm rút gọn trần 1.600 ký tự qua `resolve_bot_context`. *Lưu ý:* brief của task ghi hash rút gọn `6cd412`; hash thật trong repo là `6cd4a12` — tài liệu dùng hash thật.
7. **§7 tách 3 phần:** (a) extractor sau auto-compact **✅ `3ea1109`** (lượt LLM không tool trên bản tóm tắt, parse JSON phòng thủ, `add_extracted_facts_at` dedupe gập dấu + Jaccard 0,75, trần 5 fact/lần nén, provenance ở `api_log`); (b) trajectory digest **🔶 hạt giống `add9018`** (digest bằng chứng sau mỗi lượt, vòng 20/session — không đồng nhất digest định kỳ O10); (c) curation + digest định kỳ **giữ ⏳** (đã grep: không có commit/pass curation nào trong core).
8. **§8 MỚI — Group/team workspace** theo đúng dàn ý 1.2 của bản thiết kế:
   - 8.1 Routing: `dispatch_group_message` (`bot_groups.rs:989`) 3 nhánh — gửi-as-bot → fan-out trừ người gửi; user + @mention hợp lệ → `mentioned_flow` bỏ qua chief; còn lại → chief triage. `effective_chief` (chief chỉ định còn là thành viên → thành viên đầu → không có). Client mirror `groupAudience.ts` (`b0da13b`, wire `c64bf34`) hiện audience hint + cảnh báo mention bị bỏ qua; hint chỉ dự đoán dispatch đầu.
   - 8.2 DM handoff: `groups/dm.rs`, `MAX_DM_DEPTH = 3` (dòng 38), timeout 60s, trạng thái `pending/replied/timeout/failed`; UI `DmHandoffCard` + `DmStatusPill` (`3326145`, CSS riêng `913d499`).
   - 8.3 Team workspace `44c68ae`: command header (chief pill + mission state), inspector bền (stats/chief card/roster theo trạng thái/feed điều phối thật), composer nổi, ≤1180px → drawer, markdown đầy đủ qua MessageParts, `parseGroup` giữ `chief_bot_id`. Mức verify ghi đúng theo commit message (tsc/build + 1 lượt group thật chụp 1280px/1000px), không quảng cáo quá mức đó.
   - 8.4 Slash: `/help` lọc theo ngữ cảnh group (`c64bf34`); `/new`/`/clear` xoá thật qua `DELETE /api/bot-groups/{id}/messages` (`190a48f`) — `clear_messages` cả 2 backend (`storage/bot_groups.rs:169` + trait ở `server_storage.rs:528`), dọn reactions + ảnh, giữ nhóm; test `clear_messages_keeps_group_and_drops_history`. Ghi rõ hành vi giả trước đó (chỉ `setMessages([])`) như giới hạn đã đóng.
   - 8.5 Onboarding (`GroupOnboardingEmpty`, wire `c64bf34`; prompt mẫu chỉ điền composer) + wizard 4 bước `NewGroupModal` (members → name → chief → review; `88b122e`, `ChiefPicker`/`GroupCreatePreview`; POST tạo 1 lần, PUT chief chỉ khi khác mặc định = member đầu).
   - 8.6 Định danh bằng `bot_id`, bỏ bám chuỗi `"You"` (`c64bf34`).
   - 8.7 **Giới hạn thật tính tới `190a48f`** (đã grep đối chiếu tại HEAD): plan/narration chưa bền qua reload (`GroupMessage` ở `lib/botGroups.ts` chưa có field `plan`/`narration` — đợt 2 đang làm); sidebar preview còn full-history (`getGroupPreview`, `botGroups.ts:495`, gọi detail lấy tin cuối); surface manage chưa mount (default export `BotGroupManager` không được mount — `App.tsx` chỉ mount `NewGroupModal` + `GroupChatView`); rename nhóm không có API ở tầng nào (grep `rename` trong routes bot_groups + client = 0 kết quả); i18n group còn fragment ghép câu (trỏ trạng thái, chi tiết ở thiết kế đợt 2).
9. **Bảng tổng:** sửa 6 hàng (plan ✅, cron ✅, extractor ✅, brief ✅ ghi "theo bot", goals ✅, JobStore ✅), thêm hàng digest hạt giống 🔶 + 6 hàng group ✅ + 4 hàng giới hạn group ⏳.
10. §9 "danh tính bot theo lượt" (`9739327`/`8947859`) trong bản thiết kế chỉ là *cân nhắc ngoài brief* → **không viết**, đúng kỷ luật không phình tài liệu ngoài nhiệm vụ.

## Kiểm chứng đã chạy

- Mọi hash trích trong tài liệu (23 hash) đều `git cat-file -e <hash>^{commit}` thành công và đối chiếu `git log --oneline -1`; các hash §3–§8 + `24308f6` đều `git merge-base --is-ancestor … 190a48f` = yes.
- Đếm "group" (không phân biệt hoa thường): **trước = 0** dòng/0 lần xuất hiện (file tại base) → **sau = 50 dòng / 53 lần**.
- Đối chiếu code thật tại HEAD cho từng khẳng định load-bearing: `dispatch_group_message`/`effective_chief`, `MAX_DM_DEPTH`, `clear_messages` 2 backend + test, `getGroupPreview` full-history, `GroupMessage` thiếu field plan/narration, `BotGroupManager` không mount, rename = 0 API, wizard 4 step key, brief/goals/cron/extractor theo đúng commit message.
- `git status`: chỉ `docs/working-mechanisms.md` modified (+ report này là file mới ở gốc worktree). Không file code nào bị đụng.

## Deliverable

Branch `worker/w2-docs-mechanisms`: commit chứa `docs/working-mechanisms.md` (cập nhật) + `REPORT-docs-mechanisms.md` (file này). Chưa push, chưa merge — chờ integrator.
