use super::*;

/// The nudge sent (once per turn) when the model's "final answer" is
/// just the last tool result repeated back.
pub(super) const TOOL_ECHO_NUDGE: &str = "[System] That reply only repeats a tool result verbatim. Tool results are raw data for you, not an answer to show the user. Either try another approach (different search keywords, or open the source page directly with a fetch/extract tool) or write a real reply for the user from what you found, in the user's language. If the tools genuinely cannot get the data, say so honestly instead of pasting raw output.";

/// File extensions that mark a deliverable when a prompt names one
/// ("write the findings to `report.md`"). Deliberately the document /
/// data shapes a user asks a bot to produce — not source files the
/// bot edits as a means to an end.
const DELIVERABLE_EXTENSIONS: &[&str] = &[
    ".md", ".markdown", ".txt", ".json", ".csv", ".html", ".htm", ".yaml", ".yml", ".toml",
];

/// Creation cues (English + Vietnamese) that turn a named file into
/// a deliverable the turn must actually produce.
const DELIVERABLE_CUES: &[&str] = &[
    "write", "create", "save", "generate", "produce", "draft", "tạo", "ghi", "lưu", "viết",
    "soạn", "xuất",
];

/// The deliverable file a prompt explicitly asks the turn to
/// produce: a file name with a document extension, named alongside a
/// creation cue. `None` for questions merely MENTIONING a file, for
/// URLs, and for prompts naming no file. Live evidence (capability
/// exam Part B, B1): a research turn spent its whole step budget on
/// search retries and ended with the named report file never
/// written — the loop's deliverable guard exists so that cannot
/// happen silently again.
pub(super) fn deliverable_file_named_in(prompt: &str) -> Option<String> {
    let lower = prompt.to_lowercase();
    if !DELIVERABLE_CUES.iter().any(|cue| lower.contains(cue)) {
        return None;
    }
    for raw in prompt.split(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '(' | ')' | '[' | ']' | ',' | '<' | '>')
    }) {
        let token = raw.trim_end_matches(['.', ';', ':', '!', '?']);
        if token.contains("://") {
            continue;
        }
        let token_lower = token.to_lowercase();
        for ext in DELIVERABLE_EXTENSIONS {
            if token_lower.ends_with(ext) && token.len() > ext.len() + 1 {
                return Some(token.to_string());
            }
        }
    }
    None
}

/// Last path segment of `p` (both separators).
fn path_base_name(p: &str) -> &str {
    p.rsplit(['/', '\\']).next().unwrap_or(p)
}

/// Whether a `file_write` call targets the named deliverable
/// (exact path as named, or the same file name at another path).
pub(super) fn write_targets_file(args: &Value, file: &str) -> bool {
    let Some(path) = args.get("path").and_then(Value::as_str) else {
        return false;
    };
    path == file || path_base_name(path) == path_base_name(file)
}

/// The nudge sent (once per turn) when most of the step budget is
/// spent and the named deliverable file still has not been written:
/// draft it NOW from whatever the turn has, then keep improving it.
pub(super) fn deliverable_draft_nudge(file: &str) -> String {
    format!(
        "[System] This task names a deliverable file (`{file}`) that you have not written \
         yet, and most of this turn's step budget is already spent. Write a first draft to \
         `{file}` NOW with what you have gathered so far — you can update it after further \
         work. Do not let the turn end with the deliverable existing only in chat."
    )
}

/// The bounce sent (once per turn) when the model tries to finish
/// while the named deliverable file was never written this turn.
pub(super) fn deliverable_final_nudge(file: &str) -> String {
    format!(
        "[System] You are about to finish, but the deliverable file (`{file}`) named in \
         the request has not been written in this turn. Write it now with file_write, from \
         what you have gathered, then give your final answer. Any fact in it that you \
         could not verify must be marked as unverified — never attach a citation you did \
         not actually read."
    )
}

/// Placeholder markers: phrases that mark file content as a stub
/// the author meant to replace, in either of the turn's working
/// languages. Kept to multi-word phrases so real content mentioning
/// e.g. a progress report is not misread as a stub.
const PLACEHOLDER_MARKERS: &[&str] = &[
    "drafting in progress",
    "in progress...",
    "work in progress",
    "placeholder",
    "coming soon",
    "to be completed",
    "under construction",
    "đang soạn",
    "đang viết",
    "bản nháp",
    "sẽ bổ sung",
    "chưa hoàn thành",
];

