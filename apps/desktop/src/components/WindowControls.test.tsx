/**
 * Tests for WindowControls (components/WindowControls.tsx) — P3.3.
 *
 * The vitest environment is plain node (no jsdom / testing-library),
 * so components are rendered with `renderToStaticMarkup` from
 * react-dom/server and asserted on the HTML string, following the
 * DmStatusPill.test.tsx pattern. Effects do not run under SSR, which
 * is exactly why the default component decides its platform
 * synchronously: a non-Windows platform renders null without any
 * Tauri probe, and the Windows button cluster is pinned through the
 * pure `WindowControlsView`.
 *
 * `@tauri-apps/api/window` is mocked so the component's dynamic-import
 * probe path resolves to inert stubs instead of the real IPC bridge.
 * The component is rendered bare, without a LanguageProvider: the
 * LanguageContext default `t` returns the key itself (asserted in the
 * view test via explicit labels instead — the view takes labels as
 * props, so no provider is needed there either).
 */
import { renderToStaticMarkup } from "react-dom/server";
import { afterEach, describe, expect, it, vi } from "vitest";
import WindowControls, {
  WindowControlsView,
  detectPlatform,
} from "./WindowControls";

vi.mock("@tauri-apps/api/window", () => ({
  getCurrentWindow: () => ({
    minimize: vi.fn(async () => {}),
    toggleMaximize: vi.fn(async () => {}),
    close: vi.fn(async () => {}),
    isMaximized: vi.fn(async () => false),
    onResized: vi.fn(async () => () => {}),
  }),
}));

const WIN_UA =
  "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";
const MAC_UA =
  "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.4 Safari/605.1.15";
const LINUX_UA =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0 Safari/537.36";

const originalNavigator = globalThis.navigator;

function stubNavigator(ua: string, platform = "") {
  Object.defineProperty(globalThis, "navigator", {
    value: { userAgent: ua, platform },
    configurable: true,
  });
}

afterEach(() => {
  Object.defineProperty(globalThis, "navigator", {
    value: originalNavigator,
    configurable: true,
  });
});

describe("detectPlatform", () => {
  it("WC-01: classifies a Windows UA string as win", () => {
    expect(detectPlatform(WIN_UA)).toBe("win");
    expect(detectPlatform("", "Win32")).toBe("win");
  });

  it("WC-02: classifies a macOS UA string as mac", () => {
    expect(detectPlatform(MAC_UA)).toBe("mac");
    expect(detectPlatform("", "MacIntel")).toBe("mac");
    expect(detectPlatform("", "Darwin")).toBe("mac");
  });

  it("WC-03: classifies a Linux UA string as linux", () => {
    expect(detectPlatform(LINUX_UA)).toBe("linux");
    expect(detectPlatform("", "Linux x86_64")).toBe("linux");
  });

  it("WC-04: falls back to linux for an empty/unknown UA", () => {
    expect(detectPlatform("")).toBe("linux");
    expect(detectPlatform("SomeUnknownAgent")).toBe("linux");
  });
});

describe("WindowControls (default, platform-gated)", () => {
  it("WC-05: renders null for a macOS UA (native traffic lights stay in charge)", () => {
    stubNavigator(MAC_UA, "MacIntel");
    expect(renderToStaticMarkup(<WindowControls />)).toBe("");
  });

  it("WC-06: renders null for a Linux UA (native decorations stay in charge)", () => {
    stubNavigator(LINUX_UA, "Linux x86_64");
    expect(renderToStaticMarkup(<WindowControls />)).toBe("");
  });

  it("WC-07: renders null for a Windows UA before the Tauri probe resolves (SSR has no effects; browser dev must not flash dead buttons)", () => {
    stubNavigator(WIN_UA, "Win32");
    expect(renderToStaticMarkup(<WindowControls />)).toBe("");
  });
});

describe("WindowControlsView (Windows cluster markup)", () => {
  const labels = {
    minimize: "app.windowMinimize",
    maximize: "app.windowMaximize",
    restore: "app.windowRestore",
    close: "app.windowClose",
  };
  const noop = () => {};

  it("WC-08: renders exactly three buttons, each opted out of the drag region, with localized labels", () => {
    const html = renderToStaticMarkup(
      <WindowControlsView
        maximized={false}
        labels={labels}
        onMinimize={noop}
        onToggleMaximize={noop}
        onClose={noop}
      />,
    );
    expect(html).toContain('class="window-controls"');
    expect(html.match(/<button/g)).toHaveLength(3);
    expect(html.match(/data-tauri-drag-region="false"/g)).toHaveLength(3);
    expect(html).toContain('aria-label="app.windowMinimize"');
    expect(html).toContain('aria-label="app.windowMaximize"');
    expect(html).toContain('aria-label="app.windowClose"');
    expect(html).toContain("window-controls-close");
    expect(html.match(/<svg/g)?.length).toBe(3);
  });

  it("WC-09: shows the Restore label when maximized", () => {
    const html = renderToStaticMarkup(
      <WindowControlsView
        maximized
        labels={labels}
        onMinimize={noop}
        onToggleMaximize={noop}
        onClose={noop}
      />,
    );
    expect(html).toContain('aria-label="app.windowRestore"');
    expect(html).not.toContain('aria-label="app.windowMaximize"');
  });
});
