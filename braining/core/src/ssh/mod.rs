//! First-class SSH for Dias: an in-process client (russh), a host
//! book with credentials in the core secret store, staged connection
//! diagnostics, `~/.ssh/config` import, and bot tools
//! (`ssh_exec` / `ssh_upload` / `ssh_download`).
//!
//! Design rules (owner's product constraints):
//! - **No system ssh binary anywhere on the primary path** — end
//!   users on Windows must need nothing installed.
//! - **Credentials never leave the secret store**: host records, API
//!   responses, logs and bot prompts carry only refs + fingerprints.
//! - **Per-bot isolation**: a bot can only use hosts listed in its
//!   `ssh_host_ids`; the no-bot owner context (main chat) may use any
//!   book-enabled host.
//! - **Host-key trust is an owner decision** made in the Connections
//!   UI (TOFU + explicit trust-new-key), never a chat approval card —
//!   the payments-only approval policy has no SSH card.

pub mod client;
pub mod config_import;
pub mod diag;
pub mod errors;
pub mod hosts;

pub use client::{service, SshService};
pub use diag::{diagnose, DiagReport};
pub use errors::{SshError, SshErrorKind, SshStage};
pub use hosts::{SshAuthKind, SshHost, SshShell};

use crate::connectors::secret_store;
use crate::storage::server_storage::SqliteStorage;
use crate::storage::Storage;

/// Secret-store service name for all SSH credentials.
pub const SECRET_SERVICE: &str = "ssh";

/// Store a host's primary credential (private-key PEM or password).
pub fn store_host_secret(host_id: &str, secret: &str) -> Result<(), SshError> {
    secret_store::store_secret(SECRET_SERVICE, &hosts::secret_account(host_id), secret).map_err(
        |e| {
            SshError::new(
                SshStage::Lookup,
                SshErrorKind::LocalIo,
                format!("cannot store the credential: {e}"),
            )
        },
    )
}

/// Store (or clear, on `None`/empty) a host's key passphrase.
pub fn store_host_passphrase(host_id: &str, passphrase: Option<&str>) -> Result<(), SshError> {
    let account = hosts::passphrase_account(host_id);
    match passphrase {
        Some(p) if !p.is_empty() => {
            secret_store::store_secret(SECRET_SERVICE, &account, p).map_err(|e| {
                SshError::new(
                    SshStage::Lookup,
                    SshErrorKind::LocalIo,
                    format!("cannot store the passphrase: {e}"),
                )
            })
        }
        _ => {
            let _ = secret_store::delete_secret(SECRET_SERVICE, &account);
            Ok(())
        }
    }
}

/// Delete every credential a host owns (host deletion path).
pub fn delete_host_secrets(host_id: &str) {
    let _ = secret_store::delete_secret(SECRET_SERVICE, &hosts::secret_account(host_id));
    let _ = secret_store::delete_secret(SECRET_SERVICE, &hosts::passphrase_account(host_id));
}

/// Resolve a host reference (id or label) AND authorize it for the
/// calling context:
/// - `bot_id: Some(id)` — the calling bot's `ssh_host_ids` is the
///   allowlist; anything else is a clean `host_not_enabled_for_bot`.
/// - `bot_id: None` — the owner-driven no-bot context (main chat,
///   `/api/tools/run`): any book-enabled host may be used.
///
/// A disabled or unknown host fails the same way for both contexts.
pub fn authorize_host(
    storage: &Storage,
    host_ref: &str,
    bot_id: Option<&str>,
) -> Result<SshHost, SshError> {
    let host = hosts::find_host(storage, host_ref).ok_or_else(|| {
        SshError::new(
            SshStage::Lookup,
            SshErrorKind::HostNotFound,
            format!(
                "no SSH host '{host_ref}' in the host book — add it on the Connections screen first"
            ),
        )
    })?;
    if !host.enabled {
        return Err(SshError::new(
            SshStage::Lookup,
            SshErrorKind::HostDisabled,
            format!("SSH host '{}' is disabled in the host book", host.label),
        ));
    }
    if let Some(bot_id) = bot_id {
        let api = SqliteStorage::open_default().map_err(|e| {
            SshError::new(
                SshStage::Lookup,
                SshErrorKind::LocalIo,
                format!("cannot open the bot store: {e}"),
            )
        })?;
        use crate::server::state::Storage as ApiStorage;
        let bot = api.get_bot(bot_id).ok_or_else(|| {
            SshError::new(
                SshStage::Lookup,
                SshErrorKind::HostNotEnabledForBot,
                format!("the calling bot '{bot_id}' no longer exists"),
            )
        })?;
        if !bot.ssh_host_ids.iter().any(|id| id == &host.id) {
            return Err(SshError::new(
                SshStage::Lookup,
                SshErrorKind::HostNotEnabledForBot,
                format!(
                    "SSH host '{}' is not enabled for this bot — the owner can enable it in the bot's panel",
                    host.label
                ),
            ));
        }
    }
    Ok(host)
}
