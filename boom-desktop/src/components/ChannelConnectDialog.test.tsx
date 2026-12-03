/** @vitest-environment jsdom */
/**
 * ChannelConnectDialog keyboard discipline.
 *
 * The dialog renders in two hosts: inside the Marketplace (whose
 * own Escape machinery dismisses nested overlays via their backdrop
 * handlers) and in the SIDEBAR via ChannelMonitor — where no such
 * machinery exists. App's global Escape handler only closes the
 * settings modal / mobile drawer, so on the sidebar surface Escape
 * did NOTHING: the token dialog could only be left by mouse.
 *
 * Pins: Escape closes the dialog through its normal close path on
 * any surface (capture-phase, so outer layers never see it), other
 * keys do not, and a closed dialog leaves no listener behind.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", () => ({
  connectChannel: vi.fn(async () => {}),
}));

vi.mock("../lib/language", () => ({
  useLanguage: () => ({
    locale: "en",
    setLocale: () => {},
    t: (key: string) => key,
  }),
}));

import ChannelConnectDialog from "./ChannelConnectDialog";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;
let onClose: ReturnType<typeof vi.fn>;
let onConnected: ReturnType<typeof vi.fn>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  onClose = vi.fn();
  onConnected = vi.fn();
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function mount(channelId: string | null) {
  await act(async () => {
    root.render(
      <ChannelConnectDialog
        channelId={channelId}
        channelName="Telegram"
        onClose={onClose}
        onConnected={onConnected}
      />,
    );
  });
}

function pressEscape() {
  act(() => {
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
  });
}

describe("ChannelConnectDialog Escape", () => {
  it("Escape closes the open dialog", async () => {
    await mount("telegram");
    expect(container.querySelector('[role="dialog"]')).not.toBeNull();
    pressEscape();
    // The fade-out path defers onClose by ~200ms (house closing
    // pattern, same as ConnectionsDialog).
    expect(onClose).not.toHaveBeenCalled();
    await act(async () => {
      await new Promise((r) => setTimeout(r, 280));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("a non-Escape key does not close the dialog", async () => {
    await mount("telegram");
    act(() => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "a" }));
    });
    expect(onClose).not.toHaveBeenCalled();
  });

  it("Escape does nothing while the dialog is closed", async () => {
    await mount(null);
    pressEscape();
    expect(onClose).not.toHaveBeenCalled();
  });

  it("backdrop click still closes the dialog (via the fade-out path)", async () => {
    await mount("telegram");
    const backdrop = container.querySelector('[role="dialog"]') as HTMLElement;
    act(() => {
      backdrop.dispatchEvent(new MouseEvent("click", { bubbles: true }));
    });
    // Deferred by the fade-out timer, then onClose fires exactly once.
    expect(onClose).not.toHaveBeenCalled();
    await act(async () => {
      await new Promise((r) => setTimeout(r, 280));
    });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
