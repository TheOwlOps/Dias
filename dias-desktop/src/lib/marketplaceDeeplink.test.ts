import { describe, expect, it } from "vitest";
import {
  marketplaceShareLink,
  parseMarketplaceDeeplink,
  parseMarketplaceHash,
} from "./marketplaceDeeplink";

describe("marketplaceShareLink", () => {
  it("builds a dias://marketplace link with the key as one segment", () => {
    expect(marketplaceShareLink("scout")).toBe("dias://marketplace/scout");
  });

  it("percent-encodes keys that are not path-safe (community gh- keys)", () => {
    expect(marketplaceShareLink("gh-ryanowlops/scout")).toBe(
      "dias://marketplace/gh-ryanowlops%2Fscout",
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
    expect(parseMarketplaceDeeplink("dias://marketplace/scout")).toEqual({ key: "scout" });
  });

  it("decodes a percent-encoded key", () => {
    expect(parseMarketplaceDeeplink("dias://marketplace/gh-ryanowlops%2Fscout")).toEqual({
      key: "gh-ryanowlops/scout",
    });
  });

  it("accepts one trailing slash", () => {
    expect(parseMarketplaceDeeplink("dias://marketplace/scout/")).toEqual({ key: "scout" });
  });

  it("rejects the wrong scheme", () => {
    expect(parseMarketplaceDeeplink("https://marketplace/scout")).toBeNull();
    expect(parseMarketplaceDeeplink("cursor://marketplace/scout")).toBeNull();
  });

  it("rejects the wrong host", () => {
    expect(parseMarketplaceDeeplink("dias://mcp/install")).toBeNull();
    expect(parseMarketplaceDeeplink("dias://settings/scout")).toBeNull();
  });

  it("rejects missing, empty, and multi-segment paths", () => {
    expect(parseMarketplaceDeeplink("dias://marketplace")).toBeNull();
    expect(parseMarketplaceDeeplink("dias://marketplace/")).toBeNull();
    expect(parseMarketplaceDeeplink("dias://marketplace/a/b")).toBeNull();
    expect(parseMarketplaceDeeplink("dias://marketplace/a/b/")).toBeNull();
    expect(parseMarketplaceDeeplink("dias://marketplace//")).toBeNull();
  });

  it("rejects malformed percent-encoding and non-URL input", () => {
    expect(parseMarketplaceDeeplink("dias://marketplace/%E0%A4%A")).toBeNull();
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
    expect(parseMarketplaceHash("dias://marketplace/scout")).toBeNull();
  });
});
