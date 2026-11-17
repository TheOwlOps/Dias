/**
 * First-run gate: new users see the setup wizard, everyone else sees the app.
 *
 * Completion is tracked by the `boom.setupComplete` localStorage flag (set
 * by `useSetupWizard.saveAndComplete()`). The flag is read once on mount;
 * after the wizard's `onComplete` fires, the gate flips to in-memory state
 * so the app renders without a reload.
 *
 * Exit motion: completion starts a crossfade, not a swap. The app
 * shell mounts BENEATH the wizard overlay (which keeps its tree
 * position, so the wizard never remounts or replays its entrance),
 * the overlay fades + scales down on the modal-exit token with
 * pointer events off, then unmounts. Because the shell mounts
 * exactly once — at the start of the exit — the setup → Providers
 * handoff App consumes on its first mount still fires exactly
 * once. Under reduced motion the exit is skipped and the shell
 * replaces the wizard immediately.
 */
import { useCallback, useEffect, useRef, useState, type ReactNode } from "react";
import { SetupWizard } from "./SetupWizard";
import { SETUP_COMPLETE_KEY } from "../hooks/useSetupWizard";
import { usePrefersReducedMotion } from "../lib/usePrefersReducedMotion";
import "./WelcomeGate.css";

/** Matches --motion-modal-exit (200ms) plus a small buffer so the
 *  fade fully lands before the overlay unmounts. */
const EXIT_MS = 220;

function hasCompletedSetup(): boolean {
  try {
    return window.localStorage.getItem(SETUP_COMPLETE_KEY) === "true";
  } catch {
    // Storage unavailable (private mode): fall back to showing the wizard;
    // completing it still works in-memory for this session.
    return false;
  }
}

type GatePhase = "wizard" | "leaving" | "done";

export default function WelcomeGate({ children }: { children: ReactNode }) {
  const [phase, setPhase] = useState<GatePhase>(() =>
    hasCompletedSetup() ? "done" : "wizard",
  );
  const reducedMotion = usePrefersReducedMotion();
  const exitTimer = useRef<number | null>(null);

  const handleComplete = useCallback(() => {
    setPhase((p) => {
      if (p !== "wizard") return p;
      return reducedMotion ? "done" : "leaving";
    });
  }, [reducedMotion]);

  useEffect(() => {
    if (phase !== "leaving") return;
    exitTimer.current = window.setTimeout(() => {
      exitTimer.current = null;
      setPhase("done");
    }, EXIT_MS);
    return () => {
      if (exitTimer.current !== null) {
        window.clearTimeout(exitTimer.current);
        exitTimer.current = null;
      }
    };
  }, [phase]);

  return (
    <>
      {phase !== "wizard" && children}
      {phase !== "done" && (
        <div
          className={`welcome-gate-overlay${phase === "leaving" ? " is-leaving" : ""}`}
          aria-hidden={phase === "leaving" || undefined}
        >
          <SetupWizard onComplete={handleComplete} />
        </div>
      )}
    </>
  );
}
