//! Persistence for the agent book.
//!
//! [`BookStore`] is the seam the Boom core glue implements or adapts:
//! the registry logic in this crate never touches the filesystem
//! directly, it only reads and writes the whole book through this
//! trait. [`JsonFileStore`] is the standalone file-backed store.

use std::path::{Path, PathBuf};

use crate::errors::{AgentError, AgentErrorKind};
use crate::registry::ExternalAgent;

/// Whole-book storage seam for the agent registry.
pub trait BookStore: Send + Sync {
    fn read_book(&self) -> Result<Vec<ExternalAgent>, AgentError>;
    fn write_book(&self, agents: &[ExternalAgent]) -> Result<(), AgentError>;
}

/// Agent book stored as a JSON array in a single file.
pub struct JsonFileStore {
    path: PathBuf,
}

impl JsonFileStore {
    pub fn new(path: PathBuf) -> Self {
        JsonFileStore { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl BookStore for JsonFileStore {
    /// Read the book. A missing file reads as an empty book, and a
    /// corrupt file also reads as an empty book — deliberately
    /// tolerant, matching Boom's SSH host book: a hand-edited or
    /// truncated book file must not brick the feature; the next
    /// successful write replaces it with a clean book.
    fn read_book(&self) -> Result<Vec<ExternalAgent>, AgentError> {
        let data = match std::fs::read(&self.path) {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => {
                return Err(AgentError::new(
                    AgentErrorKind::Io,
                    format!("cannot read agent book {}: {e}", self.path.display()),
                ))
            }
        };
        match serde_json::from_slice::<Vec<ExternalAgent>>(&data) {
            Ok(agents) => Ok(agents),
            Err(_) => Ok(Vec::new()),
        }
    }

    /// Write the book atomically: serialize to a temp file in the same
    /// directory, then rename over the target, so a crash mid-write
    /// never leaves a half-written book behind.
    fn write_book(&self, agents: &[ExternalAgent]) -> Result<(), AgentError> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    AgentError::new(
                        AgentErrorKind::Io,
                        format!("cannot create agent book directory {}: {e}", parent.display()),
                    )
                })?;
            }
        }
        let json = serde_json::to_string_pretty(agents).map_err(|e| {
            AgentError::new(AgentErrorKind::Io, format!("cannot serialize agent book: {e}"))
        })?;
        // Temp name in the same directory keeps the rename on one filesystem.
        let tmp_name = format!(
            ".agents-{}.tmp",
            uuid::Uuid::new_v4().simple()
        );
        let tmp_path = match self.path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.join(tmp_name),
            _ => PathBuf::from(tmp_name),
        };
        std::fs::write(&tmp_path, json.as_bytes()).map_err(|e| {
            AgentError::new(
                AgentErrorKind::Io,
                format!("cannot write agent book temp file {}: {e}", tmp_path.display()),
            )
        })?;
        std::fs::rename(&tmp_path, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            AgentError::new(
                AgentErrorKind::Io,
                format!("cannot replace agent book {}: {e}", self.path.display()),
            )
        })?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{OutputParser, PromptDelivery};

    fn sample_agent(id: &str, label: &str) -> ExternalAgent {
        ExternalAgent {
            id: id.to_string(),
            label: label.to_string(),
            command: "claude".to_string(),
            args: vec!["-p".to_string(), "{prompt}".to_string()],
            prompt_delivery: PromptDelivery::Arg,
            parser: OutputParser::StreamJson,
            default_timeout_secs: 600,
            max_timeout_secs: 1800,
            enabled: true,
            note: None,
            created_at: "2026-01-01T00:00:00+00:00".to_string(),
            updated_at: "2026-01-01T00:00:00+00:00".to_string(),
        }
    }

    #[test]
    fn round_trip_through_json_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("agents.json");
        let store = JsonFileStore::new(path.clone());
        assert_eq!(store.path(), path.as_path());
        // Missing file reads as an empty book.
        assert!(store.read_book().expect("read missing").is_empty());

        let agents = vec![sample_agent("agent_abc", "Claude Code")];
        store.write_book(&agents).expect("write");
        let back = store.read_book().expect("read back");
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].id, "agent_abc");
        assert_eq!(back[0].label, "Claude Code");
        assert_eq!(back[0].parser, OutputParser::StreamJson);
    }

    #[test]
    fn corrupt_file_reads_as_empty_book() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agents.json");
        std::fs::write(&path, b"{not json at all").expect("seed corrupt file");
        let store = JsonFileStore::new(path);
        assert!(store.read_book().expect("read corrupt").is_empty());
    }
}
