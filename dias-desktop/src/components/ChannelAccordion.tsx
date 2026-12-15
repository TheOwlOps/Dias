import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import {
  FlaskConical,
  Loader2,
  LogIn,
  Plug,
  Unplug,
  X,
} from "lucide-react";
import ChannelLogo, { hasChannelLogo } from "./ChannelLogo";
import ChannelConnectDialog from "./ChannelConnectDialog";
import MessengerOAuthConnect from "./MessengerOAuthConnect";
import ZaloPersonalConnect from "./ZaloPersonalConnect";
import WhatsAppPersonalConnect from "./WhatsAppPersonalConnect";
import FacebookPersonalConnect from "./FacebookPersonalConnect";
import LoginFlowRenderer from "./LoginFlowRenderer";
import { AllowedSendersEditor } from "./AllowedSendersEditor";
import { API_BASE, apiAuthHeaders, parseAllowedSenders } from "../lib/api";
import type { AllowedSender } from "../lib/types";
import {
  disconnectChannel,
  getChannels,
  getFacebookPersonalServer,
  listBots,
  listMcpServers,
  setChannelBinding,
  testChannel,
} from "../lib/api";
import { normalizeSearchText } from "../lib/commands";
import { getLoginFlows, type LoginChannelFlows } from "../lib/loginFlows";
import { checkBridgeRunning, getZaloPersonalStatus } from "../lib/zaloPersonal";
import { useLanguage } from "../lib/language";
import type { Bot, ChannelState, ChannelStatus } from "../lib/types";

// Channel brand logos come from ChannelLogo (official Simple Icons paths).
// Unknown channel ids fall back to an initial letter chip.

function capitalize(s: string): string {
  return s.length > 0 ? s[0].toUpperCase() + s.slice(1) : s;
}

/** Pretty display names for channels whose id isn't a clean single word. */
const CHANNEL_DISPLAY_NAMES: Record<string, string> = {
  "zalo-personal": "Zalo Personal",
  "whatsapp-personal": "WhatsApp Personal",
  "facebook-personal": "Facebook Personal",
};

function displayName(channel: ChannelStatus): string {
  return CHANNEL_DISPLAY_NAMES[channel.id] ?? capitalize(channel.name);
}

/**
 * Brand logo with letter-chip fallback for unknown channel ids.
 * Keyed on the channel ID — never the display name: the backend name
 * for personal channels is "Zalo Personal" (with a space), which
 * lowercases to a non-id and used to fall through to a letter tile
 * even though ChannelLogo has the real mark (Marketplace bug,
 * 2026-11-07). `name` is only the fallback tile's initial source.
 */
function ChannelIcon({ channelId, name }: { channelId: string; name: string }) {
  if (hasChannelLogo(channelId)) {
    return <ChannelLogo channelId={channelId} size={22} className="shrink-0" />;
  }
  return (
    <span
      className="flex h-[22px] w-[22px] shrink-0 items-center justify-center rounded bg-[var(--surface-2)] text-[10px] font-semibold text-[var(--muted)]"
      aria-hidden
    >
      {(name[0] ?? "?").toUpperCase()}
    </span>
  );
}

function stateLabel(state: ChannelState, t: (key: string) => string): string {
  switch (state) {
    case "connected": return t("channels.status.connected");
    case "disconnected":
    case "not-configured": return t("channels.status.disconnected");
    case "unsupported": return t("channels.status.unsupported");
    case "risk-ack-required": return t("channels.status.riskAckRequired");
    case "unknown": return t("channels.status.unknown");
  }
}

const btnCls =
  "inline-flex flex-1 items-center justify-center gap-1 whitespace-nowrap rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs font-medium text-[var(--text)] hover:bg-[color-mix(in_srgb,var(--surface-2)_70%,var(--text))] disabled:opacity-50";

const primaryBtnCls =
  "inline-flex h-[30px] items-center gap-1 rounded-full bg-[var(--accent)] px-3.5 text-[13px] font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-50";

