//! `files` family: attachment ingest — converts a user-selected file into the
//! markdown text the model would see, mirroring
//! `pinvou3-app/src-tauri/src/app/commands/files.rs::ingest_file`.
//!
//! The GUI command is a thin wrapper over two public feature functions, and
//! this module calls exactly those:
//! - `validate_path` (`features::files::file_ingest::validate_path`) — the
//!   upload path policy (absolute, existing regular file, under `$HOME`,
//!   outside credential components). A missing or policy-rejected file is a
//!   runtime failure (exit 1), matching the CLI contract. The *absolute*
//!   requirement is free in the GUI (a file dialog only ever yields absolute
//!   paths) but would reject the dominant CLI input form, so the positional is
//!   resolved against the current directory first — the same thing every other
//!   path input in this crate does (`knowledge --root`, `agent --workspace`,
//!   `code`'s workspace roots). The `$HOME` confinement and the credential
//!   component blacklist are NOT relaxed: they are the reason this policy
//!   exists, and dropping them would make the CLI a way around a rule the GUI
//!   enforces.
//! - `ingest_attachment` (`features::files::file_ingest::ingest_attachment`) —
//!   hard size/archive limits surface as stable wire codes
//!   (`attachment_file_too_large`, …) which the CLI reports verbatim; format
//!   degradation (missing pandoc/poppler, image without vision, binary) stays
//!   a *successful* ingest whose `warning` field carries the chip text, so the
//!   CLI also exits 0 and prints the warning line.
//!
//! Both the policy errors and the `warning` chips are GUI i18n copy (Chinese);
//! `pinvou-cli` is an English tool, so they are translated at this boundary by
//! [`translate_ingest_error`] / [`translate_ingest_warning`], exactly like
//! `feedback::translate_feedback_text` and `deps::translate_deps_error`.
//!
//! The CLI never reads pixels or runs OCR itself; all conversion logic lives
//! in the feature layer. No Tauri host is booted.

use std::path::PathBuf;

use crate::support::{
    collapse_block_control_characters, collapse_control_characters, render, success,
};
use crate::{CliError, CliOutcome, OutputMode};
use pinvou3_lib::features::files::file_ingest::{self, IngestResult};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilesCommand {
    Ingest {
        path: PathBuf,
        output: Option<PathBuf>,
    },
}

const USAGE: &str = "usage: pinvou files ingest <PATH> [--output PATH]";

pub fn parse(values: &[String]) -> Result<FilesCommand, CliError> {
    let subcommand = values.get(1).ok_or_else(|| CliError::usage(USAGE))?;
    match subcommand.as_str() {
        "ingest" => {
            let path = values
                .get(2)
                .map(PathBuf::from)
                .ok_or_else(|| CliError::usage("files ingest requires a PATH"))?;
            // A `--`-prefixed token is an argv-decidable mistake (a
            // truncated flag pair like `files ingest --output`), not a
            // filename to resolve against the cwd: refusing it here keeps
            // the exit-2 usage contract instead of an exit-1 host failure
            // about an unreadable `--output` path.
            if path.as_os_str().to_string_lossy().starts_with('-') {
                return Err(CliError::usage(format!(
                    "files ingest requires a PATH, got the option-like token {path:?}"
                )));
            }
            let rest = &values[3..];
            // Shared family parser: the hand-rolled loop emitted the exact
            // texts the shared parser produces for one value flag
            // (`unsupported files option: {t}`, `duplicate files option
            // --output`, `files option --output requires a value`), so one
            // call replaces it.
            let (options, _) =
                crate::support::parse_family_flags(rest, &["--output"], &[], "files")?;
            let output = crate::support::family_option(&options, "--output").map(PathBuf::from);
            Ok(FilesCommand::Ingest { path, output })
        }
        _ => Err(CliError::usage(USAGE)),
    }
}

pub fn execute(command: FilesCommand, output: OutputMode) -> Result<CliOutcome, CliError> {
    let FilesCommand::Ingest {
        path,
        output: destination,
    } = command;
    // `validate_path` rejects a relative path outright, which is free in the
    // GUI (its file dialog only produces absolute paths) but would reject
    // `pinvou files ingest report.docx` — the ordinary way a terminal names a
    // file. Resolve against the cwd first, like every sibling path input in
    // this crate. Nothing else about the policy changes: the resolved path
    // still has to be an existing regular file under `$HOME` and outside the
    // credential component blacklist.
    let absolute = if path.is_absolute() {
        path.clone()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                CliError::failed(format!(
                    "files ingest: cannot resolve {} against the current directory: {error}",
                    path.display()
                ))
            })?
            .join(&path)
    };
    let raw = absolute.to_string_lossy().into_owned();
    // Same two-step entry as the GUI `ingest_file` command: path policy first,
    // then the attachment ingest with hard limits as wire codes.
    let validated = file_ingest::validate_path(&raw).map_err(|error| {
        CliError::failed(format!("files ingest: {}", translate_ingest_error(&error)))
    })?;
    let result = file_ingest::ingest_attachment(&validated)
        .map_err(|code| CliError::failed(format!("files ingest: {code}")))?;
    match destination {
        Some(destination) => write_file(&result, &destination, output),
        None => print_result(&result, output),
    }
}

/// `--output PATH`: the extracted markdown (or an empty file when the ingest
/// produced only a placeholder, mirroring the GUI which would send no text)
/// is written to the file. The JSON output embeds the full verbatim markdown
/// either way (the family's verbatim-JSON rule) — with `--output` the
/// extraction therefore appears both on disk and in the JSON; only the human
/// mode collapses to the summary fields (round-41 review: the old doc
/// claimed stdout carried the summary fields unconditionally).
fn write_file(
    result: &IngestResult,
    destination: &std::path::Path,
    output: OutputMode,
) -> Result<CliOutcome, CliError> {
    use std::io::Write;
    let markdown = result.markdown.as_deref().unwrap_or_default();
    // Same no-overwrite policy as `sessions export`: a plain write could
    // destroy an unrelated file the user pointed at with exit 0, and
    // `create_new` makes the check and the write one atomic step.
    // Owner-only like `sessions export`: the extracted text is a derived
    // copy of the user document and has no business being group/world
    // readable by default.
    let mut file = std::fs::OpenOptions::new();
    // The 0600 mode is applied at CREATE time, not by a post-create chmod:
    // a post-create chmod leaves a window where the file exists world- or
    // group-readable with user-derived content already inside it (the same
    // gap voice.rs documents and closes for its staged files).
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        file.mode(0o600);
    }
    let mut file = file
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| {
            // Unix reports an existing path as `AlreadyExists`, but Windows
            // `CREATE_NEW` against an existing DIRECTORY reports
            // ERROR_ACCESS_DENIED (`PermissionDenied`) — the refusal is
            // decided by "the path is already there", with the raw error
            // only as the fallback message (same classification as
            // `sessions export`).
            let already_there =
                error.kind() == std::io::ErrorKind::AlreadyExists || destination.exists();
            if already_there {
                CliError::failed(format!(
                    "files ingest: refusing to overwrite {}; choose a destination that does \
                     not exist yet",
                    destination.display()
                ))
            } else {
                CliError::failed(format!(
                    "files ingest: cannot write {}: {error}",
                    destination.display()
                ))
            }
        })?;
    file.write_all(markdown.as_bytes()).map_err(|error| {
        // The exclusive create already reserved the name, so a failed write
        // leaves a PARTIAL file behind that a retry would then refuse to
        // overwrite ("choose a destination that does not exist yet" pointing
        // at this command's own debris). The destination did not exist
        // before this command, so deleting it restores the pre-command
        // world; deletion is best-effort — the write error stays the
        // headline.
        let _ = std::fs::remove_file(destination);
        CliError::failed(format!(
            "files ingest: cannot write {}: {error}",
            destination.display()
        ))
    })?;
    let mut value = ingest_json(result);
    if let Some(map) = value.as_object_mut() {
        map.insert(
            "output".to_owned(),
            serde_json::json!(destination.display().to_string()),
        );
    }
    let mut human = summary_lines(result);
    // The destination is caller-supplied and may carry control characters;
    // the human line collapses it like the artifacts write lane. JSON keeps
    // the verbatim path (round-39 review).
    human.push(format!(
        "Output: {}",
        collapse_control_characters(&destination.display().to_string())
    ));
    Ok(success(render(output, human.join("\n"), &value)))
}

