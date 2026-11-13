/**
 * DaySeparator — centered day stamp between transcript days
 * (Maus UI census W1, copied from MausBot's "Today 11:02 AM"-style
 * centered stamp, simplified to a day label). Renders "Today" /
 * "Yesterday" for the two most common cases and a locale date
 * otherwise; renders nothing for an invalid timestamp.
 */
import { useLanguage } from "../lib/language";
import { formatDayLabel, localDayDiff } from "../lib/formatTime";

export function DaySeparator({ ts }: { ts: number }) {
  const { t } = useLanguage();
  const diff = localDayDiff(ts);
  if (diff === null) return null;
  const label =
    diff === 0 ? t("chat.today") : diff === 1 ? t("chat.yesterday") : formatDayLabel(ts);
  if (!label) return null;
  return (
    <div className="gc-day-sep" role="separator" aria-label={label}>
      <span>{label}</span>
    </div>
  );
}