/// Whether file content is only a DRAFT / placeholder rather than
/// the final deliverable: an explicit stub marker, a short stub
/// ending in an ellipsis, or a heading-only skeleton. Mere shortness
/// is NOT a stub (a one-line file can be the real deliverable).
/// Live evidence (Part B re-run, finding N1): the model wrote an
/// 82-byte "Drafting in progress..." stub, the old guard latched
/// "written", and the real report ended up existing only in chat.
pub(super) fn content_looks_like_placeholder(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_lowercase();
    if PLACEHOLDER_MARKERS.iter().any(|m| lower.contains(m)) {
        return true;
    }
    if trimmed.chars().count() <= 300 {
        if trimmed.ends_with("...") || trimmed.ends_with('…') {
            return true;
        }
        // Heading-only skeleton: nothing but title lines.
        let body_lines: Vec<&str> =
            trimmed.lines().filter(|l| !l.trim().is_empty()).collect();
        if !body_lines.is_empty()
            && body_lines.iter().all(|l| l.trim_start().starts_with('#'))
        {
            return true;
        }
    }
    false
}

/// Whether the turn's writes to the deliverable amount to the
/// FINAL content: at least one write happened and the latest one's
/// content is not a draft/placeholder.
pub(super) fn deliverable_is_final(last_write: &Option<(String, String)>) -> bool {
    matches!(last_write, Some((_, content)) if !content_looks_like_placeholder(content))
}

/// The bounce sent (once per turn) when the model tries to finish
/// while the deliverable file holds only a draft/placeholder: the
/// guard guarantees the report IN the file, not just a file.
pub(super) fn deliverable_finalize_nudge(file: &str) -> String {
    format!(
        "[System] The deliverable file (`{file}`) currently holds only a draft / \
         placeholder, not the final content. Write the FINAL version to `{file}` now — \
         the complete report from what you have gathered — then give your final answer. \
         Do not leave the real content existing only in chat."
    )
}

/// Whether a tool call polls a background subagent job.
pub(super) fn is_subagent_poll(name: &str) -> bool {
    matches!(name, "subagent_status" | "subagent_result")
}

/// The `status` field of a JSON-shaped observation, when present.
pub(super) fn observation_job_status(observation: &str) -> Option<String> {
    serde_json::from_str::<Value>(observation)
        .ok()?
        .get("status")?
        .as_str()
        .map(str::to_string)
}

/// The compact replacement observation for a parent polling the
/// SAME still-running job back-to-back (Part B re-run, finding N2):
/// the full status payload was already shown by the first poll and
/// has not changed, so re-feeding it only buys another full
/// reasoning step over identical state. This keeps the fact (still
/// running) and the instruction (stop polling), nothing else.
pub(super) fn still_running_compact_observation(id: &str) -> String {
    let id_json = serde_json::to_string(id).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        "{{\"subagent_id\": {id_json}, \"status\": \"running\", \"note\": \"still running — \
         unchanged since your last check; no new information. Stop polling: do other work \
         or end the turn, then fetch the outcome with subagent_result once the job is \
         done — it stays in the job store.\"}}"
    )
}

/// Whether a `youtube_transcript` observation actually returned
/// caption cues — the only grounding segment timestamps can have.
pub(super) fn observation_has_cues(observation: &str) -> bool {
    serde_json::from_str::<Value>(observation)
        .ok()
        .and_then(|v| v.get("cues").and_then(Value::as_array).cloned())
        .is_some_and(|cues| !cues.is_empty())
}

