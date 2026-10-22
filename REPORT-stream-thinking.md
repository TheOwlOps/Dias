# REPORT — stream-thinking: audit `BotThinking.tsx` (cụm 5, Stream states)

- Worktree/branch: `wt-gui-stream-thinking` / `worker/gui-stream-thinking` (từ `origin/main` @ `44c68ae`)
- Phạm vi: **report-only**. Không sửa file code nào (đúng điều kiện coordinator: main agent chưa cam kết GCV-9 → không patch wiring, không tạo bản trang trí mới).
- tsc: n/a (report-only)

---

## 1. Tự kiểm chứng bằng grep — MỒ CÔI, xác nhận 0 import

Lệnh chạy tại gốc worktree (loại `node_modules`/`.git`/`target`):

```bash
grep -rn "BotThinking" --exclude-dir=node_modules --exclude-dir=.git .
grep -rn "from.*BotThinking|import.*BotThinking" .   # strict import
grep -rIn "BotThinking" boom-desktop/src/              # -I bỏ qua file bị nhận nhầm binary
```

Kết quả — toàn repo chỉ có **3 chỗ chứa chuỗi `BotThinking`**, không chỗ nào là import/render thật:

| # | Vị trí | Bản chất |
|---|--------|----------|
| 1 | `boom-desktop/src/components/BotThinking.tsx:2,37,46` | Tự nó (doc comment, interface, định nghĩa) |
| 2 | `boom-desktop/src/components/ChatView.tsx:1113` | **Comment thuần văn bản** (xem bên dưới) — không phải import |
| 3 | (file này) | Report |

- Strict-import grep: **exit 1 (0 kết quả)**. Không barrel/`index.ts` nào re-export (không tồn tại `components/index.*`).
- **Export:** duy nhất named export `export function BotThinking({...}: BotThinkingProps)` (dòng 46), không default export. File 107 dòng.
- **Props** (`BotThinkingProps`, dòng 37–44) — **cả 5 đều optional**, component render hoàn chỉnh khi không có dữ liệu thật nào:

```ts
interface BotThinkingProps {
  phase?: string | null;          // "Backend phase string; defaults to elapsed rotation"
  botId?: string | null;
  botName?: string | null;
  botEmoji?: string | null;
  botAvatarVariant?: string | null;
}
```

- **Bằng chứng phụ — comment ở `ChatView.tsx:1111–1113` đã “nói quá” thay cho code chết:**

  > `Slim "replying…" strip above the composer while waiting. Hidden once the live phase indicator (BotThinking + Thoughts timeline) is showing…`

  Thực tế `ChatView` import `Thoughts` (dòng 16), **không import `BotThinking`**; indicator live thật của nó là `<Thoughts live … liveLabel={t(`chat.phase_${phase}`)}>` (dòng ~1004–1013) lấy `phase` từ SSE `onStatus` (dòng 629, `setPhase` dòng 714). Comment nhắc tên một component không hề được mount — dấu vết của một lần wiring dự định nhưng chưa từng xảy ra.

- Nhu cầu hiển thị “đang làm việc” hiện đã được phủ bởi code đang chạy thật, không cần `BotThinking`:
  - Chat 1:1 (`ChatView`): `Thoughts` (timeline phase + reasoning thật) + strip `gc-sending`.
  - Group (`GroupChatView`): bong bóng stream theo từng bot từ `streamBots` (plan/thought/narration/text thật, §4) + `ThinkingDots` cho trạng thái chờ chưa có bot nào stream (`GroupChatView.tsx:877`).

## 2. Cơ chế bịa trạng thái — trích dẫn chính xác và vì sao vi phạm

Header của file tự khai (dòng 4–10):

> “a rotating Vietnamese status line that **gets funnier the longer the wait**… Backend phases (when the SSE stream reports them) map to their own lines; **otherwise the elapsed-time rotation keeps things lively**.”

Cơ chế (dòng 19–33, 53–74):

