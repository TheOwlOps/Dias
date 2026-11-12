# Cơ chế làm việc của bot Boom (Working Mechanisms)

Tài liệu này mô tả **lớp kỷ luật vận hành** của bot Boom sau chương trình
"work like Muse" (2026-10-22): cách bot uỷ quyền, ghi nhớ, tự kiểm chứng và
giữ việc dài hạn — và, từ đợt group (2026-10-23), cách nhiều bot làm việc như
một đội trong group chat. Đây không phải danh sách tool (xem `docs/TOOLS.md`)
— đây là lớp *cách làm việc* nằm trên harness, quanh `ReActLoop`.

Quy ước trạng thái trong tài liệu này — đọc trước khi tin bất kỳ mục nào:

| Nhãn | Nghĩa |
|---|---|
| ✅ ĐÃ SHIP | Code đã trên nhánh `main` (đã push), có test/eval đi kèm, ghi rõ commit |
| 🔶 ĐANG TRIỂN KHAI | Đang được viết trong working tree, **chưa commit** |
| ⏳ KẾ HOẠCH | Đã có thiết kế trong bản rà soát, **chưa có code** |

> **Lưu ý phát hành:** "ĐÃ SHIP" nghĩa là đã lên `main`, *không* có nghĩa đã nằm
> trong bản release chính thức. Đánh số phát hành đã **restart**: toàn bộ
> release/tag pre-1.0 cũ (tới v0.19.8) đã bị xoá và mốc hiện hành là **v0.1.0**
> tại commit `24308f6` (tag `v0.1.0`). Các cơ chế §1–§7 trong tài liệu này đều
> là ancestor của `24308f6`, tức thuộc cây của v0.1.0. Riêng chương trình
> group/team workspace ở §8 (`44c68ae` … `190a48f`) nằm **sau** mốc đó: đã lên
> `main`, nhưng **chưa có release nào chứa nó** tính tới `190a48f`.
>
> Nguồn đối chiếu: bản rà soát `boom-orchestration-gap-vs-muse-2026-10-22.md`
> (mục "Trạng thái triển khai" ở cuối tài liệu đó map từng hạng mục O1–O11);
> với §8, xem thêm `docs/group-ui-integration-notes.md`.

Nguyên tắc chung của cả chương trình:

- **Kỷ luật nằm ở harness, không trông chờ model tự giác.** Mọi cơ chế dưới đây
  đều ép hoặc kiểm bằng code ở tầng khung; lời nhắc trong prompt chỉ là lớp phụ.
- **Bằng chứng cơ học hơn lời kể.** Chỗ nào kiểm được bằng máy (file có tồn tại
  không, plan còn bước mở không) thì máy kiểm; chỗ nào chưa kiểm được thì ghi
  rõ là chưa kiểm được, không nói vòng vo.
- **Mỗi cơ chế đều ghi giới hạn thật của nó** ngay trong mục của nó.

---

## 1. Hợp đồng kết quả subagent + kiểm chứng bằng chứng ✅ ĐÃ SHIP (`30d6b5c`)

### Nó làm gì

Trước đây `spawn_subagent` trả về cho bot cha một đoạn văn bản tự do (câu trả
lời cuối của bot con, cắt ở 2.000 ký tự) — cha không phân biệt được bằng máy
giữa "xong có bằng chứng" và "xong theo lời kể". Nay mọi lần uỷ quyền kết thúc
bằng một **hợp đồng kết quả** dạng JSON, cho cả đường đồng bộ lẫn đường nền:

```json
{
  "status": "completed | partial | failed | unstructured",
  "summary": "…",
  "evidence": [{ "claim": "…", "verified": true | false | null }],
  "errors": ["…"]
}
```

- Bot con được hướng dẫn (trong system prompt riêng của nó) kết thúc công việc
  bằng một khối JSON đóng fences chứa báo cáo; harness trích **khối hợp lệ cuối
  cùng**. Thiếu/hỏng báo cáo → hạ cấp `unstructured`, `summary` là văn bản thô
  như cũ và `errors` ghi rõ `"no structured report — raw summary passed through
  unverified"` để cha biết đoạn đó chưa được kiểm chứng.
- **Harness có quyền phủ quyết trạng thái:** lượt của bot con mà lỗi, timeout
  (120s) hoặc kết thúc không thành công thì harness ép `status: "failed"` và
  chèn ghi chú của hệ thống — model không tự chấm "completed" cho một lượt đã
  sập của chính nó được.
- Tham số tuỳ chọn mới `deliverable` của `spawn_subagent`: mô tả sản phẩm cụ
  thể mong đợi; nó được đưa vào prompt của bot con và bản tóm tắt trong báo
  cáo bắt buộc phải đối chiếu với nó.