/// Count timestamp tokens (`M:SS` or `H:MM:SS`, minutes/seconds
/// under 60) in an answer. Segment lists carry several; ordinary
/// prose mentioning one clock time or one duration carries one —
/// the gate below therefore requires at least two.
pub(super) fn count_timestamp_tokens(text: &str) -> usize {
    let ch: Vec<char> = text.chars().collect();
    let digits = |from: usize, max: usize| -> usize {
        let mut n = 0;
        while from + n < ch.len() && n < max && ch[from + n].is_ascii_digit() {
            n += 1;
        }
        n
    };
    let value = |from: usize, len: usize| -> u32 {
        ch[from..from + len]
            .iter()
            .collect::<String>()
            .parse()
            .unwrap_or(u32::MAX)
    };
    let mut count = 0;
    let mut i = 0;
    while i < ch.len() {
        let starts_number = ch[i].is_ascii_digit()
            && (i == 0 || (!ch[i - 1].is_ascii_digit() && ch[i - 1] != ':'));
        if !starts_number {
            i += 1;
            continue;
        }
        let n1 = digits(i, 3);
        let mut end = None;
        if n1 >= 1 && i + n1 < ch.len() && ch[i + n1] == ':' {
            let j = i + n1 + 1;
            if digits(j, 2) == 2 && value(j, 2) < 60 {
                let mut e = j + 2;
                // Optional :SS group.
                if e < ch.len() && ch[e] == ':' {
                    let k = e + 1;
                    if digits(k, 2) == 2 && value(k, 2) < 60 {
                        e = k + 2;
                    }
                }
                // Trailing boundary: not a digit or a colon.
                if e >= ch.len() || (!ch[e].is_ascii_digit() && ch[e] != ':') {
                    end = Some(e);
                }
            }
        }
        match end {
            Some(e) => {
                count += 1;
                i = e;
            }
            None => {
                i += n1.max(1);
            }
        }
    }
    count
}

/// Whether an answer carries a segment-style timestamp list (two
/// or more timestamp tokens) rather than a passing time mention.
pub(super) fn answer_has_segment_timestamps(text: &str) -> bool {
    count_timestamp_tokens(text) >= 2
}

/// The bounce sent (once per turn) when the model finishes an
/// answer carrying segment timestamps although EVERY
/// `youtube_transcript` call this turn failed or returned no cues
/// (Part B re-run, finding N3): the timestamps can only come from
/// parametric memory, which the tool description and the video
/// skill already forbid — and two of nine re-run turns did it
/// anyway, one publishing a grid that contradicted the transcript.
/// The next answer after the bounce stands whatever it says.
pub(super) const TRANSCRIPT_GROUNDING_NUDGE: &str = "[System] Every youtube_transcript call in this turn failed or returned no caption cues, so no timestamp in your answer is grounded in this video's captions — timestamps from memory are fabrication, however famous the video is. Remove the segment timestamps from your answer, or state plainly that the transcript could not be obtained and that no verified timestamps exist, then give your final answer.";

/// The synthesis-path form of the same rule (no bounce is possible
/// once tool turns run out, so the instruction rides along with
/// the forced-synthesis call).
pub(super) const TRANSCRIPT_SYNTHESIS_NOTE: &str = "[System] Note for the final answer: every youtube_transcript call in this turn failed or returned no caption cues. The answer must NOT contain segment timestamps — none are grounded — and must state plainly that the transcript could not be obtained.";

/// Why the goal-evidence gate (P4) is bouncing an answer: steps
/// this turn claimed complete whose completion is not backed by an
/// evidence pointer produced by this turn's own work.
#[derive(Debug, Default, PartialEq)]
pub(super) struct GoalEvidenceViolation {
    /// 1-based step numbers marked done this turn with NO evidence
    /// pointer on the step at all.
    pub(super) missing: Vec<usize>,
    /// (step, pointer) pairs where a pointer was attached but
    /// nothing this turn produced matches it — the pointer names
    /// work this turn never did.
    pub(super) unproduced: Vec<(usize, String)>,
}

/// The per-turn goal-evidence tracker (P4): watches `goal_progress`
/// calls and the pointers this turn's OTHER tools produced, so the
/// finalize gate can judge completion claims the way the research
/// gate judges citations. Goal-tool calls themselves never count
/// as production — otherwise the claim would be its own evidence.
///
/// Production is matched pragmatically: a pointer counts as
/// produced when it appears verbatim in a non-goal tool call's
/// arguments (a written file's path, a fetched URL), equals a tool
/// call's id, appears inside a longer produced string (a directory
/// the file lives under, an opened page's URL with a fragment), or
/// appears in a non-goal tool's result text (a created file's path
/// echoed back by the tool).
#[derive(Default)]
pub(super) struct GoalEvidenceTracker {
    /// Step numbers any successful goal_progress call this turn
    /// listed in `done_steps` (first-claim order, deduped).
    claimed_done: Vec<usize>,
    /// A successful goal_progress call this turn closed the goal
    /// with status "done" — a whole-goal completion claim, so every
    /// done step is judged for missing evidence.
    closed_goal: bool,
    /// The goal snapshot from the most recent successful
    /// goal_progress result this turn.
    last_goal: Option<Value>,
    /// Strings harvested from non-goal tool calls: call ids and
    /// every string in their arguments.
    produced_args: Vec<String>,
    /// Non-goal tool results (truncated), for verbatim containment.
    observations: Vec<String>,
}