```ts
const PHASE_LINE_KEYS: Record<string, string[]> = {   // mỗi phase = MẢNG 2–3 dòng
  thinking:  ["chat.thinking1", "chat.thinking2", "chat.thinking3"],
  reasoning: ["chat.reasoning1", "chat.reasoning2"],
  tool_call: ["chat.toolCall1", "chat.toolCall2"],
  searching: ["chat.searching1", "chat.searching2"],
  writing:   ["chat.writing1", "chat.writing2"],
};
const FALLBACK_LINE_KEYS = [                            // dùng khi phase = null/"thinking"
  "chat.thinking1", "chat.searching1", "chat.fallback3", "chat.fallback4",
];
const ROTATE_MS = 4500;
// …
const [tick, setTick] = useState(0);
useEffect(() => { /* … */ const timer = window.setInterval(() => setTick(t => t + 1), ROTATE_MS); /* … */ }, []);
const keys = (phase && PHASE_LINE_KEYS[phase]) || (/* unknown phase */ …) || FALLBACK_LINE_KEYS;
const line = keys[tick % keys.length];
```

Ba điểm vi phạm quy tắc không-bịa-trạng-thái (trạng thái hiển thị phải suy ra từ dữ kiện stream thật, không được chế):

1. **Tiến trình giả theo đồng hồ treo tường.** `tick` tăng mỗi 4,5 s bất kể backend làm gì. Ở nhánh fallback, dòng hiển thị đi `thinking1` “Để em nghĩ chút...” → `searching1` **“Đang lục tung dữ liệu...”** → `fallback3` **“Sắp xong rồi, chờ em tí...”** → `fallback4` “Hơi lâu chút... em đang cố hết sức!” (giá trị vi; en tương đương). Tức là: tuyên bố *đang tìm kiếm* khi backend chưa từng phát phase `searching`, và tuyên bố *sắp xong* thuần vì thời gian chờ đã lâu — cả hai đều là khẳng định về hệ thống mà không có sự kiện nào chống lưng. Đây đúng mẫu “báo cáo fake” mà dự án cấm (xem thêm nguyên tắc no-decorative-code trong `~/AGENTS.md`: module không nằm trên đường chạy thật là code rác).
2. **Ngay cả khi có phase thật, chữ vẫn xoay vòng trang trí.** Mỗi phase map vào mảng 2–3 biến thể và vẫn bị `tick % len` đổi qua lại; component cũng **không nhận `detail`** (tên tool, nội dung sự kiện) nên không thể hiện được *việc thật đang chạy là việc gì* — kém trung thực hơn hẳn mẫu đang live: `ChatView` chỉ đổi nhãn khi có sự kiện SSE mới và nhãn là đúng phase đó (`chat.phase_<phase>`); `GroupChatView` hiện thought/narration/plan nguyên văn từ stream.
3. **Nhánh phase lạ tự chế chuỗi:** `` `${t("chat.doingPhase")} ${phase}…` `` kèm hack `line.startsWith("chat.") ? t(line) : line` (dòng ~68–73) — nhét chuỗi thô chưa dịch/không kiểm chứng vào UI.

Lưu ý công bằng: nhánh `prefers-reduced-motion` (dòng 54–60) tắt rotation là điểm tốt duy nhất; nhưng nó chỉ chứng minh rotation là trang trí — bỏ rotation đi thì component không còn gì khác biệt so với `ThinkingDots` đang live.

**Kết luận §2:** kể cả nếu được mount, `BotThinking` ở dạng hiện tại không đạt điều kiện “chỉ render dữ liệu stream thật”. Vì main agent chưa cam kết GCV-9, lát này **không đạt điều kiện giữ code** theo nguyên tắc no-decorative-code.

## 3. ĐỀ XUẤT CHÍNH — XOÁ `BotThinking.tsx`

Patch mô tả cho integrator (worker này không tự xoá — report-only):

```bash
git rm boom-desktop/src/components/BotThinking.tsx   # 107 dòng
```

