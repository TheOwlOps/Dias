//! Tests for the shared admission evaluator + audit log (IDEA 2).

use super::*;

fn entries(pairs: &[(&str, &str)]) -> Vec<AllowedSender> {
    pairs
        .iter()
        .map(|(c, s)| AllowedSender {
            channel: c.to_string(),
            sender_id: s.to_string(),
        })
        .collect()
}

fn input<'a>(
    source: AdmissionSource,
    kind: SenderKind,
    mode: AcceptMode,
    bot_list: &'a [AllowedSender],
    chan_list: &'a [AllowedSender],
) -> AdmissionInput<'a> {
    AdmissionInput {
        source,
        channel: "telegram",
        sender: Some("@amy"),
        sender_kind: kind,
        accept_mode: mode,
        bot_allowlist: bot_list,
        channel_allowlist: chan_list,
        exact_sender_filter: None,
        allow_bot_messages: false,
    }
}

const EMPTY: &[AllowedSender] = &[];

#[test]
fn default_config_admits_everything_as_today() {
    for source in [
        AdmissionSource::RoutineChannel,
        AdmissionSource::RoutineWebhook,
        AdmissionSource::ChannelMessage,
    ] {
        let v = evaluate(&input(source, SenderKind::Human, AcceptMode::Auto, EMPTY, EMPTY));
        assert_eq!(v.decision, Decision::Admit, "{source:?}");
        assert_eq!(v.reason, "admitted");
    }
}

#[test]
fn off_mode_ignores_with_mode_off_reason() {
    let v = evaluate(&input(
        AdmissionSource::RoutineChannel,
        SenderKind::Human,
        AcceptMode::Off,
        EMPTY,
        EMPTY,
    ));
    assert_eq!((v.decision, v.reason), (Decision::Ignore, "mode_off"));
    // Off wins even over a bot opt-in.
    let mut i = input(
        AdmissionSource::RoutineChannel,
        SenderKind::Bot,
        AcceptMode::Off,
        EMPTY,
        EMPTY,
    );
    i.allow_bot_messages = true;
    let v = evaluate(&i);
    assert_eq!((v.decision, v.reason), (Decision::Ignore, "mode_off"));
}

#[test]
fn observe_mode_records_instead_of_admitting() {
    let v = evaluate(&input(
        AdmissionSource::RoutineWebhook,
        SenderKind::System,
        AcceptMode::Observe,
        EMPTY,
        EMPTY,
    ));
    assert_eq!((v.decision, v.reason), (Decision::Observe, "mode_observe"));
}

#[test]
fn allowlist_enforced_only_for_its_channel_and_intersects() {
    let bot_list = entries(&[("telegram", "@amy")]);
    // On the list → pass.
    let v = evaluate(&input(
        AdmissionSource::RoutineChannel,
        SenderKind::Human,
        AcceptMode::Auto,
        &bot_list,
        EMPTY,
    ));
    assert_eq!((v.decision, v.reason), (Decision::Admit, "allowlist_pass"));
    // Not on the list → ignored.
    let mut i = input(
        AdmissionSource::RoutineChannel,
        SenderKind::Human,
        AcceptMode::Auto,
        &bot_list,
        EMPTY,
    );
    i.sender = Some("@mallory");
    let v = evaluate(&i);
    assert_eq!((v.decision, v.reason), (Decision::Ignore, "not_on_allowlist"));
    // A telegram-only list does not gate discord.
    let mut i = input(
        AdmissionSource::ChannelMessage,
        SenderKind::Human,
        AcceptMode::Auto,
        &bot_list,
        EMPTY,
    );
    i.channel = "discord";
    i.sender = Some("anyone");
    assert_eq!(evaluate(&i).decision, Decision::Admit);
    // Intersection: on the bot list but not the channel list → out.
    let chan_list = entries(&[("telegram", "@bob")]);
    let v = evaluate(&input(
        AdmissionSource::ChannelMessage,
        SenderKind::Human,
        AcceptMode::Auto,
        &bot_list,
        &chan_list,
    ));
    assert_eq!((v.decision, v.reason), (Decision::Ignore, "not_on_allowlist"));
    // Sender absent entirely fails an enforced list.
    let mut i = input(
        AdmissionSource::ChannelMessage,
        SenderKind::Unknown,
        AcceptMode::Auto,
        &bot_list,
        EMPTY,
    );
    i.sender = None;
    assert_eq!(evaluate(&i).decision, Decision::Ignore);
}

