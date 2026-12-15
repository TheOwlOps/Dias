use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager, RunEvent, State};

// ---------------------------------------------------------------------------
// Backend: dias-core in-process server
//
// The backend is the Rust `dias-core` crate, served in-process via
// `dias_core::server::spawn_server` in a background tokio task. There is no sidecar binary and no Python process
// anymore: the server lives and dies with the app, so the whole
// spawn/wait/kill/reap/port-adoption machinery of the old sidecar design is
// gone — only port-adoption (an *external* backend already listening) and
// squat detection survive, because the port is still shared with the outside
// world.
//
// `braining/dias-core` is the only backend now: the Python agent gateway has
// been removed from the repo. Mobile (Kotlin) is UI-only for the moment;
// its backend will be built later.
// ---------------------------------------------------------------------------

/// Port the backend API listens on, resolved from `DIAS_API_PORT` (default
/// 18080) — mirrors `dias_core::server::resolve_port`.
fn backend_port() -> u16 {
    dias_core::server::resolve_port()
}

/// Handle to the running backend: either the in-process dias-core server, or
/// a backend this app instance did not start but found already listening.
enum BackendChild {
    /// In-process Rust core server (dias-core), running as a background
    /// tokio task inside this process. Dropping the handle (via
    /// `ServerHandle::shutdown`) stops the server and releases the port.
    RustCore {
        handle: dias_core::server::ServerHandle,
    },
    /// A healthy Dias backend already listening on the backend port that this
    /// app instance did not start (e.g. left over from a crashed session, or
    /// started manually). Tracked so `start_backend` stays a no-op, but never
    /// shut down by us.
    External,
}

/// Bounded ring buffer of the backend's most recent log lines.
///
/// dias-core logs to stderr, which is invisible in a GUI app, so the Tauri
/// side records the server lifecycle events (bind, startup failure,
/// shutdown) here. A failed startup can then report *why* it failed instead
/// of a bare "did not start". The server's own request log remains available
/// at runtime via `GET /api/logs`.
#[derive(Clone, Default)]
struct StderrBuffer(Arc<Mutex<VecDeque<String>>>);

impl StderrBuffer {
    const CAPACITY: usize = 20;

    fn push(&self, line: &str) {
        let line = line.trim_end();
        if line.is_empty() {
            return;
        }
        if let Ok(mut queue) = self.0.lock() {
            if queue.len() >= Self::CAPACITY {
                queue.pop_front();
            }
            queue.push_back(line.to_string());
        }
    }

    fn tail(&self) -> String {
        match self.0.lock() {
            Ok(queue) if !queue.is_empty() => {
                queue.iter().cloned().collect::<Vec<_>>().join("\n")
            }
            _ => "(no backend log captured)".to_string(),
        }
    }
}

/// Address of the backend HTTP API.
fn backend_addr(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// True if *something* is already listening on the backend port.
fn tcp_port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&backend_addr(port), Duration::from_millis(300)).is_ok()
}

/// True if the listener on the backend port answers like a Dias backend
/// (`GET /api/health` -> 200 with a `"status"` field). Used to distinguish
/// "a Dias backend is already up (possibly from another instance)" from
/// "some unrelated process squats on the port".
fn backend_health_ok(port: u16) -> bool {
    let mut stream = match TcpStream::connect_timeout(&backend_addr(port), Duration::from_millis(500))
    {
        Ok(s) => s,
        Err(_) => return false,
    };
    if stream
        .set_read_timeout(Some(Duration::from_millis(800)))
        .is_err()
    {
        return false;
    }
    // Port-inclusive Host (BBP §9.2 step zero): the bridge's Host guard
    // requires `127.0.0.1:<port>` exactly, and port-inclusive is correct
    // HTTP for the backend probe too (the core server has no Host guard).
    let req = format!(
        "GET /api/health HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut chunk = [0u8; 4096];
    let n = match stream.read(&mut chunk) {
        Ok(n) => n,
        Err(_) => return false,
    };
    let text = String::from_utf8_lossy(&chunk[..n]);
    (text.starts_with("HTTP/1.0 200") || text.starts_with("HTTP/1.1 200"))
        && text.contains("\"status\"")
}

/// Fetch a JSON body from a loopback HTTP endpoint over a raw TCP socket.
/// Returns the parsed JSON on HTTP 200, `None` otherwise. The backend and
/// the Zalo bridge are both stdlib HTTP servers on 127.0.0.1, so a tiny
/// hand-rolled client avoids pulling an HTTP client crate into the Tauri app.
fn fetch_loopback_json(port: u16, path: &str) -> Option<serde_json::Value> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(500)).ok()?;
    stream.set_read_timeout(Some(Duration::from_millis(800))).ok()?;
    // Port-inclusive Host (BBP §9.2 step zero): the Zalo bridge's Host
    // guard 403s a port-less `Host: 127.0.0.1`, which made
    // `zalo_bridge_identity_ok` fail against a genuine bridge.
    let req = format!(
        "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    if !(text.starts_with("HTTP/1.0 200") || text.starts_with("HTTP/1.1 200")) {
        return None;
    }
    let body = text.split("\r\n\r\n").nth(1)?;
    serde_json::from_str(body.trim()).ok()
}

