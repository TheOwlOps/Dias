use super::*;

/// Secret-egress GĐ1 (audit E12): scan a `spawn_subagent` /
/// `run_council` call's serialized arguments (`task`/`context`, resp.
/// `goal`/`tasks`) for a known secret. These tools are intercepted
/// before `policy.check`, so without this scan a secret in the
/// prompt would be forwarded into sub-turns (and, for group
/// councils, into OTHER bots' contexts) unexamined. On a hit the
/// spawn is refused with an error naming only the store class, and
/// the interception is audited. Returns the refusal message.
pub(super) fn spawn_prompt_block(tool_name: &str, args: &Value) -> Option<String> {
    let store = spawn_prompt_hit(args, &crate::security::shield())?;
    crate::security::secret_shield::record_secret_egress(tool_name, "", "", store);
    Some(format!(
        "blocked: the {tool_name} prompt contains a known {} secret (secret_egress); \
         the call was not started. Dias's stored secrets are never forwarded into sub-turns.",
        store.label()
    ))
}

/// Pure scan half of [`spawn_prompt_block`] (fixture-testable).
pub(super) fn spawn_prompt_hit(
    args: &Value,
    shield: &crate::security::SecretShield,
) -> Option<crate::security::StoreClass> {
    shield.first_hit(&args.to_string())
}

/// Run a `spawn_subagent` call: validate, then drive a fresh ReAct turn with
/// isolated context.
///
/// The subagent sees ONLY `task` + `context` (+ the optional
/// `deliverable`) — a brand-new message list, its own system prompt,
/// and an isolated session id. The parent's history, tool results, and
/// system prompt never cross over. Only the structured result
/// contract returns; every intermediate step stays inside the
/// subagent's context.
///
/// With `background: true` the validated run is detached into a job
/// (see [`spawn_subagent_background`]) and the call returns the job
/// handle immediately instead of the summary.
/// Boxed future: breaks the async-recursion type cycle
/// (`execute_one` → `execute_subagent` → `ReActLoop::run_turn` →
/// `execute_calls` → `execute_one`). The `dyn` indirection means the
/// compiler never has to fully expand the recursive opaque type.
pub(super) fn execute_subagent<'a>(
    shared: &'a Shared,
    parsed: &'a ParsedToolCall,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = (ToolCall, String, bool)> + Send + 'a>> {
    Box::pin(async move {
        let call = ToolCall {
            id: parsed.id.clone(),
            name: parsed.name.clone(),
            arguments: parsed.arguments.clone(),
            thought_signature: parsed.thought_signature.clone(),
        };
        let fail = |msg: String| (call.clone(), format!("Error: {msg}"), true);

        let task = match parsed.arguments.get("task").and_then(Value::as_str) {
            Some(t) => t.to_string(),
            None => {
                return fail(
                    "spawn_subagent requires a 'task' string argument describing the subtask.".to_string(),
                )
            }
        };
        let context_raw = parsed
            .arguments
            .get("context")
            .and_then(Value::as_str)
            .unwrap_or("");

        let deliverable = parsed
            .arguments
            .get("deliverable")
            .and_then(Value::as_str)
            .and_then(subagent::normalize_deliverable);

        let background = parsed
            .arguments
            .get("background")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Validation (depth cap included) runs synchronously in both
        // modes: a bad request fails the call itself instead of
        // quietly becoming a failed job nobody polls.
        let context = match subagent::validate_subagent_request(shared.subagent_depth, &task, context_raw) {
            Ok(c) => c,
            Err(reason) => return fail(reason),
        };

        // D-5 fan-out budget: blocking fan-out and background jobs
        // share one per-bot semaphore, acquired HERE — the single
        // choke point every spawn (any surface, any depth) passes
        // through. Over the cap the spawn queues briefly, then
        // refuses with an instruction the model can act on; a spawn
        // is never silently dropped. No deadlock: queueing is
        // bounded and cancellation-aware, so a child whose
        // grandchild cannot get a slot just receives the refusal
        // and does the remaining work itself.
        let budget_key = child_budget_key(shared);
        let Some(slot) =
            subagent::acquire_child_slot(&budget_key, subagent::CHILD_SLOT_WAIT).await
        else {
            return fail(format!(
                "{} subagents are already running for this bot (the per-bot cap, \
                 blocking + background combined). Do not queue more spawns: wait \
                 for one to finish (subagent_list shows them) or cancel one with \
                 subagent_cancel, then retry — or do the remaining work yourself.",
                subagent::MAX_CONCURRENT_CHILDREN_PER_BOT
            ));
        };

        if background {
            return spawn_subagent_background(shared, &call, &task, &context, deliverable, slot);
        }

        let outcome = run_subagent_turn(
            shared,
            &task,
            &context,
            deliverable.as_deref(),
            BLOCKING_SUBAGENT_LIMITS,
        )
        .await;
        // Parent-facing rendering: an unconfirmed contract (partial /
        // unstructured) is banner-flagged as UNVERIFIED — the bare JSON
        // alone let a parent present a child's non-result as a checked
        // finding (capability exam Part B, B4). The stored contract
        // stays pure JSON; only this observation carries the banner.
        (call, subagent::observation_for_parent(&outcome.report_json), outcome.is_error)
    })
}

