//! 压缩包摄入（.zip/.rar/.7z）：7z 解压 + 递归 ingest 成员文件。
//!
//! 解压前先用 `7z l -slt` 做压缩炸弹预检（条目数 + 解压后总字节），通过后解压到
//! 唯一临时目录，对每个成员递归调用 facade 主 [`ingest`]，汇总成 markdown。
//! 嵌套压缩包不再展开（防套娃炸弹）。
//!
//! [`ingest`]: super::ingest

use std::path::{Path, PathBuf};

use super::ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE;
use super::AttachmentLimitViolation;
use super::IngestResult;
use super::classify;
use super::ingest;
use super::ingest_deps::{archive_tool_command, system_tools};
use crate::features::files::platform::archive_entry::is_link_or_reparse_point;

/// 条目数上限：拒绝的是「条目过多」的压缩炸弹形态；合法的多文件源码包
/// （几十个成员）不应被整包拒绝。解压后总字节仍由 MAX_ARCHIVE_EXPANDED_BYTES
/// 独立把关，二者互补。
const MAX_ARCHIVE_ENTRIES: usize = 200;
const MAX_ARCHIVE_EXPANDED_BYTES: u64 = 100 * 1024 * 1024;
const NESTED_ARCHIVE_NOTE: &str = "嵌套压缩包未展开（防套娃）";
const ARCHIVE_NO_TEXT_PLACEHOLDER: &str = "(无文本内容)";

/// 压缩包（.zip/.rar/.7z）：先用 7z 列出内容做炸弹预检（条目数 + 解压后总大小，
/// 解压前就拦），通过后解压到临时目录，递归调主 `ingest` 处理每个文件并汇总。
/// 嵌套压缩包不再展开（防套娃炸弹）。因为复用主 ingest，包里的 PDF/Office/图片
/// 都会按各自管线（含 OCR）处理。
pub(super) fn ingest_archive(
    path: &Path,
    basename: String,
    path_str: String,
    byte_size: u64,
) -> Result<IngestResult, AttachmentLimitViolation> {
    let mk_err = |msg: String| {
        IngestResult::warning("archive", &basename, Path::new(&path_str), byte_size, msg)
    };

    if !system_tools().sevenzip {
        return Ok(mk_err(archive_tool_missing_message()));
    }

    // Precheck: intercept zip bombs with a 7z listing before extracting, and
    // keep the non-directory member count for the post-extraction cross-check.
    let list_stats = match archive_list_stats(path) {
        Ok(stats) => {
            check_archive_limits(byte_size, stats.entries, stats.total_bytes)?;
            stats
        }
        Err(e) if e == ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE => {
            return Err(AttachmentLimitViolation::ArchiveExpandedTooLarge {
                archive_byte_size: byte_size,
                expanded_bytes: u64::MAX,
                max_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
            });
        }
        Err(e) => return Ok(mk_err(format!("压缩包内容读取失败: {e}"))),
    };

    // Atomically create a random unique temp directory cleaned up by RAII: a
    // timestamp name collides across concurrent ingests in the same clock tick,
    // cross-contaminating members, double-counting, or letting one side delete
    // the other's directory early.
    let tmpdir_dir = match tempfile::Builder::new()
        .prefix("pinvou3-archive-")
        .tempdir()
    {
        Ok(dir) => dir,
        Err(e) => return Ok(mk_err(format!("创建临时目录失败: {e}"))),
    };
    let tmpdir = tmpdir_dir.path().to_path_buf();

    // 解压上限 100 MiB，300s 预算覆盖慢盘上的解压；卡死的 7z（畸形包、
    // 杀软占用）按超时 kill-tree，上传不再永久转圈（同 pdftotext 的兜底）。
    // -aou auto-renames members whose names collide (same name, case, or
    // normalization), avoiding silent overwrites under -y.
    let extract = crate::platform::process::output_with_timeout_and_kill_tree(
        {
            let mut command = archive_tool_command();
            command
                .arg("x")
                .arg("-y")
                .arg("-aou")
                .arg(format!("-o{}", tmpdir.display()))
                .arg(path);
            command
        },
        std::time::Duration::from_secs(300),
    );
    if !matches!(&extract, Ok(o) if o.status.success()) {
        let detail = match extract {
            Ok(o) => String::from_utf8_lossy(&o.stderr).trim().to_string(),
            Err(e) => e,
        };
        return Ok(mk_err(format!("7z 解压失败: {detail}")));
    }

    // 递归收集文件，对每个调主 ingest；嵌套压缩包不展开。
    let canonical_tmpdir = match std::fs::canonicalize(&tmpdir) {
        Ok(path) => path,
        Err(e) => return Ok(mk_err(format!("解析临时目录失败: {e}"))),
    };
    let mut files = Vec::new();
    let collection = match collect_files(
        &canonical_tmpdir,
        &canonical_tmpdir,
        &mut files,
        MAX_ARCHIVE_ENTRIES,
    ) {
        Ok(collection) => collection,
        Err(_) => {
            return Err(AttachmentLimitViolation::ArchiveUnsafeEntry {
                archive_byte_size: byte_size,
            });
        }
    };

    let mut sections = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut extraction_incomplete = false;
    apply_archive_collection_limits(
        collection,
        files.len(),
        &mut extraction_incomplete,
        &mut warnings,
    );

    // Well-known desktop metadata never carries user documents; skipping it
    // before `ingest` avoids spawning pandoc/LibreOffice on AppleDouble stubs.
    // Other unsupported binary members still go through `ingest` and remain
    // incomplete when their content cannot be represented.
    let files: Vec<PathBuf> = files
        .into_iter()
        .filter(|file| {
            let rel = file.strip_prefix(&canonical_tmpdir).unwrap_or(file);
            !is_archive_metadata_path(rel)
        })
        .collect();

    for f in &files {
        let rel = sanitize_archive_display_text(
            &f.strip_prefix(&canonical_tmpdir)
                .unwrap_or(f)
                .to_string_lossy(),
        );
        let ext = f
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if classify(&ext) == "archive" {
            extraction_incomplete = true;
            warnings.push(archive_member_warning_line(&rel, NESTED_ARCHIVE_NOTE));
            sections.push(format!("### {rel}\n({NESTED_ARCHIVE_NOTE})\n"));
            continue;
        }
        let r = ingest(f);
        if let Some(w) = &r.warning {
            warnings.push(archive_member_warning_line(&rel, w));
        }
        let (section, member_incomplete) = archive_member_section(&rel, &r);
        if member_incomplete {
            extraction_incomplete = true;
        }
        sections.push(section);
    }

    if sections.is_empty() {
        return Ok(mk_err("压缩包为空或无可识别文件".into()));
    }
    let expected_files = list_stats
        .file_entries
        .saturating_sub(list_stats.metadata_file_entries);
    apply_archive_count_cross_check(
        expected_files,
        files.len(),
        &mut extraction_incomplete,
        &mut warnings,
    );
    let summary = if expected_files == files.len() {
        format!("压缩包 {basename} 含 {} 个文件：", files.len())
    } else {
        format!(
            "压缩包 {basename} 预检列出 {} 个非元数据成员，实际收集 {} 个文件：",
            expected_files,
            files.len()
        )
    };
    let content = format!("{summary}\n\n{}", sections.join("\n"));
    let token_estimate = super::estimate_tokens(&content);
    Ok(IngestResult {
        kind: "archive".into(),
        basename,
        path: path_str,
        markdown: Some(content),
        token_estimate,
        byte_size,
        warning: format_archive_warnings(&warnings),
        extraction_incomplete,
    })
}

