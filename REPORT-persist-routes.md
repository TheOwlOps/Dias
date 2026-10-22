# REPORT — persist-routes (Cụm 1 đợt 2: nạp meta THẬT tại tầng route cho persist tin group)

- **Vai trò:** worker code `persist-routes` — lát cuối của cụm 1 (Stream persistence
  backend): bộ tích luỹ trace (accumulator) ở phase forwarder của `run_group_bot_turn`
  + nạp `plan`/`thought`/`narration`/`synthesis`/`dm_id` thật tại 3 call-site route
  đã đánh dấu ở lát persist-memory.
- **STACKED BRANCH (ghi rõ theo kỷ luật):** branch `worker/w2-persist-routes` tạo từ
  ĐẦU branch `worker/w2-persist-memory @3e00573` (KHÔNG phải từ main — chữ ký trait
  `add_bot_group_message(..., meta: &GroupMessageMeta)` và type canonical
  `GroupMessageMeta`/`GroupPlanStep` + `normalized()`/`is_empty()`/`meta()`/`apply_meta()`
  chỉ tồn tại trên branch đó). Worktree `~/workspace/wt-w2-persist-routes`.
  KHÔNG push, KHÔNG merge, KHÔNG sửa cây main.
- **Thiết kế bám theo:** `REPORT-persist-design.md` (`worker/w2-persist-design @9180d96`)
  §3.1–§3.4 + `REPORT-persist-memory.md` (`worker/w2-persist-memory @3e00573`).
- **Phạm vi file đã chạm (chỉ 2 file code + report này):**
  `crates/boom-core/src/server/routes/bot_groups.rs` và file test của chính module đó
  `crates/boom-core/src/server/routes/bot_groups_tests.rs` (được include bằng
  `#[path = "bot_groups_tests.rs"] mod tests;` — convention test của file này).
  KHÔNG đụng: `storage/bot_groups.rs`, `schema.sql`, `server/state.rs`,
  `server/defaults.rs`, `storage/server_storage.rs`, frontend (kể cả
  `BotGroupManager.tsx` / `GroupManager.tsx`). `Cargo.lock` bị cargo tự đồng bộ
  version `boom_desktop 0.19.8 → 0.1.0` khi chạy check/test — đã hoàn lại
  (`git checkout -- Cargo.lock`), không nằm trong commit.

---

## 1. Bảng đối chiếu: 8 điểm thiết kế (§3.4) → 3 call-site trait → meta đã nạp

Thiết kế có 8 điểm là 8 LUỒNG/kịch bản persist; chúng hội tụ vào đúng 3 điểm gọi
`add_bot_group_message` trong route (đánh dấu `// meta: persist-routes sẽ nạp` ở
branch memory: `bot_groups.rs:347/516/877` — số dòng tại branch memory; vị trí
tương ứng trên branch này đã thay đổi do accumulator chèn thêm code):

| # thiết kế | Luồng | Call-site (hàm chứa điểm gọi trait) | Meta đã nạp ở lát này |
|---|---|---|---|
| 1 | Tin gốc của user / bot gửi-as trong `post_group_message` | Call-site C — gọi trait trực tiếp trong `post_group_message` | `GroupMessageMeta::default()` — **rỗng vĩnh viễn là đúng**: tin gốc không có harness turn. Đã bỏ chữ "sẽ nạp" khỏi comment, comment mới ghi rõ điều này |
| 2 | Fan-out: reply của từng member (`dispatch_group_message` nhánh bot-gửi) | Call-site A — qua `persist_reply` | `trace.finish()` của đúng lượt của bot đó |
| 3 | Fan-out → handoff lồng (`invoke_handoff`) | Call-site A — qua `persist_reply` bên trong `invoke_handoff` | `trace.finish()` của lượt specialist |
| 4 | Mention: reply của bot được @ (`mentioned_flow`) | Call-site A — qua `persist_reply` | `trace.finish()` của lượt bot được @ |
| 5 | Mention → handoff (`invoke_handoff`) | Call-site A — như #3 | `trace.finish()` của lượt specialist |
| 6 | Chief: câu cuối của chief (`chief_triage_flow`) | Call-site A — qua `persist_reply` cho chief | Không uỷ quyền: `triage_trace.finish()`, `synthesis=false`. Có uỷ quyền: `merge(triage_trace, synthesis_trace).finish()` rồi đặt `synthesis=true` (xem §3 dưới đây) |
| 7 | Marker handoff DM `bot_id="__dm__"` (`GroupDmExecutor::prepare_dm` bước 5) | Call-site B — gọi trait trực tiếp trong `prepare_dm` | `GroupMessageMeta { dm_id: Some(dm.id.clone()), ..Default::default() }`; **text giữ nguyên marker `[dm:<id>]`** làm fallback cho row cũ |
| 8 | DM recipient reply | **Không có call-site group message** — reply nằm ở `bot_dms.reply` qua `resolve_bot_dm` | Ngoài phạm vi theo thiết kế: không persist trace cho lượt DM (không làm gì, đúng thiết kế) |

