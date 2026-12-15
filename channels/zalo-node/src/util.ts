// Shared helpers for the Dias Zalo Node bridge.
//
// Everything here is dependency-free. Security contract: loopback
// only, per-boot token, session files mode 0600, file paths confined
// to $DIAS_HOME, capped inputs, and message content is never logged
// (ids/types only).

import fs from "node:fs";
import path from "node:path";
import os from "node:os";
import crypto from "node:crypto";
import { Reactions } from "zca-js";

export const THREAD_USER = 0 as const; // zca-js ThreadType.User
export const THREAD_GROUP = 1 as const; // zca-js ThreadType.Group

export type ThreadKind = typeof THREAD_USER | typeof THREAD_GROUP;
export type ThreadTypeName = "user" | "group";

export interface ThreadTypeInfo {
  name: ThreadTypeName;
  type: ThreadKind;
}

export const MAX_TEXT_LEN = 4000;
export const MAX_ID_LEN = 64;
export const MAX_NAME_LEN = 100;
export const MAX_PHONE_LEN = 20;
export const MAX_BODY_BYTES = 65536;

// The 14 reaction emojis the Python bridge advertises via GET /status.
// This list is the SINGLE source for the emoji set: state.ts reuses it
// for the /status payload and REACTION_EMOJI below maps every entry to
// its zca-js Reactions enum value.
export const REACTIONS = [
  "❤️", "👍", "😂", "😆", "😮", "😭", "😡", "💩",
  "🌹", "💔", "👎", "😍", "🤔", "😉",
];

/**
 * Emoji / keyword -> zca-js Reactions enum value. Covers all 14
 * advertised emojis (previously 7 of them silently fell back to HEART —
 * e.g. reacting 💩 sent ❤️) plus the keyword aliases zaloclaw-style
 * callers use. Values are the library's own rIcon codes.
 */
export const REACTION_ICONS: Record<string, Reactions> = {
  "❤️": Reactions.HEART,
  "👍": Reactions.LIKE,
  "😂": Reactions.HAHA,
  "😆": Reactions.BIG_LAUGH,
  "😮": Reactions.WOW,
  "😭": Reactions.CRY,
  "😡": Reactions.ANGRY,
  "💩": Reactions.SHIT,
  "🌹": Reactions.ROSE,
  "💔": Reactions.BROKEN_HEART,
  "👎": Reactions.DISLIKE,
  "😍": Reactions.LOVE,
  "🤔": Reactions.CONFUSED,
  "😉": Reactions.WINK,
  heart: Reactions.HEART,
  like: Reactions.LIKE,
  haha: Reactions.HAHA,
  laugh: Reactions.BIG_LAUGH,
  wow: Reactions.WOW,
  surprise: Reactions.SURPRISE,
  cry: Reactions.CRY,
  sad: Reactions.SAD,
  angry: Reactions.ANGRY,
  kiss: Reactions.KISS,
  tears_of_joy: Reactions.TEARS_OF_JOY,
  shit: Reactions.SHIT,
  rose: Reactions.ROSE,
  broken_heart: Reactions.BROKEN_HEART,
  "broken-heart": Reactions.BROKEN_HEART,
  dislike: Reactions.DISLIKE,
  love: Reactions.LOVE,
  confused: Reactions.CONFUSED,
  wink: Reactions.WINK,
  cool: Reactions.COOL,
  sunglasses: Reactions.SUNGLASSES,
  sleepy: Reactions.SLEEPY,
  ok: Reactions.OK,
  pray: Reactions.PRAY,
  thanks: Reactions.THANKS,
  beer: Reactions.BEER,
  none: Reactions.NONE,
};

/** Resolve a caller-supplied reaction (emoji or keyword) to the
 *  zca-js rIcon code. Unknown input falls back to HEART. */
