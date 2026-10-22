//! Document generation tools — `create_docx`, `create_xlsx`, `create_pdf`.
//!
//! The knowledge base can *read* DOCX and PDF; these tools close the
//! loop by producing documents from structured arguments.
//!
//! * DOCX / XLSX are hand-built OOXML packages (a zip of XML parts,
//!   written with the `zip` crate already used to read DOCX). XML is
//!   UTF-8 end to end, so Vietnamese — and any other script — works.
//! * PDF is written with `lopdf`. Latin-only text uses the standard
//!   Type1 fonts (Helvetica / Helvetica-Bold, WinAnsi-encoded) and
//!   stays tiny. Text outside the WinAnsi repertoire (Vietnamese,
//!   CJK, …) switches to an embedded-TrueType path: a TTF found on
//!   the machine (see [`discover_pdf_fonts`] for the search order —
//!   the repo bundles no font) is embedded as a CID font with a
//!   ToUnicode map, so the text renders AND extracts as real Unicode.
//!   When no embeddable font exists, non-WinAnsi text is REJECTED
//!   with a clear error naming the remedy before a single byte is
//!   written — never emitted as mojibake. `create_docx` remains the
//!   always-available full-Unicode path.
//!
//! Every output path goes through the filesystem tools'
//! [`resolve_safe`] guard, and every document is fully built in memory
//! before the file is touched, so a rejected call leaves no partial
//! file behind.

use std::io::{Cursor, Write as _};

use async_trait::async_trait;
use serde_json::Value;

use super::fs::resolve_safe;
use super::{Tool, ToolError};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Escape XML text content (`&`, `<`, `>`).
fn xml_escape_text(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Escape an XML attribute value (text escapes plus both quote kinds).
fn xml_escape_attr(s: &str) -> String {
    xml_escape_text(s)
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Pack `(name, bytes)` parts into a zip archive (the container format
/// behind both DOCX and XLSX).
fn zip_package(parts: &[(&str, &[u8])]) -> Result<Vec<u8>, ToolError> {
    let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in parts {
        zw.start_file(name, opts)
            .map_err(|e| ToolError::Other(format!("zip: cannot start part '{name}': {e}")))?;
        zw.write_all(data).map_err(ToolError::Io)?;
    }
    let cursor = zw
        .finish()
        .map_err(|e| ToolError::Other(format!("zip: cannot finish archive: {e}")))?;
    Ok(cursor.into_inner())
}

/// Write a fully-built document to `path_arg` under the tool root and
/// report `{path, bytes}`.
fn write_document(path_arg: &str, bytes: Vec<u8>) -> Result<Value, ToolError> {
    let target = resolve_safe(path_arg)?;
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(ToolError::Io)?;
    }
    std::fs::write(&target, &bytes).map_err(ToolError::Io)?;
    Ok(serde_json::json!({
        "ok": true,
        "path": target.to_string_lossy(),
        "bytes": bytes.len(),
    }))
}

fn opt_title(args: &Value) -> Option<String> {
    args.get("title")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|t| !t.trim().is_empty())
}

// ---------------------------------------------------------------------------
// create_docx
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum BlockKind {
    Paragraph,
    Heading1,
    Heading2,
    Bullet,
}

struct Block {
    kind: BlockKind,
    text: String,
}

fn parse_docx_blocks(args: &Value) -> Result<Vec<Block>, ToolError> {
    let arr = args
        .get("blocks")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::InvalidArgs("missing required array argument 'blocks'".into()))?;
    let mut blocks = Vec::with_capacity(arr.len());
    for (i, b) in arr.iter().enumerate() {
        let ty = b.get("type").and_then(Value::as_str).ok_or_else(|| {
            ToolError::InvalidArgs(format!("blocks[{i}]: missing required string field 'type'"))
        })?;
        let text = b.get("text").and_then(Value::as_str).ok_or_else(|| {
            ToolError::InvalidArgs(format!("blocks[{i}]: missing required string field 'text'"))
        })?;
        let kind = match ty {
            "paragraph" => BlockKind::Paragraph,
            "heading1" => BlockKind::Heading1,
            "heading2" => BlockKind::Heading2,
            "bullet" => BlockKind::Bullet,
            other => {
                return Err(ToolError::InvalidArgs(format!(
                    "blocks[{i}]: unknown type '{other}' \
                     (expected paragraph|heading1|heading2|bullet)"
                )))
            }
        };
        blocks.push(Block {
            kind,
            text: text.to_string(),
        });
    }
    Ok(blocks)
}

fn docx_paragraph_xml(kind: BlockKind, text: &str) -> String {
    let run = format!(
        "<w:r><w:t xml:space=\"preserve\">{}</w:t></w:r>",
        xml_escape_text(text)
    );
    match kind {
        BlockKind::Paragraph => format!("<w:p>{run}</w:p>"),
        BlockKind::Heading1 => format!(
            "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr>{run}</w:p>"
        ),
        BlockKind::Heading2 => format!(
            "<w:p><w:pPr><w:pStyle w:val=\"Heading2\"/></w:pPr>{run}</w:p>"
        ),
        BlockKind::Bullet => format!(
            "<w:p><w:pPr><w:pStyle w:val=\"ListBullet\"/>\
             <w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"1\"/></w:numPr></w:pPr>{run}</w:p>"
        ),
    }
}

const DOCX_CONTENT_TYPES: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
    "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
    "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>",
    "<Default Extension=\"xml\" ContentType=\"application/xml\"/>",
    "<Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/>",
    "<Override PartName=\"/word/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml\"/>",
    "<Override PartName=\"/word/numbering.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml\"/>",
    "</Types>",
);

const DOCX_ROOT_RELS: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
    "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"word/document.xml\"/>",
    "</Relationships>",
);

const DOCX_DOCUMENT_RELS: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
    "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering\" Target=\"numbering.xml\"/>",
    "</Relationships>",
);

const DOCX_STYLES: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
    "<w:styles xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">",
    "<w:docDefaults>",
    "<w:rPrDefault><w:rPr>",
    "<w:rFonts w:ascii=\"Calibri\" w:hAnsi=\"Calibri\" w:eastAsia=\"Calibri\" w:cs=\"Calibri\"/>",
    "<w:sz w:val=\"22\"/><w:szCs w:val=\"22\"/>",
    "</w:rPr></w:rPrDefault>",
    "<w:pPrDefault><w:pPr><w:spacing w:after=\"120\" w:line=\"276\" w:lineRule=\"auto\"/></w:pPr></w:pPrDefault>",
    "</w:docDefaults>",
    "<w:style w:type=\"paragraph\" w:default=\"1\" w:styleId=\"Normal\">",
    "<w:name w:val=\"Normal\"/><w:qFormat/>",
    "</w:style>",
    "<w:style w:type=\"paragraph\" w:styleId=\"Heading1\">",
    "<w:name w:val=\"heading 1\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>",
    "<w:pPr><w:keepNext/><w:keepLines/><w:spacing w:before=\"480\" w:after=\"240\"/><w:outlineLevel w:val=\"0\"/></w:pPr>",
    "<w:rPr><w:b/><w:sz w:val=\"32\"/><w:szCs w:val=\"32\"/></w:rPr>",
    "</w:style>",
    "<w:style w:type=\"paragraph\" w:styleId=\"Heading2\">",
    "<w:name w:val=\"heading 2\"/><w:basedOn w:val=\"Normal\"/><w:next w:val=\"Normal\"/><w:qFormat/>",
    "<w:pPr><w:keepNext/><w:keepLines/><w:spacing w:before=\"400\" w:after=\"200\"/><w:outlineLevel w:val=\"1\"/></w:pPr>",
    "<w:rPr><w:b/><w:sz w:val=\"28\"/><w:szCs w:val=\"28\"/></w:rPr>",
    "</w:style>",
    "<w:style w:type=\"paragraph\" w:styleId=\"ListBullet\">",
    "<w:name w:val=\"List Bullet\"/><w:basedOn w:val=\"Normal\"/><w:qFormat/>",
    "<w:pPr><w:numPr><w:ilvl w:val=\"0\"/><w:numId w:val=\"1\"/></w:numPr>",
    "<w:ind w:left=\"720\" w:hanging=\"360\"/></w:pPr>",
    "</w:style>",
    "</w:styles>",
);

const DOCX_NUMBERING: &str = concat!(
    "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
    "<w:numbering xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">",
    "<w:abstractNum w:abstractNumId=\"0\">",
    "<w:lvl w:ilvl=\"0\">",
    "<w:start w:val=\"1\"/><w:numFmt w:val=\"bullet\"/><w:lvlText w:val=\"•\"/>",
    "<w:lvlJc w:val=\"left\"/>",
    "<w:pPr><w:ind w:left=\"720\" w:hanging=\"360\"/></w:pPr>",
    "</w:lvl>",
    "</w:abstractNum>",
    "<w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num>",
    "</w:numbering>",
);

fn build_docx(title: Option<&str>, blocks: &[Block]) -> Result<Vec<u8>, ToolError> {
    let mut body = String::new();
    if let Some(t) = title {
        body.push_str(&docx_paragraph_xml(BlockKind::Heading1, t));
    }
    for b in blocks {
        body.push_str(&docx_paragraph_xml(b.kind, &b.text));
    }
    let document = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\">\
         <w:body>{body}\
         <w:sectPr><w:pgSz w:w=\"11906\" w:h=\"16838\"/>\
         <w:pgMar w:top=\"1440\" w:right=\"1440\" w:bottom=\"1440\" w:left=\"1440\" \
         w:header=\"720\" w:footer=\"720\" w:gutter=\"0\"/></w:sectPr>\
         </w:body></w:document>"
    );
    zip_package(&[
        ("[Content_Types].xml", DOCX_CONTENT_TYPES.as_bytes()),
        ("_rels/.rels", DOCX_ROOT_RELS.as_bytes()),
        ("word/document.xml", document.as_bytes()),
        ("word/styles.xml", DOCX_STYLES.as_bytes()),
        ("word/numbering.xml", DOCX_NUMBERING.as_bytes()),
        ("word/_rels/document.xml.rels", DOCX_DOCUMENT_RELS.as_bytes()),
    ])
}

pub struct CreateDocx;

#[async_trait]
impl Tool for CreateDocx {
    fn name(&self) -> &str {
        "create_docx"
    }

