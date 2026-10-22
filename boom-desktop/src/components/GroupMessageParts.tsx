/**
 * GroupMessageParts — rich rendering + mention autocomplete for group chat.
 *
 * - `getMentionQuery`: detect an `@query` being typed before the caret.
 * - `MentionDropdown`: Grok/Discord-style autocomplete popup listing group
 *   members filtered by the query. Keyboard navigable.
 * - `GroupMessageBody`: renders message text with `@name` mention pills and
 *   `> ` blockquote lines (reply quotes) styled.
 */
import { memo, useEffect, useRef } from "react";
import { Check } from "lucide-react";
import ReactMarkdown from "react-markdown";
import remarkGfm from "remark-gfm";
import type { BotRef } from "../lib/botGroups";
import { BotAvatar } from "./BotAvatar";
import { PageLinkCards } from "./PageCard";
import { mdComponents } from "./MessageParts";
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
          <span key={i} className="tc-mention" title={t.member.name}>
            @{t.member.name}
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
  const lines = text.split("\n");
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
          <blockquote key={i} className="tc-quote">
            {b.lines.map((l, j) => (
              <div key={j}>
                <RichText text={l} members={members} />
              </div>
            ))}
          </blockquote>
        ) : markdown ? (
          <div key={i} className="tc-md">
            <ReactMarkdown remarkPlugins={[remarkGfm]} components={mdComponents}>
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
  const q = query.trim().toLowerCase();
  const filtered = q
    ? members.filter((m) => m.name.toLowerCase().includes(q))
    : members;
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
    // No visible dropdown, but keep an (empty) live region mounted so
    // the empty state has a status node instead of a bare `null`. It
    // carries no text yet: en.json has no "no matching bots" key and a
    // new string must not be hardcoded — see REPORT-a11y-mention.md.
    // `sr-only` is absolutely positioned at 1px, so this adds no box,
    // no flow height and no layout shift inside `.tc-input-wrap`.
    return <span className="sr-only" role="status" />;
  }

  const titleId = `${listboxId}-title`;

  return (
    <>
      {/* Live-region announcement for the open picker. There is no
          i18n key for a suggestion count yet, so this announces the
          existing picker label rather than a hardcoded count string —
          see REPORT-a11y-mention.md for the key that is still needed. */}
      <span className="sr-only" role="status">
        {t("group.mentionABot")}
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
