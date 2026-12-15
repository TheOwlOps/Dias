/**
 * Locale guard for the Wave 1 status whisper: the one new string the
 * whisper renders (`chat.whisperWorking`, the generic phrase) must
 * exist, non-empty, in all 8 locales, and the FLATTENED key sets of
 * the whole locale files must stay identical across locales (the
 * files themselves stay nested — flattening is a comparison device
 * only, following the approvalLocales pattern). The specific tiers
 * reuse keys already guarded elsewhere: plan text is verbatim,
 * `chat.narration_*` / `chat.phase_*` by phaseLocales + Thoughts
 * tests, `approvals.action*` by approvalLocales.
 */
import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const LOCALES = ["en", "vi", "de", "es", "fr", "ja", "ko", "zh"] as const;

function load(loc: string): Record<string, unknown> {
  const url = new URL(`../../public/locales/${loc}.json`, import.meta.url);
  return JSON.parse(readFileSync(url, "utf-8")) as Record<string, unknown>;
}

function flatten(obj: Record<string, unknown>, prefix = ""): string[] {
  const out: string[] = [];
  for (const [k, v] of Object.entries(obj)) {
    const key = prefix ? `${prefix}.${k}` : k;
    if (typeof v === "object" && v !== null) out.push(...flatten(v as Record<string, unknown>, key));
    else out.push(key);
  }
  return out.sort();
}

