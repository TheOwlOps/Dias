//! Piper — optional local neural TTS. Discovery only: Boom never
//! downloads Piper binaries or voice models. When a `piper`
//! binary and at least one `.onnx` voice model already exist on
//! the machine, Piper joins the local engine tier (it sounds far
//! better than espeak/SAPI defaults); otherwise it simply does not
//! exist as far as the tools are concerned.
//!
//! Locations: binary at `$BOOM_HOME/bin/piper[.exe]` or on PATH;
//! models (`*.onnx`) under `$BOOM_HOME/bin/`,
//! `$BOOM_HOME/piper-voices/`, or `$BOOM_HOME/piper/`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::server::state::boom_home_dir;
use crate::tools::ToolError;

use super::native::{find_on_path, looks_like_wav};

const RUN_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
pub struct PiperInstall {
    pub binary: PathBuf,
    pub models: Vec<PathBuf>,
}

/// Model files in one directory (sorted, `.onnx` only; the
/// matching `.onnx.json` config is Piper's own concern).
fn models_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut models: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .map(|x| x.eq_ignore_ascii_case("onnx"))
                .unwrap_or(false)
        })
        .collect();
    models.sort();
    models
}

/// Discover a Piper install under an explicit home (the pure core
/// of `discover`, so tests drive it with a temp home).
pub fn discover_in(home: &Path) -> Option<PiperInstall> {
    let bin_dir = home.join("bin");
    let binary = ["piper.exe", "piper"]
        .iter()
        .map(|n| bin_dir.join(n))
        .find(|p| p.is_file())
        .or_else(|| find_on_path("piper"))?;
    let mut models = models_in(&bin_dir);
    models.extend(models_in(&home.join("piper-voices")));
    models.extend(models_in(&home.join("piper")));
    // Order by model file name (not directory) so the "first
    // model" fallback is stable and name-meaningful.
    models.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    models.dedup();
    if models.is_empty() {
        return None;
    }
    Some(PiperInstall { binary, models })
}

pub fn discover() -> Option<PiperInstall> {
    // Cheap filesystem probe; intentionally not cached so that a
    // user dropping a model into place sees it without a restart.
    discover_in(&boom_home_dir())
}

/// A voice name for a model file: its stem
/// (e.g. `vi_VN-phuonglinh-medium`).
pub fn model_voice_name(model: &Path) -> String {
    model
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Pick the model for a request: an explicit voice matching a
/// model stem (substring, case-insensitive) wins; then a model
/// whose stem starts with the language tag (`vi_…` / `vi-…`); then
/// the first model.
pub fn pick_model<'a>(
    install: &'a PiperInstall,
    want_voice: Option<&str>,
    want_lang: Option<&str>,
) -> Option<&'a PathBuf> {
    if let Some(want) = want_voice.map(str::trim).filter(|s| !s.is_empty()) {
        let want_l = want.to_ascii_lowercase();
        if let Some(m) = install
            .models
            .iter()
            .find(|m| model_voice_name(m).to_ascii_lowercase().contains(&want_l))
        {
            return Some(m);
        }
    }
    if let Some(lang) = want_lang.map(str::trim).filter(|s| !s.is_empty()) {
        let lang_l = lang.to_ascii_lowercase();
        let short = lang_l.split('-').next().unwrap_or(&lang_l);
        if let Some(m) = install.models.iter().find(|m| {
            let stem = model_voice_name(m).to_ascii_lowercase();
            stem.starts_with(&format!("{short}_")) || stem.starts_with(&format!("{short}-"))
        }) {
            return Some(m);
        }
    }
    install.models.first()
}

/// Synthesize with Piper into an explicit output path: text on
/// stdin, WAV out. The output must exist and be WAV-shaped — a
/// silent empty success is an error, as everywhere in this module
/// family.
pub async fn speak_piper_to(
    install: &PiperInstall,
    model: &Path,
    text: &str,
    out_path: &Path,
) -> Result<(), ToolError> {
    let mut cmd = tokio::process::Command::new(&install.binary);
    cmd.arg("--model")
        .arg(model)
        .arg("--output_file")
        .arg(out_path)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::Other(format!("piper: cannot start {}: {e}", install.binary.display())))?;
    if let Some(mut stdin) = child.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let _ = stdin.write_all(text.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let out = match tokio::time::timeout(RUN_TIMEOUT, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(ToolError::Other(format!("piper run: {e}"))),
        Err(_) => return Err(ToolError::Timeout(RUN_TIMEOUT.as_secs())),
    };
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(ToolError::Other(format!(
            "piper failed ({}): {}",
            out.status,
            stderr.trim().chars().take(300).collect::<String>()
        )));
    }
    let bytes = std::fs::read(out_path)
        .map_err(|e| ToolError::Other(format!("piper produced no output file: {e}")))?;
    if !looks_like_wav(&bytes) {
        return Err(ToolError::Other(format!(
            "piper output is not a valid WAV ({} bytes)",
            bytes.len()
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "piper_tests.rs"]
mod tests;
