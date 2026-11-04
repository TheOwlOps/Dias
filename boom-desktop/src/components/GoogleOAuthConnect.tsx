import { useEffect, useRef, useState } from "react";
import { ExternalLink, Loader2 } from "lucide-react";
import {
  API_BASE,
  apiAuthHeaders,
  getGoogleOAuthConfig,
  getGoogleOAuthUrl,
  saveGoogleOAuthConfig,
} from "../lib/api";
import { useLanguage } from "../lib/language";

const btnCls =
  "inline-flex flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-md border border-[var(--border)] bg-white px-2 py-1.5 text-xs font-medium text-[#1f1f1f] hover:bg-[#f2f2f2] disabled:opacity-50";

const inputCls =
  "w-full rounded border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-xs text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none";

/** Google "G" logo (inline SVG, brand colors). */
function GoogleG({ className = "h-3.5 w-3.5" }: { className?: string }) {
  return (
    <svg viewBox="0 0 24 24" className={className} aria-hidden="true">
      <path
        fill="#4285F4"
        d="M23.49 12.27c0-.79-.07-1.54-.19-2.27H12v4.51h6.47c-.29 1.48-1.14 2.73-2.4 3.58v3h3.86c2.26-2.09 3.56-5.17 3.56-8.82z"
      />
      <path
        fill="#34A853"
        d="M12 24c3.24 0 5.95-1.08 7.93-2.91l-3.86-3c-1.08.72-2.45 1.16-4.07 1.16-3.13 0-5.78-2.11-6.73-4.96H1.29v3.09C3.26 21.3 7.31 24 12 24z"
      />
      <path
        fill="#FBBC05"
        d="M5.27 14.29c-.25-.72-.38-1.49-.38-2.29s.14-1.57.38-2.29V6.62H1.29C.47 8.24 0 10.06 0 12s.47 3.76 1.29 5.38l3.98-3.09z"
      />
      <path
        fill="#EA4335"
        d="M12 4.75c1.77 0 3.35.61 4.6 1.8l3.42-3.42C17.95 1.19 15.24 0 12 0 7.31 0 3.26 2.7 1.29 6.62l3.98 3.09C6.22 6.86 8.87 4.75 12 4.75z"
      />
    </svg>
  );
}

