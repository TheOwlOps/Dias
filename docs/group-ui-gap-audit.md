# 🔎 Group UI — Visual Gap Audit (static, code-read only)

<img alt="Status: audit snapshot" src="https://img.shields.io/badge/status-audit%20snapshot-9e9e9e" />

> [!WARNING]
> **Audit snapshot.** This document is a static, code-read-only audit of Dias's group UI taken on 2026-10-23, before the repository's later history rewrite. It records the state found at that moment; surfaces, files, and line references may have changed since. It is kept as the record of that audit.

> [!IMPORTANT]
> **Phương pháp & giới hạn.** Đây là audit **tĩnh bằng đọc code** trên
> `origin/main` tại thời điểm audit (2026-10-23). Repo không chứa screenshot baseline cho các
> surface này (chỉ có `evals/browser/results/baseline-20261022`, không phải
> baseline thị giác của group UI), nên tài liệu này **không** đưa ra verdict
> thị giác/pixel nào. Mọi kết luận hoặc ghi căn cứ `file:line`, hoặc ghi rõ
> là *"suy luận từ CSS"* (tức hệ quả suy ra từ cascade/token, chưa được xác
> nhận bằng ảnh chụp). Không có tài sản hay văn bản của bên thứ ba nào được
> sao chép vào đây; các pattern được mô tả bằng lời của Dias.
>
> Đường dẫn rút gọn: `dias-desktop/src/…` viết tắt là `src/…`.


---

## 1. Ba surface "group" đang tồn tại

| # | Surface | File | Cách mount thực tế (đã kiểm chứng bằng grep toàn `src/`) |
|---|---------|------|----------------------------------------------------------|
| (a) | Team workspace (mới) | `src/components/GroupChatView.tsx` (1262 dòng) + `src/styles/teamchat.css` (1447 dòng) | Mount thật: `src/App.tsx:353` khi `activeGroupId` set. Đây là surface group duy nhất user chạm tới khi mở một bot-group. |
| (b) | Bot-group manager (cũ) | `src/components/BotGroupManager.tsx` (869 dòng): `GroupListView`, `GroupDetailView`, default export `BotGroupManager` | **Default export KHÔNG được mount ở đâu.** Chỉ 3 named export được dùng: `NewGroupModal` (`src/App.tsx:7`), `DeleteGroupModal` + `MemberAvatarStack` (`src/components/GroupChatView.tsx:51`, `src/components/Sidebar.tsx:9`). `GroupListView`/`GroupDetailView` chỉ reachable qua default export — tức là **dead UI**. |
| (c) | Channel group manager | `src/components/GroupManager.tsx` (672 dòng) — nhóm Telegram/Discord/… (mute + command policy), *không phải* bot-group | **Cũng không được render.** `src/components/SettingsModal.tsx:44` import `GroupManager`, nhưng `SettingsSection` (`SettingsModal.tsx:50-61`) không có id `"groups"`, `SECTIONS` (`:64-78`) không có mục groups, và khối render thân modal (`:221-235`) không có nhánh nào render `<GroupManager/>`. Docstring ở `SettingsModal.tsx:11,14` vẫn mô tả cả hai manager như đang sống — tài liệu trong code đã lệch khỏi thực tế. |

**Phát hiện cấu trúc lớn nhất:** trong 3 surface, chỉ (a) là sống. (b) còn
~500 dòng UI (list + detail + composer riêng) không ai tới được, và (c) là
một import chết trong Settings. Mọi so sánh thị giác dưới đây phải đọc với
bối cảnh đó: phần lớn "khoảng trống" không phải 3 phong cách đang cạnh
tranh trên màn hình, mà là **một phong cách sống + hai phong cách mồ côi**
vẫn nằm trong bundle/source và vẫn tốn chi phí bảo trì, i18n, review.

Một điểm chung tích cực cần ghi nhận: cả ba đều dùng token màu qua
`var(--bg/--surface/--surface-2/--border/--text/--muted/--accent)` từ
`src/tokens/theme.css:13-26` thay vì palette riêng — nền monochrome là
thống nhất ở tầng token. Các gap nằm ở tầng *diễn đạt* (radius, weight,
density, trạng thái, ngoại lệ màu), không phải ở palette gốc.


---

## 2. Đối chiếu theo trục

### 2.1 Ngôn ngữ thị giác — token dùng / thừa / hex cứng

