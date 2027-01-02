//! XLSX structural metadata extraction.
//!
//! Calamine exposes cell values and formulas rather than presentation styles.
//! Some spreadsheets encode essential meaning in fill colors or merged
//! regions, so retain those OOXML facts as compact text annotations. Formula
//! extraction and its span precheck both use calamine's own readers so shared
//! formulas are expanded identically and parser semantics cannot diverge.

use quick_xml::escape::unescape;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Seek};

const MAX_STYLE_CELLS: usize = 4_096;
const MAX_STYLE_FILLS: usize = 4_096;
const MAX_STYLE_XFS: usize = 65_536;
const MAX_FILL_LABEL_CHARS: usize = 256;
const MAX_MERGED_RANGES: usize = 1_024;
const MAX_XML_ENTRY_BYTES: u64 = 32 * 1024 * 1024;
/// Cumulative decompressed-byte budget for structure annotation reads; per
/// sheet failures (including budget exhaustion) omit only later/invalid sheet
/// notes rather than discarding healthy sheets already collected.
const MAX_STRUCTURE_SCAN_BYTES: u64 = 64 * 1024 * 1024;

/// Max bounding-box area of non-empty formula cells before extracting them.
/// calamine densifies `Range<String>` from sparse min/max coordinates
/// (`Range::from_sparse`); its own `MAX_CELLS` backstop allows 100M cells
/// (~2.4 GB of `String` slots), so this tighter app cap rejects huge spans
/// before extraction. For an allowed sheet at the cap, streaming cells cost
/// up to ~128 MiB (`Vec<Cell<String>>`) rather than a dense 96 MiB slot grid
/// plus the sparse cell vector (~224 MiB peak in calamine's `worksheet_formula`).
pub(super) const MAX_FORMULA_SPAN_CELLS: u64 = 4 * 1024 * 1024;

/// Incremental min/max tracker for non-empty formula cell positions. Pushing
/// positions is monotone, so exceeding the cap early proves the final
/// bounding box also exceeds the cap.
pub(super) struct FormulaSpanBounds(Option<(u32, u32, u32, u32)>);

impl FormulaSpanBounds {
    pub(super) fn new() -> Self {
        Self(None)
    }

    /// Returns `true` while the bounding-box area stays within cap.
    pub(super) fn push(&mut self, row: u32, col: u32) -> bool {
        let bounds = self.0.get_or_insert((row, col, row, col));
        bounds.0 = bounds.0.min(row);
        bounds.1 = bounds.1.min(col);
        bounds.2 = bounds.2.max(row);
        bounds.3 = bounds.3.max(col);
        self.area() <= MAX_FORMULA_SPAN_CELLS
    }

    fn area(&self) -> u64 {
        match self.0 {
            Some((min_row, min_col, max_row, max_col)) => {
                (u64::from(max_row - min_row) + 1).saturating_mul(u64::from(max_col - min_col) + 1)
            }
            None => 0,
        }
    }
}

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
        let label = flatten_text(&parts.join(", "));
        Some(label.chars().take(MAX_FILL_LABEL_CHARS).collect())
    }
}

#[derive(Debug, Default)]
struct SheetAnnotations {
    fills: BTreeMap<String, Vec<String>>,
    merged_ranges: Vec<String>,
    style_cells_truncated: bool,
    merges_truncated: bool,
    /// Whether any `<c>` element (start or self-closing) was seen in this
    /// sheet's XML. A sheetData with no cells cannot contain formulas, so the
    /// ingest scan pass can be skipped for such sheets entirely instead of
    /// streaming the XML twice with zero budget ticks.
    seen_cell: bool,
}

/// Aggregated output of the structure pass: rendered per-sheet notes, the
/// incompleteness disclosure flag, and per-sheet cell visibility used by the
/// ingest scan skip.
#[derive(Debug)]
pub(super) struct XlsxStructureAnnotations {
    pub(super) rendered: Option<String>,
    pub(super) incomplete: bool,
    /// Sheet name → whether the structure pass saw any `<c>` element in that
    /// sheet. Names absent from the map (relationship/parse/ambiguity
    /// failures, non-worksheet parts) are "unknown" and must keep scanning;
    /// duplicate sheet names OR-merge (scan if any namesake has cells).
    pub(super) sheets_with_cells: HashMap<String, bool>,
}

