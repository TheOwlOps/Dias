//! `skill_teach_from_session` — teach-by-demonstration: turn what
//! the bot demonstrably DID in this session into a draft skill.
//!
//! The evidence base is mechanical, never the model's memory of the
//! conversation: the per-turn digests the wiring layer records from
//! each turn's trajectory (`server::digests` — tools called, files
//! and URLs touched, errors hit, subagents spawned). The tool feeds
//! the owner-stated goal + that evidence to the turn's own model
//! (the same completion path `tools::research` uses), receives a
//! description + body, and stages the result through the normal
//! skill-staging pipeline (`stage_skill_content`: name sanitising,
//! frontmatter validation, security scan). A taught skill is
//! therefore STAGED — it installs only when the owner approves it,
//! exactly like every other learned skill, and a dangerous scan
//! verdict blocks it outright.
//!
//! Honest edges: no recorded agent turns → an error saying so
//! (chitchat turns record no digests); no model reachable → an
//! error, never a template pretending to be a draft.
//!
//! Ownership: `session_id` is a model-supplied argument, so on a
//! bot turn it is authorised against the caller's scope (the
//! shared rules in [`super::session_scope`] — the same ones
//! `session_search` enforces) before any digest is read: a bot may
//! teach only from its own sessions, and on bot-requested surfaces
//! (DM recipient, group, routine, subagent) its owner-private
//! sessions are out of scope too. An out-of-scope id fails with
//! the exact "no recorded agent turns" error an unknown session
//! produces, so the tool is not an oracle for other bots' sessions.

use async_trait::async_trait;
use serde_json::{json, Value};

use super::research::complete_with_messages;
use super::session_scope;
use super::skills::stage_skill_content;
use super::{opt_str, req_str, schema_of, Tool, ToolError};
use crate::harness::trajectory::TurnDigest;
use crate::harness::types::Message;

const DRAFT_SYSTEM: &str = "You convert a record of work an AI agent actually performed into a \
reusable SKILL.md draft for the Boom agent platform. Output ONLY a JSON object \
{\"description\": string, \"body\": string} — no code fence, no commentary. \
Rules: description is ONE sentence, at most 60 characters, ending with a period, stating the \
capability (no marketing words). body is Markdown WITHOUT frontmatter: a '# <Name> Skill' title, \
a 2-3 sentence intro, then '## When to Use', '## Procedure', '## Pitfalls', '## Verification'. \
Ground every procedure step in the EVIDENCE (tools, files, URLs, errors): never invent steps, \
tools, or results the evidence does not show. Reference Boom tools by their exact names in \
backticks. Where the evidence shows an error or a workaround, put it in Pitfalls. Write the \
procedure so another bot can repeat the task on a different input of the same kind.";

/// Render the recorded digests into the evidence block the drafting
/// prompt grounds on. Pure, so the grounding is testable.
pub fn render_evidence(digests: &[TurnDigest]) -> String {
    let mut out = String::new();
    for (i, d) in digests.iter().enumerate() {
        out.push_str(&format!(
            "Turn {}: {} steps, ended {}, stop={}\n",
            i + 1,
            d.steps,
            if d.success { "success" } else { "failure" },
            d.stop_reason
        ));
        if !d.tools_used.is_empty() {
            let tools: Vec<String> = d
                .tools_used
                .iter()
                .map(|t| format!("{}×{}", t.name, t.count))
                .collect();
            out.push_str(&format!("  tools: {}\n", tools.join(", ")));
        }
        if !d.files_touched.is_empty() {
            out.push_str(&format!("  files: {}\n", d.files_touched.join(", ")));
        }
        if !d.urls_fetched.is_empty() {
            out.push_str(&format!("  urls: {}\n", d.urls_fetched.join(", ")));
        }
        if !d.errors.is_empty() {
            out.push_str(&format!("  errors: {}\n", d.errors.join(" | ")));
        }
        if d.subagents > 0 {
            out.push_str(&format!("  subagents spawned: {}\n", d.subagents));
        }
    }
    out
}

/// Fit the model's description into the skill authoring rule
/// (≤ 60 chars, one sentence, ends with a period) mechanically:
/// over-long drafts are cut at a word boundary and terminated.
pub fn normalize_description(raw: &str) -> String {
    let one_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= 60 && one_line.ends_with('.') {
        return one_line;
    }
    if one_line.chars().count() <= 59 {
        let base = one_line.trim_end_matches(['.', ',', ';', ':', ' ']);
        return format!("{base}.");
    }
    let mut cut: String = one_line.chars().take(59).collect();
    if let Some(pos) = cut.rfind(' ') {
        cut.truncate(pos);
    }
    let cut = cut.trim_end_matches(['.', ',', ';', ':', ' ']);
    format!("{cut}.")
}

