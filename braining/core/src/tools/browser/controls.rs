use super::*;

pub struct BrowserCloseTab;
#[async_trait]
impl Tool for BrowserCloseTab {
    fn name(&self) -> &str {
        "browser_close_tab"
    }
    fn description(&self) -> &str {
        "Close the tab the page opened in a new tab (a snapshot with a `new_tab` note or `tabs_open` > 1) \
         and return to the page it was opened from. Returns a fresh snapshot of the previous page. \
         Fails with NO_TAB_TO_CLOSE when the bot is on its original page — use browser_close to \
         release the whole browser instead."
    }
    fn schema(&self) -> Value {
        schema_of(&[BOT_ID_PROP], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = resolve_bot_id(&args)?;
        gated_state_call(&bot_id, "tab_close", json!({ "bot_id": bot_id })).await
    }
}

pub struct BrowserClose;
#[async_trait]
impl Tool for BrowserClose {
    fn name(&self) -> &str {
        "browser_close"
    }
    fn description(&self) -> &str {
        "Release the bot's live browser (page and context close; the automation sidecar stays \
         alive for the next call). The bot's profile — logins and cookies — is saved to disk and \
         is NOT deleted: its next browser_open picks up exactly where it left off. \
         Returns {closed: true, was_open} — was_open says whether that bot had a live browser."
    }
    fn schema(&self) -> Value {
        schema_of(&[BOT_ID_PROP], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = resolve_bot_id(&args)?;
        gated_state_call(&bot_id, "close", json!({ "bot_id": bot_id })).await
    }
}

/// Scope a full pool `status` payload down to ONE bot: every
/// per-bot collection keeps only that bot's entries (`bots`,
/// `cold_bots`, `cold_details`, `help_requests`,
/// `last_help_resolutions`, `control_held_bots`, and `downloads`
/// — whose records carry a
/// `bot_id`), `shard_details` is dropped entirely (it names the
/// other bots hosted on each shard), and pool-level aggregates
/// (`shards`, the rss fields, `caps`, `counts`, `recycles`) pass
/// through untouched. A bot must never learn another bot's page
/// title/URL or help state from this tool — the prompt block's
/// isolation claim depends on it.
pub fn scope_browser_status_to_bot(status: Value, bot_id: &str) -> Value {
    let Value::Object(mut obj) = status else {
        return status;
    };
    let is_bot = |v: &Value| v.get("bot_id").and_then(Value::as_str) == Some(bot_id);
    let keep_bot_rows = |obj: &mut serde_json::Map<String, Value>, key: &str| {
        if let Some(Value::Array(rows)) = obj.get_mut(key) {
            rows.retain(is_bot);
        }
    };
    keep_bot_rows(&mut obj, "bots");
    keep_bot_rows(&mut obj, "cold_details");
    keep_bot_rows(&mut obj, "help_requests");
    keep_bot_rows(&mut obj, "last_help_resolutions");
    keep_bot_rows(&mut obj, "downloads");
    for key in ["cold_bots", "control_held_bots"] {
        if let Some(Value::Array(ids)) = obj.get_mut(key) {
            ids.retain(|v| v.as_str() == Some(bot_id));
        }
    }
    obj.remove("shard_details");
    Value::Object(obj)
}

/// The `browser_status` tool's view of a pool status payload:
/// scoped to the turn's bot when the call runs inside a bot turn,
/// the full pool when there is no turn context (programmatic /
/// server callers). The desktop UI does not use this tool — it
/// reads the `GET /api/browser/status` HTTP route, which returns
/// the pool verbatim — so scoping here cannot hide pool state
/// from the user.
pub fn browser_status_for_context(status: Value, context_bot: Option<&str>) -> Value {
    match context_bot {
        Some(bot_id) => scope_browser_status_to_bot(status, bot_id),
        None => status,
    }
}

pub struct BrowserStatus;
#[async_trait]
impl Tool for BrowserStatus {
    fn name(&self) -> &str {
        "browser_status"
    }
    fn description(&self) -> &str {
        "Report the browser pool's state: which bots currently hold a live browser \
         (tier hot = page open, warm = context alive), which bots have a saved profile \
         on disk (cold_bots), how many Chromium shards are running, and the pool caps. \
         When you call it during your own turn, the report is scoped to YOUR browser \
         only — other bots' pages and state are not shown. \
         Read-only; never launches a browser."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let status = manager().call("status", json!({})).await?;
        Ok(browser_status_for_context(
            status,
            context_bot_id().as_deref(),
        ))
    }
}

pub struct BrowserRequestHelp;
#[async_trait]
impl Tool for BrowserRequestHelp {
    fn name(&self) -> &str {
        "browser_request_help"
    }
    fn description(&self) -> &str {
        "Ask the user to help with this bot's browser — e.g. a login wall, a 2FA prompt, \
         or a CAPTCHA you should not solve alone. This flags the bot in the live view; \
         the user can watch the page and take control there. After calling this, tell \
         the user what you are stuck on, then STOP all browser work on this bot (no \
         browser_open/click/type) until the user says they have finished and released \
         control. Browser actions are refused while the user holds control anyway."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "reason",
                    "string",
                    "What you need help with, in one short sentence (shown to the user)",
                ),
                BOT_ID_PROP,
            ],
            &["reason"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let reason = req_str(&args, "reason")?;
        let bot_id = resolve_bot_id(&args)?;
        manager().set_help(&bot_id, Some(reason.as_str())).await?;
        // Pending-question lifecycle: a model-raised help request
        // is the same kind of owner question as a challenge park,
        // so it takes a durable record too (one per bot — the
        // sidecar flag it mirrors is already one-per-bot; a
        // re-raise reuses or replaces the record, never stacks).
        // No core future waits on this one, so the record's 900s
        // life is its timeout: expiry clears it.
        crate::server::park_questions::raise(
            crate::server::park_questions::KIND_CHALLENGE,
            &bot_id,
            "",
            "challenge_help",
            reason.as_str(),
            crate::tools::challenge_help::CHALLENGE_HELP_WAIT_SECS as i64,
        );
        Ok(json!({
            "ok": true,
            "bot_id": bot_id,
            "help_requested": true,
            "message": "Help requested. Tell the user what you are stuck on and that they \
                        can watch and take control from the browser live view. Then pause \
                        ALL browser work on this bot until the user tells you they have \
                        released control.",
        }))
    }
}

pub struct BrowserFillSavedLogin;
#[async_trait]
impl Tool for BrowserFillSavedLogin {
    fn name(&self) -> &str {
        "browser_fill_saved_login"
    }
    fn description(&self) -> &str {
        "Fill the login form on the bot's current page from a login the user saved \
         for that host (Settings → Browser logins). With no `host`, the host of the \
         bot's current page is used. The saved password is typed straight into the \
         page — it is never shown to you or included in the result. Returns \
         {filled, host, username}. Fails honestly when no login is saved for the \
         host, when the browser-permissions file denies fill_login, and while the \
         user holds control of the browser (CONTROL_HELD)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "host",
                    "string",
                    "Host the login was saved for (e.g. \"github.com\"). Defaults to the host of the bot's current page.",
                ),
                BOT_ID_PROP,
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_permission("fill_login")?;
        let bot_id = resolve_bot_id(&args)?;
        let host_arg = opt_str(&args, "host", "").trim();
        let host = if !host_arg.is_empty() {
            normalize_host(host_arg).ok_or_else(|| {
                ToolError::Other(format!("invalid host: {host_arg:?}"))
            })?
        } else {
            current_page_host(&bot_id).await.ok_or_else(|| {
                ToolError::Other(
                    "could not determine the current page's host (the bot may not have \
                     a page open) — pass `host` explicitly"
                        .to_string(),
                )
            })?
        };
        let (username, password) = load_saved_login(&host)
            .map_err(ToolError::Other)?
            .ok_or_else(|| {
                ToolError::Other(format!(
                    "no saved login for host '{host}' — the user can add one under \
                     Settings → Browser logins"
                ))
            })?;
        let result = with_browser_state_gate(&bot_id, manager().fill_login(&bot_id, &username, &password))
            .await
            .map_err(|e| {
                let msg = e.to_string();
                if msg.contains("CONTROL_HELD") {
                    ToolError::Other(
                        "cannot fill the saved login: the user is currently controlling \
                         this bot's browser (CONTROL_HELD). Wait until they release \
                         control, then retry."
                            .to_string(),
                    )
                } else {
                    e
                }
            })?;
        let filled = result
            .get("filled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok(json!({ "filled": filled, "host": host, "username": username }))
    }
}

/// Maximum screenshots kept on disk per bot so long computer-use sessions
/// never fill the user's disk.
pub(super) const MAX_BOT_SCREENSHOTS: usize = 20;

/// Validate a viewport pixel coordinate (finite, within 0..=10000).
pub(super) fn parse_coord(args: &Value, key: &str, tool_name: &str) -> Result<f64, ToolError> {
    let v = args.get(key).and_then(Value::as_f64).ok_or_else(|| {
        ToolError::InvalidArgs(format!(
            "{tool_name} needs numeric `{key}` (viewport pixels, 0..=10000)"
        ))
    })?;
    if !v.is_finite() || !(0.0..=10000.0).contains(&v) {
        return Err(ToolError::InvalidArgs(format!(
            "{tool_name} `{key}` must be finite and within 0..=10000, got {v}"
        )));
    }
    Ok(v)
}

/// Save a captured screenshot under `$DIAS_HOME/bots/<bot_id>/browser/screenshots/`
/// and prune oldest captures beyond [`MAX_BOT_SCREENSHOTS`].
pub(super) fn save_bot_screenshot_at(dir: &Path, bytes: &[u8], ext: &str) -> Result<PathBuf, ToolError> {
    std::fs::create_dir_all(dir)?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    static SHOT_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let filename = format!("shot-{ms:016}-{seq:04}.{ext}");
    let path = dir.join(filename);
    std::fs::write(&path, bytes)?;

    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("shot-"))
            .collect();
        if names.len() > MAX_BOT_SCREENSHOTS {
            names.sort();
            let drop_n = names.len() - MAX_BOT_SCREENSHOTS;
            for old in names.into_iter().take(drop_n) {
                let _ = std::fs::remove_file(dir.join(old));
            }
        }
    }
    Ok(path)
}

