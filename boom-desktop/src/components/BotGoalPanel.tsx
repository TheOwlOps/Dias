import { useCallback, useEffect, useState } from "react";
import { FileText, Flag, Hourglass, ListChecks, Play, Target } from "lucide-react";
import {
  cancelGoalRun,
  dropBotGoal,
  getBotGoal,
  getBotGoalRunner,
  getBotLongRuns,
  getBotPlanGate,
  getBotShiftReports,
  putBotGoalRunner,
  setBotGoalNotes,
  setBotGoalPaused,
  setBotPlanGate,
  startBotLongRun,
  stopLongRun,
  type BotGoal,
  type GoalRunnerView,
  type LongRun,
  type ShiftReport,
  type ShiftReportParkKind,
} from "../lib/api";
import { formatFullTime } from "../lib/formatTime";
import { useLanguage } from "../lib/language";

/**
 * Goal panel (P6): the owner's window onto a bot's durable goal
 * and the machinery that pursues it —
 *
 * - the goal itself: steps with their evidence pointers (P4),
 *   the owner's notes (editable), pause / resume / drop;
 * - the Goal Runner switchboard (P1): per-bot toggle (default
 *   OFF), daily turn + token budgets, quiet hours, today's
 *   accounting, the current pause episode, the last run. The
 *   runner only works while Boom is running on this machine —
 *   the note under the toggle says so, plainly;
 * - the plan-approval gate switch (P3): default OFF; when ON,
 *   multi-step turns wait for the owner's plan decision;
 * - work-until-done (P2): assign one task with a 60–120 minute
 *   budget; runs show their end-of-run report here and in the
 *   Tasks feed.
 * - shift reports: the durable end-of-run report of every
 *   autonomous shift (Goal Runner or work-until-done) — steps
 *   closed/open with evidence, items parked waiting on the
 *   owner, denials, and the token accounting.
 *
 * The section owns its state like BotInitiative; every action
 * keeps the previous state when its call fails.
 */
