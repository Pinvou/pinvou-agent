//! XLSX-only structural metadata extraction.
//!
//! Calamine intentionally exposes cell values rather than presentation styles.
//! Some spreadsheets encode essential meaning in fill colors or merged
//! regions, so retain those OOXML facts as compact text annotations. Formula
//! extraction stays on calamine so shared formulas are expanded correctly.

use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};
use std::collections::{BTreeMap, HashMap};
use std::io::{Cursor, Read, Seek};

const MAX_STYLE_CELLS: usize = 4_096;
const MAX_MERGED_RANGES: usize = 1_024;
const MAX_XML_ENTRY_BYTES: u64 = 32 * 1024 * 1024;

/// 上限单个工作表公式格张成面积。calamine 的 `worksheet_formula` 会按公式格
/// `r` 属性极值把 `Range<String>` 物化成稠密网格（`Range::from_sparse`），
/// 恶意文件两个对角公式格即可触发 PB 级单次分配并 abort 宿主进程，必须在
/// 调用前按内容预扫跨度。
pub(super) const MAX_FORMULA_SPAN_CELLS: u64 = 4 * 1024 * 1024;

/// 上限单个工作表值格张成面积（携带值的最小外接矩形，不只是公式格）。
/// calamine 的 `worksheet_range` 把**非空**值格 `r` 属性的最小外接矩形
/// 物化成稠密网格（Empty 格在 `from_sparse` 前被丢弃，`sparse_bounds` 取
/// min/max 两角）：两个携带值/内联字符串的对角值格即可触发远超需求的一次性
/// 分配。4 MiB 格 ≈ Data 枚举 24-32 字节 × 4M ≈ 96-128 MiB 的稠密 Range
/// 内存上界，与 MAX_FORMULA_SPAN_CELLS 同阶；calamine 自带的
/// MAX_CELLS(1e8) 上界 ≈ 2.4-3.2 GiB，先行预扫把窗口收紧到与公式守卫同阶。
/// 残余：XLS/ODS 在 calamine 打开时即构建稠密网格（且 ODS 去重进
/// BTreeMap），预扫触不到它们，只能依赖 calamine 自带的打开期上限。
pub(super) const MAX_VALUE_SPAN_CELLS: u64 = 4 * 1024 * 1024;

/// 单个工作表预扫出的两套跨度 `(rows, cols)`：`formula` 是公式格张成（守卫
/// `worksheet_formula` 的稠密物化），`cells` 是携带值单元格的张成（守卫
/// `worksheet_range` 的稠密物化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SheetSpans {
    pub(super) formula: (u64, u64),
    pub(super) cells: (u64, u64),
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

/// Structure annotations plus whether any per-sheet list hit its cap.
/// Truncation is reported separately so callers can count it as an annotation
/// gap instead of certifying a value-complete workbook as complete.
pub(super) struct XlsxStructureAnnotations {
    pub(super) text: Option<String>,
    pub(super) truncated: bool,
}

pub(super) fn xlsx_structure_annotations(bytes: &[u8]) -> Result<XlsxStructureAnnotations, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|error| format!("打开 XLSX 结构失败: {error}"))?;
    let base = workbook_base_folder(&mut archive)?;
    let style_fills = read_zip_text(&mut archive, &format!("{base}styles.xml"))?
        .map(|styles| parse_style_fills(&styles))
        .transpose()?
        .unwrap_or_default();

    let workbook = read_zip_text(&mut archive, &format!("{base}workbook.xml"))?
        .ok_or_else(|| "XLSX 缺少 workbook.xml".to_string())?;
    let relationships = read_zip_text(&mut archive, &format!("{base}_rels/workbook.xml.rels"))?
        .ok_or_else(|| "XLSX 缺少 workbook relationships".to_string())?;
    let relationship_targets = parse_relationship_targets(&relationships)?;
    let sheets = parse_sheets(&workbook)?;

    let mut rendered = String::new();
    let mut truncated = false;
    for (sheet_name, relationship_id) in sheets {
        let Some(target) = relationship_targets.get(&relationship_id) else {
            continue;
        };
        let Some(path) = normalized_sheet_path(target, &base) else {
            continue;
        };
        let Some(xml) = read_zip_text(&mut archive, &path)? else {
            continue;
        };
        let annotations = parse_sheet_annotations(&xml, &style_fills)?;
        if annotations.style_cells_truncated || annotations.merges_truncated {
            truncated = true;
        }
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
        text: (!rendered.is_empty()).then_some(rendered),
        truncated,
    })
}

/// Each sheet's prescanned spans ([`SheetSpans`]) keyed by the RAW sheet name
/// calamine reports (`sheet_names()`). `None` means the bytes are not an OOXML
/// workbook: calamine's ranges for XLS/ODS are prebuilt and bounded on open,
/// so no guard is needed. Sheet paths mirror calamine's own resolution (base
/// folder from the root `_rels/.rels` officeDocument Target), so a non-`xl/`
/// layout cannot bypass the guard. Keys are deliberately not whitespace-folded:
/// `worksheet_formula(&name)` / `worksheet_range(&name)` look up the raw name,
/// and a folded key would miss sheets whose names contain newlines/tabs/CR.
///
/// calamine resolves duplicate XLSX sheet names FIRST-match against its
/// `sheets` Vec while a plain map insert is last-wins — keep the FIRST
/// occurrence's span so the one occurrence the extractor actually reads is
/// also the one whose span is validated.
pub(super) fn xlsx_sheet_span_limits(bytes: &[u8]) -> Option<HashMap<String, SheetSpans>> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).ok()?;
    let base = workbook_base_folder(&mut archive).ok()?;
    let workbook = read_zip_text(&mut archive, &format!("{base}workbook.xml")).ok()??;
    let relationships =
        read_zip_text(&mut archive, &format!("{base}_rels/workbook.xml.rels")).ok()??;
    let relationship_targets = parse_relationship_targets(&relationships).ok()?;
    let mut limits = HashMap::new();
    for (sheet_name, relationship_id) in parse_sheets(&workbook).ok()? {
        if limits.contains_key(&sheet_name) {
            continue;
        }
        let Some(target) = relationship_targets.get(&relationship_id) else {
            continue;
        };
        let Some(path) = normalized_sheet_path(target, &base) else {
            continue;
        };
        let Ok(Some(xml)) = read_zip_text(&mut archive, &path) else {
            continue;
        };
        let (formula, cells) = cell_spans(&xml);
        limits.insert(sheet_name, SheetSpans { formula, cells });
    }
    Some(limits)
}

