#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Dias Setup — graphical shell around the silent NSIS installer.
//!
//! The shell embeds the unchanged NSIS payload (`Dias_<version>_x64-setup.exe`)
//! and drives it silently (`/S`), measuring real progress from the file
//! system while it runs. The NSIS installer stays the install engine and
//! the updater path is untouched; this binary is only the front door for
//! a fresh download. See `README.md` in this crate for the full picture.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

/// The NSIS payload, embedded at build time. `build.rs` resolves the
/// absolute path (real payload via env, dev placeholder otherwise).
static PAYLOAD: &[u8] = include_bytes!(env!("DIAS_PAYLOAD_ABS"));

/// Expectation manifest for the embedded payload: how many bytes/files
/// a completed install should leave in the install directory. Generated
/// by the packaging script from a 7z listing of the payload.
static MANIFEST_JSON: &str = include_str!(env!("DIAS_MANIFEST_ABS"));

const EXTRACT_END_PERCENT: u32 = 8;
const INSTALL_START_PERCENT: u32 = 15;
const INSTALL_SPAN_PERCENT: u32 = 73;
const SHORTCUT_ANCHOR_PERCENT: u32 = 94;
const INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const POLL_INTERVAL: Duration = Duration::from_millis(250);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    payload_version: String,
    expected_bytes: u64,
    expected_files: u64,
}

fn manifest() -> Manifest {
    serde_json::from_str(MANIFEST_JSON).unwrap_or(Manifest {
        payload_version: "0.0.0-dev".to_string(),
        expected_bytes: PAYLOAD.len() as u64,
        expected_files: 0,
    })
}

// ---------------------------------------------------------------------------
// Paths (env-var based so the crate also compiles and runs harmlessly on
// non-Windows hosts; the real layout only materialises on Windows).
// ---------------------------------------------------------------------------

fn install_dir() -> PathBuf {
    match std::env::var_os("LOCALAPPDATA") {
        Some(base) if !base.is_empty() => PathBuf::from(base).join("Dias"),
        _ => std::env::temp_dir().join("Dias"),
    }
}

fn desktop_shortcut() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("Desktop").join("Dias.lnk"))
}

fn log_path() -> PathBuf {
    if let Some(base) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        let dir = PathBuf::from(base).join("Dias").join("logs");
        if std::fs::create_dir_all(&dir).is_ok() {
            return dir.join("installer-shell.log");
        }
    }
    std::env::temp_dir().join("installer-shell.log")
}

fn payload_extract_path(version: &str) -> PathBuf {
    std::env::temp_dir()
        .join("DiasSetup")
        .join(format!("Dias_{version}_x64-setup.exe"))
}

// ---------------------------------------------------------------------------
// Logging: one line per event, `HH:MM:SS` UTC + stage + metrics. The UI
// "details" view shows these session lines, not NSIS internals.
// ---------------------------------------------------------------------------

fn utc_hms() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!(
        "{:02}:{:02}:{:02}",
        (secs / 3600) % 24,
        (secs / 60) % 60,
        secs % 60
    )
}

fn append_log(path: &Path, stage: &str, message: &str) -> String {
    let line = format!("{} [{}] {}", utc_hms(), stage, message);
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
    line
}

// ---------------------------------------------------------------------------
// IPC surface
// ---------------------------------------------------------------------------

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    stage: String,
    percent: u32,
    /// Raw byte counts so the UI can show e.g. "57% (183 of 318 MB)":
    /// extract = payload bytes written / payload size; install,
    /// finalize and done = effective installed bytes / expectedBytes
    /// (see the progress-signal note in `run_install_inner`); error =
    /// the last values measured before the failure.
    bytes_done: u64,
    bytes_total: u64,
    status: String,
    log_lines: Vec<String>,
    log_path: Option<String>,
    can_close: bool,
}

struct AppState {
    running: AtomicBool,
    log_path: Mutex<Option<PathBuf>>,
    lines: Mutex<Vec<String>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            running: AtomicBool::new(false),
            log_path: Mutex::new(None),
            lines: Mutex::new(Vec::new()),
        }
    }
}

#[derive(Debug)]
enum InstallError {
    ExtractFailed,
    SpawnFailed,
    WaitFailed,
    PayloadFailed(i32),
    Timeout,
    MissingExe,
}

