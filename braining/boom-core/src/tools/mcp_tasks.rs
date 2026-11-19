//! MCP Tasks → Boom background jobs.
//!
//! When a modern MCP server turns a `tools/call` into a background
//! task (Tasks extension), the calling turn must not hang: the task
//! becomes a Boom background job in the SAME store `spawn_subagent`
//! uses (so `subagent_status` / `subagent_result` and the jobs UI
//! see it with no new surface), and a poller walks the task to its
//! terminal state, landing the result into the job record.
//!
//! The mapping job ↔ (server, task id) is itself durable
//! (`$BOOM_HOME/mcp_tasks.json`, tmp + rename like the job store):
//! MCP tasks live SERVER-side, so unlike a subagent job — which
//! dies with the process and is marked `interrupted` at boot — an
//! MCP task can be re-polled after a restart. Reconciliation runs
//! once, at the first MCP task activity of the process: records
//! still active are re-polled, and if the boot pass marked their
//! job `interrupted`, a FRESH job is registered and the record is
//! repointed at it (the interrupted entry stays as history).
//!
//! Namespacing: job digests and summaries always carry the server,
//! the MCP tool and the `mcp_<server>_<tool>` Boom name, and the
//! record keeps the calling bot/session for owner questions.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::json;

use boom_mcp::{McpManager, McpTaskHandle, McpTaskSnapshot};

use crate::harness::subagent::{finish_job, job_snapshot, register_job_with_parent, JobStatus};
use crate::server::approvals::{ask_question, TurnIdentity};

/// How long the poller waits for the owner when a task asks for
/// input mid-flight — the same window the approval broker uses.
const QUESTION_TIMEOUT: Duration = Duration::from_secs(900);
/// Poll floor/ceiling: the server's `pollIntervalMs` is honored,
/// but never busy-looped and never slept past 30s.
const MIN_POLL_MS: u64 = 500;
const MAX_POLL_MS: u64 = 30_000;
const DEFAULT_POLL_MS: u64 = 2_000;
/// Consecutive poll failures tolerated before the job is failed —
/// a dead server must not spin a poller forever.
const MAX_POLL_ERRORS: u32 = 5;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct McpTaskRecord {
    job_id: String,
    server: String,
    task_id: String,
    boom_name: String,
    tool: String,
    bot_id: String,
    session_id: String,
    poll_interval_ms: u64,
    /// "active" | "completed" | "failed" | "cancelled"
    status: String,
    created_at: u64,
}

struct TaskRegistry {
    records: Mutex<Vec<McpTaskRecord>>,
    path: PathBuf,
}

impl TaskRegistry {
    fn load_from(path: PathBuf) -> Self {
        let records = std::fs::read_to_string(&path)
            .ok()
            .and_then(|body| serde_json::from_str::<Vec<McpTaskRecord>>(&body).ok())
            .unwrap_or_default();
        Self {
            records: Mutex::new(records),
            path,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<McpTaskRecord>> {
        self.records.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Rewrite the file from `records`; the caller holds the lock.
    /// Failures are logged, never fatal (same discipline as the
    /// job store).
    fn persist_locked(&self, records: &[McpTaskRecord]) {
        let body = match serde_json::to_string_pretty(records) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[mcp-tasks] cannot encode task registry: {e}");
                return;
            }
        };
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = self.path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!("[mcp-tasks] cannot write {}: {e}", tmp.display());
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, &self.path) {
            eprintln!("[mcp-tasks] cannot replace {}: {e}", self.path.display());
        }
    }

    fn insert(&self, record: McpTaskRecord) {
        let mut records = self.lock();
        records.push(record);
        self.persist_locked(&records);
    }

    fn get(&self, job_id: &str) -> Option<McpTaskRecord> {
        self.lock().iter().find(|r| r.job_id == job_id).cloned()
    }

    fn active(&self) -> Vec<McpTaskRecord> {
        self.lock()
            .iter()
            .filter(|r| r.status == "active")
            .cloned()
            .collect()
    }

    fn set_poll_interval(&self, job_id: &str, poll_ms: u64) {
        let mut records = self.lock();
        if let Some(rec) = records.iter_mut().find(|r| r.job_id == job_id) {
            if rec.poll_interval_ms != poll_ms {
                rec.poll_interval_ms = poll_ms;
                self.persist_locked(&records);
            }
        }
    }

    /// Move a record out of `active`; returns the record when THIS
    /// caller won the transition (and therefore owns finishing the
    /// job), None when it was already terminal or unknown.
    fn transition(&self, job_id: &str, status: &str) -> Option<McpTaskRecord> {
        let mut records = self.lock();
        let rec = records.iter_mut().find(|r| r.job_id == job_id)?;
        if rec.status != "active" {
            return None;
        }
        rec.status = status.to_string();
        let out = rec.clone();
        self.persist_locked(&records);
        Some(out)
    }

