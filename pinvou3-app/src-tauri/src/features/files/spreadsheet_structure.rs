//! XLSX-only structural metadata extraction.
//!
//! Calamine intentionally exposes cell values rather than presentation styles.
//! Some spreadsheets encode essential meaning in fill colors or merged
//! regions, so retain those OOXML facts as compact text annotations. Formula
//! extraction stays on calamine so shared formulas are expanded correctly.

use quick_xml::escape::unescape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Seek};

const MAX_STYLE_CELLS: usize = 4_096;
const MAX_MERGED_RANGES: usize = 1_024;
const MAX_XML_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
/// The formula-span prescan decompresses XML per sheet; each sheet is bounded
/// by `MAX_XML_ENTRY_BYTES` and the total is capped too, so many sheets at
/// 32 MiB each cannot cause unbounded decompression/scanning. Exceeding it is
/// fail-closed.
const MAX_FORMULA_PRESCAN_BYTES: u64 = 64 * 1024 * 1024;
/// calamine coordinate grid cap (1-based max row/column), mirroring its
/// get_row/get_row_column.
const MAX_EXCEL_ROWS: u64 = 1_048_576;
const MAX_EXCEL_COLUMNS: u64 = 16_384;

/// 上限单个工作表公式格张成面积。calamine 的 `worksheet_formula` 会按公式格
/// `r` 属性极值把 `Range<String>` 物化成稠密网格（`Range::from_sparse`），
/// 恶意文件两个对角公式格即可触发 PB 级单次分配并 abort 宿主进程，必须在
/// 调用前按内容预扫跨度。
pub(super) const MAX_FORMULA_SPAN_CELLS: u64 = 4 * 1024 * 1024;

#[derive(Debug, Default)]
struct Fill {
    pattern: Option<String>,
    foreground: Option<String>,
    background: Option<String>,
}

impl Fill {
    fn label(&self) -> Option<String> {
        let pattern = self.pattern.as_deref().unwrap_or("none");
        if pattern == "none" {
            return None;
        }
        let mut parts = Vec::new();
        if let Some(color) = &self.foreground {
            parts.push(format!("fill {color}"));
        } else if let Some(color) = &self.background {
            parts.push(format!("background {color}"));
        } else {
            parts.push(format!("fill pattern {pattern}"));
        }
        if pattern != "none" && pattern != "solid" {
            parts.push(format!("pattern {pattern}"));
        }
        Some(flatten_text(&parts.join(", ")))
    }
}

#[derive(Debug, Default)]
struct SheetAnnotations {
    fills: BTreeMap<String, Vec<String>>,
    merged_ranges: Vec<String>,
    style_cells_truncated: bool,
    merges_truncated: bool,
}

pub(super) fn xlsx_structure_annotations(bytes: &[u8]) -> Result<Option<String>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("打开 XLSX 结构失败: {error}"))?;
    let indices = normalized_zip_indices(&archive);
    let mut scanned_bytes = 0u64;
    let (base, workbook_name) = workbook_location(&mut archive, &indices, &mut scanned_bytes)?;
    let workbook = read_zip_text_at(
        &mut archive,
        &indices,
        &format!("{base}{workbook_name}"),
        &mut scanned_bytes,
    )?
    .ok_or_else(|| "XLSX 缺少 workbook.xml".to_string())?;
    let relationships = read_zip_text_at(
        &mut archive,
        &indices,
        &format!("{base}_rels/{workbook_name}.rels"),
        &mut scanned_bytes,
    )?
    .ok_or_else(|| "XLSX 缺少 workbook relationships".to_string())?;
    let style_fills = read_zip_text_at(
        &mut archive,
        &indices,
        &format!("{base}styles.xml"),
        &mut scanned_bytes,
    )?
    .map(|styles| parse_style_fills(&styles))
    .transpose()?
    .unwrap_or_default();
    let relationship_targets = parse_relationship_targets(&relationships)?;
    let sheets = parse_sheets(&workbook)?;

    let mut rendered = String::new();
    for (sheet_name, relationship_id) in sheets {
        let (target, _) = relationship_targets
            .get(&relationship_id)
            .ok_or_else(|| format!("XLSX 工作表缺少关系: {relationship_id}"))?;
        let path = sheet_zip_path(&base, target);
        let xml = read_zip_text_at(&mut archive, &indices, &path, &mut scanned_bytes)?
            .ok_or_else(|| format!("XLSX 工作表 XML 缺失或路径歧义: {path}"))?;
        let annotations = parse_sheet_annotations(&xml, &style_fills)?;
        if annotations.fills.is_empty() && annotations.merged_ranges.is_empty() {
            continue;
        }
        rendered.push_str("### 工作表结构：");
        rendered.push_str(&flatten_text(&sheet_name));
        rendered.push('\n');
        for (fill, cells) in annotations.fills {
            rendered.push_str("- ");
            rendered.push_str(&fill);
            rendered.push_str(": ");
            rendered.push_str(&cells.join(", "));
            rendered.push('\n');
        }
        if annotations.style_cells_truncated {
            rendered.push_str("- 填充单元格过多，以上列表已截断\n");
        }
        if !annotations.merged_ranges.is_empty() {
            rendered.push_str("- 合并区域: ");
            rendered.push_str(&annotations.merged_ranges.join(", "));
            rendered.push('\n');
        }
        if annotations.merges_truncated {
            rendered.push_str("- 合并区域过多，以上列表已截断\n");
        }
        rendered.push('\n');
    }

    Ok((!rendered.is_empty()).then_some(rendered))
}

/// Span sentinel for a single sheet's XML read/parse failure: with
/// `saturating_mul` it always exceeds `MAX_FORMULA_SPAN_CELLS`, rejecting only
/// that sheet without polluting healthy sibling sheets.
const OVER_CAP_FORMULA_SPAN: (u64, u64) = (u64::MAX, u64::MAX);

/// Mirrors calamine `normalize_zip_path`: `\` → `/`, ASCII lowercase.
fn normalize_zip_path(path: &[u8]) -> Vec<u8> {
    path.iter()
        .map(|&byte| match byte {
            b'\\' => b'/',
            _ => byte.to_ascii_lowercase(),
        })
        .collect()
}

/// Normalized path → zip entry index. When one normalized key maps to several
/// zip entries the value is `None` (ambiguous collision), and callers must
/// fail closed rather than silently picking one to read.
fn normalized_zip_indices<R: Read + Seek>(
    archive: &zip::ZipArchive<R>,
) -> HashMap<Vec<u8>, Option<usize>> {
    let mut indices: HashMap<Vec<u8>, Option<usize>> = HashMap::new();
    for (index, name) in archive.file_names_raw().enumerate() {
        indices
            .entry(normalize_zip_path(name))
            .and_modify(|slot| *slot = None)
            .or_insert(Some(index));
    }
    indices
}

fn lookup_zip_index(indices: &HashMap<Vec<u8>, Option<usize>>, path: &str) -> Option<usize> {
    match indices.get(&normalize_zip_path(path.as_bytes())) {
        Some(Some(index)) => Some(*index),
        _ => None,
    }
}

/// Per-sheet formula-cell span `(rows, cols)` (indexed by flattened sheet
/// name). `None` means only a GLOBAL prescan failure (not a zip, root
/// `.rels`/`workbook.xml`/workbook rels read or parse failure, global path
/// collision ambiguity, unclosed `workbook.xml`, flattened sheet-name key
/// collision, etc.). A missing single-sheet XML, path collision, per-sheet
/// over-limit, parse failure, or exhausted cumulative decompression budget
/// only writes the `OVER_CAP_FORMULA_SPAN` sentinel for that sheet's key
/// (after the budget is exhausted the remaining unread sheets are also not
/// decompressed and each gets the sentinel), never touching healthy sheets
/// already scanned; non-worksheet relationships (chartsheet etc.) also get
/// the sentinel (their value path usually fails and skips first, never
/// requesting formulas).
/// Callers under `is_xlsx` must treat `None` as whole-workbook fail-closed.
pub(super) fn xlsx_formula_span_limits(bytes: &[u8]) -> Option<HashMap<String, (u64, u64)>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let indices = normalized_zip_indices(&archive);
    let mut scanned_bytes = 0u64;
    let (base, workbook_name) =
        workbook_location(&mut archive, &indices, &mut scanned_bytes).ok()?;
    let workbook = read_global_zip_text(
        &mut archive,
        &indices,
        &format!("{base}{workbook_name}"),
        &mut scanned_bytes,
    )?;
    let relationships = read_global_zip_text(
        &mut archive,
        &indices,
        &format!("{base}_rels/{workbook_name}.rels"),
        &mut scanned_bytes,
    )?;
    let relationship_targets = parse_relationship_targets(&relationships).ok()?;
    let mut limits = HashMap::new();
    for (sheet_name, relationship_id) in parse_sheets(&workbook).ok()? {
        let key = flatten_text(&sheet_name);
        let span = worksheet_span(
            &mut archive,
            &indices,
            &base,
            relationship_targets.get(&relationship_id),
            &mut scanned_bytes,
        );
        // Flattened keys must be unique: `A\nB` and `A B` collapse to the same
        // key and would inherit the other sheet's span, so duplicate keys
        // always fail closed.
        if limits.insert(key, span).is_some() {
            return None;
        }
    }
    Some(limits)
}

