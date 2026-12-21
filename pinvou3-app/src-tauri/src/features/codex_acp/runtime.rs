use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use wait_timeout::ChildExt;

/// Compatibility floor retained from the legacy codex-acp bridge.
///
/// Every runtime source, including an explicit override, must satisfy this
/// gate. The gate itself is an unbounded >= 0.144.6 floor: the bundled
/// codex-acp 2.2.2 package declares `@openai/codex ^0.160.1`, so installs in
/// 0.144.6-0.160.0 (including the 0.146.0 documentation example) sit below
/// the bridge's declared range. The floor is runtime-validated, not just
/// retained: driving codex-acp 2.2.2 against codex-cli 0.144.6 completes
/// initialize (ACP protocolVersion 1), session/new (thread created through
/// the 0.144.6 app-server, model/command lists intact), and a full
/// session/prompt round-trip; the same probe on a declared-range 0.160.1
/// behaves identically except that auth failures surface as a structured
/// JSON-RPC error instead of an in-stream agent_message_chunk. Raising the
/// floor still requires a separate compatibility change with its own
/// migration path for existing installations.
///
/// 2026-12-11: the bundled codex-acp rose to 2.13.0, which declares
/// `@openai/codex ^0.172.0`, widening the below-declared-range span to
/// 0.144.6-0.172.0. That calibration was performed against 2.2.2; the floor
/// stays unchanged pending re-validation of 2.13.0 against 0.144.6, which
/// rides the bridge's full session-flow release QA.
pub const MIN_CODEX_VERSION: &str = "0.144.6";

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CodexRuntimeSource {
    Override,
    System,
    LegacyBundled,
}

impl CodexRuntimeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Override => "override",
            Self::System => "system",
            Self::LegacyBundled => "legacy_bundled",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedCodex {
    pub path: PathBuf,
    /// 用于轻量自检与登录状态检查的原生可执行文件。npm shim 仍保留在 `path`
    /// 供 ACP adapter 启动，以维持包管理器环境；状态探测则绕过 `.cmd -> Node`
    /// 冷启动链路，避免把已安装 CLI 误判成缺失。
    pub probe_path: PathBuf,
    pub source: CodexRuntimeSource,
    pub version: String,
}

#[derive(Debug)]
struct NpmCodexInstall {
    version: String,
    native_path: PathBuf,
}

/// 一次候选探测同时返回可用运行时和系统 CLI 是否过旧，避免为了两个状态字段
/// 连续执行两次 `codex --version`。
#[derive(Debug, Clone)]
pub struct CodexRuntimeCandidates {
    pub resolved: Option<ResolvedCodex>,
    pub system_codex_incompatible: bool,
}

pub fn probe_codex_runtime(
    system_codex: Option<PathBuf>,
    legacy_bundled: Option<PathBuf>,
) -> CodexRuntimeCandidates {
    let override_candidate = std::env::var_os("PINVOU3_CODEX_PATH")
        .map(PathBuf::from)
        .and_then(|path| probe_codex(path, CodexRuntimeSource::Override));
    let system_candidate =
        system_codex.and_then(|path| probe_codex(path, CodexRuntimeSource::System));
    let system_codex_incompatible = system_candidate
        .as_ref()
        .is_some_and(|resolved| !runtime_version_is_compatible(&resolved.version));

    let resolved_override =
        override_candidate.filter(|candidate| runtime_version_is_compatible(&candidate.version));
    let resolved = match resolved_override {
        Some(resolved) => Some(resolved),
        None => {
            let legacy_candidate = legacy_bundled
                .and_then(|path| probe_codex(path, CodexRuntimeSource::LegacyBundled));
            select_newest_eligible([legacy_candidate, system_candidate])
        }
    };

    CodexRuntimeCandidates {
        resolved,
        system_codex_incompatible,
    }
}

fn probe_codex(path: PathBuf, source: CodexRuntimeSource) -> Option<ResolvedCodex> {
    if !path.is_file() {
        return None;
    }
    let npm_install = resolve_npm_codex_install(&path);
    let (probe_path, version) = match npm_install {
        Some(install) => (install.native_path, install.version),
        None => (path.clone(), codex_version(&path)?),
    };
    Some(ResolvedCodex {
        path,
        probe_path,
        source,
        version,
    })
}