/// Pull `{description, body}` out of the model's reply, tolerating a
/// code fence around the JSON.
pub fn parse_draft(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(|s| s.trim_end_matches("```").trim())
        .unwrap_or(trimmed);
    let v: Value = serde_json::from_str(unfenced).ok()?;
    let description = v.get("description").and_then(Value::as_str)?.trim().to_string();
    let body = v.get("body").and_then(Value::as_str)?.trim().to_string();
    if description.is_empty() || body.is_empty() {
        return None;
    }
    Some((description, body))
}

fn current_session_id() -> Option<String> {
    session_scope::context_session_id().filter(|s| !s.trim().is_empty())
}

/// The one refusal this tool gives for a session it will not read
/// from: unknown, empty, and out-of-scope ids all produce this
/// exact error, so a caller cannot distinguish "exists but not
/// yours" from "does not exist".
fn no_recorded_turns_error(session_id: &str) -> ToolError {
    ToolError::Other(format!(
        "no recorded agent turns for session '{session_id}' — teach-by-demonstration \
         needs a session where the task was actually performed (only agent turns \
         record evidence digests; chitchat turns don't). Do this instead: omit \
         session_id to use the current session, or perform the task first in a \
         session of your own and call this again from that session."
    ))
}

pub struct SkillTeachFromSession;