fn sheet_zip_path(base: &str, target: &str) -> String {
    if let Some(absolute) = target.strip_prefix('/') {
        absolute.to_string()
    } else {
        format!("{base}{target}")
    }
}

fn worksheet_span<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    indices: &HashMap<Vec<u8>, Option<usize>>,
    base: &str,
    relationship: Option<&(String, String)>,
    scanned_bytes: &mut u64,
) -> (u64, u64) {
    let Some((target, rel_type)) = relationship else {
        return OVER_CAP_FORMULA_SPAN;
    };
    if !rel_type.ends_with("/worksheet") {
        // chartsheet / macro sheets are not worksheet formula sources; write
        // the sentinel fail-closed.
        return OVER_CAP_FORMULA_SPAN;
    }
    let path = sheet_zip_path(base, target);
    let Some(index) = lookup_zip_index(indices, &path) else {
        return OVER_CAP_FORMULA_SPAN;
    };
    let Ok(xml) = read_zip_entry_capped(archive, index, scanned_bytes) else {
        return OVER_CAP_FORMULA_SPAN;
    };
    formula_cell_span(&xml).unwrap_or(OVER_CAP_FORMULA_SPAN)
}

fn read_global_zip_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    indices: &HashMap<Vec<u8>, Option<usize>>,
    path: &str,
    scanned_bytes: &mut u64,
) -> Option<String> {
    let index = lookup_zip_index(indices, path)?;
    read_zip_entry_capped(archive, index, scanned_bytes).ok()
}

/// Reads XML text by zip index; per-entry cap `MAX_XML_ENTRY_BYTES`, with the
/// cumulative read counted in `scanned_bytes` (exhausted budget fails;
/// truncated text is never parsed as complete XML).
fn read_zip_entry_capped<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    scanned_bytes: &mut u64,
) -> Result<String, String> {
    let remaining_budget = MAX_FORMULA_PRESCAN_BYTES.saturating_sub(*scanned_bytes);
    if remaining_budget == 0 {
        return Err("XLSX 公式预扫累计读取预算耗尽".to_string());
    }
    let file = archive
        .by_index(index)
        .map_err(|error| format!("读取 XLSX 条目失败: {error}"))?;
    let read_limit = remaining_budget.min(MAX_XML_ENTRY_BYTES + 1);
    let mut text = String::new();
    let read_result = file.take(read_limit).read_to_string(&mut text);
    *scanned_bytes = (*scanned_bytes).saturating_add(text.len() as u64);
    read_result.map_err(|error| format!("读取 XLSX XML 失败: {error}"))?;
    if text.len() as u64 > MAX_XML_ENTRY_BYTES {
        return Err(format!(
            "XLSX XML 条目超过 {} MiB 限制",
            MAX_XML_ENTRY_BYTES / 1024 / 1024
        ));
    }
    if *scanned_bytes >= MAX_FORMULA_PRESCAN_BYTES {
        return Err("XLSX 公式预扫累计读取预算耗尽".to_string());
    }
    Ok(text)
}

/// Whether a sheet can safely call `worksheet_formula`. A missing sheet key,
/// missing prescan, or over-cap span all return false (fail-closed).
pub(super) fn formula_span_allows_extraction(
    limits: Option<&HashMap<String, (u64, u64)>>,
    sheet_name: &str,
) -> bool {
    let Some(limits) = limits else {
        return false;
    };
    let Some(&(rows, cols)) = limits.get(&flatten_text(sheet_name)) else {
        return false;
    };
    rows.saturating_mul(cols) <= MAX_FORMULA_SPAN_CELLS
}

/// Mirror of calamine `Xlsx::read_package_relationships`: the workbook
/// location comes from the officeDocument relationship Target before
/// `</Relationships>` in root `_rels/.rels` (leading `/` stripped), returning
/// `(base directory, workbook file name)`; non-standard workbook file names
/// are mirrored too.
fn workbook_location<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    indices: &HashMap<Vec<u8>, Option<usize>>,
    scanned_bytes: &mut u64,
) -> Result<(String, String), String> {
    let root_index = lookup_zip_index(indices, "_rels/.rels").ok_or("_rels/.rels 缺失或歧义")?;
    let root_rels = read_zip_entry_capped(archive, root_index, scanned_bytes)?;
    let mut reader = Reader::from_str(&root_rels);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX 根 relationships 缺少 <Relationships>".to_string()),
            Err(error) => return Err(format!("解析 XLSX 根 relationships 失败: {error}")),
            _ => {}
        }
    }
    let mut target = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationship" => {
                let is_office_document =
                    raw_attr(&element, "Type")?.is_some_and(|relationship_type| {
                        relationship_type.ends_with("/relationships/officeDocument")
                    });
                if is_office_document {
                    if let Some(value) = decoded_attr(&element, "Target")? {
                        target = Some(value);
                    }
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX 根 relationships 未闭合".to_string()),
            Err(error) => return Err(format!("解析 XLSX 根 relationships 失败: {error}")),
            _ => {}
        }
    }
    let target = target.ok_or("XLSX 根 relationships 缺少 officeDocument")?;
    let (directory, name) = match target.rfind('/') {
        Some(index) => {
            let (directory, name) = target.split_at(index + 1);
            (
                directory.strip_prefix('/').unwrap_or(directory).to_string(),
                name.to_string(),
            )
        }
        None => (String::new(), target),
    };
    let workbook_name = if name.is_empty() {
        "workbook.xml".to_string()
    } else {
        name
    };
    Ok((directory, workbook_name))
}

