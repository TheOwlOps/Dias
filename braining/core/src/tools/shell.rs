//! Shell tools — Rust port of `agent/src/tools/shell.py`.
//!
//! Safety model (mirrors the Python module):
//! * Commands are **never** run through a shell. A string command is
//!   tokenised with `shell-words` (shlex-style), so `;`, `|`, `&&`, `$(…​)`
//!   are passed as literal arguments, never interpreted.
//! * A blocklist rejects obviously destructive commands (`rm -rf /`,
//!   `mkfs`, `dd` on `/dev/*`, fork bombs, power commands).
//! * `cwd` is confined to the tool root so a call cannot escape the tree.
//! * Output is capped at 100 KiB per stream; `shell_run` kills the child
//!   after `timeout` seconds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::AsyncReadExt;

use super::fs::{active_root, jail_roots};
use super::{opt_u64, req_str, schema_of, Tool, ToolError};

/// Output cap per stream, matching the Python module.
const MAX_OUTPUT_BYTES: usize = 100 * 1024;

/// When a stream exceeds this many chars, the full output is spilled to a
/// temp file and only head/tail lines return to the model — so a runaway
/// build log can't flood the context. Mirrors Claude Code's spill-to-file.
const SPILL_ABOVE_CHARS: usize = 128 * 1024;
/// Lines kept from the head and tail of a spilled stream.
const SPILL_HEAD_TAIL_LINES: usize = 100;

/// The command argument, accepting both `cmd` (canonical) and `command`
/// (what LLM function-calling specs often emit instead).
fn cmd_arg(args: &Value) -> Option<&Value> {
    args.get("cmd").or_else(|| args.get("command"))
}

/// Split a command into argv. Strings go through shell-words (never a shell).
fn split_cmd(args: &Value) -> Result<Vec<String>, ToolError> {
    match cmd_arg(args) {
        Some(Value::Array(arr)) => arr
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| ToolError::InvalidArgs("cmd array must contain strings".into()))
            })
            .collect(),
        Some(Value::String(s)) => shell_words::split(s)
            .map_err(|e| ToolError::InvalidArgs(format!("cannot parse command: {e}"))),
        _ => Err(ToolError::InvalidArgs(
            "missing required argument 'cmd' (or 'command') (string or array of strings)".into(),
        )),
    }
}

/// True when the raw command string looks like a fork bomb (`:(){ … };:`).
fn looks_like_fork_bomb(s: &str) -> bool {
    let mut idx = 0;
    while let Some(pos) = s[idx..].find(":()") {
        if s[idx + pos + 3..].trim_start().starts_with('{') {
            return true;
        }
        idx += pos + 3;
    }
    false
}

/// Reject dangerous commands. Port of `_is_blocked` in `shell.py`.
fn check_dangerous(argv: &[String]) -> Result<(), ToolError> {
    let Some(first) = argv.first() else {
        return Err(ToolError::InvalidArgs("empty command".into()));
    };
    let exe = Path::new(first)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(first)
        .to_string();

    if matches!(exe.as_str(), "shutdown" | "reboot" | "poweroff" | "halt" | "init") {
        return Err(ToolError::Blocked(format!("dangerous command '{exe}'")));
    }
    if exe == "mkfs" || exe.starts_with("mkfs.") {
        return Err(ToolError::Blocked(format!("dangerous command '{exe}'")));
    }
    if exe == "dd" {
        for arg in &argv[1..] {
            if arg.starts_with("if=/dev/") || arg.starts_with("of=/dev/") {
                return Err(ToolError::Blocked(
                    "dd touching raw devices is blocked".into(),
                ));
            }
        }
    }
    if exe == "rm" {
        if argv.iter().any(|a| a == "--no-preserve-root") {
            return Err(ToolError::Blocked("dangerous rm invocation".into()));
        }
        let mut flags = String::new();
        let mut targets = Vec::new();
        for a in &argv[1..] {
            if let Some(f) = a.strip_prefix('-') {
                if !f.starts_with('-') {
                    flags.push_str(f);
                }
            } else {
                targets.push(a.as_str());
            }
        }
        if flags.contains('r') && flags.contains('f') {
            for t in targets {
                let norm = t.trim_end_matches('/');
                if norm.is_empty() || norm == "/" || norm == "/*" {
                    return Err(ToolError::Blocked("rm -rf on filesystem root is blocked".into()));
                }
            }
        }
    }
    Ok(())
}

/// Resolve `cwd` (optional) and confine it to the active root — the
/// acting bot's machine workspace (see `tools::fs::active_root`).
fn resolve_cwd(cwd: Option<&str>) -> Result<std::path::PathBuf, ToolError> {
    let root = active_root().canonicalize().map_err(ToolError::Io)?;
    let target = match cwd {
        Some(c) => {
            let p = Path::new(c);
            let joined = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
            joined.canonicalize().map_err(|_| {
                ToolError::InvalidArgs(format!("cwd does not exist: '{c}'"))
            })?
        }
        None => root.clone(),
    };
    if !jail_roots().iter().any(|r| target.starts_with(r)) {
        return Err(ToolError::Blocked(format!(
            "cwd '{}' is outside the allowed root",
            target.to_string_lossy()
        )));
    }
    Ok(target)
}

