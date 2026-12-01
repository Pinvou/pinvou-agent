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
/// 这里把系统字体目录（含三代按需资产目录——Big Sur=Font6、Monterey…Sequoia
/// =Font7（苹方自 Sequoia 起按需资产化）、Tahoe 26+=Font8；缺失目录被
/// fontconfig 静默跳过，全代际列出零成本）写进一份自包含配置，经
/// `FONTCONFIG_FILE` 注入每次 soffice 调用（注入是有意覆盖环境里已有的
/// `FONTCONFIG_FILE`：应用进程不存在有意义的继承选择，适配器配置是自愈的
/// 权威版本；技能脚本一侧则尊重现值不覆盖，见 NOTICE-wecom.md 台账）；
/// 缓存目录收敛到
/// `~/.pinvou3/cache/fontconfig`（跨运行复用字体扫描缓存）。写入失败时返回
/// 空 Vec——退化为既有行为（转换仍成功、只是字体缺失），预览链路不因配置
/// 失败而报错，但退化必须留痕（eprintln，release 构建无 logger 时的平台层
/// 既有落点）。Linux（发行版 fontconfig 自带 /etc/fonts）与 Windows
/// （LibreOffice 走系统 DirectWrite/GDI 枚举）返回空。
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

/// 生成（或按需刷新）fontconfig 配置并确保缓存目录存在；失败返回携带失败
/// 阶段与 io 原因的 `Err`（退化 eprintln 带上可诊断的错误——ENOSPC/EACCES/
/// EISDIR 在现场日志里可区分，对齐 posix.rs 的平台层错误透传口径）。
/// 仅在内容变化时重写：读取前先做常规文件门控（FIFO/设备等特殊文件会让无
/// 门控的 read 直接阻塞——命令构建期在转换超时窗外，卡死的是调用线程本身；
/// 非常规文件一律视为漂移，rename 会整体替换该目录项，异常状态自愈）。
/// 临时文件名混入 pid + 进程内单调序号 + 纳秒时间戳：同进程两个转换线程的
/// 时钟读数可能落在同一纳秒（热缓存加线程调度抖动，仓库在 paths.rs 的
/// `unique_suffix` 与 scheduled/tasks.rs 的 temp_home 已为同类碰撞引入进程内
/// 计数器，此处沿用同一经验），纯 pid+时间戳命名会让后者截断重写前者的临时
/// 文件、前者的 rename 落空成伪失败。写入走同目录临时文件 + 原子 rename——并发 soffice 转换的读者要么看到旧完整版、
/// 要么新完整版，不会读到半截配置；任一步失败尽力清理临时文件，缓存目录
/// 不随持久失败的反复重试堆积碎片。缓存目录取配置同级的 `fontconfig/`
/// （生产布局 = `~/.pinvou3/cache/` 下两者同源；测试落临时目录时也自然隔离，
/// 不触碰真实 `~/.pinvou3`）。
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

/// 配置正文（目录列表是唯一事实来源，单测钉住；`~/Library/Fonts` 的 `~` 交由
/// fontconfig 展开）。配置自包含，不 include 用户/发行版 fontconfig 片段——
/// soffice 看到的字体集合因此是确定性的，且与系统 GUI 行为解耦。插值的
/// cachedir 路径必须过 XML 转义（APFS/HFS+ 允许目录名含 `& < >` 等字符，
/// fontconfig 用 expat 解析、不会替调用方转义，裸插值会产生非法 XML → 静默
/// 退回修复前状态）。`resources/common/bundle/wecom-skills/wecomcli-pptx/
/// scripts/pptx2image.py` 的技能进程不经本适配器，自行落同一份配置——两侧
/// 目录列表必须保持同步。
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

