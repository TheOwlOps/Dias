//! Microsoft Edge read-aloud TTS — a direct Rust implementation of
//! the protocol the Edge browser's read-aloud feature uses
//! (`wss://speech.platform.bing.com/consumer/speech/synthesize/
//! readaloud/edge/v1`), following the public `edge-tts` reference
//! implementation. No account, no API key: the service authorizes
//! the call with the `Sec-MS-GEC` token derived from the current
//! time and the well-known trusted client token.
//!
//! Protocol summary (verified against the reference source):
//! * The WS URL carries `TrustedClientToken`, a random
//!   `ConnectionId`, `Sec-MS-GEC` and `Sec-MS-GEC-Version`. The UA
//!   must be an Edge UA whose major version agrees with the GEC
//!   version, and a random `muid` cookie is sent.
//! * Per text chunk the client opens a fresh connection, sends a
//!   `speech.config` text frame (output format
//!   `audio-24khz-48kbitrate-mono-mp3`), then an SSML text frame,
//!   then reads frames until `turn.end`. Audio arrives in binary
//!   frames: a 2-byte big-endian header length, `Key:Value` header
//!   lines, then the mp3 payload at `header_len + 2`.
//! * A chunk that ends with zero audio bytes is an error, never an
//!   empty file; the assembled audio is validated (size + ID3 /
//!   MPEG frame-sync magic) before the caller may save it.
//! * A 403 handshake usually means clock skew: like the reference,
//!   the client reads the response `Date` header, adjusts its skew,
//!   and retries once.
//!
//! Transport: the socket is built by hand — TCP (through the
//! standard env HTTP proxy via CONNECT when one is configured,
//! mirroring reqwest's `system-proxy` behaviour elsewhere in this
//! codebase) wrapped in tokio-rustls with OS native roots (the
//! `connectors::email` construction), then the tungstenite
//! handshake runs over that stream. Plain `ws://` URLs (loopback
//! test servers) skip proxy + TLS.
//!
//! Test/development overrides (same precedent as
//! `$DIAS_BROWSER_SIDECAR`): `DIAS_EDGE_TTS_WS_URL` replaces the
//! synthesis endpoint, `DIAS_EDGE_TTS_VOICES_URL` the voice-list
//! endpoint. They are read at call time and are not tool arguments.

use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use crate::tools::ToolError;

pub const TRUSTED_CLIENT_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
/// Edge/Chromium version reported to the service. The UA below and
/// `Sec-MS-GEC-Version` both derive from this one constant: the
/// service's edge rejects handshakes where they disagree, and it
/// raises the minimum accepted version over time (a 403 on every
/// handshake is the symptom of this constant going stale).
pub const CHROMIUM_FULL_VERSION: &str = "143.0.3650.75";
const WSS_BASE: &str =
    "wss://speech.platform.bing.com/consumer/speech/synthesize/readaloud/edge/v1";
const VOICES_BASE: &str =
    "https://speech.platform.bing.com/consumer/speech/synthesize/readaloud/voices/list";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
    (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";
pub const OUTPUT_FORMAT: &str = "audio-24khz-48kbitrate-mono-mp3";
/// The output format is a 48 kbps CBR stream, so byte counts map to
/// duration exactly: secs = bytes * 8 / 48000.
pub const MP3_BITRATE_BPS: u64 = 48_000;
/// Per-request budget for the ESCAPED text, matching the reference
/// client's split size.
pub const MAX_CHUNK_ESCAPED_BYTES: usize = 4096;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const CHUNK_TIMEOUT: Duration = Duration::from_secs(60);
/// The WebSocket handshake itself gets the connect budget too:
/// without it a server/proxy that accepts the TCP+TLS connection
/// and then never answers the upgrade leaves the caller hanging
/// forever (observed live: the full-suite run wedged on the speak
/// route test, one idle proxy socket, no data, no timeout).
const HANDSHAKE_TIMEOUT: Duration = CONNECT_TIMEOUT;
/// Smallest plausible real mp3 for a spoken sentence; anything
/// smaller (or not mp3-shaped) is treated as a service error page,
/// not audio.
const MIN_AUDIO_BYTES: usize = 200;

/// Process-wide clock-skew correction (seconds) learned from a 403
/// response's `Date` header, as in the reference DRM module.
static CLOCK_SKEW_SECS: AtomicI64 = AtomicI64::new(0);

fn now_unix_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    secs + CLOCK_SKEW_SECS.load(Ordering::Relaxed)
}

/// Sec-MS-GEC token for a Unix timestamp (seconds): Windows
/// file-time ticks (unix + 11644473600, ×10⁷) floored to a
/// 300-second boundary, hashed as `SHA256("{ticks}{token}")`,
/// uppercase hex. Integer math, matching the independent C#/Go
/// ports of the same public algorithm.
pub fn sec_ms_gec(unix_secs: u64) -> String {
    let win_secs = unix_secs + 11_644_473_600;
    let floored = win_secs - (win_secs % 300);
    let ticks = floored * 10_000_000;
    let digest = Sha256::digest(format!("{ticks}{TRUSTED_CLIENT_TOKEN}").as_bytes());
    digest.iter().map(|b| format!("{b:02X}")).collect()
}