- **Radius token bị bỏ qua ở cả hai stylesheet chat.** `theme.css:47-49`
  định nghĩa `--radius-card: 10px`, `--radius-control: 8px`,
  `--radius-pill: 999px`, nhưng `grep var(--radius` cho **0 kết quả** trong
  `teamchat.css` và `grokchat.css` (token này chỉ được dùng ở
  `BotPanel.css`, `Sidebar.css`). Thay vào đó `teamchat.css` tự khai ít
  nhất 11 giá trị radius cứng: 4, 6, 10, 11, 13, 14, 15, 18, 20, 22, 24px +
  999px. Riêng phần group workspace dùng 13/14/15/18/20/22px cho các card
  kề nhau (vùng `.group-*`, vd `:973,1064,1158,1259,1407`) — *suy luận từ CSS:*
  các bề mặt kề nhau sẽ có độ bo không cùng một thang, mắt thường khó phân
  biệt 13 vs 14 vs 15 nhưng thang này không có quy tắc nào để người sau
  chọn đúng giá trị.
- **(b) và (c) dùng thang radius của Tailwind, khác thang của (a).**
  (b): `rounded` / `rounded-lg` (4px / 8px) xuyên suốt; (c):
  `rounded-md` / `rounded-lg` (6px / 8px), 15 lần `rounded-md`. Card ở (a)
  group workspace bo 13-18px, card ở (b)/(c) bo 8px — cùng khái niệm
  "card chứa nhóm" nhưng hai độ bo khác hẳn nhau.
