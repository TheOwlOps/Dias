/**
 * ConnectorCard — simple card for third-party service connectors.
 *
 * Card face (complexity ceiling): logo + service name + 1-line
 * description + status dot/text + optional note line + exactly ONE
 * primary button. Everything else (OAuth/email forms, disconnect,
 * the dev tools list) lives in the Connector Panel Dialog, hosted
 * exactly as deep as the old expanded panel was.
 *
 * Props are deliberately dumb: the parent fetches connector status and
 * handles connect/disconnect flows.
 */

import { useState, type ReactNode } from "react";
import { Loader2, Plug, Unplug, X } from "lucide-react";
import ConnectorLogo, { GENERIC_CONNECTOR_ICONS, hasConnectorLogo } from "./ConnectorLogo";
import GoogleOAuthConnect from "./GoogleOAuthConnect";
import MetaOAuthConnect from "./MetaOAuthConnect";
import EmailLoginForm from "./EmailLoginForm";
import { connectorLabel } from "./connectorLabels";
import { useLanguage } from "../lib/language";

/** Connector ids that use the one-click Google OAuth browser flow. */
export const GOOGLE_OAUTH_CONNECTOR_IDS = new Set([
  "gmail",
  "gdrive",
  "gcalendar",
  "health",
]);

export interface ConnectorCardData {
  id: string;
  /** Backend display name (fallback when no localized label). */
  name: string;
  /** Backend description (fallback). */
  description: string;
  connected: boolean;
}

interface ConnectorCardProps {
  connector: ConnectorCardData;
  /** Tools belonging to this connector (shown only in the panel dialog, dev view). */
  tools?: { name: string; description: string }[];
  /** Called when the user clicks a tool's Run button (dev view). */
  onRunTool?: (toolName: string, toolDescription: string) => void;
  /** Called when the user clicks Connect. */
  onConnect?: (id: string) => void;
  /** Called when the user clicks Disconnect. */
  onDisconnect?: (id: string) => void;
  /** Called after a one-click OAuth flow completes (parent refreshes status). */
  onOAuthConnected?: (id: string) => void;
  busy?: boolean;
  /** Optional error/note line under the row. */
  note?: string;
}

function FallbackIcon({ name }: { name: string }) {
  return (
    <span
      className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded bg-[var(--surface-2)] text-[10px] font-semibold text-[var(--muted)]"
      aria-hidden
    >
      {(name[0] ?? "?").toUpperCase()}
    </span>
  );
}

const primaryBtnCls =
  "inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50";

/**
 * Connector Panel Dialog — same nested-overlay structure as
 * ChannelConnectDialog (`.fixed.inset-0` backdrop, click closes,
 * inner stopPropagation) so the Marketplace Escape machinery
 * dismisses this dialog first.
 */
function ConnectorPanelDialog({
  title,
  onClose,
  children,
}: {
  title: string;
  onClose(): void;
  children: ReactNode;
}) {
  const { t } = useLanguage();
  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={onClose}
      role="dialog"
      aria-modal="true"
      aria-label={`${title} ${t("connectors.cardSettingsLabel")}`}
    >
      <div
        className="max-h-[85vh] w-full max-w-md overflow-y-auto rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-5"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="truncate text-base font-semibold text-[var(--text)]">{title}</h2>
          <button
            type="button"
            onClick={onClose}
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

export default function ConnectorCard({
  connector,
  tools,
  onRunTool,
  onConnect,
  onDisconnect,
  onOAuthConnected,
  busy = false,
  note,
}: ConnectorCardProps) {
  const [dialogOpen, setDialogOpen] = useState(false);
  const { t } = useLanguage();
  const { label, description } = connectorLabel(connector.id, t);
  // Prefer the localized label; fall back to backend name/description.
  const displayName = label !== connector.id ? label : connector.name;
  const displayDesc =
    description !== t("connectors.fallbackDescription") ? description : connector.description;
  const GenericIcon = GENERIC_CONNECTOR_ICONS[connector.id.toLowerCase()];
  const isGoogleOAuth = GOOGLE_OAUTH_CONNECTOR_IDS.has(connector.id);
  const isMetaOAuth = connector.id === "social";
  const isEmailPassword = connector.id === "email";
  const usesInlineForm = isEmailPassword || isGoogleOAuth || isMetaOAuth;

  // The single primary action for this card face.
  const handlePrimary = () => {
    if (connector.connected) {
      setDialogOpen(true);
    } else if (usesInlineForm) {
      setDialogOpen(true);
    } else {
      onConnect?.(connector.id);
    }
  };

  /** Exactly the old expanded panel's content, now in the dialog. */
  const panelBody = (
    <div className="space-y-2.5">
      {/* One-click Google OAuth for Gmail / Drive / Calendar / Fit. */}
      {/* Email password login form. */}
      {isEmailPassword && !connector.connected ? (
        <EmailLoginForm
          onConnected={() => onOAuthConnected?.(connector.id)}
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
              className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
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
              className="inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50"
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
          <ul className="mt-2 divide-y divide-[var(--border)] rounded border border-[var(--border)]">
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
                    className="rounded border border-[var(--border)] px-2 py-0.5 text-[11px] text-[var(--text)] hover:bg-[var(--surface-2)] disabled:opacity-50"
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
  );

  return (
    <div
      data-testid={`connector-card-${connector.id}`}
      className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
    >
      <span className="flex items-center gap-2.5">
        {hasConnectorLogo(connector.id) ? (
          <ConnectorLogo connectorId={connector.id} size={22} className="shrink-0" />
        ) : GenericIcon ? (
          // Genuinely generic service (email = IMAP sign-in, no brand):
          // a clean generic icon, never a letter tile. BrandLogo.test
          // pins every catalog id to a mark or this registry.
          <GenericIcon size={22} className="shrink-0 text-[var(--muted)]" aria-hidden />
        ) : (
          <FallbackIcon name={displayName} />
        )}
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-[var(--text)]" title={displayName}>
          {displayName}
        </span>
      </span>
      <span className="block truncate text-[13px] leading-snug text-[var(--muted)]">
        {displayDesc}
      </span>
      <span className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <span
          aria-hidden="true"
          className={`h-1.5 w-1.5 rounded-full ${
            connector.connected ? "bg-emerald-500" : "bg-[var(--border)]"
          }`}
        />
        {connector.connected ? t("connectors.connected") : t("connectors.disconnected")}
      </span>
      {note && (
        <p className="text-xs text-[var(--muted)]" role="alert">
          {note}
        </p>
      )}
      <span className="mt-auto pt-1">
        <button type="button" onClick={handlePrimary} disabled={busy} className={primaryBtnCls}>
          {busy ? (
            <Loader2 className="h-4 w-4 animate-spin" />
          ) : !connector.connected ? (
            <Plug className="h-4 w-4" />
          ) : null}
          {connector.connected ? t("common.manage") : t("connectors.connect")}
        </button>
      </span>
      {dialogOpen && (
        <ConnectorPanelDialog title={displayName} onClose={() => setDialogOpen(false)}>
          {panelBody}
        </ConnectorPanelDialog>
      )}
    </div>
  );
}
