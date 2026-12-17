import type { ReactNode } from "react";
import type { DiasiStatus } from "./DiasiAvatar";
import { DiasiAvatar } from "./DiasiAvatar";

export interface DiasiEmptyStateProps {
  /** Diasi mascot animation to play for this empty state. */
  animation: DiasiStatus;
  /** Headline shown under the mascot. */
  title: string;
  /** Optional supporting line under the title. */
  description?: string;
  /** Optional call-to-action; rendered only together with onAction. */
  actionLabel?: string;
  /** CTA handler; rendered only together with actionLabel. */
  onAction?: () => void;
  /** Optional secondary call-to-action; rendered only together with onSecondaryAction. */
  secondaryActionLabel?: string;
  /** Secondary CTA handler; rendered only together with secondaryActionLabel. */
  onSecondaryAction?: () => void;
  /**
   * Optional illustration slot under the description, above the action
   * row. Short illustration / steps rows or an avatar stack only — never
   * put long forms or long lists in here.
   */
  children?: ReactNode;
  /** Pixel size of the Diasi mascot. Defaults to 96. */
  size?: number;
  /** Extra class names, e.g. for tighter padding in the sidebar. */
  className?: string;
}

/**
 * Shared Diasi-powered empty state: mascot animation + title + optional
 * description and CTA. Monochrome (theme vars only), centered layout,
 * subtle `.fade-in` entrance from tokens/animations.css. Render-only —
 * no data fetching or side effects.
 */
export function DiasiEmptyState({
  animation,
  title,
  description,
  actionLabel,
  onAction,
  secondaryActionLabel,
  onSecondaryAction,
  children,
  size = 96,
  className = "",
}: DiasiEmptyStateProps) {
  const hasAction = Boolean(actionLabel && onAction);
  const hasSecondaryAction = Boolean(secondaryActionLabel && onSecondaryAction);
  return (
    <div
      className={`fade-in flex flex-col items-center justify-center px-6 py-10 text-center ${className}`}
      role={animation === "error" ? "alert" : "status"}
    >
      <DiasiAvatar size={size} status={animation} alt="Diasi" />
      <p className="mt-4 text-[15px] font-semibold text-[var(--text)]">{title}</p>
      {description && (
        <p className="mt-1.5 max-w-[300px] text-sm leading-relaxed text-[var(--muted)]">
          {description}
        </p>
      )}
      {children && <div className="w-full max-w-[420px]">{children}</div>}
      {(hasAction || hasSecondaryAction) && (
        <div className="flex flex-wrap gap-2 justify-center">
          {hasAction && (
            <button
              type="button"
              onClick={onAction}
              className="btn-hover mt-4 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-4 py-2 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-hover)]"
            >
              {actionLabel}
            </button>
          )}
          {hasSecondaryAction && (
            <button
              type="button"
              onClick={onSecondaryAction}
              className="btn-hover mt-4 rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-4 py-2 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-hover)]"
            >
              {secondaryActionLabel}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
