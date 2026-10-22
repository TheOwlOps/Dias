/**
 * Unit tests for the interpolation added to language.tsx: the pure
 * `interpolate` helper that `t(key, params?)` delegates to. Plain node
 * environment — the provider's `t` is a thin wrapper (dict lookup, then
 * `interpolate`), so the substitution contract is pinned here.
 *
 * Key behaviors under test: single-pass substitution (an inserted value is
 * never re-scanned), a missing param leaves its placeholder verbatim, and
 * calling without params returns the template untouched — which is what
 * keeps the existing `.replace()`-by-hand call sites behaving as before.
 */
import { describe, expect, expectTypeOf, it } from "vitest";
import { interpolate, useLanguage } from "./language";

type TFn = ReturnType<typeof useLanguage>["t"];

// Compile-time only: the widened context `t` must remain assignable to the
// legacy one-argument signature `(key: string) => string` that helpers in
// Thoughts.tsx, ChannelAccordion.tsx, ChannelMonitor.tsx, SettingsModal.tsx
// and UsageCost.tsx declare for their `t` parameter. If that ever stops
// holding, `tsc --noEmit` fails on this line.
const tAssignableToLegacy: (t: TFn) => (key: string) => string = (t) => t;
void tAssignableToLegacy;

describe("interpolate", () => {
  it("replaces a single placeholder", () => {
    expect(interpolate("Set {name} as chief", { name: "EvalB" })).toBe(
      "Set EvalB as chief",
    );
  });

  it("replaces multiple distinct placeholders", () => {
    expect(
      interpolate("{done} of {total} steps", { done: "2", total: "5" }),
    ).toBe("2 of 5 steps");
  });

  it("replaces every occurrence of a repeated placeholder", () => {
    expect(interpolate("{name} … {name}", { name: "Boomi" })).toBe(
      "Boomi … Boomi",
    );
  });

  it("accepts number params without a manual String() at the call site", () => {
    expect(interpolate("{count} members", { count: 3 })).toBe("3 members");
    expect(interpolate("{count} blocked", { count: 0 })).toBe("0 blocked");
  });

  it("keeps a placeholder verbatim when its param is missing", () => {
    expect(interpolate("Remove {name} from the group", {})).toBe(
      "Remove {name} from the group",
    );
    expect(interpolate("{a} and {b}", { a: "x" })).toBe("x and {b}");
  });

  it("ignores params the template does not use", () => {
    expect(interpolate("Hello {name}", { name: "Son", count: 9 })).toBe(
      "Hello Son",
    );
  });

  it("is single-pass: an inserted value containing a placeholder is not expanded again", () => {
    // A bot literally named "{count}" must stay literal even when a real
    // `count` param is present.
    expect(
      interpolate("{name} has {count} messages", {
        name: "{count}",
        count: 5,
      }),
    ).toBe("{count} has 5 messages");
  });

  it("returns the template untouched when no params are given", () => {
    const template = "Set {name} as chief";
    expect(interpolate(template)).toBe(template);
    expect(interpolate(template, undefined)).toBe(template);
  });

  it("leaves a template with no placeholders unchanged even with params (missing-key fallback path)", () => {
    // When a key is missing, t() falls back to the key itself and runs it
    // through interpolate; a normal dotted key has no placeholders, so the
    // fallback string reaches the UI exactly as before this change.
    expect(interpolate("group.noSuchKey", { name: "x", count: 1 })).toBe(
      "group.noSuchKey",
    );
    expect(interpolate("", { name: "x" })).toBe("");
  });

  it("does not treat brace text outside [A-Za-z0-9_]+ as a placeholder", () => {
    expect(interpolate("{} {na-me} { name }", { name: "x", na: "y" })).toBe(
      "{} {na-me} { name }",
    );
  });
});

describe("t() signature compatibility", () => {
  it("is callable with just a key, or with a key and params", () => {
    // Assignability to the legacy signature is pinned at compile time by
    // `tAssignableToLegacy` above; here we pin the call shapes.
    expectTypeOf<TFn>().toBeCallableWith("settings.title");
    expectTypeOf<TFn>().toBeCallableWith("group.memberCount", { count: 2 });
  });
});
