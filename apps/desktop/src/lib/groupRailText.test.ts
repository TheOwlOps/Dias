import { describe, expect, it } from "vitest";
import { humanizeRailText } from "./groupRailText";

const LABELS = {
  workspace: "the bot's workspace",
  bot: "a bot",
  botNames: new Map([["bot_1792651298_17273_362266365", "EvalA"]]),
};
const EVALA = "bot_1792651298_17273_362266365";
const AUDIT_PATH = `/home/hatch/workspace/diastest-home3/bots/${EVALA}/machine/workspace`;

describe("humanizeRailText", () => {
  it("turns the audit's verbatim machine path into the workspace label", () => {
    const out = humanizeRailText(`My current folder is '${AUDIT_PATH}' and I saved the draft there.`, LABELS);
    expect(out).toBe("My current folder is 'the bot's workspace' and I saved the draft there.");
    expect(out).not.toContain("/home/");
    expect(out).not.toContain("bot_");
  });

  it("resolves a known raw bot id inside text to the bot's name", () => {
    expect(humanizeRailText(`notes ${EVALA} left there`, LABELS)).toBe("notes EvalA left there");
  });

  it("falls back to the generic bot label for unknown ids", () => {
    expect(humanizeRailText("handed to bot_999_1_2 for review", LABELS)).toBe("handed to a bot for review");
  });

  it("collapses a non-workspace absolute path to its basename", () => {
    expect(humanizeRailText("opened /home/son/projects/dias/report.pdf today", LABELS)).toBe(
      "opened report.pdf today",
    );
  });

  it("humanizes windows paths the same way", () => {
    expect(humanizeRailText("saved in C:\\Users\\son\\bots\\bot_1\\machine\\workspace\\a.txt", LABELS)).toBe(
      "saved in the bot's workspace",
    );
  });

  it("leaves short virtual /workspace/<file> paths untouched", () => {
    const s = "📁 Saved to /workspace/notes.md";
    expect(humanizeRailText(s, LABELS)).toBe(s);
  });

  it("leaves plain prose untouched", () => {
    const s = "Population draft received — checking the numbers now.";
    expect(humanizeRailText(s, LABELS)).toBe(s);
  });
});