fn print_result(result: &IngestResult, output: OutputMode) -> Result<CliOutcome, CliError> {
    let value = ingest_json(result);
    let mut human = summary_lines(result);
    if let Some(markdown) = &result.markdown {
        // The extracted text is tool-written output of a user-supplied
        // document (pdftotext/pandoc/OCR of an untrusted file), so the human
        // block gets the same block-sanitizer treatment as the artifacts and
        // code terminal lanes; JSON keeps the verbatim text.
        human.push(crate::support::collapse_block_control_characters(markdown));
    }
    Ok(success(render(output, human.join("\n"), &value)))
}

fn summary_lines(result: &IngestResult) -> Vec<String> {
    // `basename` comes from a user-named path; a filename carrying a tab,
    // newline, or ESC would forge rows or terminal escapes in the human
    // table (feedback's own stated rule for argv-derived cells — round-37
    // review applies it here; JSON keeps verbatim).
    let basename = crate::support::collapse_control_characters(&result.basename);
    let mut lines = vec![
        format!("File: {basename}"),
        format!("Kind: {}", result.kind),
        format!("Tokens: {}", result.token_estimate),
        format!("Bytes: {}", result.byte_size),
    ];
    if let Some(warning) = &result.warning {
        // Warnings may span multiple lines and can carry control characters
        // from member names or tool stderr; the block sanitizer keeps newlines
        // and tabs while collapsing ESC/CR/C0 noise (JSON stays verbatim and
        // escapes controls through serde_json).
        lines.push(format!(
            "Warning: {}",
            collapse_block_control_characters(&translate_ingest_warning(warning))
        ));
    }
    lines
}

fn ingest_json(result: &IngestResult) -> serde_json::Value {
    serde_json::json!({
        "kind": result.kind,
        "basename": result.basename,
        "path": result.path,
        "markdown": result.markdown,
        "token_estimate": result.token_estimate,
        "byte_size": result.byte_size,
        "warning": result.warning.as_deref().map(translate_ingest_warning),
        "extraction_incomplete": result.extraction_incomplete,
    })
}

/// Translates the path-policy refusals `validate_path` can return.
///
/// Same boundary technique as `feedback::translate_feedback_text` and
/// `deps::translate_deps_error`: known messages get English copy, anything
/// unrecognized passes through unchanged rather than being dropped.
///
/// The `$HOME` refusal gets more than a literal translation. `not under $HOME`
/// is a constraint a CLI user hits routinely (`/tmp/report.docx`, a mounted
/// share, `/var/…`) and the upstream wording never says what to do about it,
/// so the English copy states the rule plainly.
fn translate_ingest_error(message: &str) -> String {
    // `platform::os::validate_upload_location` (posix + the non-unix
    // fallback both use this exact wording).
    if let Some(rest) = message.strip_suffix(" not under $HOME") {
        let path = rest.strip_prefix("path ").unwrap_or(rest);
        return format!(
            "{path} is outside the user's home directory; the file to ingest must live under \
             your home directory — copy or move it there first"
        );
    }
    // `platform::path_policy::check_sensitive_components`.
    if let Some(rest) = message.strip_prefix("path ") {
        // 前缀/后缀变体的分隔符更长,必须先于精确组件变体尝试,否则会把
        // "prefix .env." / "suffix .env" 整体当成组件名回显。
        if let Some((path, prefix)) = rest.split_once(" crosses sensitive component prefix ") {
            return format!(
                "{path} crosses the credential path component prefix `{prefix}`; files under \
                 credential locations are never read into a model context"
            );
        }
        if let Some((path, suffix)) = rest.split_once(" crosses sensitive component suffix ") {
            return format!(
                "{path} crosses the credential path component suffix `{suffix}`; files under \
                 credential locations are never read into a model context"
            );
        }
        if let Some((path, component)) = rest.split_once(" crosses sensitive component ") {
            return format!(
                "{path} crosses the credential path component `{component}`; files under \
                 credential locations are never read into a model context"
            );
        }
        // Round-14 review: the directory-scoped-tail message this PR's third
        // blocklist list made reachable (`path X crosses a directory-scoped
        // credential file`, from `blocked_path_tail_hit`) gets the same
        // family guidance copy its four siblings carry; without the arm it
        // falls through verbatim.
        if let Some(path) = rest.strip_suffix(" crosses a directory-scoped credential file") {
            return format!(
                "{path} sits under a credential directory sequence; files under credential \
                 locations are never read into a model context"
            );
        }
        if let Some(path) = rest.strip_suffix(" is in system-sensitive area") {
            return format!("{path} is in a system-sensitive area and is never read");
        }
        if let Some((path, detail)) = rest.split_once(" is not readable: ") {
            return format!("{path} is not readable: {detail}");
        }
        if let Some(path) = rest.strip_suffix(" is not a file") {
            return format!("{path} is not a regular file");
        }
    }
    message.to_owned()
}

