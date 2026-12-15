//! Ticket store tests: id determinism, intake idempotency,
//! state machine + retry exhaustion, boot recovery, delivery
//! transitions, persistence round-trip.

use super::*;
use crate::server::state::InboundMessage;

fn msg(id: &str, chat_id: &str) -> InboundMessage {
    InboundMessage {
        id: id.to_string(),
        chat_id: chat_id.to_string(),
        sender: Some("@an".to_string()),
        text: "hello".to_string(),
        ts: None,
        language_code: None,
        image_file_id: None,
        images: Vec::new(),
        sender_is_bot: false,
    }
}

fn chan_new(id: &str, chat_id: &str) -> NewTicket {
    NewTicket::channel("bot1", "telegram", &msg(id, chat_id))
}

#[test]
fn ids_are_deterministic_and_kind_separated() {
    assert_eq!(
        channel_ticket_id("telegram", "42"),
        channel_ticket_id("telegram", "42")
    );
    assert!(channel_ticket_id("telegram", "42").starts_with("tkt_"));
    assert_eq!(channel_ticket_id("telegram", "42").len(), 4 + 16);
    assert_ne!(
        channel_ticket_id("telegram", "42"),
        channel_ticket_id("discord", "42")
    );
    assert_ne!(
        schedule_ticket_id("job1", 100),
        schedule_ticket_id("job1", 200)
    );
    assert_ne!(
        routine_channel_ticket_id("j", "telegram", "9"),
        routine_webhook_ticket_id("j", "9")
    );
    // Same event → same id across constructors.
    assert_eq!(chan_new("7", "c").id, channel_ticket_id("telegram", "7"));
}

#[test]
fn webhook_delivery_key_prefers_headers_then_body_hash() {
    let body = b"{\"a\":1}";
    let key = webhook_delivery_key(
        vec![("x-request-id", Some("req-1")), ("svix-id", Some("svix-9"))].into_iter(),
        body,
    );
    assert_eq!(key, "svix-9", "svix-id outranks x-request-id");
    let key = webhook_delivery_key(
        vec![("x-github-delivery", Some("gh-1")), ("svix-id", Some("svix-9"))].into_iter(),
        body,
    );
    assert_eq!(key, "gh-1");
    let key = webhook_delivery_key(vec![("x-other", Some("x"))].into_iter(), body);
    assert_eq!(key.len(), 64, "fallback is sha256 hex of the body");
    assert_eq!(
        key,
        webhook_delivery_key(vec![].into_iter(), body),
        "body hash is deterministic"
    );
}

#[test]
fn empty_message_id_gets_unique_per_arrival_ticket() {
    // F7: id-less messages cannot be deduped honestly — each
    // arrival is its own ticket (the old keying collapsed ALL of
    // them into the single ticket `chan|<channel>|`).
    let store = TicketStore::in_memory();
    let a = store.intake_at(chan_new("", "chat"), 1_000);
    let b = store.intake_at(chan_new("", "chat"), 1_001);
    assert!(a.created && b.created, "both id-less arrivals are work");
    assert_ne!(a.ticket.id, b.ticket.id, "no shared collapse key");
    assert_eq!(store.len(), 2);
    // Non-empty ids still dedupe deterministically.
    let c = store.intake_at(chan_new("42", "chat"), 1_002);
    let d = store.intake_at(chan_new("42", "chat"), 1_003);
    assert!(c.created && !d.created);
    assert_eq!(store.len(), 3);
}

#[test]
fn redrive_detection_by_attempts_and_recovery_history() {
    // F8: first attempts are not re-drives; a second claim or a
    // recovery note in history makes it one.
    let store = TicketStore::in_memory();
    let t = store.intake_at(chan_new("rd-1", "chat"), 1_000).ticket;
    assert!(!is_redrive(&t));
    store.claim_one(&t.id, 1_001);
    let claimed = store.get(&t.id).unwrap();
    assert!(!is_redrive(&claimed), "first claim is the first attempt");
    let _ = store.update_at(&t.id, 1_002, |tk| {
        tk.history.push(AttemptRecord {
            at: 1_002,
            note: "host restarted".to_string(),
            error: None,
        });
    });
    assert!(is_redrive(&store.get(&t.id).unwrap()));
    assert!(RECOVERY_NOTE.contains("check before repeating"));
}

#[test]
fn intake_is_idempotent_create_if_absent() {
    let store = TicketStore::in_memory();
    let a = store.intake_at(chan_new("1", "chat"), 1_000);
    assert!(a.created);
    let b = store.intake_at(chan_new("1", "chat"), 1_001);
    assert!(!b.created, "same event twice must not create a second ticket");
    assert_eq!(a.ticket.id, b.ticket.id);
    assert_eq!(store.len(), 1);
    // Different chat, same message id → same ticket id space is
    // (channel, msg.id), so this is still the same ticket.
    let c = store.intake_at(chan_new("2", "chat"), 1_002);
    assert!(c.created);
    assert_eq!(store.len(), 2);
}

#[test]
fn state_machine_guards_and_retry_exhaustion() {
    let store = TicketStore::in_memory();
    let t = store.intake_at(chan_new("1", "chat"), 1_000).ticket;
    // Guard: pending cannot jump straight to running.
    assert!(store
        .transition_at(
            &t.id,
            &[TicketState::Claimed],
            TicketState::Running,
            "x",
            1_001
        )
        .is_none());
    let claimed = store.claim_one(&t.id, 1_001).expect("claim pending");
    assert_eq!(claimed.state, TicketState::Claimed);
    assert_eq!(claimed.attempts, 1);
    // Second claim loses (already claimed).
    assert!(store.claim_one(&t.id, 1_002).is_none());
    assert!(store
        .transition_at(
            &t.id,
            &[TicketState::Claimed],
            TicketState::Running,
            "run",
            1_002
        )
        .is_some());
    // Fail attempts 1..3 → failed with ×3 backoff; 4th → needs_human.
    let mut now = 2_000;
    for (attempt, backoff) in [(1, 15), (2, 45), (3, 135)] {
        // simulate claim of the failed ticket once due
        if attempt > 1 {
            let due = store.claim_due(now, 4);
            assert_eq!(due.len(), 1);
            let _ = store.transition_at(
                &t.id,
                &[TicketState::Claimed],
                TicketState::Running,
                "run",
                now,
            );
        }
        let failed = store
            .fail_attempt_at(&t.id, "dias", "turn_failed_exhausted", now)
            .unwrap();
        assert_eq!(failed.state, TicketState::Failed, "attempt {attempt}");
        assert_eq!(failed.next_attempt_at, Some(now + backoff));
        now = failed.next_attempt_at.unwrap();
    }
    let due = store.claim_due(now, 4);
    assert_eq!(due.len(), 1, "4th attempt claims");
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        now,
    );
    let exhausted = store
        .fail_attempt_at(&t.id, "dias", "turn_failed_exhausted", now)
        .unwrap();
    assert_eq!(exhausted.state, TicketState::NeedsHuman);
    assert_eq!(
        exhausted.blocked_reason.as_deref(),
        Some("turn_failed_exhausted")
    );
    assert_eq!(exhausted.attempts, MAX_ATTEMPTS);
    // Terminal for the pump: nothing due.
    assert!(store.claim_due(now + 10_000, 4).is_empty());
}

