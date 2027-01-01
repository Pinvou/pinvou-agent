//! 服务端可移植文档解析器。它只依赖本机可发现的通用命令，不依赖 Tauri。

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use calamine::{Data, Reader, open_workbook_auto};
use encoding_rs::{GB18030, UTF_16BE, UTF_16LE};
use wait_timeout::ChildExt;

const MAX_PARSE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_EXTRACTED_TEXT_BYTES: usize = 64 * 1024 * 1024;
const EXTERNAL_PARSER_TIMEOUT: Duration = Duration::from_secs(120);
/// Cap on parse warnings kept per document. Warnings are stored in full as
/// JSON and shipped with every list/status response, while clients show only
/// the first one; without a cap, a hostile workbook with hundreds of sheets
/// could bloat every response. Overflow folds into a single summary tail entry
/// without losing the fact that "there is more".
const MAX_PARSE_WARNINGS: usize = 5;
/// Maximum characters per stored warning so hostile sheet names or parser
/// error payloads cannot bloat list/status responses or carry control chars.
const MAX_PARSE_WARNING_CHARS: usize = 400;

fn sanitize_parse_warning(raw: &str) -> String {
    raw.chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(MAX_PARSE_WARNING_CHARS)
        .collect()
}

/// Parse output: extracted text plus partial-index warnings. When warnings are
/// non-empty (e.g. a worksheet was skipped) the index is still usable but only
/// covers part of the file's content; it must surface with the document record
/// and the upload/replace result, never masquerading as a warning-free
/// complete index.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedDocument {
    pub text: String,
    pub warnings: Vec<String>,
}

fn complete_document(text: String) -> ParsedDocument {
    ParsedDocument {
        text,
        warnings: Vec::new(),
    }
}

pub fn parse_document(path: &Path) -> Result<ParsedDocument, String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("读取文件失败: {error}"))?;
    if metadata.len() > MAX_PARSE_BYTES {
        return Err(format!(
            "文件超过 {} MiB 解析上限",
            MAX_PARSE_BYTES / 1024 / 1024
        ));
    }
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "txt" | "md" | "markdown" | "csv" | "tsv" | "json" | "jsonl" | "yaml" | "yml" | "toml"
        | "xml" | "html" | "htm" | "log" | "ini" | "conf" | "rs" | "py" | "js" | "jsx" | "ts"
        | "tsx" | "java" | "c" | "h" | "cpp" | "hpp" | "go" | "sh" | "ps1" | "sql" => {
            read_text(path).map(complete_document)
        }
        "xlsx" | "xls" | "xlsb" | "ods" => {
            parse_spreadsheet(path).map(|(text, warnings)| ParsedDocument { text, warnings })
        }
        "pdf" => {
            run_text_command("pdftotext", &[path.as_os_str(), "-".as_ref()]).map(complete_document)
        }
        "doc" | "docx" | "odt" | "rtf" | "ppt" | "pptx" | "odp" | "epub" => {
            parse_office(path, &ext).map(complete_document)
        }
        "png" | "jpg" | "jpeg" | "bmp" | "tif" | "tiff" | "webp" => {
            parse_image_ocr(path).map(complete_document)
        }
        _ => Err(format!("暂不支持解析 .{ext} 文件")),
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    if crate::looks_like_secret_material(&bytes) {
        return Err("检测到私钥内容，已拒绝读取和索引".to_string());
    }
    decode_text_bytes(bytes)
}

