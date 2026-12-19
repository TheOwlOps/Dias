use super::*;

// ---------------------------------------------------------------------------
// Per-bot state-change gate (parallel-chat §2.3)
//
// One bot = one browser page. Two parallel turns of the same bot
// must never interleave a snapshot→action chain: turn B's
// navigation would invalidate the refs turn A is about to click.
// State-changing calls therefore pass a per-bot async gate — at
// most one in flight per bot — while read-only calls (snapshot,
// status) run concurrently. The gate key is the RESOLVED bot id
// (turn context via `resolve_bot_id`), never a model-supplied
// argument on its own. Different bots hold different gates and
// never block each other.
// ---------------------------------------------------------------------------

/// Browser tools that change page/browser state and so pass the
/// per-bot gate. `browser_snapshot`, `browser_status` and
/// `browser_wait` are read-only and deliberately absent.
pub fn browser_tool_is_state_changing(name: &str) -> bool {
    matches!(
        name,
        "browser_open"
            | "browser_click"
            | "browser_type"
            | "browser_dialog"
            | "browser_upload"
            | "browser_scroll"
            | "browser_close_tab"
            | "browser_close"
            | "browser_fill_saved_login"
    )
}

fn browser_state_gates(
) -> &'static std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>> {
    static GATES: OnceLock<
        std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    > = OnceLock::new();
    GATES.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn browser_state_gate(bot_id: &str) -> Arc<tokio::sync::Mutex<()>> {
    browser_state_gates()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(bot_id.to_string())
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
        .clone()
}

/// Run `fut` holding `bot_id`'s state-change gate. Generic over
/// the future so tests can prove the serialization without a
/// sidecar; the tool path below uses it for every gated RPC.
pub async fn with_browser_state_gate<F>(bot_id: &str, fut: F) -> F::Output
where
    F: std::future::Future,
{
    let gate = browser_state_gate(bot_id);
    let _guard = gate.lock_owned().await;
    fut.await
}

/// One gated state-changing RPC through the shared manager.
pub(super) async fn gated_state_call(
    bot_id: &str,
    method: &str,
    params: Value,
) -> Result<Value, ToolError> {
    with_browser_state_gate(bot_id, manager().call(method, params)).await
}

/// Open `url` in the current turn's bot's real browser (or the
/// shared "default" profile outside a bot turn) and return the
/// snapshot `{title, url, text, elements}`. This is the programmatic
/// path `web_fetch` falls back to when a site walls the plain HTTP
/// fetcher: the page renders in a genuine browser, and if a human
/// check appears it is the USER who can clear it in the live view —
/// nothing here solves or evades challenges. Respects the same
/// "visit" permission as the `browser_open` tool.
/// M1 (audit A3): the plain fetcher re-validates every redirect hop
/// with `ssrf_check_url`, but Chromium follows redirects internally
/// inside the sidecar — this Rust layer cannot intercept hop-by-hop.
/// The strongest equivalent guard available here is therefore:
/// validate the requested URL before handing it to the sidecar, and
/// validate the final URL the sidecar reports before returning any
/// content. Residual risk: an intermediate hop to a private address
/// that redirects back out to a public final URL is not visible from
/// this layer.
///
/// This STRICT variant (loopback included) is what
/// [`open_in_browser`] — the `web_fetch` fallback — keeps. The
/// `browser_open` TOOL uses the loopback-aware variant
/// [`ssrf_check_browser_open_url`] instead; `web_fetch`'s SSRF
/// posture is unchanged by the loopback policy.
async fn ssrf_check_browser_url(url: &str) -> Result<(), ToolError> {
    ssrf_check_url(url).await?;
    Ok(())
}

/// Is `url` an http(s) URL whose host is loopback — a literal IP in
/// 127.0.0.0/8 or ::1, or the name `localhost` (optionally a
/// `*.localhost` subdomain, trailing dot tolerated)? This is a
/// purely syntactic check on the parsed URL: no DNS resolution is
/// performed, so it cannot be widened by rebinding — a name that
/// merely *resolves* to a loopback address (e.g. an attacker domain
/// pointing at 127.0.0.1) is NOT loopback here and goes through the
/// strict [`ssrf_check_url`] path, which refuses it. WHATWG URL
/// parsing (via `reqwest::Url`, the same parser `ssrf_check_url`
/// uses) normalizes exotic IPv4 spellings (hex / dword forms) to
/// dotted-quad before this sees them, so they land in the literal
/// branch and are judged as the address they actually denote.
pub(super) fn browser_url_is_loopback(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    // `host_str()` keeps the brackets on an IPv6 literal ("[::1]").
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(ip) = bare.parse::<std::net::IpAddr>() {
        return ip.is_loopback();
    }
    let name = bare.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost")
}

/// `(scheme, host, effective port)` origin key for URL comparison,
/// with the host lowercased and IPv6 brackets stripped — the same
/// normalization [`browser_url_is_loopback`] applies. `None` for
/// unparsable URLs.
fn browser_url_origin_key(url: &str) -> Option<(String, String, u16)> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    Some((
        parsed.scheme().to_string(),
        bare.to_ascii_lowercase(),
        parsed.port_or_known_default()?,
    ))
}

