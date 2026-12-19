use super::*;

/// Render a caught panic payload as readable text: `&str` / `String`
/// payloads keep their message, anything else gets a generic note.
fn panic_payload_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unknown panic".to_string()
    }
}

/// Execute one parsed call with panic isolation: a panicking tool —
/// or a panic inside the intercepted `spawn_subagent` / `run_council`
/// paths, which flow through here — becomes an error observation for
/// THAT call, honouring the contract in `harness/types.rs` ("No
/// panics cross a harness boundary"). This is the single choke point
/// for the sequential path, the parallel path (each spawned task),
/// and `run_single_tool`, so wrapping here covers all of them.
pub(super) async fn execute_one(
    shared: &Shared,
    parsed: &ParsedToolCall,
) -> (ToolCall, String, bool, Option<std::time::Duration>) {
    // Q4 F5: the tool call's wall-clock duration rides along so the
    // trajectory can record it and the digest can report each
    // browser action's duration_ms. The clock covers the tool
    // execution proper (execute_one_inner + panic handling), not
    // the shield redaction / guard bookkeeping below it.
    let started = std::time::Instant::now();
    let call = ToolCall {
        id: parsed.id.clone(),
        name: parsed.name.clone(),
        arguments: parsed.arguments.clone(),
        thought_signature: parsed.thought_signature.clone(),
    };
    let name = parsed.name.clone();
    let outcome = match std::panic::AssertUnwindSafe(execute_one_inner(shared, parsed))
        .catch_unwind()
        .await
    {
        Ok(outcome) => outcome,
        Err(payload) => (
            call,
            format!(
                "Error: tool '{name}' panicked: {}",
                panic_payload_text(payload)
            ),
            true,
        ),
    };
    let duration = Some(started.elapsed());
    // Secret-egress GĐ1 ingress (audit I1): EVERY result that flows
    // to the conversation passes the known-value shield here, before
    // the caller inserts it as the tool message. This wrapper is the
    // single choke point for the sequential path, the parallel path
    // and `run_single_tool`, and `execute_one_inner` is the only
    // producer — so shell output, file reads, browser snapshots,
    // http/web results, MCP results and the intercepted
    // subagent/council reports are all covered, and the subagent
    // sub-loop (which reuses this same function via `execute_calls`)
    // inherits the redaction for its own tool results. The marker
    // (`[REDACTED:<store>]`) is itself the note to the model that a
    // secret was withheld. Benign output passes through
    // byte-identical (redact is a no-op without a hit).
    let outcome = (
        outcome.0,
        crate::security::shield().redact(&outcome.1).0,
        outcome.2,
        duration,
    );
    // Policy post-execution seam: `execute_one` is the single choke
    // point for the sequential path, the parallel path and
    // `run_single_tool`, so annotating here covers every surface
    // that records an observation. The policy only annotates calls
    // it released in `check` (its own bookkeeping decides); every
    // other call passes through unchanged.
    let outcome = match &shared.policy {
        Some(policy) => (
            outcome.0.clone(),
            policy.after_execution(&outcome.0, outcome.1).await,
            outcome.2,
            outcome.3,
        ),
        None => outcome,
    };
    // Loop guard (P1): record the result the model will actually
    // see — post-redaction, panic outcomes included — against the
    // fingerprint registered at dispatch. Detection bookkeeping
    // only; decisions are taken after the batch in the loop.
    if shared.config.loop_guard_mode.is_on() {
        lock_guard(shared).record_result(&parsed.id, &outcome.1, outcome.2);
    }
    // Outcome recording for the plan card: a top-level tool failure
    // is noted on the plan step that was in progress when it happened
    // (see `tools::plan::note_step_failure`), so a step whose search
    // or fetch failed carries that fact — live, and as its settled
    // outcome if the turn ends without the model resolving it —
    // instead of looking indistinguishable from a success.
    // Subagent-internal calls are exempt (only the sub-turn's own
    // verdict, this level's spawn call, speaks for the parent's
    // step), update_plan itself is exempt (its failure concerns the
    // plan record, not the step's work), and a cancellation is not a
    // failure.
    if outcome.2
        && shared.subagent_depth == 0
        && parsed.name != "update_plan"
        && !outcome.1.contains("turn was cancelled")
    {
        crate::tools::plan::note_step_failure(&parsed.name, &outcome.1);
    }
    outcome
}

