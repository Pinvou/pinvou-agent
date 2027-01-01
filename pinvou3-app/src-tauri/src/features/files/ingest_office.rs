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
const MAX_PARTIAL_DETAILS: usize = 20;
const MAX_PARTIAL_DETAIL_CHARS: usize = 300;

fn bound_partial_details(mut details: Vec<String>) -> Vec<String> {
    if details.len() > MAX_PARTIAL_DETAILS {
        let remaining = details.len() - MAX_PARTIAL_DETAILS;
        details.truncate(MAX_PARTIAL_DETAILS);
        details.push(format!("...and {remaining} more skipped worksheet(s)"));
    }
    details
}

fn skipped_sheet_detail(sheet: &str, error: &str) -> String {
    format!("Worksheet {sheet} skipped: {error}")
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(MAX_PARTIAL_DETAIL_CHARS)
        .collect()
}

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
    let (markdown, warning, partial_warnings) =
        spreadsheet_ingest_result(spreadsheet_all_sheets_text(path), || {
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
        partial_warnings,
    }
}

/// 电子表格抽取的 (markdown, warning) 裁决。纯函数：`calamine` 是全表
/// 抽取结果 `(正文, 是否至少一个工作表读出值, 值不可用注记的工作表数)`，
/// `csv_fallback` 惰性执行——只在 calamine 未给出值路径时才真正发起
/// soffice 导出（成功路径绝不为它付出一次进程开销）。
///
/// 裁决规则（round-20 P2 + 复审 workbook-completeness P2）：
/// - 全部已宣布工作表都读出值 → 正文即完整内容，warning=None；
/// - 混合工作簿（部分工作表仅余值不可用注记）→ 按成功返回（有值的
///   工作表保留不触发回退），但 warning 必须声明正文不是完整内容——
///   注记虽在正文中，附件预览窗口可能截掉它，结构化 warning 才能同时
///   抵达 inline 与落盘两个附件消费者；
/// - 无值路径 → 回退 CSV：产物是首个工作表的有损导出（多表文件必不
///   完整），同样携带 warning；回退也失败 → 诊断注记照留并带原始
///   warning（工作表级原因是用户的证据，markdown 是诊断不是完整值）。
fn spreadsheet_ingest_result(
    calamine: Result<(String, bool, usize, Vec<String>), String>,
    csv_fallback: impl FnOnce() -> Result<String, String>,
) -> (Option<String>, Option<String>, Vec<String>) {
    match calamine {
        Ok((body, true, 0, _)) if !body.trim().is_empty() => (Some(body), None, Vec::new()),
        Ok((body, true, unavailable, skipped)) if !body.trim().is_empty() => (
            Some(body),
            Some(format!(
                "部分工作表的值读取失败，{unavailable} 个工作表仅余注记；正文不是文件完整内容"
            )),
            bound_partial_details(skipped),
        ),
        other => {
            // Clone the original error instead of consuming `other` — the
            // diagnostics arm below still needs the extraction body.
            let fb_err = other.as_ref().err().cloned();
            match csv_fallback() {
                Ok(content) => {
                    // Bound the skipped-SHEET details first, then append the
                    // fallback note after the bound (round-1061 review P3):
                    // pushed in before bounding, the note would occupy a
                    // sheet slot — at the cap it was both dropped and
                    // miscounted by the "...and N more skipped worksheet(s)"
                    // tail, which only speaks for worksheets.
                    let mut details = bound_partial_details(match &other {
                        Ok((_, _, _, skipped)) => skipped.clone(),
                        Err(_) => Vec::new(),
                    });
                    details.push("CSV fallback exported only the first worksheet".to_string());
                    (
                        Some(format!(
                            "> 注：表格解析回退到 CSV，若原文件含多个工作表，此处仅含首个工作表。\n\n{content}"
                        )),
                        // The fallback output is only an export of the first
                        // worksheet and may not contain every worksheet; the
                        // note in the body is not enough for attachment
                        // consumers to drop the "complete content" claim.
                        Some(
                            "表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容".into(),
                        ),
                        details,
                    )
                }
                Err(e) => match other {
                    Ok((diagnostics, _, _, skipped)) if !diagnostics.trim().is_empty() => {
                        // Same ordering as the fallback-success arm: the
                        // sheet list is bounded as worksheets, the fallback
                        // failure note is appended separately.
                        let mut details = bound_partial_details(skipped);
                        details.push(format!("CSV fallback failed: {e}"));
                        (Some(diagnostics), Some(fb_err.unwrap_or(e)), details)
                    }
                    _ => (None, Some(fb_err.unwrap_or(e)), Vec::new()),
                },
            }
        }
    }
}

