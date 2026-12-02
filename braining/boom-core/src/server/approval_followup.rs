//! Late-decision continuation (Q11): when the owner decides an
//! approval AFTER its park already expired, the decision lands on
//! the settled record (see `approvals::Broker::decide_late`) — but
//! the bot whose turn timed out never hears about it. This module
//! opens ONE follow-up turn on the original session so the bot
//! learns the owner's late verdict and can close the work out
//! honestly.
//!
//! Honesty rules: a late ALLOW executes nothing by itself — the
//! original call timed out before any decision, so no charge has
//! happened; if the work is still wanted, the bot must make the
//! call again through the normal approval path (a fresh card may
//! be shown). A late DENY closes the work: the bot must not retry
//! the charge. The owner's own main chat has no bot to wake, so
//! its late decisions settle as `skipped` on the card instead of
//! spawning a turn that could never run.

use crate::wiring::{with_turn_budget, TurnBudgetOverride};

use super::approvals::{global_broker, SettledApproval};
use super::routes::bots::{run_bot_message_turn_full, BotTurnError};
use super::state::AppState;

/// The prompt the server composes for a late-decision follow-up
/// turn (never the model): the bot's session history may not
/// contain the expired park anymore, so everything the turn needs
/// — what was parked, and what the owner just decided late — is
/// stated here.
pub fn continuation_prompt(rec: &SettledApproval) -> String {
    let mut out = String::new();
    out.push_str(
        "This is a follow-up turn opened because the owner has just made a LATE \
         decision on one of your approval requests after that request had already \
         expired. Nobody re-ran anything: read the facts below and close the work \
         out in this session.\n\n",
    );
    out.push_str("- Parked tool call that expired undecided:\n");
    out.push_str(&format!("  - Tool: {}\n", rec.tool));
    out.push_str(&format!("  - What it was: {}\n", rec.summary));
    if let Some(payment) = &rec.payment {
        if let Some(amount) = &payment.amount {
            out.push_str(&format!("  - Amount: {amount}\n"));
        }
        if let Some(currency) = &payment.currency {
            out.push_str(&format!("  - Currency: {currency}\n"));
        }
        if let Some(description) = &payment.description {
            out.push_str(&format!("  - Description: {description}\n"));
        }
    }
    match rec.late_decision.as_deref() {
        Some("allow") => {
            out.push_str("- The owner's late decision: ALLOW.\n\n");
            out.push_str(
                "The decision by itself executed NOTHING — the payment has not been \
                 executed and no charge has happened: the original call timed out \
                 before any decision was made, and a late decision never runs \
                 anything on its own. Never tell the owner the charge went through. \
                 If the work is still needed, make the call again through the normal \
                 approval path (a fresh approval card may be shown and the owner \
                 will decide it there). If it is no longer needed, simply tell the \
                 owner in this session that the late approval arrived and that \
                 nothing was charged.",
            );
        }
        _ => {
            out.push_str("- The owner's late decision: DENY.\n\n");
            out.push_str(
                "Do NOT retry the charge or rephrase it to get around the denial — \
                 the owner has now refused it twice over (the park expired, and they \
                 actively denied it late). Close the work out cleanly: tell the owner \
                 in this session, plainly, what has been cancelled and that nothing \
                 was charged.",
            );
        }
    }
    out.push_str(
        "\nKeep this short and do not start any unrelated work.",
    );
    out
}

