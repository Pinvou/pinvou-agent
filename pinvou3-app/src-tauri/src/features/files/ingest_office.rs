//! Office 系格式摄入：pandoc 文字文档 + LibreOffice 旧格式 / 表格 / 演示。
//!
//! 涵盖四类 Office 分派：
//! - `doc_pandoc`（docx/odt）：pandoc 原生转 markdown；
//! - `doc_office`（doc/rtf/wps）：LibreOffice headless 转纯文本；
//! - `spreadsheet`（xlsx/ods/xls/et）：calamine 纯 Rust 读全部工作表，失败回退 LibreOffice CSV；
//! - `presentation`（pptx/ppt/odp/dps）：LibreOffice 转 PDF → pdftotext。
//!
//! LibreOffice 调用统一用独立 UserInstallation profile（防并发 lock）+ 唯一临时目录。

use std::path::Path;

use super::IngestResult;
use super::estimate_tokens;
use super::ingest_deps::{pandoc_tool_command, pdftotext_extract, read_capped_text, system_tools};

const MAX_FORMULAS_PER_SHEET: usize = 2_048;

/// pandoc 原生支持的文字文档（docx/odt）摄入：`pandoc -t markdown`。
pub(super) fn ingest_pandoc(
    path: &Path,
    basename: String,
    byte_size: u64,
    label: &str,
) -> IngestResult {
    let tools = system_tools();
    if !tools.pandoc {
        return IngestResult::warning(
            label,
            &basename,
            path,
            byte_size,
            crate::platform::os::pandoc_missing_message(),
        );
    }
    // 产物落盘再限量读回(原走 stdout,整本输出受平台层 4 MiB 捕获上限约束,
    // 大文档会被误杀);带超时兜底:挂死的转换进程不能让上传永远转圈。
    let temporary = match tempfile::tempdir() {
        Ok(temporary) => temporary,
        Err(e) => {
            return IngestResult::warning(
                label,
                &basename,
                path,
                byte_size,
                format!("pandoc 调用失败: {e}"),
            );
        }
    };
    let output_path = temporary.path().join("converted.md");
    let mut command = pandoc_tool_command();
    command
        .arg("-t")
        .arg("markdown")
        .arg("-o")
        .arg(&output_path)
        .arg(path);
    let out = crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    );
    match out {
        Ok(o) if o.status.success() => match read_capped_text(&output_path) {
            Ok(content) => IngestResult::with_markdown(label, &basename, path, byte_size, content),
            Err(e) => IngestResult::warning(label, &basename, path, byte_size, e),
        },
        Ok(o) => IngestResult::warning(
            label,
            &basename,
            path,
            byte_size,
            format!("pandoc 失败: {}", String::from_utf8_lossy(&o.stderr).trim()),
        ),
        Err(e) => IngestResult::warning(
            label,
            &basename,
            path,
            byte_size,
            format!("pandoc 调用失败: {e}"),
        ),
    }
}

/// 用 LibreOffice headless 把文件转成指定 filter 的产物并读回文本。复用于旧
/// office、WPS 文字、电子表格等 pandoc 吃不下的格式。`convert_to` 是 soffice 的
/// 输出 filter 串，`out_ext` 是产物扩展名（用来在临时目录里定位输出文件）。
/// Temp dir + dedicated profile + cleanup are all handled uniformly by [`super::ingest_deps::run_libreoffice_convert`].
fn libreoffice_convert_text(
    path: &Path,
    convert_to: &str,
    out_ext: &str,
) -> Result<String, String> {
    if !system_tools().libreoffice {
        return Err(crate::platform::os::libreoffice_missing_message().into());
    }
    super::ingest_deps::run_libreoffice_convert(
        path,
        convert_to,
        "pinvou3-libreoffice",
        "LibreOffice 转换失败",
        |tmpdir| {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("converted");
            let out_path = tmpdir.join(format!("{stem}.{out_ext}"));
            read_libreoffice_text_product(&out_path)
        },
    )
}

/// soffice txt/csv 产物读回：与 pdftotext / pandoc / .eml 读回同标准，走
/// [`super::ingest_deps::read_capped_text`] 的 32 MiB 上限 —— 产物体积只受
/// soffice 在 180s kill-tree 窗口内的写入量约束，不能当作有界输入整读；
/// 再剥掉 soffice 文字导出固定携带的 UTF-8 BOM。
fn read_libreoffice_text_product(out_path: &Path) -> Result<String, String> {
    super::ingest_deps::read_capped_text(out_path)
        .map(|s| s.trim_start_matches('\u{feff}').to_owned())
}

/// 文字类文档（.doc/.rtf + WPS .wps）：pandoc 吃不下，用 LibreOffice 转纯文本。
pub(super) fn ingest_office_text(
    path: &Path,
    basename: String,
    byte_size: u64,
    kind: &str,
) -> IngestResult {
    match libreoffice_convert_text(path, "txt:Text (encoded):UTF8", "txt") {
        Ok(content) => IngestResult::with_markdown(kind, &basename, path, byte_size, content),
        Err(e) => IngestResult::warning(kind, &basename, path, byte_size, e),
    }
}

/// 电子表格（.xlsx/.ods/.xls + WPS .et）：用 calamine 纯 Rust 读**全部工作表**逐行抽取。
/// 旧实现走 LibreOffice CSV 只导「活动工作表」，多 sheet 文件丢 90% 内容（实测 4 sheet
/// 散热报告只抽到首页 418 字、CPU/温升数据全丢）。calamine 失败时（私有 .et 格式等）
/// 回退 LibreOffice CSV，至少拿到首个工作表，不退化于旧行为。
pub(super) fn ingest_spreadsheet(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
    kind: &str,
) -> IngestResult {
    // (markdown, warning)：calamine 取到「至少一个工作表的值」才算成功；
    // 抽取只余诊断注记（全部工作表的值读取都失败）时必须保留回退资格
    // ——诊断注记让 body 非空，却不含任何值，若按原样成功返回，回退
    // 就永远不会发生，而附件消费者会把 Some(markdown) 渲染成「完整内
    // 容」（round-20 review P2）。回退也失败时：注记照留（工作表级原
    // 因是用户的证据），但如实带 warning——markdown 是诊断不是完整值。
    // 「有值」≠「完整」：部分工作表读出值、其余工作表仅余值不可用注记
    // 的混合工作簿同样按成功返回，warning 必须如实携带不完整（复审
    // P2：另一 sheet 的注记可能落在附件预览窗口之外，结构化信号才能
    // 同时抵达 inline 与落盘两个消费者）。
    let (markdown, warning) = spreadsheet_ingest_result(spreadsheet_all_sheets_text(path), || {
        libreoffice_convert_text(path, "csv:Text - txt - csv (StarCalc)", "csv")
    });
    let token_estimate = markdown.as_deref().map(estimate_tokens).unwrap_or(0);
    IngestResult {
        kind: kind.into(),
        basename,
        path: path_str,
        markdown,
        token_estimate,
        byte_size,
        warning,
    }
}