#[test]
fn boot_recovery_running_ticket_and_delivery_cases() {
    let store = TicketStore::in_memory();
    // (a) plain running ticket → pending, note host restarted.
    let a = store.intake_at(chan_new("a", "chat"), 1_000).ticket;
    store.claim_one(&a.id, 1_001);
    let _ = store.transition_at(
        &a.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        1_002,
    );
    // (b) running with delivery attempted → needs_human, unknown.
    let b = store.intake_at(chan_new("b", "chat"), 1_000).ticket;
    store.claim_one(&b.id, 1_001);
    let _ = store.transition_at(
        &b.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        1_002,
    );
    let _ = store.update_at(&b.id, 1_003, |t| {
        t.delivery.status = DeliveryStatus::Attempted;
        t.delivery.reply_text = Some("the reply".to_string());
    });
    // (c) running with delivery pending+reply → failed (send-retry).
    let c = store.intake_at(chan_new("c", "chat"), 1_000).ticket;
    store.claim_one(&c.id, 1_001);
    let _ = store.transition_at(
        &c.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        1_002,
    );
    let _ = store.update_at(&c.id, 1_003, |t| {
        t.delivery.status = DeliveryStatus::Pending;
        t.delivery.reply_text = Some("unsent reply".to_string());
    });
    // (d) done ticket is untouched by recovery.
    let d = store.intake_at(chan_new("d", "chat"), 1_000).ticket;
    let _ = store.update_at(&d.id, 1_001, |t| {
        t.state = TicketState::Done;
    });

    let changed = store.recover_on_boot(5_000);
    assert_eq!(changed.len(), 3);
    let a2 = store.get(&a.id).unwrap();
    assert_eq!(a2.state, TicketState::Pending);
    assert!(a2.history.iter().any(|h| h.note.contains("host restarted")));
    let b2 = store.get(&b.id).unwrap();
    assert_eq!(b2.state, TicketState::NeedsHuman);
    assert_eq!(b2.delivery.status, DeliveryStatus::Unknown);
    assert_eq!(b2.blocked_reason.as_deref(), Some("delivery_unconfirmed"));
    assert_eq!(b2.delivery.reply_text.as_deref(), Some("the reply"));
    let c2 = store.get(&c.id).unwrap();
    assert_eq!(c2.state, TicketState::Failed);
    assert_eq!(c2.next_attempt_at, Some(5_000), "send-retry is due now");
}

#[test]
fn routine_attempted_delivery_never_resends_after_crash() {
    // F1: the routine first send goes through the same
    // attempted-marking helper as the channel path. A crash in
    // the send window leaves delivery=attempted on the ticket;
    // boot recovery must park it as unconfirmed (needs_human) and
    // the pump must NEVER claim it for a resend.
    let store = TicketStore::in_memory();
    let new = NewTicket::routine_schedule("bot1", "jobF1", 777, "do it".to_string());
    let t = store.intake_at(new, 1_000).ticket;
    assert!(!t.outcome_recorded, "outcome starts unrecorded");
    store.claim_one(&t.id, 1_001);
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "fire",
        1_002,
    );
    // Reply persisted pending, then attempted immediately before
    // the send — the exact updates deliver_ticket_reply performs.
    let _ = store.update_at(&t.id, 1_003, |tk| {
        tk.delivery.status = DeliveryStatus::Pending;
        tk.delivery.reply_text = Some("routine reply".to_string());
    });
    let _ = store.update_at(&t.id, 1_004, |tk| {
        tk.delivery.status = DeliveryStatus::Attempted;
        tk.delivery.attempts += 1;
    });
    // Crash. Boot recovery: attempted → unknown + needs_human.
    let changed = store.recover_on_boot(2_000);
    assert_eq!(changed.len(), 1);
    let after = store.get(&t.id).unwrap();
    assert_eq!(after.state, TicketState::NeedsHuman);
    assert_eq!(after.delivery.status, DeliveryStatus::Unknown);
    assert_eq!(after.blocked_reason.as_deref(), Some("delivery_unconfirmed"));
    // The pump claims nothing for this ticket: no resend window.
    assert!(store.claim_due(2_001, 4).is_empty());
    assert!(store.claim_due(9_999_999, 4).is_empty());
}

#[test]
fn delivery_transitions_and_requeue_discard() {
    let store = TicketStore::in_memory();
    let t = store.intake_at(chan_new("1", "chat"), 1_000).ticket;
    // pending → attempted → confirmed is a field-level flow.
    let _ = store.update_at(&t.id, 1_001, |tk| {
        tk.delivery.status = DeliveryStatus::Pending;
        tk.delivery.reply_text = Some(cap_reply("hello"));
    });
    let _ = store.update_at(&t.id, 1_002, |tk| {
        tk.delivery.status = DeliveryStatus::Attempted;
        tk.delivery.attempts += 1;
    });
    let _ = store.update_at(&t.id, 1_003, |tk| {
        tk.delivery.status = DeliveryStatus::Confirmed;
        tk.state = TicketState::Done;
    });
    assert_eq!(store.get(&t.id).unwrap().delivery.status, DeliveryStatus::Confirmed);
    // Discard on done is a no-op; requeue on done is refused.
    assert!(store.discard(&t.id).is_none());
    assert!(store.requeue_at(&t.id, 1_004).is_none());

    // needs_human → requeue resets attempts and delivery risk.
    let u = store.intake_at(chan_new("2", "chat"), 1_000).ticket;
    let _ = store.update_at(&u.id, 1_001, |tk| {
        tk.state = TicketState::NeedsHuman;
        tk.attempts = 4;
        tk.blocked_reason = Some("delivery_failed".to_string());
        tk.delivery.status = DeliveryStatus::Unknown;
        tk.delivery.reply_text = Some("reply".to_string());
        tk.delivery.attempts = 3;
    });
    let rq = store.requeue_at(&u.id, 2_000).unwrap();
    assert_eq!(rq.state, TicketState::Pending);
    assert_eq!(rq.attempts, 0);
    assert_eq!(rq.delivery.status, DeliveryStatus::Pending);
    // F5: discard from pending is REFUSED (design pins discard
    // to needs_human/failed)…
    assert!(store.discard(&u.id).is_none());
    assert_eq!(store.get(&u.id).unwrap().state, TicketState::Pending);
    // …and discard from failed works with the pinned note.
    let _ = store.update_at(&u.id, 2_001, |tk| {
        tk.state = TicketState::Failed;
    });
    let dc = store.discard(&u.id).unwrap();
    assert_eq!(dc.state, TicketState::Done);
    assert_eq!(dc.outcome_note.as_deref(), Some("discarded_by_human"));
}

