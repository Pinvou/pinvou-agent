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
    // verdict（markdown / warning / extraction_incomplete）：calamine 取到
    // 「至少一个工作表的值或公式注记」才算成功；抽取只余诊断注记（全部
    // 工作表的值读取都失败）时必须保留回退资格——诊断注记让 body 非空，
    // 却不含任何值，若按原样成功返回，回退就永远不会发生，而附件消费者会
    // 把 Some(markdown) 渲染成「完整内容」（round-20 review P2）。回退也
    // 失败时：注记照留（工作表级原因是用户的证据），但如实带 warning——
    // markdown 是诊断不是完整值。「有值」≠「完整」：部分工作表读出值、其余
    // 工作表仅余值不可用注记的混合工作簿同样按成功返回，warning 必须如实
    // 携带不完整（复审 P2：另一 sheet 的注记可能落在附件预览窗口之外，
    // 结构化信号才能同时抵达 inline 与落盘两个消费者）。完整性由 verdict
    // 显式携带，不从 warning 是否存在反推。
    let SpreadsheetExtractionVerdict {
        markdown,
        warning,
        extraction_incomplete,
    } = spreadsheet_ingest_result(spreadsheet_all_sheets_text(path), || {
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
        extraction_incomplete,
    }
}

/// 电子表格抽取裁决：正文 + warning + 显式完整性标志。完整性由裁决分支
/// 直接给出，不再从 `warning.is_some()` 反推，避免将来良性提示被误标为
/// 不完整。纯函数：`calamine` 是全表抽取结果
/// `(正文, 是否至少一个工作表读出值, 值不可用注记的工作表数, 注记缺口数,
/// 仅公式表数)`，`csv_fallback` 惰性执行——只在 calamine 未给出内容路径时
/// 才真正发起 soffice 导出（成功路径绝不为它付出一次进程开销）。
///
/// 裁决规则（round-20 P2 + 复审 workbook-completeness P2 + formula-only P2）：
/// - 全部已宣布工作表都读出值且无注记缺口 → 正文即完整内容，warning=None，
///   extraction_incomplete=false；
/// - 全公式表工作簿（没有任何工作表带缓存值，openpyxl 形态）→ 正文照常
///   返回（公式注记已提取，不触发 CSV 回退——回退只会拿首个工作表的有损
///   导出替换掉已抽到的公式），但没有缓存计算值就不得认证完整：按不完整
///   返回并携带结构化 warning。表级的不可用/缺口注记仍在正文中，warning
///   保持单句固定文案；
/// - 混合工作簿（≥1 个工作表读出真实值；部分工作表仅余值不可用注记，或
///   公式/结构注记被跳过/截断）→ 按成功返回（有值的工作表保留不触发回
///   退），但 warning 必须声明正文不是完整内容——注记虽在正文中，附件预
///   览窗口可能截掉它，结构化 warning 才能同时抵达 inline 与落盘两个附件
///   消费者；
/// - 无内容路径 → 回退 CSV：产物是首个工作表的有损导出（多表文件必不
///   完整），同样携带 warning；回退也失败 → 诊断注记照留并带原始
///   warning（工作表级原因是用户的证据，markdown 是诊断不是完整值）。
/// 回退路径与诊断路径均标记 extraction_incomplete=true。
#[derive(Debug)]
struct SpreadsheetExtractionVerdict {
    markdown: Option<String>,
    warning: Option<String>,
    extraction_incomplete: bool,
}

fn spreadsheet_ingest_result(
    calamine: Result<(String, bool, usize, usize, usize), String>,
    csv_fallback: impl FnOnce() -> Result<String, String>,
) -> SpreadsheetExtractionVerdict {
    match calamine {
        // All-formula-only book (no sheet carries a cached `<v>`, openpyxl
        // shape): formulas were extracted into the body, so deliver it as a
        // success (never trade it for the lossy first-sheet CSV export), but
        // the absence of any cached value must not be certified complete.
        Ok((body, false, _, _, formula_only)) if formula_only > 0 && !body.trim().is_empty() => {
            SpreadsheetExtractionVerdict {
                markdown: Some(body),
                warning: Some("公式已提取，但文件不含缓存计算值".into()),
                extraction_incomplete: true,
            }
        }
        Ok((body, true, 0, 0, _)) if !body.trim().is_empty() => SpreadsheetExtractionVerdict {
            markdown: Some(body),
            warning: None,
            extraction_incomplete: false,
        },
        // Content succeeded: omit CSV fallback, but never certify omitted
        // formulas/structure annotations or partial value sheets as complete.
        Ok((body, true, unavailable, gaps, _)) if !body.trim().is_empty() => {
            let mut reasons = Vec::new();
            if unavailable > 0 {
                reasons.push(format!(
                    "部分工作表的值读取失败，{unavailable} 个工作表仅余注记"
                ));
            }
            if gaps > 0 {
                reasons.push(format!("部分公式或结构注记未提取（{gaps} 处）"));
            }
            SpreadsheetExtractionVerdict {
                markdown: Some(body),
                warning: Some(format!("{}；正文不是文件完整内容", reasons.join("；"))),
                extraction_incomplete: true,
            }
        }
        other => {
            // Clone the original error instead of consuming `other` — the
            // diagnostics arm below still needs the extraction body.
            let fb_err = other.as_ref().err().cloned();
            match csv_fallback() {
                Ok(content) => SpreadsheetExtractionVerdict {
                    markdown: Some(format!(
                        "> 注：表格解析回退到 CSV，若原文件含多个工作表，此处仅含首个工作表。\n\n{content}"
                    )),
                    // 回退产物只是首个工作表的导出，未必含全部工作表——
                    // 正文里的注记不足以让附件消费者撤下「完整内容」宣称。
                    warning: Some(
                        "表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容".into(),
                    ),
                    extraction_incomplete: true,
                },
                Err(e) => match other {
                    Ok((diagnostics, _, _, _, _)) if !diagnostics.trim().is_empty() => {
                        SpreadsheetExtractionVerdict {
                            markdown: Some(diagnostics),
                            warning: Some(fb_err.unwrap_or(e)),
                            extraction_incomplete: true,
                        }
                    }
                    _ => SpreadsheetExtractionVerdict {
                        markdown: None,
                        warning: Some(fb_err.unwrap_or(e)),
                        extraction_incomplete: true,
                    },
                },
            }
        }
    }
}

