# REPORT — streamfe-render (cụm 2, Group UI đợt 2): wiring render cho message đã persist trong GroupChatView

- **Vai trò:** worker code `streamfe-render`. **Base:** `main @ 190a48f`, branch `worker/w2-streamfe-render`, worktree `~/workspace/wt-w2-streamfe-render`.
- **Thiết kế bám theo:** `REPORT-streamfe-design.md` (commit `06646a5`, branch `worker/w2-streamfe-design`) §2–§4 + §6, contract `REPORT-persist-design.md` (branch `worker/w2-persist-design`) §1/§5, và đính chính của coordinator (5 điểm) — bản chốt thắng brief gốc ở mọi chỗ khác nhau (xem §5 dưới đây).
- **Phạm vi đã sửa:** `boom-desktop/src/components/GroupChatView.tsx` + `boom-desktop/public/locales/*.json` ×8. **Không sửa:** `lib/botGroups.ts`, `components/GroupMessageParts.tsx`, `styles/teamchat.css` (lý do ở §4), vùng inspector của `GroupChatView` (cụm 7), `BotGroupManager` default export, `components/GroupManager.tsx`.

## 1. Những gì đã làm (đối chiếu thiết kế §2–§4)

### 1.1 Mount extras đã persist (§2.1)
- Import `GroupMessageStreamExtras` từ `./GroupMessageParts` (component do lát `streamfe-parts` cung cấp) và mount **ngay trên** `GroupMessageBody` trong `.tc-msg-body`, đúng thứ tự live `plan → thought → narration → text` để bố cục không nhảy khi bong bóng stream được thay bằng message đã persist.
- Điều kiện render đúng thiết kế: `!isYou && (m.plan?.length || m.thought || m.narration)`.

### 1.2 Badge tổng hợp của chief (§2.3)
- Trong `.tc-msg-head`, ngay sau `.tc-msg-name` và trước timestamp: `m.synthesis === true` → `<span className="group-synthesis-badge" title={t("group.synthesis")}><Crown size={10}/> {t("group.synthesis")}</span>` (`Crown` đã có sẵn trong import lucide của file).
- **Không** dùng heuristic `bot_id === chief_bot_id` ở bất kỳ đâu (đúng lệnh cấm của thiết kế: chief trả lời trực tiếp cũng mang bot_id đó).

### 1.3 Snapshot buffers vào reply entries (§2.3 + đính chính điểm 5)
- Khi lượt kết thúc (`setStreamBots([])`), helper `streamSnapshot(botId)` chụp buffer live của từng bot: `plan` (chỉ khi khác rỗng; status lạ → `"pending"`, status hợp lệ giữ nguyên theo union `pending|in_progress|blocked|done`), `thought`/`narration` (rỗng → `undefined`).
- `replyEntries` gắn snapshot theo `r.bot_id`; entry chief gắn snapshot theo `result.chief.bot_id` **và** `synthesis: result.chief.synthesis` (marker tường minh do lát lib suy ra từ `delegated` của backend — xem §3). Nhờ vậy badge + extras sống ngay trong lượt, không phải chờ reload; sau reload cùng dữ liệu đến từ parser của lát lib, render không phân biệt nguồn.
- Entry DM live gắn thêm `dm_id: d.id` (khớp contract persist §1/§5).

### 1.4 Handoff sau reload (§3 + persist §5)
- Điều kiện mount `DmHandoffCard`: `m.bot_id === "__dm__" || m.dm_id` — card được nuôi từ **dữ liệu persist trên chính message** (không phụ thuộc state live nào của lượt hiện tại) nên render y hệt sau reload.
- Khi message chỉ còn `dm_id` mà text thiếu marker, marker được dựng lại cho card từ chính field persist: text truyền vào card là `[dm:<dm_id>] <text>` (card tự parse id bằng regex nội bộ của nó như hiện tại). Không nới điều kiện mount sang khớp tiền tố text `[dm:` cho row không có `dm_id`/`__dm__` — đúng §3.2(2) của thiết kế (phân loại chỉ dựa trên discriminator, không quét text để "cứu" dữ liệu lỗi).

### 1.5 Nhánh system tường minh (§3.2 — gốc của bong bóng "System" giả)
- Trong `messages.map`, thứ tự phân loại: `__dm__`/`dm_id` → **system** → `isYou` → bot thường.
- Entry `bot_id === "system"` (thông báo handoff qua SSE `phase: "handoff"` + output slash qua `sysEntry`) render thành hàng thông báo: `.tc-msg.tc-msg--system` (`role="note"`) + `.tc-msg-body` — **không** avatar, **không** tên-dưới-dạng-bot, **không** toolbar reply/reaction.
- Giới hạn đã biết (thiết kế §3.2(3), không thuộc frontend): thông báo handoff qua SSE vẫn chưa được backend persist, nên sau reload nó không còn — nhánh này chỉ làm cho nó hiển thị tử tế trong lượt live; nếu backend persist với `bot_id: "system"` thì nhánh này render đúng cả sau reload mà không cần sửa thêm.

### 1.6 Caret sau `bot_done` (§4)
- Thêm cờ riêng `done: boolean` vào cả hai shape: state `streamBots` và `buffers` (khởi tạo `done: false` trong `bufFor`).
- Nhánh `bot_done` trong `onStatus`: đặt `b.done = true` cạnh `b.mood = "happy"` (không dùng `mood` làm nguồn sự thật cho vòng đời bong bóng).
- Caret render có điều kiện: `{!b.done && <span className="gc-stream-caret" aria-hidden="true" />}` — bot xong trước hết nháy caret trong lúc bot khác còn chạy; không sửa CSS animation.

