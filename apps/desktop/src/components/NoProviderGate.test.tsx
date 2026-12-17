/** @vitest-environment jsdom */
/**
 * W1 no-provider gate: the card is ONE surface (title + collapsed
 * Details + primary action + dismiss), and the banner is a separate
 * slim strip. The pair replaces the stacked duplicate cards.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import en from "../../public/locales/en.json";
import { LanguageProvider } from "../lib/language";
import { NoProviderBanner, NoProviderCard } from "./NoProviderGate";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let host: HTMLDivElement;
let root: Root | null = null;

async function flush(times = 8) {
  for (let i = 0; i < times; i++) {
    await act(async () => {
      await new Promise((r) => setTimeout(r, 10));
    });
  }
}

async function mount(node: React.ReactNode) {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  await act(async () => {
    root?.render(<LanguageProvider>{node}</LanguageProvider>);
  });
  await flush();
}

beforeEach(() => {
  localStorage.setItem("dias.locale", "en");
  vi.stubGlobal(
    "fetch",
    vi.fn(async (input: unknown) => {
      const url = String(input);
      if (url.includes("/locales/")) {
        return new Response(JSON.stringify(en), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      return new Response("{}", { status: 404 });
    }),
  );
});

afterEach(async () => {
  await act(async () => {
    root?.unmount();
  });
  root = null;
  host.remove();
  vi.unstubAllGlobals();
});

describe("NoProviderCard", () => {
  it("renders title, a collapsed Details disclosure and the primary action — once", async () => {
    const onOpenSettings = vi.fn();
    await mount(<NoProviderCard onOpenSettings={onOpenSettings} onDismiss={() => {}} />);
    expect(host.textContent).toContain(en.chat.noProvider);
    const details = host.querySelector("details.gc-provider-details");
    expect(details).not.toBeNull();
    expect(details?.hasAttribute("open")).toBe(false);
    expect(details?.querySelector("summary")?.textContent).toBe(en.chat.details);
    expect(details?.textContent).toContain(en.chat.noProviderDesc);
    // Exactly one primary action button.
    const buttons = [...host.querySelectorAll("button")].filter(
      (b) => b.textContent === en.chat.openSettings,
    );
    expect(buttons).toHaveLength(1);
    await act(async () => {
      buttons[0].click();
    });
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
  });

  it("dismiss fires onDismiss", async () => {
    const onDismiss = vi.fn();
    await mount(<NoProviderCard onOpenSettings={() => {}} onDismiss={onDismiss} />);
    const dismiss = host.querySelector<HTMLButtonElement>(
      `button[aria-label="${en.chat.dismissNotification}"]`,
    );
    expect(dismiss).not.toBeNull();
    await act(async () => {
      dismiss?.click();
    });
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("omits the action when no settings opener is provided", async () => {
    await mount(<NoProviderCard onDismiss={() => {}} />);
    expect(host.textContent).not.toContain(en.chat.openSettings);
  });
});

describe("NoProviderBanner", () => {
  it("is a slim strip with the short text and a settings shortcut", async () => {
    const onOpenSettings = vi.fn();
    await mount(<NoProviderBanner onOpenSettings={onOpenSettings} />);
    const banner = host.querySelector(".gc-provider-banner");
    expect(banner).not.toBeNull();
    expect(banner?.textContent).toContain(en.chat.noProviderBanner);
    // The banner never repeats the long card copy.
    expect(banner?.textContent).not.toContain(en.chat.noProviderDesc);
    const btn = [...host.querySelectorAll("button")].find(
      (b) => b.textContent === en.chat.openSettings,
    );
    await act(async () => {
      btn?.click();
    });
    expect(onOpenSettings).toHaveBeenCalledTimes(1);
  });
});
