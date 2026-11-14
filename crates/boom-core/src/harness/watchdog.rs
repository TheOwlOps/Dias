//! Bounded turn supervision — the turn watchdog (group-parity BITE 1).
//!
//! The harness already bounds a turn along several axes — the
//! `max_turns` step budget, the smart-exit guards, the token budget,
//! the channel runner's 180 s hard timeout, the broker's 900 s park
//! timeout — but every one of them is either a *count* bound or a
//! timeout on a *neighbouring* await. None of them fires while the
//! loop is parked inside `execute_calls` waiting for a tool that
//! never returns: the user Stop signal is only polled at step
//! boundaries ("a running tool is never killed mid-flight",
//! `harness::cancel`), so a wedged tool call hung a specialist's
//! group turn for the full 600 s client window with no sealed
//! message, no error, no visible outcome (held-out H1, 4/4), and a
//! routine turn hung the same way strands its ticket in `running`
//! forever (tickets DESIGN §9/N1: the live-execution registration
//! that protects legitimately long turns from zombie recovery also
//! shields a hung one).
//!
//! The watchdog closes exactly that hole, inside the ReAct loop —
//! the one funnel every turn (group, DM, channel, routine, chat)
//! runs through. It watches the progress events the harness already
//! emits (every [`TurnPhase`] on the turn's progress channel —
//! reasoning, streamed tokens, tool call/result, plan updates —
//! plus the loop's own step boundaries for silent turns) and races
//! the loop's two long awaits (the LLM stream, the tool batch)
//! against two bounds:
//!
//! - **no-progress window**: no progress event for this long → the
//!   turn is wedged, whatever it is doing;
//! - **total cap**: the turn's wall clock, however busy it is.
//!
//! A cut drops the wedged await (for a tool batch, the batch's
//! in-flight calls are recorded as cut observations, keeping the
//! transcript paired) and resolves the turn into a VISIBLE outcome:
//! `TurnResult { success: false, stop_reason: "watchdog:…",
//! final_answer: <cut notice naming the phase/tool it died in, the
//! completed steps and the open plan steps> }`. Callers surface it
//! through their normal reply path (a sealed group message, a
//! delivered channel reply) or, for routine tickets, a needs-human
//! ticket state — never silence.
//!
//! A turn parked on a broker approval is NOT a stall: parked time
//! is frozen out of both clocks (the wiring layer supplies the
//! park oracle — "does this session have a live broker pending").
//! The park itself stays bounded by the broker's own 900 s timeout,
//! and its approval card is the visible outcome while it lasts.
//!
//! Bounds: the no-progress window (150 s) sits ~4× above the worst
//! silent stretch observed on a healthy turn (a chief reasoning
//! step took ~40 s to first token in the H1 trace) and far above
//! every tool's own default timeout (shell 30 s, vision 30 s…), so
//! a legitimately progressing turn is never cut by it. The one
//! longer wait, a synchronous bot-to-bot DM (the recipient's full
//! turn budget), is exempt the same way a broker park is: the
//! wiring park oracle reports the wait from the DM-wait registry,
//! so its clocks freeze while the leashed recipient works.
//! The total cap (480 s) leaves 120 s of headroom inside the
//! 600 s desktop/battery turn window for the rest of a group
//! dispatch (other bots, chief synthesis) after a cut seals.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::types::TurnPhase;

/// Default no-progress window: no harness progress event for this
/// long means the turn is wedged.
pub const DEFAULT_NO_PROGRESS_SECS: u64 = 150;
/// Default total wall-clock cap for one turn, however busy it is.
pub const DEFAULT_TOTAL_CAP_SECS: u64 = 480;

/// Poll tick of [`TurnWatchdog::wait`]: bounds the cut latency
/// overshoot and the park-state reaction time.
const TICK: Duration = Duration::from_millis(100);

/// The watchdog's two bounds for one turn. Plain data so it can
/// ride in `HarnessConfig` and tests can shrink it to milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchdogBounds {
    pub no_progress: Duration,
    pub total_cap: Duration,
}

impl WatchdogBounds {
    pub fn new(no_progress_secs: u64, total_cap_secs: u64) -> Self {
        Self {
            no_progress: Duration::from_secs(no_progress_secs),
            total_cap: Duration::from_secs(total_cap_secs),
        }
    }
}