/// Canonicalize as much of `p` as exists, re-appending the missing
/// tail (same lenient walk as `fs::resolve_safe`).
fn canonicalize_lenient(p: &Path) -> PathBuf {
    let mut probe = p.to_path_buf();
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    loop {
        match probe.canonicalize() {
            Ok(c) => {
                let mut out = c;
                for name in missing.iter().rev() {
                    out.push(name);
                }
                return out;
            }
            Err(_) => match probe.file_name() {
                Some(name) => {
                    missing.push(name.to_os_string());
                    match probe.parent() {
                        Some(par) => probe = par.to_path_buf(),
                        None => return p.to_path_buf(),
                    }
                }
                None => return p.to_path_buf(),
            },
        }
    }
}

/// True when one command argument points outside the jail root.
/// Absolute Unix paths, Windows drive paths, UNC paths and `~` home
/// paths are checked against the root; relative paths are checked
/// after resolving against the working directory (so `../` escapes
/// and symlinked subpaths are caught by canonicalization).
fn path_token_outside(tok: &str, roots: &[PathBuf], cwd: &Path) -> bool {
    let bytes = tok.as_bytes();
    if tok.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        let norm = tok.replace('/', "\\").to_lowercase();
        return !roots.iter().any(|r| {
            norm.starts_with(&r.to_string_lossy().replace('/', "\\").to_lowercase())
        });
    }
    if tok.starts_with("\\\\") || tok.starts_with('~') {
        return true;
    }
    if !tok.contains('/') && !tok.contains('\\') {
        return false;
    }
    let resolved = canonicalize_lenient(&cwd.join(tok));
    !roots.iter().any(|r| resolved.starts_with(r))
}

/// NativeSandbox guard for shell commands: the working directory is
/// already jailed (see `resolve_cwd`); this stops the command's own
/// path arguments from reaching outside the bot's machine workspace —
/// the accident this exists to prevent is a bot deleting or reading
/// the USER's files on the host OS. It is an accident-and-casual-escape
/// jail, not a boundary against a deliberately adversarial process
/// (that takes an OS-level sandbox); the approval gate still vets
/// every shell call before this runs.
fn guard_argv_paths(argv: &[String], cwd: &Path, roots: &[PathBuf]) -> Result<(), ToolError> {
    for raw in &argv[1..] {
        if raw.contains("://") {
            continue;
        }
        let value = if raw.starts_with('-') {
            match raw.split_once('=') {
                Some((_, v)) => v,
                None => continue,
            }
        } else {
            raw.as_str()
        };
        if value.is_empty() {
            continue;
        }
        if path_token_outside(value, roots, cwd) {
            return Err(ToolError::Blocked(format!(
                "path '{value}' is outside this bot's machine workspace ({}) and its granted folders — bots run inside their own machine, and the user's files outside it are off-limits. Work inside the workspace, or ask the user to grant the folder (bot panel → Granted folders).",
                roots.first().map(|r| r.display().to_string()).unwrap_or_default()
            )));
        }
    }
    Ok(())
}

/// Truncate a captured stream at 100 KiB, like the Python `_truncate`.
fn truncate_stream(data: &[u8]) -> String {
    let mut truncated = false;
    let mut slice = data;
    if slice.len() > MAX_OUTPUT_BYTES {
        slice = &slice[..MAX_OUTPUT_BYTES];
        truncated = true;
    }
    let mut s = String::from_utf8_lossy(slice).into_owned();
    if truncated {
        s.push_str("\n...[truncated at 100KB]...");
    }
    s
}

/// Spill an oversized stream to a temp file, returning head/tail lines plus
/// the spill path. The model gets the gist (first/last 100 lines) and can
/// `file_read` the spilled file with offset/limit for the middle.
fn spill_stream(data: &[u8], stream_name: &str) -> (String, Option<String>, usize) {
    let text = String::from_utf8_lossy(data);
    let total_chars = text.chars().count();
    if total_chars <= SPILL_ABOVE_CHARS {
        return (text.into_owned(), None, total_chars);
    }
    let lines: Vec<&str> = text.lines().collect();
    let total_lines = lines.len();
    let head: Vec<&str> = lines.iter().take(SPILL_HEAD_TAIL_LINES).copied().collect();
    let tail: Vec<&str> = if total_lines > SPILL_HEAD_TAIL_LINES {
        lines[total_lines - SPILL_HEAD_TAIL_LINES.min(total_lines)..].to_vec()
    } else {
        Vec::new()
    };
    // Write the full output where the model can page through it.
    let spill_path = std::env::temp_dir().join(format!(
        "dias-shell-{}-{}.log",
        stream_name,
        uuid::Uuid::new_v4().to_string().chars().take(8).collect::<String>()
    ));
    let spilled = std::fs::write(&spill_path, data).is_ok();
    let path_str = if spilled {
        Some(spill_path.to_string_lossy().to_string())
    } else {
        None
    };
    let mut out = head.join("\n");
    out.push_str(&format!(
        "\n…[output too large ({total_chars} chars, {total_lines} lines): \
         showing first/last {SPILL_HEAD_TAIL_LINES} lines]",
    ));
    if !tail.is_empty() {
        out.push_str("\n--- tail ---\n");
        out.push_str(&tail.join("\n"));
    }
    if let Some(p) = &path_str {
        out.push_str(&format!(
            "\nFull output spilled to: {p} (use file_read with offset/limit to page it)"
        ));
    }
    (out, path_str, total_chars)
}

