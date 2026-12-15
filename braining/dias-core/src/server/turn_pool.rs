//! TurnPool — budgeted parallel turns per conversation
//! (parallel-chat design §2.1/§2.2, phase P1).
//!
//! Replaces the try-only [`super::state::TurnLocks`] acquisition on
//! the `/api/chat` path: every accepted message becomes an
//! independent turn with its own `turn_id` (uuid) and `seq`
//! (per-conversation arrival number, assigned atomically at intake).
//! Turns run concurrently under three budgets — per conversation,
//! per bot, and global — and turns beyond the budgets wait in a
//! per-conversation FIFO queue instead of being refused. Only when
//! a conversation's queue would exceed
//! [`TurnPoolConfig::max_queue_per_conversation`] waiting turns does
//! intake refuse (the route answers 429 "queue full").
//!
//! Snapshot semantics (design §2.2): a turn builds its history when
//! it STARTS (after its grant), from user messages appended at
//! intake and replies committed before then. Parallel sibling turns
//! therefore do NOT see each other's replies — N parallel replies
//! are N independent replies; the client pairs each reply with its
//! question via `turn_id` / `reply_to` in the response.
//!
//! [`TurnLocks`] keeps its counting role for the surfaces P1 does
//! not migrate (bot-message / group routes, TurnRevalidator probes
//! read both stores via the turn-status route). This module lives
//! beside it in `server/` because the pool is server admission
//! state, exactly like `TurnLocks` in `server/state.rs`.
//!
//! The pool also publishes the running turn's identity through the
//! [`TURN_META`] task-local (installed by the chat route around the
//! harness call), so in-turn consumers — the digest wiring, the
//! plan store — can stamp their records with the owning `turn_id`
//! without threading it through every signature.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};

/// Concurrency budgets for the pool (design §2.1 defaults, decided
/// 2026-11-28: 3 per conversation, 4 per bot, 8 global, queue >10
/// refuses; group dispatches get 2 per group — the group route
/// passes that cap explicitly when P2 migrates it).
#[derive(Debug, Clone, Copy)]
pub struct TurnPoolConfig {
    /// Max turns running at once for one conversation key.
    pub per_conversation: usize,
    /// Max turns running at once for one bot across all surfaces.
    pub per_bot: usize,
    /// Max owner turns running at once across the whole server.
    pub global: usize,
    /// Max WAITING turns per conversation; intake beyond this is
    /// refused (`QueueFull` → 429).
    pub max_queue_per_conversation: usize,
}

impl Default for TurnPoolConfig {
    fn default() -> Self {
        Self {
            per_conversation: 3,
            per_bot: 4,
            global: 8,
            max_queue_per_conversation: 10,
        }
    }
}

/// One accepted turn's identity and lifecycle state, as recorded in
/// the pool at intake. The in-memory record is also how a turn's
/// `turn_id`/`seq` are recovered later (session messages keep their
/// existing schema — no SQLite migration in P1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRecord {
    pub turn_id: String,
    pub seq: u64,
    /// Conversation key (`chat:{session}` / `group:{id}`).
    pub key: String,
    pub bot_id: Option<String>,
    pub running: bool,
}

/// Intake refusal: the conversation's queue is full. The ONLY
/// refusal the pool produces — everything else waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QueueFull;

struct Waiter {
    id: u64,
    turn_id: String,
    notify: Arc<tokio::sync::Notify>,
    granted: bool,
    /// Per-conversation running cap this waiter was begun with
    /// (default from config; group dispatches pass 2).
    cap: usize,
}

#[derive(Default)]
struct ConvState {
    /// Next arrival sequence number to assign (starts at 1).
    next_seq: u64,
    running: usize,
    queue: VecDeque<Waiter>,
    turns: HashMap<String, TurnRecord>,
}

#[derive(Default)]
struct Inner {
    convs: HashMap<String, ConvState>,
    bot_running: HashMap<String, usize>,
    global_running: usize,
    waiter_seq: u64,
}

