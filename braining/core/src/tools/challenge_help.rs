//! Challenge → owner-help wait: when a bot's real browser hits
//! a human check during
//! `web_fetch` / `web_scrape`, the tool layer itself raises the
//! bot's help flag — the same `help_set` the `browser_request_help`
//! tool uses — parks the calling operation, and waits for the owner
//! to clear the check in the live browser view and hand control
//! back. On release the caller retries the fetch once on the
//! now-accepted session. There is deliberately NO solver, bypass or
//! evasion here: the human clears the check in their own browser
//! session; this module only wires detection → flag → wait → resume.
//!
//! The wait's terminal signals live in the browser sidecar's pool
//! status (see `tools/browser-sidecar/server.mjs`): a release that
//! carries a `help_outcome` records `last_help_resolution`
//! (`done` | `skipped`); ANY release clears the pending help
//! request. So the waiter watches, per bot: a fresh resolution
//! (recorded at/after the moment we raised the flag) or the help
//! request disappearing. The ground truth after a release is the
//! page itself — the caller re-fetches and re-detects — so an
//! unmarked release counts as `Released` and the retry decides.
//!
//! The wait is registered per bot (refcounted, mirroring
//! `groups::dm`'s DM-wait registry) so the wiring layer's watchdog
//! park oracle can freeze the waiting turn's clocks: an owner
//! solving a CAPTCHA is an owner wait, not a stall.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use super::browser;

/// How long a challenged fetch waits for the owner to clear the
/// check before it ends honestly. Matches the broker's owner-wait
/// doctrine (`server::approvals::BROKER_TIMEOUT_SECS` = 900s for a
/// parked payment approval): owner waits get 15 minutes, never
/// forever.
pub const CHALLENGE_HELP_WAIT_SECS: u64 = 900;

/// Status poll cadence while parked. The sidecar status call is
/// local and cheap; 2s keeps the resume snappy without spinning.
pub const CHALLENGE_HELP_POLL_MS: u64 = 2_000;

/// Every help request THIS flow raises starts its reason with
/// this prefix (web_fetch / web_scrape build their reasons from
/// it). The autonomous layer (Goal Runner facts, run verdicts)
/// matches on it to tell a challenge block apart from help the
/// model requested for something else (a 2FA prompt, a login
/// wall) — those are the owner's business in the live view, but
/// they do not pause the continuation engine.
pub const CHALLENGE_HELP_REASON_PREFIX: &str = "A human check (CAPTCHA / challenge) on ";

// ---------------------------------------------------------------------------
// Per-bot wait registry (the watchdog park oracle's challenge source)
// ---------------------------------------------------------------------------

static CHALLENGE_WAITS: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

fn challenge_waits() -> &'static Mutex<HashMap<String, usize>> {
    CHALLENGE_WAITS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// RAII registration of one in-flight challenge-help wait. Dropping
/// the guard — the wait resolving, timing out, erroring, or the
/// waiting future being dropped by a caller timeout or a turn
/// cancel — always unregisters, so a dead wait can never freeze a
/// watchdog forever.
pub struct ChallengeWaitGuard {
    bot_id: String,
}

impl Drop for ChallengeWaitGuard {
    fn drop(&mut self) {
        if let Ok(mut waits) = challenge_waits().lock() {
            match waits.get_mut(&self.bot_id) {
                Some(n) if *n > 1 => *n -= 1,
                _ => {
                    waits.remove(&self.bot_id);
                }
            }
        }
    }
}

/// Mark `bot_id` as parked on a challenge-help wait until the
/// returned guard drops.
pub fn register_challenge_wait(bot_id: &str) -> ChallengeWaitGuard {
    if let Ok(mut waits) = challenge_waits().lock() {
        *waits.entry(bot_id.to_string()).or_insert(0) += 1;
    }
    ChallengeWaitGuard {
        bot_id: bot_id.to_string(),
    }
}

