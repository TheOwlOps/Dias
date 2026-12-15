/**
 * Status -> Rogue motion mapping pins: every Boom status plays a
 * motion from the cast's catalogue, work statuses draw from their
 * pools (first draw = the pool head), presence rests, blocked goes
 * dizzy, offline sleeps.
 */
import { describe, expect, it } from "vitest";
import { statusMotion, type BotAvatarStatus } from "./BotAvatar";
import { MOTIONS } from "./rogue/characters";

const ALL_STATUSES: BotAvatarStatus[] = [
  "online", "offline", "thinking", "idle", "speaking", "working",
  "waiting", "blocked", "happy", "listening", "streaming",
];

describe("statusMotion", () => {
  it("every status maps to a real Rogue motion", () => {
    const ids = new Set(MOTIONS.map((m) => m.id));
    for (const status of ALL_STATUSES) {
      expect(ids.has(statusMotion(status)), status).toBe(true);
    }
  });

  it("work statuses play their signature motion first", () => {
    expect(statusMotion("thinking")).toBe("think");
    expect(statusMotion("working")).toBe("march");
    expect(statusMotion("streaming")).toBe("bob");
    expect(statusMotion("speaking")).toBe("bob");
    expect(statusMotion("happy")).toBe("celebrate");
    expect(statusMotion("listening")).toBe("sway");
  });

  it("presence rests, waiting peeks, blocked dizzy, offline sleeps", () => {
    expect(statusMotion("idle")).toBe("idle");
    expect(statusMotion("online")).toBe("idle");
    expect(statusMotion("waiting")).toBe("peek");
    expect(statusMotion("blocked")).toBe("dizzy");
    expect(statusMotion("offline")).toBe("sleep");
  });
});
