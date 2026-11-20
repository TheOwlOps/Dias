use super::*;

fn temp_path(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "boom-goals-test-{}-{}.json",
        std::process::id(),
        tag
    ))
}

fn texts(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn set_get_roundtrip_and_per_bot_isolation() {
    let path = temp_path("roundtrip");
    let _ = std::fs::remove_file(&path);
    let goal = set_goal_at(
        &path,
        "bot_a",
        "Ship the Boom 1.0 desktop release",
        "MSI on GitHub Releases, updater verified",
        &texts(&["Freeze features", "Build MSI", "Verify updater"]),
    )
    .unwrap();
    assert_eq!(goal.status, "active");
    assert_eq!(goal.steps.len(), 3);
    assert!(goal.steps.iter().all(|s| !s.done));
    assert_eq!(goal.created_at, goal.updated_at);
    assert!(goal.created_at > 0);

    // Persisted: a fresh read from disk sees the same goal.
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert_eq!(active.id, goal.id);
    assert_eq!(active.title, goal.title);
    assert_eq!(active.detail, goal.detail);

    // Another bot has nothing.
    assert!(active_goal_at(&path, "bot_b").is_none());
    assert!(goals_at(&path, "bot_b").is_empty());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn one_active_goal_enforced_until_closed() {
    let path = temp_path("oneactive");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "First goal", "", &[]).unwrap();
    // A second goal while the first is active is refused, and the
    // refusal names the remedy (close the current goal first).
    let err = set_goal_at(&path, "bot_a", "Second goal", "", &[]).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("already has an active goal"), "got: {msg}");
    assert!(msg.contains("First goal"), "got: {msg}");
    assert!(msg.contains("goal_progress"), "got: {msg}");
    // The refused goal was NOT stored.
    assert_eq!(goals_at(&path, "bot_a").len(), 1);

    // Close it out, then a new goal is accepted and the old one is
    // kept as history.
    progress_at(&path, "bot_a", &[], &[], None, Some("done"), &[]).unwrap();
    assert!(active_goal_at(&path, "bot_a").is_none());
    let second = set_goal_at(&path, "bot_a", "Second goal", "", &[]).unwrap();
    assert_eq!(second.status, "active");
    let all = goals_at(&path, "bot_a");
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].status, "done");
    assert_eq!(all[1].id, second.id);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn set_validates_title_and_step_bounds() {
    let path = temp_path("validate");
    let _ = std::fs::remove_file(&path);
    assert!(set_goal_at(&path, "bot_a", "   ", "", &[]).is_err());
    let long_title = "x".repeat(MAX_GOAL_TITLE_CHARS + 1);
    assert!(set_goal_at(&path, "bot_a", &long_title, "", &[]).is_err());
    let many: Vec<String> = (0..=MAX_GOAL_STEPS).map(|i| format!("step {i}")).collect();
    assert!(set_goal_at(&path, "bot_a", "ok title", "", &many).is_err());
    // Nothing was persisted by the failed attempts.
    assert!(goals_at(&path, "bot_a").is_empty());
    // Detail is capped, not an error.
    let long_detail = "d".repeat(MAX_GOAL_DETAIL_CHARS + 500);
    let goal = set_goal_at(&path, "bot_a", "ok title", &long_detail, &[]).unwrap();
    assert_eq!(goal.detail.chars().count(), MAX_GOAL_DETAIL_CHARS);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn progress_marks_steps_appends_and_notes() {
    let path = temp_path("progress");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &texts(&["one", "two"])).unwrap();

    // Mark step 1 done (1-based), append a step, add a note.
    let goal = progress_at(
        &path,
        "bot_a",
        &[1],
        &texts(&["three"]),
        Some("first step verified"),
        None,
        &[],
    )
    .unwrap();
    assert_eq!(goal.steps.len(), 3);
    assert!(goal.steps[0].done);
    assert!(!goal.steps[1].done);
    assert_eq!(goal.steps[2].text, "three");
    assert_eq!(goal.notes.len(), 1);
    assert_eq!(goal.notes[0].text, "first step verified");
    assert!(goal.notes[0].at > 0);
    assert_eq!(goal.status, "active");

    // Marking the same step again is idempotent.
    let goal = progress_at(&path, "bot_a", &[1, 2], &[], None, None, &[]).unwrap();
    assert!(goal.steps[0].done && goal.steps[1].done);

    // Persisted state matches.
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert_eq!(active.steps.iter().filter(|s| s.done).count(), 2);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn progress_rejects_bad_input_without_partial_writes() {
    let path = temp_path("badprogress");
    let _ = std::fs::remove_file(&path);
    // No active goal at all.
    assert!(progress_at(&path, "bot_a", &[1], &[], None, None, &[]).is_err());

    set_goal_at(&path, "bot_a", "Goal", "", &texts(&["one", "two"])).unwrap();
    // Index 0 and out-of-range indices are refused...
    assert!(progress_at(&path, "bot_a", &[0], &[], None, None, &[]).is_err());
    assert!(progress_at(&path, "bot_a", &[3], &[], None, None, &[]).is_err());
    // ...and a mixed valid+invalid call applies NOTHING.
    assert!(progress_at(&path, "bot_a", &[1, 9], &[], Some("n"), None, &[]).is_err());
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert!(active.steps.iter().all(|s| !s.done));
    assert!(active.notes.is_empty());
    // Empty update and bogus status are refused too.
    assert!(progress_at(&path, "bot_a", &[], &[], None, None, &[]).is_err());
    assert!(progress_at(&path, "bot_a", &[], &[], None, Some("paused"), &[]).is_err());
    // Appending beyond the step cap is refused.
    let fill: Vec<String> = (0..MAX_GOAL_STEPS).map(|i| format!("s{i}")).collect();
    assert!(progress_at(&path, "bot_a", &[], &fill, None, None, &[]).is_err());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn progress_notes_are_capped_to_most_recent() {
    let path = temp_path("notescap");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &[]).unwrap();
    for i in 0..MAX_GOAL_NOTES + 3 {
        progress_at(&path, "bot_a", &[], &[], Some(&format!("note {i}")), None, &[]).unwrap();
    }
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert_eq!(active.notes.len(), MAX_GOAL_NOTES);
    // Oldest notes were dropped; the newest survived.
    assert_eq!(active.notes[0].text, "note 3");
    assert_eq!(
        active.notes.last().unwrap().text,
        format!("note {}", MAX_GOAL_NOTES + 2)
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn prompt_block_present_only_with_active_goal() {
    let path = temp_path("block");
    let _ = std::fs::remove_file(&path);
    // Absent: no goals at all.
    assert!(goal_prompt_block_at(&path, "bot_a").is_none());

    set_goal_at(
        &path,
        "bot_a",
        "Learn the user's codebase",
        "Map every module before refactoring",
        &texts(&["Read crates", "Read desktop app"]),
    )
    .unwrap();
    progress_at(&path, "bot_a", &[1], &[], Some("crates mapped"), None, &[]).unwrap();
    progress_at(&path, "bot_a", &[], &[], Some("started desktop"), None, &[]).unwrap();

    let block = goal_prompt_block_at(&path, "bot_a").unwrap();
    assert!(block.contains("## Mục tiêu đang theo đuổi"));
    assert!(block.contains("Learn the user's codebase"));
    assert!(block.contains("Map every module before refactoring"));
    // Step checklist: done step marked [x], open step [ ], 1-based.
    assert!(block.contains("1. [x] Read crates"));
    assert!(block.contains("2. [ ] Read desktop app"));
    assert!(block.contains("(1/2 xong)"));
    // Only the LATEST note rides the block.
    assert!(block.contains("Ghi chú gần nhất"));
    assert!(block.contains("started desktop"));
    assert!(!block.contains("crates mapped"));

    // Closed goal → block disappears again.
    progress_at(&path, "bot_a", &[], &[], None, Some("dropped"), &[]).unwrap();
    assert!(goal_prompt_block_at(&path, "bot_a").is_none());
    let _ = std::fs::remove_file(&path);
}

/// Stub executor for scoping a BOT_FACTORY_CONTEXT in tests — the
/// goal tools only ever read the context's requester id.
struct StubExecutor;

#[async_trait::async_trait]
impl crate::groups::bot_factory::BotFactoryExecutor for StubExecutor {
    async fn create_bot(
        &self,
        _ctx: &crate::groups::bot_factory::BotFactoryContext,
        _req: &crate::groups::bot_factory::CreateBotRequest,
    ) -> Result<crate::groups::bot_factory::CreatedBot, String> {
        Err("stub executor never creates bots".to_string())
    }
}

#[tokio::test]
async fn tools_refuse_outside_a_bot_turn_and_roundtrip_inside_one() {
    // Outside a bot turn there is no identity — honest refusal.
    let err = GoalGet.execute(serde_json::json!({})).await.unwrap_err();
    assert!(err.to_string().contains("only work inside a bot conversation"));

    let bot_id = format!("goal-tool-test-{}", std::process::id());
    let ctx = crate::groups::bot_factory::BotFactoryContext {
        executor: std::sync::Arc::new(StubExecutor),
        group_id: None,
        requester_bot_id: bot_id.clone(),
        requester_bot_name: "GoalTester".to_string(),
    };
    crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .scope(ctx, async {
            let out = GoalSet
                .execute(serde_json::json!({
                    "title": "Tool-level goal",
                    "steps": ["alpha", "beta"],
                }))
                .await
                .unwrap();
            assert_eq!(out["saved"], true);
            assert_eq!(out["goal"]["status"], "active");
            assert_eq!(out["goal"]["steps_total"], 2);

            // One-active enforcement surfaces through the tool too.
            let err = GoalSet
                .execute(serde_json::json!({"title": "Another"}))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("already has an active goal"));

            let out = GoalProgress
                .execute(serde_json::json!({
                    "done_steps": [2],
                    "note": "beta verified",
                }))
                .await
                .unwrap();
            assert_eq!(out["goal"]["steps_done"], 1);
            assert_eq!(out["goal"]["steps"][1]["done"], true);

            let out = GoalGet.execute(serde_json::json!({})).await.unwrap();
            assert_eq!(out["active"]["title"], "Tool-level goal");
            assert_eq!(out["history_count"], 0);
            // The runner journal rides along: this test home has
            // no goal_runner.json, so the engine reads as its
            // defaults — off, no runs, no pause.
            assert_eq!(out["goal_runner"]["enabled"], false);
            assert!(out["goal_runner"]["last_run"].is_null());
            assert!(out["goal_runner"]["pause"].is_null());
            // The budget view rides along in both places, from
            // the one computation: this bot has no config and no
            // spend, so it reads as the defaults, untouched.
            assert_eq!(out["budget"]["enabled"], false);
            assert_eq!(out["budget"]["turn_budget"], 24);
            assert_eq!(out["budget"]["token_budget"], 500_000);
            assert_eq!(out["budget"]["turns_used"], 0);
            assert_eq!(out["budget"]["tokens_used"], 0);
            assert_eq!(out["budget"]["turns_remaining"], 24);
            assert_eq!(out["budget"]["long_run_tokens_today"], 0);
            assert_eq!(out["goal_runner"]["budget"], out["budget"]);

            let out = GoalProgress
                .execute(serde_json::json!({"status": "done"}))
                .await
                .unwrap();
            assert_eq!(out["goal"]["status"], "done");

            let out = GoalGet.execute(serde_json::json!({})).await.unwrap();
            assert!(out["active"].is_null());
            assert_eq!(out["history_count"], 1);
            assert_eq!(out["history"][0]["title"], "Tool-level goal");
        })
        .await;
}

// ---------------------------------------------------------------------------
// P4: evidence-bound goal steps
// ---------------------------------------------------------------------------

#[test]
fn evidence_attaches_to_done_steps_and_missing_list_reports() {
    let path = temp_path("evidence");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &texts(&["one", "two"])).unwrap();

    // Mark both done, back only step 1: step 2 reports missing.
    let goal = progress_at(
        &path,
        "bot_a",
        &[1, 2],
        &[],
        None,
        None,
        &[(1, "docs/report.md".to_string())],
    )
    .unwrap();
    assert_eq!(goal.steps[0].evidence.as_deref(), Some("docs/report.md"));
    assert!(goal.steps[1].evidence.is_none());
    assert_eq!(steps_missing_evidence(&goal), vec![2]);

    // Persisted: a fresh read sees the pointer.
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert_eq!(active.steps[0].evidence.as_deref(), Some("docs/report.md"));

    // The prompt block carries the pointer so later turns can see
    // what backed the claim.
    let block = goal_prompt_block_at(&path, "bot_a").unwrap();
    assert!(block.contains("[evidence: docs/report.md]"), "block: {block}");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn evidence_only_update_backs_an_earlier_claim() {
    // The finalize-gate bounce recovery path: the step was marked
    // done in an earlier call; a later call carrying ONLY evidence
    // must be a valid update (not "nothing to update").
    let path = temp_path("evidenceonly");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &texts(&["one"])).unwrap();
    let goal = progress_at(&path, "bot_a", &[1], &[], None, None, &[]).unwrap();
    assert_eq!(steps_missing_evidence(&goal), vec![1]);
    let goal = progress_at(
        &path,
        "bot_a",
        &[],
        &[],
        None,
        None,
        &[(1, "https://example.com/proof".to_string())],
    )
    .unwrap();
    assert!(steps_missing_evidence(&goal).is_empty());
    assert_eq!(
        goal.steps[0].evidence.as_deref(),
        Some("https://example.com/proof")
    );
    let _ = std::fs::remove_file(&path);
}

#[test]
fn evidence_rejects_bad_index_and_blank_pointer() {
    let path = temp_path("evidencebad");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &texts(&["one"])).unwrap();
    assert!(progress_at(
        &path,
        "bot_a",
        &[],
        &[],
        None,
        None,
        &[(2, "x.rs".to_string())]
    )
    .is_err());
    assert!(progress_at(
        &path,
        "bot_a",
        &[],
        &[],
        None,
        None,
        &[(0, "x.rs".to_string())]
    )
    .is_err());
    assert!(progress_at(
        &path,
        "bot_a",
        &[],
        &[],
        None,
        None,
        &[(1, "   ".to_string())]
    )
    .is_err());
    // Nothing was applied by the refused calls.
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert!(active.steps[0].evidence.is_none());
    assert!(!active.steps[0].done);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn legacy_goals_file_without_evidence_field_loads() {
    // A goals.json written before P4 has steps with no `evidence`
    // key at all — it must load unchanged, pointers absent.
    let path = temp_path("legacy");
    let body = r#"{
        "bot_a": [{
            "id": "goal_1_1_0",
            "title": "Legacy goal",
            "detail": "",
            "status": "active",
            "steps": [{"text": "old step", "done": true}],
            "notes": [],
            "created_at": 100,
            "updated_at": 100
        }]
    }"#;
    std::fs::write(&path, body).unwrap();
    let active = active_goal_at(&path, "bot_a").unwrap();
    assert!(active.steps[0].done);
    assert!(active.steps[0].evidence.is_none());
    assert_eq!(steps_missing_evidence(&active), vec![1]);
    let _ = std::fs::remove_file(&path);
}