impl InstallError {
    /// Exactly one friendly, actionable sentence per failure kind — the
    /// UI shows this plus the log path, nothing more technical.
    fn friendly(&self) -> String {
        match self {
            InstallError::ExtractFailed => {
                "Không ghi được tệp cài đặt tạm — hãy kiểm tra dung lượng ổ đĩa rồi thử lại."
                    .to_string()
            }
            InstallError::SpawnFailed => {
                "Không khởi chạy được trình cài đặt — hãy thử lại.".to_string()
            }
            InstallError::WaitFailed => {
                "Không theo dõi được tiến trình cài đặt — hãy thử lại.".to_string()
            }
            InstallError::PayloadFailed(code) => {
                format!("Trình cài đặt đã dừng với mã lỗi {code} — hãy thử lại.")
            }
            InstallError::Timeout => "Cài đặt quá 20 phút mà chưa xong — hãy thử lại.".to_string(),
            InstallError::MissingExe => {
                "Cài đặt xong nhưng không thấy tệp chạy chính của Dias — hãy thử lại.".to_string()
            }
        }
    }
}

/// Per-run context: emits `installer-progress` events and mirrors every
/// stage line into the log file and the session line buffer.
struct Flow {
    app: AppHandle,
    log_file: PathBuf,
    percent: u32,
    bytes_done: u64,
    bytes_total: u64,
}

impl Flow {
    fn new(app: AppHandle) -> Self {
        let log_file = log_path();
        {
            let state = app.state::<AppState>();
            *state.log_path.lock().unwrap() = Some(log_file.clone());
            state.lines.lock().unwrap().clear();
        }
        Self {
            app,
            log_file,
            percent: 0,
            bytes_done: 0,
            bytes_total: PAYLOAD.len() as u64,
        }
    }

    fn log(&self, stage: &str, message: &str) {
        let line = append_log(&self.log_file, stage, message);
        self.app
            .state::<AppState>()
            .lines
            .lock()
            .unwrap()
            .push(line);
    }

    fn emit(&self, stage: &str, status: &str, can_close: bool) {
        let state = self.app.state::<AppState>();
        let payload = Progress {
            stage: stage.to_string(),
            percent: self.percent,
            bytes_done: self.bytes_done,
            bytes_total: self.bytes_total,
            status: status.to_string(),
            log_lines: state.lines.lock().unwrap().clone(),
            log_path: Some(self.log_file.display().to_string()),
            can_close,
        };
        let _ = self.app.emit("installer-progress", payload);
    }

    fn fail(&mut self, err: InstallError) {
        self.log("error", &format!("{err:?}"));
        let message = err.friendly();
        self.emit("error", &message, true);
    }
}

// ---------------------------------------------------------------------------
// Install flow
// ---------------------------------------------------------------------------

/// Total size of files under `dir`, optionally only those modified at
/// or after `since`.
fn sum_file_sizes(dir: &Path, since: Option<SystemTime>) -> u64 {
    let mut total: u64 = 0;
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(metadata) = entry.metadata() else {
                continue;
            };
            if metadata.is_dir() {
                stack.push(path);
            } else if since
                .map(|t| metadata.modified().map(|mtime| mtime >= t).unwrap_or(false))
                .unwrap_or(true)
            {
                total += metadata.len();
            }
        }
    }
    total
}

/// Total size of every file under `dir`, whatever its timestamps.
fn dir_bytes(dir: &Path) -> u64 {
    sum_file_sizes(dir, None)
}

/// Total size of files under `dir` modified at or after `since`: on an
/// overwrite install, the files actually rewritten.
fn touched_bytes(dir: &Path, since: SystemTime) -> u64 {
    sum_file_sizes(dir, Some(since))
}