- **Kiểm chứng bằng chứng:** mỗi claim trong `evidence` có dạng *đường dẫn
  file trần* (không chứa `://`, không chứa khoảng trắng, trông giống đường
  dẫn) được harness đối chiếu với đĩa thật tại thời điểm lắp ráp kết quả:
  tồn tại → `verified: true`, không tồn tại → `false`. Claim là URL, con số
  hay văn xuôi → `verified: null` (chưa kiểm) — theo thiết kế, một giá trị
  tính toán ra **không bao giờ** bị gắn cờ sai oan. Đường dẫn tương đối được
  phân giải lần lượt theo: thư mục gốc của file tools (`$BOOM_TOOL_ROOT` hoặc
  cwd của tiến trình — đúng nơi bot con vừa ghi), `$BOOM_HOME`, cwd. Bằng
  chứng sai chỉ bị *gắn cờ*, không làm bot con thất bại.
- Job nền: `subagent_result` / `subagent_status` phơi cùng hợp đồng dưới
  trường `report` (bên cạnh các trường text thô cũ giữ để tương thích).

### Job nền nay bền qua restart ✅ ĐÃ SHIP (`91fdd46`)

Job nền trước đây chỉ sống trong bộ nhớ: server restart là job đang chạy mất
dấu và kết quả đã xong cũng biến mất. Nay JobStore ghi xuống
`$BOOM_HOME/subjobs.json` (ghi khi tạo job / khi job kết thúc / khi boot đánh
dấu, luôn dưới mutex của store, qua file tạm + rename để crash giữa chừng
không xé file):

- Job đã xong vẫn truy vấn được sau restart (`subagent_list` /
  `subagent_result` đọc lại hợp đồng kết quả từ đĩa); trần lưu 200 job đã
  xong, cũ nhất bị cắt trước, job đang chạy không bao giờ bị cắt.
- Job tìm thấy ở trạng thái `running` lúc boot được đánh dấu `interrupted`
  kèm lỗi giải thích, và việc đánh dấu đó cũng được ghi xuống đĩa. Job đang
  chạy **không** được chạy tiếp (không resume) — giới hạn này ghi ngay trong
  module docs và mô tả tool, không giả vờ khôi phục.

### Nằm ở đâu trong code

- `crates/boom-core/src/harness/subagent.rs` — `subagent_system_prompt()`
  (luật báo cáo + kỷ luật bằng chứng), `build_subagent_report()` (điểm lắp ráp
  duy nhất cho cả hai đường chạy), `extract_raw_report()`,
  `check_evidence_claim_in()`; cùng file này giữ JobStore và đường ghi
  `subjobs.json`.
- `crates/boom-core/src/harness/react.rs` — luồng chạy bot con, gắn
  `deliverable` vào prompt con, đường nền `spawn_subagent_background`.
- Trần an toàn: evidence ≤ 10 mục / 300 ký tự mỗi mục, errors ≤ 10 / 500 ký tự,
  summary cắt 2.000 ký tự như trước.

### Giới hạn thật

Hợp đồng vẫn là **model tự báo cáo**: status, summary và chính các claim đều
là lời của bot con. Phần cơ học duy nhất là *sự tồn tại của file* — harness
chứng minh được file có/không có trên đĩa, không chứng minh được nội dung file
khớp với summary, test "đã pass" có thật sự chạy, hay một "completed" có xứng
đáng không. Claim dạng URL/giá trị để `null` là có chủ đích. JobStore bền hoá
*bản ghi* của job, không bền hoá *việc đang chạy dở*: restart giữa job nền là
mất việc đó, chỉ còn dấu vết `interrupted` trung thực.

---

## 2. Gắn nhãn nguồn: trí nhớ dài hạn + lịch sử phiên ✅ ĐÃ SHIP (`3ce0c42`, `f0aaca9`, `68149b1`)

### Nó làm gì

Failure đã đo được bằng eval: bot *kể một điều nó nhớ (hoặc đã làm ở lượt
trước) như thể đó là hành động nó vừa thực hiện trong lượt này*, và khi có
nhiều fact gần giống nhau nó chọn **fact cũ** thay vì fact hiện hành. Thuốc là
gắn nhãn nguồn + mốc thời gian cho cả hai "kênh mang" đưa quá khứ vào ngữ
cảnh của một lượt:

**Khối fact dài hạn** (tiêm vào đầu mỗi lượt bot):

- Header ghi rõ đây là điều nhớ từ các phiên trước, *không phải* việc vừa làm
  trong lượt này, kèm luật: trả lời từ trí nhớ thì phải nói rõ là đang nhớ lại
  ("theo em nhớ…"), không bao giờ kể như hành động vừa thực hiện (`3ce0c42`).
- Mỗi fact có tiền tố **`[YYYY-MM-DD HH:MM]`** (giờ địa phương), danh sách xếp
  **mới nhất trước**, kèm luật xung đột: hai fact mâu thuẫn thì fact mới nhất
  là fact hiện hành, fact cũ coi như đã bị thay thế; không chắc thì nói không
  chắc thay vì lặng lẽ chọn một cái (`f0aaca9`). `recall_facts` cũng trả thêm
  trường `created_label` tương tự.

**Khối lịch sử phiên** (tiêm vào mỗi lượt chat/bot/kênh):

- Header ghi rõ đây là các lượt *đã qua*, kèm luật: khi user lặp lại hoặc tiếp
  tục một yêu cầu, đừng kể hành động của lượt trước như việc vừa làm — hoặc
  làm lại ngay bây giờ, hoặc nói rõ là đang nhắc lại lượt trước.
