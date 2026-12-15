/**
 * Platform detection for the unified window chrome (P3.3).
 *
 * Pure and injectable so it can be unit-tested with UA strings: callers in
 * the app call `detectPlatform()` with no arguments (reads `navigator`),
 * tests pass explicit UA / platform hints.
 *
 * The result drives two things:
 *  - `document.documentElement.dataset.platform` ("mac" | "win" | "linux"),
 *    which the chrome reservation CSS keys on (`:root[data-platform=…]`).
 *  - `WindowControls`, which only renders its self-drawn caption buttons
 *    on Windows (macOS keeps native traffic lights, Linux keeps native
 *    decorations — see src-tauri/tauri.{macos,windows}.conf.json).
 */

export type PlatformId = "mac" | "win" | "linux";

function defaultNavigatorValues(): { ua: string; platformHint: string } {
  try {
    const nav = navigator as Navigator & {
      userAgentData?: { platform?: string };
      platform?: string;
    };
    return {
      ua: nav.userAgent || "",
      platformHint: nav.userAgentData?.platform || nav.platform || "",
    };
  } catch {
    return { ua: "", platformHint: "" };
  }
}

/**
 * Classify a user-agent / platform pair. Windows is checked first
 * ("Windows NT", "Win32"), then macOS ("Macintosh", "Mac OS X",
 * "MacIntel"); anything else — including an unknown/empty UA — falls
 * back to "linux", the native-decorations platform, which is the safe
 * default (no self-drawn controls, no reserved caption space beyond
 * what the CSS gates on the explicit "win"/"mac" attributes).
 */
export function detectPlatform(ua?: string, platformHint?: string): PlatformId {
  const values =
    ua === undefined && platformHint === undefined
      ? defaultNavigatorValues()
      : { ua: ua ?? "", platformHint: platformHint ?? "" };
  const haystack = `${values.ua} ${values.platformHint}`;
  // NB: no bare /win/ test — "Darwin" (the macOS hint below) contains it.
  if (/windows|win32|win64|winnt/i.test(haystack)) return "win";
  if (/macintosh|mac os x|macintel|darwin/i.test(haystack)) return "mac";
  return "linux";
}

/** Stamp the detected platform onto <html> for the chrome CSS. */
export function applyPlatformDataset(): PlatformId {
  const platform = detectPlatform();
  try {
    document.documentElement.dataset.platform = platform;
  } catch {
    /* document unavailable (SSR/tests) — CSS gating simply stays off */
  }
  return platform;
}

/** Open an external http(s) URL in the system browser (Tauri) or a new tab (web dev). */
export async function openExternal(url: string): Promise<void> {
  try {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}
