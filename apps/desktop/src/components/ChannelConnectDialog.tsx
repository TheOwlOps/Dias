import { useEffect, useRef, useState } from "react";
import { Eye, EyeOff, KeyRound, Loader2, X } from "lucide-react";
import { connectChannel } from "../lib/api";
import { useLanguage } from "../lib/language";

/**
 * ChannelConnectDialog — modal for connecting a channel with a bot token.
 *
 * Backend contract (new):
 *   POST /api/channels/:id/connect  body { token } -> 2xx on success,
 *   non-2xx with {"error": "..."} on failure. The real backend error message
 *   is shown verbatim — never replaced with placeholder text.
 *
 * Security: the token lives only in component state and is wiped when the
 * dialog closes. It is sent only to the local backend, never persisted.
 */

interface Props {
  /** Channel id (stable, used in the /api/channels/:id/connect URL). */
  channelId: string | null;
  /** Human-readable channel name for the title. */
  channelName: string;
  /** Called when the modal should close (backdrop click, X, or success). */
  onClose: () => void;
  /** Called after a successful connect so the list can refresh. */
  onConnected: () => void;
}

export default function ChannelConnectDialog({
  channelId,
  channelName,
  onClose,
  onConnected,
}: Props) {
  const { t } = useLanguage();
  const [token, setToken] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Exit motion (house pattern, cf. CreateBotDialog): closing plays
  // the fade/pop-out pair, then the parent unmounts us.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );

  // Reset the form every time the dialog opens for a (possibly) new channel.
  useEffect(() => {
    if (channelId !== null) {
      if (closeTimer.current !== null) {
        window.clearTimeout(closeTimer.current);
        closeTimer.current = null;
      }
      setToken("");
      setShowToken(false);
      setBusy(false);
      setError(null);
      setClosing(false);
    }
  }, [channelId]);

  // Escape closes the dialog through the same wipe-and-close path
  // as the backdrop / X. This dialog also
  // renders in the Sidebar (ChannelMonitor), where the Marketplace's
  // nested-overlay Escape machinery does not exist and App's global
  // Escape only closes settings/the mobile drawer — Escape used to
  // do nothing there. Capture phase + stopPropagation (the
  // CommandPalette C6 pattern): this dialog is the topmost layer
  // while open, so outer layers must not also react to the key.
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  // The wipe-and-close path every UI close route (backdrop, X,
  // Cancel, Escape) shares: wipe the credential, play the exit
  // motion, then report the close upward. Kept in a ref so the
  // capture-phase Escape listener below always calls the latest
  // closure (same reason onCloseRef exists).
  const requestCloseRef = useRef<() => void>(() => {});
  requestCloseRef.current = () => {
    if (busy || closing) return;
    setToken(""); // wipe the credential from state
    setShowToken(false);
    setError(null);
    setClosing(true);
    closeTimer.current = window.setTimeout(() => {
      closeTimer.current = null;
      onCloseRef.current();
    }, 140);
  };
  useEffect(() => {
    if (channelId === null) return;
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      requestCloseRef.current();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [channelId]);

  if (channelId === null) return null;

  function handleClose(): void {
    requestCloseRef.current();
  }

  async function handleSave(): Promise<void> {
    if (token.trim() === "") {
      setError(t("channels.dialog.enterToken"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await connectChannel(channelId as string, token);
      setToken("");
      setBusy(false);
      onConnected();
      onClose();
    } catch (e) {
      // Surface the backend's real error verbatim.
      setError(e instanceof Error ? e.message : t("channels.dialog.connectFailed"));
      setBusy(false);
    }
  }

  const inputCls =
    "w-full rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--surface)] px-3 py-2 text-sm text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none disabled:opacity-50 font-mono";

  return (
    <div
      className={`${closing ? "fade-out" : "fade-in"} fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4`}
      onClick={handleClose}
      role="dialog"
      aria-modal="true"
      aria-label={`${t("channels.dialog.title")} ${channelName}`}
    >
      <div
        className={`${closing ? "dialog-pop-out" : "dialog-pop-in"} w-full max-w-md rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-5`}
        onClick={(e) => e.stopPropagation()}
      >
        {/* Header */}
        <div className="mb-4 flex items-center justify-between">
          <div className="flex items-center gap-2">
            <KeyRound className="h-5 w-5 text-[var(--muted)]" />
            <h2 className="text-base font-semibold text-[var(--text)]">
              {t("channels.dialog.title")} {channelName}
            </h2>
          </div>
          <button
            type="button"
            onClick={handleClose}
            className="rounded-lg p-1 text-[var(--muted)] hover:text-[var(--text)]"
            aria-label={t("common.close")}
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {error && (
          <div
            role="alert"
            className="mb-3 rounded-[var(--radius-control)] border border-[var(--border)] bg-[color-mix(in_srgb,var(--bg)_60%,transparent)] px-3 py-2 text-sm text-[var(--text)]"
          >
            {error}
          </div>
        )}

        <form
          onSubmit={(e) => {
            e.preventDefault();
            void handleSave();
          }}
        >
          <div className="mb-4">
            <label
              className="mb-1 block text-xs font-medium uppercase tracking-wide text-[var(--muted)]"
              htmlFor="channel-token"
            >
              {t("channels.dialog.botToken")}
            </label>
            <div className="relative">
              <input
                id="channel-token"
                type={showToken ? "text" : "password"}
                value={token}
                onChange={(e) => setToken(e.target.value)}
                placeholder={t("channels.dialog.tokenPlaceholder")}
                autoComplete="off"
                spellCheck={false}
                disabled={busy}
                autoFocus
                className={`${inputCls} pr-10`}
              />
              <button
                type="button"
                onClick={() => setShowToken((v) => !v)}
                className="absolute right-2 top-1/2 -translate-y-1/2 rounded p-1 text-[var(--muted)] hover:text-[var(--text)]"
                aria-label={showToken ? t("channels.dialog.hideToken") : t("channels.dialog.showToken")}
              >
                {showToken ? <EyeOff className="h-4 w-4" /> : <Eye className="h-4 w-4" />}
              </button>
            </div>
            <p className="mt-1.5 text-xs text-[var(--muted)]">
              {t("channels.dialog.tokenPrivacy")}
            </p>
          </div>

          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={handleClose}
              disabled={busy}
              className="rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--surface-2)] px-4 py-2 text-sm font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
            >
              {t("common.cancel")}
            </button>
            <button
              type="submit"
              disabled={busy}
              className="flex items-center justify-center gap-2 rounded-[var(--radius-control)] bg-[var(--accent)] px-4 py-2 text-sm font-medium text-[var(--bg)] hover:bg-[var(--accent-hover)] disabled:opacity-50"
            >
              {busy && <Loader2 className="h-4 w-4 animate-spin" />}
              {busy ? t("channels.dialog.connecting") : t("channels.dialog.saveAndConnect")}
            </button>
          </div>
        </form>
      </div>
    </div>
  );
}