Việc kèm theo (nhỏ, liệt kê để integrator không bỏ sót):

| Hạng mục | Chi tiết đã kiểm chứng |
|---|---|
| Comment mồ côi | Sửa comment `ChatView.tsx:1111–1113`: bỏ chữ `BotThinking + ` → “the live phase indicator (Thoughts timeline)”. Đây là tham chiếu văn bản duy nhất còn lại sau khi xoá file. |
| CSS chết | Trong `boom-desktop/src/styles/grokchat.css`, chỉ 3 selector thành mồ côi: `.gc-thinking-bubble` (~dòng 224), `.gc-thinking-label` (~258), `.gc-avatar-thinking` (~73). **KHÔNG xoá** `.gc-dots` (ChatView strip đang dùng) và `.gc-avatar-working` (GroupChatView đang dùng) — đã grep xác nhận nơi dùng. Xoá 3 selector này là tuỳ chọn dọn dẹp, không bắt buộc cho tsc/build. |
| i18n keys mồ côi | 15 key chỉ còn `BotThinking` dùng: `chat.thinking1/2/3`, `reasoning1/2`, `toolCall1/2`, `searching1/2`, `writing1/2`, `fallback3/4`, `doingPhase`, `boomiThinkingAlt` — tồn tại trong cả 8 file `boom-desktop/public/locales/*.json` (đã kiểm: các key này không component nào khác tham chiếu). Hai lựa chọn đều an toàn: (a) để nguyên — vô hại, parity 8-locale không đổi; (b) xoá đồng loạt cả 15 key ở cả 8 file trong cùng commit để giữ parity. Khuyến nghị (a) cho patch xoá tối thiểu, (b) làm follow-up nếu muốn sạch triệt để. |
| Imports phụ thuộc | `BotThinking` import `BoomiAvatar`, `BotAvatar`, `useLanguage` — cả ba đều được nơi khác dùng, xoá file không mồ côi thêm module nào. |

**Cách verify sau xoá (integrator chạy):**

```bash
grep -rIn "BotThinking" boom-desktop/src/     # kỳ vọng: 0 kết quả (sau khi sửa comment ChatView)
cd boom-desktop && npx tsc --noEmit           # kỳ vọng: sạch — không file nào import nó nên không thể vỡ type
npm run build                                  # tuỳ chọn, kỳ vọng: vite build ok như bản 44c68ae
```

## 4. PHƯƠNG ÁN DỰ PHÒNG — chỉ khi main agent cam kết GCV-9 (wiring với dữ liệu thật)

Điều kiện tiên quyết: cam kết rõ ràng từ main agent. Khi đó spec như sau — nguyên tắc cứng: **`BotThinking` bỏ hẳn rotation, chỉ render dữ liệu được truyền vào; không dữ liệu thì render nhãn tĩnh trung tính.**

### 4.1 Dữ liệu thật hiện có trong `GroupChatView` (đã kiểm chứng trong code)

Stream group đi qua `apiMessageGroupStream(..., onStatus)` với sự kiện `GroupStreamStatus` (`boom-desktop/src/lib/botGroups.ts:266`):

```ts
export interface GroupStreamStatus { phase: string; detail?: string; bot_id?: string; bot_name?: string; }
```

`onStatus` (`GroupChatView.tsx:336–386`) đã duy trì buffer theo bot: `{ bot_name, text, narration, thought, plan: {text,status}[], mood }`, flush qua rAF vào state `streamBots`, render ở dòng 812–856 (avatar theo `mood`, plan checklist, thought, narration, text — toàn dữ liệu thật). Các phase backend thật phát: `thinking`, `reasoning`, `reasoning_token`, `tool_call`, `searching`, `token`, `segment_end`, `plan`, `handoff`, `bot_done`.

**Khoảng trống dữ kiện:** buffer hiện *gập* phase thành `mood` (`thinking|speaking|working|happy`) và **không giữ `phase`/`detail` gốc** — nên chưa có “phase/tool đang chạy” để truyền cho `BotThinking`. Đây là thay đổi bắt buộc phía GroupChatView (nhỏ, xem 4.2).

