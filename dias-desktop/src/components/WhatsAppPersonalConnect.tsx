import { useState } from "react";
import { Loader2, ShieldAlert, Smartphone } from "lucide-react";
import { setChannelRiskAck } from "../lib/api";
import { useLanguage } from "../lib/language";
import type { ChannelStatus } from "../lib/types";

const btnCls =
  "inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50";

/**
 * WhatsApp Personal connect (BBP P2), mirroring ZaloPersonalConnect's
 * structure with one extra mandatory step in front:
 *
 * 1. **Risk acknowledgement** — this is an unofficial channel:
 *    WhatsApp may ban the connected number. The owner must tick the
 *    checkbox and confirm; the acknowledgement is recorded through
 *    `POST /api/channels/whatsapp-personal/risk-ack`. Until it is
 *    stored (and a bot is bound with auto-reply on), the core
 *    supervisor does not register the bridge at all, and the
 *    channel row reports `risk_ack_required`.
 * 2. **Status** — driven entirely by the backend channel row
 *    (`GET /api/channels`): connected when the supervisor has
 *    registered the bridge, otherwise waiting. Honest QR note:
 *    unlike the Zalo bridge, this bridge has no core QR proxy, so
 *    no QR is rendered here — login completes by scanning the QR
 *    from the bridge's own login session once the supervisor
 *    reports the bridge waiting (see the note in the status view).
 */
export default function WhatsAppPersonalConnect({
  channel,
  onChanged,
}: {
  channel: ChannelStatus;
  onChanged(): void;
}) {
  const { t } = useLanguage();
  const [checked, setChecked] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [loginRequested, setLoginRequested] = useState(false);

  const acked = channel.risk_acknowledged;
  const connected = channel.state === "connected";

  async function confirmAck() {
    setBusy(true);
    setError("");
    try {
      await setChannelRiskAck(channel.id, true);
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : t("whatsappPersonal.ackFailed"));
    } finally {
      setBusy(false);
    }
  }

  /** Record the login intent (re-affirming the ack through the same
   *  API) and refresh the row; the supervisor picks the intent up
   *  from the stored channel state — there is no separate login
   *  endpoint in the core for this bridge in P2. */
  async function startLogin() {
    setBusy(true);
    setError("");
    try {
      await setChannelRiskAck(channel.id, true);
      setLoginRequested(true);
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : t("whatsappPersonal.ackFailed"));
    } finally {
      setBusy(false);
    }
  }

  // --- Step 1: mandatory risk acknowledgement -------------------------
  if (!acked) {
    return (
      <div className="space-y-2">
        <p className="flex items-center gap-1.5 text-xs font-medium text-[var(--text)]">
          <ShieldAlert className="h-3.5 w-3.5 shrink-0" />
          {t("whatsappPersonal.riskTitle")}
        </p>
        <p className="text-xs text-[var(--muted)]">
          {t("whatsappPersonal.riskWarning")}
        </p>
        <p className="text-xs text-[var(--muted)]">
          {t("whatsappPersonal.riskSecondary")}
        </p>
        <label className="flex cursor-pointer items-start gap-2 text-xs text-[var(--text)]">
          <input
            type="checkbox"
            checked={checked}
            onChange={(e) => setChecked(e.target.checked)}
            className="mt-0.5"
          />
          {t("whatsappPersonal.riskCheckbox")}
        </label>
        <div className="flex gap-1.5 pt-0.5">
          <button
            type="button"
            onClick={() => void confirmAck()}
            disabled={!checked || busy}
            className={btnCls}
          >
            {busy ? (
              <Loader2 className="h-3.5 w-3.5 animate-spin" />
            ) : (
              <ShieldAlert className="h-3.5 w-3.5" />
            )}
            {t("whatsappPersonal.confirmAck")}
          </button>
        </div>
        {error && (
          <p className="text-xs text-[var(--muted)]" role="alert">
            {error}
          </p>
        )}
      </div>
    );
  }

  // --- Step 2: status ---------------------------------------------------
  return (
    <div className="space-y-2">
      <p className="flex items-center gap-1.5 text-xs text-[var(--text)]">
        <span
          aria-hidden
          className={`h-1.5 w-1.5 rounded-full ${connected ? "bg-emerald-500" : "bg-[var(--border)]"}`}
        />
        {connected
          ? t("whatsappPersonal.connected")
          : t("whatsappPersonal.statusWaiting")}
      </p>
      <p className="text-[11px] text-[var(--muted)]">
        {t("whatsappPersonal.ackRecorded")}
        {channel.risk_acknowledged_at ? ` · ${channel.risk_acknowledged_at}` : ""}
      </p>
      {!connected && (
        <>
          <p className="text-[11px] text-[var(--muted)]">
            {t("whatsappPersonal.statusNote")}
          </p>
          <div className="flex gap-1.5 pt-0.5">
            <button
              type="button"
              onClick={() => void startLogin()}
              disabled={busy}
              className={btnCls}
            >
              {busy ? (
                <Loader2 className="h-3.5 w-3.5 animate-spin" />
              ) : (
                <Smartphone className="h-3.5 w-3.5" />
              )}
              {t("whatsappPersonal.startLogin")}
            </button>
          </div>
          {loginRequested && (
            <p className="text-[11px] text-[var(--muted)]">
              {t("whatsappPersonal.loginRequested")}
            </p>
          )}
        </>
      )}
      {error && (
        <p className="text-xs text-[var(--muted)]" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
