//! Combo client — wires the 9Router combo + account-fallback mechanisms
//! into the LIVE LLM path.
//!
//! A [`ComboClient`] is an [`LlmClient`] made of several member clients
//! (`provider/model` pairs). Every `complete`/`stream` call walks the
//! members in combo order (round-robin when configured):
//!
//! - A member in cooldown (see [`AccountCooldown`]) is skipped.
//! - A member failure is classified by
//!   [`check_fallback_error`](super::fallback::check_fallback_error):
//!   fallback-worthy errors (401/402/403/404, 429 with exponential
//!   backoff, 5xx, quota/rate-limit text) cool the member down and move
//!   to the next one; request-caused errors (400 & friends) are
//!   returned immediately — the request is at fault, not the account.
//! - A successful-but-empty completion (zero content) also falls
//!   through to the next member, like 9Router.
//! - Streaming falls back only while nothing has been emitted yet;
//!   once tokens flow, an error is propagated (tokens can't be unsent).
//!
//! The cooldown map is process-global, so a member that just failed is
//! skipped across turns, clients and bots — same as 9Router cooling an
//! account for the whole router.

use std::sync::{Arc, Mutex, OnceLock};

use futures_util::StreamExt;

use crate::providers::{
    ChatRequest, ChatResponse, EventStream, LlmClient, ProviderError,
};

use super::combo::{ordered_members, Combo, ComboMember};
use super::fallback::AccountCooldown;

/// Process-global cooldown state shared by every combo client.
pub fn shared_cooldown() -> Arc<Mutex<AccountCooldown>> {
    static CD: OnceLock<Arc<Mutex<AccountCooldown>>> = OnceLock::new();
    CD.get_or_init(|| Arc::new(Mutex::new(AccountCooldown::new())))
        .clone()
}

/// Revive every parked (hard-dead) member of a provider. Called after
/// the owner successfully re-tests/reconnects that provider — the one
/// sanctioned way back into rotation for a parked member.
pub fn revive_provider(provider_id: &str) {
    if let Ok(mut cd) = shared_cooldown().lock() {
        cd.unpark_provider(provider_id);
    }
}

/// Provider ids that currently have at least one parked member.
pub fn parked_providers() -> Vec<String> {
    let arc = shared_cooldown();
    let Ok(cd) = arc.lock() else {
        return Vec::new();
    };
    let mut providers: Vec<String> = cd
        .parked_keys()
        .iter()
        .map(|k| k.split('/').next().unwrap_or(k).to_string())
        .collect();
    providers.sort();
    providers.dedup();
    providers
}

fn member_key(m: &ComboMember) -> String {
    format!("{}/{}", m.provider_id, m.model)
}

/// HTTP status used for fallback classification of a provider error.
fn error_status(e: &ProviderError) -> Option<u16> {
    match e {
        ProviderError::Api { status, .. } => Some(*status),
        ProviderError::Http(re) => re.status().map(|s| s.as_u16()),
        // A missing key is an account problem, like 9Router's
        // "no credentials" — cool the member and try the next one.
        ProviderError::MissingKey(_) => Some(401),
        ProviderError::UnknownProvider(_) => Some(404),
        _ => None,
    }
}

fn is_zero_content(resp: &ChatResponse) -> bool {
    resp.content.trim().is_empty() && resp.tool_calls.is_empty()
}

/// True when a streamed JSON event carries user-visible progress
/// (token / reasoning / tool calls) rather than a lone terminal `done`.
fn is_content_event(json: &str) -> bool {
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => matches!(
            v.get("type").and_then(|t| t.as_str()),
            Some("token") | Some("reasoning") | Some("tool_calls")
        ),
        // Unparseable events are forwarded as-is; count them as content
        // so a fallback never swallows real output.
        Err(_) => true,
    }
}

/// An [`LlmClient`] that falls back across combo members.
pub struct ComboClient {
    shared: Arc<ComboShared>,
    first_model: String,
}

impl ComboClient {
    pub fn new(combo: Combo, members: Vec<(ComboMember, Arc<dyn LlmClient>)>) -> Self {
        let first_model = members
            .first()
            .map(|(m, _)| m.model.clone())
            .unwrap_or_default();
        Self {
            shared: Arc::new(ComboShared {
                combo,
                members,
                cooldown: shared_cooldown(),
            }),
            first_model,
        }
    }
}