#[test]
fn discard_refuses_states_with_a_live_turn() {
    // F5 race: an operator discarding a RUNNING ticket must not
    // flip it to done under its live turn (whose completion
    // writes would resurrect it and still send the reply). The
    // guard refuses every state that has — or may imminently
    // have — a live turn.
    let store = TicketStore::in_memory();
    let t = store.intake_at(chan_new("disc-1", "chat"), 1_000).ticket;
    assert!(store.discard(&t.id).is_none(), "pending refused");
    store.claim_one(&t.id, 1_001);
    assert!(store.discard(&t.id).is_none(), "claimed refused");
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        1_002,
    );
    assert!(store.discard(&t.id).is_none(), "running refused");
    assert_eq!(
        store.get(&t.id).unwrap().state,
        TicketState::Running,
        "the live turn's ticket is untouched, so its completion writes land normally"
    );
    // From needs_human (no live turn) discard is allowed.
    let _ = store.update_at(&t.id, 1_003, |tk| {
        tk.state = TicketState::NeedsHuman;
    });
    assert!(store.discard(&t.id).is_some());
}

#[test]
fn claim_due_respects_per_chat_channel_limit() {
    let store = TicketStore::in_memory();
    let a = store.intake_at(chan_new("1", "same-chat"), 1_000).ticket;
    let b = store.intake_at(chan_new("2", "same-chat"), 1_001).ticket;
    let c = store.intake_at(chan_new("3", "other-chat"), 1_002).ticket;
    let due = store.claim_due(2_000, 4);
    let ids: Vec<&str> = due.iter().map(|t| t.id.as_str()).collect();
    assert!(ids.contains(&a.id.as_str()));
    assert!(ids.contains(&c.id.as_str()));
    assert!(
        !ids.contains(&b.id.as_str()),
        "second ticket for the same (channel, chat) must wait"
    );
    // Once the first finishes, the second becomes claimable.
    let _ = store.update_at(&a.id, 2_001, |t| {
        t.state = TicketState::Done;
    });
    let due2 = store.claim_due(2_002, 4);
    assert_eq!(due2.len(), 1);
    assert_eq!(due2[0].id, b.id);
}

#[test]
fn by_session_prefers_live_ticket_over_newer_pending() {
    // F2 regression: webhook pre-intake of the NEXT message
    // (pending, newer) must not shadow the RUNNING ticket of the
    // turn in flight on the same session — stamps and park-block
    // resolve to the running ticket.
    let store = TicketStore::in_memory();
    let running = store.intake_at(chan_new("live-1", "chat"), 1_000).ticket;
    store.claim_one(&running.id, 1_001);
    let _ = store.transition_at(
        &running.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        1_002,
    );
    let session = store.get(&running.id).unwrap().session_id;
    // Newer pending ticket intaked on the SAME session.
    let mut newer = chan_new("live-2", "chat");
    newer.session_id = session.clone();
    let pending = store.intake_at(newer, 2_000).ticket;
    assert_eq!(pending.state, TicketState::Pending);
    assert_eq!(store.by_session(&session).unwrap().id, running.id);
    // Once the running ticket finishes, the pending one (newest
    // non-terminal) wins over the terminal one.
    let _ = store.update_at(&running.id, 2_001, |t| {
        t.state = TicketState::Done;
    });
    assert_eq!(store.by_session(&session).unwrap().id, pending.id);
    // Terminal-only fallback: with nothing live or non-terminal,
    // the done ticket still resolves (late stamps).
    let _ = store.update_at(&pending.id, 2_002, |t| {
        t.state = TicketState::Done;
    });
    let resolved = store.by_session(&session).unwrap();
    assert_eq!(resolved.id, pending.id, "newest done wins the fallback");
    // Claimed outranks pending.
    let mut c = chan_new("live-3", "chat");
    c.session_id = session.clone();
    let claimed = store.intake_at(c, 3_000).ticket;
    store.claim_one(&claimed.id, 3_001);
    let mut p = chan_new("live-4", "chat");
    p.session_id = session.clone();
    let _ = store.intake_at(p, 4_000).ticket;
    assert_eq!(store.by_session(&session).unwrap().id, claimed.id);
}

#[test]
fn park_block_hits_running_ticket_despite_newer_pending() {
    // F2 regression at the installed-store level: the exact
    // shadowing scenario — block_ticket_for_park must flip the
    // RUNNING ticket, not no-op on the newer pending one.
    let store = std::sync::Arc::new(TicketStore::in_memory());
    let mut first = chan_new("park-shadow-1", "chat");
    first.session_id = "sess_park_shadow_unique".to_string();
    let running = store.intake_at(first, 5_000).ticket;
    store.claim_one(&running.id, 5_001);
    let _ = store.transition_at(
        &running.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        5_002,
    );
    let mut second = chan_new("park-shadow-2", "chat");
    second.session_id = "sess_park_shadow_unique".to_string();
    let pending = store.intake_at(second, 6_000).ticket;
    install_ticket_store(store.clone());
    assert_eq!(
        block_ticket_for_park("sess_park_shadow_unique"),
        Some(running.id.clone()),
        "park-block must hit the running ticket"
    );
    assert_eq!(store.get(&running.id).unwrap().state, TicketState::Blocked);
    assert_eq!(
        store.get(&pending.id).unwrap().state,
        TicketState::Pending,
        "the shadowing pending ticket is untouched"
    );
    assert_eq!(
        ticket_id_for_session("sess_park_shadow_unique"),
        Some(running.id.clone())
    );
}

