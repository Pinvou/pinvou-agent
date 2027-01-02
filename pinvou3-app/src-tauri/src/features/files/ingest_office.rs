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

use super::AnnotationOmissionScope;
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
    // Verdict contract over `(body, has_content, unavailable_sheet_count)`:
    // the calamine extraction is a success when its body holds real content —
    // RENDERED stored cell values OR EMITTED formula notes (round-35 review
    // P2: a sheet that merely owns a non-empty value range renders no
    // evidence and must not count). Formula notes count as extracted
    // content, not diagnostic residue. The CSV fallback runs only
    // when there are neither values nor formula content: a body of pure
    // diagnostic annotations must keep fallback eligibility, otherwise no
    // fallback would ever happen and attachment consumers would render it as
    // "complete content" (round-20 review P2). When the fallback also fails,
    // non-empty diagnostics still surface as markdown with the original
    // error as the warning — they are sheet-level evidence, not complete
    // values. Mixed workbooks (some sheets with values, some unavailable)
    // succeed but must carry the incompleteness warning (review P2: another
    // sheet's annotations can fall outside the attachment preview window, so
    // the structured signal must reach both the inline and persisted
    // consumers). When the fallback SUCCEEDS, the already-extracted
    // structure notes (fill locations and merged ranges) are carried into
    // the returned body after the CSV content: the rebuilt CSV cannot
    // represent those facts, and discarding them with the diagnostic-only
    // body would erase the only substantive content the extraction produced
    // (round-39 review P2). A PARTIAL structure pass keeps disclosing: the
    // structure-completeness flag rides through conversion and the rebuilt
    // body gains an annotation-specific omission notice in its opening block,
    // attested by the returned scope (round-40 review P2).
    let (markdown, warning, scope) =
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
        annotation_omission_scope: scope,
    }
}

/// Spreadsheet ingest verdict over `(body, has_values, unavailable_sheet_count,
/// annotation_omission_scope, rendered_structure_notes,
/// structure_notes_incomplete)`. The scope is the producer's own attestation
/// (round-6 review): consumers must select their completeness wording from it
/// instead of string-matching the markdown — the disclosure note can be
/// quoted by any document, and only the producer knows whether stored cell
/// values exist at all (formula-only workbooks render no values). The fifth
/// element is the structure pass's rendered fill/merge block, which the body
/// already embeds as its tail; the verdict layer re-uses it when a
/// diagnostic-only body loses the CSV fallback (round-39 review P2): a
/// successful conversion must not discard the already-extracted fill/merge
/// facts, so they are appended after the CSV content. The sixth element
/// repeats the structure pass's incompleteness flag so the verdict layer can
/// keep disclosing partial fill/merge annotations in the rebuilt body — the
/// first-sheet CSV note does not describe omissions INSIDE a sheet (round-40
/// review P2).
fn spreadsheet_ingest_result(
    calamine: Result<
        (
            String,
            bool,
            usize,
            AnnotationOmissionScope,
            Option<String>,
            bool,
        ),
        String,
    >,
    csv_fallback: impl FnOnce() -> Result<String, String>,
) -> (Option<String>, Option<String>, AnnotationOmissionScope) {
    match calamine {
        Ok((body, true, 0, scope, _structure, _structure_incomplete))
            if !body.trim().is_empty() =>
        {
            (Some(body), None, scope)
        }
        Ok((body, true, unavailable, scope, _structure, _structure_incomplete))
            if !body.trim().is_empty() =>
        {
            (
                Some(body),
                Some(format!(
                    "部分工作表的值读取失败，{unavailable} 个工作表仅余注记；正文不是文件完整内容"
                )),
                scope,
            )
        }
        other => {
            // Clone the original error instead of consuming `other` — the
            // diagnostics arm below still needs the extraction body.
            let fb_err = other.as_ref().err().cloned();
            // Same for the already-extracted structure notes (round-39 review
            // P2): a diagnostic-only body keeps fallback eligibility, but a
            // SUCCESSFUL conversion must carry these notes into the returned
            // body — they are the only substantive content the extraction
            // produced, and the rebuilt CSV cannot represent fill/merge
            // facts.
            let carried_structure = other
                .as_ref()
                .ok()
                .and_then(|(_, _, _, _, notes, _)| notes.clone());
            // And the structure pass's own incompleteness flag (round-40
            // review P2): the notes alone cannot say whether tail
            // annotations were omitted past the style/sheet caps.
            let carried_structure_incomplete = other
                .as_ref()
                .ok()
                .map(|&(_, _, _, _, _, incomplete)| incomplete)
                .unwrap_or(false);
            match csv_fallback() {
                Ok(content) => {
                    // Round-40 review P3: the first-sheet limitation qualifies
                    // the CSV VALUES; the appended structure notes cover the
                    // readable sheets — say so instead of one blanket
                    // "first sheet only" sentence.
                    let mut body = String::from(
                        "> 注：表格解析回退到 CSV，正文表格值仅含首个工作表；文末结构注记（若有）覆盖可读取的工作表。\n",
                    );
                    // Round-40 review P2: a truncated or failed structure pass
                    // must keep its disclosure through conversion — the CSV
                    // reader would otherwise see the retained A1 fill with no
                    // hint that C2's fill was omitted. The notice travels in
                    // the opening block, and the scope attests it (round-6
                    // producer contract) alongside the CSV's stored values.
                    if carried_structure_incomplete {
                        body.push_str(
                            if carried_structure
                                .as_deref()
                                .is_some_and(|notes| !notes.trim().is_empty())
                            {
                                "> 注：工作表结构注记（填充与合并区域）未全部提取，文末列表可能缺少部分单元格的填充信息。\n"
                            } else {
                                "> 注：工作表结构注记（填充与合并区域）未能提取。\n"
                            },
                        );
                    }
                    body.push('\n');
                    body.push_str(&content);
                    if let Some(notes) = carried_structure.filter(|notes| !notes.trim().is_empty())
                    {
                        body.push_str("\n\n");
                        body.push_str(&notes);
                    }
                    (
                        Some(body),
                        // The fallback output is only a first-worksheet export and may not
                        // include every sheet — the notes in the body are not enough for
                        // attachment consumers to withdraw the "complete content" claim.
                        Some(
                            "表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容".into(),
                        ),
                        // The scope attests the disclosure note the rebuilt
                        // body actually carries: an incomplete structure pass
                        // keeps one, and the CSV export renders stored values,
                        // so the values-with-omitted-annotations quadrant
                        // applies; a complete structure pass leaves the body
                        // disclosure-free and the scope resets (round-39
                        // behavior preserved).
                        if carried_structure_incomplete {
                            AnnotationOmissionScope::ValuesWithOmittedAnnotations
                        } else {
                            AnnotationOmissionScope::None
                        },
                    )
                }
                Err(e) => match other {
                    Ok((diagnostics, _, _, scope, _structure, _))
                        if !diagnostics.trim().is_empty() =>
                    {
                        (Some(diagnostics), Some(fb_err.unwrap_or(e)), scope)
                    }
                    _ => (
                        None,
                        Some(fb_err.unwrap_or(e)),
                        AnnotationOmissionScope::None,
                    ),
                },
            }
        }
    }
}

/// calamine 读电子表格全部工作表 → 逐行文本。每个工作表加 `## 工作表：名` 小标题，
/// 每行用 ` | ` 连接非空尾部单元格（去掉行尾连续空单元格），整行空则跳过。
/// 单元格内换行折成空格，避免破坏「一行 = 一条记录」的语义（利于切块/检索）。
/// For the returned tuple see [`spreadsheet_text_from_bytes_impl`].
fn spreadsheet_all_sheets_text(
    path: &Path,
) -> Result<
    (
        String,
        bool,
        usize,
        AnnotationOmissionScope,
        Option<String>,
        bool,
    ),
    String,
> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {e}"))?;
    spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
}

/// Test convenience wrapper keeping the historical 3-tuple shape: tests that
/// assert on the extraction body rarely care about the producer scope or the
/// separately carried structure notes; both flow through
/// [`spreadsheet_all_sheets_text`] into [`IngestResult`].
#[cfg(test)]
fn spreadsheet_text_from_bytes(bytes: &[u8]) -> Result<(String, bool, usize), String> {
    spreadsheet_text_from_bytes_impl(bytes, &FormulaScanBudget::new()).map(
        |(body, has_content, unavailable, _scope, _structure, _structure_incomplete)| {
            (body, has_content, unavailable)
        },
    )
}

