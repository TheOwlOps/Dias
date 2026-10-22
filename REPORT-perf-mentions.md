# REPORT — perf-mentions (cụm 7, Group UI đợt 2, wave 2)

**Base:** `main @ 190a48f` · **Branch:** `worker/w2-perf-mentions`
**Thiết kế nguồn:** `REPORT-perf-design.md` §1 (worker/w2-perf-design) — cổng benchmark §1.5, thiết kế cache §1.4, 7 bất biến.

## Kết luận ngắn

1. **Bước 1 (bắt buộc) — ĐÃ LÀM:** memo hoá điểm gọi C (`audienceHasIgnoredMentions`) trong `GroupChatView`.
2. **Bước 2 (cổng benchmark) — DƯỚI NGƯỠNG ở cả hai fixture** theo số median → **bước 3 (cache `findMentions`) KHÔNG làm**, bước 4 (test cache) không áp dụng. Đúng chỉ thị thiết kế §1.3/§1.5: benchmark không ủng hộ thì dừng ở bước 1, không code cache trang trí.

## 1. Thay đổi đã làm — memo điểm gọi C

File duy nhất sửa: `boom-desktop/src/components/GroupChatView.tsx` (đúng điểm gọi, không đụng vùng message list/inspector).

Trước (dòng 653 @190a48f) — chạy thẳng trong thân render, mọi re-render kể cả mỗi frame flush stream ở chế độ fanout:

```tsx
const mentionsIgnored = audienceHasIgnoredMentions(audience, input, members);
```

Sau:

```tsx
const mentionsIgnored = useMemo(
  () => audienceHasIgnoredMentions(audience, input, members),
  [audience, input, members],
);
```

Deps `[audience, input, members]` đúng theo thiết kế §1.2 (phương án "memo hoá riêng"). Hệ quả: trong fanout + stream, `findMentions` không còn quét lại theo nhịp frame khi `input`/`members` không đổi. Không đổi hành vi/giao diện.

## 2. Benchmark cổng (§1.5) — số chạy thật

**Phương pháp:** bench tạm bằng vitest trên chính cây này (file `__bench_findMentions.test.ts`, **đã xoá trước khi commit, không commit script**), gọi `findMentions` thật từ `lib/botGroups.ts` (code chưa cache). Fixture đúng §1.5: 6 members gồm tên nhiều từ `"Ala List"` và tên có ký tự regex `"A+B"`; draft typical đúng 280 ký tự chứa 3 mention; worst đúng 10.000 ký tự chứa 3 mention. Kết quả hàm trả đúng 3 bot ở cả hai fixture (`bot-ala-list, bot-aplusb, bot-bee`). Máy: VM Linux dùng chung (2 CPU, có worker đợt 2 chạy song song → nhiễu cao, xem dưới).

### 2.1 Theo đúng thủ tục §1.5 (10.000 vòng/lượt, 3 run, lấy median)

| Fixture | Runs (ms/call) | Median (ms/call) | Ngưỡng | Đạt? |
|---|---|---|---|---|
| typical (280 ký tự) | 0,0394 / 0,0470 / 0,0532 | **0,0470** | ≥ 0,05 | Không |
| worst (10.000 ký tự) | 0,0749 / 0,0787 / 0,0926 | **0,0787** | ≥ 0,5 | Không (thấp hơn ~6 lần) |

### 2.2 Chạy lặp mở rộng để kiểm nhiễu (không đổi kết luận)

Thêm 5 phiên độc lập (10k vòng; và 2 phiên dài 50k vòng typical / 20k vòng worst, 5 run):

| Fixture | Các median theo phiên (ms/call) | Median của các median |
|---|---|---|
| typical | 0,0470 · 0,0472 · 0,0395 · 0,0640 · 0,0466 · 0,0407 | **≈ 0,0468** |
| worst | 0,0787 · 0,1089 · 0,0659 · 0,1228 · 0,1176 · 0,0561 | **≈ 0,09** |

Ghi nhận trung thực: typical nằm **sát** ngưỡng 0,05 — từng run đơn lẻ có lúc vượt (tối đa 0,0670) — nhưng median mọi phiên dài đều < 0,05, và worst thấp hơn ngưỡng của nó 4–8 lần ở mọi phiên. Theo cổng viết tại §1.5 (so bằng số đo benchmark, không nới), **cả hai điều kiện đều không đạt**.

### 2.3 Quyết định

- **KHÔNG cài cache WeakMap cho `findMentions`** (§1.4 giữ làm thiết kế dự phòng: nếu sau này số đo trên máy người dùng thật cho thấy ≥ ngưỡng, lát sau áp nguyên §1.4 + 6 test §1.6, gồm bất biến first-in-sorted thắng khi trùng tên).
- Số "sau" cho `findMentions`: không có — hàm không đổi một ký tự; khoản tiết kiệm của lát này đến từ bước 1 (bớt số lần gọi theo frame trong fanout), không phải từ chi phí mỗi lần gọi.

## 3. Kiểm chứng

- `npx tsc --noEmit` (boom-desktop, node_modules symlink từ cây main): **sạch, exit 0**.
- `npm test` (vitest run): **81/81 pass** — `botGroups.test.ts` **40/40 nguyên vẹn** (10 case `findMentions` cũ không sửa), `GroupMessageParts.test.ts` 26/26, `slashCommands.test.ts` 15/15.
- Bench file tạm đã xoá; `git status` chỉ còn `GroupChatView.tsx` (sửa) + file REPORT này.
- Không đụng: `BotGroupManager` default export, `components/GroupManager.tsx`, `lib/botGroups.ts`, `lib/groupAudience.ts`, vùng message list/inspector của `GroupChatView`.
