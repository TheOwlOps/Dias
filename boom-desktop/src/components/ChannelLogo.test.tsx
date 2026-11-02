/**
 * ChannelLogo — every known channel id renders its official brand
 * mark (never the null fallback), personal channels carry the shared
 * person badge, and no mark is a hand-drawn <text> wordmark.
 *
 * Plain node vitest + renderToStaticMarkup, same pattern as
 * ChannelMonitor.test.tsx.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import ChannelLogo, { CHANNEL_LABELS } from "./ChannelLogo";

const ALL_IDS = [
  "telegram",
  "discord",
  "messenger",
  "slack",
  "whatsapp",
  "line",
  "feishu",
  "zalo",
  "whatsapp-personal",
  "zalo-personal",
  "facebook-personal",
];

const PERSONAL_IDS = ["whatsapp-personal", "zalo-personal", "facebook-personal"];

describe("ChannelLogo", () => {
  it("renders a non-null SVG brand mark for all 11 channel ids", () => {
    for (const id of ALL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("<path");
    }
  });

  it("CHANNEL_LABELS covers all 11 channel ids", () => {
    for (const id of ALL_IDS) {
      expect(CHANNEL_LABELS[id], id).toBeTruthy();
    }
    expect(Object.keys(CHANNEL_LABELS)).toHaveLength(11);
  });

  it("unknown channel ids render null (callers own the fallback)", () => {
    expect(renderToStaticMarkup(<ChannelLogo channelId="nope-not-a-channel" />)).toBe("");
  });

  it("no mark is a hand-drawn text wordmark", () => {
    for (const id of ALL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
      expect(html, id).not.toContain("<text");
      expect(html, id).not.toContain("Zalo</");
    }
  });

  it("every personal channel carries the shared person badge; the parent brands do not", () => {
    for (const id of PERSONAL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
      // Badge geometry: white backing circle + head circle at bottom-right.
      expect(html, id).toContain('<circle cx="18.6" cy="18.4" r="4.4" fill="#ffffff"');
      expect(html, id).toContain('<circle cx="18.6" cy="17.2" r="1.5"');
    }
    for (const id of ["whatsapp", "zalo"]) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
      expect(html, id).not.toContain('cx="18.6"');
    }
  });

  it("personal marks differ from their parent brand marks (badge is visible)", () => {
    const pairs: Array<[string, string]> = [
      ["whatsapp", "whatsapp-personal"],
      ["zalo", "zalo-personal"],
    ];
    for (const [parent, personal] of pairs) {
      expect(renderToStaticMarkup(<ChannelLogo channelId={personal} />)).not.toBe(
        renderToStaticMarkup(<ChannelLogo channelId={parent} />),
      );
    }
  });

  it("feishu renders the official multi-color facets; monochrome collapses to currentColor", () => {
    const colored = renderToStaticMarkup(<ChannelLogo channelId="feishu" />);
    for (const hex of ["#00D6B9", "#3370FF", "#133C9A"]) {
      expect(colored).toContain(`fill="${hex}"`);
    }
    const mono = renderToStaticMarkup(<ChannelLogo channelId="feishu" colored={false} />);
    expect(mono).toContain('fill="currentColor"');
    expect(mono).not.toContain("#3370FF");
  });

  it("monochrome mode works for every mark, badge variants included", () => {
    for (const id of ALL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} colored={false} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("currentColor");
    }
    // Personal badge glyph follows currentColor in mono mode.
    const monoPersonal = renderToStaticMarkup(
      <ChannelLogo channelId="zalo-personal" colored={false} />,
    );
    expect(monoPersonal).toContain('<circle cx="18.6" cy="17.2" r="1.5" fill="currentColor"');
  });

  it("zalo and facebook-personal use the Simple Icons brand hexes", () => {
    expect(renderToStaticMarkup(<ChannelLogo channelId="zalo" />)).toContain('fill="#0068FF"');
    expect(renderToStaticMarkup(<ChannelLogo channelId="facebook-personal" />)).toContain(
      'fill="#0866FF"',
    );
  });
});
