import { useEffect, useId, useRef, useState } from "react";
import { Check, Copy, Download, ExternalLink, Loader2, Share2, X } from "lucide-react";
import { exportBotPackage, publishBotTemplate } from "../lib/api";
import type { Bot, BotPackageExport, BotTemplate } from "../lib/types";
import { useLanguage } from "../lib/language";

/**
 * ShareTemplateDialog — "Share as Template" publish form for one bot.
 *
 * Calls POST /api/bot-templates/publish via `publishBotTemplate`. The
 * backend snapshot carries ONLY the bot's instructions, tools and skills —
 * secrets, memory facts, chat history and connected accounts are stripped
 * server-side. The dialog copy states that guarantee verbatim via
 * `marketplace.share.description`.
 *
 * After the local publish succeeds, the dialog offers the community
 * step (Marketplace Đường A, DESIGN §6): a plain up-front note that
 * public publishing needs a GitHub account (shown BEFORE the form),
 * then POST /api/bot-templates/export-package prepares the package —
 * the server assembles it from the template + its source bot, scans
 * it with the seller-side shield, and returns the package text, the
 * pinned bots.json entry, and the stripped-items report. The two
 * doors below (guided / manual) are the user's own hands from
 * there; the app never pushes to GitHub itself (§3).
 */