const selectCls =
  "min-w-0 flex-1 rounded-md border border-[var(--border)] bg-[var(--surface-2)] px-2 py-1.5 text-xs text-[var(--text)] disabled:opacity-50";

/** Channel ids whose connect flow is a bespoke panel, not the token dialog. */
const BESPOKE_CHANNEL_IDS = new Set([
  "messenger",
  "zalo-personal",
  "whatsapp-personal",
  "facebook-personal",
]);

/**
 * Auto-reply binding controls for one connected channel: which bot
 * answers inbound messages + the runner opt-in toggle. Changes save
 * immediately through POST /api/channels/:id/binding.
 */
function ChannelBindingControls({
  channel,
  bots,
  busy,
  onBindingChange,
}: {
  channel: ChannelStatus;
  bots: Bot[];
  busy: boolean;
  onBindingChange(botId: string | null, autoReply: boolean): void;
}) {
  const { t } = useLanguage();
  const boundBotMissing =
    channel.bot_id !== null && !bots.some((b) => b.id === channel.bot_id);
  // IDEA 2: per-binding sender allowlist. Local state mirrors the
  // stored list; every edit saves immediately through the dedicated
  // owner route (the binding write itself is untouched by it).
  const [senders, setSenders] = useState<AllowedSender[]>(
    channel.allowed_senders ?? [],
  );
  useEffect(() => {
    setSenders(channel.allowed_senders ?? []);
  }, [channel.allowed_senders]);
  const saveSenders = async (next: AllowedSender[]) => {
    const r = await fetch(
      `${API_BASE}/api/channels/${encodeURIComponent(channel.id)}/binding/allowed-senders`,
      {
        method: "PUT",
        // Token-mandatory route (IDEA 2 review F1).
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify({ senders: next }),
      },
    );
    const d = await r.json().catch(() => ({}));
    if (!r.ok) {
      throw new Error(
        String(
          (d as { error?: string }).error ??
            t("botPanel.admission.saveFailed"),
        ),
      );
    }
    setSenders(parseAllowedSenders((d as { allowed_senders?: unknown }).allowed_senders));
  };
  return (
    <div className="space-y-1.5 border-t border-[var(--border)] pt-2.5">
      <label
        htmlFor={`binding-bot-${channel.id}`}
        className="text-xs font-medium text-[var(--text)]"
      >
        {t("channels.binding.label")}
      </label>
      <select
        id={`binding-bot-${channel.id}`}
        className={selectCls}
        value={channel.bot_id ?? ""}
        disabled={busy}
        onChange={(e) => {
          const next = e.target.value === "" ? null : e.target.value;
          // Unbinding forces auto-reply off (the runner needs a bot).
          onBindingChange(next, next ? channel.auto_reply : false);
        }}
      >
        <option value="">{t("channels.binding.none")}</option>
        {boundBotMissing && (
          <option value={channel.bot_id ?? ""}>{channel.bot_id}</option>
        )}
        {bots.map((b) => (
          <option key={b.id} value={b.id}>
            {b.name}
          </option>
        ))}
      </select>
      <label className="flex cursor-pointer items-center gap-2 text-xs text-[var(--text)]">
        <input
          type="checkbox"
          checked={channel.auto_reply}
          disabled={busy || channel.bot_id === null}
          onChange={(e) => onBindingChange(channel.bot_id, e.target.checked)}
        />
        {t("channels.binding.autoReply")}
      </label>
      {channel.bot_id === null && (
        <p className="text-xs text-[var(--muted)]">{t("channels.binding.needBot")}</p>
      )}
      <div className="pt-1.5">
        <p className="text-xs font-medium text-[var(--text)]">
          {t("channels.binding.allowedSenders")}
        </p>
        <AllowedSendersEditor
          entries={senders}
          channelOptions={[]}
          fixedChannel={channel.id}
          onSave={saveSenders}
        />
      </div>
    </div>
  );
}

