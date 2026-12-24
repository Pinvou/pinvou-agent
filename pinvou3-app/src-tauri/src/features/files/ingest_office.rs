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
    calamine: Result<(String, bool, usize), String>,
    csv_fallback: impl FnOnce() -> Result<String, String>,
) -> (Option<String>, Option<String>) {
    match calamine {
        Ok((body, true, 0)) if !body.trim().is_empty() => (Some(body), None),
        Ok((body, true, unavailable)) if !body.trim().is_empty() => (
            Some(body),
            Some(format!(
                "部分工作表未进入正文，{unavailable} 个工作表被量程守卫拦下或值读取失败；正文不是文件完整内容"
            )),
        ),
        other => {
            // Clone the original error instead of consuming `other` — the
            // diagnostics arm below still needs the extraction body.
            let fb_err = other.as_ref().err().cloned();
            // round-13 F-36: an explicit guard refusal (including OverBound)
            // must stay observable even when the CSV fallback succeeds. The
            // refusal -> LibreOffice Calc CSV fallback policy itself is kept by
            // design; Calc's independent open-time parsing is the documented
            // residual P3 (calamine never materializes an unguarded range here).
            if let Some(refusal) = &fb_err {
                log::warn!("spreadsheet 解析被拒绝，回退 LibreOffice CSV: {refusal}");
            }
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
/// `pub(super)`：守卫单测（spreadsheet_structure）直接喂敌意 fixture 验证
/// open 前拒绝（round-12 M-C）。
pub(super) fn spreadsheet_text_from_bytes(
    bytes: &[u8],
    preserve_xlsx_structure: bool,
) -> Result<(String, bool, usize), String> {
    // DataType trait 提供 Data::is_empty()（calamine 0.26 是 trait 方法，非固有）。
    use calamine::{Data, DataType, Reader, open_workbook_auto_from_rs};

    // calamine 对 XLSX 公式 Range 按公式格极值做稠密物化（见
    // spreadsheet_structure::MAX_FORMULA_SPAN_CELLS），必须先按内容预扫跨度；
    // XLS 是打开时预构建、网格有界（BIFF 65536×256），守卫返回
    // NotApplicable 直接放行（见 FormulaSpanLimits 的适用性区分）。
    // round-12 M-C：预扫必须在 open **之前**——ODS 的物化就发生在 open
    // 内部（Ods::new 全表预构建，get_range 按 row-repeat × 非空包围盒展开
    // 到 MAX_CELLS=1e8），per-sheet 量程门无效，超界的 ODS 在 open 前整
    // 文件拒绝（响亮拒绝，绝不静默截断）。round-13：OverBound 的判定面
    // 扩到全部 zip 形（content.xml 预扫不再依赖根 rels、声明尺寸门、
    // 工作表声明数帽），并覆盖 Xlsx 根 rels/workbook/rels 的读取、32 MiB 帽
    // 或 XML/属性解析失败（fail-closed OverBound），错误文案同步去 ODS 专名化。
    let formula_span_limits = super::spreadsheet_structure::xlsx_formula_span_limits(bytes);
    if matches!(
        formula_span_limits,
        super::spreadsheet_structure::FormulaSpanLimits::OverBound
    ) {
        return Err("表格内容跨度超过值量程策略，已拒绝解析（内容物化成本超限）".to_string());
    }

    let mut wb = open_workbook_auto_from_rs(std::io::Cursor::new(bytes))
        .map_err(|e| format!("calamine 解析失败: {e}"))?;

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

    // 预开守卫已拒绝 OverBound（ODS open 物化、声明尺寸炸弹、Xlsx 元数据
    // 无法验证等）。open 成功后按 **实际打开的** `Sheets` 变体收口门控，彻底
    // 消除「守卫判非 Xlsx 但 calamine 打开 Xlsx」的格式分流残余：
    // - Xlsx：值与公式都要求 `Limits(Some)` 且该表跨度在策略帽内；`NotApplicable`
    //   或 `Limits(None)` 一律不允许在 Xlsx 上运行未守卫的 range/formula。
    // - Xlsb：二进制 BIFF12 工作表无法廉价预扫 XML 跨度——值路径保留 PR 原有
    //   披露残差（calamine `MAX_CELLS` 1e8 上限 + F-35 声明尺寸帽），公式路径
    //   维持 PR 的 fail-closed 跳过。F-36：Xlsb 超帽值表无 XML 预扫故无逐表跳过，
    //   若整文件被 OverBound 拒绝仍按 F-36 走 `csv_fallback()`（Calc 解析残差 P3）。
    // - Ods / Xls：值与公式范围均在 open 时预建（ODS 的 open 物化上界已被上方
    //   `content.xml` OverBound 预扫与 F-35 尺寸帽约束；XLS 为 65536×256 BIFF 网格），
    //   直接放行逐表提取。
    let is_xlsx_reader = matches!(wb, calamine::Sheets::Xlsx(_));
    let is_xlsb_reader = matches!(wb, calamine::Sheets::Xlsb(_));

    let mut out = String::new();
    let mut values_sheets = 0usize;
    let mut unavailable_sheets = 0usize;
    let names: Vec<String> = wb.sheet_names().clone();
    for name in names {
        // round-12 M-B：值路径与公式路径同一 DoS 类——`worksheet_range`
        // 把走查的每个 `<c>` 推进 sparse 并按包围盒稠密物化，此前完全没有
        // 量程：两个对角值格即可触发 ~99.6M 格（~3GB DataRef + ~4GB
        // Range 转换，<1KB 敌意文件可达）。超限表响亮跳过（与公式的
        // fail-closed 同向：该表值降级，其余表与 XLS/ODS 不受影响；
        // Xlsb 形仍由 calamine 自身 1e8 上限兜底——见
        // values_extraction_allowed 的披露）。「响亮」与 Err 分支同一契约：
        // 计入不可用表数并留表头与注记（never drop one silently），守卫
        // 重设计后超规行/超帽表在此分支缺席（unknown-span），不得静默。
        let values_allowed = if is_xlsx_reader {
            matches!(
                formula_span_limits,
                super::spreadsheet_structure::FormulaSpanLimits::Limits(Some(_))
            ) && super::spreadsheet_structure::values_extraction_allowed(
                &formula_span_limits,
                &name,
            )
        } else {
            // Xlsb（披露的二进制残差）与 Ods/Xls（open 时已预建有界范围）均放行值。
            true
        };
        if !values_allowed {
            log::warn!("spreadsheet sheet {name} skipped: cells span over the values policy cap");
            // 守卫拦下的表同样计数进 partial 信号：该表没有进入值正文，
            // 消费者不得把产物当完整内容（复审 workbook-completeness P2
            // 对量程类的延伸——仅 log 不计数时，混合工作簿会伪装完整）。
            unavailable_sheets += 1;
            out.push_str("## 工作表：");
            out.push_str(&name);
            out.push('\n');
            out.push_str("(values unavailable: cells span over the values policy cap)\n\n");
            continue;
        }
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
        // Fail-closed: on Xlsx only `Limits(Some)` with a computed per-sheet
        // formula span within policy may run `worksheet_formula`. Xlsb formulas
        // stay blocked (no XML span pre-scan); Ods/Xls formula ranges were
        // prebuilt at open (ODS bounded pre-open by the content.xml prescan).
        let formula_allowed = if is_xlsx_reader {
            matches!(
                formula_span_limits,
                super::spreadsheet_structure::FormulaSpanLimits::Limits(Some(_))
            ) && super::spreadsheet_structure::formula_extraction_allowed(
                &formula_span_limits,
                &name,
            )
        } else {
            !is_xlsb_reader
        };
        if formula_allowed {
            match wb.worksheet_formula(&name) {
                Ok(formulas) => append_formula_annotations(&mut out, &name, &formulas),
                Err(error) => log::warn!("spreadsheet formula extraction failed: {error}"),
            }
        } else {
            log::warn!(
                "spreadsheet formula extraction skipped for sheet {name}: formula cell span exceeds limit or could not be computed"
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
    Ok((out, values_sheets > 0, unavailable_sheets))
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
        let (txt, _values, _unavailable) =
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
        let (txt, _values, _unavailable) =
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
    fn distant_formula_span_sheet_degrades_whole_sheet() {
        // 守卫缺席时，calamine 0.39 起（现锁 0.40）会按该 fixture 的极值跨度做一次约
        // 2.4 GB 的稠密分配（越过其 1e8 格上限则为干净错误）。round-12
        // M-B 后值路径与公式路径同受量程策略约束——该表的极值 bbox 对
        // `worksheet_range` 同样是 ~99.6M 格的稠密物化（<1KB 敌意文件
        // 可达 ~3GB DataRef + ~4GB Range 转换），因此值与公式注记一同
        // 响亮降级：整表跳过，其余表不受影响，绝不静默。
        let bytes = super::super::spreadsheet_structure::distant_formula_fixture();
        let (txt, values_sheets, _unavailable) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert!(
            txt.contains("## 工作表：Map")
                && txt.contains("(values unavailable: cells span over the values policy cap)"),
            "超限量程的表整表降级但照常宣布（值与公式同弃，never drop one silently）: {txt}"
        );
        assert!(!values_sheets, "整表降级后不应报告值工作表: {txt}");
        assert!(
            !txt.contains("### 工作表公式"),
            "超限公式的注记应整段跳过: {txt}"
        );
    }

    #[test]
    fn overspec_row_sheet_is_skipped_not_crashing() {
        // 行号越出 XLSX 规范上限（2^32-1）：round-12 M-B 起量程预扫描先于
        // calamine 读取——Map 的行号超出可计量程（unknown-span），按值策略
        // 上限拒绝处理——值与公式路径同弃（整表降级，与 distant_formula_span
        // 姊妹测试同一语义）；calamine 0.40 的 "row number overflow"
        // fail-closed 退居第二道防线。抽取器绝不 panic，也绝不产出越规表的部分值。
        let bytes = super::super::spreadsheet_structure::overspec_row_fixture();
        // 本分支的抽取器返回 (正文, 有值表存在, 不可用表数)：守卫在读取前
        // 拦下该表时将其计入 unavailable（驱动 partial warning），并保留表头与
        // 专属「值不可用」注记（never drop one silently），与 Err 分支同一契约。
        let (txt, values_sheets, unavailable) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert_eq!(
            unavailable, 1,
            "守卫在读取前拦下，partial 信号必须覆盖该表: {txt}"
        );
        assert!(!values_sheets, "整表降级后不应报告值工作表: {txt}");
        assert!(
            txt.contains("## 工作表：Map"),
            "守卫拦下的表与 Err 分支同一契约：表头保留（never drop one silently）: {txt}"
        );
        assert!(
            txt.contains("(values unavailable: cells span over the values policy cap)"),
            "量程拦截必须以专属原因注记宣布: {txt}"
        );
        assert!(!txt.contains("SUM(1)"), "越规表不得产出任何公式值: {txt}");
    }

    #[test]
    fn mixed_values_and_overflow_sheet_is_flagged_incomplete() {
        // 复审 workbook-completeness P2：一个工作表读出值、另一个工作表仅余
        // 值不可用注记——「有值」成功路径必须与「完整」分开携带，否则附件
        // 消费者会把部分证据当完整内容（另一 sheet 的注记可能落在预览窗口外）。
        let bytes = super::super::spreadsheet_structure::mixed_values_and_overflow_fixture();
        let (txt, values_sheets, unavailable) =
            spreadsheet_text_from_bytes(&bytes, true).expect("ingest 应安全完成");
        assert!(values_sheets, "Data 表有值，不得触发回退: {txt}");
        assert_eq!(unavailable, 1, "Map 表的值读取溢出必须计数: {txt}");
        assert!(txt.contains("cpu-a | 83.6"), "有值表的内容照常抽出: {txt}");
        assert!(
            txt.contains("## 工作表：Map")
                && txt.contains("(values unavailable: cells span over the values policy cap)"),
            "Map 表由量程守卫拦下：表头与专属原因注记照常宣布（同一契约）: {txt}"
        );

        // 裁决层：混合工作簿按成功返回（保留值内容），但 warning 必须声明
        // 正文不是完整内容，且计数进入文案。
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Ok((txt.clone(), true, unavailable)), || {
                panic!("值路径成功时绝不允许发起 CSV 回退")
            });
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        let warning = warning.expect("混合工作簿必须携带不完整 warning");
        assert!(warning.contains("部分工作表未进入正文"), "{warning}");
        assert!(warning.contains("1 个工作表"), "{warning}");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn spreadsheet_ingest_result_verdicts() {
        // 全部工作表都有值：正文即完整内容，warning=None（原契约不变）。
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Ok(("body".into(), true, 0)), || {
                panic!("完整成功路径不允许触发回退")
            });
        assert_eq!(markdown.as_deref(), Some("body"));
        assert!(warning.is_none(), "完整内容不得误报 warning: {warning:?}");

        // calamine 无值路径 → CSV 回退成功：注记照留，warning 必须声明
        // 产物仅含首个工作表（复审 P2 的第二条路径）。
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Ok((String::new(), false, 2)), || {
                Ok("host,temp\ncpu-a,83.6".into())
            });
        let markdown = markdown.expect("回退成功必须有产物");
        assert!(markdown.contains("> 注：表格解析回退到 CSV"), "{markdown}");
        let warning = warning.expect("CSV 回退产物必须携带不完整 warning");
        assert!(warning.contains("回退 CSV"), "{warning}");
        assert!(warning.contains("仅含首个工作表"), "{warning}");

        // 回退也失败：诊断注记照留并带原始错误（工作表级原因是用户的证据）。
        let (markdown, warning) = super::spreadsheet_ingest_result(
            Ok(("(values unavailable: boom)".into(), false, 1)),
            || Err("soffice 不可用".into()),
        );
        assert_eq!(markdown.as_deref(), Some("(values unavailable: boom)"));
        assert_eq!(warning.as_deref(), Some("soffice 不可用"));

        // 两者皆空：markdown=None，warning=原始错误。
        let (markdown, warning) =
            super::spreadsheet_ingest_result(Err("calamine 解析失败".into()), || {
                Err("soffice 也不可用".into())
            });
        assert!(markdown.is_none());
        assert_eq!(warning.as_deref(), Some("calamine 解析失败"));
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
    }

    #[test]
    fn formula_annotations_fold_control_whitespace() {
        let bytes = super::super::spreadsheet_structure::folded_formula_fixture();
        let (txt, _values, _unavailable) =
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
