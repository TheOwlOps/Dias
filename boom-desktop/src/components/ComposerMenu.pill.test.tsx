/** @vitest-environment jsdom */
/**
 * HeaderModelPill dropdown (census W7) — account rows + footer.
 *
 * Pins: each provider group header is an account row (logo + name +
 * the truthful stored-credential 'Connected' state when has_key);
 * the "Manage AI accounts" footer renders only when a handler is
 * wired and calls it on click. Boom's providers state carries no
 * account email, so no identity text is ever rendered.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const getProvidersState = vi.fn();
const setProviderModel = vi.fn();

vi.mock("../lib/api", async (importOriginal) => {
  const original = await importOriginal<typeof import("../lib/api")>();
  return {
    ...original,
    getProvidersState: (...args: unknown[]) => getProvidersState(...args),
    setProviderModel: (...args: unknown[]) => setProviderModel(...args),
  };
});

import { HeaderModelPill } from "./ComposerMenu";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.clearAllMocks();
  vi.useFakeTimers();
  getProvidersState.mockResolvedValue({
    active: "anthropic",
    providers: [
      { id: "anthropic", name: "Anthropic", models: ["claude-x"], has_key: true, saved_model: "claude-x" },
      { id: "ollama", name: "Ollama", models: ["llama-y"], has_key: false, saved_model: null },
    ],
  });
  setProviderModel.mockResolvedValue(true);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.useRealTimers();
});

async function renderAndOpen(onManageAccounts?: () => void) {
  await act(async () => {
    root.render(<HeaderModelPill onManageAccounts={onManageAccounts} />);
  });
  await act(async () => {});
  const pill = container.querySelector("[data-model-pill]");
  expect(pill).toBeTruthy();
  await act(async () => {
    pill!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("HeaderModelPill dropdown (W7)", () => {
  it("provider groups render as account rows with the Connected state", async () => {
    await renderAndOpen(() => {});
    const menu = container.querySelector("[data-model-pill-menu]");
    expect(menu).toBeTruthy();
    const text = menu!.textContent ?? "";
    expect(text).toContain("Anthropic");
    expect(text).toContain("providers.connected");
    expect(text).toContain("Ollama");
    // The footer is present and wired.
    expect(text).toContain("providers.manageAccounts");
  });

  it("footer click calls the manage-accounts handler", async () => {
    const onManageAccounts = vi.fn();
    await renderAndOpen(onManageAccounts);
    const footer = [...container.querySelectorAll("button")].find(
      (b) => b.textContent?.includes("providers.manageAccounts"),
    );
    expect(footer).toBeTruthy();
    await act(async () => {
      footer!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(onManageAccounts).toHaveBeenCalledTimes(1);
  });

  it("no footer when no handler is wired (group header without settings access)", async () => {
    await renderAndOpen(undefined);
    expect(container.textContent).not.toContain("providers.manageAccounts");
  });
});
