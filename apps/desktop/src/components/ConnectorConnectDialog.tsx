/**
 * ConnectorConnectDialog — the per-connector dialog extracted from
 * ConnectorCard (Connections Wave 1): it hosts the connect form for
 * the six form connectors (4× Google OAuth, Meta OAuth `social`,
 * email password) and the management face for an already-connected
 * connector (Disconnect + the dev "technical functions" list).
 *
 * The remaining no-form connectors (spotify, canva) never open
 * this dialog while disconnected — their row fires `onConnect`
 * directly. API-key connectors DO open it: the dialog hosts the
 * paste-a-key form (ApiKeyConnectForm) that posts to the token
 * route. Nothing about the flows inside changes:
 * same forms, same endpoints, same nested-overlay structure
 * (`.fixed.inset-0` backdrop, click closes, inner stopPropagation)
 * so the host dialog's Escape machinery dismisses this dialog first.
 */
import { useEffect, useRef, useState, type ReactNode } from "react";
import { Loader2, Plug, Unplug, X } from "lucide-react";
import GoogleOAuthConnect from "./GoogleOAuthConnect";
import MetaOAuthConnect from "./MetaOAuthConnect";
import EmailLoginForm from "./EmailLoginForm";
import type { ConnectorCardData } from "./ConnectorCard";
import { useLanguage } from "../lib/language";
import { saveConnectorToken } from "../lib/api";

/** Connector ids that use the one-click Google OAuth browser flow. */
export const GOOGLE_OAUTH_CONNECTOR_IDS = new Set([
  "gmail",
  "gdrive",
  "gcalendar",
  "health",
  "gsearchconsole",
  "ganalytics",
  "gads",
]);

/** True for the six connectors whose connect flow is a dialog form. */
export function connectorUsesDialogForm(id: string): boolean {
  return GOOGLE_OAUTH_CONNECTOR_IDS.has(id) || id === "social" || id === "email";
}

export interface ConnectorConnectDialogProps {
  connector: ConnectorCardData;
  /** Localized display name for the dialog title. */
  displayName: string;
  /** Tools belonging to this connector (dev view, inside <details>). */
  tools?: { name: string; description: string }[];
  onRunTool?: (toolName: string, toolDescription: string) => void;
  onConnect?: (id: string) => void;
  onDisconnect?: (id: string) => void;
  /** Called after a one-click OAuth / email flow completes. */
  onOAuthConnected?: (id: string) => void;
  busy?: boolean;
  note?: string;
  onClose(): void;
}

