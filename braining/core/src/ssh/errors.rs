//! Typed SSH failures.
//!
//! Every failure a user or a bot ever sees from the SSH feature is one
//! of these — a pipeline *stage*, a *kind*, and a human detail string.
//! Raw `russh` error strings never escape the `ssh` module: they are
//! mapped here at the boundary so the desktop can localize by `kind`
//! and bots get a stable, plain-language contract.

use serde::Serialize;

/// The connection pipeline stage a failure belongs to. Diagnostics
/// reports per-stage results using these same names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SshStage {
    /// Host lookup / host-book level problems (unknown host, disabled,
    /// not enabled for the calling bot, invalid record).
    Lookup,
    /// DNS resolution of the (first-hop) hostname.
    Dns,
    /// TCP connect to the (first-hop) host:port.
    Tcp,
    /// SSH protocol handshake (banner, key exchange, host key).
    Handshake,
    /// Authentication (key / password / agent).
    Auth,
    /// Opening a session channel or running the command.
    Exec,
    /// SFTP subsystem or a file transfer.
    Transfer,
    /// Local-side problems (fs jail, local file IO).
    Local,
}

impl SshStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            SshStage::Lookup => "lookup",
            SshStage::Dns => "dns",
            SshStage::Tcp => "tcp",
            SshStage::Handshake => "handshake",
            SshStage::Auth => "auth",
            SshStage::Exec => "exec",
            SshStage::Transfer => "transfer",
            SshStage::Local => "local",
        }
    }
}

/// Machine-readable failure kind. The desktop maps these to localized
/// copy; bots see them verbatim in the tool error envelope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SshErrorKind {
    HostNotFound,
    HostDisabled,
    HostNotEnabledForBot,
    InvalidHost,
    InvalidKey,
    MissingSecret,
    DnsFailed,
    Unreachable,
    ConnectionRefused,
    Timeout,
    HostKeyMismatch,
    HostKeyRejected,
    AuthRejected,
    AgentUnavailable,
    ProtocolError,
    ChannelClosed,
    RemoteIo,
    LocalIo,
    TooLarge,
    Cancelled,
}

impl SshErrorKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SshErrorKind::HostNotFound => "host_not_found",
            SshErrorKind::HostDisabled => "host_disabled",
            SshErrorKind::HostNotEnabledForBot => "host_not_enabled_for_bot",
            SshErrorKind::InvalidHost => "invalid_host",
            SshErrorKind::InvalidKey => "invalid_key",
            SshErrorKind::MissingSecret => "missing_secret",
            SshErrorKind::DnsFailed => "dns_failed",
            SshErrorKind::Unreachable => "unreachable",
            SshErrorKind::ConnectionRefused => "connection_refused",
            SshErrorKind::Timeout => "timeout",
            SshErrorKind::HostKeyMismatch => "host_key_mismatch",
            SshErrorKind::HostKeyRejected => "host_key_rejected",
            SshErrorKind::AuthRejected => "auth_rejected",
            SshErrorKind::AgentUnavailable => "agent_unavailable",
            SshErrorKind::ProtocolError => "protocol_error",
            SshErrorKind::ChannelClosed => "channel_closed",
            SshErrorKind::RemoteIo => "remote_io",
            SshErrorKind::LocalIo => "local_io",
            SshErrorKind::TooLarge => "too_large",
            SshErrorKind::Cancelled => "cancelled",
        }
    }
}

/// One SSH failure: stage + kind + an English detail sentence (the
/// desktop prefers `kind` for localization; the detail is the fallback
/// and what bots read).
#[derive(Debug, Clone, Serialize)]
pub struct SshError {
    pub stage: SshStage,
    pub kind: SshErrorKind,
    pub detail: String,
    /// For `host_key_mismatch`: the fingerprint the server presented.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presented_fingerprint: Option<String>,
    /// For `host_key_mismatch`: the fingerprint on record (TOFU).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_fingerprint: Option<String>,
}

impl SshError {
    pub fn new(stage: SshStage, kind: SshErrorKind, detail: impl Into<String>) -> Self {
        SshError {
            stage,
            kind,
            detail: detail.into(),
            presented_fingerprint: None,
            expected_fingerprint: None,
        }
    }

    pub fn host_key_mismatch(expected: &str, presented: &str) -> Self {
        SshError {
            stage: SshStage::Handshake,
            kind: SshErrorKind::HostKeyMismatch,
            detail: format!(
                "the server's host key does not match the key on record \
                 (expected {expected}, server presented {presented}). \
                 If the server was reinstalled or its key rotated, trust \
                 the new key from the Connections screen; otherwise do \
                 NOT connect — the server may be impersonated."
            ),
            presented_fingerprint: Some(presented.to_string()),
            expected_fingerprint: Some(expected.to_string()),
        }
    }

    /// Map a russh error onto the pipeline, keeping the raw text only
    /// as detail context for protocol-level failures.
    pub fn from_russh(stage: SshStage, err: &russh::Error) -> Self {
        use russh::Error as E;
        let (kind, detail) = match err {
            E::Disconnect => (
                SshErrorKind::ChannelClosed,
                "the server closed the connection".to_string(),
            ),
            E::IO(io) => return Self::from_io(stage, io),
            E::ConnectionTimeout => (
                SshErrorKind::Timeout,
                "the connection timed out".to_string(),
            ),
            E::CouldNotReadKey => (
                SshErrorKind::InvalidKey,
                "the stored private key is corrupt or in an unsupported format".to_string(),
            ),
            other => (
                SshErrorKind::ProtocolError,
                format!("ssh protocol error: {other}"),
            ),
        };
        SshError::new(stage, kind, detail)
    }

    pub fn from_io(stage: SshStage, err: &std::io::Error) -> Self {
        use std::io::ErrorKind as K;
        let (kind, detail) = match err.kind() {
            K::ConnectionRefused => (
                SshErrorKind::ConnectionRefused,
                "connection refused — nothing is listening on that port (is the SSH server running?)"
                    .to_string(),
            ),
            K::TimedOut => (
                SshErrorKind::Timeout,
                "the connection timed out (host unreachable or firewalled)".to_string(),
            ),
            K::PermissionDenied => (
                SshErrorKind::LocalIo,
                format!("permission denied: {err}"),
            ),
            K::NotFound => (
                SshErrorKind::LocalIo,
                format!("not found: {err}"),
            ),
            _ => (
                if stage == SshStage::Local || stage == SshStage::Transfer {
                    SshErrorKind::LocalIo
                } else {
                    SshErrorKind::Unreachable
                },
                format!("network/io error: {err}"),
            ),
        };
        SshError::new(stage, kind, detail)
    }
}

impl std::fmt::Display for SshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}:{}] {}", self.stage.as_str(), self.kind.as_str(), self.detail)
    }
}

impl std::error::Error for SshError {}

impl From<russh::Error> for SshError {
    fn from(err: russh::Error) -> Self {
        Self::from_russh(SshStage::Exec, &err)
    }
}

impl From<std::io::Error> for SshError {
    fn from(err: std::io::Error) -> Self {
        Self::from_io(SshStage::Local, &err)
    }
}
