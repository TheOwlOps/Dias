# REPORT — persist-memory (Cụm 1 đợt 2: trait + MemoryStorage cho persist plan/thought/narration)

- **Vai trò:** worker code `persist-memory` — tầng trait (`server/state.rs`) +
  `MemoryStorage` (`server/defaults.rs`) + mapping `SqliteStorage`
  (`storage/server_storage.rs`) cho contract persist 5 field của tin group,
  theo thiết kế chốt `worker/w2-persist-design @9180d96`
  (`REPORT-persist-design.md` §1.2, §2.3a/c/d, bảng §3.4) và khớp lát sqlite
  `worker/w2-persist-sqlite @fd7594d` (`REPORT-persist-sqlite.md`).
- **Base:** `main @190a48f`, branch `worker/w2-persist-memory`. KHÔNG push,
  KHÔNG merge. Không đụng frontend (kể cả `BotGroupManager` /
  `GroupManager.tsx`), không capture meta ở route (việc persist-routes),
  không làm last_message (việc preview-backend).

## Chữ ký chốt

### Trait (state.rs:692-699)

```rust
fn add_bot_group_message(
    &self,
    group_id: &str,
    bot_id: &str,
    bot_name: &str,
    text: &str,
    meta: &GroupMessageMeta,
) -> Result<BotGroupMessage, StorageError>;
```

Chỉ 2 implementor tồn tại (đã grep toàn crate): `MemoryStorage`
(`server/defaults.rs:664`) và `SqliteStorage` (`storage/server_storage.rs:619`)
— cả hai đã khớp chữ ký mới. `list_bot_group_messages` giữ nguyên chữ ký:
sau thay đổi này `BotGroupMessage` tự mang 5 field trace nên đường đọc
không cần đổi hình dạng.

### Types (state.rs)

- `GroupPlanStep { text: String, status: String }` — derive
  `Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize`.
- `GroupMessageMeta { plan: Vec<GroupPlanStep>, thought: Option<String>,
  narration: Option<String>, synthesis: bool, dm_id: Option<String> }` —
  derive như trên + `normalized()` / `is_empty()` (chuẩn hoá biên ghi §1.2:
  chuỗi rỗng/trắng → `None`, status ngoài enum
  `pending | in_progress | blocked | done` → `pending`).
- `BotGroupMessage`: thêm đúng 5 field phẳng theo §1.2 —
  `plan` (`skip_serializing_if = "Vec::is_empty"`), `thought` / `narration` /
  `dm_id` (`Option::is_none`), `synthesis` (`is_false`), tất cả
  `#[serde(default)]`. Message không trace serialize byte-identical như cũ
  (test chứng minh ở dưới). Thêm helper `meta()` (trích meta đã chuẩn hoá)
  và `apply_meta(&GroupMessageMeta)` (ghi meta đã chuẩn hoá vào 5 field) —
  hai backend dùng chung nên field phẳng và meta không bao giờ lệch.
- Re-export qua `server/mod.rs`: `GroupMessageMeta`, `GroupPlanStep`.

**Quyết định về định nghĩa trùng với lát sqlite:** lát sqlite đã định nghĩa
`GroupMessageMeta` / `GroupPlanStep` tại `storage/bot_groups.rs` (vì lát đó bị
cấm đụng `state.rs`), còn thiết kế §2.3a chốt vị trí canonical là `state.rs`.
Trên base của lát này (`main @190a48f`) bản storage **chưa tồn tại** nên không
thể import/tái dùng — định nghĩa tại `state.rs` theo thiết kế, với field /
kiểu / serde rules / `normalized()` / `is_empty()` **giống hệt từng dòng**
bản storage (đã đối chiếu từ diff `fd7594d`), để integrator hợp nhất hai bản
thành một type mà không đổi hành vi. Xem mục "lệch cần integrator xử lý".

## MemoryStorage parity (defaults.rs:664-710)

- `add_bot_group_message(..., meta)`: construct message rồi
  `msg.apply_meta(meta)` — 5 field phẳng trên struct **chính là** storage
  của backend này, `list_bot_group_messages` trả lại nguyên vẹn, không qua
  mapping nào khác. Chuẩn hoá tại biên ghi dùng cùng `normalized()` với
  đường ghi SQLite → parity cả về dữ liệu lẫn quy tắc §1.2.
