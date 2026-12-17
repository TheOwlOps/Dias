/**
 * DmStatusPill — status pill for one bot-to-bot DM (`BotDM`).
 *
 * Split out of DmHandoffCard so the status mapping lives in one exhaustive
 * `Record<BotDM["status"], …>`: adding a backend status fails type-check
 * until the pill handles it, instead of silently falling back to "Pending"
 * (the old inline ternary did that for unknown strings). The same closed
 * `BotDM` union backs the DM inbox, so the pill can be reused there as-is.
 *
 * No CSS is imported here on purpose: the `dm-status-pill` / `is-*` classes
 * are owned by `DmHandoffCard.css` (provided by worker `dm-css`), which
 * DmHandoffCard will import when the pill is wired in at integration time.
 */
import {
  AlertTriangle,
  CheckCircle2,
  Clock,
  TimerOff,
  type LucideIcon,
} from "lucide-react";
import type { BotDM } from "../lib/botGroups";
import { useLanguage } from "../lib/language";

const STATUS_META: Record<
  BotDM["status"],
  { icon: LucideIcon; labelKey: string; modifier: string }
> = {
  replied: { icon: CheckCircle2, labelKey: "dm.statusReplied", modifier: "is-replied" },
  pending: { icon: Clock, labelKey: "dm.statusPending", modifier: "is-pending" },
  timeout: { icon: TimerOff, labelKey: "dm.statusTimeout", modifier: "is-timeout" },
  failed: { icon: AlertTriangle, labelKey: "dm.statusFailed", modifier: "is-failed" },
};

export function DmStatusPill({ status }: { status: BotDM["status"] }) {
  const { t } = useLanguage();
  const meta = STATUS_META[status];
  const Icon = meta.icon;
  return (
    <span className={`dm-status-pill ${meta.modifier}`}>
      <Icon size={12} aria-hidden="true" />
      <span>{t(meta.labelKey)}</span>
    </span>
  );
}
