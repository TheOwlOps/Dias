//! Data tools: JSON parsing/querying, base64, and hashing.
//! Pure-Rust equivalents of the small data helpers spread across the Python
//! toolset.

use async_trait::async_trait;
use base64::Engine;
use serde_json::Value;

use super::fs::resolve_safe;
use super::{opt_bool, opt_str, opt_u64, req_str, schema_of, Tool, ToolError};

// ---------------------------------------------------------------------------
// json_parse
// ---------------------------------------------------------------------------

pub struct JsonParse;
#[async_trait]
impl Tool for JsonParse {
    fn name(&self) -> &str {
        "json_parse"
    }
    fn description(&self) -> &str {
        "Parse a JSON string into a structured value (validates syntax, pretty-prints). \
         Use to validate or inspect JSON text before querying it. \
         Do NOT use when you need a nested field -- use `json_query` with a dotted path instead. \
         `text` (the JSON string) is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "JSON text to parse"),
                ("pretty", "boolean", "Return pretty-printed text too (default false)"),
            ],
            &["text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let text = req_str(&args, "text")?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| ToolError::InvalidArgs(format!("invalid JSON: {e}")))?;
        let mut out = serde_json::json!({"ok": true, "value": value});
        if opt_bool(&args, "pretty", false) {
            out["pretty"] = Value::String(
                serde_json::to_string_pretty(&value).unwrap_or_default(),
            );
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// json_query — simple dotted-path query: "a.b.0.c"
// ---------------------------------------------------------------------------

pub struct JsonQuery;
#[async_trait]
impl Tool for JsonQuery {
    fn name(&self) -> &str {
        "json_query"
    }
    fn description(&self) -> &str {
        "Query a JSON value with a dotted path, e.g. \"user.addresses.0.city\". \
         `data` may be a JSON string or an already-parsed value."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("data", "string", "JSON text or value to query"),
                ("path", "string", "Dotted path; array indices are numeric segments"),
            ],
            &["data", "path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let data = args.get("data").ok_or_else(|| {
            ToolError::InvalidArgs("missing required argument 'data'".into())
        })?;
        let path = req_str(&args, "path")?;

        let value: Value = match data {
            Value::String(s) => serde_json::from_str(s)
                .map_err(|e| ToolError::InvalidArgs(format!("invalid JSON: {e}")))?,
            other => other.clone(),
        };

        let mut current = &value;
        if !path.is_empty() {
            for seg in path.split('.') {
                current = match current {
                    Value::Object(map) => map.get(seg).ok_or_else(|| {
                        ToolError::NotFound(format!("no key '{seg}' at path segment"))
                    })?,
                    Value::Array(arr) => {
                        let idx: usize = seg.parse().map_err(|_| {
                            ToolError::InvalidArgs(format!(
                                "segment '{seg}' is not an array index"
                            ))
                        })?;
                        arr.get(idx).ok_or_else(|| {
                            ToolError::NotFound(format!("index {idx} out of bounds"))
                        })?
                    }
                    _ => {
                        return Err(ToolError::NotFound(format!(
                            "cannot descend into scalar at segment '{seg}'"
                        )))
                    }
                };
            }
        }
        Ok(serde_json::json!({"ok": true, "value": current}))
    }
}

// ---------------------------------------------------------------------------
// base64_encode / base64_decode
// ---------------------------------------------------------------------------

pub struct Base64Encode;
#[async_trait]
impl Tool for Base64Encode {
    fn name(&self) -> &str {
        "base64_encode"
    }
    fn description(&self) -> &str {
        "Encode text to base64. Use when an API or tool expects base64 input (e.g. embedding binary in JSON). \
         Do NOT use for hashing or encryption -- use `hash_sha256` for digests. \
         `text` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "Text to encode (UTF-8)"),
                ("url_safe", "boolean", "Use the URL-safe alphabet (default false)"),
            ],
            &["text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let text = req_str(&args, "text")?;
        let encoded = if opt_bool(&args, "url_safe", false) {
            base64::engine::general_purpose::URL_SAFE.encode(text.as_bytes())
        } else {
            base64::engine::general_purpose::STANDARD.encode(text.as_bytes())
        };
        Ok(serde_json::json!({"ok": true, "encoded": encoded}))
    }
}

pub struct Base64Decode;
#[async_trait]
impl Tool for Base64Decode {
    fn name(&self) -> &str {
        "base64_decode"
    }
    fn description(&self) -> &str {
        "Decode base64 back to text. Use to inspect base64-encoded payloads. Fails on invalid input. \
         Do NOT use on non-base64 text. `text` (the base64 string) is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("text", "string", "Base64 text to decode"),
                ("url_safe", "boolean", "Use the URL-safe alphabet (default false)"),
            ],
            &["text"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let text = req_str(&args, "text")?;
        let engine = if opt_bool(&args, "url_safe", false) {
            base64::engine::general_purpose::URL_SAFE
        } else {
            base64::engine::general_purpose::STANDARD
        };
        let bytes = engine
            .decode(text.trim())
            .map_err(|e| ToolError::InvalidArgs(format!("invalid base64: {e}")))?;
        let decoded =
            String::from_utf8(bytes).map_err(|e| ToolError::Encoding(e.to_string()))?;
        Ok(serde_json::json!({"ok": true, "decoded": decoded}))
    }
}

// ---------------------------------------------------------------------------
// hash_sha256 / hash_md5
// ---------------------------------------------------------------------------

pub struct HashSha256;
#[async_trait]
impl Tool for HashSha256 {
    fn name(&self) -> &str {
        "hash_sha256"
    }
    fn description(&self) -> &str {
        "Compute the SHA-256 hex digest of text. Use for integrity checks, deduplication, or content addressing. \
         Do NOT use for passwords (needs salted slow hash -- out of scope). For non-security cache keys, `hash_md5` is faster. \
         `text` is required."
    }
    fn schema(&self) -> Value {
        schema_of(&[("text", "string", "Text to hash (UTF-8)")], &["text"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        use sha2::Digest;
        let text = req_str(&args, "text")?;
        let mut hasher = sha2::Sha256::new();
        hasher.update(text.as_bytes());
        Ok(serde_json::json!({
            "ok": true,
            "algorithm": "sha256",
            "hex": format!("{:x}", hasher.finalize()),
        }))
    }
}

pub struct HashMd5;
#[async_trait]
impl Tool for HashMd5 {
    fn name(&self) -> &str {
        "hash_md5"
    }
    fn description(&self) -> &str {
        "Compute the MD5 hex digest of text -- for non-cryptographic use only (cache keys, quick fingerprints). \
         Use when speed matters and security doesn't. Do NOT use for integrity/security -- use `hash_sha256` instead. \
         `text` is required."
    }
    fn schema(&self) -> Value {
        schema_of(&[("text", "string", "Text to hash (UTF-8)")], &["text"])
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let text = req_str(&args, "text")?;
        let digest = md5::compute(text.as_bytes());
        Ok(serde_json::json!({
            "ok": true,
            "algorithm": "md5",
            "hex": format!("{digest:x}"),
        }))
    }
}

// ---------------------------------------------------------------------------
// read_sheet — CSV/TSV/XLSX files in the workspace as structured rows.
//
// Why native: bots constantly receive or produce spreadsheets, and
// Dias could only CREATE xlsx — reading one back meant a python3
// one-liner through shell_run (openpyxl may not even exist on the
// host). CSV parsing is hand-rolled RFC-4180-lite; XLSX reuses the
// `zip` crate plus `quick-xml` (already in the lockfile via the
// document stack).
// ---------------------------------------------------------------------------

/// Largest sheet file read_sheet will load (the user's own files, but
/// a runaway export must not land whole in memory).
const MAX_SHEET_BYTES: u64 = 25 * 1024 * 1024;
const DEFAULT_SHEET_ROWS: u64 = 200;
const MAX_SHEET_ROWS: u64 = 5_000;

/// Parse CSV text into rows of string cells (RFC 4180: quoted fields,
/// `""` escapes, embedded commas/newlines, CRLF or LF endings).
fn parse_csv(text: &str, delim: u8) -> Vec<Vec<String>> {
    let bytes = text.as_bytes();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut i = 0usize;
    let mut field_started = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if b == b'"' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'"' {
                    field.push('"');
                    i += 2;
                    continue;
                }
                in_quotes = false;
                i += 1;
                continue;
            }
            let ch_len = utf8_len(b);
            let end = (i + ch_len).min(bytes.len());
            field.push_str(&String::from_utf8_lossy(&bytes[i..end]));
            i = end;
            continue;
        }
        match b {
            b'"' if field.is_empty() && !field_started => {
                in_quotes = true;
                field_started = true;
                i += 1;
            }
            b if b == delim => {
                row.push(std::mem::take(&mut field));
                field_started = false;
                i += 1;
            }
            b'\n' => {
                row.push(std::mem::take(&mut field));
                field_started = false;
                rows.push(std::mem::take(&mut row));
                i += 1;
            }
            b'\r' => {
                i += 1; // handled by the following \n (or EOF)
            }
            _ => {
                // Copy the whole char (UTF-8 safe).
                let ch_len = utf8_len(bytes[i]);
                let end = (i + ch_len).min(bytes.len());
                field.push_str(&String::from_utf8_lossy(&bytes[i..end]));
                field_started = true;
                i = end;
            }
        }
    }
    if field_started || !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else if first >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

/// Cell kinds in a typed sheet grid: text stays text, numbers become
/// JSON numbers, booleans become JSON booleans.
const CELL_TEXT: u8 = 0;
const CELL_NUM: u8 = 1;
const CELL_BOOL: u8 = 2;

/// One XLSX sheet as a grid of (text, kind) cells, so numbers surface
/// as JSON numbers while identifiers keep their exact text.
fn read_xlsx(bytes: &[u8], want_sheet: &str) -> Result<(Vec<String>, Vec<Vec<(String, u8)>>), ToolError> {
    use std::io::Read as _;
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| ToolError::Other(format!("xlsx open failed: {e}")))?;
    let read_part = |zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str| -> Option<String> {
        let mut s = String::new();
        zip.by_name(name).ok()?.read_to_string(&mut s).ok()?;
        Some(s)
    };
    // Sheet name -> worksheet part, via workbook.xml + its rels.
    let workbook = read_part(&mut zip, "xl/workbook.xml")
        .ok_or_else(|| ToolError::Other("xlsx has no xl/workbook.xml".into()))?;
    let rels = read_part(&mut zip, "xl/_rels/workbook.xml.rels").unwrap_or_default();
    let mut rel_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    {
        let mut r = quick_xml::Reader::from_str(&rels);
        let mut buf = Vec::new();
        loop {
            match r.read_event_into(&mut buf) {
                Ok(quick_xml::events::Event::Start(e)) | Ok(quick_xml::events::Event::Empty(e)) => {
                    if e.name().as_ref() == "Relationship" {
                        let mut id = String::new();
                        let mut target = String::new();
                        for a in e.attributes().flatten() {
                            match a.key.as_ref() {
                                "Id" => id = a.value.into_owned(),
                                "Target" => {
                                    target = a.value.into_owned()
                                }
                                _ => {}
                            }
                        }
                        if !id.is_empty() && !target.is_empty() {
                            let part = if let Some(t) = target.strip_prefix("/xl/") {
                                format!("xl/{t}")
                            } else if target.starts_with("xl/") {
                                target
                            } else {
                                format!("xl/{target}")
                            };
                            rel_map.insert(id, part);
                        }
                    }
                }
                Ok(quick_xml::events::Event::Eof) => break,
                Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    let mut sheets: Vec<(String, String)> = Vec::new(); // (name, part)
    {
        let mut r = quick_xml::Reader::from_str(&workbook);
        let mut buf = Vec::new();
        loop {
            match r.read_event_into(&mut buf) {
                Ok(quick_xml::events::Event::Start(e)) | Ok(quick_xml::events::Event::Empty(e)) => {
                    if e.name().as_ref() == "sheet" {
                        let mut name = String::new();
                        let mut rid = String::new();
                        for a in e.attributes().flatten() {
                            match a.key.as_ref() {
                                "name" => name = a.value.into_owned(),
                                "r:id" => rid = a.value.into_owned(),
                                _ => {}
                            }
                        }
                        if let Some(part) = rel_map.get(&rid) {
                            sheets.push((name, part.clone()));
                        }
                    }
                }
                Ok(quick_xml::events::Event::Eof) => break,
                Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    if sheets.is_empty() {
        return Err(ToolError::Other("xlsx workbook declares no sheets".into()));
    }
    let names: Vec<String> = sheets.iter().map(|s| s.0.clone()).collect();
    let (sheet_name, part) = if want_sheet.is_empty() {
        sheets.into_iter().next().unwrap()
    } else {
        sheets
            .into_iter()
            .find(|s| s.0 == want_sheet)
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "no sheet named '{want_sheet}' (sheets: {})",
                    names.join(", ")
                ))
            })?
    };
    // Shared strings (optional part). An <si> may hold several <t>
    // runs (rich text); concatenate them all.
    let mut shared: Vec<String> = Vec::new();
    if let Some(sst) = read_part(&mut zip, "xl/sharedStrings.xml") {
        let mut r = quick_xml::Reader::from_str(&sst);
        let mut buf = Vec::new();
        let mut cur: Option<String> = None;
        let mut in_t = false;
        loop {
            match r.read_event_into(&mut buf) {
                Ok(quick_xml::events::Event::Start(e)) => match e.name().as_ref() {
                    "si" => cur = Some(String::new()),
                    "t" => in_t = true,
                    _ => {}
                },
                Ok(quick_xml::events::Event::Text(t)) => {
                    if in_t {
                        if let Some(c) = cur.as_mut() {
                            c.push_str(&quick_xml::escape::unescape(t.as_ref()).unwrap_or_default());
                        }
                    }
                }
                Ok(quick_xml::events::Event::End(e)) => match e.name().as_ref() {
                    "si" => {
                        if let Some(c) = cur.take() {
                            shared.push(c);
                        }
                    }
                    "t" => in_t = false,
                    _ => {}
                },
                Ok(quick_xml::events::Event::Eof) => break,
                Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    let sheet_xml = read_part(&mut zip, &part)
        .ok_or_else(|| ToolError::Other(format!("xlsx sheet part {part} missing")))?;
    // Grid pass: rows of (text, kind) with sparse cells padded.
    let mut grid: Vec<Vec<(String, u8)>> = Vec::new();
    {
        let mut r = quick_xml::Reader::from_str(&sheet_xml);
        let mut buf = Vec::new();
        let mut row: Vec<(String, u8)> = Vec::new();
        let mut cell_ty = String::new();
        let mut cell_col: usize = 0;
        let mut in_v = false;
        let mut in_is = false;
        loop {
            match r.read_event_into(&mut buf) {
                Ok(quick_xml::events::Event::Start(e)) => match e.name().as_ref() {
                    "row" => row = Vec::new(),
                    "c" => {
                        cell_ty.clear();
                        cell_col = row.len();
                        for a in e.attributes().flatten() {
                            match a.key.as_ref() {
                                "t" => cell_ty = a.value.into_owned(),
                                "r" => {
                                    let rref = a.value.into_owned();
                                    let mut idx = 0usize;
                                    for ch in rref.chars() {
                                        if ch.is_ascii_alphabetic() {
                                            idx = idx * 26 + (ch.to_ascii_uppercase() as usize - 'A' as usize + 1);
                                        } else {
                                            break;
                                        }
                                    }
                                    if idx > 0 {
                                        cell_col = idx - 1;
                                    }
                                }
                                _ => {}
                            }
                        }
                        while row.len() < cell_col {
                            row.push((String::new(), CELL_TEXT));
                        }
                        if row.len() == cell_col {
                            row.push((String::new(), CELL_TEXT));
                        }
                    }
                    "v" => in_v = true,
                    "is" => in_is = true,
                    _ => {}
                },
                Ok(quick_xml::events::Event::Text(t)) => {
                    let text = quick_xml::escape::unescape(t.as_ref()).unwrap_or_default().into_owned();
                    if in_v || (in_is && cell_ty == "inlineStr") {
                        if cell_col < row.len() {
                            let resolved = match cell_ty.as_str() {
                                "s" => (
                                    text.parse::<usize>()
                                        .ok()
                                        .and_then(|i| shared.get(i).cloned())
                                        .unwrap_or(text),
                                    CELL_TEXT,
                                ),
                                "b" => (
                                    if text == "1" { "true".to_string() } else { "false".to_string() },
                                    CELL_BOOL,
                                ),
                                "" | "n" => (text, CELL_NUM),
                                _ => (text, CELL_TEXT),
                            };
                            row[cell_col] = resolved;
                        }
                    }
                }
                Ok(quick_xml::events::Event::End(e)) => match e.name().as_ref() {
                    "row" => grid.push(std::mem::take(&mut row)),
                    "v" => in_v = false,
                    "is" => in_is = false,
                    _ => {}
                },
                Ok(quick_xml::events::Event::Eof) => break,
                Err(_) => break,
                _ => {}
            }
            buf.clear();
        }
    }
    let _ = sheet_name; // chosen above; only the full name list is returned
    Ok((names, grid))
}

pub struct ReadSheet;
#[async_trait]
impl Tool for ReadSheet {
    fn name(&self) -> &str {
        "read_sheet"
    }
    fn description(&self) -> &str {
        "Read a spreadsheet file (.csv, .tsv, .xlsx) from the workspace as structured rows. \
         The first row is treated as the header and rows come back as objects keyed by it \
         (pass header=false for raw arrays). XLSX numbers stay numbers; CSV cells stay text. \
         Use this instead of shelling out to python just to peek at a table. \
         `path` is required; `sheet` picks an XLSX sheet by name; `max_rows` caps returned rows (default 200)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "Spreadsheet path (.csv, .tsv, .xlsx)"),
                ("sheet", "string", "XLSX sheet name (default: first sheet)"),
                ("max_rows", "number", "Max data rows to return (default 200, max 5000)"),
                ("header", "boolean", "First row is a header (default true)"),
            ],
            &["path"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let target = resolve_safe(&path)?;
        let meta = std::fs::metadata(&target).map_err(|_| {
            ToolError::NotFound(format!("spreadsheet not found: {path}"))
        })?;
        if meta.len() > MAX_SHEET_BYTES {
            return Err(ToolError::InvalidArgs(format!(
                "file is {} bytes, over the {} MiB read_sheet cap",
                meta.len(),
                MAX_SHEET_BYTES / (1024 * 1024)
            )));
        }
        let bytes = std::fs::read(&target).map_err(ToolError::Io)?;
        let lower = path.to_lowercase();
        let max_rows = opt_u64(&args, "max_rows", DEFAULT_SHEET_ROWS).min(MAX_SHEET_ROWS) as usize;
        let use_header = opt_bool(&args, "header", true);
        // Normalize to (columns, rows of JSON cells, total_rows, sheet_names)
        let (columns, rows_json, total, sheets): (Vec<String>, Vec<Value>, usize, Vec<String>) =
            if lower.ends_with(".csv") || lower.ends_with(".tsv") {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                let delim = if lower.ends_with(".tsv") { b'\t' } else { b',' };
                let raw = parse_csv(&text, delim);
                let total = if use_header && !raw.is_empty() {
                    raw.len() - 1
                } else {
                    raw.len()
                };
                let (cols, data) = split_header(raw, use_header);
                let rows: Vec<Value> = data
                    .iter()
                    .take(max_rows)
                    .map(|r| cells_to_json(r.iter().map(|c| (c.clone(), CELL_TEXT)).collect(), &cols, use_header))
                    .collect();
                (cols, rows, total, Vec::new())
            } else if lower.ends_with(".xlsx") {
                let want = opt_str(&args, "sheet", "").to_string();
                let (names, grid) = read_xlsx(&bytes, &want)?;
                let total = if use_header && !grid.is_empty() {
                    grid.len() - 1
                } else {
                    grid.len()
                };
                // Header cells are text even when the column is numeric.
                let grid_text: Vec<Vec<(String, u8)>> = grid;
                let (cols, data) = split_header_typed(grid_text, use_header);
                let rows: Vec<Value> = data
                    .iter()
                    .take(max_rows)
                    .map(|r| cells_to_json(r.clone(), &cols, use_header))
                    .collect();
                (cols, rows, total, names)
            } else {
                return Err(ToolError::InvalidArgs(
                    "unsupported spreadsheet format — use .csv, .tsv or .xlsx".into(),
                ));
            };
        let truncated = rows_json.len() < total;
        let mut out = serde_json::json!({
            "ok": true,
            "columns": columns,
            "rows": rows_json,
            "row_count": total,
            "truncated": truncated,
        });
        if !sheets.is_empty() {
            out["sheets"] = serde_json::json!(sheets);
        }
        Ok(out)
    }
}

fn split_header(raw: Vec<Vec<String>>, use_header: bool) -> (Vec<String>, Vec<Vec<String>>) {
    if raw.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let width = raw.iter().map(|r| r.len()).max().unwrap_or(0);
    if use_header {
        let mut cols = raw[0].clone();
        cols.resize(width, String::new());
        for (i, c) in cols.iter_mut().enumerate() {
            if c.is_empty() {
                *c = format!("col_{}", i + 1);
            }
        }
        // Disambiguate duplicate headers.
        let mut seen: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        for c in cols.iter_mut() {
            let n = seen.entry(c.clone()).or_insert(0);
            *n += 1;
            if *n > 1 {
                *c = format!("{c}_{n}");
            }
        }
        (cols, raw.into_iter().skip(1).collect())
    } else {
        let cols = (1..=width).map(|i| format!("col_{i}")).collect();
        (cols, raw)
    }
}

fn split_header_typed(
    raw: Vec<Vec<(String, u8)>>,
    use_header: bool,
) -> (Vec<String>, Vec<Vec<(String, u8)>>) {
    let text: Vec<Vec<String>> = raw
        .iter()
        .map(|r| r.iter().map(|c| c.0.clone()).collect())
        .collect();
    let (cols, _) = split_header(text, use_header);
    if use_header {
        (cols, raw.into_iter().skip(1).collect())
    } else {
        (cols, raw)
    }
}

/// One row as a JSON object (header mode) or array. `(text, kind)`
/// cells become JSON numbers/booleans only when the sheet itself
/// typed them so (XLSX); CSV cells are always text. Empty cells → null.
fn cells_to_json(cells: Vec<(String, u8)>, cols: &[String], use_header: bool) -> Value {
    let cell = |c: &(String, u8)| -> Value {
        if c.0.is_empty() {
            return Value::Null;
        }
        match c.1 {
            CELL_NUM => {
                if let Ok(i) = c.0.parse::<i64>() {
                    return serde_json::json!(i);
                }
                if let Ok(f) = c.0.parse::<f64>() {
                    if f.is_finite() {
                        return serde_json::json!(f);
                    }
                }
                Value::String(c.0.clone())
            }
            CELL_BOOL => serde_json::json!(c.0 == "true"),
            _ => Value::String(c.0.clone()),
        }
    };
    if use_header {
        let mut obj = serde_json::Map::new();
        for (i, name) in cols.iter().enumerate() {
            let v = cells.get(i).map(cell).unwrap_or(Value::Null);
            obj.insert(name.clone(), v);
        }
        Value::Object(obj)
    } else {
        Value::Array(cells.iter().map(cell).collect())
    }
}

// ---------------------------------------------------------------------------
// sqlite_query — read-only SQL against a workspace database file.
//
// The connection is opened READ-ONLY at the SQLite level and the
// session runs with PRAGMA query_only, so a write statement fails in
// the engine even before the statement-readonly check below. Bots
// use this to inspect app/export databases without a sqlite3 CLI.
// ---------------------------------------------------------------------------

pub struct SqliteQuery;
#[async_trait]
impl Tool for SqliteQuery {
    fn name(&self) -> &str {
        "sqlite_query"
    }
    fn description(&self) -> &str {
        "Run a read-only SQL query against a SQLite database file in the workspace and get rows back. \
         The database is opened read-only and writes are refused by the engine — use it to inspect \
         exported/app databases, never to modify them. `path` and `query` are required; \
         `max_rows` caps returned rows (default 200, max 5000)."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[
                ("path", "string", "SQLite database file path"),
                ("query", "string", "A single read-only SQL statement (SELECT / WITH / PRAGMA / EXPLAIN)"),
                ("max_rows", "number", "Max rows to return (default 200, max 5000)"),
            ],
            &["path", "query"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = req_str(&args, "path")?;
        let query = req_str(&args, "query")?;
        let max_rows = opt_u64(&args, "max_rows", DEFAULT_SHEET_ROWS).min(MAX_SHEET_ROWS) as usize;
        let target = resolve_safe(&path)?;
        if !target.is_file() {
            return Err(ToolError::NotFound(format!("database not found: {path}")));
        }
        let conn = rusqlite::Connection::open_with_flags(
            &target,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| ToolError::Other(format!("cannot open database read-only: {e}")))?;
        conn.execute_batch("PRAGMA query_only = ON;")
            .map_err(|e| ToolError::Other(format!("query_only pragma failed: {e}")))?;
        let mut stmt = conn
            .prepare(&query)
            .map_err(|e| ToolError::InvalidArgs(format!("invalid SQL: {e}")))?;
        if !stmt.readonly() {
            return Err(ToolError::InvalidArgs(
                "only read-only statements are allowed (SELECT / WITH / PRAGMA / EXPLAIN)".into(),
            ));
        }
        let columns: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let mut rows_out: Vec<Value> = Vec::new();
        let mut total = 0usize;
        let mut rows = stmt
            .query([])
            .map_err(|e| ToolError::Other(format!("query failed: {e}")))?;
        loop {
            let row = match rows.next() {
                Ok(Some(r)) => r,
                Ok(None) => break,
                Err(e) => return Err(ToolError::Other(format!("row read failed: {e}"))),
            };
            total += 1;
            if rows_out.len() < max_rows {
                let mut cells = Vec::with_capacity(columns.len());
                for i in 0..columns.len() {
                    let v = row.get_ref(i).map_err(|e| ToolError::Other(e.to_string()))?;
                    cells.push(sqlite_value_json(v));
                }
                rows_out.push(Value::Array(cells));
            }
        }
        Ok(serde_json::json!({
            "ok": true,
            "columns": columns,
            "rows": rows_out,
            "row_count": total,
            "truncated": total > rows_out.len(),
        }))
    }
}

fn sqlite_value_json(v: rusqlite::types::ValueRef<'_>) -> Value {
    use rusqlite::types::ValueRef;
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => serde_json::json!(i),
        ValueRef::Real(f) => serde_json::json!(f),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        ValueRef::Blob(b) => {
            if b.len() <= 4096 {
                serde_json::json!({"blob_base64": base64::engine::general_purpose::STANDARD.encode(b)})
            } else {
                serde_json::json!({"blob_bytes": b.len()})
            }
        }
    }
}

// ---------------------------------------------------------------------------
// calculate — a small arithmetic evaluator. Models are unreliable at
// multi-step arithmetic and used to burn a shell call on `python3 -c`;
// this parser accepts numbers, + - * / % ^, parentheses, a fixed set
// of math functions and the constants pi/e/tau — nothing else exists
// in the grammar, so there is nothing to inject.
// ---------------------------------------------------------------------------

pub struct Calculate;
#[async_trait]
impl Tool for Calculate {
    fn name(&self) -> &str {
        "calculate"
    }
    fn description(&self) -> &str {
        "Evaluate an arithmetic expression exactly: + - * / % ^, parentheses, \
         functions sqrt/abs/floor/ceil/round/exp/ln/log10/log2/sin/cos/tan/min/max/pow, \
         constants pi, e, tau. Use for any non-trivial arithmetic instead of estimating \
         or shelling out to a calculator. `expression` is required."
    }
    fn schema(&self) -> Value {
        schema_of(
            &[("expression", "string", "Arithmetic expression, e.g. \"(1200 * 0.85) / 7\"")],
            &["expression"],
        )
    }
    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let expr = req_str(&args, "expression")?;
        let value = eval_expression(&expr)?;
        // Present integers exactly; round long binary tails the way a
        // hand calculator would (0.1 + 0.2 -> 0.3, not 0.30000000000000004).
        let value = if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
            value
        } else if value.abs() < 1e15 {
            (value * 1e12).round() / 1e12
        } else {
            value
        };
        if !value.is_finite() {
            return Err(ToolError::InvalidArgs("result is not a finite number".into()));
        }
        let rendered = if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
            serde_json::json!(value as i64)
        } else {
            serde_json::json!(value)
        };
        Ok(serde_json::json!({"ok": true, "result": rendered}))
    }
}

fn eval_expression(src: &str) -> Result<f64, ToolError> {
    let mut p = CalcParser { chars: src.chars().collect(), pos: 0 };
    let v = p.parse_expr()?;
    p.skip_ws();
    if p.pos != p.chars.len() {
        return Err(ToolError::InvalidArgs(format!(
            "unexpected trailing input at position {} in expression",
            p.pos
        )));
    }
    Ok(v)
}

struct CalcParser {
    chars: Vec<char>,
    pos: usize,
}

impl CalcParser {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }
    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.pos += 1;
        }
    }
    fn eat(&mut self, c: char) -> bool {
        self.skip_ws();
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn parse_expr(&mut self) -> Result<f64, ToolError> {
        let mut v = self.parse_term()?;
        loop {
            if self.eat('+') {
                v += self.parse_term()?;
            } else if self.eat('-') {
                v -= self.parse_term()?;
            } else {
                return Ok(v);
            }
        }
    }
    fn parse_term(&mut self) -> Result<f64, ToolError> {
        let mut v = self.parse_unary()?;
        loop {
            if self.eat('*') {
                v *= self.parse_unary()?;
            } else if self.eat('/') {
                let d = self.parse_unary()?;
                if d == 0.0 {
                    return Err(ToolError::InvalidArgs("division by zero".into()));
                }
                v /= d;
            } else if self.eat('%') {
                let d = self.parse_unary()?;
                if d == 0.0 {
                    return Err(ToolError::InvalidArgs("modulo by zero".into()));
                }
                v %= d;
            } else {
                return Ok(v);
            }
        }
    }
    fn parse_unary(&mut self) -> Result<f64, ToolError> {
        if self.eat('-') {
            Ok(-self.parse_unary()?)
        } else if self.eat('+') {
            self.parse_unary()
        } else {
            self.parse_power()
        }
    }
    fn parse_power(&mut self) -> Result<f64, ToolError> {
        let base = self.parse_primary()?;
        if self.eat('^') {
            // Right-associative; the exponent may itself be unary (2^-3).
            let exp = self.parse_unary()?;
            Ok(base.powf(exp))
        } else {
            Ok(base)
        }
    }
    fn parse_primary(&mut self) -> Result<f64, ToolError> {
        self.skip_ws();
        match self.peek() {
            Some('(') => {
                self.pos += 1;
                let v = self.parse_expr()?;
                if !self.eat(')') {
                    return Err(ToolError::InvalidArgs("missing closing parenthesis".into()));
                }
                Ok(v)
            }
            Some(c) if c.is_ascii_digit() || c == '.' => {
                let start = self.pos;
                while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '.' || c == 'e' || c == 'E' || c == '+' || c == '-') {
                    // Exponent signs belong to the number only right
                    // after an e/E; a plain +/- ends the literal.
                    let prev = if self.pos > start { self.chars[self.pos - 1] } else { '\0' };
                    let cur = self.peek().unwrap();
                    if (cur == '+' || cur == '-') && prev != 'e' && prev != 'E' {
                        break;
                    }
                    self.pos += 1;
                }
                let text: String = self.chars[start..self.pos].iter().collect();
                text.parse::<f64>().map_err(|_| {
                    ToolError::InvalidArgs(format!("invalid number '{text}'"))
                })
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                let start = self.pos;
                while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
                    self.pos += 1;
                }
                let name: String = self.chars[start..self.pos].iter().collect();
                match name.as_str() {
                    "pi" => return Ok(std::f64::consts::PI),
                    "e" => return Ok(std::f64::consts::E),
                    "tau" => return Ok(std::f64::consts::TAU),
                    _ => {}
                }
                if !self.eat('(') {
                    return Err(ToolError::InvalidArgs(format!(
                        "unknown name '{name}' (constants: pi, e, tau; otherwise a function call)"
                    )));
                }
                let mut argv = Vec::new();
                if !self.eat(')') {
                    loop {
                        argv.push(self.parse_expr()?);
                        if self.eat(',') {
                            continue;
                        }
                        if self.eat(')') {
                            break;
                        }
                        return Err(ToolError::InvalidArgs(format!(
                            "expected ',' or ')' in call to {name}"
                        )));
                    }
                }
                apply_function(&name, &argv)
            }
            other => Err(ToolError::InvalidArgs(format!(
                "unexpected character {:?} in expression",
                other.unwrap_or('\0')
            ))),
        }
    }
}

