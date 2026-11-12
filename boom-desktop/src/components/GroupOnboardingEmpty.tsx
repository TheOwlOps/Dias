/**
 * GroupOnboardingEmpty — onboarding empty states for bot groups.
 *
 * Built on BoomiEmptyState (mascot + title + description + primary and
 * secondary CTA + children slot). Render-only: no fetching, no API
 * imports (only the BotRef type), no side effects.
 *
 * I18N CONSTRAINT: the dedicated `group.onboard.*` keys do not exist yet
 * and this component must not hardcode new UI copy or leak raw keys, so
 * every new string (steps, sample prompts, the samples note, the
 * need-more-bots note) arrives via props from the caller, which owns the
 * wording today and will own the future `group.onboard.*` keys. The only
 * strings translated inside this component use keys verified present in
 * public/locales/en.json:
 *   group.noBotGroupsYet, group.noBotGroupsDesc, group.emptyChatDesc,
 *   group.chiefTitle, group.teamWorkspace, group.newGroup,
 *   group.noBotsYet, group.chief, group.members, group.welcomeTo,
 *   group.chat, group.add, group.noMembersYet, sidebar.createBot.
 *
 * Sample prompts are UI suggestions only: tapping a chip calls
 * onSamplePrompt(text) so the CALLER can fill its composer. Nothing is
 * ever auto-sent and no fake data is created here.
 */
import { AtSign, CheckCircle2, Crown, ListChecks, Send } from "lucide-react";
import type { BotRef } from "../lib/botGroups";
import { useLanguage } from "../lib/language";
import { BoomiEmptyState } from "./BoomiEmptyState";
import { MemberAvatarStack } from "./BotGroupManager";

export type GroupOnboardingVariant =
  | "no-groups"
  | "no-bots"
  | "needs-one-more"
  | "empty-chat"
  | "no-members";

export interface GroupOnboardingStep {
  title: string;
  desc: string;
}

export interface GroupOnboardingEmptyProps {
  variant: GroupOnboardingVariant;
  /** Group display name; used by the empty-chat welcome title. */
  groupName?: string;
  /** Real group members, when the group already exists. */
  members?: BotRef[];
  /** Id of the member acting as chief, if one is set. */
  chiefBotId?: string | null;
  /** Total number of bots that exist (drives the x/2 progress line). */
  botCount: number;
  onCreateGroup?: () => void;
  onCreateBot?: () => void;
  onAddBot?: () => void;
  /** Fill the composer with a sample prompt — never auto-send. */
  onSamplePrompt?: (text: string) => void;
  /** Caller-owned sample prompt strings (empty-chat chips). */
  samples?: string[];
  /** Caller-owned onboarding steps; the grid renders only with data. */
  steps?: GroupOnboardingStep[];
  /** Caller-owned note shown above the sample chips. */
  samplesNote?: string;
  /**
   * Caller-owned note for the bot progress line (no-bots /
   * needs-one-more). If it contains "{count}", the placeholder is
   * replaced with botCount; otherwise " {botCount}/2" is appended.
   */
  needBotsNote?: string;
}

/** Step icons by position (monochrome Lucide, cycles if more steps). */
const STEP_ICONS = [Send, Crown, CheckCircle2, ListChecks, AtSign];

