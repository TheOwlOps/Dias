import { BotAvatar, BOT_AVATAR_VARIANTS, type BotAvatarVariant } from "./BotAvatar";
import { useLanguage } from "../lib/language";

/**
 * AvatarPicker — Grok-style face chooser for bots.
 *
 * A row of the face styles (smile / grin / sleepy / happy), each
 * previewed as a BotAvatar on the currently chosen body color; the
 * selected one gets a ring highlight. Clicking the selected face
 * again clears back to "auto" (hash-derived). Used when editing a
 * bot in BotPanel (and anywhere a variant needs picking).
 */
export function AvatarPicker({
  botId,
  value,
  onChange,
  size = 44,
  color,
}: {
  /** Bot id (only used to seed the hash fallback; pass "new" when creating). */
  botId: string;
  /** Currently selected variant, or null for "auto" (hash-derived). */
  value: string | null;
  onChange(v: string | null): void;
  size?: number;
  /** Body color for the previews; undefined = per-bot hash color. */
  color?: string;
}) {
  const { t } = useLanguage();
  return (
    <div
      className="grid grid-cols-4 gap-2"
      role="radiogroup"
      aria-label={t("avatarPicker.label")}
    >
      {BOT_AVATAR_VARIANTS.map((v: BotAvatarVariant) => {
        const selected = value === v;
        return (
          <button
            key={v}
            type="button"
            role="radio"
            aria-checked={selected}
            title={v}
            onClick={() => onChange(selected ? null : v)}
            className={`flex items-center justify-center rounded-2xl bg-[var(--surface-2)] p-1.5 transition-transform hover:scale-110 ${
              selected
                ? "ring-2 ring-[var(--accent)] ring-offset-2 ring-offset-[var(--surface)]"
                : "opacity-80 hover:opacity-100"
            }`}
          >
            {/* Pass the variant explicitly so the preview shows exactly it. */}
            <BotAvatar
              botId={botId}
              avatarVariant={v}
              name={v}
              size={size}
              status="idle"
              animated={false}
              color={color}
            />
          </button>
        );
      })}
    </div>
  );
}
