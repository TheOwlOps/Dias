/**
 * SSR tests for McpInstallReview (Phase 1), following the
 * CodeBlock.test.tsx pattern: renderToStaticMarkup + HTML assertions.
 * The pins that matter are security properties: the FULL command line
 * must be present in the DOM untruncated, secret values must be masked,
 * and a blocked entry must render its reason with Install disabled.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { McpInstallReview } from "./McpInstallReview";
import type { McpServerConfig } from "../lib/types";

const LONG_ARGS = [
  "-y",
  "@example/very-long-mcp-server-package-name",
  "--config",
  "/home/user/some/deeply/nested/path/that/must/not/be/clipped/config.json",
  "--endpoint",
  "https://tools.example.com/an/extremely/long/path/segment/with/many/parts",
];
const CONFIG: McpServerConfig = {
  command: "npx",
  args: LONG_ARGS,
  env: { SUPER_SECRET_TOKEN: "do-not-print-me" },
  disabled: false,
};
const FULL_COMMAND_LINE = ["npx", ...LONG_ARGS].join(" ");

function render(props: Partial<Parameters<typeof McpInstallReview>[0]> = {}): string {
  return renderToStaticMarkup(
    <McpInstallReview
      name="demo-server"
      config={CONFIG}
      onCancel={() => {}}
      onDone={() => {}}
      {...props}
    />,
  );
}

describe("McpInstallReview", () => {
  it("renders a Test connection button (live validation, installs nothing)", () => {
    const html = render();
    expect(html).toContain("mcp.review.testConnection");
  });

  it("shows the SSE transport label verbatim for legacy-SSE servers", () => {
    const html = render({
      config: { command: "", args: [], env: {}, disabled: false, transport: "sse", url: "https://example.com/sse" },
    });
    expect(html).toContain("https://example.com/sse");
    expect(html).toContain("sse");
  });

  it("renders the FULL command + args untruncated in the DOM", () => {
    const html = render();
    expect(html).toContain(FULL_COMMAND_LINE);
    // Wrapping mono block, never an ellipsis/clamp treatment.
    expect(html).toContain("whitespace-pre-wrap");
    expect(html).not.toContain("line-clamp");
    expect(html).not.toContain("text-ellipsis");
  });

  it("masks env values — key names shown, values never rendered", () => {
    const html = render();
    expect(html).toContain("SUPER_SECRET_TOKEN");
    expect(html).not.toContain("do-not-print-me");
    expect(html).toContain("mcp.review.valuesHidden");
  });

  it("lists required secrets by name + description with an input", () => {
    const html = render({
      requiredSecrets: [
        { name: "EXAMPLE_API_KEY", description: "Get one from example.com/keys", in: "env" },
      ],
    });
    expect(html).toContain("EXAMPLE_API_KEY");
    expect(html).toContain("Get one from example.com/keys");
    expect(html).toContain('type="password"');
  });

  it("shows the full URL for http servers", () => {
    const url = "https://mcp.example.com/a/very/long/sse/endpoint/path?token=abc";
    const html = render({
      config: { command: "", args: [], env: {}, disabled: false, transport: "http", url },
    });
    expect(html).toContain(url);
  });

  it("renders risk notes, warnings and the tool estimate", () => {
    const html = render({
      riskNotes: ["Runs arbitrary code from npm."],
      warnings: ["Package is not pinned to an exact version."],
      toolCountEstimate: 14,
    });
    expect(html).toContain("Runs arbitrary code from npm.");
    expect(html).toContain("Package is not pinned to an exact version.");
    // t() falls back to the key outside a LanguageProvider; the estimate
    // interpolation still substitutes the count param.
    expect(html).toContain("mcp.review.toolEstimate");
  });

  it("blocks install: reason shown and the Install button is disabled", () => {
    const html = render({ blockedReason: "Package is on the denylist." });
    expect(html).toContain("Package is on the denylist.");
    expect(html).toContain("disabled");
  });

  it("renders the args editor for stdio installs, prefilled one arg per line", () => {
    const html = render();
    // Label + hint keys render (t() falls back to the key in tests).
    expect(html).toContain("mcp.review.argsLabel");
    expect(html).toContain("mcp.review.argsHint");
    expect(html).toContain("<textarea");
    // Every template arg is present as its own line in the editor.
    for (const arg of LONG_ARGS) {
      expect(html).toContain(arg);
    }
  });

  it("does not render the args editor for http installs", () => {
    const html = render({
      config: { command: "", args: [], env: {}, disabled: false, transport: "http", url: "https://example.com/mcp" },
    });
    expect(html).not.toContain("mcp.review.argsLabel");
    expect(html).not.toContain("<textarea");
  });

  it("leaves Install enabled for a clean entry", () => {
    const html = render();
    // The only disabled attribute allowed is none at all in this render.
    expect(html).not.toContain("disabled=");
    expect(html).not.toContain("disabled ");
  });
});
