//! Portable Node.js runtime for MCP servers (lazy-downloaded).
//!
//! Most MCP servers ship as npm packages run via `npx`. Requiring every
//! user to install Node.js by hand is friction we remove: from
//! Settings → Tools → MCP the user clicks once, and Dias downloads the
//! official portable Node.js build for this platform into
//! `$DIAS_HOME/bin/node/` — pinned version, SHA256-verified against
//! nodejs.org's published SHASUMS. Afterwards MCP server commands
//! `node` / `npx` / `npm` are transparently rewritten to the bundled
//! runtime, so `npx -y <mcp-server>` configs work with zero setup.

use std::path::PathBuf;

use crate::McpError;
use crate::home::dias_home_dir;

/// Pinned Node.js LTS (checked 2026-10-19: latest LTS "Krypton").
pub const NODE_VERSION: &str = "v24.22.0";

/// Where the portable runtime lives: `$DIAS_HOME/bin/node/`
/// (extracted with the top-level `node-vX-.../` dir stripped, so
/// `<dir>/bin/node` / `<dir>/node.exe` exists directly).
pub fn node_install_dir() -> PathBuf {
    dias_home_dir().join("bin").join("node")
}

fn platform_asset() -> Option<&'static str> {
    let v = NODE_VERSION;
    let asset = if cfg!(target_os = "windows") {
        if cfg!(target_arch = "x86_64") {
            format!("node-{v}-win-x64.zip")
        } else {
            return None;
        }
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            format!("node-{v}-darwin-arm64.tar.gz")
        } else if cfg!(target_arch = "x86_64") {
            format!("node-{v}-darwin-x64.tar.gz")
        } else {
            return None;
        }
    } else if cfg!(target_os = "linux") {
        if cfg!(target_arch = "x86_64") {
            format!("node-{v}-linux-x64.tar.gz")
        } else if cfg!(target_arch = "aarch64") {
            format!("node-{v}-linux-arm64.tar.gz")
        } else {
            return None;
        }
    } else {
        return None;
    };
    // Leak is fine: process-lifetime constant.
    Some(Box::leak(asset.into_boxed_str()) as &'static str)
}

/// Absolute path of the bundled `node` binary, if installed.
pub fn node_exe_path() -> Option<PathBuf> {
    let dir = node_install_dir();
    let exe = if cfg!(windows) {
        dir.join("node.exe")
    } else {
        dir.join("bin").join("node")
    };
    exe.is_file().then_some(exe)
}

/// The bundled `npx`/`npm` CLIs are JS files run through the bundled node
/// (avoids `.cmd`/`shell-script` launcher quirks across platforms).
pub(crate) fn bundled_cli_js(name: &str) -> Option<PathBuf> {
    let dir = node_install_dir();
    let js = if cfg!(windows) {
        dir.join("node_modules")
            .join("npm")
            .join("bin")
            .join(format!("{name}-cli.js"))
    } else {
        dir.join("lib")
            .join("node_modules")
            .join("npm")
            .join("bin")
            .join(format!("{name}-cli.js"))
    };
    js.is_file().then_some(js)
}

/// A resolved command: what to actually spawn.
pub struct ResolvedNodeCommand {
    /// Executable to spawn.
    pub exe: PathBuf,
    /// Args prepended before the user's args (e.g. npx-cli.js for npx).
    pub prefix_args: Vec<String>,
    /// Dir to prepend to the child's PATH (bundled bin dir).
    pub bin_dir: Option<PathBuf>,
}

