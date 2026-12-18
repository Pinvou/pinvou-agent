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
/// 公式跨度预扫会逐表解压 XML；单表受 `MAX_XML_ENTRY_BYTES` 约束，多表还需
/// 总量上限，避免大量表各自 32 MiB 造成无界解压/扫描。超过即 fail-closed。
const MAX_FORMULA_PRESCAN_BYTES: u64 = 64 * 1024 * 1024;
/// calamine 坐标网格上限（1-based 行/列最大值），镜像其 get_row/get_row_column。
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
    let style_fills = read_zip_text(&mut archive, "xl/styles.xml")?
        .map(|styles| parse_style_fills(&styles))
        .transpose()?
        .unwrap_or_default();

    let workbook = read_zip_text(&mut archive, "xl/workbook.xml")?
        .ok_or_else(|| "XLSX 缺少 workbook.xml".to_string())?;
    let relationships = read_zip_text(&mut archive, "xl/_rels/workbook.xml.rels")?
        .ok_or_else(|| "XLSX 缺少 workbook relationships".to_string())?;
    let relationship_targets = parse_relationship_targets(&relationships)?;
    let sheets = parse_sheets(&workbook)?;

    let mut rendered = String::new();
    for (sheet_name, relationship_id) in sheets {
        let Some(target) = relationship_targets.get(&relationship_id) else {
            continue;
        };
        let Some(path) = normalized_sheet_path(target) else {
            continue;
        };
        let Some(xml) = read_zip_text(&mut archive, &path)? else {
            continue;
        };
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

/// 每表公式格跨度 `(rows, cols)`（按表名索引）。`None` 表示 bytes 不是
/// OOXML 工作簿或预扫失败：calamine 对 XLS/ODS 的公式 Range 是打开时预构建、
/// 网格有界，无需守卫；XLSX/XLSB 预扫失败必须 fail-closed（调用方跳过公式
/// 提取）。工作表路径解析镜像 calamine 自身逻辑（基目录与 workbook 文件名
/// 取自根 `_rels/.rels` 的 officeDocument Target），非 `xl/` 布局无法绕过守卫。
pub(super) fn xlsx_formula_span_limits(bytes: &[u8]) -> Option<HashMap<String, (u64, u64)>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let (base, workbook_name) = workbook_location(&mut archive).ok()?;
    let workbook = read_zip_text(&mut archive, &format!("{base}{workbook_name}")).ok()??;
    let relationships =
        read_zip_text(&mut archive, &format!("{base}_rels/{workbook_name}.rels")).ok()??;
    let relationship_targets = parse_relationship_targets(&relationships).ok()?;
    let mut limits = HashMap::new();
    let mut scanned_bytes = (workbook.len() as u64).checked_add(relationships.len() as u64)?;
    for (sheet_name, relationship_id) in parse_sheets(&workbook).ok()? {
        let Some(target) = relationship_targets.get(&relationship_id) else {
            return None;
        };
        let path = if let Some(absolute) = target.strip_prefix('/') {
            absolute.to_string()
        } else {
            format!("{base}{target}")
        };
        let xml = read_zip_text(&mut archive, &path).ok()??;
        scanned_bytes = scanned_bytes.checked_add(xml.len() as u64)?;
        if scanned_bytes > MAX_FORMULA_PRESCAN_BYTES {
            return None;
        }
        let (rows, cols) = formula_cell_span(&xml)?;
        // 扁平化后的键必须唯一：`A\nB` 与 `A B` 会折叠成同一键并继承另一
        // 张表的跨度，重复键一律 fail-closed。
        if limits
            .insert(flatten_text(&sheet_name), (rows, cols))
            .is_some()
        {
            return None;
        }
    }
    Some(limits)
}

/// 判断某工作表能否安全调用 `worksheet_formula`。缺失工作表键/预扫缺失/
/// 跨度超限都返回 false（fail-closed）。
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