/**
 * The content the old expanded accordion panel rendered for one
 * channel — now hosted by the Channel Panel Dialog. Nothing here
 * moved onto the card face: detail text, bespoke connect panels,
 * Test/Disconnect, the unified sign-in button, binding controls and
 * the error/note line all live behind the dialog, exactly as deep as
 * the old expanded panel (card button → dialog).
 */
function ChannelPanelBody({
  channel,
  busy,
  rowError,
  testNote,
  bots,
  onDisconnect,
  onTest,
  onConnect,
  onBindingChange,
  onMessengerConnected,
  onZaloPersonalConnected,
  onWhatsAppPersonalChanged,
  onFacebookPersonalChanged,
  hasUnifiedLogin,
  onUnifiedLogin,
}: {
  channel: ChannelStatus;
  busy: boolean;
  rowError: string | undefined;
  testNote: string | undefined;
  bots: Bot[];
  onDisconnect(): void;
  onTest(): void;
  onConnect(): void;
  onBindingChange(botId: string | null, autoReply: boolean): void;
  onMessengerConnected(): void;
  onZaloPersonalConnected(): void;
  onWhatsAppPersonalChanged(): void;
  onFacebookPersonalChanged(): void;
  hasUnifiedLogin: boolean;
  onUnifiedLogin(): void;
}) {
  const { t } = useLanguage();
  const connected = channel.state === "connected";
  const unsupported = channel.state === "unsupported";
  const isMessenger = channel.id === "messenger";
  const isZaloPersonal = channel.id === "zalo-personal";
  const isWhatsAppPersonal = channel.id === "whatsapp-personal";
  const isFacebookPersonal = channel.id === "facebook-personal";

  return (
    <div className="space-y-2.5">
      {channel.detail && (
        <p className="text-xs text-[var(--muted)]">{channel.detail}</p>
      )}
      {unsupported ? (
        <p className="text-xs text-[var(--muted)]">{t("channels.notSupportedInBuild")}</p>
      ) : isMessenger && !connected ? (
        /* Messenger: browser-based Facebook login instead of token paste. */
        <MessengerOAuthConnect
          onConnected={onMessengerConnected}
          onManualConnect={onConnect}
        />
      ) : isZaloPersonal ? (
        /* Zalo Personal: QR login via the bridge bundled with the app. */
        <ZaloPersonalConnect onConnected={onZaloPersonalConnected} />
      ) : isWhatsAppPersonal ? (
        /* WhatsApp Personal: risk acknowledgement gate, then the
           bridge status from the backend channel row. */
        <WhatsAppPersonalConnect
          channel={channel}
          onChanged={onWhatsAppPersonalChanged}
        />
      ) : isFacebookPersonal ? (
        /* Facebook Personal: MCP bridge registration + session state. */
        <FacebookPersonalConnect onChanged={onFacebookPersonalChanged} />
      ) : (
        <div className="flex gap-1.5 pt-0.5">
          {connected ? (
            <>
              <button type="button" onClick={onTest} disabled={busy} className={btnCls}>
                {busy ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <FlaskConical className="h-3.5 w-3.5" />}
                {t("channels.test")}
              </button>
              <button type="button" onClick={onDisconnect} disabled={busy} className={btnCls}>
                {busy ? <Loader2 className="h-3.5 w-3.5 animate-spin" /> : <Unplug className="h-3.5 w-3.5" />}
                {t("channels.disconnect")}
              </button>
            </>
          ) : (
            <button type="button" onClick={onConnect} className={btnCls}>
              <Plug className="h-3.5 w-3.5" />
              {t("channels.connect")}
            </button>
          )}
        </div>
      )}
      {hasUnifiedLogin && (
        /* P6 unified login — an ADDITIONAL path; the bespoke panels
           above stay exactly as they were. */
        <div className="flex gap-1.5 pt-0.5">
          <button type="button" onClick={onUnifiedLogin} className={btnCls}>
            <LogIn className="h-3.5 w-3.5" />
            {t("loginFlow.ui.openUnified")}
          </button>
        </div>
      )}
      {connected && !isZaloPersonal && !isFacebookPersonal && (
        <ChannelBindingControls
          channel={channel}
          bots={bots}
          busy={busy}
          onBindingChange={onBindingChange}
        />
      )}
      {(rowError || testNote) && (
        <p className="text-xs text-[var(--muted)]" role={rowError ? "alert" : undefined}>
          {rowError ?? testNote}
        </p>
      )}
    </div>
  );
}