/// Translates the `IngestResult::warning` chip text.
///
/// These strings are GUI i18n copy rendered as a chip next to the attachment;
/// printed verbatim by an English tool they are unreadable. The list is
/// enumerated from the feature sources that can produce a warning on the
/// `ingest_attachment` path — `features/files/{file_ingest, text_decode,
/// ingest_pdf, ingest_office, ingest_email, ingest_archive}.rs` — and must be
/// revisited when those add a case. Unknown text passes through unchanged
/// (same rule as the two sibling translators): a warning the CLI cannot name
/// is still worth more to the user than no warning at all.
///
/// Not listed here: the hard size/archive limits. `ingest_attachment` turns
/// those into stable wire codes (`attachment_file_too_large`, …) on the `Err`
/// side, so they never reach this field — only `ingest()`, which the CLI does
/// not call, renders them as warnings.
fn translate_ingest_warning(warning: &str) -> String {
    warning
        .lines()
        .map(translate_ingest_warning_line)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Translates one warning line. A line is either a top-level diagnostic
/// (`prefix: …` or fixed copy) or an archive member line (`member: inner`).
///
/// Known top-level prefixes are matched on the full line FIRST; only lines
/// that are not a known prefix are split into `member: inner`. The anchored
/// fixed-copy gate defers to the member splitter when the line is shaped like
/// a member line (see [`translate_anchored_fixed_copy_warning`]), and the
/// last-resort needle table runs only on the inner warning, never on the
/// member prefix — otherwise a member named `budget_7z.xlsx`, `scan_OCR.xlsx`
/// or `缺少 资料.zip` would produce a tool-install hint or lose its name.
fn translate_ingest_warning_line(line: &str) -> String {
    if let Some(translated) = translate_structured_warning(line) {
        return translated;
    }
    if let Some((member, translated_inner)) = split_member_warning_line(line) {
        return format!("{member}: {translated_inner}");
    }
    if line.contains(": ") {
        // Member-like line whose inner warning is unknown: keep it verbatim
        // instead of running the needle table over the member prefix.
        return line.to_owned();
    }
    translate_fixed_copy_warning(line).unwrap_or_else(|| line.to_owned())
}

/// Splits a `member: inner` archive warning and translates only the inner
/// warning, leaving the member prefix untouched. Structured inner warnings
/// (anchored prefixes, count mismatch, spreadsheet gaps, omission markers) pick
/// the leftmost matching split so a nested `member: outer: inner` keeps its
/// outer prefix inside the translated tail; the fixed-copy needle table then
/// scans from the right so a member name containing `": "` stays intact.
fn split_member_warning_line(line: &str) -> Option<(&str, String)> {
    let positions: Vec<usize> = line.match_indices(": ").map(|(index, _)| index).collect();
    if positions.is_empty() {
        return None;
    }
    for &index in &positions {
        let inner = &line[index + 2..];
        if let Some(translated) = translate_structured_warning(inner) {
            return Some((&line[..index], translated));
        }
    }
    for &index in positions.iter().rev() {
        let inner = &line[index + 2..];
        if let Some(translated) = translate_fixed_copy_warning(inner) {
            return Some((&line[..index], translated));
        }
    }
    None
}

/// Translates a known anchored `prefix: tail` diagnostic. Nested known
/// prefixes in the tail are translated recursively while arbitrary OS/tool
/// error detail stays verbatim (e.g. `压缩包内容读取失败: 7z 调用失败: spawn…`).
/// A tail that is not itself a known prefix gets one structured-warning pass
/// before giving up (e.g. `压缩包内容读取失败: 7z 列表超时：…` composes a known
/// prefix with a known fixed copy that the exact-match tables own) — order
/// stays known-prefix first, then structured, then verbatim.
fn translate_known_prefix(warning: &str) -> Option<String> {
    for (prefix, english) in [
        ("文件不存在: ", "file does not exist: "),
        ("邮件正文解析失败: ", "email body parsing failed: "),
        ("邮件解析失败: ", "email parsing failed: "),
        (".msg 解析失败: ", ".msg parsing failed: "),
        ("msgconvert 转换失败: ", "msgconvert conversion failed: "),
        (
            "读取失败(可能不是文本): ",
            "read failed (may not be text): ",
        ),
        ("文件读取失败: ", "read failed: "),
        (
            "创建临时目录失败: ",
            "failed to create a temporary directory: ",
        ),
        (
            "压缩包内容读取失败: ",
            "failed to read the archive contents: ",
        ),
        (
            "解析临时目录失败: ",
            "failed to scan the temporary directory: ",
        ),
        ("pandoc 调用失败: ", "pandoc could not be started: "),
        ("pandoc 失败: ", "pandoc failed: "),
        ("pdftotext 调用失败: ", "pdftotext could not be started: "),
        ("pdftotext 失败: ", "pdftotext failed: "),
        ("pdftoppm 调用失败: ", "pdftoppm could not be started: "),
        ("pdftoppm 失败: ", "pdftoppm failed: "),
        ("tesseract 调用失败: ", "tesseract could not be started: "),
        ("tesseract 退出码 ", "tesseract exited with code "),
        ("7z 调用失败: ", "7z could not be started: "),
        ("7z 解压失败: ", "7z extraction failed: "),
        (
            "calamine 解析失败: ",
            "calamine failed to parse the workbook: ",
        ),
        (
            "打开 XLSX 结构失败: ",
            "failed to open the XLSX structure: ",
        ),
        (
            "LibreOffice 转换后读取失败: ",
            "the LibreOffice output could not be read: ",
        ),
        ("LibreOffice 转换失败: ", "LibreOffice conversion failed: "),
    ] {
        if let Some(rest) = warning.strip_prefix(prefix) {
            let tail = translate_known_prefix(rest)
                .or_else(|| translate_structured_warning(rest))
                .unwrap_or_else(|| rest.to_owned());
            return Some(format!("{english}{tail}"));
        }
    }
    None
}

/// Translates known parameterized/fixed warning shapes without using the
/// generic tool-name needles (so they can safely choose a member split point).
fn translate_structured_warning(warning: &str) -> Option<String> {
    if let Some(translated) = translate_known_prefix(warning) {
        return Some(translated);
    }
    if let Some(translated) = translate_count_mismatch_warning(warning) {
        return Some(translated);
    }
    if let Some(translated) = translate_omitted_warnings(warning) {
        return Some(translated);
    }
    if let Some(translated) = translate_archive_collection_warning(warning) {
        return Some(translated);
    }
    if let Some(translated) = translate_spreadsheet_warning(warning) {
        return Some(translated);
    }
    if let Some(translated) = translate_text_decode_warning(warning) {
        return Some(translated);
    }
    if let Some(translated) = translate_ocr_warning(warning) {
        return Some(translated);
    }
    translate_anchored_fixed_copy_warning(warning)
}

/// Distinctive opening phrases of fixed-copy warnings that may themselves
/// contain `": "` (for example Linux missing-tool copy with
/// `"请运行: sudo apt install …"`). Matching them anchored at the start keeps
/// the whole sentence intact, while a member line prefixed by its filename
/// still reaches the member splitter.
///
/// A member filename can itself open with anchored copy (`缺少 资料.zip: …`);
/// such a line must keep its member prefix. Every real anchored sentence that
/// contains `": "` carries `sudo apt install …` as the tail of every `": "`
/// segment (audit of the `*_missing_message` producers), so any other tail
/// marks a member line: this gate returns None and the caller falls to the
/// member splitter (translate the inner, keep the prefix) or the verbatim
/// pass-through for an unknown inner.
fn translate_anchored_fixed_copy_warning(warning: &str) -> Option<String> {
    const ANCHORED: &[&str] = &[
        "文档解析需要 ",
        "Office 文档预览需要 ",
        "PDF 解析需要 ",
        "PDF 预览需要 ",
        "PDF 无文字层",
        "PDF 解析组件缺失",
        "PDF 渲染组件缺失",
        "扫描件 PDF OCR 需要 ",
        "演示文稿解析需要 ",
        "文档解析组件缺失",
        "当前平台缺少可用的",
        "缺少 ",
        "邮件解析需要可用的 Python 运行时",
        ".msg 解析需要",
        "libemail-outlook-message-perl",
        "压缩包解析需要 ",
        "压缩包为空或无可识别文件",
        "嵌套压缩包未展开",
        "内置压缩包解析组件",
        "检测到密钥/私钥文件",
        "检测到音视频文件",
        "不支持的文件类型",
        "演示文稿未提取到文字",
        "内容由 OCR 提取",
        "扫描件 OCR 未识别到文字",
        "pdftoppm 未产出可识别页",
    ];
    if !ANCHORED.iter().any(|prefix| warning.starts_with(*prefix)) {
        return None;
    }
    if warning.match_indices(": ").any(|(index, _)| {
        !warning[index + 2..]
            .trim_start()
            .starts_with("sudo apt install")
    }) {
        // Member-shaped line (see the doc comment): the member prefix wins.
        return None;
    }
    translate_fixed_copy_warning(warning)
}

/// The OCR producer strings append structured detail after their fixed base
/// (`；有 {n} 页 OCR 处理失败（可能超时）`, `；页数较多，仅处理前 {m} 页`),
/// and the needle-table arms replace the whole line, dropping those counts.
/// Parsed segment-wise like the sibling structured translators: any segment
/// that does not parse (producer drift) returns None so the needle fallback
/// keeps today's whole-line behavior instead of fabricating numbers.
fn translate_ocr_warning(warning: &str) -> Option<String> {
    let (base, rest) = if let Some(rest) =
        warning.strip_prefix("扫描件 PDF，内容由 OCR 提取，可能有识别误差")
    {
        (
            "scanned PDF: the text was recovered by OCR and may contain recognition errors",
            rest,
        )
    } else if let Some(rest) = warning.strip_prefix("扫描件 OCR 未识别到文字") {
        ("OCR found no text in this scanned document", rest)
    } else {
        return None;
    };
    if rest.is_empty() {
        return Some(base.to_owned());
    }
    let segments = rest.strip_prefix('；')?;
    let mut parts = vec![base.to_owned()];
    for segment in segments.split('；') {
        if let Some(count) = segment
            .strip_prefix("页数较多，仅处理前 ")
            .and_then(|value| value.strip_suffix(" 页"))
        {
            if !is_ascii_count(count) {
                return None;
            }
            parts.push(format!(
                "only the first {count} pages were processed (page limit)"
            ));
        } else if let Some(count) = segment
            .strip_prefix("有 ")
            .and_then(|value| value.strip_suffix(" 页 OCR 处理失败（可能超时）"))
        {
            if !is_ascii_count(count) {
                return None;
            }
            parts.push(format!("{count} page(s) failed OCR (possibly timed out)"));
        } else {
            return None;
        }
    }
    Some(parts.join("; "))
}

fn is_ascii_count(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit())
}

