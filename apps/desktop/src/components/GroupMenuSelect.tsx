/**
 * GroupMenuSelect — the group surface's select replacement (Wave 2,
 * item 4: no native <select> in GroupChatView).
 *
 * Deliberately NOT a new dropdown library: it reuses the app's own
 * menu pattern from ComposerMenu (a relative wrapper, a toggle
 * button, an absolutely positioned popover closed by an outside
 * mousedown) with the same surface/border/radius tokens. Options are
 * real buttons inside a listbox: Tab reaches them, ArrowUp/Down move
 * between them, Enter/Space selects (native button activation),
 * Escape closes and returns focus to the toggle — the keyboard
 * contract the menus elsewhere in the app expose.
 */
import { useEffect, useRef, useState } from "react";
import { Check, ChevronDown } from "lucide-react";

export interface GroupMenuOption {
  value: string;
  label: string;
}

export function GroupMenuSelect({
  value,
  options,
  onChange,
  ariaLabel,
  title,
  placeholder,
  placement = "down",
  className,
}: {
  value: string;
  options: GroupMenuOption[];
  onChange(value: string): void;
  ariaLabel: string;
  title?: string;
  /** Shown on the toggle while no option is chosen. */
  placeholder?: string;
  /** "up" for the composer bar (menu opens above), "down" otherwise. */
  placement?: "up" | "down";
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const ref = useRef<HTMLDivElement>(null);
  const toggleRef = useRef<HTMLButtonElement>(null);
  const popoverRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open) return;
    const onClick = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener("mousedown", onClick);
    return () => document.removeEventListener("mousedown", onClick);
  }, [open ]);

  // On open, focus the selected option (or the first) so the keyboard
  // lands inside the listbox the toggle advertises.
  useEffect(() => {
    if (!open) return;
    const pop = popoverRef.current;
    if (!pop) return;
    const selected =
      pop.querySelector<HTMLElement>('[aria-selected="true"]') ??
      pop.querySelector<HTMLElement>('[role="option"]');
    selected?.focus();
  }, [open ]);

  const closeAndRefocus = () => {
    setOpen(false);
    toggleRef.current?.focus();
  };

  const onPopoverKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "Escape") {
      e.preventDefault();
      closeAndRefocus();
      return;
    }
    if (e.key !== "ArrowDown" && e.key !== "ArrowUp") return;
    const items = Array.from(
      popoverRef.current?.querySelectorAll<HTMLElement>('[role="option"]') ?? [],
    );
    if (items.length === 0) return;
    e.preventDefault();
    const idx = items.indexOf(document.activeElement as HTMLElement);
    const next =
      e.key === "ArrowDown"
        ? items[(idx + 1) % items.length]
        : items[(idx - 1 + items.length) % items.length];
    next?.focus();
  };

  const selected = options.find((o) => o.value === value);

  return (
    <div ref={ref} className={`group-menu-select${className ? ` ${className}` : ""}`}>
      <button
        ref={toggleRef}
        type="button"
        className="group-menu-select-btn"
        aria-label={ariaLabel}
        title={title}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => setOpen((o) => !o)}
        onKeyDown={(e) => {
          if (e.key === "ArrowDown" && !open) {
            e.preventDefault();
            setOpen(true);
          }
        }}
      >
        <span className="group-menu-select-label">
          {selected?.label ?? placeholder ?? ""}
        </span>
        <ChevronDown size={14} aria-hidden="true" className="group-menu-select-chevron" />
      </button>
      {open && (
        <div
          ref={popoverRef}
          className={`group-menu-popover ${placement === "up" ? "is-up menu-pop-in-up" : "menu-pop-in"}`}
          role="listbox"
          aria-label={ariaLabel}
          onKeyDown={onPopoverKeyDown}
        >
          {options.map((o) => (
            <button
              key={o.value || "__empty__"}
              type="button"
              role="option"
              aria-selected={o.value === value}
              className={`group-menu-option${o.value === value ? " is-selected" : ""}`}
              onClick={() => {
                onChange(o.value);
                closeAndRefocus();
              }}
            >
              <span className="group-menu-option-label">{o.label}</span>
              {o.value === value && <Check size={14} aria-hidden="true" />}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