/// Resolve an MCP server `command`.
///
/// Bare `node` / `npx` / `npm` prefer the bundled runtime when installed,
/// else fall back to PATH. Anything else (absolute/relative paths, other
/// binaries like `uvx` or `python3`) passes through untouched.
pub fn resolve_mcp_command(command: &str) -> Result<ResolvedNodeCommand, McpError> {
    let stem = command.trim();
    let is_bare = !stem.contains('/') && !stem.contains('\\');
    let lower = stem.to_ascii_lowercase();
    // Strip `.exe`/`.cmd` for the comparison; keep the original for PATH.
    let base = lower
        .trim_end_matches(".exe")
        .trim_end_matches(".cmd")
        .trim_end_matches(".bat");
    let is_node_tool = is_bare && matches!(base, "node" | "npx" | "npm");

    if is_node_tool {
        if let Some(node_exe) = node_exe_path() {
            let bin_dir = if cfg!(windows) {
                node_install_dir()
            } else {
                node_install_dir().join("bin")
            };
            let prefix_args = match base {
                "npx" => bundled_cli_js("npx")
                    .map(|p| vec![p.to_string_lossy().to_string()])
                    .unwrap_or_default(),
                "npm" => bundled_cli_js("npm")
                    .map(|p| vec![p.to_string_lossy().to_string()])
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            return Ok(ResolvedNodeCommand {
                exe: node_exe,
                prefix_args,
                bin_dir: Some(bin_dir),
            });
        }
        // No bundled runtime: is it on PATH?
        if command_on_path(stem) {
            return Ok(ResolvedNodeCommand {
                exe: PathBuf::from(stem),
                prefix_args: Vec::new(),
                bin_dir: None,
            });
        }
        return Err(McpError::Other(
            "MCP server needs Node.js, but no Node runtime is installed. \
             Open Settings → Tools → MCP and click \"Install Node.js\" (one-time download), \
             or install Node.js yourself."
                .to_string(),
        ));
    }

    // Python-based servers run through `uvx`/`uv`, which get the
    // same treatment from the uv runtime: provisioned copy first,
    // then PATH, else a friendly error (never a bare spawn ENOENT).
    if crate::uv_runtime::is_uv_command(stem) {
        return crate::uv_runtime::resolve_uv_command(stem);
    }

    Ok(ResolvedNodeCommand {
        exe: PathBuf::from(stem),
        prefix_args: Vec::new(),
        bin_dir: None,
    })
}

pub(crate) fn command_on_path(cmd: &str) -> bool {
    std::env::var_os("PATH").map_or(false, |paths| {
        std::env::split_paths(&paths).any(|dir| {
            let p = dir.join(cmd);
            p.is_file()
                || {
                    #[cfg(windows)]
                    {
                        dir.join(format!("{cmd}.exe")).is_file()
                            || dir.join(format!("{cmd}.cmd")).is_file()
                    }
                    #[cfg(not(windows))]
                    {
                        false
                    }
                }
        })
    })
}

/// Guards against duplicate background installs of the portable
/// Node.js runtime (provisioned automatically at server startup).
#[derive(Clone, Debug, Default)]
pub struct NodeInstallState {
    pub installing: bool,
}

/// Download + verify + extract the portable Node.js build.
/// Progress (0–100) is reported through `on_progress`.
pub async fn install_node_runtime(
    on_progress: impl Fn(f32) + Send + Sync + 'static,
) -> Result<PathBuf, McpError> {
    let asset = platform_asset().ok_or_else(|| {
        McpError::Other(format!(
            "no portable Node.js {} build for this platform ({} {})",
            NODE_VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let base_url = format!("https://nodejs.org/dist/{NODE_VERSION}");
    let url = format!("{base_url}/{asset}");

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| McpError::Other(format!("failed to build http client: {e}")))?;

    // 1. Download the archive (streaming, with progress).
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| McpError::Other(format!("failed to download Node.js: {e}")))?;
    if !resp.status().is_success() {
        return Err(McpError::Other(format!(
            "failed to download Node.js: http {}",
            resp.status()
        )));
    }
    let total = resp.content_length().unwrap_or(0);
    let dir = node_install_dir();
    std::fs::create_dir_all(dir.join("tmp")).map_err(|e| {
        McpError::Other(format!("failed to create install dir: {e}"))
    })?;
    let archive_path = dir.join("tmp").join(asset);
    let mut file = std::fs::File::create(&archive_path)
        .map_err(|e| McpError::Other(format!("failed to create temp file: {e}")))?;
    let mut downloaded: u64 = 0;
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest;
    use std::io::Write;
    let mut stream = resp.bytes_stream();
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| McpError::Other(format!("download failed: {e}")))?;
        hasher.update(&chunk);
        file.write_all(&chunk)
            .map_err(|e| McpError::Other(format!("failed to write temp file: {e}")))?;
        downloaded += chunk.len() as u64;
        if total > 0 {
            on_progress((downloaded as f32 / total as f32) * 70.0);
        }
    }
    drop(file);
    let digest = format!("{:x}", hasher.finalize());

    // 2. Verify SHA256 against nodejs.org's published SHASUMS.
    on_progress(72.0);
    let shasums_url = format!("{base_url}/SHASUMS256.txt");
    let shasums = client
        .get(&shasums_url)
        .send()
        .await
        .map_err(|e| McpError::Other(format!("failed to fetch SHASUMS: {e}")))?
        .text()
        .await
        .map_err(|e| McpError::Other(format!("failed to read SHASUMS: {e}")))?;
    let expected = shasums
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?;
            (name == asset).then_some(hash)
        })
        .ok_or_else(|| {
            McpError::Other(format!("no checksum found for {asset} in SHASUMS256.txt"))
        })?;
    if digest != expected {
        let _ = std::fs::remove_file(&archive_path);
        return Err(McpError::Other(
            "downloaded Node.js failed SHA256 verification — deleted, please retry".to_string(),
        ));
    }

    // 3. Extract (blocking — run on a worker thread), stripping the
    // top-level `node-v.../` directory.
    on_progress(78.0);
    let extract_dir = dir.clone();
    let archive = archive_path.clone();
    let is_zip = asset.ends_with(".zip");
    tokio::task::spawn_blocking(move || extract_archive(&archive, &extract_dir, is_zip))
        .await
        .map_err(|e| McpError::Other(format!("extraction task failed: {e}")))??;
    let _ = std::fs::remove_file(&archive_path);
    // Best-effort cleanup of the tmp dir.
    let _ = std::fs::remove_dir(dir.join("tmp"));

    on_progress(100.0);
    // Sanity: the node binary must exist now.
    node_exe_path().ok_or_else(|| {
        McpError::Other("extraction finished but node binary not found".to_string())
    })?;
    Ok(dir)
}

