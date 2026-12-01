use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::macos_path;
use objc2_foundation::NSLocale;

pub fn current_system_locale() -> Option<String> {
    NSLocale::preferredLanguages()
        .firstObject()
        .map(|locale| locale.to_string())
        .filter(|locale| !locale.trim().is_empty())
}

// Shared Unix helpers come from the same posix.rs implementation as Linux.
pub use super::super::posix::{
    bundled_node, create_private_dir, make_private_dir, process_alive, try_make_private_dir,
};

/// 校验路径存在且至少有一个可执行位(owner/group/other 任一有 x bit)。
/// 与 Linux 侧 `which` 自带的可执行性校验对齐:`command_exists` 此前只调
/// `Path::is_file()`,若目录里有同名但无执行权限的残留文件(手动 touch、
/// 损坏的 brew 链接、备份)会误判依赖存在 → 依赖体检假阳性。
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|m| m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

pub fn open_target(target: impl AsRef<OsStr>, label: &str) -> Result<(), String> {
    super::super::posix::spawn_detached_and_reap(Command::new("/usr/bin/open").arg(target.as_ref()))
        .map_err(|e| format!("系统打开失败({label}): {e}"))
}

pub fn reveal_target(target: &Path) -> Result<(), String> {
    super::super::posix::spawn_detached_and_reap(
        Command::new("/usr/bin/open").arg("-R").arg(target),
    )
    .map_err(|error| format!("文件管理器定位失败: {error}"))
}

pub fn command_exists(command: &str) -> bool {
    // 先走 `which`(含 PATH 内命令),未命中再补查 extra_lookup_dirs() 中的
    // Homebrew bin 与 cask 应用目录(见该函数注释)。`which` 探测同样带
    // 10s 兜底(与 Linux 侧一致):首摄入在 OnceLock 里连跑多个探测,
    // 卡死一次会缓存到进程退出。
    let mut probe = Command::new("/usr/bin/which");
    probe.arg(command);
    if crate::platform::process::output_with_timeout(probe, std::time::Duration::from_secs(10))
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return true;
    }
    for dir in extra_lookup_dirs() {
        let path = Path::new(dir).join(command);
        // is_file() 后再校验可执行位:避免同名无执行权限的残留(手动 touch、
        // 损坏的 brew 链接、备份)被误判为依赖就位。与 Linux 侧 `which` 对齐。
        if path.is_file() && is_executable(&path) {
            return true;
        }
    }
    false
}

pub fn pandoc_tool_path() -> PathBuf {
    macos_path::pandoc_tool_path()
}

pub fn pandoc_tool_exists() -> bool {
    command_exists("pandoc")
}

pub fn show_pandoc_dependency_check() -> bool {
    true
}

pub fn pandoc_dependency_packages() -> &'static str {
    "pandoc"
}

pub fn pandoc_missing_message() -> &'static str {
    "缺少 pandoc。可通过 Homebrew 安装（brew install pandoc），或从 https://pandoc.org/installing.html 下载。"
}

pub fn pdf_tool_path(command: &str) -> PathBuf {
    PathBuf::from(command)
}

pub fn pdf_tool_exists(command: &str) -> bool {
    command_exists(command)
}

pub fn show_pdf_dependency_check() -> bool {
    true
}

pub fn pdf_dependency_packages() -> &'static str {
    "poppler"
}

pub fn ocr_dependency_packages() -> &'static str {
    // 包含 tesseract-lang:Homebrew 的 tesseract formula 默认只装英文语言数据,
    // pinvou3 面向国内政企(中文是刚需),缺 tesseract-lang 时中文 OCR 不可用。
    // tesseract-lang 已在 macos_dependency.rs 的 KNOWN_DEP_PACKAGES 白名单内。
    "tesseract tesseract-lang"
}

pub fn pdf_text_missing_message() -> &'static str {
    "缺少 PDF 文本解析组件 pdftotext。可通过 Homebrew 安装（brew install poppler），或从 https://poppler.freedesktop.org 下载。"
}