fn translate_count_mismatch_warning(warning: &str) -> Option<String> {
    let rest = warning.strip_prefix("压缩包预检列出 ")?;
    let (listed, tail) = rest.split_once(" 个非目录成员，实际收集 ")?;
    let (collected, after) = tail.split_once(" 个文件")?;
    // Structural validation, mirroring the sibling translators: the counts
    // must be plain ASCII digits and the sentence must end right after the
    // count (empty) or continue with a full-width-parenthesized reason.
    // Anything else is a line that merely embeds the prefix shape — e.g. a
    // member named `压缩包预检列出 3 个非目录成员，实际收集 1 个文件.txt` — and
    // must pass through verbatim instead of a fabricated sentence.
    if listed.is_empty()
        || collected.is_empty()
        || !listed.chars().all(|c| c.is_ascii_digit())
        || !collected.chars().all(|c| c.is_ascii_digit())
        || !(after.is_empty() || after.starts_with('（'))
    {
        return None;
    }
    let mut translated = format!(
        "archive precheck listed {listed} non-directory members, but {collected} files were collected"
    );
    let after = after.trim();
    if !after.is_empty() {
        let reason = after
            .strip_prefix('（')
            .and_then(|value| value.strip_suffix('）'))
            .unwrap_or(after);
        let english = match reason {
            "部分成员未落盘、名称冲突或预检统计不一致" => {
                "some members may not have been extracted, member names collided, or precheck \
                 counts disagreed"
            }
            "部分成员未落盘" => "some members may not have been extracted",
            "名称冲突" => "member names collided",
            "预检统计不一致" => "precheck counts disagreed",
            _ => reason,
        };
        translated.push_str(&format!(" ({english})"));
    }
    Some(translated)
}

fn translate_omitted_warnings(warning: &str) -> Option<String> {
    let rest = warning.strip_prefix("…（其余 ")?;
    let (count, tail) = rest.split_once(" 条警告已省略）")?;
    if tail.is_empty() && !count.is_empty() && count.chars().all(|c| c.is_ascii_digit()) {
        Some(format!("… ({count} more warnings omitted)"))
    } else {
        None
    }
}

fn translate_archive_collection_warning(warning: &str) -> Option<String> {
    if warning == "7z 列表格式无法识别：未找到成员记录" {
        return Some(
            "7z listing format could not be recognized: no member records found".to_owned(),
        );
    }
    if warning == "7z 列表输出超出捕获上限：条目过多，已终止列举进程" {
        return Some(
            "7z listing output exceeded the capture limit (too many entries); listing was stopped"
                .to_owned(),
        );
    }
    if warning == "7z 列表超时：已终止列举进程，请重试" {
        return Some("7z listing timed out; listing was stopped, please retry".to_owned());
    }
    if let Some(rest) = warning.strip_prefix("压缩包成员数达到上限 ") {
        if let Some((limit, tail)) = rest.split_once("，仅收集了前 ")
            && let Some(collected) = tail.strip_suffix(" 个文件")
            && !limit.is_empty()
            && !collected.is_empty()
            && limit.chars().all(|c| c.is_ascii_digit())
            && collected.chars().all(|c| c.is_ascii_digit())
        {
            return Some(format!(
                "archive member count reached the limit of {limit}; only the first {collected} files were collected"
            ));
        }
    }
    if let Some(rest) = warning.strip_prefix("压缩包解压后总大小 ")
        && let Some((bytes, tail)) = rest.split_once(" 字节超过上限 ")
        && let Some(limit) = tail.strip_suffix(" 字节")
        && !bytes.is_empty()
        && !limit.is_empty()
        && bytes.chars().all(|c| c.is_ascii_digit())
        && limit.chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!(
            "the total extracted size of {bytes} bytes exceeds the limit of {limit} bytes"
        ));
    }
    None
}

fn translate_spreadsheet_warning(warning: &str) -> Option<String> {
    if warning == "部分工作表的值读取失败" {
        return Some("failed to read values in some worksheets".to_owned());
    }
    if warning == "表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容"
    {
        return Some(
            "spreadsheet parsing failed and fell back to CSV; the export contains only the first \
             worksheet and is not the complete file content"
                .to_owned(),
        );
    }
    let rest = warning.strip_suffix("；正文不是文件完整内容")?;
    let mut reasons = Vec::new();
    for part in rest.split('；') {
        reasons.push(translate_spreadsheet_reason(part)?);
    }
    if reasons.is_empty() {
        return None;
    }
    Some(format!(
        "{}; the body is not the complete file content",
        reasons.join("; ")
    ))
}

