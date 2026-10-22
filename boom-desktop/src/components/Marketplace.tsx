/**
 * Marketplace — browse and install plugins / bots from a curated catalog.
 *
 * Full-screen overlay modal:
 *   - backdrop blur, closes on ESC, backdrop click, or the X button
 *   - header: title + Plugins|Bots segmented tabs + close button
 *   - live search (name + description), category filter chips (both tabs)
 *   - Plugins tab: Featured section first (only when no filter/search
 *     active), then one section per category with a "View all" shortcut
 *   - Bots tab: live bot templates from GET /api/bot-templates — Featured
 *     shelf (from the team), one section per category, bot cards with
 *     author + install count, and a DETAIL view (full instructions,
 *     skills, tools) with an Add action that creates a real bot via
 *     POST /api/bot-templates/{key}/use.
 *
 * Fully controlled: the parent owns `open`, `items`, `categories`, `bots`
 * (BotTemplate[]) and `installedIds`; this component only manages
 * transient UI state (tab, search, active chips, selected template,
 * per-template use busy/success state and optimistic install bumps).
 */

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, Search, X } from "lucide-react";
import { SkeletonCard } from "./Skeleton";
import { BoomiEmptyState } from "./BoomiEmptyState";
import { BotAvatar } from "./BotAvatar";
import { useLanguage } from "../lib/language";
import { useBotTemplate } from "../lib/api";
import type { Bot, BotTemplate } from "../lib/types";
import type { MarketplaceItem } from "../data/marketplace";

export type { MarketplaceItem } from "../data/marketplace";

/** Backwards-compatible alias — bots in the marketplace are templates. */
export type BotSummary = BotTemplate;

export interface MarketplaceProps {
  /** Controls visibility; modal renders nothing when false. */
  open: boolean;
  /** Called when the modal should close (X, ESC, backdrop click). */
  onClose: () => void;
  /** Called when the user clicks Add on a plugin card. */
  onAdd: (item: MarketplaceItem) => void;
  /** Called when the user clicks Use on a bot card. Optional (legacy). */
  onUseBot?: (id: string) => void;
  /** Called after a template was turned into a real bot via the API. */
  onBotAdded?: (bot: Bot) => void;
  /** Ids already installed/added — cards render as "Added" (disabled). */
  installedIds: Set<string> | string[];
  /** Plugin catalog entries. */
  items: MarketplaceItem[];
  /** Dynamic plugin categories rendered as filter chips (after All/Featured). */
  categories: string[];
  /** Bot template entries for the Bots tab (GET /api/bot-templates). */
  bots?: BotTemplate[];
  /**
   * True while the parent is fetching the catalog — renders a skeleton
   * card grid instead of the catalog. Defaults to false.
   */
  loading?: boolean;
}

type Tab = "plugins" | "bots";
type UseStatus = "busy" | "done" | "error";

const CHIP_ALL = "All";
const CHIP_FEATURED = "Featured";

/** Normalize installedIds so both Set and array inputs work uniformly. */
function normalizeInstalled(ids: Set<string> | string[]): Set<string> {
  return ids instanceof Set ? ids : new Set(ids);
}

/* ------------------------------------------------------------------ card */

/** One plugin card: big emoji icon, name, 2-line description, Add/Added. */
function PluginCard(props: {
  item: MarketplaceItem;
  added: boolean;
  onAdd: (item: MarketplaceItem) => void;
}) {
  const { item, added, onAdd } = props;
  const { t } = useLanguage();
  return (
    <div className="mi-market-card flex items-start gap-4 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 transition-colors hover:border-[var(--muted)]">
      <div className="text-4xl leading-none" aria-hidden="true">
        {item.icon}
      </div>
      <div className="min-w-0 flex-1">
        <div className="font-semibold text-[var(--text)]">{item.name}</div>
        <p className="mt-1 line-clamp-2 text-sm text-[var(--muted)]">{item.description}</p>
      </div>
      <button
        type="button"
        disabled={added}
        onClick={() => onAdd(item)}
        className={
          added
            ? "shrink-0 rounded-lg bg-[color-mix(in_srgb,var(--muted)_15%,transparent)] px-4 py-2 text-sm font-medium text-[var(--muted)]"
            : "mi-press-btn shrink-0 rounded-lg bg-[var(--surface-2)] px-4 py-2 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--accent-hover)]"
        }
      >
        {added ? t("marketplace.added") : t("marketplace.add")}
      </button>
    </div>
  );
}

