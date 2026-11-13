/**
 * GroupMessageParts — rich rendering + mention autocomplete for group chat.
 *
 * - `getMentionQuery`: detect an `@query` being typed before the caret.
 * - `MentionDropdown`: Grok/Discord-style autocomplete popup listing group
 *   members filtered by the query. Keyboard navigable.
 * - `GroupMessageBody`: renders message text with `@name` mention pills and
 *   `> ` blockquote lines (reply quotes) styled.
 */
import { memo, useEffect, useMemo, useRef } from "react";
import { Check } from "lucide-react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import type { BotRef, GroupMessage } from "../lib/botGroups";
import type { MessageAttachment, PlanStep } from "../lib/types";
import { BotAvatar } from "./BotAvatar";
import { PageLinkCards } from "./PageCard";
import { mdComponents } from "./MessageParts";
import { isAudioAttachment, VoiceMemoPlayer } from "./VoiceMemoPlayer";
import { useLanguage } from "../lib/language";

/** Quick-pick emojis for message reactions (Grok/Discord style). */
export const QUICK_EMOJIS = ["👍", "❤️", "😂", "😮", "😢", "🎉"] as const;

/**
 * If the user is typing `@query` right before `caret` in `value`, return
 * the query and the index where the `@` starts. Otherwise null.
 * The `@` must sit at the start or after whitespace / opening punctuation
 * (so `bob@mail.com` never triggers).
 */