/// Returns the rendered notes, the incompleteness disclosure flag and the
/// per-sheet cell visibility (see [`XlsxStructureAnnotations`]). Per-sheet
/// relationship/XML/parse/budget failures omit only that sheet's structure
/// notes and set `incomplete = true`, preserving healthy sheets' annotations;
/// non-worksheet parts (chartsheets etc.) carry no cell fill/merge notes and
/// are skipped without flagging incompleteness. Global failures (unreadable
/// workbook/rels) still return `Err`.
pub(super) fn xlsx_structure_annotations(bytes: &[u8]) -> Result<XlsxStructureAnnotations, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("failed to open XLSX structure: {error}"))?;
    let indices = normalized_zip_indices(&archive);
    let mut scanned_bytes = 0u64;
    let (base, workbook_name) = workbook_location(&mut archive, &indices, &mut scanned_bytes)?;
    let workbook = read_zip_text_at(
        &mut archive,
        &indices,
        &format!("{base}{workbook_name}"),
        &mut scanned_bytes,
    )?
    .ok_or_else(|| "XLSX is missing workbook.xml".to_string())?;
    let relationships = read_zip_text_at(
        &mut archive,
        &indices,
        &format!("{base}_rels/{workbook_name}.rels"),
        &mut scanned_bytes,
    )?
    .ok_or_else(|| "XLSX is missing workbook relationships".to_string())?;
    let mut incomplete = false;
    let style_fills = match read_zip_text_at(
        &mut archive,
        &indices,
        &format!("{base}styles.xml"),
        &mut scanned_bytes,
    ) {
        Ok(Some(styles)) => match parse_style_fills(&styles) {
            Ok((fills, truncated)) => {
                // Silent tail-drop past the style caps must be disclosed like
                // every other omission (round-2 P3).
                incomplete |= truncated;
                fills
            }
            Err(error) => {
                log::warn!("XLSX styles.xml parse failed, fill annotations omitted: {error}");
                incomplete = true;
                Vec::new()
            }
        },
        Ok(None) => Vec::new(),
        Err(error) => {
            log::warn!("XLSX styles.xml read failed, fill annotations omitted: {error}");
            incomplete = true;
            Vec::new()
        }
    };
    let relationship_targets = parse_relationship_targets(&relationships)?;
    let sheets = parse_sheets(&workbook)?;

    let mut rendered = String::new();
    let mut sheets_with_cells: HashMap<String, bool> = HashMap::new();
    for (sheet_name, relationship_id) in sheets {
        let Some((target, rel_type)) = relationship_targets.get(&relationship_id) else {
            log::warn!(
                "XLSX sheet is missing its relationship, skipping its structure annotations: {relationship_id}"
            );
            incomplete = true;
            continue;
        };
        if rel_type.rsplit('/').next() != Some("worksheet") {
            continue;
        }
        let path = sheet_zip_path(&base, target);
        let xml = match read_zip_text_at(&mut archive, &indices, &path, &mut scanned_bytes) {
            Ok(Some(xml)) => xml,
            Ok(None) => {
                log::warn!("XLSX sheet XML is missing, skipping its structure annotations: {path}");
                incomplete = true;
                continue;
            }
            Err(error) => {
                log::warn!(
                    "XLSX sheet XML read failed, skipping its structure annotations: {path}: {error}"
                );
                incomplete = true;
                continue;
            }
        };
        let annotations = match parse_sheet_annotations(&xml, &style_fills) {
            Ok(annotations) => annotations,
            Err(error) => {
                log::warn!(
                    "XLSX sheet structure parse failed, skipping its structure annotations: {path}: {error}"
                );
                incomplete = true;
                continue;
            }
        };
        // Per-sheet fill/merge cap truncation renders its note only at this
        // sheet's tail inside the body, which the staged preview can cut off:
        // folding the flags into `incomplete` also surfaces the aggregate
        // omission note at the top of the body, so the disclosure survives
        // preview staging while the rendered per-sheet detail is preserved
        // (review 2026-12-28: opening-notice coverage).
        incomplete |= annotations.style_cells_truncated || annotations.merges_truncated;
        // Only successfully parsed worksheet XML contributes cell visibility:
        // unknown sheets must stay conservatively scannable in the ingest.
        sheets_with_cells
            .entry(sheet_name.clone())
            .and_modify(|seen| *seen |= annotations.seen_cell)
            .or_insert(annotations.seen_cell);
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
    Ok(XlsxStructureAnnotations {
        rendered: (!rendered.is_empty()).then_some(rendered),
        incomplete,
        sheets_with_cells,
    })
}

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

fn sheet_zip_path(base: &str, target: &str) -> String {
    if let Some(absolute) = target.strip_prefix('/') {
        absolute.to_string()
    } else {
        format!("{base}{target}")
    }
}

/// Reads zip XML by index with per-entry `MAX_XML_ENTRY_BYTES` and cumulative
/// `MAX_STRUCTURE_SCAN_BYTES` caps. Bytes are counted from the decompressed
/// `Vec<u8>` BEFORE UTF-8 conversion (including on UTF-8 failure) so invalid
/// UTF-8 payloads cannot decompress gigabytes without charging the budget.
fn read_zip_entry_capped<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    index: usize,
    scanned_bytes: &mut u64,
) -> Result<String, String> {
    let remaining_budget = MAX_STRUCTURE_SCAN_BYTES.saturating_sub(*scanned_bytes);
    if remaining_budget == 0 {
        return Err("XLSX structure cumulative read budget exhausted".to_string());
    }
    let file = archive
        .by_index(index)
        .map_err(|error| format!("failed to read XLSX entry: {error}"))?;
    // Read one byte beyond the remaining cumulative budget so a straddling
    // entry is detected as budget exhaustion instead of being silently
    // truncated and accepted as complete XML.
    let read_limit = remaining_budget
        .saturating_add(1)
        .min(MAX_XML_ENTRY_BYTES + 1);
    let mut bytes = Vec::new();
    let read_result = file.take(read_limit).read_to_end(&mut bytes);
    *scanned_bytes = (*scanned_bytes).saturating_add(bytes.len() as u64);
    read_result.map_err(|error| format!("failed to read XLSX XML: {error}"))?;
    if bytes.len() as u64 > MAX_XML_ENTRY_BYTES {
        return Err(format!(
            "XLSX XML entry exceeds the {} MiB limit",
            MAX_XML_ENTRY_BYTES / 1024 / 1024
        ));
    }
    if bytes.len() as u64 > remaining_budget || *scanned_bytes > MAX_STRUCTURE_SCAN_BYTES {
        return Err("XLSX structure cumulative read budget exhausted".to_string());
    }
    String::from_utf8(bytes).map_err(|error| format!("XLSX XML is not UTF-8: {error}"))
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
    let root_index =
        lookup_zip_index(indices, "_rels/.rels").ok_or("_rels/.rels is missing or ambiguous")?;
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
            Ok(Event::Eof) => {
                return Err("XLSX root relationships is missing <Relationships>".to_string());
            }
            Err(error) => return Err(format!("failed to parse XLSX root relationships: {error}")),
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
            Ok(Event::Eof) => return Err("XLSX root relationships is not closed".to_string()),
            Err(error) => return Err(format!("failed to parse XLSX root relationships: {error}")),
            _ => {}
        }
    }
    let target = target.ok_or("XLSX root relationships is missing officeDocument")?;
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
    match indices.get(&normalize_zip_path(path.as_bytes())) {
        None => Ok(None),
        Some(None) => Err(format!("XLSX entry path is ambiguous: {path}")),
        Some(Some(index)) => read_zip_entry_capped(archive, *index, scanned_bytes).map(Some),
    }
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

