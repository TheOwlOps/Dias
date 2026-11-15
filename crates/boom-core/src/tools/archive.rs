//! Archive tools — extract and create `.zip` / `.tar` / `.tar.gz`
//! archives inside the bot's jailed workspace.
//!
//! Why native: unpacking a download or zipping a deliverable is one of
//! the most common agent file operations, and until now the only path
//! was `shell_run` with whatever unpacker the host OS happens to ship
//! (a stock Windows install has no `unzip`/`tar` on PATH for the bot's
//! argv-exec shell). These tools use the same `zip`/`tar`/`flate2`
//! crates the document builders already link.
//!
//! Safety: the archive and every destination resolve through the fs
//! jail ([`super::fs::resolve_safe`]); entry paths are validated
//! component-by-component so an archive can never write outside the
//! destination (no zip-slip, no absolute paths, no `..`), links are
//! never materialized, and decompression is budget-capped (entry
//! count + total bytes) so a zip bomb stops with an error instead of
//! filling the disk.

use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;
use serde_json::Value;

use super::fs::resolve_safe;
use super::{opt_bool, opt_str, req_str, schema_of, Tool, ToolError};

/// Hard caps for extraction: generous for real deliverables, fatal
/// for decompression bombs.
const MAX_ENTRIES: usize = 10_000;
const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
/// How many extracted paths the result lists verbatim (the count is
/// always exact; the list is a sample once it gets long).
const LIST_CAP: usize = 200;

fn bad(msg: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs(msg.into())
}

/// Validate one archive entry's relative path. Returns the cleaned
/// relative path, or a rejection reason. Absolute paths, drive/root
/// components, and `..` are refused; `.` components are dropped.
fn clean_entry_path(raw: &str) -> Result<PathBuf, String> {
    let p = Path::new(raw);
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            Component::Normal(seg) => out.push(seg),
            Component::CurDir => {}
            Component::ParentDir => return Err("path escapes the destination ('..')".into()),
            Component::RootDir | Component::Prefix(_) => {
                return Err("absolute paths are not allowed".into())
            }
        }
    }
    if out.as_os_str().is_empty() {
        return Err("empty path".into());
    }
    Ok(out)
}

struct ExtractOutcome {
    /// Verbatim sample of extracted paths (capped at LIST_CAP).
    files: Vec<String>,
    /// Exact number of files extracted.
    count: usize,
    skipped: Vec<Value>,
    bytes: u64,
}

fn note_skip(skipped: &mut Vec<Value>, path: &str, reason: &str) {
    if skipped.len() < LIST_CAP {
        skipped.push(serde_json::json!({"path": path, "reason": reason}));
    }
}

/// Write one extracted file under `dest_root`, enforcing the running
/// byte budget. `rel` must already be cleaned by
/// [`clean_entry_path`].
fn write_entry(
    dest_root: &Path,
    rel: &Path,
    data: &[u8],
    outcome: &mut ExtractOutcome,
    display: &str,
    overwrite: bool,
) -> Result<(), ToolError> {
    outcome.bytes = outcome.bytes.saturating_add(data.len() as u64);
    if outcome.bytes > MAX_TOTAL_BYTES {
        return Err(bad(format!(
            "archive exceeds the {} MiB total extraction budget — refusing (possible decompression bomb)",
            MAX_TOTAL_BYTES / (1024 * 1024)
        )));
    }
    let target = dest_root.join(rel);
    if target.exists() && !overwrite {
        note_skip(
            &mut outcome.skipped,
            display,
            "already exists (pass overwrite=true to replace)",
        );
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
    }
    std::fs::write(&target, data).map_err(ToolError::Io)?;
    outcome.count += 1;
    if outcome.files.len() < LIST_CAP {
        outcome.files.push(display.to_string());
    }
    Ok(())
}