// ---------------------------------------------------------------------------
// Child-process environment isolation (secret-egress Phase 0, audit I5/E7)
// ---------------------------------------------------------------------------

/// Baseline environment keys a shell child may inherit from Dias's own
/// process. Everything else — provider API keys, channel tokens,
/// `DIAS_*` secrets (client secrets, the egress proxy URL with its
/// password), and arbitrary operator env — is scrubbed: children get
/// ONLY this allowlist. This mirrors the MCP stdio precedent in
/// `plugins/dias-mcp/src/client.rs` (`CHILD_ENV_ALLOWLIST`, which lives
/// in a crate dias-core cannot import, so the list is replicated here —
/// keep the two in step). Matching is case-insensitive (harmless on
/// Unix, correct for Windows' `Path`), and any `LC_*` locale key also
/// passes.
///
/// Deliberately NO `DIAS_*` key is allowlisted: every `DIAS_*` read in
/// this codebase is in-process core code (connectors, egress, state);
/// no shell-spawned helper reads one (the browser sidecar is spawned by
/// `tools/browser.rs` with its own env handling, and `processes_dir`
/// reads `DIAS_HOME` in the parent only). Shell children therefore
/// need none of them.
const SHELL_CHILD_ENV_ALLOWLIST: &[&str] = &[
    // Executable lookup + home/identity basics a normal shell needs.
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    // Windows counterparts / shell plumbing.
    "USERNAME",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "SystemRoot",
    "SystemDrive",
    "WINDIR",
    "ComSpec",
    "PATHEXT",
    // Temp dirs.
    "TEMP",
    "TMP",
    "TMPDIR",
    // Locale (plus every `LC_*`, handled in `shell_env_key_allowed`).
    "LANG",
    // Proxy routing config — NOT provider secrets: they describe how
    // THIS machine reaches the network, and child tools (`npm`, `pip`,
    // `curl`, `git`) cannot reach any registry without them on a
    // proxied network. Same reasoning (and same deadlock evidence) as
    // the MCP precedent. `DIAS_PROXY_URL` is NOT in this family — it
    // is Dias's own credential-bearing URL and stays out.
    "http_proxy",
    "https_proxy",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
    // TLS trust + proxy-operation config: filesystem paths and boolean
    // flags, never secrets (see the MCP precedent for the live
    // evidence). Deliberately NOT passed: `NODE_OPTIONS` (injects code
    // into every Node child).
    "NODE_EXTRA_CA_CERTS",
    "NODE_USE_ENV_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
];

fn shell_env_key_allowed(key: &str) -> bool {
    SHELL_CHILD_ENV_ALLOWLIST
        .iter()
        .any(|k| k.eq_ignore_ascii_case(key))
        || key.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("LC_"))
}

/// The environment a shell child gets: the allowlisted subset of
/// `parent` (pure — unit-testable without spawning). Case-insensitive
/// duplicates collapse to the first occurrence.
fn shell_child_env(parent: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    for (k, v) in parent {
        if shell_env_key_allowed(k) && !env.iter().any(|(ek, _)| ek.eq_ignore_ascii_case(k)) {
            env.push((k.clone(), v.clone()));
        }
    }
    env
}

/// Scrub a command's environment down to [`shell_child_env`] of the
/// current process env. Used by BOTH spawn sites (`shell_run` and
/// `shell_bg`) so no shell child ever inherits Dias's process secrets.
fn apply_shell_child_env(cmd: &mut tokio::process::Command) {
    let parent: Vec<(String, String)> = std::env::vars().collect();
    cmd.env_clear();
    cmd.envs(shell_child_env(&parent));
}

// ---------------------------------------------------------------------------
// shell_run
// ---------------------------------------------------------------------------

pub struct ShellRun;
#[async_trait]
impl Tool for ShellRun {
    fn name(&self) -> &str {
        "shell_run"
    }
    fn description(&self) -> &str {
        "Run a command synchronously (no shell), capturing stdout/stderr. \
         Kills the process after `timeout` seconds. Output over 128K chars is \
         spilled to a temp file; head/tail lines return inline."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("cmd", "string", "Command: a string (shlex-split, never a shell) or an argv array"),
                ("command", "string", "Alias of `cmd` — accepted in its place."),
                ("timeout", "integer", "Seconds before the process is killed (default 30)"),
                ("cwd", "string", "Working directory, confined to this bot's machine workspace"),
            ],
            &["cmd"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let raw = cmd_arg(&args).and_then(Value::as_str).map(str::to_string);
        // Fork-bomb check on the raw string first: a bomb rarely survives
        // shlex-style splitting intact.
        if let Some(ref s) = raw {
            if looks_like_fork_bomb(s) {
                return Err(ToolError::Blocked(
                    "dangerous command (fork bomb pattern)".into(),
                ));
            }
        }
        let argv = split_cmd(&args)?;
        check_dangerous(&argv)?;
        let timeout_s = opt_u64(&args, "timeout", 30).clamp(1, 3600);
        let cwd = resolve_cwd(args.get("cwd").and_then(Value::as_str))?;
        guard_argv_paths(&argv, &cwd, &jail_roots())?;

        let mut command = tokio::process::Command::new(&argv[0]);
        super::hide_console_window(&mut command);
        apply_shell_child_env(&mut command);
        command
            .args(&argv[1..])
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|e| {
            ToolError::Other(format!("failed to spawn '{}': {e}", argv[0]))
        })?;

        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();