/// Formula-cell bounding-box span `(rows, cols)` inside a worksheet, matching
/// calamine `Range::from_sparse` over the non-empty formula cells emitted by
/// `worksheet_formula`: each `<c>` with a `<f>` position plus every other `<c>`
/// position covered by a preceding non-empty array formula's range. Empty
/// formula elements are conservatively counted at their own `<c>` position;
/// array `ref` corners alone are not positions unless a `<c>` exists there.
/// Mirrors calamine `XlsxCellReader::new` and `next_formula`'s event loop and
/// quick-xml config; any parse/attribute/EOF anomaly returns `None`.
fn formula_cell_span(xml: &str) -> Option<(u64, u64)> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                "dimension" => {
                    let reference = raw_attr(&element, "ref").ok()??;
                    parse_dimension(&reference)?;
                }
                "sheetData" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }

    let mut bounds: Option<(u64, u64, u64, u64)> = None;
    let extend = |bounds: &mut Option<(u64, u64, u64, u64)>, row: u64, col: u64| match bounds {
        Some((min_row, min_col, max_row, max_col)) => {
            *min_row = (*min_row).min(row);
            *min_col = (*min_col).min(col);
            *max_row = (*max_row).max(row);
            *max_col = (*max_col).max(col);
        }
        None => *bounds = Some((row, col, row, col)),
    };
    let mut array_ranges: Vec<((u64, u64), (u64, u64))> = Vec::new();
    let mut row_index = 0u64;
    let mut col_index = 0u64;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "row" => {
                if let Some(r) = raw_attr(&element, "r").ok()? {
                    row_index = parse_row_reference(&r)?;
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "row" => {
                row_index = row_index.checked_add(1)?;
                col_index = 0;
            }
            Ok(Event::Start(element)) if element.local_name().as_ref() == "c" => {
                let pos = if let Some(r) = raw_attr(&element, "r").ok()? {
                    let (row, col) = parse_cell_reference(&r)?;
                    col_index = col;
                    (row, col)
                } else {
                    (row_index, col_index)
                };
                let mut has_formula = false;
                loop {
                    match reader.read_event() {
                        Ok(Event::Start(child)) => match child.local_name().as_ref() {
                            "is" | "v" => {
                                reader.read_to_end(child.name()).ok()?;
                            }
                            "f" => {
                                let mut has_text = false;
                                loop {
                                    match reader.read_event() {
                                        Ok(Event::End(end)) if end.name() == child.name() => break,
                                        Ok(Event::Text(text)) if !text.as_ref().is_empty() => {
                                            has_text = true;
                                        }
                                        Ok(Event::CData(text)) if !text.as_ref().is_empty() => {
                                            has_text = true;
                                        }
                                        Ok(Event::Eof) | Err(_) => return None,
                                        _ => {}
                                    }
                                }
                                let t_attr = raw_attr(&child, "t").ok()?;
                                let ref_attr = raw_attr(&child, "ref").ok()?;
                                if t_attr.as_deref() == Some("shared") {
                                    let si = raw_attr(&child, "si").ok()??;
                                    si.parse::<usize>().ok()?;
                                    if let Some(range) = ref_attr {
                                        parse_dimension(&range)?;
                                    }
                                } else if t_attr.as_deref() == Some("array") {
                                    if let Some(range) = ref_attr {
                                        let range = parse_dimension(&range)?;
                                        if has_text {
                                            array_ranges.push(range);
                                        }
                                    }
                                }
                                has_formula = true;
                            }
                            _ => return None,
                        },
                        Ok(Event::End(child)) if child.local_name().as_ref() == "c" => break,
                        Ok(Event::Eof) | Err(_) => return None,
                        _ => {}
                    }
                }
                let covered_by_array = if array_ranges.is_empty() {
                    false
                } else {
                    array_ranges.retain(|(_, end)| end.0 >= pos.0);
                    array_ranges.iter().any(|(start, end)| {
                        pos.0 >= start.0 && pos.0 <= end.0 && pos.1 >= start.1 && pos.1 <= end.1
                    })
                };
                if has_formula || covered_by_array {
                    extend(&mut bounds, pos.0, pos.1);
                }
                col_index = col_index.checked_add(1)?;
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "sheetData" => {
                return Some(match bounds {
                    Some((min_row, min_col, max_row, max_col)) => {
                        (max_row - min_row + 1, max_col - min_col + 1)
                    }
                    None => (0, 0),
                });
            }
            Ok(Event::Eof) | Err(_) => return None,
            _ => {}
        }
    }
}

/// A1-style reference (optionally with column, or row-only; mirrors calamine
/// `get_row_and_optional_column`) → zero-based `(row, Option<col>)`; out of
/// the XLSX grid or malformed input returns `None`.
fn parse_row_and_optional_column(reference: &str) -> Option<(u64, Option<u64>)> {
    let bytes = reference.as_bytes();
    let len = bytes.len();
    let mut index = 0usize;
    let mut columns = 0u64;
    let mut row = 0u64;
    while index < len {
        match bytes[index] {
            byte @ b'A'..=b'Z' => {
                columns = columns
                    .checked_mul(26)?
                    .checked_add(u64::from(byte - b'A') + 1)?;
            }
            byte @ b'a'..=b'z' => {
                columns = columns
                    .checked_mul(26)?
                    .checked_add(u64::from(byte - b'a') + 1)?;
            }
            byte @ b'0'..=b'9' => {
                row = u64::from(byte - b'0');
                index += 1;
                break;
            }
            _ => return None,
        }
        if columns > MAX_EXCEL_COLUMNS {
            return None;
        }
        index += 1;
    }
    while index < len {
        match bytes[index] {
            byte @ b'0'..=b'9' => {
                row = row.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
            }
            _ => return None,
        }
        if row > MAX_EXCEL_ROWS {
            return None;
        }
        index += 1;
    }
    let row = row.checked_sub(1)?;
    let column = if columns == 0 {
        None
    } else {
        Some(columns.checked_sub(1)?)
    };
    Some((row, column))
}

fn parse_row_reference(reference: &str) -> Option<u64> {
    parse_row_and_optional_column(reference).map(|(row, _)| row)
}

/// A1-style cell reference → zero-based `(row, col)`; missing column,
/// malformed, or out of range returns `None`.
fn parse_cell_reference(reference: &str) -> Option<(u64, u64)> {
    let (row, column) = parse_row_and_optional_column(reference)?;
    Some((row, column?))
}

/// Mirror of calamine `get_dimension`: `start:end` (or a single reference),
/// reversed order is normalized automatically; any invalid corner returns
/// `None`.
fn parse_dimension(dimension: &str) -> Option<((u64, u64), (u64, u64))> {
    let parts: Vec<&str> = dimension.split(':').collect();
    match parts.len() {
        1 => {
            let cell = parse_cell_reference(parts[0])?;
            Some((cell, cell))
        }
        2 => {
            let start = parse_cell_reference(parts[0])?;
            let end = parse_cell_reference(parts[1])?;
            Some((
                (start.0.min(end.0), start.1.min(end.1)),
                (start.0.max(end.0), start.1.max(end.1)),
            ))
        }
        _ => None,
    }
}

/// 注记文本会拼进 ingest 正文「一行 = 一条记录」的行网格，控制空白必须与值
/// 路径同样折叠，防止用字符引用（如 `&#10;`）伪造 `###` 节结构。
pub(super) fn flatten_text(value: &str) -> String {
    value.replace(['\n', '\r', '\t'], " ")
}

fn read_zip_text_at<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    indices: &HashMap<Vec<u8>, Option<usize>>,
    path: &str,
    scanned_bytes: &mut u64,
) -> Result<Option<String>, String> {
    let Some(index) = lookup_zip_index(indices, path) else {
        return Ok(None);
    };
    read_zip_entry_capped(archive, index, scanned_bytes).map(Some)
}

fn attr(element: &BytesStart<'_>, key: &str) -> Option<String> {
    element
        .attributes()
        .with_checks(false)
        .flatten()
        .find(|attribute| attribute.key.local_name().as_ref() == key)
        .and_then(|attribute| {
            attribute
                .normalized_value(XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned())
        })
}

/// Reads a literal attribute name using calamine `raw_attr` semantics (no
/// namespace local-name matching, no entity decoding/whitespace
/// normalization); a malformed or duplicate key returns an error so prescan
/// never disagrees with calamine's last-match attribute reader.
fn raw_attr(element: &BytesStart<'_>, key: &str) -> Result<Option<String>, String> {
    let mut value = None;
    for attribute in element.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| format!("解析 XLSX 属性失败: {error}"))?;
        if attribute.key.as_ref() == key {
            if value.is_some() {
                return Err(format!("XLSX 元素存在重复属性: {key}"));
            }
            value = Some(attribute.value.into_owned());
        }
    }
    Ok(value)
}

/// calamine `decode_attr` semantics: literal attribute name + entity
/// unescaping.
fn decoded_attr(element: &BytesStart<'_>, key: &str) -> Result<Option<String>, String> {
    match raw_attr(element, key)? {
        Some(raw) => unescape(&raw)
            .map(|value| Some(value.into_owned()))
            .map_err(|error| format!("解析 XLSX 属性失败: {error}")),
        None => Ok(None),
    }
}

/// Local-name attribute match (`id` matches `r:id`), raw value. calamine
/// `read_workbook`'s `for attr in e.iter_raw_attrs()` loop overwrites `rel_id`
/// on every match, so the LAST local-name match wins; this must likewise take
/// the last one, not the first.
fn raw_attr_local(element: &BytesStart<'_>, local_name: &str) -> Result<Option<String>, String> {
    let mut value = None;
    for attribute in element.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| format!("解析 XLSX 属性失败: {error}"))?;
        let key = attribute.key.as_ref();
        if key == local_name
            || key
                .strip_suffix(local_name)
                .is_some_and(|prefix| prefix.ends_with(':'))
        {
            value = Some(attribute.value.into_owned());
        }
    }
    Ok(value)
}

fn color(element: &BytesStart<'_>) -> Option<String> {
    if let Some(rgb) = attr(element, "rgb") {
        return normalized_rgb(&rgb);
    }
    for (key, label) in [("indexed", "indexed"), ("theme", "theme"), ("auto", "auto")] {
        if let Some(value) = attr(element, key) {
            return Some(format!("{label}:{value}"));
        }
    }
    None
}

