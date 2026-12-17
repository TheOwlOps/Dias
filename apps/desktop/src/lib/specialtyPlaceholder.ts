/**
 * Specialty-scoped composer placeholders (Phase 2 — P2.13).
 *
 * A brand-new bot's composer placeholder is ONE example-shaped
 * sentence drawn from its template's specialty ("Tìm một chiếc …
 * dưới 5 triệu — so sánh ít nhất 3 lựa chọn kèm giá…"), never "Ask
 * anything", never a greeting, never a feature list. It shows only
 * while the chat has no history and the input is empty.
 *
 * Resolution: bots carry no template key on the wire, so the link is
 * recovered by matching the bot against the template catalog —
 * creating a bot from a template copies its system prompt (and
 * name/description) verbatim, so an exact prompt match identifies
 * builtins reliably; name+description is the fallback for a bot whose
 * prompt was lightly edited at creation. Unmatched bots (custom,
 * edited) fall back to the generic rotating placeholders — no fake
 * specialty is invented for them.
 */
import type { Bot, BotTemplate } from "./types";

/** Builtin template keys that have a `tplph.<key>` locale string. */
const KNOWN_TEMPLATE_KEYS: ReadonlySet<string> = new Set([
  "coder",
  "researcher",
  "writer",
  "translator",
  "email",
  "devops",
  "reviewer",
  "tester",
  "media",
  "assistant",
  "shopper",
  "tech-lead",
]);

/** The builtin template key a bot was created from, when recoverable. */
export function templateKeyForBot(
  bot: Bot,
  templates: readonly BotTemplate[],
): string | null {
  const prompt = bot.system_prompt?.trim();
  if (prompt) {
    const byPrompt = templates.find(
      (tp) => KNOWN_TEMPLATE_KEYS.has(tp.key) && tp.system_prompt?.trim() === prompt,
    );
    if (byPrompt) return byPrompt.key;
  }
  const byNameDesc = templates.find(
    (tp) =>
      KNOWN_TEMPLATE_KEYS.has(tp.key) &&
      tp.name === bot.name &&
      tp.description === bot.description,
  );
  return byNameDesc?.key ?? null;
}

/** The `tplph.*` locale key for the bot's specialty placeholder. */
export function specialtyPlaceholderKey(
  bot: Bot,
  templates: readonly BotTemplate[],
): string | null {
  const key = templateKeyForBot(bot, templates);
  return key ? `tplph.${key}` : null;
}
