import { describe, expect, it } from "vitest";
import {
  marketplaceShareLink,
  parseMarketplaceDeeplink,
  parseMarketplaceHash,
} from "./marketplaceDeeplink";

describe("marketplaceShareLink", () => {
  it("builds a boom://marketplace link with the key as one segment", () => {
    expect(marketplaceShareLink("scout")).toBe("boom://marketplace/scout");
  });

  it("percent-encodes keys that are not path-safe (community gh- keys)", () => {
    expect(marketplaceShareLink("gh-ryanowlops/scout")).toBe(
      "boom://marketplace/gh-ryanowlops%2Fscout",
    );
  });

  it("round-trips through parseMarketplaceDeeplink", () => {
    for (const key of ["scout", "gh-ryanowlops/scout", "a key with spaces", "üñïcode"]) {
      expect(parseMarketplaceDeeplink(marketplaceShareLink(key))).toEqual({ key });
    }
  });
});

describe("parseMarketplaceDeeplink", () => {
  it("parses a valid link", () => {
    expect(parseMarketplaceDeeplink("boom://marketplace/scout")).toEqual({ key: "scout" });
  });

  it("decodes a percent-encoded key", () => {
    expect(parseMarketplaceDeeplink("boom://marketplace/gh-ryanowlops%2Fscout")).toEqual({
      key: "gh-ryanowlops/scout",
    });
  });

  it("accepts one trailing slash", () => {
    expect(parseMarketplaceDeeplink("boom://marketplace/scout/")).toEqual({ key: "scout" });
  });

  it("rejects the wrong scheme", () => {
    expect(parseMarketplaceDeeplink("https://marketplace/scout")).toBeNull();
    expect(parseMarketplaceDeeplink("cursor://marketplace/scout")).toBeNull();
  });

  it("rejects the wrong host", () => {
    expect(parseMarketplaceDeeplink("boom://mcp/install")).toBeNull();
    expect(parseMarketplaceDeeplink("boom://settings/scout")).toBeNull();
  });

  it("rejects missing, empty, and multi-segment paths", () => {
    expect(parseMarketplaceDeeplink("boom://marketplace")).toBeNull();
    expect(parseMarketplaceDeeplink("boom://marketplace/")).toBeNull();
    expect(parseMarketplaceDeeplink("boom://marketplace/a/b")).toBeNull();
    expect(parseMarketplaceDeeplink("boom://marketplace/a/b/")).toBeNull();
    expect(parseMarketplaceDeeplink("boom://marketplace//")).toBeNull();
  });

  it("rejects malformed percent-encoding and non-URL input", () => {
    expect(parseMarketplaceDeeplink("boom://marketplace/%E0%A4%A")).toBeNull();
    expect(parseMarketplaceDeeplink("not a url")).toBeNull();
    expect(parseMarketplaceDeeplink("")).toBeNull();
    expect(parseMarketplaceDeeplink("{}")).toBeNull();
  });
});

describe("parseMarketplaceHash", () => {
  it("parses a marketplace hash route", () => {
    expect(parseMarketplaceHash("#/marketplace/scout")).toBe("scout");
  });

  it("decodes a percent-encoded key and tolerates one trailing slash", () => {
    expect(parseMarketplaceHash("#/marketplace/gh-ryanowlops%2Fscout")).toBe(
      "gh-ryanowlops/scout",
    );
    expect(parseMarketplaceHash("#/marketplace/scout/")).toBe("scout");
  });

  it("round-trips a share link's key through the hash form", () => {
    const key = "gh-ryanowlops/scout";
    expect(parseMarketplaceHash(`#/marketplace/${encodeURIComponent(key)}`)).toBe(key);
  });

  it("rejects other hashes and malformed input", () => {
    expect(parseMarketplaceHash("")).toBeNull();
    expect(parseMarketplaceHash("#")).toBeNull();
    expect(parseMarketplaceHash("#/settings")).toBeNull();
    expect(parseMarketplaceHash("#/marketplace")).toBeNull();
    expect(parseMarketplaceHash("#/marketplace/")).toBeNull();
    expect(parseMarketplaceHash("#/marketplace/a/b")).toBeNull();
    expect(parseMarketplaceHash("#/marketplace/%E0%A4%A")).toBeNull();
    expect(parseMarketplaceHash("marketplace/scout")).toBeNull();
    expect(parseMarketplaceHash("boom://marketplace/scout")).toBeNull();
  });
});