    fn description(&self) -> &str {
        "Create a Word document (.docx) from structured blocks: each block is \
         {type: paragraph|heading1|heading2|bullet, text}. An optional title \
         becomes the first heading. Full Unicode (Vietnamese included). \
         Returns {path, bytes}."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Output path, relative to the working directory (e.g. \"reports/bao-cao.docx\")"
                },
                "title": {
                    "type": "string",
                    "description": "Optional document title, rendered as the first Heading 1"
                },
                "blocks": {
                    "type": "array",
                    "description": "Document body blocks, in order",
                    "items": {
                        "type": "object",
                        "properties": {
                            "type": {
                                "type": "string",
                                "enum": ["paragraph", "heading1", "heading2", "bullet"],
                                "description": "Block kind"
                            },
                            "text": {
                                "type": "string",
                                "description": "Block text (plain text; markup is escaped)"
                            }
                        },
                        "required": ["type", "text"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["path", "blocks"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = super::req_str(&args, "path")?;
        let blocks = parse_docx_blocks(&args)?;
        let bytes = build_docx(opt_title(&args).as_deref(), &blocks)?;
        write_document(&path, bytes)
    }
}

// ---------------------------------------------------------------------------
// create_xlsx
// ---------------------------------------------------------------------------

struct SheetIn {
    name: String,
    rows: Vec<Vec<Value>>,
}

/// Excel sheet-name rules: max 31 chars, none of `[ ] : * ? / \`, no
/// leading/trailing apostrophe, non-empty, unique (case-insensitively).
/// Invalid characters become `_`; duplicates gain a `_2`, `_3`… suffix.
fn sanitize_sheet_name(raw: &str, used: &mut Vec<String>) -> String {
    let replaced: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let mut name: String = replaced.trim().trim_matches('\'').trim().to_string();
    if name.is_empty() {
        name = "Sheet".to_string();
    }
    name = name.chars().take(31).collect();
    let base = name.clone();
    let mut n = 2;
    while used.iter().any(|u| u.to_lowercase() == name.to_lowercase()) {
        let suffix = format!("_{n}");
        let keep = 31usize.saturating_sub(suffix.len());
        name = format!("{}{}", base.chars().take(keep).collect::<String>(), suffix);
        n += 1;
    }
    used.push(name.clone());
    name
}

fn parse_xlsx_sheets(args: &Value) -> Result<Vec<SheetIn>, ToolError> {
    let arr = args
        .get("sheets")
        .and_then(Value::as_array)
        .ok_or_else(|| ToolError::InvalidArgs("missing required array argument 'sheets'".into()))?;
    if arr.is_empty() {
        return Err(ToolError::InvalidArgs(
            "'sheets' must contain at least one sheet".into(),
        ));
    }
    let mut used_names: Vec<String> = Vec::new();
    let mut sheets = Vec::with_capacity(arr.len());
    for (i, s) in arr.iter().enumerate() {
        let raw_name = s
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("Sheet{}", i + 1));
        let name = sanitize_sheet_name(&raw_name, &mut used_names);
        let rows_arr = s.get("rows").and_then(Value::as_array).ok_or_else(|| {
            ToolError::InvalidArgs(format!("sheets[{i}]: missing required array field 'rows'"))
        })?;
        let mut rows = Vec::with_capacity(rows_arr.len());
        for (r, row) in rows_arr.iter().enumerate() {
            let cells = row.as_array().ok_or_else(|| {
                ToolError::InvalidArgs(format!("sheets[{i}].rows[{r}]: each row must be an array"))
            })?;
            rows.push(cells.clone());
        }
        sheets.push(SheetIn { name, rows });
    }
    Ok(sheets)
}

/// Spreadsheet column reference for a 0-based index: 0 → A, 26 → AA.
fn col_ref(mut idx: usize) -> String {
    let mut out = Vec::new();
    loop {
        out.push((b'A' + (idx % 26) as u8) as char);
        idx = idx / 26;
        if idx == 0 {
            break;
        }
        idx -= 1;
    }
    out.iter().rev().collect()
}

fn xlsx_cell_xml(
    sheet: usize,
    row: usize,
    col: usize,
    cell: &Value,
) -> Result<Option<String>, ToolError> {
    let cell_ref = format!("{}{}", col_ref(col), row + 1);
    match cell {
        Value::Null => Ok(None),
        Value::Bool(b) => Ok(Some(format!(
            "<c r=\"{cell_ref}\" t=\"b\"><v>{}</v></c>",
            if *b { 1 } else { 0 }
        ))),
        Value::Number(n) => {
            let v = if let Some(i) = n.as_i64() {
                i.to_string()
            } else if let Some(u) = n.as_u64() {
                u.to_string()
            } else {
                let f = n.as_f64().unwrap_or(0.0);
                if !f.is_finite() {
                    return Err(ToolError::InvalidArgs(format!(
                        "sheets[{sheet}].rows[{row}][{col}]: non-finite numbers cannot be stored in xlsx"
                    )));
                }
                format!("{f}")
            };
            Ok(Some(format!("<c r=\"{cell_ref}\"><v>{v}</v></c>")))
        }
        Value::String(s) => Ok(Some(format!(
            "<c r=\"{cell_ref}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">{}</t></is></c>",
            xml_escape_text(s)
        ))),
        _ => Err(ToolError::InvalidArgs(format!(
            "sheets[{sheet}].rows[{row}][{col}]: unsupported cell type \
             (use a string, number, boolean or null)"
        ))),
    }
}

fn xlsx_sheet_xml(sheet_idx: usize, sheet: &SheetIn) -> Result<String, ToolError> {
    let mut rows_xml = String::new();
    for (r, row) in sheet.rows.iter().enumerate() {
        rows_xml.push_str(&format!("<row r=\"{}\">", r + 1));
        for (c, cell) in row.iter().enumerate() {
            if let Some(x) = xlsx_cell_xml(sheet_idx, r, c, cell)? {
                rows_xml.push_str(&x);
            }
        }
        rows_xml.push_str("</row>");
    }
    Ok(format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">\
         <sheetData>{rows_xml}</sheetData></worksheet>"
    ))
}

fn build_xlsx(sheets: &[SheetIn]) -> Result<Vec<u8>, ToolError> {
    let mut content_types = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
        "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\">",
        "<Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/>",
        "<Default Extension=\"xml\" ContentType=\"application/xml\"/>",
        "<Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/>",
    ));
    for i in 0..sheets.len() {
        content_types.push_str(&format!(
            "<Override PartName=\"/xl/worksheets/sheet{}.xml\" \
             ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>",
            i + 1
        ));
    }
    content_types.push_str("</Types>");

    let root_rels = concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
        "<Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/>",
        "</Relationships>",
    );

    let mut workbook_rels = String::from(concat!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>",
        "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">",
    ));
    let mut sheet_tags = String::new();
    for (i, s) in sheets.iter().enumerate() {
        workbook_rels.push_str(&format!(
            "<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{}.xml\"/>",
            i + 1,
            i + 1
        ));
        sheet_tags.push_str(&format!(
            "<sheet name=\"{}\" sheetId=\"{}\" r:id=\"rId{}\"/>",
            xml_escape_attr(&s.name),
            i + 1,
            i + 1
        ));
    }
    workbook_rels.push_str("</Relationships>");
    let workbook = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\
         <workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" \
         xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">\
         <sheets>{sheet_tags}</sheets></workbook>"
    );

    let mut sheet_xmls: Vec<String> = Vec::with_capacity(sheets.len());
    for (i, s) in sheets.iter().enumerate() {
        sheet_xmls.push(xlsx_sheet_xml(i, s)?);
    }

    let mut parts: Vec<(&str, &[u8])> = vec![
        ("[Content_Types].xml", content_types.as_bytes()),
        ("_rels/.rels", root_rels.as_bytes()),
        ("xl/workbook.xml", workbook.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
    ];
    let names: Vec<String> = (0..sheets.len())
        .map(|i| format!("xl/worksheets/sheet{}.xml", i + 1))
        .collect();
    for (name, xml) in names.iter().zip(sheet_xmls.iter()) {
        parts.push((name.as_str(), xml.as_bytes()));
    }
    zip_package(&parts)
}

pub struct CreateXlsx;

#[async_trait]
impl Tool for CreateXlsx {
    fn name(&self) -> &str {
        "create_xlsx"
    }