/// calamine `Xlsx::read_package_relationships` 的镜像：workbook 位置取自根
/// `_rels/.rels` 中 officeDocument 关系 Target（剥离开头 `/`），返回
/// `(基目录, workbook 文件名)`；非标准 workbook 文件名同样镜像。
fn workbook_location<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<(String, String), String> {
    let root_rels = read_zip_text(archive, "_rels/.rels")?.ok_or("_rels/.rels 缺失")?;
    let mut reader = Reader::from_str(&root_rels);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    let mut target = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "Relationship" =>
            {
                let is_office_document =
                    raw_attr(&element, "Type")?.is_some_and(|relationship_type| {
                        relationship_type.ends_with("/relationships/officeDocument")
                    });
                if is_office_document {
                    target = decoded_attr(&element, "Target")?;
                }
            }
            Ok(Event::Eof) => break,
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

/// 工作表内公式格的跨度 `(rows, cols)`。镜像 calamine `XlsxCellReader`
/// 的定位语义：`row r` 设置当前行、`</row>` 行号自增并重置列、`c` 无 `r`
/// 时按 `(row_index, col_index)` 顺序递推、`c` 有 `r` 时更新 `col_index`；
/// 数组公式 `ref` 范围同样可能给范围内单元格赋予公式（以范围右下角计入
/// 跨度，fail-closed）。任何解析/属性错误都返回 `None`，绝不返回部分跨度。
fn formula_cell_span(xml: &str) -> Option<(u64, u64)> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    let mut max_row = 0u64;
    let mut max_col = 0u64;
    let mut row_index = 0u64;
    let mut col_index = 0u64;
    let mut current_cell: Option<(u64, u64)> = None;
    let mut current_has_formula = false;
    let mut in_sheet_data = false;
    let mut finished_sheet_data = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                "sheetData" => in_sheet_data = true,
                "row" if in_sheet_data => {
                    if let Some(r) = raw_attr(&element, "r").ok()? {
                        row_index = parse_row_reference(&r)?;
                    }
                }
                "c" if in_sheet_data => {
                    let pos = if let Some(r) = raw_attr(&element, "r").ok()? {
                        let (row, col) = parse_cell_reference(&r)?;
                        col_index = col;
                        (row, col)
                    } else {
                        (row_index, col_index)
                    };
                    current_cell = Some(pos);
                    current_has_formula = false;
                }
                "f" if in_sheet_data => {
                    let t_attr = raw_attr(&element, "t").ok()?;
                    let _si_attr = raw_attr(&element, "si").ok()?;
                    let ref_attr = raw_attr(&element, "ref").ok()?;
                    if current_cell.is_some() {
                        current_has_formula = true;
                        if t_attr.as_deref() == Some("array") {
                            if let Some(range) = ref_attr {
                                let (_, end) = parse_dimension(&range)?;
                                max_row = max_row.max(end.0);
                                max_col = max_col.max(end.1);
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                "sheetData" => {
                    finished_sheet_data = true;
                    break;
                }
                "row" if in_sheet_data => {
                    if let Some(r) = raw_attr(&element, "r").ok()? {
                        row_index = parse_row_reference(&r)?;
                    }
                    row_index = row_index.checked_add(1)?;
                    col_index = 0;
                }
                "c" if in_sheet_data => {
                    if let Some(r) = raw_attr(&element, "r").ok()? {
                        let (_row, col) = parse_cell_reference(&r)?;
                        col_index = col;
                    }
                    col_index = col_index.checked_add(1)?;
                }
                "f" if in_sheet_data => {
                    let t_attr = raw_attr(&element, "t").ok()?;
                    let _si_attr = raw_attr(&element, "si").ok()?;
                    let ref_attr = raw_attr(&element, "ref").ok()?;
                    if current_cell.is_some() {
                        current_has_formula = true;
                        if t_attr.as_deref() == Some("array") {
                            if let Some(range) = ref_attr {
                                let (_, end) = parse_dimension(&range)?;
                                max_row = max_row.max(end.0);
                                max_col = max_col.max(end.1);
                            }
                        }
                    }
                }
                _ => {}
            },
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                "sheetData" => {
                    finished_sheet_data = true;
                    break;
                }
                "row" if in_sheet_data => {
                    row_index = row_index.checked_add(1)?;
                    col_index = 0;
                }
                "c" if in_sheet_data => {
                    if let Some((row, col)) = current_cell.take() {
                        if current_has_formula {
                            max_row = max_row.max(row);
                            max_col = max_col.max(col);
                        }
                    }
                    current_has_formula = false;
                    col_index = col_index.checked_add(1)?;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => return None,
            _ => {}
        }
    }
    if !finished_sheet_data {
        return None;
    }
    Some((max_row.saturating_add(1), max_col.saturating_add(1)))
}
/// A1 风格引用（可带列或仅行，镜像 calamine `get_row_and_optional_column`）
/// → 零基 `(row, Option<col>)`；越出 XLSX 网格或畸形输入返回 `None`。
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

/// A1 风格单元格引用 → 零基 `(row, col)`；缺列/畸形/越界返回 `None`。
fn parse_cell_reference(reference: &str) -> Option<(u64, u64)> {
    let (row, column) = parse_row_and_optional_column(reference)?;
    Some((row, column?))
}

/// calamine `get_dimension` 的镜像：`start:end`（或单个引用），反转顺序自动
/// 归一化；任一角非法返回 `None`。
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

fn read_zip_text<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
    path: &str,
) -> Result<Option<String>, String> {
    let file = match archive.by_name(path) {
        Ok(file) => file,
        Err(zip::result::ZipError::FileNotFound) => return Ok(None),
        Err(error) => return Err(format!("读取 XLSX 条目失败: {error}")),
    };
    let mut text = String::new();
    file.take(MAX_XML_ENTRY_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("读取 XLSX XML 失败: {error}"))?;
    if text.len() as u64 > MAX_XML_ENTRY_BYTES {
        return Err(format!(
            "XLSX XML 条目超过 {} MiB 限制",
            MAX_XML_ENTRY_BYTES / 1024 / 1024
        ));
    }
    Ok(Some(text))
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

/// 按 calamine `raw_attr` 语义读取字面量属性名（不做命名空间本地名匹配、
/// 不做实体解码/空白归一化），畸形属性返回错误。
fn raw_attr(element: &BytesStart<'_>, key: &str) -> Result<Option<String>, String> {
    element
        .try_get_attribute(key)
        .map(|attribute| attribute.map(|attribute| attribute.value.into_owned()))
        .map_err(|error| format!("解析 XLSX 属性失败: {error}"))
}

/// calamine `decode_attr` 语义：字面量属性名 + 实体反转义。
fn decoded_attr(element: &BytesStart<'_>, key: &str) -> Result<Option<String>, String> {
    match raw_attr(element, key)? {
        Some(raw) => unescape(&raw)
            .map(|value| Some(value.into_owned()))
            .map_err(|error| format!("解析 XLSX 属性失败: {error}")),
        None => Ok(None),
    }
}

/// calamine `raw_attr_local` 语义：按本地名匹配（`id` 可匹配 `r:id`），原始值。
fn raw_attr_local(element: &BytesStart<'_>, local_name: &str) -> Result<Option<String>, String> {
    for attribute in element.attributes().with_checks(false) {
        let attribute = attribute.map_err(|error| format!("解析 XLSX 属性失败: {error}"))?;
        let key = attribute.key.as_ref();
        if key == local_name
            || key
                .strip_suffix(local_name)
                .is_some_and(|prefix| prefix.ends_with(':'))
        {
            return Ok(Some(attribute.value.into_owned()));
        }
    }
    Ok(None)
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

fn parse_relationship_targets(xml: &str) -> Result<HashMap<String, String>, String> {
    let mut reader = Reader::from_str(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    let mut targets = HashMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "Relationship" =>
            {
                if let (Some(id), Some(target)) =
                    (raw_attr(&element, "Id")?, raw_attr(&element, "Target")?)
                {
                    targets.insert(id, target);
                }
            }
            Ok(Event::Eof) => break,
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
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "sheet" =>
            {
                if let (Some(name), Some(id)) = (
                    decoded_attr(&element, "name")?,
                    raw_attr_local(&element, "id")?,
                ) {
                    sheets.push((name, id));
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("解析 XLSX 工作表失败: {error}")),
            _ => {}
        }
    }
    Ok(sheets)
}

fn normalized_sheet_path(target: &str) -> Option<String> {
    let target = target.trim_start_matches('/');
    let candidate = if target.starts_with("xl/") {
        target.to_string()
    } else {
        format!("xl/{target}")
    };
    (!candidate.split('/').any(|part| part == "..") && candidate.starts_with("xl/"))
        .then_some(candidate)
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
fn single_sheet_workbook_fixture(sheet_xml: &str) -> Vec<u8> {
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

/// 无 `r` 单元格按行号+顺序列递推，`<row r="1048576">` 下 5 个无 `r` 公式格
/// 的张成为 1048576 × 5 = 5,242,880 > 4 MiB 跨度帽（calamine 会真实物化）。
#[cfg(test)]
pub(super) fn unreferenced_cells_row_span_fixture() -> Vec<u8> {
    let cells = r#"<c><f>1</f></c>"#.repeat(5);
    single_sheet_workbook_fixture(&sheet_xml(&format!(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1048576">{cells}</row>"#
    )))
}

/// 数组公式 `ref` 范围把范围内单元格也赋予公式：范围右下角 E1000000 必须
/// 计入跨度（1,000,000 × 5 > 4 MiB 跨度帽）。
#[cfg(test)]
pub(super) fn array_formula_ref_span_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f t="array" ref="A1:E1000000">1</f><v>1</v></c></row><row r="1000000"><c r="E1000000"/></row>"#,
    ))
}

/// 命名空间前缀属性 `x:r` 先于字面量 `r`：calamine `raw_attr` 只认字面量
/// `r`，守卫若按本地名匹配会选到 `x:r="A1"`，漏掉真实的远端公式格。
#[cfg(test)]
pub(super) fn literal_r_attribute_span_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c x:r="A1" r="A1"><f>1</f></c></row><row r="1048576"><c x:r="A1" r="XFD1048576"><f>2</f></c></row>"#,
    ))
}