/// Whether `bytes` look like an OOXML package: a ZIP archive carrying the
/// mandatory `_rels/.rels` package relationships part. ODS is also ZIP-based
/// but has no `_rels/.rels`, and legacy XLS is CFB, so neither is treated as
/// OOXML by the formula-span guard.
pub(super) fn is_ooxml_package(bytes: &[u8]) -> bool {
    let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    archive.by_name("_rels/.rels").is_ok()
}

/// calamine `Xlsx::read_package_relationships` 的镜像：workbook 基目录取自根
/// `_rels/.rels` 中 officeDocument 关系 Target 的目录前缀（剥离开头 `/`）。
fn workbook_base_folder<R: Read + Seek>(
    archive: &mut zip::ZipArchive<R>,
) -> Result<String, String> {
    let root_rels = read_zip_text(archive, "_rels/.rels")?.ok_or("_rels/.rels 缺失")?;
    let mut reader = Reader::from_str(&root_rels);
    reader.config_mut().trim_text(true);
    let mut target = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "Relationship" =>
            {
                let is_office_document = attr(&element, "Type")
                    .is_some_and(|relationship_type| relationship_type.ends_with("officeDocument"));
                if is_office_document {
                    target = attr(&element, "Target");
                }
            }
            Ok(Event::Eof) => break,
            Err(error) => return Err(format!("解析 XLSX 根 relationships 失败: {error}")),
            _ => {}
        }
    }
    let directory = target
        .as_deref()
        .and_then(|target| target.rfind('/').map(|end| &target[..=end]))
        .map(|directory| directory.strip_prefix('/').unwrap_or(directory));
    Ok(directory.unwrap_or("").to_string())
}

