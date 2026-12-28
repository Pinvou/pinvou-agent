//! codex / claude / kimi CLI 的安装、升级与版本/来源探测。

use super::runtime::run_version_probe;
use super::*;

/// 安装进度事件名(前端 composer 用它刷新「正在安装 X…」)。
const INSTALL_PROGRESS_EVENT: &str = "acp:install-progress";

pub(super) fn managed_runtime_dir() -> PathBuf {
    crate::platform::paths::pinvou3_home()
        .join("runtimes")
        .join(format!("codex-acp-{CODEX_ACP_VERSION}"))
}
pub(super) fn bundled_adapter_candidates(
    resource_root: &Path,
    development_bridge: &Path,
    package: &str,
) -> Vec<PathBuf> {
    let node_entry = |root: PathBuf| {
        root.join("node_modules")
            .join("@agentclientprotocol")
            .join(package)
            .join("dist")
            .join("index.js")
    };
    let package_entry = |root: PathBuf| node_entry(root.join("acp"));
    let mut candidates = vec![
        package_entry(resource_root.join("runtime").join("codex-bridge")),
        package_entry(resource_root.join("codex-bridge")),
        package_entry(resource_root.join("resources").join("codex-bridge")),
        package_entry(development_bridge.to_path_buf()),
    ];
    if package == "codex-acp" {
        let legacy_binary = if crate::platform::capabilities::is_windows() {
            "codex-acp.exe"
        } else {
            "codex-acp"
        };
        candidates.extend([
            node_entry(resource_root.join("codex-acp")),
            resource_root.join("codex-acp").join(legacy_binary),
            node_entry(resource_root.join("resources").join("codex-acp")),
            resource_root
                .join("resources")
                .join("codex-acp")
                .join(legacy_binary),
        ]);
    }
    candidates
}
pub(super) fn managed_adapter_path() -> PathBuf {
    managed_runtime_dir()
        .join("node_modules")
        .join(".bin")
        .join(platform::managed_adapter_name())
}
pub(super) fn codex_path_for_adapter(adapter: &Path) -> Option<PathBuf> {
    let name = platform::system_codex_name();
    if adapter
        .parent()?
        .file_name()
        .and_then(|value| value.to_str())
        == Some(".bin")
    {
        let candidate = adapter.parent()?.join(name);
        return candidate.is_file().then_some(candidate);
    }
    adapter.ancestors().find_map(|ancestor| {
        (ancestor.file_name().and_then(|value| value.to_str()) == Some("node_modules"))
            .then(|| ancestor.join(".bin").join(name))
            .filter(|candidate| candidate.is_file())
    })
}
pub(super) fn resolve_adapter_from(bundled: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PINVOU3_CODEX_ACP_BIN").map(PathBuf::from) {
        if nonempty_file(&path) {
            return Some(path);
        }
    }
    if let Some(path) = bundled {
        if nonempty_file(path) {
            return Some(path.to_path_buf());
        }
    }
    let managed = managed_adapter_path();
    if nonempty_file(&managed) {
        return Some(managed);
    }
    find_in_path(platform::managed_adapter_name())
}
pub(super) fn resolve_claude_adapter_from(bundled: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PINVOU3_CLAUDE_ACP_BIN").map(PathBuf::from) {
        if nonempty_file(&path) {
            return Some(path);
        }
    }
    if let Some(path) = bundled {
        if nonempty_file(path) {
            return Some(path.to_path_buf());
        }
    }
    find_in_path(if crate::platform::capabilities::is_windows() {
        "claude-agent-acp.cmd"
    } else {
        "claude-agent-acp"
    })
}
pub(super) fn resolve_codex_cli() -> Option<PathBuf> {
    // OpenAI Unix 安装器默认写入 ~/.local/bin；Windows 安装器写入
    // %LOCALAPPDATA%\Programs\OpenAI\Codex\bin。优先检查平台绝对路径，使脚本
    // 安装完成后无需重启桌面应用或依赖其启动时继承的 PATH。
    let script_installed = platform::codex_official_install_path();
    if nonempty_file(&script_installed) {
        return Some(script_installed);
    }
    find_agent_cli_in_path(AgentBackend::CodexAcp)
}
pub(super) fn resolve_claude_cli(adapter: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PINVOU3_CLAUDE_CLI_PATH").map(PathBuf::from) {
        if nonempty_file(&path) {
            return Some(path);
        }
    }
    if let Some((package, binary)) = claude_native_runtime(
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::platform::capabilities::is_musl(),
    ) {
        if let Some(path) = adapter.and_then(|adapter| {
            adapter.ancestors().find_map(|ancestor| {
                (ancestor.file_name().and_then(|value| value.to_str()) == Some("node_modules"))
                    .then(|| ancestor.join("@anthropic-ai").join(&package).join(binary))
                    .filter(|candidate| nonempty_file(candidate))
            })
        }) {
            return Some(path);
        }
    }
    // 官方安装脚本默认目录（unix ~/.local/bin，Windows %USERPROFILE%\.local\bin），
    // 使脚本装完后无需重启 App 即可探测到。
    let script_installed = official_cli_install_path(AgentBackend::ClaudeAcp);
    if let Some(script_installed) = script_installed.filter(|path| nonempty_file(path)) {
        return Some(script_installed);
    }
    find_agent_cli_in_path(AgentBackend::ClaudeAcp)
}
pub(super) fn claude_native_runtime(
    os: &str,
    arch: &str,
    musl: bool,
) -> Option<(String, &'static str)> {
    let platform = match os {
        "windows" => "win32",
        "macos" => "darwin",
        "linux" => "linux",
        _ => return None,
    };
    let arch = match arch {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        _ => return None,
    };
    let libc = if os == "linux" && musl { "-musl" } else { "" };
    let binary = if os == "windows" {
        "claude.exe"
    } else {
        "claude"
    };
    Some((format!("claude-agent-sdk-{platform}-{arch}{libc}"), binary))
}
pub(super) fn resolve_kimi_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PINVOU3_KIMI_ACP_BIN").map(PathBuf::from) {
        if nonempty_file(&path) {
            return Some(path);
        }
    }
    // 官方安装脚本默认目录（unix ~/.kimi-code/bin，Windows %USERPROFILE%\.kimi-code\bin）。
    // 优先于 PATH：脚本装完无需重启即可探测，且避开 PATH 中可能残留的废弃
    // Python 版 kimi-cli。
    let script_installed = official_cli_install_path(AgentBackend::KimiAcp);
    if let Some(script_installed) = script_installed.filter(|path| nonempty_file(path)) {
        return Some(script_installed);
    }
    find_agent_cli_in_path(AgentBackend::KimiAcp)
}
pub(super) fn agent_cli_names(backend: AgentBackend, windows: bool) -> &'static [&'static str] {
    match (backend, windows) {
        (AgentBackend::CodexAcp, true) => &["codex.cmd", "codex.exe"],
        (AgentBackend::ClaudeAcp, true) => &["claude.exe", "claude.cmd"],
        (AgentBackend::KimiAcp, true) => &["kimi.exe", "kimi.cmd"],
        (AgentBackend::CodexAcp, false) => &["codex"],
        (AgentBackend::ClaudeAcp, false) => &["claude"],
        (AgentBackend::KimiAcp, false) => &["kimi"],
        (AgentBackend::Deepseek, _) => &[],
    }
}
pub(super) fn find_agent_cli_in_path(backend: AgentBackend) -> Option<PathBuf> {
    agent_cli_names(backend, crate::platform::capabilities::is_windows())
        .iter()
        .find_map(|name| find_in_path(name))
}
pub(super) fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| nonempty_file(candidate))
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CliVersionProbe {
    Found(String),
    TimedOut,
    Failed,
}

/// `--version` 探测与登录态探测使用同一 15 秒上限。结果由上层按 Agent 缓存，
/// the process startup cost is only paid on the first selection or an explicit re-probe. The spawn/wait skeleton shares
/// `run_version_probe` with runtime.rs's Codex self-check; this probe nulls stdin and discards stderr,
/// with the result collapsed into a three-state enum (Found / TimedOut / Failed).
fn command_version_probe(executable: &Path) -> CliVersionProbe {
    let outcome = match run_version_probe(executable, |command| {
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
    }) {
        Ok(outcome) => outcome,
        Err(_) => return CliVersionProbe::Failed,
    };
    let Some(status) = outcome.status else {
        return CliVersionProbe::TimedOut;
    };
    if !status.success() {
        return CliVersionProbe::Failed;
    }
    let version = outcome.stdout.trim();
    if version.is_empty() {
        CliVersionProbe::Failed
    } else {
        CliVersionProbe::Found(version.to_string())
    }
}

fn version_from_probe(probe: CliVersionProbe) -> Option<String> {
    match probe {
        CliVersionProbe::Found(version) => Some(version),
        CliVersionProbe::TimedOut | CliVersionProbe::Failed => None,
    }
}

