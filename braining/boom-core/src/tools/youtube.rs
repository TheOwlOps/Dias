//! YouTube tools that need **no API key** — the native
//! alternative to the keyed `youtube` / `youtube-data` MCP catalog
//! servers, which refuse to run without a YouTube Data API v3 key.
//!
//! Routes (all public):
//!
//! * **InnerTube with the ANDROID client profile** — YouTube's own
//!   internal API as used by its Android app. The client key below is
//!   the app identifier Google ships inside the public YouTube app;
//!   it is not a user credential and grants nothing beyond anonymous
//!   public access. From walled IPs the WEB / TV / embedded client
//!   profiles get `This video is unavailable`, while the Android
//!   profile still answers — so Android is the primary profile.
//! * **oEmbed** (`youtube.com/oembed`) as an independent fallback for
//!   basic video metadata.
//! * **Channel RSS** (`feeds/videos.xml`) as an independent fallback
//!   for a channel's uploads.
//!
//! Honest limits: no sign-in state is ever used, so age-gated /
//! members-only / region-locked videos report YouTube's own
//! playability reason; like counts are only present when the public
//! payload carries them; comments cover top-level comments only
//! (reply threads are not expanded — the keyed Data API remains the
//! fuller route for deep comment mining). Comments ride the WEB
//! client profile: the ANDROID `next` payload carries no usable
//! comments continuation from datacenter IPs.

use std::collections::HashMap;

use async_trait::async_trait;
use regex::Regex;
use serde_json::{json, Value};

use super::http::{fetch_url, fetch_url_with_cap};
use super::web::unescape_entities;
use super::{opt_bool, opt_str, opt_u64, req_str, schema_of, Tool, ToolError};

/// Public client identity of YouTube's Android app (shipped in the
/// app itself; the same class of identifier yt-dlp and every other
/// open-source client carries). NOT a user API key.
const ANDROID_API_KEY: &str = "AIzaSyA8eiZmM1FaDVjRy-df2KTyQ_vz_yYM39w";
const ANDROID_UA: &str = "com.google.android.youtube/20.10.38 (Linux; U; Android 15; en_US)";
const CLIENT_VERSION: &str = "20.10.38";
const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";
/// InnerTube search/browse/next payloads routinely exceed the shared
/// fetcher's 1 MiB default cap — the comments `next` payload measured
/// 12.7 MB from this network — so InnerTube and caption calls raise
/// the cap to 16 MiB.
const INNERTUBE_MAX_BODY: usize = 16 * 1024 * 1024;