function DialogShell({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose(): void;
  children: ReactNode;
}) {
  const { t } = useLanguage();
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
  const requestClose = () => {
    if (closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(onClose, 140);
  };
  return (
    <div
      className={`${closing ? "fade-out" : "fade-in"} fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4`}
      onClick={requestClose}
      role="dialog"
      aria-modal="true"
      aria-label={`${title} ${t("connectors.cardSettingsLabel")}`}
    >
      <div
        className={`${closing ? "dialog-pop-out" : "dialog-pop-in"} max-h-[85vh] w-full max-w-md overflow-y-auto rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-5`}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="truncate text-base font-semibold text-[var(--text)]">{title}</h2>
          <button
            type="button"
            onClick={requestClose}
            className="rounded p-1 text-[var(--muted)] hover:text-[var(--text)]"
            aria-label={t("common.close")}
          >
            <X className="h-4 w-4" />
          </button>
        </div>
        {children}
      </div>
    </div>
  );
}

/**
 * Paste-a-key connect form for `api_key` connectors. The credential
 * goes to POST /api/connectors/{id}/token and is stored by the core
 * on this machine only; it is never rendered back. Two connectors
 * verify through their exchange step instead of raw storage:
 * Shopify (a `{store, access_token}` bundle) and Meta Ads (the raw
 * token, verified before it is saved).
 */
function ApiKeyConnectForm({
  connector,
  onConnected,
}: {
  connector: ConnectorCardData;
  onConnected?: (id: string) => void;
}) {
  const { t } = useLanguage();
  const [key, setKey] = useState("");
  const [store, setStore] = useState("");
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const needsStore = connector.id === "shopify";
  const canSave =
    key.trim().length > 0 && (!needsStore || store.trim().length > 0) && !saving;

  const save = async () => {
    if (!canSave) return;
    setSaving(true);
    setError(null);
    try {
      if (connector.id === "shopify") {
        await saveConnectorToken(connector.id, {
          code: JSON.stringify({ store: store.trim(), access_token: key.trim() }),
        });
      } else if (connector.id === "meta_ads") {
        await saveConnectorToken(connector.id, { code: key.trim() });
      } else {
        await saveConnectorToken(connector.id, { access_token: key.trim() });
      }
      setKey("");
      onConnected?.(connector.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const inputCls =
    "w-full rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--surface-2)] px-2.5 py-2 text-sm text-[var(--text)] outline-none focus:border-[var(--border-strong)]";

  return (
    <div className="space-y-2.5">
      <p className="text-xs leading-relaxed text-[var(--muted)]">
        {t("connectors.apiKeyHint")}
      </p>
      {needsStore && (
        <label className="block">
          <span className="mb-1 block text-xs font-medium text-[var(--text)]">
            {t("connectors.apiKeyStoreLabel")}
          </span>
          <input
            type="text"
            value={store}
            onChange={(e) => setStore(e.target.value)}
            className={inputCls}
            autoComplete="off"
            spellCheck={false}
          />
        </label>
      )}
      <label className="block">
        <span className="mb-1 block text-xs font-medium text-[var(--text)]">
          {t("connectors.apiKeyLabel")}
        </span>
        <input
          type="password"
          value={key}
          onChange={(e) => setKey(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              void save();
            }
          }}
          className={inputCls}
          autoComplete="off"
          spellCheck={false}
        />
      </label>
      {error && (
        <p className="text-xs text-[var(--danger,#f87171)]" role="alert">
          {error}
        </p>
      )}
      <button
        type="button"
        onClick={() => void save()}
        disabled={!canSave}
        className="inline-flex w-full items-center justify-center gap-1.5 rounded-[var(--radius-control)] bg-[var(--accent)] px-2 py-2 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50"
      >
        {saving && <Loader2 className="h-3.5 w-3.5 animate-spin" />}
        {t("connectors.save")}
      </button>
    </div>
  );
}

export function ConnectorConnectDialog({
  connector,
  displayName,
  tools,
  onRunTool,
  onConnect,
  onDisconnect,
  onOAuthConnected,
  busy = false,
  note,
  onClose,
}: ConnectorConnectDialogProps) {
  const { t } = useLanguage();
  const isGoogleOAuth = GOOGLE_OAUTH_CONNECTOR_IDS.has(connector.id);
  const isMetaOAuth = connector.id === "social";
  const isEmailPassword = connector.id === "email";
  const isApiKey = connector.authKind === "api_key";

  return (
    <DialogShell title={displayName} onClose={onClose}>
      <div className="space-y-2.5">
        {/* One-click Google OAuth for Gmail / Drive / Calendar / Fit. */}
        {/* Email password login form. */}
        {isEmailPassword && !connector.connected ? (
          <EmailLoginForm
            onConnected={() => onOAuthConnected?.(connector.id)}
          />
        ) : isApiKey && !connector.connected ? (
          <ApiKeyConnectForm
            connector={connector}
            onConnected={onOAuthConnected}
          />
        ) : isGoogleOAuth && !connector.connected ? (
          <GoogleOAuthConnect
            connectorId={connector.id}
            connectorName={displayName}
            onConnected={() => onOAuthConnected?.(connector.id)}
          />
        ) : isMetaOAuth && !connector.connected ? (
          <MetaOAuthConnect
            connectorId={connector.id}
            connectorName={displayName}
            onConnected={() => onOAuthConnected?.(connector.id)}
          />
        ) : (
          <div className="flex gap-1.5">
            {connector.connected ? (
              <button
                type="button"
                onClick={() => onDisconnect?.(connector.id)}
                disabled={busy}
                className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
              >
                {busy ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Unplug className="h-3.5 w-3.5" />
                )}
                {t("connectors.disconnect")}
              </button>
            ) : (
              <button
                type="button"
                onClick={() => onConnect?.(connector.id)}
                disabled={busy}
                className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-[var(--radius-control)] border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
              >
                {busy ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <Plug className="h-3.5 w-3.5" />
                )}
                {t("connectors.connect")}
              </button>
            )}
          </div>
        )}

        {/* Dev view: raw tool names, hidden from the main view. */}
        {tools && tools.length > 0 && (
          <details className="text-xs">
            <summary className="cursor-pointer text-[var(--muted)] hover:text-[var(--text)]">
              {t("connectors.technicalFunctions")} ({tools.length})
            </summary>
            <ul className="mt-2 divide-y divide-[var(--border)] rounded-lg border border-[var(--border)]">
              {tools.map((tool) => (
                <li key={tool.name} className="flex items-center gap-2 px-2 py-1.5">
                  <code className="font-mono text-[11px] text-[var(--text)]">
                    {tool.name}
                  </code>
                  <span className="flex-1 truncate text-[11px] text-[var(--muted)]">
                    {tool.description}
                  </span>
                  {onRunTool && (
                    <button
                      type="button"
                      onClick={() => onRunTool(tool.name, tool.description)}
                      disabled={!connector.connected}
                      className="rounded-lg border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
                    >
                      Run
                    </button>
                  )}
                </li>
              ))}
            </ul>
          </details>
        )}

        {note && (
          <p className="text-xs text-[var(--muted)]" role="alert">
            {note}
          </p>
        )}
      </div>
    </DialogShell>
  );
}
