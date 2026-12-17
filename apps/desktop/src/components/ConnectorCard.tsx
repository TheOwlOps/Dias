/**
 * ConnectorCard — one connector as a full-width ROW (Connections
 * Wave 1 replaced the 3-column card face with the dialog's row
 * layout; the component keeps its name and props so ToolManager and
 * its tests are untouched).
 *
 * Row face (complexity ceiling): brand mark + service name + 1-line
 * description + exactly ONE primary action:
 *  - not connected, form connector (Google/Meta OAuth, email): the
 *    "Connect" pill opens ConnectorConnectDialog hosting the form;
 *  - not connected, plain connector: the "Connect" pill fires
 *    `onConnect` directly — no dialog (the backend answers with a
 *    connect_url or instructions, shown as the row's note);
 *  - connected: status dot + "Connected" text and a Manage button
 *    opening ConnectorConnectDialog (Disconnect + dev tools list).
 *
 * Props are deliberately dumb: the parent fetches connector status
 * and handles connect/disconnect flows.
 */

import { useState } from "react";
import { Loader2, Plug, Settings2 } from "lucide-react";
import ConnectorLogo, { GENERIC_CONNECTOR_ICONS, hasConnectorLogo } from "./ConnectorLogo";
import {
  ConnectorConnectDialog,
  connectorUsesDialogForm,
} from "./ConnectorConnectDialog";
import { connectorLabel } from "./connectorLabels";
import { useLanguage } from "../lib/language";


export interface ConnectorCardData {
  id: string;
  /** Backend display name (fallback when no localized label). */
  name: string;
  /** Backend description (fallback). */
  description: string;
  connected: boolean;
  /** Backend auth kind ("oauth2" | "api_key" | …), when reported. */
  authKind?: string;
}

interface ConnectorCardProps {
  connector: ConnectorCardData;
  /** Tools belonging to this connector (shown only in the dialog, dev view). */
  tools?: { name: string; description: string }[];
  /** Called when the user clicks a tool's Run button (dev view). */
  onRunTool?: (toolName: string, toolDescription: string) => void;
  /** Called when the user clicks Connect (plain connectors / dialog). */
  onConnect?: (id: string) => void;
  /** Called when the user clicks Disconnect (in the dialog). */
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
      className="flex h-7 w-7 shrink-0 items-center justify-center rounded bg-[var(--surface-2)] text-[11px] font-semibold text-[var(--muted)]"
      aria-hidden
    >
      {(name[0] ?? "?").toUpperCase()}
    </span>
  );
}

const primaryBtnCls =
  "inline-flex h-[30px] flex-none items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50";

const manageBtnCls =
  "inline-flex h-[30px] flex-none items-center gap-1.5 rounded-full border border-[var(--border)] px-3 text-[13px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)] disabled:opacity-50";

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

  // The single primary action for this row face.
  const handlePrimary = () => {
    if (connector.connected) {
      setDialogOpen(true);
    } else if (connectorUsesDialogForm(connector.id)) {
      setDialogOpen(true);
    } else if (connector.authKind === "api_key") {
      // API-key connectors connect by pasting a key — the dialog
      // hosts that form (it used to fire onConnect, which could only
      // answer with instructions text and no way to enter the key).
      setDialogOpen(true);
    } else {
      onConnect?.(connector.id);
    }
  };

  return (
    <div data-testid={`connector-card-${connector.id}`} className="px-4 py-3">
      <div className="flex items-center gap-3">
        {hasConnectorLogo(connector.id) ? (
          <ConnectorLogo connectorId={connector.id} size={28} className="shrink-0" />
        ) : GenericIcon ? (
          // Genuinely generic service (email = IMAP sign-in, no brand):
          // a clean generic icon, never a letter tile. BrandLogo.test
          // pins every catalog id to a mark or this registry.
          <GenericIcon size={28} className="shrink-0 text-[var(--muted)]" aria-hidden />
        ) : (
          <FallbackIcon name={displayName} />
        )}
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm font-semibold text-[var(--text)]" title={displayName}>
            {displayName}
          </span>
          <span className="block truncate text-[13px] leading-snug text-[var(--muted)]">
            {displayDesc}
          </span>
        </span>
        {connector.connected ? (
          <>
            <span className="flex flex-none items-center gap-1.5 text-xs text-[var(--muted)]">
              <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-emerald-500" />
              {t("connectors.connected")}
            </span>
            <button type="button" onClick={handlePrimary} disabled={busy} className={manageBtnCls}>
              {busy ? (
                <Loader2 className="h-4 w-4 animate-spin" />
              ) : (
                <Settings2 className="h-4 w-4" aria-hidden="true" />
              )}
              {t("common.manage")}
            </button>
          </>
        ) : (
          <button type="button" onClick={handlePrimary} disabled={busy} className={primaryBtnCls}>
            {busy ? (
              <Loader2 className="h-4 w-4 animate-spin" />
            ) : (
              <Plug className="h-4 w-4" aria-hidden="true" />
            )}
            {t("connectors.connect")}
          </button>
        )}
      </div>
      {note && (
        <p className="mt-2 pl-[40px] text-xs text-[var(--muted)]" role="alert">
          {note}
        </p>
      )}
      {dialogOpen && (
        <ConnectorConnectDialog
          connector={connector}
          displayName={displayName}
          tools={tools}
          onRunTool={onRunTool}
          onConnect={onConnect}
          onDisconnect={onDisconnect}
          onOAuthConnected={onOAuthConnected}
          busy={busy}
          note={note}
          onClose={() => setDialogOpen(false)}
        />
      )}
    </div>
  );
}
