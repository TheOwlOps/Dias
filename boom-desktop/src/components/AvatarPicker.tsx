import {
  BotAvatar,
  BOT_AVATAR_ANIMATIONS,
  BOT_AVATAR_BLOUB_ANIMATIONS,
  BOT_AVATAR_FACES,
  BOT_AVATAR_SHAPES,
  parseAvatarVariant,
  resolveAvatarLook,
  type BotAvatarAnimation,
  type BotAvatarFace,
  type BotAvatarShape,
} from "./BotAvatar";
import { useLanguage } from "../lib/language";

/**
 * AvatarPicker — the avatar maker's Look (and Move) controls.
 *
 * Shape grid: the 18 grokbot silhouettes. Face grid: the 18 eye
 * expressions. Every tile is a live BotAvatar preview in the bot's
 * current colour. The stored value is the variant string
 * "<shape>.<face>"; clicking the already-selected tile clears
 * back to "auto" (look derived from the bot id). When
 * `onPlayAnimation` is wired, a Move grid with all 15 one-shot
 * animations appears — tapping one plays it on the caller's large
 * preview.
 */
export function AvatarPicker({
  botId,
  value,
  onChange,
  size = 40,
  color,
  onPlayAnimation,
}: {
  botId: string;
  value: string | null;
  onChange: (v: string | null) => void;
  size?: number;
  color?: string;
  onPlayAnimation?: (a: BotAvatarAnimation) => void;
}) {
  const { t } = useLanguage();
  const explicit = parseAvatarVariant(value);
  const shown = resolveAvatarLook(botId, value);

  const pickShape = (shape: BotAvatarShape) => {
    if (explicit && explicit.shape === shape) onChange(null);
    else onChange(`${shape}.${shown.face}`);
  };
  const pickFace = (face: BotAvatarFace) => {
    if (explicit && explicit.face === face) onChange(null);
    else onChange(`${shown.shape}.${face}`);
  };

  const tileClass = (selected: boolean) =>
    `flex items-center justify-center rounded-xl p-1 transition-colors ${
      selected
        ? "bg-[var(--surface-2)] ring-2 ring-[var(--accent)]"
        : "hover:bg-[var(--surface-2)]"
    }`;

  return (
    <div className="space-y-3">
      <div>
        <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
          {t("avatarPicker.shape")}
        </div>
        <div className="grid grid-cols-4 gap-1.5" role="radiogroup" aria-label={t("avatarPicker.shape")}>
          {BOT_AVATAR_SHAPES.map((shape) => (
            <button
              key={shape}
              type="button"
              role="radio"
              aria-checked={explicit?.shape === shape}
              aria-label={shape}
              onClick={() => pickShape(shape)}
              className={tileClass(explicit?.shape === shape)}
            >
              <BotAvatar
                botId={botId}
                avatarVariant={`${shape}.${shown.face}`}
                name={shape}
                size={size}
                animated={false}
                color={color}
              />
            </button>
          ))}
        </div>
      </div>

      <div>
        <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
          {t("avatarPicker.face")}
        </div>
        <div className="grid grid-cols-4 gap-1.5" role="radiogroup" aria-label={t("avatarPicker.face")}>
          {BOT_AVATAR_FACES.map((face) => (
            <button
              key={face}
              type="button"
              role="radio"
              aria-checked={explicit?.face === face}
              aria-label={face}
              onClick={() => pickFace(face)}
              className={tileClass(explicit?.face === face)}
            >
              <BotAvatar
                botId={botId}
                avatarVariant={`${shown.shape}.${face}`}
                name={face}
                size={size}
                animated={false}
                color={color}
              />
            </button>
          ))}
        </div>
      </div>

      {onPlayAnimation && (
        <div>
          <div className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            {t("avatarPicker.move")}
          </div>
          <div className="grid grid-cols-5 gap-1.5">
            {BOT_AVATAR_ANIMATIONS.map((a) => (
              <button
                key={a}
                type="button"
                onClick={() => onPlayAnimation(a)}
                className="flex flex-col items-center gap-0.5 rounded-xl p-1 transition-colors hover:bg-[var(--surface-2)]"
                aria-label={a}
                title={a}
              >
                <BotAvatar
                  botId={botId}
                  avatarVariant={value}
                  name={a}
                  size={26}
                  animated={false}
                  previewState={a}
                  color={color}
                />
                <span className="max-w-full truncate text-[9px] capitalize text-[var(--muted)]">
                  {a}
                </span>
              </button>
            ))}
          </div>
          <div className="mb-1.5 mt-3 text-[11px] font-semibold uppercase tracking-wide text-[var(--muted)]">
            Bloub
          </div>
          <div className="grid grid-cols-5 gap-1.5">
            {BOT_AVATAR_BLOUB_ANIMATIONS.map((a) => (
              <button
                key={a}
                type="button"
                onClick={() => onPlayAnimation(a)}
                className="flex flex-col items-center gap-0.5 rounded-xl p-1 transition-colors hover:bg-[var(--surface-2)]"
                aria-label={a}
                title={a}
              >
                <BotAvatar
                  botId={botId}
                  avatarVariant={value}
                  name={a}
                  size={26}
                  animated={false}
                  previewState={a}
                  color={color}
                />
                <span className="max-w-full truncate text-[9px] capitalize text-[var(--muted)]">
                  {a.replace("bloub-", "")}
                </span>
              </button>
            ))}
          </div>
        </div>
      )}

      <p className="text-[11px] text-[var(--muted)]">{t("avatarPicker.autoHint")}</p>
    </div>
  );
}