export function getMentionQuery(
  value: string,
  caret: number,
): { query: string; start: number } | null {
  const before = value.slice(0, caret);
  // The query may be EMPTY: a bare "@" already opens the picker
  // (Discord/Grok behavior) — requiring a letter first made typing
  // "@" look dead.
  const m = /(?:^|[\s(\["'])@([\p{L}\p{N}_-][\p{L}\p{N}\s_-]*)?$/u.exec(before);
  if (!m) return null;
  const query = m[1] ?? "";
  const atStart = before.length - query.length - 1;
  return { query, start: atStart };
}

/** Escape regex metacharacters in a bot name. */
function escapeRegExp(s: string): string {
  return s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Everything derived from a `members` array that mention matching
 * needs: the regex source (names escaped, longest first so "@ala list"
 * wins over "@ala") and the case-insensitive name -> member lookup.
 *
 * Building these used to happen on EVERY `tokenizeMentions` call —
 * i.e. once per rendered line of every message in the list, on every
 * keystroke / stream frame that re-rendered the list. They are now
 * built once per `members` array and cached at module level.
 *
 * The cache is a WeakMap keyed by the array reference itself:
 * `GroupChatView` derives `members` with `useMemo`, so one array
 * serves the whole list and stays identical across re-renders until
 * the roster actually changes (a new array simply misses the cache
 * and builds a fresh entry; the old entry is GC'd with its array).
 * This assumes callers treat the array as immutable — the same
 * assumption `useMemo`/`React.memo` already make everywhere here.
 * Mutating an array in place would keep serving its cached pattern,
 * exactly as a mutated memo prop would keep serving stale output.
 *
 * The cached values replicate the previous per-call construction
 * byte-for-byte, duplicate names included: `byName` is built from
 * `members` in its original order, so for two members whose names
 * lowercase to the same key the LAST one in the array wins, just as
 * `new Map(members.map(...))` behaved before.
 */
interface MentionPattern {
  /** Regex source string (no flags); see `mentionRegex` for why a
   * fresh `RegExp` is constructed from it on every call. */
  source: string;
  byName: Map<string, BotRef>;
}

const mentionPatternCache = new WeakMap<BotRef[], MentionPattern | null>();

function mentionPattern(members: BotRef[]): MentionPattern | null {
  if (mentionPatternCache.has(members)) {
    return mentionPatternCache.get(members) ?? null;
  }
  let pattern: MentionPattern | null = null;
  if (members.length > 0) {
    const sorted = [...members].sort((a, b) => b.name.length - a.name.length);
    const alt = sorted.map((m) => escapeRegExp(m.name)).join("|");
    if (alt) {
      pattern = {
        // Boundary: start/whitespace/open-punct before; whitespace,
        // punctuation or end after. No lookbehind (Safari-safe); the
        // prefix char is captured.
        source: `(^|[\\s(\\["'@])@(${alt})(?=[\\s.,!?;:)"'\\]}]|$)`,
        byName: new Map(members.map((m) => [m.name.toLowerCase(), m])),
      };
    }
  }
  mentionPatternCache.set(members, pattern);
  return pattern;
}

/**
 * Build a mention-matching regex for the given members, longest name
 * first so "@ala list" wins over "@ala".
 *
 * Deliberately returns a FRESH `RegExp` on every call, built from the
 * cached pattern source: a global regex carries mutable `lastIndex`,
 * and callers drive the returned regex with both `matchAll` and
 * `exec`, so handing out one shared instance would let one caller's
 * progress corrupt another's match. The expensive parts (sorting,
 * escaping, joining, the `byName` map) are what the cache saves —
 * `new RegExp(source, "giu")` from a ready source is the cheap part.
 */
function mentionRegex(members: BotRef[]): RegExp | null {
  const pattern = mentionPattern(members);
  if (!pattern) return null;
  return new RegExp(pattern.source, "giu");
}

export interface MentionToken {
  type: "text" | "mention";
  text: string;
  member?: BotRef;
}

/** Split text into plain / @mention tokens. */
export function tokenizeMentions(text: string, members: BotRef[]): MentionToken[] {
  const pattern = mentionPattern(members);
  if (!pattern) return [{ type: "text", text }];
  // Fresh instance per call (see `mentionRegex`): a shared global
  // regex would leak `lastIndex` between overlapping tokenizations.
  const re = new RegExp(pattern.source, "giu");
  const byName = pattern.byName;
  const tokens: MentionToken[] = [];
  let last = 0;
  for (const m of text.matchAll(re)) {
    const full = m[0];
    const prefix = m[1];
    const name = m[2];
    const idx = m.index ?? 0;
    if (idx > last) tokens.push({ type: "text", text: text.slice(last, idx) });
    if (prefix) tokens.push({ type: "text", text: prefix });
    const member = byName.get(name.toLowerCase());
    if (member) {
      tokens.push({ type: "mention", text: `@${member.name}`, member });
    } else {
      tokens.push({ type: "text", text: `@${name}` });
    }
    last = idx + full.length;
  }
  if (last < text.length) tokens.push({ type: "text", text: text.slice(last) });
  return tokens.filter((t) => t.text.length > 0);
}

/**
 * Render text with @mention pills highlighted.
 *
 * `React.memo`: props are per-message data — `text` is a string and
 * `members` is the list-wide `useMemo` array from `GroupChatView` —
 * so an unchanged line skips re-tokenizing and re-rendering when a
 * sibling message streams in or the composer re-renders the view.
 * The component uses no hooks/context, so memo changes nothing else.
 */
export const RichText = memo(function RichText({
  text,
  members,
}: {
  text: string;
  members: BotRef[];
}) {
  const tokens = tokenizeMentions(text, members);
  return (
    <>
      {tokens.map((t, i) =>
        t.type === "mention" && t.member ? (
          <span key={i} className="group-mention" title={t.member.name}>
            <BotAvatar
              botId={t.member.id}
              avatarVariant={t.member.avatar_variant}
              color={t.member.avatar_color ?? undefined}
              name={t.member.name}
              emoji={t.member.avatar_emoji}
              size={14}
            />
            {t.member.name}
          </span>
        ) : (
          <span key={i}>{t.text}</span>
        ),
      )}
    </>
  );
});

/**
 * Message body: `> ` quote lines render as a quote block, everything else
 * as rich text with mention pills.
 *
 * `React.memo`: one instance per message in the list, called (in
 * `GroupChatView`) with that message's `text`, the shared `useMemo`
 * `members` array and a per-message `markdown` boolean — all stable
 * for a completed message, so it (and its markdown parse / per-line
 * tokenization) is skipped on re-renders driven by other messages
 * streaming or by composer keystrokes. The one message whose `text`
 * is actively streaming still re-renders, as it must. No hooks or
 * context are used here (`PageLinkCards` is likewise a pure function
 * of `text`), so memoizing the wrapper changes no behaviour.
 */
/**
 * Remark plugin: turn @Member mentions in markdown text nodes into
 * links with a `#mention:<botId>` href, which the components override
 * in GroupMessageBody renders as an avatar pill (Grok Bot style).
 * Code spans are not text nodes, so they are never rewritten, and
 * existing links keep their subtrees untouched.
 */
function mentionRemarkPlugin(members: BotRef[]) {
  return () => (tree: unknown) => {
    const walk = (node: { children?: unknown[] }) => {
      if (!Array.isArray(node.children)) return;
      const out: unknown[] = [];
      for (const child of node.children as Array<Record<string, unknown>>) {
        if (child?.type === "text" && typeof child.value === "string") {
          for (const tok of tokenizeMentions(child.value as string, members)) {
            if (tok.type === "mention" && tok.member) {
              out.push({
                type: "link",
                url: `#mention:${tok.member.id}`,
                children: [{ type: "text", value: tok.member.name }],
              });
            } else if (tok.text) {
              out.push({ type: "text", value: tok.text });
            }
          }
        } else {
          if (child?.type !== "link") {
            walk(child as { children?: unknown[] });
          }
          out.push(child);
        }
      }
      node.children = out;
    };
    walk(tree as { children?: unknown[] });
  };
}

/**
 * Voice memos attached to a group message, rendered as inline
 * players above the message body — the group counterpart of the
 * players the 1:1 bubble renders in MessageParts. Only audio
 * attachments render here; images ride the message's `images`
 * field and other files are not group-renderable yet.
 */
export function GroupVoiceMemos({
  attachments,
}: {
  attachments?: MessageAttachment[];
}) {
  const audio = (attachments ?? []).filter(isAudioAttachment);
  if (audio.length === 0) return null;
  return (
    <>
      {audio.map((att, i) => (
        <VoiceMemoPlayer key={`${att.name}-${i}`} attachment={att} />
      ))}
    </>
  );
}

export const GroupMessageBody = memo(function GroupMessageBody({
  text,
  members,
  markdown = false,
}: {
  text: string;
  members: BotRef[];
  /** Bot replies render full markdown (bold, lists, code, rules) with the
   * same component overrides as 1:1 chat; user text keeps the lightweight
   * mention/quote renderer. */
  markdown?: boolean;
}) {
  // [HANDOFF:@bot] is wire protocol between bots, not conversation —
  // the handoff already renders as its own timeline row, so the raw
  // marker never shows in a message body (the sentence after it
  // stays: it reads as the chief's own instruction).
  const cleanText = text.replace(/\[HANDOFF:@[^\]]+\]\s*/g, "");
  const remarkPlugins = useMemo(
    () => [remarkGfm, mentionRemarkPlugin(members)],
    [members],
  );
  const components = useMemo(
    () => ({
      ...mdComponents,
      a({ href, children }: { href?: string; children?: React.ReactNode }) {
        if (href?.startsWith("#mention:")) {
          const m = members.find((x) => x.id === href.slice("#mention:".length));
          if (m) {
            return (
              <span className="group-mention" title={m.name}>
                <BotAvatar
                  botId={m.id}
                  avatarVariant={m.avatar_variant}
                  color={m.avatar_color ?? undefined}
                  name={m.name}
                  emoji={m.avatar_emoji}
                  size={14}
                />
                {m.name}
              </span>
            );
          }
        }
        return (
          <a href={href} target="_blank" rel="noopener noreferrer" style={{ color: "var(--link, #5ea2ff)" }}>
            {children}
          </a>
        );
      },
    }),
    [members],
  );
  const lines = cleanText.split("\n");
  const blocks: Array<{ type: "quote" | "text"; lines: string[] }> = [];
  for (const line of lines) {
    if (/^>\s?/.test(line)) {
      const content = line.replace(/^>\s?/, "");
      const lastBlock = blocks[blocks.length - 1];
      if (lastBlock && lastBlock.type === "quote") lastBlock.lines.push(content);
      else blocks.push({ type: "quote", lines: [content] });
    } else {
      const lastBlock = blocks[blocks.length - 1];
      if (lastBlock && lastBlock.type === "text") lastBlock.lines.push(line);
      else blocks.push({ type: "text", lines: [line] });
    }
  }
  return (
    <>
      {blocks.map((b, i) =>
        b.type === "quote" ? (
          <blockquote key={i} className="group-quote">
            {b.lines.map((l, j) => (
              <div key={j}>
                <RichText text={l} members={members} />
              </div>
            ))}
          </blockquote>
        ) : markdown ? (
          <div key={i} className="gc-md">
            <ReactMarkdown remarkPlugins={remarkPlugins} components={components}>
              {b.lines.join("\n")}
            </ReactMarkdown>
          </div>
        ) : (
          <div key={i}>
            {b.lines.map((l, j) => (
              <span key={j}>
                {j > 0 && <br />}
                <RichText text={l} members={members} />
              </span>
            ))}
          </div>
        ),
      )}
      <PageLinkCards text={text} />
    </>
  );
});

/* ------------------------------------------------------------------ */
/* Persisted stream extras (plan / thought / narration)                */
/* ------------------------------------------------------------------ */

/**
 * The persisted stream fields of a group message: the turn's plan
 * steps, the tail of its reasoning and its sealed narration segments.
 *
 * Declared as an intersection with `GroupMessage` (rather than read off
 * `GroupMessage` directly) so this file compiles whether or not the
 * `streamfe-lib` slice that adds these fields to `GroupMessage` has
 * landed yet: every field is optional, so a plain `GroupMessage` is
 * assignable either way, and after that slice lands the intersection
 * is the same shape the parser produces.
 */
export interface GroupStreamExtrasFields {
  /** Plan steps of the turn that produced this message (persisted). */
  plan?: PlanStep[];
  /** Tail of the bot's reasoning for this turn (persisted). */
  thought?: string;
  /** Sealed pre-tool narration segments of this turn (persisted). */
  narration?: string;
}

/**
 * Status glyph for one plan step, mirroring the live stream bubble in
 * `GroupChatView` (done "✓" / in_progress "▸" / everything else "·")
 * and adding the branch that bubble's inline map swallows: a `blocked`
 * step shows "⊘" instead of collapsing into the pending dot.
 */
export function planStepGlyph(status: PlanStep["status"]): string {
  switch (status) {
    case "done":
      return "✓";
    case "in_progress":
      return "▸";
    case "blocked":
      return "⊘";
    default:
      return "·";
  }
}

/**
 * The plan / thought / narration blocks of a message that has already
 * been persisted, rendered above its body (the render slice in
 * `GroupChatView` mounts this inside the document `.gc-bubble`, just before
 * `GroupMessageBody`).
 *
 * Markup deliberately reuses the live stream bubble's classes
 * (`gc-stream-plan`, `gc-stream-thought`, `gc-stream-narration`) in the
 * same order — plan → thought → narration → text — so a turn keeps the
 * exact same layout when the streaming bubble is replaced by the
 * persisted message. Thought reuses `.gc-stream-thought`, whose CSS is
 * tail-anchored, so a persisted thought tail shows its newest lines
 * just like the live one.
 *
 * `React.memo`: same reasoning as `GroupMessageBody` — one instance per
 * completed message, whose props are immutable once persisted, so list
 * re-renders driven by streaming siblings or composer keystrokes skip
 * it entirely. Renders nothing when the message carries no stream
 * fields (every message persisted before the backend stored them).
 */
export const GroupMessageStreamExtras = memo(function GroupMessageStreamExtras({
  message,
}: {
  message: GroupMessage & GroupStreamExtrasFields;
}) {
  const { thought, narration } = message;
  // The plan is an execution trace, not conversation — a sealed
  // message keeps only the bot's own words (thought + narration),
  // matching the live bubble (Son's no-log call, 2026-10-23).
  if (!thought && !narration) return null;
  return (
    <>
      {thought && (
        <div className="gc-stream-thought">{thought.replace(/\[HANDOFF:@[^\]]+\]\s*/g, "")}</div>
      )}
      {narration && (
        <div className="gc-stream-narration">{narration.replace(/\[HANDOFF:@[^\]]+\]\s*/g, "")}</div>
      )}
    </>
  );
});

/* ------------------------------------------------------------------ */
/* Shared mention helpers (composer)                                   */
/* ------------------------------------------------------------------ */

/**
 * Single source of truth for filtering mention candidates by query.
 * Mirrors the inline filter in `MentionDropdown` below exactly: the
 * query is trimmed + lowercased, an empty query returns `members`
 * itself (same array reference, as the dropdown does today), and a
 * non-empty query keeps members whose lowercased name contains it.
 */
export function filterMentionMembers(members: BotRef[], query: string): BotRef[] {
  const q = query.trim().toLowerCase();
  return q ? members.filter((m) => m.name.toLowerCase().includes(q)) : members;
}

/**
 * Clamp a mention highlight index into `[0, length - 1]`.
 * An empty (or non-positive-length) list has no selectable row, so the
 * only safe index is 0; NaN / negative indexes also collapse to 0.
 */
export function clampMentionIndex(index: number, length: number): number {
  if (!(length > 0) || Number.isNaN(index)) return 0;
  return Math.min(Math.max(index, 0), length - 1);
}

/**
 * Remove the FIRST occurrence of `@<member.name>` from `text`, using
 * the same boundaries as `tokenizeMentions`: the match is built by
 * `mentionRegex([member])`, so the member's full name is matched as
 * one longest unit (removing `Ala List` never clips it to `@Ala`) and
 * an `@` inside a word (e.g. an email) never counts. The separator
 * char captured before the `@` is kept, and at most one space right
 * after the removed mention is consumed so the sentence is not left
 * with a double space. No occurrence -> `text` unchanged.
 */
export function removeMentionOccurrence(text: string, member: BotRef): string {
  const re = mentionRegex([member]);
  if (!re) return text;
  const m = re.exec(text);
  if (!m) return text;
  const idx = m.index ?? 0;
  const start = idx + m[1].length;
  let end = idx + m[0].length;
  if (text[end] === " ") end += 1;
  return text.slice(0, start) + text.slice(end);
}

/* ------------------------------------------------------------------ */
/* Mention autocomplete dropdown                                       */
/* ------------------------------------------------------------------ */

export interface MentionDropdownProps {
  members: BotRef[];
  query: string;
  selectedIndex: number;
  chiefId?: string | null;
  /** Stable listbox id; the composer textarea points at it via
   * `aria-controls` and at the active option via `aria-activedescendant`.
   * Defaults to the id the group composer wires up. */
  listboxId?: string;
  onSelect(member: BotRef): void;
  onHover(index: number): void;
}

export function MentionDropdown({
  members,
  query,
  selectedIndex,
  chiefId,
  listboxId = "group-mention-listbox",
  onSelect,
  onHover,
}: MentionDropdownProps) {
  const { t } = useLanguage();
  const listRef = useRef<HTMLDivElement>(null);
  const filtered = filterMentionMembers(members, query);
  // The caller owns `selectedIndex`, which can point past the end once
  // the query narrows the list (or before the start). Clamp it here and
  // use the clamped value everywhere so the visual highlight, the
  // `aria-selected` option and the option the textarea would reference
  // via `aria-activedescendant` never disagree.
  const effectiveIndex =
    filtered.length === 0
      ? -1
      : Math.min(Math.max(selectedIndex, 0), filtered.length - 1);

  useEffect(() => {
    // Keep the highlighted row visible.
    listRef.current
      ?.querySelector(`[data-idx="${effectiveIndex}"]`)
      ?.scrollIntoView({ block: "nearest" });
  }, [effectiveIndex]);

  if (filtered.length === 0) {
    // No visible dropdown, but keep a live region mounted so the empty
    // state announces itself instead of a bare `null`. `sr-only` is
    // absolutely positioned at 1px, so this adds no box, no flow height
    // and no layout shift inside `.tc-input-wrap`.
    return (
      <span className="sr-only" role="status">
        {t("group.mentionNoResults")}
      </span>
    );
  }

  const titleId = `${listboxId}-title`;

  return (
    <>
      {/* Live-region announcement for the open picker: how many
          suggestions are available right now. */}
      <span className="sr-only" role="status">
        {t("group.mentionResultsCount").replace("{count}", String(filtered.length))}
      </span>
      <div
        ref={listRef}
        id={listboxId}
        role="listbox"
        aria-labelledby={titleId}
        className="tc-mention-dropdown"
      >
        <div id={titleId} className="tc-mention-dropdown-title">
          {t("group.mentionABot")}
        </div>
        <div className="tc-mention-dropdown-list">
          {filtered.map((m, i) => (
            <button
              key={m.id}
              id={`${listboxId}-option-${m.id}`}
              type="button"
              role="option"
              // The textarea keeps focus (combobox pattern); options
              // are reachable through it, not through the Tab order.
              tabIndex={-1}
              aria-selected={i === effectiveIndex}
              data-idx={i}
              className={`tc-mention-item${i === effectiveIndex ? " active" : ""}`}
              onMouseDown={(e) => {
                // Select on mousedown so the textarea doesn't lose focus first.
                e.preventDefault();
                onSelect(m);
              }}
              onMouseEnter={() => onHover(i)}
            >
              <span aria-hidden="true">
                <BotAvatar botId={m.id} avatarVariant={m.avatar_variant} color={m.avatar_color ?? undefined} name={m.name} emoji={m.avatar_emoji} size={28} status="idle" />
              </span>
              <span className="tc-mention-item-name">{m.name}</span>
              {chiefId === m.id && <span className="tc-mention-item-chief">{t("group.chief")}</span>}
              {i === effectiveIndex && (
                <Check size={14} className="tc-mention-item-check" aria-hidden="true" />
              )}
            </button>
          ))}
        </div>
        <div className="tc-mention-dropdown-hint">
          <kbd>↑</kbd>
          <kbd>↓</kbd> {t("group.navigate")} · <kbd>↵</kbd> {t("group.select")} · <kbd>esc</kbd> {t("group.close")}
        </div>
      </div>
    </>
  );
}

/* ------------------------------------------------------------------ */
/* Coordination rows (Wave 2)                                          */
/* ------------------------------------------------------------------ */

/**
 * Parse a live handoff notice into its route. Core emits the SSE
 * `handoff` phase with detail `"{from} -> {to}"` (bot_groups.rs), and
 * GroupChatView persists that event client-side as a system message
 * whose text is `"🤝 {from} -> {to}"`. Anything else returns null —
 * no other system text is ever dressed up as coordination.
 */
export function parseHandoffNotice(text: string): { from: string; to: string } | null {
  const m = /^🤝\s*(.+?)\s*->\s*(.+)$/.exec(text.trim());
  if (!m) return null;
  const from = m[1].trim();
  const to = m[2].trim();
  return from && to ? { from, to } : null;
}

/**
 * True when a persisted group message IS inter-bot coordination
 * traffic: a bot-to-bot DM record (`__dm__` marker or its persisted
 * `dm_id`) or a live handoff notice (system row carrying the 🤝
 * route). Sourced only from records that already exist — the unread
 * machinery's coordination divider and relay pill key off this.
 */
export function isCoordinationMessage(m: {
  bot_id: string;
  dm_id?: string;
  text: string;
}): boolean {
  if (m.bot_id === "__dm__" || m.dm_id) return true;
  if (m.bot_id === "system") return parseHandoffNotice(m.text) !== null;
  return false;
}
