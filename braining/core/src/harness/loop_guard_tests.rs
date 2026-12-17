//! Tests for the loop guard.
//! The state machine is exercised directly — scripted dispatch /
//! result / evaluate sequences, no model involved. The fixed
//! verification battery lives in `loop_guard_battery_tests.rs`;
//! the scenarios here pin the mechanics the battery relies on.

use super::*;
use serde_json::json;

fn guard(max_turns: usize) -> LoopGuard {
    LoopGuard::new(
        LoopGuardMode::Shadow,
        max_turns,
        "sess-test",
        GuardSurface::Chat,
    )
}

fn dispatch(g: &mut LoopGuard, id: &str, tool: &str, args: Value) -> Vec<ShadowEvent> {
    g.check_dispatch("bot-a", id, tool, &args, &SecretShield::empty())
        .events
}

/// A dispatch the dispatch layer itself refuses (unknown tool):
/// labelled Deterministic at the source, then the error result.
fn dead_dispatch(g: &mut LoopGuard, id: &str, tool: &str, args: Value) -> Vec<ShadowEvent> {
    let mut events = dispatch(g, id, tool, args);
    g.mark_dispatch_error(id, ErrorClass::Deterministic);
    g.record_result(id, "Error: Tool 'x' not found", true);
    events.append(&mut g.evaluate_after_batch("bot-a", false).events);
    events
}

fn signals(events: &[ShadowEvent], kind: &str) -> Vec<String> {
    events
        .iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.signal.clone().unwrap_or_default())
        .collect()
}

// -- fingerprints ----------------------------------------------------

#[test]
fn fingerprint_ignores_key_order_recursively() {
    let shield = SecretShield::empty();
    let a = call_fingerprint(
        "read_file",
        &json!({"path": "x", "opts": {"b": 1, "a": 2}}),
        &shield,
    );
    let b = call_fingerprint(
        "read_file",
        &json!({"opts": {"a": 2, "b": 1}, "path": "x"}),
        &shield,
    );
    assert_eq!(a, b, "same call, different key order must match");
    let c = call_fingerprint(
        "read_file",
        &json!({"path": "y", "opts": {"a": 2, "b": 1}}),
        &shield,
    );
    assert_ne!(a, c, "different args must differ");
    let d = call_fingerprint(
        "write_file",
        &json!({"path": "x", "opts": {"b": 1, "a": 2}}),
        &shield,
    );
    assert_ne!(a, d, "different tool must differ");
}

#[test]
fn fingerprint_masks_known_secrets_before_hashing() {
    // A shield that tracks one planted provider key.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("providers.json"),
        r#"{"active":"openai","providers":{"openai":{"api_key":"loopguard-FAKE-key-0123456789abcdef"}}}"#,
    )
    .unwrap();
    let shield = SecretShield::build_from_home(dir.path());
    assert!(!shield.is_empty(), "fixture shield must track the key");

    let with_secret = call_fingerprint(
        "http_post",
        &json!({"api_key": "loopguard-FAKE-key-0123456789abcdef", "q": "x"}),
        &shield,
    );
    // The same call with the credential already replaced by the
    // shield's marker fingerprints identically: the raw value
    // never entered the digest input.
    let with_marker = call_fingerprint(
        "http_post",
        &json!({"api_key": "[REDACTED:provider_key]", "q": "x"}),
        &shield,
    );
    assert_eq!(with_secret, with_marker);
    // And without a shield the two differ — proving the equality
    // above comes from masking, not from ignoring the field.
    let bare = SecretShield::empty();
    let unmasked = call_fingerprint(
        "http_post",
        &json!({"api_key": "loopguard-FAKE-key-0123456789abcdef", "q": "x"}),
        &bare,
    );
    assert_ne!(unmasked, with_marker);
}

