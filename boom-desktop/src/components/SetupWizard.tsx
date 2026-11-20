/**
 * SetupWizard — first-run onboarding for Boom desktop.
 *
 * ONE welcome screen, replacing the old 2-step rail wizard:
 *   - the Boomi mascot, the greeting, one primary CTA —
 *     "Connect an AI" completes setup and hands off to
 *     Settings → Providers (see OPEN_SETTINGS_SECTION_KEY);
 *   - the other paths (subscription sign-in, API key, local model)
 *     are named by ONE quiet non-interactive line under the CTA —
 *     all of them live in that same Providers section, so there is
 *     exactly one place to go;
 *   - "Set up later" completes setup straight into the shell, no key
 *     needed: a fresh profile reaches the app in one click, and the
 *     in-chat no-provider gate picks up from there.
 *
 * Presentation: the entrance is one staged scene of ~1.4s on the
 * motion-token scale (SetupWizard.css): the mesh reveals, the card
 * rises, the mascot springs in on the hero spring with a one-shot
 * halo pulse and then rests on a slow breathing glow, headline,
 * description and the three highlight points stagger up, and the
 * CTA lands as the scene's final beat before the quiet line and
 * the later-button whisper in. Any click or keypress settles the
 * sequence instantly; reduced motion collapses it to the plain
 * fade. The exit is WelcomeGate's crossfade, not this component's
 * concern.
 *
 * Dark theme, animations from ../styles/effects.css (mesh-bg,
 * glow-hover) and ./SetupWizard.css (entrance sequence).
 */
import { useState } from "react";
import { ArrowRight, Bot, CalendarClock, Users } from "lucide-react";
import { stashOpenSettingsSection, useSetupWizard } from "../hooks/useSetupWizard";
import { useLanguage } from "../lib/language";
import { BoomiAvatar } from "./BoomiAvatar";
import "../styles/effects.css";
import "./SetupWizard.css";

export function SetupWizard({ onComplete }: { onComplete: () => void }) {
  const wz = useSetupWizard();
  const { t } = useLanguage();
  const [settled, setSettled] = useState(false);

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

  // Any interaction fast-forwards the entrance to its settled state.
  const settle = () => setSettled(true);

  return (
    <div
      className={`setup-wizard relative flex min-h-screen items-center justify-center overflow-y-auto bg-[var(--bg)] px-4 py-10${settled ? " is-settled" : ""}`}
      onPointerDown={settle}
      onKeyDown={settle}
    >
      {/* Gradient mesh background (effects.css, compositor-only). */}
      <div className="mesh-bg wizard-mesh" aria-hidden="true">
        <span className="mesh-blob mesh-blob--a"></span>
        <span className="mesh-blob mesh-blob--b"></span>
        <span className="mesh-blob mesh-blob--c"></span>
      </div>

      <div className="wizard-card relative z-10 w-full max-w-xl rounded-[var(--radius-modal)] border border-[var(--border)] bg-[color-mix(in_srgb,var(--surface)_90%,transparent)] p-8 text-center shadow-2xl shadow-black/50 backdrop-blur">
        {/* The mascot sits directly on the mesh backdrop — no tile.
            The glow breathes slowly behind it once the scene settles;
            the halo fires a single expanding ring as it springs in. */}
        <div className="relative mx-auto mb-6 flex justify-center">
          <span className="wizard-mascot-glow" aria-hidden="true" />
          <span className="wizard-mascot-halo" aria-hidden="true" />
          <div className="wizard-mascot flex justify-center">
            <BoomiAvatar size={112} alt="Boomi" />
          </div>
        </div>
        <h1 className="wizard-stage wizard-stage-1 mb-2 text-4xl font-extrabold text-[var(--text)]">
          {t("setup.title")}
        </h1>
        <p className="wizard-stage wizard-stage-2 mx-auto mb-6 max-w-sm text-sm text-[var(--muted)]">
          {t("setup.welcomeDesc")}
        </p>

        {/* Three quiet proof points, in the same single screen — what
            Boom is, in one glance each, before the one action. */}
        <ul className="mx-auto mb-8 flex w-full max-w-lg flex-wrap items-start justify-center gap-x-6 gap-y-3">
          <li className="wizard-stage wizard-stage-3 wizard-highlight">
            <Bot className="wizard-highlight-icon" aria-hidden="true" />
            <span>{t("setup.highlights.bots")}</span>
          </li>
          <li className="wizard-stage wizard-stage-4 wizard-highlight">
            <Users className="wizard-highlight-icon" aria-hidden="true" />
            <span>{t("setup.highlights.groups")}</span>
          </li>
          <li className="wizard-stage wizard-stage-5 wizard-highlight">
            <CalendarClock className="wizard-highlight-icon" aria-hidden="true" />
            <span>{t("setup.highlights.routines")}</span>
          </li>
        </ul>

        <div className="wizard-stage wizard-stage-6">
          <button
            type="button"
            onClick={() => void handleConnect()}
            disabled={wz.saving}
            className="glow-hover inline-flex items-center gap-2 rounded-xl bg-[var(--accent)] px-8 py-3 text-base font-semibold text-[var(--bg)] disabled:opacity-50"
          >
            {t("setup.connectAi")}
            <ArrowRight className="h-5 w-5" />
          </button>
        </div>

        <p className="wizard-stage wizard-stage-7 wizard-quiet-line mx-auto mt-6 max-w-sm">
          {t("setup.otherWaysDesc")}
        </p>

        <div className="wizard-stage wizard-stage-8 mt-6">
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
