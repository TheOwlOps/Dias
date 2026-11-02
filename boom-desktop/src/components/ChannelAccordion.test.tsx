/** @vitest-environment jsdom */
/**
 * ChannelAccordion search + row-dedupe regressions (bughunt 2026-10-29,
 * Hunter B). Ported from the hunt scratch rig:
 *
 * 1. Typing "zalo" in the accordion search must narrow the visible
 *    rows to the Zalo Personal row only. The old predicate OR-ed in
 *    channel-independent checks ("zalo personal".includes(q) etc.),
 *    so every row matched every query that was a substring of those
 *    literals.
 * 2. Since BBP P6, GET /api/channels returns real rows for
 *    zalo-personal / facebook-personal, but the accordion also
 *    appended its own synthetic rows → each appeared twice with
 *    duplicate React keys. A channel id must render exactly once:
 *    the backend row wins, synthetic rows are fallback-only.
 * 3. Fallback guard: when the backend omits a bridge-personal id,
 *    the synthetic row still renders exactly once.
 */
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("../lib/api", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/api")>();
  return {
    ...actual,
    getChannels: vi.fn(),
    listBots: vi.fn(),
    getFacebookPersonalServer: vi.fn(),
    listMcpServers: vi.fn(),
    disconnectChannel: vi.fn(async () => {}),
    testChannel: vi.fn(async () => ({ ok: true, message: "ok" })),
    setChannelBinding: vi.fn(async () => {}),
    connectChannel: vi.fn(async () => {}),
  };
});
vi.mock("../lib/loginFlows", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../lib/loginFlows")>();
  return { ...actual, getLoginFlows: vi.fn(async () => []) };
});
vi.mock("../lib/zaloPersonal", () => ({
  checkBridgeRunning: vi.fn(async () => false),
  getZaloPersonalStatus: vi.fn(),
  getZaloPersonalQR: vi.fn(),
}));

import {
  disconnectChannel,
  getChannels,
  getFacebookPersonalServer,
  listBots,
  listMcpServers,
  testChannel,
} from "../lib/api";
import { getLoginFlows } from "../lib/loginFlows";
import type { ChannelStatus } from "../lib/types";
import ChannelAccordion from "./ChannelAccordion";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function row(id: string, name: string): ChannelStatus {
  return {
    id,
    name,
    state: "not-configured",
    detail: null,
    connected: false,
    bot_id: null,
    auto_reply: false,
    risk_acknowledged: false,
    risk_acknowledged_at: null,
  };
}

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  vi.mocked(getChannels).mockResolvedValue([
    row("telegram", "Telegram"),
    row("discord", "Discord"),
    row("slack", "Slack"),
  ]);
  vi.mocked(listBots).mockResolvedValue([]);
  vi.mocked(getFacebookPersonalServer).mockResolvedValue({
    available: false,
    path: null,
    session_present: false,
  } as never);
  vi.mocked(listMcpServers).mockResolvedValue([]);
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => { root.unmount(); });
  container.remove();
});

describe("ChannelAccordion search", () => {
  it('query "zalo" shows only the Zalo Personal row', async () => {
    await act(async () => {
      root.render(<ChannelAccordion query="zalo" />);
    });
    await act(async () => {});
    const names = [...container.querySelectorAll('[data-testid^="channel-card-"] span')]
      .map((s) => s.textContent?.trim())
      .filter(Boolean);
    const text = container.textContent ?? "";
    expect(text).toContain("Zalo Personal");
    expect(text).not.toContain("Telegram");
    expect(text).not.toContain("Discord");
    expect(text).not.toContain("Slack");
    expect(names.length).toBeGreaterThan(0);
  });

  it("backend rows for zalo/facebook-personal are not duplicated by synthetic rows", async () => {
    // The real GET /api/channels (routes/channels.rs list_channels)
    // already appends zalo-personal + facebook-personal rows (BBP P6).
    vi.mocked(getChannels).mockResolvedValue([
      row("telegram", "Telegram"),
      row("zalo-personal", "Zalo Personal"),
      row("facebook-personal", "Facebook Personal"),
    ]);
    await act(async () => {
      root.render(<ChannelAccordion query="" />);
    });
    await act(async () => {});
    const text = container.textContent ?? "";
    const zaloCount = (text.match(/Zalo Personal/g) ?? []).length;
    const fbCount = (text.match(/Facebook Personal/g) ?? []).length;
    expect(zaloCount).toBe(1);
    expect(fbCount).toBe(1);
  });

  it("synthetic rows still render once when the backend omits the ids", async () => {
    // Default beforeEach backend: telegram/discord/slack only — the
    // synthetic zalo-personal / facebook-personal fallback rows must
    // still appear, exactly once each.
    await act(async () => {
      root.render(<ChannelAccordion query="" />);
    });
    await act(async () => {});
    const text = container.textContent ?? "";
    expect((text.match(/Zalo Personal/g) ?? []).length).toBe(1);
    expect((text.match(/Facebook Personal/g) ?? []).length).toBe(1);
    expect(text).toContain("Telegram");
  });
});

