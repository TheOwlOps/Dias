# Cơ chế làm việc của bot Boom (Working Mechanisms)

Tài liệu này mô tả **lớp kỷ luật vận hành** của bot Boom sau chương trình
"work like Muse" (2026-10-22): cách bot uỷ quyền, ghi nhớ, tự kiểm chứng và
giữ việc dài hạn. Đây không phải danh sách tool (xem `docs/TOOLS.md`) — đây là
lớp *cách làm việc* nằm trên harness, quanh `ReActLoop`.

Quy ước trạng thái trong tài liệu này — đọc trước khi tin bất kỳ mục nào:

| Nhãn | Nghĩa |
|---|---|
| ✅ ĐÃ SHIP | Code đã trên nhánh `main` (đã push), có test/eval đi kèm, ghi rõ commit |
| 🔶 ĐANG TRIỂN KHAI | Đang được viết trong working tree, **chưa commit** |
| ⏳ KẾ HOẠCH | Đã có thiết kế trong bản rà soát, **chưa có code** |

> **Lưu ý phát hành:** "ĐÃ SHIP" nghĩa là đã lên `main`, *không* có nghĩa đã nằm
> trong bản release chính thức. Toàn bộ chương trình này (qua commit `30d6b5c`)
> chưa được phát hành — bản release mới nhất vẫn là **v0.19.8**, ra đời trước
> chương trình.
>
> Nguồn đối chiếu: bản rà soát `boom-orchestration-gap-vs-muse-2026-10-22.md`
> (mục "Trạng thái triển khai" ở cuối tài liệu đó map từng hạng mục O1–O11).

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

### Nằm ở đâu trong code

- `crates/boom-core/src/harness/subagent.rs` — `subagent_system_prompt()`
  (luật báo cáo + kỷ luật bằng chứng), `build_subagent_report()` (điểm lắp ráp
  duy nhất cho cả hai đường chạy), `extract_raw_report()`,
  `check_evidence_claim_in()`.
- `crates/boom-core/src/harness/react.rs` — luồng chạy bot con, gắn
  `deliverable` vào prompt con, đường nền `spawn_subagent_background`.
- Trần an toàn: evidence ≤ 10 mục / 300 ký tự mỗi mục, errors ≤ 10 / 500 ký tự,
  summary cắt 2.000 ký tự như trước.

### Giới hạn thật

Hợp đồng vẫn là **model tự báo cáo**: status, summary và chính các claim đều
là lời của bot con. Phần cơ học duy nhất là *sự tồn tại của file* — harness
chứng minh được file có/không có trên đĩa, không chứng minh được nội dung file
khớp với summary, test "đã pass" có thật sự chạy, hay một "completed" có xứng
đáng không. Claim dạng URL/giá trị để `null` là có chủ đích.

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

## 3. Cổng hoàn thành plan + tiêm lại plan đang mở 🔶 ĐANG TRIỂN KHAI (sóng 3)

### Thiết kế (đang được viết, chưa commit)

Plan hiện tại (`update_plan`, lưu `$BOOM_HOME/plans.json` theo session) có hai
lỗ hổng đã xác minh trong bản rà soát: trạng thái từng bước do chính model tự
khai, và plan **không bao giờ được nạp lại vào lượt sau** — `load_plan` chỉ có
đúng một nơi đọc là route hiển thị cho người xem. Sóng 3 đóng cả hai:

- **Tiêm lại plan đang mở:** ở đầu mỗi lượt, nếu plan của session còn bước
  chưa xong, một khối rút gọn (chỉ các bước mở, kèm trạng thái) được gắn vào
  ngữ cảnh, cùng dòng chỉ dẫn: tiếp tục từ các bước mở, cập nhật plan khi
  bước hoàn thành, không âm thầm làm lại từ đầu. Không có plan hoặc plan đã
  xong hết → không gắn gì (không gây nhiễu).
- **Cổng hoàn thành ở cuối lượt:** theo đúng khuôn mẫu của chốt echo sẵn có
  trong `ReActLoop` — khi model định kết thúc lượt (trả lời không gọi tool)
  mà plan vẫn còn bước mở, harness chặn **một lần**: chèn ghi chú hệ thống
  liệt kê nguyên văn các bước chưa xong, buộc model hoặc (a) làm tiếp ngay,
  hoặc (b) khai rõ trước user bước nào chưa xong và vì sao. Câu trả lời tiếp
  theo được chấp nhận vô điều kiện — cổng chỉ ép *đối diện*, không giữ lượt
  chạy làm con tin. Cổng ăn khớp với lượt tổng hợp ép buộc khi hết ngân sách bước:
  trong trường hợp đó lối thoát (b) là kết quả đúng kỳ vọng.