/** Open a URL in the system browser (Tauri) or a new tab (web dev). */
async function openExternal(url: string): Promise<void> {
  try {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

const POLL_MS = 2000;
const POLL_TIMEOUT_MS = 5 * 60 * 1000;

/**
 * One-click Google OAuth for Gmail / Drive / Calendar / Fit: the user logs
 * in with Google in their browser instead of pasting codes by hand.
 *
 * Step 1 (first run): enter the Google Cloud OAuth client ID + secret.
 * Step 2: one click opens the Google consent screen; the callback lands
 * back on this server and persists the token — the UI polls until
 * `onConnected` fires.
 */
export default function GoogleOAuthConnect({
  connectorId,
  connectorName,
  onConnected,
}: {
  connectorId: string;
  connectorName: string;
  onConnected(): void;
}) {
  const { t } = useLanguage();
  const [configured, setConfigured] = useState<boolean | null>(null);
  const [cfgError, setCfgError] = useState("");
  const [clientId, setClientId] = useState("");
  const [clientSecret, setClientSecret] = useState("");
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState("");
  const [starting, setStarting] = useState(false);
  const [waiting, setWaiting] = useState(false);
  const [startError, setStartError] = useState("");
  const pollRef = useRef<number | null>(null);
  const deadlineRef = useRef(0);

  useEffect(() => {
    let cancelled = false;
    getGoogleOAuthConfig(connectorId)
      .then((c) => {
        if (!cancelled) setConfigured(c.configured);
      })
      .catch((e) => {
        if (!cancelled)
          setCfgError(e instanceof Error ? e.message : t("connectors.googleOAuth.loadConfigFailed"));
      });
    return () => {
      cancelled = true;
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
    };
  }, [connectorId]);

  function stopPolling() {
    if (pollRef.current !== null) {
      window.clearInterval(pollRef.current);
      pollRef.current = null;
    }
    setWaiting(false);
  }

  async function pollForConnection() {
    try {
      // A stored token means connected — re-read the connector list.
      const res = await fetch(`${API_BASE}/api/connectors`, {
        headers: { ...(await apiAuthHeaders()) },
      });
      const body = (await res.json().catch(() => null)) as {
        connectors?: { id: string; connected: boolean }[];
      } | null;
      const me = body?.connectors?.find((x) => x.id === connectorId);
      if (me?.connected) {
        stopPolling();
        onConnected();
        return;
      }
    } catch {
      // Transient backend hiccup — keep polling until the deadline.
    }
    if (Date.now() > deadlineRef.current) {
      stopPolling();
      setStartError(t("connectors.googleOAuth.timeoutMessage"));
    }
  }

  async function handleSaveConfig() {
    setSaveError("");
    if (!clientId.trim() || !clientSecret.trim()) {
      setSaveError(t("connectors.googleOAuth.enterBoth"));
      return;
    }
    setSaving(true);
    try {
      await saveGoogleOAuthConfig(connectorId, clientId, clientSecret);
      const c = await getGoogleOAuthConfig(connectorId);
      setConfigured(c.configured);
      setClientSecret("");
    } catch (e) {
      setSaveError(e instanceof Error ? e.message : t("connectors.googleOAuth.saveFailed"));
    } finally {
      setSaving(false);
    }
  }

  async function handleConnect() {
    setStartError("");
    setStarting(true);
    try {
      const url = await getGoogleOAuthUrl(connectorId);
      await openExternal(url);
      // The browser tab lands back on this server; poll until the
      // callback persists the token.
      deadlineRef.current = Date.now() + POLL_TIMEOUT_MS;
      setWaiting(true);
      pollRef.current = window.setInterval(() => void pollForConnection(), POLL_MS);
    } catch (e) {
      setStartError(e instanceof Error ? e.message : t("connectors.googleOAuth.openFailed"));
    } finally {
      setStarting(false);
    }
  }

  if (configured === null) {
    return cfgError ? (
      <p className="text-xs text-[var(--muted)]" role="alert">{cfgError}</p>
    ) : (
      <p className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <Loader2 className="h-3.5 w-3.5 animate-spin" /> {t("common.loading")}
      </p>
    );
  }

  // Step 1: no Google OAuth client configured yet.
  if (!configured) {
    return (
      <div className="space-y-2">
        <p className="text-xs text-[var(--muted)]">
          {t("connectors.googleOAuth.needClient")}{" "}
          <a
            href="https://console.cloud.google.com/apis/credentials"
            target="_blank"
            rel="noopener noreferrer"
            className="inline-flex items-center gap-0.5 underline hover:text-[var(--text)]"
          >
            {t("connectors.googleOAuth.howToCreate")} <ExternalLink className="h-3 w-3" />
          </a>
        </p>
        <ol className="list-decimal space-y-0.5 pl-4 text-[11px] text-[var(--muted)]">
          <li>
            {t("connectors.googleOAuth.step1Lead")}{" "}
            <b>console.cloud.google.com</b> → <b>APIs &amp; Services</b> →{" "}
            <b>Credentials</b> → <b>Create Credentials</b> → <b>OAuth client ID</b>{" "}
            {t("connectors.googleOAuth.step1Type")} <b>Desktop app</b>).
          </li>
          <li>
            {t("connectors.googleOAuth.step2")}{" "}
            <code className="rounded bg-[var(--surface-2)] px-1 font-mono text-[10px]">
              http://localhost:18080/api/connectors/{connectorId}/oauth/callback
            </code>
          </li>
          <li>{t("connectors.googleOAuth.step3")}</li>
          <li>
            {t("connectors.googleOAuth.step4Lead")} <b>Client ID</b>{" "}
            {t("connectors.googleOAuth.step4And")} <b>Client Secret</b>{" "}
            {t("connectors.googleOAuth.step4Tail")}
          </li>
        </ol>
        <input
          value={clientId}
          onChange={(e) => setClientId(e.target.value)}
          placeholder="Google OAuth Client ID"
          autoComplete="off"
          spellCheck={false}
          className={inputCls}
          aria-label="Google OAuth Client ID"
        />
        <input
          value={clientSecret}
          onChange={(e) => setClientSecret(e.target.value)}
          placeholder="Google OAuth Client Secret"
          type="password"
          autoComplete="off"
          spellCheck={false}
          className={inputCls}
          aria-label="Google OAuth Client Secret"
        />
        {saveError && (
          <p className="text-xs text-[var(--muted)]" role="alert">{saveError}</p>
        )}
        <div className="flex gap-1.5 pt-0.5">
          <button
            type="button"
            onClick={() => void handleSaveConfig()}
            disabled={saving}
            className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
          >
            {saving ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : null}
            {t("connectors.save")}
          </button>
        </div>
      </div>
    );
  }

  // Step 2: configured — one click opens the Google login in the browser.
  return (
    <div className="space-y-2">
      <div className="flex gap-1.5 pt-0.5">
        <button
          type="button"
          onClick={() => void handleConnect()}
          disabled={starting || waiting}
          className={btnCls}
        >
          {starting || waiting ? (
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
          ) : (
            <GoogleG />
          )}
          {waiting ? t("connectors.waitingSignIn") : t("connectors.googleOAuth.signInWithGoogle")}
        </button>
      </div>
      <p className="text-[11px] text-[var(--muted)]">
        {t("connectors.googleOAuth.connectDescLead")} {connectorName}{" "}
        {t("connectors.googleOAuth.connectDescTail")}
      </p>
      {waiting && (
        <button
          type="button"
          onClick={() => void pollForConnection()}
          className="text-[11px] text-[var(--muted)] underline hover:text-[var(--text)]"
        >
          {t("connectors.alreadySignedIn")}
        </button>
      )}
      {startError && (
        <p className="text-xs text-[var(--muted)]" role="alert">{startError}</p>
      )}
    </div>
  );
}
