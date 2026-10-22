# REPORT — worker/gui-dm-status (cụm 4: DmHandoffCard)

## Phạm vi

- Worktree: `~/workspace/wt-gui-dm-status`, branch `worker/gui-dm-status`, tạo từ `origin/main` (`44c68ae`).
- File tracked duy nhất được tạo trong code: `boom-desktop/src/components/DmStatusPill.tsx` (+ report này ở gốc worktree).
- Không sửa: `DmHandoffCard.tsx`, `teamchat.css`, `GroupChatView.tsx`, `lib/botGroups.ts`, `locales/*.json` hay bất kỳ file nào khác. Không push/merge.

## Đã làm — `DmStatusPill`

- Export `DmStatusPill({ status }: { status: BotDM["status"] })`, dùng `useLanguage()` từ `../lib/language`; `BotDM` import dạng `type` từ `../lib/botGroups`.
- Status là union đóng `BotDM["status"]` (`"pending" | "replied" | "timeout" | "failed"` trong `lib/botGroups.ts`). Component **không** coerce/fallback: không có nhánh default, không ép status lạ thành Pending — hành vi fallback cũ (ternary trong `DmHandoffCard` coi mọi giá trị lạ là Pending) bị loại bỏ ở component này.
- Ánh xạ exhaustive bằng một `Record<BotDM["status"], { icon: LucideIcon; labelKey: string; modifier: string }>` — backend thêm status mới sẽ lỗi type tại map này cho tới khi pill xử lý tường minh.

| status    | icon (lucide-react) | i18n key          | modifier class |
|-----------|---------------------|-------------------|----------------|
| `replied` | `CheckCircle2`      | `dm.statusReplied` | `is-replied`  |
| `pending` | `Clock`             | `dm.statusPending` | `is-pending`  |
| `timeout` | `TimerOff`          | `dm.statusTimeout` | `is-timeout`  |
| `failed`  | `AlertTriangle`     | `dm.statusFailed`  | `is-failed`   |

- Render: `<span className="dm-status-pill <modifier>">` chứa icon `aria-hidden="true"` (`size={12}`) + nhãn chữ từ `t(labelKey)` luôn hiển thị (không color-only).
- Đầu file có comment ngắn: lý do tách pill (exhaustive map thay fallback Pending + tái dùng tiềm năng cho DM inbox vì cùng dùng union `BotDM`) và lý do không tạo CSS riêng.
- Cả 4 key `dm.status*` đã tồn tại sẵn trong cả 8 locale (`boom-desktop/public/locales/*.json`) — không cần sửa locale.

## Kiểm chứng

- `npx tsc --noEmit` trong `boom-desktop` của worktree: **sạch, exit 0, không output lỗi**.
  - Worktree không có `node_modules` nên đã symlink từ main tree (`~/workspace/boom_git/boom-desktop/node_modules`); symlink này bị `.gitignore` bỏ qua (`node_modules`, .gitignore:64), không commit.
- Tự rà diff trước commit: chỉ 2 file mới (`DmStatusPill.tsx`, `REPORT-dm-status.md`), không file nào khác bị chạm.

## Dependency CSS / wiring (chưa làm — thuộc bước tích hợp)

- Component này **không import CSS**. Các class `dm-status-pill`, `is-replied`, `is-pending`, `is-timeout`, `is-failed` thuộc `DmHandoffCard.css` do worker `dm-css` cung cấp; khi tích hợp, `DmHandoffCard` sẽ import stylesheet đó (đã ghi rõ trong comment đầu file).
- Wiring còn lại ở bước tích hợp (ngoài phạm vi worker này, không tự sửa):
  - `DmHandoffCard` import và dùng `<DmStatusPill status={...} />` thay cho ternary `statusLabel` + span `dm-status dm-status-*` hiện tại.
  - Lưu ý kiểu: state `dm` trong `DmHandoffCard` hiện khai `status: string` (object inline), truyền thẳng vào `DmStatusPill` sẽ lỗi type — lúc tích hợp cần đổi state đó sang `BotDM` (hoặc narrow về `BotDM["status"]`) thì mới nối được; đó là chủ ý của union đóng, không phải lỗi của pill.
