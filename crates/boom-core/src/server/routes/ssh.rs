//! SSH host-book routes:
//! - `GET    /api/ssh/hosts`               — list (secrets never returned)
//! - `POST   /api/ssh/hosts`               — create (+ credential to the secret store)
//! - `PUT    /api/ssh/hosts/{id}`          — update (absent `secret` = keep)
//! - `DELETE /api/ssh/hosts/{id}`          — delete (+ its secrets)
//! - `POST   /api/ssh/hosts/{id}/test`     — staged diagnostics report
//! - `POST   /api/ssh/hosts/{id}/trust-key`— record a new host key (owner action)
//! - `POST   /api/ssh/import-config`       — import `~/.ssh/config`
//!
//! Secret material flows IN on create/update only, straight into the
//! secret store; responses carry `has_secret` + fingerprints, never
//! the secret itself.

use axum::extract::{Path, State};
use axum::Json;
use serde_json::{json, Value};

use super::super::{state::AppState, ApiError, JsonBody};
use crate::ssh::config_import::{default_config_path, import_config};
use crate::ssh::hosts::{
    create_host, delete_host, get_host, load_hosts, parse_private_key, update_host, HostDraft,
    SecretFacts, SshAuthKind, SshShell,
};
use crate::ssh::{self, SshError};
use crate::storage::Storage;

fn open() -> Result<Storage, ApiError> {
    Storage::open_default()
        .map_err(|e| ApiError::bad_request(format!("cannot open the core store: {e}")))
}

fn ssh_api_err(e: SshError) -> ApiError {
    // Validation problems are 400s; lookup problems are 404s. The
    // machine kind rides along as the error `code` so the desktop can
    // localize without matching message text.
    let status = match e.kind {
        ssh::SshErrorKind::HostNotFound => axum::http::StatusCode::NOT_FOUND,
        _ => axum::http::StatusCode::BAD_REQUEST,
    };
    ApiError::new(status, e.detail.clone()).with_code(e.kind.as_str())
}

/// Parse the draft-relevant fields of a create/update body. `create`
/// requires the identity fields; updates take whatever is present.
struct ParsedBody {
    draft: HostDraft,
    /// Raw credential to store (key PEM or password), when supplied.
    secret: Option<String>,
    passphrase: Option<Option<String>>,
    secret_facts: SecretFacts,
    /// True when the caller explicitly replaced the credential (the
    /// facts were recomputed from the new material).
    secret_changed: bool,
}

fn parse_body(body: &serde_json::Map<String, Value>, create: bool) -> Result<ParsedBody, ApiError> {
    let get_str = |key: &str| body.get(key).and_then(Value::as_str).map(str::to_string);
    let mut draft = HostDraft::default();
    if create || body.contains_key("label") {
        draft.label = get_str("label");
    }
    if create || body.contains_key("hostname") {
        draft.hostname = get_str("hostname");
    }
    if create || body.contains_key("username") {
        draft.username = get_str("username");
    }
    if body.contains_key("port") {
        draft.port = body.get("port").and_then(Value::as_u64).map(|p| p as u16);
    }
    if body.contains_key("auth") {
        draft.auth = match get_str("auth").as_deref() {
            Some("key") => Some(SshAuthKind::Key),
            Some("password") => Some(SshAuthKind::Password),
            Some("agent") => Some(SshAuthKind::Agent),
            Some(other) => {
                return Err(ApiError::bad_request(format!(
                    "auth must be key, password or agent (got '{other}')"
                )))
            }
            None => None,
        };
    }
    if body.contains_key("jump_host_id") {
        draft.jump_host_id = Some(match body.get("jump_host_id") {
            Some(Value::Null) => None,
            Some(v) => v.as_str().map(str::to_string),
            None => None,
        });
    }
    if body.contains_key("shell") {
        draft.shell = match get_str("shell").as_deref() {
            Some("auto") => Some(SshShell::Auto),
            Some("sh") => Some(SshShell::Sh),
            Some("powershell") => Some(SshShell::Powershell),
            Some("cmd") => Some(SshShell::Cmd),
            Some(other) => {
                return Err(ApiError::bad_request(format!(
                    "shell must be auto, sh, powershell or cmd (got '{other}')"
                )))
            }
            None => None,
        };
    }
    if body.contains_key("enabled") {
        draft.enabled = body.get("enabled").and_then(Value::as_bool);
    }
    if body.contains_key("note") {
        draft.note = Some(match body.get("note") {
            Some(Value::Null) => None,
            Some(v) => v.as_str().map(str::to_string),
            None => None,
        });
    }

    // Credential material: validate NOW so a bad key never lands.
    let mut facts = SecretFacts::default();
    let mut secret_changed = false;
    let secret = get_str("secret").filter(|s| !s.is_empty());
    let auth_kind = draft.auth.clone();
    if let Some(material) = &secret {
        match auth_kind {
            Some(SshAuthKind::Key) | None => {
                let passphrase = get_str("passphrase");
                let (_key, fp) = parse_private_key(material, passphrase.as_deref())
                    .map_err(ssh_api_err)?;
                facts.has_secret = true;
                facts.key_fingerprint = Some(fp);
            }
            Some(SshAuthKind::Password) => {
                facts.has_secret = true;
            }
            Some(SshAuthKind::Agent) => {
                return Err(ApiError::bad_request(
                    "agent auth does not take a stored credential",
                ));
            }
        }
        secret_changed = true;
    }
    let passphrase = if body.contains_key("passphrase") {
        Some(get_str("passphrase"))
    } else {
        None
    };
    Ok(ParsedBody {
        draft,
        secret,
        passphrase,
        secret_facts: facts,
        secret_changed,
    })
}

