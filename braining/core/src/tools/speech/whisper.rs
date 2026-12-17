//! whisper.cpp — optional local speech-to-text. Discovery only:
//! Dias never downloads a whisper binary or a model. When a
//! whisper.cpp binary and at least one `ggml-*.bin` model already
//! exist on the machine, whisper.cpp becomes the first (keyless,
//! offline) tier of `speech_transcribe`; otherwise it simply does
//! not exist as far as the tool is concerned.
//!
//! Binary discovery: `$DIAS_WHISPER_BIN` (explicit path) first,
//! then `whisper-cli` / `whisper-cpp` on PATH. The bare name
//! `whisper` is deliberately NOT searched on PATH: that name is
//! usually OpenAI's Python whisper package, whose CLI is entirely
//! different (`whisper <file> --model …` writing its own formats);
//! a bare `whisper` binary is only ever used when the user points
//! `DIAS_WHISPER_BIN` at it explicitly.
//!
//! Model discovery: `$DIAS_WHISPER_MODEL` (explicit path) first,
//! then `ggml-*.bin` files under `$DIAS_HOME/models/`,
//! `$DIAS_HOME/models/whisper/`, `~/.local/share/whisper.cpp/`,
//! `~/.cache/whisper.cpp/`, `/usr/local/share/whisper.cpp/`,
//! `/usr/share/whisper.cpp/`, and the directory containing the
//! discovered binary. When several models are found, the choice
//! is deterministic by tier — large-v3-turbo > large-v3 > medium
//! > small > base > tiny > any other `ggml-*.bin` — and, within
//! one tier, by sub-rank: the q5 variant first, then q8, then
//! the unquantised build, then any other variant by file name.
//! The sub-rank follows Dias's bench2 measurement (14 fixed
//! samples, `language=auto` exactly as Dias sends it): mean
//! Vietnamese word-error rate fell from 35.8% on base to 15.6%
//! on large-v3-turbo-q5_0, and the three turbo builds tied on
//! word-error rate, so q5_0 wins on cost — 574 MB on disk,
//! 751 MB resident, 2.0 s to load.
//!
//! whisper.cpp consumes 16 kHz mono WAV. A non-WAV input is
//! converted with ffmpeg into a scratch WAV first; without ffmpeg
//! a non-WAV input is a tier error (the `auto` chain can still
//! fall through to the provider tier). ffmpeg discovery:
//! `$DIAS_FFMPEG_BIN` override, then PATH, then the places Dias's
//! own stack puts one — `$DIAS_HOME/bin` (where Dias keeps its
//! node runtime) and the browser sidecar's Playwright registry,
//! whose ffmpeg build otherwise sits on the machine undiscovered,
//! so a stock install with no system ffmpeg still converts. The
//! transcript is read from the `-oj` JSON
//! output (`transcription`/`segments` text + detected language),
//! falling back to the plain `.txt` output. Empty or unparseable
//! output is an error — a transcript is never invented.
//!
//! Each transcription first tries the warm path
//! ([`super::whisper_server`]): when a `whisper-server` binary
//! is discovered, a resident server keeps the model loaded
//! between requests. Any warm failure falls back to spawning
//! `whisper-cli` for that request, exactly as before the warm
//! path existed. Both paths decode greedily (`-bs 1 -bo 1` on
//! the CLI; the server's own default strategy): beam search
//! measured 4–5× slower with no accuracy gain on dictation-style
//! clips, and one strategy keeps the two paths' transcripts in
//! agreement.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::server::state::dias_home_dir;
use crate::tools::ToolError;

use super::native::find_on_path;

/// Generous cap for a local transcription: a 25 MB clip can be
/// far longer than the provider route's 120 s HTTP budget.
const RUN_TIMEOUT: Duration = Duration::from_secs(300);
/// Cap for the ffmpeg conversion step.
const CONVERT_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct WhisperInstall {
    pub binary: PathBuf,
    pub model: PathBuf,
}

