//! The SSH connection manager: pooled, TOFU-verified, jump-capable
//! connections over `russh`, plus exec and SFTP transfer primitives.
//!
//! Robustness contract (the owner's "connect easily, as robustly as
//! possible"):
//! - connections are pooled per host and shared by concurrent calls
//!   (russh multiplexes channels over one connection);
//! - protocol keepalive (20 s, 3 missed replies = dead) is always on;
//! - a pooled connection found dead is dropped and re-established
//!   ONCE transparently before an operation reports failure;
//! - host keys are TOFU: first sight is recorded by the caller's
//!   probe-recording path, a changed key refuses with
//!   [`SshErrorKind::HostKeyMismatch`] — never silently accepted.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use russh::client::{self, Handle};
use russh::keys::agent::client::AgentClient;
use russh::{ChannelMsg, Disconnect};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use crate::connectors::secret_store;
use crate::storage::Storage;

use super::errors::{SshError, SshErrorKind, SshStage};
use super::hosts::{
    key_fingerprint, key_type_name, parse_private_key, resolve_chain, SshAuthKind, SshHost,
    SshShell,
};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(20);
/// Per-transfer size cap for SFTP up/download (64 MiB).
pub const MAX_TRANSFER_BYTES: u64 = 64 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Host-key checking (TOFU)
// ---------------------------------------------------------------------------

/// What the handler observed during the handshake.
#[derive(Debug, Clone, Default)]
pub struct KeyObservation {
    pub fingerprint: Option<String>,
    pub key_type: Option<String>,
    /// Set when the presented key differed from the recorded one.
    pub mismatch: Option<(String, String)>, // (expected, presented)
}

#[derive(Clone)]
pub struct KeyCheckHandler {
    expected: Option<String>,
    observation: Arc<Mutex<KeyObservation>>,
}

impl KeyCheckHandler {
    fn new(expected: Option<String>) -> (Self, Arc<Mutex<KeyObservation>>) {
        let observation = Arc::new(Mutex::new(KeyObservation::default()));
        (
            KeyCheckHandler {
                expected,
                observation: observation.clone(),
            },
            observation,
        )
    }
}

