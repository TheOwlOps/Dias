//! OS-native TTS engines — the offline fallback tier. Each engine
//! is a program the operating system already ships (or a common
//! package on Linux); Boom shells out to it with the text in a
//! file and every parameter as a discrete argv entry, so no text
//! or voice name is ever interpolated into a shell command line.
//!
//! * Windows: SAPI through `powershell.exe` + a fixed
//!   `System.Speech` script; the text file and output path travel
//!   as script parameters.
//! * macOS: `say` (WAVE output, `-v` voice, `-r` words/minute).
//! * Linux: `espeak-ng` (falling back to `espeak`) writing a WAV.
//!
//! Detection happens at call time and is cached per process. When
//! no engine exists the error says what to install instead of
//! pretending to speak.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use crate::tools::ToolError;

const RUN_TIMEOUT: Duration = Duration::from_secs(120);
const ENUM_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsEngine {
    /// Windows SAPI via PowerShell.
    Sapi,
    /// macOS `say`.
    Say,
    /// Linux espeak-ng / espeak (the resolved program name).
    Espeak(&'static str),
}

impl OsEngine {
    pub fn id(&self) -> &'static str {
        match self {
            OsEngine::Sapi => "sapi",
            OsEngine::Say => "say",
            OsEngine::Espeak(_) => "espeak",
        }
    }
    /// File extension of the audio this engine writes.
    pub fn extension(&self) -> &'static str {
        "wav"
    }
}

/// Find a program on PATH (with `.exe` variants on Windows).
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    let candidates: Vec<String> = if cfg!(windows) {
        vec![format!("{name}.exe"), name.to_string()]
    } else {
        vec![name.to_string()]
    };
    for dir in std::env::split_paths(&path_var) {
        for cand in &candidates {
            let p = dir.join(cand);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Detect the OS engine for an OS family, given a PATH lookup —
/// split from the cache so tests can drive every branch.
pub fn detect_with<F>(os: &str, lookup: &F) -> Option<OsEngine>
where
    F: Fn(&str) -> Option<PathBuf>,
{
    match os {
        "windows" => lookup("powershell").map(|_| OsEngine::Sapi),
        "macos" => lookup("say").map(|_| OsEngine::Say),
        _ => {
            if lookup("espeak-ng").is_some() {
                Some(OsEngine::Espeak("espeak-ng"))
            } else if lookup("espeak").is_some() {
                Some(OsEngine::Espeak("espeak"))
            } else {
                None
            }
        }
    }
}

/// The process-cached probe.
pub fn probe_os_engine() -> Option<OsEngine> {
    static CACHE: OnceLock<Option<OsEngine>> = OnceLock::new();
    *CACHE.get_or_init(|| detect_with(std::env::consts::OS, &find_on_path))
}

/// What to tell the user when no local engine exists.
pub fn no_engine_message() -> String {
    match std::env::consts::OS {
        "windows" => "no offline TTS engine found: Windows SAPI is reached through \
                      powershell.exe, which was not found on PATH"
            .to_string(),
        "macos" => "no offline TTS engine found: the macOS 'say' command was not \
                    found on PATH"
            .to_string(),
        _ => "no offline TTS engine on this machine: install espeak-ng \
              (e.g. 'apt install espeak-ng', 'dnf install espeak-ng' or \
              'brew install espeak-ng'), or use the Edge engine with an \
              internet connection"
            .to_string(),
    }
}

/// Map a signed percent rate to words per minute (175 wpm base,
/// clamped to a sane speaking range).
pub fn rate_percent_to_wpm(pct: f64) -> u32 {
    let wpm = 175.0 * (1.0 + pct / 100.0);
    wpm.round().clamp(60.0, 450.0) as u32
}

/// Map a signed percent rate to the SAPI −10..=+10 scale.
pub fn rate_percent_to_sapi(pct: f64) -> i32 {
    (pct / 10.0).round().clamp(-10.0, 10.0) as i32
}

/// Parse a rate string like `+20%` / `-10%` / `0%` to a percent
/// number. `None` input means the default (+0%).
pub fn parse_rate_percent(rate: Option<&str>) -> Result<f64, ToolError> {
    let Some(raw) = rate.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0.0);
    };
    let num = raw.strip_suffix('%').unwrap_or(raw);
    num.parse::<f64>()
        .map_err(|_| {
            ToolError::InvalidArgs(format!(
                "rate must be a signed percent like '+20%' or '-10%', got '{raw}'"
            ))
        })
        .and_then(|v| {
            if (-90.0..=200.0).contains(&v) {
                Ok(v)
            } else {
                Err(ToolError::InvalidArgs(format!(
                    "rate {v}% is outside the supported -90%..+200% range"
                )))
            }
        })
}