fn extract_zip(
    archive_path: &Path,
    dest_root: &Path,
    overwrite: bool,
) -> Result<ExtractOutcome, ToolError> {
    let file = std::fs::File::open(archive_path).map_err(ToolError::Io)?;
    let mut zip = zip::ZipArchive::new(file)
        .map_err(|e| ToolError::Other(format!("not a readable zip archive: {e}")))?;
    if zip.len() > MAX_ENTRIES {
        return Err(bad(format!(
            "archive holds {} entries, over the {MAX_ENTRIES} entry budget",
            zip.len()
        )));
    }
    let mut outcome = ExtractOutcome { files: Vec::new(), count: 0, skipped: Vec::new(), bytes: 0 };
    for i in 0..zip.len() {
        let mut entry = zip
            .by_index(i)
            .map_err(|e| ToolError::Other(format!("zip entry {i} unreadable: {e}")))?;
        let raw_name = entry.name().to_string();
        // Symlinks (unix mode 0o120000) are never materialized: a
        // link inside the jail pointing outside it would defeat the
        // jail on the next read.
        if entry.unix_mode().map(|m| m & 0o170000) == Some(0o120000) {
            note_skip(&mut outcome.skipped, &raw_name, "symlink entries are not extracted");
            continue;
        }
        let rel = match entry.enclosed_name() {
            Some(p) => p.to_path_buf(),
            None => {
                note_skip(&mut outcome.skipped, &raw_name, "path escapes the destination");
                continue;
            }
        };
        if entry.is_dir() {
            std::fs::create_dir_all(dest_root.join(&rel)).map_err(ToolError::Io)?;
            continue;
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(ToolError::Io)?;
        write_entry(dest_root, &rel, &data, &mut outcome, &raw_name, overwrite)?;
    }
    Ok(outcome)
}

fn extract_tar(
    archive_path: &Path,
    dest_root: &Path,
    gzipped: bool,
    overwrite: bool,
) -> Result<ExtractOutcome, ToolError> {
    let file = std::fs::File::open(archive_path).map_err(ToolError::Io)?;
    let reader: Box<dyn Read> = if gzipped {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut tar = tar::Archive::new(reader);
    let mut outcome = ExtractOutcome { files: Vec::new(), count: 0, skipped: Vec::new(), bytes: 0 };
    let entries = tar
        .entries()
        .map_err(|e| ToolError::Other(format!("not a readable tar archive: {e}")))?;
    let mut count = 0usize;
    for entry in entries {
        count += 1;
        if count > MAX_ENTRIES {
            return Err(bad(format!(
                "archive holds more than {MAX_ENTRIES} entries — refusing"
            )));
        }
        let mut entry =
            entry.map_err(|e| ToolError::Other(format!("tar entry unreadable: {e}")))?;
        let raw = entry.path().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let header = entry.header();
        let kind = header.entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            note_skip(&mut outcome.skipped, &raw, "link entries are not extracted");
            continue;
        }
        let rel = match clean_entry_path(&raw) {
            Ok(p) => p,
            Err(reason) => {
                note_skip(&mut outcome.skipped, &raw, &reason);
                continue;
            }
        };
        if kind.is_dir() {
            std::fs::create_dir_all(dest_root.join(&rel)).map_err(ToolError::Io)?;
            continue;
        }
        if !kind.is_file() {
            note_skip(&mut outcome.skipped, &raw, "not a regular file");
            continue;
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(ToolError::Io)?;
        write_entry(dest_root, &rel, &data, &mut outcome, &raw, overwrite)?;
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// archive_extract
// ---------------------------------------------------------------------------

pub struct ArchiveExtract;
#[async_trait]
impl Tool for ArchiveExtract {
    fn name(&self) -> &str {
        "archive_extract"
    }
    fn description(&self) -> &str {
        "Extract a .zip, .tar, .tar.gz or .tgz archive into the workspace. \
         Entry paths are checked so nothing can be written outside the destination, \
         links are skipped, and extraction stops past a size budget. \
         Use this instead of shelling out to unzip/tar (which may not exist on the host). \
         `path` (the archive) is required; `dest` defaults to a folder named after the archive \
         next to it; existing files are skipped unless `overwrite` is true."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Archive path (.zip, .tar, .tar.gz, .tgz)"),
                ("dest", "string", "Destination directory (default: archive name, beside the archive)"),
                ("overwrite", "boolean", "Replace existing files (default false: they are skipped and reported)"),
            ],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let overwrite = opt_bool(&args, "overwrite", false);
        let archive_path = resolve_safe(&path)?;
        if !archive_path.is_file() {
            return Err(ToolError::NotFound(format!("archive not found: {path}")));
        }
        let lower = path.to_lowercase();
        let kind = if lower.ends_with(".zip") {
            "zip"
        } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            "tar.gz"
        } else if lower.ends_with(".tar") {
            "tar"
        } else {
            return Err(bad(
                "unsupported archive format — use .zip, .tar, .tar.gz or .tgz",
            ));
        };
        // Default destination: the archive's own folder + stem.
        let dest_arg = opt_str(&args, "dest", "");
        let dest_root = if dest_arg.is_empty() {
            let stem = Path::new(&path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "extracted".into());
            let stem = stem.strip_suffix(".tar").map(|s| s.to_string()).unwrap_or(stem);
            let parent = Path::new(&path)
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let rel = if parent.is_empty() { stem } else { format!("{parent}/{stem}") };
            resolve_safe(&rel)?
        } else {
            resolve_safe(dest_arg)?
        };
        std::fs::create_dir_all(&dest_root).map_err(ToolError::Io)?;
        let outcome = match kind {
            "zip" => extract_zip(&archive_path, &dest_root, overwrite)?,
            "tar" => extract_tar(&archive_path, &dest_root, false, overwrite)?,
            _ => extract_tar(&archive_path, &dest_root, true, overwrite)?,
        };
        Ok(serde_json::json!({
            "ok": true,
            "dest": dest_root.to_string_lossy(),
            "files_extracted": outcome.count,
            "bytes_written": outcome.bytes,
            "files": outcome.files,
            "skipped": outcome.skipped,
        }))
    }
}

// ---------------------------------------------------------------------------
// archive_create
// ---------------------------------------------------------------------------

pub struct ArchiveCreate;
#[async_trait]
impl Tool for ArchiveCreate {
    fn name(&self) -> &str {
        "archive_create"
    }
    fn description(&self) -> &str {
        "Create a .zip archive from workspace files and/or folders (folders are added recursively). \
         Use to package deliverables instead of shelling out to zip/tar. \
         `paths` (one or more files/folders) and `output` (the .zip to write) are required; \
         an existing output is refused unless `overwrite` is true. Symlinks are skipped and reported."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("paths", "array", "Files and/or folders to add"),
                ("output", "string", "Output .zip path"),
                ("overwrite", "boolean", "Replace an existing output file (default false)"),
            ],
            &["paths", "output"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let output = req_str(&args, "output")?;
        if !output.to_lowercase().ends_with(".zip") {
            return Err(bad("output must end in .zip"));
        }
        let overwrite = opt_bool(&args, "overwrite", false);
        let out_path = resolve_safe(&output)?;
        if out_path.exists() && !overwrite {
            return Err(bad(format!(
                "output already exists: {output} (pass overwrite=true to replace)"
            )));
        }
        let raw_paths: Vec<String> = args
            .get("paths")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        if raw_paths.is_empty() {
            return Err(bad("paths must name at least one file or folder"));
        }
        // Gather (source, entry-name) pairs first so a missing input
        // fails before any bytes are written.
        let mut items: Vec<(PathBuf, String)> = Vec::new();
        let mut skipped: Vec<Value> = Vec::new();
        for raw in &raw_paths {
            let src = resolve_safe(raw)?;
            if !src.exists() {
                return Err(ToolError::NotFound(format!("path not found: {raw}")));
            }
            let base = src
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "item".into());
            collect(&src, &base, &mut items, &mut skipped)?;
        }
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
        }
        let file = std::fs::File::create(&out_path).map_err(ToolError::Io)?;
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (src, entry_name) in &items {
            zip.start_file(entry_name, opts)
                .map_err(|e| ToolError::Other(format!("zip write failed: {e}")))?;
            let data = std::fs::read(src).map_err(ToolError::Io)?;
            zip.write_all(&data).map_err(ToolError::Io)?;
        }
        zip.finish().map_err(|e| ToolError::Other(format!("zip finish failed: {e}")))?;
        let size = std::fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
        Ok(serde_json::json!({
            "ok": true,
            "path": out_path.to_string_lossy(),
            "files_added": items.len(),
            "size_bytes": size,
            "skipped": skipped,
        }))
    }
}