    fn description(&self) -> &str {
        "Create an Excel workbook (.xlsx) from sheets: [{name, rows: [[cell, ...], ...]}]. \
         Cells may be strings (stored as text — leading zeros are preserved, e.g. \"00123\"), \
         JSON numbers (stored as numeric cells), booleans, or null (empty). Sheet names are \
         sanitized to Excel's rules. Returns {path, bytes}."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Output path, relative to the working directory (e.g. \"reports/du-lieu.xlsx\")"
                },
                "sheets": {
                    "type": "array",
                    "description": "Workbook sheets, in order (at least one)",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {
                                "type": "string",
                                "description": "Sheet name (sanitized to Excel's rules: max 31 chars, no []:*?/\\ characters)"
                            },
                            "rows": {
                                "type": "array",
                                "description": "Rows; each row is an array of cells (string | number | boolean | null)",
                                // Gemini's schema dialect requires `items` on
                                // EVERY array: a bare `{ "type": "array" }` cell
                                // schema made the whole GenerateContent request
                                // fail HTTP 400 ("...items.items: missing
                                // field"), killing any turn that carried this
                                // tool. Cells stay untyped (`items: {}`) — their
                                // types are validated by parse_xlsx_sheets.
                                "items": { "type": "array", "items": {} }
                            }
                        },
                        "required": ["rows"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["path", "sheets"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = super::req_str(&args, "path")?;
        let sheets = parse_xlsx_sheets(&args)?;
        let bytes = build_xlsx(&sheets)?;
        write_document(&path, bytes)
    }
}

// ---------------------------------------------------------------------------
// create_pdf (lopdf; Type1/WinAnsi for Latin text, embedded TTF for
// full Unicode)
// ---------------------------------------------------------------------------

/// A4 geometry (points) and body/title metrics.
const PDF_PAGE_W: i64 = 595;
const PDF_PAGE_H: i64 = 842;
const PDF_MARGIN: i64 = 56;
const PDF_BODY_SIZE: i64 = 11;
const PDF_BODY_LEADING: i64 = 15;
const PDF_BODY_MAX_CHARS: usize = 88; // ~11pt Helvetica across 483pt of measure
const PDF_TITLE_SIZE: i64 = 16;
const PDF_TITLE_LEADING: i64 = 24;
const PDF_TITLE_MAX_CHARS: usize = 60;
const PDF_PARA_GAP: i64 = 7;

/// Map a character to its WinAnsi (CP1252) byte, or `None` when the
/// character is not representable in WinAnsiEncoding.
fn winansi_byte(c: char) -> Option<u8> {
    match c {
        '\u{20}'..='\u{7e}' => Some(c as u8),
        '\u{a0}'..='\u{ff}' => Some(c as u8),
        '€' => Some(0x80),
        '‚' => Some(0x82),
        'ƒ' => Some(0x83),
        '„' => Some(0x84),
        '…' => Some(0x85),
        '†' => Some(0x86),
        '‡' => Some(0x87),
        'ˆ' => Some(0x88),
        '‰' => Some(0x89),
        'Š' => Some(0x8a),
        '‹' => Some(0x8b),
        'Œ' => Some(0x8c),
        'Ž' => Some(0x8e),
        '\u{2018}' => Some(0x91),
        '\u{2019}' => Some(0x92),
        '\u{201c}' => Some(0x93),
        '\u{201d}' => Some(0x94),
        '•' => Some(0x95),
        '–' => Some(0x96),
        '—' => Some(0x97),
        '\u{2dc}' => Some(0x98),
        '™' => Some(0x99),
        'š' => Some(0x9a),
        '›' => Some(0x9b),
        'œ' => Some(0x9c),
        'ž' => Some(0x9e),
        'Ÿ' => Some(0x9f),
        _ => None,
    }
}

/// Collect the distinct characters of `text` that WinAnsi cannot
/// represent (tabs are expanded to spaces by the caller beforehand;
/// `\n` is a line break, not a glyph, and never reaches this check).
fn winansi_offenders(text: &str, out: &mut Vec<char>) {
    for c in text.chars() {
        if c == '\n' || c == '\r' || c == '\t' {
            continue;
        }
        if winansi_byte(c).is_none() && !out.contains(&c) && out.len() < 8 {
            out.push(c);
        }
    }
}

/// Encode text already cleared by [`winansi_offenders`]. Unchecked
/// characters degrade to `?` — unreachable through `execute`, which
/// validates first, and kept obvious rather than silent mojibake.
fn winansi_encode(text: &str) -> Vec<u8> {
    text.chars()
        .map(|c| winansi_byte(c).unwrap_or(b'?'))
        .collect()
}

fn format_offenders(offenders: &[char]) -> String {
    offenders
        .iter()
        .map(|c| format!("'{c}' (U+{:04X})", *c as u32))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Non-WinAnsi text was requested but no embeddable TrueType font
/// could be found anywhere in the discovery order. The error names
/// the remedy instead of emitting mojibake.
fn pdf_no_font_error(offenders: &[char]) -> ToolError {
    ToolError::Encoding(format!(
        "create_pdf cannot render these characters without an embedded font: {}. \
         No usable TrueType font was found (searched: the BOOM_PDF_FONT environment variable, \
         $BOOM_HOME/fonts/*.ttf, and the system font directories). \
         To enable full-Unicode PDFs, set BOOM_PDF_FONT to a .ttf file or copy one into \
         $BOOM_HOME/fonts/ — or use create_docx, which is always full-Unicode.",
        format_offenders(offenders)
    ))
}

/// A font was found and embedded, but it has no glyph for some of
/// the requested characters. Rendering them as .notdef boxes would
/// be silent corruption, so the call fails and names the gaps.
fn pdf_coverage_error(font: &PdfFont, missing: &[char]) -> ToolError {
    ToolError::Encoding(format!(
        "create_pdf: the font '{}' ({}) has no glyph for: {}. \
         Point BOOM_PDF_FONT at a fuller font, or use create_docx for full-Unicode documents.",
        font.name,
        font.path.display(),
        format_offenders(missing)
    ))
}

// ---------------------------------------------------------------------------
// Embedded TrueType fonts for full-Unicode PDFs
//
// The repo bundles no font (deliberately — a bundled TTF would add
// megabytes to every checkout for a niche path). When a document
// needs characters WinAnsi cannot represent, create_pdf looks for a
// TrueType font already on the machine, in this order:
//
//   1. $BOOM_PDF_FONT — an explicit path (also the test hook). When
//      set it is AUTHORITATIVE: no other location is consulted, and
//      a file that exists but is not a usable TTF is an error, not a
//      silent fall-through.
//   2. $BOOM_HOME/fonts/*.ttf — fonts the user dropped in (first in
//      file-name order that parses).
//   3. System fonts: DejaVu Sans / Liberation Sans / Noto Sans on
//      Linux, Arial on Windows, Arial from the Supplemental folder
//      on macOS (macOS Helvetica ships only as a .ttc collection,
//      which cannot be embedded directly and is never accepted).
//
// The chosen font is embedded whole (no subsetting — see the size
// note on `add_cid_font`) as a Type0/CIDFontType2 font with
// Identity-H encoding (CID == glyph id) and a ToUnicode CMap, so the
// text both renders and extracts as the original Unicode.
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};

/// Env var naming an explicit TTF file for the embedded-font path.
/// Highest discovery priority; also how users with no system fonts
/// (or a preferred typeface) opt in.
const PDF_FONT_ENV: &str = "BOOM_PDF_FONT";

/// Sanity cap on a font file read from disk (real TTFs are ≤ ~25 MB;
/// this only trips on a pathological file, and failing honestly beats
/// embedding garbage).
const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;

// --- minimal TrueType reader (cmap / head / hhea / hmtx / name) ---

fn be_u16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2)
        .map(|s| u16::from_be_bytes([s[0], s[1]]))
}

fn be_i16(b: &[u8], off: usize) -> Option<i16> {
    be_u16(b, off).map(|v| v as i16)
}

fn be_u32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

/// Character → glyph-id mapping from a font's `cmap` table. Only the
/// two formats that matter are kept: 4 (BMP segment mapping) and 12
/// (segmented coverage, covers the astral planes).
enum Cmap {
    /// Raw format-4 subtable bytes (the lookup needs the glyph array
    /// addressed relative to the range-offset words, so the subtable
    /// is kept whole).
    Fmt4(Vec<u8>),
    /// Format-12 groups: (first char, last char, first glyph id).
    Fmt12(Vec<(u32, u32, u32)>),
}

impl Cmap {
    fn glyph_id(&self, c: char) -> Option<u16> {
        let cp = c as u32;
        match self {
            Cmap::Fmt4(t) => {
                if cp > 0xFFFF {
                    return None;
                }
                let cp = cp as u16;
                let seg_count = be_u16(t, 6)? / 2;
                let end_off = 14usize;
                // +2 skips the reservedPad word between the endCode
                // and startCode arrays — without it every array is
                // read one word early and lookups return plausible-
                // looking but wrong glyph ids (verified against
                // DejaVu: 'A' must be glyph 36, not 65).
                let start_off = end_off + 2 * seg_count as usize + 2;
                let delta_off = start_off + 2 * seg_count as usize;
                let range_off = delta_off + 2 * seg_count as usize;
                for i in 0..seg_count as usize {
                    let end = be_u16(t, end_off + 2 * i)?;
                    if cp > end {
                        continue;
                    }
                    let start = be_u16(t, start_off + 2 * i)?;
                    if cp < start {
                        return None;
                    }
                    let delta = be_i16(t, delta_off + 2 * i)? as i32;
                    let ro_pos = range_off + 2 * i;
                    let ro = be_u16(t, ro_pos)?;
                    let gid = if ro == 0 {
                        (cp as i32 + delta) & 0xFFFF
                    } else {
                        let glyph_pos = ro_pos + ro as usize + 2 * (cp - start) as usize;
                        let g = be_u16(t, glyph_pos)?;
                        if g == 0 {
                            0
                        } else {
                            (g as i32 + delta) & 0xFFFF
                        }
                    };
                    return u16::try_from(gid).ok().filter(|g| *g != 0);
                }
                None
            }
            Cmap::Fmt12(groups) => {
                let idx = groups.partition_point(|(start, _, _)| *start <= cp);
                if idx == 0 {
                    return None;
                }
                let (start, end, base) = groups[idx - 1];
                if cp > end {
                    return None;
                }
                let gid = base.checked_add(cp - start)?;
                u16::try_from(gid).ok().filter(|g| *g != 0)
            }
        }
    }
}

/// Pick and parse the best `cmap` subtable: format 12 on a Unicode
/// platform wins (full repertoire), then the classic (3,1) format 4.
fn parse_cmap(table: &[u8]) -> Option<Cmap> {
    let num = be_u16(table, 2)? as usize;
    // (preference, subtable offset) — lower preference value wins.
    let mut best: Option<(u8, usize)> = None;
    for i in 0..num {
        let rec = 4 + i * 8;
        let platform = be_u16(table, rec)?;
        let encoding = be_u16(table, rec + 2)?;
        let off = be_u32(table, rec + 4)? as usize;
        let format = be_u16(table, off)?;
        let pref = match (platform, encoding, format) {
            (3, 10, 12) | (0, 4, 12) | (0, 6, 12) => 0,
            (_, _, 12) => 1,
            (3, 1, 4) | (0, 3, 4) => 2,
            (_, _, 4) => 3,
            _ => continue,
        };
        if best.as_ref().is_none_or(|(p, _)| pref < *p) {
            best = Some((pref, off));
        }
    }
    let (_, off) = best?;
    let sub = table.get(off..)?;
    match be_u16(sub, 0)? {
        12 => {
            let n_groups = be_u32(sub, 12)? as usize;
            let mut groups = Vec::with_capacity(n_groups);
            for i in 0..n_groups {
                let g = 16 + i * 12;
                groups.push((
                    be_u32(sub, g)?,
                    be_u32(sub, g + 4)?,
                    be_u32(sub, g + 8)?,
                ));
            }
            Some(Cmap::Fmt12(groups))
        }
        4 => {
            let len = be_u16(sub, 2)? as usize;
            let take = len.min(sub.len());
            if take < 14 {
                return None;
            }
            Some(Cmap::Fmt4(sub[..take].to_vec()))
        }
        _ => None,
    }
}

