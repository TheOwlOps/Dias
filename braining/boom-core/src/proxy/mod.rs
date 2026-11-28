//! `boom_proxy` — a transparent middleware layer between the app and the
//! LLM providers.
//!
//! Every LLM call flows `App → boom_proxy → Provider
//! (OpenAI/Anthropic/Gemini/...)`. The proxy is invisible to callers: it
//! implements [`crate::providers::LlmClient`] by delegating to an inner
//! client, adding:
//!
//! - **Logging** — every request's metadata (provider, model, message
//!   count, latency, outcome) in a bounded ring buffer. API keys and
//!   message bodies are never logged unless `log_bodies` is explicitly
//!   enabled in the config.
//! - **Retry** — failed calls are retried with exponential backoff
//!   (`max_retries`, default 3) plus jitter. Only retryable failures
//!   are retried (transport errors, timeouts, HTTP 429 and 5xx);
//!   client errors like 400/401/403 are returned immediately. When the
//!   provider sends `Retry-After`, that wait is honoured as a floor —
//!   Boom never knocks again sooner than the provider asked.
//! - **Rate limiting** — a per-provider minimum interval between calls
//!   (`min_interval_ms`), configured in `$BOOM_HOME/proxy.json`.
//! - **Normalization** — [`transform::normalize_request`] fills in an empty
//!   model with the client's default and clamps out-of-range parameters.
//! - **Stats** — per-provider call counts, error counts and latencies,
//!   exposed via `GET /api/proxy/stats`; recent log entries via
//!   `GET /api/proxy/logs`.
//!
//! ## Wiring
//!
//! [`wrap`] takes any boxed [`crate::providers::LlmClient`] and returns a
//! boxed client with the proxy applied. The server calls it in
//! `client_from_active_config` (`server/defaults.rs`), so every harness
//! turn transparently goes through the proxy. The most recently wrapped
//! client registers its shared state in a process-global slot, which the
//! `/api/proxy/*` routes read — no `AppState` changes required.
//!
//! ## Config
//!
//! Optional `$BOOM_HOME/proxy.json` (falls back to `~/.boom/proxy.json`).
//! Missing file or invalid JSON → [`ProxyConfig::default`]. Example:
//!
//! ```json
//! {
//!   "enabled": true,
//!   "max_retries": 3,
//!   "base_backoff_ms": 500,
//!   "min_interval_ms": { "openai": 0, "anthropic": 1000 },
//!   "log_requests": true,
//!   "log_bodies": false
//! }
//! ```

pub mod combo;
pub mod combo_client;
#[cfg(test)]
mod combo_client_tests;
pub mod fallback;
pub mod executors;
pub mod middleware;
pub mod transform;

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, LazyLock, RwLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::providers::{ChatRequest, ChatResponse, EventStream, LlmClient, ProviderError};

use middleware::{compute_retry_delay, is_retryable, rate_wait, ProxyRateState};

