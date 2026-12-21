use super::*;
use std::borrow::Cow;

impl Shared {
    // Use the same presentation for the budget and each model call. The
    // deck can discover more tools between calls, so never cache its subset.
    pub(super) fn presented_schemas(&self, prompt: &str) -> Cow<'_, [ToolSchema]> {
        if let Some(selector) = &self.selector {
            Cow::Owned(selector.select(prompt, &self.tool_schemas))
        } else if self.deck.enabled() {
            Cow::Owned(self.deck.presented(&self.tool_schemas))
        } else {
            Cow::Borrowed(&self.tool_schemas)
        }
    }
}

impl ReActLoop {
    pub(super) fn prepare_turn(&mut self, prompt: &str) {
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
                if let Some(b) = sys_boundary
                    .filter(|&b| b <= first.content.len() && first.content.is_char_boundary(b))
                {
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
            let presented = self.shared.presented_schemas(prompt);
            (sys_chars / 4 + ToolSelector::estimate_tokens(&presented)) as u64
        };
    }

    // Seal instead of waiting for channel closure: detached subagents can
    // hold sender clones long after the owner's turn has finished.
    pub(super) fn tap_progress(&mut self, watchdog: &TurnWatchdog) -> Option<TapFlush> {
        let orig = self.shared.config.progress.take()?;
        let (tap_tx, mut tap_rx) = tokio::sync::mpsc::unbounded_channel::<TurnPhase>();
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
        self.shared.config.progress = Some(tap_tx);
        Some((seal_tx, handle))
    }
}
