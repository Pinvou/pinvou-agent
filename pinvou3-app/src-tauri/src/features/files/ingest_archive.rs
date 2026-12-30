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

    // 预检：解压前就用 7z 列表拦截压缩炸弹。
    match archive_list_stats(path) {
        Ok((count, total)) => {
            check_archive_limits(byte_size, count, total)?;
        }
        Err(e) if e == ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE => {
            return Err(AttachmentLimitViolation::ArchiveExpandedTooLarge {
                archive_byte_size: byte_size,
                expanded_bytes: u64::MAX,
                max_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
            });
        }
        Err(e) => return Ok(mk_err(format!("压缩包内容读取失败: {e}"))),
    }

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmpdir = std::env::temp_dir().join(format!("pinvou3-archive-{ts}"));
    if let Err(e) = std::fs::create_dir_all(&tmpdir) {
        return Ok(mk_err(format!("创建临时目录失败: {e}")));
    }

    // 解压上限 100 MiB，300s 预算覆盖慢盘上的解压；卡死的 7z（畸形包、
    // 杀软占用）按超时 kill-tree，上传不再永久转圈（同 pdftotext 的兜底）。
    let extract = crate::platform::process::output_with_timeout_and_kill_tree(
        {
            let mut command = archive_tool_command();
            command
                .arg("x")
                .arg("-y")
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
        let _ = std::fs::remove_dir_all(&tmpdir);
        return Ok(mk_err(format!("7z 解压失败: {detail}")));
    }

    // 递归收集文件，对每个调主 ingest；嵌套压缩包不展开。
    let canonical_tmpdir = match std::fs::canonicalize(&tmpdir) {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&tmpdir);
            return Ok(mk_err(format!("解析临时目录失败: {e}")));
        }
    };
    let mut files = Vec::new();
    if collect_files(
        &canonical_tmpdir,
        &canonical_tmpdir,
        &mut files,
        MAX_ARCHIVE_ENTRIES,
    )
    .is_err()
    {
        let _ = std::fs::remove_dir_all(&tmpdir);
        return Err(AttachmentLimitViolation::ArchiveUnsafeEntry {
            archive_byte_size: byte_size,
        });
    }

    let mut sections = Vec::new();
    // Member partial-extraction warnings must be aggregated onto the outer
    // result (review P2): an archive holding "readable sheet + skipped sheet"
    // members would otherwise be stored as a complete document
    // (parse_complete=1), the downgrade guard would then let its reimport
    // through, and the incomplete body would replace a known-complete index.
    let mut member_partial_warnings = Vec::new();
    for f in &files {
        let rel = f
            .strip_prefix(&canonical_tmpdir)
            .unwrap_or(f)
            .to_string_lossy()
            .to_string();
        let ext = f
            .extension()
            .and_then(|e| e.to_str())
            .map(|s| s.to_ascii_lowercase())
            .unwrap_or_default();
        if classify(&ext) == "archive" {
            sections.push(format!("### {rel}\n⚠️ 嵌套压缩包，未展开（防套娃）\n"));
            continue;
        }
        let r = ingest(f);
        for w in &r.partial_warnings {
            // Prefix with the member's relative path: after aggregation it
            // must stay traceable which member is incomplete.
            member_partial_warnings.push(format!("{rel}: {w}"));
        }
        // Round-1061 review P2: a body-less extraction of a supported member
        // is a FAILED extraction, not a mere accuracy hint — its content is
        // absent from the aggregated body, so the archive itself must be
        // classified partial. Without this, a same-path reimport whose
        // member regressed (e.g. a scanned PDF whose OCR now yields nothing)
        // reads as complete, the partial-over-complete downgrade guard lets
        // it through, and the new chunks silently replace a known-complete
        // index with the member's text gone. Ordinary accuracy hints (a
        // `warning` carried alongside a real body, e.g. the OCR-accuracy
        // caveat) stay separate: only the body-less classification lands
        // here, on top of the member's own partial hints above.
        if member_extraction_failed(&r) {
            member_partial_warnings.push(member_failure_entry(&rel, &r));
        }
        let body = match (&r.markdown, &r.warning) {
            (Some(md), _) => md.clone(),
            (None, Some(w)) => format!("⚠️ {w}"),
            (None, None) => "(无文本内容)".to_string(),
        };
        sections.push(format!("### {rel} ({})\n{body}\n", r.kind));
    }
    let _ = std::fs::remove_dir_all(&tmpdir);

    if sections.is_empty() {
        return Ok(mk_err("压缩包为空或无可识别文件".into()));
    }
    let content = format!(
        "压缩包 {} 含 {} 个文件：\n\n{}",
        basename,
        files.len(),
        sections.join("\n")
    );
    // with_markdown zeroes partial_warnings; member warnings are backfilled
    // here (this field only — the markdown/warning semantics match the
    // existing archive result).
    let mut result = IngestResult::with_markdown("archive", &basename, path, byte_size, content);
    result.partial_warnings = aggregate_member_warnings(member_partial_warnings);
    Ok(result)
}

