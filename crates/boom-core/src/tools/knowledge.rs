//! Knowledge base: ingest the user's documents once, let every bot
//! search them forever.
//!
//! `ingest_knowledge` reads a file or a whole folder (Markdown, text,
//! CSV/JSON/YAML, and DOCX are extracted locally — no upload anywhere),
//! splits the text into overlapping chunks, and indexes them in a
//! dedicated SQLite database (`$BOOM_HOME/knowledge.db`) with an FTS5
//! full-text index. `search_knowledge` answers with BM25-ranked excerpts
//! plus the document title and source path, so a bot can ground answers
//! in the user's own documents and cite them.
//!
//! v1 scope, honestly: one shared knowledge base for all bots (no
//! per-bot collections yet), and PDF text extraction is NOT supported
//! (PDFs are reported as skipped during ingest, never silently
//! half-read). FTS5's unicode61 tokenizer keeps Vietnamese diacritics
//! significant: search with the wording (and diacritics) the documents
//! themselves use.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::{opt_u64, req_str, schema_of, Tool, ToolError};
use crate::server::state::boom_home_dir;

const MAX_CHUNK_CHARS: usize = 1_200;
const CHUNK_OVERLAP: usize = 150;
const MAX_FILES_PER_INGEST: usize = 200;
const TEXT_EXTS: &[&str] = &[
    "md", "markdown", "txt", "rst", "log", "csv", "json", "yaml", "yml",
];

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn kb_path() -> PathBuf {
    boom_home_dir().join("knowledge.db")
}