fn gec_version() -> String {
    format!("1-{CHROMIUM_FULL_VERSION}")
}

fn ws_base_url() -> String {
    std::env::var("DIAS_EDGE_TTS_WS_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| WSS_BASE.to_string())
}

fn voices_url() -> String {
    std::env::var("DIAS_EDGE_TTS_VOICES_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{VOICES_BASE}?trustedclienttoken={TRUSTED_CLIENT_TOKEN}"))
}

/// Full synthesis URL for one chunk connection.
fn synthesis_url() -> String {
    let base = ws_base_url();
    let sep = if base.contains('?') { '&' } else { '?' };
    let connection_id = uuid::Uuid::new_v4().simple().to_string();
    let gec = sec_ms_gec(now_unix_secs().max(0) as u64);
    format!(
        "{base}{sep}TrustedClientToken={TRUSTED_CLIENT_TOKEN}&ConnectionId={connection_id}\
         &Sec-MS-GEC={gec}&Sec-MS-GEC-Version={}",
        gec_version()
    )
}

/// JS-style GMT timestamp the service's frames carry
/// (`Wed Nov 09 2026 05:27:00 GMT+0000 (Coordinated Universal Time)`).
fn date_string() -> String {
    chrono::Utc::now().format("%a %b %d %Y %H:%M:%S GMT+0000 (Coordinated Universal Time)")
        .to_string()
}

/// The `speech.config` frame: output format + boundary metadata
/// options (sentence boundaries on, word boundaries off — the
/// reference defaults).
fn speech_config_frame() -> String {
    format!(
        "X-Timestamp:{}\r\nContent-Type:application/json; charset=utf-8\r\n\
         Path:speech.config\r\n\r\n{{\"context\":{{\"synthesis\":{{\"audio\":\
         {{\"metadataoptions\":{{\"sentenceBoundaryEnabled\":\"true\",\
         \"wordBoundaryEnabled\":\"false\"}},\"outputFormat\":\"{OUTPUT_FORMAT}\"}}}}}}}}\r\n",
        date_string()
    )
}

/// The SSML frame. The trailing `Z` after the timestamp is a known
/// quirk of the real Edge client that the reference preserves.
fn ssml_frame(ssml: &str) -> String {
    format!(
        "X-RequestId:{}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{}Z\r\n\
         Path:ssml\r\n\r\n{ssml}",
        uuid::Uuid::new_v4().simple(),
        date_string()
    )
}

/// Escape text for an SSML text node (`&` first, then `<` / `>`).
pub fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Byte length of `text` after XML escaping, without building it.
fn escaped_len(text: &str) -> usize {
    text.chars()
        .map(|c| match c {
            '&' => 5,
            '<' | '>' => 4,
            c => c.len_utf8(),
        })
        .sum()
}