pub(super) fn command_version_output(executable: &Path) -> Option<String> {
    version_from_probe(command_version_probe(executable))
}
pub(super) fn probe_cli(backend: AgentBackend, path: Option<PathBuf>) -> Option<ResolvedCli> {
    let path = path?;
    // 官方 CLI 首次经过系统安全扫描时也可能偶发超过单次自检上限。仅超时
    // 时补一次重试；缺失或明确失败不额外 spawn。
    let probe = command_version_probe(&path);
    let probe = if matches!(probe, CliVersionProbe::TimedOut) {
        command_version_probe(&path)
    } else {
        probe
    };
    let version = version_from_probe(probe);
    let version_supported = version.as_deref().is_some_and(|version| match backend {
        AgentBackend::ClaudeAcp => claude_version_supported(version),
        AgentBackend::KimiAcp => kimi_version_supported(version),
        AgentBackend::Deepseek | AgentBackend::CodexAcp => false,
    });
    let install_source = if version_supported {
        path_install_source(backend, &path)
    } else {
        detect_install_source(backend, &path)
    };
    Some(ResolvedCli {
        path,
        version,
        install_source,
    })
}
/// 统一的「探测命令退出码」语义：spawn 失败、超时或非零退出都视为 false，
/// 超时进程 kill 后回收。命令由调用方构造（brew 用裸 `std::process::Command`、
/// npm/CLI 用 `external_command` 的差异保留在入参层），stdio 一律接 null。
pub(super) fn probe_exit_status(
    mut command: std::process::Command,
    args: &[&str],
    timeout: Duration,
) -> bool {
    command.args(args);
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let Ok(mut child) = command.spawn() else {
        return false;
    };
    match child.wait_timeout(timeout) {
        Ok(Some(status)) => status.success(),
        Ok(None) | Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            false
        }
    }
}
/// (brew 包名, is_cask)。codex/claude-code 是 cask,kimi-code 是 formula。
/// 探测(brew_package_installed)与卸载规划(providers::lifecycle)共用同一张表,
/// 包名改动一处同步。
pub(super) fn brew_package(backend: AgentBackend) -> Option<(&'static str, bool)> {
    match backend {
        AgentBackend::CodexAcp => Some(("codex", true)),
        AgentBackend::ClaudeAcp => Some(("claude-code", true)),
        AgentBackend::KimiAcp => Some(("kimi-code", false)),
        AgentBackend::Deepseek => None,
    }
}
/// 探测 brew 是否已安装该 Agent 的 CLI（macOS 版本过旧时走 brew upgrade）。
/// codex/claude-code 是 cask，kimi-code 是 formula（无 --cask）；
/// 非 macOS 平台 brew_available 恒 false。
pub(super) fn brew_package_installed(backend: AgentBackend) -> bool {
    if !platform::brew_available() {
        return false;
    }
    let Some((package, is_cask)) = brew_package(backend) else {
        return false;
    };
    let args: &[&str] = if is_cask {
        &["list", "--cask", package]
    } else {
        &["list", package]
    };
    probe_exit_status(
        std::process::Command::new(platform::brew_bin()),
        args,
        Duration::from_secs(10),
    )
}
/// 各 Agent CLI 对应的 npm 全局包名。
pub(super) fn npm_package(backend: AgentBackend) -> Option<&'static str> {
    match backend {
        AgentBackend::CodexAcp => Some("@openai/codex"),
        AgentBackend::ClaudeAcp => Some("@anthropic-ai/claude-code"),
        AgentBackend::KimiAcp => Some("@moonshot-ai/kimi-code"),
        AgentBackend::Deepseek => None,
    }
}
/// npm 可执行文件：Windows 上是 npm.cmd。
pub(super) fn npm_executable() -> Option<PathBuf> {
    if crate::platform::capabilities::is_windows() {
        find_in_path("npm.cmd").or_else(|| find_in_path("npm"))
    } else {
        find_in_path("npm")
    }
}
/// `npm ls -g <pkg> --depth=0` 退出码 0 即视为 npm 全局安装；10 秒超时防挂住。
pub(super) fn npm_global_installed(package: &str) -> bool {
    let Some(npm) = npm_executable() else {
        return false;
    };
    probe_exit_status(
        crate::platform::process::external_command(&npm),
        &["ls", "-g", package, "--depth=0"],
        Duration::from_secs(10),
    )
}
/// 判定已解析 CLI 的安装来源。多份并存（如同机同时有 brew cask 与官方脚本版）
/// 时必须按「实际被解析使用的那一份」判定，否则升级会打到包管理器管理的另一份，
/// 正在使用的旧版原地不动。顺序：官方脚本目录前缀 → brew 前缀+brew 已装 →
/// npm 全局根+npm 已装 → 路径无法判定时回退 brew/npm 全局查询（维持原行为）。
pub(super) fn detect_install_source(backend: AgentBackend, path: &Path) -> Option<&'static str> {
    if let Some(source) = path_install_source(backend, path) {
        return Some(source);
    }
    let brew_path_match = platform::brew_prefix().is_some_and(|prefix| path.starts_with(prefix));
    let brew_installed = brew_package_installed(backend);
    let npm_path_match = npm_global_root().is_some_and(|root| {
        path_in_npm_global(path, &root, crate::platform::capabilities::is_windows())
    });
    let npm_installed = npm_package(backend).is_some_and(npm_global_installed);
    finalize_install_source(
        brew_path_match,
        brew_installed,
        npm_path_match,
        npm_installed,
    )
}
/// 路径与包管理器双重判定的优先级：路径命中且包管理器确认已装才认来源；
/// 路径无法判定时回退包管理器全局查询。纯函数，便于单测覆盖多份并存场景。
pub(super) fn finalize_install_source(
    brew_path_match: bool,
    brew_installed: bool,
    npm_path_match: bool,
    npm_installed: bool,
) -> Option<&'static str> {
    if brew_path_match && brew_installed {
        return Some("brew");
    }
    if npm_path_match && npm_installed {
        return Some("npm");
    }
    if brew_installed {
        return Some("brew");
    }
    if npm_installed {
        return Some("npm");
    }
    None
}
/// `npm prefix -g` 输出的全局根目录；npm 不可用或超时返回 None。
pub(super) fn npm_global_root() -> Option<PathBuf> {
    let npm = npm_executable()?;
    let mut command = crate::platform::process::external_command(&npm);
    command.args(["prefix", "-g"]);
    let output =
        crate::platform::process::output_with_timeout(command, Duration::from_secs(10)).ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let root = stdout.trim();
    (!root.is_empty()).then_some(PathBuf::from(root))
}
/// 路径是否位于 npm 全局根下：unix 可执行文件链接在 <root>/bin，Windows 直接在根目录。
pub(super) fn path_in_npm_global(path: &Path, root: &Path, windows: bool) -> bool {
    let bin = if windows {
        root.to_path_buf()
    } else {
        root.join("bin")
    };
    path.starts_with(bin)
}
/// 各 Agent 官方安装脚本写入的二进制路径(codex 平台路径 / claude `~/.local/bin`、
/// kimi `~/.kimi-code/bin`;Windows 仅可执行文件后缀不同)。CLI 解析
/// ([`resolve_claude_cli`] / [`resolve_kimi_path`])、来源判定
/// ([`path_install_source`]) 与卸载清理(providers::lifecycle::official_script_paths)
/// 共用同一张表——目录改名一处同步,卸载不会漏掉旧位置。
pub(super) fn official_cli_install_path(backend: AgentBackend) -> Option<PathBuf> {
    let executable = if crate::platform::capabilities::is_windows() {
        ".exe"
    } else {
        ""
    };
    match backend {
        AgentBackend::CodexAcp => Some(platform::codex_official_install_path()),
        AgentBackend::ClaudeAcp => Some(
            crate::platform::os::user_home_dir()
                .join(".local")
                .join("bin")
                .join(format!("claude{executable}")),
        ),
        AgentBackend::KimiAcp => Some(
            crate::platform::os::user_home_dir()
                .join(".kimi-code")
                .join("bin")
                .join(format!("kimi{executable}")),
        ),
        AgentBackend::Deepseek => None,
    }
}
/// 按路径前缀判定官方脚本来源（codex/claude ~/.local/bin、kimi ~/.kimi-code/bin）。
pub(super) fn path_install_source(backend: AgentBackend, path: &Path) -> Option<&'static str> {
    let directory = official_cli_install_path(backend)?.parent()?.to_path_buf();
    path.starts_with(directory).then_some("script")
}
/// installed=false 时的安装动作：探测到过旧 CLI 且来源可识别时优先包管理器
/// upgrade (brew/npm); other sources or a missing CLI keep the default install method.
pub(super) fn install_action_for(
    install_source: Option<&'static str>,
    npm_available: bool,
    official_script_supported: bool,
) -> &'static str {
    match install_source {
        Some("brew") => "brew_upgrade",
        Some("npm") if npm_available => "npm_upgrade",
        _ if official_script_supported => "official_script",
        _ => "manual",
    }
}
/// install_acp_agent 可选 action override 校验。
pub(super) fn parse_install_action(action: &str) -> Result<&'static str> {
    match action {
        "none" => Ok("none"),
        "brew_upgrade" => Ok("brew_upgrade"),
        "npm_upgrade" => Ok("npm_upgrade"),
        "official_script" => Ok("official_script"),
        "manual" => Ok("manual"),
        other => bail!(
            "非法安装动作: {other}（可选值: none / brew_upgrade / npm_upgrade / official_script / manual）"
        ),
    }
}
/// brew 安装/升级命令参数：codex 已通过 brew 安装走 upgrade，未安装走 install；
/// claude/kimi 只在探测到 brew 来源时调用，一律 upgrade（kimi-code 是 formula）。
/// 返回（命令描述，参数），供执行与诊断日志使用。
pub(super) fn brew_install_args(
    backend: AgentBackend,
    brew_installed: bool,
) -> Option<(&'static str, Vec<&'static str>)> {
    match backend {
        AgentBackend::CodexAcp if brew_installed => Some((
            "brew upgrade --cask codex",
            vec!["upgrade", "--cask", "codex"],
        )),
        AgentBackend::CodexAcp => Some((
            "brew install --cask codex",
            vec!["install", "--cask", "codex"],
        )),
        AgentBackend::ClaudeAcp => Some((
            "brew upgrade --cask claude-code",
            vec!["upgrade", "--cask", "claude-code"],
        )),
        AgentBackend::KimiAcp => Some(("brew upgrade kimi-code", vec!["upgrade", "kimi-code"])),
        AgentBackend::Deepseek => None,
    }
}
/// npm 全局升级参数：`npm install -g <pkg>@latest`。
pub(super) fn npm_upgrade_args(backend: AgentBackend) -> Option<Vec<String>> {
    Some(vec![
        "install".to_string(),
        "-g".to_string(),
        format!("{}@latest", npm_package(backend)?),
    ])
}
pub(super) fn codex_version_changed(previous: Option<&str>, current: Option<&str>) -> bool {
    current.is_some() && current != previous
}
/// 裸 semver（`0.31.1`）：claude/kimi 的版本门禁都要求完整三段数字，
/// 旧 Python 版 kimi-cli 等非标准输出一律判不合规。
pub(super) fn is_bare_semver(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty() && part.chars().all(|character| character.is_ascii_digit())
        })
}
/// claude `--version` 输出形如 `2.1.163 (Claude Code)`，取首个空白分隔 token。
pub(super) fn claude_version_supported(version: &str) -> bool {
    version
        .split_whitespace()
        .next()
        .is_some_and(|token| is_bare_semver(token) && version_at_least(token, MIN_CLAUDE_VERSION))
}
/// kimi `--version` 输出为裸 semver（如 `0.31.1`），解析失败一律不合规。
pub(super) fn kimi_version_supported(version: &str) -> bool {
    is_bare_semver(version) && version_at_least(version, MIN_KIMI_VERSION)
}
/// 官方安装脚本覆盖的平台。Claude 脚本与其原生运行时平台集一致；
/// Kimi 脚本额外排除 Linux musl（官方只发布 glibc 构建）。
pub(super) fn official_script_supported(backend: AgentBackend) -> bool {
    let (os, arch, musl) = (
        std::env::consts::OS,
        std::env::consts::ARCH,
        crate::platform::capabilities::is_musl(),
    );
    match backend {
        AgentBackend::CodexAcp => {
            matches!(os, "macos" | "linux" | "windows") && matches!(arch, "x86_64" | "aarch64")
        }
        AgentBackend::ClaudeAcp => claude_native_runtime(os, arch, musl).is_some(),
        AgentBackend::KimiAcp => {
            matches!(arch, "x86_64" | "aarch64")
                && (matches!(os, "macos" | "windows") || (os == "linux" && !musl))
        }
        AgentBackend::Deepseek => false,
    }
}

struct InstallOutputReaders {
    child_finished: Arc<AtomicBool>,
    stdout: Option<tokio::task::JoinHandle<String>>,
    stderr: Option<tokio::task::JoinHandle<String>>,
}

impl InstallOutputReaders {
    fn spawn(
        app: &AppHandle,
        backend: AgentBackend,
        stdout: tokio::process::ChildStdout,
        stderr: tokio::process::ChildStderr,
    ) -> Self {
        let child_finished = Arc::new(AtomicBool::new(false));
        let stdout_app = app.clone();
        let stderr_app = app.clone();
        let stdout_child_finished = child_finished.clone();
        let stderr_child_finished = child_finished.clone();
        let stdout = tokio::spawn(async move {
            stream_install_lines(
                &stdout_app,
                backend,
                "stdout",
                stdout,
                &stdout_child_finished,
            )
            .await
        });
        let stderr = tokio::spawn(async move {
            stream_install_lines(
                &stderr_app,
                backend,
                "stderr",
                stderr,
                &stderr_child_finished,
            )
            .await
        });
        Self {
            child_finished,
            stdout: Some(stdout),
            stderr: Some(stderr),
        }
    }