fn open_kb(create: bool) -> Result<Option<Connection>, ToolError> {
    let path = kb_path();
    if !create && !path.exists() {
        return Ok(None);
    }
    let conn = Connection::open(&path)
        .map_err(|e| ToolError::Other(format!("knowledge db open failed: {e}")))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS kb_docs(
             id INTEGER PRIMARY KEY,
             title TEXT NOT NULL,
             source TEXT NOT NULL,
             chunks INTEGER NOT NULL,
             added_at INTEGER NOT NULL
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS kb_chunks USING fts5(
             text, title UNINDEXED, doc_id UNINDEXED, chunk_idx UNINDEXED
         );",
    )
    .map_err(|e| ToolError::Other(format!("knowledge db init failed: {e}")))?;
    Ok(Some(conn))
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct KbDoc {
    pub id: i64,
    pub title: String,
    pub source: String,
    pub chunks: i64,
    pub added_at: i64,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct KbHit {
    pub title: String,
    pub source: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IngestedDoc {
    pub title: String,
    pub source: String,
    pub chunks: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IngestSkip {
    pub file: String,
    pub reason: String,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct IngestReport {
    pub ingested: Vec<IngestedDoc>,
    pub skipped: Vec<IngestSkip>,
}

pub fn list_knowledge() -> Result<Vec<KbDoc>, ToolError> {
    let Some(conn) = open_kb(false)? else {
        return Ok(Vec::new());
    };
    let mut stmt = conn
        .prepare("SELECT id, title, source, chunks, added_at FROM kb_docs ORDER BY id")
        .map_err(|e| ToolError::Other(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| {
            Ok(KbDoc {
                id: r.get(0)?,
                title: r.get(1)?,
                source: r.get(2)?,
                chunks: r.get(3)?,
                added_at: r.get(4)?,
            })
        })
        .map_err(|e| ToolError::Other(e.to_string()))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| ToolError::Other(e.to_string()))?);
    }
    Ok(out)
}

pub fn knowledge_stats() -> (usize, usize) {
    match list_knowledge() {
        Ok(docs) => (
            docs.len(),
            docs.iter().map(|d| d.chunks.max(0) as usize).sum(),
        ),
        Err(_) => (0, 0),
    }
}

/// The per-turn prompt block: present only when the base has documents,
/// so bots learn the base exists and which tool reads it.
pub fn knowledge_prompt_block() -> Option<String> {
    let docs = list_knowledge().ok()?;
    if docs.is_empty() {
        return None;
    }
    let titles: Vec<&str> = docs.iter().take(5).map(|d| d.title.as_str()).collect();
    let more = docs.len().saturating_sub(titles.len());
    let suffix = if more > 0 {
        format!(" (+{more} more)")
    } else {
        String::new()
    };
    Some(format!(
        "Knowledge base: {} document(s) are indexed ({}{}). When a question might be answered \
         by these documents, use the search_knowledge tool BEFORE answering from general \
         knowledge, and cite the document title you used.",
        docs.len(),
        titles.join(", "),
        suffix
    ))
}

pub fn delete_knowledge_doc(id: i64) -> Result<bool, ToolError> {
    let Some(conn) = open_kb(false)? else {
        return Ok(false);
    };
    conn.execute("DELETE FROM kb_chunks WHERE doc_id = ?1", params![id])
        .map_err(|e| ToolError::Other(e.to_string()))?;
    let n = conn
        .execute("DELETE FROM kb_docs WHERE id = ?1", params![id])
        .map_err(|e| ToolError::Other(e.to_string()))?;
    Ok(n > 0)
}

// ---------------------------------------------------------------------------
// Extraction + chunking (pure, unit-tested)
// ---------------------------------------------------------------------------

/// Extract plain text from a DOCX file's bytes (zip → document.xml →
/// tags stripped, paragraphs become lines).
pub(crate) fn docx_to_text(bytes: &[u8]) -> Result<String, ToolError> {
    use std::io::Read;
    let cursor = std::io::Cursor::new(bytes);
    let mut zip = zip::ZipArchive::new(cursor)
        .map_err(|e| ToolError::Other(format!("docx open failed: {e}")))?;
    let mut xml = String::new();
    {
        let mut f = zip
            .by_name("word/document.xml")
            .map_err(|e| ToolError::Other(format!("docx has no document.xml: {e}")))?;
        f.read_to_string(&mut xml).map_err(ToolError::Io)?;
    }
    Ok(xml_to_text(&xml))
}

fn xml_to_text(xml: &str) -> String {
    let with_breaks = xml.replace("</w:p>", "\n");
    let mut out = String::new();
    let mut in_tag = false;
    for c in with_breaks.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

/// Read one file's text; `Err(reason)` means "skip this file".
fn extract_file_text(path: &Path) -> Result<String, String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let text = if TEXT_EXTS.contains(&ext.as_str()) {
        let bytes = std::fs::read(path).map_err(|e| format!("read failed: {e}"))?;
        String::from_utf8_lossy(&bytes).to_string()
    } else if ext == "docx" {
        let bytes = std::fs::read(path).map_err(|e| format!("read failed: {e}"))?;
        docx_to_text(&bytes).map_err(|e| e.to_string())?
    } else if ext == "pdf" {
        return Err("PDF text extraction is not supported yet".to_string());
    } else {
        return Err(format!("unsupported file type '.{ext}'"));
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        return Err("no extractable text".to_string());
    }
    Ok(text)
}

/// Split text into overlapping chunks: paragraphs accumulate up to
/// `max_chars`; a single oversized paragraph is hard-split with
/// `overlap` characters of carry-over so facts straddling a boundary
/// still land whole in one chunk.
pub(crate) fn chunk_text(text: &str, max_chars: usize, overlap: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut cur = String::new();
    for para in text.split("\n\n") {
        let para = para.trim();
        if para.is_empty() {
            continue;
        }
        if para.chars().count() > max_chars {
            if !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
            }
            let chars: Vec<char> = para.chars().collect();
            let mut start = 0;
            loop {
                let end = (start + max_chars).min(chars.len());
                chunks.push(chars[start..end].iter().collect());
                if end == chars.len() {
                    break;
                }
                start = end.saturating_sub(overlap);
            }
            continue;
        }
        if cur.is_empty() {
            cur = para.to_string();
        } else if cur.chars().count() + 2 + para.chars().count() <= max_chars {
            cur.push_str("\n\n");
            cur.push_str(para);
        } else {
            chunks.push(std::mem::take(&mut cur));
            cur = para.to_string();
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

fn doc_title(text: &str, path: &Path) -> String {
    for line in text.lines() {
        let line = line.trim().trim_start_matches('#').trim();
        if !line.is_empty() {
            return line.chars().take(140).collect();
        }
    }
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "untitled".to_string())
}

fn collect_files(root: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if out.len() >= MAX_FILES_PER_INGEST || depth > 6 {
        return;
    }
    if root.is_file() {
        out.push(root.to_path_buf());
        return;
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        if p.is_dir() {
            collect_files(&p, out, depth + 1);
        } else if p.is_file() {
            out.push(p);
            if out.len() >= MAX_FILES_PER_INGEST {
                return;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Ingest + search
// ---------------------------------------------------------------------------

/// Ingest a file or folder into the knowledge base. Re-ingesting the
/// same source path REPLACES its previous chunks (an edited document
/// updates in place rather than duplicating).
pub fn ingest_path(path: &str) -> Result<IngestReport, ToolError> {
    let root = PathBuf::from(path.trim());
    if !root.exists() {
        return Err(ToolError::NotFound(format!("path does not exist: '{path}'")));
    }
    let mut files = Vec::new();
    collect_files(&root, &mut files, 0);
    if files.is_empty() {
        return Err(ToolError::NotFound(format!(
            "no files found under '{path}'"
        )));
    }
    let conn = open_kb(true)?.expect("create=true returns a connection");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let mut report = IngestReport {
        ingested: Vec::new(),
        skipped: Vec::new(),
    };
    for file in &files {
        let source = file.to_string_lossy().to_string();
        let text = match extract_file_text(file) {
            Ok(t) => t,
            Err(reason) => {
                report.skipped.push(IngestSkip {
                    file: source,
                    reason,
                });
                continue;
            }
        };
        let chunks = chunk_text(&text, MAX_CHUNK_CHARS, CHUNK_OVERLAP);
        if chunks.is_empty() {
            report.skipped.push(IngestSkip {
                file: source,
                reason: "no extractable text".to_string(),
            });
            continue;
        }
        let title = doc_title(&text, file);
        // Replace any previous ingest of this exact source.
        conn.execute(
            "DELETE FROM kb_chunks WHERE doc_id IN (SELECT id FROM kb_docs WHERE source = ?1)",
            params![source],
        )
        .map_err(|e| ToolError::Other(e.to_string()))?;
        conn.execute("DELETE FROM kb_docs WHERE source = ?1", params![source])
            .map_err(|e| ToolError::Other(e.to_string()))?;
        conn.execute(
            "INSERT INTO kb_docs(title, source, chunks, added_at) VALUES (?1, ?2, ?3, ?4)",
            params![title, source, chunks.len() as i64, now],
        )
        .map_err(|e| ToolError::Other(e.to_string()))?;
        let doc_id = conn.last_insert_rowid();
        for (idx, chunk) in chunks.iter().enumerate() {
            conn.execute(
                "INSERT INTO kb_chunks(text, title, doc_id, chunk_idx) VALUES (?1, ?2, ?3, ?4)",
                params![chunk, title, doc_id, idx as i64],
            )
            .map_err(|e| ToolError::Other(e.to_string()))?;
        }
        report.ingested.push(IngestedDoc {
            title,
            source,
            chunks: chunks.len(),
        });
    }
    Ok(report)
}

/// Build an FTS5 MATCH expression from free text: each word becomes a
/// quoted term, terms are OR-ed (recall first; BM25 does the ranking).
fn fts_query(query: &str) -> String {
    let terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.chars().count() >= 2)
        .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
        .collect();
    terms.join(" OR ")
}

pub fn search_knowledge(query: &str, limit: usize) -> Result<Vec<KbHit>, ToolError> {
    let Some(conn) = open_kb(false)? else {
        return Ok(Vec::new());
    };
    let expr = fts_query(query);
    if expr.is_empty() {
        return Ok(Vec::new());
    }
    // Join back to kb_docs for the canonical title/source.
    let mut stmt = conn
        .prepare(
            "SELECT d.title, d.source, snippet(kb_chunks, 0, '', '', '…', 24) \
             FROM kb_chunks JOIN kb_docs d ON d.id = kb_chunks.doc_id \
             WHERE kb_chunks MATCH ?1 ORDER BY bm25(kb_chunks) LIMIT ?2",
        )
        .map_err(|e| ToolError::Other(e.to_string()))?;
    let rows = stmt
        .query_map(params![expr, limit as i64], |r| {
            Ok(KbHit {
                title: r.get(0)?,
                source: r.get(1)?,
                excerpt: r.get(2)?,
            })
        })
        .map_err(|e| ToolError::Other(e.to_string()))?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(|e| ToolError::Other(e.to_string()))?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tools
// ---------------------------------------------------------------------------

pub struct IngestKnowledge;

#[async_trait]
impl Tool for IngestKnowledge {
    fn name(&self) -> &str {
        "ingest_knowledge"
    }
    fn description(&self) -> &str {
        "Ingest a document file or a whole folder into the shared knowledge base so it can be \
         searched later with `search_knowledge`. Supported: Markdown, plain text, CSV, JSON, YAML \
         and DOCX (extracted locally). PDFs are NOT supported yet and are reported as skipped. \
         Re-ingesting the same path replaces the old copy. Use when the user asks to 'load', \
         'index' or 'remember' documents for future questions — not for reading one file once \
         (use the file tools for that)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("path", "string", "File or folder path to ingest")],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let report = ingest_path(&path)?;
        Ok(json!({
            "ok": true,
            "ingested": report.ingested,
            "skipped": report.skipped,
            "message": format!(
                "{} document(s) indexed, {} skipped.",
                report.ingested.len(),
                report.skipped.len()
            ),
        }))
    }
}

pub struct SearchKnowledge;

#[async_trait]
impl Tool for SearchKnowledge {
    fn name(&self) -> &str {
        "search_knowledge"
    }
    fn description(&self) -> &str {
        "Search the user's ingested documents (the knowledge base) and return ranked excerpts \
         with document titles and source paths. Use BEFORE answering questions the user's own \
         documents might cover — internal docs, notes, manuals — and cite the document title in \
         the answer. Search with the documents' own wording: Vietnamese diacritics are \
         significant. Do NOT use for public web facts (use `web_search` / `deep_research`)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("query", "string", "Keywords to search for, in the documents' own wording"),
                ("limit", "integer", "Max excerpts to return (default 5)"),
            ],
            &["query"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let query = req_str(&args, "query")?;
        let limit = opt_u64(&args, "limit", 5).clamp(1, 20) as usize;
        let hits = search_knowledge(&query, limit)?;
        Ok(json!({
            "ok": true,
            "query": query,
            "hits": hits,
            "count": hits.len(),
        }))
    }
}

pub struct ListKnowledge;

#[async_trait]
impl Tool for ListKnowledge {
    fn name(&self) -> &str {
        "list_knowledge"
    }
    fn description(&self) -> &str {
        "List the documents currently in the knowledge base (title, source path, chunk count). \
         Use to check what has been ingested before searching or ingesting."
    }
    fn schema(&self) -> Value {
        schema_of(&[], &[])
    }
    async fn execute(&self, _args: Value) -> Result<Value, ToolError> {
        let docs = list_knowledge()?;
        Ok(json!({
            "ok": true,
            "documents": docs,
            "count": docs.len(),
        }))
    }
}

pub struct DeleteKnowledgeDoc;

#[async_trait]
impl Tool for DeleteKnowledgeDoc {
    fn name(&self) -> &str {
        "delete_knowledge_doc"
    }
    fn description(&self) -> &str {
        "Remove one document (by its numeric id from `list_knowledge`) and all its indexed \
         chunks from the knowledge base. Only when the user asks to remove it."
    }
    fn schema(&self) -> Value {
        schema_of(&[("id", "integer", "Document id from list_knowledge")], &["id"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let id = opt_u64(&args, "id", 0);
        if id == 0 {
            return Err(ToolError::InvalidArgs("id is required".to_string()));
        }
        let removed = delete_knowledge_doc(id as i64)?;
        Ok(json!({ "ok": true, "removed": removed }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static KB_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn chunk_text_keeps_short_text_whole() {
        let chunks = chunk_text("hello world", 1_200, 150);
        assert_eq!(chunks, vec!["hello world"]);
    }

    #[test]
    fn chunk_text_splits_long_paragraph_with_overlap() {
        let text = "a".repeat(3_000);
        let chunks = chunk_text(&text, 1_200, 150);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].chars().count(), 1_200);
        // Overlap: chunk 2 starts 150 chars before chunk 1 ended.
        assert_eq!(chunks[1].chars().count(), 1_200);
    }

    #[test]
    fn chunk_text_accumulates_paragraphs() {
        let text = "para one\n\npara two\n\npara three";
        let chunks = chunk_text(text, 20, 5);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| c.chars().count() <= 20));
    }

    #[test]
    fn xml_to_text_strips_tags_and_breaks_paragraphs() {
        let xml = "<w:document><w:body><w:p><w:r><w:t>Hello &amp; welcome</w:t></w:r></w:p>\
                   <w:p><w:r><w:t>Second para</w:t></w:r></w:p></w:body></w:document>";
        let text = xml_to_text(xml);
        assert!(text.contains("Hello & welcome"));
        assert!(text.contains("\n"));
        assert!(text.contains("Second para"));
        assert!(!text.contains("<w:"));
    }

    #[test]
    fn fts_query_quotes_terms() {
        assert_eq!(fts_query("giá vàng"), "\"giá\" OR \"vàng\"");
        // One-char tokens are dropped as noise.
        assert_eq!(fts_query("a b"), "");
        assert_eq!(fts_query("an ba"), "\"an\" OR \"ba\"");
    }

    #[test]
    fn ingest_search_delete_roundtrip() {
        let _g = KB_LOCK.lock().unwrap();
        let home = std::env::temp_dir().join(format!("boom-kb-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        // SAFETY: serialized by KB_LOCK within this module.
        unsafe { std::env::set_var("BOOM_HOME", &home) };

        let docs_dir = home.join("docs");
        std::fs::create_dir_all(&docs_dir).unwrap();
        std::fs::write(
            docs_dir.join("gold.md"),
            "# Ghi chú vàng\n\nGiá vàng SJC mua vào là 141 triệu đồng mỗi lượng theo ghi chú nội bộ ZEPHYR-42.\n",
        )
        .unwrap();
        std::fs::write(docs_dir.join("skip.pdf"), "%PDF-1.4 fake").unwrap();

        let report = ingest_path(&docs_dir.to_string_lossy()).unwrap();
        assert_eq!(report.ingested.len(), 1);
        assert_eq!(report.skipped.len(), 1);
        assert!(report.skipped[0].reason.contains("PDF"));

        let docs = list_knowledge().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0].title, "Ghi chú vàng");

        let hits = search_knowledge("vàng SJC ZEPHYR-42", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].excerpt.contains("141"));

        // Re-ingest replaces, never duplicates.
        let report2 = ingest_path(&docs_dir.to_string_lossy()).unwrap();
        assert_eq!(report2.ingested.len(), 1);
        assert_eq!(list_knowledge().unwrap().len(), 1);

        assert!(delete_knowledge_doc(docs[0].id).unwrap());
        assert!(list_knowledge().unwrap().is_empty());
        assert!(search_knowledge("vàng", 5).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&home);
    }
}