/// npm 的全局 shim 会先启动 Node，再由 JS wrapper 启动数百 MB 的原生 Codex。
/// Windows 首次经过安全软件扫描时可能超过自检超时。这里仅在包清单与当前平台
/// 原生二进制同时完整存在时采用本地元数据；任一文件缺失都会回退真实 CLI 自检，
/// 因而不会把残缺安装误报为可用。
fn resolve_npm_codex_install(entrypoint: &Path) -> Option<NpmCodexInstall> {
    let (platform_package, target_triple, binary) = codex_native_target()?;
    npm_codex_package_roots(entrypoint)
        .into_iter()
        .find_map(|package_root| {
            let manifest_path = package_root.join("package.json");
            let manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(manifest_path).ok()?).ok()?;
            if manifest.get("name").and_then(serde_json::Value::as_str) != Some("@openai/codex") {
                return None;
            }
            let version = manifest
                .get("version")
                .and_then(serde_json::Value::as_str)
                .filter(|value| !value.trim().is_empty())?
                .to_string();
            let packaged = package_root
                .join("node_modules")
                .join("@openai")
                .join(platform_package)
                .join("vendor")
                .join(target_triple)
                .join("bin")
                .join(binary);
            let fallback = package_root
                .join("vendor")
                .join(target_triple)
                .join("bin")
                .join(binary);
            let native_path = [packaged, fallback].into_iter().find(|candidate| {
                candidate
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() > 0)
            })?;
            Some(NpmCodexInstall {
                version,
                native_path,
            })
        })
}

