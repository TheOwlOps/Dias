import { useEffect, useState } from "react";
import { Copy, Minus, Square, X } from "lucide-react";
import { BoomiAvatar } from "./BoomiAvatar";

/**
 * Custom title bar — replaces the OS native title bar (`decorations: false`
 * in tauri.conf.json) so the window chrome matches the app's dark theme.
 *
 * - Left: Boomi mascot + "Boom".
 * - Right: minimize / maximize-restore / close (minimal, monochrome).
 * - The bar (except the buttons) is a Tauri drag region; double-click
 *   toggles maximize.
 * - Outside the Tauri runtime (browser dev) the window controls are hidden
 *   and the bar is purely decorative.
 */

type TauriWindow = {
  minimize: () => Promise<void>;
  toggleMaximize: () => Promise<void>;
  close: () => Promise<void>;
  isMaximized: () => Promise<boolean>;
};

async function getTauriWindow(): Promise<TauriWindow | null> {
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const w = getCurrentWindow();
    // Throws outside the Tauri runtime — used as the capability probe.
    await w.isMaximized();
    return w;
  } catch {
    return null;
  }
}

export default function TitleBar() {
  const [tauriWin, setTauriWin] = useState<TauriWindow | null>(null);
  const [maximized, setMaximized] = useState(false);
  const [isWindows, setIsWindows] = useState(false);

  useEffect(() => {
    let cancelled = false;
    // Windows → red hover on the close button (OS convention).
    try {
      const ua = navigator.userAgent || "";
      const platform = (navigator as Navigator & { userAgentData?: { platform?: string } })
        .userAgentData?.platform || (navigator as Navigator & { platform?: string }).platform || "";
      if (/win/i.test(ua) || /win/i.test(platform)) setIsWindows(true);
    } catch {
      /* navigator unavailable — keep default styling */
    }
    void getTauriWindow().then((w) => {
      if (cancelled || !w) return;
      setTauriWin(w);
      void w.isMaximized().then((m) => {
        if (!cancelled) setMaximized(m);
      });
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const toggleMaximize = async () => {
    if (!tauriWin) return;
    await tauriWin.toggleMaximize();
    try {
      setMaximized(await tauriWin.isMaximized());
    } catch {
      /* keep previous state on probe failure */
    }
  };

  const onDoubleClick = (e: React.MouseEvent) => {
    // Buttons handle their own clicks — only the bare bar toggles maximize.
    if ((e.target as HTMLElement).closest("button")) return;
    void toggleMaximize();
  };

  const btnBase =
    "flex h-9 w-[46px] shrink-0 items-center justify-center text-[var(--muted)] transition-colors hover:bg-[var(--surface)] hover:text-[var(--text)]";

  return (
    <div
      data-tauri-drag-region
      onDoubleClick={onDoubleClick}
      className="flex h-9 w-full shrink-0 select-none items-center border-b border-[var(--border)] bg-[var(--bg)]"
      role="banner"
      aria-label="Boom title bar"
    >
      {/* Left — app identity */}
      <div data-tauri-drag-region className="flex min-w-0 items-center gap-2 pl-3">
        <BoomiAvatar size={18} alt="Boom" />
        <span className="truncate text-[13px] font-semibold text-[var(--text)]">Boom</span>
      </div>

      {/* Spacer keeps the drag region across the middle */}
      <div data-tauri-drag-region className="min-w-0 flex-1" />

      {/* Right — window controls (Tauri runtime only) */}
      {tauriWin && (
        <div className="flex shrink-0 items-center">
          <button
            type="button"
            onClick={() => void tauriWin.minimize()}
            aria-label="Minimize"
            title="Minimize"
            className={btnBase}
          >
            <Minus size={16} aria-hidden="true" />
          </button>
          <button
            type="button"
            onClick={() => void toggleMaximize()}
            aria-label={maximized ? "Restore" : "Maximize"}
            title={maximized ? "Restore" : "Maximize"}
            className={btnBase}
          >
            {maximized ? (
              <Copy size={14} aria-hidden="true" />
            ) : (
              <Square size={14} aria-hidden="true" />
            )}
          </button>
          <button
            type="button"
            onClick={() => void tauriWin.close()}
            aria-label="Close"
            title="Close"
            className={`${btnBase} ${
              isWindows ? "hover:bg-[#e81123] hover:text-white" : ""
            }`}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>
      )}
    </div>
  );
}
