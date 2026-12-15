//! Portable `uv` runtime for Python-based MCP servers.
//!
//! The catalog's PyPI entries run through `uvx` (astral's Python
//! package runner). Dias ships no Python, and Node got a portable,
//! auto-provisioned runtime (see [`crate::node_runtime`]) while `uvx`
//! was left to whatever the user's machine happened to have — on a
//! typical Windows machine: nothing, so every PyPI catalog entry
//! failed to spawn with `failed to spawn 'uvx': No such file or
//! directory`. This module closes that gap by mirroring the Node
//! pattern exactly: download the pinned standalone uv build from
//! astral-sh/uv GitHub releases, verify it against the release's own
//! published `.sha256`, and install it under `$DIAS_HOME/bin/uv/`.
//! Provisioning runs automatically in the background at server
//! startup (see `McpManager::install_uv`), so PyPI-based MCP servers
//! work out of the box with no installer UI and no user action.

use std::path::{Path, PathBuf};

use crate::McpError;
use crate::home::dias_home_dir;

/// Pinned uv release. Bumping this is a deliberate, reviewed change:
/// the download below always verifies the archive against the
/// release's own published SHA256, so a pin bump needs no checksum
/// update here.
pub const UV_VERSION: &str = "0.13.8";

/// Install root: `$DIAS_HOME/bin/uv/` with the `uv` / `uvx`
/// binaries placed flat inside it.
pub fn uv_install_dir() -> PathBuf {
    dias_home_dir().join("bin").join("uv")
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

/// The provisioned `uvx` binary, when installed.
pub fn uvx_exe_path() -> Option<PathBuf> {
    let p = uv_install_dir().join(exe_name("uvx"));
    p.is_file().then_some(p)
}

/// The provisioned `uv` binary, when installed.
pub fn uv_exe_path() -> Option<PathBuf> {
    let p = uv_install_dir().join(exe_name("uv"));
    p.is_file().then_some(p)
}

/// astral-sh/uv release asset for this platform, if one exists.
fn platform_asset() -> Option<&'static str> {
    Some(match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => "uv-x86_64-pc-windows-msvc.zip",
        ("windows", "aarch64") => "uv-aarch64-pc-windows-msvc.zip",
        ("macos", "aarch64") => "uv-aarch64-apple-darwin.tar.gz",
        ("macos", "x86_64") => "uv-x86_64-apple-darwin.tar.gz",
        ("linux", "x86_64") => "uv-x86_64-unknown-linux-gnu.tar.gz",
        ("linux", "aarch64") => "uv-aarch64-unknown-linux-gnu.tar.gz",
        _ => return None,
    })
}

/// True when `command` names the `uvx` or `uv` executable (bare name,
/// `.exe` suffix, or a path ending in one of those).
pub fn is_uv_command(command: &str) -> bool {
    let base = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .trim()
        .to_ascii_lowercase();
    matches!(base.as_str(), "uvx" | "uvx.exe" | "uv" | "uv.exe")
}

/// Resolve a `uvx`/`uv` command: provisioned runtime first, then a
/// `uvx`/`uv` on PATH (returned untouched), else a friendly error
/// naming the cause and the fix — the same contract
/// [`crate::node_runtime::resolve_mcp_command`] gives Node tools.
pub fn resolve_uv_command(
    command: &str,
) -> Result<crate::node_runtime::ResolvedNodeCommand, McpError> {
    let base = command
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(command)
        .trim()
        .to_ascii_lowercase();
    let is_uvx = base.starts_with("uvx");
    // An explicit path to a real binary always wins (same respect
    // the passthrough gives any other command).
    if command.contains(['/', '\\']) && Path::new(command).is_file() {
        return Ok(crate::node_runtime::ResolvedNodeCommand {
            exe: PathBuf::from(command),
            prefix_args: Vec::new(),
            bin_dir: None,
        });
    }
    let bundled = if is_uvx { uvx_exe_path() } else { uv_exe_path() };
    // For `uvx`, a bundled dir that only carries `uv` does not help;
    // for `uv`, vice versa. Fall through to PATH in that case.
    if let Some(exe) = bundled {
        return Ok(crate::node_runtime::ResolvedNodeCommand {
            exe,
            prefix_args: Vec::new(),
            bin_dir: Some(uv_install_dir()),
        });
    }
    if crate::node_runtime::command_on_path(if is_uvx { "uvx" } else { "uv" }) {
        return Ok(crate::node_runtime::ResolvedNodeCommand {
            exe: PathBuf::from(command),
            prefix_args: Vec::new(),
            bin_dir: None,
        });
    }
    Err(McpError::Other(format!(
        "MCP server needs uv (the Python package runner), but no uv runtime is \
         available. Dias downloads uv automatically in the background at \
         startup — if this message persists, check your internet connection \
         and restart Dias, or install uv yourself from https://astral.sh/uv \
         and restart. (missing command: '{command}')"
    )))
}