impl WhisperInstall {
    /// The model name reported in tool results: the ggml file name.
    pub fn model_name(&self) -> String {
        self.model
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

/// An explicit env override (`DIAS_WHISPER_BIN` /
/// `DIAS_WHISPER_MODEL` / `DIAS_FFMPEG_BIN`): present and naming a
/// real file → that file; present but not a file → `None` (the
/// override is authoritative — a typo must surface as "not
/// found", not silently fall through to some other binary);
/// absent/empty → `None` here and the caller keeps searching.
pub(super) fn env_override_path(key: &str) -> Option<Option<PathBuf>> {
    let raw = std::env::var(key).ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let p = PathBuf::from(raw);
    Some(if p.is_file() { Some(p) } else { None })
}

/// The whisper.cpp binary: env override, then PATH
/// (`whisper-cli`, `whisper-cpp` — never bare `whisper`, see the
/// module docs).
pub fn discover_binary() -> Option<PathBuf> {
    if let Some(found) = env_override_path("DIAS_WHISPER_BIN") {
        return found;
    }
    find_on_path("whisper-cli").or_else(|| find_on_path("whisper-cpp"))
}

/// Model tier rank (lower wins) from a `ggml-*.bin` file name.
fn model_rank(file_name: &str) -> usize {
    let n = file_name.to_ascii_lowercase();
    // Order matters: "large-v3-turbo" also contains "large-v3".
    for (i, tier) in [
        "large-v3-turbo",
        "large-v3",
        "medium",
        "small",
        "base",
        "tiny",
    ]
    .iter()
    .enumerate()
    {
        if n.contains(tier) {
            return i;
        }
    }
    6
}

/// Variant sub-rank within one tier (lower wins), from a
/// `ggml-*.bin` file name. Bench2 (see the module docs) found
/// the turbo variants tied on accuracy, so the order is by
/// cost: q5 (smallest, least resident memory) first, then q8,
/// then the unquantised build; any other quantised variant
/// ranks last and falls back to the file-name tie-break.
fn model_sub_rank(file_name: &str) -> usize {
    let n = file_name.to_ascii_lowercase();
    if n.contains("q5") {
        0
    } else if n.contains("q8") {
        1
    } else if n.contains("-q") {
        3
    } else {
        2
    }
}

/// `ggml-*.bin` files in one directory.
fn models_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .map(|s| s.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default();
            name.starts_with("ggml-") && name.ends_with(".bin")
        })
        .collect()
}

/// Directories searched for models under an explicit DIAS home.
fn model_dirs(home: &Path, binary: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![home.join("models"), home.join("models").join("whisper")];
    if let Some(user_home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(user_home.join(".local").join("share").join("whisper.cpp"));
        dirs.push(user_home.join(".cache").join("whisper.cpp"));
    }
    dirs.push(PathBuf::from("/usr/local/share/whisper.cpp"));
    dirs.push(PathBuf::from("/usr/share/whisper.cpp"));
    if let Some(parent) = binary.and_then(|b| b.parent()) {
        dirs.push(parent.to_path_buf());
    }
    dirs
}

