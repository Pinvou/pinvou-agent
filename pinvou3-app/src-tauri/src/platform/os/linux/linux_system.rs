use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use super::linux_path;

// Shared Unix helpers come from posix.rs, matching the Wave 3 linux_path.rs deduplication.
pub use super::super::posix::{
    bundled_node, create_private_dir, make_private_dir, process_alive, try_make_private_dir,
};

/// `dbus-send` 每次调用的上限：卡死的 dbus-daemon 不得无限阻塞命令线程
/// （与 command_exists 的 10s 探测同一纪律）；超时/失败都回退到 xdg-open。
/// 值由 `dbus_send_timeout_stays_at_5s` 钉住。
const DBUS_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

pub fn open_target(target: impl AsRef<OsStr>, label: &str) -> Result<(), String> {
    super::super::posix::spawn_detached_and_reap(Command::new("xdg-open").arg(target.as_ref()))
        .map_err(|e| format!("系统打开失败({label}): {e}"))
}

pub fn reveal_target(target: &Path) -> Result<(), String> {
    let target = super::linux_path::platform_compat_path(&target.to_string_lossy());
    let parent = target
        .parent()
        .ok_or_else(|| format!("no parent dir for {}", target.display()))?;

    if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some() {
        if let Ok(url) = tauri::Url::from_directory_path(&target) {
            let items = format!("array:string:{url}");
            let mut dbus_cmd = Command::new("dbus-send");
            dbus_cmd.args([
                "--session",
                "--dest=org.freedesktop.FileManager1",
                "--type=method_call",
                "/org/freedesktop/FileManager1",
                "org.freedesktop.FileManager1.ShowItems",
                &items,
                "string:",
            ]);
            // 与下方 command_exists 的 10s 探测同一纪律：卡死的 dbus-daemon
            // 不得无限阻塞命令线程；超时/失败都回退到 xdg-open 打开父目录。
            if crate::platform::process::output_with_timeout(dbus_cmd, DBUS_SEND_TIMEOUT)
                .is_ok_and(|output| output.status.success())
            {
                return Ok(());
            }
        }
    }
    open_target(parent, "文件所在目录")
}

pub fn command_exists(command: &str) -> bool {
    // `which` 本身只读 PATH，但 GUI 会话的 PATH 可能含停摆的网络盘/FUSE
    // 条目；首次摄入会在 OnceLock 里连跑多个探测，一次卡死会缓存到进程
    // 退出。10s 与 monitor 的 GPU 探测同量级，远超正常 `which` 耗时。
    let mut probe = Command::new("which");
    probe.arg(command);
    crate::platform::process::output_with_timeout(probe, std::time::Duration::from_secs(10))
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Windows-only (ORT_DYLIB_PATH / LibreOffice PATH prepend); Linux has no
/// startup-window platform env writes, so this is a no-op.
pub fn startup_platform_env() {}

pub fn pandoc_tool_path() -> std::path::PathBuf {
    linux_path::pandoc_tool_path()
}

pub fn libreoffice_tool_path() -> std::path::PathBuf {
    std::path::PathBuf::from("soffice")
}

/// Linux soffice uses the distro fontconfig with a present /etc/fonts, so no
/// injected fontconfig environment is needed (see the macOS adapter).
pub fn libreoffice_fontconfig_env() -> Vec<(String, String)> {
    Vec::new()
}

pub fn ocr_tool_path() -> std::path::PathBuf {
    std::path::PathBuf::from("tesseract")
}

pub fn ocr_tessdata_dir() -> Option<std::path::PathBuf> {
    None
}

pub fn archive_tool_path() -> std::path::PathBuf {
    std::path::PathBuf::from("7z")
}

pub fn pandoc_tool_exists() -> bool {
    command_exists("pandoc")
}

pub fn ocr_tool_exists() -> bool {
    command_exists("tesseract")
}

pub fn archive_tool_exists() -> bool {
    command_exists("7z")
}

pub fn msg_converter_required() -> bool {
    true
}

pub fn email_tool_exists() -> bool {
    command_exists("python3") && command_exists("msgconvert")
}

pub fn show_pandoc_dependency_check() -> bool {
    true
}

pub fn show_ocr_dependency_check() -> bool {
    true
}

pub fn show_archive_dependency_check() -> bool {
    true
}

pub fn pandoc_dependency_packages() -> &'static str {
    "pandoc"
}

