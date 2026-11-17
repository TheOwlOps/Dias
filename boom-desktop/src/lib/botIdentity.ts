/**
 * Bot identity colour — the ONE resolver every surface uses when a
 * bot's colour leaves its avatar (UI wave "identity colour + motion",
 * design §2.1/§5.2).
 *
 * A bot's colour already exists: the stored look colour
 * (`bot.avatar_color`) wins, else the id hash picks one of the
 * original 12 swatches — that is `botColor()` in BotAvatar, and the
 * resolver's `raw` value is exactly that, unchanged. Raw alone cannot
 * carry UI chrome, though: the palette contains a near-black
 * (`#0a0a0c`, ~1.05:1 on black — invisible as a ring) and a near-white
 * (`#f1efe9` — invisible on light surfaces), so the resolver derives
 * two more values from raw by moving ONLY the HSL lightness until a
 * WCAG contrast floor holds against every surface of the active
 * theme. Hue and saturation never move, so a bot is the same colour
 * everywhere; only the lightness adapts to the ground it sits on.
 *
 *   raw     — the avatar's own tint (BotAvatar's `--gw-ink`).
 *   graphic — ≥ 3:1 against the theme's surfaces; rings, chart bars,
 *             presence dots, row tints.
 *   text    — ≥ 4.5:1 against the theme's surfaces; names and any
 *             text that carries identity.
 *
 * Components never adjust colour themselves — they consume these
 * three values (usually as the scoped CSS vars `--bot-accent`,
 * `--bot-graphic`, `--bot-text` from `botIdentityStyle`) and fall
 * back to the neutral tokens when no bot is the subject.
 */
import { useMemo, useSyncExternalStore, type CSSProperties } from "react";
import { botColor } from "../components/BotAvatar";

export type AppTheme = "dark" | "light";

export interface BotIdentity {
  /** The bot's own colour, exactly as its avatar renders it. */
  raw: string;
  /** Raw with lightness clamped for ≥ 3:1 graphics contrast. */
  graphic: string;
  /** Raw with lightness clamped for ≥ 4.5:1 text contrast. */
  text: string;
}

/** Surfaces identity colour must read against, per theme — the app's
 *  own surface steps (theme.css), so the guarantee covers the roster
 *  (sidebar), panels, headers and cards alike. */
export const IDENTITY_SURFACES: Record<AppTheme, readonly string[]> = {
  dark: ["#000000", "#0e0e0e", "#1a1a1a", "#242424"],
  light: ["#ffffff", "#fcfcfc", "#f5f5f5", "#f0f0ef"],
};

export const GRAPHIC_MIN_CONTRAST = 3;
export const TEXT_MIN_CONTRAST = 4.5;

/* --- colour math ---------------------------------------------------- */

interface Rgb {
  r: number;
  g: number;
  b: number;
}

export function hexToRgb(hex: string): Rgb {
  const n = parseInt(hex.slice(1), 16);
  return { r: (n >> 16) & 0xff, g: (n >> 8) & 0xff, b: n & 0xff };
}

function rgbToHex({ r, g, b }: Rgb): string {
  const c = (v: number) =>
    Math.round(Math.min(255, Math.max(0, v)))
      .toString(16)
      .padStart(2, "0");
  return `#${c(r)}${c(g)}${c(b)}`;
}

interface Hsl {
  h: number; // 0..360
  s: number; // 0..1
  l: number; // 0..1
}

export function rgbToHsl({ r, g, b }: Rgb): Hsl {
  const rn = r / 255;
  const gn = g / 255;
  const bn = b / 255;
  const max = Math.max(rn, gn, bn);
  const min = Math.min(rn, gn, bn);
  const l = (max + min) / 2;
  if (max === min) return { h: 0, s: 0, l };
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h: number;
  if (max === rn) h = ((gn - bn) / d + (gn < bn ? 6 : 0)) * 60;
  else if (max === gn) h = ((bn - rn) / d + 2) * 60;
  else h = ((rn - gn) / d + 4) * 60;
  return { h, s, l };
}

export function hslToRgb({ h, s, l }: Hsl): Rgb {
  const hn = (((h % 360) + 360) % 360) / 360;
  if (s === 0) {
    const v = l * 255;
    return { r: v, g: v, b: v };
  }
  const q = l < 0.5 ? l * (1 + s) : l + s - l * s;
  const p = 2 * l - q;
  const chan = (t: number) => {
    let tn = t;
    if (tn < 0) tn += 1;
    if (tn > 1) tn -= 1;
    if (tn < 1 / 6) return p + (q - p) * 6 * tn;
    if (tn < 1 / 2) return q;
    if (tn < 2 / 3) return p + (q - p) * (2 / 3 - tn) * 6;
    return p;
  };
  return {
    r: chan(hn + 1 / 3) * 255,
    g: chan(hn) * 255,
    b: chan(hn - 1 / 3) * 255,
  };
}

