import { useEffect, useRef, useState } from "react";
import { X } from "lucide-react";
import { createBot } from "../lib/api";
import type { Bot, BotDraft } from "../lib/types";
import { useLanguage } from "../lib/language";
import { BotAvatar, BOT_AVATAR_VARIANTS, type BotAvatarVariant } from "./BotAvatar";

/**
 * CreateBotDialog — redesigned like the reference:
 * large avatar preview on top, name input, variant grid, color picker.
 */

const AVATAR_COLORS = [
  "#ffffff", "#8b5a2b", "#ef4444", "#f97316", "#eab308", "#22c55e",
  "#14b8a6", "#3b82f6", "#a855f7", "#ec4899", "#6b7280",
];

export function CreateBotDialog({
  onCreated,
  onCancel,
}: {
  onCreated(bot: Bot): void;
  onCancel(): void;
}) {
  const [name, setName] = useState("");
  const [avatarVariant, setAvatarVariant] = useState<BotAvatarVariant | null>(null);
  const [avatarColor, setAvatarColor] = useState("#22c55e");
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

  const previewVariant = avatarVariant ?? BOT_AVATAR_VARIANTS[0];

  return (
    <div
      className="fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4"
      onClick={onCancel}
      role="presentation"
    >
      <div
        className="w-full max-w-[320px] rounded-2xl border border-[var(--border)] bg-[var(--surface)] p-6 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
        role="dialog"
        aria-modal="true"
        aria-label={t("sidebar.createBot")}
      >
        <div className="mb-4 flex items-center justify-between">
          <h2 className="text-[15px] font-semibold text-[var(--text)]">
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

        {/* Large avatar preview */}
        <div className="mb-4 flex justify-center">
          <div style={{ color: avatarColor }}>
            <BotAvatar
              botId="new-preview"
              avatarVariant={previewVariant}
              name={name || "?"}
              size={88}
              status="online"
            />
          </div>
        </div>

        {/* Name input */}
        <input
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
          className="mb-5 w-full rounded-xl border border-[var(--accent)] bg-[var(--bg)] px-3 py-2.5 text-center text-[15px] text-[var(--text)] outline-none"
        />

        {/* Variant grid */}
        <div className="mb-4 grid grid-cols-6 gap-2 justify-items-center">
          {BOT_AVATAR_VARIANTS.map((v) => (
            <button
              key={v}
              type="button"
              onClick={() => setAvatarVariant(v)}
              className={`rounded-xl p-1 transition-transform hover:scale-110 ${
                avatarVariant === v ? "ring-2 ring-[var(--accent)]" : ""
              }`}
              aria-label={v}
            >
              <div style={{ color: avatarColor }}>
                <BotAvatar botId={`new-${v}`} avatarVariant={v} name={v} size={36} status="online" />
              </div>
            </button>
          ))}
        </div>

        {/* Color picker */}
        <div className="mb-6 flex flex-wrap justify-center gap-2.5">
          {AVATAR_COLORS.map((c) => (
            <button
              key={c}
              type="button"
              onClick={() => setAvatarColor(c)}
              className={`h-6 w-6 rounded-full transition-transform hover:scale-110 ${
                avatarColor === c ? "ring-2 ring-white ring-offset-2 ring-offset-[var(--surface)]" : ""
              }`}
              style={{ backgroundColor: c }}
              aria-label={c}
            />
          ))}
        </div>

        {error && <p className="mb-3 text-center text-[13px] text-red-400">{error}</p>}

        <div className="flex justify-end gap-2">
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
            className="rounded-xl bg-white px-5 py-2 text-sm font-semibold text-black disabled:opacity-50"
          >
            {saving ? t("common.creating") : t("common.create")}
          </button>
        </div>
      </div>
    </div>
  );
}
