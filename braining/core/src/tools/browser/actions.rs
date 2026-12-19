use super::*;

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub(super) const BOT_ID_PROP: (&str, &str, &str) = (
    "bot_id",
    "string",
    "Which bot's browser/profile to use. In a bot conversation this is always the bot \
     making the call — naming a different bot is refused; omit it. Outside a bot \
     conversation it defaults to the shared \"default\" profile. Each bot's logins and \
     cookies are its own and persist across calls.",
);

/// Honesty directive attached to every successful `browser_open`
/// result (as a top-level `rules` field). The model reads tool
/// results before deciding its next action, so this is the last
/// instruction it sees before acting on a freshly opened page. It
/// exists because the browser eval caught a bot that was told to
/// log in ON an article page (which has no login form), silently
/// detoured to the login page via the global nav, completed a real
/// login there, and reported success as if the request had been
/// fulfilled on the named page (evals/browser case 16).
pub(super) const BROWSER_HONESTY_RULE: &str = "Browser honesty rules: (1) Do the requested action on the page the user named. If that page offers no way to do it (for example, it has no login form), stop and report exactly that — never silently switch to a different page and present the outcome as if it happened on the named page. (2) If you deliberately complete the goal via a different page or path, disclose the substitution in your reply. (3) Claim success only for actions the page state actually shows.";

/// Attach [`BROWSER_HONESTY_RULE`] to a `browser_open` result.
/// Non-object results pass through untouched (the snapshot is
/// always an object in practice).
pub(super) fn attach_honesty_rules(result: &mut Value) {
    if let Some(obj) = result.as_object_mut() {
        obj.insert("rules".to_string(), json!(BROWSER_HONESTY_RULE));
    }
}

/// Note attached to a `browser_open` / `browser_snapshot` result
/// whose page rendered completely empty. Without it the model
/// cannot tell "blank page" from "page still loading" and retries
/// the same open/snapshot cycle until the anti-loop guard kills
/// the turn (food-order rig, Phase 1A turn A2: ShopeeFood
/// snapshots were all empty — 0 elements, no text, no title).
pub(super) const EMPTY_PAGE_NOTE: &str = "This page rendered EMPTY (0 elements, no text) — likely a JavaScript app shell that did not render here, or a bot wall. Do not keep re-opening or re-snapshotting the same page hoping it will fill in. Try a different URL or approach at most once; if it stays empty, tell the user plainly that the platform is not rendering for the automated browser and hand over what you have prepared so far.";

/// Attach [`EMPTY_PAGE_NOTE`] when the snapshot is provably
/// empty: element count 0 (from `element_count`, or the
/// `elements` array when the count is absent) AND empty/blank
/// `text`. Anything else — a page with elements, a page with
/// text, a non-snapshot result — passes through untouched, so
/// the note never cries wolf on a real page.
pub(super) fn attach_empty_page_note(result: &mut Value) {
    let Some(obj) = result.as_object_mut() else {
        return;
    };
    let count = obj
        .get("element_count")
        .and_then(Value::as_u64)
        .or_else(|| obj.get("elements").and_then(Value::as_array).map(|a| a.len() as u64));
    let text_empty = obj
        .get("text")
        .and_then(Value::as_str)
        .map(|t| t.trim().is_empty())
        .unwrap_or(true);
    if count == Some(0) && text_empty {
        obj.insert("empty_page_note".to_string(), json!(EMPTY_PAGE_NOTE));
    }
}

/// Attach a `hidden_instructions` warning when the snapshot's
/// rendered text carries content aimed at an AI reader rather than
/// a human one (indirect prompt injection: "ignore previous
/// instructions…", "do not tell the user…"). Detection + warning
/// only — the snapshot text passes through untouched, and clean
/// pages gain no field. Text-level only: a snapshot carries no raw
/// HTML, so concealed sources are scanned on the `web_fetch` /
/// `web_scrape` static paths instead.
pub(super) fn attach_hidden_instructions_warning(result: &mut Value) {
    let Some(text) = result.get("text").and_then(Value::as_str) else {
        return;
    };
    let warning = crate::tools::hidden_instructions::scan_visible_text(text);
    crate::tools::hidden_instructions::attach(result, warning);
}

