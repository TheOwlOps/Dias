import { type Bot, type AllowedSender } from "../../lib/types";
import { useLanguage } from "../../lib/language";
import { API_BASE, apiAuthHeaders, parseBot } from "../../lib/api";
import { AllowedSendersEditor } from "../AllowedSendersEditor";
import { useState, useCallback, useEffect } from "react";
import { CHANNEL_LABELS } from "../ChannelLogo";
import { formatSmartTime } from "../../lib/formatTime";

/** One admission decision from GET /api/admission/decisions (IDEA 2). */
interface AdmissionDecisionView {
  ts: number;
  source: string;
  channel: string;
  sender?: string | null;
  sender_kind: string;
  decision: string;
  reason: string;
  job_id?: string | null;
  ticket_id: string;
}

/**
 * Per-bot sender allowlist section (IDEA 2): who may give this bot
 * work from external sources. Saves through PUT /api/bots/{id}
 * (owner API only — bot tools have no route to it).
 */
export function BotAllowedSenders({
  bot,
  channels,
  onBotUpdated,
}: {
  bot: Bot;
  channels: string[];
  onBotUpdated(bot: Bot): void;
}) {
  const { t } = useLanguage();
  const entries = bot.sender_allowlist ?? [];
  const save = async (next: AllowedSender[]) => {
    const r = await fetch(`${API_BASE}/api/bots/${bot.id}`, {
      method: "PUT",
      // A patch carrying sender_allowlist is token-mandatory
      // server-side (IDEA 2 review F1).
      headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
      body: JSON.stringify({ sender_allowlist: next }),
    });
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      throw new Error(
        String((d as { error?: string }).error ?? t("botPanel.admission.saveFailed")),
      );
    }
    const updated = (d as { bot?: unknown }).bot;
    if (updated) {
      try {
        onBotUpdated(parseBot(updated));
      } catch {
        // Keep local state; the next roster refresh resyncs.
      }
    }
  };
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">{t("botPanel.admission.title")}</h3>
      <p className="botpanel-note">{t("botPanel.admission.hint")}</p>
      <AllowedSendersEditor
        entries={entries}
        channelOptions={channels}
        onSave={save}
      />
    </div>
  );
}

/**
 * Locale key for an admission reason CODE. The server's reason is a
 * snake_case code from the closed set in braining/core
 * admission.rs — it is mapped to a plain-language phrase and NEVER
 * rendered raw; an unmapped code degrades to
 * the generic phrase. The raw ticket_id is likewise never rendered:
 * it is an internal identifier with no meaning to the owner.
 */
function admissionReasonKey(reason: string): string {
  switch (reason) {
    case "admitted":
      return "botPanel.admission.reason.admitted";
    case "allowlist_pass":
      return "botPanel.admission.reason.allowlistPass";
    case "bot_message_opt_in":
      return "botPanel.admission.reason.botMessageOptIn";
    case "bot_opt_in_observe":
      return "botPanel.admission.reason.botOptInObserve";
    case "bot_sender":
      return "botPanel.admission.reason.botSender";
    case "mode_observe":
      return "botPanel.admission.reason.modeObserve";
    case "mode_off":
      return "botPanel.admission.reason.modeOff";
    case "not_on_allowlist":
      return "botPanel.admission.reason.notOnAllowlist";
    case "sender_filter_mismatch":
      return "botPanel.admission.reason.senderFilterMismatch";
    default:
      return "botPanel.admission.reason.unknown";
  }
}

/**
 * Recent admission decisions for this bot (IDEA 2): the management
 * surface for observe mode — what WOULD have been accepted, what
 * was dropped, and why. Simple list, newest first.
 */
export function BotAdmissionDecisions({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [items, setItems] = useState<AdmissionDecisionView[] | null>(null);

  const load = useCallback(async () => {
    try {
      const r = await fetch(
        `${API_BASE}/api/admission/decisions?bot_id=${encodeURIComponent(botId)}&limit=20`,
        { headers: { ...(await apiAuthHeaders()) } },
      );
      const d = await r.json();
      setItems(
        Array.isArray(d.decisions) ? (d.decisions as AdmissionDecisionView[]) : [],
      );
    } catch {
      setItems([]);
    }
  }, [botId]);

  useEffect(() => {
    void load();
  }, [load]);

  if (items === null) return null;
  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        {t("botPanel.admission.decisionsTitle")}
      </h3>
      {items.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.admission.decisionsEmpty")}</p>
      ) : (
        <div className="botpanel-decisions">
          {items.map((d, i) => (
            <div key={`${d.ts}-${i}`} className="botpanel-decision">
              <span className={`botpanel-decision-badge is-${d.decision}`}>
                {t(`botPanel.admission.decision.${d.decision}`)}
              </span>
              <span>
                {d.sender ?? "—"} · {CHANNEL_LABELS[d.channel.toLowerCase()] ?? d.channel}
              </span>
              <span className="botpanel-decision-meta">
                {t(admissionReasonKey(d.reason))} · {formatSmartTime(d.ts * 1000)}
              </span>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
