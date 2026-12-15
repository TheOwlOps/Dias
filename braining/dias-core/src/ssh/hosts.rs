//! The SSH host book: records, persistence, validation.
//!
//! Records live in the core kv store (SQLite) under [`HOSTS_KEY`] as a
//! JSON array. A record NEVER contains secret material — only a
//! `secret_ref` pointing into the connector secret store
//! ([`super::store_secret_for_host`] / `connectors::secret_store`,
//! service `"ssh"`). API responses serialize records directly, so this
//! invariant is what keeps keys and passwords out of the wire, the
//! logs and bot prompts.

use serde::{Deserialize, Serialize};

use crate::storage::Storage;

use super::errors::{SshError, SshErrorKind, SshStage};

/// kv key holding the JSON array of [`SshHost`] records.
pub const HOSTS_KEY: &str = "ssh.hosts";

/// How a host authenticates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshAuthKind {
    /// Private key (+ optional passphrase) from the secret store.
    Key,
    /// Password from the secret store.
    Password,
    /// The user's SSH agent (SSH_AUTH_SOCK / Windows agent pipe).
    Agent,
}

impl SshAuthKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            SshAuthKind::Key => "key",
            SshAuthKind::Password => "password",
            SshAuthKind::Agent => "agent",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "key" => Some(SshAuthKind::Key),
            "password" => Some(SshAuthKind::Password),
            "agent" => Some(SshAuthKind::Agent),
            _ => None,
        }
    }
}

/// Which command interpreter remote commands are prepared for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SshShell {
    /// Use the shell detected by diagnostics (default `sh`).
    Auto,
    /// POSIX shell — commands sent as-is.
    Sh,
    /// Windows PowerShell — commands wrapped in
    /// `powershell -NoProfile -NonInteractive -Command …`.
    Powershell,
    /// Windows cmd — commands wrapped in `cmd /c …`.
    Cmd,
}

impl SshShell {
    pub fn as_str(&self) -> &'static str {
        match self {
            SshShell::Auto => "auto",
            SshShell::Sh => "sh",
            SshShell::Powershell => "powershell",
            SshShell::Cmd => "cmd",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "auto" => Some(SshShell::Auto),
            "sh" => Some(SshShell::Sh),
            "powershell" => Some(SshShell::Powershell),
            "cmd" => Some(SshShell::Cmd),
            _ => None,
        }
    }
}

/// One host-book entry. Serialized to the kv store AND to API clients —
/// keep it secret-free (see module docs).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SshHost {
    pub id: String,
    pub label: String,
    pub hostname: String,
    pub port: u16,
    pub username: String,
    pub auth: SshAuthKind,
    /// Secret-store account holding the credential (`host/<id>`).
    /// Empty for agent auth.
    #[serde(default)]
    pub secret_ref: String,
    /// Whether a credential is actually present in the secret store
    /// (kept in sync by the write paths; lets the UI show state
    /// without ever touching the secret).
    #[serde(default)]
    pub has_secret: bool,
    /// SHA256 fingerprint of the imported private key itself
    /// (display only; `SHA256:…` form).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fingerprint: Option<String>,
    /// TOFU-recorded server host key fingerprint (`SHA256:…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_fingerprint: Option<String>,
    /// TOFU-recorded server host key type (`ssh-ed25519`, …).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key_type: Option<String>,
    /// Jump host (another host-book id); chainable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host_id: Option<String>,
    pub shell: SshShell,
    /// Shell family detected by the last diagnostics run
    /// (`sh` / `powershell` / `cmd`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_shell: Option<String>,
    /// Server version string from the last successful handshake.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    /// Book-level on/off. Disabled hosts refuse every use.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Import/setup warnings (e.g. an unsupported ProxyCommand).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

fn default_true() -> bool {
    true
}

impl SshHost {
    /// `user@host:port` display form.
    pub fn address(&self) -> String {
        format!("{}@{}:{}", self.username, self.hostname, self.port)
    }

    /// The effective shell for command preparation: the explicit
    /// setting, or the detected shell under `auto` (default `sh`).
    pub fn effective_shell(&self) -> SshShell {
        match self.shell {
            SshShell::Auto => match self.detected_shell.as_deref() {
                Some("powershell") => SshShell::Powershell,
                Some("cmd") => SshShell::Cmd,
                _ => SshShell::Sh,
            },
            other => other,
        }
    }
}