/** One bot template card: avatar, name, by-author, description, footer meta, Use. */
function BotCard(props: {
  template: BotTemplate;
  installCount: number;
  status?: UseStatus;
  onUse: (template: BotTemplate) => void;
  onOpenDetail: (template: BotTemplate) => void;
}) {
  const { template, installCount, status, onUse, onOpenDetail } = props;
  const { t } = useLanguage();
  const busy = status === "busy";
  return (
    <div
      className="mi-market-card flex cursor-pointer items-start gap-4 rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 transition-colors hover:border-[var(--muted)]"
      onClick={() => onOpenDetail(template)}
      role="button"
      tabIndex={0}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          onOpenDetail(template);
        }
      }}
    >
      <BotAvatar
        botId={`template-${template.key}`}
        avatarVariant={template.avatar_variant}
        color={template.avatar_color}
        name={template.name}
        size={44}
        status="idle"
        animated={false}
      />
      <div className="min-w-0 flex-1">
        <div className="font-semibold text-[var(--text)]">{template.name}</div>
        {template.author && (
          <div className="text-xs text-[var(--muted)]">
            {t("marketplace.by")} {template.author}
          </div>
        )}
        <p className="mt-1 line-clamp-2 text-sm text-[var(--muted)]">{template.description}</p>
        <div className="mt-2 text-xs text-[var(--muted)]">
          {template.category ? `${template.category} • ` : ""}
          {installCount} {t("marketplace.installs")}
        </div>
        {status === "done" && (
          <div className="mt-1 text-xs font-medium text-[var(--text)]">
            {t("marketplace.detail.addedOk")}
          </div>
        )}
      </div>
      <button
        type="button"
        disabled={busy}
        onClick={(e) => {
          e.stopPropagation();
          onUse(template);
        }}
        className="mi-press-btn shrink-0 rounded-lg bg-[var(--surface-2)] px-4 py-2 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--accent-hover)] disabled:opacity-50"
      >
        {busy ? t("marketplace.detail.adding") : t("marketplace.use")}
      </button>
    </div>
  );
}

/* --------------------------------------------------------------- sections */

/** A titled section with an optional "View all" shortcut. */
function Section(props: {
  title: string;
  onViewAll?: () => void;
  children: React.ReactNode;
}) {
  const { t } = useLanguage();
  return (
    <section>
      <div className="mb-3 flex items-center justify-between">
        <h3 className="text-sm font-semibold uppercase tracking-wide text-[var(--text)]">
          {props.title}
        </h3>
        {props.onViewAll && (
          <button
            type="button"
            onClick={props.onViewAll}
            className="text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)]"
          >
            {t("marketplace.viewAll")}
          </button>
        )}
      </div>
      <div className="grid grid-cols-1 gap-3 md:grid-cols-2">{props.children}</div>
    </section>
  );
}

/* -------------------------------------------------------------- component */

/**
 * Marketplace modal. Rendered (and state active) only while `open` is true.
 */
