import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { createBot } from "../lib/api";
import type { Bot, BotDraft } from "../lib/types";
import { useLanguage } from "../lib/language";
import { AvatarPicker } from "./AvatarPicker";

/**
 * CreateBotDialog — Grok-style "new bot" dialog.
 *
 * Name input + avatar picker (8 blob variants). The chosen variant is
 * stored as `bot.avatar_variant`; leaving it unpicked keeps the
 * hash-derived face.
 */
export function CreateBotDialog({
  onCreated,
  onCancel,
}: {
  onCreated(bot: Bot): void;
  onCancel(): void;
}) {
  const [name, setName] = useState("");
  const [avatarVariant, setAvatarVariant] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { t } = useLanguage();
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const submit = async () => {
    const trimmed = name.trim();
    if (!trimmed || saving) return;
    setSaving(true);
    setError(null);
    try {
      const draft: BotDraft = {
        name: trimmed,
        description: "",
        system_prompt: "",
        avatar_emoji: "🤖",
        avatar_variant: avatarVariant,
        allowed_tools: [],
        denied_tools: [],
        channel_bindings: [],
      };
      const bot = await createBot(draft);
      onCreated(bot);
    } catch (err) {
      setError(err instanceof Error ? err.message : t("sidebar.createFailed"));
      setSaving(false);
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={onCancel}
      role="presentation"
    >
      <div
        className="w-full max-w-sm rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-5 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label={t("sidebar.createBot")}
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-base font-semibold text-[var(--text)]">
            {t("sidebar.createBot")}
          </h2>
          <button
            type="button"
            onClick={onCancel}
            aria-label={t("common.close")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        <label
          className="mb-1 block text-[13px] font-medium text-[var(--muted)]"
          htmlFor="new-bot-name"
        >
          {t("bot.nameLabel")}
        </label>
        <input
          id="new-bot-name"
          ref={inputRef}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              void submit();
            } else if (e.key === "Escape") {
              e.preventDefault();
              onCancel();
            }
          }}
          placeholder={t("sidebar.botNamePlaceholder")}
          disabled={saving}
          className="mb-4 w-full rounded-xl border border-[var(--border)] bg-[var(--bg)] px-3 py-2 text-sm text-[var(--text)] outline-none focus:border-[var(--accent)]"
        />

        <p className="mb-2 text-[13px] font-medium text-[var(--muted)]">
          {t("avatarPicker.label")}
        </p>
        <AvatarPicker
          botId="new"
          value={avatarVariant}
          onChange={setAvatarVariant}
          size={46}
        />
        <p className="mt-1.5 text-xs text-[var(--muted)]">
          {t("avatarPicker.autoHint")}
        </p>

        {error && <p className="mt-3 text-[13px] text-red-400">{error}</p>}

        <div className="mt-5 flex justify-end gap-2">
          <button
            type="button"
            onClick={onCancel}
            disabled={saving}
            className="rounded-xl px-4 py-2 text-sm font-medium text-[var(--muted)] hover:bg-[var(--bg)] hover:text-[var(--text)] disabled:opacity-50"
          >
            {t("common.cancel")}
          </button>
          <button
            type="button"
            onClick={() => void submit()}
            disabled={!name.trim() || saving}
            className="rounded-xl bg-[var(--accent)] px-4 py-2 text-sm font-semibold text-[var(--bg)] disabled:opacity-50"
          >
            {saving ? t("common.creating") : t("sidebar.createBot")}
          </button>
        </div>
      </div>
    </div>
  );
}
