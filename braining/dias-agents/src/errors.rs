//! Typed failures for the external-agent book and runner.
//!
//! Every failure the Dias core glue surfaces to a bot or the owner is
//! one of these kinds plus a plain-language detail, so the glue can
//! localize by `kind_str()` and never has to parse raw OS errors.

use serde::Serialize;

/// Machine-readable failure kind for agent-book and runner failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentErrorKind {
    /// No agent with the requested id exists in the book.
    NotFound,
    /// The agent record exists but is disabled in the book.
    Disabled,
    /// The agent is not on the calling bot's owner-granted enable list.
    NotEnabledForBot,
    /// The record or draft is invalid (empty label/command, bad timeouts, duplicate label).
    Invalid,
    /// Local filesystem failure while reading or writing the book.
    Io,
    /// The agent CLI could not be spawned (most often: not installed).
    Spawn,
}

impl AgentErrorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentErrorKind::NotFound => "not_found",
            AgentErrorKind::Disabled => "disabled",
            AgentErrorKind::NotEnabledForBot => "not_enabled_for_bot",
            AgentErrorKind::Invalid => "invalid",
            AgentErrorKind::Io => "io",
            AgentErrorKind::Spawn => "spawn",
        }
    }
}

/// One agent failure: a kind plus an English detail sentence.
#[derive(Debug, Clone, Serialize)]
pub struct AgentError {
    pub kind: AgentErrorKind,
    pub detail: String,
}

impl AgentError {
    pub fn new(kind: AgentErrorKind, detail: impl Into<String>) -> Self {
        AgentError {
            kind,
            detail: detail.into(),
        }
    }

    pub fn kind_str(&self) -> &'static str {
        self.kind.as_str()
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.kind_str(), self.detail)
    }
}

impl std::error::Error for AgentError {}

impl From<std::io::Error> for AgentError {
    fn from(err: std::io::Error) -> Self {
        AgentError::new(AgentErrorKind::Io, format!("io error: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_strings_are_stable() {
        assert_eq!(AgentErrorKind::NotFound.as_str(), "not_found");
        assert_eq!(AgentErrorKind::Disabled.as_str(), "disabled");
        assert_eq!(AgentErrorKind::NotEnabledForBot.as_str(), "not_enabled_for_bot");
        assert_eq!(AgentErrorKind::Invalid.as_str(), "invalid");
        assert_eq!(AgentErrorKind::Io.as_str(), "io");
        assert_eq!(AgentErrorKind::Spawn.as_str(), "spawn");
        let err = AgentError::new(AgentErrorKind::Invalid, "bad record");
        assert_eq!(err.kind_str(), "invalid");
        assert_eq!(err.to_string(), "[invalid] bad record");
    }
}