/// Mirror of the reference's `remove_incompatible_characters`:
/// control ranges the service rejects become spaces.
pub fn clean_text(text: &str) -> String {
    text.chars()
        .map(|c| {
            let code = c as u32;
            if code <= 8 || (11..=12).contains(&code) || (14..=31).contains(&code) {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Split (already cleaned) text into request chunks: each chunk's
/// ESCAPED form fits `MAX_CHUNK_ESCAPED_BYTES`. Splits prefer
/// sentence ends, then whitespace; a single over-long sentence is
/// hard-split at a char boundary. Chunks are trimmed; empty chunks
/// are dropped.
pub fn chunk_text(text: &str) -> Vec<String> {
    // Sentence-ish pieces: cut after ., !, ?, … or at newlines,
    // keeping the terminator with its piece.
    let mut pieces: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        cur.push(c);
        if matches!(c, '.' | '!' | '?' | '…' | '\n') {
            pieces.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        pieces.push(cur);
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut cur = String::new();
    for piece in pieces {
        if escaped_len(&piece) > MAX_CHUNK_ESCAPED_BYTES {
            // One piece too big on its own: flush, then hard-split
            // the piece at whitespace, then at char boundaries.
            push_chunk(&mut chunks, &mut cur);
            let mut rest = piece.as_str();
            while escaped_len(rest) > MAX_CHUNK_ESCAPED_BYTES {
                let cut = hard_cut(rest);
                let (head, tail) = rest.split_at(cut);
                let head = head.trim();
                if !head.is_empty() {
                    chunks.push(head.to_string());
                }
                rest = tail;
            }
            cur = rest.to_string();
            continue;
        }
        let candidate_len = escaped_len(&cur) + escaped_len(&piece);
        if candidate_len > MAX_CHUNK_ESCAPED_BYTES && !cur.trim().is_empty() {
            push_chunk(&mut chunks, &mut cur);
        }
        cur.push_str(&piece);
    }
    push_chunk(&mut chunks, &mut cur);
    chunks
}

/// Flush the accumulator into the chunk list (trimmed; empties
/// dropped).
fn push_chunk(chunks: &mut Vec<String>, cur: &mut String) {
    let t = cur.trim();
    if !t.is_empty() {
        chunks.push(t.to_string());
    }
    cur.clear();
}

/// Largest byte index ≤ the escaped budget that ends at a
/// whitespace char boundary (or any char boundary) in `s`.
fn hard_cut(s: &str) -> usize {
    let mut used = 0usize;
    let mut last_space_cut = 0usize;
    let mut last_any_cut = 0usize;
    for (idx, c) in s.char_indices() {
        let w = match c {
            '&' => 5,
            '<' | '>' => 4,
            c => c.len_utf8(),
        };
        if used + w > MAX_CHUNK_ESCAPED_BYTES {
            break;
        }
        used += w;
        let end = idx + c.len_utf8();
        last_any_cut = end;
        if c.is_whitespace() {
            last_space_cut = end;
        }
    }
    if last_space_cut > 0 {
        last_space_cut
    } else if last_any_cut > 0 {
        last_any_cut
    } else {
        // Cannot happen for sane budgets (first char always fits);
        // advance one char to guarantee progress.
        s.chars().next().map(|c| c.len_utf8()).unwrap_or(0)
    }
}

/// Build the SSML document for one chunk. `xml:lang` follows the
/// voice's locale.
pub fn build_ssml(voice: &str, locale: &str, rate: &str, pitch: &str, escaped_text: &str) -> String {
    format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' \
         xml:lang='{locale}'><voice name='{voice}'><prosody pitch='{pitch}' \
         rate='{rate}' volume='+0%'>{escaped_text}</prosody></voice></speak>"
    )
}

/// Does this byte string look like a real mp3 (ID3 tag or an MPEG
/// audio frame sync)? Used to refuse HTML error pages masquerading
/// as successful audio.
pub fn looks_like_mp3(bytes: &[u8]) -> bool {
    if bytes.len() < MIN_AUDIO_BYTES {
        return false;
    }
    if bytes.starts_with(b"ID3") {
        return true;
    }
    bytes.len() >= 2 && bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0
}

// ---------------------------------------------------------------------------
// Voices
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeVoice {
    /// ShortName, e.g. `vi-VN-HoaiMyNeural`.
    pub name: String,
    pub locale: String,
    pub gender: String,
    pub friendly_name: String,
}

#[derive(Deserialize)]
struct RawVoice {
    #[serde(rename = "ShortName")]
    short_name: String,
    #[serde(rename = "Locale")]
    locale: String,
    #[serde(rename = "Gender", default)]
    gender: String,
    #[serde(rename = "FriendlyName", default)]
    friendly_name: String,
}

pub fn parse_voices(json_text: &str) -> Result<Vec<EdgeVoice>, ToolError> {
    let raw: Vec<RawVoice> = serde_json::from_str(json_text)
        .map_err(|e| ToolError::Other(format!("Edge voice list parse: {e}")))?;
    Ok(raw
        .into_iter()
        .map(|v| EdgeVoice {
            name: v.short_name,
            locale: v.locale,
            gender: v.gender,
            friendly_name: v.friendly_name,
        })
        .collect())
}

/// Static fallback used (and flagged) when the live list cannot be
/// fetched — the names are long-lived service voices.
pub fn fallback_voices() -> Vec<EdgeVoice> {
    let mk = |name: &str, locale: &str, gender: &str| EdgeVoice {
        name: name.to_string(),
        locale: locale.to_string(),
        gender: gender.to_string(),
        friendly_name: String::new(),
    };
    vec![
        mk("vi-VN-HoaiMyNeural", "vi-VN", "Female"),
        mk("vi-VN-NamMinhNeural", "vi-VN", "Male"),
        mk("en-US-AriaNeural", "en-US", "Female"),
        mk("en-US-GuyNeural", "en-US", "Male"),
        mk("en-US-EmmaMultilingualNeural", "en-US", "Female"),
        mk("en-GB-SoniaNeural", "en-GB", "Female"),
        mk("ja-JP-NanamiNeural", "ja-JP", "Female"),
        mk("ko-KR-SunHiNeural", "ko-KR", "Female"),
        mk("zh-CN-XiaoxiaoNeural", "zh-CN", "Female"),
        mk("fr-FR-DeniseNeural", "fr-FR", "Female"),
        mk("de-DE-KatjaNeural", "de-DE", "Female"),
        mk("es-ES-ElviraNeural", "es-ES", "Female"),
    ]
}

static VOICES_CACHE: tokio::sync::OnceCell<Vec<EdgeVoice>> = tokio::sync::OnceCell::const_new();

/// The Edge voice list: live (cached process-wide on success) or
/// the static fallback. Returns `(voices, is_live)`.
pub async fn edge_voices() -> (Vec<EdgeVoice>, bool) {
    if let Some(v) = VOICES_CACHE.get() {
        return (v.clone(), true);
    }
    match fetch_voices().await {
        Ok(v) if !v.is_empty() => {
            let _ = VOICES_CACHE.set(v.clone());
            (v, true)
        }
        _ => (fallback_voices(), false),
    }
}

async fn fetch_voices() -> Result<Vec<EdgeVoice>, ToolError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| ToolError::Other(format!("http client: {e}")))?;
    let res = client
        .get(voices_url())
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|e| ToolError::Http(format!("Edge voice list request: {e}")))?;
    if !res.status().is_success() {
        return Err(ToolError::Http(format!(
            "Edge voice list failed ({})",
            res.status()
        )));
    }
    let text = res
        .text()
        .await
        .map_err(|e| ToolError::Http(format!("Edge voice list body: {e}")))?;
    parse_voices(&text)
}

/// True when the text carries Vietnamese-specific letters
/// (ă â đ ê ô ơ ư and their toned forms) — the heuristic that makes
/// Vietnamese the default voice language for Vietnamese text.
pub fn detect_vietnamese(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(c,
            'ă' | 'â' | 'đ' | 'ê' | 'ô' | 'ơ' | 'ư'
            | 'Ă' | 'Â' | 'Đ' | 'Ê' | 'Ô' | 'Ơ' | 'Ư'
            | 'á' | 'à' | 'ả' | 'ã' | 'ạ'
            | 'ấ' | 'ầ' | 'ẩ' | 'ẫ' | 'ậ'
            | 'ắ' | 'ằ' | 'ẳ' | 'ẵ' | 'ặ'
            | 'é' | 'è' | 'ẻ' | 'ẽ' | 'ẹ'
            | 'ế' | 'ề' | 'ể' | 'ễ' | 'ệ'
            | 'í' | 'ì' | 'ỉ' | 'ĩ' | 'ị'
            | 'ó' | 'ò' | 'ỏ' | 'õ' | 'ọ'
            | 'ố' | 'ồ' | 'ổ' | 'ỗ' | 'ộ'
            | 'ớ' | 'ờ' | 'ở' | 'ỡ' | 'ợ'
            | 'ú' | 'ù' | 'ủ' | 'ũ' | 'ụ'
            | 'ứ' | 'ừ' | 'ử' | 'ữ' | 'ự'
            | 'ý' | 'ỳ' | 'ỷ' | 'ỹ' | 'ỵ')
    })
}