    // finish consumes self by value; stdout/stderr are only set to Some in the
    // constructor with no other write site, so take must yield Some. Moving the
    // fields out is impossible due to Drop; the panic branch is unreachable.
    #[allow(clippy::expect_used)]
    async fn finish(mut self) -> (String, String) {
        self.child_finished.store(true, Ordering::Release);
        let stdout = self.stdout.take().expect("stdout reader missing");
        let stderr = self.stderr.take().expect("stderr reader missing");
        let (stdout, stderr) = tokio::join!(stdout, stderr);
        (stdout.unwrap_or_default(), stderr.unwrap_or_default())
    }
}

impl Drop for InstallOutputReaders {
    fn drop(&mut self) {
        // wait/timeout 任一异常出口也要通知已启动的读取任务收口，避免永久挂起。
        self.child_finished.store(true, Ordering::Release);
    }
}

/// Differences injected by `run_official_install_script`, `run_npm_global_upgrade` and
/// `run_brew_install` into [`run_managed_install`]; the rest of the skeleton (register tree → post-spawn
/// cancel recheck → progress → streaming output → 600s timeout → diagnostics to disk → idempotent
/// early success → cancel rewrite → failure bail) is owned by `run_managed_install`.
struct ManagedInstallStage {
    /// Diagnostics stage prefix ("script" / "npm" / "homebrew"), composed into `<stage>:timeout` / `<stage>:output`.
    diag_stage: &'static str,
    /// Command line shown in progress events.
    command_line: String,
    spawn_context: String,
    stdout_context: &'static str,
    stderr_context: &'static str,
    wait_context: &'static str,
    timeout_message: String,
    /// Failure message subject (the "{display} install script exited" / "npm global upgrade of {display} exited" message).
    failure_subject: String,
    /// Whether to append a network troubleshooting hint when stderr has no usable content (official script path only).
    failure_hint: bool,
    /// Output markers that count as success despite a non-zero exit (brew's idempotent already-installed /
    /// already-up-to-date notices); `None` for channels without such notices.
    idempotent_ok: Option<fn(&str, &str) -> bool>,
    /// Composes the final failure message from (exit status, stderr tail, network hint, subject).
    failure_detail: fn(&std::process::ExitStatus, &str, &str, &str) -> String,
}

/// Official-script / npm failure shape: `"{subject}: {status}; stderr: {tail}{hint}"`.
fn managed_install_failure(
    status: &std::process::ExitStatus,
    tail: &str,
    hint: &str,
    subject: &str,
) -> String {
    format!("{subject}: {status}; stderr: {tail}{hint}")
}

/// brew failure shape: `"{subject} failed (exit {code}): {tail}"`.
fn brew_install_failure(
    status: &std::process::ExitStatus,
    tail: &str,
    _hint: &str,
    subject: &str,
) -> String {
    format!(
        "{subject} failed (exit {}): {tail}",
        status.code().unwrap_or(-1)
    )
}

fn finish_managed_install_timeout(
    install_operations: &InstallOperationStore,
    backend: AgentBackend,
    timeout_message: &str,
) -> Result<()> {
    // 取消与超时同刻到达时，超时臂也必须消费取消标记并按已取消收口：
    // 否则 npm 升级会把超时当普通失败再拉一个镜像安装子进程，且内层先
    // 写入超时错误横幅、外层再改写 outcome，留下自相矛盾的状态。
    if install_operations.lock().take_cancelled(backend) {
        bail!(
            "{INSTALL_CANCELLED_MARKER}{} 安装已取消",
            backend.display_name()
        );
    }
    bail!("{timeout_message}");
}

fn settle_reaped_install_child(
    child_guard: &mut InstallChildGuard,
    process_tree: &crate::platform::process::ManagedProcessTree,
    status: &std::process::ExitStatus,
) {
    child_guard.disarm();
    if !status.success() {
        // The leader is already reaped, so general terminate() is a Unix
        // no-op; reclaim failed-install group survivors once here so they
        // cannot keep running or hold stdout/stderr open past this window.
        let _ = process_tree.reclaim_group_survivors();
    }
}

/// Shared execution skeleton for managed installs. Differences are injected only via [`ManagedInstallStage`]:
/// InstallChildGuard::register → post-spawn cancel recheck → emit_install_progress →
/// InstallOutputReaders::spawn → 600s tokio timeout (diagnostics `<stage>:timeout`, tree kill,
/// guard disarmed after the reap) → finish → diagnostics `<stage>:output` (output tail) →
/// idempotent early success → cancel rewrite and the
/// [`ManagedInstallStage::failure_detail`] bail on the failure exits.
/// Every *reaped* wait-exit arm disarms the child guard at the reap site,
/// before the output tail: the tail is the only remaining await, and it can
/// idle up to IDLE_TIMEOUT while an armed Drop would kill by a possibly
/// recycled token. Failed and timed-out exits then reclaim group survivors
/// once (Unix) / TerminateJobObject (Windows) before the tail so orphaned
/// descendants neither run on nor hold the output pipes. The wait-error arm
/// exits earlier and keeps the guard armed on purpose — the child was never
/// reaped, so a fail-closed reclaim is still what should happen.
#[allow(clippy::too_many_arguments)]
async fn run_managed_install(
    app: &AppHandle,
    backend: AgentBackend,
    operation_id: &str,
    install_children: &Arc<
        parking_lot::Mutex<HashMap<AgentBackend, crate::platform::process::ManagedProcessTree>>,
    >,
    install_operations: &InstallOperationStore,
    mut command: tokio::process::Command,
    stage: ManagedInstallStage,
) -> Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, process_tree) = crate::platform::process::spawn_managed_tokio(command)
        .await
        .with_context(|| stage.spawn_context.clone())?;
    // spawn 后登记进程树供取消命令终止；guard 在任意出口注销，异常出口回收整树。
    let mut child_guard =
        InstallChildGuard::register(install_children, backend, process_tree.clone());
    // 取消可能发生在 spawn 与登记之间：登记后立即补检一次。
    if install_operations.lock().is_cancelled(backend) {
        let _ = process_tree.terminate();
    }
    emit_install_progress(app, backend, "command", &stage.command_line);
    let stdout = child.stdout.take().context(stage.stdout_context)?;
    let stderr = child.stderr.take().context(stage.stderr_context)?;
    let output_readers = InstallOutputReaders::spawn(app, backend, stdout, stderr);
    const TIMEOUT: Duration = Duration::from_secs(600);
    let status = match tokio::time::timeout(TIMEOUT, process_tree.wait(&mut child)).await {
        Ok(result) => {
            let status = result.context(stage.wait_context)?;
            // Reaped: settle before any further await or fallible step, so an
            // abort of this future or a panic inside the output tail can never
            // drop the guard armed on a token the OS may already have handed
            // to an unrelated process group (the unix token is the leader's
            // pid used as the pgid, and a reaped leader with an empty group
            // frees it). The tail below idles up to IDLE_TIMEOUT exactly when
            // a descendant still holds the pipes, which is what keeps that
            // window open — every exit arm therefore disarms here, not after
            // the tail.
            settle_reaped_install_child(&mut child_guard, &process_tree, &status);
            status
        }
        Err(_) => {
            diagnostics::write(
                operation_id,
                &format!("{}:timeout", stage.diag_stage),
                format!("timeout_seconds={}", TIMEOUT.as_secs()),
            );
            let _ = process_tree.terminate();
            let reap = tokio::time::timeout(
                crate::platform::process::REAP_GRACE,
                process_tree.wait(&mut child),
            )
            .await;
            if reap.is_err() {
                log::warn!(
                    "timed-out {} install child was not reaped within grace after tree termination",
                    backend.display_name()
                );
            }
            // The wait reaped the leader: disarm so the Drop never
            // terminates by the now-stale token (the Windows Job Object
            // handle stays valid, but the tree is already gone). Also disarm
            // on grace expiry so Drop cannot fire on a stale token later;
            // the child handle's own kill_on_drop still covers a live child.
            child_guard.disarm();
            let _ = process_tree.reclaim_group_survivors();
            return finish_managed_install_timeout(
                install_operations,
                backend,
                &stage.timeout_message,
            );
        }
    };
    let (stdout, stderr) = output_readers.finish().await;
    diagnostics::write(
        operation_id,
        &format!("{}:output", stage.diag_stage),
        format!(
            "status={status} stdout_tail={} stderr_tail={}",
            output_tail(&stdout, 20),
            output_tail(&stderr, 20)
        ),
    );
    if status.success()
        || stage
            .idempotent_ok
            .is_some_and(|is_done| is_done(&stdout, &stderr))
    {
        // No disarm here: the guard already settled at the reap site above.
        // Deferring it behind the output tail would leave the Drop armed on a
        // possibly recycled token for the whole IDLE_TIMEOUT the tail can
        // idle for.
        return Ok(());
    }
    // Managed-tree cancellation reaches here with a failure status: rewrite to cancelled semantics.
    if install_operations.lock().take_cancelled(backend) {
        bail!(
            "{INSTALL_CANCELLED_MARKER}{} 安装已取消",
            backend.display_name()
        );
    }
    let stderr_tail = output_tail(&stderr, 4);
    // When stderr has no usable content (empty or only system noise like
    // "retry"), give an actionable hint: the official script depends on
    // releases.openai.com / GitHub, so download failures are mostly
    // network-related. The manual-install guidance is generated per agent
    // package name/script (it must not point at codex unconditionally).
    let hint = if stage.failure_hint
        && (stderr_tail.trim().is_empty() || stderr_tail.trim().chars().count() < 8)
    {
        let npm_pkg = npm_package(backend).unwrap_or("");
        let (unix_url, windows_url) = official_script_urls(backend);
        format!(
            "; check the network connection and retry. You can also install manually: npm install -g {npm_pkg}, or run the official install script (macOS/Linux: curl -fsSL {unix_url} | sh; Windows: irm {windows_url} | iex)"
        )
    } else {
        String::new()
    };
    bail!(
        "{}",
        (stage.failure_detail)(&status, &stderr_tail, &hint, &stage.failure_subject)
    );
}

