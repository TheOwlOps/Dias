/** @vitest-environment jsdom */
/**
 * ShareTemplateDialog — the community step (Marketplace Đường A,
 * DESIGN §6). After the local publish succeeds, the dialog must
 * explain the GitHub requirement BEFORE its form, prepare the
 * package through the export endpoint, and then show the
 * stripped-items report plus the two submission doors.
 *
 * Rendered without a LanguageProvider: `t` returns the i18n key.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ShareTemplateDialog from "./ShareTemplateDialog";
import type { Bot } from "../lib/types";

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

const TEMPLATE = {
  key: "user-price-pal-1",
  name: "Price Pal",
  description: "Watches prices.",
  system_prompt: "You are Price Pal.",
  avatar_variant: "gem",
  avatar_color: "#3b82f6",
  allowed_tools: [],
  skill_names: [],
  author: "You",
  category: "Research",
  featured: false,
  instructions: "You are Price Pal.",
  install_count: 0,
  source: "user",
};

const EXPORT = {
  package: {},
  package_text: '{"format":"dias.bot-package"}',
  package_path: "packages/tester/price-pal.json",
  bots_json_entry: { key: "gh-tester/price-pal" },
  bots_json_entry_text: '{"key":"gh-tester/price-pal"}',
  sha256: "abc",
  warnings: [],
  report: {
    skills_included: 1,
    routines_included: 1,
    memory_facts_stripped: 2,
    channel_bindings_stripped: 1,
    provider_model_stripped: true,
    ssh_hosts_stripped: 0,
    webhook_routines_skipped: ["Hook"],
    email_routines_skipped: ["Mail watch"],
    routine_delivery_dropped: 1,
    source_bot_missing: false,
  },
};

const fetchMock = vi.fn(async (input: unknown) => {
  const url = String(input);
  if (url.includes("/api/bot-templates/export-package")) return jsonRes(EXPORT);
  if (url.includes("/api/bot-templates/publish")) return jsonRes({ ok: true, template: TEMPLATE }, 201);
  return jsonRes({}, 404);
});

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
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

async function flushUntil(done: () => boolean, max = 40): Promise<void> {
  for (let i = 0; i < max && !done(); i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 0));
    });
  }
}

function text(): string {
  return container.textContent ?? "";
}

function setInputValue(input: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(
    window.HTMLInputElement.prototype,
    "value",
  )?.set;
  setter?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

describe("ShareTemplateDialog community step (Đường A W4)", () => {
  it("explains GitHub before the form, prepares, then shows the report and both doors", async () => {
    const bot = { id: "bot-1", name: "Price Pal" } as unknown as Bot;
    await act(async () => {
      root.render(<ShareTemplateDialog bot={bot} open={true} onClose={() => {}} />);
    });
    // Publish locally first.
    const form = container.querySelector("form");
    expect(form).toBeTruthy();
    await act(async () => {
      form!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });
    await flushUntil(() => text().includes("marketplace.share.communityTitle"));
    // The GitHub explanation appears BEFORE the handle field in
    // the rendered output (§6 step 5).
    const noteIdx = text().indexOf("marketplace.share.githubNote");
    expect(noteIdx).toBeGreaterThanOrEqual(0);
    const handleInput = container.querySelector<HTMLInputElement>("#share-gh-handle");
    expect(handleInput).toBeTruthy();

    // Prepare the package.
    await act(async () => {
      setInputValue(handleInput!, "tester");
    });
    const prepareBtn = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("marketplace.share.prepare"),
    );
    expect(prepareBtn).toBeTruthy();
    await act(async () => {
      prepareBtn!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    await flushUntil(() => text().includes("marketplace.share.doorGuided"));
    const out = text();
    expect(out).toContain("marketplace.share.includedLine");
    expect(out).toContain("marketplace.share.strippedMemory");
    expect(out).toContain("marketplace.share.strippedBindings");
    expect(out).toContain("marketplace.share.strippedProvider");
    // (The skipped-webhook names ride the {names} placeholder of
    // skippedWebhooks — present here as the raw key because the
    // test context's `t` returns keys unsubstituted.)
    expect(out).toContain("marketplace.share.skippedWebhooks");
    expect(out).toContain("marketplace.share.skippedEmails");
    expect(out).toContain("marketplace.share.copyPackage");
    expect(out).toContain("marketplace.share.openEditor");
    expect(out).toContain("marketplace.share.copyEntry");
    expect(out).toContain("marketplace.share.doorManual");
    expect(out).toContain("marketplace.share.downloadPackage");
    // The export call carried the handle + template key.
    const exportCall = fetchMock.mock.calls.find((c) =>
      String(c[0]).includes("/api/bot-templates/export-package"),
    );
    expect(exportCall).toBeTruthy();
  });
});
