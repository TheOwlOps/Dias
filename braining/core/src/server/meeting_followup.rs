//! Meeting follow-up poll (Meetings Phần 2): when a meeting ends
//! with harvested notes, `tools::meeting` durably flags the
//! session `followup = Pending` in `meetings.json`. This poll —
//! run on the cron scheduler's 30 s tick, beside the proactive
//! poll — claims each pending flag exactly once, then opens ONE
//! real bot turn on the session `meeting_<session_id>` whose job
//! is to read the notes file, compose a summary + action items,
//! and deliver it to the owner via the `notify_owner` tool.
//!
//! Why a poll and not a hook at the ending point: the three
//! meeting endings live in the tool layer, which has no
//! `AppState`, and `meeting_leave` runs inside the very turn whose
//! per-bot lock a follow-up turn would need. The durable flag +
//! claim is also the dedupe: the proactive ledger mints a fresh
//! key per `bot_note`, so it cannot stop a double send — the
//! claim can (and boot reconcile closes the crash window, see
//! `tools::meeting::reconcile_session`).
//!
//! Honesty rules: a bot that no longer exists, or a bot whose
//! daily autonomous budget (the Goal Runner's own view of the
//! shared usage ledger) is spent, settles `Failed{reason}` — no
//! turn is opened and nothing pretends otherwise. When proactive
//! delivery is off for the bot the turn STILL runs (decision R3):
//! the summary lives in the meeting session + Tasks, and the
//! record's `followup_notified` says plainly whether `notify_owner`
//! actually delivered.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::tools::meeting::{
    claim_followup, list_sessions, release_followup_claim, settle_followup, FollowupState,
    MeetingSession,
};
use crate::wiring::{
    with_autonomous_turn, with_turn_budget, AutonomousTurnKind, TurnBudgetOverride,
};

use super::goal_runner::BudgetView;
use super::proactive::{load_messages_at, ProactiveKind, ProactiveStatus};
use super::routes::bots::{run_bot_message_turn_full, BotTurnError};
use super::state::{dias_home_dir, now_epoch, AppState};

/// Busy releases tolerated before a follow-up settles
/// `Failed{bot_busy}` (≈10 poll ticks ≈ 5 minutes of the bot
/// being continuously busy).
pub const MAX_BUSY_ATTEMPTS: u32 = 10;

/// Refuses to overlap a still-running previous poll — the
/// proactive poll's discipline.
static POLL_RUNNING: AtomicBool = AtomicBool::new(false);

/// The follow-up turn's own session id for one meeting session.
pub fn followup_session_id(meeting_id: &str) -> String {
    format!("meeting_{meeting_id}")
}

/// The prompt the poll composes (never the model): everything the
/// turn needs is in here because the follow-up session's history
/// starts empty.
pub fn followup_prompt(session: &MeetingSession) -> String {
    let title = if session.title.trim().is_empty() {
        session.url.as_str()
    } else {
        session.title.as_str()
    };
    let duration = (session.ended_at.unwrap_or(session.started_at) - session.started_at).max(0);
    let mut out = String::new();
    out.push_str(
        "A meeting you attended as note-taker has ended, and this is your automatic \
         follow-up turn (nobody is waiting in this session — work from the notes file).\n\n",
    );
    out.push_str(&format!("- Meeting: {title}\n"));
    out.push_str(&format!("- Platform: {}\n", session.platform.as_str()));
    out.push_str(&format!("- URL: {}\n", session.url));
    out.push_str(&format!(
        "- Duration: {} min {} s\n",
        duration / 60,
        duration % 60
    ));
    out.push_str(&format!(
        "- Harvested note lines: {}\n",
        session.lines.len()
    ));
    if session.participants.is_empty() {
        out.push_str(
            "- Participants: the roster could not be read from the meeting page — do not name attendees.\n",
        );
    } else {
        out.push_str(&format!(
            "- Participants seen in the room: {}\n",
            session.participants.join(", ")
        ));
    }
    out.push_str(&format!("- Notes file: {}\n", session.notes_path));
    if session.questions.is_empty() {
        out.push_str("- Questions seen in the meeting: (none)\n");
    } else {
        out.push_str("- Questions seen in the meeting:\n");
        for q in &session.questions {
            out.push_str(&format!("  - {q}\n"));
        }
    }
    out.push_str(
        "\nDo exactly this:\n\
         1. Read the notes file with fs_read (the path above).\n\
         2. Compose: a short summary of what was discussed, the decisions made, and \
         action items. Name an owner or a due date for an action item ONLY when the \
         notes actually state one — never invent either.\n\
         3. Call notify_owner with the summary (it must fit 1000 characters — keep the \
         owner-facing version tight; decisions and action items first).\n\
         4. If notify_owner returns ok:false (for example because proactive messages \
         are off for you), do NOT claim you notified the owner: write the full summary \
         as your reply in THIS session instead, and say plainly in it that the owner \
         was not notified and why.\n\
         This is a short background turn: do not start any other work, do not message \
         other bots, and do not re-join the meeting.",
    );
    out
}

