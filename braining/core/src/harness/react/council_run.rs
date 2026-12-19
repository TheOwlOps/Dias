use super::*;

/// Execute one council unit of work (a worker task or a peer
/// review) as a REAL bot turn via the group DM executor (group
/// mode): the named member bot receives the text as a DM — its own
/// provider, model, memory and session — and its reply is mapped
/// onto the same closing-report contract subagents use, so packets,
/// mechanical gates and verdict parsing downstream work identically.
/// The DM path does not surface token usage, so the outcome carries
/// zero tokens and group-mode packets price at `null` rather than
/// inventing numbers (usage is ledgered per bot server-side).
async fn run_group_turn(
    dm_ctx: Option<&crate::groups::dm::DmContext>,
    bot_name: Option<&str>,
    task_text: &str,
    context: &str,
) -> subagent::SubTurnOutcome {
    let (Some(ctx), Some(name)) = (dm_ctx, bot_name) else {
        let report = subagent::build_subagent_report(
            "group council turn lost its DM context or assignee",
            false,
            false,
        );
        return subagent::SubTurnOutcome {
            report_json: report.to_wire(),
            is_error: true,
            ..Default::default()
        };
    };
    match ctx.executor.send_dm(ctx, name, task_text, context).await {
        Ok(reply) => {
            let report = subagent::build_subagent_report(&reply, true, false);
            let is_error = report.is_error();
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error,
                ..Default::default()
            }
        }
        Err(e) => {
            let report = subagent::build_subagent_report(&e, false, false);
            subagent::SubTurnOutcome {
                report_json: report.to_wire(),
                is_error: true,
                ..Default::default()
            }
        }
    }
}