fn npm_codex_package_roots(entrypoint: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(parent) = entrypoint.parent() {
        // Windows npm global prefix: <prefix>/codex.cmd + <prefix>/node_modules/...
        roots.push(parent.join("node_modules").join("@openai").join("codex"));
        // npm package-local .bin shim: node_modules/.bin/codex -> node_modules/@openai/codex
        if parent.file_name().and_then(|value| value.to_str()) == Some(".bin") {
            if let Some(node_modules) = parent.parent() {
                roots.push(node_modules.join("@openai").join("codex"));
            }
        }
        // Unix npm global prefix: <prefix>/bin/codex + <prefix>/lib/node_modules/...
        if let Some(prefix) = parent.parent() {
            roots.push(
                prefix
                    .join("lib")
                    .join("node_modules")
                    .join("@openai")
                    .join("codex"),
            );
        }
    }
    // Unix shims are commonly symlinks to @openai/codex/bin/codex.js.
    if let Ok(canonical) = entrypoint.canonicalize() {
        if canonical.file_name().and_then(|value| value.to_str()) == Some("codex.js") {
            if let Some(package_root) = canonical.parent().and_then(Path::parent) {
                roots.push(package_root.to_path_buf());
            }
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

fn codex_native_target() -> Option<(&'static str, &'static str, &'static str)> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("windows", "x86_64") => Some(("codex-win32-x64", "x86_64-pc-windows-msvc", "codex.exe")),
        ("windows", "aarch64") => {
            Some(("codex-win32-arm64", "aarch64-pc-windows-msvc", "codex.exe"))
        }
        ("macos", "x86_64") => Some(("codex-darwin-x64", "x86_64-apple-darwin", "codex")),
        ("macos", "aarch64") => Some(("codex-darwin-arm64", "aarch64-apple-darwin", "codex")),
        ("linux", "x86_64") => Some(("codex-linux-x64", "x86_64-unknown-linux-musl", "codex")),
        ("linux", "aarch64") => Some(("codex-linux-arm64", "aarch64-unknown-linux-musl", "codex")),
        _ => None,
    }
}

/// 在满足最低兼容版本的候选中选版本最新者。
fn select_newest_eligible<const N: usize>(
    candidates: [Option<ResolvedCodex>; N],
) -> Option<ResolvedCodex> {
    candidates
        .into_iter()
        .flatten()
        .filter(|candidate| runtime_version_is_compatible(&candidate.version))
        .max_by(|left, right| compare_versions(&left.version, &right.version))
}

fn runtime_version_is_compatible(version: &str) -> bool {
    version_at_least(version, MIN_CODEX_VERSION)
}

/// 版本字符串是否不低于指定最低版本。
pub fn version_at_least(version: &str, minimum: &str) -> bool {
    compare_versions(version, minimum).is_ge()
}

fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    parse_version(left).cmp(&parse_version(right))
}

fn parse_version(version: &str) -> Vec<u64> {
    version
        .split(['.', '-', '+'])
        .take_while(|part| part.chars().all(|character| character.is_ascii_digit()))
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

pub fn codex_version(path: &Path) -> Option<String> {
    // npm 安装的快路径：shim 旁边的 node_modules/@openai/codex/package.json
    // 直接读版本，免去 Node 冷启动（~9s）；布局不符或半成品安装时回退
    // spawn `codex --version`（慢但权威）。
    npm_codex_package_version(path).or_else(|| codex_version_result(path).ok())
}

/// npm shim 布局：`<prefix>/codex(.cmd)` + `<prefix>/node_modules/@openai/codex`。
/// 返回 package.json 的 version；要求 vendor 平台包目录存在（npm EBUSY 中断
/// 留下的半成品安装不算已安装）。
fn npm_codex_package_version(shim_path: &Path) -> Option<String> {
    let prefix = shim_path.parent()?;
    let package_dir = prefix.join("node_modules").join("@openai").join("codex");
    let raw = std::fs::read_to_string(package_dir.join("package.json")).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let version = parsed.get("version")?.as_str()?;
    if version.trim().is_empty() {
        return None;
    }
    let vendor_scope = package_dir.join("node_modules").join("@openai");
    let has_vendor = std::fs::read_dir(vendor_scope).ok()?.any(|entry| {
        entry
            .ok()
            .is_some_and(|dir| dir.file_name().to_string_lossy().starts_with("codex-"))
    });
    has_vendor.then(|| version.trim().to_string())
}

/// Failure stage of the `--version` self-check: the io errors from spawn and wait need different error
/// messages, constructed by the caller per stage.
#[derive(Debug)]
pub(super) enum VersionProbeError {
    Spawn(std::io::Error),
    Wait(std::io::Error),
}

/// Outcome of the shared spawn-and-wait primitive. `status` being `None` means the 15-second timeout
/// fired and the child was killed and reaped.
pub(super) struct VersionProbeOutcome {
    pub(super) status: Option<std::process::ExitStatus>,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

/// Shared spawn-and-wait primitive for `--version`-style self-checks (used by this module's Codex
/// self-check and install.rs's generic CLI probe): external_command + `--version` +
/// a 15-second wait_timeout (Node CLI cold starts measured around 9 seconds, leaving headroom for
/// first-run security-software scans); on timeout the child is killed and reaped and the captured
/// pipes are dropped unread. stdin/stderr redirection
/// policy is injected by the caller via `configure`: the Codex self-check inherits stdin, captures stderr and embeds
/// it into the error; the generic CLI probe nulls stdin and discards stderr.
pub(super) fn run_version_probe(
    executable: &Path,
    configure: impl FnOnce(&mut std::process::Command),
) -> Result<VersionProbeOutcome, VersionProbeError> {
    run_version_probe_with_timeout(executable, configure, Duration::from_secs(15))
}

fn run_version_probe_with_timeout(
    executable: &Path,
    configure: impl FnOnce(&mut std::process::Command),
    timeout: Duration,
) -> Result<VersionProbeOutcome, VersionProbeError> {
    let mut command = crate::platform::process::external_command(executable);
    command.arg("--version");
    configure(&mut command);
    let mut child = command.spawn().map_err(VersionProbeError::Spawn)?;
    let status = match child.wait_timeout(timeout) {
        Ok(Some(status)) => Some(status),
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            // Descendants of the child may have inherited the piped write ends and survive the
            // kill, so reading here would block until the last holder exits and break the
            // version-probe time budget. Every caller treats `status: None` as a timeout without
            // looking at the captured output, so the pipes are dropped unread instead.
            return Ok(VersionProbeOutcome {
                status: None,
                stdout: String::new(),
                stderr: String::new(),
            });
        }
        Err(error) => {
            // Rare non-timeout wait failure: still reap the child instead of leaving a zombie behind.
            let _ = child.kill();
            let _ = child.wait();
            return Err(VersionProbeError::Wait(error));
        }
    };
    // Treat read failures as empty strings: each caller's empty-output branch (probe failed / no version
    // returned) reaches the same conclusion as a read failure.
    let mut stdout = String::new();
    if let Some(mut pipe) = child.stdout.take() {
        let _ = pipe.read_to_string(&mut stdout);
    }
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    Ok(VersionProbeOutcome {
        status,
        stdout,
        stderr,
    })
}

fn codex_version_result(path: &Path) -> Result<String> {
    let outcome = match run_version_probe(path, |command| {
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
    }) {
        Ok(outcome) => outcome,
        Err(VersionProbeError::Spawn(error)) => {
            return Err(error).context(format!(
                "failed to spawn Codex self-check: {}",
                path.display()
            ));
        }
        Err(VersionProbeError::Wait(error)) => {
            return Err(error).context("failed to wait for Codex self-check process");
        }
    };
    let Some(status) = outcome.status else {
        bail!("Codex self-check timed out after 15 seconds");
    };
    if !status.success() {
        bail!(
            "Codex self-check process exited: {status}; stderr={}",
            outcome.stderr.trim()
        );
    }
    parse_codex_version_output(&outcome.stdout).context("Codex self-check returned no version")
}

/// 从 `codex --version` 标准输出提取版本号。
/// 输出形如 `codex-cli 0.146.0`（带包名前缀）或裸 semver `0.146.0`，
/// 取首个以纯数字段开头的空白分隔字段；找不到视为不合规。
fn parse_codex_version_output(stdout: &str) -> Option<String> {
    stdout
        .split_whitespace()
        .find(|token| {
            token
                .split(['.', '-', '+'])
                .next()
                .is_some_and(|head| !head.is_empty() && head.chars().all(|c| c.is_ascii_digit()))
        })
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::codex_acp::platform;

    #[test]
    fn npm_package_version_reads_package_json_and_requires_vendor() {
        let dir =
            std::env::temp_dir().join(format!("npm-codex-version-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let package_dir = dir.join("node_modules").join("@openai").join("codex");
        std::fs::create_dir_all(
            package_dir
                .join("node_modules")
                .join("@openai")
                .join("codex-win32-x64"),
        )
        .unwrap();
        std::fs::write(
            package_dir.join("package.json"),
            r#"{"name":"@openai/codex","version":"0.146.1"}"#,
        )
        .unwrap();
        let shim = dir.join("codex.cmd");
        std::fs::write(&shim, "rem shim").unwrap();
        assert_eq!(
            npm_codex_package_version(&shim),
            Some("0.146.1".to_string())
        );
        // vendor 平台包缺失（半成品安装）→ None（回退 spawn 路径）
        std::fs::remove_dir_all(package_dir.join("node_modules")).unwrap();
        assert_eq!(npm_codex_package_version(&shim), None);
        // package.json 缺失 → None
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(npm_codex_package_version(&shim), None);
    }

    #[test]
    fn runtime_source_names_are_stable() {
        assert_eq!(CodexRuntimeSource::System.as_str(), "system");
        assert_eq!(CodexRuntimeSource::Override.as_str(), "override");
    }

    #[test]
    fn min_codex_version_enforced_by_semver_order() {
        assert!(runtime_version_is_compatible("0.144.6"));
        assert!(runtime_version_is_compatible("0.145.0"));
        assert!(runtime_version_is_compatible("1.0.0"));
        assert!(!runtime_version_is_compatible("0.144.5"));
        assert!(!runtime_version_is_compatible("0.143.9"));
        assert!(!runtime_version_is_compatible("unknown"));
    }

    #[test]
    fn version_output_parses_prefixed_and_bare_formats() {
        assert_eq!(
            parse_codex_version_output("codex-cli 0.146.0"),
            Some("0.146.0".to_string())
        );
        assert_eq!(
            parse_codex_version_output("0.146.0"),
            Some("0.146.0".to_string())
        );
        assert_eq!(parse_codex_version_output("codex-cli"), None);
        assert_eq!(parse_codex_version_output(""), None);
        assert_eq!(parse_codex_version_output("not-a-version"), None);
    }

    #[test]
    fn every_runtime_source_rejects_incompatible_versions() {
        for source in [
            CodexRuntimeSource::Override,
            CodexRuntimeSource::System,
            CodexRuntimeSource::LegacyBundled,
        ] {
            let selected = select_newest_eligible([Some(ResolvedCodex {
                path: PathBuf::from(source.as_str()),
                probe_path: PathBuf::from(source.as_str()),
                source,
                version: "0.143.9".to_string(),
            })]);
            assert!(selected.is_none(), "{source:?} 不应绕过最低 Codex 版本门禁");
        }
    }

    fn fake_codex(version: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "pinvou3-codex-version-test-{}-{version}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create fake codex directory");
        let path = root.join("codex");
        std::fs::write(&path, format!("#!/bin/sh\necho \"codex {version}\"\n"))
            .expect("write fake codex");
        platform::make_executable(&path).expect("chmod fake codex");
        path
    }

    #[test]
    fn version_probe_timeout_does_not_wait_for_inherited_pipe_holders() {
        // A child that leaves a descendant holding the piped stdout/stderr write ends must not turn
        // the timeout path into an unbounded read: after the kill, `read_to_string` would wait for
        // the surviving `sleep 10` (~9.5s) instead of returning the timeout outcome at once.
        if !platform::unix_like() {
            return;
        }
        let root = std::env::temp_dir().join(format!(
            "pinvou3-version-probe-timeout-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create probe test directory");
        let script = root.join("hanging-probe");
        std::fs::write(&script, "#!/bin/sh\nsleep 10 &\nexec sleep 60\n")
            .expect("write probe script");
        platform::make_executable(&script).expect("chmod probe script");

        let started = std::time::Instant::now();
        let outcome = run_version_probe_with_timeout(
            &script,
            |command| {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            },
            Duration::from_millis(500),
        )
        .expect("probe wait should not fail");
        let elapsed = started.elapsed();
        assert!(outcome.status.is_none(), "probe should report its timeout");
        assert_eq!(outcome.stdout, "");
        assert_eq!(outcome.stderr, "");
        assert!(
            elapsed < Duration::from_secs(5),
            "timeout path must not block on write ends held by surviving descendants (took {elapsed:?})"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn system_codex_below_min_version_is_rejected() {
        if !platform::unix_like() {
            return;
        }
        let outdated = fake_codex("0.100.0");
        let candidates = probe_codex_runtime(Some(outdated.clone()), None);
        assert!(
            candidates
                .resolved
                .as_ref()
                .is_none_or(|resolved| resolved.source != CodexRuntimeSource::System),
            "低版本系统 codex 不应作为 System 来源入选"
        );
        assert!(candidates.system_codex_incompatible);
        let _ = std::fs::remove_dir_all(outdated.parent().expect("fake codex parent"));
    }

    #[test]
    fn system_codex_at_min_version_is_accepted() {
        if !platform::unix_like() {
            return;
        }
        let current = fake_codex(MIN_CODEX_VERSION);
        let candidates = probe_codex_runtime(Some(current.clone()), None);
        assert_eq!(
            candidates.resolved.map(|resolved| resolved.source),
            Some(CodexRuntimeSource::System)
        );
        assert!(!candidates.system_codex_incompatible);
        let _ = std::fs::remove_dir_all(current.parent().expect("fake codex parent"));
    }

    #[test]
    fn newest_eligible_candidate_wins() {
        let selected = select_newest_eligible([
            Some(ResolvedCodex {
                path: PathBuf::from("legacy"),
                probe_path: PathBuf::from("legacy"),
                source: CodexRuntimeSource::LegacyBundled,
                version: MIN_CODEX_VERSION.to_string(),
            }),
            Some(ResolvedCodex {
                path: PathBuf::from("system"),
                probe_path: PathBuf::from("system"),
                source: CodexRuntimeSource::System,
                version: "0.145.0".to_string(),
            }),
        ])
        .unwrap();
        assert_eq!(selected.source, CodexRuntimeSource::System);
        assert_eq!(selected.version, "0.145.0");
    }

    #[test]
    fn npm_codex_install_uses_manifest_and_native_probe_binary() {
        let Some((platform_package, target_triple, binary)) = codex_native_target() else {
            return;
        };
        let root = std::env::temp_dir().join(format!(
            "pinvou3-codex-npm-layout-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let entrypoint = root.join("codex-shim");
        let package_root = root.join("node_modules").join("@openai").join("codex");
        let native = package_root
            .join("node_modules")
            .join("@openai")
            .join(platform_package)
            .join("vendor")
            .join(target_triple)
            .join("bin")
            .join(binary);
        std::fs::create_dir_all(native.parent().expect("native parent"))
            .expect("create fake npm layout");
        std::fs::write(&entrypoint, "shim").expect("write fake shim");
        std::fs::write(
            package_root.join("package.json"),
            r#"{"name":"@openai/codex","version":"0.146.0"}"#,
        )
        .expect("write fake package manifest");
        std::fs::write(&native, "native").expect("write fake native binary");

        let install = resolve_npm_codex_install(&entrypoint).expect("resolve npm Codex install");
        assert_eq!(install.version, "0.146.0");
        assert_eq!(install.native_path, native);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn npm_codex_install_rejects_missing_native_binary() {
        let root = std::env::temp_dir().join(format!(
            "pinvou3-codex-incomplete-npm-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let entrypoint = root.join("codex-shim");
        let package_root = root.join("node_modules").join("@openai").join("codex");
        std::fs::create_dir_all(&package_root).expect("create fake package root");
        std::fs::write(&entrypoint, "shim").expect("write fake shim");
        std::fs::write(
            package_root.join("package.json"),
            r#"{"name":"@openai/codex","version":"0.146.0"}"#,
        )
        .expect("write fake package manifest");

        assert!(resolve_npm_codex_install(&entrypoint).is_none());
        let _ = std::fs::remove_dir_all(root);
    }
}
