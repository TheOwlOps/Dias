//! Integration test against real ffmpeg/ffprobe when they exist on
//! the machine. Skips (returns early) when they do not — a machine
//! without ffmpeg must not fail the suite.

use dias_video::{probe, sample_frames, source_id_for_file, Tier};

#[tokio::test]
async fn lavfi_video_probes_and_samples() {
    let (Some(ffmpeg), Some(_ffprobe)) = (
        dias_video::discover_ffmpeg(),
        dias_video::discover_ffprobe(),
    ) else {
        eprintln!("ffmpeg/ffprobe not found — skipping integration test");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("clip.mp4");
    // 6s synthetic clip: test pattern video + 440 Hz sine audio.
    let status = tokio::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=6:size=320x240:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=6",
            "-shortest",
            "-y",
            video.to_str().unwrap(),
        ])
        .status()
        .await
        .expect("run ffmpeg to generate clip");
    assert!(status.success(), "clip generation failed");

    let info = probe(&video).await.expect("probe generated clip");
    assert!(info.has_video, "clip must have a video stream");
    assert!(info.has_audio, "clip must have an audio stream");
    assert_eq!((info.width, info.height), (320, 240));
    assert!(
        (info.duration_s - 6.0).abs() < 1.0,
        "duration should be ~6s, got {}",
        info.duration_s
    );

    let id = source_id_for_file(&video).expect("hash file");
    assert_eq!(id.len(), 64);

    let frames_dir = dir.path().join("frames");
    let frames = sample_frames(&video, 0.0, 6.0, &Tier::Standard.spec(), &frames_dir)
        .await
        .expect("sample frames");
    assert!(!frames.is_empty(), "expected at least one sampled frame");
    for f in &frames {
        assert!(f.path.is_file(), "frame file must exist: {:?}", f.path);
    }
}

#[tokio::test]
async fn mid_scene_text_event_is_sampled() {
    let (Some(ffmpeg), Some(_ffprobe)) = (
        dias_video::discover_ffmpeg(),
        dias_video::discover_ffprobe(),
    ) else {
        eprintln!("ffmpeg/ffprobe not found — skipping integration test");
        return;
    };
    // The drawtext step needs the DejaVu Sans Bold font; skip when
    // it is not installed rather than fail on an unrelated gap.
    let font = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf";
    if !std::path::Path::new(font).is_file() {
        eprintln!("DejaVu Sans Bold not found — skipping integration test");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("slides.mp4");
    // Recreation of the measured drill asset (solid-colour slides
    // + the text "ORCHID-582" appearing mid-scene): blue 0–10s,
    // green 10–20s, red 20–30s, text overlay via drawtext.
    //
    // Measured on the original drill asset: slide cuts score
    // ≈0.126 / ≈0.133 in ffmpeg's scene metric, the text appearing
    // mid-scene scores ≈0.048 — both far below the old 0.4
    // threshold, which is why scene detection used to return
    // nothing for this material. This clip's text events measure
    // ≈0.049 (green) / ≈0.085 (red) with the same recipe.
    //
    // One deviation from the original asset, forced by the
    // planner: the text appears in three windows (12–14s, 16–19s,
    // 25–28s) instead of one continuous 12–19s window. A single
    // appearance at 12s sits within the Standard min separation
    // (min_gap/2 = 5s) of the 10s floor frame and is thinned out,
    // and its disappearance frame is a near-duplicate of the plain
    // slide and is deduped — so no single-window variant can prove
    // sampling inside [12, 19]. The repeated appearances are the
    // same measured event; the assertions below target the 16s
    // appearance inside [12, 19].
    let drawtext = format!(
        "drawtext=fontfile={font}:text='ORCHID-582':fontsize=72:fontcolor=white:\
         x=(w-text_w)/2:y=(h-text_h)/2:\
         enable='between(t,12,14)+between(t,16,19)+between(t,25,28)'"
    );
    let filter = format!("[0:v][1:v][2:v]concat=n=3:v=1:a=0[cat];[cat]{drawtext}[out]");
    let status = tokio::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x0000FF:size=640x360:rate=10:duration=10",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x00FF00:size=640x360:rate=10:duration=10",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xFF0000:size=640x360:rate=10:duration=10",
            "-filter_complex",
            &filter,
            "-map",
            "[out]",
            "-y",
            video.to_str().unwrap(),
        ])
        .status()
        .await
        .expect("run ffmpeg to generate slide clip");
    assert!(status.success(), "slide clip generation failed");

    let frames_dir = dir.path().join("frames");
    let frames = sample_frames(&video, 0.0, 30.0, &Tier::Standard.spec(), &frames_dir)
        .await
        .expect("sample frames");
    let stamps: Vec<f64> = frames.iter().map(|f| f.ts_s).collect();
    assert!(
        frames.len() >= 4,
        "expected at least 4 sampled frames, got timestamps {stamps:?}"
    );
    assert!(
        stamps.iter().any(|&ts| (12.0..=19.0).contains(&ts)),
        "expected a frame from the mid-scene text window [12, 19], got {stamps:?}"
    );
    for f in &frames {
        assert!(f.path.is_file(), "frame file must exist: {:?}", f.path);
    }
}

#[tokio::test]
async fn solid_colour_scenes_are_not_deduped() {
    let (Some(ffmpeg), Some(_ffprobe)) = (
        dias_video::discover_ffmpeg(),
        dias_video::discover_ffprobe(),
    ) else {
        eprintln!("ffmpeg/ffprobe not found — skipping integration test");
        return;
    };

    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("colours.mp4");
    // 24s synthetic clip: 8s solid blue, 8s solid lime, 8s solid
    // red, concatenated. Every solid frame has the same all-ones
    // aHash, so hash-only dedupe collapses the whole clip to one
    // frame; the mean-brightness term must keep all three scenes
    // (luma means ≈29 / ≈150 / ≈76 — pairwise far apart).
    let status = tokio::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x0000FF:size=320x240:rate=10:duration=8",
            "-f",
            "lavfi",
            "-i",
            "color=c=0x00FF00:size=320x240:rate=10:duration=8",
            "-f",
            "lavfi",
            "-i",
            "color=c=0xFF0000:size=320x240:rate=10:duration=8",
            "-filter_complex",
            "[0:v][1:v][2:v]concat=n=3:v=1:a=0[out]",
            "-map",
            "[out]",
            "-y",
            video.to_str().unwrap(),
        ])
        .status()
        .await
        .expect("run ffmpeg to generate colour clip");
    assert!(status.success(), "colour clip generation failed");

    // Deep spec: 5s floor over [0, 24) samples at 0, 5, 10, 15, 20
    // (plus scene points at ~8 / ~16) — safely inside each colour
    // segment, not just on the cut boundaries. Exactly one frame
    // per colour must survive dedupe.
    let frames_dir = dir.path().join("frames");
    let frames = sample_frames(&video, 0.0, 24.0, &Tier::Deep.spec(), &frames_dir)
        .await
        .expect("sample frames");
    assert_eq!(
        frames.len(),
        3,
        "expected one kept frame per solid-colour scene, got timestamps {:?}",
        frames.iter().map(|f| f.ts_s).collect::<Vec<_>>()
    );
    for f in &frames {
        assert!(f.path.is_file(), "frame file must exist: {:?}", f.path);
    }
}
