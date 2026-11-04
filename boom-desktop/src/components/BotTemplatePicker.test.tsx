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
  // The template fetch resolves over several microtask turns; flush
  // until the rows land (the first, cold mount needs the most).
  for (let i = 0; i < 10; i++) {
    await act(async () => {});
    if (!container.textContent?.includes("common.loading")) break;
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