/** WCAG relative luminance of a #rrggbb colour. */
export function relativeLuminance(hex: string): number {
  const { r, g, b } = hexToRgb(hex);
  const lin = (v: number) => {
    const s = v / 255;
    return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
  };
  return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b);
}

/** WCAG contrast ratio between two #rrggbb colours (1..21). */
export function contrastRatio(a: string, b: string): number {
  const la = relativeLuminance(a);
  const lb = relativeLuminance(b);
  const hi = Math.max(la, lb);
  const lo = Math.min(la, lb);
  return (hi + 0.05) / (lo + 0.05);
}

function minContrastOn(hex: string, surfaces: readonly string[]): number {
  let m = Infinity;
  for (const s of surfaces) m = Math.min(m, contrastRatio(hex, s));
  return m;
}

/**
 * Move only the lightness of `hex` until its contrast against EVERY
 * surface of the theme reaches `target`. Dark theme lightens, light
 * theme darkens (the same inversion `--status-working` is calibrated
 * with). A colour that already passes is returned unchanged.
 */
export function deriveForContrast(
  hex: string,
  theme: AppTheme,
  target: number,
): string {
  const surfaces = IDENTITY_SURFACES[theme];
  const raw = hex.toLowerCase();
  if (minContrastOn(raw, surfaces) >= target) return raw;
  const hsl = rgbToHsl(hexToRgb(raw));
  // Binary search the lightness between the raw value and the theme's
  // safe extreme for the value closest to raw that meets the floor.
  let lo = theme === "dark" ? hsl.l : 0.02;
  let hi = theme === "dark" ? 0.97 : hsl.l;
  for (let i = 0; i < 24; i++) {
    const mid = (lo + hi) / 2;
    const candidate = rgbToHex(hslToRgb({ h: hsl.h, s: hsl.s, l: mid }));
    const ok = minContrastOn(candidate, surfaces) >= target;
    if (theme === "dark") {
      if (ok) hi = mid;
      else lo = mid;
    } else {
      if (ok) lo = mid;
      else hi = mid;
    }
  }
  const l = theme === "dark" ? hi : lo;
  return rgbToHex(hslToRgb({ h: hsl.h, s: hsl.s, l }));
}

/* --- the resolver ---------------------------------------------------- */

/**
 * Resolve a bot's identity colour for a theme. `storedColor` is the
 * bot's `avatar_color` (null/undefined/invalid → the id-hash colour,
 * via `botColor` — the same call BotAvatar makes for `--gw-ink`, so
 * `raw` always matches the avatar on screen).
 */
export function resolveBotIdentity(
  botId: string,
  storedColor: string | null | undefined,
  theme: AppTheme,
): BotIdentity {
  const raw = botColor(botId, storedColor).toLowerCase();
  return {
    raw,
    graphic: deriveForContrast(raw, theme, GRAPHIC_MIN_CONTRAST),
    text: deriveForContrast(raw, theme, TEXT_MIN_CONTRAST),
  };
}

/** The scoped CSS vars components consume (design §2.1). */
export function botIdentityVars(identity: BotIdentity): CSSProperties {
  return {
    "--bot-accent": identity.raw,
    "--bot-graphic": identity.graphic,
    "--bot-text": identity.text,
  } as CSSProperties;
}

/* --- theme tracking -------------------------------------------------- */

function readTheme(): AppTheme {
  if (typeof document !== "undefined") {
    const t = document.documentElement.dataset.theme;
    if (t === "light" || t === "dark") return t;
  }
  try {
    const v = window.localStorage.getItem("boom.theme");
    if (v) return JSON.parse(v) === "light" ? "light" : "dark";
  } catch {
    /* storage unavailable — dark is the app's default look */
  }
  return "dark";
}

const themeListeners = new Set<() => void>();
let themeObserver: MutationObserver | null = null;

function subscribeTheme(onChange: () => void): () => void {
  themeListeners.add(onChange);
  if (!themeObserver && typeof MutationObserver !== "undefined") {
    themeObserver = new MutationObserver(() => {
      for (const fn of themeListeners) fn();
    });
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-theme"],
    });
  }
  return () => {
    themeListeners.delete(onChange);
    if (themeListeners.size === 0 && themeObserver) {
      themeObserver.disconnect();
      themeObserver = null;
    }
  };
}

/** The app's active theme, reactive to the Settings switch (one
 *  shared observer for every subscriber, however many rows ask). */
export function useAppTheme(): AppTheme {
  return useSyncExternalStore(subscribeTheme, readTheme, () => "dark" as AppTheme);
}

/** A bot's identity colour for the active theme, plus the scoped CSS
 *  vars ready to spread onto the element that scopes the bot's
 *  surfaces (roster row, chat view, panel, member row). */
export function useBotIdentity(
  botId: string,
  storedColor: string | null | undefined,
): { identity: BotIdentity; style: CSSProperties } {
  const theme = useAppTheme();
  const identity = useMemo(
    () => resolveBotIdentity(botId, storedColor, theme),
    [botId, storedColor, theme],
  );
  const style = useMemo(() => botIdentityVars(identity), [identity]);
  return { identity, style };
}
