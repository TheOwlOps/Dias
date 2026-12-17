import { describe, expect, it } from "vitest";
import { filterAppChoices, type AppChoice } from "./appMention";

const choices: AppChoice[] = [
  { id: "gmail", label: "Gmail" },
  { id: "gdrive", label: "Google Drive" },
  { id: "qbooks", label: "QuickBooks" },
];

describe("filterAppChoices", () => {
  it("returns the whole list for an empty query", () => {
    expect(filterAppChoices(choices, "")).toBe(choices);
    expect(filterAppChoices(choices, "  ")).toBe(choices);
  });

  it("matches by label, case-insensitively", () => {
    expect(filterAppChoices(choices, "drive")).toEqual([choices[1]]);
    expect(filterAppChoices(choices, "QUICK")).toEqual([choices[2]]);
  });

  it("matches by connector id too", () => {
    expect(filterAppChoices(choices, "gma")).toEqual([choices[0]]);
  });

  it("returns nothing when nothing matches", () => {
    expect(filterAppChoices(choices, "zzz")).toEqual([]);
  });
});
