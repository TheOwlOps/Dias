# REPORT — Cụm 3 đợt 2 (backend): `last_message` cho group — 1 query thay 1+G request full-history

- **Worker:** `preview-backend`, cụm 3 (Sidebar preview nhẹ), Group UI Boom đợt 2.
- **Branch:** `worker/w2-preview-backend`, worktree `~/workspace/wt-w2-preview-backend`.
- **Stacked:** branch tạo từ ĐẦU `worker/w2-persist-routes @3171e3d` (chuỗi stacked cụm 1: `worker/w2-persist-memory @3e00573` → `worker/w2-persist-routes @3171e3d`, trên `main @190a48f`). Lý do: đúng bản đồ stacked §8 của thiết kế preview — lát này chạm `state.rs` (struct `BotGroup`, kề struct `BotGroupMessage` của cụm 1) và `storage/bot_groups.rs` (mapper group kề mapper message của cụm 1); base trên đầu chuỗi persist giúp tránh vùng routes/state đã đổi chữ ký ở cụm 1 (`Storage::add_bot_group_message` có `meta`, `BotGroupMessage` có 5 field trace phẳng + 18 dòng literal ở `storage/bot_groups.rs`) và để integrator land theo thứ tự persist → preview-backend → preview-frontend. **Không push, không merge, không sửa cây main.**
- **Thiết kế bám theo:** `REPORT-preview-design.md` (`worker/w2-preview-design @696144f`) §1 (SQL), §2 (shape + parity), §3 (lát cắt storage), §7 (test), §8 (bản đồ stacked); `REPORT-preview-audit.md` (`worker/w2-preview-audit @0690456`) §3 (bất biến thứ tự + bẫy tie 2-vs-10); `REPORT-preview-frontend.md` (`worker/w2-preview-frontend @478d0ce`) — shape TS `BotGroupLastMessage` + `parseLastMessage` (epoch giây dạng number → ISO; string giữ nguyên).
- **Không đụng (theo kỷ luật):** `BotGroupManager` default export, `components/GroupManager.tsx` (không thuộc lát này, 0 dòng); toàn bộ vùng message/persist ở nửa dưới `storage/bot_groups.rs` (`add_message`, `list_messages`, `message_from_row`, reactions, DM — giữ nguyên bản base + literal trace của lát memory); trait/meta của cụm 1 trong `state.rs` (chỉ chạm struct `BotGroup` + thêm struct mới cạnh nó); `schema.sql` (0 dòng — index `idx_bot_group_messages_group (group_id, created_at, id)` sẵn có đủ, theo §1.3 của thiết kế); `server/routes/bot_groups.rs` (**0 dòng** — xác nhận ở §4).

---

## 1. Shape field đã chốt (khớp thiết kế §2 + frontend)

`crates/boom-core/src/server/state.rs` — thêm struct ngay sau `BotGroup`, và `BotGroup` thêm đúng 1 field:

```rust
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BotGroup {
    pub id: String,
    pub name: String,
    pub bot_ids: Vec<String>,
    #[serde(default)]
    pub chief_bot_id: Option<String>,
    /// Unix epoch seconds.
    pub created_at: i64,
    #[serde(default)]
    pub last_message: Option<BotGroupLastMessage>,
}

/// Last persisted message of a bot group, embedded in the group object
/// by the list/detail reads so list UIs never fetch full history just
/// for a preview. Field order/names mirror `BotGroupMessage` minus
/// `group_id` (implied) and `reactions` (never needed for a preview).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotGroupLastMessage {
    pub id: String,
    pub bot_id: String,
    pub bot_name: String,
    pub text: String,
    /// Unix epoch seconds (same unit as `BotGroupMessage.created_at`).
    pub created_at: i64,
}
```

JSON ở cả `GET /api/bot-groups` và `GET /api/bot-groups/{id}`:

```jsonc
"last_message": {
  "id": "bmsg_…",
  "bot_id": "bot-coder",
  "bot_name": "Coder",
  "text": "…nguyên văn…",
  "created_at": 1790000000        // NUMBER, epoch GIÂY — khớp parser frontend
} // hoặc null tường minh khi group không có tin
```