/// Kinds whose archive-member extraction is expected to produce a body. The
/// complementary kinds carry no archive-level body by design — `image`
/// members are handled by vision, `media` by an explicit unsupported
/// placeholder, `binary`/`secret` by a deliberate refusal — so their empty
/// body must not classify the archive partial.
fn member_body_expected(kind: &str) -> bool {
    !matches!(kind, "image" | "media" | "binary")
}

/// Round-1061 review P2 classification (pure function): a member result with
/// no markdown and a failure warning on a body-expected kind is a failed
/// extraction of a supported member.
fn member_extraction_failed(r: &IngestResult) -> bool {
    r.markdown.is_none() && r.warning.is_some() && member_body_expected(&r.kind)
}

/// Aggregated entry for a failed member: member-prefixed and single-line, so
/// it stays traceable and compact inside the archive document's
/// `parse_warnings` (member warnings may embed multi-line subprocess output).
/// Bounded to the same per-entry budget as the office skipped-sheet details.
fn member_failure_entry(rel: &str, r: &IngestResult) -> String {
    let warning = r.warning.as_deref().unwrap_or_default();
    let collapsed: String = warning
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(300)
        .collect();
    format!("{rel}: member extraction failed: {collapsed}")
}

/// Cap on member warnings aggregated into the archive document's
/// `parse_warnings`: each member warning carries the member path prefix, and
/// over-cap entries are truncated to end with a single trailing count entry
/// so "there is more" stays perceivable (parse_warnings is a JSON text column
/// on the single-document row; unbounded, a large archive would blow it up).
const ARCHIVE_MEMBER_WARNING_CAP: usize = 20;

