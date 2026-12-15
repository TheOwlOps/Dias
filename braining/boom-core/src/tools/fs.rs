//! Filesystem tools — Rust port of `agent/src/tools/fileops.py` (and the
//! file helpers in `file_ops.py`).
//!
//! Safety: every path is resolved against an allowed root and rejected
//! unless the canonical path stays inside that root. The root is the
//! acting bot's own machine workspace (NativeSandbox:
//! `$BOOM_HOME/bots/<bot_id>/machine/workspace`) during a bot turn —
//! each bot works inside its own machine, never loose on the user's
//! OS — or, outside a bot turn, `$BOOM_TOOL_ROOT` when set (mainly
//! tests) and the process working directory otherwise. One route
//! installs its own override ([`FS_JAIL_OVERRIDE`], secret-shield
//! F1): `/api/tools/run` pins execution to a dedicated machine
//! workspace so the `$BOOM_HOME` store is never reachable through it.
//! This mirrors the `_resolve_safe` guard in `fileops.py`.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::Value;

use super::{opt_bool, opt_str, opt_u64, req_str, schema_of, Tool, ToolError};
use crate::server::state::boom_home_dir;

/// Allowed root for all file operations.
pub(crate) fn tools_root() -> PathBuf {
    if let Ok(dir) = std::env::var("BOOM_TOOL_ROOT") {
        PathBuf::from(dir)
    } else {
        std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
    }
}

tokio::task_local! {
    /// Route-scoped fs jail override (secret-shield F1). Set ONLY by
    /// the `/api/tools/run` handler, around classify + execute: while
    /// set, [`active_root`] / [`jail_roots`] resolve to exactly this
    /// root — ahead of `$BOOM_TOOL_ROOT`, ahead of the bot-turn
    /// machine workspace, ahead of the process working directory.
    /// This route's jail is a security boundary fixed by the server
    /// (the store under `$BOOM_HOME` must be out of reach through it
    /// no matter what the process cwd or env happens to be), so —
    /// unlike a bot turn, where the operator override wins — nothing
    /// ambient may widen it. Absent everywhere else, so bot turns and
    /// direct dispatch are completely unaffected.
    pub(crate) static FS_JAIL_OVERRIDE: PathBuf;
}

/// Run `f` with the fs/shell jail pinned to `root` (see
/// [`FS_JAIL_OVERRIDE`]). The root is created on demand by
/// [`active_root`], exactly like a bot's machine workspace.
pub(crate) async fn with_fs_jail<T, F>(root: PathBuf, f: F) -> T
where
    F: std::future::Future<Output = T>,
{
    FS_JAIL_OVERRIDE.scope(root, f).await
}

/// The route-scoped jail root for THIS call, if one is installed.
fn fs_jail_override() -> Option<PathBuf> {
    FS_JAIL_OVERRIDE.try_with(|r| r.clone()).ok()
}

/// The bot whose turn is currently running, if any. Mirrors the
/// browser tools' turn-context lookup ("default" is the shared
/// no-bot profile, not a machine owner).
fn turn_bot_id() -> Option<String> {
    crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty() && s != "default")
}

// ---------------------------------------------------------------------------
// Workspace write gate + changed-since-read detection
// (parallel-chat §2.3)
//
// Parallel turns of one bot share its machine workspace. Writes
// (write / edit / append / delete / copy / move) pass a per-bot
// async gate so two turns never interleave at the moment of the
// write itself; reads stay fully parallel. When a turn writes a
// file it previously read in the SAME turn and the file's content
// hash no longer matches what that turn read (a sibling turn —
// or anyone — changed it in between), the write still lands
// (last writer wins, no merge) but the tool result says so
// explicitly via `changed_since_read` + `warning`.
// ---------------------------------------------------------------------------

fn write_gates(
) -> &'static std::sync::Mutex<
    std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>,
