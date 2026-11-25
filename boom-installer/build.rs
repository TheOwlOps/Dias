use std::path::{Path, PathBuf};

/// Resolve the payload binary and its expectation manifest, then hand
/// their absolute paths to `src/main.rs` via rustc env vars so the
/// payload is embedded with `include_bytes!` / `include_str!`.
///
/// Priority: `BOOM_PAYLOAD_PATH` / `BOOM_PAYLOAD_MANIFEST` env vars
/// (set by `scripts/build-installer-shell-windows.sh`, must point at
/// existing files). Fallback: the committed dev placeholder under
/// `payload/`, so a plain `cargo check` works with no Windows build.
fn resolve(env_key: &str, fallback: &Path) -> PathBuf {
    println!("cargo:rerun-if-env-changed={env_key}");
    if let Ok(raw) = std::env::var(env_key) {
        let raw = raw.trim();
        if !raw.is_empty() {
            let path = PathBuf::from(raw);
            let abs = if path.is_absolute() {
                path
            } else {
                std::env::current_dir()
                    .expect("current dir")
                    .join(&path)
            };
            if !abs.is_file() {
                panic!("{env_key} points at a missing file: {}", abs.display());
            }
            println!("cargo:rerun-if-changed={}", abs.display());
            return abs.canonicalize().unwrap_or(abs);
        }
    }
    if !fallback.is_file() {
        panic!("fallback payload file missing: {}", fallback.display());
    }
    println!("cargo:rerun-if-changed={}", fallback.display());
    fallback
        .canonicalize()
        .unwrap_or_else(|_| fallback.to_path_buf())
}

fn main() {
    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set by cargo"),
    );

    let payload = resolve(
        "BOOM_PAYLOAD_PATH",
        &manifest_dir.join("payload").join("placeholder.bin"),
    );
    let manifest = resolve(
        "BOOM_PAYLOAD_MANIFEST",
        &manifest_dir.join("payload").join("manifest.default.json"),
    );

    println!("cargo:rustc-env=BOOM_PAYLOAD_ABS={}", payload.display());
    println!("cargo:rustc-env=BOOM_MANIFEST_ABS={}", manifest.display());

    tauri_build::build();
}
