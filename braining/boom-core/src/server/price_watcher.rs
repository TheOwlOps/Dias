//! Deal Watcher background checker: on the cron scheduler's tick
//! it re-reads every due price watch's page, records the observed
//! price in the watch's history, and — when the price crosses the
//! watch's alert rule — persists an owner-visible alert; an
//! out-of-stock → in-stock transition likewise persists a
//! restock record (see `crate::tools::price_watch` for the store
//! and the rules).
//!
//! This module is deliberately thin: the data model, extraction
//! and alert rule all live in the tool module (one implementation,
//! shared with the tool's `check_now` action). What lives here is
//! only the server-side driving: the overlap guard, the bot-
//! existence check, and the log lines. There is NO purchase path:
//! a detected drop produces an alert record and a log line, and
//! nothing else ever happens.

use std::sync::atomic::{AtomicBool, Ordering};

use super::state::{boom_home_dir, now_epoch, AppState};
use crate::tools::price_watch as pw;

/// Refuses to overlap a still-running previous poll (a slow site
/// must not stack fetches) — the web-change poll's discipline.
static POLL_RUNNING: AtomicBool = AtomicBool::new(false);

/// One Deal Watcher poll, run on the cron scheduler's tick (see
/// `server::cron`). Every due watch is checked once; orphaned
/// watches (their bot was deleted without the deletion cleanup
/// reaching the store) are skipped, never fired into the void.
pub async fn poll_price_watches(state: &AppState) {
    if POLL_RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    poll_inner(state).await;
    POLL_RUNNING.store(false, Ordering::SeqCst);
}

async fn poll_inner(state: &AppState) {
    let home = boom_home_dir();
    let now = now_epoch();
    let due = pw::due_watches_at(&home, now);
    if due.is_empty() {
        return;
    }
    for watch in &due {
        if state.storage.get_bot(&watch.bot_id).is_none() {
            continue;
        }
        let result = pw::fetch_reading(&watch.url).await;
        match pw::apply_reading_result_at(&home, &watch.id, result, now_epoch()) {
            Ok(outcome) => {
                if let Some(alert) = &outcome.price_alert {
                    state.api_log(format!(
                        "price watcher: price drop for bot {} — {} now {} {} (was {:?}, target {:?}) [watch {}]",
                        alert.bot_id,
                        alert.url,
                        alert.new_price,
                        alert.currency.as_deref().unwrap_or(""),
                        alert.old_price,
                        alert.target_price,
                        alert.watch_id
                    ));
                }
                if let Some(restock) = &outcome.restock {
                    state.api_log(format!(
                        "price watcher: back in stock for bot {} — {} now {} {} [watch {}]",
                        restock.bot_id,
                        restock.url,
                        restock
                            .price
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "?".to_string()),
                        restock.currency.as_deref().unwrap_or(""),
                        restock.watch_id
                    ));
                }
            }
            Err(e) => {
                state.api_log(format!(
                    "price watcher: recording check for watch {} failed: {e}",
                    watch.id
                ));
            }
        }
    }
}
