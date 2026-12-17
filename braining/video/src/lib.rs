//! Video analysis pipeline for Dias.
//!
//! This crate owns the media mechanics of video analysis: probing a
//! file with `ffprobe`, extracting audio chunks and embedded subtitle
//! tracks with `ffmpeg`, sampling frames at scene changes (plus a
//! density floor), de-duplicating near-identical frames, and merging
//! speech cues and frame captions into one timestamped timeline that
//! is cached on disk as an artifact. Vision calls and tool wiring live
//! in the core; everything here is testable without a model.
//!
//! `ffmpeg`/`ffprobe` are external binaries discovered the same way
//! the speech pipeline discovers its ffmpeg: an authoritative env
//! override (`DIAS_FFMPEG_BIN` / `DIAS_FFPROBE_BIN`), then PATH, then
//! `$DIAS_HOME/bin`. When they are missing the functions return
//! [`VideoError::MissingTool`] so callers can report the gap honestly
//! instead of fabricating results.

use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::process::Command;

/// Upper bound on any single ffmpeg/ffprobe invocation.
const TOOL_TIMEOUT: Duration = Duration::from_secs(600);

// ---------------------------------------------------------------------------
// Tiers
// ---------------------------------------------------------------------------

/// Analysis depth tier. Deeper tiers sample frames more densely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    Quick,
    Standard,
    Deep,
}

/// Sampling parameters for a tier.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TierSpec {
    /// Density floor: at least one frame every `min_gap_s` seconds.
    pub min_gap_s: f64,
    /// Hard cap on frames per sampled range.
    pub max_frames: usize,
    /// ffmpeg scene-change threshold (0.0–1.0).
    ///
    /// Tuned from measured scores on real slide/screen content
    /// (drill asset `drill-nocap.mp4`, solid-colour slides + text
    /// appearing mid-scene): a hard slide cut scores ≈0.126–0.133,
    /// and a text overlay appearing mid-scene scores ≈0.048. The
    /// threshold must sit below BOTH, or scene detection returns
    /// nothing for slide/screen material and mid-scene visual
    /// events are missed entirely (the previous 0.4/0.3 values were
    /// above every real cut). The cost of a low threshold stays
    /// bounded by the planner: scene points are de-duplicated only
    /// below 0.5s, floor points keep `min_gap_s / 2` separation,
    /// `max_frames` caps the total, and frame dedupe (aHash +
    /// mean brightness) drops near-identical frames.
    pub scene_threshold: f64,
    /// Frames per vision batch.
    pub batch: usize,
}

impl Tier {
    /// Parse a tier name; unknown names fall back to `Standard`.
    pub fn from_name(s: &str) -> Tier {
        match s.trim().to_ascii_lowercase().as_str() {
            "quick" => Tier::Quick,
            "deep" => Tier::Deep,
            _ => Tier::Standard,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Tier::Quick => "quick",
            Tier::Standard => "standard",
            Tier::Deep => "deep",
        }
    }

    pub fn spec(&self) -> TierSpec {
        let (min_gap_s, max_frames, scene_threshold) = match self {
            Tier::Quick => (30.0, 60, 0.1),
            Tier::Standard => (10.0, 200, 0.04),
            Tier::Deep => (5.0, 400, 0.04),
        };
        TierSpec {
            min_gap_s,
            max_frames,
            scene_threshold,
            batch: 6,
        }
    }
}

// ---------------------------------------------------------------------------
// Data types
// ---------------------------------------------------------------------------

/// Result of probing a media file with ffprobe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Probe {
    pub duration_s: f64,
    pub width: u32,
    pub height: u32,
    pub has_video: bool,
    pub has_audio: bool,
    pub subtitle_streams: u32,
}

/// One subtitle / transcript cue.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cue {
    pub start_s: f64,
    pub end_s: f64,
    pub text: String,
}

/// A frame extracted to disk at `ts_s`.
#[derive(Debug, Clone)]
pub struct SampledFrame {
    pub ts_s: f64,
    pub path: PathBuf,
}

/// Vision output for one frame (produced by the core, merged here).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameCaption {
    pub ts_s: f64,
    pub visual: String,
    pub ocr: Option<String>,
}

/// One merged timeline segment: speech and/or visual evidence over
/// the half-open range `[start_s, end_s)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Segment {
    pub start_s: f64,
    pub end_s: f64,
    pub speech: Option<String>,
    pub visual: Option<String>,
    pub ocr: Option<String>,
}

/// Pointer to an extracted frame file inside an artifact directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameRef {
    pub ts_s: f64,
    pub file: String,
}

/// The cached analysis artifact for one source video.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Timeline {
    pub source: String,
    pub source_id: String,
    pub duration_s: f64,
    pub tier: String,
    pub mode: String,
    pub speech_source: String,
    pub vision_model: Option<String>,
    pub created_unix: u64,
    pub segments: Vec<Segment>,
    pub frames: Vec<FrameRef>,
}

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum VideoError {
    /// A required external binary (ffmpeg/ffprobe) was not found.
    MissingTool(String),
    /// ffmpeg/ffprobe ran but failed; carries trimmed stderr.
    Ffmpeg(String),
    Io(String),
    Probe(String),
    Other(String),
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VideoError::MissingTool(t) => {
                write!(f, "required tool not found: {t} (install ffmpeg or set DIAS_FFMPEG_BIN / DIAS_FFPROBE_BIN)")
            }
            VideoError::Ffmpeg(m) => write!(f, "ffmpeg/ffprobe failed: {m}"),
            VideoError::Io(m) => write!(f, "io error: {m}"),
            VideoError::Probe(m) => write!(f, "probe failed: {m}"),
            VideoError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for VideoError {}

impl From<std::io::Error> for VideoError {
    fn from(e: std::io::Error) -> Self {
        VideoError::Io(e.to_string())
    }
}

// ---------------------------------------------------------------------------
// Binary discovery
// ---------------------------------------------------------------------------

/// An explicit env override: present and naming a real file → that
/// file; present but not a file → `Some(None)` (authoritative — a
/// typo must surface as "not found", not fall through to another
/// binary); absent/empty → `None` and the caller keeps searching.
fn env_override_path(key: &str) -> Option<Option<PathBuf>> {
    let raw = std::env::var(key).ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let p = PathBuf::from(raw);
    Some(if p.is_file() { Some(p) } else { None })
}

fn find_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) {
            let exe = dir.join(format!("{name}.exe"));
            if exe.is_file() {
                return Some(exe);
            }
        }
    }
    None
}