export function reactionIcon(input: unknown): string {
  const raw = String(input ?? "").trim();
  if (!raw) return Reactions.HEART;
  return REACTION_ICONS[raw] ?? REACTION_ICONS[raw.toLowerCase()] ?? Reactions.HEART;
}

/** Bridge configuration, resolved once at boot from env + $DIAS_HOME. */
export interface BridgeConfig {
  diasHome: string;
  stateDir: string;
  credentialsPath: string;
  accessPath: string;
  passiveDir: string;
  instanceIdPath: string;
  port: number;
  welcomeTemplate: string;
  passive: boolean;
  autologin: boolean;
  selfListen: boolean;
  language: string;
  userAgent: string;
}

export function loadConfig(): BridgeConfig {
  const diasHome =
    process.env.DIAS_HOME || path.join(os.homedir(), ".dias");
  const stateDir = path.join(diasHome, "zalo_personal");
  return {
    diasHome,
    stateDir,
    // zca-js credentials ({imei, cookie, userAgent, language}). A
    // different file name than the Python bridge's session.json on
    // purpose: the formats differ and the bridges must not clobber
    // each other's sessions.
    credentialsPath: path.join(stateDir, "credentials.json"),
    accessPath: path.join(stateDir, "access.json"),
    passiveDir: path.join(stateDir, "passive"),
    instanceIdPath: path.join(diasHome, ".zalo_bridge_id"),
    port: Number(process.env.DIAS_ZALO_BRIDGE_PORT || 17890),
    welcomeTemplate:
      process.env.DIAS_ZALO_WELCOME ||
      "Chào mừng {name} đã tham gia nhóm! 🎉",
    passive: process.env.DIAS_ZALO_PASSIVE === "1",
    autologin: process.env.DIAS_ZALO_AUTOLOGIN !== "0",
    // Opt-in: also receive messages this account sends from other
    // devices (zca-js Options.selfListen). Default off — the Python
    // bridge dropped self-messages and Dias does not expect them.
    selfListen: process.env.DIAS_ZALO_SELF_LISTEN === "1",
    language: process.env.DIAS_ZALO_LANGUAGE || "vi",
    userAgent:
      process.env.DIAS_ZALO_USER_AGENT ||
      "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 " +
        "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
  };
}

export function ensureDir(dir: string): void {
  fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
}

export function saveJson0600(file: string, obj: unknown): void {
  ensureDir(path.dirname(file));
  const tmp = `${file}.tmp-${process.pid}`;
  fs.writeFileSync(tmp, JSON.stringify(obj, null, 2), { mode: 0o600 });
  fs.renameSync(tmp, file);
  try {
    fs.chmodSync(file, 0o600);
  } catch {
    // best effort on filesystems without POSIX modes
  }
}

/** Parse a JSON file; null on any error. Untyped by design — JSON in,
 *  unknown shape out; callers validate what they read. */
export function readJson(file: string): any {
  try {
    return JSON.parse(fs.readFileSync(file, "utf8"));
  } catch {
    return null;
  }
}

export function newInstanceId(): string {
  return crypto.randomBytes(16).toString("hex");
}

export function newBridgeToken(): string {
  return crypto.randomBytes(32).toString("hex");
}

/** "user" | "group" | 0 | 1 | "0" | "1" -> { name, type } or null. */
export function parseThreadType(v: unknown): ThreadTypeInfo | null {
  if (v === "user" || v === 0 || v === "0") {
    return { name: "user", type: THREAD_USER };
  }
  if (v === "group" || v === 1 || v === "1") {
    return { name: "group", type: THREAD_GROUP };
  }
  return null;
}

export function validId(v: unknown): v is string {
  return (
    typeof v === "string" &&
    v.length > 0 &&
    v.length <= MAX_ID_LEN &&
    /^[0-9]+$/.test(v)
  );
}

export function validText(v: unknown): v is string {
  return typeof v === "string" && v.length > 0 && v.length <= MAX_TEXT_LEN;
}

