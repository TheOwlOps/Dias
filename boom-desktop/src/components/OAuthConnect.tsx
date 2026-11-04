/**
 * OAuthConnect — OAuth connect card for subscription-based providers.
 *
 * These providers use OAuth (not API keys). All four providers
 * (antigravity, claude-oauth, codex-oauth, gemini-oauth) answer on the
 * GENERIC backend routes — there is no legacy per-provider base:
 *   GET  ${API_BASE}/api/oauth/${providerId}/auth-url  -> { url }
 *   GET  ${API_BASE}/api/oauth/${providerId}/status    -> { connected, email?, expires_at? }
 *   POST ${API_BASE}/api/oauth/${providerId}/disconnect
 * Clicking connect opens the provider's OAuth page in the system
 * browser; the backend callback stores the tokens server-side and the
 * status poll below observes the flip to connected.
 *
 * Explicit sign-in state machine (`phase`):
 *   loading      initial status fetch in flight.
 *     -> connected     status says connected
 *     -> disconnected  status says not connected, OR the probe failed
 *                      (documented probe fallback: a failed probe shows
 *                      as disconnected; a sign-in attempt surfaces the
 *                      real error through the auth-url path below)
 *   disconnected sign-in button shown.
 *     -> waiting       connect(): auth-url fetched + browser opened
 *     -> error         auth-url fetch failed (see below)
 *   waiting      spinner + waiting text + Cancel; status polls every
 *                2s for up to 90 iterations (~3 min).
 *     -> connected     a poll reports connected
 *     -> timeout       poll budget exhausted without connecting
 *     -> error         3 CONSECUTIVE status-fetch failures (a single
 *                      failure keeps waiting)
 *     -> disconnected  Cancel (documented silent path: no error, no toast)
 *   connected    account email + Disconnect button.
 *     -> disconnected  disconnect succeeded
 *     -> connected     disconnect failed: the reason is shown inline
 *                      (errorReason) + notify.error, state STAYS connected
 *   timeout      timeout reason + Retry (Retry = connect() again).
 *     -> waiting/error via connect()
 *   error        a real reason string shown inline + Retry; entering
 *                this state also fires notify.error(reason).
 *     -> waiting/connected via connect()
 *
 * No catch block swallows an error: every failure either enters the
 * error state (with notify.error), sets the inline disconnect error,
 * or is one of the two documented paths above (initial probe fallback,
 * user Cancel). The Tauri-opener catch is a documented fallback to
 * window.open, not an error swallow.
 */
import { useEffect, useRef, useState } from "react";
import { Loader2 } from "lucide-react";
import { API_BASE, apiAuthHeaders } from "../lib/api";
import { useLanguage } from "../lib/language";
import { notify } from "../lib/notify";
import ProviderLogo from "./ProviderLogo";

export type OAuthPhase =
  | "loading"
  | "disconnected"
  | "waiting"
  | "connected"
  | "timeout"
  | "error";

/** Status payload from GET /api/oauth/:id/status (parse-tolerant). */
interface OAuthStatus {
  connected: boolean;
  email: string;
  /** Token expiry (unix seconds) — additive backend field, may be absent. */
  expires_at?: number;
}

const POLL_INTERVAL_MS = 2000;
const POLL_BUDGET = 90; // 90 x 2s = ~3 minutes
const MAX_CONSECUTIVE_POLL_FAILURES = 3;

function parseStatus(data: unknown): OAuthStatus {
  const d = (data ?? {}) as Record<string, unknown>;
  return {
    connected: Boolean(d.connected),
    email: typeof d.email === "string" ? d.email : "",
    expires_at: typeof d.expires_at === "number" ? d.expires_at : undefined,
  };
}

function errMessage(e: unknown): string {
  return e instanceof Error ? e.message : String(e);
}

/**
 * Best-effort extraction of a server-provided error string from a
 * non-OK response body. The HTTP status is always surfaced by the
 * caller, so an unparseable body loses nothing — it just has no
 * extra detail to add.
 */