pub fn pdf_render_missing_message() -> &'static str {
    "缺少 PDF 渲染组件 pdftoppm。可通过 Homebrew 安装（brew install poppler），或从 https://poppler.freedesktop.org 下载。"
}

pub fn pdf_ocr_missing_message() -> &'static str {
    "缺少 OCR 组件 tesseract。可通过 Homebrew 安装（brew install tesseract），或从 https://tesseract-ocr.github.io 下载。"
}

pub fn presentation_pdf_missing_message() -> &'static str {
    "缺少生成 PDF 所需的 LibreOffice。可通过 Homebrew 安装（brew install --cask libreoffice），或从 https://www.libreoffice.org/download 下载。"
}

// ====== file_ingest.rs 跨平台缺失消息 + 依赖包名 ======
// file_ingest.rs 原先在所有平台上硬编码 "sudo apt install ..." 文案,
// macOS/Windows 用户看到 Linux apt 指令会产生误导。以下函数让每个平台
// 给出自己正确的安装指引,跟已有的 pdf_text_missing_message 等同模式。

pub fn libreoffice_missing_message() -> &'static str {
    "需要 LibreOffice。可通过 Homebrew 安装（brew install --cask libreoffice），或从 https://www.libreoffice.org/download 下载。"
}

pub fn sevenzip_missing_message() -> &'static str {
    "压缩包解析需要 7-Zip。可通过 Homebrew 安装（brew install p7zip），或从 https://www.7-zip.org 下载。"
}

pub fn python3_missing_message() -> &'static str {
    "邮件解析需要 python3。macOS 自带 python3（需安装 Xcode Command Line Tools：xcode-select --install）；如仍缺失可从 https://www.python.org/downloads 下载。"
}

pub fn msgconvert_missing_message() -> &'static str {
    ".msg 邮件解析需要 msgconvert（Perl 模块 Email::Outlook::Message）。Homebrew 无对应 formula，请运行：sudo cpan -i Email::Outlook::Message，或改用其他工具转换 .msg 文件。"
}

pub fn libreoffice_dependency_packages() -> &'static str {
    "libreoffice"
}

pub fn sevenzip_dependency_packages() -> &'static str {
    "p7zip"
}

pub fn email_dependency_packages() -> &'static str {
    // msgconvert 需要 Perl 模块 Email::Outlook::Message，Homebrew 无对应 formula，
    // 无法一键安装。返回空串 → check_dependencies 的 apt 字段为空 → 前端不显示
    // 「一键安装」按钮，用户按 msgconvert_missing_message 的指引手动安装。
    ""
}

/// macOS 邮件依赖的手动安装指引。msgconvert 来自 Perl 模块 Email::Outlook::Message，
/// 无 Homebrew formula，且非 root 安装实测会坏（模块不在系统 Perl 的 @INC），
/// 只能 `sudo cpan` 装到系统 Perl 路径。返回语义化 hint key（非界面文案），
/// 由前端 i18n 按 `depHint_<key>` 映射当前语言的完整指引（含命令与文档链接）；
/// 不直接返回中文文案，否则英文/日文界面会看到中文，违反三语文案约束。
/// 其他平台返回 None（apt/winget 可装）。
pub fn email_manual_hint() -> Option<&'static str> {
    Some("email_manual")
}

/// Mac 无 NVIDIA 驱动。
pub fn nvidia_smi_candidates() -> Vec<&'static str> {
    Vec::new()
}

// docker_candidates 不在本文件定义：macos/mod.rs 的 `pub use super::unsupported::*`
// glob 继承 unsupported 桩（同为裸名 "docker"）。此前这里有一份逐字相同的副本但
// 未入 macos/mod.rs 的显式清单——死代码，且与 loongarch 轮暴露的"新增 platform/os
// 接口漏再导出"是同一形态的隐患（round-22 评审 P3），删副本保单一来源。

