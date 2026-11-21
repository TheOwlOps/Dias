//! Resident whisper.cpp server — the warm half of the local
//! speech-to-text tier.
//!
//! The cold path in [`super::whisper`] spawns a fresh
//! `whisper-cli` for every transcription, and that process pays
//! the ggml model load every time. whisper.cpp also ships a
//! `whisper-server` binary that loads the model once and serves
//! `POST /inference` over HTTP. When a server binary is
//! discovered next to the CLI (same discovery discipline as the
//! rest of the whisper tier — Boom never downloads either
//! binary), this module supervises one resident server process
//! for the discovered install:
//!
//! - **Lazy spawn** on the first transcription that can use it;
//!   nothing is started at boot, so an install that never
//!   dictates never pays for the resident model.
//! - **Bound to 127.0.0.1** on an ephemeral port; the model is
//!   the same discovered ggml file the CLI path would use. If
//!   the discovered model changes, the resident server is
//!   restarted on the new model.
//! - **Idle reap**: a resident server that goes unused for
//!   `DEFAULT_IDLE_SECS` (override `BOOM_WHISPER_IDLE_SECS`) is
//!   shut down, so the model does not sit in RAM forever.
//! - **A slow load is paid once**: if the model load outlasts
//!   one request's readiness budget, that request falls back to
//!   the cold path but the child stays in its slot still
//!   loading — the next request waits on the same child instead
//!   of paying a fresh load again.
//! - **Failure falls back, never dies**: a server that exits,
//!   refuses a connection, answers an HTTP error or returns
//!   unparseable output is marked dead (and respawned on the
//!   next request), and the request that hit the failure is
//!   served by the cold `whisper-cli` path instead. The one
//!   exception is a successful-but-empty answer (silence): that
//!   is a definitive result, reported with the same honest
//!   error the cold path gives rather than re-running inference.
//! - **Kill switch**: `BOOM_WHISPER_SERVER_DISABLE=1` turns the
//!   warm path off entirely (the `BOOM_TTS_LOCAL_DISABLE`
//!   precedent), leaving today's cold behaviour.
//!
//! Decoding on both whisper paths is greedy (see the cold path's
//! args): measured on the fixed bench set in the voice wave's
//! notes, beam search cost 4–5× the latency of greedy on this
//! class of machine with no accuracy gain on dictation-style
//! clips, and the server's own default decoding is greedy — one
//! strategy on both paths keeps their transcripts in agreement.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::Mutex;

use crate::tools::ToolError;

use super::native::find_on_path;
use super::whisper::{env_override_path, whisper_lang, WhisperInstall, WhisperOutcome};

/// How long a resident server may sit unused before the reaper
/// shuts it down.
const DEFAULT_IDLE_SECS: u64 = 600;
/// How long to wait for a freshly spawned server to answer its
/// health endpoint. Generous: a large model on a slow disk is
/// still loading, not broken.
const READY_TIMEOUT: Duration = Duration::from_secs(120);
/// Cap for one warm inference — the same 300 s the cold path
/// allows a local transcription.
const INFERENCE_TIMEOUT: Duration = Duration::from_secs(300);

/// Why a warm transcription did not produce an outcome.
pub enum WarmFailure {
    /// The warm path could not serve this request (server
    /// missing, dead, or misbehaving); the caller should run
    /// the cold CLI path for it.
    Fallback(ToolError),
    /// The warm path answered definitively (a successful run
    /// with no speech in the clip); re-running inference would
    /// only repeat the same answer more slowly.
    Fatal(ToolError),
}

fn fallback(msg: impl Into<String>) -> WarmFailure {
    let msg = msg.into();
    // Warm-path failures must never be silent: without this line
    // a broken warm path looks exactly like a slow cold path.
    eprintln!("[boom-core] whisper warm path unavailable: {msg}");
    WarmFailure::Fallback(ToolError::Other(msg))
}