/// State of the background uv installer (held by the MCP manager;
/// `installing` guards against double installs).
#[derive(Clone, Debug, Default)]
pub struct UvInstallState {
    pub installing: bool,
}

/// Parse the expected digest out of a release `.sha256` file, whose
/// body is `<hex>  <asset-name>` (a bare hex digest also parses).
fn parse_sha256_file(body: &str) -> Option<String> {
    let token = body.split_whitespace().next()?;
    let token = token.to_ascii_lowercase();
    (token.len() == 64 && token.chars().all(|c| c.is_ascii_hexdigit())).then_some(token)
}

/// Download + verify + extract the pinned standalone uv build.
/// Progress (0–100) is reported through `on_progress`.
pub async fn install_uv_runtime(
    on_progress: impl Fn(f32) + Send + Sync + 'static,
) -> Result<PathBuf, McpError> {
    let asset = platform_asset().ok_or_else(|| {
        McpError::Other(format!(
            "no portable uv {UV_VERSION} build for this platform ({} {})",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;
    let base_url =
        format!("https://github.com/astral-sh/uv/releases/download/{UV_VERSION}");
    let url = format!("{base_url}/{asset}");

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| McpError::Other(format!("failed to build http client: {e}")))?;

    // 1. Download the archive (streaming, with progress), hashing as
    // it lands.
    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| McpError::Other(format!("failed to download uv: {e}")))?;
    if !resp.status().is_success() {
        return Err(McpError::Other(format!(
            "failed to download uv: http {}",
            resp.status()
        )));
    }
    let total = resp.content_length().unwrap_or(0);
    let dir = uv_install_dir();
    std::fs::create_dir_all(dir.join("tmp"))
        .map_err(|e| McpError::Other(format!("failed to create install dir: {e}")))?;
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

    // 2. Verify SHA256 against the release's published `.sha256`.
    on_progress(72.0);
    let sums = client
        .get(format!("{url}.sha256"))
        .send()
        .await
        .map_err(|e| McpError::Other(format!("failed to fetch uv checksum: {e}")))?
        .text()
        .await
        .map_err(|e| McpError::Other(format!("failed to read uv checksum: {e}")))?;
    let expected = parse_sha256_file(&sums).ok_or_else(|| {
        McpError::Other(format!("no checksum found for {asset} in its .sha256 file"))
    })?;
    if digest != expected {
        let _ = std::fs::remove_file(&archive_path);
        return Err(McpError::Other(
            "downloaded uv failed SHA256 verification — deleted, please retry"
                .to_string(),
        ));
    }

    // 3. Extract (blocking), then place the binaries flat in the
    // install dir.
    on_progress(78.0);
    let extract_root = dir.join("tmp").join("extract");
    let archive = archive_path.clone();
    let dest = extract_root.clone();
    let install_dir = dir.clone();
    tokio::task::spawn_blocking(move || {
        extract_and_place(&archive, &dest, &install_dir)
    })
    .await
    .map_err(|e| McpError::Other(format!("extraction task failed: {e}")))??;
    let _ = std::fs::remove_file(&archive_path);
    let _ = std::fs::remove_dir_all(dir.join("tmp"));

    on_progress(100.0);
    uvx_exe_path().ok_or_else(|| {
        McpError::Other("extraction finished but uvx binary not found".to_string())
    })?;
    Ok(dir)
}

/// Extract `archive` into `extract_root`, then find the `uv` / `uvx`
/// binaries inside it (the tarballs nest them under a
/// `uv-<target>/` directory; the zips carry them at the root) and
/// copy them flat into `install_dir`, marked executable on unix.
fn extract_and_place(
    archive: &Path,
    extract_root: &Path,
    install_dir: &Path,
) -> Result<(), McpError> {
    let _ = std::fs::remove_dir_all(extract_root);
    std::fs::create_dir_all(extract_root)
        .map_err(|e| McpError::Other(format!("failed to create extract dir: {e}")))?;
    let name = archive.to_string_lossy().to_ascii_lowercase();
    if name.ends_with(".zip") {
        let file = std::fs::File::open(archive)
            .map_err(|e| McpError::Other(format!("failed to open archive: {e}")))?;
        let mut zip = zip::ZipArchive::new(file)
            .map_err(|e| McpError::Other(format!("failed to read archive: {e}")))?;
        zip.extract(extract_root)
            .map_err(|e| McpError::Other(format!("failed to extract archive: {e}")))?;
    } else {
        let file = std::fs::File::open(archive)
            .map_err(|e| McpError::Other(format!("failed to open archive: {e}")))?;
        let gz = flate2::read::GzDecoder::new(file);
        let mut tar = tar::Archive::new(gz);
        tar.unpack(extract_root)
            .map_err(|e| McpError::Other(format!("failed to extract archive: {e}")))?;
    }
    place_binaries(extract_root, install_dir)
}

/// Copy every `uv` / `uvx` binary found under `extract_root`
/// (recursively) flat into `install_dir`.
fn place_binaries(extract_root: &Path, install_dir: &Path) -> Result<(), McpError> {
    std::fs::create_dir_all(install_dir)
        .map_err(|e| McpError::Other(format!("failed to create install dir: {e}")))?;
    let mut placed = 0usize;
    let mut stack = vec![extract_root.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if matches!(fname.as_str(), "uv" | "uv.exe" | "uvx" | "uvx.exe" | "uvw.exe")
            {
                let target = install_dir.join(entry.file_name());
                std::fs::copy(&path, &target).map_err(|e| {
                    McpError::Other(format!("failed to install uv binary: {e}"))
                })?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &target,
                        std::fs::Permissions::from_mode(0o755),
                    );
                }
                placed += 1;
            }
        }
    }
    if placed == 0 {
        return Err(McpError::Other(
            "uv archive contained no uv/uvx binaries".to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_asset_known() {
        let asset = platform_asset();
        if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
            assert_eq!(asset, Some("uv-x86_64-pc-windows-msvc.zip"));
        } else if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
            assert_eq!(asset, Some("uv-x86_64-unknown-linux-gnu.tar.gz"));
        } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
            assert_eq!(asset, Some("uv-aarch64-apple-darwin.tar.gz"));
        }
    }

    #[test]
    fn sha256_file_parses() {
        let hex = "a".repeat(64);
        assert_eq!(parse_sha256_file(&format!("{hex}  uv-x.tar.gz\n")), Some(hex.clone()));
        assert_eq!(parse_sha256_file(&hex), Some(hex));
        assert_eq!(parse_sha256_file("not-a-checksum"), None);
        assert_eq!(parse_sha256_file(""), None);
    }

    #[test]
    fn is_uv_command_matches() {
        assert!(is_uv_command("uvx"));
        assert!(is_uv_command("uv"));
        assert!(is_uv_command("UVX.EXE"));
        assert!(is_uv_command("/usr/local/bin/uvx"));
        assert!(is_uv_command(r"C:\tools\uv.exe"));
        assert!(!is_uv_command("npx"));
        assert!(!is_uv_command("uvicorn"));
        assert!(!is_uv_command("/usr/bin/python3"));
    }

    #[test]
    fn place_binaries_finds_nested_layout() {
        // Tarballs nest the binaries under uv-<target>/.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("extract");
        let nested = root.join("uv-x86_64-unknown-linux-gnu");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::write(nested.join("uv"), b"fake-uv").unwrap();
        std::fs::write(nested.join("uvx"), b"fake-uvx").unwrap();
        std::fs::write(nested.join("README"), b"ignored").unwrap();
        let install = dir.path().join("install");
        place_binaries(&root, &install).unwrap();
        assert_eq!(std::fs::read(install.join("uv")).unwrap(), b"fake-uv");
        assert_eq!(std::fs::read(install.join("uvx")).unwrap(), b"fake-uvx");
        assert!(!install.join("README").exists());
    }

    #[test]
    fn place_binaries_errors_when_empty() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("extract");
        std::fs::create_dir_all(&root).unwrap();
        let install = dir.path().join("install");
        assert!(place_binaries(&root, &install).is_err());
    }

    /// Real end-to-end: download uv from GitHub releases, verify
    /// SHA256, extract, and run `uvx --version`. ~17MB download; run
    /// explicitly with `cargo test -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn real_uv_download_and_run() {
        if uvx_exe_path().is_none() {
            install_uv_runtime(|_| {}).await.expect("uv download+install");
        }
        let uvx = uvx_exe_path().expect("uvx binary exists");
        let out = tokio::process::Command::new(&uvx)
            .arg("--version")
            .output()
            .await
            .expect("run uvx --version");
        assert!(out.status.success());
        let ver = String::from_utf8_lossy(&out.stdout);
        assert!(
            ver.contains(UV_VERSION),
            "expected uv {UV_VERSION}, got {ver}"
        );
    }
}
