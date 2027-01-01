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

use crate::support::{collapse_control_characters, render, success};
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
    // The spreadsheet annotation-omission disclosure travels inside the
    // written markdown (which retains it); without this line the human
    // receipt would stay silent about the omission, since the `warning`
    // chip is reserved for value-level incompleteness. The JSON output
    // already embeds the verbatim markdown (review 2026-12-28: the receipt
    // must carry the disclosure too). The wording follows the producer's
    // attested scope (round-6 review): a formula-only workbook has no stored
    // cell values and no evaluated results, so "cell values are unaffected"
    // would be misleading there, and the detection comes from the struct
    // flag rather than string-matching the markdown (P3: any document can
    // quote the note text).
    match result.annotation_omission_scope {
        file_ingest::AnnotationOmissionScope::ValuesWithOmittedAnnotations => {
            human.push(
                "Note: some worksheet formula/structure annotations were not extracted \
                 (cell values are unaffected); the output file discloses this in its \
                 opening note."
                    .into(),
            );
        }
        file_ingest::AnnotationOmissionScope::AnnotationsOnly => {
            human.push(
                "Note: the output carries only worksheet annotation notes — uncached \
                 formulas were not evaluated and no stored cell values are included; \
                 the output file discloses the partial extraction in its opening note."
                    .into(),
            );
        }
        file_ingest::AnnotationOmissionScope::CompleteWithoutStoredValues => {
            // Round-16 review P2 route a: the extraction is complete (nothing
            // was omitted, so there is no disclosure to point at) but the
            // body still holds no stored cell values — the receipt must not
            // claim "cell values are unaffected" and must not repeat an
            // omission disclosure.
            // Round-39 review P3: the CSV-fallback-failure path retains this
            // scope alongside the conversion-failure warning; reserving the
            // "complete" claim for warning-free results keeps the receipt
            // self-consistent — the Warning line above already tells that
            // story, and the retained diagnostics lose no values.
            if result.warning.is_none() {
                human.push(
                    "Note: the extraction is complete but carries only worksheet \
                     annotation notes — uncached formulas were not evaluated and \
                     no stored cell values are included."
                        .into(),
                );
            }
        }
        file_ingest::AnnotationOmissionScope::None => {}
    }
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
        lines.push(format!("Warning: {}", translate_ingest_warning(warning)));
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
    // Prefixed diagnostics run FIRST. Their tail is the underlying OS/tool
    // error (already English, or a path) and is kept verbatim; matching them
    // before the tool-name table below also stops `pdftotext 失败: …` from
    // being mistaken for the "pdftotext is not installed" copy.
    for (prefix, english) in [
        ("文件不存在: ", "file does not exist: "),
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
            "LibreOffice 转换后读取失败: ",
            "the LibreOffice output could not be read: ",
        ),
        ("LibreOffice 转换失败: ", "LibreOffice conversion failed: "),
    ] {
        if let Some(rest) = warning.strip_prefix(prefix) {
            return format!("{english}{rest}");
        }
    }
    // Fixed copy, most specific first: several of the missing-tool strings
    // mention more than one tool, and the first arm that matches is the one
    // that names the action the user actually has to take.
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
            "内置压缩包解析组件",
            "the bundled archive parser is missing or unusable; repair or reinstall Pinvou",
        ),
        (
            "已按 GB18030/GBK 转换为 UTF-8",
            "the file is not UTF-8; it was decoded as GB18030/GBK and converted to UTF-8",
        ),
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
            return english.to_owned();
        }
    }
    warning.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `--output` receipt must repeat the spreadsheet annotation-omission
    /// disclosure: the written file retains the note, but without this line
    /// the terminal receipt stays silent about it (the `warning` chip is
    /// reserved for value-level incompleteness; review 2026-12-28). The
    /// wording follows the producer-attested scope (round-6 review; round-16
    /// review P2 adds the complete-but-valueless quadrant): a formula-only
    /// workbook must not be told "cell values are unaffected", a complete
    /// formula-only extraction must not repeat an omission that never
    /// happened, and a markdown body that merely quotes the note text must
    /// not grow a spreadsheet receipt line at all (P3: detection comes from
    /// the struct flag, not string matching).
    #[test]
    fn write_file_receipt_repeats_the_annotation_omission_disclosure() {
        let omission_note =
            "> 注：工作表公式或结构注记未全部提取（单元格数值不受影响）。\n\nA | B\n1 | 2\n";
        let result = IngestResult {
            kind: "xlsx".into(),
            basename: "report.xlsx".into(),
            path: "/tmp/report.xlsx".into(),
            markdown: Some(omission_note.to_owned()),
            token_estimate: 12,
            byte_size: 128,
            warning: None,
            annotation_omission_scope:
                file_ingest::AnnotationOmissionScope::ValuesWithOmittedAnnotations,
        };
        let destination = std::env::temp_dir().join(format!(
            "pinvou-files-receipt-omission-test-{}.md",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&destination);
        let outcome = write_file(&result, &destination, OutputMode::Human).unwrap();
        let written = std::fs::read_to_string(&destination).unwrap();
        let _ = std::fs::remove_file(&destination);
        assert!(
            outcome
                .stdout
                .contains("some worksheet formula/structure annotations were not extracted"),
            "receipt must carry the disclosure: {}",
            outcome.stdout
        );
        assert!(outcome.stdout.contains("Output: "));
        assert!(
            written.contains("注：工作表公式或结构注记未全部提取"),
            "the written file must retain the disclosure itself"
        );

        // Formula-only workbook (round-6 review P2): the receipt must not
        // claim the (absent) cell values are unaffected.
        let formula_only = IngestResult {
            markdown: Some(omission_note.to_owned()),
            annotation_omission_scope: file_ingest::AnnotationOmissionScope::AnnotationsOnly,
            ..result.clone()
        };
        let destination = std::env::temp_dir().join(format!(
            "pinvou-files-receipt-formula-only-test-{}.md",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&destination);
        let outcome = write_file(&formula_only, &destination, OutputMode::Human).unwrap();
        let _ = std::fs::remove_file(&destination);
        assert!(
            outcome
                .stdout
                .contains("uncached formulas were not evaluated"),
            "formula-only receipt must state formulas were not evaluated: {}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains("cell values are unaffected"),
            "formula-only receipt must not claim cell values are unaffected: {}",
            outcome.stdout
        );

        // Round-16 review P2 route a: a COMPLETE extraction whose output is
        // formula-annotation text only — no stored values, and NO omission
        // disclosure to repeat. The receipt must state the no-values fact,
        // must not claim values are unaffected, and must stay silent about an
        // omission that never happened.
        let complete_formula_only = IngestResult {
            markdown: Some("# Sheet\n\n- A1: =SUM(1)\n".into()),
            annotation_omission_scope:
                file_ingest::AnnotationOmissionScope::CompleteWithoutStoredValues,
            ..result.clone()
        };
        let destination = std::env::temp_dir().join(format!(
            "pinvou-files-receipt-complete-formula-only-test-{}.md",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&destination);
        let outcome = write_file(&complete_formula_only, &destination, OutputMode::Human).unwrap();
        let _ = std::fs::remove_file(&destination);
        assert!(
            outcome
                .stdout
                .contains("extraction is complete but carries only worksheet annotation notes"),
            "receipt must state the complete-but-valueless scope: {}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains("no stored cell values"),
            "{}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains("cell values are unaffected"),
            "{}",
            outcome.stdout
        );
        assert!(
            !outcome.stdout.contains("were not extracted"),
            "no omission disclosure to repeat: {}",
            outcome.stdout
        );

        // Round-39 review P3: the CSV-fallback-failure path retains the
        // CompleteWithoutStoredValues scope ALONGSIDE the conversion-failure
        // warning. The "extraction is complete" claim is reserved for
        // warning-free results — juxtaposing it with the Warning line is
        // contradictory copy (the retained diagnostics lose no stored values,
        // and the warning already tells the story). The warning itself must
        // stay visible.
        let complete_with_warning = IngestResult {
            markdown: Some("## 工作表：Map\n".into()),
            warning: Some(
                "表格解析失败，已回退 CSV；导出仅含首个工作表，不是文件完整内容".into(),
            ),
            annotation_omission_scope:
                file_ingest::AnnotationOmissionScope::CompleteWithoutStoredValues,
            ..result.clone()
        };
        let destination = std::env::temp_dir().join(format!(
            "pinvou-files-receipt-complete-with-warning-test-{}.md",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&destination);
        let outcome = write_file(&complete_with_warning, &destination, OutputMode::Human).unwrap();
        let _ = std::fs::remove_file(&destination);
        assert!(
            !outcome
                .stdout
                .contains("extraction is complete but carries only worksheet annotation notes"),
            "a warned result must not claim the extraction is complete: {}",
            outcome.stdout
        );
        assert!(
            outcome.stdout.contains("Warning: "),
            "the conversion-failure warning must stay visible: {}",
            outcome.stdout
        );

        // A healthy extraction keeps the receipt free of the note. Same for a
        // markdown body that merely QUOTES the note text without the
        // producer's scope flag (P3 detection-scope regression).
        let healthy = IngestResult {
            markdown: Some("# Heading\n\nBody\n".into()),
            annotation_omission_scope: file_ingest::AnnotationOmissionScope::None,
            ..result.clone()
        };
        let destination = std::env::temp_dir().join(format!(
            "pinvou-files-receipt-healthy-test-{}.md",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&destination);
        let outcome = write_file(&healthy, &destination, OutputMode::Human).unwrap();
        let _ = std::fs::remove_file(&destination);
        assert!(
            !outcome.stdout.contains("annotations were not extracted"),
            "healthy receipt must not grow the disclosure line: {}",
            outcome.stdout
        );
        let quoted_note = IngestResult {
            kind: "text".into(),
            basename: "quote.md".into(),
            markdown: Some(format!("引文如下：\n\n{omission_note}\n正文继续。\n")),
            annotation_omission_scope: file_ingest::AnnotationOmissionScope::None,
            ..result.clone()
        };
        let destination = std::env::temp_dir().join(format!(
            "pinvou-files-receipt-quoted-note-test-{}.md",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&destination);
        let outcome = write_file(&quoted_note, &destination, OutputMode::Human).unwrap();
        let _ = std::fs::remove_file(&destination);
        assert!(
            !outcome.stdout.contains("annotations were not extracted"),
            "a text document quoting the note must not trigger the spreadsheet receipt: {}",
            outcome.stdout
        );
    }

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
}