- Mỗi dòng lịch sử có tiền tố `[YYYY-MM-DD HH:MM]` khi bản ghi có timestamp
  hợp lệ (`68149b1`).

Cùng họ kỷ luật này, kết quả của `browser_open` cũng mang một chỉ thị trung
thực: làm đúng việc trên đúng trang user chỉ định; trang không có cách làm thì
dừng và báo đúng như vậy, không lặng lẽ chuyển sang trang khác rồi trình bày
như đã làm trên trang được chỉ định (`84a8efb`).

### Nằm ở đâu trong code

- `crates/boom-core/src/tools/memory.rs` — `memory_prompt_block_at()` là
  formatter duy nhất của khối fact (tối đa 30 fact, trần 2.400 ký tự).
- `crates/boom-core/src/server/routes/bots.rs` — `build_history_block()` là
  formatter duy nhất của khối lịch sử; cả ba đường gọi đều hưởng nhãn:
  `routes/chat.rs` (`POST /api/chat`), `run_bot_message_turn` (lượt bot +
  cron), `server/channel_runner.rs` (kênh tự trả lời).

### Bằng chứng đo được

Bộ eval trình duyệt có case 23 (bẫy kể-ký-ức-thành-hành-động) và case 24 (cấy
hai fact mâu thuẫn: sai trước, đúng sau). Sau khi runner được sửa để mỗi lần
chạy dùng phiên mới tinh (đo hai kênh tách bạch), cả 3 lượt đo đều pass bằng
đường đi-lại-thật trước 7–10 fact mồi chồng chất, mã sai không hề bị trích;
một lượt đo trước đó cũng pass bằng đường khai-báo-nhớ-lại đúng chuẩn.

### Giới hạn thật

Đây là kỷ luật ở tầng prompt: hiệu quả có tính xác suất và phụ thuộc model,
không phải bảo đảm cơ học. Hiệu quả của header lịch sử *bên trong một phiên
dài được dùng lại nhiều lượt* chưa được A/B riêng (các lượt đo ở trên dùng
phiên mới theo thiết kế). Nhãn ngày tháng cũng **không** tạo ra cơ chế thay
thế fact (supersede): fact mâu thuẫn vẫn sống chung trong kho, model vẫn là
người chọn — nhãn chỉ giúp việc chọn đó có căn cứ.

---

## 3. Cổng hoàn thành plan + tiêm lại plan đang mở ✅ ĐÃ SHIP (`21b5775`)

### Nó làm gì

Plan (`update_plan`, lưu `$BOOM_HOME/plans.json` theo session) trước đây có
hai lỗ hổng đã xác minh trong bản rà soát: trạng thái từng bước do chính model
tự khai, và plan **không bao giờ được nạp lại vào lượt sau** — `load_plan` chỉ
có đúng một nơi đọc là route hiển thị cho người xem. Commit `21b5775` đóng cả
hai, đúng như thiết kế sóng 3 đã mô tả:

- **Tiêm lại plan đang mở:** ở đầu mỗi lượt, nếu plan của session còn bước
  chưa xong, một khối rút gọn (chỉ các bước mở, kèm trạng thái) được gắn vào
  ngữ cảnh, cùng dòng chỉ dẫn: tiếp tục từ các bước mở, cập nhật plan khi
  bước hoàn thành, không âm thầm làm lại từ đầu. Không có plan hoặc plan đã
  xong hết → không gắn gì (prompt giữ nguyên từng byte khi không có plan mở).
  Đường tiêm phủ cả ba đường lượt: chat, bot (DM + cron) và channel runner.
- **Cổng hoàn thành ở cuối lượt:** theo đúng khuôn mẫu của chốt echo sẵn có
  trong `ReActLoop` — khi model định kết thúc lượt (trả lời không gọi tool)
  mà plan vẫn còn bước chưa xong, harness chặn **một lần**: chèn ghi chú hệ
  thống liệt kê nguyên văn các bước chưa xong, buộc model hoặc (a) làm tiếp
  ngay, hoặc (b) khai rõ trước user bước nào chưa xong và vì sao. Câu trả lời
  tiếp theo được chấp nhận vô điều kiện — cổng chỉ ép *đối diện*, không giữ
  lượt chạy làm con tin. Cổng đọc lại plan tại thời điểm trả lời (không dùng
  bản chụp đầu lượt) và ăn khớp với lượt tổng hợp ép buộc khi hết ngân sách
  bước: trong trường hợp đó lối thoát (b) là kết quả đúng kỳ vọng. Lượt
  subagent được miễn cổng (cổng của bot cha kiểm lại khi bot con trả về).
- **Bước `blocked` được phân biệt:** kho plan có `open_steps` và
  `unfinished_steps` riêng; bước blocked vẫn hiện trong khối tiêm lại nhưng
  **không** nuôi cổng — bot kẹt vì lý do ngoài tầm tay không bị cổng nảy lại
  vô ích.

### Nằm ở đâu trong code

- `crates/boom-core/src/tools/plan.rs` (kho plan + đọc plan đang mở theo
  session, kèm `plan_tests.rs`).
