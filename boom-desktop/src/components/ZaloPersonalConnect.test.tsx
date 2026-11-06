/** @vitest-environment jsdom */
/**
 * Zalo Personal connect panel — bridge-state discipline
 * (owner report 2026-11-06, shipped v0.4.0 on Windows).
 *
 * On Windows the bridge could be up (started by the app shell or
 * adopted from the port) while this panel sat in the offline phase or
 * spun on "Starting…" — and the Tauri start command's raw diagnostic
 * string ("zalo bridge already listening on 127.0.0.1:17890 (adopted,
 * not started by this app)") was rendered verbatim as user copy,
 * together with a repo path + terminal command
 * (`node channels/zalo-node/server.js`).
 *
 * Pins:
 *  1. A running bridge takes the panel to the QR phase.
 *  2. The start command's raw return string is NEVER rendered —
 *     least of all the adopted-listener diagnostic with its host:port.
 *  3. A port occupied by a non-bridge process fails FAST with the
 *     localized conflict message (no 5-minute poll, no raw string).
 *  4. The offline surface carries no terminal command / repo path;
 *     the manual hint lives behind the Advanced disclosure and still
 *     names no repo path.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { bridge, invokeMock } = vi.hoisted(() => ({
  bridge: {
    checkBridgeRunning: vi.fn(async () => false),
    getZaloPersonalStatus: vi.fn(async () => ({
      status: "qr_pending" as const,
      error: null,
      qr_available: true,
    })),
    getZaloPersonalQR: vi.fn(async () => "blob:qr-code"),
  },
  invokeMock: vi.fn(async (_cmd: string) => ""),
}));

vi.mock("../lib/zaloPersonal", () => bridge);
vi.mock("../lib/language", () => {
  // Stable identities — a fresh `t` per render would retrigger the
  // component's effects forever (production useLanguage is stable).
  const t = (key: string) => key;
  const value = { locale: "en", setLocale: () => {}, t };
  return { useLanguage: () => value };
});
vi.mock("../lib/appVersion", () => ({
  isTauriEnvironment: () => true,
}));
vi.mock("@tauri-apps/api/core", () => ({
  invoke: (cmd: string) => invokeMock(cmd),
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

import ZaloPersonalConnect from "./ZaloPersonalConnect";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT =
  true;

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
  bridge.checkBridgeRunning.mockReset().mockResolvedValue(false);
  bridge.getZaloPersonalStatus
    .mockReset()
    .mockResolvedValue({ status: "qr_pending", error: null, qr_available: true });
  bridge.getZaloPersonalQR.mockReset().mockResolvedValue("blob:qr-code");
  invokeMock.mockReset().mockResolvedValue("");
  (URL as unknown as { revokeObjectURL: () => void }).revokeObjectURL = vi.fn();
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
});

async function mount() {
  await act(async () => {
    root.render(<ZaloPersonalConnect onConnected={() => {}} />);
  });
  // Let the mount-time start() settle into its phase.
  await act(async () => {
    await new Promise((r) => setTimeout(r, 30));
  });
}

function buttonByText(text: string): HTMLButtonElement {
  const btn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes(text),
  );
  if (!btn) throw new Error(`button not found: ${text}`);
  return btn as HTMLButtonElement;
}

describe("ZaloPersonalConnect bridge states", () => {
  it("running bridge takes the panel to the QR phase", async () => {
    bridge.checkBridgeRunning.mockResolvedValue(true);
    await mount();
    expect(container.textContent).toContain("zalo.scanQr");
    expect(container.querySelector("img")?.getAttribute("src")).toBe("blob:qr-code");
  });

  it("never renders the raw adopted-listener string from the start command", async () => {
    await mount(); // bridge down at mount → offline phase
    invokeMock.mockResolvedValue(
      "zalo bridge already listening on 127.0.0.1:17890 (adopted, not started by this app)",
    );
    await act(async () => {
      buttonByText("zalo.startBridge").click();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 60));
    });
    expect(container.textContent).not.toContain("adopted");
    expect(container.textContent).not.toContain("127.0.0.1");
  });

  it("port occupied by a non-bridge process fails fast with a human message", async () => {
    await mount();
    invokeMock.mockResolvedValue(
      "port 17890 is already in use by another process (not a verified Boom Zalo bridge); stop that process or set BOOM_ZALO_BRIDGE_PORT to a free port",
    );
    await act(async () => {
      buttonByText("zalo.startBridge").click();
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 60));
    });
    expect(container.textContent).toContain("zalo.portConflict");
    expect(container.textContent).not.toContain("BOOM_ZALO_BRIDGE_PORT");
    expect(container.textContent).not.toContain("17890");
    // Not still spinning: the start button is back to its idle label.
    expect(buttonByText("zalo.startBridge")).toBeTruthy();
  });

  it("offline surface shows no terminal command or repo path", async () => {
    await mount(); // bridge down → offline phase
    expect(container.textContent).not.toContain("channels/zalo-node");
    expect(container.textContent).not.toContain("node channels");
    expect(container.textContent).not.toContain("server.js");
    // The manual hint survives only behind the Advanced disclosure,
    // and even opened it names no repo path.
    const advanced = buttonByText("zalo.advanced");
    await act(async () => {
      advanced.click();
    });
    expect(container.textContent).toContain("zalo.manualRunAdvanced");
    expect(container.textContent).not.toContain("channels/");
    expect(container.textContent).not.toContain("server.js");
  });
});