fn extract_payload(flow: &mut Flow, version: &str) -> Result<PathBuf, InstallError> {
    let dest = payload_extract_path(version);
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|_| InstallError::ExtractFailed)?;
    }
    flow.log(
        "extract",
        &format!(
            "writing payload {} bytes -> {}",
            PAYLOAD.len(),
            dest.display()
        ),
    );
    flow.percent = 0;
    flow.emit("extract", "Đang chuẩn bị…", false);

    let mut file = std::fs::File::create(&dest).map_err(|_| InstallError::ExtractFailed)?;
    let total = PAYLOAD.len() as u64;
    let mut written: u64 = 0;
    let mut last_percent = 0u32;
    for chunk in PAYLOAD.chunks(1024 * 1024) {
        file.write_all(chunk)
            .map_err(|_| InstallError::ExtractFailed)?;
        written += chunk.len() as u64;
        flow.bytes_done = written;
        flow.bytes_total = total;
        let percent = if total > 0 {
            (written * EXTRACT_END_PERCENT as u64 / total) as u32
        } else {
            EXTRACT_END_PERCENT
        };
        if percent != last_percent {
            last_percent = percent;
            flow.percent = percent;
            flow.emit("extract", "Đang chuẩn bị…", false);
        }
    }
    drop(file);
    flow.percent = EXTRACT_END_PERCENT;
    flow.log("extract", &format!("payload written: {written} bytes"));
    Ok(dest)
}

fn run_install_inner(flow: &mut Flow) -> Result<(), InstallError> {
    let manifest = manifest();
    flow.log(
        "start",
        &format!(
            "payloadVersion={} expectedBytes={} expectedFiles={} payloadBytes={}",
            manifest.payload_version,
            manifest.expected_bytes,
            manifest.expected_files,
            PAYLOAD.len()
        ),
    );

    // Stage 1: extract the embedded payload to a real file NSIS can run.
    let payload_path = extract_payload(flow, &manifest.payload_version)?;

    // Stage 2: run the payload silently and watch the install directory.
    flow.percent = INSTALL_START_PERCENT;
    flow.emit("install", "Đang cài đặt…", false);
    let dir = install_dir();
    // Bytes already present before the payload runs: ~0 on a fresh
    // install, ~expectedBytes on an overwrite install.
    let baseline = dir_bytes(&dir);
    flow.log(
        "install",
        &format!("install-dir baseline: {baseline} bytes"),
    );
    let spawn_time = SystemTime::now();
    flow.log(
        "install",
        &format!(
            "spawning {} /S (install dir {})",
            payload_path.display(),
            dir.display()
        ),
    );
    let mut child = std::process::Command::new(&payload_path)
        .arg("/S")
        .spawn()
        .map_err(|_| InstallError::SpawnFailed)?;

    let shortcut = desktop_shortcut();
    let mut last_percent = flow.percent;
    let status = loop {
        if spawn_time.elapsed().unwrap_or_default() >= INSTALL_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            flow.log("install", "timeout after 20 minutes; payload killed");
            return Err(InstallError::Timeout);
        }

        let total_now = dir_bytes(&dir);
        let touched = touched_bytes(&dir, spawn_time);
        let expected = manifest.expected_bytes;
        // Progress signal. NSIS extracts files with their build-time
        // stamps (SetDateSave stays on in the payload template), so
        // "recently modified" alone can miss a fresh install entirely.
        // Directory growth against the pre-spawn baseline is
        // stamp-independent and is the primary signal; the
        // touched-bytes ratio covers the overwrite case, where the
        // total barely moves but files are rewritten one by one.
        let ratio = if expected > 0 {
            let span = expected.saturating_sub(baseline);
            let growth = if span > expected / 20 {
                (total_now.saturating_sub(baseline) as f64 / span as f64).min(1.0)
            } else {
                0.0
            };
            let touched_ratio = (touched.min(expected) as f64 / expected as f64).min(1.0);
            growth.max(touched_ratio)
        } else {
            0.0
        };
        let mut percent = if expected > 0 {
            INSTALL_START_PERCENT + (INSTALL_SPAN_PERCENT as f64 * ratio) as u32
        } else {
            INSTALL_START_PERCENT
        };
        if let Some(link) = &shortcut {
            if link.exists() {
                percent = percent.max(SHORTCUT_ANCHOR_PERCENT);
            }
        }
        percent = percent.min(SHORTCUT_ANCHOR_PERCENT);
        // Bytes for the UI's "N of M MB" readout: effective installed
        // bytes on the same ratio, so the number and the bar agree.
        flow.bytes_done = if expected > 0 {
            let span = expected.saturating_sub(baseline);
            (baseline + (span as f64 * ratio) as u64).min(expected)
        } else {
            total_now
        };
        flow.bytes_total = if expected > 0 {
            expected
        } else {
            PAYLOAD.len() as u64
        };
        if percent != last_percent {
            last_percent = percent;
            flow.percent = percent;
            flow.log(
                "install",
                &format!(
                    "dirBytes={total_now} touchedBytes={touched} ratio={ratio:.3} percent={percent}"
                ),
            );
            flow.emit("install", "Đang cài đặt…", false);
        }

        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => std::thread::sleep(POLL_INTERVAL),
            Err(_) => return Err(InstallError::WaitFailed),
        }
    };

    let code = status.code().unwrap_or(-1);
    flow.log("install", &format!("payload exit code {code}"));
    if !status.success() {
        return Err(InstallError::PayloadFailed(code));
    }
    if !dir.join("dias-desktop.exe").is_file() {
        return Err(InstallError::MissingExe);
    }

    // Stage 3: finalize — report done, launch Dias, leave quietly.
    if manifest.expected_bytes > 0 {
        flow.bytes_done = manifest.expected_bytes;
        flow.bytes_total = manifest.expected_bytes;
    }
    flow.percent = 100;
    flow.emit("finalize", "Sắp xong…", false);
    flow.log("finalize", "dias-desktop.exe present; install complete");
    flow.emit("done", "Hoàn tất", true);

    let exe = dir.join("dias-desktop.exe");
    match std::process::Command::new(&exe).spawn() {
        Ok(_) => flow.log("finalize", &format!("launched {}", exe.display())),
        Err(e) => flow.log("finalize", &format!("launch failed: {e}")),
    }
    std::thread::sleep(Duration::from_millis(900));
    flow.app.exit(0);
    Ok(())
}

