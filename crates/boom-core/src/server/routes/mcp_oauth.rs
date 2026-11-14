//! MCP OAuth connect flow (hosted remote servers).
//!
//! ```text
//! GET  /api/mcp/oauth/url?server=<name>     → {ok, url}   (vendor authorize URL)
//! GET  /api/mcp/oauth/callback?code&state   → HTML landing page (browser tab)
//! POST /api/mcp/oauth/client                → {ok: true} (body {server, client_id, client_secret})
//! ```
//!
//! The Connections dialog opens `url` in the system browser; the
//! vendor redirects back to `callback` on this server (built from
//! the bound port, never the Host header — the connector OAuth
//! precedent), which exchanges the code and shows a "you can close
//! this tab" page. The dialog polls `GET /api/mcp/servers` for the
//! new status. Token values never appear in responses or logs, and
//! the PKCE verifier never leaves this process: it lives only in
//! the in-memory pending-flow map below, keyed by the single-use
//! CSRF `state` (the shared `oauth_state` store, id `mcp:<server>`).

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::{Query, State},
    http::StatusCode,
    response::Html,
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use boom_mcp::oauth::{
    ClientCreds, OAuthDiscovery, Pkce,
};

use super::super::landing_page::oauth_landing_html;
use super::super::oauth_state;
use super::super::{state::AppState, ApiError, JsonBody};

/// Pending flows live at most as long as the shared state TTL.
const PENDING_TTL: Duration = Duration::from_secs(600);

struct PendingFlow {
    server: String,
    discovery: OAuthDiscovery,
    creds: ClientCreds,
    pkce: Pkce,
    redirect_uri: String,
    created: Instant,
}

static PENDING: LazyLock<Mutex<HashMap<String, PendingFlow>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn pending_insert(state: String, flow: PendingFlow) {
    let mut map = PENDING.lock().expect("mcp oauth pending lock");
    map.retain(|_, f| f.created.elapsed() < PENDING_TTL);
    map.insert(state, flow);
}

fn pending_take(state: &str) -> Option<PendingFlow> {
    let mut map = PENDING.lock().expect("mcp oauth pending lock");
    map.retain(|_, f| f.created.elapsed() < PENDING_TTL);
    map.remove(state)
}

#[derive(Deserialize)]
pub struct UrlParams {
    pub server: String,
}

fn redirect_uri(state: &AppState) -> String {
    format!(
        "http://127.0.0.1:{}/api/mcp/oauth/callback",
        state.api_port
    )
}

/// `GET /api/mcp/oauth/url?server=<name>` → `{ok, url}`.
///
/// Runs discovery, resolves the client identity (stored →
/// dynamically registered → owner must supply one), mints the
/// CSRF state and returns the vendor authorize URL for the UI to
/// open in the system browser.
pub async fn mcp_oauth_url(
    State(state): State<AppState>,
    Query(params): Query<UrlParams>,
) -> Result<Json<Value>, ApiError> {
    let name = params.server.trim().to_string();
    let cfg = state.mcp.config().await;
    let srv = cfg
        .mcp_servers
        .get(&name)
        .ok_or_else(|| ApiError::not_found(format!("unknown MCP server: {name}")))?;
    if !srv.is_remote() {
        return Err(ApiError::bad_request(format!(
            "mcp oauth: server '{name}' is not a remote server"
        )));
    }
    let resource = srv.url.clone();
    let client = boom_mcp::oauth_http_client();
    let discovery = boom_mcp::discover(&client, &resource)
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                format!("mcp oauth: could not read the sign-in metadata for '{name}': {e}"),
            )
        })?;
    let store = state.mcp.oauth_store();
    let redirect = redirect_uri(&state);
    // Client identity: reuse the stored one when present (refresh
    // the cached endpoints from this fresh discovery); otherwise
    // register dynamically when the vendor offers it.
    let creds = match store.get(&resource).and_then(|r| r.client) {
        Some(creds) => {
            let _ = store.set_client(
                &resource,
                &discovery.issuer,
                &discovery.token_endpoint,
                creds.clone(),
            );
            creds
        }
        None => match &discovery.registration_endpoint {
            Some(_) => {
                let creds = boom_mcp::register_client(&client, &discovery, &redirect)
                    .await
                    .map_err(|e| {
                        ApiError::new(
                            StatusCode::BAD_GATEWAY,
                            format!("mcp oauth: client registration with the vendor failed: {e}"),
                        )
                    })?;
                store
                    .set_client(
                        &resource,
                        &discovery.issuer,
                        &discovery.token_endpoint,
                        creds.clone(),
                    )
                    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")))?;
                creds
            }
            None => {
                // Class (b): no dynamic registration — the owner
                // registers an app with the vendor and pastes its
                // client credentials (POST /api/mcp/oauth/client).
                state
                    .mcp
                    .set_oauth_state(&name, Some(boom_mcp::ServerAuthState::NeedsClient))
                    .await;
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    format!(
                        "mcp oauth: '{name}' does not offer automatic client registration — \
                         register an app with the vendor and add its client credentials first"
                    ),
                ));
            }
        },
    };
    let state_param = oauth_state::mint(&format!("mcp:{name}"))
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e))?;
    let pkce = boom_mcp::generate_pkce().map_err(|e| {
        ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("mcp oauth: {e}"))
    })?;
    let url = boom_mcp::build_authorize_url(&discovery, &creds.client_id, &redirect, &state_param, &pkce);
    pending_insert(
        state_param,
        PendingFlow {
            server: name,
            discovery,
            creds,
            pkce,
            redirect_uri: redirect,
            created: Instant::now(),
        },
    );
    Ok(Json(json!({ "ok": true, "url": url })))
}