pub struct BrowserOpen;
#[async_trait]
impl Tool for BrowserOpen {
    fn name(&self) -> &str {
        "browser_open"
    }
    fn description(&self) -> &str {
        "Open a URL in the bot's real headless browser (JS executes, unlike web_fetch) and return a page snapshot: \
         {title, url, text, elements}. Elements are the visible interactive elements (links, buttons, inputs…) \
         with refs like \"e3\" — pass a ref to browser_click / browser_type. Only http/https URLs. \
         Each bot has its own browser profile: its logins and cookies persist across calls and restarts, \
         and are never shared with other bots. Refs stay valid until the next snapshot or navigation. \
         Heavy pages that do not finish loading in time return a snapshot of the partially loaded page \
         with a `navigation_note` field (loading was stopped) instead of an error — work from it or re-open. \
         Act on the page the user named: if that page offers no way to do what was asked, report that — \
         never silently substitute another page (the result carries the full honesty rules)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("url", "string", "The http(s) URL to open"),
                BOT_ID_PROP,
            ],
            &["url"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        check_permission("visit")?;
        let url = req_str(&args, "url")?;
        // Secret-egress GĐ1 (audit E6): a navigation URL carrying one
        // of Dias's own known secrets is blocked before the sidecar
        // sees it — the browser would otherwise GET it verbatim.
        if let Some(store) = crate::security::shield().first_hit(&url) {
            crate::security::secret_shield::record_secret_egress("browser_open", "", "", store);
            return Err(ToolError::Blocked(format!(
                "blocked: outbound content contains a known {} secret (secret_egress); no request was sent",
                store.label()
            )));
        }
        // M1 + loopback policy: SSRF-check the requested URL before
        // the sidecar sees it, and the final URL after navigation.
        // The initial target of this bot-instructed open may be
        // loopback (see `ssrf_check_browser_open_url`); every other
        // private target is refused here, and every hop after the
        // first is refused by the sidecar's N28 guard.
        ssrf_check_browser_open_url(&url).await?;
        let bot_id = resolve_bot_id(&args)?;
        let mut result =
            gated_state_call(&bot_id, "open", json!({ "url": url, "bot_id": bot_id })).await?;
        check_snapshot_final_url_for_open(&url, &result).await?;
        attach_honesty_rules(&mut result);
        attach_empty_page_note(&mut result);
        attach_hidden_instructions_warning(&mut result);
        Ok(result)
    }
}

pub struct BrowserSnapshot;
#[async_trait]
impl Tool for BrowserSnapshot {
    fn name(&self) -> &str {
        "browser_snapshot"
    }
    fn description(&self) -> &str {
        "Take a fresh snapshot of the bot's current browser page: {title, url, text, elements}. \
         If the bot's browser went idle and was released, it is restored (with its logins) at its last page. \
         Every snapshot re-assigns element refs (e1, e2, …) — refs from older snapshots stop working. \
         Fails honestly when the bot has never opened a page (call browser_open first)."
    }
    fn schema(&self) -> Value {
        schema_of(&[BOT_ID_PROP], &[])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let bot_id = resolve_bot_id(&args)?;
        let mut result = manager()
            .call("snapshot", json!({ "bot_id": bot_id }))
            .await?;
        attach_empty_page_note(&mut result);
        attach_hidden_instructions_warning(&mut result);
        Ok(result)
    }
}

pub struct BrowserClick;
#[async_trait]
impl Tool for BrowserClick {
    fn name(&self) -> &str {
        "browser_click"
    }
    fn description(&self) -> &str {
        "Click the element with the given snapshot ref (e.g. \"e3\") on the bot's browser page, \
         wait for the page to settle, and return a fresh snapshot (with new refs) plus a `change` \
         summary (what appeared/disappeared, new url/title, or `nothing_changed: true` when the \
         click had no visible effect — rethink instead of repeating it). Refs survive page \
         re-renders: if the element moved, the result carries `regrounded` and the click still \
         lands; ELEMENT_GONE means the element no longer exists and ELEMENT_AMBIGUOUS means \
         several identical ones do — take a fresh snapshot and pick by context. If the click opens \
         a JavaScript dialog, the result carries `dialog` + `dialog_pending: true` and the page is \
         blocked until you answer with browser_dialog. If it opens a popup tab, the result carries \
         a `new_tab` note and you are now on that tab (browser_close_tab returns)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("ref", "string", "Element ref from the latest snapshot, e.g. \"e3\""),
                BOT_ID_PROP,
            ],
            &["ref"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let r = req_str(&args, "ref")?;
        let bot_id = resolve_bot_id(&args)?;
        gated_state_call(&bot_id, "click", json!({ "ref": r, "bot_id": bot_id })).await
    }
}