/// The model: env override, then the best-tier `ggml-*.bin`
/// across the search directories (ties break by variant
/// sub-rank — q5, then q8, then unquantised, then the rest —
/// then file name, then path, so the choice is stable).
pub fn discover_model_in(home: &Path, binary: Option<&Path>) -> Option<PathBuf> {
    if let Some(found) = env_override_path("DIAS_WHISPER_MODEL") {
        return found;
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    for dir in model_dirs(home, binary) {
        candidates.extend(models_in(&dir));
    }
    candidates.sort_by(|a, b| {
        let name = |p: &Path| {
            p.file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        model_rank(&name(a))
            .cmp(&model_rank(&name(b)))
            .then_with(|| model_sub_rank(&name(a)).cmp(&model_sub_rank(&name(b))))
            .then_with(|| name(a).cmp(&name(b)))
            .then_with(|| a.cmp(b))
    });
    candidates.dedup();
    candidates.into_iter().next()
}

/// Discover a whisper.cpp install under an explicit DIAS home
/// (the pure core of `discover`, so tests drive it with a temp
/// home).
pub fn discover_in(home: &Path) -> Option<WhisperInstall> {
    let binary = discover_binary()?;
    let model = discover_model_in(home, Some(&binary))?;
    Some(WhisperInstall { binary, model })
}

pub fn discover() -> Option<WhisperInstall> {
    // Cheap filesystem probe; intentionally not cached so that a
    // user dropping a model into place sees it without a restart.
    discover_in(&dias_home_dir())
}

/// One honest sentence (plus the fix) for why the whisper tier
/// cannot run right now — used by the tool error, the `auto`
/// failure list, and `transcribe_availability` alike. Always
/// names both halves of the install (binary + model) so the
/// remediation is complete whichever half is missing.
pub fn missing_message() -> String {
    let binary = discover_binary();
    let model = discover_model_in(&dias_home_dir(), binary.as_deref());
    let missing = match (binary.is_some(), model.is_some()) {
        (false, false) => "no whisper-cli binary and no ggml model were found",
        (false, true) => "no whisper-cli binary was found",
        (true, false) => "no ggml model was found",
        (true, true) => "whisper.cpp is not available",
    };
    format!(
        "whisper.cpp (local STT) is unavailable: {missing}. Install whisper.cpp so \
         'whisper-cli' is on PATH (or set DIAS_WHISPER_BIN to the binary) and place a \
         ggml-*.bin model in $DIAS_HOME/models/ (or set DIAS_WHISPER_MODEL to one)"
    )
}

/// The ffmpeg binary for the WAV conversion: env override, then
/// PATH, then the fallback locations Dias's own stack uses
/// (`ffmpeg_fallback_in`).
fn discover_ffmpeg() -> Option<PathBuf> {
    if let Some(found) = env_override_path("DIAS_FFMPEG_BIN") {
        return found;
    }
    if let Some(p) = dias_video::discover_ffmpeg() {
        return Some(p);
    }
    ffmpeg_fallback_in(
        &dias_home_dir(),
        playwright_registry_root().as_deref(),
        std::env::consts::OS,
    )
}

/// Root of the Playwright browser registry the browser sidecar
/// installs into (its ffmpeg build lives there too):
/// `~/.cache/ms-playwright` (Linux), `~/Library/Caches/ms-playwright`
/// (macOS), `%LOCALAPPDATA%\ms-playwright` (Windows).
fn playwright_registry_root() -> Option<PathBuf> {
    match std::env::consts::OS {
        "windows" => {
            std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("ms-playwright"))
        }
        "macos" => std::env::var_os("HOME").map(|h| {
            PathBuf::from(h)
                .join("Library")
                .join("Caches")
                .join("ms-playwright")
        }),
        _ => std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(".cache").join("ms-playwright")),
    }
}

/// Fallback ffmpeg locations, probed after PATH: Dias's own bin
/// dir (`$DIAS_HOME/bin`) and the browser sidecar's Playwright
/// registry (`ffmpeg-<build>/ffmpeg-<platform>`). Pure over its
/// roots so tests drive it with temp dirs. Registry candidates
/// sort by directory name descending so the newest build wins.
fn ffmpeg_fallback_in(
    dias_home: &Path,
    registry_root: Option<&Path>,
    os: &str,
) -> Option<PathBuf> {
    let (bin_name, registry_name) = match os {
        "windows" => ("ffmpeg.exe", "ffmpeg-win64.exe"),
        "macos" => ("ffmpeg", "ffmpeg-mac"),
        _ => ("ffmpeg", "ffmpeg-linux"),
    };
    let in_bin = dias_home.join("bin").join(bin_name);
    if in_bin.is_file() {
        return Some(in_bin);
    }
    let root = registry_root?;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with("ffmpeg-"))
                .unwrap_or(false)
        })
        .collect();
    dirs.sort_by(|a, b| b.file_name().cmp(&a.file_name()));
    dirs.into_iter()
        .map(|d| d.join(registry_name))
        .find(|p| p.is_file())
}

