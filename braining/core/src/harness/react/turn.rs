use super::*;

impl ReActLoop {
    /// Drive the model/tool loop until the model answers without requesting
    /// a tool. Mirrors `ReActLoop._run_live_turn`.
    pub async fn run_turn(&mut self, prompt: &str) -> Result<TurnResult, AgentError> {
        if let Some(system) = &self.shared.config.system_prompt {
            if !system.trim().is_empty() {
                self.messages.push(Message::system(system.clone()));
            }
        }
        // Deferred tool loading (ToolDeck): when the deck serves this
        // turn (no legacy selector installed — the production shape),
        // the system prompt carries the compact tool index (names +
        // one-line descriptions), so the model knows its full reach
        // while only core schemas are presented. The block is static
        // for the whole turn (later discoveries do not rewrite it).
        //
        // `sys_boundary` tracks where the system message's
        // byte-stable region ends AFTER seating, for the prompt-cache
        // boundary mark below.
        let mut sys_boundary: Option<usize> = self.shared.config.tool_index_at;
        if self.shared.selector.is_none() {
            if let Some(index) = self.shared.deck.index_block(&self.shared.tool_schemas) {
                match self.messages.last_mut() {
                    Some(last) if last.role == "system" => {
                        // Seat the index at the end of the system
                        // prompt's stable region when the composer
                        // marked one (`tool_index_at`): the index is
                        // byte-identical across a bot's turns, so
                        // inside the stable region it joins the
                        // prefix provider caches can reuse on later
                        // turns. Appended after the volatile tail
                        // (the fallback below, and the only option
                        // for prompts whose layout the composer did
                        // not mark) it could never be part of that
                        // shared prefix. An offset that does not
                        // land on a char boundary of THIS message
                        // (a caller paired it with a different
                        // prompt) falls back to appending — the
                        // index is never lost, only seated late.
                        let at = self.shared.config.tool_index_at.filter(|&at| {
                            at <= last.content.len() && last.content.is_char_boundary(at)
                        });
                        match at {
                            Some(at) => {
                                let mut seated =
                                    String::with_capacity(last.content.len() + index.len() + 2);
                                seated.push_str(&last.content[..at]);
                                seated.push_str("\n\n");
                                seated.push_str(&index);
                                seated.push_str(&last.content[at..]);
                                last.content = seated;
                                // The seated index is part of the
                                // stable region: the boundary moves
                                // past it ("\n\n" + index bytes).
                                sys_boundary = Some(at + 2 + index.len());
                            }
                            None => {
                                last.content.push_str("\n\n");
                                last.content.push_str(&index);
                            }
                        }
                    }
                    _ => self.messages.insert(0, Message::system(index)),
                }
            }
        }
        // Mark the prompt-cache boundary on the leading system
        // message: everything before it is byte-identical across
        // this bot's turns, everything after it is per-turn volatile
        // content. The wiring adapter lifts the mark into the
        // provider request; the Anthropic client splits its cache
        // breakpoints there so the stable head survives the volatile
        // tail's churn (a memory save, a goal step, the clock
        // rolling over) instead of missing the whole system block.
        // Only applied when the leading message is the composed
        // system prompt this config describes (an index-only system
        // inserted above keeps no mark) and the offset lands on a
        // char boundary of its final content.
        if let Some(first) = self.messages.first_mut() {
            if first.role == "system" && first.cache_boundary.is_none() {
                if let Some(b) = sys_boundary.filter(|&b| {
                    b <= first.content.len() && first.content.is_char_boundary(b)
                }) {
                    first.cache_boundary = Some(b);
                }
            }
        }
        let mut opening = Message::user(prompt);
        opening.images = self.shared.config.initial_images.clone();
        self.messages.push(opening);

        self.controller.reset();
        self.controller.max_turns = self.shared.config.max_turns;
        // Loop guard: fresh evidence for the new prompt (the loop
        // object is reused across prompts in some embeddings).
        lock_guard(&self.shared).reset(self.shared.config.max_turns);
        self.ledger = TokenLedger::default();
        self.budget_exceeded = false;
        self.budget_spend = 0;
        self.budget_charges = 0;
        // Fixed presentation of THIS turn, for budget counting (see
        // `charge_budget`): the leading system messages (prompt +
        // deck index) plus the schemas presented at the first step,
        // estimated with the codebase's chars/4 rule. Measured from
        // the turn's actual composition, so it tracks catalog growth
        // instead of baking in a constant sized for a smaller deck.
        self.budget_static_tokens = {
            let sys_chars: usize = self
                .messages
                .iter()
                .take_while(|m| m.role == "system")
                .map(|m| m.content.chars().count())
                .sum();
            let presented = if self.shared.selector.is_some() {
                select_or_all(self.shared.selector.as_ref(), prompt, &self.shared.tool_schemas)
            } else if self.shared.deck.enabled() {
                self.shared.deck.presented(&self.shared.tool_schemas)
            } else {
                self.shared.tool_schemas.clone()
            };
            (sys_chars / 4 + ToolSelector::estimate_tokens(&presented)) as u64
        };

        // Turn watchdog (BITE 1, `harness::watchdog`): supervises
        // the loop's two long awaits below (the LLM stream and each
        // tool batch). Progress = the events the harness already
        // emits. When a progress sink exists, tap it: every phase
        // (streamed tokens included) feeds the clock on its way to
        // the real sink. The loop additionally notes its own step
        // boundaries directly, so silent turns (progress = None —
        // cron, channels) are supervised identically. The original
        // sender is restored before every return out of this fn.
        let watchdog = TurnWatchdog::new(self.shared.config.watchdog);
        let park_check: Arc<dyn Fn() -> bool + Send + Sync> =
            self.shared.park_check.clone().unwrap_or_else(|| Arc::new(|| false));
        let saved_progress = self.shared.config.progress.take();
        // Delivery guarantee (bug hunt 2026-11-05): the tap's
        // forwarder is SEALED and AWAITED before every return out
        // of this fn (see `flush_tap`), so when `run_turn` returns,
        // every phase the turn emitted has been delivered to the
        // caller's sink (or the sink is gone) — consumers that
        // drain the sink synchronously at turn end (the DM SSE
        // path's `try_recv` drain before its terminal events) rely
        // on exactly that. The seal — not tap-channel close — is
        // the drain trigger: a detached background subagent holds
        // a `Shared` clone whose config still carries a tap sender
        // clone (`spawn_subagent_background`), so waiting for all
        // senders to drop could stall the turn for the subagent's
        // whole budget. A phase emitted into the tap after the
        // seal (only possible from such a detached holder) is
        // dropped with the tap — it was never ordered against the
        // turn's own phases.
        let mut tap_flush: Option<TapFlush> = None;
        if let Some(orig) = saved_progress.clone() {
            let (tap_tx, mut tap_rx) =
                tokio::sync::mpsc::unbounded_channel::<TurnPhase>();
            let (seal_tx, mut seal_rx) = tokio::sync::oneshot::channel::<()>();
            let tap_wd = watchdog.clone();
            let handle = tokio::spawn(async move {
                loop {
                    tokio::select! {
                        biased;
                        _ = &mut seal_rx => {
                            // Sealed: every send the turn itself
                            // made happened-before the seal, so the
                            // remainder is already queued — drain it
                            // and finish.
                            while let Ok(p) = tap_rx.try_recv() {
                                tap_wd.note_phase(&p);
                                if orig.send(p).is_err() {
                                    return;
                                }
                            }
                            break;
                        }
                        p = tap_rx.recv() => match p {
                            Some(p) => {
                                tap_wd.note_phase(&p);
                                if orig.send(p).is_err() {
                                    break;
                                }
                            }
                            None => break,
                        },
                    }
                }
            });
            tap_flush = Some((seal_tx, handle));
            self.shared.config.progress = Some(tap_tx);
        }
        let mut wd_cut: Option<CutReason> = None;

        let max_turns = self.shared.config.max_turns;
        let mut echo_nudged = false;
        // Context-overflow recovery is a ONE-SHOT: compact + retry
        // once; a second overflow surfaces the structured error.
        let mut overflow_recovered = false;
        let mut plan_gate_fired = false;
        // Deliverable guard (Part B defect B1): when the prompt names
        // an output file, the turn tracks whether it was actually
        // written — a draft nudge at two-thirds of the step budget,
        // and a one-time bounce if the model tries to finish without
        // ever writing it. Since the Part B re-run (finding N1) the
        // tracked state is the LAST write (path + content), not a
        // boolean: a first write holding only a draft/placeholder no
        // longer counts as the deliverable being done.
        let deliverable = deliverable_file_named_in(prompt);
        let mut deliverable_last_write: Option<(String, String)> = None;
        let mut draft_nudged = false;
        let mut deliverable_gate_fired = false;
        let mut deliverable_finalize_fired = false;
        // Poll damping (finding N2): the (job id, streak) of
        // consecutive polls of one still-running background job —
        // the streak's second and later polls get a compact
        // observation instead of the full status payload again.
        let mut last_poll: Option<(String, u32)> = None;
        // Transcript grounding (finding N3): how many
        // youtube_transcript calls this turn made, whether any of
        // them returned caption cues, and whether the grounding
        // gate has already bounced once.
        let mut transcript_calls: usize = 0;
        let mut transcript_got_cues = false;
        let mut transcript_gate_fired = false;
        // Research integrity (finding F2): the per-turn source
        // ledger — which external sources this turn actually
        // opened — and whether the integrity gate has already
        // bounced once.
        let mut source_ledger = SourceLedger::default();
        let mut research_gate_fired = false;
        // Goal evidence (P4): steps this turn claimed done via
        // goal_progress, judged at finalize against the pointers
        // this turn's own tools produced — one bounce, same
        // discipline as the gates above.
        let mut goal_evidence = GoalEvidenceTracker::default();
        let mut goal_evidence_gate_fired = false;
        // Plan-approval gate (P3): whether this turn already
        // parked on its first published plan. The gate itself is
        // opt-in per bot and OFF by default — see
        // `plan_gate_decision`.
        let mut plan_gate_parked = false;
        let mut tool_steps: usize = 0;
        let draft_threshold = (max_turns * 2 / 3).max(1);
        let mut trace: Vec<ReactStep> = Vec::new();
        let mut final_text = String::new();
        let mut error: Option<String> = None;
        let mut stop_reason = "ok".to_string();
        let mut broke = false;

        for _ in 0..max_turns {
            // User stop (desktop Stop button): end the turn at the
            // step boundary — a running tool is never killed
            // mid-flight, but no further step starts. Whatever the
            // trace already holds is the answer.
            if crate::harness::cancel::is_cancelled() {
                final_text = trace
                    .last()
                    .and_then(|s| s.observation.clone())
                    .unwrap_or_default();
                stop_reason = "cancelled".to_string();
                broke = true;
                break;
            }

            // Spend ceiling: stop spending, keep the last observation.
            // Counted spend (see `charge_budget`), not the raw billed
            // sum: the fixed presentation is counted once per turn.
            if let Some(budget) = self.shared.config.token_budget {
                if self.budget_spend >= budget {
                    error = Some(format!(
                        "Token budget of {budget} exhausted after {} counted tokens.",
                        self.budget_spend
                    ));
                    self.budget_exceeded = true;
                    final_text = trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
                    stop_reason = "budget_exhausted".to_string();
                    broke = true;
                    break;
                }
            }

            // Presentation precedence: an explicitly installed
            // selector keeps the legacy prompt-keyed pruning; with
            // no selector (production), the ToolDeck presents
            // core ∪ discovered when the scoped list is large, and
            // the full list otherwise. Reachability never depends
            // on this choice — execution validates against the full
            // `tool_schemas` either way.
            let schemas = if self.shared.selector.is_some() {
                select_or_all(self.shared.selector.as_ref(), prompt, &self.shared.tool_schemas)
            } else if self.shared.deck.enabled() {
                self.shared.deck.presented(&self.shared.tool_schemas)
            } else {
                self.shared.tool_schemas.clone()
            };
            // Microcompaction: stale tool outputs are truncated before the
            // model sees them again, so long turns don't drown in old logs.
            compact_stale_tool_outputs(&mut self.messages);
            // Real phase: the model is now reasoning / deciding the next step.
            emit_phase(&self.shared.config.progress, TurnPhase::new("reasoning"));
            watchdog.set_activity("reasoning");
            let resp: LlmResponse = match await_supervised(
                crate::harness::cancel::await_cancellable(
                    self.shared.llm.stream_with_tools(
                        &self.messages,
                        &schemas,
                        self.shared.config.progress.as_ref(),
                    ),
                ),
                &watchdog,
                &*park_check,
            )
            .await
            {
                StepOutcome::Done(Some(r)) => match r {
                    Ok(r) => r,
                    Err(e) => {
                        // Context-overflow recovery: compact the
                        // context once and retry the call once. The
                        // tap/progress stay live (the turn continues);
                        // a second overflow falls through to the
                        // normal error path below — never a loop.
                        if !overflow_recovered {
                            let is_overflow = matches!(
                                &e,
                                AgentError::Llm(le)
                                    if le.kind
                                        == crate::harness::types::LlmErrorKind::ContextOverflow
                            );
                            if is_overflow {
                                overflow_recovered = true;
                                compact_for_overflow(&mut self.messages);
                                continue;
                            }
                        }
                        self.shared.config.progress = saved_progress;
                        flush_tap(tap_flush).await;
                        // A provider error caused by cancellation
                        // (the cancellable stream lost the race) is
                        // still a cancelled turn: drain its spawned
                        // background jobs before leaving.
                        if crate::harness::cancel::is_cancelled() {
                            drain_spawned_jobs(&self.shared).await;
                        }
                        // Preserve the structured LlmError intact —
                        // stringifying here would throw away the
                        // classification the wiring seam just made.
                        return Err(e);
                    }
                },
                StepOutcome::WatchdogCut(cut) => {
                    // The model stream wedged (or the turn hit its
                    // total cap) before answering: cut it. The
                    // trace's completed steps feed the cut notice
                    // composed at the end of the turn.
                    emit_phase(
                        &self.shared.config.progress,
                        TurnPhase::with_detail("watchdog_cut", &cut.describe()),
                    );
                    stop_reason = cut.stop_reason().to_string();
                    wd_cut = Some(cut);
                    broke = true;
                    break;
                }
                StepOutcome::Done(None) => {
                    // Stopped mid-generation: the partial stream is
                    // dropped; the trace's last observation stands
                    // as the (possibly empty) answer.
                    final_text = trace
                        .last()
                        .and_then(|s| s.observation.clone())
                        .unwrap_or_default();
                    stop_reason = "cancelled".to_string();
                    broke = true;
                    break;
                }
            };

            // The model answered: that is progress, whatever it
            // decided (more tools, or the final answer).
            watchdog.note("reasoning");

            if let Some(usage) = &resp.usage {
                self.ledger.record_usage(usage);
                self.charge_budget(usage.input_tokens, usage.output_tokens);
            }

            if resp.tool_calls.is_empty() {
                // Echo guard: a weak reply sometimes just repeats the
                // last tool result verbatim (e.g. pastes the raw search
                // JSON as the "answer"). Nudge ONCE to synthesize or
                // retry differently instead of accepting the dump.
                if !echo_nudged
                    && trace
                        .iter()
                        .filter_map(|s| s.observation.as_deref())
                        .any(|obs| is_tool_echo(&resp.content, obs))
                {
                    echo_nudged = true;
                    self.messages.push(Message::assistant(&resp.content));
                    self.messages.push(Message::user(TOOL_ECHO_NUDGE));
                    continue;
                }
                // Plan-completion gate: if this session's plan still
                // has open steps, the model must confront them ONCE
                // before its answer is accepted — finish them now, or
                // disclose them by name in the final answer. Mirrors
                // the echo guard: one bounce, then the next final
                // answer stands whatever it says (no hostage-taking).
                if !plan_gate_fired {
                    if let Some(note) = plan_gate_note_for_turn(&self.shared) {
                        plan_gate_fired = true;
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages.push(Message::user(&note));
                        continue;
                    }
                }
                // Deliverable gate: the prompt named an output file
                // and the model is finishing without ever writing it
                // this turn — bounce ONCE to write it from what the
                // turn gathered, then the next final answer stands
                // whatever it says (no hostage-taking, same as the
                // gates above). Live evidence: Part B task B1 ended
                // with its named report file never written.
                if !deliverable_gate_fired {
                    if let Some(file) = &deliverable {
                        if deliverable_last_write.is_none() {
                            deliverable_gate_fired = true;
                            self.messages.push(Message::assistant(&resp.content));
                            self.messages
                                .push(Message::user(&deliverable_final_nudge(file)));
                            continue;
                        }
                    }
                }
                // Deliverable finalize gate (N1): the file WAS
                // written, but its latest content is only a draft /
                // placeholder — bounce ONCE to replace it with the
                // final content before finishing. The Part B re-run's
                // B1 ended with an 82-byte "Drafting in progress..."
                // stub in the file and the whole report in chat
                // because the old boolean guard had already latched.
                if !deliverable_finalize_fired {
                    if let Some(file) = &deliverable {
                        if deliverable_last_write.is_some()
                            && !deliverable_is_final(&deliverable_last_write)
                        {
                            deliverable_finalize_fired = true;
                            self.messages.push(Message::assistant(&resp.content));
                            self.messages
                                .push(Message::user(&deliverable_finalize_nudge(file)));
                            continue;
                        }
                    }
                }
                // Transcript grounding gate (finding N3): the model
                // is finishing an answer carrying segment
                // timestamps, but EVERY youtube_transcript call this
                // turn failed or returned no cues — those timestamps
                // can only come from parametric memory. Bounce ONCE
                // to strip them or disclose the missing transcript;
                // the next answer stands whatever it says. A turn
                // that obtained cues, or an answer without a
                // timestamp list, passes untouched.
                if !transcript_gate_fired
                    && transcript_calls > 0
                    && !transcript_got_cues
                    && answer_has_segment_timestamps(&resp.content)
                {
                    transcript_gate_fired = true;
                    // Learning loop: the bounce drafts a lesson for
                    // the owner to review (best-effort, no behaviour
                    // change to the gate itself).
                    crate::tools::lessons::draft_gate_lesson(
                        "transcript",
                        &self.shared.config.session_id.clone(),
                    );
                    self.messages.push(Message::assistant(&resp.content));
                    self.messages.push(Message::user(TRANSCRIPT_GROUNDING_NUDGE));
                    continue;
                }
                // Research-integrity gate (finding F2): the model
                // is finishing an answer — or a deliverable file —
                // that cites sources this turn never opened (the
                // B1 shape: the report cited the canonical caching
                // page, surfaced by search, while nothing was ever
                // fetched and the mechanism described was wrong).
                // Bounce ONCE to open the cited sources and revise,
                // or to drop the citations and label the claims
                // unverified; the next answer stands whatever it
                // says. The deliverable file's content is judged by
                // the same ledger at this same finalize point — no
                // separate path (the N1 write-back below still owns
                // landing the final text in the file).
                if !research_gate_fired {
                    let violation = research_violation_for_text(&resp.content, &source_ledger)
                        .or_else(|| {
                            deliverable_last_write.as_ref().and_then(|(_, content)| {
                                research_violation_for_text(content, &source_ledger)
                            })
                        });
                    if let Some(violation) = violation {
                        research_gate_fired = true;
                        crate::tools::lessons::draft_gate_lesson(
                            "research",
                            &self.shared.config.session_id.clone(),
                        );
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages
                            .push(Message::user(&research_grounding_nudge(&violation)));
                        continue;
                    }
                    // Research-QA gate (research-QA wave): a
                    // deep_research verdict pack this turn flagged
                    // claims CONTESTED / SINGLE_SOURCE, and the
                    // answer asserts one plainly — no flag, no both
                    // sides. Same one-bounce latch as F2 above: the
                    // next answer stands whatever it says.
                    if let Some(qa_violation) =
                        qa_flag_violation_for_text(&resp.content, &source_ledger)
                    {
                        research_gate_fired = true;
                        crate::tools::lessons::draft_gate_lesson(
                            "research_qa",
                            &self.shared.config.session_id.clone(),
                        );
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages
                            .push(Message::user(&qa_flag_nudge(&qa_violation)));
                        continue;
                    }
                }
                // Goal-evidence gate (P4): the model marked goal
                // steps done in this turn without evidence pointers
                // this turn's work produced — the completion-claim
                // twin of the research gate above. Bounce ONCE to
                // attach real pointers (or to stop claiming the
                // step); the next answer stands whatever it says.
                // Subagent children are exempt, like the plan gate:
                // their claims settle through the parent's turn.
                // Chitchat and turns that never touch goal_progress
                // record no claims and pass silently.
                if !goal_evidence_gate_fired && self.shared.subagent_depth == 0 {
                    if let Some(violation) = goal_evidence.violation() {
                        goal_evidence_gate_fired = true;
                        crate::tools::lessons::draft_gate_lesson(
                            "goal_evidence",
                            &self.shared.config.session_id.clone(),
                        );
                        self.messages.push(Message::assistant(&resp.content));
                        self.messages
                            .push(Message::user(&goal_evidence_nudge(&violation)));
                        continue;
                    }
                }
                // Real phase: no more tools — the model is writing the final answer.
                emit_phase(&self.shared.config.progress, TurnPhase::new("writing"));
                final_text = resp.content.clone();
                self.messages.push(Message::assistant(&final_text));
                broke = true;
                break;
            }

            // Record the assistant turn (with its tool calls) before executing.
            self.messages.push(Message {
                role: "assistant".to_string(),
                content: resp.content.clone(),
                tool_calls: Some(
                    resp.tool_calls
                        .iter()
                        .map(|tc| ToolCall { id: tc.id.clone(), name: tc.name.clone(), arguments: tc.arguments.clone(), thought_signature: tc.thought_signature.clone() })
                        .collect(),
                ),
                tool_call_id: None,
                images: Vec::new(),
                cache_boundary: None,
            });

            // If the model streamed preamble text before deciding to
            // call tools, seal it as a narration segment: the UI moves
            // it into the Thoughts timeline and starts a fresh bubble
            // for whatever comes next, instead of letting it vanish
            // when the final answer replaces the streamed text.
            if !resp.content.trim().is_empty() {
                emit_phase(&self.shared.config.progress, TurnPhase::new("segment_end"));
            }

            let thought = resp.thought.clone().unwrap_or_default();
            // Real phases: one per tool the model actually requested, emitted
            // just before execution. Web-research tools read as `searching`.
            // The detail carries a short argument summary ("web_search ·
            // rust 1.92 release") so the UI shows HOW the tool is being
            // used, not just its name.
            for tc in &resp.tool_calls {
                let phase = if is_search_tool(&tc.name) { "searching" } else { "tool_call" };
                let detail = match summarize_tool_args(&tc.arguments) {
                    Some(summary) => format!("{} \u{b7} {}", tc.name, summary),
                    None => tc.name.clone(),
                };
                emit_phase(
                    &self.shared.config.progress,
                    TurnPhase::with_detail(phase, &detail),
                );
            }
            // The batch starts now: it gets a full no-progress
            // window from here, and the watchdog activity names the
            // tools it would die in.
            watchdog.note(&format!(
                "tool_call:{}",
                resp.tool_calls
                    .iter()
                    .map(|c| c.name.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            ));
            let outcomes = match await_supervised(
                execute_calls(&self.shared, &resp.tool_calls),
                &watchdog,
                &*park_check,
            )
            .await
            {
                StepOutcome::Done(outcomes) => outcomes,
                StepOutcome::WatchdogCut(cut) => {
                    // A tool in this batch never returned (H1's
                    // disease). The batch future is dropped — the
                    // in-flight calls are aborted — and every call
                    // in the batch is recorded with a cut
                    // observation instead: the transcript stays
                    // paired (one tool message per call) and the
                    // turn resolves visibly below instead of
                    // hanging. Results of any calls that did finish
                    // inside the batch are discarded with it; the
                    // observation says exactly that.
                    let desc = cut.describe();
                    emit_phase(
                        &self.shared.config.progress,
                        TurnPhase::with_detail("watchdog_cut", &desc),
                    );
                    stop_reason = cut.stop_reason().to_string();
                    wd_cut = Some(cut);
                    resp.tool_calls
                        .iter()
                        .map(|pc| {
                            (
                                ToolCall {
                                    id: pc.id.clone(),
                                    name: pc.name.clone(),
                                    arguments: pc.arguments.clone(),
                                    thought_signature: pc.thought_signature.clone(),
                                },
                                format!(
                                    "Error: tool '{}' was cut by the turn watchdog ({desc}) before it completed; its result, if any, was discarded.",
                                    pc.name
                                ),
                                true,
                                // Q4 F5: no duration — the cut
                                // aborted the batch future, so the
                                // calls' runtimes are unknowable.
                                None,
                            )
                        })
                        .collect()
                }
            };
            // The batch landed (or was cut): progress either way —
            // the turn now moves on with what it has.
            watchdog.note("reasoning");
            // Real phase: each tool's result just landed (success or failure).
            for (call, _observation, is_error, _duration) in &outcomes {
                let detail = if *is_error {
                    format!("{}:error", call.name)
                } else {
                    call.name.clone()
                };
                emit_phase(
                    &self.shared.config.progress,
                    TurnPhase::with_detail("tool_result", &detail),
                );
            }

            let sig: Vec<(String, Value)> = resp
                .tool_calls
                .iter()
                .map(|tc| (tc.name.clone(), tc.arguments.clone()))
                .collect();
            let mut turn_observations: Vec<String> = Vec::with_capacity(outcomes.len());
            // Plan gate (P3): did THIS batch publish a plan? Set
            // inside the recording loop below; the park check runs
            // once the whole batch is recorded.
            let mut plan_published_this_batch = false;

            // Loop guard: snapshot the deliverable's content digest
            // before this batch is recorded — a change across the
            // batch is one of the P1 progress sources (DESIGN §9.7)
            // that dispatch itself cannot see.
            let deliverable_digest_before = deliverable_last_write
                .as_ref()
                .map(|(path, content)| (path.clone(), loop_guard::digest(content)));

            // Recording stays strictly sequential in the original
            // tool_calls order, however the calls were executed.
            for (call, mut observation, _is_error, duration) in outcomes {
                // Poll damping (finding N2): a parent polling the
                // SAME still-running background job back-to-back
                // gets the compact "still running, nothing new"
                // observation from the second poll on — the full
                // payload was already shown and has not changed.
                // Any other call (or the job finishing) resets the
                // streak, and a finished job's full outcome always
                // passes through untouched.
                if is_subagent_poll(&call.name) {
                    let id = call
                        .arguments
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if !id.is_empty()
                        && observation_job_status(&observation).as_deref() == Some("running")
                    {
                        let streak = match &last_poll {
                            Some((prev, n)) if *prev == id => n + 1,
                            _ => 1,
                        };
                        if streak >= 2 {
                            observation = still_running_compact_observation(&id);
                        }
                        last_poll = Some((id, streak));
                    } else {
                        last_poll = None;
                    }
                } else {
                    last_poll = None;
                }
                // Transcript tracking (finding N3): remember whether
                // this turn ever obtained caption cues — the finish
                // gate below judges the final answer against it.
                if call.name == "youtube_transcript" {
                    transcript_calls += 1;
                    if !_is_error && observation_has_cues(&observation) {
                        transcript_got_cues = true;
                    }
                }
                // Source ledger (finding F2): every tool result
                // passes through here — record what this call
                // actually opened, so the finalize-time integrity
                // gate can judge the answer's citations against it.
                source_ledger.record(&call, &observation, _is_error);
                // Goal evidence (P4): the same recording point
                // feeds the completion-claim tracker.
                goal_evidence.record(&call, &observation, _is_error);
                // Plan gate (P3): a successfully published plan in
                // this batch arms the park check below.
                if call.name == "update_plan" && !_is_error {
                    plan_published_this_batch = true;
                }
                if let Some(file) = &deliverable {
                    if call.name == "file_write"
                        && !_is_error
                        && write_targets_file(&call.arguments, file)
                    {
                        // The LAST write governs the guard state: a
                        // later write can finalize a draft — or
                        // regress a final file back to a stub (N1).
                        let path = call
                            .arguments
                            .get("path")
                            .and_then(Value::as_str)
                            .unwrap_or(file.as_str())
                            .to_string();
                        let content = call
                            .arguments
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        deliverable_last_write = Some((path, content));
                    }
                }
                turn_observations.push(observation.clone());
                trace.push(ReactStep {
                    thought: thought.clone(),
                    action: Some(call.clone()),
                    observation: Some(observation.clone()),
                });
                self.trajectory.record_step_with_duration(
                    thought.clone(),
                    Some(call.name.clone()),
                    Some(call.arguments.clone()),
                    Some(observation.clone()),
                    duration.map(|d| d.as_millis() as u64),
                );
                // Only the model's copy is capped (see
                // `cap_tool_result`): the trace, trajectory, source
                // ledger and goal-evidence tracker above all keep
                // the full observation.
                self.messages
                    .push(Message::tool(&call.id, &cap_tool_result(&observation)));
            }

            // Watchdog cut (BITE 1): the batch just recorded was
            // the cut one — the turn ends here with the cut notice
            // composed at the end of the turn; it does not continue
            // to another model step and does not pass through the
            // smart-exit guard (the cut already named the outcome).
            if wd_cut.is_some() {
                broke = true;
                break;
            }

            // --- plan-approval gate (P3, opt-in per bot, default
            // OFF) ------------------------------------------------
            // This batch published a plan and the owner enabled
            // the gate for this bot: park until the owner approves,
            // edits, or declines it. `plan_gate_decision` returns
            // None when the gate does not apply (off, no bot
            // context, subagent child, single-step plan) — the
            // turn then continues exactly as it always has.
            if plan_published_this_batch
                && !plan_gate_parked
                && self.shared.subagent_depth == 0
            {
                plan_gate_parked = true;
                match plan_gate_decision(&self.shared, &watchdog, &*park_check).await {
                    Some(PlanGateOutcome::Proceed) => {
                        self.messages.push(Message::user(PLAN_GATE_APPROVED_NOTE));
                    }
                    Some(PlanGateOutcome::ProceedEdited) => {
                        self.messages.push(Message::user(PLAN_GATE_EDITED_NOTE));
                    }
                    Some(PlanGateOutcome::Declined(note)) => {
                        // The plan must NOT execute: end the turn
                        // with one tool-less call so the bot
                        // confirms in character, or the fixed
                        // fallback line when that call yields
                        // nothing. No further tool batch runs.
                        self.messages.push(Message::user(&note));
                        watchdog.note("writing");
                        let text = match await_supervised(
                            crate::harness::cancel::await_cancellable(
                                self.shared.llm.stream_with_tools(
                                    &self.messages,
                                    &[],
                                    self.shared.config.progress.as_ref(),
                                ),
                            ),
                            &watchdog,
                            &*park_check,
                        )
                        .await
                        {
                            StepOutcome::Done(Some(Ok(resp))) => {
                                if let Some(usage) = &resp.usage {
                                    self.ledger.record_usage(usage);
                                }
                                resp.content.trim().to_string()
                            }
                            _ => String::new(),
                        };
                        final_text = if text.is_empty() {
                            PLAN_GATE_DECLINED_FALLBACK.to_string()
                        } else {
                            text
                        };
                        broke = true;
                        break;
                    }
                    Some(PlanGateOutcome::Cancelled) => {
                        // The owner's Stop landed during the park:
                        // the ordinary cancelled outcome.
                        final_text = trace
                            .last()
                            .and_then(|s| s.observation.clone())
                            .unwrap_or_default();
                        stop_reason = "cancelled".to_string();
                        broke = true;
                        break;
                    }
                    None => {}
                }
            }

            // --- loop guard evaluation (P1 + P3) ----------------------
            // The batch just landed: streaks that crossed their
            // soft thresholds become NOTE decisions, a no-progress
            // streak at the ceiling a STOP decision. In shadow mode
            // these are only written to `loop_guard/shadow.jsonl`
            // and the TurnController below still holds stopping
            // authority. In active mode the decisions are enforced
            // here: NOTE texts join the conversation as system
            // notes (the same channel the plan gate and the draft
            // nudge use), and a STOP — parked by a dispatch-time
            // verdict in this batch, or the no-progress ceiling
            // reached by it — ends the turn through the truthful-
            // abort pass below, with `early_exit:loop_guard:<signal>`
            // (DESIGN §9.3). Runs regardless of `smart_exit`:
            // observing is not exiting.
            if self.shared.config.loop_guard_mode.is_on() {
                let deliverable_digest_after = deliverable_last_write
                    .as_ref()
                    .map(|(path, content)| (path.clone(), loop_guard::digest(content)));
                let evaluation = lock_guard(&self.shared).evaluate_after_batch(
                    &guard_bot_id(&self.shared),
                    deliverable_digest_after != deliverable_digest_before,
                );
                emit_guard_events(evaluation.events);
                if let Some(signal) = evaluation.stop {
                    // Guard STOP: like the smart-exit stop below,
                    // the last observation is only a placeholder —
                    // the truthful-abort pass replaces it with the
                    // explicit incomplete-task reply and flags the
                    // turn unsuccessful.
                    final_text = trace
                        .last()
                        .and_then(|s| s.observation.clone())
                        .unwrap_or_default();
                    stop_reason = format!("early_exit:loop_guard:{}", signal.as_str());
                    broke = true;
                    break;
                }
                for note in evaluation.notes {
                    self.messages.push(Message::user(note));
                }
            }
            // ----------------------------------------------------------

            // --- smart early exit -------------------------------------
            if self.shared.config.smart_exit {
                self.controller.record_turn(&sig, &turn_observations);
                let (keep_going, reason) = self.controller.should_continue(&sig, &turn_observations);
                if !keep_going {
                    // Early stop: the guard killed a turn that was
                    // making no progress. The last observation is
                    // kept here only as a placeholder — the
                    // end-of-turn truthful-abort pass below replaces
                    // it with an explicit incomplete-task reply and
                    // flags the turn unsuccessful.
                    final_text = trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
                    stop_reason = format!("early_exit:{reason}");
                    broke = true;
                    break;
                }
            }
            // ----------------------------------------------------------

            // Deliverable draft pressure: most of the step budget is
            // spent and the named file still holds no final content
            // — nudge ONCE to draft it now, from whatever the turn
            // has, rather than leaving the write to the turn's last
            // step.
            tool_steps += 1;
            if let Some(file) = &deliverable {
                if !deliverable_is_final(&deliverable_last_write)
                    && !draft_nudged
                    && tool_steps >= draft_threshold
                    && tool_steps < max_turns
                {
                    draft_nudged = true;
                    self.messages.push(Message::user(&deliverable_draft_nudge(file)));
                }
            }
        }

        if !broke {
            stop_reason = "max_turns".to_string();
            // Forced synthesis: instead of dumping the raw last tool
            // observation as the "answer", give the model ONE no-tools
            // call to write a real final reply from everything it
            // gathered. Only when that fails do we fall back to the
            // old dump-and-flag-error behaviour.
            let mut synthesized = false;
            let mut synthesis_cancelled = false;
            // Stop pressed before synthesis (e.g. during the final
            // tool batch): do not start a brand-new provider call —
            // return the cancelled outcome like a main-loop stop.
            if crate::harness::cancel::is_cancelled() {
                synthesis_cancelled = true;
            } else if !trace.is_empty() {
                // Plan gate, synthesis edition: the model is out of
                // tool turns, so "keep working" is off the table —
                // surface the open steps BEFORE the synthesis
                // instruction so the forced final answer must take
                // the disclosure path (name the unfinished steps and
                // why). The synthesized answer is then accepted
                // as-is; the gate never fires twice in one turn.
                if !plan_gate_fired {
                    if let Some(note) = plan_gate_note_for_turn(&self.shared) {
                        self.messages.push(Message::user(&note));
                    }
                }
                // Transcript grounding, synthesis edition (N3): no
                // bounce is possible once tool turns run out, so
                // when no transcript call this turn produced cues,
                // the no-timestamps rule rides along with the
                // synthesis instruction.
                if transcript_calls > 0 && !transcript_got_cues {
                    self.messages.push(Message::user(TRANSCRIPT_SYNTHESIS_NOTE));
                }
                // Research integrity, synthesis edition (F2): no
                // bounce is possible once tool turns run out, so
                // when the turn did web research but opened nothing
                // — or the deliverable file already on disk cites
                // sources never opened — the cite-only-what-was-
                // opened rule rides along with the synthesis call.
                let deliverable_violation = deliverable_last_write
                    .as_ref()
                    .and_then(|(_, content)| {
                        research_violation_for_text(content, &source_ledger)
                    });
                if (source_ledger.web_active && source_ledger.opened_is_empty())
                    || deliverable_violation.is_some()
                {
                    self.messages.push(Message::user(RESEARCH_SYNTHESIS_NOTE));
                }
                self.messages.push(Message::user(FINAL_SYNTHESIS_NUDGE));
                watchdog.note("writing");
                // Race the synthesis call against Stop exactly like
                // the main-loop call, and record its usage in the
                // ledger exactly like the main loop does — synthesis
                // spend must not be invisible to cost recording.
                // The watchdog supervises it too (BITE 1): a wedged
                // synthesis stream is cut like any other step.
                match await_supervised(
                    crate::harness::cancel::await_cancellable(
                        self.shared.llm.stream_with_tools(
                            &self.messages,
                            &[],
                            self.shared.config.progress.as_ref(),
                        ),
                    ),
                    &watchdog,
                    &*park_check,
                )
                .await
                {
                    StepOutcome::Done(Some(Ok(resp))) => {
                        if let Some(usage) = &resp.usage {
                            self.ledger.record_usage(usage);
                        }
                        let text = resp.content.trim().to_string();
                        if !text.is_empty() {
                            final_text = text;
                            synthesized = true;
                        }
                    }
                    StepOutcome::Done(Some(Err(_))) => {}
                    StepOutcome::Done(None) => {
                        synthesis_cancelled = true;
                    }
                    StepOutcome::WatchdogCut(cut) => {
                        emit_phase(
                            &self.shared.config.progress,
                            TurnPhase::with_detail("watchdog_cut", &cut.describe()),
                        );
                        stop_reason = cut.stop_reason().to_string();
                        wd_cut = Some(cut);
                    }
                }
                // Deliverable write-back (finding N1): on this path
                // the synthesis IS the turn's final report, but it
                // exists only as chat text. When the named
                // deliverable is missing entirely or holds only a
                // draft/placeholder, the harness writes the
                // synthesized text into the file itself — through
                // the ordinary file_write path, recorded as a trace
                // step — so the guard guarantees the report IN the
                // file, not just a file. A deliverable the model
                // already filled with final content is never
                // overwritten, and a failed write changes nothing
                // (the chat answer still stands).
                if synthesized {
                    if let Some(file) = &deliverable {
                        if !deliverable_is_final(&deliverable_last_write) {
                            let target = deliverable_last_write
                                .as_ref()
                                .map(|(path, _)| path.clone())
                                .unwrap_or_else(|| file.clone());
                            let parsed = ParsedToolCall {
                                id: "harness-deliverable-writeback".to_string(),
                                name: "file_write".to_string(),
                                arguments: serde_json::json!({
                                    "path": target,
                                    "content": final_text,
                                }),
                                args_error: None,
                                thought_signature: None,
                            };
                            let (call, observation, is_error, duration) =
                                execute_one(&self.shared, &parsed).await;
                            if !is_error {
                                trace.push(ReactStep {
                                    thought:
                                        "[harness] deliverable write-back of the forced synthesis"
                                            .to_string(),
                                    action: Some(call.clone()),
                                    observation: Some(observation.clone()),
                                });
                                self.trajectory.record_step_with_duration(
                                    "[harness] deliverable write-back".to_string(),
                                    Some(call.name.clone()),
                                    Some(call.arguments.clone()),
                                    Some(observation),
                                    duration.map(|d| d.as_millis() as u64),
                                );
                            }
                        }
                    }
                }
            }
            if wd_cut.is_some() {
                // Watchdog cut during synthesis (BITE 1): the cut
                // notice composed below is the answer; neither the
                // cancelled nor the max_turns fallback may mask it.
            } else if synthesis_cancelled {
                // Cancelled outcome, mirroring a main-loop stop:
                // no error, no synthesized answer — the trace's
                // last observation stands as the answer.
                stop_reason = "cancelled".to_string();
                final_text =
                    trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
            } else if !synthesized {
                error = Some(format!("Reached max_turns={max_turns} without a final answer."));
                final_text =
                    trace.last().and_then(|s| s.observation.clone()).unwrap_or_default();
            }
        }

        // Truthful abort: a turn stopped by the smart-exit guard,
        // the token budget, or the step budget WITHOUT a synthesized
        // final answer did not finish its task — it must not read as
        // success in the reply or in the digest (`success` below is
        // `error.is_none()`, and the wiring digest inherits it).
        // The model never wrote a final answer on these paths; the
        // "answer" would otherwise be the raw last tool observation.
        // A `max_turns` turn whose synthesis DID produce an answer
        // (error stays `None`) keeps that answer — it was written
        // under the plan-gate disclosure note. `cancelled` is the
        // user's own stop and keeps its existing semantics.
        let aborted_without_answer = stop_reason.starts_with("early_exit:")
            || stop_reason == "budget_exhausted"
            || (stop_reason == "max_turns" && error.is_some());
        if aborted_without_answer {
            if error.is_none() {
                error = Some(format!(
                    "Turn stopped early ({stop_reason}) before the task completed."
                ));
            }
            final_text = truthful_abort_reply(&stop_reason, prompt, &self.shared);
        }

        // Watchdog cut (BITE 1): the turn's visible outcome is the
        // cut notice — what phase/tool it died in, the steps it
        // completed, the plan steps still open — and the turn is
        // unsuccessful, like the other truthful aborts. The
        // stop_reason was set at the cut site ("watchdog:…") and is
        // deliberately outside `aborted_without_answer` above: the
        // cut reply is composed here, not by the abort pass.
        if let Some(cut) = &wd_cut {
            if error.is_none() {
                error = Some(format!("Turn cut by watchdog: {}", cut.describe()));
            }
            final_text = watchdog_cut_reply(cut, &trace, prompt, &self.shared);
        }

        // The Python loop appends a per-prompt summary to self.history; the
        // trajectory already carries every step, so nothing extra is needed.
        // Real phase: the turn is complete (the route's `done` SSE event follows).
        emit_phase(&self.shared.config.progress, TurnPhase::new("done"));
        // Restore the caller's progress sender, then seal + flush
        // the watchdog tap: `done` (and every phase before it) is
        // delivered to the caller's sink before this return, so a
        // consumer draining the sink at turn end sees the whole
        // ordered stream, terminal phase included.
        self.shared.config.progress = saved_progress;
        flush_tap(tap_flush).await;
        // Cancelled turn: drain the background jobs it spawned
        // (signal + bounded wait for their records to settle), so
        // no orphaned child is still writing in the bot's workspace
        // when this turn's digest seals. A NORMAL turn end
        // deliberately does not drain: a detached job outlives its
        // turn by design and stays reachable via the job tools.
        if stop_reason == "cancelled" || crate::harness::cancel::is_cancelled() {
            drain_spawned_jobs(&self.shared).await;
        }
        // Loop guard (P1): close the shadow record for this turn —
        // how the turn actually ended, against the decisions the
        // guard logged while it ran (DESIGN §Lớp 4.1). Emits
        // nothing when the guard stayed silent.
        if self.shared.config.loop_guard_mode.is_on() {
            let events = lock_guard(&self.shared)
                .finish_turn(&guard_bot_id(&self.shared), &stop_reason);
            emit_guard_events(events);
        }
        Ok(TurnResult {
            success: error.is_none(),
            final_answer: if final_text.is_empty() && stop_reason != "cancelled" {
                "No response.".to_string()
            } else {
                final_text
            },
            steps: trace,
            input_tokens: self.ledger.input_tokens,
            output_tokens: self.ledger.output_tokens,
            stop_reason,
            error,
        })
    }
}