pub struct BrowserScreenshot;
#[async_trait]
impl Tool for BrowserScreenshot {
    fn name(&self) -> &str {
        "browser_screenshot"
    }
    fn description(&self) -> &str {
        "Capture a visual screenshot of the bot's current browser page and save it inside the \
         bot's own directory. Use when DOM snapshots miss visual layout — canvas, WebGL, charts, \
         cross-origin iframes, or custom widgets — or to find pixel coordinates (x, y) for \
         browser_click_at / browser_drag. Defaults to viewport capture (`full_page: false`) so \
         image pixels match viewport coordinates 1:1. Pass optional `question` to immediately \
         inspect the screenshot with the current vision model in the same call (including exact \
         pixel coordinates). Never dumps raw base64 into the conversation."
    }
    fn schema(&self) -> Value {
        let mut s = schema_of(
            &[
                (
                    "full_page",
                    "boolean",
                    "Capture full scrollable page (true) or visible viewport (false, default — matches browser_click_at coordinates 1:1)",
                ),
                (
                    "format",
                    "string",
                    "Image format: \"png\" (default, lossless) or \"jpeg\" (smaller/faster)",
                ),
                (
                    "question",
                    "string",
                    "Optional vision prompt to analyze the screenshot immediately (e.g. \"Find the (x, y) pixel center of the Play button\")",
                ),
                BOT_ID_PROP,
            ],
            &[],
        );
        s["properties"]["format"]["enum"] = json!(["png", "jpeg"]);
        s["properties"]["format"]["default"] = json!("png");
        s["properties"]["full_page"]["default"] = json!(false);
        s
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = resolve_bot_id(&args)?;
        let full_page = opt_bool(&args, "full_page", false);
        let format = opt_str(&args, "format", "png").trim().to_ascii_lowercase();
        if !matches!(format.as_str(), "png" | "jpeg") {
            return Err(ToolError::InvalidArgs(format!(
                "browser_screenshot `format` must be \"png\" or \"jpeg\", got {format:?}"
            )));
        }
        let question = args
            .get("question")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty());

