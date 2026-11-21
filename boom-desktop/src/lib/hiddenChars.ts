/**
 * Hidden-character detection for owner-facing approval cards —
 * pure helpers, unit-tested in hiddenChars.test.ts.
 *
 * Model-authored text on a card the owner is about to approve can
 * smuggle invisible Unicode: zero-width characters, bidi controls
 * that reorder how text displays, and other format characters.
 * The card shows the text as-is; this only ADDS a quiet warning
 * naming how many hidden characters are present and of what kind,
 * so the owner can look twice before approving.
 */

export interface HiddenCharSummary {
  /** Total hidden characters found. */
  count: number;
  zeroWidth: number;
  bidi: number;
  format: number;
}

function classify(cp: number): "zeroWidth" | "bidi" | "format" {
  if (
    cp === 0x200b || // zero width space
    cp === 0x200c || // zero width non-joiner
    cp === 0x200d || // zero width joiner
    cp === 0xfeff // zero width no-break space / BOM
  ) {
    return "zeroWidth";
  }
  if ((cp >= 0x202a && cp <= 0x202e) || (cp >= 0x2066 && cp <= 0x2069)) {
    return "bidi";
  }
  return "format";
}

/** Matches Unicode general category Cf (format) — zero-width,
 *  bidi controls, soft hyphen, word joiner, tag characters, … */
const FORMAT_RE = /\p{Cf}/gu;

/**
 * Summarize hidden characters in `text`; null when there are none.
 * Iterates by code point so astral format characters count once.
 */
export function summarizeHiddenChars(text: string): HiddenCharSummary | null {
  FORMAT_RE.lastIndex = 0;
  let count = 0;
  let zeroWidth = 0;
  let bidi = 0;
  let format = 0;
  let m: RegExpExecArray | null;
  while ((m = FORMAT_RE.exec(text)) !== null) {
    const cp = m[0].codePointAt(0) ?? 0;
    const kind = classify(cp);
    count += 1;
    if (kind === "zeroWidth") zeroWidth += 1;
    else if (kind === "bidi") bidi += 1;
    else format += 1;
  }
  if (count === 0) return null;
  return { count, zeroWidth, bidi, format };
}
