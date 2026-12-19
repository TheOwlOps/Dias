/**
 * BotPanel — right-side info panel shown when chatting with a bot.
 *
 * MausBot panel language (owner directive, 2026-11-06; design
 * studied from OpenMausBot, Apache-2.0, values re-implemented in
 * Dias's token CSS): round header buttons top-right, a centred
 * avatar with the bot's name and label under it, then three quiet
 * text tabs — Details (channels, routines, and the heavy blocks
 * seated behind nav rows: system prompt, allowed senders,
 * admission decisions — each opens in a dialog), Library (results,
 * skills, allowed tools) and Computer (screen, machine folders).
 * Sections are a quiet label above one subtle grouped card.
 * Inline editing lives in Details, including the bot's Rogue
 * character (the shared CharacterPicker in the hero).
 */
import { type Bot, type BotDraft } from "../lib/types";
import { botCharacter, BotAvatar } from "./BotAvatar";
import {
  ChevronRight,
  Share2,
  X,
  Radio,
  FileText,
  Users,
  Activity,
  ClipboardList,
  ListChecks,
  KeyRound,
  Check,
  Settings2,
} from "lucide-react";
import { useLanguage } from "../lib/language";
import { useBotIdentity } from "../lib/botIdentity";
import {
  useState,
  useEffect,
  useRef,
  useCallback,
  type PointerEvent as ReactPointerEvent,
  type KeyboardEvent as ReactKeyboardEvent,
  type CSSProperties,
} from "react";
import { loadPanelWidth, clampPanelWidth, savePanelWidth, PANEL_WIDTH_MIN, PANEL_WIDTH_MAX } from "../lib/botLibrary";
import { apiAuthHeaders, API_BASE, updateBot } from "../lib/api";
import { CharacterPicker } from "./CharacterPicker";
import ChannelLogo, { CHANNEL_LABELS } from "./ChannelLogo";
import { BotRoutines } from "./BotPanel/Routines";
import { BotSubagents, BotWaitingParks, BotColdDms, BotPriceWatches } from "./BotPanel/Activity";
import BotSuperAgent from "./BotSuperAgent";
import { BotInitiative } from "./BotInitiative";
import { BotProactive } from "./BotProactive";
import BotPrimary from "./BotPrimary";
import { BotGoalPanel } from "./BotGoalPanel";
import { BotUsageSection } from "./BotUsageSection";
import BotMarketplaceCard from "./BotMarketplaceCard";
import { BotLibrary } from "./BotPanel/Library";
import { BotScreenCard, GrantedFolders } from "./BotPanel/Computer";
import ShareTemplateDialog from "./ShareTemplateDialog";
import { BotPanelDialog } from "./BotPanel/Dialog";
import { BotActivityPanel } from "./BotActivityPanel";
import { BotAllowedSenders, BotAdmissionDecisions } from "./BotPanel/Access";
import { BotSshHosts } from "./BotSshHosts";
import "./BotPanel.css";
export { BotLibrary } from "./BotPanel/Library";
export {
  type RoutineTrigger,
  type RoutineRateLimit,
  type CronJobView,
  type RoutineHistoryEntry,
  type RoutineDraft,
  type RoutineDisplayState,
  routineDisplayState,
  routineEpochMs,
  routineHistorySourceLabel,
  routineTranscriptWindow,
  filterRoutineTranscript,
  type RoutineTriggerKind,
  type LocationOn,
  isValidLocationTrigger,
  type AcceptMode,
  type RoutineCreateInput,
  type RoutineCreateTrigger,
  buildRoutineCreateBody,
  type RoutineDraftFormState,
  routineDraftToForm,
  routineTriggerSummary,
  routineWebhookUrl,
  routineRateLimitText,
} from "./BotPanel/routineModel";
export {
  isDeferredRoutineTicket,
  deferredTicketReasonKey,
  parkKindKey,
  dmStatusKey,
  BotSubagents,
  BotDeferredTickets,
  BotWaitingParks,
  BotPriceWatches,
  BotColdDms,
} from "./BotPanel/Activity";
export { type BotScreenStateKind, type BotScreenState, botScreenState } from "./BotPanel/Computer";
export { AcceptModeControl, BotRoutines, RoutineTranscript } from "./BotPanel/Routines";
export { BotAllowedSenders, BotAdmissionDecisions } from "./BotPanel/Access";

