/** @vitest-environment jsdom */
/**
 * BoomiAvatar asset-failure regression (bughunt 2026-11-05, lane desktop).
 *
 * Bug: BoomiAvatar called `useState` then returned EARLY on asset
 * failure, before its `useMemo` — so the render after an <video>/<img>
 * error ran FEWER hooks than the previous render. React throws #300
 * ("Rendered fewer hooks than expected") and, with no error boundary
 * above it, the whole app tree unmounts to a blank page. Reproduced
 * in the Wave-5 marketplace rig whenever the boomi-*.mp4 assets were
 * blocked/starved.
 *
 * Pins the fixed behaviour:
 * - a failing animated video degrades to the static mascot image,
 *   never throws, never blanks;
 * - a failing static image degrades to the monogram fallback;
 * - hooks order is stable across the failure transitions;
 * - changing status after a failure tries the new status's asset
 *   (failure is remembered per-src, not latched forever).
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BoomiAvatar } from "./BoomiAvatar";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  // React logs render errors to console.error; keep the log readable
  // but do not swallow — assertions below check the DOM, not the log.
  vi.spyOn(console, "error").mockImplementation(() => {});
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

async function mount(ui: React.ReactNode) {
  await act(async () => {
    root.render(ui);
  });
}

function fireError(el: Element) {
  act(() => {
    el.dispatchEvent(new Event("error"));
  });
}

describe("BoomiAvatar asset failure", () => {
  it("video error degrades to the static image instead of crashing (React #300)", async () => {
    await mount(<BoomiAvatar size={32} status="idle" alt="Boomi" />);
    const video = container.querySelector("video");
    expect(video).not.toBeNull();
    expect(video!.getAttribute("src")).toBe("/boomi-idle.mp4");

    fireError(video!);

    // No crash, no blank: the static mascot takes over.
    expect(container.querySelector("video")).toBeNull();
    const img = container.querySelector("img");
    expect(img).not.toBeNull();
    expect(img!.getAttribute("src")).toBe("/boomi-mascot.webp");
  });

  it("video + image failure degrades to the monogram fallback", async () => {
    await mount(<BoomiAvatar size={32} status="happy" alt="Boomi" />);
    const video = container.querySelector("video");
    expect(video).not.toBeNull();
    fireError(video!);

    const img = container.querySelector("img");
    expect(img).not.toBeNull();
    fireError(img!);

    expect(container.querySelector("img")).toBeNull();
    expect(container.querySelector("video")).toBeNull();
    const fallback = container.querySelector(".avatar-fallback");
    expect(fallback).not.toBeNull();
    expect(fallback!.textContent).toBe("B");
  });

  it("static image failure (animated off) degrades to the monogram fallback", async () => {
    await mount(
      <BoomiAvatar size={32} status="error" animated={false} alt="Boomi" />,
    );
    const img = container.querySelector("img");
    expect(img).not.toBeNull();
    fireError(img!);
    const fallback = container.querySelector(".avatar-fallback");
    expect(fallback).not.toBeNull();
    expect(fallback!.textContent).toBe("B");
  });

  it("a new status after a video failure tries that status's video", async () => {
    await mount(<BoomiAvatar size={32} status="idle" alt="Boomi" />);
    fireError(container.querySelector("video")!);
    expect(container.querySelector("img")).not.toBeNull();

    await mount(<BoomiAvatar size={32} status="waving" alt="Boomi" />);
    const video = container.querySelector("video");
    expect(video).not.toBeNull();
    expect(video!.getAttribute("src")).toBe("/boomi-waving.mp4");
  });

  it("a sibling tree survives an avatar asset failure (no app-wide blank)", async () => {
    await mount(
      <div>
        <span data-testid="sibling">app-content</span>
        <BoomiAvatar size={32} status="idle" alt="Boomi" />
      </div>,
    );
    fireError(container.querySelector("video")!);
    fireError(container.querySelector("img")!);
    expect(container.querySelector('[data-testid="sibling"]')?.textContent).toBe(
      "app-content",
    );
    expect(container.querySelector(".avatar-fallback")).not.toBeNull();
  });
});