/// The kill switch, read per call like `BOOM_TTS_LOCAL_DISABLE`.
pub fn warm_disabled() -> bool {
    std::env::var("BOOM_WHISPER_SERVER_DISABLE")
        .map(|v| v.trim() == "1")
        .unwrap_or(false)
}

fn idle_timeout() -> Duration {
    let secs = std::env::var("BOOM_WHISPER_IDLE_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| (10..=3600).contains(s))
        .unwrap_or(DEFAULT_IDLE_SECS);
    Duration::from_secs(secs)
}

fn server_file_name() -> &'static str {
    if cfg!(windows) {
        "whisper-server.exe"
    } else {
        "whisper-server"
    }
}

/// The server binary sitting next to a given CLI binary (a
/// whisper.cpp build/install ships both in one `bin` dir). Pure
/// over the CLI path so tests drive it with temp dirs.
fn sibling_server_binary(cli_binary: &Path) -> Option<PathBuf> {
    let candidate = cli_binary.parent()?.join(server_file_name());
    candidate.is_file().then_some(candidate)
}

/// The whisper-server binary: env override
/// (`BOOM_WHISPER_SERVER_BIN`, authoritative like the other
/// whisper overrides), then the sibling of the install's CLI
/// binary, then `whisper-server` on PATH.
pub fn discover_server_binary(install: &WhisperInstall) -> Option<PathBuf> {
    if let Some(found) = env_override_path("BOOM_WHISPER_SERVER_BIN") {
        return found;
    }
    sibling_server_binary(&install.binary).or_else(|| find_on_path("whisper-server"))
}

/// Whether the warm path can serve this install at all (server
/// binary discovered, kill switch off) — reported on the speech
/// status route so surfaces can be honest about what a first
/// transcription will cost.
pub fn warm_available(install: &WhisperInstall) -> bool {
    !warm_disabled() && discover_server_binary(install).is_some()
}

// ---------------------------------------------------------------------------
// Supervisor
// ---------------------------------------------------------------------------

struct Running {
    child: tokio::process::Child,
    port: u16,
    model: PathBuf,
    binary: PathBuf,
    last_used: Instant,
    /// Whether the health poll has confirmed this child serves
    /// yet. A slow model load (a loaded machine can stretch it
    /// past one request's wait budget) keeps the child in the
    /// slot unready instead of killing it and paying the load
    /// again on every request.
    ready: bool,
}

struct Supervisor {
    running: Mutex<Option<Running>>,
    resident: AtomicBool,
    reaper_started: AtomicBool,
}

static SUPERVISOR: OnceLock<Supervisor> = OnceLock::new();

fn supervisor() -> &'static Supervisor {
    SUPERVISOR.get_or_init(|| Supervisor {
        running: Mutex::new(None),
        resident: AtomicBool::new(false),
        reaper_started: AtomicBool::new(false),
    })
}

/// Whether a resident server is currently up (spawned and not
/// yet reaped/killed). A status hint, maintained on every state
/// transition; the authoritative liveness check happens inside
/// `ensure_server` on each transcription.
pub fn is_resident() -> bool {
    SUPERVISOR
        .get()
        .map(|s| s.resident.load(Ordering::Relaxed))
        .unwrap_or(false)
}

/// The respawn decision for a resident slot, as a pure function
/// so the truth table is unit-testable: reuse the resident
/// server only when it is alive, serves the wanted model from
/// the wanted binary, and has not sat past the idle limit.
fn should_respawn(
    resident: Option<(&Path, &Path, bool, Duration)>,
    want_model: &Path,
    want_binary: &Path,
    idle_limit: Duration,
) -> bool {
    match resident {
        None => true,
        Some((model, binary, alive, idle_for)) => {
            !alive || model != want_model || binary != want_binary || idle_for > idle_limit
        }
    }
}

async fn kill_running(slot: &mut Option<Running>) {
    if let Some(mut r) = slot.take() {
        let _ = r.child.kill().await;
        let _ = r.child.wait().await;
    }
    supervisor().resident.store(false, Ordering::Relaxed);
}

