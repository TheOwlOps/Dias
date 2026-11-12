/**
 * Marketplace — the bot-template catalog modal, Grok Bot style
 * (GROK_CLONE_SPEC.md, "Marketplace"):
 *
 *   - One modal (~860px, radius 24): header with title + close, a
 *     search input, a category chips row (All / Featured / one chip
 *     per category from the template data), and a 2–3 column card
 *     grid for bot templates.
 *   - Two tabs total: "Bots" (the template catalog) and
 *     "Connections". The Connections tab carries a segmented sub-nav
 *     with two segments: "Channels" — the channel/connector manager
 *     (ToolManager) that used to live under Settings → Plugins,
 *     mounted as-is, with its own nested connect dialogs (see the
 *     nested-overlay note at the Escape handler) — and "MCP
 *     Servers", the former standalone MCP tab: the curated MCP
 *     catalog (featured shelf + clearly-labelled community list),
 *     a paste-import box, and the installed-server management list.
 *     Each segment renders only while selected (unmount-on-switch,
 *     like the tabs). EVERY install from the MCP segment — catalog
 *     card, paste-import, or a boom:// deeplink queued by App.tsx —
 *     goes through the mandatory McpInstallReview modal first;
 *     nothing here installs directly.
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
 *     and carries the only commerce field Grok shows: "Price:
 *     0 USD". Add creates an independent copy of the template as a
 *     regular bot (recipe, not a clone — the backend strips
 *     secrets/memory/bindings at publish time).
 *
 * Data: GET /api/bot-templates (built-in + user-published, merged by
 * the backend); Add = POST /api/bot-templates/{key}/use.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, BadgeCheck, Check, Plus, Search, Store, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  approveStagedSkill,
  exportMcpServers,
  getMcpCatalog,
  getSkillMarketplace,
  listBotTemplates,
  previewMcpImport,
  stageMarketplaceSkill,
  useBotTemplate,
} from "../lib/api";
import type { SkillMarketEntry } from "../lib/api";
import type {
  Bot,
  BotTemplate,
  McpCatalogEntry,
  McpImportBlocked,
  McpImportPreview,
  McpRequiredSecret,
  McpServerConfig,
} from "../lib/types";
import { BotAvatar } from "./BotAvatar";
import { McpInstallReview } from "./McpInstallReview";
import { McpServerForm } from "./McpServerForm";
import { McpServers } from "./McpServers";
import { SshHosts } from "./SshHosts";
import ToolManager from "./ToolManager";
import { drainMcpReviews, subscribeMcpReviews } from "../lib/mcpReviewBus";

type View = { kind: "home" } | { kind: "detail"; key: string };

export type MarketplaceTab = "bots" | "connections";

/**
 * A sub-destination inside the Connections tab: opening with focus
 * "mcp" selects the Connections tab AND its MCP segment (used by the
 * boom://mcp/install deeplink and the palette's MCP command).
 */
export type MarketplaceFocus = "mcp";

type Tab = MarketplaceTab;

/** Segment of the Connections tab's sub-nav. */
type ConnSegment = "channels" | "mcp" | "skills" | "ssh";

/** Per-entry state of a marketplace skill install (existing pipeline:
 *  stage+scan → human approve → installed). */
interface SkillInstallState {
  phase: "idle" | "staging" | "staged" | "approving" | "installed" | "error";
  stagedNames: string[];
  message?: string;
}

/** One pending mandatory review, from any entry point. */
interface PendingReview {
  name: string;
  config: McpServerConfig;
  requiredSecrets?: McpRequiredSecret[];
  riskNotes?: string[];
  warnings?: string[];
  blockedReason?: string;
  toolCountEstimate?: number;
  meta?: { publisher?: string; license?: string; licenseNote?: string; version?: string };
}

/** Chip filter sentinels; any other value is a template category. */
const CHIP_ALL = "all";
const CHIP_FEATURED = "featured";

