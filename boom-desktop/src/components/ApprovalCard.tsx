/**
 * ApprovalCard — the in-chat decision surface for the permission
 * broker (Phase 2, broker-takeover DESIGN §2/§3/§6).
 *
 * Polls `GET /api/approvals` while mounted and renders one card per
 * parked pending:
 *
 * - kind "broker": the server-provided, core-authored `summary`
 *   (plain text only — rendered as a React text node, never markup)
 *   + time remaining. Buttons: Allow once / Allow + remember this
 *   exact action / Deny.
 *
 * Bot attribution: the raw `bot_id` is NEVER rendered — it is an
 * opaque id, not a name. A host view that already knows its bots
 * (the group view) may pass `botNames` (id -> display name); only a
 * resolved NAME is shown, inline in the card head. Without a
 * resolvable name the card shows no bot line at all.
 * - kind "consent" (credential fill): VISIBLY DISTINCT card. Every
 *   visible string is an app-authored locale string; the ONLY
 *   interpolated variable is the pending's summary — the bare
 *   hostname token the server derived via normalize_host. When the
 *   fill named no host (it targets the bot's current page), the
 *   summary is empty and the card renders the dedicated no-host
 *   locale string instead — nothing is ever presented as a
 *   hostname that isn't one. Buttons: Allow once / Deny ONLY —
 *   no remember affordance exists here at all (consent can never
 *   create a grant, DESIGN §6). The wording branches on the
 *   pending's tool: `browser_fill_saved_login` gets the saved-login
 *   strings; `browser_type` (Phase 5 — the bot typing a password
 *   into a password field) gets the typed strings, because the
 *   vault wording ("saved credentials") would be a lie for it.
 *
 * A pending seen for the first time fires the existing completion
 * notification helper (`notifyTaskComplete`, preference-gated in
 * lib/notifications.ts) with app-authored "waiting" text. Decide /
 * revoke failures surface as a small inline note and trigger a
 * refresh, so a stale card disappears instead of going dead.
 *
 * When the snapshot has no pendings and no grants, only the
 * collapsed Auto Review section renders (once its config has
 * loaded) — that is the first-enable surface: without it, a user
 * in an empty chat could never turn Auto Review on (Fix 4,
 * 2026-11-03). It stays collapsed and quiet; no other chrome is
 * added to the empty chat.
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
import { notifyTaskComplete } from "../lib/notifications";

const POLL_MS = 2000;

export function ApprovalCard({
  botNames,
}: {
  /** Optional id -> display-name map from a host view that already
   *  loaded its bots (the group view). Used ONLY to label a card
   *  with a human name; unresolved ids render no bot line. */
  botNames?: ReadonlyMap<string, string>;
} = {}) {
  const { t } = useLanguage();
  const [pending, setPending] = useState<ApprovalPending[]>([]);
  const [tickets, setTickets] = useState<TicketSummary[]>([]);
  const [grants, setGrants] = useState<ApprovalGrant[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [grantsOpen, setGrantsOpen] = useState(false);
  const [autoCfg, setAutoCfg] = useState<AutoReviewConfig | null>(null);
  const [autoOpen, setAutoOpen] = useState(false);
  const [autoNotice, setAutoNotice] = useState<string | null>(null);
  /** Ids already notified about — a pending notifies once, not per poll. */
  const seenRef = useRef<Set<string>>(new Set());
  /** Latest translations for the poll loop (avoids re-arming the interval on locale change). */
  const tRef = useRef(t);
  tRef.current = t;

  const refresh = useCallback(async () => {
    // Pause while the tab is hidden (the pattern BotAvatar uses).
    if (typeof document !== "undefined" && document.hidden) return;
    try {
      const snap = await getApprovals();
      for (const p of snap.pending) {
        if (!seenRef.current.has(p.id)) {
          seenRef.current.add(p.id);
          notifyTaskComplete(
            tRef.current("approvals.title"),
            tRef.current("approvals.waitingNotification"),
          );
        }
      }
      setPending(snap.pending);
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
        const key = `ticket:${tk.id}`;
        if (!seenRef.current.has(key)) {
          seenRef.current.add(key);
          notifyTaskComplete(
            tRef.current("approvals.needsHumanTitle"),
            tRef.current("approvals.needsHumanNotification"),
          );
        }
      }
      setTickets(needs);
    } catch {
      /* tickets route unavailable (older server) — approvals still work */
    }
  }, []);

  useEffect(() => {
    void refresh();
    const iv = window.setInterval(() => void refresh(), POLL_MS);
    return () => window.clearInterval(iv);
  }, [refresh]);

  useEffect(() => {
    let alive = true;
    getAutoReview()
      .then((cfg) => {
        if (alive) setAutoCfg(cfg);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  const saveAuto = useCallback(async () => {
    if (!autoCfg) return;
    try {
      const saved = await saveAutoReview({
        enabled: autoCfg.enabled,
        provider_id: autoCfg.provider_id,
        model: autoCfg.model,
        timeout_secs: autoCfg.timeout_secs,
        rules: autoCfg.rules,
      });
      setAutoCfg(saved);
      setAutoNotice(t("approvals.autoReviewSaved"));
    } catch {
      setAutoNotice(t("approvals.autoReviewSaveFailed"));
    }
  }, [autoCfg, t]);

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

  // The Auto Review section renders whenever its config has
  // loaded — including the totally empty state (no pendings, no
  // grants, feature disabled, no rules), collapsed. Before the
  // config loads there is nothing truthful to show yet.
  if (
    pending.length === 0 &&
    tickets.length === 0 &&
    grants.length === 0 &&
    notice === null &&
    autoCfg === null
  )
    return null;

  const reviewNote = (p: ApprovalPending) => {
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
  };

  const nowSecs = Math.floor(Date.now() / 1000);

  /** "Bot: <name>" for a pending/grant, or null when the bot's
   *  display name is not resolvable from the host view's data.
   *  The raw id is never used as a fallback label. */
  const botLabel = (botId: string | null | undefined): string | null => {
    const name = botId ? botNames?.get(botId) : undefined;
    return name ? t("approvals.botLabel", { bot: name }) : null;
  };

  return (
    <div className="approval-prompt">
      {notice !== null && (
        <div className="approval-prompt-note" role="status">
          {notice}
        </div>
      )}
      {pending.map((p) =>
        p.kind === "consent" ? (
          <div
            key={p.id}
            className="approval-prompt-card approval-prompt-consent"
            role="alert"
            data-kind="consent"
          >
            <KeyRound size={15} className="approval-prompt-icon" />
            <div className="approval-prompt-body">
              {/* Consent wording branches on the pending's tool
                  (Phase 5): a saved-login fill gets the vault
                  wording; a browser_type that targets a password
                  field gets the TYPED wording — the vault strings
                  say "saved credentials", which would be a lie for
                  a typed fill. Both are app-authored locale strings
                  whose ONLY interpolated variable is the bare
                  hostname summary; the no-host variants interpolate
                  nothing. */}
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
              {reviewNote(p)}
            </div>
            <div className="approval-prompt-actions">
              <button
                type="button"
                className="approval-prompt-allow"
                disabled={busyId === p.id}
                onClick={() => void decide(p, "allow_once")}
              >
                {t("approvals.allowOnce")}
              </button>
              <button
                type="button"
                className="approval-prompt-deny"
                disabled={busyId === p.id}
                onClick={() => void decide(p, "deny")}
              >
                {t("approvals.deny")}
              </button>
            </div>
          </div>
        ) : (
          <div
            key={p.id}
            className="approval-prompt-card"
            role="alert"
            data-kind="broker"
          >
            <ShieldAlert size={15} className="approval-prompt-icon" />
            <div className="approval-prompt-body">
              <div className="approval-prompt-head">
                {/* Title = plain-language action phrase from the
                    pending's broker class (brokerActionKey) — the raw
                    tool name is demoted to this tooltip, the details
                    spot the card already had. */}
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
              {reviewNote(p)}
            </div>
            <div className="approval-prompt-actions">
              <button
                type="button"
                className="approval-prompt-allow"
                disabled={busyId === p.id}
                onClick={() => void decide(p, "allow_once")}
              >
                {t("approvals.allowOnce")}
              </button>
              <button
                type="button"
                className="approval-prompt-remember"
                disabled={busyId === p.id}
                onClick={() => void decide(p, "allow_remember")}
              >
                {t("approvals.allowRemember")}
              </button>
              <button
                type="button"
                className="approval-prompt-deny"
                disabled={busyId === p.id}
                onClick={() => void decide(p, "deny")}
              >
                {t("approvals.deny")}
              </button>
            </div>
          </div>
        ),
      )}
      {tickets.map((tk) => (
        <div
          key={tk.id}
          className="approval-prompt-card approval-prompt-ticket"
          role="alert"
          data-kind="needs-human"
        >
          <TriangleAlert size={15} className="approval-prompt-icon" />
          <div className="approval-prompt-body">
            <div className="approval-prompt-head">
              <span className="approval-prompt-title">
                {t("approvals.needsHumanTitle")} ·{" "}
                <span className="approval-prompt-tool">{ticketKindLabel(t, tk.kind)}</span>
              </span>
              {/* The bot must be identifiable for the human to
                  decide: a resolved display name when the host view
                  knows it, otherwise the ticket's own bot id (the
                  owner's work item, served by their own API). */}
              <span className="approval-prompt-bot">
                {botLabel(tk.bot_id) ?? t("approvals.botLabel", { bot: tk.bot_id })}
              </span>
              <span className="approval-prompt-exp">
                {t("approvals.ticketAge", {
                  date: new Date(tk.created_at * 1000).toLocaleString(),
                })}
              </span>
            </div>
            <div className="approval-prompt-hint">{t("approvals.needsHumanHint")}</div>
            {(tk.reason ?? tk.last_error) && (
              <div className="approval-prompt-args" title={tk.reason ?? tk.last_error ?? ""}>
                {t("approvals.ticketReason", { reason: tk.reason ?? tk.last_error ?? "" })}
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
              disabled={busyId === tk.id}
              onClick={() => void actOnTicket(tk, "requeue")}
            >
              {t("approvals.ticketRequeue")}
            </button>
            <button
              type="button"
              className="approval-prompt-deny"
              disabled={busyId === tk.id}
              onClick={() => void actOnTicket(tk, "discard")}
            >
              {t("approvals.ticketDiscard")}
            </button>
          </div>
        </div>
      ))}
      {autoCfg && (
        <div className="approval-grants approval-autoreview">
          <button
            type="button"
            className="approval-grants-toggle"
            aria-expanded={autoOpen}
            onClick={() => setAutoOpen((v) => !v)}
          >
            {autoOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
            {t("approvals.autoReviewTitle")}
          </button>
          {autoOpen && (
            <div className="approval-autoreview-body">
              <label>
                <input
                  type="checkbox"
                  checked={autoCfg.enabled}
                  onChange={(e) =>
                    setAutoCfg({ ...autoCfg, enabled: e.target.checked })
                  }
                />{" "}
                {t("approvals.autoReviewEnabled")}
              </label>
              <div className="approval-autoreview-effective">
                {t("approvals.autoReviewEffective", {
                  provider: autoCfg.effective_provider ?? autoCfg.provider_id ?? "",
                  model: autoCfg.effective_model ?? autoCfg.model ?? "",
                })}
              </div>
              <label>
                {t("approvals.autoReviewProvider")}
                <input
                  type="text"
                  value={autoCfg.provider_id ?? ""}
                  onChange={(e) =>
                    setAutoCfg({
                      ...autoCfg,
                      provider_id: e.target.value === "" ? null : e.target.value,
                    })
                  }
                />
              </label>
              <label>
                {t("approvals.autoReviewModel")}
                <input
                  type="text"
                  value={autoCfg.model ?? ""}
                  onChange={(e) =>
                    setAutoCfg({
                      ...autoCfg,
                      model: e.target.value === "" ? null : e.target.value,
                    })
                  }
                />
              </label>
              {autoCfg.rules.map((r, i) => (
                <div key={r.id || i} className="approval-autoreview-rule">
                  <input
                    type="text"
                    value={r.text}
                    placeholder={t("approvals.autoReviewRuleText")}
                    onChange={(e) => {
                      const rules = autoCfg.rules.slice();
                      rules[i] = { ...r, text: e.target.value };
                      setAutoCfg({ ...autoCfg, rules });
                    }}
                  />
                  <select
                    value={r.effect}
                    onChange={(e) => {
                      const rules = autoCfg.rules.slice();
                      const effect = e.target.value as AutoReviewEffect;
                      rules[i] = {
                        ...r,
                        effect,
                        auto_approve: effect === "allow" ? r.auto_approve : false,
                      };
                      setAutoCfg({ ...autoCfg, rules });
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
                          const rules = autoCfg.rules.slice();
                          rules[i] = { ...r, auto_approve: e.target.checked };
                          setAutoCfg({ ...autoCfg, rules });
                        }}
                      />{" "}
                      {t("approvals.autoApprove")}
                    </label>
                  )}
                  <button
                    type="button"
                    onClick={() =>
                      setAutoCfg({
                        ...autoCfg,
                        rules: autoCfg.rules.filter((_, j) => j !== i),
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
                  setAutoCfg({
                    ...autoCfg,
                    rules: [
                      ...autoCfg.rules,
                      { id: "", text: "", effect: "ask", auto_approve: false },
                    ],
                  })
                }
              >
                {t("approvals.addRule")}
              </button>{" "}
              <button type="button" onClick={() => void saveAuto()}>
                {t("approvals.autoReviewSave")}
              </button>
              {autoNotice !== null && <div role="status">{autoNotice}</div>}
              <div className="approval-autoreview-note">
                {t("approvals.autoReviewNote")}
              </div>
            </div>
          )}
        </div>
      )}
      {grants.length > 0 && (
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
                    onClick={() => void revoke(g)}
                  >
                    {t("approvals.revoke")}
                  </button>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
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
      return kind;
  }
}

function ExpiryLabel({ expiresAt, nowSecs }: { expiresAt: number; nowSecs: number }) {
  const { t } = useLanguage();
  const remaining = expiresAt - nowSecs;
  if (remaining <= 0) return <>{t("approvals.expired")}</>;
  return <>{t("approvals.expiresIn", { n: Math.max(1, Math.ceil(remaining / 60)) })}</>;
}