describe("ChannelAccordion simple cards (connections-cards)", () => {
  function card(id: string): HTMLElement {
    const el = container.querySelector(`[data-testid="channel-card-${id}"]`);
    if (!el) throw new Error(`channel card ${id} not found`);
    return el as HTMLElement;
  }
  function cardButton(id: string): HTMLButtonElement {
    const btns = [...card(id).querySelectorAll<HTMLButtonElement>("button")];
    if (btns.length !== 1) throw new Error(`card ${id} has ${btns.length} buttons`);
    return btns[0];
  }
  async function render() {
    await act(async () => {
      root.render(<ChannelAccordion query="" />);
    });
    await act(async () => {});
  }

  it("a channel card exposes exactly one primary button", async () => {
    await render();
    for (const id of ["telegram", "discord", "slack"]) {
      expect(card(id).querySelectorAll("button").length).toBe(1);
    }
    // Unsupported channels expose no button at all (status only).
    // The exemplar is a clearly fictional channel (not a real Boom
    // channel): ChannelIcon falls back to a letter chip for unknown
    // ids, and the unsupported rendering is id-independent.
    vi.mocked(getChannels).mockResolvedValue([
      { ...row("fictional-channel", "Fictional Channel"), state: "unsupported" as const },
    ]);
    await act(async () => { root.unmount(); });
    container = document.createElement("div");
    document.body.appendChild(container);
    root = createRoot(container);
    await render();
    expect(card("fictional-channel").querySelectorAll("button").length).toBe(0);
    expect(card("fictional-channel").textContent).toContain("channels.status.unsupported");
  });

  it("clicking Connect on a plain generic channel opens ChannelConnectDialog with no prior expand click", async () => {
    await render();
    // Telegram is plain generic (no bespoke panel, no unified flows
    // in the default mock): its single card button is Connect and a
    // single click lands straight in the token dialog (OLD flow
    // needed expand + Connect = 2 clicks).
    expect(cardButton("telegram").textContent).toContain("channels.connect");
    expect(container.querySelector("#channel-token")).toBeNull();
    await act(async () => { cardButton("telegram").click(); });
    await act(async () => {});
    expect(container.querySelector("#channel-token")).toBeTruthy();
  });

  it("connected channel's Manage opens the panel containing Test/Disconnect/binding", async () => {
    vi.mocked(getChannels).mockResolvedValue([
      {
        ...row("telegram", "Telegram"),
        state: "connected" as const,
        connected: true,
        bot_id: "bot-1",
        auto_reply: false,
      },
    ]);
    vi.mocked(listBots).mockResolvedValue([
      { id: "bot-1", name: "Boomi" } as never,
    ]);
    await render();
    expect(cardButton("telegram").textContent).toContain("common.manage");
    await act(async () => { cardButton("telegram").click(); });
    await act(async () => {});
    const dialog = container.querySelector('[role="dialog"]');
    expect(dialog).toBeTruthy();
    const dialogText = dialog?.textContent ?? "";
    expect(dialogText).toContain("channels.test");
    expect(dialogText).toContain("channels.disconnect");
    // Binding controls (bot select + auto-reply) live in the panel.
    expect(dialog?.querySelector("#binding-bot-telegram")).toBeTruthy();
    expect(dialogText).toContain("channels.binding.autoReply");
    // Test and Disconnect still fire from the panel.
    const testBtn = [...dialog!.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.includes("channels.test"),
    );
    await act(async () => { testBtn!.click(); });
    expect(vi.mocked(testChannel)).toHaveBeenCalledWith("telegram");
    const discBtn = [...dialog!.querySelectorAll<HTMLButtonElement>("button")].find(
      (b) => b.textContent?.includes("channels.disconnect"),
    );
    await act(async () => { discBtn!.click(); });
    expect(vi.mocked(disconnectChannel)).toHaveBeenCalledWith("telegram");
  });

  it("bespoke channel's Connect opens the Panel Dialog, not the token dialog", async () => {
    vi.mocked(getChannels).mockResolvedValue([row("messenger", "Messenger")]);
    await render();
    await act(async () => { cardButton("messenger").click(); });
    await act(async () => {});
    // Panel dialog hosts the bespoke Messenger panel; the generic
    // token dialog is NOT what opened.
    expect(container.querySelector('[role="dialog"]')).toBeTruthy();
    expect(container.querySelector("#channel-token")).toBeNull();
  });

  it("channel with unified login flows: Connect opens the panel and the panel offers unified sign-in", async () => {
    vi.mocked(getLoginFlows).mockResolvedValue([
      {
        id: "telegram",
        display_name: "Telegram",
        unofficial: false,
        flows: [
          {
            id: "token",
            label_i18n: "loginFlow.tokenTitle",
            steps: [],
          },
        ],
      } as never,
    ]);
    await render();
    await act(async () => { cardButton("telegram").click(); });
    await act(async () => {});
    const dialog = container.querySelector('[role="dialog"]');
    expect(dialog).toBeTruthy();
    expect(container.querySelector("#channel-token")).toBeNull();
    expect(dialog?.textContent).toContain("loginFlow.ui.openUnified");
  });
});