/// The shared turn pool. One instance per server (`AppState::pool`).
pub struct TurnPool {
    config: TurnPoolConfig,
    inner: Mutex<Inner>,
}

impl TurnPool {
    pub fn new() -> Self {
        Self::with_config(TurnPoolConfig::default())
    }

    pub fn with_config(config: TurnPoolConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn config(&self) -> TurnPoolConfig {
        self.config
    }

    /// Accept a message as a new turn for `key`: assigns its
    /// `turn_id` and per-conversation `seq` atomically, records it,
    /// and either grants it a running slot immediately or enqueues
    /// it FIFO. `Err(QueueFull)` only when the conversation already
    /// has `max_queue_per_conversation` turns waiting.
    ///
    /// The returned [`TurnTicket`] must be passed to
    /// [`TurnPool::grant`] by the task that will run the turn;
    /// dropping a ticket removes the turn from the queue (or
    /// releases its reserved slot) so an abandoned intake can never
    /// wedge the FIFO.
    pub fn begin(
        self: &Arc<Self>,
        key: &str,
        bot_id: Option<&str>,
    ) -> Result<TurnTicket, QueueFull> {
        self.begin_with_cap(key, bot_id, self.config.per_conversation)
    }

    /// [`TurnPool::begin`] with an explicit per-conversation running
    /// cap (group dispatches: 2 — design §2.1; P2 wires the route).
    pub fn begin_with_cap(
        self: &Arc<Self>,
        key: &str,
        bot_id: Option<&str>,
        per_conversation: usize,
    ) -> Result<TurnTicket, QueueFull> {
        let turn_id = uuid::Uuid::new_v4().to_string();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.waiter_seq += 1;
        let waiter_id = inner.waiter_seq;
        let conv = inner.convs.entry(key.to_string()).or_default();
        conv.next_seq += 1;
        let seq = conv.next_seq;
        let notify = Arc::new(tokio::sync::Notify::new());
        conv.queue.push_back(Waiter {
            id: waiter_id,
            turn_id: turn_id.clone(),
            notify: notify.clone(),
            granted: false,
            cap: per_conversation,
        });
        conv.turns.insert(
            turn_id.clone(),
            TurnRecord {
                turn_id: turn_id.clone(),
                seq,
                key: key.to_string(),
                bot_id: bot_id.map(str::to_string),
                running: false,
            },
        );
        let mut ticket = TurnTicket {
            pool: self.clone(),
            key: key.to_string(),
            bot_id: bot_id.map(str::to_string),
            turn_id,
            seq,
            waiter_id,
            notify,
            state: TicketState::Queued,
        };
        Self::try_grant(&mut inner, &self.config);
        // Our waiter may have been granted in place; the ticket
        // mirrors that so `grant()` returns without waiting and a
        // dropped ticket releases the reserved slot.
        let granted = inner
            .convs
            .get(key)
            .and_then(|c| c.turns.get(&ticket.turn_id))
            .map(|r| r.running)
            .unwrap_or(false);
        if granted {
            ticket.state = TicketState::GrantedReserved;
            return Ok(ticket);
        }
        // Refuse only when the queue EXCEEDS the cap (design §2.1:
        // "chỉ khi hàng đợi vượt 10"): count waiting turns including
        // this one; roll the intake back out on refusal.
        let waiting = inner
            .convs
            .get(key)
            .map(|c| c.queue.len())
            .unwrap_or(0);
        if waiting > self.config.max_queue_per_conversation {
            let conv = inner.convs.get_mut(key).expect("conv exists");
            conv.queue.retain(|w| w.id != waiter_id);
            conv.turns.remove(&ticket.turn_id);
            ticket.state = TicketState::Consumed;
            return Err(QueueFull);
        }
        Ok(ticket)
    }

    /// Wait until the ticket's turn is granted a running slot, then
    /// hand out the [`TurnPermit`] that holds the slot. FIFO per
    /// conversation: only the queue head is ever granted.
    pub async fn grant(self: &Arc<Self>, ticket: TurnTicket) -> TurnPermit {
        // Fast path + wait loop with the enable-then-recheck dance
        // (same lost-wakeup avoidance as `CancelSignal::cancelled`).
        loop {
            if ticket.state == TicketState::GrantedReserved {
                break;
            }
            {
                // A grant may have landed between our last check
                // and now: `try_grant` marks the record running.
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let running = inner
                    .convs
                    .get(&ticket.key)
                    .and_then(|c| c.turns.get(&ticket.turn_id))
                    .map(|r| r.running)
                    .unwrap_or(false);
                if running {
                    break;
                }
            }
            let notified = ticket.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            // Re-check after enabling: a grant that raced the enable
            // is visible in the record; one after wakes the waiter.
            let running = {
                let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner
                    .convs
                    .get(&ticket.key)
                    .and_then(|c| c.turns.get(&ticket.turn_id))
                    .map(|r| r.running)
                    .unwrap_or(false)
            };
            if running {
                break;
            }
            notified.await;
        }
        let mut ticket = ticket;
        ticket.state = TicketState::Consumed;
        TurnPermit {
            pool: self.clone(),
            key: ticket.key.clone(),
            bot_id: ticket.bot_id.clone(),
            turn_id: ticket.turn_id.clone(),
        }
    }

    /// Grant queue heads while budgets allow. A conversation's head
    /// waiter is granted when its conversation, bot and the global
    /// budget all have room; a blocked head blocks only its own
    /// conversation's queue (strict per-conversation FIFO), never
    /// other conversations.
    fn try_grant(inner: &mut Inner, config: &TurnPoolConfig) {
        loop {
            let mut progressed = false;
            let keys: Vec<String> = inner.convs.keys().cloned().collect();
            for key in keys {
                // Decide under a short borrow, then mutate.
                let head = {
                    let conv = match inner.convs.get(&key) {
                        Some(c) => c,
                        None => continue,
                    };
                    let Some(waiter) = conv.queue.front() else {
                        continue;
                    };
                    if waiter.granted {
                        continue;
                    }
                    if conv.running >= waiter.cap {
                        continue;
                    }
                    let rec = conv.turns.get(&waiter.turn_id);
                    let bot_id = rec.and_then(|r| r.bot_id.clone());
                    if let Some(b) = &bot_id {
                        if inner.bot_running.get(b).copied().unwrap_or(0) >= config.per_bot {
                            continue;
                        }
                    }
                    if inner.global_running >= config.global {
                        continue;
                    }
                    Some((waiter.id, waiter.turn_id.clone(), bot_id))
                };
                let Some((waiter_id, turn_id, bot_id)) = head else {
                    continue;
                };
                let conv = inner.convs.get_mut(&key).expect("conv exists");
                if let Some(waiter) = conv.queue.iter_mut().find(|w| w.id == waiter_id) {
                    waiter.granted = true;
                    let notify = waiter.notify.clone();
                    conv.queue.retain(|w| w.id != waiter_id);
                    conv.running += 1;
                    if let Some(rec) = conv.turns.get_mut(&turn_id) {
                        rec.running = true;
                    }
                    if let Some(b) = &bot_id {
                        *inner.bot_running.entry(b.clone()).or_insert(0) += 1;
                    }
                    inner.global_running += 1;
                    notify.notify_waiters();
                    progressed = true;
                }
            }
            if !progressed {
                break;
            }
        }
    }

    /// Release one running turn's slot and wake the queue. Called by
    /// [`TurnPermit`]'s drop and by a dropped granted ticket.
    fn release(&self, key: &str, bot_id: Option<&str>, turn_id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conv) = inner.convs.get_mut(key) {
            if conv.turns.remove(turn_id).is_some() && conv.running > 0 {
                conv.running -= 1;
            }
        }
        if let Some(b) = bot_id {
            if let Some(n) = inner.bot_running.get_mut(b) {
                *n = n.saturating_sub(1);
                if *n == 0 {
                    inner.bot_running.remove(b);
                }
            }
        }
        inner.global_running = inner.global_running.saturating_sub(1);
        Self::try_grant(&mut inner, &self.config);
    }

