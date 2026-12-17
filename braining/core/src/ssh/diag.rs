//! Staged connection diagnostics — the "connect easily" centerpiece.
//!
//! A test runs the real connection pipeline stage by stage and
//! reports each stage separately, so the owner learns *which* thing
//! is wrong (DNS? port closed? key changed? password rejected?)
//! instead of getting one opaque failure:
//!
//!   dns → tcp → handshake → auth → exec
//!
//! The probe runs on a FRESH connection (never the pool). On success
//! it persists the learned facts (TOFU host key, server version,
//! detected shell) onto the host record. On a host-key mismatch it
//! stops at the handshake stage and reports both fingerprints, which
//! is what the Connections UI's "trust new key" action consumes.

use std::time::Duration;

use serde::Serialize;
use tokio::io::AsyncReadExt;

use crate::storage::Storage;

use super::client::{prepare_command, service};
use super::errors::{SshError, SshErrorKind};
use super::hosts::{record_probe_facts, resolve_chain, SshHost};

/// One stage's outcome.
#[derive(Debug, Clone, Serialize)]
pub struct StageResult {
    pub stage: &'static str,
    pub ok: bool,
    /// Plain-language detail (what was seen / why it failed).
    pub detail: String,
    /// Machine kind on failure (`dns_failed`, `connection_refused`, …).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presented_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_fingerprint: Option<String>,
}

/// The full diagnostics report for one host.
#[derive(Debug, Clone, Serialize)]
pub struct DiagReport {
    pub host_id: String,
    pub label: String,
    pub address: String,
    /// Label of the first hop actually dialed (== address when direct).
    pub dialed: String,
    pub ok: bool,
    pub stages: Vec<StageResult>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_key_state: Option<String>, // "recorded" | "matched" | "mismatch"
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_shell: Option<String>,
}

fn stage_ok(stage: &'static str, detail: String) -> StageResult {
    StageResult {
        stage,
        ok: true,
        detail,
        kind: None,
        presented_fingerprint: None,
        expected_fingerprint: None,
    }
}

fn stage_fail(stage: &'static str, err: &SshError) -> StageResult {
    StageResult {
        stage,
        ok: false,
        detail: err.detail.clone(),
        kind: Some(err.kind.as_str().to_string()),
        presented_fingerprint: err.presented_fingerprint.clone(),
        expected_fingerprint: err.expected_fingerprint.clone(),
    }
}

/// Read just the SSH banner line from a raw TCP stream (the server's
/// first line, e.g. `SSH-2.0-OpenSSH_9.6`) — used by the handshake
/// stage for the server version, which russh does not surface after
/// connect. Consumes nothing else; the stream is dropped after.
async fn read_banner(host: &SshHost) -> Option<String> {
    let addr = format!("{}:{}", host.hostname, host.port);
    let mut addrs = tokio::net::lookup_host(&addr).await.ok()?;
    let target = addrs.next()?;
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect(target),
    )
    .await
    .ok()?
    .ok()?;
    let mut buf: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    // Banner is one CRLF-terminated line, well under 1 KiB in practice.
    for _ in 0..1024 {
        match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut byte)).await {
            Ok(Ok(1)) => {
                buf.push(byte[0]);
                if byte[0] == b'\n' {
                    break;
                }
            }
            _ => break,
        }
    }
    let line = String::from_utf8_lossy(&buf).trim().to_string();
    if line.starts_with("SSH-") {
        Some(line)
    } else {
        None
    }
}

/// Detect the remote shell family with tolerant sub-probes. Only runs
/// after a successful echo round-trip. Returns `sh` / `powershell` /
/// `cmd`.
async fn detect_shell(
    handle: &russh::client::Handle<super::client::KeyCheckHandler>,
) -> String {
    // A Unix kernel answers `uname -s`; Windows shells error out.
    if let Ok(out) = exec_probe(handle, "uname -s").await {
        let text = String::from_utf8_lossy(&out).to_lowercase();
        if text.contains("linux") || text.contains("darwin") || text.contains("bsd") {
            return "sh".to_string();
        }
    }
    // PowerShell answers $PSVersionTable; cmd does not know it.
    if let Ok(out) = exec_probe(handle, "powershell -NoProfile -Command \"$PSVersionTable.PSVersion.ToString()\"").await {
        let text = String::from_utf8_lossy(&out);
        if text
            .trim()
            .chars()
            .next()
            .map(|c| c.is_ascii_digit())
            .unwrap_or(false)
        {
            return "powershell".to_string();
        }
    }
    // `ver` is a cmd builtin; a POSIX shell errors on it.
    if exec_probe(handle, "ver").await.is_ok() {
        return "cmd".to_string();
    }
    "sh".to_string()
}

/// Run a tiny command directly on an open handle (no shell wrapping —
/// detection must see the server's own default interpreter). Only a
/// zero exit code counts as success.
async fn exec_probe(
    handle: &russh::client::Handle<super::client::KeyCheckHandler>,
    command: &str,
) -> Result<Vec<u8>, SshError> {
    let out = super::client::exec_on_handle(handle, command, Duration::from_secs(15)).await?;
    if out.exit_code == Some(0) {
        Ok(out.stdout)
    } else {
        Err(SshError::new(
            super::errors::SshStage::Exec,
            SshErrorKind::ProtocolError,
            format!("probe exited with {:?}", out.exit_code),
        ))
    }
}

