/**
 * Marketplace — the bot-template catalog modal, Grok Bot style
 * (GROK_CLONE_SPEC.md, "Marketplace"):
 *
 *   - One modal (~860px, radius 24): header with title + close, a
 *     search input, a category chips row (All / Featured / one chip
 *     per category from the template data), and a 2–3 column card
 *     grid. Templates ONLY — no Plugins/MCP tabs or tool surfaces
 *     (standing exclusion; plugins live in Settings).
 *   - Cards stay deliberately thin: blob avatar, name, "by
 *     <author>", a 2-line description, and a footer with the
 *     category label + an Add button (black pill; after a successful
 *     add it becomes a disabled "Added" state with a check). NO
 *     ratings, NO reviews, NO prices on cards — install counts stay
 *     off the cards exactly as before.
 *   - Clicking a card opens the detail view, which publishes the
 *     FULL instructions verbatim, lists what is included (skills),
 *     and carries the only commerce field Grok shows: "Price:
 *     0 USD". Add creates an independent copy of the template as a
 *     regular bot (recipe, not a clone — the backend strips
 *     secrets/memory/bindings at publish time).
 *
 * Data: GET /api/bot-templates (built-in + user-published, merged by
 * the backend); Add = POST /api/bot-templates/{key}/use.
 */
import { useEffect, useMemo, useState } from "react";
import { ArrowLeft, Check, Plus, Search, Store, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { listBotTemplates, useBotTemplate } from "../lib/api";
import type { Bot, BotTemplate } from "../lib/types";
import { BotAvatar } from "./BotAvatar";

type View = { kind: "home" } | { kind: "detail"; key: string };

/** Chip filter sentinels; any other value is a template category. */
const CHIP_ALL = "all";
const CHIP_FEATURED = "featured";

interface Props {
  onClose(): void;
  /** A template was added as a real bot — the parent refreshes the roster. */
  onBotAdded(bot: Bot): void;
}

export function Marketplace({ onClose, onBotAdded }: Props) {
  const { t } = useLanguage();
  const [templates, setTemplates] = useState<BotTemplate[] | null>(null);
  const [view, setView] = useState<View>({ kind: "home" });
  const [chip, setChip] = useState<string>(CHIP_ALL);
  const [query, setQuery] = useState("");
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

  const categories = useMemo(() => {
    const seen: string[] = [];
    for (const tpl of templates ?? []) {
      if (tpl.category && !seen.includes(tpl.category)) seen.push(tpl.category);
    }
    return seen;
  }, [templates]);

  const visible = useMemo(() => {
    let list = templates ?? [];
    if (chip === CHIP_FEATURED) list = list.filter((tpl) => tpl.featured);
    else if (chip !== CHIP_ALL) list = list.filter((tpl) => tpl.category === chip);
    const q = query.trim().toLowerCase();
    if (q) {
      list = list.filter((tpl) =>
        [tpl.name, tpl.description, tpl.author, tpl.category]
          .join(" ")
          .toLowerCase()
          .includes(q),
      );
    }
    return list;
  }, [templates, chip, query]);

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
          large ? "h-11 px-5 text-sm" : "h-[30px] px-3.5 text-[13px]"
        } ${
          added
            ? "bg-[var(--surface-2)] text-[var(--muted)]"
            : "bg-[var(--accent)] text-[var(--accent-fg)] hover:opacity-90 disabled:opacity-60"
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

  const chipButton = (value: string, label: string) => {
    const active = chip === value;
    return (
      <button
        key={value}
        type="button"
        aria-pressed={active}
        onClick={() => setChip(value)}
        className={`rounded-full border px-3.5 py-1.5 text-[13px] font-medium transition ${
          active
            ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
            : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
        }`}
      >
        {label}
      </button>
    );
  };

  const card = (tpl: BotTemplate) => (
    <div
      key={tpl.key}
      role="button"
      tabIndex={0}
      onClick={() => setView({ kind: "detail", key: tpl.key })}
      onKeyDown={(e) => {
        if (e.key === "Enter") setView({ kind: "detail", key: tpl.key });
      }}
      className="flex cursor-pointer flex-col gap-3 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left transition hover:bg-[var(--surface-2)]"
    >
      <span className="flex items-center gap-3">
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
          </span>
          <span className="block truncate text-xs text-[var(--muted)]">
            {t("marketplace.by")} {tpl.author}
          </span>
        </span>
      </span>
      <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
        {tpl.description}
      </span>
      <span className="mt-auto flex items-center justify-between gap-2 pt-1">
        <span className="min-w-0 truncate text-xs text-[var(--muted)]">
          {tpl.category}
        </span>
        {addButton(tpl)}
      </span>
    </div>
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
        className="marketplace-dialog flex max-h-full w-full max-w-[860px] flex-col overflow-hidden rounded-[24px] border border-[var(--border)] bg-[var(--surface)] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-7 pt-6 pb-4">
          {view.kind !== "home" ? (
            <button
              type="button"
              onClick={() => setView({ kind: "home" })}
              aria-label={t("marketplace.detail.back")}
              className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            >
              <ArrowLeft className="h-5 w-5" />
            </button>
          ) : (
            <Store className="h-5 w-5 text-[var(--accent)]" aria-hidden="true" />
          )}
          <h1 className="flex-1 truncate text-lg font-semibold text-[var(--text)]">
            {view.kind === "detail"
              ? (detail?.name ?? t("marketplace.title"))
              : t("marketplace.title")}
          </h1>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("marketplace.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        {view.kind === "home" && templates !== null && templates.length > 0 && (
          <div className="px-7 pb-4">
            <div className="relative">
              <Search
                className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-[var(--muted)]"
                aria-hidden="true"
              />
              <input
                type="search"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                placeholder={t("marketplace.searchBots")}
                aria-label={t("marketplace.searchBots")}
                className="w-full rounded-xl bg-[var(--surface-2)] py-2.5 pr-3 pl-9 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
              />
            </div>
            <div
              className="mt-3 flex flex-wrap gap-2"
              role="group"
              aria-label={t("marketplace.categoriesLabel")}
            >
              {chipButton(CHIP_ALL, t("marketplace.all"))}
              {chipButton(CHIP_FEATURED, t("marketplace.featured"))}
              {categories.map((category) => chipButton(category, category))}
            </div>
          </div>
        )}

        <div className="min-h-0 flex-1 overflow-y-auto px-7 pb-7">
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

          {templates !== null && templates.length > 0 && view.kind === "home" && (
            <>
              {visible.length === 0 ? (
                <div className="py-16 text-center">
                  <p className="text-sm font-medium text-[var(--text)]">
                    {t("marketplace.noBots")}
                  </p>
                  <p className="mt-1 text-[13px] text-[var(--muted)]">
                    {t("marketplace.noBotsHint")}
                  </p>
                </div>
              ) : (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  {visible.map((tpl) => card(tpl))}
                </div>
              )}
            </>
          )}

          {templates !== null && view.kind === "detail" && detail && (
            <article className="mx-auto mt-2 max-w-2xl">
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
              <div className="mt-2 whitespace-pre-wrap rounded-2xl border border-[var(--border)] bg-[var(--surface-2)] p-4 text-sm leading-relaxed text-[var(--text)]">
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
