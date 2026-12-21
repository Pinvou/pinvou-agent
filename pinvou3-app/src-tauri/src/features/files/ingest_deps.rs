//! 系统工具探测、依赖体检与外部命令构建。
//!
//! 把各 ingest 子模块共用的「系统工具是否存在」「体检项」与「拼装 poppler /
//! pandoc / tesseract / 7z / libreoffice 命令」集中在此，供 [`super`] facade
//! 与各格式子模块复用。命令路径与平台策略全部委托 [`crate::platform`]。
//!
//! [`super`]: super

use std::io::Read as _;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use serde::Serialize;

/// 各 ingest 子模块需要的系统工具探测结果（启动时缓存一次）。
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(super) struct SystemTools {
    pub pandoc: bool,
    pub pdftotext: bool,
    /// LibreOffice headless —— 用来转 .doc / .ppt / .xls 等旧 office 格式。
    pub libreoffice: bool,
    /// tesseract OCR —— 图片文字识别 + 扫描件 PDF 兜底。
    pub tesseract: bool,
    /// pdftoppm（poppler-utils）—— 把扫描件 PDF 逐页转图再喂给 tesseract。
    pub pdftoppm: bool,
    /// 7z —— 解 zip/7z/rar 等压缩包；Windows 优先使用内置 7-Zip。
    pub sevenzip: bool,
    /// Python —— 解析 .eml 邮件（标准库 email 模块，无额外依赖）。
    pub python: bool,
    /// msgconvert（libemail-outlook-message-perl）—— Linux .msg → .eml；Windows 走 Rust 原生解析。
    pub msgconvert: bool,
}

static SYSTEM_TOOLS: OnceLock<SystemTools> = OnceLock::new();

/// 启动时（或第一次 ingest 时）检测一次系统工具。
pub(super) fn system_tools() -> SystemTools {
    *SYSTEM_TOOLS.get_or_init(|| SystemTools {
        pandoc: crate::platform::os::pandoc_tool_exists(),
        pdftotext: crate::platform::os::pdf_tool_exists("pdftotext"),
        libreoffice: crate::platform::os::command_exists("soffice")
            || crate::platform::os::command_exists("libreoffice"),
        tesseract: crate::platform::os::ocr_tool_exists(),
        pdftoppm: crate::platform::os::pdf_tool_exists("pdftoppm"),
        sevenzip: crate::platform::os::archive_tool_exists(),
        python: crate::platform::os::command_exists(&crate::platform::paths::python_command()),
        msgconvert: !crate::platform::os::msg_converter_required()
            || crate::platform::os::command_exists("msgconvert"),
    })
}