/// Run the full staged diagnostic for `host`. `storage` receives the
/// learned facts on success.
pub async fn diagnose(storage: &Storage, host: &SshHost) -> DiagReport {
    let chain = match resolve_chain(storage, host) {
        Ok(c) => c,
        Err(e) => {
            return DiagReport {
                host_id: host.id.clone(),
                label: host.label.clone(),
                address: host.address(),
                dialed: host.address(),
                ok: false,
                stages: vec![stage_fail("lookup", &e)],
                host_key_fingerprint: None,
                host_key_state: None,
                server_version: None,
                detected_shell: None,
            };
        }
    };
    let first_hop = &chain[0];
    let mut report = DiagReport {
        host_id: host.id.clone(),
        label: host.label.clone(),
        address: host.address(),
        dialed: first_hop.address(),
        ok: false,
        stages: Vec::new(),
        host_key_fingerprint: None,
        host_key_state: None,
        server_version: None,
        detected_shell: None,
    };

    // -- dns + tcp (first hop) -------------------------------------
    // Run the banner probe: it resolves DNS and connects TCP, so its
    // result separates dns/tcp/handshake-banner facts cheaply. The
    // authoritative stage verdicts come from connect_chain below;
    // this probe only fills the server version when things go well.
    let banner = read_banner(first_hop).await;
    if banner.is_some() {
        report.stages.push(stage_ok(
            "dns",
            format!("'{}' resolves", first_hop.hostname),
        ));
        report.stages.push(stage_ok(
            "tcp",
            if chain.len() > 1 {
                format!(
                    "connected to {}:{} (first hop of a {}-hop chain)",
                    first_hop.hostname,
                    first_hop.port,
                    chain.len()
                )
            } else {
                format!("connected to {}:{}", first_hop.hostname, first_hop.port)
            },
        ));
        report.server_version = banner.clone();
    }

    // -- handshake + auth (fresh connection through the chain) -----
    let (handle, observation) = match service().probe_connect(&chain).await {
        Ok(pair) => pair,
        Err(e) => {
            // Attribute the failure to the right stage; when the
            // banner probe also failed, dns/tcp may need reporting.
            if report.stages.is_empty() {
                let stage = match e.stage {
                    super::errors::SshStage::Dns => "dns",
                    super::errors::SshStage::Tcp => "tcp",
                    _ => "handshake",
                };
                report.stages.push(stage_fail(stage, &e));
            } else {
                let is_auth = matches!(
                    e.kind,
                    SshErrorKind::AuthRejected
                        | SshErrorKind::MissingSecret
                        | SshErrorKind::AgentUnavailable
                );
                if is_auth {
                    // The handshake itself completed (the key check
                    // ran) — only the sign-in failed.
                    report.stages.push(stage_ok(
                        "handshake",
                        report
                            .server_version
                            .clone()
                            .unwrap_or_else(|| "SSH handshake complete".to_string()),
                    ));
                    report.stages.push(stage_fail("auth", &e));
                } else {
                    if e.kind == SshErrorKind::HostKeyMismatch {
                        report.host_key_state = Some("mismatch".to_string());
                        report.host_key_fingerprint = e.presented_fingerprint.clone();
                    }
                    report.stages.push(stage_fail("handshake", &e));
                }
            }
            return report;
        }
    };
    // Handshake succeeded (auth is inside probe_connect; reaching
    // here means both passed).
    let obs = observation.lock().await.clone();
    report.host_key_fingerprint = obs.fingerprint.clone();
    report.host_key_state = Some(
        if host.host_key_fingerprint.is_some() {
            "matched"
        } else {
            "recorded"
        }
        .to_string(),
    );
    if report.stages.len() < 2 {
        report.stages.push(stage_ok(
            "dns",
            format!("'{}' resolves", first_hop.hostname),
        ));
        report.stages.push(stage_ok("tcp", "connected".to_string()));
    }
    report.stages.push(stage_ok(
        "handshake",
        match (&report.server_version, &obs.key_type) {
            (Some(v), Some(t)) => format!("{v} · host key {t}"),
            (Some(v), None) => v.clone(),
            _ => "SSH handshake complete".to_string(),
        },
    ));
    report.stages.push(stage_ok(
        "auth",
        format!(
            "signed in as '{}' ({})",
            host.username,
            host.auth.as_str()
        ),
    ));

    // -- exec round-trip + shell detection --------------------------
    let echo_cmd = prepare_command(host, "echo dias-ssh-ok");
    match super::client::exec_on_handle(&handle, &echo_cmd, Duration::from_secs(20)).await {
        Ok(out) => {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            if text.contains("dias-ssh-ok") && out.exit_code == Some(0) {
                report.stages.push(stage_ok(
                    "exec",
                    "command round-trip succeeded (`echo`)".to_string(),
                ));
            } else {
                report.stages.push(StageResult {
                    stage: "exec",
                    ok: false,
                    detail: format!(
                        "the echo probe returned unexpected output (exit {:?}): {}",
                        out.exit_code,
                        text.trim()
                    ),
                    kind: Some("protocol_error".to_string()),
                    presented_fingerprint: None,
                    expected_fingerprint: None,
                });
                return report;
            }
        }
        Err(e) => {
            report.stages.push(stage_fail("exec", &e));
            return report;
        }
    }

    // Shell detection only when the host asks for auto.
    let detected = if host.shell == super::hosts::SshShell::Auto {
        Some(detect_shell(&handle).await)
    } else {
        None
    };
    report.detected_shell = detected.clone();
    report.ok = true;

    // Persist learned facts (TOFU key, type, version, shell).
    let _ = record_probe_facts(
        storage,
        &host.id,
        obs.fingerprint,
        obs.key_type,
        report.server_version.clone(),
        detected,
    );
    // A fresh successful probe also refreshes the pool entry: drop
    // any stale pooled connection so the next exec uses these facts.
    service().invalidate(&host.id).await;
    report
}
