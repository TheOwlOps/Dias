# REPORT — worker/gui-visual-checklist (cụm 14: Visual QA + tài liệu)

- **Branch:** `worker/gui-visual-checklist` (từ `origin/main` @ `44c68ae`)
- **Worktree:** `~/workspace/wt-gui-visual-checklist`
- **Loại việc:** docs-only. Không sửa code, không chạm các file cấm
  (`GroupChatView.tsx`, `teamchat.css`, `botGroups.ts`, `locales/*.json` — chỉ đọc).
- **tsc: n/a (docs-only)**
- **Push/merge:** không push, không merge (theo kỷ luật worker).

## File đã tạo (duy nhất 1 file tài liệu + report này)

- `docs/group-ui-enterprise-checklist.md` — checklist nghiệm thu "chuẩn
  enterprise" cho giao diện group bot của Boom: **123 tiêu chí dạng checkbox**,
  mỗi tiêu chí gồm nội dung yêu cầu + cách kiểm chứng (mở surface nào, nhìn/chạy
  gì) + trạng thái tĩnh suy từ code (`ĐẠT (tĩnh)` / `MỘT PHẦN` / `CHƯA CÓ` /
  `Cần kiểm chứng runtime`).

## Bao phủ (12 mục theo yêu cầu)

1. Sidebar danh sách group (avatar stack, chief badge, trạng thái, preview)
2. Tạo nhóm wizard (chọn member 2–6, đặt tên, chọn chief, preview đội hình)
3. Quản lý nhóm (settings, chief, members, danger zone; ghi rõ rename CHƯA có backend API)
4. Group chat workspace (command header 60px, inspector 324px, roster trạng thái làm việc, coordination feed 6 tin + live rows, DM handoff card)
5. Composer (mention, slash command theo context, audience indicator)
6. Stream states (plan card, thoughts, narration — inline ở group, đối chiếu PlanCard/Thoughts của 1:1)
7. Empty/onboarding
8. i18n 8 locale (đã đếm thật: 845 khóa lá/locale, namespace `group` 136 khóa/locale, parity đủ 8 file)
9. Accessibility (dialog focus, combobox mention, contrast — kèm số đo tương phản tính từ token)
10. Responsive (1180 inspector drawer, 1100 rail, 820 header gọn, 800/560, <768 drawer app)
11. Light theme parity (kèm ngoại lệ màu hue của `.dm-status-*`)
12. Hiệu năng render (rAF batching, near-bottom scroll, không virtualization, N+1 preview)

Nền tảng ghi đúng chuẩn dự án: monochrome theo token
`--bg/--surface/--surface-2/--border/--text/--muted/--accent`; font **Outfit**
(display) + **Work Sans** (body) + JetBrains Mono — không có Inter; header
chuẩn 48px, group command header 60px.

## Nguồn đối chiếu (chỉ đọc)

`GroupChatView.tsx`, `Sidebar.tsx`, `BotGroupManager.tsx`,
`GroupMessageParts.tsx`, `DmHandoffCard.tsx`, `PlanCard.tsx`, `Thoughts.tsx`,
`BoomiEmptyState.tsx`, `EmptyState.tsx`, `App.tsx`, `lib/botGroups.ts`,
`lib/slashCommands.ts`, `lib/language.tsx`, `lib/useTheme.ts`,
`styles/teamchat.css`, `styles/accessibility.css`, `styles/responsive.css`,
`tokens/theme.css`, `public/locales/*.json` (8 file),
`crates/boom-core/src/server/mod.rs` + `routes/bot_groups.rs` (xác nhận tập route).

## Gap thật đã ghi vào checklist (bảng G1–G12 cuối tài liệu)

- G1 Modal nhóm chưa có focus trap / Escape / trả focus.
- G2 Mention thiếu `role="combobox"` + `aria-activedescendant`.
- G3 Rename nhóm chưa có backend API lẫn UI.
- G4 Tạo nhóm chưa chọn được chief, chưa có preview đội hình (modal 1 màn hình, chưa phải wizard nhiều bước).
- G5 Hàng group ở sidebar chưa có chief badge / chỉ dấu đang hoạt động.
- G6 `/help` trong group liệt kê `/compact` + `/resume` nhưng group không xử lý (rơi vào "unknown").
- G7 Composer chưa có chỉ dấu thường trực về chế độ trả lời trước khi gửi.
- G8 Chưa có danger-zone section có nhãn (đang là icon + modal xác nhận).
- G9 `--muted` trên `--surface-2` ở light ≈ 4.29:1 (< 4.5:1) — cần soi từng vị trí khi nghiệm thu runtime.
- G10 Màu trạng thái DM dùng hue cứng, lệch monochrome — cần quyết định nghiệm thu.
- G11 Chưa virtualization transcript; preview sidebar tốn N+1 request tải toàn bộ tin.
- G12 Chưa có onboarding riêng cho group.

## Không bịa / giới hạn

- Mọi "trạng thái tĩnh" đều trỏ được về file/class/hàm cụ thể trong repo tại `44c68ae`.
- Mục nào không kết luận được bằng đọc tĩnh đều ghi `Cần kiểm chứng runtime`;
  mục 12 (hiệu năng) nêu rõ ngưỡng là ngưỡng nghiệm thu, không phải số đã đo.
- Chỉ mô tả pattern UX ở mức hành vi; không sao chép tài sản/văn bản độc quyền của bên thứ ba.