fn collect(
    src: &Path,
    entry_name: &str,
    items: &mut Vec<(PathBuf, String)>,
    skipped: &mut Vec<Value>,
) -> Result<(), ToolError> {
    let meta = src.symlink_metadata().map_err(ToolError::Io)?;
    if meta.file_type().is_symlink() {
        note_skip(skipped, &src.to_string_lossy(), "symlinks are not archived");
        return Ok(());
    }
    if meta.is_file() {
        items.push((src.to_path_buf(), entry_name.to_string()));
        return Ok(());
    }
    if meta.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(src)
            .map_err(ToolError::Io)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        entries.sort();
        for child in entries {
            let name = child
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            collect(&child, &format!("{entry_name}/{name}"), items, skipped)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::test_support::TestRoot;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            zip.start_file(*name, opts).unwrap();
            zip.write_all(data).unwrap();
        }
        zip.finish().unwrap();
    }

    #[tokio::test]
    async fn create_then_extract_round_trip() {
        let root = TestRoot::new();
        std::fs::create_dir_all(root.path().join("src/sub")).unwrap();
        std::fs::write(root.path().join("src/a.txt"), b"alpha").unwrap();
        std::fs::write(root.path().join("src/sub/b.txt"), b"beta").unwrap();
        let made = ArchiveCreate
            .execute(serde_json::json!({"paths": ["src"], "output": "out.zip"}))
            .await
            .unwrap();
        assert_eq!(made["files_added"], 2);
        let got = ArchiveExtract
            .execute(serde_json::json!({"path": "out.zip", "dest": "unzipped"}))
            .await
            .unwrap();
        assert_eq!(got["files_extracted"], 2);
        assert_eq!(
            std::fs::read(root.path().join("unzipped/src/a.txt")).unwrap(),
            b"alpha"
        );
        assert_eq!(
            std::fs::read(root.path().join("unzipped/src/sub/b.txt")).unwrap(),
            b"beta"
        );
    }

    #[tokio::test]
    async fn extract_refuses_zip_slip() {
        let root = TestRoot::new();
        write_zip(
            &root.path().join("evil.zip"),
            &[("../escape.txt", b"nope"), ("ok.txt", b"fine")],
        );
        let got = ArchiveExtract
            .execute(serde_json::json!({"path": "evil.zip", "dest": "out"}))
            .await
            .unwrap();
        assert_eq!(got["files_extracted"], 1);
        assert!(!root.path().join("escape.txt").exists());
        assert!(root.path().join("out/ok.txt").exists());
        assert_eq!(got["skipped"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn tar_gz_round_trip_via_extract() {
        let root = TestRoot::new();
        // Build a .tar.gz with the tar/flate2 crates directly.
        let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(enc);
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "hello.txt", &b"hello"[..]).unwrap();
        let gz = tar.into_inner().unwrap().finish().unwrap();
        std::fs::write(root.path().join("a.tar.gz"), gz).unwrap();
        let got = ArchiveExtract
            .execute(serde_json::json!({"path": "a.tar.gz", "dest": "out"}))
            .await
            .unwrap();
        assert_eq!(got["files_extracted"], 1);
        assert_eq!(std::fs::read(root.path().join("out/hello.txt")).unwrap(), b"hello");
    }

    #[tokio::test]
    async fn create_refuses_existing_output_without_overwrite() {
        let _root = TestRoot::new();
        let root_path = std::env::var("BOOM_TOOL_ROOT").unwrap();
        std::fs::write(Path::new(&root_path).join("f.txt"), b"x").unwrap();
        std::fs::write(Path::new(&root_path).join("o.zip"), b"old").unwrap();
        let err = ArchiveCreate
            .execute(serde_json::json!({"paths": ["f.txt"], "output": "o.zip"}))
            .await
            .unwrap_err();
        assert!(format!("{err}").contains("already exists"));
    }
}
