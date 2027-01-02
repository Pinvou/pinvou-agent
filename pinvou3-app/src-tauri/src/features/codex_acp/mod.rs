//! 外部 Agent ACP 运行时。
//!
//! pinvou3 只做 ACP client、进程托管、权限路由、事件持久化和 `acp:event` 投影；
//! Codex、Claude Code 与 Kimi 的模型调用、工具循环、会话与权限协议都由各自
//! ACP Agent 提供。
//!
// architecture-guard: allow-target-cfg -- the round-32 failed-record-removal
// pin gates its fault on cfg(unix): the fault is a chmod-0555 providers home
// with no portable non-unix equivalent, the same shape the persist-fault
// pins in features/codex_acp/providers/mod.rs document, and the test
// self-skips when the mode is not enforced. Routing the test's fault
// injection through a platform adapter would split it from the cleanup pass
// it pins.

mod agent_probe;
mod attachments;
mod auth_probe;
mod diagnostics;
mod events;
mod install;
mod introspect;
mod latest;
mod lifecycle;
mod login;
mod operation_gate;
mod platform;
mod providers;
pub(crate) mod reader_window;
mod resource_ledger;
mod runtime;
mod shutdown;
mod stall;
mod store;
pub mod workspace;

// 纯提取：连接池自身仍是本 facade 的 impl 块；安装、登录与 Kimi 内省的
// 无副作用自由函数已迁入对应子模块，这里显式引入 mod.rs 实际使用的符号。
use install::{
    brew_install_args, brew_package_installed, bundled_adapter_candidates,
    claude_version_supported, clear_install_outcome, clear_install_progress,
    codex_path_for_adapter, codex_upgrade_required, codex_version_changed, command_version_output,
    detect_install_source, fill_install_outcome, fill_install_progress, find_in_path,
    install_action_for, installed_node_version, kill_install_process_tree, kimi_version_supported,
    move_official_binaries_aside, node_major_version, npm_executable, npm_package,
    official_script_supported, official_script_urls, parse_install_action, path_install_source,
    record_install_outcome, resolve_adapter_from, resolve_claude_adapter_from, resolve_claude_cli,
    resolve_codex_cli, resolve_kimi_path, run_brew_install, run_npm_global_upgrade,
    run_official_install_script, script_url_reachable, settle_install_result,
    stale_official_target,
};
use introspect::{kimi_diagnostic_cursor, kimi_failure_after};
use login::{
    agent_login_command, capture_agent_login_output, cli_status_success, kimi_login_failure_detail,
    nonempty_env, setup_hint_message,
};

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use agent_client_protocol::schema::ProtocolVersion;
use agent_client_protocol::schema::v1::{
    CancelNotification, ClientCapabilities, ContentBlock, CreateElicitationRequest,
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities,
    ElicitationContentValue, ElicitationFormCapabilities, Implementation, InitializeRequest,
    LoadSessionRequest, NewSessionRequest, PromptCapabilities, PromptRequest, PromptResponse,
    RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, SessionConfigKind, SessionConfigOption, SessionConfigSelectOptions,
    SessionModeState, SessionNotification, SetSessionConfigOptionRequest, SetSessionModeRequest,
    StopReason,
};
use agent_client_protocol::{Agent, ByteStreams, Client, ConnectionTo};
use agent_probe::{CliProbeCache, CliProbeGates, ResolvedCli};
use anyhow::{Context, Result, anyhow, bail};
use auth_probe::{AgentAuthProbeState, CachedAuthStatus};
use serde::Serialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex, MutexGuard, oneshot};
use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
use wait_timeout::ChildExt;

use crate::features::sessions::SessionStore;
use crate::platform::credential_store::CredentialReference;
// ACP 空闲回收阈值/巡检间隔（IDLE_EVICT_AFTER_SECS / REAP_INTERVAL_SECS）、
// 回收判定本体、锁内复核 + 原子移除（take_session_if_still_idle）与巡检
// 句柄/循环（IdleReaperGuard / start_idle_reaper）收敛到 `core::reaper`：
// 每个空闲会话都是一个活的 node/codex/kimi 子进程（spawn 带 kill_on_drop），
// 池无上限、内存随会话数线性涨。空闲超过阈值且无在跑 turn / 配置同步 /
// 非 active 会话时回收。回收只是回到 lazy spawn 语义（下次 get_or_spawn
// 重新起进程），30 分钟取偏保守值：宁可少回收也不误杀刚要被使用的会话。
use crate::core::reaper::{
    IDLE_EVICT_AFTER_SECS, IdleReaperGuard, should_reap_idle, take_session_if_still_idle,
};
use attachments::prepare_codex_prompt;
use deepseek_tui::session_manager::SessionMetadata;
pub(crate) use events::project_acp_value_for_web;
// `pub` for the headless CLI (`pinvou projects rebind`): the GUI's rebind
// runs this storage pass per session, and the CLI's mirror must run the same
// half or an untranslated acp-state workspace resurrects the vanished root
// on boot recovery.
pub use events::translate_acp_state_workspace;
pub use events::{
    AcpEventEnvelope, project_acp_elicitation_request_for_web,
    project_acp_permission_request_for_web,
};
use events::{
    EventBridge, WebAcpTimelineSlice, load_timeline, load_web_timeline_page, persist_acp_state,
};
use latest::LatestVersionProbe;
use lifecycle::{
    RuntimeCrashBudget, RuntimeLifecycle, RuntimeLookup, SpawnAdmission, resolve_runtime,
    runtime_is_stable,
};
use operation_gate::admit_prompt_turn;
pub use providers::{
    AcpProvidersView, ImportResult, ProviderKeyMissingError, ProviderKeyReadError,
    ProviderKeyUnavailableError, ProviderManager, ProviderRecord, ProviderWireApi,
};
// `CLAUDE_MODEL_SLOTS` 通过本 facade 公开再导出：同仓 `pinvou-cli` 的
// `providers add` 预检与 `ProviderManager::save` 共用同一 claude 模型槽位
// 列表，消除手工副本漂移；行为不变。
pub use providers::CLAUDE_MODEL_SLOTS;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKeyRefusalKind {
    Unavailable,
    Missing,
}

pub fn classify_provider_key_refusal(error: &anyhow::Error) -> Option<ProviderKeyRefusalKind> {
    if error
        .downcast_ref::<ProviderKeyUnavailableError>()
        .is_some()
    {
        Some(ProviderKeyRefusalKind::Unavailable)
    } else if error.downcast_ref::<ProviderKeyMissingError>().is_some() {
        Some(ProviderKeyRefusalKind::Missing)
    } else if error.downcast_ref::<ProviderKeyReadError>().is_some() {
        Some(ProviderKeyRefusalKind::Unavailable)
    } else {
        None
    }
}
use resource_ledger::{AcpResourceLedger, RuntimeResourceRoot};
// `GIT_OVERRIDE_KEYS` (from `platform::process`) is published through this
// facade re-export: the workspace git env scrubbing in the same-repo
// `pinvou-cli` shares the exact key list with `strip_git_override_env`,
// eliminating hand-copied drift (the CLI-side copy had drifted by three
// keys); behavior is unchanged.
pub use crate::platform::process::GIT_OVERRIDE_KEYS;
// `GIT_IDENTITY_KEYS` (from `platform::process`) is published through this
// facade re-export for the same reason: the CLI's `--mode commit` lane strips
// the exact identity list the GUI's commit lane strips, eliminating the
// hand-copied drift window; behavior is unchanged.
pub use crate::platform::process::GIT_IDENTITY_KEYS;
// `MIN_CODEX_VERSION` 通过本 facade 公开再导出：同仓 `pinvou-cli` 与运行时共用
// 同一最低版本约束，消除手工副本漂移；行为不变。
pub use runtime::MIN_CODEX_VERSION;
// kimi 登录失败脱敏的凭据标记表经本 facade 公开再导出：headless CLI 的登录
// 回显 withholding 门直接复用同一列表（原先 CLI 逐字手抄、无对齐测试）。
pub use login::KIMI_CREDENTIAL_MARKERS;
/// The comparison itself, not only the constants: `pinvou-cli`'s `code`
/// gates (`agents status`, override resolution) consume this so a
/// comparison-semantics change app-side cannot drift behind a CLI-local
/// copy (round-27 review; the fn's module stays private — the re-export is
/// the sanctioned surface, same as the constants beside it).
pub use runtime::version_at_least;
use runtime::{ResolvedCodex, codex_version, probe_codex_runtime};
use store::{AcpConfigDefaultsStore, SessionAgentRecord, SessionMode};
pub use store::{
    AgentBackend, CodexWorkspaceKind, RebindPrefixError, RebindWorkspacePrefixOutcome,
    SessionAgentStore, validate_codex_project_workspace,
};

/// How long a store's cross-process section lock waits for a peer's
/// reload→mutate→persist section before degrading to unlocked operation
/// (with a warning). Generous against human-frequency contention; the bound
/// exists so a peer wedged or SIGSTOP'd inside its section cannot park the
/// GUI's settings worker forever (round-37 review, concurrency lane).
pub(crate) const SECTION_LOCK_TIMEOUT: Duration = Duration::from_secs(10);

/// Cross-process advisory lock over a store's reload→mutate→persist
/// section, shared by the acp stores (`acp-providers.json`,
/// `acp-agent-defaults.json`). The lock file carries no state and the OS
/// releases it when the holder dies, so a crash cannot wedge the store.
/// Best-effort with an observable degrade (round-37 review): if the lock
/// file cannot be opened, the lock syscall fails, or a peer holds the
/// section longer than [`SECTION_LOCK_TIMEOUT`], the caller proceeds
/// unlocked — the pre-lock behavior — but every degrade warns, so the
/// lost-update window is never silent. `label` names the store in warnings.
///
/// Round-46 review: the known hold-length aggravator is keychain I/O
/// inside a section — a parked keychain prompt extends the hold past the
/// timeout by minutes, and only the WAITING side sees the warning.
/// `ProviderManager::switch` and `save`'s active-provider arm read the key
/// authoritatively inside the section for value freshness, and `delete`
/// rechecks/deletes inside to avoid orphaning peer writes; the residual is
/// named at those sites.
pub(crate) fn cross_process_section_lock(lock_path: &Path, label: &str) -> Option<std::fs::File> {
    // The lock file is a sibling of the store file, so on a first-ever
    // mutation in a fresh home its parent does not exist yet — the open
    // below would ENOENT and every mutator would silently degrade to
    // unlocked exactly once, at the moment cross-process exclusion matters
    // most (the write that creates the store). Create the parent first and
    // degrade on a genuine failure the same way the open path does; the
    // persist sites run the same `create_dir_all` afterwards.
    if let Some(parent) = lock_path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!(
                "[pinvou3-app] Unable to create the {label} section lock directory {}: {error}; proceeding without cross-process exclusion",
                parent.display()
            );
            return None;
        }
    }
    let file = match std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)
    {
        Ok(file) => file,
        Err(error) => {
            eprintln!(
                "[pinvou3-app] Unable to open the {label} section lock {}: {error}; proceeding without cross-process exclusion",
                lock_path.display()
            );
            return None;
        }
    };
    // Poll instead of one blocking `lock()`: mutators are human-frequency
    // and the section is a read + a small rename, so contention costs
    // milliseconds — but a peer wedged INSIDE its section (or SIGSTOP'd)
    // must not park a GUI settings action indefinitely, and a refusal on a
    // busy store would surface as a settings error for a transient
    // cross-process race. Past the deadline the window reopens, loudly.
    let deadline = Instant::now() + SECTION_LOCK_TIMEOUT;
    loop {
        match file.try_lock() {
            Ok(()) => return Some(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    eprintln!(
                        "[pinvou3-app] The {label} section lock {} stayed held for over {}s; proceeding without cross-process exclusion — a concurrent write on the other surface may be lost",
                        lock_path.display(),
                        SECTION_LOCK_TIMEOUT.as_secs()
                    );
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(error)) => {
                eprintln!(
                    "[pinvou3-app] The {label} section lock {} could not be locked: {error}; proceeding without cross-process exclusion",
                    lock_path.display()
                );
                return None;
            }
        }
    }
}

/// Run one provider/store section on a blocking worker and map the join
/// failure onto the shared command-surface error. The provider commands'
/// `spawn_blocking` sites repeated the identical clone → spawn → await →
/// join-error chain; this keeps the error string (and therefore every
/// user-visible message) byte-identical while collapsing the repetition.
/// Closures that do not themselves return `Result` translate their
/// fallible half inside (context included) so the join mapping stays
/// shared.
async fn on_blocking<T, F>(f: F) -> anyhow::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    on_blocking_labeled("provider task join error", f).await
}

/// [`on_blocking`] with a caller-chosen join-error label. Holds the single
/// `spawn_blocking` body so the clone → spawn → await → join-error chain
/// stays written exactly once: a join failure maps onto
/// `{join_error_label}: {error}`, keeping every caller's user-visible
/// message byte-identical. `pub(crate)`: shared with the codex command
/// surface, whose session-index joins carry their own label.
pub(crate) async fn on_blocking_labeled<T, F>(join_error_label: &str, f: F) -> anyhow::Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|error| anyhow::anyhow!("{join_error_label}: {error}"))?
}

/// Managed-runtime directory schema retained for compatibility with installs
/// created before the bundled bridge moved past 1.1.5. This is not the
/// bundled adapter version and must not be written to `acp-state.json`.
pub const CODEX_ACP_VERSION: &str = "1.1.5";
const CODEX_ACP_PACKAGE: &str = "@agentclientprotocol/codex-acp";
/// Bundled codex-acp adapter pin. Kept separate from the legacy managed
/// runtime directory schema above so session diagnostics report the truth.
const CODEX_ACP_ADAPTER_VERSION: &str = "2.13.0";
/// Bundled `claude-agent-acp` version. It must match the pin in
/// `scripts/codex-bridge-runtime/package.json` and its lockfile because this
/// value is written to session `acp-state.json` as the declared adapter version.
/// `forkguard_declared_adapter_versions_match_the_bridge_pin` pins the invariant.
pub const CLAUDE_ACP_VERSION: &str = "0.116.0";
const CLAUDE_ACP_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";
const KIMI_ACP_PACKAGE: &str = "kimi acp";
/// Single source of the persisted ACP session-model string
/// (`"{display_name} (ACP)"`): the session creator in `app/commands/codex`
/// writes it, `acp_session_backend` parses it back, and the headless CLI's
/// `code sessions` family consumes it through the facade instead of a
/// hand-copied table (the drift class the GIT_OVERRIDE_KEYS re-exports
/// eliminate). Round-trip pinned by
/// `acp_session_model_name_round_trips_through_acp_session_backend`.
pub fn acp_session_model_name(backend: AgentBackend) -> String {
    format!("{} (ACP)", backend.display_name())
}
/// claude-agent-acp 要求的最低 claude CLI 版本（输出形如 `2.1.163 (Claude Code)`）。
/// `pub` 导出供同仓 `pinvou-cli` 直接引用：CLI 的 `agents status/login` 与本
/// 运行时使用同一最低版本，消除手工副本漂移；GUI 语义不变。
pub const MIN_CLAUDE_VERSION: &str = "2.0.0";
/// npm China mirror registry (Alibaba npmmirror, a syncing mirror of the
/// official registry). Defined in [`crate::platform::download`] (the
/// connector-side tmeet uses it too; platform is the shared downward
/// dependency of both features, avoiding a reverse feature dependency).
/// Used only as the `--registry` retry source for that install/upgrade call
/// and as the latest-version probe fallback when the official
/// registry.npmjs.org is unreachable; it is never written into and does not
/// change the user's npm configuration.
pub(crate) use crate::platform::download::NPM_MIRROR_REGISTRY;
/// Kimi ACP 要求的最低 kimi CLI 版本（裸 semver；旧 Python 版 kimi-cli 已废弃）。
/// `pub` 导出理由同 `MIN_CLAUDE_VERSION`。
pub const MIN_KIMI_VERSION: &str = "0.9.0";
const CODEX_INSTALL_SCRIPT_UNIX: &str = "https://chatgpt.com/codex/install.sh";
const CODEX_INSTALL_SCRIPT_WINDOWS: &str = "https://chatgpt.com/codex/install.ps1";
const CLAUDE_INSTALL_SCRIPT_UNIX: &str = "https://claude.ai/install.sh";
const CLAUDE_INSTALL_SCRIPT_WINDOWS: &str = "https://claude.ai/install.ps1";
const KIMI_INSTALL_SCRIPT_UNIX: &str = "https://code.kimi.com/kimi-code/install.sh";
const KIMI_INSTALL_SCRIPT_WINDOWS: &str = "https://code.kimi.com/kimi-code/install.ps1";

/// codex_acp 测试共用的临时目录夹具（attachments / workspace 的 tests 模块
/// 复用）：`create_dir_all` 建目录，Drop 时 `remove_dir_all` 清理；目录名按
/// `{prefix}-{label}-{pid}-{nonce}` 区分（nonce 取纳秒时间戳，避免并行轮次
/// 碰撞）。基目录由调用方决定，语义不同不强行统一：attachments 的上传校验
/// 强制附件位于 `$HOME` 下（validate_upload_location），夹具必须跟随；
/// workspace 用系统临时目录。
#[cfg(test)]
pub(crate) struct TestDir(PathBuf);

#[cfg(test)]
impl TestDir {
    pub(crate) fn new(base: &Path, prefix: &str, label: &str) -> Self {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = base.join(format!("{prefix}-{label}-{}-{nonce}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Minimum idle time before a rebind may reclaim a resident ACP runtime.
///
/// Part of closing the pre-admission window (review #463 round-8 M1): the
/// authoritative part is [`PromptAdmissionGuard`], which marks a runtime whose
/// sender has resolved it but not yet admitted a turn. This epsilon covers the
/// residual gap between `get_or_spawn`'s in-lock activity refresh and the
/// moment the guard is installed (a function return), and keeps the predicate
/// conservative for any other caller that touches a runtime without going
/// through the guard. The idle reaper mostly rides out the window: its
/// predicate already requires `IDLE_EVICT_AFTER_SECS`, and since round-8
/// should-fix 3 the rebind busy fence also reads `prompt_pending` directly.
///
/// The cost is bounded and honest: a session active within the last second is
/// reported as post-busy rather than reclaimed, and the user's retry (which
/// the dialog now offers) or the idle reaper picks it up.
const REBIND_EVICT_IDLE_EPSILON: Duration = Duration::from_secs(1);

/// Marks the window between resolving a runtime for a prompt and admitting the
/// turn (review #463 round-8 M1).
///
/// `send_message` calls `get_or_spawn` (which refreshes `last_activity` under
/// the sessions lock) and only flips `busy` later, after
/// `prepare_codex_prompt` has run unlocked — and that step is not bounded: it
/// reads and base64-encodes every image attachment synchronously. A rebind
/// eviction landing in that window used to remove and `shutdown()` the runtime
/// the sender was about to prompt, so the user's message died as "Failed".
/// Holding this guard across the whole window makes the runtime observably
/// busy to [`rebind_evictable`]; Drop releases it on every path, including the
/// early returns and panics inside the guarded section, so a failed send can
/// never leave the runtime permanently un-evictable.
///
/// The marker is a COUNT, not a flag (review #463 F2): two senders can hold
/// the window on the same runtime concurrently (both resolved it via
/// `get_or_spawn`, both still preparing). With a plain bool, the first
/// sender's admit+drop cleared pending while the second was still in the
/// unbounded prepare — after the first turn completed and the idle epsilon
/// passed, a rebind eviction could kill the runtime under the remaining
/// sender. fetch_add on install / saturating fetch_sub on Drop keeps the
/// runtime observably pending until the LAST guard releases.
struct PromptAdmissionGuard<'a> {
    pending: &'a AtomicUsize,
}

impl<'a> PromptAdmissionGuard<'a> {
    fn new(pending: &'a AtomicUsize) -> Self {
        pending.fetch_add(1, Ordering::AcqRel);
        Self { pending }
    }
}

impl Drop for PromptAdmissionGuard<'_> {
    fn drop(&mut self) {
        // Paired with the fetch_add in `new`; saturating_sub guards against
        // underflow if a future change ever released a guard twice — a count
        // stuck above zero merely keeps the runtime un-evictable (the
        // conservative direction), while a wrap to usize::MAX would corrupt
        // the count for every later guard pair.
        //
        // Rust 1.99 deprecated fetch_update (renamed to try_update); the MSRV
        // (1.94) predates the new name, so keep the old call.
        #[allow(deprecated)]
        let _ = self
            .pending
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                Some(count.saturating_sub(1))
            });
    }
}

/// The shared "runtime must not be disturbed" flag set (review #463
/// round-13): a prompt in flight, a config sync, or a resolved-but-not-yet-
/// admitted prompt (`prompt_pending`) all count. Single source for the
/// turn-active probe, the rebind busy fence and the rebind eviction
/// predicate — the three had drifted into four hand-encoded copies.
fn rebind_busy_flags(busy: bool, configuring: bool, prompt_pending: bool) -> bool {
    busy || configuring || prompt_pending
}

/// Rebind eviction recheck predicate (pure function, unit-testable; review
/// #463 eviction-tail TOCTOU + round-8 M1): a prompt or config in flight, a
/// runtime whose sender has resolved it but not yet admitted the turn, or
/// activity recent enough to be inside the residual window all block
/// eviction. Unlike the idle reaper there is no 30-minute idle gate and no
/// active-session gate — a rebound runtime must be reclaimed even when
/// recently used so the next prompt respawns in the new directory.
fn rebind_evictable(
    busy: bool,
    configuring: bool,
    prompt_pending: bool,
    idle_for: Duration,
) -> bool {
    !rebind_busy_flags(busy, configuring, prompt_pending) && idle_for >= REBIND_EVICT_IDLE_EPSILON
}

/// Bound on the rebind path's waits for the pool's `sessions` lock (review #463
/// round-10 T13, restored by round-11 B2). `get_or_spawn` holds that lock
/// across the WHOLE cold spawn — including the ACP ready handshake — so an
/// unbounded wait here stalls `rebind_workspace_root` (and the process-wide
/// rebind gate it holds) for as long as some unrelated session takes to
/// start. Mirrors the engine lane's `REBIND_EVICT_GATE_TIMEOUT`: a timeout is
/// reported as busy / "not idle", never as success, and the user's retry
/// converges once the spawn settles.
const REBIND_ACP_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Upper bound on one `session/load` request inside the cold spawn. The
/// pool-wide `sessions` lock is held across the whole spawn (see
/// `get_or_spawn`), so an unbounded load — a peer that accepts `initialize`
/// then wedges before answering `session/load` — would block every ACP
/// session entrypoint indefinitely. 120s covers legitimate large-history
/// restores (initialize itself gets 30s); on expiry the error is surfaced
/// explicitly instead of falling through to the fresh-session path, because
/// the wedged peer would only burn the fresh path's own bound
/// ([`ACP_SESSION_NEW_TIMEOUT`]) before failing anyway — the siblings ride
/// the same connection and hold the same pool lock.
const ACP_SESSION_LOAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Upper bound on one `session/new` request inside the cold spawn. Every
/// caller (fresh session, load-error fallback) runs while the pool-wide
/// `sessions` lock is held, so the same wedged-peer hazard the load timeout
/// closes applies here — an unbounded `session/new` blocked every ACP
/// session entrypoint indefinitely. 120s parity with the load bound:
/// legitimate creation is fast; only a wedged peer needs this long to fail.
const ACP_SESSION_NEW_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Upper bound on one `session/set_config_option` / `session/set_mode`
/// request. `restore_config_values` runs up to three rounds of these inside
/// the spawn's pool-lock window, and the live `set_config_option`/`set_mode`
/// paths hang on the same wedged peer. 30s matches the `initialize` bound:
/// these are small requests, and expiry fails the individual restore as a
/// skipped value (the spawn continues) or the live call as an error.
const ACP_CONFIG_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Retry hints of at least this many milliseconds are phrased in seconds
/// instead of raw ms, so long backoffs read as actionable waits.
const RETRY_HINT_SECONDS_MIN_MS: u128 = 2_000;

/// Complete a claimed turn in the shared order: timing, then admission gate.
///
/// The claim itself is performed by the caller because it also emits the
/// timeline event. A losing path must not close timing or release `busy`: a
/// newer turn may already own both session-level slots.
fn finalize_claimed_turn(busy: &AtomicBool, claimed: bool, close_timing: impl FnOnce()) -> bool {
    if !claimed {
        return false;
    }
    close_timing();
    busy.store(false, Ordering::Release);
    true
}

/// A delayed stop fallback may act only on the exact turn and runtime that
/// were active when Stop was pressed. The sessions lock is held by the caller
/// while evaluating and acting on this result, so replacement cannot race the
/// session-level timing close.
fn cancel_settle_matches<T>(
    registered: Option<&Arc<T>>,
    expected_runtime: &Arc<T>,
    current_turn_id: Option<&str>,
    expected_turn_id: &str,
) -> bool {
    registered.is_some_and(|runtime| Arc::ptr_eq(runtime, expected_runtime))
        && current_turn_id == Some(expected_turn_id)
}

/// The stall ladder belongs to one exact turn. Once another closer removes or
/// replaces that turn, the abandoned prompt future may keep awaiting its ACP
/// response but must never emit another notice or cancellation request.
fn stall_guard_owns_turn(current_turn_id: Option<&str>, expected_turn_id: &str) -> bool {
    current_turn_id == Some(expected_turn_id)
}

/// Result of the rebind eviction take: distinguishes "no resident runtime"
/// (trivially idle — nothing to reclaim, eviction counts as done) from
/// "busy" (in-flight prompt/config sync — the caller must not evict and
/// reports the session as post-busy). `take_session_if_still_idle`'s bare
/// `Option` cannot express that difference. The `Reclaimed` arm hands back
/// the sessions lock still held, so the caller can settle the keyed
/// retirement bookkeeping and flush the journal inside the take's critical
/// section (same contract as `take_session_if_still_idle`).
enum RebindEvictTake<'a, T> {
    Reclaimed(T, MutexGuard<'a, HashMap<String, T>>),
    Busy,
    NoRuntime,
}

/// In-lock recheck + atomic removal for `AcpPool::evict_if_idle_for_rebind`
/// (extracted as a generic so bare components give deterministic tests): the
/// recheck reads current values under the same sessions lock as
/// `take_session_if_still_idle`, and the entry is removed only when idle
/// (neither busy nor configuring). A session whose send_message arrived after
/// the snapshot (busy set) or that is mid config-sync is kept untouched and
/// reported by the command layer as post-busy — an in-flight prompt is never
/// killed as a rebind side effect.
async fn take_session_for_rebind<'a, T>(
    sessions: &'a Mutex<HashMap<String, T>>,
    session_id: &str,
    is_rebind_evictable: impl Fn(&T) -> bool,
) -> RebindEvictTake<'a, T> {
    // The lock wait is bounded (review #463 round-10 T13): a timeout is
    // treated as busy, so a concurrent cold spawn cannot hang the rebind.
    // Cancelling a `Mutex::lock` future never leaves the lock held — no
    // permit was acquired.
    let Ok(mut sessions) = tokio::time::timeout(REBIND_ACP_LOCK_TIMEOUT, sessions.lock()).await
    else {
        return RebindEvictTake::Busy;
    };
    let Some(entry) = sessions.get(session_id) else {
        return RebindEvictTake::NoRuntime;
    };
    if !is_rebind_evictable(entry) {
        return RebindEvictTake::Busy;
    }
    match sessions.remove(session_id) {
        Some(taken) => RebindEvictTake::Reclaimed(taken, sessions),
        None => RebindEvictTake::NoRuntime,
    }
}

/// The fence decision of [`AcpPool::rebind_blocking_sessions`], extracted as
/// a generic so bare components give deterministic tests (same shape as
/// [`take_session_for_rebind`]): one bounded acquisition decides the whole
/// set; a timeout reads as `None` — refuse, never guess.
async fn rebind_blocking_from_sessions<T>(
    sessions: &Mutex<HashMap<String, T>>,
    session_ids: &[String],
    is_blocking: impl Fn(&T) -> bool,
) -> Option<Vec<String>> {
    let sessions = tokio::time::timeout(REBIND_ACP_LOCK_TIMEOUT, sessions.lock())
        .await
        .ok()?;
    Some(
        session_ids
            .iter()
            .filter(|session_id| {
                sessions
                    .get(session_id.as_str())
                    .is_some_and(|runtime| is_blocking(runtime))
            })
            .cloned()
            .collect(),
    )
}

/// 会话类型判定：ACP 后端直接生效；否则按创建时持久化的 `* (ACP)` 模型串兜底。
fn acp_session_backend(backend: AgentBackend, model: &str) -> Option<AgentBackend> {
    backend.is_acp().then_some(backend).or_else(|| {
        AgentBackend::ACP_BACKENDS
            .into_iter()
            .find(|&candidate| acp_session_model_name(candidate) == model)
    })
}

fn same_workspace(left: &Path, right: &Path) -> bool {
    left == right
        || left
            .canonicalize()
            .ok()
            .zip(right.canonicalize().ok())
            .is_some_and(|(left, right)| left == right)
}

pub(super) fn codex_authenticated(codex: &Path) -> bool {
    if [
        "OPENAI_API_KEY",
        "OPENAI_CODEX_ACCESS_TOKEN",
        "CODEX_ACCESS_TOKEN",
    ]
    .into_iter()
    .any(nonempty_env)
    {
        return true;
    }
    // 第三方 Provider（中转）激活时，注入的 key 只存在于被 spawn 的 Codex 子进程
    // env 中，探测进程看不到；config.toml 有指向存在的表且 env_key 非空的
    // model_provider 即视为已认证，避免在 relay 场景误报需要登录。
    if let Ok(raw) = std::fs::read_to_string(
        crate::platform::os::user_home_dir()
            .join(".codex")
            .join("config.toml"),
    ) {
        if providers::codex_config_relay_env_key_present(&raw) {
            return true;
        }
    }
    cli_status_success(codex, &["login", "status"])
}

fn backend_for_acp_state(state: &Value) -> Result<AgentBackend> {
    let package_backend = match state["adapter"]["package"].as_str() {
        Some(CODEX_ACP_PACKAGE) => Some(AgentBackend::CodexAcp),
        Some(CLAUDE_ACP_PACKAGE) => Some(AgentBackend::ClaudeAcp),
        Some(KIMI_ACP_PACKAGE) => Some(AgentBackend::KimiAcp),
        Some(other) => bail!("acp-state.json 包含未知 ACP adapter package: {other}"),
        None => None,
    };
    let agent_backend = state["adapter"]["agentId"]
        .as_str()
        .map(|agent_id| AgentBackend::parse(Some(agent_id)))
        .transpose()?
        .filter(|backend| backend.is_acp());
    if let (Some(package), Some(agent)) = (package_backend, agent_backend) {
        if package != agent {
            bail!("acp-state.json 的 Agent 与 adapter package 不匹配");
        }
    }
    agent_backend
        .or(package_backend)
        .context("acp-state.json 缺少可识别的 ACP Agent")
}

fn acp_mode_from_state(state: &Value) -> Option<String> {
    acp_config_values_from_state(state)
        .remove("mode")
        .or_else(|| {
            state["session"]["modes"]["currentModeId"]
                .as_str()
                .map(str::to_string)
        })
}

fn acp_config_values_from_state(state: &Value) -> HashMap<String, String> {
    state["session"]["config_options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|option| {
            Some((
                option["id"].as_str()?.to_string(),
                option["currentValue"].as_str()?.to_string(),
            ))
        })
        .collect()
}

fn saved_config_values(record: &SessionAgentRecord) -> HashMap<String, String> {
    let mut values = record.acp_config_values.clone();
    if let Some(model_id) = &record.acp_model_id {
        values
            .entry("model".to_string())
            .or_insert_with(|| model_id.clone());
    }
    if let Some(mode_id) = &record.acp_mode_id {
        values
            .entry("mode".to_string())
            .or_insert_with(|| mode_id.clone());
    }
    values
}

fn load_acp_config_values_from_state(
    session_id: &str,
    expected_backend: AgentBackend,
) -> Result<HashMap<String, String>> {
    let state_path = crate::platform::paths::sessions_root()
        .join(session_id)
        .join("acp-state.json");
    let state: Value = serde_json::from_slice(
        &std::fs::read(&state_path)
            .with_context(|| format!("读取 {} 失败", state_path.display()))?,
    )
    .with_context(|| format!("解析 {} 失败", state_path.display()))?;
    if backend_for_acp_state(&state)? != expected_backend {
        bail!("acp-state.json 的 Agent 与会话元数据不匹配");
    }
    Ok(acp_config_values_from_state(&state))
}

fn acp_recovery_record(
    pinvou_session_id: &str,
    expected_backend: AgentBackend,
    state: &Value,
    workspace_path: PathBuf,
    temporary_workspace: &Path,
) -> Result<SessionAgentRecord> {
    if state["pinvouSessionId"].as_str() != Some(pinvou_session_id) {
        bail!("acp-state.json 的 Pinvou 会话 ID 不匹配");
    }
    if !expected_backend.is_acp() {
        bail!("会话元数据不是 ACP Agent");
    }
    let state_backend = backend_for_acp_state(state)?;
    if state_backend != expected_backend {
        bail!(
            "acp-state.json 的 Agent {} 与会话元数据 {} 不匹配",
            state_backend.display_name(),
            expected_backend.display_name()
        );
    }
    let acp_session_id = state["session"]["session_id"]
        .as_str()
        .filter(|value| !value.is_empty())
        .context("acp-state.json 缺少原 ACP session id")?
        .to_string();
    if !workspace_path.is_absolute() {
        bail!("ACP 工作目录记录不是绝对路径");
    }
    let workspace_kind = match state["workspace"]["kind"].as_str() {
        Some("temporary") => {
            if !same_workspace(&workspace_path, temporary_workspace) {
                bail!("acp-state.json 的临时工作目录与会话目录不匹配");
            }
            CodexWorkspaceKind::Temporary
        }
        Some("project") => CodexWorkspaceKind::Project,
        Some(other) => bail!("acp-state.json 包含未知工作目录类型: {other}"),
        None if same_workspace(&workspace_path, temporary_workspace) => {
            CodexWorkspaceKind::Temporary
        }
        None => CodexWorkspaceKind::Project,
    };
    // Keychain snapshot source = the workspace.roots spawn writes to acp-state.json
    // (review #484 round-11 M8): old files lack the key → empty = single-root
    // semantics, the base normalizes by cwd; alignment converges in place via
    // set_session_workspace_roots and never revives a wider set. Non-string /
    // non-absolute entries drop (fail-closed, same absolute-path rule as intake).
    let workspace_roots = state["workspace"]["roots"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_str())
                .map(PathBuf::from)
                .filter(|root| root.is_absolute())
                .collect::<Vec<PathBuf>>()
        })
        .unwrap_or_default();
    // Round-37 M6: the align convergence patch persists the granted
    // ancestors beside the roots — carry them into the recovery record so an
    // index loss no longer revokes them (bounded by the keychain, same as
    // the native sidecar's field; absent key = no grants, fail-safe).
    let explicit_ancestor_roots = state["workspace"]["explicit_ancestor_roots"]
        .as_array()
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_str())
                .map(PathBuf::from)
                .filter(|root| root.is_absolute() && workspace_roots.contains(root))
                .collect::<Vec<PathBuf>>()
        })
        .unwrap_or_default();
    Ok(SessionAgentRecord {
        backend: expected_backend,
        acp_session_id: Some(acp_session_id),
        acp_model_id: state["session"]["current_model_id"]
            .as_str()
            .map(str::to_string),
        acp_mode_id: acp_mode_from_state(state),
        acp_config_values: acp_config_values_from_state(state),
        workspace_kind,
        workspace_path: (workspace_kind == CodexWorkspaceKind::Project).then_some(workspace_path),
        workspace_roots,
        explicit_ancestor_roots,
        mode: SessionMode::Plain,
    })
}

fn load_acp_recovery_record(
    session_id: &str,
    expected_backend: AgentBackend,
    session_store: &SessionStore,
) -> Result<SessionAgentRecord> {
    let temporary_workspace = session_store.session_roots(session_id)?.execution;
    let session_root = crate::platform::paths::sessions_root().join(session_id);
    let state_path = session_root.join("acp-state.json");
    let state: Value = serde_json::from_slice(
        &std::fs::read(&state_path)
            .with_context(|| format!("读取 {} 失败", state_path.display()))?,
    )
    .with_context(|| format!("解析 {} 失败", state_path.display()))?;
    let workspace_path = if let Some(path) = state["workspace"]["path"]
        .as_str()
        .filter(|value| !value.is_empty())
    {
        PathBuf::from(path)
    } else {
        let baseline_path = session_root.join("codex-workspace-baseline.json");
        let baseline: Value = serde_json::from_slice(
            &std::fs::read(&baseline_path)
                .with_context(|| format!("读取 {} 失败", baseline_path.display()))?,
        )
        .with_context(|| format!("解析 {} 失败", baseline_path.display()))?;
        baseline["workspace_path"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .context("Codex 工作区基线缺少 workspace_path")?
    };
    acp_recovery_record(
        session_id,
        expected_backend,
        &state,
        workspace_path,
        &temporary_workspace,
    )
}

/// 启动时原生代码会话 sidecar 恢复/回填/清理的统计，供真实恢复信号计数与测试断言。
#[derive(Debug, Default, PartialEq, Eq)]
struct SidecarRecoverySummary {
    /// 真实从 sidecar 恢复的索引记录数（索引完好不误报）。
    restored: usize,
    /// 索引在而 sidecar 缺失时按索引补写的 sidecar 数。
    backfilled: usize,
    /// 已被 ACP 会话占用、作为残留清理的 sidecar 数。
    cleaned: usize,
    /// Dead index entries removed: code entries whose durable session record
    /// (`sessions/<id>.json`) is gone.
    pruned_dead_entries: usize,
    /// Ghost sidecars removed: sidecar files of record-less dirs whose owner
    /// record is also gone (the emptied dir is then removed best-effort; a
    /// dir holding other content survives).
    cleaned_ghost_sidecars: usize,
}

/// Owner liveness probe for deletions: does the durable record
/// `sessions/<id>.json` still exist? Delegates to the shared
/// `SessionAgentStore::owner_record_state` core (same path and stat judgment
/// as the private store.rs probe `binding_owner_exists`, enforced by code),
/// with a more conservative disposition: invalid ids and probe errors count
/// as ALIVE — the caller decides deletions from this probe, and a deletion
/// must never rest on "uncertain"; the read side's "invalid id ⇒ no owner"
/// disposition does not apply to deletion. Only a genuine NotFound (including
/// a non-file entry at the record path) counts as dead.
fn code_session_owner_alive(agents: &SessionAgentStore, session_id: &str) -> bool {
    match agents.owner_record_state(session_id) {
        store::OwnerRecordState::Live => true,
        // Only a real NotFound counts as dead: it is better to miss a
        // deletion than to make a wrong one.
        store::OwnerRecordState::NotFound => false,
        store::OwnerRecordState::InvalidId => true,
        store::OwnerRecordState::ProbeError(kind) => {
            eprintln!(
                "[pinvou3-app] code session owner probe failed, treating {session_id} as live (io kind: {kind})"
            );
            true
        }
    }
}

/// Boot-time prune of dead index entries: retention evictions delete the
/// `sessions/<id>.json` record and the `<id>/` directory but never touch
/// `session-agents.json`, so code entries in the index can outlive their
/// owner — the backfill would rebuild a sidecar dir for them on every boot,
/// and a sidecar surviving next to a lost index entry would be restored
/// into the index again: a ghost factory repeating on every boot. Code
/// entries whose owner is dead (only a real NotFound counts as dead, see
/// `code_session_owner_alive`) are removed together with their sidecar/dir:
/// `remove` does index removal + persist + sidecar cleanup in one step
/// (NotFound tolerated). Only code-mode entries are handled: ACP leftovers
/// are cleaned by the scan's existing branch. Returns the number of removed
/// entries. Iteration runs over the in-memory index (see
/// `SessionAgentStore::session_ids`), so an unparsable index file simply
/// leaves nothing to iterate and no deletion is ever based on a state that
/// would not be persisted.
fn prune_dead_code_index_entries(agents: &SessionAgentStore) -> usize {
    let mut pruned = 0usize;
    for session_id in agents.session_ids() {
        if !agents.get(&session_id).mode.is_code() {
            continue;
        }
        if code_session_owner_alive(agents, &session_id) {
            continue;
        }
        match agents.remove(&session_id) {
            Ok(()) => {
                pruned += 1;
                eprintln!(
                    "[pinvou3-app] pruned dead native code session index record for {session_id}"
                );
            }
            Err(error) => eprintln!(
                "[pinvou3-app] native code session {session_id} index prune failed: {error:#}"
            ),
        }
    }
    pruned
}

/// 扫描 session 私有目录中的原生代码会话权威 sidecar，恢复辅助索引缺失的
/// 原生代码会话记录，并回填索引在而 sidecar 缺失的记录。
///
/// sidecar（`code-session.json`）随会话存续，是跨进程的权威真相源；辅助索引
/// `session-agents.json` 可损坏/丢失后据此重建。扫描根与 sidecar 读取根同源
/// （均由辅助索引路径派生，见 `store::code_session_sidecar_root`），避免两处
/// 根定义漂移。对每个 sidecar：索引已持有 code 模式记录时跳过（不误报
/// 恢复）；会话已被 ACP 占用时 sidecar 属历史残留，直接清理而非反复重试；
/// a record-less dir whose owner record is also gone is deletion leftover —
/// disposed as a ghost without resurrecting the index (once the owner is
/// gone, the sidecar's readability does not matter). The dead-index prune
/// (see `prune_dead_code_index_entries`) runs before the scan so the scan
/// and the backfill cannot resurrect deleted sessions' index entries or
/// rebuild their sidecar dirs.
fn restore_code_native_sessions_from_sidecars(
    agents: &SessionAgentStore,
) -> SidecarRecoverySummary {
    let mut summary = SidecarRecoverySummary::default();
    // Dead index entries go first: retention deletes records and dirs but
    // never the agents index, so pruning first cuts the backfill's "rebuild
    // a sidecar dir for a dead entry" leg of the ghost-factory loop.
    summary.pruned_dead_entries = prune_dead_code_index_entries(agents);
    // Shared iterator (review #463 round-8 elegance): the scan root, the
    // "no sessions directory is normal" case and the unreadable-entry logging
    // are defined once next to the sidecar readers, so the boot restore and
    // both rebind scans cannot drift apart again.
    for session_id in store::code_session_dir_ids(agents.path(), "native code session restore") {
        let record = agents.get(&session_id);
        if record.mode.is_code() {
            // 索引完好无需恢复：不计入 restored，避免每次启动误报恢复信号。
            continue;
        }
        if record.backend.is_acp() {
            // The session is already ACP-bound: the sidecar is a historical
            // leftover, restoring it would be rejected, so dispose of it and
            // log truthfully instead of re-reporting degraded on every boot.
            // Count and log only when the sidecar file was really removed: a
            // normal ACP session's dir holds no code-session.json, so an
            // unconditional count would turn every boot into a false cleanup
            // report.
            if store::remove_code_session_sidecar(agents.path(), &session_id) {
                summary.cleaned += 1;
                eprintln!(
                    "[pinvou3-app] removed leftover native code session sidecar for ACP session {session_id}"
                );
            }
            continue;
        }
        // Ghost dir: no index record and the durable record is gone —
        // deletion leftover. Restoring from it would only resurrect a ghost
        // index entry; like the ACP-leftover branch above, dispose instead
        // of resurrecting. Checked before the sidecar read on purpose: a
        // corrupt or future-version `code-session.json` in a dead owner's
        // dir must converge too, not log a parse error every boot forever.
        // Only the sidecar file plus the now-empty dir are removed, so a
        // leftover dir holding other content survives untouched. The count
        // and log fire only when the sidecar file was really removed: a
        // dead owner's bare dir (no sidecar) removes nothing, and counting
        // it would repeat a false report on every boot forever.
        if !code_session_owner_alive(agents, &session_id) {
            if store::remove_code_session_sidecar(agents.path(), &session_id) {
                summary.cleaned_ghost_sidecars += 1;
                eprintln!(
                    "[pinvou3-app] removed ghost native code session sidecar for deleted session {session_id}"
                );
            }
            continue;
        }
        // Round-44 review: the sidecar content is re-read under the section
        // lock inside the restore (the enumeration snapshot can be stale in
        // both directions), so the scan only needs its existence as a
        // pre-filter.
        if store::read_code_session_sidecar(agents.path(), &session_id).is_none() {
            continue;
        }
        match agents.restore_missing_code_session_record(&session_id) {
            Ok(true) => {
                summary.restored += 1;
                eprintln!("[pinvou3-app] recovered native code session index for {session_id}");
            }
            Ok(false) => {}
            Err(error) => eprintln!(
                "[pinvou3-app] native code session {session_id} remains degraded: {error:#}"
            ),
        }
    }
    // 回填自愈：索引在而 sidecar 缺失（修复前构建的存量会话，或绑定时 sidecar
    // 写失败）时按索引补写 sidecar，写失败逐条记日志。Round-43 review：回填
    // 与恢复同走 section 锁，索引损坏时拒绝（fail-closed）而不是对不可读表
    // 回填，处理方式与上方恢复臂一致。
    match agents.backfill_missing_code_session_sidecars() {
        Ok(backfilled) => summary.backfilled = backfilled,
        Err(error) => {
            eprintln!("[pinvou3-app] native code session sidecar backfill skipped: {error:#}")
        }
    }
    if summary.restored > 0 {
        eprintln!(
            "[pinvou3-app] recovered {} native code session index record(s) from sidecars",
            summary.restored
        );
    }
    if summary.backfilled > 0 {
        eprintln!(
            "[pinvou3-app] backfilled {} missing native code session sidecar(s) from index",
            summary.backfilled
        );
    }
    if summary.pruned_dead_entries > 0 {
        eprintln!(
            "[pinvou3-app] pruned {} dead native code session index record(s)",
            summary.pruned_dead_entries
        );
    }
    if summary.cleaned_ghost_sidecars > 0 {
        eprintln!(
            "[pinvou3-app] removed {} ghost native code session sidecar(s)",
            summary.cleaned_ghost_sidecars
        );
    }
    summary
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexAcpStatus {
    pub agent_id: &'static str,
    pub agent_name: &'static str,
    /// 实际探测到的 CLI 版本（`--version` 原始输出）；未探测到时为 None。
    pub version: Option<String>,
    /// 检测到官方新版本时的升级目标；已是最新、离线或接口异常时为 None。
    pub latest_version: Option<String>,
    /// CLI 存在且满足最低兼容版本；官方 latest 仅通过 update_available 提醒。
    pub installed: bool,
    /// 当前 CLI 低于官方最新版；这是可暂缓的升级提醒，不阻止继续使用。
    pub update_available: bool,
    /// Agent 明确报告必须升级；这是不可暂缓的动态门禁。
    pub update_required: bool,
    pub bridge_ready: bool,
    pub node_supported: bool,
    pub codex_available: bool,
    pub runtime_source: Option<&'static str>,
    /// 该 Agent CLI 的最低版本要求（"0.144.6" / "2.0.0" / "0.9.0"）。
    pub min_version: &'static str,
    /// 缺失、低于最低版本或发现官方新版本时前端应提供的安装/升级动作：
    /// "none"（已合规）/ "brew_upgrade"（macOS brew 升级）/
    /// "npm_upgrade"（npm 全局升级）/ "official_script"（官方脚本）/ "manual"。
    pub install_action: &'static str,
    /// 已探测到 CLI 的安装来源："brew" / "npm" / "script"（官方脚本目录）/
    /// null（无 CLI 或来源未知）。
    pub install_source: Option<String>,
    pub authenticated: bool,
    pub login_in_progress: bool,
    pub login_url: Option<String>,
    pub login_code: Option<String>,
    pub login_input_required: bool,
    pub installing: bool,
    /// 安装进行中的实际执行命令行（如 `irm https://claude.ai/install.ps1 | iex`）。
    /// command 事件只在安装开始时发一次，设置页/App 关闭重开后事件流已错过，
    /// 前端靠本字段跨挂载恢复「执行命令」行；安装结束由收口逻辑清除。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_command: Option<String>,
    /// Structured uninstall credential-cleanup warning: the frontend
    /// localizes the zh/en/ja sentence from `count` + redacted `details`
    /// instead of rendering a backend single-language string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keyring_cleanup_warning: Option<KeyringCleanupWarning>,
    /// 安装进行中的输出最新一行（同样供重挂载恢复展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_latest_line: Option<String>,
    /// The outcome of the most recent install/upgrade (recorded when
    /// `install_agent` wraps up, cleared when the next install starts). An
    /// install spanning a settings-panel close/section switch outlives the
    /// initiating frontend instance, so the command return value reaches no
    /// mounted component — the remounted panel converges the restored
    /// in-progress phase from this field instead of stranding forever.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_finished: Option<InstallFinishedInfo>,
    pub error: Option<String>,
    /// 稳定的英文提示代码，前端映射 i18n 文案：
    /// "kimi_cli_missing" / "kimi_auth_required" / "claude_auth_required"。
    pub setup_hint: Option<&'static str>,
}

/// Overall install/upgrade outcome: the frontend maps `ok=false` to "failed"
/// and `cancelled=true` to "cancelled" (no red-error echo, matching the
/// await-side cancel handling). On failure (non-cancelled) `error` carries
/// this run's error chain for the cross-mount heal to echo — some failure
/// paths never write `runtime_errors`, so `status.error` is not necessarily
/// this run's cause.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstallFinishedInfo {
    pub ok: bool,
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Shared install-outcome store (tauri managed state): `install_agent`
/// records the backend's most recent install/upgrade outcome when it wraps
/// up. Complements the one-shot command return value, which only reaches the
/// frontend instance alive at initiation time — after unmount/remount the
/// outcome is only observable through status.
#[derive(Default)]
struct InstallOutcomeStore(parking_lot::RwLock<HashMap<AgentBackend, InstallFinishedInfo>>);

/// 安装进度共享 store（tauri managed state）：安装子进程逐行 emit 时同步记录
/// 执行命令与最新一行，status 查询时带回——前端设置页/App 关闭重开后从
/// status 恢复「执行命令 + 最新一行」进度展示，不依赖一次性事件。
#[derive(Default)]
struct InstallProgressStore(parking_lot::RwLock<HashMap<AgentBackend, InstallProgressInfo>>);

#[derive(Default)]
struct InstallProgressInfo {
    command: String,
    latest_line: Option<String>,
}

/// 轻量 ACP Agent 目录项。列表请求只回答“有哪些 Agent”，不触发 CLI、认证、
/// npm 或 Homebrew 探测；具体运行状态由选中 Agent 的状态接口按需返回。
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AcpAgentDescriptor {
    pub agent_id: &'static str,
    pub agent_name: &'static str,
}

#[derive(Debug, Clone, Default)]
struct AgentLoginState {
    in_progress: bool,
    pub(super) url: Option<String>,
    pub(super) code: Option<String>,
    input_required: bool,
    error: Option<String>,
}

/// 安装、升级和运行时错误必须与 Agent 绑定。共享单值会让 Claude/Kimi 的
/// Homebrew 错误显示到 Codex，或让其他 Agent 的成功操作清掉 Codex 升级门禁错误。
#[derive(Clone, Default)]
struct AgentRuntimeErrors {
    inner: Arc<parking_lot::RwLock<HashMap<AgentBackend, String>>>,
}

impl AgentRuntimeErrors {
    fn get(&self, backend: AgentBackend) -> Option<String> {
        self.inner.read().get(&backend).cloned()
    }

    fn set(&self, backend: AgentBackend, error: String) {
        self.inner.write().insert(backend, error);
    }

    fn clear(&self, backend: AgentBackend) {
        self.inner.write().remove(&backend);
    }
}

/// Structured companion of the localized provider-removal-failure clause
/// (round-44 review item 3): the failed provider records per backend. The
/// clause text carries count + ids but cannot be parsed back reliably, so
/// the status-side reconcile reads the recorded failures from here, drops
/// the entries whose records the user has since deleted through the Provider
/// list, rewrites the clause to name only the survivors, and retires it once
/// no failed record remains.
#[derive(Default, Clone)]
struct ProviderRemovalFailureLedger {
    inner: Arc<parking_lot::RwLock<HashMap<AgentBackend, Vec<ProviderRemovalFailure>>>>,
}

impl ProviderRemovalFailureLedger {
    fn get(&self, backend: AgentBackend) -> Option<Vec<ProviderRemovalFailure>> {
        self.inner.read().get(&backend).cloned()
    }

    fn set(&self, backend: AgentBackend, failures: Vec<ProviderRemovalFailure>) {
        self.inner.write().insert(backend, failures);
    }

    fn clear(&self, backend: AgentBackend) {
        self.inner.write().remove(&backend);
    }
}

/// Internal (never serialized) map of unique pointer key → (provider id for
/// display, validated credential pointer) whose keyring deletion failed during
/// an uninstall cleanup. Keyed by POINTER (not provider id) so a later re-import
/// at a new canonical slot cannot conflate two different stranded pointers.
type UnresolvedKeyringCleanup = HashMap<
    String,
    (
        String,
        crate::platform::credential_store::CredentialReference,
    ),
>;

fn unresolved_pointer_key(
    pointer: &crate::platform::credential_store::CredentialReference,
) -> String {
    format!(
        "{}:{}:{}{}",
        pointer.service.len(),
        pointer.service,
        pointer.version,
        pointer.account
    )
}

/// Formats the structured warning for the providers whose keyring residue is
/// still unresolved. Details carry distinct provider ids only (sorted for
/// stability); count matches the number of distinct reported providers.
fn cleanup_warning_for_unresolved(
    unresolved: &UnresolvedKeyringCleanup,
) -> Option<KeyringCleanupWarning> {
    if unresolved.is_empty() {
        return None;
    }
    let mut providers: Vec<String> = unresolved
        .values()
        .map(|(provider_id, _)| provider_id.clone())
        .collect();
    providers.sort_unstable();
    providers.dedup();
    Some(KeyringCleanupWarning {
        count: providers.len(),
        details: providers.join(", "),
    })
}

/// Runs one `cleanup=true` provider pass on a blocking worker. Store records
/// are deleted via `ProviderManager::delete` (commit-first); a prior unresolved
/// pointer not attempted by a live store pass this round is retried at its
/// retained pointer (only when no live store record claims it). Each pointer
/// entry is dropped ONLY when its OWN deletion against a reachable OS keyring
/// succeeded — never because another pointer for the same provider id succeeded.
///
/// Round-32 review: a provider record whose `ProviderManager::delete` itself
/// FAILED (the store commit could not remove it — the record is still on disk)
/// is reported through the third tuple element, SEPARATELY from the
/// post-removal keyring-residue warning. The old shape logged the failure and
/// omitted it from the result, so a last-channel uninstall whose only defect
/// was a failed record deletion returned a clean status.
fn run_provider_keyring_cleanup(
    providers: &ProviderManager,
    agent_id: &str,
    prior_unresolved: &UnresolvedKeyringCleanup,
) -> (
    UnresolvedKeyringCleanup,
    Option<KeyringCleanupWarning>,
    Vec<ProviderRemovalFailure>,
) {
    let mut unresolved = prior_unresolved.clone();
    let mut removal_failures = Vec::new();
    let store_providers = providers.store().state_after_reload(agent_id).providers;
    let mut attempted_pointers = HashSet::new();
    for record in &store_providers {
        let record_pointer = record.validated_credential_pointer(agent_id);
        if let Some(pointer) = &record_pointer {
            attempted_pointers.insert(unresolved_pointer_key(pointer));
        }
        match providers.delete(agent_id, &record.id) {
            Ok(removal) if removal.keyring_warning.is_none() => {
                let deleted_pointer = removal
                    .removed
                    .as_ref()
                    .and_then(|removed| removed.validated_credential_pointer(agent_id))
                    .or(record_pointer);
                if let Some(pointer) = deleted_pointer {
                    unresolved.remove(&unresolved_pointer_key(&pointer));
                }
            }
            Ok(removal) => {
                if let Some(warning) = removal.keyring_warning.as_ref() {
                    log::warn!(
                        "uninstall cleanup keyring warning for {}: {warning}",
                        record.id
                    );
                }
                let pointer = removal
                    .removed
                    .as_ref()
                    .and_then(|removed| removed.validated_credential_pointer(agent_id))
                    .or_else(|| record_pointer.clone())
                    .unwrap_or_else(|| CredentialReference::for_acp_provider(agent_id, &record.id));
                unresolved
                    .entry(unresolved_pointer_key(&pointer))
                    .or_insert_with(|| (record.id.clone(), pointer));
            }
            Err(error) => {
                log::warn!(
                    "uninstall cleanup provider delete failed for {}: {error:#}",
                    record.id
                );
                // The record survived (the store commit failed before any
                // removal). It must reach the RESULT, not only the log, and
                // ride its own channel — folding it into the keyring-residue
                // warning would mislabel a live provider record as keychain
                // residue (round-32 review).
                removal_failures.push(ProviderRemovalFailure {
                    provider_id: record.id.clone(),
                    reason: format!("{error:#}"),
                });
            }
        }
    }
    for (key, (provider_id, pointer)) in prior_unresolved {
        if attempted_pointers.contains(key) || !unresolved.contains_key(key) {
            continue;
        }
        match providers.delete_retained_keyring_pointer_if_unclaimed(agent_id, pointer) {
            Ok(true) => {
                unresolved.remove(key);
            }
            Ok(false) => {
                log::warn!(
                    "uninstall cleanup retained keyring pointer for {provider_id} is now claimed by a live provider record; keeping residue warning and skipping delete"
                );
            }
            Err(error) => {
                log::warn!(
                    "uninstall cleanup keyring retry still failing for {provider_id}: {error}"
                );
            }
        }
    }
    if let Err(error) = providers.store().set_current(agent_id, None) {
        log::warn!("uninstall cleanup could not clear current provider for {agent_id}: {error:#}");
    }
    let warning = cleanup_warning_for_unresolved(&unresolved);
    (unresolved, warning, removal_failures)
}

/// Pool-level uninstall keyring cleanup entry point containing the real
/// `cleanup` gate and retained-map read/write. Extracted so tests execute the
/// exact guard and pool-map lifecycle instead of manual local maps. Returns
/// `Ok(None)` when cleanup was SKIPPED (`cleanup=false`, round-44 review
/// item 3 — skipped must stay distinguishable from resolved) and
/// `Ok(Some(failed_store_removals))` when the pass ran (round-32 review), so
/// the uninstall flow can report them separately from the retained
/// keyring-residue warning.
async fn run_pool_keyring_cleanup_pass(
    providers: &Arc<ProviderManager>,
    backend: AgentBackend,
    agent_id: &str,
    cleanup: bool,
    keyring_cleanup_unresolved: &parking_lot::RwLock<
        HashMap<AgentBackend, UnresolvedKeyringCleanup>,
    >,
    keyring_cleanup_warnings: &parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>>,
) -> Result<Option<Vec<ProviderRemovalFailure>>> {
    if !cleanup {
        return Ok(None);
    }
    let prior_unresolved = keyring_cleanup_unresolved
        .read()
        .get(&backend)
        .cloned()
        .unwrap_or_default();
    let providers = providers.clone();
    let cleanup_agent = agent_id.to_string();
    let (unresolved, cleanup_warning, removal_failures) = tokio::task::spawn_blocking(move || {
        run_provider_keyring_cleanup(&providers, &cleanup_agent, &prior_unresolved)
    })
    .await
    .context("Provider 清理任务异常退出")?;
    apply_provider_keyring_cleanup_result(
        backend,
        unresolved,
        cleanup_warning,
        keyring_cleanup_unresolved,
        keyring_cleanup_warnings,
    );
    Ok(Some(removal_failures))
}

fn apply_provider_keyring_cleanup_result(
    backend: AgentBackend,
    unresolved: UnresolvedKeyringCleanup,
    warning: Option<KeyringCleanupWarning>,
    keyring_cleanup_unresolved: &parking_lot::RwLock<
        HashMap<AgentBackend, UnresolvedKeyringCleanup>,
    >,
    keyring_cleanup_warnings: &parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>>,
) {
    {
        let mut retained = keyring_cleanup_unresolved.write();
        if unresolved.is_empty() {
            retained.remove(&backend);
        } else {
            retained.insert(backend, unresolved);
        }
    }
    let mut warnings = keyring_cleanup_warnings.write();
    match warning {
        Some(warning) => {
            warnings.insert(backend, warning);
        }
        None => {
            warnings.remove(&backend);
        }
    }
}

/// Checks CLI install readiness BEFORE clearing the keyring-residue warning
/// (or its retained retry pointers). An installer exit 0 whose resulting CLI
/// fails readiness did not touch keyring residue and must leave the warning.
fn ensure_agent_install_ready_and_clear_keyring_warning(
    backend: AgentBackend,
    status: &CodexAcpStatus,
    clear_keyring_warning: bool,
    keyring_cleanup_warnings: &parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>>,
    keyring_cleanup_unresolved: &parking_lot::RwLock<
        HashMap<AgentBackend, UnresolvedKeyringCleanup>,
    >,
) -> Result<()> {
    latest::ensure_agent_cli_ready(backend, status)?;
    if clear_keyring_warning {
        keyring_cleanup_warnings.write().remove(&backend);
        keyring_cleanup_unresolved.write().remove(&backend);
    }
    Ok(())
}

/// Merges new uninstall warnings with any pre-existing status error without
/// dropping either; a warning already contained in the existing error is not
/// duplicated.
fn merge_uninstall_warning(existing: Option<String>, warning: &str) -> String {
    match existing {
        Some(existing) if !existing.is_empty() && !existing.contains(warning) => {
            format!("{existing}; {warning}")
        }
        Some(existing) if !existing.is_empty() => existing,
        _ => warning.to_string(),
    }
}

/// Combines a login-flow error with the persistent runtime-error clauses
/// without dropping either (round-38 review item 5). The status folds used
/// `or_else`, so a previous login error masked a just-recorded runtime
/// warning — the uninstall flow's provider-removal-failure clause — in every
/// subsequent status, and the trailing refresh right after the uninstall hid
/// again the clause the uninstall response itself carried. Both messages
/// stay visible until each is resolved; containment dedupes, matching
/// [`merge_uninstall_warning`].
fn merge_status_errors(
    login_error: Option<String>,
    runtime_error: Option<String>,
) -> Option<String> {
    match (login_error, runtime_error) {
        (Some(login), Some(runtime)) => {
            if runtime.contains(&login) {
                Some(runtime)
            } else if login.contains(&runtime) {
                Some(login)
            } else {
                Some(format!("{login}; {runtime}"))
            }
        }
        (login, None) => login,
        (None, runtime) => runtime,
    }
}

/// The stable suffix of the channel-flip uninstall warning (round-16 review
/// P2-5): the interpolated display name and install source live in the
/// prefix, so both recording and retirement match on the part that never
/// changes.
const CHANNEL_FLIP_WARNING_MARKER: &str = "检测到另一渠道的安装仍存在；如需一并移除请再次卸载";

/// Removes every recorded channel-flip uninstall-warning clause from a merged
/// error, leaving unrelated errors untouched (review P2-5: the warning's
/// condition — another channel's install still detected — retires when the
/// LAST installation is removed; the persistent status display would
/// otherwise keep asking the user to uninstall again when no installation and
/// therefore no uninstall action is left).
///
/// The clauses `merge_uninstall_warning` joins with ASCII "; " are split
/// again; the warning text itself only contains the full-width "；", so the
/// separator never cuts inside a warning clause. Returns `None` when no
/// warning clause is present (the caller must leave the error untouched);
/// `Some(remainder)` carries the unrelated text that survives — an EMPTY
/// remainder means the error was only the warning and must be cleared
/// outright.
fn strip_channel_flip_warning(existing: &str) -> Option<String> {
    if !existing.contains(CHANNEL_FLIP_WARNING_MARKER) {
        return None;
    }
    Some(
        existing
            .split("; ")
            .filter(|clause| !clause.contains(CHANNEL_FLIP_WARNING_MARKER))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Retires a recorded channel-flip uninstall warning once the post-uninstall
/// probe reports no installation left (review P2-5). The status readers
/// (`status_for`/`status_for_async`) fold `runtime_errors` into
/// `status.error`, so a warning recorded while another channel's install was
/// still detected would otherwise persist in the display indefinitely —
/// asking the user to uninstall again when no installation, and therefore no
/// uninstall action, is left. Only the warning clauses leave: a coexisting
/// login/runtime error survives in both the store and the status.
fn retire_channel_flip_warning(
    runtime_errors: &AgentRuntimeErrors,
    backend: AgentBackend,
    status_error: &mut Option<String>,
) {
    if let Some(stored) = runtime_errors.get(backend)
        && let Some(remainder) = strip_channel_flip_warning(&stored)
    {
        if remainder.is_empty() {
            runtime_errors.clear(backend);
        } else {
            runtime_errors.set(backend, remainder);
        }
    }
    // Borrow, don't take: an error with no warning clause must survive
    // untouched (a take-then-conditional-restore would DROP an unrelated
    // error when the strip answers None).
    if let Some(remainder) = status_error.as_deref().and_then(strip_channel_flip_warning) {
        *status_error = (!remainder.is_empty()).then_some(remainder);
    }
}

/// The stable suffix of the provider-removal-failure clause (round-32 review):
/// the interpolated failure count and provider ids live in the prefix, so
/// recording and retirement match on the part that never changes. The full-
/// width "；" keeps the "; " clause separator (the same one
/// `merge_uninstall_warning` joins with) from cutting inside the clause.
/// Round-38 review item 5: the guidance names only actions that stay
/// reachable — deleting the leftover records in the Provider list (the
/// status-side reconcile then retires the clause) and retrying the uninstall
/// while an installation (and therefore an uninstall entry point) still
/// exists. The old text unconditionally told the user to retry the uninstall,
/// which the command rejects once the last installation is gone.
const PROVIDER_REMOVAL_FAILURE_MARKER: &str =
    "Provider 记录未能删除，记录仍保留；请在 Provider 列表中删除残留记录，或仍有安装时重试卸载";

/// Renders the user-facing clause for failed uninstall record removals:
/// count + provider ids (same redaction rule as `KeyringCleanupWarning` —
/// per-provider backend diagnostics stay in the logs), ending with the stable
/// marker the retirement matches on.
fn provider_removal_failure_warning(failures: &[ProviderRemovalFailure]) -> String {
    let ids = failures
        .iter()
        .map(|failure| failure.provider_id.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "卸载清理未能删除 {} 个 Provider 记录: {ids}（{PROVIDER_REMOVAL_FAILURE_MARKER}）",
        failures.len()
    )
}

/// Removes every recorded provider-removal-failure clause from a merged
/// error, leaving unrelated errors untouched; mirrors
/// [`strip_channel_flip_warning`]. Returns `None` when no such clause is
/// present (the caller must leave the error untouched); `Some(remainder)`
/// carries the unrelated text that survives — an EMPTY remainder means the
/// error was only the clause and must be cleared outright.
fn strip_provider_removal_failure_warning(existing: &str) -> Option<String> {
    if !existing.contains(PROVIDER_REMOVAL_FAILURE_MARKER) {
        return None;
    }
    Some(
        existing
            .split("; ")
            .filter(|clause| !clause.contains(PROVIDER_REMOVAL_FAILURE_MARKER))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

/// Records (or retires) the uninstall flow's failed provider-record removals
/// in the persistent per-backend error store AND the uninstall response's own
/// error (round-32 review). The status readers (`status_for` /
/// `status_for_async`) fold `runtime_errors` into every subsequent
/// `status.error`, so the failure stays visible across the trailing refresh —
/// a one-shot response clause alone would be wiped by it. Non-empty failures
/// merge the clause without dropping existing errors and are mirrored into
/// the structured ledger; an empty list retires previously recorded clauses
/// and clears the ledger (a later pass that removes every record must not
/// keep demanding a retry).
fn record_or_retire_provider_removal_failures(
    runtime_errors: &AgentRuntimeErrors,
    ledger: &ProviderRemovalFailureLedger,
    backend: AgentBackend,
    failures: &[ProviderRemovalFailure],
    status_error: &mut Option<String>,
) {
    if failures.is_empty() {
        ledger.clear(backend);
        if let Some(stored) = runtime_errors.get(backend)
            && let Some(remainder) = strip_provider_removal_failure_warning(&stored)
        {
            if remainder.is_empty() {
                runtime_errors.clear(backend);
            } else {
                runtime_errors.set(backend, remainder);
            }
        }
        // Borrow, don't take: an error with no matching clause must survive
        // untouched (the same rule retire_channel_flip_warning applies).
        if let Some(remainder) = status_error
            .as_deref()
            .and_then(strip_provider_removal_failure_warning)
        {
            *status_error = (!remainder.is_empty()).then_some(remainder);
        }
        return;
    }
    ledger.set(backend, failures.to_vec());
    let clause = provider_removal_failure_warning(failures);
    // Strip any prior removal-failure clause before merging the fresh one so a
    // retry that narrows the failed set (e.g. [pv-a, pv-b] -> [pv-b]) replaces
    // the stale wider clause instead of appending a second clause beside it,
    // while preserving unrelated errors untouched.
    let strip_or_keep = |existing: Option<String>| -> Option<String> {
        existing.and_then(
            |stored| match strip_provider_removal_failure_warning(&stored) {
                Some(remainder) => (!remainder.is_empty()).then_some(remainder),
                None => Some(stored),
            },
        )
    };
    let merged_stored =
        merge_uninstall_warning(strip_or_keep(runtime_errors.get(backend)), &clause);
    runtime_errors.set(backend, merged_stored);
    *status_error = Some(merge_uninstall_warning(
        strip_or_keep(status_error.take()),
        &clause,
    ));
}

/// Round-38 review item 5, extended by round-44 review item 3: reconciles the
/// recorded provider-removal-failure clause against the provider records that
/// ACTUALLY survive, BY ID. The clause fires when an uninstall's store-record
/// removals failed; records whose deletion the user has since completed
/// through the Provider list (a path that does not run the uninstall flow's
/// own retirement) must stop being named, and the clause retires once no
/// failed record remains — even if unrelated providers keep the list
/// non-empty (the old count-based reconcile kept the original IDs until the
/// WHOLE list was empty). Called from the status composition, so every
/// status view tells the truth about what remains.
fn reconcile_provider_removal_failures(
    runtime_errors: &AgentRuntimeErrors,
    ledger: &ProviderRemovalFailureLedger,
    backend: AgentBackend,
    surviving_provider_ids: &[String],
    status_error: &mut Option<String>,
) {
    let clause_pending = runtime_errors
        .get(backend)
        .is_some_and(|stored| stored.contains(PROVIDER_REMOVAL_FAILURE_MARKER));
    if !clause_pending {
        return;
    }
    let Some(recorded) = ledger.get(backend) else {
        // A clause without ledger entries cannot be matched per ID (defense
        // against future code paths): keep the conservative whole-list
        // behavior — retire only when nothing survives.
        if surviving_provider_ids.is_empty() {
            record_or_retire_provider_removal_failures(
                runtime_errors,
                ledger,
                backend,
                &[],
                status_error,
            );
        }
        return;
    };
    let surviving_failures: Vec<ProviderRemovalFailure> = recorded
        .iter()
        .filter(|failure| {
            surviving_provider_ids
                .iter()
                .any(|id| id == &failure.provider_id)
        })
        .cloned()
        .collect();
    if surviving_failures.len() == recorded.len() {
        return; // nothing resolved: keep the clause as recorded
    }
    // Retire the stale clause from BOTH the store and the status view first
    // (recording a subset with merge semantics would otherwise append a
    // second, narrower clause beside the stale wide one), then re-record the
    // survivors when any remain.
    record_or_retire_provider_removal_failures(runtime_errors, ledger, backend, &[], status_error);
    if !surviving_failures.is_empty() {
        record_or_retire_provider_removal_failures(
            runtime_errors,
            ledger,
            backend,
            &surviving_failures,
            status_error,
        );
    }
}

/// Round-44 review item 3: applies the uninstall flow's cleanup-pass outcome
/// to the recorded clause. ONLY a pass that actually ran can resolve
/// entries — `Some(failures)` records or retires them (empty = every failed
/// record is now gone); `None` means cleanup was SKIPPED (the user unchecked
/// the cleanup box, or the backend has no provider store). The old flow
/// collapsed skipped into resolved: uninstalling a second channel with
/// cleanup unchecked retired the recorded clause while the failed records
/// still existed.
fn record_uninstall_removal_outcome(
    runtime_errors: &AgentRuntimeErrors,
    ledger: &ProviderRemovalFailureLedger,
    backend: AgentBackend,
    pass: Option<&[ProviderRemovalFailure]>,
    status_error: &mut Option<String>,
) {
    let Some(failures) = pass else {
        return; // cleanup skipped: nothing resolved, keep the recorded clause
    };
    record_or_retire_provider_removal_failures(
        runtime_errors,
        ledger,
        backend,
        failures,
        status_error,
    );
}

#[cfg(test)]
mod uninstall_cleanup_aggregation_tests {
    use super::{
        AgentBackend, AgentLoginState, AgentRuntimeErrors, CHANNEL_FLIP_WARNING_MARKER,
        KeyringCleanupWarning, ProviderRemovalFailure, ProviderRemovalFailureLedger,
        RuntimeProbeCache, StatusApp, StatusContext, UnresolvedKeyringCleanup,
        cleanup_warning_for_unresolved, merge_status_errors, merge_uninstall_warning,
        provider_removal_failure_warning, reconcile_provider_removal_failures,
        record_or_retire_provider_removal_failures, record_uninstall_removal_outcome,
        retire_channel_flip_warning, strip_channel_flip_warning,
        strip_provider_removal_failure_warning,
    };
    use crate::platform::credential_store::CredentialReference;
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::AtomicBool;

    /// The warning must cover the remaining unresolved providers (sorted,
    /// deduplicated by map key) and stay None only when nothing unresolved
    /// remains — swallowing a still-unresolved provider would strand residue.
    #[test]
    fn formats_sorted_unresolved_providers_and_stays_none_when_clean() {
        use super::unresolved_pointer_key;
        assert_eq!(
            cleanup_warning_for_unresolved(&UnresolvedKeyringCleanup::new()),
            None
        );
        let p3 = CredentialReference::for_acp_provider("codex", "p3");
        let p1 = CredentialReference::for_acp_provider("codex", "p1");
        let unresolved: UnresolvedKeyringCleanup = [
            (unresolved_pointer_key(&p3), ("p3".to_owned(), p3)),
            (unresolved_pointer_key(&p1), ("p1".to_owned(), p1)),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            cleanup_warning_for_unresolved(&unresolved),
            Some(KeyringCleanupWarning {
                count: 2,
                details: "p1, p3".to_owned(),
            }),
            "provider ids must be reported once each in stable order"
        );
    }

    /// A cleanup warning must survive a prior login/channel-flip error and an
    /// existing channel-flip warning must survive the cleanup warning: the
    /// old overwrite path lost one of the two.
    #[test]
    fn merge_keeps_existing_and_new_warnings() {
        assert_eq!(
            merge_uninstall_warning(Some("login failed".to_owned()), "cleanup warning"),
            "login failed; cleanup warning"
        );
        assert_eq!(
            merge_uninstall_warning(None, "cleanup warning"),
            "cleanup warning"
        );
        assert_eq!(
            merge_uninstall_warning(Some("cleanup warning".to_owned()), "cleanup warning"),
            "cleanup warning",
            "an already-present warning must not be duplicated"
        );
    }

    /// Round-16 review P2-5: the channel-flip warning must retire SEPARATELY
    /// from unrelated errors. The strip matches the stable marker (the
    /// interpolated name/source prefix varies with the recorded install
    /// source), removes every warning clause from a merged string, and
    /// reports "untouched" for an error that carries no such clause.
    #[test]
    fn strip_removes_only_channel_flip_clauses() {
        let warning_script = format!("Codex 已按 script 渠道卸载，但{CHANNEL_FLIP_WARNING_MARKER}");
        let warning_npm = format!("Codex 已按 npm 渠道卸载，但{CHANNEL_FLIP_WARNING_MARKER}");

        // Warning-only: the remainder is empty — the caller must CLEAR the
        // stored error outright instead of keeping an empty string.
        assert_eq!(
            strip_channel_flip_warning(&warning_script),
            Some(String::new())
        );

        // Merged with an unrelated error: only the warning clause leaves.
        assert_eq!(
            strip_channel_flip_warning(&format!("login failed; {warning_script}")),
            Some("login failed".to_owned())
        );

        // Two warnings recorded under different install sources both retire.
        assert_eq!(
            strip_channel_flip_warning(&format!("{warning_script}; {warning_npm}")),
            Some(String::new())
        );
        assert_eq!(
            strip_channel_flip_warning(&format!("login failed; {warning_script}; {warning_npm}")),
            Some("login failed".to_owned())
        );

        // No warning clause: untouched — the caller must leave the error
        // alone (an unrelated error must not be rewritten by the retirement).
        assert_eq!(strip_channel_flip_warning("login failed"), None);
    }

    /// The last uninstall must retire the previously recorded warning from
    /// BOTH the persistent store (the status readers fold it into every
    /// subsequent status) and the uninstall response's own error — otherwise
    /// the persistent display keeps asking the user to uninstall again with
    /// no installation left. Unrelated errors survive in both places.
    #[test]
    fn retire_clears_stored_and_status_warning_but_keeps_unrelated_errors() {
        let backend = AgentBackend::CodexAcp;
        let warning = format!("Codex 已按 script 渠道卸载，但{CHANNEL_FLIP_WARNING_MARKER}");

        // Warning-only: store cleared, status error cleared.
        let errors = AgentRuntimeErrors::default();
        errors.set(backend, warning.clone());
        let mut status_error = Some(warning.clone());
        retire_channel_flip_warning(&errors, backend, &mut status_error);
        assert_eq!(
            errors.get(backend),
            None,
            "the obsolete instruction must not persist in the store"
        );
        assert_eq!(
            status_error, None,
            "the uninstall response must not echo the retired warning"
        );

        // Merged with an unrelated error: the unrelated part survives in
        // both the store and the status.
        let errors = AgentRuntimeErrors::default();
        let merged = format!("login failed; {warning}");
        errors.set(backend, merged.clone());
        let mut status_error = Some(merged);
        retire_channel_flip_warning(&errors, backend, &mut status_error);
        assert_eq!(errors.get(backend).as_deref(), Some("login failed"));
        assert_eq!(status_error.as_deref(), Some("login failed"));

        // An unrelated error carries no warning clause: untouched everywhere.
        let errors = AgentRuntimeErrors::default();
        errors.set(backend, "other runtime error".to_owned());
        let mut status_error = Some("other runtime error".to_owned());
        retire_channel_flip_warning(&errors, backend, &mut status_error);
        assert_eq!(errors.get(backend).as_deref(), Some("other runtime error"));
        assert_eq!(status_error.as_deref(), Some("other runtime error"));
    }

    /// Round-32 review: a failed STORE-RECORD removal must reach the result,
    /// reported SEPARATELY from the keyring-residue warning. Recording merges
    /// the clause into the persistent store AND the response error without
    /// dropping existing errors; an empty failure list retires the clause from
    /// both (a later pass that removes every record must not keep demanding a
    /// retry); unrelated errors survive everywhere.
    #[test]
    fn removal_failures_record_and_retire_separately_from_residue() {
        let backend = AgentBackend::CodexAcp;
        let failures = vec![
            ProviderRemovalFailure {
                provider_id: "pv-a".to_owned(),
                reason: "injected persist failure".to_owned(),
            },
            ProviderRemovalFailure {
                provider_id: "pv-b".to_owned(),
                reason: "injected persist failure".to_owned(),
            },
        ];
        let clause = provider_removal_failure_warning(&failures);
        assert!(
            clause.contains("2 个 Provider 记录") && clause.contains("pv-a, pv-b"),
            "the clause reports count + ids: {clause}"
        );
        assert!(
            clause.contains("Provider 记录未能删除"),
            "the clause carries the stable retirement marker: {clause}"
        );
        assert!(
            !clause.contains("injected persist failure"),
            "per-provider backend diagnostics stay out of the user-facing clause"
        );

        // Recording: store + response error both carry the clause; an
        // existing keyring-residue-style error survives beside it. The
        // structured ledger mirrors the failed records.
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        errors.set(backend, "login failed".to_owned());
        let mut status_error = Some("login failed".to_owned());
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        let stored = errors.get(backend).expect("the clause must persist");
        assert!(
            stored.contains("login failed"),
            "existing error survives: {stored}"
        );
        assert!(
            stored.contains(&clause),
            "the clause is merged in: {stored}"
        );
        assert_eq!(status_error.as_deref(), Some(stored.as_str()));
        assert_eq!(
            ledger.get(backend).as_deref(),
            Some(failures.as_slice()),
            "the ledger mirrors the failed records for the status-side reconcile"
        );

        // Re-recording identical failures must not duplicate the clause.
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        assert_eq!(
            errors.get(backend).as_deref(),
            Some(stored.as_str()),
            "merge_uninstall_warning deduplicates identical clauses"
        );

        // Retirement: a later pass with no failures clears the clause from
        // both the store and the status, and clears the ledger; unrelated
        // errors survive.
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &[],
            &mut status_error,
        );
        assert_eq!(
            errors.get(backend).as_deref(),
            Some("login failed"),
            "the unrelated error must survive the retirement"
        );
        assert_eq!(status_error.as_deref(), Some("login failed"));
        assert_eq!(
            ledger.get(backend),
            None,
            "the retirement must clear the ledger too"
        );

        // Clause-only errors are cleared outright by the retirement.
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        errors.set(backend, clause.clone());
        let mut status_error = Some(clause);
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &[],
            &mut status_error,
        );
        assert_eq!(errors.get(backend), None, "clause-only errors clear");
        assert_eq!(status_error, None, "clause-only response errors clear");

        // The strip helper leaves errors without the marker untouched.
        assert_eq!(strip_provider_removal_failure_warning("login failed"), None);
    }

    /// Round-38 review item 5, extended by round-44 review item 3: the
    /// recorded clause must reconcile against the records that ACTUALLY
    /// survive, BY ID. Unresolved records keep the clause visible in both the
    /// store and the status; once no failed record survives (the user deleted
    /// the leftovers through the Provider list) every status retires it from
    /// both — even if unrelated providers keep the list non-empty — without
    /// touching an unrelated error.
    #[test]
    fn removal_failure_clause_reconciles_against_remaining_records() {
        let backend = AgentBackend::CodexAcp;
        let failures = vec![ProviderRemovalFailure {
            provider_id: "pv-left".to_owned(),
            reason: "injected persist failure".to_owned(),
        }];

        // The failed record survives: the clause stays visible everywhere.
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        let mut status_error = None;
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        let clause = provider_removal_failure_warning(&failures);
        reconcile_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &["pv-left".to_owned(), "pv-unrelated".to_owned()],
            &mut status_error,
        );
        assert!(
            errors
                .get(backend)
                .is_some_and(|stored| stored.contains(&clause)),
            "the failed record still survives, so the clause must stay recorded: {:?}",
            errors.get(backend)
        );
        assert!(
            status_error
                .as_deref()
                .is_some_and(|rendered| rendered.contains(&clause)),
            "the failed record still survives, so the status must keep the clause: {status_error:?}"
        );

        // Every failed record gone (an unrelated provider keeping the list
        // non-empty changes nothing): the clause retires from both places.
        reconcile_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &["pv-unrelated".to_owned()],
            &mut status_error,
        );
        assert_eq!(
            errors.get(backend),
            None,
            "no failed record survives, so the clause must not persist in the store"
        );
        assert_eq!(
            status_error, None,
            "no failed record survives, so the status must not keep the clause"
        );

        // An unrelated error beside the (already retired) clause survives:
        // the reconcile only ever strips the removal-failure clauses.
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        errors.set(backend, "login failed".to_owned());
        let mut status_error = Some("login failed".to_owned());
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        reconcile_provider_removal_failures(&errors, &ledger, backend, &[], &mut status_error);
        assert_eq!(
            errors.get(backend).as_deref(),
            Some("login failed"),
            "the unrelated error must survive the reconcile"
        );
        assert_eq!(status_error.as_deref(), Some("login failed"));
    }

    /// Round-44 review item 3 (zhuowp): the failed IDs reconcile BY ID against
    /// the records that survive. Removing one of two failed leftovers rewrites
    /// the clause to name only the survivor — the count-based reconcile kept
    /// the ORIGINAL failed IDs until the WHOLE provider list was empty.
    #[test]
    fn removal_failure_clause_rewrites_to_the_surviving_ids() {
        let backend = AgentBackend::CodexAcp;
        let failures = vec![
            ProviderRemovalFailure {
                provider_id: "pv-a".to_owned(),
                reason: "injected persist failure".to_owned(),
            },
            ProviderRemovalFailure {
                provider_id: "pv-b".to_owned(),
                reason: "injected persist failure".to_owned(),
            },
        ];

        // pv-a was deleted through the Provider list; pv-b still exists. The
        // clause must stop naming pv-a.
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        let mut status_error = None;
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        reconcile_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &["pv-b".to_owned(), "pv-new".to_owned()],
            &mut status_error,
        );
        let stored = errors.get(backend).expect("pv-b still survives");
        assert!(
            !stored.contains("pv-a") && stored.contains("pv-b"),
            "partial resolution must drop the resolved ID from the clause: {stored}"
        );
        assert!(
            status_error
                .as_deref()
                .is_some_and(|rendered| !rendered.contains("pv-a") && rendered.contains("pv-b")),
            "the status view must stop naming the resolved ID: {status_error:?}"
        );
        assert!(
            ledger
                .get(backend)
                .is_some_and(|remaining| remaining.len() == 1
                    && remaining[0].provider_id == "pv-b"),
            "the ledger must keep only the surviving failure: {:?}",
            ledger.get(backend)
        );

        // All failed records gone, an unrelated provider keeps the list
        // non-empty: the clause retires outright.
        reconcile_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &["pv-new".to_owned()],
            &mut status_error,
        );
        assert_eq!(
            errors.get(backend),
            None,
            "no failed record survives, so the clause must retire even with records remaining"
        );
        assert_eq!(status_error, None);

        // Nothing resolved: the clause stays byte-identical (no rewrite).
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        let mut status_error = None;
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        let stored = errors.get(backend).expect("clause recorded");
        reconcile_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &["pv-a".to_owned(), "pv-b".to_owned()],
            &mut status_error,
        );
        assert_eq!(
            errors.get(backend).as_deref(),
            Some(stored.as_str()),
            "a reconcile that resolves nothing must not rewrite the clause"
        );

        // Retry partial progress: recording a narrower failed set [pv-b] after
        // [pv-a, pv-b] must REPLACE the stale wider clause (preserving any
        // unrelated error), never append a second clause beside it.
        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        errors.set(backend, "login failed".to_owned());
        let mut status_error = Some("login failed".to_owned());
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        let only_b = vec![ProviderRemovalFailure {
            provider_id: "pv-b".to_owned(),
            reason: "still failing".to_owned(),
        }];
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &only_b,
            &mut status_error,
        );
        let expected_retry = format!(
            "login failed; {}",
            provider_removal_failure_warning(&only_b)
        );
        assert_eq!(
            errors.get(backend).as_deref(),
            Some(expected_retry.as_str()),
            "retry reducing [pv-a, pv-b] -> [pv-b] must replace the stale clause and keep unrelated errors"
        );
        assert_eq!(
            status_error.as_deref(),
            Some(expected_retry.as_str()),
            "status_error must likewise replace the stale clause without duplicating"
        );
    }

    /// Round-44 review item 3 (zhuowp): a cleanup pass that was SKIPPED (the
    /// user unchecked the cleanup box) is not a resolution — the recorded
    /// clause and its ledger stay, so uninstalling a second channel with
    /// cleanup unchecked can no longer clear the warning while the failed
    /// records still exist. Only a pass that RAN resolves entries.
    #[test]
    fn skipped_cleanup_pass_does_not_resolve_recorded_failures() {
        let backend = AgentBackend::CodexAcp;
        let failures = vec![ProviderRemovalFailure {
            provider_id: "pv-left".to_owned(),
            reason: "injected persist failure".to_owned(),
        }];

        let errors = AgentRuntimeErrors::default();
        let ledger = ProviderRemovalFailureLedger::default();
        let mut status_error = None;
        record_or_retire_provider_removal_failures(
            &errors,
            &ledger,
            backend,
            &failures,
            &mut status_error,
        );
        let clause = provider_removal_failure_warning(&failures);

        // Skipped pass: the clause and the ledger must survive untouched.
        record_uninstall_removal_outcome(&errors, &ledger, backend, None, &mut status_error);
        assert!(
            errors
                .get(backend)
                .is_some_and(|stored| stored.contains(&clause)),
            "a skipped cleanup pass must not retire the recorded clause: {:?}",
            errors.get(backend)
        );
        assert_eq!(
            ledger.get(backend).as_deref(),
            Some(failures.as_slice()),
            "a skipped cleanup pass must not clear the ledger"
        );

        // A run pass with no failures resolves: retire.
        record_uninstall_removal_outcome(&errors, &ledger, backend, Some(&[]), &mut status_error);
        assert_eq!(errors.get(backend), None);
        assert_eq!(ledger.get(backend), None);
        assert_eq!(status_error, None);

        // A run pass that still fails a record re-records it.
        record_uninstall_removal_outcome(
            &errors,
            &ledger,
            backend,
            Some(&failures),
            &mut status_error,
        );
        assert!(
            errors
                .get(backend)
                .is_some_and(|stored| stored.contains(&clause)),
            "a failing pass re-records the clause: {:?}",
            errors.get(backend)
        );
    }

    /// Round-38 review item 5: a status composed while a previous login error
    /// is still recorded must keep the provider-removal-failure clause
    /// visible beside it — the uninstall response carried the clause, and the
    /// old `or_else` fold let the trailing refresh right after the uninstall
    /// replace it with the login error alone.
    #[test]
    fn removal_failure_clause_survives_a_previous_login_error_in_every_status() {
        let backend = AgentBackend::ClaudeAcp;
        let failures = vec![ProviderRemovalFailure {
            provider_id: "pv-left".to_owned(),
            reason: "injected persist failure".to_owned(),
        }];
        let clause = provider_removal_failure_warning(&failures);

        // The uninstall response's own error carries the clause, and the
        // clause is recorded into the persistent store.
        let ledger = ProviderRemovalFailureLedger::default();
        let runtime_errors = AgentRuntimeErrors::default();
        let mut response_error = None;
        record_or_retire_provider_removal_failures(
            &runtime_errors,
            &ledger,
            backend,
            &failures,
            &mut response_error,
        );
        assert!(
            response_error
                .as_deref()
                .is_some_and(|e| e.contains(&clause))
        );

        // The merge helper must keep both messages...
        let merged = merge_status_errors(
            Some("previous login failed".to_owned()),
            runtime_errors.get(backend),
        )
        .expect("both errors present");
        assert!(
            merged.contains("previous login failed") && merged.contains(&clause),
            "the login error must not mask the removal-failure clause: {merged}"
        );

        // ...and the STATUS FOLD itself (what the immediate refresh reads)
        // must produce the same merged error through the real composition.
        let login_states = parking_lot::RwLock::new(HashMap::from([(
            backend,
            AgentLoginState {
                error: Some("previous login failed".to_owned()),
                ..Default::default()
            },
        )]));
        let installing_agents = parking_lot::RwLock::new(HashSet::new());
        let install_active = parking_lot::RwLock::new(HashSet::new());
        let runtime_probe = parking_lot::RwLock::new(RuntimeProbeCache::default());
        let codex_upgrade_required = AtomicBool::new(false);
        let bundled_claude_adapter = None;
        let warnings = parking_lot::RwLock::new(HashMap::new());
        let context = StatusContext {
            app: StatusApp(None),
            login_states: &login_states,
            installing_agents: &installing_agents,
            install_active: &install_active,
            runtime_errors: &runtime_errors,
            keyring_cleanup_warnings: &warnings,
            runtime_probe: &runtime_probe,
            codex_upgrade_required: &codex_upgrade_required,
            bundled_adapter: None,
            bundled_claude_adapter: &bundled_claude_adapter,
            cli_probe_for: &|_| None,
            cached_agent_authenticated: &|_, _| false,
            resolve_node: &|_| None,
        };
        let status = context.status_for(backend);
        let rendered = status.error.expect("the folded error must survive");
        assert!(
            rendered.contains("previous login failed"),
            "the login error must stay visible: {rendered}"
        );
        assert!(
            rendered.contains(&clause),
            "the removal-failure clause must not be masked by the login error: {rendered}"
        );
    }
}

#[cfg(test)]
mod keyring_cleanup_lifecycle_tests {
    use super::*;

    struct SelectiveDeleteFailStore {
        values: parking_lot::Mutex<HashMap<String, String>>,
        fail_accounts: parking_lot::Mutex<HashSet<String>>,
    }

    impl SelectiveDeleteFailStore {
        fn new() -> Self {
            Self {
                values: parking_lot::Mutex::new(HashMap::new()),
                fail_accounts: parking_lot::Mutex::new(HashSet::new()),
            }
        }
        fn key(reference: &CredentialReference) -> String {
            format!("{}:{}", reference.service, reference.account)
        }
    }

    impl CredentialStore for SelectiveDeleteFailStore {
        fn get(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<Option<String>, crate::platform::credential_store::CredentialError>
        {
            Ok(self.values.lock().get(&Self::key(reference)).cloned())
        }
        fn get_authoritative(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<Option<String>, crate::platform::credential_store::CredentialError>
        {
            self.get(reference)
        }
        fn set(
            &self,
            reference: &CredentialReference,
            value: &str,
        ) -> std::result::Result<(), crate::platform::credential_store::CredentialError> {
            self.values
                .lock()
                .insert(Self::key(reference), value.to_string());
            Ok(())
        }
        fn delete(
            &self,
            reference: &CredentialReference,
        ) -> std::result::Result<(), crate::platform::credential_store::CredentialError> {
            if self.fail_accounts.lock().contains(&reference.account) {
                return Err(crate::platform::credential_store::CredentialError::new(
                    "injected keyring delete failure",
                ));
            }
            self.values.lock().remove(&Self::key(reference));
            Ok(())
        }
        fn os_keyring_unreachable(&self, _reference: &CredentialReference) -> bool {
            false
        }
    }

    fn write_store_records(store_file: &std::path::Path, records: Vec<serde_json::Value>) {
        let value = serde_json::json!({
            "version": 1,
            "agents": {
                "codex": {
                    "providers": records,
                    "current_provider_id": null
                }
            }
        });
        std::fs::write(store_file, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }

    fn record_json(id: &str, pointer: &CredentialReference) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": id,
            "base_url": "https://pv.example.com/v1",
            "wire_api": "openai",
            "credential": {
                "service": pointer.service,
                "account": pointer.account,
                "version": pointer.version,
            },
            "created_at": "2026-01-01T00:00:00Z",
        })
    }

    #[test]
    fn retained_cleanup_tracks_pointers_independently_across_reimport() {
        let root = cleanup_test_root("retained-by-pointer");
        let store_file = root.join("acp-providers.json");
        let store_double = Arc::new(SelectiveDeleteFailStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());

        let p_old = CredentialReference {
            service: CredentialReference::for_acp_provider("codex", "pv-1").service,
            account: "legacy:pv-1-old-custom".to_string(),
            version: 1,
        };
        let p_canon = CredentialReference::for_acp_provider("codex", "pv-1");

        // Pass 1: record uses legacy custom pointer P_old; its delete fails.
        write_store_records(&store_file, vec![record_json("pv-1", &p_old)]);
        store_double.set(&p_old, "sk-old-pold").unwrap();
        store_double
            .fail_accounts
            .lock()
            .insert(p_old.account.clone());
        let (u1, w1, f1) =
            run_provider_keyring_cleanup(&manager, "codex", &UnresolvedKeyringCleanup::new());
        assert!(
            f1.is_empty(),
            "record removal succeeded; no failure to report"
        );
        assert!(u1.contains_key(&unresolved_pointer_key(&p_old)));
        assert!(w1.is_some());
        assert!(
            manager
                .store()
                .record_after_reload("codex", "pv-1")
                .is_none()
        );

        // User re-imports pv-1 at canonical pointer P_canon.
        write_store_records(&store_file, vec![record_json("pv-1", &p_canon)]);
        store_double.set(&p_canon, "sk-new-pcanon").unwrap();

        // Scenario A: P_canon delete succeeds while P_old still fails -> P_old must stay retained + warning kept.
        let (u2, w2, f2) = run_provider_keyring_cleanup(&manager, "codex", &u1);
        assert!(
            f2.is_empty(),
            "record removals still succeed; only keyring fails"
        );
        assert!(
            u2.contains_key(&unresolved_pointer_key(&p_old)),
            "P_old must NOT be dropped just because P_canon succeeded"
        );
        assert!(
            w2.is_some(),
            "residue warning for still-stranded P_old stays"
        );
        assert_eq!(
            store_double.get_authoritative(&p_old).unwrap().as_deref(),
            Some("sk-old-pold")
        );
        assert_eq!(
            store_double.get_authoritative(&p_canon).unwrap(),
            None,
            "P_canon itself was deleted"
        );

        // Scenario B: both P_old and a re-imported P_canon fail -> BOTH tracked (not masked by or_insert).
        write_store_records(&store_file, vec![record_json("pv-1", &p_canon)]);
        store_double.set(&p_canon, "sk-new-pcanon-2").unwrap();
        store_double
            .fail_accounts
            .lock()
            .insert(p_canon.account.clone());
        // Also simulate separate prior P_old still failing by removing pv-1 store record manually? Loop 1 attempts pv-1 delete on store -> fails at keyring after commit -> adds P_canon; prior P_old retried -> fails -> kept.
        let (u3, w3, f3) = run_provider_keyring_cleanup(&manager, "codex", &u2);
        assert!(f3.is_empty());
        assert!(
            u3.contains_key(&unresolved_pointer_key(&p_old))
                && u3.contains_key(&unresolved_pointer_key(&p_canon)),
            "both failed pointers must be retained: {:?}",
            u3.keys()
        );
        assert_eq!(u3.len(), 2);
        assert_eq!(
            w3.as_ref().map(|w| w.count),
            Some(1),
            "distinct provider ids counted once in display"
        );

        // Scenario C: only P_old resolves; P_canon still failing keeps warning & P_canon entry.
        store_double.fail_accounts.lock().remove(&p_old.account);
        let (u4, w4, f4) = run_provider_keyring_cleanup(&manager, "codex", &u3);
        assert!(f4.is_empty());
        assert!(!u4.contains_key(&unresolved_pointer_key(&p_old)));
        assert!(u4.contains_key(&unresolved_pointer_key(&p_canon)));
        assert!(
            w4.is_some(),
            "warning stays while any pointer is still unresolved"
        );

        store_double.fail_accounts.lock().clear();
        let (u5, w5, f5) = run_provider_keyring_cleanup(&manager, "codex", &u4);
        assert!(f5.is_empty());
        assert!(u5.is_empty() && w5.is_none());
        assert_eq!(store_double.get_authoritative(&p_canon).unwrap(), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn retained_retry_skips_pointers_claimed_by_live_records() {
        let root = cleanup_test_root("retained-claimed-skip");
        let store_file = root.join("acp-providers.json");
        let store_double = Arc::new(SelectiveDeleteFailStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());
        let live_ptr = CredentialReference::for_acp_provider("codex", "pv-2");
        write_store_records(&store_file, vec![record_json("pv-2", &live_ptr)]);
        store_double.set(&live_ptr, "sk-live-new-secret").unwrap();

        // Even when invoked directly for a retained pointer, an unclaimed-check refuses to delete live secret.
        let result = manager
            .delete_retained_keyring_pointer_if_unclaimed("codex", &live_ptr)
            .unwrap();
        assert!(
            !result,
            "claimed pointer returns Ok(false) without deleting"
        );
        assert_eq!(
            store_double
                .get_authoritative(&live_ptr)
                .unwrap()
                .as_deref(),
            Some("sk-live-new-secret")
        );

        let orphan_ptr = CredentialReference::for_acp_provider("codex", "pv-absent");
        store_double.set(&orphan_ptr, "sk-orphan").unwrap();
        assert!(
            manager
                .delete_retained_keyring_pointer_if_unclaimed("codex", &orphan_ptr)
                .unwrap(),
            "unclaimed orphan pointer is deleted"
        );
        assert_eq!(store_double.get_authoritative(&orphan_ptr).unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn pool_cleanup_helper_executes_cleanup_gate_and_pool_maps() {
        let root = cleanup_test_root("pool-helper-gate");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Cleanup Target".into(),
                "https://cleanup.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-pool-secret".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let pointer = CredentialReference::for_acp_provider("codex", &created.id);
        let providers = Arc::new(manager);
        let unresolved_map: parking_lot::RwLock<HashMap<AgentBackend, UnresolvedKeyringCleanup>> =
            parking_lot::RwLock::new(HashMap::new());
        let warnings_map: parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>> =
            parking_lot::RwLock::new(HashMap::new());
        let backend = AgentBackend::CodexAcp;

        // cleanup=false must leave store and maps untouched.
        run_pool_keyring_cleanup_pass(
            &providers,
            backend,
            "codex",
            false,
            &unresolved_map,
            &warnings_map,
        )
        .await
        .unwrap();
        assert!(
            providers
                .store()
                .record_after_reload("codex", &created.id)
                .is_some(),
            "cleanup=false must never remove provider records"
        );
        assert!(warnings_map.read().is_empty());

        // cleanup=true failed pass -> unresolved map & warning populated in pool maps.
        store_double.fail_delete();
        run_pool_keyring_cleanup_pass(
            &providers,
            backend,
            "codex",
            true,
            &unresolved_map,
            &warnings_map,
        )
        .await
        .unwrap();
        assert!(warnings_map.read().get(&backend).is_some());
        assert!(
            unresolved_map
                .read()
                .get(&backend)
                .is_some_and(|m| m.len() == 1)
        );

        // cleanup=false retry with store record absent must leave prior map intact.
        run_pool_keyring_cleanup_pass(
            &providers,
            backend,
            "codex",
            false,
            &unresolved_map,
            &warnings_map,
        )
        .await
        .unwrap();
        assert!(warnings_map.read().get(&backend).is_some());

        // cleanup=true success clears pool maps AND deletes stranded secret — passing an empty prior map here fails this assert.
        store_double.clear_fail_delete();
        run_pool_keyring_cleanup_pass(
            &providers,
            backend,
            "codex",
            true,
            &unresolved_map,
            &warnings_map,
        )
        .await
        .unwrap();
        assert!(warnings_map.read().get(&backend).is_none());
        assert!(!unresolved_map.read().contains_key(&backend));
        assert_eq!(store_double.get_authoritative(&pointer).unwrap(), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    use crate::platform::credential_store::{
        CredentialEditAction, CredentialStore, RecordingCredentialStore,
    };

    fn cleanup_test_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "acp-cleanup-lifecycle-{tag}-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create cleanup test root");
        dir
    }

    /// Review scenario: failed cleanup #1 removes provider from store but
    /// records a keyring-residue warning; cleanup #2 `cleanup=true` (provider
    /// no longer in store) must retain the warning until a pass retries and
    /// succeeds at keyring deletion; cleanup #3 with a working keyring clears it.
    #[test]
    fn repeat_cleanup_retains_unresolved_keyring_warning_until_delete_succeeds() {
        let root = cleanup_test_root("repeat-cleanup");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Cleanup Target".into(),
                "https://cleanup.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-stranded-secret".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");
        let pointer = CredentialReference::for_acp_provider("codex", &created.id);

        let unresolved_map: parking_lot::RwLock<HashMap<AgentBackend, UnresolvedKeyringCleanup>> =
            parking_lot::RwLock::new(HashMap::new());
        let warnings_map: parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>> =
            parking_lot::RwLock::new(HashMap::new());
        let backend = AgentBackend::CodexAcp;

        // Cleanup #1: keyring delete fails after provider removed from store.
        store_double.fail_delete();
        let (unresolved1, warning1, failures1) =
            run_provider_keyring_cleanup(&manager, "codex", &UnresolvedKeyringCleanup::new());
        assert!(
            failures1.is_empty(),
            "a keyring-residue failure is not a record-removal failure: {failures1:?}"
        );
        apply_provider_keyring_cleanup_result(
            backend,
            unresolved1,
            warning1,
            &unresolved_map,
            &warnings_map,
        );
        assert!(
            manager
                .store()
                .record_after_reload("codex", &created.id)
                .is_none(),
            "provider record is removed commit-first on pass 1"
        );
        let warning_after_1 = warnings_map
            .read()
            .get(&backend)
            .cloned()
            .expect("pass 1 records keyring cleanup warning");
        assert_eq!(warning_after_1.count, 1);
        assert!(warning_after_1.details.contains(&created.id));
        assert_eq!(
            store_double.get_authoritative(&pointer).unwrap().as_deref(),
            Some("sk-stranded-secret"),
            "failed keyring delete leaves the secret stranded in the keyring"
        );

        // Cleanup #2: provider already gone from store and keyring delete still
        // fails; warning and retained retry entry must NOT disappear.
        let prior2 = unresolved_map
            .read()
            .get(&backend)
            .cloned()
            .unwrap_or_default();
        assert!(prior2.contains_key(&unresolved_pointer_key(&pointer)));
        let (unresolved2, warning2, failures2) =
            run_provider_keyring_cleanup(&manager, "codex", &prior2);
        assert!(
            failures2.is_empty(),
            "no record removal failures: the record is already gone"
        );
        apply_provider_keyring_cleanup_result(
            backend,
            unresolved2,
            warning2,
            &unresolved_map,
            &warnings_map,
        );
        let warning_after_2 = warnings_map
            .read()
            .get(&backend)
            .cloned()
            .expect("warning must survive a non-covering empty-store cleanup pass");
        assert_eq!(warning_after_2, warning_after_1);
        assert!(
            unresolved_map
                .read()
                .get(&backend)
                .is_some_and(|map| map.contains_key(&unresolved_pointer_key(&pointer)))
        );
        assert_eq!(
            store_double.get_authoritative(&pointer).unwrap().as_deref(),
            Some("sk-stranded-secret"),
            "secret still stranded after failed cleanup #2"
        );

        // `cleanup=false` is pinned behaviorally below through the real pool helper.

        // Cleanup #3: keyring delete now succeeds → warning cleared AND the
        // stranded secret is actually removed from the keyring store.
        store_double.clear_fail_delete();
        let prior3 = unresolved_map
            .read()
            .get(&backend)
            .cloned()
            .unwrap_or_default();
        let (unresolved3, warning3, failures3) =
            run_provider_keyring_cleanup(&manager, "codex", &prior3);
        assert!(failures3.is_empty());
        apply_provider_keyring_cleanup_result(
            backend,
            unresolved3,
            warning3,
            &unresolved_map,
            &warnings_map,
        );
        assert!(warnings_map.read().get(&backend).is_none());
        assert!(!unresolved_map.read().contains_key(&backend));
        assert_eq!(
            store_double.get_authoritative(&pointer).unwrap(),
            None,
            "cleanup #3 must actually delete the stranded keyring secret"
        );

        // A fallback-only Ok while OS keyring is unreachable is not proof of deletion.
        let unreachable_ref = CredentialReference::for_acp_provider("codex", "pv-unreachable");
        store_double.set_keyring_unreachable();
        assert!(
            manager
                .delete_retained_keyring_pointer(&unreachable_ref)
                .is_err(),
            "unreachable OS keyring must not report a confirmed keyring deletion"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// `finalize_agent_install` helper must run `ensure_agent_cli_ready` before
    /// deleting the keyring-residue warning: an exit-0 installer whose CLI is
    /// still missing/unready returns Err and leaves both warning maps intact.
    #[test]
    fn finalize_readiness_failure_keeps_keyring_cleanup_warning_until_ready() {
        let warning = KeyringCleanupWarning {
            count: 1,
            details: "pv-residue".to_string(),
        };
        let pointer = CredentialReference::for_acp_provider("codex", "pv-residue");
        let warnings =
            parking_lot::RwLock::new(HashMap::from([(AgentBackend::ClaudeAcp, warning.clone())]));
        let pointer_key = unresolved_pointer_key(&pointer);
        let unresolved = parking_lot::RwLock::new(HashMap::from([(
            AgentBackend::ClaudeAcp,
            UnresolvedKeyringCleanup::from([(
                pointer_key.clone(),
                ("pv-residue".to_string(), pointer),
            )]),
        )]));

        let login_states = parking_lot::RwLock::new(HashMap::new());
        let installing_agents = parking_lot::RwLock::new(HashSet::new());
        let install_active = parking_lot::RwLock::new(HashSet::new());
        let runtime_errors = AgentRuntimeErrors::default();
        let runtime_probe = parking_lot::RwLock::new(RuntimeProbeCache::default());
        let codex_upgrade_required = AtomicBool::new(false);
        let bundled_claude_adapter = None;
        let context = StatusContext {
            app: StatusApp(None),
            login_states: &login_states,
            installing_agents: &installing_agents,
            install_active: &install_active,
            runtime_errors: &runtime_errors,
            keyring_cleanup_warnings: &warnings,
            runtime_probe: &runtime_probe,
            codex_upgrade_required: &codex_upgrade_required,
            bundled_adapter: None,
            bundled_claude_adapter: &bundled_claude_adapter,
            cli_probe_for: &|_| None,
            cached_agent_authenticated: &|_, _| false,
            resolve_node: &|_| None,
        };
        let mut status = context.status_for(AgentBackend::ClaudeAcp);
        assert!(!status.installed, "probe-less status starts not installed");

        let error = ensure_agent_install_ready_and_clear_keyring_warning(
            AgentBackend::ClaudeAcp,
            &status,
            true,
            &warnings,
            &unresolved,
        )
        .expect_err("unready CLI must fail finalize readiness");
        assert!(!format!("{error:#}").is_empty());
        assert_eq!(
            warnings.read().get(&AgentBackend::ClaudeAcp),
            Some(&warning),
            "failed readiness check must leave keyring cleanup warning intact"
        );
        assert!(
            unresolved
                .read()
                .get(&AgentBackend::ClaudeAcp)
                .is_some_and(|map| map.contains_key(&pointer_key)),
            "failed readiness check must retain unresolved retry pointer"
        );

        // Even a ready CLI with clear_error=false (upgrade gate not cleared) must
        // keep the warning; only a successful pass with clear_error=true clears it.
        status.installed = true;
        ensure_agent_install_ready_and_clear_keyring_warning(
            AgentBackend::ClaudeAcp,
            &status,
            false,
            &warnings,
            &unresolved,
        )
        .expect("ready CLI passes readiness");
        assert!(warnings.read().get(&AgentBackend::ClaudeAcp).is_some());

        ensure_agent_install_ready_and_clear_keyring_warning(
            AgentBackend::ClaudeAcp,
            &status,
            true,
            &warnings,
            &unresolved,
        )
        .expect("ready CLI with clear_error=true succeeds and clears warning");
        assert!(!warnings.read().contains_key(&AgentBackend::ClaudeAcp));
        assert!(!unresolved.read().contains_key(&AgentBackend::ClaudeAcp));
    }

    /// Round-32 review: a provider record whose STORE deletion fails (read-only
    /// data dir) is reported through the pass's third channel — the failed
    /// removal list — while the keyring-residue warning stays untouched (no
    /// keyring delete was attempted for a record that was never removed). The
    /// old shape logged the failure and returned a clean result, so a
    /// last-channel uninstall looked complete while the record survived on
    /// disk.
    #[test]
    #[cfg(unix)]
    fn failed_record_removal_is_reported_separately_from_keyring_residue() {
        use std::os::unix::fs::PermissionsExt;

        let root = cleanup_test_root("removal-failure-reported");
        let store_double = Arc::new(RecordingCredentialStore::new());
        let manager = ProviderManager::new_for_test(&root, store_double.clone());
        let created = manager
            .save(
                "codex",
                None,
                "Stuck Record".into(),
                "https://stuck.example.com/v1".into(),
                None,
                None,
                None,
                ProviderWireApi::Openai,
                Some("sk-stuck-record".into()),
                CredentialEditAction::Replace,
            )
            .expect("keyed create saves");

        // Fault induction mirrors the persist-fault tests in providers/mod.rs:
        // a read-only data dir makes the store commit fail.
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555))
            .expect("make the data dir read-only");
        let fault_induced = std::fs::write(root.join(".persist-fault-probe"), b"x").is_err();
        if !fault_induced {
            std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755))
                .expect("restore the data dir");
            eprintln!("skipping persist-fault test: chmod read-only not enforced on this host");
            return;
        }
        let (unresolved, warning, failures) =
            run_provider_keyring_cleanup(&manager, "codex", &UnresolvedKeyringCleanup::new());
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755))
            .expect("restore the data dir");

        assert_eq!(
            failures.len(),
            1,
            "the failed record deletion must reach the result: {failures:?}"
        );
        assert_eq!(failures[0].provider_id, created.id);
        assert!(
            !failures[0].reason.is_empty(),
            "the failure carries the delete error chain for logs and tests"
        );
        assert!(
            unresolved.is_empty(),
            "a record that was never removed contributes no keyring-residue pointer: {unresolved:?}"
        );
        assert!(
            warning.is_none(),
            "with the residue channel empty the warning must stay None — the failure is reported \
             through its own channel instead"
        );
        assert!(
            manager
                .store()
                .record_after_reload("codex", &created.id)
                .is_some(),
            "the provider record must still be present on disk"
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}

/// Structured in-band warning from `uninstall_acp_agent(cleanup=true)`:
/// `count` is the number of provider cleanup outcomes that failed or left
/// a keyring residue; `details` carries provider ids only (comma-separated),
/// so the frontend can render the localized zh/en/ja sentence without
/// embedding untranslated per-provider backend diagnostics.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct KeyringCleanupWarning {
    pub count: usize,
    pub details: String,
}

/// Round-32 review: a provider record whose `ProviderManager::delete` FAILED
/// during the uninstall cleanup pass — the store commit could not remove it,
/// so the record is still on disk. Reported SEPARATELY from the
/// post-removal keyring-residue warning (which means "record removed, secret
/// possibly stranded"); folding the two together would mislabel a live
/// provider record as keychain residue. `reason` is the delete error chain
/// for logs and tests; the user-facing clause carries provider ids only,
/// same redaction rule as [`KeyringCleanupWarning`].
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProviderRemovalFailure {
    pub provider_id: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexAcpModel {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexAcpSessionInfo {
    pub session_id: String,
    pub current_model_id: Option<String>,
    pub models: Vec<CodexAcpModel>,
    pub modes: Option<SessionModeState>,
    pub config_options: Vec<SessionConfigOption>,
    /// 会话级 Provider 覆盖（F11）：本会话固定使用的 Provider id；null = 跟随全局。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub pending_permissions: Vec<CodexAcpPendingPermission>,
    pub pending_elicitations: Vec<CodexAcpPendingElicitation>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CodexAcpWorkspaceInfo {
    pub workspace_kind: CodexWorkspaceKind,
    pub workspace_path: String,
    pub workspace_available: bool,
}

/// The provider-removal outcome: the refreshed agent status plus, when the
/// keychain delete failed after the store removal committed, the store's
/// in-band warning. The removal is commit-first, so that failure can
/// neither fail the command nor roll it back — the GUI has no user-visible
/// log view, and dropping the warning showed a clean removal while the
/// keychain entry survived untracked (round-51 review: the CLI renders the
/// same warning via its stderr note + JSON `keyring_warning` field; the GUI
/// settings UI renders the returned warning as a localized warning toast).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeletedAcpProvider {
    pub status: CodexAcpStatus,
    /// Why the keyring entry could not be deleted after the removal
    /// committed. Absent on a clean delete.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyring_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAcpPendingPermission {
    pub session_id: String,
    pub tool_call_id: String,
    pub request: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexAcpPendingElicitation {
    pub session_id: String,
    pub elicitation_id: String,
    pub request: serde_json::Value,
}

struct PendingPermission {
    view: CodexAcpPendingPermission,
    option_ids: Vec<String>,
    activity: stall::ActivityClock,
    generation: u64,
    response_tx: oneshot::Sender<RequestPermissionResponse>,
}

struct PendingElicitation {
    view: CodexAcpPendingElicitation,
    activity: stall::ActivityClock,
    generation: u64,
    response_tx: oneshot::Sender<CreateElicitationResponse>,
}

/// Whether a card for `session_id` from exactly `generation` awaits the user.
/// Cards left by an older generation must not count: a dead generation's
/// handler can still be polled after the cancel sweeps, and its late insert
/// would otherwise hold the replacement's stall watchdog open until the user
/// answers a card for a runtime that no longer exists.
fn generation_awaits_user_decision(
    generation: u64,
    session_id: &str,
    pending_permissions: &HashMap<String, PendingPermission>,
    pending_elicitations: &HashMap<String, PendingElicitation>,
) -> bool {
    pending_permissions
        .values()
        .any(|pending| pending.generation == generation && pending.view.session_id == session_id)
        || pending_elicitations.values().any(|pending| {
            pending.generation == generation && pending.view.session_id == session_id
        })
}

async fn take_pending_permission(
    pending: &Mutex<HashMap<String, PendingPermission>>,
    key: String,
    option_id: &str,
) -> Result<PendingPermission> {
    let mut pending = pending.lock().await;
    let request = pending
        .remove(&key)
        .context("权限请求已过期、已回复或不属于当前会话")?;
    if !request
        .option_ids
        .iter()
        .any(|candidate| candidate == option_id)
    {
        pending.insert(key, request);
        bail!("权限选项不属于该请求");
    }
    stall::mark_activity(&request.activity);
    Ok(request)
}

async fn take_pending_elicitation(
    pending: &Mutex<HashMap<String, PendingElicitation>>,
    key: &str,
) -> Result<PendingElicitation> {
    let mut pending = pending.lock().await;
    let request = pending
        .remove(key)
        .context("输入请求已过期、已回复或不属于当前会话")?;
    stall::mark_activity(&request.activity);
    Ok(request)
}

struct AcpSession {
    connection: ConnectionTo<Agent>,
    acp_session_id: String,
    bridge: EventBridge,
    busy: AtomicBool,
    configuring: AtomicBool,
    /// Count of senders between resolving this runtime for a prompt and
    /// admitting the turn, so a rebind eviction cannot shut it down under any
    /// of them (see [`PromptAdmissionGuard`] — counter, not flag, because
    /// concurrent senders share the runtime).
    prompt_pending: AtomicUsize,
    models: Vec<CodexAcpModel>,
    current_model: parking_lot::RwLock<Option<String>>,
    modes: parking_lot::RwLock<Option<SessionModeState>>,
    config_options: parking_lot::RwLock<Vec<SessionConfigOption>>,
    prompt_capabilities: PromptCapabilities,
    kimi_session_id: Option<String>,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
    child: Mutex<Child>,
    /// PID of the process directly spawned by Pinvou. Resource sampling walks
    /// descendants from this stable ownership anchor and never records argv.
    root_pid: u32,
    /// Static agent id (`codex`/`claude`/`kimi`) kept only as the resource
    /// ledger's per-role aggregation label; it carries no process details.
    resource_role: &'static str,
    /// Lifecycle of this spawned runtime generation (running / expected
    /// shutdown / unexpected exit). `get_or_spawn` consults it under the pool
    /// lock so a dead runtime is reclaimed instead of reused blindly, and its
    /// exit feeds the session's crash budget exactly once.
    lifecycle: Arc<RuntimeLifecycle>,
    /// 最近一次请求/响应时刻（空闲回收巡检用）。任何直接到达该会话的请求
    /// （发消息、改配置、状态查询复用）与 prompt 响应返回都会刷新。
    last_activity: parking_lot::Mutex<Instant>,
    /// Turn activity clock shared with the event bridge. Agent events and host
    /// delivery of card answers or cancellation advance it; timeline output
    /// does not. The watchdog uses it independently from the idle-reaping clock.
    activity: stall::ActivityClock,
    /// Session-level pending permission and elicitation maps shared by the pool.
    /// While a user is answering, silence is human think time, not an agent stall.
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    pending_elicitations: Arc<Mutex<HashMap<String, PendingElicitation>>>,
    /// Stall-settlement history; repeated stalls in the window trigger a runtime restart.
    stall_settles: parking_lot::Mutex<stall::StallSettleTracker>,
    /// A previous settlement requested replacement. `get_or_spawn` evicts and
    /// respawns on the next access, restoring context through `session/load`.
    restart_requested: AtomicBool,
    /// Whether this spawn resumed an existing ACP session; see `spawn_session`.
    resumed_session: bool,
    /// Turns awaiting the Stop grace period. Deduplicate per turn so an older
    /// poller cannot prevent the next turn from installing its own fallback.
    cancel_settle_turns: parking_lot::Mutex<HashSet<String>>,
}

impl AcpSession {
    async fn set_mode(&self, mode_id: &str) -> Result<()> {
        set_session_mode(
            &self.connection,
            &self.acp_session_id,
            mode_id,
            || {
                self.modes.read().as_ref().is_some_and(|modes| {
                    modes
                        .available_modes
                        .iter()
                        .any(|mode| mode.id.to_string() == mode_id)
                })
            },
            |current| {
                if let Some(modes) = self.modes.write().as_mut() {
                    modes.current_mode_id = current.into();
                }
            },
        )
        .await
    }

    async fn prompt(self: Arc<Self>, turn_id: String, blocks: Vec<ContentBlock>) -> bool {
        let kimi_diagnostic_cursor = match self.kimi_session_id.as_deref() {
            Some(session_id) => Some(kimi_diagnostic_cursor(session_id).await),
            None => None,
        };
        let result = self.await_prompt_with_stall_guard(&turn_id, blocks).await;
        // 响应返回也算一次活动：长时间流式输出的 turn 结束后重新计空闲。
        self.note_activity();
        match result {
            Ok(response) => {
                // Kimi ACP 将普通 provider failure 映射成 end_turn，详细错误只写入
                // 会话日志。只读取本回合新增日志中的明确失败标记，避免把正常空回复
                // 或历史错误误判为本次失败。
                if let Some(error) = match kimi_diagnostic_cursor {
                    Some(cursor) => kimi_failure_after(&cursor).await,
                    None => None,
                } {
                    self.settle_turn_once(&turn_id, "Failed", Some(&error), None);
                    return false;
                }
                let status = match response.stop_reason {
                    StopReason::EndTurn => "Completed",
                    StopReason::Cancelled => "Interrupted",
                    StopReason::MaxTokens | StopReason::MaxTurnRequests => "LimitReached",
                    StopReason::Refusal => "Refused",
                    _ => "Completed",
                };
                // The watchdog may already have settled this silent turn.
                // The winning claimant owns timing and busy as well.
                self.settle_turn_once(&turn_id, status, None, None);
                false
            }
            Err(error) => {
                let message = format!("ACP Agent: {error}");
                let claimed = self.settle_turn_once(&turn_id, "Failed", Some(&message), None);
                claimed && codex_upgrade_required(&message)
            }
        }
    }

    /// After claiming the timeline turn, close timing and release busy last.
    ///
    /// A late path that loses the claim must not touch session-level timing or
    /// busy because the user may already have started another turn. Responses,
    /// watchdogs, and Stop fallbacks all use this order to prevent reopening
    /// admission before the old turn is claimed.
    fn settle_turn_once(
        &self,
        turn_id: &str,
        status: &str,
        error: Option<&str>,
        recovery_reason: Option<&str>,
    ) -> bool {
        let claimed = self
            .bridge
            .finish_turn_once(turn_id, status, error, recovery_reason);
        let session_id = self.bridge_session_id();
        finalize_claimed_turn(&self.busy, claimed, || {
            crate::features::assistant::timing::finish_turn(&session_id, status, error);
        })
    }

    /// Wait for `session/prompt` and guard against an agent that never responds.
    ///
    /// This response is the host's only terminal signal. An upstream adapter can
    /// omit it when a background notification starts a turn and absorbs the host
    /// prompt as `absorbed_mid_turn` (for example, claude-agent-acp#896), leaving
    /// the UI running until application restart. Escalate silence from notice to
    /// cancellation and then local settlement after a grace period. Keep the SDK
    /// request alive because dropping it cancels ACP and creates misleading
    /// "response never received" noise.
    async fn await_prompt_with_stall_guard(
        &self,
        turn_id: &str,
        blocks: Vec<ContentBlock>,
    ) -> std::result::Result<PromptResponse, agent_client_protocol::Error> {
        let request = self
            .connection
            .send_request(PromptRequest::new(self.acp_session_id.clone(), blocks));
        let mut request = std::pin::pin!(request.block_task());
        let mut ticker = tokio::time::interval(stall::STALL_TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut noticed = false;
        let mut cancel_sent_at: Option<Instant> = None;
        let mut previous_quiet: Option<Duration> = None;
        let mut settled = false;
        loop {
            tokio::select! {
                result = &mut request => return result,
                _ = ticker.tick(), if !settled => {
                    if !stall_guard_owns_turn(
                        self.bridge.current_turn_id().as_deref(),
                        turn_id,
                    ) {
                        // Stop's delayed fallback or another closer already
                        // settled this exact turn. Keep awaiting the ACP
                        // response, but permanently disable this future's
                        // notice/cancel ladder so it cannot act on stale state.
                        settled = true;
                        continue;
                    }
                    if self.awaiting_user_decision().await {
                        // The user is answering a permission or elicitation
                        // card, so silence belongs to the human, not the agent.
                        continue;
                    }
                    if !stall_guard_owns_turn(
                        self.bridge.current_turn_id().as_deref(),
                        turn_id,
                    ) {
                        // The card lookup above awaits two shared maps. Recheck
                        // ownership after that yield before emitting any side
                        // effect for the turn.
                        settled = true;
                        continue;
                    }
                    let quiet = stall::quiet_for(&self.activity);
                    if stall::activity_resumed(previous_quiet, quiet) {
                        noticed = false;
                        cancel_sent_at = None;
                    }
                    previous_quiet = Some(quiet);
                    match stall::stall_step(quiet, noticed, cancel_sent_at.map(|at| at.elapsed())) {
                        stall::StallStep::Idle => {}
                        stall::StallStep::Notice => {
                            noticed = true;
                            self.bridge.emit(
                                "runtime_notice",
                                json!({ "kind": "agent_stall" }),
                            );
                        }
                        stall::StallStep::Cancel => {
                            cancel_sent_at = Some(Instant::now());
                            self.cancel();
                            self.bridge.emit("runtime_notice", json!({ "kind": "agent_stall_cancel" }));
                        }
                        stall::StallStep::Settle => {
                            settled = true;
                            let claimed = self.settle_turn_once(
                                turn_id,
                                "Interrupted",
                                None,
                                Some("agent_stall_timeout"),
                            );
                            if claimed {
                                // Restart only after repeated stalls in one session.
                                // Losing the claim means a Stop fallback or response
                                // already settled the turn, so do not count a phantom
                                // stall or clear the next turn's busy flag.
                                let restart = self.stall_settles.lock().record(Instant::now());
                                if restart {
                                    self.restart_requested.store(true, Ordering::Release);
                                }
                                let kind = if restart { "agent_stall_restart" } else { "agent_stall_settled" };
                                self.bridge.emit("runtime_notice", json!({ "kind": kind }));
                            }
                        }
                    }
                }
            }
        }
    }

    /// Whether a permission or elicitation card awaits the user. Agent silence
    /// is expected while a human reads the card and must not count as a stall.
    async fn awaiting_user_decision(&self) -> bool {
        let session_id = self.bridge.pinvou_session_id();
        let permissions = self.pending_permissions.lock().await;
        let elicitations = self.pending_elicitations.lock().await;
        generation_awaits_user_decision(
            self.lifecycle.generation(),
            session_id,
            &permissions,
            &elicitations,
        )
    }

    fn bridge_session_id(&self) -> String {
        self.bridge.pinvou_session_id().to_string()
    }

    /// 记录一次真实交互（请求到达 / 响应返回）；空闲回收据此判定空闲时长。
    fn note_activity(&self) {
        *self.last_activity.lock() = Instant::now();
    }

    /// 距最近一次活动的时长（保守语义：状态查询等轻量请求也算活动）。
    fn idle_for(&self) -> Duration {
        self.last_activity.lock().elapsed()
    }

    fn cancel(&self) {
        let _ = self
            .connection
            .send_notification(CancelNotification::new(self.acp_session_id.clone()));
    }

    async fn shutdown(&self) {
        // An explicit shutdown is expected: the connection task must not
        // record this completion as an unexpected exit into the crash budget.
        self.lifecycle.begin_expected_shutdown();
        if let Some(tx) = self.shutdown_tx.lock().await.take() {
            let _ = tx.send(());
        }
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }

    fn info(
        &self,
        agent_store: &SessionAgentStore,
        pending_permissions: Vec<CodexAcpPendingPermission>,
        pending_elicitations: Vec<CodexAcpPendingElicitation>,
    ) -> CodexAcpSessionInfo {
        // The session-level Provider override comes from the session record (same source as session_info): filling it in here
        // makes the operation_gate set_model/set_mode/set_config_option return values
        // carry provider too, so the frontend does not briefly show a wrong Provider after a config change.
        let provider = agent_store
            .get(self.bridge.pinvou_session_id())
            .acp_config_values
            .get("provider")
            .cloned();
        CodexAcpSessionInfo {
            session_id: self.acp_session_id.clone(),
            current_model_id: self.current_model.read().clone(),
            models: self.models.clone(),
            modes: self.modes.read().clone(),
            config_options: self.config_options.read().clone(),
            provider,
            pending_permissions,
            pending_elicitations,
        }
    }

    async fn set_config_option(&self, config_id: &str, value_id: &str) -> Result<()> {
        let mut options = self.config_options.read().clone();
        apply_config_option(
            &self.connection,
            &self.acp_session_id,
            &mut options,
            config_id,
            value_id,
        )
        .await?;
        let current_model = current_config_value(&options, "model");
        *self.config_options.write() = options;
        *self.current_model.write() = current_model;
        Ok(())
    }
}

/// 临时会话的执行目录：由 `SessionStore::session_roots` 按会话推导。
/// 代码模块原生会话与 ACP 临时会话共用同一推导与错误语义。
fn session_execution_workspace(session_store: &SessionStore, session_id: &str) -> Result<PathBuf> {
    session_store
        .session_roots(session_id)
        .map(|roots| roots.execution)
        .with_context(|| format!("解析会话 {session_id} 临时工作目录失败"))
}

/// “代码”模块原生（品悟 Engine）会话的工作区信息。
///
/// 临时会话执行目录与 ACP 临时会话一样由 `SessionStore::session_roots` 推导；
/// 项目会话返回绑定的项目目录，available 语义与 ACP 项目分支一致（目录存在即可用）。
fn code_native_workspace_info(
    session_store: &SessionStore,
    session_id: &str,
    record: &SessionAgentRecord,
) -> Result<CodexAcpWorkspaceInfo> {
    if record.workspace_kind == CodexWorkspaceKind::Project {
        let path = record
            .workspace_path
            .clone()
            .context("原生项目会话缺少工作目录记录")?;
        return Ok(CodexAcpWorkspaceInfo {
            workspace_kind: CodexWorkspaceKind::Project,
            workspace_available: path.is_dir(),
            workspace_path: path.to_string_lossy().into_owned(),
        });
    }
    let path = session_execution_workspace(session_store, session_id)?;
    Ok(CodexAcpWorkspaceInfo {
        workspace_kind: CodexWorkspaceKind::Temporary,
        workspace_path: path.to_string_lossy().into_owned(),
        workspace_available: true,
    })
}

/// 安装已取消的结构化错误标记：前端按它收口「已取消」阶段，不依赖中文
/// 文案子串匹配（复审低危 5）。
pub(crate) static INSTALL_CANCELLED_MARKER: &str = "install_cancelled:";

/// Which kind of reclaim is awaiting its replacement notice for a session.
/// The notice kind itself derives from `resumed_session` at publish time;
/// this only records that a disclosure is still owed.
#[derive(Clone, Copy)]
enum RuntimeRestart {
    Stall,
    Crash,
}

#[derive(Clone)]
pub struct AcpPool {
    app: AppHandle,
    sessions: Arc<Mutex<HashMap<String, Arc<AcpSession>>>>,
    shutdown: shutdown::PoolShutdown,
    pending_permissions: Arc<Mutex<HashMap<String, PendingPermission>>>,
    pending_elicitations: Arc<Mutex<HashMap<String, PendingElicitation>>>,
    agents: SessionAgentStore,
    config_defaults: AcpConfigDefaultsStore,
    acp_metadata_backends: Arc<parking_lot::RwLock<HashMap<String, AgentBackend>>>,
    session_store: SessionStore,
    installing_agents: Arc<parking_lot::RwLock<HashSet<AgentBackend>>>,
    /// Active-window registry for `install_agent` (registered at entry,
    /// unregistered after the outcome is recorded): covers the preflight
    /// window and the post-command probe/finalize window. Together with
    /// `installing_agents` it keeps `status.installing` up so that
    /// `installing=false` implies `install_finished` is already in place,
    /// and the remounted panel's install poller never stops in the gap (see
    /// the ProvidersSection heal effect).
    install_active: Arc<parking_lot::RwLock<HashSet<AgentBackend>>>,
    /// 安装子进程 pid 注册表：取消安装时按 pid 杀进程树。
    install_children: Arc<parking_lot::Mutex<HashMap<AgentBackend, u32>>>,
    /// 取消标记：取消命令写入，安装等待侧在失败出口消费并以「安装已取消」收尾。
    install_cancelled: Arc<parking_lot::Mutex<HashSet<AgentBackend>>>,
    /// Monotonic runtime generation counter: every spawned ACP child gets a
    /// fresh generation so per-instance lifecycle state can never be confused
    /// with a replacement's.
    runtime_generation: Arc<AtomicU64>,
    /// Crash budgets per session: repeated unexpected runtime exits inside the
    /// window back off respawns and finally pause automatic rebuilds until the
    /// window clears. Cleared whenever a runtime is deliberately discarded
    /// (evict / rebind / idle reap / stable reuse).
    runtime_crash_budgets: Arc<parking_lot::Mutex<HashMap<String, RuntimeCrashBudget>>>,
    /// Restart disclosures awaiting publication: sessions whose runtime was
    /// reclaimed (stall or crash) whose replacement has not yet emitted the
    /// `agent_session_restarted[_fresh]` notice. The throttled replacement is
    /// published by a later `get_or_spawn` call — the crash budget bails
    /// before spawning — so the disclosure must live in the pool, not in one
    /// call frame (round-3 review MAJOR-1). Cleared by the same deliberate
    /// retirements that clear the crash budget, and consumed at the publish
    /// site together with the call-local restart flags.
    runtime_restart_disclosures: Arc<parking_lot::Mutex<HashMap<String, RuntimeRestart>>>,
    login_states: Arc<parking_lot::RwLock<HashMap<AgentBackend, AgentLoginState>>>,
    login_inputs: Arc<Mutex<HashMap<AgentBackend, ChildStdin>>>,
    codex_upgrade_required: Arc<AtomicBool>,
    runtime_errors: AgentRuntimeErrors,
    /// Structured per-backend ledger of failed provider-record removals
    /// backing the localized clause in `runtime_errors` (round-44 review
    /// item 3); drives the status-side per-ID reconcile.
    provider_removal_failures: ProviderRemovalFailureLedger,
    keyring_cleanup_warnings:
        Arc<parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>>>,
    /// Internal unresolved keyring-residue pointers backing
    /// `keyring_cleanup_warnings`; never exposed through status JSON.
    keyring_cleanup_unresolved:
        Arc<parking_lot::RwLock<HashMap<AgentBackend, UnresolvedKeyringCleanup>>>,
    runtime_probe: Arc<parking_lot::RwLock<RuntimeProbeCache>>,
    runtime_probe_gate: Arc<Mutex<()>>,
    runtime_probe_generation: Arc<AtomicU64>,
    cli_probe: Arc<parking_lot::RwLock<CliProbeCache>>,
    latest_version_probe: LatestVersionProbe,
    cli_probe_gates: Arc<CliProbeGates>,
    auth_cache: Arc<parking_lot::RwLock<HashMap<AgentBackend, CachedAuthStatus>>>,
    auth_probe: Arc<AgentAuthProbeState>,
    bundled_adapter: Option<PathBuf>,
    bundled_claude_adapter: Option<PathBuf>,
    bundled_node: Option<PathBuf>,
    /// 第三方 Provider（中转）管理：store + 凭据 + 三写入器。
    /// Arc is for the command boundary's `spawn_blocking`: the manager's
    /// sync methods poll the section lock and do keychain I/O, which must
    /// leave the async runtime workers (round-46 review).
    providers: Arc<ProviderManager>,
    /// 空闲回收巡检任务句柄。放在 Arc 里由所有 pool clone 共享：pool 本身是
    /// Clone（Tauri State 每次命令取的都是 clone），不能直接 impl Drop，否则
    /// 任一 clone 释放都会误停巡检。pool 是进程级 managed state，巡检随进程
    /// 退出自然终止；guard 的 Drop 清理仅作防御（见 start_idle_reaper 注释）。
    idle_reaper: Arc<parking_lot::Mutex<Option<IdleReaperGuard>>>,
    /// ACP runtime resource ledger: aggregates process count and RSS of the
    /// resident ACP process trees and writes one local diagnostics line only
    /// when the aggregates change enough (no upload, no cmdline/env/path or
    /// any other process detail). Arc + parking_lot mutex so the inspection
    /// tick can sample on a blocking thread.
    resource_ledger: Arc<parking_lot::Mutex<AcpResourceLedger>>,
}

/// Mutually exclusive install/upgrade per Agent; different Agents stay
/// isolated. The guard only covers the external command itself and is
/// dropped explicitly once it finishes: the authenticated gate lifts with it,
/// while `status.installing` keeps being covered by the `install_active`
/// active-window registry until the outcome is recorded (see
/// `install_agent`); Drop still cleans up on early returns and panics.
struct AgentInstallGuard {
    installing_agents: Arc<parking_lot::RwLock<HashSet<AgentBackend>>>,
    backend: AgentBackend,
}

impl AgentInstallGuard {
    fn try_start(
        installing_agents: &Arc<parking_lot::RwLock<HashSet<AgentBackend>>>,
        backend: AgentBackend,
    ) -> Option<Self> {
        if !installing_agents.write().insert(backend) {
            return None;
        }
        Some(Self {
            installing_agents: installing_agents.clone(),
            backend,
        })
    }
}

impl Drop for AgentInstallGuard {
    fn drop(&mut self) {
        self.installing_agents.write().remove(&self.backend);
    }
}

/// Active-window guard for `install_agent`: registers at the entry and is
/// unregistered after the outcome is recorded (Drop also covers early
/// returns and panics). Complements `AgentInstallGuard`, which only covers
/// the external command itself — this guard keeps `status.installing` up
/// from the command entry to the recorded outcome.
struct InstallActiveGuard {
    install_active: Arc<parking_lot::RwLock<HashSet<AgentBackend>>>,
    backend: AgentBackend,
}

impl InstallActiveGuard {
    /// Registers the backend for its whole install lifecycle. `None` when an
    /// install for the same backend is already inside its active window: the
    /// caller must then reject without clearing that run's outcome or cancel
    /// marker, and without recording an outcome of its own — a rejected call
    /// never installed anything, so the stored outcome keeps describing the
    /// most recent real install.
    fn try_start(
        install_active: &Arc<parking_lot::RwLock<HashSet<AgentBackend>>>,
        backend: AgentBackend,
    ) -> Option<Self> {
        if !install_active.write().insert(backend) {
            return None;
        }
        Some(Self {
            install_active: install_active.clone(),
            backend,
        })
    }
}

impl Drop for InstallActiveGuard {
    fn drop(&mut self) {
        self.install_active.write().remove(&self.backend);
    }
}

/// Registration guard for the install child process: registers the pid after a
/// successful spawn and unregisters it on every exit path (completion, failure,
/// timeout, cancel) so a stale pid never kills a process the OS has since reused.
///
/// Reclaim semantics follow whether the direct child has been reaped by a wait:
/// - Not yet reaped (early error return, a panic before the wait, a wait that
///   returned `Err`): the reap state is unknown — the pid may still name a live
///   process, or may already have been freed. The armed `Drop` still reclaims
///   the whole tree by pid as a best effort, because after such an exit nobody
///   can cancel the descendants spawned by npm / the vendor script. Unix kills
///   the process group (the installer runs as its own group leader; ESRCH-safe,
///   at worst a no-op); Windows uses the bounded `taskkill /T`, the same path
///   the cancel command uses — there a freed-and-recycled pid could hit an
///   unrelated tree, accepted because this arm only fires on exits that never
///   reached a terminal wait.
/// - Reaped (the wait returned `Ok`): settle immediately at the wait site
///   through [`InstallChildGuard::settle_reaped`] — after a reap the pid may
///   already be recycled and the `Drop` must never kill by it. The failure and
///   timeout exits then call [`InstallChildGuard::reclaim_group_survivors`]
///   once: unix reclaims the process group (survivors of the leader are still
///   members, an empty group is ESRCH-safe); Windows skips the kill
///   (`taskkill /T` on a dead root cannot reach its orphans).
/// - Explicit success (including the idempotent kind): settled at the same
///   wait site and nothing is reclaimed — the installer wound down its own
///   children.
struct InstallChildGuard {
    install_children: Arc<parking_lot::Mutex<HashMap<AgentBackend, u32>>>,
    backend: AgentBackend,
    pid: Option<u32>,
    armed: bool,
}

impl InstallChildGuard {
    fn register(
        install_children: &Arc<parking_lot::Mutex<HashMap<AgentBackend, u32>>>,
        backend: AgentBackend,
        pid: Option<u32>,
    ) -> Self {
        if let Some(pid) = pid {
            install_children.lock().insert(backend, pid);
        }
        Self {
            install_children: install_children.clone(),
            backend,
            pid,
            armed: true,
        }
    }

    /// The caller's wait returned `Ok`: the direct child has been reaped and
    /// its pid no longer names a live process. Settle immediately at the wait
    /// site — before any further await or fallible step — so a panic in
    /// between can never drop the guard armed on a pid the OS may already
    /// have handed to another process.
    fn settle_reaped(&mut self) {
        self.armed = false;
        // The reaped pid no longer names a live process: drop the registry
        // entry now so a user cancel during the post-wait tail cannot
        // tree-kill by the freed pid (the Drop's removal then finds nothing).
        self.install_children.lock().remove(&self.backend);
    }

    /// Best-effort reclaim of process-group survivors after the leader was
    /// reaped on a failure/timeout exit. Survivors that outlived the leader
    /// are still group members, so one group kill reaches them; an empty
    /// group is ESRCH-safe. Windows skips the kill: `taskkill /T` walks the
    /// parent-child snapshot from the given root, a dead root's orphans are
    /// re-parented and unreachable, and by a possibly recycled pid the kill
    /// would hit an unrelated process tree.
    fn reclaim_group_survivors(&self) {
        if !crate::platform::capabilities::is_windows() {
            if let Some(pid) = self.pid {
                kill_install_process_tree(pid);
            }
        }
    }
}

impl Drop for InstallChildGuard {
    fn drop(&mut self) {
        self.install_children.lock().remove(&self.backend);
        // Unregistering must not keep the entry alive, but an armed Drop — an
        // exit that never reached a terminal wait — still reclaims the whole
        // child tree outside the registry lock. Detached: the Windows kill is
        // bounded (2 s) but must not stall the runtime worker that is
        // unwinding this frame.
        if self.armed {
            if let Some(pid) = self.pid {
                std::thread::spawn(move || kill_install_process_tree(pid));
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RuntimeProbeCache {
    initialized: bool,
    node_version: Option<String>,
    codex: Option<ResolvedCodex>,
    /// 已解析或 PATH/官方目录中版本过旧 codex 的安装来源（"brew"/"npm"/"script"），
    /// 供版本过旧时按来源分派 brew/npm 升级。
    codex_install_source: Option<&'static str>,
}

fn remove_agent_paths(paths: Vec<PathBuf>) -> Result<()> {
    for path in paths {
        if path.is_dir() {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("删除 {} 失败", path.display()))?;
        } else if path.exists() {
            std::fs::remove_file(&path).with_context(|| format!("删除 {} 失败", path.display()))?;
        }
    }
    Ok(())
}

/// 升级失败（含用户取消）时恢复移开的旧二进制：仅在备份仍存在且原路径已空时
/// rename 回去，避免覆盖并发方刚写入的文件。npm 与官方脚本两条升级通道共用。
fn restore_moved_aside_backups(moved_backups: &[(PathBuf, PathBuf)]) {
    for (original, backup) in moved_backups {
        if backup.is_file() && !original.exists() {
            let _ = std::fs::rename(backup, original);
        }
    }
}

/// 升级验证通过后清理 .pre-upgrade 备份，释放磁盘空间（先验证后删除，假成功
/// 时旧二进制备份保留）。
fn discard_moved_aside_backups(moved_backups: &[(PathBuf, PathBuf)]) {
    for (_, backup) in moved_backups {
        let _ = std::fs::remove_file(backup);
    }
}

/// Degradation decision for the `official_script` action (pure-function core,
/// for unit testing):
/// - script source reachable → `official_script` as-is;
/// - unreachable and a local npm fallback exists (matching npm package and a
///   runnable npm) → `npm_upgrade`
///   (`run_npm_global_upgrade` has built-in npmmirror mirror retry);
/// - unreachable and no npm fallback → `None`; the caller reports the
///   original network error and the manual-install hint.
///
/// The same applies to kimi's official_script action: degrade only when its
/// official source (code.kimi.com, reachable from China) is truly
/// unreachable; the normal path is unaffected. This does not contradict the
/// latest probe excluding the npmmirror fallback for kimi — what is excluded
/// there is the version-probe fallback on the normal path, while this is the
/// install fallback when reachability fails (npm is a legitimate install
/// channel for kimi in the first place).
fn official_script_degrade(
    script_reachable: bool,
    npm_fallback_available: bool,
) -> Option<&'static str> {
    if script_reachable {
        Some("official_script")
    } else if npm_fallback_available {
        Some("npm_upgrade")
    } else {
        None
    }
}

/// Whether an npm fallback exists when the script source is unreachable
/// (pure-function core, for unit testing): a matching npm package **and**
/// a findable npm executable — both are required. With a package but no npm,
/// degrading would only fail mid-install with "npm not detected"; the
/// preflight is better off reporting the original network error plus the
/// manual-install hint up front.
fn npm_fallback_available(npm_package: Option<&str>, npm_executable: bool) -> bool {
    npm_package.is_some() && npm_executable
}

/// Whether the official script binary must be moved aside before the npm
/// upgrade (pure-function core, for unit testing): only when the script path
/// is the currently resolved, effective CLI does the script file shadow the
/// new version npm installs into the global directory, making the move
/// meaningful. Sources with higher resolution priority (`PINVOU3_*_CLI_PATH`
/// overrides, the agent SDK binary bundled with the Claude bridge, PATH hits)
/// are not shadowed by the script file — moving aside would not make the
/// upgrade more effective there, and under the ordering where finalize only
/// verifies what is installed and effectiveness validation runs after backup
/// cleanup, it would permanently delete the user's script install (backups
/// are cleaned up once finalize passes, while version effectiveness
/// validation only runs at the install finalize step).
fn npm_move_aside_needed(resolved: Option<&Path>, script_paths: &[PathBuf]) -> bool {
    match resolved {
        Some(path) => script_paths
            .iter()
            .any(|candidate| candidate.as_path() == path),
        // Still move aside when no usable CLI can be resolved: a leftover
        // script is a bad file the resolver does not recognize, and clearing
        // it aside is what lets the post-upgrade probe hit the new version
        // npm installed.
        None => true,
    }
}

/// Borrowed `AppHandle` holder for [`StatusContext`]: derefs to the inner
/// handle when present (production), while unit tests pass `None` and skip
/// the install progress/outcome fills via `is_some()`.
struct StatusApp<'a>(Option<&'a AppHandle>);

impl StatusApp<'_> {
    fn is_some(&self) -> bool {
        self.0.is_some()
    }
}

impl std::ops::Deref for StatusApp<'_> {
    type Target = AppHandle;

    // Every deref site is guarded by `is_some()`: production always holds
    // `Some(&AppHandle)`, while unit tests hold `None` and skip the install
    // progress/outcome fills entirely. The expect documents that invariant.
    #[allow(clippy::expect_used)]
    fn deref(&self) -> &AppHandle {
        self.0.expect("status app handle is present")
    }
}

/// Borrowed fields and probe callbacks for [`AcpPool::status_for`], so both
/// production status branches can run hermetically in unit tests without an
/// `AppHandle` (Tauri's `mock_app` uses `MockRuntime`, and macOS forbids
/// building a `Wry` event loop off the main test thread). `app` is present in
/// production and `None` in unit tests, skipping only install progress/outcome
/// store lookup.
struct StatusContext<'a> {
    app: StatusApp<'a>,
    login_states: &'a parking_lot::RwLock<HashMap<AgentBackend, AgentLoginState>>,
    installing_agents: &'a parking_lot::RwLock<HashSet<AgentBackend>>,
    install_active: &'a parking_lot::RwLock<HashSet<AgentBackend>>,
    runtime_errors: &'a AgentRuntimeErrors,
    keyring_cleanup_warnings: &'a parking_lot::RwLock<HashMap<AgentBackend, KeyringCleanupWarning>>,
    runtime_probe: &'a parking_lot::RwLock<RuntimeProbeCache>,
    codex_upgrade_required: &'a AtomicBool,
    bundled_adapter: Option<&'a Path>,
    bundled_claude_adapter: &'a Option<PathBuf>,
    cli_probe_for: &'a dyn Fn(AgentBackend) -> Option<ResolvedCli>,
    cached_agent_authenticated: &'a dyn Fn(AgentBackend, &Path) -> bool,
    resolve_node: &'a dyn Fn(&Path) -> Option<PathBuf>,
}

impl StatusContext<'_> {
    fn status_for(&self, backend: AgentBackend) -> CodexAcpStatus {
        let login = self
            .login_states
            .read()
            .get(&backend)
            .cloned()
            .unwrap_or_default();
        if backend == AgentBackend::KimiAcp {
            let kimi = (self.cli_probe_for)(backend);
            // status.installing covers the whole install_agent lifecycle
            // (preflight and the post-command probe/finalize window alike);
            // the authenticated gate keeps looking at the install lock only —
            // probes keep running inside the active window and an installed,
            // authenticated agent must not flash as unauthenticated.
            let guard_installing = self.installing_agents.read().contains(&backend);
            let installing = guard_installing || self.install_active.read().contains(&backend);
            let kimi_version = kimi.as_ref().and_then(|cli| cli.version.clone());
            let install_source = kimi
                .as_ref()
                .and_then(|cli| cli.install_source)
                .map(str::to_string);
            let version_supported = kimi_version.as_deref().is_some_and(kimi_version_supported);
            // Kimi 直接 spawn 原生 CLI（kimi acp）：先表达最低版本门禁；官方
            // latest 门禁由异步 status_for_async 在联网查询完成后统一叠加。
            let cli_ready = kimi.is_some() && version_supported;
            let installed = cli_ready;
            let authenticated = !login.in_progress
                && !guard_installing
                && kimi
                    .as_ref()
                    .is_some_and(|cli| (self.cached_agent_authenticated)(backend, &cli.path));
            let mut status = CodexAcpStatus {
                agent_id: "kimi",
                agent_name: "Kimi",
                version: kimi_version,
                latest_version: None,
                installed,
                update_available: false,
                update_required: false,
                // Kimi 直接运行原生 CLI，不依赖独立 Bridge。CLI 是否可用由
                // installed 单独表达，避免未安装时被前端 Bridge 错误分支截断。
                bridge_ready: true,
                // Kimi 不经 Node bridge，Node 字段不适用；node_supported 视为无门槛满足。
                node_supported: true,
                codex_available: cli_ready,
                runtime_source: kimi.as_ref().map(|_| "system"),
                min_version: MIN_KIMI_VERSION,
                install_action: if installed {
                    "none"
                } else {
                    install_action_for(
                        kimi.as_ref().and_then(|cli| cli.install_source),
                        npm_executable().is_some(),
                        official_script_supported(backend),
                    )
                },
                install_source,
                authenticated,
                login_in_progress: login.in_progress,
                login_url: login.url,
                login_code: login.code,
                login_input_required: false,
                installing,
                // Round-38 review item 5: merge, don't mask — a previous
                // login error must not hide a just-recorded runtime warning
                // (the uninstall flow's provider-removal-failure clause) in
                // the status the trailing refresh right after the uninstall
                // reads.
                error: merge_status_errors(login.error, self.runtime_errors.get(backend)),
                keyring_cleanup_warning: self
                    .keyring_cleanup_warnings
                    .read()
                    .get(&backend)
                    .cloned(),
                install_command: None,
                install_latest_line: None,
                install_finished: None,
                setup_hint: if !cli_ready {
                    Some("kimi_cli_missing")
                } else if !authenticated {
                    Some("kimi_auth_required")
                } else {
                    None
                },
            };
            if self.app.is_some() {
                fill_install_progress(&self.app, backend, &mut status);
                fill_install_outcome(&self.app, backend, &mut status);
            }
            return status;
        }

        let (agent_id, agent_name, adapter) = match backend {
            AgentBackend::CodexAcp => {
                ("codex", "Codex", resolve_adapter_from(self.bundled_adapter))
            }
            AgentBackend::ClaudeAcp => (
                "claude",
                "Claude Code",
                resolve_claude_adapter_from(self.bundled_claude_adapter.as_deref()),
            ),
            AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
        };
        let probe = (backend == AgentBackend::CodexAcp).then(|| self.runtime_probe.read().clone());
        let node_version = if let Some(probe) = probe.as_ref() {
            probe.node_version.clone()
        } else {
            adapter
                .as_deref()
                .and_then(|adapter| (self.resolve_node)(adapter))
                .as_deref()
                .and_then(installed_node_version)
        };
        let node_supported = node_version
            .as_deref()
            .and_then(node_major_version)
            .is_some_and(|major| major >= 20);
        let codex = probe.as_ref().and_then(|probe| probe.codex.clone());
        let claude = (backend == AgentBackend::ClaudeAcp)
            .then(|| (self.cli_probe_for)(backend))
            .flatten();
        let claude_supported = claude
            .as_ref()
            .and_then(|cli| cli.version.as_deref())
            .is_some_and(claude_version_supported);
        // 「可用」要求 CLI 存在且版本满足最低门禁；版本过旧与未安装一样进入安装流程。
        let provider_available = match backend {
            AgentBackend::CodexAcp => codex.is_some(),
            AgentBackend::ClaudeAcp => claude.is_some() && claude_supported,
            AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
        };
        let provider_version = match backend {
            AgentBackend::CodexAcp => codex.as_ref().map(|resolved| resolved.version.clone()),
            AgentBackend::ClaudeAcp => claude.as_ref().and_then(|cli| cli.version.clone()),
            AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
        };
        let bridge_ready = adapter.is_some() && node_supported;
        let codex_available = provider_available;
        let dynamic_codex_upgrade_required = backend == AgentBackend::CodexAcp
            && self.codex_upgrade_required.load(Ordering::Acquire);
        let installed = match backend {
            AgentBackend::CodexAcp => {
                bridge_ready && codex_available && !dynamic_codex_upgrade_required
            }
            AgentBackend::ClaudeAcp => provider_available,
            AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
        };
        let install_action = match backend {
            AgentBackend::CodexAcp => {
                if codex.is_some() && !dynamic_codex_upgrade_required {
                    "none"
                } else {
                    // 过旧 CLI 按安装来源分派 brew/npm 升级；无 CLI、脚本来源或
                    // 来源未知时统一运行官方安装脚本。
                    install_action_for(
                        probe.as_ref().and_then(|probe| probe.codex_install_source),
                        npm_executable().is_some(),
                        official_script_supported(backend),
                    )
                }
            }
            AgentBackend::ClaudeAcp => {
                if installed {
                    "none"
                } else {
                    install_action_for(
                        claude.as_ref().and_then(|cli| cli.install_source),
                        npm_executable().is_some(),
                        official_script_supported(backend),
                    )
                }
            }
            AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
        };
        // 登录命令运行期间不要再启动同一 CLI 的 auth status。部分 CLI 会让两条
        // 命令争用凭证锁，原来的 750ms 状态轮询因此可能拖住 Tauri 的 IPC/UI。
        // status.installing covers the whole install_agent lifecycle (preflight
        // and the post-command probe/finalize window alike) so that
        // `installing=false` implies `install_finished` is already in place;
        // the authenticated gate keeps looking at the install lock only —
        // probes keep running inside the active window and an authenticated
        // agent must not flash as unauthenticated.
        let guard_installing = self.installing_agents.read().contains(&backend);
        let installing = guard_installing || self.install_active.read().contains(&backend);
        let authenticated = !login.in_progress
            && !guard_installing
            && match backend {
                AgentBackend::CodexAcp => codex.as_ref().is_some_and(|resolved| {
                    (self.cached_agent_authenticated)(backend, &resolved.probe_path)
                }),
                AgentBackend::ClaudeAcp => claude
                    .as_ref()
                    .is_some_and(|cli| (self.cached_agent_authenticated)(backend, &cli.path)),
                AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
            };
        let mut status = CodexAcpStatus {
            agent_id,
            agent_name,
            version: provider_version,
            latest_version: None,
            installed,
            update_available: false,
            update_required: dynamic_codex_upgrade_required,
            bridge_ready,
            node_supported,
            codex_available,
            runtime_source: if backend == AgentBackend::CodexAcp {
                codex.as_ref().map(|resolved| resolved.source.as_str())
            } else {
                // Claude adapter 可能来自内置资源或 PATH，按实际来源上报。
                adapter.as_deref().map(|path| {
                    if self.bundled_claude_adapter.as_deref() == Some(path) {
                        "bundled"
                    } else {
                        "system"
                    }
                })
            },
            min_version: match backend {
                AgentBackend::CodexAcp => MIN_CODEX_VERSION,
                AgentBackend::ClaudeAcp => MIN_CLAUDE_VERSION,
                AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
            },
            install_action,
            install_source: match backend {
                AgentBackend::CodexAcp => probe
                    .as_ref()
                    .and_then(|probe| probe.codex_install_source)
                    .map(str::to_string),
                AgentBackend::ClaudeAcp => claude
                    .as_ref()
                    .and_then(|cli| cli.install_source)
                    .map(str::to_string),
                AgentBackend::Deepseek | AgentBackend::KimiAcp => unreachable!(),
            },
            authenticated,
            login_in_progress: login.in_progress,
            login_url: login.url,
            login_code: login.code,
            login_input_required: login.input_required,
            // 安装状态按 Agent 隔离；Claude/Kimi 的任务不会污染 Codex 状态，反之亦然。
            installing,
            // Round-38 review item 5: merge, don't mask — a previous login
            // error must not hide a just-recorded runtime warning (the
            // uninstall flow's provider-removal-failure clause) in the status
            // the trailing refresh right after the uninstall reads.
            error: merge_status_errors(login.error, self.runtime_errors.get(backend)),
            keyring_cleanup_warning: self.keyring_cleanup_warnings.read().get(&backend).cloned(),
            // installed=false 多为桥或 Node 缺失，不属于认证问题，不给认证类提示；
            // Claude Code 不再随包内置；仅在 CLI 缺失或低于最低版本时给 missing
            // 提示，低于 latest 的升级提示由 update_available 单独表达。
            setup_hint: if backend == AgentBackend::ClaudeAcp && !provider_available {
                Some("claude_cli_missing")
            } else if backend == AgentBackend::ClaudeAcp && provider_available && !authenticated {
                Some("claude_auth_required")
            } else {
                None
            },
            install_command: None,
            install_latest_line: None,
            install_finished: None,
        };
        if self.app.is_some() {
            fill_install_progress(&self.app, backend, &mut status);
            fill_install_outcome(&self.app, backend, &mut status);
        }
        status
    }
}

impl AcpPool {
    pub fn new(app: AppHandle, session_store: SessionStore) -> Result<Self> {
        let resource_root = app.path().resource_dir().ok();
        let development_bridge =
            platform::development_bridge_root(Path::new(env!("CARGO_MANIFEST_DIR")));
        let bundled_adapter = resource_root.as_ref().and_then(|root| {
            bundled_adapter_candidates(root, &development_bridge, "codex-acp")
                .into_iter()
                .find(|candidate| candidate.is_file())
        });
        let bundled_claude_adapter = resource_root.as_ref().and_then(|root| {
            bundled_adapter_candidates(root, &development_bridge, "claude-agent-acp")
                .into_iter()
                .find(|candidate| candidate.is_file())
        });
        let bundled_node = resource_root.as_ref().and_then(|root| {
            let node_name = platform::node_executable_name();
            let bridge_node = platform::bridge_node_relative_path();
            [
                root.join("runtime").join("node").join(node_name),
                root.join("runtime").join("codex-bridge").join(&bridge_node),
                root.join("codex-bridge").join(&bridge_node),
                root.join("resources")
                    .join("codex-bridge")
                    .join(&bridge_node),
                development_bridge.join(&bridge_node),
            ]
            .into_iter()
            .find(|candidate| candidate.is_file())
        });
        let agents = SessionAgentStore::load_or_empty();
        let metadata = session_store.list().unwrap_or_else(|error| {
            eprintln!("[pinvou3-app] preload Codex session metadata failed: {error:#}");
            Vec::new()
        });
        let acp_metadata_backends = metadata
            .iter()
            .filter_map(|metadata| {
                acp_session_backend(agents.backend(&metadata.id), &metadata.model)
                    .map(|backend| (metadata.id.clone(), backend))
            })
            .collect::<HashMap<_, _>>();
        for (session_id, backend) in &acp_metadata_backends {
            if agents.backend(session_id).is_acp() {
                continue;
            }
            match load_acp_recovery_record(session_id, *backend, &session_store).and_then(
                |record| {
                    // Round-44 review: re-load the recovery source under the
                    // store's section lock; a `sessions delete` landing between
                    // the boot-pass read and the lock must not leave an orphan
                    // ACP index record behind.
                    agents.restore_missing_acp_record(session_id, record, || {
                        load_acp_recovery_record(session_id, *backend, &session_store).is_ok()
                    })
                },
            ) {
                Ok(true) => eprintln!(
                    "[pinvou3-app] recovered {} ACP session index for {session_id}",
                    backend.display_name()
                ),
                Ok(false) => {}
                Err(error) => eprintln!(
                    "[pinvou3-app] {} ACP session {session_id} remains read-only until its index can be recovered: {error:#}",
                    backend.display_name()
                ),
            }
        }
        // 原生代码会话的权威 sidecar 恢复：sidecar 随 session 私有目录存续，辅助
        // 索引（session-agents.json）损坏/丢失后，据 sidecar 恢复原生代码会话类型
        // 与项目目录绑定，避免会话静默掉回普通聊天、执行根退回私有目录。
        restore_code_native_sessions_from_sidecars(&agents);
        let config_defaults = AcpConfigDefaultsStore::load_or_empty();
        // 旧版本只保存了 session 级状态。按更新时间从新到旧，为每个 Agent
        // 迁移最近一次成功配置，使升级后的第一个新会话也能继承用户选择。
        for item in &metadata {
            let Some(backend) = acp_metadata_backends.get(&item.id).copied() else {
                continue;
            };
            if config_defaults.has_backend(backend) {
                continue;
            }
            let values = load_acp_config_values_from_state(&item.id, backend)
                .unwrap_or_else(|_| saved_config_values(&agents.get(&item.id)));
            match config_defaults.set_all_if_absent(backend, values) {
                Ok(true) => eprintln!(
                    "[pinvou3-app] migrated {} ACP defaults from session {}",
                    backend.display_name(),
                    item.id
                ),
                Ok(false) => {}
                Err(error) => eprintln!(
                    "[pinvou3-app] failed to migrate {} ACP defaults: {error:#}",
                    backend.display_name()
                ),
            }
        }
        // 新进程无法继续持有上次进程里的 ACP prompt future。恢复原 Agent session
        // 只恢复对话上下文，不会重新挂接当时正在等待的 prompt；因此必须在任何
        // runtime lazy spawn 之前，把 timeline 中遗留的 running 回合收口。
        for session_id in acp_metadata_backends.keys() {
            let bridge = EventBridge::new(app.clone(), session_id.clone());
            let interrupted = bridge.interrupt_orphaned_turns("application_restarted");
            if interrupted > 0 {
                eprintln!(
                    "[pinvou3-app] interrupted {interrupted} orphaned ACP turn(s) for {session_id}"
                );
            }
        }
        app.manage(InstallProgressStore::default());
        app.manage(InstallOutcomeStore::default());
        Ok(Self {
            app,
            sessions: Arc::new(Mutex::new(HashMap::new())),
            shutdown: shutdown::PoolShutdown::default(),
            pending_permissions: Arc::new(Mutex::new(HashMap::new())),
            pending_elicitations: Arc::new(Mutex::new(HashMap::new())),
            agents,
            config_defaults,
            acp_metadata_backends: Arc::new(parking_lot::RwLock::new(acp_metadata_backends)),
            session_store,
            installing_agents: Arc::new(parking_lot::RwLock::new(HashSet::new())),
            install_active: Arc::new(parking_lot::RwLock::new(HashSet::new())),
            install_children: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            install_cancelled: Arc::new(parking_lot::Mutex::new(HashSet::new())),
            runtime_generation: Arc::new(AtomicU64::new(0)),
            runtime_crash_budgets: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            runtime_restart_disclosures: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            login_states: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            login_inputs: Arc::new(Mutex::new(HashMap::new())),
            codex_upgrade_required: Arc::new(AtomicBool::new(false)),
            runtime_errors: AgentRuntimeErrors::default(),
            provider_removal_failures: ProviderRemovalFailureLedger::default(),
            keyring_cleanup_warnings: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            keyring_cleanup_unresolved: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            runtime_probe: Arc::new(parking_lot::RwLock::new(RuntimeProbeCache::default())),
            runtime_probe_gate: Arc::new(Mutex::new(())),
            runtime_probe_generation: Arc::new(AtomicU64::new(0)),
            cli_probe: Arc::new(parking_lot::RwLock::new(CliProbeCache::default())),
            latest_version_probe: LatestVersionProbe::new()?,
            cli_probe_gates: Arc::new(CliProbeGates::default()),
            auth_cache: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            auth_probe: Arc::new(AgentAuthProbeState::default()),
            bundled_adapter,
            bundled_claude_adapter,
            bundled_node,
            providers: Arc::new(ProviderManager::new(
                crate::platform::credential_store::SystemCredentialStore::new(),
            )?),
            idle_reaper: Arc::new(parking_lot::Mutex::new(None)),
            resource_ledger: Arc::new(parking_lot::Mutex::new(AcpResourceLedger::default())),
        })
    }

    pub fn agents(&self) -> &SessionAgentStore {
        &self.agents
    }

    /// Whether this ACP session has a prompt turn in flight or admitted-but-
    /// not-yet-started (`prompt_pending`, same predicate the rebind eviction
    /// and fence use). Sessions without a runtime (never spawned) return
    /// false.
    ///
    /// Directory rebind does NOT fence through this accessor: its wait for
    /// the sessions lock is unbounded, and rebind holds the process-wide gate
    /// across the call — the rebind fences go through
    /// [`Self::rebind_blocking_sessions`] instead (review #463 round-10
    /// T13/T16).
    pub async fn is_turn_active(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .is_some_and(|runtime| {
                rebind_busy_flags(
                    runtime.busy.load(std::sync::atomic::Ordering::Acquire),
                    runtime
                        .configuring
                        .load(std::sync::atomic::Ordering::Acquire),
                    runtime
                        .prompt_pending
                        .load(std::sync::atomic::Ordering::Acquire)
                        > 0,
                )
            })
    }

    /// Rebind fence (review #463 round-10 T13/T16, restored by round-11 B2):
    /// the subset of `session_ids` that must block a directory rebind,
    /// decided under ONE bounded acquisition of the pool's sessions lock.
    /// `None` means the state could not be read inside
    /// `REBIND_ACP_LOCK_TIMEOUT` — a concurrent cold spawn holds that lock
    /// across its handshake — and the caller must refuse the run instead of
    /// stalling. One lock for the whole set rather than one per session: a
    /// per-session bound would multiply the same stall by the number of
    /// affected sessions.
    ///
    /// The busy predicate is the shared `rebind_busy_flags` (round-13): like
    /// [`Self::is_turn_active`] and the rebind eviction it counts a prompt
    /// that has been resolved but not yet admitted (`prompt_pending`), which
    /// closes the pre-admission window the eviction already guards against
    /// being killed.
    pub async fn rebind_blocking_sessions(&self, session_ids: &[String]) -> Option<Vec<String>> {
        rebind_blocking_from_sessions(&self.sessions, session_ids, |runtime| {
            rebind_busy_flags(
                runtime.busy.load(std::sync::atomic::Ordering::Acquire),
                runtime
                    .configuring
                    .load(std::sync::atomic::Ordering::Acquire),
                runtime
                    .prompt_pending
                    .load(std::sync::atomic::Ordering::Acquire)
                    > 0,
            )
        })
        .await
    }

    /// 会话类型以 ACP 辅助索引为主，并用 SavedSession 中持久化的 Agent 模型类型兜底。
    ///
    /// `session-agents.json` 是可重建的辅助索引，缺失或损坏时不能让历史 Codex
    /// / Claude / Kimi 会话掉回普通聊天列表；创建会话时写入的 `* (ACP)` 元数据
    /// 是长期兼容依据。列表调用已经持有 metadata，应使用本方法避免重复读取 transcript。
    pub fn is_acp_metadata(&self, metadata: &SessionMetadata) -> bool {
        // Defense-in-depth (round-36 minor 5): an aux of an ACP main inherits
        // the exact ACP model string, so model-string sniffing alone would
        // classify it ACP and let a raw-metadata scan feed a full-tool ACP
        // agent an aux id outside the EnginePool pins. Aux sessions are never
        // ACP: their lifecycle and tool posture are aux-owned.
        if crate::features::sessions::is_aux_session_id(&metadata.id) {
            return false;
        }
        let backend = self.agents.backend(&metadata.id);
        let Some(backend) = acp_session_backend(backend, &metadata.model) else {
            return false;
        };
        if !self.acp_metadata_backends.read().contains_key(&metadata.id) {
            self.acp_metadata_backends
                .write()
                .insert(metadata.id.clone(), backend);
        }
        true
    }

    pub fn is_acp(&self, session_id: &str) -> bool {
        if crate::features::sessions::is_aux_session_id(session_id) {
            return false;
        }
        self.agents.backend(session_id).is_acp()
            || self.acp_metadata_backends.read().contains_key(session_id)
    }

    pub fn backend(&self, session_id: &str) -> AgentBackend {
        let backend = self.agents.backend(session_id);
        if backend.is_acp() {
            backend
        } else {
            self.acp_metadata_backends
                .read()
                .get(session_id)
                .copied()
                .unwrap_or(backend)
        }
    }

    fn acp_record(&self, session_id: &str) -> Result<SessionAgentRecord> {
        let record = self.agents.get(session_id);
        if record.backend.is_acp() {
            return Ok(record);
        }
        if let Some(backend) = self.acp_metadata_backends.read().get(session_id).copied() {
            bail!(
                "{} 会话辅助索引缺失，且无法从 acp-state.json 与工作区基线完整恢复；\
                 为避免在错误目录新建上下文，当前会话仅允许查看历史",
                backend.display_name()
            );
        }
        bail!("会话不是 ACP 会话")
    }

    pub fn workspace_info(&self, session_id: &str) -> Result<CodexAcpWorkspaceInfo> {
        let record = self.agents.get(session_id);
        if record.mode.is_code() {
            return code_native_workspace_info(&self.session_store, session_id, &record);
        }
        if !record.backend.is_acp() {
            if self.acp_metadata_backends.read().contains_key(session_id) {
                return Ok(CodexAcpWorkspaceInfo {
                    workspace_kind: CodexWorkspaceKind::Temporary,
                    workspace_path: "辅助索引缺失，无法安全恢复原工作目录".to_string(),
                    workspace_available: false,
                });
            }
            bail!("会话不是 ACP 会话");
        }
        let path = match record.workspace_kind {
            CodexWorkspaceKind::Project => record
                .workspace_path
                .context("Codex 项目会话缺少工作目录记录")?,
            CodexWorkspaceKind::Temporary => {
                session_execution_workspace(&self.session_store, session_id)?
            }
        };
        let available = match record.workspace_kind {
            CodexWorkspaceKind::Project => path.is_dir(),
            CodexWorkspaceKind::Temporary => true,
        };
        Ok(CodexAcpWorkspaceInfo {
            workspace_kind: record.workspace_kind,
            workspace_path: path.to_string_lossy().into_owned(),
            workspace_available: available,
        })
    }

    fn execution_workspace(&self, session_id: &str) -> Result<PathBuf> {
        let record = self.agents.get(session_id);
        // 防御性保留，当前不可达：两个调用方（prompt / ensure ACP runtime）都在
        // 上游通过 is_acp / acp_record 拒绝了原生代码会话；保留本分支是为了让
        // 未来直接使用本方法的路径对 code 模式会话也有正确语义。
        if record.mode.is_code() {
            if record.workspace_kind == CodexWorkspaceKind::Project {
                let path = record
                    .workspace_path
                    .clone()
                    .context("原生项目会话缺少工作目录记录")?;
                return validate_codex_project_workspace(&path).with_context(|| {
                    format!(
                        "品悟会话绑定的项目目录已不可用: {}。请恢复该目录，或新建会话选择其他项目",
                        path.display()
                    )
                });
            }
            return session_execution_workspace(&self.session_store, session_id);
        }
        let record = self.acp_record(session_id)?;
        match record.workspace_kind {
            CodexWorkspaceKind::Temporary => {
                session_execution_workspace(&self.session_store, session_id)
            }
            CodexWorkspaceKind::Project => {
                let path = record.workspace_path.with_context(|| {
                    format!("{} 项目会话缺少工作目录记录", record.backend.display_name())
                })?;
                validate_codex_project_workspace(&path).with_context(|| {
                    format!(
                        "{} 会话绑定的项目目录已不可用: {}。请恢复该目录，或新建会话选择其他项目",
                        record.backend.display_name(),
                        path.display()
                    )
                })
            }
        }
    }

    /// 「重新检测」入口：忽略探测缓存强制重新探测后返回最新状态，
    /// 供用户在 App 外手动安装/升级 CLI 后刷新（安装/升级成功路径
    /// 已通过 refresh_agent_cli_probe 自动失效缓存）。
    pub async fn recheck_agent_status(&self, agent_id: &str) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent_id))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent_id}");
        }
        let codex_upgrade_was_required = backend == AgentBackend::CodexAcp
            && self.codex_upgrade_required.load(Ordering::Acquire);
        let previous_codex_version = codex_upgrade_was_required
            .then(|| {
                self.runtime_probe
                    .read()
                    .codex
                    .as_ref()
                    .map(|resolved| resolved.version.clone())
            })
            .flatten();
        self.refresh_agent_cli_probe(backend).await;
        self.latest_version_probe.refresh(backend, true).await;
        let current_codex_version = self
            .runtime_probe
            .read()
            .codex
            .as_ref()
            .map(|resolved| resolved.version.clone());
        if codex_upgrade_was_required
            && codex_version_changed(
                previous_codex_version.as_deref(),
                current_codex_version.as_deref(),
            )
        {
            self.codex_upgrade_required.store(false, Ordering::Release);
            self.runtime_errors.clear(AgentBackend::CodexAcp);
        }
        Ok(self.status_for_async(backend).await)
    }

    pub fn agent_catalog() -> Vec<AcpAgentDescriptor> {
        AgentBackend::ACP_BACKENDS
            .into_iter()
            .filter_map(|backend| {
                Some(AcpAgentDescriptor {
                    agent_id: backend.agent_id()?,
                    agent_name: backend.display_name(),
                })
            })
            .collect()
    }

    fn status_for(&self, backend: AgentBackend) -> CodexAcpStatus {
        let cli_probe_for = |backend| self.cli_probe_for(backend);
        let cached_agent_authenticated =
            |backend, path: &Path| self.cached_agent_authenticated(backend, path);
        let resolve_node = |adapter: &Path| self.resolve_node(adapter);
        let mut status = StatusContext {
            app: StatusApp(Some(&self.app)),
            login_states: self.login_states.as_ref(),
            installing_agents: self.installing_agents.as_ref(),
            install_active: self.install_active.as_ref(),
            runtime_errors: &self.runtime_errors,
            keyring_cleanup_warnings: self.keyring_cleanup_warnings.as_ref(),
            runtime_probe: self.runtime_probe.as_ref(),
            codex_upgrade_required: self.codex_upgrade_required.as_ref(),
            bundled_adapter: self.bundled_adapter.as_deref(),
            bundled_claude_adapter: &self.bundled_claude_adapter,
            cli_probe_for: &cli_probe_for,
            cached_agent_authenticated: &cached_agent_authenticated,
            resolve_node: &resolve_node,
        }
        .status_for(backend);
        // Round-38 review item 5 + round-44 review item 3: reconcile the
        // recorded provider-removal-failure clause against the records that
        // actually survive, BY ID, so a clause whose records the user already
        // deleted (a manual `delete_acp_provider` does not run the uninstall
        // retirement) stops naming them — and retires once none survive, even
        // if unrelated providers keep the list non-empty.
        if let Some(agent_id) = backend.agent_id() {
            let surviving_provider_ids = self
                .providers
                .store()
                .state_after_reload(agent_id)
                .providers
                .iter()
                .map(|record| record.id.clone())
                .collect::<Vec<_>>();
            reconcile_provider_removal_failures(
                &self.runtime_errors,
                &self.provider_removal_failures,
                backend,
                &surviving_provider_ids,
                &mut status.error,
            );
        }
        status
    }

    async fn refresh_runtime_probe(&self, force: bool) {
        let observed_generation = self.runtime_probe_generation.load(Ordering::Acquire);
        if !force && self.runtime_probe.read().initialized {
            return;
        }
        let _gate = self.runtime_probe_gate.lock().await;
        if !force && self.runtime_probe.read().initialized {
            return;
        }
        if force
            && self.runtime_probe.read().initialized
            && self.runtime_probe_generation.load(Ordering::Acquire) != observed_generation
        {
            return;
        }

        let operation_id = diagnostics::operation_id("probe");
        let started = Instant::now();
        let adapter = self.resolve_adapter();
        let node = adapter
            .as_deref()
            .and_then(|adapter| self.resolve_node(adapter));
        let system_codex = resolve_codex_cli();
        let legacy_codex = adapter.as_deref().and_then(codex_path_for_adapter);
        let resolve_install_source = force || self.codex_upgrade_required.load(Ordering::Acquire);
        diagnostics::write(
            &operation_id,
            "probe:start",
            format!(
                "force={force} node_path={} system_codex_path={}",
                node.as_deref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "none".to_string()),
                system_codex
                    .as_deref()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "none".to_string())
            ),
        );
        // Codex 与 Node 探测彼此独立，并行执行；Codex 候选探测同时
        // 返回版本兼容性，避免为同一系统 CLI 重复执行两次 `--version`。
        let runtime_task = tokio::task::spawn_blocking(move || {
            let candidates = probe_codex_runtime(system_codex.clone(), legacy_codex);
            let codex = candidates.resolved;
            // CLI 正常可用时安装来源只做路径判断；版本过旧、服务端要求升级或
            // 用户主动重查时才执行较重的 npm/brew 来源探测。
            let source_path = if candidates.system_codex_incompatible {
                system_codex.clone()
            } else {
                codex.as_ref().map(|resolved| resolved.path.clone())
            };
            let codex_install_source = source_path.as_deref().and_then(|path| {
                if candidates.system_codex_incompatible || resolve_install_source {
                    detect_install_source(AgentBackend::CodexAcp, path)
                } else {
                    path_install_source(AgentBackend::CodexAcp, path)
                }
            });
            (codex, codex_install_source)
        });
        let node_task =
            tokio::task::spawn_blocking(move || node.as_deref().and_then(installed_node_version));
        let detected = match tokio::join!(runtime_task, node_task) {
            (Ok((codex, codex_install_source)), Ok(node_version)) => Ok(RuntimeProbeCache {
                initialized: true,
                node_version,
                codex,
                codex_install_source,
            }),
            _ => Err(()),
        };

        match detected {
            Ok(probe) => {
                diagnostics::write(
                    &operation_id,
                    "probe:complete",
                    format!(
                        "elapsed_ms={} node_version={} codex_path={} codex_version={} runtime_source={}",
                        started.elapsed().as_millis(),
                        probe.node_version.as_deref().unwrap_or("none"),
                        probe
                            .codex
                            .as_ref()
                            .map(|resolved| resolved.path.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "none".to_string()),
                        probe
                            .codex
                            .as_ref()
                            .map(|resolved| resolved.version.as_str())
                            .unwrap_or("none"),
                        probe
                            .codex
                            .as_ref()
                            .map(|resolved| resolved.source.as_str())
                            .unwrap_or("none")
                    ),
                );
                *self.runtime_probe.write() = probe;
            }
            Err(_join_error) => {
                diagnostics::write(
                    &operation_id,
                    "probe:failed",
                    format!(
                        "elapsed_ms={} error=探测任务异常退出",
                        started.elapsed().as_millis()
                    ),
                );
                *self.runtime_probe.write() = RuntimeProbeCache {
                    initialized: true,
                    ..RuntimeProbeCache::default()
                };
            }
        }
        self.runtime_probe_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// 验证 Codex Bridge 与 CLI 已就绪；不会隐式安装或执行外部脚本。
    async fn ensure_codex_ready(&self) -> Result<CodexAcpStatus> {
        self.refresh_runtime_probe(false).await;
        let status = self.status_for_async(AgentBackend::CodexAcp).await;
        if !status.bridge_ready {
            bail!("Pinvou 安装包缺少可用的 Codex ACP Bridge，请重新安装或重新生成 Bridge Runtime");
        }
        if status.update_required {
            bail!("当前 Codex CLI 已无法支持所选模型，请先升级到官方最新版后重试");
        }
        if !status.codex_available {
            bail!("未检测到兼容的 Codex CLI，请先通过 Pinvou 运行官方安装或升级后重试");
        }
        Ok(status)
    }

    fn codex_version_before_install(&self, backend: AgentBackend) -> Option<String> {
        (backend == AgentBackend::CodexAcp)
            .then(|| {
                self.runtime_probe
                    .read()
                    .codex
                    .as_ref()
                    .map(|resolved| resolved.version.clone())
            })
            .flatten()
    }

    /// 安装命令退出 0 不等于动态升级已经生效。若服务端已要求新版 Codex，
    /// 只有实际解析到的版本发生变化才能解除门禁；`brew already up-to-date`、
    /// 升级到另一份副本等情况必须继续保持不可用。
    async fn finalize_agent_install(
        &self,
        backend: AgentBackend,
        previous_codex_version: Option<String>,
    ) -> Result<CodexAcpStatus> {
        let mut status = self.status_for_async(backend).await;
        let clear_error = if backend == AgentBackend::CodexAcp {
            !self.codex_upgrade_required.load(Ordering::Acquire)
                || codex_version_changed(
                    previous_codex_version.as_deref(),
                    status.version.as_deref(),
                )
        } else {
            true
        };
        if clear_error {
            self.runtime_errors.clear(backend);
            if backend == AgentBackend::CodexAcp && status.update_required {
                self.codex_upgrade_required.store(false, Ordering::Release);
                status.update_required = false;
            }
        }
        if let Err(error) = ensure_agent_install_ready_and_clear_keyring_warning(
            backend,
            &status,
            clear_error,
            self.keyring_cleanup_warnings.as_ref(),
            self.keyring_cleanup_unresolved.as_ref(),
        ) {
            self.runtime_errors.set(backend, format!("{error:#}"));
            return Err(error);
        }
        if clear_error {
            // Re-fetch after the keyring warning was cleared so the returned
            // status never carries the pre-clear snapshot.
            status = self.status_for_async(backend).await;
        }
        Ok(status)
    }

    /// 通过 Homebrew 升级 Agent CLI：codex=`brew upgrade --cask codex`（未安装时
    /// 回退 install）、claude=`brew upgrade --cask claude-code`、
    /// kimi=`brew upgrade kimi-code`（kimi-code 是 formula，无 --cask）。
    /// claude/kimi 只在探测到 brew 来源时进入本分支，一律 upgrade。
    async fn upgrade_via_homebrew(&self, backend: AgentBackend) -> Result<CodexAcpStatus> {
        let operation_id = diagnostics::operation_id("homebrew-install");
        let previous_codex_version = self.codex_version_before_install(backend);
        if !platform::brew_available() {
            diagnostics::write(&operation_id, "homebrew:unavailable", "result=rejected");
            bail!(
                "未检测到 Homebrew。请先从 https://brew.sh 安装 Homebrew 后重试，\
                 或按官方文档手动安装 {} CLI",
                backend.display_name()
            );
        }
        let Some(install_guard) = AgentInstallGuard::try_start(&self.installing_agents, backend)
        else {
            diagnostics::write(
                &operation_id,
                "homebrew:already_installing",
                "result=rejected",
            );
            bail!("{} 正在通过 Homebrew 安装，请稍候", backend.display_name());
        };
        diagnostics::write(
            &operation_id,
            "homebrew:start",
            format!("agent={}", backend.agent_id().unwrap_or("unknown")),
        );
        // The brew list probe is a blocking subprocess, so keep spawn_blocking; the subprocess execution
        // skeleton (register pid / cancel recheck / streaming output / 600s timeout / cancel rewrite) is
        // install.rs's run_managed_install, which run_brew_install shares with the script/npm channels.
        // brew previously had no timeout, and a hang would hold the install mutex guard forever.
        let result = match tokio::task::spawn_blocking(move || {
            brew_install_args(backend, brew_package_installed(backend)).with_context(|| {
                format!(
                    "{} does not support Homebrew upgrade",
                    backend.display_name()
                )
            })
        })
        .await
        {
            Ok(Ok((command, args))) => {
                run_brew_install(
                    &self.app,
                    backend,
                    &operation_id,
                    &self.install_children,
                    &self.install_cancelled,
                    &args,
                    command,
                )
                .await
            }
            Ok(Err(error)) => Err(error),
            Err(join_error) => Err(join_error).context("failed to join Homebrew install task"),
        };
        drop(install_guard);
        match result {
            Ok(()) => {
                self.refresh_agent_cli_probe(backend).await;
                diagnostics::write(&operation_id, "homebrew:complete", "result=success");
                self.finalize_agent_install(backend, previous_codex_version)
                    .await
            }
            Err(error) => {
                let detail = format!("{error:#}");
                diagnostics::write(&operation_id, "homebrew:failed", &detail);
                // 用户主动取消不是错误：不写 status.error，前端以「已取消」阶段
                // 与通知收口，避免红错区重复显示。
                if !detail.contains(INSTALL_CANCELLED_MARKER) {
                    self.runtime_errors.set(
                        backend,
                        format!(
                            "{detail}（诊断编号：{operation_id}；日志：{}）",
                            diagnostics::log_path().display()
                        ),
                    );
                }
                Err(error)
            }
        }
    }

    /// 安装前自检：把「脚本源不可达」和「目标路径存在不可用的坏残留」挡在
    /// 安装开始前，避免安装跑到一半才失败，或覆盖坏安装后依旧不可用。
    ///
    /// Returns the actually effective install action: when the official_script
    /// script source is unreachable and local npm is available, it
    /// automatically degrades to `npm_upgrade` (`run_npm_global_upgrade` has
    /// built-in npmmirror mirror retry) instead of failing outright on script
    /// sources like chatgpt.com/claude.ai that are unreachable from China.
    ///
    /// - official_script：HEAD 探测脚本 URL（连接 3s / 总 5s 超时，传输层失败
    ///   即视为不可达）；并检查官方脚本目标路径的残留是否可用——存在但探测
    ///   没解析到它（或该文件本身跑不起 `--version`）就是半成品/被替换的坏
    ///   file; a covering install may not fix it, so intercept up front and
    ///   prompt for deletion. The bad-leftover check also runs when degraded
    ///   to the npm install: bad files from early script installs shadow the
    ///   npm-installed version on PATH, and letting them through would make
    ///   the upgrade effectiveness validation misreport.
    /// - npm_upgrade：npm 可执行存在性由 run_npm_global_upgrade 保证；npm
    ///   全局安装幂等，半装残留会由 npm 自身收敛，不做额外检测。
    /// - brew_upgrade：brew 自身处理幂等与升级，无需预检。
    async fn preflight_install(&self, backend: AgentBackend, action: &str) -> Result<String> {
        if action != "official_script" {
            return Ok(action.to_string());
        }
        let (unix_url, windows_url) = official_script_urls(backend);
        let url = if crate::platform::capabilities::is_windows() {
            windows_url
        } else {
            unix_url
        };
        let script_reachable = script_url_reachable(url).await;
        let npm_fallback_available =
            npm_fallback_available(npm_package(backend), npm_executable().is_some());
        let effective = official_script_degrade(script_reachable, npm_fallback_available)
            .ok_or_else(|| {
                let npm_pkg = npm_package(backend).unwrap_or("");
                anyhow::anyhow!(
                    "cannot reach the {} official install script ({url}); \
                     check your network or retry later, or install manually: \
                     npm install -g {npm_pkg}",
                    backend.display_name()
                )
            })?;
        self.ensure_no_stale_official_install(backend).await?;
        if effective != action {
            diagnostics::write(
                "install-preflight",
                "preflight:script_source_unreachable_degrade_npm",
                format!("url={url} npm_pkg={}", npm_package(backend).unwrap_or("")),
            );
        }
        Ok(effective.to_string())
    }

    /// Bad-leftover check on the official script target path (shared by the
    /// script install and the degraded npm install).
    async fn ensure_no_stale_official_install(&self, backend: AgentBackend) -> Result<()> {
        let pool = self.clone();
        let stale_install =
            tokio::task::spawn_blocking(move || pool.stale_official_install(backend))
                .await
                .context("检查官方安装残留任务异常退出")?;
        if let Some(path) = stale_install {
            bail!(
                "检测到不完整的 {} 安装残留：{} 存在但当前不可用。为避免安装出错，\
                 请先删除它后重试安装（或点击「重新检测」确认环境）",
                backend.display_name(),
                path.display()
            );
        }
        Ok(())
    }

    /// 官方脚本目标路径存在但当前探测没有「解析到该路径且版本可用」的文件，
    /// 进一步对该文件本身跑一次 `--version`，区分「可用但版本过旧」（脚本升级
    /// 可修复，不拦截）与「无法运行的坏文件」（拦截）。
    fn stale_official_install(&self, backend: AgentBackend) -> Option<PathBuf> {
        let resolved_ok = match backend {
            AgentBackend::CodexAcp => self
                .runtime_probe
                .read()
                .codex
                .as_ref()
                .map(|resolved| resolved.path.clone()),
            AgentBackend::ClaudeAcp | AgentBackend::KimiAcp => self
                .cli_probe_for(backend)
                .filter(|cli| cli.version.is_some())
                .map(|cli| cli.path.clone()),
            AgentBackend::Deepseek => None,
        };
        let targets = providers::lifecycle::official_script_paths(backend);
        targets
            .iter()
            .find(|target| stale_official_target(target, resolved_ok.as_deref()))
            .and_then(|target| {
                if self.official_target_works(backend, target) {
                    None
                } else {
                    Some(target.clone())
                }
            })
    }

    /// 目标文件本身是否可运行（直接对路径跑 `--version` 且输出版本号）。
    fn official_target_works(&self, backend: AgentBackend, target: &Path) -> bool {
        match backend {
            AgentBackend::CodexAcp => codex_version(target).is_some(),
            AgentBackend::ClaudeAcp | AgentBackend::KimiAcp => {
                command_version_output(target).is_some()
            }
            AgentBackend::Deepseek => false,
        }
    }

    /// `install_acp_agent` 命令入口：按 status.install_action 分派安装，
    /// 完成后强制重新探测并返回最新状态。action 提供时经校验后优先。
    pub async fn install_agent(
        &self,
        agent_id: &str,
        action: Option<&str>,
    ) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent_id))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent_id}");
        }
        // Register the active window before touching any shared install
        // state: status.installing must stay up from the entry to the
        // recorded outcome, so the remounted panel's poller never stops
        // before the heal data exists (see the ProvidersSection cross-mount
        // heal). A second install for the same backend is rejected here
        // without clearing the running one's outcome or cancel marker and
        // without recording an outcome — a rejected call never installed
        // anything, so install_finished keeps describing the most recent
        // real install.
        let Some(install_active_guard) =
            InstallActiveGuard::try_start(&self.install_active, backend)
        else {
            bail!("{} 正在安装，请稍候", backend.display_name());
        };
        // Clear the previous outcome and any stale cancel marker before this
        // run starts: install_finished describes only the most recent
        // install, and a marker left over by an earlier run whose window
        // ended abnormally must not kill this run at the spawn-time recheck.
        clear_install_outcome(&self.app, backend);
        self.install_cancelled.lock().remove(&backend);
        let result = self.install_agent_inner(backend, action).await;
        // Record the real outcome when wrapping up. The command return value
        // only reaches the frontend instance alive at initiation time — once
        // the panel is closed/switched away mid-install that instance is
        // unmounted, and the remounted panel learns the outcome only from
        // install_finished in status (see the ProvidersSection cross-mount
        // heal). Record before leaving the active window: installing=false
        // and a missing outcome never coexist. Also consume a cancel marker
        // still armed here: it can only come from a preflight-window cancel
        // whose natural failure won the race against the spawn-time recheck,
        // so the run reports cancelled per user intent (an in-command cancel
        // has already consumed the marker to rewrite its own failure).
        let cancel_pending = self.install_cancelled.lock().remove(&backend);
        let error_detail = result.as_ref().err().map(|error| format!("{error:#}"));
        let (outcome, returned_error) = settle_install_result(
            result.is_ok(),
            cancel_pending,
            error_detail.as_deref(),
            backend,
        );
        record_install_outcome(&self.app, backend, outcome);
        drop(install_active_guard);
        match returned_error {
            // Cancellation settlement: the recorded outcome says cancelled,
            // so the return value must classify the same way — the
            // initiating instance's catch classifies via the structured
            // marker and would otherwise overwrite the cancelled phase with
            // failed plus a red error (see settle_install_result).
            Some(detail) => Err(anyhow!(detail)),
            None => result,
        }
    }

    async fn install_agent_inner(
        &self,
        backend: AgentBackend,
        action: Option<&str>,
    ) -> Result<CodexAcpStatus> {
        // 分派前强制刷新探测，确保 install_action 基于当前真实环境。
        self.refresh_agent_cli_probe(backend).await;
        let status = self.status_for_async(backend).await;
        let requested_action = match action {
            Some(action) => parse_install_action(action)?,
            None => status.install_action,
        };
        // 安装前自检：把网络不可达与坏残留挡在开始前（见 preflight_install）。
        // 必须放在停会话之前——自检失败时不要白白关掉用户运行中的会话。
        // When the official script source is unreachable and npm is available,
        // the preflight degrades the action to npm_upgrade (with built-in
        // npmmirror mirror retry) instead of failing outright on the
        // unreachable script source.
        let action = self.preflight_install(backend, requested_action).await?;
        // 安装/升级前停掉该 Agent 的运行中会话：Windows 下被会话占用的
        // CLI 二进制无法替换（npm EBUSY / 脚本覆盖失败），先 shutdown 再安装，
        // 与卸载的前置检查同一原则。
        self.restart_agent_sessions(backend).await;
        // 升级前版本与安装态：安装/升级完成后用它校验「版本真的变了」（见
        // verify_upgrade_effective）——官方脚本假成功、npm allowScripts 拦截
        // postinstall 等都会让命令 exit 0 但版本原地不动。previous 可能因探测
        // 超时/占用而缺失，此时用 previous_installed 区分「全新安装」与
        // 「已安装但探测失败」，后者同样不能跳过校验。
        let operation_id = diagnostics::operation_id("install");
        let previous_version = status.version.clone();
        let previous_installed = status.installed;
        let result = match action.as_str() {
            "none" => Ok(status),
            "brew_upgrade" => self.upgrade_via_homebrew(backend).await,
            "npm_upgrade" => self.upgrade_via_npm(backend).await,
            "official_script" => self.install_via_official_script(backend).await,
            "manual" => bail!(
                "当前平台不支持自动安装 {} CLI，请按官方文档手动安装后重试",
                backend.display_name()
            ),
            other => bail!("未知安装方式: {other}"),
        };
        // 升级有效性校验：命令 exit 0 不等于升级真的生效。官方脚本假成功、
        // npm allowScripts 拦截 postinstall、二进制被占用覆盖失败等都会让
        // 版本原地不动——如实报错，而不是把「命令成功」误报为「升级成功」。
        // none 分支未执行任何安装动作，跳过校验。
        // 收口全程写诊断日志：命令返回前任意一步卡住都能从日志定位。
        let status = match result {
            Ok(status) => status,
            Err(error) => {
                let detail = format!("{error:#}");
                diagnostics::write(&operation_id, "install:failed", &detail);
                clear_install_progress(&self.app, backend);
                return Err(error);
            }
        };
        if action != "none" {
            match self.verify_upgrade_effective(
                backend,
                previous_version,
                previous_installed,
                &status,
            ) {
                Ok(()) => {
                    diagnostics::write(&operation_id, "install:verify_ok", "result=version_ok")
                }
                Err(error) => {
                    let detail = format!("{error:#}");
                    diagnostics::write(&operation_id, "install:verify_failed", &detail);
                    return Err(error);
                }
            }
        }
        // 安装收口：共享进度只保留「进行中」，结束后清除，避免 status 长期带过期命令。
        clear_install_progress(&self.app, backend);
        diagnostics::write(&operation_id, "install:returning", "result=success");
        Ok(status)
    }

    /// 升级后版本有效性校验：升级目标（官方 latest）明确高于升级前版本时，
    /// 装完必须看到版本变化（或探测到新版本）。原地不动或探测失败说明
    /// 安装未真正生效，给出可操作错误而非报成功。
    fn verify_upgrade_effective(
        &self,
        backend: AgentBackend,
        previous_version: Option<String>,
        previous_installed: bool,
        status: &CodexAcpStatus,
    ) -> Result<()> {
        let Some(latest) = status.latest_version.as_deref() else {
            // 官方最新版本未知（离线/接口异常）：不误报，交由用户判断。
            return Ok(());
        };
        let Some(previous) = previous_version.as_deref() else {
            // 升级前版本探测失败（CLI 被占用导致 --version 超时）时，previous
            // 缺失 ≠ 全新安装：升级后仍必须探测到可用 CLI，否则说明占用/拦截
            // 依旧存在，如实报错而不是把「命令成功」误报为「升级成功」。
            if previous_installed && !status.codex_available {
                bail!(
                    "{} 升级命令已成功执行，但升级后仍检测不到可用的 {} CLI。\
                     安装目录可能被占用或被安全软件拦截；请关闭占用进程后重试",
                    backend.display_name(),
                    backend.display_name()
                );
            }
            return Ok(());
        };
        if latest == previous {
            // 已是官方最新：幂等升级不要求版本变化。
            return Ok(());
        }
        match status.version.as_deref() {
            Some(current) if current != previous => Ok(()),
            _ => {
                let npm_pkg = npm_package(backend).unwrap_or("");
                bail!(
                    "{} 升级命令已成功执行，但版本仍为 {previous}（官方最新 {latest}）。\
                     安装目录可能被占用或被安全软件拦截；请关闭占用进程后重试，\
                     或手动安装：npm install -g {npm_pkg}（若 npm 提示 allow-scripts \
                     拦截，请先运行 npm approve-scripts 后重试）",
                    backend.display_name()
                );
            }
        }
    }

    /// 安装/升级后按 Agent 强制重探测：Codex 走 runtime probe，Claude/Kimi
    /// 只失效自身缓存，不让一个 Agent 的操作拖慢另一个 Agent。
    async fn refresh_agent_cli_probe(&self, backend: AgentBackend) {
        self.invalidate_auth_cache(backend);
        match backend {
            AgentBackend::CodexAcp => self.refresh_runtime_probe(true).await,
            AgentBackend::ClaudeAcp | AgentBackend::KimiAcp => self.invalidate_cli_probe(backend),
            AgentBackend::Deepseek => {}
        }
    }

    /// Resolves the currently effective CLI path for a backend (the same
    /// resolution priority as each Agent's probe/login entry points). Used
    /// only for the move-aside decision before the npm upgrade; `None` means
    /// no usable CLI could be resolved on this machine.
    fn resolved_agent_cli_path(&self, backend: AgentBackend) -> Option<PathBuf> {
        match backend {
            AgentBackend::CodexAcp => resolve_codex_cli(),
            AgentBackend::ClaudeAcp => {
                let adapter = self.resolve_claude_adapter();
                resolve_claude_cli(adapter.as_deref())
            }
            AgentBackend::KimiAcp => resolve_kimi_path(),
            AgentBackend::Deepseek => None,
        }
    }

    /// 通过 npm 全局升级 Agent CLI（`npm install -g <pkg>@latest`），输出写诊断日志。
    async fn upgrade_via_npm(&self, backend: AgentBackend) -> Result<CodexAcpStatus> {
        let operation_id = diagnostics::operation_id("npm-upgrade");
        let previous_codex_version = self.codex_version_before_install(backend);
        if npm_package(backend).is_none() {
            diagnostics::write(&operation_id, "npm:unsupported", "result=rejected");
            bail!("{} 不支持 npm 全局升级", backend.display_name());
        }
        let Some(install_guard) = AgentInstallGuard::try_start(&self.installing_agents, backend)
        else {
            diagnostics::write(&operation_id, "npm:already_installing", "result=rejected");
            bail!("{} 正在升级，请稍候", backend.display_name());
        };
        // Rename the old binary installed by the official script and move it
        // aside first: only when the script path is the currently resolved,
        // effective CLI is the new version npm installs into the global
        // directory shadowed by the old file (the upgrade would never take
        // effect, and effectiveness validation would only misreport as
        // "in use / blocked by security software"). Degrading to npm_upgrade
        // when the official script source is unreachable always hits this
        // scenario. Sources with higher resolution priority (environment
        // variable overrides, the SDK bundled with the Claude bridge) are not
        // shadowed by the script file, so skip the move-aside: moving aside
        // would not make the upgrade more effective there, and would
        // permanently delete the user's script install once the backup is
        // cleaned up. The mechanism matches the script path: abort on backup
        // failure, restore the old file on command failure, clean up the
        // backup only after validation passes; a fresh install (no old file)
        // moves no files.
        let script_paths = providers::lifecycle::official_script_paths(backend);
        let resolved_cli = self.resolved_agent_cli_path(backend);
        let moved_backups = if npm_move_aside_needed(resolved_cli.as_deref(), &script_paths) {
            match move_official_binaries_aside(backend) {
                Ok(moved) => {
                    if !moved.is_empty() {
                        diagnostics::write(
                            &operation_id,
                            "npm:move_aside",
                            format!(
                                "agent={} backups={}",
                                backend.agent_id().unwrap_or("unknown"),
                                moved
                                    .iter()
                                    .map(|(_, backup)| backup.display().to_string())
                                    .collect::<Vec<_>>()
                                    .join(",")
                            ),
                        );
                    }
                    moved
                }
                Err(error) => {
                    diagnostics::write(
                        &operation_id,
                        "npm:move_aside_failed",
                        format!("{error:#}"),
                    );
                    return Err(error);
                }
            }
        } else {
            diagnostics::write(
                &operation_id,
                "npm:move_aside_skipped",
                format!(
                    "agent={} resolved={}",
                    backend.agent_id().unwrap_or("unknown"),
                    resolved_cli
                        .as_deref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "<none>".to_string())
                ),
            );
            Vec::new()
        };
        diagnostics::write(
            &operation_id,
            "npm:start",
            format!("agent={}", backend.agent_id().unwrap_or("unknown")),
        );
        let result = run_npm_global_upgrade(
            &self.app,
            backend,
            &operation_id,
            &self.install_children,
            &self.install_cancelled,
        )
        .await;
        if result.is_err() && !moved_backups.is_empty() {
            // npm install failed (including user cancel): restore the old
            // files so the previous version is not lost.
            restore_moved_aside_backups(&moved_backups);
            diagnostics::write(
                &operation_id,
                "npm:restore_backups",
                format!(
                    "agent={} restored={}",
                    backend.agent_id().unwrap_or("unknown"),
                    moved_backups.len()
                ),
            );
        }
        drop(install_guard);
        // 无论成败都强制重新探测：npm 可能部分完成（已写入二进制但链接失败）。
        self.refresh_agent_cli_probe(backend).await;
        match result {
            Ok(()) => {
                diagnostics::write(&operation_id, "npm:complete", "result=success");
                // Backups are not deleted here: finalize does the
                // version/readiness validation and **cleans up** the
                // .pre-upgrade backups only after validation passes (the same
                // verify-then-delete principle as the script path).
                let finalized = self
                    .finalize_agent_install(backend, previous_codex_version)
                    .await;
                if finalized.is_ok() {
                    discard_moved_aside_backups(&moved_backups);
                }
                finalized
            }
            Err(error) => {
                let detail = format!("{error:#}");
                diagnostics::write(&operation_id, "npm:failed", &detail);
                // 用户主动取消不是错误：不写 status.error，前端以「已取消」阶段
                // 与通知收口，避免红错区重复显示。
                if !detail.contains(INSTALL_CANCELLED_MARKER) {
                    self.runtime_errors.set(backend, detail);
                }
                Err(error)
            }
        }
    }

    /// 通过各 Agent 官方安装脚本安装 CLI（免管理员）。
    /// 脚本无进度输出约定，前端以进行中 spinner 呈现；输出写入诊断日志。
    async fn install_via_official_script(&self, backend: AgentBackend) -> Result<CodexAcpStatus> {
        let operation_id = diagnostics::operation_id("script-install");
        let previous_codex_version = self.codex_version_before_install(backend);
        if !official_script_supported(backend) {
            diagnostics::write(&operation_id, "script:unsupported", "result=rejected");
            bail!(
                "当前平台不支持 {} 官方安装脚本，请手动安装",
                backend.display_name()
            );
        }
        let Some(install_guard) = AgentInstallGuard::try_start(&self.installing_agents, backend)
        else {
            diagnostics::write(
                &operation_id,
                "script:already_installing",
                "result=rejected",
            );
            bail!("{} 正在安装，请稍候", backend.display_name());
        };
        // 升级前把官方脚本目标路径的旧二进制改名移开：Claude 官方 install
        // 子命令检测到「已存在 native installation」时会跳过覆盖却仍输出成功
        // （假成功，实测）。移开后脚本走全新安装路径；脚本失败时恢复旧文件，
        // 避免旧版本丢失。全新安装（无旧文件）本函数不移动任何文件。
        let moved_backups = match move_official_binaries_aside(backend) {
            Ok(moved) => {
                if !moved.is_empty() {
                    diagnostics::write(
                        &operation_id,
                        "script:move_aside",
                        format!(
                            "agent={} backups={}",
                            backend.agent_id().unwrap_or("unknown"),
                            moved
                                .iter()
                                .map(|(_, backup)| backup.display().to_string())
                                .collect::<Vec<_>>()
                                .join(",")
                        ),
                    );
                }
                moved
            }
            Err(error) => {
                diagnostics::write(
                    &operation_id,
                    "script:move_aside_failed",
                    format!("{error:#}"),
                );
                return Err(error);
            }
        };
        diagnostics::write(
            &operation_id,
            "script:start",
            format!("agent={}", backend.agent_id().unwrap_or("unknown")),
        );
        let result = run_official_install_script(
            &self.app,
            backend,
            &operation_id,
            &self.install_children,
            &self.install_cancelled,
        )
        .await;
        if result.is_err() && !moved_backups.is_empty() {
            // 脚本失败（含用户取消）：恢复旧文件，避免旧版本丢失。
            restore_moved_aside_backups(&moved_backups);
            diagnostics::write(
                &operation_id,
                "script:restore_backups",
                format!(
                    "agent={} restored={}",
                    backend.agent_id().unwrap_or("unknown"),
                    moved_backups.len()
                ),
            );
        }
        drop(install_guard);
        // 无论成败都按 Agent 强制重新探测：脚本可能部分完成（如已写入二进制但
        // PATH 更新失败）；Codex 还需立即检查 ~/.local/bin 的官方安装绝对路径。
        self.refresh_agent_cli_probe(backend).await;
        match result {
            Ok(()) => {
                diagnostics::write(&operation_id, "script:complete", "result=success");
                // 备份不在这里删：finalize 内部做版本/就绪校验（verify），
                // **验证通过后才清理** .pre-upgrade 备份，释放磁盘空间。
                // 假成功（exit 0 但未生效）时保留旧二进制，避免旧 CLI 永久
                // 丢失（评审中危项：先删后验）。
                let finalized = self
                    .finalize_agent_install(backend, previous_codex_version)
                    .await;
                if finalized.is_ok() {
                    discard_moved_aside_backups(&moved_backups);
                }
                finalized
            }
            Err(error) => {
                let detail = format!("{error:#}");
                diagnostics::write(&operation_id, "script:failed", &detail);
                // 用户主动取消不是错误：不写 status.error，前端以「已取消」阶段
                // 与通知收口，避免红错区重复显示。
                if !detail.contains(INSTALL_CANCELLED_MARKER) {
                    self.runtime_errors.set(backend, detail);
                }
                Err(error)
            }
        }
    }

    /// Cancels a running Agent CLI install: arms the cancel marker and kills
    /// the registered process tree by pid. The wait side sees the marker and
    /// wraps up as cancelled, and `installing` drops when that run exits.
    /// The preflight / post-command finalize window (active window already
    /// registered, external command not yet spawned or already exited) has
    /// no pid to kill: the marker is left for the spawn-time recheck to
    /// consume, or is consumed when the outcome is recorded.
    pub async fn cancel_agent_install(&self, agent_id: &str) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent_id))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent_id}");
        }
        let guard_held = self.installing_agents.read().contains(&backend);
        if !guard_held && !self.install_active.read().contains(&backend) {
            bail!("{} 当前没有正在进行的安装", backend.display_name());
        }
        self.install_cancelled.lock().insert(backend);
        if guard_held {
            // Bind before awaiting: an `if let` scrutinee temporary (the
            // parking_lot guard here) lives to the end of the statement, and
            // a non-Send guard held across the await below would make this
            // future !Send.
            let pid = self.install_children.lock().get(&backend).copied();
            if let Some(pid) = pid {
                // Same blocking-pool discipline as the install-lane kills:
                // the Windows taskkill wait is budgeted (2 s) and must not
                // stall an async runtime worker from the cancel command.
                let _ = tokio::task::spawn_blocking(move || kill_install_process_tree(pid)).await;
            }
        }
        Ok(self.status_for_async(backend).await)
    }

    pub async fn login_agent(&self, agent_id: &str) -> Result<CodexAcpStatus> {
        self.start_agent_login(agent_id, false).await
    }

    /// 无论当前凭证是否仍然有效，都重新进入 Agent 的官方登录流程。
    ///
    /// 登录成功后关闭该 Agent 的现有运行时；会话与时间线仍保留，下一次发送消息时
    /// 会用新账号重新拉起进程，避免旧进程继续持有切换前的凭证。
    pub async fn switch_agent_account(&self, agent_id: &str) -> Result<CodexAcpStatus> {
        self.start_agent_login(agent_id, true).await
    }

    async fn start_agent_login(&self, agent_id: &str, force: bool) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent_id))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent_id}");
        }
        if backend == AgentBackend::CodexAcp {
            self.ensure_codex_ready().await?;
        }
        let executable = self
            .login_executable(backend)
            .with_context(|| format!("未检测到可用的 {} CLI", backend.display_name()))?;
        if !force && self.agent_authenticated_async(backend, &executable).await {
            return Ok(self.status_for_async(backend).await);
        }
        let already_in_progress = {
            let mut states = self.login_states.write();
            let state = states.entry(backend).or_default();
            if state.in_progress {
                true
            } else {
                *state = AgentLoginState {
                    in_progress: true,
                    input_required: backend == AgentBackend::ClaudeAcp,
                    ..AgentLoginState::default()
                };
                false
            }
        };
        if already_in_progress {
            return Ok(self.status_for_async(backend).await);
        }
        self.runtime_errors.clear(backend);
        self.invalidate_auth_cache(backend);
        let pool = self.clone();
        tokio::spawn(async move {
            let result = pool.run_agent_login(backend, executable).await;
            pool.login_inputs.lock().await.remove(&backend);
            let login_succeeded = {
                let mut states = pool.login_states.write();
                let state = states.entry(backend).or_default();
                state.in_progress = false;
                state.input_required = false;
                match result {
                    Ok(()) => {
                        *state = AgentLoginState::default();
                        pool.runtime_errors.clear(backend);
                        pool.keyring_cleanup_warnings.write().remove(&backend);
                        pool.keyring_cleanup_unresolved.write().remove(&backend);
                    }
                    Err(error) => {
                        state.error = Some(format!(
                            "{} 授权登录失败: {error:#}",
                            backend.display_name()
                        ));
                    }
                }
                state.error.is_none()
            };
            if login_succeeded {
                pool.restart_agent_sessions(backend).await;
            }
        });
        Ok(self.status_for_async(backend).await)
    }

    async fn restart_agent_sessions(&self, backend: AgentBackend) {
        let runtimes = {
            let mut sessions = self.sessions.lock().await;
            let session_ids = sessions
                .keys()
                .filter(|session_id| self.agents.backend(session_id) == backend)
                .cloned()
                .collect::<Vec<_>>();
            let mut runtimes = Vec::with_capacity(session_ids.len());
            for session_id in session_ids {
                let Some(runtime) = sessions.remove(&session_id) else {
                    continue;
                };
                // A completed install/upgrade restart is not a crash: the
                // rebuilt runtime must start with a clean crash budget.
                // The clears, the card settlement and the journal flush all
                // stay inside this take's critical section: they are keyed
                // by session id, and the sessions lock is what orders them
                // against a concurrent `get_or_spawn` — a clear (or a
                // buffered drop-flush) running after that call re-seeded the
                // session could erase the successor's fresh crash state or
                // regress its journal sequence.
                self.clear_retirement_bookkeeping(&session_id);
                self.cancel_runtime_pending_cards(&session_id, Some(&runtime.bridge))
                    .await;
                // runtime 已从共享表移除，避免新请求继续复用旧账号进程；显式使用旧
                // runtime 的 bridge 记录取消事件，让 timeline、acp-state 与前端 pending
                // 状态同时收口。
                runtime.bridge.flush_journal();
                runtimes.push((session_id, runtime));
            }
            runtimes
        };
        for (_session_id, runtime) in runtimes {
            runtime.shutdown().await;
        }
    }

    // ------------------------------------------------------------------
    // 第三方 Provider（中转）管理
    // ------------------------------------------------------------------

    pub async fn list_acp_providers(&self, agent: &str) -> Result<AcpProvidersView> {
        // Round-46 review: the sync body polls the cross-process section
        // lock (up to SECTION_LOCK_TIMEOUT) and reads the keychain — both
        // blocking; keep them off the async runtime workers, which also
        // drive the ACP engine session pumps.
        let providers = self.providers.clone();
        let agent = agent.to_string();
        on_blocking(move || providers.list(&agent)).await
    }

    /// 读取 Provider 的 API key（明文，仅编辑弹窗「显示密钥」按需调用）。
    pub async fn get_acp_provider_key(
        &self,
        agent: &str,
        provider_id: &str,
    ) -> Result<Option<String>> {
        // Round-46 review: keychain I/O — this used to be a synchronous
        // command executed on the main thread (the original freeze class);
        // the blocking read now runs on a blocking worker.
        let providers = self.providers.clone();
        let agent = agent.to_string();
        let provider_id = provider_id.to_string();
        on_blocking(move || {
            // The pointer the record names, not the deterministic slot
            // (round-51 review follow-up): a legacy record's real key sits
            // at a noncanonical slot, and a keyless record reveals nothing
            // even when an orphan sits at the synthesized slot — the old
            // deterministic read showed the user whatever unrelated value
            // lived there. A missing record answers None: no record, no
            // key to reveal.
            match providers.store().record_after_reload(&agent, &provider_id) {
                Some(record) => providers.record_api_key(&agent, &record),
                None => Ok(None),
            }
        })
        .await
    }

    /// 保存 Provider。若保存的是**生效中**的 Provider，配置已重写但运行中的
    /// CLI 进程仍持旧配置（尤其 codex 的 key 在 spawn 时注入）；与 switch/
    /// delete/official 一致重启该 Agent 会话，否则 UI「生效中」与实际进程
    /// 不一致（复审 N2）。
    pub async fn save_acp_provider(
        &self,
        agent: &str,
        provider_id: Option<&str>,
        name: String,
        base_url: String,
        model: Option<String>,
        model_slots: Option<std::collections::HashMap<String, String>>,
        context_window: Option<i64>,
        wire_api: ProviderWireApi,
        api_key: Option<String>,
        api_key_action: crate::platform::credential_store::CredentialEditAction,
    ) -> Result<ProviderRecord> {
        let backend = AgentBackend::parse(Some(agent))?;
        // Round-46 review: the sync save polls the section lock, does
        // keychain work, and writes vendor configs — run it on a blocking
        // worker (M3).
        let providers = self.providers.clone();
        let agent_owned = agent.to_string();
        let provider_id = provider_id.map(str::to_string);
        let (record, is_current) = on_blocking(move || {
            let record = providers.save(
                &agent_owned,
                provider_id.as_deref(),
                name,
                base_url,
                model,
                model_slots,
                context_window,
                wire_api,
                api_key,
                api_key_action,
            )?;
            // 保存的是生效中 Provider：配置已重写，重启该 Agent 会话使新配置生效
            // （与 switch/delete/official 同一链路；codex 的 key 在 spawn 时注入）。
            // 判定走 reload 后的 fresh read：reload-on-mutator 落地后，CLI 进程
            // 可以在本 GUI 启动后改写 current，读内存会把「当前 Provider」判错，
            // 该重启的会话不重启（或反之）。
            // The fresh read polls the cross-process section lock (up to
            // SECTION_LOCK_TIMEOUT) and reloads the store from disk — blocking,
            // so it stays on the same blocking worker as the save above.
            let is_current = providers
                .store()
                .current_after_reload(&agent_owned)
                .as_deref()
                == Some(record.id.as_str());
            Ok((record, is_current))
        })
        .await?;
        if is_current {
            self.invalidate_auth_cache(backend);
            self.restart_agent_sessions(backend).await;
        }
        Ok(record)
    }

    /// 删除 Provider；若删除的是当前 Provider，自动恢复官方登录并重启 runtime。
    /// 配置回退在 `ProviderManager::delete` 内部完成（先 revert 后删 store）。
    /// Returns the post-removal status plus an in-band keyring-deletion warning
    /// (commit-first: a keyring failure cannot fail the command, so it is
    /// reported truthfully in-band — see [`DeletedAcpProvider`]).
    pub async fn delete_acp_provider(
        &self,
        agent: &str,
        provider_id: &str,
    ) -> Result<DeletedAcpProvider> {
        let backend = AgentBackend::parse(Some(agent))?;
        // 与 save 同一 fresh-read 纪律：CLI 在本 GUI 背后的 switch 不得让
        // 重启判定沿用启动时的内存值。Round-46 review: both the fresh read
        // (section lock) and the delete (keychain) are blocking — run the
        // pair on a blocking worker in decision order.
        let providers = self.providers.clone();
        let agent = agent.to_string();
        let provider_id = provider_id.to_string();
        let (was_current, keyring_warning) = on_blocking(move || {
            let was_current = providers.store().current_after_reload(&agent).as_deref()
                == Some(provider_id.as_str());
            // The removal is commit-first: a keyring-delete failure arrives
            // in band and must reach the frontend, not the app log alone
            // (round-51 review — the GUI never rendered it before).
            let removal = providers.delete(&agent, &provider_id)?;
            Ok((was_current, removal.keyring_warning))
        })
        .await?;
        if was_current {
            self.invalidate_auth_cache(backend);
            self.restart_agent_sessions(backend).await;
        }
        let status = self.status_for_async(backend).await;
        Ok(DeletedAcpProvider {
            status,
            keyring_warning,
        })
    }

    /// 切换 Provider：写入 CLI 配置文件 → store 持久化 → 刷新探测缓存 → 重启
    /// 该 Agent 的运行中会话 → 返回最新状态。任一步失败返回错误且不报成功。
    pub async fn switch_acp_provider(
        &self,
        agent: &str,
        provider_id: &str,
    ) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent))?;
        // Round-46 review: the switch body can park on a keychain prompt —
        // blocking worker (M3).
        let providers = self.providers.clone();
        let agent = agent.to_string();
        let provider_id = provider_id.to_string();
        on_blocking(move || providers.switch(&agent, &provider_id)).await?;
        self.invalidate_auth_cache(backend);
        self.restart_agent_sessions(backend).await;
        Ok(self.status_for_async(backend).await)
    }

    /// 恢复官方登录：只删除本功能写入的键/表，然后走同一套重启链路。
    pub async fn switch_acp_provider_official(&self, agent: &str) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent))?;
        // Round-46 review: same blocking-worker discipline as `switch`.
        let providers = self.providers.clone();
        let agent = agent.to_string();
        on_blocking(move || providers.switch_official(&agent)).await?;
        self.invalidate_auth_cache(backend);
        self.restart_agent_sessions(backend).await;
        Ok(self.status_for_async(backend).await)
    }

    pub async fn export_acp_providers(&self, agent: &str) -> Result<String> {
        let providers = self.providers.clone();
        let agent = agent.to_string();
        on_blocking(move || providers.export(&agent)).await
    }

    pub async fn import_acp_providers(&self, agent: &str, json: &str) -> Result<ImportResult> {
        let providers = self.providers.clone();
        let agent = agent.to_string();
        let json = json.to_string();
        on_blocking(move || providers.import(&agent, &json)).await
    }

    /// Per-session provider override (F11): writes the "provider" key into the
    /// per-session config and restarts every session runtime of that agent
    /// (the config applies per agent, so one runtime cannot restart alone);
    /// `provider_id=None` restores the agent's official login. Resolution
    /// order: session option > global current_provider.
    pub async fn set_acp_session_provider(
        &self,
        session_id: &str,
        provider_id: Option<String>,
    ) -> Result<CodexAcpSessionInfo> {
        if !self.is_acp(session_id) {
            bail!("当前会话不是 ACP 会话");
        }
        let backend = self.backend(session_id);
        // Switching providers restarts every session runtime of that agent,
        // not just the current one; reject while any of its sessions is
        // generating (same busy semantics as set_model/set_mode) instead of
        // hard-killing an in-flight turn.
        if self.sessions.lock().await.iter().any(|(id, runtime)| {
            self.agents.backend(id) == backend
                && runtime.busy.load(std::sync::atomic::Ordering::Acquire)
        }) {
            bail!("该 Agent 的 ACP 会话仍在生成，本轮结束后才能切换 Provider");
        }
        let agent = backend.agent_id().context("非 ACP 会话")?;
        match provider_id {
            Some(provider_id) => {
                // 同 save/delete 的 fresh-read 纪律：CLI 进程在本 GUI 启动后
                // add 的 Provider，读启动内存会被误判「不存在」。
                // The fresh read polls the cross-process section lock and
                // reloads the store from disk — blocking worker, matching
                // save/delete/switch.
                let providers = self.providers.clone();
                let agent_owned = agent.to_string();
                let provider_owned = provider_id.clone();
                on_blocking(move || {
                    providers
                        .store()
                        .record_after_reload(&agent_owned, &provider_owned)
                        .with_context(|| format!("Provider 不存在: {provider_owned}"))
                })
                .await?;
                // Round-49 review: the session-index mutator polls the
                // cross-process section lock and rewrites the whole
                // session-agents.json — blocking worker, same as the fresh
                // read above.
                let agents = self.agents.clone();
                let session_owned = session_id.to_string();
                on_blocking(move || {
                    agents.set_acp_config_value(&session_owned, "provider", &provider_id)
                })
                .await?;
            }
            None => {
                let agents = self.agents.clone();
                let session_owned = session_id.to_string();
                on_blocking(move || agents.clear_acp_config_value(&session_owned, "provider"))
                    .await?;
            }
        }
        self.restart_agent_sessions(backend).await;
        self.session_info(session_id).await
    }

    /// 当前会话生效的 Provider key（会话 option > 全局 current_provider）。
    /// 仅用于 Codex 的 spawn env 注入。
    ///
    /// The decision reads poll the cross-process section lock (up to
    /// SECTION_LOCK_TIMEOUT) and reload the store from disk, and the key
    /// itself comes from the keychain — all blocking, so they run on a
    /// blocking worker. The only caller is `get_or_spawn`'s async spawn
    /// path, which currently holds the pool-wide `sessions` mutex while
    /// this runs (a parked keychain prompt therefore serializes all ACP
    /// session entrypoints for its duration; `spawn_blocking` keeps it off
    /// the runtime workers, and credential-read errors return before the
    /// spawn-error arm so they do not consume the crash budget).
    ///
    /// Deliberate cost, disclosed (round-51 review): the key is read with
    /// `record_api_key` → `get_authoritative`, BYPASSING the process
    /// VALUE_CACHE on every spawn. A cached answer could inject a key a
    /// peer process already rotated or deleted into a config that is being
    /// (re)spawned right now — the stale-injection this PR exists to close.
    /// The trade-off is keyring latency per session spawn and, on macOS
    /// ad-hoc-signed builds, a possible re-prompt on spawns that would
    /// previously have been served from the cache (the cache's
    /// 「避免反复弹窗」 fast path, credential_store.rs). Frequency is
    /// session-start (and the restart_agent_sessions fan-out after every
    /// switch/save/delete), not per-request.
    async fn session_provider_api_key(&self, session_id: &str) -> Result<Option<String>> {
        let backend = self.backend(session_id);
        let Some(agent) = backend.agent_id() else {
            return Ok(None);
        };
        // In-memory read: the session's own provider option.
        let session_provider = self
            .agents
            .get(session_id)
            .acp_config_values
            .get("provider")
            .cloned();
        // codex 的 key 在 spawn 时注入：判定必须走 reload 后的 fresh
        // read——CLI 进程在本 GUI 启动后 switch 过 current 时，读启动
        // 内存会把旧 Provider 的 key 注进指向新 endpoint 的 config，
        // 产生无因的 401。与 save/delete 的 fresh-read 纪律同一形状。
        // 一次 state_after_reload 同时取回 current 与 providers 表：原
        // 先的 current_after_reload + record_after_reload 是两段各自
        // 加锁重读的临界区，这里的本地查找在同一份快照上完成判定。
        let providers = self.providers.clone();
        let agent = agent.to_string();
        on_blocking(move || {
            let state = providers.store().state_after_reload(&agent);
            let provider_id = match session_provider {
                Some(provider_id) => Some(provider_id),
                None => state.current_provider_id.clone(),
            };
            let Some(provider_id) = provider_id else {
                return Ok(None);
            };
            // The pointer the record names, not the deterministic slot
            // (round-51 review follow-up): this key is INJECTED into live
            // ACP sessions, so a legacy record must contribute its real
            // secret (the synthesized slot may hold an unrelated sentinel
            // the endpoint would 401 on), and a keyless record must inject
            // nothing even when an orphan sits at the synthesized slot.
            let Some(record) = state
                .providers
                .iter()
                .find(|candidate| candidate.id == provider_id)
            else {
                return Ok(None);
            };
            let key = providers.record_api_key(&agent, record)?;
            // A keyed record's miss on an unreachable OS keyring is an
            // AMBIGUOUS credential failure, not "no key": the file fallback
            // answered None while the real secret sits in the OS keyring.
            // Report it before spawn instead of injecting nothing and
            // failing later at the endpoint. A keyless record names no
            // pointer and legitimately contributes no key.
            if key.is_none()
                && let Some(pointer) = record.validated_credential_pointer(&agent)
                && providers.credential_os_keyring_unreachable(&pointer)
            {
                return Err(anyhow::anyhow!(
                    "无法读取 Provider '{}' 的 API key：系统凭据库不可达，请修复系统凭据访问后重试",
                    provider_id
                ));
            }
            Ok(key)
        })
        .await
    }

    /// 卸载 ACP Agent CLI。有运行中会话时拒绝；`cleanup=true` 时额外删除该 Agent
    /// 的配置目录、受管 Provider 与对应凭据（前端默认不勾选）。
    pub async fn uninstall_acp_agent(&self, agent: &str, cleanup: bool) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent}");
        }
        // 请求日志必须在任何前置检查之前：被「运行中会话」等拦截时也要留下
        // 记录，否则用户报「卸载没反应」时日志里什么都没有。
        let operation_id = diagnostics::operation_id("uninstall");
        diagnostics::write(
            &operation_id,
            "uninstall:requested",
            format!("agent={agent} cleanup={cleanup}"),
        );
        {
            let sessions = self.sessions.lock().await;
            let running = sessions
                .keys()
                .filter(|session_id| self.agents.backend(session_id) == backend)
                .count();
            if running > 0 {
                diagnostics::write(
                    &operation_id,
                    "uninstall:rejected",
                    format!("agent={agent} running_sessions={running}"),
                );
                bail!(
                    "{} 有 {running} 个运行中的会话，请先关闭会话后再卸载",
                    backend.display_name()
                );
            }
        }
        // 按安装来源分派卸载命令；先刷新探测缓存拿到准确来源
        match backend {
            AgentBackend::CodexAcp => {
                self.refresh_runtime_probe(false).await;
            }
            _ => {
                self.refresh_agent_cli_probe(backend).await;
            }
        }
        let install_source = match backend {
            AgentBackend::CodexAcp => self
                .runtime_probe
                .read()
                .codex_install_source
                .map(str::to_string),
            AgentBackend::ClaudeAcp | AgentBackend::KimiAcp => self
                .cli_probe_for(backend)
                .and_then(|cli| cli.install_source)
                .map(str::to_string),
            AgentBackend::Deepseek => None,
        };
        // 卸载前自检：刷新探测后既无安装来源、官方脚本路径也无残留时，明确告知
        // 「无需卸载」，而不是静默执行空操作给用户「卸完了」的错觉。
        let official_paths = providers::lifecycle::official_script_paths(backend);
        let has_official_residual = tokio::task::spawn_blocking(move || {
            official_paths.into_iter().any(|path| path.exists())
        })
        .await
        .context("检查 Agent 安装路径任务异常退出")?;
        if install_source.is_none() && !has_official_residual {
            bail!("未检测到已安装的 {} CLI，无需卸载", backend.display_name());
        }
        let command = providers::lifecycle::uninstall_command(backend, install_source.as_deref());
        match command {
            providers::lifecycle::UninstallCommand::Spawn((program, args)) => {
                diagnostics::write(
                    &operation_id,
                    "uninstall:spawn",
                    format!("agent={agent} program={program}"),
                );
                tokio::task::spawn_blocking(move || {
                    let mut command =
                        crate::platform::process::external_command(std::path::Path::new(&program));
                    command.args(&args);
                    let status = command
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()
                        .with_context(|| format!("启动卸载命令失败: {program}"))?;
                    if !status.success() {
                        anyhow::bail!(
                            "卸载命令失败({program}): {}",
                            status
                                .code()
                                .map_or_else(|| "信号终止".to_string(), |code| code.to_string())
                        );
                    }
                    Ok::<(), anyhow::Error>(())
                })
                .await
                .context("卸载任务异常退出")??;
            }
            providers::lifecycle::UninstallCommand::RemovePaths(paths) => {
                let rendered = paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(",");
                diagnostics::write(
                    &operation_id,
                    "uninstall:remove_paths",
                    format!("agent={agent} paths={rendered}"),
                );
                tokio::task::spawn_blocking(move || remove_agent_paths(paths))
                    .await
                    .context("删除 Agent 文件任务异常退出")??;
            }
        }
        self.refresh_agent_cli_probe(backend).await;
        if cleanup {
            let config_paths = providers::lifecycle::config_paths(backend);
            tokio::task::spawn_blocking(move || remove_agent_paths(config_paths))
                .await
                .context("删除 Agent 配置任务异常退出")??;
        }
        // Round-32 review: failed STORE-RECORD removals ride their own channel
        // (see record_or_retire_provider_removal_failures) — a clean result
        // here must not hide a provider record that could not be deleted.
        // Round-44 review item 3: the pass outcome stays Option — cleanup
        // SKIPPED (None) is not a resolution and must not retire the recorded
        // clause (uninstalling a second channel with cleanup unchecked used to
        // clear the warning while the failed records still existed). A
        // non-ACP backend has no provider store, so its missing pass counts
        // as a resolved-empty pass.
        let removal_outcome = if let Some(agent_id) = if cleanup {
            Some(backend.agent_id().context("非 ACP 后端")?)
        } else {
            backend.agent_id()
        } {
            run_pool_keyring_cleanup_pass(
                &self.providers,
                backend,
                agent_id,
                cleanup,
                self.keyring_cleanup_unresolved.as_ref(),
                self.keyring_cleanup_warnings.as_ref(),
            )
            .await?
        } else {
            Some(Vec::new())
        };
        // 渠道翻转防护：卸载后仍探测到「已安装」说明存在另一渠道的安装（如
        // 脚本目录删除后探测回落到 npm/PATH 的另一份）。如实告知，避免
        // 「卸不掉」的错觉；再次卸载会按新探测到的渠道处理另一份。
        // The structured cleanup warning rides its own status field (localized
        // by the frontend), so it coexists with the channel-flip error and is
        // never overwritten by it; `status.error` still carries the channel
        // flip (merged with any pre-existing status/login error, not replaced).
        let mut status = self.status_for_async(backend).await;
        record_uninstall_removal_outcome(
            &self.runtime_errors,
            &self.provider_removal_failures,
            backend,
            removal_outcome.as_deref(),
            &mut status.error,
        );
        if status.installed {
            let warning = format!(
                "{} 已按 {} 渠道卸载，但{}",
                backend.display_name(),
                install_source.as_deref().unwrap_or("script"),
                CHANNEL_FLIP_WARNING_MARKER,
            );
            let merged_stored = merge_uninstall_warning(self.runtime_errors.get(backend), &warning);
            self.runtime_errors.set(backend, merged_stored);
            status.error = Some(merge_uninstall_warning(status.error.take(), &warning));
        } else {
            // Clean finish (round-16 review P2-5): removing the first of two
            // installs records the channel-flip warning above; removing the
            // last one must retire it as well — the status readers at
            // 3033/3207 keep carrying runtime_errors back into status.error,
            // so the persistent display area (frontend statusError) would
            // forever ask the user to "uninstall again" while no install and
            // no uninstall entry point remains.
            retire_channel_flip_warning(&self.runtime_errors, backend, &mut status.error);
        }
        Ok(status)
    }

    /// 官方登出：运行 CLI 的登出子命令（codex `logout` / claude `auth logout` /
    /// kimi `provider remove managed:kimi-code`——已实测等效登出，见 lifecycle.rs）。
    /// 不重启会话：中转会话不受影响；官方登录态的会话在下次 spawn 时会按
    /// 未认证处理。
    pub async fn logout_acp_agent(&self, agent: &str) -> Result<CodexAcpStatus> {
        let backend = AgentBackend::parse(Some(agent))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent}");
        }
        let args = providers::lifecycle::logout_args(backend).with_context(|| {
            format!(
                "{} 的 CLI 不支持非交互登出（可在终端内使用其 TUI 的 /logout）",
                backend.display_name()
            )
        })?;
        let executable = self
            .login_executable(backend)
            .with_context(|| format!("未检测到可用的 {} CLI", backend.display_name()))?;
        let operation_id = diagnostics::operation_id("logout");
        diagnostics::write(
            &operation_id,
            "logout:spawn",
            format!("agent={agent} executable={}", executable.display()),
        );
        tokio::task::spawn_blocking(move || {
            let mut command = crate::platform::process::external_command(&executable);
            command.args(&args);
            let status = command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .with_context(|| format!("启动登出命令失败: {}", executable.display()))?;
            if !status.success() {
                anyhow::bail!(
                    "登出命令失败: {}",
                    status
                        .code()
                        .map_or_else(|| "信号终止".to_string(), |code| code.to_string())
                );
            }
            Ok::<(), anyhow::Error>(())
        })
        .await
        .context("登出任务异常退出")??;
        self.invalidate_auth_cache(backend);
        Ok(self.status_for_async(backend).await)
    }

    pub fn open_agent_login_url(&self, agent_id: &str) -> Result<()> {
        let backend = AgentBackend::parse(Some(agent_id))?;
        let url = self
            .login_states
            .read()
            .get(&backend)
            .and_then(|state| state.url.clone())
            .with_context(|| format!("{} 授权链接尚未生成，请稍候", backend.display_name()))?;
        if let Some(browser) = [
            "firefox",
            "google-chrome",
            "google-chrome-stable",
            "chromium",
            "chromium-browser",
            "brave-browser",
            "brave",
        ]
        .into_iter()
        .find_map(find_in_path)
        {
            let mut browser_command = std::process::Command::new(&browser);
            browser_command.arg("--new-window").arg(&url);
            crate::platform::os::spawn_detached_and_reap(&mut browser_command)
                .with_context(|| format!("启动浏览器失败: {}", browser.display()))?;
            eprintln!(
                "[pinvou3-app] {} authorization page requested via {}",
                backend.display_name(),
                browser.display(),
            );
            return Ok(());
        }
        crate::platform::os::open_target(&url, &format!("{} 授权页面", backend.display_name()))
            .map_err(anyhow::Error::msg)
    }

    pub async fn submit_agent_login_code(&self, agent_id: &str, code: &str) -> Result<()> {
        let backend = AgentBackend::parse(Some(agent_id))?;
        if backend != AgentBackend::ClaudeAcp {
            bail!("{} 登录不需要回填授权码", backend.display_name());
        }
        let code = code.trim();
        if code.is_empty() || code.len() > 4096 || code.chars().any(char::is_control) {
            bail!("Claude 授权码格式无效");
        }
        let mut inputs = self.login_inputs.lock().await;
        let input = inputs
            .get_mut(&backend)
            .context("Claude 登录进程未等待授权码，请重新发起登录")?;
        input
            .write_all(format!("{code}\n").as_bytes())
            .await
            .context("向 Claude 登录进程提交授权码失败")?;
        input.flush().await.context("刷新 Claude 授权码失败")?;
        if let Some(state) = self.login_states.write().get_mut(&backend) {
            state.input_required = false;
            state.error = None;
        }
        Ok(())
    }

    fn login_executable(&self, backend: AgentBackend) -> Option<PathBuf> {
        match backend {
            AgentBackend::CodexAcp => {
                // Bridge adapter 存在性保留为 Codex 登录入口的前置检查。
                self.resolve_adapter()?;
                self.resolve_codex().map(|resolved| resolved.path)
            }
            AgentBackend::ClaudeAcp => {
                let adapter = self.resolve_claude_adapter()?;
                resolve_claude_cli(Some(&adapter))
            }
            AgentBackend::KimiAcp => resolve_kimi_path(),
            AgentBackend::Deepseek => None,
        }
    }

    async fn run_agent_login(&self, backend: AgentBackend, executable: PathBuf) -> Result<()> {
        let operation_id = diagnostics::operation_id("login");
        diagnostics::write(
            &operation_id,
            "login:spawn",
            format!(
                "agent={} executable={}",
                backend.agent_id().unwrap_or("deepseek"),
                executable.display()
            ),
        );
        let mut command = agent_login_command(backend, &executable);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command
            .spawn()
            .with_context(|| format!("启动 {} CLI 登录失败", backend.display_name()))?;
        let stdin = child.stdin.take().context("读取 Agent 登录标准输入失败")?;
        if backend == AgentBackend::ClaudeAcp {
            self.login_inputs.lock().await.insert(backend, stdin);
        }
        let stdout = child.stdout.take().context("读取 Agent 登录标准输出失败")?;
        let stderr = child.stderr.take().context("读取 Agent 登录错误输出失败")?;
        let stdout_reader = tokio::spawn(capture_agent_login_output(
            stdout,
            backend,
            self.login_states.clone(),
        ));
        let stderr_reader = tokio::spawn(capture_agent_login_output(
            stderr,
            backend,
            self.login_states.clone(),
        ));
        let timeout = if backend == AgentBackend::KimiAcp {
            Duration::from_secs(1800)
        } else {
            Duration::from_secs(600)
        };
        let status = match tokio::time::timeout(timeout, child.wait()).await {
            Ok(result) => result.context("等待 Agent 登录进程失败")?,
            Err(_) => {
                diagnostics::write(
                    &operation_id,
                    "login:timeout",
                    format!("timeout_seconds={}", timeout.as_secs()),
                );
                let _ = child.kill().await;
                let _ = child.wait().await;
                bail!("授权等待超时，请重新登录");
            }
        };
        let stdout_output = stdout_reader.await.unwrap_or_default();
        let stderr_output = stderr_reader.await.unwrap_or_default();
        let failure_detail = (backend == AgentBackend::KimiAcp && !status.success())
            .then(|| kimi_login_failure_detail(&stdout_output, &stderr_output))
            .flatten();

        diagnostics::write(
            &operation_id,
            "login:process_exit",
            match failure_detail.as_deref() {
                Some(detail) => format!("status={status} detail={detail}"),
                None => format!("status={status}"),
            },
        );

        if !status.success() {
            if let Some(detail) = failure_detail {
                bail!("{} 登录进程失败：{detail}", backend.display_name());
            }
            bail!("{} 登录进程退出: {status}", backend.display_name());
        }
        self.invalidate_auth_cache(backend);
        if !self.agent_authenticated_async(backend, &executable).await {
            if backend == AgentBackend::KimiAcp {
                bail!("Kimi 登录授权已完成，但未获取到可用模型，请重新登录并检查账号权益或网络");
            }
            bail!(
                "{} 登录进程已结束，但未检测到有效授权信息",
                backend.display_name()
            );
        }
        Ok(())
    }

    pub async fn send_message(
        &self,
        session_id: &str,
        content: String,
        attachments: Vec<crate::features::files::file_ingest::IngestResult>,
        workspace_references: Vec<String>,
    ) -> Result<()> {
        let workspace = self.execution_workspace(session_id)?;
        let workspace_references =
            workspace::resolve_workspace_references(&workspace, &workspace_references)?;
        let runtime = self.get_or_spawn(session_id).await?;
        // Hold the pre-admission window open for rebind eviction from here to
        // admission (review #463 round-8 M1): `prepare_codex_prompt` reads and
        // encodes every image attachment synchronously and is not bounded, so
        // an eviction landing in between would remove and shut down the
        // runtime this sender is about to prompt. Drop releases on every path.
        let _admission = PromptAdmissionGuard::new(&runtime.prompt_pending);
        let prepared = prepare_codex_prompt(
            &content,
            &attachments,
            &workspace_references,
            &runtime.prompt_capabilities,
        )?;
        admit_prompt_turn(&runtime.busy, &runtime.configuring, session_id, || {
            self.session_store
                .touch_activity(session_id)
                .context("更新 ACP 会话最近活跃时间失败")
        })?;
        // Register the exact turn before yielding or exposing the admitted
        // request to Stop. `busy == true` therefore always has a turn id that
        // the cancel fallback can bind to instead of guessing at fire time.
        let turn_id = runtime
            .bridge
            .begin_turn(&content, &prepared.display_attachments);
        // Start silence measurement when the prompt is sent. Agent activity and
        // host delivery of card answers or cancellation can reset it afterward.
        stall::mark_activity(&runtime.activity);
        drop(_admission);
        let pool = self.clone();
        let session_id = session_id.to_string();
        tokio::spawn(async move {
            if runtime.prompt(turn_id, prepared.blocks).await {
                pool.handle_outdated_codex_runtime(&session_id).await;
            }
        });
        Ok(())
    }

    async fn handle_outdated_codex_runtime(&self, session_id: &str) {
        let operation_id = diagnostics::operation_id("runtime-upgrade");
        let current = self.runtime_probe.read().codex.clone();
        diagnostics::write(
            &operation_id,
            "upgrade_required:detected",
            format!(
                "session_id={session_id} current_source={} current_version={}",
                current
                    .as_ref()
                    .map(|resolved| resolved.source.as_str())
                    .unwrap_or("none"),
                current
                    .as_ref()
                    .map(|resolved| resolved.version.as_str())
                    .unwrap_or("none")
            ),
        );
        self.evict(session_id).await;
        self.codex_upgrade_required.store(true, Ordering::Release);
        // 下一次状态读取需要补充真实安装来源以选择正确升级路径；正常首屏不为
        // 这个低频分支预付 npm/brew 探测成本。
        self.runtime_probe.write().initialized = false;
        self.runtime_errors.set(
            AgentBackend::CodexAcp,
            format!(
                "当前 Codex {} 已无法支持所选模型，请通过官方安装方式升级到最新版后重试。",
                current
                    .as_ref()
                    .map(|resolved| resolved.version.as_str())
                    .unwrap_or("未知版本")
            ),
        );
        diagnostics::write(
            &operation_id,
            "upgrade_required:user_confirmation_needed",
            "official_upgrade_required",
        );
    }

    pub async fn cancel(&self, session_id: &str) {
        self.cancel_pending_permissions(session_id).await;
        self.cancel_pending_elicitations(session_id).await;
        match self.sessions.lock().await.get(session_id).cloned() {
            Some(runtime) => {
                if runtime.busy.load(Ordering::Acquire) {
                    let turn_id = runtime.bridge.current_turn_id();
                    runtime.cancel();
                    // Journal the cancel request before scheduling the settle
                    // watchdog: the timeline journal then records that the
                    // stop was requested even when the agent never answers and
                    // the watchdog has to settle locally. This is a journal
                    // record only — acp-state `lastStatus` is not patched and
                    // the UI renders no cancelling state from it.
                    runtime.bridge.emit_with_turn(
                        turn_id.clone(),
                        "cancel_requested",
                        json!({ "status": "cancelling" }),
                    );
                    // Stop cannot wait forever for the agent. An upstream adapter
                    // may never answer a dropped or absorbed prompt; field evidence
                    // showed four clicks before its own cancel floor settled it.
                    if let Some(turn_id) = turn_id {
                        self.schedule_cancel_settle(
                            session_id.to_string(),
                            runtime.clone(),
                            turn_id,
                        );
                    } else {
                        // send_message registers the turn synchronously before
                        // yielding, so this is an invariant violation. Never
                        // guess later: doing so could close a different turn.
                        diagnostics::write(
                            &diagnostics::operation_id("cancel-settle"),
                            "session:cancel_without_turn_id",
                            format!("session_id={session_id}"),
                        );
                    }
                } else {
                    // session 已恢复但当前进程没有活跃 prompt 时，session/cancel 无法
                    // 命中旧进程的 turn。直接收口持久化孤儿回合，让停止操作可恢复且幂等。
                    runtime
                        .bridge
                        .interrupt_orphaned_turns("cancel_without_active_prompt");
                }
            }
            _ => {
                // 正常 UI 加载会先 lazy spawn runtime；这里仍为启动失败或竞态保留兜底，
                // 避免“停止”在没有内存 runtime 时静默无效。
                EventBridge::new(self.app.clone(), session_id.to_string())
                    .interrupt_orphaned_turns("cancel_without_runtime");
            }
        }
    }

    /// Settle locally if the agent does not answer within the user-Stop grace period.
    fn schedule_cancel_settle(
        &self,
        session_id: String,
        runtime: Arc<AcpSession>,
        turn_id: String,
    ) {
        // Deduplicate repeated Stop clicks per turn. If that turn ends and the
        // next begins, it may install a fallback while the old task can only observe it.
        if !runtime.cancel_settle_turns.lock().insert(turn_id.clone()) {
            return;
        }
        let sessions = self.sessions.clone();
        tokio::spawn(async move {
            let deadline = Instant::now() + stall::CANCEL_SETTLE_GRACE;
            while Instant::now() < deadline {
                if !runtime.busy.load(Ordering::Acquire)
                    || runtime.bridge.current_turn_id().as_deref() != Some(turn_id.as_str())
                {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            let settled = {
                // Keep the registry locked across the claim/timing/busy
                // sequence. A restart or eviction cannot replace the runtime
                // between the pointer check and the session-level timing close.
                let registered = sessions.lock().await;
                let matches = cancel_settle_matches(
                    registered.get(&session_id),
                    &runtime,
                    runtime.bridge.current_turn_id().as_deref(),
                    &turn_id,
                );
                matches
                    && runtime.busy.load(Ordering::Acquire)
                    && runtime.settle_turn_once(
                        &turn_id,
                        "Interrupted",
                        None,
                        Some("cancel_timeout"),
                    )
            };
            if settled {
                runtime
                    .bridge
                    .emit("runtime_notice", json!({ "kind": "cancel_timeout" }));
                diagnostics::write(
                    &diagnostics::operation_id("cancel-settle"),
                    "session:cancel_timeout",
                    format!(
                        "session_id={session_id} grace_secs={}",
                        stall::CANCEL_SETTLE_GRACE.as_secs()
                    ),
                );
            }
            runtime.cancel_settle_turns.lock().remove(&turn_id);
        });
    }

    /// Drop a session's crash budget and any parked restart disclosure
    /// together. Callers MUST hold the pool sessions lock: both maps are
    /// keyed by session id, so taking them inside the same critical section
    /// as the runtime removal is what orders them against a concurrent
    /// `get_or_spawn` — that call performs every one of its own budget and
    /// disclosure accesses while holding the lock, so a clear outside it
    /// could interleave with a successor's spawn and erase freshly recorded
    /// crash throttling or a parked replacement notice (a no-await span does
    /// not: on the multi-thread runtime another worker can hold the lock and
    /// run a full spawn while this task is descheduled between two
    /// statements). `restart_agent_sessions`, `shutdown_all` and the
    /// `get_or_spawn` arms hold the lock across their own map accesses for
    /// the same reason.
    fn clear_retirement_bookkeeping(&self, session_id: &str) {
        self.runtime_crash_budgets.lock().remove(session_id);
        self.runtime_restart_disclosures.lock().remove(session_id);
    }

    pub async fn evict(&self, session_id: &str) {
        self.cancel_pending_permissions(session_id).await;
        self.cancel_pending_elicitations(session_id).await;
        // The helper index map previously only grew: entries of truly
        // deleted sessions were retained forever. Removing them together
        // with the eviction is safe — `is_acp_metadata` rebuilds the entry
        // on demand from persisted metadata during list() (the agents index
        // or the `* (ACP)` model string), and startup rebuilds the whole map
        // from session metadata. Surviving sessions (upgrade restarts, model
        // probes) self-heal on the next list(); idle eviction goes through
        // `evict_if_idle`, never through this path, so its map entries stay.
        self.acp_metadata_backends.write().remove(session_id);
        let taken = {
            let mut sessions = self.sessions.lock().await;
            let taken = sessions.remove(session_id);
            // A deliberate eviction is not a crash: drop the session's crash
            // budget together with the runtime so the next spawn starts
            // clean. Cleared inside the take's critical section (see
            // [`Self::clear_retirement_bookkeeping`]); the journal flush is
            // under the same section so the card settlements cancelled above
            // are durable before any concurrent `get_or_spawn` can seed a
            // replacement's EventBridge sequence from this journal.
            self.clear_retirement_bookkeeping(session_id);
            if let Some(runtime) = &taken {
                runtime.bridge.flush_journal();
            }
            taken
        };
        if let Some(runtime) = taken {
            runtime.shutdown().await;
        }
    }

    /// 仅空闲回收使用的回收路径（TOCTOU 防护）：`reap_idle_sessions` 的候选
    /// 快照与 `evict` 之间没有共享 gate，快照后到达的 `send_message` 可能已
    /// 经 `busy.swap(true)` 把 turn 跑起来，直接 remove + `child.kill()` 会
    /// 误杀在途 prompt。复核 + 移除由 [`take_session_if_still_idle`] 在同一把
    /// sessions 锁内原子完成：`get_or_spawn` 复用即刷新 last_activity，任何
    /// 快照后到达的真实请求都会把 idle_for 归零（busy 在途更直接命中），复核
    /// 自然失败、会话原样保留，留待下一轮巡检。返回是否真正回收。删除 /
    /// 升级等其他路径仍走 `evict`，语义不变。
    async fn evict_if_idle(&self, session_id: &str) -> bool {
        let active_id = self.session_store.active_id();
        // The take hands back the sessions lock still held: every keyed
        // settle step below (budget/disclosure clear, card settlement,
        // journal flush) must stay inside the take's critical section so a
        // concurrent `get_or_spawn` can neither read the retired budget nor
        // have a replacement's fresh state erased, and can only seed a
        // replacement bridge after these settlements are durable.
        let Some((runtime, sessions)) =
            take_session_if_still_idle(&self.sessions, session_id, |runtime| {
                should_reap_idle(
                    runtime.busy.load(Ordering::Acquire),
                    runtime.configuring.load(Ordering::Acquire),
                    active_id.as_deref() == Some(session_id),
                    runtime.idle_for(),
                )
            })
            .await
        else {
            return false;
        };
        // Idle reaping is deliberate retirement, not a crash: the budget must
        // not survive the runtime it was tracked by.
        self.clear_retirement_bookkeeping(session_id);
        // A reap can still land on a runtime that died unexpectedly and was
        // never accessed again (its crash would otherwise only feed the
        // budget through the Dead arm). Re-parking the disclosure keeps the
        // next spawn honest — the user's agent context was lost, so the
        // rebuild surfaces the restarted notice. The budget itself stays
        // cleared: the 30-minute idle gate means no tight respawn loop can
        // route through this path, and the crash instant is unrecoverable
        // here, so a slot recorded now would mis-anchor the 60 s window.
        if runtime.lifecycle.take_uncounted_crash() {
            self.runtime_restart_disclosures
                .lock()
                .insert(session_id.to_string(), RuntimeRestart::Crash);
        }
        // Same F3 contract as `evict_if_idle_for_rebind`: the take already
        // removed the runtime from the map, so the pending-request cancels
        // must go through the reclaimed runtime's own bridge — a map lookup
        // would resolve None and silently skip the resolved events.
        self.cancel_pending_permissions_with_bridge(session_id, Some(&runtime.bridge))
            .await;
        self.cancel_pending_elicitations_with_bridge(session_id, Some(&runtime.bridge))
            .await;
        // Same flush-before-reseed invariant as `evict`.
        runtime.bridge.flush_journal();
        drop(sessions);
        runtime.shutdown().await;
        true
    }

    /// Rebind eviction (review #463 eviction-tail TOCTOU + round-8 M1/M2):
    /// like `evict_if_idle` the recheck and the removal
    /// are atomic under the sessions lock, but with the rebind predicate — a
    /// turn that starts after the command layer's post-migration recheck is
    /// observed as busy/configuring and keeps its runtime instead of being
    /// killed, and so is a runtime whose sender has resolved it but not yet
    /// admitted the turn (`prompt_pending`). There is no idle-duration gate
    /// beyond the small epsilon, and no active-session gate, because a rebound
    /// runtime must be rebuilt in the new directory even when recently used.
    /// A genuinely reclaimed runtime goes through the same cleanup as `evict`
    /// (pending prompts answered first, metadata-backend hint dropped), but
    /// with the reclaimed runtime's own bridge: the take already removed it
    /// from the map, so the map-based cancel lookup would resolve no bridge
    /// and silently skip the resolved events (review #463 F3).
    ///
    /// Returns false for a busy / configuring / admission-pending resident
    /// runtime — the command layer reports it as post-busy, so the user keeps
    /// a retry entry. A session without a resident runtime is trivially idle
    /// and counts as done, so it is not misreported as post-busy.
    pub async fn evict_if_idle_for_rebind(&self, session_id: &str) -> bool {
        let taken = take_session_for_rebind(&self.sessions, session_id, |runtime| {
            rebind_evictable(
                runtime.busy.load(Ordering::Acquire),
                runtime.configuring.load(Ordering::Acquire),
                runtime.prompt_pending.load(Ordering::Acquire) > 0,
                runtime.idle_for(),
            )
        })
        .await;
        let RebindEvictTake::Reclaimed(runtime, sessions) = taken else {
            // A session without a resident runtime (NoRuntime) has no pending
            // permission/elicitation to answer either, so only the Busy arm
            // skips cleanup. The lock-free `_with_bridge(_, None)` variants
            // (review #463 round-15 SF-A): the map-lookup variants take an
            // UNBOUNDED `sessions.lock()` — with a cold spawn holding that
            // lock across its ready timeout, one NoRuntime candidate would
            // stall the reclaim tail (and the process-wide rebind gate behind
            // it) far past the documented ceiling; the session was absent at
            // take time, so the lookup could only resolve None anyway.
            if matches!(taken, RebindEvictTake::NoRuntime) {
                self.cancel_runtime_pending_cards(session_id, None).await;
            }
            // Deliberately no budget/disclosure clear on this arm, unlike
            // the Reclaimed arm below: there is no runtime to retire, and a
            // rebind does not repair a broken install, so an accumulated
            // backoff staying armed is the honest state (and a parked
            // disclosure still fires when the rebuild eventually succeeds).
            // Clearing here would let a rebind be used to bypass the
            // tight-loop throttle.
            return matches!(taken, RebindEvictTake::NoRuntime);
        };
        self.acp_metadata_backends.write().remove(session_id);
        // Rebind eviction is deliberate retirement, not a crash. The clears,
        // the card settlement and the journal flush stay inside the take's
        // critical section (see [`Self::clear_retirement_bookkeeping`]) —
        // a replacement seeded by a concurrent `get_or_spawn` must not have
        // its fresh state erased, and must only seed after these settlements
        // are durable.
        self.clear_retirement_bookkeeping(session_id);
        // Cancel before shutdown, through the RECLAIMED runtime's own bridge
        // (review #463 F3): the take already removed the session from the map,
        // so the plain `cancel_pending_permissions` lookup would resolve
        // bridge=None and the frontend `permission_resolved` /
        // `elicitation_resolved` events would be silently skipped — unlike
        // `evict`, which cancels before removal. Masked today — a pending
        // request implies busy implies Busy — but the order is the invariant,
        // not the masking.
        self.cancel_pending_permissions_with_bridge(session_id, Some(&runtime.bridge))
            .await;
        self.cancel_pending_elicitations_with_bridge(session_id, Some(&runtime.bridge))
            .await;
        // Same flush-before-reseed invariant as `evict`.
        runtime.bridge.flush_journal();
        drop(sessions);
        runtime.shutdown().await;
        true
    }

    /// 启动空闲回收巡检（幂等）：每 REAP_INTERVAL_SECS 秒扫描一次，回收
    /// 「空闲超过 IDLE_EVICT_AFTER_SECS 且无在途 prompt/配置同步且非 active」
    /// 的会话进程。active 判定取 `SessionStore::active_id`——它由 create/
    /// load session 命令维护，是前端当前打开会话的最可靠信号；不过前端也可能
    /// 通过 web_access 等旁路打开同一会话，因此再多兜一层：`get_or_spawn`
    /// 复用时会刷新 last_activity，可见即活跃，双保险下宁可保守。
    /// 回收只是回到 lazy spawn 语义（下次 get_or_spawn 重新起进程并恢复
    /// 会话上下文），代理侧会话状态不受影响。
    ///
    /// 巡检任务持有 pool clone（内部全 Arc，廉价）。pool 是 Tauri managed
    /// state、进程级生命周期，巡检随进程退出自然终止；guard 的 Drop 清理
    /// 仅作为防御（clone 间 Arc 循环意味着它平时不会触发，这不构成泄漏——
    /// 常驻的只有一个每 5 分钟醒一次的轻任务）。
    pub fn start_idle_reaper(&self) {
        let mut slot = self.idle_reaper.lock();
        crate::core::reaper::start_idle_reaper(
            &mut slot,
            self.clone(),
            |pool| async move {
                pool.sample_runtime_resources().await;
                pool.reap_idle_sessions().await;
            },
            "codex_acp",
        );
    }

    /// Samples the resident ACP process trees once per idle-inspection tick
    /// and, when the aggregates changed enough, writes a single summary line
    /// to the local diagnostics log (`resource:acp_sample` in
    /// `~/.pinvou3/logs/codex-acp.log`). Observation only: nothing here feeds
    /// admission, throttling, or reaping, and nothing is uploaded. Only the
    /// directly spawned root PIDs are registered and only aggregate process
    /// count / RSS are recorded — never command lines, environment variables,
    /// working directories, or process names. Sampling runs on a blocking
    /// thread; a failure skips this round only and retries next tick.
    async fn sample_runtime_resources(&self) {
        let roots = {
            let sessions = self.sessions.lock().await;
            sessions
                .values()
                .map(|runtime| RuntimeResourceRoot {
                    pid: runtime.root_pid,
                    role: runtime.resource_role,
                })
                .collect::<Vec<_>>()
        };
        if roots.is_empty() {
            return;
        }
        let ledger = self.resource_ledger.clone();
        let result =
            tauri::async_runtime::spawn_blocking(move || ledger.lock().sample_and_record(&roots))
                .await;
        match result {
            Ok(Some(summary)) => diagnostics::write(
                &diagnostics::operation_id("resources"),
                "resource:acp_sample",
                summary,
            ),
            Ok(None) => {}
            Err(error) => {
                eprintln!("[codex_acp] ACP 资源采样失败（已降级，下轮重试）: {error}")
            }
        }
    }

    /// 单轮空闲回收。busy/configuring 会话（含 turn 等待权限/问询期间）与
    /// active 会话一律保留；回收走 `evict_if_idle`：快照只是候选筛选，真正
    /// 回收前在 sessions 锁内复核仍满足回收条件，快照后到达的 send_message
    /// （busy.swap(true)）不会被误杀。
    async fn reap_idle_sessions(&self) {
        let active_id = self.session_store.active_id();
        let candidates: Vec<String> = {
            let sessions = self.sessions.lock().await;
            sessions
                .iter()
                .filter(|(sid, runtime)| {
                    should_reap_idle(
                        runtime.busy.load(Ordering::Acquire),
                        runtime.configuring.load(Ordering::Acquire),
                        active_id.as_deref() == Some(sid.as_str()),
                        runtime.idle_for(),
                    )
                })
                .map(|(sid, _)| sid.clone())
                .collect()
        };
        for session_id in candidates {
            if self.evict_if_idle(&session_id).await {
                eprintln!(
                    "[pinvou3-app] ACP 会话 {session_id} 空闲超过 {} 秒，回收进程（下次使用时重新拉起）",
                    IDLE_EVICT_AFTER_SECS
                );
            }
        }
    }

    /// 退出收割（lib.rs RunEvent::Exit 调）：不等空闲判定，全量关停。
    /// kill_on_drop 只在 Child drop 时生效，Tauri 退出不保证 drop managed
    /// state，显式 shutdown 兜底防孤儿进程。
    pub async fn shutdown_all(&self) {
        // Signal before taking the lock: an unpublished startup can own it
        // while awaiting an unresponsive peer. Cancelling that future drops
        // its kill_on_drop child and connection shutdown sender first.
        self.shutdown.cancel();
        let runtimes: Vec<Arc<AcpSession>> = {
            let mut sessions = self.sessions.lock().await;
            // The drain empties the pool, so any crash budget or parked restart
            // disclosure keyed by those sessions is stale. Clearing inside the
            // drain's critical section (like `restart_agent_sessions`) denies
            // a concurrent get_or_spawn the interleaving where it wins the
            // lock after the drain, spawns a fresh generation, and has that
            // generation's crash slot or parked disclosure erased by these
            // clears. This matters because shutdown_all is also reached from
            // prepare_app_restart — the settings restart command and the
            // post-update relaunch — where that spawn is reachable.
            self.runtime_crash_budgets.lock().clear();
            self.runtime_restart_disclosures.lock().clear();
            sessions.drain().map(|(_, runtime)| runtime).collect()
        };
        for runtime in runtimes {
            runtime.shutdown().await;
            // Flush any card settlements a racing retirement buffered on this
            // bridge before the drain, so a later drop-flush cannot regress a
            // replacement's journal sequence.
            runtime.bridge.flush_journal();
        }
    }

    pub async fn session_info(&self, session_id: &str) -> Result<CodexAcpSessionInfo> {
        if !self.is_acp(session_id) {
            bail!("当前会话不是 ACP 会话");
        }
        // Resolve (and, when needed, reclaim/rebuild) the runtime BEFORE
        // listing cards: the lists are filtered to the resident generation,
        // and a poll that itself triggers a Dead/Missing reclaim must not
        // attach the just-drained dead generation's cards to the
        // replacement's info (mirrors `apply_config_change`'s list-after-
        // resolve order). The listing helpers never spawn, so this stays a
        // single get_or_spawn.
        let runtime = self.get_or_spawn(session_id).await?;
        let pending_permissions = self.pending_permissions_for(session_id).await;
        let pending_elicitations = self.pending_elicitations_for(session_id).await;
        // provider is already filled from the session record by info(); nothing to add here.
        Ok(runtime.info(&self.agents, pending_permissions, pending_elicitations))
    }

    /// 一次性模型探针：切换/删除 Provider（或恢复官方）后，草稿态会话本不连接
    /// ACP；这里用一个即用即弃的 pinvou 会话真实 spawn 一次，借 session/new 的
    /// 上报拿到新 Provider 的真实模型/配置列表，供前端刷新草稿快照。探针是
    /// 草稿懒加载的唯一例外：拿到结果后立即 evict 进程、删除 store 记录并清掉
    /// 临时工作区目录；即使失败也尽力清理，错误原样透传（前端回退到 reseed
    /// 占位快照）。
    pub async fn probe_agent_model_options(&self, agent: &str) -> Result<CodexAcpSessionInfo> {
        let backend = AgentBackend::parse(Some(agent))?;
        if !backend.is_acp() {
            bail!("Agent 不是 ACP 后端: {agent}");
        }
        // 探针会话 id 必须唯一（同进程可多次探测），且只含合法 session id 字符
        // （execution_workspace 会校验）。
        static PROBE_SEQ: AtomicU64 = AtomicU64::new(0);
        let probe_id = format!(
            "model-probe-{}-{}-{}",
            agent,
            std::process::id(),
            PROBE_SEQ.fetch_add(1, Ordering::Relaxed),
        );
        // 临时工作区：spawn 时自动创建独立目录，不污染真实项目。
        // Round-49 review: the index mutator polls the cross-process section
        // lock and rewrites the whole session-agents.json, so it runs on a
        // blocking worker like the fresh reads.
        let agents = self.agents.clone();
        let probe_owned = probe_id.clone();
        on_blocking(move || {
            agents.set_acp_workspace(
                &probe_owned,
                backend,
                CodexWorkspaceKind::Temporary,
                None,
                Vec::new(),
            )
        })
        .await?;
        let result = self.session_info(&probe_id).await;
        // 无论成败都必须收口，不得留下运行中的探针进程或 store 残留记录；
        // 清理失败只告警，主结果（上报或原始错误）优先透传。
        self.evict(&probe_id).await;
        let agents = self.agents.clone();
        let probe_owned = probe_id.clone();
        if let Err(error) = on_blocking(move || agents.remove(&probe_owned)).await {
            eprintln!("[pinvou3-app] 清理模型探针会话记录失败（{probe_id}）: {error:#}");
        }
        let probe_dir = crate::platform::paths::sessions_root().join(&probe_id);
        let probe_dir_owned = probe_dir.clone();
        // 与上面的 store 记录清理同样收口到 blocking worker：remove_dir_all
        // 同步遍历整棵临时目录，不能占用驱动引擎会话泵的 runtime worker；
        // 清理失败依旧只告警，主结果优先透传。
        if let Err(error) = on_blocking(move || {
            match std::fs::remove_dir_all(&probe_dir_owned) {
                Ok(()) => Ok(()),
                // 探针未走到 spawn（如 CLI 未安装）时目录本就不存在。
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error.into()),
            }
        })
        .await
        {
            eprintln!(
                "[pinvou3-app] 清理模型探针临时目录失败（{}）: {error:#}",
                probe_dir.display()
            );
        }
        result
    }

    pub async fn timeline(&self, session_id: &str) -> Result<Vec<AcpEventEnvelope>> {
        if !self.is_acp(session_id) {
            bail!("当前会话不是 ACP 会话");
        }
        self.flush_session_journal(session_id).await;
        load_timeline(session_id)
    }

    pub(crate) async fn web_timeline_page(
        &self,
        session_id: &str,
        after_seq: u64,
        cursor: Option<u64>,
        limit: usize,
        max_page_bytes: usize,
        max_event_bytes: usize,
    ) -> Result<WebAcpTimelineSlice> {
        if !self.is_acp(session_id) {
            bail!("当前会话不是 ACP 会话");
        }
        self.flush_session_journal(session_id).await;
        load_web_timeline_page(
            session_id,
            after_seq,
            cursor,
            limit,
            max_page_bytes,
            max_event_bytes,
        )
    }

    // Best-effort drain of the session journal's buffer window before
    // reading from disk: outside turn boundaries, up to 64KB of an active
    // turn's chunk events can sit in the BufWriter; without a flush first,
    // reconnect replays / timeline reads would briefly observe a view
    // lagging behind the in-memory projection. Only the bridge (Arc) is
    // cloned under the lock; the flush happens outside it. A session not in
    // the runtime (historical journal only) needs no flush — everything
    // already lives on disk.
    async fn flush_session_journal(&self, session_id: &str) {
        let bridge = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .map(|session| session.bridge.clone());
        if let Some(bridge) = bridge {
            bridge.flush_journal();
        }
    }

    /// Cards of the resident generation only. A dead generation's leftovers
    /// are swept by the Dead arm's drain or a retirement, but between the
    /// handlers' check-then-insert race and the next sweep a stale card can
    /// sit in the map; listing it would make the UI prompt for a runtime that
    /// no longer exists. With no runtime resident every card in the map is a
    /// ghost, so the listing is empty. Does not spawn: pure listing lanes
    /// must keep their no-spawn behavior.
    pub async fn pending_permissions_for(
        &self,
        session_id: &str,
    ) -> Vec<CodexAcpPendingPermission> {
        let resident = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .map(|session| session.lifecycle.generation());
        let Some(generation) = resident else {
            return Vec::new();
        };
        self.pending_permissions
            .lock()
            .await
            .values()
            .filter(|pending| {
                pending.view.session_id == session_id && pending.generation == generation
            })
            .map(|pending| pending.view.clone())
            .collect()
    }

    /// Same resident-generation contract as [`Self::pending_permissions_for`].
    pub async fn pending_elicitations_for(
        &self,
        session_id: &str,
    ) -> Vec<CodexAcpPendingElicitation> {
        let resident = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .map(|session| session.lifecycle.generation());
        let Some(generation) = resident else {
            return Vec::new();
        };
        self.pending_elicitations
            .lock()
            .await
            .values()
            .filter(|pending| {
                pending.view.session_id == session_id && pending.generation == generation
            })
            .map(|pending| pending.view.clone())
            .collect()
    }

    pub async fn respond_permission(
        &self,
        session_id: &str,
        tool_call_id: &str,
        option_id: &str,
    ) -> Result<()> {
        let key = permission_key(session_id, tool_call_id);
        // The helper returns an owned request, so the pending-map lock is
        // necessarily released before this path can acquire `sessions`.
        // Restart takes those locks in the opposite order while clearing old
        // cards; keeping the map guard here would deadlock the whole pool.
        let request =
            take_pending_permission(self.pending_permissions.as_ref(), key, option_id).await?;
        let response = RequestPermissionResponse::new(RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new(option_id.to_string()),
        ));
        request
            .response_tx
            .send(response)
            .map_err(|_| anyhow::anyhow!("Codex ACP 权限请求已关闭"))?;
        if let Some(runtime) = self.sessions.lock().await.get(session_id).cloned() {
            runtime.bridge.emit(
                "permission_resolved",
                json!({
                    "toolCallId": tool_call_id,
                    "optionId": option_id,
                    "outcome": "selected",
                }),
            );
        }
        Ok(())
    }

    pub async fn respond_elicitation(
        &self,
        session_id: &str,
        elicitation_id: &str,
        action: &str,
        content: serde_json::Value,
    ) -> Result<()> {
        let response = match action {
            "accept" => {
                let content =
                    serde_json::from_value::<BTreeMap<String, ElicitationContentValue>>(content)
                        .context("输入答案格式不符合 ACP elicitation schema")?;
                CreateElicitationResponse::new(ElicitationAcceptAction::new().content(content))
            }
            "decline" => CreateElicitationResponse::new(ElicitationAction::Decline),
            "cancel" => CreateElicitationResponse::new(ElicitationAction::Cancel),
            _ => bail!("不支持的输入请求操作: {action}"),
        };
        let key = elicitation_key(session_id, elicitation_id);
        let request = take_pending_elicitation(self.pending_elicitations.as_ref(), &key).await?;
        request
            .response_tx
            .send(response)
            .map_err(|_| anyhow::anyhow!("Codex ACP 输入请求已关闭"))?;
        if let Some(runtime) = self.sessions.lock().await.get(session_id).cloned() {
            runtime.bridge.emit(
                "elicitation_resolved",
                json!({
                    "elicitationId": elicitation_id,
                    "action": action,
                }),
            );
        }
        Ok(())
    }

    async fn cancel_pending_permissions(&self, session_id: &str) {
        let bridge = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .map(|runtime| runtime.bridge.clone());
        self.cancel_pending_permissions_with_bridge(session_id, bridge.as_ref())
            .await;
    }

    async fn cancel_pending_permissions_with_bridge(
        &self,
        session_id: &str,
        bridge: Option<&EventBridge>,
    ) {
        let mut pending = self.pending_permissions.lock().await;
        let keys = pending
            .iter()
            .filter(|(_, request)| request.view.session_id == session_id)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let mut cancelled = Vec::new();
        for key in keys {
            if let Some(request) = pending.remove(&key) {
                stall::mark_activity(&request.activity);
                cancelled.push(request.view.tool_call_id.clone());
                let _ = request.response_tx.send(RequestPermissionResponse::new(
                    RequestPermissionOutcome::Cancelled,
                ));
            }
        }
        drop(pending);
        if let Some(bridge) = bridge {
            for tool_call_id in cancelled {
                bridge.emit(
                    "permission_resolved",
                    json!({
                        "toolCallId": tool_call_id,
                        "outcome": "cancelled",
                    }),
                );
            }
        }
    }

    async fn cancel_pending_elicitations(&self, session_id: &str) {
        let bridge = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .map(|runtime| runtime.bridge.clone());
        self.cancel_pending_elicitations_with_bridge(session_id, bridge.as_ref())
            .await;
    }

    async fn cancel_pending_elicitations_with_bridge(
        &self,
        session_id: &str,
        bridge: Option<&EventBridge>,
    ) {
        let mut pending = self.pending_elicitations.lock().await;
        let keys = pending
            .iter()
            .filter(|(_, request)| request.view.session_id == session_id)
            .map(|(key, _)| key.clone())
            .collect::<Vec<_>>();
        let mut cancelled = Vec::new();
        for key in keys {
            if let Some(request) = pending.remove(&key) {
                stall::mark_activity(&request.activity);
                cancelled.push(request.view.elicitation_id.clone());
                let _ = request
                    .response_tx
                    .send(CreateElicitationResponse::new(ElicitationAction::Cancel));
            }
        }
        drop(pending);
        if let Some(bridge) = bridge {
            for elicitation_id in cancelled {
                bridge.emit(
                    "elicitation_resolved",
                    json!({
                        "elicitationId": elicitation_id,
                        "action": "cancel",
                    }),
                );
            }
        }
    }

    /// Settle both pending-card kinds for `session_id`, emitting the
    /// cancellation events through `bridge` when one is available (an exit
    /// path with the runtime still in scope). Callers without a bridge —
    /// the rebind NoRuntime arm and the Missing arm of `get_or_spawn` —
    /// pass `None`, and so does the spawn-failure Err arm of `get_or_spawn`
    /// as a backstop settle: a bridge may still exist there, but the
    /// settlement is deliberately cancel-only. For all `None` callers the
    /// settlement is then only the cancelled response, not a journal entry.
    async fn cancel_runtime_pending_cards(&self, session_id: &str, bridge: Option<&EventBridge>) {
        self.cancel_pending_permissions_with_bridge(session_id, bridge)
            .await;
        self.cancel_pending_elicitations_with_bridge(session_id, bridge)
            .await;
    }

    async fn get_or_spawn(&self, session_id: &str) -> Result<Arc<AcpSession>> {
        let operation_id = diagnostics::operation_id("session");
        diagnostics::write(
            &operation_id,
            "session:resolve_start",
            format!("session_id={session_id}"),
        );
        let mut restarted_after_stall = false;
        let mut restarted_after_crash = false;
        // Hold the pool-wide sessions lock until replacement insertion
        // completes. A gap during shutdown would let concurrent callers spawn
        // separate children, and the later insert would leak the earlier
        // runtime. Other ACP entrypoints wait during initialize/load/config
        // restoration, but process shutdown cancels admission and startup
        // before its collector waits for this lock.
        let mut sessions = self.shutdown.run(self.sessions.lock()).await?;
        match resolve_runtime(&mut sessions, session_id, |runtime| {
            runtime.lifecycle.is_running() && !runtime.restart_requested.load(Ordering::Acquire)
        }) {
            RuntimeLookup::Reusable(runtime) => {
                if runtime_is_stable(&runtime.lifecycle) {
                    self.runtime_crash_budgets.lock().remove(session_id);
                }
                diagnostics::write(
                    &operation_id,
                    "session:reused",
                    format!(
                        "session_id={session_id} generation={}",
                        runtime.lifecycle.generation()
                    ),
                );
                // Reuse counts as activity. UI polling for a visible session
                // refreshes the idle clock, matching the conservative no-reap policy.
                runtime.note_activity();
                return Ok(runtime);
            }
            RuntimeLookup::Dead(runtime) => {
                let was_running = runtime.lifecycle.is_running();
                // Resolve cards from either the stalled or exited generation
                // before the replacement watchdog observes shared pending maps,
                // and before the transport goes away so Cancelled responses
                // still reach a stalled-but-live agent.
                self.cancel_runtime_pending_cards(session_id, Some(&runtime.bridge))
                    .await;
                if was_running {
                    // Repeated stalls in one window request replacement. The
                    // first stall stays conservative because long work can
                    // look wedged; this branch is a deliberate retirement, so
                    // it never feeds the crash budget and clears what the
                    // session had accumulated. The clear sits after the
                    // settlement await above: that is safe only because the
                    // pool sessions lock is held across this whole arm, so
                    // the lock — not statement order alone — orders the
                    // clears after the take.
                    self.runtime_crash_budgets.lock().remove(session_id);
                    // The replacement may be published by a later call if the
                    // budget throttles this one, so park the disclosure in the
                    // pool instead of relying on the call-local flag.
                    self.runtime_restart_disclosures
                        .lock()
                        .insert(session_id.to_string(), RuntimeRestart::Stall);
                    runtime.shutdown().await;
                    diagnostics::write(
                        &operation_id,
                        "session:restart_after_stall",
                        format!(
                            "session_id={session_id} generation={}",
                            runtime.lifecycle.generation()
                        ),
                    );
                    restarted_after_stall = true;
                } else {
                    if runtime.lifecycle.take_uncounted_crash() {
                        self.runtime_crash_budgets
                            .lock()
                            .entry(session_id.to_string())
                            .or_default()
                            .record_crash_at(Instant::now());
                    }
                    // The child already exited; this only reaps it and
                    // releases the per-generation connection task.
                    runtime.shutdown().await;
                    diagnostics::write(
                        &operation_id,
                        "session:dead_runtime_reclaimed",
                        format!(
                            "session_id={session_id} generation={}",
                            runtime.lifecycle.generation()
                        ),
                    );
                    restarted_after_crash = true;
                    // Parked for the same reason as the stall branch above.
                    self.runtime_restart_disclosures
                        .lock()
                        .insert(session_id.to_string(), RuntimeRestart::Crash);
                }
                // Card settlement and shutdown-side events must be durable
                // before the replacement EventBridge seeds its sequence from
                // the journal.
                runtime.bridge.flush_journal();
            }
            RuntimeLookup::Missing => {
                // No runtime exists for the session, so every pending card
                // belongs to a generation that is gone — typically one that
                // exited before publication and whose handler can still be
                // polled after the exit-path sweep. Settle them so the
                // replacement starts with clean shared maps; with no bridge
                // the settlement is only the cancelled response, not a
                // journal entry.
                self.cancel_runtime_pending_cards(session_id, None).await;
            }
        }

        // 与 spawn_session 一致走 self.backend()，让辅助索引缺失的会话在
        // acp_record 处得到明确报错，而不是误导性的「当前会话不是 ACP 会话」。
        // Readiness is judged before the crash budget: a backend that is not
        // installed must keep surfacing its actionable setup hint instead of
        // a throttle message once its spawn attempts have exhausted the budget.
        let backend = self.backend(session_id);
        let readiness = match backend {
            AgentBackend::CodexAcp => self.ensure_codex_ready().await.map(|_| ()),
            AgentBackend::ClaudeAcp | AgentBackend::KimiAcp => {
                let status = self.status_for_async(backend).await;
                // update_required 仅 Codex 动态门禁会置真；此处的 !installed 一律表示
                // 低于最低兼容版本，按 setup_hint 引导即可。
                if !status.installed {
                    Err(anyhow::anyhow!(
                        "{} ACP 尚未就绪。{}",
                        backend.display_name(),
                        setup_hint_message(status.setup_hint)
                    ))
                } else {
                    Ok(())
                }
            }
            AgentBackend::Deepseek => Err(anyhow::anyhow!("当前会话不是 ACP 会话")),
        };
        if let Err(error) = readiness {
            diagnostics::write(
                &operation_id,
                "session:runtime_failed",
                format!("session_id={session_id} error={error:#}"),
            );
            return Err(error);
        }

        let admission = self
            .runtime_crash_budgets
            .lock()
            .get_mut(session_id)
            .map(|budget| budget.admission_at(Instant::now()));
        if let Some(SpawnAdmission::RetryAfter {
            delay,
            budget_exhausted,
        }) = admission
        {
            let retry_ms = delay.as_millis().max(1);
            let reason = if budget_exhausted {
                "ACP 运行时在短时间窗口内多次退出，已暂停自动重建"
            } else {
                "ACP 运行时刚刚退出，正在退避"
            };
            let retry_hint = if retry_ms >= RETRY_HINT_SECONDS_MIN_MS {
                format!("约 {} 秒", retry_ms.div_ceil(1_000))
            } else {
                format!("{retry_ms} 毫秒")
            };
            diagnostics::write(
                &operation_id,
                "session:spawn_throttled",
                format!(
                    "session_id={session_id} retry_after_ms={retry_ms} budget_exhausted={budget_exhausted}"
                ),
            );
            bail!("{reason}；{retry_hint}后可重试");
        }
        // Resolve the Codex provider key BEFORE spawning so a keychain read
        // failure is reported as itself instead of consuming a crash-budget
        // slot and masquerading as "ACP 运行时在短时间窗口内多次退出". The
        // pool-wide sessions lock is held for the spawn by design; this read
        // therefore still runs under it, which is the disclosed trade-off
        // (see `session_provider_api_key`).
        let codex_provider_key = if backend == AgentBackend::CodexAcp
            && !std::env::var_os("OPENAI_API_KEY").is_some_and(|value| !value.is_empty())
        {
            // Keep the resolution inside shutdown.run so a shutdown/restart
            // cancels this wait (and releases the pool-wide sessions lock)
            // instead of blocking quit behind a parked keychain prompt.
            match self
                .shutdown
                .run(self.session_provider_api_key(session_id))
                .await?
            {
                Ok(key) => key,
                Err(error) => {
                    diagnostics::write(
                        &operation_id,
                        "session:provider_key_failed",
                        format!("session_id={session_id} error={error:#}"),
                    );
                    return Err(error);
                }
            }
        } else {
            None
        };
        diagnostics::write(
            &operation_id,
            "session:spawn_start",
            format!("session_id={session_id}"),
        );
        let generation = self
            .runtime_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let spawned = self
            .shutdown
            .run(self.spawn_session(session_id, &operation_id, generation, codex_provider_key))
            .await?;
        let runtime = match spawned {
            Ok(runtime) => Arc::new(runtime),
            Err(error) => {
                // A failed spawn costs a crash-budget slot too: an adapter that
                // cannot start (broken install, bad env) must back off like one
                // that exits immediately after starting.
                self.runtime_crash_budgets
                    .lock()
                    .entry(session_id.to_string())
                    .or_default()
                    .record_crash_at(Instant::now());
                // The failed generation may have registered pending cards
                // before dying (the `session/load` timeout in particular fires
                // after `initialize`), so settle them here like the
                // exited-before-publish arm instead of letting them linger
                // until the next spawn. This is the bridgeless BACKSTOP: the
                // load-timeout abort settles its own generation's cards
                // through its event bridge inside `spawn_session` (there the
                // doomed bridge is still alive and emits
                // permission_resolved/elicitation_resolved + journal
                // entries); this arm covers the failure paths that reach the
                // Err arm without a journal flush — no bridge, or a bridge
                // whose flush already ran (r12 review honesty note,
                // superseded by the r17 review: a `session/new` timeout on
                // the load-ERROR fallback or the fresh path, and the
                // initialize-timeout arm, used to land here with a live
                // bridge whose buffered events flushed only via Drop — those
                // paths now flush their journal through their own bridge
                // before returning Err (see `spawn_session` /
                // `new_acp_session`). r18 precision note: only the flush
                // half is wired on the `session/new` arms — they do NOT
                // settle pending cards through the live bridge (no
                // permission_resolved/elicitation_resolved round-trips),
                // so a peer that registered cards inside that window still
                // settles via THIS bridgeless arm: maps are cleaned, but no
                // journal entries are written and the card stays visible
                // until the next info refresh. Wiring the settle there is
                // the symmetry follow-up; this arm remains the honest
                // backstop for every path that fails before the
                // EventBridge exists.
                self.cancel_runtime_pending_cards(session_id, None).await;
                diagnostics::write(
                    &operation_id,
                    "session:spawn_failed",
                    format!("session_id={session_id} error={error:#}"),
                );
                return Err(error);
            }
        };
        if !runtime.lifecycle.is_running() {
            if runtime.lifecycle.take_uncounted_crash() {
                self.runtime_crash_budgets
                    .lock()
                    .entry(session_id.to_string())
                    .or_default()
                    .record_crash_at(Instant::now());
            }
            // Same reclamation duties as the Dead arm: the generation died
            // between initialize and publication, so cards it registered
            // during session/load must not linger in the shared maps and its
            // journal events must be durable before the next bridge seeds.
            self.cancel_runtime_pending_cards(session_id, Some(&runtime.bridge))
                .await;
            runtime.bridge.flush_journal();
            diagnostics::write(
                &operation_id,
                "session:exited_before_publish",
                format!("session_id={session_id} generation={generation}"),
            );
            bail!("ACP 运行时初始化后立即退出，请重试");
        }
        sessions.insert(session_id.to_string(), runtime.clone());
        // Consume any disclosure parked by an earlier reclaim invocation:
        // after a throttled crash replacement both call-local flags are
        // false here, and the notice must still fire (round-3 review
        // MAJOR-1). The only insert site into the pool map is the line
        // above, so a parked disclosure can only be consumed here.
        let pending_restart = self.runtime_restart_disclosures.lock().remove(session_id);
        if restarted_after_stall || restarted_after_crash || pending_restart.is_some() {
            // Promise retained history only after a real resume. Without
            // `load_session`, or when loading fails, spawn creates a fresh session.
            // A crash replacement discloses the same way as a stall
            // replacement: the user's agent context was rebuilt either way.
            let kind = if runtime.resumed_session {
                "agent_session_restarted"
            } else {
                "agent_session_restarted_fresh"
            };
            runtime
                .bridge
                .emit("runtime_notice", json!({ "kind": kind }));
        }
        diagnostics::write(
            &operation_id,
            "session:ready",
            format!("session_id={session_id} generation={generation}"),
        );
        Ok(runtime)
    }

    async fn spawn_session(
        &self,
        pinvou_session_id: &str,
        operation_id: &str,
        generation: u64,
        codex_provider_key: Option<String>,
    ) -> Result<AcpSession> {
        let backend = self.backend(pinvou_session_id);
        let (mut command, adapter, package_name, package_version) = match backend {
            AgentBackend::CodexAcp => {
                let adapter = self.resolve_adapter().context("Codex ACP 尚未安装")?;
                let mut command = self.adapter_command(&adapter)?;
                self.configure_codex_path(&mut command)?;
                self.configure_codex_provider_env(
                    &mut command,
                    pinvou_session_id,
                    codex_provider_key,
                )?;
                (
                    command,
                    adapter,
                    CODEX_ACP_PACKAGE,
                    CODEX_ACP_ADAPTER_VERSION,
                )
            }
            AgentBackend::ClaudeAcp => {
                let adapter = self
                    .resolve_claude_adapter()
                    .context("Claude ACP Bridge 尚未安装")?;
                let mut command = self.adapter_command(&adapter)?;
                self.configure_claude_executable(&mut command, Some(&adapter))?;
                (command, adapter, CLAUDE_ACP_PACKAGE, CLAUDE_ACP_VERSION)
            }
            AgentBackend::KimiAcp => {
                let executable = resolve_kimi_path()
                    .context("未检测到 Kimi Code CLI；请先安装 Kimi，并确保 kimi 在 PATH 中")?;
                let mut command = crate::platform::process::external_tokio_command(&executable);
                command.arg("acp");
                (command, executable, KIMI_ACP_PACKAGE, "native")
            }
            AgentBackend::Deepseek => bail!("当前会话不是 ACP 会话"),
        };
        let workspace = self.execution_workspace(pinvou_session_id)?;
        if self.agents.get(pinvou_session_id).workspace_kind == CodexWorkspaceKind::Temporary {
            tokio::fs::create_dir_all(&workspace).await?;
        }

        command
            .current_dir(&workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .with_context(|| format!("启动 {} 失败", backend.display_name()))?;
        let stdin = child.stdin.take().context("ACP stdin 不可用")?;
        let stdout = child.stdout.take().context("ACP stdout 不可用")?;
        let event_bridge = EventBridge::new(self.app.clone(), pinvou_session_id.to_string());
        let lifecycle = Arc::new(RuntimeLifecycle::new(generation));
        let stderr_tail = Arc::new(parking_lot::Mutex::new(VecDeque::<String>::new()));
        if let Some(stderr) = child.stderr.take() {
            let sid = pinvou_session_id.to_string();
            let operation_id = operation_id.to_string();
            let stderr_tail = stderr_tail.clone();
            let agent_id = backend.agent_id().unwrap_or("acp");
            let notice_bridge = event_bridge.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                let mut last_notice: Option<Instant> = None;
                let mut last_notice_line: Option<String> = None;
                while let Ok(Some(line)) = lines.next_line().await {
                    {
                        let mut tail = stderr_tail.lock();
                        if tail.len() >= 40 {
                            tail.pop_front();
                        }
                        tail.push_back(line.chars().take(2_000).collect());
                    }
                    diagnostics::write(
                        &operation_id,
                        "session:bridge_stderr",
                        format!("agent={agent_id} session_id={sid} stderr={line}"),
                    );
                    // Adapters report actionable failures such as "cancel floor ...
                    // wedged" only on stderr. Logging alone leaves the user guessing,
                    // so `stall.rs` owns the tested phrase/throttle/deduplication gate.
                    let now = Instant::now();
                    let detail = line
                        .chars()
                        .take(stall::STDERR_NOTICE_MAX_CHARS)
                        .collect::<String>();
                    if stall::stderr_notice_due(
                        now,
                        last_notice,
                        last_notice_line.as_deref(),
                        &line,
                        &detail,
                    ) {
                        last_notice = Some(now);
                        last_notice_line = Some(detail.clone());
                        notice_bridge.emit(
                            "runtime_notice",
                            json!({
                                "kind": "agent_stderr",
                                "agent": agent_id,
                                "detail": detail,
                            }),
                        );
                    }
                }
            });
        }

        let replay_suppressed = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = oneshot::channel();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let bridge_for_notification = event_bridge.clone();
        let bridge_for_permission = event_bridge.clone();
        let bridge_for_elicitation = event_bridge.clone();
        let replay_for_notification = replay_suppressed.clone();
        let pending_for_permission = self.pending_permissions.clone();
        let pending_for_elicitation = self.pending_elicitations.clone();
        let pinvou_id_for_permission = pinvou_session_id.to_string();
        let pinvou_id_for_elicitation = pinvou_session_id.to_string();
        let generation_for_handlers = lifecycle.generation();
        let lifecycle_for_permission = lifecycle.clone();
        let lifecycle_for_elicitation = lifecycle.clone();
        // The connection task is the one place that observes the transport
        // ending. It stamps the lifecycle so the next `get_or_spawn` can tell
        // an unexpected exit (crash-budget slot) from an expected shutdown.
        let lifecycle_for_connection = lifecycle.clone();
        let operation_id_for_connection = operation_id.to_string();
        let pinvou_id_for_connection = pinvou_session_id.to_string();

        tokio::spawn(async move {
            let transport = ByteStreams::new(stdin.compat_write(), stdout.compat());
            let mut ready_tx = Some(ready_tx);
            let mut shutdown_rx = Some(shutdown_rx);
            let result = Client
                .builder()
                .on_receive_notification(
                    async move |notification: SessionNotification, _cx| {
                        if !replay_for_notification.load(Ordering::Acquire) {
                            bridge_for_notification.handle(notification);
                        }
                        Ok(())
                    },
                    agent_client_protocol::on_receive_notification!(),
                )
                .on_receive_request(
                    async move |request: RequestPermissionRequest, responder, _cx| {
                        // A dead generation's handler can still be polled
                        // after the exit-path cancel sweeps have run; deny
                        // the frame instead of inserting a card no live
                        // runtime will ever settle.
                        if !lifecycle_for_permission.is_running() {
                            return responder.respond(RequestPermissionResponse::new(
                                RequestPermissionOutcome::Cancelled,
                            ));
                        }
                        let tool_call_id = request.tool_call.tool_call_id.to_string();
                        let key = permission_key(&pinvou_id_for_permission, &tool_call_id);
                        let option_ids = request
                            .options
                            .iter()
                            .map(|option| option.option_id.to_string())
                            .collect::<Vec<_>>();
                        let request_value =
                            serde_json::to_value(&request).unwrap_or(serde_json::Value::Null);
                        let view = CodexAcpPendingPermission {
                            session_id: pinvou_id_for_permission.clone(),
                            tool_call_id: tool_call_id.clone(),
                            request: request_value.clone(),
                        };
                        let (response_tx, response_rx) = oneshot::channel();
                        pending_for_permission.lock().await.insert(
                            key.clone(),
                            PendingPermission {
                                view,
                                option_ids,
                                activity: bridge_for_permission.activity(),
                                generation: generation_for_handlers,
                                response_tx,
                            },
                        );
                        bridge_for_permission.emit(
                            "permission_requested",
                            json!({
                                "toolCallId": tool_call_id,
                                "request": request_value,
                            }),
                        );
                        // A permission request is agent activity and resets the silence window.
                        bridge_for_permission.note_agent_activity();
                        let response = response_rx.await.unwrap_or_else(|_| {
                            RequestPermissionResponse::new(RequestPermissionOutcome::Cancelled)
                        });
                        pending_for_permission.lock().await.remove(&key);
                        // Exclude the entire human think-time interval from
                        // the stall clock. Without this reset, answering an
                        // old card can immediately cancel healthy follow-up
                        // work using the time spent waiting for the user.
                        bridge_for_permission.note_agent_activity();
                        responder.respond(response)
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: CreateElicitationRequest, responder, _cx| {
                        if !lifecycle_for_elicitation.is_running() {
                            return responder.respond(CreateElicitationResponse::new(
                                ElicitationAction::Cancel,
                            ));
                        }
                        let request_value =
                            serde_json::to_value(&request).unwrap_or(serde_json::Value::Null);
                        let elicitation_id = elicitation_id_for(&request_value);
                        let key = elicitation_key(&pinvou_id_for_elicitation, &elicitation_id);
                        let cancellation = responder.cancellation();
                        let view = CodexAcpPendingElicitation {
                            session_id: pinvou_id_for_elicitation.clone(),
                            elicitation_id: elicitation_id.clone(),
                            request: request_value.clone(),
                        };
                        let (response_tx, response_rx) = oneshot::channel();
                        pending_for_elicitation.lock().await.insert(
                            key.clone(),
                            PendingElicitation {
                                view,
                                activity: bridge_for_elicitation.activity(),
                                generation: generation_for_handlers,
                                response_tx,
                            },
                        );
                        bridge_for_elicitation.emit(
                            "elicitation_requested",
                            json!({
                                "elicitationId": elicitation_id,
                                "request": request_value,
                            }),
                        );
                        bridge_for_elicitation.note_agent_activity();
                        let (response, cancelled_by_agent) = tokio::select! {
                            response = response_rx => (
                                response.unwrap_or_else(|_| {
                                    CreateElicitationResponse::new(ElicitationAction::Cancel)
                                }),
                                false,
                            ),
                            _ = cancellation.cancelled() => (
                                CreateElicitationResponse::new(ElicitationAction::Cancel),
                                true,
                            ),
                        };
                        pending_for_elicitation.lock().await.remove(&key);
                        bridge_for_elicitation.note_agent_activity();
                        if cancelled_by_agent {
                            bridge_for_elicitation.emit(
                                "elicitation_resolved",
                                json!({
                                    "elicitationId": elicitation_id,
                                    "action": "cancel",
                                    "reason": "agent_cancelled",
                                }),
                            );
                        }
                        responder.respond(response)
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_with(transport, async move |connection: ConnectionTo<Agent>| {
                    let client_capabilities = codex_client_capabilities();
                    let initialized = connection
                        .send_request(
                            InitializeRequest::new(ProtocolVersion::LATEST)
                                .client_capabilities(client_capabilities)
                                .client_info(Implementation::new(
                                    "pinvou3",
                                    env!("CARGO_PKG_VERSION"),
                                )),
                        )
                        .block_task()
                        .await;
                    if let Some(tx) = ready_tx.take() {
                        let _ = tx.send(initialized.map(|response| (connection.clone(), response)));
                    }
                    if let Some(rx) = shutdown_rx.take() {
                        // `connect_with` runs until this closure returns; a
                        // clean transport EOF (the child exited) does not end
                        // it on its own and is not an error in this mode
                        // (agent-client-protocol `connect_with` contract). Wait
                        // for either our shutdown or the incoming close, so a
                        // crashed child releases this task and the lifecycle
                        // stamp below records the generation as dead instead
                        // of leaving it "running" in the pool forever.
                        tokio::select! {
                            _ = rx => {}
                            () = connection.incoming_closed() => {}
                        }
                    }
                    Ok(())
                })
                .await;
            let unexpected = lifecycle_for_connection.mark_connection_closed();
            diagnostics::write(
                &operation_id_for_connection,
                "session:connection_closed",
                format!(
                    "session_id={pinvou_id_for_connection} generation={} unexpected={unexpected} result={}",
                    lifecycle_for_connection.generation(),
                    if result.is_ok() { "ok" } else { "error" }
                ),
            );
            if let Err(error) = result {
                eprintln!("[pinvou3-app] ACP 协议连接结束: {error}");
            }
        });

        let ready_result: Result<_> = async {
            let received = tokio::time::timeout(Duration::from_secs(30), ready_rx)
                .await
                .with_context(|| format!("{} ACP initialize 超时", backend.display_name()))?;
            let initialized = received.context("ACP initialize 通道中断")?;
            initialized.context("ACP initialize 失败")
        }
        .await;
        let (connection, initialized) = match ready_result {
            Ok(initialized) => initialized,
            Err(error) => {
                // Give the process and stderr reader a brief chance to publish the real failure.
                tokio::time::sleep(Duration::from_millis(100)).await;
                let exit_status = child
                    .try_wait()
                    .map(|status| {
                        status
                            .map(|value| value.to_string())
                            .unwrap_or_else(|| "running".to_string())
                    })
                    .unwrap_or_else(|wait_error| format!("unknown ({wait_error})"));
                let stderr = stderr_tail
                    .lock()
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" | ");
                diagnostics::write(
                    operation_id,
                    "session:initialize_failed",
                    format!(
                        "session_id={pinvou_session_id} exit_status={exit_status} stderr={stderr} error={error:#}"
                    ),
                );
                // A request handler is live from connect, so a
                // protocol-unusual agent can register a card in the
                // pre-initialize window; settle it through this
                // generation's bridge like the load-timeout arm so it
                // neither lingers nor loses its journal entry, and flush
                // before the bridge is superseded (r17 review: this arm
                // previously returned bridgelessly and the buffered
                // events raced the next spawn's journal seeding via the
                // last-clone Drop flush).
                self.cancel_runtime_pending_cards(pinvou_session_id, Some(&event_bridge))
                    .await;
                event_bridge.flush_journal();
                return Err(error);
            }
        };

        let saved = self.agents.get(pinvou_session_id);
        let desired_config_values = if saved.acp_session_id.is_some() {
            saved_config_values(&saved)
        } else {
            // Round-40 review: fresh read. The CLI's `code` family rewrites
            // the defaults store from a second process; a boot-era memory
            // answer spawned new sessions with a stale default mode after
            // exactly the second-writer write this store's section lock was
            // built for. (`get_after_reload` needs no cross-process lock —
            // the writers persist by atomic rename.)
            self.config_defaults.get_after_reload(backend)
        };
        // Record whether spawn resumed or created the session so restart recovery
        // can report whether history survived. Missing or failed load creates fresh.
        let (acp_session_id, mut mode_state, mut config_options, resumed_session) = if initialized
            .agent_capabilities
            .load_session
        {
            if let Some(saved_id) = saved.acp_session_id.clone() {
                replay_suppressed.store(true, Ordering::Release);
                let loaded = match tokio::time::timeout(
                    ACP_SESSION_LOAD_TIMEOUT,
                    connection
                        .send_request(LoadSessionRequest::new(saved_id.clone(), workspace.clone()))
                        .block_task(),
                )
                .await
                {
                    Ok(loaded) => loaded,
                    Err(_) => {
                        let error = anyhow::anyhow!(
                            "{} ACP session/load 超时（{} 秒无响应）",
                            backend.display_name(),
                            ACP_SESSION_LOAD_TIMEOUT.as_secs()
                        );
                        eprintln!(
                            "[pinvou3-app] {} ACP 恢复会话超时，中止会话重建: {error}",
                            backend.display_name()
                        );
                        diagnostics::write(
                            operation_id,
                            "session:load_timeout",
                            format!(
                                "session_id={pinvou_session_id} saved_acp_session_id={saved_id} timeout_secs={} error={error:#}",
                                ACP_SESSION_LOAD_TIMEOUT.as_secs()
                            ),
                        );
                        replay_suppressed.store(false, Ordering::Release);
                        // The doomed generation's request handlers were live
                        // from `initialize`, so cards registered during the
                        // load window must settle THROUGH this generation's
                        // event bridge: the get_or_spawn Err arm can only
                        // settle bridgelessly (no event reaches the
                        // frontend, no journal entry) once the runtime here
                        // is dropped (r5 review; same class the module's
                        // own review #463 fixed for the rebind paths).
                        self.cancel_runtime_pending_cards(pinvou_session_id, Some(&event_bridge))
                            .await;
                        // Same durability invariant as the Dead arm above:
                        // settlement must be flushed before this bridge can
                        // be superseded — permission_resolved and
                        // elicitation_resolved are not in the synchronous
                        // flush set, so without this the cancel entries sat
                        // in the buffered writer and the next spawn's
                        // journal seeding was not ordered against them
                        // (r6 review).
                        event_bridge.flush_journal();
                        return Err(error);
                    }
                };
                replay_suppressed.store(false, Ordering::Release);
                match loaded {
                    Ok(response) => (
                        saved_id,
                        response.modes,
                        response.config_options.unwrap_or_default(),
                        true,
                    ),
                    Err(error) => {
                        eprintln!(
                            "[pinvou3-app] {} ACP 恢复会话失败，改建新会话: {error}",
                            backend.display_name()
                        );
                        let (id, modes, options) =
                            new_acp_session(&connection, &workspace, backend, &event_bridge)
                                .await?;
                        (id, modes, options, false)
                    }
                }
            } else {
                let (id, modes, options) =
                    new_acp_session(&connection, &workspace, backend, &event_bridge).await?;
                (id, modes, options, false)
            }
        } else {
            let (id, modes, options) =
                new_acp_session(&connection, &workspace, backend, &event_bridge).await?;
            (id, modes, options, false)
        };
        let restore_failed = restore_config_values(
            &connection,
            &acp_session_id,
            &mut mode_state,
            &mut config_options,
            &desired_config_values,
            backend,
        )
        .await;
        // 超时保全（review P2）：未知态失败的选择以保存值为准——否则一次
        // 30s 超时就让对端陈旧值经 set_acp_session 覆盖用户保存的
        // model/mode/config，下一次 spawn 还会把陈旧值当 desired（等值跳过
        // 使真选择永不再试）。model 的观测值同样不回写（None 保住记录里的
        // 保存值不被陈旧观测覆盖）。
        let observed_values = config_values_from_options(&config_options, &mode_state);
        let config_values =
            keep_desired_for_failed(&observed_values, &desired_config_values, &restore_failed);
        let current_model_id = if restore_failed.contains("model") {
            None
        } else {
            current_config_value(&config_options, "model")
        };
        let models = codex_models(&config_options);
        let prompt_capabilities = initialized.agent_capabilities.prompt_capabilities.clone();
        // Round-49 review: the index mutator polls the cross-process section
        // lock and rewrites the whole session-agents.json — blocking worker,
        // matching the provider reads on this spawn path.
        let agents = self.agents.clone();
        let pinvou_session_owned = pinvou_session_id.to_string();
        let acp_session_owned = acp_session_id.clone();
        let current_model_owned = current_model_id.clone();
        on_blocking(move || {
            agents.set_acp_session(
                &pinvou_session_owned,
                acp_session_owned,
                current_model_owned,
                config_values,
            )
        })
        .await?;
        // Round-41 minor 2: `saved` was captured before the multi-second
        // handshake — an align kernel committing mid-spawn would be silently
        // reverted by the full rewrite below (the over-grant direction).
        // Re-read the keychain immediately before persisting (round-48
        // minor 2: this is the in-memory RwLock read, not the cross-process
        // section lock — the persist below remains an unlocked writer per
        // the events.rs six-writer disclosure); a missing record falls back
        // to fresh-spawn defaults.
        let fresh_keychain = self.agents.session_workspace_keychain(pinvou_session_id);
        persist_acp_state(
            pinvou_session_id,
            json!({
                "adapter": {
                    "agentId": backend.agent_id(),
                    "package": package_name,
                    "version": package_version,
                    "path": adapter,
                },
                "agent": &initialized.agent_info,
                "capabilities": &initialized.agent_capabilities,
                "session": {
                    "session_id": &acp_session_id,
                    "current_model_id": &current_model_id,
                    "models": &models,
                    "modes": &mode_state,
                    "config_options": &config_options,
                },
                "workspace": {
                    "kind": saved.workspace_kind,
                    "path": &workspace,
                    // The durable roots snapshot (review #484 round-11 M8):
                    // acp-state.json is the only per-session ACP artifact that
                    // survives a session-agents.json loss, so the recovery
                    // path below reads the keychain back from here instead of
                    // hardcoding single-root semantics.
                    //
                    // Round-38 A1: the align-granted ancestor provenance rides
                    // the SAME full rewrite (the in-scope index record `saved`
                    // carries the field) — the convergence patch alone left a
                    // respawn-sized hole: any restart rewrote the file without
                    // the field, and a later index loss then revoked every
                    // grant in exactly the recovery window. The plain
                    // `set_session_workspace_roots` setter still resets
                    // provenance (SF6) — only align grants it, so only align's
                    // writers need to carry it (spawn here, convergence patch
                    // in the store, and the rebind translate resets it too).
                    // Round-41 minor 2: the fresh pre-persist re-read feeds
                    // both fields (see the `fresh_keychain` binding above).
                    "roots": fresh_keychain
                        .clone()
                        .0,
                    "explicit_ancestor_roots": fresh_keychain.1,
                },
                "lastStatus": "ready",
            }),
        )?;
        event_bridge.emit(
            "runtime_ready",
            json!({
                "agent": initialized.agent_info,
                "capabilities": initialized.agent_capabilities,
            }),
        );

        let activity = event_bridge.activity();
        let pending_permissions = self.pending_permissions.clone();
        let pending_elicitations = self.pending_elicitations.clone();
        // Stable ownership anchor for the resource ledger: only this directly
        // spawned PID is registered; the sampler never records process details.
        let root_pid = child.id().context("ACP 子进程启动后未返回进程标识")?;
        let resource_role = backend.agent_id().unwrap_or("acp");
        Ok(AcpSession {
            connection,
            kimi_session_id: (backend == AgentBackend::KimiAcp).then(|| acp_session_id.clone()),
            acp_session_id,
            bridge: event_bridge,
            activity,
            pending_permissions,
            pending_elicitations,
            stall_settles: parking_lot::Mutex::new(stall::StallSettleTracker::new()),
            restart_requested: AtomicBool::new(false),
            resumed_session,
            cancel_settle_turns: parking_lot::Mutex::new(HashSet::new()),
            busy: AtomicBool::new(false),
            configuring: AtomicBool::new(false),
            prompt_pending: AtomicUsize::new(0),
            models,
            current_model: parking_lot::RwLock::new(current_model_id),
            modes: parking_lot::RwLock::new(mode_state),
            config_options: parking_lot::RwLock::new(config_options),
            prompt_capabilities,
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
            child: Mutex::new(child),
            root_pid,
            resource_role,
            lifecycle,
            last_activity: parking_lot::Mutex::new(Instant::now()),
        })
    }

    fn resolve_adapter(&self) -> Option<PathBuf> {
        resolve_adapter_from(self.bundled_adapter.as_deref())
    }

    fn resolve_claude_adapter(&self) -> Option<PathBuf> {
        resolve_claude_adapter_from(self.bundled_claude_adapter.as_deref())
    }

    fn resolve_node(&self, adapter: &Path) -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("PINVOU3_ACP_NODE_PATH")
            .or_else(|| std::env::var_os("PINVOU3_CODEX_NODE_PATH"))
            .map(PathBuf::from)
        {
            if path.is_file() {
                return Some(path);
            }
        }
        if let Some(path) = self.bundled_node.as_ref().filter(|path| path.is_file()) {
            return Some(path.clone());
        }
        if platform::adapter_needs_node(adapter) {
            return find_in_path(platform::node_executable_name());
        }
        None
    }

    fn resolve_codex(&self) -> Option<ResolvedCodex> {
        self.runtime_probe.read().codex.clone()
    }

    fn adapter_command(&self, adapter: &Path) -> Result<Command> {
        platform::adapter_command(adapter, self.resolve_node(adapter).as_deref())
    }

    fn configure_codex_path(&self, command: &mut Command) -> Result<()> {
        let codex = self
            .resolve_codex()
            .context("未检测到可用 Codex；请通过官方方式安装或升级 Codex")?;
        command.env(
            "CODEX_PATH",
            crate::platform::os::external_application_path(&codex.path),
        );
        Ok(())
    }

    /// Codex 的 Provider key 注入：config.toml 只支持 env_key 引用，实际 key 在
    /// spawn 时注入子进程 env。进程 env 已设置时优先（用户显式配置），不覆盖。
    fn configure_codex_provider_env(
        &self,
        command: &mut Command,
        pinvou_session_id: &str,
        provider_key: Option<String>,
    ) -> Result<()> {
        let Some(key) = provider_key else {
            return Ok(());
        };
        command.env("OPENAI_API_KEY", key);
        eprintln!("[pinvou3-app] injected OPENAI_API_KEY for codex session {pinvou_session_id}");
        Ok(())
    }

    fn configure_claude_executable(
        &self,
        command: &mut Command,
        adapter: Option<&Path>,
    ) -> Result<()> {
        let claude = resolve_claude_cli(adapter)
            .context("未检测到 Claude Code CLI；请先安装 Claude Code，并确保 claude 在 PATH 中")?;
        command.env(
            "CLAUDE_CODE_EXECUTABLE",
            crate::platform::os::external_application_path(&claude),
        );
        Ok(())
    }
}

async fn new_acp_session(
    connection: &ConnectionTo<Agent>,
    workspace: &Path,
    backend: AgentBackend,
    event_bridge: &EventBridge,
) -> Result<(String, Option<SessionModeState>, Vec<SessionConfigOption>)> {
    // Bounded like session/load (see ACP_SESSION_NEW_TIMEOUT): every caller
    // runs inside the cold spawn while the pool-wide `sessions` lock is held,
    // so an unbounded request on a wedged peer would block every ACP session
    // entrypoint indefinitely.
    let outcome = match tokio::time::timeout(
        ACP_SESSION_NEW_TIMEOUT,
        connection
            .send_request(NewSessionRequest::new(workspace))
            .block_task(),
    )
    .await
    {
        Err(_) => Err(anyhow::anyhow!(
            "{} ACP session/new 超时（{} 秒无响应）",
            backend.display_name(),
            ACP_SESSION_NEW_TIMEOUT.as_secs()
        )),
        Ok(response) => response
            .map(|response| {
                (
                    response.session_id.to_string(),
                    response.modes,
                    response.config_options.unwrap_or_default(),
                )
            })
            .with_context(|| format!("{} ACP session/new 失败", backend.display_name())),
    };
    if outcome.is_err() {
        // A failed bounded spawn supersedes this generation's bridge moments
        // later; flush its buffered journal entries (runtime notices from
        // the stderr task, notification-derived events) deterministically
        // so the next spawn's bridge seeds after them instead of racing the
        // last-clone Drop flush — the same durability invariant the
        // load-timeout arm enforces explicitly (r17 review; the fresh and
        // load-error-fallback paths previously propagated bridgelessly).
        event_bridge.flush_journal();
    }
    Ok(outcome?)
}

fn config_option_supports(
    options: &[SessionConfigOption],
    config_id: &str,
    value_id: &str,
) -> bool {
    options.iter().any(|option| {
        option.id.to_string() == config_id
            && match &option.kind {
                SessionConfigKind::Select(select) => match &select.options {
                    SessionConfigSelectOptions::Ungrouped(options) => options
                        .iter()
                        .any(|candidate| candidate.value.to_string() == value_id),
                    SessionConfigSelectOptions::Grouped(groups) => groups.iter().any(|group| {
                        group
                            .options
                            .iter()
                            .any(|candidate| candidate.value.to_string() == value_id)
                    }),
                    _ => false,
                },
                _ => false,
            }
    })
}

async fn apply_config_option(
    connection: &ConnectionTo<Agent>,
    acp_session_id: &str,
    options: &mut Vec<SessionConfigOption>,
    config_id: &str,
    value_id: &str,
) -> Result<()> {
    if !config_option_supports(options, config_id, value_id) {
        bail!("ACP 配置项或取值不存在: {config_id}={value_id}");
    }
    // Bounded (see ACP_CONFIG_REQUEST_TIMEOUT): restore_config_values runs
    // these inside the spawn's pool-lock window, and the live path hangs on
    // the same wedged peer.
    let response = tokio::time::timeout(
        ACP_CONFIG_REQUEST_TIMEOUT,
        connection
            .send_request(SetSessionConfigOptionRequest::new(
                acp_session_id.to_string(),
                config_id.to_string(),
                value_id,
            ))
            .block_task(),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "ACP session/set_config_option 超时（{} 秒无响应）",
            ACP_CONFIG_REQUEST_TIMEOUT.as_secs()
        )
    })?
    .context("ACP session/set_config_option 失败")?;
    // ACP 规定响应包含完整的最新配置集。配置项之间可能联动，必须以 Agent
    // 返回值整体替换，不能只在本地手工修改当前字段。
    *options = response.config_options;
    Ok(())
}

/// Shared implementation of `session/set_mode`, used by both `AcpSession::set_mode` and the
/// legacy branch of `apply_saved_mode`. It first confirms the mode exists in available_modes, sends
/// SetSessionModeRequest, and writes current_mode_id back on success. The two callers keep mode state in
/// different containers (AcpSession's RwLock vs. a local Option during spawn), accessed through the
/// `mode_available` / `write_current_mode` accessors that each hold their own lock or borrow, keeping
/// scopes short and never holding them across a network await.
async fn set_session_mode(
    connection: &ConnectionTo<Agent>,
    acp_session_id: &str,
    mode_id: &str,
    mode_available: impl FnOnce() -> bool,
    write_current_mode: impl FnOnce(String),
) -> Result<()> {
    if !mode_available() {
        bail!("ACP Agent 未上报会话模式: {mode_id}");
    }
    // Bounded (see ACP_CONFIG_REQUEST_TIMEOUT): the spawn path reaches this
    // through apply_saved_mode inside the pool-lock window, and the live
    // path hangs on the same wedged peer.
    tokio::time::timeout(
        ACP_CONFIG_REQUEST_TIMEOUT,
        connection
            .send_request(SetSessionModeRequest::new(
                acp_session_id.to_string(),
                mode_id.to_string(),
            ))
            .block_task(),
    )
    .await
    .map_err(|_| {
        anyhow::anyhow!(
            "ACP session/set_mode 超时（{} 秒无响应）",
            ACP_CONFIG_REQUEST_TIMEOUT.as_secs()
        )
    })?
    .context("ACP session/set_mode 失败")?;
    write_current_mode(mode_id.to_string());
    Ok(())
}

/// Restores the saved mode (legacy path: the Agent does not expose mode as a config option).
/// The caller (restore_config_values) has already pre-checked with has_config_mode, so the config option
/// branch is unreachable and not handled here.
async fn apply_saved_mode(
    connection: &ConnectionTo<Agent>,
    acp_session_id: &str,
    modes: &mut Option<SessionModeState>,
    mode_id: &str,
) -> Result<()> {
    // Read availability into a local value first: this avoids the “shared borrow (check) + mutable borrow (write-back)”
    // closures being alive at the same time. The check runs in this body before the request, with the same semantics as reading inside a closure.
    let mode_available = modes.as_ref().is_some_and(|state| {
        state
            .available_modes
            .iter()
            .any(|mode| mode.id.to_string() == mode_id)
    });
    set_session_mode(
        connection,
        acp_session_id,
        mode_id,
        || mode_available,
        |current| {
            if let Some(state) = modes.as_mut() {
                state.current_mode_id = current.into();
            }
        },
    )
    .await
}

/// 恢复保存的选择，返回**未知态失败**的配置 id 集（review P2，超时保全）：
/// 配置/模式请求超时（或其它错误）时对端的实际状态未知——调用方不得把
/// 对端的陈旧值当作已恢复事实覆盖保存选择。「不再支持」的主动丢弃不算
/// 失败（有意的值退役，6364-6371 的口径）。
async fn restore_config_values(
    connection: &ConnectionTo<Agent>,
    acp_session_id: &str,
    modes: &mut Option<SessionModeState>,
    config_options: &mut Vec<SessionConfigOption>,
    values: &HashMap<String, String>,
    backend: AgentBackend,
) -> HashSet<String> {
    let mut desired = values.iter().collect::<Vec<_>>();
    desired.sort_by(|(left, _), (right, _)| {
        let priority = |config_id: &str| match config_id {
            "model" => 0,
            "mode" => 1,
            _ => 2,
        };
        priority(left)
            .cmp(&priority(right))
            .then_with(|| left.cmp(right))
    });
    let mut failed = HashSet::new();

    // 某些 Agent 会根据 model/mode 改变后续可选项。最多多跑两轮，让 Agent
    // 返回的完整配置集稳定下来，同时避免互斥配置导致无限来回设置。
    for _ in 0..3 {
        let mut progress = false;
        for (config_id, value_id) in &desired {
            if failed.contains(config_id.as_str())
                || current_config_value(config_options, config_id) == Some((*value_id).clone())
            {
                continue;
            }
            if !config_option_supports(config_options, config_id, value_id) {
                continue;
            }
            match apply_config_option(
                connection,
                acp_session_id,
                config_options,
                config_id,
                value_id,
            )
            .await
            {
                Ok(()) => progress = true,
                Err(error) => {
                    failed.insert((*config_id).clone());
                    eprintln!(
                        "[pinvou3-app] skipped {} saved ACP config {}={}: {error:#}",
                        backend.display_name(),
                        config_id,
                        value_id
                    );
                }
            }
        }
        if !progress {
            break;
        }
    }

    if let Some(mode_id) = values.get("mode") {
        let has_config_mode = config_options
            .iter()
            .any(|option| option.id.to_string() == "mode");
        if !has_config_mode
            && modes
                .as_ref()
                .is_some_and(|state| state.current_mode_id.to_string() != mode_id.as_str())
        {
            if let Err(error) = apply_saved_mode(connection, acp_session_id, modes, mode_id).await {
                // 超时/失败 ⇒ 模式的对端实际状态未知——与配置超时同入
                // failed 集（review P2）；先前的实现只记日志，调用方随后
                // 用陈旧的 mode_state 覆盖了保存选择。
                failed.insert("mode".to_string());
                eprintln!(
                    "[pinvou3-app] skipped {} saved ACP mode {}: {error:#}",
                    backend.display_name(),
                    mode_id
                );
            }
        }
    }

    for (config_id, value_id) in desired {
        if config_id == "mode"
            && !config_options
                .iter()
                .any(|option| option.id.to_string() == "mode")
        {
            continue;
        }
        if current_config_value(config_options, config_id) != Some(value_id.clone()) {
            eprintln!(
                "[pinvou3-app] {} ACP no longer supports saved config {}={}",
                backend.display_name(),
                config_id,
                value_id
            );
        }
    }
    failed
}

/// 超时保全（review P2）：对未知态失败的配置 id，用保存的选择覆盖对端
/// 观察值——陈旧的 observed 值不得进入落盘的 config_values。纯函数便于
/// 单测（failed 保 desired，成功者取 observed）。
fn keep_desired_for_failed(
    observed: &HashMap<String, String>,
    desired: &HashMap<String, String>,
    failed: &HashSet<String>,
) -> HashMap<String, String> {
    let mut merged = observed.clone();
    for (id, value) in desired {
        if failed.contains(id) {
            merged.insert(id.clone(), value.clone());
        }
    }
    merged
}

#[cfg(test)]
mod restore_timeout_overlay_tests {
    use super::keep_desired_for_failed;
    use std::collections::{HashMap, HashSet};

    #[test]
    fn failed_ids_keep_desired_others_take_observed() {
        let observed = HashMap::from([
            ("model".to_string(), "stale-model".to_string()),
            ("mode".to_string(), "stale-mode".to_string()),
            ("effort".to_string(), "observed-effort".to_string()),
        ]);
        let desired = HashMap::from([
            ("model".to_string(), "saved-model".to_string()),
            ("mode".to_string(), "saved-mode".to_string()),
            ("effort".to_string(), "saved-effort".to_string()),
        ]);
        let failed = HashSet::from(["model".to_string(), "mode".to_string()]);
        let merged = keep_desired_for_failed(&observed, &desired, &failed);
        assert_eq!(
            merged.get("model").expect("model in merged"),
            "saved-model",
            "unknown-state model keeps the saved choice"
        );
        assert_eq!(
            merged.get("mode").expect("mode in merged"),
            "saved-mode",
            "unknown-state mode keeps the saved choice"
        );
        assert_eq!(
            merged.get("effort").expect("effort in merged"),
            "observed-effort",
            "a successfully restored value takes the observed state"
        );
    }

    #[test]
    fn empty_failed_set_is_a_passthrough() {
        let observed = HashMap::from([("model".to_string(), "observed".to_string())]);
        let desired = HashMap::from([("model".to_string(), "saved".to_string())]);
        let merged = keep_desired_for_failed(&observed, &desired, &HashSet::new());
        assert_eq!(merged.get("model").expect("model in merged"), "observed");
    }
}

fn current_config_value(options: &[SessionConfigOption], config_id: &str) -> Option<String> {
    options.iter().find_map(|option| {
        if option.id.to_string() != config_id {
            return None;
        }
        match &option.kind {
            SessionConfigKind::Select(select) => Some(select.current_value.to_string()),
            _ => None,
        }
    })
}

fn config_values_from_options(
    options: &[SessionConfigOption],
    modes: &Option<SessionModeState>,
) -> HashMap<String, String> {
    let mut values = options
        .iter()
        .filter_map(|option| {
            let SessionConfigKind::Select(select) = &option.kind else {
                return None;
            };
            Some((option.id.to_string(), select.current_value.to_string()))
        })
        .collect::<HashMap<_, _>>();
    if !values.contains_key("mode") {
        if let Some(mode_id) = modes
            .as_ref()
            .map(|state| state.current_mode_id.to_string())
        {
            values.insert("mode".to_string(), mode_id);
        }
    }
    values
}

fn codex_models(options: &[SessionConfigOption]) -> Vec<CodexAcpModel> {
    let Some(model_option) = options
        .iter()
        .find(|option| option.id.to_string() == "model")
    else {
        return Vec::new();
    };
    let SessionConfigKind::Select(select) = &model_option.kind else {
        return Vec::new();
    };
    match &select.options {
        SessionConfigSelectOptions::Ungrouped(options) => options
            .iter()
            .map(|model| CodexAcpModel {
                id: model.value.to_string(),
                name: model.name.clone(),
                description: model.description.clone(),
            })
            .collect(),
        SessionConfigSelectOptions::Grouped(groups) => groups
            .iter()
            .flat_map(|group| group.options.iter())
            .map(|model| CodexAcpModel {
                id: model.value.to_string(),
                name: model.name.clone(),
                description: model.description.clone(),
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn permission_key(session_id: &str, tool_call_id: &str) -> String {
    format!("{session_id}\u{1f}{tool_call_id}")
}

fn elicitation_key(session_id: &str, elicitation_id: &str) -> String {
    format!("{session_id}\u{1f}{elicitation_id}")
}

fn elicitation_id_for(request: &serde_json::Value) -> String {
    static NEXT_ELICITATION_ID: AtomicU64 = AtomicU64::new(1);
    request
        .get("toolCallId")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| {
            format!(
                "elicitation-{}",
                NEXT_ELICITATION_ID.fetch_add(1, Ordering::Relaxed)
            )
        })
}

fn codex_client_capabilities() -> ClientCapabilities {
    ClientCapabilities::new()
        .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both production `status_for` branches (Kimi early-return arm and the
    /// Codex/Claude tail) populate `keyring_cleanup_warning` from the pool's
    /// `keyring_cleanup_warnings` map, with `count` and provider-id `details`
    /// preserved. Runs the real branch code on a `StatusContext` with `app:
    /// None` (no `AppHandle` needed, no keychain or CLI probe runs because the
    /// probe closures return None).
    #[test]
    fn status_for_both_branches_populate_keyring_cleanup_warning() {
        crate::platform::test_support::with_temp_home("acp-status-cleanup-warning", || {
            let kimi_warning = KeyringCleanupWarning {
                count: 2,
                details: "pv-k1, pv-k2".to_string(),
            };
            let codex_warning = KeyringCleanupWarning {
                count: 1,
                details: "pv-c1".to_string(),
            };
            let warnings = parking_lot::RwLock::new(HashMap::from([
                (AgentBackend::KimiAcp, kimi_warning.clone()),
                (AgentBackend::CodexAcp, codex_warning.clone()),
            ]));
            let login_states = parking_lot::RwLock::new(HashMap::new());
            let installing_agents = parking_lot::RwLock::new(HashSet::new());
            let install_active = parking_lot::RwLock::new(HashSet::new());
            let runtime_errors = AgentRuntimeErrors::default();
            let runtime_probe = parking_lot::RwLock::new(RuntimeProbeCache::default());
            let codex_upgrade_required = AtomicBool::new(false);
            let bundled_claude_adapter = None;
            let context = StatusContext {
                app: StatusApp(None),
                login_states: &login_states,
                installing_agents: &installing_agents,
                install_active: &install_active,
                runtime_errors: &runtime_errors,
                keyring_cleanup_warnings: &warnings,
                runtime_probe: &runtime_probe,
                codex_upgrade_required: &codex_upgrade_required,
                bundled_adapter: None,
                bundled_claude_adapter: &bundled_claude_adapter,
                cli_probe_for: &|_| None,
                cached_agent_authenticated: &|_, _| false,
                resolve_node: &|_| None,
            };

            let kimi_status = context.status_for(AgentBackend::KimiAcp);
            assert_eq!(
                kimi_status.keyring_cleanup_warning,
                Some(kimi_warning),
                "Kimi branch must carry the seeded cleanup warning"
            );
            let codex_status = context.status_for(AgentBackend::CodexAcp);
            assert_eq!(
                codex_status.keyring_cleanup_warning,
                Some(codex_warning),
                "non-Kimi branch must carry the seeded cleanup warning"
            );
            let claude_status = context.status_for(AgentBackend::ClaudeAcp);
            assert_eq!(
                claude_status.keyring_cleanup_warning, None,
                "an unseeded backend must serialize without a cleanup warning"
            );
        });
    }

    #[test]
    fn official_script_degrade_covers_reachable_unreachable_and_no_npm() {
        // Script source reachable: run as-is, regardless of npm availability.
        assert_eq!(
            official_script_degrade(true, false),
            Some("official_script")
        );
        assert_eq!(official_script_degrade(true, true), Some("official_script"));
        // Unreachable but with an npm fallback: degrade to the npm install
        // (built-in npmmirror mirror retry).
        assert_eq!(official_script_degrade(false, true), Some("npm_upgrade"));
        // Unreachable and no npm fallback: cannot degrade; the caller reports
        // the original network error and the manual-install hint.
        assert_eq!(official_script_degrade(false, false), None);
    }

    /// The npm fallback check is the conjunction "has package **and** has a
    /// runnable executable": mistakenly changing it to a disjunction would let
    /// machines without npm skip the "original network error + manual-install
    /// hint" and go straight into the degraded path, failing mid-install.
    #[test]
    fn npm_fallback_requires_both_package_and_executable() {
        assert!(npm_fallback_available(Some("@openai/codex"), true));
        assert!(!npm_fallback_available(Some("@openai/codex"), false));
        assert!(!npm_fallback_available(None, true));
        assert!(!npm_fallback_available(None, false));
    }

    /// A card from an older generation must not hold the current
    /// generation's stall watchdog open, even while it still sits in the
    /// shared pending maps.
    #[test]
    fn pending_cards_await_decisions_only_for_their_own_generation() {
        let session_id = "pinvou-session".to_string();
        let card = |generation: u64| PendingPermission {
            view: CodexAcpPendingPermission {
                session_id: session_id.clone(),
                tool_call_id: "tool-1".to_string(),
                request: serde_json::Value::Null,
            },
            option_ids: Vec::new(),
            activity: stall::new_activity_clock(),
            generation,
            response_tx: oneshot::channel().0,
        };
        let elicitation = |generation: u64| PendingElicitation {
            view: CodexAcpPendingElicitation {
                session_id: session_id.clone(),
                elicitation_id: "elicit-1".to_string(),
                request: serde_json::Value::Null,
            },
            activity: stall::new_activity_clock(),
            generation,
            response_tx: oneshot::channel().0,
        };

        let permissions = HashMap::from([("k".to_string(), card(7))]);
        assert!(generation_awaits_user_decision(
            7,
            "pinvou-session",
            &permissions,
            &HashMap::new()
        ));
        assert!(!generation_awaits_user_decision(
            8,
            "pinvou-session",
            &permissions,
            &HashMap::new()
        ));
        assert!(!generation_awaits_user_decision(
            7,
            "other-session",
            &permissions,
            &HashMap::new()
        ));

        let elicitations = HashMap::from([("e".to_string(), elicitation(9))]);
        assert!(generation_awaits_user_decision(
            9,
            "pinvou-session",
            &HashMap::new(),
            &elicitations
        ));
        assert!(!generation_awaits_user_decision(
            10,
            "pinvou-session",
            &HashMap::new(),
            &elicitations
        ));
    }

    /// The isolation the lifecycle module doc claims lives in the spawn
    /// wiring — one fresh [`RuntimeLifecycle`] per spawned generation — and
    /// in the watchdog consulting only its own generation's cards. Neither
    /// is constructible without a real child, so pin the source shape the
    /// same way the rebind probes do.
    #[test]
    fn lifecycle_wiring_is_per_spawn_and_generation_scoped() {
        let src = include_str!("mod.rs");
        let src = &src[..src
            .find("#[cfg(test)]\nmod tests {")
            .expect("the test module marker must exist")];
        let spawn = production_body(src, "async fn spawn_session");
        assert!(
            spawn.contains("RuntimeLifecycle::new("),
            "every spawn must build a fresh lifecycle; a session-keyed \
             shared lifecycle would let an old generation's exit mark or \
             bill its replacement"
        );
        let watchdog = production_body(src, "async fn awaiting_user_decision");
        assert!(
            watchdog.contains("generation_awaits_user_decision")
                && watchdog.contains("self.lifecycle.generation()"),
            "the stall watchdog must consult only the runtime's own \
             generation's cards"
        );
        let handlers = production_body(src, "async fn spawn_session");
        assert!(
            handlers.contains("if !lifecycle_for_permission.is_running()")
                && spawn.contains("if !lifecycle_for_elicitation.is_running()"),
            "the card handlers must deny frames from a dead generation \
             instead of inserting cards no runtime will settle"
        );
        assert!(
            handlers.contains("cancel_runtime_pending_cards(")
                && handlers.contains("Some(&event_bridge)"),
            "the load-timeout abort must settle the doomed generation's \
             cards THROUGH its own event bridge — a bridgeless backstop \
             emits no permission_resolved/elicitation_resolved and leaves \
             the card visible until the next info refresh (r5 review)"
        );
        let missing = production_body(src, "async fn get_or_spawn");
        assert!(
            missing.contains("cancel_runtime_pending_cards(session_id, None)"),
            "the Missing arm must settle leftover cards before spawning \
             the replacement"
        );
        let compact_missing: String = missing.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            compact_missing.contains(".run(self.session_provider_api_key(session_id))"),
            "the provider-key resolution must stay inside shutdown.run so quit/restart can \
             cancel it and release the pool sessions lock"
        );
        let key_read_at = missing
            .find("session_provider_api_key(session_id)")
            .expect("get_or_spawn resolves the provider key");
        let spawn_marker_at = missing
            .find("session:spawn_start")
            .expect("get_or_spawn records the spawn start stage");
        let match_spawned_at = missing
            .find("match spawned {")
            .expect("get_or_spawn matches on the spawned result");
        let spawn_err_arm_at = match_spawned_at
            + missing[match_spawned_at..]
                .find("Err(error) => {")
                .expect("the spawn match has an Err(error) arm");
        let spawn_err_arm_end = spawn_err_arm_at
            + missing[spawn_err_arm_at..]
                .find("return Err(error);")
                .expect("the spawn Err arm returns its error");
        let crash_budget_at = spawn_err_arm_at
            + missing[spawn_err_arm_at..spawn_err_arm_end]
                .find("record_crash_at(Instant::now())")
                .expect("the spawn error arm records a crash-budget slot inside its Err arm");
        assert!(
            key_read_at < spawn_marker_at
                && spawn_marker_at < spawn_err_arm_at
                && spawn_marker_at < crash_budget_at
                && crash_budget_at < spawn_err_arm_end,
            "a credential-read error must return before the spawn-error crash-budget arm \
             (a keychain failure must not consume a crash-budget slot)"
        );
        let key_injector_start = src
            .find("fn configure_codex_provider_env")
            .expect("the injector helper exists");
        let key_injector_rest = &src[key_injector_start..];
        let key_injector_end = key_injector_rest
            .find("\n    fn ")
            .expect("the injector is followed by another fn");
        let key_injector = &key_injector_rest[..key_injector_end];
        assert!(
            !key_injector.contains(".await"),
            "configure_codex_provider_env must stay a pure injector taking the pre-resolved key"
        );
        assert!(
            missing.contains(
                "restarted_after_stall || restarted_after_crash || pending_restart.is_some()"
            ),
            "the publish line must consume the parked restart disclosure; \
             dropping the pending_restart term silently loses the throttled \
             replacement's restart notice (round-3 MAJOR-1)"
        );
        let reuse_start = missing
            .find("RuntimeLookup::Reusable(runtime) => {")
            .expect("the Reusable arm must exist");
        let dead_start = missing
            .find("RuntimeLookup::Dead(runtime) => {")
            .expect("the Dead arm must exist");
        let reuse_arm = &missing[reuse_start..dead_start];
        assert!(
            reuse_arm.contains("runtime_is_stable(&runtime.lifecycle)")
                && reuse_arm.contains("runtime_crash_budgets.lock().remove(session_id)"),
            "a two-minute-stable reuse must clear the session's crash \
             budget; without the clear, a runtime that only fails every few \
             minutes stays throttled forever"
        );
        let restart = production_body(src, "async fn restart_agent_sessions");
        assert!(
            restart.contains("flush_journal()"),
            "the restart teardown must flush before a replacement bridge \
             seeds its sequence from the journal"
        );
        let shutdown = production_body(src, "pub async fn shutdown_all");
        assert!(
            shutdown.contains("runtime_crash_budgets.lock().clear()")
                && shutdown.contains("runtime_restart_disclosures.lock().clear()"),
            "shutdown_all must clear the retirement state of the pool it \
             just drained"
        );
        for (lane, signature) in [
            ("evict", "pub async fn evict("),
            ("idle reap", "async fn evict_if_idle("),
            ("rebind", "pub async fn evict_if_idle_for_rebind("),
            ("shutdown_all", "pub async fn shutdown_all"),
        ] {
            assert!(
                production_body(src, signature).contains("flush_journal()"),
                "the {lane} retirement must flush settled journal events \
                 before a replacement bridge seeds its sequence"
            );
        }
        // The keyed retirement bookkeeping must be cleared inside the take's
        // sessions critical section (the helper asserts the pairing; holding
        // the take guard is what orders it against a concurrent
        // `get_or_spawn`). shutdown_all clears the whole drained pool and is
        // pinned above; restart_agent_sessions shares the helper with these.
        for (lane, signature) in [
            ("evict", "pub async fn evict("),
            ("idle reap", "async fn evict_if_idle("),
            ("rebind", "pub async fn evict_if_idle_for_rebind("),
            ("account switch", "async fn restart_agent_sessions"),
        ] {
            assert!(
                production_body(src, signature).contains("clear_retirement_bookkeeping("),
                "the {lane} retirement must clear the crash budget and the \
                 parked restart disclosure through the paired helper inside \
                 its sessions critical section"
            );
        }
        // The transport-completion dead stamp is the detection keystone of
        // the whole reclaim: reverting to waiting on the shutdown channel
        // alone leaves a crashed child `running` forever and every test in
        // this module stays green.
        assert!(
            spawn.contains("connection.incoming_closed()")
                && spawn.contains("mark_connection_closed()"),
            "the connection task must select on transport completion and \
             stamp the generation dead; without the stamp a crashed runtime \
             is never reclaimed"
        );
        // The cancel_requested producer is the only new journal behavior of
        // the envelope claim; dropping the emit or the turn tag currently
        // has no behavioral consumer, so pin the wiring. (The signature is
        // spelled out because `production_body` matches substrings —
        // `pub async fn cancel` would find `cancel_agent_install` first.)
        let cancel = production_body(src, "pub async fn cancel(&self, session_id: &str)");
        assert!(
            cancel.contains("emit_with_turn(") && cancel.contains("\"cancel_requested\""),
            "a user cancel must journal the cancel_requested envelope \
             through the captured busy turn"
        );
        // The idle reap can land on a runtime that died unexpectedly; the
        // re-parked disclosure is what keeps the next spawn's restart notice
        // honest for that generation.
        let reap = production_body(src, "async fn evict_if_idle(");
        assert!(
            reap.contains("take_uncounted_crash()") && reap.contains("RuntimeRestart::Crash"),
            "an idle reap of an unexpectedly dead runtime must re-park the \
             crash disclosure so the next rebuild discloses the context loss"
        );
        // The listing lanes are the resident-generation contract of the
        // ghost-card containment.
        for (lane, signature) in [
            ("permission", "pub async fn pending_permissions_for("),
            ("elicitation", "pub async fn pending_elicitations_for("),
        ] {
            let listing = production_body(src, signature);
            assert!(
                listing.contains("let Some(generation) = resident else {")
                    && listing.contains("pending.generation == generation"),
                "the {lane} listing lane must filter cards to the resident \
                 generation and return nothing without a resident runtime"
            );
        }
    }

    /// The move-aside check only recognizes "the script path is the resolved
    /// result": resolutions such as the agent SDK bundled with the Claude
    /// bridge, `PINVOU3_*_CLI_PATH` overrides, or PATH hits never land on the
    /// script path, where moving aside would not make the npm upgrade more
    /// effective and would permanently delete the user's script install after
    /// the backup is cleaned up (regression guard: the move-aside must be
    /// predicated on script shadowing). When no CLI can be resolved, the
    /// move-aside semantics are kept — a leftover script is a bad file the
    /// resolver does not recognize, and clearing it aside lets the
    /// post-upgrade probe hit the new npm version.
    #[test]
    fn npm_move_aside_only_when_script_path_is_resolved() {
        let script = PathBuf::from("/home/u/.local/bin/claude");
        let script_paths = vec![script.clone()];
        // Resolved result is the script path: move aside is needed (otherwise
        // it shadows the npm version).
        assert!(npm_move_aside_needed(Some(script.as_path()), &script_paths));
        // Resolved result is elsewhere (bridge SDK / PATH / env override):
        // never move aside.
        let sdk = PathBuf::from(
            "/app/resources/codex-bridge/node_modules/\
             @anthropic-ai/claude-agent-sdk-darwin-arm64/claude",
        );
        assert!(!npm_move_aside_needed(Some(sdk.as_path()), &script_paths));
        // No usable CLI can be resolved: keep the move-aside cleanup semantics.
        assert!(npm_move_aside_needed(None, &script_paths));
        // Script path table is empty (defensive): never move aside regardless
        // of the resolved path.
        assert!(!npm_move_aside_needed(Some(script.as_path()), &[]));
    }

    #[test]
    fn idle_reap_keeps_busy_configuring_and_active_sessions() {
        let idle = Duration::from_secs(IDLE_EVICT_AFTER_SECS);
        // 空闲且非 active → 回收。
        assert!(should_reap_idle(false, false, false, idle));
        assert!(should_reap_idle(
            false,
            false,
            false,
            idle + Duration::from_secs(1)
        ));
        // 在途 prompt（含等待权限/问询的 turn）绝不回收。
        assert!(!should_reap_idle(true, false, false, idle));
        // 配置同步中不回收（回收会打断在途 set_model/set_config/set_mode）。
        assert!(!should_reap_idle(false, true, false, idle));
        // 当前 active 会话不回收（保守：前端可能正在看）。
        assert!(!should_reap_idle(false, false, true, idle));
        // 未到空闲阈值不回收。
        assert!(!should_reap_idle(
            false,
            false,
            false,
            idle - Duration::from_secs(1)
        ));
    }

    /// take_session_if_still_idle 测试用的裸条目：复刻 AcpSession 参与空闲
    /// 判定的三个状态（busy / configuring / last_activity），绕开真实
    /// ConnectionTo / Child（测试环境无法构造）。
    struct FakeIdleEntry {
        busy: AtomicBool,
        configuring: AtomicBool,
        last_activity: parking_lot::Mutex<Instant>,
    }

    impl FakeIdleEntry {
        fn idle_since(idle: Duration) -> Self {
            Self {
                busy: AtomicBool::new(false),
                configuring: AtomicBool::new(false),
                last_activity: parking_lot::Mutex::new(Instant::now() - idle),
            }
        }

        /// 与 AcpPool::evict_if_idle 相同的复核闭包（非 active 会话口径）。
        fn still_idle(&self) -> bool {
            should_reap_idle(
                self.busy.load(Ordering::Acquire),
                self.configuring.load(Ordering::Acquire),
                false,
                self.last_activity.lock().elapsed(),
            )
        }
    }

    #[tokio::test]
    async fn idle_reap_skips_session_with_activity_after_snapshot() {
        // PR #318 审阅时序的确定性回归：reap 快照判空闲后、evict 的 remove +
        // child.kill() 前，send_message 到达（get_or_spawn 复用刷新
        // last_activity，随后 busy.swap(true) 把 turn 跑起来）。复核必须在同一
        // 把 sessions 锁内发现活动并保留条目，否则在途 prompt 被误杀。
        let sessions: Arc<Mutex<HashMap<String, FakeIdleEntry>>> =
            Arc::new(Mutex::new(HashMap::from([(
                "acp-session".to_string(),
                FakeIdleEntry::idle_since(Duration::from_secs(IDLE_EVICT_AFTER_SECS)),
            )])));

        // send_message 持锁复用会话（get_or_spawn 窗口），reaper 在锁外排队。
        let guard = sessions.lock().await;
        let reaper_sessions = sessions.clone();
        let reaper = tokio::spawn(async move {
            // 该用例只关心复核结果；take 交还的锁在任务内释放。
            take_session_if_still_idle(&reaper_sessions, "acp-session", FakeIdleEntry::still_idle)
                .await
                .map(|(entry, _sessions)| entry)
        });
        tokio::task::yield_now().await;

        // 快照后到达的真实请求：刷新活动 + 置 busy，随后释放锁。
        let entry = guard.get("acp-session").expect("session entry");
        *entry.last_activity.lock() = Instant::now();
        entry.busy.store(true, Ordering::Release);
        drop(guard);

        let taken = reaper.await.expect("reaper task joins");
        assert!(taken.is_none(), "快照后产生活动的会话必须跳过回收");
        assert!(
            sessions.lock().await.contains_key("acp-session"),
            "复核不过时条目必须原样保留"
        );
    }

    #[tokio::test]
    async fn idle_reap_still_takes_session_that_remained_idle() {
        // 对照测试，防止复核过度保守：快照后无任何活动时回收照常取走条目。
        let sessions: Mutex<HashMap<String, FakeIdleEntry>> = Mutex::new(HashMap::from([(
            "acp-session".to_string(),
            FakeIdleEntry::idle_since(Duration::from_secs(IDLE_EVICT_AFTER_SECS)),
        )]));

        let Some((_entry, guard)) =
            take_session_if_still_idle(&sessions, "acp-session", FakeIdleEntry::still_idle).await
        else {
            panic!("保持空闲的会话必须照常回收");
        };
        // take 交还的锁在断言前释放：守卫若仍存活，当前线程运行时上取锁会死锁。
        drop(guard);
        assert!(sessions.lock().await.is_empty());
        // 已被移除 / 从未存在的会话：取回 None，不二次回收。
        assert!(
            take_session_if_still_idle(&sessions, "acp-session", FakeIdleEntry::still_idle)
                .await
                .is_none()
        );
    }

    /// Bare entry for take_session_for_rebind tests: replicates the four
    /// AcpSession states that gate rebind eviction (busy / configuring /
    /// prompt_pending / last_activity), avoiding the real ConnectionTo /
    /// Child (not constructible in tests).
    struct FakeRebindEntry {
        busy: AtomicBool,
        configuring: AtomicBool,
        prompt_pending: AtomicUsize,
        last_activity: parking_lot::Mutex<Instant>,
    }

    impl FakeRebindEntry {
        fn idle() -> Self {
            Self {
                busy: AtomicBool::new(false),
                configuring: AtomicBool::new(false),
                prompt_pending: AtomicUsize::new(0),
                last_activity: parking_lot::Mutex::new(Instant::now() - Duration::from_secs(60)),
            }
        }

        fn busy() -> Self {
            let entry = Self::idle();
            entry.busy.store(true, Ordering::Release);
            entry
        }

        /// A session whose runtime was just resolved by `get_or_spawn` and
        /// whose sender is still preparing the prompt (round-8 M1).
        fn awaiting_admission() -> Self {
            Self {
                busy: AtomicBool::new(false),
                configuring: AtomicBool::new(false),
                prompt_pending: AtomicUsize::new(1),
                last_activity: parking_lot::Mutex::new(Instant::now()),
            }
        }

        /// Same recheck closure as AcpPool::evict_if_idle_for_rebind.
        fn evictable(&self) -> bool {
            rebind_evictable(
                self.busy.load(Ordering::Acquire),
                self.configuring.load(Ordering::Acquire),
                self.prompt_pending.load(Ordering::Acquire) > 0,
                self.last_activity.lock().elapsed(),
            )
        }

        /// Same busy-flag probe as the fence closures in
        /// AcpPool::is_turn_active / AcpPool::rebind_blocking_sessions.
        fn blocking(&self) -> bool {
            rebind_busy_flags(
                self.busy.load(Ordering::Acquire),
                self.configuring.load(Ordering::Acquire),
                self.prompt_pending.load(Ordering::Acquire) > 0,
            )
        }
    }

    #[test]
    fn rebind_evictable_blocks_prompt_config_pending_and_recent_activity() {
        let idle = Duration::from_secs(60);
        // review #463: no 30-minute idle gate and no active-session gate —
        // an in-flight prompt, a config sync, a resolved-but-unadmitted
        // runtime or recent activity all block rebind eviction.
        assert!(rebind_evictable(false, false, false, idle));
        assert!(!rebind_evictable(true, false, false, idle));
        assert!(!rebind_evictable(false, true, false, idle));
        assert!(!rebind_evictable(true, true, false, idle));
        // review #463 round-8 M1: the window between `get_or_spawn`'s activity
        // refresh and `admit_prompt_turn`'s busy flip must not be evictable
        // either, however long the prompt preparation takes — the guard keeps
        // the runtime observably pending for its whole duration.
        assert!(!rebind_evictable(false, false, true, idle));
        assert!(!rebind_evictable(
            false,
            false,
            false,
            REBIND_EVICT_IDLE_EPSILON - Duration::from_millis(1)
        ));
        assert!(rebind_evictable(
            false,
            false,
            false,
            REBIND_EVICT_IDLE_EPSILON
        ));
    }

    #[test]
    fn prompt_admission_guard_counts_concurrent_senders() {
        // review #463 F2 regression: two senders can hold the admission
        // window on the SAME runtime (both resolved it via get_or_spawn, both
        // still in the unbounded prepare). A plain bool let the first
        // sender's admit+drop clear pending while the second was still
        // preparing — after that turn completed and the idle epsilon passed,
        // a rebind eviction could kill the runtime under the remaining
        // sender (M1's failure signature via a new interleaving). Counter
        // semantics keep the runtime observably pending until the LAST guard
        // releases.
        let pending = AtomicUsize::new(0);
        let idle = Duration::from_secs(60);
        {
            let _first = PromptAdmissionGuard::new(&pending);
            {
                let _second = PromptAdmissionGuard::new(&pending);
                assert_eq!(pending.load(Ordering::Acquire), 2);
            }
            assert_eq!(
                pending.load(Ordering::Acquire),
                1,
                "the first surviving guard must keep the count above zero"
            );
            assert!(
                !rebind_evictable(false, false, pending.load(Ordering::Acquire) > 0, idle),
                "a runtime with a surviving admission guard must stay un-evictable"
            );
        }
        assert_eq!(pending.load(Ordering::Acquire), 0);
        assert!(rebind_evictable(
            false,
            false,
            pending.load(Ordering::Acquire) > 0,
            idle
        ));
    }

    #[tokio::test]
    async fn rebind_evict_skips_runtime_awaiting_admission() {
        // round-8 M1 regression: a `send_message` that already passed
        // `get_or_spawn` and is still preparing the prompt must keep its
        // runtime — the take would otherwise remove and shut down the session
        // the sender is moments away from prompting, however long the
        // preparation takes.
        let sessions: Mutex<HashMap<String, FakeRebindEntry>> = Mutex::new(HashMap::from([(
            "awaiting-admission".to_string(),
            FakeRebindEntry::awaiting_admission(),
        )]));

        let taken =
            take_session_for_rebind(&sessions, "awaiting-admission", FakeRebindEntry::evictable)
                .await;
        assert!(
            matches!(taken, RebindEvictTake::Busy),
            "a runtime awaiting admission must be treated as busy"
        );
        assert!(
            sessions.lock().await.contains_key("awaiting-admission"),
            "the sender's runtime stays in the pool"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn rebind_take_gives_up_when_the_pool_lock_is_held() {
        // review #463 round-10 T13 (restored by round-11 B2): `get_or_spawn`
        // holds this lock across a whole cold spawn (including the ACP ready
        // handshake), so the rebind take must refuse rather than stall the
        // command — and the process-wide rebind gate it holds — for as long
        // as an unrelated session takes to start. The paused clock makes the
        // new bound deterministic: the 2 s timeout elapses without real
        // waiting. Dropping the bound turns this into a hang, and treating
        // the timeout as success fails the first assertion.
        let sessions: Mutex<HashMap<String, FakeRebindEntry>> = Mutex::new(HashMap::from([(
            "idle-session".to_string(),
            FakeRebindEntry::idle(),
        )]));

        let held = sessions.lock().await;
        let taken =
            take_session_for_rebind(&sessions, "idle-session", FakeRebindEntry::evictable).await;
        assert!(
            matches!(taken, RebindEvictTake::Busy),
            "an unreadable pool state must read as busy, never as a successful reclaim"
        );
        assert!(
            held.contains_key("idle-session"),
            "a refused take touches nothing"
        );
        drop(held);

        // Once the spawn settles the same call reclaims the idle runtime,
        // which is what makes the user's retry converge.
        let taken =
            take_session_for_rebind(&sessions, "idle-session", FakeRebindEntry::evictable).await;
        assert!(matches!(taken, RebindEvictTake::Reclaimed(..)));
    }

    #[tokio::test(start_paused = true)]
    async fn rebind_fence_refuses_when_the_pool_lock_is_held() {
        // The fence half of the same bound (round-11 B2): a held sessions
        // lock must read as `None` — the command layer rejects with
        // REBIND_RUNTIME_STARTING instead of guessing busy ids.
        let sessions: Mutex<HashMap<String, FakeRebindEntry>> = Mutex::new(HashMap::from([(
            "idle-session".to_string(),
            FakeRebindEntry::idle(),
        )]));
        let fence = |entry: &FakeRebindEntry| entry.blocking();
        let held = sessions.lock().await;
        let decided =
            rebind_blocking_from_sessions(&sessions, &["idle-session".to_string()], &fence).await;
        assert!(decided.is_none(), "a held lock must refuse, not guess");
        drop(held);
        let decided =
            rebind_blocking_from_sessions(&sessions, &["idle-session".to_string()], &fence).await;
        assert_eq!(decided, Some(vec![]), "idle sessions do not block");
    }

    #[tokio::test]
    async fn rebind_fence_lists_only_blocking_sessions() {
        let sessions: Mutex<HashMap<String, FakeRebindEntry>> = Mutex::new(HashMap::from([
            ("busy-session".to_string(), FakeRebindEntry::busy()),
            (
                "pending-session".to_string(),
                FakeRebindEntry::awaiting_admission(),
            ),
            ("idle-session".to_string(), FakeRebindEntry::idle()),
        ]));
        let decided = rebind_blocking_from_sessions(
            &sessions,
            &[
                "busy-session".to_string(),
                "pending-session".to_string(),
                "idle-session".to_string(),
                "absent-session".to_string(),
            ],
            FakeRebindEntry::blocking,
        )
        .await;
        assert_eq!(
            decided,
            Some(vec![
                "busy-session".to_string(),
                "pending-session".to_string()
            ])
        );
    }

    #[tokio::test]
    async fn rebind_evict_takes_idle_and_skips_busy_and_absent() {
        // review #463 eviction-tail TOCTOU: an idle runtime is atomically
        // taken under the sessions lock; a busy one is retained untouched;
        // a session with no resident runtime reports NoRuntime (trivially
        // idle) instead of being mistaken for busy.
        let sessions: Mutex<HashMap<String, FakeRebindEntry>> = Mutex::new(HashMap::from([
            ("idle-session".to_string(), FakeRebindEntry::idle()),
            ("busy-session".to_string(), {
                let entry = FakeRebindEntry::idle();
                entry.busy.store(true, Ordering::Release);
                entry
            }),
        ]));

        let taken =
            take_session_for_rebind(&sessions, "idle-session", FakeRebindEntry::evictable).await;
        let RebindEvictTake::Reclaimed(_entry, guard) = taken else {
            panic!("idle runtime must be atomically taken");
        };
        drop(guard);
        assert!(
            !sessions.lock().await.contains_key("idle-session"),
            "taken runtime is removed from the pool"
        );

        let taken =
            take_session_for_rebind(&sessions, "busy-session", FakeRebindEntry::evictable).await;
        assert!(
            matches!(taken, RebindEvictTake::Busy),
            "busy runtime must be skipped"
        );
        assert!(
            sessions.lock().await.contains_key("busy-session"),
            "skipped runtime stays in the pool untouched"
        );

        let taken =
            take_session_for_rebind(&sessions, "never-spawned", FakeRebindEntry::evictable).await;
        assert!(
            matches!(taken, RebindEvictTake::NoRuntime),
            "absent runtime is trivially idle, not busy"
        );
    }

    #[tokio::test]
    async fn rebind_evict_skips_session_that_went_busy_after_snapshot() {
        // Same race as the reaper TOCTOU regression above, through the rebind
        // path: a send_message that arrives after the command layer's recheck
        // sets busy before the eviction acquires the sessions lock; the
        // recheck under the lock must observe it and keep the runtime alive.
        let sessions: Arc<Mutex<HashMap<String, FakeRebindEntry>>> = Arc::new(Mutex::new(
            HashMap::from([("acp-session".to_string(), FakeRebindEntry::idle())]),
        ));

        let guard = sessions.lock().await;
        let rebind_sessions = sessions.clone();
        let eviction = tokio::spawn(async move {
            // 该用例只关心复核结果；take 交还的锁在任务内随临时值释放。
            matches!(
                take_session_for_rebind(
                    &rebind_sessions,
                    "acp-session",
                    FakeRebindEntry::evictable
                )
                .await,
                RebindEvictTake::Busy
            )
        });
        tokio::task::yield_now().await;

        // A turn starts while the eviction waits for the lock.
        guard
            .get("acp-session")
            .expect("session entry")
            .busy
            .store(true, Ordering::Release);
        drop(guard);

        let busy = eviction.await.expect("eviction task joins");
        assert!(
            busy,
            "a turn that starts before the eviction must survive it"
        );
        assert!(sessions.lock().await.contains_key("acp-session"));
    }

    #[test]
    fn code_native_workspace_info_returns_temporary_execution_workspace() {
        // 隔离目录，不触碰真实 ~/.pinvou3（评审测试建议）
        let boot_root = std::env::temp_dir().join(format!(
            "pinvou3-code-native-info-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&boot_root);
        let session_store = crate::features::sessions::SessionStore::boot_at_test_dir(&boot_root)
            .expect("session store");
        let record = SessionAgentRecord {
            mode: SessionMode::Code,
            ..SessionAgentRecord::default()
        };
        let info =
            code_native_workspace_info(&session_store, "code-native-unit-test", &record).unwrap();
        assert_eq!(info.workspace_kind, CodexWorkspaceKind::Temporary);
        assert!(info.workspace_available);
        assert_eq!(
            info.workspace_path,
            session_store
                .session_roots("code-native-unit-test")
                .unwrap()
                .execution
                .to_string_lossy()
        );
        let _ = std::fs::remove_dir_all(&boot_root);
    }

    #[test]
    fn code_native_workspace_info_project_branch_tracks_directory_availability() {
        // 隔离目录，不触碰真实 ~/.pinvou3（评审测试建议）
        let boot_root = std::env::temp_dir().join(format!(
            "pinvou3-code-native-project-store-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&boot_root);
        let session_store = crate::features::sessions::SessionStore::boot_at_test_dir(&boot_root)
            .expect("session store");
        let root = std::env::temp_dir().join(format!(
            "pinvou3-code-native-project-info-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let record = SessionAgentRecord {
            mode: SessionMode::Code,
            workspace_kind: CodexWorkspaceKind::Project,
            workspace_path: Some(root.clone()),
            ..SessionAgentRecord::default()
        };
        let info =
            code_native_workspace_info(&session_store, "code-native-proj-test", &record).unwrap();
        assert_eq!(info.workspace_kind, CodexWorkspaceKind::Project);
        assert!(info.workspace_available);
        assert_eq!(info.workspace_path, root.to_string_lossy());

        // 项目目录丢失时按 ACP 项目分支同一语义报告不可用（不静默退回临时目录）。
        std::fs::remove_dir_all(&root).unwrap();
        let info =
            code_native_workspace_info(&session_store, "code-native-proj-test", &record).unwrap();
        assert!(!info.workspace_available);

        // 记录缺失目录属于数据损坏，必须显式报错。
        let broken = SessionAgentRecord {
            mode: SessionMode::Code,
            workspace_kind: CodexWorkspaceKind::Project,
            workspace_path: None,
            ..SessionAgentRecord::default()
        };
        assert!(
            code_native_workspace_info(&session_store, "code-native-proj-test", &broken).is_err()
        );
        let _ = std::fs::remove_dir_all(&boot_root);
    }

    #[test]
    fn acp_agent_catalog_is_complete_and_stable() {
        let catalog = AcpPool::agent_catalog();
        assert_eq!(
            catalog,
            vec![
                AcpAgentDescriptor {
                    agent_id: "codex",
                    agent_name: "Codex",
                },
                AcpAgentDescriptor {
                    agent_id: "claude",
                    agent_name: "Claude Code",
                },
                AcpAgentDescriptor {
                    agent_id: "kimi",
                    agent_name: "Kimi",
                },
            ]
        );
    }

    /// Round-trip pin: the model string the session creator writes
    /// (`acp_session_model_name`, also consumed by the CLI's `code sessions`
    /// family) parses back to the same backend, so a `display_name()` or
    /// helper rename can never silently fall back to Deepseek.
    #[test]
    fn acp_session_model_name_round_trips_through_acp_session_backend() {
        // The exact spellings already persisted into existing sessions'
        // metadata: a display_name() rebrand must ship a migration for these
        // strings, not silently orphan them (the derived round-trip below
        // alone stays green through any rename).
        assert_eq!(
            acp_session_model_name(AgentBackend::CodexAcp),
            "Codex (ACP)"
        );
        assert_eq!(
            acp_session_model_name(AgentBackend::ClaudeAcp),
            "Claude Code (ACP)"
        );
        assert_eq!(acp_session_model_name(AgentBackend::KimiAcp), "Kimi (ACP)");
        for backend in AgentBackend::ACP_BACKENDS {
            assert_eq!(
                acp_session_backend(AgentBackend::Deepseek, &acp_session_model_name(backend)),
                Some(backend)
            );
        }
    }

    #[test]
    fn acp_session_classification_survives_missing_auxiliary_index() {
        assert_eq!(
            acp_session_backend(
                AgentBackend::Deepseek,
                &acp_session_model_name(AgentBackend::CodexAcp)
            ),
            Some(AgentBackend::CodexAcp)
        );
        assert_eq!(
            acp_session_backend(
                AgentBackend::Deepseek,
                &acp_session_model_name(AgentBackend::ClaudeAcp)
            ),
            Some(AgentBackend::ClaudeAcp)
        );
        assert_eq!(
            acp_session_backend(
                AgentBackend::Deepseek,
                &acp_session_model_name(AgentBackend::KimiAcp)
            ),
            Some(AgentBackend::KimiAcp)
        );
        assert_eq!(
            acp_session_backend(AgentBackend::ClaudeAcp, "unexpected legacy model"),
            Some(AgentBackend::ClaudeAcp)
        );
        assert_eq!(
            acp_session_backend(AgentBackend::Deepseek, "deepseek-chat"),
            None
        );
    }

    #[test]
    fn acp_recovery_preserves_original_agent_session_mode_and_workspace() {
        let state = json!({
            "pinvouSessionId": "pinvou-session",
            "adapter": {
                "agentId": "kimi",
                "package": KIMI_ACP_PACKAGE,
            },
            "session": {
                "session_id": "acp-session",
                "current_model_id": "kimi-test",
                "modes": {
                    "currentModeId": "stale-agent-mode",
                    "availableModes": [],
                },
                "config_options": [
                    {
                        "id": "mode",
                        "currentValue": "auto",
                    },
                    {
                        "id": "reasoning_effort",
                        "currentValue": "high",
                    }
                ],
            },
        });
        // 用平台相关的绝对路径（/tmp 在 Windows 上不是绝对路径）。
        let temporary = std::env::temp_dir().join("pinvou-session-workspace");
        let project = std::env::temp_dir().join("pinvou-project");
        let recovered = acp_recovery_record(
            "pinvou-session",
            AgentBackend::KimiAcp,
            &state,
            project.clone(),
            &temporary,
        )
        .unwrap();

        assert_eq!(recovered.backend, AgentBackend::KimiAcp);
        assert_eq!(recovered.acp_session_id.as_deref(), Some("acp-session"));
        assert_eq!(recovered.acp_model_id.as_deref(), Some("kimi-test"));
        assert_eq!(recovered.acp_mode_id.as_deref(), Some("auto"));
        assert_eq!(
            recovered.acp_config_values.get("reasoning_effort"),
            Some(&"high".to_string())
        );
        assert_eq!(recovered.workspace_kind, CodexWorkspaceKind::Project);
        assert_eq!(recovered.workspace_path, Some(project));

        let temporary_recovered = acp_recovery_record(
            "pinvou-session",
            AgentBackend::KimiAcp,
            &state,
            temporary.clone(),
            &temporary,
        )
        .unwrap();

        assert_eq!(
            temporary_recovered.workspace_kind,
            CodexWorkspaceKind::Temporary
        );
        assert_eq!(temporary_recovered.workspace_path, None);
    }

    #[test]
    fn acp_recovery_reads_the_durable_roots_snapshot() {
        // review #484 round-11 M8: acp-state.json is the durable per-session
        // ACP keychain artifact — the recovery path must read
        // workspace.roots back instead of hardcoding single-root semantics
        // (a session-agents.json loss used to silently resume multi-root
        // sessions single-root). Relative entries are dropped (intake
        // requires absolute paths); a legacy file without the key stays
        // empty, as the sibling test pins.
        let temporary = std::env::temp_dir().join("pinvou-roots-recovery-workspace");
        let project = std::env::temp_dir().join("pinvou-roots-recovery-project");
        let extra = std::env::temp_dir().join("pinvou-roots-recovery-extra");
        let state = json!({
            "pinvouSessionId": "pinvou-session",
            "adapter": {
                "agentId": "kimi",
                "package": KIMI_ACP_PACKAGE,
            },
            "session": {
                "session_id": "acp-session",
            },
            "workspace": {
                "kind": "project",
                "path": &project,
                "roots": [&project, &extra, "relative/path"],
            },
        });
        let recovered = acp_recovery_record(
            "pinvou-session",
            AgentBackend::KimiAcp,
            &state,
            project.clone(),
            &temporary,
        )
        .unwrap();
        assert_eq!(recovered.workspace_kind, CodexWorkspaceKind::Project);
        assert_eq!(recovered.workspace_path, Some(project.clone()));
        // Verbatim durability: the snapshot round-trips the full set
        // (primary included, spawn wrote it that way); the base normalizes
        // cwd-first per turn. The relative entry is dropped.
        assert_eq!(recovered.workspace_roots, vec![project, extra]);
    }

    #[test]
    fn acp_spawn_and_recovery_roundtrip_align_granted_ancestors() {
        // Round-38 A1: the spawn full-rewrite of acp-state.json carries
        // explicit_ancestor_roots beside the roots (the convergence patch
        // alone left a respawn-sized hole), and the recovery reader picks
        // the field back up — the durable-provenance guarantee must survive
        // BOTH writers plus the index loss. The writer half is pinned by
        // production source (the spawn site must name the field); the reader
        // half is pinned behaviorally here.
        let temporary = std::env::temp_dir().join("pinvou-ancestors-recovery-workspace");
        let project = std::env::temp_dir().join("pinvou-ancestors-recovery-project");
        let granted = std::env::temp_dir().join("pinvou-ancestors-recovery-granted");
        let state = json!({
            "pinvouSessionId": "pinvou-session",
            "adapter": {
                "agentId": "kimi",
                "package": KIMI_ACP_PACKAGE,
            },
            "session": {
                "session_id": "acp-session",
            },
            "workspace": {
                "kind": "project",
                "path": &project,
                "roots": [&project, &granted],
                "explicit_ancestor_roots": [&granted],
            },
        });
        let recovered = acp_recovery_record(
            "pinvou-session",
            AgentBackend::KimiAcp,
            &state,
            project.clone(),
            &temporary,
        )
        .unwrap();
        assert_eq!(
            recovered.explicit_ancestor_roots,
            vec![granted.clone()],
            "the recovery must honor the align-granted ancestors from the durable copy"
        );
        // Bounded by the keychain: an ancestor outside the roots set (the
        // stale-field resurrection shape the rebind translate now resets)
        // is dropped at recovery.
        let mut stale = state.clone();
        stale["workspace"]["explicit_ancestor_roots"] =
            json!([std::env::temp_dir().join("pinvou-ancestors-recovery-stale")]);
        let recovered = acp_recovery_record(
            "pinvou-session",
            AgentBackend::KimiAcp,
            &stale,
            project.clone(),
            &temporary,
        )
        .unwrap();
        assert!(
            recovered.explicit_ancestor_roots.is_empty(),
            "an ancestor outside the durable keychain must not survive recovery"
        );
        // The spawn writer's production source must persist the field beside
        // the roots (the exact miss of round-37's M6).
        // Round-41 minor 2 reshaped the writer: the fields now come from
        // the pre-persist fresh re-read (fresh_keychain) instead of the
        // pre-handshake snapshot — the pin follows the new shape.
        let production = include_str!("mod.rs");
        let spawn = production
            .find("\"roots\": fresh_keychain")
            .expect("the spawn state writer must exist");
        let window = &production[spawn..spawn + 1200];
        assert!(
            window.contains("\"explicit_ancestor_roots\": fresh_keychain"),
            "the spawn full-rewrite must carry the align-granted ancestors beside the roots (from the fresh pre-persist read)"
        );
        assert!(
            production.contains("session_workspace_keychain(pinvou_session_id);"),
            "the fresh pre-persist keychain re-read must exist (mid-spawn align commits are not reverted)"
        );
    }

    #[test]
    fn acp_recovery_rejects_incomplete_or_mismatched_state() {
        let state = json!({
            "pinvouSessionId": "pinvou-session",
            "adapter": {
                "agentId": "claude",
                "package": CLAUDE_ACP_PACKAGE,
            },
            "session": {},
        });
        assert!(
            acp_recovery_record(
                "pinvou-session",
                AgentBackend::ClaudeAcp,
                &state,
                PathBuf::from("/tmp/pinvou-project"),
                Path::new("/tmp/pinvou-session-workspace"),
            )
            .is_err()
        );
        let mismatched = json!({
            "pinvouSessionId": "pinvou-session",
            "adapter": {
                "agentId": "claude",
                "package": CLAUDE_ACP_PACKAGE,
            },
            "session": { "session_id": "claude-session" },
        });
        assert!(
            acp_recovery_record(
                "pinvou-session",
                AgentBackend::KimiAcp,
                &mismatched,
                PathBuf::from("/tmp/pinvou-project"),
                Path::new("/tmp/pinvou-session-workspace"),
            )
            .is_err()
        );
    }

    #[test]
    fn permission_key_is_scoped_to_session() {
        assert_ne!(
            permission_key("session-a", "tool-1"),
            permission_key("session-b", "tool-1")
        );
    }

    #[test]
    fn elicitation_key_is_scoped_and_prefers_tool_call_id() {
        assert_ne!(
            elicitation_key("session-a", "input-1"),
            elicitation_key("session-b", "input-1")
        );
        assert_eq!(
            elicitation_id_for(&json!({ "toolCallId": "request-user-input-1" })),
            "request-user-input-1"
        );
        assert!(elicitation_id_for(&json!({})).starts_with("elicitation-"));
    }

    #[test]
    fn advertises_form_elicitation_to_codex_acp() {
        let value = serde_json::to_value(codex_client_capabilities()).unwrap();
        assert_eq!(value["elicitation"]["form"], json!({}));
        assert!(value["elicitation"].get("url").is_none());
    }

    #[test]
    fn sidecar_startup_recovery_restores_backfills_and_cleans_leftovers() {
        let root = std::env::temp_dir().join(format!(
            "pinvou3-sidecar-startup-recovery-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("session-agents.json");
        // 写入一个已绑定的原生代码会话（索引 + sidecar）。
        let writer = SessionAgentStore::for_test(path.clone());
        writer
            .bind_code_native_session(
                "code-1",
                CodexWorkspaceKind::Project,
                Some(root.clone()),
                Vec::new(),
            )
            .unwrap();
        // code-1's durable record exists on disk (any live session has one in
        // reality; the owner probe and the backfill gate only stat existence
        // and never parse content, so a stub file stands in for "alive").
        std::fs::write(root.join("sessions").join("code-1.json"), b"{}").unwrap();
        // 模拟辅助索引丢失。Round-43 review：恢复臂现在在 section 锁下重读
        // 磁盘索引，所以“索引丢失”的前提必须落在磁盘上（记录从索引文件中
        // 移除、权威 sidecar 保留），而不仅是空内存表——否则重载后记录仍在，
        // 恢复正确地早退。
        let mut raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        raw["sessions"]
            .as_object_mut()
            .expect("index sessions object")
            .remove("code-1");
        std::fs::write(&path, raw.to_string()).unwrap();
        let agents = SessionAgentStore::for_test(path.clone());
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(
            summary,
            SidecarRecoverySummary {
                restored: 1,
                backfilled: 0,
                cleaned: 0,
                pruned_dead_entries: 0,
                cleaned_ghost_sidecars: 0
            }
        );
        assert!(agents.is_code_session("code-1"));
        assert_eq!(
            agents.get("code-1").workspace_path.as_deref(),
            Some(root.as_path())
        );
        // 索引完好时不再误报恢复信号。
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(summary, SidecarRecoverySummary::default());
        // sidecar 缺失（存量会话/绑定时写失败）时按索引回填自愈。
        let sidecar_path = root
            .join("sessions")
            .join("code-1")
            .join("code-session.json");
        std::fs::remove_file(&sidecar_path).unwrap();
        // Round-31 minor 5: seed the live owner the backfill's gate stats.
        std::fs::write(root.join("sessions").join("code-1.json"), b"{}").unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(
            summary,
            SidecarRecoverySummary {
                restored: 0,
                backfilled: 1,
                cleaned: 0,
                pruned_dead_entries: 0,
                cleaned_ghost_sidecars: 0
            }
        );
        assert!(sidecar_path.is_file());
        // ACP 会话的残留 sidecar：清理一次并如实计数，而不是每次启动报 degraded。
        agents
            .set_acp_workspace(
                "acp-1",
                AgentBackend::CodexAcp,
                CodexWorkspaceKind::Temporary,
                None,
                Vec::new(),
            )
            .unwrap();
        let leftover_dir = root.join("sessions").join("acp-1");
        std::fs::create_dir_all(&leftover_dir).unwrap();
        std::fs::write(
            leftover_dir.join("code-session.json"),
            serde_json::to_vec(&store::CodeSessionSidecar {
                version: 1,
                workspace_kind: CodexWorkspaceKind::Temporary,
                workspace_path: None,
                workspace_roots: Vec::new(),
                explicit_ancestor_roots: Vec::new(),
                bound_at: None,
            })
            .unwrap(),
        )
        .unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(
            summary,
            SidecarRecoverySummary {
                restored: 0,
                backfilled: 0,
                cleaned: 1,
                pruned_dead_entries: 0,
                cleaned_ghost_sidecars: 0
            }
        );
        assert!(!leftover_dir.join("code-session.json").exists());
        assert_eq!(agents.get("acp-1").backend, AgentBackend::CodexAcp);
        // 残留已清理：再次启动扫描无任何动作。
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(summary, SidecarRecoverySummary::default());
        // Dead index entry: the index holds the entry but the durable record
        // (sessions/<id>.json) is gone — retention deletes records and dirs,
        // never the index. Boot must drop the entry together with its
        // sidecar dir instead of backfilling a sidecar that keeps the ghost
        // alive. dead-2.json is deliberately not created: a missing owner
        // record means "dead".
        agents
            .bind_code_native_session("dead-2", CodexWorkspaceKind::Temporary, None, Vec::new())
            .unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(
            summary,
            SidecarRecoverySummary {
                restored: 0,
                backfilled: 0,
                cleaned: 0,
                pruned_dead_entries: 1,
                cleaned_ghost_sidecars: 0
            }
        );
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(index["sessions"].get("dead-2").is_none());
        assert!(!root.join("sessions").join("dead-2").exists());
        // Dead-entry pruning must not touch live entries: code-1 stays a
        // code session, acp-1 stays ACP.
        assert!(agents.is_code_session("code-1"));
        assert_eq!(agents.get("acp-1").backend, AgentBackend::CodexAcp);
        // Ghost sidecar: no index record and no durable record (deletion
        // leftover). Restoring from it would only resurrect a ghost index
        // entry — the dir must be disposed without creating any index
        // record.
        let ghost_dir = root.join("sessions").join("ghost-1");
        std::fs::create_dir_all(&ghost_dir).unwrap();
        std::fs::write(
            ghost_dir.join("code-session.json"),
            serde_json::to_vec(&store::CodeSessionSidecar {
                version: 1,
                workspace_kind: CodexWorkspaceKind::Temporary,
                workspace_path: None,
                workspace_roots: Vec::new(),
                explicit_ancestor_roots: Vec::new(),
                bound_at: None,
            })
            .unwrap(),
        )
        .unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(
            summary,
            SidecarRecoverySummary {
                restored: 0,
                backfilled: 0,
                cleaned: 0,
                pruned_dead_entries: 0,
                cleaned_ghost_sidecars: 1
            }
        );
        assert!(!ghost_dir.exists());
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(index["sessions"].get("ghost-1").is_none());
        assert!(!agents.is_code_session("ghost-1"));
        // Ghost convergence must not depend on a readable sidecar: a dead
        // owner's dir with a corrupt code-session.json (crash of a
        // pre-atomic-write build, disk damage) is disposed too, instead of
        // logging a parse error on every boot forever.
        let corrupt_dir = root.join("sessions").join("corrupt-1");
        std::fs::create_dir_all(&corrupt_dir).unwrap();
        std::fs::write(corrupt_dir.join("code-session.json"), b"{not json").unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(
            summary,
            SidecarRecoverySummary {
                restored: 0,
                backfilled: 0,
                cleaned: 0,
                pruned_dead_entries: 0,
                cleaned_ghost_sidecars: 1
            }
        );
        assert!(!corrupt_dir.exists());
        let index: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(index["sessions"].get("corrupt-1").is_none());
        assert!(!agents.is_code_session("corrupt-1"));
        // A live ACP session's normal dir shape: session data under
        // sessions/<id>/ with NO code-session.json (ACP bindings never write
        // one). The ACP-leftover branch must stay silent for it — no cleaned
        // count, no log — and the dir must survive. Before the count was
        // gated on an actual removal, this shape fired a false "removed
        // leftover sidecar" report on every boot for every ACP session.
        agents
            .set_acp_workspace(
                "acp-live",
                AgentBackend::CodexAcp,
                CodexWorkspaceKind::Temporary,
                None,
                Vec::new(),
            )
            .unwrap();
        let acp_live_dir = root.join("sessions").join("acp-live");
        std::fs::create_dir_all(&acp_live_dir).unwrap();
        std::fs::write(acp_live_dir.join("events.jsonl"), b"{}").unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(summary, SidecarRecoverySummary::default());
        assert!(acp_live_dir.is_dir());
        assert!(acp_live_dir.join("events.jsonl").is_file());
        // A dead owner's bare dir (no sidecar — crash between durable-record
        // deletion and dir removal): the ghost branch removes nothing, so it
        // must count and log nothing; otherwise the report would repeat on
        // every boot forever. The dir holding other content survives
        // untouched.
        let bare_dead_dir = root.join("sessions").join("bare-dead");
        std::fs::create_dir_all(&bare_dead_dir).unwrap();
        std::fs::write(bare_dead_dir.join("events.jsonl"), b"{}").unwrap();
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(summary, SidecarRecoverySummary::default());
        assert!(bare_dead_dir.is_dir());
        assert!(bare_dead_dir.join("events.jsonl").is_file());
        // Ghosts fully converged: a second boot scan is a no-op.
        let summary = restore_code_native_sessions_from_sidecars(&agents);
        assert_eq!(summary, SidecarRecoverySummary::default());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 官方脚本目标路径的坏残留判定：非空文件存在但探测未解析到它（或解析到
    /// 别的路径）都算残留；探测解析到同一路径、空目录、目标不存在则不算。
    #[test]
    fn stale_official_target_detects_broken_residual() {
        let root = std::env::temp_dir().join(format!(
            "pinvou3-acp-stale-target-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let target = root.join("claude");
        std::fs::write(&target, "not a real binary").unwrap();
        // 探测没解析到任何路径 → 坏残留。
        assert!(stale_official_target(&target, None));
        // 探测解析到另一份拷贝 → 该路径文件仍是不可用残留。
        assert!(stale_official_target(
            &target,
            Some(Path::new("/elsewhere/claude"))
        ));
        // 探测解析到同一路径（版本可用）→ 正常安装，不拦截。
        assert!(!stale_official_target(&target, Some(&target)));
        // 0 字节半成品（下载中断）→ 坏残留。
        let empty = root.join("kimi");
        std::fs::write(&empty, "").unwrap();
        assert!(stale_official_target(&empty, None));
        // 目录占据文件路径（脚本失败遗留）→ 挡住脚本写入，坏残留。
        let dir = root.join("codex");
        std::fs::create_dir_all(&dir).unwrap();
        assert!(stale_official_target(&dir, None));
        // 目标不存在 → 全新安装，不拦截。
        assert!(!stale_official_target(&root.join("absent"), None));

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Production-wiring probe (review #463 round-14 R2): every behavioral
    /// test injects a hand-copied closure (FakeRebindEntry mirrors the reads
    /// by hand), so dropping `prompt_pending` from the PRODUCTION closures —
    /// the exact round-13 change — leaves every test green. AcpSession holds
    /// a live connection and child process and cannot be unit-constructed,
    /// so pin the reads in the production bodies — the layer the
    /// pure-predicate pins cannot cover.
    fn production_body<'a>(src: &'a str, signature: &str) -> &'a str {
        let start = src.find(signature).expect("production fn must exist");
        let rest = &src[start + signature.len()..];
        // End at the next fn ITEM, not the next `pub ` token (review #463
        // round-17 SF-3): a `pub(crate)`/`pub(super)` item would otherwise
        // extend the span past the function under test, silently diluting
        // (and eventually neutralizing) the contains-assertions.
        let end = [
            "\n    pub ",
            "\n    pub(crate) ",
            "\n    pub(super) ",
            "\n    ///",
        ]
        .iter()
        .filter_map(|marker| rest.find(marker))
        .min()
        .map_or(src.len(), |offset| start + signature.len() + offset);
        &src[start..end]
    }

    #[test]
    fn rebind_acp_production_closures_read_prompt_pending() {
        let src = include_str!("mod.rs");
        // Round-26 MAJOR-3: cut at the test module exactly like projects.rs's
        // `production_source` (round-18) — an unanchored find over the WHOLE
        // file lands on this probe's own string argument once the production
        // function is deleted or renamed, and the span then contains the
        // probe's own assertion text, which can never fail.
        let src = &src[..src
            .find("#[cfg(test)]\nmod tests {")
            .expect("the test module marker must exist")];
        let fence = production_body(src, "pub async fn rebind_blocking_sessions");
        assert!(
            fence.contains("prompt_pending"),
            "the fence must count a resolved-but-unadmitted prompt as busy",
        );
        let take = production_body(src, "pub async fn evict_if_idle_for_rebind");
        assert!(
            take.contains("prompt_pending"),
            "the eviction recheck must count a resolved-but-unadmitted prompt",
        );
        assert!(
            take.contains("idle_for()"),
            "the eviction recheck must include the recent-activity window",
        );
    }

    /// Declared adapter versions must match their bundled pins.
    ///
    /// `CLAUDE_ACP_VERSION` is written to session `acp-state.json` as
    /// `adapter.version`; if it lags the bridge pin, persisted diagnostics lie.
    #[test]
    fn forkguard_declared_adapter_versions_match_the_bridge_pin() {
        let manifest = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/codex-bridge-runtime/package.json"
        ))
        .expect("read the bridge runtime manifest");
        let manifest =
            serde_json::from_str::<Value>(&manifest).expect("parse the bridge runtime manifest");
        let dependencies = &manifest["dependencies"];
        let codex_pinned = dependencies[CODEX_ACP_PACKAGE]
            .as_str()
            .expect("codex-acp pin");
        let claude_pinned = dependencies[CLAUDE_ACP_PACKAGE]
            .as_str()
            .expect("claude-agent-acp pin");
        assert_eq!(
            codex_pinned, CODEX_ACP_ADAPTER_VERSION,
            "CODEX_ACP_ADAPTER_VERSION must match the bundled codex-acp pin"
        );
        assert_eq!(
            claude_pinned, CLAUDE_ACP_VERSION,
            "CLAUDE_ACP_VERSION must match the bundled claude-agent-acp pin"
        );

        let prepare = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/prepare-codex-bridge-runtime.sh"
        ))
        .expect("read the bridge runtime script");
        assert!(
            prepare.contains(&format!(
                "CODEX_ACP_VERSION=\"{CODEX_ACP_ADAPTER_VERSION}\""
            )),
            "prepare-codex-bridge-runtime.sh must pin the same Codex adapter version"
        );
        assert!(
            prepare.contains(&format!("CLAUDE_ACP_VERSION=\"{CLAUDE_ACP_VERSION}\"")),
            "prepare-codex-bridge-runtime.sh must pin the same adapter version"
        );

        let lock = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../scripts/codex-bridge-runtime/package-lock.json"
        ))
        .expect("read the bridge runtime lockfile");
        let lock = serde_json::from_str::<Value>(&lock).expect("parse the bridge lockfile");
        let claude_sdk_pinned =
            lock["packages"]["node_modules/@anthropic-ai/claude-agent-sdk"]["version"]
                .as_str()
                .expect("claude-agent-sdk lock pin");
        assert!(
            prepare.contains(&format!("CLAUDE_SDK_VERSION=\"{claude_sdk_pinned}\"")),
            "prepare-codex-bridge-runtime.sh must match the locked Claude SDK version"
        );
        // A hand-stale lock must not pass while the manifest pins a newer
        // adapter: the installed `node_modules` entry is what actually runs.
        let codex_locked =
            lock["packages"]["node_modules/@agentclientprotocol/codex-acp"]["version"]
                .as_str()
                .expect("codex-acp lock pin");
        assert_eq!(
            codex_locked, CODEX_ACP_ADAPTER_VERSION,
            "the lockfile must pin the declared codex-acp version"
        );
        let claude_locked = lock["packages"]["node_modules/@agentclientprotocol/claude-agent-acp"]
            ["version"]
            .as_str()
            .expect("claude-agent-acp lock pin");
        assert_eq!(
            claude_locked, CLAUDE_ACP_VERSION,
            "the lockfile must pin the declared claude-agent-acp version"
        );
    }

    #[tokio::test]
    async fn forkguard_permission_take_releases_lock_and_resets_activity() {
        let pending = Mutex::new(HashMap::new());
        let activity = stall::new_activity_clock();
        *activity.lock() = Instant::now() - stall::STALL_CANCEL_AFTER;
        let key = permission_key("session-1", "tool-1");
        let (response_tx, _response_rx) = oneshot::channel();
        pending.lock().await.insert(
            key.clone(),
            PendingPermission {
                view: CodexAcpPendingPermission {
                    session_id: "session-1".to_string(),
                    tool_call_id: "tool-1".to_string(),
                    request: Value::Null,
                },
                option_ids: vec!["allow".to_string()],
                activity: activity.clone(),
                generation: 1,
                response_tx,
            },
        );

        assert!(
            take_pending_permission(&pending, key.clone(), "deny")
                .await
                .is_err(),
            "an unknown option must be rejected"
        );
        assert!(
            pending.lock().await.contains_key(&key),
            "a rejected option must leave the request pending"
        );

        let request = take_pending_permission(&pending, key, "allow")
            .await
            .expect("the declared option should remove the request");
        assert!(
            pending.try_lock().is_ok(),
            "the helper must return without retaining the pending-map lock"
        );
        assert!(
            stall::quiet_for(&activity) < stall::STALL_NOTICE_AFTER,
            "removing a user decision must reset the stall clock immediately"
        );
        drop(request);
    }

    /// A late closer must not close another turn.
    ///
    /// After watchdog or Stop settlement releases `busy`, the user may start a
    /// new turn before the abandoned prompt fails. An unconditional timing close
    /// would then pop the new session-level entry, disable active-turn guards,
    /// and attach the old terminal status to the new turn.
    #[test]
    fn forkguard_late_close_does_not_finish_the_next_timing_turn() {
        crate::platform::test_support::with_temp_home("acp-late-close-test", || {
            let session_id = "acp-late-close-test";
            let busy = AtomicBool::new(true);
            crate::features::assistant::timing::start_turn(session_id);
            assert!(!finalize_claimed_turn(&busy, false, || {
                crate::features::assistant::timing::finish_turn(
                    session_id,
                    "Failed",
                    Some("ACP Agent: x"),
                );
            }));
            assert!(
                busy.load(Ordering::Acquire),
                "a loser of the old turn claim must not release the new turn's busy flag"
            );
            assert!(
                crate::features::assistant::timing::has_queued_active_turn(session_id),
                "a loser of the turn claim must not close timing"
            );
            assert!(finalize_claimed_turn(&busy, true, || {
                assert!(
                    busy.load(Ordering::Acquire),
                    "settlement order must be claim -> timing -> busy"
                );
                crate::features::assistant::timing::finish_turn(
                    session_id,
                    "Failed",
                    Some("ACP Agent: x"),
                );
            }));
            assert!(!busy.load(Ordering::Acquire));
            assert!(
                !crate::features::assistant::timing::has_queued_active_turn(session_id),
                "the claimant owns settlement"
            );
            crate::features::assistant::timing::clear_session(session_id);
        });
    }

    #[test]
    fn forkguard_cancel_settle_is_bound_to_runtime_and_turn() {
        let runtime_a = Arc::new(());
        let runtime_b = Arc::new(());
        assert!(cancel_settle_matches(
            Some(&runtime_a),
            &runtime_a,
            Some("turn-a"),
            "turn-a",
        ));
        assert!(!cancel_settle_matches(
            Some(&runtime_a),
            &runtime_a,
            Some("turn-b"),
            "turn-a",
        ));
        assert!(!cancel_settle_matches(
            Some(&runtime_b),
            &runtime_a,
            Some("turn-a"),
            "turn-a",
        ));
        assert!(!cancel_settle_matches::<()>(
            None,
            &runtime_a,
            Some("turn-a"),
            "turn-a",
        ));
    }

    #[test]
    fn forkguard_stall_ladder_stops_after_turn_ownership_changes() {
        assert!(stall_guard_owns_turn(Some("turn-a"), "turn-a"));
        assert!(
            !stall_guard_owns_turn(None, "turn-a"),
            "a turn settled by the Stop fallback no longer owns the ladder"
        );
        assert!(
            !stall_guard_owns_turn(Some("turn-b"), "turn-a"),
            "an abandoned prompt future must not act on the next turn"
        );
    }
}