pub async fn list_hosts(State(_state): State<AppState>) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    let hosts = load_hosts(&storage);
    Ok(Json(json!({ "hosts": hosts })))
}

pub async fn create_host_route(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    let parsed = parse_body(&body, true)?;
    // Credential first (so a store failure never leaves a host
    // pointing at a missing secret), then the record. The record
    // write needs the id first though — so: validate via a dry
    // create ordering: create record (facts only), store secret,
    // roll back the record if the store fails.
    let host = create_host(&storage, &parsed.draft, parsed.secret_facts.clone())
        .map_err(ssh_api_err)?;
    if let Some(material) = &parsed.secret {
        if let Err(e) = ssh::store_host_secret(&host.id, material) {
            let _ = delete_host(&storage, &host.id);
            return Err(ssh_api_err(e));
        }
    }
    if let Some(pass) = &parsed.passphrase {
        ssh::store_host_passphrase(&host.id, pass.as_deref()).map_err(ssh_api_err)?;
    }
    Ok(Json(json!({ "host": host })))
}

pub async fn update_host_route(
    State(_state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    let parsed = parse_body(&body, false)?;
    let facts = if parsed.secret_changed {
        Some(parsed.secret_facts.clone())
    } else {
        None
    };
    let host = update_host(&storage, &id, &parsed.draft, facts).map_err(ssh_api_err)?;
    if let Some(material) = &parsed.secret {
        ssh::store_host_secret(&host.id, material).map_err(ssh_api_err)?;
    }
    if let Some(pass) = &parsed.passphrase {
        ssh::store_host_passphrase(&host.id, pass.as_deref()).map_err(ssh_api_err)?;
    }
    // Facts may have changed under a pooled connection: drop it.
    ssh::service().invalidate(&host.id).await;
    Ok(Json(json!({ "host": host })))
}

pub async fn delete_host_route(
    State(_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    get_host(&storage, &id).ok_or_else(|| ApiError::not_found("ssh host not found"))?;
    delete_host(&storage, &id).map_err(ssh_api_err)?;
    ssh::delete_host_secrets(&id);
    ssh::service().invalidate(&id).await;
    Ok(Json(json!({ "deleted": id })))
}

pub async fn test_host_route(
    State(_state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    let host = get_host(&storage, &id).ok_or_else(|| ApiError::not_found("ssh host not found"))?;
    let report = ssh::diagnose(&storage, &host).await;
    Ok(Json(serde_json::to_value(report).unwrap_or_else(|_| json!({}))))
}

pub async fn trust_key_route(
    State(_state): State<AppState>,
    Path(id): Path<String>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    let fingerprint = body
        .get("fingerprint")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("fingerprint is required"))?;
    let key_type = body
        .get("key_type")
        .and_then(Value::as_str)
        .map(str::to_string);
    let host = crate::ssh::hosts::trust_host_key(&storage, &id, &fingerprint, key_type)
        .map_err(ssh_api_err)?;
    ssh::service().invalidate(&id).await;
    Ok(Json(json!({ "host": host })))
}

pub async fn import_config_route(
    State(_state): State<AppState>,
    JsonBody(body): JsonBody,
) -> Result<Json<Value>, ApiError> {
    let storage = open()?;
    let path = match body.get("path").and_then(Value::as_str) {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
        _ => default_config_path()
            .ok_or_else(|| ApiError::bad_request("cannot locate the home directory"))?,
    };
    let report = import_config(&storage, &path).map_err(ssh_api_err)?;
    Ok(Json(serde_json::to_value(report).unwrap_or_else(|_| json!({}))))
}