fn decode_text_bytes(bytes: Vec<u8>) -> Result<String, String> {
    if let Some(payload) = bytes.strip_prefix(&[0xff, 0xfe]) {
        return decode_utf16(UTF_16LE, payload);
    }
    if let Some(payload) = bytes.strip_prefix(&[0xfe, 0xff]) {
        return decode_utf16(UTF_16BE, payload);
    }
    if bytes.len() >= 4 && bytes.len().is_multiple_of(2) {
        let pairs = bytes.len() / 2;
        let even_zeroes = bytes.iter().step_by(2).filter(|byte| **byte == 0).count();
        let odd_zeroes = bytes
            .iter()
            .skip(1)
            .step_by(2)
            .filter(|byte| **byte == 0)
            .count();
        if odd_zeroes * 4 >= pairs && even_zeroes * 16 <= pairs {
            return decode_utf16(UTF_16LE, &bytes);
        }
        if even_zeroes * 4 >= pairs && odd_zeroes * 16 <= pairs {
            return decode_utf16(UTF_16BE, &bytes);
        }
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok(text),
        Err(error) => {
            let bytes = error.into_bytes();
            let (decoded, _, had_errors) = GB18030.decode(&bytes);
            if had_errors {
                Err("文件既不是 UTF-8，也无法按 GB18030 解码".to_string())
            } else {
                Ok(decoded.into_owned())
            }
        }
    }
}

fn decode_utf16(encoding: &'static encoding_rs::Encoding, bytes: &[u8]) -> Result<String, String> {
    let (decoded, _, had_errors) = encoding.decode(bytes);
    if had_errors {
        Err("UTF-16 文本编码无效".to_string())
    } else {
        Ok(decoded.into_owned())
    }
}

fn parse_office(path: &Path, extension: &str) -> Result<String, String> {
    if matches!(extension, "ppt" | "pptx" | "odp") {
        return libreoffice_presentation_text(path);
    }
    let pandoc = || {
        run_text_command(
            "pandoc",
            &[path.as_os_str(), "-t".as_ref(), "plain".as_ref()],
        )
    };
    if extension == "epub" {
        return pandoc();
    }
    pandoc().or_else(|pandoc_error| {
        libreoffice_text(path)
            .map_err(|office_error| format!("pandoc: {pandoc_error}; LibreOffice: {office_error}"))
    })
}

fn libreoffice_text(path: &Path) -> Result<String, String> {
    let (_staging, output) = libreoffice_convert(path, "txt:Text (encoded):UTF8", "txt")?;
    read_text(&output)
}

fn libreoffice_presentation_text(path: &Path) -> Result<String, String> {
    let (_staging, output) = libreoffice_convert(path, "pdf", "pdf")?;
    run_text_command("pdftotext", &[output.as_os_str(), "-".as_ref()])
}

fn libreoffice_convert(
    path: &Path,
    target: &str,
    extension: &str,
) -> Result<(tempfile::TempDir, std::path::PathBuf), String> {
    let staging = tempfile::tempdir().map_err(|error| error.to_string())?;
    let output = staging
        .path()
        .join(
            path.file_stem()
                .ok_or_else(|| "Office 文档文件名无效".to_string())?,
        )
        .with_extension(extension);
    run_bounded_command(
        "soffice",
        &[
            "--headless".as_ref(),
            "--convert-to".as_ref(),
            target.as_ref(),
            "--outdir".as_ref(),
            staging.path().as_os_str(),
            path.as_os_str(),
        ],
    )?;
    if !output.is_file() {
        return Err(format!("LibreOffice 未生成 .{extension} 转换结果"));
    }
    Ok((staging, output))
}