/// Normalize a language hint to a full locale: exact `xx-YY` kept,
/// bare `xx` mapped to its primary locale (or the first matching
/// locale in the voice list).
pub fn normalize_locale(lang: &str, voices: &[EdgeVoice]) -> Option<String> {
    let lang = lang.trim();
    if lang.is_empty() {
        return None;
    }
    if lang.contains('-') {
        // Case-normalize: language lower, region upper.
        let mut parts = lang.splitn(2, '-');
        let l = parts.next()?.to_ascii_lowercase();
        let r = parts.next().unwrap_or("").to_ascii_uppercase();
        return Some(format!("{l}-{r}"));
    }
    let l = lang.to_ascii_lowercase();
    let primary = match l.as_str() {
        "vi" => Some("vi-VN"),
        "en" => Some("en-US"),
        "ja" => Some("ja-JP"),
        "ko" => Some("ko-KR"),
        "zh" => Some("zh-CN"),
        "fr" => Some("fr-FR"),
        "de" => Some("de-DE"),
        "es" => Some("es-ES"),
        "pt" => Some("pt-BR"),
        "ru" => Some("ru-RU"),
        "th" => Some("th-TH"),
        "id" => Some("id-ID"),
        "it" => Some("it-IT"),
        "nl" => Some("nl-NL"),
        "pl" => Some("pl-PL"),
        "tr" => Some("tr-TR"),
        "uk" => Some("uk-UA"),
        "hi" => Some("hi-IN"),
        _ => None,
    };
    if let Some(p) = primary {
        return Some(p.to_string());
    }
    voices
        .iter()
        .find(|v| v.locale.to_ascii_lowercase().starts_with(&format!("{l}-")))
        .map(|v| v.locale.clone())
}