#[async_trait::async_trait]
impl client::Handler for KeyCheckHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKey,
    ) -> Result<bool, Self::Error> {
        let presented = key_fingerprint(server_public_key);
        let mut obs = self.observation.lock().await;
        obs.fingerprint = Some(presented.clone());
        obs.key_type = Some(key_type_name(server_public_key));
        match &self.expected {
            None => Ok(true), // TOFU first sight: accept; caller records it.
            Some(expected) if expected == &presented => Ok(true),
            Some(expected) => {
                obs.mismatch = Some((expected.clone(), presented));
                Ok(false)
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Connection manager
// ---------------------------------------------------------------------------

struct PoolEntry {
    // russh's Handle is not Clone (it owns the reply receiver), so the
    // pool shares one connection through an Arc; every operation on a
    // Handle takes &self, so this is safe.
    handle: Arc<Handle<KeyCheckHandler>>,
    /// Fingerprint of the records the connection was built from; a
    /// host-book edit changes it and the stale entry is dropped.
    stamp: String,
}

pub struct SshService {
    pool: Mutex<HashMap<String, PoolEntry>>,
}

/// The process-wide SSH service (pool shared by routes, tools and
/// diagnostics — the BrowserManager singleton pattern).
pub fn service() -> &'static SshService {
    static SERVICE: std::sync::OnceLock<SshService> = std::sync::OnceLock::new();
    SERVICE.get_or_init(|| SshService {
        pool: Mutex::new(HashMap::new()),
    })
}

fn chain_stamp(chain: &[SshHost]) -> String {
    chain
        .iter()
        .map(|h| format!("{}@{}", h.id, h.updated_at))
        .collect::<Vec<_>>()
        .join("|")
}

fn client_config() -> Arc<client::Config> {
    Arc::new(client::Config {
        keepalive_interval: Some(Duration::from_secs(20)),
        keepalive_max: 3,
        inactivity_timeout: None,
        ..Default::default()
    })
}

impl SshService {
    /// Drop any pooled connection for a host (host edited/deleted, or
    /// a new key was trusted).
    pub async fn invalidate(&self, host_id: &str) {
        if let Some(entry) = self.pool.lock().await.remove(host_id) {
            let _ = entry
                .handle
                .disconnect(Disconnect::ByApplication, "", "en")
                .await;
        }
    }

    /// Get a live handle for the host, connecting (through its jump
    /// chain) when needed. On success, `observation` carries the
    /// host-key facts seen during the handshake of the TARGET host so
    /// the caller can persist TOFU records.
    async fn handle_for(
        &self,
        storage: &Storage,
        host: &SshHost,
    ) -> Result<(Arc<Handle<KeyCheckHandler>>, Arc<Mutex<KeyObservation>>), SshError> {
        // Always work from the freshest record: callers may hold a
        // snapshot taken before TOFU recorded the host key (or before
        // the owner edited the host), and a stale snapshot would
        // silently re-run first-sight TOFU against a changed key.
        let fresh = super::hosts::get_host(storage, &host.id);
        let host: &SshHost = fresh.as_ref().unwrap_or(host);
        if !host.enabled {
            return Err(SshError::new(
                SshStage::Lookup,
                SshErrorKind::HostDisabled,
                format!("SSH host '{}' is disabled in the host book", host.label),
            ));
        }
        let chain = resolve_chain(storage, host)?;
        let stamp = chain_stamp(&chain);
        {
            let mut pool = self.pool.lock().await;
            if let Some(entry) = pool.get(&host.id) {
                if entry.stamp == stamp && !entry.handle.is_closed() {
                    // Clone of the handle shares the connection.
                    return Ok((entry.handle.clone(), Arc::new(Mutex::new(KeyObservation::default()))));
                }
                pool.remove(&host.id);
            }
        }
        let (handle, observation) = connect_chain(&chain).await?;
        // TOFU: on first sight of the target's host key, persist it.
        // Only a first sight records — re-recording the same facts
        // would bump `updated_at`, change the pool stamp and force a
        // reconnect on every call. After recording, recompute the
        // stamp from the fresh records so the entry stays valid.
        let mut stamp = stamp;
        if host.host_key_fingerprint.is_none() {
            let obs = observation.lock().await;
            if let Some(fp) = &obs.fingerprint {
                let _ = super::hosts::record_probe_facts(
                    storage,
                    &host.id,
                    Some(fp.clone()),
                    obs.key_type.clone(),
                    None,
                    None,
                );
                if let Ok(fresh) = resolve_chain(storage, host) {
                    stamp = chain_stamp(&fresh);
                }
            }
        }
        let handle = Arc::new(handle);
        self.pool.lock().await.insert(
            host.id.clone(),
            PoolEntry {
                handle: handle.clone(),
                stamp,
            },
        );
        Ok((handle, observation))
    }

    /// Run a command on the host (through its jump chain), returning
    /// captured stdout/stderr and the remote exit code. Retries once
    /// on a fresh connection when the pooled one turns out dead.
    pub async fn exec(
        &self,
        storage: &Storage,
        host: &SshHost,
        command: &str,
        timeout: Duration,
    ) -> Result<ExecOutcome, SshError> {
        // Fresh record (see handle_for): shell detection learned by a
        // diagnostics run must apply to the very next exec.
        let fresh = super::hosts::get_host(storage, &host.id);
        let host: &SshHost = fresh.as_ref().unwrap_or(host);
        let prepared = prepare_command(host, command);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (handle, _obs) = self.handle_for(storage, host).await?;
            match exec_on(&handle, &prepared, timeout).await {
                Ok(out) => return Ok(out),
                Err(e) if attempt == 1 && is_connection_death(&e) => {
                    self.invalidate(&host.id).await;
                    // Bounded backoff: give a restarting server a
                    // beat before the single reconnect attempt.
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Open an SFTP session on the host's pooled connection.
    async fn sftp_for(
        &self,
        storage: &Storage,
        host: &SshHost,
    ) -> Result<russh_sftp::client::SftpSession, SshError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let (handle, _obs) = self.handle_for(storage, host).await?;
            match open_sftp(&handle).await {
                Ok(sftp) => return Ok(sftp),
                Err(e) if attempt == 1 && is_connection_death(&e) => {
                    self.invalidate(&host.id).await;
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    continue;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Upload local bytes to a remote path (whole-file, capped).
    pub async fn upload_bytes(
        &self,
        storage: &Storage,
        host: &SshHost,
        remote_path: &str,
        data: &[u8],
    ) -> Result<(), SshError> {
        if data.len() as u64 > MAX_TRANSFER_BYTES {
            return Err(SshError::new(
                SshStage::Transfer,
                SshErrorKind::TooLarge,
                format!(
                    "file is {} bytes; the SSH transfer limit is {} bytes",
                    data.len(),
                    MAX_TRANSFER_BYTES
                ),
            ));
        }
        let sftp = self.sftp_for(storage, host).await?;
        // NB: russh-sftp's `SftpSession::write` opens with WRITE only
        // (no CREATE/TRUNCATE) — uploads to a new path fail and
        // overwrites keep trailing bytes. `write_remote_file` goes
        // through `create` (CREATE|TRUNCATE|WRITE) instead.
        write_remote_file(&sftp, remote_path, data).await?;
        Ok(())
    }

    /// Download a remote file (whole-file, capped by remote size).
    pub async fn download_bytes(
        &self,
        storage: &Storage,
        host: &SshHost,
        remote_path: &str,
    ) -> Result<Vec<u8>, SshError> {
        let sftp = self.sftp_for(storage, host).await?;
        let meta = sftp.metadata(remote_path).await.map_err(|e| {
            SshError::new(
                SshStage::Transfer,
                SshErrorKind::RemoteIo,
                format!("cannot stat '{remote_path}' on '{}': {e}", host.label),
            )
        })?;
        if let Some(size) = meta.size {
            if size > MAX_TRANSFER_BYTES {
                return Err(SshError::new(
                    SshStage::Transfer,
                    SshErrorKind::TooLarge,
                    format!(
                        "remote file is {size} bytes; the SSH transfer limit is {} bytes",
                        MAX_TRANSFER_BYTES
                    ),
                ));
            }
        }
        let data = sftp.read(remote_path).await.map_err(|e| {
            SshError::new(
                SshStage::Transfer,
                SshErrorKind::RemoteIo,
                format!("download of '{remote_path}' from '{}' failed: {e}", host.label),
            )
        })?;
        if data.len() as u64 > MAX_TRANSFER_BYTES {
            return Err(SshError::new(
                SshStage::Transfer,
                SshErrorKind::TooLarge,
                "remote file grew past the SSH transfer limit while downloading".to_string(),
            ));
        }
        Ok(data)
    }

    /// Establish a FRESH connection (bypassing the pool) for the
    /// target host and report handshake facts — diagnostics uses this
    /// so a test always reflects reality, never a cached connection.
    pub async fn probe_connect(
        &self,
        chain: &[SshHost],
    ) -> Result<(Handle<KeyCheckHandler>, Arc<Mutex<KeyObservation>>), SshError> {
        // Fresh (unpooled) handle: diagnostics must reflect reality.
        connect_chain(chain).await
    }
}

/// Errors that mean "the pooled connection is dead; reconnecting may
/// fix it" — as opposed to auth/host-key/config failures, which a
/// reconnect would only repeat.
fn is_connection_death(err: &SshError) -> bool {
    matches!(
        err.kind,
        SshErrorKind::ChannelClosed
            | SshErrorKind::Unreachable
            | SshErrorKind::ConnectionRefused
            | SshErrorKind::ProtocolError
    )
}

// ---------------------------------------------------------------------------
// Connecting (direct + jump chain)
// ---------------------------------------------------------------------------

/// Connect to the LAST host of `chain` (outermost-first order),
/// hopping through the earlier ones with direct-tcpip channels. The
/// returned observation is the TARGET host's key observation.
async fn connect_chain(
    chain: &[SshHost],
) -> Result<(Handle<KeyCheckHandler>, Arc<Mutex<KeyObservation>>), SshError> {
    let (first, rest) = chain
        .split_first()
        .ok_or_else(|| SshError::new(SshStage::Lookup, SshErrorKind::InvalidHost, "empty host chain"))?;

    // First hop: our own TCP stream, so DNS and TCP failures stay
    // distinguishable for diagnostics.
    let stream = tcp_connect(first).await?;
    let (handler, observation) = KeyCheckHandler::new(first.host_key_fingerprint.clone());
    let mut handle = match client::connect_stream(client_config(), stream, handler).await {
        Ok(h) => h,
        Err(e) => {
            if let Some((expected, presented)) =
                observation.lock().await.mismatch.clone()
            {
                return Err(SshError::host_key_mismatch(&expected, &presented));
            }
            return Err(SshError::from_russh(SshStage::Handshake, &e));
        }
    };
    authenticate(&mut handle, first).await?;
    let mut current_observation = observation;
    let mut current_label = first.label.clone();

    // Remaining hops: tunnel through the previous connection.
    for hop in rest {
        let channel = handle
            .channel_open_direct_tcpip(
                hop.hostname.clone(),
                u32::from(hop.port),
                "127.0.0.1",
                0,
            )
            .await
            .map_err(|e| {
                let mut err = SshError::from_russh(SshStage::Tcp, &e);
                err.detail = format!(
                    "cannot open a tunnel from '{current_label}' to {}:{}: {}",
                    hop.hostname, hop.port, err.detail
                );
                err
            })?;
        let (handler, observation) = KeyCheckHandler::new(hop.host_key_fingerprint.clone());
        let mut next = match client::connect_stream(client_config(), channel.into_stream(), handler)
            .await
        {
            Ok(h) => h,
            Err(e) => {
                if let Some((expected, presented)) =
                    observation.lock().await.mismatch.clone()
                {
                    return Err(SshError::host_key_mismatch(&expected, &presented));
                }
                return Err(SshError::from_russh(SshStage::Handshake, &e));
            }
        };
        authenticate(&mut next, hop).await?;
        handle = next;
        current_observation = observation;
        current_label = hop.label.clone();
    }
    Ok((handle, current_observation))
}

/// DNS + TCP connect with stage-accurate errors.
async fn tcp_connect(host: &SshHost) -> Result<tokio::net::TcpStream, SshError> {
    let addr = format!("{}:{}", host.hostname, host.port);
    let lookup = tokio::time::timeout(Duration::from_secs(10), tokio::net::lookup_host(&addr))
        .await;
    let mut addrs = match lookup {
        Ok(Ok(iter)) => iter.collect::<Vec<_>>(),
        Ok(Err(e)) => {
            return Err(SshError::new(
                SshStage::Dns,
                SshErrorKind::DnsFailed,
                format!("cannot resolve '{}': {e}", host.hostname),
            ));
        }
        Err(_) => {
            return Err(SshError::new(
                SshStage::Dns,
                SshErrorKind::Timeout,
                format!("resolving '{}' timed out", host.hostname),
            ));
        }
    };
    if addrs.is_empty() {
        return Err(SshError::new(
            SshStage::Dns,
            SshErrorKind::DnsFailed,
            format!("no addresses found for '{}'", host.hostname),
        ));
    }
    let target = addrs.remove(0);
    match tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(target)).await {
        Ok(Ok(stream)) => {
            let _ = stream.set_nodelay(true);
            Ok(stream)
        }
        Ok(Err(e)) => Err(SshError::from_io(SshStage::Tcp, &e)),
        Err(_) => Err(SshError::new(
            SshStage::Tcp,
            SshErrorKind::Timeout,
            format!(
                "connecting to {}:{} timed out after {}s (host down or firewalled)",
                host.hostname,
                host.port,
                CONNECT_TIMEOUT.as_secs()
            ),
        )),
    }
}

/// Authenticate one hop from its record + secret-store credential.
async fn authenticate(
    handle: &mut Handle<KeyCheckHandler>,
    host: &SshHost,
) -> Result<(), SshError> {
    let auth_stage = |e: &russh::Error| SshError::from_russh(SshStage::Auth, e);
    let accepted = match host.auth {
        SshAuthKind::Password => {
            let password = load_secret(host)?.ok_or_else(|| {
                SshError::new(
                    SshStage::Auth,
                    SshErrorKind::MissingSecret,
                    format!(
                        "no password is stored for SSH host '{}' — edit the host and set one",
                        host.label
                    ),
                )
            })?;
            tokio::time::timeout(
                AUTH_TIMEOUT,
                handle.authenticate_password(host.username.clone(), password),
            )
            .await
            .map_err(|_| timeout_err(host))?
            .map_err(|e| auth_stage(&e))?
        }
        SshAuthKind::Key => {
            let pem = load_secret(host)?.ok_or_else(|| {
                SshError::new(
                    SshStage::Auth,
                    SshErrorKind::MissingSecret,
                    format!(
                        "no private key is stored for SSH host '{}' — edit the host and import one",
                        host.label
                    ),
                )
            })?;
            let passphrase = load_passphrase(host)?;
            let (key, _fp) = parse_private_key(&pem, passphrase.as_deref())?;
            tokio::time::timeout(
                AUTH_TIMEOUT,
                handle.authenticate_publickey(host.username.clone(), Arc::new(key)),
            )
            .await
            .map_err(|_| timeout_err(host))?
            .map_err(|e| auth_stage(&e))?
        }
        SshAuthKind::Agent => {
            // russh-keys has no cross-platform "connect to the default
            // agent" call: Unix agents sit behind SSH_AUTH_SOCK, the
            // Windows OpenSSH agent behind its named pipe.
            #[cfg(unix)]
            let agent_conn = AgentClient::connect_env().await;
            #[cfg(windows)]
            let agent_conn = AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent").await;
            let mut agent = agent_conn.map_err(|e| {
                SshError::new(
                    SshStage::Auth,
                    SshErrorKind::AgentUnavailable,
                    format!(
                        "no SSH agent is reachable (SSH_AUTH_SOCK / agent pipe): {e}. \
                         Start your agent and load the key, or switch this host to key/password auth."
                    ),
                )
            })?;
            let identities = agent.request_identities().await.map_err(|e| {
                SshError::new(
                    SshStage::Auth,
                    SshErrorKind::AgentUnavailable,
                    format!("the SSH agent did not answer: {e}"),
                )
            })?;
            let mut accepted = false;
            for public in identities {
                match handle
                    .authenticate_publickey_with(host.username.clone(), public, &mut agent)
                    .await
                {
                    Ok(true) => {
                        accepted = true;
                        break;
                    }
                    Ok(false) => continue,
                    Err(_) => continue,
                }
            }
            accepted
        }
    };
    if accepted {
        Ok(())
    } else {
        Err(SshError::new(
            SshStage::Auth,
            SshErrorKind::AuthRejected,
            format!(
                "the server at {} rejected {} for user '{}' — check the credential and that the key/password is authorized on the server",
                host.address(),
                match host.auth {
                    SshAuthKind::Key => "the stored private key",
                    SshAuthKind::Password => "the stored password",
                    SshAuthKind::Agent => "every key in the SSH agent",
                },
                host.username
            ),
        ))
    }
}

fn timeout_err(host: &SshHost) -> SshError {
    SshError::new(
        SshStage::Auth,
        SshErrorKind::Timeout,
        format!("authentication with {} timed out", host.address()),
    )
}

fn load_secret(host: &SshHost) -> Result<Option<String>, SshError> {
    if host.secret_ref.is_empty() {
        return Ok(None);
    }
    secret_store::load_secret("ssh", &host.secret_ref).map_err(|e| {
        SshError::new(
            SshStage::Auth,
            SshErrorKind::MissingSecret,
            format!("cannot read the stored credential for '{}': {e}", host.label),
        )
    })
}

fn load_passphrase(host: &SshHost) -> Result<Option<String>, SshError> {
    secret_store::load_secret("ssh", &super::hosts::passphrase_account(&host.id)).map_err(|e| {
        SshError::new(
            SshStage::Auth,
            SshErrorKind::MissingSecret,
            format!("cannot read the stored key passphrase for '{}': {e}", host.label),
        )
    })
}

// ---------------------------------------------------------------------------
// Exec + SFTP primitives
// ---------------------------------------------------------------------------

/// The captured result of one remote command.
#[derive(Debug, Clone)]
pub struct ExecOutcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: Option<u32>,
}

/// Wrap a user/model command for the host's effective shell.
pub fn prepare_command(host: &SshHost, command: &str) -> String {
    match host.effective_shell() {
        SshShell::Sh | SshShell::Auto => command.to_string(),
        SshShell::Cmd => format!("cmd /c {command}"),
        SshShell::Powershell => {
            // Single-quote the payload for PowerShell; embedded single
            // quotes double up (PowerShell's own escaping rule).
            let escaped = command.replace('\'', "''");
            format!("powershell -NoProfile -NonInteractive -Command '{escaped}'")
        }
    }
}

/// Run a command on an already-open handle (diagnostics probes run
/// on a fresh, unpooled handle). No shell wrapping is applied here —
/// callers prepare the command first if they want it.
pub async fn exec_on_handle(
    handle: &Handle<KeyCheckHandler>,
    command: &str,
    timeout: Duration,
) -> Result<ExecOutcome, SshError> {
    exec_on(handle, command, timeout).await
}

async fn exec_on(
    handle: &Handle<KeyCheckHandler>,
    command: &str,
    timeout: Duration,
) -> Result<ExecOutcome, SshError> {
    let run = async {
        let mut channel = handle
            .channel_open_session()
            .await
            .map_err(|e| SshError::from_russh(SshStage::Exec, &e))?;
        channel
            .exec(true, command)
            .await
            .map_err(|e| SshError::from_russh(SshStage::Exec, &e))?;
        let mut stdout: Vec<u8> = Vec::new();
        let mut stderr: Vec<u8> = Vec::new();
        let mut exit_code: Option<u32> = None;
        let mut eof = false;
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { ref data } => stdout.extend_from_slice(data),
                ChannelMsg::ExtendedData { ref data, .. } => stderr.extend_from_slice(data),
                ChannelMsg::ExitStatus { exit_status } => exit_code = Some(exit_status),
                ChannelMsg::Eof => eof = true,
                ChannelMsg::Close => break,
                _ => {}
            }
            if eof && exit_code.is_some() {
                break;
            }
        }
        Ok::<ExecOutcome, SshError>(ExecOutcome {
            stdout,
            stderr,
            exit_code,
        })
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(result) => result,
        Err(_) => Err(SshError::new(
            SshStage::Exec,
            SshErrorKind::Timeout,
            format!("the remote command did not finish within {}s", timeout.as_secs()),
        )),
    }
}

async fn open_sftp(
    handle: &Handle<KeyCheckHandler>,
) -> Result<russh_sftp::client::SftpSession, SshError> {
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| SshError::from_russh(SshStage::Transfer, &e))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| SshError::from_russh(SshStage::Transfer, &e))?;
    russh_sftp::client::SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| {
            SshError::new(
                SshStage::Transfer,
                SshErrorKind::ProtocolError,
                format!("the SFTP subsystem did not start: {e}"),
            )
        })
}

