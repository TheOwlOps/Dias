# REPORT — persist-sqlite (Cụm 1 đợt 2: storage nền cho persist plan/thought/narration)

- **Vai trò:** worker code `persist-sqlite` — lát storage/SQLite theo thiết kế chốt
  `worker/w2-persist-design:REPORT-persist-design.md` §2 (+ §1.2 quy tắc bỏ-qua-khi-rỗng,
  §5.3 fallback dm_id). Base `main @190a48f`, branch `worker/w2-persist-sqlite`.
- **Phạm vi file (đúng lệnh):** chỉ `crates/boom-core/src/storage/bot_groups.rs`,
  `crates/boom-core/src/storage/mod.rs`, `crates/boom-core/src/storage/schema.sql`.
  KHÔNG đụng `server/state.rs`, `server/defaults.rs`, `storage/server_storage.rs`,
  `server/routes/*`, frontend.

## Đã làm

### 1. Schema — 5 cột mới trên `bot_group_messages` (§2.1)
`schema.sql` (bản được `include_str!`, cho DB mới): `plan_json TEXT` (NULL),
`thought TEXT` (NULL), `narration TEXT` (NULL), `is_synthesis INTEGER NOT NULL DEFAULT 0`,
`dm_id TEXT` (NULL) — appended sau 6 cột gốc.

### 2. Migration additive cho DB cũ (§2.2) — `storage/mod.rs`, trong `Storage::open`
Hàm `migrate_bot_group_message_columns(&conn)` chạy mỗi lần open, cùng mẫu `chief_bot_id`:
probe `PRAGMA table_info(bot_group_messages)` 1 lần → `ALTER TABLE … ADD COLUMN` từng cột
còn thiếu trong 5 cột, `let _ =` bỏ qua lỗi. Idempotent, không version table, không backfill
(row cũ: trace NULL / `is_synthesis = 0` → meta rỗng).

### 3. `BotGroupStore` — đọc/ghi đủ 5 field (`storage/bot_groups.rs`)
Kiểu Rust bám §2.3, định nghĩa **tại storage** (vì lát này bị cấm đụng `server/state.rs`;
lát persist-memory/routes sau sẽ map lên `BotGroupMessage` ở tầng API):

- `GroupPlanStep { text, status }` — serde; `status` khoá theo enum `update_plan`
  (`pending | in_progress | blocked | done`), giá trị lạ ép về `pending` ở cả đường ghi
  lẫn đường đọc (mirror `tools::plan::normalize_steps`).
- `GroupMessageMeta { plan, thought, narration, synthesis, dm_id }` — serde theo §1.2:
  `skip_serializing_if` cho từng field (meta rỗng → `{}`); `normalized()` chuẩn hoá biên ghi
  (chuỗi rỗng/trắng → `None`); `is_empty()`.
- `GroupMessageRecord { message: BotGroupMessage, meta: GroupMessageMeta }` — kiểu trả về
  của đường đọc/ghi có-meta ở lát này.
- `add_message_with_meta(group_id, bot_id, bot_name, text, &meta) -> Result<GroupMessageRecord>`:
  INSERT đủ 11 cột; plan khác rỗng → `plan_json = serde_json::to_string(&plan)`, rỗng → NULL
  (không lưu `"[]"`); `is_synthesis` bind 0/1.
- `list_messages_with_meta(group_id) -> Result<Vec<GroupMessageRecord>>`: SELECT ghi rõ cột,
  5 cột mới ở index 6..=10 (không xô lệch 6 index cũ), qua `record_from_row`; đọc lenient:
  `plan_json` NULL/parse lỗi → `Vec::new()`, thought/narration NULL hoặc rỗng → `None`,
  `is_synthesis != 0`, `dm_id` NULL trên row `__dm__` → fallback parse marker `[dm:<id>]`
  trong text (§5.3, chỉ lúc đọc, không ghi ngược). Reactions attach như cũ.
- **Tương thích ngược (cố ý):** `add_message` / `list_messages` giữ nguyên chữ ký cũ,
  delegate sang bản có-meta với `GroupMessageMeta::default()` — nên `server_storage.rs`
  (không thuộc lát này) biên dịch nguyên vẹn, không cần sửa.

Re-export từ `storage/mod.rs`: `GroupMessageMeta`, `GroupMessageRecord`, `GroupPlanStep`.

## Kiểm chứng (chạy thật)

Tiền tố môi trường đúng lệnh giao: `sudo ln -sf /usr/lib/x86_64-linux-gnu/liblzma.so.5 /usr/lib/x86_64-linux-gnu/liblzma.so`, rồi:

```
cd ~/workspace/wt-w2-persist-sqlite
TC=$HOME/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin
CARGO_HOME=$HOME/workspace/integ-cargo-home CARGO_TARGET_DIR=$HOME/workspace/boom_git/target \
RUSTC=$TC/rustc $TC/cargo test --offline -p boom-core --lib -- storage::bot_groups
```

- **Kết quả cuối (sau khi ép rebuild bằng touch đúng 2 file nguồn của worktree này):
  `16 passed; 0 failed`** (10 test cũ + 6 test mới), 1231 test khác filtered out.
- Chạy thêm `-- storage::tests`: **20 passed; 0 failed** (gồm `storage::tests::*` của
  `Storage::open` và `server_storage` tests — migration không phá đường mở DB cũ/mới).

Test mới trong `storage::bot_groups::tests`:
`message_meta_round_trip_full` (round-trip đủ 5 field + handoff dm_id),
`message_without_meta_reads_back_empty`, `message_meta_is_normalized_at_the_write_boundary`
(status lạ → `pending`, chuỗi rỗng → NULL), `meta_serde_omits_empty_fields` (§1.2 → `{}`),
`migration_adds_trace_columns_to_old_db` (dựng DB file theo schema cũ 6 cột → `Storage::open`
→ đủ 5 cột qua PRAGMA, row cũ đọc meta rỗng, row `__dm__` cũ lấy dm_id từ marker, ghi mới
round-trip, mở lại idempotent), `corrupt_plan_json_and_empty_strings_read_leniently`.

⚠️ Ghi nhận trung thực về lần chạy đầu: lần `cargo test` đầu tiên (build lạnh ~25 phút,
target dir dùng chung `boom_git/target` với nhiều worker song song) trả **18 test /
2 FAILED** với panic ở số dòng **không tồn tại trong file của lát này** và lỗi
`NOT NULL constraint failed: bot_groups.chief_bot_id` (schema của lát này để cột đó nullable)
— binary bị nhiễu bởi build song song cùng target dir (đúng bài học hạ tầng đã ghi trong
MEMORY: build song song cần target riêng). Chạy lại + ép rebuild từ source worktree này cho
kết quả sạch 16/16 như trên; 2 test "fail" của lần đầu đều pass trong lần chạy sạch.

## Còn lại cho các lát sau (không thuộc lát này)
- `server/state.rs`: thêm 5 field phẳng vào `BotGroupMessage` + `GroupMessageMeta` dùng chung
  (lát này đã có bản ở storage — lát tích hợp chốt dùng bản nào, tránh trùng lặp type).
- `storage/server_storage.rs` + `server/defaults.rs`: đổi chữ ký trait `add_bot_group_message`
  nhận meta, forward vào `add_message_with_meta` / `list_messages_with_meta`.
- `server/routes/bot_groups.rs`: capture ở forwarder (§3) — ngoài phạm vi.
