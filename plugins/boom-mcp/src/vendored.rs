//! Vendored MCP servers: code Boom ships itself under
//! `thirdparty/<name>/` in the repo and provisions into
//! `$BOOM_HOME/thirdparty/<name>/` at connect time.
//!
//! A vendored server's payload (its `package.json`, lockfile,
//! license and built entry point) is embedded in this crate with
//! `include_bytes!`, so the exact bytes that were reviewed in the
//! repo are the bytes that run. Provisioning extracts that payload
//! and runs `npm ci` against the vendored lockfile to install the
//! pinned runtime dependencies; a marker file recording the
//! payload's tree hash (see [`tree_hash`]) makes later connects a
//! no-op until the shipped tree changes. The approval hash covers
//! the vendored tree (see `client::canonical_config_value`), so a
//! changed fork pauses the server for re-approval like a config
//! change.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use sha2::Digest;

use crate::client::McpServerConfig;
use crate::home::boom_home_dir;
use crate::node_runtime;
use crate::McpError;

/// One vendored MCP server: its payload files embedded from
/// `thirdparty/<name>/` in the repo.
pub struct VendoredServer {
    pub name: &'static str,
    pub version: &'static str,
    /// Entry point relative to the provisioned directory
    /// (e.g. `"dist/index.js"`).
    pub entry: &'static str,
    /// `(relative path, embedded bytes)` for every shipped file.
    /// Repo-only docs (`UPSTREAM.md`, `CHANGES.md`) are NOT part of
    /// the payload — they are not needed at runtime and do not
    /// belong in the provisioned tree or its hash.
    pub files: &'static [(&'static str, &'static [u8])],
}

static VENDORED_SERVERS: &[VendoredServer] = &[VendoredServer {
    name: "infisical",
    version: "0.1.0",
    entry: "dist/index.js",
    files: &[
        (
            "package.json",
            include_bytes!("../../../thirdparty/infisical/package.json"),
        ),
        (
            "npm-shrinkwrap.json",
            include_bytes!("../../../thirdparty/infisical/npm-shrinkwrap.json"),
        ),
        (
            "LICENSE",
            include_bytes!("../../../thirdparty/infisical/LICENSE"),
        ),
        (
            "dist/index.js",
            include_bytes!("../../../thirdparty/infisical/dist/index.js"),
        ),
    ],
}];

/// Look up a vendored server by name.
pub fn lookup(name: &str) -> Option<&'static VendoredServer> {
    VENDORED_SERVERS.iter().find(|s| s.name == name)
}

/// True when `name` is a vendored server.
pub fn is_vendored(name: &str) -> bool {
    lookup(name).is_some()
}

/// Entry point (relative to the provisioned directory) of a
/// vendored server.
pub fn entry_rel(name: &str) -> Option<&'static str> {
    lookup(name).map(|s| s.entry)
}

/// SHA-256 hex of a vendored server's whole payload tree: over
/// the files sorted by path, hashing for each file its path, a
/// NUL separator, its length as little-endian `u64`, and its
/// bytes. This is the value the approval hash binds (see
/// `client::canonical_config_value`), so any change to any
/// shipped file — content, length, or path — changes it.
pub fn tree_hash(name: &str) -> Option<String> {
    let srv = lookup(name)?;
    let mut files: Vec<&(&'static str, &'static [u8])> = srv.files.iter().collect();
    files.sort_by(|a, b| a.0.cmp(b.0));
    let mut hasher = sha2::Sha256::new();
    for (path, bytes) in files {
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    Some(format!("{:x}", hasher.finalize()))
}

/// Where a vendored server is provisioned:
/// `$BOOM_HOME/thirdparty/<name>/`.
pub fn provisioned_dir(name: &str) -> PathBuf {
    boom_home_dir().join("thirdparty").join(name)
}

/// Extract the embedded payload into `dest`, creating
/// subdirectories as needed.
fn extract_payload(srv: &VendoredServer, dest: &Path) -> Result<(), McpError> {
    for (rel, bytes) in srv.files {
        let path = dest.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, bytes)?;
    }
    Ok(())
}

const MARKER_FILE: &str = ".boom-vendored.json";