Cả 3 comment `// meta: persist-routes sẽ nạp` đã biến mất khỏi file
(`grep "sẽ nạp"` = 0 kết quả).

## 2. Accumulator — `BotTurnTrace` (trong `bot_groups.rs`, cạnh `persist_reply`)

Struct thuần nhỏ `BotTurnTrace { plan, thought, narration, segment }` với
`absorb(&TurnPhase)` / `merge(later)` / `finish() -> GroupMessageMeta`.
Tên phase lấy NGUYÊN VĂN từ producer thật, đã đối chiếu cả 3 phía:

- `plan` — phát ở `tools/plan.rs` (`TurnPhase::with_detail("plan", &detail)`,
  detail = JSON `[{text,status}]`); frontend `GroupChatView.onStatus` xử lý cùng tên.
- `reasoning_token` — phát ở `wiring.rs` (`TurnPhase::with_detail("reasoning_token", &t)`).
- `token` — phát ở `wiring.rs` / ReAct test doubles (`"token"`).
- `segment_end` — phát ở `harness/react.rs:497` (`TurnPhase::new("segment_end")`).

Luật `absorb` (mirror `GroupChatView.tsx` `onStatus` để bản persist ≡ bản user thấy live):

| Phase | Luật đã cài |
|---|---|
| `plan` | `serde_json::from_str::<Vec<GroupPlanStep>>(detail)` parse được → **thay toàn bộ snapshot (cuối thắng)**; parse lỗi → giữ snapshot cũ |
| `reasoning_token` | Nối vào `thought`, giữ **đuôi 1500 ký tự** — đếm theo `char` (không byte, không cắt giữa UTF-8; có test với ký tự `é`) |
| `token` | Nối vào buffer `segment` đang mở |
| `segment_end` | Seal: `trim(segment)` khác rỗng → append vào `narration` (join `"\n\n"`); xoá buffer. Seal rỗng không cộng gì |
| còn lại (`thinking`, `tool_call`, …) | Bỏ qua |

