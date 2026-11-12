/**
 * Unit tests for the BBP P7 capability helpers (lib/capabilities.ts).
 * Matrix pinned here: fixed-set reactions count as react-enabled,
 * reactions "none" disables react, degraded still counts as enabled
 * (it works via conversion), unsupported disables, and a missing
 * capabilities row makes affordanceStates return null.
 */
import { describe, expect, it } from "vitest";
import type { ChannelCapabilities } from "./types";
import {
  affordanceStates,
  canBackfill,
  canEdit,
  canReact,
  canType,
  maxTextLen,
  segmentSupport,
} from "./capabilities";

function makeCaps(overrides: Partial<ChannelCapabilities> = {}): ChannelCapabilities {
  return {
    direct_messages: true,
    groups: true,
    threads: false,
    max_text_len: 4096,
    segments: {
      text: "native",
      mention: "native",
      reply: "native",
      image: "native",
      voice: "degraded",
      video: "unsupported",
      file: "native",
      sticker: "degraded",
      location: "unsupported",
      contact: "unsupported",
      link: "native",
      face: "unsupported",
      poke: "unsupported",
      forward: "native",
    },
    edit: "native",
    delete_for_everyone: "degraded",
    reactions: { fixed: ["👍", "❤"] },
    typing: true,
    presence: false,
    receipt_delivered: true,
    receipt_read: false,
    reply_window: null,
    media_max_bytes: null,
    history_backfill: "degraded",
    multi_account: false,
    pacing: null,
    ...overrides,
  };
}

describe("segmentSupport", () => {
  it("returns the segment's declared level", () => {
    const caps = makeCaps();
    expect(segmentSupport(caps, "image")).toBe("native");
    expect(segmentSupport(caps, "voice")).toBe("degraded");
    expect(segmentSupport(caps, "video")).toBe("unsupported");
  });

  it("returns unsupported when caps are missing", () => {
    expect(segmentSupport(null, "image")).toBe("unsupported");
    expect(segmentSupport(undefined, "image")).toBe("unsupported");
  });
});

describe("canReact / canType / canEdit / canBackfill / maxTextLen", () => {
  it("fixed-set reactions count as reactable", () => {
    expect(canReact(makeCaps())).toBe(true);
    expect(canReact(makeCaps({ reactions: "any" }))).toBe(true);
  });

  it("reactions none is not reactable", () => {
    expect(canReact(makeCaps({ reactions: "none" }))).toBe(false);
  });

  it("typing follows the bool", () => {
    expect(canType(makeCaps())).toBe(true);
    expect(canType(makeCaps({ typing: false }))).toBe(false);
  });

  it("edit: native and degraded are editable, unsupported is not", () => {
    expect(canEdit(makeCaps({ edit: "native" }))).toBe(true);
    expect(canEdit(makeCaps({ edit: "degraded" }))).toBe(true);
    expect(canEdit(makeCaps({ edit: "unsupported" }))).toBe(false);
  });

  it("backfill: native and degraded work, unsupported does not", () => {
    expect(canBackfill(makeCaps({ history_backfill: "native" }))).toBe(true);
    expect(canBackfill(makeCaps({ history_backfill: "degraded" }))).toBe(true);
    expect(canBackfill(makeCaps({ history_backfill: "unsupported" }))).toBe(false);
  });

  it("maxTextLen returns the cap or null", () => {
    expect(maxTextLen(makeCaps())).toBe(4096);
    expect(maxTextLen(makeCaps({ max_text_len: null }))).toBeNull();
  });

  it("missing caps: all booleans false, maxTextLen null", () => {
    expect(canReact(null)).toBe(false);
    expect(canType(null)).toBe(false);
    expect(canEdit(undefined)).toBe(false);
    expect(canBackfill(null)).toBe(false);
    expect(maxTextLen(undefined)).toBeNull();
  });
});

describe("affordanceStates", () => {
  it("returns null when caps are missing (caller renders nothing)", () => {
    expect(affordanceStates(null)).toBeNull();
    expect(affordanceStates(undefined)).toBeNull();
  });

  it("maps segment affordances: native enabled, degraded enabled, unsupported disabled", () => {
    const states = affordanceStates(makeCaps());
    expect(states).not.toBeNull();
    expect(states!.image).toEqual({ enabled: true, support: "native" });
    expect(states!.voice).toEqual({ enabled: true, support: "degraded" });
    expect(states!.video).toEqual({ enabled: false, support: "unsupported" });
    expect(states!.file).toEqual({ enabled: true, support: "native" });
    expect(states!.sticker).toEqual({ enabled: true, support: "degraded" });
  });

  it("react: fixed set and any are enabled/native, none is disabled/none", () => {
    expect(affordanceStates(makeCaps({ reactions: { fixed: ["👍"] } }))!.react)
      .toEqual({ enabled: true, support: "native" });
    expect(affordanceStates(makeCaps({ reactions: "any" }))!.react)
      .toEqual({ enabled: true, support: "native" });
    expect(affordanceStates(makeCaps({ reactions: "none" }))!.react)
      .toEqual({ enabled: false, support: "none" });
  });

  it("typing: true is enabled/native, false is disabled/none", () => {
    expect(affordanceStates(makeCaps({ typing: true }))!.typing)
      .toEqual({ enabled: true, support: "native" });
    expect(affordanceStates(makeCaps({ typing: false }))!.typing)
      .toEqual({ enabled: false, support: "none" });
  });

  it("edit and history follow their support levels", () => {
    const states = affordanceStates(makeCaps({ edit: "unsupported", history_backfill: "native" }))!;
    expect(states.edit).toEqual({ enabled: false, support: "unsupported" });
    expect(states.history).toEqual({ enabled: true, support: "native" });
    const degraded = affordanceStates(makeCaps({ edit: "degraded", history_backfill: "degraded" }))!;
    expect(degraded.edit).toEqual({ enabled: true, support: "degraded" });
    expect(degraded.history).toEqual({ enabled: true, support: "degraded" });
  });

  it("covers exactly the nine affordance keys", () => {
    expect(Object.keys(affordanceStates(makeCaps())!).sort()).toEqual(
      ["edit", "file", "history", "image", "react", "sticker", "typing", "video", "voice"],
    );
  });
});
