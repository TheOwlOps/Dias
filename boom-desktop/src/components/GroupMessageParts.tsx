/**
 * GroupMessageParts — rich rendering + mention autocomplete for group chat.
 *
 * - `getMentionQuery`: detect an `@query` being typed before the caret.
 * - `MentionDropdown`: Grok/Discord-style autocomplete popup listing group
 *   members filtered by the query. Keyboard navigable.
 * - `GroupMessageBody`: renders message text with `@name` mention pills and
 *   `> ` blockquote lines (reply quotes) styled.
 */
import { useEffect, useRef } from "react";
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
 * Build a mention-matching regex for the given members, longest name
 * first so "@ala list" wins over "@ala".
 */
function mentionRegex(members: BotRef[]): RegExp | null {
  if (members.length === 0) return null;
  const sorted = [...members].sort((a, b) => b.name.length - a.name.length);
  const alt = sorted.map((m) => escapeRegExp(m.name)).join("|");
  if (!alt) return null;
  // Boundary: start/whitespace/open-punct before; whitespace, punctuation
  // or end after. No lookbehind (Safari-safe); the prefix char is captured.
  return new RegExp(`(^|[\\s(\\["'@])@(${alt})(?=[\\s.,!?;:)"'\\]}]|$)`, "giu");
}

export interface MentionToken {
  type: "text" | "mention";
  text: string;
  member?: BotRef;
}

/** Split text into plain / @mention tokens. */
export function tokenizeMentions(text: string, members: BotRef[]): MentionToken[] {
  const re = mentionRegex(members);
  if (!re) return [{ type: "text", text }];
  const byName = new Map(members.map((m) => [m.name.toLowerCase(), m]));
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

/** Render text with @mention pills highlighted. */
export function RichText({ text, members }: { text: string; members: BotRef[] }) {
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
}

/**
 * Message body: `> ` quote lines render as a quote block, everything else
 * as rich text with mention pills.
 */
export function GroupMessageBody({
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
}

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