/// Runs the official install script (unix: `curl -fsSL <url> | bash`, Windows: `irm <url> | iex`),
/// 10-minute timeout, with the output tail written to the diagnostics log.
pub(super) async fn run_official_install_script(
    app: &AppHandle,
    backend: AgentBackend,
    operation_id: &str,
    install_children: &Arc<
        parking_lot::Mutex<HashMap<AgentBackend, crate::platform::process::ManagedProcessTree>>,
    >,
    install_operations: &InstallOperationStore,
) -> Result<()> {
    let (unix_url, windows_url) = official_script_urls(backend);
    if unix_url.is_empty() {
        bail!("{} 不支持官方脚本安装", backend.display_name());
    }
    let mut command = crate::platform::process::install_script_command(unix_url, windows_url);
    if backend == AgentBackend::CodexAcp {
        // The official OpenAI script installs latest by default; non-interactive mode avoids the desktop app waiting on a background PATH-conflict prompt.
        command.env("CODEX_NON_INTERACTIVE", "1");
    }
    let command_line = if crate::platform::capabilities::is_windows() {
        format!("irm {windows_url} | iex")
    } else {
        format!("curl -fsSL {unix_url} | bash")
    };
    run_managed_install(
        app,
        backend,
        operation_id,
        install_children,
        install_operations,
        command,
        ManagedInstallStage {
            diag_stage: "script",
            command_line,
            spawn_context: format!("failed to spawn {} install script", backend.display_name()),
            stdout_context: "failed to read install script stdout",
            stderr_context: "failed to read install script stderr",
            wait_context: "failed to wait for install script process",
            timeout_message: format!(
                "{} install script did not finish within 10 minutes; check the network and retry",
                backend.display_name()
            ),
            failure_subject: format!("{} install script exited", backend.display_name()),
            failure_hint: true,
            idempotent_ok: None,
            failure_detail: managed_install_failure,
        },
    )
    .await
}
/// [`ManagedInstallStage`] description for a single npm global upgrade
/// attempt: the official-source run and the npmmirror mirror retry share one
/// copy, with only the mirror flag changing the diagnostics prefix, command
/// line, and timeout text — this avoids two hand-written structs drifting
/// apart as fields are added or removed.
fn npm_upgrade_stage(backend: AgentBackend, mirror: bool) -> ManagedInstallStage {
    let (diag_stage, upgrade_kind): (&'static str, &'static str) = if mirror {
        ("npm-mirror", "npm mirror upgrade")
    } else {
        ("npm", "npm global upgrade")
    };
    ManagedInstallStage {
        diag_stage,
        // Keep the display consistent with the real arguments (npm_upgrade_args'
        // `pkg@latest`) so the command shown in the progress panel can be
        // reproduced verbatim.
        command_line: if mirror {
            format!(
                "npm install -g {}@latest --registry={NPM_MIRROR_REGISTRY}",
                npm_package(backend).unwrap_or("")
            )
        } else {
            format!(
                "npm install -g {}@latest",
                npm_package(backend).unwrap_or("")
            )
        },
        spawn_context: format!("failed to spawn {upgrade_kind}"),
        stdout_context: if mirror {
            "failed to read npm mirror stdout"
        } else {
            "failed to read npm stdout"
        },
        stderr_context: if mirror {
            "failed to read npm mirror stderr"
        } else {
            "failed to read npm stderr"
        },
        wait_context: if mirror {
            "failed to wait for npm mirror upgrade process"
        } else {
            "failed to wait for npm global upgrade process"
        },
        timeout_message: format!(
            "{} {upgrade_kind} did not finish within 10 minutes; check the network and retry",
            backend.display_name()
        ),
        failure_subject: format!("{upgrade_kind} of {} exited", backend.display_name()),
        failure_hint: false,
        idempotent_ok: None,
        failure_detail: managed_install_failure,
    }
}

/// Runs `npm install -g <pkg>@latest` as a global upgrade (npm.cmd via cmd on
/// Windows), 10-minute timeout, with the output tail written to the
/// diagnostics log. On failure (and not user-cancelled), retries once against
/// the npmmirror China mirror: registry.npmjs.org is frequently unreachable on
/// Chinese networks. The flag is per-invocation only — the user's npm
/// configuration is never written or modified (npm still reads its own config
/// for prefix/cache/auth as usual). npm installs have no app-side artifact
/// pin; integrity on this path rests on TLS plus the mirror's registry-sync
/// fidelity.
pub(super) async fn run_npm_global_upgrade(
    app: &AppHandle,
    backend: AgentBackend,
    operation_id: &str,
    install_children: &Arc<
        parking_lot::Mutex<HashMap<AgentBackend, crate::platform::process::ManagedProcessTree>>,
    >,
    install_operations: &InstallOperationStore,
) -> Result<()> {
    let args = npm_upgrade_args(backend)
        .with_context(|| format!("{} 不支持 npm 全局升级", backend.display_name()))?;
    let npm = npm_executable().context("未检测到 npm，无法通过 npm 全局升级")?;
    let mut command = crate::platform::process::external_tokio_command(&npm);
    command.args(&args);
    let first = run_managed_install(
        app,
        backend,
        operation_id,
        install_children,
        install_operations,
        command,
        npm_upgrade_stage(backend, false),
    )
    .await;
    let primary = match first {
        Ok(()) => return Ok(()),
        Err(primary) => primary,
    };
    // A user-initiated cancel is not a source failure: do not retry via the
    // mirror (otherwise the install would keep running after the cancel).
    if format!("{primary:#}").contains(INSTALL_CANCELLED_MARKER) {
        return Err(primary);
    }
    diagnostics::write(
        operation_id,
        "npm:mirror_retry",
        format!("primary failed, retrying via {NPM_MIRROR_REGISTRY}: {primary:#}"),
    );
    let mut mirror_command = crate::platform::process::external_tokio_command(&npm);
    mirror_command.args(&args);
    mirror_command.arg(format!("--registry={NPM_MIRROR_REGISTRY}"));
    run_managed_install(
        app,
        backend,
        operation_id,
        install_children,
        install_operations,
        mirror_command,
        npm_upgrade_stage(backend, true),
    )
    .await
    // Keep the causal chain of the first error when the mirror retry also
    // fails: reporting only the mirror error would hide first failures
    // unrelated to the network (EACCES, disk full) in the diagnostics log.
    // A user-initiated cancel during the mirror attempt is likewise not a
    // "mirror source failure": propagate the cancel semantics as-is instead
    // of concatenating it with the first source error (otherwise the cancel
    // would be misreported as a double network failure).
    .map_err(|mirror_error| {
        if format!("{mirror_error:#}").contains(INSTALL_CANCELLED_MARKER) {
            mirror_error
        } else {
            mirror_error.context(format!("first npm registry error: {primary:#}"))
        }
    })
}

/// brew's idempotent notices do not count as failure: install reports already installed, upgrade reports already
/// up-to-date.
fn brew_already_done(stdout: &str, stderr: &str) -> bool {
    ["already installed", "already up-to-date"]
        .iter()
        .any(|marker| stdout.contains(marker) || stderr.contains(marker))
}