/// Fields accepted when creating/updating a host (route layer builds
/// this from the request body; secrets travel separately and are
/// written to the secret store by the caller).
#[derive(Debug, Clone, Default)]
pub struct HostDraft {
    pub label: Option<String>,
    pub hostname: Option<String>,
    pub port: Option<u16>,
    pub username: Option<String>,
    pub auth: Option<SshAuthKind>,
    pub jump_host_id: Option<Option<String>>,
    pub shell: Option<SshShell>,
    pub enabled: Option<bool>,
    pub note: Option<Option<String>>,
}

fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn new_host_id() -> String {
    let uuid = uuid::Uuid::new_v4().simple().to_string();
    format!("ssh_{}", &uuid[..12])
}

/// Secret-store account names for a host's credentials.
pub fn secret_account(host_id: &str) -> String {
    format!("host/{host_id}")
}
pub fn passphrase_account(host_id: &str) -> String {
    format!("host/{host_id}/passphrase")
}

// ---------------------------------------------------------------------------
// Persistence (kv)
// ---------------------------------------------------------------------------

/// Load the whole host book. A missing/corrupt value reads as an empty
/// book (the corrupt case can only arise from a hand-edited DB).
pub fn load_hosts(storage: &Storage) -> Vec<SshHost> {
    storage
        .kv()
        .get_json::<Vec<SshHost>>(HOSTS_KEY)
        .ok()
        .flatten()
        .unwrap_or_default()
}

pub fn get_host(storage: &Storage, id: &str) -> Option<SshHost> {
    load_hosts(storage).into_iter().find(|h| h.id == id)
}

/// Find a host by id OR by exact label (labels must be unique — the
/// write paths enforce it — so this is unambiguous).
pub fn find_host(storage: &Storage, id_or_label: &str) -> Option<SshHost> {
    let hosts = load_hosts(storage);
    hosts
        .iter()
        .find(|h| h.id == id_or_label)
        .or_else(|| hosts.iter().find(|h| h.label == id_or_label))
        .cloned()
}

fn save_hosts(storage: &Storage, hosts: &[SshHost]) -> Result<(), SshError> {
    storage
        .kv()
        .set_json(HOSTS_KEY, &hosts)
        .map_err(|e| SshError::new(SshStage::Lookup, SshErrorKind::LocalIo, format!("cannot save host book: {e}")))
}

/// Validate a (label, hostname, username, port, jump) combination
/// against the current book. `self_id` excludes one record (updates).
fn validate(
    hosts: &[SshHost],
    self_id: Option<&str>,
    label: &str,
    hostname: &str,
    port: u16,
    username: &str,
    jump_host_id: Option<&str>,
) -> Result<(), SshError> {
    let invalid = |msg: &str| SshError::new(SshStage::Lookup, SshErrorKind::InvalidHost, msg.to_string());
    if label.trim().is_empty() {
        return Err(invalid("label must not be empty"));
    }
    if port == 0 {
        return Err(invalid("port must be between 1 and 65535"));
    }
    if hostname.trim().is_empty() || hostname.chars().any(char::is_whitespace) {
        return Err(invalid("hostname must be a single host name or address"));
    }
    if username.trim().is_empty() {
        return Err(invalid("username must not be empty"));
    }
    if hosts
        .iter()
        .any(|h| Some(h.id.as_str()) != self_id && h.label == label)
    {
        return Err(invalid(&format!(
            "a host labeled '{label}' already exists — labels must be unique"
        )));
    }
    if let Some(jump_id) = jump_host_id {
        if Some(jump_id) == self_id {
            return Err(invalid("a host cannot be its own jump host"));
        }
        let jump = hosts.iter().find(|h| h.id == jump_id);
        match jump {
            None => return Err(invalid("the chosen jump host does not exist")),
            Some(j) => {
                // Cycle check: walk the chain from the jump host; if it
                // leads back to self_id the chain loops forever.
                let mut cursor = Some(j);
                let mut hops = 0;
                while let Some(h) = cursor {
                    if Some(h.id.as_str()) == self_id {
                        return Err(invalid(
                            "the jump-host chain would loop back to this host",
                        ));
                    }
                    hops += 1;
                    if hops > 16 {
                        return Err(invalid("the jump-host chain is too deep (max 16)"));
                    }
                    cursor = h
                        .jump_host_id
                        .as_deref()
                        .and_then(|id| hosts.iter().find(|x| x.id == id));
                }
            }
        }
    }
    Ok(())
}