- Route test chạy trên MemoryStorage nên thấy đúng contract cuối: ghi meta
  đầy đủ → đọc lại khớp cả 5 field; ghi meta rỗng → 5 field vắng mặt khi
  serialize.

## Mapping SqliteStorage (server_storage.rs:619-650)

- Nhận `meta: &ApiGroupMessageMeta`, giữ nguyên kiểm tra group tồn tại
  (`NotFound` như cũ), gọi store rồi `msg.apply_meta(meta)` trước khi trả —
  giá trị trả về của trait đúng contract ngay trên branch này.
- Đường bền (ghi 5 cột + đọc lại) phụ thuộc `add_message_with_meta` /
  `list_messages_with_meta` của lát sqlite — xem mục lệch dưới đây; hai điểm
  cần thay đã đánh dấu `INTEGRATOR (persist-sqlite merge)` ngay trong code.

## Call-site đã sửa (tất cả truyền `&GroupMessageMeta::default()` + comment
`// meta: persist-routes sẽ nạp` tại 3 điểm route thật)

| # thiết kế §3.4 | Điểm | File:line (trên branch này) |
|---|---|---|
| qua `persist_reply` — phủ #2/#3/#4/#5/#6 | `persist_reply` | `crates/boom-core/src/server/routes/bot_groups.rs:347` |
| #7 DM marker | `GroupDmExecutor::prepare_dm` bước 5 | `crates/boom-core/src/server/routes/bot_groups.rs:516-524` (comment ghi rõ lát routes sẽ nạp `dm_id: Some(dm.id)`) |
| #1 message gốc | `post_group_message` | `crates/boom-core/src/server/routes/bot_groups.rs:877` (meta rỗng là đúng vĩnh viễn — message gốc không có harness turn) |
| test | `bot_groups_tests.rs` | `:230`, `:253` |
| test | `server_storage_tests.rs` | `:375`, `:378`, `:387`, `:441` (dòng 441 nằm trong `bot_groups_survive_reopen`, đã dời số do test mới chèn ở :401) |

Ngoài ra `grep -rn add_bot_group_message` toàn crate sau khi sửa: không còn
call-site nào theo chữ ký cũ (chỉ còn trait, 2 impl, các điểm trên và test
mới). Lát persist-routes chỉ cần thay `GroupMessageMeta::default()` ở 3 điểm
route thật bằng meta capture được (riêng `persist_reply` sẽ nhận thêm tham
số meta theo §3.4).

## Chạm ngoài phạm vi bắt buộc (khai rõ)

`crates/boom-core/src/storage/bot_groups.rs` — **chỉ 2 struct literal**
(`message_from_row` và giá trị trả về của `add_message`, +18 dòng): thêm 5
field mặc định (`plan: Vec::new(), thought: None, narration: None,
synthesis: false, dm_id: None`) kèm comment. Lý do không tránh được:
`BotGroupMessage` thêm field thì mọi literal thiếu field đều lỗi biên dịch
(E0763), và 2 literal này nằm trong file của lát sqlite. Đây là thay đổi
biên dịch-tối-thiểu, không logic, không schema (không đụng `schema.sql`).
Cả 2 điểm đều là đúng những chỗ lát sqlite đã viết lại
(`message_from_row` → `record_from_row`, `add_message` →
`add_message_with_meta`) nên khi gộp, conflict nằm gọn trong phần sqlite
thay thế; bản cuối phải lấy meta thật từ `record_from_row` / record trả về
thay vì mặc định ở đây.

## Lệch cần integrator xử lý

### Lệch 1 — Hai định nghĩa `GroupMessageMeta` / `GroupPlanStep` (state vs storage)

Nguyên văn hai phía (field + kiểu giống hệt nhau; chỉ khác nơi đặt và
doc-comment):

```rust
// A — lát này: crates/boom-core/src/server/state.rs
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPlanStep { pub text: String, pub status: String }

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMessageMeta {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plan: Vec<GroupPlanStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thought: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub synthesis: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dm_id: Option<String>,
}
```