/// Spreadsheet ingest verdict over `(body, has_values, unavailable_sheet_count)`.
fn spreadsheet_ingest_result(
    calamine: Result<(String, bool, usize), String>,
    csv_fallback: impl FnOnce() -> Result<String, String>,
) -> (Option<String>, Option<String>) {
    match calamine {
        Ok((body, true, 0)) if !body.trim().is_empty() => (Some(body), None),
        Ok((body, true, unavailable)) if !body.trim().is_empty() => (
            Some(body),
            Some(format!(
                "部分工作表的值读取失败，{unavailable} 个工作表仅余注记；正文不是文件完整内容"
            )),
        ),
        other => {
            // Clone the original error instead of consuming `other` — the
            // diagnostics arm below still needs the extraction body.
            let fb_err = other.as_ref().err().cloned();
            match csv_fallback() {
                Ok(content) => (
                    Some(format!(
                        "> 注：表格解析回退到 CSV，若原文件含多个工作表，此处仅含首个工作表。\n\n{content}"
                    )),
                    // 回退产物只是首个工作表的导出，未必含全部工作表——
                    // 正文里的注记不足以让附件消费者撤下「完整内容」宣称。
                    Some("表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容".into()),
                ),
                Err(e) => match other {
                    Ok((diagnostics, _, _)) if !diagnostics.trim().is_empty() => {
                        (Some(diagnostics), Some(fb_err.unwrap_or(e)))
                    }
                    _ => (None, Some(fb_err.unwrap_or(e))),
                },
            }
        }
    }
}

/// calamine 读电子表格全部工作表 → 逐行文本。每个工作表加 `## 工作表：名` 小标题，
/// 每行用 ` | ` 连接非空尾部单元格（去掉行尾连续空单元格），整行空则跳过。
/// 单元格内换行折成空格，避免破坏「一行 = 一条记录」的语义（利于切块/检索）。
fn spreadsheet_all_sheets_text(path: &Path) -> Result<(String, bool, usize), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    spreadsheet_text_from_bytes(&bytes)
}

/// 抽取核心（接收字节，便于单测喂 fixture）。见 [`spreadsheet_all_sheets_text`]。
/// 返回 `(正文, 是否至少一个工作表有内容, 值不可用注记的工作表数)`：
/// bool = 回退资格（仅诊断注记不算「内容」；但仅含未缓存公式的工作表其公式注记
/// 是实际抽取内容，算作可返回内容）；usize = 混合工作簿的
/// 「有值但不完整」信号（复审 workbook-completeness P2 要求与「有值」
/// 分开携带，附件消费者据此不得把部分证据当完整内容）。
fn spreadsheet_text_from_bytes(bytes: &[u8]) -> Result<(String, bool, usize), String> {
    // DataType trait provides Data::is_empty() (method on calamine types).
    use calamine::{Data, DataType, Reader, Sheets, open_workbook_auto_from_rs};

    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
        .map_err(|e| format!("calamine 解析失败: {e}"))?;
    // Detect OOXML by the actually opened reader, never by extension: XLSX
    // bytes named `.xls`/`.xlsm` still get structure annotations and the
    // streaming span precheck uses calamine's own XML parser and sheet lookup.
    let is_xlsx = matches!(&wb, Sheets::Xlsx(_));

    let cell = |c: &Data| -> String {
        if c.is_empty() {
            String::new()
        } else {
            c.to_string()
                .replace(['\n', '\r', '\t'], " ")
                .trim()
                .to_string()
        }
    };

    let mut out = String::new();
    let mut values_sheets = 0usize;
    let mut formula_content_sheets = 0usize;
    let mut unavailable_sheets = 0usize;
    let mut annotations_incomplete = false;
    let names: Vec<String> = wb.sheet_names().clone();
    for name in names {
        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            Err(error) => {
                log::warn!("spreadsheet sheet {name} skipped: {error}");
                unavailable_sheets += 1;
                out.push_str("## 工作表：");
                out.push_str(&name);
                out.push('\n');
                out.push_str(&format!("(values unavailable: {error})\n\n"));
                continue;
            }
        };
        if range.is_empty() {
            // Formula-only sheets without cached <v> values (e.g. openpyxl)
            // have empty value ranges but real formulas: extract those formulas
            // under the span guard rather than dropping them silently. XLSX
            // chartsheets skip cleanly via worksheet_cells_reader NotAWorksheet.
            if matches!(&wb, Sheets::Xlsx(_) | Sheets::Xlsb(_)) {
                let mut formula_notes = String::new();
                if !append_guarded_formulas(&mut wb, &name, &mut formula_notes) {
                    annotations_incomplete = true;
                }
                if !formula_notes.is_empty() {
                    out.push_str("## 工作表：");
                    out.push_str(&name);
                    out.push_str("\n\n");
                    out.push_str(&formula_notes);
                    formula_content_sheets += 1;
                }
            }
            continue;
        }
        // 空表（零行）不算「读出值」——它与全表失败一样只该保留回退资格。
        values_sheets += 1;
        out.push_str("## 工作表：");
        out.push_str(&name);
        out.push('\n');
        for row in range.rows() {
            let cells: Vec<String> = row.iter().map(&cell).collect();
            let last = match cells.iter().rposition(|c| !c.is_empty()) {
                Some(i) => i,
                None => continue,
            };
            out.push_str(&cells[..=last].join(" | "));
            out.push('\n');
        }
        out.push('\n');
        if !append_guarded_formulas(&mut wb, &name, &mut out) {
            annotations_incomplete = true;
        }
    }
    if is_xlsx {
        match super::spreadsheet_structure::xlsx_structure_annotations(bytes) {
            Ok((structure, incomplete)) => {
                if let Some(structure) = structure {
                    out.push_str(&structure);
                }
                annotations_incomplete |= incomplete;
            }
            Err(error) => {
                annotations_incomplete = true;
                log::warn!("XLSX structure extraction failed: {error}");
            }
        }
    }
    // Disclose formula/structure note omissions inline in the markdown itself:
    // assistant inline prompts, staged large files, and Codex ACP all embed
    // markdown, while `warning` stays reserved for value-level incompleteness so
    // complete cell values are not mislabeled as unusable diagnostic residue.
    if annotations_incomplete {
        out.insert_str(0, FORMULA_STRUCTURE_OMISSION_NOTE);
    }
    Ok((
        out,
        values_sheets > 0 || formula_content_sheets > 0,
        unavailable_sheets,
    ))
}

