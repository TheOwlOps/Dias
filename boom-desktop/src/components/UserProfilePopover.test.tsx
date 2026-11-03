/** @vitest-environment jsdom */
/**
 * UserProfilePopover auto-location actions:
 *
 * 1. The stored auto record's line must never render a "±0 m"
 *    fragment — an OS accuracy of 0 (or sub-0.5, which rounds to 0)
 *    means "unknown", so the honesty label takes over instead.
 * 2. The "Clear auto-detected location" text action appears only
 *    while a record exists; clicking it calls DELETE via the api
 *    client and the auto line + the action itself disappear.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const RECORD = {
  label: "Phường Bến Nghé, Quận 1",
  lat: 10.7731,
  lon: 106.704,
  source: "auto-os",
  accuracy_m: 0.4,
  accuracy_label: "operating-system location",
  detected_at: 1762000000,
};

vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return {
    ...actual,
    getUserLocation: vi.fn(async () => null),
    setUserLocation: vi.fn(async () => null),
    refreshAutoLocation: vi.fn(async () => ({ enabled: true, auto: RECORD })),
    setAutoLocationEnabled: vi.fn(async () => ({ enabled: true, auto: RECORD })),
    clearAutoLocation: vi.fn(async () => ({ enabled: true, auto: null })),
  };
});

vi.mock("../lib/language", () => {
  const dict: Record<string, string> = {
    "profile.title": "Your location",
    "profile.autoDetected": "Auto-detected",
    "profile.sourceOs": "Device (OS)",
    "profile.sourceBrowser": "Browser",
    "profile.sourceIp": "Network (IP)",
    "profile.autoClear": "Clear auto-detected location",
  };
  return { useLanguage: () => ({ t: (k: string) => dict[k] ?? k }) };
});

import * as api from "../lib/api";
import UserProfilePopover from "./UserProfilePopover";

let container: HTMLDivElement;
let root: Root;

async function flush() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0));
  });
}

beforeEach(() => {
  vi.clearAllMocks();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

describe("UserProfilePopover auto location", () => {
  it("hides ±0 m for unknown accuracy and clears the record on demand", async () => {
    await act(async () => {
      root.render(<UserProfilePopover />);
    });
    const opener = container.querySelector<HTMLButtonElement>(
      'button[aria-label="Your location"]',
    );
    expect(opener).not.toBeNull();
    await act(async () => {
      opener!.click();
    });
    await flush();

    // The auto line renders with the label text — and no "±0 m".
    expect(container.textContent).toContain("Phường Bến Nghé, Quận 1");
    expect(container.textContent).toContain("operating-system location");
    expect(container.textContent).not.toContain("±0");

    // The clear action exists while a record exists.
    const clearBtn = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Clear auto-detected location",
    );
    expect(clearBtn).toBeDefined();

    await act(async () => {
      clearBtn!.click();
    });
    await flush();

    expect(api.clearAutoLocation).toHaveBeenCalledTimes(1);
    // Line and action both disappear once the record is gone.
    expect(container.textContent).not.toContain("Phường Bến Nghé, Quận 1");
    const clearBtnAfter = [...container.querySelectorAll("button")].find(
      (b) => b.textContent === "Clear auto-detected location",
    );
    expect(clearBtnAfter).toBeUndefined();
  });
});