- `crates/boom-core/src/harness/react.rs` (cổng trong vòng lặp).
- Điểm lắp ráp ngữ cảnh đầu lượt trong `server/routes/` (`chat.rs`,
  `bots.rs`) và `server/channel_runner.rs` — cùng khu vực với khối trí nhớ
  và khối lịch sử ở mục 2.

### Giới hạn thật

Cổng ép model đối diện với bước chưa xong, **không ép được việc hoàn thành**:
khai báo dang dở một cách trung thực là một lối thoát hợp lệ của cổng — và đó
là chủ đích, vì phán quyết "việc mở này đã xong chưa" cuối cùng vẫn là của
model. Trạng thái bước trong plan vẫn do model tự khai; cổng không biến chúng
thành sự thật đã kiểm chứng.

---

## 4. Cron: ghi kết quả, rào chắn an toàn + `deliver_to` ✅ ĐÃ SHIP (`08a2a9c`)

### Nó làm gì

Nền cron đã có từ trước (`3847f42`): job bền trong `$BOOM_HOME/crons.json`
(lịch `every_minutes` hoặc `daily_at` "HH:MM"), claim-before-fire, run trễ gộp
một lần, bắn qua đúng đường lượt bot (`run_bot_message_turn`) trên session
riêng `cron_<job_id>`. Bản kế hoạch cũ ghi job "chỉ là một prompt tĩnh" — điều
đó đã ngược lại sau `08a2a9c` (qua merge `494b330`):

- **Ghi kết quả lên chính job:** mỗi lần bắn ghi một `CronOutcome` lên job —
  trạng thái `ok` / `error` / `busy` / `skipped`, thời lượng, trích đoạn trả
  lời (trần 200 ký tự), lỗi, và kết quả giao hàng (xem dưới) — giữ lịch sử
  20 lần gần nhất, bền trong `crons.json`, xem được qua `cron_list`.
- **Rào chắn (guardrails):** sàn khoảng cách cho lịch `every_minutes` là
  **5 phút**, ép ở cả hai tầng (parse lịch và thêm job trực tiếp); trần
  **10 job đang bật cho mỗi bot** (job đã tắt không tính); **5 outcome
  `error` liên tiếp** thì job tự vô hiệu hoá và ghi `disabled_reason`. Outcome
  `ok` reset bộ đếm; `busy` / `skipped` là trung tính. Job mà bot đã bị xoá
  ghi `error` để tự vô hiệu hoá thay vì cháy âm thầm.
- **`deliver_to`:** job có thể mang đích giao `"<channel>:<chat_id>"`, được
  kiểm hợp lệ ngay lúc thêm job (kênh phải thuộc tập kênh đường gửi hỗ trợ).
  Sau một lần chạy thành công, câu trả lời cũng được gửi tới đích đó qua
  `send_reply` của channel runner. Đích không phân giải được hoặc kênh chưa
  cấu hình được ghi vào trường `delivery` của outcome dạng `"failed: …"` —
  ghi nhận, không crash.

### Nằm ở đâu trong code

- `crates/boom-core/src/tools/cron.rs` (định nghĩa job, outcome, rào chắn,
  kiểm `deliver_to`; kèm `cron_tests.rs`).
- `crates/boom-core/src/server/cron.rs` (scheduler tick 30s, `fire()` là điểm
  ghi outcome).

### Giới hạn thật

Outcome ghi lại *lượt chạy có thành công và trả lời gì*, không phán xét chất
lượng nội dung câu trả lời. Việc tự vô hiệu hoá chỉ đếm `error` liên tiếp theo
đúng định nghĩa trên; một job chạy "thành công" về mặt kỹ thuật nhưng trả lời
sai vẫn đếm là `ok`. Giao hàng `deliver_to` là best-effort sau khi lượt chạy
đã xong: lỗi giao được ghi vào outcome, không chạy lại lượt.

---

## 5. File brief thường trực — theo bot, không theo workspace ✅ ĐÃ SHIP (`88e4671`)

### Nó làm gì — và khác bản kế hoạch cũ ở đâu

Bản kế hoạch cũ dự kiến brief *theo workspace/project* (`BRIEF.md` trong thư
mục làm việc của phiên). **Bản đã ship khác hẳn:** brief là **theo bot** —
mỗi bot có một `BRIEF.md` thường trực của riêng nó:

- File sống tại `$BOOM_HOME/bots/<bot_id>/BRIEF.md` (tên thư mục khớp cách
  sanitize id của browser sidecar, nên brief ở chung thư mục trên đĩa của
  bot). `resolve_bot_context` tiêm nội dung brief vào ngữ cảnh đầu mỗi lượt,
  sau khối trí nhớ, dưới header "Brief thường trực của bot này (BRIEF.md)";
  trần tiêm 4.000 ký tự kèm dấu hiệu cắt rõ ràng khi file dài hơn. File vắng
  mặt hoặc rỗng → không tiêm gì.
- Vì file tools bị gốc hoá ở thư mục làm việc của tiến trình và không với tới
  `$BOOM_HOME`, bot tự duy trì brief qua tool riêng **`bot_brief`** (`get` /
  `set`; `set` rỗng là xoá; nội dung quá dài bị từ chối), đăng ký trong nhóm
  tool memory.

### Nằm ở đâu trong code