/// Public client identity of YouTube's web player (the key shipped in
/// every youtube.com page). Used ONLY for the comments route: the
/// ANDROID `next` payload carries no usable comments continuation
/// from datacenter IPs, while the WEB one does (AUDIT.md).
const WEB_API_KEY: &str = "AIzaSyAO_FJ2SlqU8Q4STEHLGCilw_Y9_11qcW8";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                      (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const WEB_CLIENT_VERSION: &str = "2.20241126.01.00";

fn android_context() -> Value {
    json!({
        "client": {
            "clientName": "ANDROID",
            "clientVersion": CLIENT_VERSION,
            "deviceMake": "Google",
            "deviceModel": "Pixel 9",
            "osName": "Android",
            "osVersion": "15",
            "androidSdkVersion": 35,
            "hl": "en",
            "gl": "US",
            "userAgent": ANDROID_UA,
        }
    })
}

fn web_context() -> Value {
    json!({
        "client": {
            "clientName": "WEB",
            "clientVersion": WEB_CLIENT_VERSION,
            "hl": "en",
            "gl": "US",
            "userAgent": WEB_UA,
        }
    })
}

/// One InnerTube call through the shared SSRF/shield-checked fetcher
/// (ANDROID client profile — the primary for player/search/browse).
async fn innertube(endpoint: &str, payload: Value, timeout: u64) -> Result<Value, ToolError> {
    innertube_as(endpoint, payload, timeout, false).await
}

/// InnerTube call with the WEB client profile (comments route).
async fn innertube_web(endpoint: &str, payload: Value, timeout: u64) -> Result<Value, ToolError> {
    innertube_as(endpoint, payload, timeout, true).await
}

async fn innertube_as(
    endpoint: &str,
    mut payload: Value,
    timeout: u64,
    web: bool,
) -> Result<Value, ToolError> {
    let (context, key, ua, client_name, client_version) = if web {
        (web_context(), WEB_API_KEY, WEB_UA, "1", WEB_CLIENT_VERSION)
    } else {
        (android_context(), ANDROID_API_KEY, ANDROID_UA, "3", CLIENT_VERSION)
    };
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("context".to_string(), context);
    }
    let url = format!("{INNERTUBE_BASE}/{endpoint}?key={key}&prettyPrint=false");
    let headers = HashMap::from([
        ("Content-Type".to_string(), "application/json".to_string()),
        ("User-Agent".to_string(), ua.to_string()),
        ("X-YouTube-Client-Name".to_string(), client_name.to_string()),
        ("X-YouTube-Client-Version".to_string(), client_version.to_string()),
        // Identity encoding: gzipped YouTube responses come back
        // through some proxies with corrupted streams (reqwest
        // "error decoding response body") — hit on the player,
        // timedtext and next routes from this network. The plain
        // bodies fit the 16 MiB cap. Verified 2026-11-10 (AUDIT.md).
        ("Accept-Encoding".to_string(), "identity".to_string()),
    ]);
    let body = serde_json::to_vec(&payload).map_err(|e| ToolError::Other(e.to_string()))?;
    // One retry on transport-level failure: these read-only queries
    // cross proxies that intermittently reset or corrupt a stream
    // (observed repeatedly from datacenter egress — a call that
    // failed with "error decoding response body" succeeds verbatim
    // seconds later). A non-2xx STATUS is a definitive answer and is
    // never retried.
    let mut fetched = None;
    for attempt in 0..2 {
        match fetch_url_with_cap(
            "POST",
            &url,
            &headers,
            Some(body.clone()),
            timeout,
            INNERTUBE_MAX_BODY,
        )
        .await
        {
            Ok(f) => {
                fetched = Some(f);
                break;
            }
            Err(e) if attempt == 0 && matches!(e, ToolError::Http(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    let fetched = fetched.expect("loop either sets fetched or returns");
    if !(200..300).contains(&fetched.status) {
        return Err(ToolError::Http(format!(
            "youtube {endpoint}: HTTP status {}",
            fetched.status
        )));
    }
    serde_json::from_str(&fetched.body)
        .map_err(|e| ToolError::Other(format!("youtube {endpoint}: bad JSON: {e}")))
}

/// Collect every value stored under `key` anywhere in the tree
/// (InnerTube payloads nest renderers deeply and inconsistently).
fn find_all<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    find_all_depth(v, key, out, 0);
}

fn find_all_depth<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>, depth: usize) {
    if depth > 48 {
        return;
    }
    match v {
        Value::Object(map) => {
            if let Some(hit) = map.get(key) {
                out.push(hit);
            }
            for val in map.values() {
                find_all_depth(val, key, out, depth + 1);
            }
        }
        Value::Array(items) => {
            for item in items {
                find_all_depth(item, key, out, depth + 1);
            }
        }
        _ => {}
    }
}

fn find_first<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    let mut out = Vec::new();
    find_all(v, key, &mut out);
    out.into_iter().next()
}

/// YouTube's universal text shape: `{simpleText}` or `{runs:[{text}]}`
/// (plus the accessibility-label fallback some renderers use).
fn text_of(v: &Value) -> String {
    if let Some(s) = v.get("simpleText").and_then(Value::as_str) {
        return s.to_string();
    }
    if let Some(runs) = v.get("runs").and_then(Value::as_array) {
        let joined: String = runs
            .iter()
            .filter_map(|r| r.get("text").and_then(Value::as_str))
            .collect();
        if !joined.is_empty() {
            return joined;
        }
    }
    v.pointer("/accessibility/accessibilityData/label")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Extract an 11-char video id from a raw id or any common YouTube
/// URL shape (watch / youtu.be / shorts / embed / live / music).
pub(crate) fn parse_video_id(input: &str) -> Option<String> {
    let s = input.trim();
    let valid = |c: &str| {
        c.len() == 11
            && c.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    };
    if valid(s) {
        return Some(s.to_string());
    }
    for marker in ["v=", "youtu.be/", "/shorts/", "/embed/", "/live/", "/v/"] {
        if let Some(pos) = s.find(marker) {
            let rest = &s[pos + marker.len()..];
            let id: String = rest
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
                .collect();
            if valid(&id) {
                return Some(id);
            }
        }
    }
    None
}

/// Extract a playlist id from a raw id or a URL carrying `list=`.
pub(crate) fn parse_playlist_id(input: &str) -> Option<String> {
    let s = input.trim();
    if let Some(pos) = s.find("list=") {
        let rest = &s[pos + 5..];
        let id: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '-' || *ch == '_')
            .collect();
        return if id.len() >= 10 { Some(id) } else { None };
    }
    let ok = s.len() >= 13
        && s.chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    if ok {
        Some(s.to_string())
    } else {
        None
    }
}

fn video_url(id: &str) -> String {
    format!("https://www.youtube.com/watch?v={id}")
}

/// Map any of the video renderer shapes (compact / grid / playlist /
/// plain) onto one output row. Returns `None` without an id.
fn video_row(v: &Value) -> Option<Value> {
    let id = v.get("videoId")?.as_str()?;
    let title = v
        .get("title")
        .map(text_of)
        .unwrap_or_default()
        .trim()
        .to_string();
    let channel = v
        .get("longBylineText")
        .or_else(|| v.get("shortBylineText"))
        .map(text_of)
        .unwrap_or_default();
    let duration = v
        .get("lengthText")
        .map(text_of)
        .unwrap_or_default();
    let views = v
        .get("viewCountText")
        .map(text_of)
        .unwrap_or_default();
    let published = v
        .get("publishedTimeText")
        .map(text_of)
        .unwrap_or_default();
    let mut row = json!({
        "video_id": id,
        "title": title,
        "url": video_url(id),
    });
    if !channel.is_empty() {
        row["channel"] = json!(channel);
    }
    if !duration.is_empty() {
        row["duration"] = json!(duration);
    }
    if !views.is_empty() {
        row["views"] = json!(views);
    }
    if !published.is_empty() {
        row["published"] = json!(published);
    }
    Some(row)
}

fn collect_video_rows(raw: &Value, max: usize) -> Vec<Value> {
    let mut renderers: Vec<&Value> = Vec::new();
    for key in ["compactVideoRenderer", "videoRenderer", "gridVideoRenderer"] {
        find_all(raw, key, &mut renderers);
    }
    let mut seen: Vec<String> = Vec::new();
    let mut rows = Vec::new();
    for r in renderers {
        if rows.len() >= max {
            break;
        }
        if let Some(row) = video_row(r) {
            let id = row["video_id"].as_str().unwrap_or_default().to_string();
            if !seen.contains(&id) {
                seen.push(id);
                rows.push(row);
            }
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Player + captions
// ---------------------------------------------------------------------------

async fn fetch_player(video_id: &str, timeout: u64) -> Result<Value, ToolError> {
    innertube(
        "player",
        json!({
            "videoId": video_id,
            "playbackContext": {"contentPlaybackContext": {"signatureTimestamp": 20000}},
            "racyCheckOk": true,
            "contentCheckOk": true,
        }),
        timeout,
    )
    .await
}

/// `Some(reason)` when YouTube refuses playback (age gate, region
/// lock, members-only, or an IP wall) — the caller surfaces it.
fn playability_block(raw: &Value) -> Option<String> {
    let status = raw
        .pointer("/playabilityStatus/status")
        .and_then(Value::as_str)
        .unwrap_or("UNKNOWN");
    if status == "OK" {
        return None;
    }
    let reason = raw
        .pointer("/playabilityStatus/reason")
        .and_then(Value::as_str)
        .unwrap_or(status);
    Some(reason.to_string())
}

fn caption_tracks(raw: &Value) -> Vec<Value> {
    raw.pointer("/captions/playerCaptionsTracklistRenderer/captionTracks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn track_summary(t: &Value) -> Value {
    json!({
        "language": str_at(t, "languageCode"),
        "kind": if str_at(t, "kind") == "asr" { "auto" } else { "manual" },
        "name": text_of(t.get("name").unwrap_or(&Value::Null)),
        "translatable": t.get("isTranslatable").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Track choice: exact-language manual > exact-language auto >
/// any manual > first auto. `None` when the video has no tracks or
/// none match a requested language.
fn select_track<'a>(tracks: &'a [Value], want_lang: Option<&str>) -> Option<&'a Value> {
    fn lang_of<'b>(t: &'b Value) -> &'b str {
        str_at(t, "languageCode")
    }
    fn is_asr(t: &Value) -> bool {
        str_at(t, "kind") == "asr"
    }
    if let Some(want) = want_lang {
        let want = want.to_lowercase();
        let base = want.split('-').next().unwrap_or(&want).to_string();
        let matches = |t: &Value| {
            let l = lang_of(t).to_lowercase();
            l == want || l.split('-').next().unwrap_or(&l) == base
        };
        if let Some(t) = tracks.iter().find(|t| matches(t) && !is_asr(t)) {
            return Some(t);
        }
        if let Some(t) = tracks.iter().find(|t| matches(t) && is_asr(t)) {
            return Some(t);
        }
        return None;
    }
    tracks
        .iter()
        .find(|t| !is_asr(t))
        .or_else(|| tracks.first())
}

/// Parse a timedtext **srv3** document into `(start_seconds, text)`
/// cues. (The Android caption URLs serve srv3 regardless of the
/// `fmt` parameter, so this is the one format we must parse.)
fn parse_srv3(xml: &str) -> Vec<(f64, String)> {
    let p_re = Regex::new(r#"(?s)<p t="(\d+)"[^>]*>(.*?)</p>"#).expect("hardcoded regex");
    let tag_re = Regex::new(r"<[^>]+>").expect("hardcoded regex");
    let mut cues = Vec::new();
    for cap in p_re.captures_iter(xml) {
        let start_ms: f64 = cap[1].parse().unwrap_or(0.0);
        let text = unescape_entities(&tag_re.replace_all(&cap[2], ""))
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if !text.is_empty() {
            cues.push((start_ms / 1000.0, text));
        }
    }
    cues
}

async fn fetch_timedtext(base_url: &str, timeout: u64) -> Result<String, ToolError> {
    // `Accept-Encoding: identity`: the gzipped variant of this small
    // XML comes back through some proxies with a corrupted stream
    // (reqwest "error decoding response body"); the plain body is
    // only ~19 KB. Verified 2026-11-10 (AUDIT.md).
    let headers = HashMap::from([
        ("User-Agent".to_string(), ANDROID_UA.to_string()),
        ("Accept-Encoding".to_string(), "identity".to_string()),
    ]);
    // Same one-retry posture as innertube_as (transport flakiness).
    let mut fetched = None;
    for attempt in 0..2 {
        match fetch_url_with_cap("GET", base_url, &headers, None, timeout, INNERTUBE_MAX_BODY)
            .await
        {
            Ok(f) => {
                fetched = Some(f);
                break;
            }
            Err(e) if attempt == 0 && matches!(e, ToolError::Http(_)) => continue,
            Err(e) => return Err(e),
        }
    }
    let fetched = fetched.expect("loop either sets fetched or returns");
    if !(200..300).contains(&fetched.status) {
        return Err(ToolError::Http(format!(
            "youtube timedtext: HTTP status {}",
            fetched.status
        )));
    }
    Ok(fetched.body)
}

/// Caption cues for the video-analysis pipeline (`video_analyze`):
/// the best caption track (manual preferred, via the same
/// [`select_track`] the transcript tool uses) as timed cues in the
/// shared `boom_video::Cue` shape. Cue ends are the next cue's start;
/// the last cue ends at the video's duration. A video with NO caption
/// tracks is `Ok(vec![])` — the caller falls back to whisper — while
/// transport failures and playability refusals stay errors.
pub(crate) async fn fetch_captions(
    video_id: &str,
    timeout: u64,
) -> Result<Vec<boom_video::Cue>, ToolError> {
    let raw = fetch_player(video_id, timeout).await?;
    if let Some(reason) = playability_block(&raw) {
        return Err(ToolError::Other(format!(
            "youtube captions: YouTube refused playback data for this video: {reason}"
        )));
    }
    let tracks = caption_tracks(&raw);
    let Some(track) = select_track(&tracks, None) else {
        return Ok(Vec::new());
    };
    let url = str_at(track, "baseUrl");
    if url.is_empty() {
        return Ok(Vec::new());
    }
    let xml = fetch_timedtext(url, timeout).await?;
    let parsed = parse_srv3(&xml);
    let duration: f64 = raw
        .get("videoDetails")
        .map(|vd| str_at(vd, "lengthSeconds").parse().unwrap_or(0.0))
        .unwrap_or(0.0);
    let mut cues = Vec::with_capacity(parsed.len());
    for (i, (start, text)) in parsed.iter().enumerate() {
        let end = parsed
            .get(i + 1)
            .map(|c| c.0)
            .filter(|e| *e > *start)
            .unwrap_or(if duration > *start { duration } else { *start + 2.0 });
        cues.push(boom_video::Cue {
            start_s: *start,
            end_s: end,
            text: text.clone(),
        });
    }
    Ok(cues)
}

/// A downloadable media stream for one YouTube video, parsed from
/// the player payload's `streamingData` (decision D1 of the
/// video-analysis design: best-effort, direct URLs only — a format
/// that carries only a `signatureCipher` is skipped, never solved).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MediaOffer {
    /// Direct URL of the video stream (progressive, or video-only
    /// adaptive when `audio_url` is set).
    pub url: String,
    /// Direct URL of a separate audio-only stream to mux in, when
    /// the best video stream carries no audio of its own.
    pub audio_url: Option<String>,
    /// Container/extension for the saved file ("mp4").
    pub container: String,
    /// Approximate total download size when YouTube reports it.
    pub approx_bytes: Option<u64>,
}

/// The direct URL of one streaming format, or `None` when the format
/// is cipher-only (no plain `url` field).
fn format_direct_url(f: &Value) -> Option<String> {
    f.get("url")
        .and_then(Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
}

fn format_height(f: &Value) -> u64 {
    f.get("height").and_then(Value::as_u64).unwrap_or(0)
}

fn format_bitrate(f: &Value) -> u64 {
    f.get("bitrate").and_then(Value::as_u64).unwrap_or(0)
}

fn format_len(f: &Value) -> Option<u64> {
    f.get("contentLength")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| f.get("contentLength").and_then(Value::as_u64))
}

fn mime_starts(f: &Value, prefix: &str) -> bool {
    f.get("mimeType")
        .and_then(Value::as_str)
        .map(|m| m.starts_with(prefix))
        .unwrap_or(false)
}

/// Pick the media offer out of a `streamingData` payload. Pure, so
/// the choice rules are unit-testable offline:
///
/// 1. A progressive mp4 format (audio+video in one stream) with a
///    direct URL — the highest-resolution one.
/// 2. Else the best adaptive video-only mp4 at most 720p plus the
///    best audio-only m4a, both with direct URLs (the caller muxes
///    them with `ffmpeg -c copy`).
/// 3. Else `None` — cipher-only payloads are NOT worked around.
pub(crate) fn parse_media_offer(streaming: &Value) -> Option<MediaOffer> {
    let formats = streaming
        .get("formats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut progressive: Vec<&Value> = formats
        .iter()
        .filter(|f| mime_starts(f, "video/mp4") && format_direct_url(f).is_some())
        .collect();
    progressive.sort_by_key(|f| (format_height(f), format_bitrate(f)));
    if let Some(best) = progressive.last() {
        return Some(MediaOffer {
            url: format_direct_url(best)?,
            audio_url: None,
            container: "mp4".to_string(),
            approx_bytes: format_len(best),
        });
    }
    let adaptive = streaming
        .get("adaptiveFormats")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut videos: Vec<&Value> = adaptive
        .iter()
        .filter(|f| {
            mime_starts(f, "video/mp4")
                && format_height(f) > 0
                && format_height(f) <= 720
                && format_direct_url(f).is_some()
        })
        .collect();
    videos.sort_by_key(|f| (format_height(f), format_bitrate(f)));
    let mut audios: Vec<&Value> = adaptive
        .iter()
        .filter(|f| mime_starts(f, "audio/mp4") && format_direct_url(f).is_some())
        .collect();
    audios.sort_by_key(|f| format_bitrate(f));
    let (video, audio) = (videos.last()?, audios.last()?);
    let approx = match (format_len(video), format_len(audio)) {
        (Some(v), Some(a)) => Some(v + a),
        (v, a) => v.or(a),
    };
    Some(MediaOffer {
        url: format_direct_url(video)?,
        audio_url: format_direct_url(audio),
        container: "mp4".to_string(),
        approx_bytes: approx,
    })
}

/// Best-effort downloadable media for a video (D1): parse the
/// `streamingData` of the same player payload the metadata tools
/// already fetch. `None` when YouTube refuses playback or no format
/// carries a direct URL — the caller degrades to transcript-only.
pub(crate) async fn youtube_media_url(video_id: &str, timeout: u64) -> Option<MediaOffer> {
    let raw = fetch_player(video_id, timeout).await.ok()?;
    if playability_block(&raw).is_some() {
        return None;
    }
    parse_media_offer(raw.get("streamingData")?)
}

/// oEmbed fallback: title/author/thumbnail only, but served from an
/// independent route that answers even when InnerTube is walled.
async fn fetch_oembed(video_id: &str, timeout: u64) -> Result<Value, ToolError> {
    let url = format!(
        "https://www.youtube.com/oembed?url={}&format=json",
        super::web::url_encode(&video_url(video_id))
    );
    let headers = HashMap::from([("User-Agent".to_string(), ANDROID_UA.to_string())]);
    let fetched = fetch_url("GET", &url, &headers, None, timeout).await?;
    if !(200..300).contains(&fetched.status) {
        return Err(ToolError::Http(format!(
            "youtube oembed: HTTP status {}",
            fetched.status
        )));
    }
    serde_json::from_str(&fetched.body)
        .map_err(|e| ToolError::Other(format!("youtube oembed: bad JSON: {e}")))
}

fn video_arg(args: &Value) -> Result<String, ToolError> {
    let raw = req_str(args, "video")?;
    parse_video_id(&raw).ok_or_else(|| {
        ToolError::InvalidArgs(format!("cannot find a YouTube video id in '{raw}'"))
    })
}

fn fmt_hms(total_secs: u64) -> String {
    let (h, m, s) = (total_secs / 3600, (total_secs % 3600) / 60, total_secs % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ---------------------------------------------------------------------------
// youtube_video
// ---------------------------------------------------------------------------

pub struct YoutubeVideo;

#[async_trait]
impl Tool for YoutubeVideo {
    fn name(&self) -> &str {
        "youtube_video"
    }
    fn description(&self) -> &str {
        "Full public metadata for ONE YouTube video — title, channel, description, \
         duration, view count, upload date, category, tags and the list of available \
         caption languages — read from YouTube's public keyless routes. NO API key \
         needed (this is the keyless replacement for the keyed YouTube MCP servers). \
         `video` accepts a video id or any YouTube URL (watch, youtu.be, shorts, live). \
         If YouTube refuses playback data for a video (age-gated, members-only, \
         region-locked, or this network is walled), basic fields fall back to oEmbed \
         and the refusal reason is reported in the result. This metadata alone \
         never justifies a timestamped segment or chapter list — segment times \
         must come from `youtube_transcript` cue start times."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("video", "string", "Video id or YouTube URL"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &["video"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let video_id = video_arg(&args)?;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);
        let raw = fetch_player(&video_id, timeout).await;
        match raw {
            Ok(raw) if playability_block(&raw).is_none() => {
                let vd = raw.get("videoDetails").cloned().unwrap_or(json!({}));
                let micro = raw
                    .pointer("/microformat/microformatDataRenderer")
                    .cloned()
                    .unwrap_or(json!({}));
                let len_secs: u64 = str_at(&vd, "lengthSeconds").parse().unwrap_or(0);
                let desc = str_at(&vd, "shortDescription");
                let tracks = caption_tracks(&raw);
                let thumbs = vd
                    .pointer("/thumbnail/thumbnails")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let mut out = json!({
                    "video_id": video_id,
                    "url": video_url(&video_id),
                    "title": str_at(&vd, "title"),
                    "channel": str_at(&vd, "author"),
                    "channel_id": str_at(&vd, "channelId"),
                    "description": desc.chars().take(3000).collect::<String>(),
                    "duration_seconds": len_secs,
                    "duration": fmt_hms(len_secs),
                    "view_count": str_at(&vd, "viewCount").parse::<u64>().unwrap_or(0),
                    "upload_date": str_at(&micro, "publishDate"),
                    "category": str_at(&micro, "category"),
                    "tags": vd.get("keywords").cloned().unwrap_or(json!([])),
                    "caption_tracks": tracks.iter().map(track_summary).collect::<Vec<_>>(),
                    "thumbnail": thumbs.last().map(|t| str_at(t, "url").to_string()).unwrap_or_default(),
                    "source": "innertube",
                });
                if desc.is_empty() {
                    out["description"] = json!(str_at(&micro, "description"));
                }
                Ok(out)
            }
            other => {
                // Player route refused or failed: oEmbed still gives
                // the honest basics. Report WHY the full route failed.
                let reason = match &other {
                    Ok(raw) => playability_block(raw)
                        .unwrap_or_else(|| "unknown playability state".to_string()),
                    Err(e) => e.to_string(),
                };
                let oe = fetch_oembed(&video_id, timeout).await.map_err(|_| {
                    ToolError::Other(format!(
                        "youtube_video: full metadata unavailable ({reason}); \
                         oEmbed fallback also failed"
                    ))
                })?;
                Ok(json!({
                    "video_id": video_id,
                    "url": video_url(&video_id),
                    "title": str_at(&oe, "title"),
                    "channel": str_at(&oe, "author_name"),
                    "channel_url": str_at(&oe, "author_url"),
                    "thumbnail": str_at(&oe, "thumbnail_url"),
                    "source": "oembed",
                    "note": format!("full metadata refused by YouTube: {reason}"),
                }))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// youtube_transcript
// ---------------------------------------------------------------------------

/// Round a cue start to tenths of a second — the precision cue starts
/// are reported at everywhere in this module.
fn round1s(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

/// The pagination window over a cue list: cues whose start falls inside
/// `[start_s, end_s)` (`end_s = None` means through the last cue). BOTH
/// transcript modes page through this — text is joined from the window,
/// timestamped cues are the window — so a caller paging a long video in
/// time slices gets exactly the cues of each slice, never the head of
/// the track silently re-served. Pure, so it is unit-testable offline.
fn window_cues(cues: &[(f64, String)], start_s: f64, end_s: Option<f64>) -> Vec<(f64, String)> {
    cues.iter()
        .filter(|(s, _)| *s >= start_s && end_s.map_or(true, |e| *s < e))
        .cloned()
        .collect()
}

/// Coverage facts attached to EVERY transcript result, so the caller
/// can SEE the window its timestamps are anchored to: the video's full
/// duration, how many cues the whole track has vs how many this call
/// returned, and the first/last returned cue start times. A caller
/// holding cues that end at 600s of a 3600s video can no longer
/// honestly stretch segment times across the full hour — the gap is
/// printed in the result itself.
fn coverage_json(total_cues: usize, windowed: &[(f64, String)], duration_seconds: u64) -> Value {
    json!({
        "duration_seconds": duration_seconds,
        "duration": fmt_hms(duration_seconds),
        "cue_count": total_cues,
        "cues_returned": windowed.len(),
        "covered_from_s": windowed.first().map(|c| round1s(c.0)),
        "covered_to_s": windowed.last().map(|c| round1s(c.0)),
        "partial_coverage": windowed.len() != total_cues,
    })
}

pub struct YoutubeTranscript;

#[async_trait]
impl Tool for YoutubeTranscript {
    fn name(&self) -> &str {
        "youtube_transcript"
    }
    fn description(&self) -> &str {
        "The transcript of a YouTube video — its spoken words as text, taken from \
         the video's captions / subtitles over YouTube's public timedtext route — \
         NO API key needed. `language` picks a caption language (for example \
         English or Vietnamese); without it the best available track is used \
         (manual captions \
         preferred over auto-generated subtitles). If the requested language has \
         no track but tracks are translatable, an auto-translated track is \
         fetched. Set `timestamps: true` to also get per-cue start times for \
         each caption cue. Page a long video in time windows with `start_s` / \
         `end_s` (seconds) — the window applies in both text and timestamps \
         modes. Every result reports its coverage: `duration_seconds`, \
         `cue_count` (cues in the whole track), `cues_returned`, \
         `covered_from_s` / `covered_to_s` (start times of the first / last \
         returned cue), `partial_coverage` and `truncated`. GROUNDING RULES \
         for anything you build from this: (1) a segment or chapter timestamp \
         is ONLY ever a returned cue's `start_s` — never estimate, scale or \
         extrapolate times from the text, the segment order, or the video's \
         total duration; (2) when `covered_to_s` falls short of \
         `duration_seconds` you have NOT seen the whole video — page the \
         remaining ranges with `start_s` / `end_s` before presenting \
         whole-video segments, and state the range your timestamps are \
         anchored to while coverage is partial; (3) videos without any \
         captions return an error saying so — then state plainly that the \
         video has no usable transcript and do NOT invent a timestamped \
         segment list from the title, description or guesswork. Never an \
         invented transcript, never invented segments."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("video", "string", "Video id or YouTube URL"),
                ("language", "string", "Caption language code, e.g. en or vi (optional)"),
                ("timestamps", "boolean", "Include per-cue start times (default false)"),
                ("start_s", "number", "Only cues starting at or after this second (default 0); page long videos in time windows"),
                ("end_s", "number", "Only cues starting before this second (default: through the end)"),
                ("max_chars", "integer", "Max transcript characters (default 20000)"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &["video"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let video_id = video_arg(&args)?;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);
        let want_lang = {
            let l = opt_str(&args, "language", "").trim();
            if l.is_empty() { None } else { Some(l.to_string()) }
        };
        let with_ts = opt_bool(&args, "timestamps", false);
        let max_chars = opt_u64(&args, "max_chars", 20_000).clamp(500, 100_000) as usize;
        let start_s = args
            .get("start_s")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0);
        let end_s = args.get("end_s").and_then(Value::as_f64);
        if let Some(e) = end_s {
            if e <= start_s {
                return Err(ToolError::InvalidArgs(format!(
                    "youtube_transcript: end_s ({e}) must be greater than start_s ({start_s})"
                )));
            }
        }

        let raw = fetch_player(&video_id, timeout).await?;
        if let Some(reason) = playability_block(&raw) {
            return Err(ToolError::Other(format!(
                "youtube_transcript: YouTube refused playback data for this video: {reason}"
            )));
        }
        let tracks = caption_tracks(&raw);
        if tracks.is_empty() {
            return Err(ToolError::Other(
                "youtube_transcript: this video has no captions/subtitles on any track"
                    .to_string(),
            ));
        }
        // Direct track, else an auto-translation of the best track
        // into the requested language (the timedtext `tlang` route).
        let (track, translated) = match select_track(&tracks, want_lang.as_deref()) {
            Some(t) => (t.clone(), false),
            None => {
                let want = want_lang.clone().unwrap_or_default();
                let base = select_track(&tracks, None).cloned().unwrap_or(json!({}));
                if base
                    .get("isTranslatable")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    (base, true)
                } else {
                    let avail: Vec<String> = tracks.iter().map(|t| str_at(t, "languageCode").to_string()).collect();
                    return Err(ToolError::Other(format!(
                        "youtube_transcript: no caption track for language '{want}'; available: {}",
                        avail.join(", ")
                    )));
                }
            }
        };
        let mut url = str_at(&track, "baseUrl").to_string();
        if translated {
            url.push_str(&format!("&tlang={}", want_lang.as_deref().unwrap_or("en")));
        }
        if url.is_empty() {
            return Err(ToolError::Other(
                "youtube_transcript: caption track carries no timedtext URL".to_string(),
            ));
        }
        let xml = fetch_timedtext(&url, timeout).await?;
        let cues = parse_srv3(&xml);
        if cues.is_empty() {
            return Err(ToolError::Other(
                "youtube_transcript: caption track returned an empty transcript".to_string(),
            ));
        }
        let duration_seconds: u64 = raw
            .get("videoDetails")
            .map(|vd| str_at(vd, "lengthSeconds").parse().unwrap_or(0))
            .unwrap_or(0);
        let total_cues = cues.len();
        let windowed = window_cues(&cues, start_s, end_s);
        let full_text: String =
            windowed.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(" ");
        let truncated = full_text.chars().count() > max_chars;
        let text: String = full_text.chars().take(max_chars).collect();
        let mut out = json!({
            "video_id": video_id,
            "language": if translated { want_lang.clone().unwrap_or_default() } else { str_at(&track, "languageCode").to_string() },
            "track_kind": if str_at(&track, "kind") == "asr" { "auto" } else { "manual" },
            "translated": translated,
            "text": text,
            "char_count": text.chars().count(),
            "truncated": truncated,
            "window": {"start_s": start_s, "end_s": end_s},
        });
        if let Some(cov) = coverage_json(total_cues, &windowed, duration_seconds).as_object() {
            for (k, v) in cov {
                out[k] = v.clone();
            }
        }
        if windowed.is_empty() {
            // A page past the spoken range is a legitimate empty page,
            // not an error — but say exactly where the speech lives so
            // the caller can widen the window instead of guessing.
            out["note"] = json!(format!(
                "no caption cues fall inside the requested window (start_s={start_s}, end_s={}); \
                 the full track spans {}s to {}s across {total_cues} cues — widen the window",
                end_s.map(|e| e.to_string()).unwrap_or_else(|| "end".to_string()),
                round1s(cues.first().map(|c| c.0).unwrap_or(0.0)),
                round1s(cues.last().map(|c| c.0).unwrap_or(0.0)),
            ));
        }
        if with_ts {
            out["cues"] = json!(windowed
                .iter()
                .map(|(start, t)| json!({"start_s": round1s(*start), "text": t}))
                .collect::<Vec<_>>());
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// youtube_search
// ---------------------------------------------------------------------------

pub struct YoutubeSearch;

#[async_trait]
impl Tool for YoutubeSearch {
    fn name(&self) -> &str {
        "youtube_search"
    }
    fn description(&self) -> &str {
        "Search YouTube for videos by keyword, over YouTube's public keyless \
         search route — NO API key needed. Returns video id, title, channel, \
         duration, view count and published time for each matching video. Use \
         `web_search` for the general web; use this to find videos on YouTube. \
         Get details or a transcript for a result with `youtube_video` / \
         `youtube_transcript`."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("query", "string", "Search query"),
                ("max_results", "integer", "Max results (default 10)"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &["query"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = req_str(&args, "query")?;
        let max_results = opt_u64(&args, "max_results", 10).clamp(1, 25) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);
        let raw = innertube("search", json!({"query": query}), timeout).await?;
        let rows = collect_video_rows(&raw, max_results);
        if rows.is_empty() {
            return Err(ToolError::Other(format!(
                "youtube_search: no video results parsed for '{query}' \
                 (YouTube may be walling this network)"
            )));
        }
        Ok(json!({"query": query, "count": rows.len(), "results": rows}))
    }
}

// ---------------------------------------------------------------------------
// youtube_channel
// ---------------------------------------------------------------------------

async fn resolve_channel_id(input: &str, timeout: u64) -> Result<String, ToolError> {
    let s = input.trim();
    if s.starts_with("UC") && s.len() == 24 && !s.contains(['/', ' ', '?']) {
        return Ok(s.to_string());
    }
    let url = if s.starts_with("http") {
        s.to_string()
    } else if let Some(h) = s.strip_prefix("https://www.youtube.com/channel/") {
        if h.len() == 24 {
            return Ok(h.to_string());
        }
        s.to_string()
    } else {
        format!("https://www.youtube.com/@{}", s.trim_start_matches('@'))
    };
    let raw = innertube("navigation/resolve_url", json!({"url": url}), timeout).await?;
    raw.pointer("/endpoint/browseEndpoint/browseId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            ToolError::Other(format!("youtube_channel: cannot resolve '{input}' to a channel"))
        })
}

/// Parse a channel RSS feed (`feeds/videos.xml`) into video rows.
fn parse_channel_rss(xml: &str, max: usize) -> Vec<Value> {
    let entry_re = Regex::new(r"(?s)<entry>(.*?)</entry>").expect("hardcoded regex");
    let mut rows = Vec::new();
    for block in entry_re.captures_iter(xml) {
        if rows.len() >= max {
            break;
        }
        let inner = &block[1];
        let tag = |name: &str| -> String {
            let re = Regex::new(&format!(r"(?s)<{name}[^>]*>(.*?)</{name}>")).expect("hardcoded regex");
            re.captures(inner)
                .map(|c| unescape_entities(c[1].trim()))
                .unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        };
        let id = tag("yt:videoId");
        if id.is_empty() {
            continue;
        }
        rows.push(json!({
            "video_id": id,
            "title": tag("title"),
            "url": video_url(&id),
            "published": tag("published"),
        }));
    }
    rows
}

pub struct YoutubeChannel;

#[async_trait]
impl Tool for YoutubeChannel {
    fn name(&self) -> &str {
        "youtube_channel"
    }
    fn description(&self) -> &str {
        "A YouTube channel's identity and latest uploads — NO API key needed. \
         `channel` accepts a UC channel id, an @handle, or a channel URL. Returns \
         the channel title and its most recent uploads (id, title, duration) \
         from the channel's public uploads playlist. If that route is walled, \
         uploads fall back to the channel's public RSS feed (titles and \
         dates only)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("channel", "string", "Channel UC id, @handle, or channel URL"),
                ("max_results", "integer", "Max videos to return (default 20)"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &["channel"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let input = req_str(&args, "channel")?;
        let max_results = opt_u64(&args, "max_results", 20).clamp(1, 30) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);
        let channel_id = resolve_channel_id(&input, timeout).await?;
        // A channel's uploads live in its auto-generated "UU" playlist
        // (UC… → UU…). Browsing it (VL…) with the ANDROID client is the
        // keyless route that answers from datacenter IPs: the channel
        // page's own Videos-tab browse is refused (HTTP 400) for the
        // ANDROID client, and the WEB client now serves lockupViewModel
        // rows that carry no duration. Verified 2026-11-10 (AUDIT.md).
        let uploads_id = format!("UU{}", &channel_id[2..]);
        let first = innertube(
            "browse",
            json!({"browseId": format!("VL{uploads_id}")}),
            timeout,
        )
        .await;
        let (mut videos, mut title, mut source) =
            (Vec::new(), String::new(), "innertube-uploads");
        let vanity = format!("https://www.youtube.com/channel/{channel_id}");
        if let Ok(mut raw) = first {
            if let Some(hdr) = find_first(&raw, "playlistHeaderRenderer") {
                let t = text_of(hdr.get("title").unwrap_or(&Value::Null));
                title = t.strip_prefix("Uploads from ").unwrap_or(&t).to_string();
            }
            let mut seen: Vec<String> = Vec::new();
            for _page in 0..4 {
                let mut items: Vec<&Value> = Vec::new();
                find_all(&raw, "playlistVideoRenderer", &mut items);
                for item in items {
                    if videos.len() >= max_results {
                        break;
                    }
                    if let Some(row) = video_row(item) {
                        let id = row["video_id"].as_str().unwrap_or_default().to_string();
                        if !seen.contains(&id) {
                            seen.push(id);
                            videos.push(row);
                        }
                    }
                }
                if videos.len() >= max_results {
                    break;
                }
                let mut conts: Vec<&Value> = Vec::new();
                find_all(&raw, "continuationCommand", &mut conts);
                let token = conts
                    .iter()
                    .filter_map(|c| c.get("token").and_then(Value::as_str))
                    .next_back()
                    .map(str::to_string);
                match token {
                    Some(tok) => {
                        raw = match innertube("browse", json!({"continuation": tok}), timeout)
                            .await
                        {
                            Ok(r) => r,
                            Err(_) => break,
                        };
                    }
                    None => break,
                }
            }
        }
        if videos.is_empty() {
            // RSS fallback: keyless and independently hosted.
            let headers = HashMap::from([("User-Agent".to_string(), ANDROID_UA.to_string())]);
            let feed = fetch_url(
                "GET",
                &format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}"),
                &headers,
                None,
                timeout,
            )
            .await;
            if let Ok(f) = feed {
                if (200..300).contains(&f.status) {
                    videos = parse_channel_rss(&f.body, max_results);
                    source = "rss";
                }
            }
        }
        if videos.is_empty() {
            return Err(ToolError::Other(format!(
                "youtube_channel: no uploads found for channel {channel_id} \
                 (uploads browse and RSS routes both empty)"
            )));
        }
        Ok(json!({
            "channel_id": channel_id,
            "title": title,
            "vanity_url": vanity,
            "count": videos.len(),
            "videos": videos,
            "source": source,
        }))
    }
}

// ---------------------------------------------------------------------------
// youtube_playlist
// ---------------------------------------------------------------------------

pub struct YoutubePlaylist;

#[async_trait]
impl Tool for YoutubePlaylist {
    fn name(&self) -> &str {
        "youtube_playlist"
    }
    fn description(&self) -> &str {
        "The videos in a public YouTube playlist — NO API key needed. `playlist` \
         accepts a playlist id (PL…, OL…, UU…) or any URL carrying `list=`. Follows \
         playlist continuation pages up to `max_results` (default 30, max 100). \
         Returns playlist title, the reported total, and per-video id/title/ \
         channel/duration."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("playlist", "string", "Playlist id or URL with list="),
                ("max_results", "integer", "Max videos to return (default 30)"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &["playlist"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let raw_input = req_str(&args, "playlist")?;
        let playlist_id = parse_playlist_id(&raw_input).ok_or_else(|| {
            ToolError::InvalidArgs(format!("cannot find a playlist id in '{raw_input}'"))
        })?;
        let max_results = opt_u64(&args, "max_results", 30).clamp(1, 100) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);

        let mut raw = innertube(
            "browse",
            json!({"browseId": format!("VL{playlist_id}")}),
            timeout,
        )
        .await?;
        let mut title = String::new();
        let mut reported_total = String::new();
        if let Some(hdr) = find_first(&raw, "playlistHeaderRenderer") {
            title = text_of(hdr.get("title").unwrap_or(&Value::Null));
            if let Some(stats) = hdr.get("stats").and_then(Value::as_array) {
                reported_total = stats
                    .iter()
                    .map(text_of)
                    .collect::<Vec<_>>()
                    .join(" · ");
            }
        }
        let mut rows: Vec<Value> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for _page in 0..4 {
            let mut items: Vec<&Value> = Vec::new();
            find_all(&raw, "playlistVideoRenderer", &mut items);
            for item in items {
                if rows.len() >= max_results {
                    break;
                }
                if let Some(mut row) = video_row(item) {
                    let id = row["video_id"].as_str().unwrap_or_default().to_string();
                    if seen.contains(&id) {
                        continue;
                    }
                    seen.push(id);
                    if let Some(idx) = item.get("index") {
                        row["index"] = json!(text_of(idx));
                    }
                    rows.push(row);
                }
            }
            if rows.len() >= max_results {
                break;
            }
            let mut conts: Vec<&Value> = Vec::new();
            find_all(&raw, "continuationCommand", &mut conts);
            let token = conts
                .iter()
                .filter_map(|c| c.get("token").and_then(Value::as_str))
                .next_back()
                .map(str::to_string);
            match token {
                Some(tok) => {
                    raw = innertube("browse", json!({"continuation": tok}), timeout).await?;
                }
                None => break,
            }
        }
        if rows.is_empty() {
            return Err(ToolError::Other(format!(
                "youtube_playlist: no videos parsed for playlist {playlist_id} \
                 (private playlist, or YouTube is walling this network)"
            )));
        }
        Ok(json!({
            "playlist_id": playlist_id,
            "title": title,
            "reported": reported_total,
            "count": rows.len(),
            "videos": rows,
        }))
    }
}

// ---------------------------------------------------------------------------
// youtube_comments
// ---------------------------------------------------------------------------

/// The continuation token of the comments section in a WEB `next`
/// payload: the `continuationItemRenderer` inside the
/// `itemSectionRenderer` whose targetId is the comments section.
/// Fishing through every continuation token in the tree is unreliable
/// (related-videos tokens come first), so target the section itself.
fn comments_section_token(next: &Value) -> Option<String> {
    let mut sections: Vec<&Value> = Vec::new();
    find_all(next, "itemSectionRenderer", &mut sections);
    // Prefer the main comments section; the engagement-panel variant
    // is a fallback (its continuation renders panel chrome first).
    for wanted in ["comments-section", "engagement-panel-comments-section"] {
        for s in &sections {
            if s.get("targetId").and_then(Value::as_str) == Some(wanted) {
                if let Some(tok) = find_first(s, "continuationItemRenderer")
                    .and_then(|cir| {
                        cir.pointer("/continuationEndpoint/continuationCommand/token")
                    })
                    .and_then(Value::as_str)
                {
                    return Some(tok.to_string());
                }
            }
        }
    }
    None
}

/// The "more comments" token of a comments continuation page: the
/// page-level `continuationItemRenderer`. The walker does not descend
/// into comment threads — their nested continuation items load
/// replies, not the next page.
fn comments_next_page_token(page: &Value) -> Option<String> {
    fn walk(v: &Value, out: &mut Option<String>) {
        if out.is_some() {
            return;
        }
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    if out.is_some() {
                        return;
                    }
                    if k == "commentThreadRenderer" || k == "commentRepliesRenderer" {
                        continue;
                    }
                    if k == "continuationItemRenderer" {
                        if let Some(tok) = val
                            .pointer("/continuationEndpoint/continuationCommand/token")
                            .and_then(Value::as_str)
                        {
                            *out = Some(tok.to_string());
                            return;
                        }
                    }
                    walk(val, out);
                }
            }
            Value::Array(items) => {
                for it in items {
                    walk(it, out);
                }
            }
            _ => {}
        }
    }
    let mut out = None;
    walk(page, &mut out);
    out
}

/// The entity key of one comment thread. The view model is wrapped:
/// `commentThreadRenderer.commentViewModel.commentViewModel` carries
/// the `commentKey` (double nesting verified live 2026-11-10), so
/// unwrap until a value actually holding `commentKey` appears.
fn thread_comment_key(thread: &Value) -> Option<String> {
    let mut cur = find_first(thread, "commentViewModel")?;
    for _ in 0..3 {
        if let Some(k) = cur.get("commentKey").and_then(Value::as_str) {
            return Some(k.to_string());
        }
        cur = find_first(cur, "commentViewModel")?;
    }
    None
}

/// Comment rows from one WEB continuation page. Modern payloads keep
/// the data in `commentEntityPayload` records, keyed by the
/// `commentViewModel.commentKey` of each `commentThreadRenderer`
/// (which also fixes the order); legacy `commentRenderer` records
/// are mapped too when a payload still carries them.
fn comment_rows(page: &Value, max: usize) -> Vec<Value> {
    let mut rows = Vec::new();
    let mut renderers: Vec<&Value> = Vec::new();
    find_all(page, "commentRenderer", &mut renderers);
    for r in renderers {
        if rows.len() >= max {
            break;
        }
        let text = text_of(r.get("contentText").unwrap_or(&Value::Null));
        if text.is_empty() {
            continue;
        }
        rows.push(json!({
            "author": text_of(r.get("authorText").unwrap_or(&Value::Null)),
            "text": text,
            "likes": text_of(r.get("voteCount").unwrap_or(&Value::Null)),
            "published": text_of(r.get("publishedTimeText").unwrap_or(&Value::Null)),
            "reply_count": r.get("replyCount").and_then(Value::as_u64).unwrap_or(0),
        }));
    }
    if !rows.is_empty() {
        return rows;
    }
    let mut payloads: Vec<&Value> = Vec::new();
    find_all(page, "commentEntityPayload", &mut payloads);
    let by_key: HashMap<&str, &Value> = payloads
        .iter()
        .filter_map(|p| p.get("key").and_then(Value::as_str).map(|k| (k, *p)))
        .collect();
    let mut threads: Vec<&Value> = Vec::new();
    find_all(page, "commentThreadRenderer", &mut threads);
    for t in threads {
        if rows.len() >= max {
            break;
        }
        let Some(key) = thread_comment_key(t) else {
            continue;
        };
        let Some(p) = by_key.get(key.as_str()) else {
            continue;
        };
        let text = p
            .pointer("/properties/content/content")
            .and_then(Value::as_str)
            .unwrap_or("");
        if text.is_empty() {
            continue;
        }
        rows.push(json!({
            "author": p.pointer("/author/displayName").and_then(Value::as_str).unwrap_or(""),
            "text": text,
            "likes": p.pointer("/toolbar/likeCountNotliked").and_then(Value::as_str).unwrap_or(""),
            "published": p.pointer("/properties/publishedTime").and_then(Value::as_str).unwrap_or(""),
            "reply_count": p
                .pointer("/toolbar/replyCount")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0),
        }));
    }
    rows
}

pub struct YoutubeComments;

#[async_trait]
impl Tool for YoutubeComments {
    fn name(&self) -> &str {
        "youtube_comments"
    }
    fn description(&self) -> &str {
        "Top-level comments on a YouTube video from YouTube's public keyless \
         routes — NO API key needed. Returns author, text, like count text and \
         age per comment, in the order YouTube's continuation route serves them \
         (top comments first). Reply threads are NOT expanded (the keyed Data \
         API remains the fuller route for deep comment mining); a video with \
         comments disabled returns an honest error."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("video", "string", "Video id or YouTube URL"),
                ("max_results", "integer", "Max comments to return (default 20)"),
                ("timeout", "integer", "Timeout in seconds (default 20)"),
            ],
            &["video"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let video_id = video_arg(&args)?;
        let max_results = opt_u64(&args, "max_results", 20).clamp(1, 50) as usize;
        let timeout = opt_u64(&args, "timeout", 20).clamp(3, 60);

        // Comments ride the WEB client profile: its `next` payload
        // names a dedicated comments section carrying its own
        // continuation token, while the ANDROID payload carries no
        // usable comments token from datacenter IPs (verified
        // repeatedly 2026-11-10, AUDIT.md).
        let first = innertube_web("next", json!({"videoId": video_id}), timeout).await?;
        let mut token = comments_section_token(&first).ok_or_else(|| {
            ToolError::Other(
                "youtube_comments: no comments section in YouTube's response \
                 (comments may be disabled, or YouTube is walling this network)"
                    .to_string(),
            )
        })?;
        let mut rows: Vec<Value> = Vec::new();
        for _page in 0..3 {
            if rows.len() >= max_results {
                break;
            }
            let page = innertube_web("next", json!({"continuation": token}), timeout).await?;
            let mut page_rows = comment_rows(&page, max_results - rows.len());
            rows.append(&mut page_rows);
            match comments_next_page_token(&page) {
                Some(tok) => token = tok,
                None => break,
            }
        }
        if rows.is_empty() {
            return Err(ToolError::Other(
                "youtube_comments: no comments returned (comments may be disabled, \
                 or YouTube is walling this network)"
                    .to_string(),
            ));
        }
        Ok(json!({"video_id": video_id, "count": rows.len(), "comments": rows}))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_id_from_all_url_shapes() {
        assert_eq!(parse_video_id("5C_HPTJg5ek").as_deref(), Some("5C_HPTJg5ek"));
        assert_eq!(
            parse_video_id("https://www.youtube.com/watch?v=5C_HPTJg5ek&t=42s").as_deref(),
            Some("5C_HPTJg5ek")
        );
        assert_eq!(
            parse_video_id("https://youtu.be/5C_HPTJg5ek?si=xyz").as_deref(),
            Some("5C_HPTJg5ek")
        );
        assert_eq!(
            parse_video_id("https://www.youtube.com/shorts/5C_HPTJg5ek").as_deref(),
            Some("5C_HPTJg5ek")
        );
        assert_eq!(
            parse_video_id("https://music.youtube.com/watch?v=aqz-KE-bpKQ").as_deref(),
            Some("aqz-KE-bpKQ")
        );
        assert_eq!(parse_video_id("not a video"), None);
        assert_eq!(parse_video_id("https://example.com/watch?v=short"), None);
    }

    #[test]
    fn playlist_id_from_url_and_raw() {
        assert_eq!(
            parse_playlist_id("https://www.youtube.com/playlist?list=PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf")
                .as_deref(),
            Some("PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf")
        );
        assert_eq!(
            parse_playlist_id("PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf").as_deref(),
            Some("PLrAXtmErZgOeiKm4sgNOknGvNjby9efdf")
        );
        assert_eq!(
            parse_playlist_id("https://www.youtube.com/watch?v=5C_HPTJg5ek&list=PLabc1234567890")
                .as_deref(),
            Some("PLabc1234567890")
        );
        assert_eq!(parse_playlist_id("5C_HPTJg5ek"), None);
    }

    #[test]
    fn srv3_cues_parse_with_entities_and_segments() {
        let xml = r#"<?xml version="1.0" encoding="utf-8" ?><timedtext format="3">
        <body>
        <p t="120" d="3480"><s>Code is </s><s>compiled</s></p>
        <p t="3600" d="2000">don&#39;t &amp; panic</p>
        <p t="5600" d="1000">   </p>
        </body></timedtext>"#;
        let cues = parse_srv3(xml);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].1, "Code is compiled");
        assert!((cues[0].0 - 0.12).abs() < 0.001);
        assert_eq!(cues[1].1, "don't & panic");
        assert!((cues[1].0 - 3.6).abs() < 0.001);
    }

    #[test]
    fn track_selection_prefers_manual_then_exact_language() {
        let tracks = vec![
            json!({"languageCode": "en", "kind": "asr", "baseUrl": "u1"}),
            json!({"languageCode": "vi", "kind": "", "baseUrl": "u2"}),
            json!({"languageCode": "en", "kind": "", "baseUrl": "u3"}),
        ];
        // No preference: manual beats ASR (vi manual wins as first manual).
        assert_eq!(str_at(select_track(&tracks, None).unwrap(), "baseUrl"), "u2");
        // Exact language: en manual beats en ASR.
        assert_eq!(str_at(select_track(&tracks, Some("en")).unwrap(), "baseUrl"), "u3");
        // Language with only ASR.
        let tracks2 = vec![json!({"languageCode": "en", "kind": "asr", "baseUrl": "u1"})];
        assert_eq!(str_at(select_track(&tracks2, Some("en-US")).unwrap(), "baseUrl"), "u1");
        // Missing language -> None (caller may try translation).
        assert!(select_track(&tracks, Some("fr")).is_none());
    }

    #[test]
    fn video_row_maps_compact_renderer() {
        let r = json!({
            "videoId": "5C_HPTJg5ek",
            "title": {"runs": [{"text": "Rust in 100 Seconds"}]},
            "longBylineText": {"runs": [{"text": "Fireship"}]},
            "lengthText": {"simpleText": "2:29"},
            "viewCountText": {"simpleText": "2,658,876 views"},
            "publishedTimeText": {"simpleText": "2 years ago"}
        });
        let row = video_row(&r).unwrap();
        assert_eq!(row["video_id"], "5C_HPTJg5ek");
        assert_eq!(row["title"], "Rust in 100 Seconds");
        assert_eq!(row["channel"], "Fireship");
        assert_eq!(row["duration"], "2:29");
        assert_eq!(row["views"], "2,658,876 views");
    }

    #[test]
    fn channel_rss_rows_parse() {
        let xml = r#"<feed xmlns:yt="http://www.youtube.com/xml/schemas/2015">
        <entry><id>yt:video:abc123XYZ09</id><yt:videoId>abc123XYZ09</yt:videoId>
        <title>Some &amp; Title</title><published>2026-11-01T10:00:00+00:00</published></entry>
        <entry><id>yt:video:def456UVW78</id><yt:videoId>def456UVW78</yt:videoId>
        <title>Second</title><published>2026-11-02T10:00:00+00:00</published></entry></feed>"#;
        let rows = parse_channel_rss(xml, 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["video_id"], "abc123XYZ09");
        assert_eq!(rows[0]["title"], "Some & Title");
    }

    #[test]
    fn hms_formatting() {
        assert_eq!(fmt_hms(149), "2:29");
        assert_eq!(fmt_hms(3661), "1:01:01");
        assert_eq!(fmt_hms(59), "0:59");
    }

    #[test]
    fn comments_section_token_targets_the_comments_section() {
        // Related-videos continuations appear earlier in the tree;
        // the finder must return the comments section's token.
        let next = json!({
            "contents": [
                {"itemSectionRenderer": {"targetId": "related-videos", "contents": [
                    {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "RELATED"}}}}
                ]}},
                {"itemSectionRenderer": {"targetId": "comments-section", "contents": [
                    {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "COMMENTS"}}}}
                ]}},
            ]
        });
        assert_eq!(comments_section_token(&next).as_deref(), Some("COMMENTS"));
    }

    #[test]
    fn comment_rows_map_entity_payloads_in_thread_order() {
        let page = json!({
            "frameworkUpdates": {"entityBatchUpdate": {"mutations": [
                {"payload": {"commentEntityPayload": {
                    "key": "K2",
                    "properties": {"commentId": "c2", "content": {"content": "second"}, "publishedTime": "2 days ago"},
                    "author": {"displayName": "@bob"},
                    "toolbar": {"likeCountNotliked": "7", "replyCount": "0"},
                }}},
                {"payload": {"commentEntityPayload": {
                    "key": "K1",
                    "properties": {"commentId": "c1", "content": {"content": "first"}, "publishedTime": "1 year ago"},
                    "author": {"displayName": "@amy"},
                    "toolbar": {"likeCountNotliked": "1K", "replyCount": "13"},
                }}},
            ]}},
            "items": [
                {"commentThreadRenderer": {"commentViewModel": {"commentViewModel": {"commentKey": "K1"}}}},
                {"commentThreadRenderer": {"commentViewModel": {"commentViewModel": {"commentKey": "K2"}}}},
            ]
        });
        let rows = comment_rows(&page, 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["text"], "first");
        assert_eq!(rows[0]["author"], "@amy");
        assert_eq!(rows[0]["likes"], "1K");
        assert_eq!(rows[0]["reply_count"], 13);
        assert_eq!(rows[1]["text"], "second");
    }

    #[test]
    fn comments_next_page_token_skips_reply_continuations() {
        let page = json!({
            "continuationItems": [
                {"commentThreadRenderer": {"replies": {"commentRepliesRenderer": {"contents": [
                    {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "REPLIES"}}}}
                ]}}}},
                {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "NEXTPAGE"}}}},
            ]
        });
        assert_eq!(comments_next_page_token(&page).as_deref(), Some("NEXTPAGE"));
    }

    fn sample_cues() -> Vec<(f64, String)> {
        vec![
            (0.0, "intro".to_string()),
            (10.04, "setup".to_string()),
            (20.0, "core".to_string()),
            (30.0, "demo".to_string()),
            (600.5, "late".to_string()),
            (2400.0, "finale".to_string()),
        ]
    }

    #[test]
    fn transcript_window_pages_by_time() {
        let cues = sample_cues();
        // Default window = the whole track (pre-pagination behaviour).
        let all = window_cues(&cues, 0.0, None);
        assert_eq!(all.len(), cues.len());
        // A middle slice: start inclusive, end exclusive.
        let mid = window_cues(&cues, 15.0, Some(35.0));
        assert_eq!(mid.iter().map(|c| c.0).collect::<Vec<_>>(), vec![20.0, 30.0]);
        let edge = window_cues(&cues, 20.0, Some(30.0));
        assert_eq!(edge.len(), 1);
        assert_eq!(edge[0].1, "core");
        // Tail page of a long video — the range the old head-only text
        // cut made invisible (and got extrapolated over).
        let tail = window_cues(&cues, 600.0, None);
        assert_eq!(
            tail.iter().map(|c| c.1.as_str()).collect::<Vec<_>>(),
            vec!["late", "finale"]
        );
        // A window past the last cue is a legitimate empty page.
        assert!(window_cues(&cues, 3000.0, None).is_empty());
        // Text mode consumes the same window: the joined text holds
        // only the slice's words.
        let text: String = mid.iter().map(|c| c.1.as_str()).collect::<Vec<_>>().join(" ");
        assert_eq!(text, "core demo");
    }

    #[test]
    fn transcript_coverage_reports_window_and_totals() {
        let cues = sample_cues();
        let mid = window_cues(&cues, 15.0, Some(35.0));
        let cov = coverage_json(cues.len(), &mid, 3600);
        assert_eq!(cov["duration_seconds"], 3600);
        assert_eq!(cov["duration"], "1:00:00");
        assert_eq!(cov["cue_count"], 6);
        assert_eq!(cov["cues_returned"], 2);
        assert_eq!(cov["covered_from_s"], 20.0);
        assert_eq!(cov["covered_to_s"], 30.0);
        assert_eq!(cov["partial_coverage"], true);

        let all = window_cues(&cues, 0.0, None);
        let cov = coverage_json(cues.len(), &all, 3600);
        assert_eq!(cov["cues_returned"], 6);
        assert_eq!(cov["covered_from_s"], 0.0);
        assert_eq!(cov["covered_to_s"], 2400.0);
        assert_eq!(cov["partial_coverage"], false);

        let none = window_cues(&cues, 3000.0, None);
        let cov = coverage_json(cues.len(), &none, 3600);
        assert_eq!(cov["cues_returned"], 0);
        assert!(cov["covered_from_s"].is_null());
        assert!(cov["covered_to_s"].is_null());
        assert_eq!(cov["partial_coverage"], true);
    }

    #[test]
    fn transcript_description_and_schema_carry_the_grounding_contract() {
        let d = YoutubeTranscript.description();
        // Rule 1: timestamps only from returned cues, never extrapolated.
        assert!(
            d.contains("never estimate, scale or extrapolate"),
            "description must forbid extrapolated timestamps"
        );
        // Rule 2: coverage is named, paging is explained.
        assert!(d.contains("covered_to_s"), "description must name the coverage fields");
        assert!(d.contains("start_s"), "description must explain paging");
        // Rule 3: no captions -> say so, never invent segments.
        assert!(
            d.contains("do NOT invent a timestamped segment list"),
            "description must forbid invented segments when there is no transcript"
        );
        let schema = YoutubeTranscript.schema();
        assert_eq!(schema["properties"]["start_s"]["type"], "number");
        assert_eq!(schema["properties"]["end_s"]["type"], "number");
    }

    // -----------------------------------------------------------------
    // Live tests — run explicitly:
    //   cargo test -p boom-core youtube -- --ignored --nocapture
    // Verified from a datacenter egress on 2026-11-10 (AUDIT.md).
    // -----------------------------------------------------------------

    #[tokio::test]
    #[ignore = "live YouTube route check"]
    async fn live_video_details() {
        let out = YoutubeVideo
            .execute(json!({"video": "5C_HPTJg5ek"}))
            .await
            .expect("youtube_video live");
        eprintln!("video: {}", serde_json::to_string_pretty(&out).unwrap());
        assert!(out["title"].as_str().unwrap_or("").contains("Rust in 100 Seconds"));
        assert_eq!(out["channel"], "Fireship");
        assert!(out["view_count"].as_u64().unwrap_or(0) > 1_000_000);
        assert!(!out["caption_tracks"].as_array().map(|a| a.is_empty()).unwrap_or(true));
    }

    #[tokio::test]
    #[ignore = "live YouTube route check"]
    async fn live_transcript_text() {
        let out = YoutubeTranscript
            .execute(json!({"video": "5C_HPTJg5ek", "language": "en"}))
            .await
            .expect("youtube_transcript live");
        let text = out["text"].as_str().unwrap_or("");
        eprintln!("transcript chars: {}", text.len());
        assert!(text.len() > 500, "transcript too short: {}", text.len());
        assert!(text.contains("Rust"), "transcript should mention Rust");
    }

    #[tokio::test]
    #[ignore = "live YouTube route check"]
    async fn live_search_results() {
        let out = YoutubeSearch
            .execute(json!({"query": "rust programming", "max_results": 8}))
            .await
            .expect("youtube_search live");
        let rows = out["results"].as_array().unwrap();
        eprintln!("search rows: {}", rows.len());
        assert!(rows.len() >= 5);
        assert!(rows.iter().all(|r| r["video_id"].as_str().map(|s| s.len()) == Some(11)));
    }

    #[tokio::test]
    #[ignore = "live YouTube route check"]
    async fn live_channel_uploads() {
        let out = YoutubeChannel
            .execute(json!({"channel": "@Fireship", "max_results": 8}))
            .await
            .expect("youtube_channel live");
        eprintln!("channel: {}", serde_json::to_string_pretty(&out).unwrap());
        assert_eq!(out["channel_id"], "UCsBjURrPoezykLs9EqgamOA");
        assert!(out["videos"].as_array().unwrap().len() >= 5);
    }

    #[tokio::test]
    #[ignore = "live YouTube route check"]
    async fn live_playlist_items() {
        // Fixture: Fireship's uploads playlist (UU…). The previous
        // fixture (PLrAXtmErZgOe…) was pruned by its owner to 2 public
        // videos — verified on both ANDROID and WEB clients
        // 2026-11-10 — so it can no longer satisfy a >= 3 assertion.
        let out = YoutubePlaylist
            .execute(json!({"playlist": "UUsBjURrPoezykLs9EqgamOA", "max_results": 10}))
            .await
            .expect("youtube_playlist live");
        eprintln!("playlist: {}", serde_json::to_string_pretty(&out).unwrap());
        assert!(out["videos"].as_array().unwrap().len() >= 3);
    }

    #[tokio::test]
    #[ignore = "live YouTube route check"]
    async fn live_comments_top() {
        let out = YoutubeComments
            .execute(json!({"video": "5C_HPTJg5ek", "max_results": 10}))
            .await
            .expect("youtube_comments live");
        let rows = out["comments"].as_array().unwrap();
        eprintln!("comments: {}", rows.len());
        assert!(rows.len() >= 3);
        assert!(rows.iter().all(|c| !c["text"].as_str().unwrap_or("").is_empty()));
    }
}
