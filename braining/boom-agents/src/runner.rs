//! Headless runner for external CLI agents.
//!
//! The runner spawns the agent's CLI in a caller-chosen working
//! directory, feeds the task via argv or stdin per the record, and
//! interprets stdout per the record's parser. It enforces a hard
//! timeout and bounded output capture so a runaway agent cannot
//! exhaust Boom's memory or run forever.
//!
//! Safety boundary: the external agent runs OUTSIDE Boom's policy
//! layer once spawned (see the crate-level docs). This module's job
//! is faithful, bounded execution — not policy enforcement.

use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::errors::{AgentError, AgentErrorKind};
use crate::registry::{ExternalAgent, OutputParser, PromptDelivery};

/// Raw stdout kept in memory while a run is in flight.
const MAX_STDOUT_STORE: usize = 4 * 1024 * 1024;
/// Only the tail of stderr is kept — it is diagnostic context, not the result.
const MAX_STDERR_TAIL: usize = 64 * 1024;
/// Character cap for a plain-text result (matches Boom's SSH tool cap shape).
const MAX_TEXT_RESULT_CHARS: usize = 100 * 1024;
const TRUNCATED_MARKER: &str = "...[truncated]...";
/// Progress entries kept from a stream-json run.
const MAX_PROGRESS: usize = 50;
/// Characters kept from one assistant text block's first line.
const MAX_PROGRESS_LINE_CHARS: usize = 120;

/// The outcome of one agent run. A timed-out or failed run is still
/// an `Ok` outcome with `is_error` set — `Err` is reserved for
/// failures to start the process at all.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub result_text: String,
    pub progress: Vec<String>,
    pub is_error: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: u128,
    pub cost_usd: Option<f64>,
    pub num_turns: Option<u64>,
    pub stderr_tail: String,
}

/// Build the argv (without the program name) for one run: substitute
/// `{prompt}` and `{cwd}` in every template arg. When the prompt is
/// delivered via argv but no template arg mentions `{prompt}`, the
/// task is appended as the final arg — otherwise the agent would run
/// without ever seeing its task. Stdin delivery never appends.
pub fn build_argv(agent: &ExternalAgent, task: &str, cwd: &Path) -> Vec<String> {
    let cwd_str = cwd.to_string_lossy();
    let mut saw_prompt = false;
    let mut argv: Vec<String> = agent
        .args
        .iter()
        .map(|arg| {
            if arg.contains("{prompt}") {
                saw_prompt = true;
            }
            arg.replace("{prompt}", task)
                .replace("{cwd}", cwd_str.as_ref())
        })
        .collect();
    if agent.prompt_delivery == PromptDelivery::Arg && !saw_prompt {
        argv.push(task.to_string());
    }
    argv
}

/// Parsed summary of a Claude Code `stream-json` output stream.
#[derive(Debug, Clone, Default)]
pub struct StreamParse {
    pub result_text: Option<String>,
    pub is_error: bool,
    pub progress: Vec<String>,
    pub cost_usd: Option<f64>,
    pub num_turns: Option<u64>,
    pub saw_result: bool,
}

fn push_progress(progress: &mut Vec<String>, entry: String) {
    if progress.len() < MAX_PROGRESS {
        progress.push(entry);
    }
}