fn parse_spreadsheet(path: &Path) -> Result<(String, Vec<String>), String> {
    let mut workbook = open_workbook_auto(path).map_err(|error| error.to_string())?;
    let sheets = workbook.sheet_names().to_vec();
    let mut output = String::new();
    let mut warnings = Vec::new();
    let mut skipped_sheets = 0usize;
    for sheet in sheets {
        let range = match workbook.worksheet_range(&sheet) {
            Ok(range) => range,
            Err(error) => {
                // A rejected sheet is skipped loudly and the remaining sheets
                // stay searchable; warnings surface with the parsed document.
                skipped_sheets += 1;
                if warnings.len() < MAX_PARSE_WARNINGS {
                    warnings.push(sanitize_parse_warning(&format!(
                        "Worksheet {sheet} was skipped: {error}"
                    )));
                }
                continue;
            }
        };
        output.push_str("\n## ");
        output.push_str(&sheet);
        output.push('\n');
        for row in range.rows() {
            let cells = row.iter().map(cell_text).collect::<Vec<_>>();
            output.push_str(&cells.join("\t"));
            output.push('\n');
            if output.len() > MAX_EXTRACTED_TEXT_BYTES {
                return Err(format!(
                    "解析文本超过 {} MiB 上限",
                    MAX_EXTRACTED_TEXT_BYTES / 1024 / 1024
                ));
            }
        }
    }
    if skipped_sheets > warnings.len() {
        let remaining = skipped_sheets - warnings.len();
        warnings.push(format!("...and {remaining} more sheet(s) skipped"));
    }
    Ok((output, warnings))
}

fn cell_text(value: &Data) -> String {
    match value {
        Data::Empty => String::new(),
        // calamine 0.40 起 ODS 错误单元格不再伪装成 Data::String，而是
        // Data::Error(CellErrorType)。按错误渲染其标记（"#DIV/0!" 等；未识别
        // 的本地化错误文本经 CellErrorType::Other 原样保留），使错误在抽取
        // 文本中保持可见，不再把错误单元格当普通字符串。
        Data::Error(_) => value.to_string(),
        _ => value.to_string(),
    }
}

fn parse_image_ocr(path: &Path) -> Result<String, String> {
    let first = run_text_command(
        "tesseract",
        &[
            path.as_os_str(),
            "stdout".as_ref(),
            "-l".as_ref(),
            "chi_sim+eng".as_ref(),
        ],
    );
    first.or_else(|_| run_text_command("tesseract", &[path.as_os_str(), "stdout".as_ref()]))
}

fn run_text_command(program: &str, args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let stdout = run_bounded_command(program, args)?;
    let text = String::from_utf8_lossy(&stdout).trim().to_string();
    if text.is_empty() {
        Err(format!("{program} 未提取到文本"))
    } else {
        Ok(text)
    }
}

fn run_bounded_command(program: &str, args: &[&std::ffi::OsStr]) -> Result<Vec<u8>, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("无法运行 {program}: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| format!("无法读取 {program} 输出"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| format!("无法读取 {program} 错误输出"))?;
    let stdout_reader = std::thread::spawn(move || read_bounded(stdout));
    let stderr_reader = std::thread::spawn(move || read_bounded(stderr));
    let status = match child
        .wait_timeout(EXTERNAL_PARSER_TIMEOUT)
        .map_err(|error| format!("等待 {program} 失败: {error}"))?
    {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(format!(
                "{program} 解析超过 {} 秒，已终止",
                EXTERNAL_PARSER_TIMEOUT.as_secs()
            ));
        }
    };
    let stdout = stdout_reader
        .join()
        .map_err(|_| format!("读取 {program} 输出的线程异常结束"))?
        .map_err(|error| format!("读取 {program} 输出失败: {error}"))?;
    let stderr = stderr_reader
        .join()
        .map_err(|_| format!("读取 {program} 错误输出的线程异常结束"))?
        .map_err(|error| format!("读取 {program} 错误输出失败: {error}"))?;
    if stdout.len() > MAX_EXTRACTED_TEXT_BYTES {
        return Err(format!(
            "{program} 提取文本超过 {} MiB 上限",
            MAX_EXTRACTED_TEXT_BYTES / 1024 / 1024
        ));
    }
    if !status.success() {
        return Err(format!(
            "{program} 解析失败: {}",
            String::from_utf8_lossy(&stderr).trim()
        ));
    }
    Ok(stdout)
}