        let raw = manager()
            .call(
                "screenshot",
                json!({ "bot_id": bot_id, "full_page": full_page, "format": format }),
            )
            .await?;

        let b64 = raw
            .get("image_base64")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::Other("browser_screenshot: sidecar returned no image data".into()))?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| ToolError::Encoding(format!("browser_screenshot: bad base64 ({e})")))?;
        let ext = if format == "jpeg" { "jpg" } else { "png" };
        let mime = if format == "jpeg" { "image/jpeg" } else { "image/png" };
        let dir = bot_profile_dir(&bot_id).join("screenshots");
        let saved = save_bot_screenshot_at(&dir, &bytes, ext)?;

        let width = raw.get("width").cloned().unwrap_or(Value::Null);
        let height = raw.get("height").cloned().unwrap_or(Value::Null);
        let viewport_width = raw.get("viewport_width").cloned().unwrap_or(Value::Null);
        let viewport_height = raw.get("viewport_height").cloned().unwrap_or(Value::Null);

        let mut out = json!({
            "ok": true,
            "bot_id": bot_id,
            "path": saved.to_string_lossy(),
            "format": format,
            "bytes": bytes.len(),
            "width": width,
            "height": height,
            "viewport_width": viewport_width,
            "viewport_height": viewport_height,
            "url": raw.get("url").and_then(Value::as_str).unwrap_or(""),
            "title": raw.get("title").and_then(Value::as_str).unwrap_or(""),
            "full_page": full_page,
            "truncated": raw.get("truncated").and_then(Value::as_bool).unwrap_or(false),
        });

        if let Some(q) = question {
            let prompt = match (width.as_u64(), height.as_u64()) {
                (Some(w), Some(h)) => format!(
                    "Browser screenshot ({w}x{h} CSS pixels; origin (0,0) is top-left). {q}"
                ),
                _ => q.to_string(),
            };
            match crate::tools::vision::analyze_image_bytes(&bytes, mime, &prompt).await {
                Ok(analysis) => {
                    out["analysis"] = json!(analysis);
                }
                Err(e) => {
                    out["analysis_error"] = json!(e.to_string());
                }
            }
        }
        Ok(out)
    }
}

