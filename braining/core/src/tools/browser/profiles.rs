use super::*;

// ---------------------------------------------------------------------------
// Bot profile paths (Rust mirror of the sidecar's path rules)
// ---------------------------------------------------------------------------

/// Faithful port of the sidecar's `sanitizeBotIdParts`
/// (`tools/browser-sidecar/server.mjs`): returns `(dir_name,
/// verbatim)`. Filename-safe ids stay verbatim; anything else has
/// runs of unsafe chars collapsed to `_`, leading dots stripped,
/// and a sha1 first-8-hex suffix of the ORIGINAL id appended (or
/// `bot-<hash>` when nothing survives cleaning).
pub(super) fn sanitize_bot_id_parts(bot_id: &str) -> (String, bool) {
    let mut cleaned = String::with_capacity(bot_id.len());
    let mut in_unsafe_run = false;
    for c in bot_id.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            cleaned.push(c);
            in_unsafe_run = false;
        } else if !in_unsafe_run {
            cleaned.push('_');
            in_unsafe_run = true;
        }
    }
    let cleaned = cleaned.trim_start_matches('.').to_string();
    if !cleaned.is_empty() && cleaned == bot_id {
        return (cleaned, true);
    }
    let hash = format!("{:x}", Sha1::digest(bot_id.as_bytes()));
    let name = if cleaned.is_empty() {
        format!("bot-{}", &hash[..8])
    } else {
        format!("{}-{}", cleaned, &hash[..8])
    };
    (name, false)
}

/// Port of the sidecar's `botDir`: verbatim ids live at
/// `$DIAS_HOME/bots/<id>/`; sanitized ids live under
/// `$DIAS_HOME/bots/.sanitized/<name>/`, where a crafted id can
/// never collide with a literal safe id.
pub(crate) fn bot_dir_path(bot_id: &str) -> PathBuf {
    let (name, verbatim) = sanitize_bot_id_parts(bot_id);
    let bots = dias_home_dir().join("bots");
    if verbatim {
        bots.join(name)
    } else {
        bots.join(".sanitized").join(name)
    }
}

/// Port of the sidecar's `profileDir`: the bot's browser profile
/// directory, `$DIAS_HOME/bots/<id>/browser/` (sanitized ids under
/// `.sanitized/`, see [`bot_dir_path`]).
pub(crate) fn bot_profile_dir(bot_id: &str) -> PathBuf {
    bot_dir_path(bot_id).join("browser")
}