fn read_bounded(mut reader: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_EXTRACTED_TEXT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Byte-level xlsx test fixtures shared by the partial-index tests in parser
/// and service, avoiding duplicated zip assembly code. Built the same way as
/// the app's spreadsheet_structure test (stored entries, no shared strings).
#[cfg(test)]
pub(crate) mod test_fixtures {
    use std::io::{Cursor, Write as _};
    use std::path::Path;
    use zip::write::SimpleFileOptions;

    pub(crate) const XLSX_CONTENT_TYPES: &str = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;

    pub(crate) const ROOT_RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    // Hostile sheet with an overflowing row number (4294967295): calamine 0.40
    // (hardened since 0.39) refuses to read the whole sheet, triggering the
    // "skip + warn" path.
    pub(crate) const OVERFLOW_SHEET_XML: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="4294967295"><c r="XFD4294967295"><v>2</v></c></row></sheetData></worksheet>"#;

    pub(crate) const GOOD_SHEET_XML: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row></sheetData></worksheet>"#;

    /// sheets: (name, relationship id) pairs, in workbook order.
    pub(crate) fn workbook_xml(sheets: &[(&str, &str)]) -> String {
        let entries = sheets
            .iter()
            .enumerate()
            .map(|(index, (name, rel_id))| {
                format!(
                    r#"<sheet name="{name}" sheetId="{}" r:id="{rel_id}"/>"#,
                    index + 1
                )
            })
            .collect::<String>();
        format!(
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{entries}</sheets></workbook>"#
        )
    }

    /// rels: (relationship id, worksheet target) pairs.
    pub(crate) fn workbook_rels_xml(rels: &[(&str, &str)]) -> String {
        let entries = rels
            .iter()
            .map(|(id, target)| {
                format!(
                    r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{target}"/>"#
                )
            })
            .collect::<String>();
        format!(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{entries}</Relationships>"#
        )
    }

    pub(crate) fn xlsx_bytes(files: &[(&str, &str)]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut bytes);
            let options = SimpleFileOptions::default();
            for (path, content) in files {
                zip.start_file(path, options).unwrap();
                zip.write_all(content.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }
        bytes.into_inner()
    }

    pub(crate) fn write_xlsx(dir: &Path, name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, xlsx_bytes(files)).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::test_fixtures::{
        GOOD_SHEET_XML, OVERFLOW_SHEET_XML, ROOT_RELS, XLSX_CONTENT_TYPES, workbook_rels_xml,
        workbook_xml, write_xlsx,
    };
    use super::{cell_text, decode_text_bytes, parse_spreadsheet};
    use calamine::{CellErrorType, Data};

    #[test]
    fn decodes_utf16_with_bom_and_without_bom_when_byte_order_is_clear() {
        assert_eq!(
            decode_text_bytes(vec![0xff, 0xfe, b'A', 0, b'B', 0]).unwrap(),
            "AB"
        );
        assert_eq!(decode_text_bytes(vec![0, b'A', 0, b'B']).unwrap(), "AB");
    }

    #[test]
    fn renders_error_cells_as_their_markers_not_plain_strings() {
        // calamine 0.40 起 ODS 错误单元格由 Data::Error 承载；钉住 cell_text
        // 按错误标记渲染（含本地化文本经 Other 原样保留），防止后续重构把它
        // 退化成空串或丢弃。
        assert_eq!(cell_text(&Data::Error(CellErrorType::Div0)), "#DIV/0!");
        assert_eq!(cell_text(&Data::Error(CellErrorType::NA)), "#N/A");
        assert_eq!(cell_text(&Data::Error(CellErrorType::Ref)), "#REF!");
        assert_eq!(
            cell_text(&Data::Error(CellErrorType::Other(
                "#ERR! 本地化文本".to_string()
            ))),
            "#ERR! 本地化文本"
        );
        assert_eq!(cell_text(&Data::Empty), "");
        assert_eq!(cell_text(&Data::Bool(true)), "true");
    }

    // calamine 0.40 (hardened since 0.39 by RUSTSEC-2026-0628) refuses to read
    // a whole sheet with overflowing row numbers, while 0.38 still extracts
    // well-formed cells. One hostile sheet must not fail the whole document:
    // the parser skips it loudly (matching the overflow semantics of the
    // pinvou3-app ingest_office) and the remaining well-formed worksheets are
    // still extracted, and the skip must surface as a warning in the parse
    // output rather than only being written to stderr.
    #[test]
    fn overflow_row_sheet_is_skipped_with_a_warning_and_well_formed_sheets_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_xlsx(
            dir.path(),
            "overflow.xlsx",
            &[
                ("[Content_Types].xml", XLSX_CONTENT_TYPES),
                ("_rels/.rels", ROOT_RELS),
                (
                    "xl/workbook.xml",
                    workbook_xml(&[("broken", "rId1"), ("good", "rId2")]).as_str(),
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    workbook_rels_xml(&[
                        ("rId1", "worksheets/sheet1.xml"),
                        ("rId2", "worksheets/sheet2.xml"),
                    ])
                    .as_str(),
                ),
                ("xl/worksheets/sheet1.xml", OVERFLOW_SHEET_XML),
                ("xl/worksheets/sheet2.xml", GOOD_SHEET_XML),
            ],
        );

        let (text, warnings) = parse_spreadsheet(&path).unwrap();
        assert!(
            text.contains("## good"),
            "well-formed sheet must survive a hostile sibling sheet: {text}"
        );
        assert!(text.contains("42"), "good sheet cells must extract: {text}");
        assert!(
            !text.contains("## broken"),
            "the hostile sheet must be skipped, not rendered as an empty sheet: {text}"
        );
        assert_eq!(
            warnings.len(),
            1,
            "the skipped sheet must surface as a warning: {warnings:?}"
        );
        assert!(
            warnings[0].contains("broken"),
            "the warning must name the skipped sheet: {warnings:?}"
        );
    }

    // A fully readable workbook is the baseline: it carries no warnings, and
    // the replace completeness gate relies on that to judge "the old index is
    // complete".
    #[test]
    fn fully_readable_workbook_completes_without_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_xlsx(
            dir.path(),
            "complete.xlsx",
            &[
                ("[Content_Types].xml", XLSX_CONTENT_TYPES),
                ("_rels/.rels", ROOT_RELS),
                (
                    "xl/workbook.xml",
                    workbook_xml(&[("only", "rId1")]).as_str(),
                ),
                (
                    "xl/_rels/workbook.xml.rels",
                    workbook_rels_xml(&[("rId1", "worksheets/sheet1.xml")]).as_str(),
                ),
                ("xl/worksheets/sheet1.xml", GOOD_SHEET_XML),
            ],
        );

        let (text, warnings) = parse_spreadsheet(&path).unwrap();
        assert!(text.contains("42"), "the only sheet must extract: {text}");
        assert!(
            warnings.is_empty(),
            "a fully readable workbook must not carry warnings: {warnings:?}"
        );
    }

    #[test]
    fn warnings_are_capped_at_creation_with_a_truncation_summary() {
        let dir = tempfile::tempdir().unwrap();
        let mut files: Vec<(&str, &str)> = vec![
            ("[Content_Types].xml", XLSX_CONTENT_TYPES),
            ("_rels/.rels", ROOT_RELS),
        ];
        let mut sheets = Vec::new();
        let mut rels = Vec::new();
        let mut worksheets = Vec::new();
        for n in 1..=7 {
            sheets.push((format!("s{n}"), format!("rId{n}")));
            rels.push((format!("rId{n}"), format!("worksheets/sheet{n}.xml")));
            worksheets.push((
                format!("xl/worksheets/sheet{n}.xml"),
                OVERFLOW_SHEET_XML.to_string(),
            ));
        }
        let workbook = workbook_xml(
            &sheets
                .iter()
                .map(|(name, rel)| (name.as_str(), rel.as_str()))
                .collect::<Vec<_>>(),
        );
        let rels_xml = workbook_rels_xml(
            &rels
                .iter()
                .map(|(id, target)| (id.as_str(), target.as_str()))
                .collect::<Vec<_>>(),
        );
        files.push(("xl/workbook.xml", workbook.as_str()));
        files.push(("xl/_rels/workbook.xml.rels", rels_xml.as_str()));
        for (path, xml) in &worksheets {
            files.push((path.as_str(), xml.as_str()));
        }
        let path = write_xlsx(dir.path(), "overflow-many.xlsx", &files);

        let (text, warnings) = parse_spreadsheet(&path).unwrap();
        assert!(text.is_empty(), "every sheet was skipped: {text}");
        assert_eq!(
            warnings.len(),
            super::MAX_PARSE_WARNINGS + 1,
            "the cap must keep the vector bounded: {warnings:?}"
        );
        assert!(
            warnings
                .last()
                .is_some_and(|entry| entry.contains("...and 2 more sheet(s) skipped")),
            "the truncation must leave a summary tail entry: {warnings:?}"
        );
        assert!(
            warnings[0].contains("s1"),
            "the kept entries must still name real skipped sheets: {warnings:?}"
        );
    }

    #[test]
    fn hostile_sheet_names_produce_bounded_control_free_warnings() {
        let dir = tempfile::tempdir().unwrap();
        let mut files: Vec<(&str, &str)> = vec![
            ("[Content_Types].xml", XLSX_CONTENT_TYPES),
            ("_rels/.rels", ROOT_RELS),
        ];
        let long_prefix = format!("{}{}", "表".repeat(200), "A".repeat(2000));
        let names = [
            format!("{long_prefix}&#10;first"),
            "bad&#10;sheet&#13;name".to_string(),
            "s3".to_string(),
            "s4".to_string(),
            "s5".to_string(),
            "s6".to_string(),
            "s7".to_string(),
            "s8".to_string(),
        ];
        let mut sheets = Vec::new();
        let mut rels = Vec::new();
        let mut worksheets = Vec::new();
        for (index, name) in names.iter().enumerate() {
            let n = index + 1;
            sheets.push((name.as_str(), format!("rId{n}")));
            rels.push((format!("rId{n}"), format!("worksheets/sheet{n}.xml")));
            worksheets.push((
                format!("xl/worksheets/sheet{n}.xml"),
                OVERFLOW_SHEET_XML.to_string(),
            ));
        }
        let sheet_refs: Vec<(&str, &str)> = sheets
            .iter()
            .map(|(name, rel)| (*name, rel.as_str()))
            .collect();
        let workbook = workbook_xml(&sheet_refs);
        let rel_refs: Vec<(&str, &str)> = rels
            .iter()
            .map(|(id, target)| (id.as_str(), target.as_str()))
            .collect();
        let rels_xml = workbook_rels_xml(&rel_refs);
        files.push(("xl/workbook.xml", workbook.as_str()));
        files.push(("xl/_rels/workbook.xml.rels", rels_xml.as_str()));
        for (path, xml) in &worksheets {
            files.push((path.as_str(), xml.as_str()));
        }
        let path = write_xlsx(dir.path(), "hostile-names.xlsx", &files);

        let (text, warnings) = parse_spreadsheet(&path).unwrap();
        assert!(text.is_empty(), "every sheet was skipped: {text}");
        assert_eq!(warnings.len(), super::MAX_PARSE_WARNINGS + 1);
        for entry in &warnings[..super::MAX_PARSE_WARNINGS] {
            assert!(entry.chars().count() <= super::MAX_PARSE_WARNING_CHARS);
            assert!(
                !entry.chars().any(char::is_control),
                "control char in {entry:?}"
            );
        }
        assert_eq!(
            warnings.last().map(String::as_str),
            Some("...and 3 more sheet(s) skipped")
        );
    }
}