#[test]
fn by_session_and_list_filters() {
    let store = TicketStore::in_memory();
    let a = NewTicket::routine_schedule("bot1", "job9", 555, "do it".to_string());
    let t = store.intake_at(a, 1_000).ticket;
    assert_eq!(t.session_id, "cron_job9");
    assert_eq!(store.by_session("cron_job9").unwrap().id, t.id);
    assert!(store.by_session("nope").is_none());
    assert_eq!(
        store
            .list(&TicketFilter {
                kind: Some(TicketKind::RoutineSchedule),
                ..Default::default()
            })
            .len(),
        1
    );
    assert_eq!(
        store
            .list(&TicketFilter {
                bot_id: Some("other".to_string()),
                ..Default::default()
            })
            .len(),
        0
    );
}

#[test]
fn persistence_round_trip_and_prune() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tickets.json");
    let store = TicketStore::at_path(path.clone());
    let t = store.intake_at(chan_new("1", "chat"), 100).ticket;
    let _ = store.update_at(&t.id, 100, |tk| {
        tk.state = TicketState::Done;
        tk.outcome_note = Some("ok".to_string());
    });
    // Reopen: state survives.
    let store2 = TicketStore::at_path(path);
    let got = store2.get(&t.id).unwrap();
    assert_eq!(got.state, TicketState::Done);
    // Prune: a done ticket older than 14 days is dropped on boot
    // recovery; a needs_human one of the same age is kept.
    let old = store2.intake_at(chan_new("2", "chat"), 100).ticket;
    let _ = store2.update_at(&old.id, 100, |tk| {
        tk.state = TicketState::NeedsHuman;
    });
    let now = 100 + DONE_RETENTION_SECS + 10;
    let _ = store2.recover_on_boot(now);
    assert!(store2.get(&t.id).is_none(), "stale done pruned");
    assert!(store2.get(&old.id).is_some(), "needs_human never pruned");
}

#[test]
fn corrupt_store_file_is_moved_aside_not_silently_emptied() {
    // F6: a torn/corrupt tickets.json must not load as an empty
    // store (the next save would then silently discard all
    // outstanding work). The corrupt file is renamed aside and
    // the store starts empty with the evidence preserved.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tickets.json");
    std::fs::write(&path, b"{ this is not json").unwrap();
    let store = TicketStore::at_path(path.clone());
    assert!(store.is_empty());
    assert!(!path.exists(), "corrupt file was moved aside");
    let asides: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("tickets.json.corrupt-")
        })
        .collect();
    assert_eq!(asides.len(), 1, "exactly one corrupt aside file");
    // The store still works: the next save writes a fresh file.
    let t = store.intake_at(chan_new("1", "chat"), 100).ticket;
    assert!(path.exists());
    let store2 = TicketStore::at_path(path);
    assert!(store2.get(&t.id).is_some());
}

#[cfg(unix)]
#[test]
fn store_file_is_written_owner_only_0600() {
    // F6: tickets.json holds full message payloads and replies —
    // it must be 0600 like the neighbouring secret-adjacent
    // stores, regardless of the process umask.
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tickets.json");
    let store = TicketStore::at_path(path.clone());
    let _ = store.intake_at(chan_new("1", "chat"), 100).ticket;
    let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "tickets.json must be 0600, got {mode:o}");
}

#[test]
fn blocked_transition_api_is_supported() {
    let store = TicketStore::in_memory();
    let t = store.intake_at(chan_new("1", "chat"), 1_000).ticket;
    store.claim_one(&t.id, 1_001);
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        1_002,
    );
    let blocked = store
        .transition_at(
            &t.id,
            &[TicketState::Running],
            TicketState::Blocked,
            "parked_on_human",
            1_003,
        )
        .expect("running → blocked must be supported");
    assert_eq!(blocked.state, TicketState::Blocked);
    // Blocked tickets are duplicates for intake and never due.
    assert!(blocked.state.is_active());
    assert!(store.claim_due(9_999, 4).is_empty());
}

#[test]
fn trace_join_and_park_block_unblock_via_installed_store() {
    // Unique session so the process-wide installation cannot
    // collide with another test's tickets.
    let store = std::sync::Arc::new(TicketStore::in_memory());
    let mut new = chan_new("trace-1", "tracechat");
    new.session_id = "sess_trace_join_unique".to_string();
    let t = store.intake_at(new, 2_000).ticket;
    install_ticket_store(store.clone());
    assert_eq!(
        ticket_id_for_session("sess_trace_join_unique"),
        Some(t.id.clone())
    );
    assert_eq!(ticket_id_for_session("sess_trace_join_absent"), None);
    // Park helpers only move a RUNNING ticket.
    assert_eq!(block_ticket_for_park("sess_trace_join_unique"), None);
    store.claim_one(&t.id, 2_001);
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        2_002,
    );
    assert_eq!(
        block_ticket_for_park("sess_trace_join_unique"),
        Some(t.id.clone())
    );
    let blocked = store.get(&t.id).unwrap();
    assert_eq!(blocked.state, TicketState::Blocked);
    assert_eq!(blocked.blocked_reason.as_deref(), Some("awaiting_approval"));
    assert_eq!(
        unblock_ticket_after_park("sess_trace_join_unique"),
        Some(t.id.clone())
    );
    let running = store.get(&t.id).unwrap();
    assert_eq!(running.state, TicketState::Running);
    assert_eq!(running.blocked_reason, None);
}