/// True when `dest` already holds exactly the payload `srv`
/// describes: the marker records the current tree hash, the
/// installed `node_modules` tree is present, and the entry file
/// exists.
fn is_provisioned(srv: &VendoredServer, dest: &Path, expected_hash: &str) -> bool {
    let marker = match std::fs::read_to_string(dest.join(MARKER_FILE)) {
        Ok(text) => match serde_json::from_str::<serde_json::Value>(&text) {
            Ok(v) => v,
            Err(_) => return false,
        },
        Err(_) => return false,
    };
    marker.get("tree_hash").and_then(serde_json::Value::as_str) == Some(expected_hash)
        && dest.join("node_modules").is_dir()
        && dest.join(srv.entry).is_file()
}

/// Serialize the provisioning slow path: two servers (or two
/// connects of the same server) must never extract / `npm ci`
/// into the same tree at once.
fn provision_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// Run `npm ci` in `dest` against the vendored lockfile, using the
/// bundled Node runtime when installed and `npm` from PATH
/// otherwise. Scripts are ignored and dev dependencies omitted:
/// the provisioned tree runs exactly the pinned runtime closure.
async fn run_npm_ci(dest: &Path) -> Result<(), McpError> {
    let (exe, prefix_args, path_env): (PathBuf, Vec<String>, Option<String>) =
        if let Some(node) = node_runtime::node_exe_path() {
            let cli = node_runtime::bundled_cli_js("npm").ok_or_else(|| {
                McpError::Other(
                    "bundled Node.js runtime is installed but its npm CLI was not found; \
                     reinstall Node.js from Settings → Tools → MCP"
                        .to_string(),
                )
            })?;
            let bin_dir = if cfg!(windows) {
                node_runtime::node_install_dir()
            } else {
                node_runtime::node_install_dir().join("bin")
            };
            let mut paths: Vec<PathBuf> = vec![bin_dir];
            if let Some(existing) = std::env::var_os("PATH") {
                if !existing.is_empty() {
                    paths.extend(std::env::split_paths(&existing));
                }
            }
            let joined = std::env::join_paths(&paths)
                .map(|s| s.to_string_lossy().into_owned())
                .ok();
            (node, vec![cli.to_string_lossy().to_string()], joined)
        } else if node_runtime::command_on_path("npm") {
            (PathBuf::from("npm"), Vec::new(), None)
        } else {
            return Err(McpError::Other(
                "MCP server needs Node.js, but no Node runtime is installed. \
                 Open Settings → Tools → MCP and click \"Install Node.js\" (one-time download), \
                 or install Node.js yourself."
                    .to_string(),
            ));
        };

    let mut cmd = tokio::process::Command::new(&exe);
    cmd.args(&prefix_args)
        .args([
            "ci",
            "--ignore-scripts",
            "--omit=dev",
            "--no-audit",
            "--no-fund",
            "--loglevel=error",
        ])
        .current_dir(dest);
    if let Some(path) = &path_env {
        cmd.env("PATH", path);
    }
    let output = match tokio::time::timeout(Duration::from_secs(300), cmd.output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return Err(McpError::Other(format!(
                "failed to run npm ci for vendored MCP server: {e}"
            )));
        }
        Err(_) => {
            return Err(McpError::Other(
                "npm ci for vendored MCP server timed out after 300 seconds".to_string(),
            ));
        }
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let trimmed = stderr.trim();
        // Short tail of stderr: the last 500 chars name the cause
        // (missing lockfile entry, registry failure, …) without
        // dumping the whole npm log into the error surface.
        let tail: String = {
            let chars: Vec<char> = trimmed.chars().collect();
            let start = chars.len().saturating_sub(500);
            chars[start..].iter().collect()
        };
        return Err(McpError::Other(format!(
            "npm ci for vendored MCP server failed ({}): {tail}",
            output.status
        )));
    }
    Ok(())
}

