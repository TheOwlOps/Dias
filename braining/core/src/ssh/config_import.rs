//! `~/.ssh/config` import — the "connect easily" path for technical
//! users: their existing OpenSSH host book becomes Dias host-book
//! entries in one action.
//!
//! Supported per `Host` block: `HostName`, `User`, `Port`,
//! `IdentityFile` (contents read at import time → secret store),
//! `ProxyJump` (resolved against other blocks / imported hosts by
//! alias). `ProxyCommand` is NOT honored (Dias's client is in-process;
//! an arbitrary local command proxy is out of model) — the block still
//! imports, with the fact recorded in the host's `note` and in the
//! import warnings, never silently dropped. `Include` directives are
//! followed one level (glob-less, relative to the config dir).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::connectors::secret_store;
use crate::storage::Storage;

use super::errors::{SshError, SshErrorKind, SshStage};
use super::hosts::{
    create_host, load_hosts, parse_private_key, secret_account, HostDraft, SecretFacts,
    SshAuthKind, SshHost, SshShell,
};

/// One parsed Host block.
#[derive(Debug, Clone, Default)]
pub struct ConfigBlock {
    pub alias: String,
    pub hostname: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
}

/// The outcome of an import run.
#[derive(Debug, Clone, Serialize)]
pub struct ImportReport {
    pub created: Vec<SshHost>,
    pub warnings: Vec<String>,
    /// Aliases skipped (already in the book, wildcard blocks, …).
    pub skipped: Vec<String>,
}

/// Default config path: `~/.ssh/config`.
pub fn default_config_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".ssh").join("config"))
}

/// Expand a leading `~` against the user's home directory.
fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    if path == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    PathBuf::from(path)
}

/// Parse config text into blocks. Only `Host` blocks with a single,
/// non-wildcard, non-negated pattern become candidates; `Host *`
/// defaults are collected and applied to blocks that omit a field.
pub fn parse_config(text: &str) -> (Vec<ConfigBlock>, ConfigBlock) {
    let mut blocks: Vec<ConfigBlock> = Vec::new();
    let mut defaults = ConfigBlock::default();
    let mut current: Option<ConfigBlock> = None;
    let mut current_is_default = false;

    let flush = |current: &mut Option<ConfigBlock>,
                 is_default: bool,
                 blocks: &mut Vec<ConfigBlock>,
                 defaults: &mut ConfigBlock| {
        if let Some(block) = current.take() {
            if is_default {
                *defaults = block;
            } else if !block.alias.is_empty() {
                blocks.push(block);
            }
        }
    };

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // `Key value` or `Key=value`.
        let (key, value) = match line.split_once(|c: char| c == '=' || c.is_whitespace()) {
            Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().trim_start_matches('=').trim()),
            None => continue,
        };
        if key == "host" {
            flush(&mut current, current_is_default, &mut blocks, &mut defaults);
            let patterns: Vec<&str> = value.split_whitespace().collect();
            current_is_default =
                patterns.len() == 1 && patterns[0] == "*";
            let single_plain = patterns.len() == 1
                && !patterns[0].contains('*')
                && !patterns[0].contains('?')
                && !patterns[0].starts_with('!');
            current = Some(ConfigBlock {
                alias: if single_plain {
                    patterns[0].to_string()
                } else {
                    String::new() // wildcard/multi blocks never import
                },
                ..Default::default()
            });
            continue;
        }
        if key == "match" {
            flush(&mut current, current_is_default, &mut blocks, &mut defaults);
            current_is_default = false;
            continue;
        }
        let Some(block) = current.as_mut() else {
            continue;
        };
        match key.as_str() {
            "hostname" => block.hostname = Some(value.to_string()),
            "user" => block.user = Some(value.to_string()),
            "port" => block.port = value.parse::<u16>().ok(),
            "identityfile" => block.identity_file = Some(value.to_string()),
            "proxyjump" => block.proxy_jump = Some(value.to_string()),
            "proxycommand" => block.proxy_command = Some(value.to_string()),
            _ => {}
        }
    }
    flush(&mut current, current_is_default, &mut blocks, &mut defaults);
    (blocks, defaults)
}

