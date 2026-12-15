/** @vitest-environment jsdom */
/**
 * SetupWizard — the single welcome screen.
 *
 * Pins: one screen with exactly one primary CTA and no step rail;
 * "Connect an AI" completes setup AND stashes the providers handoff
 * App consumes on first mount; "Set up later" completes setup with
 * NO handoff (straight into the shell, no key needed).
 *
 * Rendered without a LanguageProvider, so labels are i18n keys.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { SetupWizard } from "./SetupWizard";
import { OPEN_SETTINGS_SECTION_KEY, SETUP_COMPLETE_KEY } from "../hooks/useSetupWizard";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

function buttonByKey(key: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent === key,
  );
  if (!btn) throw new Error(`button ${key} not found`);
  return btn as HTMLButtonElement;
}

beforeEach(() => {
  window.localStorage.clear();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("SetupWizard (one welcome screen)", () => {
  it("renders one screen: primary CTA + other ways + set up later, no step rail", async () => {
    const onComplete = vi.fn();
    await act(async () => {
      root.render(<SetupWizard onComplete={onComplete} />);
    });
    const text = container.textContent ?? "";
    expect(text).toContain("setup.title");
    expect(text).toContain("setup.highlights.bots");
    expect(text).toContain("setup.highlights.groups");
    expect(text).toContain("setup.highlights.routines");
    expect(text).toContain("setup.connectAi");
    expect(text).toContain("setup.otherWays");
    expect(text).toContain("setup.setUpLater");
    // The 2-step wizard's furniture is gone.
    expect(text).not.toContain("setup.step");
    expect(text).not.toContain("setup.getStarted");
    expect(text).not.toContain("setup.doneTitle");
  });

  it("'Connect an AI' completes setup and stashes the providers handoff", async () => {
    const onComplete = vi.fn();
    await act(async () => {
      root.render(<SetupWizard onComplete={onComplete} />);
    });
    await act(async () => {
      buttonByKey("setup.connectAi").dispatchEvent(
        new MouseEvent("click", { bubbles: true }),
      );
    });
    expect(window.localStorage.getItem(SETUP_COMPLETE_KEY)).toBe("true");
    expect(window.localStorage.getItem(OPEN_SETTINGS_SECTION_KEY)).toBe("providers");
    expect(onComplete).toHaveBeenCalledTimes(1);
  });

  it("'Set up later' completes setup with no handoff", async () => {
    const onComplete = vi.fn();
    await act(async () => {
      root.render(<SetupWizard onComplete={onComplete} />);
    });
    await act(async () => {
      buttonByKey("setup.setUpLater").dispatchEvent(
        new MouseEvent("click", { bubbles: true }),
      );
    });
    expect(window.localStorage.getItem(SETUP_COMPLETE_KEY)).toBe("true");
    expect(window.localStorage.getItem(OPEN_SETTINGS_SECTION_KEY)).toBeNull();
    expect(onComplete).toHaveBeenCalledTimes(1);
  });
});
