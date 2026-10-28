/**
 * Parse tests for the additive `capabilities` field on channel rows
 * (BBP P7, lib/api.ts). Contract pinned here: a well-formed row becomes
 * the typed object (round-trip equal to the wire value); a missing or
 * malformed row yields no `capabilities` on the parsed ChannelStatus
 * and NEVER throws — the rest of the channel entry parses exactly as
 * before.
 */
import { describe, expect, it } from "vitest";
import { parseChannelCapabilities, parseChannelEntry } from "./api";

const RAW_CAPS = {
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
    sticker: "degraded",
    location: "unsupported",
    contact: "unsupported",
    link: "native",
    face: "unsupported",
    poke: "unsupported",
    forward: "native",
  },
  edit: "native",
  delete_for_everyone: "degraded",
  reactions: { fixed: ["👍", "❤"] },
  typing: true,
  presence: false,
  receipt_delivered: true,
  receipt_read: false,
  reply_window: { window_secs: 86400, outside_window: "template_only" },
  media_max_bytes: 16_000_000,
  history_backfill: "degraded",
  multi_account: false,
  pacing: { min_interval_ms: 1200, jitter_ms: 800, daily_soft_cap: 250 },
};

function rawChannel(extra: Record<string, unknown> = {}) {
  return {
    id: "telegram",
    name: "telegram",
    status: "connected",
    detail: null,
    bot_id: null,
    auto_reply: false,
    ...extra,
  };
}

describe("parseChannelCapabilities", () => {
  it("parses a well-formed row round-trip equal to the wire value", () => {
    expect(parseChannelCapabilities(RAW_CAPS)).toEqual(RAW_CAPS);
  });

  it("accepts reactions 'any' and 'none', and null reply_window/pacing/max_text_len", () => {
    const raw = {
      ...RAW_CAPS,
      reactions: "any",
      reply_window: null,
      pacing: null,
      max_text_len: null,
      media_max_bytes: null,
    };
    expect(parseChannelCapabilities(raw)).toEqual(raw);
    expect(parseChannelCapabilities({ ...RAW_CAPS, reactions: "none" })?.reactions).toBe("none");
  });

  it("returns undefined for missing / non-object input", () => {
    expect(parseChannelCapabilities(undefined)).toBeUndefined();
    expect(parseChannelCapabilities(null)).toBeUndefined();
    expect(parseChannelCapabilities("native")).toBeUndefined();
    expect(parseChannelCapabilities([])).toBeUndefined();
  });

  it("returns undefined for malformed rows (bad support, bad reactions, wrong types)", () => {
    expect(parseChannelCapabilities({ ...RAW_CAPS, edit: "sometimes" })).toBeUndefined();
    expect(parseChannelCapabilities({ ...RAW_CAPS, typing: "yes" })).toBeUndefined();
    expect(parseChannelCapabilities({ ...RAW_CAPS, max_text_len: "4096" })).toBeUndefined();
    expect(parseChannelCapabilities({ ...RAW_CAPS, reactions: "sometimes" })).toBeUndefined();
    expect(parseChannelCapabilities({ ...RAW_CAPS, reactions: { fixed: [1, 2] } })).toBeUndefined();
    expect(parseChannelCapabilities({ ...RAW_CAPS, reactions: { fixed: "👍" } })).toBeUndefined();
    expect(
      parseChannelCapabilities({ ...RAW_CAPS, segments: { ...RAW_CAPS.segments, image: "yes" } }),
    ).toBeUndefined();
    expect(
      parseChannelCapabilities({ ...RAW_CAPS, reply_window: { window_secs: 60, outside_window: "ok" } }),
    ).toBeUndefined();
    expect(
      parseChannelCapabilities({ ...RAW_CAPS, pacing: { min_interval_ms: "1200", jitter_ms: 800 } }),
    ).toBeUndefined();
  });

  it("returns undefined when a segment kind is missing", () => {
    const segments: Record<string, unknown> = { ...RAW_CAPS.segments };
    delete segments.sticker;
    expect(parseChannelCapabilities({ ...RAW_CAPS, segments })).toBeUndefined();
  });
});

describe("parseChannelEntry capabilities integration", () => {
  it("carries a well-formed capabilities row onto the ChannelStatus", () => {
    const entry = parseChannelEntry(rawChannel({ capabilities: RAW_CAPS }));
    expect(entry.capabilities).toEqual(RAW_CAPS);
    expect(entry.id).toBe("telegram");
    expect(entry.state).toBe("connected");
  });

  it("omits capabilities when the field is absent, other fields unchanged", () => {
    const entry = parseChannelEntry(rawChannel());
    expect("capabilities" in entry).toBe(false);
    expect(entry.capabilities).toBeUndefined();
    expect(entry.name).toBe("telegram");
    expect(entry.connected).toBe(true);
  });

  it("malformed capabilities never throw and never block the rest of the entry", () => {
    const entry = parseChannelEntry(rawChannel({ capabilities: { bogus: true } }));
    expect(entry.capabilities).toBeUndefined();
    expect(entry.id).toBe("telegram");
    expect(entry.state).toBe("connected");
    const entry2 = parseChannelEntry(rawChannel({ capabilities: 42 }));
    expect(entry2.capabilities).toBeUndefined();
  });
});