/// Homebrew install/upgrade: builds the brew command and delegates execution to the shared
/// [`run_managed_install`] skeleton (600s timeout — brew previously had none, so a hang would hold the
/// install mutex guard forever — idempotent already-installed/up-to-date pass-through via
/// [`brew_already_done`], cancel rewrite, and the `"{description} 失败 (exit N)"` failure shape via
/// [`brew_install_failure`]). `upgrade_via_homebrew` keeps the decision logic such as source detection
/// and only delegates subprocess execution.
pub(super) async fn run_brew_install(
    app: &AppHandle,
    backend: AgentBackend,
    operation_id: &str,
    install_children: &Arc<
        parking_lot::Mutex<HashMap<AgentBackend, crate::platform::process::ManagedProcessTree>>,
    >,
    install_operations: &InstallOperationStore,
    args: &[&str],
    command_description: &str,
) -> Result<()> {
    let mut command = tokio::process::Command::new(platform::brew_bin());
    command.args(args);
    run_managed_install(
        app,
        backend,
        operation_id,
        install_children,
        install_operations,
        command,
        ManagedInstallStage {
            diag_stage: "homebrew",
            command_line: command_description.to_string(),
            // Separate process group: killed as a group on cancel so brew-spawned processes are not orphaned.
            spawn_context: "failed to spawn Homebrew".to_string(),
            stdout_context: "failed to read Homebrew stdout",
            stderr_context: "failed to read Homebrew stderr",
            wait_context: "failed to wait for Homebrew process",
            timeout_message: "Homebrew install did not finish within 10 minutes; please retry"
                .to_string(),
            failure_subject: command_description.to_string(),
            failure_hint: false,
            idempotent_ok: Some(brew_already_done),
            failure_detail: brew_install_failure,
        },
    )
    .await
}
pub(super) fn output_tail(output: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = output.lines().collect();
    lines[lines.len().saturating_sub(max_lines)..].join(" / ")
}
pub(super) fn nonempty_file(path: &Path) -> bool {
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}
pub(super) fn codex_upgrade_required(message: &str) -> bool {
    message
        .to_ascii_lowercase()
        .contains("requires a newer version of codex")
}
pub(super) fn installed_node_version(node: &Path) -> Option<String> {
    command_version_output(node).map(|version| version.trim_start_matches('v').to_string())
}
pub(super) fn node_major_version(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn failed_install_reclaims_orphaned_group_survivors_before_pipe_finish() {
        use crate::platform::process::tests::{FixturePidCleanup, fixture_pid_gone};
        if crate::platform::capabilities::is_windows() {
            return;
        }
        use tokio::io::AsyncReadExt as _;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let pid_path = directory.path().join("grandchild.pid");
            let children = Arc::new(parking_lot::Mutex::new(HashMap::new()));
            let backend = AgentBackend::ClaudeAcp;
            let mut command = tokio::process::Command::new("sh");
            command
                .args([
                    "-c",
                    "sleep 30 & echo $! > \"$1\"; exit 9",
                    "sh",
                    pid_path.to_str().unwrap(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (mut child, process_tree) = crate::platform::process::spawn_managed_tokio(command)
                .await
                .unwrap();
            let mut stdout = child.stdout.take().unwrap();
            let mut stderr = child.stderr.take().unwrap();
            let mut child_guard =
                InstallChildGuard::register(&children, backend, process_tree.clone());
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let grandchild_pid: i32 = loop {
                if let Ok(text) = std::fs::read_to_string(&pid_path) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        break pid;
                    }
                }
                assert!(std::time::Instant::now() < deadline, "grandchild pid file");
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let _cleanup = FixturePidCleanup::new(grandchild_pid);
            let status = process_tree.wait(&mut child).await.unwrap();
            assert!(!status.success());
            settle_reaped_install_child(&mut child_guard, &process_tree, &status);

            assert!(
                !child_guard.armed && children.lock().is_empty(),
                "failure settle must disarm and unregister before the pipe tail"
            );
            let drained = tokio::time::timeout(Duration::from_secs(5), async {
                let mut out = Vec::new();
                let mut err = Vec::new();
                let (a, b) =
                    tokio::join!(stdout.read_to_end(&mut out), stderr.read_to_end(&mut err));
                a.and(b).map(|_| ())
            })
            .await;
            let pipe_eof_ok = drained.is_ok_and(|result| result.is_ok());
            let survivor_dead = fixture_pid_gone(grandchild_pid);
            assert!(
                pipe_eof_ok && survivor_dead && !child_guard.armed && children.lock().is_empty(),
                "failed install left group survivors behind after reap+disarm: \
                 pipe_eof_ok={pipe_eof_ok} survivor_dead={survivor_dead}"
            );
        });
    }

    #[test]
    fn successful_install_settle_disarms_without_killing_group_survivors() {
        use crate::platform::process::tests::{
            FixturePidCleanup, fixture_pid_gone, kill_fixture_pid,
        };
        if crate::platform::capabilities::is_windows() {
            return;
        }

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let directory = tempfile::tempdir().unwrap();
            let pid_path = directory.path().join("success-grandchild.pid");
            let children = Arc::new(parking_lot::Mutex::new(HashMap::new()));
            let backend = AgentBackend::ClaudeAcp;
            let mut command = tokio::process::Command::new("sh");
            command
                .args([
                    "-c",
                    "sleep 30 & echo $! > \"$1\"; exit 0",
                    "sh",
                    pid_path.to_str().unwrap(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let (mut child, process_tree) = crate::platform::process::spawn_managed_tokio(command)
                .await
                .unwrap();
            let mut child_guard =
                InstallChildGuard::register(&children, backend, process_tree.clone());
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            let grandchild_pid: i32 = loop {
                if let Ok(text) = std::fs::read_to_string(&pid_path) {
                    if let Ok(pid) = text.trim().parse::<i32>() {
                        break pid;
                    }
                }
                assert!(std::time::Instant::now() < deadline, "grandchild pid file");
                tokio::time::sleep(Duration::from_millis(10)).await;
            };
            let _cleanup = FixturePidCleanup::new(grandchild_pid);
            let status = process_tree.wait(&mut child).await.unwrap();
            assert!(status.success());
            settle_reaped_install_child(&mut child_guard, &process_tree, &status);
            drop(child_guard);

            tokio::time::sleep(Duration::from_millis(150)).await;
            assert!(
                !fixture_pid_gone(grandchild_pid),
                "successful install settle must not kill surviving group members"
            );
            assert!(!children.lock().contains_key(&backend));

            kill_fixture_pid(grandchild_pid);
            let kill_deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !fixture_pid_gone(grandchild_pid) && std::time::Instant::now() < kill_deadline {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            assert!(fixture_pid_gone(grandchild_pid));
        });
    }

    #[test]
    pub(super) fn managed_path_is_versioned() {
        let path = managed_adapter_path().to_string_lossy().into_owned();
        assert!(path.contains(CODEX_ACP_VERSION));
        assert!(path.contains("codex-acp"));
    }

    #[test]
    pub(super) fn node_version_parser_requires_a_major() {
        assert_eq!(node_major_version("20.18.1"), Some(20));
        assert_eq!(node_major_version("v20.18.1"), None);
        assert_eq!(node_major_version("unknown"), None);
    }

    #[test]
    pub(super) fn claude_native_runtime_is_explicit_for_supported_platforms() {
        assert_eq!(
            claude_native_runtime("macos", "aarch64", false),
            Some(("claude-agent-sdk-darwin-arm64".to_string(), "claude"))
        );
        assert_eq!(
            claude_native_runtime("macos", "x86_64", false),
            Some(("claude-agent-sdk-darwin-x64".to_string(), "claude"))
        );
        assert_eq!(
            claude_native_runtime("windows", "x86_64", false),
            Some(("claude-agent-sdk-win32-x64".to_string(), "claude.exe"))
        );
        assert_eq!(
            claude_native_runtime("linux", "aarch64", true),
            Some(("claude-agent-sdk-linux-arm64-musl".to_string(), "claude"))
        );
        assert_eq!(claude_native_runtime("freebsd", "x86_64", false), None);
        assert_eq!(claude_native_runtime("windows", "riscv64", false), None);
    }

    #[test]
    pub(super) fn empty_adapter_file_is_not_treated_as_installed() {
        let root =
            std::env::temp_dir().join(format!("pinvou3-codex-adapter-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create adapter test directory");
        let adapter = root.join("codex-acp.js");
        std::fs::File::create(&adapter).expect("empty adapter");
        assert!(!nonempty_file(&adapter));
        std::fs::write(&adapter, "console.log('ok');").expect("write adapter");
        assert!(nonempty_file(&adapter));
        std::fs::remove_dir_all(root).expect("cleanup adapter test directory");
    }

    #[test]
    pub(super) fn status_serializes_install_contract_fields() {
        let status = CodexAcpStatus {
            agent_id: "codex",
            agent_name: "Codex",
            version: Some("0.146.0".to_string()),
            latest_version: Some("0.147.0".to_string()),
            installed: false,
            update_available: true,
            update_required: true,
            bridge_ready: false,
            node_supported: false,
            codex_available: false,
            runtime_source: None,
            min_version: MIN_CODEX_VERSION,
            install_action: "official_script",
            install_source: Some("npm".to_string()),
            authenticated: false,
            login_in_progress: false,
            login_url: None,
            login_code: None,
            login_input_required: false,
            installing: false,
            error: None,
            install_command: None,
            install_latest_line: None,
            install_finished: None,
            setup_hint: None,
        };
        let value = serde_json::to_value(&status).expect("serialize CodexAcpStatus");
        assert_eq!(value["version"], json!("0.146.0"));
        assert_eq!(value["latest_version"], json!("0.147.0"));
        assert_eq!(value["min_version"], json!(MIN_CODEX_VERSION));
        assert_eq!(value["install_action"], json!("official_script"));
        assert_eq!(value["install_source"], json!("npm"));
        assert_eq!(value["update_available"], json!(true));
        assert_eq!(value["update_required"], json!(true));
        // The outcome is absent from serialization by default
        // (skip_serializing_if); when present it carries ok/cancelled, and a
        // failed (non-cancelled) outcome adds this run's error chain (skipped
        // on success/cancellation).
        assert!(value.get("install_finished").is_none());
        let mut finished = status.clone();
        finished.install_finished = Some(install_outcome_for_result(true, false, None));
        let value = serde_json::to_value(&finished).expect("serialize install_finished");
        assert_eq!(
            value["install_finished"],
            json!({ "ok": true, "cancelled": false })
        );
        let mut failed = status.clone();
        failed.install_finished = Some(install_outcome_for_result(
            false,
            false,
            Some("npm install failed: EBUSY"),
        ));
        let value = serde_json::to_value(&failed).expect("serialize failed install_finished");
        assert_eq!(
            value["install_finished"],
            json!({ "ok": false, "cancelled": false, "error": "npm install failed: EBUSY" })
        );

        let mut cli_ready_without_bridge = status.clone();
        cli_ready_without_bridge.codex_available = true;
        cli_ready_without_bridge.update_available = false;
        cli_ready_without_bridge.update_required = false;
        assert!(
            latest::ensure_agent_cli_ready(AgentBackend::CodexAcp, &cli_ready_without_bridge)
                .is_ok(),
            "Codex CLI installation must not fail solely because its bundled bridge is unavailable"
        );
        cli_ready_without_bridge.update_required = true;
        assert!(
            latest::ensure_agent_cli_ready(AgentBackend::CodexAcp, &cli_ready_without_bridge)
                .is_err()
        );
        cli_ready_without_bridge.update_required = false;
        cli_ready_without_bridge.update_available = true;
        assert!(
            latest::ensure_agent_cli_ready(AgentBackend::CodexAcp, &cli_ready_without_bridge)
                .is_ok(),
            "advisory latest upgrade must not fail the install when the package manager lags behind"
        );
    }

    /// Outcome mapping: success passes through as ok; on failure the cancel
    /// marker in the error chain distinguishes "cancelled" from "failed"
    /// (same verdict as the wait side and the frontend, no Chinese-copy
    /// substring matching). A cancel armed but not yet consumed at record
    /// time (a preflight-window cancel whose natural failure won the race)
    /// counts as cancelled too. Failure (non-cancelled) carries this run's
    /// error chain for the cross-mount heal to echo.
    #[test]
    pub(super) fn install_outcome_maps_success_and_cancellation() {
        assert_eq!(
            install_outcome_for_result(true, false, None),
            InstallFinishedInfo {
                ok: true,
                cancelled: false,
                error: None
            }
        );
        assert_eq!(
            install_outcome_for_result(true, true, None),
            InstallFinishedInfo {
                ok: true,
                cancelled: false,
                error: None
            },
            "a cancel that lost the race to a successful exit is not an outcome"
        );
        assert_eq!(
            install_outcome_for_result(false, false, Some("install_cancelled:kimi 安装已取消")),
            InstallFinishedInfo {
                ok: false,
                cancelled: true,
                error: None
            }
        );
        assert_eq!(
            install_outcome_for_result(false, true, Some("preflight registry unreachable")),
            InstallFinishedInfo {
                ok: false,
                cancelled: true,
                error: None
            },
            "a still-armed marker at record time is a preflight-window cancel"
        );
        assert_eq!(
            install_outcome_for_result(false, false, Some("npm install failed: EBUSY")),
            InstallFinishedInfo {
                ok: false,
                cancelled: false,
                error: Some("npm install failed: EBUSY".to_string())
            }
        );
        assert_eq!(
            install_outcome_for_result(false, false, None),
            InstallFinishedInfo {
                ok: false,
                cancelled: false,
                error: None
            }
        );
    }

    /// Cancellation settlement: the returned error must classify the same
    /// way as the recorded outcome. The critical case is a preflight-window
    /// cancel whose natural failure won the race (armed marker + unmarked
    /// error): the outcome says cancelled, so the initiating caller must see
    /// a marker-carrying cancelled error — the frontend's catch would
    /// otherwise pin the card on failed + red error while every other
    /// surface (status.install_finished, the heal, the wait side) reports a
    /// cancellation. Pre-marked cancel errors, successes, and plain failures
    /// pass through unchanged.
    #[test]
    pub(super) fn install_settlement_returns_recorded_cancellation() {
        let (outcome, returned) = settle_install_result(
            false,
            true,
            Some("preflight registry unreachable"),
            AgentBackend::KimiAcp,
        );
        assert_eq!(
            outcome,
            InstallFinishedInfo {
                ok: false,
                cancelled: true,
                error: None
            }
        );
        assert_eq!(
            returned.as_deref(),
            Some("install_cancelled:Kimi 安装已取消"),
            "the return value must carry the cancellation classification the outcome recorded"
        );
        // An error that already carries the marker classifies by itself: no
        // rewrite (the original chain keeps its own wording).
        let (outcome, returned) = settle_install_result(
            false,
            false,
            Some("install_cancelled:kimi 安装已取消"),
            AgentBackend::KimiAcp,
        );
        assert_eq!(
            outcome,
            InstallFinishedInfo {
                ok: false,
                cancelled: true,
                error: None
            }
        );
        assert_eq!(returned, None, "a pre-marked cancel error needs no rewrite");
        // A cancel that lost the race to a successful exit is not a
        // cancellation on either side.
        let (outcome, returned) = settle_install_result(true, true, None, AgentBackend::KimiAcp);
        assert_eq!(
            outcome,
            InstallFinishedInfo {
                ok: true,
                cancelled: false,
                error: None
            }
        );
        assert_eq!(returned, None);
        // A plain failure is neither cancelled nor rewritten: the outcome
        // carries the error chain, and the caller sees the original error.
        let (outcome, returned) = settle_install_result(
            false,
            false,
            Some("npm install failed: EBUSY"),
            AgentBackend::KimiAcp,
        );
        assert_eq!(
            outcome,
            InstallFinishedInfo {
                ok: false,
                cancelled: false,
                error: Some("npm install failed: EBUSY".to_string())
            }
        );
        assert_eq!(returned, None);
    }

    #[test]
    pub(super) fn install_source_follows_path_of_cli_in_use() {
        // 多份并存时以「正在使用的这份」的路径为准，避免升级打到另一份：
        // 路径命中 brew 前缀且 brew 确认已装 → brew；npm 全局根同理。
        assert_eq!(
            finalize_install_source(true, true, false, false),
            Some("brew")
        );
        assert_eq!(
            finalize_install_source(false, false, true, true),
            Some("npm")
        );
        // 路径命中但包管理器查无此包（如手动拷贝进前缀目录）→ 不冒认，继续回退。
        assert_eq!(
            finalize_install_source(true, false, false, true),
            Some("npm")
        );
        assert_eq!(finalize_install_source(true, false, false, false), None);
        // 路径无法判定时回退包管理器全局查询（维持原行为）。
        assert_eq!(
            finalize_install_source(false, true, false, false),
            Some("brew")
        );
        assert_eq!(
            finalize_install_source(false, false, false, true),
            Some("npm")
        );
        assert_eq!(finalize_install_source(false, false, false, false), None);
    }

    #[test]
    pub(super) fn npm_global_path_matches_platform_layout() {
        let root = Path::new("/home/user/.nvm/versions/node/v22.0.0");
        assert!(path_in_npm_global(
            &root.join("bin").join("claude"),
            root,
            false
        ));
        assert!(!path_in_npm_global(
            &root
                .join("lib")
                .join("node_modules")
                .join(".bin")
                .join("claude"),
            root,
            false
        ));
        assert!(!path_in_npm_global(
            Path::new("/usr/local/bin/claude"),
            root,
            false
        ));
        let win_root = Path::new("C:\\Users\\u\\AppData\\Roaming\\npm");
        assert!(path_in_npm_global(
            &win_root.join("claude.cmd"),
            win_root,
            true
        ));
        assert!(!path_in_npm_global(
            Path::new("C:\\tools\\claude.cmd"),
            win_root,
            true
        ));
    }

    #[test]
    pub(super) fn install_action_follows_detected_install_source() {
        // brew source always maps to brew_upgrade.
        assert_eq!(
            install_action_for(Some("brew"), false, true),
            "brew_upgrade"
        );
        // npm source with an executable npm maps to npm_upgrade.
        assert_eq!(install_action_for(Some("npm"), true, true), "npm_upgrade");
        // 官方脚本优先（原设计）：script/未知来源/首次安装（None）即使 npm
        // 可用也走官方脚本；npm 仅作为 npm 来源的升级通道；npm 不可用或脚本
        // 不支持时依次回退脚本/手动。
        assert_eq!(
            install_action_for(Some("script"), true, true),
            "official_script"
        );
        assert_eq!(install_action_for(None, true, true), "official_script");
        assert_eq!(install_action_for(Some("npm"), true, true), "npm_upgrade");
        assert_eq!(
            install_action_for(Some("script"), false, true),
            "official_script"
        );
        assert_eq!(install_action_for(None, false, true), "official_script");
        assert_eq!(
            install_action_for(Some("npm"), false, true),
            "official_script"
        );
        assert_eq!(install_action_for(None, false, false), "manual");
    }

    #[test]
    pub(super) fn install_action_override_accepts_only_known_actions() {
        for action in [
            "none",
            "brew_upgrade",
            "npm_upgrade",
            "official_script",
            "manual",
        ] {
            assert_eq!(parse_install_action(action).unwrap(), action);
        }
        assert!(parse_install_action("brew").is_err());
        assert!(parse_install_action("").is_err());
        assert!(parse_install_action("managed").is_err());
        assert!(parse_install_action(concat!("managed_", "download")).is_err());
    }

    #[test]
    pub(super) fn installing_state_is_isolated_per_agent() {
        let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
        let claude = AgentInstallGuard::try_start(&operations, AgentBackend::ClaudeAcp)
            .expect("Claude install should start");

        assert!(operations.lock().is_active(AgentBackend::ClaudeAcp));
        assert!(!operations.lock().is_active(AgentBackend::CodexAcp));
        assert!(!operations.lock().is_active(AgentBackend::KimiAcp));
        assert!(
            AgentInstallGuard::try_start(&operations, AgentBackend::ClaudeAcp).is_none(),
            "the same Agent must remain mutually exclusive"
        );

        let codex = AgentInstallGuard::try_start(&operations, AgentBackend::CodexAcp)
            .expect("a different Agent should not share Claude's install lock");
        assert!(operations.lock().is_active(AgentBackend::CodexAcp));

        drop(claude);
        assert!(!operations.lock().is_active(AgentBackend::ClaudeAcp));
        assert!(operations.lock().is_active(AgentBackend::CodexAcp));
        drop(codex);
        assert!(!operations.lock().is_active(AgentBackend::CodexAcp));
    }

    #[test]
    pub(super) fn cancellation_between_start_and_tree_registration_is_not_lost() {
        let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
        let backend = AgentBackend::ClaudeAcp;
        // A marker left by an already-finished operation is consumed at the
        // install_agent entry, before the active window opens — that is where
        // stale markers are cleared, never inside begin().
        operations.lock().arm_cancel(backend);
        assert!(operations.lock().take_cancelled(backend));
        assert!(!operations.lock().is_cancelled(backend));

        let (started_tx, started_rx) = std::sync::mpsc::sync_channel(0);
        let (continue_tx, continue_rx) = std::sync::mpsc::sync_channel(0);
        let worker_operations = operations.clone();
        let worker = std::thread::spawn(move || {
            let guard = AgentInstallGuard::try_start(&worker_operations, backend)
                .expect("operation should start");
            assert!(worker_operations.lock().is_active(backend));
            started_tx.send(()).expect("publish start checkpoint");

            // This checkpoint represents the gap before spawn/register. The
            // cancelling thread must be able to mark this active operation
            // even though there is not yet a managed process tree to kill.
            continue_rx.recv().expect("resume installer");
            assert!(
                worker_operations.lock().is_cancelled(backend),
                "a cancellation observed after start must never be cleared"
            );
            drop(guard);
        });

        started_rx
            .recv()
            .expect("installer reached start checkpoint");
        assert!(operations.lock().request_cancel(backend));
        continue_tx
            .send(())
            .expect("resume installer after cancellation");
        worker.join().expect("installer thread should finish");

        assert!(!operations.lock().is_active(backend));
        assert!(!operations.lock().is_cancelled(backend));
    }

    /// A cancel armed in the preflight window — the active window is already
    /// registered, the external command's guard has not started yet, and there
    /// is no process tree to terminate — must survive the operation start. The
    /// spawn-time recheck in run_managed_install and the record-time
    /// consumption are the only places allowed to consume it; clearing it
    /// while publishing active would silently drop the user's cancel and let
    /// the install run to completion (review lane L15).
    #[test]
    pub(super) fn preflight_cancellation_survives_the_operation_start() {
        let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
        let backend = AgentBackend::ClaudeAcp;
        // Preflight window: no external command is active, so
        // cancel_agent_install arms the marker without a tree to kill.
        assert!(!operations.lock().is_active(backend));
        operations.lock().arm_cancel(backend);
        assert!(operations.lock().is_cancelled(backend));

        let guard = AgentInstallGuard::try_start(&operations, backend).expect("should start");
        assert!(
            operations.lock().is_cancelled(backend),
            "a preflight-window cancel must still be visible to the spawn-time \
             recheck after the operation starts"
        );
        // The spawn-time recheck consumes it and terminates the tree; the
        // failure exit then rewrites the run to cancelled.
        assert!(operations.lock().take_cancelled(backend));
        drop(guard);
        assert!(!operations.lock().is_active(backend));
        assert!(!operations.lock().is_cancelled(backend));
    }

    #[test]
    fn timeout_arm_consumes_cancel_marker_for_cancelled_outcome() {
        let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
        let backend = AgentBackend::CodexAcp;
        operations.lock().arm_cancel(backend);
        let error = finish_managed_install_timeout(&operations, backend, "stage timed out")
            .expect_err("cancelled timeout must bail");
        let text = error.to_string();
        assert!(
            text.starts_with(INSTALL_CANCELLED_MARKER),
            "cancel must win over the timeout outcome label: {text}"
        );
        assert!(!text.contains("stage timed out"));
        assert!(
            !operations.lock().is_cancelled(backend),
            "timeout outcome must consume the cancel marker exactly once"
        );

        let error = finish_managed_install_timeout(&operations, backend, "stage timed out")
            .expect_err("uncancelled timeout must bail");
        assert_eq!(error.to_string(), "stage timed out");
    }

    #[test]
    fn managed_install_cancel_fixture() {
        if std::env::var_os("PINVOU_INSTALL_CANCEL_FIXTURE").is_some() {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
    }

    fn owned_install_fixture() -> tokio::process::Command {
        let mut command =
            crate::platform::process::HiddenTokioCommand::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "features::codex_acp::install::tests::managed_install_cancel_fixture",
                "--nocapture",
            ])
            .env("PINVOU_INSTALL_CANCEL_FIXTURE", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        command
    }

    /// round-11 审：disarm 必须当场注销注册表条目（base `settle_reaped` 的
    /// 纪律）。条目若存活到 output-tail（可空闲至 IDLE_TIMEOUT），tail 期间
    /// 的取消命令会捕获过期 token，Unix 侧 `kill(-pgid)` 命中被操作系统
    /// 重新分配的无关进程组。变异检测：把 disarm 改回只压 armed 旗标时，
    /// disarm 后的捕获从 None 变回 Some，本钉变红。
    #[test]
    fn disarmed_guard_unregisters_so_late_cancel_captures_nothing() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
            let children = Arc::new(parking_lot::Mutex::new(HashMap::new()));
            let backend = AgentBackend::ClaudeAcp;
            let _operation = AgentInstallGuard::try_start(&operations, backend).unwrap();
            let (mut child, tree) =
                crate::platform::process::spawn_managed_tokio(owned_install_fixture())
                    .await
                    .unwrap();
            let mut registration = InstallChildGuard::register(&children, backend, tree);
            let before = capture_cancelled_install_tree(&operations, &children, backend)
                .unwrap()
                .expect("armed 注册期取消必须捕获到树");
            registration.disarm();
            drop(registration);
            let after = capture_cancelled_install_tree(&operations, &children, backend).unwrap();
            assert!(
                after.is_none(),
                "disarm 后 tail 窗口的取消不得再捕获过期 token"
            );
            // 与 late_cancel 同款收尾：captured 副本仍是第一终结者。
            before.terminate().unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), child.wait())
                .await
                .unwrap()
                .unwrap();
        });
    }

    #[test]
    fn late_cancel_terminates_only_captured_old_install_tree() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
            let children = Arc::new(parking_lot::Mutex::new(HashMap::new()));
            let backend = AgentBackend::ClaudeAcp;
            let old_operation = AgentInstallGuard::try_start(&operations, backend).unwrap();
            let (mut old_child, old_tree) =
                crate::platform::process::spawn_managed_tokio(owned_install_fixture())
                    .await
                    .unwrap();
            let mut old_registration = InstallChildGuard::register(&children, backend, old_tree);
            let captured = capture_cancelled_install_tree(&operations, &children, backend)
                .unwrap()
                .unwrap();
            // Keep the captured handle as the first terminator, after registry turnover.
            old_registration.disarm();
            drop(old_registration);
            drop(old_operation);
            let new_operation = AgentInstallGuard::try_start(&operations, backend).unwrap();
            let (mut new_child, new_tree) =
                crate::platform::process::spawn_managed_tokio(owned_install_fixture())
                    .await
                    .unwrap();
            let new_registration =
                InstallChildGuard::register(&children, backend, new_tree.clone());
            captured.terminate().unwrap();
            let old_status =
                tokio::time::timeout(std::time::Duration::from_secs(5), old_child.wait())
                    .await
                    .unwrap()
                    .unwrap();
            assert!(!old_status.success());
            assert!(
                new_child.try_wait().unwrap().is_none(),
                "late old cancellation killed the successor"
            );
            assert!(!operations.lock().is_cancelled(backend));
            new_tree.terminate().unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(5), new_child.wait())
                .await
                .unwrap()
                .unwrap();
            drop(new_registration);
            drop(new_operation);
        });
    }

    #[test]
    fn aborted_install_future_reclaims_orphans_but_success_disarm_preserves_them() {
        use crate::platform::process::tests::{BoundFixtureProcess, consumer_orphan_fixture};
        if !BoundFixtureProcess::supported() {
            eprintln!("Windows native identity regression unsupported on this host");
            return;
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for normal_success in [false, true] {
            runtime.block_on(async {
                let directory = tempfile::tempdir().unwrap();
                let marker = directory.path().join("consumer-orphan");
                let operations =
                    Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
                let children = Arc::new(parking_lot::Mutex::new(HashMap::new()));
                let worker_ops = operations.clone();
                let worker_children = children.clone();
                let worker_marker = marker.clone();
                let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
                let worker = tokio::spawn(async move {
                    let _operation =
                        AgentInstallGuard::try_start(&worker_ops, AgentBackend::ClaudeAcp).unwrap();
                    let mode = if normal_success {
                        "consumer_success_root"
                    } else {
                        "descendant_wait"
                    };
                    let (mut child, tree) = crate::platform::process::spawn_managed_tokio(
                        consumer_orphan_fixture(mode, &worker_marker),
                    )
                    .await
                    .unwrap();
                    let mut guard = InstallChildGuard::register(
                        &worker_children,
                        AgentBackend::ClaudeAcp,
                        tree,
                    );
                    if normal_success {
                        assert!(child.wait().await.unwrap().success());
                        guard.disarm();
                    }
                    ready_tx.send(()).unwrap();
                    if normal_success {
                        return;
                    }
                    // Real waiting consumer future: abort drops its armed
                    // production guard, not an explicit terminate in the test.
                    let _ = child.wait().await;
                });
                ready_rx.await.unwrap();
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
                // running is written after the complete PID file, so identity
                // binding never races file creation with its first write.
                while !marker.with_extension("running").exists() {
                    assert!(std::time::Instant::now() < deadline);
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                let pid = std::fs::read_to_string(marker.with_extension("pid"))
                    .unwrap()
                    .trim()
                    .parse()
                    .unwrap();
                let identity = BoundFixtureProcess::bind(pid).unwrap().unwrap();
                std::fs::write(marker.with_extension("identity-bound"), b"bound").unwrap();
                if normal_success {
                    worker.await.unwrap();
                    assert!(
                        !identity.exited(std::time::Duration::ZERO),
                        "normal disarm killed a successful descendant"
                    );
                    // The pinned handle prevents PID reuse during isolated fixture cleanup.
                    identity
                        .terminate()
                        .expect("terminate the successful install fixture");
                    assert!(identity.exited(std::time::Duration::from_secs(5)));
                } else {
                    while !marker.with_extension("intermediary-exited").exists() {
                        assert!(std::time::Instant::now() < deadline);
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                    worker.abort();
                    assert!(worker.await.unwrap_err().is_cancelled());
                    assert!(
                        identity.exited(std::time::Duration::from_secs(5)),
                        "aborted consumer leaked an orphaned descendant"
                    );
                }
                assert!(!operations.lock().is_active(AgentBackend::ClaudeAcp));
                assert!(children.lock().is_empty());
            });
        }
    }

    #[test]
    fn cancel_holds_operation_ownership_until_tree_capture() {
        let operations = Arc::new(parking_lot::Mutex::new(InstallOperationState::default()));
        let children = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let backend = AgentBackend::ClaudeAcp;
        let operation = AgentInstallGuard::try_start(&operations, backend).unwrap();
        let children_lock = children.lock();
        let worker_operations = operations.clone();
        let worker_children = children.clone();
        let (boundary_tx, boundary_rx) = std::sync::mpsc::sync_channel(0);
        let (continue_tx, continue_rx) = std::sync::mpsc::sync_channel(0);
        let worker = std::thread::spawn(move || {
            capture_cancelled_install_tree_at_boundary(
                &worker_operations,
                &worker_children,
                backend,
                || {
                    boundary_tx.send(()).unwrap();
                    continue_rx.recv().unwrap();
                },
            )
        });
        boundary_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        // Finishing old work or starting its successor requires this same lock.
        assert!(operations.try_lock().is_none());
        drop(children_lock);
        continue_tx.send(()).unwrap();
        assert!(worker.join().unwrap().unwrap().is_none());
        assert!(operations.lock().is_cancelled(backend));
        drop(operation);
        assert!(capture_cancelled_install_tree(&operations, &children, backend).is_err());
    }

    #[test]
    pub(super) fn install_active_window_is_exclusive_and_ends_at_drop() {
        let install_active = Arc::new(parking_lot::RwLock::new(HashSet::new()));
        let claude = InstallActiveGuard::try_start(&install_active, AgentBackend::ClaudeAcp)
            .expect("the active window must register at entry");

        assert!(install_active.read().contains(&AgentBackend::ClaudeAcp));
        assert!(
            InstallActiveGuard::try_start(&install_active, AgentBackend::ClaudeAcp).is_none(),
            "a second install for the same Agent must be rejected inside the active window"
        );

        drop(claude);
        assert!(
            !install_active.read().contains(&AgentBackend::ClaudeAcp),
            "the window must close at guard drop (outcome already recorded by then)"
        );
        assert!(
            InstallActiveGuard::try_start(&install_active, AgentBackend::ClaudeAcp).is_some(),
            "the next install must be able to register again"
        );
    }

    #[test]
    pub(super) fn runtime_errors_are_isolated_per_agent() {
        let errors = AgentRuntimeErrors::default();
        errors.set(AgentBackend::ClaudeAcp, "Claude install failed".to_string());
        assert_eq!(
            errors.get(AgentBackend::ClaudeAcp).as_deref(),
            Some("Claude install failed")
        );
        assert_eq!(errors.get(AgentBackend::CodexAcp), None);
        assert_eq!(errors.get(AgentBackend::KimiAcp), None);

        errors.set(AgentBackend::CodexAcp, "Codex update required".to_string());
        errors.clear(AgentBackend::ClaudeAcp);
        assert_eq!(errors.get(AgentBackend::ClaudeAcp), None);
        assert_eq!(
            errors.get(AgentBackend::CodexAcp).as_deref(),
            Some("Codex update required")
        );
    }

    #[test]
    pub(super) fn windows_cli_candidates_cover_native_and_npm_shims() {
        assert_eq!(
            agent_cli_names(AgentBackend::CodexAcp, true),
            &["codex.cmd", "codex.exe"]
        );
        assert_eq!(
            agent_cli_names(AgentBackend::ClaudeAcp, true),
            &["claude.exe", "claude.cmd"]
        );
        assert_eq!(
            agent_cli_names(AgentBackend::KimiAcp, true),
            &["kimi.exe", "kimi.cmd"]
        );
        assert_eq!(agent_cli_names(AgentBackend::KimiAcp, false), &["kimi"]);
    }

    #[test]
    pub(super) fn dynamic_codex_upgrade_gate_requires_an_actual_version_change() {
        assert!(!codex_version_changed(Some("0.146.0"), Some("0.146.0")));
        assert!(codex_version_changed(Some("0.146.0"), Some("0.147.0")));
        assert!(!codex_version_changed(Some("0.146.0"), None));
        assert!(codex_version_changed(None, Some("0.146.0")));
    }

    #[test]
    pub(super) fn brew_install_args_cover_all_agents() {
        // codex：已装 brew cask 走 upgrade，未装走 install。
        assert_eq!(
            brew_install_args(AgentBackend::CodexAcp, true),
            Some((
                "brew upgrade --cask codex",
                vec!["upgrade", "--cask", "codex"]
            ))
        );
        assert_eq!(
            brew_install_args(AgentBackend::CodexAcp, false),
            Some((
                "brew install --cask codex",
                vec!["install", "--cask", "codex"]
            ))
        );
        assert_eq!(
            brew_install_args(AgentBackend::ClaudeAcp, true),
            Some((
                "brew upgrade --cask claude-code",
                vec!["upgrade", "--cask", "claude-code"]
            ))
        );
        // kimi-code 是 formula，无 --cask。
        assert_eq!(
            brew_install_args(AgentBackend::KimiAcp, true),
            Some(("brew upgrade kimi-code", vec!["upgrade", "kimi-code"]))
        );
        assert_eq!(brew_install_args(AgentBackend::Deepseek, true), None);
    }

    #[test]
    pub(super) fn npm_upgrade_args_target_latest_global_package() {
        assert_eq!(
            npm_upgrade_args(AgentBackend::CodexAcp),
            Some(vec![
                "install".to_string(),
                "-g".to_string(),
                "@openai/codex@latest".to_string()
            ])
        );
        assert_eq!(
            npm_upgrade_args(AgentBackend::ClaudeAcp),
            Some(vec![
                "install".to_string(),
                "-g".to_string(),
                "@anthropic-ai/claude-code@latest".to_string()
            ])
        );
        assert_eq!(
            npm_upgrade_args(AgentBackend::KimiAcp),
            Some(vec![
                "install".to_string(),
                "-g".to_string(),
                "@moonshot-ai/kimi-code@latest".to_string()
            ])
        );
        assert_eq!(npm_upgrade_args(AgentBackend::Deepseek), None);
    }

    #[test]
    pub(super) fn path_install_source_recognizes_official_script_dirs() {
        let home = crate::platform::os::user_home_dir();
        // Codex 官方安装路径平台分叉（Unix ~/.local/bin，Windows
        // %LOCALAPPDATA%\Programs\OpenAI\Codex\bin）：断言走平台函数自身，
        // 各平台语义一致且不引入 cfg 分支（架构守卫）。
        let codex_official = super::super::platform::codex_official_install_path();
        assert_eq!(
            path_install_source(AgentBackend::CodexAcp, &codex_official),
            Some("script")
        );
        assert_eq!(
            path_install_source(AgentBackend::ClaudeAcp, &home.join(".local/bin/claude")),
            Some("script")
        );
        assert_eq!(
            path_install_source(AgentBackend::KimiAcp, &home.join(".kimi-code/bin/kimi")),
            Some("script")
        );
        let legacy_managed = crate::platform::paths::pinvou3_home()
            .join("runtimes")
            .join("codex")
            .join("codex-0.144.6-macos-aarch64")
            .join("codex");
        assert_eq!(
            path_install_source(AgentBackend::CodexAcp, &legacy_managed),
            None
        );
        // 其他路径与其他 Agent 组合一律未知来源。
        assert_eq!(
            path_install_source(AgentBackend::CodexAcp, Path::new("/usr/local/bin/codex")),
            None
        );
        assert_eq!(
            path_install_source(AgentBackend::KimiAcp, &home.join(".local/bin/kimi")),
            None
        );
    }

    #[test]
    pub(super) fn claude_and_kimi_version_gates_enforce_minimums() {
        assert!(claude_version_supported("2.1.163 (Claude Code)"));
        assert!(claude_version_supported("2.0.0 (Claude Code)"));
        assert!(!claude_version_supported("1.9.9 (Claude Code)"));
        assert!(!claude_version_supported("unknown"));
        assert!(kimi_version_supported("0.31.1"));
        assert!(kimi_version_supported("0.9.0"));
        assert!(!kimi_version_supported("0.8.9"));
        // 旧 Python 版 kimi-cli 等非裸 semver 输出一律判不合规。
        assert!(!kimi_version_supported("kimi-cli 0.31.1"));
        assert!(!kimi_version_supported("0.31"));
        assert!(!kimi_version_supported("native"));
    }

    #[test]
    fn running_silent_installer_keeps_output_pipe_open() {
        let idle_timeout = Duration::from_secs(30);

        // Kimi 的大二进制下载期间可能超过 30 秒没有任何 stdout；主进程仍在
        // 运行时绝不能结束读取，否则安装器下一次写日志会收到 SIGPIPE。
        assert!(!install_output_idle_expired(
            false,
            Duration::from_secs(31),
            idle_timeout,
        ));
        // 只有主进程已经退出、且孙进程仍长期持有管道时才启用兜底。
        assert!(!install_output_idle_expired(
            true,
            Duration::from_secs(29),
            idle_timeout,
        ));
        assert!(install_output_idle_expired(
            true,
            Duration::from_secs(30),
            idle_timeout,
        ));
    }
}

pub(super) fn clear_install_progress(app: &AppHandle, backend: AgentBackend) {
    if let Some(store) = app.try_state::<InstallProgressStore>() {
        store.0.write().remove(&backend);
    }
}

/// Clears the previous install's outcome before `install_agent` starts:
/// install_finished describes only the most recent install.
pub(super) fn clear_install_outcome(app: &AppHandle, backend: AgentBackend) {
    if let Some(store) = app.try_state::<InstallOutcomeStore>() {
        store.0.write().remove(&backend);
    }
}

/// Outcome mapping (pure, unit-testable): ok passes through; on failure the
/// cancel marker in the error chain means "cancelled" (same verdict as the
/// wait side, which the frontend classifies as cancelled via the structured
/// marker — no red-error echo). `cancel_pending` is a marker still armed at
/// record time: a preflight-window cancel whose natural failure won the race
/// against the spawn-time recheck. Failure (non-cancelled) carries this
/// run's error chain for the cross-mount heal to echo.
pub(super) fn install_outcome_for_result(
    ok: bool,
    cancel_pending: bool,
    error_detail: Option<&str>,
) -> InstallFinishedInfo {
    let cancelled = !ok
        && (cancel_pending
            || error_detail.is_some_and(|detail| detail.contains(INSTALL_CANCELLED_MARKER)));
    InstallFinishedInfo {
        ok,
        cancelled,
        error: if !ok && !cancelled {
            error_detail.map(str::to_string)
        } else {
            None
        },
    }
}

/// Settles a finished install run into (outcome to record, error to return),
/// guaranteeing both carry the same cancellation classification. A cancel
/// armed in the preflight window whose natural failure won the race is
/// recorded as cancelled (see [`install_outcome_for_result`]); the return
/// value must classify the same way — ProvidersSection's initiating catch
/// recognizes only the structured `install_cancelled` marker and would
/// otherwise overwrite the cancelled phase with failed plus a red error
/// banner, a wrong terminal the cross-mount heal cannot repair (it only
/// converges the installing phase). The rewritten error mirrors the wait
/// side's cancel wording; the incidental natural failure stays visible in
/// the diagnostics log. An error already carrying the marker, a successful
/// run, and a plain failure are returned unchanged.
pub(super) fn settle_install_result(
    ok: bool,
    cancel_pending: bool,
    error_detail: Option<&str>,
    backend: AgentBackend,
) -> (InstallFinishedInfo, Option<String>) {
    let outcome = install_outcome_for_result(ok, cancel_pending, error_detail);
    let rewritten_error = if outcome.cancelled
        && !error_detail.is_some_and(|detail| detail.contains(INSTALL_CANCELLED_MARKER))
    {
        Some(format!(
            "{INSTALL_CANCELLED_MARKER}{} 安装已取消",
            backend.display_name()
        ))
    } else {
        None
    };
    (outcome, rewritten_error)
}

/// Records the wrapped-up outcome into the shared store.
pub(super) fn record_install_outcome(
    app: &AppHandle,
    backend: AgentBackend,
    outcome: InstallFinishedInfo,
) {
    if let Some(store) = app.try_state::<InstallOutcomeStore>() {
        store.0.write().insert(backend, outcome);
    }
}

/// Fills `install_finished` into status so a remounted panel can observe the
/// most recent outcome.
pub(super) fn fill_install_outcome(
    app: &AppHandle,
    backend: AgentBackend,
    status: &mut CodexAcpStatus,
) {
    if let Some(store) = app.try_state::<InstallOutcomeStore>() {
        status.install_finished = store.0.read().get(&backend).cloned();
    }
}

pub(super) fn emit_install_progress(
    app: &AppHandle,
    backend: AgentBackend,
    kind: &str,
    value: &str,
) {
    if value.trim().is_empty() {
        return;
    }
    if let Some(store) = app.try_state::<InstallProgressStore>() {
        let mut guard = store.0.write();
        let entry = guard
            .entry(backend)
            .or_insert_with(InstallProgressInfo::default);
        match kind {
            "command" => entry.command = value.to_string(),
            _ => entry.latest_line = Some(value.to_string()),
        }
    }
    let _ = app.emit(
        INSTALL_PROGRESS_EVENT,
        json!({
            "agent": backend.agent_id().unwrap_or("unknown"),
            "kind": kind,
            "value": value,
        }),
    );
}

pub(super) fn fill_install_progress(
    app: &AppHandle,
    backend: AgentBackend,
    status: &mut CodexAcpStatus,
) {
    if let Some(store) = app.try_state::<InstallProgressStore>() {
        let guard = store.0.read();
        if let Some(info) = guard.get(&backend) {
            status.install_command = (!info.command.is_empty()).then(|| info.command.clone());
            status.install_latest_line = info.latest_line.clone();
        }
    }
}

pub(super) fn move_official_binaries_aside(
    backend: AgentBackend,
) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut moved = Vec::new();
    for original in providers::lifecycle::official_script_paths(backend) {
        if !original.is_file() {
            continue;
        }
        let backup = original.with_extension("pre-upgrade");
        if backup.exists() {
            // 上一次升级中断可能留下备份：先清掉，避免 rename 失败。
            let _ = std::fs::remove_file(&backup);
        }
        std::fs::rename(&original, &backup).with_context(|| {
            format!(
                "升级前备份 {} 失败（文件可能被占用）。请关闭占用 {} 的进程后重试",
                original.display(),
                backend.display_name()
            )
        })?;
        moved.push((original, backup));
    }
    Ok(moved)
}

pub(super) fn official_script_urls(backend: AgentBackend) -> (&'static str, &'static str) {
    match backend {
        AgentBackend::CodexAcp => (CODEX_INSTALL_SCRIPT_UNIX, CODEX_INSTALL_SCRIPT_WINDOWS),
        AgentBackend::ClaudeAcp => (CLAUDE_INSTALL_SCRIPT_UNIX, CLAUDE_INSTALL_SCRIPT_WINDOWS),
        AgentBackend::KimiAcp => (KIMI_INSTALL_SCRIPT_UNIX, KIMI_INSTALL_SCRIPT_WINDOWS),
        AgentBackend::Deepseek => ("", ""),
    }
}

/// HEAD probe for script-source reachability. Transport-level success counts
/// as reachable — any HTTP status (including 403/405) proves the source is
/// alive and the real GET download will most likely work; tightening by
/// status code would instead misjudge a usable source as unreachable when a
/// CDN rejects HEAD requests, triggering unnecessary install degradation.
pub(super) async fn script_url_reachable(url: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(3))
        .timeout(Duration::from_secs(5))
        .user_agent(concat!("Pinvou-Agent/", env!("CARGO_PKG_VERSION")))
        .build()
    else {
        return false;
    };
    client.head(url).send().await.is_ok()
}