/// Mirrors calamine `RawAttrIter` over `attributes_raw()`: ASCII whitespace
/// (including `\x0C`) around keys is trimmed, values are raw (no entity
/// decoding), and malformed attributes are reported as errors.
fn raw_attributes(element: &BytesStart<'_>) -> Result<Vec<(String, String)>, String> {
    let raw = element.attributes_raw();
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut pos = 0usize;
    let mut pairs = Vec::new();
    while pos < len {
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= len {
            break;
        }
        let key_start = pos;
        while pos < len && bytes[pos] != b'=' {
            pos += 1;
        }
        if pos >= len {
            return Err("failed to parse XLSX attribute: missing '='".to_string());
        }
        let key = raw[key_start..pos].trim_ascii_end().to_string();
        pos += 1;
        while pos < len && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let quote = bytes.get(pos).copied();
        if quote != Some(b'"') && quote != Some(b'\'') {
            return Err("failed to parse XLSX attribute: unquoted value".to_string());
        }
        let quote = quote.unwrap_or(b'"');
        pos += 1;
        let value_start = pos;
        while pos < len && bytes[pos] != quote {
            pos += 1;
        }
        if pos >= len {
            return Err("failed to parse XLSX attribute: unterminated value".to_string());
        }
        let value = raw[value_start..pos].to_string();
        pos += 1;
        pairs.push((key, value));
    }
    Ok(pairs)
}