/// Non-cryptographic jitter factor in [0.75, 1.25] for retry delays.
/// Derived from wall-clock nanos mixed with the attempt number — its
/// only job is to desynchronise parallel callers that hit the same
/// rate limit at the same moment.
fn jitter_factor(attempt: u32) -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::from(d.subsec_nanos()))
        .unwrap_or(0);
    let x = (nanos ^ u64::from(attempt).wrapping_mul(0x9E37_79B9)) % 1000;
    0.75 + (x as f64 / 1000.0) * 0.5
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Proxy behaviour, optionally loaded from `$BOOM_HOME/proxy.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyConfig {
    /// Master switch. When false, [`wrap`] returns the inner client
    /// unwrapped (no logging, retry, rate limiting or stats).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Retries per call on retryable failures (default 3).
    #[serde(default = "default_retries")]
    pub max_retries: u32,
    /// Base backoff in ms; attempt `n` waits `base * 2^(n-1)` (default 500).
    #[serde(default = "default_backoff_ms")]
    pub base_backoff_ms: u64,
    /// Per-provider minimum interval between calls, in ms. Providers not
    /// listed fall back to the class defaults (see
    /// [`ProxyConfig::interval_for`]): subscription/OAuth providers get
    /// [`DEFAULT_SUBSCRIPTION_INTERVAL_MS`], API-key providers 0.
    #[serde(default)]
    pub min_interval_ms: HashMap<String, u64>,
    /// Per-provider cap on simultaneous in-flight calls. Providers not
    /// listed fall back to the class defaults (see
    /// [`ProxyConfig::max_in_flight_for`]): subscription/OAuth
    /// providers get [`DEFAULT_SUBSCRIPTION_MAX_IN_FLIGHT`], API-key
    /// providers 0 (= unlimited). Explicit entries always win,
    /// including an explicit 0 to disable the cap.
    #[serde(default)]
    pub max_in_flight: HashMap<String, u32>,
    /// ONE overall deadline for a whole retry chain, in seconds
    /// (default [`DEFAULT_RETRY_BUDGET_SECS`]; 0 = no cap). Without
    /// it, layers multiply: proxy retries × per-attempt timeouts ×
    /// combo member hops could stretch a doomed call to many minutes.
    /// With it, attempts are cut at the deadline and a sleep that
    /// would cross it is never started.
    #[serde(default = "default_retry_budget_secs")]
    pub retry_budget_secs: u64,
    /// Record per-call metadata in the ring buffer (default true).
    #[serde(default = "default_true")]
    pub log_requests: bool,
    /// Also store the request message contents in log entries. Default
    /// false — message bodies may contain private data.
    #[serde(default)]
    pub log_bodies: bool,
}

/// Default overall retry-chain budget: 3 minutes. Generous for one
/// slow-but-alive provider, far below the unbounded product of
/// per-layer timeouts it replaces.
pub const DEFAULT_RETRY_BUDGET_SECS: u64 = 180;

fn default_retry_budget_secs() -> u64 {
    DEFAULT_RETRY_BUDGET_SECS
}

/// True when `budget` (zero = disabled) has been spent since `start`.
/// Shared by the proxy retry loops and the combo member walk so the
/// whole chain answers to one clock.
pub(crate) fn retry_budget_spent(start: Instant, budget: Duration) -> bool {
    !budget.is_zero() && start.elapsed() >= budget
}

fn default_true() -> bool {
    true
}
fn default_retries() -> u32 {
    3
}
fn default_backoff_ms() -> u64 {
    500
}

/// Provider ids backed by a subscription/OAuth account rather than a
/// metered API key. These accounts are the ones a provider can
/// rate-limit or disable for bursty automated use, so they get the
/// conservative pacing defaults below; API-key providers (pay-per-call,
/// provider-enforced quotas) stay unthrottled by default.
pub const SUBSCRIPTION_PROVIDERS: &[&str] = &[
    "antigravity",
    "gemini-oauth",
    "claude-oauth",
    "codex-oauth",
];

/// Default minimum interval between calls to one subscription
/// account: ~2.5 calls/sec sustained — fast enough that a single
/// interactive turn never notices, slow enough that group turns,
/// subagents and routines sharing the account don't burst it.
pub const DEFAULT_SUBSCRIPTION_INTERVAL_MS: u64 = 400;

/// Default cap on simultaneous in-flight calls to one subscription
/// account. Three concurrent streams is a generous interactive load;
/// the cap exists so a wide fan-out (group + subagents + routines)
/// queues at ONE choke point instead of bursting the account.
pub const DEFAULT_SUBSCRIPTION_MAX_IN_FLIGHT: u32 = 3;

fn is_subscription_provider(provider_id: &str) -> bool {
    SUBSCRIPTION_PROVIDERS.contains(&provider_id)
}

impl Default for ProxyConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_retries: default_retries(),
            base_backoff_ms: default_backoff_ms(),
            min_interval_ms: HashMap::new(),
            max_in_flight: HashMap::new(),
            retry_budget_secs: default_retry_budget_secs(),
            log_requests: true,
            log_bodies: false,
        }
    }
}

impl ProxyConfig {
    /// Load from `$BOOM_HOME/proxy.json` (`~/.boom/proxy.json` fallback).
    /// Any failure (missing file, invalid JSON) yields the default.
    pub fn load() -> Self {
        let path = proxy_config_path();
        std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// Minimum interval for a provider id: the explicit config entry
    /// when present, else the class default (subscription/OAuth →
    /// 400ms, API-key → 0 = unthrottled).
    pub fn interval_for(&self, provider_id: &str) -> Duration {
        if let Some(ms) = self.min_interval_ms.get(provider_id) {
            return Duration::from_millis(*ms);
        }
        if is_subscription_provider(provider_id) {
            return Duration::from_millis(DEFAULT_SUBSCRIPTION_INTERVAL_MS);
        }
        Duration::ZERO
    }

    /// In-flight cap for a provider id: explicit config entry when
    /// present, else the class default (subscription/OAuth → 3,
    /// API-key → 0 = unlimited).
    pub fn max_in_flight_for(&self, provider_id: &str) -> u32 {
        if let Some(n) = self.max_in_flight.get(provider_id) {
            return *n;
        }
        if is_subscription_provider(provider_id) {
            return DEFAULT_SUBSCRIPTION_MAX_IN_FLIGHT;
        }
        0
    }
}

/// Resolve `$BOOM_HOME/proxy.json`, falling back to `~/.boom/proxy.json`.
pub fn proxy_config_path() -> std::path::PathBuf {
    let base = std::env::var("BOOM_HOME")
        .ok()
        .map(std::path::PathBuf::from)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    // When BOOM_HOME is set we use it directly; otherwise it is the home
    // dir and we need the `.boom` subfolder.
    let dir = if std::env::var("BOOM_HOME").is_ok() {
        base
    } else {
        base.join(".boom")
    };
    dir.join("proxy.json")
}

// ---------------------------------------------------------------------------
// Stats + logs (shared state)
// ---------------------------------------------------------------------------

/// Aggregate counters for one provider.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProviderStats {
    pub calls: u64,
    pub errors: u64,
    #[serde(default)]
    pub total_latency_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default)]
    pub last_call_ts: u64,
    /// Epoch secs of the most recent FAILED call (0 = never failed).
    /// Paired with `last_ok_ts` this lets a reader tell "the last call
    /// failed" apart from "failed once, long ago" — `last_error` alone
    /// is never cleared by a later success.
    #[serde(default)]
    pub last_error_ts: u64,
    /// Epoch secs of the most recent SUCCESSFUL call (0 = never).
    #[serde(default)]
    pub last_ok_ts: u64,
    /// Calls refused BEFORE dialling because plan-usage signals said
    /// the provider/model was already quota-exhausted.
    #[serde(default)]
    pub quota_skips: u64,
    /// True while any combo member of this provider is parked
    /// (hard-dead). Derived at snapshot time, not stored.
    #[serde(default)]
    pub parked: bool,
}

/// One recorded proxy call. Never contains API keys; message bodies only
/// when the config enables `log_bodies`.
#[derive(Debug, Clone, Serialize)]
pub struct LogEntry {
    pub ts: u64,
    pub provider: String,
    pub model: String,
    pub messages: usize,
    pub streaming: bool,
    pub latency_ms: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub attempts: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bodies: Option<Vec<String>>,
}

/// Bounded ring buffer + per-provider stats + rate-limiter clocks.
///
/// The aggregate parts (`inner`) are shared across all `wrap()` calls in
/// the process, so stats accumulate across turns even though the server
/// builds a fresh client per turn. The `config` is reloaded on every
/// `wrap()`, so `$BOOM_HOME/proxy.json` edits take effect without restart.
pub struct SharedState {
    pub config: ProxyConfig,
    inner: Arc<SharedInner>,
}

#[derive(Default)]
struct SharedInner {
    stats: std::sync::Mutex<HashMap<String, ProviderStats>>,
    logs: std::sync::Mutex<VecDeque<LogEntry>>,
    rate: std::sync::Mutex<ProxyRateState>,
    /// Per-provider in-flight semaphores, created lazily with the
    /// limit from the first config that asks (config reloads do not
    /// resize an existing semaphore — a restart applies new limits).
    in_flight: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
}

const LOG_CAP: usize = 200;

/// Recover a poisoned [`std::sync::Mutex`] instead of cascading the panic.
///
/// A thread that panics while holding one of these locks must not take down
/// every later request. Stats/logs/rate state is observability data, so we
/// reclaim the (possibly partially updated) guard via
/// [`std::sync::PoisonError::into_inner`]. Behaviour is unchanged when the
/// lock is not poisoned.
fn mutex_recover<'a, T>(m: &'a std::sync::Mutex<T>) -> std::sync::MutexGuard<'a, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Same recovery for the process-global [`RwLock`] registry (read side).
fn rw_read_recover<T>(m: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    m.read().unwrap_or_else(|e| e.into_inner())
}

/// Same recovery for the process-global [`RwLock`] registry (write side).
fn rw_write_recover<T>(m: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    m.write().unwrap_or_else(|e| e.into_inner())
}

impl SharedState {
    fn new(config: ProxyConfig, inner: Arc<SharedInner>) -> Self {
        Self { config, inner }
    }

    fn record(&self, entry: LogEntry) {
        {
            let mut stats = mutex_recover(&self.inner.stats);
            let s = stats.entry(entry.provider.clone()).or_default();
            s.calls += 1;
            s.total_latency_ms = s.total_latency_ms.saturating_add(entry.latency_ms);
            s.last_call_ts = entry.ts;
            if entry.ok {
                s.last_ok_ts = entry.ts;
            } else {
                s.errors += 1;
                s.last_error = entry.error.clone();
                s.last_error_ts = entry.ts;
            }
        }
        if self.config.log_requests {
            let mut logs = mutex_recover(&self.inner.logs);
            if logs.len() >= LOG_CAP {
                logs.pop_front();
            }
            logs.push_back(entry);
        }
    }

    /// Snapshot of per-provider stats for `GET /api/proxy/stats`.
    pub fn stats_snapshot(&self) -> HashMap<String, ProviderStats> {
        let mut map = mutex_recover(&self.inner.stats).clone();
        let parked = crate::proxy::combo_client::parked_providers();
        if !parked.is_empty() {
            for (id, s) in map.iter_mut() {
                if parked.iter().any(|p| p == id) {
                    s.parked = true;
                }
            }
            for p in parked {
                map.entry(p).or_default().parked = true;
            }
        }
        map
    }

    /// Record a call refused by the quota gate (no dial happened):
    /// bumps `quota_skips` and appends an attempts=0 log entry.
    fn record_quota_skip(&self, provider: &str, model: &str, detail: &str) {
        {
            let mut stats = mutex_recover(&self.inner.stats);
            let s = stats.entry(provider.to_string()).or_default();
            s.quota_skips += 1;
            s.errors += 1;
            s.last_call_ts = now_epoch_secs();
            s.last_error_ts = s.last_call_ts;
            s.last_error = Some(detail.to_string());
        }
        if self.config.log_requests {
            let mut logs = mutex_recover(&self.inner.logs);
            if logs.len() >= LOG_CAP {
                logs.pop_front();
            }
            logs.push_back(LogEntry {
                ts: now_epoch_secs(),
                provider: provider.to_string(),
                model: model.to_string(),
                messages: 0,
                streaming: false,
                latency_ms: 0,
                ok: false,
                error: Some(detail.to_string()),
                attempts: 0,
                bodies: None,
            });
        }
    }

    /// Newest-first log entries for `GET /api/proxy/logs`.
    pub fn logs_snapshot(&self, limit: usize) -> Vec<LogEntry> {
        let logs = mutex_recover(&self.inner.logs);
        logs.iter().rev().take(limit).cloned().collect()
    }

    fn rate_limit(&self, provider_id: &str) -> Option<Duration> {
        let interval = self.config.interval_for(provider_id);
        if interval.is_zero() {
            return None;
        }
        let mut rate = mutex_recover(&self.inner.rate);
        rate_wait(&mut rate, provider_id, interval)
    }

    /// Acquire one in-flight slot for a provider (None = uncapped).
    /// The permit is held by the caller for the whole call, so every
    /// path into the provider — turns, group turns, subagents,
    /// routines — queues at this one choke point per account.
    async fn acquire_in_flight(
        &self,
        provider_id: &str,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let limit = self.config.max_in_flight_for(provider_id);
        if limit == 0 {
            return None;
        }
        let sem = {
            let mut map = mutex_recover(&self.inner.in_flight);
            map.entry(provider_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(limit as usize)))
                .clone()
        };
        sem.acquire_owned().await.ok()
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Scrub anything key-like out of a string before it reaches logs/stats.
/// Provider errors already redact keys, but this is a second line of
/// defence for anything unexpected.
fn scrub_secrets(s: &str) -> String {
    // Redact `sk-...` style tokens and `key=...` query fragments.
    let mut out = s.to_string();
    for prefix in ["sk-", "sk-ant-", "xai-"] {
        let mut search_from = 0;
        while let Some(pos) = out[search_from..].find(prefix) {
            let start = search_from + pos;
            let end = out[start..]
                .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '&')
                .map(|e| start + e)
                .unwrap_or(out.len());
            out.replace_range(start..end, &format!("{prefix}[redacted]"));
            search_from = start + prefix.len() + "[redacted]".len();
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Global slot: the most recently wrapped client publishes its state here so
// the /api/proxy/* routes can read it without AppState changes.
// ---------------------------------------------------------------------------

static CURRENT: LazyLock<RwLock<Option<Arc<SharedState>>>> =
    LazyLock::new(|| RwLock::new(None));

/// Shared state of the most recently wrapped client, if any.
pub fn current_state() -> Option<Arc<SharedState>> {
    rw_read_recover(&CURRENT).clone()
}

// ---------------------------------------------------------------------------
// ProxyClient
// ---------------------------------------------------------------------------

/// A [`LlmClient`] that routes every call through the boom_proxy
/// middleware (logging, retry, rate limiting) before delegating to the
/// wrapped provider client.
pub struct ProxyClient {
    inner: Box<dyn LlmClient>,
    provider_id: &'static str,
    state: Arc<SharedState>,
}

impl ProxyClient {
    fn log_call(
        &self,
        req: &ChatRequest,
        streaming: bool,
        latency: Duration,
        attempts: u32,
        result: &Result<ChatResponse, ProviderError>,
    ) {
        let (ok, error) = match result {
            Ok(_) => (true, None),
            Err(e) => (false, Some(scrub_secrets(&e.to_string()))),
        };
        let bodies = if self.state.config.log_bodies {
            Some(
                req.messages
                    .iter()
                    .map(|m| format!("{:?}: {}", m.role, middleware::trunc_chars(&m.content, 500)))
                    .collect(),
            )
        } else {
            None
        };
        self.state.record(LogEntry {
            ts: now_epoch_secs(),
            provider: self.provider_id.to_string(),
            model: req.model.clone(),
            messages: req.messages.len(),
            streaming,
            latency_ms: latency.as_millis().min(u128::from(u64::MAX)) as u64,
            ok,
            error,
            attempts,
            bodies,
        });
    }

    /// Quota gate: when plan-usage signals already know this
    /// provider/model is exhausted, refuse BEFORE dialling and count
    /// the skip. Returns the error to surface (a 429 carrying the
    /// reset as `retry_after`) or None to proceed.
    fn quota_gate(&self, req: &ChatRequest) -> Option<ProviderError> {
        let block = crate::providers::plan_usage::quota_block(self.provider_id, &req.model)?;
        let now = chrono::Utc::now().timestamp();
        let retry_after = block
            .resets_at
            .map(|r| r.saturating_sub(now).max(0) as u64)
            .map(Duration::from_secs);
        let detail = format!(
            "quota-exhausted (skipped before calling): {} — {}",
            self.provider_id, block.detail
        );
        self.state
            .record_quota_skip(self.provider_id, &req.model, &detail);
        Some(ProviderError::Api {
            status: 429,
            message: detail,
            retry_after,
        })
    }

    /// Delay before the next retry: exponential backoff with jitter,
    /// floored by the provider's own `Retry-After` when it sent one.
    fn retry_delay(&self, attempt: u32, err: &ProviderError) -> Duration {
        compute_retry_delay(
            self.state.config.base_backoff_ms,
            attempt,
            err.retry_after(),
            jitter_factor(attempt),
        )
    }

    async fn call_with_retry(
        &self,
        req: &ChatRequest,
    ) -> (Result<ChatResponse, ProviderError>, u32) {
        let cfg = &self.state.config;
        // One deadline for the whole chain (item: retry budget).
        let deadline = (cfg.retry_budget_secs > 0)
            .then(|| Instant::now() + Duration::from_secs(cfg.retry_budget_secs));
        let mut attempts: u32 = 0;
        loop {
            attempts += 1;
            let attempt = self.inner.complete(req);
            let result = match deadline {
                Some(d) => {
                    let remaining = d.saturating_duration_since(Instant::now());
                    match tokio::time::timeout(remaining, attempt).await {
                        Ok(r) => r,
                        Err(_) => return (Err(ProviderError::Timeout), attempts),
                    }
                }
                None => attempt.await,
            };
            match result {
                Ok(resp) => return (Ok(resp), attempts),
                Err(e) if attempts <= cfg.max_retries && is_retryable(&e) => {
                    let delay = self.retry_delay(attempts, &e);
                    if let Some(d) = deadline {
                        if Instant::now() + delay > d {
                            // Sleeping would cross the budget — fail
                            // now with the real error instead.
                            return (Err(e), attempts);
                        }
                    }
                    tokio::time::sleep(delay).await;
                }
                Err(e) => return (Err(e), attempts),
            }
        }
    }
}

#[async_trait]
impl LlmClient for ProxyClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        let req = transform::normalize_request(req, self.inner.default_model());
        if let Some(err) = self.quota_gate(&req) {
            return Err(err);
        }
        // Held across the whole retry loop: retries don't multiply
        // the provider-visible concurrency.
        let _permit = self.state.acquire_in_flight(self.provider_id).await;
        if let Some(wait) = self.state.rate_limit(self.provider_id) {
            tokio::time::sleep(wait).await;
        }
        let started = Instant::now();
        let (result, attempts) = self.call_with_retry(&req).await;
        let latency = started.elapsed();
        self.log_call(&req, false, latency, attempts, &result);
        result
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        let req = transform::normalize_request(req, self.inner.default_model());
        if let Some(err) = self.quota_gate(&req) {
            return Err(err);
        }
        // Acquired before the handshake and moved into the returned
        // stream: the slot is held until the stream is dropped.
        let permit = self.state.acquire_in_flight(self.provider_id).await;
        if let Some(wait) = self.state.rate_limit(self.provider_id) {
            tokio::time::sleep(wait).await;
        }
        let started = Instant::now();
        // Retry only the handshake: once the stream is open, mid-stream
        // failures belong to the consumer, not the proxy.
        let cfg = &self.state.config;
        let deadline = (cfg.retry_budget_secs > 0)
            .then(|| Instant::now() + Duration::from_secs(cfg.retry_budget_secs));
        let mut attempts: u32 = 0;
        let stream = loop {
            attempts += 1;
            let attempt = self.inner.stream(&req);
            let result = match deadline {
                Some(d) => {
                    let remaining = d.saturating_duration_since(Instant::now());
                    match tokio::time::timeout(remaining, attempt).await {
                        Ok(r) => r,
                        Err(_) => break Err(ProviderError::Timeout),
                    }
                }
                None => attempt.await,
            };
            match result {
                Ok(s) => break Ok(s),
                Err(e) if attempts <= cfg.max_retries && is_retryable(&e) => {
                    let delay = self.retry_delay(attempts, &e);
                    if let Some(d) = deadline {
                        if Instant::now() + delay > d {
                            break Err(e);
                        }
                    }
                    tokio::time::sleep(delay).await;
                }
                Err(e) => break Err(e),
            }
        };
        let latency = started.elapsed();
        // Adapt the stream result into a ChatResponse-shaped outcome for logging.
        let logged: Result<ChatResponse, ProviderError> = match &stream {
            Ok(_) => Ok(ChatResponse::default()),
            Err(e) => Err(ProviderError::StreamError(scrub_secrets(&e.to_string()))),
        };
        self.log_call(&req, true, latency, attempts, &logged);
        match (stream, permit) {
            (Ok(s), Some(permit)) => {
                use futures_util::StreamExt as _;
                let held = futures_util::stream::unfold(
                    (s, permit),
                    |(mut s, permit)| async move {
                        match s.next().await {
                            Some(item) => Some((item, (s, permit))),
                            None => None,
                        }
                    },
                );
                Ok(Box::pin(held) as EventStream)
            }
            (other, _) => other,
        }
    }

    fn provider_id(&self) -> &'static str {
        self.provider_id
    }

    fn default_model(&self) -> &str {
        self.inner.default_model()
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Wrap a provider client with the boom_proxy middleware.
///
/// When the proxy config is disabled, the inner client is returned
/// unwrapped. Otherwise the wrapped client registers its shared state in
/// the process-global slot read by `GET /api/proxy/stats` and
/// `GET /api/proxy/logs`. Stats, logs and rate-limiter clocks are shared
/// across all `wrap()` calls in the process (so they accumulate over
/// turns); the config is reloaded on every call.
pub fn wrap(inner: Box<dyn LlmClient>) -> Box<dyn LlmClient> {
    let config = ProxyConfig::load();
    if !config.enabled {
        return inner;
    }
    let provider_id = inner.provider_id();
    let state = {
        let mut guard = rw_write_recover(&CURRENT);
        let shared = guard
            .as_ref()
            .map(|s| s.inner.clone())
            .unwrap_or_default();
        let state = Arc::new(SharedState::new(config, shared));
        *guard = Some(state.clone());
        state
    };
    Box::new(ProxyClient {
        inner,
        provider_id,
        state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{Message, Role};

    struct ScriptClient {
        failures: std::sync::Mutex<u32>,
        content: String,
    }

    impl ScriptClient {
        fn new(failures: u32, content: &str) -> Self {
            Self {
                failures: std::sync::Mutex::new(failures),
                content: content.to_string(),
            }
        }
    }

    #[async_trait]
    impl LlmClient for ScriptClient {
        async fn complete(
            &self,
            _req: &ChatRequest,
        ) -> Result<ChatResponse, ProviderError> {
            let mut f = self.failures.lock().unwrap();
            if *f > 0 {
                *f -= 1;
                return Err(ProviderError::Timeout);
            }
            Ok(ChatResponse {
                content: self.content.clone(),
                ..ChatResponse::default()
            })
        }

        async fn stream(
            &self,
            _req: &ChatRequest,
        ) -> Result<EventStream, ProviderError> {
            Ok(Box::pin(futures_util::stream::empty()))
        }

        fn provider_id(&self) -> &'static str {
            "test-proxy"
        }

        fn default_model(&self) -> &str {
            "test-model"
        }
    }

    fn req() -> ChatRequest {
        ChatRequest::new("", vec![Message::new(Role::User, "hi")])
    }

    fn wrap_with(config: ProxyConfig, inner: Box<dyn LlmClient>) -> ProxyClient {
        let provider_id = inner.provider_id();
        let state = Arc::new(SharedState::new(config, Arc::new(SharedInner::default())));
        ProxyClient {
            inner,
            provider_id,
            state,
        }
    }

    #[tokio::test]
    async fn retry_succeeds_after_transient_failures() {
        let client = wrap_with(
            ProxyConfig {
                max_retries: 3,
                base_backoff_ms: 1,
                ..ProxyConfig::default()
            },
            Box::new(ScriptClient::new(2, "recovered")),
        );
        let resp = client.complete(&req()).await.unwrap();
        assert_eq!(resp.content, "recovered");
        let stats = client.state.stats_snapshot();
        assert_eq!(stats["test-proxy"].calls, 1);
        assert_eq!(stats["test-proxy"].errors, 0);
    }

    #[tokio::test]
    async fn retry_gives_up_after_max_retries() {
        let client = wrap_with(
            ProxyConfig {
                max_retries: 2,
                base_backoff_ms: 1,
                ..ProxyConfig::default()
            },
            Box::new(ScriptClient::new(99, "never")),
        );
        let err = client.complete(&req()).await.unwrap_err();
        assert!(matches!(err, ProviderError::Timeout));
        let stats = client.state.stats_snapshot();
        assert_eq!(stats["test-proxy"].calls, 1);
        assert_eq!(stats["test-proxy"].errors, 1);
        assert!(stats["test-proxy"].last_error.is_some());
    }

    #[test]
    fn stats_track_last_error_and_last_ok_timestamps() {
        // The desktop's realtime provider-health reader decides
        // "failing" as last_error_ts >= last_ok_ts; pin that contract.
        let state = SharedState::new(
            ProxyConfig::default(),
            Arc::new(SharedInner::default()),
        );
        let entry = |ts: u64, ok: bool| LogEntry {
            ts,
            provider: "p".to_string(),
            model: "m".to_string(),
            messages: 1,
            streaming: false,
            latency_ms: 5,
            ok,
            error: if ok { None } else { Some("HTTP 401".to_string()) },
            attempts: 1,
            bodies: None,
        };
        state.record(entry(100, false));
        let s = state.stats_snapshot();
        assert_eq!(s["p"].last_error_ts, 100);
        assert_eq!(s["p"].last_ok_ts, 0);
        // A later success must NOT clear last_error, only outrank it.
        state.record(entry(150, true));
        let s = state.stats_snapshot();
        assert_eq!(s["p"].last_error_ts, 100);
        assert_eq!(s["p"].last_ok_ts, 150);
        assert!(s["p"].last_error.is_some());
        // A quota skip counts as a fresh failure.
        state.record_quota_skip("p", "m", "quota exhausted");
        let s = state.stats_snapshot();
        assert!(s["p"].last_error_ts >= s["p"].last_ok_ts);
        assert_eq!(s["p"].quota_skips, 1);
    }

    #[tokio::test]
    async fn non_retryable_errors_return_immediately() {
        struct BadKey;
        #[async_trait]
        impl LlmClient for BadKey {
            async fn complete(
                &self,
                _req: &ChatRequest,
            ) -> Result<ChatResponse, ProviderError> {
                Err(ProviderError::Api {
                    retry_after: None,
                    status: 401,
                    message: "bad key".into(),
                })
            }
            async fn stream(
                &self,
                _req: &ChatRequest,
            ) -> Result<EventStream, ProviderError> {
                unreachable!()
            }
            fn provider_id(&self) -> &'static str {
                "test-proxy"
            }
            fn default_model(&self) -> &str {
                "m"
            }
        }
        let client = wrap_with(
            ProxyConfig {
                max_retries: 5,
                base_backoff_ms: 1,
                ..ProxyConfig::default()
            },
            Box::new(BadKey),
        );
        let started = Instant::now();
        let err = client.complete(&req()).await.unwrap_err();
        assert!(matches!(err, ProviderError::Api { status: 401, .. }));
        // No retries → returns fast (well under the backoff schedule).
        assert!(started.elapsed() < Duration::from_millis(500));
    }

    #[tokio::test]
    async fn retry_waits_for_retry_after_floor() {
        // Client fails once with a 429 carrying Retry-After: 60ms,
        // then succeeds. Base backoff is 1ms, so without honouring
        // the header the call would return in ~1ms.
        struct RateLimitedOnce {
            failed: std::sync::Mutex<bool>,
        }
        #[async_trait]
        impl LlmClient for RateLimitedOnce {
            async fn complete(
                &self,
                _req: &ChatRequest,
            ) -> Result<ChatResponse, ProviderError> {
                let mut f = self.failed.lock().unwrap();
                if !*f {
                    *f = true;
                    return Err(ProviderError::Api {
                        status: 429,
                        message: "slow down".into(),
                        retry_after: Some(Duration::from_millis(60)),
                    });
                }
                Ok(ChatResponse {
                    content: "ok".into(),
                    ..ChatResponse::default()
                })
            }
            async fn stream(
                &self,
                _req: &ChatRequest,
            ) -> Result<EventStream, ProviderError> {
                Ok(Box::pin(futures_util::stream::empty()))
            }
            fn provider_id(&self) -> &'static str {
                "test-proxy"
            }
            fn default_model(&self) -> &str {
                "m"
            }
        }
        let client = wrap_with(
            ProxyConfig {
                max_retries: 3,
                base_backoff_ms: 1,
                ..ProxyConfig::default()
            },
            Box::new(RateLimitedOnce {
                failed: std::sync::Mutex::new(false),
            }),
        );
        let started = Instant::now();
        let resp = client.complete(&req()).await.unwrap();
        assert_eq!(resp.content, "ok");
        assert!(
            started.elapsed() >= Duration::from_millis(50),
            "retry ignored the Retry-After floor: {:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn retry_budget_blocks_sleep_that_would_cross_deadline() {
        // Backoff is 60s but the budget is 1s: the chain must fail
        // fast with the real error instead of sleeping past budget.
        let client = wrap_with(
            ProxyConfig {
                max_retries: 5,
                base_backoff_ms: 60_000,
                retry_budget_secs: 1,
                ..ProxyConfig::default()
            },
            Box::new(ScriptClient::new(99, "never")),
        );
        let started = Instant::now();
        let err = client.complete(&req()).await.unwrap_err();
        assert!(matches!(err, ProviderError::Timeout));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "budget ignored: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn retry_budget_spent_helper_semantics() {
        // The shared clock for proxy retries + combo hops: spent only
        // when elapsed ≥ budget; a zero budget disables the cap.
        assert!(retry_budget_spent(
            Instant::now() - Duration::from_millis(300),
            Duration::from_millis(250)
        ));
        assert!(!retry_budget_spent(Instant::now(), Duration::from_millis(250)));
        assert!(!retry_budget_spent(
            Instant::now() - Duration::from_secs(999),
            Duration::ZERO
        ));
        assert_eq!(ProxyConfig::default().retry_budget_secs, DEFAULT_RETRY_BUDGET_SECS);
    }

    #[tokio::test]
    async fn normalize_fills_empty_model() {
        let client = wrap_with(
            ProxyConfig::default(),
            Box::new(ScriptClient::new(0, "ok")),
        );
        let resp = client.complete(&req()).await.unwrap();
        assert_eq!(resp.content, "ok");
        let logs = client.state.logs_snapshot(1);
        assert_eq!(logs[0].model, "test-model");
        assert_eq!(logs[0].messages, 1);
        assert!(logs[0].ok);
    }

    #[test]
    fn scrub_secrets_redacts_tokens() {
        let s = scrub_secrets("failed with key sk-abc123XYZ here");
        assert!(!s.contains("sk-abc123XYZ"));
        assert!(s.contains("sk-[redacted]"));
        assert_eq!(scrub_secrets("clean message"), "clean message");
    }

    #[test]
    fn config_defaults_are_sane() {
        let cfg = ProxyConfig::default();
        assert!(cfg.enabled);
        assert_eq!(cfg.max_retries, 3);
        assert!(cfg.log_requests);
        assert!(!cfg.log_bodies);
        assert_eq!(cfg.interval_for("openai"), Duration::ZERO);
    }

    #[test]
    fn pacing_defaults_split_by_provider_class() {
        let cfg = ProxyConfig::default();
        // Subscription/OAuth accounts get conservative defaults.
        assert_eq!(
            cfg.interval_for("antigravity"),
            Duration::from_millis(DEFAULT_SUBSCRIPTION_INTERVAL_MS)
        );
        assert_eq!(cfg.max_in_flight_for("claude-oauth"), DEFAULT_SUBSCRIPTION_MAX_IN_FLIGHT);
        assert_eq!(cfg.max_in_flight_for("codex-oauth"), DEFAULT_SUBSCRIPTION_MAX_IN_FLIGHT);
        assert_eq!(cfg.max_in_flight_for("gemini-oauth"), DEFAULT_SUBSCRIPTION_MAX_IN_FLIGHT);
        // API-key providers stay light.
        assert_eq!(cfg.interval_for("openai"), Duration::ZERO);
        assert_eq!(cfg.max_in_flight_for("openai"), 0);
        assert_eq!(cfg.max_in_flight_for("anthropic"), 0);
    }

    #[test]
    fn pacing_config_override_always_wins() {
        let mut cfg = ProxyConfig::default();
        cfg.min_interval_ms.insert("antigravity".to_string(), 0);
        cfg.max_in_flight.insert("antigravity".to_string(), 7);
        cfg.max_in_flight.insert("openai".to_string(), 2);
        assert_eq!(cfg.interval_for("antigravity"), Duration::ZERO);
        assert_eq!(cfg.max_in_flight_for("antigravity"), 7);
        assert_eq!(cfg.max_in_flight_for("openai"), 2);
    }

    #[tokio::test]
    async fn in_flight_semaphore_serializes_at_limit_one() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct SlowClient {
            current: Arc<AtomicUsize>,
            peak: Arc<AtomicUsize>,
        }
        #[async_trait]
        impl LlmClient for SlowClient {
            async fn complete(
                &self,
                _req: &ChatRequest,
            ) -> Result<ChatResponse, ProviderError> {
                let now = self.current.fetch_add(1, Ordering::SeqCst) + 1;
                self.peak.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(60)).await;
                self.current.fetch_sub(1, Ordering::SeqCst);
                Ok(ChatResponse {
                    content: "ok".into(),
                    ..ChatResponse::default()
                })
            }
            async fn stream(
                &self,
                _req: &ChatRequest,
            ) -> Result<EventStream, ProviderError> {
                Ok(Box::pin(futures_util::stream::empty()))
            }
            fn provider_id(&self) -> &'static str {
                "test-proxy"
            }
            fn default_model(&self) -> &str {
                "m"
            }
        }
        let current = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut cfg = ProxyConfig::default();
        cfg.max_in_flight.insert("test-proxy".to_string(), 1);
        let state = Arc::new(SharedState::new(cfg, Arc::new(SharedInner::default())));
        let mk = || ProxyClient {
            inner: Box::new(SlowClient {
                current: current.clone(),
                peak: peak.clone(),
            }),
            provider_id: "test-proxy",
            state: state.clone(),
        };
        let (c1, c2) = (mk(), mk());
        let (r1, r2) = (req(), req());
        let (a, b) = tokio::join!(c1.complete(&r1), c2.complete(&r2));
        assert!(a.is_ok() && b.is_ok());
        assert_eq!(peak.load(Ordering::SeqCst), 1, "cap of 1 must serialize concurrent calls");
    }

    #[test]
    fn proxy_config_path_respects_boom_home() {
        let dir = tempfile::tempdir().unwrap();
        let prev = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        let p = proxy_config_path();
        assert_eq!(p, dir.path().join("proxy.json"));
        match prev {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }

    #[test]
    fn invalid_config_json_falls_back_to_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("proxy.json"), "{not json").unwrap();
        let prev = std::env::var("BOOM_HOME").ok();
        std::env::set_var("BOOM_HOME", dir.path());
        let cfg = ProxyConfig::load();
        assert_eq!(cfg.max_retries, 3);
        match prev {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }

    #[tokio::test]
    async fn stats_accumulate_across_wraps_sharing_inner() {
        // Two ProxyClients sharing one SharedInner (as `wrap()` does via
        // the global slot) must accumulate stats, not reset them.
        let shared = Arc::new(SharedInner::default());
        let mk = || {
            let inner: Box<dyn LlmClient> = Box::new(ScriptClient::new(0, "ok"));
            ProxyClient {
                inner,
                provider_id: "test-proxy",
                state: Arc::new(SharedState::new(ProxyConfig::default(), shared.clone())),
            }
        };
        mk().complete(&req()).await.unwrap();
        mk().complete(&req()).await.unwrap();
        let stats = shared
            .stats
            .lock()
            .unwrap()
            .get("test-proxy")
            .cloned()
            .unwrap();
        assert_eq!(stats.calls, 2);
        assert_eq!(stats.errors, 0);
        // ... and the log ring buffer holds both entries.
        assert_eq!(shared.logs.lock().unwrap().len(), 2);
    }

    #[test]
    fn poisoned_locks_recover_without_panic() {
        // A thread that panics while holding a proxy lock must not take
        // down later requests: the recovery helpers reclaim the guard.
        let m = std::sync::Mutex::new(1u32);
        let _ = std::thread::scope(|s| {
            s.spawn(|| {
                let _g = m.lock().unwrap();
                panic!("boom");
            })
            .join()
        });
        assert!(m.is_poisoned());
        let g = mutex_recover(&m);
        assert_eq!(*g, 1);

        let rw = RwLock::new(2u32);
        let _ = std::thread::scope(|s| {
            s.spawn(|| {
                let _g = rw.write().unwrap();
                panic!("boom");
            })
            .join()
        });
        assert!(rw.is_poisoned());
        assert_eq!(*rw_read_recover(&rw), 2);
        assert_eq!(*rw_write_recover(&rw), 2);
    }
}
