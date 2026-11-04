/** @vitest-environment jsdom */
/**
 * BotTemplatePicker includes line (Wave 5 item 4): each row carries
 * the same composition as the Marketplace template cards — real
 * record counts only ("N skills · N tools"), each part omitted when
 * its count is zero, the whole line omitted when both are zero.
 * Rendered without a LanguageProvider: the context default `t`
 * returns the i18n key itself.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BotTemplatePicker } from "./BotTemplatePicker";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

interface MockRes {
  ok: boolean;
  status: number;
  json: () => Promise<unknown>;
}

function jsonRes(body: unknown, status = 200): MockRes {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  };
}

function template(overrides: Record<string, unknown>): Record<string, unknown> {
  return {
    key: "tpl",
    name: "Template Bot",
    description: "A template.",
    system_prompt: "You are a template.",
    avatar_variant: "bloub",
    avatar_color: "#888888",
    allowed_tools: [],
    skill_names: [],
    author: "Boom",
    category: "General",
    featured: false,
    instructions: "Do template things.",
    install_count: 4242,
    source: "builtin",
    ...overrides,
  };
}

let templatesFixture: Record<string, unknown>[] = [];

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/bot-templates")) return jsonRes({ templates: templatesFixture });
  return jsonRes({}, 404);
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  templatesFixture = [];
  fetchMock.mockClear();
  vi.stubGlobal("fetch", fetchMock);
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

async function mountPicker() {
  await act(async () => {
    root.render(<BotTemplatePicker onDone={() => {}} onCancel={() => {}} />);
  });
  // Wait-for until the template fetch settles and the rows land.
  // The fetch chain takes a variable amount of real time (a dynamic
  // Tauri import in getApiToken, then fetch → json → parse) — most
  // on the first, cold mount — so a fixed-count flush loop can
  // expire while the picker still shows `common.loading`. Poll the
  // real condition (loading text gone) until a deadline instead;
  // the sleep sits inside act() so the fetch's state update lands
  // wrapped. Expiry throws, failing the test.
  const deadline = Date.now() + 5000;
  while (container.textContent?.includes("common.loading")) {
    if (Date.now() > deadline) {
      throw new Error(
        "BotTemplatePicker still shows common.loading after 5000ms",
      );
    }
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 20));
    });
  }
}

describe("BotTemplatePicker includes line (Wave 5 item 4)", () => {
  it("renders both counts joined by ' · ' from the record", async () => {
    templatesFixture = [
      template({
        key: "both",
        name: "Both Counts",
        skill_names: ["a", "b"],
        allowed_tools: ["t1", "t2", "t3"],
      }),
    ];
    await mountPicker();
    expect(container.textContent).toContain("2 templates.skills · 3 templates.tools");
    expect(container.textContent).not.toContain("4242");
  });

  it("extends the old skills-only line: tools-only templates now show their tools", async () => {
    templatesFixture = [
      template({ key: "tools-only", name: "Tools Only", allowed_tools: ["t1"] }),
    ];
    await mountPicker();
    expect(container.textContent).toContain("1 templates.tools");
    expect(container.textContent).not.toContain("templates.skills");
  });

  it("renders no includes line when both counts are zero", async () => {
    templatesFixture = [template({ key: "bare", name: "Bare Template" })];
    await mountPicker();
    expect(container.textContent).toContain("Bare Template");
    expect(container.textContent).not.toContain("templates.skills");
    expect(container.textContent).not.toContain("templates.tools");
  });
});