/// 错配结束标签在远端公式格之前：calamine（`check_end_names=false`）会继续
/// 扫到远端公式格，守卫必须同样继续而不能中途截断。
#[cfg(test)]
pub(super) fn mismatched_end_tag_before_distant_formula_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></wrong><row r="1048576"><c r="XFD1048576"><f>SUM(1)</f></c></row>"#,
    ))
}

/// 未闭合标签：预扫必须返回 `None`（不得返回已扫描到的部分跨度 `(1,1)`）。
#[cfg(test)]
pub(super) fn malformed_formula_xml_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>1</f><v>1</v></c></row><c r="A1""#,
    )
}

/// XML 在完整公式格之后被截断（EOF 时没有 `</sheetData>`）：calamine 的
/// next_formula 以 XmlEof 失败，预扫同样返回 `None`，不得返回已扫描部分。
#[cfg(test)]
pub(super) fn truncated_formula_xml_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>1</f><v>1</v></c></row>"#,
    )
}

/// 单元格引用携带控制空白字符引用（`A&#10;1`）：calamine 原始属性解析
/// 拒绝该引用；守卫必须 fail-closed 返回 `None`，不得回退为部分跨度。
#[cfg(test)]
pub(super) fn control_whitespace_reference_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A&#10;1"><f>1</f></c></row>"#,
    ))
}