- Field **luôn serialize** (không `skip_serializing_if`): `null` (đã tính, rỗng) phân biệt với vắng mặt (backend cũ) — đúng hợp đồng fallback của frontend (`undefined` → legacy, `null` → không fallback).
- `created_at` là `i64` epoch giây dạng **number** — khớp chính xác `BotGroupLastMessage` phía TS + `epochOrIsoToIso`/`parseLastMessage` của lát frontend. **Không có lệch shape.**
- Lệch nhỏ so với snippet §2.1 của thiết kế: derive thêm `PartialEq, Eq` cho `BotGroupLastMessage` (để test khẳng định `last_message == None` / so sánh trực tiếp). Không ảnh hưởng wire format.

## 2. SQL đã dùng (nguyên văn theo thiết kế §1.1)

Trong `BotGroupStore::list()` (`crates/boom-core/src/storage/bot_groups.rs`) — 1 prepared statement cho toàn bộ list, không N+1, không tải full history:

```sql
SELECT g.id, g.name, g.bot_ids, g.chief_bot_id, g.created_at,
       lm.id, lm.bot_id, lm.bot_name, lm.text, lm.created_at
  FROM bot_groups AS g
  LEFT JOIN bot_group_messages AS lm
    ON lm.id = (
         SELECT m.id
           FROM bot_group_messages AS m
          WHERE m.group_id = g.id
          ORDER BY m.created_at DESC, m.id DESC
          LIMIT 1
       )
 ORDER BY g.created_at ASC, g.id ASC;
```