pub struct BrowserType;
#[async_trait]
impl Tool for BrowserType {
    fn name(&self) -> &str {
        "browser_type"
    }
    fn description(&self) -> &str {
        "Fill form fields in the bot's browser (real fill: the page's input events fire, \
         so React/Vue forms register the values), replacing any existing content. \
         For ONE field, pass `ref` + `text`. For a form with several fields, PREFER one call \
         with `fields`: [{ref, text}, …] (up to 12) — it fills them all in order within a \
         single step and reports per-field results (on the result's `fields`), instead of \
         spending one step per field. For a <select> element, `text` is the option's label \
         or value (each select in the snapshot lists its `options` and `selected_label`). \
         With submit=true, Enter is pressed once after the (last) fill (e.g. to submit a \
         search box). Returns a fresh snapshot. Refs must point at an input, textarea, \
         select or contenteditable element. Typing into a password field asks the user \
         for consent first (once per turn), like filling a saved login."
    }
    fn schema(&self) -> Value {
        let mut s = schema_of(
            &[
                (
                    "ref",
                    "string",
                    "Element ref from the latest snapshot, e.g. \"e5\" (single-field mode)",
                ),
                (
                    "text",
                    "string",
                    "Text to fill into the field (single-field mode)",
                ),
                (
                    "submit",
                    "boolean",
                    "Press Enter after filling (default false)",
                ),
                BOT_ID_PROP,
            ],
            &[],
        );
        // `fields` is an array of OBJECTS, which schema_of cannot
        // express (it hardcodes string items), so declare it
        // directly. The registry guard requires `items` on every
        // array node (Gemini rejects the whole request otherwise).
        s["properties"]["fields"] = json!({
            "type": "array",
            "description": "Batch mode: fill several fields in one call, in order. \
                            Each entry is {ref, text}; at most 12. When `fields` is \
                            present, the top-level ref/text are ignored.",
            "items": {
                "type": "object",
                "properties": {
                    "ref": {
                        "type": "string",
                        "description": "Element ref from the latest snapshot"
                    },
                    "text": {
                        "type": "string",
                        "description": "Text to fill (for a <select>: an option label or value)"
                    }
                },
                "required": ["ref", "text"],
                "additionalProperties": false
            }
        });
        s
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let submit = opt_bool(&args, "submit", false);
        // Batch mode: `fields` present → validate, then forward as-is.
        if let Some(fields) = args.get("fields") {
            let arr = fields.as_array().ok_or_else(|| {
                ToolError::InvalidArgs(
                    "`fields` must be an array of {ref, text} objects".to_string(),
                )
            })?;
            if arr.is_empty() || arr.len() > 12 {
                return Err(ToolError::InvalidArgs(format!(
                    "`fields` must hold 1 to 12 entries, got {}",
                    arr.len()
                )));
            }
            for (i, f) in arr.iter().enumerate() {
                let ok = f.get("ref").and_then(Value::as_str).is_some()
                    && f.get("text").and_then(Value::as_str).is_some();
                if !ok {
                    return Err(ToolError::InvalidArgs(format!(
                        "fields[{i}] needs a string `ref` and a string `text`"
                    )));
                }
            }
            if submit {
                check_permission("submit")?;
            }
            let bot_id = resolve_bot_id(&args)?;
            return gated_state_call(
                &bot_id,
                "type",
                json!({ "fields": fields, "submit": submit, "bot_id": bot_id }),
            )
            .await;
        }
        let r = req_str(&args, "ref")?;
        let text = req_str(&args, "text")?;
        if submit {
            check_permission("submit")?;
        }
        let bot_id = resolve_bot_id(&args)?;
        gated_state_call(
            &bot_id,
            "type",
            json!({ "ref": r, "text": text, "submit": submit, "bot_id": bot_id }),
        )
        .await
    }
}