fn normalized_rgb(value: &str) -> Option<String> {
    let normalized = value.trim_start_matches('#');
    if !matches!(normalized.len(), 6 | 8)
        || !normalized.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return None;
    }
    let visible = if normalized.len() == 8 {
        normalized.get(2..)?
    } else {
        normalized
    };
    Some(format!("#{}", visible.to_ascii_uppercase()))
}

/// fill 子元素（patternFill/fgColor/bgColor）应用到当前 fill；不在 `<fill>`
/// 内部时静默忽略（如 dxfs 里的同名词素），无 panic 路径。
fn apply_fill_element(current_fill: &mut Option<Fill>, element: &BytesStart<'_>) {
    let Some(fill) = current_fill.as_mut() else {
        return;
    };
    match element.local_name().as_ref() {
        "patternFill" => fill.pattern = attr(element, "patternType"),
        "fgColor" => fill.foreground = color(element),
        "bgColor" => fill.background = color(element),
        _ => {}
    }
}

fn parse_style_fills(xml: &str) -> Result<Vec<Option<String>>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut fills = Vec::new();
    let mut cell_fill_ids = Vec::new();
    let mut current_fill: Option<Fill> = None;
    let mut in_fills = false;
    let mut in_cell_xfs = false;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                "fills" => in_fills = true,
                "fill" if in_fills => current_fill = Some(Fill::default()),
                "patternFill" | "fgColor" | "bgColor" => {
                    apply_fill_element(&mut current_fill, &element);
                }
                "cellXfs" => in_cell_xfs = true,
                "xf" if in_cell_xfs => {
                    cell_fill_ids.push(
                        attr(&element, "fillId")
                            .and_then(|value| value.parse::<usize>().ok())
                            .unwrap_or(0),
                    );
                }
                _ => {}
            },
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                // `<fill/>`（空填充）是合法 OOXML：跳过入列会让后续 fillId
                // 整体错位，静默产出错误的填充标注。
                "fill" if in_fills => fills.push(current_fill.take().unwrap_or_default()),
                "patternFill" | "fgColor" | "bgColor" => {
                    apply_fill_element(&mut current_fill, &element);
                }
                "xf" if in_cell_xfs => {
                    cell_fill_ids.push(
                        attr(&element, "fillId")
                            .and_then(|value| value.parse::<usize>().ok())
                            .unwrap_or(0),
                    );
                }
                _ => {}
            },
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                "fill" if in_fills => fills.push(current_fill.take().unwrap_or_default()),
                "fills" => in_fills = false,
                "cellXfs" => in_cell_xfs = false,
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("解析 XLSX 样式失败: {error}")),
            _ => {}
        }
    }

    Ok(cell_fill_ids
        .into_iter()
        .map(|fill_id| fills.get(fill_id).and_then(Fill::label))
        .collect())
}

/// `Id -> (Target, Type)`. Mirrors calamine `read_relationships`: advance to
/// `<Relationships>` and stop at `</Relationships>`; EOF/parse errors count as
/// failure (never read forged Relationships after the root closing tag).
fn parse_relationship_targets(xml: &str) -> Result<HashMap<String, (String, String)>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX relationships 缺少 <Relationships>".to_string()),
            Err(error) => return Err(format!("解析 XLSX relationships 失败: {error}")),
            _ => {}
        }
    }
    let mut targets = HashMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "Relationship" => {
                if let Some(id) = raw_attr(&element, "Id")? {
                    let target = raw_attr(&element, "Target")?.unwrap_or_default();
                    let rel_type = raw_attr(&element, "Type")?.unwrap_or_default();
                    targets.insert(id, (target, rel_type));
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "Relationships" => break,
            Ok(Event::Eof) => return Err("XLSX relationships 未闭合".to_string()),
            Err(error) => return Err(format!("解析 XLSX relationships 失败: {error}")),
            _ => {}
        }
    }
    Ok(targets)
}

fn parse_sheets(xml: &str) -> Result<Vec<(String, String)>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    let mut sheets = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "sheet" => {
                if let (Some(name), Some(id)) = (
                    decoded_attr(&element, "name")?,
                    raw_attr_local(&element, "id")?,
                ) {
                    sheets.push((name, id));
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "workbook" => break,
            Ok(Event::Eof) => return Err("XLSX workbook 未闭合".to_string()),
            Err(error) => return Err(format!("解析 XLSX 工作表失败: {error}")),
            _ => {}
        }
    }
    Ok(sheets)
}

fn parse_sheet_annotations(
    xml: &str,
    style_fills: &[Option<String>],
) -> Result<SheetAnnotations, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut annotations = SheetAnnotations::default();
    let mut style_cell_count = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) if element.local_name().as_ref() == "c" => {
                if let (Some(cell), Some(style_id)) = (
                    attr(&element, "r"),
                    attr(&element, "s").and_then(|value| value.parse::<usize>().ok()),
                ) {
                    if let Some(Some(fill)) = style_fills.get(style_id) {
                        if style_cell_count < MAX_STYLE_CELLS {
                            annotations
                                .fills
                                .entry(fill.clone())
                                .or_default()
                                .push(flatten_text(&cell));
                            style_cell_count += 1;
                        } else {
                            annotations.style_cells_truncated = true;
                        }
                    }
                }
            }
            Ok(Event::Empty(element)) if element.local_name().as_ref() == "c" => {
                if let (Some(cell), Some(style_id)) = (
                    attr(&element, "r"),
                    attr(&element, "s").and_then(|value| value.parse::<usize>().ok()),
                ) {
                    if let Some(Some(fill)) = style_fills.get(style_id) {
                        if style_cell_count < MAX_STYLE_CELLS {
                            annotations
                                .fills
                                .entry(fill.clone())
                                .or_default()
                                .push(flatten_text(&cell));
                            style_cell_count += 1;
                        } else {
                            annotations.style_cells_truncated = true;
                        }
                    }
                }
            }
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "mergeCell" =>
            {
                if let Some(range) = attr(&element, "ref") {
                    if annotations.merged_ranges.len() < MAX_MERGED_RANGES {
                        annotations.merged_ranges.push(flatten_text(&range));
                    } else {
                        annotations.merges_truncated = true;
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("解析 XLSX 工作表结构失败: {error}")),
            _ => {}
        }
    }
    Ok(annotations)
}

#[cfg(test)]
pub(super) fn synthetic_xlsx_fixture() -> Vec<u8> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let mut bytes = Cursor::new(Vec::new());
    {
        let mut zip = zip::ZipWriter::new(&mut bytes);
        let options = SimpleFileOptions::default();
        let files = [
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="3"><fill><patternFill patternType="none"><fgColor rgb="FFFF0000"/></patternFill></fill><fill><patternFill patternType="gray125"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/><bgColor indexed="64"/></patternFill></fill></fills><cellXfs count="2"><xf numFmtId="0" fillId="0"/><xf numFmtId="0" fillId="2" applyFill="1"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:D4"/><sheetData><row r="1"><c r="A1" s="1" t="inlineStr"><is><t>START</t></is></c></row><row r="2"><c r="C2" s="1"/></row><row r="3"><c r="D3"><f t="shared" ref="D3:D4" si="0">SUM(A1:B1)</f><v>3</v></c></row><row r="4"><c r="D4"><f t="shared" si="0"/><v>5</v></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#,
            ),
        ];
        for (path, content) in files {
            zip.start_file(path, options).unwrap();
            zip.write_all(content.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }
    bytes.into_inner()
}

#[cfg(test)]
fn xlsx_fixture(files: &[(&str, &str)]) -> Vec<u8> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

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

const TEST_CONTENT_TYPES: &str = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;

