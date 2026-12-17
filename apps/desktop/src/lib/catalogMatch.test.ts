import { describe, expect, it } from "vitest";
import { domainCoversHost, domainsSuggest, hostFromLinkLikeQuery } from "./catalogMatch";

describe("hostFromLinkLikeQuery", () => {
  it("extracts the host from a full URL", () => {
    expect(hostFromLinkLikeQuery("https://app.example.com/pricing?x=1")).toBe("app.example.com");
    expect(hostFromLinkLikeQuery("http://example.com")).toBe("example.com");
  });

  it("strips a leading www.", () => {
    expect(hostFromLinkLikeQuery("https://www.example.com/page")).toBe("example.com");
  });

  it("accepts a bare host with or without a path", () => {
    expect(hostFromLinkLikeQuery("example.com")).toBe("example.com");
    expect(hostFromLinkLikeQuery("app.example.com/pricing")).toBe("app.example.com");
  });

  it("returns null for plain search words", () => {
    expect(hostFromLinkLikeQuery("price tracking")).toBeNull();
    expect(hostFromLinkLikeQuery("scout")).toBeNull();
    expect(hostFromLinkLikeQuery("")).toBeNull();
  });

  it("returns null for malformed URLs", () => {
    expect(hostFromLinkLikeQuery("https://")).toBeNull();
  });
});

describe("domainCoversHost", () => {
  it("matches the exact host", () => {
    expect(domainCoversHost("example.com", "example.com")).toBe(true);
  });

  it("matches subdomains in both directions", () => {
    expect(domainCoversHost("example.com", "app.example.com")).toBe(true);
    expect(domainCoversHost("app.example.com", "example.com")).toBe(true);
  });

  it("does not match lookalike hosts", () => {
    expect(domainCoversHost("example.com", "notexample.com")).toBe(false);
    expect(domainCoversHost("example.com", "example.com.evil.io")).toBe(false);
    expect(domainCoversHost("example.com", "other.org")).toBe(false);
  });
});

describe("domainsSuggest", () => {
  it("is false without a host or domains", () => {
    expect(domainsSuggest(["example.com"], null)).toBe(false);
    expect(domainsSuggest(undefined, "example.com")).toBe(false);
    expect(domainsSuggest([], "example.com")).toBe(false);
  });

  it("is true when any declared domain covers the host", () => {
    expect(domainsSuggest(["other.org", "example.com"], "app.example.com")).toBe(true);
  });
});
