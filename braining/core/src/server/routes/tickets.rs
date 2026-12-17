//! Durable ticket routes (IDEA 1 follow-up): the owner's window
//! into the ticket store — list/inspect accepted channel & routine
//! work, and act on tickets that need a human (`requeue` /
//! `discard`).
//!
//! Backing store: `crate::server::tickets` (`AppState.tickets`).
//! Responses serialize the ticket record itself. By construction a
//! ticket record holds NO credential material: channel tokens and
//! provider keys live in their own stores and are never copied into
//! a ticket — a ticket carries the work payload (inbound message /
//! composed routine prompt), its delivery reply text, and lifecycle
//! bookkeeping, all of which are the owner's own data served to the
//! owner's own UI over the token-authed local API (same auth layer
//! as every neighbouring route).

use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde_json::{json, Value};

use super::super::state::AppState;
use super::super::tickets::{TicketFilter, TicketKind, TicketState};
use super::super::ApiError;

/// Page-size bounds for `GET /api/tickets`.
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;

fn parse_state(raw: &str) -> Option<TicketState> {
    Some(match raw {
        "pending" => TicketState::Pending,
        "claimed" => TicketState::Claimed,
        "running" => TicketState::Running,
        "blocked" => TicketState::Blocked,
        "done" => TicketState::Done,
        "failed" => TicketState::Failed,
        "needs_human" => TicketState::NeedsHuman,
        _ => return None,
    })
}

fn parse_kind(raw: &str) -> Option<TicketKind> {
    Some(match raw {
        "channel_message" => TicketKind::ChannelMessage,
        "routine_schedule" => TicketKind::RoutineSchedule,
        "routine_channel" => TicketKind::RoutineChannel,
        "routine_webhook" => TicketKind::RoutineWebhook,
        "routine_email" => TicketKind::RoutineEmail,
        "routine_web_change" => TicketKind::RoutineWebChange,
        "routine_location" => TicketKind::RoutineLocation,
        "routine_test" => TicketKind::RoutineTest,
        _ => return None,
    })
}

/// `GET /api/tickets?state=&kind=&bot_id=&limit=` — newest first,
/// bounded page size (default 50, max 200).
pub async fn list_tickets(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let mut filter = TicketFilter::default();
    if let Some(raw) = params.get("state") {
        filter.state = Some(
            parse_state(raw)
                .ok_or_else(|| ApiError::bad_request(format!("unknown ticket state '{raw}'")))?,
        );
    }
    if let Some(raw) = params.get("kind") {
        filter.kind = Some(
            parse_kind(raw)
                .ok_or_else(|| ApiError::bad_request(format!("unknown ticket kind '{raw}'")))?,
        );
    }
    filter.bot_id = params.get("bot_id").cloned().filter(|s| !s.is_empty());
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_LIMIT)
        .clamp(1, MAX_LIMIT);
    let mut tickets = state.tickets.list(&filter);
    // Newest first; id breaks created_at ties deterministically.
    tickets.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
    let total = tickets.len();
    tickets.truncate(limit);
    Ok(Json(json!({
        "ok": true,
        "total": total,
        "tickets": tickets,
    })))
}

/// `GET /api/tickets/{id}` — one ticket by id.
pub async fn get_ticket(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let ticket = state
        .tickets
        .get(&id)
        .ok_or_else(|| ApiError::not_found("ticket not found"))?;
    Ok(Json(json!({ "ok": true, "ticket": ticket })))
}

/// `POST /api/tickets/{id}/requeue` — `needs_human` / `failed` →
/// `pending` with the attempt budget reset (store semantics).
pub async fn requeue_ticket(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let existing = state
        .tickets
        .get(&id)
        .ok_or_else(|| ApiError::not_found("ticket not found"))?;
    let ticket = state.tickets.requeue(&id).ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "ticket in state {:?} cannot be requeued (only needs_human or failed)",
                existing.state
            ),
        )
    })?;
    Ok(Json(json!({ "ok": true, "ticket": ticket })))
}

/// `POST /api/tickets/{id}/discard` — human gives up on the ticket:
/// → `done` with outcome note `discarded_by_human`.
pub async fn discard_ticket(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let existing = state
        .tickets
        .get(&id)
        .ok_or_else(|| ApiError::not_found("ticket not found"))?;
    let ticket = state.tickets.discard(&id).ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            format!(
                "ticket in state {:?} cannot be discarded (only needs_human or failed)",
                existing.state
            ),
        )
    })?;
    Ok(Json(json!({ "ok": true, "ticket": ticket })))
}

#[cfg(test)]
mod tests {
    use super::super::super::tickets::{NewTicket, TicketState as State2};
    use super::super::super::state::InboundMessage;
    use super::*;

