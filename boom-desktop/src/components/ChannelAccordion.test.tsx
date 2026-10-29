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
  getChannels,
  getFacebookPersonalServer,
  listBots,
  listMcpServers,
} from "../lib/api";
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
    const names = [...container.querySelectorAll("li button span")]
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