/// calamine 读电子表格全部工作表 → 逐行文本。每个工作表加 `## 工作表：名` 小标题，
/// 每行用 ` | ` 连接非空尾部单元格（去掉行尾连续空单元格），整行空则跳过。
/// 单元格内换行折成空格，避免破坏「一行 = 一条记录」的语义（利于切块/检索）。
fn spreadsheet_all_sheets_text(path: &Path) -> Result<(String, bool, usize, Vec<String>), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    let preserve_xlsx_structure = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xlsx"));
    spreadsheet_text_from_bytes(&bytes, preserve_xlsx_structure)
}

/// 抽取核心（接收字节，便于单测喂 fixture）。见 [`spreadsheet_all_sheets_text`]。
/// 返回 `(正文, 是否至少一个工作表读出值, 值不可用注记的工作表数)`：
/// bool = 回退资格（诊断注记不算「值」——它让抽取非空却不含任何值，
/// round-20 review P2 要求回退资格据此判定）；usize = 混合工作簿的
/// 「有值但不完整」信号（复审 workbook-completeness P2 要求与「有值」
/// 分开携带，附件消费者据此不得把部分证据当完整内容）。
fn spreadsheet_text_from_bytes(
    bytes: &[u8],
    preserve_xlsx_structure: bool,
) -> Result<(String, bool, usize, Vec<String>), String> {
    // DataType trait 提供 Data::is_empty()（calamine 0.26 是 trait 方法，非固有）。
    use calamine::{Data, DataType, Reader, open_workbook_auto_from_rs};

    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
        .map_err(|e| format!("calamine 解析失败: {e}"))?;

    // calamine 对 XLSX 公式 Range 按公式格极值做稠密物化（见
    // spreadsheet_structure::MAX_FORMULA_SPAN_CELLS），必须先按内容预扫跨度；
    // XLS/ODS 是打开时预构建、网格有界，返回 None 即无需守卫。
    let formula_span_limits = super::spreadsheet_structure::xlsx_formula_span_limits(bytes);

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
    let mut unavailable_sheets = 0usize;
    let mut skipped_sheets = Vec::new();
    let names: Vec<String> = wb.sheet_names().clone();
    for name in names {
        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            // calamine 0.37 turns some malformed cells (e.g. boolean text
            // other than 0/1/true/false) into a whole-range read error, and
            // calamine 0.39 additionally rejects whole-range reads whose
            // row indices overflow its row-number space ("row number
            // overflow" — a distant-formula sheet with a row near u32::MAX).
            // Either way the sheet must be announced with a reason, never
            // dropped silently: the header is the user's evidence the sheet
            // existed and its values did not survive the read.
            Err(error) => {
                log::warn!("spreadsheet sheet {name} skipped: {error}");
                unavailable_sheets += 1;
                skipped_sheets.push(skipped_sheet_detail(&name, &error.to_string()));
                out.push_str("## 工作表：");
                out.push_str(&name);
                out.push('\n');
                out.push_str(&format!("(values unavailable: {error})\n\n"));
                continue;
            }
        };
        if range.is_empty() {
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
                None => continue, // 整行空
            };
            out.push_str(&cells[..=last].join(" | "));
            out.push('\n');
        }
        out.push('\n');
        let formula_span = formula_span_limits
            .as_ref()
            .and_then(|limits| limits.get(&name));
        if formula_span.is_none_or(|&(rows, cols)| {
            rows.saturating_mul(cols) <= super::spreadsheet_structure::MAX_FORMULA_SPAN_CELLS
        }) {
            match wb.worksheet_formula(&name) {
                Ok(formulas) => append_formula_annotations(&mut out, &name, &formulas),
                Err(error) => log::warn!("spreadsheet formula extraction failed: {error}"),
            }
        } else {
            log::warn!(
                "spreadsheet formula extraction skipped for sheet {name}: formula cell span exceeds limit"
            );
        }
    }
    if preserve_xlsx_structure {
        match super::spreadsheet_structure::xlsx_structure_annotations(bytes) {
            Ok(Some(structure)) => out.push_str(&structure),
            Ok(None) => {}
            Err(error) => log::warn!("XLSX structure extraction failed: {error}"),
        }
    }
    Ok((out, values_sheets > 0, unavailable_sheets, skipped_sheets))
}