/// 转义插进 fontconfig XML 的路径文本（`&` 必须最先替换，避免二次转义）。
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

    /// 配置正文必须列出系统字体目录（含 /Network/Library/Fonts 与三代按需资产
    /// 目录 Font6/Font7/Font8——各 macOS 时代的按需字体命名空间，苹方自
    /// Sequoia 起按需资产化、落在当世代目录）：任一目录被误删，headless
    /// soffice 就重新退回「只见自带西文字体」状态，CJK 预览整段丢字。资产
    /// 目录在本机不存在是有意为之（fontconfig 跳过缺失目录，全代际列出零
    /// 成本），这里钉的是「配置里必须声明」而非「磁盘上必须存在」。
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
            assert!(content.contains(needle), "fontconfig 配置缺少 {needle}");
        }
        assert!(
            content.contains("<cachedir>/tmp/fc-cache-probe</cachedir>"),
            "缓存目录必须落进配置（跨运行复用扫描缓存）"
        );
    }

    /// 技能进程（`resources/common/bundle/wecom-skills/wecomcli-pptx/scripts/
    /// pptx2image.py`）不经本适配器、自行落同一份配置，而仓内没有 Python 测试
    /// 基建——两侧「必须保持同步」的契约不能只靠注释：用源码钉替代（改技能
    /// 脚本的目录列表、环境键或转义顺序即红）。include_str! 在编译期物化打包
    /// 资源源码，路径与 include_dir! 的打包布局同源。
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
                "技能脚本 fontconfig 目录漂移: {needle}"
            );
        }
        assert!(
            script.contains("FONTCONFIG_FILE"),
            "技能脚本必须注入 FONTCONFIG_FILE"
        );
        let amp = script.find("&amp;").expect("技能脚本必须含 &amp; 转义");
        let lt = script.find("&lt;").expect("技能脚本必须含 &lt; 转义");
        assert!(
            amp < lt,
            "技能脚本转义必须 & 最先替换（避免二次转义），与适配器口径一致"
        );
    }

    /// cachedir 插值必须过 XML 转义：APFS/HFS+ 允许目录名含 `& < > " '` 等字符，
    /// fontconfig 用 expat 解析、不会替调用方转义，裸插值会产生非法 XML →
    /// 配置解析失败 → 静默退回修复前状态（普通 ASCII 路径的等价类由幂等与
    /// pin 测试覆盖，这里专测含元字符的路径）。
    #[test]
    fn fontconfig_config_escapes_cache_dir_xml() {
        let content = libreoffice_fontconfig_config_content(Path::new("/tmp/fc&<probe>\"q\"'a'"));
        assert!(
            content.contains(
                "<cachedir>/tmp/fc&amp;&lt;probe&gt;&quot;q&quot;&apos;a&apos;</cachedir>"
            ),
            "cachedir 路径必须 XML 转义"
        );
        assert!(
            !content.contains("fc&<probe>"),
            "原始未转义路径不得残留在配置里"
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
        // 缓存目录由写入器预建（各版本 fontconfig 对缺失 cachedir 的自建行为
        // 不一致，预建最稳）。
        assert!(dir.path().join("cache").join("fontconfig").is_dir());
    }

    /// 重写必须走「临时文件 + 原子 rename」而非原地覆写：rename 语义表现为
    /// inode 更换（copy 原地覆写保持原 inode，并发读者可能读到半截配置），
    /// 且成功路径不留临时文件、失败路径也不得残留 `*.tmp-*` 碎片——持久失败
    /// 的 rename 若每次都留一个临时文件，缓存目录会随每次 soffice 转换无限
    /// 增长。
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
        ensure_libreoffice_fontconfig_config(&config).expect("首次写入应成功");
        let ino = std::fs::metadata(&config).unwrap().ino();

        // 内容漂移（模拟外部改动/损坏）触发重写：rename 落盘必须换 inode。
        std::fs::write(&config, b"torn").unwrap();
        ensure_libreoffice_fontconfig_config(&config).expect("重写应成功");
        assert_eq!(
            std::fs::read(&config).unwrap(),
            libreoffice_fontconfig_config_content(&dir.path().join("cache").join("fontconfig"))
                .into_bytes(),
            "重写后必须恢复权威内容"
        );
        assert_ne!(
            std::fs::metadata(&config).unwrap().ino(),
            ino,
            "重写必须经 rename 换 inode（copy 原地覆写不换）——否则并发读者可能读到半截配置"
        );
        assert!(
            tmp_residue(&dir.path().join("cache")).is_empty(),
            "成功路径不得残留临时文件"
        );

        // 失败路径：配置路径被目录占位时 rename 必失败 → 返回 Err 且不留碎片。
        let blocked = dir.path().join("cache").join("blocked.conf");
        std::fs::create_dir_all(&blocked).unwrap();
        assert!(
            ensure_libreoffice_fontconfig_config(&blocked).is_err(),
            "rename 落空时必须报 Err（退化为既有行为）"
        );
        assert!(
            tmp_residue(&dir.path().join("cache")).is_empty(),
            "失败路径不得残留临时文件"
        );
    }

    /// 两侧模板必须逐字节一致（同 cachedir 渲染相等）：两写方都以「内容比较 +
    /// 漂移重写」维护同一份配置文件，任何字节漂移（注释措辞/空白/标点）都会
    /// 让每侧把对方刚写的文件判为漂移、每次转换互相来回重写，复用快路径永久
    /// 失效。目录列表/env 键/转义顺序由上面的 needle 钉单独守护（针在字节对比
    /// 之外保留，是因为它钉的是脚本源码里的转义顺序实现而非渲染产物）；这里
    /// 钉整体字节：从技能脚本源码提取 Python 模板、按同一转义顺序渲染后比对。
    #[test]
    fn fontconfig_config_python_template_byte_matches_rust() {
        let script = include_str!(
            "../../../../resources/common/bundle/wecom-skills/wecomcli-pptx/scripts/pptx2image.py"
        );
        let marker = "_FONTCONFIG_CONFIG_TEMPLATE = \"\"\"";
        let start = script
            .find(marker)
            .expect("技能脚本必须含 _FONTCONFIG_CONFIG_TEMPLATE 模板起点")
            + marker.len();
        let end = start
            + script[start..]
                .find("\"\"\"")
                .expect("技能脚本模板必须以 \"\"\" 收尾");
        let py_template = &script[start..end];
        let probe = "/tmp/fc-cache-byte-probe";
        assert_eq!(
            py_template.replace("{cachedir}", &xml_escape(probe)),
            libreoffice_fontconfig_config_content(Path::new(probe)),
            "技能脚本模板渲染结果必须与 Rust 适配器逐字节一致（字节漂移会让两写方互相覆写）"
        );
    }

    /// 配置路径被非常规文件（FIFO）占位时不得阻塞：无门控的 read 会在 FIFO 的
    /// open 上挂死（命令构建期发生在转换超时窗外，卡死的是调用线程本身）。
    /// 门控把非常规文件视为漂移，rename 整体替换该目录项完成自愈。ensure 在
    /// 带超时的独立线程里跑——若门控被回退，本测试以超时红收场而非拖死整套。
    #[test]
    fn fontconfig_config_heals_non_regular_config_file() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("cache").join("libreoffice-fonts.conf");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&config)
                .status()
                .expect("mkfifo 可用")
                .success(),
            "测试前置：FIFO 占位失败"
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
            "FIFO 占位必须被门控并按漂移自愈（无门控的 read 会挂在 open 上）"
        );
        assert!(config.is_file(), "自愈后配置路径必须是常规文件");
        assert_eq!(
            std::fs::read(&config).unwrap(),
            libreoffice_fontconfig_config_content(&dir.path().join("cache").join("fontconfig"))
                .into_bytes(),
            "自愈后必须是权威内容"
        );
    }
}