/// PostScript name (name id 6), sanitized to PDF-name-safe ASCII.
/// Falls back to a generic name — viewers key nothing vital off it.
fn parse_ps_name(table: &[u8]) -> String {
    let count = be_u16(table, 2).unwrap_or(0) as usize;
    let storage = be_u16(table, 4).unwrap_or(0) as usize;
    // (preference, decoded) — prefer Windows/Unicode records.
    let mut best: Option<(u8, String)> = None;
    for i in 0..count {
        let rec = 6 + i * 12;
        let Some(platform) = be_u16(table, rec) else {
            continue;
        };
        let Some(name_id) = be_u16(table, rec + 6) else {
            continue;
        };
        if name_id != 6 {
            continue;
        }
        let (len, off) = match (be_u16(table, rec + 8), be_u16(table, rec + 10)) {
            (Some(l), Some(o)) => (l as usize, o as usize),
            _ => continue,
        };
        let Some(raw) = table.get(storage + off..storage + off + len) else {
            continue;
        };
        let (pref, text) = match platform {
            3 | 0 => {
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|p| u16::from_be_bytes([p[0], p[1]]))
                    .collect();
                (0u8, String::from_utf16_lossy(&units))
            }
            1 => (1u8, raw.iter().map(|b| *b as char).collect()),
            _ => continue,
        };
        if best.as_ref().is_none_or(|(p, _)| pref < *p) {
            best = Some((pref, text));
        }
    }
    let raw = best.map(|(_, t)| t).unwrap_or_default();
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let clean = clean.trim_matches('-');
    if clean.is_empty() {
        "BoomFont".to_string()
    } else {
        clean.to_string()
    }
}

/// The parsed pieces of a TrueType font that PDF embedding needs.
struct ParsedFont {
    ps_name: String,
    units_per_em: u16,
    num_glyphs: u16,
    bbox: [i16; 4],
    ascent: i16,
    descent: i16,
    cap_height: i16,
    /// Horizontal advance per glyph id, in font units.
    advances: Vec<u16>,
    cmap: Cmap,
}

impl ParsedFont {
    fn glyph_id(&self, c: char) -> Option<u16> {
        self.cmap.glyph_id(c).filter(|g| *g < self.num_glyphs)
    }

    fn advance(&self, gid: u16) -> u16 {
        self.advances
            .get(gid as usize)
            .copied()
            .unwrap_or(self.units_per_em / 2)
    }

    /// Advance rescaled to the PDF 1000-unit em.
    fn width_1000(&self, gid: u16) -> i64 {
        (self.advance(gid) as i64 * 1000) / self.units_per_em.max(1) as i64
    }

    /// Rendered width of `s` at `size` points.
    fn text_width(&self, s: &str, size: i64) -> i64 {
        let units: i64 = s
            .chars()
            .map(|c| {
                self.glyph_id(c)
                    .map(|g| self.advance(g) as i64)
                    .unwrap_or(0)
            })
            .sum();
        units * size / self.units_per_em.max(1) as i64
    }
}

/// Parse the tables PDF embedding needs out of a raw TTF. `None` for
/// anything that is not a plain TrueType font — in particular `ttcf`
/// (TrueType Collections, e.g. macOS Helvetica) and CFF-flavored
/// OpenType ('OTTO') are rejected here, per the embed-as-File2 design.
fn parse_ttf(bytes: &[u8]) -> Option<ParsedFont> {
    match be_u32(bytes, 0)? {
        0x0001_0000 | 0x7472_7565 => {} // TrueType outlines ('true' = Apple)
        _ => return None,
    }
    let num_tables = be_u16(bytes, 4)? as usize;
    let table = |tag: &[u8; 4]| -> Option<&[u8]> {
        for i in 0..num_tables {
            let rec = 12 + i * 16;
            if bytes.get(rec..rec + 4)? == tag {
                let off = be_u32(bytes, rec + 8)? as usize;
                let len = be_u32(bytes, rec + 12)? as usize;
                return bytes.get(off..off + len);
            }
        }
        None
    };
    let head = table(b"head")?;
    let units_per_em = be_u16(head, 18).filter(|u| *u > 0)?;
    let bbox = [
        be_i16(head, 36)?,
        be_i16(head, 38)?,
        be_i16(head, 40)?,
        be_i16(head, 42)?,
    ];
    let num_glyphs = be_u16(table(b"maxp")?, 4).filter(|n| *n > 0)?;
    let hhea = table(b"hhea")?;
    let ascent = be_i16(hhea, 4)?;
    let descent = be_i16(hhea, 6)?;
    let num_h = be_u16(hhea, 34).filter(|n| *n > 0)? as usize;
    let hmtx = table(b"hmtx")?;
    let mut advances = Vec::with_capacity(num_glyphs as usize);
    for gid in 0..num_glyphs as usize {
        let idx = gid.min(num_h - 1);
        advances.push(be_u16(hmtx, idx * 4)?);
    }
    let cmap = parse_cmap(table(b"cmap")?)?;
    let ps_name = table(b"name").map(parse_ps_name).unwrap_or_else(|| "BoomFont".to_string());
    let cap_height = table(b"OS/2")
        .filter(|t| t.len() >= 96)
        .and_then(|t| be_i16(t, 88))
        .unwrap_or(ascent * 7 / 10);
    Some(ParsedFont {
        ps_name,
        units_per_em,
        num_glyphs,
        bbox,
        ascent,
        descent,
        cap_height,
        advances,
        cmap,
    })
}

/// A font loaded from disk, ready to embed.
struct PdfFont {
    name: String,
    path: PathBuf,
    bytes: Vec<u8>,
    parsed: ParsedFont,
}

fn load_pdf_font(path: &Path) -> Option<PdfFont> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FONT_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let parsed = parse_ttf(&bytes)?;
    Some(PdfFont {
        name: parsed.ps_name.clone(),
        path: path.to_path_buf(),
        bytes,
        parsed,
    })
}

/// Well-known system locations of a general-purpose TrueType font.
///
/// macOS note: the system Helvetica is only shipped as
/// `Helvetica.ttc` — a font *collection*, which cannot be embedded
/// as a single FontFile2 stream — so it is deliberately NOT listed;
/// Arial from the Supplemental folder is the realistic macOS hit.
fn system_font_candidates() -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }
    #[cfg(target_os = "windows")]
    {
        let windir = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("C:\\Windows"));
        ["arial.ttf", "tahoma.ttf", "segoeui.ttf"]
            .iter()
            .map(|f| windir.join("Fonts").join(f))
            .collect()
    }
    #[cfg(target_os = "macos")]
    {
        [
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "/System/Library/Fonts/Supplemental/Verdana.ttf",
            "/Library/Fonts/Arial.ttf",
        ]
        .iter()
        .map(PathBuf::from)
        .collect()
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        Vec::new()
    }
}

/// The ordered candidate list: an explicit override is the ONLY
/// candidate (authoritative); otherwise user-dropped fonts in
/// `$BOOM_HOME/fonts/` (file-name order) ahead of system fonts.
fn pdf_font_candidates(
    env_override: Option<&Path>,
    boom_home: &Path,
    system: &[PathBuf],
) -> Vec<PathBuf> {
    if let Some(p) = env_override {
        return vec![p.to_path_buf()];
    }
    let mut out = Vec::new();
    let fonts_dir = boom_home.join("fonts");
    if let Ok(rd) = std::fs::read_dir(&fonts_dir) {
        let mut names: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .map(|e| e.to_string_lossy().eq_ignore_ascii_case("ttf"))
                    .unwrap_or(false)
            })
            .collect();
        names.sort();
        out.extend(names);
    }
    out.extend(system.iter().cloned());
    out
}

/// Find a bold companion next to a regular font (DejaVuSans→
/// DejaVuSans-Bold, LiberationSans-Regular→LiberationSans-Bold,
/// arial.ttf→arialbd.ttf). `None` when the family ships no separate
/// bold file nearby — titles then render in the regular font.
fn bold_companion(regular: &Path) -> Option<PdfFont> {
    let stem = regular.file_stem()?.to_string_lossy().into_owned();
    let dir = regular.parent()?;
    let mut names = vec![
        format!("{stem}-Bold.ttf"),
        format!("{stem}Bold.ttf"),
        format!("{}-Bold.ttf", stem.replace("-Regular", "").replace("Regular", "")),
    ];
    match stem.to_ascii_lowercase().as_str() {
        "arial" => names.push("arialbd.ttf".to_string()),
        "tahoma" => names.push("tahomabd.ttf".to_string()),
        _ => {}
    }
    names.sort();
    names.dedup();
    names
        .iter()
        .map(|n| dir.join(n))
        .find_map(|p| load_pdf_font(&p))
}

/// Locate the (regular, optional bold) fonts for the embedded path.
/// `Ok(None)` = no usable font anywhere (caller errors honestly).
fn discover_pdf_fonts() -> Result<Option<(PdfFont, Option<PdfFont>)>, ToolError> {
    let env_path = std::env::var_os(PDF_FONT_ENV)
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty());
    let candidates = pdf_font_candidates(
        env_path.as_deref(),
        &crate::server::state::boom_home_dir(),
        &system_font_candidates(),
    );
    for cand in &candidates {
        if let Some(font) = load_pdf_font(cand) {
            let bold = bold_companion(cand);
            return Ok(Some((font, bold)));
        }
        // An explicitly-configured font that EXISTS but cannot be
        // used is a configuration error worth surfacing, not a cue
        // to silently try other locations.
        if env_path.is_some() && cand.exists() {
            return Err(ToolError::Other(format!(
                "{PDF_FONT_ENV} points to {}, which is not a usable TrueType font \
                 (unreadable, a .ttc collection, or a corrupt/non-TrueType file)",
                cand.display()
            )));
        }
    }
    Ok(None)
}

/// Distinct characters of the document (line-break/tab pseudo-chars
/// excluded) that `font` has no glyph for, capped for the message.
fn uncovered_chars(title: Option<&str>, paragraphs: &[String], font: &PdfFont) -> Vec<char> {
    let mut out: Vec<char> = Vec::new();
    let mut seen = HashSet::new();
    let texts = title.into_iter().chain(paragraphs.iter().map(String::as_str));
    for text in texts {
        for c in text.chars() {
            if matches!(c, '\n' | '\r' | '\t') || !seen.insert(c) {
                continue;
            }
            if font.parsed.glyph_id(c).is_none() && out.len() < 8 {
                out.push(c);
            }
        }
    }
    out
}

/// Build the ToUnicode CMap (bfchar entries, ≤100 per block) that
/// maps each used CID (= glyph id) back to its Unicode character, so
/// extraction/copy returns the original text.
fn tounicode_cmap(mapping: &BTreeMap<u16, char>) -> Vec<u8> {
    let mut out = String::from(
        "/CIDInit /ProcSet findresource begin\n\
         12 dict begin\n\
         begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Adobe-Identity-UCS def\n\
         /CMapType 2 def\n\
         1 begincodespace\n\
         <0000> <FFFF>\n\
         endcodespace\n",
    );
    let entries: Vec<(&u16, &char)> = mapping.iter().collect();
    for chunk in entries.chunks(100) {
        out.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (cid, ch) in chunk {
            let mut utf16 = [0u16; 2];
            let units = ch.encode_utf16(&mut utf16);
            let hex: String = units.iter().map(|u| format!("{u:04X}")).collect();
            out.push_str(&format!("<{cid:04X}> <{hex}>\n"));
        }
        out.push_str("endbfchar\n");
    }
    out.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    out.into_bytes()
}

