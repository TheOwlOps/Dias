/**
 * First-run completion state.
 *
 * Since census W6 the onboarding is a single welcome screen (no step
 * machine): this hook owns the one write that matters — the
 * `boom.setupComplete` localStorage flag WelcomeGate reads — plus the
 * Settings-section handoff the welcome screen's "Connect an AI" CTA
 * uses to land the user in Settings → Providers on first mount.
 */
import { useCallback, useState } from "react";

/** localStorage flag marking the first-run setup as done. */
export const SETUP_COMPLETE_KEY = "boom.setupComplete";

/**
 * One-shot handoff: a Settings section id stashed before the app
 * shell mounts; App consumes and clears it on mount (W6).
 */
export const OPEN_SETTINGS_SECTION_KEY = "boom.openSettingsSection";

export function stashOpenSettingsSection(section: string): void {
  try {
    window.localStorage.setItem(OPEN_SETTINGS_SECTION_KEY, section);
  } catch {
    // Storage unavailable: the CTA still completes setup; the user
    // just lands on the shell instead of the Providers section.
  }
}

export interface UseSetupWizardApi {
  saving: boolean;
  saveAndComplete: () => Promise<boolean>;
}

export function useSetupWizard(): UseSetupWizardApi {
  const [saving, setSaving] = useState<boolean>(false);

  /**
   * Mark setup complete and return true. The welcome screen collects
   * nothing, so there is no backend call — the completion flag is the
   * only write. When storage is unavailable (private mode) the flag
   * is skipped but the flow still completes in-memory via
   * WelcomeGate's onComplete.
   */
  const saveAndComplete = useCallback(async (): Promise<boolean> => {
    if (saving) return false;
    setSaving(true);
    try {
      window.localStorage.setItem(SETUP_COMPLETE_KEY, "true");
    } catch {
      // Storage unavailable: WelcomeGate flips to in-memory state on
      // onComplete, so this session still proceeds.
    }
    setSaving(false);
    return true;
  }, [saving]);

  return { saving, saveAndComplete };
}