/// Resolve which Edge voice speaks this text. Order: explicit
/// voice (exact ShortName → substring, preferring the target
/// locale) → a hyphenated name trusted as-is → locale default
/// (language param → Vietnamese detection → en-US), preferring the
/// curated per-locale voices, then list order.
pub fn resolve_voice(
    voices: &[EdgeVoice],
    want_voice: Option<&str>,
    want_lang: Option<&str>,
    text: &str,
) -> (String, String) {
    let target_locale = want_lang
        .and_then(|l| normalize_locale(l, voices))
        .or_else(|| {
            if detect_vietnamese(text) {
                Some("vi-VN".to_string())
            } else {
                None
            }
        });

    if let Some(want) = want_voice.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(v) = voices.iter().find(|v| v.name.eq_ignore_ascii_case(want)) {
            return (v.name.clone(), v.locale.clone());
        }
        let want_l = want.to_ascii_lowercase();
        let mut partial: Vec<&EdgeVoice> = voices
            .iter()
            .filter(|v| v.name.to_ascii_lowercase().contains(&want_l))
            .collect();
        if !partial.is_empty() {
            if let Some(loc) = &target_locale {
                partial.sort_by_key(|v| {
                    if v.locale.eq_ignore_ascii_case(loc) { 0 } else { 1 }
                });
            }
            let v = partial[0];
            return (v.name.clone(), v.locale.clone());
        }
        if want.contains('-') {
            // A full service voice name not present in the (possibly
            // fallback) list: trust it; the service errors honestly
            // if the voice does not exist.
            let locale = want
                .split('-')
                .take(2)
                .collect::<Vec<_>>()
                .join("-");
            return (want.to_string(), locale);
        }
    }

    let locale = target_locale.unwrap_or_else(|| "en-US".to_string());
    if let Some(v) = preferred_voice(voices, &locale) {
        return (v.name.clone(), v.locale.clone());
    }
    (format!("{locale}-AriaNeural"), locale)
}

/// Curated per-locale first choices; otherwise the first voice the
/// service lists for the locale.
fn preferred_voice<'a>(voices: &'a [EdgeVoice], locale: &str) -> Option<&'a EdgeVoice> {
    const PREFS: &[(&str, &[&str])] = &[
        ("vi-VN", &["HoaiMyNeural", "NamMinhNeural"]),
        ("en-US", &["AriaNeural", "EmmaMultilingualNeural", "GuyNeural"]),
        ("en-GB", &["SoniaNeural", "RyanNeural"]),
        ("ja-JP", &["NanamiNeural", "KeitaNeural"]),
        ("ko-KR", &["SunHiNeural", "InJoonNeural"]),
        ("zh-CN", &["XiaoxiaoNeural", "YunyangNeural"]),
        ("fr-FR", &["DeniseNeural", "HenriNeural"]),
        ("de-DE", &["KatjaNeural", "ConradNeural"]),
        ("es-ES", &["ElviraNeural", "AlvaroNeural"]),
    ];
    let in_locale: Vec<&EdgeVoice> = voices
        .iter()
        .filter(|v| v.locale.eq_ignore_ascii_case(locale))
        .collect();
    if in_locale.is_empty() {
        return None;
    }
    if let Some((_, prefs)) = PREFS.iter().find(|(l, _)| l.eq_ignore_ascii_case(locale)) {
        for p in *prefs {
            if let Some(v) = in_locale.iter().find(|v| v.name.ends_with(p)) {
                return Some(v);
            }
        }
    }
    Some(in_locale[0])
}

// ---------------------------------------------------------------------------
// Transport: TCP (+ env proxy CONNECT) + TLS, then the WS handshake.
// ---------------------------------------------------------------------------

/// Combined IO trait so the plain and TLS streams fit one boxed
/// type (a trait object may name only one non-auto trait).
trait IoStream: AsyncRead + AsyncWrite {}
impl<T: AsyncRead + AsyncWrite> IoStream for T {}

type BoxedStream = Box<dyn IoStream + Unpin + Send>;
type WsStream = WebSocketStream<BoxedStream>;

/// A failed connection attempt, keeping the HTTP status + `Date`
/// header (when the failure was a handshake response) so the
/// caller can apply the clock-skew retry.
struct ConnectError {
    message: String,
    http_status: Option<u16>,
    server_date: Option<String>,
}

impl ConnectError {
    fn plain(message: String) -> Self {
        Self { message, http_status: None, server_date: None }
    }
    fn to_tool_error(&self, what: &str) -> ToolError {
        ToolError::Http(format!("{what}: {}", self.message))
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

struct ProxySpec {
    host: String,
    port: u16,
    auth_header: Option<String>,
}

/// The env proxy for a target host, honouring the standard
/// variables (HTTPS first for a wss target) and NO_PROXY.
fn env_proxy_for(target_host: &str) -> Option<ProxySpec> {
    let no_proxy = std::env::var("NO_PROXY")
        .or_else(|_| std::env::var("no_proxy"))
        .unwrap_or_default();
    let host_l = target_host.to_ascii_lowercase();
    for entry in no_proxy.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let e = entry.trim_start_matches('.').to_ascii_lowercase();
        if e == "*" || host_l == e || host_l.ends_with(&format!(".{e}")) {
            return None;
        }
    }
    let raw = [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .find_map(|k| std::env::var(k).ok())
    .map(|s| s.trim().to_string())
    .filter(|s| !s.is_empty())?;
    parse_proxy_url(&raw)
}

fn parse_proxy_url(raw: &str) -> Option<ProxySpec> {
    let rest = raw.strip_prefix("http://").or_else(|| raw.strip_prefix("HTTP://"))?;
    let (userinfo, hostport) = match rest.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, rest),
    };
    let hostport = hostport.split('/').next().unwrap_or("");
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.trim_matches(|c| c == '[' || c == ']'), p.parse().unwrap_or(3128)),
        None => (hostport.trim_matches(|c| c == '[' || c == ']'), 3128),
    };
    if host.is_empty() {
        return None;
    }
    let auth_header = userinfo.map(|u| {
        let (user, pass) = u.split_once(':').unwrap_or((u, ""));
        let creds = format!("{}:{}", percent_decode(user), percent_decode(pass));
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(creds.as_bytes())
        )
    });
    Some(ProxySpec { host: host.to_string(), port, auth_header })
}