`BotGroupStore::get(id)` dùng cùng SELECT, thêm `WHERE g.id = ?1` trước `ORDER BY` (giữ `ORDER BY` cho diff nhỏ, theo §1.1). Trong code Rust, chuỗi SQL viết bằng line-continuation `\` nên khi gửi xuống SQLite là cùng statement trên một dòng — nội dung SQL không đổi. Không dùng window function (đã bị loại có lý do: `MATERIALIZE` + quét toàn history — audit §2.3 kiểm chứng lại), không sửa schema/index.

Các điểm chạm ở `storage/bot_groups.rs` (chỉ vùng group, nửa trên file):

1. `group_from_row`: đọc thêm cột 5..=9 — cột 5 (`lm.id`) là `Option<String>`; `None` → `last_message: None`, `Some(id)` → dựng `BotGroupLastMessage` từ cột 6..=9. Mapper này chỉ được `get`/`list` dùng, cả hai SELECT cùng đổi nên việc đòi 10 cột là an toàn.
2. `get` / `list`: thay chuỗi SELECT bằng SQL trên. Chữ ký hàm, thứ tự list (`created_at ASC, id ASC` của group) không đổi.
3. `create`: literal thêm `last_message: None` (nhóm mới chưa có tin — đúng sự thật).

Các hàm mutate của store (`add_bot`/`remove_bot`/`set_chief`) khởi đi từ `self.get(...)` nên tự mang theo `last_message` vừa tính — chấp nhận theo thiết kế §2.3 (mutate không đổi tin cuối; response mutate không authoritative).

## 3. Parity `MemoryStorage` (`crates/boom-core/src/server/defaults.rs`) — bắt buộc vì route test chạy trên backend này

3 điểm dựng/đọc theo thiết kế §8, cộng 2 helper nhỏ (`bot_group_last_message`, `with_last_message`) ngay trước `impl Storage for MemoryStorage`:

| Hành vi | Cách làm |
|---|---|
| `create_bot_group` | literal `last_message: None` |
| `list_bot_groups` | sort groups như hiện tại, mỗi group qua `with_last_message` tính lại từ `bot_group_messages` của nó |
| `get_bot_group` | clone group + `with_last_message` tính lại |

**Lựa chọn "tin cuối" ở Memory — ghi rõ theo yêu cầu của task:** `MemoryStorage` lưu tin theo thứ tự chèn (push cuối vec ở `add_bot_group_message`) và `list_bot_group_messages` trả nguyên thứ tự vec, **không sort**. Vì vậy `.last()` trên vec thô là "tin chèn cuối", không phải phần tử cuối theo sort `(created_at ASC, id ASC)` — sẽ sai đúng ca tie của audit (counter 10 chèn sau nhưng sort trước counter 2). Lát này lấy **max theo `(created_at, id)`** (`max_by` so `created_at` rồi `id`), cho đúng phần tử cuối theo sort ở mọi ca, cùng bất biến với probe SQL của SQLite. Đây là **lệch có chủ đích so với chữ §2.3 của thiết kế** (thiết kế ghi `.last()` của vec, dựa trên parity "theo từng backend" ở audit §3.4): kết quả chỉ khác nhau trong ca tie giây ở Memory — max-theo-sort khớp transcript đã sort và khớp SQLite, còn `.last()` thì không; test tie cho Memory (§5) ghim hành vi max này. Giá trị lưu trong map `bot_groups` không authoritative (thêm tin không đụng group row) nên `list`/`get` luôn tính lại; các hàm mutate của Memory trả clone đã lưu (thường `None`/cũ) — cùng quy ước "chỉ GET list/detail authoritative" của thiết kế §2.2.

## 4. Route handler: sửa 0 dòng (đã xác nhận bằng đọc code + `git diff`)

`crates/boom-core/src/server/routes/bot_groups.rs` — `git diff` trên file này = **0 dòng**:

- `list_bot_groups` (handler list): `Json(json!({ "groups": groups, "count": … }))` — serialize thẳng `Vec<BotGroup>` từ `storage.list_bot_groups()`, field tự chảy qua struct.
- `get_bot_group` (handler detail): `json!({ "ok": true, "group": group, "messages": messages })` — cùng cơ chế.

File test đi kèm route (`server/routes/bot_groups_tests.rs`) có thêm test mới (§5) — đó là file test, không phải handler. `storage/server_storage.rs` (impl trait trên SQLite) cũng **0 dòng logic**: `list_bot_groups`/`get_bot_group` chỉ chuyển tiếp `db.bot_groups().list()/.get()` (chỉ thêm 1 test parity ở `server_storage_tests.rs`).

## 5. Điểm dựng `BotGroup` đã phủ (grep toàn crate trước/sau)

Grep `BotGroup {` trên toàn `crates/` ở base cho đúng 3 điểm dựng literal, và cả 3 đã điền field:

| # | Điểm | Giá trị `last_message` |
|---|---|---|
| 1 | `storage/bot_groups.rs` — `group_from_row` (dùng bởi `get`/`list`) | từ JOIN probe (cột 5..=9), `None` khi NULL |
| 2 | `storage/bot_groups.rs` — `create` | `None` (nhóm mới) |
| 3 | `server/defaults.rs` — `create_bot_group` (MemoryStorage) | `None` (nhóm mới); `list`/`get` tính lại bằng max `(created_at, id)` |

Không còn constructor `BotGroup` nào khác trong crate (grep lại sau khi code: chỉ còn 3 điểm trên + định nghĩa struct + helper `with_last_message` nhận `BotGroup` làm tham số, không dựng mới). Không điểm nào nằm trong file cấm/vùng cấm — không phải dừng ở đâu cả.

## 6. Kiểm chứng chạy THẬT (số thật)

Toolchain: `~/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/bin/cargo`, `RUSTC` cùng toolchain, `CARGO_HOME=~/workspace/integ-cargo-home`, `CARGO_TARGET_DIR=~/workspace/boom_git/target`, luôn `--offline`. `liblzma.so` đã có sẵn (không phải tạo symlink).

| Lệnh | Trước (base `3171e3d`) | Sau lát này |
|---|---|---|
| `cargo test -p boom-core --offline --lib -- bot_groups defaults state server_storage` | **101 passed / 0 failed** (1154 filtered out) | **109 passed / 0 failed** (1154 filtered out) |
| `cargo test -p boom-core --offline --lib -- last_message` | — | **8 passed / 0 failed** (1255 filtered out) |

Chênh lệch đúng **+8 test mới, 0 regression**:

| Test mới | Khẳng định |
|---|---|
| `storage::bot_groups::list_returns_last_message_per_group` | 3 group (nhiều tin / 1 tin / rỗng) trên SQLite: mỗi group đúng preview của mình; rỗng → `None` ở cả list và get; bất biến `last_message.id == list_messages().last().id`; `create` trả `None` |
| `storage::bot_groups::last_message_tie_break_matches_list_messages` | **Ca tie 2-vs-10 của audit**: chèn thẳng SQL 3 row — `bmsg_100_1_0` (t=100), `bmsg_100_1_2` (t=200, chèn trước), `bmsg_100_1_10` (t=200, chèn sau) → sort `(created_at, id)` là `[_0, _10, _2]`, `last_message` phải là **`bmsg_100_1_2`** (cuối theo sort TEXT, KHÔNG phải tin chèn cuối) ở cả `get` và `list`, khớp `list_messages().last()` |
| `storage::bot_groups::last_message_follows_clear_and_new_message` | Sau `clear_messages` → `last_message == None` ở get + list, group còn nguyên; thêm tin mới → preview là tin mới |
| `server::defaults::memory_last_message_matches_sorted_last_and_empty_is_none` | Cùng bất biến + rỗng + clear trên MemoryStorage (list và get) |
| `server::defaults::memory_last_message_tie_uses_sort_order_not_insertion_order` | Ca tie 2-vs-10 trên Memory (đẩy thẳng 2 `BotGroupMessage` cùng `created_at=200`, counter 2 chèn trước counter 10 vào vec) → preview là counter 2 — chứng minh đường max-theo-sort, không phải `.last()` theo thứ tự chèn |
| `storage::server_storage::bot_group_last_message_via_trait` | Parity qua trait SQLite (`SqliteStorage`): create/rỗng → `None`; sau 2 tin, get + list mang preview đúng, khớp `list_bot_group_messages().last()` |
| `server::routes::bot_groups::list_and_detail_carry_last_message_with_exact_shape` | Route trên MemoryStorage: GET list + GET detail đều chứa `last_message` object đúng shape (`id`/`bot_id`/`bot_name`/`text`, `created_at` là **number** = epoch giây, bằng `created_at` của tin) |
| `server::routes::bot_groups::list_and_detail_empty_group_last_message_is_null` | Group rỗng: key `last_message` **có mặt và bằng `null`** (không vắng mặt) ở cả list và detail |

Lưu ý đúng thực tế của branch stacked này: test `storage::bot_groups` của lát persist-sqlite **không có** trên branch này (nhánh đó chưa land vào chuỗi này) — các test storage ở trên là test gốc của base (10 test) + 3 test mới của lát này; số nền 101 đã gồm test gốc của base + test của 2 lát persist (memory + routes), đối chiếu khớp số trong commit message của `3171e3d` (101 = 91 trên persist-memory + 10 của persist-routes).

Chưa verify runtime/pixel phía frontend (ngoài phạm vi lát backend; lát frontend có fallback + test riêng). `Cargo.lock` bị cargo tự chạm 1 dòng version khi chạy test — đã revert, không nằm trong commit.

## 7. Lệch so với thiết kế / frontend (tổng kết)

1. **Memory "tin cuối" = max theo `(created_at, id)`, không phải `.last()` của vec** — lệch chữ §2.3 của thiết kế, theo đúng chỉ dẫn của task khi kiểm tra thấy Memory không sort khi lưu; semantics cuối cùng (khớp phần tử cuối đã sort, khớp SQLite kể cả ca tie) mạnh hơn parity-từng-backend của audit §3.4. Đã ghim bằng test tie riêng cho Memory.
2. **`BotGroupLastMessage` derive thêm `PartialEq, Eq`** so với snippet §2.1 — chỉ phục vụ khẳng định trong test, không đổi wire format.
3. **Shape/field/`created_at` number: khớp 100% thiết kế + frontend** (`BotGroupLastMessage` TS, `parseLastMessage`, `epochOrIsoToIso`) — không có lệch nào buộc frontend phải sửa.
4. Route handler sửa **0 dòng** như kỳ vọng của thiết kế §3; các file test (`bot_groups_tests.rs`, `server_storage_tests.rs`) có thêm test — ngoài "0 dòng" đó nhưng thuộc phạm vi test bắt buộc của task.

## 8. Handoff tóm tắt

Shape đã chốt: `last_message: {id, bot_id, bot_name, text, created_at: number (epoch giây)} | null` nhúng trong group object ở cả GET list lẫn detail, luôn có mặt. SQL đã dùng: 1 statement `LEFT JOIN` với correlated subquery probe `ORDER BY created_at DESC, id DESC LIMIT 1` (§2, nguyên văn) trong `BotGroupStore::list/get`, index sẵn có đủ, không sửa schema. Số test thật: nền 101 → **109 passed / 0 failed** trên filter `bot_groups defaults state server_storage`, trong đó **8/8 test `last_message` mới pass** (SQLite + Memory + trait + route; gồm ca tie 2-vs-10 khẳng định tin counter 2 thắng theo sort). Điểm dựng `BotGroup` đã phủ: 3/3 (group_from_row, create SQLite, create Memory) + list/get Memory tính lại. Lệch: chỉ 2 mục ở §7 (max-theo-sort cho Memory thay `.last()`; thêm `PartialEq, Eq` derive) — không lệch shape với frontend.
