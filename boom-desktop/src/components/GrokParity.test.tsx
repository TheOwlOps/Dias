/** @vitest-environment jsdom */
import { act } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it, vi } from "vitest";

const openerMocks = vi.hoisted(() => ({
  openUrl: vi.fn(async (_url: string) => {}),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: openerMocks.openUrl }));

import { StudioDrawer } from "./StudioDrawer";
import { DesktopControlPanel } from "./DesktopControlPanel";
import { VoiceModeOverlay } from "./VoiceModeOverlay";

vi.mock("../lib/language", () => ({
  useLanguage: () => ({
    lang: "en",
    setLang: vi.fn(),
    t: (k: string) => k,
  }),
}));

describe("GrokBot parity UI components", () => {
  it("StudioDrawer renders editor, language/sandbox selectors, and run action", () => {
    const html = renderToStaticMarkup(<StudioDrawer onClose={() => undefined} />);
    expect(html).toContain("studio.title");
    expect(html).toContain("studio.run");
    expect(html).toContain("Python");
    expect(html).toContain("Docker");
    expect(html).toContain("HTML / SVG");
  });

  it("DesktopControlPanel renders kill-switch banner, live screen box, and 7 permissions", () => {
    const html = renderToStaticMarkup(<DesktopControlPanel onClose={() => undefined} />);
    expect(html).toContain("desktopControl.title");
    expect(html).toContain("desktopControl.killSwitch");
    expect(html).toContain("desktopControl.liveScreen");
    for (const perm of ["screenshot", "windows", "ui_tree", "click", "drag", "type", "clipboard"]) {
      expect(html).toContain(perm);
    }
    expect(html).toContain("desktopControl.cuaTitle");
    expect(html).toContain("desktopControl.cuaStartVm");
    expect(html).toContain("http://127.0.0.1:3211");
  });

  it("DesktopControlPanel opens Cua noVNC URL via Tauri opener on click", async () => {
    openerMocks.openUrl.mockClear();
    const vncUrl = "http://127.0.0.1:6901/vnc.html?autoconnect=true&resize=scale";
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async (input) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
      if (url.includes("/api/desktop/status")) {
        return new Response(JSON.stringify({ ok: true, paused: false, permissions: {} }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      }
      if (url.includes("/api/desktop/screenshot")) {
        return new Response(
          JSON.stringify({ ok: true, preview: { image_base64: "", mime: "image/png", width: 0, height: 0, paused: false } }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      if (url.includes("/api/cua/status")) {
        return new Response(
          JSON.stringify({
            ok: true,
            reachable: true,
            docker_available: true,
            config: {
              endpoint: "http://127.0.0.1:3211",
              docker_image: "trycua/cua-xfce:latest",
              container_name: "boom-cua-default",
              has_api_key: true,
              vnc_url: vncUrl,
            },
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        );
      }
      return new Response(JSON.stringify({ ok: true }), { status: 200 });
    });

    (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
    const host = document.createElement("div");
    document.body.appendChild(host);
    const root = createRoot(host);
    try {
      await act(async () => {
        root.render(<DesktopControlPanel onClose={() => undefined} />);
      });
      await act(async () => {
        await new Promise((r) => setTimeout(r, 30));
      });
      const link = host.querySelector<HTMLAnchorElement>(`a[href="${vncUrl}"]`);
      expect(link).not.toBeNull();
      expect(link?.textContent).toContain("desktopControl.cuaOpenVm");
      await act(async () => {
        link!.click();
        await new Promise((r) => setTimeout(r, 20));
      });
      expect(openerMocks.openUrl).toHaveBeenCalledWith(vncUrl);
    } finally {
      await act(async () => {
        root.unmount();
      });
      host.remove();
      fetchSpy.mockRestore();
    }
  });

  it("VoiceModeOverlay renders duplex orb, bot name, auto-loop toggle, and barge-in hint", () => {
    const html = renderToStaticMarkup(
      <VoiceModeOverlay
        botName="Alpha"
        lastAssistantText=""
        lastAssistantId={null}
        busy={false}
        onSendMessage={() => undefined}
        onClose={() => undefined}
      />,
    );
    expect(html).toContain('role="dialog"');
    expect(html).toContain("voiceMode.title");
    expect(html).toContain("Alpha");
    expect(html).toContain("voiceMode.phase.idle");
    expect(html).toContain("voiceMode.bargeInHint");
  });
});
