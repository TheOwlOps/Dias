# REPORT — sidebar-avatar: MemberAvatarStack

- Worktree: `~/workspace/wt-gui-sidebar-avatar`
- Branch: `worker/gui-sidebar-avatar` (tạo từ `origin/main` @ `8947859`)
- File tracked duy nhất sửa: `boom-desktop/src/components/BotGroupManager.tsx`
  — chỉ trong hàm `MemberAvatarStack` (trước đây dòng 269–289).
  Không sửa `NewGroupModal` / `DeleteGroupModal` / `GroupListView` /
  `GroupDetailView` hay bất kỳ file tracked nào khác.

## API mới (tất cả additive / optional)

```ts
export function MemberAvatarStack({
  bots,
  size = 28,
  max = 5,                                  // MỚI
  chiefId,                                  // MỚI: string | null | undefined
  layout = "overlap",                       // MỚI: "overlap" | "grid"
}: {
  bots: BotRef[];
  size?: number;
  max?: number;                             // default 5 — như hard-code cũ
  chiefId?: string | null;
  layout?: "overlap" | "grid";              // default "overlap"
})
```

Mọi caller hiện hữu không truyền prop mới nên giữ nguyên hành vi/render:

- `BotGroupManager.tsx` (GroupListView): `<MemberAvatarStack bots={members} />`
- `GroupChatView.tsx`: `<MemberAvatarStack bots={members} size={36} />` (×2)
- `Sidebar.tsx`: `<MemberAvatarStack bots={members} size={40} />`

## Hành vi

### Chief-first (cả hai layout)

- Có `chiefId` và tìm thấy trong `bots`: chief được đưa lên đầu; thứ tự
  tương đối của các member còn lại giữ nguyên (stable, không sort, không
  mutate mảng gốc — dựng mảng mới bằng slice/spread).
- `chiefId` trống / `null` / không tìm thấy / chief đã ở đầu: thứ tự y
  nguyên như input.

### layout="overlap" (default)

- Giữ nguyên hình dạng cũ: `slice(0, max)` (default `max = 5`, trước đây
  hard-code 5), các avatar chồng nhau `marginLeft: -8` (trừ phần tử đầu),
  vòng `ring-2 ring-[var(--surface)]`, badge `+N` tròn
  `size × size`, nền `var(--surface-2)`, `text-xs` khi
  `N = ordered.length - shown.length > 0`.
- Thay đổi duy nhất so với cũ: a11y ở dưới + chief-first khi caller truyền
  `chiefId` + giới hạn slice nay theo `max`.

### layout="grid" (mới, chưa caller nào dùng)

- Container: đúng `size × size` (inline `width/height: size`), CSS grid
  2×2 (`gridTemplateColumns/Rows: repeat(2, cellSize)`, `gap: 2`),
  class `grid shrink-0`.
- Mỗi ô avatar: `BotAvatar` với `size = Math.floor(size / 2) - 1`
  (ví dụ `size=40 → 19`, `size=36 → 17`, `size=28 → 13`).
- Tối đa 4 ô:
  - `≤ 4` member: hiển thị tất cả (tối đa 4 avatar), không badge.
  - `> 4` member: 3 avatar đầu + ô thứ 4 là badge.
    Tính toán rõ ràng: badge không phải một avatar, nên nó đại diện cho
    mọi member chưa được hiển thị dưới dạng avatar:
    `gridExtra = ordered.length - 3`
    (ví dụ 5 member → `+2`, 6 member → `+3`, 7 member → `+4`).
  - Badge: nền `var(--surface-2)` (class `bg-[var(--surface-2)]`),
    chữ 10px (inline `fontSize: 10`), kích thước `cellSize × cellSize`,
    tròn (`rounded-full`), `aria-hidden="true"`.

### Avatar props / status

- Cả hai layout vẫn truyền y hệt như cũ cho `BotAvatar`:
  `botId={b.id}`, `avatarVariant={b.avatar_variant}`,
  `color={b.avatar_color ?? undefined}`, `name={b.name}`,
  `emoji={b.avatar_emoji}`, `status="idle"` — không fake status.

## A11y

- Root (cả hai layout) có `role="img"`, `title` và `aria-label` cùng là
  danh sách tên member thật (theo thứ tự hiển thị, tức chief trước nếu có
  `chiefId`) nối bằng `", "` — từ trường `name` của `BotRef`, không bịa.
- Danh sách rỗng: `label = ""` nên `aria-label=""` và `title=""`.
- Badge `+N` ở cả overlap và grid đều có `aria-hidden="true"` (số lượng
  thừa đã nằm trong danh sách tên đầy đủ của root).

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **PASS**
  (exit 0, output rỗng / 0 lỗi).
  - Worktree không có `node_modules` riêng nên đã symlink tạm từ main
    tree (`~/workspace/boom_git/boom-desktop/node_modules`); symlink này
    bị `.gitignore` bỏ qua (`node_modules`), không commit, và đã gỡ trước
    khi commit.
  - Đã chạy lại một lần sạch độc lập để xác nhận: exit 0, log 0 dòng.
- `git diff` trước commit: chỉ 1 file tracked thay đổi
  (`BotGroupManager.tsx`, khu vực `MemberAvatarStack`) + file REPORT này.

## Rủi ro cho caller hiện hữu

- Thấp. Không caller nào phải sửa: prop mới đều optional, default giữ
  nguyên (`max=5`, `layout="overlap"`, không chief).
- Khác biệt render duy nhất mà caller cũ nhìn thấy: root nay có
  `role="img"` / `title` / `aria-label` (tooltip trình duyệt sẽ hiện danh
  sách tên member khi hover stack, và screen reader đọc stack như một
  ảnh có nhãn thay vì từng avatar rời) — đây là yêu cầu a11y của đợt này,
  không đổi kích thước/layout/handler click của các vùng cha
  (`article`/`button` bọc ngoài không bị chạm tới).
- Layout `"grid"` là opt-in hoàn toàn; không truyền thì không kích hoạt.