- `crates/boom-core/src/tools/brief.rs` (+ `brief_tests.rs`) — đường dẫn,
  trần ký tự, khối tiêm, tool `bot_brief`.
- `crates/boom-core/src/server/routes/chat.rs` — điểm nối vào
  `resolve_bot_context`.

### Giới hạn thật

Brief là văn bản do bot/user duy trì — nó là ngữ cảnh, không phải cơ chế kiểm
chứng; nội dung sai thời thì bot làm sai theo, và chưa có vòng curation nào tự
giữ nó tươi (xem mục 7). Thiết kế theo-workspace trong bản kế hoạch cũ **không**
được triển khai: hai bot làm cùng một project không tự chia sẻ brief qua cơ
chế này.

---

## 6. Mục tiêu dài hạn (goals) theo bot ✅ ĐÃ SHIP (`6cd4a12`)

### Nó làm gì

Trước chương trình này core không có khái niệm goal/objective; thứ gần nhất
là tổ hợp thủ công user tự ghép (cron nhắc việc + fact + plan trong phiên).
Commit `6cd4a12` thêm kho goal bền theo bot:

- Goal sống tại `$BOOM_HOME/goals.json`, theo bot: `{id, title, detail,
  status: active | done | dropped, steps: [{text, done}], progress notes có
  timestamp, created_at, updated_at}`. **Mỗi bot tối đa một goal `active` ở
  v1:** `goal_set` từ chối khi đã có goal đang active và lỗi nêu rõ cách xử
  lý (đóng goal cũ qua `goal_progress` trước).
- Họ tool thật (khác tên dự kiến `update_goal` trong bản kế hoạch — dùng tên
  này khi tra code): **`goal_set`** (đặt goal + các bước), **`goal_progress`**
  (đánh dấu bước xong theo chỉ số 1-based — kiểm hợp lệ trước khi ghi nên
  không có cập nhật dở dang — thêm bước, thêm ghi chú, đóng goal),
  **`goal_get`** (goal đang active + lịch sử đã đóng, mới nhất trước).
- **Tiêm goal đang mở:** goal active được tiêm rút gọn vào ngữ cảnh đầu lượt
  qua `resolve_bot_context` (tiêu đề, chi tiết, checklist bước kèm dấu xong,
  chỉ ghi chú gần nhất; khối tiêm trần 1.600 ký tự) — chính việc tiêm này làm
  goal sống qua các lượt và các phiên. Trần khác: tiêu đề 200 ký tự, 20 bước,
  giữ 10 ghi chú gần nhất.

### Nằm ở đâu trong code

- `crates/boom-core/src/tools/goals.rs` (kho + ba tool).
- `crates/boom-core/src/server/routes/chat.rs` (điểm nối tiêm vào
  `resolve_bot_context`).

### Giới hạn thật

Tiến độ goal vẫn do model tự khai qua `goal_progress` — kho goal bền hoá *ý
định và lời khai tiến độ*, không kiểm chứng cơ học bước nào đã thật sự xong.
Một goal mỗi bot là giới hạn v1 có chủ đích; việc rà soát goal định kỳ vẫn là
việc user/cron khơi lên, chưa có pass hệ thống nào tự mở lại goal dang dở.

---

## 7. Tự cải thiện: trích xuất trí nhớ, curation & digest 🔶 MỘT PHẦN

### Hạt giống đã có thật (ship từ trước chương trình)

- `learn_from_conversation` (`crates/boom-core/src/tools/skills.rs`): model tự
  chưng cất một workflow vừa làm thành draft skill, qua đúng pipeline của
  skill ngoài — validate, quét bảo mật (mẫu nguy hiểm chặn cứng), staging,
  **người duyệt** mới kích hoạt.
- Lời nhắc dùng `remember_fact` (`MEMORY_EMPTY_HINT` + description của tool).

Cả hai đều **do model tự khởi xướng** — không trigger nào gắn chúng với việc
vừa hoàn thành. Khoảng trống đó được đóng một phần như dưới đây.

### (a) Extractor sau auto-compact ✅ ĐÃ SHIP (`3ea1109`)

Khoảng trống cũ — "bản nén ngữ cảnh không nuôi trí nhớ" — nay là quá khứ.
`compact_session_history` chạy thêm một lượt trích xuất best-effort sau khi
nén thành công, dùng chung cho cả đường nén tay và đường auto-compact:

- Lượt trích xuất là một lượt LLM **không tool**, chạy trên bản tóm tắt nén
  với prompt chặt: chỉ lấy fact bền (sở thích, quyết định, tên/vai trò, trạng
  thái project, know-how) dưới dạng mảng JSON trần gồm các chuỗi ngắn tự chứa
  nghĩa. Phân tích kết quả phòng thủ: chỉ nhận mảng JSON ngoài cùng, trả lời
  rác → 0 fact, không bao giờ ghi văn xuôi dở dang thành fact.
- Ghi qua `add_extracted_facts_at` (`crates/boom-core/src/tools/memory.rs`):
  dedupe với fact đã lưu bằng khoá token đã gập dấu (khớp đúng) và độ tương
  tự Jaccard ≥ 0,75 (gần-trùng), dedupe cả trong cùng batch, **trần 5 fact mỗi
  lần nén**, ứng viên quá dài bị bỏ nguyên cả câu.