`finish()`: segment còn dở cuối lượt **bị bỏ** (nó là câu trả lời cuối, đã nằm trong
`text` của message); `narration` cắt ở **8000 ký tự** giữ phần đầu (theo `char`);
chuỗi rỗng → `None`; kết quả qua `GroupMessageMeta::normalized()` của lát memory
(status lạ → `pending`, chuỗi trắng → `None`). `synthesis`/`dm_id` để mặc định ở
`finish()` — caller chief/DM đặt riêng (xem §1 #6/#7).

`merge(later)` (luật chief của thiết kế §3.2): plan của `later` thắng **nếu khác
rỗng**, ngược lại giữ plan cũ; `thought` = đuôi 1500 của `self.thought + later.thought`;
`narration` = join `"\n\n"` các phần khác rỗng theo thứ tự thời gian (triage → synthesis);
segment mở của lượt sau được giữ để `finish()` bỏ như một lượt đơn.

## 3. Thay đổi `run_group_bot_turn` + `persist_reply` (điều kiện tiên quyết §3.3)

- **Luôn tạo kênh phase kể cả đường plain-JSON:** trước đây nhánh `progress: None`
  truyền `progress: None` vào `TurnRequest` → harness không phát phase nào. Nay
  `(tx, rx)` + forwarder task được tạo vô điều kiện; forwarder vừa `absorb` vào
  `Arc<Mutex<BotTurnTrace>>` vừa relay vào SSE sink khi có sink (`bot_done` vẫn phát
  sau khi forwarder drain xong; `emit_group_event` tự no-op khi không có sink).
  Định dạng SSE và response shape không đổi.
- Chữ ký trả về: `Result<String, ApiError>` → `Result<(String, BotTurnTrace), ApiError>`.
  Mọi caller đã khớp: `invoke_handoff`, fan-out, `mentioned_flow`,
  `chief_triage_flow` (triage + synthesis). `run_dm_bot_turn` **không đổi** (điểm #8).
- `persist_reply` thêm tham số `meta: GroupMessageMeta`, truyền thẳng xuống trait.
- Chief #6 cài đúng nhánh uỷ quyền: biến `final_answer` cũ được thay bằng cặp
  `(final_answer, chief_meta)` — nhánh không-uỷ-quyền dùng triage trace nguyên vẹn;
  nhánh có-uỷ-quyền chạy lượt synthesis lấy `(synth_reply, synth_trace)`, merge vào
  triage trace, đặt `meta.synthesis = true`.
- Bảo toàn hành vi cũ: tin không trace vẫn serialize byte-identical (cơ chế
  `skip_serializing_if` của lát memory, có test ở lát đó + test mới ở dưới kiểm lại
  qua GET detail: tin gốc không có key `plan`, `synthesis: false` không xuất hiện).

## 4. Kiểm chứng (chạy THẬT trên worktree này)

Môi trường: `sudo ln -sf /usr/lib/x86_64-linux-gnu/liblzma.so.5 /usr/lib/x86_64-linux-gnu/liblzma.so`;
toolchain `~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin/cargo` (+ `RUSTC`
cùng toolchain), `CARGO_HOME=~/workspace/integ-cargo-home`,
`CARGO_TARGET_DIR=~/workspace/boom_git/target`, luôn `--offline`.

### cargo check

```
$ cargo check -p boom-core --offline
exit 0 (không error; warning là dead-code có từ trước, không ở file của lát này)
```

### cargo test — filter gộp các module liên quan

```
$ cargo test -p boom-core --offline --lib -- bot_groups defaults state server_storage
test result: ok. 101 passed; 0 failed; 0 ignored; 0 measured; 1154 filtered out
```

Đối chiếu: branch memory báo **91 passed** cho cùng bộ filter → **+10 test mới,
0 regression**. (Chạy 2 lần độc lập đều cho 101; log lần đầu qua `tail` từng hiện
một dòng tổng hợp lạ ghi 102 — số chốt là **101** theo lần chạy lại sạch nguyên
lệnh và theo process log.)

### 10 test mới (tất cả pass, trong `bot_groups_tests.rs`)

Unit test accumulator (thuần, không LLM):

- `trace_plan_last_snapshot_wins_and_malformed_keeps_previous` — plan cuối thắng;
  payload hỏng giữ snapshot cũ.
- `trace_thought_keeps_tail_1500_chars` — cắt đuôi đúng 1500 theo `char`
  (ca ASCII lệch 10 ký tự + ca `é` đa-byte).
- `trace_narration_only_sealed_segments_and_dangling_segment_dropped` — chỉ
  segment đã seal bởi `segment_end` mới vào narration (join `"\n\n"`, trim);
  segment dở cuối lượt bị bỏ; phase lạ bị bỏ qua.
- `trace_narration_capped_at_8000_chars_head_kept` — trần 8000, giữ phần đầu.
- `trace_empty_turn_finishes_to_empty_meta` — lượt rỗng → meta rỗng, serialize `{}`.
- `trace_merge_chief_rules` — merge: plan sau thắng khi khác rỗng / giữ plan
  triage khi rỗng; thought nối triage→synthesis rồi re-tail 1500; narration join đúng thứ tự.

Route/storage test end-to-end trên `MemoryStorage` qua handler thật
(harness double `TraceHarness` phát `TurnPhase` thật qua `req.progress`, không gọi LLM thật):

- `group_bot_reply_persists_trace_on_plain_json_path` — fan-out qua đường
  **plain-JSON** (điểm mấu chốt của §3.3): reply persist đủ plan (snapshot cuối) /
  thought / narration, `synthesis=false`, `dm_id=None`; tin gốc meta rỗng;
  `GET /api/bot-groups/{id}` thấy field phẳng, tin không trace không lộ key mới.
- `chief_synthesis_persists_merged_trace_with_synthesis_flag` — luồng uỷ quyền:
  specialist mang trace riêng (không synthesis); tin chief cuối có
  `synthesis=true`, plan = plan triage (lượt synthesis không có plan),
  thought/narration = merge triage→synthesis.
- `chief_direct_answer_persists_triage_trace_without_synthesis` — chief tự trả
  lời: meta = triage trace, `synthesis=false`.
- `dm_marker_message_persists_dm_id_and_keeps_text_marker` — qua `DmBot` thật:
  message `__dm__` có `dm_id` khớp id của row `bot_dms`, text vẫn bắt đầu
  `[dm:<id>]`, plan rỗng / synthesis false.

## 5. Chưa verify được / giới hạn (nói thẳng)

- **Chưa chạy với LLM thật:** mọi route test dùng harness double phát phase
  đúng format producer thật (`plan` từ `tools/plan.rs`, `reasoning_token`/`token`
  từ `wiring.rs`, `segment_end` từ `react.rs` — đã đối chiếu code), nhưng không
  có lượt LLM live nào trong lát này để khẳng định tần suất/nội dung phase của
  model thật khớp 100% với double. Đường persist (accumulator → trait → storage →
  GET) đã verify end-to-end ở tầng handler.
- **Bền xuống SQLite chưa thuộc lát này:** trên branch stacked này, đường
  `SqliteStorage` vẫn là bản của lát memory (meta đúng ở giá trị trả về,
  phần ghi 5 cột thuộc lát sqlite `worker/w2-persist-sqlite` — integrator gộp
  theo ghi chú trong REPORT-persist-memory). Route test chạy trên `MemoryStorage`
  nên 5 field bền + đọc lại đã verify ở backend đó.
- **SSE path có test cũ phủ** (`chief_handoff_event_streams_on_sse_path` pass
  trong bộ 101) — forwarder mới vẫn relay đúng; không thêm test SSE riêng cho
  trace vì trace được chia sẻ cùng một forwarder cho cả hai đường và đường
  plain-JSON (trước đây mù trace) đã có test riêng ở trên.
- Chưa chạy toàn bộ test suite của crate (chỉ filter theo lệnh giao:
  `bot_groups defaults state server_storage`); ngoài filter này không suy đoán.