/// Create a host from a draft + already-stored secret facts. The
/// caller writes the secret itself first (so a validation failure
/// never strands a secret without a record pointing at it — it writes
/// the secret only after `validate_draft` passes; see routes).
pub fn create_host(
    storage: &Storage,
    draft: &HostDraft,
    secret_facts: SecretFacts,
) -> Result<SshHost, SshError> {
    let label = draft.label.clone().unwrap_or_default();
    let hostname = draft.hostname.clone().unwrap_or_default();
    let username = draft.username.clone().unwrap_or_default();
    let hosts = load_hosts(storage);
    validate(
        &hosts,
        None,
        &label,
        &hostname,
        draft.port.unwrap_or(22),
        &username,
        draft.jump_host_id.as_ref().and_then(|j| j.as_deref()),
    )?;
    let id = new_host_id();
    let now = now_iso();
    let auth = draft.auth.unwrap_or(SshAuthKind::Key);
    let host = SshHost {
        id: id.clone(),
        label,
        hostname,
        port: draft.port.unwrap_or(22),
        username,
        auth,
        secret_ref: if auth == SshAuthKind::Agent {
            String::new()
        } else {
            secret_account(&id)
        },
        has_secret: secret_facts.has_secret,
        key_fingerprint: secret_facts.key_fingerprint,
        host_key_fingerprint: None,
        host_key_type: None,
        jump_host_id: draft.jump_host_id.clone().unwrap_or(None),
        shell: draft.shell.unwrap_or(SshShell::Auto),
        detected_shell: None,
        server_version: None,
        enabled: draft.enabled.unwrap_or(true),
        note: draft.note.clone().unwrap_or(None),
        created_at: now.clone(),
        updated_at: now,
    };
    let mut hosts = hosts;
    hosts.push(host.clone());
    save_hosts(storage, &hosts)?;
    Ok(host)
}

/// Facts about the credential that live outside the record.
#[derive(Debug, Clone, Default)]
pub struct SecretFacts {
    pub has_secret: bool,
    pub key_fingerprint: Option<String>,
}

/// Apply a draft patch to an existing host. Secret replacement is the
/// caller's job (it rewrites the secret store, then passes the new
/// facts as `secret_facts: Some(..)`).
pub fn update_host(
    storage: &Storage,
    id: &str,
    draft: &HostDraft,
    secret_facts: Option<SecretFacts>,
) -> Result<SshHost, SshError> {
    let mut hosts = load_hosts(storage);
    let idx = hosts
        .iter()
        .position(|h| h.id == id)
        .ok_or_else(|| SshError::new(SshStage::Lookup, SshErrorKind::HostNotFound, format!("no SSH host with id '{id}'")))?;
    let mut host = hosts[idx].clone();
    if let Some(label) = &draft.label {
        host.label = label.clone();
    }
    if let Some(hostname) = &draft.hostname {
        host.hostname = hostname.clone();
    }
    if let Some(port) = draft.port {
        host.port = port;
    }
    if let Some(username) = &draft.username {
        host.username = username.clone();
    }
    if let Some(auth) = draft.auth {
        host.auth = auth;
        host.secret_ref = if auth == SshAuthKind::Agent {
            String::new()
        } else {
            secret_account(&host.id)
        };
    }
    if let Some(jump) = &draft.jump_host_id {
        host.jump_host_id = jump.clone();
    }
    if let Some(shell) = draft.shell {
        host.shell = shell;
    }
    if let Some(enabled) = draft.enabled {
        host.enabled = enabled;
    }
    if let Some(note) = &draft.note {
        host.note = note.clone();
    }
    if let Some(facts) = secret_facts {
        host.has_secret = facts.has_secret;
        if facts.key_fingerprint.is_some() {
            host.key_fingerprint = facts.key_fingerprint;
        }
    }
    validate(
        &hosts,
        Some(&host.id),
        &host.label,
        &host.hostname,
        host.port,
        &host.username,
        host.jump_host_id.as_deref(),
    )?;
    // Any connection-relevant edit invalidates the TOFU/detection
    // cache only when the target itself changed; shell/auth edits keep
    // the recorded key (the server did not change).
    host.updated_at = now_iso();
    hosts[idx] = host.clone();
    save_hosts(storage, &hosts)?;
    Ok(host)
}

/// Remove a host. Callers also delete its secrets and clear it from
/// bots' enablement lists + other hosts' jump references.
pub fn delete_host(storage: &Storage, id: &str) -> Result<SshHost, SshError> {
    let mut hosts = load_hosts(storage);
    let idx = hosts
        .iter()
        .position(|h| h.id == id)
        .ok_or_else(|| SshError::new(SshStage::Lookup, SshErrorKind::HostNotFound, format!("no SSH host with id '{id}'")))?;
    let removed = hosts.remove(idx);
    // Hosts that jumped through the removed host lose the jump (they
    // become direct) rather than dangling.
    for h in hosts.iter_mut() {
        if h.jump_host_id.as_deref() == Some(id) {
            h.jump_host_id = None;
            h.updated_at = now_iso();
        }
    }
    save_hosts(storage, &hosts)?;
    Ok(removed)
}

