//! `GET /api/tasks` — one read-only view over every kind of
//! background work in flight (or recently finished), so delegation
//! is visible and manageable instead of running invisibly:
//!
//! * **subagent jobs** and **MCP tasks** — both live in the subagent
//!   job store (MCP tasks register there with an `MCP task …`
//!   digest, which is how they are told apart here);
//! * **routines** — every bot's cron jobs (scheduled + triggered),
//!   with their last/next run times;
//! * **shell jobs** — `shell_bg` background processes;
//! * **meetings** — meeting watches from `tools::meeting`.
//!
//! The view is deliberately read-only: cancelling, pausing, or
//! otherwise acting on a task stays with the surface that owns it
//! (BotPanel for routines, the chat tools for subagents, and so on).
//! Durable *tickets* (accepted channel/routine work) are NOT tasks
//! and keep their own surface.

use axum::Json;
use serde_json::{json, Value};

use crate::harness::subagent::{list_jobs, SubagentJob};
use crate::tools::cron::CronJob;
use crate::tools::meeting::MeetingSession;

/// Newest-first cap on the merged list.
const MAX_TASKS: usize = 200;

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

pub fn task_from_subagent(job: &SubagentJob) -> Value {
    let kind = if job.task_digest.starts_with("MCP task") {
        "mcp_task"
    } else if job.task_digest.starts_with("External agent") {
        "external_agent"
    } else {
        "subagent"
    };
    json!({
        "kind": kind,
        "id": job.id,
        "title": job.task_digest,
        "bot_id": job.parent_bot_id,
        "status": job.status.as_str(),
        "started_at": job.started_at,
        "updated_at": job.updated_at,
        "finished_at": job.finished_at,
    })
}

pub fn task_from_routine(job: &CronJob) -> Value {
    let status = if job.paused {
        "paused"
    } else if !job.enabled {
        "disabled"
    } else if job.trigger.is_some() {
        "triggered"
    } else {
        "scheduled"
    };
    let title = job
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| truncate(&job.prompt, 80));
    let mut out = json!({
        "kind": "routine",
        "id": job.id,
        "title": title,
        "bot_id": job.bot_id,
        "status": status,
        "started_at": job.created_at,
        "updated_at": job.last_run_at.unwrap_or(job.created_at),
        "last_run_at": job.last_run_at,
    });
    if job.next_run_at > 0 {
        out["next_run_at"] = json!(job.next_run_at);
    }
    out
}

pub fn task_from_meeting(session: &MeetingSession) -> Value {
    let title = if session.title.trim().is_empty() {
        session.url.clone()
    } else {
        session.title.clone()
    };
    json!({
        "kind": "meeting",
        "id": session.id,
        "title": title,
        "bot_id": session.bot_id,
        "status": session.status.as_str(),
        "started_at": session.started_at,
        "updated_at": session.ended_at.unwrap_or(session.started_at),
        "finished_at": session.ended_at,
        "followup": session.followup.as_str(),
        "followup_notified": session.followup_notified,
    })
}

pub fn task_from_shell(job: &Value) -> Value {
    let running = job["running"].as_bool().unwrap_or(false);
    json!({
        "kind": "shell",
        "id": job["job_id"],
        "title": truncate(job["cmd"].as_str().unwrap_or(""), 80),
        "bot_id": Value::Null,
        "status": if running { "running" } else { "done" },
        "started_at": job["started_unix"],
        "updated_at": job["started_unix"],
        "exit_code": job["exit_code"],
    })
}

/// Goal Runner continuation runs (P1): a run still journaled as
/// `running` whose session holds a parked PAYMENT approval reads
/// as `paused_payment` — the engine is waiting on the owner, and
/// the feed must say so instead of implying progress.
pub fn task_from_goal_run(run: &crate::server::goal_runner::RunnerRun) -> Value {
    let status = if run.status == "running"
        && crate::server::approvals::pending_for_session(&run.session_id)
            .iter()
            .any(|p| p.class == "payment")
    {
        "paused_payment".to_string()
    } else {
        run.status.clone()
    };
    let mut out = json!({
        "kind": "goal_run",
        "id": run.id,
        "title": format!("Goal: {}", truncate(&run.goal_title, 80)),
        "bot_id": run.bot_id,
        "status": status,
        "started_at": run.started_at,
        "updated_at": run.ended_at.unwrap_or(run.started_at),
        "finished_at": run.ended_at,
        "session_id": run.session_id,
    });
    if let Some(outcome) = &run.outcome {
        out["outcome"] = json!(outcome);
    }
    out
}

