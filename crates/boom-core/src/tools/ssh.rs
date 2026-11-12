//! Bot SSH tools: `ssh_exec`, `ssh_upload`, `ssh_download`.
//!
//! The tools run over the core's pooled in-process SSH connections
//! (`crate::ssh`). Authorization is decided per call in
//! `crate::ssh::authorize_host`: a real bot may only use hosts in its
//! `ssh_host_ids`; the owner-driven no-bot context may use any
//! book-enabled host.
//!
//! Shield ruling (DESIGN.md §3, mirroring the file-tool precedent):
//! command text passes the broker's secret-shield scan (the tools
//! classify as `BrokerClass::Shell`); transferred file CONTENTS are
//! not shield-scanned, exactly like `file_write`/`file_copy` — the
//! shield textifies values, so scanning binary transfers would
//! corrupt them and mask real exfiltration behind noise. Tool OUTPUT
//! (stdout/stderr/error text) flows back through the normal turn
//! pipeline, where the existing output shield redaction applies.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};

use super::{opt_u64, req_str, schema_of, Tool, ToolError};
use crate::ssh::{self, SshError};
use crate::storage::Storage;

/// Output cap per stream, mirroring `tools/shell.rs` (100 KiB).
const MAX_OUTPUT_BYTES: usize = 100 * 1024;

/// The calling bot's id for this turn (None = owner/no-bot context).
fn calling_bot_id() -> Option<String> {
    crate::groups::bot_factory::BOT_FACTORY_CONTEXT
        .try_with(|ctx| ctx.requester_bot_id.clone())
        .ok()
        .filter(|s| !s.trim().is_empty() && s != "default")
}

fn open_storage() -> Result<Storage, ToolError> {
    Storage::open_default()
        .map_err(|e| ToolError::InvalidArgs(format!("cannot open the core store: {e}")))
}

fn ssh_err(e: SshError) -> ToolError {
    // Structured, humanized error — stage + kind + plain detail,
    // never a raw russh debug string.
    ToolError::InvalidArgs(format!(
        "ssh {} failed [{}]: {}",
        e.stage.as_str(),
        e.kind.as_str(),
        e.detail
    ))
}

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

fn resolve_host(args: &Value) -> Result<crate::ssh::SshHost, ToolError> {
    let host_ref = req_str(args, "host")?;
    let storage = open_storage()?;
    ssh::authorize_host(&storage, &host_ref, calling_bot_id().as_deref()).map_err(ssh_err)
}

pub struct SshExec;

#[async_trait]
impl Tool for SshExec {
    fn name(&self) -> &str {
        "ssh_exec"
    }
    fn description(&self) -> &str {
        "Run a command on a saved SSH host (from the owner's host book) over a pooled \
         connection. Only hosts the owner enabled for this bot work. Returns stdout, \
         stderr and the exit code."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "host",
                    "string",
                    "SSH host: the label or id from the owner's host book (e.g. 'prod-web')",
                ),
                (
                    "command",
                    "string",
                    "Command line to run on the remote host (in the host's configured shell)",
                ),
                (
                    "timeout_secs",
                    "integer",
                    "Seconds before the command is abandoned (default 60, max 600)",
                ),
            ],
            &["host", "command"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let host = resolve_host(&args)?;
        let command = req_str(&args, "command")?;
        let timeout = opt_u64(&args, "timeout_secs", 60).clamp(1, 600);
        let storage = open_storage()?;
        let out = ssh::service()
            .exec(&storage, &host, &command, Duration::from_secs(timeout))
            .await
            .map_err(ssh_err)?;
        Ok(json!({
            "host": host.label,
            "exit_code": out.exit_code,
            "stdout": truncate_stream(&out.stdout),
            "stderr": truncate_stream(&out.stderr),
        }))
    }
}

pub struct SshUpload;

#[async_trait]
impl Tool for SshUpload {
    fn name(&self) -> &str {
        "ssh_upload"
    }
    fn description(&self) -> &str {
        "Upload a file from this bot's machine workspace to a saved SSH host via SFTP \
         (max 64 MiB). The remote path is taken as given — it is the owner's server."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "host",
                    "string",
                    "SSH host: the label or id from the owner's host book",
                ),
                (
                    "local_path",
                    "string",
                    "File to upload, inside this bot's machine workspace",
                ),
                (
                    "remote_path",
                    "string",
                    "Destination path on the remote host",
                ),
            ],
            &["host", "local_path", "remote_path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let host = resolve_host(&args)?;
        let local = super::fs::resolve_safe(&req_str(&args, "local_path")?)?;
        let remote_path = req_str(&args, "remote_path")?;
        let bytes = tokio::fs::read(&local).await.map_err(ToolError::Io)?;
        if bytes.len() as u64 > ssh::client::MAX_TRANSFER_BYTES {
            return Err(ToolError::InvalidArgs(format!(
                "file is {} bytes; the SSH transfer cap is {} bytes",
                bytes.len(),
                ssh::client::MAX_TRANSFER_BYTES
            )));
        }
        let storage = open_storage()?;
        ssh::service()
            .upload_bytes(&storage, &host, &remote_path, &bytes)
            .await
            .map_err(ssh_err)?;
        Ok(json!({
            "host": host.label,
            "uploaded_bytes": bytes.len(),
            "remote_path": remote_path,
        }))
    }
}

pub struct SshDownload;

#[async_trait]
impl Tool for SshDownload {
    fn name(&self) -> &str {
        "ssh_download"
    }
    fn description(&self) -> &str {
        "Download a file from a saved SSH host via SFTP into this bot's machine \
         workspace (max 64 MiB)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                (
                    "host",
                    "string",
                    "SSH host: the label or id from the owner's host book",
                ),
                (
                    "remote_path",
                    "string",
                    "File to download from the remote host",
                ),
                (
                    "local_path",
                    "string",
                    "Destination inside this bot's machine workspace",
                ),
            ],
            &["host", "remote_path", "local_path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let host = resolve_host(&args)?;
        let remote_path = req_str(&args, "remote_path")?;
        let local = super::fs::resolve_safe(&req_str(&args, "local_path")?)?;
        let storage = open_storage()?;
        let bytes = ssh::service()
            .download_bytes(&storage, &host, &remote_path)
            .await
            .map_err(ssh_err)?;
        if let Some(parent) = local.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(ToolError::Io)?;
        }
        tokio::fs::write(&local, &bytes).await.map_err(ToolError::Io)?;
        Ok(json!({
            "host": host.label,
            "downloaded_bytes": bytes.len(),
            "local_path": local.display().to_string(),
        }))
    }
}