pub fn archive_dependency_packages() -> &'static str {
    "p7zip-full"
}

pub fn pandoc_missing_message() -> &'static str {
    "文档解析需要 pandoc，请运行: sudo apt install pandoc"
}

pub fn libreoffice_missing_message() -> &'static str {
    "Office 文档预览需要 LibreOffice，请运行: sudo apt install libreoffice"
}

pub fn email_dependency_packages() -> &'static str {
    "python3 libemail-outlook-message-perl"
}

/// Linux 上邮件依赖可通过 apt 一键安装(libemail-outlook-message-perl),无需手动指引。
pub fn email_manual_hint() -> Option<&'static str> {
    None
}

pub fn pdf_tool_path(command: &str) -> std::path::PathBuf {
    linux_path::pdf_tool_path(command)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbus_send_timeout_stays_at_5s() {
        assert_eq!(DBUS_SEND_TIMEOUT, std::time::Duration::from_secs(5));
    }

    #[test]
    fn linux_keeps_pandoc_dependency_check_visible() {
        assert!(show_pandoc_dependency_check());
        assert_eq!(pandoc_dependency_packages(), "pandoc");
        assert!(pandoc_missing_message().contains("sudo apt install pandoc"));
    }

    #[test]
    fn linux_keeps_ocr_dependency_check_visible() {
        assert!(show_ocr_dependency_check());
        assert_eq!(
            ocr_dependency_packages(),
            "tesseract-ocr tesseract-ocr-chi-sim poppler-utils"
        );
    }

    #[test]
    fn linux_keeps_email_msgconvert_dependency_visible() {
        assert!(msg_converter_required());
        assert_eq!(
            email_dependency_packages(),
            "python3 libemail-outlook-message-perl"
        );
    }

    #[test]
    fn linux_keeps_archive_dependency_check_visible() {
        assert!(show_archive_dependency_check());
        assert_eq!(archive_dependency_packages(), "p7zip-full");
        assert_eq!(archive_tool_path(), std::path::PathBuf::from("7z"));
    }
}

pub fn pdf_tool_exists(command: &str) -> bool {
    command_exists(command)
}

pub fn show_pdf_dependency_check() -> bool {
    true
}

pub fn pdf_dependency_packages() -> &'static str {
    "poppler-utils"
}

pub fn ocr_dependency_packages() -> &'static str {
    "tesseract-ocr tesseract-ocr-chi-sim poppler-utils"
}

pub fn pdf_text_missing_message() -> &'static str {
    "PDF 解析需要 pdftotext，请运行: sudo apt install poppler-utils"
}

pub fn pdf_render_missing_message() -> &'static str {
    "PDF 预览需要 poppler-utils: sudo apt install poppler-utils"
}

pub fn pdf_ocr_missing_message() -> &'static str {
    "PDF 无文字层（疑似扫描件），OCR 兜底需要 poppler-utils + tesseract: sudo apt install poppler-utils tesseract-ocr tesseract-ocr-chi-sim"
}

pub fn presentation_pdf_missing_message() -> &'static str {
    "演示文稿解析需要 LibreOffice + poppler-utils: sudo apt install libreoffice poppler-utils"
}

pub fn system_default_open_supported(_path: &Path) -> bool {
    false
}

pub fn libreoffice_open_fallback_needed(_path: &Path) -> bool {
    false
}

pub fn nvidia_smi_candidates() -> Vec<&'static str> {
    vec![
        "nvidia-smi",
        "/usr/bin/nvidia-smi",
        "/usr/local/bin/nvidia-smi",
    ]
}