/// Is this bot currently parked on at least one challenge-help
/// wait? The wiring park oracle's challenge source.
pub fn is_waiting_on_challenge_help(bot_id: &str) -> bool {
    challenge_waits()
        .lock()
        .map(|waits| waits.contains_key(bot_id))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Wait outcome + the pure signal over the sidecar's pool status
// ---------------------------------------------------------------------------

/// How a challenge-help wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelpWaitOutcome {
    /// The owner handed control back (with a `done` outcome, or an
    /// unmarked release / closed view that cleared the request).
    /// The caller retries the fetch once on the accepted session.
    Released,
    /// The owner explicitly handed back with outcome `skipped` —
    /// they chose not to clear the check. The caller does NOT
    /// retry; the challenge result stands.
    Skipped,
    /// The wait budget elapsed (or the help flag could not be
    /// raised at all) with no release. The caller returns the
    /// challenge result annotated as un-resolved — never a
    /// fabricated success.
    NotReleased,
}

impl HelpWaitOutcome {
    /// The `help_wait` field value stamped on the fetch result.
    pub fn as_str(&self) -> &'static str {
        match self {
            HelpWaitOutcome::Released => "released",
            HelpWaitOutcome::Skipped => "skipped",
            HelpWaitOutcome::NotReleased => "no_release",
        }
    }
}

/// What the sidecar's pool status says about one bot's help
/// request, relative to the moment we raised it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelpSignal {
    /// A release carrying an outcome was recorded at/after
    /// `since_ms` (`"done"` | `"skipped"`).
    Resolved(String),
    /// Our help request is still standing.
    Pending,
    /// No standing request and no fresh resolution: a release
    /// without an outcome (or a closed live view) cleared it.
    Cleared,
}

/// Pure read of the waiter's terminal signal from one `status`
/// payload. Resolutions recorded BEFORE `since_ms` belong to an
/// earlier help episode and are ignored — a stale `done` must
/// never release a later wait. Other bots' entries never count.
pub fn help_signal(status: &Value, bot_id: &str, since_ms: u64) -> HelpSignal {
    if let Some(resolutions) = status
        .get("last_help_resolutions")
        .and_then(Value::as_array)
    {
        for r in resolutions {
            if r.get("bot_id").and_then(Value::as_str) == Some(bot_id) {
                let at_ms = r.get("at_ms").and_then(Value::as_u64).unwrap_or(0);
                if at_ms >= since_ms {
                    let outcome = r
                        .get("outcome")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    return HelpSignal::Resolved(outcome);
                }
            }
        }
    }
    if let Some(requests) = status.get("help_requests").and_then(Value::as_array) {
        if requests
            .iter()
            .any(|h| h.get("bot_id").and_then(Value::as_str) == Some(bot_id))
        {
            return HelpSignal::Pending;
        }
    }
    HelpSignal::Cleared
}

/// Pure: does this bot have a STANDING (still-unreleased) help
/// request raised by the challenge flow in this status payload?
/// After a wait expires unreleased the flag stays up — the owner
/// can still clear the check later — so this stays true until a
/// release clears it. The Goal Runner treats it as a hard stop
/// (never burn continuation ticks against the wall), and the run
/// executors read it at finish time to name the blocker.
pub fn standing_challenge_help_in(status: &Value, bot_id: &str) -> bool {
    let Some(requests) = status.get("help_requests").and_then(Value::as_array) else {
        return false;
    };
    requests.iter().any(|h| {
        h.get("bot_id").and_then(Value::as_str) == Some(bot_id)
            && h.get("reason")
                .and_then(Value::as_str)
                .is_some_and(|r| r.starts_with(CHALLENGE_HELP_REASON_PREFIX))
    })
}

/// The sidecar's pool status, or `None` when no sidecar is
/// running. NEVER spawns one: a bot that has never browsed cannot
/// be blocked on a challenge, and pollers (the Goal Runner tick)
/// must not conjure a browser to find that out.
pub async fn challenge_status() -> Option<Value> {
    if !browser::manager().is_running().await {
        return None;
    }
    browser::manager().call("status", json!({})).await.ok()
}