    /// Remove a still-queued turn (its ticket was dropped before
    /// the grant landed).
    fn cancel_queued(&self, key: &str, waiter_id: u64, turn_id: &str) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(conv) = inner.convs.get_mut(key) {
            conv.queue.retain(|w| w.id != waiter_id);
            conv.turns.remove(turn_id);
        }
        Self::try_grant(&mut inner, &self.config);
    }

    /// Turns currently RUNNING for `key`.
    pub fn running_count(&self, key: &str) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.convs.get(key).map(|c| c.running).unwrap_or(0)
    }

    /// Turns accepted for `key` that have not finished: running +
    /// queued. This is the pool's `is_running` analogue for the
    /// turn-status route and the cancel route's startup-window
    /// check (a queued turn exists and must honor a pending Stop).
    pub fn has_active(&self, key: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .convs
            .get(key)
            .map(|c| c.running > 0 || !c.queue.is_empty())
            .unwrap_or(false)
    }

    /// [`has_active`] for every conversation whose key starts with
    /// `prefix`: the pool's `any_running_prefix` analogue, for the
    /// roster status (a bot's scoped chat sessions share one
    /// `chat:botchat_<bot_id>_` prefix). Read-only: probing creates
    /// no entries.
    pub fn has_active_prefix(&self, prefix: &str) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.convs.iter().any(|(key, c)| {
            key.starts_with(prefix) && (c.running > 0 || !c.queue.is_empty())
        })
    }

    /// Running turns for one bot across all conversations.
    pub fn bot_running_count(&self, bot_id: &str) -> usize {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.bot_running.get(bot_id).copied().unwrap_or(0)
    }

    /// The record for one turn, wherever it lives.
    pub fn turn_record(&self, turn_id: &str) -> Option<TurnRecord> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .convs
            .values()
            .find_map(|c| c.turns.get(turn_id).cloned())
    }

    /// All live turn records for one conversation, in `seq` order.
    pub fn turns_for(&self, key: &str) -> Vec<TurnRecord> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out: Vec<TurnRecord> = inner
            .convs
            .get(key)
            .map(|c| c.turns.values().cloned().collect())
            .unwrap_or_default();
        out.sort_by_key(|r| r.seq);
        out
    }
}