/// Calamine `get_attrs!` semantics: exact literal attribute name, last match
/// wins, raw value.
fn raw_attr(element: &BytesStart<'_>, key: &str) -> Result<Option<String>, String> {
    let mut value = None;
    for (attribute_key, attribute_value) in raw_attributes(element)? {
        if attribute_key == key {
            value = Some(attribute_value);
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
            .map_err(|error| format!("failed to parse XLSX attribute: {error}")),
        None => Ok(None),
    }
}

/// Local-name attribute match (`id` matches `r:id`), raw value. calamine
/// `read_workbook`'s `for attr in e.iter_raw_attrs()` loop overwrites `rel_id`
/// on every match, so the LAST local-name match wins.
fn raw_attr_local(element: &BytesStart<'_>, local_name: &str) -> Result<Option<String>, String> {
    let mut value = None;
    for (attribute_key, attribute_value) in raw_attributes(element)? {
        if attribute_key == local_name
            || attribute_key
                .strip_suffix(local_name)
                .is_some_and(|prefix| prefix.ends_with(':'))
        {
            value = Some(attribute_value);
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

/// Returns the per-xf fill labels and whether any entries were dropped by the
/// `MAX_STYLE_FILLS`/`MAX_STYLE_XFS` caps (the caller must disclose that
/// truncation rather than dropping tail entries silently, round-2 P3).
fn parse_style_fills(xml: &str) -> Result<(Vec<Option<String>>, bool), String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut fills = Vec::new();
    let mut cell_fill_ids = Vec::new();
    let mut current_fill: Option<Fill> = None;
    let mut in_fills = false;
    let mut in_cell_xfs = false;
    let mut closed = false;
    let mut truncated = false;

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
                    if cell_fill_ids.len() < MAX_STYLE_XFS {
                        cell_fill_ids.push(
                            attr(&element, "fillId")
                                .and_then(|value| value.parse::<usize>().ok())
                                .unwrap_or(0),
                        );
                    } else {
                        truncated = true;
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                // `<fill/>`（空填充）是合法 OOXML：跳过入列会让后续 fillId
                // shift wholesale, silently producing wrong fill annotations;
                // past the cap the tail is dropped to avoid styles.xml memory amplification.
                "fill" if in_fills => {
                    let fill = current_fill.take().unwrap_or_default();
                    if fills.len() < MAX_STYLE_FILLS {
                        fills.push(fill);
                    } else {
                        truncated = true;
                    }
                }
                "patternFill" | "fgColor" | "bgColor" => {
                    apply_fill_element(&mut current_fill, &element);
                }
                "xf" if in_cell_xfs => {
                    if cell_fill_ids.len() < MAX_STYLE_XFS {
                        cell_fill_ids.push(
                            attr(&element, "fillId")
                                .and_then(|value| value.parse::<usize>().ok())
                                .unwrap_or(0),
                        );
                    } else {
                        truncated = true;
                    }
                }
                "styleSheet" => closed = true,
                _ => {}
            },
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                "fill" if in_fills => {
                    let fill = current_fill.take().unwrap_or_default();
                    if fills.len() < MAX_STYLE_FILLS {
                        fills.push(fill);
                    } else {
                        truncated = true;
                    }
                }
                "fills" => in_fills = false,
                "cellXfs" => in_cell_xfs = false,
                "styleSheet" => closed = true,
                _ => {}
            },
            Ok(Event::Eof) => {
                if !closed {
                    return Err("failed to parse XLSX styles: XML is not closed".to_string());
                }
                break;
            }
            Err(error) => return Err(format!("failed to parse XLSX styles: {error}")),
            _ => {}
        }
    }

    let labels = cell_fill_ids
        .into_iter()
        .map(|fill_id| fills.get(fill_id).and_then(Fill::label))
        .collect();
    Ok((labels, truncated))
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
            Ok(Event::Eof) => {
                return Err("XLSX relationships is missing <Relationships>".to_string());
            }
            Err(error) => return Err(format!("failed to parse XLSX relationships: {error}")),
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
            Ok(Event::Eof) => return Err("XLSX relationships is not closed".to_string()),
            Err(error) => return Err(format!("failed to parse XLSX relationships: {error}")),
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
                // calamine defaults missing name/rel-id to "" and still
                // registers the sheet; mirror that so a default-name sheet is
                // not silently skipped from structure notes.
                let name = decoded_attr(&element, "name")?.unwrap_or_default();
                let id = raw_attr_local(&element, "id")?.unwrap_or_default();
                sheets.push((name, id));
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "workbook" => break,
            Ok(Event::Eof) => return Err("XLSX workbook is not closed".to_string()),
            Err(error) => return Err(format!("failed to parse XLSX sheets: {error}")),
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
                // Count both start and self-closing cells: only a sheet with
                // no `<c>` of any kind is provably formula-free for the scan
                // skip.
                annotations.seen_cell = true;
                if let (Some(cell), Some(style_id)) = (
                    decoded_attr(&element, "r")?,
                    decoded_attr(&element, "s")?.and_then(|value| value.parse::<usize>().ok()),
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
                annotations.seen_cell = true;
                if let (Some(cell), Some(style_id)) = (
                    decoded_attr(&element, "r")?,
                    decoded_attr(&element, "s")?.and_then(|value| value.parse::<usize>().ok()),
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
                if let Some(range) = decoded_attr(&element, "ref")? {
                    if annotations.merged_ranges.len() < MAX_MERGED_RANGES {
                        annotations.merged_ranges.push(flatten_text(&range));
                    } else {
                        annotations.merges_truncated = true;
                    }
                }
            }
            Ok(Event::End(element)) if element.local_name().as_ref() == "worksheet" => break,
            Ok(Event::Empty(element)) if element.local_name().as_ref() == "worksheet" => break,
            Ok(Event::Eof) => {
                return Err("failed to parse XLSX sheet structure: XML is not closed".to_string());
            }
            Err(error) => return Err(format!("failed to parse XLSX sheet structure: {error}")),
            _ => {}
        }
    }
    Ok(annotations)
}

/// Shared parts of [`synthetic_xlsx_fixture`] with a caller-supplied
/// `xl/worksheets/sheet1.xml`, so reviewed fixture variants stay a one-argument
/// diff from the original instead of duplicating the part list.
#[cfg(test)]
pub(super) fn synthetic_xlsx_workbook(sheet1_xml: &str) -> Vec<u8> {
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
            ("xl/worksheets/sheet1.xml", sheet1_xml),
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
pub(super) fn synthetic_xlsx_fixture() -> Vec<u8> {
    synthetic_xlsx_workbook(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:D4"/><sheetData><row r="1"><c r="A1" s="1" t="inlineStr"><is><t>START</t></is></c></row><row r="2"><c r="C2" s="1"/></row><row r="3"><c r="D3"><f t="shared" ref="D3:D4" si="0">SUM(A1:B1)</f><v>3</v></c></row><row r="4"><c r="D4"><f t="shared" si="0"/><v>5</v></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#,
    )
}

/// Round-39 review P2 fixture: the reviewer's variant of
/// [`synthetic_xlsx_fixture`] — A1's inline string is one preserved space
/// instead of "START" and the shared-formula rows 3-4 are removed, while the
/// green fills (A1, C2) and merge A1:B1 stay. calamine 0.40 sees a non-empty
/// value range that renders zero stored values and emits zero formulas: a
/// diagnostic-only body whose only substantive facts are the extracted
/// fill/merge structure notes.
#[cfg(test)]
pub(super) fn space_fill_merge_no_formula_fixture() -> Vec<u8> {
    synthetic_xlsx_workbook(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:D4"/><sheetData><row r="1"><c r="A1" s="1" t="inlineStr"><is><t> </t></is></c></row><row r="2"><c r="C2" s="1"/></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#,
    )
}

/// Round-40 review P2 fixture: [`space_fill_merge_no_formula_fixture`]'s
/// space-only worksheet (preserved space at A1, green fill A1/C2, merge
/// A1:B1) combined with the style-table truncation case — 4097 fills overflow
/// [`MAX_STYLE_FILLS`], so C2's `fillId="4096"` points past the retained
/// table and its fill annotation is omitted while A1's still renders. Zero
/// rendered values and zero formulas keep the body diagnostic-only (CSV
/// fallback eligible); the truncated style table must mark the carried
/// structure disclosure incomplete.
#[cfg(test)]
pub(super) fn truncated_style_space_fill_merge_fixture() -> Vec<u8> {
    let filler = "<fill><patternFill patternType=\"none\"/></fill>";
    let styles = format!(
        "<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\"><fills><fill><patternFill patternType=\"solid\"><fgColor rgb=\"FF00FF00\"/></patternFill></fill>{filler}</fills><cellXfs count=\"2\"><xf fillId=\"0\"/><xf fillId=\"4096\"/></cellXfs></styleSheet>",
        filler = filler.repeat(MAX_STYLE_FILLS)
    );
    xlsx_fixture(&[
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
        ("xl/styles.xml", styles.as_str()),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:C2"/><sheetData><row r="1"><c r="A1" s="0" t="inlineStr"><is><t> </t></is></c></row><row r="2"><c r="C2" s="1"/></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
pub(super) fn xlsx_fixture(files: &[(&str, &str)]) -> Vec<u8> {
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

pub(super) const TEST_CONTENT_TYPES: &str = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/></Types>"#;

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
/// the streaming guard must continue too instead of truncating midway.
#[cfg(test)]
pub(super) fn mismatched_end_tag_before_distant_formula_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></wrong><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row>"#,
    ))
}

/// Unclosed tags: calamine's cell reader fails, so the guard must reject the
/// fixture (never accept a partial span `(1,1)`).
#[cfg(test)]
pub(super) fn malformed_formula_xml_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>1</f><v>1</v></c></row><c r="A1""#,
    )
}