fn translate_spreadsheet_reason(part: &str) -> Option<String> {
    if let Some(rest) = part.strip_prefix("部分工作表的值读取失败，")
        && let Some(count) = rest.strip_suffix(" 个工作表仅余注记")
        && !count.is_empty()
        && count.chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!(
            "failed to read values in some worksheets; {count} worksheet(s) contain only notes"
        ));
    }
    if let Some(rest) = part.strip_prefix("部分公式或结构注记未提取（")
        && let Some(count) = rest.strip_suffix(" 处）")
        && !count.is_empty()
        && count.chars().all(|c| c.is_ascii_digit())
    {
        return Some(format!(
            "{count} formula or structure annotation(s) were not extracted"
        ));
    }
    None
}

fn translate_text_decode_warning(warning: &str) -> Option<String> {
    match warning {
        // text_decode's GB18030 path is a GUESS (no charset is declared in a
        // plain text file) and now ships as extraction-incomplete; the needle
        // tracks the producer string exactly.
        "文件非 UTF-8 编码，已按 GB18030/GBK 猜测转换为 UTF-8；源编码未声明，若原编码并非 GB18030/GBK，内容可能有误" =>
        {
            return Some(
                "File is not UTF-8; decoded as GB18030/GBK by guess; the source encoding was \
                 undeclared, so content may be wrong if it was not GB18030/GBK"
                    .to_owned(),
            );
        }
        // ingest_email's body charset guess (reachable bare or composed behind
        // the `邮件正文解析失败: ` known prefix — translate_known_prefix hands
        // unmatched tails to translate_structured_warning).
        "正文未声明编码，已按 GB18030 猜测解码；若原编码并非 GB18030，内容可能有误" =>
        {
            return Some(
                "Body has no declared charset; decoded by guessing GB18030; content may be \
                 wrong if the original encoding was not GB18030"
                    .to_owned(),
            );
        }
        "文件非 UTF-8 编码,已尽力还原(部分字符可能为替换符)" => {
            return Some(
                "the file is not UTF-8; it was recovered as best as possible and some characters \
                 may be replacement markers"
                    .to_owned(),
            );
        }
        _ => {}
    }
    let rest = warning.strip_prefix("检测到 ")?;
    if let Some(label) = rest.strip_suffix(" 编码,但文件字节数不完整,未读取内容") {
        return Some(format!(
            "a {label} encoding was detected but the byte count is incomplete; the content was not \
             read"
        ));
    }
    if let Some(label) = rest.strip_suffix(" 编码,但内容损坏,未读取内容") {
        return Some(format!(
            "a {label} encoding was detected but the content is corrupt; it was not read"
        ));
    }
    if let Some(label) = rest.strip_suffix(" 编码,已转换为 UTF-8") {
        let (bom, label) = match label.strip_prefix("无 BOM ") {
            Some(label) => ("BOM-less ", label),
            None => ("", label),
        };
        return Some(format!(
            "a {bom}{label} encoding was detected; the content was converted to UTF-8"
        ));
    }
    None
}

