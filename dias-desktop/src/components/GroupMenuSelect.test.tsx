/** @vitest-environment jsdom */
/**
 * GroupMenuSelect (Wave 2, item 4): the group surface's replacement
 * for its two native <select> elements. Pins the behavior parity the
 * selects had — same values out of onChange, the chosen option's
 * label on the toggle — plus the menu contract: the popover is a
 * listbox of real buttons, Escape closes it and refocuses the toggle.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";
import { GroupMenuSelect } from "./GroupMenuSelect";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let root: Root | null = null;
let host: HTMLDivElement | null = null;

afterEach(() => {
  act(() => root?.unmount());
  host?.remove();
  root = null;
  host = null;
});

function render(onChange: (v: string) => void, value = "") {
  host = document.createElement("div");
  document.body.appendChild(host);
  root = createRoot(host);
  act(() => {
    root!.render(
      <GroupMenuSelect
        value={value}
        onChange={onChange}
        ariaLabel="Send as"
        placeholder="Add a bot…"
        options={[
          { value: "", label: "Everyone" },
          { value: "bot-1", label: "As Alpha" },
          { value: "bot-2", label: "As Beta" },
        ]}
      />,
    );
  });
  return host!;
}

function click(el: Element) {
  act(() => {
    el.dispatchEvent(new MouseEvent("click", { bubbles: true }));
  });
}

describe("GroupMenuSelect", () => {
  it("shows the selected option's label on the toggle (placeholder when empty-valued option exists)", () => {
    const el = render(vi.fn());
    const toggle = el.querySelector(".group-menu-select-btn")!;
    expect(toggle.textContent).toContain("Everyone");
    expect(toggle.getAttribute("aria-haspopup")).toBe("listbox");
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
  });

  it("opens a listbox and reports the chosen value, then closes", () => {
    const onChange = vi.fn();
    const el = render(onChange);
    click(el.querySelector(".group-menu-select-btn")!);
    const options = el.querySelectorAll('[role="option"]');
    expect(options.length).toBe(3);
    expect(el.querySelector('[role="listbox"]')).not.toBeNull();
    click(options[2]);
    expect(onChange).toHaveBeenCalledWith("bot-2");
    expect(el.querySelector('[role="listbox"]')).toBeNull();
  });

  it("marks the current value aria-selected in the listbox", () => {
    const el = render(vi.fn(), "bot-1");
    click(el.querySelector(".group-menu-select-btn")!);
    const selected = el.querySelector('[aria-selected="true"]');
    expect(selected?.textContent).toContain("As Alpha");
  });

  it("Escape closes the popover and returns focus to the toggle", () => {
    const el = render(vi.fn());
    const toggle = el.querySelector(".group-menu-select-btn")!;
    click(toggle);
    expect(el.querySelector('[role="listbox"]')).not.toBeNull();
    act(() => {
      el
        .querySelector('[role="listbox"]')!
        .dispatchEvent(
          new KeyboardEvent("keydown", { key: "Escape", bubbles: true }),
        );
    });
    expect(el.querySelector('[role="listbox"]')).toBeNull();
    expect(document.activeElement).toBe(toggle);
  });
});