- **Hex cứng còn sót:**
  - `teamchat.css:718-721` — trạng thái DM dùng màu hue thật:
    `#4ade80` (replied, xanh lá), `#fbbf24` (pending, hổ phách),
    `#f87171` (timeout/failed, đỏ). Đây là ngoại lệ hue có chủ đích cho
    status, nhưng mâu thuẫn với tuyên bố trong chính header của file
    (`teamchat.css:9`: "STRICTLY monochrome — grays only") và với
    `theme.css:16-19` (semantic states "carried by shade intensity +
    icons, never by hue"; `--success/--warning/--danger` đều là xám).
  - `grokchat.css:721` — `#f87171` lặp lại cho trạng thái lỗi.
  - `teamchat.css:642-710` — khối `.dm-handoff-*` dùng fallback hex trong
    `var(--border, #3a3a3a)`, `var(--surface, #222)`, `var(--muted, #999)`,
    `var(--text, #eee)`: fallback không bao giờ thắng vì token luôn được
    định nghĩa ở `:root`, nhưng chúng ghi lại một palette xám *khác* với
    token thật (`#1e1e1e/#a1a1aa/#fafafa`) — nợ đọc hiểu, và là dấu vết
    khối này được viết tách khỏi hệ token.
  - Shadow: 5 chỗ `rgba(0,0,0,…)` cứng trong `teamchat.css:391,766,910,973,1407`
    (0.13-0.34) — không có token shadow; xem hệ quả light theme ở §2.6.
- **Emoji làm icon ở (c), Lucide ở (a)/(b).** (c) dùng
  `CHANNEL_EMOJI` (`GroupManager.tsx:184-196`: 📨🎮💬💙💚📞💭📘🏷️) render ở
  cỡ `text-2xl` (`:609`) — emoji có màu, phá monochrome theo đúng nghĩa
  đen, và render khác nhau theo OS. (a)/(b) dùng Lucide nhất quán.
  `DmHandoffCard.tsx:80` cũng chèn `🤖` vào title, và
  `BotGroupManager.tsx:379` dùng fullwidth `＋` trong `actionLabel` thay vì
  icon — hai vết nhỏ cùng loại.

### 2.2 Header heights

- Chuẩn toàn app: **48px**. `teamchat.css:26-39` — `.tc-header` cao 48px,
  comment ghi rõ lý do: bằng chiều cao sidebar header để avatar/tên thẳng
  hàng ngang cửa sổ. `ChatView.tsx:899` dùng đúng `.tc-header` này
  (1:1 chat).
- Group phá chuẩn có chủ đích: `.group-command-header`
  (`teamchat.css:740-749`) override lên **60px** (`height/min-height: 60px`,
  padding `9px 14px 9px 16px`, thêm `backdrop-filter: blur(14px)` và nền
  `color-mix(surface 76%)`). GroupChatView dùng cả hai lớp:
  `className="tc-header group-command-header"` (`GroupChatView.tsx:619`).
  *Suy luận từ CSS:* khi chuyển 1:1 ↔ group, hàng header nhảy 12px và độ
  mờ nền thay đổi — đây là lựa chọn "command header" doanh nghiệp, nhưng
  hiện là ngoại lệ đơn lẻ: không surface nào khác có header 60px, và
  breakpoint ≤1180px đặt inspector overlay ở `top: 68px`
  (`teamchat.css:1397-1412`, `top: 68px` tại `:1400`) — con số 68 = 60 + 8 chỉ đúng vì header là
  60; nếu header quay về 48, overlay sẽ lệch theo.
- (b) `GroupDetailView` **không có header bar**: chỉ là hàng flex
  `mb-4` gồm nút back + tên + nút xoá (`BotGroupManager.tsx:595-622`),
  không chiều cao cố định, không border-bottom. (c) header là `h2`
  `text-base font-semibold` + search/filter inline (`GroupManager.tsx:533-575`),
  nằm trong padding `p-6` của Settings — mật độ của trang settings, không
  phải của chat.

### 2.3 Typography

- Font thật: `--font-display: "Outfit"`, `--font-body: "Work Sans"`,
  `--font-mono: "JetBrains Mono"` (`theme.css:42-44`). Load tại
  `index.html:18-19` (Google Fonts): **Outfit 600;700 — Work Sans
  400;500;600 — JetBrains Mono 400;500**.
- **Weight 650/750 được dùng nhưng không được load → faux-bold.**
  `teamchat.css` dùng `font-weight: 650` ở 5 chỗ (`:792` chief pill,
  `:811` live label, `:1047` mention button, `:1180` member name,
  `:1274` add-bot button) và `750` ở 1 chỗ (`:1107` section head của
  inspector). Cả hai weight đều nằm trên các phần tử *nhấn mạnh nhất* của
  group UI (tên trưởng nhóm, trạng thái live, tiêu đề mục). Trình duyệt
  sẽ tổng hợp (synthesize) hoặc làm tròn tới 600/700 gần nhất — *suy luận
  từ CSS:* độ đậm thực tế khác nhau theo engine render và theo font
  fallback khi CDN không tải được. Toàn desktop còn 0 chỗ 650/750 nào
  ngoài file này (grep toàn `src/`: 650×5, 750×1, tất cả trong
  `teamchat.css` phần group) — đây là thói quen riêng của surface (a).
- **Font family:** (a) khai qua CSS var có fallback chuỗi đầy đủ
  (`var(--font-display, "Outfit", system-ui, sans-serif)`,
  `teamchat.css:49,956`). (b)/(c) không khai family nào — kế thừa
  `body { font-family: var(--font-body) }` (`theme.css:118`) và heading
  kế thừa rule `h1-h6 { font-family: var(--font-display); font-weight: 600 }`
  (`theme.css:126-134`). Hệ quả tinh vi: `h3` trong (b)/(c) là Outfit 600,
  còn tiêu đề nhóm trong (a) là `.tc-header-name` Outfit 600 15px
  (`teamchat.css:48-56`) — tình cờ khớp nhau; nhưng nhãn section viết hoa
  của inspector (a) là Work Sans 750 11px uppercase
  (`teamchat.css:1106-1114`), trong khi nhãn "MEMBERS" của (b) là
  `text-xs font-medium` không uppercase-transform qua class mà qua
  `.toUpperCase()` trong JS (`BotGroupManager.tsx:642`) — hai cơ chế,
  hai kết quả nếu locale có ký tự đặc biệt.
- **Thang cỡ chữ:** (a) CSS dùng nhiều cỡ lẻ: 9.5 / 10 / 10.5 / 11 / 12 /
  12.5 / 13 / 13.5 / 14 / 14.5 / 15 / 16px (grep `font-size` trong
  `teamchat.css`, phần group dày đặc 10.5/12.5/13.5). (b) chỉ dùng
  Tailwind `text-xs/text-sm` (12/14px; 12×`text-xs`, 25×`text-sm`); (c)
  `text-xs` chiếm áp đảo (17×) + `text-sm` (7×) + 1×`text-base`.
  *Suy luận từ CSS:* đặt cạnh nhau, (a) đọc "mịn" hơn nhưng thang cỡ
  không suy ra được quy tắc; (b)/(c) thô hơn nhưng có kỷ luật thang.

### 2.4 Spacing / density

- (a) message row: `padding: 6px 20px`, `gap: 12px` (avatar 36px)
  (`teamchat.css:91-98`); inspector: `padding: 16px 14px 22px`,
  `gap: 18px` giữa các section, member row `padding: 8px` bo 15px
  (`teamchat.css:923-937,1141-1150`). Composer group là **floating card**:
  `margin: 0 14px 14px`, bo 22px, shadow nặng (`teamchat.css:905-912`) —
  khác hẳn composer 1:1 (`.tc-composer` phẳng, `border-top`,
  `padding: 12px 16px`, `teamchat.css:260-267`) dù cùng dùng chung markup
  `.tc-composer`.
- (b) detail: mọi khối cách nhau `mb-4`, card `p-3`/`p-4`, message nằm
  trong hộp cuộn `max-h-[40vh]` có border (`BotGroupManager.tsx:695`) —
  mật độ "form quản trị", tin nhắn bị đóng khung thay vì chảy toàn
  chiều rộng như (a).
- (c): list row `px-4 py-3`, `gap: 3` giữa các row (`GroupManager.tsx:606`)
  — dày đặc nhất trong ba, đúng chất settings.
- Ba mật độ này không surface nào "sai" tại chỗ của nó; gap là ở chỗ
  (b)-detail và (a) cùng tự xưng là "nơi chat với nhóm" nhưng mật
 độ và
  mô hình cuộn khác nhau hoàn toàn — nếu (b) được mount lại nguyên trạng,
  user sẽ thấy hai trải nghiệm chat nhóm không liên quan gì nhau.

### 2.5 Chief / member — nhất quán hay không

Khái niệm "chief" (bot điều phối) hiện diện **rất không đều**:

- (a) là nơi duy nhất trình bày chief, và trình bày tới **ba lần** với ba
  hình thức khác nhau trong cùng một màn hình:
  1. `.group-chief-pill` cạnh tên nhóm ở header — pill bo tròn, nền
     `--surface-2`, chữ 10.5px weight 650, icon Crown 11px
     (`teamchat.css:781-796`; JSX `GroupChatView.tsx:627-631`).
  2. Coordinator card trong inspector — nhãn uppercase "chief" 10px/700 +
     tên 13.5px + nút mention (`teamchat.css:1002-1050`; JSX
     `GroupChatView.tsx:1042-1067`).
  3. `.group-chief-badge` trong từng member row — badge 9.5px/700
     uppercase, nền `--surface-2` (`teamchat.css:1187-1200`; JSX
     `GroupChatView.tsx:1111-1114`).
  Ba hình thức cùng một palette (xám, Crown) nên không xung đột màu, nhưng
  không dùng chung một component/markup — pill và badge chỉ khác nhau ở
  cỡ chữ (10.5 vs 9.5) và text-transform. Trong dropdown @mention lại có
  hình thức thứ tư: `.tc-mention-item-chief` 10px/600 uppercase
  (`teamchat.css:447-457`).
- (b): **0 lần xuất hiện của `chief`** (grep toàn file) dù type dùng chung
  `BotGroup` đã có `chief_bot_id` (`src/lib/botGroups.ts:28,101`). Member
  ở (b) chỉ là avatar 28px + tên + nút remove (`BotGroupManager.tsx:644-668`);
  không role, không trạng thái. Nếu user tạo nhóm ở modal (b) rồi vào (a),
  chief "xuất hiện" mà không có bước nào trong (b) từng nhắc tới nó —
  ngoại trừ luồng set-chief chỉ tồn tại trong inspector của (a)
  (`GroupChatView.tsx:585-591,1130-1134`).
- (c): không có khái niệm bot/chief — member là con số `member_count`
  dạng text (`GroupManager.tsx:622`). Khái niệm "member" của (c) (người
  trong kênh chat ngoài) và của (a)/(b) (bot trong nhóm) dùng chung từ
  khóa i18n `group.members` — bề mặt khác nhau, nhãn giống nhau.

**Trạng thái "đang làm việc" (working) cũng có ba ngôn ngữ:**

1. (a) inspector: member row được phủ nền `color-mix(accent 7%)` + viền
   `accent 30%` khi `.is-working` (`teamchat.css:1158-1161`), kèm chữ
   trạng thái dưới tên (`GroupChatView.tsx:1118`: workingNow / ready).
2. (a) transcript: bot đang stream hiện qua vòng tím của grokchat (mục
   dưới) trên avatar — `GroupChatView.tsx:862` gắn class
   `gc-avatar-working`.
3. `BotAvatar` có hệ trạng thái riêng (`online/idle/working/thinking/…`,
   `BotAvatar.tsx:20-25,81-82`) nhưng (a) **map "working" thành `"online"`**
   khi truyền vào avatar ở cả roster lẫn chief
   (`GroupChatView.tsx:1051,1106`: `status={working ? "online" : "idle"}`),
   trong khi ở hàng stream nó truyền thẳng `b.mood` cast sang status
   (`:825`). Cùng một sự kiện "bot đang làm việc", ba cách hiển thị, và
   trạng thái `working` thật của BotAvatar không được dùng ở roster.
- (b) truyền `status="idle"` cứng cho mọi avatar (list, stack, detail —
  grep `status=` trong `BotGroupManager.tsx`: tất cả là `"idle"`, kể cả
  `MemberAvatarStack:296` — component này được (a) và Sidebar dùng lại,
  nên avatar stack ở header group (a) cũng luôn "idle" bất kể bot đang
  làm việc).

### 2.6 DM handoff — trình bày

- Trong (a), handoff render bằng `DmHandoffCard`
  (`GroupChatView.tsx:715`), style nằm ở `teamchat.css:640-721`: thẻ
  **viền dashed** (mẫu viền duy nhất kiểu dashed trong toàn bộ group UI —
  các card khác đều solid), nền `color-mix(surface 80%)`, toggle 13px
  màu muted, chi tiết thụt `padding-left: 34px`. Collapsed mặc định —
  hợp lý cho sự kiện điều phối nền.
- Điểm không nhất quán:
  - Trạng thái DM khi mở thẻ dùng **màu hue** `#4ade80/#fbbf24/#f87171`
    (`teamchat.css:718-721`) trong khi mọi trạng thái khác của group UI
    (live orb, mission pill, member working) đều dùng thang xám
    `--accent`. User học được "xám = trạng thái" ở khắp nơi, trừ ở đây.
  - Trong **activity feed của inspector**, sự kiện handoff lại được đánh
    dấu bằng chấm `.group-activity-dot` phủ `--accent` + halo
    (`teamchat.css:1444-1447`, `.is-handoff`) — cùng một sự kiện, hai
    cách mã hoá (dashed+hue trong transcript, dot xám trong inspector).
  - Title của thẻ chứa emoji `🤖` cứng trong JSX
    (`DmHandoffCard.tsx:80`) — phần tử có màu duy nhất trong transcript
    group ngoài vòng tím working.
  - Label hàng chi tiết là uppercase 12px qua CSS
    (`.dm-handoff-label`, `teamchat.css:687-694`) — khớp phong cách
    nhãn uppercase của inspector, đây là điểm nhất quán hiếm hoi của thẻ.

### 2.7 Light theme — gaps suy được từ CSS

Không có verdict thị giác; dưới đây là các hệ quả **suy luận từ cascade**:

- `teamchat.css` chứa **0 override `[data-theme="light"]`** (grep toàn
  file). Toàn bộ light-mode của group dựa vào việc token đảo giá trị ở
  `theme.css:53-81`. Các thành phần chỉ dùng token (header, list, card
  nền token) sẽ đảo theo an toàn.
- Nhưng các **shadow `rgba(0,0,0,…)` cứng** (§2.1) không đảo theo theme:
  composer nổi của group giữ shadow `0 18px 42px rgba(0,0,0,0.16)`
  (`teamchat.css:910`), mission card `0.13`, avatar pill ở header
  `0.08 22px / 0.14`. Đối chiếu: khối light polish trong `theme.css:88-95`
  đã phải override riêng shadow cho `.gc-composer` ở light (shadow mềm
  0.05/0.08) — tiền lệ cho thấy shadow tối ở mức 0.13-0.34 trên nền sáng
  là nặng hơn chủ đích, và group composer/inspector chưa có override
  tương tự. Inspector khi thành overlay (≤1180px) dùng shadow 0.34
  (`teamchat.css:1407`) — nặng nhất trong file, không phân biệt theme.
- `.group-view` có **radial-gradient phát sáng ở góc trên**
  (`teamchat.css:733-737`: `color-mix(accent 7%)`) — ở dark, accent là
  trắng nên đây là vệt sáng trắng mờ; ở light, accent là `#0d0d0d` nên
  cùng một gradient trở thành **vệt tối** ở góc trên. *Suy luận từ CSS:*
  hiệu ứng "glow" đổi dấu theo theme — gần như chắc chắn không phải chủ
  đích ở cả hai phía.
- **Vòng working màu tím** — `grokchat.css:624-641`: comment trong code
  tự nhận đây là ngoại lệ có chủ đích ("purple ONLY means this bot is
  actively working"), viền `2px solid rgba(168,130,255,0.75)` + animation
  scale/opacity. Nó **phá quy tắc monochrome** ghi ở `theme.css:13-19` và
  ở header của chính `teamchat.css:9`. Vì `GroupChatView.tsx:862` mượn
  class `gc-avatar-working` từ stylesheet của chat 1:1, ngoại lệ tím này
  lan sang cả group transcript. Ở light theme giá trị rgba tím giữ
  nguyên không đổi (không có override) — tím 0.75 trên nền trắng vẫn là
  phần tử có hue nổi bật nhất màn hình. Đây là quyết định đã được ghi
  lại trong code như một chủ đích; audit chỉ ghi nhận nó là *ngoại lệ
  đơn lẻ chưa được hợp thức hoá vào hệ token* (không có biến
  `--working` hay tương đương trong `theme.css`).
- Màu hue của DM status (§2.6) cũng không có biến thể light — độ tương
  phản của `#fbbf24` (hổ phách) trên nền sáng là điểm cần kiểm chứng
  bằng screenshot khi có baseline, ở đây chỉ ghi là rủi ro suy luận.


---

## 3. Bảng gap theo mức độ

| ID | Mức | Gap | Surface | Bằng chứng | Hướng xử lý đề xuất (chưa tự sửa) |
|----|-----|-----|---------|-----------|-----------------------------------|
| G1 | **P0** | Default export `BotGroupManager` (GroupListView + GroupDetailView, ~500 dòng UI) không được mount ở đâu; chỉ NewGroupModal/DeleteGroupModal/MemberAvatarStack sống | (b) | `BotGroupManager.tsx:802`; grep toàn `src/`: không import default nào; `App.tsx:7` chỉ import named | Quyết định một lần: hoặc xoá hẳn list/detail chết, hoặc mount lại có chủ đích. Không để trạng thái mồ côi — nó đang giữ i18n key, pattern composer bubble riêng và chi phí review |
| G2 | **P0** | `GroupManager` được import vào SettingsModal nhưng không section nào render; docstring SettingsModal vẫn mô tả nó như đang sống | (c) | `SettingsModal.tsx:44` (import), `:50-61` (không có section `groups`), `:221-235` (không nhánh render), `:11,14` (docstring lệch) | Hoặc thêm section "groups" thật vào Settings, hoặc gỡ import + sửa docstring. Giữ nguyên hiện trạng là tệ nhất: tính năng mute/policy của kênh ngoài không có đường vào UI nào |
| G3 | **P0** | Weight 650/750 dùng cho các phần tử nhấn mạnh nhất nhưng font chỉ load 600/700 → faux-bold, kết quả render phụ thuộc engine | (a) | `teamchat.css:792,811,1047,1107,1180,1274`; `index.html:18-19` (Outfit 600;700, Work Sans 400;500;600) | Chọn một: load thêm 650/750 (Google Fonts hỗ trợ qua trục wght) **hoặc** quy 650→600/700 và 750→700 trong CSS. Không giữ weight không tồn tại |
| G4 | **P1** | Header group 60px phá chuẩn 48px toàn app; breakpoint overlay inspector hard-code `top: 68px` bám theo con số 60 | (a) vs app | `teamchat.css:26-39` (chuẩn 48 + comment lý do), `:758-767` (60px), `:1400-1412` (top 68px); `ChatView.tsx:899` | Giữ 60px nếu đó là chủ đích "command header" thì ghi thành token/biến (vd `--header-h-group`) và cho overlay bám biến đó; nếu không, đưa về 48px. Tránh hai con số liên đới nằm rời nhau |
| G5 | **P1** | Trạng thái DM dùng hue `#4ade80/#fbbf24/#f87171`, ngược tuyên bố monochrome của chính file và của theme | (a) | `teamchat.css:9,718-721`; `theme.css:16-19` | Hoặc hợp thức hoá: đưa 3 màu status vào token (`--status-ok/warn/err`) và sửa tuyên bố monochrome thành "monochrome + status hue chỉ ở DM"; hoặc quy về thang xám + icon như phần còn lại. Cần quyết định nguyên tắc, không sửa lẻ |
| G6 | **P1** | Vòng working tím `rgba(168,130,255,.75)` là hue duy nhất ngoài DM status, chưa có token, lan từ chat 1:1 sang group qua class dùng chung | (a) + 1:1 | `grokchat.css:624-641`; `GroupChatView.tsx:862`; `BotThinking.tsx:76` | Nếu giữ chủ đích "tím = đang làm việc": đặt tên token (vd `--working-ring`) trong `theme.css`, ghi ngoại lệ vào contract monochrome, và cân nhắc biến thể light. Nếu không giữ: thay bằng halo `--accent` như live orb của group |
| G7 | **P1** | "Working" có 3 ngôn ngữ hiển thị; roster map working→`online` thay vì dùng status `working` sẵn có của BotAvatar; avatar stack luôn `idle` | (a), (b) | `GroupChatView.tsx:825,1051,1106`; `teamchat.css:1170-1173`; `BotAvatar.tsx:20-25`; `BotGroupManager.tsx:276` | Thống nhất một ánh xạ trạng thái duy nhất (bot state → avatar status → row treatment) dùng chung cho roster, transcript, stack; stack ít nhất phải phản ánh "có bot đang working" |
| G8 | **P1** | Chief trình bày 4 hình thức (header pill, coordinator card, member badge, mention chip) bằng markup/CSS riêng, cỡ 9.5-10.5px lệch nhau | (a) | `teamchat.css:483-493,782-797,1188-1201`; `GroupChatView.tsx:627-631,1042-1067,1111-1114` | Tách một component `ChiefMark` (Crown + label) với 2 size token hoá, dùng cho cả 4 chỗ |
| G9 | **P1** | Chief hoàn toàn vắng mặt ở (b): modal tạo nhóm và detail cũ không nhắc role, không set-chief; chief chỉ tồn tại trong (a) | (b) vs (a) | grep `chief` trong `BotGroupManager.tsx`: 0; `lib/botGroups.ts:28,101` có field; set-chief chỉ ở `GroupChatView.tsx:585-591` | Gắn với G1: nếu (b) chết thì gap tự đóng; nếu (b) sống lại, NewGroupModal cần chọn chief ngay khi tạo (khớp model dữ liệu hiện tại) |
| G10 | **P2** | Thang radius không token hoá: 11+ giá trị cứng trong teamchat/grokchat, `--radius-*` dùng 0 lần; (b)/(c) dùng thang Tailwind 4/6/8px khác hẳn | cả ba | `theme.css:47-49`; grep `var(--radius` = 0 trong 2 stylesheet; `teamchat.css` radius 10/11/13/14/15/18/20/22/24px | Mở rộng token thang radius (card/control/pill + 2-3 nấc lớn cho workspace) và map dần khi chạm vào từng component; không cần đợt refactor riêng |
| G11 | **P2** | Thang cỡ chữ lẻ 9.5/10.5/12.5/13.5/14.5px ở (a) vs thang Tailwind đều nấc ở (b)/(c) | cả ba | grep `font-size` `teamchat.css` phần group; đếm class `text-*` ở (b)/(c) (§2.3) | Chốt thang type 10/11/12/13/14/15/16 với vai trò đặt tên (caption/label/body/title), áp cho code mới trước |
| G12 | **P2** | Icon bằng emoji có màu ở (c) (`text-2xl`), `🤖` trong DmHandoffCard, `＋` fullwidth ở (b) — phá monochrome và phụ thuộc render của OS | (b), (c), DM | `GroupManager.tsx:184-196,609`; `DmHandoffCard.tsx:80`; `BotGroupManager.tsx:379` | Thay bằng Lucide/ChannelLogo sẵn có (`src/components/ChannelLogo.tsx` đã tồn tại) khi chạm vào các file này |
| G13 | **P2** | Light theme: group không có override nào; shadow cứng 0.13-0.34 giữ nguyên trên nền sáng; radial-gradient của `.group-view` đổi dấu sáng→tối theo theme | (a) | grep `data-theme` trong `teamchat.css`: 0; `teamchat.css:748-752,910,973,1407`; tiền lệ override ở `theme.css:88-95` | Thêm khối `[data-theme="light"]` cho group: shadow token hoá theo theme + xem lại gradient (có thể chỉ bật ở dark). Cần screenshot kiểm chứng sau khi có baseline |
| G14 | **P2** | Fallback hex trong `var(--x, #…)` của khối `.dm-handoff-*` ghi palette xám khác token thật; dễ gây hiểu nhầm khi đọc/bảo trì | (a) | `teamchat.css:642-710` vs `theme.css:13-26` | Bỏ fallback (token luôn tồn tại) hoặc đồng bộ fallback về đúng giá trị token |
| G15 | **P2** | Cùng sự kiện handoff: transcript mã hoá bằng thẻ dashed + hue status, inspector mã hoá bằng dot xám `.is-handoff` | (a) | `teamchat.css:640-721` vs `:1444-1447` | Sau khi G5 chốt nguyên tắc status, đồng bộ cách mã hoá handoff ở hai nơi (cùng component đánh dấu) |
| G16 | **P2** | Composer group (floating card bo 22px, shadow) và composer 1:1 (phẳng, border-top) dùng chung markup `.tc-composer` nhưng trình bày khác hẳn — chưa rõ là phân cấp chủ đích hay lệch | (a) vs 1:1 | `teamchat.css:260-267` vs `:905-914` | Ghi vào design note: nếu floating là dấu hiệu "workspace" thì áp nhất quán cho các surface workspace khác; nếu không, thống nhất một kiểu composer |


---

## 4. Kết luận — thứ tự ưu tiên hợp nhất

1. **Dọn cấu trúc trước khi dọn pixel (G1, G2).** Hai trong ba surface
   đang mồ côi. Mọi nỗ lực hợp nhất thị giác trên (b)/(c) là vô nghĩa cho
   tới khi quyết định xong chúng sống hay chết. Đây cũng là hạng mục rẻ
   nhất và giảm nhiều nợ nhất: xoá/mount một lần, i18n và review nhẹ đi
   vĩnh viễn.
2. **Sửa lỗi font (G3).** Faux-bold ở đúng các phần tử quan trọng nhất
   (chief, live, member) là lỗi kỹ thuật khách quan, sửa một chỗ
   (index.html hoặc CSS), không cần quyết định thẩm mỹ.
3. **Chốt nguyên tắc màu trạng thái một lần (G5 + G6 + G15).** Hiện có ba
   vùng xám/hue lẫn lộn: thang xám của theme, tím working, hue DM. Cần
   một quyết định nguyên tắc duy nhất — "monochrome tuyệt đối" hay
   "monochrome + hue chỉ dành cho trạng thái" — rồi ghi vào token và
   contract. Sửa lẻ từng chỗ sẽ lại lệch.
4. **Thống nhất mô hình chief + working (G7, G8, G9).** Một component
   ChiefMark, một ánh xạ trạng thái dùng chung. Đây là phần user nhìn
   thấy nhiều nhất trong group workspace và hiện là nơi nhiều biến thể
   nhất.
5. **Token hoá nốt thang đo (G4, G10, G11) và vá light theme (G13,
   G14).** Làm dần khi chạm vào file, không mở đợt refactor riêng. Riêng
   G13 nên đợi có screenshot baseline cho group ở cả hai theme rồi mới
   chốt giá trị shadow/gradient — tránh sửa mò.
6. **Vệ sinh icon (G12, G16)** ở cuối: thay emoji bằng ChannelLogo/Lucide
   và ghi chú phân cấp composer — giá trị thật nhưng tác động nhỏ nhất.

Nguyên tắc xuyên suốt đề xuất: **hợp nhất vào surface (a)** — team
workspace là ngôn ngữ thị giác group duy nhất đang sống và đầy đủ nhất
(chief, live state, inspector, mention đều chỉ có ở đây). (b) và (c)
không nên được "nâng cấp cho khớp (a)"; chúng nên bị xoá, hoặc nếu được
mount lại thì phải dùng lại token/component của (a) ngay từ đầu.

---

<p align="center"><sub>📚 <a href="README.md">Documentation index</a> · <a href="../README.md">Dias README</a></sub></p>