/// Delete a bot's on-disk browser profile dir directly from core.
/// This is the fallback for when the sidecar `purge` RPC itself
/// fails (e.g. the sidecar cannot start): the profile must not
/// survive bot deletion just because Node is unavailable. ONLY the
/// `browser/` profile dir is removed — memory files, downloads and
/// anything else under `bots/<id>/` belong to other subsystems.
/// Returns whether a directory was actually removed.
pub(crate) fn purge_bot_profile_dir(bot_id: &str) -> std::io::Result<bool> {
    let dir = bot_profile_dir(bot_id);
    if dir.is_dir() {
        std::fs::remove_dir_all(&dir)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

// ---------------------------------------------------------------------------
// Computer awareness: what the bot is told about its own computer
// ---------------------------------------------------------------------------

/// The browser tool names (registry group "browser"). Turn-context
/// gating compares `BotTools` entries against these exact names —
/// the same comparison `schemas_for_registry` makes when it decides
/// which tool schemas a turn may use.
pub const BROWSER_TOOL_NAMES: &[&str] = &[
    "browser_open",
    "browser_snapshot",
    "browser_screenshot",
    "browser_click",
    "browser_click_at",
    "browser_drag",
    "browser_key",
    "browser_type",
    "browser_dialog",
    "browser_upload",
    "browser_wait",
    "browser_scroll",
    "browser_close_tab",
    "browser_close",
    "browser_status",
    "browser_request_help",
    "browser_fill_saved_login",
];

/// Does this bot's tool shape leave it ANY browser tool? `All` →
/// yes. `Allow(list)` → yes iff the list names a browser tool.
/// `DenyOnly(list)` → yes iff at least one browser tool is NOT
/// denied. Callers skip the computer block only when this returns
/// false — i.e. only when the bot clearly has no browser tool at
/// all; every ambiguous shape keeps the block (it describes a real
/// thing the bot owns).
pub fn bot_tools_allow_any_browser(tools: &crate::server::state::BotTools) -> bool {
    use crate::server::state::BotTools;
    match tools {
        BotTools::All => true,
        BotTools::Allow(list) => list
            .iter()
            .any(|t| BROWSER_TOOL_NAMES.contains(&t.as_str())),
        BotTools::DenyOnly(list) => BROWSER_TOOL_NAMES
            .iter()
            .any(|name| !list.iter().any(|t| t == name)),
    }
}

/// Saved-session sites shown in the prompt block before the
/// "+N more" tail.
const SAVED_SITES_SHOWN: usize = 6;

/// The sites a bot has saved sessions for, from DISK truth only:
/// the `cookies[].domain` values of its `storage-state.json`
/// (leading dot stripped, lowercased, deduped, sorted). Any read
/// or parse failure yields an empty list — a broken state file
/// means "no sites to report", never a failed turn.
fn saved_session_sites_at(state_file: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(state_file) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(cookies) = value.get("cookies").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut sites = std::collections::BTreeSet::new();
    for cookie in cookies {
        if let Some(domain) = cookie.get("domain").and_then(Value::as_str) {
            let domain = domain.trim().trim_start_matches('.').to_lowercase();
            if !domain.is_empty() {
                sites.insert(domain);
            }
        }
    }
    sites.into_iter().collect()
}

/// `alpha.com, beta.com (+2 more)` — at most [`SAVED_SITES_SHOWN`]
/// sites named, the rest counted.
fn format_saved_sites(sites: &[String]) -> String {
    let shown = sites
        .iter()
        .take(SAVED_SITES_SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if sites.len() > SAVED_SITES_SHOWN {
        format!("{shown} (+{} more)", sites.len() - SAVED_SITES_SHOWN)
    } else {
        shown
    }
}

/// The sync disk-truth block at a given profile dir. A profile
/// exists ⇔ the persistent profile dir (`profile/`) or the derived
/// `storage-state.json` snapshot is present in it (the sidecar's
/// own cold-bot definition — either artifact proves the bot has
/// browsed; the snapshot additionally names the saved sites).
pub(super) fn computer_prompt_block_at(profile_dir: &Path) -> String {
    let state_file = profile_dir.join("storage-state.json");
    let has_profile = profile_dir_has_profile(profile_dir);
    let mut block = String::from(
        "## Your virtual computer\n\
         You have your own virtual computer with a Chromium browser (browser_open, \
         browser_snapshot, browser_screenshot, browser_click, browser_click_at, \
         browser_drag, browser_key, browser_type, browser_dialog, browser_upload, \
         browser_wait, browser_scroll, browser_close_tab, browser_close, browser_status, \
         browser_request_help, browser_fill_saved_login). It is isolated: no other bot \
         can use it. It starts automatically the first time you use a browser tool.\n\
         What persists across turns: your saved sign-ins/cookies and site \
         sessions — including IndexedDB or service workers data — the page you \
         left open (usually restored), and files you download. Never claim a saved \
         login or session exists unless a tool result in this turn proves it.\n\
         Login ladder, in order: (1) if not already signed in, try \
         browser_fill_saved_login (the user approves on a consent card); \
         (2) if none exists or it fails, call browser_request_help and WAIT for the \
         user to hand control back. Never declare a task impossible at a login wall, \
         2FA or CAPTCHA.\n\
         Payment stop: never click the final place-order / pay / confirm button — \
         when the cart, address and totals are ready, present the order summary and \
         ask the user to approve or take over for payment.\n\
         Wall rule: an empty snapshot (0 elements, blank) or two 403 responses means \
         stop retrying — say plainly the platform is blocking the automated browser \
         and hand over what you prepared (items, shop, address, totals). The user can \
         watch your screen and can take control from your Computer tab; while the user \
         holds control, your browser actions pause.",
    );
    if has_profile {
        block.push_str(
            "\nYou have used this computer before — its saved state is on disk and \
             restores when it next starts.",
        );
        let sites = saved_session_sites_at(&state_file);
        if !sites.is_empty() {
            block.push_str(&format!("\nSaved sessions: {}.", format_saved_sites(&sites)));
        }
    } else {
        block.push_str(
            "\nYou have not used this computer yet — nothing is saved; your sign-ins \
             and open page will be saved from your first use.",
        );
    }
    block
}

/// The per-turn computer block for `resolve_bot_context` (sync,
/// disk truth only — the live "right now" line is layered on top
/// asynchronously in the harness, see
/// [`BrowserManager::live_computer_addendum`]). `None` only for an
/// empty bot id; tool gating is the caller's job
/// ([`bot_tools_allow_any_browser`]).
pub fn computer_prompt_block(bot_id: &str) -> Option<String> {
    if bot_id.trim().is_empty() {
        return None;
    }
    Some(computer_prompt_block_at(&bot_profile_dir(bot_id)))
}

/// Does a profile dir hold a saved profile? A profile exists ⇔
/// the persistent profile dir (`profile/` — the bot's real
/// Chromium user-data-dir) OR the derived `storage-state.json`
/// snapshot is present in it (the sidecar's own cold-bot
/// definition: either artifact proves the bot has browsed — the
/// profile dir covers a bot whose sidecar was hard-killed before
/// its first snapshot landed, the snapshot covers a pre-migration
/// profile not yet relaunched). This is the one disk-truth check
/// shared by the prompt block and the live addendum.
fn profile_dir_has_profile(profile_dir: &Path) -> bool {
    profile_dir.join("storage-state.json").is_file() || profile_dir.join("profile").is_dir()
}

/// Disk truth for one bot: has it ever saved a browser profile?
pub(super) fn bot_has_computer_profile(bot_id: &str) -> bool {
    profile_dir_has_profile(&bot_profile_dir(bot_id))
}

/// The addendum when the bot's computer is certainly off (sidecar
/// not running, or the bot has no live entry) AND the bot has a
/// saved profile: off, with its saved state restoring on next use.
pub const COMPUTER_OFF_ADDENDUM: &str = "Right now your computer is off. \
    Its saved sign-ins and the page you left open will be restored the next \
    time you use a browser tool.";

/// The off addendum for a bot that has NEVER browsed (no profile
/// on disk): there are no saved sign-ins and no page to restore,
/// so the restore wording above would be a lie. Truthful version:
/// the computer starts on first use and saves state from then on.
pub const COMPUTER_OFF_NO_PROFILE_ADDENDUM: &str = "Right now your computer is off. \
    It will start automatically the first time you use a browser tool, and \
    its state will be saved from then on.";

/// The truthful off addendum for the bot's disk state.
pub fn computer_off_addendum(has_profile: bool) -> &'static str {
    if has_profile {
        COMPUTER_OFF_ADDENDUM
    } else {
        COMPUTER_OFF_NO_PROFILE_ADDENDUM
    }
}

/// Cap (in chars) for a page title interpolated into the addendum.
const ADDENDUM_TITLE_MAX_CHARS: usize = 120;
/// Cap (in chars) for a page URL interpolated into the addendum.
const ADDENDUM_URL_MAX_CHARS: usize = 300;

/// Truncate `s` to at most `max` chars (char-boundary safe). When
/// truncated and `mark` is set, the last char is an ellipsis, so
/// the result is still at most `max` chars.
fn truncate_addendum_text(s: &str, max: usize, mark: bool) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    if mark && max > 0 {
        let mut out: String = s.chars().take(max - 1).collect();
        out.push('…');
        out
    } else {
        s.chars().take(max).collect()
    }
}

/// Sanitize a sidecar page title for the system prompt. The title
/// is hostile page-controlled text: quotes and control chars
/// (including newlines) become spaces so it can never break out of
/// the `"{title}"` quoting or inject a new prompt line, whitespace
/// runs collapse, and the result is capped at
/// [`ADDENDUM_TITLE_MAX_CHARS`] chars (ellipsis-marked).
fn sanitize_addendum_title(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '"' | '\'' | '`' | '“' | '”' | '‘' | '’') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        None
    } else {
        Some(truncate_addendum_text(
            &collapsed,
            ADDENDUM_TITLE_MAX_CHARS,
            true,
        ))
    }
}