#[derive(Deserialize)]
pub struct CallbackParams {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

/// `GET /api/mcp/oauth/callback` — the vendor's redirect target.
/// Always answers the HTML landing page (success or failure); the
/// dialog learns the outcome by polling server statuses.
pub async fn mcp_oauth_callback(
    State(state): State<AppState>,
    Query(params): Query<CallbackParams>,
) -> Html<String> {
    if params.error.is_some() {
        return Html(oauth_landing_html(
            false,
            "Sign-in was not completed",
            "The vendor did not finish the sign-in. You can close this tab and try Connect again from Boom.",
        ));
    }
    let (Some(state_param), Some(code)) = (params.state.as_deref(), params.code.as_deref()) else {
        return Html(oauth_landing_html(
            false,
            "Sign-in link incomplete",
            "The callback is missing its code. You can close this tab and try Connect again from Boom.",
        ));
    };
    // Single-use CSRF state, bound to this exact flow by both the
    // shared store (id check) and the pending map (flow lookup).
    let Some(owner) = oauth_state::take(state_param) else {
        return Html(oauth_landing_html(
            false,
            "Sign-in link expired",
            "This sign-in link has expired or was already used. You can close this tab and try Connect again from Boom.",
        ));
    };
    let Some(flow) = pending_take(state_param) else {
        return Html(oauth_landing_html(
            false,
            "Sign-in link expired",
            "This sign-in link has expired or was already used. You can close this tab and try Connect again from Boom.",
        ));
    };
    if owner != format!("mcp:{}", flow.server) {
        return Html(oauth_landing_html(
            false,
            "Sign-in link mismatch",
            "This sign-in link does not belong to the pending connection. You can close this tab and try Connect again from Boom.",
        ));
    }
    let client = boom_mcp::oauth_http_client();
    let store = state.mcp.oauth_store();
    match boom_mcp::exchange_code(
        &client,
        &flow.discovery,
        &flow.creds,
        code,
        &flow.redirect_uri,
        &flow.pkce,
    )
    .await
    {
        Ok(set) => {
            let saved = store.apply_token_set(
                &flow.discovery.resource,
                &flow.discovery.issuer,
                &flow.discovery.token_endpoint,
                &set,
            );
            if saved.is_err() {
                return Html(oauth_landing_html(
                    false,
                    "Could not save the connection",
                    "Sign-in succeeded but Boom could not save the connection. You can close this tab and try Connect again.",
                ));
            }
            state.mcp.set_oauth_state(&flow.server, None).await;
            let mcp = state.mcp.clone();
            let name = flow.server.clone();
            tokio::spawn(async move {
                let _ = mcp.refresh_server(&name).await;
            });
            Html(oauth_landing_html(
                true,
                "Connected",
                "The MCP server is connected. You can close this tab and return to Boom.",
            ))
        }
        Err(_) => Html(oauth_landing_html(
            false,
            "Sign-in could not be completed",
            "Boom could not finish the sign-in with the vendor. You can close this tab and try Connect again from Boom.",
        )),
    }
}

/// `POST /api/mcp/oauth/client` — store owner-supplied client
/// credentials for a class (b) vendor (no dynamic registration).
/// The secret is consumed here and never echoed back.
pub async fn mcp_oauth_client(
    State(state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let field = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("");
    let name = field("server").trim();
    let client_id = field("client_id").trim();
    if name.is_empty() || client_id.is_empty() {
        return Err(ApiError::bad_request(
            "mcp oauth: server and client_id are required",
        ));
    }
    let cfg = state.mcp.config().await;
    let srv = cfg
        .mcp_servers
        .get(name)
        .ok_or_else(|| ApiError::not_found(format!("unknown MCP server: {name}")))?;
    if !srv.is_remote() {
        return Err(ApiError::bad_request(format!(
            "mcp oauth: server '{name}' is not a remote server"
        )));
    }
    state
        .mcp
        .oauth_store()
        .set_owner_client(&srv.url, client_id, field("client_secret").trim())
        .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, format!("{e}")))?;
    // Credentials exist now: the next Connect click runs the flow.
    state.mcp.set_oauth_state(name, None).await;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(server: &str) -> PendingFlow {
        PendingFlow {
            server: server.to_string(),
            discovery: OAuthDiscovery {
                resource: "https://mcp.example.com/mcp".to_string(),
                issuer: "https://as.example.com".to_string(),
                authorization_endpoint: "https://as.example.com/authorize".to_string(),
                token_endpoint: "https://as.example.com/token".to_string(),
                registration_endpoint: None,
                scopes: vec![],
                resource_parameter_supported: true,
                token_auth_methods: vec!["none".to_string()],
            },
            creds: ClientCreds {
                client_id: "cid".to_string(),
                client_secret: None,
                source: "dcr".to_string(),
            },
            pkce: Pkce {
                verifier: "v".to_string(),
                challenge: "c".to_string(),
            },
            redirect_uri: "http://127.0.0.1:1/api/mcp/oauth/callback".to_string(),
            created: Instant::now(),
        }
    }

    #[test]
    fn pending_flow_is_single_use() {
        pending_insert("state-a".to_string(), flow("figma"));
        let taken = pending_take("state-a").expect("first take succeeds");
        assert_eq!(taken.server, "figma");
        assert!(pending_take("state-a").is_none(), "second take must miss");
        assert!(pending_take("never-existed").is_none());
    }
}