/// TCP to the target, tunnelling through the env proxy with
/// CONNECT when one applies.
async fn tcp_connect(host: &str, port: u16) -> Result<TcpStream, ConnectError> {
    let connect = async {
        match env_proxy_for(host) {
            Some(proxy) => {
                let mut stream = TcpStream::connect((proxy.host.as_str(), proxy.port))
                    .await
                    .map_err(|e| {
                        ConnectError::plain(format!(
                            "TCP connect to proxy {}:{} failed: {e}",
                            proxy.host, proxy.port
                        ))
                    })?;
                let mut req = format!(
                    "CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\
                     Proxy-Connection: keep-alive\r\n"
                );
                if let Some(auth) = &proxy.auth_header {
                    req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
                }
                req.push_str("\r\n");
                stream.write_all(req.as_bytes()).await.map_err(|e| {
                    ConnectError::plain(format!("proxy CONNECT write failed: {e}"))
                })?;
                // Read until the header block ends.
                let mut buf: Vec<u8> = Vec::with_capacity(1024);
                let mut byte = [0u8; 1];
                while !buf.ends_with(b"\r\n\r\n") && buf.len() < 16_384 {
                    let n = stream.read(&mut byte).await.map_err(|e| {
                        ConnectError::plain(format!("proxy CONNECT read failed: {e}"))
                    })?;
                    if n == 0 {
                        return Err(ConnectError::plain(
                            "proxy closed the connection during CONNECT".to_string(),
                        ));
                    }
                    buf.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&buf);
                let status: u16 = head
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                if status != 200 {
                    return Err(ConnectError::plain(format!(
                        "proxy CONNECT to {host}:{port} refused (HTTP {status})"
                    )));
                }
                Ok(stream)
            }
            None => TcpStream::connect((host, port)).await.map_err(|e| {
                ConnectError::plain(format!("TCP connect to {host}:{port} failed: {e}"))
            }),
        }
    };
    tokio::time::timeout(CONNECT_TIMEOUT, connect)
        .await
        .map_err(|_| {
            ConnectError::plain(format!(
                "connect to {host}:{port} timed out after {}s",
                CONNECT_TIMEOUT.as_secs()
            ))
        })?
}

/// Wrap TCP in TLS with OS native roots (the `connectors::email`
/// construction) for `host`.
async fn tls_wrap(
    tcp: TcpStream,
    host: &str,
) -> Result<tokio_rustls::client::TlsStream<TcpStream>, ConnectError> {
    let mut roots = rustls::RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    if native.certs.is_empty() {
        return Err(ConnectError::plain(
            "no OS TLS root certificates found for the Edge TTS connection".to_string(),
        ));
    }
    for cert in native.certs {
        roots.add(cert).map_err(|e| {
            ConnectError::plain(format!("bad TLS root certificate: {e}"))
        })?;
    }
    // Build with an explicit CryptoProvider: this binary compiles rustls
    // with BOTH `ring` and `aws-lc-rs` (reqwest/lettre pull both in), so
    // the bare `ClientConfig::builder()` panics resolving the process
    // default ("Could not automatically determine the process-level
    // CryptoProvider"). `ring` is the house provider (reqwest uses
    // `__rustls-ring`, lettre uses `ring`), and it is also enabled
    // explicitly on the direct rustls dep in Cargo.toml.
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(rustls::DEFAULT_VERSIONS)
        .map_err(|e| ConnectError::plain(format!("TLS protocol versions unsupported: {e}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
    let server_name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|_| ConnectError::plain(format!("invalid TLS host name: {host}")))?;
    tokio::time::timeout(CONNECT_TIMEOUT, connector.connect(server_name, tcp))
        .await
        .map_err(|_| ConnectError::plain("TLS handshake timed out".to_string()))?
        .map_err(|e| ConnectError::plain(format!("TLS handshake with {host} failed: {e}")))
}

/// Split a ws(s) URL into (scheme, host, port).
fn parse_ws_url(url: &str) -> Result<(bool, String, u16), ConnectError> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("ws://") {
        (false, r)
    } else {
        return Err(ConnectError::plain(format!(
            "Edge TTS endpoint must be a ws(s) URL, got: {url}"
        )));
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) => (
            h.trim_matches(|c| c == '[' || c == ']').to_string(),
            p.parse().unwrap_or(if secure { 443 } else { 80 }),
        ),
        None => (
            authority.trim_matches(|c| c == '[' || c == ']').to_string(),
            if secure { 443 } else { 80 },
        ),
    };
    if host.is_empty() {
        return Err(ConnectError::plain("Edge TTS endpoint has no host".to_string()));
    }
    Ok((secure, host, port))
}

