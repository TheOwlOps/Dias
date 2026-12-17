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
    <div className="gc-hero-chips" data-onboarding aria-label={t("onboarding.question")}>
      {OPTIONS.map(({ key, Icon }, i) => (
        <button
          key={key}
          type="button"
          title={t(`onboarding.opt.${key}.desc`)}
          className="stagger-item gc-hero-chip"
          style={{ animationDelay: `${(i + 1) * 35}ms` }}
          onClick={() =>
            onPick(key === "other" ? null : t(`onboarding.msg.${key}`))
          }
        >
          <Icon className="h-3.5 w-3.5 shrink-0 opacity-80" aria-hidden="true" />
          <span>{t(`onboarding.opt.${key}.label`)}</span>
        </button>
      ))}
    </div>
  );
}
