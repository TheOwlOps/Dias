/**
 * LoginFlowRenderer (BBP P6) — the generic renderer for the unified
 * login flows served by GET /api/channels/login-flows.
 *
 * ADDITIONAL path only (Amendment A): the bespoke connect panels
 * (ChannelConnectDialog, ZaloPersonalConnect, WhatsAppPersonalConnect,
 * FacebookPersonalConnect, EmailLoginForm, the OAuth components) are
 * untouched and keep working beside this renderer.
 *
 * There are NO per-channel branches here: every channel difference
 * lives in the flow JSON (step kinds, fields, i18n keys, links). The
 * single exception is mandated by the P6 contract itself: when a
 * facebook-personal flow reaches "connected", the stored config is
 * created once via POST /api/channels/facebook-personal/setup.
 *
 * Honesty rules: a display_and_wait step with no display payload shows
 * a waiting message — never a fabricated QR; polling follows design
 * §6.3 (step's poll_interval_ms, default 2s; 5-minute cap, then a
 * timeout state with Retry). No bouncing animations.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { CheckCircle2, ExternalLink, Loader2, X } from "lucide-react";
import * as QRCode from "qrcode";
import {
  getLoginStatus,
  importFacebookCookies,
  pollLoginStatus,
  setupFacebookPersonal,
  submitLoginStep,
  LOGIN_POLL_INTERVAL_MS,
  type CookiesImportStep,
  type DisplayAndWaitStep,
  type ExternalInstructionsStep,
  type LoginFlow,
  type LoginStatus,
  type RiskAckStep,
  type UserInputStep,
  type VerifyStep,
} from "../lib/loginFlows";
import { useLanguage } from "../lib/language";

export interface LoginFlowRendererProps {
  channelId: string;
  displayName: string;
  flows: LoginFlow[];
  onClose(): void;
  onChanged(): void;
}

const btnCls =
  "inline-flex items-center justify-center gap-1.5 rounded-full bg-[var(--accent)] px-4 py-2 text-sm font-semibold text-[var(--accent-fg)] transition hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40";
const ghostBtnCls =
  "inline-flex items-center justify-center gap-1.5 rounded-full border border-[var(--border)] px-4 py-2 text-sm font-medium text-[var(--text)] transition hover:bg-[var(--surface-2)] disabled:cursor-not-allowed disabled:opacity-40";
const inputCls =
  "w-full rounded-xl border border-[var(--border)] bg-[var(--surface-2)] px-3 py-2 text-sm text-[var(--text)] outline-none placeholder:text-[var(--muted)] disabled:opacity-50";

type Translate = (key: string, params?: Record<string, string | number>) => string;

/* ---------------- QR text rendering ------------------------------------- */

/** Render a qr_text payload as a real QR (SVG via the qrcode package). */
export function QrTextImage({ value }: { value: string }) {
  const [svg, setSvg] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    QRCode.toString(value, { type: "svg", margin: 1, width: 220 })
      .then((s) => { if (!cancelled) setSvg(s); })
      .catch(() => { if (!cancelled) setSvg(null); });
    return () => { cancelled = true; };
  }, [value]);
  if (svg === null) {
    // Fallback: the raw payload, copyable — never a fake QR image.
    return (
      <pre className="max-w-full whitespace-pre-wrap break-all rounded-xl border border-[var(--border)] bg-[var(--surface-2)] p-3 font-mono text-xs text-[var(--text)]">
        {value}
      </pre>
    );
  }
  return (
    <div
      data-testid="qr-text-svg"
      className="inline-block rounded-xl bg-white p-2 [&>svg]:block"
      dangerouslySetInnerHTML={{ __html: svg }}
    />
  );
}

/* ---------------- Step: user_input --------------------------------------- */