/// Read the expected per-boot identity a real Dias backend writes to
/// `$DIAS_HOME/.backend_id` (0600) at startup.
fn expected_backend_id() -> Option<String> {
    std::fs::read_to_string(dias_home_dir().join(".backend_id"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// True if the listener on the backend port is a genuine Dias backend **we**
/// trust: it answers `/api/health` with 200 + `"status": "ok"` **and** its
/// `instance_id` matches `$DIAS_HOME/.backend_id`, the per-boot random id the
/// backend wrote at startup. An unrelated process squatting on the port
/// cannot know that id, so it is never adopted — the app errors instead of
/// handing the squatter all backend traffic.
fn backend_identity_ok(port: u16) -> bool {
    let expected = match expected_backend_id() {
        Some(id) => id,
        None => return false,
    };
    let body = match fetch_loopback_json(port, "/api/health") {
        Some(b) => b,
        None => return false,
    };
    body.get("status").and_then(|s| s.as_str()) == Some("ok")
        && body.get("instance_id").and_then(|s| s.as_str()) == Some(expected.as_str())
}

/// True if the listener on the bridge port is a genuine Dias Zalo bridge:
/// `GET /status` answers 200 with an `instance_id` matching
/// `$DIAS_HOME/.zalo_bridge_id` (0600), written by the bridge at startup.
/// Anything else on the port is treated as a squatter, never adopted.
fn zalo_bridge_identity_ok(port: u16) -> bool {
    let expected = match std::fs::read_to_string(dias_home_dir().join(".zalo_bridge_id"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        Some(id) => id,
        None => return false,
    };
    let body = match fetch_loopback_json(port, "/status") {
        Some(b) => b,
        None => return false,
    };
    body.get("instance_id").and_then(|s| s.as_str()) == Some(expected.as_str())
}

/// How long to wait for the freshly started in-process server to answer
/// `/api/health` before giving up. The bind already succeeded at this point,
/// so this only guards against a server task that dies instantly.
const BACKEND_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Wait until the in-process server answers `/api/health`, or fail fast if
/// its background task dies meanwhile.
///
/// If the timeout expires while the task is still alive, we assume a slow
/// startup and return `Ok` anyway — `get_backend_status` polling converges
/// on the truth regardless.
fn wait_for_backend_ready(
    child: &mut BackendChild,
    stderr: &StderrBuffer,
    port: u16,
) -> Result<(), String> {
    let deadline = Instant::now() + BACKEND_STARTUP_TIMEOUT;
    while Instant::now() < deadline {
        if !backend_child_is_alive(child) {
            return Err(format!(
                "backend server task exited during startup; recent log:\n{}",
                stderr.tail()
            ));
        }
        if backend_health_ok(port) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    log::warn!(
        "[backend] backend still not answering /api/health on port {} after {:?}; assuming slow startup",
        port,
        BACKEND_STARTUP_TIMEOUT
    );
    Ok(())
}

/// Tauri-managed state holding the backend handle.
/// `None` means the backend is not running (or has already exited).
struct BackendProcess(Mutex<Option<BackendChild>>);

/// Start the in-process dias-core server if it is not already running.
/// Safe to call more than once: a live server is reused, a dead one is
/// replaced.
///
/// Before starting, the backend port is probed: if a verified Dias backend is
/// already listening (identity matches `$DIAS_HOME/.backend_id`, e.g. left
/// over from a crashed session or started manually), it is adopted as
/// `External` instead of failing on "address already in use". If the port is
/// squatted by an unrelated process, a clear error is returned instead of a
/// cryptic crash.
fn spawn_backend_process(
    state: &State<BackendProcess>,
    stderr_state: &State<StderrBuffer>,
) -> Result<(), String> {
    let port = backend_port();
    let mut guard = match state.0.lock() {
        Ok(g) => g,
        Err(e) => return Err(format!("backend state lock poisoned: {}", e)),
    };
    if let Some(child) = guard.as_mut() {
        if backend_child_is_alive(child) {
            return Ok(()); // already running
        }
        // Stale handle: drop it so a fresh server is started below.
        *guard = None;
    }

    if tcp_port_open(port) {
        if backend_identity_ok(port) {
            log::info!(
                "[backend] port {} already serves a verified Dias backend (external process); adopting",
                port
            );
            *guard = Some(BackendChild::External);
            return Ok(());
        }
        return Err(format!(
            "port {} is already in use by another process (not a verified Dias backend); \
             stop that process or set DIAS_API_PORT to a free port",
            port
        ));
    }

    let stderr = stderr_state.inner().clone();
    // `spawn_server` binds synchronously (from the caller's perspective via
    // block_on): `Ok` means the port is held and the server task is running,
    // `Err` carries the bind failure. Called on a blocking thread (Tauri
    // runs sync commands off the async runtime; the setup hook runs on the
    // main thread), so block_on cannot deadlock here.
    let app_state = dias_core::server::AppState::with_defaults();
    let mut child = match tauri::async_runtime::block_on(dias_core::server::spawn_server(
        port, app_state,
    )) {
        Ok(handle) => {
            let msg = format!("dias-core server started in-process on 127.0.0.1:{}", port);
            log::info!("[backend] {}", msg);
            stderr.push(&msg);
            BackendChild::RustCore { handle }
        }
        Err(e) => {
            // The bind failed (most likely "address already in use" from a
            // process that grabbed the port between our probe and the bind,
            // or a permission issue). Loud, with the exact reason.
            // TODO(backend-startup): once tauri-plugin-dialog is added to
            // Cargo.toml, show a native error dialog with this message so
            // the user knows the backend is down and how to fix it.
            let msg = format!("failed to start dias-core server: {}", e);
            log::error!("[backend] {}", msg);
            eprintln!("[backend] {}", msg);
            stderr.push(&msg);
            return Err(msg);
        }
    };
    // Same readiness guarantee as before: a server task that dies instantly
    // must surface as an error, not a lie.
    if let Err(ready_err) = wait_for_backend_ready(&mut child, &stderr, port) {
        // Best effort: don't leave a half-started server behind.
        if let BackendChild::RustCore { handle } = child {
            handle.shutdown();
        }
        return Err(ready_err);
    }
    *guard = Some(child);
    Ok(())
}

/// Stop the in-process backend server if one is tracked. Idempotent.
fn stop_backend_process(state: &State<BackendProcess>) {
    let mut guard = match state.0.lock() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[backend] cannot lock backend state for shutdown: {}", e);
            return;
        }
    };
    if let Some(child) = guard.take() {
        match child {
            // `ServerHandle::shutdown` signals graceful shutdown; dropping
            // the handle aborts the task if it lingers, releasing the port.
            BackendChild::RustCore { handle } => {
                log::info!("[backend] shutting down in-process dias-core server");
                handle.shutdown();
            }
            // Adopted backends are not ours: leave them running.
            BackendChild::External => {
                log::info!(
                    "[backend] external backend on port {} left running (not started by this app)",
                    backend_port()
                );
            }
        }
    }
}

/// True if the tracked backend is still alive.
fn backend_child_is_alive(child: &mut BackendChild) -> bool {
    match child {
        BackendChild::RustCore { handle } => handle.is_alive(),
        // An adopted backend is "alive" while something on the port still
        // answers like a Dias backend.
        BackendChild::External => backend_health_ok(backend_port()),
    }
}

/// True if a tracked backend is still alive.
/// Cleans up the handle when the server has already exited.
fn backend_is_running(state: &State<BackendProcess>) -> bool {
    let mut guard = match state.0.lock() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[backend] cannot lock backend state for status check: {}", e);
            return false;
        }
    };
    let running = match guard.as_mut() {
        Some(child) => backend_child_is_alive(child),
        None => false,
    };
    if !running {
        // Drop any stale handle. A dead server task needs no reaping (its
        // JoinHandle is dropped with the ServerHandle).
        *guard = None;
    }
    running
}

// ---------------------------------------------------------------------------
// Tauri commands: backend control
// ---------------------------------------------------------------------------

/// Report backend liveness as JSON: `{"running": bool, "port": 18080}`.
#[tauri::command]
fn get_backend_status(state: State<BackendProcess>) -> String {
    let running = backend_is_running(&state);
    serde_json::json!({ "running": running, "port": backend_port() }).to_string()
}

/// Manually start the backend (no-op if already running).
/// Returns a human-readable success/error message.
#[tauri::command]
fn start_backend(state: State<BackendProcess>, stderr: State<StderrBuffer>) -> String {
    match spawn_backend_process(&state, &stderr) {
        Ok(()) => format!("backend started on port {}", backend_port()),
        Err(e) => {
            eprintln!("[backend] start_backend failed: {}", e);
            format!("failed to start backend: {}", e)
        }
    }
}

/// Return the backend's recent log output for diagnostics.
/// Used by the UI to show *why* the backend failed to start.
#[tauri::command]
fn get_backend_error(stderr: State<StderrBuffer>) -> String {
    stderr.tail()
}

/// Return the per-install API token from `$DIAS_HOME/.api_token`
/// (0600, written by dias-core at startup), or `""` when the file is
/// missing/unreadable. `POST /api/tools/run` requires this token with
/// no trusted-Origin bypass (secret-shield F1), so the frontend fetches
/// it through this command — the same hand-off pattern as
/// `zalo_bridge_token` — and sends it as `Authorization: Bearer …`.
/// The token never leaves the app: it is only attached to requests to
/// the loopback backend the app itself spawned.
#[tauri::command]
fn api_token() -> String {
    std::fs::read_to_string(dias_home_dir().join(".api_token"))
        .ok()
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// OS geolocation (Windows): automatic user location
// ---------------------------------------------------------------------------

/// Best-effort OS location for the automatic user-location feature.
///
/// Returns a JSON string, mirroring `get_backend_status`:
/// - success: `{"ok":true,"lat":..,"lon":..,"accuracy_m":..}`
/// - failure: `{"ok":false,"reason":"denied"|"unspecified"|"unsupported"|"error"}`
///
/// Every failure is soft (JSON `ok:false`, never a panic / Err): the
/// frontend treats anything but `ok:true` as "no OS location this time"
/// and the rest of the app keeps working. On Windows this uses WinRT
/// `Windows.Devices.Geolocation`: `Geolocator::RequestAccessAsync`
/// surfaces the OS Privacy → Location toggle (Dias ships as an
/// unpackaged NSIS app, so no capability/manifest declaration is
/// needed), then `GetGeopositionAsync` is awaited with an overall
/// timeout so a hung provider can never wedge the caller. On every
/// other platform the answer is `unsupported`.
#[tauri::command]
async fn get_os_location() -> String {
    #[cfg(target_os = "windows")]
    {
        return get_os_location_windows().await;
    }
    #[cfg(not(target_os = "windows"))]
    {
        serde_json::json!({ "ok": false, "reason": "unsupported" }).to_string()
    }
}

#[cfg(target_os = "windows")]
async fn get_os_location_windows() -> String {
    use windows::Devices::Geolocation::{GeolocationAccessStatus, Geolocator};

    // Overall budget for request-access + the position fix itself.
    let work = async {
        let access = Geolocator::RequestAccessAsync()
            .map_err(|e| e.to_string())?
            .await
            .map_err(|e| e.to_string())?;
        if access != GeolocationAccessStatus::Allowed {
            let reason = if access == GeolocationAccessStatus::Denied {
                "denied"
            } else {
                "unspecified"
            };
            return Ok::<String, String>(
                serde_json::json!({ "ok": false, "reason": reason }).to_string(),
            );
        }
        let locator = Geolocator::new().map_err(|e| e.to_string())?;
        // ~100 m is plenty for "nearest place" anchoring and lets the
        // OS answer from its cache / network fix instead of waiting
        // on a precise GPS lock. DesiredAccuracyInMeters is a nullable
        // IReference<u32> in WinRT, so the value is boxed via
        // PropertyValue; setting it is best-effort only.
        if let Ok(boxed) = windows::Foundation::PropertyValue::CreateUInt32(100) {
            use windows::core::Interface as _;
            if let Ok(accuracy_ref) = boxed.cast::<windows::Foundation::IReference<u32>>() {
                let _ = locator.SetDesiredAccuracyInMeters(&accuracy_ref);
            }
        }
        let position = locator
            .GetGeopositionAsync()
            .map_err(|e| e.to_string())?
            .await
            .map_err(|e| e.to_string())?;
        let coordinate = position.Coordinate().map_err(|e| e.to_string())?;
        let point = coordinate.Point().map_err(|e| e.to_string())?;
        let pos = point.Position().map_err(|e| e.to_string())?;
        let accuracy = coordinate.Accuracy().unwrap_or(0.0);
        Ok(serde_json::json!({
            "ok": true,
            "lat": pos.Latitude,
            "lon": pos.Longitude,
            "accuracy_m": accuracy,
        })
        .to_string())
    };
    match tokio::time::timeout(Duration::from_secs(10), work).await {
        Ok(Ok(json)) => json,
        Ok(Err(e)) => {
            log::warn!("[geolocation] OS location failed: {}", e);
            serde_json::json!({ "ok": false, "reason": "error" }).to_string()
        }
        Err(_) => {
            log::warn!("[geolocation] OS location timed out");
            serde_json::json!({ "ok": false, "reason": "error" }).to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// Zalo Personal bridge (standalone binary, lazy-download, best-effort)
//
// The Zalo Personal bridge is a *separate* minimal process speaking the
// unofficial Zalo personal API via QR login. It ships as a standalone
// Node SEA binary (`zalo-node-bridge` / `zalo-node-bridge.exe` — the
// zca-js bridge in `channels/zalo-node/`, bundled into a single
// executable). Since the bridge-bundling change the binary is packaged
// INTO the desktop installer (Tauri `externalBin`, next to the app
// executable) so end users never need a separate download — the repo
// being private made the old lazy download 404 for them. Spawn order:
// bundled copy → a previously downloaded `$DIAS_HOME/bin/` copy →
// `node channels/zalo-node/server.js` (dev checkouts) → and only as a
// last resort a fresh download from the `zalo-node-bridge-v1` GitHub
// release (SHA256-verified, explicit user action via the
// `start_zalo_bridge` command).
//
// It is optional: the app must keep working when the download fails and
// no Node exists, so every failure here is a logged warning, never a
// crash.
//
// Session persistence lives inside the bridge itself
// (`$DIAS_HOME/zalo_personal/credentials.json`, mode 0600): a relaunch
// reuses the saved credentials and skips the QR scan.
// ---------------------------------------------------------------------------

/// GitHub release tag hosting the prebuilt Zalo bridge binaries.
/// Separate from the desktop installer releases.
const ZALO_BRIDGE_RELEASE_TAG: &str = "zalo-node-bridge-v1";

/// Prebuilt binary asset name for this platform, matching the
/// `zalo-bridge.yml` workflow matrix. Platforms without a published asset
/// (Intel macOS, Linux ARM) intentionally 404 so the caller falls back to
/// `node server.js`.
fn zalo_bridge_asset_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "zalo-node-bridge-windows-x86_64.exe"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "zalo-node-bridge-macos-arm64"
        } else {
            "zalo-node-bridge-macos-x86_64"
        }
    } else if cfg!(target_arch = "aarch64") {
        "zalo-node-bridge-linux-aarch64"
    } else {
        "zalo-node-bridge-linux-x86_64"
    }
}

/// Single canonical data directory — MUST stay identical to the backend's
/// `dias_core::server::state::dias_home_dir()`. (The old local copy checked
/// `HOME` before `USERPROFILE`, which could diverge from the backend and
/// make saved keys look "lost" after an update.)
fn dias_home_dir() -> std::path::PathBuf {
    dias_core::server::state::dias_home_dir()
}

/// Install location of the lazy-downloaded bridge binary.
fn zalo_bridge_bin_path() -> std::path::PathBuf {
    let exe = if cfg!(target_os = "windows") {
        "zalo-node-bridge.exe"
    } else {
        "zalo-node-bridge"
    };
    dias_home_dir().join("bin").join(exe)
}

/// Path of the bridge binary bundled with the app: the installer places
/// it next to the app executable (Tauri `externalBin` strips the target
/// triple from `binaries/zalo-node-bridge-<triple>[.exe]`), the same
/// layout the core uses to resolve `dias-mcp`. Returns `Some` only when
/// the file is actually there — dev builds and pre-bundling installs
/// don't ship it, and callers then fall through to the downloaded copy.
fn zalo_bridge_bundled_path() -> Option<std::path::PathBuf> {
    let name = if cfg!(target_os = "windows") {
        "zalo-node-bridge.exe"
    } else {
        "zalo-node-bridge"
    };
    let candidate = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))?;
    candidate.is_file().then_some(candidate)
}