/// Open the continuation turn for one late-decided record,
/// detached: the decide route has already answered, and the
/// record's `continuation` state tracks the turn from here
/// (queued → running → done / failed / skipped).
pub fn spawn_late_continuation(state: AppState, rec: SettledApproval) {
    // The owner's own bot-less main chat has no bot to wake: the
    // late decision still stands on the card, and the record says
    // plainly why no turn ran.
    if rec.bot_id.is_empty() || rec.bot_id == "main" {
        global_broker().update_continuation(
            &rec.id,
            "skipped",
            Some(
                "main chat has no bot to wake; the decision stands on the card"
                    .to_string(),
            ),
        );
        return;
    }
    tokio::spawn(async move {
        let broker = global_broker();
        broker.update_continuation(&rec.id, "running", None);
        let Some(bot) = state.storage.get_bot(&rec.bot_id) else {
            broker.update_continuation(
                &rec.id,
                "failed",
                Some("bot_not_found".to_string()),
            );
            state.api_log(format!(
                "approval follow-up {} failed: bot_not_found ({})",
                rec.id, rec.bot_id
            ));
            return;
        };
        let prompt = continuation_prompt(&rec);
        // NOT wrapped in with_autonomous_turn: this turn exists
        // because the owner personally decided — it is an
        // owner-initiated turn, not a self-started one, so the
        // promotions reserved for autonomous turns (sticky payment
        // denial, active loop guard) do not apply. If the bot
        // retries the charge, it parks on a fresh card through the
        // normal path.
        let outcome = with_turn_budget(
            TurnBudgetOverride {
                max_turns: Some(12),
                watchdog_total_secs: Some(600),
            },
            run_bot_message_turn_full(
                &state,
                &bot,
                &prompt,
                "Approval follow-up",
                &rec.session_id,
                None,
                Vec::new(),
            ),
        )
        .await;
        let (cont_state, cont_error) = match outcome {
            Ok(turn) if turn.failure.is_none() => ("done", None),
            Ok(turn) => (
                "failed",
                Some(turn.failure.unwrap_or_else(|| "unsuccessful".to_string())),
            ),
            Err(BotTurnError::Busy) => ("failed", Some("bot_busy".to_string())),
            Err(BotTurnError::NotConfigured) => {
                ("failed", Some("not_configured".to_string()))
            }
            Err(BotTurnError::Failed(msg)) => ("failed", Some(msg)),
            Err(BotTurnError::FailedWithLlm { msg, .. }) => ("failed", Some(msg)),
        };
        broker.update_continuation(&rec.id, cont_state, cont_error.clone());
        state.api_log(format!(
            "approval follow-up {} continuation {cont_state}{}",
            rec.id,
            cont_error
                .as_deref()
                .map(|e| format!(": {e}"))
                .unwrap_or_default()
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settled(late: Option<&str>) -> SettledApproval {
        SettledApproval {
            id: "brok_test_1".to_string(),
            bot_id: "bot_a".to_string(),
            session_id: "sess_a".to_string(),
            turn_id: None,
            tool: "stripe_create_charge".to_string(),
            class: "payment".to_string(),
            kind: "broker".to_string(),
            summary: "stripe_create_charge → 100 USD".to_string(),
            payment: Some(crate::server::approvals::PaymentDetails {
                amount: Some("100".to_string()),
                currency: Some("USD".to_string()),
                description: Some("test charge".to_string()),
            }),
            review: None,
            created_at: 1_000,
            expires_at: 1_900,
            state: "expired".to_string(),
            resolution: "timeout".to_string(),
            decided_at: None,
            late_decision: late.map(str::to_string),
            late_decided_at: late.map(|_| 2_000),
            continuation: None,
        }
    }

    #[test]
    fn allow_prompt_carries_facts_and_states_nothing_was_executed() {
        let prompt = continuation_prompt(&settled(Some("allow")));
        assert!(prompt.contains("stripe_create_charge"), "{prompt}");
        assert!(prompt.contains("100 USD"), "{prompt}");
        assert!(prompt.contains("LATE"), "{prompt}");
        // The honesty core: a late allow must never read as if
        // the charge had gone through.
        assert!(prompt.contains("payment has not been executed"), "{prompt}");
        assert!(prompt.contains("executed NOTHING"), "{prompt}");
        assert!(prompt.contains("normal approval path"), "{prompt}");
    }

    #[test]
    fn deny_prompt_forbids_retrying_the_charge() {
        let prompt = continuation_prompt(&settled(Some("deny")));
        assert!(prompt.contains("stripe_create_charge"), "{prompt}");
        assert!(prompt.contains("DENY"), "{prompt}");
        assert!(prompt.contains("Do NOT retry the charge"), "{prompt}");
        assert!(prompt.contains("nothing was charged"), "{prompt}");
    }
}