/// Run a subprocess with a timeout, capturing stderr for honest
/// error reporting. Returns the exit success.
async fn run_capture(
    program: &Path,
    args: &[String],
    stdin_text: Option<&str>,
    timeout: Duration,
    what: &str,
) -> Result<std::process::Output, ToolError> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .stdin(if stdin_text.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::Other(format!("{what}: cannot start {}: {e}", program.display())))?;
    if let Some(text) = stdin_text {
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            let _ = stdin.write_all(text.as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
    }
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

/// The fixed SAPI script. Everything variable arrives as a named
/// parameter; the text itself travels in a file the script reads
/// as UTF-8. An explicitly requested voice that is not installed
/// fails the script (non-zero exit) rather than silently speaking
/// with a different voice.
const SAPI_SCRIPT: &str = "\
param([string]$TextFile,[string]$OutFile,[string]$Voice,[int]$Rate)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
if ($Voice) { $s.SelectVoice($Voice) }
$s.Rate = $Rate
$s.SetOutputToWaveFile($OutFile)
$text = [System.IO.File]::ReadAllText($TextFile, [System.Text.Encoding]::UTF8)
$s.Speak($text)
$s.Dispose()
";

/// Synthesize with the OS engine into `out_path` (its parent must
/// exist). `voice` semantics are per engine: SAPI/`say` take an
/// installed voice NAME; espeak takes a voice/language code.
pub async fn speak_native(
    engine: OsEngine,
    text: &str,
    voice: Option<&str>,
    rate_pct: f64,
    out_path: &Path,
) -> Result<(), ToolError> {
    let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let text_file = parent.join(format!(".tts-text-{stamp}.txt"));
    std::fs::write(&text_file, text)
        .map_err(|e| ToolError::Other(format!("write TTS text file: {e}")))?;
    let result = speak_native_inner(engine, voice, rate_pct, out_path, &text_file).await;
    let _ = std::fs::remove_file(&text_file);
    result
}

async fn speak_native_inner(
    engine: OsEngine,
    voice: Option<&str>,
    rate_pct: f64,
    out_path: &Path,
    text_file: &Path,
) -> Result<(), ToolError> {
    let out_s = out_path.to_string_lossy().into_owned();
    let text_s = text_file.to_string_lossy().into_owned();
    match engine {
        OsEngine::Sapi => {
            let powershell = find_on_path("powershell").ok_or_else(|| {
                ToolError::Other(no_engine_message())
            })?;
            let script_file = text_file.with_extension("ps1");
            std::fs::write(&script_file, SAPI_SCRIPT)
                .map_err(|e| ToolError::Other(format!("write SAPI script: {e}")))?;
            let mut args = vec![
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-ExecutionPolicy".to_string(),
                "Bypass".to_string(),
                "-File".to_string(),
                script_file.to_string_lossy().into_owned(),
                "-TextFile".to_string(),
                text_s,
                "-OutFile".to_string(),
                out_s,
                "-Rate".to_string(),
                rate_percent_to_sapi(rate_pct).to_string(),
            ];
            if let Some(v) = voice {
                args.push("-Voice".to_string());
                args.push(v.to_string());
            }
            let out = run_capture(&powershell, &args, None, RUN_TIMEOUT, "SAPI speech").await;
            let _ = std::fs::remove_file(&script_file);
            let out = out?;
            if !out.status.success() {
                return Err(ToolError::Other(format!(
                    "SAPI speech failed ({}): {}",
                    out.status,
                    stderr_tail(&out, 300)
                )));
            }
        }
        OsEngine::Say => {
            let say = find_on_path("say").ok_or_else(|| ToolError::Other(no_engine_message()))?;
            let mut args = vec![
                "-o".to_string(),
                out_s,
                "--file-format=WAVE".to_string(),
                "--data-format=LEI16@22050".to_string(),
                "-r".to_string(),
                rate_percent_to_wpm(rate_pct).to_string(),
            ];
            if let Some(v) = voice {
                args.push("-v".to_string());
                args.push(v.to_string());
            }
            args.push("-f".to_string());
            args.push(text_s);
            let out = run_capture(&say, &args, None, RUN_TIMEOUT, "macOS say").await?;
            if !out.status.success() {
                return Err(ToolError::Other(format!(
                    "macOS say failed ({}): {}",
                    out.status,
                    stderr_tail(&out, 300)
                )));
            }
        }
        OsEngine::Espeak(program) => {
            let exe = find_on_path(program).ok_or_else(|| ToolError::Other(no_engine_message()))?;
            let mut args = vec![
                "-s".to_string(),
                rate_percent_to_wpm(rate_pct).to_string(),
                "-w".to_string(),
                out_s,
                "-f".to_string(),
                text_s,
            ];
            if let Some(v) = voice {
                args.push("-v".to_string());
                args.push(v.to_string());
            }
            let out = run_capture(&exe, &args, None, RUN_TIMEOUT, "espeak speech").await?;
            if !out.status.success() {
                return Err(ToolError::Other(format!(
                    "espeak speech failed ({}): {}",
                    out.status,
                    stderr_tail(&out, 300)
                )));
            }
        }
    }
    // The engine claimed success: the file must exist and be a
    // non-trivial WAV, otherwise the success was a lie.
    let bytes = std::fs::read(out_path)
        .map_err(|e| ToolError::Other(format!("native TTS produced no output file: {e}")))?;
    if !looks_like_wav(&bytes) {
        return Err(ToolError::Other(format!(
            "native TTS output is not a valid WAV ({} bytes)",
            bytes.len()
        )));
    }
    Ok(())
}

/// WAV magic + a minimal plausible size.
pub fn looks_like_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 100
        && bytes.starts_with(b"RIFF")
        && bytes.get(8..12) == Some(b"WAVE".as_slice())
}