// ---------------------------------------------------------------------------
// P6: owner goal controls (pause / resume / drop / notes)
// ---------------------------------------------------------------------------

#[test]
fn owner_pause_resume_drop_and_notes() {
    let path = temp_path("ownerctl");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &texts(&["one", "two"])).unwrap();

    // Notes replace wholesale (owner edit).
    let goal = set_goal_notes_at(&path, "bot_a", &texts(&["first note", "second note"])).unwrap();
    assert_eq!(goal.notes.len(), 2);
    assert_eq!(goal.notes[1].text, "second note");

    // Pause: the goal leaves the active slot (prompt block and
    // the Goal Runner only see `active`), but stays live.
    let goal = set_goal_paused_at(&path, "bot_a", true).unwrap();
    assert_eq!(goal.status, "paused");
    assert!(active_goal_at(&path, "bot_a").is_none());
    assert!(goal_prompt_block_at(&path, "bot_a").is_none());
    let live = live_goal_at(&path, "bot_a").unwrap();
    assert_eq!(live.status, "paused");

    // Resume restores it exactly, notes intact.
    let goal = set_goal_paused_at(&path, "bot_a", false).unwrap();
    assert_eq!(goal.status, "active");
    assert_eq!(goal.notes.len(), 2);
    assert!(active_goal_at(&path, "bot_a").is_some());

    // Drop: terminal `dropped`, kept in history, no longer live.
    let goal = drop_goal_at(&path, "bot_a").unwrap();
    assert_eq!(goal.status, "dropped");
    assert!(live_goal_at(&path, "bot_a").is_none());
    assert_eq!(goals_at(&path, "bot_a").len(), 1);
    // Owner actions on a bot with no live goal are honest errors.
    assert!(drop_goal_at(&path, "bot_a").is_err());
    assert!(set_goal_paused_at(&path, "bot_a", true).is_err());
    assert!(set_goal_notes_at(&path, "bot_a", &texts(&["x"])).is_err());
    let _ = std::fs::remove_file(&path);
}