pub struct BrowserClickAt;
#[async_trait]
impl Tool for BrowserClickAt {
    fn name(&self) -> &str {
        "browser_click_at"
    }
    fn description(&self) -> &str {
        "Click at explicit viewport pixel coordinates (x, y) on the bot's browser page — the \
         computer-use fallback when an element is inside a canvas, WebGL view, cross-origin \
         iframe, or custom widget missing from browser_snapshot refs. Prefer browser_click with \
         a ref whenever a DOM ref exists. Take a viewport browser_screenshot first to read \
         coordinates accurately. Supports left (default), right, middle button and click_count \
         1 or 2 (double-click). Returns a fresh snapshot plus `clicked_at` and `change`."
    }
    fn schema(&self) -> Value {
        let mut s = schema_of(
            &[
                ("x", "number", "Horizontal viewport coordinate in CSS pixels (0 = left edge)"),
                ("y", "number", "Vertical viewport coordinate in CSS pixels (0 = top edge)"),
                ("button", "string", "Mouse button: \"left\" (default), \"right\", or \"middle\""),
                ("click_count", "integer", "1 for single click (default), 2 for double-click"),
                BOT_ID_PROP,
            ],
            &["x", "y"],
        );
        s["properties"]["button"]["enum"] = json!(["left", "right", "middle"]);
        s["properties"]["button"]["default"] = json!("left");
        s["properties"]["click_count"]["default"] = json!(1);
        s
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let x = parse_coord(&args, "x", "browser_click_at")?;
        let y = parse_coord(&args, "y", "browser_click_at")?;
        let button = opt_str(&args, "button", "left").trim().to_ascii_lowercase();
        if !matches!(button.as_str(), "left" | "right" | "middle") {
            return Err(ToolError::InvalidArgs(format!(
                "browser_click_at `button` must be \"left\", \"right\" or \"middle\", got {button:?}"
            )));
        }
        let click_count = match args.get("click_count") {
            None | Some(Value::Null) => 1u64,
            Some(v) => v.as_u64().filter(|&n| n == 1 || n == 2).ok_or_else(|| {
                ToolError::InvalidArgs(
                    "browser_click_at `click_count` must be 1 or 2".to_string(),
                )
            })?,
        };
        let bot_id = resolve_bot_id(&args)?;
        let mut result = gated_state_call(
            &bot_id,
            "click_at",
            json!({
                "x": x,
                "y": y,
                "button": button,
                "click_count": click_count,
                "bot_id": bot_id,
            }),
        )
        .await?;
        attach_hidden_instructions_warning(&mut result);
        Ok(result)
    }
}

