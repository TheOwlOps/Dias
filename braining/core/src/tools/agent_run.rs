//! Bot tool `agent_run`: delegate one task to an external CLI agent
//! from the owner's agent book (crate `dias_agents`).
//!
//! Safety boundary — read before touching this file: the external
//! agent runs OUTSIDE Dias's policy layer. Once its CLI is spawned,
//! Dias's secret shield and approval gate do not see (and cannot
//! intercept) anything the agent does on the owner's machine. The
//! consent gate for that power is the owner's per-bot enable list
//! (`Bot::external_agent_ids`): a bot may only delegate to agents the
//! owner enabled for it, and the owner-driven no-bot context (main
//! chat) may use any book-enabled agent. This tool has no path to
//! Dias's payment machinery — the agent only returns its output text
//! here; nothing it does is a Dias payment action.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{opt_u64, req_str, schema_of, Tool, ToolError};
use crate::server::state::Storage as ApiStorage;
use crate::storage::server_storage::SqliteStorage;

/// The agent-book store: `$DIAS_HOME/external_agents.json`, resolved
/// through the core's canonical home helper ([`crate::server::state::dias_home_dir`],
/// the same helper the file tools and the SSH book neighbours use).
pub(crate) fn agent_book_store() -> dias_agents::JsonFileStore {
    dias_agents::JsonFileStore::new(
        crate::server::state::dias_home_dir().join("external_agents.json"),
    )
}

/// The calling bot's id for this turn (None = owner/no-bot context).
/// Mirrors `tools/ssh.rs::calling_bot_id` exactly: identity comes
/// from the turn context, never from a tool argument.
fn calling_bot_id() -> Option<String> {
    crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty() && s != "default")
}

fn agent_err(e: dias_agents::AgentError) -> ToolError {
    ToolError::InvalidArgs(e.detail)
}

pub struct AgentRun;

#[async_trait]
impl Tool for AgentRun {
    fn name(&self) -> &str {
        "agent_run"
    }
    fn description(&self) -> &str {
        "Delegate a task to an external CLI agent from the owner's agent book \
         (e.g. a coding agent installed on this machine) and return its result. \
         Only agents the owner enabled for this bot work. The agent runs in the \
         given working directory (default: this bot's machine workspace) with a \
         hard timeout."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "agent",
                    "string",
                    "External agent: the label or id from the owner's agent book (e.g. 'Claude Code')",
                ),
                (
                    "task",
                    "string",
                    "The task to delegate, stated completely — the agent has no access to this conversation",
                ),
                (
                    "cwd",
                    "string",
                    "Working directory for the run, inside this bot's machine workspace (default: the workspace root)",
                ),
                (
                    "timeout_secs",
                    "integer",
                    "Seconds before the run is abandoned (clamped to the agent's configured bounds)",
                ),
            ],
            &["agent", "task"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let agent_ref = req_str(&args, "agent")?;
        let task = req_str(&args, "task")?;
        let bot_id = calling_bot_id();

        // --- Gate (before any job is registered: a refused call must
        // not leave a phantom job in the Tasks view). ---
        let store = agent_book_store();
        let agent = dias_agents::find_agent(&store, &agent_ref).ok_or_else(|| {
            ToolError::InvalidArgs(format!(
                "no external agent '{agent_ref}' in the agent book — the owner can add it on the Connections screen"
            ))
        })?;

        // Resolve the calling bot's owner-granted enable list, the
        // same way `ssh::authorize_host` resolves `ssh_host_ids`.
        let enabled_ids: Option<Vec<String>> = match &bot_id {
            Some(id) => {
                let api = SqliteStorage::open_default().map_err(|e| {
                    ToolError::InvalidArgs(format!("cannot open the bot store: {e}"))
                })?;
                let bot = api.get_bot(id).ok_or_else(|| {
                    agent_err(dias_agents::AgentError::new(
                        dias_agents::AgentErrorKind::NotEnabledForBot,
                        format!("the calling bot '{id}' no longer exists"),
                    ))
                })?;
                Some(bot.external_agent_ids)
            }
            None => None,
        };
        dias_agents::authorize(&agent, enabled_ids.as_deref()).map_err(agent_err)?;

        // Working directory, jailed by the core's file-tool rules:
        // an explicit cwd must stay inside the bot's workspace (or a
        // folder the owner granted it); the default is that root.
        let cwd = match args.get("cwd").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => super::fs::resolve_safe(raw)?,
            _ => super::fs::active_root(),
        };
        if !cwd.is_dir() {
            return Err(ToolError::InvalidArgs(format!(
                "working directory '{}' is not a directory",
                cwd.display()
            )));
        }

        let timeout_secs =
            opt_u64(&args, "timeout_secs", agent.default_timeout_secs).clamp(10, agent.max_timeout_secs);

        // --- Run, tracked as a background job so the delegation is
        // visible in the Tasks view while it runs and after it ends. ---
        let job_id = crate::harness::subagent::register_job_with_parent(
            &format!(
                "External agent {} — {}",
                agent.label,
                crate::harness::subagent::task_digest_of(&task)
            ),
            None,
            bot_id.clone(),
        );

        let outcome = match dias_agents::run_agent(
            &agent,
            &task,
            &cwd,
            Duration::from_secs(timeout_secs),
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(e) => {
                // Spawn/configuration failure: finish the job so it
                // does not dangle as "running", then surface the
                // detail as a clean tool error — the bot must relay
                // it to the owner (e.g. the CLI is not installed).
                crate::harness::subagent::finish_job(
                    &job_id,
                    format!("External agent {} — failed to start: {}", agent.label, e.detail),
                    true,
                );
                return Err(agent_err(e));
            }
        };

        let status = if outcome.timed_out {
            "timeout"
        } else if outcome.is_error {
            "error"
        } else {
            "done"
        };
        crate::harness::subagent::finish_job(
            &job_id,
            format!(
                "External agent {} — {} ({} ms)",
                agent.label, status, outcome.duration_ms
            ),
            outcome.is_error,
        );

        let mut out = json!({
            "agent": agent.label,
            "job_id": job_id,
            "status": status,
            "result": outcome.result_text,
            "progress": outcome.progress,
            "exit_code": outcome.exit_code,
            "timed_out": outcome.timed_out,
            "duration_ms": outcome.duration_ms as u64,
        });
        if let Some(cost) = outcome.cost_usd {
            out["cost_usd"] = json!(cost);
        }
        if let Some(turns) = outcome.num_turns {
            out["num_turns"] = json!(turns);
        }
        if !outcome.stderr_tail.trim().is_empty() {
            out["stderr"] = json!(outcome.stderr_tail);
        }
        Ok(out)
    }
}