/// Aggregation of member partial-extraction warnings (pure function):
/// truncates to [`ARCHIVE_MEMBER_WARNING_CAP`], appending a trailing count
/// entry when truncated; returns the input verbatim below the cap.
fn aggregate_member_warnings(mut warnings: Vec<String>) -> Vec<String> {
    let total = warnings.len();
    if total > ARCHIVE_MEMBER_WARNING_CAP {
        warnings.truncate(ARCHIVE_MEMBER_WARNING_CAP);
        warnings.push(format!(
            "...and {} more member partial-extraction warning(s) truncated",
            total - ARCHIVE_MEMBER_WARNING_CAP
        ));
    }
    warnings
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

/// `7z l -slt` 列出条目，返回 (文件数, 解压后总字节)。用于解压前的炸弹预检。
/// 带 kill-tree 超时兜底：列目录是短命令，卡死即按超时失败。
fn archive_list_stats(path: &Path) -> Result<(usize, u64), String> {
    let mut command = archive_tool_command();
    command.arg("l").arg("-slt").arg(path);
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

fn parse_archive_list_stats(text: &str) -> Result<(usize, u64), String> {
    let mut total = 0_u64;
    for value in text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("Size = "))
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
        total = total
            .checked_add(size)
            .ok_or_else(|| ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())?;
    }
    // `-slt` 的第一个 "Path =" 块是归档自身，扣掉。
    let paths = text
        .lines()
        .filter(|l| l.trim_start().starts_with("Path = "))
        .count();
    Ok((paths.saturating_sub(1), total))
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveCollectionError {
    UnsafeEntry,
}

fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
    limit: usize,
) -> Result<(), ArchiveCollectionError> {
    if out.len() >= limit {
        return Ok(());
    }
    let rd = std::fs::read_dir(dir).map_err(|_| ArchiveCollectionError::UnsafeEntry)?;
    for entry in rd {
        if out.len() >= limit {
            return Ok(());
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
            collect_files(root, &canonical_path, out, limit)?;
        } else if metadata.is_file() {
            out.push(canonical_path);
        }
    }
    Ok(())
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

    /// Value tripwire for the member-warning aggregate bound (round-1061
    /// review P2): the behavioral test below is cap-relative, so hold the
    /// shipped cap literally too.
    #[test]
    fn archive_member_warning_cap_holds_shipped_value() {
        assert_eq!(ARCHIVE_MEMBER_WARNING_CAP, 20);
    }

    /// Round-1061 review P2: a body-less extraction of a supported member is
    /// a failed extraction, while the by-design no-body kinds (image/media/
    /// binary — vision, unsupported placeholder, deliberate refusal) and any
    /// result that produced a body stay out of the classification.
    #[test]
    fn member_failure_classification_keeps_by_design_kinds_out() {
        fn result(kind: &str, markdown: Option<&str>, warning: Option<&str>) -> IngestResult {
            IngestResult {
                kind: kind.into(),
                basename: "m".into(),
                path: "/tmp/m".into(),
                markdown: markdown.map(str::to_string),
                token_estimate: 0,
                byte_size: 1,
                warning: warning.map(str::to_string),
                partial_warnings: Vec::new(),
            }
        }

        // The reviewer's shape: a scanned PDF whose OCR yields nothing.
        let zero_text_pdf = result("pdf", None, Some("扫描件 OCR 未识别到文字"));
        assert!(
            member_extraction_failed(&zero_text_pdf),
            "{zero_text_pdf:?}"
        );
        // Other supported extraction lanes fail the same way when their tool
        // is missing or the payload is unreadable.
        for kind in [
            "text", "pdf", "docx", "odt", "doc", "pptx", "xlsx", "eml", "missing", "oversize",
        ] {
            assert!(
                member_body_expected(kind),
                "a {kind} member must be body-expected"
            );
            assert!(
                member_extraction_failed(&result(kind, None, Some("boom"))),
                "a body-less {kind} member with a warning is a failed extraction"
            );
        }

        // Accuracy hints ride alongside a real body: never a failure.
        assert!(!member_extraction_failed(&result(
            "pdf",
            Some("正文"),
            Some("扫描件 PDF，内容由 OCR 提取，可能有识别误差")
        )));
        // Success without warnings is not a failure either.
        assert!(!member_extraction_failed(&result(
            "text",
            Some("正文"),
            None
        )));

        // By-design no-body kinds must not classify the archive partial.
        for kind in ["image", "media", "binary"] {
            assert!(
                !member_body_expected(kind),
                "a {kind} member has no archive-level body by design"
            );
            assert!(
                !member_extraction_failed(&result(kind, None, Some("占位"))),
                "a {kind} member placeholder must not be a failed extraction"
            );
        }
        // A missing warning (placeholder shape) is not a failure on any kind.
        assert!(!member_extraction_failed(&result("pdf", None, None)));
    }

    /// The failed-member entry stays traceable (member-prefixed), single-line
    /// (control characters collapsed) and bounded (300 chars), so a member
    /// warning that embeds subprocess output cannot blow up the aggregated
    /// parse_warnings row.
    #[test]
    fn member_failure_entry_is_prefixed_single_line_and_bounded() {
        let r = IngestResult::warning(
            "pdf",
            "m.pdf",
            Path::new("/tmp/m.pdf"),
            1,
            "pdftotext 退出码 Some(1):\n语法错误: 多行\n输出",
        );
        let entry = member_failure_entry("doc/broken.pdf", &r);
        assert!(
            entry.starts_with("doc/broken.pdf: member extraction failed: "),
            "{entry}"
        );
        assert!(!entry.contains('\n') && !entry.contains('\r'), "{entry}");
        assert!(entry.contains("语法错误: 多行 输出"), "{entry}");

        let long = "x".repeat(400);
        let r = IngestResult::warning("pdf", "m.pdf", Path::new("/tmp/m.pdf"), 1, long);
        let entry = member_failure_entry("broken.pdf", &r);
        assert_eq!(
            entry.chars().count(),
            "broken.pdf: member extraction failed: ".chars().count() + 300,
            "the embedded warning must be truncated to 300 chars"
        );
    }

    /// Round-1061 review P2: member partial-extraction warnings aggregated on
    /// the outer archive result stay bounded, keep a visible tail count when
    /// truncated, and pass entries through verbatim below the cap.
    #[test]
    fn member_warning_aggregation_is_bounded_with_visible_tail() {
        let under = aggregate_member_warnings(vec!["a.xlsx: 部分工作表".to_string()]);
        assert_eq!(under, vec!["a.xlsx: 部分工作表".to_string()]);

        let at_cap: Vec<String> = (0..ARCHIVE_MEMBER_WARNING_CAP)
            .map(|i| format!("m{i}.xlsx: w"))
            .collect();
        assert_eq!(aggregate_member_warnings(at_cap.clone()), at_cap);

        let over: Vec<String> = (0..ARCHIVE_MEMBER_WARNING_CAP + 3)
            .map(|i| format!("m{i}.xlsx: w"))
            .collect();
        let aggregated = aggregate_member_warnings(over);
        assert_eq!(
            aggregated.len(),
            ARCHIVE_MEMBER_WARNING_CAP + 1,
            "{aggregated:?}"
        );
        assert!(
            aggregated[ARCHIVE_MEMBER_WARNING_CAP].contains("3 more"),
            "the tail must disclose the dropped count: {aggregated:?}"
        );
        assert!(
            aggregated
                .iter()
                .take(ARCHIVE_MEMBER_WARNING_CAP)
                .all(|w| w.ends_with(": w")),
            "{aggregated:?}"
        );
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
            "Path = archive.zip\nSize = 0\n\nPath = first.bin\nSize = {}\n\nPath = second.bin\nSize = 1\n",
            u64::MAX
        );

        assert_eq!(
            parse_archive_list_stats(&listing),
            Err(ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())
        );

        let unrepresentable_size =
            "Path = archive.zip\nSize = 0\n\nPath = huge.bin\nSize = 18446744073709551616\n";
        assert_eq!(
            parse_archive_list_stats(unrepresentable_size),
            Err(ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())
        );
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
    fn windows_archive_missing_message_points_to_bundled_runtime() {
        if !crate::platform::capabilities::is_windows() {
            return;
        }
        let message = archive_tool_missing_message();

        assert!(message.contains("内置压缩包解析组件"));
        assert!(!message.contains("sudo apt install"));
        assert!(!message.contains("p7zip-full"));
    }
}
