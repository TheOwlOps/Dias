import { useLanguage } from "../../lib/language";
import { useState, useCallback } from "react";
import { Check, Plus, Newspaper, X } from "lucide-react";
import { API_BASE, apiAuthHeaders, getOsLocation } from "../../lib/api";
import { AcceptModeControl, CopyButton } from "./RoutineControls";
import {
  emptyRoutineForm,
  type RoutineDraftFormState,
  type CronJobView,
  type RoutineDraft,
  type RoutinePreset,
  type RoutineTriggerKind,
  type LocationOn,
  routineDraftToForm,
  isValidLocationTrigger,
  buildRoutineCreateBody,
  routineWebhookUrl,
} from "./routineModel";

// Numeric text must survive an empty input until validation on submit.
function editorFields(form: RoutineDraftFormState) {
  return { ...form, minutes: String(form.minutes) };
}

async function removeDraft(botId: string, draftId: string) {
  try {
    await fetch(
      `${API_BASE}/api/bots/${botId}/routine-drafts/${encodeURIComponent(draftId)}`,
      { method: "DELETE", headers: { ...(await apiAuthHeaders()) } },
    );
  } catch {
    // A failed deletion leaves the card for the next poll; never retry creation.
  }
}

// Keep edits and one-time secrets alive while inspecting another routine.
export function useRoutineEditor(botId: string, channels: string[], load: () => Promise<void>) {
  const { t } = useLanguage();
  const [formOpen, setFormOpen] = useState(false);
  const [created, setCreated] = useState(false);
  const [fields, setFields] = useState(() => editorFields(emptyRoutineForm()));
  const update = (patch: Partial<typeof fields>) =>
    setFields((current) => ({ ...current, ...patch }));
  const {
    prompt, triggerKind, preset, time, weekdays: weekdaySel, minutes,
    channel, webUrl, locationPlaceName, locationLat, locationLon, locationRadiusM,
  } = fields;
  /** Set when "Use current location" found no OS fix (outside Tauri
   *  or the OS refused): the form shows the honest unavailable note
   *  instead of inventing coordinates. */
  const [locationFixUnavailable, setLocationFixUnavailable] = useState(false);
  /** One-time webhook reveal from the CREATE response (URL + plaintext
   *  secret). Lives outside the job list on purpose: a plain re-list
   *  never carries the secret, and this block stays until dismissed. */
  const [webhookCreated, setWebhookCreated] = useState<{ url: string; secret: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const [formError, setFormError] = useState<string | null>(null);
  const [loadedDraft, setLoadedDraft] = useState<RoutineDraft | null>(null);

  const openForm = useCallback((form: RoutineDraftFormState, draft: RoutineDraft | null) => {
    setFields(editorFields(form));
    setLocationFixUnavailable(false);
    setLoadedDraft(draft);
    setFormError(null);
    setCreated(false);
    setFormOpen(true);
  }, []);

  const openDraftReview = useCallback(
    (draft: RoutineDraft) => openForm(routineDraftToForm(draft), draft),
    [openForm],
  );

  const discardDraft = async (draft: RoutineDraft) => {
    await removeDraft(botId, draft.id);
    if (loadedDraft?.id === draft.id) {
      setLoadedDraft(null);
      setFormOpen(false);
    }
    await load();
  };

  const openDigestForm = () => openForm({
    ...emptyRoutineForm(),
    name: t("botPanel.routine.digestName"),
    prompt: t("botPanel.routine.digestPrompt"),
    time: "08:00",
  }, null);

  const minutesNum = Number.parseInt(minutes, 10);
  // Channel defaults to the bot's first bound channel when the user
  // never touched the field (the select is seeded from the same value).
  const channelValue = channel || channels[0] || "";
  const scheduleValid =
    preset === "every"
      ? Number.isFinite(minutesNum) && minutesNum >= 5
      : time !== "" && (preset !== "weekly" || weekdaySel.length > 0);
  // Location fields stay text in the form; parse here for both the
  // validity gate and the create body (blank text parses to NaN,
  // which the validator rejects — an untouched form cannot submit).
  const locationLatNum = locationLat.trim() === "" ? NaN : Number(locationLat);
  const locationLonNum = locationLon.trim() === "" ? NaN : Number(locationLon);
  const locationRadiusNum =
    locationRadiusM.trim() === "" ? NaN : Number(locationRadiusM);
  const locationValid = isValidLocationTrigger({
    placeName: locationPlaceName,
    lat: locationLatNum,
    lon: locationLonNum,
    radiusM: locationRadiusNum,
  });
  // Inline hint only once the owner has started filling the location
  // fields in — a pristine form stays quiet, like the other kinds.
  const locationTouched =
    locationPlaceName.trim().length > 0 ||
    locationLat.trim().length > 0 ||
    locationLon.trim().length > 0;
  const showLocationInvalid =
    triggerKind === "location" && locationTouched && !locationValid;
  const canSubmit =
    !busy &&
    prompt.trim().length > 0 &&
    (triggerKind === "channel"
      ? channelValue.trim().length > 0
      : triggerKind === "webhook" || triggerKind === "email"
        ? true
        : triggerKind === "web_change"
          ? webUrl.trim().length > 0 && scheduleValid
          : triggerKind === "location"
            ? locationValid
            : scheduleValid);

  /** Fill lat/lon from the OS fix (Tauri shell). No fix — outside
   *  Tauri or the OS refused — shows the honest unavailable note;
   *  coordinates are never invented and never derived from IP. */
  const fillCurrentLocation = async () => {
    const fix = await getOsLocation();
    if (!fix) {
      setLocationFixUnavailable(true);
      return;
    }
    setLocationFixUnavailable(false);
    update({
      locationLat: String(Math.round(fix.lat * 1e6) / 1e6),
      locationLon: String(Math.round(fix.lon * 1e6) / 1e6),
    });
  };

  const toggleDay = (d: number) =>
    setFields((prev) => ({
      ...prev,
      weekdays: prev.weekdays.includes(d)
        ? prev.weekdays.filter((x) => x !== d)
        : [...prev.weekdays, d],
    }));

  const submit = async () => {
    const body = buildRoutineCreateBody({
      ...fields,
      minutes: minutesNum,
      channel: channelValue,
      locationLat: locationLatNum,
      locationLon: locationLonNum,
      locationRadiusM: locationRadiusNum,
    });

    setBusy(true);
    setFormError(null);
    try {
      const r = await fetch(`${API_BASE}/api/bots/${botId}/crons`, {
        method: "POST",
        // Token attached: a create carrying accept_mode is
        // token-mandatory server-side (IDEA 2 review F1).
        headers: { "Content-Type": "application/json", ...(await apiAuthHeaders()) },
        body: JSON.stringify(body),
      });
      const d = await r.json().catch(() => ({}));
      if (!r.ok) {
        throw new Error(
          String(
            (d as { error?: string }).error ??
              t("botPanel.routine.createFailed"),
          ),
        );
      }
      // The create response's job object is the ONLY place the
      // plaintext webhook secret ever appears — capture it before the
      // re-list below replaces the view with secret-less jobs. The
      // core wraps it as {bot_id, cron: <view>}.
      const createdJob = ((d as { cron?: CronJobView }).cron ??
        (d as { job?: CronJobView }).job ??
        (d as CronJobView)) as CronJobView;
      if (createdJob?.trigger?.kind === "webhook" && createdJob.webhook_secret) {
        const url = routineWebhookUrl(createdJob);
        if (url) setWebhookCreated({ url, secret: createdJob.webhook_secret });
      }
      // Wave 3: saving a reviewed draft consumes it (create + DELETE).
      if (loadedDraft) {
        await removeDraft(botId, loadedDraft.id);
        setLoadedDraft(null);
      }
      update({
        name: "", prompt: "", chatId: "", sender: "", keyword: "",
        emailAccount: "", emailFrom: "", emailSubject: "",
        allowBotMessages: false, acceptMode: "auto",
      });
      setFormOpen(false);
      setCreated(true);
      await load();
    } catch (e) {
      setFormError(
        e instanceof Error ? e.message : t("botPanel.routine.createFailed"),
      );
    } finally {
      setBusy(false);
    }
  };

  // Cancel leaves the draft on disk and keeps unsaved inputs in this panel.
  const showForm = (open: boolean) => {
    setFormOpen(open);
    setCreated(false);
    setFormError(null);
    setLoadedDraft(null);
  };

  return {
    fields, update, openDraftReview, discardDraft, openDigestForm, submit,
    formOpen, showForm, created, loadedDraft, formError, webhookCreated, setWebhookCreated,
    busy, canSubmit, channelValue, showLocationInvalid, locationFixUnavailable,
    fillCurrentLocation, toggleDay,
  };
}

export function RoutineForm({ editor, channels, isPrimary }: {
  editor: ReturnType<typeof useRoutineEditor>;
  channels: string[];
  isPrimary?: boolean;
}) {
  const { t } = useLanguage();
  const {
    fields, update, openDigestForm, submit,
    formOpen, showForm, created, loadedDraft, formError, webhookCreated, setWebhookCreated,
    busy, canSubmit, channelValue, showLocationInvalid, locationFixUnavailable,
    fillCurrentLocation, toggleDay,
  } = editor;
  const {
    name, prompt, triggerKind, preset, time, weekdays: weekdaySel, minutes,
    channel, chatId, sender, keyword, emailAccount, emailFrom, emailSubject,
    webUrl, webOnlyMain, locationPlaceName, locationLat, locationLon,
    locationRadiusM, locationOn, allowBotMessages, acceptMode, unmapped: draftUnmapped,
  } = fields;
  return (
    <>
      {formOpen ? (
        <form
          className="botpanel-routine-form"
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          {loadedDraft && (
            <div className="botpanel-draft-banner" role="note">
              <p>{t("botPanel.routine.draftBanner")}</p>
              {draftUnmapped && <p>{t("botPanel.routine.draftUnmapped")}</p>}
            </div>
          )}
          <label className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.routine.nameLabel")}</span>
            <input
              className="botpanel-routine-input"
              value={name}
              onChange={(e) => update({ name: e.target.value })}
              placeholder={t("botPanel.routine.namePlaceholder")}
              disabled={busy}
            />
          </label>

          <div className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.routine.triggerLabel")}</span>
            <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.triggerLabel")}>
              {(
                [
                  ["schedule", "botPanel.routine.triggerSchedule"],
                  ["channel", "botPanel.routine.triggerChannel"],
                  ["webhook", "botPanel.routine.triggerWebhook"],
                  ["email", "botPanel.routine.triggerEmail"],
                  ["web_change", "botPanel.routine.triggerWebChange"],
                  ["location", "botPanel.routine.triggerLocation"],
                ] as Array<[RoutineTriggerKind, string]>
              ).map(([kind, key]) => (
                <button
                  key={kind}
                  type="button"
                  className={`botpanel-preset-chip${triggerKind === kind ? " is-active" : ""}`}
                  aria-pressed={triggerKind === kind}
                  disabled={busy}
                  onClick={() => update({ triggerKind: kind })}
                >
                  {t(key)}
                </button>
              ))}
            </div>
          </div>

          {triggerKind === "channel" && (
            <>
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.channelLabel")}</span>
                {channels.length > 0 ? (
                  <select
                    className="botpanel-routine-input"
                    value={channelValue}
                    onChange={(e) => update({ channel: e.target.value })}
                    disabled={busy}
                    aria-label={t("botPanel.routine.channelLabel")}
                  >
                    {channels.map((c) => (
                      <option key={c} value={c}>{c}</option>
                    ))}
                  </select>
                ) : (
                  <input
                    className="botpanel-routine-input"
                    value={channel}
                    onChange={(e) => update({ channel: e.target.value })}
                    placeholder={t("botPanel.routine.channelPlaceholder")}
                    disabled={busy}
                    aria-label={t("botPanel.routine.channelLabel")}
                  />
                )}
              </div>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.chatIdLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={chatId}
                  onChange={(e) => update({ chatId: e.target.value })}
                  placeholder={t("botPanel.routine.chatIdPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.senderLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={sender}
                  onChange={(e) => update({ sender: e.target.value })}
                  placeholder={t("botPanel.routine.senderPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.keywordLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={keyword}
                  onChange={(e) => update({ keyword: e.target.value })}
                  placeholder={t("botPanel.routine.keywordPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={allowBotMessages}
                  onChange={(e) => update({ allowBotMessages: e.target.checked })}
                  disabled={busy}
                />
                <span>{t("botPanel.routine.allowBotMessages")}</span>
              </label>
            </>
          )}

          {triggerKind === "webhook" && (
            <p className="botpanel-note">{t("botPanel.routine.webhookExplainer")}</p>
          )}

          {triggerKind === "email" && (
            <>
              <p className="botpanel-note">{t("botPanel.routine.emailExplainer")}</p>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.emailAccountLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={emailAccount}
                  onChange={(e) => update({ emailAccount: e.target.value })}
                  placeholder={t("botPanel.routine.emailAccountPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.emailFromLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={emailFrom}
                  onChange={(e) => update({ emailFrom: e.target.value })}
                  placeholder={t("botPanel.routine.emailFromPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.emailSubjectLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={emailSubject}
                  onChange={(e) => update({ emailSubject: e.target.value })}
                  placeholder={t("botPanel.routine.emailSubjectPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={allowBotMessages}
                  onChange={(e) => update({ allowBotMessages: e.target.checked })}
                  disabled={busy}
                />
                <span>{t("botPanel.routine.allowBotMessages")}</span>
              </label>
            </>
          )}

          {triggerKind === "web_change" && (
            <>
              <p className="botpanel-note">{t("botPanel.routine.webChangeExplainer")}</p>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.webUrlLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={webUrl}
                  onChange={(e) => update({ webUrl: e.target.value })}
                  placeholder={t("botPanel.routine.webUrlPlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={webOnlyMain}
                  onChange={(e) => update({ webOnlyMain: e.target.checked })}
                  disabled={busy}
                />
                <span>{t("botPanel.routine.webOnlyMainLabel")}</span>
              </label>
            </>
          )}

          {triggerKind === "location" && (
            <>
              <p className="botpanel-note">{t("botPanel.routine.locationExplainer")}</p>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationPlaceLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  value={locationPlaceName}
                  onChange={(e) => update({ locationPlaceName: e.target.value })}
                  placeholder={t("botPanel.routine.locationPlacePlaceholder")}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationLatLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  type="number"
                  step="any"
                  min={-90}
                  max={90}
                  value={locationLat}
                  onChange={(e) => update({ locationLat: e.target.value })}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationLonLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  type="number"
                  step="any"
                  min={-180}
                  max={180}
                  value={locationLon}
                  onChange={(e) => update({ locationLon: e.target.value })}
                  disabled={busy}
                />
              </label>
              <label className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationRadiusLabel")}</span>
                <input
                  className="botpanel-routine-input"
                  type="number"
                  min={50}
                  max={50000}
                  step={10}
                  value={locationRadiusM}
                  onChange={(e) => update({ locationRadiusM: e.target.value })}
                  disabled={busy}
                />
              </label>
              <div className="botpanel-field">
                <span className="botpanel-field-label">{t("botPanel.routine.locationOnLabel")}</span>
                <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.locationOnLabel")}>
                  {(
                    [
                      ["arrive", "botPanel.routine.locationOnArrive"],
                      ["leave", "botPanel.routine.locationOnLeave"],
                    ] as Array<[LocationOn, string]>
                  ).map(([on, key]) => (
                    <button
                      key={on}
                      type="button"
                      className={`botpanel-preset-chip${locationOn === on ? " is-active" : ""}`}
                      aria-pressed={locationOn === on}
                      disabled={busy}
                      onClick={() => update({ locationOn: on })}
                    >
                      {t(key)}
                    </button>
                  ))}
                </div>
              </div>
              <div className="botpanel-field">
                <button
                  type="button"
                  className="botpanel-ghost-btn"
                  disabled={busy}
                  onClick={() => void fillCurrentLocation()}
                >
                  {t("botPanel.routine.locationUseCurrent")}
                </button>
                {locationFixUnavailable && (
                  <span className="botpanel-field-hint">
                    {t("botPanel.routine.locationUseCurrentUnavailable")}
                  </span>
                )}
              </div>
              {showLocationInvalid && (
                <p className="botpanel-form-error" role="alert">
                  {t("botPanel.routine.locationInvalid")}
                </p>
              )}
            </>
          )}

          {triggerKind !== "schedule" && (
            <div className="botpanel-field">
              <span className="botpanel-field-label">{t("botPanel.admission.modeLabel")}</span>
              <AcceptModeControl value={acceptMode} onChange={(acceptMode) => update({ acceptMode })} disabled={busy} />
              <span className="botpanel-field-hint">{t("botPanel.admission.modeHint")}</span>
            </div>
          )}

          {(triggerKind === "schedule" || triggerKind === "web_change") && (
          <div className="botpanel-field">
            <span className="botpanel-field-label">{t(triggerKind === "web_change" ? "botPanel.routine.checkIntervalLabel" : "botPanel.routine.scheduleLabel")}</span>
            <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.scheduleLabel")}>
              {(
                [
                  ["daily", "botPanel.routine.presetDaily"],
                  ["weekdays", "botPanel.routine.presetWeekdays"],
                  ["weekly", "botPanel.routine.presetWeekly"],
                  ["every", "botPanel.routine.presetEvery"],
                ] as Array<[RoutinePreset, string]>
              ).map(([p, key]) => (
                <button
                  key={p}
                  type="button"
                  className={`botpanel-preset-chip${preset === p ? " is-active" : ""}`}
                  aria-pressed={preset === p}
                  disabled={busy}
                  onClick={() => update({ preset: p })}
                >
                  {t(key)}
                </button>
              ))}
            </div>
            {preset === "weekly" && (
              <div className="botpanel-preset-row" role="group" aria-label={t("botPanel.routine.presetWeekly")}>
                {[1, 2, 3, 4, 5, 6, 7].map((d) => (
                  <button
                    key={d}
                    type="button"
                    className={`botpanel-preset-chip${weekdaySel.includes(d) ? " is-active" : ""}`}
                    aria-pressed={weekdaySel.includes(d)}
                    disabled={busy}
                    onClick={() => toggleDay(d)}
                  >
                    {t(`bot.routines.day${d}`)}
                  </button>
                ))}
              </div>
            )}
            {preset !== "every" ? (
              <input
                type="time"
                className="botpanel-routine-input botpanel-routine-time"
                value={time}
                onChange={(e) => update({ time: e.target.value })}
                disabled={busy}
                aria-label={t("botPanel.routine.scheduleLabel")}
              />
            ) : (
              <>
                <input
                  type="number"
                  className="botpanel-routine-input botpanel-routine-time"
                  value={minutes}
                  min={5}
                  step={1}
                  onChange={(e) => update({ minutes: e.target.value })}
                  disabled={busy}
                  aria-label={t("botPanel.routine.minutesLabel")}
                />
                <span className="botpanel-field-hint">{t("botPanel.routine.minutesLabel")}</span>
              </>
            )}
          </div>
          )}

          <label className="botpanel-field">
            <span className="botpanel-field-label">{t("botPanel.routine.promptLabel")}</span>
            <textarea
              className="botpanel-routine-textarea"
              value={prompt}
              onChange={(e) => update({ prompt: e.target.value })}
              placeholder={t("botPanel.routine.promptPlaceholder")}
              rows={3}
              disabled={busy}
            />
          </label>

          {formError && (
            <p className="botpanel-form-error" role="alert">
              {formError}
            </p>
          )}

          <div className="botpanel-form-actions">
            <button
              type="submit"
              className="botpanel-pill-btn botpanel-form-save"
              disabled={!canSubmit}
            >
              {busy ? t("common.loading") : t("common.save")}
            </button>
            <button
              type="button"
              className="botpanel-ghost-btn"
              disabled={busy}
              onClick={() => showForm(false)}
            >
              {t("common.cancel")}
            </button>
          </div>
        </form>
      ) : (
        <>
          <button
            type="button"
            className="botpanel-pill-btn botpanel-create-routine-btn"
            onClick={() => showForm(true)}
          >
            <Plus size={14} aria-hidden="true" />
            {t("botPanel.routine.createButton")}
          </button>
          {isPrimary && (
            <button
              type="button"
              className="botpanel-pill-btn botpanel-digest-routine-btn"
              onClick={openDigestForm}
            >
              <Newspaper size={14} aria-hidden="true" />
              {t("botPanel.routine.digestButton")}
            </button>
          )}
          {created && (
            <p className="botpanel-routine-created">
              <Check size={13} aria-hidden="true" />
              {t("botPanel.routine.created")}
            </p>
          )}
        </>
      )}

      {webhookCreated && (
        <div className="botpanel-webhook-created">
          <div className="botpanel-webhook-head">
            <span className="botpanel-field-label">{t("botPanel.routine.badgeWebhook")}</span>
            <button
              type="button"
              className="botpanel-copy-btn"
              aria-label={t("common.close")}
              onClick={() => setWebhookCreated(null)}
            >
              <X size={13} aria-hidden="true" />
            </button>
          </div>
          <div className="botpanel-webhook-row">
            <span className="botpanel-field-label">{t("botPanel.routine.webhookUrlLabel")}</span>
            <span className="botpanel-webhook-value">{webhookCreated.url}</span>
            <CopyButton text={webhookCreated.url} label={t("botPanel.routine.webhookUrlLabel")} />
          </div>
          <div className="botpanel-webhook-row">
            <span className="botpanel-field-label">
              {t("botPanel.routine.webhookHeaderLabel")}: X-Dias-Webhook-Secret
            </span>
          </div>
          <div className="botpanel-webhook-row">
            <span className="botpanel-field-label">{t("botPanel.routine.webhookSecretLabel")}</span>
            <span className="botpanel-webhook-value">{webhookCreated.secret}</span>
            <CopyButton text={webhookCreated.secret} label={t("botPanel.routine.webhookSecretLabel")} />
          </div>
          <p className="botpanel-note">{t("botPanel.routine.webhookSecretOnce")}</p>
        </div>
      )}
    </>
  );
}
