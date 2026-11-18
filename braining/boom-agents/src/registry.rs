//! The external-agent book: records, validation, CRUD, presets.
//!
//! A record describes one CLI agent the owner has registered (how to
//! invoke it headless, how its prompt is delivered, how its output is
//! parsed, and its timeout bounds). Records never contain secrets.
//! Persistence goes through [`crate::store::BookStore`]; per-bot
//! enablement is NOT stored here — the Boom core glue owns that list
//! and passes it to [`authorize`], mirroring the SSH host book where
//! enablement also lives outside the record store's callers' view.

use serde::{Deserialize, Serialize};

use crate::errors::{AgentError, AgentErrorKind};
use crate::store::BookStore;

/// How the task text reaches the agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptDelivery {
    /// The task is substituted into the args template (`{prompt}`).
    Arg,
    /// The task is written to the process's stdin.
    Stdin,
}

impl PromptDelivery {
    pub fn as_str(&self) -> &'static str {
        match self {
            PromptDelivery::Arg => "arg",
            PromptDelivery::Stdin => "stdin",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "arg" => Some(PromptDelivery::Arg),
            "stdin" => Some(PromptDelivery::Stdin),
            _ => None,
        }
    }
}

/// How the agent's stdout is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputParser {
    /// Claude Code headless `stream-json` (one JSON object per line).
    StreamJson,
    /// Plain text: the whole trimmed stdout is the result.
    Text,
}

impl OutputParser {
    pub fn as_str(&self) -> &'static str {
        match self {
            OutputParser::StreamJson => "stream_json",
            OutputParser::Text => "text",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "stream_json" => Some(OutputParser::StreamJson),
            "text" => Some(OutputParser::Text),
            _ => None,
        }
    }
}

fn default_timeout() -> u64 {
    600
}
fn default_max_timeout() -> u64 {
    1800
}
fn default_true() -> bool {
    true
}

/// One agent-book entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalAgent {
    pub id: String,
    pub label: String,
    pub command: String,
    /// Argument template; `{prompt}` and `{cwd}` placeholders are
    /// substituted by the runner for each run.
    pub args: Vec<String>,
    pub prompt_delivery: PromptDelivery,
    pub parser: OutputParser,
    #[serde(default = "default_timeout")]
    pub default_timeout_secs: u64,
    #[serde(default = "default_max_timeout")]
    pub max_timeout_secs: u64,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