/// The intake ticket for one accepted turn: its identity plus the
/// queue reservation. Consumed by [`TurnPool::grant`].
pub struct TurnTicket {
    pool: Arc<TurnPool>,
    key: String,
    bot_id: Option<String>,
    pub turn_id: String,
    pub seq: u64,
    waiter_id: u64,
    notify: Arc<tokio::sync::Notify>,
    state: TicketState,
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum TicketState {
    Queued,
    /// Granted at intake; the slot counters already include us.
    GrantedReserved,
    /// Handed to a permit (or rolled back): drop is a no-op.
    Consumed,
}

impl TurnTicket {
    pub fn key(&self) -> &str {
        &self.key
    }
    pub fn bot_id(&self) -> Option<&str> {
        self.bot_id.as_deref()
    }
}

impl Drop for TurnTicket {
    fn drop(&mut self) {
        match self.state {
            TicketState::Queued => {
                self.pool
                    .cancel_queued(&self.key, self.waiter_id, &self.turn_id);
            }
            TicketState::GrantedReserved => {
                self.pool
                    .release(&self.key, self.bot_id.as_deref(), &self.turn_id);
            }
            TicketState::Consumed => {}
        }
    }
}

/// RAII hold on one running slot: dropping releases the slot,
/// removes the turn record and wakes the conversation's queue.
pub struct TurnPermit {
    pool: Arc<TurnPool>,
    key: String,
    bot_id: Option<String>,
    turn_id: String,
}

impl TurnPermit {
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }
    pub fn key(&self) -> &str {
        &self.key
    }
}