> {
    static GATES: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>,
        >,
    > = std::sync::OnceLock::new();
    GATES.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// The gate key for this call: the turn's bot (from turn context,
/// never a model argument), or the active root outside a bot turn.
fn write_gate_key() -> String {
    match turn_bot_id() {
        Some(bot) => format!("bot:{bot}"),
        None => format!("root:{}", active_root().display()),
    }
}

async fn acquire_write_gate() -> tokio::sync::OwnedMutexGuard<()> {
    let gate = write_gates()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(write_gate_key())
        .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
        .clone();
    gate.lock_owned().await
}

/// Identity of the reading/writing turn for stamp bookkeeping:
/// the TurnPool turn id when one is running; outside the pool
/// (legacy surfaces) all calls of one bot share the ambient key —
/// detection then degrades to "changed since this bot last read
/// it", which is still truthful.
fn stamp_owner() -> String {
    crate::server::turn_pool::current_turn_id()
        .unwrap_or_else(|| format!("ambient:{}", write_gate_key()))
}

fn content_hash(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// The file's current content hash, or `None` when it is missing
/// or not a regular file.
fn current_file_stamp(path: &Path) -> Option<String> {
    if !path.is_file() {
        return None;
    }
    std::fs::read(path).ok().map(|b| content_hash(&b))
}

/// Read stamps: (turn owner, gate key, canonical path) → hash the
/// turn saw when it read the file.
fn read_stamps(
) -> &'static std::sync::Mutex<std::collections::HashMap<(String, String, String), String>>
{
    static STAMPS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<(String, String, String), String>>,
    > = std::sync::OnceLock::new();
    STAMPS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

fn stamp_key(path: &Path) -> (String, String, String) {
    (
        stamp_owner(),
        write_gate_key(),
        path.to_string_lossy().into_owned(),
    )
}

fn record_read_stamp(path: &Path, hash: &str) {
    read_stamps()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(stamp_key(path), hash.to_string());
}

/// True when THIS turn read `path` earlier and the file has
/// changed since (different hash, or deleted in between).
fn changed_since_read(path: &Path) -> bool {
    let stamps = read_stamps().lock().unwrap_or_else(|p| p.into_inner());
    match stamps.get(&stamp_key(path)) {
        Some(seen) => current_file_stamp(path).as_deref() != Some(seen.as_str()),
        None => false,
    }
}

/// After this turn's own write lands, its stamp moves to the new
/// content — its NEXT write to the same file must not accuse
/// itself of a foreign change.
fn refresh_stamp_after_write(path: &Path) {
    let key = stamp_key(path);
    let mut stamps = read_stamps().lock().unwrap_or_else(|p| p.into_inner());
    match current_file_stamp(path) {
        Some(hash) => {
            stamps.insert(key, hash);
        }
        None => {
            stamps.remove(&key);
        }
    }
}

/// Stamp a write tool's result with the §2.3 disclosure.
fn mark_write_result(result: &mut Value, changed: bool) {
    if let Some(obj) = result.as_object_mut() {
        obj.insert("changed_since_read".to_string(), Value::Bool(changed));
        if changed {
            obj.insert(
                "warning".to_string(),
                Value::String(
                    "this file changed since you read it in this turn (another \
                     turn of this bot wrote it in between). Your write landed \
                     last and wins — no merge was attempted. Re-read the file \
                     if the other turn's changes matter to your task."
                        .to_string(),
                ),
            );
        }
    }
}

/// One bot's machine home workspace:
/// `$BOOM_HOME/bots/<bot_id>/machine/workspace`. This directory is the
/// bot's whole world for file and shell tools — its "own computer"
/// inside the user's installation. The id is sanitized to a single
/// path segment.
fn sanitize_bot_id(bot_id: &str) -> String {
    bot_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// One bot's machine home: `$BOOM_HOME/bots/<bot_id>/machine`.
pub(crate) fn machine_dir(bot_id: &str) -> PathBuf {
    boom_home_dir()
        .join("bots")
        .join(sanitize_bot_id(bot_id))
        .join("machine")
}

pub(crate) fn machine_workspace(bot_id: &str) -> PathBuf {
    machine_dir(bot_id).join("workspace")
}

// ---------------------------------------------------------------------------
// Granted folders — the user's deliberate exception to the jail.
// ---------------------------------------------------------------------------

/// Where a bot's granted-folder list lives: `machine/grants.json`, a
/// JSON array of absolute directory paths. Written only through the
/// API (BotPanel), read on every tool call so revoking takes effect
/// immediately.
pub fn grants_file(bot_id: &str) -> PathBuf {
    machine_dir(bot_id).join("grants.json")
}

/// The folders the user has granted this bot outside its machine
/// workspace. Entries that no longer exist (or are not directories)
/// are dropped silently — a deleted project folder must not break
/// every file call.
pub fn granted_roots(bot_id: &str) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(grants_file(bot_id)) else {
        return Vec::new();
    };
    let Ok(list) = serde_json::from_str::<Vec<String>>(&text) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|p| {
            let c = PathBuf::from(p).canonicalize().ok()?;
            c.is_dir().then_some(c)
        })
        .collect()
}

/// Replace a bot's granted-folder list. Every entry must be an
/// absolute path to an existing directory; the canonical paths are
/// what gets stored and returned.
pub fn save_granted_roots(bot_id: &str, paths: &[String]) -> Result<Vec<PathBuf>, String> {
    let mut out: Vec<PathBuf> = Vec::new();
    for raw in paths {
        let p = PathBuf::from(raw.trim());
        if !p.is_absolute() {
            return Err(format!("grant path must be absolute: '{raw}'"));
        }
        let canon = p
            .canonicalize()
            .map_err(|_| format!("grant path does not exist: '{raw}'"))?;
        if !canon.is_dir() {
            return Err(format!("grant path is not a directory: '{raw}'"));
        }
        if !out.contains(&canon) {
            out.push(canon);
        }
    }
    let dir = machine_dir(bot_id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create machine dir: {e}"))?;
    let body = serde_json::to_string_pretty(
        &out.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_string());
    let file = grants_file(bot_id);
    std::fs::write(&file, body).map_err(|e| format!("cannot save grants: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600));
    }
    Ok(out)
}

/// Every root the current call is jailed to, canonicalized: the
/// active root first, then the turn bot's granted folders. The
/// operator override (`$BOOM_TOOL_ROOT`) replaces the whole jail
/// (dev/test mode) — grants do not apply there.
pub(crate) fn jail_roots() -> Vec<PathBuf> {
    // Route-scoped jail (secret-shield F1): the override root is the
    // ONLY root — no grants, no operator widening (see FS_JAIL_OVERRIDE).
    if let Some(root) = fs_jail_override() {
        let c = root.canonicalize().unwrap_or(root);
        return vec![c];
    }
    if std::env::var_os("BOOM_TOOL_ROOT").is_some() {
        let r = tools_root();
        return vec![r.canonicalize().unwrap_or(r)];
    }
    let mut roots = vec![active_root()];
    if let Some(id) = turn_bot_id() {
        roots.extend(granted_roots(&id));
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for r in roots {
        let c = r.canonicalize().unwrap_or(r);
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// The current call context's machine view, for the `machine_info`
/// tool: (workspace, granted folders).
pub(crate) fn current_machine() -> (PathBuf, Vec<PathBuf>) {
    let roots = jail_roots();
    let workspace = roots.first().cloned().unwrap_or_else(tools_root);
    let grants = roots.iter().skip(1).cloned().collect();
    (workspace, grants)
}

/// The root file/shell tools are jailed to for THIS call: the acting
/// bot's machine workspace during a bot turn (created on demand), the
/// operator's explicit `$BOOM_TOOL_ROOT` when set, else the legacy
/// process root.
pub(crate) fn active_root() -> PathBuf {
    // Route-scoped jail (secret-shield F1) wins over every ambient
    // root — see FS_JAIL_OVERRIDE. Created on demand, like a bot's
    // machine workspace.
    if let Some(root) = fs_jail_override() {
        let _ = std::fs::create_dir_all(&root);
        return root;
    }
    if std::env::var_os("BOOM_TOOL_ROOT").is_some() {
        return tools_root();
    }
    match turn_bot_id() {
        Some(id) => {
            let ws = machine_workspace(&id);
            let _ = std::fs::create_dir_all(&ws);
            ws
        }
        None => tools_root(),
    }
}

/// Resolve `path` against the allowed root and verify the result stays inside
/// it. Symlinks are resolved via canonicalization, so a symlink pointing
/// outside the root is rejected too.
pub(crate) fn resolve_safe(path: &str) -> Result<PathBuf, ToolError> {
    let root = active_root().canonicalize().map_err(ToolError::Io)?;
    let p = Path::new(path);
    let joined: PathBuf = if p.is_absolute() {
        // Absolute paths are allowed only if they stay inside the root.
        p.to_path_buf()
    } else {
        // Strip any leading `/` confusion is unnecessary here: join handles it,
        // but an absolute `path` arg on the else branch cannot happen.
        root.join(p)
    };

    // Canonicalize the nearest existing ancestor, then re-append the rest.
    // This supports creating new files (whose parent may itself be missing).
    let mut probe = joined.as_path();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let existing: PathBuf = loop {
        match probe.canonicalize() {
            Ok(c) => break c,
            Err(_) => match probe.file_name() {
                Some(name) => {
                    missing.push(name.to_os_string());
                    probe = probe.parent().ok_or_else(|| {
                        ToolError::InvalidArgs(format!("invalid path '{path}'"))
                    })?;
                }
                None => {
                    return Err(ToolError::InvalidArgs(format!("invalid path '{path}'")));
                }
            },
        }
    };
    missing.reverse();
    let mut target = existing;
    for comp in &missing {
        if comp == ".." {
            // `..` in the not-yet-existing tail: pop textually.
            target.pop();
        } else if comp == "." {
            // no-op
        } else {
            target.push(comp);
        }
    }

    if !jail_roots().iter().any(|r| target.starts_with(r)) {
        return Err(ToolError::Blocked(format!(
            "path traversal blocked: '{path}' escapes the allowed root"
        )));
    }
    Ok(target)
}

/// True when the first 1 KiB of the file contains a NUL byte.
fn is_binary(path: &Path) -> bool {
    use std::io::Read;
    let mut fh = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return false,
    };
    let mut buf = [0u8; 1024];
    match fh.read(&mut buf) {
        Ok(n) => buf[..n].contains(&0),
        Err(_) => false,
    }
}

/// Read at most this many bytes for `file_read`.
const MAX_READ_BYTES: u64 = 10 * 1024 * 1024;

/// Files bigger than this refuse a full (unpaginated) read: the model must
/// use `offset`/`limit` to read in chunks instead of flooding the context.
/// Mirrors Claude Code's refusal to return huge single reads.
const PAGINATE_ABOVE_BYTES: u64 = 256 * 1024;

/// Hard cap on lines returned per `file_read` call (context budget).
const MAX_READ_LINES: u64 = 2000;
/// Hard cap on chars returned per `file_read` call (~25K tokens).
const MAX_READ_CHARS: usize = 100_000;

// ---------------------------------------------------------------------------
// file_read
// ---------------------------------------------------------------------------

pub struct FileRead;
#[async_trait]
impl Tool for FileRead {
    fn name(&self) -> &str {
        "file_read"
    }
    fn description(&self) -> &str {
        "Read a UTF-8 text file. Supports line offset/limit pagination. \
         Files over 256KB must be read in chunks (offset/limit); \
         at most 2000 lines / ~100KB chars per call."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "File path, relative to the working directory"),
                ("offset", "integer", "First line to return (1-based, default 1)"),
                ("limit", "integer", "Max lines to return (default 2000, hard cap 2000)"),
            ],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let target = resolve_safe(&path)?;
        if !target.is_file() {
            return Err(ToolError::NotFound(format!("file not found: '{path}'")));
        }
        let meta = target.metadata().map_err(ToolError::Io)?;
        if meta.len() > MAX_READ_BYTES {
            return Err(ToolError::InvalidArgs(format!(
                "file too large ({} bytes > 10 MiB)",
                meta.len()
            )));
        }
        // Budget enforcement: big files must be paginated explicitly. A
        // default (unpaginated) read of a >256KB file is refused with
        // guidance instead of dumping megabytes into the context.
        let offset_arg = args.get("offset");
        let limit_arg = args.get("limit");
        let paginated = offset_arg.is_some() || limit_arg.is_some();
        if meta.len() > PAGINATE_ABOVE_BYTES && !paginated {
            return Err(ToolError::InvalidArgs(format!(
                "file too large for a full read ({} bytes > 256KB). \
                 Read it in chunks with offset/limit (max {MAX_READ_LINES} lines per call), \
                 or use file_info to check its size first.",
                meta.len()
            )));
        }
        let bytes = std::fs::read(&target).map_err(ToolError::Io)?;
        // §2.3: remember exactly what this turn read, so a later
        // write by this same turn can detect a sibling's change.
        let read_hash = content_hash(&bytes);
        record_read_stamp(&target, &read_hash);
        let content =
            String::from_utf8(bytes).map_err(|e| ToolError::Encoding(e.to_string()))?;
        let offset = opt_u64(&args, "offset", 1).max(1) as usize;
        let limit = opt_u64(&args, "limit", MAX_READ_LINES).clamp(1, MAX_READ_LINES) as usize;
        let lines: Vec<&str> = content.lines().collect();
        let total = lines.len();
        let start = (offset - 1).min(total);
        let end = (start + limit).min(total);
        let mut text = lines[start..end].join("\n");
        // Char budget: even 2000 long lines can flood the context.
        let mut chars_truncated = false;
        if text.chars().count() > MAX_READ_CHARS {
            text = text.chars().take(MAX_READ_CHARS).collect();
            chars_truncated = true;
        }
        Ok(serde_json::json!({
            "path": target.to_string_lossy(),
            "content_sha256": read_hash,
            "content": text,
            "total_lines": total,
            "offset": offset,
            "truncated": end < total || chars_truncated,
            "truncated_reason": if chars_truncated {
                serde_json::json!(format!("output capped at {MAX_READ_CHARS} chars; narrow offset/limit"))
            } else if end < total {
                serde_json::json!("more lines remain; increase offset to continue")
            } else {
                Value::Null
            },
        }))
    }
}

// ---------------------------------------------------------------------------
// file_write
// ---------------------------------------------------------------------------

pub struct FileWrite;
#[async_trait]
impl Tool for FileWrite {
    fn name(&self) -> &str {
        "file_write"
    }
    fn description(&self) -> &str {
        "Write (create or overwrite) a UTF-8 text file, creating parent directories. \
         Use when creating a new file or replacing an entire file's content at once. \
         Do NOT use for small targeted changes -- use `file_edit` instead (safer, keeps a .bak backup). \
         Do NOT use to add content to an existing file -- use `file_append` instead. \
         `path` is required; content is written as UTF-8 text."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "File path, relative to the working directory"),
                ("content", "string", "Text content to write"),
            ],
            &["path", "content"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _write_gate = acquire_write_gate().await;
        let path = req_str(&args, "path")?;
        let content = req_str(&args, "content")?;
        let target = resolve_safe(&path)?;
        let changed = changed_since_read(&target);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
        }
        std::fs::write(&target, content.as_bytes()).map_err(ToolError::Io)?;
        record_read_stamp(&target, &content_hash(content.as_bytes()));
        let mut out = serde_json::json!({
            "ok": true,
            "path": target.to_string_lossy(),
            "bytes_written": content.len(),
        });
        mark_write_result(&mut out, changed);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_edit — strict single exact-match edit with .bak backup (port of
// edit_file in fileops.py)
// ---------------------------------------------------------------------------

pub struct FileEdit;
#[async_trait]
impl Tool for FileEdit {
    fn name(&self) -> &str {
        "file_edit"
    }
    fn description(&self) -> &str {
        "Replace exactly one occurrence of `old` with `new` in a text file. \
         Fails when there are 0 or >1 matches. Creates a .bak backup first."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "File path"),
                ("old", "string", "Exact text to find (must occur exactly once)"),
                ("new", "string", "Replacement text"),
            ],
            &["path", "old", "new"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _write_gate = acquire_write_gate().await;
        let path = req_str(&args, "path")?;
        let old = req_str(&args, "old")?;
        let new = req_str(&args, "new")?;
        let target = resolve_safe(&path)?;
        let changed = changed_since_read(&target);
        if !target.is_file() {
            return Err(ToolError::NotFound(format!("file not found: '{path}'")));
        }
        if is_binary(&target) {
            return Err(ToolError::Blocked("binary file refused".to_string()));
        }
        if old.is_empty() {
            return Err(ToolError::InvalidArgs("old must be non-empty".to_string()));
        }
        let bytes = std::fs::read(&target).map_err(ToolError::Io)?;
        let content =
            String::from_utf8(bytes).map_err(|e| ToolError::Encoding(e.to_string()))?;
        let count = content.matches(&old).count();
        if count == 0 {
            return Err(ToolError::NotFound("old text not found".to_string()));
        }
        if count > 1 {
            return Err(ToolError::InvalidArgs(format!(
                "ambiguous: {count} matches, be more specific"
            )));
        }
        // Backup to `<name>.bak` before writing, like the Python port.
        let backup = {
            let mut s = target.as_os_str().to_os_string();
            s.push(".bak");
            PathBuf::from(s)
        };
        std::fs::copy(&target, &backup).map_err(ToolError::Io)?;
        std::fs::write(&target, content.replacen(&old, &new, 1)).map_err(ToolError::Io)?;
        refresh_stamp_after_write(&target);
        let mut out = serde_json::json!({
            "ok": true,
            "path": target.to_string_lossy(),
            "backup": backup.to_string_lossy(),
        });
        mark_write_result(&mut out, changed);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_append (port of append_file in fileops.py)
// ---------------------------------------------------------------------------

pub struct FileAppend;
#[async_trait]
impl Tool for FileAppend {
    fn name(&self) -> &str {
        "file_append"
    }
    fn description(&self) -> &str {
        "Append text to the end of a file, creating it when missing. Refuses binary files. \
         Use when adding log lines, new entries, or extending a file without touching existing content. \
         Do NOT use to modify existing content -- use `file_edit` for replacements or `file_write` to rewrite the whole file. \
         `path` and `text` are required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "File path"),
                ("text", "string", "Text to append"),
                ("newline", "boolean", "Start on a new line when the file does not end with one (default true)"),
            ],
            &["path", "text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _write_gate = acquire_write_gate().await;
        use std::io::{Read, Seek, SeekFrom};
        let path = req_str(&args, "path")?;
        let text = req_str(&args, "text")?;
        let newline = opt_bool(&args, "newline", true);
        let target = resolve_safe(&path)?;
        let changed = changed_since_read(&target);
        if target.is_dir() {
            return Err(ToolError::InvalidArgs("path is a directory".to_string()));
        }
        if target.is_file() && is_binary(&target) {
            return Err(ToolError::Blocked("binary file refused".to_string()));
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
        }
        let mut payload = text.clone();
        if newline && target.is_file() && target.metadata().map(|m| m.len()).unwrap_or(0) > 0 {
            let mut fh = std::fs::File::open(&target).map_err(ToolError::Io)?;
            fh.seek(SeekFrom::End(-1)).map_err(ToolError::Io)?;
            let mut last = [0u8; 1];
            fh.read_exact(&mut last).map_err(ToolError::Io)?;
            if last[0] != b'\n' && last[0] != b'\r' {
                payload = format!("\n{text}");
            }
        }
        use std::io::Write;
        let mut fh = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target)
            .map_err(ToolError::Io)?;
        fh.write_all(payload.as_bytes()).map_err(ToolError::Io)?;
        drop(fh);
        refresh_stamp_after_write(&target);
        let mut out = serde_json::json!({
            "ok": true,
            "path": target.to_string_lossy(),
            "bytes_added": payload.len(),
        });
        mark_write_result(&mut out, changed);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_info (port of file_info in fileops.py)
// ---------------------------------------------------------------------------

pub struct FileInfo;
#[async_trait]
impl Tool for FileInfo {
    fn name(&self) -> &str {
        "file_info"
    }
    fn description(&self) -> &str {
        "Return metadata for a path: exists, size, mtime, line count, file vs directory. No content is read. \
         Use to check file size before reading (avoid huge reads), or to inspect a path cheaply. \
         Do NOT use to read content -- use `file_read`. Do NOT use for mere existence -- `file_exists` is lighter. \
         `path` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("path", "string", "File or directory path")],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let target = resolve_safe(&path)?;
        if !target.exists() {
            return Ok(serde_json::json!({"exists": false}));
        }
        let meta = target.symlink_metadata().map_err(ToolError::Io)?;
        let is_dir = meta.is_dir();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        let mut out = serde_json::json!({
            "exists": true,
            "path": target.to_string_lossy(),
            "is_dir": is_dir,
            "is_file": meta.is_file(),
            "is_symlink": meta.file_type().is_symlink(),
            "size_bytes": meta.len(),
            "mtime_unix": mtime,
        });
        if meta.is_file() && !is_binary(&target) {
            if let Ok(bytes) = std::fs::read(&target) {
                if let Ok(text) = String::from_utf8(bytes) {
                    out["lines"] = serde_json::json!(text.lines().count());
                }
            }
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_delete — trash by default (recoverable), permanent on request
// ---------------------------------------------------------------------------

/// Trash area for recoverable deletes: `$BOOM_HOME/trash` (same home
/// resolution as the other tools: `boom_home_dir()`).
fn trash_dir() -> PathBuf {
    boom_home_dir().join("trash")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Pick a free name inside the trash dir: `<unix ts>-<original name>`,
/// with a `-2`, `-3`, ... suffix while the name is already taken.
fn unique_trash_name(trash: &Path, file_name: &str, ts: u64) -> String {
    let base = format!("{ts}-{file_name}");
    if !trash.join(&base).exists() {
        return base;
    }
    let mut n = 2;
    loop {
        let candidate = format!("{base}-{n}");
        if !trash.join(&candidate).exists() {
            return candidate;
        }
        n += 1;
    }
}

/// Move `src` to `dst`. A plain rename is tried first; when it fails
/// (the expected case is EXDEV — the trash under `$BOOM_HOME` can live
/// on a different filesystem than the tool root) fall back to
/// copy-then-remove. Returns how the move happened: "rename" or "copy".
fn move_path(src: &Path, dst: &Path, is_dir: bool) -> Result<&'static str, ToolError> {
    if std::fs::rename(src, dst).is_ok() {
        return Ok("rename");
    }
    if is_dir {
        copy_dir_all(src, dst)?;
        std::fs::remove_dir_all(src).map_err(ToolError::Io)?;
    } else {
        std::fs::copy(src, dst).map_err(ToolError::Io)?;
        std::fs::remove_file(src).map_err(ToolError::Io)?;
    }
    Ok("copy")
}

fn copy_dir_all(src: &Path, dst: &Path) -> Result<(), ToolError> {
    std::fs::create_dir_all(dst).map_err(ToolError::Io)?;
    for entry in std::fs::read_dir(src).map_err(ToolError::Io)? {
        let entry = entry.map_err(ToolError::Io)?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if entry.file_type().map_err(ToolError::Io)?.is_dir() {
            copy_dir_all(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(ToolError::Io)?;
        }
    }
    Ok(())
}

/// Append one JSON line describing a trashed item to
/// `$BOOM_HOME/trash/manifest.jsonl` — enough to find and restore it.
fn append_trash_manifest(trash: &Path, entry: &Value) -> Result<(), ToolError> {
    use std::io::Write;
    let mut fh = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(trash.join("manifest.jsonl"))
        .map_err(ToolError::Io)?;
    writeln!(fh, "{entry}").map_err(ToolError::Io)?;
    Ok(())
}

pub struct FileDelete;
#[async_trait]
impl Tool for FileDelete {
    fn name(&self) -> &str {
        "file_delete"
    }
    fn description(&self) -> &str {
        "Delete a file or directory. By default the target is moved into \
         $BOOM_HOME/trash (and logged in trash/manifest.jsonl) so it can be recovered; \
         pass permanent=true to erase it from disk irreversibly instead. \
         Directories require recursive=true. \
         Use only when the user explicitly asked to remove something, or to clean up temp files you created. \
         Do NOT use speculatively. When unsure, ask first. \
         `path` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Path to delete"),
                ("recursive", "boolean", "Allow deleting directories recursively (default false)"),
                ("permanent", "boolean", "Erase permanently instead of moving to trash (default false)"),
            ],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _write_gate = acquire_write_gate().await;
        let path = req_str(&args, "path")?;
        let recursive = opt_bool(&args, "recursive", false);
        let permanent = opt_bool(&args, "permanent", false);
        let target = resolve_safe(&path)?;
        let changed = changed_since_read(&target);
        if !target.exists() {
            return Err(ToolError::NotFound(format!("not found: '{path}'")));
        }
        let is_dir = target.is_dir();
        if is_dir && !recursive {
            return Err(ToolError::InvalidArgs(
                "refusing to delete a directory without recursive=true".to_string(),
            ));
        }
        if permanent {
            // Escape hatch: the old irreversible behavior.
            if is_dir {
                std::fs::remove_dir_all(&target).map_err(ToolError::Io)?;
            } else {
                std::fs::remove_file(&target).map_err(ToolError::Io)?;
            }
            refresh_stamp_after_write(&target);
            let mut out = serde_json::json!({
                "ok": true,
                "path": target.to_string_lossy(),
                "trashed": false,
                "permanent": true,
                "message": "permanently deleted (not recoverable)",
            });
            mark_write_result(&mut out, changed);
            return Ok(out);
        }
        // Default: move into the trash and record where it came from.
        let trash = trash_dir();
        std::fs::create_dir_all(&trash).map_err(ToolError::Io)?;
        let deleted_at = unix_now();
        let file_name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "unnamed".to_string());
        let trashed_name = unique_trash_name(&trash, &file_name, deleted_at);
        let trash_path = trash.join(&trashed_name);
        let moved_via = move_path(&target, &trash_path, is_dir)?;
        append_trash_manifest(
            &trash,
            &serde_json::json!({
                "trashed_name": trashed_name,
                "original_path": target.to_string_lossy(),
                "deleted_at": deleted_at,
                "is_dir": is_dir,
            }),
        )?;
        refresh_stamp_after_write(&target);
        let mut out = serde_json::json!({
            "ok": true,
            "path": target.to_string_lossy(),
            "trashed": true,
            "permanent": false,
            "trash_path": trash_path.to_string_lossy(),
            "trashed_name": trashed_name,
            "moved_via": moved_via,
            "message": "moved to trash (recoverable); pass permanent=true to erase irreversibly",
        });
        mark_write_result(&mut out, changed);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_copy
// ---------------------------------------------------------------------------

pub struct FileCopy;
#[async_trait]
impl Tool for FileCopy {
    fn name(&self) -> &str {
        "file_copy"
    }
    fn description(&self) -> &str {
        "Copy a file to a new path, creating parent directories. The source is left untouched. \
         Use when duplicating a file before risky edits, or placing a copy elsewhere. \
         Do NOT use to rename -- use `file_move` instead. Single files only, not directories. \
         `source` and `dest` paths are required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("src", "string", "Source file path"),
                ("dst", "string", "Destination file path"),
            ],
            &["src", "dst"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _write_gate = acquire_write_gate().await;
        let src = resolve_safe(&req_str(&args, "src")?)?;
        let dst = resolve_safe(&req_str(&args, "dst")?)?;
        if !src.is_file() {
            return Err(ToolError::NotFound("source file not found".to_string()));
        }
        let changed = changed_since_read(&dst);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
        }
        let bytes = std::fs::copy(&src, &dst).map_err(ToolError::Io)?;
        refresh_stamp_after_write(&dst);
        let mut out = serde_json::json!({
            "ok": true,
            "src": src.to_string_lossy(),
            "dst": dst.to_string_lossy(),
            "bytes": bytes,
        });
        mark_write_result(&mut out, changed);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_move
// ---------------------------------------------------------------------------

pub struct FileMove;
#[async_trait]
impl Tool for FileMove {
    fn name(&self) -> &str {
        "file_move"
    }
    fn description(&self) -> &str {
        "Move or rename a file or directory, creating parent directories. The source is removed. \
         Use when renaming or relocating. Do NOT use to duplicate -- use `file_copy` instead. \
         `source` and `dest` paths are required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("src", "string", "Source path"),
                ("dst", "string", "Destination path"),
            ],
            &["src", "dst"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let _write_gate = acquire_write_gate().await;
        let src = resolve_safe(&req_str(&args, "src")?)?;
        let dst = resolve_safe(&req_str(&args, "dst")?)?;
        if !src.exists() {
            return Err(ToolError::NotFound("source not found".to_string()));
        }
        let changed = changed_since_read(&dst);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
        }
        std::fs::rename(&src, &dst).map_err(ToolError::Io)?;
        refresh_stamp_after_write(&src);
        refresh_stamp_after_write(&dst);
        let mut out = serde_json::json!({
            "ok": true,
            "src": src.to_string_lossy(),
            "dst": dst.to_string_lossy(),
        });
        mark_write_result(&mut out, changed);
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// file_exists
// ---------------------------------------------------------------------------

pub struct FileExists;
#[async_trait]
impl Tool for FileExists {
    fn name(&self) -> &str {
        "file_exists"
    }
    fn description(&self) -> &str {
        "Check whether a path exists and whether it is a file or directory. Cheap and fast. \
         Use before reading/writing to avoid errors, or to branch logic on file presence. \
         Do NOT use when you need size/content details -- use `file_info` instead. \
         `path` is required."
    }
    fn schema(&self) -> Value {
        schema_of(&[("path", "string", "Path to check")], &["path"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let target = resolve_safe(&req_str(&args, "path")?)?;
        Ok(serde_json::json!({
            "exists": target.exists(),
            "is_file": target.is_file(),
            "is_dir": target.is_dir(),
            "path": target.to_string_lossy(),
        }))
    }
}

// ---------------------------------------------------------------------------
// dir_list
// ---------------------------------------------------------------------------

pub struct DirList;
#[async_trait]
impl Tool for DirList {
    fn name(&self) -> &str {
        "dir_list"
    }
    fn description(&self) -> &str {
        "List entries of a directory, sorted by name. Shows files and subdirectories (not recursive). \
         Use to explore an unfamiliar directory or confirm what's inside before acting. \
         Do NOT use for recursive file discovery -- use `glob` with `**/*` instead. \
         `path` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Directory path (default '.')"),
                ("show_hidden", "boolean", "Include dotfiles (default false)"),
            ],
            &[],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let target = resolve_safe(opt_str(&args, "path", "."))?;
        let show_hidden = opt_bool(&args, "show_hidden", false);
        if !target.is_dir() {
            return Err(ToolError::NotFound(format!(
                "directory not found: '{}'",
                target.to_string_lossy()
            )));
        }
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(&target).map_err(ToolError::Io)? {
            let entry = entry.map_err(ToolError::Io)?;
            let name = entry.file_name().to_string_lossy().to_string();
            if !show_hidden && name.starts_with('.') {
                continue;
            }
            let ft = entry.file_type().map_err(ToolError::Io)?;
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            entries.push(serde_json::json!({
                "name": name,
                "is_dir": ft.is_dir(),
                "is_file": ft.is_file(),
                "size_bytes": size,
            }));
        }
        entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        Ok(serde_json::json!({
            "path": target.to_string_lossy(),
            "entries": entries,
            "count": entries.len(),
        }))
    }
}

// ---------------------------------------------------------------------------
// glob
// ---------------------------------------------------------------------------

pub struct Glob;
#[async_trait]
impl Tool for Glob {
    fn name(&self) -> &str {
        "glob"
    }
    fn description(&self) -> &str {
        "Find files by name pattern (glob), e.g. `**/*.rs`, `src/**/*.ts`. Searches filenames only, not contents. \
         Use to locate files when you know the name pattern but not the exact path. Prefer this over `dir_list` for recursive discovery. \
         Do NOT use to search inside file contents -- use `grep` instead. \
         `pattern` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("pattern", "string", "Glob pattern, e.g. \"src/**/*.rs\""),
                ("limit", "integer", "Max results (default 200)"),
            ],
            &["pattern"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let pattern = req_str(&args, "pattern")?;
        let limit = opt_u64(&args, "limit", 200) as usize;
        let root = tools_root()
            .canonicalize()
            .map_err(ToolError::Io)?;
        let full_pattern = root.join(&pattern).to_string_lossy().to_string();
        let mut files = Vec::new();
        for entry in glob::glob(&full_pattern)
            .map_err(|e| ToolError::InvalidArgs(format!("bad glob pattern: {e}")))?
        {
            let path = entry.map_err(|e| ToolError::Other(e.to_string()))?;
            // Re-verify containment: a crafted pattern could otherwise escape.
            let canon = path.canonicalize().unwrap_or(path.clone());
            if !canon.starts_with(&root) || !canon.is_file() {
                continue;
            }
            let rel = canon.strip_prefix(&root).unwrap_or(&canon);
            files.push(rel.to_string_lossy().to_string());
            if files.len() >= limit {
                break;
            }
        }
        files.sort();
        Ok(serde_json::json!({
            "pattern": pattern,
            "files": files,
            "count": files.len(),
        }))
    }
}

// ---------------------------------------------------------------------------
// grep — regex search over files
// ---------------------------------------------------------------------------

pub struct Grep;
#[async_trait]
impl Tool for Grep {
    fn name(&self) -> &str {
        "grep"
    }
    fn description(&self) -> &str {
        "Search file contents with a regex. `path` may be a file or a directory (searched recursively). \
         Each match line is cut at 500 chars; use offset/max_matches to page through many matches."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("pattern", "string", "Regex pattern"),
                ("path", "string", "File or directory to search (default '.')"),
                ("include", "string", "Only search files matching this glob, e.g. \"*.rs\""),
                ("max_matches", "integer", "Max matches to return (default 100, hard cap 200)"),
                ("offset", "integer", "Skip this many matches for pagination (default 0)"),
            ],
            &["pattern"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let pattern = req_str(&args, "pattern")?;
        let re = regex::Regex::new(&pattern)
            .map_err(|e| ToolError::InvalidArgs(format!("bad regex: {e}")))?;
        let base = resolve_safe(opt_str(&args, "path", "."))?;
        let include = args.get("include").and_then(Value::as_str);
        let max_matches = opt_u64(&args, "max_matches", 100).clamp(1, 200) as usize;
        let offset = opt_u64(&args, "offset", 0) as usize;

        let mut files = Vec::new();
        collect_files(&base, include, &mut files).map_err(ToolError::Io)?;

        let mut matches = Vec::new();
        let mut scanned: usize = 0;
        'outer: for file in files {
            if is_binary(&file) {
                continue;
            }
            let Ok(bytes) = std::fs::read(&file) else {
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            for (i, line) in text.lines().enumerate() {
                if re.is_match(line) {
                    scanned += 1;
                    if scanned <= offset {
                        continue;
                    }
                    // Cut long lines at 500 chars so one minified blob
                    // can't flood the context.
                    let snippet: String = line.chars().take(500).collect();
                    let line_truncated = line.chars().count() > 500;
                    matches.push(serde_json::json!({
                        "file": file.to_string_lossy(),
                        "line": i + 1,
                        "text": snippet,
                        "line_truncated": line_truncated,
                    }));
                    if matches.len() >= max_matches {
                        break 'outer;
                    }
                }
            }
        }
        // Did we stop early because of the cap? Tell the model how to page.
        let hit_cap = matches.len() >= max_matches;
        Ok(serde_json::json!({
            "pattern": pattern,
            "matches": matches,
            "count": matches.len(),
            "offset": offset,
            "truncated": hit_cap,
            "truncated_reason": if hit_cap {
                serde_json::json!(format!(
                    "match cap ({max_matches}) hit; re-run with offset={} to see more",
                    offset + max_matches
                ))
            } else {
                Value::Null
            },
        }))
    }
}

fn collect_files(
    base: &Path,
    include: Option<&str>,
    out: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    if base.is_file() {
        if include_matches(base, include) {
            out.push(base.to_path_buf());
        }
        return Ok(());
    }
    let mut stack = vec![base.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let p = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                // Skip hidden dirs and common heavy dirs.
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with('.') || name == "target" || name == "node_modules" {
                        continue;
                    }
                }
                stack.push(p);
            } else if ft.is_file() && include_matches(&p, include) {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(())
}

fn include_matches(path: &Path, include: Option<&str>) -> bool {
    match include {
        None => true,
        Some(pat) => path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|name| glob::Pattern::new(pat).map(|g| g.matches(name)).unwrap_or(false))
            .unwrap_or(false),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::super::test_support::TestRoot;
    use super::*;

    async fn run<T: Tool>(tool: T, args: Value) -> Value {
        tool.execute(args).await.expect("tool failed")
    }

    /// RAII guard: point `$BOOM_HOME` at a fresh temp dir for the test
    /// (restored on drop), so trash tests never touch the real home.
    /// Only used while the `TestRoot` lock is held, which serializes
    /// these tests against each other.
    struct TestHome {
        prev: Option<String>,
        _dir: tempfile::TempDir,
        path: PathBuf,
    }

    impl TestHome {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let prev = std::env::var("BOOM_HOME").ok();
            std::env::set_var("BOOM_HOME", dir.path());
            let path = dir.path().to_path_buf();
            Self { prev, _dir: dir, path }
        }

        fn trash(&self) -> PathBuf {
            self.path.join("trash")
        }
    }

    impl Drop for TestHome {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var("BOOM_HOME", v),
                None => std::env::remove_var("BOOM_HOME"),
            }
        }
    }

    fn read_trash_manifest(trash: &Path) -> Vec<Value> {
        let text = std::fs::read_to_string(trash.join("manifest.jsonl")).unwrap();
        text.lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn traversal_is_blocked() {
        let _t = TestRoot::new();
        assert!(resolve_safe("../../etc/passwd").is_err());
        assert!(resolve_safe("/etc/passwd").is_err());
        let err = resolve_safe("../outside.txt").unwrap_err();
        assert!(err.to_string().contains("blocked") || err.to_string().contains("traversal"));
    }

    #[tokio::test]
    async fn write_read_roundtrip() {
        let _t = TestRoot::new();
        let out = run(FileWrite, serde_json::json!({"path": "a/b.txt", "content": "hello\nworld\n"})).await;
        assert_eq!(out["ok"], true);
        let out = run(
            FileRead,
            serde_json::json!({"path": "a/b.txt", "offset": 2, "limit": 1}),
        )
        .await;
        assert_eq!(out["content"], "world");
        assert_eq!(out["total_lines"], 2);
    }

    #[tokio::test]
    async fn edit_single_match_with_backup() {
        let _t = TestRoot::new();
        run(FileWrite, serde_json::json!({"path": "e.txt", "content": "foo bar"})).await;
        let out = run(
            FileEdit,
            serde_json::json!({"path": "e.txt", "old": "bar", "new": "baz"}),
        )
        .await;
        assert_eq!(out["ok"], true);
        let out = run(FileRead, serde_json::json!({"path": "e.txt"})).await;
        assert_eq!(out["content"], "foo baz");
        // ambiguous
        run(FileWrite, serde_json::json!({"path": "e2.txt", "content": "x x"})).await;
        let err = FileEdit
            .execute(serde_json::json!({"path": "e2.txt", "old": "x", "new": "y"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ambiguous"));
        // not found
        let err = FileEdit
            .execute(serde_json::json!({"path": "e.txt", "old": "zzz", "new": "y"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    #[tokio::test]
    async fn append_adds_newline_when_missing() {
        let _t = TestRoot::new();
        run(FileWrite, serde_json::json!({"path": "ap.txt", "content": "line1"})).await;
        run(FileAppend, serde_json::json!({"path": "ap.txt", "text": "line2"})).await;
        let out = run(FileRead, serde_json::json!({"path": "ap.txt"})).await;
        assert_eq!(out["content"], "line1\nline2");
    }

    #[tokio::test]
    async fn info_delete_copy_move_exists() {
        let _t = TestRoot::new();
        let _h = TestHome::new();
        run(FileWrite, serde_json::json!({"path": "f.txt", "content": "abc"})).await;
        let out = run(FileInfo, serde_json::json!({"path": "f.txt"})).await;
        assert_eq!(out["exists"], true);
        assert_eq!(out["size_bytes"], 3);
        assert_eq!(out["lines"], 1);
        let out = run(FileExists, serde_json::json!({"path": "f.txt"})).await;
        assert_eq!(out["exists"], true);
        assert_eq!(out["is_file"], true);

        let out = run(FileCopy, serde_json::json!({"src": "f.txt", "dst": "g.txt"})).await;
        assert_eq!(out["bytes"], 3);
        let out = run(FileMove, serde_json::json!({"src": "g.txt", "dst": "sub/h.txt"})).await;
        assert_eq!(out["ok"], true);
        let out = run(FileExists, serde_json::json!({"path": "g.txt"})).await;
        assert_eq!(out["exists"], false);

        let out = run(FileDelete, serde_json::json!({"path": "sub", "recursive": true})).await;
        assert_eq!(out["ok"], true);
        let err = FileDelete
            .execute(serde_json::json!({"path": "nope.txt"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    #[tokio::test]
    async fn delete_moves_file_to_trash_with_manifest() {
        let _t = TestRoot::new();
        let home = TestHome::new();
        run(FileWrite, serde_json::json!({"path": "note.txt", "content": "keep me"})).await;
        let out = run(FileDelete, serde_json::json!({"path": "note.txt"})).await;
        assert_eq!(out["ok"], true);
        assert_eq!(out["trashed"], true);
        assert_eq!(out["permanent"], false);
        // Gone from the origin.
        let check = run(FileExists, serde_json::json!({"path": "note.txt"})).await;
        assert_eq!(check["exists"], false);
        // Present in trash, content intact, named <ts>-note.txt.
        let trashed_name = out["trashed_name"].as_str().unwrap().to_string();
        assert!(trashed_name.ends_with("-note.txt"), "got: {trashed_name}");
        let trash_file = home.trash().join(&trashed_name);
        assert_eq!(std::fs::read_to_string(&trash_file).unwrap(), "keep me");
        assert_eq!(
            out["trash_path"].as_str().unwrap(),
            trash_file.to_string_lossy()
        );
        // Manifest line records everything needed to restore.
        let lines = read_trash_manifest(&home.trash());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["trashed_name"], trashed_name);
        assert!(
            lines[0]["original_path"]
                .as_str()
                .unwrap()
                .ends_with("note.txt")
        );
        assert!(lines[0]["deleted_at"].as_u64().unwrap() > 0);
        assert_eq!(lines[0]["is_dir"], false);
    }

    #[tokio::test]
    async fn delete_permanent_skips_trash() {
        let _t = TestRoot::new();
        let home = TestHome::new();
        run(FileWrite, serde_json::json!({"path": "gone.txt", "content": "x"})).await;
        let out = run(
            FileDelete,
            serde_json::json!({"path": "gone.txt", "permanent": true}),
        )
        .await;
        assert_eq!(out["ok"], true);
        assert_eq!(out["permanent"], true);
        assert_eq!(out["trashed"], false);
        let check = run(FileExists, serde_json::json!({"path": "gone.txt"})).await;
        assert_eq!(check["exists"], false);
        // Nothing was moved to trash — the trash area was never created.
        assert!(!home.trash().exists());
    }

    #[tokio::test]
    async fn delete_moves_directory_to_trash() {
        let _t = TestRoot::new();
        let home = TestHome::new();
        run(
            FileWrite,
            serde_json::json!({"path": "proj/src/main.rs", "content": "fn main() {}"}),
        )
        .await;
        // Directories still require recursive=true on the trash path too.
        let err = FileDelete
            .execute(serde_json::json!({"path": "proj"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("recursive"));
        let out = run(
            FileDelete,
            serde_json::json!({"path": "proj", "recursive": true}),
        )
        .await;
        assert_eq!(out["trashed"], true);
        let check = run(FileExists, serde_json::json!({"path": "proj"})).await;
        assert_eq!(check["exists"], false);
        // The whole directory landed in trash with its contents.
        let trashed_name = out["trashed_name"].as_str().unwrap().to_string();
        let inner = home.trash().join(&trashed_name).join("src").join("main.rs");
        assert_eq!(std::fs::read_to_string(&inner).unwrap(), "fn main() {}");
        let lines = read_trash_manifest(&home.trash());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["trashed_name"], trashed_name);
        assert_eq!(lines[0]["is_dir"], true);
    }

    #[tokio::test]
    async fn delete_trash_name_collision_gets_unique_name() {
        let _t = TestRoot::new();
        let home = TestHome::new();
        let mut names = Vec::new();
        for _ in 0..2 {
            run(FileWrite, serde_json::json!({"path": "dup.txt", "content": "d"})).await;
            let out = run(FileDelete, serde_json::json!({"path": "dup.txt"})).await;
            names.push(out["trashed_name"].as_str().unwrap().to_string());
        }
        // Both copies survive under different trash names.
        assert_ne!(names[0], names[1]);
        for name in &names {
            assert!(home.trash().join(name).is_file(), "missing {name}");
        }
        let lines = read_trash_manifest(&home.trash());
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["trashed_name"], names[0]);
        assert_eq!(lines[1]["trashed_name"], names[1]);
    }

    #[tokio::test]
    async fn dir_list_and_glob() {
        let _t = TestRoot::new();
        run(FileWrite, serde_json::json!({"path": "x/a.rs", "content": ""})).await;
        run(FileWrite, serde_json::json!({"path": "x/b.txt", "content": ""})).await;
        run(FileWrite, serde_json::json!({"path": "x/.hidden", "content": ""})).await;
        let out = run(DirList, serde_json::json!({"path": "x"})).await;
        assert_eq!(out["count"], 2); // hidden excluded
        let out = run(DirList, serde_json::json!({"path": "x", "show_hidden": true})).await;
        assert_eq!(out["count"], 3);
        let out = run(Glob, serde_json::json!({"pattern": "x/*.rs"})).await;
        assert_eq!(out["count"], 1);
        assert!(out["files"][0].as_str().unwrap().ends_with("a.rs"));
    }

    #[tokio::test]
    async fn grep_finds_regex_matches() {
        let _t = TestRoot::new();
        run(
            FileWrite,
            serde_json::json!({"path": "s/main.rs", "content": "fn main() {}\n// TODO fix\n"}),
        )
        .await;
        let out = run(
            Grep,
            serde_json::json!({"pattern": "TODO", "path": "s", "include": "*.rs"}),
        )
        .await;
        assert_eq!(out["count"], 1);
        assert_eq!(out["matches"][0]["line"], 2);
    }

    #[tokio::test]
    async fn binary_edit_refused() {
        let t = TestRoot::new();
        std::fs::write(t.path().join("bin.dat"), [0u8, 1, 2, 3]).unwrap();
        let err = FileEdit
            .execute(serde_json::json!({"path": "bin.dat", "old": "a", "new": "b"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("binary"));
    }

    #[tokio::test]
    async fn read_big_file_requires_pagination() {
        let t = TestRoot::new();
        // 300KB file: default read must refuse, paginated read works.
        let big = "lorem ipsum dolor sit amet\n".repeat(12_000);
        assert!(big.len() > 256 * 1024);
        std::fs::write(t.path().join("big.txt"), &big).unwrap();
        let err = FileRead
            .execute(serde_json::json!({"path": "big.txt"}))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("256KB") && err.to_string().contains("offset/limit"),
            "got: {err}"
        );
        // Explicit pagination works.
        let out = run(
            FileRead,
            serde_json::json!({"path": "big.txt", "offset": 1, "limit": 10}),
        )
        .await;
        assert_eq!(out["truncated"], true);
        assert_eq!(out["content"].as_str().unwrap().lines().count(), 10);
    }

    #[tokio::test]
    async fn read_limit_capped_at_2000_lines() {
        let _t = TestRoot::new();
        let many = (0..3000).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        run(FileWrite, serde_json::json!({"path": "m.txt", "content": many})).await;
        let out = run(
            FileRead,
            serde_json::json!({"path": "m.txt", "limit": 99999}),
        )
        .await;
        assert_eq!(out["content"].as_str().unwrap().lines().count(), 2000);
        assert_eq!(out["truncated"], true);
    }

    #[tokio::test]
    async fn grep_paginates_with_offset() {
        let _t = TestRoot::new();
        let content = (0..50).map(|i| format!("needle {i}")).collect::<Vec<_>>().join("\n");
        run(FileWrite, serde_json::json!({"path": "g/hay.txt", "content": content})).await;
        let out = run(
            Grep,
            serde_json::json!({"pattern": "needle", "path": "g", "max_matches": 10}),
        )
        .await;
        assert_eq!(out["count"], 10);
        assert_eq!(out["truncated"], true);
        assert!(out["truncated_reason"].as_str().unwrap().contains("offset=10"));
        // Next page continues where the first left off.
        let out2 = run(
            Grep,
            serde_json::json!({"pattern": "needle", "path": "g", "max_matches": 10, "offset": 10}),
        )
        .await;
        assert_eq!(out2["count"], 10);
        assert_ne!(out["matches"][0]["text"], out2["matches"][0]["text"]);
    }

    #[tokio::test]
    async fn grep_cuts_long_lines() {
        let _t = TestRoot::new();
        let long_line = "a".repeat(2000);
        run(
            FileWrite,
            serde_json::json!({"path": "l.txt", "content": format!("prefix {long_line}")}),
        )
        .await;
        let out = run(Grep, serde_json::json!({"pattern": "prefix", "path": "."})).await;
        assert_eq!(out["count"], 1);
        assert_eq!(out["matches"][0]["line_truncated"], true);
        assert!(out["matches"][0]["text"].as_str().unwrap().chars().count() <= 500);
    }
    #[test]
    fn machine_workspace_is_per_bot_and_sanitized() {
        let a = machine_workspace("bot_123_456");
        let b = machine_workspace("bot_789_000");
        assert_ne!(a, b, "each bot gets its own machine");
        assert!(a.ends_with("bots/bot_123_456/machine/workspace"), "{a:?}");
        let evil = machine_workspace("../escape");
        assert!(evil.ends_with("bots/___escape/machine/workspace"), "{evil:?}");
    }

    #[tokio::test]
    async fn write_flags_file_changed_since_this_turn_read_it() {
        use crate::server::turn_pool::{scope_turn_meta, TurnMeta};
        let _root = TestRoot::new();
        run(FileWrite, serde_json::json!({ "path": "shared.txt", "content": "v1" })).await;
        let meta = |turn_id: &str| TurnMeta {
            turn_id: turn_id.to_string(),
            seq: 1,
            key: "chat:s".to_string(),
        };
        // Turn A reads the file.
        scope_turn_meta(meta("turn-a"), async {
            run(FileRead, serde_json::json!({ "path": "shared.txt" })).await;
        })
        .await;
        // Turn B (which never read it) overwrites: no accusation.
        let out_b = scope_turn_meta(meta("turn-b"), async {
            run(FileWrite, serde_json::json!({ "path": "shared.txt", "content": "v2" })).await
        })
        .await;
        assert_eq!(out_b["changed_since_read"], false);
        // Turn A writes from its stale read: its write lands (last
        // writer wins) but the result must say the file changed.
        let out_a = scope_turn_meta(meta("turn-a"), async {
            run(FileWrite, serde_json::json!({ "path": "shared.txt", "content": "v3" })).await
        })
        .await;
        assert_eq!(out_a["changed_since_read"], true, "{out_a}");
        assert!(
            out_a["warning"].as_str().unwrap().contains("changed since you read it"),
            "{out_a}"
        );
        assert_eq!(
            std::fs::read_to_string(_root.path().join("shared.txt")).unwrap(),
            "v3"
        );
        // Turn A writes again: its own stamp moved with its write,
        // so no false accusation against itself.
        let out_a2 = scope_turn_meta(meta("turn-a"), async {
            run(FileWrite, serde_json::json!({ "path": "shared.txt", "content": "v4" })).await
        })
        .await;
        assert_eq!(out_a2["changed_since_read"], false, "{out_a2}");
    }

    #[tokio::test]
    async fn write_gate_serializes_concurrent_writes_of_one_bot() {
        // Two appends racing from sibling turns both land whole:
        // the gate keeps the read-modify-write of each append
        // atomic, so neither payload is lost or interleaved.
        let _root = TestRoot::new();
        run(FileWrite, serde_json::json!({ "path": "log.txt", "content": "start" })).await;
        let a = tokio::spawn(async {
            FileAppend
                .execute(serde_json::json!({ "path": "log.txt", "text": "AAAA" }))
                .await
                .unwrap()
        });
        let b = tokio::spawn(async {
            FileAppend
                .execute(serde_json::json!({ "path": "log.txt", "text": "BBBB" }))
                .await
                .unwrap()
        });
        a.await.unwrap();
        b.await.unwrap();
        let body = std::fs::read_to_string(_root.path().join("log.txt")).unwrap();
        assert!(body.contains("AAAA") && body.contains("BBBB"), "{body}");
        assert_eq!(body.len(), "start".len() + 1 + 4 + 1 + 4, "{body}");
    }

    #[tokio::test]
    async fn active_root_follows_the_turn_bot() {
        use crate::groups::bot_factory::{BotFactoryContext, BotFactoryExecutor, BOT_FACTORY_CONTEXT};
        use crate::groups::bot_factory::{CreateBotRequest, CreatedBot};
        use std::sync::Arc;

        struct StubExecutor;
        #[async_trait::async_trait]
        impl BotFactoryExecutor for StubExecutor {
            async fn create_bot(
                &self,
                _ctx: &BotFactoryContext,
                _req: &CreateBotRequest,
            ) -> Result<CreatedBot, String> {
                Err("stub".to_string())
            }
        }

        let _root = TestRoot::new();
        let _home = TestHome::new();
        // The bot branch only applies when the operator override is
        // absent; TestRoot sets BOOM_TOOL_ROOT process-wide, so clear
        // it while this test holds the lock (restored at the end).
        let prev_tool_root = std::env::var_os("BOOM_TOOL_ROOT");
        std::env::remove_var("BOOM_TOOL_ROOT");
        // Outside any bot turn: the legacy root (the TestRoot cwd).
        assert_eq!(active_root(), tools_root());
        let ctx = BotFactoryContext {
            executor: Arc::new(StubExecutor),
            group_id: None,
            requester_bot_id: "bot_42".to_string(),
            requester_bot_name: "Answer".to_string(),
        };
        let root = BOT_FACTORY_CONTEXT.scope(ctx, async { active_root() }).await;
        assert_eq!(root, machine_workspace("bot_42"));
        assert!(root.is_dir(), "workspace is created on demand");
        // A file resolved inside the turn lands in the bot's machine…
        let ctx2 = BotFactoryContext {
            executor: Arc::new(StubExecutor),
            group_id: None,
            requester_bot_id: "bot_42".to_string(),
            requester_bot_name: "Answer".to_string(),
        };
        let resolved = BOT_FACTORY_CONTEXT
            .scope(ctx2, async { resolve_safe("notes/today.txt") })
            .await
            .expect("inside path resolves");
        assert!(resolved.starts_with(&root), "{resolved:?}");
        // …and an outside absolute path is refused.
        let ctx3 = BotFactoryContext {
            executor: Arc::new(StubExecutor),
            group_id: None,
            requester_bot_id: "bot_42".to_string(),
            requester_bot_name: "Answer".to_string(),
        };
        let refused = BOT_FACTORY_CONTEXT
            .scope(ctx3, async { resolve_safe("/etc/passwd") })
            .await;
        assert!(refused.is_err(), "outside path must be refused");
        if let Some(v) = prev_tool_root {
            std::env::set_var("BOOM_TOOL_ROOT", v);
        }
    }

    #[tokio::test]
    async fn fs_jail_override_pins_root_ahead_of_ambient_roots() {
        // Secret-shield F1: while the route-scoped override is
        // installed, it is the ONLY jail root — ahead of the
        // $BOOM_TOOL_ROOT operator override (TestRoot sets it for
        // this test) and ahead of any store path.
        let _root = TestRoot::new();
        let jail = tempfile::tempdir().unwrap();
        let jail_path = jail.path().to_path_buf();
        let (active, roots, inside, outside) = with_fs_jail(jail_path.clone(), async {
            (
                active_root(),
                jail_roots(),
                resolve_safe("notes.txt"),
                resolve_safe("/etc/passwd"),
            )
        })
        .await;
        assert_eq!(active, jail_path);
        assert_eq!(roots, vec![jail_path.canonicalize().unwrap()]);
        assert!(inside.is_ok(), "inside path must resolve: {inside:?}");
        assert!(outside.is_err(), "outside path must be refused");
        // The override is task-scoped: outside the scope the ambient
        // root is back (the TestRoot), untouched.
        assert_eq!(active_root(), tools_root());
    }

    #[test]
    fn granted_roots_roundtrip_and_validation() {
        let _root = TestRoot::new();
        let _home = TestHome::new();
        let proj = tempfile::tempdir().unwrap();
        let proj_path = proj.path().to_string_lossy().into_owned();

        // Nothing granted yet.
        assert!(granted_roots("bot_7").is_empty());
        // Grant + read back (canonicalized).
        let saved = save_granted_roots("bot_7", &[proj_path.clone()]).unwrap();
        assert_eq!(saved.len(), 1);
        assert_eq!(granted_roots("bot_7"), saved);
        // The grants file lives inside the bot's machine home.
        assert!(grants_file("bot_7").ends_with("bots/bot_7/machine/grants.json"));
        // Validation: relative paths and missing dirs are refused,
        // and a refused save leaves the previous list untouched.
        assert!(save_granted_roots("bot_7", &["relative/dir".to_string()]).is_err());
        assert!(save_granted_roots("bot_7", &["/definitely/not/here/xyz".to_string()]).is_err());
        assert_eq!(granted_roots("bot_7").len(), 1);
        // Revoke = save the empty list.
        save_granted_roots("bot_7", &[]).unwrap();
        assert!(granted_roots("bot_7").is_empty());
    }

    #[tokio::test]
    async fn granted_folder_is_inside_the_jail_for_the_turn_bot() {
        use crate::groups::bot_factory::{BotFactoryContext, BotFactoryExecutor, BOT_FACTORY_CONTEXT};
        use crate::groups::bot_factory::{CreateBotRequest, CreatedBot};
        use std::sync::Arc;

        struct StubExecutor;
        #[async_trait::async_trait]
        impl BotFactoryExecutor for StubExecutor {
            async fn create_bot(
                &self,
                _ctx: &BotFactoryContext,
                _req: &CreateBotRequest,
            ) -> Result<CreatedBot, String> {
                Err("stub".to_string())
            }
        }

        let _root = TestRoot::new();
        let _home = TestHome::new();
        let prev_tool_root = std::env::var_os("BOOM_TOOL_ROOT");
        std::env::remove_var("BOOM_TOOL_ROOT");

        let proj = tempfile::tempdir().unwrap();
        std::fs::write(proj.path().join("code.rs"), "fn main() {}").unwrap();
        save_granted_roots("bot_9", &[proj.path().to_string_lossy().into_owned()]).unwrap();

        let mk_ctx = || BotFactoryContext {
            executor: Arc::new(StubExecutor),
            group_id: None,
            requester_bot_id: "bot_9".to_string(),
            requester_bot_name: "Nine".to_string(),
        };
        // A file inside the granted folder resolves for this bot…
        let target = proj.path().join("code.rs").to_string_lossy().into_owned();
        let resolved = BOT_FACTORY_CONTEXT
            .scope(mk_ctx(), async { resolve_safe(&target) })
            .await;
        assert!(resolved.is_ok(), "granted path must resolve: {resolved:?}");
        // …but the folder's parent stays off-limits.
        let parent = proj.path().parent().unwrap().join("outside.txt").to_string_lossy().into_owned();
        let refused = BOT_FACTORY_CONTEXT
            .scope(mk_ctx(), async { resolve_safe(&parent) })
            .await;
        assert!(refused.is_err(), "ungranted parent must be refused");
        if let Some(v) = prev_tool_root {
            std::env::set_var("BOOM_TOOL_ROOT", v);
        }
    }

}
