import { useEffect, useState } from "react";
import { AlertTriangle, ArrowUpCircle, Store } from "lucide-react";
import { useLanguage } from "../lib/language";
import {
  applyMarketplaceUpdate,
  getBotMarketplace,
  getMarketplaceUpdate,
} from "../lib/api";
import type {
  BotMarketplaceInfo,
  MarketplaceUpdatePreview,
  MarketplaceUpdateResult,
} from "../lib/types";

/**
 * The bot panel's marketplace card (DESIGN §9/§10, W5): shown
 * only for bots installed from the community catalog. Carries
 * the provenance line, the withdrawal notice when the listing
 * was withdrawn (its skills were switched off and its routines
 * paused; the bot itself is untouched), and the update flow —
 * a per-part review dialog in which parts the owner edited are
 * shown as kept, never overwritten.
 */
export default function BotMarketplaceCard({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [info, setInfo] = useState<BotMarketplaceInfo | null>(null);
  const [dialogOpen, setDialogOpen] = useState(false);

  useEffect(() => {
    let cancelled = false;
    getBotMarketplace(botId)
      .then((next) => {
        if (!cancelled) setInfo(next);
      })
      .catch(() => {
        if (!cancelled) setInfo({ installed: false });
      });
    return () => {
      cancelled = true;
    };
  }, [botId]);

  if (!info || !info.installed) return null;

  return (
    <div className="botpanel-section">
      <h3 className="botpanel-section-title">
        <Store size={14} aria-hidden="true" />
        {t("marketplace.panel.title")}
      </h3>
      <div className="botpanel-card botpanel-card-padded">
        <div className="community-install-note">
          {t("marketplace.panel.versionLine", {
            version: info.version ?? "",
            handle: info.author_handle ?? "",
          })}
        </div>
        {info.withdrawal && (
          <div className="community-install-warning" role="alert">
            <AlertTriangle size={14} aria-hidden="true" />
            <span>
              {t("marketplace.panel.withdrawalNotice", { reason: info.withdrawal.reason })}
              <br />
              {t("marketplace.panel.withdrawalEffect")}
            </span>
          </div>
        )}
        {info.update_available && (
          <div className="community-install-row">
            <ArrowUpCircle size={14} aria-hidden="true" />
            <span>
              {t("marketplace.panel.updateAvailable", { version: info.update_available })}
            </span>
            <button
              type="button"
              className="botpanel-routine-add"
              onClick={() => setDialogOpen(true)}
            >
              {t("marketplace.panel.viewUpdate")}
            </button>
          </div>
        )}
      </div>
      {dialogOpen && (
        <MarketplaceUpdateDialog
          botId={botId}
          onClose={() => setDialogOpen(false)}
          onApplied={() => {
            getBotMarketplace(botId).then(setInfo).catch(() => {});
          }}
        />
      )}
    </div>
  );
}

function MarketplaceUpdateDialog({
  botId,
  onClose,
  onApplied,
}: {
  botId: string;
  onClose: () => void;
  onApplied: () => void;
}) {
  const { t } = useLanguage();
  const [preview, setPreview] = useState<MarketplaceUpdatePreview | null>(null);
  const [result, setResult] = useState<MarketplaceUpdateResult | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    getMarketplaceUpdate(botId)
      .then((next) => {
        if (!cancelled) setPreview(next);
      })
      .catch((e) => {
        if (!cancelled) setError(e instanceof Error ? e.message : String(e));
      });
    return () => {
      cancelled = true;
    };
  }, [botId]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const statusLabel = (status: string): string => {
    switch (status) {
      case "apply":
        return t("marketplace.panel.partApply");
      case "kept_user_edit":
        return t("marketplace.panel.partKept");
      case "new":
        return t("marketplace.panel.partNew");
      case "removed":
        return t("marketplace.panel.partRemoved");
      default:
        return t("marketplace.panel.partUnchanged");
    }
  };

  const apply = async () => {
    setBusy(true);
    setError(null);
    try {
      const out = await applyMarketplaceUpdate(botId);
      setResult(out);
      onApplied();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div
      className="community-install-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("marketplace.panel.updateTitle")}
      onClick={onClose}
    >
      <div className="community-install-dialog" onClick={(e) => e.stopPropagation()}>
        <h3>
          {t("marketplace.panel.updateTitle")}
          {preview ? ` — ${preview.from_version} → ${preview.to_version}` : ""}
        </h3>
        {error && <p className="community-install-error">{error}</p>}
        {!preview && !error && <p>{t("marketplace.panel.loading")}</p>}
        {preview && !result && (
          <>
            <ul className="community-install-list">
              {preview.parts
                .filter((p) => p.status !== "unchanged")
                .map((p) => (
                  <li key={p.part}>
                    <code>{p.part}</code> — {statusLabel(p.status)}
                    {p.part === "denied_tools" ? ` (${t("marketplace.panel.deniedNote")})` : ""}
                  </li>
                ))}
            </ul>
            <div className="community-install-actions">
              <button type="button" className="botpanel-routine-add" onClick={onClose}>
                {t("marketplace.panel.cancel")}
              </button>
              <button
                type="button"
                className="botpanel-save"
                onClick={apply}
                disabled={busy}
              >
                {busy ? t("marketplace.panel.applying") : t("marketplace.panel.apply")}
              </button>
            </div>
          </>
        )}
        {result && (
          <>
            {result.applied.length > 0 && (
              <p>{t("marketplace.panel.appliedLine", { parts: result.applied.join(", ") })}</p>
            )}
            {result.skipped.length > 0 && (
              <p>
                {t("marketplace.panel.skippedLine", {
                  parts: result.skipped.map((s) => s.part).join(", "),
                })}
              </p>
            )}
            {result.flagged.length > 0 && (
              <p>
                {t("marketplace.panel.flaggedLine", { parts: result.flagged.join(", ") })}
              </p>
            )}
            <div className="community-install-actions">
              <button type="button" className="botpanel-save" onClick={onClose}>
                {t("marketplace.panel.done")}
              </button>
            </div>
          </>
        )}
      </div>
    </div>
  );
}