/// Run ONE isolated subagent turn and map its outcome to a
/// [`subagent::SubTurnOutcome`]: the result contract built by
/// [`subagent::build_subagent_report`],
/// serialized — never the subagent's raw final text. This is the
/// single routine behind both the blocking path and the
/// background-job path: fresh session id, small turn budget, the
/// subagent system prompt (NOT the parent's), no progress sink of its
/// own, and the shared 120s deadline.
/// The limits one child run lives under. Three presets exist on
/// purpose: blocking children keep the tight interactive leash,
/// background jobs get the longer one (D-2: detaching must mean
/// long work is welcome), and council legs keep the historical
/// behaviour exactly (their own packet discipline, no token
/// ceiling) — the subagent budget must not silently change council.
#[derive(Clone, Copy)]
pub(super) struct SubagentLimits {
    timeout_secs: u64,
    max_turns: usize,
    token_budget: Option<u64>,
}

pub(super) const BLOCKING_SUBAGENT_LIMITS: SubagentLimits = SubagentLimits {
    timeout_secs: subagent::SUBAGENT_TIMEOUT_SECS,
    max_turns: subagent::SUBAGENT_MAX_TURNS,
    token_budget: Some(subagent::SUBAGENT_TOKEN_BUDGET),
};

const BACKGROUND_SUBAGENT_LIMITS: SubagentLimits = SubagentLimits {
    timeout_secs: subagent::SUBAGENT_BG_TIMEOUT_SECS,
    max_turns: subagent::SUBAGENT_BG_MAX_TURNS,
    token_budget: Some(subagent::SUBAGENT_TOKEN_BUDGET),
};

pub(super) const COUNCIL_SUBAGENT_LIMITS: SubagentLimits = SubagentLimits {
    timeout_secs: subagent::SUBAGENT_TIMEOUT_SECS,
    max_turns: subagent::SUBAGENT_MAX_TURNS,
    token_budget: None,
};

/// The fan-out budget key for a turn: the bot its broker policy
/// attributes it to. A child inherits its parent's policy, so
/// grandchildren draw from the SAME bot budget (D-5 is per bot,
/// not per turn).
fn child_budget_key(shared: &Shared) -> String {
    shared
        .policy
        .as_ref()
        .and_then(|p| p.bot_id())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "main".to_string())
}

/// The join key under which a turn's background jobs register for
/// the turn-cancel drain: the conversation's approval-ticket id
/// when the server minted one, else the raw session id.
fn spawn_parent_key(session_id: &str) -> String {
    crate::server::tickets::ticket_id_for_session(session_id)
        .unwrap_or_else(|| session_id.to_string())
}

/// Cancelled-turn cleanup: signal this turn's live background jobs
/// and wait (bounded) for them to settle, so no orphaned child is
/// still writing in the bot's workspace when the turn's digest
/// seals. Called only on cancel exits — a normal turn end leaves
/// detached jobs running by design.
pub(super) async fn drain_spawned_jobs(shared: &Shared) {
    subagent::drain_jobs_for_session(
        &spawn_parent_key(&shared.config.session_id),
        std::time::Duration::from_secs(10),
    )
    .await;
}

