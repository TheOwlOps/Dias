/**
 * Unit tests for the slash-command parser in slashCommands.ts:
 * `parseSlashCommand`, `isSlashInput`, and the uniqueness of the
 * `SLASH_COMMANDS` names. Pure functions, plain node environment.
 *
 * Expectations are pinned to the real behavior of the source, including
 * the quirk that a lone "/" parses to an empty command name.
 *
 * The describes appended at the bottom (commandsForContext / catalogue
 * constants, getSlashQuery, filterSlashCommands, plus extra parse /
 * isSlashInput edges) follow REPORT-tests-design.md §2 (IDs CC/GQ/FS/
 * PG/IG/CT); they do not duplicate the 15 cases above.
 */
import { describe, expect, it } from "vitest";
import {
  CHAT_SLASH_COMMANDS,
  GROUP_SLASH_COMMANDS,
  SLASH_COMMANDS,
  commandsForContext,
  filterSlashCommands,
  getSlashQuery,
  isSlashInput,
  parseSlashCommand,
} from "./slashCommands";

describe("parseSlashCommand", () => {
  it("parses a bare command with no args", () => {
    expect(parseSlashCommand("/help")).toEqual({ name: "help", args: "" });
  });

  it("parses a command with space-separated args", () => {
    expect(parseSlashCommand("/new foo bar")).toEqual({
      name: "new",
      args: "foo bar",
    });
  });

  it("lowercases the command name", () => {
    expect(parseSlashCommand("/HELP")).toEqual({ name: "help", args: "" });
  });

  it("lowercases the name but preserves the args' case", () => {
    expect(parseSlashCommand("/Help Me")).toEqual({
      name: "help",
      args: "Me",
    });
  });

  it("trims leading/trailing whitespace before parsing", () => {
    expect(parseSlashCommand("  /clear")).toEqual({
      name: "clear",
      args: "",
    });
  });

  it("trims only the ends of the args, keeping inner spacing", () => {
    expect(parseSlashCommand("/new   a  b")).toEqual({
      name: "new",
      args: "a  b",
    });
  });

  it("returns null for a plain word", () => {
    expect(parseSlashCommand("help")).toBeNull();
  });

  it("returns null for an empty string", () => {
    expect(parseSlashCommand("")).toBeNull();
  });

  it("returns null when the slash is not at the start", () => {
    expect(parseSlashCommand("a/b")).toBeNull();
  });

  it("parses a lone slash to an empty name (pin: quirk)", () => {
    expect(parseSlashCommand("/")).toEqual({ name: "", args: "" });
  });
});

describe("isSlashInput", () => {
  it("is true for a lone slash", () => {
    expect(isSlashInput("/")).toBe(true);
  });

  it("is true when the slash follows leading spaces", () => {
    expect(isSlashInput("  /x")).toBe(true);
  });

  it("is false for an empty string", () => {
    expect(isSlashInput("")).toBe(false);
  });

  it("is false when the slash is not at the start", () => {
    expect(isSlashInput("x/")).toBe(false);
  });
});

describe("SLASH_COMMANDS", () => {
  it("has no duplicate command names", () => {
    const names = SLASH_COMMANDS.map((c) => c.name);
    expect(names.length).toBeGreaterThan(0);
    expect(new Set(names).size).toBe(names.length);
  });
});

// ---------------------------------------------------------------------------
// Appended per REPORT-tests-design.md §2 — 38 cases (CC/CT, GQ, FS, PG/IG).
// ---------------------------------------------------------------------------

describe("commandsForContext + catalogue constants", () => {
  it("CC-01: group context lists exactly help/new/clear in catalogue order", () => {
    expect(commandsForContext("group").map((c) => c.name)).toEqual([
      "help",
      "new",
      "clear",
    ]);
  });

  it("CC-02: chat context lists all five commands in catalogue order", () => {
    expect(commandsForContext("chat").map((c) => c.name)).toEqual([
      "help",
      "new",
      "clear",
      "compact",
      "resume",
    ]);
  });

  it("CC-03: returns a fresh array on every call (mutating it does not poison later calls or the catalogue)", () => {
    const a = commandsForContext("chat");
    a.pop();
    const b = commandsForContext("chat");
    expect(b).toHaveLength(5);
    expect(b).not.toBe(a);
    expect(SLASH_COMMANDS).toHaveLength(5);
  });

  it("CC-04: entries are the shared SLASH_COMMANDS definitions, not copies (pin)", () => {
    expect(commandsForContext("group")[0]).toBe(SLASH_COMMANDS[0]);
  });

  it("CC-05: GROUP_SLASH_COMMANDS contains help/new/clear", () => {
    expect(GROUP_SLASH_COMMANDS.map((c) => c.name)).toEqual([
      "help",
      "new",
      "clear",
    ]);
  });

  it("CC-06: CHAT_SLASH_COMMANDS contains all five commands", () => {
    expect(CHAT_SLASH_COMMANDS.map((c) => c.name)).toEqual([
      "help",
      "new",
      "clear",
      "compact",
      "resume",
    ]);
  });

  it("CC-07: every catalogue def has slash.* desc/usage keys and a non-empty contexts list", () => {
    for (const cmd of SLASH_COMMANDS) {
      expect(cmd.descKey.length).toBeGreaterThan(0);
      expect(cmd.descKey.startsWith("slash.")).toBe(true);
      expect(cmd.usageKey.length).toBeGreaterThan(0);
      expect(cmd.usageKey.startsWith("slash.")).toBe(true);
      expect(cmd.contexts.length).toBeGreaterThan(0);
    }
  });

  it("CT-01: SLASH_COMMANDS names are pinned in catalogue order", () => {
    expect(SLASH_COMMANDS.map((c) => c.name)).toEqual([
      "help",
      "new",
      "clear",
      "compact",
      "resume",
    ]);
  });
});