const GOAL_EVIDENCE_MAX_PRODUCED: usize = 512;
const GOAL_EVIDENCE_MAX_OBSERVATIONS: usize = 64;
const GOAL_EVIDENCE_OBSERVATION_CHARS: usize = 4096;

fn collect_arg_strings(value: &Value, out: &mut Vec<String>) {
    if out.len() >= GOAL_EVIDENCE_MAX_PRODUCED {
        return;
    }
    match value {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => {
            for item in items {
                collect_arg_strings(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_arg_strings(item, out);
            }
        }
        _ => {}
    }
}

impl GoalEvidenceTracker {
    pub(super) fn record(&mut self, call: &ToolCall, observation: &str, is_error: bool) {
        if call.name.starts_with("goal_") {
            // Bookkeeping, never production. Only goal_progress
            // carries claims; goal_get snapshots are reads of state
            // other turns produced, so they judge nothing here.
            if call.name == "goal_progress" && !is_error {
                if let Some(done) = call
                    .arguments
                    .get("done_steps")
                    .and_then(Value::as_array)
                {
                    for v in done {
                        if let Some(n) = v.as_u64().map(|n| n as usize) {
                            if !self.claimed_done.contains(&n) {
                                self.claimed_done.push(n);
                            }
                        }
                    }
                }
                if call.arguments.get("status").and_then(Value::as_str) == Some("done") {
                    self.closed_goal = true;
                }
                if let Ok(v) = serde_json::from_str::<Value>(observation) {
                    if let Some(goal) = v.get("goal") {
                        self.last_goal = Some(goal.clone());
                    }
                }
            }
            return;
        }
        if self.produced_args.len() < GOAL_EVIDENCE_MAX_PRODUCED {
            self.produced_args.push(call.id.clone());
            collect_arg_strings(&call.arguments, &mut self.produced_args);
        }
        if !is_error {
            if self.observations.len() >= GOAL_EVIDENCE_MAX_OBSERVATIONS {
                self.observations.remove(0);
            }
            self.observations.push(
                observation
                    .chars()
                    .take(GOAL_EVIDENCE_OBSERVATION_CHARS)
                    .collect(),
            );
        }
    }

    fn produced(&self, pointer: &str) -> bool {
        let pointer = pointer.trim();
        if pointer.is_empty() {
            return false;
        }
        self.produced_args
            .iter()
            .any(|s| s == pointer || s.contains(pointer))
            || self.observations.iter().any(|o| o.contains(pointer))
    }

    /// Judge the turn's completion claims against its final goal
    /// snapshot. `None` = every step claimed this turn is backed
    /// (or nothing was claimed). Steps completed in EARLIER turns
    /// are not judged for production — their pointers predate the
    /// tracker — only for presence, and only when this turn closed
    /// the whole goal.
    pub(super) fn violation(&self) -> Option<GoalEvidenceViolation> {
        let goal = self.last_goal.as_ref()?;
        let steps = goal.get("steps").and_then(Value::as_array)?;
        let mut violation = GoalEvidenceViolation::default();
        for step in steps {
            let Some(n) = step.get("n").and_then(Value::as_u64).map(|n| n as usize)
            else {
                continue;
            };
            if step.get("done").and_then(Value::as_bool) != Some(true) {
                continue;
            }
            let claimed = self.claimed_done.contains(&n);
            let evidence = step
                .get("evidence")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|e| !e.is_empty());
            match evidence {
                None => {
                    if claimed || self.closed_goal {
                        violation.missing.push(n);
                    }
                }
                Some(pointer) => {
                    if claimed && !self.produced(pointer) {
                        violation.unproduced.push((n, pointer.to_string()));
                    }
                }
            }
        }
        if violation.missing.is_empty() && violation.unproduced.is_empty() {
            None
        } else {
            Some(violation)
        }
    }
}