#[test]
fn bot_sender_never_admitted_via_allowlist() {
    // The bot sender IS on both lists, mode is auto — still ignored.
    let list = entries(&[("telegram", "@amy")]);
    let v = evaluate(&input(
        AdmissionSource::RoutineChannel,
        SenderKind::Bot,
        AcceptMode::Auto,
        &list,
        &list,
    ));
    assert_eq!((v.decision, v.reason), (Decision::Ignore, "bot_sender"));
    // With the owner's explicit opt-in, the mode composes instead.
    let mut i = input(
        AdmissionSource::RoutineChannel,
        SenderKind::Bot,
        AcceptMode::Auto,
        &list,
        &list,
    );
    i.allow_bot_messages = true;
    let v = evaluate(&i);
    assert_eq!((v.decision, v.reason), (Decision::Admit, "bot_message_opt_in"));
    let mut i = input(
        AdmissionSource::RoutineChannel,
        SenderKind::Bot,
        AcceptMode::Observe,
        EMPTY,
        EMPTY,
    );
    i.allow_bot_messages = true;
    let v = evaluate(&i);
    assert_eq!((v.decision, v.reason), (Decision::Observe, "bot_opt_in_observe"));
}

#[test]
fn webhook_ignores_allowlists_and_sender_filter() {
    // A system (webhook) sender can never be on a human allowlist;
    // lists must not gate webhooks — the mode is the control.
    let list = entries(&[("telegram", "@amy")]);
    let mut i = input(
        AdmissionSource::RoutineWebhook,
        SenderKind::System,
        AcceptMode::Auto,
        &list,
        &list,
    );
    i.sender = Some("webhook:tok123");
    i.exact_sender_filter = Some("@amy");
    assert_eq!(evaluate(&i).decision, Decision::Admit);
}

#[test]
fn exact_sender_filter_composes() {
    let mut i = input(
        AdmissionSource::RoutineChannel,
        SenderKind::Human,
        AcceptMode::Auto,
        EMPTY,
        EMPTY,
    );
    i.exact_sender_filter = Some("@bob");
    let v = evaluate(&i);
    assert_eq!(
        (v.decision, v.reason),
        (Decision::Ignore, "sender_filter_mismatch")
    );
    i.exact_sender_filter = Some("@amy");
    assert_eq!(evaluate(&i).decision, Decision::Admit);
}