        // Collect output, then wait — all under the timeout.
        let collect = async {
            let mut out = Vec::new();
            let mut err = Vec::new();
            if let Some(mut p) = stdout.take() {
                p.read_to_end(&mut out).await.map_err(ToolError::Io)?;
            }
            if let Some(mut p) = stderr.take() {
                p.read_to_end(&mut err).await.map_err(ToolError::Io)?;
            }
            let status = child.wait().await.map_err(ToolError::Io)?;
            Ok::<_, ToolError>((out, err, status))
        };

        match tokio::time::timeout(Duration::from_secs(timeout_s), collect).await {
            Ok(Ok((out, err, status))) => {
                // Spill oversized streams to temp files instead of flooding
                // the context; truncate_stream remains the per-stream cap
                // for the non-spilled path.
                let (stdout_s, stdout_spill, _) = spill_stream(&out, "stdout");
                let (stderr_s, stderr_spill, _) = spill_stream(&err, "stderr");
                // Fall back to the 100KB cap when spill didn't trigger but
                // the stream is still over the per-stream limit.
                let stdout_final = if stdout_spill.is_none() {
                    truncate_stream(&out)
                } else {
                    stdout_s
                };
                let stderr_final = if stderr_spill.is_none() {
                    truncate_stream(&err)
                } else {
                    stderr_s
                };
                Ok(serde_json::json!({
                    "exit_code": status.code(),
                    "success": status.success(),
                    "stdout": stdout_final,
                    "stderr": stderr_final,
                    "stdout_spilled_to": stdout_spill,
                    "stderr_spilled_to": stderr_spill,
                    "timed_out": false,
                }))
            }
            Ok(Err(e)) => Err(e),
            Err(_) => {
                // Timeout: kill and reap so we never leak a zombie.
                let _ = child.kill().await;
                let _ = child.wait().await;
                Err(ToolError::Timeout(timeout_s))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Background job registry for shell_bg / process_list / process_output /
// process_kill
// ---------------------------------------------------------------------------

struct BgJob {
    child: tokio::process::Child,
    cmd: String,
    pid: Option<u32>,
    started_unix: u64,
    log_path: PathBuf,
}

/// Directory holding one combined stdout/stderr log per background job:
/// `$DIAS_HOME/processes/`, or a temp dir when `DIAS_HOME` is unset
/// (mirrors `spill_stream`'s use of the temp dir).
fn processes_dir() -> PathBuf {
    match std::env::var("DIAS_HOME") {
        Ok(home) if !home.is_empty() => PathBuf::from(home).join("processes"),
        _ => std::env::temp_dir().join("dias-processes"),
    }
}

/// Read at most this many bytes from the end of a job log when tailing,
/// so a chatty long-running job cannot blow up memory.
const TAIL_READ_CAP: u64 = 4 * 1024 * 1024;

/// Last `max_lines` lines of a job log, read from the file's tail.
/// A missing/unreadable log yields an empty string.
fn read_output_tail(path: &Path, max_lines: usize) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(TAIL_READ_CAP);
    if start > 0 && file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        // The byte window may have cut the first line in half; drop it.
        lines.remove(0);
    }
    let skip = lines.len().saturating_sub(max_lines);
    lines[skip..].join("\n")
}

static JOBS: OnceLock<Arc<Mutex<HashMap<String, BgJob>>>> = OnceLock::new();

fn job_registry() -> Arc<Mutex<HashMap<String, BgJob>>> {
    JOBS.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
        .clone()
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// shell_bg
// ---------------------------------------------------------------------------

pub struct ShellBg;
#[async_trait]
impl Tool for ShellBg {
    fn name(&self) -> &str {
        "shell_bg"
    }
    fn description(&self) -> &str {
        "Start a command in the background (no shell). Returns a job id; \
         stdout/stderr are captured to a per-job log file — read them with \
         process_output; manage jobs with process_list / process_kill."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("cmd", "string", "Command: a string (shlex-split, never a shell) or an argv array"),
                ("command", "string", "Alias of `cmd` — accepted in its place."),
                ("cwd", "string", "Working directory, confined to this bot's machine workspace"),
            ],
            &["cmd"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let raw = cmd_arg(&args).and_then(Value::as_str).map(str::to_string);
        if let Some(ref s) = raw {
            if looks_like_fork_bomb(s) {
                return Err(ToolError::Blocked(
                    "dangerous command (fork bomb pattern)".into(),
                ));
            }
        }
        let argv = split_cmd(&args)?;
        check_dangerous(&argv)?;
        let cwd = resolve_cwd(args.get("cwd").and_then(Value::as_str))?;
        guard_argv_paths(&argv, &cwd, &jail_roots())?;

        // Capture combined stdout+stderr to a per-job log file so the
        // output stays readable via process_output (previously Stdio::null
        // threw it away).
        let job_id = uuid::Uuid::new_v4().to_string();
        let log_path = processes_dir().join(format!("{job_id}.log"));
        if let Some(dir) = log_path.parent() {
            std::fs::create_dir_all(dir).map_err(ToolError::Io)?;
        }
        let log_file = std::fs::File::create(&log_path).map_err(ToolError::Io)?;
        let log_file_err = log_file.try_clone().map_err(ToolError::Io)?;
        let log_path_str = log_path.to_string_lossy().into_owned();

        let mut command = tokio::process::Command::new(&argv[0]);
        super::hide_console_window(&mut command);
        apply_shell_child_env(&mut command);
        command
            .args(&argv[1..])
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(log_file_err));
        let child = command.spawn().map_err(|e| {
            ToolError::Other(format!("failed to spawn '{}': {e}", argv[0]))
        })?;

        let cmdline = argv.join(" ");
        let registry = job_registry();
        let pid = {
            let mut jobs = registry
                .lock()
                .map_err(|e| ToolError::Other(format!("job registry poisoned: {e}")))?;
            let pid = child.id();
            jobs.insert(
                job_id.clone(),
                BgJob {
                    pid,
                    child,
                    cmd: cmdline.clone(),
                    started_unix: now_unix(),
                    log_path,
                },
            );
            pid
        };
        Ok(serde_json::json!({
            "job_id": job_id,
            "pid": pid,
            "cmd": cmdline,
            "log_path": log_path_str,
        }))
    }
}

// ---------------------------------------------------------------------------
// process_list
// ---------------------------------------------------------------------------

pub struct ProcessList;
#[async_trait]
impl Tool for ProcessList {
    fn name(&self) -> &str {
        "process_list"
    }
    fn description(&self) -> &str {
        "List background jobs started by `shell_bg`, with running state and exit codes. \
         Use to check on a long-running job or find its job id. Do NOT use for foreground commands -- use `shell_run`. \
         Takes no parameters."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let registry = job_registry();
        let mut jobs = registry
            .lock()
            .map_err(|e| ToolError::Other(format!("job registry poisoned: {e}")))?;
        let mut list = Vec::new();
        for (id, job) in jobs.iter_mut() {
            let (running, exit_code) = match job.child.try_wait() {
                Ok(None) => (true, Value::Null),
                Ok(Some(status)) => (false, serde_json::json!(status.code())),
                Err(_) => (false, Value::Null),
            };
            list.push(serde_json::json!({
                "job_id": id,
                "cmd": job.cmd,
                "pid": job.pid,
                "running": running,
                "exit_code": exit_code,
                "started_unix": job.started_unix,
                "elapsed_secs": now_unix().saturating_sub(job.started_unix),
                "log_path": job.log_path.to_string_lossy(),
            }));
        }
        list.sort_by(|a, b| a["started_unix"].as_u64().cmp(&b["started_unix"].as_u64()));
        Ok(serde_json::json!({"jobs": list, "count": list.len()}))
    }
}

/// Snapshot of every background job in the registry, in the same
/// wire shape `process_list` returns — read by the unified Tasks
/// view (`server::routes::tasks`). Read-only: it never starts,
/// stops, or reaps anything (a finished child is only *observed*
/// via `try_wait`, exactly like the tool).
pub fn list_bg_jobs() -> Vec<Value> {
    let registry = job_registry();
    let mut jobs = match registry.lock() {
        Ok(g) => g,
        Err(_) => return Vec::new(),
    };
    let mut list = Vec::new();
    for (id, job) in jobs.iter_mut() {
        let (running, exit_code) = match job.child.try_wait() {
            Ok(None) => (true, Value::Null),
            Ok(Some(status)) => (false, serde_json::json!(status.code())),
            Err(_) => (false, Value::Null),
        };
        list.push(serde_json::json!({
            "job_id": id,
            "cmd": job.cmd,
            "pid": job.pid,
            "running": running,
            "exit_code": exit_code,
            "started_unix": job.started_unix,
            "elapsed_secs": now_unix().saturating_sub(job.started_unix),
            "log_path": job.log_path.to_string_lossy(),
        }));
    }
    list.sort_by(|a, b| a["started_unix"].as_u64().cmp(&b["started_unix"].as_u64()));
    list
}

// ---------------------------------------------------------------------------
// process_kill
// ---------------------------------------------------------------------------

pub struct ProcessKill;
#[async_trait]
impl Tool for ProcessKill {
    fn name(&self) -> &str {
        "process_kill"
    }
    fn description(&self) -> &str {
        "Kill a background job started by `shell_bg`. Use to stop a runaway or no-longer-needed job. \
         Do NOT use on jobs you didn't start unless the user asked. `job_id` is required."
    }
    fn schema(&self) -> Value {
        schema_of(&[("job_id", "string", "Job id returned by shell_bg")], &["job_id"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let job_id = req_str(&args, "job_id")?;
        // Remove from the registry first, then kill — the lock must not be
        // held across `.await` (MutexGuard is not Send).
        let mut job = {
            let registry = job_registry();
            let mut jobs = registry
                .lock()
                .map_err(|e| ToolError::Other(format!("job registry poisoned: {e}")))?;
            jobs.remove(&job_id)
                .ok_or_else(|| ToolError::NotFound(format!("no such job: '{job_id}'")))?
        };
        // Best effort: kill, then reap.
        let _ = job.child.kill().await;
        let status = job.child.wait().await.ok();
        Ok(serde_json::json!({
            "ok": true,
            "job_id": job_id,
            "exit_code": status.and_then(|s| s.code()),
        }))
    }
}

// ---------------------------------------------------------------------------
// process_output
// ---------------------------------------------------------------------------

pub struct ProcessOutput;
#[async_trait]
impl Tool for ProcessOutput {
    fn name(&self) -> &str {
        "process_output"
    }
    fn description(&self) -> &str {
        "Read the captured output of a background job started by `shell_bg`. \
         Returns the tail of the job's combined stdout/stderr log plus its \
         running state and exit code. Use to see what a background job \
         printed or to check on its progress. `job_id` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("job_id", "string", "Job id returned by shell_bg"),
                (
                    "lines",
                    "integer",
                    "How many trailing log lines to return (default 200, max 2000)",
                ),
            ],
            &["job_id"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let job_id = req_str(&args, "job_id")?;
        let lines = opt_u64(&args, "lines", 200).clamp(1, 2000) as usize;
        // Snapshot status and log path under the lock; the file read
        // happens after the lock is dropped.
        let (running, exit_code, log_path) = {
            let registry = job_registry();
            let mut jobs = registry
                .lock()
                .map_err(|e| ToolError::Other(format!("job registry poisoned: {e}")))?;
            let job = jobs
                .get_mut(&job_id)
                .ok_or_else(|| ToolError::NotFound(format!("no such job: '{job_id}'")))?;
            let (running, exit_code) = match job.child.try_wait() {
                Ok(None) => (true, Value::Null),
                Ok(Some(status)) => (false, serde_json::json!(status.code())),
                Err(_) => (false, Value::Null),
            };
            (running, exit_code, job.log_path.clone())
        };
        let output = read_output_tail(&log_path, lines);
        Ok(serde_json::json!({
            "job_id": job_id,
            "running": running,
            "exit_code": exit_code,
            "output": output,
            "log_path": log_path.to_string_lossy(),
        }))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::super::test_support::TestRoot;
    use super::*;
    use std::time::Instant;

    async fn run<T: Tool>(tool: T, args: Value) -> Result<Value, ToolError> {
        tool.execute(args).await
    }

    #[tokio::test]
    async fn run_echo_captures_output() {
        let _root = TestRoot::new();
        let out = run(
            ShellRun,
            serde_json::json!({"cmd": ["echo", "hello dias"]}),
        )
        .await
        .unwrap();
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "hello dias");
        assert_eq!(out["timed_out"], false);
    }

    #[tokio::test]
    async fn command_alias_of_cmd() {
        // LLM function-calling specs emit `command`; it must behave like `cmd`.
        let _root = TestRoot::new();
        let out = run(ShellRun, serde_json::json!({"command": "echo via-command"}))
            .await
            .unwrap();
        assert_eq!(out["exit_code"], 0);
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "via-command");
        let out = run(ShellBg, serde_json::json!({"command": ["sleep", "60"]}))
            .await
            .unwrap();
        let job_id = out["job_id"].as_str().unwrap().to_string();
        run(ProcessKill, serde_json::json!({"job_id": job_id}))
            .await
            .unwrap();
        // `cmd` still wins when both are present.
        let out = run(
            ShellRun,
            serde_json::json!({"cmd": "echo cmd-wins", "command": "echo ignored"}),
        )
        .await
        .unwrap();
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "cmd-wins");
    }