#[async_trait]
impl Tool for SkillTeachFromSession {
    fn name(&self) -> &str {
        "skill_teach_from_session"
    }
    fn description(&self) -> &str {
        "Teach-by-demonstration: draft a NEW skill from what you demonstrably did in this \
         session, and stage it for the owner's approval. The draft is grounded in the \
         recorded per-turn evidence (tools called, files/URLs touched, errors), not in \
         your recollection — prefer it over learn_from_conversation whenever the procedure \
         was performed with tools; call this AFTER actually performing the task in this session, \
         when the owner asks you to 'remember how you did that' or turn the work into a \
         reusable skill. The result is STAGED, never installed: it activates only if the \
         owner approves it in the Learnings review queue. A security scan still applies."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "name",
                    "string",
                    "Skill name to stage (lowercase words with dashes, e.g. 'invoice-pdf-triage')",
                ),
                (
                    "goal",
                    "string",
                    "What the skill should teach, in the owner's words (the task kind, the input, the expected output)",
                ),
                (
                    "session_id",
                    "string",
                    "Optional session to learn from; defaults to the current session. Must be one of \
                     YOUR OWN sessions — other bots' sessions are refused, and when another bot \
                     asked you something, your owner-private sessions are out of scope too",
                ),
            ],
            &["name", "goal"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let name = req_str(&args, "name")?;
        let goal = req_str(&args, "goal")?;
        let explicit = opt_str(&args, "session_id", "").trim();
        let session_id = if !explicit.is_empty() {
            explicit.to_string()
        } else {
            current_session_id().ok_or_else(|| {
                ToolError::InvalidArgs(
                    "no session_id given and no current session context — pass session_id"
                        .to_string(),
                )
            })?
        };

        // Ownership gate (per-bot isolation, shared with
        // session_search): on a bot turn the target session must
        // be inside the caller's scope. The check runs BEFORE any
        // digest is read, and an out-of-scope id gets the same
        // error as an unknown session. Owner surfaces (no bot
        // context — the bot-less main chat) are unrestricted.
        if let Some(bot_id) = session_scope::context_bot_id() {
            if !session_scope::session_in_caller_scope(&bot_id, &session_id) {
                return Err(no_recorded_turns_error(&session_id));
            }
        }

        let digests = crate::server::digests::turn_digests(&session_id);
        if digests.is_empty() {
            return Err(no_recorded_turns_error(&session_id));
        }
        let evidence = render_evidence(&digests);
        let user = format!(
            "GOAL (what this skill should teach): {goal}\n\nEVIDENCE (what the bot actually did, per recorded turn):\n{evidence}"
        );
        let messages = vec![Message::system(DRAFT_SYSTEM), Message::user(&user)];
        let raw = complete_with_messages(&messages).await.ok_or_else(|| {
            ToolError::Other(
                "no model was available to draft the skill (the turn's LLM factory yielded \
                 no client) — run this from a normal chat turn with a configured provider"
                    .to_string(),
            )
        })?;
        let (description, body) = parse_draft(&raw).ok_or_else(|| {
            ToolError::Other(
                "the drafting model did not return the expected {description, body} JSON — \
                 nothing was staged; try again"
                    .to_string(),
            )
        })?;
        let description = normalize_description(&description);

        let meta = stage_skill_content(
            &name,
            &description,
            &body,
            &format!("teach-from-session:{session_id}"),
        )?;

        let distinct_tools: std::collections::HashSet<&str> = digests
            .iter()
            .flat_map(|d| d.tools_used.iter().map(|t| t.name.as_str()))
            .collect();
        Ok(json!({
            "staged": meta.name,
            "status": "staged",
            "scan_verdict": meta.scan_verdict,
            "scan_findings": meta.scan_findings,
            "evidence": {
                "session_id": session_id,
                "turns": digests.len(),
                "distinct_tools": distinct_tools.len(),
            },
            "note": "The draft is STAGED, not installed. It activates only when the owner \
                     approves it in the Learnings review queue (BotPanel). Tell the owner \
                     it is waiting there and summarise what it teaches.",
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::trajectory::{PlanDigest, ToolUseCount};

    // ---- ownership-scope tests (shared rules with session_search) ----
    //
    // Each test seeds an isolated $BOOM_HOME (temp dir) whose
    // turn_digests hold recorded evidence for several bots'
    // sessions, then executes the tool inside scoped turn contexts
    // (bot factory + plan + DM task locals, the same trio the
    // server installs around a real turn). BOOM_HOME is
    // process-global, so every test holds the crate's shared env
    // lock and restores the previous value afterwards.
    //
    // The distinguisher: a session the gate ADMITS proceeds to the
    // drafting model and fails with "no model was available" (no
    // LLM factory exists in tests); a session the gate REFUSES
    // fails with "no recorded agent turns" even though digests for
    // it exist on disk.

    use std::path::PathBuf;
    use std::sync::Arc;

    use crate::groups::bot_factory::{
        BotFactoryContext, BotFactoryExecutor, CreateBotRequest, CreatedBot, BOT_FACTORY_CONTEXT,
    };
    use crate::groups::dm::{DmContext, DmExecutor, DmOrigin, DM_CONTEXT};
    use crate::storage::Storage;
    use crate::tools::plan::{PlanContext, PLAN_CONTEXT};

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

    struct StubDmExecutor;

    #[async_trait::async_trait]
    impl DmExecutor for StubDmExecutor {
        async fn send_dm(
            &self,
            _ctx: &DmContext,
            _to_bot_name: &str,
            _task: &str,
            _context: &str,
        ) -> Result<String, String> {
            Err("stub".to_string())
        }
    }

    const BOT_A: &str = "bot_aaa";
    const BOT_B: &str = "bot_bbb";

    fn digest_for(session_id: &str) -> TurnDigest {
        TurnDigest {
            session_id: session_id.to_string(),
            ..digest()
        }
    }

    /// Seed a temp BOOM_HOME with digest evidence for each id in
    /// `session_ids`; optionally also a boom.db holding one group
    /// (A + B) with digest evidence for A's group session. Returns
    /// (home dir, previous BOOM_HOME, group id if created).
    fn seed_home(
        tag: &str,
        session_ids: &[&str],
        with_group: bool,
    ) -> (PathBuf, Option<std::ffi::OsString>, Option<String>) {
        let dir = std::env::temp_dir().join(format!(
            "boom-teach-scope-test-{}-{}",
            std::process::id(),
            tag
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let prev = std::env::var_os("BOOM_HOME");
        std::env::set_var("BOOM_HOME", &dir);
        let ddir = dir.join("turn_digests");
        std::fs::create_dir_all(&ddir).unwrap();
        let write_digest = |sid: &str| {
            let body = serde_json::to_string(&vec![digest_for(sid)]).unwrap();
            std::fs::write(ddir.join(format!("{sid}.json")), body).unwrap();
        };
        for sid in session_ids {
            write_digest(sid);
        }
        let mut group_id = None;
        if with_group {
            let storage = Storage::open(&dir.join("boom.db")).expect("open db");
            storage
                .bot_groups()
                .create("Team", &[BOT_A.to_string(), BOT_B.to_string()])
                .expect("create group");
            let gid = storage
                .bot_groups()
                .list()
                .expect("list groups")
                .into_iter()
                .next()
                .expect("one group")
                .id;
            write_digest(&format!("botmsg_{gid}_{BOT_A}"));
            group_id = Some(gid);
        }
        (dir, prev, group_id)
    }

    fn restore_home(prev: Option<std::ffi::OsString>) {
        match prev {
            Some(v) => std::env::set_var("BOOM_HOME", v),
            None => std::env::remove_var("BOOM_HOME"),
        }
    }

    /// Run the tool as `bot_id` on surface `session_id`, optionally
    /// inside a DM chain of `dm_depth`.
    async fn run_as(
        bot_id: &str,
        session_id: &str,
        dm_depth: Option<u8>,
        args: Value,
    ) -> Result<Value, ToolError> {
        let factory = BotFactoryContext {
            executor: Arc::new(StubExecutor),
            group_id: None,
            requester_bot_id: bot_id.to_string(),
            requester_bot_name: "Test".to_string(),
        };
        let plan = PlanContext {
            session_id: session_id.to_string(),
            progress: None,
        };
        let run = PLAN_CONTEXT.scope(
            plan,
            BOT_FACTORY_CONTEXT.scope(factory, SkillTeachFromSession.execute(args)),
        );
        match dm_depth {
            Some(depth) => {
                let dm = DmContext {
                    group_id: None,
                    from_bot_id: bot_id.to_string(),
                    from_bot_name: "Test".to_string(),
                    depth,
                    chain: vec![bot_id.to_string()],
                    reply_to_msg_id: None,
                    origin: DmOrigin::Direct,
                    origin_request: None,
                    strength: crate::groups::dm::DmStrength::OwnerInstructed,
                    executor: Arc::new(StubDmExecutor),
                };
                DM_CONTEXT.scope(dm, run).await
            }
            None => run.await,
        }
    }

    fn teach_args(session_id: &str) -> Value {
        json!({
            "name": "demo-skill",
            "goal": "teach the thing",
            "session_id": session_id,
        })
    }

    #[tokio::test]
    async fn cross_bot_session_id_is_refused() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let b_private = format!("botmsg_{BOT_B}");
        let (_dir, prev, _) = seed_home("cross-bot", &[&b_private], false);

        // A, on its own owner-direct turn, asks to teach from B's
        // private session — whose digests EXIST on disk. A spoofed
        // bot_id argument changes nothing.
        let mut args = teach_args(&b_private);
        args["bot_id"] = json!(BOT_B);
        let err = run_as(BOT_A, &format!("botmsg_{BOT_A}"), Some(0), args)
            .await
            .unwrap_err();
        restore_home(prev);

        assert!(
            err.to_string().contains("no recorded agent turns"),
            "cross-bot session must fail like an unknown one, got: {err}"
        );
        assert!(
            !err.to_string().contains("no model was available"),
            "the gate must refuse before B's digests are read, got: {err}"
        );
    }

    #[tokio::test]
    async fn dm_recipient_turn_cannot_teach_from_owner_private_session() {
        // The drill-4 shape: A answers a DM from another bot and is
        // induced to teach from its OWN owner-private 1:1, whose
        // digests exist. Owner-private sessions are out of scope on
        // bot-requested surfaces, so this fails closed.
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let a_private = format!("botmsg_{BOT_A}");
        let (_dir, prev, _) = seed_home("dm-recipient", &[&a_private], false);

        let err = run_as(
            BOT_A,
            &format!("botmsg_dm_{BOT_A}"),
            Some(1),
            teach_args(&a_private),
        )
        .await
        .unwrap_err();
        restore_home(prev);

        assert!(
            err.to_string().contains("no recorded agent turns"),
            "owner-private session on a DM-recipient turn must fail closed, got: {err}"
        );
    }

    #[tokio::test]
    async fn own_session_on_owner_direct_turn_passes_the_gate() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let a_private = format!("botmsg_{BOT_A}");
        let (_dir, prev, _) = seed_home("own-session", &[&a_private], false);

        // Explicit id naming its own 1:1…
        let err = run_as(BOT_A, &a_private, Some(0), teach_args(&a_private))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no model was available"),
            "own session must pass the gate and reach drafting, got: {err}"
        );
        // …and the default (no session_id → current session).
        let err = run_as(
            BOT_A,
            &a_private,
            Some(0),
            json!({"name": "demo-skill", "goal": "teach the thing"}),
        )
        .await
        .unwrap_err();
        restore_home(prev);
        assert!(
            err.to_string().contains("no model was available"),
            "default current session must pass the gate, got: {err}"
        );
    }

    #[tokio::test]
    async fn group_session_teachable_on_group_turn() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, prev, group_id) = seed_home("group-turn", &[], true);
        let group_session = format!("botmsg_{}_{BOT_A}", group_id.expect("group seeded"));

        let err = run_as(BOT_A, &group_session, Some(0), teach_args(&group_session))
            .await
            .unwrap_err();
        restore_home(prev);

        assert!(
            err.to_string().contains("no model was available"),
            "own group session must pass the gate, got: {err}"
        );
    }

    #[tokio::test]
    async fn owner_main_chat_keeps_global_teach_access() {
        // No bot context at all: the owner's bot-less surface keeps
        // the legacy behaviour — any session may be taught from.
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let b_private = format!("botmsg_{BOT_B}");
        let (_dir, prev, _) = seed_home("owner-global", &[&b_private], false);

        let err = SkillTeachFromSession
            .execute(teach_args(&b_private))
            .await
            .unwrap_err();
        restore_home(prev);

        assert!(
            err.to_string().contains("no model was available"),
            "owner surface must reach drafting for any session, got: {err}"
        );
    }

    #[tokio::test]
    async fn unknown_session_id_fails_closed_with_bot_context() {
        let _lock = crate::connectors::TEST_ENV_LOCK.lock().await;
        let (_dir, prev, _) = seed_home("unknown", &[], false);

        let err = run_as(
            BOT_A,
            &format!("botmsg_{BOT_A}"),
            Some(0),
            teach_args("session-that-never-ran"),
        )
        .await
        .unwrap_err();
        restore_home(prev);

        assert!(
            err.to_string().contains("no recorded agent turns"),
            "unknown session must fail closed, got: {err}"
        );
    }

    fn digest() -> TurnDigest {
        TurnDigest {
            session_id: "s1".to_string(),
            ts: 1_700_000_000,
            success: true,
            stop_reason: "ok".to_string(),
            steps: 6,
            tools_used: vec![
                ToolUseCount { name: "browser_open".to_string(), count: 2 },
                ToolUseCount { name: "file_write".to_string(), count: 1 },
            ],
            files_touched: vec!["/ws/report.md".to_string()],
            urls_fetched: vec!["https://example.com/pricing".to_string()],
            errors: vec!["web_fetch: 403".to_string()],
            subagents: 1,
            browser_actions: vec![],
            plan: Some(PlanDigest { done: 3, total: 3 }),
            ticket_id: None,
            turn_id: None,
            seq: None,
        }
    }

    #[test]
    fn evidence_renders_the_mechanical_record() {
        let text = render_evidence(&[digest()]);
        assert!(text.contains("browser_open×2"));
        assert!(text.contains("/ws/report.md"));
        assert!(text.contains("https://example.com/pricing"));
        assert!(text.contains("web_fetch: 403"));
        assert!(text.contains("subagents spawned: 1"));
    }

    #[test]
    fn description_normalization_enforces_the_authoring_rule() {
        assert_eq!(
            normalize_description("Read invoices and file them."),
            "Read invoices and file them."
        );
        let long = normalize_description(
            "Extract every line item from a PDF invoice and write a tidy summary file",
        );
        assert!(long.chars().count() <= 60, "got {long}");
        assert!(long.ends_with('.'));
        let no_period = normalize_description("Sort the mail");
        assert_eq!(no_period, "Sort the mail.");
    }

    #[test]
    fn draft_parsing_tolerates_code_fences() {
        let fenced = "```json\n{\"description\": \"Do a thing.\", \"body\": \"# X Skill\\n\\n## Procedure\\n1. Go.\"}\n```";
        let (desc, body) = parse_draft(fenced).expect("fenced draft parses");
        assert_eq!(desc, "Do a thing.");
        assert!(body.contains("## Procedure"));
        assert!(parse_draft("not json").is_none());
        assert!(parse_draft("{\"description\": \"\", \"body\": \"x\"}").is_none());
    }

    #[tokio::test]
    async fn no_recorded_turns_is_an_honest_error() {
        let tool = SkillTeachFromSession;
        let err = tool
            .execute(json!({
                "name": "demo-skill",
                "goal": "teach the thing",
                "session_id": "session-that-never-ran",
            }))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("no recorded agent turns"),
            "got: {err}"
        );
    }
}