pub(super) fn stale_official_target(target: &Path, resolved_ok: Option<&Path>) -> bool {
    if !target.exists() {
        return false;
    }
    let is_working_file = target
        .metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0);
    !is_working_file || resolved_ok.is_none_or(|path| path != target)
}

/// Shared line → progress-forwarding policy (used by the IO shells of install streaming output): skip empty lines,
/// emit truncated lines throttled at 80ms, and flush the pending tail line when the stream ends. Full-output accumulation and
/// reader-side idle expiry/teardown are each IO shell's own responsibility.
struct InstallLineProgress {
    app: AppHandle,
    backend: AgentBackend,
    kind: &'static str,
    pending: Option<String>,
    last_emit: Instant,
}

impl InstallLineProgress {
    fn new(app: &AppHandle, backend: AgentBackend, kind: &'static str) -> Self {
        Self {
            app: app.clone(),
            backend,
            kind,
            pending: None,
            last_emit: Instant::now(),
        }
    }

    fn push(&mut self, trimmed: &str) {
        self.pending = Some(truncate_install_line(trimmed));
        if self.last_emit.elapsed() >= Duration::from_millis(80) {
            if let Some(pending_line) = self.pending.take() {
                emit_install_progress(&self.app, self.backend, self.kind, &pending_line);
            }
            self.last_emit = Instant::now();
        }
    }