pub(super) async fn run_subagent_turn(
    shared: &Shared,
    task: &str,
    context: &str,
    deliverable: Option<&str>,
    limits: SubagentLimits,
) -> subagent::SubTurnOutcome {
    use std::time::Duration;

    // Fresh, isolated turn: new session id, small turn budget, the subagent
    // system prompt (NOT the parent's), and no progress sink — the
    // subagent runs silently, the parent only gets the summary.
    let mut sub_config = shared.config.clone();
    sub_config.session_id = subagent::subagent_session_id(&shared.config.session_id);
    sub_config.max_turns = limits.max_turns;
    sub_config.system_prompt = Some(subagent::subagent_system_prompt());
    sub_config.progress = None;
    // Never let token-budget state leak across: the parent's
    // REMAINING budget is not the child's. Instead the child gets
    // its own fresh ceiling from its limits (or none, for council
    // legs, whose runs historically went unbudgeted).
    sub_config.token_budget = limits.token_budget;

    // Hide the tool from the subagent's own schemas at max depth (defense
    // in depth — the validator above already refuses, this keeps the model
    // from even trying).
    let mut sub_schemas = shared.tool_schemas.clone();
    // Council is a Lead-level tool: a worker must never start one
    // (nested councils multiply cost with no extra oversight).
    sub_schemas.retain(|s| s.name != council::TOOL_NAME);
    if shared.subagent_depth + 1 >= subagent::MAX_SUBAGENT_DEPTH {
        sub_schemas.retain(|s| s.name != subagent::TOOL_NAME);
    }

    let mut sub_loop = ReActLoop::new(
        shared.llm.clone(),
        shared.tools.clone(),
        sub_config,
        sub_schemas,
    )
    .with_subagent_depth(shared.subagent_depth + 1);
    if let Some(selector) = &shared.selector {
        sub_loop = sub_loop.with_selector(selector.clone());
    }
    if let Some(policy) = &shared.policy {
        sub_loop = sub_loop.with_policy(policy.clone());
    }
    if let Some(park_check) = &shared.park_check {
        sub_loop = sub_loop.with_park_check(park_check.clone());
    }

    let context_block = if context.trim().is_empty() {
        String::new()
    } else {
        format!("\n\nBackground context:\n{context}")
    };
    let deliverable_block = match deliverable {
        Some(d) => format!(
            "\n\nDeliverable: {d}\nYour closing report's summary must address this deliverable."
        ),
        None => String::new(),
    };
    let prompt = format!("Task:\n{task}{context_block}{deliverable_block}");

    // Real phase for the Thoughts timeline: the parent is
    // delegating. The detail is the task DIGEST — bounded,
    // single-line, the same text the job store keeps — never the
    // raw brief: the whisper layer renders this detail live, so
    // it must be as safe as anything else shown while a turn runs.
    emit_phase(
        &shared.config.progress,
        TurnPhase::with_detail("subagent", &subagent::task_digest_of(task)),
    );
    let outcome = tokio::time::timeout(
        Duration::from_secs(limits.timeout_secs),
        sub_loop.run_turn(&prompt),
    )
    .await;

    let outcome = match outcome {
        Err(_) => {
            let report =
                subagent::build_subagent_report_timed("", false, true, limits.timeout_secs);
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: report.is_error(),
                ..Default::default()
            }
        }
        Ok(Err(e)) => {
            let report =
                subagent::build_subagent_report(&format!("turn error: {e}"), false, false);
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: report.is_error(),
                ..Default::default()
            }
        }
        Ok(Ok(turn)) => {
            // A child stopped by its token ceiling or by
            // cancellation did not FAIL: the run behaved as
            // designed and its contract must say partial + why,
            // not "failed". (On a budget cut the loop's
            // truthful-abort pass has already replaced the final
            // answer, so the child never wrote a report of its
            // own — build one from what survived, marked partial.)
            let budget_cut = turn.stop_reason == "budget_exhausted";
            let mut report = subagent::build_subagent_report_timed(
                &turn.final_answer,
                turn.success || budget_cut,
                false,
                limits.timeout_secs,
            );
            if budget_cut {
                if report.status != subagent::ReportStatus::Failed {
                    report.status = subagent::ReportStatus::Partial;
                }
                report.errors.insert(
                    0,
                    format!(
                        "token budget exhausted: this subagent stopped at its {}-token \
                         work ceiling (its fixed tool presentation is counted once, \
                         not per step) — the work reported above is partial",
                        subagent::SUBAGENT_TOKEN_BUDGET
                    ),
                );
            } else if turn.stop_reason == "cancelled" {
                if report.status == subagent::ReportStatus::Completed {
                    report.status = subagent::ReportStatus::Partial;
                }
                report.errors.insert(
                    0,
                    "subagent turn was cancelled before completion — treat the \
                     result as partial"
                        .to_string(),
                );
            }
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: report.is_error() && !budget_cut,
                input_tokens: turn.input_tokens,
                output_tokens: turn.output_tokens,
            }
        }
    };
    // Finish phase on the PARENT's sink (the child's own sink is
    // None): how the delegation ended, in one line. For a
    // background job this fires from the detached task — it lands
    // only while the parent turn's tap is still open; the durable
    // record of a detached job is its job-store entry (BotPanel),
    // never this phase.
    emit_phase(
        &shared.config.progress,
        TurnPhase::with_detail("subagent_done", &subagent_outcome_line(&outcome)),
    );
    outcome
}

