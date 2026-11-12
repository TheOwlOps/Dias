/** @vitest-environment jsdom */
/**
 * Interactive tests for CommandPalette layering + freshness (C6, C10),
 * mounted in jsdom following the OAuthConnect.test.tsx pattern.
 *
 * C6: while the palette is open it is the topmost layer — an Escape it
 * consumes (clear-query stage, page-back stage, close stage) must NOT
 * also reach window keydown listeners underneath it (SettingsModal,
 * Marketplace and App all close on window Escape). Before the fix the
 * palette's input handler only preventDefault()ed, so one Esc in the
 * palette closed the modal behind it too.
 *
 * C10: the palette must notify its host every time it opens, so the
 * host can refresh the data the palette searches (App's Chats section
 * sessions were a mount-time snapshot before the fix).
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import CommandPalette, { OPEN_COMMAND_PALETTE_EVENT } from "./CommandPalette";
import type { CommandDef } from "../lib/commands";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

// cmdk measures its list with ResizeObserver and scrolls the selected
// item into view; jsdom implements neither.
class ResizeObserverStub {
  observe() {}
  unobserve() {}
  disconnect() {}
}
vi.stubGlobal("ResizeObserver", ResizeObserverStub);
Element.prototype.scrollIntoView = () => {};

const COMMANDS: CommandDef[] = [
  {
    id: "open-marketplace",
    section: "actions",
    title: "Open marketplace",
    aliases: ["marketplace"],
    run: () => {},
  },
  {
    id: "new-chat",
    section: "actions",
    title: "New chat",
    run: () => {},
  },
];

let container: HTMLDivElement;
let root: Root;
/** Simulates SettingsModal/Marketplace/App: closes on window Escape. */
let underlayEsc: ReturnType<typeof vi.fn>;
let onOpen: ReturnType<typeof vi.fn>;

beforeEach(() => {
  underlayEsc = vi.fn();
  onOpen = vi.fn();
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => {
    root.unmount();
  });
  container.remove();
});

async function mount() {
  await act(async () => {
    root.render(<CommandPalette commands={COMMANDS} onOpen={onOpen} />);
  });
}

async function openPalette() {
  await act(async () => {
    window.dispatchEvent(new CustomEvent(OPEN_COMMAND_PALETTE_EVENT));
  });
}

function palettePanel(): HTMLElement | null {
  return container.querySelector(".cmdk-panel");
}

function paletteInput(): HTMLInputElement {
  const el = container.querySelector<HTMLInputElement>(".cmdk-input");
  if (!el) throw new Error("palette input not mounted");
  return el;
}

async function typeQuery(text: string) {
  const input = paletteInput();
  const setter = Object.getOwnPropertyDescriptor(
    HTMLInputElement.prototype,
    "value",
  )?.set;
  await act(async () => {
    setter?.call(input, text);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
}

async function pressEscape() {
  await act(async () => {
    paletteInput().dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Escape",
        bubbles: true,
        cancelable: true,
      }),
    );
  });
}

describe("CommandPalette Escape layering (C6)", () => {
  beforeEach(() => {
    window.addEventListener("keydown", underlayListener);
  });
  afterEach(() => {
    window.removeEventListener("keydown", underlayListener);
  });
  function underlayListener(e: KeyboardEvent) {
    if (e.key === "Escape") underlayEsc();
  }

  it("one Esc that only clears the palette query does not reach listeners underneath", async () => {
    await mount();
    await openPalette();
    expect(palettePanel()).not.toBeNull();
    await typeQuery("xyz");
    expect(paletteInput().value).toBe("xyz");

    await pressEscape();

    expect(underlayEsc).not.toHaveBeenCalled();
    // The palette consumed the Esc as its clear-query stage only:
    // still open, query cleared.
    expect(palettePanel()).not.toBeNull();
    expect(paletteInput().value).toBe("");
  });

  it("the Esc that closes the palette does not close the modal underneath either", async () => {
    await mount();
    await openPalette();
    expect(palettePanel()).not.toBeNull();

    await pressEscape();

    expect(underlayEsc).not.toHaveBeenCalled();
    expect(palettePanel()).toBeNull();
  });

  it("Escape reaches underlying listeners again once the palette is closed", async () => {
    await mount();
    await openPalette();
    await pressEscape(); // closes the palette (root, empty query)
    expect(palettePanel()).toBeNull();
    underlayEsc.mockClear();

    await act(async () => {
      document.body.dispatchEvent(
        new KeyboardEvent("keydown", {
          key: "Escape",
          bubbles: true,
          cancelable: true,
        }),
      );
    });
    expect(underlayEsc).toHaveBeenCalledTimes(1);
  });
});

describe("CommandPalette open notification (C10)", () => {
  it("calls onOpen every time the palette opens, not just the first", async () => {
    await mount();
    expect(onOpen).not.toHaveBeenCalled();

    await openPalette();
    expect(onOpen).toHaveBeenCalledTimes(1);

    await pressEscape(); // close (root, empty query)
    expect(palettePanel()).toBeNull();

    await openPalette();
    expect(onOpen).toHaveBeenCalledTimes(2);
  });
});
