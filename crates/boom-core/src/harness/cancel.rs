//! Per-turn cancellation — the machinery behind the desktop's Stop
//! button.
//!
//! Every turn entry point (chat route, bot-message route, group
//! dispatch) scopes its harness work in [`scope_turn`] under the same
//! key its [`crate::server::state::TurnLocks`] entry uses
//! (`bot:{id}` / `group:{id}` / `chat:{session}`). The scope installs
//! a fresh [`CancelSignal`] in the [`TURN_CANCEL`] task-local and
//! registers it in a process-wide map; `POST /api/turns/cancel` looks
//! the key up and fires the signal. The ReAct loop polls the signal
//! at every step boundary and races it against the LLM stream, so a
//! stop lands promptly — during generation immediately, during tool
//! work at the next step boundary (a running tool is never killed
//! mid-flight). Background work spawned by the turn inherits the
//! signal through `CapturedContexts`, so stopping a turn also stops
//! its subagents and DM legs.
//!
//! Nested turns (a bot turn inside a group dispatch) pass through:
//! the outermost conversation owns the signal, inner scopes neither
//! register nor shadow it.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A one-shot cancellation flag with an async wait.
pub struct CancelSignal {
    flag: AtomicBool,
    notify: tokio::sync::Notify,
}

impl CancelSignal {
    pub fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            notify: tokio::sync::Notify::new(),
        }
    }

    /// Fire the signal. Idempotent; wakes every waiter.
    pub fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }

    /// Resolves once the signal has fired (immediately when it
    /// already has). The enable-then-recheck dance avoids the lost
    /// wakeup between the flag check and the wait.
    pub async fn cancelled(&self) {
        loop {
            if self.is_cancelled() {
                return;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            // Cancel-before-enable set the flag (caught here);
            // cancel-after-enable wakes the registered waiter.
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

impl Default for CancelSignal {
    fn default() -> Self {
        Self::new()
    }
}

tokio::task_local! {
    /// The running turn's cancel signal, installed by [`scope_turn`].
    pub static TURN_CANCEL: Arc<CancelSignal>;
}

/// The current turn's signal, when running inside a turn scope.
pub fn current() -> Option<Arc<CancelSignal>> {
    TURN_CANCEL.try_with(|s| s.clone()).ok()
}

/// Whether the current turn has been asked to stop.
pub fn is_cancelled() -> bool {
    current().map(|s| s.is_cancelled()).unwrap_or(false)
}

/// Await `fut`, returning `None` early when the turn's cancel signal
/// fires mid-flight (the future is dropped — for an LLM stream that
/// closes the provider connection). Without a signal this is a plain
/// await.
pub async fn await_cancellable<T>(fut: impl Future<Output = T>) -> Option<T> {
    match current() {
        None => Some(fut.await),
        Some(sig) => {
            tokio::pin!(fut);
            tokio::select! {
                biased;
                _ = sig.cancelled() => None,
                out = &mut fut => Some(out),
            }
        }
    }
}

/// Live signals by conversation key — the same keys `TurnLocks`
/// uses. Entries exist only while a turn runs.
static REGISTRY: Mutex<Option<HashMap<String, Arc<CancelSignal>>>> = Mutex::new(None);

pub(crate) fn register(key: &str) -> (Arc<CancelSignal>, bool) {
    let (signal, created) = {
        let mut map = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
        let map = map.get_or_insert_with(HashMap::new);
        if let Some(existing) = map.get(key) {
            (existing.clone(), false)
        } else {
            let signal = Arc::new(CancelSignal::new());
            map.insert(key.to_string(), signal.clone());
            (signal, true)
        }
    };
    // Startup window (bug A9): a Stop pressed after the route took
    // the turn lock but before this task registered is recorded as a
    // pending cancel (see `request_cancel_pending`); the turn it was
    // meant for starts already cancelled instead of the Stop being
    // answered with a false "nothing was cancelled".
    if take_pending(key) {
        signal.cancel();
    }
    (signal, created)
}

pub(crate) fn finish(key: &str, signal: &Arc<CancelSignal>) {
    let mut map = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(map) = map.as_mut() {
        // Remove only our own registration — a newer turn for the
        // same conversation may already have replaced it.
        if map.get(key).map(|s| Arc::ptr_eq(s, signal)).unwrap_or(false) {
            map.remove(key);
        }
    }
}

/// Ask the turn running under `key` to stop. `true` when a live turn
/// was signalled.
pub fn request_cancel(key: &str) -> bool {
    let map = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
    match map.as_ref().and_then(|m| m.get(key)) {
        Some(signal) => {
            signal.cancel();
            true
        }
        None => false,
    }
}

/// Pending cancels by conversation key: a Stop recorded while the
/// turn's lock is already held but its signal is not yet registered
/// (the startup window — routes acquire the lock in the handler,
/// then persist/compact, then spawn the task that registers).
/// Consumed once by the next [`register`] for the key; entries older
/// than [`PENDING_TTL`] are ignored so a Stop aimed at a turn that
/// never registered cannot poison a later, unrelated turn.
static PENDING: Mutex<Option<HashMap<String, std::time::Instant>>> = Mutex::new(None);

const PENDING_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Record a cancel for a turn that is known to exist (its lock is
/// held) but has not registered its signal yet. The next turn to
/// register under `key` starts cancelled. Always `true`: the cancel
/// was accepted and will be honored by that registration.
pub fn request_cancel_pending(key: &str) -> bool {
    let mut map = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    map.get_or_insert_with(HashMap::new)
        .insert(key.to_string(), std::time::Instant::now());
    true
}

/// Take (remove) the pending cancel for `key`, if one exists and is
/// still fresh. Stale entries are dropped and reported as absent.
fn take_pending(key: &str) -> bool {
    let mut map = PENDING.lock().unwrap_or_else(|p| p.into_inner());
    let Some(map) = map.as_mut() else { return false };
    match map.remove(key) {
        Some(at) => at.elapsed() <= PENDING_TTL,
        None => false,
    }
}

/// RAII cleanup for a [`scope_turn`] registration: calls [`finish`]
/// on drop, so the registry entry is removed on EVERY exit path —
/// normal completion, a panic unwinding through the turn, and the
/// turn future being dropped mid-await (client disconnect). Without
/// this, a leaked entry (possibly already cancelled by Stop) would
/// be handed to every later turn for the key with `created=false`
/// and never cleaned up, making those turns self-cancel instantly
/// until restart. Mirrors the hand-rolled `Drop for ChatSseStream`
/// in `server/routes/chat.rs`.
///
/// The `created=false` borrowing case must NOT delete anything on
/// drop: that registration belongs to another (still running) turn,
/// and `finish`'s `Arc::ptr_eq` check is a second line of defence.
struct FinishOnDrop {
    key: String,
    signal: Arc<CancelSignal>,
    created: bool,
}

impl Drop for FinishOnDrop {
    fn drop(&mut self) {
        if self.created {
            finish(&self.key, &self.signal);
        }
    }
}

/// Run `fut` as the cancellable turn for `key`: installs the turn's
/// signal in the task-local and registers it for
/// `POST /api/turns/cancel`. When an outer turn scope is already
/// active (this turn is a leg of a larger conversation turn) the
/// future runs untouched — the outer conversation owns cancellation.
pub async fn scope_turn<F>(key: &str, fut: F) -> F::Output
where
    F: Future,
{
    if current().is_some() {
        return fut.await;
    }
    let (signal, created) = register(key);
    // Held across the await: dropping `scope_turn`'s future (or a
    // panic unwinding through it) drops the guard, which removes
    // the registration exactly like the normal path does.
    let _guard = FinishOnDrop {
        key: key.to_string(),
        signal: signal.clone(),
        created,
    };
    TURN_CANCEL.scope(signal, fut).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn signal_fires_and_sticks() {
        let sig = CancelSignal::new();
        assert!(!sig.is_cancelled());
        sig.cancel();
        assert!(sig.is_cancelled());
        sig.cancelled().await; // already fired: resolves at once
    }

    #[tokio::test]
    async fn await_cancellable_aborts_on_cancel() {
        let sig = Arc::new(CancelSignal::new());
        let sig2 = sig.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            sig2.cancel();
        });
        let out = TURN_CANCEL
            .scope(sig, async {
                await_cancellable(async {
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                    42
                })
                .await
            })
            .await;
        assert_eq!(out, None);
    }

    #[tokio::test]
    async fn scope_turn_registers_and_cleans_up() {
        let key = "bot:cancel-test";
        let seen = scope_turn(key, async {
            assert!(!is_cancelled());
            assert!(request_cancel(key), "live turn must be registered");
            is_cancelled()
        })
        .await;
        assert!(seen, "signal fired inside the scope must be visible");
        assert!(!request_cancel(key), "registration removed after the turn");
    }

    #[tokio::test]
    async fn scope_turn_panic_does_not_poison_registry() {
        let key = "bot:cancel-panic-test";
        // Stop is pressed while the turn runs, then the turn panics:
        // the registration (with its fired signal) must still be
        // removed during unwind.
        let handle = tokio::spawn(scope_turn(key, async {
            assert!(request_cancel(key), "live turn must be registered");
            panic!("turn blew up");
        }));
        let joined = handle.await;
        assert!(joined.is_err(), "the panic must surface as a join error");
        assert!(
            !request_cancel(key),
            "registration must be removed on panic unwind"
        );
        // A fresh turn on the SAME key runs normally to completion —
        // the leaked, already-cancelled signal must not poison it.
        let seen_cancelled = scope_turn(key, async { is_cancelled() }).await;
        assert!(!seen_cancelled, "fresh turn must not inherit a fired signal");
        assert!(!request_cancel(key), "registration removed after the turn");
    }

    #[tokio::test]
    async fn scope_turn_drop_does_not_poison_registry() {
        let key = "bot:cancel-drop-test";
        let handle = tokio::spawn(scope_turn(key, async {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            true
        }));
        // Wait until the turn has registered, then press Stop on it.
        let mut pressed = false;
        for _ in 0..100 {
            if request_cancel(key) {
                pressed = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
        assert!(pressed, "spawned turn must register under its key");
        // Dropping the turn future mid-await (client disconnect)
        // must remove the registration just like completion does.
        handle.abort();
        let _ = handle.await;
        assert!(
            !request_cancel(key),
            "registration must be removed when the turn future is dropped"
        );
        let seen_cancelled = scope_turn(key, async { is_cancelled() }).await;
        assert!(!seen_cancelled, "fresh turn must not inherit a fired signal");
        assert!(!request_cancel(key), "registration removed after the turn");
    }

    #[tokio::test]
    async fn pending_cancel_is_honored_by_the_next_registration() {
        // Bug A9: Stop lands in the startup window — the cancel is
        // recorded before any turn registered under the key — and the
        // turn that then starts must observe itself cancelled from
        // its very first step.
        let key = "chat:cancel-pending-test";
        assert!(request_cancel_pending(key));
        let seen = scope_turn(key, async { is_cancelled() }).await;
        assert!(seen, "registration must consume the pending cancel");
        // Consumed once + registration cleaned: nothing lingers.
        assert!(!request_cancel(key), "registration removed after the turn");
        let fresh = scope_turn(key, async { is_cancelled() }).await;
        assert!(!fresh, "pending cancel must not fire twice");
    }

    #[tokio::test]
    async fn stale_pending_cancel_is_ignored() {
        // A pending cancel whose turn never registered (error path
        // between lock and spawn) expires: a much later turn for the
        // same conversation must not cancel itself.
        let key = "chat:cancel-pending-stale-test";
        {
            let mut map = PENDING.lock().unwrap_or_else(|p| p.into_inner());
            map.get_or_insert_with(HashMap::new).insert(
                key.to_string(),
                std::time::Instant::now() - (PENDING_TTL + std::time::Duration::from_secs(1)),
            );
        }
        let seen = scope_turn(key, async { is_cancelled() }).await;
        assert!(!seen, "expired pending cancel must be ignored");
        assert!(!request_cancel(key), "registration removed after the turn");
    }

    #[tokio::test]
    async fn nested_scope_passes_through_to_outer() {
        let outer = scope_turn("group:outer", async {
            let outer_sig = current().unwrap();
            scope_turn("bot:inner", async {
                assert!(Arc::ptr_eq(&current().unwrap(), &outer_sig));
            })
            .await;
            assert!(!request_cancel("bot:inner"), "inner scope never registered");
            true
        })
        .await;
        assert!(outer);
    }
}