/// Run a subprocess with a timeout, capturing its output.
async fn run_timed(
    program: &Path,
    args: &[String],
    timeout: Duration,
    what: &str,
) -> Result<std::process::Output, ToolError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| {
        ToolError::Other(format!("{what}: cannot start {}: {e}", program.display()))
    })?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(ToolError::Other(format!("{what}: {e}"))),
        Err(_) => Err(ToolError::Timeout(timeout.as_secs())),
    }
}

fn stderr_tail(out: &std::process::Output, cap: usize) -> String {
    let s = String::from_utf8_lossy(&out.stderr);
    let s = s.trim();
    s.chars().take(cap).collect()
}

/// The transcript of a successful whisper.cpp run.
pub struct WhisperOutcome {
    pub text: String,
    pub language: Option<String>,
}

/// Language code for `whisper-cli -l`: the hint's primary subtag
/// (`vi-VN` → `vi`), or `auto` when there is no hint.
pub(super) fn whisper_lang(hint: Option<&str>) -> String {
    match hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(h) => h.split(['-', '_']).next().unwrap_or(h).to_ascii_lowercase(),
        None => "auto".to_string(),
    }
}

/// Parse whisper.cpp's `-oj` JSON: text joined from the
/// `transcription` array (current whisper.cpp) or a `segments`
/// array, else a top-level `text`; language from
/// `result.language` / `language` when present. `None` when the
/// JSON does not parse or carries no non-empty text.
fn parse_whisper_json(raw: &str, hint: Option<&str>) -> Option<WhisperOutcome> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let join_texts = |arr: &Vec<Value>| -> String {
        arr.iter()
            .filter_map(|s| s.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("")
    };
    let mut text = String::new();
    if let Some(arr) = v.get("transcription").and_then(Value::as_array) {
        text = join_texts(arr);
    }
    if text.trim().is_empty() {
        if let Some(arr) = v.get("segments").and_then(Value::as_array) {
            text = join_texts(arr);
        }
    }
    if text.trim().is_empty() {
        if let Some(t) = v.get("text").and_then(Value::as_str) {
            text = t.to_string();
        }
    }
    let text = text.trim().to_string();
    if text.is_empty() {
        return None;
    }
    let language = v
        .get("result")
        .and_then(|r| r.get("language"))
        .and_then(Value::as_str)
        .or_else(|| v.get("language").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| hint.map(|h| h.to_string()));
    Some(WhisperOutcome { text, language })
}

/// Transcribe one file with a discovered whisper.cpp install.
/// `language` is an optional ISO hint; without one whisper
/// auto-detects (Vietnamese included — nothing here assumes
/// English).
/// Priority for the warm pool's fair queue: meeting chunks jump
/// Normal dictation when slots are contended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranscribePriority {
    Normal,
    Meeting,
}

/// Per-request context for the warm pool: which bot is asking
/// (fairness key; `None` = the shared "anon" key) and its priority.
#[derive(Debug, Clone)]
pub struct TranscribeCtx {
    pub bot_id: Option<String>,
    pub priority: TranscribePriority,
}

impl Default for TranscribeCtx {
    fn default() -> Self {
        Self { bot_id: None, priority: TranscribePriority::Normal }
    }
}

pub async fn transcribe(
    install: &WhisperInstall,
    audio_path: &Path,
    language: Option<&str>,
) -> Result<WhisperOutcome, ToolError> {
    transcribe_ctx(install, audio_path, language, &TranscribeCtx::default()).await
}