/// XML truncated after a complete formula cell (no `</sheetData>` at EOF):
/// calamine's cell reader fails with XmlEof, so the guard must reject the
/// fixture never the scanned part.
#[cfg(test)]
pub(super) fn truncated_formula_xml_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>1</f><v>1</v></c></row>"#,
    )
}

/// A cell reference carrying a control-whitespace character reference
/// (`A&#10;1`): calamine's raw attribute parsing rejects it; the guard must
/// fail closed, never fall back to a partial span.
#[cfg(test)]
pub(super) fn control_whitespace_reference_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A&#10;1"><f>1</f></c></row>"#,
    ))
}

/// Two sheet names fold to the same display key (`A\nB` and `A B`): the
/// streaming guard must answer each sheet independently from calamine's own
/// lookup (no name-keyed span map remains).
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
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><f>SUM(1)</f></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B2"/></mergeCells></worksheet>"#,
    )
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

    const DIFF_ROOT_RELS: &str = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;

    const DIFF_ONE_SHEET_WORKBOOK: &str = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Map" sheetId="1" r:id="rId1"/></sheets></workbook>"#;

    fn structure_annotations_ok(bytes: &[u8]) -> Result<Option<String>, String> {
        xlsx_structure_annotations(bytes).map(|annotations| annotations.rendered)
    }

    #[test]
    fn preserves_fills_and_merged_ranges() {
        let rendered = structure_annotations_ok(&synthetic_xlsx_fixture())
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
        let rendered = structure_annotations_ok(&bytes).unwrap().unwrap();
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
        let rendered = structure_annotations_ok(&bytes).unwrap().unwrap();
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
        let deep_rendered = structure_annotations_ok(&deep_bytes).unwrap().unwrap();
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
        let backslash_rendered = structure_annotations_ok(&backslash_bytes).unwrap().unwrap();
        assert!(
            backslash_rendered.contains("fill #00FF00: A1, B1"),
            "{backslash_rendered}"
        );
        assert!(
            backslash_rendered.contains("合并区域: A1:B1"),
            "{backslash_rendered}"
        );
    }

    fn two_sheet_zip(
        second_target: &str,
        include_second_xml: bool,
        extra: &[(&str, &str)],
    ) -> Vec<u8> {
        let mut files: Vec<(String, String)> = vec![
            ("[Content_Types].xml".into(), TEST_CONTENT_TYPES.into()),
            (
                "_rels/.rels".into(),
                "<Relationships><Relationship Id=\"r1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>".into(),
            ),
            (
                "xl/workbook.xml".into(),
                "<workbook><sheets><sheet name=\"Good\" r:id=\"rG\"/><sheet name=\"Second\" r:id=\"rS\"/></sheets></workbook>".into(),
            ),
            (
                "xl/_rels/workbook.xml.rels".into(),
                format!(
                    "<Relationships><Relationship Id=\"rG\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/good.xml\"/><Relationship Id=\"rS\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"{second_target}\"/><Relationship Id=\"rC\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet\" Target=\"chartsheets/missing.xml\"/></Relationships>"
                ),
            ),
            ("xl/styles.xml".into(), synthetic_styles_xml().into()),
            (
                "xl/worksheets/good.xml".into(),
                "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" s=\"1\"/></row></sheetData><mergeCells><mergeCell ref=\"A1:B1\"/></mergeCells></worksheet>".into(),
            ),
        ];
        if include_second_xml {
            files.push((
                "xl/worksheets/good2.xml".into(),
                "<worksheet><mergeCell ref=\"C1:C2\"/></worksheet>".into(),
            ));
        }
        for (name, content) in extra {
            files.push(((*name).to_string(), (*content).to_string()));
        }
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, content)| (name.as_str(), content.as_str()))
            .collect();
        xlsx_fixture(&refs)
    }

    fn synthetic_styles_xml() -> &'static str {
        "<styleSheet><fills><fill><patternFill patternType=\"none\"/></fill><fill><patternFill patternType=\"solid\"><fgColor rgb=\"FF00FF00\"/></patternFill></fill></fills><cellXfs><xf fillId=\"0\"/><xf fillId=\"1\"/></cellXfs></styleSheet>"
    }

    #[test]
    fn missing_sheet_xml_keeps_healthy_structure_and_flags_incomplete() {
        let zip = two_sheet_zip("worksheets/absent.xml", false, &[]);
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            annotations.incomplete,
            "missing sheet XML must report partial structure omission"
        );
        let text = annotations.rendered.unwrap();
        assert!(
            text.contains("fill #00FF00: A1") && text.contains("合并区域: A1:B1"),
            "{text}"
        );
    }

    #[test]
    fn nonworksheet_relationships_do_not_flag_structure_incomplete() {
        // A workbook with only Good worksheet plus a chartsheet with missing XML:
        let files = [
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                "<Relationships><Relationship Id=\"r1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>",
            ),
            (
                "xl/workbook.xml",
                "<workbook><sheets><sheet name=\"Good\" r:id=\"rG\"/><sheet name=\"Chart\" r:id=\"rC\"/></sheets></workbook>",
            ),
            (
                "xl/_rels/workbook.xml.rels",
                "<Relationships><Relationship Id=\"rG\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/good.xml\"/><Relationship Id=\"rC\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/chartsheet\" Target=\"chartsheets/missing.xml\"/></Relationships>",
            ),
            ("xl/styles.xml", synthetic_styles_xml()),
            (
                "xl/worksheets/good.xml",
                "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" s=\"1\"/></row></sheetData></worksheet>",
            ),
        ];
        let zip = xlsx_fixture(&files);
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            !annotations.incomplete,
            "chartsheet parts must not fail worksheet annotations: {annotations:?}"
        );
        assert!(annotations.rendered.unwrap().contains("fill #00FF00: A1"));
    }

    #[test]
    fn ambiguous_styles_collision_flags_partial_but_keeps_merges() {
        let zip = two_sheet_zip(
            "worksheets/good2.xml",
            true,
            &[("XL/STYLES.XML", synthetic_styles_xml())],
        );
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            annotations.incomplete,
            "ambiguous styles.xml must flag partial structure omission"
        );
        let text = annotations.rendered.unwrap();
        assert!(text.contains("合并区域: A1:B1"), "{text}");
        assert!(
            !text.contains("fill #00FF00"),
            "ambiguous fills must not be guessed: {text}"
        );
    }

    #[test]
    fn invalid_utf8_reads_still_charge_cumulative_byte_budget() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut bytes);
            for name in ["a.xml", "b.xml"] {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                let mut payload = vec![b' '; 100_000];
                payload.push(0xFF);
                zip.write_all(&payload).unwrap();
            }
            zip.finish().unwrap();
        }
        let mut archive = zip::ZipArchive::new(bytes).unwrap();
        let mut scanned = 0u64;
        assert!(read_zip_entry_capped(&mut archive, 0, &mut scanned).is_err());
        assert_eq!(
            scanned, 100_001,
            "bytes read before UTF-8 failure must be charged"
        );
        assert!(read_zip_entry_capped(&mut archive, 1, &mut scanned).is_err());
        assert_eq!(scanned, 200_002);
    }

    #[test]
    fn read_zip_entry_capped_rejects_straddling_budget_and_accepts_exact_boundary() {
        use std::io::Write;
        use zip::write::SimpleFileOptions;
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut bytes);
            zip.start_file("exact.xml", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"0123456789abcdefghij").unwrap();
            zip.start_file("over.xml", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"0123456789abcdefghijk").unwrap();
            zip.finish().unwrap();
        }
        let mut archive = zip::ZipArchive::new(bytes).unwrap();
        let mut scanned = MAX_STRUCTURE_SCAN_BYTES - 20;
        assert!(read_zip_entry_capped(&mut archive, 0, &mut scanned).is_ok());
        assert_eq!(scanned, MAX_STRUCTURE_SCAN_BYTES);

        let mut scanned = MAX_STRUCTURE_SCAN_BYTES - 20;
        assert!(
            read_zip_entry_capped(&mut archive, 1, &mut scanned).is_err(),
            "straddling entry must fail budget instead of truncating silently"
        );
        assert!(scanned > MAX_STRUCTURE_SCAN_BYTES);
    }

    #[test]
    fn truncated_sheet_and_styles_xml_are_rejected() {
        assert!(parse_sheet_annotations("<worksheet><sheetData/></worksheet>", &[]).is_ok());
        assert!(parse_sheet_annotations("<worksheet><sheetData/>", &[]).is_err());
        assert!(parse_style_fills("<styleSheet><fills/></styleSheet>").is_ok());
        assert!(parse_style_fills("<styleSheet><fills/>").is_err());
    }

    #[test]
    fn malformed_styles_parse_error_keeps_healthy_merges_and_flags_incomplete() {
        let files = [
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                "<Relationships><Relationship Id=\"r1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>",
            ),
            (
                "xl/workbook.xml",
                "<workbook><sheets><sheet name=\"Good\" r:id=\"rG\"/></sheets></workbook>",
            ),
            (
                "xl/_rels/workbook.xml.rels",
                "<Relationships><Relationship Id=\"rG\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/good.xml\"/></Relationships>",
            ),
            ("xl/styles.xml", "<styleSheet><fills></styleSheet>"),
            (
                "xl/worksheets/good.xml",
                "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" s=\"1\"/></row></sheetData><mergeCells><mergeCell ref=\"A1:B1\"/></mergeCells></worksheet>",
            ),
        ];
        let zip = xlsx_fixture(&files);
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            annotations.incomplete,
            "malformed styles must flag partial omission"
        );
        let text = annotations.rendered.unwrap();
        assert!(text.contains("合并区域: A1:B1"), "{text}");
        assert!(!text.contains("fill "), "{text}");
    }

    #[test]
    fn parse_sheets_mirrors_calamine_defaults_and_raw_attrs() {
        let xml = format!(
            "<workbook><sheets><sheet r:id=\"rBig\"/><sheet name=\"Map\" r:id=\"rSmall\" r:id{ff}=\"rBig\"/><sheet name=\"Map\"/></sheets></workbook>",
            ff = '\u{c}'
        );
        let parsed = parse_sheets(&xml).unwrap();
        assert_eq!(
            parsed,
            vec![
                (String::new(), "rBig".to_string()),
                ("Map".to_string(), "rBig".to_string()),
                ("Map".to_string(), String::new()),
            ]
        );
    }

    #[test]
    fn structure_sheet_mapping_mirrors_calamine_form_feed_attribute() {
        let files = [
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                "<Relationships><Relationship Id=\"r1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>",
            ),
            (
                "xl/workbook.xml",
                "<workbook><sheets><sheet name=\"Map\" r:id=\"rSmall\" r:id\u{c}=\"rBig\"/></sheets></workbook>",
            ),
            (
                "xl/_rels/workbook.xml.rels",
                "<Relationships><Relationship Id=\"rSmall\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/small.xml\"/><Relationship Id=\"rBig\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/big.xml\"/></Relationships>",
            ),
            (
                "xl/worksheets/small.xml",
                "<worksheet><mergeCells><mergeCell ref=\"A1:A1\"/></mergeCells></worksheet>",
            ),
            (
                "xl/worksheets/big.xml",
                "<worksheet><mergeCells><mergeCell ref=\"B2:C3\"/></mergeCells></worksheet>",
            ),
        ];
        let zip = xlsx_fixture(&files);
        let rendered = structure_annotations_ok(&zip).unwrap().unwrap();
        assert!(rendered.contains("合并区域: B2:C3"), "{rendered}");
    }

    #[test]
    fn formula_span_bounds_boundary_and_saturation() {
        let mut bounds = FormulaSpanBounds::new();
        assert!(bounds.push(0, 0));
        assert!(bounds.push(2047, 2047));
        assert!(!bounds.push(2048, 2048));
        let mut extreme = FormulaSpanBounds::new();
        assert!(extreme.push(0, 0));
        assert!(!extreme.push(u32::MAX, u32::MAX));
    }

    #[test]
    fn huge_fill_label_is_length_bounded() {
        let long = "x".repeat(4_000);
        let xml = format!(
            "<styleSheet><fills><fill><patternFill patternType=\"{long}\"><fgColor indexed=\"{long}\"/></patternFill></fill></fills><cellXfs><xf fillId=\"0\"/></cellXfs></styleSheet>"
        );
        let (fills, truncated) = parse_style_fills(&xml).unwrap();
        assert!(!truncated);
        assert_eq!(fills.len(), 1);
        let label = fills[0].as_ref().expect("solid-like fill label");
        assert!(
            label.chars().count() <= MAX_FILL_LABEL_CHARS,
            "label length {} exceeds cap",
            label.chars().count()
        );
    }

    #[test]
    fn parse_sheet_annotations_reports_seen_cells() {
        // A sheetData with no `<c>` of any kind (junk comments/PIs only) must
        // report seen_cell = false so the ingest scan pass can skip it; both
        // start and self-closing cells count.
        let junk = parse_sheet_annotations(
            "<worksheet><sheetData><!-- comment only --></sheetData></worksheet>",
            &[],
        )
        .unwrap();
        assert!(!junk.seen_cell);
        assert!(junk.fills.is_empty());

        let start_cell = parse_sheet_annotations(
            "<worksheet><sheetData><row r=\"1\"><c r=\"A1\"><f>SUM(1)</f><v>1</v></c></row></sheetData></worksheet>",
            &[],
        )
        .unwrap();
        assert!(start_cell.seen_cell);

        let self_closing_cell = parse_sheet_annotations(
            "<worksheet><sheetData><row r=\"1\"><c r=\"A1\" s=\"0\"/></row></sheetData></worksheet>",
            &[],
        )
        .unwrap();
        assert!(self_closing_cell.seen_cell);
    }

    #[test]
    fn style_caps_report_truncation() {
        // One fill past MAX_STYLE_FILLS must be disclosed, not dropped
        // silently (round-2 P3: the cell/merge caps disclose, these did not).
        let filler = "<fill><patternFill patternType=\"none\"/></fill>";
        let xml = format!(
            "<styleSheet><fills>{filler}</fills><cellXfs><xf fillId=\"0\"/></cellXfs></styleSheet>",
            filler = filler.repeat(MAX_STYLE_FILLS + 1)
        );
        let (fills, truncated) = parse_style_fills(&xml).unwrap();
        // The return value is per-xf fill labels: one `<xf fillId="0"/>` maps
        // to exactly one label even though the FILL list overflowed its cap.
        assert_eq!(fills.len(), 1);
        assert!(truncated, "fill cap overflow must report truncation");

        let xf = "<xf fillId=\"0\"/>";
        let xml = format!(
            "<styleSheet><fills><fill><patternFill patternType=\"none\"/></fill></fills><cellXfs>{xf}</cellXfs></styleSheet>",
            xf = xf.repeat(MAX_STYLE_XFS + 1)
        );
        let (labels, truncated) = parse_style_fills(&xml).unwrap();
        assert_eq!(labels.len(), MAX_STYLE_XFS);
        assert!(truncated, "xf cap overflow must report truncation");
    }

    #[test]
    fn style_fill_cap_truncation_flags_incomplete_and_keeps_healthy_fills() {
        // End-to-end: 4097 fills overflow the cap, the healthy fill still
        // renders, and the truncation reaches the `incomplete` flag so the
        // ingest prepends the omission note.
        let filler = "<fill><patternFill patternType=\"none\"/></fill>";
        let styles = format!(
            "<styleSheet><fills>{healthy}{filler}</fills><cellXfs count=\"1\"><xf fillId=\"0\"/></cellXfs></styleSheet>",
            healthy = "<fill><patternFill patternType=\"solid\"><fgColor rgb=\"FF00FF00\"/></patternFill></fill>",
            filler = filler.repeat(MAX_STYLE_FILLS)
        );
        let files = [
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                "<Relationships><Relationship Id=\"r1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>",
            ),
            (
                "xl/workbook.xml",
                "<workbook><sheets><sheet name=\"Map\" r:id=\"rG\"/></sheets></workbook>",
            ),
            (
                "xl/_rels/workbook.xml.rels",
                "<Relationships><Relationship Id=\"rG\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/good.xml\"/></Relationships>",
            ),
            ("xl/styles.xml", styles.as_str()),
            (
                "xl/worksheets/good.xml",
                "<worksheet><sheetData><row r=\"2\"><c r=\"B2\" s=\"0\"/></row></sheetData></worksheet>",
            ),
        ];
        let zip = xlsx_fixture(&files);
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            annotations.incomplete,
            "fill cap truncation must flag incomplete"
        );
        let text = annotations.rendered.unwrap();
        assert!(text.contains("fill #00FF00: B2"), "{text}");
    }

    #[test]
    fn merge_cap_truncation_flags_incomplete_and_keeps_rendered_note() {
        // End-to-end: merge ranges past MAX_MERGED_RANGES render the tail
        // note, and the truncation must also reach `incomplete` so the
        // ingest prepends the aggregate omission note (the tail note alone
        // falls beyond the staged preview; review 2026-12-28).
        let merges = "<mergeCell ref=\"A1:B1\"/>".repeat(MAX_MERGED_RANGES + 1);
        let sheet = format!(
            "<worksheet><sheetData><row r=\"1\"><c r=\"A1\"/></row></sheetData><mergeCells>{merges}</mergeCells></worksheet>"
        );
        let zip = single_sheet_workbook_fixture(&sheet);
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            annotations.incomplete,
            "merge cap truncation must flag incomplete"
        );
        let text = annotations.rendered.unwrap();
        assert!(
            text.contains("合并区域过多，以上列表已截断"),
            "rendered per-sheet detail must be preserved: {text}"
        );
        assert!(text.contains("合并区域: "), "{text}");
    }

    #[test]
    fn style_cell_cap_truncation_flags_incomplete_and_keeps_rendered_note() {
        // End-to-end: styled cells past MAX_STYLE_CELLS set the per-sheet
        // flag; it must reach `incomplete` (aggregate omission note) while
        // the rendered fill list and its truncation note stay intact.
        let cells = "<c r=\"A1\" s=\"1\"/>".repeat(MAX_STYLE_CELLS + 1);
        let sheet =
            format!("<worksheet><sheetData><row r=\"1\">{cells}</row></sheetData></worksheet>");
        let files = [
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                "<Relationships><Relationship Id=\"r1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>",
            ),
            (
                "xl/workbook.xml",
                "<workbook><sheets><sheet name=\"Map\" r:id=\"rG\"/></sheets></workbook>",
            ),
            (
                "xl/_rels/workbook.xml.rels",
                "<Relationships><Relationship Id=\"rG\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/good.xml\"/></Relationships>",
            ),
            ("xl/styles.xml", synthetic_styles_xml()),
            ("xl/worksheets/good.xml", sheet.as_str()),
        ];
        let zip = xlsx_fixture(&files);
        let annotations = xlsx_structure_annotations(&zip).unwrap();
        assert!(
            annotations.incomplete,
            "style cell cap truncation must flag incomplete"
        );
        let text = annotations.rendered.unwrap();
        assert!(text.contains("fill #00FF00"), "{text}");
        assert!(
            text.contains("填充单元格过多，以上列表已截断"),
            "rendered per-sheet detail must be preserved: {text}"
        );
    }
}