```rust
// B — lát sqlite @fd7594d: crates/boom-core/src/storage/bot_groups.rs
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupPlanStep { pub text: String, pub status: String }

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMessageMeta { /* 5 field y hệt A, cùng serde rules */ }
// + GroupMessageRecord { pub message: BotGroupMessage, pub meta: GroupMessageMeta }
```

Xử lý đề xuất: giữ bản A ở `state.rs` làm canonical (đúng §2.3a), xoá bản B
ở storage và cho `storage/bot_groups.rs` dùng
`crate::server::state::{GroupMessageMeta, GroupPlanStep}` (file này vốn đã
import `BotGroup, BotGroupMessage` từ `server::state`), giữ
`GroupMessageRecord` ở storage với `meta: state::GroupMessageMeta`;
`storage/mod.rs` re-export trỏ về bản A. `normalized()` / `is_empty()` /
`normalize_plan_status` / `non_empty` hai phía giống hệt nhau — giữ một bản.

### Lệch 2 — `server_storage.rs` chưa gọi được `*_with_meta` trên base này

Chữ ký phía SQLite (lát sqlite @fd7594d, nguyên văn từ diff):

```rust
pub fn add_message_with_meta(
    &self,
    group_id: &str,
    bot_id: &str,
    bot_name: &str,
    text: &str,
    meta: &GroupMessageMeta,   // bản B ở storage
) -> Result<GroupMessageRecord>

pub fn list_messages_with_meta(
    &self,
    group_id: &str,
) -> Result<Vec<GroupMessageRecord>>

// legacy được lát sqlite GIỮ NGUYÊN làm shim (delegate với meta mặc định):
pub fn add_message(&self, group_id: &str, bot_id: &str, bot_name: &str, text: &str)
    -> Result<BotGroupMessage>
pub fn list_messages(&self, group_id: &str) -> Result<Vec<BotGroupMessage>>
```

Chữ ký phía server trên branch này (đang chạy thật, biên dịch sạch):

```rust
// add: legacy store call + apply_meta lên message trả về
let mut msg = self.db.bot_groups()
    .add_message(group_id, bot_id, bot_name, text)
    .map_err(api_error)?;
msg.apply_meta(meta);
Ok(msg)

// list: legacy
self.db.bot_groups().list_messages(group_id).unwrap_or_default()
```

Vì sao lệch: trên `main @190a48f`, `add_message_with_meta` /
`list_messages_with_meta` / 5 cột trace **chưa tồn tại** — gọi thẳng là
không biên dịch được trên branch đứng một mình (yêu cầu bắt buộc của lát
này). Hệ quả trên branch này: qua `SqliteStorage`, meta đúng ở giá trị trả
về của `add_bot_group_message` nhưng **chưa bền xuống DB** và
`list_bot_group_messages` chưa đọc lại được trace (MemoryStorage thì đủ
cả hai — đó là backend route test dùng).

Thay thế tại 2 điểm đã đánh dấu `INTEGRATOR (persist-sqlite merge)` trong
`storage/server_storage.rs` (sau khi đã xử lý Lệch 1, hai meta là một type
nên truyền thẳng, không cần convert):

```rust
// add_bot_group_message — thay block legacy:
let mut record = self.db.bot_groups()
    .add_message_with_meta(group_id, bot_id, bot_name, text, meta)
    .map_err(api_error)?;
record.message.apply_meta(&record.meta); // no-op safeguard
Ok(record.message)

// list_bot_group_messages — thay dòng legacy:
self.db.bot_groups().list_messages_with_meta(group_id)
    .unwrap_or_default()
    .into_iter()
    .map(|mut r| { r.message.apply_meta(&r.meta); r.message })
    .collect()
```

(Lưu ý phụ cho integrator: `BotGroupMessage` sau lát này có thêm 5 field,
nên `record_from_row` / giá trị trả về trong `add_message_with_meta` của lát
sqlite khi gộp phải điền 5 field đó — từ meta của record — nếu không sẽ lỗi
literal thiếu field; 2 literal tương ứng trên branch này đã có sẵn bản mặc
định để đối chiếu.)

