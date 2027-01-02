//! 压缩包摄入（.zip/.rar/.7z）：7z 解压 + 递归 ingest 成员文件。
//!
//! 解压前先用 `7z l -slt` 做压缩炸弹预检（条目数 + 解压后总字节），通过后解压到
//! 唯一临时目录，对每个成员递归调用 facade 主 [`ingest`]，汇总成 markdown。
//! 嵌套压缩包不再展开（防套娃炸弹）。
//!
//! [`ingest`]: super::ingest

use std::collections::{BTreeMap, HashSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use super::ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE;
use super::AttachmentLimitViolation;
use super::IngestResult;
use super::classify;
use super::ingest;
use super::ingest_deps::{archive_tool_command, system_tools};
use super::is_invisible_format_char;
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
    // The listing also provides the rename evidence for the post-extraction
    // metadata filter (see ArchiveListing).
    let listing = match archive_listing(path) {
        Ok(listing) => {
            check_archive_limits(byte_size, listing.stats.entries, listing.stats.total_bytes)?;
            listing
        }
        Err(e) if e == ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE => {
            return Err(AttachmentLimitViolation::ArchiveExpandedTooLarge {
                archive_byte_size: byte_size,
                expanded_bytes: u64::MAX,
                max_bytes: MAX_ARCHIVE_EXPANDED_BYTES,
            });
        }
        Err(e) => {
            // 7z 的 stderr / 平台错误会内嵌成员名等档案内容，透传前必须消毒。
            return Ok(mk_err(format!(
                "压缩包内容读取失败: {}",
                sanitize_archive_error_detail(&e)
            )));
        }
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
        // 7z 解压失败输出会内嵌成员名（CRC 错误按名报因），透传前必须消毒。
        return Ok(mk_err(format!(
            "7z 解压失败: {}",
            sanitize_archive_error_detail(&detail)
        )));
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
    // incomplete when their content cannot be represented. Classification is
    // path-associated: the listed member order is replayed through the `-aou`
    // collision model so each extracted file is judged by the stored member
    // that actually produced it — a generated copy of directory A's metadata
    // stays droppable even when directory B independently stores a numbered
    // name, and a stored numbered member survives its own collision rename.
    // The companion-name classification is evidence, not verdict: a stored
    // `._X` member drops only when the extracted bytes really are AppleDouble
    // (`._X` beside `notes/Draft.md` can be the user's own ordinary text —
    // a literally named file on Linux, or a note archived alongside its twin),
    // and such a kept member is added back to the expected count so the
    // cross-check stays honest (round-33 review P2). A kept junk member only
    // trips the count warning; a wrongly dropped one would silently lose
    // content.
    let extracted_metadata = predict_extracted_metadata(&listing.file_members);
    let mut recovered_non_metadata = 0usize;
    let files: Vec<PathBuf> = files
        .into_iter()
        .filter(|file| {
            let rel = file.strip_prefix(&canonical_tmpdir).unwrap_or(file);
            if !is_extracted_metadata_copy(rel, &extracted_metadata) {
                return true;
            }
            if extracted_member_is_appledouble_companion(rel, file) {
                return false;
            }
            recovered_non_metadata += 1;
            true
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

    // 计数交叉核对先于空包判定：预检列出过非元数据成员而一个文件都没收集
    // 到时，汇总必须如实携带「预检列出 X 个，实际收集 0 个」的失配 warning
    // （extraction_incomplete），而不是把真实成员的存在覆盖成「压缩包为空」
    // ——后者的语义只属于真空列表（条目为 0 或全部是目录/元数据成员）。
    let expected_files = listing
        .stats
        .file_entries
        .saturating_sub(listing.stats.metadata_file_entries)
        // A `._X` member the byte gate proved to be ordinary content was
        // misclassified by the listing pass and is delivered below: it
        // counts back into the expected total (round-33 review P2).
        .saturating_add(recovered_non_metadata);
    if sections.is_empty() && expected_files == 0 {
        return Ok(mk_err("压缩包为空或无可识别文件".into()));
    }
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
/// 7z stderr / 平台错误 detail 进入拒绝原因前的截断上限：detail 会内嵌成员名
/// 等档案内容，消毒后仍可能很长；2 KiB 足够定位原因且保持 prompt 友好。
const MAX_ARCHIVE_ERROR_DETAIL_CHARS: usize = 2_048;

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

/// 7z 的 stderr / 平台错误 detail 会内嵌成员名等档案内容（CRC 错误按名报因、
/// 路径回显），进入面向用户的拒绝原因前必须与成员名同等消毒（ESC/双向/
/// 零宽/标签字符/变体选择符剥离），并截断到 [`MAX_ARCHIVE_ERROR_DETAIL_CHARS`]。
fn sanitize_archive_error_detail(detail: &str) -> String {
    truncate_archive_text(
        &sanitize_archive_display_text(detail),
        MAX_ARCHIVE_ERROR_DETAIL_CHARS,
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

/// Whether an extracted file's associated stored member is desktop metadata.
/// Association comes from replaying the listing through the `-aou` collision
/// model ([`predict_extracted_metadata`]); a file whose path is missing from
/// the map (extraction reality diverging from the listing model, e.g. a
/// filesystem-sanitized name) is kept — a kept junk member only trips the
/// count cross-check warning, while a wrongly dropped stored member would
/// silently lose content.
fn is_extracted_metadata_copy(file: &Path, association: &BTreeMap<String, bool>) -> bool {
    let rel = file.to_string_lossy().replace('\\', "/");
    association
        .get(&rel.to_ascii_lowercase())
        .copied()
        .unwrap_or(false)
}

/// The AppleDouble family magic (AppleSS 1.0): every real `._X` companion
/// file starts with `00 05 16 07`.
const APPLEDUBLE_MAGIC: [u8; 4] = [0x00, 0x05, 0x16, 0x07];

/// Whether an extracted, name-classified metadata member really is
/// AppleDouble. Only the `._`-leaf family is byte-gated: the fixed junk
/// leaves (`.DS_Store`/`Thumbs.db`/`desktop.ini`) stay unconditional — they
/// are never user documents and their real formats carry other magic.
fn extracted_member_is_appledouble_companion(rel: &Path, file: &Path) -> bool {
    let normalized = rel.to_string_lossy().replace('\\', "/");
    let leaf = normalized.rsplit('/').next().unwrap_or(&normalized);
    if !leaf.starts_with("._") {
        // A fixed junk leaf (or its `-aou`-renamed copy): classification came
        // from the unconditional leaf rule, not companion evidence.
        return true;
    }
    let mut magic = [0u8; 4];
    match std::fs::File::open(file) {
        Ok(mut handle) => match handle.read_exact(&mut magic) {
            Ok(()) => magic == APPLEDUBLE_MAGIC,
            // A stub shorter than the magic header is not a valid AppleDouble
            // companion either — keep it (the content-preservation direction;
            // the count cross-check accounts for the recovery).
            Err(_) => false,
        },
        Err(_) => false,
    }
}

/// Replay the listed stored members in archive order through the `-aou`
/// collision rules and map each predicted extracted path to whether its
/// stored member is desktop metadata. `-aou` renames a member only when its
/// target path already exists in the fresh extraction directory at that
/// member's turn, so the collision order is fully determined by the listing,
/// and the rename itself is 7-Zip's `AutoRenamePath`
/// (`CPP/7zip/Common/FilePathAutoRename.cpp`, verified against 26.01):
/// the `_<n>` counter is inserted before the extension only when the last
/// dot sits AFTER the last path separator and not directly behind it
/// (`desktop.ini` → `desktop_1.ini`, `report.bak.txt` → `report.bak_1.txt`,
/// but `A/.DS_Store` → `A/.DS_Store_1` — a leading dot is not an extension
/// split), and the counter is found by a binary search over `[1, 2^30]` on
/// the existing-candidate predicate — NOT the first free suffix. With a
/// stored `desktop_2.ini` occupying only that slot, a duplicate
/// `desktop.ini` therefore lands on `desktop_3.ini`: first-free modeling
/// predicted `desktop_1.ini`, so the real `desktop_1.ini` member was
/// associated with metadata, dropped, and the generated junk copy retained
/// at a path the map did not cover — counts agreed and ordinary content was
/// silently lost (round-16 review P2). Candidates are compared
/// case-insensitively because `-aou` also treats case-differing names as
/// collisions. This still models the cross-directory shapes a leaf-name
/// heuristic cannot: `A/desktop.ini` ×2 generates `A/desktop_1.ini` (still
/// metadata) while a stored `B/desktop_1.ini` keeps its own name (ordinary),
/// and a stored `desktop_1.ini` after the generated copy is itself renamed
/// to `desktop_1_1.ini` (ordinary content that must survive). When even the
/// searched candidate is occupied, 26.01 fails the member with "Cannot
/// create file with auto name" and no file is produced: no association is
/// registered and the count cross-check reports the omission.
fn predict_extracted_metadata(stored_members: &[ArchiveStoredMember]) -> BTreeMap<String, bool> {
    let mut occupied: HashSet<String> = HashSet::with_capacity(stored_members.len());
    let mut association = BTreeMap::new();
    for member in stored_members {
        let target = member.path.clone();
        let final_path = if occupied.contains(&target.to_ascii_lowercase()) {
            auto_rename_like_seven_zip(&target, &occupied)
        } else {
            Some(target.clone())
        };
        let Some(final_path) = final_path else {
            continue;
        };
        let key = final_path.to_ascii_lowercase();
        occupied.insert(key.clone());
        association.insert(key, member.is_metadata);
    }
    association
}

/// 7-Zip 26.01 `AutoRenamePath` port
/// (`CPP/7zip/Common/FilePathAutoRename.cpp#L20-L45`). `path` is the full
/// stored path with separators normalized to `/` (7-Zip's
/// `ReverseFind_PathSepar` sees the platform separator, which the
/// extraction directory uses too). Returns the renamed path, or `None` when
/// even the binary-search result is occupied — 7-Zip fails the member in
/// that case instead of extracting anything.
fn auto_rename_like_seven_zip(path: &str, occupied: &HashSet<String>) -> Option<String> {
    // Extension split mirrors `dotPos > slashPos + 1`: the dot must exist,
    // sit after the last path separator, and not directly follow it — a
    // leading-dot file name (`.DS_Store`, `A/.DS_Store`) has no extension
    // and keeps the counter at the end of the whole name.
    let stem_extension = match path.rfind('.') {
        Some(dot) => match path.rfind('/') {
            Some(slash) if dot > slash + 1 => (&path[..dot], &path[dot..]),
            None if dot > 0 => (&path[..dot], &path[dot..]),
            _ => (path, ""),
        },
        None => (path, ""),
    };
    let (stem, extension) = stem_extension;
    let name = format!("{stem}_");
    let candidate = |value: u64| format!("{name}{value}{extension}");
    let exists = |value: u64| occupied.contains(&candidate(value).to_ascii_lowercase());
    let mut left: u64 = 1;
    let mut right: u64 = 1 << 30;
    while left != right {
        let mid = (left + right) / 2;
        if exists(mid) {
            left = mid + 1;
        } else {
            right = mid;
        }
    }
    if exists(right) {
        None
    } else {
        Some(candidate(right))
    }
}

/// Split a stored member path (separators already normalized to `/`) into
/// `(directory, leaf)`. The directory keeps its trailing separator so the
/// two halves concatenate back to the original path.
fn split_member_dir_leaf(path: &str) -> (&str, &str) {
    match path.rfind('/') {
        Some(index) => (&path[..=index], &path[index + 1..]),
        None => ("", path),
    }
}

/// Stored-name desktop-metadata classification for a full member path.
///
/// A `._`-prefixed name is an AppleDouble companion file — and desktop
/// metadata — only when the companion file itself is listed: either a
/// sibling in the same directory (macOS writes `._X` next to `X` when
/// archiving from a non-HFS volume) or, for the `__MACOSX/` mirror
/// directory Finder-style zips use, the file the entry shadows
/// (`__MACOSX/._report.txt` belongs to `report.txt`,
/// `__MACOSX/sub/._info.txt` to `sub/info.txt`). Leaves are compared
/// ASCII-case-insensitively. Without that evidence the `._` name is the
/// user's own content and must be retained: a standalone
/// `notes/._draft.md` (a UTF-8 note whose sibling was never archived, or a
/// literal file name on Linux) used to be silently dropped as metadata and
/// the count cross-check could not catch it because the expected count
/// excluded metadata too (round-16 review P2). A bare `._` leaf has no
/// possible companion and is never metadata.
///
/// Companion-name evidence is necessary but not sufficient: the extraction
/// filter re-checks the bytes with
/// [`extracted_member_is_appledouble_companion`] because a `._` name beside
/// its twin can also be two ordinary text files with different content
/// (`notes/Draft.md` + `notes/._draft.md`, round-33 review P2). The fixed
/// junk leaves (`.DS_Store`/`Thumbs.db`/`desktop.ini`) stay unconditional —
/// they are never user documents.
fn archive_member_is_metadata(
    path: &str,
    companion_leaves: &std::collections::HashSet<(&str, String)>,
) -> bool {
    let (directory, leaf) = split_member_dir_leaf(path);
    if let Some(stripped) = leaf.strip_prefix("._") {
        if stripped.is_empty() {
            return false;
        }
        let stripped = stripped.to_ascii_lowercase();
        if companion_leaves.contains(&(directory, stripped.clone())) {
            return true;
        }
        // Finder mirror: `__MACOSX/<rest>/._X` pairs with `<rest>/X`.
        if let Some(shadowed_dir) = directory.strip_prefix("__MACOSX/") {
            return companion_leaves.contains(&(shadowed_dir, stripped));
        }
        return false;
    }
    is_archive_metadata_leaf_name(leaf)
}

fn is_archive_metadata_leaf_name(name: &str) -> bool {
    [".ds_store", "thumbs.db", "desktop.ini"]
        .iter()
        .any(|known| name.eq_ignore_ascii_case(known))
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
    /// Non-directory file entries recognized as desktop metadata by their
    /// stored plain leaf name, excluded from the post-extraction count
    /// check. Stored numbered members (`desktop_2026.ini`) are ordinary
    /// files and stay counted as expected content; `-aou` rename products
    /// never appear in a listing, so no numeric rule applies at this stage.
    metadata_file_entries: usize,
    total_bytes: u64,
}

/// A stored (listing) file member in archive order: its full stored path with
/// separators normalized to `/`, and whether its plain leaf name is desktop
/// metadata. The order plus the paths are exactly what the `-aou` collision
/// simulation ([`predict_extracted_metadata`]) needs to associate every
/// extracted file with the member that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveStoredMember {
    path: String,
    is_metadata: bool,
}

/// A parsed `7z l -slt -ba` listing: the statistics plus the ordered stored
/// file members that drive the `-aou` extraction simulation for the
/// post-extraction filter.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ArchiveListing {
    stats: ArchiveListStats,
    /// Non-directory file members in archive order (stored paths).
    file_members: Vec<ArchiveStoredMember>,
}

/// Entry statistics from `7z l -slt -ba`, used for the pre-extraction bomb
/// precheck and the post-extraction file-count cross-check.
/// `-ba` suppresses the archive header, comment block, and `----------`
/// separator, so a ZIP comment can neither add nor hide member records.
/// 带 kill-tree 超时兜底：列目录是短命令，卡死即按超时失败。
fn archive_listing(path: &Path) -> Result<ArchiveListing, String> {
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
    parse_archive_listing(&text)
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

fn parse_archive_listing(text: &str) -> Result<ArchiveListing, String> {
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

    // Members are collected in archive order: the `-aou` collision simulation
    // replays exactly this sequence (rename products never appear in a
    // listing, and a rename target is decided by what earlier members already
    // extracted into the fresh temp dir). Metadata classification runs as a
    // second pass over the collected paths: a `._`-prefixed name is only
    // desktop metadata when its companion file exists, and that evidence
    // needs the full member list (round-16 review P2).
    let mut member_paths = Vec::new();
    let mut entries = 0_usize;
    let mut file_entries = 0_usize;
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
        member_paths.push(member_path.replace('\\', "/"));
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
    // Companion evidence: every listed file member contributes its
    // (directory, lowercase leaf) pair. `._X` is AppleDouble metadata only
    // when one of its possible companions is present — see
    // [`archive_member_is_metadata`].
    let mut companion_leaves: std::collections::HashSet<(&str, String)> =
        std::collections::HashSet::with_capacity(member_paths.len());
    for path in &member_paths {
        let (directory, leaf) = split_member_dir_leaf(path);
        companion_leaves.insert((directory, leaf.to_ascii_lowercase()));
    }
    let mut file_members = Vec::with_capacity(member_paths.len());
    let mut metadata_file_entries = 0_usize;
    for path in &member_paths {
        let is_metadata = archive_member_is_metadata(path, &companion_leaves);
        if is_metadata {
            metadata_file_entries += 1;
        }
        file_members.push(ArchiveStoredMember {
            path: path.clone(),
            is_metadata,
        });
    }
    // Truly empty output (including an empty archive under `-ba`) is valid
    // zero stats. Any other output with zero recognized member blocks is an
    // unexpected listing shape: fail closed rather than disabling the limits.
    if entries == 0 && !text.trim().is_empty() {
        return Err("7z 列表格式无法识别：未找到成员记录".into());
    }
    Ok(ArchiveListing {
        stats: ArchiveListStats {
            entries,
            file_entries,
            metadata_file_entries,
            total_bytes,
        },
        file_members,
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

    /// 静默 `return` 会让 7z 端到端断言在无 7z 的环境里无声跳过；缺工具时
    /// 打一行 skip 提示（对齐 email lane 的 `skip: Python is not available`），
    /// 返回 true 供调用方 `if skip_unless_sevenzip() { return; }`。
    fn skip_unless_sevenzip() -> bool {
        if !system_tools().sevenzip {
            eprintln!("skip: 7z is not available; real-7z end-to-end assertions not exercised");
            return true;
        }
        false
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

    /// 值钉（visual_preview 的 Take 钉同款，只扫生产区防自匹配）：解压 argv
    /// 必须携带 `-aou`——同名/大小写/归一化冲突的成员靠它自动改名落盘，
    /// 去掉它 `-y` 会静默覆盖同名成员（duplicate_archive_member_names 等
    /// 端到端断言在无 7z 的宿主上会整体跳过，源码钉保证参数不会先被悄悄
    /// 删掉）。
    #[test]
    fn archive_extraction_argv_pins_auto_rename_flag() {
        let source = include_str!("ingest_archive.rs");
        let prod_end = source.find("#[cfg(test)]").expect("tests module present");
        assert!(
            source[..prod_end].contains(".arg(\"-aou\")"),
            "extraction must keep -aou: auto-renaming colliding members is what prevents \
             silent overwrites under -y on tool-less hosts"
        );
    }

    /// 空包判定与计数交叉核对的顺序钉（空收集重排的另一半）：「压缩包为空」
    /// 早退必须以 `expected_files == 0` 为条件——回退成无条件早退会让
    /// 「预检列出成员但收集到 0 个」的形状被覆盖成空包报因。行为侧由
    /// directory_only_archive_stays_empty_error 钉住不被过度触发的保留面。
    #[test]
    fn archive_empty_verdict_runs_after_the_count_cross_check() {
        let source = include_str!("ingest_archive.rs");
        let prod_end = source.find("#[cfg(test)]").expect("tests module present");
        let production = &source[..prod_end];
        let guarded = production
            .find("if sections.is_empty() && expected_files == 0 {")
            .expect("empty-archive early return must be conditioned on the precheck count");
        let empty_return = production
            .find("return Ok(mk_err(\"压缩包为空或无可识别文件\".into()));")
            .expect("empty-archive early return present");
        assert!(
            guarded < empty_return,
            "the empty-archive early return must stay inside the expected_files == 0 guard"
        );
        assert!(
            !production.contains("if sections.is_empty() {\n        return Ok(mk_err("),
            "an unconditional empty-archive early return must not come back: the count \
             cross-check (mismatch warning) must get a chance to run first"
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
            "Path = first.bin\nSize = {}\n\nPath = second.bin\nSize = 1\n",
            u64::MAX
        );

        assert_eq!(
            parse_archive_listing(&listing),
            Err(ATTACHMENT_ARCHIVE_EXPANDED_TOO_LARGE.to_string())
        );

        let unrepresentable_size = "Path = huge.bin\nSize = 18446744073709551616\n";
        assert_eq!(
            parse_archive_listing(unrepresentable_size),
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
            parse_archive_listing(listing).unwrap().stats,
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
            parse_archive_listing(listing).unwrap().stats,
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
        assert_eq!(parse_archive_listing("").unwrap().stats, empty);
        assert_eq!(parse_archive_listing("  \n\n").unwrap().stats, empty);

        // A non-empty listing shape without any recognized member block must
        // fail closed instead of silently zeroing the bomb precheck.
        assert!(parse_archive_listing("garbage lines\nwithout member records\n").is_err());
        assert!(parse_archive_listing("Pathless = x\nSize = 1\n").is_err());
    }

    #[test]
    fn archive_list_stats_ignores_comment_and_multiline_name_spoofing() {
        let listing = concat!(
            "Comment = Path = fake_member.txt\nSize = 99999999999\n\n",
            "Path = dir\nPath = fake_dir\nFolder = +\nFolder = -\nSize = 1\nAttributes = _ -rw-r--r--\n\n",
            "Path = __MACOSX/._report.txt\nFolder = -\nSize = 2\n"
        );
        let stats = parse_archive_listing(listing).unwrap().stats;
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        // Round-16 review P2: without companion evidence (no `report.txt`
        // sibling and no shadowed root `report.txt` for the __MACOSX mirror)
        // the `._` name is ordinary user content and stays in the expected
        // count instead of being silently excluded as metadata.
        assert_eq!(stats.metadata_file_entries, 0, "{stats:?}");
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
        let stats = parse_archive_listing(listing).unwrap().stats;
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        assert_eq!(stats.total_bytes, 1005, "{stats:?}");
        assert!(
            check_archive_limits(2048, stats.entries, stats.total_bytes).is_ok(),
            "the large first member must be visible to check_archive_limits"
        );
    }

    #[test]
    fn archive_list_stats_keeps_stored_numbered_members_out_of_metadata() {
        // Listing members are stored names: `-aou` rename products never
        // appear in a listing, so a `_<digits>` suffix never justifies
        // metadata counting at this stage. An ordinary `desktop_2026.ini`
        // stays expected content (P2 regression pin) and only plain known
        // leaves (.DS_Store here) are excluded from the expected count.
        let listing = concat!(
            "Path = report.txt\nFolder = -\nSize = 10\n\n",
            "Path = .DS_Store\nFolder = -\nSize = 2\n\n",
            "Path = .DS_Store_1\nFolder = -\nSize = 2\n\n",
            "Path = Thumbs_1.db\nFolder = -\nSize = 3\n\n",
            "Path = desktop_2026.ini\nFolder = -\nSize = 4\n\n",
            "Path = __MACOSX/real.txt\nFolder = -\nSize = 5\n"
        );
        let parsed = parse_archive_listing(listing).unwrap();
        let stats = &parsed.stats;
        assert_eq!(stats.entries, 6, "{stats:?}");
        assert_eq!(stats.file_entries, 6, "{stats:?}");
        assert_eq!(stats.metadata_file_entries, 1, "{stats:?}");
        assert_eq!(stats.total_bytes, 26, "{stats:?}");
        let members = &parsed.file_members;
        assert_eq!(members.len(), 6, "{parsed:?}");
        let expected_order = [
            ("report.txt", false),
            (".DS_Store", true),
            (".DS_Store_1", false),
            ("Thumbs_1.db", false),
            ("desktop_2026.ini", false),
            ("__MACOSX/real.txt", false),
        ];
        for (member, (path, is_metadata)) in members.iter().zip(expected_order) {
            assert_eq!(member.path, path, "{parsed:?}");
            assert_eq!(member.is_metadata, is_metadata, "{parsed:?}");
        }
    }

    fn stored_members(paths: &[(&str, bool)]) -> Vec<ArchiveStoredMember> {
        paths
            .iter()
            .map(|(path, is_metadata)| ArchiveStoredMember {
                path: (*path).to_string(),
                is_metadata: *is_metadata,
            })
            .collect()
    }

    /// Round-16 review P2: a `._` prefix alone is not metadata evidence. The
    /// AppleDouble classification needs the companion file — a sibling with
    /// the prefix stripped, or the shadowed file of the Finder-style
    /// `__MACOSX/` mirror — otherwise the name is the user's own content and
    /// must stay in the expected count. Fixed junk leaves keep their
    /// unconditional classification.
    #[test]
    fn apple_double_metadata_requires_companion_evidence() {
        let parsed = parse_archive_listing(concat!(
            "Path = README.txt\nFolder = -\nSize = 9\n\n",
            "Path = notes/._draft.md\nFolder = -\nSize = 4\n\n",
            "Path = .DS_Store\nFolder = -\nSize = 2\n\n",
            "Path = __MACOSX/._report.txt\nFolder = -\nSize = 2\n\n",
            "Path = report.txt\nFolder = -\nSize = 6\n\n",
            "Path = notes/._note.md\nFolder = -\nSize = 3\n\n",
            "Path = notes/note.md\nFolder = -\nSize = 3\n\n"
        ))
        .unwrap();
        assert_eq!(parsed.stats.file_entries, 7, "{parsed:?}");
        assert_eq!(parsed.stats.metadata_file_entries, 3, "{parsed:?}");
        let flags: Vec<(&str, bool)> = parsed
            .file_members
            .iter()
            .map(|member| (member.path.as_str(), member.is_metadata))
            .collect();
        assert_eq!(
            flags,
            vec![
                ("README.txt", false),
                // Standalone `._` name: no `notes/draft.md` sibling, no
                // mirror shadow — ambiguous user content, retained.
                ("notes/._draft.md", false),
                (".DS_Store", true),
                // Finder mirror: `report.txt` at the root is the companion.
                ("__MACOSX/._report.txt", true),
                ("report.txt", false),
                // Direct sibling companion in the same directory.
                ("notes/._note.md", true),
                ("notes/note.md", false),
            ],
            "{parsed:?}"
        );
    }

    /// The `-aou` association model keeps ordinary stored members' content
    /// and drops only the extracted copies of stored metadata members —
    /// including the cross-directory and re-rename shapes a leaf-name
    /// heuristic cannot resolve (P2 regression pins).
    #[test]
    fn archive_extraction_association_tracks_directory_and_collision_order() {
        // Cross-directory: duplicate `A/desktop.ini` generates `A/desktop_1.ini`
        // (still metadata), while the independently stored `B/desktop_1.ini`
        // keeps its own name and its ordinary content.
        let cross_directory = predict_extracted_metadata(&stored_members(&[
            ("A/desktop.ini", true),
            ("A/desktop.ini", true),
            ("B/desktop_1.ini", false),
        ]));
        assert_eq!(
            cross_directory
                .get("a/desktop.ini")
                .copied()
                .unwrap_or(false),
            true
        );
        assert_eq!(
            cross_directory
                .get("a/desktop_1.ini")
                .copied()
                .unwrap_or(false),
            true,
            "the generated copy of A's metadata must stay associated with metadata"
        );
        assert_eq!(
            cross_directory
                .get("b/desktop_1.ini")
                .copied()
                .unwrap_or(true),
            false,
            "B's stored numbered member must keep its ordinary association"
        );
        assert_eq!(cross_directory.len(), 3, "{cross_directory:?}");

        // Same directory: a stored `desktop_1.ini` that collides with the
        // generated copy is itself renamed to `desktop_1_1.ini` — its
        // ordinary content must survive under the renamed path, and the
        // generated `desktop_1.ini` stays droppable metadata.
        let re_renamed = predict_extracted_metadata(&stored_members(&[
            ("desktop.ini", true),
            ("desktop.ini", true),
            ("desktop_1.ini", false),
        ]));
        assert_eq!(re_renamed.get("desktop.ini").copied(), Some(true));
        assert_eq!(
            re_renamed.get("desktop_1.ini").copied(),
            Some(true),
            "the second stored desktop.ini extracts as the generated desktop_1.ini"
        );
        assert_eq!(
            re_renamed.get("desktop_1_1.ini").copied(),
            Some(false),
            "the stored desktop_1.ini is collision-renamed to desktop_1_1.ini"
        );
        assert_eq!(re_renamed.len(), 3, "{re_renamed:?}");

        // Repeated same-name collisions increment the counter on the
        // original stem: third `X.txt` extracts as `X_2.txt`.
        let incremented = predict_extracted_metadata(&stored_members(&[
            ("X.txt", false),
            ("X.txt", false),
            ("X.txt", false),
        ]));
        assert_eq!(incremented.len(), 3, "{incremented:?}");
        assert!(!incremented.contains_key("x_1_1.txt"), "{incremented:?}");
        assert_eq!(incremented.get("x_2.txt").copied(), Some(false));

        // Collision evidence is order-dependent: a stored `X_1.txt` extracted
        // BEFORE the `X.txt` duplicates keeps its own name, and the second
        // duplicate takes `X_2.txt`.
        let order_inverted = predict_extracted_metadata(&stored_members(&[
            ("X_1.txt", false),
            ("X.txt", false),
            ("X.txt", false),
        ]));
        assert_eq!(order_inverted.get("x_1.txt").copied(), Some(false));
        assert_eq!(order_inverted.get("x_2.txt").copied(), Some(false));
        assert_eq!(order_inverted.len(), 3, "{order_inverted:?}");

        // Extension-less (leading-dot) names append the counter at the end;
        // case-differing names collide like identical ones, and the rename
        // keeps the colliding member's own case.
        let dotfile = predict_extracted_metadata(&stored_members(&[
            (".DS_Store", true),
            (".DS_Store", true),
        ]));
        assert_eq!(dotfile.get(".ds_store").copied(), Some(true));
        assert_eq!(dotfile.get(".ds_store_1").copied(), Some(true));

        let case_collision = predict_extracted_metadata(&stored_members(&[
            ("A/desktop.ini", true),
            ("A/DESKTOP.INI", false),
        ]));
        assert_eq!(case_collision.get("a/desktop.ini").copied(), Some(true));
        assert_eq!(
            case_collision.get("a/desktop_1.ini").copied(),
            Some(false),
            "the case-differing member is renamed like an identical one"
        );

        // Multi-dot names split at the last dot: `report.bak.txt` renames to
        // `report.bak_1.txt`.
        let multi_dot = predict_extracted_metadata(&stored_members(&[
            ("report.bak.txt", false),
            ("report.bak.txt", false),
        ]));
        assert_eq!(multi_dot.get("report.bak_1.txt").copied(), Some(false));
        assert!(!multi_dot.contains_key("report_1.bak.txt"), "{multi_dot:?}");
    }

    /// Round-16 review P2: the candidate search is 7-Zip 26.01's binary
    /// search over `[1, 2^30]` on the existing-candidate predicate, not the
    /// first free suffix. With a stored `desktop_2.ini` occupying only that
    /// slot, the duplicate `desktop.ini` converges to `desktop_3.ini` (the
    /// existence probe of `desktop_2.ini` pushes `left` past 2). First-free
    /// modeling predicted `desktop_1.ini` for the duplicate, so the real
    /// `desktop_1.ini` member was associated with metadata, dropped, and the
    /// generated junk copy was retained at `desktop_3.ini` — a path the map
    /// did not cover — while the counts agreed.
    #[test]
    fn collision_replay_matches_seven_zip_binary_search() {
        let replayed = predict_extracted_metadata(&stored_members(&[
            ("desktop_2.ini", false),
            ("desktop.ini", true),
            ("desktop.ini", true),
            ("desktop_1.ini", false),
        ]));
        assert_eq!(replayed.get("desktop_2.ini").copied(), Some(false));
        assert_eq!(replayed.get("desktop.ini").copied(), Some(true));
        assert_eq!(
            replayed.get("desktop_3.ini").copied(),
            Some(true),
            "26.01's binary search sends the duplicate to desktop_3.ini: {replayed:?}"
        );
        assert_eq!(
            replayed.get("desktop_1.ini").copied(),
            Some(false),
            "the real desktop_1.ini member is not collision-renamed and keeps its \
             ordinary association"
        );
        assert_eq!(replayed.len(), 4, "{replayed:?}");
        assert!(
            !replayed.contains_key("desktop_1_1.ini"),
            "first-free modeling wrongly renamed the real member: {replayed:?}"
        );
    }

    /// The extension split mirrors 26.01's `dotPos > slashPos + 1`: the last
    /// dot must sit after the last path separator (and not directly behind
    /// it). A leading-dot name inside a directory is not an extension split —
    /// the counter goes at the end of the whole name (`A/.DS_Store` →
    /// `A/.DS_Store_1`), not before the dot (`A/_1.DS_Store`).
    #[test]
    fn collision_rename_counter_goes_behind_leading_dot_names() {
        let replayed = predict_extracted_metadata(&stored_members(&[
            ("A/.DS_Store", true),
            ("A/.DS_Store", true),
        ]));
        assert_eq!(replayed.get("a/.ds_store").copied(), Some(true));
        assert_eq!(
            replayed.get("a/.ds_store_1").copied(),
            Some(true),
            "counter goes at the end of a leading-dot name: {replayed:?}"
        );
        assert!(
            !replayed.contains_key("a/_1.ds_store"),
            "the dot after the separator is not an extension split: {replayed:?}"
        );
    }

    /// The extracted-file lookup receives the tmpdir-relative path (same as
    /// the production call site) and is separator/case-insensitive; anything
    /// the association map does not cover is kept (conservative direction: a
    /// kept junk member only trips the count cross-check, a wrongly dropped
    /// member would silently lose content).
    #[test]
    fn extracted_metadata_copy_lookup_is_normalized_and_conservative() {
        let association = predict_extracted_metadata(&stored_members(&[
            ("A/desktop.ini", true),
            ("A/desktop.ini", true),
            ("B/desktop_1.ini", false),
        ]));
        assert!(is_extracted_metadata_copy(
            Path::new("A/desktop.ini"),
            &association
        ));
        assert!(is_extracted_metadata_copy(
            Path::new("a/DESKTOP.INI"),
            &association
        ));
        assert!(
            is_extracted_metadata_copy(Path::new("A\\desktop.ini"), &association),
            "Windows separators must normalize to the listing's slash form"
        );
        assert!(!is_extracted_metadata_copy(
            Path::new("B/desktop_1.ini"),
            &association
        ));
        assert!(
            !is_extracted_metadata_copy(Path::new("unlisted/extra.txt"), &association),
            "a path outside the association model must never be dropped"
        );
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
        let raw =
            "evil\x1b[31m\u{202e}bidi\tzero\u{200b}width\u{2066}iso\nline\u{fe0f}\u{e0041}tag";
        let sanitized = sanitize_archive_display_text(raw);
        assert!(
            !sanitized.chars().any(|ch| ch.is_control()),
            "{sanitized:?}"
        );
        for forbidden in [
            '\u{202e}',
            '\u{200b}',
            '\u{2066}',
            '\u{2028}',
            '\u{fe0f}',
            '\u{e0041}',
        ] {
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
        assert!(!line.contains('\u{fe0f}'), "{line:?}");
        assert!(!line.contains('\u{e0041}'), "{line:?}");

        let formatted = format_archive_warnings(&[raw.to_string()]).unwrap();
        assert!(
            !formatted.chars().any(|ch| ch.is_control()),
            "{formatted:?}"
        );
        for forbidden in ['\u{202e}', '\u{200b}', '\u{2066}', '\u{fe0f}', '\u{e0041}'] {
            assert!(
                !formatted.contains(forbidden),
                "{forbidden:?}: {formatted:?}"
            );
        }
    }

    /// 错误通道消毒：`mk_err` 的两个 detail 位点（列表失败、解压失败）把
    /// 7z stderr / 平台错误透传前必须走与成员名同等的消毒 + 2 KiB 截断。
    /// 同一 helper（[`sanitize_archive_error_detail`]）单测；真实 7z 错误
    /// 通道由 corrupt_archive_error_detail_is_sanitized_end_to_end 钉住。
    #[test]
    fn archive_error_details_are_sanitized_and_capped() {
        let raw = "CRC failed: evil\x1b[31m\u{202e}bidi\u{e0041}tag\u{fe0f}name\tline\u{200b}zero";
        let sanitized = sanitize_archive_error_detail(raw);
        assert!(
            !sanitized.chars().any(|ch| ch.is_control()),
            "{sanitized:?}"
        );
        for forbidden in ['\u{202e}', '\u{e0041}', '\u{fe0f}', '\u{200b}', '\u{1b}'] {
            assert!(
                !sanitized.contains(forbidden),
                "{forbidden:?}: {sanitized:?}"
            );
        }
        // 正文保留（\t 折成空格），不是整段丢弃。
        assert!(sanitized.contains("CRC failed: "), "{sanitized:?}");
        assert!(sanitized.contains("bidi"), "{sanitized:?}");
        assert!(sanitized.contains("name line"), "{sanitized:?}");

        // 截断到 2 KiB：更长的 7z stderr 不得原样进拒绝原因。
        let long = format!("boom {}", "x".repeat(4_000));
        let capped = sanitize_archive_error_detail(&long);
        assert_eq!(capped.chars().count(), MAX_ARCHIVE_ERROR_DETAIL_CHARS);
        assert!(capped.starts_with("boom "), "{capped:?}");
    }

    /// 真实 7z 端到端：成员名携带 ESC/双向/标签字符的 zip 数据流被破坏
    /// （中央目录完好 → 列表成功），7z 解压退出码非 0 且 stderr 内嵌成员名
    /// ——最终拒绝原因必须不含任何控制/不可见字符（消毒位点 = mk_err 的
    /// 两个 detail）。无密码、确定性失败。
    #[test]
    fn corrupt_archive_error_detail_is_sanitized_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-corrupt-detail-test");
        let zip = sandbox.0.join("corrupt.zip");
        let script = concat!(
            "import sys, zipfile, os\n",
            "with zipfile.ZipFile(sys.argv[1], 'w', zipfile.ZIP_DEFLATED) as z:\n",
            "    z.writestr('bad\\x1b[31m\\u202ename\\u2190.txt', os.urandom(8192))\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create the corrupt-detail zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        // 破坏压缩数据流中段：列表（中央目录）仍成功，解压必失败。
        let mut bytes = std::fs::read(&zip).unwrap();
        let mid = bytes.len() / 2;
        for byte in &mut bytes[mid..mid + 64] {
            *byte = 0x00;
        }
        std::fs::write(&zip, &bytes).unwrap();

        let result = ingest_test_archive(&zip);
        assert!(result.markdown.is_none(), "{result:?}");
        let warning = result.warning.expect("损坏压缩包必须报错");
        assert!(
            warning.contains("7z 解压失败") || warning.contains("压缩包内容读取失败"),
            "{warning}"
        );
        assert!(
            !warning.chars().any(|ch| ch.is_control()),
            "no control characters may survive into the error: {warning:?}"
        );
        for forbidden in ['\u{202e}', '\u{fe0f}', '\u{e0041}', '\u{200b}'] {
            assert!(!warning.contains(forbidden), "{forbidden:?}: {warning:?}");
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
        // 生产侧良性（incomplete=false）警告的现存形态：UTF-16 BOM 检出。
        // GB18030 解码已改为「猜测」语义（不完整），不再充当良性样例。
        let benign = inner_ingest_result(
            Some("UTF-16 decoded"),
            Some("检测到 UTF-16 LE 编码,已转换为 UTF-8"),
            false,
        );
        let (section, incomplete) = archive_member_section("note.txt", &benign);
        assert!(!incomplete);
        assert!(section.contains("UTF-16 decoded"));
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
        if skip_unless_sevenzip() {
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
        if skip_unless_sevenzip() {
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
    fn guessed_gbk_member_warning_marks_archive_incomplete_end_to_end() {
        // 纯文本文件没有编码声明：GB18030/GBK 解码是「猜测」，正文可能整体
        // 误解码。成员级 warning 必须如实携带不完整（附件消费者据此撤下
        // 「完整内容」宣称），内容本身照常交付。
        if skip_unless_sevenzip() {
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
        assert!(
            result.extraction_incomplete,
            "GB18030 猜测解码必须标记不完整: {result:?}"
        );
        let warning = result.warning.expect("GBK 猜测解码应携带 warning");
        assert!(warning.contains("gbk_note.txt:"), "{warning}");
        assert!(warning.contains("GB18030/GBK"), "{warning}");
        assert!(result.markdown.unwrap().contains("中文编码"));
    }

    #[test]
    fn multiple_inner_warnings_and_incomplete_member_all_propagate_end_to_end() {
        if skip_unless_sevenzip() {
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
        if skip_unless_sevenzip() {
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
        if skip_unless_sevenzip() {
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
    fn directory_only_archive_stays_empty_error_end_to_end() {
        // 空收集重排的保留面：列表有条目但全部是目录（expected_files == 0、
        // 实际收集 0）→ 仍按「压缩包为空」报因；重排不得让目录项误触发
        // 「预检列出 X 个，实际收集 0 个」的失配 warning。
        if skip_unless_sevenzip() {
            return;
        }
        let sandbox = TestDirectory::create("archive-dirs-only-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(src.join("empty_dir")).unwrap();
        let zip = sandbox.0.join("dirs_only.zip");
        create_zip_from_files(&zip, &src, &["empty_dir"]);

        let result = ingest_test_archive(&zip);
        assert!(result.markdown.is_none(), "{result:?}");
        assert_eq!(
            result.warning.as_deref(),
            Some("压缩包为空或无可识别文件"),
            "{result:?}"
        );
        assert!(result.extraction_incomplete, "{result:?}");
    }

    /// 近似合法 UTF-8 悬崖的 ≥2 替换符一侧（text_decode 的 near_valid 测试
    /// 钉住 ≤1 侧）：重度损坏的 UTF-8 字节流若恰好是合法 GB18030，解码器会
    /// 走 GB18030 猜测路径——但猜测意味着源编码未声明，绝不能认证完整。
    /// 放在本模块是因为 text_decode.rs 由并行 fixwave 代理所有，钉随修复走。
    #[test]
    fn heavily_corrupt_utf8_does_not_certify_gb18030_guess_complete() {
        // UTF-8 "你好"（E4 BD A0 E5 A5 BD）的后三个字节全部写成 E5：lossy
        // UTF-8 读出 3 个替换符（≥2，近似合法门不让路）→ GB18030 严格解码
        // 逐对合法（E4BD/A0E5/E5E5）→ 走 GB18030 猜测路径且无损。
        let bytes = [0xE4, 0xBD, 0xA0, 0xE5, 0xE5, 0xE5];
        let (markdown, warning, extraction_incomplete) =
            super::super::text_decode::decode_text_bytes(&bytes);
        let decoded = markdown.expect("GB18030-valid bytes must decode to content");
        assert!(
            !decoded.contains('\u{fffd}'),
            "GB18030 decode is lossless for these bytes: {decoded:?}"
        );
        assert!(
            !decoded.contains('你'),
            "the lossy UTF-8 reading must not win the ≥2-replacement cliff: {decoded:?}"
        );
        let warning = warning.expect("GB18030 guess must warn");
        assert!(warning.contains("GB18030/GBK"), "{warning}");
        assert!(
            extraction_incomplete,
            "an undeclared-encoding guess must never be certified complete: {warning}"
        );
    }
    #[test]
    fn finder_metadata_members_are_skipped_without_false_incomplete_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-finder-metadata-test");
        let zip = sandbox.0.join("finder.zip");
        // Round-16 review P2: each `.__MACOSX/._X` entry carries the shadowed
        // `X` companion, so both stay classified as Finder metadata. (An
        // orphaned `._` name without its companion is ordinary content —
        // see standalone_apple_double_named_member_is_user_content.)
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('report.txt', 'clean report body')\n",
            "    z.writestr('fake.txt', 'shadowed fake text body')\n",
            "    z.writestr('sub/info.txt', 'subdirectory info body')\n",
            "    z.writestr('.DS_Store', '\\x00\\x01desktop')\n",
            // Round-33 review P2: the companioned AppleDouble entries carry
            // real AppleDouble magic bytes — ordinary text in a `._X` member
            // is user content the byte gate must keep (see
            // companion_named_ordinary_text_member_is_user_content).
            "    z.writestr('__MACOSX/._report.txt', b'\\x00\\x05\\x16\\x07\\x00\\x02\\x00\\x00' + b'\\x00'*16 + b'\\x00\\x02')\n",
            "    z.writestr('__MACOSX/._fake.txt', b'\\x00\\x05\\x16\\x07\\x00\\x02\\x00\\x00' + b'\\x00'*16 + b'\\x00\\x02')\n",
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
        assert!(markdown.contains("shadowed fake text body"), "{markdown}");
        assert!(markdown.contains("subdirectory info body"), "{markdown}");
        assert!(markdown.contains("含 3 个文件"), "{markdown}");
        assert!(!markdown.contains("__MACOSX"), "{markdown}");
        assert!(!markdown.contains(".DS_Store"), "{markdown}");
        assert!(
            !markdown.contains("_fake.txt"),
            "the companioned AppleDouble entry stays metadata: {markdown}"
        );
    }

    #[test]
    fn archive_list_stats_handles_real_7z_comment_and_newline_member() {
        if skip_unless_sevenzip() {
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

        let stats = archive_listing(&zip).unwrap().stats;
        assert_eq!(stats.entries, 2, "{stats:?}");
        assert_eq!(stats.file_entries, 2, "{stats:?}");
        assert_eq!(stats.total_bytes, 10, "{stats:?}");
    }

    #[test]
    fn archive_list_stats_parses_zip_comment_with_legacy_separator() {
        if skip_unless_sevenzip() {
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

        let stats = archive_listing(&zip).unwrap().stats;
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
        if skip_unless_sevenzip() {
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
            "    z.writestr('__MACOSX/._report.txt', b'\\x00\\x05\\x16\\x07\\x00\\x02\\x00\\x00' + b'\\x00'*16 + b'\\x00\\x02')\n"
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
        for junk in ["__MACOSX", ".DS_Store", "Thumbs", "desktop"] {
            assert!(
                !markdown.contains(junk),
                "metadata leaked: {junk}\n{markdown}"
            );
        }
    }

    #[test]
    fn numbered_ini_member_is_preserved_alongside_duplicate_metadata_end_to_end() {
        // P2 regression: an ordinary numbered text member whose name never
        // changed (`desktop_2026.ini`) must survive both the expected count
        // and the collected filter — dropping it made the counts agree and
        // reported the rest complete with no warning, silently losing its
        // content. The confirmed duplicate `desktop.ini` entries (the second
        // one `-aou`-renamed on disk) are still skipped, and the counts stay
        // honest on both sides.
        if skip_unless_sevenzip() {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-numbered-ini-test");
        let zip = sandbox.0.join("numbered-ini.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('report.txt', 'clean report body')\n",
            "    z.writestr('desktop_2026.ini', '[export]\\nyear=2026 real notes')\n",
            "    z.writestr('desktop.ini', 'junk ini one')\n",
            "    z.writestr('desktop.ini', 'junk ini two')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create numbered-ini zip");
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
        assert!(
            markdown.contains("year=2026 real notes"),
            "the independently numbered ini member must keep its content: {markdown}"
        );
        assert!(markdown.contains("含 2 个文件"), "{markdown}");
        for junk in [
            "junk ini one",
            "junk ini two",
            "desktop_1.ini",
            "desktop.ini",
        ] {
            assert!(
                !markdown.contains(junk),
                "duplicate metadata must stay skipped: {junk}\n{markdown}"
            );
        }
    }

    /// P2 regression (round-6 review): duplicate `A/desktop.ini` entries make
    /// 7z generate `A/desktop_1.ini`, while directory B independently stores
    /// an ordinary `B/desktop_1.ini`. A leaf-name-only filter keeps A's
    /// generated copy because B's name is listed, leaking metadata and
    /// flagging two collected files against one expected. The extracted-path
    /// association must drop A's copy and deliver exactly B's stored member.
    #[test]
    fn cross_directory_numbered_member_is_not_masked_by_metadata_copy_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-cross-dir-numbered-test");
        let zip = sandbox.0.join("cross-dir.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('A/desktop.ini', 'junk ini one')\n",
            "    z.writestr('A/desktop.ini', 'junk ini two')\n",
            "    z.writestr('B/desktop_1.ini', 'stored B numbered body')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create cross-directory numbered zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.unwrap();
        assert!(
            markdown.contains("stored B numbered body"),
            "the stored B member must keep its content: {markdown}"
        );
        assert!(markdown.contains("含 1 个文件"), "{markdown}");
        for junk in ["junk ini one", "junk ini two", "A/desktop_1.ini"] {
            assert!(
                !markdown.contains(junk),
                "A's generated metadata copy must stay dropped: {junk}\n{markdown}"
            );
        }
    }

    /// P2 regression (round-6 review): a stored `desktop_1.ini` that collides
    /// with the generated copy of duplicate `desktop.ini` entries is itself
    /// renamed to `desktop_1_1.ini`. The old leaf-name filter dropped it
    /// (its name derived to listed metadata) while keeping the generated
    /// junk copy — counts agreed and the ordinary content was silently lost.
    /// The association model must keep the stored member's content and drop
    /// the metadata copies.
    #[test]
    fn stored_numbered_member_survives_collision_re_rename_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-re-rename-numbered-test");
        let zip = sandbox.0.join("re-rename.zip");
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('desktop.ini', 'junk ini one')\n",
            "    z.writestr('desktop.ini', 'junk ini two')\n",
            "    z.writestr('desktop_1.ini', 'stored numbered body')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create re-rename zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.unwrap();
        assert!(
            markdown.contains("stored numbered body"),
            "the collision-renamed stored member must keep its content: {markdown}"
        );
        assert!(markdown.contains("含 1 个文件"), "{markdown}");
        for junk in [
            "junk ini one",
            "junk ini two",
            "desktop_1.ini",
            "desktop.ini",
        ] {
            assert!(
                !markdown.contains(junk),
                "metadata copies must stay dropped: {junk}\n{markdown}"
            );
        }
    }

    /// Round-16 review P2: a standalone `._`-prefixed member with no
    /// companion is ordinary user content. The old leaf-name-only rule
    /// dropped it as desktop metadata AND subtracted it from the expected
    /// count, so a ZIP with `README.txt` and `notes/._draft.md` reported a
    /// complete result without the draft.
    #[test]
    fn standalone_apple_double_named_member_is_user_content_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let sandbox = TestDirectory::create("archive-appledouble-standalone-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(src.join("notes")).unwrap();
        std::fs::write(src.join("README.txt"), "readme body").unwrap();
        std::fs::write(src.join("notes/._draft.md"), "standalone draft body").unwrap();
        let zip = sandbox.0.join("standalone-draft.zip");
        create_zip_from_files(&zip, &src, &["README.txt", "notes/._draft.md"]);

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("both members are ingested");
        assert!(markdown.contains("readme body"), "{markdown}");
        assert!(
            markdown.contains("standalone draft body"),
            "a standalone ._ name is user content and must be ingested: {markdown}"
        );
        assert!(markdown.contains("含 2 个文件"), "{markdown}");
    }

    /// Realistic AppleDouble stub bytes for fixtures: every real `._X`
    /// companion starts with the AppleSingle/AppleDouble family magic
    /// `00 05 16 07` (AppleSS 1.0), version `00 02 00 00`, 16 reserved bytes
    /// and the entry count — the byte evidence the companion-name
    /// classification now has to agree with (round-33 review P2).
    fn appledouble_stub_bytes() -> Vec<u8> {
        let mut bytes = vec![0x00, 0x05, 0x16, 0x07, 0x00, 0x02, 0x00, 0x00];
        bytes.extend_from_slice(&[0u8; 16]);
        bytes.extend_from_slice(&[0x00, 0x02]);
        bytes
    }

    /// Round-33 review P2: the companion-name rule classifies a stored
    /// `._`-prefixed member as desktop metadata from the sibling name alone,
    /// but the classification only decides what the BYTES must confirm. When
    /// both `notes/Draft.md` and `notes/._draft.md` carry different ordinary
    /// text, the `._draft.md` member is user content (a literally named file
    /// on Linux, or a note whose twin was archived separately): the old
    /// name-only rule dropped it from ingestion AND the expected count, so
    /// the archive reported complete with the draft's twin alone.
    #[test]
    fn companion_named_ordinary_text_member_is_user_content_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let sandbox = TestDirectory::create("archive-companion-text-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(src.join("notes")).unwrap();
        std::fs::write(src.join("notes/Draft.md"), "named draft body").unwrap();
        std::fs::write(src.join("notes/._draft.md"), "companion draft body").unwrap();
        let zip = sandbox.0.join("companion-text.zip");
        create_zip_from_files(&zip, &src, &["notes/Draft.md", "notes/._draft.md"]);

        let result = ingest_test_archive(&zip);
        assert!(
            !result.extraction_incomplete,
            "both ordinary-text members must be ingested: {result:?}"
        );
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("both members ingested");
        assert!(markdown.contains("named draft body"), "{markdown}");
        assert!(
            markdown.contains("companion draft body"),
            "the ._ member whose bytes are ordinary text must be ingested: {markdown}"
        );
        assert!(markdown.contains("含 2 个文件"), "{markdown}");
    }

    /// The unconditional cases keep their behavior: a `._` member WITH its
    /// companion is AppleDouble metadata and stays dropped, while the
    /// companion member is delivered.
    #[test]
    fn apple_double_with_companion_is_still_metadata_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let sandbox = TestDirectory::create("archive-appledouble-pair-test");
        let src = sandbox.0.join("src");
        std::fs::create_dir_all(src.join("notes")).unwrap();
        std::fs::write(src.join("notes/draft.md"), "companion draft body").unwrap();
        std::fs::write(src.join("notes/._draft.md"), appledouble_stub_bytes()).unwrap();
        let zip = sandbox.0.join("draft-pair.zip");
        create_zip_from_files(&zip, &src, &["notes/draft.md", "notes/._draft.md"]);

        let result = ingest_test_archive(&zip);
        assert!(!result.extraction_incomplete, "{result:?}");
        assert_eq!(result.warning, None, "{result:?}");
        let markdown = result.markdown.expect("companion member ingested");
        assert!(markdown.contains("companion draft body"), "{markdown}");
        assert!(markdown.contains("含 1 个文件"), "{markdown}");
    }

    /// Round-16 review P2 with the reviewer's listing order: `desktop_2.ini`,
    /// `desktop.ini`, `desktop.ini`, `desktop_1.ini`. 7-Zip 26.01's binary
    /// search sends the second `desktop.ini` to `desktop_3.ini`, so the real
    /// `desktop_1.ini` member keeps its name and its content. First-free
    /// modeling predicted `desktop_1.ini` for the duplicate, dropped the real
    /// member as metadata, and retained the junk copy at a path the map did
    /// not cover — counts agreed and the numbered member was silently lost.
    /// ZIP member order is part of the fixture, so the archive is written
    /// with the zip crate (`7z a` sorts entries); listing and extraction
    /// still run the real 7z. Extraction reality depends on the installed
    /// 7z generation: 26.01 matches the replay exactly (complete), while
    /// first-free p7zip generations keep the real member under a
    /// `desktop_1_1.ini` rename plus the junk copy at `desktop_1.ini` — the
    /// retained junk honestly trips the count cross-check instead of losing
    /// content. The assertions below hold on both generations: the real
    /// member's content is delivered and the first metadata copy stays
    /// dropped.
    #[test]
    fn collision_gap_order_keeps_the_real_numbered_member_end_to_end() {
        if skip_unless_sevenzip() {
            return;
        }
        let python = crate::platform::paths::python_command();
        if !crate::platform::os::command_exists(&python) {
            return;
        }
        let sandbox = TestDirectory::create("archive-collision-gap-order-test");
        let zip = sandbox.0.join("gap-order.zip");
        // python zipfile keeps the write order in the central directory (and
        // accepts the duplicate name), while `7z a` sorts entries — the
        // listing order below is exactly this sequence. Listing and
        // extraction still run the real 7z.
        let script = concat!(
            "import sys, zipfile\n",
            "with zipfile.ZipFile(sys.argv[1], 'w') as z:\n",
            "    z.writestr('desktop_2.ini', 'D2 real settings')\n",
            "    z.writestr('desktop.ini', 'METADATA_COPY_A junk')\n",
            "    z.writestr('desktop.ini', 'METADATA_COPY_B junk')\n",
            "    z.writestr('desktop_1.ini', 'D1 real numbered settings')\n"
        );
        let out = std::process::Command::new(&python)
            .arg("-c")
            .arg(script)
            .arg(&zip)
            .output()
            .expect("start Python to create gap-order zip");
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let result = ingest_test_archive(&zip);
        let markdown = result.markdown.expect("archive ingested");
        assert!(
            markdown.contains("D1 real numbered settings"),
            "the real desktop_1.ini member must survive the collision: {markdown}"
        );
        assert!(markdown.contains("D2 real settings"), "{markdown}");
        assert!(
            !markdown.contains("METADATA_COPY_A junk"),
            "the first metadata copy is associated and dropped: {markdown}"
        );
    }

    #[test]
    fn real_file_under_macosx_is_ingested_and_reported_complete_end_to_end() {
        if skip_unless_sevenzip() {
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
            "    z.writestr('__MACOSX/._report.txt', b'\\x00\\x05\\x16\\x07\\x00\\x02\\x00\\x00' + b'\\x00'*16 + b'\\x00\\x02')\n"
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
        assert!(
            !markdown.contains("__MACOSX/._"),
            "the companioned AppleDouble mirror entry stays metadata: {markdown}"
        );
    }
}