/// Greedy word wrap at `max_chars`; words longer than the limit are
/// hard-split. Whitespace runs collapse to single spaces.
fn wrap_text(text: &str, max_chars: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        if word.chars().count() > max_chars {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            let chars: Vec<char> = word.chars().collect();
            for chunk in chars.chunks(max_chars) {
                let s: String = chunk.iter().collect();
                if s.chars().count() == max_chars {
                    lines.push(s);
                } else {
                    cur = s;
                }
            }
            continue;
        }
        if cur.is_empty() {
            cur = word.to_string();
        } else if cur.chars().count() + 1 + word.chars().count() <= max_chars {
            cur.push(' ');
            cur.push_str(word);
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Greedy word wrap by measured width (points) instead of char
/// count — the embedded-font path, where glyph advances vary too
/// much for the Helvetica char-count heuristic. Mirrors
/// [`wrap_text`]'s word logic, including the hard split.
fn wrap_text_width(text: &str, max_width: i64, font: &ParsedFont, size: i64) -> Vec<String> {
    let space_w = font.text_width(" ", size);
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cur_w: i64 = 0;
    for word in text.split_whitespace() {
        let word_w = font.text_width(word, size);
        if word_w > max_width {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            let mut chunk = String::new();
            let mut chunk_w: i64 = 0;
            for ch in word.chars() {
                let cw = font.text_width(&ch.to_string(), size);
                if chunk_w + cw > max_width && !chunk.is_empty() {
                    lines.push(std::mem::take(&mut chunk));
                    chunk_w = 0;
                }
                chunk.push(ch);
                chunk_w += cw;
            }
            cur = chunk;
            cur_w = chunk_w;
            continue;
        }
        if cur.is_empty() {
            cur = word.to_string();
            cur_w = word_w;
        } else if cur_w + space_w + word_w <= max_width {
            cur.push(' ');
            cur.push_str(word);
            cur_w += space_w + word_w;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
            cur_w = word_w;
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// One laid-out line's glyphs, in whichever encoding the document's
/// font regime uses.
enum LineText {
    /// WinAnsi bytes for the standard Type1 fonts.
    WinAnsi(Vec<u8>),
    /// Glyph ids (= CIDs under Identity-H) for the embedded font.
    Cids(Vec<u16>),
}

struct PdfLine {
    text: LineText,
    bold: bool,
    size: i64,
    baseline: i64,
}

/// How one font regime wraps and encodes text for the layout.
/// The WinAnsi regime counts characters (Helvetica's advances are
/// uniform enough for the char heuristic) and encodes bytes; the
/// embedded regime measures real glyph advances and emits CIDs.
trait PdfTypesetter {
    fn wrap(&self, text: &str, title: bool) -> Vec<String>;
    fn encode(&mut self, text: &str, title: bool) -> LineText;
}

struct WinAnsiTypesetter;

impl PdfTypesetter for WinAnsiTypesetter {
    fn wrap(&self, text: &str, title: bool) -> Vec<String> {
        wrap_text(
            text,
            if title {
                PDF_TITLE_MAX_CHARS
            } else {
                PDF_BODY_MAX_CHARS
            },
        )
    }

    fn encode(&mut self, text: &str, _title: bool) -> LineText {
        LineText::WinAnsi(winansi_encode(text))
    }
}

/// Typesetter for the embedded-font regime. Tracks exactly which
/// glyphs each face emits, so `add_cid_font` can build precise
/// width tables and ToUnicode maps.
struct EmbeddedTypesetter<'a> {
    body: &'a PdfFont,
    /// The face the title renders in: the bold companion when it
    /// covers every title character, else the regular face (the
    /// title is then just larger, not bold).
    title_font: &'a PdfFont,
    title_is_bold: bool,
    body_used: BTreeMap<u16, char>,
    title_used: BTreeMap<u16, char>,
}

impl<'a> EmbeddedTypesetter<'a> {
    fn new(body: &'a PdfFont, bold: Option<&'a PdfFont>, title: Option<&str>) -> Self {
        let bold_ok = match (bold, title) {
            (Some(b), Some(t)) => t
                .chars()
                .all(|c| matches!(c, '\n' | '\r' | '\t') || b.parsed.glyph_id(c).is_some()),
            (Some(_), None) => true,
            (None, _) => false,
        };
        Self {
            body,
            title_font: if bold_ok { bold.unwrap_or(body) } else { body },
            title_is_bold: bold_ok,
            body_used: BTreeMap::new(),
            title_used: BTreeMap::new(),
        }
    }

    /// Whether the bold face actually emitted glyphs (drives
    /// whether its font objects are worth embedding).
    fn bold_face_used(&self) -> bool {
        self.title_is_bold && !self.title_used.is_empty()
    }
}

impl PdfTypesetter for EmbeddedTypesetter<'_> {
    fn wrap(&self, text: &str, title: bool) -> Vec<String> {
        let (font, size) = if title {
            (self.title_font, PDF_TITLE_SIZE)
        } else {
            (self.body, PDF_BODY_SIZE)
        };
        wrap_text_width(
            text,
            PDF_PAGE_W - 2 * PDF_MARGIN,
            &font.parsed,
            size,
        )
    }

    fn encode(&mut self, text: &str, title: bool) -> LineText {
        let (font, used) = if title {
            (self.title_font, &mut self.title_used)
        } else {
            (self.body, &mut self.body_used)
        };
        let mut cids = Vec::with_capacity(text.len());
        for c in text.chars() {
            // Coverage was validated against the body font before
            // layout; the space fallback is unreachable in practice
            // and only guards against a panic.
            let gid = font
                .parsed
                .glyph_id(c)
                .or_else(|| font.parsed.glyph_id(' '))
                .unwrap_or(0);
            if gid != 0 {
                used.insert(gid, c);
            }
            cids.push(gid);
        }
        LineText::Cids(cids)
    }
}

/// Place one laid-out line, starting a new page when it would cross
/// the bottom margin. `y` is the top cursor of the current page.
fn pdf_place(
    pages: &mut Vec<Vec<PdfLine>>,
    y: &mut i64,
    text: LineText,
    bold: bool,
    size: i64,
    leading: i64,
) {
    if *y - leading < PDF_MARGIN {
        pages.push(Vec::new());
        *y = PDF_PAGE_H - PDF_MARGIN;
    }
    let baseline = *y - size;
    pages
        .last_mut()
        .expect("a page always exists")
        .push(PdfLine {
            text,
            bold,
            size,
            baseline,
        });
    *y -= leading;
}

/// Lay the document out into pages of positioned lines. Charset /
/// coverage validation is the caller's job (it differs per regime)
/// and happens before layout, so a bad paragraph fails the whole
/// call rather than half a document.
fn layout_pdf(
    title: Option<&str>,
    paragraphs: &[String],
    ts: &mut dyn PdfTypesetter,
) -> Vec<Vec<PdfLine>> {
    let mut pages: Vec<Vec<PdfLine>> = vec![Vec::new()];
    let mut y: i64 = PDF_PAGE_H - PDF_MARGIN; // top cursor of the current page

    if let Some(t) = title {
        for line in ts.wrap(&t.replace('\t', "    "), true) {
            let text = ts.encode(&line, true);
            pdf_place(&mut pages, &mut y, text, true, PDF_TITLE_SIZE, PDF_TITLE_LEADING);
        }
        y -= 6; // breathing room under the title
    }

    let mut first_content = title.is_none();
    for para in paragraphs {
        let para = para.replace('\t', "    ");
        let segments: Vec<&str> = para.split('\n').collect();
        if !first_content {
            y -= PDF_PARA_GAP;
        }
        first_content = false;
        for seg in segments {
            let seg = seg.trim_end_matches('\r');
            if seg.trim().is_empty() {
                // A blank segment is a blank line: advance one leading
                // (respecting the page break) without emitting text.
                if y - PDF_BODY_LEADING < PDF_MARGIN {
                    pages.push(Vec::new());
                    y = PDF_PAGE_H - PDF_MARGIN;
                }
                y -= PDF_BODY_LEADING;
                continue;
            }
            for line in ts.wrap(seg, false) {
                let text = ts.encode(&line, false);
                pdf_place(
                    &mut pages,
                    &mut y,
                    text,
                    false,
                    PDF_BODY_SIZE,
                    PDF_BODY_LEADING,
                );
            }
        }
    }
    pages
}

/// Embed `font` as a Type0 / CIDFontType2 font (Identity-H, so
/// CID == glyph id) with a ToUnicode CMap covering exactly `used`,
/// and return the Type0 font object id.
///
/// Size note: the WHOLE font file is embedded (Flate-compressed) —
/// a full DejaVu Sans costs ~350 KB compressed (~700 KB for the
/// regular+bold pair) versus ~2 KB for a WinAnsi document. That
/// price is paid only by documents whose text needs this path.
/// Glyph subsetting would cut it ~95% and is the obvious follow-on,
/// but a buggy subsetter silently drops glyphs; correctness first.
fn add_cid_font(
    doc: &mut lopdf::Document,
    font: &PdfFont,
    used: &BTreeMap<u16, char>,
) -> lopdf::ObjectId {
    use lopdf::{dictionary, Object, Stream};

    let parsed = &font.parsed;
    let upem = parsed.units_per_em.max(1) as i64;
    let scale = |v: i16| (v as i64 * 1000) / upem;

    let mut file_stream = Stream::new(
        dictionary! { "Length1" => font.bytes.len() as i64 },
        font.bytes.clone(),
    );
    let _ = file_stream.compress();
    let file_id = doc.add_object(file_stream);

    let descriptor_id = doc.add_object(dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => Object::Name(font.name.clone().into_bytes()),
        "Flags" => 4i64,
        "FontBBox" => vec![
            scale(parsed.bbox[0]).into(),
            scale(parsed.bbox[1]).into(),
            scale(parsed.bbox[2]).into(),
            scale(parsed.bbox[3]).into(),
        ],
        "ItalicAngle" => 0i64,
        "Ascent" => scale(parsed.ascent),
        "Descent" => scale(parsed.descent),
        "CapHeight" => scale(parsed.cap_height),
        "StemV" => 80i64,
        "FontFile2" => file_id,
    });

    // Widths for exactly the glyphs the document uses; the default
    // width (for anything unlisted) is the space advance.
    let mut widths: Vec<Object> = Vec::with_capacity(used.len() * 2);
    for gid in used.keys() {
        widths.push((*gid as i64).into());
        widths.push(Object::Array(vec![parsed.width_1000(*gid).into()]));
    }
    let default_width = parsed
        .glyph_id(' ')
        .map(|g| parsed.width_1000(g))
        .unwrap_or(1000);

    let cidfont_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "CIDFontType2",
        "BaseFont" => Object::Name(font.name.clone().into_bytes()),
        "CIDSystemInfo" => dictionary! {
            "Registry" => Object::string_literal(b"Adobe".to_vec()),
            "Ordering" => Object::string_literal(b"Identity".to_vec()),
            "Supplement" => 0i64,
        },
        "FontDescriptor" => descriptor_id,
        "DW" => default_width,
        "W" => Object::Array(widths),
    });

    let mut cmap_stream = Stream::new(dictionary! {}, tounicode_cmap(used));
    let _ = cmap_stream.compress();
    let cmap_id = doc.add_object(cmap_stream);

    doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => Object::Name(font.name.clone().into_bytes()),
        "Encoding" => Object::Name(b"Identity-H".to_vec()),
        "DescendantFonts" => vec![cidfont_id.into()],
        "ToUnicode" => cmap_id,
    })
}