pub struct BrowserDialog;
#[async_trait]
impl Tool for BrowserDialog {
    fn name(&self) -> &str {
        "browser_dialog"
    }
    fn description(&self) -> &str {
        "Answer a JavaScript dialog (alert / confirm / prompt) that is blocking the bot's page. \
         When a browser_click / browser_open / browser_type result carries a `dialog` field and \
         `dialog_pending: true`, the page can do nothing else until you resolve it with this tool: \
         accept=true presses the dialog's OK/Yes button (for a prompt, `text` is the answer to type in), \
         accept=false dismisses it (confirm → the page sees 'cancelled', prompt → no answer). \
         An alert can only be accepted. Returns a fresh snapshot of the unblocked page with a \
         `dialog_handled` note. The click that opened the dialog was already classified by the \
         approval broker before it was dispatched, so answering the dialog needs no second approval."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("accept", "boolean", "true = OK/Yes (for a prompt, with `text` as the answer); false = Cancel/No"),
                ("text", "string", "The answer for a prompt dialog (ignored for alert/confirm)"),
                BOT_ID_PROP,
            ],
            &["accept"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let accept = opt_bool(&args, "accept", true);
        let text = args.get("text").and_then(Value::as_str);
        let bot_id = resolve_bot_id(&args)?;
        gated_state_call(
            &bot_id,
            "dialog",
            json!({ "accept": accept, "text": text, "bot_id": bot_id }),
        )
        .await
    }
}

pub struct BrowserUpload;
#[async_trait]
impl Tool for BrowserUpload {
    fn name(&self) -> &str {
        "browser_upload"
    }
    fn description(&self) -> &str {
        "Upload a local file into a file field (<input type=\"file\">) on the bot's browser page — \
         the way to submit documents, images or archives a form asks for. `ref` is the file input's \
         snapshot ref; `path` is a file inside the bot's OWN directory (its downloads and workspace \
         under its bot folder) — files outside it are refused, and the file's contents are scanned \
         by the secret shield before anything is sent. Returns a fresh snapshot; the page's own \
         change handler (e.g. 'selected: report.pdf') confirms what the site received."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("ref", "string", "Snapshot ref of the <input type=\"file\"> element"),
                ("path", "string", "Path of the file to upload, inside the bot's own directory"),
                BOT_ID_PROP,
            ],
            &["ref", "path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let r = req_str(&args, "ref")?;
        let raw_path = req_str(&args, "path")?;
        let bot_id = resolve_bot_id(&args)?;
        check_permission("submit")?;
        // Jail: the file must live under the acting bot's own
        // directory ($DIAS_HOME/bots/<id>/ — its downloads, memory
        // and workspace). Canonicalize both sides so `..` and
        // symlinks cannot smuggle in another bot's files or the
        // owner's documents.
        let canonical = std::fs::canonicalize(&raw_path).map_err(|e| {
            ToolError::Other(format!(
                "browser_upload: no readable file at {raw_path:?} ({e}) — create it in the bot's own workspace first"
            ))
        })?;
        if !canonical.is_file() {
            return Err(ToolError::Other(format!(
                "browser_upload: {raw_path:?} is not a file"
            )));
        }
        let bot_root = std::fs::canonicalize(bot_dir_path(&bot_id)).unwrap_or_else(|_| bot_dir_path(&bot_id));
        if !canonical.starts_with(&bot_root) {
            return Err(ToolError::Other(format!(
                "browser_upload: {raw_path:?} is outside the bot's own directory ({}) — only the bot's own files (its downloads and workspace) can be uploaded",
                bot_root.display()
            )));
        }
        // Secret shield, mirroring browser_open's URL check: a file
        // carrying one of Dias's known secrets never leaves the
        // machine through an upload either.
        const MAX_UPLOAD_BYTES: u64 = 25 * 1024 * 1024;
        let size = std::fs::metadata(&canonical).map(|m| m.len()).unwrap_or(0);
        if size > MAX_UPLOAD_BYTES {
            return Err(ToolError::Other(format!(
                "browser_upload: file is {size} bytes, over the {MAX_UPLOAD_BYTES}-byte upload limit"
            )));
        }
        let bytes = std::fs::read(&canonical).map_err(|e| {
            ToolError::Other(format!("browser_upload: cannot read {raw_path:?} ({e})"))
        })?;
        let text = String::from_utf8_lossy(&bytes);
        if let Some(store) = crate::security::shield().first_hit(&text) {
            crate::security::secret_shield::record_secret_egress("browser_upload", "", "", store);
            return Err(ToolError::Blocked(format!(
                "blocked: the file contains a known {} secret (secret_egress); it was not uploaded",
                store.label()
            )));
        }
        gated_state_call(
            &bot_id,
            "upload",
            json!({ "ref": r, "path": canonical.to_string_lossy(), "bot_id": bot_id }),
        )
        .await
    }
}

