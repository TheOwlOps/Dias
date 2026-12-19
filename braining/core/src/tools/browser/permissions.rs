use super::*;

// ---------------------------------------------------------------------------
// Action permissions ($DIAS_HOME/browser-permissions.json)
// ---------------------------------------------------------------------------

/// Where the user's browser action permissions live. Shape:
/// `{"visit": "allow"|"deny", "submit": …, "download": …,
/// "fill_login": …}`. A missing file or key allows the action.
pub fn permissions_path() -> PathBuf {
    dias_home_dir().join("browser-permissions.json")
}

/// Refuse `action` when the permissions file sets it to `"deny"`.
/// The file is re-read on every call, so edits apply immediately;
/// a file that is not valid JSON denies gated actions (with the
/// reason named) rather than silently allowing everything.
pub(crate) fn check_permission(action: &str) -> Result<(), ToolError> {
    let path = permissions_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(_) => return Ok(()), // no file → everything allowed
    };
    let rules: Value = serde_json::from_str(&text).map_err(|e| {
        ToolError::Other(format!(
            "browser permissions file {} is not valid JSON ({e}); actions gated by it are \
             denied until the file is fixed",
            path.display()
        ))
    })?;
    let denied = rules
        .get(action)
        .and_then(Value::as_str)
        .map(|v| v.trim().eq_ignore_ascii_case("deny"))
        .unwrap_or(false);
    if denied {
        return Err(ToolError::Other(format!(
            "browser permission denied: \"{action}\" is set to \"deny\" in {} — \
             edit that file (set \"{action}\": \"allow\") to permit this action",
            path.display()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Saved logins (encrypted secret store + password-free index)
// ---------------------------------------------------------------------------

/// Secret-store service for browser logins; the account is
/// `browser_login:<host>` and the stored value is JSON
/// `{"username": …, "password": …}`.
const LOGIN_SERVICE: &str = "browser";

fn login_account(host: &str) -> String {
    format!("browser_login:{host}")
}

/// `$DIAS_HOME/browser-logins.json` — `[{host, username}]`, the
/// listing index. Passwords NEVER appear here; they exist only in
/// the secret store.
fn logins_index_path() -> PathBuf {
    dias_home_dir().join("browser-logins.json")
}

/// Normalize a host or URL to the bare host used as the vault key:
/// lowercase, scheme / userinfo / port / path stripped, so
/// `"HTTPS://Example.COM:8443/login"` and `"example.com"` agree.
pub fn normalize_host(raw: &str) -> Option<String> {
    let mut s = raw.trim().to_lowercase();
    if let Some(idx) = s.find("://") {
        s = s[idx + 3..].to_string();
    }
    let end = s.find(['/', '?', '#']).unwrap_or(s.len());
    s.truncate(end);
    if let Some(idx) = s.rfind('@') {
        s = s[idx + 1..].to_string();
    }
    if let Some(idx) = s.rfind(':') {
        if s[idx + 1..].chars().all(|c| c.is_ascii_digit()) {
            s.truncate(idx);
        }
    }
    let s = s.trim_end_matches('.').to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn read_logins_index() -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(logins_index_path()) else {
        return Vec::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|it| {
            let host = it.get("host").and_then(Value::as_str)?;
            let username = it.get("username").and_then(Value::as_str)?;
            Some((host.to_string(), username.to_string()))
        })
        .collect()
}

pub(super) fn write_logins_index(entries: &[(String, String)]) -> Result<(), String> {
    let body: Vec<Value> = entries
        .iter()
        .map(|(host, username)| json!({ "host": host, "username": username }))
        .collect();
    let text = serde_json::to_string_pretty(&Value::Array(body))
        .map_err(|e| format!("cannot encode logins index: {e}"))?;
    let path = logins_index_path();
    // Atomic + owner-only via the shared helper (tmp + rename, 0600
    // from creation): the index names every host the user has a saved
    // login for, and a torn truncate-write would lose the whole index.
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| format!("logins index path has no file name: {}", path.display()))?;
    crate::server::state::atomic_write_secret(&dir, &name, &text)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(())
}

/// Store (or replace) the saved login for a host. Returns the
/// normalized `(host, username)`.
pub fn save_saved_login(
    host_raw: &str,
    username: &str,
    password: &str,
) -> Result<(String, String), String> {
    let host = normalize_host(host_raw)
        .ok_or_else(|| format!("invalid host: {host_raw:?}"))?;
    if username.trim().is_empty() || password.is_empty() {
        return Err("username and password must not be empty".to_string());
    }
    let secret = json!({ "username": username, "password": password }).to_string();
    secret_store::store_secret(LOGIN_SERVICE, &login_account(&host), &secret)?;
    let mut index = read_logins_index();
    index.retain(|(h, _)| h != &host);
    index.push((host.clone(), username.to_string()));
    index.sort();
    write_logins_index(&index)?;
    // Vault store mutated: the new password must enter the shield set.
    crate::security::refresh_shield();
    Ok((host, username.to_string()))
}

/// All saved logins as `[{host, username}]` — passwords are never
/// part of this listing.
pub fn list_saved_logins() -> Vec<Value> {
    read_logins_index()
        .into_iter()
        .map(|(host, username)| json!({ "host": host, "username": username }))
        .collect()
}

/// Load the `(username, password)` saved for a host. The password
/// is returned only to the in-process caller that fills a login
/// form; it must never be logged or surfaced further.
pub fn load_saved_login(host_raw: &str) -> Result<Option<(String, String)>, String> {
    let Some(host) = normalize_host(host_raw) else {
        return Ok(None);
    };
    let Some(raw) = secret_store::load_secret(LOGIN_SERVICE, &login_account(&host))? else {
        return Ok(None);
    };
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("stored login for {host} is corrupt: {e}"))?;
    let username = parsed
        .get("username")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let password = parsed
        .get("password")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if username.is_empty() || password.is_empty() {
        return Ok(None);
    }
    Ok(Some((username, password)))
}

/// Delete the saved login for a host (idempotent). Returns the
/// normalized host when one was removed from the index.
pub fn delete_saved_login(host_raw: &str) -> Result<Option<String>, String> {
    let Some(host) = normalize_host(host_raw) else {
        return Ok(None);
    };
    secret_store::delete_secret(LOGIN_SERVICE, &login_account(&host))?;
    let mut index = read_logins_index();
    let before = index.len();
    index.retain(|(h, _)| h != &host);
    if index.len() != before {
        write_logins_index(&index)?;
        return Ok(Some(host));
    }
    Ok(None)
}

/// The host of the bot's current page, from the pool status'
/// `last_url` — used when `browser_fill_saved_login` gets no
/// explicit host.
pub(super) async fn current_page_host(bot_id: &str) -> Option<String> {
    let status = manager().call("status", json!({})).await.ok()?;
    let bots = status.get("bots")?.as_array()?;
    let entry = bots
        .iter()
        .find(|b| b.get("bot_id").and_then(Value::as_str) == Some(bot_id))?;
    let url = entry.get("last_url").and_then(Value::as_str)?;
    normalize_host(url)
}

// ---------------------------------------------------------------------------
// Typed-password consent probe (Phase 5, DESIGN-SIGNAL §1a)
// ---------------------------------------------------------------------------

/// One ref's classification from the sidecar's `classify_refs` RPC:
/// `class` is `"password"`, `"other"` or `"unknown"` (with a
/// `reason` — `"bad_ref"`, `"no_live_page"`, or another token for a
/// genuinely undeterminable target); `form_has_password` is the
/// unknown-case tiebreaker (the ref's owning form contains a live
/// password field). Class facts only — never any field value or
/// typed text.
///
/// Payments-only extension (2026-11-07): `label` is the node's
/// snapshot label (its accessible name — the same derivation the
/// snapshot itself uses), `form_has_card_fields` reports whether
/// the owning form contains a payment-card input, and
/// `is_submit_control` whether the node submits its form. These
/// feed the gate's payment-submit classification; all three default
/// (None / false) when an older sidecar does not report them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTargetField {
    pub ref_id: String,
    pub class: String,
    pub reason: Option<String>,
    pub form_has_password: bool,
    pub label: Option<String>,
    pub form_has_card_fields: bool,
    pub is_submit_control: bool,
}

/// The result of probing every ref a `browser_type` call targets.
/// `url` is the page URL as the sidecar reported it; the approval
/// gate reduces it to the normalized hostname summary immediately
/// and the raw URL enters no audit line, pending or snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeTargetProbe {
    pub live_page: bool,
    pub url: Option<String>,
    pub fields: Vec<TypeTargetField>,
}