/**
 * Resolve a caller-supplied file path and confine it to $DIAS_HOME
 * (same traversal guard as the Python bridge) plus an extension list.
 * Returns the absolute path or null.
 */
export function safePath(
  config: BridgeConfig,
  p: unknown,
  allowedExts?: readonly string[],
): string | null {
  if (typeof p !== "string" || !p) return null;
  const abs = path.resolve(p);
  const home = path.resolve(config.diasHome);
  if (abs !== home && !abs.startsWith(home + path.sep)) return null;
  if (allowedExts) {
    const ext = path.extname(abs).toLowerCase();
    if (!allowedExts.includes(ext)) return null;
  }
  try {
    if (!fs.statSync(abs).isFile()) return null;
  } catch {
    return null;
  }
  return abs;
}

/** JSON-safe deep clone with Buffers/circulars stripped and depth cap. */
export function cloneJsonSafe(value: unknown, depth = 0): unknown {
  if (depth > 4) return "[deep]";
  if (value === null || value === undefined) return value ?? null;
  if (typeof value === "string") {
    return value.length > 2000 ? value.slice(0, 2000) : value;
  }
  if (typeof value === "number" || typeof value === "boolean") return value;
  if (Buffer.isBuffer(value)) return `[buffer ${value.length}B]`;
  if (Array.isArray(value)) {
    return value.slice(0, 100).map((v) => cloneJsonSafe(v, depth + 1));
  }
  if (typeof value === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(value)) {
      if (k === "cookie" || k === "imei") continue; // never echo secrets
      out[k] = cloneJsonSafe(v, depth + 1);
    }
    return out;
  }
  return String(value);
}

/** One mention in zca-js payload form (position/length over the final text). */
export interface ZaloMention {
  pos: number;
  len: number;
  uid: string;
}

/**
 * Build zca-js mentions from Dias's [{uid, name}] list, mirroring the
 * Python bridge: "@name" tags are appended to the text and each
 * mention is { pos, len, uid } over the final string.
 */
export function buildMentions(
  text: string,
  mentions: unknown,
): { text: string; mentions: ZaloMention[] | undefined } {
  if (!Array.isArray(mentions) || mentions.length === 0) {
    return { text, mentions: undefined };
  }
  const parts: Array<{ uid: string; name: string }> = [];
  for (const m of mentions.slice(0, 20)) {
    if (!m || typeof m !== "object") continue;
    const uid = String(m.uid ?? "");
    if (!validId(uid)) continue;
    const name =
      typeof m.name === "string" && m.name.length <= MAX_NAME_LEN
        ? m.name
        : "";
    parts.push({ uid, name });
  }
  if (parts.length === 0) return { text, mentions: undefined };
  let base = text;
  const segs: ZaloMention[] = [];
  for (const p of parts) {
    const tag = "@" + (p.name || p.uid);
    const pos = base.length + (base && !base.endsWith(" ") ? 1 : 0);
    base = base + (base && !base.endsWith(" ") ? " " : "") + tag;
    segs.push({ pos, len: tag.length, uid: p.uid });
  }
  return { text: base, mentions: segs };
}

/** One styled span in zca-js payload form (st: b|i|u|s|c_<hex>). */
export interface ZaloStyle {
  start: number;
  len: number;
  st: string;
}

/**
 * Minimal markdown -> zca-js styles parser for `send-styled`.
 * Supports **bold**, *italic*, __underline__, ~~strike~~ and a
 * standalone `cRRGGBB` colour prefix token at the start of a segment
 * (e.g. "c_db342e text" as produced by zaloclaw clients uses c_HEX —
 * we accept `c_db342e` inline before the styled span).
 * zca-js style entries: { start, len, st } with st in b|i|u|s|c_<hex>.
 */