/// SSRF policy for the INITIAL navigation of a bot-instructed
/// `browser_open` — deliberately narrower than a blanket private-IP
/// allowance, and different from the strict posture every other
/// retrieval path keeps:
///
/// * A loopback target (see [`browser_url_is_loopback`]) is
///   ALLOWED. Opening the owner's own local/dev pages is a
///   first-class use of the bot's computer (the 2026-10-30
///   capability eval: the blanket loopback refusal made
///   `browser_open` unable to open ANY local page, and every
///   fixture case only passed via shell/curl improvisation).
/// * Everything else goes through the strict [`ssrf_check_url`]
///   unchanged: RFC1918 LAN addresses, link-local (including
///   169.254.169.254 metadata), CGNAT and every other blocked range
///   are refused, and hostnames are refused when ANY resolved
///   address is blocked — the resolve-then-check / DNS-rebinding
///   discipline is preserved exactly.
///
/// This allowance covers ONLY the first hop of the instructed
/// navigation. Every subsequent hop is enforced inside the sidecar
/// (A3-N28 two-layer guard): redirects, popups, target=_blank and
/// JS-initiated navigations are judged against the chain's root
/// origin, so a loopback page redirecting to a LAN/metadata (or any
/// other) origin is refused there, and a public page can never hop
/// to loopback. The sidecar mirrors this rule — its one-shot
/// entry-URL exemption now applies to loopback entry URLs only —
/// so a direct sidecar RPC cannot widen what core allows. The
/// final-URL check for this path is
/// [`check_snapshot_final_url_for_open`].
pub(super) async fn ssrf_check_browser_open_url(url: &str) -> Result<(), ToolError> {
    if browser_url_is_loopback(url) {
        return Ok(());
    }
    ssrf_check_url(url).await?;
    Ok(())
}

/// Validate the final URL in a sidecar snapshot (`url` field) the
/// same way as the requested URL. A missing/empty final URL is not
/// an error here — there is simply nothing extra to validate.
pub(super) async fn check_snapshot_final_url(snap: &Value) -> Result<(), ToolError> {
    if let Some(final_url) = snap.get("url").and_then(Value::as_str) {
        if !final_url.trim().is_empty() {
            ssrf_check_url(final_url).await?;
        }
    }
    Ok(())
}

/// Final-URL validation for the `browser_open` path: the strict
/// check, with exactly one relaxation mirroring
/// [`ssrf_check_browser_open_url`] — when the INSTRUCTED initial
/// URL was loopback, a final URL on the SAME loopback origin (same
/// scheme/host/port: a same-origin redirect chain or in-page
/// navigation the sidecar guard already vetted hop-by-hop) is
/// allowed. A final URL on any OTHER origin — a different loopback
/// port, the metadata address, a LAN address, or loopback reached
/// from a public initial URL — stays refused.
pub(super) async fn check_snapshot_final_url_for_open(
    initial_url: &str,
    snap: &Value,
) -> Result<(), ToolError> {
    let Some(final_url) = snap.get("url").and_then(Value::as_str) else {
        return Ok(());
    };
    if final_url.trim().is_empty() {
        return Ok(());
    }
    match ssrf_check_url(final_url).await {
        Ok(_) => Ok(()),
        Err(e) => {
            if browser_url_is_loopback(initial_url)
                && browser_url_is_loopback(final_url)
                && browser_url_origin_key(initial_url) == browser_url_origin_key(final_url)
            {
                Ok(())
            } else {
                Err(e)
            }
        }
    }
}

pub(crate) async fn open_in_browser(url: &str) -> Result<Value, ToolError> {
    check_permission("visit")?;
    ssrf_check_browser_url(url).await?;
    let bot_id = resolve_bot_id(&Value::Null)?;
    let snap = gated_state_call(&bot_id, "open", json!({ "url": url, "bot_id": bot_id })).await?;
    check_snapshot_final_url(&snap).await?;
    Ok(snap)
}

/// Capture a full-page screenshot of `url` in the calling bot's
/// real browser: navigate exactly like [`open_in_browser`] (same
/// permission + SSRF discipline, same final-URL check), then ask
/// the sidecar to capture the page it just loaded. The capture is
/// JPEG (quality 80) — the same full-page image at a fraction of
/// the capture time and, on image-bearing pages, the bytes; the
/// result carries the base64 in `image_base64` plus a `format`
/// field and byte/dimension metadata, and decoding and saving it
/// is the caller's job. When the browser path is unavailable (no
/// sidecar, browser refused), the error propagates unchanged —
/// callers must surface it honestly rather than pretend a
/// screenshot exists.
pub(crate) async fn screenshot_in_browser(url: &str) -> Result<Value, ToolError> {
    check_permission("visit")?;
    ssrf_check_browser_url(url).await?;
    let bot_id = resolve_bot_id(&Value::Null)?;
    let snap = gated_state_call(&bot_id, "open", json!({ "url": url, "bot_id": bot_id })).await?;
    check_snapshot_final_url(&snap).await?;
    manager()
        .call(
            "screenshot",
            json!({ "bot_id": bot_id, "full_page": true, "format": "jpeg" }),
        )
        .await
}