/// `command_exists` is spawn-faithful here even though it also scans
/// `extra_lookup_dirs()`: `lib.rs` `ensure_release_env` prepends every one of those
/// dirs (Homebrew bin + the cask app's MacOS dir) to the *process* PATH during
/// single-threaded startup, so a bare "soffice" that passes the preflight is also
/// resolvable by the later spawn. The absolute cask path stays as the fallback that
/// feeds the "dependency missing" diagnostics.
pub fn libreoffice_tool_path() -> PathBuf {
    if command_exists("soffice") {
        PathBuf::from("soffice")
    } else {
        PathBuf::from("/Applications/LibreOffice.app/Contents/MacOS/soffice")
    }
}

pub fn ocr_tool_path() -> PathBuf {
    PathBuf::from("tesseract")
}

pub fn ocr_tessdata_dir() -> Option<PathBuf> {
    None
}

pub fn archive_tool_path() -> PathBuf {
    if command_exists("7zz") {
        PathBuf::from("7zz")
    } else {
        PathBuf::from("7z")
    }
}

pub fn ocr_tool_exists() -> bool {
    command_exists("tesseract")
}
pub fn archive_tool_exists() -> bool {
    command_exists("7zz") || command_exists("7z")
}
pub fn msg_converter_required() -> bool {
    true
}
pub fn email_tool_exists() -> bool {
    command_exists("python3") && command_exists("msgconvert")
}
pub fn show_ocr_dependency_check() -> bool {
    true
}
pub fn show_archive_dependency_check() -> bool {
    true
}
pub fn archive_dependency_packages() -> &'static str {
    "p7zip"
}
pub fn system_default_open_supported(_path: &Path) -> bool {
    true
}
pub fn libreoffice_open_fallback_needed(_path: &Path) -> bool {
    false
}

/// Font enumeration environment for headless LibreOffice conversions
/// (`FONTCONFIG_FILE` → the adapter-generated self-contained config). On
/// macOS soffice ships a fontconfig whose compiled-in default config path is
/// `/usr/local/etc/fonts`; that directory does not exist for standard
/// Homebrew/official installs, so fontconfig falls back to an empty built-in
/// configuration with no font directories at all — soffice sees only its
/// bundled Latin set, and CJK glyphs are dropped wholesale from office→PDF
/// exports (the text layer survives, the pages render blank). This writes a
/// self-contained config listing the system font directories (including
/// three generations of on-demand asset dirs — Big Sur=Font6,
/// Monterey..Sequoia=Font7 (PingFang became an on-demand asset in Sequoia),
/// Tahoe 26+=Font8; missing dirs are silently skipped by fontconfig, so
/// listing every era costs nothing) and injects it via `FONTCONFIG_FILE` on
/// every soffice call. The injection deliberately overrides any ambient
/// `FONTCONFIG_FILE`: an app process has no meaningful inherited choice and
/// the adapter config is the self-healing authoritative copy (the bundled
/// skill script instead respects a pre-set value; see the NOTICE-wecom.md
/// ledger). The cache dir converges on `~/.pinvou3/cache/fontconfig` (font
/// scan caches reused across runs). On write failure this returns an empty
/// Vec — degrading to the pre-fix behavior (the conversion still succeeds,
/// only fonts are missing; the preview lane must not error out over a
/// config failure) — but the degrade must leave a trace (eprintln, the
/// established platform-layer fallback for release builds without a
/// logger). Linux (distro fontconfig ships /etc/fonts) and Windows
/// (LibreOffice enumerates via the system DirectWrite/GDI) return empty.
pub fn libreoffice_fontconfig_env() -> Vec<(String, String)> {
    let config_path = crate::platform::paths::libreoffice_fontconfig_config();
    match ensure_libreoffice_fontconfig_config(&config_path) {
        Ok(()) => vec![(
            "FONTCONFIG_FILE".to_string(),
            config_path.display().to_string(),
        )],
        Err(error) => {
            eprintln!(
                "[platform] failed to write LibreOffice fontconfig config at {}: {error}; headless soffice degrades to no system font enumeration",
                config_path.display()
            );
            Vec::new()
        }
    }
}