#[test]
fn zombie_recovery_redrives_only_provably_dead_turns() {
    // F4: a claimed/running ticket is recovered in-process ONLY
    // when its turn is provably not live: no live broker park for
    // its session AND last update beyond ZOMBIE_STALE_SECS.
    let store = TicketStore::in_memory();
    let stale_at = 10_003 + ZOMBIE_STALE_SECS + 1;
    // (a) stale parkless running → pending (zombie_recovered),
    //     immediately claimable again (its chat un-deadlocks).
    let dead = store.intake_at(chan_new("z-1", "zchat"), 10_000).ticket;
    store.claim_one(&dead.id, 10_001);
    let _ = store.transition_at(
        &dead.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        10_002,
    );
    // (b) stale running WITH a live park (parked on approval) —
    //     a genuinely-live long turn: never recovered.
    let parked = store.intake_at(chan_new("z-2", "zchat2"), 10_000).ticket;
    let _ = store.update_at(&parked.id, 10_000, |t| {
        t.session_id = "sess_zombie_parked".to_string();
    });
    store.claim_one(&parked.id, 10_001);
    let _ = store.transition_at(
        &parked.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        10_002,
    );
    // (c) running but still within the staleness bound — a live
    //     turn in progress: never recovered.
    let fresh = store.intake_at(chan_new("z-3", "zchat3"), stale_at - 100).ticket;
    store.claim_one(&fresh.id, stale_at - 99);
    let _ = store.transition_at(
        &fresh.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        stale_at - 98,
    );
    // (d) stale claimed (dispatcher died before the turn started).
    let claimed = store.intake_at(chan_new("z-4", "zchat4"), 10_000).ticket;
    store.claim_one(&claimed.id, 10_001);
    // (e) stale running with an attempted delivery — the send may
    //     have landed: unconfirmed → needs_human, never re-driven.
    let attempted = store.intake_at(chan_new("z-5", "zchat5"), 10_000).ticket;
    store.claim_one(&attempted.id, 10_001);
    let _ = store.transition_at(
        &attempted.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        10_002,
    );
    let _ = store.update_at(&attempted.id, 10_003, |t| {
        t.delivery.status = DeliveryStatus::Attempted;
        t.delivery.reply_text = Some("maybe sent".to_string());
    });
    // (f) stale running with a persisted unsent reply → send-retry
    //     (failed, due now), NOT a turn re-run.
    let unsent = store.intake_at(chan_new("z-6", "zchat6"), 10_000).ticket;
    store.claim_one(&unsent.id, 10_001);
    let _ = store.transition_at(
        &unsent.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        10_002,
    );
    let _ = store.update_at(&unsent.id, 10_003, |t| {
        t.delivery.status = DeliveryStatus::Pending;
        t.delivery.reply_text = Some("unsent".to_string());
    });

    let live: HashSet<String> = ["sess_zombie_parked".to_string()].into_iter().collect();
    let changed = store.recover_zombies_at(&live, stale_at);
    let changed_ids: Vec<&str> = changed.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(changed.len(), 4, "dead, claimed, attempted, unsent");
    assert!(changed_ids.contains(&dead.id.as_str()));
    assert!(changed_ids.contains(&claimed.id.as_str()));
    assert!(!changed_ids.contains(&parked.id.as_str()), "live park is sacred");
    assert!(!changed_ids.contains(&fresh.id.as_str()), "within bound is sacred");

    let dead2 = store.get(&dead.id).unwrap();
    assert_eq!(dead2.state, TicketState::Pending);
    assert!(dead2.history.iter().any(|h| h.note == "zombie_recovered"));
    assert_eq!(store.get(&claimed.id).unwrap().state, TicketState::Pending);
    assert_eq!(store.get(&parked.id).unwrap().state, TicketState::Running);
    assert_eq!(store.get(&fresh.id).unwrap().state, TicketState::Running);
    let att2 = store.get(&attempted.id).unwrap();
    assert_eq!(att2.state, TicketState::NeedsHuman);
    assert_eq!(att2.delivery.status, DeliveryStatus::Unknown);
    let unsent2 = store.get(&unsent.id).unwrap();
    assert_eq!(unsent2.state, TicketState::Failed);
    assert_eq!(unsent2.next_attempt_at, Some(stale_at));
    // The recovered dead ticket is claimable in the same process —
    // the zombie no longer deadlocks its chat's queue. (The parked
    // ticket's chat is a different chat; the fresh one still holds
    // its own chat, so claim order gives dead+claimed+unsent.)
    let due = store.claim_due(stale_at, 4);
    let due_ids: Vec<&str> = due.iter().map(|t| t.id.as_str()).collect();
    assert!(due_ids.contains(&dead.id.as_str()));
    assert!(due_ids.contains(&unsent.id.as_str()));
    assert!(!due_ids.contains(&attempted.id.as_str()));
    assert!(!due_ids.contains(&parked.id.as_str()));
}

#[test]
fn empty_trigger_id_gets_unique_routine_channel_tickets() {
    // N2: two id-less trigger messages for the SAME routine must
    // mint two tickets and both must be fireable — keying on the
    // raw empty id collapsed them into the single ticket
    // `rchan|{job}|{channel}|` and suppressed the second fire as
    // a duplicate until prune (the F7a class, one hop away).
    let store = TicketStore::in_memory();
    let mk = |trigger_id: &str| {
        NewTicket::routine_channel(
            "bot1",
            "job-n2",
            "telegram",
            trigger_id,
            "channel_message:telegram".to_string(),
            "work".to_string(),
        )
    };
    let a = store.intake_at(mk(""), 5_000);
    let b = store.intake_at(mk(""), 5_001);
    assert!(a.created && b.created, "both id-less triggers are work");
    assert_ne!(a.ticket.id, b.ticket.id, "no shared collapse key");
    // A blank (whitespace-only) id is id-less too.
    let c = store.intake_at(mk("   "), 5_002);
    assert!(c.created);
    assert_ne!(c.ticket.id, a.ticket.id);
    assert_ne!(c.ticket.id, b.ticket.id);
    // Two fires: both tickets are independently claimable.
    let due = store.claim_due(5_003, 4);
    let due_ids: Vec<&str> = due.iter().map(|t| t.id.as_str()).collect();
    assert!(due_ids.contains(&a.ticket.id.as_str()));
    assert!(due_ids.contains(&b.ticket.id.as_str()));
    assert!(due_ids.contains(&c.ticket.id.as_str()));
    // A REAL trigger id still dedupes deterministically
    // (accept-once for genuine redeliveries is unchanged).
    let d1 = store.intake_at(mk("msg-9"), 5_004);
    let d2 = store.intake_at(mk("msg-9"), 5_005);
    assert!(d1.created && !d2.created);
    assert_eq!(d1.ticket.id, d2.ticket.id);
    assert_eq!(
        d1.ticket.id,
        routine_channel_ticket_id("job-n2", "telegram", "msg-9")
    );
}

