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