/// Open the WebSocket: build the stream (direct / proxied / TLS),
/// then run the tungstenite handshake with the Edge headers.
async fn ws_connect(url: &str) -> Result<WsStream, ConnectError> {
    let (secure, host, port) = parse_ws_url(url)?;
    let tcp = tcp_connect(&host, port).await?;
    let boxed: BoxedStream = if secure {
        Box::new(tls_wrap(tcp, &host).await?)
    } else {
        Box::new(tcp)
    };
    let mut request = url
        .into_client_request()
        .map_err(|e| ConnectError::plain(format!("Edge TTS request build: {e}")))?;
    let headers = request.headers_mut();
    headers.insert("User-Agent", HeaderValue::from_static(USER_AGENT));
    headers.insert(
        "Origin",
        HeaderValue::from_static("chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold"),
    );
    let muid = uuid::Uuid::new_v4().simple().to_string().to_uppercase();
    if let Ok(cookie) = HeaderValue::from_str(&format!("muid={muid};")) {
        headers.insert("Cookie", cookie);
    }
    let (ws, _response) = tokio::time::timeout(
        HANDSHAKE_TIMEOUT,
        tokio_tungstenite::client_async(request, boxed),
    )
    .await
    .map_err(|_| {
        ConnectError::plain(format!(
            "Edge TTS handshake timed out after {}s",
            HANDSHAKE_TIMEOUT.as_secs()
        ))
    })?
    .map_err(|e| match e {
            tokio_tungstenite::tungstenite::Error::Http(resp) => ConnectError {
                message: format!(
                    "Edge TTS handshake rejected (HTTP {})",
                    resp.status()
                ),
                http_status: Some(resp.status().as_u16()),
                server_date: resp
                    .headers()
                    .get("date")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
            },
            other => ConnectError::plain(format!("Edge TTS handshake failed: {other}")),
        })?;
    Ok(ws)
}

/// Parse an RFC 1123 `Date` header to Unix seconds.
fn parse_http_date(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc2822(s)
        .ok()
        .map(|d| d.timestamp())
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(s.trim(), "%a, %d %b %Y %H:%M:%S GMT")
                .ok()
                .map(|n| n.and_utc().timestamp())
        })
}

// ---------------------------------------------------------------------------
// Synthesis
// ---------------------------------------------------------------------------