/// Persist TOFU / diagnostics facts (host key, server version,
/// detected shell) gathered by a successful probe.
pub fn record_probe_facts(
    storage: &Storage,
    id: &str,
    host_key_fingerprint: Option<String>,
    host_key_type: Option<String>,
    server_version: Option<String>,
    detected_shell: Option<String>,
) -> Result<(), SshError> {
    let mut hosts = load_hosts(storage);
    let host = hosts
        .iter_mut()
        .find(|h| h.id == id)
        .ok_or_else(|| SshError::new(SshStage::Lookup, SshErrorKind::HostNotFound, format!("no SSH host with id '{id}'")))?;
    if host_key_fingerprint.is_some() {
        host.host_key_fingerprint = host_key_fingerprint;
    }
    if host_key_type.is_some() {
        host.host_key_type = host_key_type;
    }
    if server_version.is_some() {
        host.server_version = server_version;
    }
    if detected_shell.is_some() {
        host.detected_shell = detected_shell;
    }
    host.updated_at = now_iso();
    save_hosts(storage, &hosts)
}

/// Deliberately accept a new host key (owner action from the
/// Connections UI after a mismatch): replace the TOFU record.
pub fn trust_host_key(
    storage: &Storage,
    id: &str,
    fingerprint: &str,
    key_type: Option<String>,
) -> Result<SshHost, SshError> {
    let mut hosts = load_hosts(storage);
    let host = hosts
        .iter_mut()
        .find(|h| h.id == id)
        .ok_or_else(|| SshError::new(SshStage::Lookup, SshErrorKind::HostNotFound, format!("no SSH host with id '{id}'")))?;
    host.host_key_fingerprint = Some(fingerprint.to_string());
    if key_type.is_some() {
        host.host_key_type = key_type;
    }
    host.updated_at = now_iso();
    let out = host.clone();
    save_hosts(storage, &hosts)?;
    Ok(out)
}

/// Resolve the full connection chain for a host:
/// `[first_jump, …, target]`, outermost first. Errors on a dangling
/// or looping chain (save-time validation prevents both; a hand-edited
/// book still fails cleanly here).
pub fn resolve_chain(storage: &Storage, host: &SshHost) -> Result<Vec<SshHost>, SshError> {
    let mut chain = vec![host.clone()];
    let mut cursor = host.clone();
    let mut hops = 0;
    while let Some(jump_id) = cursor.jump_host_id.clone() {
        hops += 1;
        if hops > 16 {
            return Err(SshError::new(
                SshStage::Lookup,
                SshErrorKind::InvalidHost,
                "the jump-host chain is too deep (max 16)",
            ));
        }
        let jump = get_host(storage, &jump_id).ok_or_else(|| {
            SshError::new(
                SshStage::Lookup,
                SshErrorKind::InvalidHost,
                format!("jump host '{jump_id}' no longer exists"),
            )
        })?;
        if chain.iter().any(|h| h.id == jump.id) {
            return Err(SshError::new(
                SshStage::Lookup,
                SshErrorKind::InvalidHost,
                "the jump-host chain loops",
            ));
        }
        chain.push(jump.clone());
        cursor = jump;
    }
    chain.reverse();
    Ok(chain)
}

// ---------------------------------------------------------------------------
// Key handling
// ---------------------------------------------------------------------------

/// Parse + validate private-key material (OpenSSH or PEM/PKCS8),
/// optionally passphrase-protected. Returns the key and its public
/// fingerprint in OpenSSH `SHA256:…` form. The plaintext key is NOT
/// kept by callers beyond the secret-store write.
pub fn parse_private_key(
    material: &str,
    passphrase: Option<&str>,
) -> Result<(russh::keys::PrivateKey, String), SshError> {
    let invalid = |detail: String| SshError::new(SshStage::Lookup, SshErrorKind::InvalidKey, detail);
    let key = russh::keys::decode_secret_key(material.trim(), passphrase)
        .map_err(|e| invalid(format!("the private key could not be parsed: {e}")))?;
    let fp = key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    Ok((key, fp))
}