/// One-line outcome for the `subagent_done` phase detail: the
/// contract's status plus the first line of its summary,
/// hard-capped — a progress detail is a whisper, not a report.
fn subagent_outcome_line(outcome: &subagent::SubTurnOutcome) -> String {
    let parsed: Option<serde_json::Value> = serde_json::from_str(&outcome.report_json).ok();
    let status = parsed
        .as_ref()
        .and_then(|v| v.get("status"))
        .and_then(|s| s.as_str())
        .unwrap_or(if outcome.is_error { "failed" } else { "done" });
    let summary = parsed
        .as_ref()
        .and_then(|v| v.get("summary"))
        .and_then(|s| s.as_str())
        .unwrap_or("");
    let first = summary.lines().next().unwrap_or("").trim();
    let line = if first.is_empty() {
        status.to_string()
    } else {
        format!("{status}: {first}")
    };
    let capped: String = line.chars().take(120).collect();
    if capped.len() < line.len() {
        format!("{capped}…")
    } else {
        capped
    }
}

/// Launch a validated `spawn_subagent` request as a detached
/// background job: register it, snapshot the turn's task-locals, spawn
/// the run, and return the job handle immediately. The job runs the
/// same [`run_subagent_turn`] under the BACKGROUND limits (600s /
/// 12 turns, D-2) and records its terminal result contract in the
/// job store. `slot` is the D-5 fan-out permit acquired by
/// [`execute_subagent`]; it moves into the detached task and is
/// held for the job's whole life. The job also registers a per-job
/// cancel signal in the live-job registry: `subagent_cancel` fires
/// it directly, the spawning turn's own cancel signal is forwarded
/// into it (owner Stop), and a cancelled parent turn drains the job
/// through the registry before its digest seals.
pub(super) fn spawn_subagent_background(
    shared: &Shared,
    call: &ToolCall,
    task: &str,
    context: &str,
    deliverable: Option<String>,
    slot: tokio::sync::OwnedSemaphorePermit,
) -> (ToolCall, String, bool) {
    // Record the spawning parent on the job record (it persists):
    // the parent turn's session, plus the requesting bot when this
    // turn runs inside a bot/group context.
    let parent_bot_id = crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|c| c.requester_bot_id.clone())
        .ok();
    // IDEA 1 trace: the parent turn's session is the join key the
    // ticket store already exposes (`by_session`); resolve the
    // ticket here, at the one place a background job is registered,
    // and stamp it on the job record. Blocking spawns create no job
    // record — their trace leg is the parent turn's digest (which
    // counts `spawn_subagent` calls and carries the same ticket id).
    let ticket_id =
        crate::server::tickets::ticket_id_for_session(&shared.config.session_id);
    let job_id = subagent::register_resumable_job(
        task,
        context,
        deliverable.as_deref(),
        Some(shared.config.session_id.clone()),
        parent_bot_id,
        ticket_id,
    );
    let caps = CapturedContexts::capture();
    let shared_bg = shared.clone();
    let task_bg = task.to_string();
    let context_bg = context.to_string();
    let job_id_bg = job_id.clone();
    // Per-job cancel signal: `subagent_cancel` and the turn-cancel
    // drain reach the job through the live-job registry under this
    // signal; the job runs under it (not the parent's), so one job
    // can be stopped without touching the parent turn or siblings.
    let job_cancel = Arc::new(crate::harness::cancel::CancelSignal::new());
    subagent::register_live_job(
        &job_id,
        Some(spawn_parent_key(&shared.config.session_id)),
        job_cancel.clone(),
    );
    // The owner's Stop on the SPAWNING turn must still reach the
    // job while that turn lives: forward the captured parent signal
    // into the job's. The forwarder exits when the job settles (the
    // done channel fires), so it never outlives the job.
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    if let Some(parent_signal) = caps.parent_cancel() {
        let job_cancel_fwd = job_cancel.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = parent_signal.cancelled() => job_cancel_fwd.cancel(),
                _ = done_rx => {}
            }
        });
    }
    tokio::spawn(async move {
        let _slot = slot; // D-5: held for the job's whole life
        let outcome = caps
            .scope_around_with_cancel(job_cancel, async move {
                run_subagent_turn(
                    &shared_bg,
                    &task_bg,
                    &context_bg,
                    deliverable.as_deref(),
                    BACKGROUND_SUBAGENT_LIMITS,
                )
                .await
            })
            .await;
        subagent::finish_job(&job_id_bg, outcome.report_json, outcome.is_error);
        subagent::unregister_live_job(&job_id_bg);
        let _ = done_tx.send(());
    });
    let payload = serde_json::json!({
        "subagent_id": job_id,
        "status": "running",
        "note": "Subagent detached and running in the background. Do NOT wait idly: \
                 continue other work, then poll subagent_status and fetch the final \
                 result contract with subagent_result using this subagent_id.",
    });
    (call.clone(), payload.to_string(), false)
}