export interface BotPanelProps {
  bot: Bot;
  onClose(): void;
  /** Wave 3: routine-draft auto-open signal from App (draft id). */
  routineDraftSignal?: string | null;
  /** Wave 4: bumped on every transcript draft-card click so the
   *  (signal, nonce) pair re-opens the editor even for a draft whose
   *  id the one-time auto-open already consumed. */
  routineDraftSignalNonce?: number;
  /** Called after the bot is updated — parent refreshes the roster. */
  onBotUpdated(bot: Bot): void;
  /** Called when a change affects the WHOLE roster, not just this
   * bot (Primary Bot designation moves between bots) — the parent
   * refetches the full roster so the previous holder's badge flips. */
  onRosterRefresh?(): void;
  /** True while THIS bot is mid-turn in the 1:1 chat (App's
   *  turn-active signal). Drives the usage section's live state. */
  botWorking?: boolean;
  /** Opens the unified Tasks panel (owned by App): the roster-wide
   *  roll-up of the background work whose per-bot slices live in
   *  this panel (routines, subagent jobs, goal runs). Optional —
   *  the nav row renders only when a host wires it. */
  onOpenTasks?: () => void;
}

/** Editor field values backing the BotPanel edit form. */
export interface BotEditFields {
  name: string;
  description: string;
  systemPrompt: string;
  providerId: string;
  model: string;
  /** Rogue character id picked in the edit form, or the bot's
   *  stored variant when untouched. */
  avatarVariant: string | null;
}

/**
 * Build the PUT /api/bots/{id} draft for an edit-save. Fields the panel
 * does not edit (tools, channel bindings) round-trip from the
 * bot unchanged. Picking a Rogue character clears a custom emoji
 * avatar — the character is what shows. Provider/model come from the editor state, which the
 * panel seeds from the bot (`bot.provider_id ?? ""`), so a save that
 * never touched them sends the bot's pinned values back verbatim —
 * sending "" instead would clear the pin (storage treats an empty
 * string as an explicit clear). Exported for tests.
 */
export function buildBotEditDraft(bot: Bot, fields: BotEditFields): BotDraft {
  return {
    name: fields.name.trim(),
    description: fields.description.trim(),
    system_prompt: fields.systemPrompt,
    avatar_emoji:
      fields.avatarVariant && botCharacter(bot.id, fields.avatarVariant).id === fields.avatarVariant
        ? ""
        : (bot.avatar_emoji ?? ""),
    avatar_variant: fields.avatarVariant,
    avatar_color: bot.avatar_color ?? null,
    allowed_tools: bot.allowed_tools ?? [],
    denied_tools: bot.denied_tools ?? [],
    channel_bindings: bot.channel_bindings ?? [],
    ssh_host_ids: bot.ssh_host_ids ?? [],
    provider_id: fields.providerId || "",
    model: fields.model.trim() || "",
  };
}

/**
 * One quiet navigation row: a 28px icon tile, a
 * 14px medium label, an optional right-aligned value, and a
 * tertiary chevron. Rows stack inside a .botpanel-card with
 * hairline dividers.
 */
function BotPanelNavRow({
  icon,
  label,
  value,
  onClick,
}: {
  icon: React.ReactNode;
  label: string;
  value?: string;
  onClick(): void;
}) {
  return (
    <button type="button" className="botpanel-navrow" onClick={onClick}>
      <span className="botpanel-navrow-icon" aria-hidden="true">{icon}</span>
      <span className="botpanel-navrow-label">{label}</span>
      {value && <span className="botpanel-navrow-value">{value}</span>}
      <ChevronRight size={15} className="botpanel-navrow-chevron" aria-hidden="true" />
    </button>
  );
}