    #[tokio::test]
    async fn run_string_command_is_split_not_shelled() {
        let _root = TestRoot::new();
        // `;` must be a literal argument, not a shell separator.
        let out = run(ShellRun, serde_json::json!({"cmd": "echo a;b"})).await.unwrap();
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "a;b");
    }

    #[tokio::test]
    async fn run_timeout_kills_process() {
        let _root = TestRoot::new();
        let start = Instant::now();
        let err = run(
            ShellRun,
            serde_json::json!({"cmd": ["sleep", "60"], "timeout": 1}),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ToolError::Timeout(1)));
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[tokio::test]
    async fn dangerous_commands_are_blocked() {
        let _root = TestRoot::new();
        for cmd in [
            serde_json::json!(["rm", "-rf", "/"]),
            serde_json::json!(["shutdown", "-h", "now"]),
            serde_json::json!(["mkfs.ext4", "/dev/sda1"]),
            serde_json::json!(["dd", "if=/dev/zero", "of=/dev/sda"]),
        ] {
            let err = run(ShellRun, serde_json::json!({"cmd": cmd}))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("blocked"), "cmd={cmd}");
        }
        // fork bomb string
        let err = run(ShellRun, serde_json::json!({"cmd": ":(){ :|:& };:"}))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("bomb"));
    }

    #[tokio::test]
    async fn cwd_cannot_escape_root() {
        let _root = TestRoot::new();
        let err = run(
            ShellRun,
            serde_json::json!({"cmd": ["echo", "x"], "cwd": "/etc"}),
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("outside") || err.to_string().contains("blocked"));
    }

    #[tokio::test]
    async fn bg_list_kill_lifecycle() {
        let _root = TestRoot::new();
        let out = run(ShellBg, serde_json::json!({"cmd": ["sleep", "60"]}))
            .await
            .unwrap();
        let job_id = out["job_id"].as_str().unwrap().to_string();

        let out = run(ProcessList, serde_json::json!({})).await.unwrap();
        let job = out["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["job_id"] == job_id)
            .expect("job should be listed");
        assert_eq!(job["running"], true);

        let out = run(ProcessKill, serde_json::json!({"job_id": job_id}))
            .await
            .unwrap();
        assert_eq!(out["ok"], true);

        let out = run(ProcessList, serde_json::json!({})).await.unwrap();
        assert!(out["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|j| j["job_id"] != job_id));

        // killing twice -> not found
        let err = run(ProcessKill, serde_json::json!({"job_id": job_id}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    /// Poll `process_output` until the job exits (bounded); returns the
    /// final output payload.
    async fn wait_for_output(job_id: &str) -> Value {
        for _ in 0..50 {
            let out = run(
                ProcessOutput,
                serde_json::json!({"job_id": job_id}),
            )
            .await
            .unwrap();
            if out["running"] == false {
                return out;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("job {job_id} did not finish in time");
    }

    #[tokio::test]
    async fn bg_output_is_captured() {
        let _root = TestRoot::new();
        let out = run(ShellBg, serde_json::json!({"cmd": ["echo", "hello bg"]}))
            .await
            .unwrap();
        let job_id = out["job_id"].as_str().unwrap().to_string();
        let log_path = out["log_path"]
            .as_str()
            .expect("shell_bg should expose the log path")
            .to_string();
        assert!(
            std::path::Path::new(&log_path).is_file(),
            "log file should exist at {log_path}"
        );

        let final_out = wait_for_output(&job_id).await;
        assert_eq!(final_out["exit_code"], 0);
        assert!(
            final_out["output"].as_str().unwrap().contains("hello bg"),
            "output was: {}",
            final_out["output"]
        );
        assert_eq!(final_out["log_path"], log_path);

        // process_list exposes the same log path for the job.
        let out = run(ProcessList, serde_json::json!({})).await.unwrap();
        let job = out["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["job_id"] == job_id)
            .expect("job should be listed");
        assert_eq!(job["log_path"], log_path);
    }

    #[tokio::test]
    async fn bg_output_includes_stderr() {
        let _root = TestRoot::new();
        let out = run(
            ShellBg,
            serde_json::json!({"cmd": ["python3", "-c", "import sys; print('to-stderr', file=sys.stderr)"]}),
        )
        .await
        .unwrap();
        let job_id = out["job_id"].as_str().unwrap().to_string();
        let final_out = wait_for_output(&job_id).await;
        assert_eq!(final_out["exit_code"], 0);
        assert!(
            final_out["output"].as_str().unwrap().contains("to-stderr"),
            "stderr should land in the combined log, output was: {}",
            final_out["output"]
        );
    }

    #[tokio::test]
    async fn process_output_unknown_job_errors() {
        let _root = TestRoot::new();
        let err = run(
            ProcessOutput,
            serde_json::json!({"job_id": "no-such-job-id"}),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    #[tokio::test]
    async fn huge_output_spills_to_file() {
        let _root = TestRoot::new();
        // Generate >128K chars of stdout via python3 (universally available
        // in this repo's dev/test envs); fall back to seq if missing.
        let gen = "python3 -c \"print('x' * 200000)\"";
        let out = run(ShellRun, serde_json::json!({"cmd": gen}))
            .await
            .unwrap();
        let spill = out["stdout_spilled_to"].as_str();
        assert!(
            spill.is_some(),
            "expected spill, got stdout len hint in: {}",
            out["stdout"].as_str().unwrap_or("")[..200.min(out["stdout"].as_str().unwrap_or("").len())].to_string()
        );
        let path = spill.unwrap();
        assert!(std::path::Path::new(path).is_file());
        // Head/tail notice present inline.
        assert!(out["stdout"].as_str().unwrap().contains("too large"));
        // Full content recoverable from the spill file.
        let full = std::fs::read_to_string(path).unwrap();
        assert!(full.chars().count() > 128 * 1024);
        // Cleanup.
        let _ = std::fs::remove_file(path);
    }

    #[tokio::test]
    async fn normal_output_does_not_spill() {
        let _root = TestRoot::new();
        let out = run(ShellRun, serde_json::json!({"cmd": ["echo", "hi"]}))
            .await
            .unwrap();
        assert!(out["stdout_spilled_to"].is_null());
        assert_eq!(out["stdout"].as_str().unwrap().trim(), "hi");
    }
    #[test]
    fn argv_path_guard_keeps_the_bot_inside_its_machine() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cwd = root.clone();
        let roots: &[PathBuf] = std::slice::from_ref(&root);
        let ok = |argv: &[&str]| {
            let v: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
            guard_argv_paths(&v, &cwd, roots).is_ok()
        };
        let blocked = |argv: &[&str]| !ok(argv);

        // Ordinary work inside the workspace passes.
        assert!(ok(&["cat", "notes.txt"]));
        assert!(ok(&["cat", "sub/dir/file.txt"]));
        assert!(ok(&["echo", "xin chào/bạn"]));
        assert!(ok(&["curl", "https://example.com/a/b"]));
        assert!(ok(&["tool", "--out=dist/app.js"]));
        let inside = format!("{}/a.txt", root.display());
        assert!(ok(&["cat", inside.as_str()]));

        // The user's files outside the machine are off-limits.
        assert!(blocked(&["cat", "/etc/passwd"]));
        assert!(blocked(&["rm", "-rf", "/home/user/Documents"]));
        assert!(blocked(&["cat", "../../etc/passwd"]));
        assert!(blocked(&["cat", "~/.ssh/id_rsa"]));
        assert!(blocked(&["tool", "--out=/etc/cron.d/x"]));
        assert!(blocked(&["type", "C:\\Users\\Son\\file.txt"]));
        assert!(blocked(&["cat", "\\\\server\\share\\f.txt"]));

        // A folder the user granted is inside the jail too.
        let grant = tempfile::tempdir().unwrap();
        let grant_root = grant.path().canonicalize().unwrap();
        let roots2: Vec<PathBuf> = vec![root.clone(), grant_root.clone()];
        let in_grant = format!("{}/proj/code.rs", grant_root.display());
        let v: Vec<String> = vec!["cat".to_string(), in_grant];
        assert!(guard_argv_paths(&v, &cwd, &roots2).is_ok());
        let sibling = format!("{}/secret.txt", grant_root.parent().unwrap().display());
        let v2: Vec<String> = vec!["cat".to_string(), sibling];
        assert!(guard_argv_paths(&v2, &cwd, &roots2).is_err());
    }

    // --- Child env isolation (Phase 0, audit I5/E7) ---

    #[test]
    fn shell_child_env_keeps_baseline_drops_secrets() {
        let parent: Vec<(String, String)> = [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/tester"),
            ("LC_ALL", "C.UTF-8"),
            ("LANG", "en_US.UTF-8"),
            ("DIAS_TEST_SECRET_PLANT", "plant-value"),
            ("DIAS_HOME", "/secret/home"),
            ("DIAS_PROXY_URL", "http://user:pass@proxy:8080"),
            ("DIAS_GOOGLE_CLIENT_SECRET", "client-secret"),
            ("OPENAI_API_KEY", "sk-plant"),
            ("SOME_RANDOM_OPERATOR_VAR", "nope"),
        ]
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let env = shell_child_env(&parent);
        let get = |k: &str| {
            env.iter()
                .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("PATH"), Some("/usr/bin:/bin"));
        assert_eq!(get("HOME"), Some("/home/tester"));
        assert_eq!(get("LC_ALL"), Some("C.UTF-8"));
        assert_eq!(get("LANG"), Some("en_US.UTF-8"));
        for blocked in [
            "DIAS_TEST_SECRET_PLANT",
            "DIAS_HOME",
            "DIAS_PROXY_URL",
            "DIAS_GOOGLE_CLIENT_SECRET",
            "OPENAI_API_KEY",
            "SOME_RANDOM_OPERATOR_VAR",
        ] {
            assert_eq!(get(blocked), None, "{blocked} must not reach shell children");
        }
    }

    /// Real spawn path (foreground): a planted parent-env secret must
    /// NOT appear in the child's `env` output; baseline PATH must.
    #[cfg(unix)]
    #[tokio::test]
    async fn run_child_env_has_no_parent_secrets() {
        let _root = TestRoot::new();
        std::env::set_var("DIAS_TEST_SECRET_PLANT", "FG-PLANT-VALUE-4d1a-distinctive");
        let out = run(ShellRun, serde_json::json!({"cmd": ["env"]}))
            .await
            .unwrap();
        std::env::remove_var("DIAS_TEST_SECRET_PLANT");
        assert_eq!(out["exit_code"], 0);
        let stdout = out["stdout"].as_str().unwrap();
        assert!(
            !stdout.contains("DIAS_TEST_SECRET_PLANT") && !stdout.contains("FG-PLANT-VALUE-4d1a-distinctive"),
            "child inherited a parent secret:\n{stdout}"
        );
        assert!(stdout.contains("PATH="), "baseline PATH missing:\n{stdout}");
    }

    /// Real spawn path (background): same guarantee via `shell_bg`.
    #[cfg(unix)]
    #[tokio::test]
    async fn bg_child_env_has_no_parent_secrets() {
        let _root = TestRoot::new();
        std::env::set_var("DIAS_TEST_SECRET_PLANT", "BG-PLANT-VALUE-7e03-distinctive");
        let out = run(ShellBg, serde_json::json!({"cmd": ["env"]}))
            .await
            .unwrap();
        std::env::remove_var("DIAS_TEST_SECRET_PLANT");
        let job_id = out["job_id"].as_str().unwrap().to_string();
        let final_out = wait_for_output(&job_id).await;
        assert_eq!(final_out["exit_code"], 0);
        let output = final_out["output"].as_str().unwrap();
        assert!(
            !output.contains("DIAS_TEST_SECRET_PLANT") && !output.contains("BG-PLANT-VALUE-7e03-distinctive"),
            "bg child inherited a parent secret:\n{output}"
        );
        assert!(output.contains("PATH="), "baseline PATH missing:\n{output}");
    }

}