/// An ephemeral localhost port: bind port 0, read the assigned
/// port, drop the listener, hand the number to the server. The
/// race window is a local process grabbing the same port in
/// between — accepted (the readiness check then fails and the
/// request falls back to the cold path).
fn pick_port() -> Result<u16, ToolError> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| ToolError::Other(format!("reserve a port for whisper-server: {e}")))?;
    let port = listener
        .local_addr()
        .map_err(|e| ToolError::Other(format!("read reserved port: {e}")))?
        .port();
    drop(listener);
    Ok(port)
}

fn health_client() -> Result<reqwest::Client, ToolError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        // The supervisor channel is localhost by construction;
        // a proxy from the process env must never sit between
        // Boom and its own whisper-server (a malformed NO_PROXY
        // would otherwise strand every readiness poll).
        .no_proxy()
        .build()
        .map_err(|e| ToolError::Other(format!("http client: {e}")))
}

/// Return the port of a resident server for `install`, spawning
/// (or respawning) it when the slot is empty, dead, stale or
/// serving a different model/binary.
async fn ensure_server(install: &WhisperInstall, binary: &Path) -> Result<u16, ToolError> {
    let sup = supervisor();
    let mut slot = sup.running.lock().await;
    let idle_limit = idle_timeout();
    let resident = match slot.as_mut() {
        None => None,
        Some(r) => {
            let alive = matches!(r.child.try_wait(), Ok(None));
            Some((
                r.model.clone(),
                r.binary.clone(),
                alive,
                r.last_used.elapsed(),
            ))
        }
    };
    let resident_ref = resident
        .as_ref()
        .map(|(m, b, alive, idle)| (m.as_path(), b.as_path(), *alive, *idle));
    if !should_respawn(resident_ref, &install.model, binary, idle_limit) {
        let r = slot.as_mut().expect("resident checked above");
        r.last_used = Instant::now();
        if r.ready {
            return Ok(r.port);
        }
        // The resident child is still loading its model (an
        // earlier request's wait budget ran out first). Wait for
        // it again rather than spawning a second copy.
        let port = r.port;
        match wait_ready(&mut r.child, port).await {
            Ok(()) => {
                let r = slot.as_mut().expect("resident still present");
                r.ready = true;
                r.last_used = Instant::now();
                return Ok(port);
            }
            Err(WaitReady::Exited(status)) => {
                eprintln!(
                    "[boom-core] whisper-server exited during startup ({status}); \
                     the request falls back to the cold path"
                );
                kill_running(&mut slot).await;
                return Err(ToolError::Other(format!(
                    "whisper-server exited during startup ({status})"
                )));
            }
            Err(WaitReady::TimedOut) => {
                // Keep the child loading in the slot; only this
                // request gives up on the warm path.
                return Err(ToolError::Other(format!(
                    "whisper-server still loading after {}s",
                    READY_TIMEOUT.as_secs()
                )));
            }
        }
    }
    kill_running(&mut slot).await;

    let port = pick_port()?;
    let mut cmd = tokio::process::Command::new(binary);
    cmd.arg("-m")
        .arg(&install.model)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(port.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let child = cmd.spawn().map_err(|e| {
        ToolError::Other(format!(
            "cannot start whisper-server {}: {e}",
            binary.display()
        ))
    })?;
    eprintln!(
        "[boom-core] whisper-server starting on 127.0.0.1:{port} with model {}",
        install.model.display()
    );

    *slot = Some(Running {
        child,
        port,
        model: install.model.clone(),
        binary: binary.to_path_buf(),
        last_used: Instant::now(),
        ready: false,
    });
    sup.resident.store(true, Ordering::Relaxed);
    start_reaper();

    // Wait for this spawn's readiness with the slot already
    // populated, so a timeout leaves the child loading for the
    // next request instead of discarding the load.
    let r = slot.as_mut().expect("just stored");
    match wait_ready(&mut r.child, port).await {
        Ok(()) => {
            let r = slot.as_mut().expect("just stored");
            r.ready = true;
            r.last_used = Instant::now();
            eprintln!("[boom-core] whisper-server ready on 127.0.0.1:{port}");
            Ok(port)
        }
        Err(WaitReady::Exited(status)) => {
            eprintln!(
                "[boom-core] whisper-server exited during startup ({status}); \
                 the request falls back to the cold path"
            );
            kill_running(&mut slot).await;
            Err(ToolError::Other(format!(
                "whisper-server exited during startup ({status})"
            )))
        }
        Err(WaitReady::TimedOut) => Err(ToolError::Other(format!(
            "whisper-server still loading after {}s",
            READY_TIMEOUT.as_secs()
        ))),
    }
}

/// Why a readiness wait ended without the server answering.
enum WaitReady {
    Exited(std::process::ExitStatus),
    TimedOut,
}

/// Poll the server's health endpoint until it answers, the
/// child exits, or `READY_TIMEOUT` elapses. The supervisor lock
/// is held across this on purpose — concurrent first
/// transcriptions must queue behind the one spawn, not race
/// their own.
async fn wait_ready(
    child: &mut tokio::process::Child,
    port: u16,
) -> Result<(), WaitReady> {
    let client = health_client().map_err(|_| WaitReady::TimedOut)?;
    let health_url = format!("http://127.0.0.1:{port}/");
    let deadline = Instant::now() + READY_TIMEOUT;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(WaitReady::Exited(status));
        }
        if let Ok(res) = client.get(&health_url).send().await {
            if res.status().is_success() {
                return Ok(());
            }
        }
        if Instant::now() >= deadline {
            return Err(WaitReady::TimedOut);
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// The idle reaper: one background task per process, checking
/// once a minute and shutting the resident server down once it
/// has sat unused past the idle limit.
fn start_reaper() {
    let sup = supervisor();
    if sup.reaper_started.swap(true, Ordering::Relaxed) {
        return;
    }
    if tokio::runtime::Handle::try_current().is_err() {
        sup.reaper_started.store(false, Ordering::Relaxed);
        return;
    }
    tokio::spawn(async {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let sup = supervisor();
            let mut slot = sup.running.lock().await;
            let expired = match slot.as_ref() {
                Some(r) => r.last_used.elapsed() > idle_timeout(),
                None => false,
            };
            if expired {
                eprintln!(
                    "[boom-core] whisper-server idle past the limit; shutting it down"
                );
                kill_running(&mut slot).await;
            }
        }
    });
}

/// Mark the resident server on `port` dead after a failed
/// request: kill it and clear the slot so the next request
/// respawns a fresh one.
async fn mark_dead(port: u16) {
    let sup = supervisor();
    let mut slot = sup.running.lock().await;
    if slot.as_ref().map(|r| r.port) == Some(port) {
        kill_running(&mut slot).await;
    }
}

// ---------------------------------------------------------------------------
// Inference
// ---------------------------------------------------------------------------

/// Build the `multipart/form-data` body for `POST /inference`
/// by hand (reqwest's `multipart` feature is not enabled — the
/// same approach as the provider transcription route): the file
/// part carries the 16 kHz mono WAV the cold path already
/// produced, plus the response format and language fields.
fn build_inference_body(boundary: &str, language: &str, wav_bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);
    let text_field = |body: &mut Vec<u8>, name: &str, value: &str| {
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(
            format!("Content-Disposition: form-data; name=\"{name}\"\r\n\r\n").as_bytes(),
        );
        body.extend_from_slice(value.as_bytes());
        body.extend_from_slice(b"\r\n");
    };
    text_field(&mut body, "response_format", "verbose_json");
    text_field(&mut body, "language", language);
    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"file\"; filename=\"input.wav\"\r\n",
    );
    body.extend_from_slice(b"Content-Type: audio/wav\r\n\r\n");
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// Parse a whisper-server `verbose_json` answer: top-level
/// `text`, falling back to joining `segments[].text` like the
/// cold path's parser; `language` arrives as whisper's full
/// language NAME ("vietnamese") and is normalized back to the
/// ISO code the tool contract reports (see
/// [`lang_code_from_name`]), falling back to the caller's hint
/// when the reported value is neither a known name nor a code
/// — a transcript is never invented, so empty text parses to
/// `None`.
fn parse_server_json(raw: &str, hint: Option<&str>) -> Option<WhisperOutcome> {
    let v: Value = serde_json::from_str(raw).ok()?;
    let mut text = v
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if text.trim().is_empty() {
        if let Some(arr) = v.get("segments").and_then(Value::as_array) {
            text = arr
                .iter()
                .filter_map(|s| s.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
        }
    }
    // The server's `text` joins segment lines with newlines —
    // a formatting artifact, not speech. A dictation transcript
    // is one run of prose: collapse every whitespace run to a
    // single space (the cold CLI path's text needs no such
    // repair, which is exactly why the two paths must agree
    // here).
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return None;
    }
    let language = v
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|raw| {
            let lower = raw.to_ascii_lowercase();
            if let Some(code) = lang_code_from_name(&lower) {
                Some(code.to_string())
            } else if lower.len() <= 3 && lower.chars().all(|c| c.is_ascii_alphabetic()) {
                // Already a code (the server's plain-json shape
                // reports codes, its verbose shape names).
                Some(lower)
            } else {
                // An unrecognized long name is not a code —
                // drop it so the hint (or nothing) is reported
                // instead of a bogus language label.
                None
            }
        })
        .or_else(|| hint.map(|h| h.to_string()));
    Some(WhisperOutcome { text, language })
}

