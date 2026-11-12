import { useEffect, useState } from "react";
import { Copy, Minus, Square, X } from "lucide-react";
import { useLanguage } from "../lib/language";
import { detectPlatform } from "../lib/platform";
import "./WindowControls.css";

export { detectPlatform } from "../lib/platform";
export type { PlatformId } from "../lib/platform";

/**
 * WindowControls — self-drawn caption buttons for Windows (P3.3).
 *
 * Replaces the orphaned TitleBar: there is NO separate titlebar row in
 * Boom — the sidebar header + chat/BotPanel header form the unified
 * 48px chrome row, and this component is just the fixed top-right
 * button cluster layered over that row (see WindowControls.css and
 * the 186px right-reserve rules in teamchat.css / BotPanel.css).
 *
 * Render contract:
 * - Windows + Tauri runtime only. macOS keeps its native traffic
 *   lights (decorations stay on, titleBarStyle Overlay) and Linux
 *   keeps native decorations, so both render null here.
 * - Outside the Tauri runtime (browser dev) the probe below fails and
 *   the component renders null.
 * - Buttons are exactly 46×48px; Close hovers with the Windows system
 *   red (#E81123). They call getCurrentWindow().minimize() /
 *   .toggleMaximize() / .close() — the matching
 *   core:window:allow-* capabilities live in
 *   src-tauri/capabilities/default.json (without them the buttons
 *   would die silently).
 * - Maximized state is refreshed on window resize (onResized), not
 *   only after toggle clicks, so Snap Layouts / drag-to-edge changes
 *   are reflected. No manual double-click handler: Tauri's drag
 *   regions toggle maximize natively.
 *
 * The platform helpers live in lib/platform.ts (re-exported above);
 * App.tsx also stamps `data-platform` on <html> from the same code.
 */

type TauriWindow = {
  minimize: () => Promise<void>;
  toggleMaximize: () => Promise<void>;
  close: () => Promise<void>;
  isMaximized: () => Promise<boolean>;
  onResized?: (
    handler: () => void,
  ) => Promise<() => void>;
};

async function getTauriWindow(): Promise<TauriWindow | null> {
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const w = getCurrentWindow() as unknown as TauriWindow;
    // Throws outside the Tauri runtime — used as the capability probe.
    await w.isMaximized();
    return w;
  } catch {
    return null;
  }
}

export interface WindowControlsLabels {
  minimize: string;
  maximize: string;
  restore: string;
  close: string;
}

export interface WindowControlsViewProps {
  maximized: boolean;
  labels: WindowControlsLabels;
  onMinimize: () => void;
  onToggleMaximize: () => void;
  onClose: () => void;
}

/**
 * Pure presentational cluster (exported for SSR tests): three
 * 46×48px buttons, each opted out of the Tauri drag region.
 */
export function WindowControlsView({
  maximized,
  labels,
  onMinimize,
  onToggleMaximize,
  onClose,
}: WindowControlsViewProps) {
  const maximizeLabel = maximized ? labels.restore : labels.maximize;
  return (
    <div className="window-controls">
      <button
        type="button"
        data-tauri-drag-region="false"
        onClick={onMinimize}
        aria-label={labels.minimize}
        title={labels.minimize}
        className="window-controls-btn"
      >
        <Minus size={16} aria-hidden="true" />
      </button>
      <button
        type="button"
        data-tauri-drag-region="false"
        onClick={onToggleMaximize}
        aria-label={maximizeLabel}
        title={maximizeLabel}
        className="window-controls-btn"
      >
        {maximized ? (
          <Copy size={14} aria-hidden="true" />
        ) : (
          <Square size={14} aria-hidden="true" />
        )}
      </button>
      <button
        type="button"
        data-tauri-drag-region="false"
        onClick={onClose}
        aria-label={labels.close}
        title={labels.close}
        className="window-controls-btn window-controls-close"
      >
        <X size={16} aria-hidden="true" />
      </button>
    </div>
  );
}

export default function WindowControls() {
  const { t } = useLanguage();
  // Platform is decided synchronously so non-Windows renders null even
  // in SSR (no effect runs under renderToStaticMarkup).
  const [platform] = useState(() => detectPlatform());
  const [tauriWin, setTauriWin] = useState<TauriWindow | null>(null);
  const [maximized, setMaximized] = useState(false);

  useEffect(() => {
    if (platform !== "win") return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    void getTauriWindow().then(async (w) => {
      if (cancelled || !w) return;
      setTauriWin(w);
      try {
        setMaximized(await w.isMaximized());
      } catch {
        /* keep previous state on probe failure */
      }
      // Keep the Maximize/Restore icon in sync with OS-driven changes
      // (Snap Layouts, drag-to-edge, keyboard shortcuts).
      if (typeof w.onResized === "function") {
        try {
          unlisten = await w.onResized(() => {
            void w
              .isMaximized()
              .then((m) => {
                if (!cancelled) setMaximized(m);
              })
              .catch(() => {
                /* keep previous state on probe failure */
              });
          });
          if (cancelled) unlisten();
        } catch {
          /* onResized unavailable — toggle clicks still refresh state */
        }
      }
    });
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [platform]);

  if (platform !== "win" || !tauriWin) return null;

  const toggleMaximize = async () => {
    await tauriWin.toggleMaximize();
    try {
      setMaximized(await tauriWin.isMaximized());
    } catch {
      /* keep previous state on probe failure */
    }
  };

  return (
    <WindowControlsView
      maximized={maximized}
      labels={{
        minimize: t("app.windowMinimize"),
        maximize: t("app.windowMaximize"),
        restore: t("app.windowRestore"),
        close: t("app.windowClose"),
      }}
      onMinimize={() => void tauriWin.minimize()}
      onToggleMaximize={() => void toggleMaximize()}
      onClose={() => void tauriWin.close()}
    />
  );
}