fn build_pdf(title: Option<&str>, paragraphs: &[String]) -> Result<Vec<u8>, ToolError> {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream};

    // Regime decision: scan the whole document up front, so a bad
    // paragraph fails the call before anything is laid out or built.
    let mut offenders: Vec<char> = Vec::new();
    if let Some(t) = title {
        winansi_offenders(t, &mut offenders);
    }
    for p in paragraphs {
        winansi_offenders(p, &mut offenders);
    }

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();

    let (pages_lines, font_body, font_bold) = if offenders.is_empty() {
        // Latin-only text: the standard Type1 fonts, tiny output.
        let pages = layout_pdf(title, paragraphs, &mut WinAnsiTypesetter);
        let f1 = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica",
            "Encoding" => Object::Name(b"WinAnsiEncoding".to_vec()),
        });
        let f2 = doc.add_object(dictionary! {
            "Type" => "Font",
            "Subtype" => "Type1",
            "BaseFont" => "Helvetica-Bold",
            "Encoding" => Object::Name(b"WinAnsiEncoding".to_vec()),
        });
        (pages, f1, f2)
    } else {
        // Full-Unicode text: needs an embeddable TrueType font.
        let Some((regular, bold)) = discover_pdf_fonts()? else {
            return Err(pdf_no_font_error(&offenders));
        };
        let missing = uncovered_chars(title, paragraphs, &regular);
        if !missing.is_empty() {
            return Err(pdf_coverage_error(&regular, &missing));
        }
        let mut ts = EmbeddedTypesetter::new(&regular, bold.as_ref(), title);
        let pages = layout_pdf(title, paragraphs, &mut ts);
        let f1 = add_cid_font(&mut doc, &regular, &ts.body_used);
        let f2 = if ts.bold_face_used() {
            add_cid_font(&mut doc, bold.as_ref().expect("bold face chosen"), &ts.title_used)
        } else {
            f1
        };
        (pages, f1, f2)
    };

    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_body, "F2" => font_bold },
    });

    let mut kids: Vec<Object> = Vec::new();
    for lines in &pages_lines {
        let mut ops = vec![Operation::new("BT", vec![])];
        let mut cur_font: Option<(&str, i64)> = None;
        for line in lines {
            let fname = if line.bold { "F2" } else { "F1" };
            if cur_font != Some((fname, line.size)) {
                ops.push(Operation::new("Tf", vec![fname.into(), line.size.into()]));
                cur_font = Some((fname, line.size));
            }
            ops.push(Operation::new(
                "Tm",
                vec![
                    1.into(),
                    0.into(),
                    0.into(),
                    1.into(),
                    PDF_MARGIN.into(),
                    line.baseline.into(),
                ],
            ));
            let text_obj = match &line.text {
                LineText::WinAnsi(bytes) => Object::string_literal(bytes.clone()),
                LineText::Cids(cids) => Object::String(
                    cids.iter().flat_map(|c| c.to_be_bytes()).collect(),
                    lopdf::StringFormat::Hexadecimal,
                ),
            };
            ops.push(Operation::new("Tj", vec![text_obj]));
        }
        ops.push(Operation::new("ET", vec![]));
        let content = Content { operations: ops };
        let encoded = content
            .encode()
            .map_err(|e| ToolError::Other(format!("pdf: content encode failed: {e}")))?;
        let content_id = doc.add_object(Stream::new(dictionary! {}, encoded));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
        });
        kids.push(page_id.into());
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => kids,
        "Count" => pages_lines.len() as i64,
        "Resources" => resources_id,
        "MediaBox" => vec![0.into(), 0.into(), PDF_PAGE_W.into(), PDF_PAGE_H.into()],
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf)
        .map_err(|e| ToolError::Other(format!("pdf: save failed: {e}")))?;
    Ok(buf)
}

pub struct CreatePdf;

#[async_trait]
impl Tool for CreatePdf {
    fn name(&self) -> &str {
        "create_pdf"
    }

