/// 把图片附件拷进 session workspace 的 `attachments/` 子目录,返回供 `image_analyze`
/// 使用的 **workspace 相对路径**(image_analyze 只接受不逃逸 workspace 的相对路径)。
/// 失败返回 None,上层降级为提示无法读图。
pub(crate) fn validate_staged_attachment_basename(basename: &str) -> Result<(), String> {
    if basename.is_empty() {
        return Err("basename is empty".to_string());
    }
    if basename.contains('/') || basename.contains('\\') {
        return Err("basename must not contain path separators".to_string());
    }
    let bytes = basename.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return Err("basename must not contain a drive prefix".to_string());
    }

    let mut components = std::path::Path::new(basename).components();
    match (components.next(), components.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(()),
        _ => Err("basename must be exactly one normal path component".to_string()),
    }
}

// Staging security boundary:
// - basename validation blocks traversal, absolute paths, drive prefixes, and separators;
// - canonical parent walking rejects pre-existing symlink/junction escapes;
// - create_new prevents overwriting an existing file or following a pre-existing target link;
// - exclusive reservation gives benign concurrent writers distinct names.
//
// This does not claim to defeat a malicious process that already has write access to the same
// workspace and actively swaps a parent between validation and open. Such a process already has
// equivalent write authority; closing that residual race requires platform-specific handle-relative
// APIs (for example openat-style directory handles), deliberately outside this local staging helper.
fn prepare_staging_directory(
    workspace: &std::path::Path,
    attachment_dir: &str,
) -> Option<(String, std::path::PathBuf, std::path::PathBuf)> {
    let attachment_dir = attachment_dir.trim_end_matches('/');
    let relative = std::path::Path::new(attachment_dir);
    if relative.as_os_str().is_empty() || relative.is_absolute() {
        return None;
    }
    let components = relative
        .components()
        .map(|component| match component {
            std::path::Component::Normal(name) => Some(name.to_os_string()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;

    std::fs::create_dir_all(workspace).ok()?;
    let canonical_workspace = std::fs::canonicalize(workspace).ok()?;
    let mut canonical_parent = canonical_workspace.clone();
    for component in components {
        canonical_parent.push(component);
        match std::fs::create_dir(&canonical_parent) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
        let metadata = std::fs::symlink_metadata(&canonical_parent).ok()?;
        if !metadata.is_dir() {
            return None;
        }
        let resolved = std::fs::canonicalize(&canonical_parent).ok()?;
        if !resolved.starts_with(&canonical_workspace) {
            return None;
        }
        // Continue from the resolved parent rather than the user-visible path.
        // A pre-existing link can therefore never redirect creation of the
        // next component outside the canonical execution workspace.
        canonical_parent = resolved;
    }

    Some((
        attachment_dir.to_string(),
        canonical_workspace,
        canonical_parent,
    ))
}

fn reserve_unique_staged_file(
    directory: &std::path::Path,
    initial_name: String,
    stem: &str,
    suffix: &str,
) -> Option<(std::fs::File, std::path::PathBuf, String)> {
    const MAX_CANDIDATES: usize = 10_000;
    for attempt in 0..MAX_CANDIDATES {
        let candidate = if attempt == 0 {
            initial_name.clone()
        } else {
            format!("{stem}-{attempt}{suffix}")
        };
        let path = directory.join(&candidate);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Some((file, path, candidate)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}

fn staged_target_is_safe(
    file: &std::fs::File,
    path: &std::path::Path,
    canonical_workspace: &std::path::Path,
) -> bool {
    crate::platform::filesystem::reserved_target_is_unchanged(file, path)
        && std::fs::canonicalize(path)
            .is_ok_and(|resolved| resolved.starts_with(canonical_workspace))
}

/// Discard a rejected/partial staged file: close the destination FIRST
/// (Windows cannot unlink an open handle), then remove it. Best-effort —
/// a failed unlink must not fail the staging rejection.
fn discard_staged_partial(destination: std::fs::File, path: &std::path::Path) {
    drop(destination);
    let _ = std::fs::remove_file(path);
}

pub(crate) fn stage_file_in_workspace_with_copier<F>(
    src: &str,
    basename: &str,
    workspace: &std::path::Path,
    attachment_dir: &str,
    copier: F,
) -> Option<String>
where
    F: FnOnce(&mut std::fs::File, &mut std::fs::File) -> std::io::Result<u64>,
{
    validate_staged_attachment_basename(basename).ok()?;
    let (attachment_dir, canonical_workspace, directory) =
        prepare_staging_directory(workspace, attachment_dir)?;
    let mut source = std::fs::File::open(src).ok()?;
    let (stem, suffix) = match basename.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), format!(".{e}")),
        None => (basename.to_string(), String::new()),
    };
    let (mut destination, path, candidate) =
        reserve_unique_staged_file(&directory, basename.to_string(), &stem, &suffix)?;
    if !staged_target_is_safe(&destination, &path, &canonical_workspace) {
        // The reservation created a zero-byte file; a rejected target must
        // not leave it behind (the same cleanup the copier-error arm below
        // runs — the doc contract covers every error return, not just the
        // copy itself).
        discard_staged_partial(destination, &path);
        return None;
    }
    if let Err(error) = copier(&mut source, &mut destination) {
        discard_staged_partial(destination, &path);
        // The Option contract degrades every consumer to a generic failure
        // (the GUI silently drops the attachment, headless reports a staging
        // error); log the cause so a refused cap or an IO fault — both
        // indistinguishable from "no file" downstream — stays diagnosable
        // through the log plugin, which survives the builds where stderr is
        // lost (windowed Windows) or never watched. The name is
        // Debug-escaped: a crafted basename cannot forge log lines into the
        // diagnostic stream.
        log::warn!("[pinvou3-app] staging {basename:?} failed: {error}");
        return None;
    }
    if !staged_target_is_safe(&destination, &path, &canonical_workspace) {
        // The same litter rule as the arms above: a rejected target must
        // not leave the staged file (here fully written) behind.
        discard_staged_partial(destination, &path);
        return None;
    }
    Some(format!("{attachment_dir}/{candidate}"))
}

/// The single source of the headless attachment staging cap. Round-51
/// review: this used to be a second `20 * 1024 * 1024` literal over in
/// `headless_bridge`, pinned equal to `file_ingest::MAX_FILE_BYTES` by a
/// compile-time assert that could only compile under `benchmark-hooks` —
/// a default GUI build carried no pin at all, so raising one side silently
/// diverged the other. The constant now lives HERE (an unconditionally
/// compiled module, `pub` for the CLI's `agent_task` pre-boot total via the
/// `headless_bridge` re-export below), and `headless_bridge` re-exports
/// this one definition: there is nothing left to drift, so the assert is
/// gone with the second literal.
pub const MAX_STAGED_ATTACHMENT_BYTES: u64 = crate::features::files::file_ingest::MAX_FILE_BYTES;

/// Stages an attachment into a workspace subdirectory under a controlled file
/// name; shared by the GUI attachment commands and the headless eval
/// attachment staging path.
///
/// The copy is bounded by `features::files::file_ingest::MAX_FILE_BYTES`
/// (the cap `file_ingest::ingest` enforces), which by value equals
/// [`MAX_STAGED_ATTACHMENT_BYTES`] (the cap `validate_attachments`
/// hard-fails on) — now one single definition instead of two constants
/// pinned equal, so the staging copy can never be bounded tighter or looser
/// than the validate gate. The bound exists because a
/// caller-owned source can be swapped or grown between the size check and
/// this copy (TOCTOU), and the oversized content must not land in the
/// workspace.
pub fn stage_file_in_workspace(
    src: &str,
    basename: &str,
    workspace: &std::path::Path,
    attachment_dir: &str,
) -> Option<String> {
    stage_file_in_workspace_with_copier(
        src,
        basename,
        workspace,
        attachment_dir,
        |source, destination| {
            copy_bounded(
                source,
                destination,
                crate::features::files::file_ingest::MAX_FILE_BYTES,
            )
        },
    )
}

/// The one bounded copier for staged attachments, shared by every staging call
/// site (this module's `stage_file_in_workspace` — the agentic task's per-file
/// cap included — and the eval pipeline): it caps the STAGED bytes even when a
/// caller-owned source is swapped or grows while the copy streams — the
/// pre-copy re-stat in the staging loop cannot close that window.
/// `take(max + 1)` reads exactly one byte past the cap, which is what lets the
/// over-check distinguish "at the cap" from "over it";
/// `stage_file_in_workspace_with_copier` deletes the partially written
/// destination when this returns an error.
pub(crate) fn copy_bounded(
    source: impl std::io::Read,
    mut destination: impl std::io::Write,
    max_bytes: u64,
) -> std::io::Result<u64> {
    let copied = std::io::copy(&mut source.take(max_bytes + 1), &mut destination)?;
    if copied > max_bytes {
        // "Exceeded", not "grew": the source may have been over the cap from
        // the start (the TOCTOU swap being the caller-visible case), not
        // necessarily mid-copy.
        return Err(std::io::Error::other(
            "attachment exceeded the per-file cap during staging",
        ));
    }
    Ok(copied)
}

/// Reuse a session-owned attachment that is already inside the execution
/// workspace. HTML5 desktop drops are committed there directly, so copying an
/// image again would create an unnecessary second application-owned copy.
pub(crate) fn existing_workspace_relative_file(
    src: &str,
    workspace: &std::path::Path,
) -> Option<String> {
    let canonical_workspace = std::fs::canonicalize(workspace).ok()?;
    let canonical_source = std::fs::canonicalize(src).ok()?;
    if !canonical_source.is_file() || !canonical_source.starts_with(&canonical_workspace) {
        return None;
    }
    let relative = canonical_source.strip_prefix(canonical_workspace).ok()?;
    let parts = relative
        .components()
        .map(|component| match component {
            std::path::Component::Normal(value) => value.to_str().filter(|value| !value.is_empty()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    if parts.is_empty() {
        return None;
    }
    Some(parts.join("/"))
}

/// Copy a remote-control upload into the session workspace before the
/// temporary upload directory is removed.
pub(crate) fn stage_remote_attachment_source(
    src: &str,
    basename: &str,
    workspace: &std::path::Path,
) -> Option<std::path::PathBuf> {
    let relative =
        stage_file_in_workspace(src, basename, workspace, ".pinvou3/remote-attachments")?;
    Some(workspace.join(relative))
}

/// 附件内联预算(token 估算)。单文件超过 INLINE_MAX、或多附件累计超过 TOTAL_BUDGET
/// 的部分,不再全量嵌入 prompt——256K 窗口一条消息就能撑爆(实测 5000 行 xlsx 转
/// CSV ≈ 237K tokens,直接顶穿 vLLM 262144 上限),且即使不炸窗口,小模型在超长
/// 内联里的注意力质量也差。超限附件改注入「落盘路径 + 预览」,引导模型按需
/// `read` 分页 / `bash` 聚合（底座 `read` 原生支持 offset/limit）。
pub(crate) const ATTACH_INLINE_MAX_TOKENS: u32 = 8_000;
const ATTACH_TOTAL_BUDGET_TOKENS: u32 = 16_000;

/// Rough token estimate for prompt text outside `IngestResult::token_estimate`
/// (warning lines): `chars / 4`. A producer warning can be up to thousands of
/// chars, so treating it as free lets many warned attachments overflow the
/// inline budget even though each body looks small.
fn text_token_estimate(text: &str) -> u32 {
    (text.chars().count() as u32).div_ceil(4)
}

/// Effective prompt cost of one attachment: the markdown body estimate plus
/// its warning (which `push_text_attachment_section` also emits).
fn attachment_token_budget(a: &crate::features::files::file_ingest::IngestResult) -> u32 {
    a.token_estimate
        .saturating_add(a.warning.as_deref().map(text_token_estimate).unwrap_or(0))
}
/// 路径模式的开头预览:行数与字符双上限,先到为准。
const ATTACH_PREVIEW_LINES: usize = 20;
const ATTACH_PREVIEW_MAX_CHARS: usize = 1_500;
const READ_ONLY_TOOLS_DIRECTIVE: &str =
    "当前会话只有只读工具;不要请求 bash、代码执行、write 或 edit。";
/// The zero-tool turn's equivalent: even `read` is unavailable this turn
/// (bridge `allowed_tools = Some(vec![])`), so no tool command of any kind
/// may be suggested — the model can only answer from the message text.
const NO_TOOLS_DIRECTIVE: &str = "本轮没有任何工具可用;不要请求任何工具调用,直接基于消息内容作答。";

/// The per-turn tool surface the attachment guidance may reference —
/// bridge.rs `allowed_tools`' three-way table (ADR-0024). `Full` = the
/// ordinary catalog (read + bash). `ReadOnly` = evaluation policies that
/// keep the read/file tools but drop write/bash. `NoTools` = zero tools
/// this turn: the scheduled-task creation-guide turn sends
/// `restrictTools: true`, which the bridge maps to an empty allowlist, so
/// such a turn cannot open a staged copy at all and must never be told to
/// `read`/`bash` anything (round-33 review P2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TurnToolSurface {
    Full,
    ReadOnly,
    NoTools,
}

/// 把超限附件的转换产物写进指定的 workspace 相对目录(防重名递增),返回
/// workspace 相对路径。普通对话的 text 仍直接使用原路径；scheduled 对话会复制
/// 到 run 专属目录，避免无人值守引擎依赖 workspace 外路径。
pub(crate) fn stage_text_in_workspace(
    content: &str,
    basename: &str,
    ext: &str,
    workspace: &std::path::Path,
    attachment_dir: &str,
) -> Option<String> {
    use std::io::Write as _;
    stage_text_in_workspace_inner(
        basename,
        ext,
        workspace,
        attachment_dir,
        |destination, _| destination.write_all(content.as_bytes()),
    )
}

/// Single body of the text staging lane — the same injection idiom the file
/// lane uses ([`stage_file_in_workspace_with_copier`]): the writer is a
/// parameter so tests can fault the write or swap the reserved path and pin
/// the litter rules directly, while the production lane passes the plain
/// `write_all` closure (it ignores the reserved path argument).
pub(crate) fn stage_text_in_workspace_inner<F>(
    basename: &str,
    ext: &str,
    workspace: &std::path::Path,
    attachment_dir: &str,
    writer: F,
) -> Option<String>
where
    F: FnOnce(&mut std::fs::File, &std::path::Path) -> std::io::Result<()>,
{
    validate_staged_attachment_basename(basename).ok()?;
    let (attachment_dir, canonical_workspace, directory) =
        prepare_staging_directory(workspace, attachment_dir)?;
    let stem = basename.rsplit_once('.').map_or(basename, |(s, _)| s);
    let suffix = format!(".{ext}");
    let (mut destination, path, candidate) =
        reserve_unique_staged_file(&directory, format!("{stem}{suffix}"), stem, &suffix)?;
    if !staged_target_is_safe(&destination, &path, &canonical_workspace) {
        // The reservation created a zero-byte file; a rejected target must
        // not leave it behind (the same litter rule the file lane's
        // identical arm applies — round-37 review).
        discard_staged_partial(destination, &path);
        return None;
    }
    if writer(&mut destination, &path).is_err() {
        // Deliberately leave the app-named orphan in place. Unlinking by path after a failed
        // post-check would introduce another check-then-unlink race and could delete a replacement
        // installed by a concurrent writer.
        return None;
    }
    if !staged_target_is_safe(&destination, &path, &canonical_workspace) {
        // The same litter rule as the arms above: a rejected target must
        // not leave the staged file (here fully written) behind. Unlike
        // the write-error arm, unlinking here is safe: the re-check passed
        // through THIS handle's reservation, so the path still names a file
        // this call owns (round-48 review: reconcile with the rationale
        // above — that arm's orphan belongs to nobody anymore; this one is
        // still ours).
        discard_staged_partial(destination, &path);
        return None;
    }
    Some(format!("{attachment_dir}/{candidate}"))
}

/// 转换产物落盘时的扩展名:表格是 CSV(awk/python 可直接吃),pandoc 产物是
/// markdown,其余(pdftotext/LibreOffice txt/邮件)是纯文本。
fn converted_ext(kind: &str) -> &'static str {
    match kind {
        "xlsx" | "ods" | "xls" | "et" => "csv",
        "docx" | "odt" | "archive" => "md",
        _ => "txt",
    }
}

/// Take the first few lines of the markdown as a preview and return
/// (preview, total line count). When a single line exceeds the whole preview
/// character budget, take a bounded prefix of that line — dropping whole
/// lines used to leave the converted output of a single extremely long line
/// with an empty preview: on turns with no tools at all (the scheduled-task
/// creation-guide turn, `restrictTools: true`) the agent can neither open
/// the on-disk path nor see any attachment text (round-33 review P2).
fn attachment_preview(md: &str) -> (String, usize) {
    let total_lines = md.lines().count();
    let mut preview = String::new();
    for (i, line) in md.lines().enumerate() {
        if i >= ATTACH_PREVIEW_LINES {
            break;
        }
        let remaining = ATTACH_PREVIEW_MAX_CHARS.saturating_sub(preview.chars().count());
        if remaining == 0 {
            break;
        }
        let line_chars = line.chars().count();
        if line_chars > remaining {
            // A single line longer than the whole preview budget (a minified
            // export, a converted single-line file) still contributes its
            // bounded prefix so the preview stays non-empty; terminate the
            // clipped line with `\n` so the closing Markdown fence starts on
            // its own line while respecting the char cap either way.
            preview.extend(line.chars().take(remaining));
            preview.push('\n');
            break;
        }
        preview.push_str(line);
        preview.push('\n');
    }
    (preview, total_lines)
}

/// 超限附件的注入段:落盘(text 类直接用原始路径)+ 预览 + 工具引导。
/// 显式声明「只看到预览」——否则小模型会拿前 20 行当全量数据静默作答。
/// `reference_absolute`：落盘根与引擎 cwd 不同根（原生代码会话绑项目目录）时
/// 引用绝对路径，避免引擎按项目目录解析私有目录的相对路径而落空。
fn push_large_attachment_section(
    out: &mut String,
    a: &crate::features::files::file_ingest::IngestResult,
    md: &str,
    workspace: &std::path::Path,
    attachment_dir: &str,
    stage_original_text: bool,
    reference_absolute: bool,
    tool_surface: TurnToolSurface,
) {
    // Only reuse the original on-disk text path when it is already UTF-8 plain
    // text (no conversion warning). Converted GBK/UTF-16 content is staged as
    // UTF-8 markdown so complete-content labels and bash/awk guidance point at
    // bytes that actually match.
    let read_path = if a.kind == "text" && !stage_original_text && a.warning.is_none() {
        a.path.clone()
    } else {
        match stage_text_in_workspace(
            md,
            &a.basename,
            converted_ext(&a.kind),
            workspace,
            attachment_dir,
        ) {
            Some(rel) => staged_reference(workspace, &rel, reference_absolute),
            None => {
                out.push_str(
                    "⚠️ 此文件过大无法内嵌,且转换产物落盘失败。请告知用户该附件无法处理,\
                     不要臆测其内容。\n",
                );
                return;
            }
        }
    };
    let (preview, total_lines) = attachment_preview(md);
    // Round-33 review P2: a zero-tool turn cannot open the staged copy, so
    // when the preview carries nothing usable the section would hand the
    // model a path it cannot read and zero attachment text. That shape is
    // not actionable — refuse the attachment with concrete next steps
    // instead (the staged copy stays on disk for later tool-enabled turns).
    if tool_surface == TurnToolSurface::NoTools && preview.trim().is_empty() {
        out.push_str(&format!(
            "⚠️ 此文件约 ~{} tokens,超过单附件可内嵌上限(约 {} tokens),完整内容**没有**嵌入本消息;\
             且**本轮没有任何工具**,无法读取落盘副本,开头预览也没有可用内容。\
             请告知用户:该附件本轮无法读取,请拆分文件后重新上传,或直接把需要的开头内容粘贴在消息里。\
             不要凭空臆测文件内容。\n",
            a.token_estimate, ATTACH_INLINE_MAX_TOKENS
        ));
        return;
    }
    // 抽取出过问题的超限附件（复审 P2，与 inline 臂的 round-25 review P2
    // 同源）：落盘产物只是抽取诊断/残留片段。若仍宣称「完整内容已是纯文本」
    // 并给出统计/聚合引导，模型会把诊断文本当全量数据作答。此处明确该路径
    // 不是完整内容，并撤下数据集分析引导；抽取警告随后仍按原样附在段尾。
    let extraction_degraded = a.extraction_incomplete;
    let staged_note = if extraction_degraded {
        if tool_surface == TurnToolSurface::NoTools {
            format!(
                "**注意:该文件抽取出现问题,路径 `{}` 落盘的只是抽取诊断/残留内容(共 {} 行),\
                 不是文件完整内容,不得当作数据集使用。**",
                read_path, total_lines
            )
        } else {
            format!(
                "**注意:该文件抽取出现问题,路径 `{}` 落盘的只是抽取诊断/残留内容(共 {} 行),\
                 不是文件完整内容,不得当作数据集使用;完整内容请用 `read` 或 `file_search` \
                 重新读取原文件。**",
                read_path, total_lines
            )
        }
    } else {
        format!(
            "完整内容已是纯文本,共 {} 行,路径: `{}`",
            total_lines, read_path
        )
    };
    let preview_label = if tool_surface == TurnToolSurface::NoTools {
        "本轮没有任何工具,无法读取落盘副本,下面的开头预览是本轮唯一可见的内容,\
         **绝不能**只凭预览回答涉及全文/全表的问题。"
    } else {
        "你只看到下面的开头预览,**绝不能**只凭预览回答涉及全文/全表的问题。"
    };
    out.push_str(&format!(
        "⚠️ 此文件约 ~{} tokens,过大,完整内容**没有**嵌入本消息。{}\n\
         {}\n\
         预览(仅开头部分):\n```\n{}```\n\
         需要完整内容时:\n",
        a.token_estimate, preview_label, staged_note, preview
    ));
    if extraction_degraded {
        // Degraded attachments get paged read syntax for the staged fragment
        // plus the tool constraints, never dataset-aggregation guidance.
        if tool_surface == TurnToolSurface::NoTools {
            out.push_str("- 不要把上述落盘诊断当作数据集统计或聚合\n- ");
            out.push_str(NO_TOOLS_DIRECTIVE);
            out.push('\n');
        } else {
            out.push_str("- 通读/定位已落盘片段:用 `read(path=..., offset=..., limit=...)` 分页;输出截断时增加 offset 续读\n");
            if tool_surface == TurnToolSurface::ReadOnly {
                out.push_str("- ");
                out.push_str(READ_ONLY_TOOLS_DIRECTIVE);
                out.push('\n');
            } else {
                out.push_str("- 不要把上述落盘诊断当作数据集统计或聚合\n");
            }
        }
    } else if tool_surface == TurnToolSurface::ReadOnly {
        out.push_str("- 通读/定位:用 `read(path=..., offset=..., limit=...)` 分页;输出截断时增加 offset 续读\n- ");
        out.push_str(READ_ONLY_TOOLS_DIRECTIVE);
        out.push('\n');
    } else if tool_surface == TurnToolSurface::NoTools {
        // Zero-tool turn: no read/bash/file_search command may be suggested —
        // the model cannot call anything this turn (round-33 review P2).
        out.push_str(
            "- 本轮无法读取上述落盘副本;如需完整内容,告知用户本轮读不了该附件,\
             请其拆分文件后重新上传,或把需要的片段直接粘贴在消息里,不要臆测其余内容\n- ",
        );
        out.push_str(NO_TOOLS_DIRECTIVE);
        out.push('\n');
    } else {
        out.push_str(
            "- 统计/筛选/聚合(尤其表格数据):优先用 `bash(command=...)` 写 awk 或 python,按工具声明的实际 shell 使用可用的解释器或原生命令,一次算出结果,不要逐页通读\n\
             - 通读/定位:用 `read(path=..., offset=..., limit=...)` 分页;输出截断时增加 offset 续读\n",
        );
    }
}

/// 落盘附件在消息里的引用形式：默认 workspace 相对路径（引擎 cwd 即落盘根）；
/// 落盘根与引擎 cwd 不同根时（原生代码会话绑项目目录）引用绝对路径。
fn staged_reference(
    workspace: &std::path::Path,
    relative: &str,
    reference_absolute: bool,
) -> String {
    if reference_absolute {
        workspace.join(relative).to_string_lossy().into_owned()
    } else {
        relative.to_string()
    }
}

/// Message-section rendering for non-image (text) attachments, shared by the
/// message-assembly path (`build_message_with_attachments_in_dir_with_access`) and the native
/// image-input path (`prepare_native_user_message_in_dir`): header (name/kind/bytes/token)
/// + original path, token-budget routing (small → full-content fenced block, large → staged + preview + tool guidance,
/// see `push_large_attachment_section`), and the conversion-failure warning branch. Both call paths produce
/// byte-for-byte identical output; `tool_surface` / `reference_absolute` only switch guidance wording and staged-reference form.
/// `inline_spent` accumulates the inlined token budget across attachments.
fn push_text_attachment_section(
    out: &mut String,
    a: &crate::features::files::file_ingest::IngestResult,
    workspace: &std::path::Path,
    attachment_dir: &str,
    reference_absolute: bool,
    tool_surface: TurnToolSurface,
    inline_spent: &mut u32,
) {
    push_attachment_header(out, a);
    if let Some(md) = &a.markdown {
        let budgeted_tokens = attachment_token_budget(a);
        let fits = budgeted_tokens <= ATTACH_INLINE_MAX_TOKENS
            && inline_spent.saturating_add(budgeted_tokens) <= ATTACH_TOTAL_BUDGET_TOKENS;
        if fits {
            *inline_spent = inline_spent.saturating_add(budgeted_tokens);
            if a.extraction_incomplete {
                // Degraded extraction (partial content / diagnostics only): the
                // code block is not the full content and must not claim
                // "no need to re-read", and the extraction warning must be
                // kept — otherwise a short diagnostic gets the full-content
                // label while the warning is swallowed (round-25 review P2).
                // The tool-surface constraint must also hold on the degraded
                // branch: a zero-tool turn cannot re-read the original, so
                // its note must not command `read`/`file_search`.
                if tool_surface == TurnToolSurface::NoTools {
                    out.push_str(
                        "**注意:以下代码块不是该文件的完整内容(抽取出现问题),仅供参考;\
                         不得当作完整数据使用。**\n",
                    );
                    out.push_str(NO_TOOLS_DIRECTIVE);
                    out.push('\n');
                } else {
                    out.push_str(
                        "**注意:以下代码块不是该文件的完整内容(抽取出现问题),仅供参考;\
                         完整内容请用 `read` 或 `file_search` 重新读取。**\n",
                    );
                    if tool_surface == TurnToolSurface::ReadOnly {
                        out.push_str(READ_ONLY_TOOLS_DIRECTIVE);
                        out.push('\n');
                    }
                }
                if let Some(warning) = &a.warning {
                    out.push_str(&format!("⚠️ {warning}\n"));
                }
            } else if tool_surface == TurnToolSurface::ReadOnly {
                out.push_str(
                    "**以下代码块是文件完整内容,可直接使用,不需要再调 `read` 或 `file_search` 重新读取。**\n",
                );
                out.push_str(READ_ONLY_TOOLS_DIRECTIVE);
                out.push('\n');
            } else if tool_surface == TurnToolSurface::NoTools {
                out.push_str(
                    "**以下代码块是文件完整内容,可直接使用,不需要再调 `read` 或 `file_search` 重新读取。**\n",
                );
                out.push_str(NO_TOOLS_DIRECTIVE);
                out.push('\n');
            } else {
                out.push_str(
                    "**以下代码块是文件完整内容,可直接使用,不需要再调 `read` 或 `file_search` 重新读取。**\
                     如需保存修改版本,用 `write` 以相对路径写到当前工作区(即每轮元信息的 \
                     `Current workspace` 目录);单个文件过大时拆分为多个有明确用途的文件。\n",
                );
            }
            out.push_str("```\n");
            out.push_str(md);
            if !md.ends_with('\n') {
                out.push('\n');
            }
            out.push_str("```\n");
            if !a.extraction_incomplete {
                if let Some(warning) = &a.warning {
                    // Informational warnings (encoding conversion, OCR tolerance)
                    // do not make the content incomplete, but must still surface.
                    out.push_str(&format!("⚠️ {warning}\n"));
                }
            }
        } else {
            push_large_attachment_section(
                out,
                a,
                md,
                workspace,
                attachment_dir,
                attachment_dir != "attachments",
                reference_absolute,
                tool_surface,
            );
            // 路径/预览模式同样保留抽取警告——预览只是片段,警告说明抽取本身
            // 出过问题（round-25 review P2 同源）。
            if let Some(warning) = &a.warning {
                out.push_str(&format!("⚠️ {warning}\n"));
            }
        }
    } else if let Some(warning) = &a.warning {
        out.push_str(&format!("⚠️ {warning}\n"));
    }
    out.push('\n');
}

/// Shared attachment-section header (used by the text paths and the image branch alike):
/// `### {basename} ({kind}, {bytes} bytes[, ~N tokens])` followed by the original-path line.
fn push_attachment_header(out: &mut String, a: &crate::features::files::file_ingest::IngestResult) {
    out.push_str(&format!(
        "### {} ({}, {} bytes",
        a.basename, a.kind, a.byte_size
    ));
    if a.token_estimate > 0 {
        out.push_str(&format!(", ~{} tokens", a.token_estimate));
    }
    out.push_str(")\n");
    // Real path — if the AI must use read it can still find the right location,
    // while also preventing the AI from hallucinating pseudo paths like workspace/<timestamp>-...
    out.push_str(&format!("原始路径: `{}`\n", a.path));
}

/// 按指定 workspace 相对目录拼接 user 文本 + 附件 markdown。
/// 图片拷进 workspace 后引导 LLM 调 image_analyze 读图(Qwen3.6 有视觉能力);
/// 文本类附件按 token 预算分流:小→全量内联,大→落盘+路径+预览(见常量注释)。
/// `reference_absolute` 见 `staged_reference`；普通对话与 scheduled 传 false。
/// Turns with `restrict_tools=true` (the scheduled-task creation-guide turn;
/// bridge.js sends `restrictTools: true`, so the engine's tool table is empty
/// for the turn) take `TurnToolSurface::NoTools`: the on-disk section must
/// not suggest `read`/`bash`, and an unavailable preview gets an actionable
/// size refusal.
/// `image_tools_allowed=false`(如 GAIA offline 策略禁 `image_analyze`)时,图片段
/// 改为如实告知无法读图,不得引导模型调用不存在的工具。
fn build_message_with_attachments_in_dir_with_access(
    text: String,
    attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    workspace: &std::path::Path,
    attachment_dir: &str,
    reference_absolute: bool,
    tool_surface: TurnToolSurface,
    image_tools_allowed: bool,
) -> String {
    if attachments.is_empty() {
        return text;
    }
    let mut out = String::new();
    if !text.trim().is_empty() {
        out.push_str(&text);
        out.push_str("\n\n");
    }
    out.push_str("---\n用户附上了以下文件:\n\n");
    let mut inline_spent: u32 = 0;
    for a in &attachments {
        if a.kind == "image" {
            push_attachment_header(&mut out, a);
            // 把图拷进 workspace,硬约束引导 LLM 调 image_analyze 读图。
            // 关键:不能说"你有视觉能力"——那会让模型以为可直接描述而凭空幻觉
            // (实测同一张图,不调工具时编造内容,调工具才得真相)。改成"你现在
            // 一无所知,调用前绝不描述",把模糊建议变成具体硬规则(Qwen3.6 对具体
            // 硬规则遵循好、对抽象意图无效)。
            match existing_workspace_relative_file(&a.path, workspace).or_else(|| {
                stage_file_in_workspace(&a.path, &a.basename, workspace, attachment_dir)
            }) {
                Some(rel) => {
                    let rel = staged_reference(workspace, &rel, reference_absolute);
                    if image_tools_allowed {
                        out.push_str(&format!(
                            "🖼 用户附了一张图片,存在 workspace 的 `{rel}`。\n\
                            ⚠️ 你现在**看不到这张图的任何内容**,对图里有什么**一无所知**。\
                            在调用 image_analyze 工具并拿到返回结果之前,你**绝对不能**描述、\
                            猜测或编造图里有什么——包括「这是什么」「帅吗」「什么颜色」「是不是某某文档」\
                            这类**任何**关于图的问题。凭空作答=幻觉,是严重错误。\n\
                            要回答**任何**跟这张图有关的问题,**必须先**调用:\n\
                            `image_analyze(image_path=\"{rel}\", prompt=\"<按用户问题要看的,如:描述这张图/读出文字/这是什么>\")`\n\
                            拿到工具返回的描述后,再据此如实回答用户。\n",
                        ));
                    } else {
                        out.push_str(&format!(
                            "🖼 用户附了一张图片(已存到 `{rel}`)。\n\
                            ⚠️ 本任务的工具策略没有图片查看工具(`image_analyze` 不可用),\
                            你**无法获知**这张图的内容。基于消息里的其他文本证据作答;\
                            若答案必须看图,请如实说明本次无法处理。\
                            **绝对不要**描述、猜测或编造图里有什么。凭空作答=幻觉,是严重错误。\n",
                        ));
                    }
                }
                None => {
                    out.push_str(
                        "⚠️ 这张图片暂存到 workspace 失败,无法用 image_analyze 读取。\
                        请告知用户图片无法处理,不要臆测图里的内容。\n",
                    );
                }
            }
            // The legacy assembly loop appended a blank line after every
            // attachment, image or not; keep the image section's trailing
            // newline so the assembled prompt stays byte-identical to it.
            out.push('\n');
        } else {
            push_text_attachment_section(
                &mut out,
                a,
                workspace,
                attachment_dir,
                reference_absolute,
                tool_surface,
                &mut inline_spent,
            );
        }
    }
    out.push_str("---\n");
    out
}

/// Attachment entry for normal chat/scheduled/agentic turns.
/// `restrict_tools=true` (the scheduled-task creation-guide turn: bridge.js
/// carries `restrictTools: true` and the bridge clears the turn's tool
/// table) takes the zero-tool surface: the on-disk section no longer
/// suggests `read`/`bash`, an empty preview yields an actionable size
/// refusal (round-33 review P2), and the image section discloses that
/// `image_analyze` is unavailable this turn instead of commanding a call
/// the zero-tool turn cannot make (round-39 review P2).
pub(crate) fn build_message_with_attachments_in_dir(
    text: String,
    attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    workspace: &std::path::Path,
    attachment_dir: &str,
    reference_absolute: bool,
    restrict_tools: bool,
) -> String {
    build_message_with_attachments_in_dir_with_access(
        text,
        attachments,
        workspace,
        attachment_dir,
        reference_absolute,
        if restrict_tools {
            TurnToolSurface::NoTools
        } else {
            TurnToolSurface::Full
        },
        // The image-tool guidance must carry the ACTUAL turn capability:
        // a zero-tool turn cannot call `image_analyze` any more than
        // `read`/`bash`, so it gets the unavailability disclosure instead
        // of the mandatory-call hard rule (round-39 review P2).
        !restrict_tools,
    )
}

/// 普通对话附件入口。仅 crate 内 #[cfg(test)] 测试在用（生产路径一律走
/// `build_message_with_attachments_in_dir`；scheduled chat 走上面的 run 专属目录
/// 入口）。不再从 lib.rs 再导出：集成测试改用各自的入口。
#[cfg(test)]
pub(crate) fn build_message_with_attachments(
    text: String,
    attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    workspace: &std::path::Path,
) -> String {
    build_message_with_attachments_in_dir(text, attachments, workspace, "attachments", false, false)
}

/// Test entry for zero-tool turns (the scheduled-task creation-guide turn):
/// built through the same construction path as the production
/// `restrictTools: true` channel.
#[cfg(test)]
pub(crate) fn build_tool_free_message_with_attachments(
    text: String,
    attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    workspace: &std::path::Path,
) -> String {
    build_message_with_attachments_in_dir(text, attachments, workspace, "attachments", false, true)
}

/// Restricted evaluation entry point. Attachment evidence is identical to the
/// product path, but tool guidance never advertises write, shell, or code
/// execution capabilities that the evaluation policy forbids.
/// `image_tools_allowed` mirrors the same policy for `image_analyze`: when the
/// policy excludes it, the image section discloses that instead of commanding
/// a call the model cannot make.
pub(crate) fn build_read_only_message_with_attachments(
    text: String,
    attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    workspace: &std::path::Path,
    image_tools_allowed: bool,
) -> String {
    build_message_with_attachments_in_dir_with_access(
        text,
        attachments,
        workspace,
        "attachments",
        false,
        TurnToolSurface::ReadOnly,
        image_tools_allowed,
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// 原生图片输入(设计 §9.1/§9.2,阶段 D)
// ─────────────────────────────────────────────────────────────────────────────

/// Native 路径(v0.9.5 底座官方标记方案)消息构造:图片暂存到 workspace 后
/// 在消息文本中生成 `[Attached image: <path>]` 标记行,由底座
/// `image_attach::expand_attachment_blocks` 在构建时展开为
/// `ContentBlock::ImageUrl`(data URL),并按 route 能力在请求前剥离。
/// **不注入**"看不到图"硬规则、不引导 image_analyze;非图片附件沿用现有
/// token 预算分流文本段(与 build_message_with_attachments_in_dir 同规则)。
/// `restrict_tools` mirrors `build_message_with_attachments_in_dir`: when
/// true (the scheduled-task creation-guide turn, bridge.js sends
/// `restrictTools: true`) the non-image attachment sections are built for
/// the zero-tool surface — capability-honest guidance for oversized
/// attachments instead of `read`/`bash` commands this turn cannot call
/// (round-39 review P2).
/// 标记使用暂存后的绝对路径(引擎以主进程 cwd 读文件,相对路径不可靠),
/// 不带用户原始路径(设计 §10.1)。任一图片暂存失败即 Err——不静默降级
/// 为纯文本(设计 §10.2)。
pub(crate) fn prepare_native_user_message_in_dir(
    text: String,
    attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    workspace: &std::path::Path,
    attachment_dir: &str,
    restrict_tools: bool,
) -> Result<String, String> {
    let tool_surface = if restrict_tools {
        TurnToolSurface::NoTools
    } else {
        TurnToolSurface::Full
    };
    let mut inline_spent: u32 = 0;
    let mut segment = String::new();
    if !text.trim().is_empty() {
        segment.push_str(&text);
        if !attachments.is_empty() {
            segment.push_str("\n\n");
        }
    }
    if !attachments.is_empty() {
        segment.push_str("---\n用户附上了以下文件:\n\n");
    }
    for a in &attachments {
        if a.kind == "image" {
            // 暂存复用现有校验链(basename 白名单/symlink 防逃逸/create_new 防覆盖);
            // 标记路径只来自暂存结果,不接受前端直给路径(设计 §11)。
            let relative = stage_file_in_workspace(&a.path, &a.basename, workspace, attachment_dir)
                .ok_or_else(|| {
                    format!(
                        "图片 {} 暂存到 workspace 失败,无法原生发送。请重新选择图片。",
                        a.basename
                    )
                })?;
            let abs = workspace.join(&relative);
            segment.push_str(&format!(
                "### {} (image, {} bytes)\n",
                a.basename, a.byte_size
            ));
            // 官方标记:底座构建消息时按行解析并展开为 ImageUrl 块。
            segment.push_str(&format!("[Attached image: {}]\n\n", abs.display()));
            continue;
        }
        push_text_attachment_section(
            &mut segment,
            a,
            workspace,
            attachment_dir,
            // In the native branch, images/files are staged to the execution root; the staging root matches the engine cwd, with relative references.
            false,
            tool_surface,
            &mut inline_spent,
        );
    }
    if !attachments.is_empty() {
        segment.push_str("---\n");
    }
    Ok(segment)
}

#[cfg(test)]
mod read_only_prompt_tests {
    use super::{
        build_message_with_attachments, build_read_only_message_with_attachments,
        build_tool_free_message_with_attachments,
    };
    use crate::features::files::file_ingest::IngestResult;

    fn attachment(markdown: String, token_estimate: u32) -> IngestResult {
        IngestResult {
            kind: "xlsx".into(),
            basename: "report.xlsx".into(),
            path: "attachments/report.xlsx".into(),
            markdown: Some(markdown),
            token_estimate,
            byte_size: 128,
            warning: None,
            extraction_incomplete: false,
        }
    }

    #[test]
    fn inline_evaluation_attachment_never_advertises_mutating_tools() {
        let workspace = tempfile::tempdir().unwrap();
        let prompt = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![attachment("A | B\n1 | 2".into(), 10)],
            workspace.path(),
            true,
        );

        assert!(prompt.contains("当前会话只有只读工具"));
        assert!(prompt.contains("`read` 或 `file_search`"));
        assert!(!prompt.contains("`write`"));
        assert!(!prompt.contains("bash(command="));
    }

    #[test]
    fn large_evaluation_attachment_only_advertises_paged_reads() {
        let workspace = tempfile::tempdir().unwrap();
        let prompt = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![attachment("row\n".repeat(20_000), 50_000)],
            workspace.path(),
            true,
        );

        assert!(prompt.contains("read(path=..., offset=..., limit=...)"));
        assert!(prompt.contains("不要请求 bash、代码执行、write 或 edit"));
        assert!(!prompt.contains("bash(command="));
        assert!(!prompt.contains("`write`"));
    }

    #[test]
    fn degraded_large_attachment_labels_the_staged_diagnostics() {
        // 复审 P2：预算耗尽时，抽取只剩诊断/残留的超限附件仍会走落盘段。
        // 落盘路径不得顶着「完整内容」标签（小模型会把诊断文本当全量数据
        // 作答），且两工具形态都不得保留数据集分析引导；抽取警告仍附段尾。
        let workspace = tempfile::tempdir().unwrap();
        let mut degraded = attachment("抽取诊断:所有工作表的值读取失败\n".repeat(200), 50_000);
        degraded.warning = Some("spreadsheet extraction failed; only diagnostics retained".into());
        degraded.extraction_incomplete = true;
        let read_only = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![degraded.clone()],
            workspace.path(),
            true,
        );
        assert!(!read_only.contains("完整内容已是纯文本"));
        assert!(read_only.contains("不是文件完整内容"));
        assert!(read_only.contains("不得当作数据集使用"));
        assert!(read_only.contains("spreadsheet extraction failed"));
        assert!(read_only.contains("不要请求 bash、代码执行、write 或 edit"));
        assert!(!read_only.contains("bash(command="));

        let with_tools =
            build_message_with_attachments("inspect".into(), vec![degraded], workspace.path());
        assert!(with_tools.contains("不是文件完整内容"));
        assert!(with_tools.contains("不得当作数据集使用"));
        assert!(!with_tools.contains("bash(command="));
        assert!(
            !with_tools.contains("write"),
            "degraded large attachment must not suggest the write tool:\n{with_tools}"
        );
        assert!(read_only.contains("read(path=..., offset=..., limit=...)"));
        assert!(with_tools.contains("read(path=..., offset=..., limit=...)"));

        // 健康超限附件不受影响：落盘路径仍是完整内容标签 + 数据集分析引导。
        let healthy = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![attachment("row\n".repeat(20_000), 50_000)],
            workspace.path(),
            true,
        );
        assert!(healthy.contains("完整内容已是纯文本"));
        assert!(healthy.contains("read(path=..., offset=..., limit=...)"));
    }

    #[test]
    fn benign_warning_keeps_complete_content_copy_and_read_only_directive() {
        let workspace = tempfile::tempdir().unwrap();
        let mut benign = attachment("A | B\n1 | 2".into(), 10);
        benign.warning = Some("检测到 UTF-16 LE 编码,已转换为 UTF-8".into());
        let read_only = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![benign],
            workspace.path(),
            true,
        );
        assert!(read_only.contains("以下代码块是文件完整内容"));
        assert!(!read_only.contains("不是该文件的完整内容"));
        assert!(read_only.contains("当前会话只有只读工具"));
        assert!(read_only.contains("重新读取。**\n当前会话只有只读工具"));
        assert!(read_only.contains("UTF-16"));
        let fence_end = read_only.rfind("```").expect("closing fence present");
        let warning_pos = read_only.find("UTF-16").expect("warning present");
        assert!(
            warning_pos > fence_end,
            "良性警告必须在代码块闭合围栏之后:\n{read_only}"
        );

        let with_tools = build_message_with_attachments(
            "inspect".into(),
            vec![benign_with_warning()],
            workspace.path(),
        );
        let with_tools_fence_end = with_tools.rfind("```").expect("closing fence present");
        let with_tools_warning_pos = with_tools.find("UTF-16").expect("warning present");
        assert!(with_tools.contains("以下代码块是文件完整内容"));
        assert!(with_tools_warning_pos > with_tools_fence_end);
    }

    fn benign_with_warning() -> IngestResult {
        let mut benign = attachment("A | B\n1 | 2".into(), 10);
        benign.warning = Some("检测到 UTF-16 LE 编码,已转换为 UTF-8".into());
        benign
    }

    /// The round-33 review P2 file: a 12,800-char single ASCII line saved as
    /// UTF-16LE with BOM. `estimate_tokens` (chars / 1.6) puts the body at
    /// exactly 8,000 tokens and the 27-char conversion warning adds 7
    /// (`chars / 4`), so `attachment_token_budget` moves the attachment from
    /// 8,000 to 8,007 — over `ATTACH_INLINE_MAX_TOKENS` — and the single
    /// line exceeds the whole preview budget.
    fn oversized_single_line_with_utf16_warning() -> IngestResult {
        let mut a = attachment("x".repeat(12_800), 8_000);
        a.kind = "text".into();
        a.basename = "big_utf16.txt".into();
        a.path = "/original/big_utf16.txt".into();
        a.byte_size = 25_602;
        a.warning = Some("检测到 UTF-16 LE 编码,已转换为 UTF-8".into());
        a
    }

    #[test]
    fn preview_budget_takes_a_bounded_prefix_of_an_oversized_first_line() {
        // The old loop dropped the first line whole when it exceeded the
        // char cap, so a single-line file previewed as nothing at all.
        let line = "x".repeat(12_800);
        let (preview, total_lines) = super::attachment_preview(&line);
        assert_eq!(total_lines, 1);
        assert!(!preview.trim().is_empty(), "the preview must not be empty");
        let preview_chars = preview.trim_end_matches('\n').chars().count();
        assert!(
            preview_chars <= super::ATTACH_PREVIEW_MAX_CHARS,
            "the prefix must respect the char cap: {preview_chars}"
        );
        assert!(
            preview.starts_with("xxxx"),
            "the prefix must carry the line's opening content: {}",
            preview.chars().take(10).collect::<String>()
        );
        assert!(
            preview.ends_with('\n'),
            "a clipped single-line preview must end with a newline before the closing fence: {preview:?}"
        );

        // Multi-line previews keep line granularity for lines that fit whole;
        // a later line that would overflow the cap contributes only the
        // remaining prefix (bounded either way) and terminates with a newline.
        let multi = format!(
            "{}\n{}\n{}",
            "a".repeat(1_000),
            "b".repeat(1_000),
            "c".repeat(2_000)
        );
        let (preview, total_lines) = super::attachment_preview(&multi);
        assert_eq!(total_lines, 3);
        assert!(
            preview.ends_with('\n'),
            "a clipped multi-line preview must end with a newline before the closing fence: {preview:?}"
        );
        let kept: Vec<&str> = preview.lines().collect();
        assert_eq!(
            kept,
            vec!["a".repeat(1_000).as_str(), "b".repeat(499).as_str()],
            "the second line takes only the remaining char budget"
        );
    }

    #[test]
    fn tool_free_turn_large_attachment_previews_prefix_without_tool_commands() {
        // Round-33 review P2: the scheduled-task creation-guide turn sends
        // `restrictTools: true` (bridge.js) → the engine's tool table is
        // empty for that turn. The large-attachment section used to give
        // the turn an EMPTY preview (single 12,800-char line over the whole
        // preview budget) plus a staged path it cannot open and `read`/
        // `bash` commands it cannot call — zero attachment text. The turn
        // must receive a bounded preview and capability-honest guidance.
        let workspace = tempfile::tempdir().unwrap();
        let prompt = build_tool_free_message_with_attachments(
            "创建定时任务".into(),
            vec![oversized_single_line_with_utf16_warning()],
            workspace.path(),
        );

        // The warning pushed the budget to 8,007: the large section ran.
        assert!(prompt.contains("此文件约 ~8000 tokens"), "{prompt}");
        assert!(prompt.contains("完整内容**没有**嵌入本消息"), "{prompt}");
        // The preview carries the line's opening content now, terminated by a
        // newline so the closing Markdown fence sits on its own line.
        let preview_start = prompt
            .find("预览(仅开头部分):\n```\n")
            .expect("preview block present")
            + "预览(仅开头部分):\n```\n".len();
        let preview_end = prompt[preview_start..]
            .find("```")
            .expect("preview closing fence");
        let preview = &prompt[preview_start..preview_start + preview_end];
        assert!(
            !preview.trim().is_empty(),
            "the tool-free turn must receive attachment text: {prompt}"
        );
        assert!(
            preview.ends_with('\n'),
            "clipped preview line must be terminated before the closing fence: {preview:?}"
        );
        assert!(
            prompt[preview_start..].contains("\n```\n"),
            "closing Markdown fence must sit on its own line:\n{prompt}"
        );
        assert!(
            preview.trim_end_matches('\n').chars().all(|c| c == 'x'),
            "{preview}"
        );
        assert!(
            preview.trim_end_matches('\n').chars().count() <= 1_500,
            "the preview prefix respects the char cap: {}",
            preview.trim_end_matches('\n').chars().count()
        );
        // No tool command may be suggested to a zero-tool turn.
        assert!(
            !prompt.contains("read(path="),
            "a tool-free turn cannot call read:\n{prompt}"
        );
        assert!(
            !prompt.contains("bash(command="),
            "a tool-free turn cannot call bash:\n{prompt}"
        );
        assert!(
            !prompt.contains("file_search"),
            "a tool-free turn cannot call file_search:\n{prompt}"
        );
        assert!(prompt.contains("本轮没有任何工具"), "{prompt}");
        assert!(prompt.contains("无法读取落盘副本"), "{prompt}");
        assert!(prompt.contains("拆分文件后重新上传"), "{prompt}");
        // The staged copy is still written for later tool-enabled turns.
        let staged = std::fs::read_dir(workspace.path().join("attachments"))
            .expect("staged directory exists")
            .count();
        assert_eq!(staged, 1, "the UTF-8 staged copy stays available: {prompt}");
    }

    #[test]
    fn tool_free_turn_empty_preview_gets_actionable_size_refusal() {
        // When nothing usable reaches the turn (no preview text, staged path
        // unreadable for a zero-tool turn), the section must refuse the
        // attachment with concrete next steps instead of pretending the path
        // or an empty preview helps.
        let workspace = tempfile::tempdir().unwrap();
        let mut a = attachment(String::new(), 9_000);
        a.kind = "text".into();
        a.basename = "empty_body.txt".into();
        a.path = "/original/empty_body.txt".into();
        let prompt = build_tool_free_message_with_attachments(
            "创建定时任务".into(),
            vec![a],
            workspace.path(),
        );
        assert!(prompt.contains("无法读取落盘副本"), "{prompt}");
        assert!(prompt.contains("拆分文件后重新上传"), "{prompt}");
        assert!(prompt.contains("不要凭空臆测文件内容"), "{prompt}");
        assert!(
            !prompt.contains("read(path="),
            "a tool-free turn cannot call read:\n{prompt}"
        );
        assert!(
            !prompt.contains("完整内容已是纯文本"),
            "an unreadable attachment must not claim full-content delivery:\n{prompt}"
        );
    }

    #[test]
    fn tool_free_turn_small_attachment_still_inlines_with_no_tool_directive() {
        // Inline content needs no tools; the zero-tool turn keeps the
        // full-content block, and the appended directive must reflect the
        // actual (empty) tool surface, not the read-only wording.
        let workspace = tempfile::tempdir().unwrap();
        let prompt = build_tool_free_message_with_attachments(
            "创建定时任务".into(),
            vec![attachment("A | B\n1 | 2".into(), 10)],
            workspace.path(),
        );
        assert!(prompt.contains("以下代码块是文件完整内容"), "{prompt}");
        assert!(prompt.contains("本轮没有任何工具可用"), "{prompt}");
        assert!(
            !prompt.contains("当前会话只有只读工具"),
            "the read-only directive misstates a zero-tool turn:\n{prompt}"
        );
        assert!(!prompt.contains("bash(command="), "{prompt}");
    }

    #[test]
    fn large_benign_warning_uses_complete_path_guidance_in_both_tool_modes() {
        let workspace = tempfile::tempdir().unwrap();
        let mut benign = attachment("row\n".repeat(20_000), 50_000);
        benign.warning = Some("检测到 UTF-16 LE 编码,已转换为 UTF-8".into());
        benign.extraction_incomplete = false;

        let read_only = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![benign.clone()],
            workspace.path(),
            true,
        );
        assert!(read_only.contains("完整内容已是纯文本"), "{read_only}");
        assert!(!read_only.contains("不是文件完整内容"), "{read_only}");
        assert!(!read_only.contains("抽取出现问题"), "{read_only}");
        assert!(read_only.contains("当前会话只有只读工具"), "{read_only}");
        assert!(!read_only.contains("bash(command="), "{read_only}");
        let read_only_staged = read_only.find("完整内容已是纯文本").unwrap();
        let read_only_warning = read_only.rfind("UTF-16").expect("warning present");
        assert!(read_only_warning > read_only_staged);

        let mut benign_text = benign.clone();
        benign_text.kind = "text".into();
        benign_text.basename = "big_gbk.txt".into();
        benign_text.path = "/original/big_gbk.txt".into();
        let read_only_text = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![benign_text.clone()],
            workspace.path(),
            true,
        );
        let check_staged_utf8 = |note_line: &str| {
            let rel = note_line
                .split('`')
                .nth(1)
                .expect("staged note carries backticked path");
            assert!(
                rel.starts_with("attachments/big_gbk") && rel.ends_with(".txt"),
                "{rel}"
            );
            assert!(!rel.contains("original"), "{rel}");
            let bytes =
                std::fs::read(workspace.path().join(rel)).expect("staged UTF-8 file exists");
            assert_eq!(std::str::from_utf8(&bytes).unwrap(), "row\n".repeat(20_000));
        };
        let note_line = read_only_text
            .lines()
            .find(|line| line.contains("完整内容已是纯文本"))
            .expect("benign text keeps clean large-path note");
        check_staged_utf8(note_line);
        let with_tools_text =
            build_message_with_attachments("inspect".into(), vec![benign_text], workspace.path());
        let note_line_tools = with_tools_text
            .lines()
            .find(|line| line.contains("完整内容已是纯文本"))
            .expect("tools mode keeps clean large-path note");
        check_staged_utf8(note_line_tools);
        assert!(
            with_tools_text.contains("awk 或 python"),
            "{with_tools_text}"
        );

        let with_tools =
            build_message_with_attachments("inspect".into(), vec![benign], workspace.path());
        assert!(with_tools.contains("完整内容已是纯文本"), "{with_tools}");
        assert!(!with_tools.contains("不是文件完整内容"), "{with_tools}");
        assert!(!with_tools.contains("抽取出现问题"), "{with_tools}");
        assert!(with_tools.contains("bash(command="), "{with_tools}");
        assert!(with_tools.contains("read(path=..., offset=..., limit=...)"));
        assert!(!with_tools.contains("当前会话只有只读工具"), "{with_tools}");
        let with_tools_staged = with_tools.find("完整内容已是纯文本").unwrap();
        let with_tools_warning = with_tools.rfind("UTF-16").expect("warning present");
        assert!(with_tools_warning > with_tools_staged);
    }

    #[test]
    fn incomplete_without_warning_keeps_degraded_copy_and_read_only_rules() {
        let workspace = tempfile::tempdir().unwrap();
        let mut degraded = attachment("partial diagnostics".into(), 10);
        degraded.extraction_incomplete = true;
        degraded.warning = None;

        let inline_read_only = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![degraded.clone()],
            workspace.path(),
            true,
        );
        assert!(inline_read_only.contains("不是该文件的完整内容"));
        assert!(inline_read_only.contains("当前会话只有只读工具"));
        assert!(!inline_read_only.contains("⚠️"), "{inline_read_only}");
        assert!(
            !inline_read_only.contains("不需要再调"),
            "{inline_read_only}"
        );
        assert!(!inline_read_only.contains("write` 以相对路径"));

        let inline_with_tools = build_message_with_attachments(
            "inspect".into(),
            vec![degraded.clone()],
            workspace.path(),
        );
        assert!(inline_with_tools.contains("不是该文件的完整内容"));
        assert!(!inline_with_tools.contains("⚠️"));
        assert!(!inline_with_tools.contains("当前会话只有只读工具"));

        let mut large_text = attachment("line\n".repeat(20_000), 50_000);
        large_text.kind = "text".into();
        large_text.basename = "big.txt".into();
        large_text.path = workspace
            .path()
            .join("big.txt")
            .to_string_lossy()
            .into_owned();
        large_text.extraction_incomplete = true;
        large_text.warning = None;

        let large_read_only = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![large_text.clone()],
            workspace.path(),
            true,
        );
        assert!(
            large_read_only.contains("不是文件完整内容"),
            "{large_read_only}"
        );
        assert!(!large_read_only.contains("完整内容已是纯文本"));
        assert!(large_read_only.contains("当前会话只有只读工具"));
        // The only ⚠️ is the over-limit section's inherent not-embedded note;
        // no extra extraction warning can be attached.
        assert_eq!(large_read_only.matches("⚠️").count(), 1);

        let large_with_tools =
            build_message_with_attachments("inspect".into(), vec![large_text], workspace.path());
        assert!(large_with_tools.contains("不是文件完整内容"));
        assert!(!large_with_tools.contains("当前会话只有只读工具"));
        assert_eq!(large_with_tools.matches("⚠️").count(), 1);
    }

    #[test]
    fn degraded_inline_attachment_keeps_read_only_directive() {
        let workspace = tempfile::tempdir().unwrap();
        let mut degraded = attachment("diagnostics".into(), 10);
        degraded.warning = Some("部分工作表的值读取失败".into());
        degraded.extraction_incomplete = true;
        let prompt = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![degraded],
            workspace.path(),
            true,
        );
        assert!(prompt.contains("不是该文件的完整内容"));
        assert!(prompt.contains("当前会话只有只读工具"));
        assert!(!prompt.contains("write` 以相对路径"));
        assert!(prompt.contains("部分工作表的值读取失败"), "{prompt}");
        assert_eq!(prompt.matches("⚠️").count(), 1, "{prompt}");
    }

    #[test]
    fn warning_tokens_count_toward_attachment_budgets() {
        let workspace = tempfile::tempdir().unwrap();
        let warned = |basename: &str| {
            let mut a = attachment("row\nrow\n".into(), 5_000);
            a.basename = basename.into();
            a.warning = Some("w".repeat(2_800)); // 700 tokens at chars / 4
            a
        };
        // Without warning accounting 3 * 5,000 = 15,000 fits the 16,000 total;
        // with the warning cost (5,700 each) the third becomes a large one.
        let prompt = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![warned("a.xlsx"), warned("b.xlsx"), warned("c.xlsx")],
            workspace.path(),
            true,
        );
        assert_eq!(
            prompt.matches("以下代码块是文件完整内容").count(),
            2,
            "{prompt}"
        );
        assert!(prompt.contains("过大"), "{prompt}");
        assert!(prompt.contains("attachments/c.csv"), "{prompt}");

        // A body under the per-file cap becomes a large attachment once its
        // warning cost pushes the effective total over ATTACH_INLINE_MAX_TOKENS.
        let mut per_file = attachment("x".into(), 7_900);
        per_file.warning = Some("w".repeat(1_000)); // 250 tokens
        let large = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![per_file],
            workspace.path(),
            true,
        );
        assert!(large.contains("过大"), "{large}");
        assert!(!large.contains("以下代码块是文件完整内容"), "{large}");

        let clean = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![attachment("x".into(), 7_900)],
            workspace.path(),
            true,
        );
        assert!(clean.contains("以下代码块是文件完整内容"), "{clean}");
    }

    #[test]
    fn offline_policy_image_discloses_unavailability_instead_of_commanding_image_analyze() {
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("attachments")).unwrap();
        let staged = workspace.path().join("attachments/photo.png");
        std::fs::write(&staged, b"png").unwrap();
        let img = IngestResult {
            kind: "image".into(),
            basename: "photo.png".into(),
            path: staged.to_string_lossy().into_owned(),
            markdown: None,
            token_estimate: 0,
            byte_size: 64,
            warning: None,
            extraction_incomplete: false,
        };
        let without_tools = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![img.clone()],
            workspace.path(),
            false,
        );
        assert!(without_tools.contains("image_analyze` 不可用"));
        assert!(!without_tools.contains("必须先**调用"));
        // 不依赖加粗标记的否定钉：文案改写去掉 `**` 后，命令模板不得随披露一起
        // 悄悄回来。
        assert!(!without_tools.contains("image_analyze(image_path="));
        let with_tools = build_read_only_message_with_attachments(
            "inspect".into(),
            vec![img],
            workspace.path(),
            true,
        );
        assert!(with_tools.contains("**必须先**调用"));
        assert!(with_tools.contains("image_analyze(image_path="));
    }

    #[test]
    fn tool_free_turn_mixed_image_and_text_disclose_unavailable_tools() {
        // Round-39 review P2: the fallback image path enabled the
        // image-tool hard rule unconditionally, so a zero-tool turn
        // (scheduled-task creation guide, `restrictTools: true`) with a
        // PNG + text mix was told to call `image_analyze` — a tool the
        // bridge's empty allowlist does not offer this turn. The image
        // guidance must carry the actual turn capability: disclose the
        // unavailability instead of commanding the call, while the text
        // section keeps its zero-tool wording.
        let workspace = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(workspace.path().join("attachments")).unwrap();
        let staged = workspace.path().join("attachments/photo.png");
        std::fs::write(&staged, b"png").unwrap();
        let img = IngestResult {
            kind: "image".into(),
            basename: "photo.png".into(),
            path: staged.to_string_lossy().into_owned(),
            markdown: None,
            token_estimate: 0,
            byte_size: 64,
            warning: None,
            extraction_incomplete: false,
        };
        let prompt = build_tool_free_message_with_attachments(
            "创建定时任务".into(),
            vec![img.clone(), attachment("A | B\n1 | 2".into(), 10)],
            workspace.path(),
        );
        assert!(
            prompt.contains("image_analyze` 不可用"),
            "the image section must disclose the unavailable tool:\n{prompt}"
        );
        assert!(
            !prompt.contains("必须先**调用") && !prompt.contains("必须先调用"),
            "a zero-tool turn must not be commanded to call image_analyze:\n{prompt}"
        );
        assert!(!prompt.contains("image_analyze(image_path="), "{prompt}");
        assert!(
            prompt.contains("本轮没有任何工具可用"),
            "the text section keeps the zero-tool directive:\n{prompt}"
        );

        // Control: the same mix on an ordinary tool-enabled turn still
        // commands the image_analyze call.
        let with_tools = build_message_with_attachments(
            "创建定时任务".into(),
            vec![img, attachment("A | B\n1 | 2".into(), 10)],
            workspace.path(),
        );
        assert!(with_tools.contains("**必须先**调用"), "{with_tools}");
        assert!(
            with_tools.contains("image_analyze(image_path="),
            "{with_tools}"
        );
    }
}