/// 工作表内两套单元格跨度：`(公式格跨度, 值格跨度)`，均为 `(rows, cols)`。
/// 两套跨度都取**最小外接矩形**（携带格 min/max 两角张成）：公式格取自带
/// an `r` attribute and a `<f>` child element; the value span takes every
/// cell calamine `worksheet_range` keeps — the same span calamine's dense
/// materialization produces: `from_sparse` takes the min/max corners via
/// `sparse_bounds`, `fill_sparse` allocates the `(max-min+1)²` grid, and
/// `worksheet_range` also drops, before `from_sparse`,
/// `DataRef::Empty` 单元格——自闭合纯样式格 `<c r="C2" s="1"/>`、只有公式
/// 没有缓存值的格，它们不参与张成，预扫也必须同样排除，否则合法的宽表
/// would be falsely blocked. Whether a `<v>` "carries a value" must therefore
/// mirror the empty-value semantics of calamine `read_value`/`read_v`
/// (xlsx/cells_reader.rs): numeric (`t` missing or `"n"`), shared string
/// (`"s"`), and boolean (`"b"`) parse into `DataRef::Empty` and are dropped
/// when the `<v>` text is empty — a distant cell carrying only a formula with
/// an **empty** cache must not count toward the value span, or a sheet with a
/// real value at A1 plus a distant empty-cache formula (round-16 review P2:
/// `42` at A1, AZ85000 an uncached formula written `<v></v>`) inflates to
/// 85 000×52 ≈ 4.42M cells, crosses the 4 MiB cap, and the only real value is
/// skipped for the whole sheet. Empty text of `t="str"`/`"d"`/`"e"` is kept as
/// `String("")`/`DateTimeIso("")`/`Error(Other(""))` respectively (0.40's
/// `is_empty` only recognizes `DataRef::Empty`), and `<is>` inline strings are
/// always kept (`read_string_with_bufs` returns `Some("")` for an empty
/// `<is></is>`) — these still count toward the span, so the cap for genuine
/// cached values is unchanged. This prescan therefore disables trim and
/// decides "has text" from raw text events, matching the raw text of calamine
/// `trim_text(false)` (`<v> </v>` is a kept value for numeric/shared-string;
/// for boolean `read_bool` trims, so whitespace-only `<v>  </v>` is
/// `DataRef::Empty` too and must not count — counting it inflated the span
/// the same way an empty cache did and skipped the sheet's real value,
/// round-33 review P2). Counting by `max+1` (measured from the A1 origin)
/// would wrongly pull leading empty rows/columns into the span: a sheet whose
/// only value besides A1 is one cell (say AZ85000) actually materializes just
/// 1×1, while origin-based counting reports millions of cells and blocks the
/// whole legitimate sheet. Cells without an `r` attribute are located
/// sequentially in calamine; their span is bounded by the XML entry size and
/// needs no guard.
fn cell_spans(xml: &str) -> ((u64, u64), (u64, u64)) {
    let mut reader = Reader::from_str(xml);
    // Disable trim to match calamine's XLSX reader: `<v> </v>` must arrive as
    // a raw text event to stay distinguishable from `<v></v>` (the latter is
    // an empty cache calamine drops for numeric/shared-string/boolean).
    reader.config_mut().trim_text(false);
    // `(min_row, min_col, max_row, max_col)`; stays `None` while no cell
    // carries content (the span then counts as the empty-sheet placeholder
    // `(1, 1)` and never trips the cap).
    let mut formula_bounds: Option<(u64, u64, u64, u64)> = None;
    let mut cell_bounds: Option<(u64, u64, u64, u64)> = None;
    let mut current_cell: Option<(u64, u64)> = None;
    let mut current_cell_has_value = false;
    let mut current_cell_type = CellValueType::Numeric;
    let mut current_v_open = false;
    let mut current_v_has_text = false;
    let mut formula_cell: Option<(u64, u64)> = None;
    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => match element.local_name().as_ref() {
                "c" => {
                    current_cell =
                        attr(&element, "r").and_then(|reference| parse_cell_reference(&reference));
                    current_cell_has_value = false;
                    current_cell_type = CellValueType::from_attr(attr(&element, "t"));
                    current_v_open = false;
                    current_v_has_text = false;
                }
                "f" => formula_cell = current_cell,
                "v" => {
                    current_v_open = true;
                    current_v_has_text = false;
                    if current_cell_type.empty_v_stays() {
                        current_cell_has_value = true;
                    }
                }
                "is" => current_cell_has_value = true,
                _ => {}
            },
            Ok(Event::Empty(element)) => match element.local_name().as_ref() {
                // `<v/>`: calamine's reader enables `expand_empty_elements`, so
                // this is an immediately closed empty `<v></v>`; the type
                // semantics match the Start arm, and no `End("v")` follows.
                "v" => {
                    current_v_open = false;
                    current_v_has_text = false;
                    if current_cell_type.empty_v_stays() {
                        current_cell_has_value = true;
                    }
                }
                "is" => current_cell_has_value = true,
                "f" => formula_cell = current_cell,
                _ => {}
            },
            // Raw text (including pure whitespace) inside the current `<v>` ⇒
            // calamine keeps the cell for numeric/shared-string types too
            // (non-empty text); `t="str"/"d"/"e"` were already counted in the
            // Start arm. Text inside `<f>`/`<is>` or anywhere else does not
            // affect the value decision. The `t="b"` exception mirrors
            // calamine 0.40.0 `read_bool`, which trims the raw cache text and
            // maps whitespace-only to `DataRef::Empty` (dropped before
            // `from_sparse`): counting it as a value inflated the prescan to
            // A1..AZ85000 (4.42M cells), crossed the 4 MiB value cap and
            // skipped the sheet's real A1 value (round-33 review P2). The
            // raw (unescaped) text matches calamine's `t="b"` read path,
            // which parses `t.as_ref()` without unescaping — an entity form
            // such as `&#9;` stays non-whitespace there and errors the
            // whole-sheet read, a different failure the span does not shape.
            Ok(Event::Text(text)) if current_v_open => {
                current_v_has_text =
                    !matches!(current_cell_type, CellValueType::Bool) || !text.trim().is_empty();
            }
            Ok(Event::End(element)) => match element.local_name().as_ref() {
                "v" => {
                    current_v_open = false;
                    if current_v_has_text {
                        current_cell_has_value = true;
                    }
                }
                "c" => {
                    if current_cell_has_value && let Some((row, col)) = current_cell {
                        cell_bounds = extend_bounds(cell_bounds, row, col);
                    }
                    if let Some((row, col)) = formula_cell.take() {
                        formula_bounds = extend_bounds(formula_bounds, row, col);
                    }
                    current_cell = None;
                    current_cell_type = CellValueType::Numeric;
                    current_v_open = false;
                    current_v_has_text = false;
                }
                _ => {}
            },
            Ok(Event::Eof) => break,
            Err(_) => break,
            _ => {}
        }
    }
    (bounding_span(formula_bounds), bounding_span(cell_bounds))
}

/// Value-type classification of `<c t=…>`, mirroring the `type_attr` dispatch
/// of calamine `read_value`: which types keep an empty `<v>` as a non-`Empty`
/// cell (participating in the `from_sparse` span), and which parse into
/// `DataRef::Empty` and are dropped before dense materialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CellValueType {
    /// `t` missing or `"n"`: empty text → dropped as `DataRef::Empty`; any raw
    /// text → kept (unparseable text makes calamine's whole-sheet read err,
    /// unrelated to span prediction).
    Numeric,
    /// `"s"`: empty text → dropped; non-empty (including pure whitespace, where
    /// the atoi fallback trims and lands on index 0) → kept.
    SharedString,
    /// `"b"`: empty after `read_bool` trims → dropped (`<v> </v>` and
    /// `<v></v>` are equivalent). Text other than 0/1/true/false makes the
    /// whole-sheet read err; the span prediction does not change that outcome.
    Bool,
    /// `"str"`: empty text is kept as `String("")`.
    FormulaString,
    /// `"d"`: empty text is kept as `DateTimeIso("")`.
    DateIso,
    /// `"e"`: empty text is kept as `Error(Other(""))`.
    Error,
    /// Unknown `t`: calamine's whole-sheet read errs right away
    /// (`CellTAttribute`); the outcome is unrelated to span prediction; handle
    /// it on the conservative side (only text counts as a value).
    Unknown,
}

impl CellValueType {
    fn from_attr(value: Option<impl AsRef<str>>) -> Self {
        match value.as_ref().map(|v| v.as_ref()) {
            None => CellValueType::Numeric,
            Some("n") => CellValueType::Numeric,
            Some("s") => CellValueType::SharedString,
            Some("b") => CellValueType::Bool,
            Some("str") => CellValueType::FormulaString,
            Some("d") => CellValueType::DateIso,
            Some("e") => CellValueType::Error,
            Some(_) => CellValueType::Unknown,
        }
    }

    /// Whether calamine still keeps an **empty** `<v>` cache as a non-`Empty`
    /// cell.
    fn empty_v_stays(self) -> bool {
        matches!(
            self,
            CellValueType::FormulaString | CellValueType::DateIso | CellValueType::Error
        )
    }
}

