/**
 * Source-level regression test for EmailLoginForm.
 *
 * This repo's vitest environment is plain node — no jsdom and no
 * @testing-library/react — so the component cannot be mounted and
 * submitted here. Instead we pin the fix at the source level: the
 * connect request must go to `${API_BASE}/api/connectors/email/connect`
 * (a relative `/api/...` URL is dead inside the Tauri shell, which has
 * no backend origin) and no bare relative fetch may remain.
 */
import { describe, expect, it } from "vitest";
// Vite raw import: the component source as a string.
import source from "./EmailLoginForm.tsx?raw";

describe("EmailLoginForm connect URL", () => {
  it("posts to the API_BASE-qualified email connect endpoint", () => {
    expect(source).toContain("${API_BASE}/api/connectors/email/connect");
  });

  it("imports API_BASE from ../lib/api", () => {
    // The pinned contract is that API_BASE is imported from
    // ../lib/api — NOT that it is the only named import on the line.
    // The exact-line assertion broke when apiAuthHeaders legitimately
    // joined the same import (the global token gate); the import
    // statement must still name API_BASE among its imports from
    // exactly "../lib/api".
    expect(source).toMatch(
      /import\s*\{[^}]*\bAPI_BASE\b[^}]*\}\s*from\s*"\.\.\/lib\/api";/,
    );
  });

  it("has no bare relative /api fetch", () => {
    expect(source).not.toContain('fetch("/api/');
  });
});