    fn repoint(&self, old_job_id: &str, new_job_id: String) {
        let mut records = self.lock();
        if let Some(rec) = records.iter_mut().find(|r| r.job_id == old_job_id) {
            rec.job_id = new_job_id;
            self.persist_locked(&records);
        }
    }
}

fn registry() -> &'static TaskRegistry {
    static REGISTRY: OnceLock<TaskRegistry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        TaskRegistry::load_from(crate::server::state::boom_home_dir().join("mcp_tasks.json"))
    })
}

/// Job ids with a live poller in this process.
fn pollers() -> &'static Mutex<HashSet<String>> {
    static POLLERS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    POLLERS.get_or_init(|| Mutex::new(HashSet::new()))
}

fn clamp_poll(ms: Option<u64>) -> u64 {
    ms.unwrap_or(DEFAULT_POLL_MS).clamp(MIN_POLL_MS, MAX_POLL_MS)
}

fn task_digest(rec: &McpTaskRecord) -> String {
    format!(
        "MCP task {} — {} on server '{}'",
        rec.task_id, rec.boom_name, rec.server
    )
}

/// Register a freshly materialized MCP task as a Boom background
/// job and start its poller. Returns the job id the calling turn
/// reports to the model.
pub fn register_mcp_task(
    manager: Arc<McpManager>,
    server: &str,
    handle: &McpTaskHandle,
    boom_name: &str,
    tool: &str,
    identity: &TurnIdentity,
) -> String {
    ensure_reconciled(manager.clone());
    let digest = format!(
        "MCP task {} — {} on server '{}'",
        handle.task_id, boom_name, server
    );
    let job_id = register_job_with_parent(
        &digest,
        Some(identity.session_id.clone()),
        Some(identity.bot_id.clone()),
    );
    registry().insert(McpTaskRecord {
        job_id: job_id.clone(),
        server: server.to_string(),
        task_id: handle.task_id.clone(),
        boom_name: boom_name.to_string(),
        tool: tool.to_string(),
        bot_id: identity.bot_id.clone(),
        session_id: identity.session_id.clone(),
        poll_interval_ms: clamp_poll(handle.poll_interval_ms),
        status: "active".to_string(),
        created_at: now_secs(),
    });
    ensure_poller(manager, job_id.clone());
    job_id
}

/// Cooperatively cancel the MCP task behind a job: the record is
/// transitioned first (so the poller stands down), the server gets
/// `tasks/cancel`, and the job finishes as cancelled. False when
/// the job is not a known active MCP task.
pub async fn cancel_mcp_task(manager: &McpManager, job_id: &str) -> bool {
    let Some(rec) = registry().transition(job_id, "cancelled") else {
        return false;
    };
    let _ = manager.task_cancel(&rec.server, &rec.task_id).await;
    finish_job(
        &rec.job_id,
        json!({
            "status": "cancelled",
            "server": rec.server,
            "task_id": rec.task_id,
            "tool": rec.boom_name,
        })
        .to_string(),
        false,
    );
    true
}

fn ensure_poller(manager: Arc<McpManager>, job_id: String) {
    {
        let mut set = pollers().lock().unwrap_or_else(|p| p.into_inner());
        if !set.insert(job_id.clone()) {
            return;
        }
    }
    tokio::spawn(async move {
        poll_loop(manager, job_id.clone()).await;
        pollers()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&job_id);
    });
}

/// Once per process, at the first MCP task activity: revive records
/// left active by a previous process. Only servers present in THIS
/// manager's config are revived (another bot profile's servers are
/// not this process's business here); records whose job was marked
/// interrupted at boot get a fresh job to land their result in.
fn ensure_reconciled(manager: Arc<McpManager>) {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let manager = manager.clone();
        tokio::spawn(async move {
            let known: HashSet<String> = manager
                .statuses()
                .await
                .into_iter()
                .map(|s| s.name)
                .collect();
            for rec in registry().active() {
                if !known.contains(&rec.server) {
                    continue;
                }
                let job_alive = job_snapshot(&rec.job_id)
                    .map(|j| j.status == JobStatus::Running)
                    .unwrap_or(false);
                let job_id = if job_alive {
                    rec.job_id.clone()
                } else {
                    let fresh = register_job_with_parent(
                        &task_digest(&rec),
                        Some(rec.session_id.clone()),
                        Some(rec.bot_id.clone()),
                    );
                    registry().repoint(&rec.job_id, fresh.clone());
                    fresh
                };
                ensure_poller(manager.clone(), job_id);
            }
        });
    });
}

