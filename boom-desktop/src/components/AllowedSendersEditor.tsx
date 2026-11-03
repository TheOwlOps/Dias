/**
 * AllowedSendersEditor — the shared sender-allowlist editor for
 * admission at intake (IDEA 2). Used for the per-bot list (BotPanel)
 * and the per-channel-binding list (channel binding controls): a
 * simple list with add/remove; every change saves immediately
 * through the host's `onSave`. An empty list means "not enforced" —
 * everyone may reach the bot, exactly as before allowlists existed.
 */
import { useState } from "react";
import { Plus, X } from "lucide-react";
import type { AllowedSender } from "../lib/types";
import { useLanguage } from "../lib/language";

export function AllowedSendersEditor({
  entries,
  channelOptions,
  fixedChannel,
  onSave,
}: {
  entries: AllowedSender[];
  /** Channels offered in the add-row select (ignored when fixedChannel is set). */
  channelOptions: string[];
  /** When set, entries are pinned to this channel (binding editor). */
  fixedChannel?: string;
  onSave(entries: AllowedSender[]): Promise<void>;
}) {
  const { t } = useLanguage();
  const [channel, setChannel] = useState("");
  const [senderId, setSenderId] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const channelValue = fixedChannel ?? (channel || channelOptions[0] || "");
  const canAdd =
    !busy && channelValue.trim().length > 0 && senderId.trim().length > 0;

  const apply = async (next: AllowedSender[]) => {
    setBusy(true);
    setError(null);
    try {
      await onSave(next);
    } catch (e) {
      setError(
        e instanceof Error ? e.message : t("botPanel.admission.saveFailed"),
      );
    } finally {
      setBusy(false);
    }
  };

  const add = () => {
    const entry = {
      channel: channelValue.trim(),
      sender_id: senderId.trim(),
    };
    if (
      entries.some(
        (e) => e.channel === entry.channel && e.sender_id === entry.sender_id,
      )
    ) {
      setSenderId("");
      return;
    }
    setSenderId("");
    void apply([...entries, entry]);
  };

  return (
    <div className="allowed-senders-editor">
      {entries.length === 0 ? (
        <p className="botpanel-note">{t("botPanel.admission.empty")}</p>
      ) : (
        <ul className="botpanel-chips" aria-label={t("botPanel.admission.title")}>
          {entries.map((e) => (
            <li key={`${e.channel}:${e.sender_id}`} className="botpanel-chip">
              <span>
                {e.channel} · {e.sender_id}
              </span>
              <button
                type="button"
                className="botpanel-chip-remove"
                aria-label={t("botPanel.admission.remove", {
                  sender: e.sender_id,
                })}
                disabled={busy}
                onClick={() =>
                  void apply(
                    entries.filter(
                      (x) =>
                        !(x.channel === e.channel && x.sender_id === e.sender_id),
                    ),
                  )
                }
              >
                <X size={12} aria-hidden="true" />
              </button>
            </li>
          ))}
        </ul>
      )}
      <div className="botpanel-form-actions">
        {!fixedChannel &&
          (channelOptions.length > 0 ? (
            <select
              className="botpanel-routine-input"
              value={channelValue}
              onChange={(e) => setChannel(e.target.value)}
              disabled={busy}
              aria-label={t("botPanel.admission.channelLabel")}
            >
              {channelOptions.map((c) => (
                <option key={c} value={c}>
                  {c}
                </option>
              ))}
            </select>
          ) : (
            <input
              className="botpanel-routine-input"
              value={channel}
              onChange={(e) => setChannel(e.target.value)}
              placeholder={t("botPanel.admission.channelLabel")}
              disabled={busy}
              aria-label={t("botPanel.admission.channelLabel")}
            />
          ))}
        <input
          className="botpanel-routine-input"
          value={senderId}
          onChange={(e) => setSenderId(e.target.value)}
          placeholder={t("botPanel.admission.senderPlaceholder")}
          disabled={busy}
          aria-label={t("botPanel.admission.senderLabel")}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              if (canAdd) add();
            }
          }}
        />
        <button
          type="button"
          className="botpanel-pill-btn"
          disabled={!canAdd}
          onClick={add}
        >
          <Plus size={14} aria-hidden="true" />
          {t("botPanel.admission.add")}
        </button>
      </div>
      {error && (
        <p className="botpanel-form-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
