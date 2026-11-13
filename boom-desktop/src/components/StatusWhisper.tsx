/**
 * StatusWhisper — renders the one status whisper line for a running
 * turn (see statusWhisper.ts for the derivation rules). Specific
 * statuses show immediately; the generic phrase waits
 * `WHISPER_GENERIC_DELAY_MS` (GrokBot's delayed generic status), and
 * once any whisper text has shown, the line never blanks again
 * mid-turn (a later generic phase must not flicker the line away).
 */
import { useEffect, useState } from "react";
import { WHISPER_GENERIC_DELAY_MS, type Whisper } from "./statusWhisper";

/** Whether the whisper line should be visible yet. */
export function useWhisperVisible(specific: boolean): boolean {
  const [shown, setShown] = useState(specific);
  useEffect(() => {
    if (specific) {
      setShown(true);
      return;
    }
    if (shown) return; // already visible — a generic phase can't hide it
    const id = window.setTimeout(
      () => setShown(true),
      WHISPER_GENERIC_DELAY_MS,
    );
    return () => window.clearTimeout(id);
  }, [specific, shown]);
  return specific || shown;
}

export function StatusWhisperLine({
  whisper,
  count,
}: {
  whisper: Whisper;
  /** Optional quiet progress counter (e.g. "2/4" plan steps done). */
  count?: string;
}) {
  const visible = useWhisperVisible(whisper.specific);
  if (!visible) return null;
  return (
    <div className="status-whisper" role="status" aria-live="polite">
      {/* Keyed by text: a state change remounts the wrapper so the
          whisper-swap rise/fade plays instead of the line swapping in
          place. The shimmer stays on the inner text span. */}
      <span key={whisper.text} className="whisper-swap">
        <span className="status-whisper-text">{whisper.text}</span>
      </span>
      {count && (
        <span className="status-whisper-count" aria-hidden="true">
          {count}
        </span>
      )}
    </div>
  );
}