/// Async convenience over [`standing_challenge_help_in`] for
/// one-off readers (run executors at finish time).
pub async fn standing_challenge_help(bot_id: &str) -> bool {
    match challenge_status().await {
        Some(status) => standing_challenge_help_in(&status, bot_id),
        None => false,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d: Duration| d.as_millis() as u64)
        .unwrap_or(0)
}

/// The poll loop, with the status source injected so the state
/// machine is unit-testable without a sidecar. `fetch_status`
/// yields `None` on a transient RPC failure — tolerated (the
/// manager respawns a dead sidecar on the next call); only the
/// deadline ends a wait whose status never answers.
async fn wait_for_help_with<F, Fut>(
    mut fetch_status: F,
    bot_id: &str,
    since_ms: u64,
    wait: Duration,
    poll: Duration,
) -> HelpWaitOutcome
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<Value>>,
{
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        if let Some(status) = fetch_status().await {
            match help_signal(&status, bot_id, since_ms) {
                HelpSignal::Resolved(outcome) if outcome == "skipped" => {
                    return HelpWaitOutcome::Skipped;
                }
                HelpSignal::Resolved(_) | HelpSignal::Cleared => {
                    return HelpWaitOutcome::Released;
                }
                HelpSignal::Pending => {}
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return HelpWaitOutcome::NotReleased;
        }
        tokio::time::sleep(poll).await;
    }
}

/// Raise this bot's help flag (the same `help_set` the
/// `browser_request_help` tool performs) and park until the owner
/// releases control or the 900s budget ends. Deterministic tool-
/// layer wiring: callers invoke this the moment a challenge is
/// detected, instead of hoping the model remembers to ask for
/// help. The wait is registered for the whole duration so the
/// turn watchdog's park oracle freezes this bot's clocks.
pub async fn raise_help_and_wait(bot_id: &str, reason: &str) -> HelpWaitOutcome {
    raise_help_and_wait_with(
        bot_id,
        reason,
        Duration::from_secs(CHALLENGE_HELP_WAIT_SECS),
        Duration::from_millis(CHALLENGE_HELP_POLL_MS),
    )
    .await
}

async fn raise_help_and_wait_with(
    bot_id: &str,
    reason: &str,
    wait: Duration,
    poll: Duration,
) -> HelpWaitOutcome {
    // Captured BEFORE the flag goes up: a release that lands
    // during the help_set round-trip still post-dates this stamp,
    // and a resolution from an earlier episode never does.
    let since_ms = now_ms();
    let _guard = register_challenge_wait(bot_id);
    if browser::manager()
        .set_help(bot_id, Some(reason))
        .await
        .is_err()
    {
        // The flag never reached the sidecar, so no owner can be
        // coming to this request. End now instead of parking a
        // wait nobody can resolve.
        return HelpWaitOutcome::NotReleased;
    }
    // Pending-question lifecycle: the help flag is this bot's one
    // standing owner question (the sidecar already keeps exactly
    // one per bot — a re-raise replaces the reason in place). The
    // durable record mirrors it so the question survives ticks and
    // restarts as data; raising the same reason again reuses the
    // record, a different reason replaces it.
    let (pq_record, _pq_outcome) = crate::server::park_questions::raise(
        crate::server::park_questions::KIND_CHALLENGE,
        bot_id,
        "",
        "challenge_help",
        reason,
        CHALLENGE_HELP_WAIT_SECS as i64,
    );
    let outcome = wait_for_help_with(
        || async {
            browser::manager()
                .call("status", json!({}))
                .await
                .ok()
        },
        bot_id,
        since_ms,
        wait,
        poll,
    )
    .await;
    // Resolution (released / skipped) and timeout alike end the
    // wait, so they clear the question. The sidecar flag itself
    // may stay standing after a timeout — that is the Goal
    // Runner's blocker fact, a separate mechanism — but the
    // pending QUESTION's life is the wait's life.
    crate::server::park_questions::clear_by_id(&pq_record.id);
    outcome
}