impl Drop for TurnPermit {
    fn drop(&mut self) {
        self.pool
            .release(&self.key, self.bot_id.as_deref(), &self.turn_id);
    }
}

// ---------------------------------------------------------------------------
// Turn identity task-local
// ---------------------------------------------------------------------------

/// The running turn's identity, installed by the chat route around
/// the harness call (alongside the cancel scope). In-turn consumers
/// that persist per-turn records — the digest wiring
/// (`wiring.rs`), the plan store (`tools::plan`) — read it here
/// instead of growing a parameter through every layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnMeta {
    pub turn_id: String,
    pub seq: u64,
    /// Conversation key the turn runs under (`chat:{session}`).
    pub key: String,
}

tokio::task_local! {
    pub static TURN_META: TurnMeta;
}

/// The current turn's meta, when running inside a turn scope.
pub fn current_turn_meta() -> Option<TurnMeta> {
    TURN_META.try_with(|m| m.clone()).ok()
}

/// The current turn's id, when running inside a turn scope.
pub fn current_turn_id() -> Option<String> {
    current_turn_meta().map(|m| m.turn_id)
}

/// Run `fut` with `meta` installed as the current turn identity.
pub async fn scope_turn_meta<F>(meta: TurnMeta, fut: F) -> F::Output
where
    F: Future,
{
    TURN_META.scope(meta, fut).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(per_conv: usize, per_bot: usize, global: usize, queue: usize) -> Arc<TurnPool> {
        Arc::new(TurnPool::with_config(TurnPoolConfig {
            per_conversation: per_conv,
            per_bot,
            global,
            max_queue_per_conversation: queue,
        }))
    }

    #[tokio::test]
    async fn budgets_grant_up_to_caps_and_queue_the_rest() {
        let p = pool(2, 10, 10, 10);
        let t1 = p.begin("chat:s", Some("b1")).unwrap();
        let t2 = p.begin("chat:s", Some("b1")).unwrap();
        let t3 = p.begin("chat:s", Some("b1")).unwrap();
        assert_eq!(t1.seq, 1);
        assert_eq!(t2.seq, 2);
        assert_eq!(t3.seq, 3);
        let _p1 = p.grant(t1).await;
        let _p2 = p.grant(t2).await;
        assert_eq!(p.running_count("chat:s"), 2);
        // Third turn is queued, not granted.
        assert!(!p.turn_record(&t3.turn_id).unwrap().running);
        // Dropping a permit grants the queued head.
        drop(_p1);
        let _p3 = p.grant(t3).await;
        assert_eq!(p.running_count("chat:s"), 2);
    }

    #[tokio::test]
    async fn per_bot_budget_spans_conversations() {
        let p = pool(3, 2, 8, 10);
        let t1 = p.begin("chat:a", Some("bot")).unwrap();
        let t2 = p.begin("chat:b", Some("bot")).unwrap();
        let t3 = p.begin("chat:c", Some("bot")).unwrap();
        let _p1 = p.grant(t1).await;
        let _p2 = p.grant(t2).await;
        assert_eq!(p.bot_running_count("bot"), 2);
        assert!(!p.turn_record(&t3.turn_id).unwrap().running);
        drop(_p2);
        let _p3 = p.grant(t3).await;
        assert_eq!(p.bot_running_count("bot"), 2);
    }

    #[tokio::test]
    async fn global_budget_caps_across_bots() {
        let p = pool(3, 4, 2, 10);
        let t1 = p.begin("chat:a", Some("b1")).unwrap();
        let t2 = p.begin("chat:b", Some("b2")).unwrap();
        let t3 = p.begin("chat:c", Some("b3")).unwrap();
        let _p1 = p.grant(t1).await;
        let _p2 = p.grant(t2).await;
        assert!(!p.turn_record(&t3.turn_id).unwrap().running);
        drop(_p1);
        let _p3 = p.grant(t3).await;
    }

    #[tokio::test]
    async fn fifo_order_within_a_conversation() {
        let p = pool(1, 10, 10, 10);
        let t1 = p.begin("chat:s", None).unwrap();
        let t2 = p.begin("chat:s", None).unwrap();
        let t3 = p.begin("chat:s", None).unwrap();
        let p1 = p.grant(t1).await;
        drop(p1);
        // t2 (seq 2) must be the granted one, not t3.
        assert!(p.turn_record(&t2.turn_id).unwrap().running);
        assert!(!p.turn_record(&t3.turn_id).unwrap().running);
        let _p2 = p.grant(t2).await;
    }

    #[tokio::test]
    async fn queue_beyond_cap_is_refused() {
        // Cap 1 running + queue cap 2: begins 1..3 accepted (1
        // running + 2 waiting), the 4th would push the queue to 3
        // waiting (> 2) and is refused.
        let p = pool(1, 10, 10, 2);
        let _t1 = p.begin("chat:s", None).unwrap();
        let _t2 = p.begin("chat:s", None).unwrap();
        let _t3 = p.begin("chat:s", None).unwrap();
        assert!(matches!(p.begin("chat:s", None), Err(QueueFull)));
        // Other conversations are unaffected by the full queue.
        assert!(p.begin("chat:other", None).is_ok());
    }

    #[tokio::test]
    async fn seq_is_per_conversation_and_monotonic() {
        let p = pool(3, 4, 8, 10);
        let a1 = p.begin("chat:a", None).unwrap();
        let b1 = p.begin("chat:b", None).unwrap();
        let a2 = p.begin("chat:a", None).unwrap();
        assert_eq!((a1.seq, a2.seq), (1, 2));
        assert_eq!(b1.seq, 1);
        assert_ne!(a1.turn_id, a2.turn_id);
        // Records are queryable by turn_id while live.
        let rec = p.turn_record(&a2.turn_id).unwrap();
        assert_eq!(rec.seq, 2);
        assert_eq!(rec.key, "chat:a");
        let all = p.turns_for("chat:a");
        assert_eq!(all.iter().map(|r| r.seq).collect::<Vec<_>>(), vec![1, 2]);
    }

    #[tokio::test]
    async fn dropped_queued_ticket_unblocks_fifo() {
        let p = pool(1, 10, 10, 10);
        let t1 = p.begin("chat:s", None).unwrap();
        let t2 = p.begin("chat:s", None).unwrap();
        let t3 = p.begin("chat:s", None).unwrap();
        let p1 = p.grant(t1).await;
        drop(t2); // abandoned intake leaves the queue
        drop(p1);
        // t3 is now the head and gets the slot.
        assert!(p.turn_record(&t3.turn_id).unwrap().running);
        let _p3 = p.grant(t3).await;
        assert!(!p.has_active("chat:s") || p.running_count("chat:s") == 1);
    }

    #[tokio::test]
    async fn grant_waits_until_a_slot_frees() {
        let p = pool(1, 10, 10, 10);
        let t1 = p.begin("chat:s", None).unwrap();
        let t2 = p.begin("chat:s", None).unwrap();
        let p1 = p.grant(t1).await;
        let p2 = p.clone();
        let waiter = tokio::spawn(async move { p2.grant(t2).await });
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(!waiter.is_finished(), "grant must wait for the slot");
        drop(p1);
        let _permit2 = tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .expect("grant resolves after release")
            .expect("task ok");
        assert_eq!(p.running_count("chat:s"), 1);
    }
}