/// The one-bounce nudge for the goal-evidence gate (P4): name the
/// unbacked steps and the two honest ways out — attach real
/// pointers from this turn's work, or stop claiming completion.
pub(super) fn goal_evidence_nudge(violation: &GoalEvidenceViolation) -> String {
    let mut out = String::from(
        "Goal-evidence check: before this answer stands, back the goal steps you \
         marked done in this turn with evidence — a step may only be reported \
         complete when the work that proves it actually happened in this run.\n",
    );
    if !violation.missing.is_empty() {
        out.push_str(&format!(
            "Steps {:?} are marked done with no evidence pointer at all.\n",
            violation.missing
        ));
    }
    for (n, pointer) in &violation.unproduced {
        out.push_str(&format!(
            "Step {n}'s evidence \"{pointer}\" matches nothing this turn produced \
             (no tool call used it and no tool result contains it).\n"
        ));
    }
    out.push_str(
        "Fix it now: call goal_progress again with `evidence` for those steps — \
         each pointer must be a file path you wrote, a URL you opened, or a tool \
         result from THIS turn. If a step is not actually complete, say so plainly \
         in your answer (and leave a goal_progress note recording that) instead of \
         claiming it done.",
    );
    out
}

/// The closing instruction for the forced final-synthesis call made
/// when a turn runs out of tool turns.
pub(super) const FINAL_SYNTHESIS_NUDGE: &str = "[System] You have run out of tool turns. Write the final answer NOW from the tool results above — synthesize them into a real reply in the user's language. Never paste raw tool output (such as JSON) as your answer. If the results do not contain what was asked for, say honestly what you could and could not find.";

/// The plan-completion gate: the note to bounce a premature final
/// answer with, or `None` when the gate stays silent.
///
/// The plan is read through the SAME task-local the `update_plan`
/// tool writes through ([`crate::tools::plan::PLAN_CONTEXT`]), so
/// the gate judges exactly the plan the model has been updating —
/// and it is re-read from the store at answer time, so steps the
/// model finished earlier in this same turn already count. Silent
/// when the turn runs outside a plan context (drivers that never
/// install one), when the session has no plan, or when no steps are
/// still open.
///
/// Subagent turns are EXEMPT: a subagent shares its parent's plan
/// context (its `update_plan` calls sign with the parent's session)
/// but owns only a bounded subtask — the parent's other open steps,
/// including steps that depend on the subagent's own report, are
/// the parent's to confront, and the parent's gate re-checks the
/// shared plan state when the subagent returns. Gating the child
/// would bounce it over work it cannot and should not do.
pub(super) fn plan_gate_note_for_turn(shared: &Shared) -> Option<String> {
    if shared.subagent_depth > 0 {
        return None;
    }
    let session_id = crate::tools::plan::PLAN_CONTEXT
        .try_with(|c| c.session_id.clone())
        .ok()?;
    crate::tools::plan::plan_gate_note(&session_id)
}

/// The turn continues with the published plan as-is.
pub(super) const PLAN_GATE_APPROVED_NOTE: &str = "[System] The owner approved your plan. Execute it now, step by step, keeping update_plan current as steps complete.";

/// The turn continues with the owner's edited plan.
pub(super) const PLAN_GATE_EDITED_NOTE: &str = "[System] The owner edited your plan before approving it. The saved plan now holds the owner's steps — execute THAT plan, keeping update_plan current as steps complete.";

/// The plan must not execute (owner declined).
const PLAN_GATE_DECLINE_NOTE: &str = "[System] The owner declined the plan you published. Do NOT execute any of its steps and do NOT call any more tools. In your final answer, briefly confirm that nothing was executed and ask how the owner wants to proceed.";

/// The plan must not execute (nobody decided in time — the wait
/// resolving to the safe side, like a broker park timing out).
const PLAN_GATE_EXPIRED_NOTE: &str = "[System] The plan-approval wait timed out without an owner decision, so the plan counts as declined. Do NOT execute any of its steps and do NOT call any more tools. In your final answer, briefly say the plan was not approved in time and nothing was executed.";

/// The deterministic final answer when the post-decline
/// tool-less call yields nothing.
pub(super) const PLAN_GATE_DECLINED_FALLBACK: &str =
    "Plan not approved — nothing was executed. (Kế hoạch chưa được duyệt — em chưa thực hiện bước nào.)";

/// What the plan-approval park resolved to (P3).
pub(super) enum PlanGateOutcome {
    Proceed,
    ProceedEdited,
    /// End the turn without executing; the payload is the note
    /// the model sees before its tool-less confirmation call.
    Declined(String),
    /// The owner's Stop landed during the park.
    Cancelled,
}