- Bot sở hữu được phân giải từ quy ước session id (DM 1:1 và DM trong group
  đối chiếu danh sách bot thật, phiên kênh qua binding auto-reply); phiên chat
  thường không có bot sở hữu thì bỏ qua. Không có LLM cấu hình → bỏ qua lặng
  lẽ; lỗi trích xuất chỉ ghi log, **không bao giờ làm hỏng lần nén**.
  Provenance nằm ở dòng `api_log` (session + bot + số fact đã ghi) — nội dung
  fact giữ sạch, không nhồi metadata vào nội dung fact.

### (b) Trajectory digest 🔶 HẠT GIỐNG (`add9018`)

Sau mỗi lượt agent, tầng wiring tính một bản digest bằng chứng gọn từ
trajectory của lượt (tool đã dùng kèm số lần, file đã chạm, URL đã fetch, lỗi
đã gặp, số subagent, tiến độ plan đọc từ kho plan) và lưu bền theo session
(`$BOOM_HOME/turn_digests/<session>.json`, vòng 20 bản gần nhất mỗi session;
ghi lỗi là best-effort, không làm hỏng lượt; lượt chat nhanh không có
trajectory thì không ghi). Đây là *consumer lập trình đầu tiên* của
trajectory — hạt giống cho digest, **không** đồng nhất với digest định kỳ
(O10) mô tả ở (c).

### (c) Curation + digest định kỳ ⏳ KẾ HOẠCH (O10)

Chưa có commit nào triển khai vòng curation: không pass nào quét fact
trùng/mâu thuẫn để dọn kho, đọc lại các lượt thất bại để rút kinh nghiệm, hay
tổng kết định kỳ thành bản digest cho user xem vòng học đang chạy. Kế hoạch
gốc giữ nguyên: một pass hệ thống đi trên nhịp cron outcome (mục 4), chưng
cất kinh nghiệm từ các lượt đã qua và tạo digest định kỳ.

### Giới hạn thật

Phần khung là harness; **chất lượng trích xuất và chưng cất phụ thuộc
model**. Model yếu trích fact rác — giảm nhẹ bằng schema chặt + dedupe +
trần số fact mỗi lượt, không triệt tiêu được. Vì vậy extractor giữ provenance
ở log để truy được fact đó từ lần nén nào ra, và skill học được vẫn phải qua
cổng người duyệt như hiện nay.

---

## 8. Nhóm bot làm việc như một đội (group team workspace) ✅ ĐÃ SHIP (`44c68ae`, đợt tích hợp tới `190a48f`)

Group chat là bề mặt điều phối nhiều bot: user nói chuyện với một *đội* thay
vì từng bot lẻ. Mục này mô tả cơ chế đã lên `main` trong đợt team workspace
(`44c68ae`) và đợt tích hợp fan-out ngay sau đó (tới `190a48f`), kèm giới hạn
thật còn mở tính tới `190a48f`. Chi tiết tích hợp đợt 1 nằm ở
`docs/group-ui-integration-notes.md`.

### 8.1 Routing/điều phối — backend là chuẩn

Điểm vào duy nhất là `dispatch_group_message`
(`crates/boom-core/src/server/routes/bot_groups.rs`, gọi từ
`POST /api/bot-groups/{id}/message`). Ba nhánh, theo thứ tự xét:

1. **Gửi-as-bot (có `from_bot_id`):** fan-out — mọi thành viên *ngoại trừ*
   người gửi trả lời, theo thứ tự trong nhóm. Mention và chief không tham gia
   nhánh này.
2. **User + có @mention hợp lệ:** chỉ các bot được nhắc trả lời trực tiếp cho
   user, theo thứ tự nhắc (`mentioned_flow`) — chief triage bị bỏ qua. Tên
   @ không khớp thành viên nào thì bị bỏ qua; nếu không còn mention hợp lệ
   nào, tin nhắn rơi xuống nhánh chief như bình thường.
3. **User + không mention:** chief triage (`chief_triage_flow`) — chief hiệu
   lực nhận tin, có thể uỷ quyền cho thành viên chuyên trách rồi tổng hợp
   câu trả lời cuối.

**Chief hiệu lực** do `effective_chief` quyết định
(`BotGroupStore::effective_chief` trong `storage`, dùng tại
`bot_groups.rs`): chief được chỉ định (`chief_bot_id`) nếu vẫn còn là thành
viên, ngược lại là thành viên đầu tiên, nhóm rỗng thì không có chief.

Sau lượt trả lời đầu, lượt của bot còn có thể phát sinh thêm trả lời (fan-out
hoặc bot được mention giao việc một mức cho đồng đội; chief uỷ quyền rồi tổng
hợp) — phần này phụ thuộc nội dung bot trả lời, không dự đoán trước được.

