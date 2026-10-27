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
    expect(source).toContain('import { API_BASE } from "../lib/api";');
  });

  it("has no bare relative /api fetch", () => {
    expect(source).not.toContain('fetch("/api/');
  });
});