/// Test-only entry running the extraction core with explicit scan budgets and
/// returning how many scans actually began streaming, so mechanism tests can
/// assert that budgeted skips really happen (round-2 P2-2).
#[cfg(test)]
fn spreadsheet_text_from_bytes_with_budget(
    bytes: &[u8],
    scan_budget: &FormulaScanBudget,
) -> (
    Result<
        (
            String,
            bool,
            usize,
            AnnotationOmissionScope,
            Option<String>,
            bool,
        ),
        String,
    >,
    usize,
) {
    let result = spreadsheet_text_from_bytes_impl(bytes, scan_budget);
    (result, scan_budget.started_scans.get())
}

/// Extraction core (takes bytes so unit tests can feed fixtures). Returns
/// `(body, whether at least one sheet has content, count of sheets with
/// unavailable-value annotations, producer scope attestation, rendered
/// structure notes, whether the structure notes are incomplete)`: bool =
/// fallback eligibility. The evidence is what actually reached the body — a
/// rendered stored-cell value row or an emitted formula note — never a sheet
/// merely owning a non-empty value range (round-35 review P2: a preserved
/// space owns a range, renders nothing, and must keep fallback eligibility
/// when the guarded scan skips the formula notes). Diagnostic annotations
/// alone do not count as "content"; but for sheets containing only uncached
/// formulas, their emitted formula notes are the actual extracted content
/// and count as returnable content, including entries emitted before a
/// truncation; usize = the mixed-workbook "has values but incomplete" signal
/// (the workbook-completeness P2 re-review required carrying it separately
/// from "has values", so attachment consumers cannot treat partial evidence
/// as complete content); scope = the content-scope attestation (round-6
/// review: consumers pick their wording from it and must not infer it back
/// from the markdown text). It attests both whether the omission disclosure
/// note is present and whether the body rendered stored cell values
/// (round-16 review P2) — evidenced by rendered rows, so a whitespace-only
/// cell that trims away to nothing never restores a values attestation, and
/// a complete under-cap formula scan over an empty value range attests
/// [`AnnotationOmissionScope::CompleteWithoutStoredValues`]. The final
/// element repeats the structure pass's rendered fill/merge block verbatim
/// (the body's tail) so the verdict layer can carry it into a successful CSV
/// fallback body instead of discarding it with the diagnostic-only body
/// (round-39 review P2); `None` when the structure pass produced no notes.
/// The final flag repeats the structure pass's `incomplete` attestation so
/// the verdict layer can re-disclose partial fill/merge annotations in a
/// rebuilt CSV fallback body, where the original disclosure note no longer
/// travels (round-40 review P2).
fn spreadsheet_text_from_bytes_impl(
    bytes: &[u8],
    scan_budget: &FormulaScanBudget,
) -> Result<
    (
        String,
        bool,
        usize,
        AnnotationOmissionScope,
        Option<String>,
        bool,
    ),
    String,
> {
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
    // Whether any stored cell value actually rendered into the body (a row
    // with at least one non-blank cell after trimming). This — not "a sheet
    // owned a non-empty value range" — is both the scope attestation's
    // evidence (round-16 P2) and half of the content verdict (round-35 P2):
    // a whitespace-only cell owns a range and renders nothing, while
    // formula-only sheets own empty ranges.
    let mut stored_values_rendered = false;
    // Sheets whose formula notes were actually EMITTED into the body, from
    // either the empty-range branch or the value-range branch. Together with
    // `stored_values_rendered` this decides the content verdict (round-35
    // review P2): a non-empty value range alone renders no evidence.
    let mut formula_content_sheets = 0usize;
    let mut unavailable_sheets = 0usize;
    let mut annotations_incomplete = false;
    // The structure pass runs before the sheet loop so the empty-range branch
    // can consult per-sheet cell visibility: a sheetData with no `<c>`
    // elements cannot contain formulas, so its second (scan) stream is
    // skipped entirely instead of being budget-starved only after the fact.
    let mut structure_incomplete = false;
    let structure = if is_xlsx {
        match super::spreadsheet_structure::xlsx_structure_annotations(bytes) {
            Ok(annotations) => {
                structure_incomplete = annotations.incomplete;
                Some(annotations)
            }
            Err(error) => {
                structure_incomplete = true;
                log::warn!("XLSX structure extraction failed: {error}");
                None
            }
        }
    } else {
        None
    };
    let sheets_with_cells = structure
        .as_ref()
        .map(|structure| &structure.sheets_with_cells);
    let names: Vec<String> = wb.sheet_names().clone();
    for name in names {
        let range = match wb.worksheet_range(&name) {
            Ok(r) => r,
            Err(error) => {
                log::warn!("spreadsheet sheet {name} skipped: {error}");
                unavailable_sheets += 1;
                out.push_str("## 工作表：");
                out.push_str(&super::spreadsheet_structure::flatten_text(&name));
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
                // Cell visibility from the structure pass: a missing map
                // (global structure failure) or a missing entry (per-sheet
                // parse failure, non-worksheet part) means "unknown" and keeps
                // scanning — residual junk-stream exposure is one extra full
                // pass bounded by the per-sheet budget, already disclosed by
                // the omission note on breach. A parsed sheet with zero `<c>`
                // elements is provably formula-free, so the whole scan pass is
                // skipped (round-2 P2-1b: a junk `<sheetData>` would otherwise
                // stream twice with zero budget ticks).
                let seen_cells = sheets_with_cells
                    .and_then(|sheets| sheets.get(&name))
                    .copied();
                if seen_cells.unwrap_or(true) {
                    let mut formula_notes = String::new();
                    let (complete, written) =
                        append_guarded_formulas(&mut wb, &name, &mut formula_notes, scan_budget);
                    if !complete {
                        annotations_incomplete = true;
                    }
                    if written > 0 {
                        out.push_str("## 工作表：");
                        out.push_str(&super::spreadsheet_structure::flatten_text(&name));
                        out.push_str("\n\n");
                        out.push_str(&formula_notes);
                        formula_content_sheets += 1;
                    }
                }
            }
            continue;
        }
        // A non-empty value range is not itself evidence of content: only a
        // rendered row below (or an emitted formula note) decides the
        // verdict, so this branch no longer bumps a "values sheet" counter
        // (round-35 review P2).
        out.push_str("## 工作表：");
        out.push_str(&super::spreadsheet_structure::flatten_text(&name));
        out.push('\n');
        for row in range.rows() {
            let cells: Vec<String> = row.iter().map(&cell).collect();
            let last = match cells.iter().rposition(|c| !c.is_empty()) {
                Some(i) => {
                    stored_values_rendered = true;
                    i
                }
                None => continue,
            };
            out.push_str(&cells[..=last].join(" | "));
            out.push('\n');
        }
        out.push('\n');
        // Formula notes join the value rows directly; count the sheet as
        // formula-content only when at least one entry was emitted, so an
        // over-cap skip here cannot mask a value-less diagnostic body.
        let (complete, written) = append_guarded_formulas(&mut wb, &name, &mut out, scan_budget);
        if !complete {
            annotations_incomplete = true;
        }
        if written > 0 {
            formula_content_sheets += 1;
        }
    }
    if let Some(annotations) = &structure {
        if let Some(rendered) = &annotations.rendered {
            out.push_str(rendered);
        }
    }
    // Keep the rendered structure block around for the verdict layer
    // (round-39 review P2): the block is already embedded in `out` above, but
    // a diagnostic-only body keeps fallback eligibility — and a SUCCESSFUL
    // CSV conversion must not discard the already-extracted fill/merge facts
    // with the rest of that body, so the block is carried separately and
    // appended after the CSV content.
    let structure_notes = structure.and_then(|annotations| annotations.rendered);
    annotations_incomplete |= structure_incomplete;
    // Disclose formula/structure note omissions inline in the markdown itself:
    // assistant inline prompts, staged large files, and Codex ACP all embed
    // markdown, while `warning` stays reserved for value-level incompleteness so
    // complete cell values are not mislabeled as unusable diagnostic residue.
    if annotations_incomplete {
        out.insert_str(0, FORMULA_STRUCTURE_OMISSION_NOTE);
    }
    // Producer-attested scope (round-6 review): the disclosure exists exactly
    // when the note above is inserted, and only the producer knows whether
    // the body holds stored cell values at all. The values evidence is
    // RENDERED rows, not sheets that owned a non-empty value range: a
    // whitespace-only cell makes the range non-empty yet trims away to no
    // rendered value (round-16 P2 route b), and a complete under-cap formula
    // scan over an empty value range is a complete extraction without any
    // stored values at all (route a) — neither may attest stored values.
    let scope = match (annotations_incomplete, stored_values_rendered) {
        (false, true) => AnnotationOmissionScope::None,
        (true, true) => AnnotationOmissionScope::ValuesWithOmittedAnnotations,
        (true, false) => AnnotationOmissionScope::AnnotationsOnly,
        // Sheet-read failures (unavailable_sheets) mean the extraction is not
        // complete either; the failure warning, not this scope, describes
        // that diagnostics body, so keep the conservative no-claim default.
        (false, false) if unavailable_sheets == 0 => {
            AnnotationOmissionScope::CompleteWithoutStoredValues
        }
        (false, false) => AnnotationOmissionScope::None,
    };
    Ok((
        out,
        stored_values_rendered || formula_content_sheets > 0,
        unavailable_sheets,
        scope,
        structure_notes,
        structure_incomplete,
    ))
}