/// Read a config file (+ one level of `Include`s) into blocks.
pub fn load_config_file(path: &Path) -> Result<(Vec<ConfigBlock>, ConfigBlock), SshError> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        SshError::new(
            SshStage::Lookup,
            SshErrorKind::LocalIo,
            format!("cannot read {}: {e}", path.display()),
        )
    })?;
    let (mut blocks, defaults) = parse_config(&text);
    // Follow Include lines one level deep (plain paths only).
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    for raw_line in text.lines() {
        let line = raw_line.trim();
        let Some(rest) = line
            .strip_prefix("Include ")
            .or_else(|| line.strip_prefix("include "))
        else {
            continue;
        };
        for inc in rest.split_whitespace() {
            if inc.contains('*') || inc.contains('?') {
                continue;
            }
            let inc_path = {
                let p = expand_home(inc);
                if p.is_absolute() {
                    p
                } else {
                    dir.join(p)
                }
            };
            if let Ok(inc_text) = std::fs::read_to_string(&inc_path) {
                let (inc_blocks, _) = parse_config(&inc_text);
                blocks.extend(inc_blocks);
            }
        }
    }
    Ok((blocks, defaults))
}

/// Import every candidate block into the host book.
///
/// Two passes: pass 1 creates hosts without jump links (so aliases
/// resolve regardless of file order); pass 2 wires `ProxyJump`
/// references (alias → the imported/existing host with that label or
/// hostname). Identity files are read NOW and stored as secrets.
pub fn import_config(storage: &Storage, path: &Path) -> Result<ImportReport, SshError> {
    let (blocks, defaults) = load_config_file(path)?;
    let mut report = ImportReport {
        created: Vec::new(),
        warnings: Vec::new(),
        skipped: Vec::new(),
    };
    let existing_labels: Vec<String> = load_hosts(storage)
        .iter()
        .map(|h| h.label.clone())
        .collect();

    // alias → host id, seeded with existing hosts (label match), then
    // extended with everything this run creates.
    let mut alias_to_id: HashMap<String, String> = HashMap::new();
    for h in load_hosts(storage) {
        alias_to_id.insert(h.label.clone(), h.id.clone());
        alias_to_id.insert(h.hostname.clone(), h.id.clone());
    }

    let mut pending_jumps: Vec<(String, String, String)> = Vec::new(); // (host id, jump alias, block alias)

    for block in &blocks {
        if block.alias.is_empty() {
            continue;
        }
        if existing_labels.iter().any(|l| l == &block.alias) {
            report.skipped.push(block.alias.clone());
            continue;
        }
        let hostname = block
            .hostname
            .clone()
            .or_else(|| defaults.hostname.clone())
            .unwrap_or_else(|| block.alias.clone());
        let username = block
            .user
            .clone()
            .or_else(|| defaults.user.clone())
            .unwrap_or_else(|| whoami_hint());
        let port = block.port.or(defaults.port).unwrap_or(22);
        let identity = block
            .identity_file
            .clone()
            .or_else(|| defaults.identity_file.clone());

        // Credential: read the identity file now, if any.
        let mut auth = SshAuthKind::Agent;
        let mut secret_facts = SecretFacts::default();
        let mut pending_secret: Option<String> = None;
        if let Some(idf) = &identity {
            let key_path = expand_home(idf);
            match std::fs::read_to_string(&key_path) {
                Ok(material) => match parse_private_key(&material, None) {
                    Ok((_key, fp)) => {
                        auth = SshAuthKind::Key;
                        secret_facts.has_secret = true;
                        secret_facts.key_fingerprint = Some(fp);
                        pending_secret = Some(material);
                    }
                    Err(_) => {
                        // Encrypted or unsupported key: import the
                        // host as agent auth and say so — the user
                        // can re-import the key with its passphrase
                        // in the edit dialog.
                        report.warnings.push(format!(
                            "host '{}': key file {} could not be imported (encrypted or unsupported) — imported as agent auth instead",
                            block.alias,
                            key_path.display()
                        ));
                        auth = SshAuthKind::Agent;
                    }
                },
                Err(e) => {
                    report.warnings.push(format!(
                        "host '{}': cannot read key file {} ({e}) — imported as agent auth instead",
                        block.alias,
                        key_path.display()
                    ));
                    auth = SshAuthKind::Agent;
                }
            }
        }

        let mut notes: Vec<String> = Vec::new();
        if let Some(pc) = &block.proxy_command {
            notes.push(format!(
                "imported from ssh config: ProxyCommand '{pc}' is not supported by Dias's built-in SSH client and was NOT carried over — use a jump host instead"
            ));
            report.warnings.push(format!(
                "host '{}': ProxyCommand is not supported and was ignored",
                block.alias
            ));
        }

        let draft = HostDraft {
            label: Some(block.alias.clone()),
            hostname: Some(hostname),
            port: Some(port),
            username: Some(username),
            auth: Some(auth),
            jump_host_id: None,
            shell: Some(SshShell::Auto),
            enabled: Some(true),
            note: Some(if notes.is_empty() {
                None
            } else {
                Some(notes.join("; "))
            }),
        };
        match create_host(storage, &draft, secret_facts) {
            Ok(host) => {
                if let Some(material) = pending_secret {
                    if let Err(e) =
                        secret_store::store_secret("ssh", &secret_account(&host.id), &material)
                    {
                        report.warnings.push(format!(
                            "host '{}': credential could not be stored ({e})",
                            block.alias
                        ));
                    }
                }
                alias_to_id.insert(block.alias.clone(), host.id.clone());
                if let Some(jump) = &block.proxy_jump {
                    pending_jumps.push((
                        host.id.clone(),
                        jump.clone(),
                        block.alias.clone(),
                    ));
                }
                report.created.push(host);
            }
            Err(e) => {
                report.warnings.push(format!("host '{}': {e}", block.alias));
            }
        }
    }

    // Pass 2: wire jump hosts.
    for (host_id, jump_alias, alias) in pending_jumps {
        // ProxyJump may be `alias`, `user@host`, or `user@host:port`.
        let jump_key = jump_alias
            .split('@')
            .next_back()
            .unwrap_or(&jump_alias)
            .split(':')
            .next()
            .unwrap_or(&jump_alias)
            .to_string();
        match alias_to_id.get(&jump_key) {
            Some(jump_id) if *jump_id != host_id => {
                let draft = HostDraft {
                    jump_host_id: Some(Some(jump_id.clone())),
                    ..Default::default()
                };
                if let Err(e) = super::hosts::update_host(storage, &host_id, &draft, None) {
                    report.warnings.push(format!(
                        "host '{alias}': jump host '{jump_alias}' could not be linked ({e})"
                    ));
                } else if let Some(created) =
                    report.created.iter_mut().find(|h| h.id == host_id)
                {
                    created.jump_host_id = Some(jump_id.clone());
                }
            }
            _ => {
                report.warnings.push(format!(
                    "host '{alias}': jump host '{jump_alias}' was not found in the config or the host book — imported without a jump host"
                ));
            }
        }
    }

    Ok(report)
}