/// Split a text frame (or binary-frame header block) into its
/// header lines. Header format: `Key:Value` lines.
fn frame_headers(text: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once(':') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

/// Parse one binary frame: returns the audio payload when the
/// frame is an audio frame, `Ok(None)` for the terminal
/// no-content-type empty frame, and an error for anything
/// malformed or unexpected (mirrors the reference's strictness).
fn parse_audio_frame(data: &[u8]) -> Result<Option<Vec<u8>>, ToolError> {
    if data.len() < 2 {
        return Err(ToolError::Other(
            "Edge TTS sent a binary frame shorter than its header length".to_string(),
        ));
    }
    let header_len = u16::from_be_bytes([data[0], data[1]]) as usize;
    if header_len + 2 > data.len() {
        return Err(ToolError::Other(
            "Edge TTS sent a binary frame whose header overruns the frame".to_string(),
        ));
    }
    let header_text = String::from_utf8_lossy(&data[2..2 + header_len]).into_owned();
    let headers = frame_headers(&header_text);
    let payload = &data[2 + header_len..];
    match headers.get("Path").map(String::as_str) {
        Some("audio") => {}
        other => {
            return Err(ToolError::Other(format!(
                "Edge TTS sent a binary frame with unexpected Path: {other:?}"
            )))
        }
    }
    match headers.get("Content-Type").map(String::as_str) {
        Some("audio/mpeg") => {
            if payload.is_empty() {
                return Err(ToolError::Other(
                    "Edge TTS sent an audio frame with no data".to_string(),
                ));
            }
            Ok(Some(payload.to_vec()))
        }
        Some(other) => Err(ToolError::Other(format!(
            "Edge TTS sent audio with unexpected Content-Type: {other}"
        ))),
        None => {
            if payload.is_empty() {
                Ok(None)
            } else {
                Err(ToolError::Other(
                    "Edge TTS sent data with no Content-Type".to_string(),
                ))
            }
        }
    }
}

/// One chunk over one connection; the skew retry wraps this.
async fn stream_chunk_once(ssml: &str) -> Result<Vec<u8>, ConnectError> {
    let url = synthesis_url();
    let mut ws = ws_connect(&url).await?;
    let run = async {
        ws.send(Message::Text(speech_config_frame().into()))
            .await
            .map_err(|e| ConnectError::plain(format!("Edge TTS config send: {e}")))?;
        ws.send(Message::Text(ssml_frame(ssml).into()))
            .await
            .map_err(|e| ConnectError::plain(format!("Edge TTS SSML send: {e}")))?;
        let mut audio: Vec<u8> = Vec::new();
        while let Some(msg) = ws.next().await {
            let msg = msg.map_err(|e| {
                ConnectError::plain(format!("Edge TTS stream error: {e}"))
            })?;
            match msg {
                Message::Text(text) => {
                    let headers = frame_headers(text.as_str());
                    if headers.get("Path").map(String::as_str) == Some("turn.end") {
                        break;
                    }
                    // response / turn.start / audio.metadata carry
                    // nothing this client needs.
                }
                Message::Binary(data) => match parse_audio_frame(&data) {
                    Ok(Some(payload)) => audio.extend_from_slice(&payload),
                    Ok(None) => {}
                    Err(e) => return Err(ConnectError::plain(e.to_string())),
                },
                Message::Close(_) => break,
                _ => {}
            }
        }
        if audio.is_empty() {
            return Err(ConnectError::plain(
                "Edge TTS returned no audio for the text (check the voice and text)"
                    .to_string(),
            ));
        }
        Ok(audio)
    };
    tokio::time::timeout(CHUNK_TIMEOUT, run)
        .await
        .map_err(|_| {
            ConnectError::plain(format!(
                "Edge TTS chunk timed out after {}s",
                CHUNK_TIMEOUT.as_secs()
            ))
        })?
}

/// Synthesize one chunk, applying the reference's clock-skew
/// retry: a 403 handshake with a `Date` header re-derives the
/// token against server time, once.
async fn stream_chunk(ssml: &str) -> Result<Vec<u8>, ToolError> {
    match stream_chunk_once(ssml).await {
        Ok(bytes) => Ok(bytes),
        Err(e) => {
            if e.http_status == Some(403) {
                if let Some(date) = &e.server_date {
                    if let Some(server_secs) = parse_http_date(date) {
                        let local = SystemTime::now()
                            .duration_since(UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        CLOCK_SKEW_SECS
                            .store(server_secs - local, Ordering::Relaxed);
                        return stream_chunk_once(ssml)
                            .await
                            .map_err(|e2| e2.to_tool_error("Edge TTS (after clock-skew retry)"));
                    }
                }
                return Err(ToolError::Http(
                    "Edge TTS handshake rejected (HTTP 403): the service refused the \
                     Sec-MS-GEC token — this build's Edge version constant may be \
                     stale, or the machine clock is off by more than five minutes"
                        .to_string(),
                ));
            }
            Err(e.to_tool_error("Edge TTS"))
        }
    }
}

#[derive(Debug)]
pub struct EdgeOutcome {
    pub bytes: Vec<u8>,
    pub voice: String,
    pub locale: String,
}

/// Synthesize `text` with the Edge engine. Resolves the voice
/// (explicit → language → detection → en-US), chunks the text,
/// streams each chunk, concatenates the mp3 frames, and validates
/// the result before returning it.
pub async fn speak_edge(
    text: &str,
    want_voice: Option<&str>,
    want_lang: Option<&str>,
    rate: &str,
    pitch: &str,
) -> Result<EdgeOutcome, ToolError> {
    let (voices, _live) = edge_voices().await;
    let (voice, locale) = resolve_voice(&voices, want_voice, want_lang, text);
    let cleaned = clean_text(text);
    let chunks = chunk_text(&cleaned);
    if chunks.is_empty() {
        return Err(ToolError::InvalidArgs(
            "text has no speakable content".to_string(),
        ));
    }
    let mut audio: Vec<u8> = Vec::new();
    for chunk in &chunks {
        let ssml = build_ssml(&voice, &locale, rate, pitch, &escape_xml(chunk));
        let bytes = stream_chunk(&ssml).await?;
        audio.extend_from_slice(&bytes);
    }
    if !looks_like_mp3(&audio) {
        return Err(ToolError::Other(format!(
            "Edge TTS returned {} bytes that are not a valid mp3 stream; \
             refusing to save them as audio",
            audio.len()
        )));
    }
    Ok(EdgeOutcome { bytes: audio, voice, locale })
}

/// Estimated duration in seconds of an Edge mp3 (48 kbps CBR).
pub fn mp3_duration_secs(bytes: usize) -> f64 {
    (bytes as f64 * 8.0) / MP3_BITRATE_BPS as f64
}

#[cfg(test)]
#[path = "edge_tests.rs"]
mod tests;
