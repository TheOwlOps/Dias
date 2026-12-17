/** @vitest-environment jsdom */
/**
 * React bindings for the motion engine (lib/motion/react.ts).
 * Timing precision is covered by engine.test.ts with a fake clock;
 * here we pin the DOM contract: entrance hooks set the starting
 * pose, never touch pointer-events, and stay completely inert
 * under the kill-switch, reduced motion, and past the arrive cap.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { MOTION } from "./tokens";
import { resetMotionOverride, setMotionDisabled } from "./settings";
import { setReduceMotionSetting } from "../usePrefersReducedMotion";
import { useArrive, useMotionEnabled, useViewSwitchIn } from "./react";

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
  resetMotionOverride();
  setReduceMotionSetting("auto");
  window.localStorage.clear();
});

function ArriveItem({ index }: { index: number }) {
  const ref = useArrive<HTMLDivElement>(index);
  return (
    <div ref={ref} data-testid="item">
      row
    </div>
  );
}

function SwitchBox() {
  const ref = useViewSwitchIn<HTMLDivElement>();
  return (
    <div ref={ref} data-testid="box">
      view
    </div>
  );
}

describe("useArrive", () => {
  it("starts the item at the arrive pose, pointer events untouched", () => {
    act(() => root.render(<ArriveItem index={0} />));
    const el = container.querySelector<HTMLElement>("[data-testid=item]")!;
    expect(el.style.opacity).toBe("0");
    expect(el.style.transform).toBe(`translateY(${MOTION.arrive.risePx}px)`);
    expect(el.style.pointerEvents).toBe("");
  });

  it("items at or past the cap render at rest", () => {
    act(() => root.render(<ArriveItem index={MOTION.arrive.cap} />));
    const el = container.querySelector<HTMLElement>("[data-testid=item]")!;
    expect(el.style.opacity).toBe("");
    expect(el.style.transform).toBe("");
  });

  it("is inert under the kill-switch", () => {
    setMotionDisabled(true);
    act(() => root.render(<ArriveItem index={0} />));
    const el = container.querySelector<HTMLElement>("[data-testid=item]")!;
    expect(el.style.opacity).toBe("");
    expect(el.style.transform).toBe("");
  });

  it("is inert under reduced motion", () => {
    setReduceMotionSetting("on");
    act(() => root.render(<ArriveItem index={0} />));
    const el = container.querySelector<HTMLElement>("[data-testid=item]")!;
    expect(el.style.opacity).toBe("");
    expect(el.style.transform).toBe("");
  });
});

describe("useViewSwitchIn", () => {
  it("starts the incoming view at the switch pose", () => {
    act(() => root.render(<SwitchBox />));
    const el = container.querySelector<HTMLElement>("[data-testid=box]")!;
    expect(el.style.opacity).toBe("0");
    expect(el.style.transform).toBe(
      `translateY(${MOTION.viewSwitch.risePx}px)`,
    );
    expect(el.style.pointerEvents).toBe("");
  });

  it("is inert under the kill-switch", () => {
    setMotionDisabled(true);
    act(() => root.render(<SwitchBox />));
    const el = container.querySelector<HTMLElement>("[data-testid=box]")!;
    expect(el.style.opacity).toBe("");
    expect(el.style.transform).toBe("");
  });
});

describe("useMotionEnabled", () => {
  it("tracks kill-switch flips", () => {
    const seen: boolean[] = [];
    function Probe() {
      seen.push(useMotionEnabled());
      return null;
    }
    act(() => root.render(<Probe />));
    expect(seen[seen.length - 1]).toBe(true);
    act(() => setMotionDisabled(true));
    expect(seen[seen.length - 1]).toBe(false);
    act(() => setMotionDisabled(false));
    expect(seen[seen.length - 1]).toBe(true);
  });
});