async fn poll_loop(manager: Arc<McpManager>, job_id: String) {
    let mut errors: u32 = 0;
    loop {
        let Some(rec) = registry().get(&job_id) else {
            return;
        };
        if rec.status != "active" {
            return;
        }
        tokio::time::sleep(Duration::from_millis(rec.poll_interval_ms)).await;
        let snap = match manager.task_snapshot(&rec.server, &rec.task_id).await {
            Ok(s) => {
                errors = 0;
                s
            }
            Err(e) => {
                errors += 1;
                if errors >= MAX_POLL_ERRORS {
                    finish_failed(
                        &job_id,
                        format!(
                            "polling MCP task {} on server '{}' failed {errors} times in a row; last error: {e}",
                            rec.task_id, rec.server
                        ),
                    );
                    return;
                }
                continue;
            }
        };
        if let Some(ms) = snap.poll_interval_ms {
            let clamped = clamp_poll(Some(ms));
            if clamped != rec.poll_interval_ms {
                registry().set_poll_interval(&job_id, clamped);
            }
        }
        match snap.status.as_str() {
            "working" => {}
            "input_required" => {
                if !answer_task_question(&manager, &rec, &snap).await {
                    return; // the job was finished inside (deny/timeout)
                }
            }
            "completed" => {
                finish_completed(&job_id, &rec, &snap);
                return;
            }
            "failed" => {
                let detail = snap
                    .error
                    .as_ref()
                    .map(|e| e.to_string())
                    .or_else(|| snap.status_message.clone())
                    .unwrap_or_else(|| "the server reported the task as failed".to_string());
                finish_failed(
                    &job_id,
                    format!(
                        "MCP task {} ({}) on server '{}' failed: {}",
                        rec.task_id, rec.boom_name, rec.server, detail
                    ),
                );
                return;
            }
            "cancelled" => {
                if registry().transition(&job_id, "cancelled").is_some() {
                    finish_job(
                        &job_id,
                        json!({
                            "status": "cancelled",
                            "server": rec.server,
                            "task_id": rec.task_id,
                            "tool": rec.boom_name,
                        })
                        .to_string(),
                        false,
                    );
                }
                return;
            }
            // Unknown status: keep polling (bounded by poll errors
            // only if the server starts erroring outright).
            _ => {}
        }
    }
}

/// A task asked for input mid-flight: park the question with the
/// owning bot's owner and feed the answers back via `tasks/update`.
/// Returns false when the job was finished instead (owner declined
/// or never answered — the task is cancelled server-side too).
async fn answer_task_question(
    manager: &Arc<McpManager>,
    rec: &McpTaskRecord,
    snap: &McpTaskSnapshot,
) -> bool {
    let (Some(input_requests), request_state) =
        (snap.input_requests.clone(), snap.request_state.clone())
    else {
        // input_required without the questions is unactionable;
        // keep polling — the next snapshot may carry them.
        return true;
    };
    let identity = TurnIdentity {
        bot_id: rec.bot_id.clone(),
        session_id: rec.session_id.clone(),
        turn_key: format!("mcp-task:{}", rec.job_id),
        autonomous: false,
    };
    match ask_question(&identity, &rec.boom_name, &input_requests, QUESTION_TIMEOUT).await {
        Ok(answers) => {
            match manager
                .task_update(&rec.server, &rec.task_id, answers, request_state)
                .await
            {
                Ok(_) => true,
                Err(e) => {
                    finish_failed(
                        &rec.job_id,
                        format!(
                            "sending the owner's answers to MCP task {} on server '{}' failed: {e}",
                            rec.task_id, rec.server
                        ),
                    );
                    false
                }
            }
        }
        Err(reason) => {
            let _ = manager.task_cancel(&rec.server, &rec.task_id).await;
            finish_failed(
                &rec.job_id,
                format!(
                    "MCP task {} ({}) on server '{}' needed owner input and was cancelled: {reason}",
                    rec.task_id, rec.boom_name, rec.server
                ),
            );
            false
        }
    }
}

fn finish_completed(job_id: &str, rec: &McpTaskRecord, snap: &McpTaskSnapshot) {
    if registry().transition(job_id, "completed").is_none() {
        return;
    }
    match snap.result.as_ref().map(boom_mcp::mcp_result_to_json) {
        Some(Ok(value)) => finish_job(
            job_id,
            json!({
                "status": "completed",
                "server": rec.server,
                "task_id": rec.task_id,
                "tool": rec.boom_name,
                "result": value,
            })
            .to_string(),
            false,
        ),
        // The task completed but its payload is an in-band tool
        // error (or missing): land it as the job's failure with the
        // server's own text.
        Some(Err(e)) => finish_job(job_id, e.to_string(), true),
        None => finish_job(
            job_id,
            json!({
                "status": "completed",
                "server": rec.server,
                "task_id": rec.task_id,
                "tool": rec.boom_name,
                "result": null,
            })
            .to_string(),
            false,
        ),
    }
}

fn finish_failed(job_id: &str, message: String) {
    if registry().transition(job_id, "failed").is_some() {
        finish_job(job_id, message, true);
    }
}
