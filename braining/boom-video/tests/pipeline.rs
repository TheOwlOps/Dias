//! Integration test against real ffmpeg/ffprobe when they exist on
//! the machine. Skips (returns early) when they do not — a machine
//! without ffmpeg must not fail the suite.

use boom_video::{probe, sample_frames, source_id_for_file, Tier};

#[tokio::test]
async fn lavfi_video_probes_and_samples() {
    let (Some(ffmpeg), Some(_ffprobe)) = (
        boom_video::discover_ffmpeg(),
        boom_video::discover_ffprobe(),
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
async fn solid_colour_scenes_are_not_deduped() {
    let (Some(ffmpeg), Some(_ffprobe)) = (
        boom_video::discover_ffmpeg(),
        boom_video::discover_ffprobe(),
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