    fn flush(&mut self) {
        if let Some(pending_line) = self.pending.take() {
            emit_install_progress(&self.app, self.backend, self.kind, &pending_line);
        }
    }
}

pub(super) async fn stream_install_lines<R: AsyncRead + Unpin>(
    app: &AppHandle,
    backend: AgentBackend,
    kind: &'static str,
    reader: R,
    child_finished: &AtomicBool,
) -> String {
    const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    let mut output = String::new();
    let mut progress = InstallLineProgress::new(app, backend, kind);
    let mut post_exit_idle_started: Option<Instant> = None;
    loop {
        line.clear();
        match tokio::time::timeout(Duration::from_millis(500), reader.read_line(&mut line)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(_)) => {
                let trimmed = line.trim_end().to_string();
                if trimmed.is_empty() {
                    continue;
                }
                post_exit_idle_started = child_finished.load(Ordering::Acquire).then(Instant::now);
                output.push_str(&trimmed);
                output.push('\n');
                progress.push(&trimmed);
            }
            Ok(Err(_)) => break,
            // 主安装进程仍在运行时，静默下载可以远超 30 秒，不能提前关闭管道，
            // 否则安装器后续写 stdout 会收到 SIGPIPE（exit 141）。只有主进程
            // 已退出且孙进程仍持有管道时，才用空闲超时结束读取。
            Err(_) => {
                let child_finished = child_finished.load(Ordering::Acquire);
                if child_finished {
                    let idle_started = post_exit_idle_started.get_or_insert_with(Instant::now);
                    if install_output_idle_expired(
                        child_finished,
                        idle_started.elapsed(),
                        IDLE_TIMEOUT,
                    ) {
                        break;
                    }
                }
            }
        }
    }
    progress.flush();
    output
}

fn install_output_idle_expired(
    child_finished: bool,
    idle: Duration,
    idle_timeout: Duration,
) -> bool {
    child_finished && idle >= idle_timeout
}

pub(super) fn truncate_install_line(line: &str) -> String {
    line.chars().take(500).collect()
}