#[test]
fn zombie_recovery_never_disturbs_live_routine_execution() {
    // N1 acceptance: routine turns have NO timeout, so a live
    // routine turn older than the staleness bound, unparked, must
    // NOT be recovered — no state flip, no attempt burned, no
    // outcome machinery touched — in its turn phase AND in its
    // delivery phase (bot lock already released there; the
    // live-execution registration is what proves liveness). A
    // genuinely dead routine ticket (registration gone) must
    // still be recovered and re-drivable in-process.
    let store = TicketStore::in_memory();
    let no_parks: HashSet<String> = HashSet::new();
    let t0 = 20_000;

    // (a) live routine turn, stale + unparked, execution live.
    let live_t = store
        .intake_at(
            NewTicket::routine_schedule("bot-n1", "job-n1-live", t0, "work".to_string()),
            t0,
        )
        .ticket;
    store.claim_one(&live_t.id, t0 + 1);
    let _ = store.transition_at(
        &live_t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "fire",
        t0 + 2,
    );
    // The executing segment registers for its whole duration.
    let guard = register_live_execution(&live_t.id);
    let stale_at = t0 + 2 + ZOMBIE_STALE_SECS + 1;
    let changed = store.recover_zombies_at(&no_parks, stale_at);
    assert!(changed.is_empty(), "a live routine turn is never a zombie");
    let after = store.get(&live_t.id).unwrap();
    assert_eq!(after.state, TicketState::Running);
    assert_eq!(after.attempts, 1, "no attempt burned by a phantom re-drive");
    assert!(
        !after.history.iter().any(|h| h.note.contains("zombie")),
        "no recovery note on a live ticket"
    );
    assert!(!after.outcome_recorded, "no outcome recorded for a live turn");
    assert!(
        store.claim_due(stale_at, 4).iter().all(|t| t.id != live_t.id),
        "a live ticket is never handed to the pump for re-drive"
    );

    // (b) delivery phase: the turn has returned (bot lock
    // released), the reply is persisted `pending` and the send
    // is in flight — the segment registration is STILL held
    // (execute_ticket spans delivery; deliver_ticket_reply
    // registers too). Recovery would flip this to send-retry
    // `failed` if it touched it — it must not.
    let _ = store.update_at(&live_t.id, t0 + 3, |t| {
        t.delivery.status = DeliveryStatus::Pending;
        t.delivery.reply_text = Some("the reply".to_string());
    });
    let stale_delivery = t0 + 3 + ZOMBIE_STALE_SECS + 1;
    let changed = store.recover_zombies_at(&no_parks, stale_delivery);
    assert!(changed.is_empty(), "mid-delivery is live execution too");
    let after = store.get(&live_t.id).unwrap();
    assert_eq!(after.state, TicketState::Running);
    assert_eq!(after.delivery.status, DeliveryStatus::Pending);
    assert_eq!(after.delivery.reply_text.as_deref(), Some("the reply"));

    // (c) the dispatch dies in-process (guard dropped, as on
    // panic/abort): the ticket is now genuinely dead and IS
    // recovered in-process — via the delivery branch (persisted
    // unsent reply → send-retry `failed`, due now; the turn is
    // never re-run) — and is claimable by the pump in-process.
    drop(guard);
    let changed = store.recover_zombies_at(&no_parks, stale_delivery);
    assert_eq!(changed.len(), 1, "a dead routine ticket still recovers");
    assert_eq!(changed[0].id, live_t.id);
    let after = store.get(&live_t.id).unwrap();
    assert_eq!(after.state, TicketState::Failed);
    assert_eq!(after.next_attempt_at, Some(stale_delivery));
    let due = store.claim_due(stale_delivery, 4);
    assert!(
        due.iter().any(|t| t.id == live_t.id),
        "recovered ticket is re-drivable in this process"
    );

    // (c2) a dead routine ticket with no reply at all (dispatch
    // died mid-turn, never registered again) → `pending`,
    // claimable in-process.
    let dead_t = store
        .intake_at(
            NewTicket::routine_channel(
                "bot-n1",
                "job-n1-dead",
                "telegram",
                "m-dead-n1",
                "channel_message:telegram".to_string(),
                "work".to_string(),
            ),
            t0,
        )
        .ticket;
    store.claim_one(&dead_t.id, t0 + 1);
    let _ = store.transition_at(
        &dead_t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "fire",
        t0 + 2,
    );
    let changed = store.recover_zombies_at(&no_parks, stale_at);
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].id, dead_t.id);
    assert_eq!(store.get(&dead_t.id).unwrap().state, TicketState::Pending);
    let due = store.claim_due(stale_at, 4);
    assert!(due.iter().any(|t| t.id == dead_t.id));

    // Blocked reconciliation honours a live registration too: a
    // blocked routine ticket whose turn is still executing
    // (e.g. on the eager park-resolution path) is not reconciled
    // at any age; once its execution is gone, it reconciles.
    let blocked_t = store
        .intake_at(
            NewTicket::routine_schedule("bot-n1", "job-n1-blocked", t0, "work".to_string()),
            t0,
        )
        .ticket;
    store.claim_one(&blocked_t.id, t0 + 1);
    let _ = store.transition_at(
        &blocked_t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "fire",
        t0 + 2,
    );
    let _ = store.update_at(&blocked_t.id, t0 + 3, |t| {
        t.blocked_reason = Some("awaiting_approval".to_string());
    });
    let _ = store.transition_at(
        &blocked_t.id,
        &[TicketState::Running],
        TicketState::Blocked,
        "blocked_awaiting_approval",
        t0 + 4,
    );
    let guard = register_live_execution(&blocked_t.id);
    let stale_blocked = t0 + 4 + ZOMBIE_STALE_SECS + 1;
    assert!(store.reconcile_blocked_at(&no_parks, stale_blocked).is_empty());
    assert_eq!(store.get(&blocked_t.id).unwrap().state, TicketState::Blocked);
    drop(guard);
    let changed = store.reconcile_blocked_at(&no_parks, stale_blocked);
    assert_eq!(changed.len(), 1);
    assert_eq!(store.get(&blocked_t.id).unwrap().state, TicketState::Pending);
}