const MAX_ARCHIVE_WARNING_CHARS: usize = 8_192;
const MAX_ARCHIVE_MEMBER_WARNING_CHARS: usize = 1_000;

/// Strip control and invisible formatting characters from text shown to the
/// user (member names, warning lines) so terminal/prompt injection payloads
/// (ESC sequences, bidi overrides, zero-width characters) cannot survive.
/// Line-breaking whitespace becomes a regular space; other control characters
/// are dropped.
fn sanitize_archive_display_text(text: &str) -> String {
    let mut sanitized = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\n' | '\r' | '\t' | '\u{2028}' | '\u{2029}') {
            sanitized.push(' ');
        } else if ch.is_control() || is_invisible_format_char(ch) {
            continue;
        } else {
            sanitized.push(ch);
        }
    }
    sanitized
}

fn is_invisible_format_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
    )
}

fn truncate_archive_text(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

fn compact_archive_warning_message(message: &str) -> String {
    sanitize_archive_display_text(message)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Build one `rel: message` warning line, capped to the full per-line budget
/// (including the `rel` prefix) and sanitized for display.
fn archive_member_warning_line(rel: &str, message: &str) -> String {
    let rel = sanitize_archive_display_text(rel);
    let message = compact_archive_warning_message(message);
    truncate_archive_text(
        &format!("{rel}: {message}"),
        MAX_ARCHIVE_MEMBER_WARNING_CHARS,
    )
}

fn archive_omission_suffix(omitted: usize) -> String {
    format!("\n…（其余 {omitted} 条警告已省略）")
}

fn join_archive_warning_lines(lines: &[String], count: usize) -> String {
    let mut joined = String::new();
    for (index, line) in lines.iter().take(count).enumerate() {
        if index > 0 {
            joined.push('\n');
        }
        joined.push_str(line);
    }
    joined
}

fn joined_warning_length(lengths: &[usize], count: usize) -> usize {
    lengths.iter().take(count).sum::<usize>() + count.saturating_sub(1)
}

/// Join member warnings one per line with a total character budget so the
/// prompt's post-fence warning block cannot grow without bound. The omission
/// suffix is included in the 8,192-character budget. None is returned only
/// when there are no warnings at all.
fn format_archive_warnings(warnings: &[String]) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    let lines: Vec<String> = warnings
        .iter()
        .map(|warning| sanitize_archive_display_text(warning))
        .collect();
    if lines.len() == 1 {
        return Some(truncate_archive_text(&lines[0], MAX_ARCHIVE_WARNING_CHARS));
    }
    let lengths: Vec<usize> = lines.iter().map(|line| line.chars().count()).collect();
    if joined_warning_length(&lengths, lines.len()) <= MAX_ARCHIVE_WARNING_CHARS {
        return Some(join_archive_warning_lines(&lines, lines.len()));
    }

    for kept in (1..lines.len()).rev() {
        let omitted = lines.len() - kept;
        let suffix = archive_omission_suffix(omitted);
        if joined_warning_length(&lengths, kept) + suffix.chars().count()
            <= MAX_ARCHIVE_WARNING_CHARS
        {
            let mut formatted = join_archive_warning_lines(&lines, kept);
            formatted.push_str(&suffix);
            return Some(formatted);
        }
    }

    // Even the first line cannot coexist with the omission suffix. Truncate
    // the first line to make room so the output starts with a warning (never
    // a bare leading `\n…`); drop the suffix only if it cannot fit at all.
    let omitted = lines.len() - 1;
    let suffix = archive_omission_suffix(omitted);
    let suffix_len = suffix.chars().count();
    if suffix_len < MAX_ARCHIVE_WARNING_CHARS {
        let mut formatted =
            truncate_archive_text(&lines[0], MAX_ARCHIVE_WARNING_CHARS - suffix_len);
        formatted.push_str(&suffix);
        Some(formatted)
    } else {
        Some(truncate_archive_text(&lines[0], MAX_ARCHIVE_WARNING_CHARS))
    }
}

fn archive_member_section(rel: &str, result: &IngestResult) -> (String, bool) {
    let body = match &result.markdown {
        Some(markdown) => markdown.clone(),
        None => ARCHIVE_NO_TEXT_PLACEHOLDER.to_string(),
    };
    (
        format!("### {rel} ({})\n{body}\n", result.kind),
        // Inner failures (missing tool / extraction impossible) often yield
        // markdown=None + warning, so extraction_incomplete alone is not
        // enough; no body except for the image placeholder counts as
        // incomplete (images only record metadata and markdown is always None,
        // so they are not an extraction failure). Warnings go into the
        // aggregated warning only, never repeated as ⚠️ per section (avoids
        // duplication and wording drift).
        result.extraction_incomplete || (result.markdown.is_none() && result.kind != "image"),
    )
}

fn archive_count_mismatch_warning(listed_files: usize, extracted_files: usize) -> Option<String> {
    (listed_files != extracted_files).then(|| {
        format!(
            "压缩包预检列出 {listed_files} 个非目录成员，实际收集 {extracted_files} 个文件\
             （部分成员未落盘、名称冲突或预检统计不一致）"
        )
    })
}

fn apply_archive_count_cross_check(
    listed_files: usize,
    extracted_files: usize,
    extraction_incomplete: &mut bool,
    warnings: &mut Vec<String>,
) {
    if let Some(warning) = archive_count_mismatch_warning(listed_files, extracted_files) {
        *extraction_incomplete = true;
        warnings.push(warning);
    }
}

fn apply_archive_collection_limits(
    collection: ArchiveCollection,
    collected_files: usize,
    extraction_incomplete: &mut bool,
    warnings: &mut Vec<String>,
) {
    if collection.truncated {
        *extraction_incomplete = true;
        warnings.push(format!(
            "压缩包成员数达到上限 {MAX_ARCHIVE_ENTRIES}，仅收集了前 {collected_files} 个文件"
        ));
    }
    if collection.total_bytes > MAX_ARCHIVE_EXPANDED_BYTES {
        *extraction_incomplete = true;
        warnings.push(format!(
            "压缩包解压后总大小 {} 字节超过上限 {MAX_ARCHIVE_EXPANDED_BYTES} 字节",
            collection.total_bytes
        ));
    }
}

fn is_archive_metadata_path(path: &Path) -> bool {
    let text = path.to_string_lossy();
    is_archive_metadata_member_name(&text)
}

fn is_archive_metadata_member_name(path: &str) -> bool {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    is_archive_metadata_leaf_name(name)
        || numeric_duplicate_original_names(name)
            .any(|candidate| is_archive_metadata_leaf_name(&candidate))
}

fn is_archive_metadata_leaf_name(name: &str) -> bool {
    name.starts_with("._")
        || [".ds_store", "thumbs.db", "desktop.ini"]
            .iter()
            .any(|known| name.eq_ignore_ascii_case(known))
}

/// Derive the pre-`-aou` names for a member auto-renamed with a `_<digits>`
/// suffix. `7z x -aou` renames a duplicate `Thumbs.db` to `Thumbs_1.db` and a
/// duplicate dotfile `.DS_Store` to `.DS_Store_1`; recognize both shapes so
/// listing metadata counts and post-extraction filtering stay consistent.
fn numeric_duplicate_original_names(name: &str) -> impl Iterator<Item = String> {
    let mut candidates = Vec::with_capacity(2);
    if let Some(stripped) = strip_numeric_duplicate_suffix(name) {
        candidates.push(stripped.to_string());
    }
    let path = Path::new(name);
    if let (Some(stem), Some(extension)) = (
        path.file_stem().and_then(|stem| stem.to_str()),
        path.extension().and_then(|extension| extension.to_str()),
    ) && let Some(original_stem) = strip_numeric_duplicate_suffix(stem)
    {
        candidates.push(format!("{original_stem}.{extension}"));
    }
    candidates.into_iter()
}

fn strip_numeric_duplicate_suffix(name: &str) -> Option<&str> {
    let (head, suffix) = name.rsplit_once('_')?;
    if head.is_empty() || suffix.is_empty() || !suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(head)
}

fn check_archive_limits(
    archive_byte_size: u64,
    entries: usize,
    expanded_bytes: u64,
) -> Result<(), AttachmentLimitViolation> {
    if entries > MAX_ARCHIVE_ENTRIES {
        return Err(AttachmentLimitViolation::ArchiveTooManyEntries {
            archive_byte_size,
            entries,
            max_entries: MAX_ARCHIVE_ENTRIES,
        });
    }
    if expanded_bytes > MAX_ARCHIVE_EXPANDED_BYTES {
        return Err(AttachmentLimitViolation::ArchiveExpandedTooLarge {
            archive_byte_size,
            expanded_bytes,
            max_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
        });
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArchiveListStats {
    /// Total member entries (including directory entries, for the existing
    /// entry-cap gate).
    entries: usize,
    /// Number of non-directory file entries (including desktop metadata).
    file_entries: usize,
    /// Non-directory file entries recognized as desktop metadata and skipped
    /// after extraction, excluded from the post-extraction count check.
    metadata_file_entries: usize,
    total_bytes: u64,
}

/// Entry statistics from `7z l -slt -ba`, used for the pre-extraction bomb
/// precheck and the post-extraction file-count cross-check.
/// `-ba` suppresses the archive header, comment block, and `----------`
/// separator, so a ZIP comment can neither add nor hide member records.
/// 带 kill-tree 超时兜底：列目录是短命令，卡死即按超时失败。
fn archive_list_stats(path: &Path) -> Result<ArchiveListStats, String> {
    let mut command = archive_tool_command();
    command.arg("l").arg("-slt").arg("-ba").arg(path);
    let out = crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    )
    .map_err(map_archive_list_error)?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_archive_list_stats(&text)
}

/// 把 `7z l` 的平台层错误映射成面向用户的拒绝原因。列表输出本身越过
/// 4 MiB 捕获上限 ≈ 条目数多到无法枚举（每条目 ~400-500 字节）：按「条
/// 目过多」报因，而不是把平台层溢出文案（含内嵌输出）透传给用户。条目
/// 数上限本来就是 200，这里只是让拒绝原因可读。超时文案同样内嵌捕获输出
/// （超时前已列出的部分列表），故同样只回固定文案、不透传 raw——两条
/// 锚点路径都不让内嵌输出进拒绝原因。
///
/// 与 connector/pkexec 边界同规则：按锚点首次出现位置取先者——子进程自
/// 己的输出恰好含另一条锚点文本（如超时 detail 里带 "output exceeded"）
/// 时不得翻转归因；两条路都拒绝，错的只是拒绝原因。其余形态（spawn /
/// wait / readback 失败）不含捕获输出，raw 透传保留诊断价值。
fn map_archive_list_error(error: String) -> String {
    let timeout = error.find(crate::platform::process::CAPTURE_TIMEOUT_ANCHOR);
    let overflow = error.find(crate::platform::process::CAPTURE_OVERFLOW_ANCHOR);
    let overflow_first = match (timeout, overflow) {
        (None, Some(_)) => true,
        (Some(t), Some(o)) => o < t,
        _ => false,
    };
    if overflow_first {
        String::from("7z 列表输出超出捕获上限：条目过多，已终止列举进程")
    } else if timeout.is_some() {
        String::from("7z 列表超时：已终止列举进程，请重试")
    } else {
        format!("7z 调用失败: {error}")
    }
}

fn parse_archive_list_stats(text: &str) -> Result<ArchiveListStats, String> {
    let lines: Vec<&str> = text.lines().collect();
    // `-ba` output is member blocks only (no header/comment/separator). If a
    // legacy listing still carries a separator, ignore everything through the
    // last one so a comment block containing `----------` cannot hide members.
    let lines: &[&str] = match lines.iter().rposition(|line| line.trim() == "----------") {
        Some(separator) => &lines[separator + 1..],
        None => &lines,
    };
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
        } else {
            current.push(*line);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }

    let mut entries = 0_usize;
    let mut file_entries = 0_usize;
    let mut metadata_file_entries = 0_usize;
    let mut total_bytes = 0_u64;
    for block in blocks {
        // Only blocks starting with `Path = ` are member records. A comment
        // or header block that happens to contain `Path = ` / `Size = ` lines
        // is ignored, and spoofed fields inside a member block are ignored by
        // taking the last `Size = ` (7z emits the real fields last).
        let Some(member_path) = block.first().and_then(|line| line.strip_prefix("Path = ")) else {
            continue;
        };
        entries += 1;
        if archive_list_block_is_dir(&block) {
            continue;
        }
        file_entries += 1;
        if is_archive_metadata_member_name(member_path) {
            metadata_file_entries += 1;
        }
        if let Some(value) = block
            .iter()
            .rev()
            .find_map(|line| line.trim().strip_prefix("Size = "))
        {
            let size = match value.trim().parse::<u64>() {
                Ok(size) => size,
                Err(error)
                    if matches!(
                        error.kind(),
                        std::num::IntErrorKind::PosOverflow | std::num::IntErrorKind::NegOverflow
                    ) =>
                {
                    return Err(ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string());
                }
                Err(_) => continue,
            };
            total_bytes = total_bytes
                .checked_add(size)
                .ok_or_else(|| ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())?;
        }
    }
    // Truly empty output (including an empty archive under `-ba`) is valid
    // zero stats. Any other output with zero recognized member blocks is an
    // unexpected listing shape: fail closed rather than disabling the limits.
    if entries == 0 && !text.trim().is_empty() {
        return Err("7z 列表格式无法识别：未找到成员记录".into());
    }
    Ok(ArchiveListStats {
        entries,
        file_entries,
        metadata_file_entries,
        total_bytes,
    })
}

fn archive_list_block_is_dir(block: &[&str]) -> bool {
    let mut folder = None;
    let mut attributes_dir = None;
    for line in block.iter().skip(1) {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("Folder = ") {
            folder = Some(value.trim() == "+");
        } else if let Some(value) = trimmed.strip_prefix("Attributes = ") {
            attributes_dir = Some(value.trim_start().starts_with('D'));
        }
    }
    folder.or(attributes_dir).unwrap_or(false)
}

fn archive_tool_missing_message() -> String {
    if crate::platform::os::show_archive_dependency_check() {
        let packages = crate::platform::os::archive_dependency_packages();
        if packages.trim().is_empty() {
            "压缩包解析需要 7z，请按当前系统方式安装压缩包解析工具".into()
        } else {
            format!("压缩包解析需要 7z: sudo apt install {packages}")
        }
    } else {
        "内置压缩包解析组件缺失或不可用，请修复或重新安装 pinvou。".into()
    }
}

/// 递归收集目录下的普通文件（不含目录本身），到达 `limit` 即停。
/// 返回是否因上限截断，以及已收集文件的总字节数（用 metadata 的 len，
/// 不读取文件内容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ArchiveCollection {
    truncated: bool,
    total_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveCollectionError {
    UnsafeEntry,
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
    limit: usize,
) -> Result<ArchiveCollection, ArchiveCollectionError> {
    let mut collection = ArchiveCollection::default();
    let rd = std::fs::read_dir(dir).map_err(|_| ArchiveCollectionError::UnsafeEntry)?;
    for entry in rd {
        if out.len() >= limit {
            collection.truncated = true;
            break;
        }
        let entry = entry.map_err(|_| ArchiveCollectionError::UnsafeEntry)?;
        let p = entry.path();
        let metadata =
            std::fs::symlink_metadata(&p).map_err(|_| ArchiveCollectionError::UnsafeEntry)?;
        if is_link_or_reparse_point(&metadata) {
            return Err(ArchiveCollectionError::UnsafeEntry);
        }
        let canonical_path =
            std::fs::canonicalize(&p).map_err(|_| ArchiveCollectionError::UnsafeEntry)?;
        if !canonical_path.starts_with(root) {
            return Err(ArchiveCollectionError::UnsafeEntry);
        }
        if metadata.is_dir() {
            let nested = collect_files(root, &canonical_path, out, limit)?;
            collection.truncated |= nested.truncated;
            collection.total_bytes = collection.total_bytes.saturating_add(nested.total_bytes);
        } else if metadata.is_file() {
            collection.total_bytes = collection.total_bytes.saturating_add(metadata.len());
            out.push(canonical_path);
        }
    }
    Ok(collection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::files::platform::archive_entry::{
        create_directory_link, create_file_link,
    };

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn create(label: &str) -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let path = std::env::temp_dir()
                .join(format!("pinvou3-{label}-{}-{unique}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn is_symlink_permission_error(error: &std::io::Error) -> bool {
        error.kind() == std::io::ErrorKind::PermissionDenied || error.raw_os_error() == Some(1314)
    }

    /// 溢出错误必须映射成「条目过多」，且归因按锚点首次出现位置取先者：
    /// 超时 detail 里恰好含溢出锚点文本时仍按超时报因（两条路都拒绝，
    /// 错的只是拒绝原因）。platform 侧格式漂移由 connector/pkexec 同款
    /// 常量引用兜住，这里钉的是本边界的归因规则本身。
    #[test]
    fn archive_list_error_maps_overflow_by_first_anchor_occurrence() {
        let overflow = map_archive_list_error(String::from(
            "7z output exceeded 4194304 bytes; subprocess tree termination requested: no subprocess output",
        ));
        assert!(
            overflow.contains("条目过多"),
            "an overflow must map to the entry-count rejection: {overflow}"
        );
        assert!(
            !overflow.contains("7z output exceeded"),
            "the platform message with embedded output must not pass through: {overflow}"
        );

        // 子进程输出里含 "output exceeded" 的超时错误：溢出锚点在后，按
        // 超时归因（不得翻转）。超时 detail 内嵌已列出的部分列表，拒绝
        // 原因只回固定超时文案，内嵌输出不得透传。
        let spoofed_timeout = map_archive_list_error(String::from(
            "7z timed out after 60s: stderr:\nlisting stopped: output exceeded quota",
        ));
        assert!(
            !spoofed_timeout.contains("条目过多"),
            "a timeout whose detail mentions the overflow anchor must not be misattributed: {spoofed_timeout}"
        );
        assert!(
            spoofed_timeout.contains("7z 列表超时"),
            "a timeout must map to the fixed timeout rejection: {spoofed_timeout}"
        );
        assert!(
            !spoofed_timeout.contains("listing stopped"),
            "the embedded capture must not pass through: {spoofed_timeout}"
        );

        // 超时 detail 内嵌真实列表内容（路径/大小行）时同样不得透传。
        let timeout_with_listing = map_archive_list_error(String::from(
            "7z timed out after 60s: stdout:\nPath = /private/var/secret/leaked.7z\nSize = 12345",
        ));
        assert!(
            timeout_with_listing.contains("7z 列表超时"),
            "{timeout_with_listing}"
        );
        assert!(
            !timeout_with_listing.contains("leaked.7z") && !timeout_with_listing.contains("Path ="),
            "the embedded partial listing must not pass through: {timeout_with_listing}"
        );

        // spawn/wait 等无锚点错误：原样透传包装。
        let plain = map_archive_list_error(String::from("spawn 7z failed: program not found"));
        assert_eq!(plain, "7z 调用失败: spawn 7z failed: program not found");
    }

    /// Value tripwire (r9 review): the behavioral test above is
    /// cap-relative and the i18n pin only holds the user-facing copy, so a
    /// silent 200→50 revert left the whole suite green (mutation-verified).
    /// Hold both shipped caps literally.
    #[test]
    fn archive_caps_hold_shipped_values() {
        assert_eq!(MAX_ARCHIVE_ENTRIES, 200);
        assert_eq!(MAX_ARCHIVE_EXPANDED_BYTES, 100 * 1024 * 1024);
    }

    #[test]
    fn archive_limits_accept_boundaries_and_reject_excess() {
        assert!(
            check_archive_limits(1024, MAX_ARCHIVE_ENTRIES, MAX_ARCHIVE_EXPANDED_BYTES).is_ok()
        );
        assert_eq!(
            check_archive_limits(1024, MAX_ARCHIVE_ENTRIES + 1, 1),
            Err(AttachmentLimitViolation::ArchiveTooManyEntries {
                archive_byte_size: 1024,
                entries: MAX_ARCHIVE_ENTRIES + 1,
                max_entries: MAX_ARCHIVE_ENTRIES,
            })
        );
        assert_eq!(
            check_archive_limits(2048, 1, MAX_ARCHIVE_EXPANDED_BYTES + 1),
            Err(AttachmentLimitViolation::ArchiveExpandedTooLarge {
                archive_byte_size: 2048,
                expanded_bytes: MAX_ARCHIVE_EXPANDED_BYTES + 1,
                max_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
            })
        );
    }

    #[test]
    fn archive_list_stats_rejects_expanded_size_overflow() {
        let listing = format!(
            "Path = first.bin\nSize = {}\n\nPath = second.bin\nSize = 1\n",
            u64::MAX
        );

        assert_eq!(
            parse_archive_list_stats(&listing),
            Err(ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())
        );

        let unrepresentable_size = "Path = huge.bin\nSize = 18446744073709551616\n";
        assert_eq!(
            parse_archive_list_stats(unrepresentable_size),
            Err(ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())
        );
    }

    #[test]
    fn archive_list_stats_counts_non_directory_members() {
        let listing = concat!(
            "Path = subdir\nFolder = +\nSize = 0\nAttributes = D_ drwxr-xr-x\n\n",
            "Path = a.txt\nFolder = -\nSize = 5\nAttributes = _ -rw-r--r--\n\n",
            "Path = .DS_Store\nFolder = -\nSize = 99\n\n",
            "Path = subdir/b.txt\nFolder = -\nSize = 6\n"
        );
        assert_eq!(
            parse_archive_list_stats(listing).unwrap(),
            ArchiveListStats {
                entries: 4,
                file_entries: 3,
                metadata_file_entries: 1,
                total_bytes: 110,
            }
        );
    }

    #[test]
    fn archive_list_stats_parses_path_blocks_without_separator() {
        let listing = concat!(
            "Path = a.txt\nFolder = -\nSize = 5\n\n",
            "Path = b.txt\nFolder = -\nSize = 7\n"
        );
        assert_eq!(
            parse_archive_list_stats(listing).unwrap(),
            ArchiveListStats {
                entries: 2,
                file_entries: 2,
                metadata_file_entries: 0,
                total_bytes: 12,
            }
        );

        let empty = ArchiveListStats {
            entries: 0,
            file_entries: 0,
            metadata_file_entries: 0,
            total_bytes: 0,
        };
        assert_eq!(parse_archive_list_stats("").unwrap(), empty);
        assert_eq!(parse_archive_list_stats("  \n\n").unwrap(), empty);

        // A non-empty listing shape without any recognized member block must
        // fail closed instead of silently zeroing the bomb precheck.
        assert!(parse_archive_list_stats("garbage lines\nwithout member records\n").is_err());
        assert!(parse_archive_list_stats("Pathless = x\nSize = 1\n").is_err());
    }

    #[test]
    fn archive_list_stats_ignores_comment_and_multiline_name_spoofing() {
        let listing = concat!(
            "Comment = Path = fake_member.txt\nSize = 99999999999\n\n",
            "Path = dir\nPath = fake_dir\nFolder = +\nFolder = -\nSize = 1\nAttributes = _ -rw-r--r--\n\n",
            "Path = __MACOSX/._report.txt\nFolder = -\nSize = 2\n"
        );
        let stats = parse_archive_list_stats(listing).unwrap();
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        assert_eq!(stats.metadata_file_entries, 1, "{stats:?}");
        assert_eq!(stats.total_bytes, 3, "{stats:?}");
    }

    #[test]
    fn archive_list_stats_ignores_legacy_header_and_comment_separator() {
        let listing = concat!(
            "Path = archive.zip\nType = zip\nSize = 99999999999\n",
            "Comment =\n{\nx\n----------\nPath = fake_member.txt\nSize = 99999999999\n}\n\n",
            "----------\n",
            "Path = first.txt\nFolder = -\nSize = 1000\n\n",
            "Path = second.txt\nFolder = -\nSize = 5\n"
        );
        let stats = parse_archive_list_stats(listing).unwrap();
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        assert_eq!(stats.total_bytes, 1005, "{stats:?}");
        assert!(
            check_archive_limits(2048, stats.entries, stats.total_bytes).is_ok(),
            "the full expanded bytes must be visible to the precheck"
        );
    }

    #[test]
    fn archive_list_stats_counts_duplicate_metadata_renames() {
        let listing = concat!(
            "Path = report.txt\nFolder = -\nSize = 10\n\n",
            "Path = .DS_Store\nFolder = -\nSize = 2\n\n",
            "Path = .DS_Store_1\nFolder = -\nSize = 2\n\n",
            "Path = Thumbs_1.db\nFolder = -\nSize = 3\n\n",
            "Path = desktop_2.ini\nFolder = -\nSize = 4\n\n",
            "Path = __MACOSX/real.txt\nFolder = -\nSize = 5\n"
        );
        let stats = parse_archive_list_stats(listing).unwrap();
        assert_eq!(stats.entries, 6, "{stats:?}");
        assert_eq!(stats.file_entries, 6, "{stats:?}");
        assert_eq!(stats.metadata_file_entries, 4, "{stats:?}");
        assert_eq!(stats.total_bytes, 26, "{stats:?}");
    }

    #[test]
    fn archive_metadata_member_names_are_recognized() {
        for path in [
            ".DS_Store",
            "sub/.DS_Store",
            "__MACOSX/._doc.docx",
            "sub/._notes.txt",
            "Thumbs.db",
            "sub/DESKTOP.INI",
            ".DS_Store_1",
            "sub/.DS_Store_2",
            "Thumbs_1.db",
            "sub/Thumbs_12.db",
            "desktop_1.ini",
            "sub/DESKTOP_2.INI",
            "__MACOSX/._report_1.txt",
        ] {
            assert!(is_archive_metadata_member_name(path), "{path}");
        }
        for path in [
            "__MACOSX",
            "__MACOSX/real.txt",
            "__MACOSX/notes/readme.md",
            "report.txt",
            "sub/.._notes.txt",
            "sub/doc.docx",
            ".DS_Store.txt",
            "Thumbs_1.db.txt",
            "desktop_1.txt",
            "report_1.txt",
        ] {
            assert!(!is_archive_metadata_member_name(path), "{path}");
        }
    }

    #[test]
    fn archive_list_dir_detection_falls_back_to_attributes_without_folder() {
        let dir_7z = ["Path = subdir", "Size = 0", "Attributes = D_ drwxr-xr-x"];
        let dir_attr_only = ["Path = dir2", "Attributes = D"];
        let file_7z = ["Path = a.txt", "Size = 5", "Attributes = A_ -rw-r--r--"];
        assert!(archive_list_block_is_dir(&dir_7z));
        assert!(archive_list_block_is_dir(&dir_attr_only));
        assert!(!archive_list_block_is_dir(&file_7z));
    }

    #[test]
    fn format_archive_warnings_bounds_total_length_and_handles_empty() {
        assert_eq!(format_archive_warnings(&[]), None);
        let warnings = vec!["a: one".to_string(), "b: two".to_string()];
        assert_eq!(
            format_archive_warnings(&warnings).as_deref(),
            Some("a: one\nb: two")
        );
        let big = vec![
            format!("a: {}", "x".repeat(MAX_ARCHIVE_WARNING_CHARS - 5)),
            "b: overflow".to_string(),
            "c: more".to_string(),
        ];
        let formatted = format_archive_warnings(&big).unwrap();
        assert!(formatted.contains("2 条警告已省略"), "{formatted}");
        assert_eq!(
            formatted.chars().count(),
            MAX_ARCHIVE_WARNING_CHARS,
            "the fallback truncates the first line to make room for the suffix"
        );
    }

    fn warning_line_of_length(prefix: &str, total: usize) -> String {
        assert!(prefix.chars().count() <= total);
        format!("{prefix}{}", "x".repeat(total - prefix.chars().count()))
    }

    #[test]
    fn format_archive_warnings_honors_exact_total_budget() {
        // Exactly 8,192 chars with no omission suffix.
        let mut exact = vec![warning_line_of_length("m", 1_000); 8];
        exact.push(warning_line_of_length("tail", 184));
        let formatted = format_archive_warnings(&exact).unwrap();
        assert_eq!(formatted.chars().count(), MAX_ARCHIVE_WARNING_CHARS);
        assert!(formatted.contains("tail"), "{formatted}");
        assert!(!formatted.contains("已省略"), "{formatted}");

        // One char over: the last line is omitted and the suffix stays within
        // the total budget.
        let mut over = vec![warning_line_of_length("m", 1_000); 8];
        over.push(warning_line_of_length("tail", 185));
        let formatted = format_archive_warnings(&over).unwrap();
        assert!(formatted.contains("其余 1 条警告已省略"), "{formatted}");
        assert!(!formatted.contains("tail"), "{formatted}");
        assert!(formatted.chars().count() <= MAX_ARCHIVE_WARNING_CHARS);

        // Exact 8,192 budget including the omission suffix.
        let suffix = "\n…（其余 1 条警告已省略）";
        let suffix_len = suffix.chars().count();
        let mut exact_with_suffix = vec![warning_line_of_length("m", 1_000); 8];
        let joined_first_eight = 8 * 1_000 + 7;
        let ninth_len = MAX_ARCHIVE_WARNING_CHARS - suffix_len - joined_first_eight - 1;
        exact_with_suffix.push(warning_line_of_length("m", ninth_len));
        exact_with_suffix.push("omitted-warning".to_string());
        assert_eq!(
            exact_with_suffix
                .iter()
                .map(|line| line.chars().count())
                .sum::<usize>()
                + exact_with_suffix.len()
                - 1,
            MAX_ARCHIVE_WARNING_CHARS + 1
        );
        let formatted = format_archive_warnings(&exact_with_suffix).unwrap();
        assert_eq!(formatted.chars().count(), MAX_ARCHIVE_WARNING_CHARS);
        assert!(formatted.ends_with(suffix), "{formatted}");
        assert!(!formatted.contains("omitted-warning"), "{formatted}");
        assert!(!formatted.starts_with('\n'), "{formatted}");
    }

    #[test]
    fn format_archive_warnings_never_emits_bare_omission_prefix() {
        let single =
            format_archive_warnings(&[warning_line_of_length("m", MAX_ARCHIVE_WARNING_CHARS + 1)])
                .unwrap();
        assert_eq!(single.chars().count(), MAX_ARCHIVE_WARNING_CHARS);
        assert!(single.starts_with('m'), "{single}");
        assert!(!single.starts_with('\n'), "{single}");
        assert!(!single.contains("已省略"), "{single}");

        let with_second = format_archive_warnings(&[
            warning_line_of_length("m", MAX_ARCHIVE_WARNING_CHARS + 50),
            "second-warning".to_string(),
        ])
        .unwrap();
        assert_eq!(with_second.chars().count(), MAX_ARCHIVE_WARNING_CHARS);
        assert!(with_second.starts_with('m'), "{with_second}");
        assert!(!with_second.starts_with('\n'), "{with_second}");
        assert!(with_second.contains("其余 1 条警告已省略"), "{with_second}");
    }

    #[test]
    fn archive_member_warning_lines_cap_including_member_prefix() {
        let rel = "m".repeat(900);
        let line = archive_member_warning_line(&rel, &"x".repeat(500));
        assert_eq!(line.chars().count(), MAX_ARCHIVE_MEMBER_WARNING_CHARS);
        assert!(line.starts_with(&rel), "{line}");
        assert!(line.contains(": "), "{line}");

        let exact_rel = "d".repeat(500);
        let exact_message = "x".repeat(MAX_ARCHIVE_MEMBER_WARNING_CHARS - 500 - 2);
        let exact = archive_member_warning_line(&exact_rel, &exact_message);
        assert_eq!(exact.chars().count(), MAX_ARCHIVE_MEMBER_WARNING_CHARS);
        assert!(exact.ends_with(&exact_message), "{exact}");

        let long_rel = "n".repeat(MAX_ARCHIVE_MEMBER_WARNING_CHARS);
        let nested = archive_member_warning_line(&long_rel, NESTED_ARCHIVE_NOTE);
        assert_eq!(nested.chars().count(), MAX_ARCHIVE_MEMBER_WARNING_CHARS);
        assert!(!nested.contains(NESTED_ARCHIVE_NOTE), "{nested}");
    }

    #[test]
    fn archive_warning_text_strips_control_and_invisible_characters() {
        let raw = "evil\x1b[31m\u{202e}bidi\tzero\u{200b}width\u{2066}iso\nline";
        let sanitized = sanitize_archive_display_text(raw);
        assert!(
            !sanitized.chars().any(|ch| ch.is_control()),
            "{sanitized:?}"
        );
        for forbidden in ['\u{202e}', '\u{200b}', '\u{2066}', '\u{2028}'] {
            assert!(
                !sanitized.contains(forbidden),
                "{forbidden:?}: {sanitized:?}"
            );
        }

        let line = archive_member_warning_line(
            "bad\x1bname\t\u{202e}",
            &format!("msg\x1b {}", "x".repeat(1_500)),
        );
        assert_eq!(line.chars().count(), MAX_ARCHIVE_MEMBER_WARNING_CHARS);
        assert!(!line.chars().any(|ch| ch.is_control()), "{line:?}");
        assert!(!line.contains('\u{202e}'), "{line:?}");
        assert!(!line.contains('\u{200b}'), "{line:?}");

        let formatted = format_archive_warnings(&[raw.to_string()]).unwrap();
        assert!(
            !formatted.chars().any(|ch| ch.is_control()),
            "{formatted:?}"
        );
        for forbidden in ['\u{202e}', '\u{200b}', '\u{2066}'] {
            assert!(
                !formatted.contains(forbidden),
                "{forbidden:?}: {formatted:?}"
            );
        }
    }

    #[test]
    fn archive_collection_limits_are_flagged_incomplete() {
        let mut incomplete = false;
        let mut warnings = Vec::new();
        apply_archive_collection_limits(
            ArchiveCollection {
                truncated: true,
                total_bytes: 0,
            },
            MAX_ARCHIVE_ENTRIES,
            &mut incomplete,
            &mut warnings,
        );
        assert!(incomplete);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("上限"), "{warnings:?}");
        assert!(warnings[0].contains("200"), "{warnings:?}");

        let mut incomplete = false;
        let mut warnings = Vec::new();
        apply_archive_collection_limits(
            ArchiveCollection {
                truncated: false,
                total_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
            },
            1,
            &mut incomplete,
            &mut warnings,
        );
        assert!(!incomplete);
        assert!(warnings.is_empty());

        let mut incomplete = false;
        let mut warnings = Vec::new();
        apply_archive_collection_limits(
            ArchiveCollection {
                truncated: false,
                total_bytes: MAX_ARCHIVE_EXPANDED_BYTES + 1,
            },
            1,
            &mut incomplete,
            &mut warnings,
        );
        assert!(incomplete);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("超过上限"), "{warnings:?}");
    }

    #[test]
    fn archive_count_mismatch_warning_explains_counts() {
        assert_eq!(archive_count_mismatch_warning(2, 2), None);
        let warning = archive_count_mismatch_warning(4, 2).expect("count mismatch warning");
        assert!(warning.contains('4'), "{warning}");
        assert!(warning.contains('2'), "{warning}");
        assert!(!warning.contains("上限截断"), "{warning}");
    }

    #[test]
    fn archive_count_mismatch_cross_check_sets_incomplete_and_warning() {
        let mut incomplete = false;
        let mut warnings = Vec::new();
        apply_archive_count_cross_check(3, 2, &mut incomplete, &mut warnings);
        assert!(incomplete, "mismatch branch must set extraction_incomplete");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains('3') && warnings[0].contains('2'));

        apply_archive_count_cross_check(2, 2, &mut incomplete, &mut warnings);
        assert_eq!(warnings.len(), 1, "matching counts must not add warnings");
    }

    #[test]
    fn collect_files_rejects_external_file_and_directory_links() {
        let sandbox = TestDirectory::create("archive-link-test");
        let root = sandbox.0.join("root");
        let external = sandbox.0.join("external");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        let regular_file = root.join("inside.txt");
        let external_file = external.join("secret.txt");
        std::fs::write(&regular_file, b"inside").unwrap();
        std::fs::write(&external_file, b"secret").unwrap();

        for result in [
            create_file_link(&external_file, &root.join("external-file-link.txt")),
            create_directory_link(&external, &root.join("external-directory-link")),
        ] {
            if let Err(error) = result {
                if is_symlink_permission_error(&error) {
                    // Windows without Developer Mode may not grant symlink creation.
                    return;
                }
                panic!("failed to create archive safety test link: {error}");
            }
        }

        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let mut files = Vec::new();
        assert_eq!(
            collect_files(
                &canonical_root,
                &canonical_root,
                &mut files,
                MAX_ARCHIVE_ENTRIES,
            ),
            Err(ArchiveCollectionError::UnsafeEntry)
        );
        assert!(
            files.len() <= 1,
            "the collector must reject before exposing external link targets"
        );
    }

    #[test]
    fn collect_files_reports_truncation_and_total_bytes() {
        let sandbox = TestDirectory::create("archive-collect-limit-test");
        let root = sandbox.0.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("one.txt"), b"a").unwrap();
        std::fs::write(root.join("sub/two.txt"), b"bb").unwrap();
        std::fs::write(root.join("sub/three.txt"), b"ccc").unwrap();
        let canonical_root = std::fs::canonicalize(&root).unwrap();

        let mut files = Vec::new();
        let collected = collect_files(&canonical_root, &canonical_root, &mut files, 2).unwrap();
        assert_eq!(files.len(), 2);
        assert!(
            collected.truncated,
            "a third file must be reported as truncated"
        );
        let collected_sum: u64 = files
            .iter()
            .map(|file| std::fs::metadata(file).unwrap().len())
            .sum();
        assert_eq!(collected.total_bytes, collected_sum);
        assert!((3..=5).contains(&collected.total_bytes));

        let mut files = Vec::new();
        let collected = collect_files(&canonical_root, &canonical_root, &mut files, 3).unwrap();
        assert_eq!(files.len(), 3);
        assert!(!collected.truncated);
        assert_eq!(collected.total_bytes, 6);

        let empty = sandbox.0.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let canonical_empty = std::fs::canonicalize(&empty).unwrap();
        let mut files = Vec::new();
        let collected = collect_files(&canonical_empty, &canonical_empty, &mut files, 3).unwrap();
        assert_eq!(
            collected,
            ArchiveCollection {
                truncated: false,
                total_bytes: 0,
            }
        );
    }

    #[test]
    fn windows_archive_missing_message_points_to_bundled_runtime() {
        if !crate::platform::capabilities::is_windows() {
            return;
        }
        let message = archive_tool_missing_message();

        assert!(message.contains("内置压缩包解析组件"));
        assert!(!message.contains("sudo apt install"));
        assert!(!message.contains("p7zip-full"));
    }

    fn inner_ingest_result(
        markdown: Option<&str>,
        warning: Option<&str>,
        extraction_incomplete: bool,
    ) -> IngestResult {
        IngestResult {
            kind: "text".into(),
            basename: "member.txt".into(),
            path: "/tmp/member.txt".into(),
            markdown: markdown.map(str::to_string),
            token_estimate: 0,
            byte_size: 1,
            warning: warning.map(str::to_string),
            extraction_incomplete,
        }
    }

    fn create_zip_from_files(zip_path: &Path, cwd: &Path, members: &[&str]) {
        let mut command = archive_tool_command();
        command
            .arg("a")
            .arg("-tzip")
            .arg(zip_path)
            .args(members)
            .current_dir(cwd);
        let out = command.output().expect("启动 7z 创建测试压缩包失败");
        assert!(
            out.status.success(),
            "7z 创建测试压缩包失败: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            zip_path.is_file(),
            "测试压缩包未生成: {}",
            zip_path.display()
        );
    }

    fn ingest_test_archive(zip_path: &Path) -> IngestResult {
        ingest_archive(
            zip_path,
            zip_path.file_name().unwrap().to_string_lossy().into_owned(),
            zip_path.to_string_lossy().into_owned(),
            std::fs::metadata(zip_path).unwrap().len(),
        )
        .expect("合法压缩包不应被限制拒绝")
    }

    #[test]
    fn failed_inner_member_marks_archive_incomplete() {
        let failed = inner_ingest_result(None, Some("缺工具"), false);
        let (section, incomplete) = archive_member_section("doc.docx", &failed);
        assert!(incomplete, "markdown=None 的内层失败必须视为不完整");
        assert!(section.contains(ARCHIVE_NO_TEXT_PLACEHOLDER));
        assert!(
            !section.contains("⚠️"),
            "逐段正文不再重复 ⚠️ 警告（聚合 warning 统一携带）: {section}"
        );
    }

    #[test]
    fn degraded_inner_member_propagates_incomplete_without_duplicating_warning() {
        let degraded =
            inner_ingest_result(Some("partial values"), Some("部分工作表的值读取失败"), true);
        let (section, incomplete) = archive_member_section("book.xlsx", &degraded);
        assert!(incomplete);
        assert!(section.contains("partial values"));
        assert!(!section.contains("⚠️"));
    }

    #[test]
    fn benign_inner_warning_keeps_archive_complete() {
        let benign = inner_ingest_result(
            Some("GB18030 decoded"),
            Some("已按 GB18030/GBK 转换"),
            false,
        );
        let (section, incomplete) = archive_member_section("note.txt", &benign);
        assert!(!incomplete);
        assert!(section.contains("GB18030 decoded"));
        assert!(!section.contains("⚠️"));
    }

    #[test]
    fn image_placeholder_member_is_not_incomplete() {
        let mut image = inner_ingest_result(None, None, false);
        image.kind = "image".into();
        let (section, incomplete) = archive_member_section("photo.png", &image);
        assert!(!incomplete, "图片占位无正文是预期行为，不算抽取失败");
        assert!(section.contains("(image)"), "{section}");
        assert!(section.contains(ARCHIVE_NO_TEXT_PLACEHOLDER), "{section}");
    }

    #[test]
    fn nested_archive_alone_is_flagged_incomplete_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-nested-only-test");
        let inner_src = sandbox.0.join("inner_src");
        let outer_src = sandbox.0.join("outer_src");
        std::fs::create_dir_all(&inner_src).unwrap();
        std::fs::create_dir_all(&outer_src).unwrap();
        std::fs::write(inner_src.join("inner.txt"), "inner member text 内部文本").unwrap();
        std::fs::write(outer_src.join("outer.txt"), "outer member text 外部文本").unwrap();
        let inner_zip = sandbox.0.join("inner.zip");
        create_zip_from_files(&inner_zip, &inner_src, &["inner.txt"]);
        std::fs::copy(&inner_zip, outer_src.join("nested.zip")).unwrap();
        let outer_zip = sandbox.0.join("outer.zip");
        create_zip_from_files(&outer_zip, &outer_src, &["outer.txt", "nested.zip"]);

        let result = ingest_test_archive(&outer_zip);
        assert!(
            result.extraction_incomplete,
            "仅含健康文本成员 + 未展开嵌套压缩包也必须标记不完整"
        );
        let warning = result.warning.expect("嵌套压缩包应产生聚合警告");
        assert!(warning.contains("nested.zip"), "{warning}");
        assert!(warning.contains(NESTED_ARCHIVE_NOTE), "{warning}");
        let markdown = result.markdown.expect("压缩包应有汇总正文");
        assert!(markdown.contains("outer member text"), "{markdown}");
        assert!(
            !markdown.contains("inner member text"),
            "嵌套压缩包不应被展开: {markdown}"
        );
        assert!(!markdown.contains("⚠️"), "正文不重复警告: {markdown}");
    }

    #[test]
    fn image_and_clean_text_archive_is_complete_without_warning_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-image-only-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("photo.png"), b"\x89PNG\r\n\x1a\nplaceholder-bytes").unwrap();
        std::fs::write(src.join("notes.txt"), "clean text body 正文").unwrap();
        let zip = sandbox.0.join("images.zip");
        create_zip_from_files(&zip, &src, &["photo.png", "notes.txt"]);

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "图片占位不应产生告警");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains(ARCHIVE_NO_TEXT_PLACEHOLDER), "{markdown}");
        assert!(markdown.contains("clean text body"), "{markdown}");
    }

    #[test]
    fn benign_gbk_member_warning_keeps_archive_complete_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-gbk-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("gbk_note.txt"),
            [0xD6, 0xD0, 0xCE, 0xC4, 0xB1, 0xE0, 0xC2, 0xEB],
        )
        .unwrap();
        let zip = sandbox.0.join("gbk.zip");
        create_zip_from_files(&zip, &src, &["gbk_note.txt"]);

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        let warning = result.warning.expect("GBK 转码应保留良性提示");
        assert!(warning.contains("gbk_note.txt:"), "{warning}");
        assert!(warning.contains("GB18030/GBK"), "{warning}");
        assert!(result.markdown.unwrap().contains("中文编码"));
    }

    #[test]
    fn multiple_inner_warnings_and_incomplete_member_all_propagate_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-multi-warning-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("gbk_note.txt"),
            [0xD6, 0xD0, 0xCE, 0xC4, 0xB1, 0xE0, 0xC2, 0xEB],
        )
        .unwrap();
        std::fs::write(src.join("broken.bin"), b"\x00\x01\xff\xfebinary").unwrap();
        let zip = sandbox.0.join("mixed.zip");
        create_zip_from_files(&zip, &src, &["gbk_note.txt", "broken.bin"]);

        let result = ingest_test_archive(&zip);
        assert!(result.extraction_incomplete, "二进制未读成员应标记不完整");
        let warning = result.warning.expect("多个内层警告应聚合");
        assert!(warning.contains("gbk_note.txt:"), "{warning}");
        assert!(warning.contains("GB18030/GBK"), "{warning}");
        assert!(warning.contains("broken.bin:"), "{warning}");
        assert!(warning.contains("不支持的文件类型(二进制)"), "{warning}");
        assert_eq!(warning.lines().count(), 2, "警告不应丢失或重复: {warning}");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("中文编码"), "{markdown}");
        assert!(!markdown.contains("⚠️"), "{markdown}");
    }

    #[test]
    fn duplicate_archive_member_names_preserve_both_contents_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-duplicate-names-test");
        let zip = sandbox.0.join("dup.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('same.txt', 'first-duplicate-body-111')\n",
            "    z.writestr('same.txt', 'second-duplicate-body-222')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("启动 Python 创建重复名 zip 失败");
        assert!(
            out.status.success(),
            "Python 创建重复名 zip 失败: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(zip.is_file());

        let result = ingest_test_archive(&zip);
        let markdown = result.markdown.as_ref().unwrap();
        assert!(markdown.contains("first-duplicate-body-111"), "{markdown}");
        assert!(markdown.contains("second-duplicate-body-222"), "{markdown}");
        assert!(markdown.contains("含 2 个文件"), "{markdown}");
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
    }

    #[test]
    fn explicit_directory_entries_do_not_trigger_count_mismatch_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-dir-entry-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(src.join("subdir")).unwrap();
        std::fs::write(src.join("subdir/inner.txt"), "inside subdir text").unwrap();
        let zip = sandbox.0.join("with_dir.zip");
        create_zip_from_files(&zip, &src, &["subdir"]);

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(
            result.warning, None,
            "目录项不计入文件数，不应误报数量不一致"
        );
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("inside subdir text"), "{markdown}");
        assert!(markdown.contains("含 1 个文件"), "{markdown}");
    }
    #[test]
    fn finder_metadata_members_are_skipped_without_false_incomplete_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-finder-metadata-test");
        let zip = sandbox.0.join("finder.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('report.txt', 'clean report body')\n",
            "    z.writestr('sub/info.txt', 'subdirectory info body')\n",
            "    z.writestr('.DS_Store', '\\x00\\x01desktop')\n",
            "    z.writestr('__MACOSX/._report.txt', 'appledouble junk')\n",
            "    z.writestr('__MACOSX/._fake.docx', 'not a real docx')\n",
            "    z.writestr('Thumbs.db', '\\x00thumb')\n",
            "    z.writestr('desktop.ini', 'junk ini')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create Finder-style zip");
        assert!(
            out.status.success(),
            "Python zip creation failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("clean report body"), "{markdown}");
        assert!(markdown.contains("subdirectory info body"), "{markdown}");
        assert!(markdown.contains("含 2 个文件"), "{markdown}");
        assert!(!markdown.contains("__MACOSX"), "{markdown}");
        assert!(!markdown.contains(".DS_Store"), "{markdown}");
    }

    #[test]
    fn archive_list_stats_handles_real_7z_comment_and_newline_member() {
        if !system_tools().sevenzip {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-7z-slt-real-test");
        let zip = sandbox.0.join("spoof.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.comment = b'note\\nPath = fake_member.txt\\nSize = 99999999999\\n'\n",
            "    z.writestr('a.txt', 'hello')\n",
            "    z.writestr('dir\\nPath = fake_dir\\nFolder = +/b.txt', 'world')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python for spoof zip");
        assert!(out.status.success());

        let stats = archive_list_stats(&zip).unwrap();
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        assert_eq!(stats.total_bytes, 10, "{stats:?}");
    }

    #[test]
    fn archive_list_stats_parses_zip_comment_with_legacy_separator() {
        if !system_tools().sevenzip {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-7z-comment-separator-test");
        let zip = sandbox.0.join("comment.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.comment = b'x\\n----------\\n'\n",
            "    z.writestr('first.bin', b'A' * 1000)\n",
            "    z.writestr('second.txt', b'B' * 5)\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python for comment separator zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let stats = archive_list_stats(&zip).unwrap();
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        assert_eq!(stats.total_bytes, 1005, "{stats:?}");
        assert!(
            check_archive_limits(2048, stats.entries, stats.total_bytes).is_ok(),
            "the large first member must be visible to check_archive_limits"
        );
    }

    #[test]
    fn duplicate_metadata_members_are_skipped_consistently_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-duplicate-metadata-test");
        let zip = sandbox.0.join("dup-metadata.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('report.txt', 'clean report body')\n",
            "    z.writestr('.DS_Store', '\\x00d1')\n",
            "    z.writestr('.DS_Store', '\\x00d2')\n",
            "    z.writestr('Thumbs.db', '\\x00t1')\n",
            "    z.writestr('Thumbs.db', '\\x00t2')\n",
            "    z.writestr('desktop.ini', 'i1')\n",
            "    z.writestr('desktop.ini', 'i2')\n",
            "    z.writestr('__MACOSX/._report.txt', 'appledouble junk')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create duplicate metadata zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("clean report body"), "{markdown}");
        assert!(markdown.contains("含 1 个文件"), "{markdown}");
        for junk in ["appledouble junk", ".DS_Store", "Thumbs", "desktop"] {
            assert!(
                !markdown.contains(junk),
                "metadata leaked: {junk}\n{markdown}"
            );
        }
    }

    #[test]
    fn real_file_under_macosx_is_ingested_and_reported_complete_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-macosx-real-file-test");
        let zip = sandbox.0.join("macosx-real.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('report.txt', 'clean report body')\n",
            "    z.writestr('__MACOSX/real.txt', 'real macosx body')\n",
            "    z.writestr('__MACOSX/._report.txt', 'appledouble junk')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create __MACOSX zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.unwrap();
        assert!(markdown.contains("clean report body"), "{markdown}");
        assert!(markdown.contains("real macosx body"), "{markdown}");
        assert!(markdown.contains("含 2 个文件"), "{markdown}");
        assert!(!markdown.contains("appledouble junk"), "{markdown}");
    }
}