/// Best-effort local username for blocks that omit `User`.
fn whoami_hint() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "user".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_blocks_and_defaults() {
        let text = "\
Host bastion
  HostName jump.example.com
  User ec2-user
  Port 2222
  IdentityFile ~/.ssh/bastion.pem

Host *
  User defaultuser
  Port 22

Host inner
  HostName 10.0.0.5
  ProxyJump bastion

Host proxied
  HostName 10.0.0.9
  ProxyCommand ssh -W %h:%p bastion
";
        let (blocks, defaults) = parse_config(text);
        assert_eq!(defaults.user.as_deref(), Some("defaultuser"));
        let bastion = blocks.iter().find(|b| b.alias == "bastion").unwrap();
        assert_eq!(bastion.hostname.as_deref(), Some("jump.example.com"));
        assert_eq!(bastion.port, Some(2222));
        assert_eq!(bastion.identity_file.as_deref(), Some("~/.ssh/bastion.pem"));
        let inner = blocks.iter().find(|b| b.alias == "inner").unwrap();
        assert_eq!(inner.proxy_jump.as_deref(), Some("bastion"));
        let proxied = blocks.iter().find(|b| b.alias == "proxied").unwrap();
        assert!(proxied.proxy_command.is_some());
        // The wildcard block itself never becomes a host.
        assert!(blocks.iter().all(|b| b.alias != "*"));
    }

    #[test]
    fn wildcard_and_negated_patterns_are_skipped() {
        let text = "Host *.example.com\n  HostName x\n\nHost web-?\n  HostName y\n\nHost plain\n  HostName z\n";
        let (blocks, _) = parse_config(text);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].alias, "plain");
    }

    #[test]
    fn equals_form_and_comments_parse() {
        let text = "# comment\nHost eq\n  HostName=eq.example.com\n  Port=2200 # trailing\n";
        let (blocks, _) = parse_config(text);
        assert_eq!(blocks[0].hostname.as_deref(), Some("eq.example.com"));
    }
}