/// Navigate to `url` in the calling bot's real browser, run optional
/// pre-scrape `actions` (`wait`, `scroll`, `click`, `click_at`, `type`, `key`),
/// then capture the rendered DOM HTML (`page_html`) and optionally a
/// full-page screenshot. Enforces the same `visit` / `submit` permissions,
/// SSRF check, and per-bot isolation as the individual browser tools.
pub(crate) async fn render_in_browser_with_actions(
    url: &str,
    actions: &[Value],
    want_screenshot: bool,
) -> Result<Value, ToolError> {
    check_permission("visit")?;
    ssrf_check_browser_url(url).await?;
    let bot_id = resolve_bot_id(&Value::Null)?;
    let mut snap =
        gated_state_call(&bot_id, "open", json!({ "url": url, "bot_id": bot_id })).await?;
    check_snapshot_final_url(&snap).await?;

    let mut actions_run = 0usize;
    for action in actions.iter().take(12) {
        let kind = action
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_lowercase();
        match kind.as_str() {
            "wait" => {
                let ms = action
                    .get("milliseconds")
                    .or_else(|| action.get("ms"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(500)
                    .clamp(50, 15_000);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                actions_run += 1;
            }
            "scroll" => {
                let direction = action
                    .get("direction")
                    .and_then(|v| v.as_str())
                    .unwrap_or("down");
                let amount = action
                    .get("amount")
                    .and_then(|v| v.as_i64())
                    .unwrap_or(800)
                    .clamp(100, 5000);
                snap = manager()
                    .call(
                        "scroll",
                        json!({ "bot_id": bot_id, "direction": direction, "amount": amount }),
                    )
                    .await?;
                actions_run += 1;
            }
            "click" => {
                let target_ref = action
                    .get("ref")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if target_ref.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "browser action 'click' requires non-empty 'ref'".into(),
                    ));
                }
                snap = gated_state_call(
                    &bot_id,
                    "click",
                    json!({ "bot_id": bot_id, "ref": target_ref }),
                )
                .await?;
                check_snapshot_final_url(&snap).await?;
                actions_run += 1;
            }
            "click_at" => {
                let x = parse_coord(action, "x", "web_harvest")?;
                let y = parse_coord(action, "y", "web_harvest")?;
                let button = action
                    .get("button")
                    .and_then(|v| v.as_str())
                    .unwrap_or("left");
                snap = gated_state_call(
                    &bot_id,
                    "click_at",
                    json!({ "bot_id": bot_id, "x": x, "y": y, "button": button }),
                )
                .await?;
                check_snapshot_final_url(&snap).await?;
                actions_run += 1;
            }
            "type" => {
                let target_ref = action
                    .get("ref")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                let text = action
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let submit = action
                    .get("submit")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if target_ref.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "browser action 'type' requires non-empty 'ref'".into(),
                    ));
                }
                if submit {
                    check_permission("submit")?;
                }
                snap = gated_state_call(
                    &bot_id,
                    "type",
                    json!({
                        "bot_id": bot_id,
                        "ref": target_ref,
                        "text": text,
                        "submit": submit,
                    }),
                )
                .await?;
                check_snapshot_final_url(&snap).await?;
                actions_run += 1;
            }
            "key" | "press" => {
                let key = action
                    .get("key")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if key.is_empty() {
                    return Err(ToolError::InvalidArgs(
                        "browser action 'key' requires non-empty 'key'".into(),
                    ));
                }
                snap = gated_state_call(
                    &bot_id,
                    "key",
                    json!({ "bot_id": bot_id, "key": key }),
                )
                .await?;
                check_snapshot_final_url(&snap).await?;
                actions_run += 1;
            }
            "" => {}
            other => {
                return Err(ToolError::InvalidArgs(format!(
                    "unsupported pre-scrape browser action '{other}' (use wait, scroll, click, click_at, type, key)"
                )));
            }
        }
    }

    let dom = manager()
        .call("page_html", json!({ "bot_id": bot_id }))
        .await?;
    let mut out = json!({
        "html": dom["html"].as_str().unwrap_or_default(),
        "html_truncated": dom["truncated"].as_bool().unwrap_or(false),
        "title": dom["title"].as_str().filter(|s| !s.is_empty()).unwrap_or_else(|| snap["title"].as_str().unwrap_or_default()),
        "url": dom["url"].as_str().filter(|s| !s.is_empty()).unwrap_or_else(|| snap["url"].as_str().unwrap_or(url)),
        "text": snap["text"].as_str().unwrap_or_default(),
        "actions_run": actions_run,
    });
    if want_screenshot {
        if let Ok(shot) = manager()
            .call(
                "screenshot",
                json!({ "bot_id": bot_id, "full_page": true, "format": "jpeg" }),
            )
            .await
        {
            out["screenshot"] = shot;
        }
    }
    Ok(out)
}