#[cfg(test)]
pub(super) fn distant_formula_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        // 值全部聚在 A1，对角公式格把公式格张成撑到 XLSX 规范上限
        // （row 1048576 × col XFD = 16384 → 1.7e10 格 ≫ 4 MiB 跨度帽）：
        // 必须被守卫拦截。calamine 0.39 起自带 1e8 格上限把公式物化
        // fail-closed（Err 而非 0.38 的稠密分配），但守卫仍先行拦截——
        // 不依赖上游限额的存在与松紧（round-4 fixwave：0.38→0.39 随
        // RUSTSEC-2026-0628 bump；越规行号 2^32-1 在 0.39 会让整张表的
        // 值路径一起 Err "row number overflow"，故钉固定在规范内）。
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
pub(super) fn overspec_row_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        // 行号越出 XLSX 规范上限（2^32-1）：calamine 0.39 对整张表的
        // 值与公式路径都 fail-closed（"row number overflow"），抽取器
        // 必须跳过该表并继续（never drop silently → warn 日志），
        // 绝不 panic。
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="4294967295"><c r="XFD4294967295"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// 混合工作簿：工作表 `Data` 读出真实值，工作表 `Map` 是规范外 u32::MAX
/// 行（calamine 0.39 整表值读取溢出，仅余值不可用注记）。这是「有值但
/// 不完整」的复审 P2 形状——attachment 消费者不得把部分证据当完整内容。
#[cfg(test)]
pub(super) fn mixed_values_and_overflow_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Map" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>host</t></is></c><c r="B1" t="inlineStr"><is><t>temp</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>cpu-a</t></is></c><c r="B2"><v>83.6</v></c></row></sheetData></worksheet>"#,
        ),
        // 与 row_overflow_formula_fixture 同形状：u32::MAX 行使整表值读取溢出。
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="4294967295"><c r="XFD4294967295"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
pub(super) fn folded_formula_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Fold&#10;X" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)&#10;+ 2</f><v>3</v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
fn sheet_xml(sheet_body: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet_body}</sheetData></worksheet>"#
    )
}

#[cfg(test)]
pub(super) fn single_sheet_workbook_fixture(sheet_xml: &str) -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet_xml),
    ])
}

/// Cells without `r` are inferred by row number + sequential column; under
/// `<row r="1048576">`, 5 formula cells without `r` span 1048576 × 5 =
/// 5,242,880 > the 4 MiB span cap (calamine really materializes it).
#[cfg(test)]
pub(super) fn unreferenced_cells_row_span_fixture() -> Vec<u8> {
    let cells = r#"<c><f>1</f></c>"#.repeat(5);
    single_sheet_workbook_fixture(&sheet_xml(&format!(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576">{cells}</row>"#
    )))
}

/// An array formula `ref` range also assigns formulas to cells inside it: the
/// range's bottom-right corner E1000000 must count toward the span
/// (1,000,000 × 5 > the 4 MiB span cap).
#[cfg(test)]
pub(super) fn array_formula_ref_span_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f t="array" ref="A1:E1000000">1</f><v>1</v></c></row><row r="1000000"><c r="E1000000"/></row>"#,
    ))
}

/// A namespace-prefixed attribute `x:r` precedes literal `r`: calamine
/// `raw_attr` only recognizes literal `r`, and a local-name-matching guard
/// would pick `x:r="A1"` and miss the real distant formula cell.
#[cfg(test)]
pub(super) fn literal_r_attribute_span_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c x:r="A1" r="A1"><f>1</f></c></row><row r="1048576"><c x:r="A1" r="XFD1048576"><f>2</f></c></row>"#,
    ))
}

/// A mismatched end tag before the distant formula cell: calamine
/// (`check_end_names=false`) keeps scanning to the distant formula cell, so
/// the guard must continue too instead of truncating midway.
#[cfg(test)]
pub(super) fn mismatched_end_tag_before_distant_formula_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></wrong><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row>"#,
    ))
}

/// Unclosed tags: the prescan must return `None` (never the partially scanned
/// span `(1,1)`).
#[cfg(test)]
pub(super) fn malformed_formula_xml_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>1</f><v>1</v></c></row><c r="A1""#,
    )
}

/// XML truncated after a complete formula cell (no `</sheetData>` at EOF):
/// calamine's next_formula fails with XmlEof, and the prescan likewise returns
/// `None`, never the scanned part.
#[cfg(test)]
pub(super) fn truncated_formula_xml_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>1</f><v>1</v></c></row>"#,
    )
}

/// A cell reference carrying a control-whitespace character reference
/// (`A&#10;1`): calamine's raw attribute parsing rejects it; the guard must
/// fail closed by returning `None`, never fall back to a partial span.
#[cfg(test)]
pub(super) fn control_whitespace_reference_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A&#10;1"><f>1</f></c></row>"#,
    ))
}

/// Two sheet names collide after `flatten_text` folding (`A\nB` and `A B`):
/// duplicate flattened keys must fail closed by returning `None`, otherwise
/// one sheet inherits the other's smaller span.
#[cfg(test)]
pub(super) fn duplicate_flattened_sheet_key_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="A&#10;B" sheetId="1" r:id="rId1"/><sheet name="A B" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>sheet-one</t></is></c><c r="B1"><f>1</f></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>sheet-two</t></is></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// A span slightly over the 4 MiB cap but below calamine's 1e8
/// materialization limit (1,000,000 × 5 = 5,000,000): the guard must block
/// it; a non-`.xlsx` file name proves the OOXML decision does not rely on the
/// extension.
#[cfg(test)]
pub(super) fn medium_formula_span_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><f>SUM(1)</f></c></row>"#,
    ))
}

#[cfg(test)]
pub(super) fn chartsheet_with_data_formula_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rData"/><sheet name="Chart" sheetId="2" r:id="rChart"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rData" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rChart" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet" Target="chartsheets/chart1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="A2"><f>SUM(1)</f><v>1</v></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/chartsheets/chart1.xml",
            r#"<?xml version="1.0"?><chartsheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><pageMargins/></chartsheet>"#,
        ),
    ])
}

