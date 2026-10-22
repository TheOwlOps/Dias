# REPORT — perf-avatar: tối ưu render BotAvatar (cụm 12, Scope B)

- Worktree: `~/workspace/wt-gui-perf-avatar`, branch `worker/gui-perf-avatar`, base `origin/main` @ `44c68ae`.
- File tracked duy nhất sửa: `boom-desktop/src/components/BotAvatar.tsx` (+79/−56). File này là report, không sửa `BotAvatar.css`, `GroupChatView.tsx`, `teamchat.css`, locales hay file nào khác. Không push/merge.
- Tính chất: lát hiệu năng thuần, **static audit — chưa đo benchmark/profiler nên KHÔNG tuyên bố % cải thiện**.

## Thay đổi cụ thể

1. **`React.memo` (bail-out)** — `export function BotAvatar(...)` → `export const BotAvatar = memo(function BotAvatar(...))`. Bề mặt export giữ nguyên: vẫn là named export `BotAvatar` (file gốc không có default export), tên hàm giữ nguyên cho DevTools. Toàn bộ props đều là primitive (`botId`/`name`/`emoji`/`color`/`avatarVariant`: string, `size`: number, `status`: union string, `animated`: boolean, `className`: string) nên shallow compare mặc định là đủ — không custom comparator.
2. **Hoist `STATUS_MOTIONS` (allocation)** — `new Set([...7 status...])` trước đây nằm trong thân component (cấp phát mới mỗi render) nay là hằng cấp module cạnh `EYE_TRAVEL`/`BG`, khởi tạo đúng 1 lần. Nội dung set và logic suy ra `motion` không đổi.
3. **`useMemo` cho cụm giá trị suy ra (allocation + identity ổn định)** — một memo trả `{variant, bodyColor, eyeColor, glow, cls, style}`, deps `[botId, avatarVariant, color, status, animated, size, className]`. Đối chiếu biến thật trong file:
   - `variant = resolveAvatarVariant(botId, avatarVariant)` (hash djb2), `bodyColor = botColor(botId, color)` (regex + hash) — chỉ phụ thuộc `botId/avatarVariant/color`.
   - `eyeColor = eyeColorFor(bodyColor)`, `glow = hexGlow(bodyColor)` (parse hex) — chỉ qua `bodyColor`; hai giá trị này chỉ được tiêu thụ gấp vào `style` (`--blob-eye`/`--blob-glow`) nên destructure ngoài chỉ lấy `{variant, bodyColor, cls, style}`.
   - `motion` ← `animated/status/variant`; `cls` ← `variant/motion/status/className`; `style` ← `size/bodyColor/eyeColor/glow` (trước đây là object literal inline trong JSX, tạo mới mỗi render).
   - Deps gộp là superset chính xác của mọi input trên — không thiếu dep. `name` cố ý không vào deps: chỉ dùng trực tiếp cho `aria-label` khi render thật; `emoji` bị `void` (không render) như cũ. Object `style` ổn định danh tính giữa các render không đổi prop cũng giúp React bỏ qua cập nhật style trên DOM.
4. **`useCallback` cho handler (identity ổn định)** — `trackCursor` với deps thật `[animated, status]` (thân handler chỉ đọc hai prop này + `ref`/`EYE_TRAVEL`); `resetEyes` với deps thật `[]` (chỉ đọc `ref` — ref ổn định). Thân hai handler chép nguyên văn, kể cả ngưỡng `EYE_TRAVEL = 5` và công thức `mag = min(EYE_TRAVEL, dist/6)`.

## Không đổi (bảo toàn hành vi/hình thức)

- `SHAPES` (12 shape), mọi helper export và chữ ký: `botHue`/`botVariant`/`botAccent`/`botColor`/`eyeColorFor`/`isAvatarVariant`/`resolveAvatarVariant`, hằng `BOT_AVATAR_VARIANTS`/`BOT_AVATAR_COLORS`, types `BotAvatarStatus`/`BotAvatarVariant` — nguyên văn.
- CSS, class names sinh ra (`blob-avatar--*`), gradient/`shade()` calls, cấu trúc SVG/DOM, `role="img"`/`aria-label`.
- Effect idle-glance: không đụng — deps vẫn `[animated, status]`, timing/logic/`hovering` nguyên văn.
- Giá trị mặc định props (`size=36`, `status="idle"`, `animated=true`, `className=""`) nguyên văn.

## Phân loại tác dụng

| Loại | Mục |
|---|---|
| Bail-out (bỏ qua render) | `memo`: cha re-render với props primitive không đổi → BotAvatar con không chạy lại thân hàm: không dựng lại cây SVG/`SHAPES[variant].body(paint)`, không chạy `shade()`, không tạo lại handler/style. Đây là lợi ích chính ở các list đông avatar (Sidebar, roster/inspector group). |
| Allocation (giảm cấp phát khi render thật) | `STATUS_MOTIONS` 1 lần thay vì mỗi render; `useMemo` tránh tính lại hash/regex/parse hex + tránh string/object mới; `useCallback` giữ handler ổn định khi `animated/status` không đổi. |

## Giới hạn

- **Chưa đo**: mọi khẳng định trên là suy luận tĩnh từ code; muốn có số phải chạy React Profiler/benchmark riêng (ngoài scope lát này).
- `MemberAvatarStack` (`BotGroupManager.tsx`, ngoài scope, không sửa) tự nó **không** được memo: nó vẫn re-render và tạo lại các `<span>` bọc + style `marginLeft` của chính nó — nhưng từng `BotAvatar` con bên trong sẽ bail-out nhờ lát này vì props nó truyền đều là primitive ổn định (`status="idle"` literal, `size`, các field của bot).
- Các component cha khác cũng vẫn re-render như cũ; lát này chỉ cắt phần việc của `BotAvatar`.
- Khi prop thật sự đổi, BotAvatar vẫn render đầy đủ: node SVG của shape và hai lệnh `shade()` cho gradient vẫn chạy mỗi render thật (cố ý không memo thêm — tránh bọc bừa ngoài thiết kế đã chốt).
- Hai wrapper inline `onMouseMove`/`onMouseLeave` trong JSX vẫn là closure mới ở mỗi render *thật* của BotAvatar; chúng chỉ gọi `trackCursor`/`resetEyes` đã ổn định, và bail-out của `memo` khiến chúng không được tạo lại khi cha re-render thừa.
- `memo` so sánh theo giá trị truyền vào: caller truyền tường minh một giá trị bằng default (vd `size={36}`) so với bỏ hẳn prop (`undefined`) sẽ bị coi là khác nhau ở lần đổi kiểu truyền đó — các call site hiện tại truyền nhất quán, và kết quả render vẫn giống hệt, chỉ mất một lần bail-out.
- `emoji` nằm trong shallow compare dù không render: đổi `emoji` gây một render thừa vô hại (đúng hành vi cũ về mặt kết quả).

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree (node_modules symlink từ main tree, symlink bị gitignore, không commit): **exit 0, không lỗi**.
- `git diff` tự rà: chỉ 1 file code thay đổi, đúng các mục 1–4 ở trên; effect, SHAPES, helpers không có hunk nào.
