import { useEffect, useId, useRef, useState } from "react";
import { Check, Loader2, Share2, X } from "lucide-react";
import { publishBotTemplate } from "../lib/api";
import type { Bot, BotTemplate } from "../lib/types";
import { useLanguage } from "../lib/language";

/**
 * ShareTemplateDialog — "Share as Template" publish form for one bot.
 *
 * Calls POST /api/bot-templates/publish via `publishBotTemplate`. The
 * backend snapshot carries ONLY the bot's instructions, tools and skills —
 * secrets, memory facts, chat history and connected accounts are stripped
 * server-side. The dialog copy states that guarantee verbatim via
 * `marketplace.share.description`.
 */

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
        onClose();
      }
    };
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open, busy, onClose]);

  if (!open) return null;

  const handleClose = () => {
    if (busy) return;
    onClose();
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
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={handleClose}
      role="presentation"
    >
      <div
        className="w-full max-w-md rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-6 shadow-2xl"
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
            <div className="flex justify-end gap-2">
              <button
                type="button"
                onClick={onClose}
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