/// The plan-approval park (P3): when this bot's owner enabled the
/// gate and the turn just published a multi-step plan, register
/// the pending and wait for the owner's decision. `None` = the
/// gate does not apply and the turn must proceed untouched —
/// gate off (the default), no bot identity on the turn, or the
/// published plan has fewer than two steps.
///
/// The wait is watchdog-supervised with the park oracle extended
/// to plan pendings (see wiring), so owner-waiting time freezes
/// the watchdog clocks exactly like a broker park.
pub(super) async fn plan_gate_decision(
    shared: &Shared,
    watchdog: &TurnWatchdog,
    park_check: &(dyn Fn() -> bool + Send + Sync),
) -> Option<PlanGateOutcome> {
    use crate::server::plan_gate::PlanDecision;
    let bot_id = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()?;
    if !crate::server::plan_gate::enabled_for(&bot_id) {
        return None;
    }
    let session_id = crate::tools::plan::PLAN_CONTEXT
        .try_with(|c| c.session_id.clone())
        .ok()?;
    let plan = crate::tools::plan::load_plan(&session_id)?;
    if plan.steps.len() < 2 {
        return None;
    }
    let steps: Vec<String> = plan.steps.iter().map(|s| s.text.clone()).collect();
    let (id, rx) = crate::server::plan_gate::create_pending(&bot_id, &session_id, steps);
    emit_phase(
        &shared.config.progress,
        TurnPhase::with_detail("plan_gate_waiting", &id),
    );
    let decision = match await_supervised(
        crate::server::plan_gate::wait_decision_owned(id, rx),
        watchdog,
        park_check,
    )
    .await
    {
        StepOutcome::Done(decision) => decision,
        // The clocks freeze while a plan pending is live, so a
        // cut here means the wait ended some other way — resolve
        // to the safe side.
        StepOutcome::WatchdogCut(_) => PlanDecision::Expired,
    };
    match decision {
        PlanDecision::Approve => Some(PlanGateOutcome::Proceed),
        PlanDecision::Edit(new_steps) => {
            let steps: Vec<crate::tools::plan::PlanStep> = new_steps
                .iter()
                .map(|text| crate::tools::plan::PlanStep {
                    text: text.clone(),
                    status: "pending".to_string(),
                    error: None,
                    turn_id: None,
                })
                .collect();
            if let Ok(saved) = crate::tools::plan::save_plan(&session_id, steps) {
                // Re-stream so the PlanCard shows the owner's plan.
                if let Some(tx) = &shared.config.progress {
                    let detail = serde_json::to_string(&saved.steps).unwrap_or_default();
                    let _ = tx.send(TurnPhase::with_detail("plan", &detail));
                }
            }
            Some(PlanGateOutcome::ProceedEdited)
        }
        PlanDecision::Decline => Some(PlanGateOutcome::Declined(
            PLAN_GATE_DECLINE_NOTE.to_string(),
        )),
        PlanDecision::Expired => Some(PlanGateOutcome::Declined(
            PLAN_GATE_EXPIRED_NOTE.to_string(),
        )),
        PlanDecision::Cancelled => Some(PlanGateOutcome::Cancelled),
    }
}

/// Plain-language reason a turn stopped early, in the user's
/// language. These strings are user-facing: no stop-reason jargon
/// (`early_exit:…`), just what actually happened.
fn abort_reason_plain(stop_reason: &str, vietnamese: bool) -> &'static str {
    match (stop_reason, vietnamese) {
        ("early_exit:repeated_tool_calls", true) => {
            "bot lặp lại cùng một thao tác nhiều lần mà không có tiến triển mới, nên lượt đã bị dừng sớm"
        }
        ("early_exit:repeated_tool_calls", false) => {
            "the turn kept repeating the same tool calls without making new progress, so it was stopped early"
        }
        ("early_exit:empty_observations", true) => {
            "các công cụ liên tục trả về kết quả trống, nên lượt đã bị dừng sớm"
        }
        ("early_exit:empty_observations", false) => {
            "the tools kept returning empty results, so the turn was stopped early"
        }
        ("early_exit:repeated_errors", true) => {
            "cùng một công cụ liên tục báo lỗi, nên lượt đã bị dừng sớm"
        }
        ("early_exit:repeated_errors", false) => {
            "the same tool kept failing, so the turn was stopped early"
        }
        // Loop guard stop reasons (DESIGN §9.3): produced when
        // the guard enforces a STOP in active mode (P3); the
        // plain-language arms live here so the reason format and
        // its wording are one settled contract.
        ("early_exit:loop_guard:dead_call", true) => {
            "bot lặp lại một thao tác cứ báo cùng một lỗi không tự khỏi được, nên lượt đã bị dừng sớm"
        }
        ("early_exit:loop_guard:dead_call", false) => {
            "the turn kept retrying a call that fails the same unrecoverable way, so it was stopped early"
        }
        ("early_exit:loop_guard:same_answer", true) => {
            "bot lặp lại một thao tác luôn trả về cùng một kết quả, nên lượt đã bị dừng sớm"
        }
        ("early_exit:loop_guard:same_answer", false) => {
            "the turn kept repeating a call that always returns the same result, so it was stopped early"
        }
        ("early_exit:loop_guard:no_progress", true) => {
            "bot đã thử nhiều bước mà không có thêm được gì mới, nên lượt đã bị dừng sớm"
        }
        ("early_exit:loop_guard:no_progress", false) => {
            "the turn took several steps without producing anything new, so it was stopped early"
        }
        ("budget_exhausted", true) => {
            "lượt đã hết ngân sách token trước khi công việc hoàn thành"
        }
        ("budget_exhausted", false) => {
            "the turn's token budget was exhausted before the task finished"
        }
        (_, true) => "lượt đã hết số bước cho phép trước khi công việc hoàn thành",
        (_, false) => "the turn ran out of steps before the task finished",
    }
}

