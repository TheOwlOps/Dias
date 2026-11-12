import { describe, expect, it } from "vitest";
import { parseMcpInstallDeeplink } from "./mcpDeeplink";

function b64url(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = "";
  bytes.forEach((b) => {
    binary += String.fromCharCode(b);
  });
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

describe("parseMcpInstallDeeplink", () => {
  it("parses a valid link with a single-config payload", () => {
    const payload = JSON.stringify({ command: "npx", args: ["-y", "srv"], env: {} });
    const link = `boom://mcp/install?name=demo&config=${b64url(payload)}`;
    expect(parseMcpInstallDeeplink(link)).toEqual({ name: "demo", rawPayload: payload });
  });

  it("parses a valid link with an {mcpServers:{…}} payload and no name", () => {
    const payload = JSON.stringify({ mcpServers: { demo: { command: "uvx", args: ["demo"] } } });
    const link = `boom://mcp/install?config=${b64url(payload)}`;
    expect(parseMcpInstallDeeplink(link)).toEqual({ rawPayload: payload });
  });

  it("rejects the wrong scheme", () => {
    const payload = b64url(JSON.stringify({ command: "npx" }));
    expect(parseMcpInstallDeeplink(`https://mcp/install?config=${payload}`)).toBeNull();
    expect(parseMcpInstallDeeplink(`cursor://mcp/install?config=${payload}`)).toBeNull();
  });

  it("rejects the wrong path", () => {
    const payload = b64url(JSON.stringify({ command: "npx" }));
    expect(parseMcpInstallDeeplink(`boom://mcp/uninstall?config=${payload}`)).toBeNull();
    expect(parseMcpInstallDeeplink(`boom://settings/install?config=${payload}`)).toBeNull();
  });

  it("rejects a garbage payload", () => {
    expect(parseMcpInstallDeeplink("boom://mcp/install?config=!!!not-base64!!!")).toBeNull();
    expect(parseMcpInstallDeeplink(`boom://mcp/install?config=${b64url("not json at all")}`)).toBeNull();
    expect(parseMcpInstallDeeplink(`boom://mcp/install?config=${b64url("42")}`)).toBeNull();
  });

  it("accepts a trailing-slash install path like the backend importer does (C11)", () => {
    const payload = JSON.stringify({ command: "npx" });
    const link = `boom://mcp/install/?name=x&config=${b64url(payload)}`;
    expect(parseMcpInstallDeeplink(link)).toEqual({ name: "x", rawPayload: payload });
  });

  it("still rejects genuinely different paths, with or without a trailing slash (C11)", () => {
    const payload = b64url(JSON.stringify({ command: "npx" }));
    expect(parseMcpInstallDeeplink(`boom://mcp/install/extra?config=${payload}`)).toBeNull();
    expect(parseMcpInstallDeeplink(`boom://mcp/uninstall/?config=${payload}`)).toBeNull();
    expect(parseMcpInstallDeeplink(`boom://mcp/?config=${payload}`)).toBeNull();
  });

  it("rejects a link with no config param and non-URL input", () => {
    expect(parseMcpInstallDeeplink("boom://mcp/install?name=demo")).toBeNull();
    expect(parseMcpInstallDeeplink("boom://mcp/install")).toBeNull();
    expect(parseMcpInstallDeeplink("not a url")).toBeNull();
    expect(parseMcpInstallDeeplink('{"mcpServers":{}}')).toBeNull();
  });
});