export function UserInputStepView({
  channelId,
  flowId,
  step,
  onAdvance,
}: {
  channelId: string;
  flowId: string;
  step: UserInputStep;
  onAdvance(): void;
}) {
  const { t } = useLanguage();
  const [value, setValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    if (step.required && value.trim() === "") {
      setError(t("loginFlow.ui.required"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const res = await submitLoginStep(channelId, {
        flow_id: flowId,
        step_kind: "user_input",
        field: step.field,
        values: { [step.field]: value },
      });
      if (res.ok) {
        onAdvance();
      } else {
        setError(res.detail ?? t("loginFlow.ui.errorGeneric"));
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : t("loginFlow.ui.errorGeneric"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      onSubmit={(e) => { e.preventDefault(); void submit(); }}
      className="space-y-3"
    >
      <label className="block">
        <span className="text-sm font-medium text-[var(--text)]">{t(step.label_i18n)}</span>
        {step.help_i18n && (
          <span className="mt-0.5 block text-xs text-[var(--muted)]">{t(step.help_i18n)}</span>
        )}
        <input
          type={step.input === "secret" ? "password" : "text"}
          autoComplete="off"
          spellCheck={false}
          value={value}
          disabled={busy}
          onChange={(e) => setValue(e.target.value)}
          className={`mt-1.5 ${inputCls}`}
          aria-label={t(step.label_i18n)}
        />
      </label>
      {error && (
        <p role="alert" className="rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
          {error}
        </p>
      )}
      <div className="flex justify-end">
        <button type="submit" disabled={busy} className={btnCls}>
          {busy && <Loader2 className="h-4 w-4 animate-spin" />}
          {t("loginFlow.ui.submit")}
        </button>
      </div>
    </form>
  );
}

/* ---------------- Step: external_instructions ---------------------------- */

export function ExternalInstructionsStepView({
  step,
  onAdvance,
}: {
  step: ExternalInstructionsStep;
  onAdvance(): void;
}) {
  const { t } = useLanguage();
  return (
    <div className="space-y-3">
      <ol className="list-decimal space-y-1.5 pl-5 text-sm leading-relaxed text-[var(--text)]">
        {step.steps_i18n.map((key) => (
          <li key={key}>{t(key)}</li>
        ))}
      </ol>
      {step.links.length > 0 && (
        <div className="flex flex-wrap gap-2">
          {step.links.map((link) => (
            <a
              key={link.url}
              href={link.url}
              target="_blank"
              rel="noreferrer"
              className="inline-flex items-center gap-1 text-sm font-medium text-[var(--accent)] underline"
            >
              {t(link.label_i18n)}
              <ExternalLink className="h-3.5 w-3.5" aria-hidden="true" />
            </a>
          ))}
        </div>
      )}
      <div className="flex justify-end">
        <button type="button" onClick={onAdvance} className={btnCls}>
          {t("loginFlow.ui.doneThis")}
        </button>
      </div>
    </div>
  );
}

/* ---------------- Step: risk_ack ----------------------------------------- */

export function RiskAckStepView({
  channelId,
  flowId,
  step,
  onAdvance,
}: {
  channelId: string;
  flowId: string;
  step: RiskAckStep;
  onAdvance(): void;
}) {
  const { t } = useLanguage();
  const [checked, setChecked] = useState(false);
  const [preAcked, setPreAcked] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // On mount (i.e. when this step / flow opens) ask the backend whether
  // the risk was already acknowledged; if so the step is pre-completed.
  useEffect(() => {
    let cancelled = false;
    getLoginStatus(channelId)
      .then((s) => { if (!cancelled && s.risk_acknowledged) setPreAcked(true); })
      .catch(() => { /* not pre-acked — the normal checkbox path applies */ });
    return () => { cancelled = true; };
  }, [channelId]);

  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      const res = await submitLoginStep(channelId, {
        flow_id: flowId,
        step_kind: "risk_ack",
        values: { acknowledged: true },
      });
      if (res.ok) onAdvance();
      else setError(res.detail ?? t("loginFlow.ui.errorGeneric"));
    } catch (e) {
      setError(e instanceof Error ? e.message : t("loginFlow.ui.errorGeneric"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <h3 className="text-sm font-semibold text-[var(--text)]">{t(step.label_i18n)}</h3>
      <p className="text-sm leading-relaxed text-[var(--muted)]">{t(step.help_i18n)}</p>
      {preAcked ? (
        <>
          <p className="flex items-center gap-1.5 text-sm text-[var(--text)]">
            <CheckCircle2 className="h-4 w-4 text-emerald-500" aria-hidden="true" />
            {t("loginFlow.ui.ackRecorded")}
          </p>
          <div className="flex justify-end">
            <button type="button" onClick={onAdvance} className={btnCls}>
              {t("loginFlow.ui.ackContinue")}
            </button>
          </div>
        </>
      ) : (
        <>
          <label className="flex cursor-pointer items-start gap-2 text-sm text-[var(--text)]">
            <input
              type="checkbox"
              checked={checked}
              onChange={(e) => setChecked(e.target.checked)}
              className="mt-0.5"
            />
            {t(step.checkbox_i18n)}
          </label>
          {error && (
            <p role="alert" className="rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
              {error}
            </p>
          )}
          <div className="flex justify-end">
            <button
              type="button"
              disabled={!checked || busy}
              onClick={() => void submit()}
              className={btnCls}
            >
              {busy && <Loader2 className="h-4 w-4 animate-spin" />}
              {t("loginFlow.ui.ackContinue")}
            </button>
          </div>
        </>
      )}
    </div>
  );
}

/* ---------------- Step: display_and_wait --------------------------------- */

export function DisplayAndWaitStepView({
  channelId,
  step,
  onConnected,
}: {
  channelId: string;
  step: DisplayAndWaitStep;
  onConnected(): void;
}) {
  const { t } = useLanguage();
  const [status, setStatus] = useState<LoginStatus | null>(null);
  const [timedOut, setTimedOut] = useState(false);
  const [retryNonce, setRetryNonce] = useState(0);
  const connectedRef = useRef(false);

  useEffect(() => {
    connectedRef.current = false;
    setTimedOut(false);
    let cancelled = false;
    void pollLoginStatus(channelId, {
      intervalMs: step.poll_interval_ms ?? LOGIN_POLL_INTERVAL_MS,
      fetchStatus: getLoginStatus,
      onStatus: (s) => { if (!cancelled) setStatus(s); },
    }).then((outcome) => {
      if (cancelled) return;
      if (outcome === "connected") {
        if (!connectedRef.current) {
          connectedRef.current = true;
          onConnected();
        }
      } else {
        setTimedOut(true);
      }
    });
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [channelId, step, retryNonce]);

  if (timedOut) {
    return (
      <div className="space-y-3">
        <p role="alert" className="text-sm text-[var(--text)]">{t("loginFlow.ui.timeout")}</p>
        <div className="flex justify-end">
          <button type="button" onClick={() => setRetryNonce((n) => n + 1)} className={btnCls}>
            {t("loginFlow.ui.retry")}
          </button>
        </div>
      </div>
    );
  }

  const display = status?.display ?? null;
  return (
    <div className="space-y-3">
      {display?.kind === "qr_png" && (
        <div className="flex justify-center">
          <img
            src={display.asset_url}
            alt={t("loginFlow.qrTitle")}
            className="max-h-[260px] rounded-xl bg-white p-2"
          />
        </div>
      )}
      {display?.kind === "qr_text" && (
        <div className="flex justify-center">
          <QrTextImage value={display.value} />
        </div>
      )}
      {display?.kind === "invite_url" && (
        <label className="block">
          <span className="text-sm font-medium text-[var(--text)]">{t("loginFlow.ui.inviteLabel")}</span>
          <span className="mt-1.5 flex gap-2">
            <input readOnly value={display.value} className={inputCls} aria-label={t("loginFlow.ui.inviteLabel")} />
            <a href={display.value} target="_blank" rel="noreferrer" className={ghostBtnCls}>
              {t("loginFlow.ui.openLink")}
            </a>
          </span>
        </label>
      )}
      {step.display === "code" && status?.detail && status.state !== "error" && (
        // The status detail is prose (e.g. the bridge's login_state),
        // never a pairing code: the server emits codes only as a
        // typed display payload, and none exists for this step today.
        // Render it as ordinary text, not as a code (reviewer note).
        <p className="text-sm text-[var(--muted)]">{status.detail}</p>
      )}
      {!display && (
        <p className="flex items-center gap-2 text-sm text-[var(--muted)]">
          <Loader2 className="h-4 w-4 animate-spin" aria-hidden="true" />
          {step.display === "qr_png" || step.display === "qr_text"
            ? t("loginFlow.ui.waitingQr")
            : t("loginFlow.ui.waitingGeneric")}
        </p>
      )}
      {display && step.display !== "code" && (
        <p className="text-sm text-[var(--muted)]">{t("loginFlow.ui.waitingGeneric")}</p>
      )}
      {status?.state === "error" && status.detail && (
        <p role="alert" className="rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
          {status.detail}
        </p>
      )}
    </div>
  );
}

/* ---------------- Step: cookies_import ----------------------------------- */

export function CookiesImportStepView({
  step,
  onAdvance,
}: {
  step: CookiesImportStep;
  onAdvance(): void;
}) {
  const { t } = useLanguage();
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  if (step.server_action === "unavailable") {
    // Honest dead end — no dead form when the bridge cannot import.
    return (
      <p role="alert" className="text-sm leading-relaxed text-[var(--text)]">
        {t(step.unavailable_reason_i18n ?? "loginFlow.cookiesUnavailable")}
      </p>
    );
  }

  const onFile = async (file: File | undefined) => {
    if (!file) return;
    try {
      setText(await file.text());
    } catch {
      setError(t("loginFlow.ui.errorGeneric"));
    }
  };

  const submit = async () => {
    if (text.trim() === "") {
      setError(t("loginFlow.ui.required"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const res = await importFacebookCookies(text);
      if (res.state === "imported") {
        onAdvance();
      } else {
        setError(res.detail ?? t("loginFlow.ui.errorGeneric"));
      }
    } catch (e) {
      setError(e instanceof Error ? e.message : t("loginFlow.ui.errorGeneric"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <p className="text-sm leading-relaxed text-[var(--muted)]">{t(step.hint_i18n)}</p>
      {step.required_cookies.length > 0 && (
        <p className="font-mono text-xs text-[var(--muted)]">{step.required_cookies.join(", ")}</p>
      )}
      <label className="block">
        <span className="text-sm font-medium text-[var(--text)]">{t("loginFlow.ui.pasteLabel")}</span>
        <textarea
          value={text}
          disabled={busy}
          onChange={(e) => setText(e.target.value)}
          rows={5}
          spellCheck={false}
          className={`mt-1.5 ${inputCls} font-mono`}
          aria-label={t("loginFlow.ui.pasteLabel")}
        />
      </label>
      <label className={ghostBtnCls}>
        {t("loginFlow.ui.fileButton")}
        <input
          type="file"
          className="hidden"
          onChange={(e) => void onFile(e.target.files?.[0])}
        />
      </label>
      {error && (
        <p role="alert" className="rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
          {error}
        </p>
      )}
      <div className="flex justify-end">
        <button type="button" disabled={busy} onClick={() => void submit()} className={btnCls}>
          {busy && <Loader2 className="h-4 w-4 animate-spin" />}
          {busy ? t("loginFlow.ui.importing") : t("loginFlow.ui.submit")}
        </button>
      </div>
    </div>
  );
}

/* ---------------- Step: verify ------------------------------------------- */

export function VerifyStepView({
  channelId,
  onConnected,
}: {
  channelId: string;
  step: VerifyStep;
  onConnected(): void;
}) {
  const { t } = useLanguage();
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<string | null>(null);

  const check = async () => {
    setBusy(true);
    setNote(null);
    try {
      const s = await getLoginStatus(channelId);
      if (s.state === "connected") onConnected();
      else setNote(s.detail ?? t("loginFlow.ui.notYet"));
    } catch (e) {
      setNote(e instanceof Error ? e.message : t("loginFlow.ui.errorGeneric"));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="space-y-3">
      <p className="text-sm text-[var(--muted)]">{t("loginFlow.ui.waitingGeneric")}</p>
      {note && (
        <p role="status" className="text-sm text-[var(--text)]">{note}</p>
      )}
      <div className="flex justify-end">
        <button type="button" disabled={busy} onClick={() => void check()} className={btnCls}>
          {busy && <Loader2 className="h-4 w-4 animate-spin" />}
          {t("loginFlow.ui.checkNow")}
        </button>
      </div>
    </div>
  );
}

/* ---------------- Main renderer ------------------------------------------ */

export function LoginFlowRenderer({
  channelId,
  displayName,
  flows,
  onClose,
  onChanged,
}: LoginFlowRendererProps) {
  const { t }: { t: Translate } = useLanguage();
  const [selectedFlowId, setSelectedFlowId] = useState<string | null>(
    flows.length === 1 ? flows[0].id : null,
  );
  const [stepIndex, setStepIndex] = useState(0);
  const [completed, setCompleted] = useState(false);
  const [setupError, setSetupError] = useState<string | null>(null);
  const completedRef = useRef(false);
  const setupCalledRef = useRef(false);

  const flow: LoginFlow | undefined = flows.find((f) => f.id === selectedFlowId);

  const complete = useCallback(() => {
    if (completedRef.current) return;
    completedRef.current = true;
    setCompleted(true);
    onChanged();
    // Contract-mandated bootstrap: a connected facebook-personal flow
    // creates its stored config exactly once, replacing the old
    // risk-ack bootstrap detour for UI users. A failure here is shown
    // inline but does not undo the connected state.
    if (channelId === "facebook-personal" && !setupCalledRef.current) {
      setupCalledRef.current = true;
      setupFacebookPersonal(null, false).catch((e: unknown) => {
        setSetupError(
          t("loginFlow.ui.facebookSetupFailed", {
            error: e instanceof Error ? e.message : String(e),
          }),
        );
      });
    }
  }, [channelId, onChanged, t]);

  const advance = useCallback(() => {
    if (!flow) return;
    if (stepIndex + 1 >= flow.steps.length) complete();
    else setStepIndex(stepIndex + 1);
  }, [flow, stepIndex, complete]);

  const chooseFlow = (f: LoginFlow) => {
    setSelectedFlowId(f.id);
    setStepIndex(0);
  };

  const step = flow?.steps[stepIndex];

  return (
    <div
      className="fixed inset-0 z-[60] flex items-stretch justify-center bg-black/70 p-4 sm:items-center"
      role="dialog"
      aria-modal="true"
      aria-label={t("loginFlow.ui.title", { name: displayName })}
      onClick={onClose}
    >
      <div
        className="flex max-h-full w-full max-w-[560px] flex-col overflow-hidden rounded-[var(--radius-modal)] border border-[var(--border)] bg-[var(--surface)] shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <header className="flex items-center gap-2.5 px-6 pt-5 pb-3">
          <h2 className="min-w-0 flex-1 truncate text-base font-semibold text-[var(--text)]">
            {t("loginFlow.ui.title", { name: displayName })}
          </h2>
          <button
            type="button"
            onClick={onClose}
            aria-label={t("loginFlow.ui.close")}
            className="rounded-full p-1.5 text-[var(--muted)] transition hover:bg-[var(--surface-2)] hover:text-[var(--text)]"
          >
            <X className="h-5 w-5" />
          </button>
        </header>

        <div className="min-h-0 flex-1 overflow-y-auto px-6 pb-4">
          {completed ? (
            <div className="space-y-3">
              <p className="flex items-center gap-2 text-sm font-medium text-[var(--text)]">
                <CheckCircle2 className="h-5 w-5 text-emerald-500" aria-hidden="true" />
                {t("loginFlow.ui.connected")}
              </p>
              {setupError && (
                <p role="alert" className="rounded-xl bg-red-500/10 px-3.5 py-2.5 text-[13px] text-red-300">
                  {setupError}
                </p>
              )}
            </div>
          ) : !flow ? (
            <div className="space-y-2">
              <p className="text-sm text-[var(--muted)]">{t("loginFlow.ui.chooseFlow")}</p>
              {flows.map((f) => (
                <button
                  key={f.id}
                  type="button"
                  onClick={() => chooseFlow(f)}
                  className={`${ghostBtnCls} w-full`}
                >
                  {t(f.label_i18n)}
                </button>
              ))}
            </div>
          ) : !step ? null : step.kind === "user_input" ? (
            <UserInputStepView
              key={`${flow.id}-${stepIndex}`}
              channelId={channelId}
              flowId={flow.id}
              step={step}
              onAdvance={advance}
            />
          ) : step.kind === "external_instructions" ? (
            <ExternalInstructionsStepView
              key={`${flow.id}-${stepIndex}`}
              step={step}
              onAdvance={advance}
            />
          ) : step.kind === "risk_ack" ? (
            <RiskAckStepView
              key={`${flow.id}-${stepIndex}`}
              channelId={channelId}
              flowId={flow.id}
              step={step}
              onAdvance={advance}
            />
          ) : step.kind === "display_and_wait" ? (
            <DisplayAndWaitStepView
              key={`${flow.id}-${stepIndex}`}
              channelId={channelId}
              step={step}
              onConnected={complete}
            />
          ) : step.kind === "cookies_import" ? (
            <CookiesImportStepView
              key={`${flow.id}-${stepIndex}`}
              step={step}
              onAdvance={advance}
            />
          ) : (
            <VerifyStepView
              key={`${flow.id}-${stepIndex}`}
              channelId={channelId}
              step={step}
              onConnected={complete}
            />
          )}
        </div>

        <footer className="flex items-center justify-end gap-2 px-6 pb-5 pt-2">
          <button type="button" onClick={onClose} className={ghostBtnCls}>
            {completed ? t("loginFlow.ui.close") : t("common.cancel")}
          </button>
        </footer>
      </div>
    </div>
  );
}

export default LoginFlowRenderer;
