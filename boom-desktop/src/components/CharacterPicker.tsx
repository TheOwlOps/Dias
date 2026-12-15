import { Dices } from "lucide-react";
import { useLanguage } from "../lib/language";
import { BOT_CHARACTERS, BotAvatar } from "./BotAvatar";

/**
 * CharacterPicker — the whole Rogue cast as a pickable grid,
 * shared by the create dialog and the bot panel edit form.
 * `value` is the currently worn character id (the selected tile
 * rings); picking reports the character id, which callers store
 * as avatar_variant. The dice draws a different character.
 */
export function CharacterPicker({
  value,
  onPick,
  columns = 10,
}: {
  value: string;
  onPick: (characterId: string) => void;
  columns?: 6 | 10;
}) {
  const { t } = useLanguage();
  return (
    <div>
      <div className="mb-2 flex items-center justify-between">
        <span className="text-[13px] font-semibold text-[var(--text)]">
          {t("sidebar.pickCharacter")}
        </span>
        <button
          type="button"
          onClick={() => {
            const others = BOT_CHARACTERS.filter((c) => c.id !== value);
            onPick(others[Math.floor(Math.random() * others.length)].id);
          }}
          className="flex items-center gap-1.5 rounded-full border border-[var(--border)] px-2.5 py-1 text-xs text-[var(--muted)] transition-colors hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
        >
          <Dices size={13} />
          {t("sidebar.randomCharacter")}
        </button>
      </div>
      <div
        className={`grid gap-1 ${columns === 6 ? "grid-cols-6" : "grid-cols-10"}`}
        role="radiogroup"
        aria-label={t("sidebar.pickCharacter")}
      >
        {BOT_CHARACTERS.map((c) => {
          const selected = c.id === value;
          return (
            <button
              key={c.id}
              type="button"
              role="radio"
              aria-checked={selected}
              aria-label={c.name}
              title={c.name}
              onClick={() => onPick(c.id)}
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
  );
}