/// Fields accepted when creating or updating an agent. `None` means
/// "leave unchanged" on update / "use the default" on create; the
/// double-`Option` on `note` lets an update clear the note.
#[derive(Debug, Clone, Default)]
pub struct AgentDraft {
    pub label: Option<String>,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub prompt_delivery: Option<PromptDelivery>,
    pub parser: Option<OutputParser>,
    pub default_timeout_secs: Option<u64>,
    pub max_timeout_secs: Option<u64>,
    pub enabled: Option<bool>,
    pub note: Option<Option<String>>,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn new_agent_id() -> String {
    let uuid = uuid::Uuid::new_v4().simple().to_string();
    format!("agent_{}", &uuid[..12])
}

// ---------------------------------------------------------------------------
// Persistence (through BookStore)
// ---------------------------------------------------------------------------

/// Load the whole agent book. A store read failure reads as an empty
/// book so listing agents never fails the caller over a broken file;
/// write paths surface the real error instead.
pub fn load_agents(store: &dyn BookStore) -> Vec<ExternalAgent> {
    store.read_book().unwrap_or_default()
}

pub fn get_agent(store: &dyn BookStore, id: &str) -> Option<ExternalAgent> {
    load_agents(store).into_iter().find(|a| a.id == id)
}

/// Find an agent by id first, then by exact label (labels are unique
/// — the write paths enforce it — so this is unambiguous).
pub fn find_agent(store: &dyn BookStore, id_or_label: &str) -> Option<ExternalAgent> {
    let agents = load_agents(store);
    agents
        .iter()
        .find(|a| a.id == id_or_label)
        .or_else(|| agents.iter().find(|a| a.label == id_or_label))
        .cloned()
}

fn validate(
    agents: &[ExternalAgent],
    self_id: Option<&str>,
    label: &str,
    command: &str,
    default_timeout_secs: u64,
    max_timeout_secs: u64,
) -> Result<(), AgentError> {
    let invalid = |msg: String| AgentError::new(AgentErrorKind::Invalid, msg);
    if label.trim().is_empty() {
        return Err(invalid("label must not be empty".to_string()));
    }
    if agents
        .iter()
        .any(|a| Some(a.id.as_str()) != self_id && a.label == label)
    {
        return Err(invalid(format!(
            "an agent labeled '{label}' already exists — labels must be unique"
        )));
    }
    if command.trim().is_empty() {
        return Err(invalid("command must not be empty".to_string()));
    }
    if default_timeout_secs < 10 {
        return Err(invalid(
            "default_timeout_secs must be at least 10".to_string(),
        ));
    }
    if max_timeout_secs < default_timeout_secs {
        return Err(invalid(
            "max_timeout_secs must not be less than default_timeout_secs".to_string(),
        ));
    }
    if max_timeout_secs > 3600 {
        return Err(invalid("max_timeout_secs must not exceed 3600".to_string()));
    }
    Ok(())
}

pub fn create_agent(
    store: &dyn BookStore,
    draft: &AgentDraft,
) -> Result<ExternalAgent, AgentError> {
    let label = draft.label.clone().unwrap_or_default();
    let command = draft.command.clone().unwrap_or_default();
    let default_timeout_secs = draft.default_timeout_secs.unwrap_or_else(default_timeout);
    let max_timeout_secs = draft.max_timeout_secs.unwrap_or_else(default_max_timeout);
    let agents = load_agents(store);
    validate(
        &agents,
        None,
        &label,
        &command,
        default_timeout_secs,
        max_timeout_secs,
    )?;
    let now = now_iso();
    let agent = ExternalAgent {
        id: new_agent_id(),
        label,
        command,
        args: draft.args.clone().unwrap_or_default(),
        prompt_delivery: draft.prompt_delivery.unwrap_or(PromptDelivery::Arg),
        parser: draft.parser.unwrap_or(OutputParser::Text),
        default_timeout_secs,
        max_timeout_secs,
        enabled: draft.enabled.unwrap_or(true),
        note: draft.note.clone().unwrap_or(None),
        created_at: now.clone(),
        updated_at: now,
    };
    let mut agents = agents;
    agents.push(agent.clone());
    store.write_book(&agents)?;
    Ok(agent)
}

pub fn update_agent(
    store: &dyn BookStore,
    id: &str,
    draft: &AgentDraft,
) -> Result<ExternalAgent, AgentError> {
    let mut agents = load_agents(store);
    let idx = agents.iter().position(|a| a.id == id).ok_or_else(|| {
        AgentError::new(
            AgentErrorKind::NotFound,
            format!("no external agent with id '{id}'"),
        )
    })?;
    let mut agent = agents[idx].clone();
    if let Some(label) = &draft.label {
        agent.label = label.clone();
    }
    if let Some(command) = &draft.command {
        agent.command = command.clone();
    }
    if let Some(args) = &draft.args {
        agent.args = args.clone();
    }
    if let Some(prompt_delivery) = draft.prompt_delivery {
        agent.prompt_delivery = prompt_delivery;
    }
    if let Some(parser) = draft.parser {
        agent.parser = parser;
    }
    if let Some(v) = draft.default_timeout_secs {
        agent.default_timeout_secs = v;
    }
    if let Some(v) = draft.max_timeout_secs {
        agent.max_timeout_secs = v;
    }
    if let Some(enabled) = draft.enabled {
        agent.enabled = enabled;
    }
    if let Some(note) = &draft.note {
        agent.note = note.clone();
    }
    validate(
        &agents,
        Some(&agent.id),
        &agent.label,
        &agent.command,
        agent.default_timeout_secs,
        agent.max_timeout_secs,
    )?;
    agent.updated_at = now_iso();
    agents[idx] = agent.clone();
    store.write_book(&agents)?;
    Ok(agent)
}

pub fn delete_agent(store: &dyn BookStore, id: &str) -> Result<ExternalAgent, AgentError> {
    let mut agents = load_agents(store);
    let idx = agents.iter().position(|a| a.id == id).ok_or_else(|| {
        AgentError::new(
            AgentErrorKind::NotFound,
            format!("no external agent with id '{id}'"),
        )
    })?;
    let removed = agents.remove(idx);
    store.write_book(&agents)?;
    Ok(removed)
}

// ---------------------------------------------------------------------------
// Authorization (pure — no store access)
// ---------------------------------------------------------------------------

/// Check that `agent` may be used by a bot whose owner-granted enable
/// list is `enabled_ids`. `None` means the caller is not bot-scoped
/// (owner context) and only the book-level `enabled` flag applies.
/// This function is pure on purpose: the Boom core glue resolves the
/// bot's list from its own store and passes it in, so this crate never
/// needs to know how Boom stores per-bot enablement.
pub fn authorize(agent: &ExternalAgent, enabled_ids: Option<&[String]>) -> Result<(), AgentError> {
    if !agent.enabled {
        return Err(AgentError::new(
            AgentErrorKind::Disabled,
            format!("the agent '{}' is disabled in the agent book", agent.label),
        ));
    }
    if let Some(ids) = enabled_ids {
        if !ids.iter().any(|id| id == &agent.id) {
            return Err(AgentError::new(
                AgentErrorKind::NotEnabledForBot,
                format!(
                    "the agent '{}' is not enabled for this bot — the owner can enable it for the bot in Connections",
                    agent.label
                ),
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Presets
// ---------------------------------------------------------------------------

/// A built-in agent configuration the owner can add in one step.
/// Presets are data, not behaviour: adding a new CLI agent is a new
/// preset entry (or a hand-written book record), never a code path.
pub struct AgentPreset {
    pub key: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub fn presets() -> Vec<AgentPreset> {
    vec![
        AgentPreset {
            key: "claude-code",
            label: "Claude Code",
            description: "Claude Code CLI in headless print mode with stream-json output",
        },
        AgentPreset {
            key: "codex",
            label: "Codex",
            description: "Codex CLI in headless exec mode with plain-text output",
        },
        AgentPreset {
            key: "gemini",
            label: "Gemini CLI",
            description: "Gemini CLI in headless prompt mode with plain-text output",
        },
    ]
}

/// Build a full book record for a preset key, with a fresh id and
/// timestamps. Returns `None` for an unknown key.
pub fn preset_agent(key: &str) -> Option<ExternalAgent> {
    let now = now_iso();
    let base = ExternalAgent {
        id: new_agent_id(),
        label: String::new(),
        command: String::new(),
        args: Vec::new(),
        prompt_delivery: PromptDelivery::Arg,
        parser: OutputParser::Text,
        default_timeout_secs: default_timeout(),
        max_timeout_secs: default_max_timeout(),
        enabled: true,
        note: None,
        created_at: now.clone(),
        updated_at: now,
    };
    match key {
        "claude-code" => Some(ExternalAgent {
            label: "Claude Code".to_string(),
            command: "claude".to_string(),
            args: vec![
                "-p".to_string(),
                "{prompt}".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--verbose".to_string(),
            ],
            prompt_delivery: PromptDelivery::Arg,
            parser: OutputParser::StreamJson,
            ..base
        }),
        "codex" => Some(ExternalAgent {
            label: "Codex".to_string(),
            command: "codex".to_string(),
            args: vec!["exec".to_string(), "{prompt}".to_string()],
            prompt_delivery: PromptDelivery::Arg,
            parser: OutputParser::Text,
            ..base
        }),
        "gemini" => Some(ExternalAgent {
            label: "Gemini CLI".to_string(),
            command: "gemini".to_string(),
            args: vec!["-p".to_string(), "{prompt}".to_string()],
            prompt_delivery: PromptDelivery::Arg,
            parser: OutputParser::Text,
            ..base
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemStore {
        agents: Mutex<Vec<ExternalAgent>>,
    }

    impl BookStore for MemStore {
        fn read_book(&self) -> Result<Vec<ExternalAgent>, AgentError> {
            Ok(self.agents.lock().unwrap().clone())
        }
        fn write_book(&self, agents: &[ExternalAgent]) -> Result<(), AgentError> {
            *self.agents.lock().unwrap() = agents.to_vec();
            Ok(())
        }
    }

    fn draft(label: &str, command: &str) -> AgentDraft {
        AgentDraft {
            label: Some(label.to_string()),
            command: Some(command.to_string()),
            ..Default::default()
        }
    }

    #[test]
    fn crud_round_trip_and_find_by_id_then_label() {
        let store = MemStore::default();
        let agent = create_agent(&store, &draft("Claude Code", "claude")).expect("create");
        assert!(agent.id.starts_with("agent_"));
        assert_eq!(agent.default_timeout_secs, 600);
        assert_eq!(agent.max_timeout_secs, 1800);
        assert!(agent.enabled);
        assert_eq!(load_agents(&store).len(), 1);
        assert_eq!(get_agent(&store, &agent.id).unwrap().label, "Claude Code");
        assert_eq!(find_agent(&store, &agent.id).unwrap().label, "Claude Code");
        assert_eq!(find_agent(&store, "Claude Code").unwrap().id, agent.id);
        assert!(find_agent(&store, "nope").is_none());

        let mut patch = AgentDraft::default();
        patch.note = Some(Some("primary".to_string()));
        patch.enabled = Some(false);
        let updated = update_agent(&store, &agent.id, &patch).expect("update");
        assert_eq!(updated.note.as_deref(), Some("primary"));
        assert!(!updated.enabled);
        assert_eq!(updated.label, "Claude Code");

        let removed = delete_agent(&store, &agent.id).expect("delete");
        assert_eq!(removed.id, agent.id);
        assert!(load_agents(&store).is_empty());
        assert_eq!(
            delete_agent(&store, &agent.id).unwrap_err().kind,
            AgentErrorKind::NotFound
        );
        assert_eq!(
            update_agent(&store, &agent.id, &patch).unwrap_err().kind,
            AgentErrorKind::NotFound
        );
    }

    #[test]
    fn validate_rejects_duplicate_label_and_bad_timeouts() {
        let store = MemStore::default();
        create_agent(&store, &draft("Dup", "claude")).expect("create");
        let err = create_agent(&store, &draft("Dup", "codex")).unwrap_err();
        assert_eq!(err.kind, AgentErrorKind::Invalid);

        // Empty label / empty command.
        assert_eq!(
            create_agent(&store, &draft("  ", "claude")).unwrap_err().kind,
            AgentErrorKind::Invalid
        );
        assert_eq!(
            create_agent(&store, &draft("Other", "   ")).unwrap_err().kind,
            AgentErrorKind::Invalid
        );

        // default < 10.
        let mut bad = draft("T1", "claude");
        bad.default_timeout_secs = Some(5);
        assert_eq!(create_agent(&store, &bad).unwrap_err().kind, AgentErrorKind::Invalid);
        // max < default.
        let mut bad = draft("T2", "claude");
        bad.default_timeout_secs = Some(600);
        bad.max_timeout_secs = Some(60);
        assert_eq!(create_agent(&store, &bad).unwrap_err().kind, AgentErrorKind::Invalid);
        // max > 3600.
        let mut bad = draft("T3", "claude");
        bad.max_timeout_secs = Some(7200);
        assert_eq!(create_agent(&store, &bad).unwrap_err().kind, AgentErrorKind::Invalid);

        // Updating an agent to another agent's label is also rejected,
        // while keeping its own label is fine.
        let second = create_agent(&store, &draft("Second", "codex")).expect("create second");
        let mut clash = AgentDraft::default();
        clash.label = Some("Dup".to_string());
        assert_eq!(
            update_agent(&store, &second.id, &clash).unwrap_err().kind,
            AgentErrorKind::Invalid
        );
        let mut own = AgentDraft::default();
        own.label = Some("Second".to_string());
        assert!(update_agent(&store, &second.id, &own).is_ok());
    }

    #[test]
    fn authorize_covers_all_three_branches() {
        let mut agent = preset_agent("codex").expect("preset");
        // None (owner context): enabled agent passes.
        assert!(authorize(&agent, None).is_ok());
        // Some(list containing id): passes.
        assert!(authorize(&agent, Some(&[agent.id.clone()])).is_ok());
        // Some(list without id): NotEnabledForBot, detail names the label.
        let err = authorize(&agent, Some(&["agent_other".to_string()])).unwrap_err();
        assert_eq!(err.kind, AgentErrorKind::NotEnabledForBot);
        assert!(err.detail.contains("Codex"), "detail should name the label: {}", err.detail);
        // Disabled wins even for the owner context.
        agent.enabled = false;
        let err = authorize(&agent, None).unwrap_err();
        assert_eq!(err.kind, AgentErrorKind::Disabled);
    }

    #[test]
    fn presets_cover_three_keys_and_reject_unknown() {
        let keys: Vec<&str> = presets().iter().map(|p| p.key).collect();
        assert_eq!(keys, vec!["claude-code", "codex", "gemini"]);

        let claude = preset_agent("claude-code").expect("claude preset");
        assert_eq!(claude.label, "Claude Code");
        assert_eq!(claude.command, "claude");
        assert_eq!(
            claude.args,
            vec!["-p", "{prompt}", "--output-format", "stream-json", "--verbose"]
        );
        assert_eq!(claude.prompt_delivery, PromptDelivery::Arg);
        assert_eq!(claude.parser, OutputParser::StreamJson);

        let codex = preset_agent("codex").expect("codex preset");
        assert_eq!(codex.label, "Codex");
        assert_eq!(codex.command, "codex");
        assert_eq!(codex.args, vec!["exec", "{prompt}"]);
        assert_eq!(codex.parser, OutputParser::Text);

        let gemini = preset_agent("gemini").expect("gemini preset");
        assert_eq!(gemini.label, "Gemini CLI");
        assert_eq!(gemini.command, "gemini");
        assert_eq!(gemini.args, vec!["-p", "{prompt}"]);
        assert_eq!(gemini.parser, OutputParser::Text);

        assert!(preset_agent("does-not-exist").is_none());
        // Fresh ids per call.
        assert_ne!(preset_agent("codex").unwrap().id, codex.id);
    }

    #[test]
    fn enum_string_round_trips() {
        assert_eq!(PromptDelivery::Arg.as_str(), "arg");
        assert_eq!(PromptDelivery::Stdin.as_str(), "stdin");
        assert_eq!(PromptDelivery::parse("stdin"), Some(PromptDelivery::Stdin));
        assert_eq!(PromptDelivery::parse("nope"), None);
        assert_eq!(OutputParser::StreamJson.as_str(), "stream_json");
        assert_eq!(OutputParser::Text.as_str(), "text");
        assert_eq!(OutputParser::parse("stream_json"), Some(OutputParser::StreamJson));
        assert_eq!(OutputParser::parse("nope"), None);
        // serde spellings match as_str.
        assert_eq!(
            serde_json::to_string(&OutputParser::StreamJson).unwrap(),
            "\"stream_json\""
        );
        assert_eq!(
            serde_json::from_str::<PromptDelivery>("\"stdin\"").unwrap(),
            PromptDelivery::Stdin
        );
    }
}
