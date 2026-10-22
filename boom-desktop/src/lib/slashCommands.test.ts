/**
 * Unit tests for the slash-command parser in slashCommands.ts:
 * `parseSlashCommand`, `isSlashInput`, and the uniqueness of the
 * `SLASH_COMMANDS` names. Pure functions, plain node environment.
 *
 * Expectations are pinned to the real behavior of the source, including
 * the quirk that a lone "/" parses to an empty command name.
 */
import { describe, expect, it } from "vitest";
import {
  SLASH_COMMANDS,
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