export function BotGoalPanel({ botId }: { botId: string }) {
  const { t } = useLanguage();
  const [goal, setGoal] = useState<BotGoal | null>(null);
  const [goalLoaded, setGoalLoaded] = useState(false);
  const [runner, setRunner] = useState<GoalRunnerView | null>(null);
  const [gateOn, setGateOn] = useState<boolean | null>(null);
  const [runs, setRuns] = useState<LongRun[]>([]);
  const [shiftReports, setShiftReports] = useState<ShiftReport[] | null>(null);
  const [expandedReportId, setExpandedReportId] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [confirmDrop, setConfirmDrop] = useState(false);
  const [notesDraft, setNotesDraft] = useState<string | null>(null);
  const [turnBudget, setTurnBudget] = useState("");
  const [tokenBudget, setTokenBudget] = useState("");
  const [quietStart, setQuietStart] = useState("");
  const [quietEnd, setQuietEnd] = useState("");
  const [taskDraft, setTaskDraft] = useState("");
  const [taskBudget, setTaskBudget] = useState(90);
  const [taskError, setTaskError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    const [g, r, gate, lr, sr] = await Promise.allSettled([
      getBotGoal(botId),
      getBotGoalRunner(botId),
      getBotPlanGate(botId),
      getBotLongRuns(botId),
      getBotShiftReports(botId),
    ]);
    if (g.status === "fulfilled") {
      setGoal(g.value);
      setGoalLoaded(true);
    }
    if (r.status === "fulfilled") {
      setRunner(r.value);
      setTurnBudget(String(r.value.config.daily_turn_budget));
      setTokenBudget(String(r.value.config.daily_token_budget));
      setQuietStart(r.value.config.quiet_start ?? "");
      setQuietEnd(r.value.config.quiet_end ?? "");
    }
    if (gate.status === "fulfilled") setGateOn(gate.value.enabled);
    if (lr.status === "fulfilled") setRuns(lr.value);
    if (sr.status === "fulfilled") setShiftReports(sr.value);
  }, [botId]);

  // Re-seed everything when the panel switches bots.
  useEffect(() => {
    setGoal(null);
    setGoalLoaded(false);
    setRunner(null);
    setGateOn(null);
    setRuns([]);
    setShiftReports(null);
    setExpandedReportId(null);
    setNotesDraft(null);
    setConfirmDrop(false);
    setTaskError(null);
    void refresh();
  }, [refresh]);

  // While anything runs, keep the statuses fresh.
  const anythingRunning =
    runs.some((r) => r.status === "running") ||
    runner?.last_run?.status === "running";
  useEffect(() => {
    if (!anythingRunning) return;
    const id = setInterval(() => void refresh(), 4000);
    return () => clearInterval(id);
  }, [anythingRunning, refresh]);

  const act = async (key: string, fn: () => Promise<void>) => {
    setBusy(key);
    try {
      await fn();
    } catch {
      // Keep prior state; the controls snap back on refresh.
    } finally {
      setBusy(null);
      void refresh();
    }
  };

  const goalStatusChip =
    goal === null
      ? null
      : goal.status === "paused"
        ? t("botPanel.goal.statusPaused")
        : t("botPanel.goal.statusActive");

  const parkKindLabel = (kind: ShiftReportParkKind): string =>
    kind === "payment"
      ? t("botPanel.parks.kindPayment")
      : kind === "challenge"
        ? t("botPanel.parks.kindChallenge")
        : kind === "question"
          ? t("botPanel.parks.kindQuestion")
          : t("botPanel.parks.kindPlan");

  return (
    <>
      <div className="botpanel-section" data-testid="bot-goal">
        <h3 className="botpanel-section-title">
          <Target size={14} aria-hidden="true" />
          {t("botPanel.goal.title")}
        </h3>
        <div className="botpanel-card botpanel-card-padded">
          {!goalLoaded ? (
            <p className="botpanel-note">{t("botPanel.goal.loading")}</p>
          ) : goal === null ? (
            <p className="botpanel-note">{t("botPanel.goal.none")}</p>
          ) : (
            <>
              <div className="botpanel-row">
                <strong>{goal.title}</strong>
                <span className="botpanel-pill">{goalStatusChip}</span>
                <span className="botpanel-note">
                  {t("botPanel.goal.progress", {
                    done: goal.steps_done,
                    total: goal.steps_total,
                  })}
                </span>
              </div>
              {goal.detail !== "" && <p className="botpanel-note">{goal.detail}</p>}
              <ol className="botpanel-goal-steps">
                {goal.steps.map((s) => (
                  <li key={s.n}>
                    <span aria-hidden="true">{s.done ? "✓" : "○"}</span>{" "}
                    <span>{s.text}</span>
                    {s.evidence !== null && (
                      <span className="botpanel-note">
                        {" "}
                        — {t("botPanel.goal.evidence")}: {s.evidence}
                      </span>
                    )}
                  </li>
                ))}
              </ol>
              <label className="botpanel-field-label" htmlFor="goal-notes">
                {t("botPanel.goal.notes")}
              </label>
              <textarea
                id="goal-notes"
                className="botpanel-textarea"
                rows={3}
                value={notesDraft ?? goal.notes.map((n) => n.text).join("\n")}
                onChange={(e) => setNotesDraft(e.target.value)}
              />
              <div className="botpanel-row">
                <button
                  type="button"
                  className="botpanel-pill-btn"
                  disabled={busy !== null || notesDraft === null}
                  onClick={() =>
                    void act("notes", async () => {
                      const lines = (notesDraft ?? "")
                        .split("\n")
                        .map((l) => l.trim())
                        .filter((l) => l !== "");
                      const updated = await setBotGoalNotes(botId, lines);
                      setGoal(updated);
                      setNotesDraft(null);
                    })
                  }
                >
                  {t("botPanel.goal.saveNotes")}
                </button>
                <button
                  type="button"
                  className="botpanel-pill-btn"
                  disabled={busy !== null}
                  onClick={() =>
                    void act("pause", async () => {
                      const updated = await setBotGoalPaused(
                        botId,
                        goal.status !== "paused",
                      );
                      setGoal(updated);
                    })
                  }
                >
                  {goal.status === "paused"
                    ? t("botPanel.goal.resume")
                    : t("botPanel.goal.pause")}
                </button>
                {confirmDrop ? (
                  <>
                    <button
                      type="button"
                      className="botpanel-pill-btn"
                      disabled={busy !== null}
                      onClick={() =>
                        void act("drop", async () => {
                          await dropBotGoal(botId);
                          setGoal(null);
                          setConfirmDrop(false);
                        })
                      }
                    >
                      {t("botPanel.goal.dropConfirm")}
                    </button>
                    <button
                      type="button"
                      className="botpanel-pill-btn"
                      disabled={busy !== null}
                      onClick={() => setConfirmDrop(false)}
                    >
                      {t("botPanel.goal.dropCancel")}
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="botpanel-pill-btn"
                    disabled={busy !== null}
                    onClick={() => setConfirmDrop(true)}
                  >
                    {t("botPanel.goal.drop")}
                  </button>
                )}
              </div>
            </>
          )}
        </div>
      </div>

      <div className="botpanel-section" data-testid="bot-goal-runner">
        <h3 className="botpanel-section-title">
          <Flag size={14} aria-hidden="true" />
          {t("botPanel.goalRunner.title")}
        </h3>
        <div className="botpanel-card botpanel-card-padded">
          <p className="botpanel-note">{t("botPanel.goalRunner.note")}</p>
          {runner === null ? (
            <p className="botpanel-note">{t("botPanel.goal.loading")}</p>
          ) : (
            <>
              <label className="botpanel-checkbox-row">
                <input
                  type="checkbox"
                  checked={runner.config.enabled}
                  disabled={busy !== null}
                  onChange={(e) =>
                    void act("runner-toggle", async () => {
                      const view = await putBotGoalRunner(botId, {
                        enabled: e.target.checked,
                      });
                      setRunner(view);
                    })
                  }
                />
                <span>{t("botPanel.goalRunner.enable")}</span>
              </label>
              <div className="botpanel-row">
                <label className="botpanel-field">
                  <span className="botpanel-field-label">
                    {t("botPanel.goalRunner.turnBudget")}
                  </span>
                  <input
                    className="botpanel-input"
                    type="number"
                    min={1}
                    value={turnBudget}
                    onChange={(e) => setTurnBudget(e.target.value)}
                  />
                </label>
                <label className="botpanel-field">
                  <span className="botpanel-field-label">
                    {t("botPanel.goalRunner.tokenBudget")}
                  </span>
                  <input
                    className="botpanel-input"
                    type="number"
                    min={1000}
                    step={1000}
                    value={tokenBudget}
                    onChange={(e) => setTokenBudget(e.target.value)}
                  />
                </label>
              </div>
              <div className="botpanel-row">
                <label className="botpanel-field">
                  <span className="botpanel-field-label">
                    {t("botPanel.goalRunner.quietStart")}
                  </span>
                  <input
                    className="botpanel-input"
                    type="text"
                    placeholder="22:00"
                    value={quietStart}
                    onChange={(e) => setQuietStart(e.target.value)}
                  />
                </label>
                <label className="botpanel-field">
                  <span className="botpanel-field-label">
                    {t("botPanel.goalRunner.quietEnd")}
                  </span>
                  <input
                    className="botpanel-input"
                    type="text"
                    placeholder="07:00"
                    value={quietEnd}
                    onChange={(e) => setQuietEnd(e.target.value)}
                  />
                </label>
                <button
                  type="button"
                  className="botpanel-pill-btn"
                  disabled={busy !== null}
                  onClick={() =>
                    void act("runner-save", async () => {
                      const view = await putBotGoalRunner(botId, {
                        daily_turn_budget: Number(turnBudget) || undefined,
                        daily_token_budget: Number(tokenBudget) || undefined,
                        quiet_start: quietStart.trim() === "" ? null : quietStart.trim(),
                        quiet_end: quietEnd.trim() === "" ? null : quietEnd.trim(),
                      });
                      setRunner(view);
                    })
                  }
                >
                  {t("botPanel.goalRunner.save")}
                </button>
              </div>
              <p className="botpanel-note">
                {t("botPanel.goalRunner.today", {
                  turns: runner.turns_today,
                  tokens: runner.tokens_today,
                })}
              </p>
              {runner.pause !== null && (
                <p className="botpanel-note" role="status">
                  {runner.pause.reason === "payment"
                    ? t("botPanel.goalRunner.pausedPayment")
                    : runner.pause.reason === "challenge"
                      ? t("botPanel.goalRunner.pausedChallenge")
                      : t("botPanel.goalRunner.pausedBudget")}
                </p>
              )}
              {runner.last_run !== null && (
                <div className="botpanel-row">
                  <span className="botpanel-note">
                    {t("botPanel.goalRunner.lastRun", {
                      status: runner.last_run.status,
                    })}
                    {runner.last_run.outcome !== null
                      ? ` — ${runner.last_run.outcome}`
                      : ""}
                  </span>
                  {runner.last_run.status === "running" && (
                    <button
                      type="button"
                      className="botpanel-pill-btn"
                      disabled={busy !== null}
                      onClick={() =>
                        void act("runner-cancel", async () => {
                          await cancelGoalRun(runner.last_run!.id);
                        })
                      }
                    >
                      {t("botPanel.goalRunner.cancel")}
                    </button>
                  )}
                </div>
              )}
            </>
          )}
        </div>
      </div>

      <div className="botpanel-section" data-testid="bot-shift-reports">
        <h3 className="botpanel-section-title">
          <FileText size={14} aria-hidden="true" />
          {t("botPanel.shiftReports.title")}
        </h3>
        <div className="botpanel-card botpanel-card-padded">
          {shiftReports === null ? (
            <p className="botpanel-note">{t("botPanel.goal.loading")}</p>
          ) : shiftReports.length === 0 ? (
            <p className="botpanel-note">{t("botPanel.shiftReports.none")}</p>
          ) : (
            <ul className="botpanel-subagent-list">
              {shiftReports.slice(0, 5).map((report) => {
                const expanded = expandedReportId === report.id;
                return (
                  <li key={report.id}>
                    <div className="botpanel-row">
                      {report.goal_title !== "" && (
                        <strong>{report.goal_title}</strong>
                      )}
                      <span className="botpanel-note">
                        {formatFullTime(report.started_at * 1000)} –{" "}
                        {formatFullTime(report.ended_at * 1000)}
                      </span>
                      <span className="botpanel-pill">{report.status}</span>
                      <span className="botpanel-note">
                        {t("botPanel.shiftReports.tokens", {
                          tokens: report.total_tokens.toLocaleString("en-US"),
                        })}
                      </span>
                      <span className="botpanel-note">
                        {t("botPanel.shiftReports.steps", {
                          closed: report.steps_closed.length,
                          open: report.steps_open.length,
                        })}
                      </span>
                      {report.zero_progress && (
                        <span className="botpanel-pill">
                          {t("botPanel.shiftReports.zeroProgress")}
                        </span>
                      )}
                      {report.parks_waiting.length > 0 && (
                        <span className="botpanel-pill">
                          {t("botPanel.shiftReports.waiting", {
                            count: report.parks_waiting.length,
                          })}
                        </span>
                      )}
                      {report.denies.length > 0 && (
                        <span className="botpanel-pill">
                          {t("botPanel.shiftReports.denied", {
                            count: report.denies.length,
                          })}
                        </span>
                      )}
                      <button
                        type="button"
                        className="botpanel-pill-btn"
                        aria-expanded={expanded}
                        onClick={() =>
                          setExpandedReportId(expanded ? null : report.id)
                        }
                      >
                        {t("botPanel.shiftReports.details")}
                      </button>
                    </div>
                    {expanded && (
                      <div data-testid="bot-shift-report-detail">
                        {report.outcome !== null && (
                          <p className="botpanel-note">
                            {t("botPanel.shiftReports.outcome")}: {report.outcome}
                          </p>
                        )}
                        {report.goal_progress !== null && (
                          <p className="botpanel-note">
                            {t("botPanel.goal.progress", {
                              done: report.goal_progress.done,
                              total: report.goal_progress.total,
                            })}
                          </p>
                        )}
                        {report.steps_closed.length > 0 && (
                          <>
                            <p className="botpanel-note">
                              <strong>
                                {t("botPanel.shiftReports.stepsClosed")}
                              </strong>
                            </p>
                            <ol className="botpanel-goal-steps">
                              {report.steps_closed.map((s) => (
                                <li key={s.n}>
                                  <span aria-hidden="true">✓</span>{" "}
                                  <span>{s.text}</span>
                                  {s.evidence !== null && (
                                    <span className="botpanel-note">
                                      {" "}
                                      — {t("botPanel.goal.evidence")}:{" "}
                                      {s.evidence}
                                    </span>
                                  )}
                                </li>
                              ))}
                            </ol>
                          </>
                        )}
                        {report.steps_open.length > 0 && (
                          <>
                            <p className="botpanel-note">
                              <strong>
                                {t("botPanel.shiftReports.stepsOpen")}
                              </strong>
                            </p>
                            <ol className="botpanel-goal-steps">
                              {report.steps_open.map((s) => (
                                <li key={s.n}>
                                  <span aria-hidden="true">○</span>{" "}
                                  <span>{s.text}</span>
                                  {s.note !== null && (
                                    <span className="botpanel-note">
                                      {" "}
                                      — {s.note}
                                    </span>
                                  )}
                                </li>
                              ))}
                            </ol>
                          </>
                        )}
                        {report.parks_waiting.length > 0 && (
                          <>
                            <p className="botpanel-note">
                              <strong>{t("botPanel.parks.title")}</strong>
                            </p>
                            <ul className="botpanel-subagent-list">
                              {report.parks_waiting.map((park) => (
                                <li key={park.id}>
                                  <span className="botpanel-pill">
                                    {parkKindLabel(park.kind)}
                                  </span>{" "}
                                  <span>{park.text}</span>{" "}
                                  <span className="botpanel-note">
                                    {t("botPanel.parks.tool", {
                                      tool: park.tool,
                                    })}
                                  </span>
                                </li>
                              ))}
                            </ul>
                          </>
                        )}
                        {report.denies.length > 0 && (
                          <>
                            <p className="botpanel-note">
                              <strong>
                                {t("botPanel.shiftReports.deniesTitle")}
                              </strong>
                            </p>
                            <ul className="botpanel-subagent-list">
                              {report.denies.map((deny) => (
                                <li key={deny.request_id}>
                                  <span className="botpanel-pill">
                                    {deny.tool}
                                  </span>{" "}
                                  <span>{deny.summary}</span>
                                </li>
                              ))}
                            </ul>
                          </>
                        )}
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
        </div>
      </div>

      <div className="botpanel-section" data-testid="bot-plan-gate">
        <h3 className="botpanel-section-title">
          <ListChecks size={14} aria-hidden="true" />
          {t("botPanel.planGate.title")}
        </h3>
        <div className="botpanel-card botpanel-card-padded">
          <label className="botpanel-checkbox-row">
            <input
              type="checkbox"
              checked={gateOn ?? false}
              disabled={busy !== null || gateOn === null}
              onChange={(e) =>
                void act("gate-toggle", async () => {
                  const view = await setBotPlanGate(botId, e.target.checked);
                  setGateOn(view.enabled);
                })
              }
            />
            <span>{t("botPanel.planGate.enable")}</span>
          </label>
          <p className="botpanel-note">{t("botPanel.planGate.note")}</p>
        </div>
      </div>

      <div className="botpanel-section" data-testid="bot-long-runs">
        <h3 className="botpanel-section-title">
          <Hourglass size={14} aria-hidden="true" />
          {t("botPanel.longRun.title")}
        </h3>
        <div className="botpanel-card botpanel-card-padded">
          <p className="botpanel-note">{t("botPanel.longRun.note")}</p>
          <textarea
            className="botpanel-textarea"
            rows={3}
            placeholder={t("botPanel.longRun.taskPlaceholder")}
            value={taskDraft}
            onChange={(e) => setTaskDraft(e.target.value)}
          />
          <div className="botpanel-row">
            <label className="botpanel-field">
              <span className="botpanel-field-label">
                {t("botPanel.longRun.budget")}
              </span>
              <select
                className="botpanel-input"
                value={taskBudget}
                onChange={(e) => setTaskBudget(Number(e.target.value))}
              >
                {[60, 75, 90, 105, 120].map((m) => (
                  <option key={m} value={m}>
                    {t("botPanel.longRun.minutes", { mins: m })}
                  </option>
                ))}
              </select>
            </label>
            <button
              type="button"
              className="botpanel-pill-btn"
              disabled={busy !== null || taskDraft.trim() === ""}
              onClick={() =>
                void act("run-start", async () => {
                  setTaskError(null);
                  try {
                    await startBotLongRun(botId, taskDraft.trim(), taskBudget);
                    setTaskDraft("");
                  } catch {
                    setTaskError(t("botPanel.longRun.startFailed"));
                  }
                })
              }
            >
              <Play size={12} aria-hidden="true" /> {t("botPanel.longRun.start")}
            </button>
          </div>
          {taskError !== null && (
            <p className="botpanel-form-error" role="alert">
              {taskError}
            </p>
          )}
          {runs.length > 0 && (
            <ul className="botpanel-subagent-list">
              {runs.map((r) => (
                <li key={r.id}>
                  <div className="botpanel-row">
                    <span>{r.task}</span>
                    <span className="botpanel-pill">
                      {t("botPanel.longRun.status", { status: r.status })}
                    </span>
                    <span className="botpanel-note">
                      {t("botPanel.longRun.minutes", { mins: r.budget_mins })}
                    </span>
                    {r.status === "running" && (
                      <button
                        type="button"
                        className="botpanel-pill-btn"
                        disabled={busy !== null}
                        onClick={() =>
                          void act("run-stop", async () => {
                            await stopLongRun(r.id);
                          })
                        }
                      >
                        {t("botPanel.longRun.stop")}
                      </button>
                    )}
                  </div>
                  {r.report !== null && (
                    <details>
                      <summary>{t("botPanel.longRun.report")}</summary>
                      <pre className="botpanel-note">{r.report}</pre>
                    </details>
                  )}
                </li>
              ))}
            </ul>
          )}
        </div>
      </div>

    </>
  );
}
