use std::ffi::OsStr;

use std::path::{Path, PathBuf};

pub fn open_target(target: impl AsRef<OsStr>, label: &str) -> Result<(), String> {
    super::super::platform::open_target(target, label)
}

/// Spawn a fire-and-forget process and reap it per platform semantics.
///
/// On Unix a posix reaper thread `wait()`s to prevent zombies; Windows has
/// no waitpid contract and dropping the handle after spawn lets the system
/// reclaim the process. Meant for reuse from the features layer (browser
/// launches for open/notify and the like), avoiding per-caller inline
/// `cfg` platform details.
pub fn spawn_detached_and_reap(command: &mut std::process::Command) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        super::super::posix::spawn_detached_and_reap(command)
    }
    #[cfg(not(unix))]
    {
        command.spawn().map(|_| ())
    }
}

pub fn reveal_target(target: &Path) -> Result<(), String> {
    super::super::platform::reveal_target(target)
}

pub fn command_exists(command: &str) -> bool {
    super::super::platform::command_exists(command)
}

/// OS-specific single-threaded startup-window env writes (Windows:
/// `ORT_DYLIB_PATH` / LibreOffice `PATH` prepend; no-op on other
/// platforms). Called only by lib.rs `startup_process_env` before the
/// first thread spawn; the multi-threaded phase must not write the
/// process env (edition 2024 concurrent-reader risk).
pub fn startup_platform_env() {
    super::super::platform::startup_platform_env()
}

pub fn current_system_locale() -> Option<String> {
    super::super::platform::current_system_locale()
}

pub fn pandoc_tool_path() -> PathBuf {
    super::super::platform::pandoc_tool_path()
}

pub fn libreoffice_tool_path() -> PathBuf {
    super::super::platform::libreoffice_tool_path()
}

/// Env-var pairs applied to every headless LibreOffice conversion process
/// (`soffice --convert-to …`). macOS returns `FONTCONFIG_FILE` pointing at the
/// adapter-generated config (see the macOS adapter for the root cause), or an
/// empty vec when the adapter cannot write the config (degrade to the pre-fix
/// behavior instead of failing conversions); the other platforms always return
/// an empty vec and the caller adds nothing. The injection deliberately
/// overrides any ambient `FONTCONFIG_FILE`: an app process has no meaningful
/// inherited fontconfig choice and the adapter's config is the self-healing
/// authoritative one (the bundled skill lane instead defers to a pre-set
/// value; see NOTICE-wecom.md).
pub fn libreoffice_fontconfig_env() -> Vec<(String, String)> {
    super::super::platform::libreoffice_fontconfig_env()
}

pub fn libreoffice_missing_message() -> &'static str {
    super::super::platform::libreoffice_missing_message()
}

pub fn ocr_tool_path() -> PathBuf {
    super::super::platform::ocr_tool_path()
}

pub fn ocr_tessdata_dir() -> Option<PathBuf> {
    super::super::platform::ocr_tessdata_dir()
}

pub fn archive_tool_path() -> PathBuf {
    super::super::platform::archive_tool_path()
}

pub fn pandoc_tool_exists() -> bool {
    super::super::platform::pandoc_tool_exists()
}

pub fn ocr_tool_exists() -> bool {
    super::super::platform::ocr_tool_exists()
}

pub fn archive_tool_exists() -> bool {
    super::super::platform::archive_tool_exists()
}

pub fn msg_converter_required() -> bool {
    super::super::platform::msg_converter_required()
}

pub fn email_tool_exists() -> bool {
    super::super::platform::email_tool_exists()
}

pub fn show_pandoc_dependency_check() -> bool {
    super::super::platform::show_pandoc_dependency_check()
}

pub fn show_ocr_dependency_check() -> bool {
    super::super::platform::show_ocr_dependency_check()
}

pub fn show_archive_dependency_check() -> bool {
    super::super::platform::show_archive_dependency_check()
}

pub fn pandoc_dependency_packages() -> &'static str {
    super::super::platform::pandoc_dependency_packages()
}

pub fn archive_dependency_packages() -> &'static str {
    super::super::platform::archive_dependency_packages()
}

pub fn email_dependency_packages() -> &'static str {
    super::super::platform::email_dependency_packages()
}

pub fn email_manual_hint() -> Option<&'static str> {
    super::super::platform::email_manual_hint()
}

pub fn pandoc_missing_message() -> &'static str {
    super::super::platform::pandoc_missing_message()
}

pub fn pdf_tool_path(command: &str) -> PathBuf {
    super::super::platform::pdf_tool_path(command)
}

pub fn pdf_tool_exists(command: &str) -> bool {
    super::super::platform::pdf_tool_exists(command)
}

pub fn show_pdf_dependency_check() -> bool {
    super::super::platform::show_pdf_dependency_check()
}

pub fn pdf_dependency_packages() -> &'static str {
    super::super::platform::pdf_dependency_packages()
}

pub fn ocr_dependency_packages() -> &'static str {
    super::super::platform::ocr_dependency_packages()
}

pub fn pdf_text_missing_message() -> &'static str {
    super::super::platform::pdf_text_missing_message()
}

