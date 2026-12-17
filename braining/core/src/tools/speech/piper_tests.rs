//! Tests for Piper discovery + model picking, driven by temp
//! directory layouts (no real Piper anywhere near these tests).

use super::*;

fn touch(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, b"fake").unwrap();
}

#[test]
fn discover_needs_binary_and_a_model() {
    let home = tempfile::tempdir().unwrap();
    // Nothing at all.
    assert!(discover_in(home.path()).is_none());
    // Binary but no model.
    touch(&home.path().join("bin/piper"));
    assert!(discover_in(home.path()).is_none());
    // Model arrives in piper-voices → install complete.
    touch(&home.path().join("piper-voices/vi_VN-test-medium.onnx"));
    let install = discover_in(home.path()).expect("binary + model = install");
    assert_eq!(install.models.len(), 1);
    assert!(install.binary.ends_with("piper"));
}

#[test]
fn discover_collects_models_from_all_dirs_sorted() {
    let home = tempfile::tempdir().unwrap();
    touch(&home.path().join("bin/piper"));
    touch(&home.path().join("bin/en_US-amy-medium.onnx"));
    touch(&home.path().join("piper/vi_VN-a-low.onnx"));
    touch(&home.path().join("piper-voices/de_DE-b-high.onnx"));
    touch(&home.path().join("piper-voices/not-a-model.txt"));
    let install = discover_in(home.path()).unwrap();
    let names: Vec<String> = install.models.iter().map(|m| model_voice_name(m)).collect();
    assert_eq!(names, vec!["de_DE-b-high", "en_US-amy-medium", "vi_VN-a-low"]);
}

#[test]
fn pick_model_prefers_voice_then_language_then_first() {
    let home = tempfile::tempdir().unwrap();
    touch(&home.path().join("bin/piper"));
    touch(&home.path().join("bin/en_US-amy-medium.onnx"));
    touch(&home.path().join("bin/vi_VN-phuonglinh-medium.onnx"));
    let install = discover_in(home.path()).unwrap();

    let by_voice = pick_model(&install, Some("phuonglinh"), None).unwrap();
    assert!(model_voice_name(by_voice).contains("phuonglinh"));

    let by_lang = pick_model(&install, None, Some("vi-VN")).unwrap();
    assert!(model_voice_name(by_lang).starts_with("vi_VN"));

    let first = pick_model(&install, None, None).unwrap();
    assert_eq!(model_voice_name(first), "en_US-amy-medium");

    // Voice names from other engines (Edge ShortNames) fall
    // through to the language rule instead of matching nothing.
    let edge_name = pick_model(&install, Some("vi-VN-HoaiMyNeural"), Some("vi")).unwrap();
    assert!(model_voice_name(edge_name).starts_with("vi_VN"));
}
