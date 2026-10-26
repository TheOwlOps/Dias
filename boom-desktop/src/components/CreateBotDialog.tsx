import { useEffect, useRef, useState } from "react";
import { Loader2, X } from "lucide-react";
import { createBot, listBotTemplates } from "../lib/api";
import type { Bot, BotDraft, BotTemplate } from "../lib/types";
import { useLanguage } from "../lib/language";
import {
  BotAvatar,
  isAvatarVariant,
} from "./BotAvatar";

/**
 * CreateBotDialog — Grok-style create flow: large centered avatar
 * preview, name / role / instructions fields, a "Suggestions"
 * grid of starter templates, and a full-width black pill submit.
 *
 * There is NO avatar picker (Son, 2026-10-26): a new bot's look
 * is assigned automatically — with no stored variant the renderer
 * derives a stable shape / face / colour from the bot id hash.
 * Picking a suggestion fills name / description / instructions
 * and carries the template's bundled look + tools + skills into
 * the draft, exactly like BotTemplatePicker creates them.
 */

export function CreateBotDialog({
  onCreated,
  onCancel,
}: {
  onCreated(bot: Bot): void;
  onCancel(): void;
}) {
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [instructions, setInstructions] = useState("");
  // Null = auto look (id hash). Only a picked template sets these,
  // from its own bundled identity.
  const [avatarVariant, setAvatarVariant] = useState<string | null>(null);
  const [avatarColor, setAvatarColor] = useState<string | null>(null);
  const [templates, setTemplates] = useState<BotTemplate[] | null>(null);
  const [selectedTemplateKey, setSelectedTemplateKey] = useState<string | null>(null);
  const [templateExtras, setTemplateExtras] = useState<{
    allowed_tools: string[];
    skill_names: string[];
  } | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Exit motion (Grok-smooth, Son 2026-10-26): closing plays a
  // 140ms fade-out, then the parent unmounts us.
  const [closing, setClosing] = useState(false);
  const closeTimer = useRef<number | null>(null);
  useEffect(
    () => () => {
      if (closeTimer.current !== null) window.clearTimeout(closeTimer.current);
    },
    [],
  );
  const requestClose = () => {
    if (saving || closing) return;
    setClosing(true);
    closeTimer.current = window.setTimeout(onCancel, 140);
  };
  const { t } = useLanguage();
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  // Suggestions data — the same template list BotTemplatePicker loads.
  // Optional enhancement: if it fails, the dialog stays fully usable.
  useEffect(() => {
    let cancelled = false;
    listBotTemplates()
      .then((list) => {
        if (!cancelled) setTemplates(list);
      })
      .catch(() => {
        if (!cancelled) setTemplates([]);
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const applyTemplate = (tpl: BotTemplate) => {
    setSelectedTemplateKey(tpl.key);
    setName(tpl.name);
    setDescription(tpl.description);
    setInstructions(tpl.system_prompt);
    setAvatarVariant(isAvatarVariant(tpl.avatar_variant) ? tpl.avatar_variant : null);
    setAvatarColor(/^#[0-9a-fA-F]{6}$/.test(tpl.avatar_color) ? tpl.avatar_color : null);
    setTemplateExtras({
      allowed_tools: tpl.allowed_tools,
      skill_names: tpl.skill_names,
    });
    inputRef.current?.focus();
  };

  const submit = async () => {
    const trimmed = name.trim();
    if (!trimmed || saving) return;
    setSaving(true);
    setError(null);
    try {
      const draft: BotDraft = {
        name: trimmed,
        description: description.trim(),
        system_prompt: instructions.trim(),
        avatar_emoji: "",
        avatar_variant: avatarVariant,
        avatar_color: avatarColor,
        allowed_tools: templateExtras?.allowed_tools ?? [],
        denied_tools: [],
        channel_bindings: [],
        ...(templateExtras ? { skill_names: templateExtras.skill_names } : {}),
      };
      const bot = await createBot(draft);
      onCreated(bot);
    } catch (err) {
      setError(err instanceof Error ? err.message : t("sidebar.createFailed"));
      setSaving(false);
    }
  };

  const fieldClass =
    "w-full rounded-xl border border-[var(--border)] bg-[var(--surface-2)] px-3.5 text-[var(--text)] outline-none placeholder:text-[var(--muted)] focus:border-[var(--accent)] disabled:opacity-50";

  return (
    <div
      className={`fixed inset-0 z-50 flex items-center justify-center bg-black/60 p-4 ${closing ? "fade-out" : "fade-in"}`}
      onClick={requestClose}
      role="presentation"
    >
      <div
        className={`max-h-[90vh] w-full max-w-[520px] overflow-y-auto rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] p-7 shadow-[var(--shadow-float)] ${closing ? "dialog-pop-out" : "dialog-pop-in"}`}
        onClick={(e) => e.stopPropagation()}
        onKeyDown={(e) => {
          if (e.key === "Escape") requestClose();
        }}
        role="dialog"
        aria-modal="true"
        aria-label={t("sidebar.createBot")}
      >
        <div className="mb-5 flex items-center justify-between">
          <h2 className="text-base font-semibold text-[var(--text)]">
            {t("sidebar.createBot")}
          </h2>
          <button
            type="button"
            onClick={requestClose}
            aria-label={t("common.close")}
            className="flex h-7 w-7 items-center justify-center rounded-lg text-[var(--muted)] hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Avatar preview — the auto-assigned look, seeded from
            the name being typed (the same id-hash mechanism a
            saved bot's look derives from), or the picked
            template's bundled look. Alive: at hero size the
            engine breathes, blinks, follows the pointer and
            performs idle antics. Not editable. */}
        <div className="mb-4 flex justify-center">
          <BotAvatar
            botId={name.trim() ? `new-${name.trim().toLowerCase()}` : "new-preview"}
            avatarVariant={avatarVariant}
            name={name || "?"}
            size={76}
            status="online"
            color={avatarColor ?? undefined}
          />
        </div>

        {/* Name / role / instructions */}
        <input
          ref={inputRef}
          value={name}
          onChange={(e) => setName(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              void submit();
            }
          }}
          placeholder={t("sidebar.botNamePlaceholder")}
          disabled={saving}
          className={`${fieldClass} mb-3 py-3 text-[15px]`}
        />
        <input
          value={description}
          onChange={(e) => setDescription(e.target.value)}
          placeholder={t("bot.descriptionPlaceholder")}
          disabled={saving}
          className={`${fieldClass} mb-3 py-2.5 text-sm`}
        />
        <textarea
          value={instructions}
          onChange={(e) => setInstructions(e.target.value)}
          placeholder={t("bot.systemPromptPlaceholder")}
          disabled={saving}
          rows={3}
          className={`${fieldClass} mb-6 resize-none py-2.5 text-sm`}
        />

        {/* Suggestions — starter template cards */}
        {(templates === null || templates.length > 0) && (
          <div className="mb-6">
            <div className="mb-2 flex items-center gap-2">
              <h3 className="text-[13px] font-semibold text-[var(--text)]">
                {t("templates.title")}
              </h3>
              {templates === null && (
                <Loader2 className="h-3.5 w-3.5 animate-spin text-[var(--muted)]" />
              )}
            </div>
            {templates && (
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                {templates.map((tpl) => {
                  const selected = selectedTemplateKey === tpl.key;
                  return (
                    <button
                      key={tpl.key}
                      type="button"
                      onClick={() => applyTemplate(tpl)}
                      aria-pressed={selected}
                      className={`flex items-center gap-2.5 rounded-[var(--radius-card)] border border-[var(--border)] p-3 text-left transition-colors hover:bg-[var(--surface-2)] ${
                        selected
                          ? "bg-[var(--surface-2)] ring-2 ring-[var(--accent)]"
                          : ""
                      }`}
                    >
                      <BotAvatar
                        botId={`suggest-${tpl.key}`}
                        avatarVariant={tpl.avatar_variant}
                        color={tpl.avatar_color}
                        name={tpl.name}
                        size={32}
                        status="idle"
                        animated={false}
                      />
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-[13px] font-semibold text-[var(--text)]">
                          {tpl.name}
                        </span>
                        <span className="block truncate text-xs text-[var(--muted)]">
                          {tpl.description}
                        </span>
                      </span>
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        )}

        {error && <p className="mb-3 text-center text-[13px] text-red-400">{error}</p>}

        <button
          type="button"
          onClick={() => void submit()}
          disabled={!name.trim() || saving}
          className="h-11 w-full rounded-full bg-[var(--accent)] text-sm font-semibold text-[var(--accent-fg)] transition-opacity disabled:opacity-40"
        >
          {saving ? t("common.creating") : t("createBot.getStarted")}
        </button>
        <button
          type="button"
          onClick={requestClose}
          disabled={saving}
          className="mt-2 w-full py-1.5 text-sm font-medium text-[var(--muted)] hover:text-[var(--text)] disabled:opacity-50"
        >
          {t("common.cancel")}
        </button>
      </div>
    </div>
  );
}