async function serverErrorDetail(res: Response): Promise<string> {
  try {
    const body: unknown = await res.json();
    if (body !== null && typeof body === "object" && "error" in body) {
      const detail = String((body as { error: unknown }).error);
      return detail && detail !== "undefined" ? detail : "";
    }
  } catch {
    // Body was not JSON — the caller still reports the HTTP status.
  }
  return "";
}

export function OAuthConnect({
  providerId,
  providerName,
  labelCls,
  inputCls,
}: {
  providerId: string;
  providerName: string;
  labelCls: string;
  inputCls: string;
}) {
  // ALWAYS the generic OAuth base — the legacy antigravity-only base
  // was removed with the backend route unification.
  const base = `${API_BASE}/api/oauth/${providerId}`;
  const { t } = useLanguage();
  const [phase, setPhase] = useState<OAuthPhase>("loading");
  const [email, setEmail] = useState("");
  /** Token expiry from the last status payload (not rendered). */
  const [, setExpiresAt] = useState<number | undefined>(undefined);
  /**
   * The current real error reason, or null. In the `error` phase it is
   * THE state content; in the `connected` phase it carries a failed
   * disconnect's reason while the state stays connected.
   */
  const [errorReason, setErrorReason] = useState<string | null>(null);
  const [disconnecting, setDisconnecting] = useState(false);
  /** Monotonic run id: bumped on every connect()/cancel/unmount so a
   *  stale poll loop can tell it has been superseded and stop silently
   *  (the documented Cancel path). */
  const runRef = useRef(0);
  /** Guards against a second connect() while the auth-url fetch (the
   *  brief window before `waiting` is entered) is still in flight. */
  const startingRef = useRef(false);

  /** Enter the error state with a real reason + toast. */
  function enterError(reason: string) {
    setErrorReason(reason);
    setPhase("error");
    notify.error(reason);
  }

  /* ---------------- initial status probe (loading) ---------------- */
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const res = await fetch(`${base}/status`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (cancelled) return;
        if (!res.ok) {
          // Documented probe fallback (see header): shows as
          // disconnected; signing in surfaces the real error.
          setPhase("disconnected");
          return;
        }
        const status = parseStatus(await res.json());
        if (cancelled) return;
        setEmail(status.email);
        setExpiresAt(status.expires_at);
        setPhase(status.connected ? "connected" : "disconnected");
      } catch {
        // Documented probe fallback (see header).
        if (!cancelled) setPhase("disconnected");
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [base]);

  /* Invalidate any in-flight poll loop on unmount. */
  useEffect(() => {
    const runs = runRef;
    return () => {
      runs.current++;
    };
  }, []);

  /* ---------------- connect + poll (waiting) ---------------- */
  async function connect() {
    if (startingRef.current) return;
    startingRef.current = true;
    const run = ++runRef.current;
    const isCurrent = () => runRef.current === run;
    setErrorReason(null);
    try {
      let url: string;
      try {
        const res = await fetch(`${base}/auth-url`, {
          headers: { ...(await apiAuthHeaders()) },
        });
        if (!isCurrent()) return;
        if (!res.ok) {
          const detail = await serverErrorDetail(res);
          enterError(
            `${t("oauth.errorHttp")} (HTTP ${res.status})${detail ? `: ${detail}` : ""}`,
          );
          return;
        }
        const data: unknown = await res.json().catch(() => null);
        url =
          data !== null && typeof data === "object" && "url" in data
            ? String((data as { url: unknown }).url ?? "")
            : "";
        if (!url) {
          enterError(t("oauth.errorNoAuthUrl"));
          return;
        }
      } catch (e) {
        if (!isCurrent()) return;
        enterError(`${t("oauth.errorNetwork")}: ${errMessage(e)}`);
        return;
      }

      // Open in the system browser via the Tauri opener (window.open
      // doesn't work reliably inside Tauri's webview); the catch is
      // the documented window.open fallback, not an error swallow.
      try {
        const { openUrl } = await import("@tauri-apps/plugin-opener");
        await openUrl(url);
      } catch {
        window.open(url, "_blank", "noopener");
      }
      if (!isCurrent()) return;
      setPhase("waiting");

      // Poll for completion — the callback stores tokens server-side.
      let consecutiveFailures = 0;
      for (let i = 0; i < POLL_BUDGET; i++) {
        await new Promise((r) => setTimeout(r, POLL_INTERVAL_MS));
        if (!isCurrent()) return; // Cancel path: stop silently.
        try {
          const res = await fetch(`${base}/status`, {
          headers: { ...(await apiAuthHeaders()) },
        });
          if (!res.ok) throw new Error(`HTTP ${res.status}`);
          const status = parseStatus(await res.json());
          consecutiveFailures = 0;
          if (status.connected) {
            setEmail(status.email);
            setExpiresAt(status.expires_at);
            setErrorReason(null);
            setPhase("connected");
            return;
          }
        } catch (e) {
          if (!isCurrent()) return; // Cancel path: stop silently.
          consecutiveFailures++;
          if (consecutiveFailures >= MAX_CONSECUTIVE_POLL_FAILURES) {
            enterError(`${t("oauth.errorStatusCheck")}: ${errMessage(e)}`);
            return;
          }
          // A single failure keeps waiting.
        }
      }
      if (!isCurrent()) return; // Cancel path: stop silently.
      setPhase("timeout");
    } finally {
      startingRef.current = false;
    }
  }

  /** Cancel during waiting: back to disconnected, silently. */
  function cancelConnect() {
    runRef.current++;
    setErrorReason(null);
    setPhase("disconnected");
  }

  /* ---------------- disconnect ---------------- */
  async function disconnect() {
    setDisconnecting(true);
    try {
      const res = await fetch(`${base}/disconnect`, {
        method: "POST",
        headers: { ...(await apiAuthHeaders()) },
      });
      if (!res.ok) {
        const detail = await serverErrorDetail(res);
        throw new Error(
          `(HTTP ${res.status})${detail ? `: ${detail}` : ""}`,
        );
      }
      setEmail("");
      setExpiresAt(undefined);
      setErrorReason(null);
      setPhase("disconnected");
    } catch (e) {
      // The state STAYS connected; the reason is shown inline and
      // toasted, and Disconnect stays available to try again.
      const detail = errMessage(e);
      const reason = detail.startsWith("(")
        ? `${t("oauth.errorDisconnect")} ${detail}`
        : `${t("oauth.errorDisconnect")}: ${detail}`;
      setErrorReason(reason);
      notify.error(reason);
    } finally {
      setDisconnecting(false);
    }
  }

  /* ---------------- render ---------------- */

  // Only the Google-family providers actually sign in with Google;
  // Claude/Codex OAuth get their own vendor-correct sign-in buttons
  // (with the provider's logo) instead of the old generic button.
  const isGoogleFamily =
    providerId === "antigravity" || providerId === "gemini-oauth";

  function signInButton() {
    if (isGoogleFamily) {
      return (
        <button
          type="button"
          onClick={() => void connect()}
          className="flex h-9 w-full items-center justify-center gap-2 rounded-lg bg-white px-3 text-sm font-medium text-gray-900 transition-opacity hover:opacity-90"
        >
          <svg className="h-4 w-4" viewBox="0 0 24 24" aria-hidden="true">
            <path
              fill="#4285F4"
              d="M23.5 12.3c0-.9-.1-1.5-.3-2.3H12v4.3h6.5c-.1 1.1-.8 2.7-2.4 3.8l-.1.1 3.5 2.7.2.1c2.2-2 3.8-5 3.8-8.7z"
            />
            <path
              fill="#34A853"
              d="M12 24c3.2 0 5.9-1.1 7.9-2.9l-3.8-2.9c-1 .7-2.4 1.2-4.1 1.2-3.1 0-5.8-2.1-6.8-5l-.1.1-3.7 2.9v.1C3.4 21.4 7.4 24 12 24z"
            />
            <path
              fill="#FBBC05"
              d="M5.2 14.4c-.2-.7-.4-1.5-.4-2.4s.1-1.7.4-2.4l-.1-.1-3.7-2.9-.1.1C.5 8.3 0 10.1 0 12s.5 3.7 1.4 5.3l3.8-2.9z"
            />
            <path
              fill="#EA4335"
              d="M12 4.7c1.8 0 3 .8 3.7 1.4l3.3-3.2C17.9 1.1 15.2 0 12 0 7.4 0 3.4 2.6 1.4 6.7l3.8 2.9c1-2.9 3.7-4.9 6.8-4.9z"
            />
          </svg>
          {t("providers.connectWithGoogle")}
        </button>
      );
    }
    const label =
      providerId === "codex-oauth"
        ? t("oauth.signInWithChatGPT")
        : providerId === "claude-oauth"
          ? t("oauth.signInWithClaude")
          : t("providers.signIn");
    return (
      <button
        type="button"
        onClick={() => void connect()}
        className="flex h-9 w-full items-center justify-center gap-2 rounded-lg bg-[var(--text)] px-3 text-sm font-medium text-[var(--bg)] transition-opacity hover:opacity-90"
      >
        <ProviderLogo providerId={providerId} size={16} className="shrink-0" />
        {label}
      </button>
    );
  }

  function retryButton() {
    return (
      <button
        type="button"
        onClick={() => void connect()}
        className="h-9 shrink-0 rounded-lg border border-[var(--border)] px-3 text-sm text-[var(--text)] transition-colors hover:bg-[var(--surface-2)]"
      >
        {t("common.retry")}
      </button>
    );
  }

  return (
    <div>
      <label className={labelCls}>{t("providers.accountOf", { name: providerName })}</label>

      {phase === "loading" && (
        <div className={`${inputCls} flex items-center justify-center gap-2 text-[var(--muted)]`}>
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
          {t("common.loading")}
        </div>
      )}

      {phase === "connected" && (
        <>
          <div className="flex items-center gap-2">
            <div className={`${inputCls} flex items-center truncate`}>
              {email || t("providers.connected")}
            </div>
            <button
              type="button"
              onClick={() => void disconnect()}
              disabled={disconnecting}
              className="h-9 shrink-0 rounded-lg border border-[var(--border)] px-3 text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)] disabled:opacity-50"
            >
              {t("providers.disconnect")}
            </button>
          </div>
          {errorReason && (
            <p role="alert" className="mt-2 text-xs text-red-400">
              {errorReason}
            </p>
          )}
        </>
      )}

      {phase === "waiting" && (
        <div>
          <div className="flex items-center gap-2">
            <div className={`${inputCls} flex items-center justify-center gap-2 text-[var(--muted)]`}>
              <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
              {t("oauth.waitingTitle")}
            </div>
            <button
              type="button"
              onClick={cancelConnect}
              className="h-9 shrink-0 rounded-lg border border-[var(--border)] px-3 text-sm text-[var(--muted)] transition-colors hover:text-[var(--text)]"
            >
              {t("providers.cancel")}
            </button>
          </div>
          <p className="mt-1.5 text-[11px] leading-relaxed text-[var(--muted)]">
            {t("oauth.waitingHint")}
          </p>
        </div>
      )}

      {phase === "disconnected" && signInButton()}

      {phase === "timeout" && (
        <div className="flex items-center gap-2">
          <p role="alert" className="min-w-0 flex-1 text-xs leading-relaxed text-red-400">
            {t("oauth.timedOut")}
          </p>
          {retryButton()}
        </div>
      )}

      {phase === "error" && (
        <div className="flex items-center gap-2">
          <p role="alert" className="min-w-0 flex-1 text-xs leading-relaxed text-red-400">
            {errorReason ?? t("oauth.errorGeneric")}
          </p>
          {retryButton()}
        </div>
      )}

      <p className="mt-1.5 text-xs text-[var(--muted)]">
        {t("providers.oauthHint")}
      </p>
    </div>
  );
}

export default OAuthConnect;