/** Open a URL in the system browser (Tauri) or a new tab (web dev). */
async function openExternal(url: string): Promise<void> {
  try {
    const { openUrl } = await import("@tauri-apps/plugin-opener");
    await openUrl(url);
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

const CATALOG_REPO = "https://github.com/TheOwlOps/BoomMarketplace";

const CATEGORY_SUGGESTIONS = [
  "Engineering",
  "Research",
  "Writing",
  "Communication",
  "Operations",
  "Media",
  "Personal",
  "Productivity",
] as const;

export interface ShareTemplateDialogProps {
  bot: Bot;
  open: boolean;
  onClose: () => void;
  onPublished?: (template: BotTemplate) => void;
}

export default function ShareTemplateDialog({
  bot,
  open,
  onClose,
  onPublished,
}: ShareTemplateDialogProps) {
  const { t } = useLanguage();
  const [name, setName] = useState(bot.name);
  const [category, setCategory] = useState("");
  const [nameError, setNameError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [succeeded, setSucceeded] = useState(false);
  // Community step state (Đường A §6): the published local
  // template's key, the publish form fields, and the prepared
  // export once the server has assembled + scanned the package.
  const [publishedKey, setPublishedKey] = useState<string | null>(null);
  const [ghHandle, setGhHandle] = useState("");
  const [ghAuthorName, setGhAuthorName] = useState("");
  const [ghSlug, setGhSlug] = useState("");
  const [ghVersion, setGhVersion] = useState("");
  const [ghLicense, setGhLicense] = useState("MIT");
  const [preparing, setPreparing] = useState(false);
  const [prepareError, setPrepareError] = useState<string | null>(null);
  const [exportResult, setExportResult] = useState<BotPackageExport | null>(null);
  const [copied, setCopied] = useState<"package" | "entry" | null>(null);
  // Exit motion (house pattern, cf. CreateBotDialog): closing plays
  // the fade/pop-out pair, then the parent unmounts us. The Escape
  // listener is registered before handleClose is defined, so it
  // reaches the close path through this ref (latest closure wins).
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  const requestCloseRef = useRef<() => void>(() => {});
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  const nameInputRef = useRef<HTMLInputElement>(null);
  const datalistId = useId();
  const nameInputId = useId();
  const categoryInputId = useId();

  // Reset the form every time the dialog opens for a (possibly different) bot.
  useEffect(() => {
    if (!open) return;
    setName(bot.name);
    setCategory("");
    setNameError(null);
    setError(null);
    setBusy(false);
    setSucceeded(false);
    setPublishedKey(null);
    setGhHandle("");
    setGhAuthorName("");
    setGhSlug("");
    setGhVersion("");
    setGhLicense("MIT");
    setPreparing(false);
    setPrepareError(null);
    setExportResult(null);
    setCopied(null);
    setClosing(false);
  }, [open, bot.id, bot.name]);

  // Focus the name field when the dialog opens.
  useEffect(() => {
    if (!open) return;
    nameInputRef.current?.focus();
    nameInputRef.current?.select();
  }, [open, bot.id]);

  // Close on Escape (ignored while a publish is in flight).
  useEffect(() => {
    if (!open) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape" && !busy) {
        e.preventDefault();
        requestCloseRef.current();
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, busy, onClose]);

  if (!open) return null;

  const handleClose = () => {
    if (busy || closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(onClose, 140);
  };
  requestCloseRef.current = handleClose;

  /** Surface the server's message when present (same convention
   *  as the local publish submit). */
  const serverErrorText = (e: unknown, fallback: string): string => {
    const detail =
      e !== null && typeof e === "object" && "detail" in e
        ? (e as { detail?: unknown }).detail
        : undefined;
    if (typeof detail === "string" && detail.trim() !== "") return detail;
    if (e instanceof Error && e.message.trim() !== "") return e.message;
    return fallback;
  };

  const prepare = async () => {
    if (preparing || !publishedKey) return;
    if (!ghHandle.trim()) {
      setPrepareError(t("marketplace.share.handleLabel"));
      return;
    }
    setPrepareError(null);
    setPreparing(true);
    try {
      const result = await exportBotPackage(publishedKey, {
        handle: ghHandle.trim(),
        authorName: ghAuthorName.trim() || undefined,
        slug: ghSlug.trim() || undefined,
        version: ghVersion.trim() || undefined,
        license: ghLicense.trim() || undefined,
      });
      setExportResult(result);
    } catch (e) {
      setPrepareError(serverErrorText(e, t("marketplace.share.prepareFailed")));
    } finally {
      setPreparing(false);
    }
  };

  const copyText = async (which: "package" | "entry", text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(which);
    } catch {
      /* clipboard unavailable — the text stays visible to copy by hand */
    }
  };

  const downloadPackage = () => {
    if (!exportResult) return;
    const blob = new Blob([exportResult.package_text], { type: "application/json" });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = exportResult.package_path.split("/").pop() ?? "package.json";
    a.click();
    URL.revokeObjectURL(url);
  };

  const submit = async () => {
    if (busy || succeeded) return;
    const trimmedName = name.trim();
    if (!trimmedName) {
      setNameError(t("marketplace.share.nameRequired"));
      return;
    }
    setNameError(null);
    setError(null);
    setBusy(true);
    try {
      const template = await publishBotTemplate(
        bot.id,
        trimmedName,
        category.trim(),
      );
      setSucceeded(true);
      setPublishedKey(template.key);
      onPublished?.(template);
    } catch (e) {
      // Surface the server's message when present: BackendUnreachableError
      // keeps it on `detail`, other errors carry it on `message`.
      const detail =
        e !== null && typeof e === "object" && "detail" in e
          ? (e as { detail?: unknown }).detail
          : undefined;
      if (typeof detail === "string" && detail.trim() !== "") {
        setError(detail);
      } else if (e instanceof Error && e.message.trim() !== "") {
        setError(e.message);
      } else {
        setError(t("marketplace.share.failed"));
      }
    } finally {
      setBusy(false);
    }
  };

  const inputCls =
    "w-full rounded-xl border border-[var(--border)] bg-[var(--bg)] px-3 py-2.5 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)] focus:border-[var(--muted)] disabled:opacity-50";
  const labelCls =
    "mb-1.5 block text-[13px] font-medium text-[var(--text)]";

  return (
    <div
      className={`${closing ? "fade-out" : "fade-in"} fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4`}
      onClick={handleClose}
      role="presentation"
    >
      <div
        className={`${closing ? "dialog-pop-out" : "dialog-pop-in"} max-h-full w-full max-w-md overflow-y-auto rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-6 shadow-2xl`}
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label={t("marketplace.share.title")}
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="flex items-center gap-2 text-[15px] font-semibold text-[var(--text)]">
            <Share2 className="h-4 w-4 text-[var(--muted)]" aria-hidden="true" />
            {t("marketplace.share.title")}
          </h2>
          <button
            type="button"
            onClick={handleClose}
            disabled={busy}
            aria-label={t("common.close")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)] disabled:opacity-50"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <p className="mb-5 text-[13px] leading-relaxed text-[var(--muted)]">
          {t("marketplace.share.description")}
        </p>

        {succeeded ? (
          <>
            <p
              role="status"
              className="mb-5 flex items-center gap-2 rounded-xl border border-[var(--border)] bg-[var(--bg)] px-3 py-2.5 text-sm text-[var(--text)]"
            >
              <Check className="h-4 w-4 shrink-0" aria-hidden="true" />
              {t("marketplace.share.success")}
            </p>

            {/* Community step (§6): after the local template
                exists, offer the public catalog. The GitHub
                explanation comes BEFORE the form (§6 step 5). */}
            {publishedKey && (
              <div className="mb-5 border-t border-[var(--border)] pt-4">
                <h3 className="mb-2 text-sm font-semibold text-[var(--text)]">
                  {t("marketplace.share.communityTitle")}
                </h3>
                <p className="mb-4 text-[13px] leading-relaxed text-[var(--muted)]">
                  {t("marketplace.share.githubNote")}
                </p>

                {!exportResult ? (
                  <div>
                    <div className="mb-3">
                      <label className={labelCls} htmlFor="share-gh-handle">
                        {t("marketplace.share.handleLabel")}
                      </label>
                      <input
                        id="share-gh-handle"
                        value={ghHandle}
                        onChange={(e) => setGhHandle(e.target.value)}
                        disabled={preparing}
                        className={inputCls}
                      />
                    </div>
                    <div className="mb-3 grid grid-cols-2 gap-3">
                      <div>
                        <label className={labelCls} htmlFor="share-gh-author">
                          {t("marketplace.share.authorNameLabel")}
                        </label>
                        <input
                          id="share-gh-author"
                          value={ghAuthorName}
                          onChange={(e) => setGhAuthorName(e.target.value)}
                          disabled={preparing}
                          className={inputCls}
                        />
                      </div>
                      <div>
                        <label className={labelCls} htmlFor="share-gh-license">
                          {t("marketplace.share.licenseLabel")}
                        </label>
                        <input
                          id="share-gh-license"
                          value={ghLicense}
                          onChange={(e) => setGhLicense(e.target.value)}
                          disabled={preparing}
                          className={inputCls}
                        />
                      </div>
                      <div>
                        <label className={labelCls} htmlFor="share-gh-slug">
                          {t("marketplace.share.slugLabel")}
                        </label>
                        <input
                          id="share-gh-slug"
                          value={ghSlug}
                          onChange={(e) => setGhSlug(e.target.value)}
                          disabled={preparing}
                          className={inputCls}
                        />
                      </div>
                      <div>
                        <label className={labelCls} htmlFor="share-gh-version">
                          {t("marketplace.share.versionLabel")}
                        </label>
                        <input
                          id="share-gh-version"
                          value={ghVersion}
                          onChange={(e) => setGhVersion(e.target.value)}
                          placeholder="1.0.0"
                          disabled={preparing}
                          className={inputCls}
                        />
                      </div>
                    </div>
                    {prepareError && (
                      <p role="alert" className="mb-3 text-[13px] text-red-400">
                        {prepareError}
                      </p>
                    )}
                    <div className="flex justify-end">
                      <button
                        type="button"
                        onClick={() => void prepare()}
                        disabled={preparing}
                        className="flex items-center gap-2 rounded-xl bg-white px-5 py-2 text-sm font-semibold text-black disabled:opacity-50"
                      >
                        {preparing && (
                          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                        )}
                        {preparing
                          ? t("marketplace.share.preparing")
                          : t("marketplace.share.prepare")}
                      </button>
                    </div>
                  </div>
                ) : (
                  <div>
                    {/* The stripped-items report: what travels,
                        and what provably does not. */}
                    <ul className="mb-4 space-y-1.5 text-[13px] leading-relaxed text-[var(--text)]">
                      <li className="flex items-start gap-2">
                        <Check className="mt-0.5 h-4 w-4 shrink-0" aria-hidden="true" />
                        {t("marketplace.share.includedLine")
                          .replace("{skills}", String(exportResult.report.skills_included))
                          .replace("{routines}", String(exportResult.report.routines_included))}
                      </li>
                      {exportResult.report.memory_facts_stripped > 0 && (
                        <li>
                          {t("marketplace.share.strippedMemory").replace(
                            "{count}",
                            String(exportResult.report.memory_facts_stripped),
                          )}
                        </li>
                      )}
                      {exportResult.report.channel_bindings_stripped > 0 && (
                        <li>
                          {t("marketplace.share.strippedBindings").replace(
                            "{count}",
                            String(exportResult.report.channel_bindings_stripped),
                          )}
                        </li>
                      )}
                      {exportResult.report.provider_model_stripped && (
                        <li>{t("marketplace.share.strippedProvider")}</li>
                      )}
                      {exportResult.report.ssh_hosts_stripped > 0 && (
                        <li>
                          {t("marketplace.share.strippedSsh").replace(
                            "{count}",
                            String(exportResult.report.ssh_hosts_stripped),
                          )}
                        </li>
                      )}
                      {exportResult.report.webhook_routines_skipped.length > 0 && (
                        <li>
                          {t("marketplace.share.skippedWebhooks").replace(
                            "{names}",
                            exportResult.report.webhook_routines_skipped.join(", "),
                          )}
                        </li>
                      )}
                      {exportResult.report.email_routines_skipped.length > 0 && (
                        <li>
                          {t("marketplace.share.skippedEmails").replace(
                            "{names}",
                            exportResult.report.email_routines_skipped.join(", "),
                          )}
                        </li>
                      )}
                      {exportResult.report.web_change_routines_skipped.length > 0 && (
                        <li>
                          {t("marketplace.share.skippedWebChanges").replace(
                            "{names}",
                            exportResult.report.web_change_routines_skipped.join(", "),
                          )}
                        </li>
                      )}
                      {exportResult.report.routine_delivery_dropped > 0 && (
                        <li>
                          {t("marketplace.share.droppedDelivery").replace(
                            "{count}",
                            String(exportResult.report.routine_delivery_dropped),
                          )}
                        </li>
                      )}
                      {exportResult.report.source_bot_missing && (
                        <li>{t("marketplace.share.sourceBotMissing")}</li>
                      )}
                      {exportResult.warnings.map((w) => (
                        <li key={w}>{w}</li>
                      ))}
                    </ul>

                    <h4 className="mb-1.5 text-[13px] font-semibold text-[var(--text)]">
                      {t("marketplace.share.doorGuided")}
                    </h4>
                    <p className="mb-2 text-[13px] leading-relaxed text-[var(--muted)]">
                      {t("marketplace.share.guidedStep1")}
                    </p>
                    <div className="mb-3 flex flex-wrap gap-2">
                      <button
                        type="button"
                        onClick={() => void copyText("package", exportResult.package_text)}
                        className="flex items-center gap-1.5 rounded-xl border border-[var(--border)] px-3 py-1.5 text-[13px] font-medium text-[var(--text)] hover:bg-[var(--bg)]"
                      >
                        <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                        {copied === "package"
                          ? t("marketplace.share.copied")
                          : t("marketplace.share.copyPackage")}
                      </button>
                      <button
                        type="button"
                        onClick={() =>
                          void openExternal(
                            `${CATALOG_REPO}/new/main?filename=${encodeURIComponent(exportResult.package_path)}`,
                          )
                        }
                        className="flex items-center gap-1.5 rounded-xl border border-[var(--border)] px-3 py-1.5 text-[13px] font-medium text-[var(--text)] hover:bg-[var(--bg)]"
                      >
                        <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
                        {t("marketplace.share.openEditor")}
                      </button>
                    </div>
                    <p className="mb-2 text-[13px] leading-relaxed text-[var(--muted)]">
                      {t("marketplace.share.guidedStep2")}
                    </p>
                    <div className="mb-4 flex flex-wrap gap-2">
                      <button
                        type="button"
                        onClick={() => void copyText("entry", exportResult.bots_json_entry_text)}
                        className="flex items-center gap-1.5 rounded-xl border border-[var(--border)] px-3 py-1.5 text-[13px] font-medium text-[var(--text)] hover:bg-[var(--bg)]"
                      >
                        <Copy className="h-3.5 w-3.5" aria-hidden="true" />
                        {copied === "entry"
                          ? t("marketplace.share.copied")
                          : t("marketplace.share.copyEntry")}
                      </button>
                      <button
                        type="button"
                        onClick={() => void openExternal(`${CATALOG_REPO}/edit/main/bots.json`)}
                        className="flex items-center gap-1.5 rounded-xl border border-[var(--border)] px-3 py-1.5 text-[13px] font-medium text-[var(--text)] hover:bg-[var(--bg)]"
                      >
                        <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
                        {t("marketplace.share.openBotsJson")}
                      </button>
                      <button
                        type="button"
                        onClick={() => void openExternal(`${CATALOG_REPO}/pulls`)}
                        className="flex items-center gap-1.5 rounded-xl border border-[var(--border)] px-3 py-1.5 text-[13px] font-medium text-[var(--text)] hover:bg-[var(--bg)]"
                      >
                        <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
                        {t("marketplace.share.openPrs")}
                      </button>
                    </div>

                    <h4 className="mb-1.5 text-[13px] font-semibold text-[var(--text)]">
                      {t("marketplace.share.doorManual")}
                    </h4>
                    <p className="mb-2 text-[13px] leading-relaxed text-[var(--muted)]">
                      {t("marketplace.share.manualNote").replace(
                        "{path}",
                        exportResult.package_path,
                      )}
                    </p>
                    <button
                      type="button"
                      onClick={downloadPackage}
                      className="flex items-center gap-1.5 rounded-xl border border-[var(--border)] px-3 py-1.5 text-[13px] font-medium text-[var(--text)] hover:bg-[var(--bg)]"
                    >
                      <Download className="h-3.5 w-3.5" aria-hidden="true" />
                      {t("marketplace.share.downloadPackage")}
                    </button>
                  </div>
                )}
              </div>
            )}

            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={handleClose}
                className="rounded-xl bg-white px-5 py-2 text-sm font-semibold text-black"
              >
                {t("common.close")}
              </button>
            </div>
          </>
        ) : (
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void submit();
            }}
          >
            <div className="mb-4">
              <label className={labelCls} htmlFor={nameInputId}>
                {t("marketplace.share.nameLabel")}
              </label>
              <input
                id={nameInputId}
                ref={nameInputRef}
                value={name}
                onChange={(e) => {
                  setName(e.target.value);
                  if (nameError && e.target.value.trim() !== "") {
                    setNameError(null);
                  }
                }}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.preventDefault();
                    handleClose();
                  }
                }}
                disabled={busy}
                aria-invalid={nameError !== null}
                className={inputCls}
              />
              {nameError && (
                <p role="alert" className="mt-1.5 text-[13px] text-red-400">
                  {nameError}
                </p>
              )}
            </div>

            <div className="mb-5">
              <label className={labelCls} htmlFor={categoryInputId}>
                {t("marketplace.share.categoryLabel")}
              </label>
              <input
                id={categoryInputId}
                value={category}
                onChange={(e) => setCategory(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Escape") {
                    e.preventDefault();
                    handleClose();
                  }
                }}
                placeholder={t("marketplace.share.categoryLabel")}
                disabled={busy}
                list={datalistId}
                className={inputCls}
              />
              <datalist id={datalistId}>
                {CATEGORY_SUGGESTIONS.map((c) => (
                  <option key={c} value={c} />
                ))}
              </datalist>
            </div>

            {error && (
              <p role="alert" className="mb-3 text-[13px] text-red-400">
                {error}
              </p>
            )}

            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={handleClose}
                disabled={busy}
                className="rounded-xl px-4 py-2 text-sm font-medium text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)] disabled:opacity-50"
              >
                {t("marketplace.share.cancel")}
              </button>
              <button
                type="submit"
                disabled={busy}
                className="flex items-center gap-2 rounded-xl bg-white px-5 py-2 text-sm font-semibold text-black disabled:opacity-50"
              >
                {busy && (
                  <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
                )}
                {busy
                  ? t("marketplace.share.publishing")
                  : t("marketplace.share.publish")}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}