/// Duration of a WAV from its header byte rate (bytes 28..32) and
/// data size — `None` when the header does not parse.
pub fn wav_duration_secs(bytes: &[u8]) -> Option<f64> {
    if bytes.len() < 44 || !bytes.starts_with(b"RIFF") {
        return None;
    }
    let byte_rate = u32::from_le_bytes(bytes.get(28..32)?.try_into().ok()?) as f64;
    if byte_rate <= 0.0 {
        return None;
    }
    Some((bytes.len().saturating_sub(44)) as f64 / byte_rate)
}

// ---------------------------------------------------------------------------
// Voice enumeration (for speech_voices)
// ---------------------------------------------------------------------------

pub struct NativeVoice {
    pub name: String,
    pub locale: String,
}

/// Static defaults used (and flagged) when enumeration fails.
pub fn default_native_voices(os: &str) -> Vec<NativeVoice> {
    match os {
        "windows" => vec![
            NativeVoice { name: "Microsoft Zira".into(), locale: "en-US".into() },
            NativeVoice { name: "Microsoft David".into(), locale: "en-US".into() },
        ],
        "macos" => vec![NativeVoice { name: "Samantha".into(), locale: "en-US".into() }],
        _ => vec![
            NativeVoice { name: "en".into(), locale: "en".into() },
            NativeVoice { name: "vi".into(), locale: "vi".into() },
        ],
    }
}

