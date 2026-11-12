import { useEffect, useRef, useState } from "react";
import { ExternalLink, Facebook, Loader2 } from "lucide-react";
import {
  API_BASE,
  apiAuthHeaders,
  getGoogleOAuthConfig as getOAuthConfig,
  getGoogleOAuthUrl as getOAuthUrl,
  saveGoogleOAuthConfig as saveOAuthConfig,
} from "../lib/api";
import { useLanguage } from "../lib/language";

// The /api/connectors/{id}/oauth/* endpoints are generic (Google-named
// helpers in lib/api); they serve the Meta connector unchanged.

const btnCls =
  "inline-flex flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-md border border-[#1877F2] bg-[#1877F2] px-2 py-1.5 text-xs font-medium text-white hover:bg-[#1667d6] disabled:opacity-50";

const inputCls =
  "w-full rounded border border-[var(--border)] bg-[var(--bg)] px-2.5 py-1.5 text-xs text-[var(--text)] placeholder:text-[var(--muted)] focus:border-[var(--muted)] focus:outline-none";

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
 * One-click Meta OAuth for the Social connector (Facebook / Instagram /
 * Threads): the user approves on facebook.com instead of pasting codes.
 *
 * Step 1 (first run): enter the Meta app's App ID + App Secret.
 * Step 2: one click opens the Facebook consent screen; the callback
 * lands back on this server and persists the token — the UI polls
 * until `onConnected` fires. Scopes are minimal (own Pages read/post +
 * Instagram) and revocable anytime in Facebook settings.
 */
export default function MetaOAuthConnect({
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
    getOAuthConfig(connectorId)
      .then((c) => {
        if (!cancelled) setConfigured(c.configured);
      })
      .catch((e) => {
        if (!cancelled)
          setCfgError(e instanceof Error ? e.message : t("connectors.metaOAuth.loadConfigFailed"));
      });
    return () => {
      cancelled = true;
      if (pollRef.current !== null) window.clearInterval(pollRef.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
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
      setStartError(t("connectors.metaOAuth.timeoutMessage"));
    }
  }

  async function handleSaveConfig() {
    setSaveError("");
    if (!clientId.trim() || !clientSecret.trim()) {
      setSaveError(t("connectors.metaOAuth.enterBoth"));
      return;
    }
    setSaving(true);
    try {
      await saveOAuthConfig(connectorId, clientId, clientSecret);
      const c = await getOAuthConfig(connectorId);
      setConfigured(c.configured);
      setClientSecret("");
    } catch (e) {
      setSaveError(e instanceof Error ? e.message : t("connectors.metaOAuth.saveFailed"));
    } finally {
      setSaving(false);
    }
  }

  async function handleConnect() {
    setStartError("");
    setStarting(true);
    try {
      const url = await getOAuthUrl(connectorId);
      await openExternal(url);
      deadlineRef.current = Date.now() + POLL_TIMEOUT_MS;
      setWaiting(true);
      pollRef.current = window.setInterval(() => void pollForConnection(), POLL_MS);
    } catch (e) {
      setStartError(e instanceof Error ? e.message : t("connectors.metaOAuth.openFailed"));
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

  // Step 1: no Meta app configured yet.
  if (!configured) {
    return (
      <div className="space-y-2">
        <p className="text-xs text-[var(--muted)]">
          {t("connectors.metaOAuth.needClient")}{" "}
          <a
            href="https://developers.facebook.com/apps"
            target="_blank"
            rel="noopener noreferrer"
            className="inline-flex items-center gap-0.5 underline hover:text-[var(--text)]"
          >
            {t("connectors.metaOAuth.howToCreate")} <ExternalLink className="h-3 w-3" />
          </a>
        </p>
        <ol className="list-decimal space-y-0.5 pl-4 text-[11px] text-[var(--muted)]">
          <li>
            {t("connectors.metaOAuth.step1Lead")}{" "}
            <b>developers.facebook.com</b> → <b>My Apps</b> → <b>Create App</b>{" "}
            {t("connectors.metaOAuth.step1Type")}
          </li>
          <li>
            {t("connectors.metaOAuth.step2")}{" "}
            <code className="rounded bg-[var(--surface-2)] px-1 font-mono text-[10px]">
              http://localhost:18080/api/connectors/{connectorId}/oauth/callback
            </code>
          </li>
          <li>{t("connectors.metaOAuth.step3")}</li>
          <li>
            {t("connectors.metaOAuth.step4Lead")} <b>App ID</b>{" "}
            {t("connectors.metaOAuth.step4And")} <b>App Secret</b>{" "}
            {t("connectors.metaOAuth.step4Tail")}
          </li>
        </ol>
        <input
          value={clientId}
          onChange={(e) => setClientId(e.target.value)}
          placeholder="Meta App ID"
          autoComplete="off"
          spellCheck={false}
          className={inputCls}
          aria-label="Meta App ID"
        />
        <input
          value={clientSecret}
          onChange={(e) => setClientSecret(e.target.value)}
          placeholder="Meta App Secret"
          type="password"
          autoComplete="off"
          spellCheck={false}
          className={inputCls}
          aria-label="Meta App Secret"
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

  // Step 2: configured — one click opens the Facebook consent screen.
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
            <Facebook className="h-3.5 w-3.5" />
          )}
          {waiting ? t("connectors.waitingSignIn") : t("connectors.metaOAuth.signInWithFacebook")}
        </button>
      </div>
      <p className="text-[11px] text-[var(--muted)]">
        {t("connectors.metaOAuth.connectDescLead")} {connectorName}{" "}
        {t("connectors.metaOAuth.connectDescTail")}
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
