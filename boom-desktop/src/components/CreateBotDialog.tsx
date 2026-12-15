import { useEffect, useRef, useState } from "react";
import { Dices, Loader2, X } from "lucide-react";
import { createBot, listBotTemplates } from "../lib/api";
import type { Bot, BotDraft, BotTemplate } from "../lib/types";
import { useLanguage } from "../lib/language";
import {
  BOT_CHARACTERS,
  BotAvatar,
  botCharacter,
  botColor,
  isAvatarVariant,
} from "./BotAvatar";

/**
 * CreateBotDialog — the create flow: large centered avatar
 * preview, name / role / instructions fields, a "Suggestions"
 * grid of starter templates, and a full-width black pill submit.
 *
 * The character picker offers the whole Rogue cast; untouched,
 * a new bot's character is assigned automatically from the name
 * seed. Preview seed = saved character:
 * the preview renders the character derived from the typed
 * name's seed, and on submit that character's id is pinned into
 * the draft as avatar_variant + avatar_color, which the server
 * stores verbatim — so the created bot wears the face the user
 * just saw, whatever id the server assigns. Picking a suggestion
 * fills name / description / instructions and carries the
 * template's bundled look + tools + skills into the draft.
 */

/** The seed the create preview derives its look from. */
export function createBotPreviewSeed(name: string): string {
  return name.trim() ? `new-${name.trim().toLowerCase()}` : "new-preview";
}

/**
 * The avatar fields for a create draft: exactly the Rogue
 * character the preview is showing for (name, variant, color).
 *  - a stored character id (a template carrying one) is kept;
 *  - any other variant (legacy template looks) keeps seeding the
 *    same character the preview derived from it;
 *  - no variant (manual creation) pins the seed-derived character.
 * The pinned variant is the character id itself, so the saved bot
 * wears the face the user just saw, whatever id the server
 * assigns. Colour: the explicit colour wins, else seed-derived.
 * Exported for tests.
 */
export function resolveCreateDraftLook(
  name: string,
  avatarVariant: string | null,
  avatarColor: string | null,
): { avatar_variant: string; avatar_color: string } {
  const seed = createBotPreviewSeed(name);
  const variant = botCharacter(seed, avatarVariant).id;
  const color =
    avatarColor && /^#[0-9a-fA-F]{6}$/.test(avatarColor) ? avatarColor : botColor(seed);
  return { avatar_variant: variant, avatar_color: color };
}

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
  // Exit motion: closing plays a 140ms fade-out, then the
  // parent unmounts us.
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

  // Suggestions data — the starter template list from the API.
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
      // Pin the previewed look into the draft (item 7): without
      // this the saved bot's look would be re-derived from its
      // server id and could differ from the preview.
      const look = resolveCreateDraftLook(trimmed, avatarVariant, avatarColor);
      const draft: BotDraft = {
        name: trimmed,
        description: description.trim(),
        system_prompt: instructions.trim(),
        avatar_emoji: "",
        avatar_variant: look.avatar_variant,
        avatar_color: look.avatar_color,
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

  /* The preview renders the DRAFT variant (what submit will pin),
   * not the raw selection state — that is what puts the pinned
   * accessory on screen before the bot exists. For templates the
   * draft is the bundled variant verbatim, so their preview is
   * unchanged. */
  const previewVariant = resolveCreateDraftLook(
    name,
    avatarVariant,
    avatarColor,
  ).avatar_variant;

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
            the name being typed, or the picked template's bundled
            look. On submit this exact look is pinned into the
            draft (resolveCreateDraftLook), so the saved bot wears
            this face. Alive: at hero size the character breathes,
            blinks and performs idle antics.
            Not editable. */}
        <div className="mb-3 flex justify-center">
          <BotAvatar
            botId={createBotPreviewSeed(name)}
            avatarVariant={previewVariant}
            name={name || "?"}
            size={76}
            status="online"
            color={avatarColor ?? undefined}
          />
        </div>

        {/* Character picker — the whole Rogue cast. Picking pins
            that character id as the variant; untouched, the
            name-seed draw above stands. */}
        <div className="mb-4">
          <div className="mb-2 flex items-center justify-between">
            <span className="text-[13px] font-semibold text-[var(--text)]">
              {t("sidebar.pickCharacter")}
            </span>
            <button
              type="button"
              onClick={() => {
                const others = BOT_CHARACTERS.filter((c) => c.id !== previewVariant);
                setAvatarVariant(others[Math.floor(Math.random() * others.length)].id);
              }}
              className="flex items-center gap-1.5 rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
            >
              <Dices size={13} />
              {t("sidebar.randomCharacter")}
            </button>
          </div>
          <div className="grid grid-cols-10 gap-1" role="radiogroup" aria-label={t("sidebar.pickCharacter")}>
            {BOT_CHARACTERS.map((c) => {
              const selected = c.id === previewVariant;
              return (
                <button
                  key={c.id}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  aria-label={c.name}
                  title={c.name}
                  onClick={() => setAvatarVariant(c.id)}
                  className={`flex items-center justify-center rounded-xl p-0.5 transition-all hover:bg-[var(--surface-2)] ${
                    selected
                      ? "bg-[var(--surface-2)] ring-2 ring-[var(--accent)]"
                      : "ring-1 ring-transparent"
                  }`}
                >
                  <BotAvatar
                    botId={c.id}
                    avatarVariant={c.id}
                    name={c.name}
                    size={36}
                    status="idle"
                    animated={false}
                  />
                </button>
              );
            })}
          </div>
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