fn dias_home_dir() -> PathBuf {
    if let Some(h) = std::env::var_os("DIAS_HOME") {
        if !h.is_empty() {
            return PathBuf::from(h);
        }
    }
    std::env::var_os("HOME")
        .map(|h| PathBuf::from(h).join(".dias"))
        .unwrap_or_else(|| PathBuf::from(".dias"))
}

fn bin_name(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

fn in_dias_bin(name: &str) -> Option<PathBuf> {
    let p = dias_home_dir().join("bin").join(bin_name(name));
    if p.is_file() {
        Some(p)
    } else {
        None
    }
}

/// The ffmpeg binary: `DIAS_FFMPEG_BIN` override (authoritative,
/// same rule as the speech pipeline), then PATH, then
/// `$DIAS_HOME/bin`.
pub fn discover_ffmpeg() -> Option<PathBuf> {
    if let Some(found) = env_override_path("DIAS_FFMPEG_BIN") {
        return found;
    }
    let found = find_on_path("ffmpeg").or_else(|| in_dias_bin("ffmpeg"));
    #[cfg(windows)]
    let found = found.or_else(|| {
        // Standalone Windows builds are often extracted without updating PATH.
        [r"C:\ffmpeg\bin\ffmpeg.exe", r"C:\ffmpeg\ffmpeg-master-latest-win64-gpl\bin\ffmpeg.exe"]
            .into_iter().map(PathBuf::from).find(|p| p.is_file())
    });
    found
}

/// The ffprobe binary: `DIAS_FFPROBE_BIN` override, then PATH, then
/// next to the discovered ffmpeg, then `$DIAS_HOME/bin`.
pub fn discover_ffprobe() -> Option<PathBuf> {
    if let Some(found) = env_override_path("DIAS_FFPROBE_BIN") {
        return found;
    }
    if let Some(p) = find_on_path("ffprobe") {
        return Some(p);
    }
    if let Some(ffmpeg) = discover_ffmpeg() {
        if let Some(dir) = ffmpeg.parent() {
            let sibling = dir.join(bin_name("ffprobe"));
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    in_dias_bin("ffprobe")
}

fn require_ffmpeg() -> Result<PathBuf, VideoError> {
    discover_ffmpeg().ok_or_else(|| VideoError::MissingTool("ffmpeg".to_string()))
}

fn require_ffprobe() -> Result<PathBuf, VideoError> {
    discover_ffprobe().ok_or_else(|| VideoError::MissingTool("ffprobe".to_string()))
}

// ---------------------------------------------------------------------------
// Source identity
// ---------------------------------------------------------------------------

/// Content hash of a local file (streaming read, constant memory).
pub fn source_id_for_file(path: &Path) -> Result<String, VideoError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

/// Hash of an arbitrary key string (e.g. `yt:<id>` or a URL).
pub fn source_id_for_key(key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    format!("{:x}", hasher.finalize())
}

// ---------------------------------------------------------------------------
// Subprocess helper
// ---------------------------------------------------------------------------

async fn run_tool(
    program: &Path,
    args: &[String],
) -> Result<std::process::Output, VideoError> {
    let fut = Command::new(program).args(args).output();
    match tokio::time::timeout(TOOL_TIMEOUT, fut).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) => Err(VideoError::Io(e.to_string())),
        Err(_) => Err(VideoError::Ffmpeg(format!(
            "{} timed out after {}s",
            program.display(),
            TOOL_TIMEOUT.as_secs()
        ))),
    }
}

fn stderr_tail(out: &std::process::Output) -> String {
    let s = String::from_utf8_lossy(&out.stderr);
    let trimmed = s.trim();
    // Keep the tail: ffmpeg puts the actual error at the end.
    let tail: Vec<&str> = trimmed.lines().rev().take(4).collect();
    tail.into_iter().rev().collect::<Vec<_>>().join("\n")
}

fn s(v: impl std::fmt::Display) -> String {
    v.to_string()
}

// ---------------------------------------------------------------------------
// Probe
// ---------------------------------------------------------------------------

/// Probe a media file with ffprobe.
pub async fn probe(path: &Path) -> Result<Probe, VideoError> {
    let ffprobe = require_ffprobe()?;
    let args = vec![
        s("-v"),
        s("error"),
        s("-show_streams"),
        s("-show_format"),
        s("-of"),
        s("json"),
        path.to_string_lossy().into_owned(),
    ];
    let out = run_tool(&ffprobe, &args).await?;
    if !out.status.success() {
        return Err(VideoError::Probe(stderr_tail(&out)));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_probe_json(&text)
}

fn parse_probe_json(text: &str) -> Result<Probe, VideoError> {
    let v: serde_json::Value =
        serde_json::from_str(text).map_err(|e| VideoError::Probe(e.to_string()))?;
    let mut probe = Probe {
        duration_s: 0.0,
        width: 0,
        height: 0,
        has_video: false,
        has_audio: false,
        subtitle_streams: 0,
    };
    if let Some(d) = v
        .get("format")
        .and_then(|f| f.get("duration"))
        .and_then(|d| d.as_str())
        .and_then(|d| d.parse::<f64>().ok())
    {
        probe.duration_s = d;
    }
    if let Some(streams) = v.get("streams").and_then(|s| s.as_array()) {
        for st in streams {
            match st.get("codec_type").and_then(|c| c.as_str()) {
                Some("video") => {
                    // Attached pictures (cover art) are video streams
                    // with disposition.attached_pic == 1; they are not
                    // a real video track.
                    let attached = st
                        .get("disposition")
                        .and_then(|d| d.get("attached_pic"))
                        .and_then(|a| a.as_u64())
                        .unwrap_or(0)
                        == 1;
                    if !attached {
                        probe.has_video = true;
                        if probe.width == 0 {
                            probe.width =
                                st.get("width").and_then(|w| w.as_u64()).unwrap_or(0) as u32;
                            probe.height =
                                st.get("height").and_then(|h| h.as_u64()).unwrap_or(0) as u32;
                        }
                    }
                }
                Some("audio") => probe.has_audio = true,
                Some("subtitle") => probe.subtitle_streams += 1,
                _ => {}
            }
            if probe.duration_s == 0.0 {
                if let Some(d) = st
                    .get("duration")
                    .and_then(|d| d.as_str())
                    .and_then(|d| d.parse::<f64>().ok())
                {
                    probe.duration_s = d;
                }
            }
        }
    }
    Ok(probe)
}

// ---------------------------------------------------------------------------
// Audio + subtitle extraction
// ---------------------------------------------------------------------------

/// Extract a mono 16 kHz WAV chunk of the audio track.
pub async fn extract_audio_chunk(
    path: &Path,
    start_s: f64,
    dur_s: f64,
    out: &Path,
) -> Result<(), VideoError> {
    let ffmpeg = require_ffmpeg()?;
    let args = vec![
        s("-hide_banner"),
        s("-loglevel"),
        s("error"),
        s("-ss"),
        s(format!("{start_s:.3}")),
        s("-t"),
        s(format!("{dur_s:.3}")),
        s("-i"),
        path.to_string_lossy().into_owned(),
        s("-vn"),
        s("-ar"),
        s("16000"),
        s("-ac"),
        s("1"),
        s("-y"),
        out.to_string_lossy().into_owned(),
    ];
    let output = run_tool(&ffmpeg, &args).await?;
    if !output.status.success() {
        return Err(VideoError::Ffmpeg(stderr_tail(&output)));
    }
    Ok(())
}

/// Extract the first embedded subtitle stream as cues, if the file
/// has one. `Ok(None)` means "no subtitle stream" — not an error.
pub async fn extract_embedded_subtitles(
    path: &Path,
) -> Result<Option<Vec<Cue>>, VideoError> {
    let info = probe(path).await?;
    if info.subtitle_streams == 0 {
        return Ok(None);
    }
    let ffmpeg = require_ffmpeg()?;
    // Extract to a temp .srt next to a unique name in the temp dir.
    let tmp = std::env::temp_dir().join(format!(
        "dias-video-subs-{}-{}.srt",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let args = vec![
        s("-hide_banner"),
        s("-loglevel"),
        s("error"),
        s("-i"),
        path.to_string_lossy().into_owned(),
        s("-map"),
        s("0:s:0"),
        s("-y"),
        tmp.to_string_lossy().into_owned(),
    ];
    let output = run_tool(&ffmpeg, &args).await?;
    if !output.status.success() {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(VideoError::Ffmpeg(stderr_tail(&output)));
    }
    let text = tokio::fs::read_to_string(&tmp).await?;
    let _ = tokio::fs::remove_file(&tmp).await;
    Ok(Some(parse_srt(&text)))
}

// ---------------------------------------------------------------------------
// Subtitle parsing (pure)
// ---------------------------------------------------------------------------

fn parse_timestamp(ts: &str) -> Option<f64> {
    // Accepts "HH:MM:SS,mmm", "HH:MM:SS.mmm", "MM:SS.mmm", "SS.mmm".
    let ts = ts.trim().replace(',', ".");
    let mut total = 0.0f64;
    for part in ts.split(':') {
        let v: f64 = part.parse().ok()?;
        total = total * 60.0 + v;
    }
    Some(total)
}

/// Parse SubRip (.srt) text into cues. Tolerant of CRLF, missing
/// indices and multi-line cue text.
pub fn parse_srt(text: &str) -> Vec<Cue> {
    let normalized = text.replace("\r\n", "\n");
    let mut cues = Vec::new();
    for block in normalized.split("\n\n") {
        let lines: Vec<&str> = block.lines().filter(|l| !l.trim().is_empty()).collect();
        let Some(tl_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let mut parts = lines[tl_idx].splitn(2, "-->");
        let (Some(start), Some(end)) = (parts.next(), parts.next()) else {
            continue;
        };
        // The end side may carry positioning settings after the time.
        let end_token = end.split_whitespace().next().unwrap_or("");
        let (Some(start_s), Some(end_s)) =
            (parse_timestamp(start), parse_timestamp(end_token))
        else {
            continue;
        };
        let body = lines[tl_idx + 1..].join(" ").trim().to_string();
        if !body.is_empty() {
            cues.push(Cue {
                start_s,
                end_s,
                text: body,
            });
        }
    }
    cues
}

/// Parse WebVTT text into cues. Skips the header, NOTE/STYLE/REGION
/// blocks and cue settings.
pub fn parse_vtt(text: &str) -> Vec<Cue> {
    let normalized = text.replace("\r\n", "\n");
    let mut cues = Vec::new();
    for block in normalized.split("\n\n") {
        let block = block.trim_start();
        if block.starts_with("WEBVTT")
            || block.starts_with("NOTE")
            || block.starts_with("STYLE")
            || block.starts_with("REGION")
        {
            continue;
        }
        let lines: Vec<&str> = block.lines().filter(|l| !l.trim().is_empty()).collect();
        let Some(tl_idx) = lines.iter().position(|l| l.contains("-->")) else {
            continue;
        };
        let mut parts = lines[tl_idx].splitn(2, "-->");
        let (Some(start), Some(end)) = (parts.next(), parts.next()) else {
            continue;
        };
        let end_token = end.split_whitespace().next().unwrap_or("");
        let (Some(start_s), Some(end_s)) = (
            parse_timestamp(start.trim()),
            parse_timestamp(end_token),
        ) else {
            continue;
        };
        let body = lines[tl_idx + 1..]
            .iter()
            .map(|l| strip_vtt_tags(l))
            .collect::<Vec<_>>()
            .join(" ")
            .trim()
            .to_string();
        if !body.is_empty() {
            cues.push(Cue {
                start_s,
                end_s,
                text: body,
            });
        }
    }
    cues
}

fn strip_vtt_tags(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_tag = false;
    for ch in line.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Scene detection + frame planning
// ---------------------------------------------------------------------------

/// Timestamps of scene changes inside `[start_s, end_s)`, via
/// ffmpeg's scene filter. The range start itself is not included.
pub async fn scene_timestamps(
    path: &Path,
    threshold: f64,
    start_s: f64,
    end_s: f64,
) -> Result<Vec<f64>, VideoError> {
    let ffmpeg = require_ffmpeg()?;
    let dur = (end_s - start_s).max(0.0);
    let args = vec![
        s("-hide_banner"),
        s("-loglevel"),
        s("info"),
        s("-ss"),
        s(format!("{start_s:.3}")),
        s("-t"),
        s(format!("{dur:.3}")),
        s("-i"),
        path.to_string_lossy().into_owned(),
        s("-vf"),
        format!("select='gt(scene,{threshold})',metadata=print"),
        s("-an"),
        s("-f"),
        s("null"),
        s("-"),
    ];
    let out = run_tool(&ffmpeg, &args).await?;
    if !out.status.success() {
        return Err(VideoError::Ffmpeg(stderr_tail(&out)));
    }
    let text = String::from_utf8_lossy(&out.stderr);
    let mut times = Vec::new();
    for line in text.lines() {
        if let Some(idx) = line.find("pts_time:") {
            let rest = &line[idx + "pts_time:".len()..];
            let token: String = rest
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect();
            if let Ok(t) = token.parse::<f64>() {
                let abs = start_s + t;
                if abs > start_s && abs < end_s {
                    times.push(abs);
                }
            }
        }
    }
    times.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    times.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    Ok(times)
}

/// Plan which timestamps to sample in `[start_s, end_s)`: the union
/// of scene-change points and a density floor of one frame every
/// `spec.min_gap_s`, capped at `spec.max_frames` — when capping,
/// frames are dropped evenly so coverage stays spread over the whole
/// range. Pure: no I/O.
///
/// Scene points are content changes already confirmed by ffmpeg, so
/// time distance alone is not evidence of duplication (real
/// duplication is handled later by the hash + mean dedupe in
/// [`sample_frames`]). Scene points inside the range are therefore
/// all kept, except that scene points closer than 0.5s to a
/// previously kept scene point are dropped. The minimum separation
/// `min_gap_s / 2` applies only to floor points: a floor point is
/// added only when it sits at least that far from every point
/// already kept (scene points and accepted floor points). The range
/// start is always kept as the opening marker of the range.
pub fn plan_frame_times(
    start_s: f64,
    end_s: f64,
    scenes: &[f64],
    spec: &TierSpec,
) -> Vec<f64> {
    if end_s <= start_s || spec.max_frames == 0 {
        return Vec::new();
    }
    // Scene points inside the range (excluding the range start,
    // which the floor already covers): keep all, de-duplicated only
    // against each other at < 0.5s.
    let mut scene_points: Vec<f64> = scenes
        .iter()
        .copied()
        .filter(|&sc| sc > start_s && sc < end_s)
        .collect();
    scene_points.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mut kept: Vec<f64> = Vec::new();
    for sc in scene_points {
        match kept.last() {
            Some(&last) if sc - last < 0.5 => {}
            _ => kept.push(sc),
        }
    }
    // Density floor: start_s is always kept; each later floor point
    // is added only when it is at least min_sep from every point
    // already kept.
    let min_sep = spec.min_gap_s / 2.0;
    let mut t = start_s;
    while t < end_s {
        if t == start_s {
            if !kept.iter().any(|&k| (k - t).abs() < 1e-9) {
                kept.push(t);
            }
        } else if kept.iter().all(|&k| (t - k).abs() >= min_sep) {
            kept.push(t);
        }
        t += spec.min_gap_s;
    }
    kept.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // Cap, keeping even coverage: repeatedly remove the element
    // whose removal leaves the most even spacing (the one with the
    // smallest neighbour gap), protecting first and last.
    while kept.len() > spec.max_frames {
        let mut worst_idx = 1usize;
        let mut worst_gap = f64::INFINITY;
        for i in 1..kept.len() - 1 {
            let gap = (kept[i] - kept[i - 1]).min(kept[i + 1] - kept[i]);
            if gap < worst_gap {
                worst_gap = gap;
                worst_idx = i;
            }
        }
        kept.remove(worst_idx);
    }
    kept
}

// ---------------------------------------------------------------------------
// Frame extraction + dedupe
// ---------------------------------------------------------------------------

/// Extract one frame at `ts_s` as a JPEG scaled to `width` px wide.
pub async fn extract_frame(
    path: &Path,
    ts_s: f64,
    width: u32,
    out: &Path,
) -> Result<(), VideoError> {
    let ffmpeg = require_ffmpeg()?;
    let args = vec![
        s("-hide_banner"),
        s("-loglevel"),
        s("error"),
        s("-ss"),
        s(format!("{ts_s:.3}")),
        s("-i"),
        path.to_string_lossy().into_owned(),
        s("-frames:v"),
        s("1"),
        s("-vf"),
        format!("scale={width}:-2"),
        s("-q:v"),
        s("4"),
        s("-y"),
        out.to_string_lossy().into_owned(),
    ];
    let output = run_tool(&ffmpeg, &args).await?;
    if !output.status.success() {
        return Err(VideoError::Ffmpeg(stderr_tail(&output)));
    }
    Ok(())
}

/// Average hash of a 16×16 grayscale frame, packed as 4×u64 (one bit
/// per pixel: 1 when the pixel is at or above the mean). Pure over
/// the raw gray bytes; extra bytes are ignored, missing bytes read
/// as 0.
pub fn ahash(gray16x16: &[u8]) -> [u64; 4] {
    let mut px = [0u8; 256];
    let n = gray16x16.len().min(256);
    px[..n].copy_from_slice(&gray16x16[..n]);
    let mean = gray_mean(&px);
    let mut hash = [0u64; 4];
    for (i, &v) in px.iter().enumerate() {
        if v as u32 >= mean {
            hash[i / 64] |= 1u64 << (i % 64);
        }
    }
    hash
}

/// Mean brightness of a 16×16 grayscale frame (0–255). Pure over
/// the raw gray bytes; extra bytes are ignored, missing bytes read
/// as 0 — the same padding rule as [`ahash`].
pub fn gray_mean(gray16x16: &[u8]) -> u32 {
    let n = gray16x16.len().min(256);
    let sum: u32 = gray16x16[..n].iter().map(|&v| v as u32).sum();
    sum / 256
}

/// Hamming distance between two aHashes (0–256).
pub fn hamming(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    a.iter().zip(b.iter()).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Near-duplicate predicate for frame dedupe: the aHashes must be
/// close (hamming ≤ 6 of 256) AND the mean brightness must be
/// close (|Δmean| ≤ 8). The mean term is essential: aHash alone
/// collapses every solid-colour frame to the all-ones hash
/// (every pixel ≥ the mean), so a blue scene, a green scene and a
/// red scene would all look identical. Solid colours differ
/// widely in mean (≈29 / ≈150 / ≈76 for blue / lime / red), while
/// two frames of the same static scene share almost the same
/// mean, so genuine near-duplicates are still dropped. Pure.
pub fn near_duplicate(h1: &[u64; 4], m1: u32, h2: &[u64; 4], m2: u32) -> bool {
    hamming(h1, h2) <= 6 && m1.abs_diff(m2) <= 8
}

/// Reduce a frame to its 16×16 gray raw bytes via ffmpeg.
async fn frame_gray16(
    ffmpeg: &Path,
    frame_path: &Path,
) -> Result<Vec<u8>, VideoError> {
    let args = vec![
        s("-hide_banner"),
        s("-loglevel"),
        s("error"),
        s("-i"),
        frame_path.to_string_lossy().into_owned(),
        s("-vf"),
        s("scale=16:16,format=gray"),
        s("-f"),
        s("rawvideo"),
        s("-"),
    ];
    let out = run_tool(ffmpeg, &args).await?;
    if !out.status.success() {
        return Err(VideoError::Ffmpeg(stderr_tail(&out)));
    }
    Ok(out.stdout)
}

/// Sample frames for `[start_s, end_s)`: plan timestamps from scene
/// changes + the tier floor, extract each as JPEG (768 px wide) into
/// `out_dir`, then drop near-duplicates (see [`near_duplicate`]:
/// aHash hamming ≤ 6 of 256 AND mean brightness within 8, against
/// the last kept frame). A frame that fails to extract or
/// hash is skipped, never fatal to the whole sampling.
pub async fn sample_frames(
    path: &Path,
    start_s: f64,
    end_s: f64,
    spec: &TierSpec,
    out_dir: &Path,
) -> Result<Vec<SampledFrame>, VideoError> {
    let ffmpeg = require_ffmpeg()?;
    tokio::fs::create_dir_all(out_dir).await?;
    let scenes = scene_timestamps(path, spec.scene_threshold, start_s, end_s)
        .await
        .unwrap_or_default();
    let times = plan_frame_times(start_s, end_s, &scenes, spec);
    let mut frames: Vec<SampledFrame> = Vec::new();
    let mut last_hash: Option<([u64; 4], u32)> = None;
    for ts in times {
        let file = out_dir.join(format!("frame_{:08.2}.jpg", ts));
        if extract_frame(path, ts, 768, &file).await.is_err() {
            continue;
        }
        match frame_gray16(&ffmpeg, &file).await {
            Ok(gray) if gray.len() >= 256 => {
                let h = ahash(&gray);
                let mean = gray_mean(&gray);
                if let Some((prev_h, prev_mean)) = last_hash {
                    if near_duplicate(&h, mean, &prev_h, prev_mean) {
                        let _ = tokio::fs::remove_file(&file).await;
                        continue;
                    }
                }
                last_hash = Some((h, mean));
            }
            _ => { /* hash unavailable: keep the frame */ }
        }
        frames.push(SampledFrame { ts_s: ts, path: file });
    }
    Ok(frames)
}

// ---------------------------------------------------------------------------
// Timeline merge (pure)
// ---------------------------------------------------------------------------

/// Merge subtitle cues and frame captions into segments over
/// `[start_s, end_s)`. Segment boundaries are the union of cue
/// boundaries and frame timestamps (plus the range ends). Each
/// segment's speech is the concatenation of overlapping cue texts
/// (`None` when no cue overlaps); its visual/ocr come from the frame
/// inside the segment — the earliest such frame, i.e. the one whose
/// caption opens the segment.
pub fn merge_segments(
    cues: &[Cue],
    captions: &[FrameCaption],
    start_s: f64,
    end_s: f64,
) -> Vec<Segment> {
    if end_s <= start_s {
        return Vec::new();
    }
    let mut bounds: Vec<f64> = vec![start_s, end_s];
    for c in cues {
        if c.start_s > start_s && c.start_s < end_s {
            bounds.push(c.start_s);
        }
        if c.end_s > start_s && c.end_s < end_s {
            bounds.push(c.end_s);
        }
    }
    for f in captions {
        if f.ts_s > start_s && f.ts_s < end_s {
            bounds.push(f.ts_s);
        }
    }
    bounds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    bounds.dedup_by(|a, b| (*a - *b).abs() < 1e-9);

    let mut segments = Vec::new();
    for w in bounds.windows(2) {
        let (seg_start, seg_end) = (w[0], w[1]);
        let mid = (seg_start + seg_end) / 2.0;
        let mut speech_parts: Vec<&str> = Vec::new();
        for c in cues {
            if c.start_s <= mid && mid < c.end_s && !c.text.trim().is_empty() {
                speech_parts.push(c.text.trim());
            }
        }
        let speech = if speech_parts.is_empty() {
            None
        } else {
            Some(speech_parts.join(" "))
        };
        // Frame inside this segment; if several, the earliest.
        let cap = captions
            .iter()
            .filter(|f| f.ts_s >= seg_start && f.ts_s < seg_end)
            .min_by(|a, b| {
                a.ts_s
                    .partial_cmp(&b.ts_s)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        segments.push(Segment {
            start_s: seg_start,
            end_s: seg_end,
            speech,
            visual: cap.map(|c| c.visual.clone()),
            ocr: cap.and_then(|c| c.ocr.clone()),
        });
    }
    segments
}

// ---------------------------------------------------------------------------
// Estimates + formatting
// ---------------------------------------------------------------------------

/// Rough pre-run estimate: (expected frame count from the density
/// floor, number of vision batches at `spec.batch` frames each).
pub fn estimate(duration_s: f64, tier: Tier) -> (usize, usize) {
    let spec = tier.spec();
    if duration_s <= 0.0 {
        return (0, 0);
    }
    let frames = ((duration_s / spec.min_gap_s).ceil() as usize).min(spec.max_frames);
    let batches = (frames + spec.batch - 1) / spec.batch;
    (frames, batches)
}

/// Format seconds as `MM:SS` (minutes may exceed 59).
pub fn mmss(s: f64) -> String {
    let total = s.max(0.0).floor() as u64;
    format!("{:02}:{:02}", total / 60, total % 60)
}

// ---------------------------------------------------------------------------
// Artifact store
// ---------------------------------------------------------------------------

/// On-disk cache of timelines: `<root>/<source_id>/timeline.json`,
/// frames under `<root>/<source_id>/frames/`.
pub struct ArtifactStore {
    pub root: PathBuf,
}

impl ArtifactStore {
    pub fn new(root: PathBuf) -> Self {
        ArtifactStore { root }
    }

    pub fn dir_for(&self, source_id: &str) -> PathBuf {
        self.root.join(source_id)
    }

    pub fn frames_dir(&self, source_id: &str) -> PathBuf {
        self.dir_for(source_id).join("frames")
    }

    /// Load a cached timeline; `None` when absent or unreadable.
    pub fn load(&self, source_id: &str) -> Option<Timeline> {
        let text = std::fs::read_to_string(self.dir_for(source_id).join("timeline.json")).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save(&self, tl: &Timeline) -> Result<(), VideoError> {
        let dir = self.dir_for(&tl.source_id);
        std::fs::create_dir_all(&dir)?;
        let text = serde_json::to_string_pretty(tl)
            .map_err(|e| VideoError::Other(e.to_string()))?;
        std::fs::write(dir.join("timeline.json"), text)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRT_SAMPLE: &str = "1\n00:00:01,000 --> 00:00:03,500\nXin chào các bạn\n\n2\n00:00:04,000 --> 00:00:06,250\nĐây là dòng thứ hai\nkéo dài hai dòng\n\n3\n00:00:07,000 --> 00:00:08,000 X1:100 X2:200\nCó settings phía sau\n";

    const VTT_SAMPLE: &str = "WEBVTT - Mẫu thử\n\nNOTE đây là ghi chú\nkhông phải cue\n\n00:01.500 --> 00:04.000 align:start position:0%\n<c>Chào</c> buổi sáng\n\n00:05.000 --> 00:07.250\nDòng hai của VTT\n";

    #[test]
    fn parse_srt_real_sample() {
        let cues = parse_srt(SRT_SAMPLE);
        assert_eq!(cues.len(), 3);
        assert_eq!(cues[0].start_s, 1.0);
        assert_eq!(cues[0].end_s, 3.5);
        assert_eq!(cues[0].text, "Xin chào các bạn");
        assert_eq!(cues[1].text, "Đây là dòng thứ hai kéo dài hai dòng");
        assert_eq!(cues[2].start_s, 7.0);
        assert_eq!(cues[2].end_s, 8.0);
    }

    #[test]
    fn parse_vtt_real_sample() {
        let cues = parse_vtt(VTT_SAMPLE);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].start_s, 1.5);
        assert_eq!(cues[0].end_s, 4.0);
        assert_eq!(cues[0].text, "Chào buổi sáng");
        assert_eq!(cues[1].text, "Dòng hai của VTT");
    }

    #[test]
    fn plan_merges_scenes_and_floor() {
        let spec = Tier::Standard.spec(); // gap 10
        let times = plan_frame_times(0.0, 100.0, &[25.0, 47.0], &spec);
        // Floor: 0,10,...,90. Scenes 25 and 47 both survive (≥5s
        // from neighbours).
        assert!(times.contains(&0.0));
        assert!(times.contains(&25.0));
        assert!(times.contains(&47.0));
        assert!(times.contains(&90.0));
        for w in times.windows(2) {
            assert!(w[1] - w[0] >= 5.0 - 1e-9, "min separation violated: {times:?}");
            assert!(w[1] > w[0]);
        }
    }

    #[test]
    fn plan_respects_cap_and_spread() {
        let spec = TierSpec {
            min_gap_s: 1.0,
            max_frames: 10,
            scene_threshold: 0.4,
            batch: 6,
        };
        let times = plan_frame_times(0.0, 1000.0, &[], &spec);
        assert_eq!(times.len(), 10);
        assert_eq!(times.first(), Some(&0.0));
        // Even thinning keeps coverage spread to near the end.
        assert!(*times.last().unwrap() > 800.0);
    }

    #[test]
    fn plan_keeps_scene_point_drops_nearby_floor() {
        let spec = Tier::Standard.spec(); // gap 10, min sep 5
        let times = plan_frame_times(0.0, 60.0, &[12.0], &spec);
        // Scene points are ffmpeg-confirmed content changes: the
        // scene at 12s is kept even though it is only 2s from the
        // floor candidate at 10s; that floor point is the one
        // dropped for violating min_sep against the scene point.
        assert!(times.contains(&12.0), "scene point must be kept: {times:?}");
        assert!(!times.contains(&10.0), "floor 2s from scene point must drop: {times:?}");
        assert!(times.contains(&0.0));
        assert!(times.contains(&20.0));
    }

    #[test]
    fn plan_drill_scene_points_survive_near_floor() {
        // Regression for the real drill asset: scene changes at
        // 10s, text appearing mid-scene at 12s, and scene points at
        // 19.1s / 20s. Under the old uniform min-separation the
        // 12s point (2s from floor 10s) and the 19.1s point (0.9s
        // from floor 20s) were both dropped, leaving only
        // [0, 10, 20].
        let spec = Tier::Standard.spec(); // gap 10, min sep 5
        let times = plan_frame_times(0.0, 30.0, &[10.0, 12.0, 19.1, 20.0], &spec);
        assert!(times.contains(&10.0), "plan must contain 10.0: {times:?}");
        assert!(times.contains(&12.0), "plan must contain 12.0: {times:?}");
        assert!(times.contains(&20.0), "plan must contain 20.0: {times:?}");
        assert_eq!(times, vec![0.0, 10.0, 12.0, 19.1, 20.0]);
        // No floor point beyond the always-kept start may violate
        // min_sep (5s) against a scene point: the only floor
        // candidates are 0, 10 and 20, and 10/20 coincide with
        // scene points rather than adding separate frames.
        let scenes = [10.0, 12.0, 19.1, 20.0];
        for &t in &times {
            if t == 0.0 || scenes.contains(&t) {
                continue;
            }
            for &sc in &scenes {
                assert!(
                    (t - sc).abs() >= 5.0 - 1e-9,
                    "floor point {t} violates min_sep against scene {sc}: {times:?}"
                );
            }
        }
    }

    #[test]
    fn merge_cues_and_captions() {
        let cues = vec![
            Cue { start_s: 0.0, end_s: 5.0, text: "lời một".into() },
            Cue { start_s: 5.0, end_s: 10.0, text: "lời hai".into() },
        ];
        let caps = vec![FrameCaption {
            ts_s: 5.0,
            visual: "slide đỏ".into(),
            ocr: Some("TIÊU ĐỀ".into()),
        }];
        let segs = merge_segments(&cues, &caps, 0.0, 10.0);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].speech.as_deref(), Some("lời một"));
        assert_eq!(segs[0].visual, None);
        assert_eq!(segs[1].speech.as_deref(), Some("lời hai"));
        assert_eq!(segs[1].visual.as_deref(), Some("slide đỏ"));
        assert_eq!(segs[1].ocr.as_deref(), Some("TIÊU ĐỀ"));
    }

    #[test]
    fn merge_empty_speech_is_none() {
        let caps = vec![FrameCaption {
            ts_s: 2.0,
            visual: "phòng trống".into(),
            ocr: None,
        }];
        let segs = merge_segments(&[], &caps, 0.0, 6.0);
        assert_eq!(segs.len(), 2);
        assert!(segs.iter().all(|sg| sg.speech.is_none()));
        // Frame at exactly 2.0 opens the second segment [2, 6).
        assert_eq!(segs[0].visual, None);
        assert_eq!(segs[1].visual.as_deref(), Some("phòng trống"));
    }

    #[test]
    fn estimate_matches_tier_floors() {
        assert_eq!(estimate(600.0, Tier::Standard), (60, 10));
        assert_eq!(estimate(600.0, Tier::Quick), (20, 4));
        assert_eq!(estimate(3600.0, Tier::Deep), (400, 67)); // capped
        assert_eq!(estimate(0.0, Tier::Standard), (0, 0));
    }

    #[test]
    fn mmss_formats() {
        assert_eq!(mmss(0.0), "00:00");
        assert_eq!(mmss(205.9), "03:25");
        assert_eq!(mmss(3661.0), "61:01");
    }

    #[test]
    fn ahash_and_hamming_on_pure_bytes() {
        let black = [0u8; 256];
        let white = [255u8; 256];
        // Uniform frames hash to all-ones for both (every pixel >=
        // mean), so identical structure => distance 0.
        assert_eq!(hamming(&ahash(&black), &ahash(&white)), 0);
        // Left half bright, right half dark.
        let mut half = [0u8; 256];
        for row in 0..16 {
            for col in 0..8 {
                half[row * 16 + col] = 255;
            }
        }
        let h_half = ahash(&half);
        assert_eq!(hamming(&h_half, &h_half), 0);
        assert_eq!(hamming(&h_half, &ahash(&black)), 128);
        // Inverted pattern is maximally distant from the half one.
        let mut inv = [255u8; 256];
        for row in 0..16 {
            for col in 0..8 {
                inv[row * 16 + col] = 0;
            }
        }
        assert_eq!(hamming(&h_half, &ahash(&inv)), 256);
    }

    #[test]
    fn near_duplicate_rejects_solid_colours_with_different_brightness() {
        // Solid frames at different gray levels: aHash is all-ones
        // for both (every pixel >= mean), so hash-only dedupe would
        // call them duplicates. The mean term must save them.
        let dark = [30u8; 256];
        let bright = [150u8; 256];
        assert_eq!(hamming(&ahash(&dark), &ahash(&bright)), 0);
        assert_eq!(gray_mean(&dark), 30);
        assert_eq!(gray_mean(&bright), 150);
        assert!(
            !near_duplicate(&ahash(&dark), gray_mean(&dark), &ahash(&bright), gray_mean(&bright)),
            "solid frames with means 30 vs 150 must not be near-duplicates"
        );
    }

    #[test]
    fn near_duplicate_accepts_almost_identical_frames() {
        // Alternating dark/bright pattern; the second buffer nudges
        // two dark pixels by +5 (still below the mean, so the hash
        // is unchanged) — a genuine near-duplicate of a static scene.
        let mut a = [0u8; 256];
        for (i, v) in a.iter_mut().enumerate() {
            *v = if i % 2 == 0 { 50 } else { 200 };
        }
        let mut b = a;
        b[0] = 55;
        b[2] = 55;
        assert!(hamming(&ahash(&a), &ahash(&b)) <= 6);
        assert!(gray_mean(&a).abs_diff(gray_mean(&b)) <= 8);
        assert!(
            near_duplicate(&ahash(&a), gray_mean(&a), &ahash(&b), gray_mean(&b)),
            "frames differing by a few pixels and <=8 mean must be near-duplicates"
        );
    }

    #[test]
    fn tier_names_and_specs() {
        assert_eq!(Tier::from_name("quick"), Tier::Quick);
        assert_eq!(Tier::from_name("DEEP"), Tier::Deep);
        assert_eq!(Tier::from_name("nonsense"), Tier::Standard);
        assert_eq!(Tier::Standard.name(), "standard");
        let spec = Tier::Deep.spec();
        assert_eq!(spec.max_frames, 400);
        assert_eq!(spec.batch, 6);
        // Scene thresholds tuned to measured slide/screen scores
        // (see TierSpec::scene_threshold): cuts ≈0.13, mid-scene
        // text ≈0.048 — every tier must sit below both.
        assert_eq!(Tier::Quick.spec().scene_threshold, 0.1);
        assert_eq!(Tier::Standard.spec().scene_threshold, 0.04);
        assert_eq!(Tier::Deep.spec().scene_threshold, 0.04);
    }

    #[test]
    fn source_id_key_is_sha256_hex() {
        let id = source_id_for_key("yt:abc123");
        assert_eq!(id.len(), 64);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(id, source_id_for_key("yt:abc123"));
        assert_ne!(id, source_id_for_key("yt:other"));
    }

    #[test]
    fn artifact_store_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = ArtifactStore::new(dir.path().to_path_buf());
        let tl = Timeline {
            source: "clip.mp4".into(),
            source_id: source_id_for_key("clip"),
            duration_s: 12.0,
            tier: "standard".into(),
            mode: "full".into(),
            speech_source: "embedded".into(),
            vision_model: None,
            created_unix: 1_700_000_000,
            segments: vec![Segment {
                start_s: 0.0,
                end_s: 12.0,
                speech: Some("hi".into()),
                visual: None,
                ocr: None,
            }],
            frames: vec![FrameRef { ts_s: 0.0, file: "frame_00000.00.jpg".into() }],
        };
        assert!(store.load(&tl.source_id).is_none());
        store.save(&tl).unwrap();
        let back = store.load(&tl.source_id).expect("timeline saved");
        assert_eq!(back.duration_s, 12.0);
        assert_eq!(back.segments.len(), 1);
        assert_eq!(
            store.frames_dir(&tl.source_id),
            store.dir_for(&tl.source_id).join("frames")
        );
    }
}