#[test]
fn result_fingerprint_drops_volatile_fields() {
    let a = result_fingerprint(r#"{"status":"ok","timestamp":111,"request_id":"a1"}"#);
    let b = result_fingerprint(r#"{"status":"ok","timestamp":222,"request_id":"b2"}"#);
    assert_eq!(a.fp, b.fp, "clock/id churn must not look like new evidence");
    let c = result_fingerprint(r#"{"status":"changed","timestamp":111,"request_id":"a1"}"#);
    assert_ne!(a.fp, c.fp);
}

#[test]
fn result_fingerprint_marks_images_always_novel() {
    let p = result_fingerprint(r#"{"image_base64":"AAAABBBB","width":800}"#);
    assert!(p.has_image);
    assert_eq!(
        p.fp, None,
        "an image result never gets a comparable fingerprint"
    );
}

// -- error classification -------------------------------

#[test]
fn classify_prefers_dispatch_then_hint_then_heuristic() {
    // Source 1 wins over everything the text suggests.
    assert_eq!(
        classify_error("Error: timed out", Some(ErrorClass::Deterministic)),
        (ErrorClass::Deterministic, ErrorSource::Dispatch)
    );
    // Source 2: the tool's own declared hint.
    assert_eq!(
        classify_error(r#"{"error_kind":"transient","detail":"slow"}"#, None),
        (ErrorClass::Transient, ErrorSource::ToolHint)
    );
    // Source 3: heuristic — transient markers…
    assert_eq!(
        classify_error("Error: 503 Service Unavailable", None),
        (ErrorClass::Transient, ErrorSource::Heuristic)
    );
    // …and anything else is Unknown — the heuristic NEVER yields
    // Deterministic, however dead the error looks in prose.
    assert_eq!(
        classify_error("Error: file not found: /missing.txt", None),
        (ErrorClass::Unknown, ErrorSource::Heuristic)
    );
    assert_eq!(
        classify_error("Error: invalid argument 'foo'", None),
        (ErrorClass::Unknown, ErrorSource::Heuristic)
    );
}

// -- thresholds are budget functions, not constants -------------------

#[test]
fn thresholds_scale_with_the_turn_budget() {
    assert_eq!(
        soft_threshold(Signal::DeadCall, ErrorClass::Deterministic, 6),
        2
    );
    assert_eq!(
        soft_threshold(Signal::DeadCall, ErrorClass::Deterministic, 16),
        3
    );
    assert_eq!(
        soft_threshold(Signal::NoProgress, ErrorClass::Unknown, 16),
        6
    );
    assert_eq!(
        soft_threshold(Signal::SameAnswer, ErrorClass::Unknown, 16),
        4
    );
    assert_eq!(ceiling_threshold(6), 3);
    assert_eq!(ceiling_threshold(16), 8);
    // Unknown dead calls need more evidence than labelled ones.
    assert!(
        soft_threshold(Signal::DeadCall, ErrorClass::Unknown, 6)
            > soft_threshold(Signal::DeadCall, ErrorClass::Deterministic, 6)
    );
    // Transient failures never feed the dead-call signal.
    assert_eq!(
        soft_threshold(Signal::DeadCall, ErrorClass::Transient, 6),
        usize::MAX
    );
    // A bigger budget never gets a SMALLER threshold.
    for signal in [Signal::DeadCall, Signal::SameAnswer, Signal::NoProgress] {
        assert!(
            soft_threshold(signal, ErrorClass::Deterministic, 16)
                >= soft_threshold(signal, ErrorClass::Deterministic, 6)
        );
    }
}

// -- the ladder ------------------------------------------

#[test]
fn dead_call_climbs_note_refuse_stop() {
    let mut g = guard(6);
    let args = json!({"path": "x"});
    // First dead dispatch: nothing yet.
    let ev = dead_dispatch(&mut g, "c1", "ghost", args.clone());
    assert!(
        signals(&ev, "note").is_empty(),
        "one dead call is not a loop: {ev:?}"
    );
    // Second: NOTE (soft threshold for budget 6 is 2).
    let ev = dead_dispatch(&mut g, "c2", "ghost", args.clone());
    assert_eq!(signals(&ev, "note"), vec!["dead_call".to_string()]);
    // Dispatched again after the NOTE: REFUSE rung at dispatch.
    let ev = dispatch(&mut g, "c3", "ghost", args.clone());
    assert_eq!(signals(&ev, "refuse"), vec!["dead_call".to_string()]);
    g.mark_dispatch_error("c3", ErrorClass::Deterministic);
    g.record_result("c3", "Error: Tool 'x' not found", true);
    // And again after REFUSE: STOP rung.
    let ev = dispatch(&mut g, "c4", "ghost", args.clone());
    assert_eq!(signals(&ev, "stop"), vec!["dead_call".to_string()]);
    // Turn end reconciles against how the turn really ended.
    let ev = g.finish_turn("bot-a", "early_exit:repeated_errors");
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].kind, "turn_end");
    assert_eq!(
        ev[0].stop_reason.as_deref(),
        Some("early_exit:repeated_errors")
    );
    assert_eq!(ev[0].bot_id, "bot-a");
}

#[test]
fn heuristic_only_errors_never_build_a_dead_call_signal() {
    // The same dead-looking error text, four times, but never
    // labelled at dispatch and never declared by the tool: the
    // classifier can only call it Unknown, so the
    // dead-call ladder must stay silent no matter how often it
    // repeats. (The no-progress signal may still speak — that is
    // the sanctioned independent path, not this signal.)
    let mut g = guard(16);
    let mut all = Vec::new();
    for i in 0..4 {
        let id = format!("c{i}");
        all.append(&mut dispatch(
            &mut g,
            &id,
            "read_file",
            json!({"path": "/missing"}),
        ));
        g.record_result(&id, "Error: file not found: /missing", true);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    assert!(
        all.iter().all(|e| e.signal.as_deref() != Some("dead_call")),
        "heuristic-only errors produced a dead_call decision: {all:?}"
    );
}

#[test]
fn transient_failures_then_success_stay_silent() {
    let mut g = guard(6);
    let mut all = Vec::new();
    for (id, obs) in [
        ("c1", "Error: request timed out after 30s (gateway A)"),
        ("c2", "Error: request timed out after 30s (gateway B)"),
    ] {
        all.append(&mut dispatch(
            &mut g,
            id,
            "web_fetch",
            json!({"url": "https://x"}),
        ));
        g.record_result(id, obs, true);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    all.append(&mut dispatch(
        &mut g,
        "c3",
        "web_fetch",
        json!({"url": "https://x"}),
    ));
    g.record_result("c3", "the page content", false);
    all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    assert!(all.is_empty(), "transient weather is not a loop: {all:?}");
    assert!(g.finish_turn("bot-a", "ok").is_empty());
}

#[test]
fn same_answer_notes_once_then_refuses_on_redispatch() {
    let mut g = guard(6);
    let mut notes = Vec::new();
    for id in ["c1", "c2"] {
        dispatch(&mut g, id, "poll_status", json!({"job": "j1"}));
        g.record_result(id, "status: running", false);
        notes.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    let note_signals = signals(&notes, "note");
    assert_eq!(
        note_signals,
        vec!["same_answer".to_string()],
        "the second identical result NOTE's the fingerprint: {notes:?}"
    );
    // The fingerprint was NOTE'd: dispatching it again climbs to
    // REFUSE at dispatch time…
    let ev = dispatch(&mut g, "c3", "poll_status", json!({"job": "j1"}));
    assert_eq!(signals(&ev, "refuse"), vec!["same_answer".to_string()]);
    g.record_result("c3", "status: running", false);
    // …and once more climbs to STOP.
    let ev = dispatch(&mut g, "c4", "poll_status", json!({"job": "j1"}));
    assert_eq!(signals(&ev, "stop"), vec!["same_answer".to_string()]);
}

#[test]
fn polling_with_changing_results_is_not_a_loop() {
    let mut g = guard(6);
    let mut all = Vec::new();
    for (id, obs) in [
        ("c1", "progress: 10%"),
        ("c2", "progress: 55%"),
        ("c3", "progress: 100% — done"),
    ] {
        all.append(&mut dispatch(
            &mut g,
            id,
            "poll_status",
            json!({"job": "j1"}),
        ));
        g.record_result(id, obs, false);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    assert!(
        all.is_empty(),
        "legitimate polling produced decisions: {all:?}"
    );
}

#[test]
fn alternating_loop_is_caught_by_no_progress() {
    // A→B→A→B with slightly different args each time (so neither
    // the old whole-turn signature check nor the per-call
    // same-answer signal can see it) but results that never
    // change: only the no-progress signal catches this.
    let mut g = guard(6);
    let mut all = Vec::new();
    for (id, tool, n, obs) in [
        ("c1", "read_a", 1, "alpha"),
        ("c2", "read_b", 2, "beta"),
        ("c3", "read_a", 3, "alpha"),
        ("c4", "read_b", 4, "beta"),
    ] {
        all.append(&mut dispatch(&mut g, id, tool, json!({"n": n})));
        g.record_result(id, obs, false);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    assert!(
        all.iter()
            .any(|e| e.kind == "note" && e.signal.as_deref() == Some("no_progress")),
        "alternating loop produced no no-progress NOTE: {all:?}"
    );
    assert!(
        all.iter()
            .all(|e| e.signal.as_deref() != Some("same_answer")),
        "same-answer must not fire — every call's args differed: {all:?}"
    );
}

#[test]
fn image_results_never_count_as_same_answer() {
    let mut g = guard(6);
    let mut all = Vec::new();
    for id in ["c1", "c2", "c3"] {
        all.append(&mut dispatch(&mut g, id, "screenshot", json!({})));
        g.record_result(id, r#"{"image_base64":"AAAABBBB","width":800}"#, false);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    assert!(
        all.is_empty(),
        "identical screenshot payloads are still new evidence: {all:?}"
    );
}

#[test]
fn off_mode_records_and_decides_nothing() {
    let mut g = LoopGuard::new(LoopGuardMode::Off, 6, "sess-test", GuardSurface::Chat);
    for i in 0..4 {
        let id = format!("c{i}");
        assert!(dispatch(&mut g, &id, "ghost", json!({})).is_empty());
        g.mark_dispatch_error(&id, ErrorClass::Deterministic);
        g.record_result(&id, "Error: Tool 'x' not found", true);
        assert!(g.evaluate_after_batch("bot-a", false).events.is_empty());
    }
    assert!(g.finish_turn("bot-a", "ok").is_empty());
}

#[test]
fn reset_clears_the_ladder() {
    let mut g = guard(6);
    let args = json!({"path": "x"});
    dead_dispatch(&mut g, "c1", "ghost", args.clone());
    let ev = dead_dispatch(&mut g, "c2", "ghost", args.clone());
    assert_eq!(signals(&ev, "note"), vec!["dead_call".to_string()]);
    g.reset(6);
    // Same fingerprint in a fresh turn: no REFUSE — the NOTE
    // belonged to the previous turn.
    let ev = dispatch(&mut g, "c3", "ghost", args);
    assert!(ev.is_empty(), "ladder leaked across turns: {ev:?}");
}

// -- enforcement verdicts ------------------------------------------

fn active_guard(max_turns: usize) -> LoopGuard {
    LoopGuard::new(
        LoopGuardMode::Active,
        max_turns,
        "sess-test",
        GuardSurface::Chat,
    )
}

fn dispatch_check(g: &mut LoopGuard, id: &str, tool: &str, args: Value) -> DispatchCheck {
    g.check_dispatch("bot-a", id, tool, &args, &SecretShield::empty())
}

#[test]
fn active_mode_refuses_then_stops_at_dispatch() {
    let mut g = active_guard(6);
    let args = json!({"path": "x"});
    // Two dead dispatches climb to the NOTE (budget-6 floor = 2);
    // every dispatch so far proceeds.
    for id in ["c1", "c2"] {
        let check = dispatch_check(&mut g, id, "ghost", args.clone());
        assert_eq!(check.verdict, DispatchVerdict::Proceed);
        g.mark_dispatch_error(id, ErrorClass::Deterministic);
        g.record_result(id, "Error: Tool 'x' not found", true);
    }
    let evaluation = g.evaluate_after_batch("bot-a", false);
    assert_eq!(
        signals(&evaluation.events, "note"),
        vec!["dead_call".to_string()]
    );
    // Active mode: the NOTE carries the text the loop injects.
    assert_eq!(evaluation.notes.len(), 1);
    assert!(
        evaluation.notes[0].contains("ghost") && evaluation.notes[0].contains('2'),
        "note must name the tool and the evidence: {:?}",
        evaluation.notes
    );
    assert_eq!(evaluation.stop, None);
    // Dispatched again after the NOTE: REFUSE — the call must
    // not run (no pending entry is left for a result either).
    let check = dispatch_check(&mut g, "c3", "ghost", args.clone());
    assert_eq!(
        check.verdict,
        DispatchVerdict::Refuse {
            signal: Signal::DeadCall
        }
    );
    g.record_result("c3", "status: running", false); // no-op: nothing pending
                                                     // Dispatched yet again: STOP — refused at dispatch, and the
                                                     // signal is parked for the loop's post-batch enforcement.
    let check = dispatch_check(&mut g, "c4", "ghost", args);
    assert_eq!(
        check.verdict,
        DispatchVerdict::Stop {
            signal: Signal::DeadCall
        }
    );
    let evaluation = g.evaluate_after_batch("bot-a", false);
    assert_eq!(evaluation.stop, Some(Signal::DeadCall));
    // The parked stop is consumed exactly once.
    assert_eq!(g.evaluate_after_batch("bot-a", false).stop, None);
}

#[test]
fn shadow_mode_never_enforces_the_ladder() {
    // The identical dead-loop sequence in shadow mode: every
    // verdict is Proceed, the evaluation carries no note text
    // and no stop — decisions exist only as shadow events.
    let mut g = guard(6);
    let args = json!({"path": "x"});
    for id in ["c1", "c2", "c3", "c4"] {
        let check = dispatch_check(&mut g, id, "ghost", args.clone());
        assert_eq!(check.verdict, DispatchVerdict::Proceed);
        g.mark_dispatch_error(id, ErrorClass::Deterministic);
        g.record_result(id, "Error: Tool 'x' not found", true);
        let evaluation = g.evaluate_after_batch("bot-a", false);
        assert!(evaluation.notes.is_empty());
        assert_eq!(evaluation.stop, None);
    }
}

#[test]
fn active_no_progress_stop_surfaces_at_the_ceiling() {
    // Alternating calls, results never new (the state-machine
    // shape of battery scenario 2): budget 6 → NOTE at streak 2
    // (⌈6/3⌉), STOP at the ceiling 3 — surfaced by the post-batch
    // evaluation, since no single fingerprint is at fault.
    let mut g = active_guard(6);
    let mut stop = None;
    for (id, tool, n, obs) in [
        ("c1", "read_a", 1, "alpha"),
        ("c2", "read_b", 2, "beta"),
        ("c3", "read_a", 3, "alpha"),
        ("c4", "read_b", 4, "beta"),
        ("c5", "read_a", 5, "alpha"),
    ] {
        dispatch_check(&mut g, id, tool, json!({"n": n}));
        g.record_result(id, obs, false);
        let evaluation = g.evaluate_after_batch("bot-a", false);
        if id == "c4" {
            assert_eq!(evaluation.notes.len(), 1, "NOTE at the soft threshold");
            assert!(evaluation.notes[0].contains("nothing new"));
        }
        stop = evaluation.stop;
    }
    assert_eq!(stop, Some(Signal::NoProgress));
}

#[test]
fn enforcement_texts_name_the_tool_and_never_args() {
    let note = note_text(Signal::SameAnswer, Some("poll_status"), 3);
    assert!(note.contains("poll_status") && note.contains('3'));
    let refusal = refusal_text(Signal::DeadCall, "read_file", false);
    assert!(refusal.contains("read_file") && refusal.contains("did not run"));
    let stop = refusal_text(Signal::DeadCall, "read_file", true);
    assert!(stop.contains("ending the turn"));
}

// -- mode resolution + shadow writer -----------------------------------

#[test]
fn mode_resolution_env_beats_file_beats_default() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    assert_eq!(
        resolve_loop_guard_mode_at(home, None),
        LoopGuardMode::Shadow
    );
    set_persisted_mode_at(home, LoopGuardMode::Active).unwrap();
    assert_eq!(
        resolve_loop_guard_mode_at(home, None),
        LoopGuardMode::Active
    );
    assert_eq!(
        resolve_loop_guard_mode_at(home, Some("off")),
        LoopGuardMode::Off
    );
    // An unparseable env value falls through to the stored mode.
    assert_eq!(
        resolve_loop_guard_mode_at(home, Some("bogus")),
        LoopGuardMode::Active
    );
    set_persisted_mode_at(home, LoopGuardMode::Off).unwrap();
    assert_eq!(resolve_loop_guard_mode_at(home, None), LoopGuardMode::Off);
}

// -- error progress is class novelty, not text novelty -------

#[test]
fn varied_dead_reads_are_caught_by_no_progress() {
    // The repeated-dead-read shape: six reads of six DIFFERENT
    // missing files. Every error text is novel, but the class
    // (heuristic Unknown) is learned once — so the no-progress
    // streak climbs: NOTE at the soft threshold (2 at budget 6),
    // STOP decision at the ceiling (3). And the
    // heuristic-only errors still never build a dead-call signal.
    let mut g = guard(6);
    let mut all = Vec::new();
    for i in 1..=6 {
        let id = format!("c{i}");
        all.append(&mut dispatch(
            &mut g,
            &id,
            "read_file",
            json!({"path": format!("miss_{i}.txt")}),
        ));
        g.record_result(&id, &format!("Error: file not found: miss_{i}.txt"), true);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    assert!(
        all.iter()
            .any(|e| e.kind == "note" && e.signal.as_deref() == Some("no_progress")),
        "varied dead reads produced no no-progress NOTE: {all:?}"
    );
    assert!(
        all.iter()
            .any(|e| e.kind == "stop" && e.signal.as_deref() == Some("no_progress")),
        "varied dead reads produced no no-progress STOP decision: {all:?}"
    );
    assert!(
        all.iter().all(|e| e.signal.as_deref() != Some("dead_call")),
        "heuristic-only errors must never build a dead_call signal (§9.1): {all:?}"
    );
}

#[test]
fn a_new_error_class_is_progress_again() {
    // One timeout (Transient — progress), a second timeout with
    // different text (same class — no progress), then a
    // not-found (Unknown — a NEW class, progress again), then a
    // success: the streak peaks at 1, below the budget-6 soft
    // threshold of 2, so the guard stays silent. Genuinely
    // different failure modes are information, once each.
    let mut g = guard(6);
    let mut all = Vec::new();
    for (id, obs) in [
        ("c1", "Error: request timed out after 30s (gateway A)"),
        ("c2", "Error: request timed out after 45s (gateway B)"),
        ("c3", "Error: file not found: /missing"),
    ] {
        all.append(&mut dispatch(
            &mut g,
            id,
            "web_fetch",
            json!({"url": "https://x"}),
        ));
        g.record_result(id, obs, true);
        all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    }
    all.append(&mut dispatch(
        &mut g,
        "c4",
        "web_fetch",
        json!({"url": "https://x"}),
    ));
    g.record_result("c4", "the page content", false);
    all.append(&mut g.evaluate_after_batch("bot-a", false).events);
    assert!(
        all.is_empty(),
        "one failure of each class is exploration, not a loop: {all:?}"
    );
}

// -- learning: stats store, EWMA baselines, adjustments ----------

fn stored_guard(dir: &std::path::Path, max_turns: usize) -> LoopGuard {
    let mut g = guard(max_turns);
    g.set_store_home(Some(dir.to_path_buf()));
    g
}

/// Drive one closed retry episode for `tool`: `fails` failures
/// (varied args — the episode is the tool's, not one call's),
/// then a success with fresh content.
fn episode(g: &mut LoopGuard, tool: &str, fails: usize, tag: &str) {
    for i in 0..fails {
        let id = format!("{tag}-f{i}");
        dispatch(g, &id, tool, json!({"n": i}));
        g.record_result(&id, "Error: request timed out", true);
    }
    let id = format!("{tag}-ok");
    dispatch(g, &id, tool, json!({"n": fails}));
    g.record_result(&id, &format!("fresh result {tag}"), false);
    g.evaluate_after_batch("bot-a", false);
}

fn baseline_of(stats: &GuardStats, bot: &str, tool: &str, surface: &str) -> Option<f64> {
    stats
        .bots
        .get(bot)?
        .tools
        .get(tool)?
        .surfaces
        .get(surface)?
        .baseline
}

#[test]
fn learning_seeds_then_eases_the_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = stored_guard(dir.path(), 10);
    episode(&mut g, "flaky_api", 3, "t1");
    g.finish_turn("bot-a", "ok");
    let stats = load_stats_at(dir.path());
    assert_eq!(
        baseline_of(&stats, "bot-a", "flaky_api", "chat"),
        Some(3.0),
        "the first clear turn seeds the baseline with its sample"
    );
    assert_eq!(stats.bots["bot-a"].outcomes.completed, 1);
    // The creation was audited.
    let adj = std::fs::read_to_string(adjustments_path_at(dir.path())).unwrap();
    assert!(
        adj.contains("\"flaky_api\"") && adj.contains("\"old\":null"),
        "baseline creation must be audited: {adj}"
    );
    // A second turn whose episode is shorter eases the baseline
    // one bounded EWMA step (α = 1/5): 3 + (1 − 3)/5 = 2.6.
    let mut g = stored_guard(dir.path(), 10);
    episode(&mut g, "flaky_api", 1, "t2");
    g.finish_turn("bot-a", "ok");
    let stats = load_stats_at(dir.path());
    let baseline = baseline_of(&stats, "bot-a", "flaky_api", "chat").unwrap();
    assert!(
        (baseline - 2.6).abs() < 1e-9,
        "EWMA must ease, not jump: {baseline}"
    );
    let cell = &stats.bots["bot-a"].tools["flaky_api"].surfaces["chat"];
    assert_eq!(cell.samples, 2);
}

#[test]
fn learned_baseline_moves_the_dead_call_threshold() {
    let dir = tempfile::tempdir().unwrap();
    // Seed: tool "ghost" needed a 3-failure episode before it
    // produced anything — its dead-call NOTE threshold becomes 3
    // (the prior floor at budget 10 is 2).
    let mut g = stored_guard(dir.path(), 10);
    episode(&mut g, "ghost", 3, "seed");
    g.finish_turn("bot-a", "ok");

    let mut g = stored_guard(dir.path(), 10);
    let args = json!({"path": "x"});
    let ev = dead_dispatch(&mut g, "c1", "ghost", args.clone());
    assert!(signals(&ev, "note").is_empty());
    let ev = dead_dispatch(&mut g, "c2", "ghost", args.clone());
    assert!(
        signals(&ev, "note").is_empty(),
        "the learned baseline (3) must hold the NOTE past the prior floor (2): {ev:?}"
    );
    let ev = dead_dispatch(&mut g, "c3", "ghost", args);
    assert_eq!(signals(&ev, "note"), vec!["dead_call".to_string()]);
}

#[test]
fn learned_thresholds_stay_inside_the_budget_clamps() {
    let dir = tempfile::tempdir().unwrap();
    let mut stats = GuardStats::default();
    let bot = stats.bots.entry("bot-a".to_string()).or_default();
    for (tool, baseline) in [("huge", 100.0), ("tiny", 0.1)] {
        bot.tools
            .entry(tool.to_string())
            .or_default()
            .surfaces
            .entry("chat".to_string())
            .or_default()
            .baseline = Some(baseline);
    }
    save_stats_at(dir.path(), &stats).unwrap();
    let mut g = stored_guard(dir.path(), 10);
    g.ensure_baselines("bot-a");
    assert_eq!(
        g.soft_threshold_for(Signal::DeadCall, ErrorClass::Deterministic, Some("huge")),
        ceiling_threshold(10),
        "learning may never loosen past the ceiling"
    );
    assert_eq!(
        g.soft_threshold_for(Signal::SameAnswer, ErrorClass::Unknown, Some("tiny")),
        floor_threshold(10),
        "learning may never tighten below the floor"
    );
    // No baseline → the prior, untouched.
    assert_eq!(
        g.soft_threshold_for(Signal::DeadCall, ErrorClass::Deterministic, Some("other")),
        soft_threshold(Signal::DeadCall, ErrorClass::Deterministic, 10)
    );
    // No-progress has no tool key and never learns.
    assert_eq!(
        g.soft_threshold_for(Signal::NoProgress, ErrorClass::Unknown, Some("huge")),
        soft_threshold(Signal::NoProgress, ErrorClass::Unknown, 10)
    );
}

#[test]
fn baselines_never_cross_bot_or_surface() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = stored_guard(dir.path(), 10);
    episode(&mut g, "ghost", 3, "seed");
    g.finish_turn("bot-a", "ok");
    let stats = load_stats_at(dir.path());
    assert_eq!(baseline_of(&stats, "bot-a", "ghost", "chat"), Some(3.0));
    assert_eq!(baseline_of(&stats, "bot-b", "ghost", "chat"), None);
    assert_eq!(baseline_of(&stats, "bot-a", "ghost", "subagent"), None);

    // Another bot's guard reads priors, not bot-a's baseline…
    let mut g = stored_guard(dir.path(), 10);
    g.ensure_baselines("bot-b");
    assert_eq!(
        g.soft_threshold_for(Signal::DeadCall, ErrorClass::Deterministic, Some("ghost")),
        floor_threshold(10)
    );
    // …and so does the same bot on the subagent surface.
    let mut g = stored_guard(dir.path(), 10);
    g.set_surface(GuardSurface::Subagent);
    g.ensure_baselines("bot-a");
    assert_eq!(
        g.soft_threshold_for(Signal::DeadCall, ErrorClass::Deterministic, Some("ghost")),
        floor_threshold(10)
    );
}

#[test]
fn ambiguous_turns_teach_nothing() {
    let dir = tempfile::tempdir().unwrap();
    for reason in ["cancelled", "budget_exhausted", "error: dias"] {
        let mut g = stored_guard(dir.path(), 10);
        episode(&mut g, "flaky_api", 3, "t");
        g.finish_turn("bot-a", reason);
    }
    let stats = load_stats_at(dir.path());
    assert!(
        stats.bots.is_empty(),
        "user-stopped / ambiguous turns must leave no trace in the store: {stats:?}"
    );
}

#[test]
fn deleting_the_store_rolls_back_to_priors() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = stored_guard(dir.path(), 10);
    episode(&mut g, "ghost", 3, "seed");
    g.finish_turn("bot-a", "ok");
    assert_eq!(
        baseline_of(&load_stats_at(dir.path()), "bot-a", "ghost", "chat"),
        Some(3.0)
    );
    // The rollback act: delete the store. A fresh guard on the
    // same home reads no baselines and is back on priors.
    std::fs::remove_file(stats_path_at(dir.path())).unwrap();
    let mut g = stored_guard(dir.path(), 10);
    g.ensure_baselines("bot-a");
    assert_eq!(
        g.soft_threshold_for(Signal::DeadCall, ErrorClass::Deterministic, Some("ghost")),
        floor_threshold(10),
        "deleting stats.json must restore the prior threshold"
    );
}

#[test]
fn interventions_and_outcomes_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = stored_guard(dir.path(), 10);
    let args = json!({"path": "x"});
    for id in ["c1", "c2", "c3", "c4"] {
        dead_dispatch(&mut g, id, "ghost", args.clone());
    }
    g.finish_turn("bot-a", "max_turns");
    let stats = load_stats_at(dir.path());
    assert_eq!(stats.bots["bot-a"].outcomes.max_turns, 1);
    let cell = &stats.bots["bot-a"].tools["ghost"].surfaces["chat"];
    assert!(
        cell.interventions.note >= 1 && cell.interventions.stop >= 1,
        "the ladder's interventions must be counted per (bot, tool, surface): {cell:?}"
    );
    // A dead loop never closes an episode → no baseline sample.
    assert_eq!(cell.baseline, None);
    assert_eq!(cell.samples, 0);
}

#[test]
fn effectiveness_reconciles_stops_against_turn_endings() {
    let dir = tempfile::tempdir().unwrap();
    // Two sessions with the same dead-loop shape (NOTE → REFUSE
    // → STOP at the 4th dispatch, then one more dispatch in
    // shadow): one turn dies on its budget, the other completes
    // anyway.
    let mut events = Vec::new();
    for (session, ending) in [("sess-loop", "max_turns"), ("sess-lucky", "ok")] {
        let mut g = LoopGuard::new(LoopGuardMode::Shadow, 10, session, GuardSurface::Chat);
        let args = json!({"path": "x"});
        for id in ["c1", "c2", "c3", "c4", "c5"] {
            events.append(&mut dispatch(&mut g, id, "ghost", args.clone()));
            g.mark_dispatch_error(id, ErrorClass::Deterministic);
            g.record_result(id, "Error: Tool 'x' not found", true);
            events.append(&mut g.evaluate_after_batch("bot-a", false).events);
        }
        events.append(&mut g.finish_turn("bot-a", ending));
    }
    emit_shadow_events_at(dir.path(), &events);
    let report = effectiveness_at(dir.path());
    assert_eq!(report.turns_with_decisions, 2);
    assert_eq!(report.stops, 2);
    assert_eq!(report.stops_reconciled, 2);
    assert_eq!(
        report.possible_false_blocks, 1,
        "the STOP on the turn that completed counts as a possible false block"
    );
    assert_eq!(
        report.saved_steps_estimate, 1,
        "one dispatch ran after the STOP on the loop turn"
    );
    assert_eq!(report.false_block_step_cost, 1);
}

#[test]
fn shadow_writer_appends_parseable_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let mut g = guard(6);
    let args = json!({"path": "x"});
    dead_dispatch(&mut g, "c1", "ghost", args.clone());
    let events = dead_dispatch(&mut g, "c2", "ghost", args);
    assert!(!events.is_empty());
    emit_shadow_events_at(dir.path(), &events);
    let text = std::fs::read_to_string(shadow_path_at(dir.path())).unwrap();
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), events.len());
    assert_eq!(lines[0]["kind"], "note");
    assert_eq!(lines[0]["signal"], "dead_call");
    assert_eq!(lines[0]["bot_id"], "bot-a");
    // The log carries fingerprints and names only — never args.
    assert!(!text.contains("\"path\""), "shadow log leaked args: {text}");
}

// ---------------------------------------------------------------------------
// In-flight dedupe (parallel-chat §2.6)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn inflight_read_shares_the_leaders_result_across_turns() {
    let reg = std::sync::Arc::new(InflightRegistry::new());
    let shield = SecretShield::empty();
    let args = json!({ "path": "notes.txt" });
    let leader = match reg.begin("bot-a", "turn-1", "file_read", &args, &shield) {
        InflightBegin::Leader(l) => l,
        _ => panic!("first dispatch must lead"),
    };
    let slot = match reg.begin("bot-a", "turn-2", "file_read", &args, &shield) {
        InflightBegin::Wait(s) => s,
        _ => panic!("identical read from a sibling turn must wait"),
    };
    // A different bot is a different key: it leads its own call.
    // The leader handle must stay bound: dropping it releases the
    // registry entry (the vanished-leader rule), which is exactly
    // what the final count assertion measures around.
    let _bot_b_leader = match reg.begin("bot-b", "turn-9", "file_read", &args, &shield) {
        InflightBegin::Leader(l) => l,
        _ => panic!("a different bot must lead its own call"),
    };
    leader.complete(("shared output".to_string(), false));
    assert_eq!(
        slot.wait().await,
        Some(("shared output".to_string(), false)),
        "the waiter receives the leader's exact result"
    );
    assert_eq!(reg.in_flight_count(), 1, "only bot-b's call remains");
}

#[tokio::test]
async fn inflight_write_is_not_run_twice_across_turns() {
    let reg = std::sync::Arc::new(InflightRegistry::new());
    let shield = SecretShield::empty();
    let args = json!({ "path": "notes.txt", "content": "x" });
    let leader = match reg.begin("bot-a", "turn-1", "file_write", &args, &shield) {
        InflightBegin::Leader(l) => l,
        _ => panic!("first dispatch must lead"),
    };
    assert!(
        matches!(
            reg.begin("bot-a", "turn-2", "file_write", &args, &shield),
            InflightBegin::DuplicateWrite
        ),
        "identical write from a sibling turn must be refused"
    );
    // The SAME turn's own duplicate is not the registry's business
    // (the guard ladder judges it): it proceeds unregistered.
    assert!(matches!(
        reg.begin("bot-a", "turn-1", "file_write", &args, &shield),
        InflightBegin::OwnCall
    ));
    // A leader that vanishes releases the key: the next dispatch
    // leads instead of waiting forever.
    drop(leader);
    assert_eq!(reg.in_flight_count(), 0);
    assert!(matches!(
        reg.begin("bot-a", "turn-2", "file_write", &args, &shield),
        InflightBegin::Leader(_)
    ));
}

#[test]
fn inflight_write_classification_covers_writers_and_sends() {
    for w in ["file_write", "file_edit", "file_delete", "shell_run", "browser_click", "telegram_send_message", "email_send"] {
        assert!(tool_is_write(w), "{w} is a write");
    }
    for r in ["file_read", "web_search", "browser_snapshot", "file_info"] {
        assert!(!tool_is_write(r), "{r} is a read");
    }
}
