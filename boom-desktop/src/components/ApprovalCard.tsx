/**
 * Approval decision surfaces (broker-takeover DESIGN §2/§3/§6) —
 * Wave 4: the cards live IN the DM transcript, not in a stack at the
 * composer throat.
 *
 * Pieces:
 * - `useApprovalsSurface(botId, rosterBotIds)` — the polling data
 *   hook (2s cadence, same as the old composed card): GET
 *   /api/approvals + GET /api/tickets?state=needs_human, scoped to
 *   ONE bot's DM: this bot's pendings/tickets PLUS the orphan bucket
 *   (lib/approvalPlacement.ts `pendingVisibleInDm` — bot_id null
 *   legacy, bot_id "main" from bot-less main-chat turns, and ids no
 *   longer in the roster, i.e. deleted bots; review F1). Orphans
 *   render at the end of whichever DM is open — the same treatment
 *   legacy pendings always had — while another EXISTING bot's
 *   pendings stay scoped to that bot's own DM.
 *   Decide/requeue/discard/revoke handlers post by id,
 *   exactly as before: decisions are server-side by pending id, so
 *   the card's placement never affects which parked turn resumes.
 * - `ApprovalPendingCardView` / `NeedsHumanTicketCardView` — one card
 *   each, rendered by ChatView at the position `placePendings`
 *   derives (lib/approvalPlacement.ts): anchored after the user
 *   message that opened the turn, or in-flow at the transcript end
 *   for channel-/routine-/ticket-born pendings.
 * - `AutoReviewSection` — the Auto Review entry at the end of the
 *   transcript (Wave S1, G1): at rest ONE compact row ("Tool
 *   approvals · Auto Review: On/Off" + chevron); the full rules
 *   editor (enable toggle + rules + the fixed honest note) opens
 *   from it as an anchored popover, never in-flow, so the
 *   transcript never grows. The same row backs the first-enable
 *   flow (item 3) — one component, every surface.
 * - `ApprovalsEndArea` — notice + saved grants + AutoReviewSection:
 *   the approvals area at the end of the transcript. It renders
 *   (with the compact Auto Review row) even when nothing is
 *   pending, so an owner with no pendings can always reach
 *   first-enable from the DM in one click.
 *
 * Card invariants (unchanged from the throat era):
 * - kind "consent" (credential fill): VISIBLY DISTINCT card, exactly
 *   TWO buttons (Allow once / Deny) — no remember affordance anywhere
 *   (consent can never create a grant, DESIGN §6). Every visible
 *   string is app-authored; the ONLY interpolated variable is the
 *   pending's summary — the bare hostname token the server derived
 *   via normalize_host (empty summary → the dedicated no-host
 *   string). Wording branches on the pending's tool:
 *   `browser_fill_saved_login` gets the saved-login strings,
 *   `browser_type` (Phase 5 password typing) the typed strings.
 * - kind "broker": server-provided plain-text summary + Allow once /
 *   Allow + remember this exact action / Deny.
 * - Auto Review stays strictly additive over the broker: its
 *   annotation (`review`) renders on the card it belongs to; the
 *   section below only edits the reviewer config. Broker floors and
 *   the secret shield are untouched by anything here.
 * - Bot attribution: the raw `bot_id` is NEVER rendered on pending
 *   cards or grant rows — only a host-resolved display NAME
 *   (`botNames`). Needs-human tickets are the one exception the
 *   design keeps: when no name resolves, the ticket shows its bot id
 *   (the owner's own work item, served by their own API) because the
 *   human must know which bot the work belongs to.
 *
 * A pending/ticket seen for the first time fires the existing
 * completion notification helper (`notifyTaskComplete`,
 * preference-gated in lib/notifications.ts) with app-authored
 * "waiting" text. Decide/action failures surface as a small inline
 * note in the end area and trigger a refresh, so a stale card
 * disappears instead of going dead.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { ChevronDown, ChevronRight, KeyRound, ShieldAlert, TriangleAlert } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  decideApproval,
  discardTicket,
  getApprovals,
  getAutoReview,
  getNeedsHumanTickets,
  requeueTicket,
  revokeApprovalGrant,
  saveAutoReview,
  type ApprovalDecision,
  type ApprovalGrant,
  type ApprovalPending,
  type AutoReviewConfig,
  type AutoReviewEffect,
  type TicketSummary,
} from "../lib/api";
import { pendingVisibleInDm } from "../lib/approvalPlacement";
import { notifyTaskComplete } from "../lib/notifications";

const POLL_MS = 2000;

export interface ApprovalsSurface {
  pending: ApprovalPending[];
  tickets: TicketSummary[];
  grants: ApprovalGrant[];
  notice: string | null;
  busyId: string | null;
  decide: (p: ApprovalPending, decision: ApprovalDecision) => Promise<void>;
  actOnTicket: (tk: TicketSummary, action: "requeue" | "discard") => Promise<void>;
  revoke: (g: ApprovalGrant) => Promise<void>;
}

/**
 * Poll approvals + needs-human tickets, scoped to one bot's DM.
 * Visible in this DM: pendings/tickets of `botId`, plus the orphan
 * bucket (bot_id null / "main" / not in `rosterBotIds` — see
 * `pendingVisibleInDm`). `rosterBotIds` omitted/null = roster not
 * known yet: only the definitional orphans (null / "main") join
 * this bot's own rows until it lands. `botId === null` (no bot
 * selected) surfaces the orphan bucket on its own.
 */