    fn description(&self) -> &str {
        "Create a PDF (A4) from an optional title and plain-text paragraphs, \
         with word wrap and page breaks. Latin-1 text uses the compact \
         built-in Helvetica fonts. Full Unicode (Vietnamese, CJK, …) is \
         supported by embedding a TrueType font found on the machine — the \
         BOOM_PDF_FONT env var, $BOOM_HOME/fonts/*.ttf, or system fonts \
         (DejaVu/Liberation on Linux, Arial on Windows/macOS) — which makes \
         the file much larger (~350 KB per embedded face). When no font is \
         available, non-Latin-1 text is rejected with an error. \
         Returns {path, bytes}."
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Output path, relative to the working directory (e.g. \"reports/bao-cao.pdf\")"
                },
                "title": {
                    "type": "string",
                    "description": "Optional title, rendered bold at the top of page 1"
                },
                "paragraphs": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Body paragraphs (any Unicode; non-Latin-1 text embeds a system TrueType font when one is available)"
                }
            },
            "required": ["path", "paragraphs"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, args: Value) -> Result<Value, ToolError> {
        let path = super::req_str(&args, "path")?;
        let arr = args.get("paragraphs").and_then(Value::as_array).ok_or_else(|| {
            ToolError::InvalidArgs("missing required array argument 'paragraphs'".into())
        })?;
        let mut paragraphs = Vec::with_capacity(arr.len());
        for (i, p) in arr.iter().enumerate() {
            let s = p.as_str().ok_or_else(|| {
                ToolError::InvalidArgs(format!("paragraphs[{i}]: must be a string"))
            })?;
            paragraphs.push(s.to_string());
        }
        let bytes = build_pdf(opt_title(&args).as_deref(), &paragraphs)?;
        write_document(&path, bytes)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::super::knowledge;
    use super::super::test_support::TestRoot;
    use super::*;

    async fn run<T: Tool>(tool: T, args: Value) -> Value {
        tool.execute(args).await.expect("tool failed")
    }

    fn zip_part(bytes: &[u8], name: &str) -> String {
        use std::io::Read as _;
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).expect("not a zip");
        let mut f = zip
            .by_name(name)
            .unwrap_or_else(|_| panic!("zip part '{name}' missing"));
        let mut s = String::new();
        f.read_to_string(&mut s).expect("part is not utf-8");
        s
    }

    fn zip_has(bytes: &[u8], name: &str) -> bool {
        let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).expect("not a zip");
        let found = zip.by_name(name).is_ok();
        found
    }

    #[tokio::test]
    async fn docx_roundtrip_vietnamese() {
        let root = TestRoot::new();
        let out = run(
            CreateDocx,
            serde_json::json!({
                "path": "reports/bao-cao.docx",
                "title": "Báo cáo tuần 42",
                "blocks": [
                    {"type": "heading1", "text": "Tổng quan"},
                    {"type": "paragraph", "text": "Doanh thu tăng 12% so với tuần trước."},
                    {"type": "bullet", "text": "Mục tiêu tuần tới: ra mắt bản beta"},
                    {"type": "heading2", "text": "Chi tiết & số liệu"},
                    {"type": "paragraph", "text": "Dữ liệu đầy đủ sẽ cập nhật sau."}
                ]
            }),
        )
        .await;
        assert_eq!(out["ok"], true);
        assert!(out["bytes"].as_u64().unwrap() > 0);
        let file = root.path().join("reports/bao-cao.docx");
        assert!(file.exists(), "docx was not written");
        let bytes = std::fs::read(&file).unwrap();

        // The styles part must exist and define the heading styles, or
        // headings render as plain text in strict readers.
        let styles = zip_part(&bytes, "word/styles.xml");
        assert!(styles.contains("w:styleId=\"Heading1\""), "styles: {styles}");
        assert!(styles.contains("w:styleId=\"Heading2\""), "styles: {styles}");
        assert!(zip_has(&bytes, "word/numbering.xml"));

        let document = zip_part(&bytes, "word/document.xml");
        assert!(document.contains("Báo cáo tuần 42"), "document: {document}");
        assert!(document.contains("Doanh thu tăng 12%"), "document: {document}");
        assert!(document.contains("Mục tiêu tuần tới"), "document: {document}");
        assert!(document.contains("pStyle w:val=\"Heading1\""));

        // Readable through the knowledge base's own DOCX extractor.
        let text = knowledge::docx_to_text(&bytes).unwrap();
        assert!(text.contains("Báo cáo tuần 42"), "extracted: {text}");
        assert!(text.contains("Chi tiết & số liệu"), "extracted: {text}");
        assert!(text.contains("Dữ liệu đầy đủ sẽ cập nhật sau."), "extracted: {text}");
    }

    #[tokio::test]
    async fn docx_rejects_unknown_block_type() {
        let _root = TestRoot::new();
        let err = CreateDocx
            .execute(serde_json::json!({
                "path": "x.docx",
                "blocks": [{"type": "table", "text": "nope"}]
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unknown type"), "got: {err}");
    }

    #[tokio::test]
    async fn xlsx_roundtrip() {
        let root = TestRoot::new();
        let out = run(
            CreateXlsx,
            serde_json::json!({
                "path": "reports/du-lieu.xlsx",
                "sheets": [
                    {"name": "Doanh thu", "rows": [
                        ["ID", "Sản phẩm", "Số lượng", "Đơn giá"],
                        ["00123", "Cà phê đen", 25, 15000],
                        ["00456", "Trà xanh", 3, 7.5]
                    ]},
                    {"name": "Bad:Name/Here", "rows": [
                        [true, null, "x"],
                        [false, "kết thúc", null]
                    ]}
                ]
            }),
        )
        .await;
        assert_eq!(out["ok"], true);
        let file = root.path().join("reports/du-lieu.xlsx");
        assert!(file.exists(), "xlsx was not written");
        let bytes = std::fs::read(&file).unwrap();

        let workbook = zip_part(&bytes, "xl/workbook.xml");
        assert!(workbook.contains("Doanh thu"), "workbook: {workbook}");
        // Excel-forbidden characters are replaced with '_'.
        assert!(workbook.contains("Bad_Name_Here"), "workbook: {workbook}");
        assert!(!workbook.contains("Bad:Name"), "workbook: {workbook}");

        let sheet1 = zip_part(&bytes, "xl/worksheets/sheet1.xml");
        // JSON numbers are numeric cells.
        assert!(sheet1.contains("<v>25</v>"), "sheet1: {sheet1}");
        assert!(sheet1.contains("<v>15000</v>"), "sheet1: {sheet1}");
        assert!(sheet1.contains("<v>7.5</v>"), "sheet1: {sheet1}");
        // String cells stay text — the leading-zero ID must NOT become
        // a number (that would silently corrupt it to 123).
        assert!(sheet1.contains("t=\"inlineStr\""), "sheet1: {sheet1}");
        assert!(sheet1.contains(">00123</t>"), "sheet1: {sheet1}");
        assert!(!sheet1.contains("<v>00123</v>"), "sheet1: {sheet1}");
        assert!(sheet1.contains("Cà phê đen"), "sheet1: {sheet1}");

        let sheet2 = zip_part(&bytes, "xl/worksheets/sheet2.xml");
        assert!(sheet2.contains("t=\"b\""), "sheet2: {sheet2}");
        assert!(sheet2.contains("<v>1</v>"), "sheet2: {sheet2}");
        assert!(sheet2.contains("<v>0</v>"), "sheet2: {sheet2}");
        // The null in B1 is skipped, so "x" keeps its true ref C1.
        assert!(sheet2.contains("r=\"C1\""), "sheet2: {sheet2}");
    }

    #[tokio::test]
    async fn xlsx_rejects_nested_cell() {
        let _root = TestRoot::new();
        let err = CreateXlsx
            .execute(serde_json::json!({
                "path": "x.xlsx",
                "sheets": [{"name": "S", "rows": [[{"a": 1}]]}]
            }))
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("unsupported cell type"),
            "got: {err}"
        );
    }

    #[tokio::test]
    async fn pdf_roundtrip_latin() {
        let root = TestRoot::new();
        let out = run(
            CreatePdf,
            serde_json::json!({
                "path": "reports/quarterly.pdf",
                "title": "Quarterly Report",
                "paragraphs": [
                    "Hello world from Boom.",
                    "The quick brown fox jumps over the lazy dog while the five boxing wizards jump quickly and the sphinx of black quartz judges my vow before packing the boxes with the five dozen liquor jugs.",
                    "Café résumé — déjà vu.",
                    "Path C:\\temp (draft) ready."
                ]
            }),
        )
        .await;
        assert_eq!(out["ok"], true);
        let file = root.path().join("reports/quarterly.pdf");
        assert!(file.exists(), "pdf was not written");
        let bytes = std::fs::read(&file).unwrap();
        assert!(bytes.starts_with(b"%PDF"), "not a pdf");

        // Read back through the knowledge base's own PDF extractor.
        let text = knowledge::pdf_to_text(&bytes).unwrap();
        assert!(text.contains("Quarterly Report"), "extracted: {text}");
        assert!(text.contains("Hello world from Boom."), "extracted: {text}");
        // The long paragraph wrapped; its words survive across lines.
        assert!(text.contains("sphinx"), "extracted: {text}");
        assert!(text.contains("quartz"), "extracted: {text}");
        assert!(text.contains("liquor"), "extracted: {text}");
        // WinAnsi-encoded Latin-1 characters round-trip.
        assert!(text.contains("Café"), "extracted: {text}");
        assert!(text.contains("résumé"), "extracted: {text}");
        assert!(text.contains("déjà"), "extracted: {text}");
        // Literal-string escaping round-trips.
        assert!(text.contains("(draft)"), "extracted: {text}");
    }

    #[tokio::test]
    async fn pdf_paginates_long_documents() {
        let root = TestRoot::new();
        let paragraphs: Vec<String> = (0..120)
            .map(|i| format!("Paragraph number {i} of the long report."))
            .collect();
        let out = run(
            CreatePdf,
            serde_json::json!({"path": "long.pdf", "paragraphs": paragraphs}),
        )
        .await;
        assert_eq!(out["ok"], true);
        let bytes = std::fs::read(root.path().join("long.pdf")).unwrap();
        let text = knowledge::pdf_to_text(&bytes).unwrap();
        assert!(text.contains("Paragraph number 0"), "extracted: {text}");
        assert!(text.contains("Paragraph number 119"), "extracted: {text}");
    }

    /// Set `BOOM_PDF_FONT` for the duration of a test, restoring the
    /// previous value on drop. Only used inside `TestRoot` tests,
    /// which serialize on the crate-wide test lock, so mutating the
    /// process env cannot race another document test.
    struct PdfFontEnv(Option<std::ffi::OsString>);

    impl PdfFontEnv {
        fn set(value: &std::ffi::OsStr) -> Self {
            let old = std::env::var_os(PDF_FONT_ENV);
            unsafe { std::env::set_var(PDF_FONT_ENV, value) };
            Self(old)
        }
    }

    impl Drop for PdfFontEnv {
        fn drop(&mut self) {
            unsafe {
                match &self.0 {
                    Some(v) => std::env::set_var(PDF_FONT_ENV, v),
                    None => std::env::remove_var(PDF_FONT_ENV),
                }
            }
        }
    }

    #[tokio::test]
    async fn pdf_rejects_non_winansi_text_without_font() {
        let root = TestRoot::new();
        // Point the font override at a file that does not exist: the
        // override is authoritative, so discovery finds nothing even
        // on a machine WITH system fonts.
        let _env = PdfFontEnv::set(std::ffi::OsStr::new("/nonexistent/no-such-font.ttf"));
        let err = CreatePdf
            .execute(serde_json::json!({
                "path": "docs/viet.pdf",
                "paragraphs": ["Tiếng Việt có dấu đầy đủ."]
            }))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("create_docx"), "got: {msg}");
        // The error names the missing-font remedy, not just the gap.
        assert!(msg.contains("BOOM_PDF_FONT"), "got: {msg}");
        assert!(msg.contains("U+1EBF"), "got: {msg}"); // 'ế'
        // The rejected call must not leave a (partial) file behind.
        assert!(!root.path().join("docs/viet.pdf").exists());

        // A title with a non-WinAnsi character is rejected too, even
        // with a Latin body. ("Báo cáo" alone would pass — 'á' IS in
        // WinAnsi; the 'ầ' in "tuần" is not.)
        let err = CreatePdf
            .execute(serde_json::json!({
                "path": "docs/viet2.pdf",
                "title": "Báo cáo tuần",
                "paragraphs": ["Plain latin body."]
            }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("create_docx"), "got: {err}");
        assert!(err.to_string().contains("U+1EA7"), "got: {err}"); // 'ầ'
        assert!(!root.path().join("docs/viet2.pdf").exists());

        // …but Latin-only text still builds through the WinAnsi path
        // with no font anywhere: small file, extractable text.
        let out = run(
            CreatePdf,
            serde_json::json!({
                "path": "docs/latin.pdf",
                "paragraphs": ["Plain latin body, no font needed."]
            }),
        )
        .await;
        assert_eq!(out["ok"], true);
        let bytes = std::fs::read(root.path().join("docs/latin.pdf")).unwrap();
        assert!(bytes.len() < 20_000, "no font should be embedded: {}", bytes.len());
        let text = knowledge::pdf_to_text(&bytes).unwrap();
        assert!(text.contains("Plain latin body"), "extracted: {text}");
    }

    #[tokio::test]
    async fn pdf_roundtrip_vietnamese_embedded_font() {
        let root = TestRoot::new();
        // The acceptance case: every discoverable system font on this
        // machine must carry Vietnamese text end to end. On a machine
        // with no usable font the discovery list is empty and there
        // is nothing to verify — return quietly.
        let fonts: Vec<PathBuf> = system_font_candidates()
            .into_iter()
            .filter(|p| load_pdf_font(p).is_some())
            .collect();
        for (i, font_path) in fonts.iter().enumerate() {
            let _env = PdfFontEnv::set(font_path.as_os_str());
            let rel = format!("reports/bao-cao-{i}.pdf");
            let out = run(
                CreatePdf,
                serde_json::json!({
                    "path": rel,
                    "title": "Báo cáo tuần 42",
                    "paragraphs": [
                        "Tiếng Việt có dấu đầy đủ: ă â ê ô ơ ư đ.",
                        "Buổi chiều êm ả ở Huế, đường phố rợp bóng cây, trăng lên trên sông Hương.",
                        "Đường đời không bằng phẳng, nhưng mọi người vẫn bước tiếp."
                    ]
                }),
            )
            .await;
            assert_eq!(out["ok"], true, "font: {}", font_path.display());
            let file = root.path().join(&rel);
            let bytes = std::fs::read(&file).unwrap();
            assert!(bytes.starts_with(b"%PDF"), "not a pdf");
            // Proof the font was really embedded (a WinAnsi build of
            // this document is ~2 KB).
            assert!(
                bytes.len() > 100_000,
                "font {} not embedded? pdf is {} bytes",
                font_path.display(),
                bytes.len()
            );
            // Read back through the knowledge base's own PDF
            // extractor: the ToUnicode map must return the original
            // Vietnamese, accents and all.
            let text = knowledge::pdf_to_text(&bytes).unwrap();
            assert!(text.contains("Báo cáo tuần 42"), "font {} extracted: {text}", font_path.display());
            assert!(text.contains("Tiếng Việt có dấu đầy đủ"), "font {} extracted: {text}", font_path.display());
            assert!(text.contains("Huế"), "font {} extracted: {text}", font_path.display());
            assert!(text.contains("đường"), "font {} extracted: {text}", font_path.display());
            assert!(text.contains("trăng"), "font {} extracted: {text}", font_path.display());
            assert!(text.contains("Đường đời"), "font {} extracted: {text}", font_path.display());
        }
    }

    #[test]
    fn ttf_parser_reads_system_font() {
        // Guarded: only runs where a system font exists. On this VM
        // that is DejaVu Sans (format-12 cmap) and Liberation Sans.
        let mut checked = 0;
        for path in system_font_candidates() {
            let Some(font) = load_pdf_font(&path) else {
                continue;
            };
            checked += 1;
            let f = &font.parsed;
            assert!(f.units_per_em >= 1000, "{} upem {}", path.display(), f.units_per_em);
            assert!(!f.ps_name.is_empty(), "{} has no PS name", path.display());
            // The Vietnamese repertoire: base letters + precomposed
            // tone-marked vowels must all have real glyphs.
            for c in ['ă', 'â', 'ê', 'ô', 'ơ', 'ư', 'đ', 'ế', 'ầ', 'ộ', 'ữ'] {
                assert!(
                    f.glyph_id(c).is_some(),
                    "{} lacks glyph for '{c}'",
                    path.display()
                );
            }
            let space = f.glyph_id(' ').expect("space glyph");
            assert!(f.advance(space) > 0);
            assert!(f.width_1000(space) > 0);
            // A rendered line of Vietnamese is narrower than the page.
            let w = f.text_width("Tiếng Việt có dấu đầy đủ", 11);
            assert!(w > 0 && w < PDF_PAGE_W, "width {w}");
        }
        // Nothing checked means a fontless machine: acceptable, the
        // discovery-dependent behavior is covered elsewhere.
        let _ = checked;
    }

    #[test]
    fn ttf_fmt4_lookup_matches_preferred_cmap() {
        // Regression guard for the format-4 array offsets: every
        // system font whose cmap ALSO ships a format-4 subtable must
        // give the same glyph ids through the Fmt4 path as through
        // the preferred (usually format-12) path. A one-word offset
        // slip here returns wrong-but-nonzero glyphs, which render as
        // silent visual corruption while extraction still reads back
        // fine — this test is what makes that class of bug loud.
        let mut checked = 0;
        for path in system_font_candidates() {
            let Some(font) = load_pdf_font(&path) else {
                continue;
            };
            let bytes = std::fs::read(&path).unwrap();
            // Locate the cmap table via the table directory.
            let num_tables = be_u16(&bytes, 4).unwrap() as usize;
            let mut cmap_table = None;
            for i in 0..num_tables {
                let rec = 12 + i * 16;
                if &bytes[rec..rec + 4] == b"cmap" {
                    let off = be_u32(&bytes, rec + 8).unwrap() as usize;
                    let len = be_u32(&bytes, rec + 12).unwrap() as usize;
                    cmap_table = Some(&bytes[off..off + len]);
                    break;
                }
            }
            let Some(table) = cmap_table else { continue };
            // Find a format-4 subtable among the encoding records.
            let num = be_u16(table, 2).unwrap() as usize;
            let mut fmt4 = None;
            for i in 0..num {
                let rec = 4 + i * 8;
                let off = be_u32(table, rec + 4).unwrap() as usize;
                if be_u16(table, off) == Some(4) {
                    let len = be_u16(table, off + 2).unwrap() as usize;
                    fmt4 = Some(Cmap::Fmt4(table[off..off + len].to_vec()));
                    break;
                }
            }
            let Some(fmt4) = fmt4 else { continue };
            checked += 1;
            for c in [' ', '0', 'A', 'a', '~', 'ă', 'đ', 'ế', 'ầ', 'ộ', 'ữ', '€', '—'] {
                assert_eq!(
                    fmt4.glyph_id(c),
                    font.parsed.glyph_id(c),
                    "{}: fmt4 vs preferred cmap disagree on '{c}'",
                    path.display()
                );
            }
        }
        // A machine with no dual-cmap font has nothing to check; the
        // offset math itself is pinned by the DejaVu probe values in
        // the Fmt4 lookup's comment.
        let _ = checked;
    }

    #[test]
    fn ttf_parser_rejects_non_ttf() {
        // A TrueType Collection ('ttcf', e.g. macOS Helvetica) must
        // be rejected, not misparsed.
        let mut ttc = b"ttcf".to_vec();
        ttc.extend_from_slice(&[0u8; 64]);
        assert!(parse_ttf(&ttc).is_none());
        // CFF-flavored OpenType is out of scope for FontFile2.
        let mut otto = b"OTTO".to_vec();
        otto.extend_from_slice(&[0u8; 64]);
        assert!(parse_ttf(&otto).is_none());
        // Plain garbage and truncation.
        assert!(parse_ttf(b"not a font at all").is_none());
        assert!(parse_ttf(&[]).is_none());
        assert!(parse_ttf(&[0, 1, 0]).is_none());
    }

    #[test]
    fn tounicode_cmap_maps_cids_to_unicode() {
        let mut map = BTreeMap::new();
        map.insert(0x0045u16, 'A');
        map.insert(0x0123u16, 'ế');
        map.insert(0x0999u16, '\u{1F600}'); // astral: surrogate pair
        let cmap = String::from_utf8(tounicode_cmap(&map)).unwrap();
        assert!(cmap.contains("1 begincodespace"), "cmap: {cmap}");
        assert!(cmap.contains("<0000> <FFFF>"), "cmap: {cmap}");
        assert!(cmap.contains("3 beginbfchar"), "cmap: {cmap}");
        assert!(cmap.contains("<0045> <0041>"), "cmap: {cmap}");
        assert!(cmap.contains("<0123> <1EBF>"), "cmap: {cmap}");
        assert!(cmap.contains("<0999> <D83DDE00>"), "cmap: {cmap}");
        // Entries are emitted in CID order (BTreeMap iteration).
        let a = cmap.find("<0045>").unwrap();
        let b = cmap.find("<0123>").unwrap();
        assert!(a < b, "cmap: {cmap}");

        // Chunking: 250 entries split into blocks of at most 100.
        let big: BTreeMap<u16, char> = (0..250u16).map(|i| (i + 1, 'a')).collect();
        let cmap = String::from_utf8(tounicode_cmap(&big)).unwrap();
        assert_eq!(cmap.matches("beginbfchar").count(), 3, "cmap: {cmap}");
        assert!(cmap.contains("100 beginbfchar"), "cmap: {cmap}");
        assert!(cmap.contains("50 beginbfchar"), "cmap: {cmap}");
    }

    #[test]
    fn font_candidate_order() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let fonts_dir = home.join("fonts");
        std::fs::create_dir_all(&fonts_dir).unwrap();
        // User fonts: only .ttf files (any case), file-name order.
        std::fs::write(fonts_dir.join("b.ttf"), b"x").unwrap();
        std::fs::write(fonts_dir.join("a.ttf"), b"x").unwrap();
        std::fs::write(fonts_dir.join("UPPER.TTF"), b"x").unwrap();
        std::fs::write(fonts_dir.join("notes.txt"), b"x").unwrap();
        std::fs::write(fonts_dir.join("collection.ttc"), b"x").unwrap();
        let system = vec![PathBuf::from("/sys/One.ttf"), PathBuf::from("/sys/Two.ttf")];

        let got = pdf_font_candidates(None, home, &system);
        assert_eq!(
            got,
            vec![
                fonts_dir.join("UPPER.TTF"),
                fonts_dir.join("a.ttf"),
                fonts_dir.join("b.ttf"),
                PathBuf::from("/sys/One.ttf"),
                PathBuf::from("/sys/Two.ttf"),
            ]
        );

        // An explicit override is authoritative and stands alone.
        let env = PathBuf::from("/elsewhere/MyFont.ttf");
        let got = pdf_font_candidates(Some(&env), home, &system);
        assert_eq!(got, vec![env]);
    }

    #[test]
    fn winansi_byte_map() {
        assert_eq!(winansi_byte('a'), Some(b'a'));
        assert_eq!(winansi_byte('é'), Some(0xe9));
        assert_eq!(winansi_byte('à'), Some(0xe0));
        assert_eq!(winansi_byte('€'), Some(0x80));
        assert_eq!(winansi_byte('—'), Some(0x97));
        assert_eq!(winansi_byte('’'), Some(0x92));
        // Not representable in WinAnsi: Vietnamese diacritics, CJK.
        assert_eq!(winansi_byte('ế'), None);
        assert_eq!(winansi_byte('đ'), None);
        assert_eq!(winansi_byte('中'), None);
    }

    #[test]
    fn wrap_text_respects_limit() {
        let text = "one two three four five six seven eight nine ten \
                    eleven twelve thirteen fourteen fifteen sixteen";
        let lines = wrap_text(text, 20);
        assert!(lines.len() > 1);
        assert!(lines.iter().all(|l| l.chars().count() <= 20));
        assert_eq!(lines.join(" "), text);
        // A single over-long word is hard-split, never overflowing.
        let long = "x".repeat(200);
        let lines = wrap_text(&long, 88);
        assert!(lines.iter().all(|l| l.chars().count() <= 88));
        assert_eq!(lines.concat(), long);
    }

    #[test]
    fn sheet_name_sanitizing() {
        let mut used = Vec::new();
        assert_eq!(sanitize_sheet_name("Bad:Name/Here", &mut used), "Bad_Name_Here");
        assert_eq!(sanitize_sheet_name("a[b]c*d?e\\f", &mut used), "a_b_c_d_e_f");
        assert_eq!(sanitize_sheet_name("", &mut used), "Sheet");
        // Duplicates (even differing only by case) get a suffix.
        assert_eq!(sanitize_sheet_name("Data", &mut used), "Data");
        assert_eq!(sanitize_sheet_name("data", &mut used), "data_2");
        // Over-long names truncate to Excel's 31-char limit.
        let long = "x".repeat(40);
        assert_eq!(sanitize_sheet_name(&long, &mut used).chars().count(), 31);
    }

    #[test]
    fn col_ref_letters() {
        assert_eq!(col_ref(0), "A");
        assert_eq!(col_ref(25), "Z");
        assert_eq!(col_ref(26), "AA");
        assert_eq!(col_ref(27), "AB");
        assert_eq!(col_ref(51), "AZ");
        assert_eq!(col_ref(52), "BA");
    }
}
