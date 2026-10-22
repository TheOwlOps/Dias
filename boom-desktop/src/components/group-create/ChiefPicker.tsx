/**
 * ChiefPicker — single-choice picker for a group's chief (coordinator).
 *
 * Pure, controlled component for the group-create wizard: it renders the
 * already-selected members and reports the pick through `onChange`. It
 * never calls an API, keeps no selection state of its own, and never
 * invents a default or fallback chief — the wizard owns the invariant
 * that a valid chief must be chosen (this picker may legitimately show
 * "nobody selected", e.g. before the wizard sets a value or when the
 * incoming `value` no longer belongs to `members`).
 *
 * Accessibility choice: real `<input type="radio">` elements inside
 * `<label>` rows, grouped by a shared `name` (unique per instance via
 * `useId`) and wrapped in `role="radiogroup"`. Native radios give the
 * correct semantics with the least room for error — one tab stop per
 * group, arrow-key movement, Space selection, native `checked` state
 * exposed to assistive tech, and native `disabled` — instead of
 * hand-rolled `role="radio"` + `aria-checked` + roving-tabindex logic
 * on buttons that can drift out of sync.
 */
import { useId } from "react";
import { Crown } from "lucide-react";
import type { BotRef } from "../../lib/botGroups";
import { useLanguage } from "../../lib/language";
import { BotAvatar } from "../BotAvatar";

export interface ChiefPickerProps {
  /** Candidate chiefs — the members already picked for the new group. */
  members: BotRef[];
  /** Currently selected chief bot id, or null when nobody is selected. */
  value: string | null;
  /** Called with the picked bot id. Never called while disabled/empty. */
  onChange: (botId: string) => void;
  /** Locks the whole picker: every radio is disabled. */
  disabled?: boolean;
}

export function ChiefPicker({ members, value, onChange, disabled = false }: ChiefPickerProps) {
  const { t } = useLanguage();
  // Shared radio-group name, unique to this instance so two pickers on
  // one page never merge into a single native radio group. React ids
  // contain ":" which is legal in a name attribute but awkward in CSS
  // selectors, so strip it.
  const groupName = `chief-picker-${useId().replace(/[^a-zA-Z0-9]/g, "")}`;

  const hint = (
    <p className="mb-1 flex items-center gap-1.5 text-xs text-[var(--muted)]">
      <Crown size={12} aria-hidden="true" />
      {t("group.chiefTitle")}
    </p>
  );

  if (members.length === 0) {
    return (
      <div>
        {hint}
        <p className="rounded border border-[var(--border)] px-3 py-3 text-sm italic text-[var(--muted)]">
          {t("group.noBotsYet")}
        </p>
      </div>
    );
  }

  return (
    <div>
      {hint}
      <div
        role="radiogroup"
        aria-label={t("group.chiefTitle")}
        aria-disabled={disabled || undefined}
        className="max-h-56 overflow-y-auto rounded border border-[var(--border)]"
      >
        <ul className="divide-y divide-[var(--border)]">
          {members.map((member) => {
            // A `value` that is not among `members` selects nobody —
            // render it as-is instead of falling back to any member.
            const selected = value !== null && member.id === value;
            return (
              <li key={member.id}>
                <label
                  className={`flex items-center gap-3 px-3 py-2 ${
                    selected ? "bg-[var(--surface-2)]" : ""
                  } ${
                    disabled
                      ? "cursor-not-allowed opacity-50"
                      : "cursor-pointer hover:bg-[color-mix(in_srgb,var(--surface-2)_50%,transparent)]"
                  }`}
                >
                  <input
                    type="radio"
                    name={groupName}
                    value={member.id}
                    checked={selected}
                    disabled={disabled}
                    onChange={() => onChange(member.id)}
                    className="h-4 w-4 shrink-0 accent-[var(--muted)]"
                  />
                  <BotAvatar
                    botId={member.id}
                    avatarVariant={member.avatar_variant}
                    color={member.avatar_color ?? undefined}
                    name={member.name}
                    emoji={member.avatar_emoji}
                    size={28}
                    status="idle"
                  />
                  <span className="flex-1 text-sm text-[var(--text)]">{member.name}</span>
                  {selected && (
                    <Crown size={14} aria-hidden="true" className="shrink-0 text-[var(--text)]" />
                  )}
                </label>
              </li>
            );
          })}
        </ul>
      </div>
    </div>
  );
}