/// Outcome of a watchdog-supervised await (BITE 1).
pub(super) enum StepOutcome<T> {
    Done(T),
    WatchdogCut(CutReason),
}

/// Await `fut` under the turn watchdog: `Done` with the future's
/// output, or `WatchdogCut` when the watchdog fires first — the
/// future is then dropped (for the LLM stream that closes the
/// provider connection, exactly like a user Stop; for a tool batch
/// it aborts the in-flight calls, which is the point: the batch is
/// presumed wedged). Deliberately NOT raced against the user Stop
/// signal for tool batches — Stop keeps its documented semantics
/// (polite, lands at the next step boundary); the watchdog is the
/// hard bound for a turn that can no longer be trusted to finish.
pub(super) async fn await_supervised<T>(
    fut: impl std::future::Future<Output = T>,
    watchdog: &TurnWatchdog,
    parked: &(dyn Fn() -> bool + Send + Sync),
) -> StepOutcome<T> {
    tokio::pin!(fut);
    tokio::select! {
        biased;
        cut = watchdog.wait(parked) => StepOutcome::WatchdogCut(cut),
        out = &mut fut => StepOutcome::Done(out),
    }
}

/// The visible outcome of a watchdog-cut turn (BITE 1): the cut is
/// stated plainly, with the activity/tool the turn died in, how
/// many tool steps it completed, the last completed step, and the
/// plan steps still open. Composed locally — a wedged turn gets no
/// synthesis LLM call — in the abort notices' bilingual style.
pub(super) fn watchdog_cut_reply(
    cut: &CutReason,
    trace: &[ReactStep],
    prompt: &str,
    shared: &Shared,
) -> String {
    let vi = prompt_looks_vietnamese(prompt);
    let reason = cut.describe();
    // Only genuinely completed steps count: the trace also holds
    // the cut batch's own synthetic observations (they say the call
    // "was cut by the turn watchdog"), which are not completions.
    let completed: Vec<&ReactStep> = trace
        .iter()
        .filter(|s| {
            !s.observation
                .as_deref()
                .unwrap_or("")
                .contains("was cut by the turn watchdog")
        })
        .collect();
    let steps = completed.len();
    let last_block = match completed.last() {
        Some(s) => {
            let tool = s
                .action
                .as_ref()
                .map(|a| a.name.as_str())
                .unwrap_or("?");
            let obs = s.observation.as_deref().unwrap_or("");
            let excerpt: String = obs.chars().take(200).collect();
            if vi {
                format!("\nBước hoàn thành cuối: {tool} → {excerpt}")
            } else {
                format!("\nLast completed step: {tool} → {excerpt}")
            }
        }
        None => String::new(),
    };
    // Open plan steps, from the same source the abort notices use.
    let open_steps: Vec<String> = plan_gate_note_for_turn(shared)
        .map(|note| {
            note.lines()
                .filter(|l| l.starts_with("- ["))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let open_block = if open_steps.is_empty() {
        String::new()
    } else if vi {
        format!("\nCác bước chưa xong:\n{}", open_steps.join("\n"))
    } else {
        format!("\nUnfinished steps:\n{}", open_steps.join("\n"))
    };
    if vi {
        format!(
            "Lượt này đã bị cắt bởi watchdog của Dias: {reason}. Việc CHƯA hoàn thành — chưa có kết quả cuối nào được xác nhận.\nTiến độ trước khi cắt: {steps} bước công cụ đã hoàn thành.{last_block}{open_block}\nBạn nhắn mình làm tiếp hoặc thử cách khác nhé."
        )
    } else {
        format!(
            "This turn was cut by Dias's turn watchdog: {reason}. The task is NOT complete — no final result was confirmed.\nProgress before the cut: {steps} tool step(s) completed.{last_block}{open_block}\nPlease ask me to continue or try a different approach."
        )
    }
}

/// Does this conversation read as Vietnamese? Checks the prompt
/// for Vietnamese-specific letters (precomposed tone vowels and
/// ă/â/đ/ê/ô/ơ/ư). Used ONLY to pick the language of the fixed
/// abort notice below — never for routing or content decisions.
fn prompt_looks_vietnamese(prompt: &str) -> bool {
    prompt.chars().any(|c| {
        ('\u{1ea0}'..='\u{1ef9}').contains(&c)
            || matches!(
                c,
                'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư' | 'Ă' | 'Â' | 'Đ' | 'Ê' | 'Ô' | 'Ơ'
                    | 'Ư' | 'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ì'
                    | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ù' | 'ú'
                    | 'ủ' | 'ũ' | 'ụ' | 'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ'
            )
    })
}

/// The truthful user-facing reply for a turn that was aborted
/// (smart early-exit, token budget, or step budget without a
/// synthesized answer): the task is INCOMPLETE, here is the
/// plain-language reason, and — when the session's plan still has
/// open steps — those steps are named. Before this existed, an
/// aborted turn kept its last raw tool observation as the "answer"
/// (a JSON snapshot dump, which the reply cleaner then replaced
/// with a generic success placeholder) and recorded
/// `success: true` in the turn digest — a silent failure dressed
/// as completion (food-order rig, Phase 1A turn A2).
pub(super) fn truthful_abort_reply(stop_reason: &str, prompt: &str, shared: &Shared) -> String {
    let vi = prompt_looks_vietnamese(prompt);
    let reason = abort_reason_plain(stop_reason, vi);
    // Reuse the plan gate's open-step list (same source of truth,
    // same subagent exemption) and keep only its step lines.
    let open_steps: Vec<String> = plan_gate_note_for_turn(shared)
        .map(|note| {
            note.lines()
                .filter(|l| l.starts_with("- ["))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let steps_block = if open_steps.is_empty() {
        String::new()
    } else if vi {
        format!("\nCác bước chưa xong:\n{}", open_steps.join("\n"))
    } else {
        format!("\nUnfinished steps:\n{}", open_steps.join("\n"))
    };
    if vi {
        format!(
            "Việc này CHƯA hoàn thành: {reason}. Chưa có kết quả cuối nào được xác nhận — bạn nhắn mình làm tiếp hoặc thử cách khác nhé.{steps_block}"
        )
    } else {
        format!(
            "This task is NOT complete: {reason}. No final result was confirmed — please ask me to continue or try a different approach.{steps_block}"
        )
    }
}

/// True when `candidate` merely echoes the last tool observation:
/// verbatim/contained, or a bare JSON dump sharing its head with the
/// observation. Short replies are exempt (a tool that returns "ok"
/// and a model that answers "ok" is not an echo dump).
pub(super) fn is_tool_echo(candidate: &str, last_observation: &str) -> bool {
    let cand = candidate.trim();
    if cand.chars().count() < 24 {
        return false;
    }
    let obs = last_observation.trim();
    if obs.is_empty() {
        return false;
    }
    if obs == cand || obs.contains(cand) {
        return true;
    }
    // Same JSON, re-serialized (sorted keys, different spacing):
    // compare structurally when both sides parse.
    if cand.starts_with('{') || cand.starts_with('[') {
        if let (Ok(a), Ok(b)) = (
            serde_json::from_str::<serde_json::Value>(cand),
            serde_json::from_str::<serde_json::Value>(obs),
        ) {
            if a == b {
                return true;
            }
        }
    }
    if (cand.starts_with('{') || cand.starts_with('['))
        && serde_json::from_str::<serde_json::Value>(cand).is_ok()
    {
        let head: String = cand.chars().take(48).collect();
        if obs.contains(&head) {
            return true;
        }
    }
    false
}