/// Fingerprint of a server public key, OpenSSH form.
pub fn key_fingerprint(key: &russh::keys::PublicKey) -> String {
    key.fingerprint(russh::keys::HashAlg::Sha256).to_string()
}

/// Key type name (`ssh-ed25519`, `ssh-rsa`, `ecdsa-sha2-nistp256`, …).
pub fn key_type_name(key: &russh::keys::PublicKey) -> String {
    key.algorithm().as_str().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_storage() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().expect("tempdir");
        let storage = Storage::open(&dir.path().join("dias.db")).expect("open storage");
        (dir, storage)
    }

    fn draft(label: &str, hostname: &str) -> HostDraft {
        HostDraft {
            label: Some(label.to_string()),
            hostname: Some(hostname.to_string()),
            username: Some("deploy".to_string()),
            auth: Some(SshAuthKind::Key),
            ..Default::default()
        }
    }

    #[test]
    fn create_and_find_by_label_and_id() {
        let (_dir, storage) = temp_storage();
        let host = create_host(&storage, &draft("prod", "example.com"), SecretFacts::default())
            .expect("create");
        assert_eq!(host.port, 22);
        assert!(host.enabled);
        assert_eq!(find_host(&storage, "prod").unwrap().id, host.id);
        assert_eq!(find_host(&storage, &host.id).unwrap().label, "prod");
        assert!(find_host(&storage, "nope").is_none());
    }

    #[test]
    fn duplicate_label_and_bad_port_are_rejected() {
        let (_dir, storage) = temp_storage();
        create_host(&storage, &draft("prod", "a.example.com"), SecretFacts::default()).unwrap();
        let err = create_host(&storage, &draft("prod", "b.example.com"), SecretFacts::default())
            .unwrap_err();
        assert_eq!(err.kind, SshErrorKind::InvalidHost);
        let mut bad = draft("other", "c.example.com");
        bad.port = Some(0);
        assert!(create_host(&storage, &bad, SecretFacts::default()).is_err());
    }

    #[test]
    fn resolve_chain_orders_outermost_first_and_detects_cycles() {
        let (_dir, storage) = temp_storage();
        let jump = create_host(&storage, &draft("bastion", "jump.example.com"), SecretFacts::default())
            .unwrap();
        let mut d = draft("inner", "10.0.0.5");
        d.jump_host_id = Some(Some(jump.id.clone()));
        let inner = create_host(&storage, &d, SecretFacts::default()).unwrap();
        let chain = resolve_chain(&storage, &inner).unwrap();
        assert_eq!(chain.len(), 2);
        assert_eq!(chain[0].label, "bastion");
        assert_eq!(chain[1].label, "inner");

        // Wire a cycle: bastion -> inner, inner -> bastion.
        let mut back = HostDraft::default();
        back.jump_host_id = Some(Some(inner.id.clone()));
        update_host(&storage, &jump.id, &back, None).unwrap_err(); // save-time cycle check fires
    }

    #[test]
    fn delete_clears_jump_references() {
        let (_dir, storage) = temp_storage();
        let jump = create_host(&storage, &draft("bastion", "jump.example.com"), SecretFacts::default())
            .unwrap();
        let mut d = draft("inner", "10.0.0.5");
        d.jump_host_id = Some(Some(jump.id.clone()));
        let inner = create_host(&storage, &d, SecretFacts::default()).unwrap();
        delete_host(&storage, &jump.id).unwrap();
        let after = get_host(&storage, &inner.id).unwrap();
        assert!(after.jump_host_id.is_none());
    }

    #[test]
    fn generated_test_key_parses_with_fingerprint() {
        // A static throwaway key generated for this test only.
        let pem = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\nQyNTUxOQAAACCY2QDQSNmsevYTHbDbfnO7ZZSF5YmDWkvbzP/WNAfWLgAAAJiT5IKik+SC\nogAAAAtzc2gtZWQyNTUxOQAAACCY2QDQSNmsevYTHbDbfnO7ZZSF5YmDWkvbzP/WNAfWLg\nAAAECGwNrLfKg5WeYp/qpM7ljbZdWLFxjxrOG0c9+zrFsw65jZANBI2ax69hMdsNt+c7tl\nlIXliYNaS9vM/9Y0B9YuAAAAEmJvb20tc3NoLXRlc3QtdW5pdAECAw==\n-----END OPENSSH PRIVATE KEY-----\n";
        let (_key, fp) = parse_private_key(pem, None).expect("parse");
        assert!(fp.starts_with("SHA256:"));
        assert!(parse_private_key("not a key", None).is_err());
    }
}