### 4.2 Thay đổi phía `GroupChatView.tsx` (ước lượng ~15–25 dòng)

1. Mở rộng kiểu buffer + `streamBots`: thêm `phase: string | null` và `detail: string | null` (khởi tạo `null` trong `bufFor`, dòng ~327).
2. Trong `onStatus`: mỗi sự kiện đặt `b.phase = st.phase; b.detail = st.detail ?? null;` trước các nhánh xử lý hiện có (giữ nguyên logic mood/plan/thought/text).
3. Điểm mount duy nhất được đề xuất: thay khối chờ `sending && streamBots.length === 0` hiện dùng `ThinkingDots` (dòng 859–887), **hoặc** render trong bong bóng stream của từng bot khi bot đó chưa có `text/thought/narration` — truyền:
   `phase={b.phase}`, `botId={b.bot_id}`, `botName={b.bot_name}`, `botEmoji={botById.get(b.bot_id)?.avatar_emoji}`, `botAvatarVariant={botById.get(b.bot_id)?.avatar_variant}` (map `botById` đã có sẵn tại nơi render, dòng ~814), và prop mới `detail={b.detail}`.

### 4.3 Thay đổi phía `BotThinking.tsx` (viết lại ~50–60/107 dòng)

1. **Xoá toàn bộ cơ chế xoay vòng:** `ROTATE_MS`, `useState tick`, `useEffect setInterval`, `FALLBACK_LINE_KEYS`, và mảng nhiều biến thể trong `PHASE_LINE_KEYS`. (Hệ quả phụ: nhánh `prefers-reduced-motion` cho interval thành thừa — bỏ; animation dots CSS giữ nguyên.)
2. Map xác định 1-phase → 1-nhãn, **tái dùng key đã có và đang live** `chat.phase_<phase>` (đã kiểm: locales có `phase_thinking`, `phase_reasoning`, `phase_tool_call`, `phase_searching`, `phase_writing`, `phase_tool_result`, `phase_done`): `const label = phase ? t(`chat.phase_${phase}`) : t("chat.thinking")` với fallback về `chat.thinking` khi key không tồn tại (đúng mẫu `ChatView.tsx:1009–1011`). Không cần thêm key locale mới → parity không đổi.
3. Thêm prop `detail?: string | null`: khi có (vd tên tool/sự kiện từ `st.detail`), hiển thị cạnh nhãn phase — đây mới là thông tin “đang chạy cái gì” thật; không có thì chỉ hiện nhãn phase, **không bịa thêm câu chữ**.
4. Giữ nguyên phần avatar (`BotAvatar`/`BoomiAvatar` với `status="thinking"`, `title={label}`) và cấu trúc `role="status" aria-live="polite"`.
5. Cập nhật doc comment đầu file: bỏ mô tả “rotating… gets funnier the longer the wait”.

### 4.4 Verify cho nhánh dự phòng (khi GCV-9 được cam kết)

```bash
grep -rn "BotThinking" boom-desktop/src/       # kỳ vọng: import + render thật trong GroupChatView
grep -n "ROTATE_MS\|setInterval\|FALLBACK_LINE_KEYS" boom-desktop/src/components/BotThinking.tsx  # kỳ vọng: 0
cd boom-desktop && npx tsc --noEmit            # sạch
# + lượt group thật: nhãn chỉ đổi khi có sự kiện SSE mới, đứng yên nếu backend im lặng
```

Ghi chú ngoài phạm vi GCV-9: slot tự nhiên khác là chat 1:1 — `ChatView` đã có sẵn state `phase` thật (dòng 114/629/714) nên wiring ở đó còn rẻ hơn; nhưng quyết định thuộc main agent/coordinator, worker không tự mở rộng phạm vi.

## 5. Kết luận cho coordinator

recommend: DELETE (preferred) / wire via GCV-9 (conditional)