impl Default for WatchdogBounds {
    fn default() -> Self {
        Self::new(DEFAULT_NO_PROGRESS_SECS, DEFAULT_TOTAL_CAP_SECS)
    }
}

/// Why the watchdog cut a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CutReason {
    /// No progress event for `idle` while the turn was in
    /// `activity` (e.g. `tool_call:shell_run`).
    NoProgress { activity: String, idle: Duration },
    /// The turn's wall clock reached the total cap mid-`activity`.
    TotalCap { activity: String, elapsed: Duration },
}

impl CutReason {
    /// The `TurnResult::stop_reason` for this cut.
    pub fn stop_reason(&self) -> &'static str {
        match self {
            CutReason::NoProgress { .. } => "watchdog:no_progress",
            CutReason::TotalCap { .. } => "watchdog:total_cap",
        }
    }

    /// Short technical description for logs and the cut notice.
    pub fn describe(&self) -> String {
        match self {
            CutReason::NoProgress { activity, idle } => format!(
                "no progress for {} while in {activity}",
                fmt_duration(*idle)
            ),
            CutReason::TotalCap { activity, elapsed } => format!(
                "total turn cap reached ({} elapsed) while in {activity}",
                fmt_duration(*elapsed)
            ),
        }
    }

    pub fn activity(&self) -> &str {
        match self {
            CutReason::NoProgress { activity, .. } => activity,
            CutReason::TotalCap { activity, .. } => activity,
        }
    }
}

/// `150s` / `300ms` — whole seconds in production, exact under a
/// second (test-scale bounds) instead of a misleading `0s`.
fn fmt_duration(d: Duration) -> String {
    if d.as_secs() >= 1 {
        format!("{}s", d.as_secs())
    } else {
        format!("{}ms", d.as_millis())
    }
}

struct Inner {
    started: Instant,
    last_progress: Instant,
    activity: String,
}

/// One turn's watchdog clock. Cheap to clone (shared state): the
/// ReAct loop notes its step boundaries directly, and the progress
/// tap (see `react::run_turn`) notes every streamed phase, so both
/// feeds drive the same clock.
#[derive(Clone)]
pub struct TurnWatchdog {
    bounds: WatchdogBounds,
    inner: Arc<Mutex<Inner>>,
}

impl TurnWatchdog {
    pub fn new(bounds: WatchdogBounds) -> Self {
        let now = Instant::now();
        Self {
            bounds,
            inner: Arc::new(Mutex::new(Inner {
                started: now,
                last_progress: now,
                activity: "reasoning".to_string(),
            })),
        }
    }

    pub fn bounds(&self) -> WatchdogBounds {
        self.bounds
    }

    /// Record progress happening as part of `activity` (a tool batch
    /// starting, a step completing, a streamed token…).
    pub fn note(&self, activity: &str) {
        let mut g = self.lock();
        g.last_progress = Instant::now();
        g.activity = activity.to_string();
    }

    /// Name what the turn is now doing WITHOUT claiming progress
    /// (the wait for that activity has just begun).
    pub fn set_activity(&self, activity: &str) {
        self.lock().activity = activity.to_string();
    }

    /// Feed one harness progress phase: any phase is progress; the
    /// activity label follows the phase so a cut names where the
    /// turn died (e.g. `tool_call:shell_run · cargo build`).
    pub fn note_phase(&self, phase: &TurnPhase) {
        let activity = match &phase.detail {
            Some(d) if !d.is_empty() => format!("{}:{d}", phase.phase),
            _ => phase.phase.clone(),
        };
        self.note(&activity);
    }

    pub fn activity(&self) -> String {
        self.lock().activity.clone()
    }

    pub fn elapsed(&self) -> Duration {
        Instant::now().duration_since(self.lock().started)
    }

    /// The pure cut decision at `now` (park handling lives in
    /// [`TurnWatchdog::wait`], which freezes the clocks first).
    pub fn evaluate(&self, now: Instant) -> Option<CutReason> {
        let g = self.lock();
        let elapsed = now.duration_since(g.started);
        if elapsed >= self.bounds.total_cap {
            return Some(CutReason::TotalCap {
                activity: g.activity.clone(),
                elapsed,
            });
        }
        let idle = now.duration_since(g.last_progress);
        if idle >= self.bounds.no_progress {
            return Some(CutReason::NoProgress {
                activity: g.activity.clone(),
                idle,
            });
        }
        None
    }