impl TypeTargetProbe {
    /// The not-gated probe: a call carrying no refs at all.
    pub fn empty() -> Self {
        Self {
            live_page: false,
            url: None,
            fields: Vec::new(),
        }
    }
}

/// Probe the targets of a `browser_type` call for the approval
/// gate's typed-password consent (DESIGN-SIGNAL §1a). Resolves the
/// bot via [`resolve_bot_id`] — the same function `execute` uses,
/// so a `bot_id` mismatch errors the check exactly as it would
/// error the fill — collects the call's refs (top-level `ref` plus
/// each `fields[].ref`, deduped, order preserved) and issues ONE
/// internal sidecar RPC `classify_refs`. The RPC is internal
/// plumbing via [`manager`]; it is NOT a registered Tool and never
/// enters the model's tool list. Its params carry `{bot_id, refs}`
/// — never the text to be typed. A call with zero refs returns an
/// empty probe (not gated) without touching the sidecar.
pub async fn probe_type_targets(args: &Value) -> Result<TypeTargetProbe, String> {
    let bot_id = resolve_bot_id(args).map_err(|e| e.to_string())?;
    let mut refs: Vec<String> = Vec::new();
    let mut push_ref = |r: &str| {
        if !refs.iter().any(|x| x == r) {
            refs.push(r.to_string());
        }
    };
    if let Some(r) = args.get("ref").and_then(Value::as_str) {
        push_ref(r);
    }
    if let Some(fields) = args.get("fields").and_then(Value::as_array) {
        for f in fields {
            if let Some(r) = f.get("ref").and_then(Value::as_str) {
                push_ref(r);
            }
        }
    }
    if refs.is_empty() {
        return Ok(TypeTargetProbe::empty());
    }
    let result = manager()
        .call("classify_refs", json!({ "bot_id": bot_id, "refs": refs }))
        .await
        .map_err(|e| e.to_string())?;
    let live_page = result
        .get("live_page")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let url = result
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_string);
    let raw_fields = result.get("fields").and_then(Value::as_array);
    let Some(raw_fields) = raw_fields else {
        return Err("classify_refs returned no fields array".to_string());
    };
    let fields = raw_fields
        .iter()
        .map(|f| TypeTargetField {
            ref_id: f
                .get("ref")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            class: f
                .get("class")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            reason: f.get("reason").and_then(Value::as_str).map(str::to_string),
            form_has_password: f
                .get("form_has_password")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            label: f
                .get("label")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
            form_has_card_fields: f
                .get("form_has_card_fields")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_submit_control: f
                .get("is_submit_control")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
        .collect();
    Ok(TypeTargetProbe {
        live_page,
        url,
        fields,
    })
}

// ---------------------------------------------------------------------------
// Geolocation probe (automatic user location)
// ---------------------------------------------------------------------------

/// The result of the sidecar's `geolocation` RPC for one bot: a fix
/// (`ok` + coordinates) or a labeled failure (`code` is one of
/// `NO_PAGE`, `PERMISSION_DENIED`, `POSITION_UNAVAILABLE`,
/// `TIMEOUT`). Coordinates only — no label, no address.
#[derive(Debug, Clone, PartialEq)]
pub struct GeolocationProbe {
    pub ok: bool,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    pub accuracy_m: Option<f64>,
    pub code: Option<String>,
}

/// Ask the bot's own browser for its geolocation via ONE internal
/// sidecar RPC `geolocation`. Like [`probe_type_targets`], this is
/// internal plumbing via [`manager`] — NOT a registered Tool; the
/// model-facing entry point is the `get_current_location` cascade,
/// which labels and stores the fix. The sidecar never hydrates a
/// cold bot for this: no live page → `code: "NO_PAGE"` immediately.
pub(crate) async fn probe_geolocation(bot_id: &str) -> Result<GeolocationProbe, String> {
    let result = manager()
        .call("geolocation", json!({ "bot_id": bot_id }))
        .await
        .map_err(|e| e.to_string())?;
    let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
    let num = |key: &str| result.get(key).and_then(Value::as_f64);
    Ok(GeolocationProbe {
        ok,
        lat: if ok { num("lat") } else { None },
        lon: if ok { num("lon") } else { None },
        accuracy_m: num("accuracy_m"),
        code: result
            .get("code")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}