### Nằm ở đâu trong code (khi hoàn thành)

`crates/boom-core/src/tools/plan.rs` (kho plan + đọc plan đang mở theo
session), `crates/boom-core/src/harness/react.rs` (cổng trong vòng lặp),
điểm lắp ráp ngữ cảnh đầu lượt trong `server/routes/` (cùng khu vực với khối
trí nhớ và khối lịch sử ở mục 2).

### Giới hạn thật (theo thiết kế)

Cổng ép model đối diện với bước chưa xong, **không ép được việc hoàn thành**:
khai báo dang dở một cách trung thực là một lối thoát hợp lệ của cổng — và đó
là chủ đích, vì phán quyết "việc mở này đã xong chưa" cuối cùng vẫn là của
model. Trạng thái bước trong plan vẫn do model tự khai; cổng không biến chúng
thành sự thật đã kiểm chứng.

---

## 4. Cron: ghi kết quả + rào chắn an toàn ⏳ KẾ HOẠCH (sóng 4)

### Trạng thái hiện tại (đã ship ở `3847f42`)

Bot có cron thật: job bền trong `$BOOM_HOME/crons.json` (lịch
`every_minutes` ≥ 1 hoặc `daily_at` "HH:MM"), claim-before-fire, run trễ gộp
một lần, bắn qua đúng đường lượt bot (`run_bot_message_turn`) trên session
riêng `cron_<job_id>`. Nhưng `CronJob` hiện chỉ là một **prompt tĩnh**: kết
quả lần chạy chỉ vào `api_log`, job không lưu outcome, không đếm lần thất
bại liên tiếp, không có sàn khoảng cách tối thiểu, không `deliver_to`.

### Kế hoạch

- Ghi `last_outcome` lên chính job sau mỗi lần bắn: tóm tắt một dòng +
  thành công/thất bại.
- Bộ đếm thất bại liên tiếp → tự vô hiệu hoá job sau ngưỡng (bài học vận hành
  từ OpenBot: routine hỏng không được phép cháy âm thầm mãi).
- Rào chắn: sàn khoảng cách tối thiểu giữa hai lần chạy và trần số job — rẻ,
  và là tiền đề để mọi hành vi chủ động dài hạn (mục 6–7) đứng lên được.

### Nằm ở đâu trong code (khi làm)

`crates/boom-core/src/tools/cron.rs` (định nghĩa job + tool) và
`crates/boom-core/src/server/cron.rs` (scheduler tick 30s, `fire()` là điểm
ghi outcome tự nhiên).

---

## 5. File brief theo workspace ⏳ KẾ HOẠCH (sóng 4)

### Trạng thái hiện tại

**Không tồn tại.** Grep toàn core không có loader nào cho `BRIEF.md` /
`AGENTS.md` / brief file: quy ước làm việc của một project hiện chỉ sống được
trong system prompt cấu hình tay của từng bot, hoặc trong skill.

### Kế hoạch

Quy ước một file brief (ví dụ `BRIEF.md` trong thư mục làm việc của phiên,
hoặc `$BOOM_HOME/workspaces/<tên>/BRIEF.md`) được nạp vào ngữ cảnh đầu lượt
trong `resolve_bot_context`, sau khối skill — cho bot một "bản giao việc
thường trực" theo project giống cách `AGENTS.md` vận hành với agent lập
trình, thay vì phải nhồi vào prompt của từng bot.

### Giới hạn dự kiến

File brief là văn bản user viết — nó là ngữ cảnh, không phải cơ chế kiểm
chứng; nội dung sai thời thì bot làm sai theo, và việc giữ nó tươi là việc
của vòng curation ở mục 7 (cũng đang là kế hoạch).

---

## 6. Mục tiêu dài hạn (goals) ⏳ KẾ HOẠCH (P2)

### Trạng thái hiện tại

**Không tồn tại khái niệm goal/objective trong core.** Thứ gần nhất là tổ
hợp thủ công user tự ghép: cron nhắc việc + fact trong trí nhớ + plan trong
phiên. Hệ quả đã nêu trong bản rà soát: bot không "giữ một việc lớn qua
nhiều ngày" theo nghĩa hệ thống được — việc làm dở sáng nay không tự mở lại
đúng chỗ dở đó vào tối nay kèm bằng chứng đã làm đến đâu.

### Kế hoạch (hạng mục O9 của bản rà soát, phụ thuộc mục 3 + mục 4)