    /// Resolve with the cut reason once the turn is provably
    /// wedged or over its cap. `parked` is consulted every tick:
    /// while it reports true the turn is frozen by design (an open
    /// broker approval wait) and BOTH clocks freeze — the start
    /// shifts forward and the progress stamp refreshes — so parked
    /// time never accrues as stall and the turn resumes with a full
    /// fresh window when the park resolves.
    pub async fn wait(&self, parked: &(dyn Fn() -> bool + Send + Sync)) -> CutReason {
        let mut was_parked = false;
        loop {
            if parked() {
                was_parked = true;
                {
                    let mut g = self.lock();
                    g.started += TICK;
                    g.last_progress = Instant::now();
                }
                tokio::time::sleep(TICK).await;
                continue;
            }
            if was_parked {
                // The park just resolved: the turn resumes with a
                // full fresh no-progress window — not whatever
                // fraction of a tick remained when the last parked
                // poll refreshed the stamp.
                was_parked = false;
                self.lock().last_progress = Instant::now();
            }
            if let Some(cut) = self.evaluate(Instant::now()) {
                return cut;
            }
            tokio::time::sleep(TICK).await;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(no_progress_ms: u64, total_cap_ms: u64) -> WatchdogBounds {
        WatchdogBounds {
            no_progress: Duration::from_millis(no_progress_ms),
            total_cap: Duration::from_millis(total_cap_ms),
        }
    }

    #[test]
    fn evaluate_cuts_on_idle_and_on_cap() {
        let wd = TurnWatchdog::new(bounds(100, 60_000));
        let t0 = Instant::now();
        assert!(wd.evaluate(t0 + Duration::from_millis(50)).is_none());
        match wd.evaluate(t0 + Duration::from_millis(150)) {
            Some(CutReason::NoProgress { activity, .. }) => {
                assert_eq!(activity, "reasoning")
            }
            other => panic!("expected NoProgress, got {other:?}"),
        }
        // Progress resets the idle clock, not the total clock.
        let wd = TurnWatchdog::new(bounds(100, 250));
        wd.note("tool_call:shell_run");
        let t0 = Instant::now();
        assert!(wd.evaluate(t0 + Duration::from_millis(90)).is_none());
        match wd.evaluate(t0 + Duration::from_millis(300)) {
            Some(CutReason::TotalCap { activity, .. }) => {
                assert_eq!(activity, "tool_call:shell_run")
            }
            other => panic!("expected TotalCap, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn wait_fires_after_the_window() {
        let wd = TurnWatchdog::new(bounds(200, 60_000));
        let started = Instant::now();
        let cut = wd.wait(&|| false).await;
        assert!(matches!(cut, CutReason::NoProgress { .. }));
        assert!(started.elapsed() >= Duration::from_millis(200));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn parked_time_freezes_both_clocks() {
        // Window 200 ms, cap 400 ms; the turn is parked for the
        // first ~600 ms of wall time, then un-parks and stalls.
        // Without the freeze it would be cut DURING the park (and
        // by the total cap at 400 ms); with the freeze the cut
        // lands ~200 ms of un-parked stall after the park ends.
        let wd = TurnWatchdog::new(bounds(200, 400));
        let parked = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = parked.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            flag.store(false, std::sync::atomic::Ordering::SeqCst);
        });
        let started = Instant::now();
        let cut = wd.wait(&|| parked.load(std::sync::atomic::Ordering::SeqCst)).await;
        assert!(
            matches!(cut, CutReason::NoProgress { .. }),
            "parked time must not trip the total cap either: {cut:?}"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(750),
            "cut too early — the park was not frozen out: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn steady_progress_defeats_the_idle_window() {
        let wd = TurnWatchdog::new(bounds(200, 60_000));
        let feeder = wd.clone();
        tokio::spawn(async move {
            for _ in 0..20 {
                tokio::time::sleep(Duration::from_millis(50)).await;
                feeder.note("tool_call:read_file");
            }
        });
        let out = tokio::time::timeout(Duration::from_millis(900), wd.wait(&|| false)).await;
        assert!(out.is_err(), "progress every 50 ms must hold off a 200 ms window");
    }
}
