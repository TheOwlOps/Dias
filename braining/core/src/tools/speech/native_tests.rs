//! Tests for the OS-native tier: pure mapping/parsing logic, the
//! per-OS detection branches (driven by a fake PATH lookup), and
//! the availability behaviour on the machine running the tests.

use super::*;

fn lookup_from(present: &[&str]) -> impl Fn(&str) -> Option<PathBuf> {
    let set: Vec<String> = present.iter().map(|s| s.to_string()).collect();
    move |name: &str| {
        if set.iter().any(|s| s == name) {
            Some(PathBuf::from(format!("/fake/bin/{name}")))
        } else {
            None
        }
    }
}

#[test]
fn detect_picks_the_os_engine() {
    assert_eq!(
        detect_with("windows", &lookup_from(&["powershell"])),
        Some(OsEngine::Sapi)
    );
    assert_eq!(detect_with("windows", &lookup_from(&[])), None);
    assert_eq!(
        detect_with("macos", &lookup_from(&["say"])),
        Some(OsEngine::Say)
    );
    assert_eq!(
        detect_with("linux", &lookup_from(&["espeak-ng"])),
        Some(OsEngine::Espeak("espeak-ng"))
    );
    assert_eq!(
        detect_with("linux", &lookup_from(&["espeak"])),
        Some(OsEngine::Espeak("espeak")),
        "espeak is the fallback when espeak-ng is absent"
    );
    assert_eq!(detect_with("linux", &lookup_from(&[])), None);
}

#[test]
fn rate_mappings_are_sane() {
    assert_eq!(rate_percent_to_wpm(0.0), 175);
    assert_eq!(rate_percent_to_wpm(100.0), 350);
    assert_eq!(rate_percent_to_wpm(-50.0), 88);
    assert_eq!(rate_percent_to_wpm(500.0), 450, "clamped");
    assert_eq!(rate_percent_to_wpm(-99.0), 60, "clamped");
    assert_eq!(rate_percent_to_sapi(0.0), 0);
    assert_eq!(rate_percent_to_sapi(50.0), 5);
    assert_eq!(rate_percent_to_sapi(-100.0), -10);
}

#[test]
fn parse_rate_percent_accepts_signed_percents() {
    assert_eq!(parse_rate_percent(None).unwrap(), 0.0);
    assert_eq!(parse_rate_percent(Some("+20%")).unwrap(), 20.0);
    assert_eq!(parse_rate_percent(Some("-10%")).unwrap(), -10.0);
    assert_eq!(parse_rate_percent(Some("0%")).unwrap(), 0.0);
    assert!(parse_rate_percent(Some("fast")).is_err());
    assert!(parse_rate_percent(Some("+500%")).is_err(), "out of range");
}

#[test]
fn wav_checks_and_duration() {
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&0u32.to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend(std::iter::repeat(0u8).take(16));
    wav.extend_from_slice(&22_050u32.to_le_bytes()); // byte rate at 28
    wav.extend(std::iter::repeat(0u8).take(200));
    assert!(looks_like_wav(&wav));
    let d = wav_duration_secs(&wav).unwrap();
    assert!(d > 0.0 && d < 0.1, "duration {d}");
    assert!(!looks_like_wav(b"RIFF"), "too short");
    assert!(!looks_like_wav(b"NOPE-not-audio".repeat(10).as_slice()));
}

#[test]
fn parse_say_voice_list() {
    let text = "\
Alex                en_US    # Most people recognize me by my voice.
Bad News            en_US    # The news is bad.
Linh                vi_VN    # Xin chào.
";
    let voices = parse_say_voices(text);
    assert_eq!(voices.len(), 3);
    assert_eq!(voices[0].name, "Alex");
    assert_eq!(voices[0].locale, "en-US");
    assert_eq!(voices[1].name, "Bad News", "names may contain spaces");
    assert_eq!(voices[2].name, "Linh");
    assert_eq!(voices[2].locale, "vi-VN");
}

#[test]
fn parse_espeak_voice_list() {
    let text = "\
Pty Language       Age/Gender VoiceName       File                 Other Languages
  5  af              --/M      afrikaans         af
  5  vi              --/M      vietnam           vi
  5  en              --/M      english           en
";
    let voices = parse_espeak_voices(text);
    assert_eq!(voices.len(), 3);
    assert_eq!(voices[1].locale, "vi");
    assert_eq!(voices[1].name, "vi");
}

#[tokio::test]
async fn native_speak_here_is_available_or_honestly_absent() {
    // Skip-clean pattern: on a machine WITH an engine, a real
    // synthesis must produce a valid WAV; on a machine without
    // one, the probe must say so (and the no-engine message must
    // name an installable engine off Windows/macOS).
    match probe_os_engine() {
        Some(engine) => {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("t.wav");
            speak_native(engine, "Hello.", None, 0.0, &out)
                .await
                .expect("detected engine must actually speak");
            let bytes = std::fs::read(&out).unwrap();
            assert!(looks_like_wav(&bytes));
        }
        None => {
            let msg = no_engine_message();
            assert!(msg.contains("no offline TTS engine"), "{msg}");
        }
    }
}