#[async_trait::async_trait]
impl LlmClient for ComboClient {
    async fn complete(&self, req: &ChatRequest) -> Result<ChatResponse, ProviderError> {
        // One hop budget shared with the proxy layer: member hops
        // stop starting once the overall retry budget is spent.
        let started = std::time::Instant::now();
        let budget =
            std::time::Duration::from_secs(super::DEFAULT_RETRY_BUDGET_SECS);
        let mut last_err: Option<ProviderError> = None;
        let mut last_empty: Option<ChatResponse> = None;
        for idx in self.shared.order() {
            if super::retry_budget_spent(started, budget) {
                break;
            }
            let (member, client) = &self.shared.members[idx];
            if self.shared.is_cooled(member) {
                continue;
            }
            if self.shared.quota_block(member).is_some() {
                // Known-exhausted from plan-usage signals — don't burn
                // a call (or mis-cool the member via the proxy gate).
                continue;
            }
            let mut mreq = req.clone();
            mreq.model = member.model.clone();
            match client.complete(&mreq).await {
                Ok(resp) => {
                    if is_zero_content(&resp) {
                        // 200 but nothing usable — try the next member
                        // (9Router zero-content rule). Keep the response
                        // in case every member comes back empty.
                        last_empty = Some(resp);
                        continue;
                    }
                    self.shared.record_success(member);
                    return Ok(resp);
                }
                Err(e) => {
                    if self.shared.record_failure(member, &e) {
                        last_err = Some(e);
                        continue;
                    }
                    return Err(e);
                }
            }
        }
        if let Some(resp) = last_empty {
            return Ok(resp);
        }
        Err(self.shared.exhausted_error(last_err))
    }

    async fn stream(&self, req: &ChatRequest) -> Result<EventStream, ProviderError> {
        struct State {
            client: Arc<ComboShared>,
            req: ChatRequest,
            order: Vec<usize>,
            pos: usize,
            current: Option<EventStream>,
            current_member: Option<ComboMember>,
            emitted: bool,
            last_err: Option<ProviderError>,
            done: bool,
            started: std::time::Instant,
        }

        // The unfold state must own the member list (the returned stream
        // is 'static), so it holds an Arc of the client's innards.
        let state = State {
            order: self.shared.order(),
            client: self.shared.clone(),
            req: req.clone(),
            pos: 0,
            current: None,
            current_member: None,
            emitted: false,
            last_err: None,
            done: false,
            started: std::time::Instant::now(),
        };

        let stream = futures_util::stream::unfold(state, |mut st: State| async move {
            if st.done {
                return None;
            }
            loop {
                // Start the next member when no stream is active.
                if st.current.is_none() {
                    let mut started = false;
                    while st.pos < st.order.len() {
                        if super::retry_budget_spent(
                            st.started,
                            std::time::Duration::from_secs(
                                super::DEFAULT_RETRY_BUDGET_SECS,
                            ),
                        ) {
                            break;
                        }
                        let idx = st.order[st.pos];
                        st.pos += 1;
                        let (member, mc) = &st.client.members[idx];
                        if st.client.is_cooled(member) {
                            continue;
                        }
                        if st.client.quota_block(member).is_some() {
                            continue;
                        }
                        let mut mreq = st.req.clone();
                        mreq.model = member.model.clone();
                        match mc.stream(&mreq).await {
                            Ok(s) => {
                                st.current = Some(s);
                                st.current_member = Some(member.clone());
                                st.emitted = false;
                                started = true;
                                break;
                            }
                            Err(e) => {
                                if st.client.record_failure(member, &e) {
                                    st.last_err = Some(e);
                                    continue;
                                }
                                st.done = true;
                                return Some((Err(e), st));
                            }
                        }
                    }
                    if !started {
                        st.done = true;
                        let err = st.client.exhausted_error(st.last_err.take());
                        return Some((Err(err), st));
                    }
                }

                // Pump the active member stream.
                let cur = st.current.as_mut().expect("current stream set");
                match cur.next().await {
                    Some(Ok(json)) => {
                        if is_content_event(&json) {
                            st.emitted = true;
                        }
                        return Some((Ok(json), st));
                    }
                    Some(Err(e)) => {
                        let member = st.current_member.clone();
                        st.current = None;
                        st.current_member = None;
                        if st.emitted {
                            // Tokens already reached the user — the
                            // error must surface, no silent restart.
                            st.done = true;
                            return Some((Err(e), st));
                        }
                        match member {
                            Some(m) if st.client.record_failure(&m, &e) => {
                                st.last_err = Some(e);
                                continue;
                            }
                            _ => {
                                st.done = true;
                                return Some((Err(e), st));
                            }
                        }
                    }
                    None => {
                        if let Some(m) = &st.current_member {
                            st.client.record_success(m);
                        }
                        st.done = true;
                        return None;
                    }
                }
            }
        });
        Ok(Box::pin(stream))
    }