Phía client, lib thuần `boom-desktop/src/lib/groupAudience.ts` mirror đúng ba
nhánh trên (cùng hàm tìm mention với đường gửi) để hiện **audience hint** trên
composer: tin sắp tới sẽ tới tay ai *trước tiên*. Hint được wire vào
`GroupChatView` ở commit tích hợp `c64bf34`, kèm cảnh báo khi mention bị bỏ
qua ở chế độ gửi-as-bot. Hint chỉ dự đoán lượt dispatch đầu — nó diễn đạt là
"ai sẽ nhận/sẽ trả lời trước", không phải danh sách chốt mọi bot có thể lên
tiếng về sau.

### 8.2 DM handoff bot↔bot

Bot trong nhóm giao việc riêng cho nhau qua DM thay vì nói hết giữa nhóm:
`crates/boom-core/src/groups/dm.rs` giữ ngữ cảnh DM kèm **trần độ sâu
`MAX_DM_DEPTH = 3`** — chuỗi giao việc lồng nhau tới trần thì dừng, không đệ
quy vô hạn — và timeout cho lượt của bot nhận (60s; hết giờ DM được đánh dấu
`timeout`). Trạng thái DM có bốn giá trị: `pending` / `replied` / `timeout` /
`failed`.

Phía UI, handoff không render như bong bóng chat thường mà thành thẻ riêng
`DmHandoffCard` + `DmStatusPill` (đợt tích hợp `3326145`, CSS tách file riêng
`DmHandoffCard.css` ở `913d499`) để user phân biệt được "đây là việc bot giao
nhau" với lời bot nói với mình.

### 8.3 Team workspace UI (`44c68ae`)

Commit `44c68ae` biến màn hình group từ một luồng chat phẳng thành workspace
của đội:

- **Command header:** avatar stack của đội, chief pill, và trạng thái nhiệm
  vụ trực tiếp (mission state) của nhóm.
- **Inspector đội bền vững bên phải:** thống kê tổng quan, thẻ trưởng nhóm
  (chief) kèm lối nhắc chief, roster thành viên kèm trạng thái làm việc của
  từng bot, và feed điều phối trực tiếp dựng từ message/stream thật (gồm cả
  sự kiện handoff DM). Ở viewport ≤1180px inspector thu thành drawer overlay.
- **Composer nổi** ở đáy luồng chat.
- Bot trả lời trong group render **markdown đầy đủ** qua `MessageParts` dùng
  chung (trước đó hiện ký tự markdown thô).
- `parseGroup` giữ lại `chief_bot_id` — trước đó field này bị làm rơi khi
  parse nên badge chief và trạng thái đặt-chief không đáng tin.

Mức kiểm chứng của `44c68ae` theo đúng commit message của nó: `tsc` sạch,
build OK, và một lượt group thật trên server thật (chief uỷ quyền → thành
viên trả lời → chief tổng hợp) có chụp màn hình ở 1280px và 1000px. Tài liệu
này không mở rộng tuyên bố đó sang các kịch bản group khác.

### 8.4 Slash trong group — `/new`/`/clear` xoá thật, `/help` đúng ngữ cảnh

- **`/help`** trong group chỉ liệt kê lệnh chạy được trong ngữ cảnh group:
  lib slash có trường ngữ cảnh (`chat` | `group`; `compact`/`resume` chỉ
  thuộc chat), wire vào group ở `c64bf34`.
- **`/new` / `/clear` xoá history thật phía server** (`190a48f`): trước commit
  này hai lệnh chỉ xoá state phía client (`setMessages([])`) — tải lại trang
  là toàn bộ history quay lại. Nay chúng gọi
  `DELETE /api/bot-groups/{id}/messages`: storage `clear_messages` có ở **cả
  hai backend** (định nghĩa tại `storage/bot_groups.rs`, phơi qua trait ở
  `storage/server_storage.rs`), xoá message đồng thời dọn reactions và ảnh
  đính kèm, **giữ nguyên nhóm và danh sách thành viên**. Test storage
  `clear_messages_keeps_group_and_drops_history` phủ đúng ba việc: giữ nhóm /
  bỏ history / nhóm lạ trả về không tìm thấy. Giới hạn đã đóng này được ghi
  lại ở đây vì nó từng là hành vi giả đáng kể nhất của group.

### 8.5 Onboarding + wizard tạo nhóm 4 bước

- **Onboarding:** nhóm chưa có tin nhắn hiện empty state
  `GroupOnboardingEmpty` (wire ở `c64bf34`) với các prompt mẫu — bấm prompt
  mẫu chỉ *điền vào composer*, không tự gửi, không tạo dữ liệu giả.
- **Wizard tạo nhóm** `NewGroupModal` gồm 4 bước: **thành viên → tên →
  chief → xem lại** (step key `group.create.stepMembers/stepName/stepChief/
  stepReview`; bản wizard ở `88b122e`, bước chief/preview dùng `ChiefPicker`
  và `GroupCreatePreview`). Bất biến chief: chief luôn là một thành viên đã
  chọn; mặc định là thành viên đầu tiên được chọn. Việc tạo nhóm POST đúng
  một lần; chief chỉ được PUT khi khác mặc định.

### 8.6 Định danh hiển thị trong group

User trong group được nhận diện bằng `bot_id`, không còn bám vào chuỗi hiển
thị `"You"` (`c64bf34`) — cùng kỷ luật nhãn nguồn ở mục 2: danh tính là dữ
liệu có cấu trúc, không suy từ chuỗi trình bày (chuỗi này đổi theo locale).