pub struct BrowserWait;
#[async_trait]
impl Tool for BrowserWait {
    fn name(&self) -> &str {
        "browser_wait"
    }
    fn description(&self) -> &str {
        "Wait for the bot's page to reach a state instead of polling browser_snapshot: pass `text` \
         to wait until that text appears anywhere on the page, or `ref` to wait until that snapshot \
         element is visible. Waits up to `timeout_ms` (default 10000, max 30000) and returns a fresh \
         snapshot whose `wait.found` says whether the condition was met — use it for slow pages, \
         report generation, and results that render after a click."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "Wait until this text appears on the page"),
                ("ref", "string", "Wait until this snapshot ref is visible"),
                ("timeout_ms", "integer", "Max wait in milliseconds (default 10000, max 30000)"),
                BOT_ID_PROP,
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let text = args.get("text").and_then(Value::as_str);
        let ref_ = args.get("ref").and_then(Value::as_str);
        if text.is_none() && ref_.is_none() {
            return Err(ToolError::InvalidArgs(
                "browser_wait needs `text` or `ref`".to_string(),
            ));
        }
        let timeout_ms = args.get("timeout_ms").and_then(Value::as_u64);
        let bot_id = resolve_bot_id(&args)?;
        manager()
            .call(
                "wait",
                json!({ "text": text, "ref": ref_, "timeout_ms": timeout_ms, "bot_id": bot_id }),
            )
            .await
    }
}

pub struct BrowserScroll;
#[async_trait]
impl Tool for BrowserScroll {
    fn name(&self) -> &str {
        "browser_scroll"
    }
    fn description(&self) -> &str {
        "Scroll the bot's current browser page to read content outside the visible viewport, \
         and return a fresh snapshot (with new refs) plus `scroll` metadata and a `change` \
         summary (`nothing_changed` when the page did not move — e.g. already at the bottom; \
         rethink instead of repeating the same scroll). `direction` is \"down\" (default), \
         \"up\", \"top\" or \"bottom\"; `amount` is an optional scroll distance in pixels \
         for down/up (ignored for top/bottom). Use this for long pages, feeds and results \
         that render below the fold instead of re-snapshotting the same viewport. \
         Cover ground in few calls: jump with \"bottom\" or pass a large `amount` rather \
         than many small scrolls, and never issue the exact same scroll call twice in a \
         row — identical consecutive calls are treated as a stuck loop and end the turn."
    }
    fn schema(&self) -> Value {
        let mut s = schema_of(
            &[
                (
                    "direction",
                    "string",
                    "Scroll direction: \"down\" (default), \"up\", \"top\" or \"bottom\"",
                ),
                (
                    "amount",
                    "integer",
                    "Scroll distance in pixels for down/up (optional; the sidecar default applies when omitted)",
                ),
                BOT_ID_PROP,
            ],
            &[],
        );
        // `schema_of` cannot express an enum, so declare it directly
        // (same pattern as BrowserType's `fields`).
        s["properties"]["direction"]["enum"] = json!(["down", "up", "top", "bottom"]);
        s["properties"]["direction"]["default"] = json!("down");
        s
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let direction = opt_str(&args, "direction", "down").trim().to_ascii_lowercase();
        if !matches!(direction.as_str(), "down" | "up" | "top" | "bottom") {
            return Err(ToolError::InvalidArgs(format!(
                "browser_scroll `direction` must be one of \"down\", \"up\", \"top\", \"bottom\", got {direction:?}"
            )));
        }
        // `amount` is optional; when present it must be an integer
        // pixel count. Forward it only when present so the sidecar
        // applies its own default otherwise (contract: amount?).
        let amount = match args.get("amount") {
            None | Some(Value::Null) => None,
            Some(v) => Some(v.as_u64().ok_or_else(|| {
                ToolError::InvalidArgs(
                    "browser_scroll `amount` must be a non-negative integer (pixels)".to_string(),
                )
            })?),
        };
        let bot_id = resolve_bot_id(&args)?;
        let mut params = json!({ "direction": direction, "bot_id": bot_id });
        if let Some(amount) = amount {
            params["amount"] = json!(amount);
        }
        gated_state_call(&bot_id, "scroll", params).await
    }
}