export default function BotPanel({ bot, onClose, onBotUpdated, onRosterRefresh, routineDraftSignal, routineDraftSignalNonce, botWorking, onOpenTasks }: BotPanelProps) {
  const { t } = useLanguage();
  // Identity colour scope for the whole panel: the hero glow and the
  // usage chart read --bot-graphic from the panel root (the resolver
  // in lib/botIdentity — stored look colour first, else the id hash).
  const { style: identityStyle } = useBotIdentity(bot.id, bot.avatar_color);
  const [editing, setEditing] = useState(false);
  const [name, setName] = useState(bot.name);
  const [description, setDescription] = useState(bot.description ?? "");
  const [systemPrompt, setSystemPrompt] = useState(bot.system_prompt ?? "");
  // Rogue character editing: seeded from the stored variant;
  // the picker reports a character id, saved as avatar_variant.
  const [avatarVariant, setAvatarVariant] = useState<string | null>(bot.avatar_variant ?? null);
  const [providerId, setProviderId] = useState<string>(bot.provider_id ?? "");
  const [model, setModel] = useState<string>(bot.model ?? "");
  const [providers, setProviders] = useState<Array<{ id: string; name: string; models: string[]; saved_model?: string | null }>>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [shareOpen, setShareOpen] = useState(false);
  // Panel seating: the panel's heavy blocks (system
  // prompt, allowed senders, admission decisions) sit behind quiet
  // nav rows and open in a dialog — never as full-height walls.
  const [panelDialog, setPanelDialog] = useState<null | "senders" | "activity" | "ssh" | "botActivity">(null);
  // W5: the system prompt edits in place (expand under its nav row),
  // not in a read-only dialog; Admission keeps its dialog (D-6).
  const [promptOpen, setPromptOpen] = useState(false);

  // Switching bots must not leak the previous bot's edit session
  // The panel stays mounted while App swaps
  // the `bot` prop, and the edit fields were seeded only once from
  // the initial bot — a mid-edit switch showed bot A's unsaved
  // name/prompt/provider on bot B, and Save would have written
  // A's identity onto B. Reset the whole edit session per bot.
  useEffect(() => {
    setEditing(false);
    setName(bot.name);
    setDescription(bot.description ?? "");
    setSystemPrompt(bot.system_prompt ?? "");
    setProviderId(bot.provider_id ?? "");
    setModel(bot.model ?? "");
    setAvatarVariant(bot.avatar_variant ?? null);
    setError(null);
    setShareOpen(false);
    setPanelDialog(null);
    // Only the bot identity drives the reset; the field values are
    // re-seeded FROM the new bot, not tracked as deps.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [bot.id]);

  // Panel layout: one content area under three small tabs —
  // Details | Library | Computer.
  const [tab, setTab] = useState<"details" | "library" | "computer">("details");
  // Wave 3 panel shell: user-resizable width (persisted) on wide
  // layouts; below 1024px the panel becomes a right drawer over a
  // backdrop instead of vanishing (CSS in BotPanel.css).
  const [panelWidth, setPanelWidth] = useState<number>(() => loadPanelWidth());
  const [resizing, setResizing] = useState(false);
  const [narrow, setNarrow] = useState<boolean>(
    () =>
      typeof window !== "undefined" &&
      typeof window.matchMedia === "function" &&
      window.matchMedia("(max-width: 1023px)").matches,
  );

  useEffect(() => {
    if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
    const mq = window.matchMedia("(max-width: 1023px)");
    setNarrow(mq.matches);
    const onChange = (e: MediaQueryListEvent) => setNarrow(e.matches);
    mq.addEventListener("change", onChange);
    return () => mq.removeEventListener("change", onChange);
  }, []);

  // Exit motion (house pattern, cf. SettingsModal): closing plays
  // the slide/fade-out pair on the modal-exit token and only then
  // reports the close upward, so the parent unmount lands after the
  // exit has played — the panel used to vanish in one frame while
  // its entrance cascaded. A bot switch mid-close cancels the exit:
  // the user picked another bot, so the panel stays for it.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  const requestClose = useCallback(() => {
    if (closeTimer.current !== null) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(() => {
      closeTimer.current = null;
      onCloseRef.current();
    }, 200);
  }, []);
  useEffect(() => {
    setClosing(false);
    if (closeTimer.current !== null) {
      window.clearTimeout(closeTimer.current);
      closeTimer.current = null;
    }
  }, [bot.id]);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );

  // Drawer mode: Escape closes through the same path as the X button.
  useEffect(() => {
    if (!narrow) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") requestClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [narrow, requestClose]);

  const startResize = (e: ReactPointerEvent) => {
    e.preventDefault();
    const startX = e.clientX;
    const startW = panelWidth;
    setResizing(true);
    const onMove = (ev: PointerEvent) => {
      setPanelWidth(clampPanelWidth(startW + (startX - ev.clientX)));
    };
    const onUp = (ev: PointerEvent) => {
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      setResizing(false);
      savePanelWidth(startW + (startX - ev.clientX));
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const onResizeKey = (e: ReactKeyboardEvent) => {
    const step = e.shiftKey ? 40 : 10;
    let next: number | null = null;
    if (e.key === "ArrowLeft") next = panelWidth + step;
    else if (e.key === "ArrowRight") next = panelWidth - step;
    else if (e.key === "Home") next = PANEL_WIDTH_MIN;
    else if (e.key === "End") next = PANEL_WIDTH_MAX;
    if (next !== null) {
      e.preventDefault();
      const w = clampPanelWidth(next);
      setPanelWidth(w);
      savePanelWidth(w);
    }
  };

  useEffect(() => {
    void apiAuthHeaders()
      .then((h) => fetch(`${API_BASE}/api/providers`, { headers: { ...h } }))
      .then((r) => (r.ok ? r.json() : null))
      .then((b) => { if (b?.providers) setProviders(b.providers); })
      .catch(() => {});
  }, []);

  const channels = bot.channel_bindings ?? [];
  const senderCount = (bot.sender_allowlist ?? []).length;

  const startEdit = () => {
    setTab("details");
    setName(bot.name);
    setDescription(bot.description ?? "");
    setSystemPrompt(bot.system_prompt ?? "");
    setProviderId(bot.provider_id ?? "");
    setModel(bot.model ?? "");
    setAvatarVariant(bot.avatar_variant ?? null);
    setError(null);
    setEditing(true);
  };

  const saveEdit = async () => {
    if (!name.trim()) {
      setError(t("bot.nameEmpty"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const updated = await updateBot(bot.id, buildBotEditDraft(bot, {
        name,
        description,
        systemPrompt,
        providerId,
        model,
        avatarVariant,
      }));
      setEditing(false);
      onBotUpdated(updated);
    } catch (e) {
      setError(e instanceof Error ? e.message : t("bot.saveFailed"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      {narrow && (
        <div
          className={`botpanel-backdrop${closing ? " is-closing" : ""}`}
          aria-hidden="true"
          onClick={requestClose}
        />
      )}
      <aside
        className={`botpanel${narrow ? " is-drawer" : ""}${resizing ? " is-resizing" : ""}${closing ? " is-closing" : ""}`}
        style={{ "--botpanel-width": `${panelWidth}px`, ...identityStyle } as CSSProperties}
        aria-label={`${t("bot.panelAria")} ${bot.name}`}
      >
        {!narrow && (
          <div
            className="botpanel-resize"
            role="separator"
            aria-orientation="vertical"
            aria-label={t("botPanel.panel.resize")}
            aria-valuemin={PANEL_WIDTH_MIN}
            aria-valuemax={PANEL_WIDTH_MAX}
            aria-valuenow={panelWidth}
            tabIndex={0}
            data-tauri-drag-region="false"
            onPointerDown={startResize}
            onKeyDown={onResizeKey}
          />
        )}
      <div className="botpanel-topbar" data-tauri-drag-region="deep">
        <button data-tauri-drag-region="false"
          type="button"
          className="botpanel-close"
          onClick={() => setShareOpen(true)}
          aria-label={t("marketplace.share.button")}
        >
          <Share2 size={16} />
        </button>
        <button data-tauri-drag-region="false"
          type="button"
          className="botpanel-close"
          onClick={requestClose}
          aria-label={t("bot.closePanel")}
        >
          <X size={16} />
        </button>
      </div>

      <div className="botpanel-hero">
        {/* Identity glow (design §5.5): the one aurora recipe, behind
            the hero avatar, in this bot's colour. */}
        <div className="bot-glow bot-glow--sm" aria-hidden="true" />
        <BotAvatar
          botId={bot.id}
          avatarVariant={editing ? avatarVariant : bot.avatar_variant}
          name={bot.name}
          emoji={editing ? undefined : bot.avatar_emoji}
          size={64}
          status="online"
          color={bot.avatar_color ?? undefined}
        />
        {editing ? (
          <input
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="botpanel-input"
            placeholder={t("bot.nameLabel")}
            disabled={busy}
            aria-label={t("bot.nameLabel")}
          />
        ) : (
          <h2 className="botpanel-name">{bot.name}</h2>
        )}
        {editing ? (
          <textarea
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            className="botpanel-textarea botpanel-label-input"
            placeholder={t("botPanel.addLabel")}
            rows={2}
            disabled={busy}
            aria-label={t("bot.descriptionLabel")}
          />
        ) : bot.description?.trim() ? (
          <p className="botpanel-label">{bot.description}</p>
        ) : (
          <p className="botpanel-label is-empty">{t("botPanel.addLabel")}</p>
        )}
      </div>

      {editing && (
        <div className="px-4 pb-3">
          <CharacterPicker
            value={botCharacter(bot.id, avatarVariant).id}
            onPick={setAvatarVariant}
            columns={6}
          />
        </div>
      )}

      <nav className="botpanel-tabs" role="tablist" aria-label={t("bot.title")}>
        {(["details", "library", "computer"] as const).map((id) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={tab === id}
            className={`botpanel-tab${tab === id ? " is-active" : ""}`}
            onClick={() => setTab(id)}
          >
            {t(`botPanel.tab${id.charAt(0).toUpperCase()}${id.slice(1)}`)}
          </button>
        ))}
      </nav>

      <div className="botpanel-tabbody">
        {tab === "details" && (
          <>

                {!editing && channels.length > 0 && (
                  <div className="botpanel-section">
                    <h3 className="botpanel-section-title">
                      <Radio size={14} aria-hidden="true" />
                      {t("bot.connectedChannels")}
                    </h3>
                    <div className="botpanel-card botpanel-card-padded">
                      <div className="botpanel-chips" role="list" aria-label={t("bot.connectedChannels")}>
                        {channels.map((c) => (
                          <span key={c} className="botpanel-chip botpanel-chip-channel" role="listitem">
                            <ChannelLogo channelId={c} size={16} />
                            {CHANNEL_LABELS[c.toLowerCase()] ?? c}
                          </span>
                        ))}
                      </div>
                    </div>
                  </div>
                )}

            {/* Wave 3: Routines sit ABOVE the System prompt section. */}
            <BotRoutines botId={bot.id} channels={channels} routineDraftSignal={routineDraftSignal} routineDraftSignalNonce={routineDraftSignalNonce} isPrimary={bot.is_primary === true} />

            {/* Subagent design W3: delegated background work, next to Routines. */}
            <BotSubagents botId={bot.id} />

            {/* Super Agent: the master switch for this bot's whole
                autonomy package — it sits ABOVE the per-layer
                sections (Initiative, Goal) it bundles. */}
            <BotSuperAgent bot={bot} onBotUpdated={onBotUpdated} />

            {/* Initiative-lite: proactive suggestion switches (global
                default + this bot's override), next to the job record
                whose failures feed the suggestions. */}
            <BotInitiative botId={bot.id} initialOverride={bot.initiative_enabled ?? null} />

            {/* Proactive Messages: bot-initiated DM notes (global
                default + this bot's override + the daily cap). */}
            <BotProactive botId={bot.id} initialOverride={bot.proactive_enabled ?? null} superAgent={bot.super_agent ?? false} />

            {/* Primary Bot (design §3.1): the roster's main point of
                contact — designated here, by the owner, only. */}
            <BotPrimary bot={bot} onBotUpdated={onBotUpdated} onRosterRefresh={onRosterRefresh} />
            <BotGoalPanel botId={bot.id} />

            {/* Q1: the bot's own usage — same ledger its my_usage
                tool reads; per-bot detail lives with the bot. */}
            <BotUsageSection botId={bot.id} working={botWorking} />

            {/* Marketplace Đường A W5: provenance / withdrawal /
                update card — renders only for catalog installs. */}
            <BotMarketplaceCard botId={bot.id} />

            {/* Q3 UI: what this bot is waiting on the owner for
                (durable park registry) — read-only visibility; the
                decision itself stays on the transcript card. */}
            <BotWaitingParks botId={bot.id} />

            {/* Q3 UI: this bot's cold bot-to-bot DMs — read-only
                inbox over the durable bot_dms ledger. */}
            <BotColdDms botId={bot.id} />

            {/* Deal Watcher: this bot's price watches + drop
                alerts — the owner surface for the price_watch tool. */}
            <BotPriceWatches botId={bot.id} />

            {editing && (
              <>
                <div className="botpanel-section">
                  <div className="botpanel-card botpanel-card-padded botpanel-edit-fields">
                  <div className="botpanel-field">
                    <span className="botpanel-field-label">{t("bot.providerLabel")}</span>
                    <select
                      value={providerId}
                      onChange={(e) => { setProviderId(e.target.value); setModel(""); }}
                      className="botpanel-routine-input"
                      disabled={busy}
                      aria-label={t("bot.providerLabel")}
                    >
                      <option value="">{t("bot.useGlobalProvider")}</option>
                      {providers.map((p) => (
                        <option key={p.id} value={p.id}>{p.name}</option>
                      ))}
                    </select>
                  </div>
                  <div className="botpanel-field">
                    <span className="botpanel-field-label">{t("bot.modelLabel")}</span>
                    <input
                      value={model}
                      onChange={(e) => setModel(e.target.value)}
                      className="botpanel-routine-input"
                      placeholder={t("bot.modelPlaceholder")}
                      disabled={busy || !providerId}
                      aria-label={t("bot.modelLabel")}
                      list={`bot-model-${bot.id}`}
                    />
                    <datalist id={`bot-model-${bot.id}`}>
                      {(providers.find((p) => p.id === providerId)?.models ?? []).map((m) => (
                        <option key={m} value={m} />
                      ))}
                    </datalist>
                  </div>
                  </div>
                </div>
                <div className="botpanel-section">
                  <h3 className="botpanel-section-title">{t("bot.systemPrompt")}</h3>
                  <div className="botpanel-card botpanel-card-padded">
                  <textarea
                    value={systemPrompt}
                    onChange={(e) => setSystemPrompt(e.target.value)}
                    className="botpanel-textarea"
                    placeholder={t("bot.systemPromptPlaceholder")}
                    rows={6}
                    disabled={busy}
                    aria-label={t("bot.systemPrompt")}
                  />
                  </div>
                </div>
              </>
            )}

            {/* Panel seating: the heavy blocks live behind quiet
                nav rows in one card and open in a dialog — the
                Details tab stays a short, scannable stack. */}
            <div className="botpanel-card botpanel-navcard">
              {!editing && (
                <BotPanelNavRow
                  icon={<FileText size={15} />}
                  label={t("bot.systemPrompt")}
                  onClick={() => setPromptOpen((open) => !open)}
                />
              )}
              {!editing && promptOpen && (
                <div className="botpanel-prompt-editor">
                  <textarea
                    value={systemPrompt}
                    onChange={(e) => setSystemPrompt(e.target.value)}
                    className="botpanel-textarea"
                    placeholder={t("bot.systemPromptPlaceholder")}
                    rows={6}
                    disabled={busy}
                    aria-label={t("bot.systemPrompt")}
                  />
                  <div className="botpanel-draft-actions">
                    <button
                      type="button"
                      className="botpanel-pill-btn"
                      disabled={busy}
                      onClick={() => {
                        // saveEdit persists every field from state —
                        // in view mode the other fields still mirror
                        // the bot, so this saves just the prompt in
                        // effect. On failure the panel error banner
                        // shows and the draft stays in state.
                        void saveEdit();
                        setPromptOpen(false);
                      }}
                    >
                      {t("providers.save")}
                    </button>
                    <button
                      type="button"
                      className="botpanel-ghost-btn"
                      disabled={busy}
                      onClick={() => {
                        setSystemPrompt(bot.system_prompt ?? "");
                        setPromptOpen(false);
                      }}
                    >
                      {t("common.cancel")}
                    </button>
                  </div>
                </div>
              )}
              <BotPanelNavRow
                icon={<Users size={15} />}
                label={t("botPanel.admission.title")}
                value={senderCount > 0 ? String(senderCount) : undefined}
                onClick={() => setPanelDialog("senders")}
              />
              <BotPanelNavRow
                icon={<Activity size={15} />}
                label={t("botPanel.admission.decisionsTitle")}
                onClick={() => setPanelDialog("activity")}
              />
              <BotPanelNavRow
                icon={<ClipboardList size={15} />}
                label={t("botPanel.activity.title")}
                onClick={() => setPanelDialog("botActivity")}
              />
              {onOpenTasks && (
                <BotPanelNavRow
                  icon={<ListChecks size={15} />}
                  label={t("tasks.title")}
                  onClick={() => onOpenTasks()}
                />
              )}
              <BotPanelNavRow
                icon={<KeyRound size={15} />}
                label={t("botPanel.ssh.title")}
                value={
                  (bot.ssh_host_ids ?? []).length > 0
                    ? String((bot.ssh_host_ids ?? []).length)
                    : undefined
                }
                onClick={() => setPanelDialog("ssh")}
              />
            </div>
          </>
        )}

        {tab === "library" && <BotLibrary bot={bot} />}

        {tab === "computer" && (
          <>
            <BotScreenCard bot={bot} />
            <GrantedFolders botId={bot.id} />
          </>
        )}
      </div>

      {error && (
        <p className="botpanel-error" role="alert">
          {error}
        </p>
      )}

      <div className="botpanel-footer">
        {editing ? (
          <>
            <button
              type="button"
              className="botpanel-edit-btn botpanel-save-btn"
              onClick={saveEdit}
              disabled={busy}
            >
              <Check size={15} aria-hidden="true" />
              {busy ? t("bot.saving") : t("providers.save")}
            </button>
            <button
              type="button"
              className="botpanel-edit-btn"
              onClick={() => setEditing(false)}
              disabled={busy}
            >
              {t("common.cancel")}
            </button>
          </>
        ) : (
          <button
            type="button"
            className="botpanel-edit-btn"
            onClick={startEdit}
          >
            <Settings2 size={15} aria-hidden="true" />
            {t("bot.edit")}
          </button>
        )}
      </div>

      <ShareTemplateDialog
        bot={bot}
        open={shareOpen}
        onClose={() => setShareOpen(false)}
      />

      {panelDialog === "botActivity" && (
        <BotPanelDialog label={t("botPanel.activity.title")} onClose={() => setPanelDialog(null)}>
          <BotActivityPanel botId={bot.id} />
        </BotPanelDialog>
      )}

      {panelDialog === "senders" && (
        <BotPanelDialog label={t("botPanel.admission.title")} onClose={() => setPanelDialog(null)}>
          <BotAllowedSenders bot={bot} channels={channels} onBotUpdated={onBotUpdated} />
        </BotPanelDialog>
      )}

      {panelDialog === "activity" && (
        <BotPanelDialog label={t("botPanel.admission.decisionsTitle")} onClose={() => setPanelDialog(null)}>
          <BotAdmissionDecisions botId={bot.id} />
        </BotPanelDialog>
      )}

      {panelDialog === "ssh" && (
        <BotPanelDialog label={t("botPanel.ssh.title")} onClose={() => setPanelDialog(null)}>
          <BotSshHosts bot={bot} onBotUpdated={onBotUpdated} />
        </BotPanelDialog>
      )}
      </aside>
    </>
  );
}