- Kho `goals.json` theo bot: `{objective, status, milestones: [{text, done}],
  updated_at}`.
- Tool `update_goal` cùng họ với `update_plan`; goal đang mở được tiêm rút
  gọn vào ngữ cảnh đầu lượt; cron outcome (mục 4) là nhịp rà soát định kỳ.

---

## 7. Tự cải thiện: trích xuất trí nhớ, curation & digest ⏳ KẾ HOẠCH (O5/O10)

### Hạt giống đã có thật (ship từ trước chương trình)

- `learn_from_conversation` (`crates/boom-core/src/tools/skills.rs`): model tự
  chưng cất một workflow vừa làm thành draft skill, qua đúng pipeline của
  skill ngoài — validate, quét bảo mật (mẫu nguy hiểm chặn cứng), staging,
  **người duyệt** mới kích hoạt.
- Lời nhắc dùng `remember_fact` (`MEMORY_EMPTY_HINT` + description của tool).

Cả hai đều **do model tự khởi xướng** — không trigger nào gắn chúng với việc
vừa hoàn thành.

### Khoảng trống đã xác minh

- **Không có trích xuất trí nhớ tự động:** ngoài tool do model gọi, không
  đường nào ghi fact. Lượt nào model "hứa sẽ nhớ" mà không gọi tool là mất.
- **Bản nén ngữ cảnh không nuôi trí nhớ:** `compact_session_history` tạo bản
  tóm tắt giữ "key facts, decisions, preferences" nhưng đầu ra chỉ sống trong
  history của chính phiên đó — không fact nào chảy vào `bot_memory.json`;
  phiên xoá là phần nhớ đó chết theo.
- **Không có vòng curation:** không pass nào dọn fact trùng/mâu thuẫn, đọc
  lại các lượt thất bại để rút kinh nghiệm, hay tổng kết định kỳ.

### Kế hoạch

1. **Extractor sau auto-compact (O5, sóng 4):** khi nén ngữ cảnh, lấy bản
   tóm tắt + các tin mới, chạy một lượt LLM rẻ xuất fact theo đúng schema
   fact hiện có → dedupe → gắn provenance (session id + ngày) → ghi qua
   `add_fact_at`. Chính sách xung đột đi cùng nhãn ngày tháng ở mục 2.
2. **Curation + digest định kỳ (O10, P2):** một pass hệ thống (đi trên cron
   outcome của mục 4) quét fact trùng/mâu thuẫn, chưng cất kinh nghiệm từ
   các lượt đã qua, và tạo **bản digest định kỳ** — tóm tắt những gì bot đã
   học, đã đổi, còn dang dở — để user (và chính bot ở lượt sau) nhìn thấy
   vòng học đang chạy thay vì âm thầm.

### Giới hạn thật

Phần khung là harness; **chất lượng trích xuất và chưng cất phụ thuộc
model**. Model yếu trích fact rác — giảm nhẹ bằng schema chặt + dedupe +
trần số fact mỗi lượt, không triệt tiêu được. Vì vậy extractor ghi fact kèm
provenance để luôn truy được fact đó từ đâu ra, và skill học được vẫn phải
qua cổng người duyệt như hiện nay.

---

## Bảng trạng thái tổng

| Cơ chế | Trạng thái | Commit / sóng |
|---|---|---|
| Hợp đồng subagent + kiểm chứng bằng chứng | ✅ ĐÃ SHIP | `30d6b5c` |
| Nhãn nguồn khối fact + ngày tháng + luật xung đột | ✅ ĐÃ SHIP | `3ce0c42`, `f0aaca9` |
| Nhãn nguồn khối lịch sử + timestamp từng dòng | ✅ ĐÃ SHIP | `68149b1` |
| Chỉ thị trung thực của `browser_open` | ✅ ĐÃ SHIP | `84a8efb` |
| Cổng hoàn thành plan + tiêm lại plan đang mở | 🔶 ĐANG TRIỂN KHAI | Sóng 3 |
| Cron outcome + rào chắn (guardrails) | ⏳ KẾ HOẠCH | Sóng 4 |
| Trích xuất trí nhớ sau auto-compact (O5) | ⏳ KẾ HOẠCH | Sóng 4 |
| File brief theo workspace (O6) | ⏳ KẾ HOẠCH | Sóng 4 |
| Goal store + tiêm goal mở (O9) | ⏳ KẾ HOẠCH | P2 |
| Curation + digest định kỳ (O10) | ⏳ KẾ HOẠCH | P2 |
| JobStore subagent bền qua restart (O11) | ⏳ KẾ HOẠCH | P2 |