fn begin_install(app: AppHandle) {
    {
        let state = app.state::<AppState>();
        if state.running.swap(true, Ordering::SeqCst) {
            return; // a run is already in flight; start/retry is a no-op
        }
    }
    std::thread::spawn(move || {
        let mut flow = Flow::new(app.clone());
        if let Err(err) = run_install_inner(&mut flow) {
            flow.fail(err);
        }
        app.state::<AppState>()
            .running
            .store(false, Ordering::SeqCst);
    });
}

// ---------------------------------------------------------------------------
// Tauri commands
// ---------------------------------------------------------------------------

#[tauri::command]
fn start_install(app: AppHandle) {
    begin_install(app);
}

#[tauri::command]
fn retry_install(app: AppHandle) {
    begin_install(app);
}

#[tauri::command]
fn open_log(state: State<'_, AppState>) {
    let path = state.log_path.lock().unwrap().clone();
    if let Some(path) = path {
        open_path(&path);
    }
}

#[tauri::command]
fn close_app(app: AppHandle) {
    app.exit(0);
}

#[cfg(target_os = "windows")]
fn open_path(path: &Path) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", &path.display().to_string()])
        .spawn();
}

#[cfg(not(target_os = "windows"))]
fn open_path(path: &Path) {
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

// ---------------------------------------------------------------------------
// Passthrough: updater / silent callers hand their flags straight to the
// payload — no window, exit code preserved.
// ---------------------------------------------------------------------------

fn run_passthrough(args: &[String]) -> i32 {
    let dest = payload_extract_path(&manifest().payload_version);
    if let Some(parent) = dest.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return 1;
        }
    }
    if std::fs::write(&dest, PAYLOAD).is_err() {
        return 1;
    }
    match std::process::Command::new(&dest).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(_) => 1,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let passthrough = args[1..].iter().any(|arg| {
        let upper = arg.to_ascii_uppercase();
        upper == "/S" || upper == "/P" || upper == "/UPDATE"
    });
    if passthrough {
        std::process::exit(run_passthrough(&args[1..]));
    }

    tauri::Builder::default()
        .manage(AppState::default())
        .invoke_handler(tauri::generate_handler![
            start_install,
            retry_install,
            open_log,
            close_app
        ])
        .setup(|app| {
            // No Install button: the flow starts with the window.
            begin_install(app.handle().clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Dias Setup");
}