export function Marketplace(props: MarketplaceProps) {
  const { open, onClose, onAdd, onUseBot, onBotAdded, installedIds, items, categories, bots, loading = false } = props;
  const { t } = useLanguage();

  const [tab, setTab] = useState<Tab>("plugins");
  const [query, setQuery] = useState("");
  const [chip, setChip] = useState<string>(CHIP_ALL);
  const [botChip, setBotChip] = useState<string>(CHIP_ALL);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [useStatus, setUseStatus] = useState<Record<string, UseStatus>>({});
  const [useError, setUseError] = useState<Record<string, string>>({});
  /** Optimistic install-count bumps, keyed by template key, until the parent refetches. */
  const [installBumps, setInstallBumps] = useState<Record<string, number>>({});
  const dialogRef = useRef<HTMLDivElement>(null);

  const installCountOf = useCallback(
    (template: BotTemplate) => template.install_count + (installBumps[template.key] ?? 0),
    [installBumps]
  );

  /* --- ESC to close ----------------------------------------------------- */
  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  /* --- body scroll lock while open -------------------------------------- */
  useEffect(() => {
    if (!open) return;
    const prev = document.body.style.overflow;
    document.body.style.overflow = "hidden";
    return () => {
      document.body.style.overflow = prev;
    };
  }, [open]);

  /* --- reset transient UI state each time the modal opens ---------------- */
  useEffect(() => {
    if (open) {
      setTab("plugins");
      setQuery("");
      setChip(CHIP_ALL);
      setBotChip(CHIP_ALL);
      setSelectedKey(null);
      setUseStatus({});
      setUseError({});
      setInstallBumps({});
    }
  }, [open ]);

  /* --- backdrop click closes only when clicking the backdrop itself ------ */
  const onBackdropMouseDown = useCallback(
    (e: React.MouseEvent<HTMLDivElement>) => {
      if (e.target === e.currentTarget) onClose();
    },
    [onClose]
  );

  /* --- use a template: create a real bot --------------------------------- */
  const handleUseTemplate = useCallback(
    async (template: BotTemplate) => {
      if (useStatus[template.key] === "busy") return;
      setUseStatus((prev) => ({ ...prev, [template.key]: "busy" }));
      setUseError((prev) => {
        const next = { ...prev };
        delete next[template.key];
        return next;
      });
      try {
        const bot = await useBotTemplate(template.key);
        setUseStatus((prev) => ({ ...prev, [template.key]: "done" }));
        setInstallBumps((prev) => ({ ...prev, [template.key]: (prev[template.key] ?? 0) + 1 }));
        onBotAdded?.(bot);
        onUseBot?.(bot.id);
      } catch (err) {
        setUseStatus((prev) => ({ ...prev, [template.key]: "error" }));
        setUseError((prev) => ({
          ...prev,
          [template.key]: err instanceof Error ? err.message : String(err),
        }));
      }
    },
    [useStatus, onBotAdded, onUseBot]
  );

  /* --- filtering --------------------------------------------------------- */
  const normalized = useMemo(() => query.trim().toLowerCase(), [query]);

  const matchesSearch = useCallback(
    (name: string, description: string): boolean =>
      normalized.length === 0 ||
      name.toLowerCase().includes(normalized) ||
      description.toLowerCase().includes(normalized),
    [normalized]
  );

  /** Items after applying the active chip + search filter. */
  const filteredPlugins = useMemo(() => {
    return items.filter((item) => {
      const inChip =
        chip === CHIP_ALL ||
        (chip === CHIP_FEATURED ? item.featured === true : item.category === chip);
      return inChip && matchesSearch(item.name, item.description);
    });
  }, [items, chip, matchesSearch]);

  /** Bot categories derived from the templates, in first-seen order. */
  const botCategories = useMemo(() => {
    const seen: string[] = [];
    for (const template of bots ?? []) {
      const c = template.category?.trim();
      if (c && !seen.includes(c)) seen.push(c);
    }
    return seen;
  }, [bots]);

  const filteredBots = useMemo(() => {
    return (bots ?? []).filter((template) => {
      const inChip =
        botChip === CHIP_ALL ||
        (botChip === CHIP_FEATURED ? template.featured === true : template.category === botChip);
      return inChip && matchesSearch(template.name, template.description);
    });
  }, [bots, botChip, matchesSearch]);

  /** Group filtered plugins by category, in the order of the categories prop. */
  const groupedPlugins = useMemo(() => {
    const order = new Map<string, number>();
    categories.forEach((c, i) => order.set(c, i));
    const groups = new Map<string, MarketplaceItem[]>();
    for (const item of filteredPlugins) {
      const list = groups.get(item.category);
      if (list) list.push(item);
      else groups.set(item.category, [item]);
    }
    return [...groups.entries()].sort((a, b) => {
      const oa = order.has(a[0]) ? (order.get(a[0]) as number) : Number.MAX_SAFE_INTEGER;
      const ob = order.has(b[0]) ? (order.get(b[0]) as number) : Number.MAX_SAFE_INTEGER;
      return oa - ob;
    });
  }, [filteredPlugins, categories]);

  /** Group filtered bots by category, in botCategories order. */
  const groupedBots = useMemo(() => {
    const order = new Map<string, number>();
    botCategories.forEach((c, i) => order.set(c, i));
    const groups = new Map<string, BotTemplate[]>();
    for (const template of filteredBots) {
      const key = template.category ?? "";
      const list = groups.get(key);
      if (list) list.push(template);
      else groups.set(key, [template]);
    }
    return [...groups.entries()].sort((a, b) => {
      const oa = order.has(a[0]) ? (order.get(a[0]) as number) : Number.MAX_SAFE_INTEGER;
      const ob = order.has(b[0]) ? (order.get(b[0]) as number) : Number.MAX_SAFE_INTEGER;
      return oa - ob;
    });
  }, [filteredBots, botCategories]);

  /** Featured shelf shows only when nothing narrows the list. */
  const showFeatured =
    tab === "plugins" && chip === CHIP_ALL && normalized.length === 0;
  const featuredItems = useMemo(
    () => filteredPlugins.filter((item) => item.featured === true),
    [filteredPlugins]
  );

  const showBotFeatured =
    tab === "bots" && botChip === CHIP_ALL && normalized.length === 0;
  const featuredBots = useMemo(
    () => filteredBots.filter((template) => template.featured === true),
    [filteredBots]
  );

  const installed = useMemo(() => normalizeInstalled(installedIds), [installedIds]);
  const chips = useMemo(
    () => [CHIP_ALL, CHIP_FEATURED, ...categories],
    [categories]
  );
  const botChips = useMemo(
    () => [CHIP_ALL, CHIP_FEATURED, ...botCategories],
    [botCategories]
  );

  const chipLabel = useCallback(
    (c: string) =>
      c === CHIP_ALL ? t("marketplace.all") : c === CHIP_FEATURED ? t("marketplace.featured") : c,
    [t]
  );

  /** The template shown in the detail view, if any. */
  const selectedTemplate = useMemo(
    () => (selectedKey ? (bots ?? []).find((template) => template.key === selectedKey) ?? null : null),
    [selectedKey, bots]
  );

  if (!open) return null;

  const searchPlaceholder =
    tab === "plugins" ? t("marketplace.searchPlugins") : t("marketplace.searchBots");
  const activeChips = tab === "plugins" ? chips : botChips;
  const activeChip = tab === "plugins" ? chip : botChip;
  const setActiveChip = tab === "plugins" ? setChip : setBotChip;

  return (
    <div
      className="marketplace-overlay fixed inset-0 z-50 flex items-center justify-center bg-black/60 backdrop-blur-sm"
      onMouseDown={onBackdropMouseDown}
      role="presentation"
    >
      <div
        ref={dialogRef}
        role="dialog"
        aria-modal="true"
        aria-label={t("marketplace.title")}
        className="marketplace-dialog flex max-h-[90vh] w-full max-w-4xl flex-col overflow-hidden rounded-2xl border border-[var(--border)] bg-[color-mix(in_srgb,var(--surface)_95%,transparent)] text-[var(--text)] shadow-2xl"
      >
        {/* --- header --------------------------------------------------- */}
        <div className="flex items-center justify-between gap-4 border-b border-[var(--border)] px-6 py-4">
          <h2 className="text-lg font-bold text-[var(--text)]">{t("marketplace.title")}</h2>
          <div className="flex items-center gap-3">
            {/* segmented tabs */}
            <div
              role="tablist"
              aria-label={t("marketplace.tabsLabel")}
              className="flex rounded-lg border border-[var(--border)] bg-[var(--surface)] p-1"
            >
              {(["plugins", "bots"] as Tab[]).map((tabId) => (
                <button
                  key={tabId}
                  role="tab"
                  aria-selected={tab === tabId}
                  type="button"
                  onClick={() => {
                    setTab(tabId);
                    setSelectedKey(null);
                  }}
                  className={
                    tab === tabId
                      ? "rounded-md bg-[var(--surface-2)] px-4 py-1.5 text-sm font-medium text-[var(--text)]"
                      : "rounded-md px-4 py-1.5 text-sm font-medium text-[var(--muted)] transition-colors hover:text-[var(--text)]"
                  }
                >
                  {tabId === "plugins" ? t("marketplace.tabPlugins") : t("marketplace.tabBots")}
                </button>
              ))}
            </div>
            {/* close */}
            <button
              type="button"
              onClick={onClose}
              aria-label={t("marketplace.close")}
              className="rounded-lg p-2 text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            >
              <X size={20} />
            </button>
          </div>
        </div>

        {selectedTemplate ? (
          /* --- detail view ------------------------------------------------ */
          <div className="flex-1 space-y-6 overflow-y-auto px-6 py-6">
            <button
              type="button"
              onClick={() => setSelectedKey(null)}
              className="flex items-center gap-2 text-sm font-medium text-[var(--muted)] transition-colors hover:text-[var(--text)]"
            >
              <ArrowLeft size={16} aria-hidden="true" />
              {t("marketplace.detail.back")}
            </button>

            <div className="flex items-start gap-4">
              <BotAvatar
                botId={`template-${selectedTemplate.key}`}
                avatarVariant={selectedTemplate.avatar_variant}
                color={selectedTemplate.avatar_color}
                name={selectedTemplate.name}
                size={64}
                status="idle"
                animated={false}
              />
              <div className="min-w-0 flex-1">
                <h3 className="text-xl font-bold text-[var(--text)]">{selectedTemplate.name}</h3>
                {selectedTemplate.author && (
                  <div className="mt-0.5 text-sm text-[var(--muted)]">
                    {t("marketplace.by")} {selectedTemplate.author}
                  </div>
                )}
                <p className="mt-2 text-sm text-[var(--muted)]">{selectedTemplate.description}</p>
                <div className="mt-3 flex flex-wrap gap-x-4 gap-y-1 text-xs text-[var(--muted)]">
                  {selectedTemplate.author && (
                    <span>
                      {t("marketplace.detail.author")}: {selectedTemplate.author}
                    </span>
                  )}
                  {selectedTemplate.category && (
                    <span>
                      {t("marketplace.detail.category")}: {selectedTemplate.category}
                    </span>
                  )}
                  <span>
                    {selectedTemplate.source === "user"
                      ? t("marketplace.detail.sourceUser")
                      : t("marketplace.detail.sourceBuiltin")}
                  </span>
                  <span>
                    {t("marketplace.detail.installs")}: {installCountOf(selectedTemplate)}{" "}
                    {t("marketplace.installs")}
                  </span>
                </div>
              </div>
            </div>

            <section>
              <h4 className="mb-2 text-sm font-semibold uppercase tracking-wide text-[var(--text)]">
                {t("marketplace.detail.instructions")}
              </h4>
              <div className="max-h-64 overflow-y-auto whitespace-pre-wrap rounded-xl border border-[var(--border)] bg-[var(--surface)] p-4 text-sm text-[var(--text)]">
                {selectedTemplate.instructions || selectedTemplate.system_prompt}
              </div>
            </section>

            <section>
              <h4 className="mb-2 text-sm font-semibold uppercase tracking-wide text-[var(--text)]">
                {t("marketplace.detail.skills")}
              </h4>
              {selectedTemplate.skill_names.length > 0 ? (
                <div className="flex flex-wrap gap-2">
                  {selectedTemplate.skill_names.map((skill) => (
                    <span
                      key={skill}
                      className="rounded-full border border-[var(--border)] bg-[var(--surface)] px-3 py-1 text-xs text-[var(--text)]"
                    >
                      {skill}
                    </span>
                  ))}
                </div>
              ) : (
                <p className="text-sm text-[var(--muted)]">{t("marketplace.detail.noSkills")}</p>
              )}
            </section>

            <section>
              <h4 className="mb-2 text-sm font-semibold uppercase tracking-wide text-[var(--text)]">
                {t("marketplace.detail.tools")}
              </h4>
              {selectedTemplate.allowed_tools.length > 0 ? (
                <div className="flex flex-wrap gap-2">
                  {selectedTemplate.allowed_tools.map((tool) => (
                    <span
                      key={tool}
                      className="rounded-full border border-[var(--border)] bg-[var(--surface)] px-3 py-1 text-xs text-[var(--text)]"
                    >
                      {tool}
                    </span>
                  ))}
                </div>
              ) : (
                <p className="text-sm text-[var(--muted)]">{t("marketplace.detail.noTools")}</p>
              )}
            </section>

            <div className="flex items-center gap-3">
              <button
                type="button"
                disabled={useStatus[selectedTemplate.key] === "busy"}
                onClick={() => void handleUseTemplate(selectedTemplate)}
                className="mi-press-btn rounded-lg bg-[var(--surface-2)] px-5 py-2.5 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--accent-hover)] disabled:opacity-50"
              >
                {useStatus[selectedTemplate.key] === "busy"
                  ? t("marketplace.detail.adding")
                  : t("marketplace.detail.addBot")}
              </button>
              {useStatus[selectedTemplate.key] === "done" && (
                <span className="text-sm font-medium text-[var(--text)]">
                  {t("marketplace.detail.addedOk")}
                </span>
              )}
              {useStatus[selectedTemplate.key] === "error" && useError[selectedTemplate.key] && (
                <span className="text-sm text-red-400">{useError[selectedTemplate.key]}</span>
              )}
            </div>
          </div>
        ) : (
          <>
            {/* --- search + chips ------------------------------------------- */}
            <div className="border-b border-[var(--border)] px-6 py-4">
              <div className="relative">
                <Search
                  size={18}
                  className="pointer-events-none absolute left-3 top-1/2 -translate-y-1/2 text-[var(--muted)]"
                />
                <input
                  type="text"
                  value={query}
                  onChange={(e) => setQuery(e.target.value)}
                  placeholder={searchPlaceholder}
                  aria-label={searchPlaceholder}
                  className="w-full rounded-lg border border-[var(--border)] bg-[var(--surface)] py-2.5 pl-10 pr-4 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none"
                />
              </div>
              <div className="mt-3 flex flex-wrap gap-2" role="group" aria-label={t("marketplace.categoriesLabel")}>
                {activeChips.map((c) => (
                  <button
                    key={c}
                    type="button"
                    onClick={() => setActiveChip(c)}
                    aria-pressed={activeChip === c}
                    className={
                      activeChip === c
                        ? "rounded-full bg-[var(--surface-2)] px-4 py-1.5 text-sm font-medium text-[var(--text)]"
                        : "rounded-full border border-[var(--border)] bg-[var(--surface)] px-4 py-1.5 text-sm text-[var(--muted)] transition-colors hover:border-[var(--muted)] hover:text-[var(--text)]"
                    }
                  >
                    {chipLabel(c)}
                  </button>
                ))}
              </div>
            </div>

            {/* --- content --------------------------------------------------- */}
            <div className="flex-1 space-y-8 overflow-y-auto px-6 py-6">
              {loading ? (
                <div role="status" aria-busy="true" aria-label={t("marketplace.loading")}>
                  <div className="grid grid-cols-1 gap-3 md:grid-cols-2" aria-hidden="true">
                    {Array.from({ length: 6 }).map((_, i) => (
                      <SkeletonCard key={i} />
                    ))}
                  </div>
                </div>
              ) : tab === "plugins" ? (
                <>
                  {showFeatured && featuredItems.length > 0 && (
                    <Section title={t("marketplace.featured")}>
                      {featuredItems.map((item) => (
                        <PluginCard
                          key={item.id}
                          item={item}
                          added={installed.has(item.id)}
                          onAdd={onAdd}
                        />
                      ))}
                    </Section>
                  )}
                  {groupedPlugins.map(([category, list]) => (
                    <Section
                      key={category}
                      title={category}
                      onViewAll={
                        chip === category ? undefined : () => setChip(category)
                      }
                    >
                      {list.map((item) => (
                        <PluginCard
                          key={item.id}
                          item={item}
                          added={installed.has(item.id)}
                          onAdd={onAdd}
                        />
                      ))}
                    </Section>
                  ))}
                  {filteredPlugins.length === 0 && (
                    <BoomiEmptyState
                      animation="idle"
                      title={
                        chip !== CHIP_ALL || normalized.length > 0
                          ? t("marketplace.noPlugins")
                          : t("marketplace.catalogEmpty")
                      }
                      description={
                        chip !== CHIP_ALL || normalized.length > 0
                          ? t("marketplace.noPluginsHint")
                          : t("marketplace.catalogEmptyHint")
                      }
                    />
                  )}
                </>
              ) : (
                <>
                  {showBotFeatured && featuredBots.length > 0 && (
                    <Section title={t("marketplace.fromTeam")}>
                      {featuredBots.map((template) => (
                        <BotCard
                          key={template.key}
                          template={template}
                          installCount={installCountOf(template)}
                          status={useStatus[template.key]}
                          onUse={(tpl) => void handleUseTemplate(tpl)}
                          onOpenDetail={(tpl) => setSelectedKey(tpl.key)}
                        />
                      ))}
                    </Section>
                  )}
                  {groupedBots.map(([category, list]) => (
                    <Section
                      key={category || "__uncategorized"}
                      title={category}
                      onViewAll={
                        botChip === category ? undefined : () => setBotChip(category)
                      }
                    >
                      {list.map((template) => (
                        <BotCard
                          key={template.key}
                          template={template}
                          installCount={installCountOf(template)}
                          status={useStatus[template.key]}
                          onUse={(tpl) => void handleUseTemplate(tpl)}
                          onOpenDetail={(tpl) => setSelectedKey(tpl.key)}
                        />
                      ))}
                    </Section>
                  ))}
                  {filteredBots.length === 0 && (
                    <BoomiEmptyState
                      animation="idle"
                      title={t("marketplace.noBots")}
                      description={t("marketplace.noBotsHint")}
                    />
                  )}
                  {filteredBots.length > 0 &&
                    Object.entries(useError).map(([key, message]) =>
                      useStatus[key] === "error" ? (
                        <p key={key} className="text-sm text-red-400">
                          {message}
                        </p>
                      ) : null
                    )}
                </>
              )}
            </div>
          </>
        )}
      </div>

      {/* modal open animation: fade + scale */}
      <style>{`
        .marketplace-overlay { animation: marketplace-fade-in 160ms ease-out; }
        .marketplace-dialog { animation: marketplace-pop-in 200ms cubic-bezier(0.16, 1, 0.3, 1); }
        @keyframes marketplace-fade-in {
          from { opacity: 0; }
          to { opacity: 1; }
        }
        @keyframes marketplace-pop-in {
          from { opacity: 0; transform: scale(0.96) translateY(8px); }
          to { opacity: 1; transform: scale(1) translateY(0); }
        }
        @media (prefers-reduced-motion: reduce) {
          .marketplace-overlay, .marketplace-dialog { animation: none; }
        }
      `}</style>
    </div>
  );
}

export default Marketplace;