/// 两张表名经 `flatten_text` 折叠后碰撞（`A\nB` 与 `A B`）：扁平键重复必须
/// fail-closed 返回 `None`，否则一张表会继承另一张表的小跨度。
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

/// 跨度略超 4 MiB 帽但低于 calamine 的 1e8 物化上限（1,000,000 × 5 =
/// 5,000,000）：守卫必须拦截；用非 `.xlsx` 文件名验证 OOXML 判定不依赖扩展名。
#[cfg(test)]
pub(super) fn medium_formula_span_fixture() -> Vec<u8> {
    single_sheet_workbook_fixture(&sheet_xml(
        r#"<row r="1"><c r="A1"><f>SUM(1)</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><f>SUM(1)</f></c></row>"#,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn rejects_relationship_path_traversal() {
        assert_eq!(normalized_sheet_path("../secrets.xml"), None);
        assert_eq!(
            normalized_sheet_path("worksheets/sheet1.xml").as_deref(),
            Some("xl/worksheets/sheet1.xml")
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
        assert_eq!(limits.get("Map"), Some(&(4, 4)));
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
        // 越规行号（2^32-1）：calamine get_row/get_row_column 直接拒绝；
        // 预扫镜像其解析语义，无法可靠定位时返回 None（fail-closed），
        // 调用方据此跳过公式提取。
        assert!(xlsx_formula_span_limits(&overspec_row_fixture()).is_none());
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
        assert!(xlsx_formula_span_limits(&malformed_formula_xml_fixture()).is_none());
        assert!(xlsx_formula_span_limits(&truncated_formula_xml_fixture()).is_none());
        assert!(xlsx_formula_span_limits(&control_whitespace_reference_fixture()).is_none());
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
        assert_eq!(limits.get("Base"), Some(&(2, 2)));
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
}