#[cfg(test)]
pub(super) fn healthy_and_broken_sheet_formula_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Good" sheetId="1" r:id="rGood"/><sheet name="Missing" sheetId="2" r:id="rMissing"/><sheet name="Broken" sheetId="3" r:id="rBroken"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rGood" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/good.xml"/><Relationship Id="rMissing" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/missing.xml"/><Relationship Id="rBroken" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/broken.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/good.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><f>SUM(1)</f><v>7</v></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/broken.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f>"#,
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use calamine::{Reader, open_workbook_auto_from_rs};

    const DIFF_ROOT_RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
    const DIFF_ONE_SHEET_WORKBOOK: &str = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#;

    const BIG_FORMULA_SHEET: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
    const SMALL_FORMULA_SHEET: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row></sheetData></worksheet>"#;

    fn diff_rels(inner: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{inner}</Relationships>"#
        )
    }

    fn worksheet_rel(id: &str, target: &str) -> String {
        format!(
            r#"<Relationship Id="{id}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="{target}"/>"#
        )
    }

    fn calamine_formula_area(bytes: &[u8], sheet: &str) -> Option<usize> {
        let mut wb =
            open_workbook_auto_from_rs(Cursor::new(bytes)).expect("calamine 应能打开 fixture");
        let range = wb.worksheet_formula(sheet).ok()?;
        Some(range.height().saturating_mul(range.width()))
    }

    #[test]
    fn differential_workbook_rels_ignore_trailing_after_close() {
        // Forged rId1 -> small after the closing tag: calamine still reads the
        // in-closure big (5M cells), and the guard must reject it.
        let inner_big = worksheet_rel("rId1", "worksheets/big.xml");
        let rels_negative = diff_rels(&inner_big) + &worksheet_rel("rId1", "worksheets/small.xml");
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", &rels_negative),
            ("xl/worksheets/big.xml", BIG_FORMULA_SHEET),
            ("xl/worksheets/small.xml", SMALL_FORMULA_SHEET),
        ]);
        let calamine_area = calamine_formula_area(&bytes, "Map").expect("calamine 应读出 big 公式");
        assert!(
            calamine_area > MAX_FORMULA_SPAN_CELLS as usize,
            "{calamine_area}"
        );
        let limits = xlsx_formula_span_limits(&bytes).expect("全局 map 完整");
        assert!(!formula_span_allows_extraction(Some(&limits), "Map"));

        // Reverse positive control: the in-closure target points to small (a
        // small span) and a forged post-closure target points to big; both the
        // guard and calamine must read small and pass.
        let inner_small = worksheet_rel("rId1", "worksheets/small.xml");
        let rels_positive = diff_rels(&inner_small) + &worksheet_rel("rId1", "worksheets/big.xml");
        let positive = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", &rels_positive),
            ("xl/worksheets/big.xml", BIG_FORMULA_SHEET),
            ("xl/worksheets/small.xml", SMALL_FORMULA_SHEET),
        ]);
        let positive_area =
            calamine_formula_area(&positive, "Map").expect("calamine 应读出 small 公式");
        assert!(positive_area > 0 && positive_area <= MAX_FORMULA_SPAN_CELLS as usize);
        let positive_limits = xlsx_formula_span_limits(&positive).expect("正对照 map 完整");
        assert!(formula_span_allows_extraction(
            Some(&positive_limits),
            "Map"
        ));
    }

    #[test]
    fn differential_root_rels_ignore_office_document_after_close() {
        // A second officeDocument Target appended after root `_rels/.rels`
        // closes: calamine only recognizes the in-closure xl/workbook.xml.
        let root_negative = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships><Relationship Id="rAlt" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="alt/workbook.xml"/>"#
        );
        let alt_workbook = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rAlt"/></sheets></workbook>"#;
        let main_rels = diff_rels(&worksheet_rel("rId1", "worksheets/big.xml"));
        let alt_rels = diff_rels(&worksheet_rel("rAlt", "worksheets/small.xml"));
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", &root_negative),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", &main_rels),
            ("xl/worksheets/big.xml", BIG_FORMULA_SHEET),
            ("alt/workbook.xml", alt_workbook),
            ("alt/_rels/workbook.xml.rels", &alt_rels),
            ("alt/worksheets/small.xml", SMALL_FORMULA_SHEET),
        ]);
        let calamine_area = calamine_formula_area(&bytes, "Map").expect("calamine 应读出 big 公式");
        assert!(
            calamine_area > MAX_FORMULA_SPAN_CELLS as usize,
            "{calamine_area}"
        );
        let limits = xlsx_formula_span_limits(&bytes).expect("全局 map 完整");
        assert_eq!(limits.get("Map"), Some(&(1_000_000, 5)));
        assert!(!formula_span_allows_extraction(Some(&limits), "Map"));

        // Positive control: clean root relationships without a trailing
        // forged element; main workbook points to small and alt to big.
        let root_positive = DIFF_ROOT_RELS;
        let main_small_rels = diff_rels(&worksheet_rel("rId1", "worksheets/small.xml"));
        let alt_big_rels = diff_rels(&worksheet_rel("rAlt", "worksheets/big.xml"));
        let positive = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", &root_positive),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", &main_small_rels),
            ("xl/worksheets/small.xml", SMALL_FORMULA_SHEET),
            ("alt/workbook.xml", alt_workbook),
            ("alt/_rels/workbook.xml.rels", &alt_big_rels),
            ("alt/worksheets/big.xml", BIG_FORMULA_SHEET),
        ]);
        let positive_area = calamine_formula_area(&positive, "Map")
            .expect("calamine 应读出主 workbook 的 small 公式");
        assert!(positive_area > 0 && positive_area <= MAX_FORMULA_SPAN_CELLS as usize);
        assert!(formula_span_allows_extraction(
            xlsx_formula_span_limits(&positive).as_ref(),
            "Map"
        ));
    }

    #[test]
    fn differential_sheet_id_attribute_last_local_match_wins() {
        // `id` first, `r:id` later: calamine takes the last rBig; the prescan
        // must also take rBig and reject the big span.
        let wb_last_big = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" id="rSmall" r:id="rBig"/></sheets></workbook>"#;
        let rels = diff_rels(
            &(worksheet_rel("rSmall", "worksheets/small.xml")
                + &worksheet_rel("rBig", "worksheets/big.xml")),
        );
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", wb_last_big),
            ("xl/_rels/workbook.xml.rels", &rels),
            ("xl/worksheets/big.xml", BIG_FORMULA_SHEET),
            ("xl/worksheets/small.xml", SMALL_FORMULA_SHEET),
        ]);
        let calamine_area = calamine_formula_area(&bytes, "Map").expect("calamine 应读 rBig 表");
        assert!(
            calamine_area > MAX_FORMULA_SPAN_CELLS as usize,
            "{calamine_area}"
        );
        assert!(!formula_span_allows_extraction(
            xlsx_formula_span_limits(&bytes).as_ref(),
            "Map"
        ));

        // Positive control: `id="rBig"` first, `r:id="rSmall"` later → both
        // take rSmall and pass.
        let wb_last_small = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" id="rBig" r:id="rSmall"/></sheets></workbook>"#;
        let positive = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", wb_last_small),
            ("xl/_rels/workbook.xml.rels", &rels),
            ("xl/worksheets/big.xml", BIG_FORMULA_SHEET),
            ("xl/worksheets/small.xml", SMALL_FORMULA_SHEET),
        ]);
        let positive_area =
            calamine_formula_area(&positive, "Map").expect("calamine 应读 rSmall 表");
        assert!(positive_area > 0 && positive_area <= MAX_FORMULA_SPAN_CELLS as usize);
        assert!(formula_span_allows_extraction(
            xlsx_formula_span_limits(&positive).as_ref(),
            "Map"
        ));
    }

    #[test]
    fn differential_zip_case_collision_denies_only_collided_sheet() {
        // Two zip entries with the same normalized key: calamine takes the
        // later one (big); the prescan must reject the sheet fail-closed on
        // the collision.
        let rels = diff_rels(&worksheet_rel("rId1", "worksheets/sheet1.xml"));
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", &rels),
            ("xl/worksheets/sheet1.xml", SMALL_FORMULA_SHEET),
            ("xl/worksheets/SHEET1.XML", BIG_FORMULA_SHEET),
        ]);
        let calamine_area = calamine_formula_area(&bytes, "Map").expect("calamine 应读到最后条目");
        assert!(
            calamine_area > MAX_FORMULA_SPAN_CELLS as usize,
            "{calamine_area}"
        );
        let limits = xlsx_formula_span_limits(&bytes).expect("碰撞只影响单表而非全局");
        assert_eq!(limits.get("Map"), Some(&OVER_CAP_FORMULA_SPAN));
        assert!(!formula_span_allows_extraction(Some(&limits), "Map"));

        // Collision-free case/backslash differences: the normalized index
        // opens the sole entry by_index, reading the same XML as calamine.
        let wb_bs = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let rels_bs = diff_rels(&worksheet_rel("rId1", r"worksheets\Sheet1.xml"));
        let unique_case = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", wb_bs),
            ("xl/_rels/workbook.xml.rels", &rels_bs),
            ("xl/worksheets/Sheet1.xml", SMALL_FORMULA_SHEET),
        ]);
        let unique_area =
            calamine_formula_area(&unique_case, "Map").expect("calamine 规范化路径可读");
        assert!(unique_area > 0 && unique_area <= MAX_FORMULA_SPAN_CELLS as usize);
        assert!(formula_span_allows_extraction(
            xlsx_formula_span_limits(&unique_case).as_ref(),
            "Map"
        ));
    }

    #[test]
    fn differential_nested_row_inside_v_does_not_reset_position() {
        let nested_sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="G1"><f>1</f><v>1</v></c></row><row r="1000000"><c r="A1"><v><row r="1"/></v></c><c><f>1</f></c></row></sheetData></worksheet>"#;
        let bytes = single_sheet_workbook_fixture(nested_sheet);
        {
            let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes.as_slice())).unwrap();
            let values = wb.worksheet_range("Map").expect("值路径可读");
            assert!(values.height() * values.width() <= 4);
            let formulas = wb.worksheet_formula("Map").expect("calamine 公式物化成功");
            assert!(
                formulas.height() * formulas.width() > MAX_FORMULA_SPAN_CELLS as usize,
                "calamine 公式跨度 {}x{} 应超帽",
                formulas.height(),
                formulas.width()
            );
        }
        let limits = xlsx_formula_span_limits(&bytes).expect("预扫 map 完整");
        assert!(!formula_span_allows_extraction(Some(&limits), "Map"));

        // Positive control: a no-`r` formula cell after plain `<v>` text is
        // inferred sequentially, with position and span accurately passed.
        let normal = single_sheet_workbook_fixture(&sheet_xml(
            r#"<row r="3"><c r="A3"><v>42</v></c><c><f>SUM(A1)</f></c></row>"#,
        ));
        assert_eq!(
            xlsx_formula_span_limits(&normal).and_then(|l| l.get("Map").copied()),
            Some((1, 1))
        );
        {
            let mut wb = open_workbook_auto_from_rs(Cursor::new(normal.as_slice())).unwrap();
            let formulas = wb.worksheet_formula("Map").unwrap();
            assert_eq!(formulas.start(), Some((2, 1)), "{formulas:?}");
            assert_eq!((formulas.height(), formulas.width()), (1, 1));
        }
        assert!(formula_span_allows_extraction(
            xlsx_formula_span_limits(&normal).as_ref(),
            "Map"
        ));
        let area = calamine_formula_area(&normal, "Map").expect("calamine 公式可读");
        assert!(area > 0 && area <= MAX_FORMULA_SPAN_CELLS as usize);
    }

    #[test]
    fn chartsheet_and_missing_sheet_do_not_poison_healthy_sibling() {
        let chart_bytes = chartsheet_with_data_formula_fixture();
        let limits =
            xlsx_formula_span_limits(&chart_bytes).expect("chartsheet 不得使全局预扫返回 None");
        assert_eq!(limits.get("Data"), Some(&(1, 1)));
        assert!(formula_span_allows_extraction(Some(&limits), "Data"));
        let data_area = calamine_formula_area(&chart_bytes, "Data").expect("Data 公式应可读");
        assert!(data_area > 0);

        let broken_bytes = healthy_and_broken_sheet_formula_fixture();
        let limits = xlsx_formula_span_limits(&broken_bytes).expect("单表失败不应返回全局 None");
        assert_eq!(limits.get("Good"), Some(&(1, 1)));
        assert!(formula_span_allows_extraction(Some(&limits), "Good"));
        assert_eq!(limits.get("Missing"), Some(&OVER_CAP_FORMULA_SPAN));
        assert!(!formula_span_allows_extraction(Some(&limits), "Missing"));
        assert_eq!(limits.get("Broken"), Some(&OVER_CAP_FORMULA_SPAN));
        assert!(!formula_span_allows_extraction(Some(&limits), "Broken"));
        let good_area = calamine_formula_area(&broken_bytes, "Good").expect("Good 公式应可读");
        assert!(good_area > 0);
    }

    #[test]
    fn global_relationship_and_workbook_structure_failures_return_none() {
        // Root rels unclosed: global failure returns None.
        let bad_root = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>"#,
            ),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
        ]);
        assert!(xlsx_formula_span_limits(&bad_root).is_none());

        // workbook.xml.rels unclosed: global failure returns None (forged
        // relationships at the EOF truncation are not read).
        let bad_rels = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>"#,
            ),
            ("xl/worksheets/sheet1.xml", SMALL_FORMULA_SHEET),
        ]);
        assert!(xlsx_formula_span_limits(&bad_rels).is_none());

        // Global workbook.xml / _rels/.rels normalized path collision (two
        // entries differing in case) → global None.
        let collided_root_rels = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("_RELS/.RELS", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
        ]);
        assert!(xlsx_formula_span_limits(&collided_root_rels).is_none());
    }

    #[test]
    fn preserves_fills_and_merged_ranges() {
        let rendered = xlsx_structure_annotations(&synthetic_xlsx_fixture())
            .unwrap()
            .unwrap();
        assert!(rendered.contains("### 工作表结构：Map"));
        assert!(rendered.contains("fill #00FF00: A1, C2"));
        assert!(rendered.contains("合并区域: A1:B1"));
        assert!(!rendered.contains("#FF0000"));
    }

    #[test]
    fn sheet_paths_resolve_against_workbook_base() {
        assert_eq!(
            sheet_zip_path("deep/", "worksheets/sheet1.xml"),
            "deep/worksheets/sheet1.xml"
        );
        assert_eq!(
            sheet_zip_path("xl/", "/custom/sheet1.xml"),
            "custom/sheet1.xml"
        );
    }

    #[test]
    fn preserves_merges_when_styles_are_absent() {
        let annotations = parse_sheet_annotations(
            r#"<worksheet><sheetData><row><c r="B2"><f>A1&amp;"x"</f></c></row></sheetData><mergeCells><mergeCell ref="C3:D4"/></mergeCells></worksheet>"#,
            &[],
        )
        .unwrap();

        assert_eq!(annotations.merged_ranges, vec!["C3:D4"]);
    }

    #[test]
    fn rejects_non_ascii_or_malformed_rgb_without_panicking() {
        assert_eq!(normalized_rgb("FéFF00F"), None);
        assert_eq!(normalized_rgb("GG00FF00"), None);
        assert_eq!(normalized_rgb("FF00ff00").as_deref(), Some("#00FF00"));
    }

    #[test]
    fn none_pattern_ignores_decorative_color_attributes() {
        assert_eq!(
            Fill {
                pattern: Some("none".into()),
                foreground: Some("#FF0000".into()),
                background: None,
            }
            .label(),
            None
        );
    }

    #[test]
    fn formula_span_limits_track_formula_cells_only() {
        let limits = xlsx_formula_span_limits(&synthetic_xlsx_fixture()).unwrap();
        // 只有 D3/D4 带公式；值格 A1/C2 不参与张成。
        assert_eq!(limits.get("Map"), Some(&(2, 1)));
    }

    #[test]
    fn non_ooxml_bytes_have_no_formula_span_limits() {
        assert!(xlsx_formula_span_limits(b"not a zip").is_none());
    }

    #[test]
    fn distant_formula_cells_exceed_span_limit() {
        // fixture 钉在 XLSX 规范上限（row 1048576 × XFD）：跨度 1.7e10 格
        // 远超 4 MiB 帽，守卫算术必须触发。
        let limits = xlsx_formula_span_limits(&distant_formula_fixture()).unwrap();
        let &(rows, cols) = limits.get("Map").expect("恶意 fixture 应解析出 Map");
        assert_eq!((rows, cols), (1_048_576, 16_384));
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn overspec_rows_fail_prescan_closed() {
        // Over-spec row number (2^32-1): calamine get_row/get_row_column
        // rejects it outright; the prescan mirrors its parsing semantics and
        // writes the over-cap sentinel for that sheet when it cannot locate
        // reliably (fail-closed), so callers skip that sheet's formula
        // extraction without dragging down other healthy sheets.
        let limits = xlsx_formula_span_limits(&overspec_row_fixture()).expect("全局结构完整");
        assert_eq!(limits.get("Map"), Some(&OVER_CAP_FORMULA_SPAN));
        assert!(!formula_span_allows_extraction(Some(&limits), "Map"));
    }

    #[test]
    fn unreferenced_cells_and_row_r_are_counted() {
        let limits = xlsx_formula_span_limits(&unreferenced_cells_row_span_fixture()).unwrap();
        let &(rows, cols) = limits.get("Map").expect("应解析出 Map");
        assert_eq!((rows, cols), (1_048_576, 5));
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn array_formula_ref_range_extends_span() {
        let limits = xlsx_formula_span_limits(&array_formula_ref_span_fixture()).unwrap();
        let &(rows, cols) = limits.get("Map").expect("应解析出 Map");
        assert_eq!((rows, cols), (1_000_000, 5));
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn literal_r_attribute_is_matched_not_namespaced_local_name() {
        let limits = xlsx_formula_span_limits(&literal_r_attribute_span_fixture()).unwrap();
        let &(rows, cols) = limits.get("Map").expect("应解析出 Map");
        assert_eq!((rows, cols), (1_048_576, 16_384));
        assert!(rows.saturating_mul(cols) > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn mismatched_end_tag_does_not_truncate_guard_scan() {
        let limits =
            xlsx_formula_span_limits(&mismatched_end_tag_before_distant_formula_fixture()).unwrap();
        let &(rows, cols) = limits.get("Map").expect("应解析出 Map");
        assert_eq!((rows, cols), (1_048_576, 16_384));
    }

    #[test]
    fn prescan_parse_error_fails_closed_never_partial() {
        for bytes in [
            malformed_formula_xml_fixture(),
            truncated_formula_xml_fixture(),
            control_whitespace_reference_fixture(),
        ] {
            let limits = xlsx_formula_span_limits(&bytes).expect("全局结构完整");
            assert_eq!(limits.get("Map"), Some(&OVER_CAP_FORMULA_SPAN));
            assert!(!formula_span_allows_extraction(Some(&limits), "Map"));
        }
    }

    #[test]
    fn duplicate_flattened_sheet_keys_fail_closed() {
        assert!(xlsx_formula_span_limits(&duplicate_flattened_sheet_key_fixture()).is_none());
    }

    #[test]
    fn missing_sheet_key_and_guard_state_fail_closed() {
        let mut limits = HashMap::new();
        limits.insert("Present".to_string(), (1u64, 1u64));
        limits.insert("Huge".to_string(), (1_048_576u64, 16_384u64));
        assert!(formula_span_allows_extraction(Some(&limits), "Present"));
        assert!(!formula_span_allows_extraction(Some(&limits), "Missing"));
        assert!(!formula_span_allows_extraction(Some(&limits), "Huge"));
        assert!(!formula_span_allows_extraction(None, "Present"));
    }

    #[test]
    fn folded_sheet_name_resolves_span_with_control_whitespace() {
        let limits = xlsx_formula_span_limits(&folded_formula_fixture()).unwrap();
        assert_eq!(limits.get("Fold X"), Some(&(1, 1)));
    }

    #[test]
    fn guard_resolves_nonstandard_base_folder() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="deep/workbook.xml"/></Relationships>"#,
            ),
            (
                "deep/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Base" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "deep/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "deep/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2"><f>A1</f></c></row></sheetData></worksheet>"#,
            ),
        ]);
        let limits = xlsx_formula_span_limits(&bytes).unwrap();
        assert_eq!(limits.get("Base"), Some(&(1, 1)));
    }

    #[test]
    fn self_closing_fill_keeps_style_indices() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="2"><fill/><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="1"><xf numFmtId="0" fillId="1" applyFill="1"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="2"><c r="B2" s="0"/></row></sheetData></worksheet>"#,
            ),
        ]);
        let rendered = xlsx_structure_annotations(&bytes).unwrap().unwrap();
        // `<fill/>` 占据 fillId 0：跳过它会让 fillId=1 越界、注记整个丢失。
        assert!(rendered.contains("fill #00FF00: B2"), "{rendered}");
    }

    #[test]
    fn annotation_output_folds_control_whitespace() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Bad&#10;### 工作表结构：X" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/styles.xml",
                r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="1"><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="1"><xf numFmtId="0" fillId="0" applyFill="1"/></cellXfs></styleSheet>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A&#10;1" s="0"/></row></sheetData><mergeCells count="1"><mergeCell ref="C&#10;3:D4"/></mergeCells></worksheet>"#,
            ),
        ]);
        let rendered = xlsx_structure_annotations(&bytes).unwrap().unwrap();
        assert!(
            rendered.contains("### 工作表结构：Bad ### 工作表结构：X"),
            "{rendered}"
        );
        assert!(rendered.contains("fill #00FF00: A 1"), "{rendered}");
        assert!(rendered.contains("合并区域: C 3:D4"), "{rendered}");
        // 折叠后只允许出现一个节头，伪造的 `###` 标题必须消失。
        assert_eq!(
            rendered
                .lines()
                .filter(|line| line.starts_with("### 工作表结构"))
                .count(),
            1
        );
    }

    #[test]
    fn fill_label_folds_control_whitespace() {
        let label = Fill {
            pattern: Some("solid".into()),
            foreground: None,
            background: Some("indexed:6\n4".into()),
        }
        .label()
        .unwrap();
        assert_eq!(label, "background indexed:6 4");
    }

    fn one_sheet_xml_workbook(sheet_xml: &str) -> Vec<u8> {
        let rels = diff_rels(&worksheet_rel("rId1", "worksheets/sheet1.xml"));
        xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", &rels),
            ("xl/worksheets/sheet1.xml", sheet_xml),
        ])
    }

    #[test]
    fn duplicate_formula_attributes_fail_closed_for_both_variants() {
        let variants = [
            r#"<f t="array" ref="A1:A1" ref="A1:E1000000">SUM(1)</f>"#,
            r#"<f t="normal" t="array" ref="A1:E1000000">SUM(1)</f>"#,
        ];
        for formula in variants {
            let sheet = format!(
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:A1"/><sheetData><row r="1"><c r="A1">{formula}<v>1</v></c></row><row r="1000000"><c r="E1000000"/></row></sheetData></worksheet>"#
            );
            assert!(formula_cell_span(&sheet).is_none(), "{formula}");
            let bytes = one_sheet_xml_workbook(&sheet);
            let limits = xlsx_formula_span_limits(&bytes).expect("prescan map exists");
            assert_eq!(limits.get("Map"), Some(&OVER_CAP_FORMULA_SPAN), "{formula}");
            assert!(!formula_span_allows_extraction(Some(&limits), "Map"));
        }
    }

    #[test]
    fn duplicate_cell_row_sheet_and_relationship_attributes_fail_closed() {
        let cell_dup = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1" r="E1000000"><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        assert!(formula_cell_span(cell_dup).is_none());
        let row_dup = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1" r="1000000"><c><f>SUM(1)</f></c></row></sheetData></worksheet>"#;
        assert!(formula_cell_span(row_dup).is_none());

        let wb_dup_name = r#"<?xml version="1.0"?><workbook><sheets><sheet name="Map" name="Other" r:id="rId1"/></sheets></workbook>"#;
        assert!(parse_sheets(wb_dup_name).is_err());
        let rels_dup_target = r#"<Relationships><Relationship Id="rId1" Target="worksheets/a.xml" Target="worksheets/b.xml" Type="worksheet"/></Relationships>"#;
        assert!(parse_relationship_targets(rels_dup_target).is_err());
        let rels_dup_id = r#"<Relationships><Relationship Id="rId1" Id="rId2" Target="worksheets/a.xml"/></Relationships>"#;
        assert!(parse_relationship_targets(rels_dup_id).is_err());
    }

    #[test]
    fn lone_sparse_formula_is_allowed_while_array_span_stays_guarded() {
        let sparse_sheet = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1000000"><c r="E1000000"><f>SUM(1)</f><v>1</v></c></row></sheetData></worksheet>"#;
        let sparse_bytes = one_sheet_xml_workbook(sparse_sheet);
        let limits = xlsx_formula_span_limits(&sparse_bytes).unwrap();
        assert_eq!(limits.get("Map"), Some(&(1, 1)), "{limits:?}");
        assert!(formula_span_allows_extraction(Some(&limits), "Map"));
        assert_eq!(calamine_formula_area(&sparse_bytes, "Map"), Some(1));

        let array_sheet = r#"<?xml version="1.0"?><worksheet><sheetData><row r="1"><c r="A1"><f t="array" ref="A1:E1000000">1</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><v>1</v></c></row></sheetData></worksheet>"#;
        let array_bytes = one_sheet_xml_workbook(array_sheet);
        let array_limits = xlsx_formula_span_limits(&array_bytes).unwrap();
        assert_eq!(array_limits.get("Map"), Some(&(1_000_000, 5)));
        assert!(!formula_span_allows_extraction(Some(&array_limits), "Map"));
    }

    #[test]
    fn structure_annotations_resolve_nonstandard_base_and_backslash_case_targets() {
        let style_xml = r#"<styleSheet><fills><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="2"><xf fillId="0"/><xf fillId="1"/></cellXfs></styleSheet>"#;
        let workbook = r#"<?xml version="1.0"?><workbook><sheets><sheet name="Base" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let deep_rels = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
        let deep_sheet = r#"<worksheet><sheetData><row r="1"><c r="A1" s="1"><f>SUM(1)</f><v>1</v></c><c r="B1" s="1"><v>2</v></c></row></sheetData><mergeCells><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#;
        let deep_bytes = xlsx_fixture(&[
            (
                "_rels/.rels",
                r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="deep/workbook.xml"/></Relationships>"#,
            ),
            ("deep/workbook.xml", workbook),
            ("deep/_rels/workbook.xml.rels", deep_rels),
            ("deep/worksheets/sheet1.xml", deep_sheet),
            ("deep/styles.xml", style_xml),
        ]);
        let deep_rendered = xlsx_structure_annotations(&deep_bytes).unwrap().unwrap();
        assert!(
            deep_rendered.contains("### 工作表结构：Base"),
            "{deep_rendered}"
        );
        assert!(
            deep_rendered.contains("fill #00FF00: A1, B1"),
            "{deep_rendered}"
        );
        assert!(deep_rendered.contains("合并区域: A1:B1"), "{deep_rendered}");

        let slash_rels = r#"<Relationships><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="Worksheets\Sheet1.xml"/></Relationships>"#;
        let backslash_bytes = xlsx_fixture(&[
            ("_rels/.rels", DIFF_ROOT_RELS),
            ("xl/workbook.xml", DIFF_ONE_SHEET_WORKBOOK),
            ("xl/_rels/workbook.xml.rels", slash_rels),
            ("xl/WORKSHEETS/sheet1.xml", deep_sheet),
            ("xl/styles.xml", style_xml),
        ]);
        let backslash_rendered = xlsx_structure_annotations(&backslash_bytes)
            .unwrap()
            .unwrap();
        assert!(
            backslash_rendered.contains("fill #00FF00: A1, B1"),
            "{backslash_rendered}"
        );
        assert!(
            backslash_rendered.contains("合并区域: A1:B1"),
            "{backslash_rendered}"
        );
    }
}