#[test]
fn reconcile_blocked_returns_only_stale_parkless_blocked_to_pending() {
    let store = TicketStore::in_memory();
    let parked = store.intake_at(chan_new("rec-1", "chat"), 3_000).ticket;
    let stranded = store.intake_at(chan_new("rec-2", "chat"), 3_000).ticket;
    // Distinct resolved sessions (the tentative chan session is the
    // same for both until claim resolves it).
    let _ = store.update_at(&parked.id, 3_000, |tk| {
        tk.session_id = "sess_rec_parked".to_string();
    });
    let _ = store.update_at(&stranded.id, 3_000, |tk| {
        tk.session_id = "sess_rec_stranded".to_string();
    });
    let parked = store.get(&parked.id).unwrap();
    for t in [&parked, &stranded] {
        store.claim_one(&t.id, 3_001);
        let _ = store.transition_at(
            &t.id,
            &[TicketState::Claimed],
            TicketState::Running,
            "run",
            3_002,
        );
        let _ = store.update_at(&t.id, 3_003, |tk| {
            tk.blocked_reason = Some("awaiting_approval".to_string());
        });
        let _ = store.transition_at(
            &t.id,
            &[TicketState::Running],
            TicketState::Blocked,
            "blocked_awaiting_approval",
            3_004,
        );
    }
    let live: HashSet<String> = [parked.session_id.clone()].into_iter().collect();
    // F4: a FRESH parkless blocked ticket is left alone — its
    // turn may still be finishing on the eager resolution path.
    let changed = store.reconcile_blocked_at(&live, 3_010);
    assert!(changed.is_empty(), "fresh blocked tickets are not reconciled");
    assert_eq!(store.get(&stranded.id).unwrap().state, TicketState::Blocked);
    // Beyond the staleness bound the parkless ticket's turn is
    // provably gone: it lands in PENDING (re-drivable by the
    // pump), not `running` (which nothing re-drives).
    let stale_now = 3_004 + ZOMBIE_STALE_SECS + 1;
    let changed = store.reconcile_blocked_at(&live, stale_now);
    assert_eq!(changed.len(), 1, "only the parkless stale ticket reconciles");
    assert_eq!(changed[0].id, stranded.id);
    assert_eq!(store.get(&stranded.id).unwrap().state, TicketState::Pending);
    assert_eq!(store.get(&stranded.id).unwrap().blocked_reason, None);
    assert_eq!(store.get(&parked.id).unwrap().state, TicketState::Blocked);
    // The reconciled ticket becomes claimable once the parked
    // ticket holding the same chat's queue finishes (per-chat
    // single-flight is correct while a live park holds the chat).
    let _ = store.update_at(&parked.id, stale_now, |t| {
        t.state = TicketState::Done;
    });
    let due = store.claim_due(stale_now, 4);
    assert!(due.iter().any(|t| t.id == stranded.id));
}

#[test]
fn boot_recovery_unstrands_blocked_tickets() {
    let store = TicketStore::in_memory();
    let t = store.intake_at(chan_new("boot-blocked", "chat"), 4_000).ticket;
    store.claim_one(&t.id, 4_001);
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Claimed],
        TicketState::Running,
        "run",
        4_002,
    );
    let _ = store.transition_at(
        &t.id,
        &[TicketState::Running],
        TicketState::Blocked,
        "blocked_awaiting_approval",
        4_003,
    );
    let changed = store.recover_on_boot(4_010);
    assert_eq!(changed.len(), 1);
    let back = store.get(&t.id).unwrap();
    assert_eq!(back.state, TicketState::Pending, "blocked must not strand across a restart");
    assert_eq!(back.blocked_reason, None);
}

// ---------------------------------------------------------------------------
// Pump re-drive pause gate (bug hunt 2026-11-05, Bug C)
// ---------------------------------------------------------------------------

/// Counting harness: records how many turns it ran, answers Ok.
struct CountingHarness {
    turns: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl crate::server::Harness for CountingHarness {
    fn is_configured(&self) -> bool {
        true
    }
    fn run_turn(
        &self,
        _req: crate::server::state::TurnRequest,
    ) -> crate::server::BoxFuture<
        '_,
        Result<crate::server::state::TurnResult, crate::server::state::TurnError>,
    > {
        self.turns
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            Ok(crate::server::state::TurnResult {
                reply: "done".to_string(),
                strategy: "react".to_string(),
                errors: serde_json::Map::new(),
            })
        })
    }
}

struct PumpTempHome {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    dir: tempfile::TempDir,
    prev: Option<String>,
}

impl PumpTempHome {
    async fn set() -> Self {
        let guard = crate::connectors::TEST_ENV_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("DIAS_HOME").ok();
        std::env::set_var("DIAS_HOME", dir.path());
        Self {
            _guard: guard,
            dir,
            prev,
        }
    }
}

impl Drop for PumpTempHome {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("DIAS_HOME", v),
            None => std::env::remove_var("DIAS_HOME"),
        }
    }
}

fn pump_test_state(
    harness: std::sync::Arc<dyn crate::server::Harness>,
    tickets: std::sync::Arc<TicketStore>,
) -> crate::server::state::AppState {
    use std::sync::{Arc, Mutex as StdMutex};
    crate::server::state::AppState {
        harness,
        tools: Arc::new(crate::server::defaults::EmptyToolRegistry),
        providers: Arc::new(crate::server::defaults::StaticProviderRegistry::default()),
        storage: Arc::new(crate::server::defaults::MemoryStorage::new()),
        updater: Arc::new(crate::server::defaults::GithubUpdater::new("test")),
        channels: Arc::new(crate::server::channels::FileChannelRegistry::new()),
        channel_adapters: Arc::new(
            crate::server::channels::adapter::AdapterRegistry::default(),
        ),
        version: "test".to_string(),
        start: std::time::Instant::now(),
        skills_dir: None,
        log: Arc::new(StdMutex::new(std::collections::VecDeque::new())),
        turn: Arc::new(crate::server::state::TurnLocks::new()),
        pool: Arc::new(crate::server::state::TurnPool::new()),
        daemon_wired: false,
        api_port: 18082,
        instance_id: "test-instance".to_string(),
        mcp: dias_mcp::McpManager::new(),
        tickets,
    }
}