pub fn pdf_render_missing_message() -> &'static str {
    super::super::platform::pdf_render_missing_message()
}

pub fn pdf_ocr_missing_message() -> &'static str {
    super::super::platform::pdf_ocr_missing_message()
}

pub fn presentation_pdf_missing_message() -> &'static str {
    super::super::platform::presentation_pdf_missing_message()
}

pub fn system_default_open_supported(path: &Path) -> bool {
    super::super::platform::system_default_open_supported(path)
}

pub fn libreoffice_open_fallback_needed(path: &Path) -> bool {
    super::super::platform::libreoffice_open_fallback_needed(path)
}

pub fn nvidia_smi_candidates() -> Vec<&'static str> {
    super::super::platform::nvidia_smi_candidates()
}

/// Returns the Node.js executable bundled with the application for Browser MCP and other
/// runtimes, or `None` when no bundled runtime exists. Linux and macOS reuse the codex-bridge
/// runtime; Windows uses installer-provisioned `runtime/node/node.exe`, shared with connector
/// execution. See `windows_path::bundled_node_dir`.
pub fn bundled_node() -> Option<std::path::PathBuf> {
    super::super::platform::bundled_node()
}

/// Probes process liveness before browser watch removes a stale port file. Platform details
/// belong in adapters; feature consumers must not inline `#[cfg(unix)]` behavior.
pub fn process_alive(pid: u32) -> bool {
    super::super::platform::process_alive(pid)
}

/// Restricts a sensitive directory through the active OS adapter.
pub fn make_private_dir(path: &Path) {
    super::super::platform::make_private_dir(path)
}

/// Fallible variant through the active OS adapter, for callers that fail
/// closed when the dir cannot be restricted.
pub fn try_make_private_dir(path: &Path) -> Result<(), std::io::Error> {
    super::super::platform::try_make_private_dir(path)
}

/// Creates the directory already restricted through the active OS adapter,
/// so no permissive window exists between creation and restriction.
pub fn create_private_dir(path: &Path) -> Result<(), std::io::Error> {
    super::super::platform::create_private_dir(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nvidia_smi_candidates_starts_with_generic_command() {
        let candidates = nvidia_smi_candidates();
        if !candidates.is_empty() {
            assert_eq!(candidates.first().copied(), Some("nvidia-smi"));
        }
    }

    #[test]
    fn pdf_tool_path_returns_non_empty_program() {
        assert!(!pdf_tool_path("pdftotext").as_os_str().is_empty());
    }

    #[test]
    fn pandoc_tool_path_returns_non_empty_program() {
        assert!(!pandoc_tool_path().as_os_str().is_empty());
    }

    #[test]
    fn libreoffice_tool_path_returns_non_empty_program() {
        assert!(!libreoffice_tool_path().as_os_str().is_empty());
    }

    /// Platform contract: on macOS the env must carry `FONTCONFIG_FILE` at a
    /// written config path (this call is the production one, so the file must
    /// exist on disk); elsewhere the injection must stay empty so soffice
    /// keeps its platform-native font enumeration. Runs under `with_temp_home`
    /// so the macOS arm exercises the real writer against the relocated home
    /// instead of creating `~/.pinvou3/cache/` on the developer's machine.
    #[test]
    fn libreoffice_fontconfig_env_matches_platform_contract() {
        crate::platform::test_support::with_temp_home("platform-fontconfig-env-contract", || {
            let env = libreoffice_fontconfig_env();
            #[cfg(target_os = "macos")]
            {
                assert_eq!(env.len(), 1, "macOS must inject exactly FONTCONFIG_FILE");
                assert_eq!(env[0].0, "FONTCONFIG_FILE");
                assert!(
                    std::path::Path::new(&env[0].1).is_file(),
                    "injected config must exist on disk: {}",
                    env[0].1
                );
            }
            #[cfg(not(target_os = "macos"))]
            assert!(
                env.is_empty(),
                "non-macOS platforms must not inject a fontconfig env: {env:?}"
            );
        });
    }

    /// Degrade contract: when the cache root cannot be created (here the
    /// `cache` path is squatted by a regular file), the env call must fall
    /// back to an empty vec instead of failing the caller — the conversion
    /// proceeds with degraded fonts. Complements the contract test above,
    /// whose macOS arm only exercises the Ok path, and gives non-macOS
    /// adapters the same "still empty under a squatted home" pin.
    #[test]
    fn libreoffice_fontconfig_env_degrades_when_cache_root_is_squatted() {
        crate::platform::test_support::with_temp_home("platform-fontconfig-env-degrade", || {
            let home = crate::platform::paths::pinvou3_home();
            std::fs::create_dir_all(&home).unwrap();
            std::fs::write(home.join("cache"), b"squatted").unwrap();
            let env = libreoffice_fontconfig_env();
            assert!(
                env.is_empty(),
                "an unwritable cache root must degrade to no injection: {env:?}"
            );
        });
    }

    #[test]
    fn ocr_tool_path_returns_non_empty_program() {
        assert!(!ocr_tool_path().as_os_str().is_empty());
    }

    #[test]
    fn archive_tool_path_returns_non_empty_program() {
        assert!(!archive_tool_path().as_os_str().is_empty());
    }
}
