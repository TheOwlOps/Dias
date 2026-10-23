/**
 * Marketplace — the bot-template catalog, modeled exactly on the
 * Grok Bot Marketplace (x.ai/bot/marketplace; see
 * ~/workspace/research_notes/grok-marketplace-study-20261022-2038):
 *
 *   - A curated catalog of whole bot templates, nothing else: no
 *     plugins tab (plugins live in Settings), no skills store.
 *   - Home = a "From Boom Team" featured shelf, then one shelf per
 *     category; a template may appear on several shelves.
 *   - Cards are deliberately thin: avatar, name, "by <author>", and
 *     the short job description. NO ratings, NO reviews, NO install
 *     counts, NO prices on cards — trust comes from the author name
 *     and from reading the listing itself.
 *   - The detail view publishes the FULL instructions verbatim, lists
 *     what is included (skills, tools), and carries the only commerce
 *     field Grok shows: "Price: 0 USD". Add creates an independent
 *     copy of the template as a regular bot (recipe, not a clone —
 *     the backend strips secrets/memory/bindings at publish time).
 *   - No search box: on Grok's catalog, discovery is curation.
 *
 * Data: GET /api/bot-templates (built-in + user-published, merged by
 * the backend); Add = POST /api/bot-templates/{key}/use.
 */