export function GroupOnboardingEmpty({
  variant,
  groupName,
  members,
  chiefBotId,
  botCount,
  onCreateGroup,
  onCreateBot,
  onAddBot,
  onSamplePrompt,
  samples,
  steps,
  samplesNote,
  needBotsNote,
}: GroupOnboardingEmptyProps) {
  const { t } = useLanguage();

  /* ------------------------------------------------------ title / copy */
  // Only pre-existing, grep-verified keys — see the header comment.
  let title: string;
  let description: string | undefined;
  switch (variant) {
    case "no-groups":
      title = t("group.noBotGroupsYet");
      description = t("group.noBotGroupsDesc");
      break;
    case "empty-chat":
      title = groupName
        ? `${t("group.welcomeTo")} ${groupName}`
        : t("group.chat");
      description = t("group.emptyChatDesc");
      break;
    case "no-members":
      title = t("group.noMembersYet");
      break;
    case "no-bots":
    case "needs-one-more":
      // No dedicated key exists for these variants yet; the shared
      // noBotsYet line is the closest verified copy, and the caller's
      // needBotsNote (progress line below) carries the precise state.
      title = t("group.noBotsYet");
      break;
  }

  /* ------------------------------------------------------------- CTAs */
  // At most one primary CTA per variant, rendered only when its
  // callback exists — a missing callback hides the button instead of
  // leaving a dead one. The secondary slot (BoomiEmptyState) is used
  // only where a second, genuinely different action makes sense.
  let actionLabel: string | undefined;
  let onAction: (() => void) | undefined;
  let secondaryActionLabel: string | undefined;
  let onSecondaryAction: (() => void) | undefined;
  switch (variant) {
    case "no-groups":
      if (onCreateGroup) {
        actionLabel = t("group.newGroup");
        onAction = onCreateGroup;
      }
      if (onCreateBot) {
        secondaryActionLabel = t("sidebar.createBot");
        onSecondaryAction = onCreateBot;
      }
      break;
    case "no-bots":
    case "needs-one-more":
      if (onCreateBot) {
        actionLabel = t("sidebar.createBot");
        onAction = onCreateBot;
      }
      break;
    case "no-members":
      if (onAddBot) {
        actionLabel = t("group.add");
        onAction = onAddBot;
      }
      if (onCreateBot) {
        secondaryActionLabel = t("sidebar.createBot");
        onSecondaryAction = onCreateBot;
      }
      break;
    case "empty-chat":
      // No CTA: the composer below is the action, samples are chips.
      break;
  }

  /* --------------------------------------------------------- children */
  const chief =
    chiefBotId && members
      ? members.find((m) => m.id === chiefBotId)
      : undefined;
  const showMembers = Boolean(members && members.length > 0);
  const showSteps = Boolean(steps && steps.length > 0);
  const showSamples =
    variant === "empty-chat" &&
    Boolean(onSamplePrompt) &&
    Boolean(samples && samples.length > 0);
  const showProgress =
    (variant === "no-bots" || variant === "needs-one-more") &&
    Boolean(needBotsNote);
  // Placeholder choice (documented in REPORT-empty-onboarding.md): a
  // "{count}" placeholder in the caller's note is replaced with
  // botCount; a note without one gets " {botCount}/2" appended.
  const progressText = needBotsNote
    ? needBotsNote.includes("{count}")
      ? needBotsNote.replace(/\{count\}/g, String(botCount))
      : `${needBotsNote} ${botCount}/2`
    : undefined;
  const hasChildren = showMembers || showSteps || showSamples || showProgress;

  return (
    <BoomiEmptyState
      animation={variant === "empty-chat" ? "waving" : "sleeping"}
      title={title}
      description={description}
      actionLabel={actionLabel}
      onAction={onAction}
      secondaryActionLabel={secondaryActionLabel}
      onSecondaryAction={onSecondaryAction}
    >
      {hasChildren ? (
        <div className="mt-4 flex w-full flex-col items-center gap-4">
          {showMembers && members && (
            <div
              className="flex flex-col items-center gap-2"
              aria-label={t("group.teamWorkspace")}
            >
              <div className="flex justify-center" aria-label={t("group.members")}>
                <MemberAvatarStack bots={members} />
              </div>
              {chief && (
                <p
                  className="flex items-center gap-1.5 text-xs text-[var(--muted)]"
                  title={t("group.chiefTitle")}
                >
                  <Crown size={12} aria-hidden="true" />
                  <span className="font-medium text-[var(--text)]">{chief.name}</span>
                  <span>· {t("group.chief")}</span>
                </p>
              )}
            </div>
          )}

          {showSteps && steps && (
            <ol className="flex w-full flex-col gap-2">
              {steps.map((step, i) => {
                const Icon = STEP_ICONS[i % STEP_ICONS.length];
                return (
                  <li
                    key={`${step.title}-${i}`}
                    className="flex items-start gap-3 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-3 py-2.5 text-left"
                  >
                    <span className="mt-0.5 flex h-6 w-6 shrink-0 items-center justify-center rounded-full border border-[var(--border)] text-[var(--muted)]">
                      <Icon size={13} aria-hidden="true" />
                    </span>
                    <span>
                      <span className="block text-sm font-medium text-[var(--text)]">
                        {step.title}
                      </span>
                      <span className="block text-xs leading-relaxed text-[var(--muted)]">
                        {step.desc}
                      </span>
                    </span>
                  </li>
                );
              })}
            </ol>
          )}

          {showSamples && samples && onSamplePrompt && (
            <div className="flex w-full flex-col items-center gap-2">
              {samplesNote && (
                <p className="text-xs text-[var(--muted)]">{samplesNote}</p>
              )}
              <div className="flex flex-wrap justify-center gap-2">
                {samples.map((text) => (
                  <button
                    key={text}
                    type="button"
                    onClick={() => onSamplePrompt(text)}
                    className="btn-hover rounded-full border border-[var(--border)] bg-[var(--surface-2)] px-3 py-1.5 text-xs font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-hover)]"
                  >
                    {text}
                  </button>
                ))}
              </div>
            </div>
          )}

          {showProgress && progressText && (
            <p className="text-xs font-medium tabular-nums text-[var(--muted)]">
              {progressText}
            </p>
          )}
        </div>
      ) : undefined}
    </BoomiEmptyState>
  );
}

export default GroupOnboardingEmpty;