/// Parse Claude Code headless `stream-json` output, one JSON object
/// per line. Non-JSON lines and unknown event types are skipped —
/// CLIs interleave banners and warnings with the JSON stream.
pub fn parse_stream_json(input: &str) -> StreamParse {
    let mut out = StreamParse::default();
    for line in input.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = match serde_json::from_str(line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        match value.get("type").and_then(Value::as_str) {
            Some("result") => {
                out.saw_result = true;
                out.is_error = value
                    .get("is_error")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if let Some(text) = value.get("result").and_then(Value::as_str) {
                    out.result_text = Some(text.to_string());
                }
                out.cost_usd = value.get("total_cost_usd").and_then(Value::as_f64);
                out.num_turns = value.get("num_turns").and_then(Value::as_u64);
            }
            Some("assistant") => {
                let content = value
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array);
                if let Some(blocks) = content {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("tool_use") => {
                                if let Some(name) = block.get("name").and_then(Value::as_str) {
                                    push_progress(&mut out.progress, format!("tool: {name}"));
                                }
                            }
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    let first_line = text.lines().next().unwrap_or("");
                                    let clipped: String =
                                        first_line.chars().take(MAX_PROGRESS_LINE_CHARS).collect();
                                    if !clipped.is_empty() {
                                        push_progress(&mut out.progress, clipped);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// Cap a plain-text result, marking the cut so the reader knows the
/// agent produced more than what is shown.
fn cap_text_result(text: &str) -> String {
    if text.chars().count() <= MAX_TEXT_RESULT_CHARS {
        return text.to_string();
    }
    let mut capped: String = text.chars().take(MAX_TEXT_RESULT_CHARS).collect();
    capped.push('\n');
    capped.push_str(TRUNCATED_MARKER);
    capped
}

/// On Windows, a console process spawned from the GUI app gets its
/// own black console window. CREATE_NO_WINDOW keeps the agent CLI
/// headless. This is a local copy of the same helper in boom-core's
/// tool layer — this crate is deliberately independent of boom-core,
/// so it carries its own copy. No-op on other platforms.
fn hide_console_window(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);
    #[cfg(not(windows))]
    let _ = cmd;
}

/// Run one task on one agent. `cwd` is decided (and jailed) by the
/// Boom core glue before this call; `timeout` is likewise resolved
/// by the glue from the record's default/max bounds.
pub async fn run_agent(
    agent: &ExternalAgent,
    task: &str,
    cwd: &Path,
    timeout: Duration,
) -> Result<RunOutcome, AgentError> {
    let started = Instant::now();
    let argv = build_argv(agent, task, cwd);

    let mut cmd = tokio::process::Command::new(&agent.command);
    cmd.args(&argv)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    match agent.prompt_delivery {
        PromptDelivery::Stdin => {
            cmd.stdin(Stdio::piped());
        }
        PromptDelivery::Arg => {
            cmd.stdin(Stdio::null());
        }
    }
    hide_console_window(&mut cmd);

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            AgentError::new(
                AgentErrorKind::Spawn,
                format!(
                    "the '{}' command was not found on this machine — install the agent's CLI or fix the command in the agent book",
                    agent.command
                ),
            )
        } else {
            AgentError::new(
                AgentErrorKind::Spawn,
                format!("could not start the '{}' command: {e}", agent.command),
            )
        }
    })?;

    let stdin_handle = child.stdin.take();
    let stdout_handle = child.stdout.take();
    let stderr_handle = child.stderr.take();

    // Shared capture buffers: reader tasks append while the run is in
    // flight, so a timeout kill still leaves the partial output the
    // agent produced up to that point available to the caller.
    let stdout_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
    let stderr_buf: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));

    let stdout_task = stdout_handle.map(|mut reader| {
        let buf = Arc::clone(&stdout_buf);
        tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        // Past the store cap we keep draining (so the
                        // child never blocks on a full pipe) but drop
                        // the bytes.
                        let mut guard = buf.lock().unwrap();
                        let room = MAX_STDOUT_STORE.saturating_sub(guard.len());
                        if room > 0 {
                            guard.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
        })
    });

    let stderr_task = stderr_handle.map(|mut reader| {
        let buf = Arc::clone(&stderr_buf);
        tokio::spawn(async move {
            let mut chunk = [0u8; 8192];
            loop {
                match reader.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = buf.lock().unwrap();
                        guard.extend_from_slice(&chunk[..n]);
                        if guard.len() > MAX_STDERR_TAIL {
                            let excess = guard.len() - MAX_STDERR_TAIL;
                            guard.drain(..excess);
                        }
                    }
                }
            }
        })
    });

    // Feed the task on stdin in its own task so a child that never
    // reads stdin cannot stall the timeout bookkeeping below.
    let stdin_task = stdin_handle.map(|mut stdin| {
        let payload = task.as_bytes().to_vec();
        tokio::spawn(async move {
            let _ = stdin.write_all(&payload).await;
            let _ = stdin.shutdown().await;
        })
    });

    let (exit_code, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => (status.code(), false),
        Ok(Err(e)) => {
            return Err(AgentError::new(
                AgentErrorKind::Io,
                format!("failed while waiting for the '{}' process: {e}", agent.command),
            ));
        }
        Err(_) => {
            // Hard timeout: kill the child; kill_on_drop is the backstop
            // if this await itself is interrupted.
            let _ = child.kill().await;
            let _ = child.wait().await;
            (None, true)
        }
    };

    // Give the reader tasks a brief window to flush the final bytes
    // after exit/kill; the shared buffers already hold everything
    // read so far if they do not finish in time.
    if let Some(handle) = stdout_task {
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }
    if let Some(handle) = stderr_task {
        let _ = tokio::time::timeout(Duration::from_secs(2), handle).await;
    }
    if let Some(handle) = stdin_task {
        handle.abort();
    }

    let stdout_bytes = stdout_buf.lock().unwrap().clone();
    let stderr_bytes = stderr_buf.lock().unwrap().clone();
    let stdout_text = String::from_utf8_lossy(&stdout_bytes).into_owned();
    let stderr_tail = String::from_utf8_lossy(&stderr_bytes).into_owned();
    let duration_ms = started.elapsed().as_millis();

    let (result_text, progress, cost_usd, num_turns, parsed_is_error) = match agent.parser {
        OutputParser::StreamJson => {
            let parsed = parse_stream_json(&stdout_text);
            let result_text = if parsed.saw_result {
                parsed.result_text.clone().unwrap_or_default()
            } else {
                // No final result event (crash or timeout): the best
                // honest result is the agent's own text snippets,
                // joined in order — tool markers are progress, not text.
                parsed
                    .progress
                    .iter()
                    .filter(|p| !p.starts_with("tool: "))
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let parsed_is_error = if parsed.saw_result {
                Some(parsed.is_error)
            } else {
                None
            };
            (
                result_text,
                parsed.progress,
                parsed.cost_usd,
                parsed.num_turns,
                parsed_is_error,
            )
        }
        OutputParser::Text => {
            // On timeout this is whatever partial stdout arrived
            // before the kill, trimmed and capped the same way.
            let result_text = cap_text_result(stdout_text.trim());
            (result_text, Vec::new(), None, None, None)
        }
    };

    let is_error = if timed_out {
        true
    } else if let Some(parsed_err) = parsed_is_error {
        parsed_err
    } else {
        exit_code != Some(0)
    };

    Ok(RunOutcome {
        result_text,
        progress,
        is_error,
        exit_code,
        timed_out,
        duration_ms,
        cost_usd,
        num_turns,
        stderr_tail,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{OutputParser, PromptDelivery};
    use std::path::PathBuf;

    fn agent_with(args: Vec<&str>, delivery: PromptDelivery, parser: OutputParser) -> ExternalAgent {
        ExternalAgent {
            id: "agent_test".to_string(),
            label: "Test".to_string(),
            command: "unused".to_string(),
            args: args.into_iter().map(str::to_string).collect(),
            prompt_delivery: delivery,
            parser,
            default_timeout_secs: 600,
            max_timeout_secs: 1800,
            enabled: true,
            note: None,
            created_at: "2026-01-01T00:00:00+00:00".to_string(),
            updated_at: "2026-01-01T00:00:00+00:00".to_string(),
        }
    }

    #[test]
    fn build_argv_substitutes_placeholders() {
        let agent = agent_with(
            vec!["-p", "{prompt}", "--cwd", "{cwd}"],
            PromptDelivery::Arg,
            OutputParser::Text,
        );
        let argv = build_argv(&agent, "do the thing", Path::new("/tmp/work"));
        assert_eq!(argv, vec!["-p", "do the thing", "--cwd", "/tmp/work"]);
    }

    #[test]
    fn build_argv_appends_task_when_no_prompt_placeholder() {
        let agent = agent_with(vec!["exec"], PromptDelivery::Arg, OutputParser::Text);
        let argv = build_argv(&agent, "hello task", Path::new("/tmp"));
        assert_eq!(argv, vec!["exec", "hello task"]);
    }

    #[test]
    fn build_argv_stdin_delivery_never_appends() {
        let agent = agent_with(vec!["run"], PromptDelivery::Stdin, OutputParser::Text);
        let argv = build_argv(&agent, "hello task", Path::new("/tmp"));
        assert_eq!(argv, vec!["run"]);
        // Placeholders are still substituted under stdin delivery.
        let agent = agent_with(vec!["--cwd", "{cwd}"], PromptDelivery::Stdin, OutputParser::Text);
        let argv = build_argv(&agent, "hello task", Path::new("/tmp/work"));
        assert_eq!(argv, vec!["--cwd", "/tmp/work"]);
    }

    const STREAM_FIXTURE: &str = concat!(
        "{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s1\"}\n",
        "this is not json at all\n",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"tool_use\",\"name\":\"Read\",\"input\":{}}]}}\n",
        "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Working on it\\nsecond line is not progress\"}]}}\n",
        "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"all done\",\"total_cost_usd\":0.25,\"num_turns\":3}\n",
    );

    #[test]
    fn parse_stream_json_extracts_result_progress_cost_and_turns() {
        let parsed = parse_stream_json(STREAM_FIXTURE);
        assert!(parsed.saw_result);
        assert!(!parsed.is_error);
        assert_eq!(parsed.result_text.as_deref(), Some("all done"));
        assert_eq!(parsed.cost_usd, Some(0.25));
        assert_eq!(parsed.num_turns, Some(3));
        assert_eq!(parsed.progress, vec!["tool: Read", "Working on it"]);
    }

    #[test]
    fn parse_stream_json_marks_error_results() {
        let input = "{\"type\":\"result\",\"is_error\":true,\"result\":\"it broke\",\"total_cost_usd\":0.01,\"num_turns\":1}\n";
        let parsed = parse_stream_json(input);
        assert!(parsed.saw_result);
        assert!(parsed.is_error);
        assert_eq!(parsed.result_text.as_deref(), Some("it broke"));
    }

    #[test]
    fn parse_stream_json_ignores_garbage_and_caps_progress() {
        let parsed = parse_stream_json("\nnot json\n{\"type\":\"unknown\"}\n{}");
        assert!(!parsed.saw_result);
        assert!(parsed.progress.is_empty());
        // 60 text blocks -> progress capped at 50.
        let mut input = String::new();
        for i in 0..60 {
            input.push_str(&format!(
                "{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"line {i}\"}}]}}}}\n"
            ));
        }
        let parsed = parse_stream_json(&input);
        assert_eq!(parsed.progress.len(), 50);
    }

    #[cfg(unix)]
    fn sh_agent(script: &str, parser: OutputParser) -> ExternalAgent {
        let mut agent = agent_with(vec!["-c", script], PromptDelivery::Arg, parser);
        agent.command = "sh".to_string();
        agent
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agent_text_parser_via_sh() {
        // `sh -c` receives the task appended by build_argv (no
        // {prompt} placeholder in the template), so $0 is the task.
        let agent = sh_agent("printf 'hello from agent'", OutputParser::Text);
        let outcome = run_agent(
            &agent,
            "ignored task",
            &PathBuf::from("/tmp"),
            Duration::from_secs(10),
        )
        .await
        .expect("run");
        assert_eq!(outcome.result_text, "hello from agent");
        assert!(!outcome.is_error);
        assert!(!outcome.timed_out);
        assert_eq!(outcome.exit_code, Some(0));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agent_stream_json_parser_via_sh() {
        let script = "printf '%s\\n' '{\"type\":\"result\",\"is_error\":false,\"result\":\"stream ok\",\"total_cost_usd\":0.5,\"num_turns\":2}'";
        let agent = sh_agent(script, OutputParser::StreamJson);
        let outcome = run_agent(
            &agent,
            "task",
            &PathBuf::from("/tmp"),
            Duration::from_secs(10),
        )
        .await
        .expect("run");
        assert_eq!(outcome.result_text, "stream ok");
        assert_eq!(outcome.cost_usd, Some(0.5));
        assert_eq!(outcome.num_turns, Some(2));
        assert!(!outcome.is_error);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agent_stdin_delivery_via_sh() {
        let mut agent = sh_agent("cat", OutputParser::Text);
        agent.prompt_delivery = PromptDelivery::Stdin;
        let outcome = run_agent(
            &agent,
            "echoed via stdin",
            &PathBuf::from("/tmp"),
            Duration::from_secs(10),
        )
        .await
        .expect("run");
        assert_eq!(outcome.result_text, "echoed via stdin");
        assert!(!outcome.is_error);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn run_agent_timeout_kills_and_reports() {
        let agent = sh_agent("sleep 5", OutputParser::Text);
        let outcome = run_agent(
            &agent,
            "task",
            &PathBuf::from("/tmp"),
            Duration::from_millis(300),
        )
        .await
        .expect("run");
        assert!(outcome.timed_out);
        assert!(outcome.is_error);
        assert!(outcome.duration_ms < 5000);
    }

    #[tokio::test]
    async fn run_agent_missing_command_is_spawn_error() {
        let mut agent = agent_with(vec!["{prompt}"], PromptDelivery::Arg, OutputParser::Text);
        agent.command = "boom-agents-no-such-command-9f3k".to_string();
        let err = run_agent(
            &agent,
            "task",
            &PathBuf::from("/tmp"),
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind, AgentErrorKind::Spawn);
        assert!(
            err.detail.contains("was not found on this machine"),
            "friendly detail expected: {}",
            err.detail
        );
    }
}