export function useApprovalsSurface(
  botId: string | null,
  rosterBotIds?: readonly string[] | null,
): ApprovalsSurface {
  const { t } = useLanguage();
  const [allPending, setAllPending] = useState<ApprovalPending[]>([]);
  const [allTickets, setAllTickets] = useState<TicketSummary[]>([]);
  const [grants, setGrants] = useState<ApprovalGrant[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  /** Ids already notified about — a pending notifies once, not per poll. */
  const seenRef = useRef<Set<string>>(new Set());
  /** Latest translations for the poll loop (avoids re-arming the interval on locale change). */
  const tRef = useRef(t);
  tRef.current = t;
  /** Latest bot scope for the poll loop (filtering + notifications). */
  const botRef = useRef<string | null>(botId);
  botRef.current = botId;
  /** Latest roster for the poll loop's orphan test (null = unknown). */
  const rosterRef = useRef<ReadonlySet<string> | null>(
    rosterBotIds ? new Set(rosterBotIds) : null,
  );
  rosterRef.current = rosterBotIds ? new Set(rosterBotIds) : null;

  const refresh = useCallback(async () => {
    // Pause while the tab is hidden (the pattern BotAvatar uses).
    if (typeof document !== "undefined" && document.hidden) return;
    const forBot = botRef.current;
    const roster = rosterRef.current;
    try {
      const snap = await getApprovals();
      for (const p of snap.pending) {
        if (!pendingVisibleInDm(p.bot_id, forBot, roster)) continue;
        if (!seenRef.current.has(p.id)) {
          seenRef.current.add(p.id);
          notifyTaskComplete(
            tRef.current("approvals.title"),
            tRef.current("approvals.waitingNotification"),
          );
        }
      }
      setAllPending(snap.pending);
      setGrants(snap.grants);
    } catch {
      /* server not up yet — the next poll retries */
    }
    // Needs-human tickets (IDEA 1): durable channel/routine work
    // that exhausted its retries or hit a non-retryable wall. This
    // is the same needs-attention surface — no new Settings section.
    // Fetched independently so an approvals failure never hides
    // tickets (and vice versa).
    try {
      const needs = await getNeedsHumanTickets();
      for (const tk of needs) {
        if (!pendingVisibleInDm(tk.bot_id, forBot, roster)) continue;
        const key = `ticket:${tk.id}`;
        if (!seenRef.current.has(key)) {
          seenRef.current.add(key);
          notifyTaskComplete(
            tRef.current("approvals.needsHumanTitle"),
            tRef.current("approvals.needsHumanNotification"),
          );
        }
      }
      setAllTickets(needs);
    } catch {
      /* tickets route unavailable (older server) — approvals still work */
    }
  }, []);

  useEffect(() => {
    void refresh();
    const iv = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(iv);
  }, [refresh]);

  // A bot switch re-scopes immediately (the poll would lag up to 2s);
  // rendering below also filters by the CURRENT botId, so the
  // previous bot's rows never flash under the new transcript.
  useEffect(() => {
    void refresh();
  }, [botId, refresh]);

  const decide = useCallback(
    async (p: ApprovalPending, decision: ApprovalDecision) => {
      setBusyId(p.id);
      try {
        await decideApproval(p.id, decision);
        setNotice(null);
      } catch {
        // 404 (expired/already resolved) or the server's
        // remember-rejection: say so, then refresh so the stale
        // pending disappears rather than leaving a dead button.
        setNotice(t("approvals.decideFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const actOnTicket = useCallback(
    async (tk: TicketSummary, action: "requeue" | "discard") => {
      setBusyId(tk.id);
      try {
        if (action === "requeue") await requeueTicket(tk.id);
        else await discardTicket(tk.id);
        setNotice(null);
      } catch {
        setNotice(t("approvals.ticketActionFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const revoke = useCallback(
    async (g: ApprovalGrant) => {
      setBusyId(g.id);
      try {
        await revokeApprovalGrant(g.id);
        setNotice(null);
      } catch {
        setNotice(t("approvals.revokeFailed"));
      } finally {
        setBusyId(null);
        void refresh();
      }
    },
    [refresh, t],
  );

  const rosterSet = rosterBotIds ? new Set(rosterBotIds) : null;
  const pending = allPending.filter((p) =>
    pendingVisibleInDm(p.bot_id, botId, rosterSet),
  );
  const tickets = allTickets.filter((tk) =>
    pendingVisibleInDm(tk.bot_id, botId, rosterSet),
  );
  return { pending, tickets, grants, notice, busyId, decide, actOnTicket, revoke };
}

/** "Bot: <name>" for a pending/grant, or null when the bot's display
 *  name is not resolvable from the host view's data. The raw id is
 *  never used as a fallback label here. */
function useBotLabel(botNames?: ReadonlyMap<string, string>) {
  const { t } = useLanguage();
  return (botId: string | null | undefined): string | null => {
    const name = botId ? botNames?.get(botId) : undefined;
    return name ? t("approvals.botLabel", { bot: name }) : null;
  };
}

function ReviewNote({ p }: { p: ApprovalPending }) {
  const { t } = useLanguage();
  if (!p.review) return null;
  if (p.review.status === "unavailable") {
    return (
      <div className="approval-prompt-review">
        {t("approvals.reviewLabel")}: {t("approvals.reviewUnavailable")}
      </div>
    );
  }
  const verdictKey =
    p.review.verdict === "allow"
      ? "approvals.reviewAllow"
      : p.review.verdict === "deny"
        ? "approvals.reviewDeny"
        : "approvals.reviewAsk";
  return (
    <div className="approval-prompt-review">
      {t("approvals.reviewLabel")}: {t(verdictKey)}
      {p.review.reason ? ` — ${p.review.reason}` : ""}
      {p.review.rules.map((r) => (
        <div key={r} className="approval-prompt-review-rule">
          {r}
        </div>
      ))}
    </div>
  );
}

/** One broker or consent pending as an in-transcript card. */
export function ApprovalPendingCardView({
  pending: p,
  botNames,
  busy,
  onDecide,
}: {
  pending: ApprovalPending;
  botNames?: ReadonlyMap<string, string>;
  busy: boolean;
  onDecide: (p: ApprovalPending, decision: ApprovalDecision) => void;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  const nowSecs = Math.floor(Date.now() / 1000);
  if (p.kind === "consent") {
    return (
      <div className="approval-prompt-card approval-prompt-consent" role="alert" data-kind="consent">
        <KeyRound size={15} className="approval-prompt-icon" />
        <div className="approval-prompt-body">
          {/* Consent wording branches on the pending's tool
              (Phase 5): a saved-login fill gets the vault wording; a
              browser_type that targets a password field gets the
              TYPED wording — the vault strings say "saved
              credentials", which would be a lie for it. Both are
              app-authored locale strings whose ONLY interpolated
              variable is the bare hostname summary; the no-host
              variants interpolate nothing. */}
          <div className="approval-prompt-head">
            <span className="approval-prompt-title">
              {p.tool === "browser_type"
                ? t("approvals.consentTypedTitle")
                : t("approvals.consentTitle")}
            </span>
            {botLabel(p.bot_id) !== null && (
              <span className="approval-prompt-bot">{botLabel(p.bot_id)}</span>
            )}
            <span className="approval-prompt-exp">
              <ExpiryLabel expiresAt={p.expires_at} nowSecs={nowSecs} />
            </span>
          </div>
          <div className="approval-prompt-hint">
            {p.tool === "browser_type"
              ? p.summary
                ? t("approvals.consentTypedBody", { host: p.summary })
                : t("approvals.consentTypedBodyNoHost")
              : p.summary
                ? t("approvals.consentBody", { host: p.summary })
                : t("approvals.consentBodyNoHost")}
          </div>
          <ReviewNote p={p} />
        </div>
        <div className="approval-prompt-actions">
          <button
            type="button"
            className="approval-prompt-allow"
            disabled={busy}
            onClick={() => onDecide(p, "allow_once")}
          >
            {t("approvals.allowOnce")}
          </button>
          <button
            type="button"
            className="approval-prompt-deny"
            disabled={busy}
            onClick={() => onDecide(p, "deny")}
          >
            {t("approvals.deny")}
          </button>
        </div>
      </div>
    );
  }
  return (
    <div className="approval-prompt-card" role="alert" data-kind="broker">
      <ShieldAlert size={15} className="approval-prompt-icon" />
      <div className="approval-prompt-body">
        <div className="approval-prompt-head">
          {/* Title = plain-language action phrase from the pending's
              broker class (brokerActionKey) — the raw tool name is
              demoted to this tooltip, the details spot the card
              already had. */}
          <span
            className="approval-prompt-title"
            title={`${t("approvals.brokerTitle")} · ${p.tool}`}
          >
            {t(brokerActionKey(p))}
          </span>
          {botLabel(p.bot_id) !== null && (
            <span className="approval-prompt-bot">{botLabel(p.bot_id)}</span>
          )}
          <span className="approval-prompt-exp">
            <ExpiryLabel expiresAt={p.expires_at} nowSecs={nowSecs} />
          </span>
        </div>
        <div className="approval-prompt-hint">{t("approvals.promptHint")}</div>
        {/* Server-provided summary, plain text only. */}
        {p.summary && (
          <div className="approval-prompt-args" title={p.summary}>
            {p.summary}
          </div>
        )}
        <ReviewNote p={p} />
      </div>
      <div className="approval-prompt-actions">
        <button
          type="button"
          className="approval-prompt-allow"
          disabled={busy}
          onClick={() => onDecide(p, "allow_once")}
        >
          {t("approvals.allowOnce")}
        </button>
        <button
          type="button"
          className="approval-prompt-remember"
          disabled={busy}
          onClick={() => onDecide(p, "allow_remember")}
        >
          {t("approvals.allowRemember")}
        </button>
        <button
          type="button"
          className="approval-prompt-deny"
          disabled={busy}
          onClick={() => onDecide(p, "deny")}
        >
          {t("approvals.deny")}
        </button>
      </div>
    </div>
  );
}

/** One needs-human ticket as an in-transcript card. */
export function NeedsHumanTicketCardView({
  ticket: tk,
  botNames,
  busy,
  onAction,
}: {
  ticket: TicketSummary;
  botNames?: ReadonlyMap<string, string>;
  busy: boolean;
  onAction: (tk: TicketSummary, action: "requeue" | "discard") => void;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  return (
    <div className="approval-prompt-card approval-prompt-ticket" role="alert" data-kind="needs-human">
      <TriangleAlert size={15} className="approval-prompt-icon" />
      <div className="approval-prompt-body">
        <div className="approval-prompt-head">
          <span className="approval-prompt-title">
            {t("approvals.needsHumanTitle")} ·{" "}
            <span className="approval-prompt-tool">{ticketKindLabel(t, tk.kind)}</span>
          </span>
          {/* The bot line shows a resolved display name when the
              host view knows it; otherwise a generic unknown-bot
              label. The raw bot_id is NEVER rendered (same rule as
              the pending cards above): it is an internal identifier,
              not a name the human can act on. */}
          <span className="approval-prompt-bot">
            {botLabel(tk.bot_id) ?? t("approvals.ticketBotUnknown")}
          </span>
          <span className="approval-prompt-exp">
            {t("approvals.ticketAge", {
              date: new Date(tk.created_at * 1000).toLocaleString(),
            })}
          </span>
        </div>
        <div className="approval-prompt-hint">{t("approvals.needsHumanHint")}</div>
        {ticketReasonText(t, tk) && (
          <div className="approval-prompt-args" title={ticketReasonText(t, tk) ?? ""}>
            {t("approvals.ticketReason", { reason: ticketReasonText(t, tk) ?? "" })}
          </div>
        )}
        {tk.channel && (
          <div className="approval-prompt-review">
            {t("approvals.ticketChannel", { channel: tk.channel })}
          </div>
        )}
      </div>
      <div className="approval-prompt-actions">
        <button
          type="button"
          className="approval-prompt-allow"
          disabled={busy}
          onClick={() => onAction(tk, "requeue")}
        >
          {t("approvals.ticketRequeue")}
        </button>
        <button
          type="button"
          className="approval-prompt-deny"
          disabled={busy}
          onClick={() => onAction(tk, "discard")}
        >
          {t("approvals.ticketDiscard")}
        </button>
      </div>
    </div>
  );
}

/**
 * Auto Review editor state — loads GET /api/approvals/auto-review
 * on mount, saves via PUT. Until the config has loaded there is
 * nothing truthful to show (`cfg` stays null).
 */
function useAutoReviewEditor() {
  const { t } = useLanguage();
  const [cfg, setCfg] = useState<AutoReviewConfig | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    getAutoReview()
      .then((loaded) => {
        if (alive) setCfg(loaded);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  const save = useCallback(async () => {
    if (!cfg) return;
    try {
      const saved = await saveAutoReview({
        enabled: cfg.enabled,
        provider_id: cfg.provider_id,
        model: cfg.model,
        timeout_secs: cfg.timeout_secs,
        rules: cfg.rules,
      });
      setCfg(saved);
      setNotice(t("approvals.autoReviewSaved"));
    } catch {
      setNotice(t("approvals.autoReviewSaveFailed"));
    }
  }, [cfg, t]);

  return { cfg, setCfg, notice, save };
}

/**
 * The full Auto Review editor form: enable toggle, provider/model,
 * rules CRUD, and the fixed honest note (rules are model-interpreted
 * at review time). Rendered ONLY inside the anchored popover —
 * never in the transcript flow.
 */
function AutoReviewEditorBody({
  cfg,
  onChange,
  notice,
  onSave,
}: {
  cfg: AutoReviewConfig;
  onChange: (cfg: AutoReviewConfig) => void;
  notice: string | null;
  onSave: () => void;
}) {
  const { t } = useLanguage();
  return (
    <div className="approval-autoreview-body">
      <label>
        <input
          type="checkbox"
          checked={cfg.enabled}
          onChange={(e) => onChange({ ...cfg, enabled: e.target.checked })}
        />{" "}
        {t("approvals.autoReviewEnabled")}
      </label>
      <div className="approval-autoreview-effective">
        {t("approvals.autoReviewEffective", {
          provider: cfg.effective_provider ?? cfg.provider_id ?? "",
          model: cfg.effective_model ?? cfg.model ?? "",
        })}
      </div>
      <label>
        {t("approvals.autoReviewProvider")}
        <input
          type="text"
          value={cfg.provider_id ?? ""}
          onChange={(e) =>
            onChange({
              ...cfg,
              provider_id: e.target.value === "" ? null : e.target.value,
            })
          }
        />
      </label>
      <label>
        {t("approvals.autoReviewModel")}
        <input
          type="text"
          value={cfg.model ?? ""}
          onChange={(e) =>
            onChange({
              ...cfg,
              model: e.target.value === "" ? null : e.target.value,
            })
          }
        />
      </label>
      {cfg.rules.map((r, i) => (
        <div key={r.id || i} className="approval-autoreview-rule">
          <input
            type="text"
            value={r.text}
            placeholder={t("approvals.autoReviewRuleText")}
            onChange={(e) => {
              const rules = cfg.rules.slice();
              rules[i] = { ...r, text: e.target.value };
              onChange({ ...cfg, rules });
            }}
          />
          <select
            value={r.effect}
            onChange={(e) => {
              const rules = cfg.rules.slice();
              const effect = e.target.value as AutoReviewEffect;
              rules[i] = {
                ...r,
                effect,
                auto_approve: effect === "allow" ? r.auto_approve : false,
              };
              onChange({ ...cfg, rules });
            }}
          >
            <option value="ask">{t("approvals.effectAsk")}</option>
            <option value="allow">{t("approvals.effectAllow")}</option>
            <option value="deny">{t("approvals.effectDeny")}</option>
          </select>
          {r.effect === "allow" && (
            <label>
              <input
                type="checkbox"
                checked={r.auto_approve}
                onChange={(e) => {
                  const rules = cfg.rules.slice();
                  rules[i] = { ...r, auto_approve: e.target.checked };
                  onChange({ ...cfg, rules });
                }}
              />{" "}
              {t("approvals.autoApprove")}
            </label>
          )}
          <button
            type="button"
            onClick={() =>
              onChange({
                ...cfg,
                rules: cfg.rules.filter((_, j) => j !== i),
              })
            }
          >
            {t("approvals.deleteRule")}
          </button>
        </div>
      ))}
      <button
        type="button"
        onClick={() =>
          onChange({
            ...cfg,
            rules: [
              ...cfg.rules,
              { id: "", text: "", effect: "ask", auto_approve: false },
            ],
          })
        }
      >
        {t("approvals.addRule")}
      </button>{" "}
      <button type="button" onClick={onSave}>
        {t("approvals.autoReviewSave")}
      </button>
      {notice !== null && <div role="status">{notice}</div>}
      <div className="approval-autoreview-note">
        {t("approvals.autoReviewNote")}
      </div>
    </div>
  );
}

/** Focusable elements inside the Auto Review popover (focus trap). */
const POPOVER_FOCUSABLE =
  'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';

/**
 * The Auto Review entry on the chat face (Wave S1, G1; owner rule:
 * Auto Review stays here, NOT in Settings). At rest it is ONE
 * compact row — "Tool approvals · Auto Review: On/Off" + chevron —
 * so a fresh DM carries a single ≤30px line instead of a settings
 * block. The editor opens as an ANCHORED POPOVER above the row:
 * an overlay with the app's dialog keyboard contract (focus lands
 * inside on open, Tab cycles within, Escape closes and returns
 * focus to the toggle, an outside mousedown closes). Opening it
 * never changes the transcript's layout. First-enable stays one
 * click from any DM, even with zero pendings (Wave 4).
 */
export function AutoReviewSection() {
  const { t } = useLanguage();
  const { cfg, setCfg, notice, save } = useAutoReviewEditor();
  const [open, setOpen] = useState(false);
  const anchorRef = useRef<HTMLDivElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const popRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const pop = popRef.current;
    if (!pop) return;
    pop.querySelector<HTMLElement>(POPOVER_FOCUSABLE)?.focus();
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        setOpen(false);
        toggleRef.current?.focus();
        return;
      }
      if (e.key !== "Tab") return;
      const items = Array.from(
        pop.querySelectorAll<HTMLElement>(POPOVER_FOCUSABLE),
      );
      if (items.length === 0) return;
      const first = items[0];
      const last = items[items.length - 1];
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first.focus();
      }
    };
    const onDown = (e: MouseEvent) => {
      if (anchorRef.current && !anchorRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    document.addEventListener("keydown", onKey);
    document.addEventListener("mousedown", onDown);
    return () => {
      document.removeEventListener("keydown", onKey);
      document.removeEventListener("mousedown", onDown);
    };
  }, [open, cfg]);

  return (
    <div
      ref={anchorRef}
      className="approval-grants approval-autoreview approvals-compact-anchor"
    >
      <button
        ref={toggleRef}
        type="button"
        className="approval-grants-toggle approvals-compact-toggle"
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => setOpen((v) => !v)}
      >
        {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        {t("approvals.title")} · {t("approvals.autoReviewTitle")}
        {cfg ? (
          <>: {t(cfg.enabled ? "appearance.on" : "appearance.off")}</>
        ) : null}
      </button>
      {open && (
        <div
          ref={popRef}
          className="approval-autoreview-popover"
          role="dialog"
          aria-label={t("approvals.autoReviewTitle")}
          tabIndex={-1}
        >
          {cfg ? (
            <AutoReviewEditorBody
              cfg={cfg}
              onChange={setCfg}
              notice={notice}
              onSave={() => void save()}
            />
          ) : (
            <div className="approval-autoreview-note">
              {t("approvals.reviewUnavailable")}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

/** Saved exact grants, collapsed — part of the end approvals area. */
export function SavedGrantsSection({
  grants,
  botNames,
  busyId,
  onRevoke,
}: {
  grants: ApprovalGrant[];
  botNames?: ReadonlyMap<string, string>;
  busyId: string | null;
  onRevoke: (g: ApprovalGrant) => void;
}) {
  const { t } = useLanguage();
  const botLabel = useBotLabel(botNames);
  const [grantsOpen, setGrantsOpen] = useState(false);
  if (grants.length === 0) return null;
  return (
    <div className="approval-grants">
      <button
        type="button"
        className="approval-grants-toggle"
        aria-expanded={grantsOpen}
        onClick={() => setGrantsOpen((v) => !v)}
      >
        {grantsOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        {t("approvals.savedTitle")} ({grants.length})
      </button>
      {grantsOpen && (
        <ul className="approval-grants-list">
          {grants.map((g) => (
            <li key={g.id} className="approval-grants-item">
              <span className="approval-grants-text">
                {botLabel(g.bot_id) !== null && (
                  <span className="approval-grants-bot">{botLabel(g.bot_id)} · </span>
                )}
                <span className="approval-prompt-tool">{g.tool}</span>{" "}
                <span className="approval-grants-summary">{g.summary}</span>{" "}
                <span className="approval-grants-date">
                  {t("approvals.grantSavedOn", {
                    date: new Date(g.created_at * 1000).toLocaleString(),
                  })}
                </span>
              </span>
              <button
                type="button"
                className="approval-grants-revoke"
                disabled={busyId === g.id}
                onClick={() => onRevoke(g)}
              >
                {t("approvals.revoke")}
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

/**
 * The approvals area at the end of the DM transcript: the failure
 * note (when a decision could not be recorded) and saved grants
 * render in-flow, above the ONE compact row that is the Auto
 * Review entry (first-enable surface — present even with zero
 * pendings). At rest (no notice, no grants) the whole area is
 * that single ≤30px row (Wave S1, G1).
 */
export function ApprovalsEndArea({
  notice,
  grants,
  botNames,
  busyId,
  onRevoke,
}: {
  notice: string | null;
  grants: ApprovalGrant[];
  botNames?: ReadonlyMap<string, string>;
  busyId: string | null;
  onRevoke: (g: ApprovalGrant) => void;
}) {
  const atRest = notice === null && grants.length === 0;
  return (
    <div
      className={`approval-prompt approval-prompt--flow approvals-end-area${atRest ? " approvals-end-area--compact" : ""}`}
    >
      {notice !== null && (
        <div className="approval-prompt-note" role="status">
          {notice}
        </div>
      )}
      <SavedGrantsSection
        grants={grants}
        botNames={botNames}
        busyId={busyId}
        onRevoke={onRevoke}
      />
      <AutoReviewSection />
    </div>
  );
}

/**
 * Plain-language action phrase (locale key) for a broker pending,
 * derived from the broker's OWN class taxonomy — the `BrokerClass`
 * values core puts on the pending (`crates/boom-core/src/server/
 * approvals.rs`, `BrokerClass::as_str`). The card title speaks this
 * phrase, never the raw tool name; the tool name survives only in
 * the title tooltip that already existed.
 *
 * Legacy pendings can carry `class: null`; for those, mirror the
 * name-only classification core itself performs (`classify_by_name`
 * + `is_outbound_send` in the same file) so the phrase still comes
 * from the existing taxonomy, not a parallel one. File tools are
 * deliberately absent from the fallback: core classifies them by
 * resolved target, not by name, so a name-only guess could lie —
 * they fall through to the generic `approvals.brokerTitle`.
 */
const SHELL_TOOLS = ["shell_run", "shell_bg", "process_kill"];
const SKILL_INSTALL_TOOLS = [
  "install_skill",
  "install_skill_pack",
  "approve_skill",
  "approve_all_staged_skills",
  "reject_skill",
];
const OUTBOUND_SEND_EXACT = [
  "email_send",
  "gmail_send",
  "social_post",
  "http_post",
  "telegram_send_photo",
  "telegram_send_document",
  "telegram_send_sticker",
  "discord_send_embed",
  "messenger_send_image",
  "messenger_send_quick_replies",
  "messenger_send_buttons",
  "slack_send_blocks",
];
const CHANNEL_SEND_FAMILIES = [
  "telegram",
  "discord",
  "messenger",
  "slack",
  "line",
  "zalo",
  "whatsapp",
];

function isOutboundSendTool(tool: string): boolean {
  if (OUTBOUND_SEND_EXACT.includes(tool)) return true;
  for (const fam of CHANNEL_SEND_FAMILIES) {
    const rest = tool.startsWith(`${fam}_`) ? tool.slice(fam.length + 1) : null;
    if (
      rest !== null &&
      ["send", "post", "publish"].some(
        (verb) => rest === verb || rest.startsWith(`${verb}_`),
      )
    )
      return true;
  }
  return false;
}

export function brokerActionKey(p: ApprovalPending): string {
  switch (p.class) {
    case "shell":
      return "approvals.actionShell";
    case "file_write":
      return "approvals.actionFileWrite";
    case "file_outside_workspace":
      return "approvals.actionFileOutside";
    case "outbound_send":
      return "approvals.actionOutboundSend";
    case "skill_install":
      return "approvals.actionSkillInstall";
    case "credential_fill":
      return "approvals.actionCredentialFill";
    case "browser_action":
      return "approvals.actionBrowserAction";
  }
  if (SHELL_TOOLS.includes(p.tool)) return "approvals.actionShell";
  if (SKILL_INSTALL_TOOLS.includes(p.tool)) return "approvals.actionSkillInstall";
  if (p.tool === "browser_fill_saved_login") return "approvals.actionCredentialFill";
  if (isOutboundSendTool(p.tool)) return "approvals.actionOutboundSend";
  return "approvals.brokerTitle";
}

/** Locale label for a ticket kind (server snake_case → approvals key). */
function ticketKindLabel(
  t: (key: string, params?: Record<string, string | number>) => string,
  kind: string,
): string {
  switch (kind) {
    case "channel_message":
      return t("approvals.ticketKindChannelMessage");
    case "routine_schedule":
      return t("approvals.ticketKindRoutineSchedule");
    case "routine_channel":
      return t("approvals.ticketKindRoutineChannel");
    case "routine_webhook":
      return t("approvals.ticketKindRoutineWebhook");
    default:
      return t("approvals.ticketKindOther");
  }
}

/**
 * Plain-language reason for a needs-human ticket. The server's
 * `blocked_reason` is a snake_case CODE (see the writers in
 * crates/boom-core: tickets.rs, cron.rs, channel_runner.rs) — it is
 * mapped through the locale table and NEVER rendered raw; an
 * unmapped code degrades to the generic phrase rather than leaking
 * the code. Only when no code is present does the free-text
 * `last_error` (a human-readable error message, e.g. a provider
 * failure) render, verbatim.
 */
function ticketReasonText(
  t: (key: string, params?: Record<string, string | number>) => string,
  tk: TicketSummary,
): string | null {
  if (tk.reason) {
    switch (tk.reason) {
      case "turn_failed_exhausted":
        return t("approvals.ticketReasonTurnFailed");
      case "busy_exhausted":
        return t("approvals.ticketReasonBusy");
      case "bot_missing":
        return t("approvals.ticketReasonBotMissing");
      case "not_configured":
        return t("approvals.ticketReasonNotConfigured");
      case "watchdog_cut":
        return t("approvals.ticketReasonWatchdogCut");
      case "job_missing":
        return t("approvals.ticketReasonJobMissing");
      case "delivery_failed":
        return t("approvals.ticketReasonDeliveryFailed");
      case "delivery_unconfirmed":
        return t("approvals.ticketReasonDeliveryUnconfirmed");
      case "awaiting_approval":
        return t("approvals.ticketReasonAwaitingApproval");
      case "payload_missing":
        return t("approvals.ticketReasonPayloadMissing");
      case "binding_missing":
        return t("approvals.ticketReasonBindingMissing");
      case "binding_changed":
        return t("approvals.ticketReasonBindingChanged");
      default:
        return t("approvals.ticketReasonUnknown");
    }
  }
  return tk.last_error ?? null;
}

function ExpiryLabel({ expiresAt, nowSecs }: { expiresAt: number; nowSecs: number }) {
  const { t } = useLanguage();
  const remaining = expiresAt - nowSecs;
  if (remaining <= 0) return <>{t("approvals.expired")}</>;
  return <>{t("approvals.expiresIn", { n: Math.max(1, Math.ceil(remaining / 60)) })}</>;
}