### 1.7 i18n (§2.3, theo đính chính)
- Thêm đúng **1 key** `group.synthesis` vào đủ 8 locale, chèn theo thứ tự alphabet trong object `group` (sau `sizeRule`), giữ format indent-2 hiện tại:
  en `Synthesis` · vi `Tổng hợp` · es `Síntesis` · fr `Synthèse` · de `Synthese` · ja `統合` · ko `종합` · zh `综合`.
- Parity: **865 → 866 key phẳng × 8 locale** (kiểm ở §3).

## 2. File đã đổi
| File | Thay đổi |
|---|---|
| `boom-desktop/src/components/GroupChatView.tsx` | import extras; type stream/buffer +`done`; `bot_done` set `done`; snapshot buffers + `chief.synthesis` + `dm_id` ở `send()`; phân loại handoff/system trong `messages.map`; badge ở `.tc-msg-head`; mount extras trên `GroupMessageBody`; caret `{!b.done && …}` |
| `boom-desktop/public/locales/{de,en,es,fr,ja,ko,vi,zh}.json` | +1 key `group.synthesis` mỗi file |

## 3. Kiểm chứng THẬT
- **Parity locales** (script python flatten JSON trên cả 8 file trong worktree này): `counts: [866, 866, 866, 866, 866, 866, 866, 866]`, `all identical: True` — tập key phẳng của 8 file giống hệt nhau, mỗi file có `group.synthesis` với đúng bản dịch ở §1.7.
- **`npx tsc --noEmit` trên branch này đứng một mình** (node_modules mượn bằng symlink từ `~/workspace/boom_git/boom-desktop/node_modules`): exit 2, **đúng 10 lỗi, tất cả nằm trong `GroupChatView.tsx` và tất cả đều là lỗi phụ thuộc hai lát song song** (không lỗi cú pháp, không lỗi ở file khác):
  - 1× TS2305: `GroupMessageParts` chưa có export `GroupMessageStreamExtras` → phụ thuộc **streamfe-parts**.
  - 8× TS2339: `plan`/`thought`/`narration`/`synthesis`/`dm_id` chưa có trên `GroupMessage`, `synthesis` chưa có trên `GroupReply` → phụ thuộc **streamfe-lib**.
  - 1× TS2345 tại entry chief: hệ quả trực tiếp của field `synthesis` chưa có trên `GroupMessage`/`GroupReply` → cùng phụ thuộc **streamfe-lib**.
- **Kiểm chứng tích hợp (scratch, KHÔNG merge vào branch này):** tạo worktree tạm từ `190a48f`, merge `worker/w2-streamfe-lib` (`591ae05`) + `worker/w2-streamfe-parts` (`9365ae7`), chép đè `GroupChatView.tsx` + 8 file locales của lát này vào, symlink node_modules:
  - `npx tsc --noEmit` → **exit 0, 0 lỗi** (cả 10 lỗi phụ thuộc ở trên đều biến mất; `result.chief.synthesis`, shape `GroupMessage & GroupStreamExtrasFields` của extras, và snapshot plan đều khớp type).
  - `npx vitest run src/lib/botGroups.test.ts src/components/GroupMessageParts.test.ts` → **94/94 pass** (64 + 30).
  - Worktree scratch đã xoá sau khi kiểm; branch deliverable không chứa merge nào.
- **Chưa verify:** runtime/pixel trên UI thật (worker này không có live browser) — integrator kiểm ở vòng tích hợp: lượt group có plan/thought → reload → extras còn nguyên; chief có delegate → badge hiện cả live lẫn sau reload; entry `/help` + thông báo handoff hiển thị dạng system; bot xong trước hết caret.

## 4. Vì sao KHÔNG đụng `teamchat.css` ở lát này
Bảng lát cắt §6 của thiết kế giao `.group-synthesis-badge` (bám `.group-chief-badge`) và `.tc-msg--system` cho **streamfe-parts**, và lát đó đã làm thật trong `9365ae7` (kèm `.gc-stream-plan-step.is-blocked` + neo đuôi `.gc-stream-thought` ở `grokchat.css`). Lát render này nếu thêm block CSS trùng ở cuối `teamchat.css` sẽ tạo rule trùng/xung đột khi tích hợp, nên chủ động không sửa `teamchat.css`; class dùng trong JSX ở đây (`group-synthesis-badge`, `tc-msg--system`, `gc-stream-*`) đều do lát parts cung cấp. Đính chính của coordinator cũng xác nhận narration/extras tái dùng class `gc-stream-*` sẵn có, không cần renderer/CSS mới.

## 5. Chỗ brief gốc bị bản chốt thay thế (ghi để integrator khỏi đối chiếu nhầm)
- Brief gốc nói +3 key (`group.synthesisBadge`, `group.streamPlanLabel`, `group.streamThoughtLabel`, parity 889) → **huỷ**: bản chốt chỉ +1 key `group.synthesis`, parity **866**; extras theo thiết kế không có nhãn chữ riêng cho plan/thought.
- Brief gốc nói tự render block persist trong `GroupChatView` với class `stream-persisted-*` → **thay** bằng mount `GroupMessageStreamExtras` của lát parts (markup `gc-stream-*`).
- Brief gốc gộp triệu chứng handoff/`System` làm một → thiết kế §3 tách hai artefact; lát này làm cả hai phía frontend: discriminator `dm_id`/`__dm__` cho card (§1.4) và nhánh system cho bong bóng giả (§1.5).