/// calamine 读电子表格全部工作表 → 逐行文本。每个工作表加 `## 工作表：名` 小标题，
/// 每行用 ` | ` 连接非空尾部单元格（去掉行尾连续空单元格），整行空则跳过。
/// 单元格内换行折成空格，避免破坏「一行 = 一条记录」的语义（利于切块/检索）。
fn spreadsheet_all_sheets_text(path: &Path) -> Result<(String, bool, usize, usize, usize), String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    let preserve_xlsx_structure = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("xlsx"));
    spreadsheet_text_from_bytes(&bytes, preserve_xlsx_structure)
}

/// 抽取核心（接收字节，便于单测喂 fixture）。见 [`spreadsheet_all_sheets_text`]。
/// Returns `(body, has_values, unavailable_value_sheets, annotation_gaps,
/// formula_only_sheets)`:
/// `has_values` gates CSV fallback eligibility (real cached values only —
/// formula-only sheets are reported separately and handled by the verdict
/// before fallback; diagnostic notes alone do not count as content);
/// `annotation_gaps` counts sheets whose formulas were skipped/failed/truncated
/// plus structure-annotation failures/truncation so value-complete results can
/// still be flagged incomplete without triggering CSV fallback;
/// `formula_only_sheets` counts sheets whose only extracted content was formula
/// annotations (empty value range, openpyxl shape) so an all-formula-only
/// workbook can be flagged incomplete instead of certified complete.
fn spreadsheet_text_from_bytes(
    bytes: &[u8],
    preserve_xlsx_structure: bool,
) -> Result<(String, bool, usize, usize, usize), String> {
    // DataType trait 提供 Data::is_empty()（calamine 0.26 是 trait 方法，非固有）。
    use calamine::{Data, DataType, Reader, open_workbook_auto_from_rs};

    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
        .map_err(|e| format!("calamine 解析失败: {e}"))?;

    // calamine 对 XLSX 的公式 Range 与值 Range 都按单元格 `r` 属性极值做稠密
    // 物化（分别见 spreadsheet_structure::MAX_FORMULA_SPAN_CELLS 与
    // MAX_VALUE_SPAN_CELLS），必须先按内容预扫两套跨度；XLS/ODS 是打开时预
    // 构建、网格有界，返回 None 即无需守卫。OOXML 工作簿若守卫地图无法解析
    // （rels 损坏等），或某表在图中缺键，公式路径一律 fail closed：跳过
    // worksheet_formula 并记注记缺口，绝不放行无守卫的稠密物化。
    let formula_guard_required = super::spreadsheet_structure::is_ooxml_package(bytes);
    let span_limits = super::spreadsheet_structure::xlsx_sheet_span_limits(bytes);
    if formula_guard_required && span_limits.is_none() {
        log::warn!(
            "spreadsheet formula span guard unavailable for OOXML workbook; skipping formula extraction"
        );
    }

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
    let mut annotation_gaps = 0usize;
    let mut formula_only_sheets = 0usize;
    let names: Vec<String> = wb.sheet_names().clone();
    // calamine 对 XLSX 的 `worksheet_range` / `worksheet_formula` 按名字
    // first-match 解析，而 `sheet_names()` 会列出全部声明条目：构造两个同名
    // 工作表就能让第二张被第一张顶替（同一内容抽两遍、第二张永远不出现）
    // 还被认证为完整。fail-closed：同名只抽首次出现，其余出现整表跳过并按
    // 不可用宣布。（ODS 的工作表在 calamine 内部存进 BTreeMap，同名在打开
    // 时即合并、`sheet_names()` 根本不会报出重名——该格式无注记可留，属
    // 已记录的上游局限。）
    let mut seen_names: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(names.len());
    for name in names {
        if !seen_names.insert(name.clone()) {
            log::warn!("spreadsheet duplicate sheet name {name}: skipping the later occurrence");
            unavailable_sheets += 1;
            out.push_str("## 工作表：");
            out.push_str(&name);
            out.push('\n');
            out.push_str(&format!("(values unavailable: 工作表重名：{name})\n\n"));
            continue;
        }
        // 值路径守卫（仅 OOXML）：calamine 的 `worksheet_range` 同样按值格
        // `r` 属性极值稠密物化（见 spreadsheet_structure::MAX_VALUE_SPAN_CELLS），
        // 超限的表在调用前整段跳过值读取、按不可用宣布（现有 unavailable
        // 计数管线会转成 warning + incomplete）；该表的公式路径仍由独立的
        // 公式跨度守卫决定。
        let values_over_cap = formula_guard_required
            && span_limits
                .as_ref()
                .and_then(|limits| limits.get(&name))
                .is_some_and(|spans| {
                    spans.cells.0.saturating_mul(spans.cells.1)
                        > super::spreadsheet_structure::MAX_VALUE_SPAN_CELLS
                });
        if values_over_cap {
            log::warn!(
                "spreadsheet values extraction skipped for sheet {name}: cell span exceeds limit"
            );
            unavailable_sheets += 1;
            out.push_str("## 工作表：");
            out.push_str(&name);
            out.push('\n');
            out.push_str("(values unavailable: cell span too large)\n\n");
        }
        let mut sheet_rows = String::new();
        let mut rendered_rows = 0usize;
        if !values_over_cap {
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
                    out.push_str("## 工作表：");
                    out.push_str(&name);
                    out.push('\n');
                    out.push_str(&format!("(values unavailable: {error})\n\n"));
                    continue;
                }
            };
            if !range.is_empty() {
                // Count value sheets ONLY after trimming produces at least one
                // rendered row: a sheet holding only whitespace placeholders
                // (e.g. a preserved space in an inline text cell) yields a
                // nonempty calamine range that trims to zero rows, so it must
                // neither emit a bare header nor flip a formula-only workbook
                // to complete (round-45 review P2).
                for row in range.rows() {
                    let cells: Vec<String> = row.iter().map(&cell).collect();
                    let last = match cells.iter().rposition(|c| !c.is_empty()) {
                        Some(i) => i,
                        None => continue, // 整行空
                    };
                    sheet_rows.push_str(&cells[..=last].join(" | "));
                    sheet_rows.push('\n');
                    rendered_rows += 1;
                }
            }
        }
        let has_values = rendered_rows > 0;
        if has_values {
            values_sheets += 1;
            out.push_str("## 工作表：");
            out.push_str(&name);
            out.push('\n');
            out.push_str(&sheet_rows);
            out.push('\n');
        }
        let formula_allowed = if formula_guard_required {
            match span_limits.as_ref().and_then(|limits| limits.get(&name)) {
                Some(spans) => {
                    let (rows, cols) = spans.formula;
                    if rows.saturating_mul(cols)
                        <= super::spreadsheet_structure::MAX_FORMULA_SPAN_CELLS
                    {
                        true
                    } else {
                        log::warn!(
                            "spreadsheet formula extraction skipped for sheet {name}: formula cell span exceeds limit"
                        );
                        false
                    }
                }
                None => {
                    log::warn!(
                        "spreadsheet formula extraction skipped for sheet {name}: formula span guard unavailable"
                    );
                    false
                }
            }
        } else {
            true
        };
        if formula_allowed {
            let before_len = out.len();
            match wb.worksheet_formula(&name) {
                Ok(formulas) => {
                    if append_formula_annotations(&mut out, &name, &formulas) {
                        annotation_gaps += 1;
                    }
                }
                Err(error) => {
                    log::warn!("spreadsheet formula extraction failed: {error}");
                    annotation_gaps += 1;
                }
            }
            // Formula-only sheets (no cached `<v>`, e.g. openpyxl output) have
            // an empty value range yet real content: their formulas must be
            // extracted and counted separately so an all-formula-only workbook
            // is flagged incomplete (no cached values) instead of being
            // certified complete — a mixed book keeps its value-sheet verdict.
            if !has_values && out.len() > before_len {
                formula_only_sheets += 1;
            }
        } else {
            annotation_gaps += 1;
        }
    }
    if preserve_xlsx_structure {
        match super::spreadsheet_structure::xlsx_structure_annotations(bytes) {
            Ok(annotations) => {
                if let Some(structure) = annotations.text {
                    out.push_str(&structure);
                }
                if annotations.truncated {
                    annotation_gaps += 1;
                }
            }
            Err(error) => {
                log::warn!("XLSX structure extraction failed: {error}");
                annotation_gaps += 1;
            }
        }
    }
    Ok((
        out,
        values_sheets > 0,
        unavailable_sheets,
        annotation_gaps,
        formula_only_sheets,
    ))
}