#[cfg(test)]
mod staged_copy_limit_tests {
    use super::{copy_bounded, stage_file_in_workspace, stage_file_in_workspace_with_copier};

    /// The cap the assertions below exercise. It is injected instead of using
    /// the real `MAX_FILE_BYTES`: the copy streams every byte of the source
    /// into the destination, so pinning a `take()` at the real 50 MiB cap cost
    /// tens of megabytes of disk I/O per `cargo test` run to prove a bound
    /// that is the same comparison at 8 bytes. `copy_bounded`'s own staging
    /// tests in `product_runtime::agentic_task` use the same 8-byte trick.
    const TEST_LIMIT: u64 = 8;

    /// TOCTOU regression: `validate_attachments` / ingest check
    /// `metadata.len()` first, then the staging helper copies. A source that
    /// is swapped or grown between those two steps must not let over-limit
    /// content through — the copy path enforces the cap itself, and the
    /// partially written destination is removed.
    #[test]
    fn staged_copy_rejects_a_source_swapped_over_the_limit() {
        let source_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("swap.png");
        std::fs::write(&source, b"x").unwrap();

        // Same-user swap between the metadata check and the copy.
        std::fs::write(&source, vec![b'x'; TEST_LIMIT as usize + 1]).unwrap();

        let staged = stage_file_in_workspace_with_copier(
            source.to_str().unwrap(),
            "swap.png",
            workspace.path(),
            "attachments",
            |source, destination| copy_bounded(source, destination, TEST_LIMIT),
        );

        assert_eq!(staged, None);
        assert!(!workspace.path().join("attachments/swap.png").exists());
    }