/// Generate (or refresh on demand) the fontconfig config and make sure the
/// cache dir exists; failures return an `Err` carrying the failing stage and
/// the io reason (the degrade eprintln stays diagnosable in the field —
/// ENOSPC/EACCES/EISDIR are distinguishable, matching posix.rs's
/// platform-layer error passthrough). Rewrites only happen when the content
/// changed: a regular-file gate precedes the read (special files such as
/// FIFOs/devices would block an unguarded read outright — command building
/// runs outside the conversion timeout window, so what hangs is the calling
/// thread itself; any non-regular entry is treated as drift and rename
/// replaces the whole directory entry, healing the anomalous state).
/// The tmp file name mixes pid + an in-process monotonic sequence number +
/// a nanosecond timestamp: two conversion threads of the same process can
/// read the clock within the same nanosecond (warm cache plus scheduler
/// jitter — the repo already introduced in-process counters for this exact
/// collision class in paths.rs's `unique_suffix` and scheduled/tasks.rs's
/// temp_home; the same experience applied here), and a pure pid+timestamp
/// name would let the later writer truncate the earlier one's tmp file and
/// turn its rename into a spurious failure. Writes go through a
/// same-directory tmp file + atomic rename — concurrent soffice readers see
/// either the old complete config or the new one, never a torn one; any
/// failing step cleans up its tmp file best-effort so the cache dir does
/// not accumulate fragments across repeated persistent failures. The cache
/// dir is `fontconfig/` next to the config (production layout = both under
/// `~/.pinvou3/cache/`; tests land in a temp dir and stay isolated from the
/// real `~/.pinvou3`).
fn ensure_libreoffice_fontconfig_config(config_path: &Path) -> Result<(), String> {
    let cache_dir = match config_path.parent() {
        Some(parent) => parent.join("fontconfig"),
        None => return Err("config path has no parent directory".to_string()),
    };
    std::fs::create_dir_all(&cache_dir)
        .map_err(|error| format!("create {}: {error}", cache_dir.display()))?;
    let content = libreoffice_fontconfig_config_content(&cache_dir);
    let existing = if config_path.is_file() {
        std::fs::read(config_path).ok()
    } else {
        None
    };
    if existing.as_deref() != Some(content.as_bytes()) {
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = config_path.with_extension(format!("conf.tmp-{}-{seq}-{ts}", std::process::id()));
        if let Err(error) = std::fs::write(&tmp, &content) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("write {}: {error}", tmp.display()));
        }
        if let Err(error) = std::fs::rename(&tmp, config_path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "rename {} -> {}: {error}",
                tmp.display(),
                config_path.display()
            ));
        }
    }
    Ok(())
}

/// Config body (the dir list is the single source of truth, pinned by unit
/// tests; the `~` in `~/Library/Fonts` is expanded by fontconfig). The
/// config is self-contained and does not include user/distro fontconfig
/// fragments — the font set soffice sees is therefore deterministic and
/// decoupled from system GUI behavior. The interpolated cachedir path must
/// go through XML escaping (APFS/HFS+ allow directory names containing
/// `& < >` and friends; fontconfig parses with expat and does not escape on
/// the caller's behalf, so a raw interpolation produces invalid XML → a
/// silent return to the pre-fix state). The skill process in
/// `resources/common/bundle/wecom-skills/wecomcli-pptx/scripts/pptx2image.py`
/// never goes through this adapter and writes the same config itself — the
/// dir lists on both sides must stay in sync.
fn libreoffice_fontconfig_config_content(cache_dir: &Path) -> String {
    format!(
        r#"<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "urn:fontconfig:fonts.dtd">
<fontconfig>
  <!-- Pinvou Agent: headless soffice cannot locate its compiled-in default
       config prefix (/usr/local/etc/fonts), so without this file it sees no
       system fonts — only its bundled Latin set — and drops CJK glyphs from
       PDF export. Self-contained on purpose; do not include external conf. -->
  <dir>/System/Library/Fonts</dir>
  <dir>/Library/Fonts</dir>
  <dir>~/Library/Fonts</dir>
  <dir>/Network/Library/Fonts</dir>
  <!-- On-demand asset fonts, one namespace per macOS era: Big Sur 11 = Font6,
       Monterey 12..Sequoia 15 = Font7 (PingFang on-demand since Sequoia),
       Tahoe 26+ = Font8. A missing dir is harmless: fontconfig skips absent
       directories, so every era is listed. -->
  <dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font6</dir>
  <dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font7</dir>
  <dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font8</dir>
  <cachedir>{}</cachedir>
</fontconfig>
"#,
        xml_escape(&cache_dir.display().to_string())
    )
}