// ---------------------------------------------------------------------------
// Result annotation (shared by web_fetch and web_scrape)
// ---------------------------------------------------------------------------

/// Stamp the outcome of a challenge-help wait onto the fetch
/// result the caller returns. `first` is the original challenge
/// result; `retry` is the post-release re-fetch (only attempted on
/// `Released`). The cacheable flag follows the FINAL result: a
/// retry's real content is cacheable exactly as that retry computed
/// — a challenge outcome is never cacheable on any path.
pub fn annotate_challenge_outcome(
    mut first: Value,
    outcome: HelpWaitOutcome,
    retry: Option<(Value, bool)>,
    retry_error: Option<&str>,
) -> (Value, bool) {
    match outcome {
        HelpWaitOutcome::Released => match retry {
            Some((mut out, cacheable)) => {
                let still_challenged =
                    out.get("challenge").and_then(Value::as_bool) == Some(true);
                out["help_requested"] = json!(true);
                out["help_wait"] = json!(if still_challenged {
                    "released_still_challenged"
                } else {
                    "released"
                });
                if still_challenged {
                    append_note(
                        &mut out,
                        "The user cleared the check and released control, but this \
                         re-read still faces a human check on the page.",
                    );
                }
                (out, cacheable)
            }
            None => {
                first["help_requested"] = json!(true);
                first["help_wait"] = json!("released_still_challenged");
                let detail = retry_error
                    .map(|e| format!(" ({e})"))
                    .unwrap_or_default();
                append_note(
                    &mut first,
                    &format!(
                        "The user cleared the check and released control, but \
                         re-reading the page afterwards failed{detail}."
                    ),
                );
                (first, false)
            }
        },
        HelpWaitOutcome::Skipped => {
            first["help_requested"] = json!(true);
            first["help_wait"] = json!("skipped");
            append_note(
                &mut first,
                "Help was requested and the user chose to skip clearing this \
                 check, so the page was not read.",
            );
            (first, false)
        }
        HelpWaitOutcome::NotReleased => {
            first["help_requested"] = json!(true);
            first["help_wait"] = json!("no_release");
            append_note(
                &mut first,
                &format!(
                    "Help was requested (the bot is flagged in the live browser \
                     view), but the user did not clear the check and release \
                     control within {} minutes, so the page was not read.",
                    CHALLENGE_HELP_WAIT_SECS / 60
                ),
            );
            (first, false)
        }
    }
}