/// Execute one parsed call: malformed-args and unknown-tool cases never reach
/// a tool; the policy verdict maps to the Python `_refusal` error strings.
async fn execute_one_inner(shared: &Shared, parsed: &ParsedToolCall) -> (ToolCall, String, bool) {
    let call = ToolCall {
        id: parsed.id.clone(),
        name: parsed.name.clone(),
        arguments: parsed.arguments.clone(),
        thought_signature: parsed.thought_signature.clone(),
    };
    // Loop guard (P1 + P3, DESIGN §9.2): pre-run check-and-record
    // on the shared dispatch path — every surface (chat, subagent,
    // council worker, single-tool) flows through here. In shadow
    // mode this only records the call's fingerprint occurrence
    // and logs the ladder rungs a re-dispatched fingerprint has
    // reached; it never blocks the call. In active mode the
    // verdict is enforced: a REFUSE / STOP rung means the call
    // does NOT run — the model receives the guard's refusal as
    // the call's observation (a STOP additionally ends the turn
    // at the post-batch evaluation point, via the signal the
    // guard parked). The refusal is produced here, before every
    // other dispatch outcome, because the call never happened.
    if shared.config.loop_guard_mode.is_on() {
        let check = lock_guard(shared).check_dispatch(
            &guard_bot_id(shared),
            &parsed.id,
            &parsed.name,
            &parsed.arguments,
            &crate::security::shield(),
        );
        emit_guard_events(check.events);
        match check.verdict {
            loop_guard::DispatchVerdict::Proceed => {}
            loop_guard::DispatchVerdict::Refuse { signal } => {
                return (
                    call,
                    loop_guard::refusal_text(signal, &parsed.name, false),
                    true,
                );
            }
            loop_guard::DispatchVerdict::Stop { signal } => {
                return (
                    call,
                    loop_guard::refusal_text(signal, &parsed.name, true),
                    true,
                );
            }
        }
    }
    if let Some(args_error) = &parsed.args_error {
        guard_mark_dispatch_error(shared, &parsed.id);
        return (
            call,
            format!(
                "Error: tool '{}' was called with malformed JSON arguments ({}). Retry with valid JSON.",
                parsed.name, args_error
            ),
            true,
        );
    }
    // `spawn_subagent` is intercepted here — not dispatched to the registry —
    // because running a sub-turn needs the harness pieces (LLM client, tool
    // executor, schemas) that a plain `Tool` never gets. The registry copy
    // exists only for schema discovery and refuses direct dispatch honestly.
    if parsed.name == subagent::TOOL_NAME {
        // Secret-egress GĐ1 (audit E12): this intercept runs BEFORE
        // policy.check, so the broker never sees subagent prompts —
        // scan them here (see `spawn_prompt_block`).
        if let Some(msg) = spawn_prompt_block(&parsed.name, &parsed.arguments) {
            return (call, format!("Error: {msg}"), true);
        }
        return execute_subagent(shared, parsed).await;
    }
    // `run_council` is intercepted for the same reason: the engine
    // drives subagent turns and needs the harness pieces.
    if parsed.name == council::TOOL_NAME {
        if let Some(msg) = spawn_prompt_block(&parsed.name, &parsed.arguments) {
            return (call, format!("Error: {msg}"), true);
        }
        return execute_council(shared, parsed).await;
    }
    if !shared.tool_schemas.iter().any(|s| s.name == parsed.name) {
        guard_mark_dispatch_error(shared, &parsed.id);
        return (call, format!("Error: Tool '{}' not found", parsed.name), true);
    }
    if let Some(policy) = &shared.policy {
        if let Err(reason) = policy.check(&call).await {
            guard_mark_dispatch_error(shared, &parsed.id);
            return (call, format!("Error: {reason}"), true);
        }
    }
    // Deferred tool loading (ToolDeck): when the deck serves this
    // turn (no legacy selector installed, list over the threshold),
    // `search_tools` is answered by the deck over THIS loop's scoped
    // catalog — builtins, connectors and MCP alike, restricted to
    // what this bot actually owns — instead of the registry's
    // builtin-only snapshot. The intercept sits AFTER the policy
    // check, so the broker verdict on the search call itself is
    // unchanged, and any tool the search surfaces still faces the
    // broker when actually called. The result flows back through
    // `execute_one`, so the secret shield redacts it like any other.
    if parsed.name == crate::tools::discovery::TOOL_NAME
        && shared.selector.is_none()
        && shared.deck.enabled()
    {
        let (output, is_error) =
            shared.deck.execute_search(&shared.tool_schemas, &parsed.arguments);
        return (call, output, is_error);
    }
    // In-flight dedupe (parallel-chat §2.6): a sibling turn of
    // this bot may be running the IDENTICAL call right now. Reads
    // wait and share the leader's result; writes are not run a
    // second time. This turn's own identical in-flight call (its
    // parallel batch) is untouched — the loop-guard ladder above
    // is what judges a turn's own repetitions.
    let dedupe_owner = crate::server::turn_pool::current_turn_id()
        .unwrap_or_else(|| format!("loop-{:p}", shared));
    loop {
        match loop_guard::inflight_registry().begin(
            &guard_bot_id(shared),
            &dedupe_owner,
            &parsed.name,
            &parsed.arguments,
            &crate::security::shield(),
        ) {
            loop_guard::InflightBegin::OwnCall => {
                return match shared.tools.execute(&call).await {
                    Ok(result) => (call, result.output, result.is_error),
                    Err(e) => {
                        (call, format!("Error executing '{}': {e}", parsed.name), true)
                    }
                };
            }
            loop_guard::InflightBegin::DuplicateWrite => {
                return (
                    call,
                    format!(
                        "Note: an identical '{}' call is already being executed by \
                         another turn of this bot — it was NOT run a second time. \
                         Check the current state (or wait for that turn to finish) \
                         before deciding whether it still needs doing.",
                        parsed.name
                    ),
                    false,
                );
            }
            loop_guard::InflightBegin::Wait(slot) => match slot.wait().await {
                Some(shared_result) => return (call, shared_result.0, shared_result.1),
                // The leader vanished without a result: retry as
                // this turn's own call.
                None => continue,
            },
            loop_guard::InflightBegin::Leader(leader) => {
                let outcome = match shared.tools.execute(&call).await {
                    Ok(result) => (call.clone(), result.output, result.is_error),
                    Err(e) => (
                        call.clone(),
                        format!("Error executing '{}': {e}", parsed.name),
                        true,
                    ),
                };
                leader.complete((outcome.1.clone(), outcome.2));
                return outcome;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Microcompaction: keep old tool outputs from flooding the context
// ---------------------------------------------------------------------------

/// Per-result ceiling (chars) for ONE tool result entering the live
/// context. Individual tools cap their own output generously and
/// inconsistently (shell 100 KB, file_read 100k chars, web_scrape up
/// to 200k), and the aggregate microcompaction below protects the
/// newest tool messages — so without this cap a single fresh result
/// could add ~200k chars (~50k tokens) to every remaining step of a
/// turn. The cap keeps the head and the tail (results usually carry
/// their payload at one of the two ends) with an omission notice in
/// the middle, mirroring the stale-output truncation style below.
pub(super) const MAX_TOOL_RESULT_CHARS: usize = 32_000;
pub(super) const TOOL_RESULT_HEAD_CHARS: usize = 24_000;
pub(super) const TOOL_RESULT_TAIL_CHARS: usize = 6_000;

/// Cap one tool observation for the model's context. At or under
/// [`MAX_TOOL_RESULT_CHARS`] the text passes through untouched.
pub(super) fn cap_tool_result(observation: &str) -> String {
    let len = observation.chars().count();
    if len <= MAX_TOOL_RESULT_CHARS {
        return observation.to_string();
    }
    let head: String = observation.chars().take(TOOL_RESULT_HEAD_CHARS).collect();
    let tail: String = observation
        .chars()
        .skip(len - TOOL_RESULT_TAIL_CHARS)
        .collect();
    let omitted = len - TOOL_RESULT_HEAD_CHARS - TOOL_RESULT_TAIL_CHARS;
    format!(
        "{head}\n…[tool output truncated: {omitted} chars omitted from the middle to save context]\n{tail}"
    )
}

/// Budget (chars) for tool-role messages in the live context. Past this,
/// the oldest tool outputs are truncated to a head snippet — the model
/// keeps the gist (what tool ran) without paying for stale megabytes.
/// Mirrors Claude's "clear stale tool results" context editing.
const MAX_TOOL_HISTORY_CHARS: usize = 50_000;
/// How much of a truncated tool output survives.
const TRUNCATED_TOOL_HEAD_CHARS: usize = 500;
/// The newest tool messages are never touched (the model is still working
/// with them).
const PROTECTED_RECENT_TOOL_MSGS: usize = 2;

/// Truncate stale tool outputs in `messages` when they exceed
/// [`MAX_TOOL_HISTORY_CHARS`]. Oldest first, newest
/// [`PROTECTED_RECENT_TOOL_MSGS`] untouched. Each truncated message keeps
/// a head snippet plus an omission notice so the model knows data was cut.
///
/// This mutates only the live context the model sees; the trajectory keeps
/// full records separately.
pub(super) fn compact_stale_tool_outputs(messages: &mut [Message]) {
    let total: usize = messages
        .iter()
        .filter(|m| m.role == "tool")
        .map(|m| m.content.chars().count())
        .sum();
    if total <= MAX_TOOL_HISTORY_CHARS {
        return;
    }
    // Indices of tool messages, oldest first; skip the protected tail.
    let mut tool_idx: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "tool")
        .map(|(i, _)| i)
        .collect();
    if tool_idx.len() <= PROTECTED_RECENT_TOOL_MSGS {
        return;
    }
    tool_idx.truncate(tool_idx.len() - PROTECTED_RECENT_TOOL_MSGS);

    let mut over = total.saturating_sub(MAX_TOOL_HISTORY_CHARS);
    for i in tool_idx {
        if over == 0 {
            break;
        }
        // Idempotence (prompt-cache hygiene): a message an earlier
        // pass already truncated carries the marker; truncating it
        // AGAIN would rewrite its bytes a second time (the head is
        // re-cut and the omission count changes), invalidating the
        // cached prefix behind it on a later step for a saving of
        // ~zero — its surviving form is already near the head size.
        if messages[i].content.contains("[older tool output truncated:") {
            continue;
        }
        let len = messages[i].content.chars().count();
        if len <= TRUNCATED_TOOL_HEAD_CHARS {
            continue;
        }
        let head: String = messages[i]
            .content
            .chars()
            .take(TRUNCATED_TOOL_HEAD_CHARS)
            .collect();
        let omitted = len - TRUNCATED_TOOL_HEAD_CHARS;
        messages[i].content = format!(
            "{head}\n…[older tool output truncated: {omitted} chars omitted to save context]"
        );
        over = over.saturating_sub(omitted);
    }
}

/// Aggressive one-shot compaction after the provider reports a
/// context overflow: first the cheap stale-tool-output truncation,
/// then drop the oldest droppable messages after the leading system
/// prefix, keeping the newest [`OVERFLOW_KEEP_RECENT`]. Tool-call
/// integrity is preserved: dropping an assistant message also drops
/// its tool results, and any tool result left orphaned by the drop is
/// removed (providers reject orphaned calls/results). A system note
/// marks the gap when anything was dropped.
const OVERFLOW_KEEP_RECENT: usize = 6;

pub(super) fn compact_for_overflow(messages: &mut Vec<Message>) {
    compact_stale_tool_outputs(messages);
    let prefix = messages
        .iter()
        .take_while(|m| m.role == "system")
        .count();
    if messages.len() <= prefix + OVERFLOW_KEEP_RECENT {
        return;
    }
    let drop_end = messages.len() - OVERFLOW_KEEP_RECENT;
    let dropped: Vec<Message> = messages.drain(prefix..drop_end).collect();
    let dropped_count = dropped.len();
    // Remove tool results whose assistant call was just dropped.
    let dropped_ids: std::collections::HashSet<&str> = dropped
        .iter()
        .filter_map(|m| m.tool_calls.as_ref())
        .flatten()
        .map(|c| c.id.as_str())
        .collect();
    if !dropped_ids.is_empty() {
        messages.retain(|m| {
            m.role != "tool"
                || m.tool_call_id
                    .as_deref()
                    .map(|id| !dropped_ids.contains(id))
                    .unwrap_or(true)
        });
    }
    // Never leave a lone tool message at the head of the kept range:
    // its call is gone, so the provider would reject the request.
    while messages.len() > prefix && messages[prefix].role == "tool" {
        messages.remove(prefix);
    }
    if dropped_count > 0 {
        messages.insert(
            prefix,
            Message::system(
                "Earlier messages were dropped by automatic context compaction \
                 after the provider reported context overflow. Continue from the \
                 recent messages still present; re-read files or re-run tools if \
                 missing detail matters.",
            ),
        );
    }
}

/// Execute one assistant turn's tool calls, returning
/// `(call, observation, is_error)` in the original call order.
///
/// Parallel mode fans out via `tokio::spawn` (one slow or failing tool
/// cannot block the rest); a panicking task becomes an error observation,
/// never a broken turn.

pub(super) async fn execute_calls(
    shared: &Shared,
    parsed_calls: &[ParsedToolCall],
) -> Vec<(ToolCall, String, bool, Option<std::time::Duration>)> {
    // Focus, pointer and keyboard are shared. A read after a click must see its result.
    if !shared.config.parallel_tools
        || parsed_calls.len() < 2
        || parsed_calls.iter().any(|pc| pc.name.starts_with("desktop_") || pc.name == "cua_computer")
    {
        let mut out = Vec::with_capacity(parsed_calls.len());
        for pc in parsed_calls {
            // Stop pressed mid-batch: do not START any further
            // (side-effecting) calls. The remaining calls still get
            // a cancelled error observation each, in original order,
            // so transcript pairing (a tool message for every call)
            // holds. Duration is None: the call never ran, so there
            // is nothing honest to measure (Q4 F5).
            if crate::harness::cancel::is_cancelled() {
                out.push((
                    ToolCall {
                        id: pc.id.clone(),
                        name: pc.name.clone(),
                        arguments: pc.arguments.clone(),
                        thought_signature: pc.thought_signature.clone(),
                    },
                    format!(
                        "Error: tool '{}' was not executed because the turn was cancelled",
                        pc.name
                    ),
                    true,
                    None,
                ));
                continue;
            }
            out.push(execute_one(shared, pc).await);
        }
        return out;
    }

    // Parallel execution crosses a spawn boundary per call, and
    // task-locals do not propagate into spawned tasks: without
    // re-scoping, identity-sensitive tools in a multi-call turn
    // silently lost the turn's contexts (browser_* fell back to the
    // shared "default" bot, remember_fact/goal_* had no identity,
    // deep_research lost its LLM). Snapshot the contexts once and
    // re-scope them inside every spawned task — the same treatment
    // background subagents already get.
    let caps = CapturedContexts::capture();
    let mut set: JoinSet<(usize, (ToolCall, String, bool, Option<std::time::Duration>))> =
        JoinSet::new();
    // Map each spawned task's tokio Id back to its call index, so a
    // task that fails to join (panic outside `execute_one`'s own
    // catch, abort) still lands in ITS OWN slot — a bare `JoinError`
    // carries no index, and guessing the first empty slot writes the
    // error under the wrong call and leaves the real slot empty.
    let mut task_index: std::collections::HashMap<tokio::task::Id, usize> =
        std::collections::HashMap::new();
    for (i, pc) in parsed_calls.iter().enumerate() {
        let shared = shared.clone();
        let pc = pc.clone();
        let caps = caps.clone();
        let handle = set.spawn(async move {
            let outcome = caps
                .scope_around(async move { execute_one(&shared, &pc).await })
                .await;
            (i, outcome)
        });
        task_index.insert(handle.id(), i);
    }
    let mut ordered: Vec<Option<(ToolCall, String, bool, Option<std::time::Duration>)>> =
        (0..parsed_calls.len()).map(|_| None).collect();
    while let Some(joined) = set.join_next_with_id().await {
        match joined {
            Ok((_id, (i, outcome))) => {
                if i < ordered.len() {
                    ordered[i] = Some(outcome);
                }
            }
            Err(e) => {
                // A JoinError becomes that call's error observation,
                // in that call's own slot (resolved via the task Id).
                // Duration is None: the task failed to join, so its
                // runtime is unknowable (Q4 F5).
                if let Some(idx) = task_index.remove(&e.id()) {
                    if idx < ordered.len() && ordered[idx].is_none() {
                        let pc = &parsed_calls[idx];
                        ordered[idx] = Some((
                            ToolCall {
                                id: pc.id.clone(),
                                name: pc.name.clone(),
                                arguments: pc.arguments.clone(),
                                thought_signature: pc.thought_signature.clone(),
                            },
                            format!("Error: tool task failed to complete: {e}"),
                            true,
                            None,
                        ));
                    }
                }
            }
        }
    }
    // Every slot is filled by construction (success outcomes carry
    // their index, `execute_one` converts panics to observations,
    // and JoinErrors are mapped back via the task Id). The fallback
    // is belt-and-braces only: an error observation, never a panic.
    ordered
        .into_iter()
        .enumerate()
        .map(|(i, o)| {
            o.unwrap_or_else(|| {
                let pc = &parsed_calls[i];
                (
                    ToolCall {
                        id: pc.id.clone(),
                        name: pc.name.clone(),
                        arguments: pc.arguments.clone(),
                        thought_signature: pc.thought_signature.clone(),
                    },
                    "Error: tool task failed to complete".to_string(),
                    true,
                    None,
                )
            })
        })
        .collect()
}