const FORMULA_STRUCTURE_OMISSION_NOTE: &str =
    "> 注：工作表公式或结构注记未全部提取（单元格数值不受影响）。\n\n";

/// Test-only fixture shared with sibling modules (assistant attachment
/// construction tests, round-6 P2): a single-sheet XLSX workbook holding
/// `rows` uncached formula cells without cached `<v>` results (openpyxl
/// output shape). With `rows` above [`MAX_FORMULAS_PER_SHEET`] the rendered
/// formula note list truncates, the extraction discloses the annotation-
/// omission note, and the body carries zero stored cell values — the exact
/// case where a "complete values" claim would be unsupported.
#[cfg(test)]
pub(crate) fn uncached_formula_only_workbook_bytes(rows: usize) -> Vec<u8> {
    let rows_xml: String = (1..=rows)
        .map(|n| format!(r#"<row r="{n}"><c r="A{n}"><f>SUM({n})</f></c></row>"#))
        .collect();
    let worksheet = format!(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:A1"/><sheetData>{rows_xml}</sheetData></worksheet>"#
    );
    super::spreadsheet_structure::single_sheet_workbook_fixture(&worksheet)
}

/// Shared body of the round-16 fixtures below: `rows` uncached formula cells
/// in column A (same openpyxl shape as
/// [`uncached_formula_only_workbook_bytes`]) plus one extra cell at B1 whose
/// XML the caller picks.
#[cfg(test)]
fn uncached_formulas_plus_b1_cell_workbook_bytes(rows: usize, b1_cell_xml: &str) -> Vec<u8> {
    let mut rows_xml = format!(r#"<row r="1"><c r="A1"><f>SUM(1)</f></c>{b1_cell_xml}</row>"#);
    for n in 2..=rows {
        rows_xml.push_str(&format!(
            r#"<row r="{n}"><c r="A{n}"><f>SUM({n})</f></c></row>"#
        ));
    }
    let worksheet = format!(
        r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><dimension ref="A1:B1"/><sheetData>{rows_xml}</sheetData></worksheet>"#
    );
    super::spreadsheet_structure::single_sheet_workbook_fixture(&worksheet)
}

/// Round-16 P2 route-b fixture: the formula-only workbook plus ONE
/// whitespace-only inline string at B1. The value range becomes non-empty
/// (the sheet row exists), but the renderer trims the only value it holds
/// away, so the body still renders zero stored cell values.
#[cfg(test)]
pub(crate) fn uncached_formulas_plus_whitespace_value_workbook_bytes(rows: usize) -> Vec<u8> {
    uncached_formulas_plus_b1_cell_workbook_bytes(
        rows,
        r#"<c r="B1" t="inlineStr"><is><t> </t></is></c>"#,
    )
}

/// Round-16 companion fixture: the formula-only workbook plus a REAL stored
/// value at B1. That value renders as its own body line ("42"; the value
/// range starts at B1 because A1 carries no cached result), so the body does
/// contain stored cell values and the values-scoped attestation must stay
/// available.
#[cfg(test)]
pub(crate) fn uncached_formulas_plus_cached_value_workbook_bytes(rows: usize) -> Vec<u8> {
    uncached_formulas_plus_b1_cell_workbook_bytes(rows, r#"<c r="B1"><v>42</v></c>"#)
}

/// Wall-clock budget for one streaming formula scan. Calamine's
/// `next_formula` calls `array_formula_at`, which retains/scans the active
/// array ranges on every non-formula cell; an array-formula-heavy sheet can
/// therefore be quadratic inside calamine. Guarding the scan with a wall-clock
/// budget fails closed with the omission note instead of stalling a blocking
/// ingest worker for minutes.
const MAX_FORMULA_SCAN_SECONDS: u64 = 10;

/// Wall-clock budget shared across ALL of a workbook's streaming formula
/// scans. A hostile workbook with many individually-cheap sheets must not
/// multiply the per-sheet budget by sheet count inside one blocking, timeout-
/// less ingest (round-2 P2-1a). The deadline is checked before each sheet's
/// scan starts; on breach that sheet and all remaining ones skip the scan and
/// the omission note is disclosed via the existing incomplete-annotation path.
const MAX_FORMULA_SCAN_WORKBOOK_SECONDS: u64 = 60;

/// Shared workbook-level scan budget state threaded through the XLSX/XLSB
/// scan call sites. The workbook clock is stamped lazily at the first sheet's
/// scan entry ("started before the first sheet's scan"), so value passes do
/// not consume the scan budget and one clock bounds the whole workbook.
struct FormulaScanBudget {
    started: std::cell::OnceCell<std::time::Instant>,
    per_sheet: std::time::Duration,
    workbook: std::time::Duration,
    /// cfg(test) counter of scans that passed the entry gates and began
    /// streaming. Per-ingest rather than process-global: parallel test
    /// execution would race on a static counter, while mechanism tests still
    /// get to assert that budgeted skips really happen.
    #[cfg(test)]
    started_scans: std::cell::Cell<usize>,
}

impl FormulaScanBudget {
    fn new() -> Self {
        Self {
            started: std::cell::OnceCell::new(),
            per_sheet: std::time::Duration::from_secs(MAX_FORMULA_SCAN_SECONDS),
            workbook: std::time::Duration::from_secs(MAX_FORMULA_SCAN_WORKBOOK_SECONDS),
            #[cfg(test)]
            started_scans: std::cell::Cell::new(0),
        }
    }

    /// Test injection point replacing the production consts (round-2 P2-2
    /// mechanism pin); production always reads the consts via [`Self::new`].
    #[cfg(test)]
    fn for_test(per_sheet: std::time::Duration, workbook: std::time::Duration) -> Self {
        Self {
            started: std::cell::OnceCell::new(),
            per_sheet,
            workbook,
            started_scans: std::cell::Cell::new(0),
        }
    }

    /// Elapsed since the first scan started, stamping the shared workbook
    /// clock on first use.
    fn workbook_elapsed(&self) -> std::time::Duration {
        self.started.get_or_init(std::time::Instant::now).elapsed()
    }

    /// Workbook deadline gate: checked before each sheet's scan starts so a
    /// breached budget skips that sheet and every remaining one.
    fn workbook_deadline_exceeded(&self) -> bool {
        self.workbook_elapsed() >= self.workbook
    }

    /// Records that a scan passed the entry gates and began streaming.
    fn note_scan_started(&self) {
        #[cfg(test)]
        self.started_scans.set(self.started_scans.get() + 1);
    }
}

/// Guard predicate kept for direct tests; production extraction reuses the
/// scanned cells so the sheet is parsed once.
#[cfg(test)]
fn formula_span_allows<RS: std::io::Read + std::io::Seek>(
    wb: &mut calamine::Sheets<RS>,
    name: &str,
) -> bool {
    use calamine::Sheets;
    let scan_budget = FormulaScanBudget::new();
    match wb {
        Sheets::Xlsx(xlsx) => scan_xlsx_formulas(xlsx, name, &scan_budget).is_some(),
        Sheets::Xlsb(xlsb) => scan_xlsb_formulas(xlsb, name, &scan_budget).is_some(),
        // XLS/ODS formula ranges are built at open time (calamine caps them at
        // MAX_CELLS); no post-open span precheck needed.
        _ => true,
    }
}

/// Streams XLSX formula cells using calamine's public
/// `worksheet_cells_reader` + `next_formula` (exact same parser and
/// `.find(name)` lookup as `worksheet_formula`), enforcing the span cap, the
/// shared workbook deadline and a per-sheet wall-clock budget before
/// allocating/returning the collected cells.
fn scan_xlsx_formulas<RS: std::io::Read + std::io::Seek>(
    xlsx: &mut calamine::Xlsx<RS>,
    name: &str,
    scan_budget: &FormulaScanBudget,
) -> Option<Vec<calamine::Cell<String>>> {
    use calamine::XlsxError;
    // Workbook-level deadline gate, checked before every sheet's stream so a
    // hostile many-sheet workbook cannot stack per-sheet budgets (round-2
    // P2-1a): once breached, this sheet and all remaining ones skip the scan.
    if scan_budget.workbook_deadline_exceeded() {
        log::warn!("xlsx formula scan skipped for sheet {name}: workbook scan budget exhausted");
        return None;
    }
    scan_budget.note_scan_started();
    let mut reader = match xlsx.worksheet_cells_reader(name) {
        Ok(reader) => reader,
        Err(XlsxError::NotAWorksheet(_)) => return Some(Vec::new()),
        Err(error) => {
            log::warn!("xlsx formula scan open failed for sheet {name}: {error}");
            return None;
        }
    };
    let started = std::time::Instant::now();
    let budget = scan_budget.per_sheet;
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
/// `worksheet_formula` makes) and reuses the returned sparse vector. A single
/// calamine `formulas()` call cannot be interrupted (calamine API
/// limitation), so the workbook deadline and the per-sheet budget are
/// enforced before the call and re-checked after it returns; the worst-case
/// overshoot is one full `formulas()` call — the disclosed residual for the
/// XLSB path.
fn scan_xlsb_formulas<RS: std::io::Read + std::io::Seek>(
    xlsb: &mut calamine::Xlsb<RS>,
    name: &str,
    scan_budget: &FormulaScanBudget,
) -> Option<Vec<calamine::Cell<String>>> {
    if scan_budget.workbook_deadline_exceeded() {
        log::warn!("xlsb formula scan skipped for sheet {name}: workbook scan budget exhausted");
        return None;
    }
    scan_budget.note_scan_started();
    let started = std::time::Instant::now();
    match xlsb.worksheet_cells_reader(name) {
        Ok(mut reader) => match reader.formulas() {
            Ok(cells) => {
                if scan_budget.workbook_deadline_exceeded()
                    || started.elapsed() >= scan_budget.per_sheet
                {
                    log::warn!("xlsb formula scan exceeded time budget for sheet {name}");
                    return None;
                }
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

/// Returns `(complete, written)`: `complete` is `false` when formulas were
/// skipped/truncated by guard or failed extraction, so callers record
/// truthful omission disclosure while keeping values; `written` is the
/// number of formula entries actually emitted into `out` (round-35 review
/// P2: emission evidence drives the content verdict, so entries written
/// before a truncation still count as content while a full skip does not).
fn append_guarded_formulas<RS: std::io::Read + std::io::Seek>(
    wb: &mut calamine::Sheets<RS>,
    name: &str,
    out: &mut String,
    scan_budget: &FormulaScanBudget,
) -> (bool, usize) {
    use calamine::{Reader, Sheets};
    match wb {
        Sheets::Xlsx(xlsx) => match scan_xlsx_formulas(xlsx, name, scan_budget) {
            Some(cells) => append_formula_cells(out, name, &cells),
            None => {
                log::warn!(
                    "spreadsheet formula extraction skipped for sheet {name}: formula span/time budget exceeded or scan failed"
                );
                (false, 0)
            }
        },
        Sheets::Xlsb(xlsb) => match scan_xlsb_formulas(xlsb, name, scan_budget) {
            Some(cells) => append_formula_cells(out, name, &cells),
            None => {
                log::warn!(
                    "spreadsheet formula extraction skipped for sheet {name}: formula span/time budget exceeded or scan failed"
                );
                (false, 0)
            }
        },
        // XLS/ODS formula ranges are built at open time; keep their range path.
        _ => match wb.worksheet_formula(name) {
            Ok(formulas) => append_formula_annotations(out, name, &formulas),
            Err(error) => {
                log::warn!("spreadsheet formula extraction failed: {error}");
                (false, 0)
            }
        },
    }
}

fn append_formula_cells(
    out: &mut String,
    sheet_name: &str,
    cells: &[calamine::Cell<String>],
) -> (bool, usize) {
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
) -> (bool, usize) {
    let Some((start_row, start_column)) = formulas.start() else {
        return (true, 0);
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

fn append_formula_entries<'a, I>(out: &mut String, sheet_name: &str, entries: I) -> (bool, usize)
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
    (!truncated, written)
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
        let (txt, has_content, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest 应安全完成");
        assert!(has_content, "{txt}");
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
        let (txt, has_content, unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest 应安全完成");
        assert_eq!(unavailable, 1, "{txt}");
        assert!(!has_content, "{txt}");
        assert!(txt.contains("## 工作表：Map"), "{txt}");
        assert!(txt.contains("(values unavailable: "), "{txt}");
        assert!(!txt.contains("SUM(1)"), "{txt}");
    }

    #[test]
    fn mixed_values_and_overflow_sheet_is_flagged_incomplete() {
        let bytes = super::super::spreadsheet_structure::mixed_values_and_overflow_fixture();
        let (txt, has_content, unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest 应安全完成");
        assert!(has_content, "{txt}");
        assert_eq!(unavailable, 1, "{txt}");
        assert!(txt.contains("cpu-a | 83.6"), "{txt}");
        let (markdown, warning, _scope) = super::spreadsheet_ingest_result(
            Ok((
                txt.clone(),
                true,
                unavailable,
                AnnotationOmissionScope::None,
                None,
                false,
            )),
            || panic!("值路径成功时绝不允许发起 CSV 回退"),
        );
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        let warning = warning.expect("混合工作簿必须携带不完整 warning");
        assert!(warning.contains("1 个工作表仅余注记"), "{warning}");
        assert!(warning.contains("不是文件完整内容"), "{warning}");
    }

    #[test]
    fn spreadsheet_ingest_result_verdicts() {
        let (markdown, warning, scope) = super::spreadsheet_ingest_result(
            Ok((
                "body".into(),
                true,
                0,
                AnnotationOmissionScope::None,
                None,
                false,
            )),
            || panic!("完整成功路径不允许触发回退"),
        );
        assert_eq!(markdown.as_deref(), Some("body"));
        assert!(warning.is_none());
        assert_eq!(scope, AnnotationOmissionScope::None);
        // The producer scope passes through the success arms untouched, so a
        // formula-only attestation survives the verdict unchanged.
        let (markdown, warning, scope) = super::spreadsheet_ingest_result(
            Ok((
                "body".into(),
                true,
                0,
                AnnotationOmissionScope::AnnotationsOnly,
                None,
                false,
            )),
            || panic!("完整成功路径不允许触发回退"),
        );
        assert_eq!(markdown.as_deref(), Some("body"));
        assert!(warning.is_none());
        assert_eq!(scope, AnnotationOmissionScope::AnnotationsOnly);
        let (markdown, warning, scope) = super::spreadsheet_ingest_result(
            Ok((
                String::new(),
                false,
                2,
                AnnotationOmissionScope::None,
                None,
                false,
            )),
            || Ok("host,temp\ncpu-a,83.6".into()),
        );
        assert!(markdown.unwrap().contains("> 注：表格解析回退到 CSV"));
        assert!(warning.unwrap().contains("仅含首个工作表"));
        // When the carried structure is complete, the rebuilt CSV fallback
        // body carries no disclosure note, so the scope resets even when the
        // extraction attempt had one (an incomplete structure pass instead
        // attests ValuesWithOmittedAnnotations — round-40 review P2).
        assert_eq!(scope, AnnotationOmissionScope::None);
        let (markdown, warning, scope) = super::spreadsheet_ingest_result(
            Ok((
                "(values unavailable: boom)".into(),
                false,
                1,
                AnnotationOmissionScope::AnnotationsOnly,
                None,
                false,
            )),
            || Err("soffice 不可用".into()),
        );
        assert_eq!(markdown.as_deref(), Some("(values unavailable: boom)"));
        assert_eq!(warning.as_deref(), Some("soffice 不可用"));
        assert_eq!(
            scope,
            AnnotationOmissionScope::AnnotationsOnly,
            "retained diagnostics still carry the disclosure the producer inserted"
        );
        // Calamine Err + fallback Err (production branch: extraction body
        // empty / absent): no markdown at all, and the ORIGINAL calamine
        // error surfaces as the warning — the fallback error only wins when
        // there is no original to report.
        let (markdown, warning, scope) =
            super::spreadsheet_ingest_result(Err("calamine 解析失败: boom".into()), || {
                Err("soffice 不可用".into())
            });
        assert!(markdown.is_none(), "double failure must not fabricate body");
        assert_eq!(
            warning.as_deref(),
            Some("calamine 解析失败: boom"),
            "original calamine error must be the warning"
        );
        assert_eq!(scope, AnnotationOmissionScope::None);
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
        let (txt, has_content, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("单表 XML 失败不应使整簿报错");
        assert!(has_content, "{txt}");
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

    /// Single-sheet workbook whose `<sheet name>` carries an entity-encoded
    /// name (workbook XML differs from [`single_sheet_workbook_fixture`]).
    /// `sheet_body_xml` is the inner `<sheetData>` content; the helper wraps
    /// it in the `<worksheet>` root so the parsers see a closed document.
    fn workbook_with_named_sheet(encoded_name: &str, sheet_body_xml: &str) -> Vec<u8> {
        let workbook = format!(
            r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="{encoded_name}" sheetId="1" r:id="rId1"/></sheets></workbook>"#
        );
        let sheet_xml = format!(
            r#"<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet_body_xml}</sheetData></worksheet>"#
        );
        super::super::spreadsheet_structure::xlsx_fixture(&[
            (
                "[Content_Types].xml",
                super::super::spreadsheet_structure::TEST_CONTENT_TYPES,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            ("xl/workbook.xml", workbook.as_str()),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            ("xl/worksheets/sheet1.xml", sheet_xml.as_str()),
        ])
    }

    #[test]
    fn per_sheet_formula_budget_breach_discloses_omission_end_to_end() {
        // 300 formula cells so the amortized in-loop budget check (every 256
        // scanned cells) fires mid-stream; a zero per-sheet budget breaches at
        // the first check regardless of machine speed (round-2 P2-2: the
        // budget itself must be pinned, not just the span cap).
        let rows: String = (1..=300)
            .map(|n| {
                format!(
                    r#"<row r="{n}"><c r="A{n}"><v>{n}</v></c><c r="B{n}"><f>SUM(1)</f></c></row>"#
                )
            })
            .collect();
        let bytes = single_sheet_body(&rows);
        let (result, scans) = spreadsheet_text_from_bytes_with_budget(
            &bytes,
            &FormulaScanBudget::for_test(
                std::time::Duration::ZERO,
                std::time::Duration::from_secs(MAX_FORMULA_SCAN_WORKBOOK_SECONDS),
            ),
        );
        let (txt, has_content, _unavailable, scope, _structure, _structure_incomplete) =
            result.expect("ingest must not fail");
        assert_eq!(scans, 1, "the scan must start and then breach mid-stream");
        assert_eq!(
            scope,
            AnnotationOmissionScope::ValuesWithOmittedAnnotations,
            "breached annotations with stored values attest the values scope: {scope:?}"
        );
        assert!(!txt.contains("### 工作表公式"), "no formula notes: {txt}");
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "breach must disclose the omission note: {txt}"
        );
        assert!(
            txt.contains("## 工作表：Map") && txt.contains("300"),
            "{txt}"
        );
        assert!(has_content, "values still count as content");
        // End-to-end verdict: values are complete, so no CSV fallback and no
        // value-incomplete warning — the omission stays inline only.
        let (markdown, warning, _scope) = super::spreadsheet_ingest_result(
            Ok((
                txt.clone(),
                has_content,
                0,
                AnnotationOmissionScope::ValuesWithOmittedAnnotations,
                None,
                false,
            )),
            || panic!("值路径成功时绝不允许发起 CSV 回退"),
        );
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        assert!(
            markdown.unwrap().contains("公式或结构注记未全部提取"),
            "omission note must survive into the final markdown"
        );
        assert_eq!(warning, None, "values complete: {warning:?}");
    }

    #[test]
    fn workbook_formula_budget_skips_remaining_sheets() {
        // 3-sheet formula workbook: sheet 1 streams enough XML (~900 KB) that
        // its scan alone exceeds the 10 microsecond workbook budget with
        // certainty, so sheets 2-3 must skip at the entry gate (round-2
        // P2-1a: per-sheet budgets must not multiply by sheet count). Sheet
        // 1 carries only 3 formulas (far below the per-sheet note cap) so
        // the incompleteness flag attributes cleanly to the skips.
        let big_rows: String = (1..=20_000)
            .map(|n| {
                if n <= 3 {
                    format!(
                        r#"<row r="{n}"><c r="A{n}"><v>1</v></c><c r="C{n}"><f>SUM(1)</f></c></row>"#
                    )
                } else {
                    format!(r#"<row r="{n}"><c r="A{n}"><v>1</v></c></row>"#)
                }
            })
            .collect();
        let big_sheet = sheet_xml_body(&big_rows);
        let f2 = sheet_xml_body(r#"<row r="1"><c r="A1"><f>SUM(2)</f></c></row>"#);
        let f3 = sheet_xml_body(r#"<row r="1"><c r="A1"><f>SUM(3)</f></c></row>"#);
        let workbook = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Big" sheetId="1" r:id="rId1"/><sheet name="F2" sheetId="2" r:id="rId2"/><sheet name="F3" sheetId="3" r:id="rId3"/></sheets></workbook>"#;
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/><Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet3.xml"/></Relationships>"#;
        let bytes = super::super::spreadsheet_structure::xlsx_fixture(&[
            (
                "[Content_Types].xml",
                super::super::spreadsheet_structure::TEST_CONTENT_TYPES,
            ),
            (
                "_rels/.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#,
            ),
            ("xl/workbook.xml", workbook),
            ("xl/_rels/workbook.xml.rels", rels),
            ("xl/worksheets/sheet1.xml", big_sheet.as_str()),
            ("xl/worksheets/sheet2.xml", f2.as_str()),
            ("xl/worksheets/sheet3.xml", f3.as_str()),
        ]);
        let (result, scans) = spreadsheet_text_from_bytes_with_budget(
            &bytes,
            &FormulaScanBudget::for_test(
                std::time::Duration::from_secs(MAX_FORMULA_SCAN_SECONDS),
                std::time::Duration::from_micros(10),
            ),
        );
        let (txt, _has_content, _unavailable, _scope, _structure, _structure_incomplete) =
            result.expect("ingest must not fail");
        assert_eq!(
            scans, 1,
            "exactly the first sheet's scan may start; later sheets skip"
        );
        assert!(txt.contains("## 工作表：Big"), "{txt}");
        assert!(
            txt.contains("### 工作表公式：Big") && txt.contains("C1: =SUM(1)"),
            "first sheet's scan must run to completion and extract: {txt}"
        );
        assert!(
            !txt.contains("SUM(2)") && !txt.contains("SUM(3)"),
            "later sheets must be skipped: {txt}"
        );
        assert!(
            !txt.contains("### 工作表公式：F2") && !txt.contains("### 工作表公式：F3"),
            "{txt}"
        );
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "workbook-budget skip must disclose the omission note: {txt}"
        );
    }

    #[test]
    fn junk_comment_only_sheet_skips_the_scan_stream() {
        // A sheetData holding only an XML comment materializes zero cells, so
        // the structure pass reports seen_cell = false and the whole scan
        // pass is skipped (round-2 P2-1b: calamine's next_formula would
        // otherwise stream the junk twice with zero budget ticks). The 60 KB
        // comment makes a would-be scan expensive, never cheap.
        let junk = format!("<!-- {} -->", "junk ".repeat(10_000));
        let junk_sheet = sheet_xml_body(&junk);

        // Junk-only workbook: no scan may start at all.
        let bytes = single_sheet_body(&junk);
        let (result, scans) = spreadsheet_text_from_bytes_with_budget(
            &bytes,
            &FormulaScanBudget::for_test(
                std::time::Duration::from_secs(MAX_FORMULA_SCAN_SECONDS),
                std::time::Duration::from_secs(MAX_FORMULA_SCAN_WORKBOOK_SECONDS),
            ),
        );
        let (txt, has_content, _unavailable, _scope, _structure, _structure_incomplete) =
            result.expect("ingest must not fail");
        assert_eq!(scans, 0, "junk-only sheet must not start a scan");
        assert!(!has_content, "junk sheet contributes no content: {txt}");
        assert!(!txt.contains("### 工作表公式"), "{txt}");
        assert!(
            !txt.contains("公式或结构注记未全部提取"),
            "a provably formula-free sheet is not an omission: {txt}"
        );

        // With a healthy sibling, only the sibling's scan starts (skip is
        // per-sheet, not a blanket suppression).
        let data_sheet = sheet_xml_body(r#"<row r="1"><c r="A1"><v>7</v></c></row>"#);
        let bytes = custom_two_sheet_workbook(
            r#"<sheet name="Data" r:id="rData"/>"#,
            r#"<sheet name="Junk" r:id="rJunk"/>"#,
            r#"<Relationship Id="rData" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/small.xml"/><Relationship Id="rJunk" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/big.xml"/>"#,
            &data_sheet,
            &junk_sheet,
        );
        let (result, scans) = spreadsheet_text_from_bytes_with_budget(
            &bytes,
            &FormulaScanBudget::for_test(
                std::time::Duration::from_secs(MAX_FORMULA_SCAN_SECONDS),
                std::time::Duration::from_secs(MAX_FORMULA_SCAN_WORKBOOK_SECONDS),
            ),
        );
        let (txt, has_content, _unavailable, _scope, _structure, _structure_incomplete) =
            result.expect("ingest must not fail");
        assert_eq!(scans, 1, "only the Data sheet starts a scan");
        assert!(has_content, "{txt}");
        assert!(txt.contains("7"), "{txt}");
        assert!(!txt.contains("### 工作表公式"), "{txt}");
        assert!(!txt.contains("公式或结构注记未全部提取"), "{txt}");
    }

    #[test]
    fn formula_note_truncation_marks_annotations_incomplete() {
        // 2049 uncached formula cells: MAX_FORMULAS_PER_SHEET truncates the
        // note list, and `append_formula_entries`' `!truncated` return must
        // reach annotations_incomplete (reverting that return value would
        // otherwise pass the whole suite — round-2 P2-2). Same fixture as the
        // assistant attachment tests carry through message construction.
        let bytes = uncached_formula_only_workbook_bytes(2049);
        let (txt, has_content, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest must not fail");
        assert!(has_content, "formula notes are real content: {txt}");
        assert!(txt.contains("### 工作表公式"), "{txt}");
        assert!(txt.contains("A1: =SUM(1)"), "{txt}");
        assert!(
            txt.contains("- 公式过多，以上列表已截断"),
            "truncation marker must render: {txt}"
        );
        assert!(
            !txt.contains("A2049: "),
            "capped list dropped the tail: {txt}"
        );
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "truncation must flag annotations incomplete: {txt}"
        );
    }

    #[test]
    fn under_cap_formula_only_attests_complete_without_stored_values() {
        // Round-16 review P2 route a: a successful formula scan at/below the
        // per-sheet cap is a COMPLETE extraction (no omission disclosure)
        // whose body nonetheless holds zero stored cell values. The producer
        // must attest that quadrant instead of the "complete values" default.
        // 1,800 sits below the cap; 2,048 sits exactly on it (the cap only
        // trips when a 2,049th entry exists) — neither truncates.
        for rows in [1800, 2048] {
            let bytes = uncached_formula_only_workbook_bytes(rows);
            let (txt, has_content, _unavailable, scope, _structure, _structure_incomplete) =
                spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                    .expect("ingest must not fail");
            assert!(has_content, "formula notes are real content: {txt}");
            assert!(txt.contains("### 工作表公式"), "{txt}");
            assert!(
                !txt.contains("公式过多"),
                "at/below the cap nothing truncates: {txt}"
            );
            assert!(
                !txt.contains("公式或结构注记未全部提取"),
                "no omission happened, so no disclosure note: {txt}"
            );
            assert_eq!(
                scope,
                AnnotationOmissionScope::CompleteWithoutStoredValues,
                "formula-only body must not attest stored values: {scope:?} (rows={rows})"
            );
        }
    }

    #[test]
    fn whitespace_only_value_cell_never_attests_stored_values() {
        // Round-16 review P2 route b: one whitespace-only inline string makes
        // the sheet's value range non-empty, but the renderer trims its only
        // cell away — above the cap the body stays annotation-only with the
        // disclosure, and the scope must not claim stored values.
        let bytes = uncached_formulas_plus_whitespace_value_workbook_bytes(2049);
        let (txt, has_content, _unavailable, scope, _structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert!(has_content, "{txt}");
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "the real truncation still discloses: {txt}"
        );
        assert!(
            txt.lines().all(|line| !line.contains(" | ")),
            "whitespace-only B1 must not render a value row: {txt}"
        );
        assert_eq!(
            scope,
            AnnotationOmissionScope::AnnotationsOnly,
            "no rendered value may restore the values attestation: {scope:?}"
        );

        // Under the cap the same shape is a complete extraction without
        // values: no disclosure note, and still no values attestation.
        let bytes = uncached_formulas_plus_whitespace_value_workbook_bytes(3);
        let (txt, _has_content, _unavailable, scope, _structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert!(
            !txt.contains("公式或结构注记未全部提取"),
            "no truncation under the cap: {txt}"
        );
        assert_eq!(
            scope,
            AnnotationOmissionScope::CompleteWithoutStoredValues,
            "{scope:?}"
        );
    }

    /// Round-35 review P2 fixtures (the reviewer's isolated workbooks): B1
    /// holds a preserved space, A1 an uncached SUM(1), and a second uncached
    /// SUM(2) sits 50,000 rows down. With `CI` the formula bounding box spans
    /// 50,000 × 87 = 4,350,000 cells (over the 4 MiB span cap, so the guarded
    /// scan skips both notes); with `CA` it spans 50,000 × 79 = 3,950,000 and
    /// both notes are emitted (the control).
    fn space_plus_distant_formulas_workbook_bytes(distant_column: &str) -> Vec<u8> {
        single_sheet_body(&format!(
            r#"<row r="1"><c r="A1"><f>SUM(1)</f></c><c r="B1" t="inlineStr"><is><t> </t></is></c></row><row r="50000"><c r="{distant_column}50000"><f>SUM(2)</f></c></row>"#
        ))
    }

    #[test]
    fn diagnostic_only_nonempty_range_sheet_runs_the_csv_fallback() {
        // Round-35 review P2: the preserved space at B1 makes the sheet's
        // value range non-empty, but every cell renders empty and the CI50000
        // span (4,350,000 cells) exceeds the cap, so the scan skips both
        // formula notes. The body is a pure diagnostic — the sheet heading
        // and the omission note — and must NOT count as a successful
        // extraction: the CSV fallback has to run.
        let bytes = space_plus_distant_formulas_workbook_bytes("CI");
        let (txt, has_content, unavailable, scope, structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert_eq!(unavailable, 0);
        assert!(
            !txt.contains("### 工作表公式"),
            "over-cap notes must be skipped: {txt}"
        );
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "the skip must disclose the omission note: {txt}"
        );
        assert!(
            txt.lines().all(|line| !line.contains(" | ")),
            "whitespace B1 must not render a value row: {txt}"
        );
        assert_eq!(
            scope,
            AnnotationOmissionScope::AnnotationsOnly,
            "diagnostics without values attest the annotation-only scope: {scope:?}"
        );
        assert!(
            !has_content,
            "no rendered value and no emitted formula entry — the body keeps fallback eligibility: {txt}"
        );

        // Through the result classification: the fallback closure must run
        // and its product must be returned, so the assistant never sees a
        // "successful" formula-note block that contains no formulas.
        let fell_back = std::cell::Cell::new(false);
        let (markdown, warning, fallback_scope) = super::spreadsheet_ingest_result(
            Ok((txt, has_content, unavailable, scope, structure, false)),
            || {
                fell_back.set(true);
                Ok("host,temp\ncpu-a,83.6".into())
            },
        );
        assert!(
            fell_back.get(),
            "a diagnostic-only body must run the CSV fallback"
        );
        assert!(
            markdown.unwrap().contains("表格解析回退到 CSV"),
            "the fallback product must be the returned body"
        );
        assert!(warning.unwrap().contains("仅含首个工作表"));
        assert_eq!(
            fallback_scope,
            AnnotationOmissionScope::None,
            "a complete structure pass leaves the rebuilt body disclosure-free: {fallback_scope:?}"
        );
    }

    #[test]
    fn successful_csv_fallback_keeps_extracted_structure_notes() {
        // Round-39 review P2: the reviewer's variant of the synthetic
        // fixture — a preserved space at A1, no formula rows, green fills at
        // A1/C2 and merge A1:B1. The sheet owns a non-empty value range that
        // renders zero values and emits zero formulas, so the body is
        // diagnostic-only and the CSV fallback runs; a SUCCESSFUL conversion
        // must not discard the already-extracted fill/merge facts together
        // with that body.
        let bytes = super::super::spreadsheet_structure::space_fill_merge_no_formula_fixture();
        let (txt, has_content, unavailable, scope, structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert_eq!(unavailable, 0);
        assert!(
            !has_content,
            "no rendered value and no emitted formula entry: {txt}"
        );
        assert!(
            txt.contains("fill #00FF00: A1, C2") && txt.contains("合并区域: A1:B1"),
            "the extraction must carry the structure facts: {txt}"
        );
        assert_eq!(
            scope,
            AnnotationOmissionScope::CompleteWithoutStoredValues,
            "{scope:?}"
        );
        let structure_notes = structure.expect("the fixture must render structure notes");
        assert!(
            structure_notes.contains("fill #00FF00: A1, C2")
                && structure_notes.contains("合并区域: A1:B1"),
            "{structure_notes}"
        );

        let (markdown, warning, _scope) = super::spreadsheet_ingest_result(
            Ok((
                txt,
                has_content,
                unavailable,
                scope,
                Some(structure_notes),
                false,
            )),
            || Ok("host,temp\ncpu-a,83.6".into()),
        );
        let markdown = markdown.expect("the fallback conversion succeeded");
        assert!(
            markdown.contains("表格解析回退到 CSV"),
            "the fallback product must be returned: {markdown}"
        );
        assert!(
            markdown.contains("fill #00FF00: A1, C2") && markdown.contains("合并区域: A1:B1"),
            "a successful CSV fallback must keep the extracted structure facts: {markdown}"
        );
        assert!(warning.unwrap().contains("仅含首个工作表"));
    }

    #[test]
    fn successful_csv_fallback_discloses_incomplete_structure_annotations() {
        // Round-40 review P2: the truncated-style-table fixture (4097 fills
        // overflow MAX_STYLE_FILLS) on the space-only worksheet. The carried
        // structure notes keep A1's fill and the merge, but C2's fill sits
        // past the retained style table and is omitted. A successful CSV
        // fallback replaces the disclosed body with the CSV export plus the
        // partial notes — the rebuilt body must carry an annotation-specific
        // omission notice, because the first-sheet CSV note does not say that
        // fill information INSIDE the sheet is missing.
        let bytes = super::super::spreadsheet_structure::truncated_style_space_fill_merge_fixture();
        let (txt, has_content, unavailable, scope, structure, structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert_eq!(unavailable, 0);
        assert!(
            structure_incomplete,
            "the truncated style table must flag the carried notes incomplete"
        );
        assert!(
            !has_content,
            "space A1 renders no value and C2 carries no formula: {txt}"
        );
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "the truncated style table must disclose in the original body: {txt}"
        );
        let structure_notes = structure.expect("A1's retained fill renders structure notes");
        assert!(
            structure_notes.contains("fill #00FF00: A1")
                && structure_notes.contains("合并区域: A1:B1"),
            "the retained annotations must survive: {structure_notes}"
        );
        assert!(
            !structure_notes.contains("C2"),
            "C2's fill sits past the retained style table and must be omitted: {structure_notes}"
        );

        let fell_back = std::cell::Cell::new(false);
        let (markdown, warning, fallback_scope) = super::spreadsheet_ingest_result(
            Ok((
                txt,
                has_content,
                unavailable,
                scope,
                Some(structure_notes),
                structure_incomplete,
            )),
            || {
                fell_back.set(true);
                Ok("host,temp\ncpu-a,83.6".into())
            },
        );
        assert!(
            fell_back.get(),
            "the diagnostic-only body must run the CSV fallback"
        );
        assert_eq!(
            fallback_scope,
            AnnotationOmissionScope::ValuesWithOmittedAnnotations,
            "the rebuilt body carries a disclosure and the CSV renders stored values: {fallback_scope:?}"
        );
        let markdown = markdown.expect("the fallback conversion succeeded");
        assert!(
            markdown.contains("fill #00FF00: A1") && markdown.contains("合并区域: A1:B1"),
            "the carried structure facts must survive conversion: {markdown}"
        );
        assert!(
            markdown.contains("工作表结构注记（填充与合并区域）未全部提取"),
            "the fallback body must disclose the incomplete structure annotations: {markdown}"
        );
        // Round-40 review P3: the first-sheet limitation qualifies the CSV
        // VALUES; the appended structure notes cover the readable sheets.
        assert!(
            markdown.contains("正文表格值仅含首个工作表") && markdown.contains("文末结构注记"),
            "the fallback note must separate first-sheet values from multi-sheet structure notes: {markdown}"
        );
        assert!(warning.unwrap().contains("仅含首个工作表"));
    }

    #[test]
    fn complete_style_fallback_carries_no_structure_omission_notice() {
        // The complete-style control (round-40 review P2): the same space-only
        // scenario with an intact style table must keep the carried structure
        // facts WITHOUT a spurious annotation-omission notice — the notice is
        // reserved for a structure pass that actually disclosed incompleteness.
        let bytes = super::super::spreadsheet_structure::space_fill_merge_no_formula_fixture();
        let (txt, has_content, unavailable, scope, structure, structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert!(!has_content, "{txt}");
        assert!(
            !structure_incomplete,
            "the complete style table must not flag the carried notes incomplete"
        );
        let structure_notes = structure.expect("the complete fixture renders structure notes");
        let (markdown, warning, _scope) = super::spreadsheet_ingest_result(
            Ok((
                txt,
                has_content,
                unavailable,
                scope,
                Some(structure_notes),
                structure_incomplete,
            )),
            || Ok("host,temp\ncpu-a,83.6".into()),
        );
        let markdown = markdown.expect("the fallback conversion succeeded");
        assert!(
            markdown.contains("fill #00FF00: A1, C2") && markdown.contains("合并区域: A1:B1"),
            "the complete-style fallback keeps every fact: {markdown}"
        );
        assert!(
            !markdown.contains("未全部提取"),
            "a complete structure table must not raise the omission notice: {markdown}"
        );
        assert!(
            markdown.contains("正文表格值仅含首个工作表"),
            "the values/structure distinction must hold on the complete path too: {markdown}"
        );
        assert!(warning.unwrap().contains("仅含首个工作表"));
    }

    #[test]
    fn under_cap_distant_formulas_over_whitespace_range_stay_a_success() {
        // The CA50000 control keeps the bounding box at 50,000 × 79 =
        // 3,950,000 cells (under the cap): both formula notes are emitted,
        // and that emission — not the whitespace-only value range — is what
        // keeps the extraction a fallback-free success.
        let bytes = space_plus_distant_formulas_workbook_bytes("CA");
        let (txt, has_content, _unavailable, scope, _structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert!(has_content, "{txt}");
        assert!(
            txt.contains("A1: =SUM(1)") && txt.contains("CA50000: =SUM(2)"),
            "under-cap notes must be emitted: {txt}"
        );
        assert!(!txt.contains("公式或结构注记未全部提取"), "{txt}");
        assert_eq!(
            scope,
            AnnotationOmissionScope::CompleteWithoutStoredValues,
            "{scope:?}"
        );
        let (markdown, warning, _scope) = super::spreadsheet_ingest_result(
            Ok((txt.clone(), has_content, 0, scope, None, false)),
            || panic!("emitted formula notes must keep the success path fallback-free"),
        );
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        assert_eq!(warning, None);
    }

    #[test]
    fn formulas_emitted_before_truncation_still_skip_the_fallback() {
        // Round-35 review P2 boundary: when SOME formula entries were emitted
        // before MAX_FORMULAS_PER_SHEET truncated the list, the body stays
        // real content — success without a fallback — even though zero stored
        // values rendered (the preserved space at B1 trims away).
        let bytes = uncached_formulas_plus_whitespace_value_workbook_bytes(2049);
        let (txt, has_content, _unavailable, scope, _structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert!(has_content, "{txt}");
        assert!(
            txt.contains("### 工作表公式") && txt.contains("A1: =SUM(1)"),
            "{txt}"
        );
        assert!(txt.contains("公式或结构注记未全部提取"), "{txt}");
        assert_eq!(scope, AnnotationOmissionScope::AnnotationsOnly, "{scope:?}");
        let (markdown, warning, _scope) = super::spreadsheet_ingest_result(
            Ok((txt.clone(), has_content, 0, scope, None, false)),
            || {
                panic!(
                    "emitted-before-truncation formulas must keep the success path fallback-free"
                )
            },
        );
        assert_eq!(markdown.as_deref(), Some(txt.as_str()));
        assert_eq!(warning, None);
    }

    #[test]
    fn real_stored_value_with_truncated_formulas_attests_values_scope() {
        // Companion pin for round-16 review P2: a REAL cached value renders
        // into the body, so the values-scoped attestation must stay available
        // even though the formula note list truncated above the cap.
        let bytes = uncached_formulas_plus_cached_value_workbook_bytes(2049);
        let (txt, _has_content, _unavailable, scope, _structure, _structure_incomplete) =
            spreadsheet_text_from_bytes_impl(&bytes, &FormulaScanBudget::new())
                .expect("ingest must not fail");
        assert!(
            txt.lines().any(|line| line == "42"),
            "the cached value must render as its own row: {txt}"
        );
        assert!(
            txt.contains("公式或结构注记未全部提取"),
            "truncated formula notes still disclose: {txt}"
        );
        assert_eq!(
            scope,
            AnnotationOmissionScope::ValuesWithOmittedAnnotations,
            "a rendered value keeps the values attestation: {scope:?}"
        );
    }

    #[test]
    fn raw_sheet_names_are_flattened_in_headers() {
        // A `&#10;` entity decodes to a real newline in calamine's sheet
        // names; an un-flattened `## 工作表：` header would let it forge
        // `###` sections (same threat shape as the structure annotations).
        let bytes = workbook_with_named_sheet(
            "Evil&#10;### forged",
            r#"<row r="1"><c r="A1"><v>7</v></c></row>"#,
        );
        let (txt, _has_content, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest must not fail");
        assert!(
            txt.contains("## 工作表：Evil ### forged"),
            "value header must stay one line: {txt}"
        );
        assert!(!txt.contains("Evil\n"), "{txt}");
        assert_eq!(
            txt.lines().filter(|line| line.starts_with("### ")).count(),
            0,
            "no forged ### section: {txt}"
        );

        // The formula-only branch header flattens too.
        let bytes = workbook_with_named_sheet(
            "F&#10;org",
            r#"<row r="1"><c r="A1"><f>SUM(1)</f></c></row>"#,
        );
        let (txt, _has_content, _unavailable) =
            spreadsheet_text_from_bytes(&bytes).expect("ingest must not fail");
        assert!(
            txt.contains("## 工作表：F org\n\n### 工作表公式：F org"),
            "formula-only header must be flattened: {txt}"
        );
        assert!(!txt.contains("F\n"), "{txt}");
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

    /// Workbook-level part of the synthetic minimal XLSB: one visible sheet
    /// named "Data".
    fn xlsb_workbook_bin() -> Vec<u8> {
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
        wb_bin
    }

    /// Zip wrapper for the synthetic XLSB parts.
    fn xlsb_zip(wb_bin: &[u8], sh_bin: &[u8]) -> Vec<u8> {
        use std::io::Write;
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.bin"></Relationship></Relationships>"#;
        let mut zip_bytes = std::io::Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut zip_bytes);
            let opts = zip::write::SimpleFileOptions::default();
            for (name, data) in [
                ("xl/workbook.bin", wb_bin),
                ("xl/worksheets/sheet1.bin", sh_bin),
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

    /// Synthetic minimal XLSB zip: cells `(row, col, cached_value, has_formula)`.
    fn xlsb_fixture(cells: &[(u32, u32, f64, bool)]) -> Vec<u8> {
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
        xlsb_zip(&xlsb_workbook_bin(), &sh_bin)
    }

    /// Synthetic XLSB with a shared formula: master BrtFmlaNum at B1 (PtgInt
    /// 7), a BrtShrFmla record over B1:B3 whose tokens are PtgInt 9, and
    /// consumer cells at B2/B3 whose only token is a lone PtgExp back to the
    /// anchor row 0 — calamine's `formulas()` expands the shared tokens
    /// anchored at each consumer position (mirrors the BrtFmlaNum framing
    /// above; BrtShrFmla carries no cell prefix, only range + tokens).
    fn xlsb_shared_formula_fixture() -> Vec<u8> {
        let mut sh_bin = Vec::new();
        let mut dim = Vec::new();
        for v in [0u32, 2, 0, 1] {
            dim.extend_from_slice(&v.to_le_bytes());
        }
        xlsb_rec(&mut sh_bin, 0x0094, &dim); // BrtWsDim
        xlsb_rec(&mut sh_bin, 0x0091, &[]); // BrtBeginSheetData
        // Master cell B1 (row 0, col 1), cached value 7, tokens PtgInt 7.
        xlsb_rec(&mut sh_bin, 0x0000, &0u32.to_le_bytes()); // BrtRowHdr row 0
        let mut payload = Vec::new();
        payload.extend_from_slice(&1u32.to_le_bytes());
        payload.extend_from_slice(&[0, 0, 0, 0]); // style ref
        payload.extend_from_slice(&7f64.to_le_bytes());
        payload.extend_from_slice(&[0, 0]); // formula flags
        payload.extend_from_slice(&3u32.to_le_bytes()); // cce
        payload.extend_from_slice(&[0x1E, 0x07, 0x00]); // PtgInt 7
        xlsb_rec(&mut sh_bin, 0x0009, &payload); // BrtFmlaNum
        // BrtShrFmla: range B1:B3 as (rwFirst, rwLast, colFirst, colLast),
        // then cce + PtgInt 9 tokens — the expanded shared text.
        let mut shared = Vec::new();
        for v in [0u32, 2, 1, 1] {
            shared.extend_from_slice(&v.to_le_bytes());
        }
        shared.extend_from_slice(&3u32.to_le_bytes()); // cce
        shared.extend_from_slice(&[0x1E, 0x09, 0x00]); // PtgInt 9
        xlsb_rec(&mut sh_bin, 0x01AB, &shared); // BrtShrFmla
        // Consumer cells B2/B3: cached value 9, lone PtgExp token (0x01 +
        // anchor row u32 = 0) pointing back at the master row.
        for row in [1u32, 2] {
            xlsb_rec(&mut sh_bin, 0x0000, &row.to_le_bytes()); // BrtRowHdr
            let mut payload = Vec::new();
            payload.extend_from_slice(&1u32.to_le_bytes());
            payload.extend_from_slice(&[0, 0, 0, 0]); // style ref
            payload.extend_from_slice(&9f64.to_le_bytes());
            payload.extend_from_slice(&[0, 0]); // formula flags
            payload.extend_from_slice(&5u32.to_le_bytes()); // cce of PtgExp
            payload.extend_from_slice(&[0x01, 0, 0, 0, 0]); // PtgExp -> row 0
            xlsb_rec(&mut sh_bin, 0x0009, &payload); // BrtFmlaNum
        }
        xlsb_rec(&mut sh_bin, 0x0092, &[]); // BrtEndSheetData
        xlsb_zip(&xlsb_workbook_bin(), &sh_bin)
    }

    #[test]
    fn xlsb_shared_formula_expands_in_bounded_extraction() {
        let bytes = xlsb_shared_formula_fixture();
        let result = ingest_spreadsheet_for_test(&bytes, "shared.xlsb");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("### 工作表公式：Data"), "{markdown}");
        assert!(markdown.contains("B1: =7"), "master formula: {markdown}");
        assert!(
            markdown.contains("B2: =9") && markdown.contains("B3: =9"),
            "consumer cells must carry the expanded shared text: {markdown}"
        );
        assert!(
            !markdown.contains("公式或结构注记未全部提取"),
            "bounded shared extraction is complete: {markdown}"
        );
        assert_eq!(result.warning, None);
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