fn extend_bounds(
    bounds: Option<(u64, u64, u64, u64)>,
    row: u64,
    col: u64,
) -> Option<(u64, u64, u64, u64)> {
    Some(match bounds {
        None => (row, col, row, col),
        Some((min_row, min_col, max_row, max_col)) => (
            min_row.min(row),
            min_col.min(col),
            max_row.max(row),
            max_col.max(col),
        ),
    })
}

/// Span of the dense grid calamine is about to materialize: the
/// `from_sparse` bounding rectangle `(max - min + 1)²`. An empty sheet uses
/// the `(1, 1)` placeholder and never trips the cap.
fn bounding_span(bounds: Option<(u64, u64, u64, u64)>) -> (u64, u64) {
    match bounds {
        Some((min_row, min_col, max_row, max_col)) => (
            max_row.saturating_sub(min_row).saturating_add(1),
            max_col.saturating_sub(min_col).saturating_add(1),
        ),
        None => (1, 1),
    }
}

/// A1 风格引用 → 零基 `(row, col)`；畸形输入返回 `None`。
fn parse_cell_reference(reference: &str) -> Option<(u64, u64)> {
    let bytes = reference.as_bytes();
    let mut columns = 0u64;
    let mut digits = 0usize;
    while digits < bytes.len() && bytes[digits].is_ascii_alphabetic() {
        columns = columns
            .checked_mul(26)?
            .checked_add(u64::from(bytes[digits].to_ascii_uppercase() - b'A') + 1)?;
        digits += 1;
    }
    if digits == 0 || digits == bytes.len() {
        return None;
    }
    let row: u64 = reference[digits..].parse().ok()?;
    Some((row.checked_sub(1)?, columns.checked_sub(1)?))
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
    reader.config_mut().trim_text(true);
    let mut targets = HashMap::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "Relationship" =>
            {
                if let (Some(id), Some(target)) = (attr(&element, "Id"), attr(&element, "Target")) {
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
    reader.config_mut().trim_text(true);
    let mut sheets = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(element) | Event::Empty(element))
                if element.local_name().as_ref() == "sheet" =>
            {
                if let (Some(name), Some(id)) = (attr(&element, "name"), attr(&element, "id")) {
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

/// Resolve a worksheet relationship Target against the workbook base folder
/// (mirrors calamine: leading `/` means package-absolute, otherwise relative to
/// `base`). Targets that already carry the base prefix are accepted unchanged,
/// preserving the historical lenience for `xl/`-prefixed targets.
fn normalized_sheet_path(target: &str, base: &str) -> Option<String> {
    let path = if let Some(absolute) = target.strip_prefix('/') {
        absolute.to_string()
    } else if base.is_empty() || target.starts_with(base) {
        target.to_string()
    } else {
        format!("{base}{target}")
    };
    (!path.is_empty() && !path.split('/').any(|part| part == "..")).then_some(path)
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
pub(super) fn nonstandard_layout_fixture() -> Vec<u8> {
    xlsx_fixture(&[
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
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#,
        ),
        (
            "deep/styles.xml",
            r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="1"><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="1"><xf numFmtId="0" fillId="0" applyFill="1"/></cellXfs></styleSheet>"#,
        ),
        (
            "deep/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>start</t></is></c><c r="B1" s="0"/></row><row r="2"><c r="B2"><f>SUM(1)</f><v>1</v></c></row></sheetData><mergeCells count="1"><mergeCell ref="A1:B1"/></mergeCells></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
fn formula_only_fixture(include_values_sheet: bool) -> Vec<u8> {
    let workbook = if include_values_sheet {
        r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Formulas" sheetId="2" r:id="rId2"/></sheets></workbook>"#
    } else {
        r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Formulas" sheetId="2" r:id="rId2"/></sheets></workbook>"#
    };
    let mut files = vec![
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        ("xl/workbook.xml", workbook),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>host</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f></c><c r="B1"><f>SUM(2)</f></c></row></sheetData></worksheet>"#,
        ),
    ];
    if !include_values_sheet {
        files.retain(|(path, _)| *path != "xl/worksheets/sheet1.xml");
    }
    xlsx_fixture(&files)
}

/// Workbook with a value-bearing sheet plus a formula-only sheet (no cached
/// `<v>`, openpyxl shape): formulas must be extracted even though calamine's
/// value range is empty, and a companion value sheet must not mask their loss.
#[cfg(test)]
pub(super) fn formula_only_sheet_fixture() -> Vec<u8> {
    formula_only_fixture(true)
}

/// Formula-only workbook with no value sheets at all.
#[cfg(test)]
pub(super) fn formula_only_workbook_fixture() -> Vec<u8> {
    formula_only_fixture(false)
}

/// Formula-only workbook paired with a blank companion sheet whose only stored
/// cell is a single preserved space in an inline text cell (round-45 review
/// P2): calamine returns a 1x1 nonempty value range for the placeholder, so a
/// value-sheet counter that runs before trimming flips `has_values` to true and
/// certifies the workbook complete even though no stored value renders.
#[cfg(test)]
pub(super) fn formula_only_workbook_with_blank_sheet_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Formulas" sheetId="1" r:id="rId1"/><sheet name="Blank" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><f>SUM(1)</f></c><c r="B1"><f>SUM(2)</f></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t xml:space="preserve"> </t></is></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
fn style_cells_fixture(count: usize) -> Vec<u8> {
    let mut sheet = String::from(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" s="0"/><c r="B1" t="inlineStr"><is><t>ok</t></is></c></row>"#,
    );
    for row in 2..=count {
        sheet.push_str(&format!(r#"<row r="{row}"><c r="A{row}" s="0"/></row>"#));
    }
    sheet.push_str("</sheetData></worksheet>");
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Styled" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/styles.xml",
            r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fills count="1"><fill><patternFill patternType="solid"><fgColor rgb="FF00FF00"/></patternFill></fill></fills><cellXfs count="1"><xf numFmtId="0" fillId="0" applyFill="1"/></cellXfs></styleSheet>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ])
}

#[cfg(test)]
pub(super) fn style_truncated_fixture() -> Vec<u8> {
    style_cells_fixture(MAX_STYLE_CELLS + 1)
}

#[cfg(test)]
fn merged_ranges_fixture(count: usize) -> Vec<u8> {
    let mut merges = String::new();
    for index in 1..=count {
        merges.push_str(&format!(r#"<mergeCell ref="A{index}:B{index}"/>"#));
    }
    let sheet = format!(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>ok</t></is></c></row></sheetData><mergeCells count="{count}">{merges}</mergeCells></worksheet>"#
    );
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Merged" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ])
}

#[cfg(test)]
pub(super) fn merges_truncated_fixture() -> Vec<u8> {
    merged_ranges_fixture(MAX_MERGED_RANGES + 1)
}

/// Crafted workbook whose sheet element omits its relationship id while the
/// relationships map carries `Id=""`: calamine resolves the sheet via the
/// empty id, whereas `parse_sheets` (which requires both name and id) skips
/// it, leaving the formula-span guard without an entry for `Data`.
#[cfg(test)]
pub(super) fn missing_sheet_key_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1"></sheet></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>host</t></is></c></row><row r="2"><c r="B2"><f>SUM(1)</f><v>1</v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// 两个同名 `Data` 工作表、两个不同的 sheet XML：第一张只有 A1 值格，
/// 第二张有 B2 公式格。供 first-wins 跨度映射与抽取器的重名跳过共用。
#[cfg(test)]
pub(super) fn duplicate_sheet_names_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Data" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>first-data-cell</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>second-data-cell</t></is></c></row><row r="2"><c r="B2"><f>SUM(1)</f></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// 两颗值格张成 `(rows, cols)` 外接矩形的合成工作表（A1 + 远端角格），
/// 供值跨度帽边界测试在预扫层与抽取层共用。
#[cfg(test)]
pub(super) fn value_span_fixture(rows: u64, cols: u64) -> Vec<u8> {
    let corner = a1_style_reference(rows - 1, cols - 1);
    let sheet = format!(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>host</t></is></c></row><row r="{rows}"><c r="{corner}" t="inlineStr"><is><t>tail</t></is></c></row></sheetData></worksheet>"#
    );
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Wide" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
        ),
        ("xl/worksheets/sheet1.xml", sheet.as_str()),
    ])
}

/// 测试夹具用的 A1 风格引用生成（与 ingest_office::a1_cell 同规则）。
#[cfg(test)]
fn a1_style_reference(row: u64, column: u64) -> String {
    let mut remaining = column + 1;
    let mut letters = Vec::new();
    while remaining > 0 {
        let digit = ((remaining - 1) % 26) as u8;
        letters.push(char::from(b'A' + digit));
        remaining = (remaining - 1) / 26;
    }
    letters.reverse();
    let column_name: String = letters.into_iter().collect();
    format!("{column_name}{}", row + 1)
}

/// 混合工作簿：健康值表 `Data` + 值跨度超限的 `Wide` 表（1_048_576 行 ×
/// 5 列外接矩形）。供 oversized_value_span 测试做端到端裁决（值路径成功、
/// 不触发 CSV 回退）。
#[cfg(test)]
pub(super) fn mixed_healthy_and_oversized_value_span_fixture() -> Vec<u8> {
    let sheet = format!(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>host</t></is></c></row><row r="1048576"><c r="E1048576" t="inlineStr"><is><t>tail</t></is></c></row></sheetData></worksheet>"#
    );
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Wide" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>cpu-a</t></is></c><c r="B1"><v>83.6</v></c></row></sheetData></worksheet>"#,
        ),
        ("xl/worksheets/sheet2.xml", sheet.as_str()),
    ])
}

/// Mixed workbook: the `Data` sheet has a single value cell at A1 and the
/// `Offset` sheet a single value cell at the far offset position E1000000.
/// Counting the span from the A1 origin would report the latter as
/// 1_000_000 rows x 5 cols = 5,000,000 cells, over the 4 MiB value span cap
/// (round-6 review P2); under bounding-box accounting both sheets
/// materialize as 1x1 and their values extract as usual.
#[cfg(test)]
pub(super) fn mixed_a1_and_offset_single_value_fixture() -> Vec<u8> {
    xlsx_fixture(&[
        ("[Content_Types].xml", TEST_CONTENT_TYPES),
        (
            "_rels/.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
        ),
        (
            "xl/workbook.xml",
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Data" sheetId="1" r:id="rId1"/><sheet name="Offset" sheetId="2" r:id="rId2"/></sheets></workbook>"#,
        ),
        (
            "xl/_rels/workbook.xml.rels",
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#,
        ),
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>anchor value</t></is></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/sheet2.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1000000"><c r="E1000000" t="inlineStr"><is><t>offset value</t></is></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// The false-blocking shape from the round-16 review P2: A1 carries the only
/// real value `42`, and AZ85000 is an uncached formula cell holding only a
/// formula with an **empty** `<v></v>` cache. calamine's value path drops the
/// empty cache (numeric type → `DataRef::Empty`) before dense materialization,
/// so the actual value span is just 1×1; if the prescan treated an empty `<v>`
/// as a value cell, the span would inflate to 85 000×52 ≈ 4.42M cells, cross
/// the 4 MiB value-span cap, and skip the only real value with the whole sheet.
#[cfg(test)]
pub(super) fn a1_value_with_distant_uncached_formula_fixture() -> Vec<u8> {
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
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row><row r="85000"><c r="AZ85000"><f>SUM(1)</f><v></v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

/// Round-33 review P2: same shape as
/// [`a1_value_with_distant_uncached_formula_fixture`], but the distant
/// formula's Boolean cache (`t="b"`) holds whitespace only (`<v>  </v>`).
/// calamine's `read_bool` trims it to `DataRef::Empty`, so the value range
/// stays A1-only — the prescan must agree or the 4.42M-cell prediction
/// crosses the value cap and skips the sheet's real A1 value.
#[cfg(test)]
pub(super) fn a1_value_with_distant_whitespace_bool_cache_fixture() -> Vec<u8> {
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
        (
            "xl/worksheets/sheet1.xml",
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row><row r="85000"><c r="AZ85000" t="b"><f>ISNUMBER(A1)</f><v>  </v></c></row></sheetData></worksheet>"#,
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_fills_and_merged_ranges() {
        let annotations = xlsx_structure_annotations(&synthetic_xlsx_fixture()).unwrap();
        let rendered = annotations.text.unwrap();
        assert!(!annotations.truncated);
        assert!(rendered.contains("### 工作表结构：Map"));
        assert!(rendered.contains("fill #00FF00: A1, C2"));
        assert!(rendered.contains("合并区域: A1:B1"));
        assert!(!rendered.contains("#FF0000"));
    }

    #[test]
    fn rejects_relationship_path_traversal() {
        assert_eq!(normalized_sheet_path("../secrets.xml", "xl/"), None);
        assert_eq!(
            normalized_sheet_path("worksheets/sheet1.xml", "xl/").as_deref(),
            Some("xl/worksheets/sheet1.xml")
        );
        assert_eq!(
            normalized_sheet_path("/deep/worksheets/sheet1.xml", "xl/").as_deref(),
            Some("deep/worksheets/sheet1.xml")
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
        let limits = xlsx_sheet_span_limits(&synthetic_xlsx_fixture()).unwrap();
        // 只有 D3/D4 带公式，外接矩形 2 行 × 1 列；值格 A1/D3/D4 的张成
        // 覆盖 A1..D4。
        assert_eq!(
            limits.get("Map"),
            Some(&SheetSpans {
                formula: (2, 1),
                // 携带值格（A1/D3/D4）的最小外接矩形。
                cells: (4, 4),
            })
        );
    }

    #[test]
    fn formula_span_limits_key_by_raw_sheet_name() {
        let limits = xlsx_sheet_span_limits(&folded_formula_fixture()).unwrap();
        assert_eq!(
            limits.get("Fold\nX"),
            Some(&SheetSpans {
                formula: (1, 1),
                cells: (1, 1),
            })
        );
        assert!(
            !limits.contains_key("Fold X"),
            "whitespace-folded keys would miss worksheet_formula(&raw_name)"
        );
    }

    #[test]
    fn structure_annotations_resolve_nonstandard_base_folder() {
        let annotations = xlsx_structure_annotations(&nonstandard_layout_fixture()).unwrap();
        assert!(!annotations.truncated);
        let rendered = annotations
            .text
            .expect("custom-layout workbook should produce annotations");
        assert!(rendered.contains("### 工作表结构：Base"), "{rendered}");
        assert!(rendered.contains("fill #00FF00: B1"), "{rendered}");
        assert!(rendered.contains("合并区域: A1:B1"), "{rendered}");
    }

    #[test]
    fn nonstandard_layout_formula_span_is_resolved() {
        let limits = xlsx_sheet_span_limits(&nonstandard_layout_fixture()).unwrap();
        assert_eq!(
            limits.get("Base"),
            Some(&SheetSpans {
                // Bounding rectangle of the only formula cell B2: 1x1.
                formula: (1, 1),
                // Value cells A1+B2 span 2x2.
                cells: (2, 2),
            })
        );
    }

    #[test]
    fn style_cell_truncation_is_reported_only_past_the_cap() {
        let at_cap = xlsx_structure_annotations(&style_cells_fixture(MAX_STYLE_CELLS)).unwrap();
        assert!(
            !at_cap.truncated,
            "exactly MAX_STYLE_CELLS is not truncated"
        );
        assert!(at_cap.text.is_some());

        let over_cap = xlsx_structure_annotations(&style_truncated_fixture()).unwrap();
        assert!(
            over_cap.truncated,
            "one cell past MAX_STYLE_CELLS truncates"
        );
        let rendered = over_cap.text.expect("truncated annotations still render");
        assert!(
            rendered.contains("填充单元格过多，以上列表已截断"),
            "{rendered}"
        );
    }

    #[test]
    fn merged_range_truncation_is_reported_only_past_the_cap() {
        let at_cap = xlsx_structure_annotations(&merged_ranges_fixture(MAX_MERGED_RANGES)).unwrap();
        assert!(
            !at_cap.truncated,
            "exactly MAX_MERGED_RANGES is not truncated"
        );
        assert!(at_cap.text.is_some());

        let over_cap = xlsx_structure_annotations(&merges_truncated_fixture()).unwrap();
        assert!(
            over_cap.truncated,
            "one merge past MAX_MERGED_RANGES truncates"
        );
        let rendered = over_cap.text.expect("truncated annotations still render");
        assert!(
            rendered.contains("合并区域过多，以上列表已截断"),
            "{rendered}"
        );
    }

    #[test]
    fn non_ooxml_bytes_have_no_formula_span_limits() {
        assert!(xlsx_sheet_span_limits(b"not a zip").is_none());
        assert!(!is_ooxml_package(b"not a zip"));
        assert!(is_ooxml_package(&synthetic_xlsx_fixture()));
    }

    #[test]
    fn missing_sheet_key_leaves_guard_map_without_entry() {
        let limits = xlsx_sheet_span_limits(&missing_sheet_key_fixture()).unwrap();
        assert!(!limits.contains_key("Data"));
    }

    #[test]
    fn distant_formula_cells_exceed_span_limit() {
        // fixture 钉在 XLSX 规范上限（row 1048576 × XFD）：跨度 1.7e10 格
        // 远超 4 MiB 帽，守卫算术必须触发。
        let limits = xlsx_sheet_span_limits(&distant_formula_fixture()).unwrap();
        let spans = limits.get("Map").expect("恶意 fixture 应解析出 Map");
        assert_eq!(spans.formula, (1_048_576, 16_384));
        // 值全部聚在 A1：全部单元格张成远小于公式张成。
        assert_eq!(spans.cells, (1, 1));
        assert!(spans.formula.0.saturating_mul(spans.formula.1) > MAX_FORMULA_SPAN_CELLS);
    }

    #[test]
    fn overspec_rows_are_detected_by_the_prescan_too() {
        // 越规行号（2^32-1）的表同样进预扫描：守卫探测不依赖行号合法，
        // calamine 0.39 读取层面的 fail-closed 是第二道防线。
        let limits = xlsx_sheet_span_limits(&overspec_row_fixture()).unwrap();
        let spans = limits.get("Map").expect("越规 fixture 应解析出 Map");
        assert_eq!(spans.formula, (4_294_967_295, 16_384));
        assert!(spans.formula.0.saturating_mul(spans.formula.1) > MAX_FORMULA_SPAN_CELLS);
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
        let limits = xlsx_sheet_span_limits(&bytes).unwrap();
        assert_eq!(
            limits.get("Base"),
            Some(&SheetSpans {
                // Bounding rectangle of the only formula cell B2: 1x1.
                formula: (1, 1),
                // B2 只有公式没有缓存值：值路径张成只剩占位 (1,1)。
                cells: (1, 1),
            })
        );
    }

    /// 值路径守卫的预扫输入与 calamine 值路径的稠密物化张成同源：携带值
    /// （`<v>`/`<is>`）的格计入，自闭合纯样式格（`<c r=… s=…/>`，Empty，
    /// `worksheet_range` 会丢弃）不计入——否则合法的宽幅样式表会被误拦。
    #[test]
    fn value_span_limits_track_value_cells_not_styled_empties() {
        let bytes = xlsx_fixture(&[
            ("[Content_Types].xml", TEST_CONTENT_TYPES),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Styled" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "xl/worksheets/sheet1.xml",
                r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="B1" s="0"/><c r="A1" t="inlineStr"><is><t>host</t></is></c></row><row r="100"><c r="D100" t="inlineStr"><is><t>tail</t></is></c></row><row r="9000000"><c r="Z9000000" s="0"/></row></sheetData></worksheet>"#,
            ),
        ]);
        let limits = xlsx_sheet_span_limits(&bytes).unwrap();
        let spans = limits.get("Styled").expect("Styled sheet resolved");
        assert_eq!(
            spans.cells,
            (100, 4),
            "value cells shape the span; the distant styled empty must not"
        );
        assert_eq!(spans.formula, (1, 1), "no formula cells in this sheet");
        assert!(spans.cells.0.saturating_mul(spans.cells.1) <= MAX_VALUE_SPAN_CELLS);
    }

    /// 值跨度帽的边界语义（镜像 style_cell_truncation_is_reported_only_past_the_cap
    /// 的 at-cap / over-cap 模式）：恰好等于帽不触发，一格之差触发。
    #[test]
    fn value_span_cap_boundary_is_inclusive() {
        let at_cap = value_span_fixture(1_048_576, 4);
        let limits = xlsx_sheet_span_limits(&at_cap).unwrap();
        let spans = limits.get("Wide").expect("at-cap sheet resolved");
        assert_eq!(spans.cells, (1_048_576, 4));
        assert_eq!(
            spans.cells.0.saturating_mul(spans.cells.1),
            MAX_VALUE_SPAN_CELLS,
            "exactly the cap must stay inside the guard"
        );

        let over_cap = value_span_fixture(1_048_576, 5);
        let limits = xlsx_sheet_span_limits(&over_cap).unwrap();
        let spans = limits.get("Wide").expect("over-cap sheet resolved");
        assert!(spans.cells.0.saturating_mul(spans.cells.1) > MAX_VALUE_SPAN_CELLS);
    }

    /// The prescan span must share its origin with the span calamine's
    /// `from_sparse` materializes (bounding rectangle, `sparse_bounds`
    /// taking the min/max corners): a sheet whose only value cell sits at a
    /// far offset actually materializes 1x1, while `max+1` origin counting
    /// wrongly folds the leading empty rows/columns into the span, crosses
    /// the 4 MiB value span cap and blocks the whole legitimate sheet
    /// (round-6 review P2).
    #[test]
    fn value_span_uses_value_cell_bounds_not_the_origin() {
        let bytes = mixed_a1_and_offset_single_value_fixture();
        let limits = xlsx_sheet_span_limits(&bytes).unwrap();
        assert_eq!(
            limits.get("Data"),
            Some(&SheetSpans {
                formula: (1, 1),
                cells: (1, 1),
            })
        );
        assert_eq!(
            limits.get("Offset"),
            Some(&SheetSpans {
                formula: (1, 1),
                // The old origin counting would report (1_000_000, 5) =
                // 5,000,000 cells here.
                cells: (1, 1),
            })
        );
        for name in ["Data", "Offset"] {
            let spans = &limits[name];
            assert!(
                spans.cells.0.saturating_mul(spans.cells.1) <= MAX_VALUE_SPAN_CELLS,
                "{name} must stay inside the allocation cap: {spans:?}"
            );
        }
    }

    /// Round-16 review P2: an empty `<v></v>` formula cache is not a value
    /// cell kept by calamine's value path (empty text of numeric/shared-string/
    /// boolean types becomes `DataRef::Empty` via `read_v` and is dropped
    /// before `from_sparse`), so it must not inflate the value span to
    /// 85 000×52 ≈ 4.42M cells, cross the 4 MiB cap, and skip A1's real value
    /// with the whole sheet. Empty caches of `t="str"/"d"/"e"` and
    /// whitespace-only numeric caches are still value cells calamine keeps —
    /// the cap for genuine cached values stays unchanged.
    #[test]
    fn empty_numeric_v_cache_does_not_extend_value_span() {
        let limits =
            xlsx_sheet_span_limits(&a1_value_with_distant_uncached_formula_fixture()).unwrap();
        assert_eq!(
            limits.get("Map"),
            Some(&SheetSpans {
                formula: (1, 1),
                cells: (1, 1),
            }),
            "the AZ85000 empty numeric cache must not count as a value cell"
        );

        let spans_for = |far_cell_xml: &str| {
            let sheet = format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row><row r="85000">{far_cell_xml}</row></sheetData></worksheet>"#
            );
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
                ("xl/worksheets/sheet1.xml", sheet.as_str()),
            ]);
            xlsx_sheet_span_limits(&bytes)
                .unwrap()
                .remove("Map")
                .expect("Map sheet resolved")
        };

        // Self-closing `<v/>` behaves like `<v></v>` (calamine expands empty
        // elements), and a `t="b"` empty cache goes through read_bool's trim
        // to Empty: both must stay out of the value span.
        for empty_numeric in [
            r#"<c r="AZ85000"><f>SUM(1)</f><v/></c>"#,
            r#"<c r="AZ85000" t="b"><f>SUM(1)</f><v></v></c>"#,
        ] {
            let spans = spans_for(empty_numeric);
            assert_eq!(
                spans.cells,
                (1, 1),
                "empty cache without a kept value must not extend the span: {empty_numeric}"
            );
            assert_eq!(spans.formula, (1, 1));
        }

        // calamine keeps empty caches of str/d/e cells (`is_empty` is only
        // `DataRef::Empty`) and whitespace-only numeric caches parse as real
        // values (raw text, no trim): those genuinely materialize the wide
        // rectangle, so the prescan must still report it (cap retained for
        // real cached values).
        for kept_cache in [
            r#"<c r="AZ85000" t="str"><f>SUM(1)</f><v></v></c>"#,
            r#"<c r="AZ85000" t="d"><v></v></c>"#,
            r#"<c r="AZ85000" t="e"><v></v></c>"#,
            r#"<c r="AZ85000"><v> </v></c>"#,
            r#"<c r="AZ85000"><v>42</v></c>"#,
        ] {
            let spans = spans_for(kept_cache);
            assert_eq!(
                spans.cells,
                (85_000, 52),
                "a cache calamine keeps must keep shaping the span: {kept_cache}"
            );
            assert!(
                spans.cells.0.saturating_mul(spans.cells.1) > MAX_VALUE_SPAN_CELLS,
                "this shape is exactly the case the cap exists for: {kept_cache}"
            );
        }
    }

    /// Round-33 review P2: a whitespace-only Boolean cache goes through
    /// calamine's `read_bool` trim and lands on `DataRef::Empty`, dropped
    /// before `from_sparse` — it must not count as a value cell. Counting it
    /// stretched the prescan to 85 000×52 ≈ 4.42M cells, crossed the 4 MiB
    /// value cap and skipped the sheet's real A1 value. The whitespace-only
    /// NUMERIC cache right below is the contrast case: read_v parses raw
    /// text untrimmed, keeps it, and still shapes the span.
    #[test]
    fn whitespace_only_boolean_cache_does_not_extend_value_span() {
        let spans_for = |far_cell_xml: &str| {
            let sheet = format!(
                r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1"><v>42</v></c></row><row r="85000">{far_cell_xml}</row></sheetData></worksheet>"#
            );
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
                ("xl/worksheets/sheet1.xml", sheet.as_str()),
            ]);
            xlsx_sheet_span_limits(&bytes)
                .unwrap()
                .remove("Map")
                .expect("Map sheet resolved")
        };

        // calamine 0.40.0 `read_bool` trims the cache: `read_bool("  ")` is
        // `DataRef::Empty`, so a whitespace-only Boolean cache is not a value
        // cell and the formula cell alone shapes no value span. (Entity
        // forms such as `&#9;` stay raw bytes in calamine's `t="b"` path and
        // error the whole-sheet read instead — a different failure, not a
        // span case.)
        let dropped_cache = r#"<c r="AZ85000" t="b"><f>ISNUMBER(A1)</f><v>  </v></c>"#;
        {
            let spans = spans_for(dropped_cache);
            assert_eq!(
                spans.cells,
                (1, 1),
                "a whitespace-only Boolean cache must not extend the value span: {dropped_cache}"
            );
            assert_eq!(
                spans.formula,
                (1, 1),
                "the distant formula stays the only formula cell: {dropped_cache}"
            );
        }

        // The whitespace-only numeric cache is genuinely kept (raw text, no
        // trim, parses as a padded value): the cap for real cached values
        // stays unchanged.
        let kept = spans_for(r#"<c r="AZ85000"><f>SUM(1)</f><v>  </v></c>"#);
        assert_eq!(kept.cells, (85_000, 52), "{kept:?}");
    }

    /// 重复工作表名：calamine 对 `worksheet_range/worksheet_formula` 按名字
    /// first-match 解析，跨度映射如果 last-wins 就会用第二张表的张成校验
    /// 第一张表——必须保留首次出现的跨度。
    #[test]
    fn duplicate_sheet_names_keep_the_first_occurrence_span() {
        let bytes = duplicate_sheet_names_fixture();
        let limits = xlsx_sheet_span_limits(&bytes).unwrap();
        let spans = limits.get("Data").expect("Data key present");
        // 第一张 Data 只有 A1；第二张 Data 有远端 B2 公式——first-wins 取前者。
        assert_eq!(spans.formula, (1, 1), "{spans:?}");
        assert_eq!(spans.cells, (1, 1), "{spans:?}");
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
        let rendered = xlsx_structure_annotations(&bytes).unwrap().text.unwrap();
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
        let rendered = xlsx_structure_annotations(&bytes).unwrap().text.unwrap();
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