/// Work-until-done runs (P2): a run still journaled `running`
/// whose session holds a parked PAYMENT approval reads as
/// `paused_payment` — the run is holding for the owner, exactly
/// like a goal run. The end-of-run report rides along when the
/// run has finished.
pub fn task_from_long_run(run: &crate::server::long_runs::LongRun) -> Value {
    let status = if run.status == "running"
        && crate::server::approvals::pending_for_session(&run.session_id)
            .iter()
            .any(|p| p.class == "payment")
    {
        "paused_payment".to_string()
    } else {
        run.status.clone()
    };
    let can_resume = matches!(
        run.status.as_str(),
        "stopped" | "interrupted" | "budget_exhausted" | "failed"
    );
    let mut out = json!({
        "kind": "long_run",
        "id": run.id,
        "title": truncate(&run.task, 80),
        "bot_id": run.bot_id,
        "status": status,
        "started_at": run.started_at,
        "updated_at": run.ended_at.unwrap_or(run.started_at),
        "finished_at": run.ended_at,
        "session_id": run.session_id,
        "budget_mins": run.budget_mins,
        "elapsed_work_secs": run.elapsed_work_secs,
        "remaining_budget_secs": run.remaining_budget_secs(),
        "resume_count": run.resume_count,
        "auto_resume": run.auto_resume,
        "can_resume": can_resume,
    });
    if let Some(report) = &run.report {
        out["report"] = json!(report);
    }
    out
}

/// Merge every source into one newest-first list.
pub fn collect_tasks() -> Vec<Value> {
    let mut tasks: Vec<Value> = Vec::new();
    for job in list_jobs() {
        tasks.push(task_from_subagent(&job));
    }
    for run in crate::server::goal_runner::list_runs() {
        tasks.push(task_from_goal_run(&run));
    }
    for run in crate::server::long_runs::list_runs() {
        tasks.push(task_from_long_run(&run));
    }
    let routines = crate::tools::cron::list_jobs_at(
        &crate::server::state::boom_home_dir(),
        None,
    );
    for job in &routines {
        tasks.push(task_from_routine(job));
    }
    for job in crate::tools::shell::list_bg_jobs() {
        tasks.push(task_from_shell(&job));
    }
    for session in crate::tools::meeting::list_sessions() {
        tasks.push(task_from_meeting(&session));
    }
    tasks.sort_by(|a, b| {
        b["started_at"]
            .as_i64()
            .unwrap_or(0)
            .cmp(&a["started_at"].as_i64().unwrap_or(0))
    });
    tasks.truncate(MAX_TASKS);
    tasks
}

pub async fn list_tasks() -> Json<Value> {
    let tasks = collect_tasks();
    Json(json!({ "tasks": tasks, "count": tasks.len() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::subagent::{JobStatus, SubagentJob};
    use crate::tools::meeting::{MeetingPlatform, SessionStatus};

    fn sub_job(digest: &str) -> SubagentJob {
        SubagentJob {
            id: "job_1".to_string(),
            status: JobStatus::Running,
            task_digest: digest.to_string(),
            parent_session: None,
            parent_bot_id: Some("bot_a".to_string()),
            started_at: 100,
            updated_at: 120,
            finished_at: None,
            result: None,
            error: None,
            ticket_id: None,
            full_task: None,
            context: None,
            deliverable: None,
            resume_count: 0,
            was_boot_interrupted: false,
        }
    }

    #[test]
    fn mcp_tasks_are_told_apart_by_their_digest() {
        let mcp = task_from_subagent(&sub_job("MCP task 42 — search on server 'web'"));
        assert_eq!(mcp["kind"], "mcp_task");
        let sub = task_from_subagent(&sub_job("summarize the repo"));
        assert_eq!(sub["kind"], "subagent");
        assert_eq!(sub["status"], "running");
        assert_eq!(sub["bot_id"], "bot_a");
    }

    #[test]
    fn meeting_sessions_map_with_url_fallback_title() {
        let session = MeetingSession {
            id: "meet_x".to_string(),
            bot_id: "bot_a".to_string(),
            platform: MeetingPlatform::Zoom,
            url: "https://zoom.us/j/1".to_string(),
            title: String::new(),
            status: SessionStatus::Watching,
            started_at: 50,
            ended_at: None,
            consent_posted: true,
            captions_on: Some(true),
            lines: Vec::new(),
            questions: Vec::new(),
            participants: Vec::new(),
            participants_roster_seen: false,
            participants_probe_done: false,
            notes_path: "/tmp/x.md".to_string(),
            fail_reason: None,
            followup: crate::tools::meeting::FollowupState::NotNeeded,
            followup_attempts: 0,
            followup_notified: None,
            audio_state: crate::tools::meeting::AudioState::NotAttempted,
            audio_error: None,
            audio_chunks: 0,
            audio_dropped: 0,
            audio_started_at: None,
            audio_page_dropped: 0,
            last_text: String::new(),
        };
        let task = task_from_meeting(&session);
        assert_eq!(task["kind"], "meeting");
        assert_eq!(task["title"], "https://zoom.us/j/1");
        assert_eq!(task["status"], "watching");
    }
}