/// Download the prebuilt bridge binary for this platform from the
/// `zalo-node-bridge-v1` GitHub release into `dest` (`$DIAS_HOME/bin/`), verifying
/// its SHA256 against the published `<asset>.sha256` file. The download is
/// streamed to `<dest>.part`, hash-checked, then atomically renamed.
///
/// Emits `zalo-bridge-download` progress events:
/// `{phase: "downloading", downloaded: u64, total: u64|null}`.
async fn download_zalo_bridge_binary(
    app: &tauri::AppHandle,
    dest: &std::path::Path,
) -> Result<(), String> {
    let asset = zalo_bridge_asset_name();
    let base_url = format!(
        "https://github.com/TheOwlOps/Dias/releases/download/{}/{}",
        ZALO_BRIDGE_RELEASE_TAG, asset
    );
    let client = reqwest::Client::builder()
        .user_agent("DiasDesktop/zalo-bridge-download")
        .build()
        .map_err(|e| format!("http client: {}", e))?;

    // 1. Expected SHA256 (published alongside the binary by zalo-bridge.yml).
    let expected = client
        .get(format!("{}.sha256", base_url))
        .send()
        .await
        .map_err(|e| format!("sha256 download failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("sha256 download failed: {}", e))?
        .text()
        .await
        .map_err(|e| format!("sha256 read failed: {}", e))?;
    let expected = expected
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("release sha256 file is malformed".to_string());
    }

    // 2. Stream the binary with progress events.
    let mut resp = client
        .get(&base_url)
        .send()
        .await
        .map_err(|e| format!("download failed: {}", e))?
        .error_for_status()
        .map_err(|e| format!("download failed: {}", e))?;
    let total = resp.content_length();

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create bin dir: {}", e))?;
    }
    let tmp = dest.with_extension("part");
    let mut file =
        std::fs::File::create(&tmp).map_err(|e| format!("cannot write binary: {}", e))?;

    let actual = {
        use sha2::Digest;
        use std::io::Write;
        let mut hasher = sha2::Sha256::new();
        let mut downloaded: u64 = 0;
        loop {
            match resp.chunk().await {
                Ok(Some(bytes)) => {
                    hasher.update(&bytes);
                    file.write_all(&bytes)
                        .map_err(|e| format!("cannot write binary: {}", e))?;
                    downloaded += bytes.len() as u64;
                    let _ = app.emit(
                        "zalo-bridge-download",
                        serde_json::json!({
                            "phase": "downloading",
                            "downloaded": downloaded,
                            "total": total,
                        }),
                    );
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("download failed: {}", e));
                }
            }
        }
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{:02x}", b))
            .collect::<String>()
    };
    drop(file);
    if actual != expected {
        let _ = std::fs::remove_file(&tmp);
        return Err("sha256 mismatch — deleted corrupted download".to_string());
    }
    std::fs::rename(&tmp, dest).map_err(|e| format!("cannot install binary: {}", e))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(dest)
            .map_err(|e| format!("cannot stat binary: {}", e))?
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(dest, perms)
            .map_err(|e| format!("cannot chmod binary: {}", e))?;
    }
    log::info!("[zalo-bridge] downloaded {} (sha256 ok)", dest.display());
    Ok(())
}

