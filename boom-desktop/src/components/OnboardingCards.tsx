import { Briefcase, PenLine, Search, ListChecks, Sparkles } from "lucide-react";
import { useLanguage } from "../lib/language";

type Props = {
  /**
   * Called when an option row is clicked: with the message text to send
   * through the chat's normal send path, or null for the "other" option,
   * which means "just focus the composer" (no message is sent).
   */
  onPick: (text: string | null) => void;
};

/**
 * First-chat onboarding: shown in a 1:1 bot chat while
 * it still has zero messages. One question + five option rows; picking
 * a concrete option sends its `onboarding.msg.*` text as the first user
 * message, "other" only focuses the composer so the user can type freely.
 *
 * UI Slim S3 (G12): the options render as borderless flat rows on the
 * canvas with hairline separators — no card surface, border or radius
 * (the block measures ~326px tall, was a 560x410 bordered card).
 */
const OPTIONS = [
  { key: "work", Icon: Briefcase },
  { key: "writing", Icon: PenLine },
  { key: "research", Icon: Search },
  { key: "busywork", Icon: ListChecks },
  { key: "other", Icon: Sparkles },
] as const;

export function OnboardingCards({ onPick }: Props) {
  const { t } = useLanguage();
  return (
    <div className="w-full max-w-[560px]" data-onboarding>
      <p className="stagger-item text-[15px] font-semibold text-[var(--text)]">
        {t("onboarding.question")}
      </p>
      <div className="mt-3 flex flex-col">
        {OPTIONS.map(({ key, Icon }, i) => (
          <button
            key={key}
            type="button"
            className="stagger-item flex w-full items-center gap-3 border-b border-[var(--border-soft)] px-1 py-2.5 text-left transition-colors last:border-b-0 hover:bg-[var(--fill-hover)]"
            style={{ animationDelay: `${(i + 1) * 40}ms` }}
            onClick={() =>
              onPick(key === "other" ? null : t(`onboarding.msg.${key}`))
            }
          >
            <Icon
              className="h-4 w-4 shrink-0"
              style={{ color: "var(--bot-graphic, var(--muted))" }}
              aria-hidden="true"
            />
            <span className="flex min-w-0 flex-col">
              <span className="text-sm font-semibold text-[var(--text)]">
                {t(`onboarding.opt.${key}.label`)}
              </span>
              <span className="text-[13px] leading-[18px] text-[var(--muted)]">
                {t(`onboarding.opt.${key}.desc`)}
              </span>
            </span>
          </button>
        ))}
      </div>
    </div>
  );
}