/// Whether today's autonomous budget for the bot is spent, read
/// off the Goal Runner's budget view (the same shared usage
/// ledger; note it counts ALL of the bot's usage today, owner
/// chat included — that is the point of a daily ceiling).
pub fn budget_exhausted(view: &BudgetView) -> bool {
    view.tokens_remaining == 0 || view.turns_remaining == 0
}

/// Preflight for one claimed follow-up, pure so it is testable:
/// `Err(reason)` settles the claim `Failed{reason}` and no turn
/// is opened.
pub fn preflight(bot_exists: bool, view: &BudgetView) -> Result<(), String> {
    if !bot_exists {
        return Err("bot_not_found: the bot that attended this meeting no longer exists".to_string());
    }
    if budget_exhausted(view) {
        return Err(format!(
            "daily_budget_exhausted: {} of {} tokens and {} of {} autonomous turns already used today",
            view.tokens_used, view.token_budget, view.turns_used, view.turn_budget
        ));
    }
    Ok(())
}

/// What a Busy release means once the attempt count is known:
/// `Some(Failed)` at the cap, `None` = stay Pending and retry on
/// a later tick.
pub fn busy_settle(attempts: u32) -> Option<FollowupState> {
    if attempts >= MAX_BUSY_ATTEMPTS {
        Some(FollowupState::Failed {
            reason: format!(
                "bot_busy: the bot stayed busy through {attempts} follow-up attempts"
            ),
        })
    } else {
        None
    }
}

/// Did a `bot_note` from this bot land in the proactive ledger
/// (Sent, or Deferred by quiet hours — both are real deliveries
/// the owner will get) inside the follow-up turn's window?
pub fn notified_in_window(home: &Path, bot_id: &str, from: i64, to: i64) -> bool {
    load_messages_at(home).iter().any(|m| {
        m.bot_id == bot_id
            && m.kind == ProactiveKind::BotNote
            && matches!(m.status, ProactiveStatus::Sent | ProactiveStatus::Deferred)
            && m.created_at >= from
            && m.created_at <= to + 5
    })
}