fn append_formula_annotations(
    out: &mut String,
    sheet_name: &str,
    formulas: &calamine::Range<String>,
) {
    let Some((start_row, start_column)) = formulas.start() else {
        return;
    };
    let mut written = 0usize;
    let mut truncated = false;
    for (relative_row, relative_column, formula) in formulas.used_cells() {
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
        out.push_str(&a1_cell(
            start_row.saturating_add(relative_row as u32),
            start_column.saturating_add(relative_column as u32),
        ));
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
        // 防回归：旧实现走 LibreOffice CSV 只导「活动工作表」，多 sheet 文件丢 90% 内容
        // （实测 4-sheet 散热报告只抽到首页、CPU/温升数据全失）。calamine 必须把
        // 全部工作表逐行抽出。fixture 是 3-sheet 合成表（Cover/配置表/温升表）。
        let bytes = include_bytes!("../../../test-fixtures/multi_sheet.xlsx");
        let (txt, _values, _unavailable, _) =
            spreadsheet_text_from_bytes(bytes, true).expect("calamine 应能解析 fixture");
        // 三个工作表标题都要在
        assert!(txt.contains("## 工作表：Cover"), "缺 Cover sheet");
        assert!(
            txt.contains("## 工作表：System configuration"),
            "缺配置表 sheet"
        );
        assert!(
            txt.contains("## 工作表：Thermal test result"),
            "缺温升表 sheet"
        );
        // 非首表的关键内容（旧 CSV 实现会整段丢失）
        assert!(txt.contains("Ultra 7 258V"), "应抽到第二表的 CPU 型号");
        assert!(txt.contains("83.6"), "应抽到第三表的温度实测值");
        // 行结构保留：同一行单元格用 ' | ' 连接
        assert!(
            txt.contains("CPU | key part | model | Ultra 7 258V SRPMN"),
            "同一行单元格应保留在一行"
        );
    }

    #[test]
    fn spreadsheet_appends_structure_and_expanded_shared_formulas() {
        let bytes = super::super::spreadsheet_structure::synthetic_xlsx_fixture();
        let (txt, _values, _unavailable, _) =
            spreadsheet_text_from_bytes(&bytes, true).expect("应能解析合成 XLSX");

        assert!(txt.contains("### 工作表公式：Map"));
        assert!(txt.contains("D3: =SUM(A1:B1)"));
        assert!(txt.contains("D4: =SUM(A2:B2)"));
        assert!(txt.contains("### 工作表结构：Map"));
        assert!(txt.contains("fill #00FF00: A1, C2"));
        assert!(txt.contains("合并区域: A1:B1"));
    }

    #[test]
    fn converts_zero_based_coordinates_to_a1_notation() {
        assert_eq!(a1_cell(0, 0), "A1");
        assert_eq!(a1_cell(9, 25), "Z10");
        assert_eq!(a1_cell(0, 26), "AA1");
        assert_eq!(a1_cell(41, 701), "ZZ42");
    }

    #[test]
    fn distant_formula_span_sheet_keeps_values_without_formulas() {
        // 规范内极限跨度（row 1048576 × XFD）必须被跨度守卫拦截：值路径
        // 不受影响，公式注记整段跳过。守卫被移除时 calamine 0.39 自带的
        // 1e8 格上限会把公式物化 fail-closed（Err → warn），输出相同——
        // 守卫是不依赖上游限额的先行防线；守卫本身的探测算术由
        // spreadsheet_structure 的 xlsx_formula_span_limits 钉测试守护。
        let bytes = super::super::spreadsheet_structure::distant_formula_fixture();
        let (txt, values_sheets, _unavailable, _) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert!(values_sheets, "规范内极限表格应保留值路径: {txt}");
        assert!(txt.contains("## 工作表：Map"), "值路径不受守卫影响");
        assert!(
            !txt.contains("### 工作表公式"),
            "超限公式的注记应整段跳过: {txt}"
        );
    }

    #[test]
    fn overspec_row_sheet_is_skipped_not_crashing() {
        // 行号越出 XLSX 规范上限（2^32-1）：calamine 0.39 对整张表
        // fail-closed（"row number overflow"）。抽取器必须安全跳过该表
        // 并继续（warn 日志，见 spreadsheet_text_from_bytes 的 skip 分支
        // "never drop one silently"），绝不 panic——0.38 会尝试物化而
        // 守卫拦截公式路径后值路径仍可用，0.39 起整表跳过是既定语义。
        let bytes = super::super::spreadsheet_structure::overspec_row_fixture();
        // 本分支的抽取器返回 (正文, 有值表存在, 不可用表数)：越规行号让
        // calamine 0.39 整表拒读——标题与「值不可用」注记保留（never drop
        // one silently），计数进 unavailable，但整表的真实值不得出现。
        let (txt, values_sheets, unavailable, skipped) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains("Map"));
        assert_eq!(unavailable, 1, "越规行表的值读取必须计数: {txt}");
        assert!(!values_sheets, "整表值读取溢出，不得标记有值: {txt}");
        assert!(
            txt.contains("## 工作表：Map"),
            "标题与注记保留（不静默丢表）: {txt}"
        );
        assert!(
            txt.contains("(values unavailable: "),
            "值不可用注记必须在场: {txt}"
        );
        assert!(!txt.contains("SUM(1)"), "越规表不得产出任何公式值: {txt}");
    }

    #[test]
    fn mixed_values_and_overflow_sheet_is_flagged_incomplete() {
        // 复审 workbook-completeness P2：一个工作表读出值、另一个工作表仅余
        // 值不可用注记——「有值」成功路径必须与「完整」分开携带，否则附件
        // 消费者会把部分证据当完整内容（另一 sheet 的注记可能落在预览窗口外）。
        let bytes = super::super::spreadsheet_structure::mixed_values_and_overflow_fixture();
        let (txt, values_sheets, unavailable, skipped) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains("Map"));
        assert!(values_sheets, "Data 表有值，不得触发回退: {txt}");
        assert_eq!(unavailable, 1, "Map 表的值读取溢出必须计数: {txt}");
        assert!(txt.contains("cpu-a | 83.6"), "有值表的内容照常抽出: {txt}");
        assert!(
            txt.contains("(values unavailable: "),
            "溢出表仍以注记宣布: {txt}"
        );

        // 裁决层：混合工作簿按成功返回（保留值内容），但 warning 必须声明
        // 正文不是完整内容，且计数进入文案。
        let (markdown, warning, partial) =
            super::spreadsheet_ingest_result(Ok((txt.clone(), true, unavailable, skipped)), || {
                panic!("值路径成功时绝不允许发起 CSV 回退")
            });
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        let warning = warning.expect("混合工作簿必须携带不完整 warning");
        assert!(warning.contains("部分工作表的值读取失败"), "{warning}");
        assert!(warning.contains("1 个工作表仅余注记"), "{warning}");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
        assert_eq!(partial.len(), 1);
        assert!(partial[0].contains("Map"));
    }

    #[test]
    fn spreadsheet_ingest_result_verdicts() {
        // 全部工作表都有值：正文即完整内容，warning=None（原契约不变）。
        let (markdown, warning, partial) =
            super::spreadsheet_ingest_result(Ok(("body".into(), true, 0, Vec::new())), || {
                panic!("完整成功路径不允许触发回退")
            });
        assert_eq!(markdown.as_deref(), Some("body"));
        assert!(warning.is_none(), "完整内容不得误报 warning: {warning:?}");
        assert!(partial.is_empty());

        // calamine 无值路径 → CSV 回退成功：注记照留，warning 必须声明
        // 产物仅含首个工作表（复审 P2 的第二条路径）。
        let (markdown, warning, partial) = super::spreadsheet_ingest_result(
            Ok((
                String::new(),
                false,
                2,
                vec!["Worksheet Map skipped: overflow".into()],
            )),
            || Ok("host,temp\ncpu-a,83.6".into()),
        );
        assert!(partial.iter().any(|d| d.contains("first worksheet")));
        assert!(partial.iter().any(|d| d.contains("Map")));
        let markdown = markdown.expect("回退成功必须有产物");
        assert!(markdown.contains("> 注：表格解析回退到 CSV"), "{markdown}");
        let warning = warning.expect("CSV 回退产物必须携带不完整 warning");
        assert!(warning.contains("回退 CSV"), "{warning}");
        assert!(warning.contains("仅含首个工作表"), "{warning}");

        // 回退也失败：诊断注记照留并带原始错误（工作表级原因是用户的证据）。
        let (markdown, warning, partial) = super::spreadsheet_ingest_result(
            Ok((
                "(values unavailable: boom)".into(),
                false,
                1,
                vec!["Worksheet Map skipped: boom".into()],
            )),
            || Err("soffice 不可用".into()),
        );
        assert_eq!(markdown.as_deref(), Some("(values unavailable: boom)"));
        assert_eq!(warning.as_deref(), Some("soffice 不可用"));
        assert!(partial.iter().any(|d| d.contains("Map")));
        assert!(partial.iter().any(|d| d.contains("CSV fallback failed")));

        // 两者皆空：markdown=None，warning=原始错误。
        let (markdown, warning, partial) =
            super::spreadsheet_ingest_result(Err("calamine 解析失败".into()), || {
                Err("soffice 也不可用".into())
            });
        assert!(markdown.is_none());
        assert_eq!(warning.as_deref(), Some("calamine 解析失败"));
        assert!(partial.is_empty());
    }

    #[test]
    fn csv_fallback_detail_is_counted_separately_from_skipped_sheets() {
        // Round-1061 review P3: the CSV-fallback note must not occupy a
        // skipped-SHEET slot. With 21 skipped sheets the old order (push the
        // note, then bound) both dropped the note and miscounted it as
        // "...and 2 more skipped worksheet(s)" — a tail that only speaks for
        // worksheets. The bound now applies to the sheet list alone; the
        // fallback detail rides after it.
        let sheets: Vec<String> = (0..super::MAX_PARTIAL_DETAILS + 1)
            .map(|i| format!("Worksheet S{i} skipped: overflow"))
            .collect();

        // Fallback succeeds: note survives, tail counts only sheets.
        let (markdown, _warning, partial) = super::spreadsheet_ingest_result(
            Ok((String::new(), false, sheets.len() as usize, sheets.clone())),
            || Ok("host,temp\ncpu-a,83.6".into()),
        );
        assert!(markdown.is_some(), "回退成功必须有产物");
        assert!(
            partial
                .iter()
                .any(|d| d.contains("CSV fallback exported only the first worksheet")),
            "the fallback note must not be swallowed by the sheet bound: {partial:?}"
        );
        assert!(
            partial
                .iter()
                .any(|d| d.contains("...and 1 more skipped worksheet(s)")),
            "the tail must count only the dropped worksheet: {partial:?}"
        );
        assert_eq!(
            partial.len(),
            super::MAX_PARTIAL_DETAILS + 2,
            "20 kept sheets + 1 tail + 1 separately counted fallback note: {partial:?}"
        );
        assert_eq!(
            partial
                .iter()
                .filter(|d| d.contains("skipped: overflow"))
                .count(),
            super::MAX_PARTIAL_DETAILS,
            "exactly the cap of sheet entries is kept: {partial:?}"
        );

        // Fallback fails: the failure note rides after the sheet bound too.
        let (_, _, partial) = super::spreadsheet_ingest_result(
            Ok((
                "(values unavailable: boom)".into(),
                false,
                sheets.len() as usize,
                sheets,
            )),
            || Err("soffice 不可用".into()),
        );
        assert!(
            partial.iter().any(|d| d.contains("CSV fallback failed")),
            "the fallback failure note must survive the bound: {partial:?}"
        );
        assert!(
            partial
                .iter()
                .any(|d| d.contains("...and 1 more skipped worksheet(s)")),
            "{partial:?}"
        );
    }

    #[test]
    fn ingest_spreadsheet_partial_workbook_carries_warning_end_to_end() {
        // 端到端：ingest_spreadsheet 把混合工作簿的不完整信号写进
        // IngestResult.warning——附件 inline/落盘两个消费者据此撤下
        // 「完整内容」宣称（值路径成功，无需 soffice）。
        let bytes = super::super::spreadsheet_structure::mixed_values_and_overflow_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "mixed.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(result.markdown.is_some(), "值路径必须有正文");
        let warning = result
            .warning
            .expect("混合工作簿的 IngestResult 必须携带 warning");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
        assert_eq!(result.partial_warnings.len(), 1);
        assert!(result.partial_warnings[0].contains("Map"));
    }

    #[test]
    fn complete_spreadsheet_has_no_partial_warnings() {
        let bytes = include_bytes!("../../../test-fixtures/multi_sheet.xlsx");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("complete.xlsx");
        std::fs::write(&path, bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "complete.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(result.markdown.is_some());
        assert!(result.warning.is_none(), "{:?}", result.warning);
        assert!(result.partial_warnings.is_empty());
    }

    #[test]
    fn formula_annotations_fold_control_whitespace() {
        let bytes = super::super::spreadsheet_structure::folded_formula_fixture();
        let (txt, _values, _unavailable, _) =
            spreadsheet_text_from_bytes(&bytes, true).expect("应能解析 fixture");
        assert!(txt.contains("### 工作表公式：Fold X"), "{txt}");
        assert!(txt.contains("A1: =SUM(1) + 2"), "{txt}");
        assert!(!txt.contains("=SUM(1)\n"), "公式文本不得携带原始换行");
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
        let result = spreadsheet_text_from_bytes(&bytes, false);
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