## Kiểm chứng (chạy thật, nguyên văn kết quả)

Môi trường đúng lệnh giao: `sudo ln -sf /usr/lib/x86_64-linux-gnu/liblzma.so.5
/usr/lib/x86_64-linux-gnu/liblzma.so`, toolchain
`~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin/cargo`,
`RUSTC` cùng toolchain, `CARGO_HOME=~/workspace/integ-cargo-home`,
`CARGO_TARGET_DIR=~/workspace/boom_git/target`, luôn `--offline`, chạy trong
worktree `~/workspace/wt-w2-persist-memory`.

### cargo check

```
$ cargo check -p boom-core --offline
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 5m 24s
(exit 0; warning đều là dead-code có từ trước ở tools/pdf-text.rs,
tools/knowledge.rs, tools/mcp.rs — không warning nào ở file lát này chạm)
```

### cargo test — filter gộp các module đã chạm

```
$ cargo test -p boom-core --offline --lib -- bot_groups defaults state server_storage
test result: ok. 91 passed; 0 failed; 0 ignored; 0 measured; 1154 filtered out; finished in 0.49s
```

Trong 91 test có: toàn bộ `server::routes::bot_groups::tests::*` (route test
trên MemoryStorage), `server::defaults::tests::*`, `server::state::tests::*`,
`storage::server_storage::tests::*` và `storage::bot_groups::tests::*` của
**base** (10 test: group/message/dm/reaction/clear — đều pass).

Về `storage::bot_groups` của lát sqlite: **không có trên branch này** — 6
test meta mới (`message_meta_round_trip_full`, …) chỉ tồn tại trên
`worker/w2-persist-sqlite @fd7594d`; branch này chỉ có 10 test gốc của
module đó và chúng pass như trên. Không suy đoán thay cho lát sqlite
(báo cáo của nó ghi 16/16 pass trên branch của nó).

### cargo test — 4 test mới của lát này (filter hẹp, đích danh)

```
$ cargo test -p boom-core --offline --lib -- memory_group_message bot_group_message_meta
test server::defaults::tests::memory_group_message_meta_round_trip_full ... ok
test server::defaults::tests::memory_group_message_meta_is_normalized_at_the_write_boundary ... ok
test server::defaults::tests::memory_group_message_without_meta_reads_back_empty_and_serializes_without_trace_fields ... ok
test storage::server_storage::tests::bot_group_message_meta_on_returned_message ... ok
test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 1241 filtered out
```

Test mới (`server/defaults.rs:1875, 1915, 1953`; `storage/server_storage_tests.rs:401`):

- `memory_group_message_meta_round_trip_full` — ghi đủ plan (2 step) /
  thought / narration / synthesis=true → message trả về và `list` đọc lại
  khớp từng field; thêm message handoff `__dm__` chỉ mang `dm_id` → đọc lại
  khớp.
- `memory_group_message_without_meta_reads_back_empty_and_serializes_without_trace_fields`
  — ghi `GroupMessageMeta::default()` → meta rỗng, và JSON serialize
  **không chứa** bất kỳ key nào trong `plan/thought/narration/synthesis/dm_id`
  (§1.2 byte-identical); message có trace thì JSON có đủ field phẳng.
- `memory_group_message_meta_is_normalized_at_the_write_boundary` — chuỗi
  rỗng/trắng → `None`, status `"bogus"` → `"pending"` (parity với đường ghi
  SQLite).
- `bot_group_message_meta_on_returned_message` — qua `SqliteStorage`:
  message trả về từ `add_bot_group_message` mang meta đã truyền (phần bền
  xuống cột là Lệch 2 ở trên).

## Không làm (đúng lệnh)

- Không capture meta ở route (3 điểm route chỉ truyền meta rỗng + comment
  chờ persist-routes), không sửa logic `persist_reply` / forwarder.
- Không đụng `storage/schema.sql`; `storage/mod.rs` không đổi (re-export
  `GroupMessageMeta` từ storage là việc integrator khi xử lý Lệch 1).
- Không đụng frontend, không đụng `BotGroupManager` / `GroupManager.tsx`,
  không làm last_message preview.
