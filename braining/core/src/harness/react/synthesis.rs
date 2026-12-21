use super::*;

impl ReActLoop {
    pub(super) fn prepare_synthesis(
        &mut self,
        plan_gate_fired: bool,
        missing_cues: bool,
        source_ledger: &SourceLedger,
        deliverable_last_write: &Option<(String, String)>,
    ) {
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
        if missing_cues {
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
            .and_then(|(_, content)| research_violation_for_text(content, source_ledger));
        if (source_ledger.web_active && source_ledger.opened_is_empty())
            || deliverable_violation.is_some()
        {
            self.messages.push(Message::user(RESEARCH_SYNTHESIS_NOTE));
        }
        self.messages.push(Message::user(FINAL_SYNTHESIS_NUDGE));
    }

    // Forced synthesis only produces chat text. Fill a missing or draft
    // deliverable via the normal tool policy, never overwrite a final one.
    pub(super) async fn write_synthesis(
        &mut self,
        file: &str,
        last_write: &Option<(String, String)>,
        final_text: &str,
        trace: &mut Vec<ReactStep>,
    ) {
        if deliverable_is_final(last_write) {
            return;
        }
        let target = last_write.as_ref().map_or(file, |(path, _)| path.as_str());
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
        let (call, observation, is_error, duration) = execute_one(&self.shared, &parsed).await;
        if !is_error {
            trace.push(ReactStep {
                thought: "[harness] deliverable write-back of the forced synthesis".to_string(),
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