    #[test]
    fn staged_copy_accepts_a_source_exactly_at_the_limit() {
        let source_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("max.png");
        let contents = vec![b'x'; TEST_LIMIT as usize];
        std::fs::write(&source, &contents).unwrap();

        let staged = stage_file_in_workspace_with_copier(
            source.to_str().unwrap(),
            "max.png",
            workspace.path(),
            "attachments",
            |source, destination| copy_bounded(source, destination, TEST_LIMIT),
        )
        .unwrap();

        assert_eq!(staged, "attachments/max.png");
        assert_eq!(
            std::fs::read(workspace.path().join(&staged)).unwrap(),
            contents,
            "a source exactly at the cap stages byte for byte"
        );
    }

    /// The over-check itself: `take(max + 1)` means the destination has one
    /// byte more than the cap when the copier refuses, which is exactly how
    /// "at the cap" is told apart from "over it". The staging helper is what
    /// deletes that partial file (asserted above); the copier only reports.
    #[test]
    fn capped_copier_errors_one_byte_past_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let source_path = dir.path().join("over.bin");
        let destination_path = dir.path().join("over.staged");
        std::fs::write(&source_path, vec![b'x'; TEST_LIMIT as usize + 4]).unwrap();
        let mut source = std::fs::File::open(&source_path).unwrap();
        let mut destination = std::fs::File::create(&destination_path).unwrap();