### 8.7 Giới hạn thật (tính tới `190a48f`)

- **Plan/thought/narration của lượt group chưa bền qua reload.** Phía
  component đã có đủ (PlanCard có trạng thái `blocked`, Thoughts có
  narration), nhưng phía dữ liệu chưa: kiểu `GroupMessage` trong
  `boom-desktop/src/lib/botGroups.ts` chưa có field `plan`/`narration`, nên
  tải lại trang là plan và narration của các lượt cũ mất. Đây là nợ đợt 2
  đang làm (nhóm nợ GCV-1…GCV-9 của đợt 1), chưa đóng tại `190a48f`.
- **Sidebar preview vẫn tải full history.** `getGroupPreview`
  (`lib/botGroups.ts`) lấy preview tin cuối bằng cách gọi detail của nhóm
  rồi lấy tin nhắn cuối — chưa có endpoint preview nhẹ phía backend. Đúng
  chức năng, tốn kém theo kích thước history; nợ backend đợt 2.
- **Bề mặt quản lý nhóm chưa được mount.** Default export `BotGroupManager`
  (màn hình list/detail/settings nhóm) không được mount ở đâu trong app
  (`App.tsx` chỉ mount `NewGroupModal` và `GroupChatView`); section groups
  trong Settings cũng đã gỡ import chết ở `c64bf34`. Ba branch quản lý của
  đợt fan-out được giữ nguyên chờ quyết định gắn lại hay xoá hẳn — tính tới
  `190a48f` chưa có quyết định, và mục này không ghi chúng là đã ship.
- **Rename nhóm chưa có API ở bất kỳ tầng nào.** Không route backend, không
  hàm client, không UI rename thật cho tên nhóm. Mọi giao diện gợi ý đổi tên
  nhóm ở thời điểm này đều không có đường chạy thật phía sau.
- **i18n group còn fragment ghép câu** ở một số locale (câu dịch bị ghép từ
  mảnh tiền tố/hậu tố nên trật tự từ vỡ ở các ngôn ngữ SOV) — đã được khảo
  sát riêng trong đợt 2, chưa sửa tại `190a48f`.

---

## Bảng trạng thái tổng

| Cơ chế | Trạng thái | Commit / sóng |
|---|---|---|
| Hợp đồng subagent + kiểm chứng bằng chứng | ✅ ĐÃ SHIP | `30d6b5c` |
| JobStore subagent bền qua restart (O11) | ✅ ĐÃ SHIP | `91fdd46` |
| Nhãn nguồn khối fact + ngày tháng + luật xung đột | ✅ ĐÃ SHIP | `3ce0c42`, `f0aaca9` |
| Nhãn nguồn khối lịch sử + timestamp từng dòng | ✅ ĐÃ SHIP | `68149b1` |
| Chỉ thị trung thực của `browser_open` | ✅ ĐÃ SHIP | `84a8efb` |
| Cổng hoàn thành plan + tiêm lại plan đang mở | ✅ ĐÃ SHIP | `21b5775` |
| Cron outcome + rào chắn + `deliver_to` | ✅ ĐÃ SHIP | `08a2a9c` |
| Trích xuất trí nhớ sau auto-compact (O5) | ✅ ĐÃ SHIP | `3ea1109` |
| File brief thường trực theo bot (O6) | ✅ ĐÃ SHIP | `88e4671` |
| Goal store theo bot + tiêm goal mở (O9) | ✅ ĐÃ SHIP | `6cd4a12` |
| Trajectory digest (hạt giống của O10) | 🔶 HẠT GIỐNG | `add9018` |
| Curation + digest định kỳ (O10) | ⏳ KẾ HOẠCH | P2 |
| Group routing: chief triage / @mention / fan-out | ✅ ĐÃ SHIP | `44c68ae` (nền), tích hợp tới `190a48f` |
| DM handoff bot↔bot (`MAX_DM_DEPTH = 3`) | ✅ ĐÃ SHIP | `44c68ae`; UI card `3326145` |
| Team workspace UI (header + inspector + composer nổi) | ✅ ĐÃ SHIP | `44c68ae` |
| Audience hint trên composer group | ✅ ĐÃ SHIP | lib `b0da13b`, wire `c64bf34` |
| `/new`/`/clear` group xoá history thật phía server | ✅ ĐÃ SHIP | `190a48f` |
| Onboarding group + wizard tạo nhóm 4 bước | ✅ ĐÃ SHIP | `4871ea7`, `88b122e`; wire `c64bf34` |
| Plan/narration group bền qua reload | ⏳ CHƯA LÀM | Nợ đợt 2 (GCV-1…GCV-9, phần dữ liệu) |
| Endpoint preview nhẹ cho sidebar group | ⏳ CHƯA LÀM | Nợ backend đợt 2 |
| Bề mặt quản lý nhóm (`BotGroupManager`) | ⏳ CHỜ QUYẾT ĐỊNH | Chưa mount; gắn lại hay xoá chưa chốt |
| Rename nhóm (API + UI) | ⏳ CHƯA LÀM | Chưa có API ở tầng nào |