#[tokio::test]
async fn pump_redrive_defers_paused_routine_and_fires_after_resume() {
    use crate::tools::cron as cron_tools;
    let home = PumpTempHome::set().await;
    let turns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tickets = std::sync::Arc::new(TicketStore::in_memory());
    let state = pump_test_state(
        std::sync::Arc::new(CountingHarness {
            turns: turns.clone(),
        }),
        tickets.clone(),
    );
    let bot = state
        .storage
        .create_bot(crate::server::state::NewBot {
            name: "PumpBot".to_string(),
            description: String::new(),
            system_prompt: "You are PumpBot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .expect("create bot");
    let job = cron_tools::CronJob {
        id: "job_pump_pause".to_string(),
        bot_id: bot.id.clone(),
        name: None,
        prompt: "do the routine thing".to_string(),
        schedule: Some(cron_tools::CronSchedule::EveryMinutes { minutes: 60 }),
        trigger: None,
        accept_mode: cron_tools::AcceptMode::Auto,
        enabled: true,
        paused: true,
        created_at: 1_700_000_000,
        last_run_at: None,
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: None,
        history: Vec::new(),
    };
    let write_job = |j: &cron_tools::CronJob| {
        std::fs::write(
            home.dir.path().join("crons.json"),
            serde_json::to_string(&serde_json::json!({ "jobs": [j] })).unwrap(),
        )
        .expect("seed crons.json");
    };
    write_job(&job);
    // A routine ticket that already failed once and is due for
    // its pump retry (intaked before the owner paused the job).
    let intake = tickets.intake(NewTicket::routine_schedule(
        &bot.id,
        &job.id,
        100,
        job.prompt.clone(),
    ));
    let ticket = intake.ticket;
    assert!(tickets.claim_one(&ticket.id, 100).is_some());
    let failed = tickets
        .fail_attempt_at(&ticket.id, "dias", "turn_failed_exhausted", 100)
        .expect("fail attempt");
    assert_eq!(failed.state, TicketState::Failed);
    let _ = tickets.update_at(&ticket.id, 101, |t| {
        t.next_attempt_at = Some(1);
    });

    pump_once(&state).await;
    // The pump spawns re-drives; give them a bounded window.
    let mut settled = None;
    for _ in 0..40 {
        let t = tickets.get(&ticket.id).expect("ticket stored");
        if t.state == TicketState::Done
            || (t.state == TicketState::Failed
                && t.next_attempt_at.is_some_and(|at| at > 10_000))
        {
            settled = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let settled = settled.expect("pump settled the ticket one way or another");
    assert_eq!(
        turns.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "a paused routine must not be fired by the pump"
    );
    assert_eq!(settled.state, TicketState::Failed, "deferred, not dropped or done");
    assert!(
        settled.next_attempt_at.is_some_and(|at| at > 10_000),
        "deferral schedules a later re-check: {:?}",
        settled.next_attempt_at
    );
    assert_eq!(settled.attempts, 1, "the deferral refunds the pump's claim");

    // Resume: unpause the job, make the ticket due again — the
    // pump now fires it and the ticket completes.
    let mut resumed = job.clone();
    resumed.paused = false;
    write_job(&resumed);
    let _ = tickets.update(&ticket.id, |t| {
        t.next_attempt_at = Some(1);
    });
    pump_once(&state).await;
    let mut done = None;
    for _ in 0..40 {
        let t = tickets.get(&ticket.id).expect("ticket stored");
        if t.state == TicketState::Done {
            done = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(done.is_some(), "resumed routine fires via the pump");
    assert_eq!(turns.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[tokio::test]
async fn pump_redrive_defers_accept_mode_off_and_fires_when_mode_returns() {
    use crate::tools::cron as cron_tools;
    let home = PumpTempHome::set().await;
    let turns = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let tickets = std::sync::Arc::new(TicketStore::in_memory());
    let state = pump_test_state(
        std::sync::Arc::new(CountingHarness {
            turns: turns.clone(),
        }),
        tickets.clone(),
    );
    let bot = state
        .storage
        .create_bot(crate::server::state::NewBot {
            name: "ModeBot".to_string(),
            description: String::new(),
            system_prompt: "You are ModeBot.".to_string(),
            avatar_emoji: "🤖".to_string(),
            avatar_variant: None,
            avatar_color: None,
            allowed_tools: None,
            denied_tools: None,
            channel_bindings: None,
            skill_names: Vec::new(),
            provider_id: None,
            model: None,
            template_key: None,
        })
        .expect("create bot");
    // An externally-triggered routine whose owner has meanwhile
    // set the accept mode to Off. The job itself is enabled and
    // unpaused — only the mode stands between the ticket and a
    // fire.
    let job = cron_tools::CronJob {
        id: "job_pump_mode".to_string(),
        bot_id: bot.id.clone(),
        name: None,
        prompt: "do the triggered thing".to_string(),
        schedule: None,
        trigger: Some(cron_tools::CronTrigger::ChannelMessage {
            channel: "telegram".to_string(),
            chat_id: None,
            sender: None,
            keyword: None,
            allow_bot_messages: false,
        }),
        accept_mode: cron_tools::AcceptMode::Off,
        enabled: true,
        paused: false,
        created_at: 1_700_000_000,
        last_run_at: None,
        next_run_at: 0,
        deliver_to: None,
        consecutive_failures: 0,
        disabled_reason: None,
        source_stuck: None,
        history: Vec::new(),
    };
    let write_job = |j: &cron_tools::CronJob| {
        std::fs::write(
            home.dir.path().join("crons.json"),
            serde_json::to_string(&serde_json::json!({ "jobs": [j] })).unwrap(),
        )
        .expect("seed crons.json");
    };
    write_job(&job);
    // A ticket admitted while the mode was still Auto, failed
    // once, and now due for its pump retry.
    let intake = tickets.intake(NewTicket::routine_channel(
        &bot.id,
        &job.id,
        "telegram",
        "msg-1",
        "channel_message:telegram".to_string(),
        job.prompt.clone(),
    ));
    let ticket = intake.ticket;
    assert!(tickets.claim_one(&ticket.id, 100).is_some());
    let failed = tickets
        .fail_attempt_at(&ticket.id, "dias", "turn_failed_exhausted", 100)
        .expect("fail attempt");
    assert_eq!(failed.state, TicketState::Failed);
    let _ = tickets.update_at(&ticket.id, 101, |t| {
        t.next_attempt_at = Some(1);
    });

    pump_once(&state).await;
    // Bounded settle windows, much wider than the paused test's:
    // the re-drive runs on a spawned task and parallel batches on
    // a small shared cell starved a 5s window twice (the test
    // passes isolated in ~0.1s and in the full suite) — the
    // window only waits for scheduling, the assertions below are
    // unchanged.
    let mut settled = None;
    for _ in 0..240 {
        let t = tickets.get(&ticket.id).expect("ticket stored");
        if t.state == TicketState::Failed
            && t.next_attempt_at.is_some_and(|at| at > 10_000)
        {
            settled = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let settled = settled.expect("pump settled the ticket one way or another");
    assert_eq!(
        turns.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "accept mode Off must not be fired by the pump"
    );
    assert_eq!(settled.state, TicketState::Failed, "deferred, not dropped or done");
    assert_eq!(settled.attempts, 1, "the deferral refunds the pump's claim");
    assert!(
        settled
            .history
            .iter()
            .any(|h| h.note.contains("deferred_accept_mode_off")),
        "the deferral reason is recorded on the ticket: {:?}",
        settled.history
    );

    // Mode back to Auto + ticket due again: the pump fires it.
    let mut restored = job.clone();
    restored.accept_mode = cron_tools::AcceptMode::Auto;
    write_job(&restored);
    let _ = tickets.update(&ticket.id, |t| {
        t.next_attempt_at = Some(1);
    });
    pump_once(&state).await;
    let mut done = None;
    for _ in 0..240 {
        let t = tickets.get(&ticket.id).expect("ticket stored");
        if t.state == TicketState::Done {
            done = Some(t);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(done.is_some(), "mode restored to auto: the pump fires the ticket");
    assert_eq!(turns.load(std::sync::atomic::Ordering::SeqCst), 1);
}
