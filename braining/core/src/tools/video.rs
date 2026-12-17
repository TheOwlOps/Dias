//! `video_analyze` / `video_ask` — the thin core wiring over the
//! `dias-video` pipeline crate (video-analysis design, 2026-11-28).
//!
//! The crate owns probe / frame sampling / timeline merge / the
//! artifact cache; this module owns everything that needs the core:
//! YouTube ingest (captions + best-effort media via D1), streaming
//! downloads, whisper transcription, and the vision batches that run
//! on the bot's OWN configured model through the research LLM wiring
//! (D2 — the model id is declared in every result).
//!
//! Honesty rules, inherited from the design: missing ffmpeg/ffprobe
//! is reported as `missing_dependency`, never faked; a YouTube video
//! whose formats are all cipher-only degrades to transcript-only
//! when it has captions and to a plain error when it has neither;
//! frames a vision call fails on stay `visual: null` in the
//! timeline — nothing is invented.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use futures_util::StreamExt;
use serde_json::{json, Value};

use dias_video::{ArtifactStore, Cue, FrameCaption, FrameRef, Segment, Tier, Timeline};

use super::research::{complete_with_messages, llm_model_id};
use super::speech::whisper;
use super::youtube;
use super::{opt_bool, opt_str, req_str, schema_of, ssrf_check_url, Tool, ToolError};
use crate::harness::types::{Message, MessageImage};
use crate::server::state::dias_home_dir;

/// Streaming-download cap (design §2.3): 500 MB.
const MAX_MEDIA_BYTES: u64 = 500 * 1024 * 1024;
/// Duration cap (design §2.3): 2 hours without an explicit window.
const MAX_DURATION_S: f64 = 7200.0;
/// Whisper chunk window, mirroring the meeting-audio pipeline.
const WHISPER_CHUNK_S: f64 = 600.0;
/// InnerTube timeout for the ingest helpers.
const YT_TIMEOUT: u64 = 30;
/// Segments shown inline in an analyze result (the full timeline
/// lives in the artifact).
const PREVIEW_SEGMENTS: usize = 20;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn artifact_root() -> PathBuf {
    dias_home_dir().join("video_analysis")
}

fn store() -> ArtifactStore {
    ArtifactStore::new(artifact_root())
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Names of the pipeline binaries that are NOT discoverable. The
/// analyze tool reports these instead of pretending to run
/// (design acceptance #5).
fn missing_deps() -> Vec<&'static str> {
    let mut missing = Vec::new();
    if dias_video::discover_ffmpeg().is_none() {
        missing.push("ffmpeg");
    }
    if dias_video::discover_ffprobe().is_none() {
        missing.push("ffprobe");
    }
    missing
}

fn timeline_path(store: &ArtifactStore, source_id: &str) -> PathBuf {
    store.dir_for(source_id).join("timeline.json")
}

fn segments_preview(segments: &[Segment]) -> Value {
    json!(segments
        .iter()
        .take(PREVIEW_SEGMENTS)
        .map(|s| json!({
            "start": dias_video::mmss(s.start_s),
            "end": dias_video::mmss(s.end_s),
            "speech": s.speech,
            "visual": s.visual,
            "ocr": s.ocr,
        }))
        .collect::<Vec<_>>())
}

/// The standard analyze result envelope, built from a (fresh or
/// cached) timeline so both paths report identical facts.
fn result_from_timeline(
    tl: &Timeline,
    store: &ArtifactStore,
    cached: bool,
    actual_batches: Option<usize>,
) -> Value {
    let tier = Tier::from_name(&tl.tier);
    let (est_frames, est_batches) = dias_video::estimate(tl.duration_s, tier);
    let batch = tier.spec().batch.max(1);
    let batches = actual_batches.unwrap_or_else(|| tl.frames.len().div_ceil(batch));
    json!({
        "status": "ok",
        "cached": cached,
        "source_id": tl.source_id,
        "source": tl.source,
        "mode": tl.mode,
        "speech_source": tl.speech_source,
        "vision_model": tl.vision_model,
        "duration_s": tl.duration_s,
        "tier": tl.tier,
        "estimate": {"frames": est_frames, "vision_batches": est_batches},
        "actual": {
            "frames": tl.frames.len(),
            "vision_batches": batches,
            "cues": tl.segments.iter().filter(|s| s.speech.is_some()).count(),
        },
        "timeline_path": timeline_path(store, &tl.source_id).to_string_lossy(),
        "segment_count": tl.segments.len(),
        "segments_preview": segments_preview(&tl.segments),
    })
}

/// Stream a URL to disk under a hard byte cap; a partial file is
/// deleted on any failure so a later run never mistakes it for the
/// real media.
async fn download_to_file(url: &str, dest: &Path, cap: u64) -> Result<u64, ToolError> {
    use tokio::io::AsyncWriteExt;
    static VIDEO_HTTP: std::sync::LazyLock<reqwest::Client> = std::sync::LazyLock::new(|| {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(900))
            .user_agent("Dias/1.0 (video_analyze)")
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .expect("video reqwest client")
    });
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let resp = VIDEO_HTTP
        .get(url)
        .send()
        .await
        .map_err(|e| ToolError::Other(format!("download failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ToolError::Http(format!(
            "download returned status {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len > cap {
            return Err(ToolError::InvalidArgs(format!(
                "media is {len} bytes, over the {cap}-byte cap — refusing to download"
            )));
        }
    }
    let mut file = tokio::fs::File::create(dest).await?;
    let mut stream = resp.bytes_stream();
    let mut written: u64 = 0;
    let mut failure: Option<String> = None;
    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(bytes) => {
                written += bytes.len() as u64;
                if written > cap {
                    failure = Some(format!("download exceeds the {cap}-byte cap"));
                    break;
                }
                if let Err(e) = file.write_all(&bytes).await {
                    failure = Some(format!("writing the download failed: {e}"));
                    break;
                }
            }
            Err(e) => {
                failure = Some(format!("download failed mid-stream: {e}"));
                break;
            }
        }
    }
    drop(file);
    if let Some(msg) = failure {
        let _ = std::fs::remove_file(dest);
        return Err(ToolError::Other(msg));
    }
    Ok(written)
}