/// 设置页「依赖体检」一项：一类文件解析能力 + 它所需系统工具是否齐全 + 缺失时的 apt 包。
/// `apt` 是空格分隔的包名串，可直接拼进 `sudo apt install <apt>`。能力名走前端 i18n（按 key 映射）。
/// `hint` 为缺省时给用户的手动安装指引（如 macOS 邮件依赖无 Homebrew formula），
/// 前端优先于 `apt` 显示；`skip_serializing_if` 保证老前端无感知。
#[derive(Debug, Clone, Serialize)]
pub struct DependencyCheckItem {
    pub key: String,
    pub installed: bool,
    pub apt: String,
    pub install_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// 一键安装进度的实时事件载荷。平台适配器经纯 Rust 回调上报,
/// 本域层包成此结构后 `app.emit("deps:install_progress", …)`。
#[derive(Clone, Serialize)]
pub(super) struct DepInstallProgress {
    pub package: String,
    pub current: usize,
    pub total: usize,
    pub detail: Option<String>,
}

/// 体检各项可选依赖的安装状态。**实时检测（不走 `system_tools` 的 OnceLock 缓存）**——
/// 用户照提示装完依赖后重新体检要能立刻反映，不能被首次缓存钉死。命名/分组与
/// `ingest` 内各格式分支的 warning 文案同源，缺啥装啥一致。
pub fn check_dependencies() -> Vec<DependencyCheckItem> {
    let item = |key: &str, installed: bool, apt: &str| DependencyCheckItem {
        key: key.into(),
        installed,
        apt: apt.into(),
        install_action: None,
        hint: None,
    };
    let libreoffice = crate::platform::os::command_exists("soffice")
        || crate::platform::os::command_exists("libreoffice");
    let mut items = Vec::new();
    if crate::platform::os::show_pdf_dependency_check() {
        items.push(item(
            "pdf",
            crate::platform::os::pdf_tool_exists("pdftotext"),
            crate::platform::os::pdf_dependency_packages(),
        ));
    }
    if crate::platform::os::show_pandoc_dependency_check() {
        items.push(item(
            "office_modern",
            crate::platform::os::pandoc_tool_exists(),
            crate::platform::os::pandoc_dependency_packages(),
        ));
    }
    items.push(item(
        "voice_asr",
        crate::features::voice::asr_tool_exists(),
        crate::features::voice::asr_dependency_packages(),
    ));
    items.push(item("office_legacy", libreoffice, "libreoffice"));
    if crate::platform::os::show_ocr_dependency_check() {
        items.push(item(
            "ocr",
            crate::platform::os::ocr_tool_exists()
                && crate::platform::os::pdf_tool_exists("pdftoppm"),
            crate::platform::os::ocr_dependency_packages(),
        ));
    }
    if crate::platform::os::show_archive_dependency_check() {
        items.push(item(
            "archive",
            crate::platform::os::archive_tool_exists(),
            crate::platform::os::archive_dependency_packages(),
        ));
    }
    // 邮件依赖(msgconvert)来自 Perl 模块 Email::Outlook::Message,无 Homebrew formula,
    // 无法一键安装。给出手动安装指引(hint),前端优先于 apt 显示,让用户知道怎么装;
    // email_dependency_packages() 仍返回空串,确保不参与一键安装。
    let email_hint = crate::platform::os::email_manual_hint().map(str::to_string);
    items.push(DependencyCheckItem {
        key: "email".into(),
        installed: crate::platform::os::email_tool_exists(),
        apt: crate::platform::os::email_dependency_packages().into(),
        install_action: None,
        hint: email_hint,
    });
    items
}

// ============== 外部命令构建（各 ingest 子模块共用）==============

pub(super) fn pdf_tool_command(command: &str) -> Command {
    crate::platform::process::HiddenCommand::new(crate::platform::os::pdf_tool_path(command))
}

/// 抽取产物落盘后的读回上限。整本文档走 stdout 曾受平台层 4 MiB 捕获上限
/// 约束，几千页的合法文档会被误杀；改落盘后读回侧独立限量，放宽到 32 MiB
/// （仍挡住解压炸弹类输入把读回变成无界内存）。
pub(super) const EXTRACTED_TEXT_READ_CAP: u64 = 32 * 1024 * 1024;

/// 从抽取产物文件限量读回文本：超过 [`EXTRACTED_TEXT_READ_CAP`] 报错。
pub(super) fn read_capped_text(path: &Path) -> Result<String, String> {
    // 报人类可读的 MB 数而非原始字节数（33554432 这类数字对用户无意义）；
    // 该消息作为 ingest warning 原样进入附件芯片提示。
    read_capped_text_with(path, |cap| {
        format!("抽取文本超过 {} MB 读回上限", cap / 1024 / 1024)
    })
}

/// 同 [`read_capped_text`]，但由调用方决定超限错误文案，便于预览通道给
/// 大小超限错误打上稳定的分类标记。
pub(super) fn read_capped_text_with(
    path: &Path,
    too_large: impl FnOnce(u64) -> String,
) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|e| format!("读取抽取产物失败: {e}"))?;
    let mut buffer = Vec::new();
    file.take(EXTRACTED_TEXT_READ_CAP + 1)
        .read_to_end(&mut buffer)
        .map_err(|e| format!("读取抽取产物失败: {e}"))?;
    if buffer.len() as u64 > EXTRACTED_TEXT_READ_CAP {
        return Err(too_large(EXTRACTED_TEXT_READ_CAP));
    }
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// `pdftotext -layout <pdf> <tmpfile>` → 落盘后限量读回，shared by pdf-body
/// extraction and presentation-to-PDF extraction. Kill-backed timeout (60s):
/// corrupt or oddly wrapped input can hang the demuxer. Failure wording keeps
/// the two call sites' historical strings (spawn failure → 「pdftotext 调用
/// 失败」, non-zero exit → 「pdftotext 失败」); the kind/warning IngestResult
/// wrapping stays with the caller.
pub(super) fn pdftotext_extract(pdf: &Path) -> Result<String, String> {
    // 产物落盘再限量读回（原 `-` 走 stdout，整本输出受平台层 4 MiB 捕获上限
    // 约束，大文档会被整树终止误杀）；runaway 进程仍受超时与溢出终止约束。
    let temporary = tempfile::tempdir().map_err(|e| format!("pdftotext 调用失败: {e}"))?;
    let output_path = temporary.path().join("extracted.txt");
    let mut command = pdf_tool_command("pdftotext");
    command.arg("-layout").arg(pdf).arg(&output_path);
    match crate::platform::process::output_with_timeout_and_kill_tree(
        command,
        std::time::Duration::from_secs(60),
    ) {
        Ok(o) if o.status.success() => read_capped_text(&output_path),
        Ok(o) => Err(format!(
            "pdftotext 失败: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        )),
        Err(e) => Err(format!("pdftotext 调用失败: {e}")),
    }
}

pub(super) fn pandoc_tool_command() -> Command {
    crate::platform::process::HiddenCommand::new(crate::platform::os::pandoc_tool_path())
}

pub(super) fn ocr_tool_command() -> Command {
    crate::platform::process::HiddenCommand::new(crate::platform::os::ocr_tool_path())
}

pub(super) fn archive_tool_command() -> Command {
    crate::platform::process::HiddenCommand::new(crate::platform::os::archive_tool_path())
}

pub(super) fn libreoffice_tool_command() -> Command {
    let mut command =
        crate::platform::process::HiddenCommand::new(crate::platform::os::libreoffice_tool_path());
    // macOS: soffice's bundled fontconfig cannot locate its default config
    // prefix (/usr/local/etc/fonts does not exist), so it sees only its
    // bundled Latin fonts and CJK glyphs are dropped wholesale from PDF
    // export. The platform adapter generates a self-contained config and
    // injects it via FONTCONFIG_FILE; other platforms return empty and add
    // no environment.
    command.envs(crate::platform::os::libreoffice_fontconfig_env());
    command
}

pub(super) fn libreoffice_user_installation_arg(profile_dir: &Path) -> Result<String, String> {
    Ok(format!(
        "-env:UserInstallation={}",
        crate::platform::os::file_url_from_path(profile_dir)?
    ))
}

/// Shared LibreOffice headless convert runner: creates a unique temp dir
/// (every call gets its own, avoiding concurrent file-name conflicts), gives
/// the run its own UserInstallation profile (one soffice profile cannot serve
/// concurrent runs — it locks), runs
/// `--headless --convert-to <convert_to> --outdir <dir> <path>`, hands `dir`
/// to `consume` for output discovery/read, then removes the dir.
///
/// `fail_label` preserves each caller's historical exit-failure prefix (the
/// localized LibreOffice failure wording each call site shipped before the
/// unification); the spawn-failure message is shared. Tool availability is
/// NOT checked here — callers keep their own pre-checks (some combine several
/// tools in one message).
pub(super) fn run_libreoffice_convert<T>(
    path: &Path,
    convert_to: &str,
    tmp_prefix: &str,
    fail_label: &str,
    consume: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
    // Temp dir: unique each time, avoiding concurrent file-name conflicts.
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmpdir = std::env::temp_dir().join(format!("{tmp_prefix}-{ts}"));
    std::fs::create_dir_all(&tmpdir).map_err(|e| format!("failed to create temp dir: {e}"))?;

    // soffice cold start or a stale lock can hang; bounded by a 180s kill-tree
    // timeout (same budget as the #532 inline conversion points). The profile
    // argument is built inside the closure so every error path below still
    // reaches the cleanup step instead of leaking the temp dir.
    let result = (|| -> Result<T, String> {
        let profile_arg = libreoffice_user_installation_arg(&tmpdir.join("profile"))?;
        let out = crate::platform::process::output_with_timeout_and_kill_tree(
            {
                let mut command = libreoffice_tool_command();
                command
                    .arg(profile_arg)
                    .arg("--headless")
                    .arg("--convert-to")
                    .arg(convert_to)
                    .arg("--outdir")
                    .arg(&tmpdir)
                    .arg(path);
                command
            },
            std::time::Duration::from_secs(180),
        );
        match out {
            Ok(o) if o.status.success() => consume(&tmpdir),
            Ok(o) => Err(format!(
                "{fail_label}: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )),
            Err(e) => Err(format!("LibreOffice invocation failed: {e}")),
        }
    })();
    let _ = std::fs::remove_dir_all(&tmpdir);
    result
}

pub(super) fn add_ocr_tessdata_arg(command: &mut Command) {
    if let Some(tessdata_dir) = crate::platform::os::ocr_tessdata_dir() {
        command.arg("--tessdata-dir").arg(tessdata_dir);
    }
}

/// 体检卡「一键安装」：委托 OS 调度层安装缺失依赖。
/// Linux 由 OS 层保留包名白名单和 pkexec/apt 行为；其他系统清晰降级。
/// `app` 用于把平台适配器上报的纯 Rust 进度回调转成 Tauri 事件
/// `deps:install_progress`,前端据此实时刷新「正在安装 X (n/总数)…」,
/// 不再全程只有静态「安装中…」(libreoffice cask 长尾尤其像卡死)。
pub async fn install_dependencies(
    app: tauri::AppHandle,
    packages: Vec<String>,
) -> Result<(), String> {
    use tauri::Emitter;
    tokio::task::spawn_blocking(move || {
        // AppHandle 是 Clone+Send,克隆一份进阻塞线程(既有先例 dingtalk.rs
        // spawn_blocking(move || run_connect_flow(&app2)))。
        let app = app.clone();
        let report = move |package: &str, current: usize, total: usize, detail: Option<&str>| {
            let _ = app.emit(
                "deps:install_progress",
                DepInstallProgress {
                    package: package.to_string(),
                    current,
                    total,
                    detail: detail.map(str::to_string),
                },
            );
        };
        crate::features::dependencies::install_dependencies(packages, Some(&report))
    })
    .await
    .map_err(|e| format!("安装任务失败: {e}"))?
}

/// tesseract 的 `-l` 语言参数。pinvou3 面向国内政企，中文是刚需，所以优先
/// `chi_sim+eng`；若没装中文包(`tesseract-ocr-chi-sim`)则降级 `eng`，不报错。
/// 探测一次缓存：跑 `tesseract --list-langs` 看输出里有没有 `chi_sim`。
pub(super) fn ocr_lang_arg() -> String {
    static LANG: OnceLock<String> = OnceLock::new();
    LANG.get_or_init(|| {
        let mut command = ocr_tool_command();
        command.arg("--list-langs");
        add_ocr_tessdata_arg(&mut command);
        // 探测类短命令，30s 兜底（挂死的 tesseract 不得拖死首次 OCR 调用）。
        let listed = crate::platform::process::output_with_timeout_and_kill_tree(
            command,
            std::time::Duration::from_secs(30),
        )
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default();
        if listed.lines().any(|l| l.trim() == "chi_sim") {
            "chi_sim+eng".to_string()
        } else {
            "eng".to_string()
        }
    })
    .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_capped_text_passes_small_files_and_rejects_over_cap() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("text.txt");
        std::fs::write(&path, "抽取文本").unwrap();
        assert_eq!(read_capped_text(&path).unwrap(), "抽取文本");

        std::fs::write(&path, vec![b'a'; (EXTRACTED_TEXT_READ_CAP + 1) as usize]).unwrap();
        let error = read_capped_text(&path).unwrap_err();
        assert!(error.contains("读回上限"), "{error}");
    }

    #[test]
    fn libreoffice_user_installation_uses_encoded_file_url() {
        let arg = libreoffice_user_installation_arg(&std::env::temp_dir().join("profile dir"))
            .expect("file URL");
        assert!(arg.starts_with("-env:UserInstallation=file://"));
        assert!(arg.ends_with("profile%20dir"));
    }

    /// The soffice conversion command must carry the platform font
    /// enumeration environment: macOS injects `FONTCONFIG_FILE` (the repair
    /// channel for a headless fontconfig that cannot locate its default
    /// config prefix), other platforms add nothing. Deleting the injection
    /// silently returns the CJK preview to wholesale glyph loss. The builder
    /// and the assertion baseline are both evaluated inside `with_temp_home`
    /// — the macOS production write path lands in the redirected temp home
    /// and never touches the real `~/.pinvou3`.
    #[test]
    fn libreoffice_command_carries_platform_fontconfig_env() {
        crate::platform::test_support::with_temp_home("files-fontconfig-env-wiring", || {
            let command = libreoffice_tool_command();
            let mut injected: Vec<(String, String)> = command
                .get_envs()
                .filter_map(|(key, value)| {
                    value.map(|value| {
                        (
                            key.to_string_lossy().into_owned(),
                            value.to_string_lossy().into_owned(),
                        )
                    })
                })
                .collect();
            injected.sort();
            let expected = crate::platform::os::libreoffice_fontconfig_env();
            assert_eq!(
                injected, expected,
                "soffice command env must equal the platform adapter's"
            );
        });
    }

    /// End-to-end red/green (needs a local LibreOffice install; skipped on
    /// CI): convert a fodt specifying a Chinese font through the production
    /// command builder to PDF; the embedded fonts must include a CJK family.
    /// Removing the fontconfig injection turns this test red (only the
    /// bundled Latin fonts get embedded, CJK glyphs are lost wholesale).
    #[test]
    #[ignore = "needs libreoffice"]
    fn libreoffice_pdf_export_embeds_cjk_font_for_cjk_text() {
        if !system_tools().libreoffice {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let fodt = dir.path().join("cjk-probe.fodt");
        std::fs::write(
            &fodt,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0" office:version="1.2" office:mimetype="application/vnd.oasis.opendocument.text">
  <office:font-face-decls>
    <style:font-face style:name="PingFang SC" svg:font-family="'PingFang SC'"/>
  </office:font-face-decls>
  <office:automatic-styles>
    <style:style style:name="P1" style:family="paragraph">
      <style:text-properties style:font-name="PingFang SC" fo:font-size="36pt"/>
    </style:style>
  </office:automatic-styles>
  <office:body>
    <office:text>
      <text:p text:style-name="P1">中文渲染回归测试</text:p>
    </office:text>
  </office:body>
</office:document>
"#,
        )
        .unwrap();
        let pdf_bytes =
            run_libreoffice_convert(&fodt, "pdf", "pinvou3-cjk-probe", "转换失败", |tmpdir| {
                let pdf = std::fs::read_dir(tmpdir)
                    .unwrap()
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pdf"))
                    .expect("LibreOffice 未产出 PDF");
                Ok(std::fs::read(pdf).expect("读取 PDF"))
            })
            .expect("soffice 转换应成功");
        // 嵌入字体的 BaseFont 名以 ASCII 出现在 PDF 字节里；白名单覆盖 macOS
        // 系统中文字体与常见 Linux CJK 字体。字体名（如 STSongti）不必与请求的
        // PingFang 一致——修复点是「能枚举到任意系统 CJK 字体」。
        const CJK_FONT_MARKERS: &[&str] = &[
            "PingFang",
            "Hiragino",
            "Heiti",
            "STHeiti",
            "Songti",
            "STSong",
            "Kaiti",
            "STKaiti",
            "SimSun",
            "SimHei",
            "NSimSun",
            "Microsoft YaHei",
            "NotoSansCJK",
            "NotoSerifCJK",
            "Noto Sans CJK",
            "Noto Serif CJK",
            "SourceHan",
            "Source Han",
            "WenQuanYi",
            "Arial Unicode",
            "HeiseiMin",
            "HeiseiKaku",
        ];
        assert!(
            CJK_FONT_MARKERS.iter().any(|marker| {
                let marker = marker.as_bytes();
                pdf_bytes
                    .windows(marker.len())
                    .any(|window| window == marker)
            }),
            "PDF 嵌入字体里必须出现 CJK 家族（fontconfig 注入失效时只会嵌入自带西文字体）"
        );
    }

    /// Program paths for the four external tool commands must come from the
    /// OS layer (.exe suffix and other platform variance); locked in one
    /// matrix, so any tool switching to a hardcoded program name gets caught.
    #[test]
    fn tool_commands_use_os_layer_programs() {
        // pdf: pdf_tool_command resolves the same tool name via the OS-layer
        // pdf_tool_path. Sampling follows the production callers
        // (visual_preview uses pdftoppm; pdfinfo has no production caller).
        for tool in ["pdftotext", "pdftoppm"] {
            let command = pdf_tool_command(tool);
            assert_eq!(
                command.get_program(),
                crate::platform::os::pdf_tool_path(tool).as_os_str(),
                "pdf tool {tool}"
            );
        }
        let archive = archive_tool_command();
        assert_eq!(
            archive.get_program(),
            crate::platform::os::archive_tool_path().as_os_str()
        );
        let pandoc = pandoc_tool_command();
        assert_eq!(
            pandoc.get_program(),
            crate::platform::os::pandoc_tool_path().as_os_str()
        );
        let ocr = ocr_tool_command();
        assert_eq!(
            ocr.get_program(),
            crate::platform::os::ocr_tool_path().as_os_str()
        );
    }

    #[test]
    fn dependency_check_respects_pdf_visibility_policy() {
        let deps = check_dependencies();
        let has_pdf = deps.iter().any(|item| item.key == "pdf");
        let has_pandoc = deps.iter().any(|item| item.key == "office_modern");
        let has_ocr = deps.iter().any(|item| item.key == "ocr");
        let has_archive = deps.iter().any(|item| item.key == "archive");
        assert_eq!(has_pdf, crate::platform::os::show_pdf_dependency_check());
        assert_eq!(
            has_pandoc,
            crate::platform::os::show_pandoc_dependency_check()
        );
        assert_eq!(has_ocr, crate::platform::os::show_ocr_dependency_check());
        assert_eq!(
            has_archive,
            crate::platform::os::show_archive_dependency_check()
        );

        if !crate::platform::os::show_pdf_dependency_check() {
            assert!(
                deps.iter()
                    .all(|item| !item.apt.contains("poppler") && !item.apt.contains("pdfto")),
                "hidden Windows Poppler dependency should not leave install hints: {deps:?}"
            );
        }
        if !crate::platform::os::show_pandoc_dependency_check() {
            assert!(
                deps.iter()
                    .all(|item| !item.apt.contains("pandoc") && item.key != "office_modern"),
                "hidden Windows Pandoc dependency should not leave install hints: {deps:?}"
            );
        }
        if !crate::platform::os::show_ocr_dependency_check() {
            assert!(
                deps.iter().all(|item| {
                    !item.apt.contains("tesseract") && !item.apt.contains("tesseract-ocr")
                }),
                "hidden Windows OCR dependency should not leave install hints: {deps:?}"
            );
        }
        if !crate::platform::os::show_archive_dependency_check() {
            assert!(
                deps.iter()
                    .all(|item| !item.apt.contains("p7zip") && item.key != "archive"),
                "hidden Windows archive dependency should not leave install hints: {deps:?}"
            );
        }
    }

    #[test]
    fn windows_email_dependency_check_uses_native_msg_parser() {
        if !crate::platform::capabilities::is_windows() {
            return;
        }
        let deps = check_dependencies();
        let email = deps
            .iter()
            .find(|item| item.key == "email")
            .expect("email dependency item should exist");

        assert!(email.installed);
        assert!(email.apt.is_empty());
        assert!(!email.apt.contains("libemail-outlook-message-perl"));
        assert!(!email.apt.contains("msgconvert"));
    }

    #[test]
    fn ocr_tessdata_arg_is_added_when_os_layer_provides_dir() {
        let mut command = ocr_tool_command();
        add_ocr_tessdata_arg(&mut command);
        let args: Vec<_> = command.get_args().map(|arg| arg.to_os_string()).collect();
        if let Some(dir) = crate::platform::os::ocr_tessdata_dir() {
            assert!(args.iter().any(|arg| arg == "--tessdata-dir"));
            assert!(args.iter().any(|arg| arg == dir.as_os_str()));
        } else {
            assert!(args.iter().all(|arg| arg != "--tessdata-dir"));
        }
    }

    #[test]
    fn windows_pandoc_missing_message_points_to_repair_install() {
        if !crate::platform::capabilities::is_windows() {
            return;
        }
        let message = crate::platform::os::pandoc_missing_message();
        assert!(!message.contains("sudo apt install pandoc"));
        assert!(message.contains("修复") || message.contains("重新安装"));
    }
}