/// Run a `run_council` call: validate the Lead's plan, resolve the
/// standard-list price for this turn's model, then drive the DAG —
/// parallel worker sub-turns for every ready task, the mechanical
/// gate on every packet, one retry for a mechanically failed task —
/// and hand the Lead back the council report rendered from the
/// persistent board. The engine is plain code: it never synthesizes
/// content, it schedules, gates, prices, and records.
///
/// Boxed future for the same async-recursion reason as
/// [`execute_subagent`].
pub(super) fn execute_council<'a>(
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

        // Councils are a Lead-level tool: a worker convening its own
        // council would multiply cost with no extra oversight.
        if shared.subagent_depth > 0 {
            return fail(
                "run_council cannot be called from inside a subagent — only the Lead (the top-level turn) may convene a council."
                    .to_string(),
            );
        }
        let goal = match parsed
            .arguments
            .get("goal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(g) => g.to_string(),
            None => return fail("run_council requires a non-empty 'goal' string.".to_string()),
        };
        let tasks = match council::parse_tasks(&parsed.arguments) {
            Ok(t) => t,
            Err(e) => return fail(e),
        };
        if let Err(e) = council::validate_plan(&tasks) {
            return fail(e);
        }
        let budget_cap = parsed
            .arguments
            .get("max_cost_usd")
            .and_then(Value::as_f64)
            .filter(|v| *v > 0.0)
            .unwrap_or(council::DEFAULT_BUDGET_USD);
        let force = parsed
            .arguments
            .get("force")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        // Group mode: inside a group turn (a DM context is present),
        // the Lead may assign every task to a real member bot. Mixed
        // assignment is refused — a half-real council would present
        // subagent packets as if they were bot work.
        let dm_ctx = crate::groups::dm::DM_CONTEXT.try_with(|c| c.clone()).ok();
        let assigned = tasks.iter().filter(|t| t.bot.is_some()).count();
        let group_mode = if assigned == 0 {
            false
        } else if assigned < tasks.len() {
            return fail(
                "run_council: either assign EVERY task to a member bot ('bot' field — group council) or NONE (subagent council); mixed assignment is refused."
                    .to_string(),
            );
        } else {
            match &dm_ctx {
                Some(ctx) if ctx.group_id.is_some() => {
                    if tasks
                        .iter()
                        .any(|t| t.bot.as_deref() == Some(ctx.from_bot_name.as_str()))
                    {
                        return fail(format!(
                            "run_council: do not assign a task to yourself ('{}') — the Lead decomposes, arbitrates disputes and synthesizes; it does not execute.",
                            ctx.from_bot_name
                        ));
                    }
                    true
                }
                _ => {
                    return fail(
                        "run_council: tasks name member bots ('bot' field) but this turn is not inside a group — group councils can only be convened from a group turn. Drop the 'bot' fields for a subagent council."
                            .to_string(),
                    )
                }
            }
        };
        let reviewer_map = if group_mode {
            council::reviewer_assignment(&tasks)
        } else {
            std::collections::HashMap::new()
        };

        council::ensure_standard_pricing_file();
        let model = shared.llm.model_id();
        let (price_pair, price_source) = if group_mode {
            // Each member bot runs its own provider/model; there is
            // no single price for the run (see the board notes).
            (None, None)
        } else {
            match &model {
                Some(m) => match council::price_for_model(m).await {
                    Some((input, output, source)) => (Some((input, output)), Some(source)),
                    None => (None, None),
                },
                None => (None, None),
            }
        };
        let est = price_pair.map(|p| council::estimate_cost_usd(&tasks, p));
        if !group_mode {
            if let Err(e) = council::gate_check(&tasks, est, force) {
                return fail(e);
            }
        }

        let mut board = council::CouncilBoard::new(
            council::new_run_id(),
            shared.config.session_id.clone(),
            goal,
            tasks,
            budget_cap,
            if group_mode { None } else { model.clone() },
            price_source,
        );
        if group_mode {
            board.notes.push(
                "Group council: every task runs as a REAL turn of its named member bot (own provider, model, memory) via bot-to-bot DM; reviewers are the next distinct assignee bot in the circle."
                    .to_string(),
            );
            board.notes.push(
                "Group mode does not attribute USD per task on this board — each bot turn's usage is recorded per bot in the cost ledger (Settings -> Chi phi). The USD cap is not enforced here; runaway protection is structural (max 8 tasks, 1 mechanical retry, 1 revision, max 2 reviews per task)."
                    .to_string(),
            );
        } else if price_pair.is_none() {
            board.notes.push(
                "No standard price is known for this run's model — per-task token usage is recorded, USD spend is null, and the budget cap cannot be enforced."
                    .to_string(),
            );
        }
        if let Some(est_usd) = est {
            board.notes.push(format!(
                "Pre-run planning estimate: ${est_usd:.2} at standard list prices (the ledger below uses real turn usage)."
            ));
        }
        if let Err(e) = board.save() {
            board.notes.push(format!("board save failed: {e}"));
        }

        // Mechanical-gate retry notes, keyed by task id: a task whose
        // packet fails the gate once is re-run with the reason in its
        // brief; a second failure is terminal.
        let mut retry_notes: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        // Peer-review revision notes, keyed by task id: the issues a
        // reviewer cited when failing a task that gets its one
        // revision round.
        let mut revision_notes: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        let mut review_skip_noted = false;

        loop {
            // Propagate upstream failures to dependents.
            for id in board.blocked_ids() {
                if let Some(row) = board.row_mut(&id) {
                    row.status = council::ROW_SKIPPED_UPSTREAM.to_string();
                }
                board.notes.push(format!(
                    "Task '{id}' skipped: an upstream dependency did not deliver an accepted packet."
                ));
            }
            let ready = board.ready_ids();
            if ready.is_empty() {
                break;
            }
            if board.budget_state() == council::BudgetState::Exhausted {
                for id in &ready {
                    if let Some(row) = board.row_mut(&id) {
                        row.status = council::ROW_SKIPPED_BUDGET.to_string();
                    }
                }
                board.notes
                    .push("Budget cap reached — remaining tasks were not started.".to_string());
                let _ = board.save();
                continue;
            }

            // Build the worker specs from the board, then fan out.
            struct WorkerSpec {
                id: String,
                bot: Option<String>,
                task_text: String,
                context: String,
                deliverable: String,
            }
            let mut specs = Vec::with_capacity(ready.len());
            for id in &ready {
                let Some(row) = board.row(id) else { continue };
                let task = row.task.clone();
                let mut task_text = council::worker_task_text(&task);
                if let Some(note) = retry_notes.get(id) {
                    task_text.push_str(&format!(
                        "\n\nYour previous attempt failed the mechanical gate: {note} Fix that in this attempt."
                    ));
                }
                if let Some(issues) = revision_notes.get(id) {
                    let prev_summary = row
                        .packet
                        .as_ref()
                        .map(|p| p.summary.clone())
                        .unwrap_or_default();
                    task_text.push_str(&format!(
                        "\n\nA peer reviewer FAILED your previous attempt. Previous summary: {prev_summary}\nCited issues you must address:\n{}",
                        issues
                            .iter()
                            .map(|i| format!("- {i}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    ));
                }
                if group_mode {
                    task_text.push_str(council::GROUP_REPORT_DEMAND);
                }
                specs.push(WorkerSpec {
                    id: id.clone(),
                    bot: task.bot.clone(),
                    task_text,
                    context: council::worker_context(&board, &task),
                    deliverable: council::deliverable_text(&task),
                });
            }
            for spec in &specs {
                if let Some(row) = board.row_mut(&spec.id) {
                    row.status = council::ROW_RUNNING.to_string();
                    row.attempts += 1;
                }
            }
            let _ = board.save();

            let caps = CapturedContexts::capture();
            let mut set = tokio::task::JoinSet::new();
            for spec in specs {
                let shared_c = shared.clone();
                let caps_c = caps.clone();
                let dm_c = dm_ctx.clone();
                set.spawn(async move {
                    let outcome = caps_c
                        .scope_around(async move {
                            if group_mode {
                                run_group_turn(
                                    dm_c.as_ref(),
                                    spec.bot.as_deref(),
                                    &spec.task_text,
                                    &spec.context,
                                )
                                .await
                            } else {
                                run_subagent_turn(
                                    &shared_c,
                                    &spec.task_text,
                                    &spec.context,
                                    Some(&spec.deliverable),
                                    COUNCIL_SUBAGENT_LIMITS,
                                )
                                .await
                            }
                        })
                        .await;
                    (spec.id, outcome)
                });
            }
            while let Some(joined) = set.join_next().await {
                match joined {
                    Ok((id, outcome)) => {
                        let Some(task) = board.row(&id).map(|r| r.task.clone()) else {
                            continue;
                        };
                        let packet = council::packet_from_outcome(&task, &outcome, price_pair);
                        board.add_spend(packet.cost_usd);
                        let packet_status = packet.status.clone();
                        let attempts = board.row(&id).map(|r| r.attempts).unwrap_or(0);
                        if packet_status == council::ROW_FAILED && attempts < 2 {
                            // One mechanical retry with the reason.
                            let reason = if packet.errors.is_empty() {
                                "the closing report did not pass the council gates".to_string()
                            } else {
                                packet.errors.join("; ")
                            };
                            retry_notes.insert(id.clone(), reason);
                            if let Some(row) = board.row_mut(&id) {
                                row.status = council::ROW_PENDING.to_string();
                                row.packet = Some(packet);
                            }
                        } else if let Some(row) = board.row_mut(&id) {
                            row.status = packet_status;
                            row.packet = Some(packet);
                        }
                    }
                    Err(e) => {
                        board.notes.push(format!("a council worker task panicked: {e}"));
                    }
                }
                if board.budget_state() == council::BudgetState::Warned && !board.budget_warned {
                    board.budget_warned = true;
                    board.notes
                        .push("Budget warning: spend crossed 80% of the cap.".to_string());
                }
                let _ = board.save();
            }
            // A panicked worker never reports back; its row would sit
            // in `running` forever — close those rows out as failed.
            let stuck: Vec<String> = board
                .rows
                .iter()
                .filter(|r| r.status == council::ROW_RUNNING)
                .map(|r| r.task.id.clone())
                .collect();
            for id in stuck {
                if let Some(row) = board.row_mut(&id) {
                    row.status = council::ROW_FAILED.to_string();
                }
                board.notes.push(format!(
                    "Task '{id}' failed: its worker run ended without a report (panic)."
                ));
            }

            // Peer-review phase: a fresh isolated reviewer turn (it
            // never sees the worker's process, only the brief, the
            // criteria and the packet) judges each fresh accepted
            // packet. Pass → the packet is attested and downstream
            // tasks may treat it as a verified premise. Fail → ONE
            // revision round for the worker, then ONE re-review; a
            // second fail marks the task disputed and the Lead
            // arbitrates from the evidence. A reviewer that fails or
            // produces no verdict never counts as a pass.
            let reviewable: Vec<String> = board
                .rows
                .iter()
                .filter(|r| {
                    (r.status == council::ROW_COMPLETED || r.status == council::ROW_PARTIAL)
                        && r.task.review
                        && r.review_rounds < 2
                        && r.packet
                            .as_ref()
                            .map(|p| p.review.is_none())
                            .unwrap_or(false)
                })
                .map(|r| r.task.id.clone())
                .collect();
            if !reviewable.is_empty() {
                if board.budget_state() == council::BudgetState::Exhausted {
                    if !review_skip_noted {
                        review_skip_noted = true;
                        board.notes.push(
                            "Budget cap reached before peer review — the affected packets are delivered UNREVIEWED."
                                .to_string(),
                        );
                    }
                    let _ = board.save();
                } else {
                    // Group mode with a single distinct assignee:
                    // no peer exists to review — record those tasks
                    // as unreviewed right away instead of spawning.
                    if group_mode {
                        let no_peer: Vec<String> = reviewable
                            .iter()
                            .filter(|id| {
                                reviewer_map
                                    .get(*id)
                                    .map(|r| r.is_none())
                                    .unwrap_or(true)
                            })
                            .cloned()
                            .collect();
                        for id in &no_peer {
                            if let Some(row) = board.row_mut(id) {
                                if let Some(packet) = row.packet.as_mut() {
                                    packet.review = Some(council::ReviewRecord {
                                        verdict: "unavailable".to_string(),
                                        issues: Vec::new(),
                                        reviewer: None,
                                        input_tokens: 0,
                                        output_tokens: 0,
                                        cost_usd: None,
                                    });
                                }
                            }
                            board.notes.push(format!(
                                "Task '{id}' has no peer reviewer: every task in this council is assigned to a single bot — its packet is delivered unreviewed, NOT attested."
                            ));
                        }
                    }
                    struct ReviewSpec {
                        id: String,
                        reviewer_bot: Option<String>,
                        task_text: String,
                    }
                    let mut rspecs = Vec::with_capacity(reviewable.len());
                    for id in &reviewable {
                        let Some(row) = board.row(id) else { continue };
                        let Some(packet) = &row.packet else { continue };
                        if packet.review.is_some() {
                            continue; // settled above (no-peer group tasks)
                        }
                        let reviewer_bot = if group_mode {
                            reviewer_map.get(id).cloned().unwrap_or(None)
                        } else {
                            None
                        };
                        let mut task_text = council::reviewer_task_text(&row.task, packet);
                        if group_mode {
                            task_text.push_str(council::GROUP_REPORT_DEMAND);
                        }
                        rspecs.push(ReviewSpec {
                            id: id.clone(),
                            reviewer_bot,
                            task_text,
                        });
                    }
                    for spec in &rspecs {
                        if let Some(row) = board.row_mut(&spec.id) {
                            row.review_rounds += 1;
                        }
                    }
                    let _ = board.save();
                    let caps = CapturedContexts::capture();
                    let mut rset = tokio::task::JoinSet::new();
                    for spec in rspecs {
                        let shared_c = shared.clone();
                        let caps_c = caps.clone();
                        let dm_c = dm_ctx.clone();
                        rset.spawn(async move {
                            let reviewer_bot = spec.reviewer_bot.clone();
                            let outcome = caps_c
                                .scope_around(async move {
                                    if group_mode {
                                        run_group_turn(
                                            dm_c.as_ref(),
                                            spec.reviewer_bot.as_deref(),
                                            &spec.task_text,
                                            "",
                                        )
                                        .await
                                    } else {
                                        run_subagent_turn(
                                            &shared_c,
                                            &spec.task_text,
                                            "",
                                            None,
                                            COUNCIL_SUBAGENT_LIMITS,
                                        )
                                            .await
                                    }
                                })
                                .await;
                            (spec.id, outcome, reviewer_bot)
                        });
                    }
                    while let Some(joined) = rset.join_next().await {
                        let Ok((id, outcome, reviewer_bot)) = joined else {
                            continue;
                        };
                        let verdict = council::parse_review_verdict(&outcome.report_json);
                        let cost = price_pair.map(|p| {
                            council::turn_cost(outcome.input_tokens, outcome.output_tokens, p)
                        });
                        board.add_spend(cost);
                        let (verdict_str, issues): (String, Vec<String>) = match &verdict {
                            council::ReviewVerdict::Pass => ("pass".to_string(), Vec::new()),
                            council::ReviewVerdict::Fail(iss) => {
                                ("fail".to_string(), iss.clone())
                            }
                            council::ReviewVerdict::Unavailable => {
                                ("unavailable".to_string(), Vec::new())
                            }
                        };
                        let record = council::ReviewRecord {
                            verdict: verdict_str,
                            issues: issues.clone(),
                            reviewer: reviewer_bot,
                            input_tokens: outcome.input_tokens,
                            output_tokens: outcome.output_tokens,
                            cost_usd: cost,
                        };
                        match verdict {
                            council::ReviewVerdict::Pass => {
                                if let Some(row) = board.row_mut(&id) {
                                    if let Some(packet) = row.packet.as_mut() {
                                        packet.review = Some(record);
                                    }
                                    row.status = council::ROW_ATTESTED.to_string();
                                }
                            }
                            council::ReviewVerdict::Fail(_) => {
                                let can_revise =
                                    board.row(&id).map(|r| r.revisions < 1).unwrap_or(false);
                                if let Some(row) = board.row_mut(&id) {
                                    if let Some(packet) = row.packet.as_mut() {
                                        packet.review = Some(record);
                                    }
                                    if can_revise {
                                        row.revisions += 1;
                                        row.status = council::ROW_PENDING.to_string();
                                    } else {
                                        row.status = council::ROW_DISPUTED.to_string();
                                    }
                                }
                                if can_revise {
                                    revision_notes.insert(id.clone(), issues);
                                } else {
                                    board.notes.push(format!(
                                        "Task '{id}' is DISPUTED: peer review failed it again after its revision — the Lead arbitrates from the packet and the cited issues."
                                    ));
                                }
                            }
                            council::ReviewVerdict::Unavailable => {
                                if let Some(row) = board.row_mut(&id) {
                                    if let Some(packet) = row.packet.as_mut() {
                                        packet.review = Some(record);
                                    }
                                }
                                board.notes.push(format!(
                                    "Task '{id}' could not be peer-reviewed (reviewer unavailable) — its packet is delivered unreviewed, NOT attested."
                                ));
                            }
                        }
                        if board.budget_state() == council::BudgetState::Warned
                            && !board.budget_warned
                        {
                            board.budget_warned = true;
                            board.notes.push(
                                "Budget warning: spend crossed 80% of the cap.".to_string(),
                            );
                        }
                        let _ = board.save();
                    }
                }
            }
        }

        board.status = "completed".to_string();
        board.updated_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let _ = board.save();
        let report = council::render_report(&board);
        (call, report.to_string(), false)
    })
}