    fn provider_id(&self) -> &'static str {
        "combo"
    }

    fn default_model(&self) -> &str {
        &self.first_model
    }
}

/// The shareable innards of a [`ComboClient`] (the stream state owns an
/// `Arc` of this because the returned stream must be `'static`).
struct ComboShared {
    combo: Combo,
    members: Vec<(ComboMember, Arc<dyn LlmClient>)>,
    cooldown: Arc<Mutex<AccountCooldown>>,
}

impl ComboShared {
    fn order(&self) -> Vec<usize> {
        ordered_members(&self.combo)
            .iter()
            .filter_map(|m| {
                self.members
                    .iter()
                    .position(|(mm, _)| mm.provider_id == m.provider_id && mm.model == m.model)
            })
            .collect()
    }

    fn is_cooled(&self, m: &ComboMember) -> bool {
        self.cooldown
            .lock()
            .map(|cd| cd.is_cooled(&member_key(m)))
            .unwrap_or(false)
    }

    /// Plan-usage quota block for this member, if signals say its
    /// provider/model is already exhausted.
    fn quota_block(
        &self,
        m: &ComboMember,
    ) -> Option<crate::providers::plan_usage::QuotaBlock> {
        crate::providers::plan_usage::quota_block(&m.provider_id, &m.model)
    }

    fn record_failure(&self, m: &ComboMember, e: &ProviderError) -> bool {
        self.cooldown
            .lock()
            .map(|mut cd| {
                cd.record_failure(&member_key(m), error_status(e), &e.to_string())
                    .should_fallback
            })
            .unwrap_or(true)
    }

    fn record_success(&self, m: &ComboMember) {
        if let Ok(mut cd) = self.cooldown.lock() {
            cd.record_success(&member_key(m));
        }
    }

    fn exhausted_error(&self, last: Option<ProviderError>) -> ProviderError {
        if last.is_none() {
            // Nothing was even attempted: if any member is parked, say
            // so plainly — a timed-cooldown message would send the
            // owner waiting for a recovery that never comes on its own.
            let parked_here: Vec<String> = self
                .cooldown
                .lock()
                .map(|cd| {
                    cd.parked_keys()
                        .into_iter()
                        .filter(|k| {
                            self.members
                                .iter()
                                .any(|(m, _)| &member_key(m) == k)
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !parked_here.is_empty() {
                return ProviderError::Api {
                    retry_after: None,
                    status: 403,
                    message: format!(
                        "combo '{}': member(s) {} parked — provider account disabled; \
                         test/reconnect the provider in Settings → Providers to revive",
                        self.combo.name,
                        parked_here.join(", ")
                    ),
                };
            }
            // Every member skipped and at least one is quota-blocked:
            // fail with the EARLIEST reset time instead of a generic
            // "in cooldown" shrug.
            let quota_blocks: Vec<crate::providers::plan_usage::QuotaBlock> = self
                .members
                .iter()
                .filter_map(|(m, _)| self.quota_block(m))
                .collect();
            if !quota_blocks.is_empty() {
                let earliest = quota_blocks.iter().filter_map(|b| b.resets_at).min();
                let (when, retry_after) = match earliest {
                    Some(ts) => {
                        let dt = chrono::DateTime::from_timestamp(ts, 0)
                            .map(|d| d.to_rfc3339())
                            .unwrap_or_else(|| ts.to_string());
                        let now = chrono::Utc::now().timestamp();
                        (
                            format!("; earliest quota reset at {dt}"),
                            Some(std::time::Duration::from_secs(
                                ts.saturating_sub(now).max(0) as u64,
                            )),
                        )
                    }
                    None => ("; reset time not reported by provider".to_string(), None),
                };
                return ProviderError::Api {
                    status: 429,
                    message: format!(
                        "combo '{}': every member is quota-exhausted{}",
                        self.combo.name, when
                    ),
                    retry_after,
                };
            }
        }
        last.unwrap_or_else(|| {
            ProviderError::MissingKey(format!(
                "combo '{}': every member is in cooldown or unconfigured",
                self.combo.name
            ))
        })
    }
}
