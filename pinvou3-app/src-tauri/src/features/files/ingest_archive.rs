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
    let mut warnings: Vec<String> = Vec::new();
    let mut extraction_incomplete = false;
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
            extraction_incomplete = true;
            warnings.push(format!("{rel}: {NESTED_ARCHIVE_NOTE}"));
            sections.push(format!("### {rel}\n({NESTED_ARCHIVE_NOTE})\n"));
            continue;
        }
        let r = ingest(f);
        if let Some(w) = &r.warning {
            warnings.push(format!("{rel}: {w}"));
        }
        let (section, member_incomplete) = archive_member_section(&rel, &r);
        if member_incomplete {
            extraction_incomplete = true;
        }
        sections.push(section);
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
    let token_estimate = super::estimate_tokens(&content);
    Ok(IngestResult {
        kind: "archive".into(),
        basename,
        path: path_str,
        markdown: Some(content),
        token_estimate,
        byte_size,
        warning: (!warnings.is_empty()).then(|| warnings.join("\n")),
        extraction_incomplete,
    })
}

fn archive_member_section(rel: &str, result: &IngestResult) -> (String, bool) {
    let body = match &result.markdown {
        Some(markdown) => markdown.clone(),
        None => ARCHIVE_NO_TEXT_PLACEHOLDER.to_string(),
    };
    (
        format!("### {rel} ({})\n{body}\n", result.kind),
        // 内层失败（如缺工具/无法抽取/损坏编码）常是 markdown=None + warning，
        // 不能只依赖 extraction_incomplete，需一并视为不完整。但图片成员是良性
        // 占位（IngestResult::placeholder：markdown=None、warning=None，看图由
        // image_analyze 另行完成），并非抽取失败——「无正文」且「无警告」时不
        // 标记，避免一包健康图片把整包误判成不完整。警告统一进聚合 warning，
        // 不在每段正文重复 ⚠️（避免双份/措辞漂移）。
        result.extraction_incomplete || (result.markdown.is_none() && result.warning.is_some()),
    )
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
    fn image_placeholder_member_does_not_flag_archive_incomplete() {
        // 图片成员走 IngestResult::placeholder（markdown=None、warning=None、
        // extraction_incomplete=false）：看图由 image_analyze 另行完成，不是
        // 抽取失败，不得把整包标记为不完整。
        let placeholder =
            IngestResult::placeholder("image", "photo.png", Path::new("/tmp/photo.png"), 64);
        let (section, incomplete) = archive_member_section("photo.png", &placeholder);
        assert!(
            !incomplete,
            "良性图片占位（无警告）不得视为不完整: {section}"
        );
        assert!(section.contains(ARCHIVE_NO_TEXT_PLACEHOLDER));
        assert!(!section.contains("⚠️"));
    }

    /// 标准 1x1 PNG（67 字节），仅用于让成员具备合法图片扩展名——图片摄入
    /// 只登记元数据、不解码像素，但真实 PNG 头让用例语义自明。
    fn minimal_png_bytes() -> &'static [u8] {
        &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ]
    }

    /// 端到端：一包健康图片必须保持「完整 + 无警告」。图片成员是良性占位
    /// （markdown=None、warning=None，看图交给 image_analyze），回归点是
    /// 旧条件「无正文即视为不完整」把这类整包误标成抽取不完整。
    #[test]
    fn image_only_archive_stays_complete_without_warnings() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-image-test");
        let png = sandbox.0.join("photo.png");
        std::fs::write(&png, minimal_png_bytes()).unwrap();
        let outer_zip = sandbox.0.join("outer.zip");
        let _ = std::process::Command::new("7z")
            .arg("a")
            .arg(&outer_zip)
            .arg(&png)
            .output();
        if !outer_zip.exists() {
            return;
        }
        let result = ingest_archive(
            &outer_zip,
            "outer.zip".into(),
            outer_zip.to_string_lossy().into_owned(),
            std::fs::metadata(&outer_zip).unwrap().len(),
        )
        .expect("合法压缩包不应被限制拒绝");
        assert!(
            !result.extraction_incomplete,
            "纯图片成员的压缩包必须保持完整: warning={:?}",
            result.warning
        );
        assert!(
            result.warning.is_none(),
            "良性图片成员不得聚合出 ⚠ 警告: {:?}",
            result.warning
        );
        let markdown = result.markdown.expect("压缩包应有汇总正文");
        assert!(markdown.contains("photo.png"), "{markdown}");
    }

    #[test]
    fn nested_archive_and_failed_members_are_flagged_end_to_end() {
        if !system_tools().sevenzip {
            return;
        }
        let sandbox = TestDirectory::create("archive-flags-test");
        let blob = sandbox.0.join("blob.bin");
        std::fs::write(&blob, b"\x00\x01binary").unwrap();
        let inner_zip = sandbox.0.join("inner.zip");
        let _ = std::process::Command::new("7z")
            .arg("a")
            .arg(&inner_zip)
            .arg(&blob)
            .output();
        if !inner_zip.exists() {
            return;
        }
        let outer_zip = sandbox.0.join("outer.zip");
        let nested = sandbox.0.join("nested.zip");
        std::fs::copy(&inner_zip, &nested).unwrap();
        let _ = std::process::Command::new("7z")
            .arg("a")
            .arg(&outer_zip)
            .arg(&blob)
            .arg(&nested)
            .output();
        if !outer_zip.exists() {
            return;
        }
        let result = ingest_archive(
            &outer_zip,
            "outer.zip".into(),
            outer_zip.to_string_lossy().into_owned(),
            std::fs::metadata(&outer_zip).unwrap().len(),
        )
        .expect("合法压缩包不应被限制拒绝");
        assert!(
            result.extraction_incomplete,
            "内层失败/嵌套压缩包必须标记不完整"
        );
        let warning = result.warning.expect("应聚合内层与嵌套警告");
        assert!(warning.contains("嵌套压缩包未展开（防套娃）"), "{warning}");
        assert!(warning.contains("blob.bin"), "{warning}");
        let markdown = result.markdown.expect("压缩包应有汇总正文");
        assert!(!markdown.contains("⚠️"), "正文不重复警告: {markdown}");
    }
}
