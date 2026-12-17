/** @vitest-environment jsdom */
/**
 * DiasiAvatar is the red daruma from the Rogue cast — drawn by the
 * character engine, no image/video assets. Pins: renders an SVG
 * daruma for every status, frozen mode renders one static frame,
 * and the accessible label survives.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { DiasiAvatar, DIASI_CHARACTER, type DiasiStatus } from "./DiasiAvatar";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function mount(ui: React.ReactNode) {
  await act(async () => {
    root.render(ui);
  });
}

describe("DiasiAvatar daruma mascot", () => {
  it("wears Daruma Đỏ", () => {
    expect(DIASI_CHARACTER).toBe("daruma-do");
  });

  it.each(["idle", "thinking", "error", "happy", "talking", "waving", "sleeping", "success"] as DiasiStatus[])(
    "renders an SVG daruma for status %s, no asset elements",
    async (status) => {
      await mount(<DiasiAvatar size={48} status={status} alt="Diasi" />);
      expect(container.querySelector("svg")).not.toBeNull();
      expect(container.querySelector("video")).toBeNull();
      expect(container.querySelector("img")).toBeNull();
      expect(container.querySelector('[aria-label="Diasi"]')).not.toBeNull();
    },
  );

  it("frozen mode renders one static frame", async () => {
    await mount(<DiasiAvatar size={32} animated={false} alt="Diasi" />);
    expect(container.querySelector("svg")).not.toBeNull();
  });
});
