import { type BrowserBotStatus, getBrowserStatus, apiAuthHeaders, API_BASE } from "../../lib/api";
import { type Bot } from "../../lib/types";
import { useLanguage } from "../../lib/language";
import { useState, useEffect } from "react";
import { type BrowserViewMode, BrowserViewPanel } from "../BrowserViewPanel";
import { tierLocaleKey, formatReadableUrl } from "../../lib/browserDisplay";
import { formatSmartTime } from "../../lib/formatTime";
import { Monitor, FolderOpen, Trash2 } from "lucide-react";

/** The four real states a bot's computer can be in, for the screen card. */
export type BotScreenStateKind = "live-page" | "live-nopage" | "cold" | "none";

/** Render-ready view of one bot's computer state, derived purely
 *  from its (merged) pool-status entry. Exported for tests. */
export interface BotScreenState {
  kind: BotScreenStateKind;
  /** Open page's title (live-page only; null → fall back to the URL). */
  title: string | null;
  url: string | null;
  /** Epoch ms of last activity (live `used_at_ms`, cold saved-session mtime). */
  lastActiveMs: number | null;
  /** Pending help-request reason, when the bot asked the user for help. */
  helpReason: string | null;
  /** True while a human holds control of this bot's browser. */
  controlHeld: boolean;
}

/**
 * Map a merged `BrowserBotStatus` entry (live entries from the
 * sidecar, cold entries synthesized by `parseBrowserStatus`) onto
 * the card's states: live with a page, live without one, cold with
 * a saved profile, or no entry at all (never browsed — nothing
 * saved). A missing entry is "none", NOT cold: cold requires the
 * sidecar to report a profile on disk.
 */
export function botScreenState(status: BrowserBotStatus | null): BotScreenState {
  if (status == null) {
    return {
      kind: "none",
      title: null,
      url: null,
      lastActiveMs: null,
      helpReason: null,
      controlHeld: false,
    };
  }
  const kind: BotScreenStateKind =
    status.tier === "cold" ? "cold" : status.has_page ? "live-page" : "live-nopage";
  return {
    kind,
    title:
      typeof status.title === "string" && status.title.trim() !== ""
        ? status.title
        : null,
    url: status.last_url ?? null,
    lastActiveMs: status.used_at_ms ?? status.last_active_ms ?? null,
    helpReason: status.help?.reason ?? null,
    controlHeld: status.control_held === true,
  };
}

/**
 * Screen card — the "<Bot>'s screen" panel. Collapsed
 * it is a thumbnail-style status area fed by the existing browser pool
 * status (current page + tier); expanding embeds the existing
 * BrowserViewPanel (its own SSE stream and control arbitration) —
 * no new streaming stack is built here.
 */