/// Transcribe one 16 kHz mono WAV through the resident server.
/// Every failure mode is a [`WarmFailure`]: `Fallback` when the
/// cold path should serve the request instead, `Fatal` when the
/// server answered definitively (silence).
pub async fn transcribe_warm(
    install: &WhisperInstall,
    wav_path: &Path,
    language: Option<&str>,
) -> Result<WhisperOutcome, WarmFailure> {
    let binary = discover_server_binary(install)
        .ok_or_else(|| fallback("no whisper-server binary was discovered"))?;
    let port = ensure_server(install, &binary)
        .await
        .map_err(|e| fallback(format!("warm whisper-server unavailable: {e}")))?;
    let wav_bytes = std::fs::read(wav_path).map_err(|e| {
        WarmFailure::Fatal(ToolError::Other(format!(
            "read converted WAV '{}': {e}",
            wav_path.display()
        )))
    })?;
    let client = reqwest::Client::builder()
        .timeout(INFERENCE_TIMEOUT)
        // Localhost supervisor channel — never proxied (see
        // `health_client`).
        .no_proxy()
        .build()
        .map_err(|e| fallback(format!("http client: {e}")))?;
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let boundary = format!("boom-whisper-warm-{ts:x}");
    let body = build_inference_body(&boundary, &whisper_lang(language), &wav_bytes);
    let res = client
        .post(format!("http://127.0.0.1:{port}/inference"))
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await;
    let res = match res {
        Ok(r) => r,
        Err(e) => {
            mark_dead(port).await;
            return Err(fallback(format!("whisper-server request failed: {e}")));
        }
    };
    if !res.status().is_success() {
        let status = res.status();
        mark_dead(port).await;
        return Err(fallback(format!(
            "whisper-server answered HTTP {status}"
        )));
    }
    let raw = match res.text().await {
        Ok(t) => t,
        Err(e) => {
            mark_dead(port).await;
            return Err(fallback(format!("whisper-server response body: {e}")));
        }
    };
    match parse_server_json(&raw, language) {
        Some(outcome) => {
            // A served request is use: push the idle deadline out.
            let sup = supervisor();
            let mut slot = sup.running.lock().await;
            if let Some(r) = slot.as_mut() {
                if r.port == port {
                    r.last_used = Instant::now();
                }
            }
            Ok(outcome)
        }
        None => Err(WarmFailure::Fatal(ToolError::Other(
            "whisper-server ran but produced no readable transcript; \
             refusing to invent one"
                .to_string(),
        ))),
    }
}