export function parseStyledText(input: string): {
  msg: string;
  styles: ZaloStyle[] | undefined;
} {
  const markers = [
    { open: "**", close: "**", st: "b" },
    { open: "__", close: "__", st: "u" },
    { open: "~~", close: "~~", st: "s" },
    { open: "*", close: "*", st: "i" },
  ];
  let text = "";
  const styles: ZaloStyle[] = [];
  let i = 0;
  const colorRe = /^c_([0-9a-fA-F]{6})\s+/;
  let pendingColor: string | null = null;
  while (i < input.length) {
    const cm = colorRe.exec(input.slice(i));
    if (cm && text.length >= 0) {
      pendingColor = "c_" + cm[1].toLowerCase();
      i += cm[0].length;
      continue;
    }
    let matched = false;
    for (const mk of markers) {
      if (input.startsWith(mk.open, i)) {
        const end = input.indexOf(mk.close, i + mk.open.length);
        if (end > i + mk.open.length) {
    const inner = input.slice(i + mk.open.length, end);
    const start = text.length;
    text += inner;
    styles.push({ start, len: inner.length, st: mk.st });
          if (pendingColor) {
            styles.push({ start, len: inner.length, st: pendingColor });
            pendingColor = null;
          }
          i = end + mk.close.length;
          matched = true;
          break;
        }
      }
    }
    if (!matched) {
      text += input[i];
      i += 1;
    }
  }
  if (pendingColor && text.length > 0) {
    styles.push({ start: 0, len: text.length, st: pendingColor });
  }
  return { msg: text, styles: styles.length ? styles : undefined };
}

/**
 * Pure-JS image metadata getter for zca-js (avoids the native `sharp`
 * dependency zaloclaw uses). Handles PNG, JPEG, GIF and WebP headers;
 * returns { width, height, size }.
 */
export async function imageMetadataGetter(
  filePath: string,
): Promise<{ width: number; height: number; size: number }> {
  const data = await fs.promises.readFile(filePath);
  const size = data.length;
  let width = 0;
  let height = 0;
  try {
    if (
      data.length > 24 &&
      data[0] === 0x89 &&
      data[1] === 0x50 &&
      data[2] === 0x4e &&
      data[3] === 0x47
    ) {
      // PNG IHDR
      width = data.readUInt32BE(16);
      height = data.readUInt32BE(20);
    } else if (data.length > 10 && data[0] === 0x47 && data[1] === 0x49 && data[2] === 0x46) {
      // GIF logical screen descriptor
      width = data.readUInt16LE(6);
      height = data.readUInt16LE(8);
    } else if (data.length > 3 && data[0] === 0xff && data[1] === 0xd8) {
      // JPEG: scan for SOF0/SOF2
      let off = 2;
      while (off + 9 < data.length) {
        if (data[off] !== 0xff) break;
        const marker = data[off + 1];
        const len = data.readUInt16BE(off + 2);
        if (marker === 0xc0 || marker === 0xc2) {
          height = data.readUInt16BE(off + 5);
          width = data.readUInt16BE(off + 7);
          break;
        }
        off += 2 + len;
      }
    } else if (
      data.length > 30 &&
      data.toString("ascii", 0, 4) === "RIFF" &&
      data.toString("ascii", 8, 12) === "WEBP"
    ) {
      const fmt = data.toString("ascii", 12, 16);
      if (fmt === "VP8 ") {
        width = data.readUInt16LE(26) & 0x3fff;
        height = data.readUInt16LE(28) & 0x3fff;
      } else if (fmt === "VP8L") {
        const b = data.readUInt32LE(21);
        width = (b & 0x3fff) + 1;
        height = ((b >> 14) & 0x3fff) + 1;
      } else if (fmt === "VP8X") {
        width = (data[24] | (data[25] << 8) | (data[26] << 16)) + 1;
        height = (data[27] | (data[28] << 8) | (data[29] << 16)) + 1;
      }
    }
  } catch {
    // fall through with 0x0 — zca-js will still upload the file
  }
  return { width, height, size };
}