/// Fixed copy, most specific first: several of the missing-tool strings
/// mention more than one tool, and the first arm that matches is the one that
/// names the action the user actually has to take. Only ever applied to the
/// warning body (never to a member filename prefix).
fn translate_fixed_copy_warning(warning: &str) -> Option<String> {
    for (needle, english) in [
        (
            "检测到密钥/私钥文件",
            "a key or private-key file was detected; its contents were not read, so they cannot \
             reach a model",
        ),
        ("不支持的文件类型", "unsupported file type (binary)"),
        (
            "检测到音视频文件",
            "audio/video files are not transcribed locally yet; supply a transcript, or describe \
             the key points instead",
        ),
        (
            "演示文稿未提取到文字",
            "no text could be extracted from the presentation",
        ),
        (
            "内容由 OCR 提取",
            "scanned PDF: the text was recovered by OCR and may contain recognition errors",
        ),
        (
            "扫描件 OCR 未识别到文字",
            "OCR found no text in this scanned document",
        ),
        (
            "pdftoppm 未产出可识别页",
            "the PDF has no text layer and pdftoppm produced no readable page",
        ),
        (
            "PDF 无文字层",
            "the PDF has no text layer (likely a scan); the OCR fallback needs poppler-utils and \
             tesseract",
        ),
        // Ahead of the generic PDF-component arms: the Windows OCR copy names
        // Poppler too, but Tesseract is the part the user has to install.
        (
            "Tesseract",
            "running OCR needs tesseract; install it and retry",
        ),
        (
            "tesseract",
            "running OCR needs tesseract; install it and retry",
        ),
        (
            "邮件解析需要可用的 Python 运行时",
            "parsing email requires a usable Python runtime",
        ),
        (
            "libemail-outlook-message-perl",
            "parsing .msg requires the Perl Email::Outlook::Message module \
             (Debian/Ubuntu: sudo apt install libemail-outlook-message-perl)",
        ),
        (
            "压缩包为空或无可识别文件",
            "the archive is empty or holds no readable file",
        ),
        (
            "嵌套压缩包未展开（防套娃）",
            "nested archives are not expanded (recursion limit)",
        ),
        (
            "内置压缩包解析组件",
            "the bundled archive parser is missing or unusable; repair or reinstall Pinvou",
        ),
        // The text_decode GB18030/GBK string and the email-body charset-guess
        // string no longer go through this wildcard-needle table: both are
        // fixed copy held by exact-match arms of translate_text_decode_warning
        // (whose English carries the "guessed" semantics), so the needle
        // cannot mistranslate the new formats back into the old "fully
        // converted" wording.
        (
            "已尽力还原",
            "the file is not UTF-8; it was recovered as best as possible and some characters may \
             be replacement markers",
        ),
        (
            "但文件字节数不完整",
            "a UTF-16 encoding was detected but the byte count is odd; the content was not read",
        ),
        (
            "但内容损坏",
            "a UTF-16 encoding was detected but the content is corrupt; it was not read",
        ),
        (
            "已转换为 UTF-8",
            "a UTF-16 encoding was detected; the content was converted to UTF-8",
        ),
        // Missing-tool copy from `platform::os::*_missing_message`. Its
        // wording differs per platform (an apt line on Linux, a brew line on
        // macOS, a "repair the bundled copy" line on Windows), so the match is
        // on the tool name the user has to act on rather than on the sentence.
        (
            "演示文稿",
            "converting this presentation needs LibreOffice and pdftotext; install them and retry",
        ),
        (
            "Office 文档预览",
            "converting this document needs LibreOffice; install it and retry",
        ),
        (
            "LibreOffice",
            "converting this document needs LibreOffice; install it and retry",
        ),
        (
            "pandoc",
            "converting this document needs pandoc; install it and retry",
        ),
        (
            "Pandoc",
            "converting this document needs pandoc; install it and retry",
        ),
        (
            "pdftotext",
            "reading this PDF needs pdftotext (poppler); install it and retry",
        ),
        (
            "PDF 文本解析",
            "reading this PDF needs pdftotext (poppler); install it and retry",
        ),
        (
            "PDF 渲染",
            "rendering this PDF needs pdftoppm (poppler); install it and retry",
        ),
        (
            "PDF 预览",
            "rendering this PDF needs pdftoppm (poppler); install it and retry",
        ),
        (
            "Poppler",
            "this step needs poppler (pdftotext/pdftoppm); install it and retry",
        ),
        ("OCR", "running OCR needs tesseract; install it and retry"),
        ("7z", "reading this archive needs 7z; install it and retry"),
        (
            "当前平台缺少可用的文档解析组件",
            "this platform has no usable document parser",
        ),
    ] {
        if warning.contains(needle) {
            return Some(english.to_owned());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-12 复审:后缀变体(`*.env` 家族)的翻译臂——分隔符同样比
    /// 精确组件变体长,必须先于后者尝试,否则 "`suffix .env`" 会被整体
    /// 当组件名回显。
    #[test]
    fn ingest_error_translation_splits_the_component_suffix_delimiter_first() {
        let upstream = "path /home/u/deploy/production.env crosses sensitive component suffix .env";
        let translated = translate_ingest_error(upstream);
        assert!(
            translated.contains("credential path component suffix `.env`"),
            "the suffix arm must win: {translated}"
        );
        assert!(
            !translated.contains("`suffix .env`"),
            "the exact-component split must not echo the suffix delimiter's tail: {translated}"
        );
    }

    /// Round-5 复审:前缀变体分隔符更长、必须先于精确组件变体尝试——
    /// 顺序颠倒会把 "`prefix .env.`" 整体当组件名回显。此前的翻译臂
    /// 没有任何单元测试钉住(上游消息形状见 path_policy 的 format!)。
    #[test]
    fn ingest_error_translation_splits_the_component_prefix_delimiter_first() {
        let upstream = "path /home/u/.env.local crosses sensitive component prefix .env.";
        let translated = translate_ingest_error(upstream);
        assert!(
            translated.contains("credential path component prefix `.env.`"),
            "the prefix arm must win: {translated}"
        );
        assert!(
            !translated.contains("`prefix .env.`"),
            "the exact-component split must not echo the prefix delimiter's tail: {translated}"
        );

        let upstream = "path /home/u/keys/id_rsa crosses sensitive component id_rsa";
        let translated = translate_ingest_error(upstream);
        assert!(
            translated.contains("credential path component `id_rsa`"),
            "the exact-component arm must still fire: {translated}"
        );

        let upstream = "path /etc/shadow is in system-sensitive area";
        assert!(
            translate_ingest_error(upstream).contains("system-sensitive area"),
            "the system-area arm must still fire"
        );
    }

    /// Round-14 review: the directory-scoped-tail message (reachable since
    /// the `BLOCKED_PATH_TAILS` leg joined `check_sensitive_components`)
    /// must get the family guidance copy instead of the raw pass-through.
    #[test]
    fn ingest_error_translation_covers_the_directory_scoped_tail_arm() {
        let upstream = "path /home/u/.m2/settings.xml crosses a directory-scoped credential file";
        let translated = translate_ingest_error(upstream);
        assert!(
            translated.contains("credential directory sequence"),
            "the tail arm must add the family guidance: {translated}"
        );
        assert!(
            !translated.starts_with("path /home/u/.m2/settings.xml crosses"),
            "the raw message must not pass through verbatim: {translated}"
        );
    }

    #[test]
    fn ingest_warning_translates_multiline_archive_members_individually() {
        let warning = "gbk note.txt: 文件非 UTF-8 编码，已按 GB18030/GBK 猜测转换为 UTF-8；源编码未声明，若原编码并非 GB18030/GBK，内容可能有误\n\
                       broken.bin: 不支持的文件类型(二进制)";
        let translated = translate_ingest_warning(warning);
        let lines: Vec<&str> = translated.lines().collect();
        assert_eq!(lines.len(), 2, "{translated}");
        assert!(lines[0].starts_with("gbk note.txt: "), "{translated}");
        assert!(
            lines[0].contains("decoded as GB18030/GBK by guess"),
            "{translated}"
        );
        assert!(lines[0].contains("may be wrong"), "{translated}");
        assert_eq!(
            lines[1], "broken.bin: unsupported file type (binary)",
            "{translated}"
        );
    }

    #[test]
    fn ingest_warning_translates_nested_email_failure_and_count_mismatch() {
        assert_eq!(
            translate_ingest_warning("inner.zip: 嵌套压缩包未展开（防套娃）"),
            "inner.zip: nested archives are not expanded (recursion limit)"
        );
        assert_eq!(
            translate_ingest_warning("mail.eml: 邮件正文解析失败: invalid base64 body"),
            "mail.eml: email body parsing failed: invalid base64 body"
        );
        let count = translate_ingest_warning(
            "压缩包预检列出 4 个非目录成员，实际收集 2 个文件（部分成员未落盘）",
        );
        assert!(count.contains("4 non-directory members"), "{count}");
        assert!(count.contains("2 files"), "{count}");
        assert_eq!(
            translate_ingest_warning(
                "压缩包预检列出 4 个非目录成员，实际收集 2 个文件（部分成员未落盘、名称冲突或预检统计不一致）"
            ),
            "archive precheck listed 4 non-directory members, but 2 files were collected (some \
             members may not have been extracted, member names collided, or precheck counts \
             disagreed)"
        );
    }

    #[test]
    fn ingest_warning_translation_keeps_member_prefixes_intact() {
        let formula = translate_ingest_warning(
            "budget_7z.xlsx: 部分公式或结构注记未提取（2 处）；正文不是文件完整内容",
        );
        assert_eq!(
            formula,
            "budget_7z.xlsx: 2 formula or structure annotation(s) were not extracted; the body \
             is not the complete file content"
        );
        assert!(!formula.contains("needs 7z"), "{formula}");

        let ocr = translate_ingest_warning(
            "scan_OCR.xlsx: 部分工作表的值读取失败，3 个工作表仅余注记；正文不是文件完整内容",
        );
        assert!(ocr.starts_with("scan_OCR.xlsx: "), "{ocr}");
        assert!(ocr.contains("3 worksheet(s) contain only notes"), "{ocr}");
        assert!(!ocr.contains("needs tesseract"), "{ocr}");

        let colon_member = translate_ingest_warning(
            "2026: Q1 report.txt: 文件非 UTF-8 编码，已按 GB18030/GBK 猜测转换为 UTF-8；源编码未声明，若原编码并非 GB18030/GBK，内容可能有误",
        );
        assert!(
            colon_member.starts_with("2026: Q1 report.txt: File is not UTF-8;"),
            "{colon_member}"
        );
        assert!(
            colon_member.contains("GB18030/GBK by guess"),
            "{colon_member}"
        );

        let nested_member = translate_ingest_warning(
            "2026: Q1 report.zip: 压缩包内容读取失败: 7z 调用失败: spawn failed",
        );
        assert!(
            nested_member.starts_with("2026: Q1 report.zip: failed to read the archive contents: "),
            "{nested_member}"
        );
        assert!(
            nested_member.contains("7z could not be started: spawn failed"),
            "{nested_member}"
        );

        // A colon-bearing member with an unknown inner warning must stay
        // untouched, not be attributed to the filename's tool-like token.
        for unknown_line in [
            "notes_7z.txt: something unexpected happened",
            "scan_OCR.txt: something unexpected happened",
            "pandoc_notes.txt: something unexpected happened",
        ] {
            assert_eq!(
                translate_ingest_warning(unknown_line),
                unknown_line,
                "member prefix must not trigger a tool hint"
            );
        }
    }

    #[test]
    fn ingest_warning_translates_nested_top_level_prefixes() {
        assert_eq!(
            translate_ingest_warning(
                "压缩包内容读取失败: 7z 调用失败: spawn 7z failed: program not found"
            ),
            "failed to read the archive contents: 7z could not be started: spawn 7z failed: \
             program not found"
        );
    }

    #[test]
    fn ingest_warning_keeps_platform_install_hints_intact() {
        assert_eq!(
            translate_ingest_warning("文档解析需要 pandoc，请运行: sudo apt install pandoc"),
            "converting this document needs pandoc; install it and retry"
        );
        assert_eq!(
            translate_ingest_warning(
                "doc.docx: 文档解析需要 pandoc，请运行: sudo apt install pandoc"
            ),
            "doc.docx: converting this document needs pandoc; install it and retry"
        );
        assert_eq!(
            translate_ingest_warning("PDF 预览需要 poppler-utils: sudo apt install poppler-utils"),
            "rendering this PDF needs pdftoppm (poppler); install it and retry"
        );
    }

    /// Round-6 review P3: an archive member NAMED `缺少 资料.zip` produces
    /// `缺少 资料.zip: <inner>`; the anchored `缺少 ` gate must not swallow
    /// the member prefix into a whole-line fixed-copy translation. Real
    /// anchored copy with `": "` always ends in a `sudo apt install` hint, so
    /// any other tail defers to the member splitter (or verbatim).
    #[test]
    fn ingest_warning_translation_keeps_member_prefix_on_anchored_copy_member_names() {
        assert_eq!(
            translate_ingest_warning("缺少 资料.zip: 不支持的文件类型(二进制)"),
            "缺少 资料.zip: unsupported file type (binary)"
        );
        // Unknown inner: verbatim, member name preserved (no tool hint from
        // a needle that happens to sit in the filename).
        let unknown = "缺少 pandoc 备份.zip: something unexpected happened";
        assert_eq!(translate_ingest_warning(unknown), unknown);

        // Real macOS missing-tool copy (no `": "`) still translates whole.
        let macos_copy = "缺少 pandoc。可通过 Homebrew 安装（brew install pandoc），或从 https://pandoc.org/installing.html 下载。";
        assert_eq!(
            translate_ingest_warning(macos_copy),
            "converting this document needs pandoc; install it and retry"
        );

        // Real Linux missing-tool copy (`": "` + install hint) still
        // translates whole.
        assert_eq!(
            translate_ingest_warning("压缩包解析需要 7z: sudo apt install p7zip-full"),
            "reading this archive needs 7z; install it and retry"
        );

        // A nested member whose inner warning is itself the install copy:
        // prefix preserved, inner translated.
        assert_eq!(
            translate_ingest_warning(
                "缺少 资料.zip: 压缩包解析需要 7z: sudo apt install p7zip-full"
            ),
            "缺少 资料.zip: reading this archive needs 7z; install it and retry"
        );

        // An adversarial filename embedding an install hint still keeps the
        // member prefix: the non-hint tail after the last `": "` defers.
        let trap = "缺少 X: sudo apt install trap.zip: 不支持的文件类型(二进制)";
        assert_eq!(
            translate_ingest_warning(trap),
            "缺少 X: sudo apt install trap.zip: unsupported file type (binary)"
        );
    }

    /// Round-6 review P3: the OCR warnings carry page counts and failure
    /// detail after the fixed base; the needle arms replaced the whole line
    /// and dropped them.
    #[test]
    fn ingest_warning_translates_ocr_warnings_with_page_and_failure_details() {
        assert_eq!(
            translate_ingest_warning(
                "扫描件 PDF，内容由 OCR 提取，可能有识别误差；页数较多，仅处理前 6 页；有 2 页 OCR 处理失败（可能超时）"
            ),
            "scanned PDF: the text was recovered by OCR and may contain recognition errors; \
             only the first 6 pages were processed (page limit); 2 page(s) failed OCR \
             (possibly timed out)"
        );
        assert_eq!(
            translate_ingest_warning("扫描件 PDF，内容由 OCR 提取，可能有识别误差"),
            "scanned PDF: the text was recovered by OCR and may contain recognition errors"
        );
        assert_eq!(
            translate_ingest_warning("扫描件 OCR 未识别到文字；有 3 页 OCR 处理失败（可能超时）"),
            "OCR found no text in this scanned document; 3 page(s) failed OCR (possibly timed \
             out)"
        );
        assert_eq!(
            translate_ingest_warning("扫描件 OCR 未识别到文字"),
            "OCR found no text in this scanned document"
        );
        // Member-prefixed shape keeps the prefix and the detail.
        assert_eq!(
            translate_ingest_warning(
                "scan.pdf: 扫描件 OCR 未识别到文字；有 1 页 OCR 处理失败（可能超时）"
            ),
            "scan.pdf: OCR found no text in this scanned document; 1 page(s) failed OCR \
             (possibly timed out)"
        );
        // A count that is not ASCII digits must not be fabricated into the
        // structured sentence; producer drift falls back to the needle arm.
        let non_digit = "扫描件 OCR 未识别到文字；有 三 页 OCR 处理失败（可能超时）";
        assert_eq!(
            translate_ingest_warning(non_digit),
            "OCR found no text in this scanned document"
        );
    }

    #[test]
    fn ingest_warning_translates_spreadsheet_gaps_fallback_and_omissions() {
        assert_eq!(
            translate_ingest_warning("部分公式或结构注记未提取（2 处）；正文不是文件完整内容"),
            "2 formula or structure annotation(s) were not extracted; the body is not the \
             complete file content"
        );
        assert_eq!(
            translate_ingest_warning(
                "部分工作表的值读取失败，2 个工作表仅余注记；部分公式或结构注记未提取（3 处）；正文不是文件完整内容"
            ),
            "failed to read values in some worksheets; 2 worksheet(s) contain only notes; \
             3 formula or structure annotation(s) were not extracted; the body is not the \
             complete file content"
        );
        assert_eq!(
            translate_ingest_warning(
                "表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容"
            ),
            "spreadsheet parsing failed and fell back to CSV; the export contains only the \
             first worksheet and is not the complete file content"
        );
        assert_eq!(
            translate_ingest_warning("…（其余 5 条警告已省略）"),
            "… (5 more warnings omitted)"
        );
        assert!(
            translate_ingest_warning("a.txt: 嵌套压缩包未展开（防套娃）\n…（其余 4 条警告已省略）")
                .ends_with("… (4 more warnings omitted)")
        );
    }

    #[test]
    fn ingest_warning_translates_archive_collection_and_listing_limits() {
        assert_eq!(
            translate_ingest_warning("压缩包成员数达到上限 200，仅收集了前 200 个文件"),
            "archive member count reached the limit of 200; only the first 200 files were collected"
        );
        assert_eq!(
            translate_ingest_warning("压缩包解压后总大小 104857601 字节超过上限 104857600 字节"),
            "the total extracted size of 104857601 bytes exceeds the limit of 104857600 bytes"
        );
        assert_eq!(
            translate_ingest_warning("7z 列表格式无法识别：未找到成员记录"),
            "7z listing format could not be recognized: no member records found"
        );
        assert_eq!(
            translate_ingest_warning("7z 列表输出超出捕获上限：条目过多，已终止列举进程"),
            "7z listing output exceeded the capture limit (too many entries); listing was stopped"
        );
        assert_eq!(
            translate_ingest_warning("7z 列表超时：已终止列举进程，请重试"),
            "7z listing timed out; listing was stopped, please retry"
        );
    }

    /// Composed shape (known prefix + known fixed-copy tail): `压缩包内容读取失败: `
    /// followed by one of the three listing-failure copies. Before the fix the
    /// known-prefix tail only recursed on itself, so all three stalled in the
    /// CJK original; after the fix the tail passes through the structured
    /// warning table once before giving up, translating the whole line into
    /// English.
    #[test]
    fn ingest_warning_translates_composed_listing_failures_into_english() {
        for (upstream, tail) in [
            (
                "压缩包内容读取失败: 7z 列表格式无法识别：未找到成员记录",
                "7z listing format could not be recognized: no member records found",
            ),
            (
                "压缩包内容读取失败: 7z 列表输出超出捕获上限：条目过多，已终止列举进程",
                "7z listing output exceeded the capture limit (too many entries); listing was \
                 stopped",
            ),
            (
                "压缩包内容读取失败: 7z 列表超时：已终止列举进程，请重试",
                "7z listing timed out; listing was stopped, please retry",
            ),
        ] {
            let translated = translate_ingest_warning(upstream);
            assert_eq!(
                translated,
                format!("failed to read the archive contents: {tail}"),
                "{upstream}"
            );
            assert!(
                !translated
                    .chars()
                    .any(|ch| ('\u{4e00}'..='\u{9fff}').contains(&ch) || ch == '：' || ch == '，'),
                "composed listing failure must be fully English: {translated}"
            );
        }

        // An unknown tail stays verbatim (only the known prefix is translated).
        assert_eq!(
            translate_ingest_warning("压缩包内容读取失败: unrecognized tool detail"),
            "failed to read the archive contents: unrecognized tool detail"
        );
    }

    /// Structural check for the count-mismatch arm: a member filename that
    /// happens to embed the prefix shape (digit part valid but the sentence
    /// never closes at a full-width parenthesis) must not be assembled into a
    /// fabricated mismatch sentence; a count with non-ASCII digits likewise
    /// passes through verbatim.
    #[test]
    fn ingest_warning_does_not_fabricate_counts_from_member_filenames() {
        let adversarial =
            "压缩包预检列出 3 个非目录成员，实际收集 1 个文件.txt: something unexpected happened";
        assert_eq!(
            translate_ingest_warning(adversarial),
            adversarial,
            "a member filename embedding the prefix shape must pass through verbatim"
        );
        // Another shape: a tail between the name and the full-width
        // parenthesis (`.txt（备注）`) is also left untranslated.
        let parenthesized_tail = "压缩包预检列出 3 个非目录成员，实际收集 1 个文件.txt（备注）";
        assert_eq!(
            translate_ingest_warning(parenthesized_tail),
            parenthesized_tail
        );

        // Digit validation (mirroring the siblings): a count that is not ASCII
        // digits passes through verbatim.
        let non_digit = "压缩包预检列出 三 个非目录成员，实际收集 1 个文件（部分成员未落盘）";
        assert_eq!(translate_ingest_warning(non_digit), non_digit);

        // The real producer shape (ASCII digits + a full-width-parenthesis
        // reason) is translated as usual.
        assert_eq!(
            translate_ingest_warning(
                "压缩包预检列出 4 个非目录成员，实际收集 2 个文件（部分成员未落盘）"
            ),
            "archive precheck listed 4 non-directory members, but 2 files were collected \
             (some members may not have been extracted)"
        );
    }

    /// text_decode's new GB18030 "guessed" copy and ingest_email's body
    /// charset-guess copy: the three reachability paths — standalone, behind
    /// a member prefix, and composed behind a known-prefix tail.
    #[test]
    fn ingest_warning_translates_guessed_gb18030_and_email_body_charset_needles() {
        let guessed = "文件非 UTF-8 编码，已按 GB18030/GBK 猜测转换为 UTF-8；源编码未声明，若原编码并非 GB18030/GBK，内容可能有误";
        assert_eq!(
            translate_ingest_warning(guessed),
            "File is not UTF-8; decoded as GB18030/GBK by guess; the source encoding was \
             undeclared, so content may be wrong if it was not GB18030/GBK"
        );
        assert_eq!(
            translate_ingest_warning(format!("note.txt: {guessed}").as_str()),
            "note.txt: File is not UTF-8; decoded as GB18030/GBK by guess; the source \
             encoding was undeclared, so content may be wrong if it was not GB18030/GBK"
        );

        let body_charset =
            "正文未声明编码，已按 GB18030 猜测解码；若原编码并非 GB18030，内容可能有误";
        assert_eq!(
            translate_ingest_warning(body_charset),
            "Body has no declared charset; decoded by guessing GB18030; content may be wrong \
             if the original encoding was not GB18030"
        );
        // Composed behind the `邮件正文解析失败: ` known-prefix tail (the shape
        // ingest_email actually produces).
        assert_eq!(
            translate_ingest_warning(format!("邮件正文解析失败: {body_charset}").as_str()),
            "email body parsing failed: Body has no declared charset; decoded by guessing \
             GB18030; content may be wrong if the original encoding was not GB18030"
        );
    }

    #[test]
    fn warning_human_output_collapses_block_control_characters() {
        let result = IngestResult {
            kind: "xlsx".into(),
            basename: "book.xlsx".into(),
            path: "/home/u/book.xlsx".into(),
            markdown: Some("body".into()),
            token_estimate: 1,
            byte_size: 10,
            warning: Some(
                "部分工作表的值读取失败，1 个工作表仅余注记；正文不是文件完整内容\n\x1b[31mred\x07"
                    .into(),
            ),
            extraction_incomplete: true,
        };
        let lines = summary_lines(&result);
        let warning = lines
            .iter()
            .find(|line| line.starts_with("Warning: "))
            .expect("warning line present");
        assert!(
            warning.contains("failed to read values in some worksheets"),
            "{warning}"
        );
        assert!(
            !warning
                .chars()
                .any(|ch| ch.is_control() && ch != '\n' && ch != '\t'),
            "control characters must be collapsed: {warning:?}"
        );
    }

    #[test]
    fn ingest_json_includes_extraction_incomplete_flag() {
        let mut result = IngestResult {
            kind: "archive".into(),
            basename: "sample.zip".into(),
            path: "/home/u/sample.zip".into(),
            markdown: Some("partial".into()),
            token_estimate: 1,
            byte_size: 10,
            warning: Some("member.txt: 嵌套压缩包未展开（防套娃）".into()),
            extraction_incomplete: true,
        };
        let value = ingest_json(&result);
        assert_eq!(value["extraction_incomplete"], serde_json::json!(true));
        assert_eq!(
            value["warning"],
            serde_json::json!("member.txt: nested archives are not expanded (recursion limit)")
        );

        result.extraction_incomplete = false;
        result.warning = None;
        let complete = ingest_json(&result);
        assert_eq!(complete["extraction_incomplete"], serde_json::json!(false));
    }
}