const FORMULA_STRUCTURE_OMISSION_NOTE: &str =
    "> 注：工作表公式或结构注记未全部提取（单元格数值不受影响）。\n\n";

/// Wall-clock budget for one streaming formula scan. Calamine's
/// `next_formula` calls `array_formula_at`, which retains/scans the active
/// array ranges on every non-formula cell; an array-formula-heavy sheet can
/// therefore be quadratic inside calamine. Guarding the scan with a wall-clock
/// budget fails closed with the omission note instead of stalling a blocking
/// ingest worker for minutes.
const MAX_FORMULA_SCAN_SECONDS: u64 = 10;

/// Guard predicate kept for direct tests; production extraction reuses the
/// scanned cells so the sheet is parsed once.
#[cfg(test)]
fn formula_span_allows<RS: std::io::Read + std::io::Seek>(
    wb: &mut calamine::Sheets<RS>,
    name: &str,
) -> bool {
    use calamine::Sheets;
    match wb {
        Sheets::Xlsx(xlsx) => scan_xlsx_formulas(xlsx, name).is_some(),
        Sheets::Xlsb(xlsb) => scan_xlsb_formulas(xlsb, name).is_some(),
        // XLS/ODS formula ranges are built at open time (calamine caps them at
        // MAX_CELLS); no post-open span precheck needed.
        _ => true,
    }
}

/// Streams XLSX formula cells using calamine's public
/// `worksheet_cells_reader` + `next_formula` (exact same parser and
/// `.find(name)` lookup as `worksheet_formula`), enforcing the span cap and a
/// wall-clock budget before allocating/returning the collected cells.
fn scan_xlsx_formulas<RS: std::io::Read + std::io::Seek>(
    xlsx: &mut calamine::Xlsx<RS>,
    name: &str,
) -> Option<Vec<calamine::Cell<String>>> {
    use calamine::XlsxError;
    let mut reader = match xlsx.worksheet_cells_reader(name) {
        Ok(reader) => reader,
        Err(XlsxError::NotAWorksheet(_)) => return Some(Vec::new()),
        Err(error) => {
            log::warn!("xlsx formula scan open failed for sheet {name}: {error}");
            return None;
        }
    };
    let started = std::time::Instant::now();
    let budget = std::time::Duration::from_secs(MAX_FORMULA_SCAN_SECONDS);
    let mut bounds = super::spreadsheet_structure::FormulaSpanBounds::new();
    let mut cells = Vec::new();
    let mut scanned = 0usize;
    loop {
        match reader.next_formula() {
            Ok(Some(cell)) => {
                scanned += 1;
                if scanned % 256 == 0 && started.elapsed() >= budget {
                    log::warn!("xlsx formula scan exceeded time budget for sheet {name}");
                    return None;
                }
                if cell.get_value().is_empty() {
                    continue;
                }
                let (row, col) = cell.get_position();
                if !bounds.push(row, col) {
                    return None;
                }
                cells.push(cell);
            }
            Ok(None) => return Some(cells),
            Err(error) => {
                log::warn!("xlsx formula scan failed for sheet {name}: {error}");
                return None;
            }
        }
    }
}

/// Streams XLSB formula cells via calamine's `formulas()` (same call
/// `worksheet_formula` makes) and reuses the returned sparse vector.
fn scan_xlsb_formulas<RS: std::io::Read + std::io::Seek>(
    xlsb: &mut calamine::Xlsb<RS>,
    name: &str,
) -> Option<Vec<calamine::Cell<String>>> {
    match xlsb.worksheet_cells_reader(name) {
        Ok(mut reader) => match reader.formulas() {
            Ok(cells) => {
                let mut bounds = super::spreadsheet_structure::FormulaSpanBounds::new();
                let mut kept = Vec::with_capacity(cells.len());
                for cell in cells {
                    if cell.get_value().is_empty() {
                        continue;
                    }
                    let (row, col) = cell.get_position();
                    if !bounds.push(row, col) {
                        return None;
                    }
                    kept.push(cell);
                }
                Some(kept)
            }
            Err(error) => {
                log::warn!("xlsb formula scan failed for sheet {name}: {error}");
                None
            }
        },
        Err(error) => {
            log::warn!("xlsb cells reader open failed for sheet {name}: {error}");
            None
        }
    }
}

/// Returns `false` when formulas were skipped/truncated by guard or failed
/// extraction, so callers record truthful omission disclosure while keeping
/// values.
fn append_guarded_formulas<RS: std::io::Read + std::io::Seek>(
    wb: &mut calamine::Sheets<RS>,
    name: &str,
    out: &mut String,
) -> bool {
    use calamine::{Reader, Sheets};
    match wb {
        Sheets::Xlsx(xlsx) => match scan_xlsx_formulas(xlsx, name) {
            Some(cells) => append_formula_cells(out, name, &cells),
            None => {
                log::warn!(
                    "spreadsheet formula extraction skipped for sheet {name}: formula span/time budget exceeded or scan failed"
                );
                false
            }
        },
        Sheets::Xlsb(xlsb) => match scan_xlsb_formulas(xlsb, name) {
            Some(cells) => append_formula_cells(out, name, &cells),
            None => {
                log::warn!(
                    "spreadsheet formula extraction skipped for sheet {name}: formula span/time budget exceeded or scan failed"
                );
                false
            }
        },
        // XLS/ODS formula ranges are built at open time; keep their range path.
        _ => match wb.worksheet_formula(name) {
            Ok(formulas) => append_formula_annotations(out, name, &formulas),
            Err(error) => {
                log::warn!("spreadsheet formula extraction failed: {error}");
                false
            }
        },
    }
}

fn append_formula_cells(
    out: &mut String,
    sheet_name: &str,
    cells: &[calamine::Cell<String>],
) -> bool {
    let mut ordered: Vec<(u32, u32, &str)> = cells
        .iter()
        .filter_map(|cell| {
            let formula = cell.get_value();
            if formula.is_empty() {
                return None;
            }
            let (row, col) = cell.get_position();
            Some((row, col, formula.as_str()))
        })
        .collect();
    ordered.sort_by_key(|(row, col, _)| (*row, *col));
    append_formula_entries(out, sheet_name, ordered.into_iter())
}

fn append_formula_annotations(
    out: &mut String,
    sheet_name: &str,
    formulas: &calamine::Range<String>,
) -> bool {
    let Some((start_row, start_column)) = formulas.start() else {
        return true;
    };
    append_formula_entries(
        out,
        sheet_name,
        formulas
            .used_cells()
            .map(|(relative_row, relative_column, formula)| {
                (
                    start_row.saturating_add(relative_row as u32),
                    start_column.saturating_add(relative_column as u32),
                    formula.as_str(),
                )
            }),
    )
}