#[test]
fn owner_notes_are_capped_like_tool_notes() {
    let path = temp_path("ownernotes");
    let _ = std::fs::remove_file(&path);
    set_goal_at(&path, "bot_a", "Goal", "", &[]).unwrap();
    let many: Vec<String> = (0..MAX_GOAL_NOTES + 5).map(|i| format!("n{i}")).collect();
    let goal = set_goal_notes_at(&path, "bot_a", &many).unwrap();
    assert_eq!(goal.notes.len(), MAX_GOAL_NOTES);
    assert_eq!(goal.notes[0].text, "n5", "oldest dropped past the cap");
    // Blank notes are dropped, not stored.
    let goal = set_goal_notes_at(&path, "bot_a", &texts(&["  ", "real"])).unwrap();
    assert_eq!(goal.notes.len(), 1);
    assert_eq!(goal.notes[0].text, "real");
    let _ = std::fs::remove_file(&path);
}

#[test]
fn concurrent_set_goal_never_loses_bots() {
    // Store-race repro (audit V2): goals.json is ONE global file
    // keyed by bot_id, mutated by unlocked load→mutate→save. A
    // Goal Runner continuation for bot A ∥ an owner turn of bot B
    // (different keys, same file) still drops one bot's goal when
    // the saves interleave. Distinct bot ids AND distinct titles
    // per writer so no dedupe/merge path can mask the race.
    let path = temp_path("concurrent-set");
    let _ = std::fs::remove_file(&path);
    const THREADS: usize = 16;
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let path = &path;
            scope.spawn(move || {
                set_goal_at(
                    path,
                    &format!("bot_race_{t}"),
                    &format!("goal{t}alpha objective word{t}bravo marker{t}charlie"),
                    "",
                    &texts(&[&format!("step{t}delta unique{t}echo")]),
                )
                .unwrap();
            });
        }
    });
    for t in 0..THREADS {
        let goals = goals_at(&path, &format!("bot_race_{t}"));
        assert_eq!(goals.len(), 1, "bot_race_{t}'s goal must persist");
    }
    let _ = std::fs::remove_file(&path);
}