/// Ensure the vendored server `name` is provisioned in
/// `$BOOM_HOME/thirdparty/<name>/` and return that directory.
/// Fast path: an up-to-date provisioned tree is returned as-is.
/// Slow path (serialized): wipe, re-extract the embedded payload,
/// `npm ci`, and only then write the marker — a tree without a
/// marker is never trusted, so an interrupted provision is redone
/// from scratch on the next connect.
pub async fn ensure_provisioned(name: &str) -> Result<PathBuf, McpError> {
    let srv = lookup(name).ok_or_else(|| {
        McpError::Other(format!("unknown vendored MCP server '{name}'"))
    })?;
    let expected = tree_hash(name).expect("lookup succeeded, so tree_hash is Some");
    let dest = provisioned_dir(name);
    if is_provisioned(srv, &dest, &expected) {
        return Ok(dest);
    }
    let _guard = provision_lock().lock().await;
    // Re-check under the lock: another connect may have just
    // finished provisioning this same tree.
    if is_provisioned(srv, &dest, &expected) {
        return Ok(dest);
    }
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    extract_payload(srv, &dest)?;
    run_npm_ci(&dest).await?;
    // Marker LAST: it is the claim that extraction + npm ci both
    // completed for exactly this tree hash.
    let marker = serde_json::json!({ "tree_hash": expected }).to_string();
    std::fs::write(dest.join(MARKER_FILE), marker)?;
    Ok(dest)
}

/// Best-effort removal of a vendored server's provisioned tree
/// (used when the server is removed from the config).
pub fn remove_provisioned(name: &str) {
    let _ = std::fs::remove_dir_all(provisioned_dir(name));
}

/// Prepare a config for connecting: a non-vendored config is
/// returned unchanged; a vendored config is provisioned and its
/// first arg (the stored relative entry path) is replaced with
/// the absolute provisioned entry path. The stored config itself
/// is never mutated — its canonical form feeds the approval hash.
pub async fn prepare_config(cfg: &McpServerConfig) -> Result<McpServerConfig, McpError> {
    let Some(name) = cfg.vendored.as_deref() else {
        return Ok(cfg.clone());
    };
    let dest = ensure_provisioned(name).await?;
    let entry = entry_rel(name).ok_or_else(|| {
        McpError::Other(format!("unknown vendored MCP server '{name}'"))
    })?;
    let entry_abs = dest.join(entry).to_string_lossy().to_string();
    let mut out = cfg.clone();
    if out.args.is_empty() {
        out.args = vec![entry_abs];
    } else {
        out.args[0] = entry_abs;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_known_and_unknown() {
        let srv = lookup("infisical").expect("infisical is vendored");
        assert_eq!(srv.name, "infisical");
        assert_eq!(srv.version, "0.1.0");
        assert_eq!(srv.entry, "dist/index.js");
        assert_eq!(srv.files.len(), 4);
        assert!(is_vendored("infisical"));
        assert_eq!(entry_rel("infisical"), Some("dist/index.js"));

        assert!(lookup("nope").is_none());
        assert!(!is_vendored("nope"));
        assert_eq!(entry_rel("nope"), None);
        assert!(tree_hash("nope").is_none());
    }

    #[test]
    fn tree_hash_is_64_hex_and_stable() {
        let h1 = tree_hash("infisical").expect("hash for known server");
        assert_eq!(h1.len(), 64, "tree hash must be 64 hex chars: {h1}");
        assert!(
            h1.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
            "tree hash must be lowercase hex: {h1}"
        );
        let h2 = tree_hash("infisical").expect("hash for known server");
        assert_eq!(h1, h2, "tree hash must be stable across calls");
    }

    #[test]
    fn extract_payload_writes_all_files_exactly() {
        let srv = lookup("infisical").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("infisical");
        extract_payload(srv, &dest).expect("extract payload");
        assert_eq!(srv.files.len(), 4);
        for (rel, bytes) in srv.files {
            let written = std::fs::read(dest.join(rel))
                .unwrap_or_else(|e| panic!("extracted file {rel} must be readable: {e}"));
            assert_eq!(written.len(), bytes.len(), "length mismatch for {rel}");
            assert_eq!(written, *bytes, "contents mismatch for {rel}");
        }
    }

    #[tokio::test]
    async fn prepare_config_passes_non_vendored_through() {
        let cfg = McpServerConfig {
            command: "node".to_string(),
            args: vec!["srv.js".to_string()],
            ..Default::default()
        };
        assert!(cfg.vendored.is_none());
        let out = prepare_config(&cfg).await.expect("non-vendored prepares trivially");
        assert_eq!(
            serde_json::to_value(&out).unwrap(),
            serde_json::to_value(&cfg).unwrap(),
            "non-vendored config must come back equal"
        );
    }
}
