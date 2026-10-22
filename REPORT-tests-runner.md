# REPORT — tests-runner (cụm 13: Test frontend Boom)

- **Worktree:** `~/workspace/wt-gui-tests-runner`
- **Branch:** `worker/gui-tests-runner` (tạo từ `origin/main` = `44c68ae`)
- **Phạm vi:** chỉ lát runner — chưa có file test nào trong lát này (đúng thiết kế đã chốt từ worker tests-design).

## Thay đổi (3 file tracked + report này)

1. **`boom-desktop/package.json`**
   - Thêm script: `"test": "vitest run"` (giữ nguyên mọi script khác).
   - Thêm devDependency: `"vitest": "^2"` (họ tương thích Vite 5 đang dùng — `vite ^5.3.0`; không nhảy Vitest 3).
   - Không đổi dependency/script nào khác, không đổi version của package.
2. **`boom-desktop/vitest.config.ts`** (mới) — tối thiểu, đúng nội dung đã chốt:
   ```ts
   import { defineConfig } from "vitest/config";

   export default defineConfig({
     test: {
       include: ["src/**/*.test.{ts,tsx}"],
       environment: "node",
     },
   });
   ```
   Không nạp `@vitejs/plugin-react`, không jsdom, không coverage, không testing-library.
3. **`boom-desktop/package-lock.json`** — cập nhật bằng `npm install` thật (xem dưới).

Không đụng `pnpm-lock.yaml`, không sửa bất kỳ source/test file nào khác.

## npm install — KẾT QUẢ THẬT

- Lệnh: `npm install --no-audit --no-fund` trong `boom-desktop/` của worktree.
- **Thành công ngay lần đầu** (không cần thử lại): `added 273 packages in 20s`, exit 0.
  Môi trường: node `v24.20.0`, npm `10.9.4`.
- **Phiên bản vitest thực tế đã cài: `2.1.9`** — kiểm chứng 3 cách khớp nhau:
  `npx vitest --version` → `vitest/2.1.9 linux-x64 node-v24.20.0`;
  `node_modules/vitest/package.json` → `2.1.9`;
  `package-lock.json` mục `node_modules/vitest` → `2.1.9` (kèm các gói `@vitest/* 2.1.9`).
- **Trạng thái package-lock.json: ĐÃ cập nhật và khớp** với `package.json` (vitest `^2` → lock 2.1.9).
- Ghi chú phụ trong lockfile: npm tự đồng bộ trường `version` ở đầu lockfile từ `0.13.8` → `0.1.0`
  cho khớp `package.json` (lockfile cũ đã lệch sẵn từ trước lượt này; đây là hệ quả của `npm install`,
  không phải thay đổi version do worker này chủ động đặt ra). Ngoài vitest và đồng bộ version đó,
  diff lockfile không xoá/thay gói nào khác (chỉ thêm cây vitest).

## Kiểm chứng — KẾT QUẢ THẬT

### `npm test`
```
> @theowlops/boom-desktop@0.1.0 test
> vitest run

 RUN  v2.1.9 /home/hatch/workspace/wt-gui-tests-runner/boom-desktop

include: src/**/*.test.{ts,tsx}
exclude:  **/node_modules/**, **/dist/**, **/cypress/**, **/.{idea,git,cache,output,temp}/**, **/{karma,rollup,webpack,vite,vitest,jest,ava,babel,nyc,cypress,tsup,build,eslint,prettier}.config.*

No test files found, exiting with code 1
```
- Exit code: **1** — do **"No test files found"**, đúng kỳ vọng của lát runner:
  hiện repo chưa có file `src/**/*.test.{ts,tsx}` nào (đã đếm: 0 file).
  Runner, config include và script đều chạy đúng; không tạo file test giả để làm xanh.

### `npx tsc --noEmit`
- Chạy trong `boom-desktop/` của worktree: **exit 0, không có output lỗi** (sạch).
- Lưu ý: `tsconfig.json` chỉ `include: ["src"]` nên `vitest.config.ts` ở gốc `boom-desktop/`
  không nằm trong phạm vi typecheck đó — tsc sạch không phải bằng chứng về type của file config;
  config đã được vitest nạp và chạy thật trong lượt `npm test` ở trên.

## .gitignore — điểm cần biết khi tích hợp

- File mới `boom-desktop/vitest.config.ts` rơi vào rule `.gitignore:39` (`boom-*/*`) nên bị git
  coi là ignored khi còn untracked (giống hệt tình trạng của `vite.config.ts`/`tsconfig.json` lúc mới thêm).
- Worker này **không sửa `.gitignore`** (ngoài phạm vi được phép) — file được `git add -f` để trở thành tracked.
  Sau khi tracked, các lần sửa sau vẫn hiện diff bình thường. Nếu main agent muốn, có thể bổ sung
  negation `!boom-desktop/vitest.config.ts` vào `.gitignore` ở lượt riêng.

## Tự rà diff

- `git diff --stat` trước commit: chỉ `boom-desktop/package.json` (+ script, + devDep),
  `boom-desktop/package-lock.json` (cây vitest + đồng bộ version), thêm mới
  `boom-desktop/vitest.config.ts` và `REPORT-tests-runner.md`. Không có file nào khác.

## Rủi ro / còn mở

- `npm test` sẽ tiếp tục exit 1 cho tới khi cụm test-files thêm ít nhất một file `*.test.ts(x)` thật —
  đây là trạng thái kỳ vọng, không phải lỗi runner; CI cần biết điều này nếu bật job test ngay.
- Vitest khoá ở họ `^2` (đã cài 2.1.9): tương thích Vite 5 hiện tại; nếu sau này nâng Vite/Vitest 3
  cần lượt riêng.
- `environment: "node"` — các test cần DOM/jsdom hoặc render component chưa chạy được trong cấu hình này
  (chủ đích của đợt này); sẽ cần bổ sung khi có test UI thật.
- Chưa verify `npm ci` sạch từ lockfile trên máy/CI khác (chỉ verify `npm install` + chạy local trong worktree này).
