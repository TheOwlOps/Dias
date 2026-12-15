/**
 * BrandLogo — the single brand-mark source. Pins:
 *  - every one of the 11 channel ids renders its official mark
 *    (never the null fallback), personal channels carry the shared
 *    person badge, and no mark is a hand-drawn <text> wordmark;
 *  - every one of the 20 catalog connector ids resolves to a real
 *    brand mark or a declared generic icon — a brand-named connector
 *    falling back to a letter tile fails here;
 *  - the marks that were wrong/fake before the unification (Canva
 *    placeholder, Google "G" for Calendar, truncated Stripe/Shopify)
 *    carry the genuine path geometry.
 *
 * Plain node vitest + renderToStaticMarkup, same pattern as
 * ChannelMonitor.test.tsx.
 */
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import {
  ConnectorLogo,
  GENERIC_CONNECTOR_ICONS,
  hasChannelLogo,
  hasConnectorLogo,
} from "./BrandLogo";
import ChannelLogo, { CHANNEL_LABELS } from "./ChannelLogo";
import { CONNECTOR_IDS } from "./connectorLabels";

const ALL_CHANNEL_IDS = [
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

describe("ChannelLogo (via BrandLogo)", () => {
  it("renders a non-null SVG brand mark for all 11 channel ids", () => {
    for (const id of ALL_CHANNEL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("<path");
      expect(hasChannelLogo(id), id).toBe(true);
    }
  });

  it("CHANNEL_LABELS covers all 11 channel ids", () => {
    for (const id of ALL_CHANNEL_IDS) {
      expect(CHANNEL_LABELS[id], id).toBeTruthy();
    }
    expect(Object.keys(CHANNEL_LABELS)).toHaveLength(11);
  });

  it("unknown channel ids render null (callers own the fallback)", () => {
    expect(renderToStaticMarkup(<ChannelLogo channelId="nope-not-a-channel" />)).toBe("");
    expect(hasChannelLogo("nope-not-a-channel")).toBe(false);
    // Display names are NOT ids — the pre-unification Marketplace bug
    // was keying the lookup on "Zalo Personal" instead of the id.
    expect(hasChannelLogo("Zalo Personal")).toBe(false);
  });

  it("no mark is a hand-drawn text wordmark", () => {
    for (const id of ALL_CHANNEL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
      expect(html, id).not.toContain("<text");
      expect(html, id).not.toContain("Zalo</");
    }
  });

  it("every personal channel carries the shared person badge; the parent brands do not", () => {
    for (const id of PERSONAL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} />);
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
    for (const id of ALL_CHANNEL_IDS) {
      const html = renderToStaticMarkup(<ChannelLogo channelId={id} colored={false} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("currentColor");
    }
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

describe("ConnectorLogo (via BrandLogo)", () => {
  it("every catalog connector id resolves to a real mark or a declared generic icon", () => {
    expect(CONNECTOR_IDS).toHaveLength(22);
    for (const id of CONNECTOR_IDS) {
      const branded = hasConnectorLogo(id);
      const generic = id in GENERIC_CONNECTOR_ICONS;
      // Exactly one resolution path per id — never a letter tile.
      expect(branded !== generic, `${id}: branded=${branded} generic=${generic}`).toBe(true);
      if (branded) {
        const html = renderToStaticMarkup(<ConnectorLogo connectorId={id} />);
        expect(html, id).toContain("<svg");
        expect(html, id).toContain("<path");
      }
    }
  });

  it("the only generic-by-design connectors are email (generic IMAP sign-in) and qbooks (no verified QuickBooks mark yet — see BrandLogo)", () => {
    expect(Object.keys(GENERIC_CONNECTOR_ICONS)).toEqual(["email", "qbooks"]);
    expect(hasConnectorLogo("email")).toBe(false);
    expect(hasConnectorLogo("qbooks")).toBe(false);
  });

  it("brand-named connectors that were tile-only now render marks", () => {
    for (const id of ["duffel", "ticketmaster", "tailscale", "meta_ads", "social", "places", "flightaware", "health", "finances"]) {
      const html = renderToStaticMarkup(<ConnectorLogo connectorId={id} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("<path");
    }
  });

  it("meta_ads and social share the Meta glyph; places uses the Maps pin", () => {
    const ads = renderToStaticMarkup(<ConnectorLogo connectorId="meta_ads" />);
    const social = renderToStaticMarkup(<ConnectorLogo connectorId="social" />);
    expect(ads).toBe(social);
    expect(ads).toContain("M6.915 4.03c-1.968 0-3.683 1.28-4.871 3.113");
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="places" />)).toContain("<path");
  });

  it("own-viewBox marks keep their source geometry", () => {
    const duffel = renderToStaticMarkup(<ConnectorLogo connectorId="duffel" />);
    expect(duffel).toContain('viewBox="0 0 44.0234 40"');
    expect(duffel).toContain("M0 10.0002V30.0002C2.76145 30.0002 5.00007 25.5229");
    const plaid = renderToStaticMarkup(<ConnectorLogo connectorId="finances" />);
    expect(plaid).toContain('viewBox="0 0 28 29"');
    expect(plaid).toContain('fill-rule="evenodd"');
    expect(plaid).toContain("M25.7629 26.2628L28 17.5309");
    const fit = renderToStaticMarkup(<ConnectorLogo connectorId="health" />);
    expect(fit).toContain('viewBox="0 0 236.2 200"');
    for (const hex of ["#EA4335", "#FBBC04", "#34A853", "#4285F4"]) {
      expect(fit).toContain(`fill="${hex}"`);
    }
  });

  it("previously wrong/fake connector marks now carry the genuine paths", () => {
    // Canva: was a generic disc + square cut-out placeholder.
    const canva = renderToStaticMarkup(<ConnectorLogo connectorId="canva" />);
    expect(canva).not.toContain("h-9v-9h9");
    expect(canva.length).toBeGreaterThan(1500);
    // Google Calendar: was the Google "G" logo; genuine mark is the calendar page.
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="gcalendar" />)).toContain(
      "M18.316 5.684H24v12.632h-5.684V5.684z",
    );
    // Google Drive: genuine triangle geometry.
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="gdrive" />)).toContain(
      "M12.01 1.485c-2.082 0-3.754.02-3.743.047",
    );
    // Stripe: was a truncated variant of the glyph.
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="stripe" />)).toContain(
      "c-2.172-.806-3.356-1.426-3.356-2.409",
    );
    // Shopify: was partial fragment paths; genuine mark starts with the bag handle.
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="shopify" />)).toContain(
      "M15.337 23.979l7.216-1.561s-2.604-17.613-2.625-17.73",
    );
    // Ticketmaster: genuine v16 path fragment.
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="ticketmaster" />)).toContain(
      "M14.5153 11.3333c-.2454 0-.4826.0464-.716.1304",
    );
  });

  it("unknown connector ids render null", () => {
    expect(renderToStaticMarkup(<ConnectorLogo connectorId="nope-not-a-service" />)).toBe("");
    expect(hasConnectorLogo("nope-not-a-service")).toBe(false);
  });

  it("monochrome mode works for connector marks, own-viewBox included", () => {
    for (const id of CONNECTOR_IDS) {
      if (!hasConnectorLogo(id)) continue;
      const html = renderToStaticMarkup(<ConnectorLogo connectorId={id} colored={false} />);
      expect(html, id).toContain("<svg");
      expect(html, id).toContain("currentColor");
    }
  });
});
