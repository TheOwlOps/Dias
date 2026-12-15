/**
 * Wave 6 display vocabulary: the tier -> word mapping is pinned
 * (a cold machine must never read "Ready", in any surface), the
 * waking predicate only fires on the real cold-open transition,
 * and the readable-URL formatter is a pure function with honest
 * pass-through for anything it cannot parse.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { formatReadableUrl, isWakingUp, tierLocaleKey } from "./browserDisplay";

describe("tierLocaleKey (Wave 6 Item 2)", () => {
  it("maps the three real tiers to the settled words", () => {
    expect(tierLocaleKey("hot")).toBe("browserView.tierHot");
    expect(tierLocaleKey("warm")).toBe("browserView.tierWarm");
    expect(tierLocaleKey("cold")).toBe("browserView.tierCold");
  });

  it("a cold machine NEVER maps to the Ready (hot) key", () => {
    expect(tierLocaleKey("cold")).not.toBe("browserView.tierHot");
    // Unknown / absent tiers fall back to the cold word too: no
    // surface may claim readiness the sidecar did not report.
    expect(tierLocaleKey("unknown")).toBe("browserView.tierCold");
    expect(tierLocaleKey(null)).toBe("browserView.tierCold");
    expect(tierLocaleKey(undefined)).toBe("browserView.tierCold");
    expect(tierLocaleKey("")).toBe("browserView.tierCold");
  });

  it("the English words are exactly Asleep / Idle / Ready", () => {
    const url = new URL("../../public/locales/en.json", import.meta.url);
    const en = JSON.parse(readFileSync(url, "utf-8")) as {
      browserView: Record<string, string>;
    };
    expect(en.browserView.tierCold).toBe("Asleep");
    expect(en.browserView.tierWarm).toBe("Idle");
    expect(en.browserView.tierHot).toBe("Ready");
    expect(en.browserView.waking).toBe("Waking up…");
  });
});

describe("isWakingUp (Wave 6 Item 2)", () => {
  it("is true only for a cold-open panel still waiting for its first frame", () => {
    expect(isWakingUp({ firstObservedTier: "cold", hasFrame: false })).toBe(true);
    expect(isWakingUp({ firstObservedTier: "cold", hasFrame: true })).toBe(false);
    expect(isWakingUp({ firstObservedTier: "hot", hasFrame: false })).toBe(false);
    expect(isWakingUp({ firstObservedTier: "warm", hasFrame: false })).toBe(false);
    expect(isWakingUp({ firstObservedTier: null, hasFrame: false })).toBe(false);
  });
});

describe("formatReadableUrl (Wave 6 Item 4)", () => {
  it("shows host + percent-decoded path, dropping scheme, query and fragment", () => {
    expect(
      formatReadableUrl(
        "https://www.example.com/some%20deep/path%2Fsegment/%E2%9C%93?q=hello%20world&x=1#frag",
      ),
    ).toBe("www.example.com/some deep/path/segment/✓");
  });

  it("keeps a non-default port and the verbatim host", () => {
    expect(formatReadableUrl("http://localhost:18097/api/status?x=1")).toBe(
      "localhost:18097/api/status",
    );
  });

  it("root URLs show the host only", () => {
    expect(formatReadableUrl("https://example.com/")).toBe("example.com");
    expect(formatReadableUrl("https://example.com")).toBe("example.com");
    expect(formatReadableUrl("https://example.com/?q=1")).toBe("example.com");
  });

  it("passes unparseable / non-host inputs through unchanged, never throwing", () => {
    expect(formatReadableUrl("about:blank")).toBe("about:blank");
    expect(formatReadableUrl("data:text/html,<b>hi</b>")).toBe(
      "data:text/html,<b>hi</b>",
    );
    expect(formatReadableUrl("not a url at all")).toBe("not a url at all");
    expect(formatReadableUrl("://broken")).toBe("://broken");
  });

  it("returns null when there is no URL", () => {
    expect(formatReadableUrl(undefined)).toBeNull();
    expect(formatReadableUrl(null)).toBeNull();
    expect(formatReadableUrl("")).toBeNull();
    expect(formatReadableUrl("   ")).toBeNull();
  });
});
