/**
 * Marketplace — the bot-template catalog modal:
 *
 *   - One modal (~860px, radius 24): header with title + close, a
 *     search input, a category chips row (All / Featured / one chip
 *     per category from the template data), and a 2–3 column card
 *     grid for bot templates. Search matches names, descriptions,
 *     authors, categories, a listing's declared keywords, and the
 *     component names from the generated catalog index; when the
 *     search text is a pasted link, listings whose declared
 *     domains cover the link's host are suggested above the grid.
 *   - One tab: "Bots", the template catalog, with two segments —
 *     "Bots" (templates) and "Skills" (the marketplace skills
 *     catalog, SkillsSection — it lived in the old Connections tab
 *     and moved here in Connections Wave 3 because skills are
 *     content, not connections). Beside the tab sits a Connections
 *     BUTTON (not a tab): every connection — channels, connectors,
 *     MCP, SSH — lives in the standalone ConnectionsDialog now
 *     (the Connections dialog), and the button
 *     hands over to it via onOpenConnections.
 *   - Cards stay deliberately thin: blob avatar, name, "by
 *     <author>", a 2-line description, an includes line composed
 *     only from the template record ("N skills · N tools", each
 *     part omitted when its count is zero and the whole line
 *     omitted when both are), and a footer with the
 *     category label + an Add button (black pill; after a successful
 *     add it becomes a disabled "Added" state with a check). NO
 *     ratings, NO reviews, NO prices on cards — install counts stay
 *     off the cards exactly as before.
 *   - Clicking a card opens the detail view, which publishes the
 *     FULL instructions verbatim, lists what is included (skills),
 *     and carries the only commerce field: "Price: 0 USD".
 *     Add creates an independent copy of the template as a
 *     regular bot (recipe, not a clone — the backend strips
 *     secrets/memory/bindings at publish time).
 *
 * Data: GET /api/bot-templates (built-in + community + user-published,
 * merged by the backend); Add = POST /api/bot-templates/{key}/use.
 * Community listings (source "community") come from the public
 * BoomMarketplace catalog; their detail view fetches the verified
 * package (GET /api/bot-templates/package?key=) for the instructions,
 * the declared license/version, the author's GitHub handle, and a
 * report link. Add on a community listing opens the install review
 * (CommunityInstallDialog) — never a silent install: the review
 * lists what arrives switched off / unconnected before the confirm
 * calls POST /api/bot-templates/use-community.
 *
 * Share links (Q10): every card footer and the detail view carry a
 * Share button that copies the listing's boom://marketplace/<key>
 * link (lib/marketplaceDeeplink). Opening such a link — or its
 * web-build #/marketplace/<key> hash form — mounts this dialog with
 * `focusKey` set, and the detail view for that key opens once the
 * catalog has loaded (an unknown key just lands on the home view).
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, Check, Plug, Plus, Search, Share2, Store, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { getBotTemplatePackage, listBotTemplates, useBotTemplate } from "../lib/api";
import { marketplaceShareLink } from "../lib/marketplaceDeeplink";
import { domainsSuggest, hostFromLinkLikeQuery } from "../lib/catalogMatch";
import type { Bot, BotPackageDetail, BotTemplate } from "../lib/types";
import { BotAvatar } from "./BotAvatar";
import { useArrive } from "../lib/motion/react";
import type { ReactNode } from "react";
import { CommunityInstallDialog } from "./CommunityInstallDialog";
import { SkeletonCard } from "./Skeleton";
import { SkillsSection } from "./SkillsSection";

/** Open a URL in the system browser (Tauri) or a new tab (web dev). */
async function openExternal(url: string): Promise<void> {
  try {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

type View = { kind: "home" } | { kind: "detail"; key: string };

/** Chip filter sentinels; any other value is a template category. */
const CHIP_ALL = "all";
const CHIP_FEATURED = "featured";

interface Props {
  onClose(): void;
  /** A template was added as a real bot — the parent refreshes the roster. */
  onBotAdded(bot: Bot): void;
  /**
   * The Connections button beside the Bots tab: hands over to the
   * standalone ConnectionsDialog (App owns both dialogs). This
   * dialog plays its fade-out close right after firing it.
   */
  onOpenConnections(): void;
  /**
   * Listing key a share link asked to focus (App parses
   * boom://marketplace/<key> deeplinks and #/marketplace/<key>
   * hashes). Consumed once, after the catalog loads: a known key
   * opens its detail view; an unknown key leaves the home view.
   */
  focusKey?: string | null;
}

/**
 * One template card in the Marketplace grid. Its own component so
 * the arrive cascade (motion engine P3) can hook the card's mount:
 * cards rise + fade in staggered by grid position, cap 14 — and a
 * card is clickable from its first painted frame (the cascade only
 * writes transform/opacity, never pointer-events).
 */
function TemplateCard({
  tpl,
  index,
  onOpen,
  shareButton,
  addButton,
  communityAddButton,
}: {
  tpl: BotTemplate;
  index: number;
  onOpen(key: string): void;
  shareButton(tpl: BotTemplate): ReactNode;
  addButton(tpl: BotTemplate): ReactNode;
  communityAddButton(tpl: BotTemplate): ReactNode;
}) {
  const { t } = useLanguage();
  const arriveRef = useArrive<HTMLDivElement>(index);
  // Includes line: real record data only (skill/tool counts from
  // the template itself). Each part drops out at zero; the whole
  // line drops out when both are zero. Install counts deliberately
  // stay off the cards (see the header comment).
  const includes = [
    ...(tpl.skill_names.length > 0
      ? [`${tpl.skill_names.length} ${t("templates.skills")}`]
      : []),
    ...(tpl.allowed_tools.length > 0
      ? [`${tpl.allowed_tools.length} ${t("templates.tools")}`]
      : []),
  ].join(" · ");
  return (
    <div
      ref={arriveRef}
      role="button"
      tabIndex={0}
      onClick={() => onOpen(tpl.key)}
      onKeyDown={(e) => {
        if (e.key === "Enter") onOpen(tpl.key);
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
      {includes && (
        <span className="block text-xs text-[var(--muted)]">{includes}</span>
      )}
      <span className="mt-auto flex items-center justify-between gap-2 pt-1">
        <span className="min-w-0 truncate text-xs text-[var(--muted)]">
          {tpl.category}
          {tpl.source === "community" ? ` · ${t("marketplace.detail.sourceCommunity")}` : ""}
        </span>
        <span className="flex flex-none items-center gap-1.5">
          {shareButton(tpl)}
          {tpl.source === "community" ? communityAddButton(tpl) : addButton(tpl)}
        </span>
      </span>
    </div>
  );
}

export function Marketplace({ onClose, onBotAdded, onOpenConnections, focusKey }: Props) {
  const { t } = useLanguage();
  const [templates, setTemplates] = useState<BotTemplate[] | null>(null);
  const [view, setView] = useState<View>({ kind: "home" });
  const [chip, setChip] = useState<string>(CHIP_ALL);
  const [query, setQuery] = useState("");
  const [addingKey, setAddingKey] = useState<string | null>(null);
  const [addedKeys, setAddedKeys] = useState<ReadonlySet<string>>(new Set());

  /** Bots tab segment: the template catalog, or the Skills
   *  catalog (SkillsSection) that moved in from the old Connections
   *  tab in Wave 3. */
  const [botsSegment, setBotsSegment] = useState<"templates" | "skills">("templates");
  // Exit motion: the same entrance/exit
  // pair CreateBotDialog and BotGroupManager use — overlay .fade-in /
  // .fade-out, panel .dialog-pop-in / .dialog-pop-out. Closes this
  // dialog owns (backdrop click, X, Escape) play a 140ms fade-out
  // before the parent's onClose unmounts us.
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const requestClose = () => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => onCloseRef.current(), 140);
  };
  const requestCloseRef = useRef(requestClose);
  requestCloseRef.current = requestClose;
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );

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

  // Share-link focus: once the catalog has loaded, open the focused
  // listing's detail. Each distinct key is consumed at most once
  // (the ref guards re-renders and catalog refreshes); an unknown
  // key is consumed too and simply leaves the home view up.
  const focusConsumedRef = useRef<string | null>(null);
  useEffect(() => {
    if (!focusKey || templates === null) return;
    if (focusConsumedRef.current === focusKey) return;
    focusConsumedRef.current = focusKey;
    if (templates.some((tpl) => tpl.key === focusKey)) {
      setView({ kind: "detail", key: focusKey });
    }
  }, [focusKey, templates]);

  // Share buttons: which listing's link was just copied (the button
  // shows its "copied" state for ~2s), plus the reset timer.
  const [copiedKey, setCopiedKey] = useState<string | null>(null);
  const copiedTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (copiedTimer.current !== null) window.clearTimeout(copiedTimer.current);
    },
    [],
  );
  const copyShareLink = async (tpl: BotTemplate) => {
    try {
      await navigator.clipboard.writeText(marketplaceShareLink(tpl.key));
    } catch {
      /* clipboard unavailable — leave the button in its idle state */
      return;
    }
    setCopiedKey(tpl.key);
    if (copiedTimer.current !== null) window.clearTimeout(copiedTimer.current);
    copiedTimer.current = window.setTimeout(() => setCopiedKey(null), 2000);
  };

  const shareButton = (tpl: BotTemplate, withLabel = false) => {
    const copied = copiedKey === tpl.key;
    return (
      <button
        type="button"
        aria-label={t(copied ? "marketplace.shareLinkCopied" : "marketplace.shareLink")}
        onClick={(e) => {
          e.stopPropagation();
          void copyShareLink(tpl);
        }}
        className={`inline-flex flex-none items-center justify-center gap-1 rounded-full border border-[var(--border)] font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)] ${
          withLabel ? "h-11 px-4 text-sm" : "h-[30px] w-[30px]"
        }`}
      >
        {copied ? (
          <Check className="h-4 w-4" aria-hidden="true" />
        ) : (
          <Share2 className="h-4 w-4" aria-hidden="true" />
        )}
        {withLabel &&
          t(copied ? "marketplace.shareLinkCopied" : "marketplace.shareLink")}
      </button>
    );
  };
  // Escape: back out of the template detail first, then close.
  // (The nested-overlay discipline this dialog used to need moved
  // with the connect surfaces into the ConnectionsDialog.)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      if (view.kind !== "home") setView({ kind: "home" });
      else requestCloseRef.current();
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

  /** When the search text is a pasted link, the listings whose
   * declared `domains` cover the link's host are suggested above
   * the grid (see lib/catalogMatch for the matching rule). */
  const queryHost = useMemo(() => hostFromLinkLikeQuery(query), [query]);
  const suggested = useMemo(() => {
    if (!queryHost) return [];
    let list = templates ?? [];
    if (chip === CHIP_FEATURED) list = list.filter((tpl) => tpl.featured);
    else if (chip !== CHIP_ALL) list = list.filter((tpl) => tpl.category === chip);
    return list.filter((tpl) => domainsSuggest(tpl.domains, queryHost));
  }, [templates, chip, queryHost]);

  const visible = useMemo(() => {
    let list = templates ?? [];
    if (chip === CHIP_FEATURED) list = list.filter((tpl) => tpl.featured);
    else if (chip !== CHIP_ALL) list = list.filter((tpl) => tpl.category === chip);
    const q = query.trim().toLowerCase();
    if (q) {
      list = list.filter((tpl) =>
        [
          tpl.name,
          tpl.description,
          tpl.author,
          tpl.category,
          ...(tpl.keywords ?? []),
          ...(tpl.components?.skills.map((s) => s.name) ?? []),
          ...(tpl.components?.routines ?? []),
        ]
          .join(" ")
          .toLowerCase()
          .includes(q),
      );
    }
    // Suggested listings render in their own section, not twice.
    if (suggested.length > 0) {
      const suggestedKeys = new Set(suggested.map((tpl) => tpl.key));
      list = list.filter((tpl) => !suggestedKeys.has(tpl.key));
    }
    return list;
  }, [templates, chip, query, suggested]);

  const detail =
    view.kind === "detail"
      ? (templates ?? []).find((tpl) => tpl.key === view.key) ?? null
      : null;

  // Community install review (§8.4): set from a card/detail Add on
  // a community listing; the dialog fetches the package itself and
  // its confirm runs the install.
  const [reviewTpl, setReviewTpl] = useState<BotTemplate | null>(null);

  // Community detail: the package (instructions, skills, requires,
  // license…) is not in the index — fetch the verified package for
  // the open listing. State resets whenever the detail changes.
  const [pkgDetail, setPkgDetail] = useState<BotPackageDetail | null>(null);
  const [pkgFailed, setPkgFailed] = useState(false);
  const detailKey = detail?.key ?? null;
  const detailIsCommunity = detail?.source === "community";
  useEffect(() => {
    setPkgDetail(null);
    setPkgFailed(false);
    if (!detailKey || !detailIsCommunity) return;
    let live = true;
    getBotTemplatePackage(detailKey)
      .then((pkg) => {
        if (live) setPkgDetail(pkg);
      })
      .catch(() => {
        if (live) setPkgFailed(true);
      });
    return () => {
      live = false;
    };
  }, [detailKey, detailIsCommunity]);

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

  /** Add for a community listing: opens the install review (§8.4)
   *  instead of installing directly. Added state matches the
   *  regular Add button. */
  const communityAddButton = (tpl: BotTemplate, large = false) => {
    const added = addedKeys.has(tpl.key);
    return (
      <button
        type="button"
        disabled={added}
        onClick={(e) => {
          e.stopPropagation();
          if (!added) setReviewTpl(tpl);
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
        {added
          ? t("marketplace.added")
          : t(large ? "marketplace.detail.addBot" : "marketplace.add")}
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

  const card = (tpl: BotTemplate, index: number) => (
    <TemplateCard
      key={tpl.key}
      tpl={tpl}
      index={index}
      onOpen={(key) => setView({ kind: "detail", key })}
      shareButton={shareButton}
      addButton={addButton}
      communityAddButton={communityAddButton}
    />
  );

  return (
    <div
      className={`fixed inset-0 z-50 flex items-stretch justify-center bg-black/60 p-4 sm:items-center ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={t("marketplace.title")}
      onClick={requestClose}
    >
      <div
        className={`marketplace-dialog flex max-h-full w-full max-w-[860px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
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
            onClick={requestClose}
            aria-label={t("marketplace.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        {view.kind === "home" && (
          <div className="flex gap-2 px-7 pb-4" role="tablist" aria-label={t("marketplace.tabsLabel")}>
            <button
              type="button"
              role="tab"
              aria-selected={true}
              className="rounded-full border border-transparent bg-[var(--accent)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--accent-fg)]"
            >
              {t("marketplace.tabBots")}
            </button>
            {/* Connections is a BUTTON, not a tab:
                every connection lives in the ConnectionsDialog; this
                hands over to it and plays this dialog's fade-out. */}
            <button
              type="button"
              onClick={() => {
                onOpenConnections();
                requestClose();
              }}
              className="inline-flex items-center gap-1.5 rounded-full border border-[var(--border)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
            >
              <Plug className="h-3.5 w-3.5" aria-hidden="true" />
              {t("settings.sections.connections")}
            </button>
          </div>
        )}

        {view.kind === "home" && (
          <div className="flex gap-2 px-7 pb-4" role="tablist" aria-label={t("marketplace.tabsLabel")}>
            {(
              [
                ["templates", t("marketplace.tabBots")],
                ["skills", t("settings.sections.skills")],
              ] as ["templates" | "skills", string][]
            ).map(([value, label]) => (
              <button
                key={value}
                type="button"
                role="tab"
                aria-selected={botsSegment === value}
                onClick={() => setBotsSegment(value)}
                className={`rounded-full border px-3.5 py-1.5 text-[13px] font-medium transition ${
                  botsSegment === value
                    ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
                    : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        {botsSegment === "templates" && view.kind === "home" && templates !== null && templates.length > 0 && (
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
         <div key={`${botsSegment}:${view.kind}`} className="view-switch-in">
          {botsSegment === "skills" && view.kind === "home" && <SkillsSection />}

          {botsSegment === "templates" && templates === null && (
            <div
              role="status"
              aria-busy="true"
              aria-label={t("marketplace.loading")}
              className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3"
            >
              {[0, 1, 2, 3, 4, 5].map((i) => (
                <SkeletonCard key={i} />
              ))}
            </div>
          )}

          {botsSegment === "templates" && templates !== null && templates.length === 0 && (
            <div className="py-16 text-center">
              <p className="text-sm font-medium text-[var(--text)]">
                {t("marketplace.catalogEmpty")}
              </p>
              <p className="mt-1 text-[13px] text-[var(--muted)]">
                {t("marketplace.catalogEmptyHint")}
              </p>
            </div>
          )}

          {botsSegment === "templates" && templates !== null && templates.length > 0 && view.kind === "home" && (
            <>
              {visible.length === 0 && suggested.length === 0 ? (
                <div className="py-16 text-center">
                  <p className="text-sm font-medium text-[var(--text)]">
                    {t("marketplace.noBots")}
                  </p>
                  <p className="mt-1 text-[13px] text-[var(--muted)]">
                    {t("marketplace.noBotsHint")}
                  </p>
                </div>
              ) : (
                <>
                  {suggested.length > 0 && (
                    <div className="mb-4">
                      <p className="mb-2 text-xs font-medium text-[var(--muted)]">
                        {t("marketplace.suggestedForLink")}
                      </p>
                      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                        {suggested.map((tpl, i) => card(tpl, i))}
                      </div>
                    </div>
                  )}
                  {visible.length > 0 && (
                    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                      {visible.map((tpl, i) => card(tpl, suggested.length + i))}
                    </div>
                  )}
                </>
              )}
            </>
          )}

          {templates !== null && view.kind === "detail" && detail && (
            <article className="mx-auto mt-2 max-w-2xl">
              <div className="flex items-start gap-4">
                <BotAvatar
                  botId={`template-${detail.key}`}
                  avatarVariant={pkgDetail?.avatar_variant ?? detail.avatar_variant}
                  color={pkgDetail?.avatar_color ?? detail.avatar_color}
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
                    {detail.source === "community" && detail.author_handle && (
                      <button
                        type="button"
                        onClick={() =>
                          void openExternal(
                            detail.author_url ??
                              `https://github.com/${detail.author_handle}`,
                          )
                        }
                        className="ml-1.5 text-sm font-normal text-[var(--muted)] underline decoration-dotted underline-offset-2 transition hover:text-[var(--text)]"
                      >
                        @{detail.author_handle}
                      </button>
                    )}
                  </h2>
                  <p className="mt-1 text-sm leading-relaxed text-[var(--muted)]">
                    {detail.description}
                  </p>
                </div>
                <span className="flex flex-none items-start gap-2">
                  {shareButton(detail, true)}
                  {detail.source === "community"
                    ? communityAddButton(detail, true)
                    : addButton(detail, true, "marketplace.detail.addBot")}
                </span>
              </div>

              {addedKeys.has(detail.key) && (
                <p className="mt-4 rounded-xl bg-[rgb(var(--success-rgb)/0.1)] px-4 py-2.5 text-[13px] text-[var(--success)]">
                  {t("marketplace.detail.addedOk")}
                </p>
              )}

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.instructions")}
              </h3>
              <div className="mt-2 whitespace-pre-wrap rounded-2xl border border-[var(--border)] bg-[var(--surface-2)] p-4 text-sm leading-relaxed text-[var(--text)]">
                {detail.source === "community"
                  ? pkgFailed
                    ? t("marketplace.detail.packageUnavailable")
                    : (pkgDetail?.instructions ?? t("marketplace.loading"))
                  : detail.instructions}
              </div>

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.skills")}
              </h3>
              <div className="mt-2 flex flex-wrap gap-1.5">
                {(detail.source === "community" && pkgDetail
                  ? [
                      ...pkgDetail.skill_names,
                      ...pkgDetail.skills.map((s) => s.name),
                    ]
                  : detail.skill_names
                ).length === 0 ? (
                  <span className="text-sm text-[var(--muted)]">
                    {t("marketplace.detail.noSkills")}
                  </span>
                ) : (
                  (detail.source === "community" && pkgDetail
                    ? [
                        ...pkgDetail.skill_names,
                        ...pkgDetail.skills.map((s) => s.name),
                      ]
                    : detail.skill_names
                  ).map((s) => (
                    <span
                      key={s}
                      className="rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)]"
                    >
                      {s}
                    </span>
                  ))
                )}
              </div>

              {detail.source === "community" && pkgDetail && pkgDetail.requires.length > 0 && (
                <>
                  <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                    {t("marketplace.detail.requires")}
                  </h3>
                  <div className="mt-2 flex flex-wrap gap-1.5">
                    {pkgDetail.requires.map((r) => (
                      <span
                        key={r}
                        className="rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)]"
                      >
                        {r}
                      </span>
                    ))}
                  </div>
                </>
              )}

              <h3 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.detail.additionalDetails")}
              </h3>
              <p className="mt-2 text-sm text-[var(--text)]">
                {t("marketplace.detail.priceFree")}
              </p>
              {detail.source === "community" && (
                <dl className="mt-2 space-y-1 text-sm text-[var(--text)]">
                  <div className="flex gap-2">
                    <dt className="w-28 flex-none text-[var(--muted)]">
                      {t("marketplace.detail.version")}
                    </dt>
                    <dd>{detail.version ?? pkgDetail?.version ?? ""}</dd>
                  </div>
                  <div className="flex gap-2">
                    <dt className="w-28 flex-none text-[var(--muted)]">
                      {t("marketplace.detail.license")}
                    </dt>
                    <dd>{detail.license ?? pkgDetail?.license ?? ""}</dd>
                  </div>
                  <div className="flex gap-2">
                    <dt className="w-28 flex-none text-[var(--muted)]">
                      {t("marketplace.detail.author")}
                    </dt>
                    <dd>{t("marketplace.detail.sourceCommunity")}</dd>
                  </div>
                </dl>
              )}
              {detail.source === "community" && (
                <button
                  type="button"
                  onClick={() =>
                    void openExternal(
                      `https://github.com/TheOwlOps/BoomMarketplace/issues/new?title=${encodeURIComponent(
                        `Report listing: ${detail.key}`,
                      )}&body=${encodeURIComponent(
                        `Listing: ${detail.key}\nVersion: ${detail.version ?? ""}\n\nWhat is wrong with this listing?\n`,
                      )}`,
                    )
                  }
                  className="mt-4 text-[13px] text-[var(--muted)] underline decoration-dotted underline-offset-2 transition hover:text-[var(--text)]"
                >
                  {t("marketplace.detail.report")}
                </button>
              )}
            </article>
          )}
         </div>
        </div>
      </div>

      {reviewTpl && (
        <CommunityInstallDialog
          template={reviewTpl}
          onClose={() => setReviewTpl(null)}
          onInstalled={(bot) => {
            setAddedKeys((prev) => new Set(prev).add(reviewTpl.key));
            setReviewTpl(null);
            onBotAdded(bot);
          }}
        />
      )}
    </div>
  );
}
