/**
 * GroupCreatePreview — read-only summary for the group-create wizard.
 *
 * Purely presentational: it renders exactly what the wizard has collected
 * so far (name, member roster, chief) from real `BotRef` props. No state,
 * no fetching, no invented fields (no roles, models or descriptions).
 *
 * Wiring: the wizard imports this component for its review step and passes
 * the draft name, the selected bots in selection order, the chosen chief
 * id, and optionally an `onEdit` callback that jumps back to the step that
 * owns the tapped section ("name" | "members" | "chief").
 *
 * i18n notes: `group.edit` does not exist in the locale files (verified by
 * grep against public/locales/en.json), so the small edit buttons reuse the
 * existing `common.edit` key — the same key McpManager uses for its edit
 * affordance. The empty-name state reuses the existing `group.groupName`
 * field label as muted placeholder text instead of inventing a name.
 */
import { Crown, Pencil } from "lucide-react";
import { BotAvatar } from "../BotAvatar";
import type { BotRef } from "../../lib/botGroups";
import { useLanguage } from "../../lib/language";

export interface GroupCreatePreviewProps {
  /** Draft group name as typed in the wizard (trimmed for display). */
  name: string;
  /** Selected members, in the wizard's selection order (order is kept). */
  members: BotRef[];
  /** Bot id of the chosen chief, or null when no chief is set. */
  chiefId: string | null;
  /** When provided, renders a small edit button per section that reports
   *  which part of the draft the user wants to jump back to. */
  onEdit?: (target: "members" | "name" | "chief") => void;
}

function EditButton({
  label,
  onClick,
}: {
  label: string;
  onClick: () => void;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      className="inline-flex shrink-0 items-center gap-1 rounded-control px-2 py-1 text-xs font-medium text-muted transition-colors hover:bg-surface-2 hover:text-text"
    >
      <Pencil size={12} aria-hidden="true" />
      {label}
    </button>
  );
}

export function GroupCreatePreview({
  name,
  members,
  chiefId,
  onEdit,
}: GroupCreatePreviewProps) {
  const { t } = useLanguage();
  const trimmedName = name.trim();
  const chief = chiefId
    ? (members.find((m) => m.id === chiefId) ?? null)
    : null;
  const editLabel = t("common.edit");

  return (
    <section className="rounded-card border border-border bg-surface p-4">
      {/* Group name */}
      <div className="flex items-start justify-between gap-3">
        {trimmedName ? (
          <h3 className="min-w-0 break-words text-base font-semibold text-text">
            {trimmedName}
          </h3>
        ) : (
          <h3 className="min-w-0 text-base font-semibold italic text-muted">
            {t("group.groupName")}
          </h3>
        )}
        {onEdit && (
          <EditButton label={editLabel} onClick={() => onEdit("name")} />
        )}
      </div>

      {/* Member roster — original selection order, never re-sorted:
          the order of bot_ids is meaningful downstream. */}
      <div className="mt-4 flex items-center justify-between gap-3">
        <span className="text-xs font-medium uppercase tracking-wide text-muted">
          {t("group.members")}
        </span>
        {onEdit && (
          <EditButton label={editLabel} onClick={() => onEdit("members")} />
        )}
      </div>
      {members.length === 0 ? (
        <p className="mt-2 text-sm text-muted">{t("group.noMembersYet")}</p>
      ) : (
        <ul className="mt-2 flex flex-col gap-1.5">
          {members.map((m) => {
            const isChief = chief !== null && m.id === chief.id;
            return (
              <li
                key={m.id}
                className={`flex items-center gap-2.5 rounded-control border px-2.5 py-2 ${
                  isChief
                    ? "border-accent/50 bg-surface-2"
                    : "border-transparent"
                }`}
              >
                <BotAvatar
                  botId={m.id}
                  avatarVariant={m.avatar_variant}
                  color={m.avatar_color ?? undefined}
                  name={m.name}
                  emoji={m.avatar_emoji}
                  size={32}
                  status="idle"
                />
                <span className="min-w-0 flex-1 truncate text-sm text-text">
                  {m.name}
                </span>
                {isChief && (
                  <span
                    className="inline-flex shrink-0 items-center gap-1 rounded-pill border border-border px-2 py-0.5 text-[11px] font-medium text-text"
                    title={t("group.chiefTitle")}
                  >
                    <Crown size={11} aria-hidden="true" />
                    {t("group.chief")}
                  </span>
                )}
              </li>
            );
          })}
        </ul>
      )}

      {/* Footer: member count + resolved chief, with chief edit jump. */}
      <div className="mt-4 flex items-center justify-between gap-3 border-t border-border pt-3">
        <span className="flex min-w-0 items-center gap-1.5 text-xs text-muted">
          <span>
            {t(members.length === 1 ? "group.memberCountOne" : "group.memberCount", {
              count: members.length,
            })}
          </span>
          {chief && (
            <>
              <span aria-hidden="true">·</span>
              <Crown size={11} aria-hidden="true" className="shrink-0" />
              <span className="truncate">{chief.name}</span>
            </>
          )}
        </span>
        {onEdit && (
          <EditButton label={editLabel} onClick={() => onEdit("chief")} />
        )}
      </div>
    </section>
  );
}
