//! Document generation tools — `create_docx`, `create_xlsx`, `create_pdf`.
//!
//! The knowledge base can *read* DOCX and PDF; these tools close the
//! loop by producing documents from structured arguments.
//!
//! * DOCX / XLSX are hand-built OOXML packages (a zip of XML parts,
//!   written with the `zip` crate already used to read DOCX). XML is
//!   UTF-8 end to end, so Vietnamese — and any other script — works.
//! * PDF is written with `lopdf` using the standard Type1 fonts
//!   (Helvetica / Helvetica-Bold). Those fonts are WinAnsi-encoded:
//!   text outside the WinAnsi repertoire (Latin-1 plus the usual
//!   CP1252 punctuation) is REJECTED with a clear error before a
//!   single byte is written — never emitted as mojibake. Embedded-font
//!   PDF support is a follow-on; `create_docx` is the full-Unicode
//!   path today. (The repo bundles no usable TTF to embed.)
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
// create_pdf (lopdf, standard Type1 fonts — WinAnsi-encoded)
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

fn pdf_charset_error(offenders: &[char]) -> ToolError {
    let list: Vec<String> = offenders
        .iter()
        .map(|c| format!("'{c}' (U+{:04X})", *c as u32))
        .collect();
    ToolError::Encoding(format!(
        "create_pdf cannot render these characters: {}. \
         The standard PDF fonts used here are WinAnsi-encoded (Latin-1 plus common punctuation), \
         so Vietnamese and other non-Latin-1 text is not supported yet — embedded-font support \
         is a follow-on. Use create_docx for full-Unicode documents.",
        list.join(", ")
    ))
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

struct PdfLine {
    bytes: Vec<u8>,
    bold: bool,
    size: i64,
    baseline: i64,
}

/// Place one laid-out line, starting a new page when it would cross
/// the bottom margin. `y` is the top cursor of the current page.
fn pdf_place(
    pages: &mut Vec<Vec<PdfLine>>,
    y: &mut i64,
    text: &str,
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
            bytes: winansi_encode(text),
            bold,
            size,
            baseline,
        });
    *y -= leading;
}

/// Lay the document out into pages of positioned lines. Validates the
/// WinAnsi charset of ALL text before laying out anything, so a bad
/// paragraph fails the whole call rather than half a document.
fn layout_pdf(
    title: Option<&str>,
    paragraphs: &[String],
) -> Result<Vec<Vec<PdfLine>>, ToolError> {
    let mut offenders: Vec<char> = Vec::new();
    if let Some(t) = title {
        winansi_offenders(t, &mut offenders);
    }
    for p in paragraphs {
        winansi_offenders(p, &mut offenders);
    }
    if !offenders.is_empty() {
        return Err(pdf_charset_error(&offenders));
    }

    let mut pages: Vec<Vec<PdfLine>> = vec![Vec::new()];
    let mut y: i64 = PDF_PAGE_H - PDF_MARGIN; // top cursor of the current page

    if let Some(t) = title {
        for line in wrap_text(&t.replace('\t', "    "), PDF_TITLE_MAX_CHARS) {
            pdf_place(
                &mut pages,
                &mut y,
                &line,
                true,
                PDF_TITLE_SIZE,
                PDF_TITLE_LEADING,
            );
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
            for line in wrap_text(seg, PDF_BODY_MAX_CHARS) {
                pdf_place(
                    &mut pages,
                    &mut y,
                    &line,
                    false,
                    PDF_BODY_SIZE,
                    PDF_BODY_LEADING,
                );
            }
        }
    }
    Ok(pages)
}

fn build_pdf(title: Option<&str>, paragraphs: &[String]) -> Result<Vec<u8>, ToolError> {
    use lopdf::content::{Content, Operation};
    use lopdf::{dictionary, Document, Object, Stream};

    let pages_lines = layout_pdf(title, paragraphs)?;

    let mut doc = Document::with_version("1.4");
    let pages_id = doc.new_object_id();
    let font_body = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
        "Encoding" => Object::Name(b"WinAnsiEncoding".to_vec()),
    });
    let font_bold = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica-Bold",
        "Encoding" => Object::Name(b"WinAnsiEncoding".to_vec()),
    });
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
            ops.push(Operation::new(
                "Tj",
                vec![Object::string_literal(line.bytes.clone())],
            ));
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
        "Create a PDF (A4, Helvetica) from an optional title and plain-text \
         paragraphs, with word wrap and page breaks. LIMIT: the standard PDF \
         fonts are WinAnsi-encoded, so only Latin-1 text plus common \
         punctuation is supported — Vietnamese or other non-Latin-1 text is \
         rejected with an error (use create_docx for full Unicode). \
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
                    "description": "Body paragraphs (Latin-1 / WinAnsi characters only)"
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

    #[tokio::test]
    async fn pdf_rejects_non_winansi_text() {
        let root = TestRoot::new();
        let err = CreatePdf
            .execute(serde_json::json!({
                "path": "docs/viet.pdf",
                "paragraphs": ["Tiếng Việt có dấu đầy đủ."]
            }))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("create_docx"), "got: {msg}");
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