pub async fn transcribe_ctx(
    install: &WhisperInstall,
    audio_path: &Path,
    language: Option<&str>,
    ctx: &TranscribeCtx,
) -> Result<WhisperOutcome, ToolError> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let tmp = std::env::temp_dir().join(format!("dias-whisper-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&tmp)
        .map_err(|e| ToolError::Other(format!("create whisper scratch dir: {e}")))?;
    let result = transcribe_inner(install, audio_path, language, &tmp, ctx).await;
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

async fn transcribe_inner(
    install: &WhisperInstall,
    audio_path: &Path,
    language: Option<&str>,
    tmp: &Path,
    ctx: &TranscribeCtx,
) -> Result<WhisperOutcome, ToolError> {
    // whisper.cpp needs 16 kHz mono WAV: a `.wav` input goes in
    // as-is; anything else is converted with ffmpeg first.
    let ext = audio_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let wav_path: PathBuf = if ext == "wav" {
        audio_path.to_path_buf()
    } else {
        let ffmpeg = discover_ffmpeg().ok_or_else(|| {
            ToolError::Other(format!(
                "whisper.cpp needs 16 kHz mono WAV input and '{}' is not a .wav file, \
                 but no ffmpeg was found to convert it (looked on PATH, in \
                 $DIAS_HOME/bin and in the browser sidecar's Playwright registry; \
                 set DIAS_FFMPEG_BIN or install ffmpeg); the provider STT tier \
                 does not need ffmpeg",
                audio_path.display()
            ))
        })?;
        let converted = tmp.join("input.wav");
        let args: Vec<String> = vec![
            "-y".to_string(),
            "-i".to_string(),
            audio_path.to_string_lossy().into_owned(),
            "-ar".to_string(),
            "16000".to_string(),
            "-ac".to_string(),
            "1".to_string(),
            converted.to_string_lossy().into_owned(),
        ];
        let out = run_timed(&ffmpeg, &args, CONVERT_TIMEOUT, "ffmpeg conversion").await?;
        if !out.status.success() {
            return Err(ToolError::Other(format!(
                "ffmpeg conversion to WAV failed ({}): {}",
                out.status,
                stderr_tail(&out, 300)
            )));
        }
        converted
    };

    // Warm path first: a resident whisper-server (when one is
    // discovered) already holds the model, so the request skips
    // the per-call load. Any warm failure falls back to the cold
    // spawn below; a definitive warm answer — including "no
    // speech in this clip" — returns here and is never re-run.
    if !super::whisper_server::warm_disabled()
        && super::whisper_server::discover_server_binary(install).is_some()
    {
        match super::whisper_server::transcribe_warm(install, &wav_path, language, ctx).await {
            Ok(outcome) => return Ok(outcome),
            Err(super::whisper_server::WarmFailure::Fatal(e)) => return Err(e),
            Err(super::whisper_server::WarmFailure::Fallback(_)) => {}
        }
    }

    let prefix = tmp.join("out");
    let args: Vec<String> = vec![
        "-m".to_string(),
        install.model.to_string_lossy().into_owned(),
        "-f".to_string(),
        wav_path.to_string_lossy().into_owned(),
        "-l".to_string(),
        whisper_lang(language),
        // Greedy decoding, matching the warm server's default
        // strategy: beam search measured 4–5× slower with no
        // accuracy gain on dictation-style clips.
        "-bs".to_string(),
        "1".to_string(),
        "-bo".to_string(),
        "1".to_string(),
        "-oj".to_string(),
        "-of".to_string(),
        prefix.to_string_lossy().into_owned(),
    ];
    let out = run_timed(&install.binary, &args, RUN_TIMEOUT, "whisper-cli").await?;
    if !out.status.success() {
        return Err(ToolError::Other(format!(
            "whisper-cli failed ({}): {}",
            out.status,
            stderr_tail(&out, 300)
        )));
    }

    // Preferred: the JSON output (text + detected language).
    let json_path = PathBuf::from(format!("{}.json", prefix.display()));
    if let Ok(raw) = std::fs::read_to_string(&json_path) {
        if let Some(outcome) = parse_whisper_json(&raw, language) {
            return Ok(outcome);
        }
    }
    // Fallback: the plain-text output (language = the hint).
    let txt_path = PathBuf::from(format!("{}.txt", prefix.display()));
    if let Ok(raw) = std::fs::read_to_string(&txt_path) {
        let text = raw.trim().to_string();
        if !text.is_empty() {
            return Ok(WhisperOutcome {
                text,
                language: language.map(|h| h.to_string()),
            });
        }
    }
    Err(ToolError::Other(
        "whisper-cli ran but produced no readable transcript (no parseable .json \
         or non-empty .txt output); refusing to invent one"
            .to_string(),
    ))
}

#[cfg(test)]
#[path = "whisper_tests.rs"]
mod tests;