fn apply_function(name: &str, argv: &[f64]) -> Result<f64, ToolError> {
    let one = |f: fn(f64) -> f64| -> Result<f64, ToolError> {
        if argv.len() != 1 {
            return Err(ToolError::InvalidArgs(format!("{name} takes exactly 1 argument")));
        }
        Ok(f(argv[0]))
    };
    match name {
        "sqrt" => {
            if argv.len() == 1 && argv[0] < 0.0 {
                return Err(ToolError::InvalidArgs("sqrt of a negative number".into()));
            }
            one(f64::sqrt)
        }
        "abs" => one(f64::abs),
        "floor" => one(f64::floor),
        "ceil" => one(f64::ceil),
        "round" => one(f64::round),
        "exp" => one(f64::exp),
        "ln" => {
            if argv.len() == 1 && argv[0] <= 0.0 {
                return Err(ToolError::InvalidArgs("ln of a non-positive number".into()));
            }
            one(f64::ln)
        }
        "log10" => one(f64::log10),
        "log2" => one(f64::log2),
        "sin" => one(f64::sin),
        "cos" => one(f64::cos),
        "tan" => one(f64::tan),
        "pow" => {
            if argv.len() != 2 {
                return Err(ToolError::InvalidArgs("pow takes exactly 2 arguments".into()));
            }
            Ok(argv[0].powf(argv[1]))
        }
        "min" => argv
            .iter()
            .copied()
            .reduce(f64::min)
            .ok_or_else(|| ToolError::InvalidArgs("min needs at least 1 argument".into())),
        "max" => argv
            .iter()
            .copied()
            .reduce(f64::max)
            .ok_or_else(|| ToolError::InvalidArgs("max needs at least 1 argument".into())),
        _ => Err(ToolError::InvalidArgs(format!("unknown function '{name}'"))),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    async fn run<T: Tool>(tool: T, args: Value) -> Result<Value, ToolError> {
        tool.execute(args).await
    }

    #[tokio::test]
    async fn parse_valid_and_invalid() {
        let out = run(JsonParse, serde_json::json!({"text": r#"{"a": [1,2]}"#}))
            .await
            .unwrap();
        assert_eq!(out["value"]["a"][1], 2);
        let err = run(JsonParse, serde_json::json!({"text": "{bad"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[tokio::test]
    async fn query_dotted_path() {
        let data = serde_json::json!({"user": {"addresses": [{"city": "Hanoi"}]}});
        let out = run(
            JsonQuery,
            serde_json::json!({"data": data, "path": "user.addresses.0.city"}),
        )
        .await
        .unwrap();
        assert_eq!(out["value"], "Hanoi");

        // from a JSON string
        let out = run(
            JsonQuery,
            serde_json::json!({"data": r#"{"a": 1}"#, "path": "a"}),
        )
        .await
        .unwrap();
        assert_eq!(out["value"], 1);

        // missing key
        let err = run(
            JsonQuery,
            serde_json::json!({"data": {"a": 1}, "path": "b"}),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ToolError::NotFound(_)));
    }

    #[tokio::test]
    async fn base64_roundtrip() {
        let enc = run(
            Base64Encode,
            serde_json::json!({"text": "hello, dias!"}),
        )
        .await
        .unwrap();
        assert_eq!(enc["encoded"], "aGVsbG8sIGJvb20h");
        let dec = run(
            Base64Decode,
            serde_json::json!({"text": enc["encoded"]}),
        )
        .await
        .unwrap();
        assert_eq!(dec["decoded"], "hello, dias!");

        let err = run(Base64Decode, serde_json::json!({"text": "!!!"}))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidArgs(_)));
    }

    #[tokio::test]
    async fn read_sheet_csv_objects_and_quoting() {
        use crate::tools::test_support::TestRoot;
        let root = TestRoot::new();
        std::fs::write(
            root.path().join("t.csv"),
            "name,note,count\n\"Widget, Jr.\",\"said \"\"hi\"\"\",3\nGadget,,10\n",
        )
        .unwrap();
        let out = run(ReadSheet, serde_json::json!({"path": "t.csv"})).await.unwrap();
        assert_eq!(out["columns"], serde_json::json!(["name", "note", "count"]));
        assert_eq!(out["row_count"], 2);
        assert_eq!(out["rows"][0]["name"], "Widget, Jr.");
        assert_eq!(out["rows"][0]["note"], "said \"hi\"");
        // CSV cells stay text even when they look numeric.
        assert_eq!(out["rows"][0]["count"], "3");
        assert_eq!(out["rows"][1]["note"], Value::Null);
    }

    #[tokio::test]
    async fn read_sheet_xlsx_typed_cells() {
        use crate::tools::test_support::TestRoot;
        let root = TestRoot::new();
        // Build a minimal xlsx with the same zip machinery the
        // document writer uses: shared strings + one sheet.
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            use std::io::Write as _;
            zip.start_file("xl/workbook.xml", opts).unwrap();
            zip.write_all(br#"<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/></sheets></workbook>"#).unwrap();
            zip.start_file("xl/_rels/workbook.xml.rels", opts).unwrap();
            zip.write_all(br#"<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#).unwrap();
            zip.start_file("xl/sharedStrings.xml", opts).unwrap();
            zip.write_all(br#"<sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>item</t></si><si><t>apple</t></si></sst>"#).unwrap();
            zip.start_file("xl/worksheets/sheet1.xml", opts).unwrap();
            zip.write_all(br#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row><row r="2"><c r="A2"><v>42</v></c><c r="B2" t="b"><v>1</v></c></row></sheetData></worksheet>"#).unwrap();
            zip.finish().unwrap();
        }
        std::fs::write(root.path().join("t.xlsx"), &buf).unwrap();
        let out = run(ReadSheet, serde_json::json!({"path": "t.xlsx"})).await.unwrap();
        assert_eq!(out["sheets"], serde_json::json!(["Data"]));
        assert_eq!(out["rows"][0]["item"], 42);
        assert_eq!(out["rows"][0]["apple"], true);
    }

    #[tokio::test]
    async fn sqlite_query_reads_and_refuses_writes() {
        use crate::tools::test_support::TestRoot;
        let root = TestRoot::new();
        let db_path = root.path().join("t.db");
        {
            let conn = rusqlite::Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE items (id INTEGER, name TEXT); INSERT INTO items VALUES (1, 'one'), (2, 'two');",
            )
            .unwrap();
        }
        let out = run(
            SqliteQuery,
            serde_json::json!({"path": "t.db", "query": "SELECT id, name FROM items ORDER BY id"}),
        )
        .await
        .unwrap();
        assert_eq!(out["columns"], serde_json::json!(["id", "name"]));
        assert_eq!(out["rows"][1][1], "two");
        assert_eq!(out["row_count"], 2);
        let err = run(
            SqliteQuery,
            serde_json::json!({"path": "t.db", "query": "DELETE FROM items"}),
        )
        .await
        .unwrap_err();
        assert!(format!("{err}").contains("read-only"));
        // The refused write really did not happen.
        let out = run(
            SqliteQuery,
            serde_json::json!({"path": "t.db", "query": "SELECT COUNT(*) AS n FROM items"}),
        )
        .await
        .unwrap();
        assert_eq!(out["rows"][0][0], 2);
    }

    #[tokio::test]
    async fn calculate_evaluates_and_rejects() {
        let out = run(Calculate, serde_json::json!({"expression": "(1200 * 0.85) / 7"}))
            .await
            .unwrap();
        assert_eq!(out["result"], 145.714285714286);
        let out = run(Calculate, serde_json::json!({"expression": "2^3^2 + max(1, 9, 4)"}))
            .await
            .unwrap();
        assert_eq!(out["result"], 521);
        let out = run(Calculate, serde_json::json!({"expression": "0.1 + 0.2"}))
            .await
            .unwrap();
        assert_eq!(out["result"], 0.3);
        let out = run(Calculate, serde_json::json!({"expression": "sqrt(144) + pi - pi"}))
            .await
            .unwrap();
        assert_eq!(out["result"], 12);
        for bad in ["1/0", "foo(1)", "1 +", "2 ** 3", "sqrt(-1)", ""] {
            assert!(
                run(Calculate, serde_json::json!({"expression": bad})).await.is_err(),
                "expression {bad:?} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn hashes_match_known_vectors() {
        let out = run(HashSha256, serde_json::json!({"text": "abc"}))
            .await
            .unwrap();
        assert_eq!(
            out["hex"],
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let out = run(HashMd5, serde_json::json!({"text": "abc"}))
            .await
            .unwrap();
        assert_eq!(out["hex"], "900150983cd24fb0d6963f7d28e17f72");
    }
}