/// Returns true when the per-sheet formula list was truncated at the cap.
fn append_formula_annotations(
    out: &mut String,
    sheet_name: &str,
    formulas: &calamine::Range<String>,
) -> bool {
    let Some((start_row, start_column)) = formulas.start() else {
        return false;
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
    truncated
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
        let (txt, _values, _unavailable, _gaps, _formula_only) =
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
        let (txt, _values, _unavailable, _gaps, _formula_only) =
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
        let (txt, values_sheets, _unavailable, gaps, _formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert!(values_sheets, "规范内极限表格应保留值路径: {txt}");
        assert!(txt.contains("## 工作表：Map"), "值路径不受守卫影响");
        assert!(
            !txt.contains("### 工作表公式"),
            "超限公式的注记应整段跳过: {txt}"
        );
        assert_eq!(gaps, 1, "skipped formula annotations must be counted");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("distant.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "distant.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("omitted formulas must warn");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn overspec_row_sheet_is_skipped_not_crashing() {
        // 行号越出 XLSX 规范上限（2^32-1）：calamine 0.39 对整张表
        // fail-closed（"row number overflow"）。抽取器必须安全跳过该表
        // 并继续（warn 日志，见 spreadsheet_text_from_bytes 的 skip 分支
        // "never drop one silently"），绝不 panic——0.38 会尝试物化而
        // 守卫拦截公式路径后值路径仍可用，0.39 起整表跳过是既定语义。
        let bytes = super::super::spreadsheet_structure::overspec_row_fixture();
        // 本分支的抽取器返回 (正文, 有内容表存在, 不可用表数, 注记缺口数)：
        // 越规行号让 calamine 0.39 整表拒读——标题与「值不可用」注记保留
        // （never drop one silently），计数进 unavailable，但整表的真实值不得出现。
        let (txt, values_sheets, unavailable, _gaps, _formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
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
        let (txt, values_sheets, unavailable, _gaps, _formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert!(values_sheets, "Data 表有值，不得触发回退: {txt}");
        assert_eq!(unavailable, 1, "Map 表的值读取溢出必须计数: {txt}");
        assert!(txt.contains("cpu-a | 83.6"), "有值表的内容照常抽出: {txt}");
        assert!(
            txt.contains("(values unavailable: "),
            "溢出表仍以注记宣布: {txt}"
        );

        // 裁决层：混合工作簿按成功返回（保留值内容），但 warning 必须声明
        // 正文不是完整内容，且计数进入文案。
        let verdict =
            super::spreadsheet_ingest_result(Ok((txt.clone(), true, unavailable, 0, 0)), || {
                panic!("值路径成功时绝不允许发起 CSV 回退")
            });
        assert_eq!(verdict.markdown.as_deref(), Some(txt.as_str()));
        let warning = verdict.warning.expect("混合工作簿必须携带不完整 warning");
        assert!(warning.contains("部分工作表的值读取失败"), "{warning}");
        assert!(warning.contains("1 个工作表仅余注记"), "{warning}");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
        assert!(verdict.extraction_incomplete);
    }

    #[test]
    fn complete_spreadsheet_result_is_not_marked_incomplete() {
        let bytes = super::super::spreadsheet_structure::synthetic_xlsx_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("complete.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "complete.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        let markdown = result.markdown.expect("healthy workbook should have text");
        assert!(markdown.contains("### 工作表公式"), "{markdown}");
        assert!(result.warning.is_none(), "{:?}", result.warning);
        assert!(!result.extraction_incomplete);
    }

    #[test]
    fn structure_annotation_truncation_counts_as_gap_and_marks_incomplete() {
        for (bytes, marker) in [
            (
                super::super::spreadsheet_structure::style_truncated_fixture(),
                "填充单元格过多，以上列表已截断",
            ),
            (
                super::super::spreadsheet_structure::merges_truncated_fixture(),
                "合并区域过多，以上列表已截断",
            ),
        ] {
            let (txt, has_values, unavailable, gaps, _formula_only) =
                spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
            assert!(has_values, "值路径必须保留: {txt}");
            assert_eq!(unavailable, 0);
            assert_eq!(
                gaps, 1,
                "truncated structure annotations must count as a gap: {txt}"
            );
            assert!(txt.contains(marker), "{txt}");

            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("truncated.xlsx");
            std::fs::write(&path, &bytes).unwrap();
            let result = super::ingest_spreadsheet(
                &path,
                "truncated.xlsx".into(),
                path.display().to_string(),
                bytes.len() as u64,
                "xlsx",
            );
            assert!(
                result.extraction_incomplete,
                "truncated structure must not be certified complete: {result:?}"
            );
            let warning = result.warning.expect("truncated structure must warn");
            assert!(
                warning.contains("部分公式或结构注记未提取（1 处）"),
                "{warning}"
            );
            assert!(warning.contains("不是文件完整内容"), "{warning}");
        }
    }

    #[test]
    fn nonstandard_layout_workbook_annotations_are_not_gaps() {
        let bytes = super::super::spreadsheet_structure::nonstandard_layout_fixture();
        let (txt, has_values, unavailable, gaps, _formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("custom layout 应能解析");
        assert!(has_values, "{txt}");
        assert_eq!(unavailable, 0);
        assert_eq!(gaps, 0, "有效自定义布局不得产生假缺口: {txt}");
        assert!(txt.contains("### 工作表结构：Base"), "{txt}");
        assert!(txt.contains("fill #00FF00: B1"), "{txt}");
        assert!(txt.contains("合并区域: A1:B1"), "{txt}");
        assert!(txt.contains("### 工作表公式：Base"), "{txt}");
        assert!(txt.contains("B2: =SUM(1)"), "{txt}");

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("custom.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "custom.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(!result.extraction_incomplete, "{result:?}");
        assert!(result.warning.is_none(), "{:?}", result.warning);
    }

    #[test]
    fn formula_only_sheet_formulas_are_extracted_with_companion_values() {
        let bytes = super::super::spreadsheet_structure::formula_only_sheet_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("formula-only fixture 应能解析");
        assert!(has_values, "Data 表有值: {txt}");
        assert_eq!(unavailable, 0);
        assert_eq!(gaps, 0, "公式全部提取后不应有缺口: {txt}");
        assert_eq!(formula_only, 1, "Formulas 表按仅公式表单独计数: {txt}");
        assert!(txt.contains("## 工作表：Data"), "{txt}");
        assert!(txt.contains("host"), "{txt}");
        assert!(
            txt.contains("### 工作表公式：Formulas"),
            "formula-only sheet must still emit formulas: {txt}"
        );
        assert!(txt.contains("A1: =SUM(1)"), "{txt}");
        assert!(txt.contains("B1: =SUM(2)"), "{txt}");
        assert!(
            !txt.contains("## 工作表：Formulas"),
            "空值表不得只输出裸标题: {txt}"
        );
    }

    #[test]
    fn formula_only_workbook_is_flagged_incomplete_with_structured_warning() {
        // 全公式表工作簿（openpyxl 形态：任何工作表都没有缓存 `<v>`）：公式
        // 注记本身已抽进正文，但工作簿不含缓存计算值——不得按「完整内容」
        // 认证，也不得触发 CSV 回退把已抽到的公式替换成首个工作表的有损导出。
        let bytes = super::super::spreadsheet_structure::formula_only_workbook_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("formula-only workbook 应能解析");
        assert!(
            !has_values,
            "no sheet carries cached values, so the values flag stays false: {txt}"
        );
        assert_eq!(unavailable, 0);
        assert_eq!(gaps, 0, "{txt}");
        assert_eq!(formula_only, 1, "{txt}");
        assert!(txt.contains("### 工作表公式：Formulas"), "{txt}");
        assert!(txt.contains("A1: =SUM(1)"), "{txt}");
        assert!(!txt.contains("## 工作表：Formulas"), "{txt}");

        // 裁决层：正文非空 + 无值表 + 仅公式表 > 0 → 精确 warning + 不完整，
        // 内容照常返回（回退闭包 panic：绝不允许发起 CSV 回退）。
        let verdict =
            super::spreadsheet_ingest_result(Ok((txt.clone(), false, 0, 0, formula_only)), || {
                panic!("公式仍已提取，全公式表工作簿绝不允许触发 CSV 回退")
            });
        assert_eq!(verdict.markdown.as_deref(), Some(txt.as_str()));
        assert_eq!(
            verdict.warning.as_deref(),
            Some("公式已提取，但文件不含缓存计算值"),
            "{:?}",
            verdict.warning
        );
        assert!(verdict.extraction_incomplete);

        // 端到端：ingest_spreadsheet 把结构化 warning 写进 IngestResult。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("formula-only.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "formula-only.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        let markdown = result.markdown.expect("公式注记照常交付");
        assert!(markdown.contains("### 工作表公式：Formulas"), "{markdown}");
        assert_eq!(
            result.warning.as_deref(),
            Some("公式已提取，但文件不含缓存计算值"),
            "{:?}",
            result.warning
        );
        assert!(result.extraction_incomplete);
    }

    #[test]
    fn blank_placeholder_sheet_cannot_certify_formula_only_workbook_complete() {
        // Round-45 review P2: pairing the uncached formula sheet with a second
        // sheet holding only a single preserved space in an inline text cell
        // gives calamine a nonempty 1x1 range. Counting a value sheet before
        // trimming away its only cell flipped `has_values` to true and cleared
        // the warning (`extraction_incomplete=false`) even though no stored
        // value rendered. Value sheets must be counted AFTER trimming, while a
        // real-value companion sheet (`mixed_values_and_formula_only_book_
        // stays_complete`) still yields a complete verdict.
        let bytes =
            super::super::spreadsheet_structure::formula_only_workbook_with_blank_sheet_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("blank-companion workbook 应能解析");
        assert!(
            !has_values,
            "a preserved-space-only sheet renders no value, so has_values must stay false: {txt}"
        );
        assert_eq!(unavailable, 0, "{txt}");
        assert_eq!(gaps, 0, "{txt}");
        assert_eq!(formula_only, 1, "{txt}");
        assert!(txt.contains("### 工作表公式：Formulas"), "{txt}");
        assert!(
            !txt.contains("## 工作表：Blank"),
            "a sheet whose only cell trims away must not emit a bare header: {txt}"
        );

        // End-to-end through ingest_spreadsheet (shared by CLI JSON and inline
        // attachment): must keep the formula-only incomplete verdict.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("formula-only-with-blank.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "formula-only-with-blank.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        let markdown = result.markdown.expect("公式注记照常交付");
        assert!(markdown.contains("### 工作表公式：Formulas"), "{markdown}");
        assert!(!markdown.contains("## 工作表：Blank"), "{markdown}");
        assert_eq!(
            result.warning.as_deref(),
            Some("公式已提取，但文件不含缓存计算值"),
            "{:?}",
            result.warning
        );
        assert!(result.extraction_incomplete);

        // Positive control: pairing the same formula-only sheet with a
        // real-value companion sheet renders real values and stays complete.
        let real_companion = super::super::spreadsheet_structure::formula_only_sheet_fixture();
        let (real_txt, real_has_values, real_unavailable, real_gaps, real_formula_only) =
            spreadsheet_text_from_bytes(&real_companion, true)
                .expect("real-value companion workbook 应能解析");
        assert!(real_has_values, "{real_txt}");
        assert_eq!(real_unavailable, 0);
        assert_eq!(real_gaps, 0);
        assert_eq!(real_formula_only, 1);
        assert!(real_txt.contains("## 工作表：Data"), "{real_txt}");
        assert!(real_txt.contains("host"), "{real_txt}");
        let real_path = dir.path().join("formula-only-with-values.xlsx");
        std::fs::write(&real_path, &real_companion).unwrap();
        let real_result = super::ingest_spreadsheet(
            &real_path,
            "formula-only-with-values.xlsx".into(),
            real_path.display().to_string(),
            real_companion.len() as u64,
            "xlsx",
        );
        assert!(!real_result.extraction_incomplete, "{real_result:?}");
        assert_eq!(real_result.warning, None, "{real_result:?}");
    }

    #[test]
    fn mixed_values_and_formula_only_book_stays_complete() {
        // 回归护栏：≥1 个工作表有真实值的混合工作簿维持原裁决——formula-only
        // 工作表的公式注记是可读内容，不把整本拖成「不含缓存计算值」。
        let bytes = super::super::spreadsheet_structure::formula_only_sheet_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("混合工作簿应能解析");
        assert!(has_values, "Data 表有真实值: {txt}");
        assert_eq!(unavailable, 0);
        assert_eq!(gaps, 0);
        assert_eq!(formula_only, 1, "{txt}");

        let verdict =
            super::spreadsheet_ingest_result(Ok((txt.clone(), true, 0, 0, formula_only)), || {
                panic!("值路径成功时绝不允许发起 CSV 回退")
            });
        assert_eq!(verdict.markdown.as_deref(), Some(txt.as_str()));
        assert!(
            verdict.warning.is_none(),
            "混合工作簿不得误报: {:?}",
            verdict.warning
        );
        assert!(!verdict.extraction_incomplete);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mixed-formula-only.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "mixed-formula-only.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(
            !result.extraction_incomplete,
            "混合工作簿保持完整: {result:?}"
        );
        assert!(result.warning.is_none(), "{:?}", result.warning);
    }

    #[test]
    fn duplicate_sheet_names_are_counted_unavailable_and_flag_incomplete() {
        // calamine 对 XLSX 工作表按名字 first-match 解析而 `sheet_names()`
        // 列出全部声明条目：两个同名 `Data` 工作表会让第二张被第一张顶替
        // （同一内容抽两遍、第二张内容永远不出现）还被认证为完整。抽取器
        // 必须 fail-closed：只抽首次出现，其余出现按不可用宣布。
        let bytes = super::super::spreadsheet_structure::duplicate_sheet_names_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("重名工作簿应能解析");
        assert_eq!(unavailable, 1, "第二个同名出现必须计入不可用: {txt}");
        assert!(has_values, "首次出现的 Data 表照常抽取: {txt}");
        assert_eq!(gaps, 0, "{txt}");
        assert_eq!(formula_only, 0, "{txt}");
        assert_eq!(
            txt.matches("first-data-cell").count(),
            1,
            "首次出现的表内容只出现一次: {txt}"
        );
        assert!(
            !txt.contains("second-data-cell"),
            "被顶替的第二张表内容不得出现: {txt}"
        );
        assert!(
            txt.contains("(values unavailable: 工作表重名：Data)"),
            "重名注记必须在场: {txt}"
        );

        // 端到端：现有 unavailable 管线把重名表转成 warning + 不完整。
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("duplicate.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "duplicate.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("重名工作簿必须携带不完整 warning");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn oversized_value_span_skips_values_and_flags_incomplete() {
        // 两颗内联字符串值格张成 1_048_576 行 × 5 列 = 5_242_880 格的外接矩形，
        // 超过值跨度帽（预扫只用几百字节就能探出），worksheet_range 必须在
        // 调用前整段跳过——否则 calamine 会按极值稠密物化一次 GB 级分配。
        let bytes = super::super::spreadsheet_structure::value_span_fixture(1_048_576, 5);
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert_eq!(unavailable, 1, "超限表的值读取必须计数: {txt}");
        assert!(!has_values, "值被整段跳过，不得标记有值: {txt}");
        assert_eq!(gaps, 0, "公式路径独立守卫，无公式即无缺口: {txt}");
        assert_eq!(formula_only, 0, "{txt}");
        assert!(
            txt.contains("(values unavailable: cell span too large)"),
            "超限注记必须在场: {txt}"
        );
        assert!(!txt.contains("tail"), "超限表不得产出任何值: {txt}");

        // 端到端（混合工作簿：值路径成功，不触发 CSV 回退，裁决层只补
        // warning + 不完整）： healthy Data 表 + 超限 Wide 表。
        let mixed =
            super::super::spreadsheet_structure::mixed_healthy_and_oversized_value_span_fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("oversized.xlsx");
        std::fs::write(&path, &mixed).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "oversized.xlsx".into(),
            path.display().to_string(),
            mixed.len() as u64,
            "xlsx",
        );
        assert!(result.markdown.is_some(), "健康表照常交付");
        assert!(result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("超限表必须声明不完整");
        assert!(warning.contains("部分工作表的值读取失败"), "{warning}");
        assert!(warning.contains("1 个工作表仅余注记"), "{warning}");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn value_span_at_cap_boundary_stays_extracted() {
        // 恰好等于值跨度帽（1_048_576 行 × 4 列 = 4_194_304 格）必须照常
        // 抽取——镜像 style_cell_truncation_is_reported_only_past_the_cap 的
        // at-cap / over-cap 边界模式，钉住守卫比较的闭区间语义。
        let bytes = super::super::spreadsheet_structure::value_span_fixture(1_048_576, 4);
        let (txt, has_values, unavailable, _gaps, _formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("at-cap 工作表应能解析");
        assert!(has_values, "恰好等于帽不得触发守卫: {txt}");
        assert_eq!(unavailable, 0, "{txt}");
        assert!(txt.contains("host"), "{txt}");
        assert!(txt.contains("tail"), "{txt}");
        assert!(!txt.contains("cell span too large"), "{txt}");
    }

    #[test]
    fn offset_single_value_sheet_stays_extracted_in_a_mixed_workbook() {
        // Round-6 review P2: the `Offset` sheet holds a single value cell at
        // E1000000; counting the span from the A1 origin gives 1_000_000 rows
        // x 5 cols = 5,000,000 cells, over the 4 MiB cap, so the whole
        // sheet's values get blocked and misread as an incomplete gap whose
        // only survivor is the annotation (the other sheet with values lets
        // that partial result bypass the CSV fallback). Under bounding-box
        // accounting it actually materializes as 1x1: both sheets extract as
        // usual and the result stays complete with no CSV fallback.
        let bytes = super::super::spreadsheet_structure::mixed_a1_and_offset_single_value_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("混合工作簿应能解析");
        assert!(has_values, "两张表都有值: {txt}");
        assert_eq!(unavailable, 0, "远端偏移值格不得触发跨度帽: {txt}");
        assert_eq!(gaps, 0, "{txt}");
        assert_eq!(formula_only, 0, "{txt}");
        assert!(txt.contains("anchor value"), "{txt}");
        assert!(txt.contains("offset value"), "偏移值必须照常抽取: {txt}");
        assert!(!txt.contains("cell span too large"), "{txt}");

        // End to end: complete verdict (no warning, incomplete flag false,
        // no CSV fallback).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("offset.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "offset.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("两张表的值都必须在场");
        assert!(markdown.contains("anchor value"), "{markdown}");
        assert!(markdown.contains("offset value"), "{markdown}");
    }

    #[test]
    fn uncached_formula_cache_v_does_not_block_real_values() {
        // Round-16 review P2: `42` at A1 plus an uncached formula at AZ85000
        // written with an empty `<v></v>` cache. The prescan used to treat
        // any `<v>` as a value cell, inflate the value span to 85_000 x 52
        // cells, trip the 4 MiB value-span cap and skip the sheet's values —
        // the only real value was lost while the formula survived. calamine
        // 0.40's reader returns a 1x1 value range here (an empty numeric
        // cache is `DataRef::Empty`, dropped before `from_sparse`), so the
        // prescan must share that empty-value semantics and the values must
        // be read.
        let bytes =
            super::super::spreadsheet_structure::a1_value_with_distant_uncached_formula_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("workbook should parse");
        assert!(has_values, "A1 carries a real cached value: {txt}");
        assert_eq!(
            unavailable, 0,
            "the empty cache must not trip the value-span cap: {txt}"
        );
        assert_eq!(formula_only, 0, "the sheet has real values: {txt}");
        assert!(txt.contains("42"), "the real value must survive: {txt}");
        assert!(
            txt.contains("### 工作表公式"),
            "the distant formula annotation stays: {txt}"
        );
        assert_eq!(gaps, 0, "{txt}");

        // End to end: complete verdict (no warning, no incomplete flag),
        // both the value and the formula annotation delivered.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("uncached-formula.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "uncached-formula.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("values must be delivered");
        assert!(markdown.contains("42"), "{markdown}");
        assert!(markdown.contains("### 工作表公式"), "{markdown}");
    }

    #[test]
    fn whitespace_bool_cache_formula_does_not_block_real_values() {
        // Round-33 review P2: `42` at A1 plus ISNUMBER(A1) at AZ85000 whose
        // `t="b"` cache holds two spaces. The prescan counted every `<v>`
        // text event as a value, inflated the value span to 85_000 x 52 =
        // 4,420,000 cells, tripped the 4 MiB value-span cap and skipped the
        // sheet's values. Locked calamine 0.40.0 keeps the value range at A1
        // only (`read_bool("  ")` trims to `DataRef::Empty`, dropped before
        // `from_sparse`) and the formula range at AZ85000 only — the prescan
        // must share that semantics and the actual A1 row must survive.
        let bytes =
            super::super::spreadsheet_structure::a1_value_with_distant_whitespace_bool_cache_fixture();
        let (txt, has_values, unavailable, gaps, formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("workbook should parse");
        assert!(has_values, "A1 carries a real cached value: {txt}");
        assert_eq!(
            unavailable, 0,
            "the whitespace-only Boolean cache must not trip the value-span cap: {txt}"
        );
        assert_eq!(formula_only, 0, "the sheet has real values: {txt}");
        assert!(txt.contains("42"), "the real A1 value must survive: {txt}");
        assert!(
            txt.contains("### 工作表公式"),
            "the distant formula annotation stays: {txt}"
        );
        assert_eq!(gaps, 0, "{txt}");

        // End to end: complete verdict (no warning, no incomplete flag),
        // both the A1 value row and the formula annotation delivered.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("whitespace-bool-cache.xlsx");
        std::fs::write(&path, &bytes).unwrap();
        let result = super::ingest_spreadsheet(
            &path,
            "whitespace-bool-cache.xlsx".into(),
            path.display().to_string(),
            bytes.len() as u64,
            "xlsx",
        );
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("the A1 value row must survive");
        assert!(markdown.contains("42"), "{markdown}");
        assert!(markdown.contains("### 工作表公式"), "{markdown}");
    }

    #[test]
    fn missing_formula_span_limit_fails_closed_for_ooxml() {
        let bytes = super::super::spreadsheet_structure::missing_sheet_key_fixture();
        let (txt, has_values, unavailable, gaps, _formula_only) =
            spreadsheet_text_from_bytes(&bytes, true).expect("fixture 应能解析");
        assert!(has_values, "值路径仍可读取: {txt}");
        assert_eq!(unavailable, 0);
        assert!(txt.contains("host"), "{txt}");
        assert!(
            !txt.contains("### 工作表公式"),
            "没有跨度预算时必须跳过 worksheet_formula: {txt}"
        );
        assert_eq!(gaps, 1, "未受守卫保护的公式提取必须计为缺口");
    }

    #[test]
    fn spreadsheet_ingest_result_verdicts() {
        // 全部工作表都有值且无注记缺口：正文即完整内容，warning=None，
        // 显式完整性标志为 true（原契约不变）。
        let verdict = super::spreadsheet_ingest_result(Ok(("body".into(), true, 0, 0, 0)), || {
            panic!("完整成功路径不允许触发回退")
        });
        assert_eq!(verdict.markdown.as_deref(), Some("body"));
        assert!(
            verdict.warning.is_none(),
            "完整内容不得误报 warning: {:?}",
            verdict.warning
        );
        assert!(!verdict.extraction_incomplete);

        let verdict =
            super::spreadsheet_ingest_result(Ok(("partial body".into(), true, 0, 2, 0)), || {
                panic!("value-complete workbook with annotation gaps must not fall back to CSV")
            });
        assert_eq!(verdict.markdown.as_deref(), Some("partial body"));
        let gap_warning = verdict.warning.expect("formula/structure gaps must warn");
        assert!(gap_warning.contains("2 处"), "{gap_warning}");
        assert!(gap_warning.contains("不是文件完整内容"), "{gap_warning}");
        assert!(verdict.extraction_incomplete);

        // calamine 无值路径 → CSV 回退成功：注记照留，warning 必须声明
        // 产物仅含首个工作表（复审 P2 的第二条路径）。
        let verdict = super::spreadsheet_ingest_result(Ok((String::new(), false, 2, 0, 0)), || {
            Ok("host,temp\ncpu-a,83.6".into())
        });
        let markdown = verdict.markdown.expect("回退成功必须有产物");
        assert!(markdown.contains("> 注：表格解析回退到 CSV"), "{markdown}");
        let warning = verdict.warning.expect("CSV 回退产物必须携带不完整 warning");
        assert!(warning.contains("回退 CSV"), "{warning}");
        assert!(warning.contains("仅含首个工作表"), "{warning}");
        assert!(verdict.extraction_incomplete);

        // 回退也失败：诊断注记照留并带原始错误（工作表级原因是用户的证据）。
        let verdict = super::spreadsheet_ingest_result(
            Ok(("(values unavailable: boom)".into(), false, 1, 0, 0)),
            || Err("soffice 不可用".into()),
        );
        assert_eq!(
            verdict.markdown.as_deref(),
            Some("(values unavailable: boom)")
        );
        assert_eq!(verdict.warning.as_deref(), Some("soffice 不可用"));
        assert!(verdict.extraction_incomplete);

        // 两者皆空：markdown=None，warning=原始错误。
        let verdict = super::spreadsheet_ingest_result(Err("calamine 解析失败".into()), || {
            Err("soffice 也不可用".into())
        });
        assert!(verdict.markdown.is_none());
        assert_eq!(verdict.warning.as_deref(), Some("calamine 解析失败"));
        assert!(verdict.extraction_incomplete);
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
        assert!(result.extraction_incomplete);
    }

    #[test]
    fn formula_annotations_fold_control_whitespace() {
        let bytes = super::super::spreadsheet_structure::folded_formula_fixture();
        let (txt, _values, _unavailable, _gaps, _formula_only) =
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