/// whisper's full language name → ISO 639-1 code. whisper-server
/// reports the detected language by name (`whisper_lang_str_full`)
/// where the CLI's JSON reports the code; this table is
/// whisper.cpp's own language list, so the warm path reports the
/// same codes the cold path does.
fn lang_code_from_name(name: &str) -> Option<&'static str> {
    LANG_NAME_TO_CODE
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|i| LANG_NAME_TO_CODE[i].1)
}

static LANG_NAME_TO_CODE: &[(&str, &str)] = &[
    ("afrikaans", "af"),
    ("albanian", "sq"),
    ("amharic", "am"),
    ("arabic", "ar"),
    ("armenian", "hy"),
    ("assamese", "as"),
    ("azerbaijani", "az"),
    ("bashkir", "ba"),
    ("basque", "eu"),
    ("belarusian", "be"),
    ("bengali", "bn"),
    ("bosnian", "bs"),
    ("breton", "br"),
    ("bulgarian", "bg"),
    ("cantonese", "yue"),
    ("catalan", "ca"),
    ("chinese", "zh"),
    ("croatian", "hr"),
    ("czech", "cs"),
    ("danish", "da"),
    ("dutch", "nl"),
    ("english", "en"),
    ("estonian", "et"),
    ("faroese", "fo"),
    ("finnish", "fi"),
    ("french", "fr"),
    ("galician", "gl"),
    ("georgian", "ka"),
    ("german", "de"),
    ("greek", "el"),
    ("gujarati", "gu"),
    ("haitian creole", "ht"),
    ("hausa", "ha"),
    ("hawaiian", "haw"),
    ("hebrew", "he"),
    ("hindi", "hi"),
    ("hungarian", "hu"),
    ("icelandic", "is"),
    ("indonesian", "id"),
    ("italian", "it"),
    ("japanese", "ja"),
    ("javanese", "jw"),
    ("kannada", "kn"),
    ("kazakh", "kk"),
    ("khmer", "km"),
    ("korean", "ko"),
    ("lao", "lo"),
    ("latin", "la"),
    ("latvian", "lv"),
    ("lingala", "ln"),
    ("lithuanian", "lt"),
    ("luxembourgish", "lb"),
    ("macedonian", "mk"),
    ("malagasy", "mg"),
    ("malay", "ms"),
    ("malayalam", "ml"),
    ("maltese", "mt"),
    ("maori", "mi"),
    ("marathi", "mr"),
    ("mongolian", "mn"),
    ("myanmar", "my"),
    ("nepali", "ne"),
    ("norwegian", "no"),
    ("nynorsk", "nn"),
    ("occitan", "oc"),
    ("pashto", "ps"),
    ("persian", "fa"),
    ("polish", "pl"),
    ("portuguese", "pt"),
    ("punjabi", "pa"),
    ("romanian", "ro"),
    ("russian", "ru"),
    ("sanskrit", "sa"),
    ("serbian", "sr"),
    ("shona", "sn"),
    ("sindhi", "sd"),
    ("sinhala", "si"),
    ("slovak", "sk"),
    ("slovenian", "sl"),
    ("somali", "so"),
    ("spanish", "es"),
    ("sundanese", "su"),
    ("swahili", "sw"),
    ("swedish", "sv"),
    ("tagalog", "tl"),
    ("tajik", "tg"),
    ("tamil", "ta"),
    ("tatar", "tt"),
    ("telugu", "te"),
    ("thai", "th"),
    ("tibetan", "bo"),
    ("turkish", "tr"),
    ("turkmen", "tk"),
    ("ukrainian", "uk"),
    ("urdu", "ur"),
    ("uzbek", "uz"),
    ("vietnamese", "vi"),
    ("welsh", "cy"),
    ("yiddish", "yi"),
    ("yoruba", "yo"),
];

#[cfg(test)]
#[path = "whisper_server_tests.rs"]
mod tests;
