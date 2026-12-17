import { describe, expect, it } from "vitest";
import { summarizeHiddenChars } from "./hiddenChars";

const ZWSP = "​";
const RLO = "‮";
const FSI = "⁦";
const SHY = "­";
const WJ = "⁠";

describe("summarizeHiddenChars", () => {
  it("returns null for ordinary text", () => {
    expect(summarizeHiddenChars("Pay 250.000₫ to the landlord")).toBeNull();
    expect(summarizeHiddenChars("")).toBeNull();
  });

  it("counts zero-width characters", () => {
    const s = summarizeHiddenChars(`pay${ZWSP}now`);
    expect(s).toMatchObject({ count: 1, zeroWidth: 1, bidi: 0 });
  });

  it("counts bidi controls separately", () => {
    const s = summarizeHiddenChars(`abc${RLO}def${FSI}`);
    expect(s).toMatchObject({ count: 2, bidi: 2, zeroWidth: 0 });
  });

  it("counts other format characters (soft hyphen, word joiner)", () => {
    const s = summarizeHiddenChars(`a${SHY}b${WJ}c`);
    expect(s).toMatchObject({ count: 2, format: 2 });
  });
});