describe("whisper locale guard", () => {
  it("all 8 locales carry chat.whisperWorking, non-empty", () => {
    for (const loc of LOCALES) {
      const chat = load(loc).chat as Record<string, unknown>;
      expect(typeof chat.whisperWorking, `${loc} chat.whisperWorking`).toBe("string");
      expect((chat.whisperWorking as string).trim().length, `${loc} chat.whisperWorking`).toBeGreaterThan(0);
    }
  });

  it("flattened key sets are identical across all 8 locale files (1923 keys)", () => {
    const sets = LOCALES.map((loc) => flatten(load(loc)));
    // 1488 at the Wave 1 mark; +28 in the 2026-11-05 regression pass (3 app.*
    // aria labels, 15 approvals.ticket*, 10 botPanel.admission.reason.*);
    // +12 in the DM session-guard fix (chat.errorSessionMismatch,
    // chat.errorRequestFailed, chat.errorTurnFailed, 9 chat.providerError.*);
    // +2 in the connector-dialog fix (zalo.advanced, zalo.manualRunAdvanced,
    // zalo.portConflict added; zalo.manualRun removed);
    // −18 in the location-direct change (the profile.* subtree, 17 keys,
    // plus the stale settings.sections.profile leaf, removed with the
    // sidebar "Your location" surface);
    // −36 net in the payments-only approvals change (37 dead
    // approvals.* keys removed — consent, remember/saved-grants,
    // Auto Review editor, legacy-gate orphans — and
    // approvals.actionPayment added);
    // +1 in the payment-card polish (approvals.paymentTitle);
    // +86 in the SSH waves (host book + BotPanel SSH surfaces);
    // +35 in the per-bot custom-skills feature (botPanel.customSkills.*);
    // +1 in the all-tools change (bot.deniedTools — the Library
    // capabilities block now states all-tools and lists only denials);
    // +13 in the MCP management wave (mcp.headers/headersHint,
    // mcp.form.*, mcp.era.*, mcp.export.*, mcp.installed.log/noLog —
    // the add/edit form, era chips and export panel);
    // +12 in the subagent visibility wave (chat.phase_subagent,
    // chat.phase_subagent_done, chat.whisperSubagent,
    // chat.whisperSubagentDone, botPanel.subagents.* — the
    // delegation whisper pair and the BotPanel jobs section);
    // +10 in the Connections wave (the connections.* namespace —
    // dialog title/subtitle, summary parts, chips, sidebar strip).
    // +67 drifted in after the Connections mark (marketplace waves)
    // without a guard update — the pre-memo total was 1711;
    // +7 in the voice-memo wave (composer.voiceMemo,
    // composer.voiceMemoNoTranscript, composer.voiceMemoSttUnavailable,
    // composer.voiceMemoStaged, chat.voiceMemoPlay,
    // chat.voiceMemoPause, chat.voiceMemoSpeed);
    // +33 drifted in with the meetings / tasks / cold-DM waves
    // without a guard update — the pre-Initiative total was 1751;
    // +9 in the Initiative-lite wave (initiative.cardLabel/accept/
    // dismiss card labels + botPanel.initiative.* panel labels).
    // Count re-anchored by measurement at 1760.
    // +4 in wave W1 (chat.noProviderBanner, chat.details,
    // chat.today, chat.yesterday — the single no-provider gate and
    // the transcript day stamps);
    // −9 net in wave W2 (group.exportTranscript added; the
    // group.create.step* 4 keys and the group.onboard.step* 6 keys
    // removed with the wizard steps and the explainer cards).
    // Count re-anchored by measurement at 1755.
    // +6 in wave W5 (botPanel.activity.* — the per-bot
    // Activity panel; bot.routines.explainer/askInChatHint).
    // Count re-anchored by measurement at 1761.
    // −4 net in wave W6 (setup.connectAi/otherWays/
    // otherWaysDesc/setUpLater added; the 2-step wizard's
    // stepWelcome/stepDone/step/back/getStarted/doneTitle/doneDesc/
    // startUsingDias removed with the wizard).
    // Count re-anchored by measurement at 1757.
    // +1 in wave W7 (providers.manageAccounts — the model
    // pill dropdown's footer).
    // Count re-anchored by measurement at 1758.
    // +9 in the web-change wave (botPanel.routine.triggerWebChange/
    // webChangeExplainer/webUrlLabel/webUrlPlaceholder/
    // webOnlyMainLabel/checkIntervalLabel/badgeWebChange/
    // sourceWebChange + marketplace.share.skippedWebChanges).
    // Count re-anchored by measurement at 1815 (+48 keys for the
    // goal panel / Goal Runner / plan-approval wave, P1–P6).
    // +3 in the marketplace install-review wave (editable stdio
    // args on the MCP install review screen).
    // Count re-anchored by measurement at 1818.
    // +9 in the learning-loop wave (learnings.lessonsTitle/
    // lessonsEmpty/lessonDraft/lessonActive/lessonArchived/
    // lessonDelete/lessonUses/learningOn/learningOff — the
    // Learnings queue's per-bot lessons section).
    // +1 in the CAPTCHA Direction-1 wave (botPanel.goalRunner
    // .pausedChallenge — the Goal panel's challenge-pause line).
    // Count re-anchored by measurement at 1828.
    // +12 in the MCP OAuth wave (mcp.oauth.connect/reconnect/
    // connected/needsConnect/needsReconnect/needsClient/waiting/
    // addClient/clientId/clientSecret/clientHint/saveClient — the
    // hosted-server connect surface on the MCP rows).
    // Count re-anchored by measurement at 1840.
    // +13 in the Q1 usage wave (botPanel.usage.* — the per-bot Usage
    // section in BotPanel: title, three window labels, stat labels,
    // estimate note, empty state).
    // Count re-anchored by measurement at 1853.
    // +9 in the Primary Bot P1 wave (botPanel.primary.* — the
    // BotPanel designation section: title, note, set, unset, three
    // status lines, error — plus sidebar.primaryBadge).
    // Count re-anchored by measurement at 1862.
    // +3 in the Primary Bot P3 wave (botPanel.routine.digestButton/
    // digestName/digestPrompt — the tier-B prefilled team-digest
    // routine form in the primary's Routines panel).
    // Count re-anchored by measurement at 1865.
    // +4 in the voice-polish wave (composer.voiceCancel /
    // voiceMicStarting / voiceTooShort / voiceNoSpeech).
    // Count re-anchored by measurement at 1869.
    // +6 in the MCP actions wave (mcp.installed.test / testOk /
    // testFailed / updateTo / community / toolsChanged — the
    // installed-server health check and update surface).
    // Count re-anchored by measurement at 1875.
    // +2 in the MCP catalog-card wave (mcp.catalog.community /
    // needs — the Community chip and required-secrets line).
    // Count re-anchored by measurement at 1877.
    // +1 in the UI identity-colour wave (botPanel.usage.live —
    // the usage section's working indicator label).
    // Count re-anchored by measurement at 1878.
    // +1 in the marketplace search wave (one key, all 8 locales;
    // that wave landed without re-anchoring this pin).
    // Count re-anchored by measurement at 1879.
    // +31 in the Q3 UI wave (11 botPanel.routine transcript/deferred
    // keys, 7 botPanel.parks.*, 13 botPanel.coldDms.* — all 8 locales).
    // Count re-anchored by measurement at 1910.
    // +3 in the Mermaid PNG wave (chat.copyDiagramPng /
    // downloadDiagramPng / copiedDiagramPng — the diagram card's
    // copy/download-as-PNG actions).
    // Count re-anchored by measurement at 1913.
    // +9 in the Super Agent wave (botPanel.superAgent.* — the
    // BotPanel master-switch section: title, note, thisBot, the
    // three layer status labels, on/off, error).
    // Count re-anchored by measurement at 1922.
    // +1 in the Q4 follow-up wave (chat.browserActionsTitle — the
    // last-turn browser-actions drill-in in ChatView).
    // Count re-anchored by measurement at 1923.
    // +6 in the DM-refusal wave (botPanel.coldDms.statusBlocked /
    // blockedNote / blockedClass / blockedOrigin /
    // blockedOriginDirect / blockedOriginRoutine — the cold-DM
    // inbox's shield-blocked refusal records).
    // Count re-anchored by measurement at 1929.
    // +12 in the shift-reports wave (botPanel.shiftReports.* — the
    // Goal panel's per-shift report section: title, empty state,
    // summary parts, detail headings).
    // Count re-anchored by measurement at 1941.
    // +3 in the first-run intro wave (setup.highlights.bots /
    // groups / routines — the welcome screen's three proof points).
    // Count re-anchored by measurement at 1944.
    // +9 in the Proactive Messages wave (botPanel.proactive.* —
    // the BotPanel section: title, note, this-bot/global labels,
    // override note/reset, daily cap + save, Super Agent note).
    // Count re-anchored by measurement at 1953.
    // +15 in the location-reminders wave (botPanel.routine
    // triggerLocation / location* / sourceLocation / badgeLocation —
    // the geofence routine trigger editor).
    // Count re-anchored by measurement at 1968 on the merged tree
    // (1953 + the location wave's 15, rebased over Proactive).
    // +8 in the credits-left wave (botPanel.usage.budget* — the
    // usage section's remaining-today budget block: title, tokens
    // label, of-budget suffix, over-turns / over-tokens lines,
    // disabled note, long-run today line and long-run note).
    // Count re-anchored by measurement at 1976.
    // +2 in the Google Search Console connector wave
    // (connectors.items.gsearchconsole.label / description).
    // Count re-anchored by measurement at 1978.
    // +2 in the Google Analytics connector wave
    // (connectors.items.ganalytics.label / description).
    // Count re-anchored by measurement at 1980.
    // +2 in the Google Ads connector wave
    // (connectors.items.gads.label / description).
    // +2 in the QuickBooks connector wave
    // (connectors.items.qbooks.label / description).
    // Count re-anchored by measurement at 1984.
    // +42 in the UI niceties wave (sidebar pin x3, @-app focus x3,
    // api-key connect form x3, price watches x7, task statuses /
    // buckets / kinds x22, hidden-character warning x4).
    // Count re-anchored by measurement at 2026.
    // +1 in the voice warm-model wave (composer.voiceTranscribingCold —
    // the dictation/memo button's transcribing label when the local
    // speech model is still cold and the wait includes its load),
    // rebased over the QuickBooks + UI niceties waves.
    // Count re-anchored by measurement at 2027.
    // +31 in the plugin-install wave (CVE review block x10, Official
    // Registry section x8, plugin-package install x11, skill
    // install-and-enable x2).
    // Count re-anchored by measurement at 2058.
    // +8 in the desktop-polish wave (providers.health x8: failing,
    // auth, quota, network, server, model, generic, errorsCount).
    // Count re-anchored by measurement at 2068 (video-attach wave:
    // +composer.videoTooLarge / composer.tooManyVideos × 8 locales).
    // Count re-anchored by measurement at 2076 (group-sunset wave:
    // +group.readOnly x8: banner, composerNote, continueWithBot,
    // hideFromSidebar, notice, pickerHint, pickerTitle, short).
    // +15 in the Q11/Q18 approvals wave (settled receipts x12:
    // settledApproved/Denied/Expired, lateApproved/Denied, lateHint,
    // tooLate, alreadyDecided, continuationPending/Done/Failed/
    // Skipped; pending stack x3: stackTitle, stackExpand,
    // stackCollapse).
    // Count re-anchored by measurement at 2095.
    // +3 in the restock wave (botPanel.priceWatches x3: inStock,
    // outOfStock, backInStock).
    // Count re-anchored by measurement at 2098.
    // +51 in the 2026-12-15 desktop update wave (Studio drawer,
    // desktop control, voice overlay strings).
    // Count re-anchored by measurement at 2149.
    // +2 in the character-picker wave (sidebar.pickCharacter /
    // sidebar.randomCharacter).
    // Count re-anchored by measurement at 2151.
    expect(sets[0].length).toBe(2157);
    for (let i = 1; i < LOCALES.length; i++) {
      expect(sets[i], `${LOCALES[i]} vs ${LOCALES[0]}`).toEqual(sets[0]);
    }
  });
});