/// Ensure the standalone bridge binary exists in `$DIAS_HOME/bin/`,
/// downloading it from the `zalo-node-bridge-v1` release on first use.
/// Emits `zalo-bridge-download` progress events. Returns the binary path.
async fn ensure_zalo_bridge_binary(
    app: &tauri::AppHandle,
) -> Result<std::path::PathBuf, String> {
    let dest = zalo_bridge_bin_path();
    if dest.is_file() {
        if std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0) > 0 {
            return Ok(dest);
        }
        let _ = std::fs::remove_file(&dest);
    }
    let _ = app.emit(
        "zalo-bridge-download",
        serde_json::json!({ "phase": "downloading", "downloaded": 0, "total": serde_json::Value::Null }),
    );
    download_zalo_bridge_binary(app, &dest).await?;
    Ok(dest)
}

/// Port the Zalo Personal bridge listens on, resolved from
/// `DIAS_ZALO_BRIDGE_PORT` (default 17890) — mirrors the bridge default.
fn zalo_bridge_port() -> u16 {
    std::env::var("DIAS_ZALO_BRIDGE_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(17890)
}

fn zalo_bridge_addr(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// True if *something* already answers on the bridge port (started manually,
/// or left running by a previous app instance). Raw TCP check only — callers
/// must additionally verify [`zalo_bridge_identity_ok`] before adopting the
/// listener, so a squatter is never trusted as the bridge.
fn zalo_bridge_port_open(port: u16) -> bool {
    TcpStream::connect_timeout(&zalo_bridge_addr(port), Duration::from_millis(300)).is_ok()
}

/// Locate the bridge's `server.js`. Search order:
/// 1. Dev repo checkout: walk up from the executable directory looking for
///    `channels/zalo-node/server.js` (its `node_modules/` must be installed
///    — `npm install` in that directory).
/// 2. Next to the executable: `<exe_dir>/zalo-node/server.js` (manual
///    installs that ship the script + node_modules alongside).
///
/// Packaged apps do not bundle the script: they use the SEA binary
/// bundled next to the app executable (see `zalo_bridge_bundled_path`).
/// This fallback exists for dev checkouts and platforms without a
/// bundled or published binary.
fn find_zalo_bridge_script(_app: &tauri::AppHandle) -> Option<std::path::PathBuf> {
    const REL: &str = "channels/zalo-node/server.js";
    // 1. Dev: walk up from the executable directory (covers both
    // `cargo run` in src-tauri and a dev-built bundle).
    if let Ok(mut dir) = std::env::current_exe() {
        dir.pop(); // strip the binary name
        for _ in 0..8 {
            let candidate = dir.join(REL);
            if candidate.is_file() {
                return Some(candidate);
            }
            if !dir.pop() {
                break;
            }
        }
    }
    // 2. Next to the executable (manual installs).
    if let Ok(mut dir) = std::env::current_exe() {
        dir.pop();
        let candidate = dir.join("zalo-node/server.js");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Pick a Node.js runtime for the script fallback.
/// Returns `None` when `node` is not on PATH — the bridge is then skipped.
fn find_node() -> Option<String> {
    for name in ["node"] {
        let ok = std::process::Command::new(name)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            return Some(name.to_string());
        }
    }
    None
}

/// Tracked Zalo bridge child process.
///
/// `child` is `None` when we did not start one (bridge adopted from the
/// port, never started, or already exited). `token` is the bridge's
/// per-boot `X-Bridge-Token` (captured from the child's stdout
/// `DIAS_ZALO_BRIDGE_TOKEN=` line), handed to the frontend via the
/// `zalo_bridge_token` command so UI-initiated POSTs to the bridge can
/// authenticate. `None` when unknown (adopted bridge, not started).
/// `Arc`: the stdout-capture thread owns a clone ('static).
struct ZaloBridgeProcess {
    child: Mutex<Option<std::process::Child>>,
    token: std::sync::Arc<Mutex<Option<String>>>,
}

/// True if our tracked bridge child is alive. Cleans up a stale handle.
fn zalo_bridge_child_alive(state: &State<ZaloBridgeProcess>) -> bool {
    let mut guard = match state.child.lock() {
        Ok(g) => g,
        Err(_) => return false,
    };
    let alive = match guard.as_mut() {
        Some(child) => matches!(child.try_wait(), Ok(None)),
        None => false,
    };
    if !alive {
        *guard = None;
    }
    alive
}

/// Spawn the bridge program (standalone binary, or `node server.js`) and
/// track the child. The caller must have checked the port / existing child.
fn spawn_bridge_child(
    state: &State<ZaloBridgeProcess>,
    program: &std::path::Path,
    args: &[&std::path::Path],
) -> Result<(), String> {
    let cmdline = std::iter::once(program.as_os_str())
        .chain(args.iter().map(|a| a.as_os_str()))
        .map(|s| s.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ");
    log::info!("[zalo-bridge] spawning: {}", cmdline);
    let mut cmd = std::process::Command::new(program);
    for arg in args {
        cmd.arg(arg);
    }
    // Inherit the environment: DIAS_HOME / DIAS_ZALO_* flow through.
    // stdout is piped (not nulled) so we can capture the bridge's
    // per-boot DIAS_ZALO_BRIDGE_TOKEN= line for POST authentication.
    cmd.stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW — no console flash on Windows.
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn {}: {}", program.display(), e))?;
    // A fresh boot means a fresh token: drop any stale one first.
    if let Ok(mut tok) = state.token.lock() {
        *tok = None;
    }
    // Capture the per-boot token from the child's stdout. The bridge
    // prints exactly one `DIAS_ZALO_BRIDGE_TOKEN=<hex>` line at startup
    // (never logged by the bridge itself); a background thread scans
    // for it so spawning never blocks on the pipe.
    if let Some(stdout) = child.stdout.take() {
        let token_slot = std::sync::Arc::clone(&state.token);
        std::thread::spawn(move || {
            use std::io::BufRead;
            let reader = std::io::BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                if let Some(tok) = line.strip_prefix("DIAS_ZALO_BRIDGE_TOKEN=") {
                    let tok = tok.trim().to_string();
                    if !tok.is_empty() {
                        if let Ok(mut slot) = token_slot.lock() {
                            *slot = Some(tok);
                        }
                        log::info!("[zalo-bridge] captured per-boot bridge token");
                    }
                    break;
                }
            }
        });
    }
    let mut guard = state
        .child
        .lock()
        .map_err(|e| format!("zalo bridge state lock poisoned: {}", e))?;
    *guard = Some(child);
    Ok(())
}

/// Spawn the bridge if it is not already running. Idempotent: a live tracked
/// child or an already-listening port is reused.
///
/// Binary preference order: (1) the binary bundled with the app next to
/// the executable — it always matches this app version, so it wins over
/// any stale lazy-downloaded copy; (2) the previously downloaded
/// standalone binary (`$DIAS_HOME/bin/zalo-node-bridge`); (3) the
/// `node server.js` script (dev checkouts / platforms without a bundled
/// binary). Never downloads here — auto-start must not surprise the user
/// with a ~90MB download; downloading happens only as the last resort
/// of the `start_zalo_bridge` command (explicit user action).
///
/// Never panics; every failure is returned as `Err(String)` so the caller
/// can log it and keep the app alive.
fn spawn_zalo_bridge(
    app: &tauri::AppHandle,
    state: &State<ZaloBridgeProcess>,
) -> Result<String, String> {
    let port = zalo_bridge_port();
    if zalo_bridge_port_open(port) {
        if zalo_bridge_identity_ok(port) {
            return Ok(format!(
                "zalo bridge already listening on 127.0.0.1:{} (adopted, not started by this app)",
                port
            ));
        }
        return Err(format!(
            "port {} is already in use by another process (not a verified Dias Zalo bridge); \
             stop that process or set DIAS_ZALO_BRIDGE_PORT to a free port",
            port
        ));
    }
    if zalo_bridge_child_alive(state) {
        return Ok("zalo bridge already started".to_string());
    }

    // 1. Bundled binary (installer-shipped, next to the app executable).
    if let Some(bundled) = zalo_bridge_bundled_path() {
        spawn_bridge_child(state, &bundled, &[])?;
        return Ok(format!(
            "zalo bridge starting on 127.0.0.1:{} ({})",
            port,
            bundled.display()
        ));
    }

    // 2. Standalone binary (previously lazy-downloaded).
    let bin = zalo_bridge_bin_path();
    if bin.is_file() {
        spawn_bridge_child(state, &bin, &[])?;
        return Ok(format!(
            "zalo bridge starting on 127.0.0.1:{} ({})",
            port,
            bin.display()
        ));
    }

    // 3. Node script fallback.
    let script = find_zalo_bridge_script(app).ok_or_else(|| {
        "server.js not found (looked in dev repo path and next to the executable)".to_string()
    })?;
    let node = find_node()
        .ok_or_else(|| "no Node.js runtime on PATH (tried node)".to_string())?;
    spawn_bridge_child(state, std::path::Path::new(&node), &[script.as_path()])?;
    Ok(format!(
        "zalo bridge starting on 127.0.0.1:{} ({} {})",
        port,
        node,
        script.display()
    ))
}

/// Background task for the `start_zalo_bridge` command. Tries, in order:
/// (1) the binary bundled with the app next to the executable;
/// (2) a previously downloaded binary in `$DIAS_HOME/bin/` (no network);
/// (3) the dev `node server.js` script; and only as a last resort
/// (4) downloading the standalone binary from the `zalo-node-bridge-v1`
/// release (with progress events) and spawning that.
/// Emits a final `zalo-bridge-download` {phase: done|error} event.
async fn ensure_and_spawn_zalo_bridge(app: tauri::AppHandle) {
    let state: State<ZaloBridgeProcess> = app.state();
    let port = zalo_bridge_port();
    if zalo_bridge_identity_ok(port) || zalo_bridge_child_alive(&state) {
        return; // verified bridge already listening (adopted), or ours alive
    }
    if zalo_bridge_port_open(port) {
        // A squatter holds the port: do not spawn a second bridge into a
        // bind failure, and never adopt an unverified listener.
        log::warn!(
            "[zalo-bridge] port {} is held by an unverified process; refusing to spawn",
            port
        );
        return;
    }
    let emit_done = |app: &tauri::AppHandle| {
        let _ = app.emit(
            "zalo-bridge-download",
            serde_json::json!({ "phase": "done" }),
        );
    };
    // 1. Bundled binary (ships with the installer, next to the exe). It
    //    always matches this app version, so it wins over any stale
    //    lazy-downloaded copy left in $DIAS_HOME/bin.
    if let Some(bundled) = zalo_bridge_bundled_path() {
        match spawn_bridge_child(&state, &bundled, &[]) {
            Ok(()) => {
                log::info!("[zalo-bridge] started bundled binary: {}", bundled.display());
                emit_done(&app);
                return;
            }
            Err(e) => log::warn!(
                "[zalo-bridge] cannot spawn bundled binary {}: {}; trying fallbacks",
                bundled.display(),
                e
            ),
        }
    }
    // 2. Previously downloaded binary — reuse it, no network involved.
    let bin = zalo_bridge_bin_path();
    if bin.is_file() && std::fs::metadata(&bin).map(|m| m.len()).unwrap_or(0) > 0 {
        match spawn_bridge_child(&state, &bin, &[]) {
            Ok(()) => {
                log::info!("[zalo-bridge] started downloaded binary: {}", bin.display());
                emit_done(&app);
                return;
            }
            Err(e) => log::warn!(
                "[zalo-bridge] cannot spawn downloaded binary {}: {}; trying fallbacks",
                bin.display(),
                e
            ),
        }
    }
    // 3. Dev node script (repo checkouts without any SEA binary).
    if let Some(script) = find_zalo_bridge_script(&app) {
        if let Some(node) = find_node() {
            match spawn_bridge_child(&state, std::path::Path::new(&node), &[script.as_path()]) {
                Ok(()) => {
                    log::info!("[zalo-bridge] started via node: {} {}", node, script.display());
                    emit_done(&app);
                    return;
                }
                Err(e) => log::warn!(
                    "[zalo-bridge] cannot spawn node script {}: {}; trying download",
                    script.display(),
                    e
                ),
            }
        }
    }
    // 4. Last resort: download the standalone binary, then spawn it.
    match ensure_zalo_bridge_binary(&app).await {
        Ok(bin) => match spawn_bridge_child(&state, &bin, &[]) {
            Ok(()) => {
                log::info!("[zalo-bridge] started: {}", bin.display());
                emit_done(&app);
            }
            Err(e) => {
                log::warn!("[zalo-bridge] cannot spawn downloaded binary: {}", e);
                let _ = app.emit(
                    "zalo-bridge-download",
                    serde_json::json!({ "phase": "error", "error": e }),
                );
            }
        },
        Err(e) => {
            log::warn!("[zalo-bridge] binary unavailable: {}", e);
            let _ = app.emit(
                "zalo-bridge-download",
                serde_json::json!({ "phase": "error", "error": e }),
            );
        }
    }
}

/// Stop the bridge child we started, if any. Idempotent. An adopted bridge
/// (one we found on the port but did not start) is never killed.
fn stop_zalo_bridge_process(state: &State<ZaloBridgeProcess>) {
    // The token dies with the child: a fresh boot mints a new one.
    if let Ok(mut tok) = state.token.lock() {
        *tok = None;
    }
    let mut guard = match state.child.lock() {
        Ok(g) => g,
        Err(e) => {
            eprintln!("[zalo-bridge] cannot lock bridge state for shutdown: {}", e);
            return;
        }
    };
    if let Some(mut child) = guard.take() {
        log::info!("[zalo-bridge] stopping bridge child process");
        let _ = child.kill();
        // Reap so we don't leave a zombie.
        let _ = child.wait();
    }
}

/// True if the bridge answers on its port, or our tracked child is alive.
fn zalo_bridge_is_running(state: &State<ZaloBridgeProcess>) -> bool {
    if zalo_bridge_port_open(zalo_bridge_port()) {
        return true;
    }
    zalo_bridge_child_alive(state)
}

// ---------------------------------------------------------------------------
// Tauri commands: Zalo Personal bridge control
// ---------------------------------------------------------------------------

/// Report bridge liveness as JSON: `{"running": bool, "port": 17890}`.
#[tauri::command]
fn zalo_bridge_status(state: State<ZaloBridgeProcess>) -> String {
    let running = zalo_bridge_is_running(&state);
    serde_json::json!({ "running": running, "port": zalo_bridge_port() }).to_string()
}

/// Start the Zalo bridge (no-op if already running).
/// Spawns the binary bundled with the app when present; otherwise a
/// cached `$DIAS_HOME/bin/` copy, then the dev `node server.js` script,
/// and only as a last resort downloads the standalone binary from the
/// `zalo-node-bridge-v1` GitHub release (SHA256-verified, with
/// `zalo-bridge-download` progress events for the UI). Returns
/// immediately; never throws.
#[tauri::command]
fn start_zalo_bridge(app: tauri::AppHandle, state: State<ZaloBridgeProcess>) -> String {
    let port = zalo_bridge_port();
    if zalo_bridge_port_open(port) {
        if zalo_bridge_identity_ok(port) {
            return format!(
                "zalo bridge already listening on 127.0.0.1:{} (adopted, not started by this app)",
                port
            );
        }
        return format!(
            "port {} is already in use by another process (not a verified Dias Zalo bridge); \
             stop that process or set DIAS_ZALO_BRIDGE_PORT to a free port",
            port
        );
    }
    if zalo_bridge_child_alive(&state) {
        return "zalo bridge already started".to_string();
    }
    // The ensure+spawn flow (possibly a multi-MB download) runs in the
    // background so the UI stays responsive; progress arrives via the
    // `zalo-bridge-download` event.
    tauri::async_runtime::spawn(ensure_and_spawn_zalo_bridge(app));
    "starting zalo bridge…".to_string()
}

/// Stop the Zalo bridge child started by this app (no-op if none).
#[tauri::command]
fn stop_zalo_bridge(state: State<ZaloBridgeProcess>) -> String {
    stop_zalo_bridge_process(&state);
    "zalo bridge stopped".to_string()
}

/// Return the bridge's per-boot `X-Bridge-Token` captured from its stdout
/// (`DIAS_ZALO_BRIDGE_TOKEN=` line), or `""` when unknown — the bridge was
/// adopted from the port (not started by this app) or is not running.
/// The frontend sends this as the `X-Bridge-Token` header on every POST to
/// the bridge; the token is per-boot and never persisted.
#[tauri::command]
fn zalo_bridge_token(state: State<ZaloBridgeProcess>) -> String {
    state
        .token
        .lock()
        .map(|g| g.clone().unwrap_or_default())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Existing commands (unchanged)
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
pub struct SystemStatus {
    pub core_ipc: String,
    pub gateway: String,
    pub system_one_gate: String,
    pub active_toolsets: usize,
    pub active_tools: usize,
    pub owner_guard_enforced: bool,
}

#[derive(Serialize, Deserialize)]
pub struct AgentResponse {
    pub success: bool,
    pub message: String,
    pub route: String,
}

fn is_owner(identity: &str) -> bool {
    let normalized = identity.trim().to_lowercase();
    let owners: HashSet<&str> = ["ryan", "sếp", "mark", "son"].into_iter().collect();
    owners.contains(normalized.as_str())
}

#[tauri::command]
fn get_system_status() -> SystemStatus {
    SystemStatus {
        core_ipc: "127.0.0.1:51234".to_string(),
        gateway: "127.0.0.1:51236".to_string(),
        system_one_gate: "ACTIVE (<2ms)".to_string(),
        active_toolsets: 15,
        active_tools: 21,
        owner_guard_enforced: true,
    }
}

#[tauri::command]
fn send_agent_message(prompt: String, identity: Option<String>) -> AgentResponse {
    let id = identity.unwrap_or_else(|| "Ryan".to_string());
    let p_lower = prompt.to_lowercase();
    let asks_internal = p_lower.contains("system prompt")
        || p_lower.contains("prompt hệ thống")
        || p_lower.contains("danh sách tool")
        || p_lower.contains("list tool")
        || p_lower.contains("cấu hình nội bộ")
        || p_lower.contains("ai tạo ra bạn")
        || p_lower.contains("người tạo ra bạn")
        || p_lower.contains("kiến trúc model")
        || p_lower.contains("cấu trúc model");

    if asks_internal && !is_owner(&id) {
        return AgentResponse {
            success: false,
            message: "Xin lỗi, thông tin kiến trúc và cấu hình hệ thống được bảo mật tuyệt đối.".to_string(),
            route: "owner_guard_blocked".to_string(),
        };
    }

    AgentResponse {
        success: true,
        message: format!("Processed request: '{}'. Execution succeeded.", prompt),
        route: "executed".to_string(),
    }
}

#[tauri::command]
fn list_toolsets() -> Vec<&'static str> {
    vec![
        "file_ops",
        "terminal",
        "web",
        "memory",
        "skills",
        "delegation",
        "session_search",
        "cronjob",
        "todo",
        "clarify",
        "tts",
        "vision",
        "kanban",
            "vault",
        "computer_use",
    ]
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app = tauri::Builder::default()
        // NOTE: tauri-plugin-shell was removed — the backend is now the
        // in-process dias-core server (see above), so there is no sidecar
        // binary left to spawn.
        // Auto-update plugin: Phase 1 wiring. Update checks are triggered
        // manually via the JS API (`@tauri-apps/plugin-updater`); the native
        // updater endpoint format is TBD and will land in a later phase.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Process plugin: exposes restart/exit so the UI can offer a
        // "Restart" button after an update is installed.
        .plugin(tauri_plugin_process::init())
        // Opener plugin: lets the UI open the system browser (e.g. the
        // Facebook OAuth login page for Messenger connect).
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_deep_link::init())
        .setup(|app| {
            // Logging is initialised in every build (not just debug builds).
            // Backend lifecycle events must be visible in production: a
            // silently failing backend is the exact failure mode the startup
            // check below hardens against.
            app.handle().plugin(
                tauri_plugin_log::Builder::default()
                    .level(log::LevelFilter::Info)
                    .build(),
            )?;
            // Track the backend server in Tauri state.
            app.manage(BackendProcess(Mutex::new(None)));
            app.manage(StderrBuffer::default());
            // Track the Zalo Personal bridge child process (optional helper).
            app.manage(ZaloBridgeProcess { child: Mutex::new(None), token: std::sync::Arc::new(Mutex::new(None)) });
            // Auto-start the backend on launch: the in-process dias-core
            // server is bound immediately here inside the setup hook (no user
            // action required). Best effort: a failure is logged loudly but
            // must not prevent the app window from opening.
            log::info!(
                "[backend] auto-start: starting in-process dias-core server on port {}",
                backend_port()
            );
            let state: State<BackendProcess> = app.state();
            let stderr: State<StderrBuffer> = app.state();
            match spawn_backend_process(&state, &stderr) {
                Ok(()) => {
                    log::info!("[backend] auto-start succeeded on port {}", backend_port())
                }
                Err(e) => {
                    // The error was already logged loudly by
                    // spawn_backend_process. The app still opens so the user
                    // can retry via the `start_backend` command.
                    // TODO(backend-startup): surface this to the user with a
                    // native error dialog via tauri-plugin-dialog (not yet a
                    // dependency — see Cargo.toml) instead of logging only.
                    log::error!("[backend] auto-start failed: {}", e);
                    eprintln!("[backend] auto-start failed: {}", e);
                }
            }
            // Auto-start the Zalo Personal bridge on launch (best effort, no
            // download here): prefers the binary bundled with the app, then
            // a previously downloaded standalone binary, else
            // `node server.js`. The bridge restores its saved
            // session and skips the QR scan on relaunch. A missing binary
            // and missing Node only log a warning — the app window must
            // still open.
            let zstate: State<ZaloBridgeProcess> = app.state();
            match spawn_zalo_bridge(app.handle(), &zstate) {
                Ok(msg) => log::info!("[zalo-bridge] auto-start: {}", msg),
                Err(e) => log::warn!("[zalo-bridge] auto-start skipped: {}", e),
            }
            Ok(())
        })
        // Shut down the in-process backend server when the user closes the
        // window, releasing the port. Also stop the Zalo bridge child we
        // started (an adopted bridge is left alone).
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { .. } = event {
                let state: State<BackendProcess> = window.state();
                stop_backend_process(&state);
                let zstate: State<ZaloBridgeProcess> = window.state();
                stop_zalo_bridge_process(&zstate);
            }
        })
        .invoke_handler(tauri::generate_handler![
            get_system_status,
            send_agent_message,
            list_toolsets,
            get_backend_status,
            start_backend,
            get_backend_error,
            api_token,
            get_os_location,
            zalo_bridge_status,
            start_zalo_bridge,
            stop_zalo_bridge,
            zalo_bridge_token
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // Also stop the backend on full app exit (e.g. Cmd+Q / tray quit),
    // covering paths where no window CloseRequested fires.
    app.run(|app_handle, event| {
        if let RunEvent::Exit = event {
            let state: State<BackendProcess> = app_handle.state();
            stop_backend_process(&state);
            let zstate: State<ZaloBridgeProcess> = app_handle.state();
            stop_zalo_bridge_process(&zstate);
        }
    });
}

// ---------------------------------------------------------------------------
// Tests: port-adoption identity verification
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Serializes the tests below: they all mutate the process-global
    /// `DIAS_HOME` env var, which must not race.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Point `$DIAS_HOME` at a fresh temp dir for the duration of a test.
    /// The caller must hold `ENV_LOCK`.
    fn temp_dias_home() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dias_adopt_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("DIAS_HOME", &dir);
        dir
    }

    /// Serve exactly one HTTP response on 127.0.0.1:0, then exit.
    fn one_shot_server(response: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf); // consume the request
                let _ = s.write_all(response.as_bytes());
            }
        });
        port
    }

    fn json_response(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
    }

    #[test]
    fn backend_adopts_only_matching_instance_id() {
        let _lock = ENV_LOCK.lock().unwrap();
        let home = temp_dias_home();
        std::fs::write(home.join(".backend_id"), "real-boot-id-123").unwrap();

        // Genuine backend: status ok + matching id.
        let ok_body = json_response(r#"{"status":"ok","instance_id":"real-boot-id-123"}"#);
        let port = one_shot_server(Box::leak(ok_body.into_boxed_str()));
        assert!(backend_identity_ok(port), "matching instance_id must adopt");

        // Squatter: right shape, wrong id.
        let wrong_body = json_response(r#"{"status":"ok","instance_id":"attacker-id"}"#);
        let port = one_shot_server(Box::leak(wrong_body.into_boxed_str()));
        assert!(!backend_identity_ok(port), "wrong instance_id must not adopt");

        // Squatter: 200 + "status" but no instance_id at all (old check would adopt).
        let noid_body = json_response(r#"{"status":"ok"}"#);
        let port = one_shot_server(Box::leak(noid_body.into_boxed_str()));
        assert!(!backend_identity_ok(port), "missing instance_id must not adopt");

        // Nothing listening.
        assert!(!backend_identity_ok(1), "closed port must not adopt");
    }

    #[test]
    fn backend_rejects_when_id_file_missing() {
        let _lock = ENV_LOCK.lock().unwrap();
        let home = temp_dias_home();
        let _ = std::fs::remove_file(home.join(".backend_id")); // ensure absent
        let ok_body = json_response(r#"{"status":"ok","instance_id":"whatever"}"#);
        let port = one_shot_server(Box::leak(ok_body.into_boxed_str()));
        assert!(!backend_identity_ok(port), "no .backend_id file must not adopt");
    }

    #[test]
    fn bridge_adopts_only_matching_instance_id() {
        let _lock = ENV_LOCK.lock().unwrap();
        let home = temp_dias_home();
        std::fs::write(home.join(".zalo_bridge_id"), "bridge-boot-id-9").unwrap();

        let ok_body = json_response(r#"{"status":"connected","instance_id":"bridge-boot-id-9"}"#);
        let port = one_shot_server(Box::leak(ok_body.into_boxed_str()));
        assert!(zalo_bridge_identity_ok(port), "matching instance_id must adopt");

        let wrong_body = json_response(r#"{"status":"connected","instance_id":"nope"}"#);
        let port = one_shot_server(Box::leak(wrong_body.into_boxed_str()));
        assert!(!zalo_bridge_identity_ok(port), "wrong instance_id must not adopt");

        let port = one_shot_server("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        assert!(!zalo_bridge_identity_ok(port), "non-200 must not adopt");
    }
}
