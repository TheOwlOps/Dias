# REPORT — worker/gui-empty-plain (cụm 7: Empty states + onboarding)

- **Branch:** `worker/gui-empty-plain` (worktree `~/workspace/wt-gui-empty-plain`, tạo từ `origin/main` @ `44c68ae`)
- **File tracked duy nhất sửa:** `boom-desktop/src/components/EmptyState.tsx`
- **File thêm:** `REPORT-empty-plain.md` (file này, ở gốc worktree)
- Không sửa `GroupChatView.tsx`, `teamchat.css`, `lib/botGroups.ts`, `locales/*.json` hay file nào khác. Không push/merge.

## Thay đổi (theo thiết kế đã chốt — empty-design, Scope B)

1. **`secondaryAction?: EmptyStateAction`** (cùng dạng object `{ label, onClick }` như `action` hiện có):
   - Chỉ render khi có đủ cả `label` và `onClick` (`showSecondary = Boolean(secondaryAction?.label && secondaryAction?.onClick)`).
   - Style thứ cấp phân biệt với nút chính: `border border-[var(--border)] bg-[var(--surface-2)] text-[var(--text)] hover:bg-[var(--surface-hover)]` — copy nguyên mẫu nút thứ cấp đã có của `BoomiEmptyState`, thay cho nền `bg-[var(--accent)]` của nút chính (nút chính giữ nguyên 100% class accent/hover).
   - Nút chính + nút phụ xếp cùng một hàng: `mt-2 flex flex-wrap items-center justify-center gap-2`. `mt-2` chuyển từ nút chính lên container hàng nút — với trường hợp chỉ có 1 nút, khoảng cách thị giác không đổi.
2. **`children?: ReactNode`** — render trần (không bọc thêm div) ngay dưới `hint`, trên hàng nút; không truyền thì không render gì thêm.
3. **Doc-comment quy ước đặt tên** trên component: `EmptyState` giữ dạng object (`action`/`secondaryAction`) trong khi `BoomiEmptyState` giữ dạng phẳng di sản (`actionLabel`/`onAction`) — semantics giống nhau (chỉ render nút khi có đủ label + handler); ghi rõ không "thống nhất" hai API vì sẽ phá call-site hiện hữu mà không có lợi ích.
4. Không đổi `role="status"`, layout gốc (`fade-in flex h-full flex-col …`), vòng tròn icon (`h-11 w-11 rounded-full border bg-[var(--surface-2)]`, icon `h-5 w-5`), title/hint.

## Tương thích ngược — call-site đã kiểm chứng

Tìm toàn bộ usage của `EmptyState` trong `boom-desktop/src` (grep, kể cả `ChatView.tsx` — file đó chỉ dùng `BoomiEmptyState`):

| Call-site | Props truyền | Ảnh hưởng |
|---|---|---|
| `components/ChannelMonitor.tsx:312` | `icon`, `title`, `hint` | Không đổi — không action/secondary/children ⇒ hàng nút không render, `children` rỗng |
| `components/GroupManager.tsx:586` | `icon`, `title`, `hint` | Không đổi — như trên |
| `components/GroupManager.tsx:592` | `icon`, `title`, `hint` | Không đổi — như trên |

Không call-site nào hiện truyền `action` (grep xác nhận), nên việc bọc nút chính vào hàng flex không chạm tới bất kỳ màn hình hiện hữu nào. Các usage `BoomiEmptyState` (ToolManager, BotGroupManager, GroupChatView, Sidebar, Marketplace, ChatView) không thuộc file này và không bị chạm.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules symlink ignored từ main tree, không commit): **exit 0, không có output lỗi** — sạch.
- `git diff` tự rà: chỉ `EmptyState.tsx` thay đổi (+ REPORT này khi commit); `git status` ngoài hai file trên chỉ có symlink `node_modules` ở trạng thái ignored (`!!`).

## Rủi ro

- Thấp. Mọi prop mới đều optional; đường render cũ giữ nguyên khi không dùng prop mới.
- `--surface-hover` chưa được định nghĩa trong `tokens/theme.css` (chỉ được dùng ở `tokens/components.css` và `BoomiEmptyState`) — hover của nút phụ sẽ no-op giống hệt nút thứ cấp hiện hữu của `BoomiEmptyState`; đây là hành vi có sẵn của codebase, không phải hồi quy do thay đổi này. Nếu sau này token được định nghĩa, cả hai nút tự nhận hiệu ứng.
- Chưa có call-site nào dùng `secondaryAction`/`children` — đây là hạ tầng theo Scope B cho các cụm onboarding tiếp theo wire vào, không phải code trang trí tự phát (theo đúng thiết kế đã chốt).