    /// Hermetic test state (F3): the ticket store is IN-MEMORY —
    /// never `AppState::with_defaults()`, whose production store
    /// points at the operator's real `$DIAS_HOME/tickets.json`
    /// (the old test passed once per fresh home, failed on every
    /// re-run with leftover state, and wrote junk tickets into
    /// the real store). Same construction the channels route
    /// tests use.
    fn make_state() -> AppState {
        use super::super::super::{
            channels::{adapter::AdapterRegistry, FileChannelRegistry},
            defaults::{
                EmptyToolRegistry, GithubUpdater, MemoryStorage, NoHarness,
                StaticProviderRegistry,
            },
            state::TurnLocks,
        };
        use std::{
            collections::VecDeque,
            sync::{Arc, Mutex},
            time::Instant,
        };
        AppState {
            harness: Arc::new(NoHarness),
            tools: Arc::new(EmptyToolRegistry),
            providers: Arc::new(StaticProviderRegistry::default()),
            storage: Arc::new(MemoryStorage::new()),
            updater: Arc::new(GithubUpdater::new("test")),
            channels: Arc::new(FileChannelRegistry::with_base_dir(
                std::env::temp_dir().join("dias-tickets-route-test-nohome"),
            )),
            channel_adapters: Arc::new(AdapterRegistry::new()),
            version: "test".to_string(),
            start: Instant::now(),
            skills_dir: None,
            log: Arc::new(Mutex::new(VecDeque::new())),
            turn: Arc::new(TurnLocks::new()),
            pool: Arc::new(crate::server::turn_pool::TurnPool::new()),
            daemon_wired: false,
            api_port: 18080,
            instance_id: "test-instance".to_string(),
            mcp: dias_mcp::McpManager::new(),
            tickets: Arc::new(super::super::super::tickets::TicketStore::in_memory()),
        }
    }

    fn seed(state: &AppState, id: &str, chat: &str) -> String {
        let msg = InboundMessage {
            id: id.to_string(),
            chat_id: chat.to_string(),
            sender: Some("@an".to_string()),
            text: "hello".to_string(),
            ts: None,
            language_code: None,
            image_file_id: None,
            images: Vec::new(),
            sender_is_bot: false,
        };
        state
            .tickets
            .intake(NewTicket::channel("bot_t", "telegram", &msg))
            .ticket
            .id
    }

    async fn call(
        router: axum::Router,
        method: &str,
        uri: &str,
    ) -> (StatusCode, Value) {
        use axum::body::{to_bytes, Body};
        use axum::http::Request;
        use tower::ServiceExt;
        // Global gate (auth-tighten): the router is built with the
        // "tickets-route-test" token; send it like the desktop does.
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", "Bearer tickets-route-test")
            .body(Body::empty())
            .unwrap();
        let res = router.oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn tickets_routes_list_get_requeue_discard() {
        let state = make_state();
        let a = seed(&state, "route-1", "c1");
        let b = seed(&state, "route-2", "c2");
        // One ticket needs a human; the other stays pending.
        let _ = state.tickets.update(&a, |t| {
            t.state = State2::NeedsHuman;
            t.blocked_reason = Some("not_configured".to_string());
        });
        let router = crate::server::router_with_token(state.clone(), "tickets-route-test".into());

        let (status, v) = call(router.clone(), "GET", "/api/tickets").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["total"], json!(2));

        let (status, v) = call(router.clone(), "GET", "/api/tickets?state=needs_human").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["total"], json!(1));
        assert_eq!(v["tickets"][0]["id"], json!(a));
        assert_eq!(v["tickets"][0]["blocked_reason"], json!("not_configured"));

        let (status, _) = call(router.clone(), "GET", "/api/tickets?state=bogus").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, v) = call(router.clone(), "GET", &format!("/api/tickets/{b}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["ticket"]["id"], json!(b));

        let (status, _) = call(router.clone(), "GET", "/api/tickets/tkt_nope").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Requeue: needs_human → pending, attempts reset.
        let (status, v) = call(router.clone(), "POST", &format!("/api/tickets/{a}/requeue")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["ticket"]["state"], json!("pending"));
        assert_eq!(v["ticket"]["attempts"], json!(0));
        // Second requeue now conflicts (pending is not requeueable).
        let (status, _) = call(router.clone(), "POST", &format!("/api/tickets/{a}/requeue")).await;
        assert_eq!(status, StatusCode::CONFLICT);

        // Discard from pending is refused (F5: only
        // needs_human/failed may be discarded).
        let (status, _) = call(router.clone(), "POST", &format!("/api/tickets/{b}/discard")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        // Move b to failed, then discard: → done/discarded_by_human;
        // re-discard conflicts.
        let _ = state.tickets.update(&b, |t| {
            t.state = State2::Failed;
        });
        let (status, v) = call(router.clone(), "POST", &format!("/api/tickets/{b}/discard")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["ticket"]["state"], json!("done"));
        assert_eq!(v["ticket"]["outcome_note"], json!("discarded_by_human"));
        let (status, _) = call(router.clone(), "POST", &format!("/api/tickets/{b}/discard")).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }
}