import { useEffect, useMemo, useState } from "react";
import { ArrowLeft, Check, Plus, Store, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { listBotTemplates, useBotTemplate } from "../lib/api";
import type { Bot, BotTemplate } from "../lib/types";
import { BotAvatar } from "./BotAvatar";

type View =
  | { kind: "home" }
  | { kind: "category"; category: string }
  | { kind: "detail"; key: string };

interface Props {
  onClose(): void;
  /** A template was added as a real bot — the parent refreshes the roster. */
  onBotAdded(bot: Bot): void;
}

export function Marketplace({ onClose, onBotAdded }: Props) {
  const { t } = useLanguage();
  const [templates, setTemplates] = useState<BotTemplate[] | null>(null);
  const [view, setView] = useState<View>({ kind: "home" });
  const [addingKey, setAddingKey] = useState<string | null>(null);
  const [addedKeys, setAddedKeys] = useState<ReadonlySet<string>>(new Set());

  useEffect(() => {
    let live = true;
    listBotTemplates()
      .then((list) => {
        if (live) setTemplates(list);
      })
      .catch(() => {
        if (live) setTemplates([]);
      });
    return () => {
      live = false;
    };
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (view.kind !== "home") setView({ kind: "home" });
      else onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [view, onClose]);

  const featured = useMemo(
    () => (templates ?? []).filter((tpl) => tpl.featured),
    [templates],
  );
  const categories = useMemo(() => {
    const seen: string[] = [];
    for (const tpl of templates ?? []) {
      if (tpl.category && !seen.includes(tpl.category)) seen.push(tpl.category);
    }
    return seen;
  }, [templates]);
  const byCategory = (category: string) =>
    (templates ?? []).filter((tpl) => tpl.category === category);
  const detail =
    view.kind === "detail"
      ? (templates ?? []).find((tpl) => tpl.key === view.key) ?? null
      : null;

  const add = async (tpl: BotTemplate) => {
    if (addingKey !== null || addedKeys.has(tpl.key)) return;
    setAddingKey(tpl.key);
    try {
      const bot = await useBotTemplate(tpl.key);
      setAddedKeys((prev) => new Set(prev).add(tpl.key));
      onBotAdded(bot);
    } catch {
      /* leave the button live so the user can retry */
    } finally {
      setAddingKey(null);
    }
  };

  const addButton = (tpl: BotTemplate, large = false, labelKey = "marketplace.add") => {
    const added = addedKeys.has(tpl.key);
    const adding = addingKey === tpl.key;
    return (
      <button
        type="button"
        disabled={added || adding}
        onClick={(e) => {
          e.stopPropagation();
          void add(tpl);
        }}
        className={`inline-flex flex-none items-center gap-1 rounded-full font-semibold transition ${
          large ? "px-5 py-2.5 text-sm" : "px-3.5 py-1.5 text-[13px]"
        } ${
          added
            ? "bg-emerald-500/15 text-emerald-400"
            : "bg-[var(--accent)] text-[var(--bg)] hover:opacity-90 disabled:opacity-60"
        }`}
      >
        {added ? <Check className="h-4 w-4" /> : <Plus className="h-4 w-4" />}
        {adding
          ? t("marketplace.detail.adding")
          : added
            ? t("marketplace.added")
            : t(labelKey)}
      </button>
    );
  };

  const card = (tpl: BotTemplate, withAdd: boolean) => (
    <div
      key={tpl.key}
      role="button"
      tabIndex={0}
      onClick={() => setView({ kind: "detail", key: tpl.key })}
      onKeyDown={(e) => {
        if (e.key === "Enter") setView({ kind: "detail", key: tpl.key });
      }}
      className="flex w-[300px] flex-none cursor-pointer gap-3 rounded-2xl border border-[var(--border)] bg-[var(--panel)] p-4 text-left transition hover:border-[var(--accent)]"
    >
      <BotAvatar
        botId={`template-${tpl.key}`}
        avatarVariant={tpl.avatar_variant}
        color={tpl.avatar_color}
        name={tpl.name}
        size={44}
        status="idle"
        animated={false}
      />
      <span className="min-w-0 flex-1">
        <span className="block truncate text-sm font-semibold text-[var(--text)]">
          {tpl.name}
          <span className="ml-1.5 font-normal text-[var(--muted)]">
            {t("marketplace.by")} {tpl.author}
          </span>
        </span>
        <span className="mt-1 line-clamp-3 block text-[13px] leading-snug text-[var(--muted)]">
          {tpl.description}
        </span>
        {withAdd && <span className="mt-3 block">{addButton(tpl)}</span>}
      </span>
    </div>
  );

  const shelf = (title: string, items: BotTemplate[], category?: string) =>
    items.length === 0 ? null : (
      <section key={title} className="mt-8">
        <div className="mb-3 flex items-baseline justify-between">
          <h2 className="text-base font-semibold text-[var(--text)]">{title}</h2>
          {category && (
            <button
              type="button"
              onClick={() => setView({ kind: "category", category })}
              className="text-[13px] font-medium text-[var(--accent)] hover:underline"
            >
              {t("marketplace.viewAll")}
            </button>
          )}
        </div>
        <div className="flex gap-3 overflow-x-auto pb-2">
          {items.map((tpl) => card(tpl, false))}
        </div>
      </section>
    );

  return (
    <div
      className="fixed inset-0 z-50 flex items-stretch justify-center bg-black/60 p-4 sm:items-center"
      role="dialog"
      aria-modal="true"
      aria-label={t("marketplace.title")}
      onClick={onClose}
    >
      <div
        className="marketplace-dialog flex max-h-full w-full flex-col overflow-hidden rounded-3xl border border-[var(--border)] bg-[var(--bg)] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 border-b border-[var(--border)] px-6 py-4">
          {view.kind !== "home" ? (
            <button
              type="button"
              onClick={() => setView({ kind: "home" })}
              aria-label={t("marketplace.detail.back")}
              className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--panel)] hover:text-[var(--text)]"
            >
              <ArrowLeft className="h-5 w-5" />
            </button>
          ) : (
            <Store className="h-5 w-5 text-[var(--accent)]" aria-hidden="true" />
          )}
          <h1 className="flex-1 truncate text-lg font-semibold text-[var(--text)]">
            {view.kind === "detail"
              ? (detail?.name ?? t("marketplace.title"))
              : view.kind === "category"
                ? view.category
                : t("marketplace.title")}
          </h1>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("marketplace.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--panel)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-8">
          {templates === null && (
            <p className="py-16 text-center text-sm text-[var(--muted)]">
              {t("marketplace.loading")}
            </p>
          )}

          {templates !== null && templates.length === 0 && (
            <div className="py-16 text-center">
              <p className="text-sm font-medium text-[var(--text)]">
                {t("marketplace.catalogEmpty")}
              </p>
              <p className="mt-1 text-[13px] text-[var(--muted)]">
                {t("marketplace.catalogEmptyHint")}
              </p>
            </div>
          )}

          {templates !== null && view.kind === "home" && (
            <>
              {shelf(t("marketplace.fromTeam"), featured)}
              {categories.map((category) =>
                shelf(category, byCategory(category), category),
              )}
            </>
          )}

          {templates !== null && view.kind === "category" && (
            <div className="mt-6 flex flex-wrap gap-3">
              {byCategory(view.category).map((tpl) => card(tpl, true))}
            </div>
          )}

          {templates !== null && view.kind === "detail" && detail && (
            <article className="mx-auto mt-6 max-w-2xl">
              <div className="flex items-start gap-4">
                <BotAvatar
                  botId={`template-${detail.key}`}
                  avatarVariant={detail.avatar_variant}
                  color={detail.avatar_color}
                  name={detail.name}
                  size={56}
                  status="idle"
                  animated={false}
                />
                <div className="min-w-0 flex-1">
                  <h2 className="text-xl font-semibold text-[var(--text)]">
                    {detail.name}
                    <span className="ml-2 text-sm font-normal text-[var(--muted)]">
                      {t("marketplace.by")} {detail.author}
                    </span>
                  </h2>
                  <p className="mt-1 text-sm leading-relaxed text-[var(--muted)]">
                    {detail.description}
                  </p>
                </div>
                {addButton(detail, true, "marketplace.detail.addBot")}
              </div>

              {addedKeys.has(detail.key) && (
                <p className="mt-4 rounded-xl bg-emerald-500/10 px-4 py-2.5 text-[13px] text-emerald-400">
                  {t("marketplace.detail.addedOk")}
                </p>
              )}

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.instructions")}
              </h3>
              <div className="mt-2 whitespace-pre-wrap rounded-2xl border border-[var(--border)] bg-[var(--panel)] p-4 text-sm leading-relaxed text-[var(--text)]">
                {detail.instructions}
              </div>

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.skills")}
              </h3>
              <div className="mt-2 flex flex-wrap gap-1.5">
                {detail.skill_names.length === 0 ? (
                  <span className="text-sm text-[var(--muted)]">
                    {t("marketplace.detail.noSkills")}
                  </span>
                ) : (
                  detail.skill_names.map((s) => (
                    <span
                      key={s}
                      className="rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)]"
                    >
                      {s}
                    </span>
                  ))
                )}
              </div>

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.tools")}
              </h3>
              <div className="mt-2 flex flex-wrap gap-1.5">
                {detail.allowed_tools.length === 0 ? (
                  <span className="text-sm text-[var(--muted)]">
                    {t("marketplace.detail.noTools")}
                  </span>
                ) : (
                  detail.allowed_tools.map((tool) => (
                    <span
                      key={tool}
                      className="rounded-full border border-[var(--border)] px-2.5 py-1 font-mono text-xs text-[var(--text)]"
                    >
                      {tool}
                    </span>
                  ))
                )}
              </div>

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.additionalDetails")}
              </h3>
              <p className="mt-2 text-sm text-[var(--text)]">
                {t("marketplace.detail.priceFree")}
              </p>
            </article>
          )}
        </div>
      </div>
    </div>
  );
}
