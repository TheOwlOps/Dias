import type { ReactNode } from "react";
import type { LucideIcon } from "lucide-react";

export interface EmptyStateAction {
  label: string;
  onClick(): void;
}

export interface EmptyStateProps {
  icon: LucideIcon;
  title: string;
  hint?: string;
  action?: EmptyStateAction;
  /** Optional secondary action, rendered next to `action` only when it has both a label and a handler. */
  secondaryAction?: EmptyStateAction;
  /** Optional extra content rendered below `hint` and above the action row. */
  children?: ReactNode;
}

/**
 * Shared empty-state primitive: lucide icon + one line + optional action.
 * Entrance uses `.fade-in` from the shared animations.css (DESIGN_CONTRACT).
 *
 * Naming convention — do NOT "unify" the two empty-state action APIs:
 * - `EmptyState` (this file) takes actions as objects:
 *   `action` / `secondaryAction` of shape `{ label, onClick }`.
 * - `DiasiEmptyState` keeps the flat legacy props `actionLabel` / `onAction`
 *   because its existing call-sites already use that shape.
 * The semantics are the same in both components: an action button is
 * rendered only when it has both a label and a handler. Renaming either
 * API to match the other would break existing call-sites for no benefit.
 */
export function EmptyState({
  icon: Icon,
  title,
  hint,
  action,
  secondaryAction,
  children,
}: EmptyStateProps) {
  const showSecondary = Boolean(secondaryAction?.label && secondaryAction?.onClick);
  return (
    <div
      className="fade-in flex h-full flex-col items-center justify-center gap-2 px-6 py-10 text-center"
      role="status"
    >
      <span className="mb-1 flex h-11 w-11 items-center justify-center rounded-full border border-[var(--border)] bg-[var(--surface-2)]">
        <Icon className="h-5 w-5 text-[var(--muted)]" aria-hidden="true" />
      </span>
      <p className="font-display text-[15px] font-semibold text-[var(--text)]">{title}</p>
      {hint && (
        <p className="max-w-[280px] text-sm leading-relaxed text-[var(--muted)]">{hint}</p>
      )}
      {children}
      {(action || showSecondary) && (
        <div className="mt-2 flex flex-wrap items-center justify-center gap-2">
          {action && (
            <button
              type="button"
              onClick={action.onClick}
              className="btn-hover rounded-lg bg-[var(--accent)] px-4 py-2 text-sm font-medium text-[var(--bg)] transition-colors hover:bg-[var(--accent-hover)]"
            >
              {action.label}
            </button>
          )}
          {showSecondary && secondaryAction && (
            <button
              type="button"
              onClick={secondaryAction.onClick}
              className="btn-hover rounded-lg border border-[var(--border)] bg-[var(--surface-2)] px-4 py-2 text-sm font-medium text-[var(--text)] transition-colors hover:bg-[var(--surface-hover)]"
            >
              {secondaryAction.label}
            </button>
          )}
        </div>
      )}
    </div>
  );
}