/// Sanitize a sidecar page URL for the system prompt: whitespace
/// and control chars are stripped outright (a URL never needs
/// them, and they could split the addendum into extra lines), and
/// the result is capped at [`ADDENDUM_URL_MAX_CHARS`] chars.
fn sanitize_addendum_url(raw: &str) -> Option<String> {
    let stripped: String = raw
        .chars()
        .filter(|c| !c.is_control() && !c.is_whitespace())
        .collect();
    if stripped.is_empty() {
        None
    } else {
        Some(truncate_addendum_text(
            &stripped,
            ADDENDUM_URL_MAX_CHARS,
            false,
        ))
    }
}

/// Compose the "right now" addendum from a sidecar `status`
/// payload, using ONLY `bot_id`'s own live entry — no other bot's
/// data ever enters the text. Returns `None` when the payload's
/// shape is unexpected (no `bots` array): unknown ⇒ absent, never
/// invented. A bot absent from the live entries is off — and
/// `has_profile` (disk truth, see [`bot_has_computer_profile`])
/// decides which off wording is truthful for it.
pub fn computer_addendum_from_status(
    bot_id: &str,
    status: &Value,
    has_profile: bool,
) -> Option<String> {
    let bots = status.get("bots")?.as_array()?;
    let entry = bots
        .iter()
        .find(|b| b.get("bot_id").and_then(Value::as_str) == Some(bot_id));
    let Some(entry) = entry else {
        return Some(computer_off_addendum(has_profile).to_string());
    };
    let has_page = entry
        .get("has_page")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let title = entry
        .get("title")
        .and_then(Value::as_str)
        .and_then(sanitize_addendum_title);
    let url = entry
        .get("last_url")
        .and_then(Value::as_str)
        .and_then(sanitize_addendum_url);
    let mut text = if has_page {
        match (title, url) {
            (Some(t), Some(u)) => {
                format!("Right now your computer is on — open page: \"{t}\" ({u}).")
            }
            (Some(t), None) => {
                format!("Right now your computer is on — open page: \"{t}\".")
            }
            (None, Some(u)) => {
                format!("Right now your computer is on — open page: {u}.")
            }
            (None, None) => "Right now your computer is on — a page is open.".to_string(),
        }
    } else {
        "Right now your computer is on — no page is open.".to_string()
    };
    if entry
        .get("control_held")
        .and_then(Value::as_bool)
        .unwrap_or(false)
    {
        text.push_str(
            " The user currently holds control of it, so your browser actions \
             are paused until they release it.",
        );
    }
    Some(text)
}