fn extract_archive(archive: &std::path::Path, dest: &std::path::Path, is_zip: bool) -> Result<(), McpError> {
    if is_zip {
        let file = std::fs::File::open(archive)
            .map_err(|e| McpError::Other(format!("failed to open archive: {e}")))?;
        let mut zip = zip::ZipArchive::new(file)
            .map_err(|e| McpError::Other(format!("failed to read zip: {e}")))?;
        for i in 0..zip.len() {
            let mut entry = zip
                .by_index(i)
                .map_err(|e| McpError::Other(format!("failed to read zip entry: {e}")))?;
            let name = entry.name().to_string();
            // Strip the top-level `node-v.../` directory.
            let stripped = match name.split_once('/') {
                Some((_, rest)) => rest,
                None => continue,
            };
            if stripped.is_empty() {
                continue;
            }
            let out = dest.join(stripped);
            if entry.is_dir() {
                std::fs::create_dir_all(&out)
                    .map_err(|e| McpError::Other(format!("failed to create dir: {e}")))?;
            } else {
                if let Some(parent) = out.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| McpError::Other(format!("failed to create dir: {e}")))?;
                }
                let mut out_file = std::fs::File::create(&out)
                    .map_err(|e| McpError::Other(format!("failed to create file: {e}")))?;
                std::io::copy(&mut entry, &mut out_file)
                    .map_err(|e| McpError::Other(format!("failed to extract file: {e}")))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    if let Some(mode) = entry.unix_mode() {
                        let _ = std::fs::set_permissions(
                            &out,
                            std::fs::Permissions::from_mode(mode),
                        );
                    }
                }
            }
        }
        Ok(())
    } else {
        // .tar.gz
        let file = std::fs::File::open(archive)
            .map_err(|e| McpError::Other(format!("failed to open archive: {e}")))?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut tar = tar::Archive::new(gz);
        let entries = tar
            .entries()
            .map_err(|e| McpError::Other(format!("failed to read tar: {e}")))?;
        for entry in entries {
            let mut entry =
                entry.map_err(|e| McpError::Other(format!("failed to read tar entry: {e}")))?;
            let path = entry
                .path()
                .map_err(|e| McpError::Other(format!("bad tar path: {e}")))?
                .to_path_buf();
            // Strip the top-level `node-v.../` directory.
            let mut comps = path.components();
            if comps.next().is_none() {
                continue;
            }
            let stripped: std::path::PathBuf = comps.collect();
            if stripped.as_os_str().is_empty() {
                continue;
            }
            let out = dest.join(&stripped);
            // Guard against path traversal (`../`) in the archive.
            if !out.starts_with(dest) {
                continue;
            }
            entry
                .unpack(&out)
                .map_err(|e| McpError::Other(format!("failed to unpack: {e}")))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_asset_known() {
        // This machine's platform must have an asset (CI/dev machines do).
        // Unknown platforms get None instead of a wrong URL.
        let asset = platform_asset();
        if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
            assert!(asset.unwrap().ends_with(".zip"));
        } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
            assert!(asset.unwrap().ends_with(".tar.gz"));
        } else if cfg!(target_os = "macos") {
            assert!(asset.unwrap().ends_with(".tar.gz"));
        }
    }

    #[test]
    fn resolve_passthrough_for_other_commands() {
        // `uvx` is NOT a passthrough any more — it resolves through
        // the uv runtime (covered by uv_runtime's own tests). A
        // neutral command still passes through untouched.
        let r = resolve_mcp_command("python3").unwrap();
        assert_eq!(r.exe, PathBuf::from("python3"));
        assert!(r.prefix_args.is_empty());
        let r = resolve_mcp_command("/usr/local/bin/my-server").unwrap();
        assert_eq!(r.exe, PathBuf::from("/usr/local/bin/my-server"));
    }

    /// Real end-to-end: download Node.js from nodejs.org, verify SHA256,
    /// extract, and run `node --version`. ~30MB download; run explicitly
    /// with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn real_node_download_and_run() {
        // Skip if already installed (idempotent).
        if node_exe_path().is_none() {
            install_node_runtime(|_| {})
                .await
                .expect("node download+install");
        }
        let node = node_exe_path().expect("node binary exists");
        let out = tokio::process::Command::new(&node)
            .arg("--version")
            .output()
            .await
            .expect("run node --version");
        assert!(out.status.success());
        let ver = String::from_utf8_lossy(&out.stdout);
        assert!(
            ver.trim() == NODE_VERSION,
            "expected {NODE_VERSION}, got {ver}"
        );
    }

    #[test]
    fn zip_extraction_strips_top_level() {
        // Build a tiny zip in memory with a top-level dir, extract it.
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("test.zip");
        {
            let file = std::fs::File::create(&zip_path).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file(
                "node-vX/bin/node",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            use std::io::Write;
            zip.write_all(b"fake-node").unwrap();
            zip.finish().unwrap();
        }
        let dest = dir.path().join("out");
        std::fs::create_dir_all(&dest).unwrap();
        extract_archive(&zip_path, &dest, true).unwrap();
        assert_eq!(
            std::fs::read(dest.join("bin").join("node")).unwrap(),
            b"fake-node"
        );
        assert!(!dest.join("node-vX").exists());
    }
}
