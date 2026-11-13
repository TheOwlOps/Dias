/**
 * SetupWizard — first-run onboarding for Boom desktop (census W6).
 *
 * ONE welcome screen, replacing the old 2-step rail wizard:
 *   - the Boomi/Rogue mascot, the greeting, one primary CTA —
 *     "Connect an AI" completes setup and hands off to
 *     Settings → Providers (see OPEN_SETTINGS_SECTION_KEY);
 *   - "Other ways to connect" explains the other paths (subscription
 *     sign-in, API key, local model) — all of them live in that same
 *     Providers section, so there is exactly one place to go;
 *   - "Set up later" completes setup straight into the shell, no key
 *     needed: a fresh profile reaches the app in one click, and the
 *     in-chat no-provider gate picks up from there.
 *
 * Dark theme, animations from ../styles/effects.css (mesh-bg,
 * glow-hover).
 */
import { ArrowRight } from "lucide-react";
import { stashOpenSettingsSection, useSetupWizard } from "../hooks/useSetupWizard";
import { useLanguage } from "../lib/language";
import { BoomiAvatar } from "./BoomiAvatar";
import "../styles/effects.css";

export function SetupWizard({ onComplete }: { onComplete: () => void }) {
  const wz = useSetupWizard();
  const { t } = useLanguage();

  async function handleConnect(): Promise<void> {
    // Stash BEFORE completing: App consumes the handoff on its first
    // mount, which only happens once WelcomeGate flips to the shell.
    stashOpenSettingsSection("providers");
    const ok = await wz.saveAndComplete();
    if (ok) onComplete();
  }

  async function handleLater(): Promise<void> {
    const ok = await wz.saveAndComplete();
    if (ok) onComplete();
  }

  return (
    <div className="relative flex min-h-screen items-center justify-center overflow-y-auto bg-[var(--bg)] px-4 py-10">
      {/* Gradient mesh background (effects.css, compositor-only). */}
      <div className="mesh-bg" aria-hidden="true">
        <span className="mesh-blob mesh-blob--a"></span>
        <span className="mesh-blob mesh-blob--b"></span>
        <span className="mesh-blob mesh-blob--c"></span>
      </div>

      <div className="tab-fade--once relative z-10 w-full max-w-xl rounded-[var(--radius-modal)] border border-[var(--border)] bg-[color-mix(in_srgb,var(--surface)_90%,transparent)] p-8 text-center shadow-2xl shadow-black/50 backdrop-blur">
        <div className="mx-auto mb-6 flex h-24 w-24 items-center justify-center rounded-3xl bg-[var(--surface-2)] shadow-lg shadow-black/50">
          <BoomiAvatar size={72} alt="Boomi" />
        </div>
        <h1 className="mb-2 text-4xl font-extrabold text-[var(--text)]">
          {t("setup.title")}
        </h1>
        <p className="mx-auto mb-8 max-w-sm text-sm text-[var(--muted)]">
          {t("setup.welcomeDesc")}
        </p>

        <button
          type="button"
          onClick={() => void handleConnect()}
          disabled={wz.saving}
          className="glow-hover inline-flex items-center gap-2 rounded-xl bg-[var(--accent)] px-8 py-3 text-base font-semibold text-[var(--bg)] disabled:opacity-50"
        >
          {t("setup.connectAi")}
          <ArrowRight className="h-5 w-5" />
        </button>

        <details className="mx-auto mt-6 max-w-sm text-left">
          <summary className="cursor-pointer text-center text-sm font-medium text-[var(--text)]">
            {t("setup.otherWays")}
          </summary>
          <p className="mt-2 text-sm text-[var(--muted)]">
            {t("setup.otherWaysDesc")}
          </p>
        </details>

        <div className="mt-6">
          <button
            type="button"
            onClick={() => void handleLater()}
            disabled={wz.saving}
            className="text-sm font-medium text-[var(--muted)] transition hover:text-[var(--text)] disabled:opacity-50"
          >
            {t("setup.setUpLater")}
          </button>
        </div>
      </div>
    </div>
  );
}
