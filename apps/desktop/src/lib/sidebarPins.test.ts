import { describe, expect, it } from "vitest";
import {
  derivePinsAfterDrop,
  isPinned,
  partitionPinned,
  pinKeyForBot,
  togglePin,
} from "./sidebarPins";

const e = (key: string) => ({ key });

describe("sidebarPins", () => {
  it("builds bot keys and toggles pins", () => {
    expect(pinKeyForBot("b1")).toBe("bot:b1");
    expect(isPinned(["bot:b1"], "bot:b1")).toBe(true);
    expect(isPinned(["bot:b1"], "bot:b2")).toBe(false);
    expect(togglePin([], "bot:b1")).toEqual(["bot:b1"]);
    expect(togglePin(["bot:b1", "bot:b2"], "bot:b1")).toEqual(["bot:b2"]);
    // Pinning appends: the new pin lands at the end of the pin zone.
    expect(togglePin(["bot:b1"], "bot:b2")).toEqual(["bot:b1", "bot:b2"]);
  });

  it("partitions pinned entries first, in pin order", () => {
    const entries = [e("bot:a"), e("group:g"), e("bot:b"), e("bot:c")];
    expect(partitionPinned(entries, ["bot:c", "bot:a"]).map((x) => x.key)).toEqual([
      "bot:c",
      "bot:a",
      "group:g",
      "bot:b",
    ]);
  });

  it("ignores pins for entries that no longer exist", () => {
    const entries = [e("bot:a"), e("bot:b")];
    expect(partitionPinned(entries, ["bot:gone", "bot:b"]).map((x) => x.key)).toEqual([
      "bot:b",
      "bot:a",
    ]);
    expect(partitionPinned(entries, [])).toEqual(entries);
  });

  it("dragging an unpinned bot into the pin zone pins it", () => {
    // Pins: b1. Display before: [b1, b2, g, b3]. b3 dropped at index 0.
    const after = ["bot:b3", "bot:b1", "bot:b2", "group:g"];
    expect(derivePinsAfterDrop(after, ["bot:b1"], "bot:b3")).toEqual([
      "bot:b3",
      "bot:b1",
    ]);
  });

  it("dragging an unpinned bot below the pin zone changes nothing", () => {
    const after = ["bot:b1", "bot:b3", "bot:b2", "group:g"];
    expect(derivePinsAfterDrop(after, ["bot:b1"], "bot:b3")).toEqual(["bot:b1"]);
  });

  it("dragging a pinned bot out of the zone unpins it", () => {
    // Pins: b1, b2 (zone size 2). b1 dropped at index 2 (>= 2) → unpinned.
    const after = ["bot:b2", "bot:b3", "bot:b1", "group:g"];
    expect(derivePinsAfterDrop(after, ["bot:b1", "bot:b2"], "bot:b1")).toEqual([
      "bot:b2",
    ]);
  });

  it("dragging a pinned bot within the zone reorders pins", () => {
    const after = ["bot:b2", "bot:b1", "bot:b3"];
    expect(derivePinsAfterDrop(after, ["bot:b1", "bot:b2"], "bot:b2")).toEqual([
      "bot:b2",
      "bot:b1",
    ]);
  });

  it("dragging a group never changes pins, even into the zone", () => {
    const after = ["group:g", "bot:b1", "bot:b2"];
    expect(derivePinsAfterDrop(after, ["bot:b1"], "group:g")).toEqual(["bot:b1"]);
  });

  it("with no pins yet, dragging a bot to the very top pins it", () => {
    const after = ["bot:b2", "bot:b1"];
    expect(derivePinsAfterDrop(after, [], "bot:b2")).toEqual(["bot:b2"]);
    // …but landing anywhere below the top does not.
    const after2 = ["bot:b1", "bot:b2"];
    expect(derivePinsAfterDrop(after2, [], "bot:b2")).toEqual([]);
  });
});