/// Enumerate installed voices for the engine; `(voices, is_live)`
/// where `is_live=false` means the flagged static defaults.
pub async fn enumerate_native_voices(engine: OsEngine) -> (Vec<NativeVoice>, bool) {
    let live = match engine {
        OsEngine::Sapi => enum_sapi().await,
        OsEngine::Say => enum_say().await,
        OsEngine::Espeak(program) => enum_espeak(program).await,
    };
    match live {
        Ok(v) if !v.is_empty() => (v, true),
        _ => (default_native_voices(std::env::consts::OS), false),
    }
}

async fn enum_sapi() -> Result<Vec<NativeVoice>, ToolError> {
    let powershell = find_on_path("powershell")
        .ok_or_else(|| ToolError::Other(no_engine_message()))?;
    let script = "\
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$s.GetInstalledVoices() | ForEach-Object { $_.VoiceInfo.Name + '|' + $_.VoiceInfo.Culture.Name }";
    let out = run_capture(
        &powershell,
        &[
            "-NoProfile".to_string(),
            "-NonInteractive".to_string(),
            "-Command".to_string(),
            script.to_string(),
        ],
        None,
        ENUM_TIMEOUT,
        "SAPI voice list",
    )
    .await?;
    if !out.status.success() {
        return Err(ToolError::Other("SAPI voice list failed".to_string()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(text
        .lines()
        .filter_map(|l| {
            let (name, locale) = l.split_once('|')?;
            Some(NativeVoice {
                name: name.trim().to_string(),
                locale: locale.trim().to_string(),
            })
        })
        .filter(|v| !v.name.is_empty())
        .collect())
}

async fn enum_say() -> Result<Vec<NativeVoice>, ToolError> {
    let say = find_on_path("say").ok_or_else(|| ToolError::Other(no_engine_message()))?;
    let out = run_capture(
        &say,
        &["-v".to_string(), "?".to_string()],
        None,
        ENUM_TIMEOUT,
        "say voice list",
    )
    .await?;
    if !out.status.success() {
        return Err(ToolError::Other("say voice list failed".to_string()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_say_voices(&text))
}

/// Parse `say -v '?'` output: `Name<padding>locale # sample`.
/// The name may itself contain spaces, so split off the `#`
/// sample, then take the LAST whitespace token of the head as the
/// locale and the rest as the name.
pub fn parse_say_voices(text: &str) -> Vec<NativeVoice> {
    text.lines()
        .filter_map(|line| {
            let head = line.split(" # ").next().unwrap_or("").trim();
            let (name, locale) = head.rsplit_once(char::is_whitespace)?;
            let locale = locale.trim();
            if !locale.contains('_') {
                return None;
            }
            Some(NativeVoice {
                name: name.trim().to_string(),
                locale: locale.replace('_', "-"),
            })
        })
        .filter(|v| !v.name.is_empty())
        .collect()
}

async fn enum_espeak(program: &str) -> Result<Vec<NativeVoice>, ToolError> {
    let exe = find_on_path(program).ok_or_else(|| ToolError::Other(no_engine_message()))?;
    let out = run_capture(
        &exe,
        &["--voices".to_string()],
        None,
        ENUM_TIMEOUT,
        "espeak voice list",
    )
    .await?;
    if !out.status.success() {
        return Err(ToolError::Other("espeak voice list failed".to_string()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    Ok(parse_espeak_voices(&text))
}

/// Parse `espeak-ng --voices`: columns are
/// `Pty Language Age/Gender VoiceName File Other…`; the first line
/// is a header.
pub fn parse_espeak_voices(text: &str) -> Vec<NativeVoice> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 5 {
                return None;
            }
            Some(NativeVoice {
                locale: cols[1].to_string(),
                name: cols[4].to_string(),
            })
        })
        .filter(|v| !v.name.is_empty())
        .collect()
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