/**
 * Channel Panel Dialog — hosts ChannelPanelBody for one channel.
 * Follows ChannelConnectDialog's structure (`.fixed.inset-0` backdrop,
 * click closes, inner stopPropagation) so the Marketplace
 * nested-overlay Escape machinery dismisses this dialog first and
 * the Marketplace survives.
 */
function ChannelPanelDialog({
  channel,
  onClose,
  children,
}: {
  channel: ChannelStatus;
  onClose(): void;
  children: ReactNode;
}) {
  const { t } = useLanguage();
  const name = displayName(channel);
  const connected = channel.state === "connected";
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
      aria-label={`${name} ${t("channels.rowSettingsLabel")}`}
    >
      <div
        className={`${closing ? "dialog-pop-out" : "dialog-pop-in"} max-h-[85vh] w-full max-w-md overflow-y-auto rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-5`}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="mb-4 flex items-center gap-2.5">
          <ChannelIcon channelId={channel.id} name={name} />
          <span className="min-w-0 flex-1">
            <span className="block truncate text-base font-semibold text-[var(--text)]" title={name}>
              {name}
            </span>
            <span className="flex items-center gap-1 text-xs text-[var(--muted)]">
              <span
                aria-hidden="true"
                className={`h-1.5 w-1.5 rounded-full ${connected ? "bg-emerald-500" : "bg-[var(--border)]"}`}
              />
              {stateLabel(channel.state, t)}
            </span>
          </span>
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
 * One channel as a simple card (catalog-card visual language):
 * icon + name, status line, optional 2-line detail, and exactly ONE
 * primary button. Unsupported channels have no button (status only).
 * Plain generic channels connect in 1 click (token dialog directly);
 * bespoke / unified-login channels and connected channels open the
 * Channel Panel Dialog, which hosts everything else.
 */
function ChannelCard({
  channel,
  rowError,
  testNote,
  hasUnifiedLogin,
  onConnect,
  onOpenPanel,
}: {
  channel: ChannelStatus;
  rowError: string | undefined;
  testNote: string | undefined;
  hasUnifiedLogin: boolean;
  onConnect(): void;
  onOpenPanel(): void;
}) {
  const { t } = useLanguage();
  const connected = channel.state === "connected";
  const unsupported = channel.state === "unsupported";
  const name = displayName(channel);
  const isBespoke = BESPOKE_CHANNEL_IDS.has(channel.id);
  // The single primary action for this card face.
  const primary: { label: string; onClick(): void } | null = unsupported
    ? null
    : connected
      ? { label: t("common.manage"), onClick: onOpenPanel }
      : isBespoke || hasUnifiedLogin
        ? { label: t("channels.connect"), onClick: onOpenPanel }
        : { label: t("channels.connect"), onClick: onConnect };

  return (
    <div
      data-testid={`channel-card-${channel.id}`}
      className="flex flex-col gap-2.5 rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-4 text-left"
    >
      <span className="flex items-center gap-2.5">
        <ChannelIcon channelId={channel.id} name={name} />
        <span className="min-w-0 flex-1 truncate text-sm font-semibold text-[var(--text)]" title={name}>
          {name}
        </span>
      </span>
      <span className="flex items-center gap-1.5 text-xs text-[var(--muted)]">
        <span
          aria-hidden="true"
          className={`h-1.5 w-1.5 rounded-full ${connected ? "bg-emerald-500" : "bg-[var(--border)]"}`}
        />
        {stateLabel(channel.state, t)}
      </span>
      {channel.detail && (
        <span className="line-clamp-2 block text-[13px] leading-snug text-[var(--muted)]">
          {channel.detail}
        </span>
      )}
      {primary && (
        <span className="mt-auto pt-1">
          <button type="button" onClick={primary.onClick} className={primaryBtnCls}>
            {!connected && <Plug className="h-4 w-4" />}
            {primary.label}
          </button>
        </span>
      )}
      {(rowError || testNote) && (
        <p className="text-xs text-[var(--muted)]" role={rowError ? "alert" : undefined}>
          {rowError ?? testNote}
        </p>
      )}
    </div>
  );
}

const REFRESH_MS = 30_000;

/**
 * Channels as simple cards (catalog-card language) for the Tools
 * section. Each card carries exactly one primary button; everything
 * else lives in the Channel Panel Dialog.
 */
export default function ChannelAccordion({
  query,
  connectedOnly = false,
}: {
  query: string;
  /** Connections dialog "Connected" view: show only connected rows.
   *  Header counts follow the visible set, exactly like search. */
  connectedOnly?: boolean;
}) {
  const { t } = useLanguage();
  const [channels, setChannels] = useState<ChannelStatus[] | null>(null);
  const [bots, setBots] = useState<Bot[]>([]);
  const [failed, setFailed] = useState(false);
  /** Channel id currently open in the Panel Dialog, if any. */
  const [panelId, setPanelId] = useState<string | null>(null);
  /** Channel currently in the Connect dialog. */
  const [connecting, setConnecting] = useState<ChannelStatus | null>(null);
  /** P6: unified login flows per channel id (GET /api/channels/login-flows). */
  const [loginFlows, setLoginFlows] = useState<LoginChannelFlows[]>([]);
  /** P6: channel currently in the unified login modal, if any. */
  const [unifiedLogin, setUnifiedLogin] = useState<ChannelStatus | null>(null);
  /** Channel ids with an in-flight disconnect or test. */
  const [busyIds, setBusyIds] = useState<Set<string>>(new Set());
  const [rowErrors, setRowErrors] = useState<Record<string, string>>({});
  const [testNotes, setTestNotes] = useState<Record<string, string>>({});
  /**
   * Zalo Personal runs as a separate bridge process bundled with the
   * app, not through the Rust backend — its connection state is probed
   * from the bridge's own /status endpoint on mount and on every
   * refresh, so a bridge that is already running reads as connected
   * without anyone opening the panel first.
   */
  const [zaloPersonalConnected, setZaloPersonalConnected] = useState(false);
  /**
   * Facebook Personal is likewise absent from the backend channel
   * list: it is an MCP server + a saved cookie session. Its row state
   * is probed from the MCP server list + the bridge info endpoint.
   */
  const [facebookPersonalConnected, setFacebookPersonalConnected] =
    useState(false);

  const probeZaloPersonal = useCallback(async () => {
    try {
      if (!(await checkBridgeRunning())) {
        setZaloPersonalConnected(false);
        return;
      }
      const s = await getZaloPersonalStatus();
      setZaloPersonalConnected(s.status === "connected");
    } catch {
      /* probe failed — keep the previous state */
    }
  }, []);

  const probeFacebookPersonal = useCallback(async () => {
    try {
      const [srv, servers] = await Promise.all([
        getFacebookPersonalServer(),
        listMcpServers(),
      ]);
      const entry = servers.find((s) => s.name === "facebook-personal");
      setFacebookPersonalConnected(
        !!entry && !entry.disabled && srv.session_present,
      );
    } catch {
      /* probe failed — keep the previous state */
    }
  }, []);

  const load = useCallback(async () => {
    try {
      const list = await getChannels();
      setChannels(list);
      setFailed(false);
    } catch {
      setFailed(true);
    }
    // Bots feed the binding picker; a failure just leaves the
    // previous list in place.
    try {
      setBots(await listBots());
    } catch {
      /* keep previous list */
    }
    // P6: unified login flows ride alongside the channel fetch; a
    // failure leaves the previous flows (rows simply show no button).
    try {
      setLoginFlows(await getLoginFlows());
    } catch {
      /* keep previous list */
    }
    // Synthetic rows probe their real state alongside the channel list.
    void probeZaloPersonal();
    void probeFacebookPersonal();
  }, [probeZaloPersonal, probeFacebookPersonal]);

  useEffect(() => {
    load();
    const id = setInterval(load, REFRESH_MS);
    return () => clearInterval(id);
  }, [load]);

  function markBusy(id: string, on: boolean) {
    setBusyIds((prev) => {
      const next = new Set(prev);
      if (on) next.add(id); else next.delete(id);
      return next;
    });
  }

  async function handleDisconnect(c: ChannelStatus) {
    markBusy(c.id, true);
    setRowErrors((prev) => ({ ...prev, [c.id]: "" }));
    try {
      await disconnectChannel(c.id);
      await load();
    } catch (e) {
      setRowErrors((prev) => ({
        ...prev,
        [c.id]: e instanceof Error ? e.message : t("channels.disconnectFailed"),
      }));
    } finally {
      markBusy(c.id, false);
    }
  }

  async function handleBindingChange(
    c: ChannelStatus,
    botId: string | null,
    autoReply: boolean,
  ) {
    markBusy(c.id, true);
    setRowErrors((prev) => ({ ...prev, [c.id]: "" }));
    try {
      await setChannelBinding(c.id, botId, autoReply);
      await load();
    } catch (e) {
      setRowErrors((prev) => ({
        ...prev,
        [c.id]: e instanceof Error ? e.message : t("channels.binding.saveFailed"),
      }));
    } finally {
      markBusy(c.id, false);
    }
  }

  async function handleTest(c: ChannelStatus) {
    markBusy(c.id, true);
    setTestNotes((prev) => ({ ...prev, [c.id]: "" }));
    setRowErrors((prev) => ({ ...prev, [c.id]: "" }));
    try {
      const res = await testChannel(c.id);
      setTestNotes((prev) => ({
        ...prev,
        [c.id]: res.ok ? (res.message ?? t("channels.testPassed")) : (res.message ?? t("channels.testFailed")),
      }));
    } catch (e) {
      setRowErrors((prev) => ({
        ...prev,
        [c.id]: e instanceof Error ? e.message : t("channels.testFailed"),
      }));
    } finally {
      markBusy(c.id, false);
    }
  }

  const visible = useMemo(() => {
    const q = normalizeSearchText(query);
    // Zalo Personal and Facebook Personal have synthetic FALLBACK
    // rows (their live state is probed from a separate bridge process
    // / an MCP server, not the registry). Since BBP P6 the backend
    // channel list ALSO returns real rows for both ids — the backend
    // row wins, and a synthetic row is appended only when the
    // backend omits its id (see `all` below).
    const zaloPersonal: ChannelStatus = {
      id: "zalo-personal",
      name: "zalo-personal",
      state: zaloPersonalConnected ? "connected" : "not-configured",
      detail: t("channels.zaloPersonalDetail"),
      connected: zaloPersonalConnected,
      // The bridge has no backend channel config — no runner binding.
      bot_id: null,
      auto_reply: false,
      risk_acknowledged: false,
      risk_acknowledged_at: null,
    };
    const facebookPersonal: ChannelStatus = {
      id: "facebook-personal",
      name: "facebook-personal",
      state: facebookPersonalConnected ? "connected" : "not-configured",
      detail: t("channels.facebookPersonalDetail"),
      connected: facebookPersonalConnected,
      // An MCP server entry, not a backend channel — no runner binding.
      bot_id: null,
      auto_reply: false,
      risk_acknowledged: false,
      risk_acknowledged_at: null,
    };
    // One row per channel id, by construction: backend rows first,
    // then any synthetic fallback whose id the backend did not
    // return. This dedupe is generic over the synthesized ids (today
    // zalo-personal + facebook-personal; whatsapp-personal is never
    // synthesized here — it only ever arrives as a backend row), so
    // a future backend row for a synthesized id cannot duplicate it
    // or collide React keys again.
    const backendRows = channels ?? [];
    const backendIds = new Set(backendRows.map((c) => c.id));
    const syntheticRows = [zaloPersonal, facebookPersonal].filter(
      (row) => !backendIds.has(row.id),
    );
    let all = [...backendRows, ...syntheticRows];
    if (connectedOnly) {
      all = all.filter((c) => c.state === "connected");
    }
    if (!q) return all;
    // Per-row match on the fields the row actually displays — its
    // pretty display name plus its id/raw name — normalized like
    // the rest of the app's search (lowercase, no diacritics).
    return all.filter(
      (c) =>
        normalizeSearchText(displayName(c)).includes(q) ||
        normalizeSearchText(c.id).includes(q) ||
        normalizeSearchText(c.name).includes(q),
    );
  }, [channels, query, connectedOnly, zaloPersonalConnected, facebookPersonalConnected]);

  if (channels === null) {
    if (failed) return null; // stay silent; tools list shows the error state
    return null;
  }
  if (visible === null || visible.length === 0) return null;

  const panelChannel = panelId ? (visible.find((c) => c.id === panelId) ?? null) : null;
  const panelPropsFor = (c: ChannelStatus) => ({
    channel: c,
    busy: busyIds.has(c.id),
    rowError: rowErrors[c.id] || undefined,
    testNote: testNotes[c.id] || undefined,
    bots,
    onDisconnect: () => void handleDisconnect(c),
    onTest: () => void handleTest(c),
    onConnect: () => setConnecting(c),
    onBindingChange: (botId: string | null, autoReply: boolean) =>
      void handleBindingChange(c, botId, autoReply),
    onMessengerConnected: () => void load(),
    onZaloPersonalConnected: () => setZaloPersonalConnected(true),
    onWhatsAppPersonalChanged: () => void load(),
    onFacebookPersonalChanged: () => void probeFacebookPersonal(),
    hasUnifiedLogin: loginFlows.some(
      (entry) => entry.id === c.id && entry.flows.length > 0,
    ),
    onUnifiedLogin: () => setUnifiedLogin(c),
  });

  return (
    <section className="mb-5">
      <h3 className="mb-2 text-xs font-semibold uppercase tracking-wider text-[var(--muted)]">
        {t("channels.header")} ({visible.filter((c) => c.state === "connected").length}/{visible.length} {t("channels.headerConnected")})
      </h3>
      <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
        {visible.map((c) => (
          <ChannelCard
            key={c.id}
            channel={c}
            rowError={rowErrors[c.id] || undefined}
            testNote={testNotes[c.id] || undefined}
            hasUnifiedLogin={loginFlows.some(
              (entry) => entry.id === c.id && entry.flows.length > 0,
            )}
            onConnect={() => setConnecting(c)}
            onOpenPanel={() => setPanelId(c.id)}
          />
        ))}
      </div>
      {/* Panel Dialog renders BEFORE the connect / unified dialogs in
          the tree so, at equal z-index, the later dialog scores as
          topmost for the Marketplace nested-overlay Escape handler
          (z-index, then DOM order) and is dismissed first. */}
      {panelChannel && (
        <ChannelPanelDialog channel={panelChannel} onClose={() => setPanelId(null)}>
          <ChannelPanelBody {...panelPropsFor(panelChannel)} />
        </ChannelPanelDialog>
      )}
      <ChannelConnectDialog
        channelId={connecting?.id ?? null}
        channelName={connecting ? capitalize(connecting.name) : ""}
        onClose={() => setConnecting(null)}
        onConnected={() => void load()}
      />
      {unifiedLogin &&
        (() => {
          const entry = loginFlows.find((e) => e.id === unifiedLogin.id);
          if (!entry) return null;
          return (
            <LoginFlowRenderer
              key={unifiedLogin.id}
              channelId={unifiedLogin.id}
              displayName={displayName(unifiedLogin)}
              flows={entry.flows}
              onClose={() => setUnifiedLogin(null)}
              onChanged={() => void load()}
            />
          );
        })()}
    </section>
  );
}