interface Props {
  onClose(): void;
  /** A template was added as a real bot — the parent refreshes the roster. */
  onBotAdded(bot: Bot): void;
  /**
   * Tab to open on. Applied per opening (SettingsModal-style): it
   * seeds the tab state at mount and is re-applied only when the
   * value changes to a new tab while mounted — it is not a
   * persistent controlled tab.
   */
  initialTab?: MarketplaceTab;
  /**
   * Sub-destination to open on, same per-open semantics as
   * initialTab: focus "mcp" seeds the Connections tab with its MCP
   * segment selected, and is re-applied only when the value changes
   * while mounted. Plain opens pass null (no focus).
   */
  initialFocus?: MarketplaceFocus | null;
}

export function Marketplace({ onClose, onBotAdded, initialTab, initialFocus }: Props) {
  const { t } = useLanguage();
  const [templates, setTemplates] = useState<BotTemplate[] | null>(null);
  const [view, setView] = useState<View>({ kind: "home" });
  const [chip, setChip] = useState<string>(CHIP_ALL);
  const [query, setQuery] = useState("");
  const [addingKey, setAddingKey] = useState<string | null>(null);
  const [addedKeys, setAddedKeys] = useState<ReadonlySet<string>>(new Set());

  /* ---------------- MCP Phase 1 state ---------------- */
  const [tab, setTab] = useState<Tab>(
    initialTab ?? (initialFocus === "mcp" ? "connections" : "bots"),
  );
  // Per-open initial tab: re-apply only when the opener asks for a
  // different tab while we are already mounted (e.g. a palette
  // command run over an open Marketplace). Tracked in a ref so the
  // mount-time value never overrides the deeplink drain below,
  // which may force the Connections tab's MCP segment right after
  // mount.
  const lastInitialTabRef = useRef(initialTab);
  useEffect(() => {
    if (initialTab && initialTab !== lastInitialTabRef.current) {
      setTab(initialTab);
    }
    lastInitialTabRef.current = initialTab;
  }, [initialTab]);
  // Connections sub-nav segment. Seeded by initialFocus at mount
  // (deeplink / palette MCP opens land directly on the MCP segment);
  // the channels segment is the default for plain Connections opens.
  const [connSegment, setConnSegment] = useState<ConnSegment>(
    initialFocus === "mcp" ? "mcp" : "channels",
  );
  // Per-open initial focus, same ref-tracked pattern as the tab:
  // re-apply only when the opener asks for a new focus while mounted.
  const lastInitialFocusRef = useRef(initialFocus ?? null);
  useEffect(() => {
    const focus = initialFocus ?? null;
    if (focus && focus !== lastInitialFocusRef.current) {
      setTab("connections");
      setConnSegment("mcp");
    }
    lastInitialFocusRef.current = focus;
  }, [initialFocus]);
  const dialogRef = useRef<HTMLDivElement>(null);
  // Exit motion (Grok-smooth, Son 2026-10-26): the same entrance/exit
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
  const [catalog, setCatalog] = useState<McpCatalogEntry[] | null>(null);
  const [skillEntries, setSkillEntries] = useState<SkillMarketEntry[] | null>(null);
  const [skillStates, setSkillStates] = useState<Record<string, SkillInstallState>>({});
  /** Client-side filter for the MCP catalog list (featured +
   *  community). At ~224 catalog entries the unfiltered list is
   *  unusable; this filters the already-loaded catalog — no new
   *  API calls. (The bots tab has its own separate `query`.) */
  const [catalogQuery, setCatalogQuery] = useState("");
  const [importText, setImportText] = useState("");
  const [importBusy, setImportBusy] = useState(false);
  const [importError, setImportError] = useState<string | null>(null);
  const [importBlocked, setImportBlocked] = useState<McpImportBlocked[]>([]);
  const [reviewQueue, setReviewQueue] = useState<PendingReview[]>([]);
  /** Add-custom-server form visibility (Wave 1). */
  const [addingServer, setAddingServer] = useState(false);
  /** Exported config document (mcpServers JSON, secrets blanked). */
  const [exportText, setExportText] = useState<string | null>(null);
  const [exportBusy, setExportBusy] = useState(false);
  const [exportCopied, setExportCopied] = useState(false);
  const [installedTick, setInstalledTick] = useState(0);
  /** Name of the most recently installed server: handed to
   *  McpServers so its list polls until that server's row settles
   *  (the install call returns before the async connect/baseline
   *  does — see lib/mcpSettle). */
  const [justInstalled, setJustInstalled] = useState<string | null>(null);

  /** Turn a finished import preview into queued mandatory reviews. */
  const enqueuePreview = useCallback((preview: McpImportPreview) => {
    if (preview.blocked.length > 0) {
      setImportBlocked((prev) => [...prev, ...preview.blocked]);
    }
    if (preview.servers.length > 0) {
      setTab("connections");
      setConnSegment("mcp");
      setReviewQueue((prev) => [
        ...prev,
        ...preview.servers.map((srv) => ({
          name: srv.name,
          config: srv.config,
          warnings: preview.warnings
            .filter((w) => w.server === undefined || w.server === srv.name)
            .map((w) => w.message),
        })),
      ]);
    }
  }, []);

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
    let live = true;
    getMcpCatalog()
      .then((cat) => {
        if (live) setCatalog(cat.entries);
      })
      .catch(() => {
        if (live) setCatalog([]);
      });
    return () => {
      live = false;
    };
  }, []);

  useEffect(() => {
    let live = true;
    getSkillMarketplace()
      .then((res) => {
        if (live) setSkillEntries(res.skills);
      })
      .catch(() => {
        if (live) setSkillEntries([]);
      });
    return () => {
      live = false;
    };
  }, []);

  /** Marketplace skill install, step 1: stage + security scan via
   *  the existing skill pipeline (nothing installs yet). */
  const stageSkillEntry = async (entry: SkillMarketEntry) => {
    setSkillStates((prev) => ({
      ...prev,
      [entry.name]: { phase: "staging", stagedNames: [] },
    }));
    try {
      const stagedNames = await stageMarketplaceSkill(entry);
      if (stagedNames.length === 0) {
        setSkillStates((prev) => ({
          ...prev,
          [entry.name]: { phase: "error", stagedNames: [], message: t("skills.noResults") },
        }));
        return;
      }
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: { phase: "staged", stagedNames, message: t("skills.stagedOk") },
      }));
    } catch (e) {
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: {
          phase: "error",
          stagedNames: [],
          message: e instanceof Error ? e.message : String(e),
        },
      }));
    }
  };

  /** Step 2 (the pipeline's human gate): approve every staged member. */
  const approveSkillEntry = async (entry: SkillMarketEntry) => {
    const state = skillStates[entry.name];
    if (!state || state.phase !== "staged") return;
    setSkillStates((prev) => ({ ...prev, [entry.name]: { ...state, phase: "approving" } }));
    try {
      for (const name of state.stagedNames) {
        await approveStagedSkill(name);
      }
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: { phase: "installed", stagedNames: state.stagedNames, message: t("skills.installedOk") },
      }));
    } catch (e) {
      setSkillStates((prev) => ({
        ...prev,
        [entry.name]: {
          phase: "error",
          stagedNames: state.stagedNames,
          message: e instanceof Error ? e.message : String(e),
        },
      }));
    }
  };

  const skillCard = (entry: SkillMarketEntry) => {
    const state: SkillInstallState = skillStates[entry.name] ?? { phase: "idle", stagedNames: [] };
    const busy = state.phase === "staging" || state.phase === "approving";
    return (
      <div
        key={entry.name}
        className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
      >
        <span className="min-w-0 truncate text-sm font-semibold text-[var(--text)]">
          {entry.name}
        </span>
        <span className="text-xs text-[var(--muted)]">
          {t("marketplace.by")} {entry.publisher}
        </span>
        <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
          {entry.description}
        </span>
        <span className="flex flex-wrap items-center gap-1.5">
          <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
            {entry.kind}
          </span>
          {entry.license && (
            <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
              {entry.license}
            </span>
          )}
          {entry.category && (
            <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
              {entry.category}
            </span>
          )}
        </span>
        {state.message && (
          <span
            className={`block text-xs leading-snug ${
              state.phase === "error" ? "text-[var(--danger)]" : "text-[var(--muted)]"
            }`}
          >
            {state.message}
          </span>
        )}
        {/* Exactly ONE primary button; its label follows the pipeline
            phase (stage → approve → installed). */}
        <span className="mt-auto pt-1">
          <button
            type="button"
            disabled={busy || state.phase === "installed"}
            onClick={() =>
              void (state.phase === "staged" ? approveSkillEntry(entry) : stageSkillEntry(entry))
            }
            className={`inline-flex h-[30px] items-center gap-1 rounded-full px-3.5 text-[13px] font-semibold transition ${
              state.phase === "installed"
                ? "bg-[var(--surface-2)] text-[var(--muted)]"
                : "bg-[var(--accent)] text-[var(--accent-fg)] hover:opacity-90 disabled:opacity-60"
            }`}
          >
            {state.phase === "installed" ? (
              <Check className="h-4 w-4" />
            ) : (
              <Plus className="h-4 w-4" />
            )}
            {state.phase === "installed"
              ? t("marketplace.added")
              : state.phase === "staged" || state.phase === "approving"
                ? t("skills.approve")
                : t("skills.install")}
          </button>
        </span>
      </div>
    );
  };

  // Deeplink reviews queued by App.tsx (boom://mcp/install): drain on
  // mount (cold start — App queued before we existed) and on every new
  // queue notification while mounted (warm start).
  useEffect(() => {
    const drain = () => {
      for (const preview of drainMcpReviews()) enqueuePreview(preview);
    };
    drain();
    return subscribeMcpReviews(drain);
  }, [enqueuePreview]);

  /**
   * Nested-overlay discipline for the Connections tab: ToolManager's
   * tree brings its own modal overlays (ChannelConnectDialog and the
   * tool RunModal at z-50, LoginFlowRenderer at z-[60]) and none of
   * them handle Escape themselves. They are rendered INSIDE this
   * dialog element, so:
   *  - Backdrop clicks are already contained: a sub-dialog's own
   *    backdrop handler closes the sub-dialog, and this dialog's
   *    onClick stopPropagation keeps the click from ever reaching
   *    the outer overlay's onClose (same structure SettingsModal
   *    used when it hosted them).
   *  - Escape is handled here: when a nested overlay is present,
   *    Escape must dismiss THAT dialog, not the Marketplace. The
   *    topmost nested overlay (highest z-index, latest in DOM on
   *    ties) is asked to close through its own backdrop click
   *    handler — every one of those overlays treats a backdrop
   *    click as "close" — so the dialog runs its exact normal
   *    close path (state cleanup included) and the Marketplace
   *    underneath stays open.
   */
  const topmostNestedOverlay = useCallback((): HTMLElement | null => {
    const root = dialogRef.current;
    if (!root) return null;
    const overlays = root.querySelectorAll<HTMLElement>(".fixed.inset-0");
    let best: HTMLElement | null = null;
    let bestScore = -Infinity;
    overlays.forEach((el, i) => {
      const z = Number.parseInt(getComputedStyle(el).zIndex || "0", 10) || 0;
      const score = z * 1000 + i;
      if (score > bestScore) {
        bestScore = score;
        best = el;
      }
    });
    return best;
  }, []);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // The review modal owns Escape while it is open.
      if (reviewQueue.length > 0) {
        setReviewQueue((prev) => prev.slice(1));
        return;
      }
      // A nested Connections dialog owns Escape while it is open:
      // dismiss it (via its own backdrop handler) and keep the
      // Marketplace alive underneath.
      const nested = topmostNestedOverlay();
      if (nested) {
        nested.click();
        return;
      }
      if (view.kind !== "home") setView({ kind: "home" });
      else requestCloseRef.current();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [view, onClose, reviewQueue.length, topmostNestedOverlay]);

  const runImportPreview = async () => {
    const text = importText.trim();
    if (text === "" || importBusy) return;
    setImportBusy(true);
    setImportError(null);
    try {
      const preview = await previewMcpImport(text);
      setImportText("");
      enqueuePreview(preview);
    } catch (e) {
      // Verbatim backend error — the user pasted it, they debug it.
      setImportError(e instanceof Error ? e.message : String(e));
    } finally {
      setImportBusy(false);
    }
  };

  /** Fetch the redacted mcpServers export document for display. */
  const runExport = async () => {
    if (exportBusy) return;
    setExportBusy(true);
    setExportCopied(false);
    try {
      const doc = await exportMcpServers();
      setExportText(JSON.stringify(doc, null, 2));
    } catch (e) {
      setExportText(e instanceof Error ? e.message : String(e));
    } finally {
      setExportBusy(false);
    }
  };

  const reviewFromCatalog = (entry: McpCatalogEntry) => {
    setReviewQueue((prev) => [
      ...prev,
      {
        name: entry.name,
        config: entry.config_template,
        requiredSecrets: entry.required_secrets,
        riskNotes: entry.risk_notes,
        toolCountEstimate: entry.tool_count_estimate,
        meta: {
          publisher: entry.publisher,
          license: entry.license,
          licenseNote: entry.license_note,
          version: entry.version,
        },
      },
    ]);
  };

  const keyBadgeLabel = (badge: McpCatalogEntry["key_badge"]): string =>
    t(`mcp.badge.${badge}`);

  const catalogQ = catalogQuery.trim().toLowerCase();
  const catalogMatches = (entry: McpCatalogEntry): boolean =>
    !catalogQ ||
    [entry.name, entry.description, entry.publisher, entry.id]
      .join(" ")
      .toLowerCase()
      .includes(catalogQ);
  const featuredEntries = (catalog ?? []).filter(
    (e) => e.featured && catalogMatches(e),
  );
  const communityEntries = (catalog ?? []).filter(
    (e) => !e.featured && catalogMatches(e),
  );

  const catalogCard = (entry: McpCatalogEntry) => (
    <div
      key={entry.id}
      className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
    >
      <span className="flex items-center gap-2">
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-[var(--text)]">
          {entry.name}
        </span>
        {/* C8: hosted entries legitimately carry version:"" — only
            render the badge when a version exists (no bare "v"). */}
        {entry.version ? (
          <span className="flex-none rounded-full bg-[var(--surface-2)] px-2 py-0.5 text-[11px] font-medium text-[var(--muted)]">
            v{entry.version}
          </span>
        ) : null}
      </span>
      <span className="flex items-center gap-1 text-xs text-[var(--muted)]">
        {t("marketplace.by")} {entry.publisher}
        {entry.verified && (
          <BadgeCheck className="h-3.5 w-3.5 flex-none text-[var(--link)]" aria-label={t("mcp.verified")} />
        )}
      </span>
      <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
        {entry.description}
      </span>
      <span className="flex flex-wrap items-center gap-1.5">
        <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
          {keyBadgeLabel(entry.key_badge)}
        </span>
        <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)]">
          {entry.license}
        </span>
        <span className="rounded-full border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--muted)]">
          {entry.transport}
        </span>
      </span>
      {entry.license_note && (
        <span className="block rounded-lg bg-[rgb(var(--warning-rgb)/0.1)] px-2.5 py-2 text-xs font-medium leading-snug text-[var(--warning)]">
          {entry.license_note}
        </span>
      )}
      {/* Install only when the entry carries an install hint
          (a served config_template with a command or a url);
          hint-less entries (e.g. source-only Community rows) get
          no button — as before, now shared by Featured + Community. */}
      {(entry.config_template.command || entry.config_template.url) ? (
        <span className="mt-auto pt-1">
          <button
            type="button"
            onClick={() => reviewFromCatalog(entry)}
            className="inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90"
          >
            <Plus className="h-4 w-4" />
            {t("mcp.catalog.install")}
          </button>
        </span>
      ) : (
        <span className="mt-auto" />
      )}
      {/* C9: source_url as a small text link (not a second button),
          under the chips/button area. */}
      {entry.source_url && (
        <span className="block">
          <a
            href={entry.source_url}
            target="_blank"
            rel="noreferrer"
            className="text-[13px] break-all text-[var(--link)] underline underline-offset-2"
          >
            {entry.source_url}
          </a>
        </span>
      )}
    </div>
  );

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

  const card = (tpl: BotTemplate) => {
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
      {includes && (
        <span className="block text-xs text-[var(--muted)]">{includes}</span>
      )}
      <span className="mt-auto flex items-center justify-between gap-2 pt-1">
        <span className="min-w-0 truncate text-xs text-[var(--muted)]">
          {tpl.category}
        </span>
        {addButton(tpl)}
      </span>
    </div>
    );
  };

  return (
    <div
      className={`fixed inset-0 z-50 flex items-stretch justify-center bg-black/60 p-4 sm:items-center ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={t("marketplace.title")}
      onClick={requestClose}
    >
      <div
        ref={dialogRef}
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
            {(
              [
                ["bots", t("marketplace.tabBots")],
                ["connections", t("settings.sections.connections")],
              ] as [Tab, string][]
            ).map(([value, label]) => (
              <button
                key={value}
                type="button"
                role="tab"
                aria-selected={tab === value}
                onClick={() => setTab(value)}
                className={`rounded-full border px-3.5 py-1.5 text-[13px] font-medium transition ${
                  tab === value
                    ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
                    : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
                }`}
              >
                {label}
              </button>
            ))}
          </div>
        )}

        {tab === "bots" && view.kind === "home" && templates !== null && templates.length > 0 && (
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
          {tab === "connections" && view.kind === "home" && (
            <div
              className="flex gap-2 pb-4"
              role="tablist"
              aria-label={t("marketplace.tabsLabel")}
            >
              {(
                [
                  ["channels", t("channels.header")],
                  ["mcp", t("mcp.title")],
                  ["skills", t("settings.sections.skills")],
                  ["ssh", t("marketplace.ssh.title")],
                ] as [ConnSegment, string][]
              ).map(([value, label]) => (
                <button
                  key={value}
                  type="button"
                  role="tab"
                  aria-selected={connSegment === value}
                  onClick={() => setConnSegment(value)}
                  className={`rounded-full border px-3.5 py-1.5 text-[13px] font-medium transition ${
                    connSegment === value
                      ? "border-transparent bg-[var(--accent)] text-[var(--accent-fg)]"
                      : "border-[var(--border)] text-[var(--text)] hover:bg-[var(--surface-2)]"
                  }`}
                >
                  {label}
                </button>
              ))}
            </div>
          )}

          {tab === "connections" && view.kind === "home" && connSegment === "channels" && (
            <ToolManager view="connections" />
          )}

          {tab === "connections" && view.kind === "home" && connSegment === "ssh" && (
            <SshHosts />
          )}

          {tab === "connections" && view.kind === "home" && connSegment === "skills" && (
            <div>
              {skillEntries === null ? (
                <p className="py-8 text-sm text-[var(--muted)]">{t("mcp.catalog.loading")}</p>
              ) : skillEntries.length === 0 ? (
                <p className="py-8 text-sm text-[var(--muted)]">{t("skills.noResults")}</p>
              ) : (
                <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  {skillEntries.map((entry) => skillCard(entry))}
                </div>
              )}
            </div>
          )}

          {tab === "connections" && view.kind === "home" && connSegment === "mcp" && (
            <div>
              <div className="flex items-center justify-between gap-3">
                <h2 className="text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                  {t("mcp.installed.title")}
                </h2>
                <button
                  type="button"
                  onClick={() => setAddingServer(true)}
                  className="inline-flex items-center gap-1 rounded-full bg-[var(--accent)] px-4 py-1.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90"
                >
                  <Plus className="h-4 w-4" aria-hidden="true" />
                  {t("mcp.add")}
                </button>
              </div>
              <div className="mt-3">
                <McpServers refreshTick={installedTick} settleName={justInstalled} />
              </div>

              <div className="relative mt-8">
                <Search
                  className="pointer-events-none absolute top-1/2 left-3 h-4 w-4 -translate-y-1/2 text-[var(--muted)]"
                  aria-hidden="true"
                />
                <input
                  type="search"
                  value={catalogQuery}
                  onChange={(e) => setCatalogQuery(e.target.value)}
                  placeholder={t("marketplace.searchPlugins")}
                  aria-label={t("marketplace.searchPlugins")}
                  className="w-full rounded-xl bg-[var(--surface-2)] py-2.5 pr-3 pl-9 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
                />
              </div>

              <h2 className="mt-4 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.catalog.featuredTitle")}
              </h2>
              {catalog === null ? (
                <p className="py-8 text-sm text-[var(--muted)]">{t("mcp.catalog.loading")}</p>
              ) : featuredEntries.length === 0 ? (
                <p className="py-8 text-sm text-[var(--muted)]">
                  {catalogQ ? t("marketplace.noPlugins") : t("mcp.catalog.empty")}
                </p>
              ) : (
                <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  {featuredEntries.map((entry) => catalogCard(entry))}
                </div>
              )}

              <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.catalog.communityTitle")}
              </h2>
              <p className="mt-1 text-[13px] text-[var(--warning)]">{t("mcp.catalog.communityWarning")}</p>
              {communityEntries.length === 0 ? (
                <p className="py-6 text-sm text-[var(--muted)]">
                  {catalogQ ? t("marketplace.noPlugins") : t("mcp.catalog.empty")}
                </p>
              ) : (
                <div className="mt-3 grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  {communityEntries.map((entry) => catalogCard(entry))}
                </div>
              )}
              <p className="mt-2 text-[13px] text-[var(--muted)]">
                {t("mcp.catalog.communityHint")}
              </p>

              <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.import.title")}
              </h2>
              <p className="mt-1 text-[13px] text-[var(--muted)]">{t("mcp.import.hint")}</p>
              <textarea
                value={importText}
                onChange={(e) => setImportText(e.target.value)}
                rows={6}
                spellCheck={false}
                placeholder={t("mcp.import.placeholder")}
                aria-label={t("mcp.import.title")}
                className="mt-3 w-full rounded-xl bg-[var(--surface-2)] p-3 font-mono text-[13px] text-[var(--text)] outline-none placeholder:text-[var(--muted)]"
              />
              {importError !== null && (
                <p className="mt-2 rounded-xl bg-[rgb(var(--danger-rgb)/0.1)] px-3.5 py-2.5 text-[13px] whitespace-pre-wrap text-[var(--danger)]">
                  {importError}
                </p>
              )}
              {importBlocked.length > 0 && (
                <div className="mt-3 rounded-xl border border-[rgb(var(--danger-rgb)/0.3)] bg-[rgb(var(--danger-rgb)/0.05)] px-3.5 py-3">
                  <p className="text-[13px] font-semibold text-[var(--danger)]">
                    {t("mcp.import.blockedTitle")}
                  </p>
                  <ul className="mt-1.5 space-y-1 text-[13px] text-[var(--text)]">
                    {importBlocked.map((b, i) => (
                      <li key={i}>
                        <span className="font-mono">{b.server ?? b.package}</span>
                        {b.package && b.server ? (
                          <span className="font-mono text-[var(--muted)]"> ({b.package})</span>
                        ) : null}
                        {": "}
                        {b.reason}
                      </li>
                    ))}
                  </ul>
                </div>
              )}
              <div className="mt-3 flex justify-end">
                <button
                  type="button"
                  disabled={importBusy || importText.trim() === ""}
                  onClick={() => void runImportPreview()}
                  className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
                >
                  {importBusy ? t("mcp.import.reviewing") : t("mcp.import.review")}
                </button>
              </div>

              <h2 className="mt-8 text-sm font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("mcp.export.title")}
              </h2>
              <p className="mt-1 text-[13px] text-[var(--muted)]">{t("mcp.export.hint")}</p>
              {exportText !== null && (
                <textarea
                  value={exportText}
                  readOnly
                  rows={8}
                  spellCheck={false}
                  aria-label={t("mcp.export.title")}
                  className="mt-3 w-full rounded-xl bg-[var(--surface-2)] p-3 font-mono text-[13px] text-[var(--text)] outline-none"
                />
              )}
              <div className="mt-3 flex justify-end gap-2">
                {exportText !== null && (
                  <button
                    type="button"
                    onClick={() => {
                      void navigator.clipboard
                        .writeText(exportText)
                        .then(() => setExportCopied(true))
                        .catch(() => setExportCopied(false));
                    }}
                    className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
                  >
                    {exportCopied ? t("mcp.export.copied") : t("mcp.export.copy")}
                  </button>
                )}
                <button
                  type="button"
                  disabled={exportBusy}
                  onClick={() => void runExport()}
                  className="rounded-full bg-[var(--accent)] px-5 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-40"
                >
                  {t("mcp.export.button")}
                </button>
              </div>
            </div>
          )}

          {tab === "bots" && templates === null && (
            <p className="py-16 text-center text-sm text-[var(--muted)]">
              {t("marketplace.loading")}
            </p>
          )}

          {tab === "bots" && templates !== null && templates.length === 0 && (
            <div className="py-16 text-center">
              <p className="text-sm font-medium text-[var(--text)]">
                {t("marketplace.catalogEmpty")}
              </p>
              <p className="mt-1 text-[13px] text-[var(--muted)]">
                {t("marketplace.catalogEmptyHint")}
              </p>
            </div>
          )}

          {tab === "bots" && templates !== null && templates.length > 0 && view.kind === "home" && (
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
                <p className="mt-4 rounded-xl bg-[rgb(var(--success-rgb)/0.1)] px-4 py-2.5 text-[13px] text-[var(--success)]">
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

      {/* Mandatory MCP install review — queued one at a time from the
          catalog, paste-import, or a boom:// deeplink. Rendered outside
          the marketplace backdrop so its own backdrop clicks only ever
          dismiss the review, never the whole Marketplace. */}
      {/* Add-custom-server form (Wave 1): builds a config and hands
          it to the SAME mandatory review queue below — the form
          itself installs nothing. */}
      {addingServer && (
        <div onClick={(e) => e.stopPropagation()}>
          <McpServerForm
            onCancel={() => setAddingServer(false)}
            onReview={(name, config) => {
              setAddingServer(false);
              setReviewQueue((prev) => [...prev, { name, config }]);
            }}
            onSaved={() => undefined}
          />
        </div>
      )}

      {reviewQueue.length > 0 && (
        <div onClick={(e) => e.stopPropagation()}>
          <McpInstallReview
            key={`${reviewQueue[0].name}-${reviewQueue.length}`}
            {...reviewQueue[0]}
            onCancel={() => setReviewQueue((prev) => prev.slice(1))}
            onDone={(name) => {
              setReviewQueue((prev) => prev.slice(1));
              setJustInstalled(name);
              setInstalledTick((n) => n + 1);
            }}
          />
        </div>
      )}
    </div>
  );
}