const UID_RE = /^\d{5,}$/;

/**
 * Extract a Zalo UID from a QR payload / profile link, mirroring the
 * Python bridge's lookup logic: explicit uid query params first, then
 * the last numeric path segment (zalo.me/<uid>, zalo.me/s/<uid>, ...).
 */
export function extractUidFromZaloLink(input: unknown): string | null {
  if (typeof input !== "string" || !input) return null;
  const trimmed = input.trim();
  if (UID_RE.test(trimmed)) return trimmed;
  let url: URL;
  try {
    url = new URL(trimmed);
  } catch {
    return null;
  }
  for (const key of ["uid", "userId", "user_id", "id"]) {
    const v = url.searchParams.get(key);
    if (v && UID_RE.test(v)) return v;
  }
  const segs = url.pathname.split("/").filter(Boolean);
  for (let i = segs.length - 1; i >= 0; i--) {
    if (UID_RE.test(segs[i])) return segs[i];
  }
  return null;
}

export const sleep = (ms: number): Promise<void> =>
  new Promise((resolve) => setTimeout(resolve, ms));

/** Minimum gap between two outbound Zalo API calls (account safety). */
export const SEND_MIN_GAP_MS = 350;
/** Max threads allowed to have a send in flight at the same time. */
export const SEND_MAX_PARALLEL_THREADS = 4;

/**
 * Outbound send queue: calls are strictly sequential PER THREAD
 * (messages to one conversation can never overtake each other), while
 * different threads may run in parallel up to a small cap. A global
 * minimum gap between call starts keeps the account under Zalo's
 * rate limits. Read-only actions do not go through this queue.
 */
export class SendQueue {
  #tails = new Map<string, Promise<unknown>>();
  #active = 0;
  #waiters: Array<() => void> = [];
  #lastStartAt = 0;
  readonly minGapMs: number;
  readonly maxParallel: number;

  constructor(
    minGapMs: number = SEND_MIN_GAP_MS,
    maxParallel: number = SEND_MAX_PARALLEL_THREADS,
  ) {
    this.minGapMs = minGapMs;
    this.maxParallel = maxParallel;
  }

  async run<T>(threadKey: string, fn: () => Promise<T>): Promise<T> {
    const key = threadKey || "global";
    const prev = this.#tails.get(key) ?? Promise.resolve();
    const result = prev.then(() => this.#gated(fn));
    // Keep the chain alive across failures; callers still see them.
    this.#tails.set(
      key,
      result.then(
        () => undefined,
        () => undefined,
      ),
    );
    return result;
  }

  async #gated<T>(fn: () => Promise<T>): Promise<T> {
    await this.#acquire();
    try {
      const wait = this.minGapMs - (Date.now() - this.#lastStartAt);
      if (wait > 0) await sleep(wait);
      this.#lastStartAt = Date.now();
      return await fn();
    } finally {
      this.#release();
    }
  }

  #acquire(): Promise<void> {
    if (this.#active < this.maxParallel) {
      this.#active += 1;
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      this.#waiters.push(() => {
        this.#active += 1;
        resolve();
      });
    });
  }

  #release(): void {
    this.#active -= 1;
    const next = this.#waiters.shift();
    if (next) next();
  }
}

/** Bounded FIFO queue (drop-oldest), like the Python bridge's caps. */
export class BoundedQueue<T> {
  cap: number;
  items: T[];

  constructor(cap: number) {
    this.cap = cap;
    this.items = [];
  }
  push(item: T): void {
    this.items.push(item);
    if (this.items.length > this.cap) {
      this.items.splice(0, this.items.length - this.cap);
    }
  }
  drain(): T[] {
    const out = this.items;
    this.items = [];
    return out;
  }
  /** Non-destructive copy of the current items (oldest first). */
  snapshot(): T[] {
    return [...this.items];
  }
  get size(): number {
    return this.items.length;
  }
}