/// One meeting follow-up poll, run on the cron scheduler's tick
/// (see `server::cron`). Claims are atomic and persisted before
/// any turn spawns; each claimed follow-up runs detached so one
/// bot's summary never delays another's.
pub async fn poll_meeting_followups(state: &AppState) {
    if POLL_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let home = dias_home_dir();
    let now = now_epoch();
    let pending: Vec<MeetingSession> = list_sessions()
        .into_iter()
        .filter(|s| matches!(s.followup, FollowupState::Pending))
        .collect();
    for session in pending {
        let Some(claimed) = claim_followup(&session.id, now) else {
            continue; // another tick claimed it first — exactly once holds
        };
        let bot = state.storage.get_bot(&claimed.bot_id);
        let view = super::goal_runner::budget_view_at(&home, &claimed.bot_id, now_epoch());
        if let Err(reason) = preflight(bot.is_some(), &view) {
            state.api_log(format!(
                "meeting follow-up {} settled failed: {reason}",
                claimed.id
            ));
            settle_followup(
                &claimed.id,
                FollowupState::Failed { reason },
                Some(false),
            );
            continue;
        }
        let bot = bot.expect("preflight proved the bot exists");
        let state = state.clone();
        let home = home.clone();
        tokio::spawn(async move {
            let started = now_epoch();
            let session_id = followup_session_id(&claimed.id);
            let prompt = followup_prompt(&claimed);
            let outcome = with_autonomous_turn(
                AutonomousTurnKind::Meeting,
                with_turn_budget(
                    TurnBudgetOverride {
                        max_turns: Some(6),
                        watchdog_total_secs: Some(600),
                    },
                    run_bot_message_turn_full(
                        &state,
                        &bot,
                        &prompt,
                        "Meeting follow-up",
                        &session_id,
                        None,
                        Vec::new(),
                    ),
                ),
            )
            .await;
            match outcome {
                Ok(turn) if turn.failure.is_none() => {
                    let notified =
                        notified_in_window(&home, &claimed.bot_id, started, now_epoch());
                    state.api_log(format!(
                        "meeting follow-up {} done (notified={notified})",
                        claimed.id
                    ));
                    settle_followup(&claimed.id, FollowupState::Done, Some(notified));
                }
                Ok(turn) => {
                    let reason = format!(
                        "turn_failed: {}",
                        turn.failure.unwrap_or_else(|| "unsuccessful".to_string())
                    );
                    settle_followup(
                        &claimed.id,
                        FollowupState::Failed { reason },
                        Some(false),
                    );
                }
                Err(BotTurnError::Busy) => {
                    let attempts = release_followup_claim(&claimed.id);
                    if let Some(failed) = busy_settle(attempts) {
                        settle_followup(&claimed.id, failed, Some(false));
                    }
                }
                Err(BotTurnError::NotConfigured) => {
                    settle_followup(
                        &claimed.id,
                        FollowupState::Failed {
                            reason: "not_configured: no LLM provider is configured".to_string(),
                        },
                        Some(false),
                    );
                }
                Err(BotTurnError::Failed(msg)) => {
                    settle_followup(
                        &claimed.id,
                        FollowupState::Failed {
                            reason: format!("turn_failed: {msg}"),
                        },
                        Some(false),
                    );
                }
                Err(BotTurnError::FailedWithLlm { msg, .. }) => {
                    settle_followup(
                        &claimed.id,
                        FollowupState::Failed {
                            reason: format!("turn_failed: {msg}"),
                        },
                        Some(false),
                    );
                }
            }
        });
    }
    POLL_RUNNING.store(false, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::goal_runner::{budget_view_from, RunnerConfig};
    use crate::server::proactive::{save_messages_at, ProactiveMessage};
    use crate::tools::meeting::{FollowupState as FS, MeetingPlatform, NoteLine, SessionStatus};

    fn demo_session() -> MeetingSession {
        MeetingSession {
            id: "meet_test".to_string(),
            bot_id: "bot_a".to_string(),
            platform: MeetingPlatform::Jitsi,
            url: "https://meet.ffmuc.net/room-x".to_string(),
            title: "Weekly sync".to_string(),
            status: SessionStatus::Ended,
            started_at: 1_700_000_000,
            ended_at: Some(1_700_000_000 + 1500),
            consent_posted: true,
            captions_on: Some(true),
            lines: vec![NoteLine {
                at_secs: 10,
                text: "Lan: ship on Friday CODE-ALPHA".to_string(),
                source: crate::tools::meeting::NoteSource::Screen,
            }],
            questions: vec!["Can we move the deadline?".to_string()],
            participants: Vec::new(),
            participants_roster_seen: false,
            participants_probe_done: false,
            notes_path: "/tmp/bot_a/meetings/meet_test.md".to_string(),
            fail_reason: None,
            followup: FS::Pending,
            followup_attempts: 0,
            followup_notified: None,
            audio_state: crate::tools::meeting::AudioState::NotAttempted,
            audio_error: None,
            audio_chunks: 0,
            audio_dropped: 0,
            audio_started_at: None,
            audio_page_dropped: 0,
            last_text: String::new(),
        }
    }

    fn view(turns_used: u32, tokens_used: u64) -> BudgetView {
        budget_view_from(
            &RunnerConfig {
                enabled: true,
                daily_turn_budget: 24,
                daily_token_budget: 500_000,
                quiet_start: None,
                quiet_end: None,
            },
            0,
            turns_used,
            tokens_used,
            0,
        )
    }

    #[test]
    fn prompt_names_participants_only_when_the_roster_was_read() {
        let mut s = demo_session();
        s.participants = vec!["Probe Second".to_string(), "Drill Speaker".to_string()];
        let prompt = followup_prompt(&s);
        assert!(prompt.contains("- Participants seen in the room: Probe Second, Drill Speaker"));

        // No roster read → the prompt must forbid naming attendees
        // rather than leave the summary turn to guess from lines.
        let prompt = followup_prompt(&demo_session());
        assert!(prompt.contains(
            "- Participants: the roster could not be read from the meeting page — do not name attendees."
        ));
        assert!(!prompt.contains("Participants seen in the room"));
    }

    #[test]
    fn prompt_carries_notes_metadata_and_honest_instructions() {
        let prompt = followup_prompt(&demo_session());
        assert!(prompt.contains("/tmp/bot_a/meetings/meet_test.md"));
        assert!(prompt.contains("Weekly sync"));
        assert!(prompt.contains("Can we move the deadline?"));
        assert!(prompt.contains("notify_owner"));
        assert!(prompt.contains("never invent"));
        assert!(prompt.contains("was not notified"));
        assert_eq!(followup_session_id("meet_test"), "meeting_meet_test");
    }

    #[test]
    fn preflight_fails_honestly_for_missing_bot_and_spent_budget() {
        assert!(preflight(true, &view(0, 0)).is_ok());
        let err = preflight(false, &view(0, 0)).unwrap_err();
        assert!(err.contains("bot_not_found"), "{err}");
        // Token budget spent → no turn.
        let err = preflight(true, &view(0, 500_000)).unwrap_err();
        assert!(err.contains("daily_budget_exhausted"), "{err}");
        // Turn budget spent → no turn.
        let err = preflight(true, &view(24, 0)).unwrap_err();
        assert!(err.contains("daily_budget_exhausted"), "{err}");
    }

    #[test]
    fn busy_releases_until_the_cap_then_fails() {
        assert!(busy_settle(1).is_none());
        assert!(busy_settle(MAX_BUSY_ATTEMPTS - 1).is_none());
        match busy_settle(MAX_BUSY_ATTEMPTS) {
            Some(FollowupState::Failed { reason }) => {
                assert!(reason.contains("bot_busy"), "{reason}")
            }
            other => panic!("expected Failed at the cap, got {other:?}"),
        }
    }

    #[test]
    fn notified_detection_reads_only_bot_notes_in_the_window() {
        let dir = std::env::temp_dir().join(format!(
            "dias-followup-notified-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let note = |bot: &str, at: i64, status: ProactiveStatus| ProactiveMessage {
            id: format!("m-{bot}-{at}"),
            bot_id: bot.to_string(),
            kind: ProactiveKind::BotNote,
            dedupe_key: format!("k-{bot}-{at}"),
            session_id: format!("botmsg_{bot}"),
            text: "summary".to_string(),
            created_at: at,
            delivered_at: Some(at),
            status,
            source: "notify_owner".to_string(),
            deliver_after: None,
        };
        save_messages_at(
            &dir,
            &[
                note("bot_a", 50, ProactiveStatus::Sent), // before window
                note("bot_b", 150, ProactiveStatus::Sent), // other bot
                note("bot_a", 150, ProactiveStatus::Dropped), // not delivered
            ],
        )
        .unwrap();
        assert!(!notified_in_window(&dir, "bot_a", 100, 200));
        // A Sent (or quiet-Deferred) bot_note inside the window counts.
        save_messages_at(&dir, &[note("bot_a", 150, ProactiveStatus::Deferred)]).unwrap();
        assert!(notified_in_window(&dir, "bot_a", 100, 200));
        std::fs::remove_dir_all(&dir).ok();
    }
}