/// Download helper used by tests and the tool layer: read a remote
/// file into memory through an open session (streaming, so the caller
/// can enforce its own cap incrementally).
pub async fn read_remote_file(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
) -> Result<Vec<u8>, SshError> {
    let mut file = sftp.open(path).await.map_err(|e| {
        SshError::new(
            SshStage::Transfer,
            SshErrorKind::RemoteIo,
            format!("cannot open remote file '{path}': {e}"),
        )
    })?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).await.map_err(|e| {
        SshError::new(
            SshStage::Transfer,
            SshErrorKind::RemoteIo,
            format!("cannot read remote file '{path}': {e}"),
        )
    })?;
    Ok(buf)
}

/// Counterpart of [`read_remote_file`]: write bytes to a remote path.
pub async fn write_remote_file(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    data: &[u8],
) -> Result<(), SshError> {
    let mut file = sftp.create(path).await.map_err(|e| {
        SshError::new(
            SshStage::Transfer,
            SshErrorKind::RemoteIo,
            format!("cannot create remote file '{path}': {e}"),
        )
    })?;
    file.write_all(data).await.map_err(|e| {
        SshError::new(
            SshStage::Transfer,
            SshErrorKind::RemoteIo,
            format!("cannot write remote file '{path}': {e}"),
        )
    })?;
    file.shutdown().await.ok();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::hosts::{SshHost, SshShell};
    use super::*;

    fn host_with_shell(shell: SshShell) -> SshHost {
        SshHost {
            id: "ssh_test".to_string(),
            label: "t".to_string(),
            hostname: "127.0.0.1".to_string(),
            port: 22,
            username: "u".to_string(),
            auth: super::super::hosts::SshAuthKind::Key,
            secret_ref: String::new(),
            has_secret: false,
            key_fingerprint: None,
            host_key_fingerprint: None,
            host_key_type: None,
            jump_host_id: None,
            shell,
            detected_shell: None,
            server_version: None,
            enabled: true,
            note: None,
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    #[test]
    fn sh_commands_pass_through() {
        let host = host_with_shell(SshShell::Sh);
        assert_eq!(prepare_command(&host, "ls -la"), "ls -la");
    }

    #[test]
    fn cmd_commands_wrap_with_cmd_c() {
        let host = host_with_shell(SshShell::Cmd);
        assert_eq!(prepare_command(&host, "dir"), "cmd /c dir");
    }

    #[test]
    fn powershell_commands_wrap_and_escape_quotes() {
        let host = host_with_shell(SshShell::Powershell);
        let wrapped = prepare_command(&host, "Write-Output 'hi'");
        assert!(wrapped.starts_with("powershell -NoProfile -NonInteractive -Command '"));
        assert!(wrapped.contains("Write-Output ''hi''"));
        assert!(wrapped.ends_with('\''));
    }

    #[test]
    fn auto_uses_detected_shell() {
        let mut host = host_with_shell(SshShell::Auto);
        host.detected_shell = Some("powershell".to_string());
        assert!(prepare_command(&host, "Get-Date").starts_with("powershell "));
        host.detected_shell = None;
        assert_eq!(prepare_command(&host, "ls"), "ls");
    }
}