        let error = copy_bounded(&mut source, &mut destination, TEST_LIMIT).unwrap_err();

        assert_eq!(error.kind(), std::io::ErrorKind::Other);
        assert!(
            error.to_string().contains("per-file cap"),
            "the copier must name the cap: {error}"
        );
        assert_eq!(
            std::fs::metadata(&destination_path).unwrap().len(),
            TEST_LIMIT + 1
        );
    }

    /// The production wiring: `stage_file_in_workspace` passes the real
    /// `MAX_FILE_BYTES`, so an ordinary attachment stages through the bounded
    /// copier untouched. Kept cheap on purpose — the bound's behaviour is
    /// pinned above; what this adds is that the default path has a copier at
    /// all and that its cap is not so low it rejects real files.
    #[test]
    fn the_default_staging_copier_passes_an_ordinary_attachment_through() {
        let source_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("note.md");
        std::fs::write(&source, b"# ordinary attachment\n").unwrap();

        let staged = stage_file_in_workspace(
            source.to_str().unwrap(),
            "note.md",
            workspace.path(),
            "attachments",
        )
        .expect("an ordinary attachment stages through the default bounded copier");

        assert_eq!(staged, "attachments/note.md");
        assert_eq!(
            std::fs::read(workspace.path().join(&staged)).unwrap(),
            b"# ordinary attachment\n"
        );
    }

    /// The default path must keep its behavioral pin, not just the injected
    /// one: the over-cap tests above drive `TEST_LIMIT = 8` through
    /// `stage_file_in_workspace_with_copier`, which a refactor that unbound
    /// the DEFAULT closure (or dropped the copier call) would survive with a
    /// green suite. A sparse file one byte over the real `MAX_FILE_BYTES`
    /// pins the production wiring through `stage_file_in_workspace` itself.
    #[test]
    fn the_default_staging_copier_rejects_over_the_real_cap() {
        let source_dir = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let source = source_dir.path().join("huge.bin");
        let file = std::fs::File::create(&source).unwrap();
        file.set_len((crate::features::files::file_ingest::MAX_FILE_BYTES as u64) + 1)
            .unwrap();
        drop(file);

        let staged = stage_file_in_workspace(
            source.to_str().unwrap(),
            "huge.bin",
            workspace.path(),
            "attachments",
        );
        assert!(
            staged.is_none(),
            "an over-cap source must be rejected by the DEFAULT wiring: {staged:?}"
        );
        assert!(
            !workspace.path().join("attachments/huge.bin").exists(),
            "a rejected staging must not leave the target behind"
        );
    }
}