pub struct BrowserDrag;
#[async_trait]
impl Tool for BrowserDrag {
    fn name(&self) -> &str {
        "browser_drag"
    }
    fn description(&self) -> &str {
        "Drag the mouse pointer from viewport coordinate (from_x, from_y) to (to_x, to_y) on \
         the bot's browser page — for sliders, kanban boards, map panning, or canvas drawing. \
         Take a viewport browser_screenshot first to read coordinates. Returns a fresh snapshot \
         plus `dragged` and `change`."
    }
    fn schema(&self) -> Value {
        let mut s = schema_of(
            &[
                ("from_x", "number", "Start X coordinate in viewport CSS pixels"),
                ("from_y", "number", "Start Y coordinate in viewport CSS pixels"),
                ("to_x", "number", "End X coordinate in viewport CSS pixels"),
                ("to_y", "number", "End Y coordinate in viewport CSS pixels"),
                ("steps", "integer", "Intermediate pointer move steps (1..50, default 10)"),
                BOT_ID_PROP,
            ],
            &["from_x", "from_y", "to_x", "to_y"],
        );
        s["properties"]["steps"]["default"] = json!(10);
        s
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let from_x = parse_coord(&args, "from_x", "browser_drag")?;
        let from_y = parse_coord(&args, "from_y", "browser_drag")?;
        let to_x = parse_coord(&args, "to_x", "browser_drag")?;
        let to_y = parse_coord(&args, "to_y", "browser_drag")?;
        let steps = match args.get("steps") {
            None | Some(Value::Null) => 10u64,
            Some(v) => v.as_u64().filter(|&n| (1..=50).contains(&n)).ok_or_else(|| {
                ToolError::InvalidArgs(
                    "browser_drag `steps` must be an integer between 1 and 50".to_string(),
                )
            })?,
        };
        let bot_id = resolve_bot_id(&args)?;
        let mut result = gated_state_call(
            &bot_id,
            "drag",
            json!({
                "from_x": from_x,
                "from_y": from_y,
                "to_x": to_x,
                "to_y": to_y,
                "steps": steps,
                "bot_id": bot_id,
            }),
        )
        .await?;
        attach_hidden_instructions_warning(&mut result);
        Ok(result)
    }
}

pub struct BrowserKey;
#[async_trait]
impl Tool for BrowserKey {
    fn name(&self) -> &str {
        "browser_key"
    }
    fn description(&self) -> &str {
        "Press a keyboard key or shortcut on the bot's browser page (Playwright key syntax, \
         e.g. \"Enter\", \"Escape\", \"Tab\", \"ArrowDown\", \"Backspace\", \"Control+a\", \
         \"Meta+k\"), wait for the page to settle, and return a fresh snapshot plus \
         `key_pressed`. Use for modals, command palettes, canvas apps, or controls that react \
         to keyboard shortcuts."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "key",
                    "string",
                    "Playwright key name or chord (max 64 chars), e.g. \"Escape\", \"Enter\", \"Control+a\"",
                ),
                BOT_ID_PROP,
            ],
            &["key"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let raw_key = req_str(&args, "key")?;
        let key = raw_key.trim();
        if key.is_empty() || key.len() > 64 {
            return Err(ToolError::InvalidArgs(
                "browser_key `key` must be a non-empty Playwright key name (max 64 chars)"
                    .to_string(),
            ));
        }
        let bot_id = resolve_bot_id(&args)?;
        let mut result =
            gated_state_call(&bot_id, "key", json!({ "key": key, "bot_id": bot_id })).await?;
        attach_hidden_instructions_warning(&mut result);
        Ok(result)
    }
}
