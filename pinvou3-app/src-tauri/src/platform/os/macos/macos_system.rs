use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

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

pub fn email_dependency_packages() -> &'static str {
    // msgconvert 需要 Perl 模块 Email::Outlook::Message，Homebrew 无对应 formula，
    // 无法一键安装。返回空串 → check_dependencies 的 apt 字段为空 → 前端不显示
    // 「一键安装」按钮，用户需自行通过 `sudo cpan -i Email::Outlook::Message` 安装。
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

/// Headless LibreOffice 转换的字体枚举环境（`FONTCONFIG_FILE` → 适配器生成的
/// 自包含配置）。macOS 上 soffice 携带的 fontconfig 以 `/usr/local/etc/fonts`
/// 为编译期默认配置路径，标准 Homebrew/官网安装下该目录不存在 → fontconfig
/// 回退到内置空配置：没有任何字体目录 → soffice 只看得到自带西文字体，
/// office→PDF 逐页 PNG 预览里 CJK 字形整段丢失（文本层仍在但页面空白）。
/// 这里把系统字体目录（含 Font8 按需资产目录——苹方自 macOS 15 起按需资产化）
/// 写进一份自包含配置，经 `FONTCONFIG_FILE` 注入每次 soffice 调用；缓存目录
/// 收敛到 `~/.pinvou3/cache/fontconfig`（跨运行复用字体扫描缓存）。写入失败
/// 时返回空 Vec——退化为既有行为（转换仍成功、只是字体缺失），预览链路不因
/// 配置失败而报错。Linux（发行版 fontconfig 自带 /etc/fonts）与 Windows
/// （LibreOffice 走系统 DirectWrite/GDI 枚举）返回空。
pub fn libreoffice_fontconfig_env() -> Vec<(String, String)> {
    let config_path = crate::platform::paths::libreoffice_fontconfig_config();
    ensure_libreoffice_fontconfig_config(&config_path)
        .map(|()| {
            vec![(
                "FONTCONFIG_FILE".to_string(),
                config_path.display().to_string(),
            )]
        })
        .unwrap_or_default()
}

/// 生成（或按需刷新）fontconfig 配置并确保缓存目录存在；失败返回 `None`。
/// 仅在内容变化时重写，并以同目录临时文件 + 原子 rename 落盘：并发 soffice
/// 转换的读者要么看到旧完整版、要么新完整版，不会读到半截配置。缓存目录取
/// 配置同级的 `fontconfig/`（生产布局 = `~/.pinvou3/cache/` 下两者同源；测试
/// 落临时目录时也自然隔离，不触碰真实 `~/.pinvou3`）。
fn ensure_libreoffice_fontconfig_config(config_path: &Path) -> Option<()> {
    let cache_dir = config_path.parent()?.join("fontconfig");
    std::fs::create_dir_all(&cache_dir).ok()?;
    let content = libreoffice_fontconfig_config_content(&cache_dir);
    if std::fs::read(config_path).ok().as_deref() != Some(content.as_bytes()) {
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent).ok()?;
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp = config_path.with_extension(format!("conf.tmp-{ts}"));
        std::fs::write(&tmp, content).ok()?;
        std::fs::rename(&tmp, config_path).ok()?;
    }
    Some(())
}

/// 配置正文（目录列表是唯一事实来源，单测钉住；`~/Library/Fonts` 的 `~` 交由
/// fontconfig 展开）。配置自包含，不 include 用户/发行版 fontconfig 片段——
/// soffice 看到的字体集合因此是确定性的，且与系统 GUI 行为解耦。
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
  <!-- Font8 on-demand asset fonts (PingFang since macOS 15). A missing dir
       is harmless: fontconfig skips absent directories. -->
  <dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font8</dir>
  <cachedir>{}</cachedir>
</fontconfig>
"#,
        cache_dir.display()
    )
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

    /// 配置正文必须列出系统字体目录（含 Font8 按需资产目录）：任一目录被误删，
    /// headless soffice 就重新退回「只见自带西文字体」状态，CJK 预览整段丢字。
    /// Font8 目录在旧系统不存在是有意为之（fontconfig 跳过缺失目录），这里钉
    /// 的是「配置里必须声明」而非「磁盘上必须存在」。
    #[test]
    fn fontconfig_config_content_pins_system_font_dirs() {
        let content = libreoffice_fontconfig_config_content(Path::new("/tmp/fc-cache-probe"));
        for needle in [
            "<dir>/System/Library/Fonts</dir>",
            "<dir>/Library/Fonts</dir>",
            "<dir>~/Library/Fonts</dir>",
            "<dir>/System/Library/AssetsV2/com_apple_MobileAsset_Font8</dir>",
        ] {
            assert!(content.contains(needle), "fontconfig 配置缺少 {needle}");
        }
        assert!(
            content.contains("<cachedir>/tmp/fc-cache-probe</cachedir>"),
            "缓存目录必须落进配置（跨运行复用扫描缓存）"
        );
    }

    /// 配置落盘：内容确定、幂等（重复调用不产生差异写）、并返回可用状态。
    /// 用临时目录而非生产路径，避免单测写真实 `~/.pinvou3`。
    #[test]
    fn fontconfig_config_writes_idempotently() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cache").join("libreoffice-fonts.conf");
        ensure_libreoffice_fontconfig_config(&config).expect("首次写入应成功");
        let written = std::fs::read_to_string(&config).expect("配置已落盘");
        let stamp = std::fs::metadata(&config).unwrap().modified().unwrap();
        ensure_libreoffice_fontconfig_config(&config).expect("幂等重跑应成功");
        assert_eq!(
            std::fs::read_to_string(&config).unwrap(),
            written,
            "内容未变化时不得重写配置"
        );
        assert_eq!(
            std::fs::metadata(&config).unwrap().modified().unwrap(),
            stamp,
            "幂等路径不得触碰配置文件"
        );
        // 缓存目录由写入器负责创建（fontconfig 不自建 cachedir）。
        assert!(dir.path().join("cache").join("fontconfig").is_dir());
    }
}