fn append_formula_entries<'a, I>(out: &mut String, sheet_name: &str, entries: I) -> bool
where
    I: Iterator<Item = (u32, u32, &'a str)>,
{
    let mut written = 0usize;
    let mut truncated = false;
    for (row, column, formula) in entries {
        if formula.is_empty() {
            continue;
        }
        if written == MAX_FORMULAS_PER_SHEET {
            truncated = true;
            break;
        }
        if written == 0 {
            out.push_str("### 工作表公式：");
            out.push_str(&super::spreadsheet_structure::flatten_text(sheet_name));
            out.push('\n');
        }
        out.push_str("- ");
        out.push_str(&a1_cell(row, column));
        out.push_str(": =");
        out.push_str(&super::spreadsheet_structure::flatten_text(
            formula.strip_prefix('=').unwrap_or(formula),
        ));
        out.push('\n');
        written += 1;
    }
    if truncated {
        out.push_str("- 公式过多，以上列表已截断\n");
    }
    if written > 0 {
        out.push('\n');
    }
    !truncated
}

fn a1_cell(row: u32, column: u32) -> String {
    let mut remaining = u64::from(column) + 1;
    let mut letters = Vec::new();
    while remaining > 0 {
        let digit = ((remaining - 1) % 26) as u8;
        letters.push(char::from(b'A' + digit));
        remaining = (remaining - 1) / 26;
    }
    letters.reverse();
    let column_name: String = letters.into_iter().collect();
    format!("{column_name}{}", u64::from(row) + 1)
}

/// 演示类（.pptx/.ppt/.odp + WPS .dps）：LibreOffice **没有 Impress→txt 导出**
/// （实测无产出），所以先转 PDF 再用 pdftotext 抽每页文字（标题/要点/中文都保留）。
/// 自己转出的 PDF 必有文字层，不需要扫描件 OCR 兜底。
pub(super) fn ingest_presentation(
    path: &Path,
    basename: String,
    byte_size: u64,
    kind: &str,
) -> IngestResult {
    let tools = system_tools();
    if !tools.libreoffice || !tools.pdftotext {
        return IngestResult::warning(
            kind,
            &basename,
            path,
            byte_size,
            crate::platform::os::presentation_pdf_missing_message(),
        );
    }
    match libreoffice_presentation_text(path) {
        Ok(content) if !content.trim().is_empty() => {
            IngestResult::with_markdown(kind, &basename, path, byte_size, content)
        }
        Ok(_) => IngestResult::warning(kind, &basename, path, byte_size, "演示文稿未提取到文字"),
        Err(e) => IngestResult::warning(kind, &basename, path, byte_size, e),
    }
}

/// 演示文稿 → PDF（LibreOffice）→ pdftotext 的串联，返回纯文本。
/// Temp dir + dedicated profile + cleanup are all handled uniformly by [`super::ingest_deps::run_libreoffice_convert`].
fn libreoffice_presentation_text(path: &Path) -> Result<String, String> {
    super::ingest_deps::run_libreoffice_convert(
        path,
        "pdf",
        "pinvou3-pptpdf",
        "LibreOffice 转 PDF 失败",
        |tmpdir| {
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("converted");
            let pdf_path = tmpdir.join(format!("{stem}.pdf"));
            pdftotext_extract(&pdf_path)
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spreadsheet_extracts_all_sheets() {
        let bytes = include_bytes!("../../../test-fixtures/multi_sheet.xlsx");
        let (txt, _values, _unavailable) =
            spreadsheet_text_from_bytes(bytes).expect("calamine 应能解析 fixture");
        assert!(txt.contains("## 工作表：Cover"), "缺 Cover sheet");
        assert!(
            txt.contains("## 工作表：System configuration"),
            "缺配置表 sheet"
        );
        assert!(
            txt.contains("## 工作表：Thermal test result"),
            "缺温升表 sheet"
        );
        assert!(txt.contains("Ultra 7 258V"), "应抽到第二表的 CPU 型号");
        assert!(txt.contains("83.6"), "应抽到第三表的温度实测值");
        assert!(txt.contains("CPU | key part | model | Ultra 7 258V SRPMN"));
        assert!(!txt.contains("公式或结构注记未全部提取"));
    }

    #[test]
    fn spreadsheet_appends_structure_and_expanded_shared_formulas() {
        let bytes = super::super::spreadsheet_structure::synthetic_xlsx_fixture();
        let (txt, _values, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("应能解析合成 XLSX");
        assert!(txt.contains("### 工作表公式：Map"));
        assert!(txt.contains("D3: =SUM(A1:B1)"));
        assert!(txt.contains("D4: =SUM(A2:B2)"));
        assert!(txt.contains("### 工作表结构：Map"));
        assert!(txt.contains("fill #00FF00: A1, C2"));
        assert!(txt.contains("合并区域: A1:B1"));
        assert!(!txt.contains("公式或结构注记未全部提取"));
    }

    #[test]
    fn converts_zero_based_coordinates_to_a1_notation() {
        assert_eq!(a1_cell(0, 0), "A1");
        assert_eq!(a1_cell(9, 25), "Z10");
        assert_eq!(a1_cell(0, 26), "AA1");
        assert_eq!(a1_cell(41, 701), "ZZ42");
        assert_eq!(a1_cell(1_048_575, 16_383), "XFD1048576");
    }

    #[test]
    fn distant_formula_span_keeps_values_without_formulas_and_notes_inline() {
        let bytes = super::super::spreadsheet_structure::distant_formula_fixture();
        let (txt, values_sheets, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest 应安全完成");
        assert!(values_sheets, "{txt}");
        assert!(txt.contains("## 工作表：Map"), "{txt}");
        assert!(!txt.contains("### 工作表公式"), "{txt}");
        assert!(txt.contains("公式或结构注记未全部提取"), "{txt}");

        let result = ingest_spreadsheet_for_test(&bytes, "distant.xlsx");
        assert!(result.markdown.is_some());
        assert_eq!(
            result.warning, None,
            "complete cell values must not be branded value-incomplete by formula omission: {:?}",
            result.warning
        );
    }

    #[test]
    fn overspec_row_sheet_is_skipped_not_crashing() {
        let bytes = super::super::spreadsheet_structure::overspec_row_fixture();
        let (txt, values_sheets, unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest 应安全完成");
        assert_eq!(unavailable, 1, "{txt}");
        assert!(!values_sheets, "{txt}");
        assert!(txt.contains("## 工作表：Map"), "{txt}");
        assert!(txt.contains("(values unavailable: "), "{txt}");
        assert!(!txt.contains("SUM(1)"), "{txt}");
    }

    #[test]
    fn mixed_values_and_overflow_sheet_is_flagged_incomplete() {
        let bytes = super::super::spreadsheet_structure::mixed_values_and_overflow_fixture();
        let (txt, values_sheets, unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest 应安全完成");
        assert!(values_sheets, "{txt}");
        assert_eq!(unavailable, 1, "{txt}");
        assert!(txt.contains("cpu-a | 83.6"), "{txt}");
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Ok((txt.clone(), true, unavailable)), || {
                panic!("值路径成功时绝不允许发起 CSV 回退")
            });
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        let warning = warning.expect("混合工作簿必须携带不完整 warning");
        assert!(warning.contains("1 个工作表仅余注记"), "{warning}");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn spreadsheet_ingest_result_verdicts() {
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Ok(("body".into(), true, 0)), || {
                panic!("完整成功路径不允许触发回退")
            });
        assert_eq!(markdown.as_deref(), Some("body"));
        assert!(warning.is_none());
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Ok((String::new(), false, 2)), || {
                Ok("host,temp\ncpu-a,83.6".into())
            });
        assert!(markdown.unwrap().contains("> 注：表格解析回退到 CSV"));
        assert!(warning.unwrap().contains("仅含首个工作表"));
        let (markdown, warning) = super::spreadsheet_ingest_result(
            Ok(("(values unavailable: boom)".into(), false, 1)),
            || Err("soffice 不可用".into()),
        );
        assert_eq!(markdown.as_deref(), Some("(values unavailable: boom)"));
        assert_eq!(warning.as_deref(), Some("soffice 不可用"));
    }

    #[test]
    fn ingest_spreadsheet_partial_workbook_carries_warning_end_to_end() {
        let bytes = super::super::spreadsheet_structure::mixed_values_and_overflow_fixture();
        let result = ingest_spreadsheet_for_test(&bytes, "mixed.xlsx");
        assert!(result.markdown.is_some());
        let warning = result.warning.expect("值不完整必须带 warning");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn complete_spreadsheet_result_is_clean_without_omission_note() {
        let bytes = super::super::spreadsheet_structure::synthetic_xlsx_fixture();
        let result = ingest_spreadsheet_for_test(&bytes, "complete.xlsx");
        let markdown = result.markdown.expect("healthy workbook has text");
        assert!(markdown.contains("### 工作表公式"), "{markdown}");
        assert!(result.warning.is_none());
        assert!(!markdown.contains("公式或结构注记未全部提取"));
    }

    #[test]
    fn chartsheet_preserves_healthy_data_sheet_formula_annotations() {
        let bytes = super::super::spreadsheet_structure::chartsheet_with_data_formula_fixture();
        let result = ingest_spreadsheet_for_test(&bytes, "chartsheet.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(
            markdown.contains("### 工作表公式：Data") && markdown.contains("A2: =SUM(1)"),
            "{markdown}"
        );
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
    }

    #[test]
    fn broken_sibling_xml_preserves_healthy_sheet_formulas() {
        let bytes = super::super::spreadsheet_structure::healthy_and_broken_sheet_formula_fixture();
        let (txt, values_sheets, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("单表 XML 失败不应使整簿报错");
        assert!(values_sheets, "{txt}");
        assert!(
            txt.contains("### 工作表公式：Good") && txt.contains("B2: =SUM(1)"),
            "{txt}"
        );
        assert!(
            !txt.contains("### 工作表公式：Missing") && !txt.contains("### 工作表公式：Broken"),
            "{txt}"
        );
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "broken/truncated sheet XML must prepend the omission note: {txt}"
        );
    }

    #[test]
    fn unreferenced_cells_and_array_ref_spans_are_guarded_inline() {
        for bytes in [
            super::super::spreadsheet_structure::unreferenced_cells_row_span_fixture(),
            super::super::spreadsheet_structure::array_formula_ref_span_fixture(),
        ] {
            let result = ingest_spreadsheet_for_test(&bytes, "guard.xlsx");
            let markdown = result.markdown.unwrap();
            assert!(!markdown.contains("### 工作表公式"), "{markdown}");
            assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
            assert_eq!(
                result.warning, None,
                "values complete: {:?}",
                result.warning
            );
        }
    }

    #[test]
    fn ooxml_named_xls_still_gets_formula_span_guard_and_structure() {
        let bytes = super::super::spreadsheet_structure::medium_formula_span_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("renamed.xls");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "renamed.xls".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xls",
        );
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("## 工作表：Map"), "{markdown}");
        assert!(!markdown.contains("### 工作表公式"), "{markdown}");
        assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
        assert!(
            markdown.contains("合并区域: A1:B2"),
            "content-based OOXML detection must keep structure annotations: {markdown}"
        );
    }

    fn ingest_spreadsheet_for_test(bytes: &[u8], name: &str) -> super::IngestResult {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        super::ingest_spreadsheet(
            &path,
            name.into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        )
    }

    fn sheet_xml_body(body: &str) -> String {
        format!(
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:A1"/><sheetData>{body}</sheetData></worksheet>"#
        )
    }

    fn single_sheet_body(body: &str) -> Vec<u8> {
        super::super::spreadsheet_structure::single_sheet_workbook_fixture(&sheet_xml_body(body))
    }

    fn custom_two_sheet_workbook(
        first_sheet_tag: &str,
        second_sheet_tag: &str,
        rels_inner: &str,
        small_xml: &str,
        big_xml: &str,
    ) -> Vec<u8> {
        let workbook = format!(
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{first_sheet_tag}{second_sheet_tag}</sheets></workbook>"#
        );
        let rels = format!(
            r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">{rels_inner}</Relationships>"#
        );
        let small_name = String::from("xl/worksheets/small.xml");
        let big_name = String::from("xl/worksheets/big.xml");
        let mut pairs: Vec<(String, String)> = vec![
            ("[Content_Types].xml".into(), super::super::spreadsheet_structure::TEST_CONTENT_TYPES.into()),
            ("_rels/.rels".into(), r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#.into()),
            ("xl/workbook.xml".into(), workbook),
            ("xl/_rels/workbook.xml.rels".into(), rels),
            (small_name, small_xml.into()),
            (big_name, big_xml.into()),
        ];
        pairs.retain(|(name, _)| !(name == "xl/worksheets/big.xml" && big_xml.is_empty()));
        let refs: Vec<(&str, &str)> = pairs
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        super::super::spreadsheet_structure::xlsx_fixture(&refs)
    }

    #[test]
    fn duplicate_formula_attributes_follow_calamine_and_keep_sibling() {
        // Calamine takes the last duplicate ref/t value; the guard now uses
        // calamine's own parser, so over-cap last values fail closed while a
        // healthy sibling sheet survives.
        let variants = [
            r#"<f t="array" ref="A1:A1" ref="A1:E1000000">SUM(1)</f>"#,
            r#"<f t="normal" t="array" ref="A1:E1000000">SUM(1)</f>"#,
        ];
        for formula in variants {
            let attacked = sheet_xml_body(&format!(
                r#"<row r="1"><c r="A1">{formula}<v>42</v></c></row><row r="1000000"><c r="E1000000"/></row>"#
            ));
            let good = sheet_xml_body(r#"<row r="1"><c r="A1"><v>7</v></c></row>"#);
            let bytes = custom_two_sheet_workbook(
                r#"<sheet name="Map" r:id="rA"/>"#,
                r#"<sheet name="Good" r:id="rG"/>"#,
                r#"<Relationship Id="rA" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/small.xml"/><Relationship Id="rG" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/big.xml"/>"#,
                &attacked,
                &good,
            );
            let result = ingest_spreadsheet_for_test(&bytes, "dup.xlsx");
            let markdown = result.markdown.unwrap();
            assert!(markdown.contains("Good"), "{markdown}");
            assert!(markdown.contains("7"), "{markdown}");
            assert!(markdown.contains("## 工作表：Map"), "{markdown}");
            assert!(!markdown.contains("### 工作表公式"), "{markdown}");
            assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
        }

        // Small duplicate values are not rejected by calamine (last-wins).
        let bytes = single_sheet_body(
            r#"<row r="1"><c r="A1"><f t="array" ref="A1:A1" ref="A1:A1">SUM(1)</f><v>42</v></c></row>"#,
        );
        let result = ingest_spreadsheet_for_test(&bytes, "dup-small.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("A1: =SUM(1)"), "{markdown}");
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
    }

    #[test]
    fn lone_sparse_formula_at_e1000000_is_extracted_and_complete() {
        let bytes = single_sheet_body(
            r#"<row r="1000000"><c r="E1000000"><f>SUM(1)</f><v>1000000</v></c></row>"#,
        );
        let result = ingest_spreadsheet_for_test(&bytes, "sparse.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("E1000000: =SUM(1)"), "{markdown}");
        assert!(markdown.contains("1000000"), "{markdown}");
        assert_eq!(result.warning, None);
        assert!(!markdown.contains("公式或结构注记未全部提取"));
    }

    #[test]
    fn array_ref_without_high_covered_cell_is_allowed() {
        // Only anchor <c> exists: calamine never materializes cells at bare
        // array ref corners without <c>, so area is 1 and formula must pass.
        let bytes = single_sheet_body(
            r#"<row r="1"><c r="A1"><f t="array" ref="A1:E1000000">1</f><v>1</v></c></row>"#,
        );
        let result = ingest_spreadsheet_for_test(&bytes, "array-corner.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("A1: =1"), "{markdown}");
        assert!(result.warning.is_none());
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
    }

    #[test]
    fn uncached_formula_only_sheet_formulas_are_not_silently_dropped() {
        // Build 2-sheet workbook: Data has values, FormulaOnly has <f> with no <v>.
        let rels = r#"<Relationship Id="rD" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/small.xml"/><Relationship Id="rF" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/big.xml"/>"#;
        let data_sheet = sheet_xml_body(r#"<row r="1"><c r="A1"><v>7</v></c></row>"#);
        let formula_sheet = sheet_xml_body(r#"<row r="1"><c r="A1"><f>SUM(2,3)</f></c></row>"#);
        // Use small/big slots for Data/Formulas respectively.
        let bytes = custom_two_sheet_workbook(
            r#"<sheet name="Data" r:id="rD"/>"#,
            r#"<sheet name="Formulas" r:id="rF"/>"#,
            rels,
            &data_sheet,
            &formula_sheet,
        );
        let result = ingest_spreadsheet_for_test(&bytes, "uncached.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(
            markdown.contains("SUM(2,3)"),
            "uncached formula must be preserved: {markdown}"
        );
        assert!(result.warning.is_none());
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
    }

    #[test]
    fn single_sheet_uncached_formula_only_workbook_keeps_formulas_without_fallback() {
        let bytes = single_sheet_body(r#"<row r="1"><c r="A1"><f>SUM(2,3)</f></c></row>"#);
        let (body, has_content, unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("formula-only workbook should parse");
        assert!(
            has_content,
            "formula notes count as extracted content: {body}"
        );
        assert_eq!(unavailable, 0);
        assert!(body.contains("A1: =SUM(2,3)"), "{body}");

        let result = ingest_spreadsheet_for_test(&bytes, "formula-only.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("A1: =SUM(2,3)"), "{markdown}");
        assert_eq!(
            result.warning, None,
            "no CSV fallback for formula-only workbook"
        );
        assert!(!markdown.contains("表格解析失败"), "{markdown}");
    }

    #[test]
    fn entity_only_array_bodies_cannot_bypass_span_guard() {
        for entity in ["&#65;", "&amp;", "&#x41;"] {
            let body = format!(
                r#"<row r="1"><c r="A1"><f t="array" ref="A1:E1000000">{entity}</f><v>1</v></c></row><row r="1000000"><c r="E1000000"/></row>"#
            );
            let bytes = single_sheet_body(&body);
            let result = ingest_spreadsheet_for_test(&bytes, "entity-array.xlsx");
            let markdown = result.markdown.unwrap();
            assert!(
                !markdown.contains("### 工作表公式"),
                "entity array bypassed guard: {markdown}"
            );
            assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
            assert_eq!(result.warning, None);
        }
    }

    #[test]
    fn cdata_only_array_body_is_not_overcounted() {
        // calamine ignores CData inside <f>: array value is empty and
        // worksheet_formula produces an empty range -> no false omission flag.
        let body = r#"<row r="1"><c r="A1"><f t="array" ref="A1:E1000000"><![CDATA[SUM(1)]]></f><v>1</v></c></row><row r="1000000"><c r="E1000000"/></row>"#;
        let result = ingest_spreadsheet_for_test(&single_sheet_body(body), "cdata-array.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
        assert!(result.warning.is_none());
    }

    #[test]
    fn form_feed_attribute_tokenizer_differential_cannot_bypass_guard() {
        let ff = "\u{c}";
        // Cell r spoof: prescan's old quick-xml keys saw 'r' twice small; calamine RawAttrIter sees r=CQ1048576.
        let body = format!(
            "<row r=\"1\"><c r{ff}=\"A1\" r=\"A1\"><f>1</f><v>1</v></c><c r{ff}=\"CQ1048576\" r=\"A1\"><f>2</f></c></row>"
        );
        let bytes = single_sheet_body(&body);
        let result = ingest_spreadsheet_for_test(&bytes, "ff-r.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(
            !markdown.contains("### 工作表公式"),
            "form-feed r spoof bypassed guard: {markdown}"
        );
        assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");

        // Cross-sheet r:id\x0C last-match redirect: Map points to small in naive reader, big in calamine.
        let small_sheet = sheet_xml_body(r#"<row r="1"><c r="A1"><f>1</f><v>1</v></c></row>"#);
        let big_sheet = sheet_xml_body(
            r#"<row r="1"><c r="A1"><f>1</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><f>2</f></c></row>"#,
        );
        let first_tag = format!("<sheet name=\"Map\" r:id=\"rSmall\" r:id{ff}=\"rBig\"/>");
        let rels = r#"<Relationship Id="rSmall" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/small.xml"/><Relationship Id="rBig" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/big.xml"/>"#;
        let bytes = custom_two_sheet_workbook(&first_tag, "", rels, &small_sheet, &big_sheet);
        let result = ingest_spreadsheet_for_test(&bytes, "ff-rel.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(
            !markdown.contains("### 工作表公式"),
            "r:id\\x0C redirect bypassed guard: {markdown}"
        );
        assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
    }

    #[test]
    fn unnamed_sheet_default_name_collision_cannot_bypass_guard() {
        let small_sheet = sheet_xml_body(r#"<row r="1"><c r="A1"><f>1</f><v>1</v></c></row>"#);
        let big_sheet = sheet_xml_body(
            r#"<row r="1"><c r="A1"><f>1</f><v>1</v></c></row><row r="1000000"><c r="E1000000"><f>2</f></c></row>"#,
        );
        // Variant 1: missing name on first <sheet> defaults to "" in calamine, skipped by old parse_sheets.
        let rels = r#"<Relationship Id="rSmall" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/small.xml"/><Relationship Id="rBig" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/big.xml"/>"#;
        let bytes = custom_two_sheet_workbook(
            r#"<sheet r:id="rBig"/>"#,
            r#"<sheet name="" r:id="rSmall"/>"#,
            rels,
            &small_sheet,
            &big_sheet,
        );
        let result = ingest_spreadsheet_for_test(&bytes, "unnamed.xlsx");
        let markdown = result.markdown.unwrap();
        assert!(
            !markdown.contains("### 工作表公式"),
            "unnamed sheet collision bypassed guard: {markdown}"
        );
        assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
    }

    #[test]
    fn malformed_or_x_r_attribute_fixtures_match_calamine_guard_decisions() {
        // Streaming guard uses calamine's own next_formula stream: allowed iff
        // calamine worksheet_formula succeeds with area <= cap.
        let fixtures = [
            super::super::spreadsheet_structure::literal_r_attribute_span_fixture(),
            super::super::spreadsheet_structure::malformed_formula_xml_fixture(),
            super::super::spreadsheet_structure::truncated_formula_xml_fixture(),
            super::super::spreadsheet_structure::mismatched_end_tag_before_distant_formula_fixture(
            ),
            super::super::spreadsheet_structure::control_whitespace_reference_fixture(),
            super::super::spreadsheet_structure::folded_formula_fixture(),
            super::super::spreadsheet_structure::duplicate_flattened_sheet_key_fixture(),
        ];
        for bytes in fixtures {
            use calamine::Reader;
            let mut wb =
                calamine::open_workbook_auto_from_rs(std::io::Cursor::new(&bytes)).unwrap();
            let names = wb.sheet_names().clone();
            for name in names {
                let cal_area = match wb.worksheet_formula(&name) {
                    Ok(range) => match (range.start(), range.end()) {
                        (Some(s), Some(e)) => {
                            (u64::from(e.0 - s.0) + 1) * (u64::from(e.1 - s.1) + 1)
                        }
                        _ => 0,
                    },
                    Err(_) => u64::MAX,
                };
                let allowed = super::formula_span_allows(&mut wb, &name);
                assert_eq!(
                    allowed,
                    cal_area <= super::super::spreadsheet_structure::MAX_FORMULA_SPAN_CELLS,
                    "guard verdict must match calamine area {cal_area} for sheet {name}"
                );
            }
        }
    }

    #[test]
    fn formula_annotations_fold_control_whitespace() {
        let bytes = super::super::spreadsheet_structure::folded_formula_fixture();
        let (txt, _values, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("应能解析 fixture");
        assert!(txt.contains("### 工作表公式：Fold X"), "{txt}");
        assert!(txt.contains("A1: =SUM(1) + 2"), "{txt}");
        assert!(!txt.contains("=SUM(1)\n"), "公式文本不得携带原始换行");
    }

    fn xlsb_rec(out: &mut Vec<u8>, typ: u16, payload: &[u8]) {
        if typ < 0x80 {
            out.push(typ as u8);
        } else {
            out.push(((typ & 0x7F) as u8) | 0x80);
            out.push((typ >> 7) as u8);
        }
        let mut len = payload.len();
        loop {
            let mut byte = (len & 0x7F) as u8;
            len >>= 7;
            if len > 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if len == 0 {
                break;
            }
        }
        out.extend_from_slice(payload);
    }

    fn wide_str(s: &str) -> Vec<u8> {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut out = (units.len() as u32).to_le_bytes().to_vec();
        for unit in units {
            out.extend_from_slice(&unit.to_le_bytes());
        }
        out
    }

    /// Synthetic minimal XLSB zip: cells `(row, col, cached_value, has_formula)`.
    fn xlsb_fixture(cells: &[(u32, u32, f64, bool)]) -> Vec<u8> {
        use std::io::Write;
        let mut wb_bin = Vec::new();
        xlsb_rec(&mut wb_bin, 0x0099, &[0]); // BrtWbProp
        let relid = "rId1";
        let rel_units: Vec<u16> = relid.encode_utf16().collect();
        let mut bundle = Vec::new();
        bundle.extend_from_slice(&0u32.to_le_bytes()); // visible state
        bundle.extend_from_slice(&1u32.to_le_bytes()); // sheet id
        bundle.extend_from_slice(&(rel_units.len() as u32).to_le_bytes());
        for u in &rel_units {
            bundle.extend_from_slice(&u.to_le_bytes());
        }
        bundle.extend_from_slice(&wide_str("Data"));
        xlsb_rec(&mut wb_bin, 0x009C, &bundle); // BrtBundleSh
        xlsb_rec(&mut wb_bin, 0x0090, &[]); // BrtEndBundleShs
        xlsb_rec(&mut wb_bin, 0x009D, &[]); // post-names record -> read_workbook returns

        let max_row = cells.iter().map(|c| c.0).max().unwrap_or(0);
        let max_col = cells.iter().map(|c| c.1).max().unwrap_or(0);
        let mut sh_bin = Vec::new();
        let mut dim = Vec::new();
        for v in [0u32, max_row, 0, max_col] {
            dim.extend_from_slice(&v.to_le_bytes());
        }
        xlsb_rec(&mut sh_bin, 0x0094, &dim); // BrtWsDim
        xlsb_rec(&mut sh_bin, 0x0091, &[]); // BrtBeginSheetData
        for &(row, col, value, has_formula) in cells {
            xlsb_rec(&mut sh_bin, 0x0000, &row.to_le_bytes()); // BrtRowHdr
            let mut payload = Vec::new();
            payload.extend_from_slice(&col.to_le_bytes());
            payload.extend_from_slice(&[0, 0, 0, 0]); // style ref (no styles.bin -> default)
            payload.extend_from_slice(&value.to_le_bytes());
            if has_formula {
                payload.extend_from_slice(&[0, 0]); // formula flags
                payload.extend_from_slice(&3u32.to_le_bytes()); // cce token byte count
                payload.extend_from_slice(&[0x1E, 0x07, 0x00]); // PtgInt 7 -> formula text "7"
                xlsb_rec(&mut sh_bin, 0x0009, &payload); // BrtFmlaNum
            } else {
                xlsb_rec(&mut sh_bin, 0x0005, &payload); // BrtCellReal
            }
        }
        xlsb_rec(&mut sh_bin, 0x0092, &[]); // BrtEndSheetData

        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.bin"></Relationship></Relationships>"#;
        let mut zip_bytes = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut zip_bytes);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, data) in [
                ("xl/workbook.bin", &wb_bin),
                ("xl/worksheets/sheet1.bin", &sh_bin),
            ] {
                zip.start_file(name, opts).unwrap();
                zip.write_all(data).unwrap();
            }
            zip.start_file("xl/_rels/workbook.bin.rels", opts).unwrap();
            zip.write_all(rels.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        zip_bytes.into_inner()
    }

    #[test]
    fn xlsb_bounded_formulas_extracted_and_overspan_denied_and_formula_free_clean() {
        // Bounded formula sheet: span small -> formulas extracted, no omission note.
        let bounded = xlsb_fixture(&[(0, 0, 7.0, true), (2, 1, 7.0, true)]);
        let result = ingest_spreadsheet_for_test(&bounded, "bounded.xlsb");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("### 工作表公式"), "{markdown}");
        assert!(markdown.contains("=7"), "{markdown}");
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
        assert_eq!(result.warning, None);

        // Overspan two formula cells ~200k x 21 > 4 MiB -> formula skipped, values kept, note inline.
        let overspan = xlsb_fixture(&[(0, 0, 7.0, true), (200_000, 20, 7.0, true)]);
        let result = ingest_spreadsheet_for_test(&overspan, "overspan.xlsb");
        let markdown = result.markdown.unwrap();
        assert!(!markdown.contains("### 工作表公式"), "{markdown}");
        assert!(markdown.contains("公式或结构注记未全部提取"), "{markdown}");
        assert_eq!(result.warning, None);

        // Formula-free XLSB -> values kept and NO false formula-omission note.
        let no_formulas = xlsb_fixture(&[(0, 0, 7.0, false), (5, 2, 7.0, false)]);
        let result = ingest_spreadsheet_for_test(&no_formulas, "plain.xlsb");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains('7'), "{markdown}");
        assert!(!markdown.contains("公式或结构注记未全部提取"), "{markdown}");
        assert_eq!(result.warning, None);
    }

    #[test]
    fn truncated_cfb_sector_errors_not_panics() {
        // RUSTSEC-2026-0436 防回归钉：CFB/OLE2 解析器对截断目录扇区曾 panic
        // （Directory::from_slice 在 <128 字节尾块上读 buf[116..120]），0.38 起改为
        // 过滤短块返回错误。fixture = 合法头 + FAT 扇区 + 截断到 64 字节的目录
        // 扇区（共 1088 字节）；calamine >= 0.38 必须返回 Err 而非 panic——若把
        // calamine 降回 <0.38，本测试红（panic）即提醒不得回退。
        let mut bytes = vec![0u8; 512 + 512 + 64];
        // OLE 签名 + 版本 3 + 扇区移位 0x0009(512B) + 微扇区移位 0x0006
        bytes[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        bytes[26..28].copy_from_slice(&3u16.to_le_bytes());
        bytes[30..32].copy_from_slice(&0x0009u16.to_le_bytes());
        bytes[32..34].copy_from_slice(&0x0006u16.to_le_bytes());
        // 目录起始扇区 = 1；mini FAT 未用；DIFAT 链终止（ENDOFCHAIN）
        bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
        bytes[64..68].copy_from_slice(&0u32.to_le_bytes());
        bytes[68..72].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        // 头内 DIFAT：仅 [0]=0 指向 FAT 扇区，其余 FREESECT（被 `< DIFSECT` 过滤）
        bytes[76..80].copy_from_slice(&0u32.to_le_bytes());
        for cell in bytes[80..512].chunks_exact_mut(4) {
            cell.copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        // FAT 扇区（扇区 0）：fats[1] = ENDOFCHAIN 让目录链止于被截断的扇区 1
        bytes[512..516].copy_from_slice(&0xFFFF_FFFDu32.to_le_bytes());
        bytes[516..520].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
        for cell in bytes[520..1024].chunks_exact_mut(4) {
            cell.copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        }
        // 扇区 1 只有 64 字节（文件到此截断）：<128 字节尾块，旧版在此 panic
        let result = spreadsheet_text_from_bytes(&bytes);
        assert!(result.is_err(), "截断 CFB 应报错而非成功解析: {result:?}");
    }

    #[test]
    fn libreoffice_text_product_readback_is_capped_and_strips_bom() {
        // soffice txt/csv 产物读回必须走 32 MiB 上限（issue #842 把 20-50 MiB
        // 输入带进本车道后，转换产物只受 180s kill-tree 写入量约束，不是有界
        // 输入），并剥掉 soffice 文字导出固定携带的 UTF-8 BOM。
        use super::super::ingest_deps::EXTRACTED_TEXT_READ_CAP;

        let dir = tempfile::tempdir().unwrap();
        let product = dir.path().join("product.txt");

        std::fs::write(&product, "\u{feff}正文内容").unwrap();
        assert_eq!(
            read_libreoffice_text_product(&product).unwrap(),
            "正文内容",
            "soffice 的 UTF-8 BOM 必须剥掉"
        );

        std::fs::write(&product, vec![b'a'; (EXTRACTED_TEXT_READ_CAP + 1) as usize]).unwrap();
        let error = read_libreoffice_text_product(&product).unwrap_err();
        assert!(
            error.contains("读回上限"),
            "LibreOffice 产物读回超限必须报读回上限错误: {error}"
        );
    }
}
