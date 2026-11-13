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

use async_trait::async_trait;
use serde_json::{json, Value};

use super::plan::PLAN_CONTEXT;
use super::research::complete_with_messages;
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
    PLAN_CONTEXT
        .try_with(|ctx| ctx.session_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty())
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
                    "Optional session to learn from; defaults to the current session",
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

        let digests = crate::server::digests::turn_digests(&session_id);
        if digests.is_empty() {
            return Err(ToolError::Other(format!(
                "no recorded agent turns for session '{session_id}' — teach-by-demonstration \
                 needs a session where the task was actually performed (only agent turns \
                 record evidence digests; chitchat turns don't)"
            )));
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
            plan: Some(PlanDigest { done: 3, total: 3 }),
            ticket_id: None,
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