fn append_note(out: &mut Value, extra: &str) {
    let existing = out
        .get("note")
        .and_then(Value::as_str)
        .map(str::to_string);
    match existing {
        Some(existing) => {
            out["note"] = json!(format!("{existing} {extra}"));
        }
        None => {
            out["note"] = json!(extra);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Arc;

    fn status(help: &[(&str, &str)], resolutions: &[(&str, &str, u64)]) -> Value {
        json!({
            "help_requests": help
                .iter()
                .map(|(bot_id, reason)| json!({ "bot_id": bot_id, "reason": reason, "since_ms": 1 }))
                .collect::<Vec<_>>(),
            "last_help_resolutions": resolutions
                .iter()
                .map(|(bot_id, outcome, at_ms)| json!({
                    "bot_id": bot_id, "outcome": outcome, "reason": "r", "at_ms": at_ms
                }))
                .collect::<Vec<_>>(),
        })
    }

    #[test]
    fn signal_pending_while_request_stands() {
        let s = status(&[("bot-a", "captcha")], &[]);
        assert_eq!(help_signal(&s, "bot-a", 100), HelpSignal::Pending);
    }

    #[test]
    fn signal_resolved_for_fresh_resolution_only() {
        let fresh = status(&[], &[("bot-a", "done", 250)]);
        assert_eq!(
            help_signal(&fresh, "bot-a", 100),
            HelpSignal::Resolved("done".to_string())
        );
        // A resolution from BEFORE this wait began is a previous
        // episode: with no standing request it reads as Cleared
        // only because our own request is gone — it must never
        // surface as this wait's Resolved outcome.
        let stale = status(&[], &[("bot-a", "skipped", 50)]);
        assert_ne!(
            help_signal(&stale, "bot-a", 100),
            HelpSignal::Resolved("skipped".to_string())
        );
    }

    #[test]
    fn signal_ignores_other_bots() {
        // Bot B has a standing request and only a STALE
        // resolution (recorded before this wait began).
        let s = status(
            &[("bot-b", "captcha")],
            &[("bot-b", "done", 50)],
        );
        // Bot B's state says nothing about bot A: A has no
        // request standing and no resolution — Cleared.
        assert_eq!(help_signal(&s, "bot-a", 100), HelpSignal::Cleared);
        // For bot B itself the stale resolution does not count;
        // its standing request governs — Pending.
        assert_eq!(help_signal(&s, "bot-b", 100), HelpSignal::Pending);
    }

    #[test]
    fn standing_help_matches_only_challenge_flow_requests() {
        let challenge_reason =
            format!("{CHALLENGE_HELP_REASON_PREFIX}example.com is blocking this bot");
        let s = status(
            &[
                ("bot-a", challenge_reason.as_str()),
                ("bot-b", "stuck at a 2FA prompt"),
            ],
            &[],
        );
        // The challenge flow's standing flag counts for its bot…
        assert!(standing_challenge_help_in(&s, "bot-a"));
        // …a model-raised help request for something else does not…
        assert!(!standing_challenge_help_in(&s, "bot-b"));
        // …and nothing leaks to a third bot.
        assert!(!standing_challenge_help_in(&s, "bot-c"));
        // No standing requests at all → false.
        assert!(!standing_challenge_help_in(&status(&[], &[]), "bot-a"));
    }

    #[test]
    fn signal_cleared_when_request_vanishes_without_outcome() {
        let s = status(&[], &[]);
        assert_eq!(help_signal(&s, "bot-a", 100), HelpSignal::Cleared);
    }

    #[test]
    fn wait_registry_tracks_register_and_drop() {
        let bot = "challenge-wait-reg-basic";
        assert!(!is_waiting_on_challenge_help(bot));
        let guard = register_challenge_wait(bot);
        assert!(is_waiting_on_challenge_help(bot));
        assert!(!is_waiting_on_challenge_help("challenge-wait-reg-other"));
        drop(guard);
        assert!(!is_waiting_on_challenge_help(bot));
    }

    #[test]
    fn wait_registry_refcounts_parallel_waits() {
        let bot = "challenge-wait-reg-refcount";
        let g1 = register_challenge_wait(bot);
        let g2 = register_challenge_wait(bot);
        drop(g1);
        assert!(is_waiting_on_challenge_help(bot));
        drop(g2);
        assert!(!is_waiting_on_challenge_help(bot));
    }

    /// A status source that replays a script, then keeps answering
    /// the last frame forever.
    fn scripted(
        frames: Vec<Option<Value>>,
    ) -> impl FnMut() -> std::future::Ready<Option<Value>> {
        let queue = Arc::new(Mutex::new(VecDeque::from(frames)));
        move || {
            let next = {
                let mut q = queue.lock().unwrap();
                if q.len() > 1 {
                    q.pop_front().unwrap()
                } else {
                    q.front().cloned().unwrap_or(None)
                }
            };
            std::future::ready(next)
        }
    }

    #[tokio::test]
    async fn wait_releases_on_done_resolution() {
        let out = wait_for_help_with(
            scripted(vec![
                Some(status(&[("bot-w", "c")], &[])),
                Some(status(&[], &[("bot-w", "done", 500)])),
            ]),
            "bot-w",
            100,
            Duration::from_secs(5),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(out, HelpWaitOutcome::Released);
    }

    #[tokio::test]
    async fn wait_reports_skipped_outcome() {
        let out = wait_for_help_with(
            scripted(vec![
                Some(status(&[("bot-w", "c")], &[])),
                Some(status(&[], &[("bot-w", "skipped", 500)])),
            ]),
            "bot-w",
            100,
            Duration::from_secs(5),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(out, HelpWaitOutcome::Skipped);
    }

    #[tokio::test]
    async fn wait_releases_on_unmarked_clear() {
        let out = wait_for_help_with(
            scripted(vec![
                Some(status(&[("bot-w", "c")], &[])),
                Some(status(&[], &[])),
            ]),
            "bot-w",
            100,
            Duration::from_secs(5),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(out, HelpWaitOutcome::Released);
    }

    #[tokio::test]
    async fn wait_times_out_and_ignores_stale_resolution() {
        // The only resolution predates our wait; the request never
        // clears. The stale "skipped" must not end the wait — it
        // runs to its (tiny, test-sized) deadline.
        let out = wait_for_help_with(
            scripted(vec![Some(status(
                &[("bot-w", "c")],
                &[("bot-w", "skipped", 50)],
            ))]),
            "bot-w",
            100,
            Duration::from_millis(40),
            Duration::from_millis(5),
        )
        .await;
        assert_eq!(out, HelpWaitOutcome::NotReleased);
    }

    #[tokio::test]
    async fn wait_tolerates_transient_status_failures() {
        let out = wait_for_help_with(
            scripted(vec![
                None,
                Some(status(&[("bot-w", "c")], &[])),
                None,
                Some(status(&[], &[("bot-w", "done", 500)])),
            ]),
            "bot-w",
            100,
            Duration::from_secs(5),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(out, HelpWaitOutcome::Released);
    }

    fn challenge_result() -> Value {
        json!({
            "url": "https://example.com/x",
            "via": "browser",
            "challenge": true,
            "note": "Original challenge note.",
        })
    }

    #[test]
    fn annotate_released_with_real_content_keeps_retry_cacheable() {
        let retry = json!({ "url": "https://example.com/x", "via": "browser", "text": "real" });
        let (out, cacheable) = annotate_challenge_outcome(
            challenge_result(),
            HelpWaitOutcome::Released,
            Some((retry, true)),
            None,
        );
        assert!(cacheable);
        assert_eq!(out["help_wait"], "released");
        assert_eq!(out["help_requested"], true);
        assert_eq!(out["text"], "real");
    }

    #[test]
    fn annotate_released_but_still_challenged_is_never_cacheable() {
        let (out, cacheable) = annotate_challenge_outcome(
            challenge_result(),
            HelpWaitOutcome::Released,
            Some((challenge_result(), false)),
            None,
        );
        assert!(!cacheable);
        assert_eq!(out["help_wait"], "released_still_challenged");
        assert_eq!(out["challenge"], true);
    }

    #[test]
    fn annotate_released_with_failed_retry_stays_honest() {
        let (out, cacheable) = annotate_challenge_outcome(
            challenge_result(),
            HelpWaitOutcome::Released,
            None,
            Some("sidecar gone"),
        );
        assert!(!cacheable);
        assert_eq!(out["help_wait"], "released_still_challenged");
        assert!(out["note"].as_str().unwrap().contains("sidecar gone"));
    }

    #[test]
    fn annotate_skipped_and_no_release_keep_challenge_result() {
        for outcome in [HelpWaitOutcome::Skipped, HelpWaitOutcome::NotReleased] {
            let (out, cacheable) =
                annotate_challenge_outcome(challenge_result(), outcome, None, None);
            assert!(!cacheable);
            assert_eq!(out["challenge"], true);
            assert_eq!(out["help_wait"], outcome.as_str());
            assert!(out["note"]
                .as_str()
                .unwrap()
                .starts_with("Original challenge note."));
        }
    }
}