/// Escape path text interpolated into the fontconfig XML (`&` must be
/// replaced first to avoid double escaping).
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// command_exists 补查的目录列表(Homebrew bin + cask 应用 MacOS 目录)。
/// GUI 进程不继承 shell PATH,brew 装的 CLI 与 cask 应用(LibreOffice 装在
/// /Applications/*.app/Contents/MacOS/)都查不到 → 收敛为单一来源,
/// 供 command_exists 与测试共用,防止实现与契约两处漂移。
fn extra_lookup_dirs() -> &'static [&'static str] {
    &[
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/Applications/LibreOffice.app/Contents/MacOS",
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 确保生产补查目录列表(见 extra_lookup_dirs,command_exists 的唯一来源)
    /// 包含 cask 应用路径(LibreOffice)与两代 Homebrew 目录。若有人误删任一
    /// 路径,此测试会失败 → 防止 office 文档转换/依赖体检回归。
    #[test]
    fn extra_lookup_dirs_includes_cask_paths() {
        let dirs = extra_lookup_dirs();
        assert!(
            dirs.contains(&"/Applications/LibreOffice.app/Contents/MacOS"),
            "LibreOffice cask 路径必须在补查目录列表内,否则 office 文档转换不可用"
        );
        assert!(
            dirs.contains(&"/opt/homebrew/bin"),
            "Apple Silicon Homebrew 路径必须在补查目录列表内"
        );
        assert!(
            dirs.contains(&"/usr/local/bin"),
            "Intel Mac Homebrew 路径必须在补查目录列表内"
        );
    }

    /// The config body must list the system font directories (including
    /// /Network/Library/Fonts and the three on-demand asset dirs
    /// Font6/Font7/Font8 — the per-era macOS font namespaces; PingFang
    /// became an on-demand asset in Sequoia and lives in its generation's
    /// dir): if any dir is dropped, headless soffice falls back to "bundled
    /// Latin fonts only" and the CJK preview loses its glyphs wholesale.
    /// The asset dirs being absent on this machine is intentional
    /// (fontconfig skips missing dirs, so listing every era costs nothing);
    /// what is pinned here is "must be declared in the config", not "must
    /// exist on disk".
    #[test]
    fn fontconfig_config_content_pins_system_font_dirs() {
        let content = libreoffice_fontconfig_config_content(Path::new("/tmp/fc-cache-probe"));
        for needle in [
            "<dir>/System/Library/Fonts</dir>",
            "<dir>/Library/Fonts</dir>",
            "<dir>~/Library/Fonts</dir>",
            "<dir>/Network/Library/Fonts</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font6</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font7</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font8</dir>",
        ] {
            assert!(
                content.contains(needle),
                "fontconfig config missing {needle}"
            );
        }
        assert!(
            content.contains("<cachedir>/tmp/fc-cache-probe</cachedir>"),
            "cache dir must appear in the config (scan cache reused across runs)"
        );
    }

    /// The skill process (`resources/common/bundle/wecom-skills/wecomcli-pptx/
    /// scripts/pptx2image.py`) never goes through this adapter and writes the
    /// same config itself, and the repo has no Python test harness for
    /// bundled skills — the "must stay in sync" contract between the two
    /// sides cannot rely on comments alone: a source pin replaces it
    /// (editing the skill script's dir list, env key, escape order, or the
    /// shared cachedir expression turns red). include_str! materializes the
    /// packaged resource source at compile time; the path mirrors
    /// include_dir!'s packaging layout.
    #[test]
    fn fontconfig_config_python_skill_lists_same_dirs() {
        let script = include_str!(
            "../../../../resources/common/bundle/wecom-skills/wecomcli-pptx/scripts/pptx2image.py"
        );
        for needle in [
            "<dir>/System/Library/Fonts</dir>",
            "<dir>/Library/Fonts</dir>",
            "<dir>~/Library/Fonts</dir>",
            "<dir>/Network/Library/Fonts</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font6</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font7</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font8</dir>",
        ] {
            assert!(
                script.contains(needle),
                "skill script fontconfig dir drift: {needle}"
            );
        }
        assert!(
            script.contains("FONTCONFIG_FILE"),
            "skill script must inject FONTCONFIG_FILE"
        );
        let amp = script
            .find("&amp;")
            .expect("skill script must escape &amp;");
        let lt = script.find("&lt;").expect("skill script must escape &lt;");
        assert!(
            amp < lt,
            "skill script escaping must replace & first (avoid double escaping), matching the adapter"
        );
        assert!(
            script.contains(r#"str(cache_root / "fontconfig")"#),
            "skill script must reuse the adapter's fontconfig cachedir (drift would make the two writers rewrite each other's file forever)"
        );
    }

    /// The cachedir interpolation must go through XML escaping: APFS/HFS+
    /// allow directory names containing `& < > " '` and friends; fontconfig
    /// parses with expat and does not escape on the caller's behalf, so a
    /// raw interpolation produces invalid XML → the config fails to parse →
    /// a silent return to the pre-fix state (the plain-ASCII equivalence
    /// class is covered by the idempotency and pin tests; this one targets
    /// metacharacter paths).
    #[test]
    fn fontconfig_config_escapes_cache_dir_xml() {
        let content = libreoffice_fontconfig_config_content(Path::new("/tmp/fc&<probe>\"q\"'a'"));
        assert!(
            content.contains(
                "<cachedir>/tmp/fc&amp;&lt;probe&gt;&quot;q&quot;&apos;a&apos;</cachedir>"
            ),
            "cachedir path must be XML-escaped"
        );
        assert!(
            !content.contains("fc&<probe>"),
            "raw unescaped path must not survive into the config"
        );
    }

    /// The config lands on disk with deterministic content and stays
    /// idempotent (repeated calls produce no difference write). Uses a temp
    /// dir instead of the production path so unit tests never write the
    /// real `~/.pinvou3`.
    #[test]
    fn fontconfig_config_writes_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cache").join("libreoffice-fonts.conf");
        ensure_libreoffice_fontconfig_config(&config).expect("first write should succeed");
        let written = std::fs::read_to_string(&config).expect("config written to disk");
        let stamp = std::fs::metadata(&config).unwrap().modified().unwrap();
        ensure_libreoffice_fontconfig_config(&config).expect("idempotent rerun should succeed");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            written,
            "unchanged content must not be rewritten"
        );
        assert_eq!(
            std::fs::metadata(&config).unwrap().modified().unwrap(),
            stamp,
            "the idempotent path must not touch the config file"
        );
        // The cache dir is pre-created by the writer (fontconfig versions
        // disagree about auto-creating a missing cachedir; pre-creating is
        // the robust option).
        assert!(dir.path().join("cache").join("fontconfig").is_dir());
    }

    /// Rewrites must go through "tmp file + atomic rename" instead of
    /// copy-overwrite: rename semantics show up as an inode change (a
    /// copy-overwrite keeps the inode, so concurrent readers could see a
    /// torn config), and neither the success path nor a failure path may
    /// leave `*.tmp-*` fragments behind — a persistent rename failure that
    /// dropped one tmp file per attempt would grow the cache dir with every
    /// soffice conversion.
    #[test]
    fn fontconfig_config_replaces_atomically_without_residue() {
        use std::os::unix::fs::MetadataExt;

        fn tmp_residue(dir: &Path) -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        }

        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cache").join("libreoffice-fonts.conf");
        ensure_libreoffice_fontconfig_config(&config).expect("first write should succeed");
        let ino = std::fs::metadata(&config).unwrap().ino();

        // Content drift (external edit/corruption) triggers a rewrite that
        // must swap the inode via rename.
        std::fs::write(&config, b"torn").unwrap();
        ensure_libreoffice_fontconfig_config(&config).expect("rewrite should succeed");
        assert_eq!(
            std::fs::read(&config).unwrap(),
            libreoffice_fontconfig_config_content(&dir.path().join("cache").join("fontconfig"))
                .into_bytes(),
            "the rewrite must restore the authoritative content"
        );
        assert_ne!(
            std::fs::metadata(&config).unwrap().ino(),
            ino,
            "the rewrite must go through rename and change the inode (copy-overwrite does not) — otherwise concurrent readers could see a torn config"
        );
        assert!(
            tmp_residue(&dir.path().join("cache")).is_empty(),
            "the success path must not leave tmp files"
        );

        // Failure path: a directory squatting the config path makes rename
        // fail → Err, and no fragments may be left behind.
        let blocked = dir.path().join("cache").join("blocked.conf");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(
            ensure_libreoffice_fontconfig_config(&blocked).is_err(),
            "a failed rename must return Err (degrade to the previous behavior)"
        );
        assert!(
            tmp_residue(&dir.path().join("cache")).is_empty(),
            "the failure path must not leave tmp files"
        );
    }

    /// The XML scaffolding must survive a *synced* edit on both template
    /// sides: the byte pin only guarantees the two writers stay equal, and
    /// the needle pins only look at `<dir>` lines — a mirrored edit that
    /// drops the declaration/DOCTYPE/root element or introduces `--` inside
    /// a comment body would keep every other pin green while expat rejects
    /// the config at runtime (a silent degrade back to the pre-fix state).
    /// XML comments must not contain `--`; the delimiters themselves are
    /// stripped before scanning.
    #[test]
    fn fontconfig_config_pins_xml_structure() {
        let content = libreoffice_fontconfig_config_content(Path::new("/tmp/fc-cache-probe"));
        assert!(
            content.starts_with("<?xml version=\"1.0\"?>\n"),
            "XML declaration must stay first"
        );
        assert!(
            content.contains("<!DOCTYPE fontconfig SYSTEM \"urn:fontconfig:fonts.dtd\">"),
            "fontconfig DOCTYPE must stay present"
        );
        assert!(
            content.trim_end().ends_with("</fontconfig>"),
            "root element must stay closed"
        );
        let stripped = content.replace("<!--", "").replace("-->", "");
        assert!(
            !stripped.contains("--"),
            "XML comments must not contain -- (expat rejects the config)"
        );
    }

    /// A failing tmp *write* must return a stage-carrying `Err` and leave no
    /// `*.tmp-*` fragment behind (the blocked-path leg of the atomicity test
    /// only exercises rename failure, so the write-failure arm of the
    /// cleanup is pinned here), and the writer must heal once the directory
    /// becomes writable again.
    #[test]
    fn fontconfig_config_write_failure_degrades_without_residue() {
        use std::os::unix::fs::PermissionsExt;

        fn tmp_residue(dir: &Path) -> Vec<String> {
            std::fs::read_dir(dir)
                .unwrap()
                .filter_map(|entry| entry.ok())
                .filter(|entry| entry.file_name().to_string_lossy().contains(".tmp-"))
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        }

        let dir = tempfile::tempdir().unwrap();
        let cache_dir = dir.path().join("cache");
        let config = cache_dir.join("libreoffice-fonts.conf");
        ensure_libreoffice_fontconfig_config(&config).expect("first write should succeed");
        std::fs::write(&config, b"torn").unwrap();

        // Read-only cache dir: the tmp write fails with EACCES while
        // create_dir_all on the existing cachedir stays a no-op success.
        std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let error = ensure_libreoffice_fontconfig_config(&config)
            .expect_err("an unwritable cache dir must degrade with Err");
        assert!(
            error.starts_with("write "),
            "the failing stage must be the tmp write: {error}"
        );
        assert!(
            tmp_residue(&cache_dir).is_empty(),
            "a write failure must not leave tmp fragments"
        );
        std::fs::set_permissions(&cache_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_libreoffice_fontconfig_config(&config).expect("a restored dir must heal");
        assert!(
            tmp_residue(&cache_dir).is_empty(),
            "the healed path must not leave tmp fragments"
        );
    }

    /// The two templates must be byte-identical (equal when rendered at the
    /// same cachedir): both writers maintain the same config file via
    /// "content compare + rewrite on drift", so any byte drift (comment
    /// wording/whitespace/punctuation) makes each side judge the file the
    /// other just wrote as drifted and rewrite it on every conversion — the
    /// reuse fast path fails forever. The dir list/env key/escape order are
    /// separately pinned by the needle test above (kept outside the byte
    /// comparison because it pins the escape-order implementation in the
    /// script source, not a rendered artifact); this pins the whole bytes:
    /// extract the Python template from the skill script source and compare
    /// it against the same-escape-order render.
    #[test]
    fn fontconfig_config_python_template_byte_matches_rust() {
        let script = include_str!(
            "../../../../resources/common/bundle/wecom-skills/wecomcli-pptx/scripts/pptx2image.py"
        );
        let marker = "_FONTCONFIG_CONFIG_TEMPLATE = \"\"\"";
        let start = script
            .find(marker)
            .expect("skill script must contain the _FONTCONFIG_CONFIG_TEMPLATE marker")
            + marker.len();
        let end = start
            + script[start..]
                .find("\"\"\"")
                .expect("skill script template must end with \"\"\"");
        let py_template = &script[start..end];
        let probe = "/tmp/fc-cache-byte-probe";
        assert_eq!(
            py_template.replace("{cachedir}", &xml_escape(probe)),
            libreoffice_fontconfig_config_content(Path::new(probe)),
            "the skill script template must render byte-identical to the Rust adapter (byte drift would make the two writers rewrite each other's file)"
        );
    }

    /// A non-regular file (FIFO) squatting the config path must not block:
    /// an unguarded read hangs on the FIFO's open (command building happens
    /// outside the conversion timeout window, so the calling thread is what
    /// hangs). The gate treats non-regular entries as drift; rename replaces
    /// the whole directory entry and heals the state. ensure runs in its own
    /// thread with a timeout — if the gate ever regresses, this test goes
    /// red via the timeout instead of hanging the whole suite.
    #[test]
    fn fontconfig_config_heals_non_regular_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cache").join("libreoffice-fonts.conf");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&config)
                .status()
                .expect("mkfifo should be available")
                .success(),
            "test precondition: FIFO placement failed"
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let config_for_thread = config.clone();
        std::thread::spawn(move || {
            tx.send(ensure_libreoffice_fontconfig_config(&config_for_thread).is_ok())
                .ok();
        });
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)),
            Ok(true),
            "a FIFO squatting the path must be gated and healed as drift (an unguarded read would block on open)"
        );
        assert!(
            config.is_file(),
            "after healing the config path must be a regular file"
        );
        assert_eq!(
            std::fs::read(&config).unwrap(),
            libreoffice_fontconfig_config_content(&dir.path().join("cache").join("fontconfig"))
                .into_bytes(),
            "after healing the content must be authoritative"
        );
    }
}