describe("getSlashQuery", () => {
  it("GQ-01: returns the partial command name and the slash index", () => {
    expect(getSlashQuery("/he", 3)).toEqual({ query: "he", start: 0 });
  });

  it("GQ-02: a bare slash already opens autocomplete with an empty query", () => {
    expect(getSlashQuery("/", 1)).toEqual({ query: "", start: 0 });
  });

  it("GQ-03: returns null for empty input", () => {
    expect(getSlashQuery("", 0)).toBeNull();
  });

  it("GQ-04: returns null when there is no slash", () => {
    expect(getSlashQuery("help", 4)).toBeNull();
  });

  it("GQ-05: allows leading spaces and start points at the slash", () => {
    expect(getSlashQuery("  /he", 5)).toEqual({ query: "he", start: 2 });
  });

  it("GQ-06: only the text before the caret counts — a space after the caret does not close the query", () => {
    expect(getSlashQuery("/he llo", 3)).toEqual({ query: "he", start: 0 });
  });

  it("GQ-07: a complete command name before following args still resolves at the name boundary", () => {
    expect(getSlashQuery("/help extra", 5)).toEqual({
      query: "help",
      start: 0,
    });
  });

  it("GQ-08: returns null once the caret has passed a space (typing args)", () => {
    expect(getSlashQuery("/help ", 6)).toBeNull();
  });

  it("GQ-09: clamps a caret beyond the input length", () => {
    expect(getSlashQuery("/he", 99)).toEqual({ query: "he", start: 0 });
  });

  it("GQ-10: clamps a negative caret to 0, leaving nothing before it", () => {
    expect(getSlashQuery("/he", -5)).toBeNull();
  });

  it("GQ-11: returns null when the caret is at position 0", () => {
    expect(getSlashQuery("/he", 0)).toBeNull();
  });

  it("GQ-12: the slash must be the first non-whitespace character (pin: a mid-text slash never opens)", () => {
    expect(getSlashQuery("a/he", 4)).toBeNull();
    expect(getSlashQuery("x /he", 5)).toBeNull();
  });

  it("GQ-13: preserves the query's case (pin: no lowercasing here)", () => {
    expect(getSlashQuery("/He", 3)).toEqual({ query: "He", start: 0 });
  });

  it("GQ-14: a leading tab is swallowed by trimStart and start points past it", () => {
    expect(getSlashQuery("\t/he", 4)).toEqual({ query: "he", start: 1 });
  });
});

describe("filterSlashCommands", () => {
  const names = (query: string, ctx: "chat" | "group") =>
    filterSlashCommands(query, ctx).map((c) => c.name);

  it("FS-01: an empty query returns every group command", () => {
    expect(names("", "group")).toEqual(["help", "new", "clear"]);
  });

  it("FS-02: an empty query returns every chat command", () => {
    expect(names("", "chat")).toEqual([
      "help",
      "new",
      "clear",
      "compact",
      "resume",
    ]);
  });

  it("FS-03: prefix matching narrows to help for both 'h' and 'he'", () => {
    expect(names("h", "chat")).toEqual(["help"]);
    expect(names("he", "chat")).toEqual(["help"]);
  });

  it("FS-04: matching is case-insensitive ('H' and 'He' both match help)", () => {
    expect(names("H", "chat")).toEqual(["help"]);
    expect(names("He", "chat")).toEqual(["help"]);
  });

  it("FS-05: 'c' in chat returns clear before compact (catalogue order)", () => {
    expect(names("c", "chat")).toEqual(["clear", "compact"]);
  });

  it("FS-06: 'c' in group returns only clear (context filter applies together with the prefix)", () => {
    expect(names("c", "group")).toEqual(["clear"]);
  });

  it("FS-07: 'r' matches resume in chat but nothing in group", () => {
    expect(names("r", "chat")).toEqual(["resume"]);
    expect(names("r", "group")).toEqual([]);
  });

  it("FS-08: unknown prefixes and queries longer than the command name match nothing (pin: startsWith direction)", () => {
    expect(names("xyz", "chat")).toEqual([]);
    expect(names("helpX", "chat")).toEqual([]);
  });

  it("FS-09: a query still carrying the leading slash matches nothing (pin: query is the bare fragment)", () => {
    expect(names("/h", "chat")).toEqual([]);
  });

  it("FS-10: a whitespace query matches nothing", () => {
    expect(names(" ", "chat")).toEqual([]);
  });
});

describe("parseSlashCommand / isSlashInput — extra edges", () => {
  it("PG-01: a tab is not a separator — it stays in the command name (pin: quirk)", () => {
    expect(parseSlashCommand("/help\tme")).toEqual({
      name: "help\tme",
      args: "",
    });
  });

  it("PG-02: a trailing space yields empty args", () => {
    expect(parseSlashCommand("/help ")).toEqual({ name: "help", args: "" });
  });

  it("PG-03: whitespace-only input returns null", () => {
    expect(parseSlashCommand("   ")).toBeNull();
  });

  it("PG-04: '//' parses to the name '/' (pin: no name validation at parse level)", () => {
    expect(parseSlashCommand("//")).toEqual({ name: "/", args: "" });
  });

  it("IG-01: isSlashInput is true when the slash follows a leading tab", () => {
    expect(isSlashInput("\t/x")).toBe(true);
  });

  it("IG-02: isSlashInput is false for whitespace-only input", () => {
    expect(isSlashInput("   ")).toBe(false);
  });
});
