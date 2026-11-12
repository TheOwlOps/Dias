import { useEffect } from "react";

/**
 * useKeyboardShortcuts — global keyboard shortcuts for the desktop app.
 *
 * Dispatches CustomEvents on `window` (decoupled by design):
 *   - `boom:open-settings`         on Cmd/Ctrl+,
 *   - `boom:focus-composer`        on `/` (outside editable fields)
 *
 * Cmd/Ctrl+K is deliberately NOT handled here: the command palette owns
 * that keybinding with its own window listener (it needs the keypress
 * itself for its Action Panel layer), and having this hook re-dispatch
 * the same press as `boom:open-command-palette` forced the palette into
 * a fragile echo-suppression dance. The event still exists for explicit
 * dispatchers (e.g. a ⌘K hint chip); the palette listens for it.
 *
 * Consumers (App, chat views) listen for these events themselves; this
 * hook owns no UI. `Enter` is deliberately NOT hijacked — the chat
 * composer owns it. Cmd+, and `/` are ignored inside editable fields so
 * typing is never interrupted.
 */
export function useKeyboardShortcuts(): void {
  useEffect(() => {
    const inEditableField = (target: EventTarget | null): boolean => {
      if (!(target instanceof HTMLElement)) return false;
      const tag = target.tagName;
      return (
        tag === "INPUT" || tag === "TEXTAREA" || target.isContentEditable
      );
    };

    const onKeyDown = (e: KeyboardEvent) => {
      if (e.metaKey || e.ctrlKey) {
        const key = e.key.toLowerCase();

        if (key === ",") {
          // Ignored inside editable fields to avoid interrupting typing.
          if (inEditableField(e.target)) return;
          e.preventDefault();
          window.dispatchEvent(new CustomEvent("boom:open-settings"));
        }
        return;
      }

      // `/` focuses the chat composer (Grok-style quick input access).
      if (e.key === "/" && !inEditableField(e.target)) {
        e.preventDefault();
        window.dispatchEvent(new CustomEvent("boom:focus-composer"));
      }
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, []);
}
