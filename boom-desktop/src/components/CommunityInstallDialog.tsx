/**
 * CommunityInstallDialog — the install review for a community
 * listing (Marketplace Đường A, DESIGN §8.4). The dialog exists so
 * the Add button is never the moment of surprise: before anything
 * is created it lists, AS A CHECKLIST,
 *
 *   - what arrives switched OFF (bundled skills, routines — by
 *     name, from the verified package),
 *   - what arrives EMPTY (the `requires` connections — the user
 *     connects their own accounts; nothing of the author's travels),
 *   - what the bot refuses (`denied_tools`, named explicitly —
 *     rules that restrict the bot say so out loud),
 *   - the one-line withdrawal semantics (§10).
 *
 * Data: GET /api/bot-templates/package?key= (server-verified
 * SHA-256 pin + format validation); confirm =
 * POST /api/bot-templates/use-community {key} — the server
 * re-verifies everything; this dialog is presentation, not the
 * security boundary.
 */
import { useEffect, useRef, useState } from "react";
import { Check, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { getBotTemplatePackage, useCommunityBotTemplate } from "../lib/api";
import type { Bot, BotPackageDetail, BotTemplate } from "../lib/types";

interface Props {
  template: BotTemplate;
  onClose(): void;
  /** The install created a real bot — the parent refreshes the roster. */
  onInstalled(bot: Bot): void;
}

export function CommunityInstallDialog({ template, onClose, onInstalled }: Props) {
  const { t } = useLanguage();
  const [pkg, setPkg] = useState<BotPackageDetail | null>(null);
  const [loadFailed, setLoadFailed] = useState(false);
  const [installing, setInstalling] = useState(false);
  const [installFailed, setInstallFailed] = useState(false);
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

  useEffect(() => {
    let live = true;
    getBotTemplatePackage(template.key)
      .then((p) => {
        if (live) setPkg(p);
      })
      .catch(() => {
        if (live) setLoadFailed(true);
      });
    return () => {
      live = false;
    };
  }, [template.key]);

  const confirm = async () => {
    if (installing) return;
    setInstalling(true);
    setInstallFailed(false);
    try {
      const bot = await useCommunityBotTemplate(template.key);
      onInstalled(bot);
    } catch {
      setInstallFailed(true);
    } finally {
      setInstalling(false);
    }
  };

  const offItems: { name: string; detail: string }[] = [
    ...(pkg?.skills ?? []).map((s) => ({ name: s.name, detail: s.description })),
    ...(pkg?.routines ?? []).map((r) => ({ name: r.name, detail: "" })),
  ];

  return (
    <div
      className={`fixed inset-0 z-[60] flex items-center justify-center bg-black/60 p-4 ${closing ? "fade-out" : "fade-in"}`}
      role="dialog"
      aria-modal="true"
      aria-label={t("marketplace.review.title")}
      onClick={requestClose}
    >
      <div
        className={`flex max-h-full w-full max-w-[560px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-6 pt-5 pb-3">
          <h2 className="flex-1 truncate text-base font-semibold text-[var(--text)]">
            {t("marketplace.review.title")} — {template.name}
          </h2>
          <button
            type="button"
            onClick={requestClose}
            aria-label={t("marketplace.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-4">
          {loadFailed && (
            <p className="py-8 text-center text-sm text-[var(--muted)]">
              {t("marketplace.detail.packageUnavailable")}
            </p>
          )}
          {!loadFailed && pkg === null && (
            <p className="py-8 text-center text-sm text-[var(--muted)]">
              {t("marketplace.loading")}
            </p>
          )}
          {pkg !== null && (
            <>
              <h3 className="mt-2 text-[13px] font-semibold uppercase tracking-wide text-[var(--muted)]">
                {t("marketplace.review.arrivesOff")}
              </h3>
              {offItems.length === 0 ? (
                <p className="mt-1.5 text-sm text-[var(--muted)]">
                  {t("marketplace.review.nothingOff")}
                </p>
              ) : (
                <ul className="mt-1.5 space-y-1.5">
                  {offItems.map((item) => (
                    <li key={item.name} className="flex items-start gap-2 text-sm text-[var(--text)]">
                      <Check className="mt-0.5 h-4 w-4 flex-none text-[var(--muted)]" aria-hidden="true" />
                      <span className="min-w-0">
                        <span className="font-medium">{item.name}</span>
                        {item.detail && (
                          <span className="text-[var(--muted)]"> — {item.detail}</span>
                        )}
                      </span>
                    </li>
                  ))}
                </ul>
              )}

              {pkg.requires.length > 0 && (
                <>
                  <h3 className="mt-5 text-[13px] font-semibold uppercase tracking-wide text-[var(--muted)]">
                    {t("marketplace.review.arrivesUnconnected")}
                  </h3>
                  <div className="mt-1.5 flex flex-wrap gap-1.5">
                    {pkg.requires.map((r) => (
                      <span
                        key={r}
                        className="rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)]"
                      >
                        {r}
                      </span>
                    ))}
                  </div>
                  <p className="mt-1.5 text-[13px] text-[var(--muted)]">
                    {t("marketplace.review.unconnectedNote")}
                  </p>
                </>
              )}

              {pkg.denied_tools.length > 0 && (
                <>
                  <h3 className="mt-5 text-[13px] font-semibold uppercase tracking-wide text-[var(--muted)]">
                    {t("marketplace.review.refusedTools")}
                  </h3>
                  <div className="mt-1.5 flex flex-wrap gap-1.5">
                    {pkg.denied_tools.map((tool) => (
                      <span
                        key={tool}
                        className="rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--text)]"
                      >
                        {tool}
                      </span>
                    ))}
                  </div>
                </>
              )}

              <p className="mt-5 rounded-xl bg-[var(--surface-2)] px-3.5 py-2.5 text-[13px] leading-snug text-[var(--muted)]">
                {t("marketplace.review.withdrawalNote")}
              </p>
              {installFailed && (
                <p className="mt-3 text-sm text-[var(--danger,#e5484d)]">
                  {t("marketplace.review.failed")}
                </p>
              )}
            </>
          )}
        </div>

        <footer className="flex justify-end gap-2 px-6 pt-2 pb-5">
          <button
            type="button"
            onClick={requestClose}
            className="rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)]"
          >
            {t("marketplace.share.cancel")}
          </button>
          <button
            type="button"
            disabled={pkg === null || installing}
            onClick={() => void confirm()}
            className="rounded-full bg-[var(--accent)] px-4 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:opacity-60"
          >
            {installing ? t("marketplace.review.installing") : t("marketplace.review.confirm")}
          </button>
        </footer>
      </div>
    </div>
  );
}