#[test]
fn audit_round_trip_and_recent_filter() {
    let dir = std::env::temp_dir().join(format!("boom-admission-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mk = |bot: &str, decision: &str, n: i64| AdmissionRecord {
        ts: 1_700_000_000 + n,
        source: "routine_channel".to_string(),
        bot_id: bot.to_string(),
        channel: "telegram".to_string(),
        chat_id: Some("42".to_string()),
        sender: Some("@amy".to_string()),
        sender_kind: "human".to_string(),
        decision: decision.to_string(),
        reason: "admitted".to_string(),
        job_id: Some("cron_x".to_string()),
        ticket_id: "tkt_abc".to_string(),
    };
    record_decision_at(&dir, &mk("bot_a", "admitted", 1));
    record_decision_at(&dir, &mk("bot_b", "ignored", 2));
    record_decision_at(&dir, &mk("bot_a", "observed", 3));
    let all = recent_decisions_at(&dir, None, 50);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].decision, "observed"); // newest first
    let a = recent_decisions_at(&dir, Some("bot_a"), 50);
    assert_eq!(a.len(), 2);
    assert!(a.iter().all(|r| r.bot_id == "bot_a"));
    let one = recent_decisions_at(&dir, None, 1);
    assert_eq!(one.len(), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(audit_path_at(&dir))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn parse_allowed_senders_validates_and_dedupes() {
    let v = serde_json::json!([
        {"channel": " telegram ", "sender_id": " @amy "},
        {"channel": "telegram", "sender_id": "@amy"},
        {"channel": "discord", "sender_id": "123"},
    ]);
    let out = parse_allowed_senders(&v).unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(out[0].sender_id, "@amy");
    assert!(parse_allowed_senders(&serde_json::json!([{"channel": "telegram"}])).is_err());
    assert!(parse_allowed_senders(&serde_json::json!("nope")).is_err());
}

#[test]
fn email_source_follows_the_channel_rules() {
    // Human sender + Auto → admitted, like channel triggers.
    let mut i = input(
        AdmissionSource::RoutineEmail,
        SenderKind::Human,
        AcceptMode::Auto,
        EMPTY,
        EMPTY,
    );
    i.channel = "email";
    assert_eq!(evaluate(&i).decision, Decision::Admit);
    // Observe mode records instead of firing.
    let mut i = input(
        AdmissionSource::RoutineEmail,
        SenderKind::Human,
        AcceptMode::Observe,
        EMPTY,
        EMPTY,
    );
    i.channel = "email";
    assert_eq!(
        (evaluate(&i).decision, evaluate(&i).reason),
        (Decision::Observe, "mode_observe")
    );
    // Self-sent (bot-kind) mail is dropped WITHOUT the opt-in…
    let mut i = input(
        AdmissionSource::RoutineEmail,
        SenderKind::Bot,
        AcceptMode::Auto,
        EMPTY,
        EMPTY,
    );
    i.channel = "email";
    assert_eq!(
        (evaluate(&i).decision, evaluate(&i).reason),
        (Decision::Ignore, "bot_sender")
    );
    // …and admitted WITH the per-routine opt-in, same as channel.
    i.allow_bot_messages = true;
    assert_eq!(
        (evaluate(&i).decision, evaluate(&i).reason),
        (Decision::Admit, "bot_message_opt_in")
    );
    // An email-channel allowlist gates senders like any channel.
    let list = entries(&[("email", "boss@example.com")]);
    let mut i = input(
        AdmissionSource::RoutineEmail,
        SenderKind::Human,
        AcceptMode::Auto,
        &list,
        EMPTY,
    );
    i.channel = "email";
    i.sender = Some("boss@example.com");
    assert_eq!(evaluate(&i).decision, Decision::Admit);
    i.sender = Some("mallory@example.com");
    assert_eq!(
        (evaluate(&i).decision, evaluate(&i).reason),
        (Decision::Ignore, "not_on_allowlist")
    );
}

#[test]
fn rate_drop_record_names_the_drop_in_the_same_audit_shape() {
    // A fire admitted by the evaluator but dropped by the rate
    // guard gets a second audit record: same identity fields as
    // the admission record, decision/reason naming the drop — so
    // the audit never claims "admitted" for an event that did not
    // run.
    let rec = rate_drop_record(
        AdmissionSource::RoutineEmail,
        "bot_r",
        "email",
        None,
        Some("boss@example.com"),
        SenderKind::Human,
        Some("job_r"),
        "ticket_r".to_string(),
    );
    assert_eq!(rec.decision, "rate_dropped");
    assert_eq!(rec.reason, "rate_limit");
    assert_eq!(rec.source, "routine_email");
    assert_eq!(rec.bot_id, "bot_r");
    assert_eq!(rec.job_id.as_deref(), Some("job_r"));
    assert_eq!(rec.ticket_id, "ticket_r");
    // It round-trips through the audit file + read model.
    let dir = tempfile::tempdir().unwrap();
    record_decision_at(dir.path(), &rec);
    let back = recent_decisions_at(dir.path(), Some("bot_r"), 10);
    assert_eq!(back.len(), 1);
    assert_eq!(back[0].decision, "rate_dropped");
}

#[test]
fn web_change_source_admits_unknown_sender_like_a_human() {
    // The watch poll passes SenderKind::Unknown (a page has no
    // sender kind); Auto must admit it exactly like the schedule
    // source admits its owner.
    let mut i = input(
        AdmissionSource::RoutineWebChange,
        SenderKind::Unknown,
        AcceptMode::Auto,
        EMPTY,
        EMPTY,
    );
    i.channel = "web_change";
    i.sender = Some("example.com");
    assert_eq!(evaluate(&i).decision, Decision::Admit);
    // Observe mode records instead of firing.
    i.accept_mode = AcceptMode::Observe;
    assert_eq!(
        (evaluate(&i).decision, evaluate(&i).reason),
        (Decision::Observe, "mode_observe")
    );
    // Off never fires.
    i.accept_mode = AcceptMode::Off;
    assert_eq!(evaluate(&i).decision, Decision::Ignore);
}