export function BotScreenCard({ bot }: { bot: Bot }) {
  const { t } = useLanguage();
  const [status, setStatus] = useState<BrowserBotStatus | null>(null);
  const [open, setOpen] = useState(false);
  const [mode, setMode] = useState<BrowserViewMode>("side");

  useEffect(() => {
    if (open) return; // the embedded panel polls status itself
    let live = true;
    const poll = async () => {
      try {
        const s = await getBrowserStatus();
        if (live) setStatus(s.bots.find((b) => b.bot_id === bot.id) ?? null);
      } catch {
        // Status is advisory; keep the last known entry.
      }
    };
    void poll();
    const timer = setInterval(() => void poll(), 15_000);
    return () => {
      live = false;
      clearInterval(timer);
    };
  }, [bot.id, open]);

  // Wave 6: the card speaks the same tier vocabulary as the
  // panel (shared mapping — cold can never read "Ready" here).
  const tierLabel = status == null ? "" : t(tierLocaleKey(status.tier));

  const screen = botScreenState(status);
  /** Wave 6: the card shows the same readable URL form as the
   *  panel header (host + decoded path); the raw URL stays in the
   *  title tooltip. */
  const readableUrl = formatReadableUrl(screen.url);
  const lastActive =
    screen.lastActiveMs != null ? formatSmartTime(screen.lastActiveMs) : "";

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Monitor size={14} aria-hidden="true" />
        {t("botPanel.screenOf", { name: bot.name })}
      </h3>
      {open ? (
        <div className="botpanel-screen-embed">
          <BrowserViewPanel
            botId={bot.id}
            botName={bot.name}
            mode={mode}
            onModeChange={setMode}
            onClose={() => {
              setOpen(false);
              setMode("side");
            }}
          />
        </div>
      ) : (
        <>
          <div className="botpanel-screen-thumb">
            <Monitor size={26} aria-hidden="true" />
            {screen.kind === "live-page" ? (
              <>
                <span className="botpanel-screen-url" title={screen.url ?? undefined}>
                  {screen.title ?? readableUrl ?? t("browserView.urlNone")}
                </span>
                {screen.title && screen.url && (
                  <span className="botpanel-screen-url" title={screen.url}>
                    {readableUrl}
                  </span>
                )}
              </>
            ) : screen.kind === "cold" ? (
              <>
                <span className="botpanel-screen-url" title={screen.url ?? undefined}>
                  {readableUrl ?? t("browserView.urlNone")}
                </span>
                <span className="botpanel-note">{t("browserView.savedProfile")}</span>
              </>
            ) : screen.kind === "none" ? (
              <>
                <span className="botpanel-screen-url">{t("browserView.urlNone")}</span>
                <span className="botpanel-note">{t("browserView.neverUsed")}</span>
              </>
            ) : (
              <span className="botpanel-screen-url">{t("browserView.urlNone")}</span>
            )}
            {status && <span className="botpanel-screen-tier">{tierLabel}</span>}
            {lastActive && (
              <span className="botpanel-note">
                {t("browserView.lastActive", { time: lastActive })}
              </span>
            )}
          </div>
          {screen.helpReason && (
            <p className="botpanel-error">
              {t("browserView.helpTitle")}: {screen.helpReason}
            </p>
          )}
          {screen.controlHeld && (
            <p className="botpanel-note">{t("browserView.controlHeldNote")}</p>
          )}
          <button
            type="button"
            className="botpanel-pill-btn"
            onClick={() => setOpen(true)}
          >
            <Monitor size={14} aria-hidden="true" />
            {t("botPanel.openScreen")}
          </button>
        </>
      )}
    </div>
  );
}

export function GrantedFolders({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [workspace, setWorkspace] = useState("");
  const [grants, setGrants] = useState<string[]>([]);
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    void apiAuthHeaders()
      .then((h) => fetch(`${API_BASE}/api/bots/${botId}/machine-grants`, { headers: { ...h } }))
      .then((r) => r.json())
      .then((d) => {
        if (!live) return;
        setWorkspace(String(d.workspace ?? ""));
        setGrants(Array.isArray(d.grants) ? d.grants.map(String) : []);
      })
      .catch(() => {});
    return () => {
      live = false;
    };
  }, [botId]);

  const save = async (next: string[]) => {
    setBusy(true);
    setErr(null);
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/machine-grants`, {
        method: "PUT",
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify({ paths: next }),
      });
      const d = await r.json().catch(() => ({}));
      if (!r.ok) throw new Error(String((d as { error?: string }).error ?? `HTTP ${r.status}`));
      setGrants(Array.isArray(d.grants) ? d.grants.map(String) : []);
      setPath("");
    } catch (e) {
      setErr(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <FolderOpen size={14} aria-hidden="true" />
        {t("bot.grants.title")}
      </h3>
      <p className="botpanel-note">{t("bot.grants.hint")}</p>
      {workspace && (
        <p className="botpanel-note">
          {t("bot.grants.workspace")}: <span className="botpanel-mono">{workspace}</span>
        </p>
      )}
      <div className="botpanel-card botpanel-card-padded">
      {grants.length === 0 ? (
        <p className="botpanel-note">{t("bot.grants.empty")}</p>
      ) : (
        <div className="botpanel-grants">
          {grants.map((g) => (
            <div key={g} className="botpanel-grant-row">
              <span className="botpanel-mono botpanel-grant-path">{g}</span>
              <button
                type="button"
                className="botpanel-grant-revoke"
                disabled={busy}
                onClick={() => void save(grants.filter((x) => x !== g))}
              >
                <Trash2 size={13} aria-hidden="true" />
                {t("bot.grants.revoke")}
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="botpanel-grant-form">
        <input
          className="botpanel-input"
          value={path}
          onChange={(e) => setPath(e.target.value)}
          placeholder={t("bot.grants.placeholder")}
          disabled={busy}
          aria-label={t("bot.grants.title")}
        />
        <button
          type="button"
          className="botpanel-save-btn"
          disabled={busy || !path.trim()}
          onClick={() => void save([...grants, path.trim()])}
        >
          {t("bot.grants.add")}
        </button>
      </div>
      </div>
      {err && (
        <p className="botpanel-error" role="alert">
          {err}
        </p>
      )}
    </div>
  );
}
