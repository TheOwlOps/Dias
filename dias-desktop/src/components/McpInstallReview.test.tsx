/** @vitest-environment jsdom */
/**
 * SSR tests for McpInstallReview (Phase 1), following the
 * CodeBlock.test.tsx pattern: renderToStaticMarkup + HTML assertions.
 * The pins that matter are security properties: the FULL command line
 * must be present in the DOM untruncated, secret values must be masked,
 * and a blocked entry must render its reason with Install disabled.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { McpInstallReview } from "./McpInstallReview";
import type { McpServerConfig } from "../lib/types";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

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

/**
 * Interactive tests for the CVE preflight block (plugin-install
 * wave): the card preflights on open, a blocked or unchecked verdict
 * disables Install, a clean verdict leaves it enabled and Install
 * goes through the oneclick route with the picked bot.
 */
describe("McpInstallReview CVE preflight (interactive)", () => {
  let container: HTMLDivElement;
  let root: Root;
  let preflightBody: unknown;
  let oneclickBodies: unknown[];
  let onDone: ReturnType<typeof vi.fn>;

  const jsonRes = (body: unknown, status = 200) => ({
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  });

  beforeEach(() => {
    oneclickBodies = [];
    onDone = vi.fn();
    preflightBody = {
      ok: true,
      blocked: false,
      warnings: [],
      cve: { status: "clean" },
    };
    vi.stubGlobal(
      "fetch",
      vi.fn(async (input: unknown, init?: { method?: string; body?: string }) => {
        const url = String(input);
        if (url.includes("/api/mcp/install/preflight")) return jsonRes(preflightBody);
        if (url.includes("/api/mcp/install/oneclick")) {
          oneclickBodies.push(init?.body ? JSON.parse(init.body) : undefined);
          return jsonRes({ ok: true, warnings: [], enabled_for_bot: "bot-1" });
        }
        if (url.endsWith("/api/bots")) {
          return jsonRes({ bots: [{ id: "bot-1", name: "Bot One" }], count: 1 });
        }
        return jsonRes({}, 404);
      }),
    );
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
  });

  afterEach(async () => {
    await act(async () => {
      root.unmount();
    });
    container.remove();
    vi.unstubAllGlobals();
  });

  async function mountAndSettle(config: McpServerConfig = {
    command: "npx",
    args: ["-y", "lodash@4.17.20"],
    env: {},
    disabled: false,
  }) {
    await act(async () => {
      root.render(
        <McpInstallReview
          name="lodash-server"
          config={config}
          onCancel={() => {}}
          onDone={onDone}
        />,
      );
    });
    // Preflight is debounced (350ms) — flush real timers until the
    // checking placeholder is replaced by a verdict.
    for (let i = 0; i < 80; i++) {
      await act(async () => {
        await new Promise((r) => setTimeout(r, 25));
      });
      if (!(container.textContent ?? "").includes("mcp.review.cveChecking")) break;
    }
  }

  function installButton(): HTMLButtonElement {
    const btn = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === "mcp.review.install",
    );
    if (!btn) throw new Error("install button not found");
    return btn;
  }

  it("clean verdict: CVE-clean line shows and Install stays enabled", async () => {
    await mountAndSettle();
    expect(container.textContent).toContain("mcp.review.cveClean");
    expect(installButton().disabled).toBe(false);
  });

  it("blocked verdict: Install disabled, finding and patched-release suggestion shown", async () => {
    preflightBody = {
      ok: true,
      blocked: false,
      warnings: [],
      cve: {
        status: "blocked",
        findings: [
          { id: "CVE-2021-23337", summary: "Command injection", band: "high", fixed_version: "4.17.21" },
        ],
      },
    };
    await mountAndSettle();
    expect(container.textContent).toContain("mcp.review.cveBlocked");
    expect(container.textContent).toContain("CVE-2021-23337");
    expect(installButton().disabled).toBe(true);
    // The patched-release suggestion is a button (its label carries
    // the spec as a t() param, invisible under the fallback t) —
    // clicking it swaps the pinned version in the args editor.
    const fixBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent === "mcp.review.cveFixed",
    );
    if (!fixBtn) throw new Error("patched-release button not found");
    await act(async () => {
      fixBtn.click();
    });
    const textarea = container.querySelector<HTMLTextAreaElement>("textarea");
    expect(textarea?.value).toContain("lodash@4.17.21");
  });

  it("unchecked verdict: Install disabled with the manual-install note", async () => {
    preflightBody = {
      ok: true,
      blocked: false,
      warnings: [],
      cve: { status: "unchecked", reason: "OSV unreachable" },
    };
    await mountAndSettle();
    expect(container.textContent).toContain("mcp.review.cveUnchecked");
    expect(installButton().disabled).toBe(true);
  });

  it("warnings verdict: findings listed (id + band) and Install enabled", async () => {
    preflightBody = {
      ok: true,
      blocked: false,
      warnings: [],
      cve: {
        status: "warnings",
        findings: [{ id: "CVE-2020-0001", summary: "Minor", band: "low" }],
      },
    };
    await mountAndSettle();
    expect(container.textContent).toContain("CVE-2020-0001");
    expect(container.textContent).toContain("low");
    expect(installButton().disabled).toBe(false);
  });

  it("not_applicable verdict: reason shown and Install enabled", async () => {
    preflightBody = {
      ok: true,
      blocked: false,
      warnings: [],
      cve: { status: "not_applicable", reason: "remote server — no package" },
    };
    await mountAndSettle({
      command: "",
      args: [],
      env: {},
      disabled: false,
      transport: "http",
      url: "https://example.com/mcp",
    });
    // The reason rides as a t() param, so under the fallback t only
    // the key itself is assertable here (the real locale renders
    // "CVE check does not apply: remote server — no package").
    expect(container.textContent).toContain("mcp.review.cveNotApplicable");
    expect(installButton().disabled).toBe(false);
  });

  it("Install calls the oneclick route with the picked bot", async () => {
    await mountAndSettle();
    const select = container.querySelector<HTMLSelectElement>("select");
    expect(select?.value).toBe("bot-1");
    await act(async () => {
      installButton().click();
    });
    for (let i = 0; i < 20 && oneclickBodies.length === 0; i++) {
      await act(async () => {
        await new Promise((r) => setTimeout(r, 10));
      });
    }
    expect(oneclickBodies.length).toBe(1);
    expect(oneclickBodies[0]).toMatchObject({ name: "lodash-server", bot_id: "bot-1" });
    expect(onDone).toHaveBeenCalledWith("lodash-server", []);
  });
});
