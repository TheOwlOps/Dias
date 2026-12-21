import { useLanguage } from "../../lib/language";
import { useState } from "react";
import { Check, Copy } from "lucide-react";
import type { AcceptMode } from "./routineModel";

/** Small copy-to-clipboard button used by the webhook rows/block. */
export function CopyButton({ text, label }: { text: string; label: string }) {
  const { t } = useLanguage();
  const [copied, setCopied] = useState(false);
  return (
    <button
      type="button"
      className="botpanel-copy-btn"
      aria-label={`${label}: ${t("botPanel.routine.copy")}`}
      title={t("botPanel.routine.copy")}
      onClick={() => {
        void (async () => {
          try {
            await navigator.clipboard.writeText(text);
            setCopied(true);
            setTimeout(() => setCopied(false), 1500);
          } catch {
            // Clipboard unavailable (permissions/webview) — no-op; the
            // value stays visible for manual copying.
          }
        })();
      }}
    >
      {copied ? <Check size={13} aria-hidden="true" /> : <Copy size={13} aria-hidden="true" />}
    </button>
  );
}

/** Accept-mode segmented control (IDEA 2): Auto | Observe | Off. */
export function AcceptModeControl({
  value,
  onChange,
  disabled,
}: {
  value: AcceptMode;
  onChange(mode: AcceptMode): void;
  disabled?: boolean;
}) {
  const { t } = useLanguage();
  return (
    <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.admission.modeLabel")}>
      {(
        [
          ["auto", "botPanel.admission.modeAuto"],
          ["observe", "botPanel.admission.modeObserve"],
          ["off", "botPanel.admission.modeOff"],
        ] as Array<[AcceptMode, string]>
      ).map(([mode, key]) => (
        <button
          key={mode}
          type="button"
          className={`botpanel-preset-chip${value === mode ? " is-active" : ""}`}
          aria-pressed={value === mode}
          disabled={disabled}
          onClick={() => onChange(mode)}
        >
          {t(key)}
        </button>
      ))}
    </div>
  );
}