/// Mux a separate video-only and audio-only stream into one file
/// (`ffmpeg -c copy`, no re-encode) — the adaptive YouTube case.
async fn mux_av(video: &Path, audio: &Path, out: &Path) -> Result<(), ToolError> {
    let ffmpeg = dias_video::discover_ffmpeg()
        .ok_or_else(|| ToolError::Other("ffmpeg is not discoverable".to_string()))?;
    let mut cmd = tokio::process::Command::new(&ffmpeg);
    super::hide_console_window(&mut cmd);
    let output = cmd
        .arg("-y")
        .arg("-i")
        .arg(video)
        .arg("-i")
        .arg(audio)
        .args(["-c", "copy"])
        .arg(out)
        .output()
        .await
        .map_err(|e| ToolError::Other(format!("ffmpeg mux failed to start: {e}")))?;
    if !output.status.success() {
        let _ = std::fs::remove_file(out);
        let tail: String = String::from_utf8_lossy(&output.stderr)
            .chars()
            .take(300)
            .collect();
        return Err(ToolError::Other(format!("ffmpeg mux failed: {tail}")));
    }
    Ok(())
}

/// URL → source_id index kept beside the artifact root, so a direct
/// media URL analyzed before is not downloaded again.
fn load_url_index(root: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(root.join("index.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_url_index(root: &Path, idx: &HashMap<String, String>) {
    let _ = std::fs::create_dir_all(root);
    if let Ok(s) = serde_json::to_string_pretty(idx) {
        let _ = std::fs::write(root.join("index.json"), s);
    }
}

/// Container extension for a downloaded URL: from the URL itself,
/// defaulting to mp4 (ffprobe reads the real format either way).
fn ext_from_url(url: &str) -> String {
    let clean = url.split(['?', '#']).next().unwrap_or(url);
    let ext = clean
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_lowercase();
    match ext.as_str() {
        "mp4" | "webm" | "mov" | "mkv" | "m4v" => ext,
        _ => "mp4".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Transcript + vision stages
// ---------------------------------------------------------------------------

/// Transcribe `[start, end)` of a media file with the local
/// whisper.cpp install, in 600 s chunks whose audio is extracted,
/// transcribed and deleted (process-don't-store, like meeting
/// audio). Language is NEVER pinned — whisper auto-detects. The
/// outcome carries one text per chunk, so each chunk becomes one
/// cue spanning its window. No install → empty vec + a note.
async fn whisper_cues(
    media: &Path,
    start: f64,
    end: f64,
    scratch: &Path,
    notes: &mut Vec<String>,
) -> Vec<Cue> {
    let Some(install) = whisper::discover() else {
        notes.push(
            "no local whisper.cpp install was found, so speech could not be transcribed \
             (the timeline carries visuals only)"
                .to_string(),
        );
        return Vec::new();
    };
    let mut cues = Vec::new();
    let mut t = start;
    while t < end {
        let dur = WHISPER_CHUNK_S.min(end - t);
        let wav = scratch.join(format!("audio_{}.wav", t as u64));
        match dias_video::extract_audio_chunk(media, t, dur, &wav).await {
            Ok(()) => match whisper::transcribe(&install, &wav, None).await {
                Ok(out) => {
                    let text = out.text.trim().to_string();
                    if !text.is_empty() {
                        cues.push(Cue {
                            start_s: t,
                            end_s: t + dur,
                            text,
                        });
                    }
                }
                Err(e) => notes.push(format!(
                    "whisper failed for the chunk at {}: {e}",
                    dias_video::mmss(t)
                )),
            },
            Err(e) => notes.push(format!(
                "audio extraction failed for the chunk at {}: {e}",
                dias_video::mmss(t)
            )),
        }
        let _ = std::fs::remove_file(&wav);
        t += dur;
    }
    cues
}

/// Parse one vision batch reply into frame captions. Tolerates code
/// fences and surrounding prose; timestamps are SNAPPED to the
/// nearest labelled frame time so the model cannot invent new
/// timestamps, and frames with neither visual nor OCR text are
/// dropped (they stay `visual: null` after the merge).
fn parse_frame_captions(raw: &str, labels: &[f64]) -> Vec<FrameCaption> {
    let (Some(a), Some(b)) = (raw.find('['), raw.rfind(']')) else {
        return Vec::new();
    };
    if b <= a {
        return Vec::new();
    }
    let Ok(arr) = serde_json::from_str::<Vec<Value>>(&raw[a..=b]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(ts) = item.get("ts").and_then(Value::as_f64) else {
            continue;
        };
        let visual = item
            .get("visual")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let ocr = item
            .get("ocr")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if visual.is_empty() && ocr.is_empty() {
            continue;
        }
        let ts_s = labels
            .iter()
            .copied()
            .min_by(|x, y| {
                (x - ts)
                    .abs()
                    .partial_cmp(&(y - ts).abs())
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap_or(ts);
        out.push(FrameCaption {
            ts_s,
            visual,
            ocr: if ocr.is_empty() { None } else { Some(ocr) },
        });
    }
    out
}

struct VisionRun {
    captions: Vec<FrameCaption>,
    batches: usize,
    /// The very first batch came back with no completion at all —
    /// the model/provider almost certainly cannot see images.
    unavailable: bool,
}

/// Caption sampled frames in batches through the bot's own model
/// (D2). A failed batch keeps the captions gathered so far; a failed
/// FIRST batch marks vision unavailable for the whole run.
async fn caption_frames(frames: &[dias_video::SampledFrame], batch_size: usize) -> VisionRun {
    let mut run = VisionRun {
        captions: Vec::new(),
        batches: 0,
        unavailable: false,
    };
    for chunk in frames.chunks(batch_size.max(1)) {
        let mut images = Vec::new();
        let mut labels: Vec<f64> = Vec::new();
        for f in chunk {
            if let Ok(bytes) = std::fs::read(&f.path) {
                images.push(MessageImage {
                    mime: "image/jpeg".to_string(),
                    data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
                });
                labels.push(f.ts_s);
            }
        }
        if images.is_empty() {
            continue;
        }
        let prompt = format!(
            "You are shown {} frames sampled from one video, in order. Their timestamps \
             (seconds) are: {}. The images follow in the same order. Reply with ONLY a JSON \
             array with one object per frame: \
             [{{\"ts\": <timestamp>, \"visual\": \"<what is visible: scene, objects, people, \
             actions>\", \"ocr\": \"<all readable text in the frame, or an empty string>\"}}]. \
             Describe only what is actually visible in each frame — never guess.",
            labels.len(),
            labels
                .iter()
                .map(|t| format!("{t:.1}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let mut msg = Message::user(prompt);
        msg.images = images;
        run.batches += 1;
        match complete_with_messages(&[msg]).await {
            Some(raw) => run.captions.extend(parse_frame_captions(&raw, &labels)),
            None => {
                if run.captions.is_empty() {
                    run.unavailable = true;
                }
                break;
            }
        }
    }
    run
}

// ---------------------------------------------------------------------------
// File pipeline (local file / downloaded media / YouTube media)
// ---------------------------------------------------------------------------

struct PipelineOpts {
    source_label: String,
    source_id: String,
    media_path: PathBuf,
    tier: Tier,
    start_s: Option<f64>,
    end_s: Option<f64>,
    local_only: bool,
    /// Ready-made speech cues (YouTube captions) that take priority
    /// over embedded subtitles and whisper.
    captions_override: Option<Vec<Cue>>,
}

async fn run_file_pipeline(
    store: &ArtifactStore,
    opts: PipelineOpts,
) -> Result<Value, ToolError> {
    let mut notes: Vec<String> = Vec::new();
    let probe = dias_video::probe(&opts.media_path)
        .await
        .map_err(|e| ToolError::Other(format!("video probe failed: {e}")))?;
    let start = opts.start_s.unwrap_or(0.0).max(0.0);
    let end = opts.end_s.unwrap_or(probe.duration_s);
    if end <= start {
        return Err(ToolError::InvalidArgs(format!(
            "video_analyze: end_s ({end}) must be greater than start_s ({start})"
        )));
    }
    if probe.duration_s > MAX_DURATION_S && opts.start_s.is_none() && opts.end_s.is_none() {
        return Ok(json!({
            "status": "rejected",
            "reason": format!(
                "the video is {} long, over the 2-hour cap",
                dias_video::mmss(probe.duration_s)
            ),
            "hint": "pass start_s / end_s to analyze one section at a time",
        }));
    }
    let (est_frames, est_batches) = dias_video::estimate(end - start, opts.tier);

    let dir = store.dir_for(&opts.source_id);
    std::fs::create_dir_all(&dir)?;

    // Speech: provided captions > embedded subtitles > whisper.
    let (mut cues, mut speech_source) = match &opts.captions_override {
        Some(c) if !c.is_empty() => (c.clone(), "captions"),
        _ => match dias_video::extract_embedded_subtitles(&opts.media_path).await {
            Ok(Some(c)) if !c.is_empty() => (c, "embedded"),
            Ok(_) => (Vec::new(), "none"),
            Err(e) => {
                notes.push(format!("embedded subtitle extraction failed: {e}"));
                (Vec::new(), "none")
            }
        },
    };
    if cues.is_empty() && probe.has_audio {
        let wc = whisper_cues(&opts.media_path, start, end, &dir, &mut notes).await;
        if !wc.is_empty() {
            cues = wc;
            speech_source = "whisper";
        }
    }
    if cues.is_empty() {
        speech_source = "none";
    }
    cues.retain(|c| c.end_s > start && c.start_s < end);

    // Vision: sampled frames captioned by the bot's own model,
    // unless local_only (no frame leaves the machine) or the media
    // has no video track.
    let spec = opts.tier.spec();
    let mut captions: Vec<FrameCaption> = Vec::new();
    let mut frames: Vec<dias_video::SampledFrame> = Vec::new();
    let mut vision_batches = 0usize;
    if !opts.local_only && probe.has_video {
        let fdir = store.frames_dir(&opts.source_id);
        match dias_video::sample_frames(&opts.media_path, start, end, &spec, &fdir).await {
            Ok(fs) => {
                frames = fs;
                let run = caption_frames(&frames, spec.batch).await;
                captions = run.captions;
                vision_batches = run.batches;
                if run.unavailable {
                    notes.push(
                        "vision_unavailable: the bot's current model/provider did not \
                         accept the frame images, so the timeline carries speech only — \
                         switch to a vision-capable model and re-run with force=true"
                            .to_string(),
                    );
                }
            }
            Err(e) => notes.push(format!("frame sampling failed: {e}")),
        }
    }

    let has_speech = !cues.is_empty();
    let has_visual = !captions.is_empty();
    let mode = if opts.local_only {
        "local_only"
    } else if has_speech && has_visual {
        "full"
    } else if has_speech {
        "transcript_only"
    } else {
        // Visual-only (silent video), or a video whose vision failed:
        // the notes say which.
        "visual_only"
    };
    let segments = dias_video::merge_segments(&cues, &captions, start, end);
    let cue_count = cues.len();
    let frame_refs: Vec<FrameRef> = frames
        .iter()
        .map(|f| FrameRef {
            ts_s: f.ts_s,
            file: f
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
        })
        .collect();
    let tl = Timeline {
        source: opts.source_label.clone(),
        source_id: opts.source_id.clone(),
        duration_s: probe.duration_s,
        tier: opts.tier.name().to_string(),
        mode: mode.to_string(),
        speech_source: speech_source.to_string(),
        vision_model: if opts.local_only {
            None
        } else {
            llm_model_id()
        },
        created_unix: now_unix(),
        segments,
        frames: frame_refs,
    };
    store
        .save(&tl)
        .map_err(|e| ToolError::Other(format!("saving the video timeline failed: {e}")))?;
    let mut out = result_from_timeline(&tl, store, false, Some(vision_batches));
    out["estimate"] = json!({"frames": est_frames, "vision_batches": est_batches});
    out["actual"]["cues"] = json!(cue_count);
    if !notes.is_empty() {
        out["notes"] = json!(notes);
    }
    Ok(out)
}

/// Build + save a captions-only timeline (the YouTube degradation
/// when no media stream is downloadable, D1).
fn transcript_only_result(
    store: &ArtifactStore,
    source_label: &str,
    source_id: &str,
    tier: Tier,
    captions: &[Cue],
    notes: Vec<String>,
) -> Result<Value, ToolError> {
    let duration = captions.last().map(|c| c.end_s).unwrap_or(0.0);
    let segments = dias_video::merge_segments(captions, &[], 0.0, duration);
    let tl = Timeline {
        source: source_label.to_string(),
        source_id: source_id.to_string(),
        duration_s: duration,
        tier: tier.name().to_string(),
        mode: "transcript_only".to_string(),
        speech_source: "captions".to_string(),
        vision_model: None,
        created_unix: now_unix(),
        segments,
        frames: Vec::new(),
    };
    store
        .save(&tl)
        .map_err(|e| ToolError::Other(format!("saving the video timeline failed: {e}")))?;
    let mut out = result_from_timeline(&tl, store, false, Some(0));
    if !notes.is_empty() {
        out["notes"] = json!(notes);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Ingest paths
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn analyze_youtube(
    store: &ArtifactStore,
    video_id: &str,
    source_label: &str,
    tier: Tier,
    start_s: Option<f64>,
    end_s: Option<f64>,
    local_only: bool,
    force: bool,
) -> Result<Value, ToolError> {
    let source_id = dias_video::source_id_for_key(&format!("yt:{video_id}"));
    if !force {
        if let Some(tl) = store.load(&source_id) {
            return Ok(result_from_timeline(&tl, store, true, None));
        }
    }
    let mut notes: Vec<String> = Vec::new();
    let captions = match youtube::fetch_captions(video_id, YT_TIMEOUT).await {
        Ok(c) => c,
        Err(e) => {
            notes.push(format!("caption fetch failed: {e}"));
            Vec::new()
        }
    };
    let transcript_only = |notes: Vec<String>| {
        transcript_only_result(store, source_label, &source_id, tier, &captions, notes)
    };
    let Some(offer) = youtube::youtube_media_url(video_id, YT_TIMEOUT).await else {
        if captions.is_empty() {
            return Err(ToolError::Other(
                "video_analyze: YouTube served neither a downloadable media stream nor \
                 captions for this video — nothing honest to analyze (cipher-only formats \
                 are not worked around)"
                    .to_string(),
            ));
        }
        notes.push(
            "no downloadable media stream (best-effort per D1) — transcript-only from captions"
                .to_string(),
        );
        return transcript_only(notes);
    };
    if let Some(bytes) = offer.approx_bytes {
        if bytes > MAX_MEDIA_BYTES && !captions.is_empty() {
            notes.push(format!(
                "the media stream is ~{bytes} bytes, over the 500 MB cap — transcript-only \
                 from captions"
            ));
            return transcript_only(notes);
        }
    }
    let dir = store.dir_for(&source_id);
    std::fs::create_dir_all(&dir)?;
    let media_path = dir.join(format!("media.{}", offer.container));
    let downloaded = if let Some(audio_url) = &offer.audio_url {
        let vpart = dir.join(format!("media_video.{}", offer.container));
        let apart = dir.join("media_audio.m4a");
        let r = async {
            download_to_file(&offer.url, &vpart, MAX_MEDIA_BYTES).await?;
            download_to_file(audio_url, &apart, MAX_MEDIA_BYTES).await?;
            mux_av(&vpart, &apart, &media_path).await
        }
        .await;
        let _ = std::fs::remove_file(&vpart);
        let _ = std::fs::remove_file(&apart);
        r
    } else {
        download_to_file(&offer.url, &media_path, MAX_MEDIA_BYTES)
            .await
            .map(|_| ())
    };
    match downloaded {
        Ok(()) => {
            run_file_pipeline(
                store,
                PipelineOpts {
                    source_label: source_label.to_string(),
                    source_id,
                    media_path,
                    tier,
                    start_s,
                    end_s,
                    local_only,
                    captions_override: if captions.is_empty() {
                        None
                    } else {
                        Some(captions)
                    },
                },
            )
            .await
        }
        Err(e) => {
            if captions.is_empty() {
                return Err(ToolError::Other(format!(
                    "video_analyze: the media download failed ({e}) and this video has no \
                     captions to fall back on"
                )));
            }
            notes.push(format!(
                "media download failed ({e}) — transcript-only from captions"
            ));
            transcript_only(notes)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn analyze_url(
    store: &ArtifactStore,
    url: &str,
    tier: Tier,
    start_s: Option<f64>,
    end_s: Option<f64>,
    local_only: bool,
    force: bool,
) -> Result<Value, ToolError> {
    ssrf_check_url(url).await?;
    let root = artifact_root();
    let mut index = load_url_index(&root);
    if !force {
        if let Some(sid) = index.get(url) {
            if let Some(tl) = store.load(sid) {
                return Ok(result_from_timeline(&tl, store, true, None));
            }
        }
    }
    let scratch = root.join("incoming");
    std::fs::create_dir_all(&scratch)?;
    let ext = ext_from_url(url);
    let tmp = scratch.join(format!("dl-{}.{ext}", uuid::Uuid::new_v4()));
    let downloaded = download_to_file(url, &tmp, MAX_MEDIA_BYTES).await;
    if let Err(e) = downloaded {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    let source_id = match dias_video::source_id_for_file(&tmp) {
        Ok(id) => id,
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(ToolError::Other(format!(
                "hashing the downloaded media failed: {e}"
            )));
        }
    };
    index.insert(url.to_string(), source_id.clone());
    save_url_index(&root, &index);
    let dir = store.dir_for(&source_id);
    std::fs::create_dir_all(&dir)?;
    let media_path = dir.join(format!("media.{ext}"));
    if media_path.is_file() {
        let _ = std::fs::remove_file(&tmp);
    } else if let Err(e) = std::fs::rename(&tmp, &media_path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(ToolError::Io(e));
    }
    if !force {
        if let Some(tl) = store.load(&source_id) {
            return Ok(result_from_timeline(&tl, store, true, None));
        }
    }
    run_file_pipeline(
        store,
        PipelineOpts {
            source_label: url.to_string(),
            source_id,
            media_path,
            tier,
            start_s,
            end_s,
            local_only,
            captions_override: None,
        },
    )
    .await
}

// ---------------------------------------------------------------------------
// video_analyze
// ---------------------------------------------------------------------------

pub struct VideoAnalyze;

#[async_trait]
impl Tool for VideoAnalyze {
    fn name(&self) -> &str {
        "video_analyze"
    }

    fn description(&self) -> &str {
        "Analyze a video into a timestamped timeline that merges what is SAID with what is \
         SEEN: speech (YouTube captions / embedded subtitles / local whisper transcription) \
         plus frame captions + on-screen text from the bot's own vision model, saved as a \
         durable artifact you can then question with `video_ask` without re-processing. \
         `source` is a local file path, a direct http(s) media URL, or a YouTube URL/id. \
         `tier`: quick | standard (default) | deep — frame density vs cost; the result \
         reports the pre-run estimate next to the actual counts. Optional `start_s`/`end_s` \
         analyze one section (required for videos over 2 hours). Caps: 500 MB download / \
         file size, 2 h duration without a window. `local_only: true` keeps every frame on \
         this machine (speech + metadata only, no vision calls). The result names the \
         vision model used (`vision_model`) because frames are sent to that provider, and \
         `mode` says honestly what the timeline contains (full / transcript_only / \
         visual_only / local_only). Needs ffmpeg + ffprobe on the machine; when they are \
         missing the tool reports `missing_dependency` instead of faking a result. \
         Re-running on an already-analyzed source returns the cached timeline unless \
         `force: true`."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("source", "string", "Local video file path, direct http(s) media URL, or YouTube URL/id"),
                ("tier", "string", "quick | standard (default) | deep — frame sampling density vs vision cost"),
                ("start_s", "number", "Analyze only from this second (default 0)"),
                ("end_s", "number", "Analyze only up to this second (default: end of video)"),
                ("local_only", "boolean", "true = no frames leave this machine: speech + metadata only, no vision calls"),
                ("force", "boolean", "true = re-run the pipeline even when a cached timeline exists"),
            ],
            &["source"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let source = req_str(&args, "source")?.trim().to_string();
        let tier_name = opt_str(&args, "tier", "standard");
        if !matches!(
            tier_name.trim().to_ascii_lowercase().as_str(),
            "quick" | "standard" | "deep"
        ) {
            return Err(ToolError::InvalidArgs(format!(
                "unknown tier '{tier_name}' (use quick, standard or deep)"
            )));
        }
        let tier = Tier::from_name(tier_name);
        let start_s = args.get("start_s").and_then(Value::as_f64);
        let end_s = args.get("end_s").and_then(Value::as_f64);
        if let (Some(s), Some(e)) = (start_s, end_s) {
            if e <= s {
                return Err(ToolError::InvalidArgs(format!(
                    "video_analyze: end_s ({e}) must be greater than start_s ({s})"
                )));
            }
        }
        let local_only = opt_bool(&args, "local_only", false);
        let force = opt_bool(&args, "force", false);

        // Missing pipeline binaries are reported, never faked
        // (design acceptance #5) — and checked before any ingest.
        let missing = missing_deps();
        if !missing.is_empty() {
            return Ok(json!({
                "status": "missing_dependency",
                "missing": missing,
                "remedy": "Install ffmpeg (the package that also ships ffprobe) and make \
                           sure both binaries are on PATH — Windows: `winget install \
                           Gyan.FFmpeg`, macOS: `brew install ffmpeg`, Debian/Ubuntu: \
                           `sudo apt install ffmpeg` — then run video_analyze again.",
            }));
        }

        let store = store();
        if let Some(video_id) = youtube::parse_video_id(&source) {
            return analyze_youtube(
                &store, &video_id, &source, tier, start_s, end_s, local_only, force,
            )
            .await;
        }
        if source.starts_with("http://") || source.starts_with("https://") {
            return analyze_url(&store, &source, tier, start_s, end_s, local_only, force)
                .await;
        }
        let path = PathBuf::from(&source);
        if !path.is_file() {
            return Err(ToolError::NotFound(format!(
                "video_analyze: no such file: {source}"
            )));
        }
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if size > MAX_MEDIA_BYTES {
            return Ok(json!({
                "status": "rejected",
                "reason": format!("the file is {size} bytes, over the 500 MB cap"),
                "hint": "trim the file first, or copy out the section you need",
            }));
        }
        let source_id = dias_video::source_id_for_file(&path).map_err(|e| {
            ToolError::Other(format!("hashing the video file failed: {e}"))
        })?;
        if !force {
            if let Some(tl) = store.load(&source_id) {
                return Ok(result_from_timeline(&tl, &store, true, None));
            }
        }
        run_file_pipeline(
            &store,
            PipelineOpts {
                source_label: source.clone(),
                source_id,
                media_path: path,
                tier,
                start_s,
                end_s,
                local_only,
                captions_override: None,
            },
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// video_ask
// ---------------------------------------------------------------------------

/// Map a `source` argument back to an analyzed artifact's id
/// WITHOUT running the pipeline: YouTube key hash, the URL index,
/// or the local file's content hash. `None` when nothing matches.
fn resolve_source_id(_store: &ArtifactStore, source: &str) -> Option<String> {
    if let Some(video_id) = youtube::parse_video_id(source) {
        return Some(dias_video::source_id_for_key(&format!("yt:{video_id}")));
    }
    if source.starts_with("http://") || source.starts_with("https://") {
        return load_url_index(&artifact_root()).get(source).cloned();
    }
    let path = Path::new(source);
    if path.is_file() {
        return dias_video::source_id_for_file(path).ok();
    }
    None
}

/// The original media file for an artifact: the downloaded
/// `media.*` in its artifact dir, else the local path the timeline
/// was built from when it still exists.
fn find_original_media(store: &ArtifactStore, tl: &Timeline) -> Option<PathBuf> {
    let dir = store.dir_for(&tl.source_id);
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if p.is_file()
                && name.starts_with("media.")
                && !name.starts_with("media_video.")
                && !name.starts_with("media_audio.")
            {
                return Some(p);
            }
        }
    }
    let src = Path::new(&tl.source);
    if src.is_file() {
        return Some(src.to_path_buf());
    }
    None
}

/// Question filler that must never drive segment selection — left
/// in, words like "the" match nearly every segment and the ranking
/// degenerates to noise.
const STOPWORDS: &[&str] = &[
    "the", "and", "for", "with", "this", "that", "what", "when", "where", "which", "who",
    "why", "how", "does", "did", "was", "were", "are", "is", "can", "could", "would",
    "there", "here", "about", "into", "from", "have", "has", "had", "you", "your", "they",
    "them", "then", "than", "gì", "nào", "là", "của", "và", "có", "không", "khi", "thì",
    "được", "trong", "này", "đó", "cho",
];

/// Pick the segments a question is about: keyword overlap of the
/// question's content words (≥3 chars, stopwords removed) against
/// speech/visual/ocr, best matches first, capped, returned in
/// timeline order. Pure, so the selection rule is unit-testable
/// offline.
fn select_segments(segments: &[Segment], question: &str, max: usize) -> Vec<usize> {
    let words: Vec<String> = question
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3 && !STOPWORDS.contains(w))
        .map(str::to_string)
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, usize)> = segments
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let hay = format!(
                "{} {} {}",
                s.speech.as_deref().unwrap_or(""),
                s.visual.as_deref().unwrap_or(""),
                s.ocr.as_deref().unwrap_or("")
            )
            .to_lowercase();
            let score = words.iter().filter(|w| hay.contains(w.as_str())).count();
            (score, i)
        })
        .filter(|(score, _)| *score > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut idx: Vec<usize> = scored.into_iter().take(max).map(|(_, i)| i).collect();
    idx.sort_unstable();
    idx
}

/// One segment rendered for an LLM prompt, with its evidence kinds.
fn render_segment(s: &Segment) -> String {
    let mut parts = Vec::new();
    if let Some(t) = &s.speech {
        parts.push(format!("(speech) {t}"));
    }
    if let Some(t) = &s.visual {
        parts.push(format!("(visual) {t}"));
    }
    if let Some(t) = &s.ocr {
        parts.push(format!("(on-screen text) {t}"));
    }
    format!(
        "[{}–{}] {}",
        dias_video::mmss(s.start_s),
        dias_video::mmss(s.end_s),
        parts.join(" ")
    )
}

fn evidence_types(s: &Segment) -> Vec<&'static str> {
    let mut types = Vec::new();
    if s.speech.is_some() {
        types.push("speech");
    }
    if s.visual.is_some() {
        types.push("visual");
    }
    if s.ocr.is_some() {
        types.push("ocr");
    }
    types
}

pub struct VideoAsk;

#[async_trait]
impl Tool for VideoAsk {
    fn name(&self) -> &str {
        "video_ask"
    }

    fn description(&self) -> &str {
        "Ask a question about a video that `video_analyze` has already processed, answered \
         from its saved timeline — no re-processing. Pass `source_id` (returned by \
         video_analyze) or the same `source` you analyzed. Answers cite [mm:ss] timestamps \
         and say whether each fact comes from speech or from the visuals. With `at_s`, the \
         tool re-extracts the actual frame at that second from the original media and has \
         the vision model look at it closely before answering (the frame path is returned \
         as evidence). If the video was never analyzed, the tool says `not_analyzed` — run \
         video_analyze first; this tool never analyzes implicitly."
    }

    fn schema(&self) -> Value {
        schema_of(
            &[
                ("source_id", "string", "Artifact id returned by video_analyze"),
                ("source", "string", "The same source passed to video_analyze (alternative to source_id)"),
                ("question", "string", "The question to answer from the video's timeline"),
                ("at_s", "number", "Optional: look closely at the frame at this second (re-extracted from the original media)"),
            ],
            &["question"],
        )
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let question = req_str(&args, "question")?;
        let at_s = args.get("at_s").and_then(Value::as_f64);
        let store = store();
        let source_id = if let Some(sid) = args
            .get("source_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sid.to_string()
        } else if let Some(src) = args
            .get("source")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            match resolve_source_id(&store, src) {
                Some(sid) => sid,
                None => {
                    return Ok(json!({
                        "status": "not_analyzed",
                        "reason": "this source does not map to any analyzed artifact — \
                                   pass the source_id returned by video_analyze",
                    }))
                }
            }
        } else {
            return Err(ToolError::InvalidArgs(
                "video_ask needs `source_id` or `source`".to_string(),
            ));
        };
        let Some(tl) = store.load(&source_id) else {
            return Ok(json!({
                "status": "not_analyzed",
                "source_id": source_id,
                "hint": "run video_analyze on this source first, then ask",
            }));
        };

        let mut notes: Vec<String> = Vec::new();
        // Close look at one moment: re-extract the real frame from
        // the original media and let the vision model see it.
        if let Some(at) = at_s {
            match find_original_media(&store, &tl) {
                Some(media) => {
                    let frame_path = store.dir_for(&source_id).join("frame_hires.jpg");
                    match dias_video::extract_frame(&media, at, 1280, &frame_path).await {
                        Ok(()) => {
                            if let Ok(bytes) = std::fs::read(&frame_path) {
                                let context = tl
                                    .segments
                                    .iter()
                                    .find(|s| at >= s.start_s && at < s.end_s)
                                    .map(render_segment)
                                    .unwrap_or_else(|| "(no timeline segment covers this moment)".to_string());
                                let mut msg = Message::user(format!(
                                    "Question about the video frame at {}: {question}\n\
                                     Timeline context for that moment: {context}\n\
                                     Answer from the frame itself plus the context. If the \
                                     frame does not show the answer, say so plainly.",
                                    dias_video::mmss(at)
                                ));
                                msg.images = vec![MessageImage {
                                    mime: "image/jpeg".to_string(),
                                    data_base64: base64::engine::general_purpose::STANDARD
                                        .encode(&bytes),
                                }];
                                if let Some(answer) = complete_with_messages(&[msg]).await {
                                    return Ok(json!({
                                        "status": "ok",
                                        "answer": answer,
                                        "evidence": {
                                            "type": "frame",
                                            "at": dias_video::mmss(at),
                                            "frame_path": frame_path.to_string_lossy(),
                                        },
                                        "vision_model": llm_model_id(),
                                    }));
                                }
                                notes.push(
                                    "the vision call for the close-up frame failed — \
                                     answered from the timeline instead"
                                        .to_string(),
                                );
                            }
                        }
                        Err(e) => notes.push(format!(
                            "could not extract a frame at {} ({e}) — answered from the \
                             timeline instead",
                            dias_video::mmss(at)
                        )),
                    }
                }
                None => notes.push(
                    "the original media file is not on disk anymore — answered from the \
                     timeline instead"
                        .to_string(),
                ),
            }
        }

        // Timeline QA: keyword-picked segments + an overview, with
        // the transcript tool's grounding discipline.
        let picked = select_segments(&tl.segments, &question, 8);
        let mut prompt = format!(
            "Question: {question}\nVideo: {} ({} long, mode {}, {} timeline segments).\n",
            tl.source,
            dias_video::mmss(tl.duration_s),
            tl.mode,
            tl.segments.len()
        );
        if picked.is_empty() {
            prompt.push_str(
                "No timeline segment matches the question's keywords. If the answer is \
                 genuinely not in the video's timeline, say so plainly — do not guess.\n",
            );
        } else {
            prompt.push_str("Relevant timeline segments:\n");
            for i in &picked {
                prompt.push_str(&render_segment(&tl.segments[*i]));
                prompt.push('\n');
            }
        }
        prompt.push_str(
            "Answer using ONLY the timeline above. Cite every claim with its [mm:ss] \
             timestamp and state whether the evidence is speech or visual. If the timeline \
             does not contain the answer, say so plainly instead of filling the gap.",
        );
        let answer = complete_with_messages(&[Message::user(prompt)])
            .await
            .ok_or_else(|| {
                ToolError::Other(
                    "video_ask: no wired turn LLM is available to answer from the timeline"
                        .to_string(),
                )
            })?;
        let mut out = json!({
            "status": "ok",
            "answer": answer,
            "evidence_segments": picked.iter().map(|i| {
                let s = &tl.segments[*i];
                json!({
                    "start": dias_video::mmss(s.start_s),
                    "end": dias_video::mmss(s.end_s),
                    "types": evidence_types(s),
                })
            }).collect::<Vec<_>>(),
            "vision_model": llm_model_id(),
        });
        if !notes.is_empty() {
            out["notes"] = json!(notes);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::super::youtube::parse_media_offer;
    use super::*;

    fn seg(start: f64, end: f64, speech: &str, visual: &str) -> Segment {
        Segment {
            start_s: start,
            end_s: end,
            speech: if speech.is_empty() {
                None
            } else {
                Some(speech.to_string())
            },
            visual: if visual.is_empty() {
                None
            } else {
                Some(visual.to_string())
            },
            ocr: None,
        }
    }

    #[test]
    fn media_offer_prefers_progressive_direct_url() {
        let streaming = json!({
            "formats": [
                {"itag": 18, "url": "https://cdn/lo.mp4", "mimeType": "video/mp4; codecs=\"avc1\"", "height": 360, "contentLength": "1000"},
                {"itag": 22, "url": "https://cdn/hi.mp4", "mimeType": "video/mp4; codecs=\"avc1\"", "height": 720, "contentLength": "2000"}
            ],
            "adaptiveFormats": [
                {"itag": 140, "signatureCipher": "s=abc", "mimeType": "audio/mp4"}
            ]
        });
        let offer = parse_media_offer(&streaming).expect("progressive offer");
        assert_eq!(offer.url, "https://cdn/hi.mp4");
        assert_eq!(offer.audio_url, None);
        assert_eq!(offer.container, "mp4");
        assert_eq!(offer.approx_bytes, Some(2000));
    }

    #[test]
    fn media_offer_splits_adaptive_video_and_audio() {
        let streaming = json!({
            "formats": [
                {"itag": 18, "signatureCipher": "s=xyz", "mimeType": "video/mp4", "height": 360}
            ],
            "adaptiveFormats": [
                {"itag": 137, "url": "https://cdn/v1080.mp4", "mimeType": "video/mp4", "height": 1080, "contentLength": "9000"},
                {"itag": 136, "url": "https://cdn/v720.mp4", "mimeType": "video/mp4", "height": 720, "contentLength": "5000"},
                {"itag": 140, "url": "https://cdn/a.m4a", "mimeType": "audio/mp4", "bitrate": 128000, "contentLength": "800"}
            ]
        });
        let offer = parse_media_offer(&streaming).expect("adaptive offer");
        // 1080p is over the 720p cap — the 720p stream must win.
        assert_eq!(offer.url, "https://cdn/v720.mp4");
        assert_eq!(offer.audio_url.as_deref(), Some("https://cdn/a.m4a"));
        assert_eq!(offer.approx_bytes, Some(5800));
    }

    #[test]
    fn media_offer_cipher_only_is_none() {
        let streaming = json!({
            "formats": [
                {"itag": 22, "signatureCipher": "s=abc", "mimeType": "video/mp4", "height": 720}
            ],
            "adaptiveFormats": [
                {"itag": 136, "signatureCipher": "s=def", "mimeType": "video/mp4", "height": 720},
                {"itag": 140, "signatureCipher": "s=ghi", "mimeType": "audio/mp4"}
            ]
        });
        assert_eq!(parse_media_offer(&streaming), None);
        assert_eq!(parse_media_offer(&json!({})), None);
    }

    #[test]
    fn select_segments_ranks_keyword_overlap() {
        let segments = vec![
            seg(0.0, 10.0, "welcome to the cooking program", ""),
            seg(10.0, 20.0, "now add the garlic and chili", "a pan on a stove"),
            seg(20.0, 30.0, "the price chart goes up", "a line chart"),
        ];
        let picked = select_segments(&segments, "when do they add garlic?", 8);
        assert_eq!(picked, vec![1]);
        let picked = select_segments(&segments, "what does the chart show?", 8);
        assert_eq!(picked, vec![2]);
        assert!(select_segments(&segments, "unrelated zebras", 8).is_empty());
    }

    #[test]
    fn frame_captions_parse_fences_and_snap_timestamps() {
        let raw = "Here you go:\n```json\n[{\"ts\": 12.4, \"visual\": \"a red car\", \"ocr\": \"STOP\"}, {\"ts\": 30.0, \"visual\": \"\", \"ocr\": \"\"}]\n```";
        let caps = parse_frame_captions(raw, &[12.0, 30.0]);
        // The empty second frame is dropped; the first ts snaps to
        // the labelled 12.0 instead of the model's 12.4.
        assert_eq!(caps.len(), 1);
        assert_eq!(caps[0].ts_s, 12.0);
        assert_eq!(caps[0].visual, "a red car");
        assert_eq!(caps[0].ocr.as_deref(), Some("STOP"));
        assert!(parse_frame_captions("no json here", &[1.0]).is_empty());
    }

    #[test]
    fn ext_from_url_defaults_to_mp4() {
        assert_eq!(ext_from_url("https://x/v.webm?dl=1"), "webm");
        assert_eq!(ext_from_url("https://x/movie"), "mp4");
        assert_eq!(ext_from_url("https://x/a.MOV"), "mov");
    }
}
