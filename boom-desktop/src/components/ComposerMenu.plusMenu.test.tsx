/** @vitest-environment jsdom */
/**
 * Composer "+" menu — attach + effort ONLY.
 *
 * Pins the single-home rule for model switching: the header
 * model pill is the one place a chat's model changes, so the
 * "+" menu must not render provider/model rows at all — only
 * the attach actions and the active provider's effort rows.
 * Effort switching still goes through lib/api setProviderEffort.
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const getProvidersState = vi.fn();
const setProviderEffort = vi.fn();
const setProviderModel = vi.fn();

vi.mock("../lib/api", async (importOriginal) => {
  const original = await importOriginal<typeof import("../lib/api")>();
  return {
    ...original,
    getProvidersState: (...args: unknown[]) => getProvidersState(...args),
    setProviderEffort: (...args: unknown[]) => setProviderEffort(...args),
    setProviderModel: (...args: unknown[]) => setProviderModel(...args),
  };
});

import { ComposerMenuWithPill } from "./ComposerMenu";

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
      {
        id: "anthropic",
        name: "Anthropic",
        models: ["claude-x", "claude-y"],
        has_key: true,
        saved_model: "claude-x",
        effort: "medium",
      },
    ],
  });
  setProviderEffort.mockResolvedValue(true);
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

async function renderAndOpen() {
  await act(async () => {
    root.render(<ComposerMenuWithPill />);
  });
  await act(async () => {});
  const plus = container.querySelector(
    'button[aria-label="composer.addAttachment"]',
  );
  expect(plus).toBeTruthy();
  await act(async () => {
    plus!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("Composer '+' menu (attach + effort only)", () => {
  it("renders attach and effort rows, and no model rows", async () => {
    await renderAndOpen();
    const text = container.textContent ?? "";
    expect(text).toContain("composer.addFile");
    expect(text).toContain("composer.addFolder");
    expect(text).toContain("composer.effortLevel");
    expect(text).toContain("composer.effortLow");
    expect(text).toContain("composer.effortHigh");
    // No model switching surface: no provider group, no model
    // names, no model section title.
    expect(text).not.toContain("claude-x");
    expect(text).not.toContain("claude-y");
    expect(text).not.toContain("providers.model");
    expect(setProviderModel).not.toHaveBeenCalled();
  });

  it("effort row click calls setProviderEffort for the active provider", async () => {
    await renderAndOpen();
    const high = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("composer.effortHigh"),
    );
    expect(high).toBeTruthy();
    await act(async () => {
      high!.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    expect(setProviderEffort).toHaveBeenCalledWith("anthropic", "high");
  });
});
