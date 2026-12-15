/**
 * SSR tests for the BBP P7 capability strip in ChannelMonitor
 * (components/ChannelMonitor.tsx `CapabilityStrip`).
 *
 * Same pattern as DmStatusPill.test.tsx: plain node vitest, rendered
 * with `renderToStaticMarkup`, asserted on the HTML string, bare
 * without a LanguageProvider — so labels in the markup are the i18n
 * keys themselves (`capabilities.image`, …) and the disabled-chip
 * tooltip is the `capabilities.notSupported` key.
 *
 * The full ChannelMonitor fetches its rows via useEffect, so its cards
 * never appear in static markup; the strip is the exported unit that
 * carries the affordance contract, and ChannelMonitor renders it
 * unconditionally per card with `caps={c.capabilities}`.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import type { ChannelCapabilities } from "../lib/types";
import { CapabilityStrip, ChannelIcon } from "./ChannelMonitor";

function makeCaps(overrides: Partial<ChannelCapabilities> = {}): ChannelCapabilities {
  return {
    direct_messages: true,
    groups: true,
    threads: false,
    max_text_len: 4096,
    segments: {
      text: "native",
      mention: "native",
      reply: "native",
      image: "native",
      voice: "degraded",
      video: "unsupported",
      file: "native",
      sticker: "unsupported",
      location: "unsupported",
      contact: "unsupported",
      link: "native",
      face: "unsupported",
      poke: "unsupported",
      forward: "native",
    },
    edit: "degraded",
    delete_for_everyone: "unsupported",
    reactions: { fixed: ["👍"] },
    typing: false,
    presence: false,
    receipt_delivered: true,
    receipt_read: false,
    reply_window: null,
    media_max_bytes: null,
    history_backfill: "unsupported",
    multi_account: false,
    pacing: null,
    ...overrides,
  };
}

function chipFor(html: string, affordance: string): string {
  const m = html.match(
    new RegExp(`<span[^>]*data-affordance="${affordance}"[^>]*>`),
  );
  expect(m, `chip for ${affordance}`).not.toBeNull();
  return m![0];
}

describe("CapabilityStrip", () => {
  it("renders one chip per affordance (9 chips), each with an icon and its label key", () => {
    const html = renderToStaticMarkup(<CapabilityStrip caps={makeCaps()} />);
    expect(html).toContain('class="channel-capabilities"');
    expect(html.match(/data-affordance=/g)).toHaveLength(9);
    for (const key of [
      "image", "voice", "video", "file", "sticker", "react", "typing", "edit", "history",
    ]) {
      expect(html).toContain(`data-affordance="${key}"`);
      expect(html).toContain(`>capabilities.${key}<`);
    }
    expect(html.match(/<svg/g)).toHaveLength(9);
  });

  it("enabled (native) chip: is-enabled class, no tooltip", () => {
    const html = renderToStaticMarkup(<CapabilityStrip caps={makeCaps()} />);
    const chip = chipFor(html, "image");
    expect(chip).toContain('class="capability-chip is-enabled"');
    expect(chip).toContain('data-support="native"');
    expect(chip).not.toContain("title=");
  });

  it("degraded chip: is-degraded class with the dashed-border marker, still enabled, no tooltip", () => {
    const html = renderToStaticMarkup(<CapabilityStrip caps={makeCaps()} />);
    const chip = chipFor(html, "voice");
    expect(chip).toContain('class="capability-chip is-degraded"');
    expect(chip).toContain('data-support="degraded"');
    expect(chip).toContain("border-style:dashed");
    expect(chip).not.toContain("title=");
    const edit = chipFor(html, "edit");
    expect(edit).toContain('class="capability-chip is-degraded"');
  });

  it("disabled chip: is-disabled class, greyed style, and the not-supported tooltip title", () => {
    const html = renderToStaticMarkup(<CapabilityStrip caps={makeCaps()} />);
    const chip = chipFor(html, "video");
    expect(chip).toContain('class="capability-chip is-disabled"');
    expect(chip).toContain('data-support="unsupported"');
    expect(chip).toContain('title="capabilities.notSupported"');
    expect(chip).toContain("opacity:0.45");
  });

  it("typing off and history unsupported are disabled with the tooltip; reactions fixed-set is enabled", () => {
    const html = renderToStaticMarkup(<CapabilityStrip caps={makeCaps()} />);
    const typing = chipFor(html, "typing");
    expect(typing).toContain('class="capability-chip is-disabled"');
    expect(typing).toContain('data-support="none"');
    expect(typing).toContain('title="capabilities.notSupported"');
    const history = chipFor(html, "history");
    expect(history).toContain('class="capability-chip is-disabled"');
    expect(history).toContain('title="capabilities.notSupported"');
    const react = chipFor(html, "react");
    expect(react).toContain('class="capability-chip is-enabled"');
    expect(react).not.toContain("title=");
  });

  it("reactions none renders the react chip disabled with the tooltip", () => {
    const html = renderToStaticMarkup(
      <CapabilityStrip caps={makeCaps({ reactions: "none" })} />,
    );
    const react = chipFor(html, "react");
    expect(react).toContain('class="capability-chip is-disabled"');
    expect(react).toContain('title="capabilities.notSupported"');
  });

  it("renders nothing when capabilities are absent", () => {
    expect(renderToStaticMarkup(<CapabilityStrip caps={undefined} />)).toBe("");
    expect(renderToStaticMarkup(<CapabilityStrip caps={null} />)).toBe("");
  });
});

describe("ChannelIcon (brand marks via ChannelLogo)", () => {
  it("renders the ChannelLogo brand mark for every known channel, personal variants included", () => {
    for (const id of [
      "telegram", "discord", "messenger", "slack", "whatsapp", "line",
      "feishu", "zalo", "whatsapp-personal", "zalo-personal", "facebook-personal",
    ]) {
      const html = renderToStaticMarkup(<ChannelIcon channelId={id} name={id} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("<path");
    }
  });

  it("personal channels show the person badge (not a bare letter)", () => {
    const html = renderToStaticMarkup(
      <ChannelIcon channelId="whatsapp-personal" name="WhatsApp Personal" />,
    );
    expect(html).toContain('<circle cx="18.6" cy="18.4" r="4.4" fill="#ffffff"');
  });

  it("regression: production rows carry display names with spaces — the id still wins", () => {
    // GET /api/channels rows pair id "zalo-personal" with name
    // "Zalo Personal". Keying the lookup on the name (the old code)
    // rendered a "Z" letter tile in the sidebar and Marketplace.
    const html = renderToStaticMarkup(
      <ChannelIcon channelId="zalo-personal" name="Zalo Personal" />,
    );
    expect(html).toContain("<svg");
    expect(html).toContain('<circle cx="18.6" cy="18.4" r="4.4" fill="#ffffff"');
    expect(html).not.toContain(">Z</span>");
  });

  it("unknown channels keep the letter fallback", () => {
    const html = renderToStaticMarkup(<ChannelIcon channelId="mystery" name="mystery" />);
    expect(html).not.toContain("<path");
    expect(html).toContain(">M</span>");
  });
});
