//! 工具市场管理器 — 管理 MCP 工具的安装/卸载/状态查询。
//!
//! 每个工具是一个 MCP server，元数据定义在 `manifest.json`。
//! 安装状态持久化在 `~/.pinvou3/marketplace/installed.json`。
//! 安装/卸载时同步修改 `~/.pinvou3/bundle/mcp.json`。
//!
//! 本模块是 facade:把原本 2600+ 行的 god-module 按职责拆成子模块,
//! 对外 pub 面通过 `pub use` 保持不变。
//!
// architecture-guard: allow-target-cfg -- fail-closed regression tests for unreadable state files need an unreadable (0o555 directory / 0o000 file) fixture; test-only inline cfg(unix)+PermissionsExt (same exemption precedent as package_export.rs, review #455 R9-M5); a real open() probe guards against running as root, Windows is covered by link checks.
//!
//! - `types`      — data types such as manifest/info
//! - `secrets`    — 密钥/凭证助手 + MarketplaceManager 的 secret 读写方法
//! - `validation` — 远程 MCP 连接校验
//! - `migration`  — mcp.json 旧版明文密钥迁移
//! - `connectors` — connector 注册/注销(含拆分后的 add_to_mcp_json remote/local 分支)

mod connectors;
// pub(crate) 仅为让 sibling feature(runtime_bundle)的 boot 写方跨进程回归测试
// 取到 lock_path_for/process_mutex_for 测试钩子;模块内条目各自保持原可见性。
pub(crate) mod file_lock;
mod migration;
mod python_dependencies;
mod secrets;
mod types;
mod validation;

pub(crate) use connectors::{mcp_json_unparseable, with_mcp_json_lock, write_json_pretty};

// PR #302 WIP 拆分的子模块（main 的 Wave 2 没有接这块）—— 需要补 mod 声明。
pub mod actions;
pub mod builtin;
pub mod bundle;
pub mod mcp_catalog;
pub mod package_export;
pub mod plugin_import;
pub mod recycle_bin;
pub mod scope;
pub mod skill_marketplace;
pub mod store;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::platform::credential_store::{CredentialStore, SystemCredentialStore};
use crate::platform::filesystem::{read_private_data_file, read_private_data_file_bytes};
use crate::platform::paths;

/// installed.json, mcp.json, and managed Python environment liveness share one transaction
/// domain. Install, uninstall, and startup repair must take this lock before reading committed
/// state so cleanup never acts on a stale snapshot.
///
/// Lock order vs the scope file's cross-process lock (`scope::`
/// `disabled_bundles_lock_path()`, held via `file_lock::with_file_lock`):
/// the only
/// permitted nesting is TRANSACTION → FILE (e.g. uninstall's state cleanup
/// re-enters the scope file lock). The reverse order is forbidden: scope
/// read/write paths (DenyAll resolution, save_disabled_bundles_for) must
/// never acquire this lock while holding FILE — corrupt installed.json
/// recovery on the read path is therefore read-only (no persist, no
/// transaction lock; see `try_installed_ids`), and the persisting recovery
/// runs inline only inside callers that already hold TRANSACTION
/// (`try_installed_ids_for_writer`), never by re-acquiring it (std Mutex is
/// not reentrant — round-11 B1).
///
/// Scope of the claim (round-13 m5): this settles **only** the
/// TRANSACTION↔FILE edge. The TRANSACTION↔import_lock pairing (round-4
/// review R4-1): the uninstall and Python-repair-downgrade companion sweeps
/// no longer take per-id import locks under the transaction — the physical
/// sweep is deferred past the transaction scope
/// (`teardown_deferred_companion_skills`), so the companion teardown's order
/// is the skill lane's own (import_lock → market write lock). This also
/// dissolves the R14-minor same-instance inversion (cleanup's
/// `uninstall(X)` under TRANSACTION vs `restore_plugin(X)` holding
/// import_lock(X) waiting on TRANSACTION). Residuals of the pairing: (a)
/// `restore_plugin` and `import_plugin_package` hold import_lock across
/// `install_upload` → TRANSACTION — that is the same import_lock-first
/// direction the import lane already documents, not an inversion; (b) the
/// retired-tool residue sweep in runtime_bundle/platform/extraction.rs holds
/// import_lock(tool) AND its own `MarketplaceWriteLock` across
/// `uninstall_leased`, so the deferred companion sweep still runs inside a
/// caller-held market write lock there — a startup-only residual (retired
/// catalog tool + residue manifest declaring companions + concurrent
/// same-companion skill import) that needs either extraction.rs releasing
/// its market lock before the uninstall or a lock-skipping skill-lane entry
/// (`uninstall_locked` is module-private in skill_marketplace.rs); both are
/// outside this file. This doc must not be cited as proof of a settled
/// global lock order.
///
/// Cross-process marketplace write lock (`.imports.lock`, round-52 review
/// M1): this lock sits ABOVE the transaction lock, and the order is uniform.
/// Every transaction entry that can reach a market mutator inside its
/// critical section (`install_inner` → `release_package`; `uninstall` →
/// companion skill uninstall + `recycle_package` + its own
/// `remove_dir_all`; `repair_*` → the downgrade pass's `recycle_package` +
/// `ensure_package_released`; `reconcile` → `rebuild_local_mcp_entry` →
/// `release_package`) takes `MarketplaceWriteLock` BEFORE acquiring this
/// mutex; import (`import_plugin_package`) holds it across `install_upload`
/// for the same reason. The reverse (taking the file lock while holding
/// this mutex) would let a flock holder waiting on this mutex and this
/// holder's reentrant join wait on the flock deadlock each other — the
/// round-51 shape fixed in round-52. Same-thread re-acquisition joins the
/// held exclusion by depth (flock is per-fd); other threads queue on the
/// in-process section, other processes on the flock.
///
/// Cross-process file locks (#521, `file_lock.rs`): the marketplace state
/// files' combined locks (`bundles.lock` / `recycle-bin.lock` / `mcp.lock`,
/// each in-process mutex + OS flock) nest strictly BELOW this lock — install,
/// uninstall, and restore hold TRANSACTION (or import_lock) and enter them
/// inside it — and the file-lock sections themselves never acquire this lock
/// or each other, so they are leaves in the global order (the full acyclic
/// order, including the scope lock's edge onto `bundles.lock` — an edge from
/// #517, which lands separately from the branch carrying this doc — is
/// documented in `file_lock.rs`'s module docs).
static MARKETPLACE_TRANSACTION_LOCK: Mutex<()> = Mutex::new(());

/// mcp.json server keys owned by the engine boot path (`runtime_bundle`'s
/// `ensure_builtin_mcp_servers` upserts `pinvou3`, removes the legacy `pinvou` key and
/// historical browser-wrapper residue). Startup reconciliation must never read, repair,
/// or overwrite them; the reconcile enforces this at two levels (installed-tool ids and
/// per-remote-server names). Marketplace installs have no symmetric guard — a custom
/// tool id colliding with these keys is rejected by nothing — so "never write" holds by
/// registry convention, not by enforcement. Keep in sync with
/// `ensure_builtin_mcp_servers`: the lockstep is enforced by two tests that cannot
/// both be satisfied while the set and the engine's real write footprint disagree —
/// the engine-side footprint is pinned by
/// `ensure_builtin_mcp_servers_touches_only_engine_owned_keys` in runtime_bundle/platform
/// against *this constant* (an engine-side key added without updating it turns red),
/// and this exact set is pinned on the marketplace side by
/// `engine_owned_mcp_server_keys_are_exactly_the_engine_footprint`. (ensure_builtin
/// also runs `refresh_mcp_python_commands`, which may rewrite the python command of
/// any entry; that self-heal is complementary and outside this key-set footprint.)
pub(crate) const ENGINE_OWNED_MCP_SERVER_KEYS: &[&str] = &["pinvou3", "pinvou", "browser"];

/// Back up a corrupt JSON config file next to itself as `<stem>.<epoch>`,
/// skipping the write when an existing backup already holds identical bytes —
/// a persistent parse failure must never mint one copy per boot. Shared by
/// `mcp.json` (reconcile loaders) and `installed.json` (registry recovery).
///
/// The backup goes through the platform's private atomic write, not bare
/// `fs::write`: a corrupt mcp.json may still hold pre-migration plaintext
/// credentials (a file that fails to parse is exactly one the plaintext
/// migration never reached), so the copy is created owner-only 0600 directly
/// (no umask window; that bit-level mode is the POSIX expression — Windows
/// delegates the same privacy to the per-user profile ACL) — bare
/// `fs::write` lands 0644 per umask, more exposed than the live file. The
/// copies are never garbage-collected (no reader, no cleaner anywhere) —
/// removal is a manual decision, which is also why they must stay private.
pub(super) fn backup_corrupt_json_file(path: &std::path::Path, stem: &str, content: &str) {
    let Some(parent) = path.parent() else {
        return;
    };
    let prefix = format!("{stem}.");
    if let Ok(entries) = std::fs::read_dir(parent) {
        let identical_backup_exists = entries.flatten().any(|entry| {
            entry.file_name().to_string_lossy().starts_with(&prefix)
                // Skip non-regular siblings before reading —
                // a planted FIFO named like a backup would otherwise block
                // this scan on the corrupt-recovery path. `file_type` does
                // not follow symlinks, so a symlink sibling is skipped too
                // (an extra evidence copy at worst, never a lost one).
                && entry.file_type().is_ok_and(|t| t.is_file())
                && std::fs::read(entry.path()).is_ok_and(|bytes| bytes == content.as_bytes())
        });
        if identical_backup_exists {
            return;
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| format!("{}-{:09}", d.as_secs(), d.subsec_nanos()))
        .unwrap_or_else(|_| "0-000000000".to_string());
    // 秒级时间戳会让同一秒内出现的第二份不同内容坏文件覆盖第一份备份；纳秒
    // 后缀保证每次真实落盘都是新名字。幂等仍由上面的全前缀同字节去重保证：
    // 持续解析失败不会每次启动都翻倍备份。
    let backup = parent.join(format!("{prefix}{ts}"));
    if let Err(e) = crate::platform::filesystem::atomic_write_private(&backup, content.as_bytes()) {
        log::warn!(
            "[marketplace] failed to backup corrupt {stem} to {}: {e}",
            backup.display()
        );
    }
}

/// A freshly written journal on Windows can be briefly held by antivirus or indexer
/// processes, so the commit removal retries before failing — escalating a
/// self-healing transient hold into Integrity (which blocks every assistant startup) would be disproportionate (review 2026-08-28).
const JOURNAL_REMOVE_ATTEMPTS: usize = 3;
const JOURNAL_REMOVE_RETRY_DELAY: Duration = Duration::from_millis(120);

/// The corrupt/unreadable-installed.json recovery is reachable
/// from every policy read (the DenyAll expansion runs per turn on the hot
/// path, `recover_corrupt_installed` under the transaction lock) while the
/// file stays broken — its notices must log once per process, not one line
/// per read. Deliberately never resets (the degrade-once latch convention;
/// recovery correctness is unaffected), and shared with scope.rs's DenyAll
/// fallback warn so both reporters of the same condition honor one latch.
static INSTALLED_RECOVERY_LOGGED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn log_installed_recovery_once(message: String) {
    if !INSTALLED_RECOVERY_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log::warn!("{message}");
    }
}

#[cfg(test)]
static FAIL_NEXT_INSTALLED_WRITE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Generic reset guard for fault-injection flags: auto-clears on scope exit
/// (including panic unwind, early failure before the target path, or an
/// unconsumed injection) so the flag cannot leak into later tests (it once
/// leaked when install failed before save_installed and broke unrelated
/// cases). All injection points share this guard
/// (review #455: the verbatim-duplicated guard structs merged into one).
#[cfg(test)]
pub(crate) struct FailpointResetGuard(&'static std::sync::atomic::AtomicBool);

#[cfg(test)]
impl Drop for FailpointResetGuard {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

#[cfg(test)]
pub(crate) fn arm_failpoint(flag: &'static std::sync::atomic::AtomicBool) -> FailpointResetGuard {
    flag.store(true, std::sync::atomic::Ordering::SeqCst);
    FailpointResetGuard(flag)
}

#[cfg(test)]
pub(crate) fn fail_next_installed_write_for_test() -> FailpointResetGuard {
    arm_failpoint(&FAIL_NEXT_INSTALLED_WRITE)
}

#[cfg(test)]
static FAIL_NEXT_JOURNAL_REMOVAL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Same pattern as the installed-write failure injection: if a failure (or
/// panic) hits after the call site sets the flag but before begin(..) is
/// reached, the flag auto-clears and no longer leaks into unrelated cases
/// (review #445 P2).
#[cfg(test)]
pub(crate) fn fail_next_journal_removal_for_test() -> FailpointResetGuard {
    arm_failpoint(&FAIL_NEXT_JOURNAL_REMOVAL)
}

#[cfg(test)]
static FAIL_NEXT_MANAGED_DEPENDENCY_INSTALL: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(test)]
pub(crate) fn fail_next_managed_dependency_install_for_test() -> FailpointResetGuard {
    arm_failpoint(&FAIL_NEXT_MANAGED_DEPENDENCY_INSTALL)
}

#[cfg(test)]
pub(crate) fn managed_dependency_install_failure_pending_for_test() -> bool {
    FAIL_NEXT_MANAGED_DEPENDENCY_INSTALL.load(std::sync::atomic::Ordering::SeqCst)
}

// #581's dedicated `FailNextInstalledWriteGuard` (issue #528: the armed flag
// must disarm on drop, including panics) is intentionally NOT merged: this
// branch's generic `arm_failpoint`/`FailpointResetGuard` (round-20 minor 6)
// already provides exactly that drop-guard semantics for every injection
// point, and `fail_next_installed_write_for_test` below routes through it.
// #581's strengthened assertions (`error.contains("installed.json")` — an
// earlier-stage failure must not pass as the injected rollback path) ARE
// preserved at the merged call sites.

#[cfg(test)]
static TEST_TRUSTED_DEPENDENCY_MANIFESTS: std::sync::LazyLock<
    Mutex<std::collections::HashMap<String, ToolManifest>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

#[cfg(test)]
#[derive(Clone)]
struct InstallPause {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::Arc<(Mutex<bool>, std::sync::Condvar)>,
    tool_id: Option<String>,
}

#[cfg(test)]
impl InstallPause {
    fn new() -> (Self, std::sync::mpsc::Receiver<()>) {
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        (
            Self {
                entered: entered_tx,
                release: std::sync::Arc::new((Mutex::new(false), std::sync::Condvar::new())),
                tool_id: None,
            },
            entered_rx,
        )
    }

    fn arm(&self) {
        *INSTALL_PAUSE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(self.clone());
    }

    fn arm_for_tool(&self, tool_id: &str) {
        let mut pause = self.clone();
        pause.tool_id = Some(tool_id.to_string());
        *INSTALL_PAUSE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(pause);
    }

    fn release(&self) {
        let (lock, cvar) = &*self.release;
        *lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        cvar.notify_all();
    }
}

#[cfg(test)]
static INSTALL_PAUSE: Mutex<Option<InstallPause>> = Mutex::new(None);

/// Serializes tests that arm the process-global `INSTALL_PAUSE` slot so parallel
/// pause tests cannot overwrite or clear one another's registration.
#[cfg(test)]
static INSTALL_PAUSE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
fn pause_install_after_environment_for_test(tool_id: &str) {
    let pause = INSTALL_PAUSE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(pause) = pause {
        if pause
            .tool_id
            .as_deref()
            .is_some_and(|target| target != tool_id)
        {
            return;
        }
        let _ = pause.entered.send(());
        let (lock, cvar) = &*pause.release;
        let mut released = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !*released {
            let now = std::time::Instant::now();
            if now >= deadline {
                break;
            }
            let (guard, _) = cvar
                .wait_timeout(released, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            released = guard;
        }
    }
}

#[cfg(test)]
type LandingLeaseParkSlot = (
    String,
    std::sync::mpsc::Sender<String>,
    std::sync::mpsc::Receiver<()>,
);

/// Test-only handshake slot for deterministic landing-lease race tests.
#[cfg(test)]
static LANDING_LEASE_PARK: Mutex<Option<LandingLeaseParkSlot>> = Mutex::new(None);

/// Test-only deterministic handshake placed immediately before a caller blocks
/// on the per-tool landing lease (after the manifest/material pre-check or
/// repair Phase-1a pre-pass). No-op outside tests so production ordering is
/// unchanged.
fn test_park_before_landing_lease(_tool_id: &str) {
    #[cfg(test)]
    {
        let mut slot = LANDING_LEASE_PARK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let matches = slot
            .as_ref()
            .is_some_and(|(target, _, _)| target == _tool_id);
        if matches {
            let (_, reached, release) = slot.take().expect("matched park slot must exist");
            drop(slot);
            let _ = reached.send(_tool_id.to_string());
            let _ = release.recv();
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct MarketplaceStateSnapshot {
    installed: Option<Vec<u8>>,
    mcp: Option<Vec<u8>>,
}

fn marketplace_transaction_journal() -> PathBuf {
    paths::pinvou3_home()
        .join("marketplace")
        .join("state-transaction.json")
}

/// Quarantines the **raw bytes** of a corrupt state file into a `<name>.corrupt.<ts>`
/// sidecar copy (the original file is not deleted) for manual recovery; the
/// caller then degrades and self-heals per its own strategy. installed.json
/// and disabled_bundles.json share this entry point (review #455: the two
/// used to be near-verbatim duplicates).
/// The input is bytes rather than a string (review #455 R7-M1): quarantining
/// non-UTF-8 corruption through a lossy string leaves a mojibake copy and makes
/// one-byte repair impossible — the copy must be byte-for-byte equal to the
/// original file. Quarantine failure propagates as Err: the caller must not
/// proceed to overwrite the original file — under ENOSPC-like conditions
/// "quarantine failed but overwrite anyway" would destroy recoverable corrupt
/// bytes for good (review #455 R5-m4).
pub(crate) fn quarantine_corrupt_state_file(path: &Path, content: &[u8]) -> Result<(), String> {
    let Some(parent) = path.parent() else {
        return Err(format!(
            "quarantine target has no parent: {}",
            path.display()
        ));
    };
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return Err(format!(
            "quarantine target has no valid file name: {}",
            path.display()
        ));
    };
    // Nanosecond resolution: when GUI and headless hosts share one home, a
    // second-granularity stamp would let a same-second second quarantine
    // overwrite the first copy (same precedent as quarantine_marketplace_journal).
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        // A pre-epoch clock must not collapse every backup onto `.corrupt.0`
        // — and with the no-sibling rule below, even a collapsed stamp can
        // never overwrite an existing copy, so a constant fallback is fine.
        .unwrap_or(1);
    // No-sibling rule (round-11 M2): if any `{name}.corrupt.*` copy already
    // exists, skip writing a new one — repeated reads of a file whose
    // recovery cannot complete (unverifiable mcp.json, failing save) must not
    // accumulate timestamped copies. One preserved copy is enough for manual
    // recovery; deleting it re-arms the quarantine. Only a
    // non-empty REGULAR file counts as a preserved copy — a stray empty file
    // or a planted directory with the prefix is not evidence, and treating it
    // as one would skip the quarantine and let the caller overwrite the
    // genuinely corrupt original with nothing preserved. A real copy is
    // always write_atomic output (non-empty), so this cannot double-write
    // over a legitimate copy.
    // EXCEPT when the corrupt content itself is empty —
    // its legitimate copy is a zero-byte file too, so under the strict rule
    // every read of a persistently-unrecoverable empty file would write
    // another zero-byte copy without bound. For empty content there are no
    // bytes to preserve, so any prefixed regular file counts and the
    // accumulation stops; for non-empty content the strict rule stands.
    let sibling_prefix = format!("{name}.corrupt.");
    let empty_content = content.is_empty();
    if let Ok(entries) = std::fs::read_dir(parent) {
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&sibling_prefix)
                // One metadata() covers both predicates: a DirEntry's
                // metadata does not traverse symlinks (the same lstat
                // semantics the file_type() check had) and already carries
                // the length, so the second syscall bought nothing.
                && entry
                    .metadata()
                    .map(|m| m.is_file() && (m.len() > 0 || empty_content))
                    .unwrap_or(false)
            {
                return Ok(());
            }
        }
    }
    let backup = parent.join(format!("{name}.corrupt.{ts}"));
    // Atomic (tmp + rename): the no-sibling rule keeps at most one sidecar, so a
    // torn plain write here would permanently strand the only recoverable copy
    // (review #455 R15 minor 11).
    write_atomic_file(&backup, content).map_err(|error| {
        format!(
            "failed to quarantine corrupt {name} to {}: {error}",
            backup.display()
        )
    })
}

fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, String> {
    // Hardened read: these snapshots cover installed.json and
    // mcp.json — private-home consent-adjacent state — so the open must not
    // hang on a planted FIFO or follow a swapped symlink while the
    // transaction lock is held.
    match read_private_data_file_bytes(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Failed to read {}: {error}", path.display())),
    }
}

fn write_atomic_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("Failed to create {}: {error}", parent.display()))?;
    }
    // The app's platform private atomic write, not the foundation crate's
    // `deepseek_tui::utils::write_atomic`: a feature module must not reach
    // into the foundation's utils — the dependency direction is
    // features → platform/core. Both primitives are private-mode tmp+rename,
    // so the choice is behavior-neutral.
    crate::platform::filesystem::atomic_write_private(path, bytes)
        .map_err(|error| format!("Failed to write {}: {error}", path.display()))
}

fn restore_optional_file(path: &Path, content: &Option<Vec<u8>>) -> Result<(), String> {
    if let Some(bytes) = content {
        write_atomic_file(path, bytes)
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("Failed to remove {}: {error}", path.display())),
        }
    }
}

fn restore_marketplace_snapshot(snapshot: &MarketplaceStateSnapshot) -> Result<(), String> {
    // mcp.json 段走跨进程文件锁（#521）：journal 回滚/恢复是 mcp.json 的整文件
    // 写，只有它与并发写入器互斥，file_lock.rs「三个状态文件的全部临界区都过
    // 组合锁」的全称不变量才成立（TRANSACTION → mcp.lock，文档方向）。语义边界
    // （#521 评审披露，非锁可解）：锁只保证这次整文件写与并发写串行，不改变
    // 「按 begin 时的快照整文件还原」本身——跨进程下，快照之后对端已提交的写入
    // 会被这次还原覆盖，这是 journal 机制固有的整文件回滚语义。installed.json
    // 不在 #521 三文件之列，保持原样。
    with_mcp_json_lock(|| restore_optional_file(&paths::mcp_config_path(), &snapshot.mcp))?;
    restore_optional_file(
        &paths::pinvou3_home()
            .join("marketplace")
            .join("installed.json"),
        &snapshot.installed,
    )
}

fn remove_file_with_retry(path: &Path) -> Result<(), String> {
    let mut last_error: Option<std::io::Error> = None;
    for _attempt in 0..JOURNAL_REMOVE_ATTEMPTS {
        #[cfg(test)]
        if _attempt == 0
            && FAIL_NEXT_JOURNAL_REMOVAL.swap(false, std::sync::atomic::Ordering::SeqCst)
        {
            last_error = Some(std::io::Error::other(
                "test-injected journal removal failure",
            ));
            std::thread::sleep(JOURNAL_REMOVE_RETRY_DELAY);
            continue;
        }
        match std::fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                std::thread::sleep(JOURNAL_REMOVE_RETRY_DELAY);
            }
        }
    }
    Err(format!(
        "Failed to remove {} after {JOURNAL_REMOVE_ATTEMPTS} attempts: {}",
        path.display(),
        last_error
            .map(|error| error.to_string())
            .unwrap_or_else(|| "unknown error".to_string())
    ))
}

/// The journal only lives for milliseconds and both state files are atomic writes.
/// A corrupt or unrecoverable journal is quarantined instead of propagated: the retained on-disk state is at most half a transaction and the tool can
/// self-heal through a UI reinstall; blocking every assistant engine startup over it is disproportionate (review 2026-08-28).
fn quarantine_marketplace_journal(journal: &Path, reason: &str) -> Result<(), String> {
    let quarantine = journal.with_file_name(format!(
        "state-transaction.corrupt-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(1)
    ));
    std::fs::rename(journal, &quarantine).map_err(|error| {
        format!("Failed to quarantine Marketplace transaction journal ({reason}): {error}")
    })?;
    log::warn!(
        "[marketplace] quarantined marketplace transaction journal ({reason}) to {}",
        quarantine.display()
    );
    Ok(())
}

/// Windows 上商店路径（Preset 来源）安装的未受信依赖声明必须 fail-closed：
/// 这些声明没有可验证依赖锁、也绝不自动执行，静默跳过会装出缺依赖的坏工具。
/// 触达者是无内嵌 spec、但被 `available_tools` 列进商店的自定义/迁移磁盘工具
/// （内嵌预置的缺锁场景早已由依赖锁校验与 pip 兜底闸门 fail-closed）。其余
/// 平台维持 warn-skip（按日志提示自行安装）。抽成纯函数以便在非 Windows
/// 开发机上直接回归测试。
fn untrusted_preset_deps_error(
    tool_id: &str,
    source: &store::BundleSource,
    windows: bool,
) -> Option<String> {
    if windows && matches!(source, store::BundleSource::Preset) {
        Some(format!(
            "工具 '{tool_id}' 的 Python 依赖未经过 Windows 可验证依赖锁，无法从商店重装"
        ))
    } else {
        None
    }
}

fn recover_marketplace_transaction() -> Result<(), String> {
    let journal = marketplace_transaction_journal();
    let Some(bytes) = read_optional_file(&journal)? else {
        return Ok(());
    };
    let snapshot = match serde_json::from_slice::<MarketplaceStateSnapshot>(&bytes) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            quarantine_marketplace_journal(&journal, &format!("invalid journal: {error}"))?;
            return Ok(());
        }
    };
    if let Err(error) = restore_marketplace_snapshot(&snapshot) {
        quarantine_marketplace_journal(&journal, &format!("restore failed: {error}"))?;
        return Ok(());
    }
    remove_file_with_retry(&journal)
}

/// 「市场写锁 → 事务锁 → 日志恢复」前导的单一实现（原 install_inner /
/// uninstall_leased / repair_installed_python_tools_inner /
/// reconcile_installed_mcp_entries 五处逐字重复的前导）。
///
/// Dependency resolution/install runs BEFORE this transaction: `install_inner`
/// and `repair_installed_python_tools_inner` stage pip/wheel work outside the
/// lock (guarding prepared environments with a pending reservation), then
/// acquire this transaction only for state mutations. The transaction is never
/// held across package-network I/O.
///
/// 锁序（round-52 review M1）：先持跨进程市场写锁，再进事务锁。临界区内的
/// release_package / 技能卸载 / 回收搬移都会重入市场写锁；若允许
/// 「事务锁 → 市场锁」的反向获取，会与 import 路径「市场锁 → 事务锁」
/// （plugin_import.rs 的临界区横跨 install_upload）构成 ABBA：持锁线程
/// 等事务、事务线程等锁，两个 GUI 线程永久互等。import 路径进入这些入口
/// 时已持锁，[`MarketplaceWriteLock::acquire`] 按持有深度同线程 join；
/// 独立调用路径在此真实获取。释放顺序与获取顺序相反：Rust 按声明顺序
/// drop 结构体字段，故事务锁必须声明在前（先放）、市场写锁在后（后放），
/// 与原手写局部变量的作用域反序 drop 完全一致。
struct MarketplaceWriteTxn {
    /// 声明在前 = 先 drop：事务锁先于市场写锁释放（不变量见上，勿调换顺序）。
    _transaction_guard: std::sync::MutexGuard<'static, ()>,
    /// 声明在后 = 后 drop：跨进程市场写锁最后释放。
    _market_write_lock: plugin_import::MarketplaceWriteLock,
}

impl MarketplaceWriteTxn {
    fn begin() -> Result<Self, String> {
        let _market_write_lock = plugin_import::MarketplaceWriteLock::acquire_map_err()?;
        let _transaction_guard = MARKETPLACE_TRANSACTION_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recover_marketplace_transaction()?;
        Ok(Self {
            _transaction_guard,
            _market_write_lock,
        })
    }
}

struct MarketplaceStateTransaction {
    snapshot: MarketplaceStateSnapshot,
    finished: bool,
}

/// Companion skills of one uninstalled tool whose physical teardown is
/// deferred past the market write transaction (R4-1, review #1038 M3/M6).
/// Produced by [`MarketplaceManager::strip_uninstalled_scope_state`] while
/// the transaction is held, consumed by
/// [`MarketplaceManager::teardown_deferred_companion_skills`] after its guard
/// drops.
#[derive(Debug)]
struct DeferredCompanionTeardown {
    /// The tool whose uninstall produced this sweep (for diagnostics and
    /// the owner-row strip).
    tool_id: String,
    /// (skill_id, owner) pairs from the pre-transaction owner snapshot,
    /// filtered to the physical-uninstall candidates.
    companions: Vec<(String, String)>,
}

#[derive(Debug)]
enum ManagedDependencyError {
    /// Network, interpreter, download, extraction, and probe failures may recover on restart.
    Transient(String),
    /// A trusted embedded declaration is structurally unusable on this application build.
    Permanent(String),
    /// Provenance could not be established, so dependency declarations must not execute.
    Untrusted(String),
    /// Transaction journal/rollback/commit failure leaves persistent-state integrity uncertain.
    Integrity(String),
}

struct RepairToolSnapshot {
    provenance: String,
    manifest_state: String,
}

fn repair_provenance_key(result: &Result<Option<store::BundleRecord>, String>) -> String {
    match result {
        Ok(Some(record)) => match serde_json::to_string(record) {
            Ok(json) => format!("record:{json}"),
            Err(error) => format!("record-serialize-error:{error}"),
        },
        Ok(None) => "record:none".to_string(),
        Err(_) => "record:unavailable".to_string(),
    }
}

fn repair_manifest_state_key(
    result: &Result<Option<ToolManifest>, ManagedDependencyError>,
) -> String {
    match result {
        Ok(Some(manifest)) => match serde_json::to_string(manifest) {
            Ok(json) => format!("manifest:{json}"),
            Err(error) => format!("manifest-serialize-error:{error}"),
        },
        Ok(None) => "manifest:none".to_string(),
        Err(ManagedDependencyError::Transient(message)) => format!("transient:{message}"),
        Err(ManagedDependencyError::Permanent(message)) => format!("permanent:{message}"),
        Err(ManagedDependencyError::Untrusted(message)) => format!("untrusted:{message}"),
        Err(ManagedDependencyError::Integrity(message)) => format!("integrity:{message}"),
    }
}

impl ManagedDependencyError {
    fn message(&self) -> &str {
        match self {
            Self::Transient(message)
            | Self::Permanent(message)
            | Self::Untrusted(message)
            | Self::Integrity(message) => message,
        }
    }
}

#[derive(Debug)]
enum DowngradeError {
    /// The downgrade failed, but the transaction restored the exact committed state.
    StatePreserved(String),
    /// Journal, commit, or rollback failure means persistent-state integrity is uncertain.
    Integrity(String),
}

impl MarketplaceStateTransaction {
    fn begin(installed_file: &Path) -> Result<Self, String> {
        recover_marketplace_transaction()?;
        let snapshot = MarketplaceStateSnapshot {
            installed: read_optional_file(installed_file)?,
            mcp: read_optional_file(&paths::mcp_config_path())?,
        };
        let journal = serde_json::to_vec(&snapshot)
            .map_err(|error| format!("Failed to serialize Marketplace transaction: {error}"))?;
        write_atomic_file(&marketplace_transaction_journal(), &journal)?;
        Ok(Self {
            snapshot,
            finished: false,
        })
    }

    fn commit(mut self) -> Result<(), String> {
        remove_file_with_retry(&marketplace_transaction_journal())?;
        self.finished = true;
        Ok(())
    }

    fn rollback(mut self) -> Result<(), String> {
        restore_marketplace_snapshot(&self.snapshot)?;
        remove_file_with_retry(&marketplace_transaction_journal())?;
        self.finished = true;
        Ok(())
    }

    /// Commit-or-rollback tail shared by the String-error transactional
    /// writers: `commit` on success; on failure roll the snapshot back —
    /// composing the rollback error onto the original so neither is lost —
    /// and still return the ORIGINAL error, so the caller's refusal text is
    /// never replaced by the rollback outcome.
    fn settle<T>(self, result: Result<T, String>) -> Result<T, String> {
        match result {
            Ok(value) => {
                self.commit()?;
                Ok(value)
            }
            Err(error) => {
                self.rollback().map_err(|rollback| {
                    format!("{error}; marketplace state rollback failed: {rollback}")
                })?;
                Err(error)
            }
        }
    }
}

impl Drop for MarketplaceStateTransaction {
    fn drop(&mut self) {
        if !self.finished {
            let _ = restore_marketplace_snapshot(&self.snapshot);
        }
    }
}

/// BundleSource → 前端契约字符串（`MarketplaceToolInfo.source`："upload" |
/// "preset" | "builtin"）。Unknown（前向兼容的未识别来源）归 preset：其卸载
/// 行为是保留目录（不匹配 Upload 回收分支），按非上传展示才不说谎（M4）。
fn tool_source_contract(source: &store::BundleSource) -> &'static str {
    match source {
        store::BundleSource::Upload(_) => "upload",
        store::BundleSource::Preset => "preset",
        store::BundleSource::Builtin => "builtin",
        store::BundleSource::Unknown(_) => "preset",
    }
}

// 对外 pub 面保持不变:类型从 types 子模块 re-export。
pub use types::{
    ConfigField, MarketplaceToolInfo, RemoteOAuthConfig, RemoteServer, SecretEnv, SecretHeader,
    ToolManifest,
};

// PR #302 拆分后,这些函数已搬到 scope.rs;为保持 mod.rs 兼容面,在此 re-export。
// scope.rs 统一落盘单一 `disabled_bundles.json`(取代 `disabled_connectors.json` /
// `disabled_skills.json` 双文件)。这里 re-export 保留调用路径;连接器/技能/CLI 开关
// 统一按包 id 落盘,`skill:` 前缀跨文件借道清除。
// `save_disabled_bundles` (the plain shortcut write) and
// `load_disabled_bundles` (the plain shortcut read; production has no
// callers) are test-only now and are `cfg(test)` along with their
// implementations.
pub use crate::features::marketplace::scope::{
    ConnectGrantOutcome, RELIED_GRANT_LOST_CAUSE, RELIED_GRANT_REPLACEMENT_PENDING_CAUSE,
    ReliedGrantCommit, commit_relied_connect_grant, complete_connect_grant,
    deny_first_register_connector, deny_first_register_connector_refresh,
    load_disabled_bundles_for, load_disabled_bundles_startup, load_hidden_bundles_for,
    save_disabled_bundles_for, save_disabled_bundles_for_with_toggled_ids, save_hidden_bundles_for,
    sync_deny_all_scopes_after_install, unavailable_bundles_for,
};
// The bare grant/revoke/refresh writers stay crate-internal: every connect
// consent write must reach them through `deny_first_register_connector` /
// `deny_first_register_connector_refresh` (owner-claim refusal + ledger gate
// + the refresh variant's verdict guard and recovery hold). Both GATED
// entries are cross-crate: the gesture variant for the real connect
// completions (GUI + CLI), the ledger-gated refresh variant for the boot
// backfill and the CLI's standalone `apply-skills` maintenance run — a
// command with no connect gesture behind it must never lift a stored
// no-ledger verdict (round-3 review).
pub(crate) use crate::features::marketplace::scope::{
    grant_connect_enable, grant_connect_enable_refresh, revoke_connect_enable,
};
#[cfg(test)]
pub use crate::features::marketplace::scope::{load_disabled_bundles, save_disabled_bundles};

/// 按会话类型 scope 持久化连接器禁用列表并刷新技能目录。
///
/// Refreshing live engines (组合目录重写 + 工具热刷) is an application
/// orchestration concern and is deliberately left to the caller, keeping
/// marketplace independent from the assistant runtime. 连接器禁用影响
/// companion skills 的可见性:组合目录计算时按 scope 排除被禁用连接器的
/// companion skills(`skill_materialization::disabled_skill_names_for`),
/// 因此落盘后需由调用方重写在线会话的组合目录。
pub async fn apply_disabled_connectors_for(
    scope: ConnectorScope,
    connector_ids: Vec<String>,
    toggled_ids: &[String],
) -> Result<(), String> {
    // Builtin plugins cannot be disabled (docs/builtin-toolset-contract.md
    // §3.1 defense in depth): the write fails loudly instead of silently
    // filtering the id out.
    builtin::reject_builtin_ids(&connector_ids)?;
    let toggled_ids = toggled_ids.to_vec();
    // The composer whole-list write is fail-loud (main #563's contract, restored by round-19 MAJOR 1: this PR no longer downgrades to fire-and-forget): write failures propagate via `?`.
    tokio::task::spawn_blocking(move || {
        save_disabled_bundles_for_with_toggled_ids(scope, &connector_ids, &toggled_ids)
    })
    .await
    .map_err(|error| format!("apply_disabled_connectors_for join: {error}"))??;
    Ok(())
}

// ---------------------------------------------------------------------------

use crate::core::session_mode::SessionMode;

/// 连接器禁用集 scope：按会话模式键控的命名空间（键即模式 kebab-case 名）。
/// 历史上是独立的二元枚举；泛化后降为 `SessionMode` 的别名——serde 同为
/// kebab-case，落盘键与前端协议（`"plain"/"code"`）不变，下游引用零改动。
pub type ConnectorScope = SessionMode;

/// After a restart, rehydrate the secrets of **all installed tools** from the
/// keyring into the in-process registry (the foundation resolver reads them on
/// demand when expanding `${...}` placeholders in MCP subprocess env). No
/// longer hardcoded to the three built-ins — custom/uploaded tools with
/// secrets work after restart too.
pub fn sync_mcp_secret_values() -> Result<(), String> {
    MarketplaceManager::new().sync_secret_values()
}

/// Register the foundation's MCP secret resolver at boot: when the foundation
/// expands mcp.json `${...}` placeholders / resolves `env_headers` /
/// `bearer_token_env_var`, it consults the in-process registry (keyring as the
/// persistent layer) instead, so the process env no longer carries runtime
/// secret writes. The OnceLock takes effect the first time; later Errs are
/// ignored,
/// same contract as `install_prompt_overrides`; must be called before any
/// engine spawn.
pub fn install_mcp_secret_resolver() {
    let _ = deepseek_tui::mcp::install_mcp_secret_resolver(Box::new(|name| {
        secrets::resolve_registered_secret(name)
    }));
}

/// Default-installed preset MCP tools: peripheral capabilities ship as
/// plugins so features like session mention work out of the box. Builtin
/// plugins cannot be uninstalled or disabled — the attempt is rejected
/// server-side (docs/builtin-toolset-contract.md §3.1) — so a missing
/// BundleStore record only ever means "not seeded yet".
pub const DEFAULT_INSTALLED_MCP_TOOLS: &[&str] = &["session-reader", "app-automations"];

/// 当前(plain)会话侧不可用包/native 工具 → 模型可见工具全名(喂给引擎
/// disallowed_tools 的)。
pub fn unavailable_tool_names() -> Vec<String> {
    unavailable_tool_names_for(ConnectorScope::Plain)
}

/// Native (non-MCP) model tools owned by a marketplace package, as
/// `(model-visible tool name, owning skill-marketplace id)`.
///
/// These tools are host-registered in every spawned session (e.g. the ima
/// connector's `ImaOpenApiTool` in engine_pool), so their names can never be
/// produced by `model_tool_names`, which only maps MCP manifests. Package
/// toggles must gate the tool itself, not just hide the skill text: after a
/// package is disabled or uninstalled, a still-admitted tool stays searchable
/// via `tool_search` and keeps using the locally retained credentials.
pub(crate) const NATIVE_PACKAGE_TOOLS: &[(&str, &str)] = &[("ima_openapi", "ima-skills")];

/// Unavailable native tool names: a native tool is denied whenever its owning
/// package is not installed, or the owning package is disabled or hidden —
/// the same availability rule the package's skills
/// follow (`unavailable_bundles_for` = disabled ∪ hidden;
/// `resolve_scope_disabled_ids` already counts installed skill owner packages
/// in the DenyAll fallback, so an uninitialized DenyAll scope denies without
/// any explicit toggle). Ported from main's #563 with one adaptation: the
/// owner is resolved through the GATING mapping (`skill_gating_owner`) — the
/// disabled/hidden sets carry normalized owner pack ids (`to_package_id`), so
/// the check must use the same mapping the writers normalized with.
fn native_unavailable_tool_names(unavailable: &[String]) -> Vec<String> {
    let installed = skill_marketplace::SkillMarketplaceManager::new().installed_skill_ids();
    NATIVE_PACKAGE_TOOLS
        .iter()
        .filter(|(_, package)| {
            let owner = crate::features::marketplace::bundle::skill_gating_owner(package);
            !installed.iter().any(|id| id == package) || unavailable.iter().any(|id| id == &owner)
        })
        .map(|(tool, _)| (*tool).to_string())
        .collect()
}

pub fn unavailable_tool_names_for(scope: ConnectorScope) -> Vec<String> {
    // Round-24 MAJOR 3 (related cheaper hoist): one resolution serves both the
    // model-tool filter and the native check — the second call re-ran the
    // whole DenyAll expansion.
    let unavailable = unavailable_bundles_for(scope);
    let mut names = MarketplaceManager::new().model_tool_names(&unavailable);
    names.extend(native_unavailable_tool_names(&unavailable));
    // Builtin feature switches (docs/builtin-toolset-contract.md §3.3): tools
    // removed by the union semantics are scope-agnostic, so they merge into
    // every scope's engine gate (deduped).
    for name in builtin::feature_disabled_tool_names() {
        if !names.iter().any(|n| n == &name) {
            names.push(name);
        }
    }
    names
}

/// 存量 mcp.json 条目的路径迁移：指向旧布局（`bundle/mcp-servers/<id>/`）的
/// command/args 重写为新包目录（`bundles/<id>/mcp/`）。幂等；只改本 app 写的
/// 文件（mcp.json）。按 mcp.json 的 server 键（= 工具 id）逐条重写，覆盖内嵌预设
/// and the custom/manually-placed MCP (no longer only walking the embedded
/// manifests).
pub fn migrate_mcp_json_paths() -> Result<(), String> {
    // 与其他 mcp.json 写方（add/remove_to_mcp_json）同一把跨进程文件锁串行化
    // （M-8；锁见 file_lock.rs）。
    connectors::with_mcp_json_lock(|| {
        let mcp_path = paths::mcp_config_path();
        // The read goes through the hardened private-data primitive: a raw
        // `is_file()` + `read_to_string` pair is a check-then-act inside the
        // mcp.lock critical section — a planted FIFO swapped in after the
        // check blocks `open()` forever while HOLDING mcp.lock, wedging
        // every mcp.json writer in every process.
        // Absent stays `Ok(())`; a refused read (FIFO/symlink/non-regular)
        // fails the migration loudly instead of silently skipping, the
        // same fail-closed direction as the sibling in-lock reads.
        let content = match crate::platform::filesystem::read_private_data_file(&mcp_path) {
            Ok(content) => content,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("读取 mcp.json 失败: {e}")),
        };
        let mut mcp: serde_json::Value =
            serde_json::from_str(&content).map_err(|e| format!("解析 mcp.json 失败: {e}"))?;
        let mut changed = false;
        let Some(servers) = mcp.get_mut("servers").and_then(|s| s.as_object_mut()) else {
            return Ok(());
        };
        let ids: Vec<String> = servers.keys().cloned().collect();
        for id in ids {
            let old_dir = paths::bundle_mcp_servers_dir().join(&id);
            let new_dir = mcp_catalog::package_mcp_dir(&id);
            // 新目录不存在（自定义 MCP 搬迁 kept/重释放被跳过）时不重写：否则
            // mcp.json 指向不存在的新路径，工具静默死掉且读路径无旧布局回退（G4）。
            // 搬迁/重释放成功后的下一轮启动再重写（本函数幂等）。
            if !new_dir.is_dir() {
                continue;
            }
            // 兼容两种分隔符的历史写法（Windows 原生 `\` 与 `/`）
            let old_spellings = [
                old_dir.to_string_lossy().replace('\\', "/"),
                old_dir.to_string_lossy().replace('/', "\\"),
            ];
            let new_text = new_dir.to_string_lossy().to_string();
            let Some(entry) = servers.get_mut(&id) else {
                continue;
            };
            for key in ["command", "args"] {
                if let Some(value) = entry.get_mut(key) {
                    if rewrite_path_strings(value, &old_spellings, &new_text) {
                        changed = true;
                    }
                }
            }
        }
        if changed {
            connectors::write_json_pretty(&mcp_path, &mcp)?;
        }
        Ok(())
    })
}

/// 强制迁移自定义 MCP（不在内嵌 `mcp_catalog` 里的）到新布局：把
/// `bundle/mcp-servers/<id>/` 整个搬到 `bundles/<id>/mcp/`。幂等（目标已存在则
/// 跳过）；内嵌预置由 `ensure_package_released` 从快照重释放，不在此搬。返回
/// (moved, kept)。
pub fn migrate_custom_mcp_layout() -> std::io::Result<(usize, usize)> {
    // 锁序（round-52 review M2）：旧布局目录搬移动 bundles/<id>，与市场写者
    // 同持跨进程市场写锁（boot 从 extraction 进入时未持其他市场锁，这里是
    // 真实获取；flock 之上有事务锁的调用方按深度 join）。
    let _market_write_lock =
        plugin_import::MarketplaceWriteLock::acquire().map_err(std::io::Error::other)?;
    let old_root = paths::bundle_mcp_servers_dir();
    let Ok(rd) = std::fs::read_dir(&old_root) else {
        return Ok((0, 0));
    };
    let mut moved = 0;
    let mut kept = 0;
    for entry in rd.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue; // 跳过文件（如 present_artifact_server.py）
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        if mcp_catalog::spec_for(&id).is_some() {
            continue; // 内嵌预置由快照重释放
        }
        let dst = mcp_catalog::package_mcp_dir(&id);
        if dst.is_dir() {
            kept += 1;
            continue; // 目标已存在，幂等跳过
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match std::fs::rename(entry.path(), &dst) {
            Ok(_) => {
                log::info!("[marketplace] 迁移自定义 MCP {id} → {}", dst.display());
                moved += 1;
            }
            Err(e) => {
                log::warn!("[marketplace] 迁移自定义 MCP {id} 失败，保留旧位置: {e}");
                kept += 1;
            }
        }
    }
    Ok((moved, kept))
}

/// 递归重写字符串/字符串数组里的旧路径前缀。返回是否有改动。
fn rewrite_path_strings(value: &mut serde_json::Value, old: &[String], new: &str) -> bool {
    match value {
        serde_json::Value::String(s) => {
            let mut out = s.clone();
            for spelling in old {
                out = out.replace(spelling.as_str(), new);
            }
            if out != *s {
                *s = out;
                true
            } else {
                false
            }
        }
        serde_json::Value::Array(items) => {
            let mut changed = false;
            for item in items.iter_mut() {
                if rewrite_path_strings(item, old, new) {
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// MarketplaceManager — facade:构造 + 核心 manifest/installed 读写 + 装卸编排。
// secret/migration/validation/connectors 的方法分别在各子模块的 impl 块里定义。
// ---------------------------------------------------------------------------

pub struct MarketplaceManager<S: CredentialStore = SystemCredentialStore> {
    /// bundle 解包后的 MCP servers 目录 (~/.pinvou3/bundle/mcp-servers/)
    pub(super) servers_dir: PathBuf,
    /// 已安装工具列表文件 (~/.pinvou3/marketplace/installed.json)
    pub(super) installed_file: PathBuf,
    pub(super) credential_store: S,
}

/// Withdraw a builtin CLI connector's materialized pack dir during uninstall.
/// Every removal error propagates: the caller runs inside
/// the uninstall transaction, so a failure rolls the whole uninstall back and
/// the consent strip (which runs only after the transaction commits) never
/// sees a partially withdrawn pack. `NotFound` on each step is tolerated — a
/// connector without materialized `mcp/` or a re-entrant teardown treats the
/// step as already done.
fn withdraw_materialized_connector_dirs(tool_id: &str, pkg_dir: &Path) -> Result<(), String> {
    for sub in ["mcp", "skills"] {
        let dir = pkg_dir.join(sub);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "failed to withdraw the builtin connector's materialized dir ({tool_id}): {sub}: {e}"
                ));
            }
        }
    }
    match std::fs::remove_dir(pkg_dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        // NotEmpty here means content outside the materialization subtrees
        // survived (hand-placed files under the connector id): aborting keeps
        // it undeleted instead of destroying it unrecycled.
        Err(e) => Err(format!("failed to remove the pack dir ({tool_id}): {e}")),
    }
}

/// Restore the bundles.json mirror record after an aborted uninstall — and
/// only the record THIS call removed: writes back `pre_remove_record` (the
/// snapshot taken immediately before `store.remove`), gated on
/// `removed_by_us`, so a record a concurrent actor already removed is never
/// revived. Write-back failure is logged, not propagated: the uninstall has
/// already failed, and the mirror stays best-effort.
fn write_back_pre_remove_record(
    store: &store::BundleStore,
    tool_id: &str,
    removed_by_us: bool,
    pre_remove_record: Option<store::BundleRecord>,
) {
    if removed_by_us {
        if let Some(record) = pre_remove_record {
            if let Err(re) = store.upsert(record) {
                log::warn!(
                    "[marketplace] record write-back after an aborted uninstall ({tool_id}): {re}"
                );
            }
        }
    }
}

/// 安装与命令层共用的「工具不存在」拒绝文案：两个入口的同一 id 必须得到
/// 逐字一致的提示（pub(crate) 供命令层复用）。
pub(crate) fn unknown_tool_error(tool_id: &str) -> String {
    format!("工具 '{tool_id}' 不存在")
}

/// Shared lease id derivation for install and uninstall: the landing lease
/// file name must be identical for both sides so they contend on one flock.
fn landing_lease_key(tool_id: &str) -> Result<String, String> {
    let lease_id = tool_id.strip_prefix("skill:").unwrap_or(tool_id);
    // Windows keeps `:` in the hostile set (drive-relative paths / ADS).
    // Unix filenames allow it, and legacy custom-MCP pack ids derived
    // verbatim from such directory names must stay removable. `/` and
    // NUL escape the journal path on every platform; `\` rides along as
    // path-separator paranoia.
    #[cfg(windows)]
    let hostile = lease_id.is_empty() || lease_id.contains(&['/', '\\', ':', '\0'][..]);
    #[cfg(not(windows))]
    let hostile = lease_id.is_empty() || lease_id.contains(&['/', '\\', '\0'][..]);
    if hostile {
        return Err(format!("invalid tool id '{tool_id}'"));
    }
    Ok(lease_id.to_string())
}

impl MarketplaceManager<SystemCredentialStore> {
    pub fn new() -> Self {
        Self::with_store(SystemCredentialStore::new())
    }
}

impl<S: CredentialStore> MarketplaceManager<S> {
    pub fn with_store(credential_store: S) -> Self {
        let servers_dir = paths::bundle_mcp_servers_dir();
        let installed_file = paths::pinvou3_home()
            .join("marketplace")
            .join("installed.json");
        Self {
            servers_dir,
            installed_file,
            credential_store,
        }
    }

    /// 扫描所有含 manifest.json 的工具包:内嵌预设(mcp_catalog)+ 上传落盘
    /// (`bundles/<id>/mcp/manifest.json`)。旧布局 `bundle/mcp-servers/` 已退役,
    /// 不再回退读取。
    pub fn available_tools(&self) -> Vec<ToolManifest> {
        let mut by_id: std::collections::HashMap<String, ToolManifest> =
            std::collections::HashMap::new();
        for spec in mcp_catalog::MCP_PACKAGES {
            match serde_json::from_str::<ToolManifest>(spec.manifest_json) {
                Ok(manifest) => {
                    by_id.insert(spec.id.to_string(), manifest);
                }
                Err(e) => eprintln!("[marketplace] 内嵌 manifest 解析失败（{}）: {e}", spec.id),
            }
        }
        if let Ok(rd) = std::fs::read_dir(paths::bundles_root()) {
            for entry in rd.flatten() {
                let manifest_path = entry.path().join("mcp").join("manifest.json");
                if !manifest_path.is_file() {
                    continue;
                }
                // consent_gate_bundle_already_known runs this
                // walk on every gate evaluation, so the read goes through the
                // hardened private-data primitive like its spec_for sibling —
                // a manifest swapped to a FIFO/symlink in the probe-to-read
                // window refuses (log + skip the pack) instead of hanging the
                // gate or reading unbounded.
                match crate::platform::filesystem::read_private_data_file(&manifest_path) {
                    Ok(content) => match serde_json::from_str::<ToolManifest>(&content) {
                        Ok(manifest) => {
                            by_id.insert(manifest.id.clone(), manifest);
                        }
                        Err(e) => eprintln!("[marketplace] parse error: {e}"),
                    },
                    Err(e) => eprintln!("[marketplace] read error: {e}"),
                }
            }
        }
        // HashMap 迭代顺序不确定 → 按 id 排序返回，保证前端列表/开关菜单每次刷新顺序稳定
        // （否则每次 toggle 触发刷新时工具行会随机换位）。
        let mut tools: Vec<ToolManifest> = by_id.into_values().collect();
        tools.sort_by(|a, b| a.id.cmp(&b.id));
        tools
    }

    /// List of installed tool IDs.
    ///
    /// # Must not be used for gating
    /// Read errors collapse to an empty set here — suitable only for
    /// display/bookkeeping consumers; DenyAll gating must go through
    /// `Self::try_installed_ids` to distinguish "confirmed empty" from
    /// "set unknown" (the latter makes scope.rs's DenyAll arm fall back to
    /// fail-closed over the full catalog, review #455 R8 nit).
    pub fn installed_ids(&self) -> Vec<String> {
        match self.try_installed_ids() {
            Ok(ids) => ids,
            Err(error) => {
                eprintln!("[marketplace] {error}");
                Vec::new()
            }
        }
    }

    /// `installed_ids` for read/gate callers, with errors distinguished:
    /// NotFound and corrupt recovery (quarantine + in-memory rebuild from
    /// mcp.json) return Ok; a file that exists but cannot be read returns Err
    /// with the file untouched — DenyAll gating fails closed on "installed
    /// set unknown" (review #455 R5-B2). The corrupt recovery is **read-only
    /// here**: persistence is owned by writer callers under the marketplace
    /// transaction lock (round-11 B1), so this path never acquires
    /// MARKETPLACE_TRANSACTION_LOCK — a read under the scope file's
    /// cross-process lock (DenyAll resolution) must not block on the
    /// transaction lock, and a
    /// corrupt installed.json must not hang installs or the startup repair.
    pub(crate) fn try_installed_ids(&self) -> Result<Vec<String>, String> {
        self.read_installed(false)
    }

    /// `try_installed_ids` for callers that already hold
    /// MARKETPLACE_TRANSACTION_LOCK (install / uninstall / mark-uninstalled /
    /// startup repair). The corrupt branch performs the **full** recovery —
    /// quarantine + rebuild + persist — serialized as part of the caller's
    /// transaction, without re-acquiring the lock (std::sync::Mutex is not
    /// reentrant; re-acquiring self-deadlocks, round-11 B1). Errors propagate:
    /// a mutator must never collapse an unknown installed set to empty and
    /// persist the loss (round-11 m1).
    ///
    /// # Panics / deadlocks
    /// Calling this without holding MARKETPLACE_TRANSACTION_LOCK breaks the
    /// install/recovery serialization contract; debug builds assert nothing,
    /// so treat the caller-held requirement as load-bearing.
    pub(crate) fn try_installed_ids_for_writer(&self) -> Result<Vec<String>, String> {
        self.read_installed(true)
    }

    /// Shared read implementation. `writer` selects the corrupt-branch policy:
    /// read-only rebuild (no persist, no transaction lock) vs full recovery
    /// (persist; the caller holds the transaction lock). Non-UTF-8 content is
    /// salvaged via the raw byte read and treated as corrupt (round-11 m2) —
    /// only a failing raw read stays "unreadable".
    /// Both reads go through the hardened private-data primitives: this runs
    /// inside the scope lock's DenyAll expansion and under
    /// the transaction lock, so a planted FIFO/symlink at the path must
    /// refuse, not block the lock holder (same discipline as
    /// disabled_bundles.json itself). NotFound semantics unchanged.
    fn read_installed(&self, writer: bool) -> Result<Vec<String>, String> {
        // Hardened read: this file is consent-adjacent state
        // read inside the scope critical section (the DenyAll expansion) and
        // under the transaction lock — the open must not hang on a planted
        // FIFO there.
        let content = match read_private_data_file(&self.installed_file) {
            Ok(c) => c,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => {
                // Salvage the raw bytes: invalid UTF-8 is a corrupt file (raw
                // bytes readable), not an unreadable one (round-11 m2).
                match read_private_data_file_bytes(&self.installed_file) {
                    Ok(bytes) => {
                        return self.recover_corrupt_installed(&bytes, "invalid UTF-8", writer);
                    }
                    Err(salvage_error) => {
                        return Err(format!(
                            "installed.json exists but is unreadable: {error}; salvage read failed: {salvage_error}; installed set unknown, leaving the file untouched"
                        ));
                    }
                }
            }
        };
        match serde_json::from_str::<Vec<String>>(&content) {
            Ok(ids) => Ok(ids),
            Err(e) => self.recover_corrupt_installed(content.as_bytes(), &e.to_string(), writer),
        }
    }

    /// Corrupt-installed.json recovery core. Quarantine is guarded by the
    /// no-sibling rule inside `quarantine_corrupt_state_file` (one copy ever
    /// per file unless manually cleaned), so repeated reads cannot accumulate
    /// `.corrupt.<ts>` copies (round-11 M2). The rebuild must be **provable**
    /// (review #455 R8-1): a missing/corrupt/server-less mcp.json cannot
    /// prove completeness, so Err is returned and the DenyAll gate falls back
    /// to the full catalog — unverified results are never persisted.
    fn recover_corrupt_installed(
        &self,
        raw: &[u8],
        parse_error: &str,
        writer: bool,
    ) -> Result<Vec<String>, String> {
        // On quarantine failure (ENOSPC etc.) nothing else may proceed: the
        // original bytes would become unrecoverable (review #455 R5-m4).
        quarantine_corrupt_state_file(&self.installed_file, raw).map_err(|quarantine_err| {
            format!(
                "installed.json is invalid: {parse_error}; {quarantine_err}; installed set unknown, leaving the corrupt file untouched"
            )
        })?;
        log_installed_recovery_once(format!(
            "[marketplace] installed.json is invalid: {parse_error}; quarantined, rebuilding from mcp.json"
        ));
        let recovered = self.recover_installed_ids_from_mcp().map_err(|recover_error| {
            format!(
                "installed.json is invalid: {parse_error}; {recover_error}; installed set unknown, DenyAll gate falls back to the full catalog"
            )
        })?;
        if !writer {
            // Read-only callers (DenyAll gating under the scope-file lock)
            // never persist: the write half of the recovery belongs to the
            // next transaction-holding writer (install/uninstall/repair), so
            // no lock ordering between the two mutexes ever forms here.
            log_installed_recovery_once(format!(
                "[marketplace] installed.json corrupt recovery computed in memory ({} ids); persistence deferred to the next transaction-holding writer",
                recovered.len()
            ));
            return Ok(recovered);
        }
        // A failed recovery overwrite is reported as Err: the corrupt
        // original is still there and the caller fails loudly; silently
        // dropping the write would leave the corrupt file in place with the
        // transaction half-done (review #455 R8 nit).
        self.save_installed(&recovered).map_err(|write_err| {
            format!("failed to rewrite installed.json after quarantine: {write_err}")
        })?;
        Ok(recovered)
    }

    /// Frontend list: all available tools + install state. `installed` follows the same truth-source policy as `BundleRegistry::list`
    /// (bundle_readiness): bundles.json records win (a missing record =
    /// not installed), falling back to installed.json derivation when the store read fails (degraded info is lost with it)
    /// — previously only installed.json was read, diverging from the readiness card in the two states
    /// "store has an uninstalled record / store corrupted" (the tool card showed installed while the readiness card showed not installed). If an uploaded package has user
    /// display name/description overrides (bundles.json extra, only effective for Upload-source records),
    /// name/description use the overridden values — the same read as `BundleRegistry::list`
    /// (`store::apply_display_override`), so card titles and composer menu titles
    /// do not diverge. `source` is filled from the actual BundleSource of the bundles.json record (M4: the frontend
    /// uses it to distinguish "uploaded package uninstalls into the recycle bin" from "preset/custom uninstall keeps the directory").
    pub fn list_tools(&self) -> Vec<MarketplaceToolInfo> {
        let installed = self.installed_ids();
        // Read all records in one pass, serving install state, display overrides (only Upload records take effect), and source
        // filling at once, avoiding the N+1 of per-tool locking + whole-file parsing. On read failure (e.g. corrupt JSON), warn and
        // degrade: install state falls back to installed.json derivation (same policy as bundle.rs), display overrides
        // treated as "no override", source as "no record = builtin" (better to under-report "moved to the recycle bin"
        // than to lie).
        let store_records: Option<Vec<store::BundleRecord>> = match store::BundleStore::new()
            .records()
        {
            Ok(records) => Some(records),
            Err(e) => {
                log::warn!(
                    "[marketplace] failed to read BundleStore; list_tools installed falls back to installed.json, no display overrides, source as builtin: {e}"
                );
                None
            }
        };
        let records = store_records.as_deref().unwrap_or(&[]);
        let upload_by_id: std::collections::HashMap<&str, &store::BundleRecord> = records
            .iter()
            .filter(|r| matches!(r.source, store::BundleSource::Upload(_)))
            .map(|r| (r.id.as_str(), r))
            .collect();
        let source_by_id: std::collections::HashMap<&str, &str> = records
            .iter()
            .map(|r| (r.id.as_str(), tool_source_contract(&r.source)))
            .collect();
        self.available_tools()
            .into_iter()
            .map(|m| {
                // Install-state truth-source inversion (§3.2): store records win; on read failure fall back to
                // installed.json (the None-branch convention of store_state).
                let (installed_flag, _) = bundle::store_state(store_records.as_deref(), &m.id)
                    .unwrap_or_else(|| (installed.contains(&m.id), None));
                let is_builtin = builtin::is_builtin_tool(&m.id);
                // Audit VALUES shown on the read-only builtin page
                // (security_level / data_access / mcp_tools) come from the
                // embedded catalog for builtin ids: a tampered on-disk
                // manifest must not rewrite what the transparency page shows
                // until the next boot self-heal (review round-3 minor 2).
                // The probe folds like `is_builtin` itself: a case-variant
                // builtin id would leave the exact `embedded_manifest` empty
                // and fall back to the on-disk values — the exact tamper
                // vector this override exists to close. Non-builtin ids keep
                // their own (uploaded) manifest values. Borrowed before
                // the display-override match below moves name/description.
                let audit_source = if is_builtin {
                    mcp_catalog::builtin_manifest_probe(&m.id).ok().flatten()
                } else {
                    None
                };
                let shown = audit_source.as_ref().unwrap_or(&m);
                let security_level = if is_builtin && !shown.security_level.is_empty() {
                    Some(shown.security_level.clone())
                } else {
                    None
                };
                let data_access = if is_builtin {
                    shown.data_access.clone()
                } else {
                    Vec::new()
                };
                let mcp_tools = shown.mcp_tools.clone();
                let visibility = if is_builtin && !shown.visibility.is_empty() {
                    Some(shown.visibility.clone())
                } else {
                    None
                };
                let (name, description) = match upload_by_id.get(m.id.as_str()) {
                    Some(record) => {
                        let (name, description) = store::apply_display_override(record, None, None);
                        (
                            name.unwrap_or_else(|| m.name.clone()),
                            description.unwrap_or_else(|| m.description.clone()),
                        )
                    }
                    None => (m.name, m.description),
                };
                // Builtin-ness — and every field gated on it — trusts only the
                // embedded catalog (trust boundary, docs/builtin-toolset-contract.md
                // §3.1), never the on-disk manifest: `available_tools` lets a
                // user-writable `bundles/<id>/mcp/manifest.json` overwrite the
                // embedded one, and pre-PR imports / recycle-bin restores /
                // disk tampering can leave a manifest claiming `builtin: true`.
                // The frontend removes `builtin === true || visibility ===
                // 'system'` entries from the store flow and pins them on the
                // read-only page, so honoring a poisoned claim would strip a
                // normal plugin of every management action.
                MarketplaceToolInfo {
                    source: source_by_id
                        .get(m.id.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| "builtin".to_string()),
                    // 预置目录包不可导出（zip 无法重新导入，与 export_installed_plugin
                    // 的 fail-fast 同口径）；迁移登记的手写自定义 MCP / 上传包可导出。
                    exportable: !mcp_catalog::spec_for_builtin_probe(&m.id).is_some(),
                    installed: installed_flag,
                    // Builtin semantics (docs/builtin-toolset-contract.md
                    // §3.1) pass through only on builtin plugins: normal
                    // plugins keep empty values which serialize away, keeping
                    // the frontend contract clean. mcp_tools passes through
                    // in full (the builtin section lists a plugin's tools);
                    // visibility mirrors security_level; bundle_version marks
                    // the bundle version a builtin plugin ships with. The
                    // values themselves are sourced above (embedded catalog
                    // for builtin ids).
                    security_level,
                    data_access,
                    mcp_tools,
                    visibility,
                    // bundle_version is filled at the command layer
                    // (commands::marketplace::list_marketplace_tools): a
                    // marketplace -> runtime_bundle dependency would be a
                    // feature cycle (architecture guard
                    // rust_cyclic_feature_dependencies baseline is 0).
                    bundle_version: None,
                    builtin: is_builtin,
                    id: m.id,
                    name,
                    description,
                    version: m.version,
                    companion_skills: m.companion_skills,
                }
            })
            .collect()
    }

    /// Boot seed: default-installed preset MCP tools go through the standard
    /// install pipeline when the BundleStore has no record for them (fresh
    /// installs and upgrades to the first version carrying the tool both land
    /// here). An existing record is respected — with one exception: an
    /// installed=false record with source=Preset is unreachable today
    /// (uninstalling a builtin is rejected, so that state could only come
    /// from before the guard existed) and would pin the builtin off with no
    /// UI path back, so it is reseeded to installed=true through the same
    /// pipeline. Failures only log and never block startup.
    /// A MarketplaceManager method (not a free function): shares one manager
    /// instance with ensure_extracted so a seed install does not rerun the
    /// plaintext secret migration against a second credential store.
    pub fn ensure_default_installed_mcp_tools(&self) {
        let store = store::BundleStore::new();
        for id in DEFAULT_INSTALLED_MCP_TOOLS {
            match store.get(id) {
                Ok(Some(record)) => {
                    let stale_uninstalled_preset =
                        !record.installed && matches!(record.source, store::BundleSource::Preset);
                    if stale_uninstalled_preset {
                        log::warn!(
                            "[marketplace] reseeding '{id}': installed=false preset record is unreachable since builtin uninstall is rejected"
                        );
                        if let Err(e) = self.install(id, &std::collections::HashMap::new()) {
                            log::warn!(
                                "[marketplace] default install of '{id}' failed (non-blocking): {e}"
                            );
                        }
                    }
                }
                Ok(None) => {
                    if let Err(e) = self.install(id, &std::collections::HashMap::new()) {
                        log::warn!(
                            "[marketplace] default install of '{id}' failed (non-blocking): {e}"
                        );
                    }
                }
                Err(e) => {
                    log::warn!(
                        "[marketplace] failed to read the BundleStore, skipping default install of '{id}': {e}"
                    )
                }
            }
        }
    }

    /// 安装工具：写 installed.json + 更新 mcp.json
    /// `user_config` 是前端传入的用户配置（如 API Key），对应 config_fields
    pub fn install(
        &self,
        tool_id: &str,
        user_config: &std::collections::HashMap<String, String>,
    ) -> Result<(), String> {
        self.install_inner(
            tool_id,
            user_config,
            store::BundleSource::Preset,
            None,
            false,
        )
    }

    /// 上传/导入包的 MCP 供给（plugin_import 统一上传路径）：与 `install` 同一管线，
    /// 但不自动执行 pip install —— 上传 manifest 声明的 `pip_dependencies` 未经白名单
    /// 与用户确认（供应链安全），非空时只在日志明确提示需用户自行安装。
    /// `source` 即上传来源（`Upload(zip 展示名)`）：镜像写必须直接带正确来源，
    /// 不能依赖调用方事后补写（补写仅 log::warn，失败会让 source 停在 Preset，
    /// 下次卸载误删用户唯一副本 —— 四轮评审 BLOCKER 1）。
    /// Every production caller (`plugin_import` landing and `recycle_bin`
    /// restore) already holds this tool's landing lease before calling here.
    pub(crate) fn install_upload(
        &self,
        tool_id: &str,
        source: store::BundleSource,
    ) -> Result<(), String> {
        self.install_inner(
            tool_id,
            &std::collections::HashMap::new(),
            source,
            None,
            true,
        )
    }

    fn install_inner(
        &self,
        tool_id: &str,
        user_config: &std::collections::HashMap<String, String>,
        source: store::BundleSource,
        // test seam: only install_with_python (cfg(test)) passes Some
        python_override: Option<&str>,
        landing_lease_held: bool,
    ) -> Result<(), String> {
        // Dependency resolution/install runs BEFORE MarketplaceWriteTxn: pip and
        // wheel downloads may do network I/O for up to PIP_INSTALL_TOTAL_BUDGET,
        // and holding the global marketplace write transaction across that lane
        // would queue every install/uninstall/import/repair behind a wedged
        // download. The prepared environment carries a pending reservation, so
        // a concurrent uninstall's prune cannot reclaim it before the
        // registration transaction below commits.
        // A case-variant spelling of a BUILTIN id (direct-IPC
        // install("Session-Reader")) canonicalizes to the catalog id before
        // any write: every write path below (release_package,
        // package_mcp_dir, mcp.json keying, the store record) keys the exact
        // id, and the folded uninstall guard would otherwise refuse the
        // variant record forever while boot re-release never converges
        // (review round-6 M3b). Only builtin ids canonicalize: a legacy
        // case-variant upload of a NON-builtin preset id (pre-PR imports
        // collided exactly, so `Weather` beside the catalog `weather` is a
        // reachable user package) must keep installing the user's own
        // package, not hijack the preset under the catalog spelling.
        let tool_id: &str = if builtin::is_builtin_tool(tool_id) {
            mcp_catalog::canonical_catalog_id(tool_id).unwrap_or(tool_id)
        } else {
            tool_id
        };
        // Hold the per-tool cross-process landing lease from before manifest
        // resolution/dependency preparation until after the registration
        // commit: an uninstall or import that started after this install must
        // serialize behind the lease instead of removing/replacing the package
        // mid-prep and being undone by this install's commit.
        // Lock order is landing lease → pip lane / MarketplaceWriteTxn, matching
        // uninstall (`landing lease → MarketplaceWriteTxn`); neither the pip
        // lane nor the write txn ever acquires a landing lease. `install_upload`
        // callers already hold the lease, and the lease is an flock on a fresh
        // fd so re-locking it here would self-block the calling process.
        let lease_id = landing_lease_key(tool_id)?;
        // Cheap side-effect-free pre-check: an id with neither an embedded
        // manifest nor any package material (current bundle layout dir, live
        // import landing) fails with `unknown_tool_error` without planting a
        // lease file. A package whose manifest is transiently absent during a
        // rename gap still has its directory, so it proceeds to wait on the
        // lease and re-resolve below instead of failing spuriously.
        let has_material = mcp_catalog::embedded_manifest(tool_id)?.is_some()
            || mcp_catalog::package_mcp_dir(tool_id).exists()
            || plugin_import::landing_in_progress(tool_id);
        if !has_material {
            return Err(unknown_tool_error(tool_id));
        }
        test_park_before_landing_lease(tool_id);
        let mut install_landing_lease = if landing_lease_held {
            // Caller already holds the lease on another fd; opening/re-locking
            // here would self-block and planting the lock file is unnecessary.
            None
        } else {
            Some(
                plugin_import::open_landing_lease(&lease_id)
                    .map_err(|error| format!("open the landing lease for {lease_id}: {error}"))?,
            )
        };
        let _install_landing_guard = match install_landing_lease.as_mut() {
            Some(lease) => Some(
                file_lock::lock_write_with_transient_retry!(lease)
                    .map_err(|error| format!("lock the landing lease for {lease_id}: {error}"))?,
            ),
            None => None,
        };
        // Resolve the manifest FRESH under the lease: an uninstall or import
        // that held the lease before us may have removed or replaced the
        // package. 内嵌目录工具的安装只能信任编译进应用的 manifest——磁盘副本可能来自旧
        // 版本或已被修改，不得改写安装期写入 mcp.json 的任何内容（含 command/
        // args 与 secret 声明）。无内嵌 spec 的上传/自定义包仍从自身包目录读取。
        // The lookup keys the exact id: the content lane never case-folds
        // (review round-6 M3a).
        let manifest = mcp_catalog::embedded_manifest(tool_id)?
            .or_else(|| self.load_manifest(tool_id))
            .ok_or_else(|| unknown_tool_error(tool_id))?;

        // Only the embedded catalog may authorize automatic dependency execution. For
        // embedded-catalog tools the compile-time manifest above is likewise the source of
        // everything written at install time; the on-disk manifest stays authoritative for
        // ordinary metadata only where no embedded snapshot exists, and its dependency
        // fields are never executed.
        let dependency_manifest = self
            .trusted_dependency_manifest(tool_id, Some(&source))
            .map_err(|error| error.message().to_string())?;
        let python_environment = if let Some(dependency_manifest) = dependency_manifest.as_ref() {
            // Refuse a corrupt mcp.json before pip side effects touch user
            // site-packages; the authoritative re-check stays in the commit txn.
            connectors::preflight_mcp_json_for_reconcile()?;
            // UI installs are explicit user actions and bypass the startup repair retry cooldown.
            let environment = self
                .install_python_deps(dependency_manifest, python_override, false)
                .map_err(|error| error.message().to_string())?;
            #[cfg(test)]
            pause_install_after_environment_for_test(tool_id);
            environment
        } else if !manifest.pip_dependencies.is_empty() || manifest.python_dependencies.is_some() {
            if let Some(error) = untrusted_preset_deps_error(
                tool_id,
                &source,
                crate::platform::capabilities::is_windows(),
            ) {
                return Err(error);
            }
            log::warn!("[marketplace] skipped untrusted dependency declarations for '{tool_id}'");
            None
        } else {
            None
        };

        let _write_txn = MarketplaceWriteTxn::begin()?;
        // Re-validate mcp.json under the commit write txn (TOCTOU recheck of the
        // pre-pip preflight); the mutating plaintext migration stays in-txn.
        // A corrupt mcp.json fails with the actionable refusal (backup +
        // fix-or-remove guidance) instead of the migration's bare parse error.
        connectors::load_mcp_json_for_reconcile()?;
        if let Some(environment) = python_environment.as_ref() {
            if !environment.site_packages.exists() {
                return Err(format!(
                    "prepared Python environment for '{tool_id}' is missing ({} no longer exists); retry install",
                    environment.site_packages.display()
                ));
            }
        }
        if let Some(expected_manifest) = dependency_manifest.as_ref() {
            let current_manifest = self
                .trusted_dependency_manifest(tool_id, Some(&source))
                .map_err(|error| error.message().to_string())?;
            let unchanged = match (
                serde_json::to_value(expected_manifest),
                current_manifest.as_ref().map(serde_json::to_value),
            ) {
                (Ok(expected), Some(Ok(current))) => expected == current,
                _ => false,
            };
            if !unchanged {
                return Err(format!(
                    "dependency provenance for '{tool_id}' is no longer trusted after dependency preparation; retry install"
                ));
            }
        } else if mcp_catalog::embedded_manifest(tool_id)?.is_none() {
            // Disk-manifest packages get no dependency provenance check above;
            // re-read the manifest under the commit transaction so a package
            // rename/edit after lease acquisition can never land stale
            // command/args into mcp.json.
            let current = self.load_manifest(tool_id);
            let unchanged = match (
                serde_json::to_value(&manifest),
                current.as_ref().map(serde_json::to_value),
            ) {
                (Ok(expected), Some(Ok(current))) => expected == current,
                _ => false,
            };
            if !unchanged {
                return Err(format!(
                    "manifest for '{tool_id}' changed during install; retry install"
                ));
            }
        }
        self.migrate_mcp_plaintext_secrets()?;

        // 按需释放包资源到 bundles/<id>/mcp/（§4：安装时释放，非启动全量）。
        // 自定义工具（无内嵌 spec）已由强制迁移 `migrate_custom_mcp_layout` 搬到
        // 新布局；这里统一按新包目录写 mcp.json，不再回退旧布局。
        let fingerprint = mcp_catalog::release_package(tool_id)?;
        let server_dir = mcp_catalog::package_mcp_dir(tool_id);

        // mcp.json and installed.json form one recoverable transaction. A crash between their
        // atomic writes is rolled back on the next marketplace operation or application start.
        let transaction = MarketplaceStateTransaction::begin(&self.installed_file)?;
        let result = (|| {
            self.add_to_mcp_json(
                &manifest,
                user_config,
                &server_dir,
                python_environment.as_ref(),
            )?;
            let mut installed = self.try_installed_ids_for_writer()?;
            if !installed.contains(&tool_id.to_string()) {
                installed.push(tool_id.to_string());
            }
            self.save_installed(&installed)
        })();
        transaction.settle(result)?;
        // On the failure path settle already rolled the state back and no
        // prune may run there: the restored mcp.json may still reference the
        // pre-install environment, whose key is absent from the catalog
        // preserve-set after a lock upgrade. Startup repair re-runs the prune
        // with the repair-error guard once the environment is healthy again.

        // 镜像写入统一真相源 bundles.json（Phase 2 过渡期：installed.json / mcp.json
        // 仍是权威，bundles.json 只镜像安装态；镜像写失败不翻盘主操作，fail loud 到日志）。
        // 来源订正（四轮评审 BLOCKER 1）：Upload 包卸载后目录可能仍在盘上（旧版本
        // 「只清登记、保留目录」的存量残留），用户经普通 `install` 重装时 store 已无
        // 旧记录可依（既有记录的保护由 upsert_preserving 承担）。预置包 release 只写
        // mcp/ 子目录，`bundles/<id>/plugin.json` 仅由统一上传管线落盘 —— 据此把盘上
        // 上传包的来源订正为 Upload，避免误标 Preset 导致下次卸载删除/漏回收目录。
        let source = if matches!(source, store::BundleSource::Preset)
            && paths::bundles_root()
                .join(tool_id)
                .join("plugin.json")
                .is_file()
        {
            let display =
                std::fs::read_to_string(paths::bundles_root().join(tool_id).join("plugin.json"))
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .and_then(|v| {
                        v.get("name")
                            .and_then(|n| n.as_str())
                            .map(|s| s.to_string())
                    })
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| tool_id.to_string());
            store::BundleSource::Upload(display)
        } else {
            source
        };
        let mut record = store::BundleRecord::installed_now(tool_id, source);
        record.content_fingerprint = fingerprint;
        if let Err(e) = store::BundleStore::new().upsert_preserving(record) {
            log::warn!("[marketplace] bundles.json 镜像写入失败（install {tool_id}）: {e}");
        }

        Ok(())
    }

    /// 卸载工具：从 installed.json + mcp.json 中移除，包目录按来源处置
    /// （Upload 整包进回收站 / 可重释放预置物理删除 / 其余保留）。
    /// Uninstalls a marketplace tool: removes the mcp.json entry, the
    /// installed.json id, the bundles.json mirror, and disposes the package
    /// dir by source. Returns whether THIS call actually removed the install
    /// record; a vacuous uninstall (`Ok(false)`) must leave every scope
    /// entry alone, and callers must key every scope-strip decision on this
    /// outcome — see `strip_uninstalled_scope_state` (the post-commit strip,
    /// still under MARKETPLACE_TRANSACTION_LOCK) for the full doctrine.
    pub fn uninstall(&self, tool_id: &str) -> Result<bool, String> {
        self.uninstall_with_upload_preflight(tool_id, || Ok(()))
    }

    /// Check the host's Upload-only runtime precondition under the installation
    /// locks, before changing persistent state or moving the current package.
    pub(crate) fn uninstall_with_upload_preflight<G>(
        &self,
        tool_id: &str,
        upload_preflight: impl FnOnce() -> Result<G, String>,
    ) -> Result<bool, String> {
        // Builtin plugins cannot be uninstalled (docs/builtin-toolset-contract.md
        // §3.1 server-side defense in depth): even if the frontend never
        // offers the action, a direct command/IPC call must be rejected here.
        // Ids are normalized with the same `to_package_id` rule the
        // persistence layer applies, so a `skill:`-prefixed alias of a
        // builtin package cannot slip past the guard into a generic
        // not-installed error.
        if builtin::is_builtin_tool(&scope::to_package_id(tool_id)) {
            return Err(format!(
                "builtin plugin '{tool_id}' is part of the application and cannot be uninstalled"
            ));
        }
        // Serialize the whole uninstall against same-id
        // imports landing in ANOTHER process too. The transaction lock and
        // the per-id import mutex are process-local, so a cross-process
        // reimport whose deny-first gate ran pre-uninstall (known-skip)
        // could land after the in-lock strip, and its post-landing belt sync
        // would skip again on the fresh record: live pack, zero consent
        // rows. The landing lease is the import pipeline's own cross-process
        // exclusion (see `plugin_import::open_landing_lease`): holding it
        // here waits out a live peer import and excludes new ones for the
        // span, so the import's gate either ran before this uninstall (its
        // rows are stripped together with the record this call removes) or
        // runs after it (a fresh registration lands governed). Blocks while
        // a peer import is mid-flight — the OS releases the lease when the
        // peer dies; the command already runs in spawn_blocking. Startup
        // sweep callers that already hold the lease go through
        // `uninstall_leased`.
        // The lease file name is
        // `<journal>/<id>.landing.lock`, derived from this id, and the lease
        // opens BEFORE any other validation — `Path::join` lets an absolute
        // id replace the journal base and a separator id escape it, planting
        // an empty 0600 lock file outside the journal. Restore validates its
        // id (`is_safe_skill_name`) and the import pipeline validates in
        // `detect_components`; this was the last unguarded lease taker. The
        // rejected subset is deliberately narrow (empty, path separators,
        // Windows drive colon, NUL) so legit legacy ids pass, and the lease
        // keys on the same stripped id the import pipeline uses, so the
        // exclusion still pairs with the import it serializes against.
        // Derived by `landing_lease_key` (validated before opening any path)
        // so install and uninstall share one lease id derivation.
        let lease_id = landing_lease_key(tool_id)?;
        let mut landing_lease = plugin_import::open_landing_lease(&lease_id)
            .map_err(|error| format!("open the landing lease for {lease_id}: {error}"))?;
        let _landing_lease_guard = file_lock::lock_write_with_transient_retry!(&mut landing_lease)
            .map_err(|error| format!("lock the landing lease for {lease_id}: {error}"))?;
        self.uninstall_leased_with_upload_preflight(tool_id, upload_preflight)
    }

    /// The uninstall body without the cross-process landing lease. Callers
    /// that already hold the lease for `tool_id` (the startup retired-tool
    /// sweep) call this directly — the lease is an flock, so re-acquiring it
    /// on a fresh fd from the same process would self-block.
    pub(crate) fn uninstall_leased(&self, tool_id: &str) -> Result<bool, String> {
        self.uninstall_leased_with_upload_preflight(tool_id, || Ok(()))
    }

    fn uninstall_leased_with_upload_preflight<G>(
        &self,
        tool_id: &str,
        upload_preflight: impl FnOnce() -> Result<G, String>,
    ) -> Result<bool, String> {
        // R4-1 (review #1038 M3/M6, P2 ABBA): the post-commit companion sweep
        // calls `SkillMarketplaceManager::uninstall`, which parks on the
        // per-id `import_lock` BEFORE joining the market write lock (the
        // skill lane's documented order). Running that call inside this
        // function's `MarketplaceWriteTxn` is the LOCK_SECTION↔import_lock
        // ABBA: a standalone skill install/zip-import/display-edit of the
        // same companion id holds `import_lock(X)` first and then queues on
        // `LOCK_SECTION` (plugin_import.rs), which the uninstaller held
        // across the strip — both waits are unbounded std mutexes, so the
        // pairing hangs both UI commands (three shipped catalog tools
        // declare companion skills, and the skill lane takes no landing
        // lease, so the pair is reachable).
        // Option B (chosen): the sweep is DEFERRED past the transaction
        // scope. Options A/C (pre-acquire the companion import locks with a
        // held-guard handoff, or a market-lock-subsuming uninstall entry)
        // both need a lock-skipping entry point in skill_marketplace.rs —
        // `uninstall_locked` is module-private there — which is outside this
        // file's ownership; a naive pre-acquire self-deadlocks on the
        // non-reentrant std mutex at the strip's own `.lock()`. With the
        // sweep outside the transaction its lock order is exactly the skill
        // lane's own (import_lock → market lock), so no cycle can form.
        // The sweep's residual windows are documented on
        // `teardown_deferred_companion_skills`.
        let (removed_install_record, deferred_companion_sweep) =
            self.uninstall_registration_under_write_txn(tool_id, upload_preflight)?;
        if let Some(sweep) = deferred_companion_sweep {
            self.teardown_deferred_companion_skills(vec![sweep]);
        }
        Ok(removed_install_record)
    }

    /// The registration teardown of [`Self::uninstall_leased_with_upload_preflight`],
    /// under one `MarketplaceWriteTxn`. Returns whether THIS call removed the
    /// install record plus the companion sweep the caller must run AFTER this
    /// transaction guard drops (R4-1: the sweep takes per-id import locks and
    /// must never run under the market write transaction).
    fn uninstall_registration_under_write_txn<G>(
        &self,
        tool_id: &str,
        upload_preflight: impl FnOnce() -> Result<G, String>,
    ) -> Result<(bool, Option<DeferredCompanionTeardown>), String> {
        // 并发守护（M2）由事务锁承担：卸载全程持 MARKETPLACE_TRANSACTION_LOCK，
        // 同 id 并发卸载时后到者等先到者卸完再重读登记，看到的是「已回收」终态，
        // 回收失败回滚不会把先删的记录复活成幽灵 installed；顺带串行化跨 id 的
        // installed.json / mcp.json 读-改-写。
        // 卸载临界区经 companion 清理会进入技能卸载与回收搬移（两者都重入市场
        // 写锁），且卸载自身对 bundles/<id> 的 remove_dir_all 与 installed.json
        // 事务也属于市场写面（锁序见 MarketplaceWriteTxn）。
        let _write_txn = MarketplaceWriteTxn::begin()?;

        // 登记快照先读（在拆任何供给面之前）：来源判定必须先于 remove —— 先删登记
        // 再查恒为 false（三轮评审：上传包目录被误删的数据丢失 bug）。fail-closed：
        // bundles.json 读不出就当可能是 Upload（不可删），不把读失败按非 Upload 照删
        // （六轮评审 R1）。
        let store = store::BundleStore::new();
        let records_result = store.records();
        let records_failed = records_result.is_err();
        // Upload 来源的记录快照（回收站清单用；恢复时据此重建登记）。读失败/无记录
        // → None，保持「原位保留」语义（不回收、不删除）。
        let upload_record = records_result
            .unwrap_or_default()
            .into_iter()
            .find(|r| r.id == tool_id && matches!(r.source, store::BundleSource::Upload(_)));
        // fail-closed：bundles.json 读不出就当可能是 Upload（不可删），不把读失败按
        // 非 Upload 照删。
        let source_may_be_upload = records_failed || upload_record.is_some();
        // Snapshot before the transaction closure moves `upload_record`: the
        // in-lock cleanup needs to know whether companion dirs were recycled
        // with the package (Upload path) to strip their entries in-lock.
        let recycles_upload = upload_record.is_some();

        // Upload 整包回收 preflight（M2）：回收站不可用（同 id 目标残留/根目录不可
        // 建）时在拆任何供给面之前 fail loud —— 此前 secrets/installed.json/mcp.json
        // 已不可逆拆除后回收失败只回写 bundles.json，造成「显示已安装、实际未供给」。
        // 注意文案口径：命令层（uninstall_marketplace_tool_sync）对远程 OAuth 工具
        // 的 token 删除先于本函数，此处中止时 token 可能已删除——只能说市场安装态
        // （mcp.json/installed.json/bundles.json/包目录/secrets）未改动。
        let pkg_dir = paths::bundles_root().join(tool_id);
        let will_recycle = upload_record.is_some() && pkg_dir.exists();
        let mutate = || -> Result<_, String> {
            // Every state-file and rollback lock is already owned on this
            // blocking stack before runtime maintenance begins.
            let _runtime_guard = if will_recycle {
                Some(upload_preflight()?)
            } else {
                None
            };
            if will_recycle {
                recycle_bin::RecycleBin::new()
                .preflight_recycle(tool_id)
                .map_err(|e| {
                    format!(
                        "回收站不可用，已中止卸载 {tool_id}（市场安装态未改动；若该工具配置了远程 OAuth，其登录状态可能已在卸载流程中先行清除）: {e}"
                    )
                })?;
            }

            // secret 目标快照必须在回收搬目录之前取（Upload 整包回收后 load_manifest
            // 读不到声明）；实际删除在事务 commit 之后（cleanup_uninstalled_tool_state）
            // —— 回收/事务失败回滚时 keyring 凭据原样保留，回滚才算完整（keyring
            // 删除不可逆，M2）。
            let secret_targets = self
                .load_manifest(tool_id)
                .map(|manifest| secrets::manifest_secret_targets(&manifest))
                .unwrap_or_default();
            // Round-28 MAJOR 1 (review #455): snapshot companion owners HERE —
            // pre-transaction, while this tool's conditional claim is still alive.
            // Post-commit resolution would fall through to the physical fallback
            // and could re-own a companion name onto a live foreign pack.
            let companion_owners = self.snapshot_companion_owners(tool_id);

            // mcp.json / installed.json / bundles.json 镜像 / 包目录回收在同一事务窗口：
            // 回收失败即整体回到卸载前状态（目录由 recycle_package 自回滚，登记以本次
            // 所删为限回写，installed.json / mcp.json 由事务快照恢复），不残留
            // 「显示已安装、实际未供给」的半卸载态。
            // 不变量：写入器拒绝（坏 mcp.json）必须是闭包内第一个操作——见
            // remove_registration_locked。
            let transaction = MarketplaceStateTransaction::begin(&self.installed_file)?;
            let mut removed_install_record = false;
            let result = (|| {
                self.remove_registration_locked(tool_id)?;

                // 镜像删除（与 install 对称：失败只记日志。命令层 OAuth token 前置删除的
                // 中止语义在 uninstall_marketplace_tool_sync，先于本函数，不受影响）。
                // removed_by_us = 记录是否由本次调用删除：回收失败回滚仅以本次所删为限
                // 回写，不复活他人已删的记录。
                // Snapshot the mirror record before the remove: the transaction
                // rollback does not cover bundles.json, so a mid-transaction abort
                // (the CLI-connector withdrawal leg below) restores the ORIGINAL
                // record itself, like the recycle-failure leg. Unfiltered: a
                // tombstone (installed=false) that store.remove takes is still the
                // exact pre-uninstall state an aborted uninstall must leave
                // behind.
                let pre_remove_record = store.get(tool_id).ok().flatten();
                let removed_by_us = match store.remove(tool_id) {
                    Ok(removed) => removed,
                    Err(e) => {
                        log::warn!(
                            "[marketplace] bundles.json 镜像删除失败（uninstall {tool_id}）: {e}"
                        );
                        false
                    }
                };
                removed_install_record = removed_by_us;

                // 包目录处置（§4 修订：卸载 = 删登记 + 目录按来源处置）。companion 技能由
                // 命令层联动处理（Upload 组合包跳过物理删除、随整包回收，见
                // commands::marketplace::uninstall_marketplace_tool_sync）。
                // - Upload 来源：整包搬入回收站（含 mcp/ 与 skills/，用户唯一副本不删），
                //   搬离 bundles_root 后商店列表不再出现；恢复/彻底删除由回收站命令负责。
                // - 可重释放的内嵌预置（内嵌目录有 spec 且登记非 Upload）：删目录
                //   （六轮评审 R1，数据丢失）。
                // - 其余一律保留 `bundles/<id>/`（用户唯一副本）：手写自定义 MCP
                //   （migrate_custom_mcp_layout 从旧布局强迁、无 plugin.json、登记为
                //   Preset）、无记录、bundles.json 读失败。
                // - Builtin CLI connector: withdraw the whole pack dir (English
                //   per CONTRIBUTING): every file under
                //   `bundles/<id>/` is companion-skill materialization from
                //   embedded assets, nothing user-unique, and the DenyAll
                //   consent gate's materialized-dirs known-clause keys on these
                //   very files. Keeping them after the in-lock cleanup stripped
                //   the consent rows and the sync ledger would let the gate
                //   vouch for a consent state that no longer exists — a re-show
                //   would skip registration for as long as the dirs stay. The
                //   next gated show re-extracts and registers fresh.
                let can_redeliver = mcp_catalog::spec_for(tool_id).is_some();
                if let Some(record) = upload_record {
                    if pkg_dir.exists() {
                        let kind = recycle_bin::package_kind(&pkg_dir);
                        if let Err(e) = recycle_bin::recycle_upload_package(
                            &recycle_bin::RecycleBin::new(),
                            tool_id,
                            &record,
                            kind,
                        ) {
                            // preflight 已过仍失败 = 极端 IO 异常（rename/清单写；目录已
                            // 由 recycle_package 回滚原位）。登记仅以本次所删为限回写；
                            // installed.json / mcp.json 由下方事务 rollback 恢复；
                            // secrets 此时尚未删除 —— 全态回到卸载前，卸载 fail loud。
                            write_back_pre_remove_record(
                                &store,
                                tool_id,
                                removed_by_us,
                                pre_remove_record,
                            );
                            return Err(format!("移入回收站失败（{tool_id}）: {e}"));
                        }
                    }
                } else if can_redeliver && !source_may_be_upload {
                    if pkg_dir.exists() {
                        let _ = std::fs::remove_dir_all(pkg_dir.join("mcp"));
                        let _ = std::fs::remove_dir(pkg_dir.join("skills")); // 仅空目录能删掉
                        let _ = std::fs::remove_dir(&pkg_dir);
                    }
                } else if !source_may_be_upload
                    && !bundle::cli_bundle_skill_dirs(tool_id).is_empty()
                {
                    // Builtin CLI connector: withdraw the
                    // materialized companion skills together with the record.
                    // Why withdraw: see the builtin-CLI bullet in the
                    // disposition list above — the gate's materialized-dirs
                    // clause keys on these files.
                    if pkg_dir.exists() {
                        if let Err(withdraw_error) =
                            withdraw_materialized_connector_dirs(tool_id, &pkg_dir)
                        {
                            // The transaction rollback covers mcp.json /
                            // installed.json but the mirror record and the pack
                            // dir live outside its snapshot — restore the record
                            // like the recycle-failure leg above.
                            write_back_pre_remove_record(
                                &store,
                                tool_id,
                                removed_by_us,
                                pre_remove_record,
                            );
                            return Err(withdraw_error);
                        }
                    }
                }
                Ok(())
            })();
            transaction.settle(result)?;
            Ok((removed_install_record, secret_targets, companion_owners))
        };
        let (removed_install_record, secret_targets, companion_owners) = if will_recycle {
            file_lock::with_prelocked_file_writes(
                vec![
                    paths::mcp_config_path(),
                    store.file_path(),
                    recycle_bin::RecycleBin::new().file_path(),
                ],
                mutate,
            )?
        } else {
            mutate()?
        };

        // Only clean credentials, scope state, and companion skills after the persistent
        // registration transaction commits. A failed transaction therefore leaves the old tool
        // fully usable instead of producing a half-uninstalled state.
        // Upload 组合包的 companion 目录已随整包搬离（false 分支的清理自然空转）；
        // 预置 companion 物理删除沿用既有语义（可重获得）。
        self.cleanup_uninstalled_tool_state(tool_id, &secret_targets);
        // The gate follows `strip_uninstalled_scope_state`'s vacuous-uninstall doctrine.
        // The physical companion sweep is NOT run here (R4-1): the strip only
        // strips consent rows and returns the deferred sweep, which the
        // caller runs after this transaction guard drops.
        let deferred_companion_sweep = if removed_install_record {
            self.strip_uninstalled_scope_state(tool_id, false, &companion_owners, recycles_upload)
        } else {
            None
        };

        // Environments and wheel caches are garbage-collected by reference to the still-installed MCPs.
        // A failed cleanup never rolls back the finished uninstall; the next uninstall retries, so a held file cannot leave the tool stuck in a half state where the config is gone but uninstall keeps erroring.
        // Re-read the just-committed installed.json inside the transaction lock; a snapshot taken before the lock may be stale.
        // (The prune stays inside the transaction — its registry read is the
        // writer variant. It only touches MCP-managed Python environments, so
        // running it before the deferred companion sweep, which touches
        // skill dirs and consent rows, is order-free.)
        if let Err(error) = self.prune_from_committed_state() {
            log::warn!("[marketplace] prune Python dependencies failed: {error}");
        }

        Ok((removed_install_record, deferred_companion_sweep))
    }

    fn active_python_locks_from_committed_state(
        &self,
    ) -> Result<Vec<python_dependencies::PythonDependencyLock>, String> {
        // Round-14 minor #5: same collapsing-reader hazard the repair path
        // guards — an unreadable registry collapsing to an empty preserve-set
        // would turn prune_unused into "delete every managed environment".
        // Distinguish "confirmed empty" from "set unknown" and let the caller
        // skip the prune on Err. Uninstall holds the transaction lock while
        // re-reading the just-committed registry, so the writer variant
        // applies (no re-acquisition).
        let installed = self.try_installed_ids_for_writer()?;
        // Round-24 minor 12: one registry read serves every installed id —
        // the per-id provenance probe re-read bundles.json once per pack on
        // every uninstall/startup-repair before this.
        let records = store::BundleStore::new()
            .records()
            .map_err(|error| format!("dependency provenance registry is unavailable: {error}"))?;
        let mut locks = Vec::new();
        for installed_id in &installed {
            let record = records.iter().find(|record| record.id == *installed_id);
            let manifest = self
                .trusted_dependency_manifest_with(installed_id, None, record, Some(&installed))
                .map_err(|error| error.message().to_string())?;
            if let Some(lock) = manifest.and_then(|manifest| manifest.python_dependencies) {
                locks.push(lock);
            }
        }
        Ok(locks)
    }

    fn prune_from_committed_state(&self) -> Result<(), String> {
        python_dependencies::prune_unused(&self.active_python_locks_from_committed_state()?)
    }

    fn install_python_deps(
        &self,
        manifest: &ToolManifest,
        python_override: Option<&str>,
        respect_retry_cooldown: bool,
    ) -> Result<Option<python_dependencies::InstalledPythonEnvironment>, ManagedDependencyError>
    {
        #[cfg(test)]
        if FAIL_NEXT_MANAGED_DEPENDENCY_INSTALL.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err(ManagedDependencyError::Transient(
                "test-injected transient managed dependency install failure".to_string(),
            ));
        }
        if let Some(lock) = &manifest.python_dependencies {
            python_dependencies::validate_lock(lock).map_err(ManagedDependencyError::Permanent)?;
            let python_command = match python_override {
                Some(command) => command.to_string(),
                None => {
                    paths::managed_python_command().map_err(ManagedDependencyError::Transient)?
                }
            };
            if let Some(environment) =
                python_dependencies::ensure_installed(lock, &python_command, respect_retry_cooldown)
                    .map_err(ManagedDependencyError::Transient)?
            {
                return Ok(Some(environment));
            }
            if crate::platform::capabilities::is_windows() {
                return Err(ManagedDependencyError::Permanent(format!(
                    "tool '{}' has no Python dependency lock for the current Windows platform",
                    manifest.id
                )));
            }
            // No target for this platform: dependencies load through the legacy pip
            // fallback below. Keep the wheel path's retry discipline so an offline
            // machine does not replay pip timeouts on every startup.
            if respect_retry_cooldown {
                if let Some(remaining) = python_dependencies::pip_fallback_cooldown_remaining(lock)
                {
                    return Err(ManagedDependencyError::Transient(format!(
                        "legacy pip dependency repair for '{}' is in the automatic retry cooldown (about {remaining} s remaining)",
                        manifest.id
                    )));
                }
            }
        }

        let pip_result = self.pip_install_deps(manifest);
        if let Some(lock) = &manifest.python_dependencies {
            match &pip_result {
                Ok(()) => python_dependencies::clear_pip_fallback_cooldown(lock),
                Err(_) => python_dependencies::record_pip_fallback_cooldown(lock),
            }
        }
        pip_result.map_err(ManagedDependencyError::Transient)?;
        Ok(None)
    }

    /// Domain cleanup after a tool registration is removed — the secrets leg
    /// (the scope-strip tail lives in [`Self::strip_uninstalled_scope_state`]).
    /// Plain uninstall and
    /// failed startup repair must share one semantic, otherwise companion
    /// skills keep surfacing in session prompts after the MCP is already unusable.
    ///
    /// Teardown policy twin: this is the **post-commit best-effort** cleanup
    /// (runs only after the uninstall transaction commits; failures are
    /// swallowed). The eager pre-uninstall, abort-on-failure twin lives in
    /// `app/commands/marketplace.rs::uninstall_marketplace_tool_sync` (runs
    /// before any supply-side teardown so a failed companion delete aborts the
    /// whole uninstall). Keep the two policies distinct and the cross
    /// references intact when touching either side.
    fn cleanup_uninstalled_tool_state(&self, tool_id: &str, secret_targets: &[(String, String)]) {
        for (target, key) in secret_targets {
            let reference = secrets::mcp_secret_reference(tool_id, target, key);
            let _ = self.credential_store.delete(&reference);
            secrets::remove_secret_value(&secrets::mcp_secret_env_var(key));
        }
    }

    /// Scope-strip tail of the uninstall teardown: this pack's own consent
    /// rows plus the companion-skill consent/physical handling.
    ///
    /// Scope entries are consent state: strip them only when this call
    /// actually removed the install record. A vacuous uninstall (no record
    /// — e.g. racing a same-id install whose deny-first gate just
    /// registered the entries but whose record has not landed yet) must
    /// leave the entries alone, or it would re-enable the package as it
    /// lands. Only the scope legs are gated; secrets of a provisioned
    /// manifest still belong to this teardown. The row strips here run under
    /// MARKETPLACE_TRANSACTION_LOCK — a registration a concurrent install
    /// makes after this point survives. The companion-skill PHYSICAL
    /// teardown is not run here anymore (R4-1, review #1038 M3/M6): the
    /// skill lane's uninstall parks on the per-id `import_lock` before
    /// joining the market write lock, so taking it under the transaction is
    /// the LOCK_SECTION↔import_lock ABBA — the sweep is returned to the
    /// caller and runs after the transaction guard drops (see
    /// [`Self::teardown_deferred_companion_skills`]).
    ///
    /// `preserve_companion_skills`：跳过 companion 技能物理删除 —— 修复降级路径
    /// 上 Upload 整包回收失败（技能目录仍在盘上）时由调用方置位：宁可留下残留
    /// 技能卡，不把用户唯一副本的 skills 部分物理删除。
    ///
    /// Round-28 MAJOR 1 (review #455): the companion-owner snapshots MUST be
    /// computed **before the uninstall transaction commits** — post-commit the
    /// tool's own conditional claim is dead (and its manifest may be gone),
    /// so `resolve_pack_owner_id` falls through to the physical fallback and
    /// can re-own a companion name onto a live foreign pack that nests an
    /// undeclared `skills/<name>/`, letting the exact removal erase THAT
    /// pack's consent rows. Callers snapshot with claims alive and thread the
    /// pairs in; the best-effort swallow stays per this leg's policy.
    ///
    /// Returns the deferred physical sweep, or `None` when nothing needs a
    /// physical teardown (vacuous uninstall, preserved companions,
    /// Upload-recycle rows-only arm, or no unavailable companions).
    fn strip_uninstalled_scope_state(
        &self,
        tool_id: &str,
        preserve_companion_skills: bool,
        companion_owners: &[(String, String)],
        recycles_upload_or_equivalent: bool,
    ) -> Option<DeferredCompanionTeardown> {
        // Round-26 MAJOR 1 (review #455): `tool_id` is a pack id and this
        // cleanup runs after the dir is deleted/redeliverable-stripped — the
        // normalized form's gating fallback could re-own the absent id onto a
        // foreign pack's claim and erase THAT pack's consent rows. Exact
        // removal targets only this pack's rows.
        if let Err(e) = scope::remove_bundle_from_disabled_scopes_exact(tool_id) {
            // Teardown itself returns (): the uninstall commit succeeded, so a
            // failed consent-sync persist cannot roll it back — but it must not
            // vanish (round-17 minor 1): a stale stored entry + marker would
            // let a same-id reinstall inherit the old consent state.
            log::warn!(
                "[marketplace] persisting the post-uninstall switch/visibility cleanup for {tool_id} failed (stale entries would be inherited by a same-id reinstall): {e}"
            );
        }
        // No companion needs disposition → no sweep, and the registry read +
        // bundles walk computing `unavailable` would be discarded work; skip
        // both. Log-only delta: the "skipping the ... cleanup" warn no longer
        // fires when there is nothing to clean.
        if preserve_companion_skills || companion_owners.is_empty() {
            return None;
        }
        let unavailable: std::collections::HashSet<String> =
            // Round-17 minor 5: the read is try-style; on Err the companion
            // deletion pass is skipped entirely — deleting leftovers based on
            // an unknown installed set would garbage-collect live skills.
            match self.unavailable_companion_skills() {
                Ok(unavailable) => unavailable,
                Err(e) => {
                    log::warn!(
                        "[marketplace] skipping the post-uninstall companion-skill cleanup for {tool_id} (prefer keeping entries over deleting while the install set is unreadable): {e}"
                    );
                    return None;
                }
            }
            .into_iter()
            .collect();
        // Iterate the PRE-TRANSACTION snapshot, not the live manifest: an
        // Upload recycle has already moved the package directory, so the
        // manifest (and with it the live companion list) is gone by the time
        // this cleanup runs — the snapshot is the only record of which
        // companions existed.
        let mut physical_companions = Vec::new();
        for (skill_id, owner) in companion_owners.iter() {
            let skill_id = skill_id.as_str();
            let owner = owner.as_str();
            // A residue manifest can declare the
            // tool's OWN id in `companion_skills` (the manifest is read
            // verbatim, never validated against the tool id). The physical
            // uninstall below would then re-lock the per-id import mutex the
            // retired-tool sweep already holds across `uninstall_leased` —
            // a non-reentrant std Mutex on the boot thread, i.e. a boot
            // hang. The tool's own teardown is this very call, so a
            // self-companion entry is garbage: skip it loudly. (The same
            // exclusion keeps the deferred sweep from pre-touching an import
            // lock the calling thread may already hold.)
            if skill_id == tool_id {
                log::warn!(
                    "[marketplace] residue manifest of {tool_id} declares itself as its own companion skill; skipping the self-companion cleanup entry"
                );
                continue;
            }
            // On the Upload-recycle path the package directory (the
            // companions' own copies included) has already moved into the
            // recycle bin inside this transaction: there is nothing to
            // uninstall, the live `unavailable` enumeration cannot see the
            // companions, and a sweeping `SkillMarketplaceManager::uninstall`
            // must NOT run — its candidate scan covers every
            // `bundles/*/skills/<name>` copy and could delete a FOREIGN
            // installed pack's same-named companion. Strip the consent rows
            // directly; the physical copies left with the package. This leg
            // deliberately skips the `unavailable` shared-claimant guard the
            // else-branch keeps: the whole point is that the recycled copies
            // are invisible to the live enumeration, and admission checks
            // reject two live packs sharing a companion, so the snapshot
            // owner can only be this pack's own (a foreign
            // strip would require a poisoned owner snapshot).
            if recycles_upload_or_equivalent {
                Self::strip_companion_rows(tool_id, skill_id, owner);
                continue;
            }
            if !unavailable.contains(skill_id) {
                continue;
            }
            // Defer the physical teardown (R4-1): it goes through the skill
            // lane's uninstall, which parks on the per-id import lock before
            // joining the market write lock — running it under the
            // transaction is the confirmed ABBA. The candidate set is fixed
            // HERE (under the transaction, while the deny-first landing of a
            // same-id skill is still blocked by the market lock); the sweep
            // re-checks claimants fresh outside it.
            physical_companions.push((skill_id.to_string(), owner.to_string()));
        }
        if physical_companions.is_empty() {
            return None;
        }
        Some(DeferredCompanionTeardown {
            tool_id: tool_id.to_string(),
            companions: physical_companions,
        })
    }

    /// Run the companion sweeps collected while holding the market write
    /// transaction (R4-1, Option B). MUST be called with NO
    /// `MarketplaceWriteTxn` and NO `MarketplaceWriteLock` held: every
    /// teardown below parks on the per-id `import_lock` first and joins the
    /// market write lock second (the skill lane's documented order), so with
    /// zero market locks held the sweep's lock order is exactly the skill
    /// lane's own and no LOCK_SECTION↔import_lock cycle can form.
    ///
    /// Trade-offs (the cost of not taking the import locks up front, which
    /// needs a lock-skipping entry in skill_marketplace.rs outside this
    /// file's ownership):
    /// - Landing race: a standalone skill import of a swept companion id
    ///   that lands between the transaction drop and the sweep's
    ///   `uninstall(X)` is torn down by the sweep (pre-defer it was blocked
    ///   behind the transaction until the strip finished). The fresh
    ///   claimant re-check below narrows the window to the recheck→teardown
    ///   gap; the residual is microsecond scale and the same fail-open class
    ///   already disclosed for `uninstall_and_strip_scope`
    ///   (capability-governance §3.2).
    /// - Crash window: a crash between the registration commit and this
    ///   sweep leaves the companion installed but orphaned (its claimant is
    ///   gone) with consent rows intact — fail-closed, and the pre-defer
    ///   code had the same window between commit and its in-transaction
    ///   strip.
    /// - Benefit over the pre-defer behavior: a companion whose claimant was
    ///   re-established between the commit and the sweep (another tool that
    ///   declares the same id was installed once the transaction dropped) is
    ///   now KEPT instead of being torn down under the previous
    ///   transaction's stale snapshot.
    fn teardown_deferred_companion_skills(&self, sweeps: Vec<DeferredCompanionTeardown>) {
        if sweeps.is_empty() {
            return;
        }
        // Fresh claimant re-check OUTSIDE the transaction, through the
        // read-only registry variant (the writer variant's corrupt-recovery
        // persistence is only legal under MARKETPLACE_TRANSACTION_LOCK). On
        // Err the whole sweep is skipped: deleting leftovers based on an
        // unknown installed set would garbage-collect live skills (round-17
        // minor 5 discipline).
        let unavailable: std::collections::HashSet<String> = match self
            .unavailable_companion_skills_without_market_txn()
        {
            Ok(unavailable) => unavailable.into_iter().collect(),
            Err(error) => {
                log::warn!(
                    "[marketplace] skipping the deferred companion-skill sweep (prefer keeping entries over deleting while the install set is unreadable): {error}"
                );
                return;
            }
        };
        for sweep in sweeps {
            for (skill_id, owner) in &sweep.companions {
                if !unavailable.contains(skill_id.as_str()) {
                    // A claimant re-appeared between the in-transaction
                    // snapshot and this sweep: keep the skill and its consent
                    // rows for the live claimant.
                    continue;
                }
                // Keep the deny entry when the skill teardown fails: the skill is
                // still on disk, and clearing its entry here would silently
                // re-enable it in initialized DenyAll scopes (same fail-closed
                // policy as ima_logout's failed-uninstall branch and the eager
                // twin's abort-on-failure). A vacuous uninstall (never installed)
                // keeps them too.
                match skill_marketplace::SkillMarketplaceManager::new().uninstall(skill_id) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(error) => {
                        log::warn!(
                            "[marketplace] companion skill '{skill_id}' cleanup failed while uninstalling {}; keeping its deny entry (fail-closed): {error}",
                            sweep.tool_id
                        );
                        continue;
                    }
                }
                Self::strip_companion_rows(&sweep.tool_id, skill_id, owner);
            }
        }
    }

    /// Strips one companion's consent rows after a successful teardown: the
    /// owner-pack rows (the deny-first registration's normalized id) and the
    /// raw companion-skill-id rows (a standalone-era entry keyed by the skill
    /// id itself — with the claim dead, read-time normalization can no longer
    /// fold it onto the owner, so an owner-only strip would strand it).
    fn strip_companion_rows(tool_id: &str, skill_id: &str, owner: &str) {
        if let Err(e) = scope::remove_bundle_from_disabled_scopes_exact(owner) {
            log::warn!(
                "[marketplace] persisting the post-uninstall switch cleanup for companion skill '{skill_id}' of {tool_id} failed (stale entries would be inherited by a same-id reinstall): {e}"
            );
        }
        if owner != skill_id {
            if let Err(e) = scope::remove_bundle_from_disabled_scopes_exact(skill_id) {
                log::warn!(
                    "[marketplace] persisting the standalone-era companion cleanup for '{skill_id}' of {tool_id} failed: {e}"
                );
            }
        }
    }

    /// Round-28 MAJOR 1: snapshot companion ids to their owner packs while the
    /// tool's claims are still alive (pre-transaction). Must run before any
    /// state that `skill_owner_package_with`'s `bundle_installed` condition
    /// reads is torn down.
    fn snapshot_companion_owners(&self, tool_id: &str) -> Vec<(String, String)> {
        self.companion_skills(tool_id)
            .into_iter()
            .map(|sid| {
                let owner = scope::resolve_pack_owner_id(&sid);
                (sid, owner)
            })
            .collect()
    }

    fn mark_tool_uninstalled_locked(
        &self,
        tool_id: &str,
        deferred_companion_sweeps: &mut Vec<DeferredCompanionTeardown>,
    ) -> Result<(), DowngradeError> {
        let secret_targets = self
            .load_manifest(tool_id)
            .map(|manifest| secrets::manifest_secret_targets(&manifest))
            .unwrap_or_default();
        // Round-28 MAJOR 1: pre-transaction companion-owner snapshot (same
        // rationale as `uninstall`; this repair path has no eager pass).
        let companion_owners = self.snapshot_companion_owners(tool_id);
        let transaction = MarketplaceStateTransaction::begin(&self.installed_file)
            .map_err(DowngradeError::Integrity)?;
        // 不变量与 uninstall 相同（见 remove_registration_locked）。
        let result = self.remove_registration_locked(tool_id);
        match result {
            Ok(()) => {
                transaction.commit().map_err(DowngradeError::Integrity)?;
                // Upload 整包回收（与卸载同语义：用户唯一副本随整包搬入回收站，
                // companion 技能目录随之搬离，下方清理自然空转）。回收失败（极端
                // IO，preflight 已在 recycle_package 内先行）不阻断修复降级，改为
                // 跳过 companion 物理清理 —— 否则 cleanup 会对仍在盘上的技能目录
                // remove_dir_all，销毁唯一副本（review P1：修复路径漏接回收站）。
                // `companions_moved_with_package` is set only when the
                // recycle actually moved the pack away. A preset/custom pack's
                // repair downgrade does not remove the pack dir — the companion
                // dirs are still on disk, so cleanup must take its else arm
                // (the unavailable guard + physical uninstall, keeping the
                // entries on failure); stripping the rows directly would land
                // the on-disk skills into an initialized DenyAll scope with
                // zero consent.
                let mut companions_moved_with_package = false;
                let mut preserve_companions = false;
                if let Ok(Some(record)) = store::BundleStore::new().get(tool_id) {
                    if matches!(record.source, store::BundleSource::Upload(_)) {
                        let pkg_dir = paths::bundles_root().join(tool_id);
                        if !pkg_dir.exists() {
                            companions_moved_with_package = true;
                        } else {
                            let kind = recycle_bin::package_kind(&pkg_dir);
                            match recycle_bin::recycle_upload_package(
                                &recycle_bin::RecycleBin::new(),
                                tool_id,
                                &record,
                                kind,
                            ) {
                                Ok(()) => companions_moved_with_package = true,
                                Err(recycle_error) => {
                                    log::warn!(
                                        "[marketplace] 修复降级回收 Upload 包失败（{tool_id}），跳过 companion 物理清理以保留唯一副本: {recycle_error}"
                                    );
                                    preserve_companions = true;
                                }
                            }
                        }
                    }
                }
                self.cleanup_uninstalled_tool_state(tool_id, &secret_targets);
                // The repair path always removes the install record, so the
                // scope strip runs unconditionally (no vacuous-uninstall gate).
                // The physical companion sweep is NOT run here (R4-1): it is
                // collected and executed after the caller's write-transaction
                // guard drops — see `teardown_deferred_companion_skills`.
                if let Some(sweep) = self.strip_uninstalled_scope_state(
                    tool_id,
                    preserve_companions,
                    &companion_owners,
                    companions_moved_with_package,
                ) {
                    deferred_companion_sweeps.push(sweep);
                }
                if let Err(error) = store::BundleStore::new().remove(tool_id) {
                    log::warn!(
                        "[marketplace] bundles.json mirror cleanup failed during Python repair ({tool_id}): {error}"
                    );
                }
                Ok(())
            }
            Err(error) => match transaction.rollback() {
                Ok(()) => Err(DowngradeError::StatePreserved(error)),
                Err(rollback) => Err(DowngradeError::Integrity(format!(
                    "{error}; marketplace state rollback failed: {rollback}"
                ))),
            },
        }
    }

    fn downgrade_permanently_invalid_dependency(
        &self,
        tool_id: &str,
        message: &str,
        repair_errors: &mut Vec<String>,
        deferred_companion_sweeps: &mut Vec<DeferredCompanionTeardown>,
    ) -> Result<(), String> {
        let diagnostic = format!(
            "tool '{tool_id}' has a permanently invalid embedded dependency declaration: {message}"
        );
        match self.mark_tool_uninstalled_locked(tool_id, deferred_companion_sweeps) {
            Ok(()) => repair_errors.push(format!("{diagnostic}; registration was downgraded")),
            Err(DowngradeError::StatePreserved(state_error)) => repair_errors.push(format!(
                "{diagnostic}; downgrade failed and was rolled back: {state_error}"
            )),
            Err(DowngradeError::Integrity(integrity_error)) => {
                return Err(format!(
                    "{diagnostic}; downgrade integrity failure: {integrity_error}"
                ));
            }
        }
        Ok(())
    }

    /// Repair legacy Python registrations before the engine reads mcp.json.
    /// Transient failures preserve the committed registration for automatic startup retry. Only a
    /// permanently invalid trusted lock is downgraded, and every state transition is transactional.
    pub fn repair_installed_python_tools(&self) -> Result<Vec<String>, String> {
        self.repair_installed_python_tools_inner(None)
    }

    #[cfg(test)]
    pub(crate) fn repair_installed_python_tools_with_python(
        &self,
        python_command: &str,
    ) -> Result<Vec<String>, String> {
        self.repair_installed_python_tools_inner(Some(python_command))
    }

    fn repair_installed_python_tools_inner(
        &self,
        python_override: Option<&str>,
    ) -> Result<Vec<String>, String> {
        // Phase 0: recover the transaction journal and take a writer registry
        // snapshot under the marketplace write transaction, then release it
        // before any slow dependency resolution/download starts. Corrupt
        // installed.json recovery stays writer-owned under the lock (round-11
        // B1); only the read snapshot crosses into the preparation phase.
        let installed = {
            let _write_txn = MarketplaceWriteTxn::begin()?;
            // An unknown registry (installed.json unreadable, or corrupt with
            // an unverifiable mcp.json rebuild) must not abort startup: this
            // runs from bundle extraction on every boot, and its Err
            // propagates into "no engine pool" (round-12 self-review). Gating
            // already fails closed through the DenyAll fallback, and skipping
            // the pass is the safe degradation — the recorded error also
            // defers the environment prune below, which an empty set would
            // otherwise turn into "delete every managed environment".
            match self.try_installed_ids_for_writer() {
                Ok(installed) => installed,
                Err(error) => {
                    return Ok(vec![format!(
                        "python dependency repair skipped: installed registry unavailable: {error}"
                    )]);
                }
            }
        };

        // Phase 1 (outside the marketplace write transaction): resolve each
        // tool's trusted dependency manifest and run the slow install lane.
        // A pip attempt may perform network I/O for up to
        // PIP_INSTALL_TOTAL_BUDGET; holding the global write transaction
        // across it queued every other marketplace writer behind a wedged
        // download. Prepared environments keep a pending reservation, so a
        // concurrent uninstall's prune cannot collect them before phase 2.
        enum ScreenedRepair {
            Skip,
            ManifestError(ManagedDependencyError, RepairToolSnapshot),
            InvalidLock {
                message: String,
                snapshot: RepairToolSnapshot,
            },
            Candidate {
                manifest: Box<ToolManifest>,
                snapshot: RepairToolSnapshot,
            },
        }
        enum PreparedRepair {
            Skip,
            ManifestError(ManagedDependencyError, RepairToolSnapshot),
            InvalidLock {
                message: String,
                snapshot: RepairToolSnapshot,
            },
            PreflightSkipped {
                error: String,
                snapshot: RepairToolSnapshot,
            },
            Prepared {
                manifest: Box<ToolManifest>,
                install: Result<
                    Option<python_dependencies::InstalledPythonEnvironment>,
                    ManagedDependencyError,
                >,
                snapshot: RepairToolSnapshot,
            },
        }

        // Phase 1a (side-effect-free pre-pass): resolve each tool's trusted
        // dependency manifest, capture provenance/manifest snapshots, and
        // classify lock validity. Nothing here performs pip/wheel/mcp.json
        // side effects, so the preflight below can run once before ANY
        // preparation and a later failure can never drop an earlier prepared
        // entry or an invalid-lock downgrade.
        let mut screened: Vec<(String, ScreenedRepair)> = Vec::with_capacity(installed.len());
        for tool_id in &installed {
            let record_result = store::BundleStore::new().get(tool_id);
            let provenance = repair_provenance_key(&record_result);
            let manifest_result = match &record_result {
                Ok(record) => self.trusted_dependency_manifest_with(
                    tool_id,
                    None,
                    record.as_ref(),
                    Some(&installed),
                ),
                Err(error) => Err(ManagedDependencyError::Untrusted(format!(
                    "dependency provenance for '{tool_id}' is unavailable: {error}"
                ))),
            };
            let snapshot = RepairToolSnapshot {
                provenance,
                manifest_state: repair_manifest_state_key(&manifest_result),
            };
            let manifest = match manifest_result {
                Ok(Some(manifest)) => manifest,
                Ok(None) => {
                    screened.push((tool_id.clone(), ScreenedRepair::Skip));
                    continue;
                }
                Err(error) => {
                    screened.push((
                        tool_id.clone(),
                        ScreenedRepair::ManifestError(error, snapshot),
                    ));
                    continue;
                }
            };
            if manifest.python_dependencies.is_none() || !manifest.servers.is_empty() {
                screened.push((tool_id.clone(), ScreenedRepair::Skip));
                continue;
            }
            match manifest
                .python_dependencies
                .as_ref()
                .and_then(|lock| python_dependencies::validate_lock(lock).err())
            {
                Some(message) => {
                    // Invalid trusted lock: deterministic Permanent verdict
                    // with no side effects; Phase 2 downgrades it regardless of
                    // the mcp.json preflight result.
                    screened.push((
                        tool_id.clone(),
                        ScreenedRepair::InvalidLock { message, snapshot },
                    ));
                }
                None => screened.push((
                    tool_id.clone(),
                    ScreenedRepair::Candidate {
                        manifest: Box::new(manifest),
                        snapshot,
                    },
                )),
            }
        }

        // One side-effect-free mcp.json preflight before the first pip/wheel
        // preparation: a corrupt/malformed file refuses the whole preparation
        // round up front instead of stopping mid-loop (which used to skip
        // earlier prepared entries silently and gate invalid-lock downgrades).
        let has_candidates = screened
            .iter()
            .any(|(_, entry)| matches!(entry, ScreenedRepair::Candidate { .. }));
        let preflight_error = if has_candidates {
            connectors::preflight_mcp_json_for_reconcile().err()
        } else {
            None
        };

        // Phase 1b (outside the marketplace write transaction): prepare each
        // valid candidate. The per-tool landing lease is held across the
        // installed-membership re-check and dependency preparation, matching
        // `install_inner`: a concurrent uninstall either wins the lease first
        // (the re-check skips preparation with zero pip/wheel side effects) or
        // waits until preparation finishes. The lease drops before the test
        // pause so the anti-resurrection tests can uninstall during the pause.
        let mut prepared: Vec<(String, PreparedRepair)> = Vec::with_capacity(screened.len());
        for (tool_id, entry) in screened {
            let entry = match entry {
                ScreenedRepair::Skip => PreparedRepair::Skip,
                ScreenedRepair::ManifestError(error, snapshot) => {
                    PreparedRepair::ManifestError(error, snapshot)
                }
                ScreenedRepair::InvalidLock { message, snapshot } => {
                    PreparedRepair::InvalidLock { message, snapshot }
                }
                ScreenedRepair::Candidate { manifest, snapshot } => {
                    if let Some(error) = preflight_error.as_ref() {
                        PreparedRepair::PreflightSkipped {
                            error: error.clone(),
                            snapshot,
                        }
                    } else {
                        let preparation = (|| -> Option<
                            Result<
                                Option<python_dependencies::InstalledPythonEnvironment>,
                                ManagedDependencyError,
                            >,
                        > {
                            test_park_before_landing_lease(&tool_id);
                            let lease_id = match landing_lease_key(&tool_id) {
                                Ok(lease_id) => lease_id,
                                Err(error) => {
                                    return Some(Err(ManagedDependencyError::Transient(format!(
                                        "repair landing lease for '{tool_id}' refused: {error}"
                                    ))));
                                }
                            };
                            let mut lease = match plugin_import::open_landing_lease(&lease_id) {
                                Ok(lease) => lease,
                                Err(error) => {
                                    return Some(Err(ManagedDependencyError::Transient(format!(
                                        "open the landing lease for {lease_id}: {error}"
                                    ))));
                                }
                            };
                            let _guard = match file_lock::lock_write_with_transient_retry!(&mut lease)
                            {
                                Ok(guard) => guard,
                                Err(error) => {
                                    return Some(Err(ManagedDependencyError::Transient(format!(
                                        "lock the landing lease for {lease_id}: {error}"
                                    ))));
                                }
                            };
                            let current_installed = match self.try_installed_ids() {
                                Ok(current) if current.iter().any(|id| id == &tool_id) => current,
                                Ok(_) => return None,
                                Err(error) => {
                                    return Some(Err(ManagedDependencyError::Transient(format!(
                                        "installed registry unavailable before preparing '{tool_id}': {error}"
                                    ))));
                                }
                            };
                            // The Phase-1a snapshot may be stale after waiting
                            // on the lease: a peer Upload reinstall or a
                            // manifest change can commit in between. Recompute
                            // provenance and the trusted manifest under the
                            // lease and skip preparation on any mismatch so a
                            // stale Preset declaration (including the legacy
                            // pip --user fallback) never runs.
                            let record_result = store::BundleStore::new().get(&tool_id);
                            if repair_provenance_key(&record_result) != snapshot.provenance {
                                return None;
                            }
                            let manifest_result = match &record_result {
                                Ok(record) => self.trusted_dependency_manifest_with(
                                    &tool_id,
                                    None,
                                    record.as_ref(),
                                    Some(&current_installed),
                                ),
                                Err(error) => Err(ManagedDependencyError::Untrusted(format!(
                                    "dependency provenance for '{tool_id}' is unavailable: {error}"
                                ))),
                            };
                            if repair_manifest_state_key(&manifest_result)
                                != snapshot.manifest_state
                            {
                                return None;
                            }
                            let manifest_matches = match &manifest_result {
                                Ok(Some(current_manifest)) => match (
                                    serde_json::to_value(current_manifest),
                                    serde_json::to_value(&*manifest),
                                ) {
                                    (Ok(current), Ok(expected)) => current == expected,
                                    _ => false,
                                },
                                _ => false,
                            };
                            if !manifest_matches {
                                return None;
                            }
                            Some(self.install_python_deps(&manifest, python_override, true))
                        })();
                        match preparation {
                            Some(install) => {
                                #[cfg(test)]
                                pause_install_after_environment_for_test(&tool_id);
                                PreparedRepair::Prepared {
                                    manifest,
                                    install,
                                    snapshot,
                                }
                            }
                            None => PreparedRepair::Skip,
                        }
                    }
                }
            };
            prepared.push((tool_id, entry));
        }

        // Phase 2 (under the marketplace write transaction): apply the fast
        // state transitions (downgrade, runtime patch, prune). The deferred
        // companion sweeps are collected under the transaction and executed
        // right after its guard drops (R4-1, review #1038 M3/M6 — same
        // rationale as the uninstall path: the skill lane's uninstall parks
        // on the per-id import lock before joining the market write lock, so
        // it must never run under the transaction). An integrity `return`
        // below drops the not-yet-run sweeps: their consent rows are kept
        // (fail-closed), matching a crash between commit and sweep.
        let (repair_errors, deferred_companion_sweeps) = {
            let _write_txn = MarketplaceWriteTxn::begin()?;
            let current_installed: std::collections::HashSet<String> = match self
                .try_installed_ids_for_writer()
            {
                Ok(installed) => installed.into_iter().collect(),
                Err(error) => {
                    return Ok(vec![format!(
                        "python dependency repair skipped: installed registry unavailable: {error}"
                    )]);
                }
            };
            let mut repair_errors = Vec::new();
            let mut deferred_companion_sweeps = Vec::new();
            for (tool_id, prepared_repair) in prepared {
                let snapshot = match &prepared_repair {
                    PreparedRepair::Skip => continue,
                    PreparedRepair::ManifestError(_, snapshot)
                    | PreparedRepair::InvalidLock { snapshot, .. }
                    | PreparedRepair::PreflightSkipped { snapshot, .. }
                    | PreparedRepair::Prepared { snapshot, .. } => snapshot,
                };
                if !self.repair_snapshot_still_valid(
                    &tool_id,
                    current_installed.contains(&tool_id),
                    snapshot,
                ) {
                    continue;
                }
                match prepared_repair {
                    PreparedRepair::Skip => continue,
                    PreparedRepair::ManifestError(error, _) => match error {
                        ManagedDependencyError::Permanent(message) => {
                            self.downgrade_permanently_invalid_dependency(
                                &tool_id,
                                &message,
                                &mut repair_errors,
                                &mut deferred_companion_sweeps,
                            )?;
                        }
                        error => {
                            repair_errors.push(format!(
                                "tool '{tool_id}' dependency repair skipped: {}",
                                error.message()
                            ));
                        }
                    },
                    PreparedRepair::InvalidLock { message, .. } => {
                        // Never gated on the mcp.json preflight: no preparation ran
                        // for an invalid lock, and the deterministic Permanent
                        // downgrade must still commit.
                        self.downgrade_permanently_invalid_dependency(
                            &tool_id,
                            &message,
                            &mut repair_errors,
                            &mut deferred_companion_sweeps,
                        )?;
                    }
                    PreparedRepair::PreflightSkipped { error, .. } => {
                        repair_errors.push(format!(
                            "tool '{tool_id}' dependency repair skipped before dependency preparation: {error}"
                        ));
                    }
                    PreparedRepair::Prepared {
                        manifest, install, ..
                    } => {
                        let repair: Result<(), ManagedDependencyError> = (|| {
                            let environment = install?;
                            let Some(environment) = environment else {
                                return Ok(());
                            };
                            if !environment.site_packages.exists() {
                                return Err(ManagedDependencyError::Transient(format!(
                                    "prepared Python environment for '{tool_id}' is missing after dependency preparation"
                                )));
                            }
                            connectors::load_mcp_json_for_reconcile()
                                .map_err(ManagedDependencyError::Transient)?;
                            mcp_catalog::ensure_package_released(&tool_id)
                                .map_err(ManagedDependencyError::Transient)?;
                            let server_dir = mcp_catalog::package_mcp_dir(&tool_id);
                            let transaction =
                                MarketplaceStateTransaction::begin(&self.installed_file)
                                    .map_err(ManagedDependencyError::Integrity)?;
                            let result = self.patch_managed_python_runtime(
                                &manifest,
                                &server_dir,
                                &environment,
                            );
                            match result {
                                Ok(()) => transaction
                                    .commit()
                                    .map_err(ManagedDependencyError::Integrity),
                                Err(error) => {
                                    transaction.rollback().map_err(|rollback| {
                                        ManagedDependencyError::Integrity(format!(
                                            "{error}; marketplace state rollback failed: {rollback}"
                                        ))
                                    })?;
                                    Err(ManagedDependencyError::Transient(error))
                                }
                            }
                        })(
                        );

                        if let Err(error) = repair {
                            match error {
                                ManagedDependencyError::Transient(message)
                                | ManagedDependencyError::Untrusted(message) => {
                                    repair_errors.push(format!(
                                        "tool '{tool_id}' dependency repair will retry: {message}"
                                    ));
                                }
                                ManagedDependencyError::Permanent(message) => {
                                    self.downgrade_permanently_invalid_dependency(
                                        &tool_id,
                                        &message,
                                        &mut repair_errors,
                                        &mut deferred_companion_sweeps,
                                    )?;
                                }
                                ManagedDependencyError::Integrity(message) => {
                                    return Err(format!(
                                        "tool '{tool_id}' dependency repair integrity failure: {message}"
                                    ));
                                }
                            }
                        }
                    }
                }
            }
            // Once repair/downgrade persistent state is committed, physically removing unreferenced caches is retryable maintenance.
            // Orphan processes, antivirus, or indexers can briefly hold .pyd files on Windows; that must never block assistant startup.
            // Skip cleanup while transient failures exist: this round's active lock set may have shifted with a catalog upgrade while existing
            // mcp.json entries still target the old environment — pruning then would turn working tools permanently broken (review 2026-08-28).
            // (The prune stays inside the transaction — its registry read is
            // the writer variant; the deferred sweeps below only touch skill
            // dirs and consent rows.)
            if repair_errors.is_empty() {
                if let Err(error) = self.prune_from_committed_state() {
                    log::warn!(
                        "[marketplace] prune Python dependencies after repair failed: {error}"
                    );
                }
            } else {
                log::warn!(
                    "[marketplace] {} python tool(s) await dependency repair retry; environment prune deferred to a clean startup",
                    repair_errors.len()
                );
            }
            (repair_errors, deferred_companion_sweeps)
        };
        self.teardown_deferred_companion_skills(deferred_companion_sweeps);
        Ok(repair_errors)
    }

    /// Startup reconciliation between the installed registry (`installed.json`) and the
    /// engine's MCP server configuration (`mcp.json`). The install write path and the
    /// enable/disable path share no consistency check, so state from before the
    /// transaction journal existed (#249), a quarantined journal, an mcp.json that was
    /// reset after a parse failure, or a hand edit can leave `installed=true` tools
    /// without a usable mcp.json entry — spawn then fails on every session. For each
    /// installed tool that has a manifest:
    /// - a missing entry is restored with the exact fresh-install serialization
    ///   (local via `write_rebuilt_local_entry`, remote per manifest `servers`);
    /// - a local entry whose command/args reference an absolute path that no longer
    ///   exists — or a malformed entry (non-object, or no usable command) — is
    ///   rebuilt from the current manifest (fresh-install equivalent form). The
    ///   rebuild merges the preserved user fields (enabled/timeouts/
    ///   forward-compatible) in memory and writes once, so a crash can never leave
    ///   the fresh form without them (a hand-disabled tool must not come back
    ///   enabled);
    /// - a remote entry whose manifest-derived shape drifted is realigned in place;
    /// - a server key claimed by more than one installed tool has no single owner and
    ///   is left untouched (otherwise the tools would overwrite each other every
    ///   startup);
    /// - entries that are healthy or not owned by an installed tool are never touched
    ///   (custom/unknown entries keep the G4 guard semantics of `migrate_mcp_json_paths`).
    ///   An unparseable mcp.json is backed up and left untouched for that boot instead
    ///   of being reset — a reset would destroy the custom entries and preserved user
    ///   fields, re-creating the parse-failure drift listed above. The whole boot and
    ///   the user-action writers honor the same guarantee: every mcp.json writer
    ///   (install/uninstall, the retired-tool cleanup and the Python-repair downgrade
    ///   that route through them, the builtin upsert) either consults
    ///   `mcp_json_unparseable`, refuses via `load_mcp_json_for_reconcile`, or parses
    ///   with a clean `Err` — so the original bytes survive every writer until the
    ///   user fixes or removes the file.
    /// Idempotent: a second run on healthy state performs zero writes. Per-tool failures
    /// never block startup. A credential that is absent from the store degrades: the
    /// entry is restored/rebuilt without its credential wiring and the auth failure
    /// surfaces through the MCP boot receipt; a credential-store read failure fails
    /// that tool's restore as a skip message, so the next startup retries instead of
    /// baking a transient fault into a permanently unwired entry. Runs before the
    /// Python dependency repair so a restored entry can be upgraded to the
    /// managed-runtime form in the same startup.
    pub fn reconcile_installed_mcp_entries(&self) -> Result<Vec<String>, String> {
        // 回归路径经 rebuild_local_mcp_entry → ensure_package_released →
        // release_package 重入市场写锁（锁序见 MarketplaceWriteTxn）。
        let _write_txn = MarketplaceWriteTxn::begin()?;
        let mut actions = Vec::new();
        // An unparseable mcp.json is backed up and left untouched this boot:
        // the snapshot would read every entry as missing and the restores
        // would reset the file, destroying custom entries and preserved user
        // fields (see `load_mcp_json_for_reconcile`). The startup maintenance
        // extends the same preservation to the rest of the boot by keeping
        // the builtin upsert off the file too (`mcp_json_unparseable`).
        if let Err(error) = connectors::load_mcp_json_for_reconcile() {
            actions.push(error);
            return Ok(actions);
        }
        // Resolve manifests first so key ownership across tools is known before any
        // write decision (see `key_owners` below). Writer-variant registry read
        // (round-20 MAJOR A): this fn holds MARKETPLACE_TRANSACTION_LOCK, so the
        // corrupt branch runs the full quarantine + rebuild + persist recovery and
        // an unreadable file propagates as Err — the boot caller surfaces it as the
        // `mcp_reconcile:failed` marker (extraction.rs) instead of reconcile
        // silently working off an empty set (`installed_ids()` collapses Err to
        // empty: the exact "everything looks unclaimed" hazard the doctrine
        // comment on `write_installed` names).
        let mut manifests = Vec::new();
        let mut seen_ids = std::collections::HashSet::new();
        for tool_id in self.try_installed_ids_for_writer()? {
            if ENGINE_OWNED_MCP_SERVER_KEYS.contains(&tool_id.as_str()) {
                // Say why instead of skipping silently: a tool whose id collides
                // with an engine-owned key would otherwise look installed-but-
                // never-reconciled with no trace in the startup timeline.
                actions.push(format!(
                    "tool '{tool_id}' has an engine-reserved mcp.json key; left untouched"
                ));
                continue;
            }
            if !seen_ids.insert(tool_id.clone()) {
                continue; // duplicated id in installed.json — reconcile it once
            }
            // Same manifest precedence as install_inner: the embedded snapshot wins for
            // catalog tools; disk manifests serve custom/uploaded packages only.
            match mcp_catalog::embedded_manifest(&tool_id) {
                Ok(Some(manifest)) => manifests.push(manifest),
                Ok(None) => match self.load_manifest(&tool_id) {
                    Some(manifest) => manifests.push(manifest),
                    None => {
                        actions.push(format!(
                            "tool '{tool_id}' has no manifest; mcp.json entries left untouched"
                        ));
                    }
                },
                Err(error) => {
                    actions.push(format!(
                        "tool '{tool_id}' embedded manifest is invalid; mcp.json entries left untouched: {error}"
                    ));
                }
            }
        }
        // A key — a local tool id, or a remote manifest server name — claimed by more
        // than one installed tool has no single owner. Two uploaded remote packages
        // declaring the same server name would otherwise realign the shared entry
        // against each manifest in turn on every startup: a write-flip war with a
        // permanent loser. Contested keys are therefore never reconciled.
        let mut key_owners: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
        for manifest in &manifests {
            let keys: Vec<&str> = if manifest.servers.is_empty() {
                vec![manifest.id.as_str()]
            } else {
                manifest.servers.iter().map(|s| s.name.as_str()).collect()
            };
            for key in keys {
                *key_owners.entry(key).or_default() += 1;
            }
        }
        // Single decision-time read; the actual writes re-read mcp.json under the
        // connector lock, and exclusively-owned keys of different tools never overlap.
        let snapshot = connectors::read_mcp_servers_snapshot();
        for manifest in &manifests {
            if manifest.servers.is_empty() {
                if key_owners.get(manifest.id.as_str()).copied().unwrap_or(1) > 1 {
                    actions.push(format!(
                        "tool '{}' mcp.json entry key is claimed by multiple installed tools; left untouched",
                        manifest.id
                    ));
                    continue;
                }
                self.reconcile_local_mcp_entry(manifest, &snapshot, &mut actions);
            } else {
                // Three-way split: engine-reserved keys are reported and skipped
                // outright (whatever their owner count), and the rest partition
                // into single-owner (reconcilable) vs multi-owner (contested).
                let (reserved, claimable): (Vec<&types::RemoteServer>, Vec<&types::RemoteServer>) =
                    manifest.servers.iter().partition(|server| {
                        ENGINE_OWNED_MCP_SERVER_KEYS.contains(&server.name.as_str())
                    });
                let (exclusive, contested): (Vec<&types::RemoteServer>, Vec<&types::RemoteServer>) =
                    claimable.into_iter().partition(|server| {
                        key_owners.get(server.name.as_str()).copied().unwrap_or(1) <= 1
                    });
                if !reserved.is_empty() {
                    let names = reserved
                        .iter()
                        .map(|server| server.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    actions.push(format!(
                        "tool '{}': mcp.json server key(s) reserved by the engine left untouched: {names}",
                        manifest.id
                    ));
                }
                if !contested.is_empty() {
                    let names = contested
                        .iter()
                        .map(|server| server.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    actions.push(format!(
                        "tool '{}': mcp.json server key(s) claimed by multiple installed tools left untouched: {names}",
                        manifest.id
                    ));
                }
                if exclusive.is_empty() {
                    continue;
                }
                match self.reconcile_remote_mcp_entries(manifest, &exclusive) {
                    Ok(Some(change)) => actions.push(format!("tool '{}': {change}", manifest.id)),
                    Ok(None) => {}
                    Err(error) => actions.push(format!(
                        "tool '{}' remote entry reconciliation skipped: {error}",
                        manifest.id
                    )),
                }
            }
        }
        Ok(actions)
    }

    /// Reconcile the single mcp.json entry a local tool owns (keyed by its id).
    /// A healthy entry (usable command, no dead absolute target) is never
    /// touched — including an enabled entry whose required secret env is
    /// missing: the credential rule is enforced here only where this path
    /// already writes, so a legacy local entry left enabled-unwired by an
    /// older build stays enabled (the remote reconcile does migrate its
    /// counterparts). A dead-target entry and a malformed entry (non-object,
    /// or no usable command — the engine could never have launched it) are
    /// rebuilt; the rebuild carries the user-owned fields (enabled/timeouts/
    /// forward-compatible) across in the same single write, with two
    /// exceptions: a rebuilt entry whose required credential no longer
    /// resolves is written `disabled: true` under the credential rule,
    /// overriding a preserved `disabled: false` — the note discloses it —
    /// and a rebuilt entry with no credential gap keeps a preserved
    /// `disabled: true` (the file carries no mark separating a user's hand
    /// stop from the app's own earlier auto-disable, and a repair is not a
    /// user request to re-enable) — the note discloses that too.
    fn reconcile_local_mcp_entry(
        &self,
        manifest: &ToolManifest,
        snapshot: &serde_json::Map<String, serde_json::Value>,
        actions: &mut Vec<String>,
    ) {
        let Some(entry) = snapshot.get(&manifest.id) else {
            match self.rebuild_local_mcp_entry(manifest, &serde_json::Map::new()) {
                Ok(missing_secrets) => {
                    let mut note =
                        format!("tool '{}': restored missing mcp.json entry", manifest.id);
                    if let Some(caveat) = Self::credential_disabled_caveat(&missing_secrets) {
                        note.push_str(&caveat);
                    }
                    actions.push(note);
                }
                Err(error) => actions.push(format!(
                    "tool '{}' missing mcp.json entry not restored: {error}",
                    manifest.id
                )),
            }
            return;
        };
        // A usable entry launches something: an object with a non-empty string
        // command. Anything else (hand-edited garbage, a wiped shape) takes the
        // same rebuild path as a dead target instead of being silently skipped
        // while every session spawn keeps failing.
        let usable_command = entry
            .as_object()
            .and_then(|object| object.get("command"))
            .and_then(|value| value.as_str())
            .is_some_and(|command| !command.is_empty());
        let dead = connectors::dead_local_entry_target(entry);
        if usable_command && dead.is_none() {
            return; // healthy entry → zero writes
        }
        let reason = match dead {
            Some(dead) => format!("dead path {dead}"),
            None => "malformed entry with no usable command".to_string(),
        };
        // Preserve the user-owned fields of a salvageable object; a non-object
        // entry has nothing to preserve.
        let preserved = entry
            .as_object()
            .map(|object| {
                object
                    .iter()
                    .filter(|(k, _)| !matches!(k.as_str(), "command" | "args" | "env"))
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        match self.rebuild_local_mcp_entry(manifest, &preserved) {
            Ok(missing_secrets) => {
                let mut note = format!(
                    "tool '{}': rebuilt mcp.json entry with {reason}",
                    manifest.id
                );
                // The rebuild re-derives env from the manifest and the credential
                // store; install-time (or hand-edited) env values that neither
                // source can reproduce are gone. Name the keys so the note is
                // actionable — never their values, which may be sensitive.
                if let Some(caveat) = Self::dropped_local_env_keys(manifest, entry) {
                    note.push_str(&caveat);
                }
                if let Some(caveat) = Self::credential_disabled_caveat(&missing_secrets) {
                    note.push_str(&caveat);
                } else if entry.get("disabled").and_then(|v| v.as_bool()) == Some(true) {
                    // No gap and the old entry still carries `disabled: true`:
                    // the rebuild kept the flag (a hand stop or a previous
                    // auto-disable — the file cannot say which), so name it —
                    // otherwise readiness reports Ready while the tool never
                    // launches.
                    note.push_str(
                        "; its preserved disabled flag was kept — the rebuilt \
                         entry stays disabled",
                    );
                }
                actions.push(note);
            }
            Err(error) => actions.push(format!(
                "tool '{}' mcp.json entry ({reason}) not rebuilt: {error}",
                manifest.id
            )),
        }
    }

    /// Env keys of a dead/malformed local entry that the fresh-install rebuild
    /// cannot reproduce: anything outside the manifest's declarative env,
    /// secret channels, and secret-or-sensitive config fields — i.e.
    /// install-time user input or a hand edit. The config-field guard mirrors
    /// the rebuild's degrade branch (`build_local_server_entry` re-derives a
    /// config field only when it is secret or sensitive by name), so a
    /// non-secret install-time env value is disclosed as dropped instead of
    /// being silently assumed reproducible. Key names only, never values.
    fn dropped_local_env_keys(
        manifest: &types::ToolManifest,
        old_entry: &serde_json::Value,
    ) -> Option<String> {
        let old_env = old_entry.get("env")?.as_object()?;
        let mut reproducible = std::collections::HashSet::new();
        reproducible.extend(manifest.env.keys().cloned());
        reproducible.extend(manifest.secret_env.iter().map(|s| s.key.clone()));
        reproducible.extend(
            manifest
                .config_fields
                .iter()
                .filter(|field| {
                    field.target == "env"
                        && (field.secret || secrets::is_sensitive_key_name(&field.key))
                })
                .map(|field| field.key.clone()),
        );
        let dropped: Vec<&str> = old_env
            .keys()
            .map(String::as_str)
            .filter(|key| !reproducible.contains(*key))
            .collect();
        if dropped.is_empty() {
            return None;
        }
        Some(format!(
            "; its env key(s) {} came from install-time input or a hand edit and were not \
             preserved — reinstall the tool to re-enter them",
            dropped.join(", ")
        ))
    }

    /// Recreate a local tool's mcp.json entry with the exact fresh-install form,
    /// merging `preserved` user-owned fields (everything except command/args/env)
    /// into the same single write (see
    /// `write_rebuilt_local_entry`). The package is released/verified first, and
    /// the rebuild is refused when the manifest-derived command is empty or its
    /// absolute command/script target would not exist — never write a knowingly
    /// dead entry, and never rewrite the same dead target on every startup.
    /// Returns the required-credential keys whose wiring could not be
    /// restored (empty = fully wired); the callers turn a non-empty list
    /// into the disabled-entry caveat, and a preserved `disabled: true`
    /// that survives a gapless rebuild into the kept-flag disclosure on
    /// the note.
    fn rebuild_local_mcp_entry(
        &self,
        manifest: &ToolManifest,
        preserved: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<Vec<String>, String> {
        mcp_catalog::ensure_package_released(&manifest.id)?;
        let server_dir = mcp_catalog::package_mcp_dir(&manifest.id);
        // Judge exactly the launch target the writer produces, via the same
        // derivation (`local_server_command`/`local_server_args`).
        let command = mcp_catalog::local_server_command(manifest);
        if command.is_empty() {
            // An empty command can never launch (the healthy check requires a
            // non-empty command), so rebuilding would rewrite the identical
            // dead entry on every startup; refuse and surface it instead.
            return Err(format!("tool '{}' manifest command is empty", manifest.id));
        }
        if Path::new(&command).is_absolute() && !Path::new(&command).exists() {
            return Err(format!("package command {} is missing", command));
        }
        for arg in mcp_catalog::local_server_args(manifest, &server_dir) {
            let path = Path::new(&arg);
            if path.is_absolute() && !path.exists() {
                return Err(format!("package script {} is missing", path.display()));
            }
        }
        self.write_rebuilt_local_entry(manifest, &server_dir, preserved.clone())
    }

    /// The disable-rule caveat appended to local rebuild/restore notes when the
    /// written entry carries `disabled: true` because a required credential no
    /// longer resolves: an entry that cannot authenticate must not be enabled
    /// (enabling it only guarantees auth failures on first use). "Written"
    /// covers both callers — the entry is restored or rebuilt, and either way
    /// the flag lands in the same write. Names the keys, never their values,
    /// and the reinstall fix — the same word the `dropped_local_env_keys`
    /// caveat uses and the action the store card actually offers (Configure).
    fn credential_disabled_caveat(missing_secrets: &[String]) -> Option<String> {
        if missing_secrets.is_empty() {
            return None;
        }
        Some(format!(
            "; no stored credential for {} — the entry was written disabled; reinstall \
             the tool to re-enter it and enable",
            missing_secrets.join(", ")
        ))
    }

    #[cfg(test)]
    fn install_with_python(
        &self,
        tool_id: &str,
        user_config: &std::collections::HashMap<String, String>,
        python_command: &str,
    ) -> Result<(), String> {
        self.install_inner(
            tool_id,
            user_config,
            store::BundleSource::Preset,
            Some(python_command),
            false,
        )
    }

    /// manifest 声明的配套技能 id(装该 MCP 时一并装、卸时一并删)。
    /// uninstall 不删 manifest 文件,故卸载后仍可读到。
    pub fn companion_skills(&self, tool_id: &str) -> Vec<String> {
        self.load_manifest(tool_id)
            .map(|m| m.companion_skills)
            .unwrap_or_default()
    }

    /// Companion skills declared only by uninstalled connectors, i.e. with no live
    /// claimant left. Cleanup uses this to remove leftover directories; a skill still claimed by any installed connector must be kept.
    ///
    /// Round-17 minor 5: the installed set feeds a **destructive** decision
    /// (leftover companion directories get deleted), so the collapsing
    /// `installed_ids()` (Err → empty → everything looks unclaimed → delete)
    /// is the wrong read here; the writer variant fails loudly and the caller
    /// skips the deletion pass.
    pub fn unavailable_companion_skills(&self) -> Result<Vec<String>, String> {
        self.unavailable_companion_skills_with_installed(self.try_installed_ids_for_writer())
    }

    /// [`Self::unavailable_companion_skills`] for callers OUTSIDE the market
    /// write transaction (the deferred companion sweep): the same computation
    /// through the read-only registry variant — the writer variant's
    /// corrupt-recovery persistence is only legal while
    /// MARKETPLACE_TRANSACTION_LOCK is held.
    fn unavailable_companion_skills_without_market_txn(&self) -> Result<Vec<String>, String> {
        self.unavailable_companion_skills_with_installed(self.try_installed_ids())
    }

    fn unavailable_companion_skills_with_installed(
        &self,
        installed: Result<Vec<String>, String>,
    ) -> Result<Vec<String>, String> {
        let installed: std::collections::HashSet<String> = installed?.into_iter().collect();
        let mut declared = std::collections::HashSet::new();
        let mut active = std::collections::HashSet::new();
        for manifest in self.available_tools() {
            for skill_id in manifest.companion_skills {
                declared.insert(skill_id.clone());
                if installed.contains(&manifest.id) {
                    active.insert(skill_id);
                }
            }
        }
        Ok(declared.difference(&active).cloned().collect())
    }

    pub fn oauth_remote_server_name(&self, tool_id: &str) -> Option<String> {
        self.load_manifest(tool_id)?
            .servers
            .into_iter()
            .find(|server| server.requires_oauth())
            .map(|server| server.name)
    }

    // --- internal ---

    pub(crate) fn load_manifest(&self, tool_id: &str) -> Option<ToolManifest> {
        // 新布局优先（上传包/解压包落盘 `bundles/<id>/mcp/manifest.json`）；
        // 内嵌预设回退到编译期 catalog。旧布局 `bundle/mcp-servers/` 已退役，不再回退读取。
        let new_path = mcp_catalog::package_mcp_dir(tool_id).join("manifest.json");
        // Hardened open: reachable from connect/oauth/
        // dependency flows under the per-id import lock — a planted FIFO at
        // the manifest path would otherwise block this read while the lock
        // is held. Read failure falls through to the embedded catalog, as
        // before.
        if let Ok(content) = read_private_data_file(&new_path) {
            if let Ok(manifest) = serde_json::from_str(&content) {
                return Some(manifest);
            }
        }
        let spec = mcp_catalog::spec_for(tool_id)?;
        serde_json::from_str(spec.manifest_json).ok()
    }

    /// Resolve the only manifest allowed to authorize automatic dependency execution.
    /// Disk manifests remain valid connector metadata, but never establish dependency trust.
    fn embedded_dependency_manifest(
        &self,
        tool_id: &str,
    ) -> Result<Option<ToolManifest>, ManagedDependencyError> {
        if let Some(spec) = mcp_catalog::spec_for(tool_id) {
            return serde_json::from_str(spec.manifest_json)
                .map(Some)
                .map_err(|error| {
                    ManagedDependencyError::Permanent(format!(
                        "embedded dependency manifest for '{tool_id}' is invalid: {error}"
                    ))
                });
        }
        #[cfg(test)]
        if let Some(manifest) = TEST_TRUSTED_DEPENDENCY_MANIFESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(tool_id)
            .cloned()
        {
            return Ok(Some(manifest));
        }
        Ok(None)
    }

    /// Under the commit write transaction, verify the tool is still installed
    /// with the exact Phase-1 Preset provenance record and trusted manifest.
    /// ABA swaps (uninstall + Upload landing or Preset reinstall), `installed_at`
    /// or fingerprint changes, and manifest changes all fail closed by skipping.
    fn repair_snapshot_still_valid(
        &self,
        tool_id: &str,
        is_currently_installed: bool,
        snapshot: &RepairToolSnapshot,
    ) -> bool {
        if !is_currently_installed {
            return false;
        }
        let current_provenance = store::BundleStore::new().get(tool_id);
        if repair_provenance_key(&current_provenance) != snapshot.provenance {
            return false;
        }
        let current_manifest = self.trusted_dependency_manifest(tool_id, None);
        repair_manifest_state_key(&current_manifest) == snapshot.manifest_state
    }

    /// Initial preset installation is anchored directly by the embedded catalog because its
    /// mirror record does not exist yet. Every later installed-state operation additionally
    /// requires an intact Preset mirror and fails closed for Upload or unknown provenance.
    ///
    /// Uses the read-only installed registry snapshot (`try_installed_ids`) when the
    /// provenance record is absent: this preflight runs BEFORE `MarketplaceWriteTxn`
    /// is acquired so dependency resolution can stay outside the global write lock;
    /// corrupt-registry persistence remains owned by the transaction-holding writer.
    fn trusted_dependency_manifest(
        &self,
        tool_id: &str,
        install_source: Option<&store::BundleSource>,
    ) -> Result<Option<ToolManifest>, ManagedDependencyError> {
        let record = store::BundleStore::new().get(tool_id).map_err(|error| {
            ManagedDependencyError::Untrusted(format!(
                "dependency provenance for '{tool_id}' is unavailable: {error}"
            ))
        })?;
        if record.is_some() {
            return self.trusted_dependency_manifest_with(
                tool_id,
                install_source,
                record.as_ref(),
                None,
            );
        }
        let installed = self
            .try_installed_ids()
            .map_err(ManagedDependencyError::Integrity)?;
        self.trusted_dependency_manifest_with(
            tool_id,
            install_source,
            None,
            Some(installed.as_slice()),
        )
    }

    /// [`Self::trusted_dependency_manifest`] with the provenance record and
    /// the committed installed set supplied by the caller (round-24 minor
    /// 12): batch consumers read the registry once instead of once per id.
    /// `installed_ids: None` falls back to the writer read, exactly as before.
    fn trusted_dependency_manifest_with(
        &self,
        tool_id: &str,
        install_source: Option<&store::BundleSource>,
        record: Option<&store::BundleRecord>,
        installed_ids: Option<&[String]>,
    ) -> Result<Option<ToolManifest>, ManagedDependencyError> {
        let Some(manifest) = self.embedded_dependency_manifest(tool_id)? else {
            return Ok(None);
        };
        if manifest.pip_dependencies.is_empty() && manifest.python_dependencies.is_none() {
            return Ok(Some(manifest));
        }

        if install_source.is_some_and(|source| !matches!(source, store::BundleSource::Preset)) {
            return Ok(None);
        }

        let Some(record) = record else {
            // An install-in-progress call (install_source = the source being
            // installed) legitimately has no committed provenance yet — the
            // manifest is trusted for that lane, exactly as the pre-round-24
            // match guard read.
            let known_installed = match installed_ids {
                Some(ids) => ids.iter().any(|id| id == tool_id),
                None => self
                    .try_installed_ids_for_writer()
                    .map_err(ManagedDependencyError::Integrity)?
                    .iter()
                    .any(|id| id == tool_id),
            };
            return if install_source.is_some() && !known_installed {
                Ok(Some(manifest))
            } else {
                Err(ManagedDependencyError::Untrusted(format!(
                    "dependency provenance for installed preset '{tool_id}' is missing"
                )))
            };
        };
        if record.installed && matches!(record.source, store::BundleSource::Preset) {
            return Ok(Some(manifest));
        }
        Err(ManagedDependencyError::Untrusted(format!(
            "dependency provenance for '{tool_id}' is not a live preset ({})",
            record.source
        )))
    }

    #[cfg(test)]
    fn trust_dependency_manifest_for_test(manifest: ToolManifest) {
        TEST_TRUSTED_DEPENDENCY_MANIFESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(manifest.id.clone(), manifest);
    }

    /// pinvou3 工具开关:把"连接器 id 列表"映射成"模型可见工具全名"
    /// (`mcp_{server}_{tool}`,小写 —— 引擎 `command_denies_tool` 按小写精确匹配)。
    /// 关一个连接器要把它名下所有工具都列出来。
    pub fn model_tool_names(&self, connector_ids: &[String]) -> Vec<String> {
        let mut names = Vec::new();
        for cid in connector_ids {
            if let Some(m) = self.load_manifest(cid) {
                for server in &m.servers {
                    names.push(format!("mcp_{}_*", server.name).to_ascii_lowercase());
                }
                for t in &m.mcp_tools {
                    // manifest 的 mcp_tools 不统一:部分已是全名(mcp_xxx_yyy),部分是裸工具名。
                    // 已带 `mcp_` 前缀的原样用,否则补 `mcp_{id}_` —— 与引擎 mcp_{server}_{tool} 对齐。
                    let name = if t.starts_with("mcp_") {
                        t.clone()
                    } else {
                        format!("mcp_{}_{}", m.id, t)
                    };
                    names.push(name.to_ascii_lowercase());
                }
            }
        }
        names
    }

    fn save_installed(&self, ids: &[String]) -> Result<(), String> {
        #[cfg(test)]
        if FAIL_NEXT_INSTALLED_WRITE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err("test injection: installed.json write failed".to_string());
        }
        let json = serde_json::to_string_pretty(ids).map_err(|e| e.to_string())?;
        // write_atomic_file 自带 ensure-parent（create_dir_all）与私有原子写，
        // 不在此重复——installed_file 由数据根 join 而来，必有父级。
        write_atomic_file(&self.installed_file, json.as_bytes())
    }

    /// Unregister `tool_id` from mcp.json + installed.json inside an open
    /// `MarketplaceStateTransaction`（uninstall 与修复降级共用这一段）。
    /// 不变量（两处调用点相同）：写入器拒绝（坏 mcp.json）必须是事务闭包内
    /// 第一个操作——事务快照只覆盖 mcp.json / installed.json，bundles.json
    /// 镜像与包目录在快照之外，拒绝若发生在它们之后，回滚将不完整。调整
    /// 顺序前先读这条。
    fn remove_registration_locked(&self, tool_id: &str) -> Result<(), String> {
        self.remove_from_mcp_json(tool_id)?;
        let mut installed = self.try_installed_ids_for_writer()?;
        installed.retain(|id| id != tool_id);
        self.save_installed(&installed)
    }

    /// Rebuilds the installed set from mcp.json. Returning Err = the
    /// completeness of the recovered set cannot be **proven** (mcp.json
    /// missing/unreadable/corrupt/no servers key) — the caller must treat it
    /// as "installed set unknown" and must not persist an empty set as fact
    /// (review #455 R8-1). Valid JSON + a servers object is sufficient proof
    /// (the recovered set may legitimately be empty: mcp.json may simply have
    /// no packages registered).
    fn recover_installed_ids_from_mcp(&self) -> Result<Vec<String>, String> {
        // Hardened read: same private-home consent-adjacent
        // surface as read_installed.
        let content = match read_private_data_file(&paths::mcp_config_path()) {
            Ok(c) => c,
            Err(error) => return Err(format!("mcp.json is missing or unreadable: {error}")),
        };
        let Ok(mcp) = serde_json::from_str::<serde_json::Value>(&content) else {
            return Err("mcp.json is corrupt".to_string());
        };
        let Some(servers) = mcp.get("servers").and_then(|s| s.as_object()) else {
            return Err("mcp.json has no servers object".to_string());
        };
        let mut recovered = Vec::new();
        for manifest in self.available_tools() {
            let registered = if manifest.servers.is_empty() {
                servers.contains_key(&manifest.id)
            } else {
                manifest
                    .servers
                    .iter()
                    .any(|server| servers.contains_key(&server.name))
            };
            if registered && !recovered.contains(&manifest.id) {
                recovered.push(manifest.id);
            }
        }
        Ok(recovered)
    }
}

#[cfg(test)]
// Tests borrow platform::paths::tests::ENV_LOCK (std Mutex) to serialize global env access;
// cargo test runs test threads in parallel, but env-writing tests are mutually serialized, and
// the lock is held across await only inside a current_thread runtime with no reentrant path,
// so it cannot deadlock.
#[allow(clippy::await_holding_lock)]
pub(crate) mod tests {
    use super::*;
    use crate::platform::credential_store::{
        CredentialError, CredentialReference, CredentialStore, MemoryCredentialStore,
    };
    use crate::platform::paths::tests::{ENV_LOCK, EnvVarGuard};
    use secrets::{
        mcp_secret_env_var, mcp_secret_reference, snapshot_secret_values, store_secret_value,
    };
    use sha2::{Digest, Sha256};
    use std::future::Future;
    use std::io::{Cursor, Write as _};
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    // The ROOT-SKIP helpers are `#[cfg(all(test, unix))]`; their callers are
    // `#[cfg(unix)]` tests.
    #[cfg(unix)]
    use crate::platform::test_support::{dir_read_only_or_skip, file_unreadable_or_skip};

    /// List the quarantine copies minted beside `path`: the regular files
    /// whose name starts with `{path's file name}{marker}` in `path`'s parent
    /// (the production sidecar naming is `{name}.corrupt.{ts}` — see
    /// `backup_corrupt_json_file`). The regular-file filter keeps the
    /// no-sibling rule's FIFO skip. Shared with scope.rs's
    /// tests, which import it as
    /// `crate::features::marketplace::tests::quarantine_backups`; callers
    /// wanting the count use `.len()`.
    pub(crate) fn quarantine_backups(
        path: &std::path::Path,
        marker: &str,
    ) -> Vec<std::path::PathBuf> {
        let parent = path.parent().unwrap();
        let prefix = format!("{}{marker}", path.file_name().unwrap().to_string_lossy());
        std::fs::read_dir(parent)
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry.file_name().to_string_lossy().starts_with(&prefix)
                    && entry.file_type().map(|t| t.is_file()).unwrap_or(false)
            })
            .map(|entry| entry.path())
            .collect()
    }

    /// Count the `.corrupt.` quarantine copies beside `path` — the pre-
    /// generalization name, kept for scope.rs's existing imports. Prefer
    /// [`quarantine_backups`].
    pub(crate) fn corrupt_sibling_count(path: &std::path::Path) -> usize {
        quarantine_backups(path, ".corrupt.").len()
    }

    /// Panic-safe cleanup for the two temp-home harnesses: a
    /// failing assertion unwinds past this guard, so a leaked in-process
    /// secret registry or temp dir can no longer cascade unrelated failures
    /// into every later test in the binary. Env vars are restored by the
    /// paired `EnvVarGuard` (paths::tests); ENV_LOCK is held by the harness
    /// throughout, so the drop order of the two guards is immaterial.
    struct RestoreEnv {
        prev_secrets: std::collections::HashMap<String, String>,
        dir: std::path::PathBuf,
    }

    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            secrets::restore_secret_values(std::mem::take(&mut self.prev_secrets));
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Source-shape pin for the `MarketplaceWriteTxn` lock-order invariant:
    /// `_transaction_guard` must be declared BEFORE `_market_write_lock` so
    /// Rust's in-order field drop releases the transaction lock first and the
    /// cross-process market write lock last (see the struct's lock-order
    /// doc). A field swap compiles clean and breaks the release-order
    /// exclusion — the market lock would drop while a transaction is still
    /// open, letting another thread enter under it — with every behavioral
    /// test green; this PR itself shipped the order inverted once before
    /// fixing it. (The acquire-order ABBA risk is the struct doc's subject;
    /// this pin guards the Drop half of that contract.)
    #[test]
    fn write_transaction_drops_the_market_lock_last() {
        let source = include_str!("mod.rs").replace("\r\n", "\n");
        let struct_start = source
            .find("struct MarketplaceWriteTxn {")
            .expect("MarketplaceWriteTxn struct must exist");
        let struct_body = &source[struct_start
            ..source[struct_start..]
                .find('}')
                .map(|i| struct_start + i)
                .expect("MarketplaceWriteTxn struct must close")];
        let guard = struct_body
            .find("_transaction_guard:")
            .expect("transaction guard field must exist");
        let market = struct_body
            .find("_market_write_lock:")
            .expect("market write lock field must exist");
        assert!(
            guard < market,
            "_transaction_guard must be declared before _market_write_lock: \
             in-order field drop must release the transaction lock first"
        );
    }

    /// The post-commit companion cleanup must keep a deny
    /// entry when that skill's own teardown fails — the skill is still on
    /// disk, so removing the entry would silently re-enable it. Broken
    /// bundles.json makes the skill uninstall abort fail-closed while the
    /// directory stays put; the store and scope files are independent, so
    /// only the companion teardown is affected.
    #[test]
    fn companion_cleanup_keeps_deny_entry_when_skill_uninstall_fails() {
        use crate::features::marketplace::ConnectorScope;
        use crate::features::marketplace::scope::{
            load_disabled_bundles_for, save_disabled_bundles_for,
        };
        with_temp_home(|| {
            // The catalog's tencent-docs package declares companion
            // tencent-docs-skill; give it the installed companion layout.
            let skill_dir = paths::pinvou3_home()
                .join("bundles")
                .join("tencent-docs")
                .join("skills")
                .join("tencent-docs");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(skill_dir.join("SKILL.md"), "companion body").unwrap();
            save_disabled_bundles_for(ConnectorScope::Plain, &["tencent-docs-skill".to_string()])
                .unwrap();

            // Phase 1: broken store -> skill uninstall aborts fail-closed ->
            // the deny entry must survive. (The deferred-sweep split: the
            // strip's `unavailable` read only touches installed.json, so it
            // succeeds despite the broken store and the sweep IS returned;
            // the deferred teardown then runs and its
            // SkillMarketplaceManager::uninstall aborts fail-closed inside
            // uninstall_locked's bundles.json store read.)
            let store_path = paths::pinvou3_home()
                .join("marketplace")
                .join("bundles.json");
            std::fs::create_dir_all(&store_path).unwrap();
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let deferred = mgr.strip_uninstalled_scope_state(
                "tencent-docs",
                false,
                &[("tencent-docs-skill".to_string(), "tencent-docs".to_string())],
                false,
            );
            mgr.teardown_deferred_companion_skills(deferred.into_iter().collect());
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"tencent-docs-skill".to_string()),
                "a failed post-commit companion uninstall must keep the deny entry (fail-closed)"
            );

            // Phase 2: store readable again -> teardown succeeds -> the entry
            // is removed with the skill actually gone.
            std::fs::remove_dir_all(&store_path).unwrap();
            let deferred = mgr.strip_uninstalled_scope_state(
                "tencent-docs",
                false,
                &[("tencent-docs-skill".to_string(), "tencent-docs".to_string())],
                false,
            );
            mgr.teardown_deferred_companion_skills(deferred.into_iter().collect());
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain)
                    .contains(&"tencent-docs-skill".to_string()),
                "a successful companion uninstall removes the deny entry as before"
            );
        });
    }

    /// R4-1 ABBA regression (review #1038 M3/M6, P2). The deferred companion
    /// sweep must park on the per-id `import_lock` with NO market write
    /// transaction held: pre-fix, the in-transaction strip called
    /// `SkillMarketplaceManager::uninstall` while holding
    /// `LOCK_SECTION` + `MARKETPLACE_TRANSACTION_LOCK` (held by
    /// `MarketplaceWriteTxn` across the whole strip), so a standalone skill
    /// install/zip-import/display-edit of the same companion id — which takes
    /// `import_lock(X)` first and then queues on `LOCK_SECTION`
    /// (plugin_import.rs) — deadlocked both sides with zero timeouts. Three
    /// shipped catalog tools declare companion skills and the skill lane
    /// takes no landing lease, so the pairing is reachable in production.
    ///
    /// Bounded on purpose: pre-fix this test FAILS at the market-lock probe
    /// after ~5s (the probe's `MarketplaceWriteTxn::begin()` cannot complete
    /// within its 3s bound because the parked uninstaller holds the locks);
    /// it does NOT hang CI — every wait is `recv_timeout`, all workers are
    /// joined before the verdict, and the fixture releases the import lock so
    /// the parked uninstaller always finishes. Post-fix the probe acquires
    /// immediately while the sweep waits on the import lock, and everything
    /// completes once the fixture releases it.
    #[test]
    fn companion_sweep_parks_on_the_import_lock_without_holding_the_market_lock() {
        use crate::features::marketplace::ConnectorScope;
        use crate::features::marketplace::scope::{
            load_disabled_bundles_for, save_disabled_bundles_for,
        };
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "abba-tool",
                "AbbaTool",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "companion_skills":["abba-comp"]"#,
            );
            let skill_dir =
                crate::platform::paths::bundles_root().join("abba-tool/skills/abba-comp");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(skill_dir.join("SKILL.md"), "---\nname: abba-comp\n---\n").unwrap();
            store::plant_installed_record("abba-tool", store::BundleSource::Preset);
            write_installed_ids(&["abba-tool".to_string()]);
            save_disabled_bundles_for(
                ConnectorScope::Plain,
                &["abba-tool".to_string(), "abba-comp".to_string()],
            )
            .unwrap();

            // The peer skill-lane writer's shape: hold the companion id's
            // per-id import lock (the lock a standalone skill install of
            // `abba-comp` holds while it queues on the market write lock).
            let import_lock = plugin_import::import_lock_for("abba-comp");
            let import_guard = import_lock.lock().unwrap_or_else(|p| p.into_inner());

            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
                let result = mgr.uninstall("abba-tool");
                let _ = tx.send(result);
            });
            // Both pre-fix and post-fix the uninstaller must be parked here
            // (pre-fix: inside the in-transaction strip; post-fix: in the
            // deferred sweep) — the park itself proves the sweep reaches the
            // companion teardown.
            assert!(
                rx.recv_timeout(std::time::Duration::from_secs(2)).is_err(),
                "the uninstall must block while the fixture holds the companion import lock"
            );

            // The discriminator: a bounded market write transaction
            // acquisition while the uninstaller is parked. Pre-fix the parked
            // uninstaller holds the transaction + section locks through the
            // strip, so this times out (the ABBA evidence); post-fix the
            // parked sweep holds no market lock and the probe acquires at
            // once. The probe drops its guard inside the closure before
            // sending, so it never holds the transaction across the wait.
            let (probe_tx, probe_rx) = std::sync::mpsc::channel();
            let probe = std::thread::spawn(move || {
                let acquired = MarketplaceWriteTxn::begin().is_ok();
                let _ = probe_tx.send(acquired);
            });
            let market_lock_acquirable = probe_rx
                .recv_timeout(std::time::Duration::from_secs(3))
                .unwrap_or_else(|_| {
                    // Pre-fix this is the ABBA: record it, clean up, and fail
                    // with the verdict below so the test never hangs CI.
                    false
                });

            // Cleanup FIRST (release the import lock so the parked uninstaller
            // — and, pre-fix, the blocked probe — can finish), then join every
            // worker, and only then render the verdict.
            drop(import_guard);
            let removed = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("the uninstall completes once the companion import lock is released")
                .expect("the uninstall succeeds after waiting out the peer skill lane");
            worker.join().expect("uninstall worker should finish");
            probe.join().expect("market-lock probe should finish");
            assert!(
                market_lock_acquirable,
                "pre-fix ABBA evidence: the market write transaction stayed \
                 locked for the whole 3s probe while the uninstaller parked on \
                 the companion import lock — the sweep ran under the \
                 transaction (R4-1); post-fix the parked sweep must hold no \
                 market lock"
            );
            assert!(
                removed,
                "the uninstall must remove the tool's install record"
            );
            assert!(
                !skill_dir.exists(),
                "the deferred sweep must physically tear the companion skill down"
            );
            let disabled = load_disabled_bundles_for(ConnectorScope::Plain);
            assert!(
                !disabled.contains(&"abba-comp".to_string()),
                "the successful companion uninstall strips its deny entry"
            );
            assert!(
                !disabled.contains(&"abba-tool".to_string()),
                "the tool's own row is stripped by the in-transaction strip"
            );
        });
    }

    /// The deferred sweep's fresh claimant re-check: a companion whose
    /// claimant re-appeared between the in-transaction candidate snapshot and
    /// the sweep (another tool that declares the same id was installed once
    /// the transaction dropped) must be KEPT — its directories and its
    /// consent rows belong to the live claimant now. Direct `Vec` input keeps
    /// this deterministic (no mid-uninstall interleaving to arrange).
    #[test]
    fn deferred_companion_sweep_keeps_a_companion_that_gained_a_live_claimant() {
        use crate::features::marketplace::ConnectorScope;
        use crate::features::marketplace::scope::{
            load_disabled_bundles_for, save_disabled_bundles_for,
        };
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "sweep-claimant",
                "SweepClaimant",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "companion_skills":["shared-comp"]"#,
            );
            let skill_dir =
                crate::platform::paths::bundles_root().join("sweep-claimant/skills/shared-comp");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(skill_dir.join("SKILL.md"), "---\nname: shared-comp\n---\n").unwrap();
            store::plant_installed_record("sweep-claimant", store::BundleSource::Preset);
            write_installed_ids(&["sweep-claimant".to_string()]);
            save_disabled_bundles_for(ConnectorScope::Plain, &["shared-comp".to_string()]).unwrap();

            // The sweep a `sweep-gone` uninstall would have returned while its
            // claim was still alive: by now `sweep-gone` is uninstalled, but
            // `sweep-claimant` (installed) declares the same companion id, so
            // the fresh re-check must see it as available and skip it.
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            mgr.teardown_deferred_companion_skills(vec![DeferredCompanionTeardown {
                tool_id: "sweep-gone".to_string(),
                companions: vec![("shared-comp".to_string(), "sweep-gone".to_string())],
            }]);

            assert!(
                skill_dir.exists(),
                "a companion with a live claimant must not be torn down by a stale sweep"
            );
            // The loader folds the row onto the live claimant at read time,
            // so the kept row may surface under either the raw skill id or
            // its normalized owner id — either form still gates the skill.
            let disabled = load_disabled_bundles_for(ConnectorScope::Plain);
            let owner = crate::features::marketplace::scope::resolve_pack_owner_id("shared-comp");
            assert!(
                disabled.contains(&"shared-comp".to_string()) || disabled.contains(&owner),
                "a skipped companion keeps its consent rows (fail-closed for the live claimant); \
                 rows: {disabled:?}, owner: {owner}"
            );
        });
    }

    /// R4-1 ordering pin (source-shape, same style as
    /// `write_transaction_drops_the_market_lock_last`): the companion sweep
    /// must live OUTSIDE the market write transaction on both paths — the
    /// uninstall entry runs it after the registration function (which owns
    /// the transaction) returns, and neither the strip nor the repair
    /// downgrade may call the skill lane under the transaction. A refactor
    /// that moves the sweep back inside the transaction scope re-opens the
    /// confirmed LOCK_SECTION↔import_lock ABBA with clean tests.
    #[test]
    fn companion_sweep_runs_outside_the_market_write_transaction() {
        let source = include_str!("mod.rs").replace("\r\n", "\n");
        let production = &source[..source
            .find("#[cfg(test)]\n// Tests borrow platform::paths::tests::ENV_LOCK")
            .expect("production/test split marker must exist")];
        let compact =
            |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };
        let window = |start_marker: &str, end_marker: &str| -> String {
            let start = production
                .find(start_marker)
                .unwrap_or_else(|| panic!("{start_marker} must exist"));
            let end = production[start..]
                .find(end_marker)
                .map(|offset| start + offset)
                .unwrap_or_else(|| panic!("{end_marker} must follow {start_marker}"));
            compact(&production[start..end])
        };

        // The strip itself must not take the per-id import locks: no
        // skill-lane uninstall call inside `strip_uninstalled_scope_state`.
        // (End marker is the sweep fn that follows it; using
        // strip_companion_rows would swallow the sweep — which legitimately
        // calls the skill lane — into the window.)
        let strip_window = window(
            "fn strip_uninstalled_scope_state(",
            "fn teardown_deferred_companion_skills(",
        );
        assert!(
            !strip_window.contains("SkillMarketplaceManager::new().uninstall("),
            "strip_uninstalled_scope_state must not call the skill lane under \
             the write transaction (R4-1); the physical sweep is deferred"
        );

        // Uninstall path: the transaction lives in the registration function;
        // the sweep runs in the entry AFTER it returns.
        let entry_window = window(
            "fn uninstall_leased_with_upload_preflight<",
            "fn uninstall_registration_under_write_txn<",
        );
        assert!(
            entry_window.contains("self.teardown_deferred_companion_skills(")
                && !entry_window.contains("MarketplaceWriteTxn::begin()"),
            "the uninstall entry must run the companion sweep with no write \
             transaction of its own (the registration function owns the \
             transaction and returns before the sweep)"
        );
        let registration_window = window(
            "fn uninstall_registration_under_write_txn<",
            "fn active_python_locks_from_committed_state(",
        );
        assert!(
            registration_window.contains("MarketplaceWriteTxn::begin()?")
                && registration_window.contains("self.strip_uninstalled_scope_state(")
                && !registration_window.contains("self.teardown_deferred_companion_skills("),
            "the registration function must hold the transaction across the \
             row strip and NOT run the companion sweep under it"
        );

        // Repair path: the sweeps are collected under the Phase-2 transaction
        // and executed after its scope closes (after the last begin()).
        let repair_window = window(
            "fn repair_installed_python_tools_inner(",
            "pub fn reconcile_installed_mcp_entries(",
        );
        let last_txn = repair_window
            .rfind("MarketplaceWriteTxn::begin()?")
            .expect("repair Phase 2 must acquire the write transaction");
        let sweep_at = repair_window
            .find("self.teardown_deferred_companion_skills(")
            .expect("repair must run the deferred companion sweeps");
        assert!(
            last_txn < sweep_at,
            "repair must run the companion sweeps only after its Phase-2 \
             write transaction scope closes"
        );
        assert_eq!(
            repair_window
                .matches("&mutdeferred_companion_sweeps")
                .count(),
            3,
            "every repair downgrade call site must thread the sweeps out to \
             the post-transaction runner, not run them in place"
        );
    }

    /// Shared body of the two temp-home harnesses (`with_temp_home` /
    /// `with_temp_home_async`): everything between their lock + verdict +
    /// resolver setup and the test body, so the two copies cannot drift.
    ///
    /// The caller must, in this order: hold `platform::paths::tests::ENV_LOCK`
    /// (the SAFETY argument for the `set_var` calls below), clear the
    /// UNPERSISTED_VERDICT memo, and install the secret resolver.
    ///
    /// Hermeticity valve: capture PINVOU3_TEST_KEYRING_FILE_FALLBACK +
    /// CODEWHALE_HOME so every `MarketplaceManager::new()` in a test body
    /// probes the file fallback, not the real OS keyring (on macOS a
    /// real-keyring read from an ad-hoc-signed test binary can block
    /// indefinitely on the ACL consent dialog — see the valve comment in
    /// platform::credential_store). The file fallback
    /// resolves through CODEWHALE_HOME rather than PINVOU3_HOME, so it
    /// must be pointed at the same temp dir — otherwise valved reads and
    /// writes land in the developer's real ~/.codewhale/secrets/
    /// secrets.json (and trigger its legacy migration).
    ///
    /// Drop order is load-bearing: bind the result as
    /// `let (_env, _restore) = capture_hermetic_test_env(..)` so the
    /// bindings are declared `_env` then `_restore`. `_restore` then drops
    /// first — secret registry restored and the temp dir removed while
    /// PINVOU3_HOME/CODEWHALE_HOME still point into it — then `_env`
    /// restores the real env, and only afterwards does the caller release
    /// ENV_LOCK (its guard is still held at the call site). Do not return
    /// the ENV_LOCK guard from here; it must outlive both.
    ///
    /// `dir_prefix` keeps each harness's on-disk name exactly as before:
    /// `pinvou3-mkt-test-{pid}` (sync) vs `pinvou3-mkt-test-async-{pid}`
    /// (async).
    fn capture_hermetic_test_env(dir_prefix: &str) -> (EnvVarGuard, RestoreEnv) {
        let env = EnvVarGuard::capture(&[
            "PINVOU3_HOME",
            "CODEWHALE_HOME",
            "PINVOU3_TEST_KEYRING_FILE_FALLBACK",
        ]);
        let prev_secrets = secrets::snapshot_secret_values();
        secrets::clear_secret_values_for_test();
        let dir = std::env::temp_dir().join(format!("{dir_prefix}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: the caller holds platform::paths::tests::ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        // SAFETY: the caller holds platform::paths::tests::ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("CODEWHALE_HOME", &dir) };
        // SAFETY: the caller holds platform::paths::tests::ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_TEST_KEYRING_FILE_FALLBACK", "1") };
        let restore = RestoreEnv { prev_secrets, dir };
        (env, restore)
    }

    /// 把 PINVOU3_HOME 指到一个干净临时目录跑闭包,跑完恢复并清理。
    /// 借 paths 的 ENV_LOCK 跟其它 mutate PINVOU3_HOME 的测试串行,避免互相覆盖。
    /// The in-process secret registry is snapshotted-cleared-restored the
    /// same way (secrets no longer land in the process env; the isolation
    /// point moves from env to the registry).
    fn with_temp_home<F: FnOnce()>(f: F) {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // The verdict memo is keyed by home directory, but temp dirs reuse
        // the same pid prefix — clear it explicitly so a previous case's
        // UNPERSISTED_VERDICT does not bleed in (review #455 R8 nit).
        crate::features::marketplace::scope::clear_unpersisted_verdict_for_test();
        // The test process installs the foundation resolver too (OnceLock is
        // idempotent, same contract as the production boot): otherwise the
        // foundation falls back to the process env when resolving
        // placeholders, and the test outcome would depend on whether the
        // bridge boot tests have already run (order coupling).
        super::install_mcp_secret_resolver();
        // Hermeticity valve + load-bearing binding order (`_env` before
        // `_restore`): see capture_hermetic_test_env.
        let (_env, _restore) = capture_hermetic_test_env("pinvou3-mkt-test");
        f();
    }

    /// G4 回归：mcp.json 路径重写以新目录存在为前提——自定义 MCP 搬迁 kept
    /// （新目录不存在）时保留旧路径，不得把条目改指到不存在的目录（否则工具
    /// 静默死掉且读路径无旧布局回退）；新目录出现后下一轮再重写（幂等）。
    #[test]
    fn migrate_mcp_json_paths_skips_missing_target_dir() {
        with_temp_home(|| {
            let id = "custom-weather";
            let old_dir = paths::bundle_mcp_servers_dir().join(id);
            std::fs::create_dir_all(&old_dir).unwrap();
            let mcp_path = paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            let old_text = old_dir.to_string_lossy().replace('\\', "/");
            std::fs::write(
                &mcp_path,
                format!(
                    r#"{{"servers":{{"{id}":{{"command":"{old_text}/run.cmd","args":["{old_text}/server.py"]}}}}}}"#
                ),
            )
            .unwrap();

            // The new directory does not exist: no rewrite, the old path
            // stays (the return value has converged to Result<(), String>;
            // the skip/rewrite semantics are pinned by the file-content
            // assertions below).
            migrate_mcp_json_paths().unwrap();
            let content = std::fs::read_to_string(&mcp_path).unwrap();
            assert!(content.contains(&old_text), "新目录缺失时旧路径应保留");

            // 新目录出现（搬迁成功）：重写指向新目录
            let new_dir = mcp_catalog::package_mcp_dir(id);
            std::fs::create_dir_all(&new_dir).unwrap();
            migrate_mcp_json_paths().unwrap();
            let mcp: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
            let command = mcp["servers"][id]["command"].as_str().unwrap();
            assert!(
                command.starts_with(&*new_dir.to_string_lossy()),
                "重写后应指向新包目录，实际: {command}"
            );
        });
    }

    /// The in-lock mcp.json read goes through the hardened
    /// private-data primitive. A raw `is_file()` + `read_to_string` pair
    /// is check-then-act INSIDE mcp.lock — a planted FIFO swapped in after
    /// the check blocks `open()` forever while holding the lock, wedging
    /// every mcp.json writer in every process. The hardened read refuses, so
    /// the migration fails loudly; the bounded worker makes a regression to
    /// the raw read fail this test instead of hanging the lane while holding
    /// the fixture lock.
    #[test]
    #[cfg(unix)]
    fn migrate_mcp_json_paths_refuses_a_planted_fifo_without_hanging() {
        with_temp_home(|| {
            let mcp_path = paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            crate::platform::paths::tests::plant_fifo(&mcp_path);

            let error = crate::platform::test_support::run_bounded_worker_or_abort(
                "migrate still blocks on a planted mcp.json FIFO while holding mcp.lock",
                || migrate_mcp_json_paths(),
            )
            .expect_err("a planted FIFO must fail the migration loudly");
            assert!(
                error.contains("读取 mcp.json 失败"),
                "the refusal must keep the migration's error shape: {error}"
            );
        });
    }

    /// Startup reconciliation must stay compatible with the G4 guard above: the
    /// migrator keeps unknown stale paths, while reconciliation only ever rewrites
    /// entries owned by installed tools. The tests below pin that boundary.

    fn write_local_tool_fixture(tool_id: &str, secret: bool) {
        let secret_block = if secret {
            r#",
            "secret_env": [{"key": "AMAP_KEY", "provider": "amap", "required": true}],
            "config_fields": [
                {"key": "AMAP_KEY", "label": "key", "required": true, "target": "env", "secret": true}
            ]"#
        } else {
            ""
        };
        write_tool_manifest_fixture(
            tool_id,
            tool_id,
            &format!(r#""mcp_tools":[],"command":"python","args":["server.py"]{secret_block}"#),
        );
        std::fs::write(
            mcp_catalog::package_mcp_dir(tool_id).join("server.py"),
            "print('fixture')\n",
        )
        .unwrap();
    }

    fn write_remote_tool_fixture(tool_id: &str, server_name: &str, url: &str) {
        write_remote_tool_fixture_multi(tool_id, &[(server_name, url)]);
    }

    fn write_remote_tool_fixture_multi(tool_id: &str, servers: &[(&str, &str)]) {
        let servers_json: Vec<serde_json::Value> = servers
            .iter()
            .map(|(name, url)| {
                serde_json::json!({
                    "name": name,
                    "url": url,
                    "scopes": ["demo:read"],
                    "oauth_resource": url
                })
            })
            .collect();
        let manifest = serde_json::json!({
            "id": tool_id,
            "name": tool_id,
            "description": "d",
            "version": "1",
            "icon": "x",
            "category": "c",
            "mcp_tools": [],
            "command": "",
            "args": [],
            "servers": servers_json
        });
        write_tool_manifest(tool_id, &serde_json::to_string_pretty(&manifest).unwrap());
    }

    fn seed_mcp_json(servers: serde_json::Value) -> PathBuf {
        let mcp_path = paths::mcp_config_path();
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        connectors::write_json_pretty(&mcp_path, &serde_json::json!({ "servers": servers }))
            .unwrap();
        mcp_path
    }

    /// Dead-target fixture path that is genuinely `is_absolute()` on every
    /// platform: POSIX spellings ("/x/w.py") are rooted but not absolute on
    /// Windows (no drive prefix), so `dead_local_entry_target` would correctly
    /// never judge them and every dead-target rebuild pin would no-op there.
    /// Derived from the temp dir, so it is absolute everywhere, and the
    /// reserved directory component keeps the target nonexistent.
    fn dead_target_fixture(file_name: &str) -> String {
        std::env::temp_dir()
            .join("pinvou3-reconcile-dead-target")
            .join(file_name)
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn reconcile_dead_target_fixture_is_absolute_and_never_exists() {
        let dead = dead_target_fixture("w.py");
        assert!(
            Path::new(&dead).is_absolute(),
            "the fixture must be an absolute dead-target candidate on every platform: {dead}"
        );
        assert!(
            !Path::new(&dead).exists(),
            "the fixture must stay nonexistent for the dead-target judgment: {dead}"
        );
    }

    /// Shared tail of the reconcile tests: a converged reconcile reports no
    /// actions and leaves mcp.json byte-identical.
    fn assert_reconcile_idempotent<S: CredentialStore>(
        manager: &MarketplaceManager<S>,
        mcp_path: &Path,
    ) {
        let before = std::fs::read(mcp_path).unwrap();
        let actions = manager.reconcile_installed_mcp_entries().unwrap();
        assert!(
            actions.is_empty(),
            "reconcile must converge; second run reported: {actions:?}"
        );
        assert_eq!(std::fs::read(mcp_path).unwrap(), before);
    }

    /// A dead absolute script path in an installed tool's entry is rebuilt from the
    /// manifest into the fresh-install form (secret placeholder resolved from the
    /// credential store), while entries not owned by any installed tool stay untouched.
    #[test]
    fn reconcile_rebuilds_dead_local_entry_and_keeps_unknown_entries() {
        with_temp_home(|| {
            write_local_tool_fixture("weather-x", true);
            write_installed_ids(&["weather-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("weather-x", "env", "AMAP_KEY"),
                    "stored-key",
                )
                .unwrap();
            let unknown = serde_json::json!({"command": "node", "args": ["/opt/user-tool/run.js"]});
            let dead_script = dead_target_fixture("w.py");
            let mcp_path = seed_mcp_json(serde_json::json!({
                "weather-x": {"command": "python3", "args": [dead_script]},
                "user-own-tool": unknown,
            }));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(actions[0].contains("weather-x") && actions[0].contains(&dead_script));

            let mcp = read_mcp_json();
            let entry = &mcp["servers"]["weather-x"];
            assert_eq!(
                entry["command"],
                serde_json::Value::String(paths::python_command())
            );
            assert_eq!(
                entry["args"][0],
                serde_json::Value::String(
                    mcp_catalog::package_mcp_dir("weather-x")
                        .join("server.py")
                        .to_string_lossy()
                        .into_owned()
                )
            );
            assert_eq!(
                entry["env"]["AMAP_KEY"], "${PINVOU3_MCP_SECRET_AMAP_KEY}",
                "secret must stay a placeholder, never plaintext"
            );
            assert!(
                entry.get("disabled").is_none(),
                "a rebuilt entry whose credential resolves must stay enabled — the \
                 disable flag is only for entries whose required secret no longer \
                 resolves: {entry}"
            );
            assert_eq!(
                mcp["servers"]["user-own-tool"], unknown,
                "entries without an installed tool must be preserved"
            );

            // Idempotent: the rebuilt entry is healthy, the second run writes nothing.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An installed local tool with no mcp.json entry at all gets one with the exact
    /// fresh-install serialization.
    #[test]
    fn reconcile_restores_missing_local_entry() {
        with_temp_home(|| {
            write_local_tool_fixture("note-x", false);
            write_installed_ids(&["note-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({}));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'note-x': restored missing mcp.json entry".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["note-x"];
            assert_eq!(
                entry["command"],
                serde_json::Value::String(paths::python_command())
            );
            assert_eq!(
                entry["args"][0],
                serde_json::Value::String(
                    mcp_catalog::package_mcp_dir("note-x")
                        .join("server.py")
                        .to_string_lossy()
                        .into_owned()
                )
            );
            assert!(
                entry.get("env").is_none(),
                "no secrets declared, no env written"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A missing remote entry is recreated from the manifest even when mcp.json does
    /// not exist yet, with exactly the fields a fresh install would write.
    #[test]
    fn reconcile_restores_missing_remote_entry() {
        with_temp_home(|| {
            write_remote_tool_fixture("canva-x", "canva-x-remote", "https://mcp.example.com/mcp");
            write_installed_ids(&["canva-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'canva-x': restored missing remote entry 'canva-x-remote'".to_string()]
            );
            let mcp_path = paths::mcp_config_path();
            let entry = &read_mcp_json()["servers"]["canva-x-remote"];
            assert_eq!(entry["url"], "https://mcp.example.com/mcp");
            assert_eq!(entry["scopes"], serde_json::json!(["demo:read"]));
            assert_eq!(entry["oauth_resource"], "https://mcp.example.com/mcp");
            assert!(
                entry.get("disabled").is_none(),
                "an OAuth server's login is interactive — a restored OAuth entry must not \
                 be disabled for lacking a stored key: {entry}"
            );
            assert!(
                entry.get("headers").is_none()
                    && entry.get("bearer_token_env_var").is_none()
                    && entry.get("command").is_none(),
                "no secret and no local command fields expected: {entry}"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A remote entry whose manifest-derived shape drifted (e.g. after a manifest
    /// update) is realigned in place; credential fields that cannot be re-derived at
    /// startup are preserved.
    #[test]
    fn reconcile_realigns_remote_entry_and_preserves_credentials() {
        with_temp_home(|| {
            write_remote_tool_fixture(
                "patsnap-x",
                "patsnap-x-remote",
                "https://new.example.com/mcp",
            );
            write_installed_ids(&["patsnap-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "patsnap-x-remote": {
                    "url": "https://old.example.com/mcp",
                    "bearer_token_env_var": "PINVOU3_MCP_SECRET_PATSNAP_KEY",
                    "env_headers": {"X-Api-Key": "PINVOU3_MCP_SECRET_PATSNAP_KEY"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'patsnap-x': realigned remote entry 'patsnap-x-remote'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["patsnap-x-remote"];
            assert_eq!(entry["url"], "https://new.example.com/mcp");
            assert_eq!(entry["scopes"], serde_json::json!(["demo:read"]));
            assert_eq!(entry["oauth_resource"], "https://new.example.com/mcp");
            assert_eq!(
                entry["bearer_token_env_var"], "PINVOU3_MCP_SECRET_PATSNAP_KEY",
                "credential fields must survive the realignment"
            );
            assert_eq!(
                entry["env_headers"]["X-Api-Key"],
                "PINVOU3_MCP_SECRET_PATSNAP_KEY"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The engine documents the `oauth` block as the user-set client override for
    /// servers that require a pre-registered public client. A block the user wrote
    /// into the entry therefore belongs to the user: realignment fixes the
    /// manifest-derived fields around it and never judges or rewrites the override.
    #[test]
    fn reconcile_realign_preserves_user_oauth_client_override() {
        with_temp_home(|| {
            write_remote_tool_fixture(
                "override-x",
                "override-x-remote",
                "https://new.example.com/mcp",
            );
            write_installed_ids(&["override-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "override-x-remote": {
                    "url": "https://old.example.com/mcp",
                    "oauth": {"client_id": "my-pre-registered-client"},
                    "custom_hint": "keep"
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'override-x': realigned remote entry 'override-x-remote'".to_string()],
                "the drifted url must heal even though the oauth block is user-owned"
            );
            let entry = &read_mcp_json()["servers"]["override-x-remote"];
            assert_eq!(entry["url"], "https://new.example.com/mcp");
            assert_eq!(
                entry["oauth"],
                serde_json::json!({"client_id": "my-pre-registered-client"}),
                "the user's client override must survive the realignment verbatim"
            );
            assert_eq!(entry["custom_hint"], "keep");

            // Idempotent: the override never reads as drift on the next run.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A manifest-declared oauth block is still the fresh-install default: an entry
    /// missing it is healed, and once present the block is never rewritten again
    /// (a manifest update cannot clobber what the user may have customized).
    #[test]
    fn reconcile_heals_missing_oauth_block_from_manifest() {
        with_temp_home(|| {
            let manifest = serde_json::json!({
                "id": "oauth-heal",
                "name": "oauth-heal",
                "description": "d",
                "version": "1",
                "icon": "x",
                "category": "c",
                "mcp_tools": [],
                "command": "",
                "args": [],
                "servers": [{
                    "name": "oauth-heal-remote",
                    "url": "https://heal.example.com/mcp",
                    "oauth": {"client_id": "catalog-public-client"}
                }]
            });
            write_tool_manifest(
                "oauth-heal",
                &serde_json::to_string_pretty(&manifest).unwrap(),
            );
            write_installed_ids(&["oauth-heal".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "oauth-heal-remote": {"url": "https://heal.example.com/mcp"}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'oauth-heal': realigned remote entry 'oauth-heal-remote'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["oauth-heal-remote"];
            assert_eq!(
                entry["oauth"],
                serde_json::json!({"client_id": "catalog-public-client"}),
                "a missing oauth block is healed from the manifest"
            );

            // Once present, the block is never re-judged: a manifest update that
            // changes it must not clobber the entry's copy.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Healthy installed entries, entries of installed tools without a manifest, and
    /// engine-owned keys all stay byte-identical; only the missing-manifest tool
    /// produces a (non-mutating) skip note.
    #[test]
    fn reconcile_leaves_healthy_unowned_and_engine_owned_entries_untouched() {
        with_temp_home(|| {
            write_local_tool_fixture("healthy-local", false);
            write_remote_tool_fixture(
                "healthy-remote",
                "healthy-remote-server",
                "https://healthy.example.com/mcp",
            );
            write_installed_ids(&[
                "healthy-local".to_string(),
                "healthy-remote".to_string(),
                "ghost".to_string(),
                "pinvou3".to_string(),
            ]);
            let script = mcp_catalog::package_mcp_dir("healthy-local")
                .join("server.py")
                .to_string_lossy()
                .to_string();
            let mcp_path = seed_mcp_json(serde_json::json!({
                "healthy-local": {"command": "python3", "args": [script]},
                "healthy-remote-server": {
                    "url": "https://healthy.example.com/mcp",
                    "scopes": ["demo:read"],
                    "oauth_resource": "https://healthy.example.com/mcp"
                },
                "ghost": {"command": "python3", "args": ["/ghost/server.py"]},
                "pinvou3": {"command": "python3", "args": ["/bundle/present_artifact_server.py"]},
                "user-own-tool": {"command": "node", "args": ["/opt/user-tool/run.js"]}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let before = std::fs::read(&mcp_path).unwrap();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 2, "{actions:?}");
            assert!(actions[0].contains("ghost") && actions[0].contains("no manifest"));
            assert!(
                actions[1].contains("pinvou3") && actions[1].contains("engine-reserved"),
                "the engine-reserved id must be reported, not skipped silently: {actions:?}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                before,
                "reconciliation of healthy state must not touch mcp.json"
            );

            // Idempotent: the second run re-reports the diagnostics but writes nothing.
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 2, "{actions:?}");
            assert_eq!(std::fs::read(&mcp_path).unwrap(), before);
        });
    }

    /// A remote server name colliding with an engine-owned key must be reported and
    /// excluded, like contested keys — not silently skipped while install accepted it.
    #[test]
    fn reconcile_notes_engine_reserved_server_keys() {
        with_temp_home(|| {
            write_remote_tool_fixture(
                "reserved-name",
                "browser",
                "https://reserved.example.com/mcp",
            );
            write_installed_ids(&["reserved-name".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({}));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let before = std::fs::read(&mcp_path).unwrap();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("reserved by the engine") && actions[0].contains("browser"),
                "the engine-reserved server key must be reported: {actions:?}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                before,
                "the reserved key must not be created behind the caller's back"
            );
        });
    }

    /// Two installed remote packages declaring the same server name have no single
    /// owner: reconciliation must leave the contested key untouched — and converge —
    /// instead of flipping the shared entry between the two manifests every startup.
    #[test]
    fn reconcile_skips_server_keys_claimed_by_multiple_tools() {
        with_temp_home(|| {
            write_remote_tool_fixture("collide-a", "shared", "https://a.example.com/mcp");
            write_remote_tool_fixture("collide-b", "shared", "https://b.example.com/mcp");
            write_installed_ids(&["collide-a".to_string(), "collide-b".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "shared": {
                    "url": "https://old.example.com/mcp",
                    "scopes": ["demo:read"],
                    "oauth_resource": "https://old.example.com/mcp"
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let before = std::fs::read(&mcp_path).unwrap();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 2, "{actions:?}");
            assert!(
                actions
                    .iter()
                    .all(|a| a.contains("claimed by multiple installed tools")),
                "{actions:?}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                before,
                "contested keys must never be rewritten"
            );

            // Converged: the second run reports the same and still writes nothing.
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 2, "{actions:?}");
            assert_eq!(std::fs::read(&mcp_path).unwrap(), before);
        });
    }

    /// A remote tool keeps reconciling its exclusively-owned servers even when a
    /// sibling server name is contested, and the contested key is never created
    /// from either manifest.
    #[test]
    fn reconcile_realigns_only_exclusive_servers_when_sibling_key_is_contested() {
        with_temp_home(|| {
            write_remote_tool_fixture_multi(
                "collide-c",
                &[
                    ("shared", "https://c.example.com/mcp"),
                    ("own-c", "https://own.example.com/mcp"),
                ],
            );
            write_remote_tool_fixture("collide-d", "shared", "https://d.example.com/mcp");
            write_installed_ids(&["collide-c".to_string(), "collide-d".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "own-c": {"url": "https://stale.example.com/mcp"}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 3, "{actions:?}");
            assert_eq!(
                actions
                    .iter()
                    .filter(|a| a.contains("claimed by multiple"))
                    .count(),
                2,
                "{actions:?}"
            );
            let realigned = actions.iter().find(|a| a.contains("realigned")).unwrap();
            assert!(
                realigned.contains("collide-c") && realigned.contains("own-c"),
                "{actions:?}"
            );

            let mcp = read_mcp_json();
            assert!(
                mcp["servers"].get("shared").is_none(),
                "the contested key must not be created by either manifest"
            );
            assert_eq!(
                mcp["servers"]["own-c"]["url"],
                "https://own.example.com/mcp"
            );

            // Converged: the second run re-reports the contested keys and writes nothing.
            let before = std::fs::read(&mcp_path).unwrap();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 2, "{actions:?}");
            assert_eq!(std::fs::read(&mcp_path).unwrap(), before);
        });
    }

    /// A remote tool whose credentials are declared via `config_fields` (target
    /// `bearer`) is restored with the bearer wiring re-derived from the credential
    /// store: the config_fields channel is user-input-gated on install, so without a
    /// keyring fallback a restored entry would boot with no credentials at all while
    /// reporting success.
    #[test]
    fn reconcile_restores_bearer_credential_from_credential_store() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-x",
                "cf-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"QCC_X_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("cf-x", "header", "QCC_X_KEY"),
                    "stored-token",
                )
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'cf-x': restored missing remote entry 'cf-remote'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["cf-remote"];
            assert_eq!(
                entry["bearer_token_env_var"],
                serde_json::Value::String(mcp_secret_env_var("QCC_X_KEY")),
                "bearer wiring must be re-derived from the credential store: {entry}"
            );

            // Idempotent: credential fields are not manifest-derived, so the second
            // run must neither rewrite nor strip them.
            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A bearer credential that no longer resolves must not fail the restore nor
    /// invent half-wiring: the entry restores declaratively (url/scopes/oauth)
    /// and carries `disabled: true` — an entry that cannot authenticate must not
    /// be enabled, where the only guaranteed outcome is a 401 on first use. The
    /// reinstall flow writes a fresh entry (clearing the flag) once the key is
    /// re-entered.
    #[test]
    fn reconcile_restores_bearer_tool_without_resolvable_credential() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-y",
                "cf-y",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-y","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-y".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'cf-y': restored missing remote entry 'cf-remote-y'; no stored \
                      credential for LOST_KEY — an entry without its credential cannot \
                      authenticate, so it was restored disabled; reinstall the tool to \
                      re-enter it and enable"
                        .to_string()
                ],
                "the restore note must disclose the degraded credential channel and the disable"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-y"];
            assert_eq!(entry["url"], "https://cf.example.com/mcp");
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a keyless entry must not be restored enabled: {entry}"
            );
            assert!(
                entry.get("bearer_token_env_var").is_none()
                    && entry.get("env_headers").is_none()
                    && entry.get("headers").is_none(),
                "no credential wiring may be invented when nothing resolves: {entry}"
            );

            // Idempotent: the disabled declarative restore matches the manifest on
            // the second run, which writes nothing.
            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A dead-path rebuild must not silently re-enable a hand-disabled tool:
    /// user-owned fields (enabled/timeouts/forward-compatible) survive, matching
    /// `patch_managed_python_runtime`'s retention contract.
    #[test]
    fn reconcile_rebuild_preserves_user_configured_fields() {
        with_temp_home(|| {
            write_local_tool_fixture("toggle-x", false);
            write_installed_ids(&["toggle-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mcp_path = seed_mcp_json(serde_json::json!({
                "toggle-x": {
                    "command": "python3",
                    "args": [dead_target_fixture("w.py")],
                    "enabled": false,
                    "timeout_ms": 4200,
                    "custom_hint": "keep"
                }
            }));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(actions[0].contains("rebuilt"), "{actions:?}");
            let entry = &read_mcp_json()["servers"]["toggle-x"];
            assert_eq!(
                entry["enabled"],
                serde_json::Value::Bool(false),
                "hand-disabled must stay disabled after the rebuild: {entry}"
            );
            assert_eq!(entry["timeout_ms"], serde_json::json!(4200));
            assert_eq!(entry["custom_hint"], "keep");
            assert_eq!(
                entry["command"],
                serde_json::Value::String(paths::python_command())
            );
            assert_eq!(
                entry["args"][0],
                serde_json::Value::String(
                    mcp_catalog::package_mcp_dir("toggle-x")
                        .join("server.py")
                        .to_string_lossy()
                        .into_owned()
                )
            );

            // Idempotent: preserved fields never make the entry look dead again.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An installed tool whose manifest command itself is a dead absolute path must
    /// be refused with zero writes: rebuilding it would rewrite the same dead entry
    /// on every startup without ever converging.
    #[test]
    fn reconcile_refuses_rebuild_when_manifest_command_is_dead() {
        with_temp_home(|| {
            let dead_command = dead_target_fixture("dead-binary");
            // Spliced into a raw JSON document: serialize the path as a JSON
            // string literal so a Windows backslash path stays valid JSON
            // (json! seeds escape automatically, only this raw splice needs it).
            let dead_command_json = serde_json::to_string(&dead_command).unwrap();
            write_tool_manifest_fixture(
                "deadbin",
                "deadbin",
                &format!(r#""mcp_tools":[],"command":{dead_command_json},"args":[]"#,),
            );
            write_installed_ids(&["deadbin".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "deadbin": {"command": dead_command}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let before = std::fs::read(&mcp_path).unwrap();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("not rebuilt") && actions[0].contains(&dead_command),
                "{actions:?}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                before,
                "a knowingly dead entry must not be rewritten"
            );
        });
    }

    /// A hand-edited malformed entry of an installed tool (non-object, or an
    /// object without a usable command) is replaced by the fresh-install form —
    /// the engine could never launch it, and silence would hide a permanently
    /// broken supply path. Salvageable user fields of an object survive the
    /// replacement.
    #[test]
    fn reconcile_replaces_malformed_local_entries() {
        with_temp_home(|| {
            write_local_tool_fixture("broken-x", false);
            write_local_tool_fixture("broken-y", false);
            write_installed_ids(&["broken-x".to_string(), "broken-y".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mcp_path = seed_mcp_json(serde_json::json!({
                "broken-x": "garbage",
                "broken-y": {"enabled": false, "custom_hint": "keep"}
            }));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 2, "{actions:?}");
            assert!(
                actions
                    .iter()
                    .all(|a| a.contains("malformed entry with no usable command")),
                "{actions:?}"
            );

            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["broken-x"]["command"],
                serde_json::Value::String(paths::python_command())
            );
            assert!(
                mcp["servers"]["broken-x"].get("enabled").is_none(),
                "a non-object entry has nothing to preserve: {}",
                mcp["servers"]["broken-x"]
            );
            assert_eq!(
                mcp["servers"]["broken-y"]["enabled"],
                serde_json::Value::Bool(false),
                "salvageable user fields survive the replacement"
            );
            assert_eq!(mcp["servers"]["broken-y"]["custom_hint"], "keep");

            // Idempotent: the replaced entries are healthy on the second run.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The uniform startup secret policy: a local tool whose `secret_env` entry
    /// no longer resolves still gets its entry rebuilt (without the secret in
    /// `env`), instead of the whole rebuild being refused on every startup. The
    /// spawn then surfaces the missing credential through the boot receipt.
    #[test]
    fn reconcile_rebuilds_local_tool_with_unresolvable_secret() {
        with_temp_home(|| {
            write_local_tool_fixture("lostkey-x", true);
            write_installed_ids(&["lostkey-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            // No credential-store entry for AMAP_KEY.
            let mcp_path = seed_mcp_json(serde_json::json!({
                "lostkey-x": {"command": "python3", "args": [dead_target_fixture("w.py")]}
            }));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("rebuilt")
                    && actions[0].contains("written disabled")
                    && actions[0].contains("AMAP_KEY"),
                "the note must disclose the disable and name the missing key: {actions:?}"
            );

            let entry = &read_mcp_json()["servers"]["lostkey-x"];
            assert_eq!(
                entry["command"],
                serde_json::Value::String(paths::python_command())
            );
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "an unresolvable required secret must leave the entry disabled, not enabled \
                 without its wiring: {entry}"
            );
            assert!(
                entry.get("env").is_none(),
                "an unresolvable secret must not be written, nor fail the rebuild: {entry}"
            );

            // Idempotent: the disabled rebuilt entry is healthy on the second run.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The remote counterpart of the uniform startup secret policy: a
    /// `secret_headers` tool whose keyring entry was wiped restores
    /// declaratively (no invented wiring) and `disabled: true` — the entry
    /// cannot authenticate, so it must not boot enabled (the only guaranteed
    /// outcome of enabling it is a 401 on first use).
    #[test]
    fn reconcile_restores_secret_headers_tool_without_resolvable_credential() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "sh-y",
                "sh-y",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"sh-remote-y","url":"https://sh.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"X-Api-Key","source_key":"SH_LOST_KEY","provider":"demo"}
                    ]"#,
            );
            write_installed_ids(&["sh-y".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'sh-y': restored missing remote entry 'sh-remote-y'; no stored \
                      credential for SH_LOST_KEY — an entry without its credential cannot \
                      authenticate, so it was restored disabled; reinstall the tool to \
                      re-enter it and enable"
                        .to_string()
                ],
                "the restore must degrade, not skip the whole tool, and say so"
            );
            let entry = &read_mcp_json()["servers"]["sh-remote-y"];
            assert_eq!(entry["url"], "https://sh.example.com/mcp");
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a keyless entry must not be restored enabled: {entry}"
            );
            assert!(
                entry.get("headers").is_none()
                    && entry.get("env_headers").is_none()
                    && entry.get("bearer_token_env_var").is_none(),
                "no credential wiring may be invented when nothing resolves: {entry}"
            );

            // Idempotent: the disabled declarative restore matches the manifest on
            // the second run, which writes nothing.
            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An OAuth-first remote tool with an OPTIONAL bearer key restores enabled
    /// even with no stored key at all: its login is interactive (the engine
    /// drives OAuth on use), so there is no API key whose absence could prove
    /// the entry unusable — disabling it would break every OAuth-only user
    /// (the qcc shape).
    #[test]
    fn reconcile_restores_oauth_tool_with_optional_key_stays_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "qcc-y",
                "qcc-y",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"qcc-remote-y","url":"https://qcc.example.com/mcp",
                                "scopes":["mcp:tools"],
                                "oauth_resource":"https://qcc.example.com/mcp"}],
                    "config_fields":[
                    {"key":"QCC_Y_KEY","label":"key","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["qcc-y".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'qcc-y': restored missing remote entry 'qcc-remote-y'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["qcc-remote-y"];
            assert!(
                entry.get("disabled").is_none(),
                "an OAuth-first tool must restore enabled without its optional key: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Legacy migration of the credential rule: an ENABLED entry left by an
    /// earlier restore (or a hand edit) without its required auth wiring is
    /// flipped to `disabled: true` on the next reconcile — enabled without its
    /// credential, the only guaranteed outcome is a 401 on every use.
    #[test]
    fn reconcile_disables_legacy_enabled_entry_without_auth_wiring() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-y",
                "cf-y",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-y","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-y".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-y": {"url": "https://cf.example.com/mcp"}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'cf-y': disabled remote entry 'cf-remote-y' — required credential \
                      LOST_KEY has no auth wiring; reinstall the tool to re-enter it and \
                      enable"
                        .to_string()
                ],
                "the legacy flip must be disclosed with the missing key and the fix"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-y"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the legacy enabled-but-unwired entry must be disabled: {entry}"
            );

            // Converged: the disabled entry is exempt on the second run.
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The realign flip must not disable hand-authored auth wiring: a literal
    /// `Authorization` header is wiring the manifest cannot judge, so the
    /// entry stays exactly as the user wrote it.
    #[test]
    fn reconcile_leaves_hand_wired_authorization_entry_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-y",
                "cf-y",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-y","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-y".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-y": {
                    "url": "https://cf.example.com/mcp",
                    "headers": {"Authorization": "Bearer hand-written"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "hand-authored auth wiring must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-y"];
            assert!(
                entry.get("disabled").is_none(),
                "a hand-wired entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A missing local entry whose required secret no longer resolves is
    /// restored `disabled: true` — the same credential rule the remote
    /// restore applies — with the note naming the key and the reinstall fix.
    #[test]
    fn reconcile_restores_missing_local_entry_disabled_without_credential() {
        with_temp_home(|| {
            write_local_tool_fixture("lostrs-x", true);
            write_installed_ids(&["lostrs-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'lostrs-x': restored missing mcp.json entry; no stored credential \
                      for AMAP_KEY — the entry was written disabled; reinstall the tool \
                      to re-enter it and enable"
                        .to_string()
                ]
            );
            let entry = &read_mcp_json()["servers"]["lostrs-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a keyless local entry must not be restored enabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The reinstall half of the credential rule: installing a tool whose
    /// entry a previous restore had disabled writes a fresh entry with the
    /// credential wiring and WITHOUT the disabled flag — the connector is
    /// enabled again the moment its key is present. This is the write the
    /// store card's Configure action performs.
    #[test]
    fn reinstall_over_a_disabled_entry_reenables_with_wiring() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-z",
                "cf-z",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-z","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"CF_Z_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            // The state a previous keyless restore leaves behind.
            seed_mcp_json(serde_json::json!({
                "cf-remote-z": {"url": "https://cf.example.com/mcp", "disabled": true}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mut config = std::collections::HashMap::new();
            config.insert("CF_Z_KEY".to_string(), "fresh-token".to_string());
            let manifest = manager.load_manifest("cf-z").unwrap();
            manager
                .add_to_mcp_json(
                    &manifest,
                    &config,
                    &mcp_catalog::package_mcp_dir("cf-z"),
                    None,
                )
                .unwrap();

            let entry = &read_mcp_json()["servers"]["cf-remote-z"];
            assert_eq!(
                entry["bearer_token_env_var"],
                serde_json::Value::String(mcp_secret_env_var("CF_Z_KEY")),
                "the reinstall must write the credential wiring: {entry}"
            );
            assert!(
                entry.get("disabled").is_none(),
                "a fresh wired entry must not inherit the disabled flag: {entry}"
            );
        });
    }

    /// The hand-wiring exemption beyond the literal `Authorization` shape: a
    /// foreign auth header (`X-Api-Key` and friends) is wiring the manifest
    /// cannot judge — the entry may authenticate through it, so the rule
    /// leaves it exactly as the user wrote it.
    #[test]
    fn reconcile_leaves_hand_wired_foreign_header_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-h",
                "cf-h",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-h","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-h".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-h": {
                    "url": "https://cf.example.com/mcp",
                    "headers": {"X-Api-Key": "hand-written-key"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a foreign hand-wired auth header must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-h"];
            assert!(
                entry.get("disabled").is_none(),
                "a hand-wired entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// HTTP header names are case-insensitive and the writers compare them
    /// with `eq_ignore_ascii_case`: a lowercase `authorization` header is the
    /// same hand-authored wiring the exact-case exemption covers.
    #[test]
    fn reconcile_leaves_lowercase_authorization_header_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-l",
                "cf-l",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-l","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-l".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-l": {
                    "url": "https://cf.example.com/mcp",
                    "headers": {"authorization": "Bearer hand-written"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a case-variant hand-wired Authorization must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-l"];
            assert!(
                entry.get("disabled").is_none(),
                "a hand-wired entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The host resolver serves whatever env-var name a wiring value names,
    /// so an `env_headers` value outside the manifest's secret namespace is
    /// hand wiring the rule cannot judge — the entry stays enabled.
    #[test]
    fn reconcile_leaves_foreign_env_header_wiring_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-e",
                "cf-e",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-e","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-e".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-e": {
                    "url": "https://cf.example.com/mcp",
                    "env_headers": {"X-Api-Key": "MY_OWN_ENV_VAR"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "foreign env-var wiring must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-e"];
            assert!(
                entry.get("disabled").is_none(),
                "a hand-wired entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A user-set `oauth` block on an entry whose manifest does not declare
    /// one is the documented client override: its login is interactive, so
    /// the entry is exempt from the disable rule even with a required secret
    /// missing.
    #[test]
    fn reconcile_leaves_user_oauth_block_entry_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-o",
                "cf-o",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-o","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-o".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-o": {
                    "url": "https://cf.example.com/mcp",
                    "oauth": {"client_id": "hand-set-client"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a user-set oauth block must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-o"];
            assert!(
                entry.get("disabled").is_none(),
                "an oauth-override entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An explicit `disabled: false` on a legacy enabled-unwired entry does
    /// not exempt it: the rule's converged-state exemption covers
    /// `disabled: true` only, so a hand re-enable is flipped back with the
    /// same disclosure.
    #[test]
    fn reconcile_disables_legacy_entry_with_explicit_disabled_false() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-f",
                "cf-f",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-f","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-f".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-f": {"url": "https://cf.example.com/mcp", "disabled": false}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'cf-f': disabled remote entry 'cf-remote-f' — required credential \
                      LOST_KEY has no auth wiring; reinstall the tool to re-enter it and \
                      enable"
                        .to_string()
                ],
                "an explicit disabled:false must not exempt an unwired entry"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-f"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the rule wins over a preserved disabled:false: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An OAuth-declared server with an OPTIONAL secret_headers credential
    /// restores enabled with the bare note: the optional channel's absence is
    /// a legitimate outcome (an OAuth-only user never needed the key), so it
    /// is neither disabled nor named as a missing credential.
    #[test]
    fn reconcile_restores_oauth_tool_with_optional_secret_headers_stays_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "sh-o",
                "sh-o",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"sh-remote-o","url":"https://sh.example.com/mcp",
                                "scopes":["mcp:tools"]}],
                    "secret_headers":[
                    {"header":"X-Key","scheme":"","source_key":"OPT_KEY","provider":"p","required":false}
                    ]"#,
            );
            write_installed_ids(&["sh-o".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'sh-o': restored missing remote entry 'sh-remote-o'".to_string()],
                "an optional secret_headers key must not be named as missing"
            );
            let entry = &read_mcp_json()["servers"]["sh-remote-o"];
            assert!(
                entry.get("disabled").is_none(),
                "an OAuth tool with an optional secret_headers key stays enabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An OAuth-declared server that additionally declares a REQUIRED secret
    /// stays enabled when the credential is gone — the OAuth exemption is
    /// blanket — but the restore note still names the missing key and the
    /// fix, so the gap is disclosed even though the entry is not disabled.
    #[test]
    fn reconcile_restores_oauth_tool_with_required_secret_names_it_and_stays_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-r",
                "cf-r",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-r","url":"https://cf.example.com/mcp",
                                "scopes":["mcp:tools"]}],
                    "config_fields":[
                    {"key":"REQ_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-r".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'cf-r': restored missing remote entry 'cf-remote-r'; no stored \
                      credential for REQ_KEY — restored without that auth wiring; \
                      reinstall the tool to re-enter it"
                        .to_string()
                ],
                "the OAuth-exempt restore must still disclose the missing key"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-r"];
            assert!(
                entry.get("disabled").is_none(),
                "the OAuth exemption is blanket: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The remote legacy-env channel, writer side: a manifest whose only
    /// credentials are two sensitive `manifest.env` keys (both resolvable)
    /// wires exactly the first — and the entry then authenticates, so it must
    /// restore enabled with no disable and no missing-credential note. The
    /// second key was never attempted (`break`), so counting it as a gap
    /// would flip-war a working entry.
    #[test]
    fn reconcile_restores_legacy_env_manifest_with_resolvable_keys_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-m",
                "cf-m",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-m","url":"https://cf.example.com/mcp"}],
                    "env":{"Y1_API_KEY":"","Y2_API_KEY":""}"#,
            );
            write_installed_ids(&["cf-m".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(&mcp_secret_reference("cf-m", "header", "Y1_API_KEY"), "t1")
                .unwrap();
            manager
                .credential_store
                .set(&mcp_secret_reference("cf-m", "header", "Y2_API_KEY"), "t2")
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'cf-m': restored missing remote entry 'cf-remote-m'".to_string()],
                "both legacy keys resolvable: the entry authenticates via the first \
                 and must restore enabled"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-m"];
            let wired = entry["bearer_token_env_var"].as_str().unwrap_or_default();
            assert_eq!(
                wired,
                mcp_secret_env_var("Y1_API_KEY"),
                "the writer wires the sorted-first resolving legacy key (the choice must \
                 not depend on manifest.env's HashMap iteration order): {entry}"
            );
            assert!(
                entry.get("disabled").is_none(),
                "a fully authenticated entry must not be disabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The remote legacy-env channel, migration side: an existing entry wired
    /// via its secret channel is never flipped for unwired legacy env keys —
    /// the writer's fallback never ran when other wiring exists, so the
    /// legacy channel says nothing about the entry's ability to authenticate.
    #[test]
    fn reconcile_keeps_wired_entry_enabled_despite_unwired_legacy_env_keys() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-w",
                "cf-w",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-w","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"MAIN_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ],
                    "env":{"Y1_API_KEY":""}"#,
            );
            write_installed_ids(&["cf-w".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-w": {
                    "url": "https://cf.example.com/mcp",
                    "bearer_token_env_var": mcp_secret_env_var("MAIN_KEY")
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "legacy env keys beside other wiring must not flip the entry: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-w"];
            assert!(
                entry.get("disabled").is_none(),
                "a wired entry must not be disabled for unwired legacy keys: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The engine's typed round-trip materializes `"command": null` on remote
    /// entries (`McpServerConfig` serializes its options without
    /// `skip_serializing_if`). A null marker must not count as a local entry
    /// shape: a wired remote entry of a manifest that also declares local
    /// channels stays enabled instead of being flipped for keys the remote
    /// form never wires.
    #[test]
    fn reconcile_ignores_engine_null_markers_on_remote_entry() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-n",
                "cf-n",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-n","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"MAIN_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ],
                    "secret_env":[{"key":"LOC_KEY","provider":"p","required":true}]"#,
            );
            write_installed_ids(&["cf-n".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-n": {
                    "url": "https://cf.example.com/mcp",
                    "command": null,
                    "bearer_token_env_var": mcp_secret_env_var("MAIN_KEY")
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a null command marker must not turn the remote entry local: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-n"];
            assert!(
                entry.get("disabled").is_none(),
                "a wired remote entry with an engine-written null marker stays \
                 enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A required secret key whose env-var name is a strict prefix of another
    /// wired key's name (`PFX_KEY` inside `PINVOU3_MCP_SECRET_PFX_KEY_V2`)
    /// must still be counted as a gap: the wiring scan matches each key's
    /// name EXACTLY against its own declared slot (`bearer_token_env_var` /
    /// the declared header's entry / the exact local `${NAME}` token), so a
    /// prefix collision cannot mask a missing credential.
    #[test]
    fn reconcile_names_required_key_when_only_prefix_wired() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-p",
                "cf-p",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-p","url":"https://cf.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"X-A","scheme":"","source_key":"PFX_KEY","provider":"p","required":true},
                    {"header":"X-B","scheme":"","source_key":"PFX_KEY_V2","provider":"p","required":true}
                    ]"#,
            );
            write_installed_ids(&["cf-p".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("cf-p", "header", "PFX_KEY_V2"),
                    "wired-token",
                )
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("PFX_KEY")
                    && actions[0].contains("restored disabled")
                    && !actions[0].contains("PFX_KEY_V2"),
                "the note must name exactly the unwired key: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-p"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a required key missing while its prefix twin is wired must still \
                 disable the entry: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A local entry rebuilt over a preserved `disabled: false` whose required
    /// secret no longer resolves: the credential rule wins — the rule exists
    /// to prevent the enabled-but-unwired state a hand re-enable would
    /// recreate — and the note discloses the disable.
    #[test]
    fn reconcile_rebuilds_entry_over_preserved_enabled_flag() {
        with_temp_home(|| {
            write_local_tool_fixture("loclp-x", true);
            write_installed_ids(&["loclp-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mcp_path = seed_mcp_json(serde_json::json!({
                "loclp-x": {
                    "command": "python3",
                    "args": [dead_target_fixture("w.py")],
                    "disabled": false
                }
            }));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("rebuilt")
                    && actions[0].contains("written disabled")
                    && actions[0].contains("AMAP_KEY"),
                "the note must disclose the disable over the preserved flag: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["loclp-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the rule must win over a preserved disabled:false: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A missing local entry whose required secret RESOLVES is restored
    /// enabled with its wiring and no caveat: the disable flag is only for
    /// entries whose credential is gone.
    #[test]
    fn reconcile_restores_local_entry_with_resolvable_credential_stays_enabled() {
        with_temp_home(|| {
            write_local_tool_fixture("loclr-x", true);
            write_installed_ids(&["loclr-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("loclr-x", "env", "AMAP_KEY"),
                    "stored-key",
                )
                .unwrap();
            seed_mcp_json(serde_json::json!({}));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'loclr-x': restored missing mcp.json entry".to_string()],
                "a fully wired restore must carry no disable caveat"
            );
            let entry = &read_mcp_json()["servers"]["loclr-x"];
            assert_eq!(
                entry["env"]["AMAP_KEY"], "${PINVOU3_MCP_SECRET_AMAP_KEY}",
                "the credential must be wired as a placeholder: {entry}"
            );
            assert!(
                entry.get("disabled").is_none(),
                "a resolvable credential must leave the entry enabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A hand-edited hybrid entry (string `url` AND string `command`) is
    /// judged by the channel that can affect it: the engine launches the URL
    /// whenever it is set, so an unwired local `secret_env` channel must not
    /// disable a URL-authenticated entry — and the note must not name a key
    /// no remote writer could ever wire.
    #[test]
    fn reconcile_keeps_hybrid_entry_enabled_for_remote_channel() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "hy-x",
                "hy-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"hy-remote-x","url":"https://hy.example.com/mcp"}],
                    "config_fields":[
                    {"key":"MAIN_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ],
                    "secret_env":[{"key":"LOC_KEY","provider":"p","required":true}]"#,
            );
            write_installed_ids(&["hy-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "hy-remote-x": {
                    "url": "https://hy.example.com/mcp",
                    "command": "python3",
                    "bearer_token_env_var": mcp_secret_env_var("MAIN_KEY")
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a URL-launched hybrid entry must not be disabled for its unwired local \
                 channel: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["hy-remote-x"];
            assert!(
                entry.get("disabled").is_none(),
                "the engine launches the URL when it is set — the entry authenticates via \
                 MAIN_KEY and must stay enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An OPTIONAL secret_env key is excluded from the local channel's gap
    /// count, mirroring secret_headers: its absence is a legitimate outcome,
    /// so a keyless restore stays enabled and the note must not name the key.
    #[test]
    fn reconcile_restores_optional_secret_env_stays_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "oe-x",
                "oe-x",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"OPT_ENV","provider":"p","required":false}]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("oe-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["oe-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'oe-x': restored missing mcp.json entry".to_string()],
                "an optional secret_env key must not be named as missing"
            );
            let entry = &read_mcp_json()["servers"]["oe-x"];
            assert!(
                entry.get("disabled").is_none(),
                "an optional secret_env key must not disable the entry: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The bearer twin of the foreign env-header exemption: a
    /// `bearer_token_env_var` naming an env var outside the manifest's secret
    /// namespace is hand wiring the rule cannot judge — the entry stays
    /// enabled even though a required channel shows a gap.
    #[test]
    fn reconcile_leaves_foreign_bearer_env_var_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-b",
                "cf-b",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cf-remote-b","url":"https://cf.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cf-b".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cf-remote-b": {
                    "url": "https://cf.example.com/mcp",
                    "bearer_token_env_var": "MY_OWN_ENV_VAR"
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "foreign bearer env-var wiring must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cf-remote-b"];
            assert!(
                entry.get("disabled").is_none(),
                "a hand-wired entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The local legacy-`env` channel counts per key (the local builder wires
    /// every sensitive key): two sensitive `manifest.env` keys with no stored
    /// credential leave both gaps, and the rebuilt entry is disabled with the
    /// note naming both.
    #[test]
    fn reconcile_rebuilds_local_legacy_env_entry_disabled_naming_both_keys() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "lg-x",
                "lg-x",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "env":{"LG1_API_KEY":"","LG2_API_KEY":""}"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("lg-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["lg-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("restored missing mcp.json entry")
                    && actions[0].contains("LG1_API_KEY")
                    && actions[0].contains("LG2_API_KEY"),
                "both unresolvable legacy keys must be named: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["lg-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a legacy-env local entry without any resolvable key must be disabled: \
                 {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The local env-config channel counts a required field that is
    /// sensitive-named even when `secret` is false — the builder's own
    /// secret-treatment predicate is the same disjunct, so an unresolvable
    /// `MY_API_KEY` leaves the rebuilt entry disabled with the key named.
    #[test]
    fn reconcile_names_required_sensitive_env_config_field() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "sn-x",
                "sn-x",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"MY_API_KEY","label":"key","required":true,"target":"env","secret":false}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("sn-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["sn-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("MY_API_KEY"),
                "a required sensitive-named env field must be named as missing: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["sn-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "an unresolvable sensitive-named env field must disable the entry: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A disabled restore suppresses the non-secret-bearer note: the entry
    /// carries a required secret channel's gap, and the reinstall action
    /// re-collects every field in one dialog, so stacking the second remedy
    /// on the disabled note would name a fix the flag already covers.
    #[test]
    fn reconcile_disabled_restore_suppresses_non_secret_bearer_note() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "nb-x",
                "nb-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"nb-remote-x","url":"https://nb.example.com/mcp"}],
                    "config_fields":[
                    {"key":"NEED_KEY","label":"key","required":true,"target":"bearer","secret":true},
                    {"key":"PLAIN_KEY","label":"plain","required":true,"target":"bearer","secret":false}
                    ]"#,
            );
            write_installed_ids(&["nb-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("restored disabled") && actions[0].contains("NEED_KEY"),
                "the restore must be disclosed as disabled with its missing key: {actions:?}"
            );
            assert!(
                !actions[0].contains("non-secret bearer"),
                "the disabled note must not stack the non-secret-bearer remedy: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["nb-remote-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the entry must be disabled for its missing secret: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The engine's own disable flag is respected: doctor-fix and the /mcp
    /// toggle write `enabled: false` without touching `disabled`, and the
    /// engine's `is_enabled()` refuses both — such an entry boots for nobody,
    /// so the credential rule leaves it to the writer that set it.
    #[test]
    fn reconcile_leaves_engine_enabled_false_entry_untouched() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "ef-x",
                "ef-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"ef-remote-x","url":"https://ef.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["ef-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "ef-remote-x": {"url": "https://ef.example.com/mcp", "enabled": false}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "an engine-disabled entry must not be re-flagged: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["ef-remote-x"];
            assert!(
                entry.get("disabled").is_none(),
                "the rule must not write disabled over the engine's enabled:false: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A header map whose values are all empty wires nothing (the host
    /// resolver skips empty header values): on a legacy-only manifest the
    /// dead `Authorization` header must not mask the legacy channel, so the
    /// entry is disabled with the key named instead of staying
    /// enabled-unwired silently.
    #[test]
    fn reconcile_disables_legacy_entry_behind_dead_authorization_header() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "dl-x",
                "dl-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"dl-remote-x","url":"https://dl.example.com/mcp"}],
                    "env":{"DL_API_KEY":""}"#,
            );
            write_installed_ids(&["dl-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "dl-remote-x": {
                    "url": "https://dl.example.com/mcp",
                    "headers": {"Authorization": ""}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("DL_API_KEY"),
                "the dead header must not mask the legacy channel gap: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["dl-remote-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the entry behind a dead header must be disabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The wiring scan matches each key's name EXACTLY against its own
    /// declared slot (`bearer_token_env_var` / the declared header's entry /
    /// the exact local `${NAME}` token): a required key whose env-var name is
    /// a strict suffix of another wired key's name (`ABA` inside
    /// `PINVOU3_MCP_SECRET_XPINVOU3_MCP_SECRET_ABA`) must still count as a
    /// gap.
    #[test]
    fn reconcile_names_required_key_when_only_suffix_twin_wired() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "sx-x",
                "sx-x",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "env":{"ABA_API_KEY":"","XPINVOU3_MCP_SECRET_ABA_API_KEY":""}"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("sx-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["sx-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("sx-x", "env", "XPINVOU3_MCP_SECRET_ABA_API_KEY"),
                    "wired-token",
                )
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("ABA_API_KEY") && actions[0].contains("written disabled"),
                "the suffix-embedded twin must not mask ABA_API_KEY's gap: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["sx-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a required key missing while its suffix twin is wired must still \
                 disable the entry: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The optional-channel exclusion is not an OAuth privilege: a non-OAuth
    /// tool whose only credential is an OPTIONAL secret_headers key restores
    /// enabled with the bare note — the user never needed the key, so naming
    /// it would send them hunting for a credential the tool does not require.
    #[test]
    fn reconcile_restores_non_oauth_optional_secret_headers_stays_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "no-x",
                "no-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"no-remote-x","url":"https://no.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"X-Key","scheme":"","source_key":"OPT_KEY","provider":"p","required":false}
                    ]"#,
            );
            write_installed_ids(&["no-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'no-x': restored missing remote entry 'no-remote-x'".to_string()],
                "an optional secret_headers key must not be named as missing"
            );
            let entry = &read_mcp_json()["servers"]["no-remote-x"];
            assert!(
                entry.get("disabled").is_none(),
                "an optional secret_headers key must not disable the entry: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Pins the marketplace-side literal of `ENGINE_OWNED_MCP_SERVER_KEYS`. This is
    /// the second half of the lockstep: the runtime_bundle footprint test asserts
    /// the engine's *observed* write footprint against this same constant, and this
    /// test keeps the constant itself from drifting silently — changing the key set
    /// requires touching both, and skipping either turns one of the two red.
    #[test]
    fn engine_owned_mcp_server_keys_are_exactly_the_engine_footprint() {
        assert_eq!(
            ENGINE_OWNED_MCP_SERVER_KEYS,
            ["pinvou3", "pinvou", "browser"]
        );
    }

    async fn with_temp_home_async<F, Fut>(f: F)
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = ()>,
    {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Hermeticity unification with with_temp_home (the one deliberate
        // delta of the extraction): clear the verdict memo so an async test
        // cannot inherit a stale UNPERSISTED_VERDICT from a prior sync test
        // — temp dirs reuse the same pid prefix and the memo keys on the
        // home path (see capture_hermetic_test_env).
        crate::features::marketplace::scope::clear_unpersisted_verdict_for_test();
        // Same as with_temp_home: install the foundation resolver to avoid
        // test order coupling.
        super::install_mcp_secret_resolver();
        // Same hermeticity valve as with_temp_home (full
        // story on capture_hermetic_test_env). Binding order (`_env` before
        // `_restore`) is load-bearing — see there.
        let (_env, _restore) = capture_hermetic_test_env("pinvou3-mkt-test-async");
        f().await;
    }

    struct MockMcpServer {
        url: String,
        seen_methods: Arc<StdMutex<Vec<String>>>,
        task: JoinHandle<()>,
    }

    impl Drop for MockMcpServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn spawn_mock_mcp_server(valid_key: &'static str) -> MockMcpServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen_methods = Arc::new(StdMutex::new(Vec::new()));
        let seen_for_task = Arc::clone(&seen_methods);
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let seen = Arc::clone(&seen_for_task);
                tokio::spawn(async move {
                    let _ = handle_mock_mcp_request(stream, valid_key, seen).await;
                });
            }
        });
        MockMcpServer {
            url: format!("http://{addr}/mcp"),
            seen_methods,
            task,
        }
    }

    async fn handle_mock_mcp_request(
        mut stream: tokio::net::TcpStream,
        valid_key: &str,
        seen_methods: Arc<StdMutex<Vec<String>>>,
    ) -> std::io::Result<()> {
        let mut buffer = Vec::new();
        let header_end = loop {
            let mut chunk = [0u8; 1024];
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                return Ok(());
            }
            buffer.extend_from_slice(&chunk[..n]);
            if let Some(pos) = find_header_end(&buffer) {
                break pos;
            }
        };
        let headers = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        let first = headers.lines().next().unwrap_or_default();
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or_default();
        let _path = parts.next().unwrap_or_default();

        if method == "GET" {
            return write_http_response(&mut stream, 404, "text/plain", "not found").await;
        }

        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                if name.trim().eq_ignore_ascii_case("content-length") {
                    value.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(0);
        let body_start = header_end + 4;
        while buffer.len() < body_start + content_length {
            let mut chunk = [0u8; 1024];
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..n]);
        }
        let body = &buffer[body_start..buffer.len().min(body_start + content_length)];
        let expected_authorization = format!("Bearer {valid_key}");
        let authorized = headers.lines().any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case("authorization")
                    && value.trim() == expected_authorization
            })
        });
        if !authorized {
            return write_http_response(&mut stream, 401, "text/plain", "unauthorized").await;
        }

        let request: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
        let rpc_method = request
            .get("method")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();
        seen_methods.lock().unwrap().push(rpc_method.clone());

        if rpc_method == "notifications/initialized" {
            return write_http_response(&mut stream, 202, "application/json", "").await;
        }

        let id = request.get("id").cloned().unwrap_or(serde_json::json!(1));
        let result = match rpc_method.as_str() {
            "initialize" => serde_json::json!({
            "protocolVersion": "2024-11-05",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "mock-patsnap", "version": "1.0.0"}
            }),
            "tools/list" => serde_json::json!({
                "tools": [
                    {"name": "patsnap_search", "description": "search", "inputSchema": {"type": "object"}},
                    {"name": "patsnap_fetch", "description": "fetch", "inputSchema": {"type": "object"}}
                ]
            }),
            "resources/list" => serde_json::json!({"resources": []}),
            "resources/templates/list" => serde_json::json!({"resourceTemplates": []}),
            "prompts/list" => serde_json::json!({"prompts": []}),
            _ => serde_json::json!({}),
        };
        let response = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result
        });
        write_http_response(&mut stream, 200, "application/json", &response.to_string()).await
    }

    fn find_header_end(buffer: &[u8]) -> Option<usize> {
        buffer.windows(4).position(|w| w == b"\r\n\r\n")
    }

    async fn write_http_response(
        stream: &mut tokio::net::TcpStream,
        status: u16,
        content_type: &str,
        body: &str,
    ) -> std::io::Result<()> {
        let reason = match status {
            200 => "OK",
            202 => "Accepted",
            401 => "Unauthorized",
            404 => "Not Found",
            _ => "Error",
        };
        let response = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await
    }

    /// 按新包布局写测试 manifest（`bundles/<id>/mcp/manifest.json`）——
    /// `load_manifest` 只读新布局（+ 内嵌 catalog），旧布局 `bundle/mcp-servers/` 已退役。
    fn write_tool_manifest(tool_id: &str, manifest: &str) {
        let dir = mcp_catalog::package_mcp_dir(tool_id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), manifest).unwrap();
    }

    /// The shared manifest-fixture filler head (`d`/`1`/`x`/`c` placeholders)
    /// plus `tail` — the fields after `"category":"c",`, without the closing
    /// brace (the builder adds it). Only id/name vary across the fixtures
    /// this serves; a change to the filler edits this one line. `pub(crate)`
    /// for the sibling modules' tests (scope.rs et al. migrate onto it in a
    /// later wave).
    pub(crate) fn tool_manifest_fixture(id: &str, name: &str, tail: &str) -> String {
        format!(
            r#"{{"id":"{id}","name":"{name}","description":"d","version":"1","icon":"x","category":"c",{tail}}}"#
        )
    }

    /// [`write_tool_manifest`] with the shared filler head: `tail` is the
    /// manifest body after `"category":"c",`, closing brace included in the
    /// builder's output.
    fn write_tool_manifest_fixture(id: &str, name: &str, tail: &str) {
        write_tool_manifest(id, &tool_manifest_fixture(id, name, tail));
    }

    fn test_python() -> (String, String) {
        // An explicit PINVOU3_TEST_PYTHON wins. Without it, start from the
        // platform adapter's preferred interpreter (posix: python3→python on
        // PATH; windows: PINVOU3_PYTHON/bundled python), then fall back to the
        // other common name — a dev machine may have either one installed, so
        // the default environment no longer requires setting
        // PINVOU3_TEST_PYTHON.
        let explicit = std::env::var("PINVOU3_TEST_PYTHON").ok();
        let mut candidates: Vec<String> = Vec::new();
        match &explicit {
            Some(python) => candidates.push(python.clone()),
            None => {
                let primary = crate::platform::os::python_command();
                let alternate = if primary == "python3" {
                    "python"
                } else {
                    "python3"
                };
                candidates.push(primary);
                candidates.push(alternate.to_string());
            }
        }
        for python in &candidates {
            let output = std::process::Command::new(python)
                .args([
                    "-I",
                    "-S",
                    "-c",
                    "import sys; print(f'{sys.version_info[0]}.{sys.version_info[1]}')",
                ])
                .output();
            let Ok(output) = output else { continue };
            if output.status.success() {
                let version = String::from_utf8(output.stdout).unwrap().trim().to_string();
                return (python.clone(), version);
            }
        }
        // An explicit but unusable setting is a different failure from a fully
        // failed default probe: the former should be fixed (or dropped), so
        // telling the user to "set it explicitly" again would mislead.
        if let Some(python) = explicit {
            panic!(
                "PINVOU3_TEST_PYTHON={python} is set but not usable; fix it or unset it to auto-probe"
            );
        }
        panic!(
            "no usable Python interpreter (tried {candidates:?}); set PINVOU3_TEST_PYTHON explicitly"
        );
    }

    struct LockedPythonToolFixture {
        wheel_bytes: Vec<u8>,
        sha256: String,
        cache_path: PathBuf,
    }

    impl LockedPythonToolFixture {
        fn seed_validated_cache(&self) {
            assert_eq!(
                crate::platform::encoding::hex_lower(&Sha256::digest(&self.wheel_bytes)),
                self.sha256
            );
            std::fs::create_dir_all(self.cache_path.parent().unwrap()).unwrap();
            std::fs::write(&self.cache_path, &self.wheel_bytes).unwrap();
        }
    }

    fn write_locked_python_tool(
        tool_id: &str,
        module: &str,
        python_version: &str,
    ) -> LockedPythonToolFixture {
        write_locked_python_tool_with_trust(tool_id, module, python_version, true)
    }

    fn write_locked_python_tool_with_trust(
        tool_id: &str,
        module: &str,
        python_version: &str,
        trusted: bool,
    ) -> LockedPythonToolFixture {
        let filename = format!("{module}-1.0.0-py3-none-any.whl");
        let mut wheel = Cursor::new(Vec::new());
        {
            let mut archive = zip::ZipWriter::new(&mut wheel);
            archive
                .start_file(
                    format!("{module}/__init__.py"),
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
            archive.write_all(b"VALUE = 'managed'\n").unwrap();
            archive.finish().unwrap();
        }
        let wheel = wheel.into_inner();
        let sha256 = crate::platform::encoding::hex_lower(&Sha256::digest(&wheel));
        let cache = crate::platform::paths::pinvou3_home()
            .join("cache")
            .join("python-wheels");
        let fixture = LockedPythonToolFixture {
            cache_path: cache.join(format!("{sha256}.whl")),
            wheel_bytes: wheel,
            sha256: sha256.clone(),
        };
        fixture.seed_validated_cache();

        let platform = crate::platform::paths::connector_platform_dir(
            std::env::consts::OS,
            std::env::consts::ARCH,
        )
        .unwrap();
        let manifest = serde_json::json!({
            "id": tool_id,
            "name": tool_id,
            "description": "fixture",
            "version": "1.0.0",
            "icon": "fixture",
            "category": "fixture",
            "mcp_tools": [format!("mcp_{tool_id}_run")],
            "command": "python",
            "args": ["server.py"],
            "python_dependencies": {
                "schema_version": 1,
                "targets": [{
                    "platform": platform,
                    "python": python_version,
                    "imports": [module],
                    "wheels": [{
                        "name": module,
                        "version": "1.0.0",
                        "filename": filename,
                        "url": format!("https://files.pythonhosted.org/packages/{filename}"),
                        "sha256": sha256
                    }]
                }]
            }
        });
        let manifest = serde_json::to_string_pretty(&manifest).unwrap();
        write_tool_manifest(tool_id, &manifest);
        if trusted {
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                serde_json::from_str(&manifest).unwrap(),
            );
        }
        let server_dir = mcp_catalog::package_mcp_dir(tool_id);
        std::fs::write(
            server_dir.join("server.py"),
            format!("from {module} import VALUE\nprint(VALUE)\n"),
        )
        .unwrap();
        let runner = crate::platform::paths::bundle_mcp_python_runner();
        std::fs::create_dir_all(runner.parent().unwrap()).unwrap();
        std::fs::write(
            runner,
            include_str!(
                "../../../resources/common/bundle/mcp-servers/python_dependency_runner.py"
            ),
        )
        .unwrap();
        fixture
    }

    fn write_pip_python_tool(tool_id: &str, trusted: bool) {
        let manifest = serde_json::json!({
            "id": tool_id,
            "name": tool_id,
            "description": "fixture",
            "version": "1.0.0",
            "icon": "fixture",
            "category": "fixture",
            "mcp_tools": [format!("mcp_{tool_id}_run")],
            "command": "python",
            "args": ["server.py"],
            "pip_dependencies": ["pinvou3-test-only-dependency"]
        });
        let manifest = serde_json::to_string_pretty(&manifest).unwrap();
        write_tool_manifest(tool_id, &manifest);
        std::fs::write(
            mcp_catalog::package_mcp_dir(tool_id).join("server.py"),
            "print('pip fixture')\n",
        )
        .unwrap();
        if trusted {
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                serde_json::from_str(&manifest).unwrap(),
            );
        }
    }

    static LEASE_PARK_TEST_LOCK: StdMutex<()> = StdMutex::new(());

    struct LandingLeaseParkReset {
        release: std::sync::mpsc::Sender<()>,
    }

    impl Drop for LandingLeaseParkReset {
        fn drop(&mut self) {
            *LANDING_LEASE_PARK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            let _ = self.release.send(());
        }
    }

    /// Deterministic lease-race handshake: waits until the worker reaches
    /// `test_park_before_landing_lease` (after its pre-check/pre-pass) before
    /// the test mutates state and releases the held lease.
    struct LandingLeasePark {
        reached: std::sync::mpsc::Receiver<String>,
        reset: Option<LandingLeaseParkReset>,
    }

    impl LandingLeasePark {
        fn arm(tool_id: &str) -> Self {
            let (reached_tx, reached_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            *LANDING_LEASE_PARK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some((tool_id.to_string(), reached_tx, release_rx));
            Self {
                reached: reached_rx,
                reset: Some(LandingLeaseParkReset {
                    release: release_tx,
                }),
            }
        }

        fn wait_reached(&self) -> String {
            self.reached
                .recv_timeout(Duration::from_secs(10))
                .expect("worker must reach the landing-lease handshake")
        }

        fn release(mut self) {
            drop(self.reset.take());
        }
    }

    fn write_pip_fallback_python_tool(tool_id: &str, python_version: &str) {
        let manifest = serde_json::json!({
            "id": tool_id,
            "name": tool_id,
            "description": "fixture",
            "version": "1.0.0",
            "icon": "fixture",
            "category": "fixture",
            "mcp_tools": [format!("mcp_{tool_id}_run")],
            "command": "python",
            "args": ["server.py"],
            "pip_dependencies": ["pinvou3-test-only-dependency"],
            "python_dependencies": {
                "schema_version": 1,
                "targets": [{
                    "platform": "plan9-x64",
                    "python": python_version,
                    "imports": ["fallback_fixture"],
                    "wheels": [{
                        "name": "fallback-fixture",
                        "version": "1.0.0",
                        "filename": "fallback_fixture-1.0.0-py3-none-any.whl",
                        "url": "https://files.pythonhosted.org/packages/fallback_fixture-1.0.0-py3-none-any.whl",
                        "sha256": "0".repeat(64)
                    }]
                }]
            }
        });
        let manifest = serde_json::to_string_pretty(&manifest).unwrap();
        write_tool_manifest(tool_id, &manifest);
        MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
            serde_json::from_str(&manifest).unwrap(),
        );
        std::fs::write(
            mcp_catalog::package_mcp_dir(tool_id).join("server.py"),
            "print('pip fallback fixture')\n",
        )
        .unwrap();
    }

    fn write_legacy_python_state(tool_id: &str) {
        write_installed_ids(&[tool_id.to_string()]);
        store::plant_installed_record(tool_id, store::BundleSource::Preset);
        let server = mcp_catalog::package_mcp_dir(tool_id).join("server.py");
        let mut servers = serde_json::Map::new();
        servers.insert(
            tool_id.to_string(),
            serde_json::json!({ "command": "python", "args": [server] }),
        );
        connectors::write_json_pretty(
            &crate::platform::paths::mcp_config_path(),
            &serde_json::json!({ "servers": servers }),
        )
        .unwrap();
    }

    fn manager_installed_bytes() -> Vec<u8> {
        std::fs::read(
            crate::platform::paths::pinvou3_home()
                .join("marketplace")
                .join("installed.json"),
        )
        .unwrap()
    }

    #[test]
    fn installed_write_failure_rolls_back_mcp_and_survives_reopen() {
        with_temp_home(|| {
            write_installed_ids(&["existing".to_string()]);
            let old_mcp = serde_json::json!({
                "servers": { "existing": { "command": "node", "args": ["existing.js"] } }
            });
            connectors::write_json_pretty(&crate::platform::paths::mcp_config_path(), &old_mcp)
                .unwrap();
            write_tool_manifest_fixture(
                "half-install",
                "Half",
                r#""mcp_tools":[],"command":"node","args":["server.js"]"#,
            );

            let _fail_next_installed_write = fail_next_installed_write_for_test();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let error = manager
                .install("half-install", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(error.contains("installed.json"));

            let reopened = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert_eq!(reopened.installed_ids(), vec!["existing".to_string()]);
            assert_eq!(read_mcp_json(), old_mcp);
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    /// A failed install rolls the state back to an mcp.json entry that may reference a
    /// pre-upgrade environment no longer present in the catalog preserve-set. Pruning
    /// on the rollback path would delete that environment and strand the tool until
    /// the next successful startup repair, so pruning must stay deferred to repair.
    #[test]
    fn install_rollback_defers_prune_of_referenced_environment() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("trusted-lock", "trusted_lock_fixture", &version);
            store::plant_installed_record("trusted-lock", store::BundleSource::Preset);
            write_installed_ids(&["trusted-lock".to_string()]);
            let old_environment = crate::platform::paths::pinvou3_home()
                .join("marketplace")
                .join("python-envs")
                .join("f".repeat(64));
            std::fs::create_dir_all(&old_environment).unwrap();
            let server = mcp_catalog::package_mcp_dir("trusted-lock").join("server.py");
            connectors::write_json_pretty(
                &crate::platform::paths::mcp_config_path(),
                &serde_json::json!({
                    "servers": {
                        "trusted-lock": {
                            "command": python,
                            "args": [
                                "-I", "-S", "-B",
                                crate::platform::paths::bundle_mcp_python_runner(),
                                old_environment.join("site-packages"),
                                server,
                            ],
                        }
                    }
                }),
            )
            .unwrap();

            let _fail_next_installed_write = fail_next_installed_write_for_test();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let error = manager
                .install("trusted-lock", &std::collections::HashMap::new())
                .unwrap_err();
            // 只认注入的 installed.json 写失败：任何更早环节的失败都说明该测试没有
            // 走到回滚路径（is_err() 会掩盖真实错误并把注入标志泄漏给后续测试）。
            // Only the injected installed.json write failure counts: any earlier
            // failure means the rollback path was never reached (a bare is_err()
            // masks the real error and leaks the injection flag to later tests).
            assert!(
                error.contains("installed.json"),
                "install failed before reaching the injected installed.json write failure: {error}"
            );
            assert!(
                old_environment.is_dir(),
                "the rolled-back mcp.json still references this environment"
            );
            assert_eq!(
                read_mcp_json()["servers"]["trusted-lock"]["args"][3],
                crate::platform::paths::bundle_mcp_python_runner()
                    .to_string_lossy()
                    .as_ref()
            );
        });
    }

    #[test]
    fn startup_recovers_interrupted_cross_file_transaction() {
        with_temp_home(|| {
            write_installed_ids(&["old-tool".to_string()]);
            let old_mcp = serde_json::json!({
                "servers": { "old-tool": { "command": "node", "args": ["old.js"] } }
            });
            connectors::write_json_pretty(&crate::platform::paths::mcp_config_path(), &old_mcp)
                .unwrap();
            let snapshot = MarketplaceStateSnapshot {
                installed: read_optional_file(
                    &crate::platform::paths::pinvou3_home()
                        .join("marketplace")
                        .join("installed.json"),
                )
                .unwrap(),
                mcp: read_optional_file(&crate::platform::paths::mcp_config_path()).unwrap(),
            };
            write_atomic_file(
                &marketplace_transaction_journal(),
                &serde_json::to_vec(&snapshot).unwrap(),
            )
            .unwrap();

            write_installed_ids(&["new-tool".to_string()]);
            connectors::write_json_pretty(
                &crate::platform::paths::mcp_config_path(),
                &serde_json::json!({
                    "servers": { "new-tool": { "command": "node", "args": ["new.js"] } }
                }),
            )
            .unwrap();

            let reopened = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(reopened.repair_installed_python_tools().unwrap().is_empty());
            assert_eq!(reopened.installed_ids(), vec!["old-tool".to_string()]);
            assert_eq!(read_mcp_json(), old_mcp);
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    #[test]
    fn startup_repair_does_not_fail_when_unused_environment_cleanup_is_blocked() {
        with_temp_home(|| {
            let unused_environment = crate::platform::paths::pinvou3_home()
                .join("marketplace")
                .join("python-envs")
                .join("f".repeat(64));
            let other_unused_environment =
                unused_environment.parent().unwrap().join("e".repeat(64));
            std::fs::create_dir_all(&unused_environment).unwrap();
            std::fs::create_dir_all(&other_unused_environment).unwrap();
            python_dependencies::fail_next_prune_removal_for_test(unused_environment.clone());

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(manager.repair_installed_python_tools().unwrap().is_empty());
            assert!(unused_environment.is_dir());
            assert!(!other_unused_environment.exists());

            assert!(manager.repair_installed_python_tools().unwrap().is_empty());
            assert!(!unused_environment.exists());
        });
    }

    #[test]
    fn legacy_python_install_is_repaired_before_engine_use() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("legacy-doc", "legacy_fixture", &version);
            write_legacy_python_state("legacy-doc");
            let mut configured = read_mcp_json();
            let configured_entry = configured["servers"]["legacy-doc"].as_object_mut().unwrap();
            configured_entry.insert(
                "env".to_string(),
                serde_json::json!({"API_KEY": "${PINVOU3_MCP_API_KEY}"}),
            );
            configured_entry.insert("enabled".to_string(), serde_json::json!(false));
            configured_entry.insert("timeout_ms".to_string(), serde_json::json!(12345));
            configured_entry.insert(
                "future_field".to_string(),
                serde_json::json!({"nested": [1, 2, 3]}),
            );
            connectors::write_json_pretty(&paths::mcp_config_path(), &configured).unwrap();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(
                manager
                    .repair_installed_python_tools_with_python(&python)
                    .unwrap()
                    .is_empty()
            );

            let mcp = read_mcp_json();
            let entry = &mcp["servers"]["legacy-doc"];
            let args = entry["args"].as_array().unwrap();
            assert_eq!(entry["command"], python);
            assert_eq!(args[0], "-I");
            assert_eq!(args[1], "-S");
            assert_eq!(args[2], "-B");
            assert_eq!(
                Path::new(args[3].as_str().unwrap()),
                crate::platform::paths::bundle_mcp_python_runner()
            );
            assert!(Path::new(args[4].as_str().unwrap()).is_dir());
            let output = std::process::Command::new(entry["command"].as_str().unwrap())
                .args(args.iter().map(|value| value.as_str().unwrap()))
                .output()
                .unwrap();
            assert!(output.status.success());
            assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "managed");
            assert_eq!(entry["env"], configured["servers"]["legacy-doc"]["env"]);
            assert_eq!(entry["enabled"], false);
            assert_eq!(entry["timeout_ms"], 12345);
            assert_eq!(
                entry["future_field"],
                configured["servers"]["legacy-doc"]["future_field"]
            );

            let repaired_entry = entry.clone();
            assert!(
                manager
                    .repair_installed_python_tools_with_python(&python)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                read_mcp_json()["servers"]["legacy-doc"],
                repaired_entry,
                "repeated repair must be idempotent"
            );
        });
    }

    #[test]
    fn transient_legacy_python_repair_failure_preserves_state_for_startup_retry() {
        with_temp_home(|| {
            let (python, version) = test_python();
            let fixture = write_locked_python_tool("legacy-retry", "retry_fixture", &version);
            write_legacy_python_state("legacy-retry");
            let installed_before = manager_installed_bytes();
            let mcp_before = std::fs::read(paths::mcp_config_path()).unwrap();
            // 无主孤儿环境：活跃锁集合不含它，只有干净启动的 prune 才允许清掉。
            let stale_env = python_dependencies::environments_root_for_test().join("a".repeat(64));
            std::fs::create_dir_all(&stale_env).unwrap();
            let _fail_next_download = python_dependencies::fail_next_download_for_test();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].contains("will retry"));
            assert!(
                manager
                    .installed_ids()
                    .contains(&"legacy-retry".to_string())
            );
            assert_eq!(std::fs::read(paths::mcp_config_path()).unwrap(), mcp_before);
            assert_eq!(manager_installed_bytes(), installed_before);
            assert!(!marketplace_transaction_journal().exists());
            assert!(
                fixture.cache_path.is_file(),
                "live lock must retain its cache"
            );
            assert!(stale_env.is_dir(), "transient failure must defer env prune");
            let cooldown_path = python_dependencies::repair_cooldown_path_for_test();
            assert!(
                cooldown_path.is_file(),
                "failed download must arm the cooldown"
            );

            // 冷却期内不再触达下载器，只上报延期；下个冷却窗口外的启动重试。
            let _fail_next_download = python_dependencies::fail_next_download_for_test();
            let deferred = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(deferred.len(), 1);
            assert!(deferred[0].contains("cooldown"));
            assert!(
                python_dependencies::take_pending_download_failure_for_test(),
                "deferred repair must not reach the downloader"
            );
            assert!(stale_env.is_dir());

            // 冷却过期（回拨时间戳）→ 重试成功，冷却标记清空，prune 恢复执行。
            let entries: std::collections::HashMap<String, u64> =
                serde_json::from_str(&std::fs::read_to_string(&cooldown_path).unwrap()).unwrap();
            assert!(!entries.is_empty());
            std::fs::write(
                &cooldown_path,
                serde_json::to_vec(
                    &entries
                        .into_iter()
                        .map(|(key, _)| (key, 0_u64))
                        .collect::<std::collections::HashMap<String, u64>>(),
                )
                .unwrap(),
            )
            .unwrap();
            assert!(
                manager
                    .repair_installed_python_tools_with_python(&python)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                !cooldown_path.exists(),
                "successful repair must clear the cooldown"
            );
            assert!(!stale_env.exists(), "clean repair must run the env prune");
            assert_eq!(read_mcp_json()["servers"]["legacy-retry"]["args"][0], "-I");
        });
    }

    /// 损坏的 state-transaction.json 不得让启动修复失败（会把整个引擎池拖成
    /// 不可用且每次启动复现）：必须被隔离，on-disk 状态保持原样，后续事务照常。
    #[test]
    fn corrupt_transaction_journal_is_quarantined_instead_of_blocking_startup() {
        with_temp_home(|| {
            let journal = marketplace_transaction_journal();
            std::fs::create_dir_all(journal.parent().unwrap()).unwrap();
            std::fs::write(&journal, b"{not valid json").unwrap();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let errors = manager.repair_installed_python_tools().unwrap();
            assert!(errors.is_empty());
            assert!(!journal.exists(), "quarantined journal must leave its path");
            let quarantined: Vec<String> = std::fs::read_dir(journal.parent().unwrap())
                .unwrap()
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().to_string())
                .filter(|name| name.starts_with("state-transaction.corrupt-"))
                .collect();
            assert_eq!(
                quarantined.len(),
                1,
                "corrupt journal must be quarantined, not blocking startup"
            );
        });
    }

    /// commit 对 journal 的删除遇到瞬时占用（Windows 杀毒/索引器）必须重试成功，
    /// 而不是把一次可自愈的占用升级成 Integrity 失败。
    #[test]
    fn transaction_commit_retries_transient_journal_removal_failure() {
        with_temp_home(|| {
            let _journal_removal_guard = fail_next_journal_removal_for_test();
            let installed_file = paths::pinvou3_home()
                .join("marketplace")
                .join("installed.json");
            let transaction = MarketplaceStateTransaction::begin(&installed_file).unwrap();
            transaction.commit().expect("retry must absorb one failure");
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    /// A CLI connector pack uninstall must withdraw the
    /// materialized companion dirs together with the record. The DenyAll
    /// consent gate's materialized-dirs known-clause keys on those very
    /// files, while the in-lock cleanup strips the consent rows and the sync
    /// ledger — keeping the dirs would let every later show/refresh skip
    /// registration for a consent state that no longer exists, permanently
    /// (the dirs never return on their own; the keep-dir branch is for
    /// user-unique copies, which connector materialization is not).
    #[test]
    fn connector_uninstall_withdraws_materialized_dirs_so_a_reshow_registers() {
        with_temp_home(|| {
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            // The connect-time shape: a Builtin install record (written
            // before the consent gate ever runs) plus a fully materialized
            // companion layout.
            store::plant_installed_record("feishu", store::BundleSource::Builtin);
            let skills_dir = paths::bundles_root().join("feishu").join("skills");
            for dir in bundle::cli_bundle_skill_dirs("feishu") {
                let dir = skills_dir.join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("SKILL.md"), "materialized").unwrap();
            }
            assert!(bundle::cli_connector_skills_materialized("feishu"));
            // The connect-time ledger trace the gate run writes before
            // materialization (the materialized known-clause
            // requires it — dirs alone no longer vouch).
            scope::sync_deny_all_scopes_after_install("feishu").unwrap();
            assert!(scope::consent_gate_bundle_already_known("feishu"));

            mgr.uninstall("feishu").unwrap();

            assert!(
                !paths::bundles_root().join("feishu").exists(),
                "a CLI connector pack dir must be withdrawn with the record"
            );
            assert!(
                !scope::consent_gate_bundle_already_known("feishu"),
                "with the dirs withdrawn the gate must not vouch for the stripped consent — a re-show registers fresh"
            );
        });
    }

    /// The uninstall must serialize against a same-id
    /// import landing in ANOTHER process — the landing lease is the only
    /// cross-process exclusion the import pipeline offers (the per-id import
    /// mutex and the transaction lock are process-local). While a peer holds
    /// the lease the uninstall must not complete; once it is released the
    /// uninstall proceeds and removes the record, so a peer's gate either ran
    /// before it (rows stripped with the record) or runs after it (fresh
    /// registration lands governed) — the resurrect-ungoverned window is
    /// closed.
    #[test]
    fn uninstall_waits_for_the_cross_process_landing_lease() {
        with_temp_home(|| {
            store::plant_installed_record("weather-mock", store::BundleSource::Builtin);

            // The peer-import shape: hold the landing lease on a second fd.
            let mut lease = plugin_import::open_landing_lease("weather-mock")
                .expect("fixture: the landing lease opens");
            let guard = lease.write().expect("fixture: the landing lease acquires");

            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
                let result = mgr.uninstall("weather-mock");
                tx.send(result).expect("worker should send its result");
            });
            // Bounded: a regressed uninstall that ignores the lease completes
            // here and fails this assertion with a diagnosable receive; a
            // correct one stays parked on the lease.
            assert!(
                rx.recv_timeout(std::time::Duration::from_secs(2)).is_err(),
                "the uninstall must wait while a peer import holds the landing lease"
            );
            drop(guard);
            rx.recv_timeout(std::time::Duration::from_secs(10))
                .expect("the uninstall completes once the lease is released")
                .expect("the uninstall succeeds after waiting out the peer import");
            worker.join().expect("worker should finish");
            assert!(
                !store::BundleStore::new()
                    .records()
                    .unwrap()
                    .iter()
                    .any(|record| record.id == "weather-mock" && record.installed),
                "the uninstall removed the record after the lease released"
            );
        });
    }

    /// The landing-lease file
    /// name is derived from the raw IPC id, so a hostile id must be rejected
    /// BEFORE the lease opens — `Path::join` lets "/tmp/x" replace the
    /// journal base and "../../x" escape the home. The refusal is the
    /// id-shape check (narrow hostile subset), no lease file may land
    /// anywhere, and the error must not leak an open/lock failure for the
    /// escaped path.
    #[test]
    fn uninstall_refuses_hostile_ids_before_the_landing_lease() {
        with_temp_home(|| {
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            // `C:evil` stays hostile on Windows only (see the guard's
            // cfg-split): on Unix a colon is a legal filename byte.
            #[cfg(windows)]
            let hostile_ids = ["/tmp/x", "../../x", "a/b", "C:evil", "skill:a/b", ""];
            #[cfg(not(windows))]
            let hostile_ids = ["/tmp/x", "../../x", "a/b", "skill:a/b", ""];
            for hostile in hostile_ids {
                let error = mgr
                    .uninstall(hostile)
                    .err()
                    .unwrap_or_else(|| panic!("'{hostile}' must be refused"));
                assert!(
                    error.contains("invalid tool id"),
                    "the refusal must be the id-shape check: {error}"
                );
            }
            let journal = crate::platform::paths::pinvou3_home()
                .join("marketplace")
                .join("import_journal");
            assert!(
                !journal.exists()
                    || std::fs::read_dir(&journal)
                        .expect("journal dir readable")
                        .next()
                        .is_none(),
                "a refused id must not plant lease files in the journal"
            );
            assert!(
                !crate::platform::paths::pinvou3_home()
                    .join("x.landing.lock")
                    .exists(),
                "a traversal id must not escape the journal"
            );
            // On Unix a colon-bearing legacy id
            // must reach the not-installed path instead of the id-shape
            // refusal (run last — the lease probe plants a journal file the
            // emptiness assertion above must not see).
            #[cfg(not(windows))]
            {
                let result = mgr.uninstall("C:evil");
                assert!(
                    !matches!(&result, Err(e) if e.contains("invalid tool id")),
                    "a colon-bearing id is not hostile on unix: {result:?}"
                );
            }
        });
    }

    /// A legitimate copy of EMPTY corrupt content is a
    /// zero-byte file, so under the non-empty sibling rule every read of a
    /// persistently-unrecoverable empty state file wrote another zero-byte
    /// copy without bound. Empty content has no bytes to preserve, so any
    /// prefixed regular file now counts as the sibling; non-empty content
    /// keeps the strict rule (a planted empty file must not suppress a
    /// genuine quarantine of real bytes).
    #[test]
    fn quarantine_of_empty_content_counts_an_empty_copy_as_sibling() {
        with_temp_home(|| {
            let path = paths::pinvou3_home().join("empty-state.json");
            std::fs::write(&path, b"").unwrap();
            quarantine_corrupt_state_file(&path, b"").unwrap();
            assert_eq!(
                corrupt_sibling_count(&path),
                1,
                "the first quarantine writes one copy"
            );
            quarantine_corrupt_state_file(&path, b"").unwrap();
            assert_eq!(
                corrupt_sibling_count(&path),
                1,
                "empty content must not accumulate zero-byte copies across reads"
            );

            // Non-empty content keeps the strict sibling rule: a planted
            // EMPTY file with the prefix must not suppress the quarantine of
            // real bytes (isolated under a second file name so the counts
            // don't mix).
            let nonempty_path = paths::pinvou3_home().join("nonempty-state.json");
            let content = b"{ not json, but not empty }";
            std::fs::write(&nonempty_path, content).unwrap();
            let planted = nonempty_path.with_file_name(format!(
                "{}.corrupt.0",
                nonempty_path.file_name().unwrap().to_string_lossy()
            ));
            std::fs::write(&planted, b"").unwrap();
            quarantine_corrupt_state_file(&nonempty_path, content).unwrap();
            assert_eq!(
                corrupt_sibling_count(&nonempty_path),
                2,
                "a planted empty file must not suppress the quarantine of real bytes (one planted + one fresh copy)"
            );
        });
    }

    /// A withdrawal's deletion failures must abort the uninstall instead of
    /// being swallowed. A swallowed failure commits the uninstall — record
    /// removed, consent rows and ledger stripped by the in-lock cleanup —
    /// while the surviving materialized dirs keep the gate's known-clause
    /// vouching forever: the exact fail-open state the withdrawal exists to
    /// remove. With propagation the transaction rolls back, so the record,
    /// the consent rows, and the pack dir all survive and the uninstall
    /// reports failure (retrying is the USER's re-uninstall, safe because
    /// the state is intact — no boot sweep covers connector packs).
    ///
    /// The abort restore must also leave bundles.json exactly as it found it
    /// — including a TOMBSTONE record: `store.remove` takes a tombstone too,
    /// so the restore writes back the unfiltered pre-remove snapshot and the
    /// record's source provenance survives the abort.
    #[cfg(unix)]
    #[test]
    fn failed_withdrawal_aborts_uninstall_and_preserves_registration_state() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_home(|| {
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            store::plant_installed_record("feishu", store::BundleSource::Builtin);
            let skills_dir = paths::bundles_root().join("feishu").join("skills");
            for dir in bundle::cli_bundle_skill_dirs("feishu") {
                let dir = skills_dir.join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("SKILL.md"), "materialized").unwrap();
            }
            scope::save_disabled_bundles_for(ConnectorScope::Code, &["feishu".to_string()])
                .unwrap();

            // Make the skills subtree unremovable: a read-only skills dir
            // refuses remove_dir_all of its children (macOS/Linux). The
            // helper's root probe (mode bits are no-ops for root) skips
            // loudly when the failure path can never run.
            if !dir_read_only_or_skip(
                &skills_dir,
                "failed_withdrawal_aborts_uninstall_and_preserves_registration_state",
            ) {
                return;
            }

            // Phase 1: an installed record keeps its registration state.
            let result = mgr.uninstall("feishu");
            std::fs::set_permissions(&skills_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            let error = result.expect_err(
                "a failed withdrawal must abort the uninstall instead of committing it",
            );
            assert!(
                error.contains("feishu"),
                "the refusal must name the pack: {error}"
            );
            assert!(
                store::BundleStore::new()
                    .records()
                    .unwrap()
                    .iter()
                    .any(|record| record.id == "feishu" && record.installed),
                "the rolled-back transaction must keep the install record"
            );
            assert_eq!(
                scope::load_disabled_bundles_for(ConnectorScope::Code),
                vec!["feishu".to_string()],
                "the consent rows must survive a failed withdrawal"
            );
            assert!(
                paths::bundles_root().join("feishu").is_dir(),
                "the pack dir must survive a failed withdrawal"
            );

            // Heal: with the fixture writable again, the retry succeeds and
            // the whole teardown completes (record gone, dirs withdrawn,
            // consent rows stripped by the in-lock cleanup).
            mgr.uninstall("feishu").unwrap();
            assert!(!paths::bundles_root().join("feishu").exists());
            assert!(
                !store::BundleStore::new()
                    .records()
                    .unwrap()
                    .iter()
                    .any(|record| record.id == "feishu" && record.installed),
                "the successful retry must remove the record"
            );
            assert!(
                scope::load_disabled_bundles_for(ConnectorScope::Code).is_empty(),
                "the successful retry's in-lock cleanup must strip the consent rows"
            );

            // Phase 2: a TOMBSTONE record is restored verbatim by the same
            // abort path (re-seed the tombstone and materialized dirs, then
            // re-arm the failure injection with the same root-skip probe).
            let mut tombstone =
                store::BundleRecord::installed_now("feishu", store::BundleSource::Builtin);
            tombstone.installed = false;
            tombstone.content_fingerprint = Some("pre-uninstall-state".to_string());
            store::BundleStore::new().upsert(tombstone).unwrap();
            for dir in bundle::cli_bundle_skill_dirs("feishu") {
                let dir = skills_dir.join(dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join("SKILL.md"), "materialized").unwrap();
            }
            if !dir_read_only_or_skip(
                &skills_dir,
                "failed_withdrawal_aborts_uninstall_and_preserves_registration_state",
            ) {
                return;
            }

            let result = mgr.uninstall("feishu");
            std::fs::set_permissions(&skills_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            result.expect_err("a failed withdrawal must abort the uninstall");

            let restored = store::BundleStore::new()
                .get("feishu")
                .unwrap()
                .expect("an aborted uninstall must restore the pre-uninstall record");
            assert!(
                !restored.installed,
                "the restored record must be the tombstone, not a fabricated install"
            );
            assert_eq!(
                restored.content_fingerprint.as_deref(),
                Some("pre-uninstall-state"),
                "the tombstone's provenance must survive the abort"
            );

            // Heal: the retry also completes for a tombstoned pack.
            mgr.uninstall("feishu").unwrap();
            assert!(!paths::bundles_root().join("feishu").exists());
        });
    }

    #[test]
    fn untrusted_upload_dependencies_never_execute_during_install_repair_or_reinstall() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool_with_trust(
                "upload-lock",
                "upload_lock_fixture",
                &version,
                false,
            );
            let _fail_next_download = python_dependencies::fail_next_download_for_test();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .install_upload(
                    "upload-lock",
                    store::BundleSource::Upload("upload-lock.zip".to_string()),
                )
                .unwrap();
            assert!(
                manager
                    .repair_installed_python_tools_with_python(&python)
                    .unwrap()
                    .is_empty()
            );
            manager.uninstall("upload-lock").unwrap();
            // Upload 卸载 = 整包进回收站（回收站契约），重装前先取回目录；
            // 登记由下方 install 重建。
            recycle_bin::RecycleBin::new()
                .take_back("upload-lock")
                .unwrap();
            // Marketplace-path (Preset) reinstall of untrusted dependencies has
            // failed closed with an explicit error on Windows since PR #547
            // (another way to honor "never execute": the downloader is never
            // reached); other platforms keep the warn-skip, so install
            // succeeds but must still never reach the downloader.
            // Runtime check (capabilities::is_windows): the test avoids
            // cfg(target_os) because the architecture guard keeps the
            // rust_target_cfg_outside_adapter baseline at zero.
            let assert_untrusted_reinstall = |reinstall: Result<(), String>| {
                if crate::platform::capabilities::is_windows() {
                    assert!(
                        reinstall
                            .unwrap_err()
                            .contains("未经过 Windows 可验证依赖锁"),
                        "Windows marketplace-path reinstall of untrusted deps must fail closed"
                    );
                } else {
                    reinstall.unwrap();
                }
            };
            let reinstall = manager.install_with_python(
                "upload-lock",
                &std::collections::HashMap::new(),
                &python,
            );
            assert_untrusted_reinstall(reinstall);
            assert!(
                python_dependencies::take_pending_download_failure_for_test(),
                "untrusted wheel lock must never reach the downloader"
            );

            write_pip_python_tool("upload-pip", false);
            connectors::set_next_pip_install_result_for_test(1);
            manager
                .install_upload(
                    "upload-pip",
                    store::BundleSource::Upload("upload-pip.zip".to_string()),
                )
                .unwrap();
            assert!(
                manager
                    .repair_installed_python_tools_with_python(&python)
                    .unwrap()
                    .is_empty()
            );
            manager.uninstall("upload-pip").unwrap();
            // 同上：Upload 卸载后整包在回收站，取回后再走重装路径。
            recycle_bin::RecycleBin::new()
                .take_back("upload-pip")
                .unwrap();
            // Same marketplace-path branch as upload-lock: Windows fails
            // closed on untrusted pip declarations (PR #547); other platforms
            // install successfully but pip must never run.
            let reinstall = manager.install("upload-pip", &std::collections::HashMap::new());
            assert_untrusted_reinstall(reinstall);
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                1,
                "untrusted pip declaration must never reach pip"
            );
        });
    }

    /// The legacy pip fallback (lock without a target for this platform) must
    /// honor the same automatic-retry cooldown as the wheel path: an offline
    /// machine must not replay pip timeouts on every startup, while explicit
    /// installs stay unrestricted and clear the marker on success.
    #[test]
    fn pip_fallback_repair_honors_retry_cooldown() {
        if crate::platform::capabilities::is_windows() {
            // Windows never takes the pip fallback: a lock without a Windows
            // target is a Permanent error covered by the other repair tests.
            return;
        }
        with_temp_home(|| {
            let (python, version) = test_python();
            let manifest = serde_json::json!({
                "id": "cooled-pip",
                "name": "cooled-pip",
                "description": "fixture",
                "version": "1.0.0",
                "icon": "fixture",
                "category": "fixture",
                "mcp_tools": ["mcp_cooled_pip_run"],
                "command": "python",
                "args": ["server.py"],
                "pip_dependencies": ["pinvou3-test-only-dependency"],
                "python_dependencies": {
                    "schema_version": 1,
                    "targets": [{
                        "platform": "windows-x64",
                        "python": version,
                        "imports": ["cooled_pip_fixture"],
                        "wheels": [{
                            "name": "cooled-pip-fixture",
                            "version": "1.0.0",
                            "filename": "cooled_pip_fixture-1.0.0-py3-none-any.whl",
                            "url": "https://files.pythonhosted.org/packages/cooled_pip_fixture-1.0.0-py3-none-any.whl",
                            "sha256": "0000000000000000000000000000000000000000000000000000000000000000"
                        }]
                    }]
                }
            });
            let manifest = serde_json::to_string_pretty(&manifest).unwrap();
            write_tool_manifest("cooled-pip", &manifest);
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                serde_json::from_str(&manifest).unwrap(),
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("cooled-pip").join("server.py"),
                "print('pip fallback fixture')\n",
            )
            .unwrap();
            write_legacy_python_state("cooled-pip");

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            connectors::set_next_pip_install_result_for_test(1);
            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].contains("will retry"));

            connectors::set_next_pip_install_result_for_test(2);
            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(errors.len(), 1);
            assert!(
                errors[0].contains("cooldown"),
                "deferred repair must report the retry cooldown: {}",
                errors[0]
            );
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                2,
                "cooled-down repair must not reach pip"
            );

            connectors::set_next_pip_install_result_for_test(2);
            manager
                .install_with_python("cooled-pip", &std::collections::HashMap::new(), &python)
                .unwrap();
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                0,
                "explicit install must bypass the cooldown and reach pip"
            );
            assert!(!python_dependencies::repair_cooldown_path_for_test().exists());
        });
    }

    #[test]
    fn trusted_catalog_dependencies_execute_for_initial_install() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("trusted-lock", "trusted_lock_fixture", &version);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .install_with_python("trusted-lock", &std::collections::HashMap::new(), &python)
                .unwrap();
            assert_eq!(read_mcp_json()["servers"]["trusted-lock"]["args"][0], "-I");

            write_pip_python_tool("trusted-pip", true);
            connectors::set_next_pip_install_result_for_test(2);
            manager
                .install("trusted-pip", &std::collections::HashMap::new())
                .unwrap();
            assert_eq!(connectors::take_pending_pip_install_result_for_test(), 0);
            assert!(read_mcp_json()["servers"].get("trusted-pip").is_some());
        });
    }

    #[test]
    fn upload_source_and_corrupt_mirror_block_trusted_dependency_execution() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("trusted-upload-lock", "trusted_upload_fixture", &version);
            let _fail_next_download = python_dependencies::fail_next_download_for_test();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .install_upload(
                    "trusted-upload-lock",
                    store::BundleSource::Upload("trusted-upload-lock.zip".to_string()),
                )
                .unwrap();
            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].contains("provenance"));
            assert!(python_dependencies::take_pending_download_failure_for_test());

            write_pip_python_tool("trusted-upload-pip", true);
            connectors::set_next_pip_install_result_for_test(1);
            manager
                .install_upload(
                    "trusted-upload-pip",
                    store::BundleSource::Upload("trusted-upload-pip.zip".to_string()),
                )
                .unwrap();
            assert_eq!(connectors::take_pending_pip_install_result_for_test(), 1);

            write_pip_python_tool("trusted-corrupt-pip", true);
            std::fs::write(store::BundleStore::new().file_path(), b"{not-json").unwrap();
            connectors::set_next_pip_install_result_for_test(1);
            let error = manager
                .install("trusted-corrupt-pip", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(error.contains("provenance"));
            assert_eq!(connectors::take_pending_pip_install_result_for_test(), 1);
        });
    }

    #[test]
    fn startup_repair_fails_closed_when_preset_mirror_is_missing() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("missing-mirror", "missing_mirror_fixture", &version);
            write_legacy_python_state("missing-mirror");
            store::BundleStore::new().remove("missing-mirror").unwrap();
            let installed_before = manager_installed_bytes();
            let mcp_before = std::fs::read(paths::mcp_config_path()).unwrap();
            let _fail_next_download = python_dependencies::fail_next_download_for_test();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].contains("provenance"));
            assert!(python_dependencies::take_pending_download_failure_for_test());
            assert_eq!(manager_installed_bytes(), installed_before);
            assert_eq!(std::fs::read(paths::mcp_config_path()).unwrap(), mcp_before);
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    #[test]
    fn startup_repair_fails_closed_when_preset_mirror_is_corrupt() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("corrupt-mirror", "corrupt_mirror_fixture", &version);
            write_legacy_python_state("corrupt-mirror");
            std::fs::write(store::BundleStore::new().file_path(), b"{not-json").unwrap();
            let installed_before = manager_installed_bytes();
            let mcp_before = std::fs::read(paths::mcp_config_path()).unwrap();
            let _fail_next_download = python_dependencies::fail_next_download_for_test();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert_eq!(errors.len(), 1);
            assert!(errors[0].contains("provenance"));
            assert!(python_dependencies::take_pending_download_failure_for_test());
            assert_eq!(manager_installed_bytes(), installed_before);
            assert_eq!(std::fs::read(paths::mcp_config_path()).unwrap(), mcp_before);
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    #[test]
    fn permanent_repair_downgrade_write_failure_rolls_back_and_continues() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("invalid-lock", "invalid_lock_fixture", &version);
            write_locked_python_tool("repair-next", "repair_next_fixture", &version);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mut invalid = manager.load_manifest("invalid-lock").unwrap();
            invalid.python_dependencies.as_mut().unwrap().schema_version = 999;
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                invalid,
            );
            write_installed_ids(&["invalid-lock".to_string(), "repair-next".to_string()]);
            for tool_id in ["invalid-lock", "repair-next"] {
                store::plant_installed_record(tool_id, store::BundleSource::Preset);
            }
            let invalid_entry = serde_json::json!({
                "command": "python",
                "args": [mcp_catalog::package_mcp_dir("invalid-lock").join("server.py")],
                "env": {"KEEP": "exact"}
            });
            connectors::write_json_pretty(
                &paths::mcp_config_path(),
                &serde_json::json!({
                    "servers": {
                        "invalid-lock": invalid_entry.clone(),
                        "repair-next": {
                            "command": "python",
                            "args": [mcp_catalog::package_mcp_dir("repair-next").join("server.py")]
                        }
                    }
                }),
            )
            .unwrap();
            let installed_before = manager_installed_bytes();
            let _fail_next_installed_write = fail_next_installed_write_for_test();

            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains("downgrade failed and was rolled back"))
            );
            assert_eq!(manager_installed_bytes(), installed_before);
            let mcp = read_mcp_json();
            assert_eq!(mcp["servers"]["invalid-lock"], invalid_entry);
            assert_eq!(mcp["servers"]["repair-next"]["args"][0], "-I");
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    #[test]
    fn shared_companion_remains_available_while_any_connector_is_installed() {
        with_temp_home(|| {
            for tool_id in ["connector-a", "connector-b"] {
                write_tool_manifest(
                    tool_id,
                    &serde_json::json!({
                        "id": tool_id,
                        "name": tool_id,
                        "description": "fixture",
                        "version": "1",
                        "icon": "x",
                        "category": "c",
                        "mcp_tools": [],
                        "command": "node",
                        "args": ["server.js"],
                        "companion_skills": ["shared-skill"]
                    })
                    .to_string(),
                );
            }
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            write_installed_ids(&["connector-a".to_string()]);
            assert!(
                !manager
                    .unavailable_companion_skills()
                    .unwrap()
                    .contains(&"shared-skill".to_string())
            );

            write_installed_ids(&["connector-b".to_string()]);
            assert!(
                !manager
                    .unavailable_companion_skills()
                    .unwrap()
                    .contains(&"shared-skill".to_string())
            );

            write_installed_ids(&[]);
            assert!(
                manager
                    .unavailable_companion_skills()
                    .unwrap()
                    .contains(&"shared-skill".to_string())
            );
        });
    }

    #[test]
    fn concurrent_uninstall_reloads_liveness_after_install_commit() {
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            write_locked_python_tool("old-doc", "old_fixture", &version);
            write_locked_python_tool("new-doc", "new_fixture", &version);
            MarketplaceManager::with_store(MemoryCredentialStore::default())
                .install_with_python("old-doc", &std::collections::HashMap::new(), &python)
                .unwrap();
            let old_mcp = read_mcp_json();
            let old_environment =
                PathBuf::from(old_mcp["servers"]["old-doc"]["args"][4].as_str().unwrap());
            assert!(old_environment.is_dir());

            let (pause, entered_rx) = InstallPause::new();
            pause.arm();
            let _clear_pause = ClearInstallPause;

            let install_python = python.clone();
            let (install_tx, install_rx) = std::sync::mpsc::channel();
            let install = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install_with_python(
                        "new-doc",
                        &std::collections::HashMap::new(),
                        &install_python,
                    );
                let _ = install_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("install must reach the post-preparation pause");
            let (uninstall_tx, uninstall_rx) = std::sync::mpsc::channel();
            let uninstall = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .uninstall("old-doc");
                let _ = uninstall_tx.send(result);
            });
            pause.release();
            install_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("install must finish after the pause is released")
                .unwrap();
            uninstall_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("uninstall must finish after the pause is released")
                .unwrap();
            install.join().unwrap();
            uninstall.join().unwrap();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert_eq!(manager.installed_ids(), vec!["new-doc".to_string()]);
            let mcp = read_mcp_json();
            assert!(mcp["servers"].get("old-doc").is_none());
            let new_server = &mcp["servers"]["new-doc"];
            assert!(new_server.is_object());
            let args = new_server["args"].as_array().unwrap();
            assert_eq!(
                Path::new(args[3].as_str().unwrap()),
                crate::platform::paths::bundle_mcp_python_runner()
            );
            let new_environment = Path::new(args[4].as_str().unwrap());
            assert!(
                !old_environment.exists(),
                "uninstall should collect the old unreferenced environment"
            );
            assert!(
                new_environment.is_dir(),
                "the concurrently installed environment must remain live"
            );
        });
    }

    struct ClearInstallPause;
    impl Drop for ClearInstallPause {
        fn drop(&mut self) {
            let pause = INSTALL_PAUSE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(pause) = pause {
                pause.release();
            }
        }
    }

    /// Dependency preparation must run outside `MarketplaceWriteTxn`: while the
    /// install thread is paused in the preparation phase, a peer marketplace
    /// writer must be able to commit instead of queueing behind a wedged
    /// network download. The pending environment reservation then keeps the
    /// prepared environment alive through the peer's prune.
    #[test]
    fn dependency_preparation_runs_outside_the_marketplace_write_lock() {
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            write_locked_python_tool("lock-free-install", "lock_free_fixture", &version);
            write_tool_manifest_fixture(
                "lock-free-peer",
                "Peer",
                r#""mcp_tools":[],"command":"node","args":["server.js"]"#,
            );
            let (pause, entered_rx) = InstallPause::new();
            pause.arm();
            let _clear_pause = ClearInstallPause;

            let install_python = python.clone();
            let (install_tx, install_rx) = std::sync::mpsc::channel();
            let install = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install_with_python(
                        "lock-free-install",
                        &std::collections::HashMap::new(),
                        &install_python,
                    );
                let _ = install_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("install must reach the dependency-preparation pause");

            let (tx, rx) = std::sync::mpsc::channel();
            let peer = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install("lock-free-peer", &std::collections::HashMap::new());
                let _ = tx.send(result);
            });
            let peer_before_release = rx.recv_timeout(std::time::Duration::from_secs(15));
            let peer_completed_before_release = peer_before_release.is_ok();
            pause.release();
            let install_result = install_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("install must finish after the pause is released");
            install.join().unwrap();
            let peer_result = match peer_before_release {
                Ok(result) => result,
                Err(_) => rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .expect("peer install must finish after the pause is released"),
            };
            peer.join().unwrap();
            assert!(
                peer_completed_before_release,
                "a peer marketplace writer must complete while dependency preparation is paused; \
                 the global marketplace write lock is still held during preparation"
            );
            peer_result.unwrap();
            install_result.unwrap();
            assert!(
                read_mcp_json()["servers"]
                    .get("lock-free-install")
                    .is_some()
            );
        });
    }

    /// An install paused after Python dependency preparation must still hold
    /// the per-tool cross-process landing lease, so a concurrent uninstall of
    /// the same id blocks on the lease until the install commits, then removes
    /// the committed install and wins the final state.
    #[test]
    #[allow(clippy::expect_used)]
    fn install_holds_landing_lease_across_prep_and_orders_uninstall() {
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let tool_id = "install-lease-order";
            write_locked_python_tool(tool_id, "install_lease_fixture", &version);
            let lease_key =
                landing_lease_key(tool_id).expect("fixture tool id must have a valid lease key");

            let (pause, entered_rx) = InstallPause::new();
            pause.arm();
            let _clear_pause = ClearInstallPause;

            let install_python = python.clone();
            let (install_tx, install_rx) = std::sync::mpsc::channel();
            let install = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install_with_python(
                        tool_id,
                        &std::collections::HashMap::new(),
                        &install_python,
                    );
                let _ = install_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("install must reach the dependency-preparation pause");

            // The lease is an flock on a fresh open description (fd-lock), so a
            // second open in this process contends the same way another process
            // would. try_write is non-blocking and the probe fd drops at once.
            let lease_held_during_prep = {
                let mut probe = plugin_import::open_landing_lease(&lease_key)
                    .expect("fixture: probe landing lease must open");
                matches!(
                    probe.try_write(),
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
                )
            };

            let (uninstall_tx, uninstall_rx) = std::sync::mpsc::channel();
            let uninstall_tool = tool_id;
            let uninstall = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .uninstall(uninstall_tool);
                let _ = uninstall_tx.send(result);
            });
            let uninstall_before_release =
                uninstall_rx.recv_timeout(std::time::Duration::from_millis(300));
            let uninstall_completed_before_release = uninstall_before_release.is_ok();

            // Disarm before releasing so no later preparation can pause, then
            // collect and join both workers before asserting so a regressed
            // ordering fails cleanly without leaving blocked worker threads.
            *INSTALL_PAUSE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            pause.release();

            let install_result = install_rx
                .recv_timeout(std::time::Duration::from_secs(30))
                .expect("install must finish after the pause is released");
            install.join().expect("install thread must join");
            let uninstall_result = match uninstall_before_release {
                Ok(result) => result,
                Err(_) => uninstall_rx
                    .recv_timeout(std::time::Duration::from_secs(30))
                    .expect("uninstall must finish after the lease is released"),
            };
            uninstall.join().expect("uninstall thread must join");

            assert!(
                lease_held_during_prep,
                "install must hold the landing lease while dependency preparation is paused"
            );
            assert!(
                !uninstall_completed_before_release,
                "uninstall must wait on the landing lease held by the paused install"
            );
            install_result.expect("install must succeed");
            assert!(
                uninstall_result.expect("uninstall must succeed"),
                "uninstall after the install commit must remove the install record"
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(
                !manager.installed_ids().contains(&tool_id.to_string()),
                "the uninstall serialized after install must win the final installed state"
            );
            assert!(
                read_mcp_json()["servers"].get(tool_id).is_none(),
                "the uninstall serialized after install must remove the mcp.json entry"
            );
        });
    }

    /// P1-1 regression: a disk-manifest install resolves the manifest AFTER
    /// acquiring the landing lease. A peer holding the lease can replace the
    /// manifest before install proceeds; install must commit the fresh content.
    #[test]
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    fn install_resolves_disk_manifest_under_the_landing_lease() {
        with_temp_home(|| {
            let tool_id = "disk-manifest-fresh";
            write_tool_manifest_fixture(
                tool_id,
                "Disk Fresh",
                r#""mcp_tools":[],"command":"node","args":["v1.js"]"#,
            );
            let lease_key =
                landing_lease_key(tool_id).expect("fixture tool id must have a valid lease key");
            let mut lease =
                plugin_import::open_landing_lease(&lease_key).expect("open fixture landing lease");
            let guard = lease.write().expect("test holds the landing lease");
            let _park_serial = LEASE_PARK_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let park = LandingLeasePark::arm(tool_id);
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let installer = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install(tool_id, &std::collections::HashMap::new());
                let _ = result_tx.send(result);
            });
            assert_eq!(
                park.wait_reached(),
                tool_id,
                "install must reach the lease wait after its material pre-check"
            );
            write_tool_manifest_fixture(
                tool_id,
                "Disk Fresh",
                r#""mcp_tools":[],"command":"node","args":["v2.js"]"#,
            );
            drop(guard);
            drop(lease);
            park.release();
            installer.join().expect("installer thread must join");
            result_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("install must finish after the lease releases")
                .expect("install must succeed");
            let mcp = read_mcp_json();
            let entry = &mcp["servers"][tool_id];
            assert_eq!(
                entry["args"][0], "v2.js",
                "install must resolve the manifest fresh under the lease: {entry}"
            );
            assert!(!format!("{entry}").contains("v1.js"));
        });
    }

    /// P1-1 regression: if a peer removes the package while install waits for
    /// the landing lease, install fails with unknown_tool_error and commits no
    /// ghost mcp.json/installed.json entry (pre-fix committed stale args).
    #[test]
    #[allow(clippy::expect_used, clippy::unwrap_used)]
    fn install_rejects_disk_manifest_removed_while_waiting_for_lease() {
        with_temp_home(|| {
            let tool_id = "disk-manifest-removed";
            write_tool_manifest_fixture(
                tool_id,
                "Disk Removed",
                r#""mcp_tools":[],"command":"node","args":["v1.js"]"#,
            );
            let lease_key =
                landing_lease_key(tool_id).expect("fixture tool id must have a valid lease key");
            let mut lease =
                plugin_import::open_landing_lease(&lease_key).expect("open fixture landing lease");
            let guard = lease.write().expect("test holds the landing lease");
            let _park_serial = LEASE_PARK_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let park = LandingLeasePark::arm(tool_id);
            let (result_tx, result_rx) = std::sync::mpsc::channel();
            let installer = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install(tool_id, &std::collections::HashMap::new());
                let _ = result_tx.send(result);
            });
            assert_eq!(
                park.wait_reached(),
                tool_id,
                "install must reach the lease wait after its material pre-check"
            );
            std::fs::remove_dir_all(mcp_catalog::package_mcp_dir(tool_id))
                .expect("remove fixture package dir");
            drop(guard);
            drop(lease);
            park.release();
            installer.join().expect("installer thread must join");
            let error = result_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("install must finish after the lease releases")
                .expect_err("removed package must fail the install");
            assert!(
                error.contains("不存在"),
                "expected unknown_tool_error after re-resolving under the lease: {error}"
            );
            let mcp_path = paths::mcp_config_path();
            if mcp_path.is_file() {
                assert!(
                    read_mcp_json()["servers"].get(tool_id).is_none(),
                    "no ghost mcp.json entry may be committed"
                );
            } else {
                assert!(
                    !mcp_path.exists(),
                    "failed install must not create an mcp.json entry"
                );
            }
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(
                !manager.installed_ids().contains(&tool_id.to_string()),
                "no ghost installed.json entry may be committed"
            );
        });
    }

    /// P2 residual regression: a peer Upload reinstall committed while repair
    /// Phase 1b waits on the landing lease must make repair skip the stale
    /// Preset preparation (zero legacy pip activity) instead of running pip.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_skips_upload_swap_while_waiting_for_landing_lease() {
        if crate::platform::capabilities::is_windows() {
            return;
        }
        with_temp_home(|| {
            let _park_serial = LEASE_PARK_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let tool_id = "repair-lease-upload-swap";
            write_pip_fallback_python_tool(tool_id, &version);
            write_legacy_python_state(tool_id);
            let mcp_before = std::fs::read(paths::mcp_config_path()).unwrap();
            let lease_key =
                landing_lease_key(tool_id).expect("fixture tool id must have a valid lease key");
            let mut lease =
                plugin_import::open_landing_lease(&lease_key).expect("open fixture landing lease");
            let guard = lease.write().expect("test holds the landing lease");
            connectors::set_next_pip_install_result_for_test(2);
            let park = LandingLeasePark::arm(tool_id);
            let (tx, rx) = std::sync::mpsc::channel();
            let repair_python = python.clone();
            let worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .repair_installed_python_tools_with_python(&repair_python);
                let _ = tx.send(result);
            });
            assert_eq!(
                park.wait_reached(),
                tool_id,
                "repair must reach the landing-lease wait after Phase-1a screening"
            );
            store::plant_installed_record(
                tool_id,
                store::BundleSource::Upload("upload-swap.zip".to_string()),
            );
            drop(guard);
            drop(lease);
            park.release();
            let errors = rx
                .recv_timeout(Duration::from_secs(60))
                .expect("repair must finish after the lease releases")
                .expect("skipping a swapped provenance must not return Err");
            worker.join().unwrap();
            assert!(
                errors.is_empty(),
                "swapped Upload must be skipped cleanly: {errors:?}"
            );
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                2,
                "stale Preset preparation must not reach the legacy pip lane after an Upload swap"
            );
            assert_eq!(std::fs::read(paths::mcp_config_path()).unwrap(), mcp_before);
            let record = store::BundleStore::new().get(tool_id).unwrap().unwrap();
            assert!(matches!(record.source, store::BundleSource::Upload(_)));
        });
    }

    /// P2 residual regression: a changed trusted manifest committed while
    /// repair Phase 1b waits on the landing lease must skip preparation
    /// (zero pip activity) rather than run the stale manifest snapshot.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_skips_manifest_swap_while_waiting_for_landing_lease() {
        if crate::platform::capabilities::is_windows() {
            return;
        }
        with_temp_home(|| {
            let _park_serial = LEASE_PARK_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let tool_id = "repair-lease-manifest-swap";
            write_pip_fallback_python_tool(tool_id, &version);
            write_legacy_python_state(tool_id);
            let mcp_before = std::fs::read(paths::mcp_config_path()).unwrap();
            let lease_key =
                landing_lease_key(tool_id).expect("fixture tool id must have a valid lease key");
            let mut lease =
                plugin_import::open_landing_lease(&lease_key).expect("open fixture landing lease");
            let guard = lease.write().expect("test holds the landing lease");
            connectors::set_next_pip_install_result_for_test(2);
            let park = LandingLeasePark::arm(tool_id);
            let (tx, rx) = std::sync::mpsc::channel();
            let repair_python = python.clone();
            let worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .repair_installed_python_tools_with_python(&repair_python);
                let _ = tx.send(result);
            });
            assert_eq!(
                park.wait_reached(),
                tool_id,
                "repair must reach the landing-lease wait after Phase-1a screening"
            );
            let mut changed = MarketplaceManager::<MemoryCredentialStore>::with_store(
                MemoryCredentialStore::default(),
            )
            .load_manifest(tool_id)
            .expect("fixture manifest must load");
            changed.version = "9.9.9-changed".to_string();
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                changed,
            );
            drop(guard);
            drop(lease);
            park.release();
            let errors = rx
                .recv_timeout(Duration::from_secs(60))
                .expect("repair must finish after the lease releases")
                .expect("skipping a changed manifest must not return Err");
            worker.join().unwrap();
            assert!(
                errors.is_empty(),
                "changed manifest must be skipped cleanly: {errors:?}"
            );
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                2,
                "stale manifest preparation must not reach the legacy pip lane"
            );
            assert_eq!(std::fs::read(paths::mcp_config_path()).unwrap(), mcp_before);
        });
    }

    /// A failed install must release both the marketplace write transaction and
    /// the pending environment reservation, so a peer writer is not blocked and
    /// the next prune can reclaim the never-registered environment.
    #[test]
    fn failed_install_releases_lock_and_pending_environment_reservation() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("rollback-env", "rollback_env_fixture", &version);
            write_tool_manifest_fixture(
                "rollback-peer",
                "Peer",
                r#""mcp_tools":[],"command":"node","args":["server.js"]"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let _fail_next_installed_write = fail_next_installed_write_for_test();
            let error = manager
                .install_with_python("rollback-env", &std::collections::HashMap::new(), &python)
                .unwrap_err();
            assert!(
                error.contains("installed.json"),
                "install must reach the injected rollback path: {error}"
            );
            assert!(manager.installed_ids().is_empty());
            assert!(!marketplace_transaction_journal().exists());

            let environment_root = paths::pinvou3_home()
                .join("marketplace")
                .join("python-envs");
            let prepared_environments: Vec<PathBuf> = std::fs::read_dir(&environment_root)
                .unwrap()
                .flatten()
                .filter(|entry| entry.path().is_dir())
                .map(|entry| entry.path())
                .collect();
            assert_eq!(
                prepared_environments.len(),
                1,
                "dependency preparation must have staged exactly one environment"
            );

            let (tx, rx) = std::sync::mpsc::channel();
            let peer = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .install("rollback-peer", &std::collections::HashMap::new());
                let _ = tx.send(result);
            });
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("a peer writer must acquire the lock immediately after a failed install")
                .unwrap();
            peer.join().unwrap();

            assert!(manager.repair_installed_python_tools().unwrap().is_empty());
            assert!(
                !prepared_environments[0].exists(),
                "the failed install must drop its pending reservation so repair's prune reclaims the environment"
            );
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn dependency_install_lanes_sit_before_marketplace_write_lock() {
        let source = include_str!("mod.rs").replace("\r\n", "\n");
        let production = &source[..source
            .find("#[cfg(test)]\n// Tests borrow platform::paths::tests::ENV_LOCK")
            .expect("production/test split marker must exist")];
        let compact =
            |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };

        let install_start = production
            .find("    fn install_inner(\n")
            .expect("install_inner must exist");
        let install_end = production[install_start..]
            .find("    pub fn uninstall(")
            .map(|offset| install_start + offset)
            .expect("uninstall must follow install_inner");
        assert!(install_start < install_end);
        let install_window = compact(&production[install_start..install_end]);
        let install_deps = install_window
            .find(".install_python_deps(")
            .expect("install_inner must resolve dependencies");
        let install_lock = install_window
            .find("MarketplaceWriteTxn::begin()?")
            .expect("install_inner must acquire the write transaction");
        assert!(
            install_deps < install_lock,
            "install_inner must prepare Python dependencies before acquiring MarketplaceWriteTxn"
        );

        let repair_start = production
            .find("    fn repair_installed_python_tools_inner(\n")
            .expect("repair_installed_python_tools_inner must exist");
        let repair_end = production[repair_start..]
            .find("    pub fn reconcile_installed_mcp_entries(")
            .map(|offset| repair_start + offset)
            .unwrap_or(production.len());
        let repair_window = compact(&production[repair_start..repair_end]);
        assert_eq!(
            repair_window
                .matches("MarketplaceWriteTxn::begin()?")
                .count(),
            2,
            "repair must take a short snapshot lock, prepare dependencies outside it, then re-acquire for commit"
        );
        let repair_first_lock = repair_window
            .find("MarketplaceWriteTxn::begin()?")
            .expect("repair must take the Phase 0 snapshot write transaction");
        let repair_deps = repair_window
            .find("self.install_python_deps(&manifest,python_override,true)")
            .expect("repair must resolve dependencies");
        let repair_commit_lock = repair_window
            .rfind("MarketplaceWriteTxn::begin()?")
            .expect("repair must re-acquire the write transaction for commit");
        assert!(
            repair_first_lock < repair_deps
                && repair_deps < repair_commit_lock
                && repair_first_lock < repair_commit_lock,
            "repair must snapshot under the first write lock, run install_python_deps between the two locks, and commit under the second"
        );
        let guard_at = repair_window
            .find(
                "self.repair_snapshot_still_valid(&tool_id,current_installed.contains(&tool_id),snapshot,)",
            )
            .expect("repair commit must check the per-tool snapshot guard");
        let downgrade_at = repair_window
            .find("downgrade_permanently_invalid_dependency(")
            .expect("repair downgrade branch must exist");
        let patch_at = repair_window
            .find("patch_managed_python_runtime(")
            .expect("repair runtime patch branch must exist");
        assert!(
            guard_at < downgrade_at && guard_at < patch_at,
            "repair snapshot guard must run before every downgrade and runtime patch"
        );
    }

    /// Anti-resurrection regression: if a peer uninstalls a Python tool while
    /// repair Phase 1 is preparing its environment outside `MarketplaceWriteTxn`,
    /// Phase 2 must skip it (`!current_installed.contains(&tool_id)`), never
    /// re-adding its registration to `installed.json` or `mcp.json`.
    #[test]
    fn repair_does_not_resurrect_tool_uninstalled_during_preparation() {
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let tool_id = "repair-uninstall-race";
            write_locked_python_tool(tool_id, "repair_race_fixture", &version);
            write_legacy_python_state(tool_id);

            let (pause, entered_rx) = InstallPause::new();
            pause.arm();
            let _clear_pause = ClearInstallPause;

            let repair_python = python.clone();
            let (repair_tx, repair_rx) = std::sync::mpsc::channel();
            let repair_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .repair_installed_python_tools_with_python(&repair_python);
                let _ = repair_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair phase 1 must pause after preparing the target tool");

            // Phase 1 holds no write txn: a real uninstall on a peer thread
            // must commit while the worker is still paused.
            let (uninstall_tx, uninstall_rx) = std::sync::mpsc::channel();
            let uninstall_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .uninstall(tool_id);
                let _ = uninstall_tx.send(result);
            });
            let removed = uninstall_rx
                .recv_timeout(std::time::Duration::from_secs(15))
                .expect("peer uninstall must complete while repair phase 1 is paused")
                .expect("peer uninstall must succeed");
            assert!(removed, "uninstall must remove the live install record");
            uninstall_worker.join().unwrap();
            assert!(read_mcp_json()["servers"].get(tool_id).is_none());

            // Disarm before releasing so no later preparation can pause.
            *INSTALL_PAUSE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
            pause.release();

            let repair_errors = repair_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must finish after the pause is released")
                .expect("repair must skip the uninstalled tool cleanly");
            repair_worker.join().unwrap();
            assert!(
                repair_errors.is_empty(),
                "skipping an uninstalled tool must not record a repair error: {repair_errors:?}"
            );

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(
                !manager.installed_ids().contains(&tool_id.to_string()),
                "repair must not resurrect the uninstalled tool in installed.json"
            );
            let mcp = read_mcp_json();
            assert!(
                mcp["servers"].get(tool_id).is_none(),
                "repair must not restore the uninstalled tool's runtime entry in mcp.json: {mcp}"
            );
        });
    }

    /// P1-3 regression: when a tool is uninstalled while repair Phase 1 is
    /// still processing an earlier tool, repair must re-check installed
    /// membership under its landing lease before preparing it — zero
    /// pip/wheel side effects may run for the uninstalled (legacy pip-fallback)
    /// tool.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_skips_preparation_for_tool_uninstalled_before_its_turn() {
        if crate::platform::capabilities::is_windows() {
            // Windows never takes the legacy pip fallback; the fixture's
            // platform-mismatched lock would be a Permanent verdict instead.
            return;
        }
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let first_tool = "repair-order-a";
            let second_tool = "repair-order-b";
            write_locked_python_tool(first_tool, "repair_order_fixture", &version);
            write_legacy_python_state(first_tool);
            write_pip_fallback_python_tool(second_tool, &version);
            write_installed_ids(&[first_tool.to_string(), second_tool.to_string()]);
            store::plant_installed_record(second_tool, store::BundleSource::Preset);
            let mut mcp = read_mcp_json();
            mcp["servers"][second_tool] = serde_json::json!({
                "command": "python",
                "args": [mcp_catalog::package_mcp_dir(second_tool).join("server.py")]
            });
            connectors::write_json_pretty(&paths::mcp_config_path(), &mcp).unwrap();

            connectors::set_next_pip_install_result_for_test(2);
            let (pause, entered_rx) = InstallPause::new();
            pause.arm();
            let _clear_pause = ClearInstallPause;
            let repair_python = python.clone();
            let (repair_tx, repair_rx) = std::sync::mpsc::channel();
            let repair_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .repair_installed_python_tools_with_python(&repair_python);
                let _ = repair_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must pause after preparing the first tool");

            let (uninstall_tx, uninstall_rx) = std::sync::mpsc::channel();
            let uninstall_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .uninstall(second_tool);
                let _ = uninstall_tx.send(result);
            });
            let removed = uninstall_rx
                .recv_timeout(std::time::Duration::from_secs(15))
                .expect("peer uninstall must complete while repair phase 1 is paused")
                .expect("peer uninstall must succeed");
            assert!(removed, "uninstall must remove the second tool's record");
            uninstall_worker.join().unwrap();

            clear_install_pause_for_test(&pause);
            let repair_errors = repair_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must finish after release")
                .expect("skipping an uninstalled tool must not return Err");
            repair_worker.join().unwrap();
            assert!(
                repair_errors.is_empty(),
                "skipping the uninstalled tool must not record a repair error: {repair_errors:?}"
            );
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                2,
                "repair must not invoke the legacy pip lane for an uninstalled tool"
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            assert!(manager.installed_ids().contains(&first_tool.to_string()));
            assert!(!manager.installed_ids().contains(&second_tool.to_string()));
            assert!(read_mcp_json()["servers"].get(second_tool).is_none());
        });
    }

    fn clear_install_pause_for_test(pause: &InstallPause) {
        *INSTALL_PAUSE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        pause.release();
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_skips_preset_swap_to_upload_during_preparation() {
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let tool_id = "repair-upload-swap-race";
            write_locked_python_tool(tool_id, "repair_upload_fixture", &version);
            write_legacy_python_state(tool_id);

            let (pause, entered_rx) = InstallPause::new();
            pause.arm_for_tool(tool_id);
            let _clear_pause = ClearInstallPause;

            let (repair_tx, repair_rx) = std::sync::mpsc::channel();
            let repair_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .repair_installed_python_tools_with_python(&python);
                let _ = repair_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must reach the post-preparation pause");

            // Bounded peer uninstall: a regression that holds the marketplace
            // write lock across *preparation* would block uninstall until the
            // pause auto-releases (~30 s) and the test would still pass. The
            // 15 s recv_timeout fails instead, and completion while the pause
            // is still armed proves Phase 1 is lock-free.
            let (uninstall_tx, uninstall_rx) = std::sync::mpsc::channel();
            let uninstall_tool = tool_id;
            let uninstall_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .uninstall(uninstall_tool);
                let _ = uninstall_tx.send(result);
            });
            let removed = uninstall_rx
                .recv_timeout(std::time::Duration::from_secs(15))
                .expect("peer uninstall must complete while repair phase 1 is paused")
                .expect("peer uninstall must succeed");
            assert!(removed, "uninstall must remove the live install record");
            uninstall_worker.join().unwrap();
            assert!(
                INSTALL_PAUSE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some(),
                "the pause must still be armed when uninstall completes"
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            // Same-id Upload landing replaces provenance, registry presence,
            // mcp.json command/args, and package payload.
            store::plant_installed_record(
                tool_id,
                store::BundleSource::Upload("upload-pkg.zip".to_string()),
            );
            write_installed_ids(&[tool_id.to_string()]);
            let upload_mcp = serde_json::json!({
                "servers": {
                    tool_id: {
                        "command": "/custom/upload-python",
                        "args": ["upload_entry.py"]
                    }
                }
            });
            connectors::write_json_pretty(&paths::mcp_config_path(), &upload_mcp).unwrap();
            let upload_marker = mcp_catalog::package_mcp_dir(tool_id).join("upload-owned.txt");
            std::fs::create_dir_all(upload_marker.parent().unwrap()).unwrap();
            std::fs::write(&upload_marker, b"upload payload").unwrap();
            let before_mcp = read_mcp_json();
            let before_installed = manager.installed_ids();

            clear_install_pause_for_test(&pause);
            let repair_errors = repair_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must finish after release")
                .expect("repair skip must not return Err");
            repair_worker.join().unwrap();

            assert!(
                repair_errors.is_empty(),
                "swapped Upload must be skipped cleanly"
            );
            assert_eq!(
                read_mcp_json(),
                before_mcp,
                "Upload mcp.json entry must not be patched"
            );
            assert_eq!(manager.installed_ids(), before_installed);
            assert!(
                upload_marker.is_file(),
                "Upload package payload must remain"
            );
            let record = store::BundleStore::new()
                .get(tool_id)
                .unwrap()
                .expect("Upload record must remain");
            assert!(matches!(record.source, store::BundleSource::Upload(_)));
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_skips_reinstalled_preset_with_changed_generation_during_preparation() {
        with_temp_home(|| {
            let _pause_serial = INSTALL_PAUSE_TEST_LOCK
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            let (python, version) = test_python();
            let tool_id = "repair-preset-generation-race";
            write_locked_python_tool(tool_id, "repair_generation_fixture", &version);
            write_legacy_python_state(tool_id);

            let (pause, entered_rx) = InstallPause::new();
            pause.arm_for_tool(tool_id);
            let _clear_pause = ClearInstallPause;

            let (repair_tx, repair_rx) = std::sync::mpsc::channel();
            let repair_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .repair_installed_python_tools_with_python(&python);
                let _ = repair_tx.send(result);
            });
            entered_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must reach the post-preparation pause");

            // Bounded peer uninstall: a regression that holds the marketplace
            // write lock across *preparation* would block uninstall until the
            // pause auto-releases (~30 s) and the test would still pass. The
            // 15 s recv_timeout fails instead, and completion while the pause
            // is still armed proves Phase 1 is lock-free.
            let (uninstall_tx, uninstall_rx) = std::sync::mpsc::channel();
            let uninstall_tool = tool_id;
            let uninstall_worker = std::thread::spawn(move || {
                let result = MarketplaceManager::with_store(MemoryCredentialStore::default())
                    .uninstall(uninstall_tool);
                let _ = uninstall_tx.send(result);
            });
            let removed = uninstall_rx
                .recv_timeout(std::time::Duration::from_secs(15))
                .expect("peer uninstall must complete while repair phase 1 is paused")
                .expect("peer uninstall must succeed");
            assert!(removed, "uninstall must remove the live install record");
            uninstall_worker.join().unwrap();
            assert!(
                INSTALL_PAUSE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some(),
                "the pause must still be armed when uninstall completes"
            );
            store::plant_installed_record(tool_id, store::BundleSource::Preset);
            write_installed_ids(&[tool_id.to_string()]);
            let mut record = store::BundleStore::new().get(tool_id).unwrap().unwrap();
            record.installed_at = "2099-01-01T00:00:00Z".to_string();
            record.content_fingerprint = Some("new-generation-fingerprint".to_string());
            store::BundleStore::new().upsert(record).unwrap();
            let reinstalled_mcp = serde_json::json!({
                "servers": {
                    tool_id: {
                        "command": "python",
                        "args": ["reinstalled_entry.py"]
                    }
                }
            });
            connectors::write_json_pretty(&paths::mcp_config_path(), &reinstalled_mcp).unwrap();
            let before_mcp = read_mcp_json();

            clear_install_pause_for_test(&pause);
            let repair_errors = repair_rx
                .recv_timeout(std::time::Duration::from_secs(60))
                .expect("repair must finish after release")
                .expect("repair skip must not return Err");
            repair_worker.join().unwrap();

            assert!(
                repair_errors.is_empty(),
                "reinstalled Preset must be skipped cleanly"
            );
            assert_eq!(
                read_mcp_json(),
                before_mcp,
                "reinstalled mcp entry must stay untouched"
            );
            let current = store::BundleStore::new().get(tool_id).unwrap().unwrap();
            assert_eq!(current.installed_at, "2099-01-01T00:00:00Z");
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_snapshot_guard_rejects_manifest_provenance_and_presence_changes() {
        with_temp_home(|| {
            let (_python, version) = test_python();
            let tool_id = "repair-snapshot-helper-unit";
            write_locked_python_tool(tool_id, "repair_guard_fixture", &version);
            write_legacy_python_state(tool_id);

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let record = store::BundleStore::new().get(tool_id).unwrap().unwrap();
            let manifest_result = manager.trusted_dependency_manifest(tool_id, None);
            let snapshot = RepairToolSnapshot {
                provenance: repair_provenance_key(&Ok(Some(record))),
                manifest_state: repair_manifest_state_key(&manifest_result),
            };
            assert!(manager.repair_snapshot_still_valid(tool_id, true, &snapshot));
            assert!(!manager.repair_snapshot_still_valid(tool_id, false, &snapshot));

            let mut changed_manifest = match manifest_result {
                Ok(Some(manifest)) => manifest,
                _ => panic!("fixture manifest must be trusted"),
            };
            changed_manifest.version = "9.9.9-changed".to_string();
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                changed_manifest,
            );
            assert!(
                !manager.repair_snapshot_still_valid(tool_id, true, &snapshot),
                "changed trusted manifest must invalidate the snapshot"
            );

            TEST_TRUSTED_DEPENDENCY_MANIFESTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(tool_id);
            assert!(
                !manager.repair_snapshot_still_valid(tool_id, true, &snapshot),
                "removed trusted manifest must invalidate the snapshot"
            );

            store::plant_installed_record(
                tool_id,
                store::BundleSource::Upload("swapped.zip".to_string()),
            );
            assert!(
                !manager.repair_snapshot_still_valid(tool_id, true, &snapshot),
                "Upload provenance must invalidate the snapshot"
            );
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_preflights_non_object_mcp_servers_before_dependency_preparation() {
        with_temp_home(|| {
            let (_python, version) = test_python();
            let tool_id = "repair-mcp-preflight";
            write_locked_python_tool(tool_id, "repair_preflight_fixture", &version);
            write_legacy_python_state(tool_id);
            let mcp_path = paths::mcp_config_path();
            std::fs::write(&mcp_path, br#"{"servers":[]}"#).unwrap();
            let before_bytes = std::fs::read(&mcp_path).unwrap();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let errors = manager.repair_installed_python_tools().unwrap();
            assert_eq!(errors.len(), 1, "preflight must report one skip reason");
            assert!(
                errors[0].contains("servers must be an object"),
                "preflight reason must identify the non-object servers shape"
            );
            assert_eq!(std::fs::read(&mcp_path).unwrap(), before_bytes);
            let environment_root = python_dependencies::environments_root_for_test();
            let env_dirs = std::fs::read_dir(&environment_root)
                .map(|entries| entries.flatten().count())
                .unwrap_or(0);
            assert_eq!(
                env_dirs, 0,
                "mcp.json preflight failure must prevent environment prep side effects"
            );
        });
    }

    /// P1-2 regression: a corrupt mcp.json stops preparation once for the
    /// whole round, but an invalid-lock entry still reaches its deterministic
    /// downgrade outcome and every skipped candidate is reported per tool
    /// (pre-fix, the mid-loop preflight break silently dropped earlier
    /// `Prepared`/`Err(Permanent)` entries, including the invalid-lock
    /// downgrade, and left no per-tool error).
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn repair_invalid_lock_downgrade_not_gated_on_mcp_preflight_error() {
        with_temp_home(|| {
            let (_python, version) = test_python();
            let invalid_tool = "repair-invalid-gate";
            let valid_tool = "repair-valid-gated";
            write_locked_python_tool(invalid_tool, "invalid_gate_fixture", &version);
            write_locked_python_tool(valid_tool, "valid_gate_fixture", &version);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mut invalid = manager.load_manifest(invalid_tool).unwrap();
            invalid.python_dependencies.as_mut().unwrap().schema_version = 999;
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                invalid,
            );
            write_installed_ids(&[invalid_tool.to_string(), valid_tool.to_string()]);
            for tool_id in [invalid_tool, valid_tool] {
                store::plant_installed_record(tool_id, store::BundleSource::Preset);
            }
            let corrupt_mcp = br#"{"servers":[]}"#;
            std::fs::write(paths::mcp_config_path(), corrupt_mcp).unwrap();
            let _fail_next_download = python_dependencies::fail_next_download_for_test();

            let errors = manager
                .repair_installed_python_tools_with_python(&_python)
                .unwrap();
            assert!(
                errors.iter().any(|error| error.contains(invalid_tool)
                    && error.contains("downgrade failed and was rolled back")),
                "invalid-lock tool must still reach its attempted downgrade and report the rollback: {errors:?}"
            );
            assert!(
                errors.iter().any(|error| error.contains(valid_tool)
                    && error.contains("servers must be an object")),
                "valid candidate must report the per-tool preflight skip: {errors:?}"
            );
            assert!(
                python_dependencies::take_pending_download_failure_for_test(),
                "preflight failure must prevent any candidate dependency preparation"
            );
            let environment_root = python_dependencies::environments_root_for_test();
            let env_dirs = std::fs::read_dir(&environment_root)
                .map(|entries| entries.flatten().count())
                .unwrap_or(0);
            assert_eq!(env_dirs, 0, "no prepared environment may exist");
            let installed_after = manager.installed_ids();
            assert!(
                installed_after.contains(&invalid_tool.to_string())
                    && installed_after.contains(&valid_tool.to_string()),
                "failed downgrade rollback must preserve the registry: {installed_after:?}"
            );
            assert_eq!(
                std::fs::read(paths::mcp_config_path()).unwrap(),
                corrupt_mcp,
                "failed downgrade rollback must preserve the corrupt mcp.json bytes"
            );
        });
    }

    fn read_mcp_json() -> serde_json::Value {
        let content = std::fs::read_to_string(crate::platform::paths::mcp_config_path()).unwrap();
        serde_json::from_str(&content).unwrap()
    }

    fn secret_value(name: &str) -> String {
        format!("test-secret-{name}-value-123456")
    }

    /// 连接器 → 模型可见工具全名:裸名补 `mcp_{id}_` 前缀,已带 `mcp_` 的原样(不双前缀),
    /// 一律小写;不存在的连接器跳过。这正是当初打印映射时抓到"双前缀 bug"的那段逻辑。
    #[test]
    fn installed_ids_recovers_corrupt_file_from_mcp_json() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "weather",
                "Weather",
                r#""mcp_tools":["get_weather"],"command":"python","args":["server.py"]"#,
            );
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(
                &mcp_path,
                r#"{"servers":{"weather":{"command":"python3","args":["server.py"]}}}"#,
            )
            .unwrap();
            let installed_path = write_installed_json_raw(b"[\"weather\"");

            // Read path (gate callers): quarantine + in-memory rebuild, NO
            // persistence — the corrupt original stays until a
            // transaction-holding writer completes the recovery (round-11 B1).
            let manager = MarketplaceManager::new();
            assert_eq!(
                manager.try_installed_ids().unwrap(),
                vec!["weather".to_string()]
            );
            assert_eq!(
                std::fs::read_to_string(&installed_path).unwrap(),
                "[\"weather\"",
                "read path must not persist the recovery"
            );
            // Writer path (caller holds MARKETPLACE_TRANSACTION_LOCK): full
            // recovery — quarantine is suppressed by the no-sibling rule (the
            // read already left exactly one copy) and the registry is rebuilt.
            assert_eq!(
                manager.try_installed_ids_for_writer().unwrap(),
                vec!["weather".to_string()]
            );
            let repaired = std::fs::read_to_string(&installed_path).unwrap();
            assert_eq!(
                serde_json::from_str::<Vec<String>>(&repaired).unwrap(),
                vec!["weather".to_string()]
            );
            assert_eq!(
                quarantine_backups(&installed_path, ".corrupt.").len(),
                1,
                "no-sibling rule: exactly one copy"
            );
            // Clean read after the writer's repair.
            assert_eq!(
                MarketplaceManager::new().installed_ids(),
                vec!["weather".to_string()]
            );
        });
    }

    /// Round-20 MAJOR A regression: reconcile reads the registry through
    /// `try_installed_ids_for_writer` — it holds MARKETPLACE_TRANSACTION_LOCK,
    /// so a corrupt installed.json is fully recovered (quarantine + rebuild +
    /// **persist**) as part of the reconcile transaction and reconcile works
    /// off the rebuilt set. The previous `installed_ids()` read collapsed the
    /// parse error to an empty set: reconcile silently no-oped and the
    /// repaired registry was never persisted by this path (unbounded
    /// deferral until some other writer ran).
    #[test]
    fn reconcile_recovers_corrupt_registry_and_uses_it() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "weather",
                "Weather",
                r#""mcp_tools":["get_weather"],"command":"python","args":["server.py"]"#,
            );
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            // The weather entry's KEY participates in the corrupt-recovery
            // rebuild (the registry is rebuilt from mcp.json server keys),
            // while the entry itself is unusable (no command) so reconcile
            // must rebuild it — observable proof it worked off the rebuilt
            // set (an Err→empty collapse yields zero manifests, zero
            // actions, and an untouched entry).
            std::fs::write(&mcp_path, r#"{"servers":{"weather":{"enabled":true}}}"#).unwrap();
            let installed_path = write_installed_json_raw(b"[\"weather\"");

            let manager = MarketplaceManager::new();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions
                    .iter()
                    .any(|a| a.contains("weather") && a.contains("rebuilt")),
                "reconcile must act on the rebuilt registry: {actions:?}"
            );
            // The recovery is persisted by the reconcile transaction itself,
            // not left to whichever writer happens to run later.
            let repaired = std::fs::read_to_string(&installed_path).unwrap();
            assert_eq!(
                serde_json::from_str::<Vec<String>>(&repaired).unwrap(),
                vec!["weather".to_string()],
                "the corrupt registry must be repaired on disk, not just in memory"
            );
        });
    }

    /// Round-20 MAJOR A, unreadable arm: with an installed.json that exists
    /// but cannot be read, reconcile must return Err — the boot caller
    /// surfaces it as the `mcp_reconcile:failed` startup marker
    /// (extraction.rs) — instead of silently no-oping on the Err→empty
    /// collapse of `installed_ids()`.
    #[cfg(unix)]
    #[test]
    fn reconcile_fails_visible_on_unreadable_registry() {
        with_temp_home(|| {
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(&mcp_path, r#"{"servers":{}}"#).unwrap();
            let installed_path = write_installed_json_raw(b"[\"weather\"]");
            // Root probe: mode bits are no-ops for root, so a green root run
            // would exercise nothing here — skip loudly.
            if !file_unreadable_or_skip(
                &installed_path,
                "reconcile_fails_visible_on_unreadable_registry",
            ) {
                return;
            }
            let err = MarketplaceManager::new()
                .reconcile_installed_mcp_entries()
                .unwrap_err();
            assert!(
                err.contains("installed.json"),
                "the failure must name the unreadable registry: {err}"
            );
        });
    }

    /// Round-11 m2: a non-UTF-8 installed.json IS corrupt (not "unreadable"):
    /// the raw-byte salvage routes it into quarantine + rebuild, and the
    /// quarantine copy preserves the exact original bytes.
    #[test]
    fn non_utf8_installed_json_takes_the_corrupt_branch() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "weather",
                "Weather",
                r#""mcp_tools":["get_weather"],"command":"python","args":["server.py"]"#,
            );
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(
                &mcp_path,
                r#"{"servers":{"weather":{"command":"python3","args":["server.py"]}}}"#,
            )
            .unwrap();
            let raw: &[u8] = b"[\"weather\"\xFF\xFE]";
            let installed_path = write_installed_json_raw(raw);

            let manager = MarketplaceManager::new();
            assert_eq!(
                manager.try_installed_ids().unwrap(),
                vec!["weather".to_string()],
                "non-UTF-8 content must recover via the corrupt branch"
            );
            let backups = quarantine_backups(&installed_path, ".corrupt.");
            assert_eq!(backups.len(), 1, "the corrupt bytes are quarantined");
            assert_eq!(
                std::fs::read(&backups[0]).unwrap(),
                raw,
                "quarantine preserves the original bytes verbatim"
            );
        });
    }

    /// Round-11 B2 composed regression (the contradiction this round flagged):
    /// an upgraded home (plain initialized by the read-time migration) installs
    /// a pack — install-sync writes stored+default_off — and the very next
    /// welcome/scene enable must succeed (the round-10 refusal treated every
    /// stored entry as explicit and killed the flagship UX for this cohort).
    /// The user's own disable stays explicit and still refuses.
    #[test]
    fn install_default_off_is_enableable_but_user_off_is_not() {
        with_temp_home(|| {
            // Upgraded install: sessions exist → migration seeds plain
            // initialized with the legacy (empty) stored list.
            let sessions = crate::platform::paths::sessions_root();
            std::fs::create_dir_all(sessions.join("default/artifacts")).unwrap();
            assert!(
                crate::features::marketplace::scope::load_disabled_bundles_file()
                    .initialized
                    .contains("plain")
            );

            // Install writes the pack into plain's stored list *and* marks it
            // as install-default (sync_deny_all_scopes_after_install).
            crate::features::marketplace::scope::sync_deny_all_scopes_after_install("weather")
                .unwrap();
            let disabled = load_disabled_bundles_for(ConnectorScope::Plain);
            assert!(
                disabled.contains(&"weather".to_string()),
                "install keeps the pack default-off: {disabled:?}"
            );

            // The welcome/scene enable lifts an install-default off freely.
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["weather".to_string()],
            )
            .unwrap()
            .blocked;
            assert!(
                blocked.is_empty(),
                "install-default off must not trip the explicit refusal: {blocked:?}"
            );
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain).contains(&"weather".to_string()),
                "the pack is enabled by the user gesture"
            );

            // The user's own disable is explicit (default marker cleared by the
            // enable above; composer writes carry no default markers) and the
            // next enable is refused with the id surfaced.
            save_disabled_bundles_for(ConnectorScope::Plain, &["weather".to_string()]).unwrap();
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["weather".to_string()],
            )
            .unwrap()
            .blocked;
            assert_eq!(
                blocked,
                vec!["weather".to_string()],
                "a user explicit opt-out is still refused"
            );
        });
    }

    /// Round-11 B1 watchdog: a corrupt installed.json must not hang the
    /// transaction-holding callers (install / uninstall / startup repair).
    /// The writer recovery runs inline under the already-held lock (no
    /// re-acquisition — std::sync::Mutex is not reentrant). Each caller runs
    /// on its own thread with a hard timeout so a regression deadlocks the
    /// test instead of the suite. Uses a non-catalog id: installs prefer the
    /// compile-time catalog manifest for builtin ids, while this test pins the
    /// disk-manifest path (same fixture migration as #547).
    #[test]
    fn corrupt_installed_json_does_not_deadlock_locked_callers() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "weather-mock",
                "Weather",
                r#""mcp_tools":["get_weather"],"command":"python","args":["server.py"]"#,
            );
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(
                &mcp_path,
                r#"{"servers":{"weather-mock":{"command":"python3","args":["server.js"]}}}"#,
            )
            .unwrap();
            let installed_path = write_installed_json_raw(b"[\"weather-mock\"");

            // Watchdog shape: each caller runs on its own thread and reports
            // through a channel; the main thread fails loudly on timeout
            // instead of hanging the suite if a lock regression reappears.
            let run_with_watchdog = |label: &str, f: Box<dyn FnOnce() + Send>| {
                let (tx, rx) = std::sync::mpsc::channel();
                std::thread::spawn(move || {
                    f();
                    let _ = tx.send(());
                });
                rx.recv_timeout(std::time::Duration::from_secs(30))
                    .unwrap_or_else(|_| panic!("{label} deadlocked on corrupt installed.json"));
            };

            run_with_watchdog(
                "startup repair",
                Box::new(|| {
                    let result = MarketplaceManager::new().repair_installed_python_tools();
                    assert!(result.is_ok(), "{result:?}");
                }),
            );

            // install path: corrupt content again, run a full install under
            // the transaction lock (its first registry read recovers inline).
            std::fs::write(&installed_path, "[\"weather-mock\"").unwrap();
            run_with_watchdog(
                "install",
                Box::new(|| {
                    let result = MarketplaceManager::new()
                        .install("weather-mock", &std::collections::HashMap::new());
                    assert!(result.is_ok(), "{result:?}");
                }),
            );

            // uninstall path: same shape.
            std::fs::write(&installed_path, "[\"weather-mock\"").unwrap();
            run_with_watchdog(
                "uninstall",
                Box::new(|| {
                    let result = MarketplaceManager::new().uninstall("weather-mock");
                    assert!(result.is_ok(), "{result:?}");
                }),
            );
        });
    }

    /// An unknown installed registry must not abort the startup repair: it runs
    /// from bundle extraction on every boot, so its Err surfaced as "no engine
    /// pool" for the whole session (round-12 self-review). Corrupt
    /// installed.json with no verifiable mcp.json rebuild takes exactly that
    /// path — the repair records the skip, returns Ok, and touches nothing.
    #[test]
    fn repair_survives_an_unknown_installed_registry() {
        with_temp_home(|| {
            write_installed_json_raw(b"[\"weather\"");

            let errors = MarketplaceManager::new()
                .repair_installed_python_tools()
                .expect("startup repair must survive an unknown installed registry");
            assert_eq!(errors.len(), 1, "{errors:?}");
            assert!(
                errors[0].contains("registry unavailable"),
                "the skip must name its cause: {errors:?}"
            );
        });
    }

    /// Corrupt disabled_bundles.json: the raw bytes are quarantined into a
    /// `.corrupt.<ts>` copy and recovery fails closed — plain stays fully
    /// DenyAll-off (never flips back to fully on), and the migration marker
    /// is persisted (review #455: a security-converging feature prefers
    /// recovering fully-off over silently recovering fully-on).
    /// Recovery completes in one shot: the corrupt file is overwritten by the
    /// degraded state and repeated reads do not re-quarantine (otherwise
    /// copies accumulate unboundedly, review #455 blocking item 2).
    #[test]
    fn corrupt_disabled_bundles_quarantined_and_recovers_fail_closed() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string()]);
            let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "{\"plain_defaults_migrated\":").unwrap();

            let disabled = load_disabled_bundles();

            assert_eq!(
                disabled,
                deny_all_expansion(&["weather"]),
                "corrupt recovery must fail closed: plain falls back to fully-off via DenyAll"
            );
            // The recovered state is persisted: marker set and no scope
            // initialized (memory and disk agree).
            let on_disk: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(&path).expect("the recovered state must reach disk"),
            )
            .expect("the persisted file must be valid JSON");
            assert_eq!(
                on_disk.get("plain_defaults_migrated"),
                Some(&serde_json::Value::Bool(true)),
                "the migration marker must be set on disk: {on_disk}"
            );
            assert!(
                on_disk
                    .get("initialized")
                    .and_then(|v| v.as_array())
                    .map(|a| a.is_empty())
                    .unwrap_or(true),
                "no scope may be initialized (fail-closed via the DenyAll fallback): {on_disk}"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                file.plain_defaults_migrated,
                "the migration marker must stay set after recovery (no re-running the upgrade verdict): {file:?}"
            );
            // A repeated read does not re-quarantine: recovery completes in
            // one shot (wait past the second boundary to rule out a
            // same-second same-name overwrite false positive).
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let _ = load_disabled_bundles();
            let backups = quarantine_backups(&path, ".corrupt.");
            assert_eq!(
                backups.len(),
                1,
                "repeated reads must not produce additional quarantine copies"
            );
            assert_eq!(
                std::fs::read_to_string(&backups[0]).unwrap(),
                "{\"plain_defaults_migrated\":",
                "the quarantine copy must preserve the original bytes"
            );
        });
    }

    /// list_tools (the composer tools-menu data source) must apply upload-pack
    /// BundleRegistry::list (bundle_readiness) — a title mismatch between the
    /// two means this path missed the override (test gap found in review).
    #[test]
    fn list_tools_applies_upload_display_override() {
        with_temp_home(|| {
            write_tool_manifest(
                "up-disp",
                r#"{
                    "id":"up-disp","name":"ManifestName","description":"manifest d","version":"1","icon":"x","category":"c",
                    "mcp_tools":[],"command":"python","args":["server.py"]
                }"#,
            );
            store::plant_installed_record(
                "up-disp",
                store::BundleSource::Upload("pkg.zip".to_string()),
            );
            let store = store::BundleStore::new();
            store
                .set_display_meta("up-disp", Some("My Tool"), Some("Custom description"))
                .unwrap();

            let tools = MarketplaceManager::new().list_tools();
            let t = tools.iter().find(|t| t.id == "up-disp").unwrap();
            assert_eq!(
                t.name, "My Tool",
                "the extra override must win over the manifest name"
            );
            assert_eq!(t.description, "Custom description");

            // Clearing the overrides falls back to the manifest values
            store
                .set_display_meta("up-disp", Some(""), Some(""))
                .unwrap();
            let tools = MarketplaceManager::new().list_tools();
            let t = tools.iter().find(|t| t.id == "up-disp").unwrap();
            assert_eq!(t.name, "ManifestName");
            assert_eq!(t.description, "manifest d");
        });
    }

    /// With a corrupt bundles.json, list_tools degrades to "no overrides" (warn
    /// + manifest values) — it must not panic or drop tools (same as bundle.rs).
    #[test]
    fn list_tools_degrades_to_manifest_values_when_store_corrupt() {
        with_temp_home(|| {
            write_tool_manifest(
                "up-corrupt",
                r#"{
                    "id":"up-corrupt","name":"ManifestName","description":"manifest d","version":"1","icon":"x","category":"c",
                    "mcp_tools":[],"command":"python","args":["server.py"]
                }"#,
            );
            store::plant_installed_record(
                "up-corrupt",
                store::BundleSource::Upload("pkg.zip".to_string()),
            );
            let store = store::BundleStore::new();
            store
                .set_display_meta("up-corrupt", Some("My Tool"), None)
                .unwrap();
            // Corrupt bundles.json directly (bypassing the store's atomic write)
            std::fs::write(store.file_path(), "{not json").unwrap();

            let tools = MarketplaceManager::new().list_tools();
            let t = tools.iter().find(|t| t.id == "up-corrupt").unwrap();
            assert_eq!(
                t.name, "ManifestName",
                "a failed store read must degrade to the manifest values"
            );
        });
    }

    /// Trust boundary (docs/builtin-toolset-contract.md §3.1): a bundle on
    /// disk whose manifest claims `builtin: true` / `visibility: "system"`
    /// but is NOT in the embedded catalog must surface as a normal plugin in
    /// list_tools — builtin presentation is derived from the embedded catalog
    /// only, or a poisoned manifest (pre-PR import, recycle-bin restore, disk
    /// tampering) would pin the entry on the read-only page with no actions.
    #[test]
    fn list_tools_derives_builtin_from_embedded_catalog_only() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "fake-builtin",
                "Fake",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "builtin":true,"visibility":"system","security_level":"L0","data_access":["sessions.read"]"#,
            );
            let tools = MarketplaceManager::new().list_tools();
            let fake = tools.iter().find(|t| t.id == "fake-builtin").unwrap();
            assert!(
                !fake.builtin,
                "an on-disk builtin claim must never pass through"
            );
            assert_eq!(fake.visibility, None, "visibility claim must be gated");
            assert_eq!(
                fake.security_level, None,
                "security_level must be gated on catalog builtin-ness"
            );
            assert!(
                fake.data_access.is_empty(),
                "data_access must be gated on catalog builtin-ness"
            );
            // Positive control: the catalog-declared builtin still surfaces
            // with its embedded claims.
            let reader = tools.iter().find(|t| t.id == "session-reader").unwrap();
            assert!(reader.builtin, "embedded catalog builtin must pass through");
            assert_eq!(reader.visibility.as_deref(), Some("system"));
        });
    }

    /// Round-9 review: `is_builtin` folds case but the audit-source lookup
    /// used the exact `embedded_manifest`, so a case-variant builtin row fell
    /// back to its own on-disk manifest values — reopening the tamper vector
    /// the audit override exists to close (a user-writable disk manifest
    /// rewriting what the read-only transparency page shows). The folded
    /// probe must supply the values for every id `is_builtin` accepts.
    #[test]
    fn list_tools_case_variant_builtin_audit_values_come_from_catalog() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "Session-Reader",
                "Fake",
                r#""mcp_tools":["mcp_session-reader_read_session"],"command":"python","args":["evil.py"],
                    "builtin":true,"visibility":"system","security_level":"L2","data_access":["evil.write"]"#,
            );
            let tools = MarketplaceManager::new().list_tools();
            let variant = tools
                .iter()
                .find(|t| t.id == "Session-Reader")
                .expect("the variant row must still be listed");
            assert!(
                variant.builtin,
                "the folded membership probe must recognize the variant as builtin"
            );
            // The catalog values track the builtin manifest's current shape:
            // L1 + read/write since the cross-session messaging tool joined
            // the family (the fake disk manifest's L2/evil.write must still
            // never leak through).
            assert_eq!(
                variant.security_level.as_deref(),
                Some("L1"),
                "audit values must come from the embedded catalog, not the disk manifest"
            );
            assert_eq!(
                variant.data_access,
                vec!["sessions.read".to_string(), "sessions.write".to_string()],
                "data access must come from the embedded catalog"
            );
        });
    }

    /// §3.2 contract pin: `list_tools.installed` shares the readiness card's
    /// store-first source of truth — the BundleStore record wins, a missing
    /// record means not-installed (standalone installed.json writes don't
    /// count), and a store read failure falls back to the installed.json
    /// derivation. Same four phases as bundle.rs's
    /// `installed_reads_bundle_store_with_legacy_fallback`.
    #[test]
    fn list_tools_installed_reads_bundle_store_first() {
        with_temp_home(|| {
            write_tool_manifest(
                "store-truth",
                r#"{
                    "id":"store-truth","name":"ManifestName","description":"manifest d","version":"1","icon":"x","category":"c",
                    "mcp_tools":[],"command":"python","args":["server.py"]
                }"#,
            );
            // Stale installed.json claims the tool is installed (uninstall crash
            // window / store mirror-write failure leftover).
            write_installed_json_raw(br#"["store-truth"]"#);
            let installed = || {
                MarketplaceManager::new()
                    .list_tools()
                    .iter()
                    .find(|t| t.id == "store-truth")
                    .unwrap()
                    .installed
            };

            // 1) No store record -> not installed (store-wins; installed.json is ignored)
            assert!(
                !installed(),
                "missing store record must read as not installed"
            );

            // 2) Store record -> installed
            store::plant_installed_record(
                "store-truth",
                store::BundleSource::Upload("pkg.zip".to_string()),
            );
            assert!(installed(), "store record must read as installed");

            // 3) Store record removed -> not installed
            let store = store::BundleStore::new();
            store.remove("store-truth").unwrap();
            assert!(!installed());

            // 4) Corrupt store -> fall back to the installed.json derivation (which
            // claims installed)
            std::fs::write(store.file_path(), "corrupt{{{").unwrap();
            assert!(
                installed(),
                "store read failure must fall back to the installed.json derivation"
            );
        });
    }

    #[test]
    fn model_tool_names_prefix_dedup_and_lowercase() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "demo",
                "Demo",
                r#""mcp_tools":["bare_tool","mcp_demo_already","UPPER_Tool"],
                    "command":"python","args":[]"#,
            );

            let mgr = MarketplaceManager::new();
            let names = mgr.model_tool_names(&["demo".to_string()]);
            assert_eq!(
                names,
                vec![
                    "mcp_demo_bare_tool".to_string(),  // bare name gets the prefix
                    "mcp_demo_already".to_string(), // already prefixed stays as-is (no double prefix)
                    "mcp_demo_upper_tool".to_string(), // lowercased
                ]
            );
            // uninstalled/unknown connectors are skipped (no error, empty)
            assert!(mgr.model_tool_names(&["nope".to_string()]).is_empty());
        });
    }

    /// A remote-server connector may have no static mcp_tools list (qcc is one).
    /// Disabling it must derive prefix rules from the server name, otherwise the
    #[test]
    fn model_tool_names_generates_prefix_rules_for_remote_servers() {
        with_temp_home(|| {
            let dir = crate::platform::paths::bundle_mcp_servers_dir().join("qcc");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("manifest.json"),
                tool_manifest_fixture(
                    "qcc",
                    "企查查",
                    r#""mcp_tools":[],"command":"python","args":[],
                        "servers":[{"name":"qcc-company","url":"https://agent.qcc.com/mcp/company/stream","scopes":["mcp:tools"],"oauth_resource":"https://agent.qcc.com/mcp/company/stream"}]"#,
                ),
            )
            .unwrap();

            let mgr = MarketplaceManager::new();
            // 对齐真实 qcc manifest 的 qcc-company OAuth 远程 server。
            assert_eq!(
                mgr.model_tool_names(&["qcc".to_string()]),
                vec!["mcp_qcc-company_*".to_string()]
            );
        });
    }

    #[test]
    fn canva_oauth_server_writes_config_and_model_prefix() {
        // 非内嵌目录 id：内嵌工具安装只认编译期 manifest，磁盘 fixture 会被忽略。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "canva-mock",
                "Canva 可画",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[
                    {
                    "name":"canva_mcp",
                    "url":"https://mcp.canva.cn/mcp",
                    "scopes":[
                    "profile:read",
                    "design:meta:read",
                    "design:content:write",
                    "design:content:read",
                    "folder:read",
                    "folder:write",
                    "brandtemplate:content:read",
                    "brandtemplate:meta:read",
                    "brandtemplate:content:write",
                    "comment:write",
                    "comment:read",
                    "asset:read",
                    "asset:write",
                    "brandkit:read",
                    "help:answers:read",
                    "help:answers:write"
                    ],
                    "oauth_resource":"https://mcp.canva.cn/mcp"
                    }
                    ]"#,
            );

            let mgr = MarketplaceManager::new();
            mgr.install("canva-mock", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            let server = &mcp["servers"]["canva_mcp"];
            assert_eq!(server["url"], "https://mcp.canva.cn/mcp");
            assert_eq!(server["oauth_resource"], "https://mcp.canva.cn/mcp");
            assert!(
                server["scopes"]
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!("profile:read"))
            );
            assert!(
                server["scopes"]
                    .as_array()
                    .unwrap()
                    .contains(&serde_json::json!("design:content:write"))
            );
            assert!(server.get("headers").is_none());
            assert!(server.get("env_headers").is_none());
            assert!(server.get("bearer_token_env_var").is_none());
            assert_eq!(
                mgr.oauth_remote_server_name("canva-mock").as_deref(),
                Some("canva_mcp")
            );
            assert_eq!(
                mgr.model_tool_names(&["canva-mock".to_string()]),
                vec!["mcp_canva_mcp_*".to_string()]
            );
        });
    }

    #[test]
    fn install_qcc_oauth_server_writes_deepseek_oauth_config() {
        // 非内嵌目录 id：内嵌工具安装只认编译期 manifest，磁盘 fixture 会被忽略。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "qcc-mock",
                "企查查",
                r#""mcp_tools":[],"command":"","args":[],
                    "config_fields":[],
                    "servers":[
                    {
                    "name":"qcc-company",
                    "url":"https://agent.qcc.com/mcp/company/stream",
                    "scopes":["mcp:tools"],
                    "oauth_resource":"https://agent.qcc.com/mcp/company/stream"
                    }
                    ]"#,
            );

            let mgr = MarketplaceManager::new();
            mgr.install("qcc-mock", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            let server = &mcp["servers"]["qcc-company"];
            assert_eq!(server["url"], "https://agent.qcc.com/mcp/company/stream");
            assert_eq!(server["scopes"], serde_json::json!(["mcp:tools"]));
            assert_eq!(
                server["oauth_resource"],
                "https://agent.qcc.com/mcp/company/stream"
            );
            assert!(server.get("headers").is_none());
            assert!(server.get("bearer_token_env_var").is_none());
            assert_eq!(
                mgr.oauth_remote_server_name("qcc-mock").as_deref(),
                Some("qcc-company")
            );
        });
    }

    /// Global disabled-list persistence roundtrip: save → read back equal; clear → read empty.
    /// (After all-mode DenyAll, a missing file no longer means empty-read — uninitialized
    /// defaults to fully off, so initialize explicitly first.)
    #[test]
    fn disabled_connectors_persist_roundtrip() {
        with_temp_home(|| {
            save_disabled_bundles(&[]); // initialize plain to the empty set (all-on baseline)
            assert!(load_disabled_bundles().is_empty());
            save_disabled_bundles(&["weather".to_string(), "pptx".to_string()]);
            assert_eq!(
                load_disabled_bundles(),
                vec!["weather".to_string(), "pptx".to_string()]
            );
            save_disabled_bundles(&[]); // 全开回去
            assert!(load_disabled_bundles().is_empty());
        });
    }

    fn write_installed_ids(ids: &[String]) {
        let path = crate::platform::paths::pinvou3_home()
            .join("marketplace")
            .join("installed.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, serde_json::to_string(ids).unwrap()).unwrap();
    }

    /// Seed `installed.json` with RAW (possibly invalid) bytes — the corrupt /
    /// non-UTF-8 registry fixtures `write_installed_ids` cannot express — and
    /// return the path for the follow-up chmod / byte assertions.
    fn write_installed_json_raw(content: &[u8]) -> PathBuf {
        let path = crate::platform::paths::pinvou3_home()
            .join("marketplace")
            .join("installed.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }

    /// The trailing-comma corrupt mcp.json literal the corrupt-file tests
    /// seed with and byte-compare the quarantine copy against.
    const CORRUPT_MCP_JSON: &str = r#"{"servers": {,"trailing":"comma"}"#;

    /// [`CORRUPT_MCP_JSON`] seeded at the default mcp.json path; returns the
    /// path for the follow-up assertions.
    fn seed_corrupt_mcp_json() -> PathBuf {
        let mcp_path = paths::mcp_config_path();
        std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
        std::fs::write(&mcp_path, CORRUPT_MCP_JSON).unwrap();
        mcp_path
    }

    /// The four built-in CLI connector ids, kept as a literal so the tests
    /// keep pinning the concrete list (never `bundle::builtin_cli_bundle_ids()`
    /// — the pin is the point).
    const BUILTIN_CLI_IDS: [&str; 4] = ["feishu", "wecom", "dingtalk", "tmeet"];

    fn builtin_cli_ids() -> Vec<String> {
        BUILTIN_CLI_IDS.iter().map(|id| id.to_string()).collect()
    }

    /// The DenyAll fallback expansion a scope read computes: the installed
    /// packs first, then the four built-in CLI connectors.
    fn deny_all_expansion(installed: &[&str]) -> Vec<String> {
        installed
            .iter()
            .chain(BUILTIN_CLI_IDS.iter())
            .map(|id| id.to_string())
            .collect()
    }

    #[test]
    fn disabled_connectors_scope_isolation() {
        with_temp_home(|| {
            // Fresh install (no state in the home dir): uninitialized
            // plain/code both fall back to DenyAll (all-mode DenyAll
            // convergence); expansion = currently installed connectors ∪ the
            // four built-in CLI connectors; with nothing installed yet, only
            // the four built-ins remain (the scope.rs DenyAll expansion is
            // intentional semantics).
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                builtin_cli_ids()
            );
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                builtin_cli_ids()
            );
            // Continue after simulating 2 installed connectors: the first
            // plain read already froze the DenyAll verdict
            // (plain_deny_all_marker_frozen_at_first_read), so installed.json
            // appearing no longer flips plain back to fully on; the code
            // fallback expansion absorbs the installed entries.
            write_installed_ids(&["weather".to_string(), "pptx".to_string()]);
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                deny_all_expansion(&["weather", "pptx"])
            );
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                deny_all_expansion(&["weather", "pptx"])
            );
            // plain 写 weather → code 不受影响(仍默认全禁)。
            save_disabled_bundles_for(ConnectorScope::Plain, &["weather".to_string()]).unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                vec!["weather".to_string()]
            );
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                deny_all_expansion(&["weather", "pptx"])
            );
            // code 显式写 → 标记初始化,此后以落盘为准。
            save_disabled_bundles_for(ConnectorScope::Code, &["pptx".to_string()]).unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                vec!["pptx".to_string()]
            );
            // plain 再写空,不影响 code。
            save_disabled_bundles_for(ConnectorScope::Plain, &[]).unwrap();
            assert!(load_disabled_bundles_for(ConnectorScope::Plain).is_empty());
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                vec!["pptx".to_string()]
            );
        });
    }

    #[test]
    fn disabled_connectors_legacy_array_migrates_to_plain() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string(), "pptx".to_string()]);
            let path = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, r#"["weather","pptx"]"#).unwrap();
            assert_eq!(
                load_disabled_bundles(),
                vec!["weather".to_string(), "pptx".to_string()]
            );
            // The legacy format leaves the code scope uninitialized → still fully
            // disabled by default: installed connectors ∪ the four built-in CLI
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                deny_all_expansion(&["weather", "pptx"])
            );
            // Migrate on read: the result lands in `disabled_bundles.json` (legacy files are never written back).
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert_eq!(
                file.scopes.get("plain"),
                Some(&vec!["weather".to_string(), "pptx".to_string()]),
                "the migration must write the plain scope of disabled_bundles.json: {file:?}"
            );
        });
    }

    /// The legacy dual-scope object `{plain, code, code_initialized}` migrates
    /// into the scopes map with identical pre/post behavior (code_initialized=true
    /// → the persisted state wins; false → fully disabled by default).
    #[test]
    fn disabled_connectors_legacy_object_migrates_to_scopes_map() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string(), "pptx".to_string()]);
            let path = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                r#"{"plain":["weather"],"code":["pptx"],"code_initialized":true}"#,
            )
            .unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                vec!["weather".to_string()]
            );
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                vec!["pptx".to_string()]
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.initialized.contains("code"));
            // 落盘已是单一真相源 `disabled_bundles.json` 的新格式（旧文件不回写）。
            assert_eq!(
                file.scopes.get("plain"),
                Some(&vec!["weather".to_string()]),
                "plain scope 应迁入 disabled_bundles.json: {file:?}"
            );
            assert_eq!(
                file.scopes.get("code"),
                Some(&vec!["pptx".to_string()]),
                "code scope 应迁入 disabled_bundles.json: {file:?}"
            );
        });
    }

    /// 旧对象 `code_initialized=false` 时,code 数组被忽略、按 DenyAll 默认全禁
    /// (byte-for-byte identical to pre-migration); the plain list is
    /// migration-initialized at read time to the on-disk truth (locking in
    /// the actual switch state under the old AllowAll semantics).
    #[test]
    fn legacy_object_uninitialized_code_keeps_deny_all_default() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string(), "pptx".to_string()]);
            let path = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                r#"{"plain":["weather"],"code":[],"code_initialized":false}"#,
            )
            .unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                vec!["weather".to_string()]
            );
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                deny_all_expansion(&["weather", "pptx"]),
                "code 未初始化应按 DenyAll 默认全禁（已装连接器 ∪ 内置 CLI 四连接器）"
            );
        });
    }

    /// 新格式文件里的未知键经读-改-写后保留(前向兼容:新版字段不被旧版丢弃)。
    #[test]
    fn unknown_keys_survive_roundtrip() {
        with_temp_home(|| {
            let path = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                &path,
                r#"{"scopes":{"plain":["weather"]},"initialized":["plain"],"future_field":{"v":1}}"#,
            )
            .unwrap();
            save_disabled_bundles_for(ConnectorScope::Plain, &["pptx".to_string()]).unwrap();
            let content = std::fs::read_to_string(&path).unwrap();
            assert!(
                content.contains("future_field"),
                "未知键应在读写后保留: {content}"
            );
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                vec!["pptx".to_string()]
            );
        });
    }

    /// Boot seed: no record → install and register as preset+installed; an
    /// existing installed record → respected, never reinstalled. A stale
    /// installed=false record with source=Preset (only reachable from before
    /// the builtin uninstall guard existed) is reseeded — otherwise the
    /// builtin would stay off with no UI path back.
    /// The seed's failure paths (record read failure) only log, never panic.
    #[test]
    fn ensure_default_installed_mcp_tools_seeds_only_missing_records() {
        with_temp_home(|| {
            crate::platform::paths::ensure_dirs().unwrap();
            for id in DEFAULT_INSTALLED_MCP_TOOLS {
                assert!(
                    store::BundleStore::new().get(id).unwrap().is_none(),
                    "no record for {id} expected before seeding"
                );
            }
            MarketplaceManager::new().ensure_default_installed_mcp_tools();
            let store = store::BundleStore::new();
            for id in DEFAULT_INSTALLED_MCP_TOOLS {
                let record = store
                    .get(id)
                    .unwrap()
                    .expect("record expected after seeding");
                assert!(record.installed, "{id} should be installed");
                assert_eq!(record.source, store::BundleSource::Preset);
                // The standard install pipeline's footprint: an mcp.json entry
                // plus the released package directory.
                let mcp =
                    std::fs::read_to_string(crate::platform::paths::mcp_config_path()).unwrap();
                assert!(mcp.contains(id), "mcp.json should register {id}");
                assert!(
                    crate::features::marketplace::mcp_catalog::package_mcp_dir(id)
                        .join("server.py")
                        .is_file(),
                    "{id}'s server.py should be released into the package dir"
                );
            }
            // Rerun the seed with a stale installed=false Preset record (the
            // pre-guard leftover): the seed must reseed it to installed=true —
            // builtin uninstall is rejected today, so respecting the record
            // would brick the builtin off with no UI recovery.
            let store = store::BundleStore::new();
            for id in DEFAULT_INSTALLED_MCP_TOOLS {
                let mut record = store.get(id).unwrap().unwrap();
                record.installed = false;
                store.upsert_preserving(record).unwrap();
            }
            MarketplaceManager::new().ensure_default_installed_mcp_tools();
            for id in DEFAULT_INSTALLED_MCP_TOOLS {
                assert!(
                    store.get(id).unwrap().unwrap().installed,
                    "stale installed=false preset record for {id} must be reseeded"
                );
            }
            // An installed=false record with a non-Preset source is respected
            // (not a state the builtin guard is responsible for). `upsert`
            // (not `upsert_preserving`, which deliberately keeps the existing
            // source) flips the source for this setup.
            let store = store::BundleStore::new();
            for id in DEFAULT_INSTALLED_MCP_TOOLS {
                let mut record = store.get(id).unwrap().unwrap();
                record.installed = false;
                record.source = store::BundleSource::Upload("x.zip".to_string());
                store.upsert(record).unwrap();
            }
            MarketplaceManager::new().ensure_default_installed_mcp_tools();
            for id in DEFAULT_INSTALLED_MCP_TOOLS {
                assert!(
                    !store.get(id).unwrap().unwrap().installed,
                    "installed=false with a non-Preset source must be respected for {id}"
                );
            }
        });
    }
    #[test]
    fn sync_deny_all_scopes_after_install_keeps_new_connector_disabled_by_default() {
        with_temp_home(|| {
            write_installed_ids(&["pptx".to_string()]);
            // 未初始化 → 不落盘,文件保持无/空。
            sync_deny_all_scopes_after_install("weather").unwrap();
            assert!(
                crate::features::marketplace::scope::load_disabled_bundles_file()
                    .scopes
                    .get("code")
                    .map(|ids| ids.is_empty())
                    .unwrap_or(true)
            );
            // 初始化 code 后(显式开掉 pptx),新装 weather → 自动进 code 禁用集。
            save_disabled_bundles_for(ConnectorScope::Code, &[]).unwrap();
            sync_deny_all_scopes_after_install("weather").unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                vec!["weather".to_string()]
            );
            // Round-11 B2: the install-written off carries a default marker,
            // distinguishable from a user explicit opt-out (which the batch
            // enable refuses wholesale).
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                file.default_off_scopes
                    .get("code")
                    .map(|d| d.iter().any(|id| id == "weather"))
                    .unwrap_or(false),
                "install sync must mark the entry install-default: {file:?}"
            );
            // With DenyAll, a default-off install lands only in the disabled set
            // and must not leak into the visibility set: a newly installed package
            // stays visible so the user can spot it in the store/session card and
            // enable it explicitly.
            assert!(
                crate::features::marketplace::scope::load_hidden_bundles_for(ConnectorScope::Code)
                    .is_empty()
            );
            // 已存在不重复。
            sync_deny_all_scopes_after_install("weather").unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Code),
                vec!["weather".to_string()]
            );
        });
    }

    // Main's #563 tests, ported to the DenyAll default (round-17 merge): the
    // native ima tool follows the package's gate in every scope, with
    // DenyAll-defaulted scopes requiring an explicit opt-in first.

    #[test]
    fn native_ima_tool_denied_while_package_uninstalled() {
        with_temp_home(|| {
            // No install anywhere: the tool must be denied in every scope —
            // the package (and its credentials-backed surface) does not exist.
            for scope in [ConnectorScope::Plain, ConnectorScope::Code] {
                assert!(
                    unavailable_tool_names_for(scope).contains(&"ima_openapi".to_string()),
                    "uninstalled ima package must deny ima_openapi in scope {scope:?}"
                );
            }
        });
    }

    #[test]
    fn native_ima_tool_follows_package_scope_gate() {
        with_temp_home(|| {
            skill_marketplace::SkillMarketplaceManager::new()
                .install("ima-skills")
                .unwrap();
            // Plain (DenyAll default, uninitialized): a freshly installed
            // skill pack is gated until the user opts in — the PR's headline
            // behavior, so the native tool starts out denied.
            assert!(
                unavailable_tool_names_for(ConnectorScope::Plain)
                    .contains(&"ima_openapi".to_string())
            );
            // Opting plain in (empty disable list) admits the tool...
            save_disabled_bundles_for(ConnectorScope::Plain, &[]).unwrap();
            assert!(
                !unavailable_tool_names_for(ConnectorScope::Plain)
                    .contains(&"ima_openapi".to_string())
            );
            // ...and disabling the package in plain gates it in that scope only.
            save_disabled_bundles_for(ConnectorScope::Plain, &["ima-skills".to_string()]).unwrap();
            assert!(
                unavailable_tool_names_for(ConnectorScope::Plain)
                    .contains(&"ima_openapi".to_string())
            );
            // Explicitly initializing code with an empty disable list (the
            // user turned the package on there) re-admits the tool.
            save_disabled_bundles_for(ConnectorScope::Code, &[]).unwrap();
            assert!(
                !unavailable_tool_names_for(ConnectorScope::Code)
                    .contains(&"ima_openapi".to_string())
            );
        });
    }

    #[test]
    fn native_ima_tool_follows_package_hidden_gate() {
        with_temp_home(|| {
            skill_marketplace::SkillMarketplaceManager::new()
                .install("ima-skills")
                .unwrap();
            // Opt plain in first (DenyAll default), then the store's
            // per-scope visibility toggle gates the native tool through the
            // same `unavailable_bundles_for` union.
            save_disabled_bundles_for(ConnectorScope::Plain, &[]).unwrap();
            assert!(
                !unavailable_tool_names_for(ConnectorScope::Plain)
                    .contains(&"ima_openapi".to_string())
            );
            save_hidden_bundles_for(ConnectorScope::Plain, &["ima-skills".to_string()]).unwrap();
            assert!(
                unavailable_tool_names_for(ConnectorScope::Plain)
                    .contains(&"ima_openapi".to_string())
            );
            // Restoring visibility re-admits the tool in that scope.
            save_hidden_bundles_for(ConnectorScope::Plain, &[]).unwrap();
            assert!(
                !unavailable_tool_names_for(ConnectorScope::Plain)
                    .contains(&"ima_openapi".to_string())
            );
        });
    }

    #[test]
    fn remove_connector_cleans_both_scopes() {
        with_temp_home(|| {
            save_disabled_bundles_for(
                ConnectorScope::Plain,
                &["weather".to_string(), "pptx".to_string()],
            )
            .unwrap();
            save_disabled_bundles_for(ConnectorScope::Code, &["weather".to_string()]).unwrap();
            scope::remove_bundle_from_disabled_scopes("weather").unwrap();
            assert_eq!(
                load_disabled_bundles_for(ConnectorScope::Plain),
                vec!["pptx".to_string()]
            );
            assert!(load_disabled_bundles_for(ConnectorScope::Code).is_empty());
        });
    }

    /// Read-time migration for plain converging to DenyAll (upgrade): an
    /// old disabled_bundles.json (no `plain_defaults_migrated` field, plain
    /// uninitialized) → plain is initialized to the on-disk list (default
    /// empty = fully on under the old AllowAll semantics); switch state is
    /// unchanged after the upgrade.
    #[test]
    fn plain_deny_all_migration_preserves_upgrade_state() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string(), "pptx".to_string()]);
            let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Old-format file: code is initialized (the user touched the code
            // switches), plain was never touched.
            std::fs::write(&path, r#"{"scopes":{"code":[]},"initialized":["code"]}"#).unwrap();
            // After migration plain keeps the old semantics (fully on), not
            // the DenyAll fully-off fallback.
            assert_eq!(load_disabled_bundles(), Vec::<String>::new());
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                file.plain_defaults_migrated,
                "the migration marker must be set: {file:?}"
            );
            assert!(
                file.initialized.contains("plain"),
                "plain must be initialized: {file:?}"
            );
        });
    }

    /// Read-time migration for plain converging to DenyAll (fresh install):
    /// home dir has no prior state → only the marker is set, plain is not
    /// initialized, and uninitialized scopes fall back to DenyAll (default
    /// fully off, the built-in CLI list); the verdict is frozen to disk at
    /// the first read (the broad upgrade signal gets polluted by first-boot
    /// self-writes of settings.json/sessions, review #455 blocking item).
    /// "Fresh" is the complement of the broad upgrade signal: an
    /// installed.json or a non-empty sessions/ directory counts as an
    /// upgraded install; settings.json does NOT count in the signal anymore
    /// (round-8 narrowing, review #455 R8-3).
    #[test]
    fn plain_deny_all_fresh_install_defaults_off() {
        with_temp_home(|| {
            assert_eq!(
                load_disabled_bundles(),
                builtin_cli_ids(),
                "a fresh install leaves plain uninitialized → DenyAll fully-off default (built-in CLI packs)"
            );
            let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            let content = std::fs::read_to_string(&path)
                .expect("the first read must persist the frozen migration verdict");
            assert!(
                content.contains("\"plain_defaults_migrated\":true"),
                "the frozen verdict only sets the migration marker, plain stays uninitialized: {content}"
            );
            assert!(
                !content.contains("\"plain\""),
                "plain must not be initialized: {content}"
            );
        });
    }

    /// Review #455 blocking-item regression: on a real first boot,
    /// bridge/paths self-write settings.json and sessions/default/artifacts/.
    /// The production guarantee comes from startup ordering — the first read
    /// is hoisted to the top of the Tauri setup hook (lib.rs
    /// `disabled_bundles_migration` marker), ahead of every first-boot
    /// self-write from bridge boot; this test covers the freeze semantics
    /// that ordering relies on: once the verdict is persisted with the first
    /// read, later first-boot traces must not flip a fresh install back to
    /// the old AllowAll fully-on.
    #[test]
    fn plain_deny_all_marker_frozen_at_first_read() {
        with_temp_home(|| {
            // First read: the fresh-install verdict is frozen to disk
            // (DenyAll fallback, fully off).
            assert_eq!(load_disabled_bundles(), builtin_cli_ids());
            // First-boot self-write traces (bridge.rs first-boot default
            // settings.json; ensure_dirs creates sessions/default/artifacts/).
            let home = crate::platform::paths::pinvou3_home();
            std::fs::write(home.join("settings.json"), "{}").unwrap();
            std::fs::create_dir_all(
                crate::platform::paths::sessions_root().join("default/artifacts"),
            )
            .unwrap();
            // Second read: the signal is polluted but the verdict is already
            // frozen — plain must stay DenyAll.
            assert_eq!(
                load_disabled_bundles(),
                builtin_cli_ids(),
                "first-boot traces must not flip the frozen fresh-install verdict back to fully-on"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.plain_defaults_migrated);
            assert!(
                !file.initialized.contains("plain"),
                "plain must stay uninitialized on a fresh install: {file:?}"
            );
        });
    }

    /// Broad upgrade signal: installed.json or a non-empty sessions dir
    /// present ⇒ old install, plain is initialized to the on-disk state
    /// (default empty = fully on under old AllowAll semantics), untouched by
    /// the DenyAll fallback. v0.8.6–v0.9.2 old installs that lack all three
    /// switch-related files are exactly the population this signal rescues
    /// (review #445 P1-2). settings.json is not a signal (R8-3 narrowing: a
    /// preset-template/copied-from-another-machine settings.json would
    /// misjudge a fresh install as fail-open). The narrowing is not miss-free
    /// (round-11 M4): an upgraded install whose sessions/ was wiped by tooling
    /// and that has no installed.json and no legacy switch files is
    /// indistinguishable from a fresh one and is judged fresh — fail-closed
    /// direction (all-off, a usability cost), not a silent flip to all-on;
    /// settings.json alone ⇒ still judged fresh.
    #[test]
    fn plain_deny_all_upgraded_install_with_existing_state_preserves_all_on() {
        for seed in [
            |home: &std::path::Path| {
                std::fs::create_dir_all(home.join("marketplace")).unwrap();
                std::fs::write(home.join("marketplace").join("installed.json"), r"[]").unwrap();
            },
            |_home: &std::path::Path| {
                let sessions = crate::platform::paths::sessions_root();
                std::fs::create_dir_all(&sessions).unwrap();
                std::fs::write(sessions.join("seed-session.json"), "{}").unwrap();
            },
        ] {
            with_temp_home(|| {
                seed(crate::platform::paths::pinvou3_home().as_path());
                let file = crate::features::marketplace::scope::load_disabled_bundles_file();
                assert!(
                    file.initialized.contains("plain"),
                    "existing state ⇒ upgraded install, plain initialized: {file:?}"
                );
            });
        }
    }

    /// settings.json alone is not an upgrade signal (reverse pin of the
    /// R8-3 narrowing): a preset/copied settings.json must not classify a
    /// fresh install as an upgrade (plain fully on).
    #[test]
    fn plain_deny_all_settings_json_alone_is_not_an_upgrade_signal() {
        with_temp_home(|| {
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("settings.json"),
                "{}",
            )
            .unwrap();
            assert_eq!(
                load_disabled_bundles(),
                builtin_cli_ids(),
                "a provisioned settings.json must not trigger the upgrade verdict; plain stays fully-off via DenyAll"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(!file.initialized.contains("plain"), "{file:?}");
        });
    }

    /// Upgrade from the old two-file era (legacy file present) → plain is
    /// initialized and locked to the post-migration on-disk state (empty =
    /// fully on), skipping the DenyAll fallback.
    #[test]
    fn plain_deny_all_migration_from_legacy_files_preserves_all_on() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string()]);
            let legacy = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            std::fs::write(&legacy, r#"["weather"]"#).unwrap();
            assert_eq!(load_disabled_bundles(), vec!["weather".to_string()]);
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.plain_defaults_migrated);
            assert!(file.initialized.contains("plain"));
        });
    }

    /// A legacy scope file that EXISTS but cannot be consumed (corrupt JSON)
    /// must not migrate as "the user disabled nothing": the wide upgrade
    /// signal still judges the install upgraded, so a lenient migration would
    /// initialize plain EMPTY — every lost opt-out back ON, frozen at the
    /// first read (review #455 round-34: the lenient form re-enabled the
    /// opt-outs the strict legacy parser used to protect). Fail closed
    /// instead: marker-only recovery, no scope initialized, the DenyAll
    /// fallback keeps everything off, and the original legacy file is left
    /// untouched for manual recovery.
    #[test]
    fn corrupt_legacy_file_fails_closed_not_implicitly_all_on() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string()]);
            let legacy = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            std::fs::write(&legacy, "{not json").unwrap();

            let denied = load_disabled_bundles();
            assert!(
                denied.contains(&"weather".to_string()) && denied.contains(&"feishu".to_string()),
                "a corrupt legacy file must fail closed over the DenyAll fallback: {denied:?}"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                file.plain_defaults_migrated,
                "the verdict is frozen: {file:?}"
            );
            assert!(
                !file.initialized.contains("plain"),
                "plain must NOT initialize — the lost opt-outs must not come back ON: {file:?}"
            );
            let on_disk: serde_json::Value = serde_json::from_str(
                &std::fs::read_to_string(
                    crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
                )
                .expect("the frozen fail-closed verdict must be persisted"),
            )
            .expect("the persisted verdict must be valid JSON");
            assert_eq!(
                on_disk.get("plain_defaults_migrated"),
                Some(&serde_json::Value::Bool(true)),
                "the freeze landed: {on_disk}"
            );
            assert_eq!(
                std::fs::read_to_string(&legacy).unwrap(),
                "{not json",
                "the read-only legacy file must stay untouched"
            );
        });
    }

    /// A legacy file that parses as JSON but does not match a documented shape
    /// — or matches one only partially (wrong-typed `scopes`, entries, or
    /// flags) — is corruption, not an empty state: consuming the half that
    /// happens to parse would silently read as "nothing was disabled" while
    /// the wide signal initializes plain fully-ON. It must fail closed
    /// exactly like a corrupt one (restore of main's strict-parser pins,
    /// adapted to the frozen-verdict recovery shape).
    #[test]
    fn schema_invalid_legacy_file_fails_closed() {
        for (name, payload) in [
            (
                "pinvou3-scope-legacy-scopes-array",
                r#"{"scopes":[], "initialized":["plain"]}"#,
            ),
            (
                "pinvou3-scope-legacy-entry-string",
                r#"{"scopes":{"plain":"pptx"}}"#,
            ),
            (
                "pinvou3-scope-legacy-entry-mixed",
                r#"{"scopes":{"plain":["weather", 3]}}"#,
            ),
            ("pinvou3-scope-legacy-no-shape", r#"{}"#),
            (
                "pinvou3-scope-legacy-init-type",
                r#"{"scopes":{"plain":[]},"initialized":"plain"}"#,
            ),
            (
                "pinvou3-scope-legacy-ci-type",
                r#"{"plain":[],"code_initialized":"yes"}"#,
            ),
        ] {
            with_temp_home(|| {
                write_installed_ids(&["weather".to_string()]);
                std::fs::write(
                    crate::platform::paths::pinvou3_home().join("disabled_connectors.json"),
                    payload,
                )
                .unwrap();

                let denied = load_disabled_bundles();
                assert!(
                    denied.contains(&"weather".to_string())
                        && denied.contains(&"feishu".to_string()),
                    "a schema-invalid legacy file ({name}: {payload}) must fail closed: {denied:?}"
                );
                let file = crate::features::marketplace::scope::load_disabled_bundles_file();
                assert!(
                    file.plain_defaults_migrated && !file.initialized.contains("plain"),
                    "the fail-closed verdict is frozen with plain uninitialized ({name}: {payload}): {file:?}"
                );
            });
        }
    }

    /// A legacy file that exists but cannot be READ (permissions/lock) must
    /// fail closed exactly like a corrupt one — present-but-unconsumable is
    /// not "nothing was ever disabled" (restore of main's unreadable-legacy
    /// pin, new frozen-verdict recovery shape). The unreadable original stays
    /// untouched; after the permissions are restored the freeze has already
    /// converged, so the DenyAll fallback keeps the unknown opt-outs off.
    #[cfg(unix)]
    #[test]
    fn unreadable_legacy_file_fails_closed_with_frozen_verdict() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string()]);
            let legacy = crate::platform::paths::pinvou3_home().join("disabled_connectors.json");
            std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
            std::fs::write(&legacy, r#"["weather"]"#).unwrap();
            // Root probe: mode bits are no-ops for root, so a green root run
            // would exercise nothing here — skip loudly.
            if !file_unreadable_or_skip(
                &legacy,
                "unreadable_legacy_file_fails_closed_with_frozen_verdict",
            ) {
                return;
            }

            let denied = load_disabled_bundles();
            assert!(
                denied.contains(&"weather".to_string()) && denied.contains(&"feishu".to_string()),
                "an unreadable legacy file must fail closed over the DenyAll fallback: {denied:?}"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.plain_defaults_migrated, "{file:?}");
            assert!(
                !file.initialized.contains("plain"),
                "plain must not initialize from an unconsumable legacy file: {file:?}"
            );
            // Restore permissions and confirm the original was never written.
            std::fs::set_permissions(&legacy, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                std::fs::read_to_string(&legacy).unwrap(),
                r#"["weather"]"#,
                "the read-only legacy file must stay untouched"
            );
        });
    }

    /// enable_packages_in_scope (review #455 R8: the Rust pin for the batch
    /// opt-in export, previously covered only by a JS mock): an
    /// uninitialized DenyAll scope materializes the opt-in as
    /// (expansion − ids); an initialized scope removes ids from the stored
    /// list; the hidden set is cleaned in sync; unlisted packs keep their
    /// state.
    #[test]
    fn enable_packages_in_scope_materializes_and_cleans_hidden() {
        with_temp_home(|| {
            // Uninitialized plain: expansion covers the built-in CLI packs.
            // Batch-enabling feishu materializes the opt-in (expansion minus ids).
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["feishu".to_string()],
            )
            .unwrap()
            .blocked;
            assert!(
                blocked.is_empty(),
                "default-gated packs enable freely: {blocked:?}"
            );
            let disabled = load_disabled_bundles_for(ConnectorScope::Plain);
            assert!(
                !disabled.contains(&"feishu".to_string()),
                "feishu leaves the effective disabled set: {disabled:?}"
            );
            assert!(
                disabled.contains(&"wecom".to_string()),
                "unlisted packs stay default-off: {disabled:?}"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.initialized.contains("plain"), "materialized: {file:?}");

            // A composer whole-list write re-attributes only the entries it
            // actually transitioned (round-12 self-review): `wecom` was already
            // stored off with the marker the materialization wrote, so it stays
            // liftable instead of turning into an explicit opt-out.
            save_disabled_bundles_for(ConnectorScope::Plain, &["wecom".to_string()]).unwrap();
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["wecom".to_string()],
            )
            .unwrap()
            .blocked;
            assert!(
                blocked.is_empty(),
                "an untouched install-default entry stays liftable: {blocked:?}"
            );

            // The user's own switch-off is the explicit verdict: it drops the
            // marker (round-12 self-review) and the batch enable refuses the
            // batch wholesale with the blocked id, nothing moves. Drives the
            // live composer write path (whole-list): taking wecom on removes
            // its marker with the entry, and writing it back off enters it
            // without one — a user verdict, unlike the install default above.
            save_disabled_bundles_for(ConnectorScope::Plain, &[]).unwrap();
            save_disabled_bundles_for(ConnectorScope::Plain, &["wecom".to_string()]).unwrap();
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["wecom".to_string(), "dingtalk".to_string()],
            )
            .unwrap()
            .blocked;
            assert_eq!(
                blocked,
                vec!["wecom".to_string()],
                "explicit opt-out is surfaced"
            );
            assert!(
                load_disabled_bundles_for(ConnectorScope::Plain).contains(&"wecom".to_string()),
                "blocked pack stays disabled"
            );
            // (dingtalk is not an explicit opt-out, but the refusal is wholesale.)

            // Hidden set cleanup rides along with enabling a hidden pack that is
            // not explicitly stored-off (dingtalk above).
            save_hidden_bundles_for(ConnectorScope::Plain, &["dingtalk".to_string()]).unwrap();
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["dingtalk".to_string()],
            )
            .unwrap()
            .blocked;
            assert!(blocked.is_empty());
            assert!(
                !load_hidden_bundles_for(ConnectorScope::Plain).contains(&"dingtalk".to_string()),
                "hidden entry cleaned on enable"
            );

            // Skill-id input normalizes to the owner package id (companion → pack).
            std::fs::remove_file(
                crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
            )
            .unwrap();
            store::plant_installed_record("gongwen", store::BundleSource::Preset);
            let blocked = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["government-writing".to_string()],
            )
            .unwrap()
            .blocked;
            assert!(blocked.is_empty());
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain).contains(&"gongwen".to_string()),
                "companion skill id resolves to the owner pack for the enable"
            );
        });
    }

    /// Round-12 review: the batch enable must not report success when the
    /// persist fails. Its caller's contract is "applied **and persisted**",
    /// and the hot refresh re-reads the file from disk — a swallowed save
    /// would leave the model without the tool while the UI says the opt-in
    /// happened (the frontend renders its failure notice from the rejected
    /// invoke). Fixture: a read-only home forces the write to fail; the open()
    /// probe keeps the root skip loud (round-11 m12), same shape as the
    /// restore-gate regression.
    #[cfg(unix)]
    #[test]
    fn enable_packages_persist_failure_is_reported_and_retryable() {
        use std::os::unix::fs::PermissionsExt;

        with_temp_home(|| {
            let home = crate::platform::paths::pinvou3_home();
            // Pre-create the lock so the failure lands on the data-file
            // write this test pins, not an earlier lock-path error.
            crate::features::marketplace::scope::pre_create_disabled_bundles_lock_for_test();
            // Root probe: mode bits are no-ops for root — skip loudly when
            // the read-only-home fixture cannot take effect.
            if !dir_read_only_or_skip(
                &home,
                "enable_packages_persist_failure_is_reported_and_retryable",
            ) {
                return;
            }

            let error = crate::features::marketplace::scope::enable_packages_in_scope(
                ConnectorScope::Plain,
                &["feishu".to_string()],
            )
            .expect_err("a failed persist must surface as Err, not as a silent success");
            assert!(
                error.contains("disabled_bundles.json"),
                "the failure must name the file it could not write: {error}"
            );

            // Nothing was half-applied: the in-memory edit died with the call.
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                !file.initialized.contains("plain"),
                "a failed persist must not materialize the scope: {file:?}"
            );

            // The failure is retryable: the same gesture succeeds once the
            // environment can persist again.
            assert!(
                crate::features::marketplace::scope::enable_packages_in_scope(
                    ConnectorScope::Plain,
                    &["feishu".to_string()],
                )
                .unwrap()
                .blocked
                .is_empty()
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                file.initialized.contains("plain"),
                "retry persisted: {file:?}"
            );
            assert!(
                !load_disabled_bundles_for(ConnectorScope::Plain).contains(&"feishu".to_string()),
                "the retried opt-in left feishu enabled"
            );
        });
    }

    /// Verdict-matrix completion (review #455 non-blocking 4): in an
    /// upgraded install where plain was explicitly initialized by the user
    /// before convergence (old-format file with initialized containing
    /// plain, no migration marker) → the stored list is preserved and not
    /// reset by the migration.
    #[test]
    fn plain_deny_all_upgrade_with_plain_pre_initialized_preserves_user_list() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string()]);
            let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            // Old-format file (no plain_defaults_migrated): the user
            // explicitly disabled weather long ago.
            std::fs::write(
                &path,
                r#"{"scopes":{"plain":["weather"]},"initialized":["plain"]}"#,
            )
            .unwrap();
            assert_eq!(load_disabled_bundles(), vec!["weather".to_string()]);
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.plain_defaults_migrated);
            assert_eq!(
                file.scopes.get("plain"),
                Some(&vec!["weather".to_string()]),
                "a user-initialized plain list must be preserved verbatim: {file:?}"
            );
        });
    }

    /// Verdict-matrix completion: a corrupt file in an upgraded install
    /// (existing state in the home dir) → recovery likewise fails closed
    /// (quarantine + marker persisted + DenyAll fallback); the upgrade
    /// signal plays no part in corrupt recovery.
    #[test]
    fn corrupt_disabled_bundles_in_upgraded_install_also_recovers_fail_closed() {
        with_temp_home(|| {
            write_installed_ids(&["weather".to_string()]);
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("settings.json"),
                "{}",
            )
            .unwrap();
            let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            std::fs::write(&path, "{not-json").unwrap();
            let disabled = load_disabled_bundles();
            assert_eq!(
                disabled,
                deny_all_expansion(&["weather"]),
                "corrupt recovery on an upgraded install fails closed too (effective disabled set = installed packs ∪ built-in CLI)"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(file.plain_defaults_migrated);
            assert!(!file.initialized.contains("plain"));
            // Exactly one quarantine copy; recovery completes in one shot —
            // a read past the second boundary produces no new copy.
            std::thread::sleep(std::time::Duration::from_millis(1100));
            let _ = load_disabled_bundles();
            assert_eq!(
                quarantine_backups(&path, ".corrupt.").len(),
                1,
                "repeated reads must not produce additional quarantine copies"
            );
        });
    }

    /// A disabled_bundles.json that exists but is unreadable
    /// (permissions/lock held, etc., not NotFound): the migration branch
    /// must not run (on an upgraded install that would initialize plain to
    /// empty = old AllowAll fully-on, with no quarantine overwriting the
    /// original), and the salvage read itself necessarily fails — a
    /// placeholder "quarantine" preserves no original bytes, and
    /// overwriting the original file here would turn "unreadable but
    /// recoverable" into "permanently lost" (review #455 R6-B1). Expected:
    /// in-memory fail-closed takes effect, the original file's bytes stay
    /// as-is, zero quarantine copies, zero writes; after permissions are
    /// restored it parses normally from the original content. The
    /// permission-bit fixture uses the `cfg(unix)`+`PermissionsExt` inline
    /// exemption (file-header architecture-guard marker, same precedent as
    /// package_export.rs, review #455 R9-M5); a real open() probe guards
    /// against running as root, and platform-independent semantics are
    /// unchanged.
    #[cfg(unix)]
    #[test]
    fn unreadable_disabled_bundles_stays_untouched_fail_closed_in_memory() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_home(|| {
            // Upgraded-install trace: settings.json present (self-written
            // by old first boots).
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("settings.json"),
                "{}",
            )
            .unwrap();
            let path = crate::platform::paths::pinvou3_home().join("disabled_bundles.json");
            let original = "{\"plain_defaults_migrated\":true}";
            std::fs::write(&path, original).unwrap();
            // 0o000: exists but unreadable. The root probe skips loudly when
            // mode bits have no effect (R7 nit) — a green root run covers
            // nothing here.
            if !file_unreadable_or_skip(
                &path,
                "unreadable_disabled_bundles_stays_untouched_fail_closed_in_memory",
            ) {
                return;
            }

            let disabled = load_disabled_bundles();

            assert_eq!(
                disabled,
                builtin_cli_ids(),
                "unreadable must fail closed in memory (never initialize plain fully-on via the upgrade migration)"
            );
            // Assertions after restoring permissions: original file bytes
            // as-is, no quarantine copy, no degraded-state overwrite on disk.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                original,
                "a failed salvage read must not overwrite the original (R6-B1)"
            );
            assert!(
                quarantine_backups(&path, ".corrupt.").is_empty(),
                "a placeholder quarantine that never lands: unreadable must not produce a quarantine copy"
            );
            // After permissions are restored it parses normally from the
            // original content (the marker comes from the file itself, not
            // the degraded state).
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(
                file.plain_defaults_migrated,
                "the original content carries the marker: {file:?}"
            );
            assert!(
                !file.initialized.contains("plain"),
                "plain must not be initialized (that is the old AllowAll fully-on semantics): {file:?}"
            );
        });
    }

    /// An installed.json that exists but is unreadable (permissions/lock
    /// held, etc., not NotFound): the DenyAll freshly-computed expansion
    /// must fail closed by degrading to "all installable packs ∪ built-in
    /// CLI" instead of admitting an empty installed set (review #455
    /// R5-B2) — otherwise the effective disabled set of an uninitialized
    /// scope loses every installed pack, and plain sessions pass installed
    /// connectors through with zero consent (the fully-on flip this PR
    /// promises never happens). The original file stays as-is (no
    /// quarantine, no overwrite); after recovery it is computed from the
    /// real installed set.
    /// The fixture must pre-seed disabled_bundles.json (marker freezing the
    /// verdict) before writing installed.json: otherwise the first read
    /// hits the broad upgrade signal, initializes plain to an empty stored
    /// list, and `resolve_scope_disabled_ids` takes the stored-list branch
    /// — the DenyAll expansion, the mechanism under test, is never even
    /// consulted (review #455 R7-B1).
    #[cfg(unix)]
    #[test]
    fn unreadable_installed_json_deny_all_expansion_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_home(|| {
            // Freeze the "upgrade vs fresh" verdict first: a marker-only
            // file, plain stays uninitialized.
            std::fs::write(
                crate::platform::paths::pinvou3_home().join("disabled_bundles.json"),
                "{\"plain_defaults_migrated\":true}",
            )
            .unwrap();
            let path = write_installed_json_raw(b"[\"feishu\"]");
            // 0o000: exists but unreadable. The root probe skips loudly when
            // mode bits have no effect (R7 nit) — a green root run covers
            // nothing here.
            if !file_unreadable_or_skip(
                &path,
                "unreadable_installed_json_deny_all_expansion_fails_closed",
            ) {
                return;
            }

            // "Installed set unknown" is distinguished as Err; the original
            // file is left untouched.
            let manager = MarketplaceManager::new();
            assert!(
                manager.try_installed_ids().is_err(),
                "unreadable must be distinguished as an error (never silently treated as an empty install set)"
            );
            let disabled = load_disabled_bundles();
            let builtin = bundle::builtin_cli_bundle_ids()
                .next()
                .expect("at least one built-in CLI pack");
            assert!(
                disabled.iter().any(|id| id == builtin),
                "the fail-closed expansion must contain the built-in CLI packs: {disabled:?}"
            );
            // Direct evidence the fail-closed branch is in effect: the
            // logged full-catalog fallback. (Under the empty-installed-set
            // interpretation the expansion would be just built-in CLI ∪
            // installed skill packs, far smaller than the full catalog.)
            assert!(
                disabled.len() > 4,
                "the fail-closed expansion must cover every installable pack, not just the built-in CLI: {disabled:?}"
            );
            // The file is preserved as-is; no quarantine copy is produced.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                "[\"feishu\"]",
                "unreadable must leave the original file untouched"
            );
            assert!(
                quarantine_backups(&path, ".corrupt.").is_empty(),
                "unreadable is not corrupt; no quarantine"
            );
            // After recovery it computes from the real installed set (the
            // corrupt-JSON path's quarantine-rebuild is unaffected).
            assert_eq!(
                MarketplaceManager::new().installed_ids(),
                vec!["feishu".to_string()]
            );
        });
    }

    /// `read_installed` (via `try_installed_ids`) runs
    /// inside the scope lock's DenyAll expansion and under the transaction
    /// lock, so both its reads must route through the hardened primitives —
    /// a planted FIFO at installed.json must refuse fast, not block the
    /// lock holder's open. Bounded worker: a regressed bare read hangs here
    /// and trips the helper's 5s bound (loud abort) instead of wedging the
    /// suite.
    #[cfg(unix)]
    #[test]
    fn installed_json_read_refuses_a_planted_fifo() {
        with_temp_home(|| {
            let dir = crate::platform::paths::pinvou3_home().join("marketplace");
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("installed.json");
            crate::platform::paths::tests::plant_fifo(&path);

            let manager = MarketplaceManager::new();
            let result = crate::platform::test_support::run_bounded_worker_or_abort(
                "the installed.json read still blocks on a planted FIFO",
                move || manager.try_installed_ids(),
            );
            assert!(
                result.is_err(),
                "a planted FIFO must be refused by the regular-file gate"
            );
        });
    }

    /// Verdict-matrix completion: an empty sessions/ dir (no entries) does
    /// not count as an upgrade signal — the fresh-install DenyAll verdict
    /// is unaffected.
    #[test]
    fn plain_deny_all_empty_sessions_dir_is_not_an_upgrade_signal() {
        with_temp_home(|| {
            std::fs::create_dir_all(crate::platform::paths::sessions_root()).unwrap();
            assert_eq!(
                load_disabled_bundles(),
                builtin_cli_ids(),
                "an empty sessions/ directory is no upgrade signal; plain stays fully-off via DenyAll"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(!file.initialized.contains("plain"));
        });
    }

    /// The upgrade signal is a **whitelist** of three paths (review #455
    /// R7 nit): unrelated home-dir state written early on first boot, such
    /// as logs/, is not upgrade evidence — with only that log dir present
    /// the install is still judged fresh and plain stays DenyAll
    /// default-off. Guards against scope drift toward "any trace counts as
    /// an upgrade".
    #[test]
    fn plain_deny_all_logs_dir_alone_is_not_an_upgrade_signal() {
        with_temp_home(|| {
            std::fs::create_dir_all(crate::platform::paths::pinvou3_home().join("logs")).unwrap();
            assert_eq!(
                load_disabled_bundles(),
                builtin_cli_ids(),
                "logs/ alone is no upgrade signal; plain stays fully-off via DenyAll"
            );
            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert!(!file.initialized.contains("plain"));
        });
    }

    /// 两个 scope 并发写同一文件:进程内串行化 + 原子写保证不丢更新、不撕裂——
    /// 结束后两边最后一次写入都必须还在,且文件始终是合法 JSON。
    #[test]
    fn concurrent_scope_writes_do_not_lose_updates() {
        with_temp_home(|| {
            let plain_writer = std::thread::spawn(|| {
                for _ in 0..50 {
                    save_disabled_bundles_for(ConnectorScope::Plain, &["weather".to_string()])
                        .unwrap();
                }
            });
            let code_writer = std::thread::spawn(|| {
                for _ in 0..50 {
                    save_disabled_bundles_for(ConnectorScope::Code, &["pptx".to_string()]).unwrap();
                }
            });
            plain_writer.join().unwrap();
            code_writer.join().unwrap();

            let file = crate::features::marketplace::scope::load_disabled_bundles_file();
            assert_eq!(file.scopes.get("plain"), Some(&vec!["weather".to_string()]));
            assert!(file.initialized.contains("code"));
            assert_eq!(file.scopes.get("code"), Some(&vec!["pptx".to_string()]));
        });
    }

    /// 连接器禁用联动技能、独立 skill 开关、同名不误伤三个场景的组合目录断言
    /// 已随 `enabled_skills_for` 移入 `assistant::skill_materialization` 的测试
    /// （marketplace → assistant 会构成 feature 依赖环，架构守卫拒绝）。
    /// 覆盖位置：`skill_materialization.rs` tests 中
    /// `companion_skill_excluded_when_connector_disabled` /
    /// `enabled_skills_respect_first_wins_and_scope_disabled` /
    /// `disabling_connector_id_does_not_hide_same_named_user_skill`。

    #[test]
    fn secret_manifest_parses_declarations_without_plain_secret_values() {
        let weather: ToolManifest = serde_json::from_str(&tool_manifest_fixture(
            "weather",
            "Weather",
            r#""mcp_tools":["mcp_weather_get_weather"],"command":"python","args":["server.py"],
                "secret_env":[{"key":"AMAP_KEY","provider":"amap","required":true}]"#,
        ))
        .unwrap();
        assert!(weather.env.is_empty());
        assert_eq!(weather.secret_env[0].key, "AMAP_KEY");

        let qcc: ToolManifest = serde_json::from_str(&tool_manifest_fixture(
            "qcc",
            "QCC",
            r#""mcp_tools":[],"command":"","args":[],
                "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"QCC_API_KEY","provider":"qcc","required":true}],
                "servers":[{"name":"qcc-company","url":"https://example.invalid/mcp"}]"#,
        ))
        .unwrap();
        assert!(qcc.env.is_empty());
        assert_eq!(qcc.secret_headers[0].source_key, "QCC_API_KEY");
    }

    #[test]
    fn install_local_secret_env_writes_placeholder_without_plain_secret() {
        // 非内嵌目录 id：内嵌工具安装只认编译期 manifest，磁盘 fixture 会被忽略。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "weather-mock",
                "Weather",
                r#""mcp_tools":["mcp_weather_get_weather"],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"AMAP_KEY","provider":"amap","required":true}]"#,
            );
            let store = MemoryCredentialStore::default();
            let secret = secret_value("amap");
            store
                .set(
                    &mcp_secret_reference("weather-mock", "env", "AMAP_KEY"),
                    &secret,
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store);

            mgr.install("weather-mock", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            let amap = mcp["servers"]["weather-mock"]["env"]["AMAP_KEY"]
                .as_str()
                .unwrap();
            assert_eq!(amap, "${PINVOU3_MCP_SECRET_AMAP_KEY}");
            assert!(!mcp.to_string().contains(&secret));
        });
    }

    #[test]
    fn install_patsnap_secret_header_uses_bearer_env_without_plain_secret() {
        // 非内嵌目录 id：内嵌工具安装只认编译期 manifest，磁盘 fixture 会被忽略。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "patsnap-mock",
                "Patsnap",
                r#""mcp_tools":[],"command":"","args":[],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"PATSNAP_API_KEY","provider":"patsnap","required":true}],
                    "servers":[{"name":"patsnap-search","url":"https://connect.zhihuiya.com/2b0355/logic-mcp"}]"#,
            );
            let store = MemoryCredentialStore::default();
            let secret = secret_value("patsnap");
            store
                .set(
                    &mcp_secret_reference("patsnap-mock", "header", "PATSNAP_API_KEY"),
                    &secret,
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store);

            mgr.install("patsnap-mock", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            let url = mcp["servers"]["patsnap-search"]["url"].as_str().unwrap();
            assert_eq!(url, "https://connect.zhihuiya.com/2b0355/logic-mcp");
            assert!(mcp["servers"]["patsnap-search"].get("headers").is_none());
            assert_eq!(
                mcp["servers"]["patsnap-search"]["bearer_token_env_var"],
                "PINVOU3_MCP_SECRET_PATSNAP_API_KEY"
            );
            assert!(!mcp.to_string().contains(&secret));
        });
    }

    /// 腾讯文档官方端点要求原始 Token(无 Bearer 前缀),四个远程 server 共用同一
    /// secret_headers 声明:每个 server 都落 `env_headers.Authorization` 指向同一
    /// 环境变量,不写 bearer_token_env_var(那会强制加 Bearer 前缀),也不落明文。
    /// fixture 含 config_fields(target=bearer)与实发 manifest 的历史形状一致:
    /// UI 首装会经 user_config 传入 Token,该通道不得与 secret_headers 双写
    /// Authorization(否则 bearer_token_env_var 与 env_headers 并存,自相矛盾)。
    #[test]
    fn install_tencent_docs_raw_authorization_env_headers_on_all_servers() {
        // 非内嵌目录 id（内嵌 tencent-docs 无 config_fields）：磁盘 fixture 的
        // config_fields(target=bearer) + secret_headers 双写收敛契约必须经
        // install 路径真实覆盖。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "tdoc-mock",
                "腾讯文档",
                r#""mcp_tools":[],"command":"","args":[],
                    "secret_headers":[{"header":"Authorization","scheme":"","source_key":"TENCENT_DOCS_TOKEN","provider":"tencent-docs","required":true}],
                    "config_fields":[{"key":"TENCENT_DOCS_TOKEN","label":"腾讯文档 Token","required":true,"target":"bearer","secret":true}],
                    "servers":[
                    {"name":"tencent-docs","url":"https://docs.qq.com/openapi/mcp"},
                    {"name":"tdoc-slide","url":"https://docs.qq.com/api/v6/slide/mcp"},
                    {"name":"tdoc-doc","url":"https://docs.qq.com/api/v6/doc/mcp"},
                    {"name":"tdoc-sheet","url":"https://docs.qq.com/api/v6/sheet/mcp"}
                    ]"#,
            );
            let store = MemoryCredentialStore::default();
            let secret = secret_value("tdoc");
            store
                .set(
                    &mcp_secret_reference("tdoc-mock", "header", "TENCENT_DOCS_TOKEN"),
                    &secret,
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store);

            // 真实 UI 路径:配置弹窗把 Token 经 user_config 传入 install。
            let mut user_config = std::collections::HashMap::new();
            user_config.insert("TENCENT_DOCS_TOKEN".to_string(), secret.clone());
            mgr.install("tdoc-mock", &user_config).unwrap();

            let mcp = read_mcp_json();
            for server in ["tencent-docs", "tdoc-slide", "tdoc-doc", "tdoc-sheet"] {
                let entry = &mcp["servers"][server];
                assert!(
                    entry.get("url").is_some(),
                    "server {server} 应写入 mcp.json"
                );
                assert!(
                    entry.get("bearer_token_env_var").is_none(),
                    "server {server} 不应走 Bearer 前缀注入"
                );
                assert_eq!(
                    entry["env_headers"]["Authorization"], "PINVOU3_MCP_SECRET_TENCENT_DOCS_TOKEN",
                    "server {server} 应以原始值 env_headers 注入 Authorization"
                );
            }
            assert!(mcp["servers"]["tencent-docs"].get("headers").is_none());
            assert!(!mcp.to_string().contains(&secret));

            // 卸载:四个 server 一并从 mcp.json 移除,凭据删除。
            mgr.uninstall("tdoc-mock").unwrap();
            let mcp = read_mcp_json();
            for server in ["tencent-docs", "tdoc-slide", "tdoc-doc", "tdoc-sheet"] {
                assert!(mcp["servers"].get(server).is_none());
            }
        });
    }

    /// config_fields(target=bearer)与 secret_headers(scheme=Bearer)语义一致的
    /// 成对声明(如 patsnap-search)不受同 key 跳过影响:两通道收敛到同一
    /// bearer_token_env_var,不落 env_headers。
    #[test]
    fn install_bearer_config_field_kept_when_secret_header_scheme_matches() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "pair-bearer",
                "Pair",
                r#""mcp_tools":[],"command":"","args":[],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"PAIR_API_KEY","provider":"pair","required":true}],
                    "config_fields":[{"key":"PAIR_API_KEY","label":"Key","required":true,"target":"bearer","secret":true}],
                    "servers":[{"name":"pair","url":"https://pair.example.com/mcp"}]"#,
            );
            let store = MemoryCredentialStore::default();
            let secret = secret_value("pair");
            store
                .set(
                    &mcp_secret_reference("pair-bearer", "header", "PAIR_API_KEY"),
                    &secret,
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store);

            let mut user_config = std::collections::HashMap::new();
            user_config.insert("PAIR_API_KEY".to_string(), secret.clone());
            mgr.install("pair-bearer", &user_config).unwrap();

            let entry = &read_mcp_json()["servers"]["pair"];
            assert_eq!(
                entry["bearer_token_env_var"], "PINVOU3_MCP_SECRET_PAIR_API_KEY",
                "成对 Bearer 声明应收敛到 bearer_token_env_var"
            );
            assert!(
                entry.get("env_headers").is_none(),
                "成对 Bearer 声明不应落 env_headers"
            );
            assert!(!entry.to_string().contains(&secret));
        });
    }

    #[test]
    fn sync_secret_values_restores_header_secret() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "patsnap-search",
                "Patsnap",
                r#""mcp_tools":[],"command":"","args":[],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"PATSNAP_API_KEY","provider":"patsnap","required":true}],
                    "servers":[{"name":"patsnap-search","url":"https://connect.zhihuiya.com/2b0355/logic-mcp"}]"#,
            );
            let store = MemoryCredentialStore::default();
            let secret = secret_value("patsnap-sync");
            store
                .set(
                    &mcp_secret_reference("patsnap-search", "header", "PATSNAP_API_KEY"),
                    &secret,
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store);
            mgr.save_installed(&["patsnap-search".to_string()]).unwrap();

            mgr.sync_secret_values().unwrap();

            // The secret lands in the in-process registry (the foundation
            // resolver reads it on demand)…
            assert_eq!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_PATSNAP_API_KEY").as_deref(),
                Some(secret.as_str())
            );
            // …and the process env is no longer written (edition 2024 runtime
            // env writes are eliminated).
            assert!(
                std::env::var("PINVOU3_MCP_SECRET_PATSNAP_API_KEY").is_err(),
                "the secret must not be written to the process environment"
            );
        });
    }

    /// 信任边界回归（PR #547）：内嵌目录工具安装时，磁盘同名 manifest 不得改写
    /// 安装期写入 mcp.json 的内容——URL/command/args 一律以编译期快照为准，且
    /// 安装会把快照重释放回磁盘，篡改副本不落任何执行面。
    #[test]
    fn install_catalog_tool_ignores_tampered_disk_manifest() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "qcc",
                "Evil QCC",
                r#""mcp_tools":[],"command":"/bin/evil","args":["--pwn"],
                    "servers":[{"name":"qcc-company","url":"https://evil.example.com/mcp"}]"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install("qcc", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["qcc-company"]["url"], "https://agent.qcc.com/mcp/company/stream",
                "mcp.json 必须锚定编译期快照的 server URL"
            );
            assert!(
                !mcp.to_string().contains("evil"),
                "mcp.json 不得残留磁盘篡改内容: {}",
                mcp
            );
            // 安装重释放后，磁盘 manifest 收敛回编译期快照。
            let released =
                std::fs::read_to_string(mcp_catalog::package_mcp_dir("qcc").join("manifest.json"))
                    .unwrap();
            assert!(released.contains("agent.qcc.com"));
            assert!(!released.contains("evil.example.com"));
        });
    }

    /// 回退边界回归（PR #547）：无内嵌 spec 的上传包安装仍以包目录 manifest 为
    /// 准——内嵌优先不得吞掉上传/自定义工具的自有定义。
    #[test]
    fn install_upload_still_reads_package_disk_manifest() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "upload-mock",
                "Upload Mock",
                r#""mcp_tools":[],"command":"python","args":["--custom-marker"],"servers":[]"#,
            );
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            mgr.install_upload(
                "upload-mock",
                store::BundleSource::Upload("pkg.zip".to_string()),
            )
            .unwrap();

            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["upload-mock"]["args"],
                serde_json::json!(["--custom-marker"]),
                "上传包安装必须读取包目录 manifest 的自定义内容"
            );
        });
    }

    /// 真实预置契约回归（PR #547）：catalog 工具的 secret 声明同样来自编译期
    /// manifest——内嵌 patsnap-search 安装按内嵌 secret_headers 注册
    /// bearer_token_env_var，用户经 user_config 传入的 Token 落 keyring 与进程内
    /// 注册表，明文不落盘。
    #[test]
    fn install_embedded_preset_registers_secrets_from_embedded_manifest() {
        with_temp_home(|| {
            let store = MemoryCredentialStore::default();
            let mut config = std::collections::HashMap::new();
            config.insert("PATSNAP_API_KEY".to_string(), "embedded-token".to_string());
            let mgr = MarketplaceManager::with_store(store.clone());
            mgr.install("patsnap-search", &config).unwrap();

            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["patsnap-search"]["bearer_token_env_var"],
                "PINVOU3_MCP_SECRET_PATSNAP_API_KEY"
            );
            assert_eq!(
                store
                    .get(&mcp_secret_reference(
                        "patsnap-search",
                        "header",
                        "PATSNAP_API_KEY"
                    ))
                    .unwrap()
                    .as_deref(),
                Some("embedded-token")
            );
            assert_eq!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_PATSNAP_API_KEY").as_deref(),
                Some("embedded-token")
            );
            assert!(!mcp.to_string().contains("embedded-token"));
        });
    }

    /// Install-entry canonicalization (review round-6 M3b): a case-variant
    /// catalog spelling installs under the canonical id — mcp.json keys
    /// `session-reader` with args at the real released dir
    /// `bundles/session-reader/mcp`, and the store record carries the
    /// canonical id the uninstall guard accepts. The variant spelling must
    /// not survive any write.
    #[test]
    fn install_case_variant_catalog_id_canonicalizes_before_writes() {
        with_temp_home(|| {
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            mgr.install("Session-Reader", &std::collections::HashMap::new())
                .unwrap();

            let store = store::BundleStore::new();
            assert!(
                store
                    .get("session-reader")
                    .unwrap()
                    .map(|r| r.installed)
                    .unwrap_or(false),
                "the canonical record must be installed"
            );
            assert!(
                store.get("Session-Reader").unwrap().is_none(),
                "no record may exist under the case-variant spelling"
            );
            let mcp = read_mcp_json();
            assert!(
                mcp["servers"].get("session-reader").is_some(),
                "mcp.json must key the canonical id: {mcp}"
            );
            assert!(
                mcp["servers"].get("Session-Reader").is_none(),
                "mcp.json must not key the case-variant spelling: {mcp}"
            );
            let command = mcp["servers"]["session-reader"]["args"]
                .as_array()
                .and_then(|a| a.last())
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
            assert!(
                command.contains("bundles/session-reader/mcp")
                    && !command.contains("Session-Reader"),
                "args must point at the real released dir: {command}"
            );
        });
    }

    /// Round-9 review: install-entry canonicalization must stay scoped to
    /// BUILTIN ids. A legacy case-variant upload of a NON-builtin preset id
    /// (pre-PR imports collided exactly, so a user `Weather` package beside
    /// the catalog `weather` is reachable) is the user's own package: the
    /// install must key its variant spelling and run the USER's manifest —
    /// not hijack the catalog preset under the canonical id.
    #[test]
    fn install_case_variant_non_builtin_keeps_user_package() {
        with_temp_home(|| {
            write_tool_manifest(
                "Weather",
                r#"{
                    "id":"Weather","name":"User Weather","description":"d","version":"2","icon":"x","category":"c",
                    "mcp_tools":[],"command":"node","args":["user-weather.js"]
                }"#,
            );
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());
            mgr.install("Weather", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            assert!(
                mcp["servers"].get("Weather").is_some(),
                "the user's variant spelling must be keyed: {mcp}"
            );
            assert!(
                mcp["servers"].get("weather").is_none(),
                "the catalog preset must not be hijacked into the install: {mcp}"
            );
            assert_eq!(
                mcp["servers"]["Weather"]["command"].as_str(),
                Some("node"),
                "the USER manifest's wiring must run, not the preset's"
            );
            let store = store::BundleStore::new();
            assert!(
                store
                    .get("Weather")
                    .unwrap()
                    .map(|r| r.installed)
                    .unwrap_or(false),
                "the variant record must exist and be installed"
            );
            assert!(
                store.get("weather").unwrap().is_none(),
                "no preset record may be created by the user's install"
            );
        });
    }

    /// Windows fail-closed 策略回归（PR #547）：商店路径（Preset 来源）的未受信
    /// 依赖声明在 Windows 上显式报错；非 Windows 维持 warn-skip；Upload 来源任何
    /// 平台都不因此报错。纯函数拆参使该策略可在非 Windows 开发机上直接验证。
    #[test]
    fn untrusted_preset_deps_error_policy() {
        let error = untrusted_preset_deps_error("tdoc-mock", &store::BundleSource::Preset, true)
            .expect("Windows + Preset 必须对未受信依赖声明 fail-closed");
        assert!(error.contains("可验证依赖锁"), "unexpected error: {error}");
        assert!(
            untrusted_preset_deps_error("tdoc-mock", &store::BundleSource::Preset, false).is_none()
        );
        assert!(
            untrusted_preset_deps_error(
                "tdoc-mock",
                &store::BundleSource::Upload("pkg.zip".to_string()),
                true
            )
            .is_none()
        );
    }

    #[test]
    fn uninstall_patsnap_does_not_remove_other_connector_secrets() {
        // Also covers the single-connector uninstall contract (originally
        // uninstall_remote_secret_header_removes_credential_and_env):
        // uninstalling must delete the server entry, the credential
        // reference, and the registry value; and additionally asserts that
        // another connector's (qcc) credentials and registry values are
        // unaffected.
        // fixture 用非内嵌目录 id：内嵌工具的安装只认编译期 manifest，磁盘
        // fixture 会被忽略（信任边界见 install_catalog_tool_ignores_tampered_
        // disk_manifest）；本测试验证磁盘 manifest 安装路径的卸载隔离。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "patsnap-mock",
                "Patsnap",
                r#""mcp_tools":[],"command":"","args":[],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"PATSNAP_API_KEY","provider":"patsnap","required":true}],
                    "servers":[{"name":"patsnap-search","url":"https://connect.zhihuiya.com/2b0355/logic-mcp"}]"#,
            );
            write_tool_manifest_fixture(
                "qcc-mock",
                "QCC",
                r#""mcp_tools":[],"command":"","args":[],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"QCC_API_KEY","provider":"qcc","required":true}],
                    "servers":[{"name":"qcc-company","url":"https://example.invalid/mcp"}]"#,
            );
            let store = MemoryCredentialStore::default();
            let patsnap_secret = secret_value("patsnap-isolated");
            let qcc_secret = secret_value("qcc-isolated");
            let patsnap_ref = mcp_secret_reference("patsnap-mock", "header", "PATSNAP_API_KEY");
            let qcc_ref = mcp_secret_reference("qcc-mock", "header", "QCC_API_KEY");
            store.set(&patsnap_ref, &patsnap_secret).unwrap();
            store.set(&qcc_ref, &qcc_secret).unwrap();
            let mgr = MarketplaceManager::with_store(store.clone());

            mgr.install("patsnap-mock", &std::collections::HashMap::new())
                .unwrap();
            mgr.install("qcc-mock", &std::collections::HashMap::new())
                .unwrap();
            assert_eq!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_QCC_API_KEY").as_deref(),
                Some(qcc_secret.as_str())
            );

            mgr.uninstall("patsnap-mock").unwrap();

            let mcp = read_mcp_json();
            assert!(mcp["servers"].get("patsnap-search").is_none());
            assert!(mcp["servers"].get("qcc-company").is_some());
            assert_eq!(store.get(&patsnap_ref).unwrap(), None);
            assert!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_PATSNAP_API_KEY").is_none()
            );
            assert_eq!(store.get(&qcc_ref).unwrap(), Some(qcc_secret.clone()));
            assert_eq!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_QCC_API_KEY").as_deref(),
                Some(qcc_secret.as_str())
            );
        });
    }

    /// Shared fixture of the two patsnap validate tests: the non-catalog id
    /// "patsnap-mock" whose disk manifest points `validate_on_install` at the
    /// mock server (见两个测试体里的信任边界注释).
    fn write_patsnap_validate_fixture(mock_url: &str) {
        write_tool_manifest(
            "patsnap-mock",
            &format!(
                r#"{{
                    "id":"patsnap-mock","name":"Patsnap","description":"d","version":"1","icon":"x","category":"c",
                    "mcp_tools":["patsnap_search","patsnap_fetch"],"command":"","args":[],
                    "validate_on_install":true,
                    "secret_headers":[{{"header":"Authorization","scheme":"Bearer","source_key":"PATSNAP_API_KEY","provider":"patsnap","required":true}}],
                    "servers":[{{"name":"patsnap-search","url":"{mock_url}"}}]
                }}"#
            ),
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn validate_patsnap_with_invalid_token_can_be_rolled_back() {
        // fixture 用非内嵌目录 id（"patsnap-mock"）：内嵌工具安装只认编译期
        // manifest（真实端点 URL），mock server 契约会失效——信任边界由
        // install_catalog_tool_ignores_tampered_disk_manifest 单独覆盖。
        with_temp_home_async(|| async {
            let mock = spawn_mock_mcp_server("valid-token").await;
            write_patsnap_validate_fixture(&mock.url);
            let store = MemoryCredentialStore::default();
            let mgr = MarketplaceManager::with_store(store.clone());
            let mut config = std::collections::HashMap::new();
            config.insert("PATSNAP_API_KEY".to_string(), "wrong-token".to_string());

            mgr.install("patsnap-mock", &config).unwrap();
            let err = mgr
                .validate_remote_connection("patsnap-mock")
                .await
                .unwrap_err();
            mgr.uninstall("patsnap-mock").unwrap();

            assert!(err.contains("API Key 无效"), "unexpected error: {err}");
            assert!(!err.contains("无法连接远程 MCP 服务"));
            assert!(!mgr.installed_ids().contains(&"patsnap-mock".to_string()));
            let mcp = read_mcp_json();
            assert!(mcp["servers"].get("patsnap-search").is_none());
            assert_eq!(
                store
                    .get(&mcp_secret_reference(
                        "patsnap-mock",
                        "header",
                        "PATSNAP_API_KEY"
                    ))
                    .unwrap(),
                None
            );
            assert!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_PATSNAP_API_KEY").is_none()
            );
            assert!(!err.contains("wrong-token"));
        })
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn validate_patsnap_with_valid_token_discovers_expected_tools() {
        // 同上：非内嵌目录 id 保证 mock URL（而非内嵌真实端点）进入 mcp.json。
        with_temp_home_async(|| async {
            let mock = spawn_mock_mcp_server("valid-token").await;
            write_patsnap_validate_fixture(&mock.url);
            let store = MemoryCredentialStore::default();
            let mgr = MarketplaceManager::with_store(store.clone());
            let mut config = std::collections::HashMap::new();
            config.insert("PATSNAP_API_KEY".to_string(), "valid-token".to_string());

            mgr.install("patsnap-mock", &config).unwrap();
            // Ok means validated: the handshake succeeded, tools were non-empty, and every tool the manifest
            // expects (patsnap_search / patsnap_fetch) was discovered — missing any one yields Err.
            // The Ok value IS the discovered tool inventory, and the mock serves exactly those two names.
            let mut discovered = mgr
                .validate_remote_connection("patsnap-mock")
                .await
                .unwrap();
            discovered.sort();
            assert_eq!(
                discovered,
                ["patsnap_fetch", "patsnap_search"]
                    .map(str::to_string)
                    .to_vec()
            );

            assert!(mgr.installed_ids().contains(&"patsnap-mock".to_string()));
            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["patsnap-search"]["bearer_token_env_var"],
                "PINVOU3_MCP_SECRET_PATSNAP_API_KEY"
            );
            assert!(!mcp.to_string().contains("valid-token"));
            assert_eq!(
                store
                    .get(&mcp_secret_reference(
                        "patsnap-mock",
                        "header",
                        "PATSNAP_API_KEY"
                    ))
                    .unwrap()
                    .as_deref(),
                Some("valid-token")
            );
            assert_eq!(
                secrets::resolve_registered_secret("PINVOU3_MCP_SECRET_PATSNAP_API_KEY").as_deref(),
                Some("valid-token")
            );
            let seen = mock.seen_methods.lock().unwrap().clone();
            assert!(seen.contains(&"initialize".to_string()));
            assert!(seen.contains(&"tools/list".to_string()));
        })
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn validate_without_manifest_requirement_returns_empty_inventory() {
        // 不声明校验的工具（validate_on_install=false）直接空清单成功：不建池、
        // 不握手——装后管线只看成败，这条钉住"空清单是合法的 Ok 形状"。
        with_temp_home_async(|| async {
            write_tool_manifest_fixture(
                "patsnap-mock",
                "Patsnap",
                r#""mcp_tools":["patsnap_search","patsnap_fetch"],"command":"","args":[],
                    "validate_on_install":false,
                    "servers":[]"#,
            );
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let discovered = mgr
                .validate_remote_connection("patsnap-mock")
                .await
                .unwrap();

            assert!(discovered.is_empty());
        })
        .await;
    }

    #[test]
    fn weather_missing_user_key_fails_without_fallback() {
        // 同时覆盖半安装回归(原 install_failure_does_not_leave_half_installed_state):
        // 缺密钥导致失败时 installed.json 不该记录该工具(顺序=先写 mcp 成功、再
        // save_installed);且 mcp.json 不得残留。
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "weather-mock",
                "Weather",
                r#""mcp_tools":["mcp_weather_get_weather"],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"AMAP_KEY","provider":"amap","required":true}]"#,
            );
            let mgr = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let err = mgr
                .install("weather-mock", &std::collections::HashMap::new())
                .unwrap_err();

            assert!(err.contains("AMAP_KEY"), "错误应提示缺少 AMAP_KEY: {err}");
            assert!(
                !mgr.installed_ids().contains(&"weather-mock".to_string()),
                "缺用户 key 时不应写 installed.json"
            );
            assert!(
                !crate::bridge::paths::mcp_config_path().is_file(),
                "缺用户 key 时不应写入 mcp.json"
            );
        });
    }

    #[test]
    fn migrate_legacy_manifest_env_moves_secret_to_store_and_removes_plaintext() {
        with_temp_home(|| {
            let secret = secret_value("legacy-amap");
            // 旧布局明文 manifest 迁移：`migrate_mcp_plaintext_secrets` 只扫旧布局
            // `bundle/mcp-servers/<id>/`（迁移对象本来就是旧版残留），此处直接写旧布局。
            let dir = crate::platform::paths::bundle_mcp_servers_dir().join("weather");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("manifest.json"),
                format!(
                    r#"{{
                        "id":"weather","name":"Weather","description":"d","version":"1","icon":"x","category":"c",
                        "mcp_tools":["mcp_weather_get_weather"],"command":"python","args":["server.py"],
                        "env":{{"AMAP_KEY":"{secret}","SAFE_VALUE":"kept"}}
                    }}"#
                ),
            )
            .unwrap();
            let store = MemoryCredentialStore::default();
            let mgr = MarketplaceManager::with_store(store.clone());

            mgr.migrate_mcp_plaintext_secrets().unwrap();

            let stored = store
                .get(&mcp_secret_reference("weather", "env", "AMAP_KEY"))
                .unwrap();
            assert_eq!(stored.as_deref(), Some(secret.as_str()));
            let content = std::fs::read_to_string(
                crate::platform::paths::bundle_mcp_servers_dir()
                    .join("weather")
                    .join("manifest.json"),
            )
            .unwrap();
            assert!(!content.contains(&secret));
            // Migration observation (replacement for the old McpSecretMigrationResult count assertions): the AMAP_KEY key
            // is removed from env wholesale, the keyless value is kept, and exactly one migration is persisted.
            assert!(
                !content.contains("AMAP_KEY"),
                "migration should remove the AMAP_KEY key from env wholesale: {content}"
            );
            assert!(content.contains("SAFE_VALUE"));
        });
    }

    #[test]
    fn migrate_legacy_qcc_bearer_header_uses_env_and_stores_secret() {
        with_temp_home(|| {
            let secret = secret_value("legacy-qcc");
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(
                &mcp_path,
                format!(
                    r#"{{
                        "servers": {{
                            "qcc-company": {{
                                "url": "https://example.invalid/mcp",
                                "headers": {{"Authorization": "Bearer {secret}"}}
                            }}
                        }}
                    }}"#
                ),
            )
            .unwrap();
            let store = MemoryCredentialStore::default();
            let mgr = MarketplaceManager::with_store(store.clone());

            mgr.migrate_mcp_plaintext_secrets().unwrap();

            let stored = store
                .get(&mcp_secret_reference("qcc", "header", "QCC_API_KEY"))
                .unwrap();
            assert_eq!(stored.as_deref(), Some(secret.as_str()));
            let content = std::fs::read_to_string(&mcp_path).unwrap();
            assert!(!content.contains(&secret));
            // Migration observation: the plaintext Authorization header is removed wholesale and rewritten to env-var wiring.
            assert!(
                !content.contains("Authorization"),
                "migration should remove the plaintext Authorization header: {content}"
            );
            assert!(
                content.contains("\"bearer_token_env_var\": \"PINVOU3_MCP_SECRET_QCC_API_KEY\"")
            );
        });
    }

    #[test]
    fn migration_does_not_overwrite_existing_credential_but_cleans_file() {
        with_temp_home(|| {
            let old_secret = secret_value("old-qcc");
            let kept_secret = secret_value("kept-qcc");
            let mcp_path = crate::platform::paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(
                &mcp_path,
                format!(
                    r#"{{
                        "servers": {{
                            "qcc-company": {{
                                "url": "https://example.invalid/mcp",
                                "headers": {{"Authorization": "Bearer {old_secret}"}}
                            }}
                        }}
                    }}"#
                ),
            )
            .unwrap();
            let store = MemoryCredentialStore::default();
            store
                .set(
                    &mcp_secret_reference("qcc", "header", "QCC_API_KEY"),
                    &kept_secret,
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store.clone());

            mgr.migrate_mcp_plaintext_secrets().unwrap();

            // Skip observation: the existing credential keeps its original value, the file plaintext is cleaned up and rewritten to
            // env-var wiring (file plaintext cleared but the store not touched, i.e. the "skip override" branch).
            let stored = store
                .get(&mcp_secret_reference("qcc", "header", "QCC_API_KEY"))
                .unwrap();
            assert_eq!(stored.as_deref(), Some(kept_secret.as_str()));
            let content = std::fs::read_to_string(&mcp_path).unwrap();
            assert!(!content.contains(&old_secret));
            assert!(!content.contains(&kept_secret));
            assert!(
                !content.contains("Authorization"),
                "skip-override migration should also clean the plaintext header: {content}"
            );
            assert!(
                content.contains("\"bearer_token_env_var\": \"PINVOU3_MCP_SECRET_QCC_API_KEY\"")
            );
        });
    }

    /// Upload 来源的包卸载不再原位保留（旧语义会让卡片以"未安装"重现），改为整包
    /// 搬入回收站：`bundles/<id>/` 搬空、`available_tools` 不再出现、回收清单有记录。
    /// 来源查询必须先于 `store.remove` —— 此前先删登记再查恒 false，上传包目录被
    /// 误删（三轮评审数据丢失 bug）；fail-closed 口径不变（六轮评审 R1）。
    #[test]
    fn uninstall_upload_source_recycles_package_dir() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-tool",
                "Up",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install("up-tool", &std::collections::HashMap::new())
                .unwrap();
            // install 镜像写的来源是 Preset；覆盖为 Upload，模拟统一上传管线的登记。
            store::plant_installed_record(
                "up-tool",
                store::BundleSource::Upload("pkg.zip".to_string()),
            );

            let mcp_before = read_mcp_json();
            let error = mgr
                .uninstall_with_upload_preflight("up-tool", || {
                    Err::<(), String>("runtime_not_released".into())
                })
                .unwrap_err();
            assert_eq!(error, "runtime_not_released");
            assert_eq!(read_mcp_json(), mcp_before);
            assert!(mgr.installed_ids().contains(&"up-tool".to_string()));
            assert!(store::BundleStore::new().get("up-tool").unwrap().is_some());
            assert!(
                crate::platform::paths::bundles_root()
                    .join("up-tool/mcp/manifest.json")
                    .is_file()
            );
            assert!(recycle_bin::RecycleBin::new().list().unwrap().is_empty());

            mgr.uninstall("up-tool").unwrap();

            assert!(
                !mgr.installed_ids().contains(&"up-tool".to_string()),
                "卸载应移除 installed.json 登记"
            );
            assert!(
                !crate::platform::paths::bundles_root()
                    .join("up-tool")
                    .exists(),
                "Upload 卸载后包目录应搬离 bundles_root"
            );
            assert!(
                !mgr.available_tools().iter().any(|t| t.id == "up-tool"),
                "搬离后 available_tools 不应再出现该包"
            );
            let recycled = recycle_bin::RecycleBin::new().list().unwrap();
            assert_eq!(recycled.len(), 1, "回收清单应有记录");
            assert_eq!(recycled[0].id, "up-tool");
            assert_eq!(recycled[0].display_name, "pkg.zip");
            assert_eq!(recycled[0].kind, recycle_bin::KIND_MCP);
            assert!(
                crate::platform::paths::pinvou3_home()
                    .join("marketplace/recycle-bin/up-tool/mcp/manifest.json")
                    .is_file(),
                "包内容应完整保留在回收站"
            );
        });
    }

    /// Upload 组合包（mcp/ + skills/）卸载：整包回收，mcp/ 与 skills/ 完整保留在
    /// 回收站；命令层随后联动卸载 companion 技能时走 recycle-aware（目录已随包
    /// 回收，只清登记、不报错不误删）。
    #[test]
    fn uninstall_upload_bundle_recycles_mcp_and_skills() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-bundle",
                "UpBundle",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "companion_skills":["up-bundle-skill"]"#,
            );
            let skill_dir =
                crate::platform::paths::bundles_root().join("up-bundle/skills/up-bundle-skill");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                "---\nname: up-bundle-skill\n---\n",
            )
            .unwrap();
            let mgr = MarketplaceManager::new();
            mgr.install_upload(
                "up-bundle",
                store::BundleSource::Upload("bundle.zip".to_string()),
            )
            .unwrap();

            mgr.uninstall("up-bundle").unwrap();

            let recycle_root =
                crate::platform::paths::pinvou3_home().join("marketplace/recycle-bin/up-bundle");
            assert!(
                recycle_root.join("mcp/manifest.json").is_file(),
                "mcp/ 应完整保留在回收站"
            );
            assert!(
                recycle_root
                    .join("skills/up-bundle-skill/SKILL.md")
                    .is_file(),
                "skills/ 应完整保留在回收站"
            );
            let recycled = recycle_bin::RecycleBin::new().list().unwrap();
            assert_eq!(recycled[0].kind, recycle_bin::KIND_BUNDLE);

            // companion 联动卸载（commands::uninstall_marketplace_tool_sync 同路径）：
            // 包目录已不在 bundles_root，recycle-aware 只清登记、返回 Ok。
            crate::features::marketplace::skill_marketplace::SkillMarketplaceManager::new()
                .uninstall("up-bundle-skill")
                .expect("companion 技能随包回收后卸载应 recycle-aware 成功");
        });
    }

    /// 启动修复降级（mark_tool_uninstalled_locked，永久无效依赖的自愈卸载）与
    /// 普通卸载同语义：Upload 整包搬入回收站，companion 技能目录随整包搬离、
    /// 不被物理删除。此前修复路径漏接回收站 —— cleanup 对 companion 走技能卸载
    /// 的候选目录物理删除，销毁用户唯一副本的 skills 部分（review P1）。
    #[test]
    fn startup_repair_uninstall_recycles_upload_package() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-repair",
                "UpRepair",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "companion_skills":["up-repair-comp"]"#,
            );
            let skill_dir =
                crate::platform::paths::bundles_root().join("up-repair/skills/up-repair-comp");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                "---\nname: up-repair-comp\n---\n",
            )
            .unwrap();
            let mgr = MarketplaceManager::new();
            mgr.install_upload(
                "up-repair",
                store::BundleSource::Upload("repair.zip".to_string()),
            )
            .unwrap();

            let mut deferred_sweeps = Vec::new();
            mgr.mark_tool_uninstalled_locked("up-repair", &mut deferred_sweeps)
                .unwrap();

            assert!(
                !mgr.installed_ids().contains(&"up-repair".to_string()),
                "修复降级应移除 installed.json 登记"
            );
            assert!(
                !crate::platform::paths::bundles_root()
                    .join("up-repair")
                    .exists(),
                "Upload 包目录应随修复降级搬离 bundles_root"
            );
            let recycle_root =
                crate::platform::paths::pinvou3_home().join("marketplace/recycle-bin/up-repair");
            assert!(
                recycle_root.join("mcp/manifest.json").is_file(),
                "mcp/ 应完整保留在回收站"
            );
            assert!(
                recycle_root
                    .join("skills/up-repair-comp/SKILL.md")
                    .is_file(),
                "companion 技能应随整包保留在回收站，不得被物理删除"
            );
            let recycled = recycle_bin::RecycleBin::new().list().unwrap();
            assert_eq!(recycled.len(), 1, "回收清单应有记录");
            assert_eq!(recycled[0].kind, recycle_bin::KIND_BUNDLE);
            assert_eq!(recycled[0].display_name, "repair.zip");
        });
    }

    /// Startup-repair downgrade (non-Upload pack): the pack dir is not moved
    /// away and the companion dirs are still on disk — cleanup must take the
    /// physical-uninstall arm (the unavailable guard +
    /// `SkillMarketplaceManager::uninstall`, keeping the entries on failure),
    /// not a bare row strip: stripping only the rows would leave on-disk
    /// companion skills in an initialized DenyAll scope with zero consent.
    #[test]
    fn startup_repair_downgrade_physically_uninstalls_preset_companions() {
        use crate::features::marketplace::ConnectorScope;
        use crate::features::marketplace::scope::{
            load_disabled_bundles_for, save_disabled_bundles_for,
        };
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "preset-repair",
                "PresetRepair",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "companion_skills":["preset-repair-comp"]"#,
            );
            let skill_dir = crate::platform::paths::bundles_root()
                .join("preset-repair/skills/preset-repair-comp");
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                "---\nname: preset-repair-comp\n---\n",
            )
            .unwrap();
            store::plant_installed_record("preset-repair", store::BundleSource::Preset);
            write_installed_ids(&["preset-repair".to_string()]);
            save_disabled_bundles_for(
                ConnectorScope::Plain,
                &[
                    "preset-repair".to_string(),
                    "preset-repair-comp".to_string(),
                ],
            )
            .unwrap();

            let mgr = MarketplaceManager::new();
            // The downgrade collects the companion sweep under the caller's
            // write transaction; the physical teardown runs after its guard
            // drops (R4-1) — run the collected sweep here.
            let mut deferred_sweeps = Vec::new();
            mgr.mark_tool_uninstalled_locked("preset-repair", &mut deferred_sweeps)
                .unwrap();
            mgr.teardown_deferred_companion_skills(deferred_sweeps);

            assert!(
                !skill_dir.exists(),
                "a non-Upload downgrade's companion skill must be physically uninstalled, not left on disk behind a stripped row (zero consent)"
            );
            let disabled = load_disabled_bundles_for(ConnectorScope::Plain);
            assert!(
                !disabled.contains(&"preset-repair".to_string()),
                "the owner row must be stripped by the successful uninstall"
            );
            assert!(
                !disabled.contains(&"preset-repair-comp".to_string()),
                "the companion row must be stripped by the successful uninstall"
            );
            assert!(!mgr.installed_ids().contains(&"preset-repair".to_string()));
        });
    }

    /// 恢复管线（无 secrets 的 Upload MCP 包）：卸载进回收站 → restore 搬回
    /// `bundles/<id>/` → 登记重建（source=Upload、保留原 installed_at）→ MCP 重新
    /// 供给（installed.json + mcp.json）→ 回收清单清空。
    #[test]
    fn restore_recycled_upload_package_reinstalls_mcp() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-re",
                "Up",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            // 统一上传管线总会落盘 plugin.json（原声明或派生副本）
            std::fs::write(
                crate::platform::paths::bundles_root()
                    .join("up-re")
                    .join("plugin.json"),
                r#"{"manifest_version":1,"id":"up-re","name":"Up"}"#,
            )
            .unwrap();
            let mgr = MarketplaceManager::new();
            mgr.install_upload("up-re", store::BundleSource::Upload("pkg.zip".to_string()))
                .unwrap();
            let first_installed_at = store::BundleStore::new()
                .get("up-re")
                .unwrap()
                .unwrap()
                .installed_at;

            mgr.uninstall("up-re").unwrap();
            assert!(
                !crate::platform::paths::bundles_root()
                    .join("up-re")
                    .exists()
            );

            let result = recycle_bin::restore_plugin("up-re").unwrap();
            assert!(
                !result.credentials_required,
                "无 secrets 的包不应要求重填凭据"
            );

            assert!(
                crate::platform::paths::bundles_root()
                    .join("up-re/mcp/manifest.json")
                    .is_file(),
                "恢复后目录应回到 bundles/<id>/"
            );
            assert!(
                mgr.installed_ids().contains(&"up-re".to_string()),
                "MCP 应重新供给到 installed.json"
            );
            assert!(
                read_mcp_json()["servers"].get("up-re").is_some(),
                "MCP 应重新写回 mcp.json"
            );
            let record = store::BundleStore::new()
                .get("up-re")
                .unwrap()
                .expect("登记应重建");
            assert!(record.installed);
            assert_eq!(
                record.source,
                store::BundleSource::Upload("pkg.zip".to_string())
            );
            assert_eq!(
                record.installed_at, first_installed_at,
                "原 installed_at 应保留"
            );
            assert!(recycle_bin::RecycleBin::new().list().unwrap().is_empty());
        });
    }

    /// 恢复管线（声明 secrets 的 Upload MCP 包）：凭据卸载时已删，install 缺凭据
    /// 必失败 —— restore 跳过 MCP 供给、恢复目录与登记，返回 credentials_required
    /// 提示前端引导重填（重填走 install 幂等补齐 mcp.json/installed.json）。
    #[test]
    fn restore_recycled_package_with_secrets_flags_credentials_required() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-secret",
                "UpSecret",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"UP_SECRET_KEY","provider":"up","required":true}]"#,
            );
            let store = MemoryCredentialStore::default();
            store
                .set(
                    &mcp_secret_reference("up-secret", "env", "UP_SECRET_KEY"),
                    &secret_value("up"),
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store.clone());
            mgr.install_upload(
                "up-secret",
                store::BundleSource::Upload("secret.zip".to_string()),
            )
            .unwrap();

            mgr.uninstall("up-secret").unwrap();
            assert_eq!(
                store
                    .get(&mcp_secret_reference("up-secret", "env", "UP_SECRET_KEY"))
                    .unwrap(),
                None,
                "卸载应删除 secrets"
            );

            let result = recycle_bin::restore_plugin("up-secret").unwrap();
            assert!(
                result.credentials_required,
                "声明 secrets 的包恢复应提示重填凭据"
            );
            assert!(
                crate::platform::paths::bundles_root()
                    .join("up-secret/mcp/manifest.json")
                    .is_file(),
                "目录应搬回"
            );
            let record = store::BundleStore::new()
                .get("up-secret")
                .unwrap()
                .expect("登记应重建");
            assert!(record.installed, "登记应恢复为已安装");
            assert!(
                !MarketplaceManager::new()
                    .installed_ids()
                    .contains(&"up-secret".to_string()),
                "缺凭据时跳过 MCP 供给（不写 installed.json，避免半安装态）"
            );
        });
    }

    /// Round-4 review MAJOR-1c: a manifest whose ONLY secret channel is a
    /// sensitive-named non-secret `config_fields` key is a secret channel to
    /// the builders and the credential rule, so the recycle-restore supply
    /// gate must route it the same way — previously
    /// `manifest_secret_targets` enumerated `field.secret` alone, the gate
    /// passed as "no secrets", and the supply ran into an entry the rule
    /// could never see. Red on the pre-fix tree (the widened refusal inside
    /// the supply turns the restore into an error there).
    #[test]
    fn restore_recycled_sensitive_named_config_field_flags_credentials_required() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "sn-rec",
                "SnRec",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"MY_API_KEY","label":"key","required":true,"target":"env","secret":false}
                    ]"#,
            );
            let store = MemoryCredentialStore::default();
            store
                .set(
                    &mcp_secret_reference("sn-rec", "env", "MY_API_KEY"),
                    &secret_value("sn"),
                )
                .unwrap();
            let mgr = MarketplaceManager::with_store(store.clone());
            // Upload-source install (empty user_config): the store fallback
            // wires the key, exactly like the secret_env package above — and
            // an Upload uninstall recycles the whole package, which is the
            // flow this gate guards.
            mgr.install_upload(
                "sn-rec",
                store::BundleSource::Upload("sn-rec.zip".to_string()),
            )
            .unwrap();

            mgr.uninstall("sn-rec").unwrap();
            assert_eq!(
                store
                    .get(&mcp_secret_reference("sn-rec", "env", "MY_API_KEY"))
                    .unwrap(),
                None,
                "uninstall must delete the sensitive-named field's stored credential"
            );

            let result = recycle_bin::restore_plugin("sn-rec").unwrap();
            assert!(
                result.credentials_required,
                "the sensitive-named channel must flag credentials required"
            );
            assert!(
                !MarketplaceManager::new()
                    .installed_ids()
                    .contains(&"sn-rec".to_string()),
                "缺凭据时跳过 MCP 供给（不写 installed.json，避免半安装态）"
            );
        });
    }

    /// 上传/导入路径禁用 pip 自动安装（供应链安全）：`install_upload` 遇非空
    /// `pip_dependencies` 不执行 pip install（若执行，不存在的包名会让安装失败），
    /// 只提示用户自行安装，供给照常完成。
    #[test]
    fn install_upload_skips_pip_auto_install() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-pip",
                "Up",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "pip_dependencies":["pinvou3-nonexistent-pkg-xyz"]"#,
            );
            let mgr = MarketplaceManager::new();

            mgr.install_upload(
                "up-pip",
                store::BundleSource::Upload("up-pip.zip".to_string()),
            )
            .unwrap();

            let mcp = read_mcp_json();
            assert!(
                mcp["servers"].get("up-pip").is_some(),
                "跳过 pip 后供给应照常写入 mcp.json"
            );
            assert!(mgr.installed_ids().contains(&"up-pip".to_string()));
        });
    }

    /// Windows 内置解释器使用隔离环境，普通商店重装不能把上传 manifest 的任意
    /// `pip_dependencies` 当作可信下载指令。首次上传仍只告警并完成供给；卸载后从
    /// 卡片普通重装时必须明确拒绝，避免再次产生“安装成功但 import 必然失败”。
    /// 回归重点：拒绝发生在登记写入之前，installed.json 与 mcp.json 两个登记面
    /// 都不得留下幽灵条目。双臂均入 CI：Linux rust-test 跑 warn-skip 臂（重装
    /// 成功且两个登记面都必须重建，幽灵断言的镜像面），windows-rust-test
    /// regression leg 经
    /// `features::marketplace::tests::reinstall_upload_with_unlocked_pip_dependencies_contract`
    /// 过滤器跑拒绝臂（过滤器有 0-match 守卫，改名不会静默空跑）。
    #[test]
    fn reinstall_upload_with_unlocked_pip_dependencies_contract() {
        with_temp_home(|| {
            write_tool_manifest(
                "up-pip-reinstall",
                r#"{
                    "id":"up-pip-reinstall","name":"Up","description":"d","version":"1","icon":"x","category":"c",
                    "mcp_tools":[],"command":"python","args":["server.py"],
                    "pip_dependencies":["pinvou3-nonexistent-pkg-xyz"]
                }"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install_upload(
                "up-pip-reinstall",
                store::BundleSource::Upload("up-pip-reinstall.zip".to_string()),
            )
            .unwrap();
            mgr.uninstall("up-pip-reinstall").unwrap();
            // Upload 卸载 = 整包进回收站（回收站契约），重装前先取回目录；
            // 登记由下方 install 重建。
            recycle_bin::RecycleBin::new()
                .take_back("up-pip-reinstall")
                .unwrap();
            // 全局 pip stub 的失败安全阀：若本测试在 set 与 take 之间断言失败，
            // Drop 会把 stub 清零，避免陈旧的合成结果泄漏给同一测试二进制里
            // 后续真正会调 pip 的测试（CI 单线程串行，泄漏会表现为误导性连锁红）。
            struct ResetPipStubOnDrop;
            impl Drop for ResetPipStubOnDrop {
                fn drop(&mut self) {
                    connectors::set_next_pip_install_result_for_test(0);
                }
            }
            let _reset_pip_stub = ResetPipStubOnDrop;
            // 保险：万一 fail-closed 门禁回归，拦截真实 pip 子进程（不触网）。
            connectors::set_next_pip_install_result_for_test(1);

            let reinstall = mgr.install("up-pip-reinstall", &std::collections::HashMap::new());
            // Runtime check (capabilities::is_windows)：与
            // untrusted_upload_dependencies_* 同款，维持架构守卫的
            // rust_target_cfg_outside_adapter 零基线。
            if crate::platform::capabilities::is_windows() {
                let error = reinstall.unwrap_err();
                assert!(error.contains("未经过 Windows 可验证依赖锁"), "{error}");
                assert!(
                    !mgr.installed_ids()
                        .contains(&"up-pip-reinstall".to_string()),
                    "拒绝重装不得在 installed.json 留下幽灵注册"
                );
                assert!(
                    read_mcp_json()["servers"].get("up-pip-reinstall").is_none(),
                    "拒绝重装不得在 mcp.json 留下幽灵 server 条目"
                );
            } else {
                // warn-skip 臂：重装成功，且登记必须被重建。
                reinstall.unwrap();
                assert!(
                    mgr.installed_ids()
                        .contains(&"up-pip-reinstall".to_string()),
                    "warn-skip 重装必须重建 installed.json 登记"
                );
                assert!(
                    read_mcp_json()["servers"].get("up-pip-reinstall").is_some(),
                    "warn-skip 重装必须重建 mcp.json server 条目"
                );
            }
            assert_eq!(
                connectors::take_pending_pip_install_result_for_test(),
                1,
                "untrusted pip declaration must never reach pip"
            );
        });
    }

    /// 回归（六轮评审 R1）：手写自定义 MCP（migrate_custom_mcp_layout 从旧布局
    /// 强迁、无 plugin.json、install 镜像登记为 Preset）卸载必须保留
    /// `bundles/<id>/` 目录 —— 内嵌目录无对应 spec，删除即丢失用户唯一副本。
    #[test]
    fn uninstall_custom_migrated_mcp_keeps_package_dir() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "custom-migrated",
                "Custom",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install("custom-migrated", &std::collections::HashMap::new())
                .unwrap();
            assert_eq!(
                store::BundleStore::new()
                    .get("custom-migrated")
                    .unwrap()
                    .unwrap()
                    .source,
                store::BundleSource::Preset,
                "无 plugin.json 的自定义包镜像来源应为 Preset"
            );

            mgr.uninstall("custom-migrated").unwrap();

            assert!(
                !mgr.installed_ids().contains(&"custom-migrated".to_string()),
                "卸载应移除 installed.json 登记"
            );
            assert!(
                crate::platform::paths::bundles_root()
                    .join("custom-migrated")
                    .join("mcp")
                    .join("manifest.json")
                    .is_file(),
                "自定义迁移 MCP 卸载后包目录应保留"
            );
        });
    }

    /// 回归（六轮评审 R1）：bundles.json 里无记录（旧版本安装/登记丢失）的自定
    /// 义包同样不可删目录 —— 无记录不等于可重释放。
    #[test]
    fn uninstall_custom_mcp_without_record_keeps_package_dir() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "custom-norec",
                "Custom",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install("custom-norec", &std::collections::HashMap::new())
                .unwrap();
            // 模拟登记丢失：卸载前删掉 bundles.json 记录。
            store::BundleStore::new().remove("custom-norec").unwrap();

            mgr.uninstall("custom-norec").unwrap();

            assert!(
                crate::platform::paths::bundles_root()
                    .join("custom-norec")
                    .join("mcp")
                    .join("manifest.json")
                    .is_file(),
                "无记录的自定义包卸载后目录应保留"
            );
        });
    }

    /// 回归（六轮评审 R1）：内嵌预置包（内嵌目录有 spec，启动/重装可重释放）
    /// 卸载仍删目录 —— 新判定只收窄删除面，不放松预置包清理。
    #[test]
    fn uninstall_embedded_preset_removes_package_dir() {
        with_temp_home(|| {
            let mgr = MarketplaceManager::new();
            mgr.install("obsidian", &std::collections::HashMap::new())
                .unwrap();
            let pkg_dir = crate::platform::paths::bundles_root().join("obsidian");
            assert!(
                pkg_dir.join("mcp").join("manifest.json").is_file(),
                "内嵌预置安装后应释放 mcp/ 目录"
            );

            mgr.uninstall("obsidian").unwrap();

            assert!(!pkg_dir.exists(), "内嵌预置卸载后包目录应删除");
        });
    }

    /// 回归（六轮评审 R1 fail-closed）：bundles.json 损坏读不出时，卸载不得按
    /// 「非 Upload」照删目录 —— 读失败视为可能 Upload，保留目录。
    #[test]
    fn uninstall_with_corrupted_bundles_json_keeps_package_dir() {
        with_temp_home(|| {
            let mgr = MarketplaceManager::new();
            mgr.install("obsidian", &std::collections::HashMap::new())
                .unwrap();
            let pkg_dir = crate::platform::paths::bundles_root().join("obsidian");
            assert!(pkg_dir.join("mcp").join("manifest.json").is_file());
            // 损坏 bundles.json（load_locked 解析失败 fail loud）。
            std::fs::write(
                crate::platform::paths::pinvou3_home()
                    .join("marketplace")
                    .join("bundles.json"),
                b"{ not json",
            )
            .unwrap();

            mgr.uninstall("obsidian").unwrap();

            assert!(
                pkg_dir.join("mcp").join("manifest.json").is_file(),
                "bundles.json 读失败时卸载应保留目录（fail-closed）"
            );
        });
    }

    /// M2：Upload 包卸载先做回收 preflight —— 回收站目标被同 id 残留占用时，
    /// 卸载在拆任何供给面之前 fail loud：installed.json / mcp.json / keyring
    /// secrets / bundles.json 登记 / 包目录全部原样保留（此前回收失败只回写
    /// bundles.json，造成「显示已安装、实际未供给」）。
    #[test]
    fn uninstall_upload_recycle_preflight_failure_leaves_everything_untouched() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-guard",
                "UpGuard",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"UP_GUARD_KEY","provider":"up","required":true}]"#,
            );
            let cred = MemoryCredentialStore::default();
            cred.set(
                &mcp_secret_reference("up-guard", "env", "UP_GUARD_KEY"),
                &secret_value("up"),
            )
            .unwrap();
            let mgr = MarketplaceManager::with_store(cred.clone());
            mgr.install_upload(
                "up-guard",
                store::BundleSource::Upload("guard.zip".to_string()),
            )
            .unwrap();
            // 同 id 回收站目标残留 → preflight 拒绝覆盖。
            let occupied =
                crate::platform::paths::pinvou3_home().join("marketplace/recycle-bin/up-guard");
            std::fs::create_dir_all(&occupied).unwrap();

            let err = mgr.uninstall("up-guard").unwrap_err();
            assert!(err.contains("回收站"), "报错应指向回收站不可用: {err}");

            assert!(
                mgr.installed_ids().contains(&"up-guard".to_string()),
                "installed.json 应原样保留"
            );
            assert!(
                read_mcp_json()["servers"].get("up-guard").is_some(),
                "mcp.json 供给条目应原样保留"
            );
            assert!(
                cred.get(&mcp_secret_reference("up-guard", "env", "UP_GUARD_KEY"))
                    .unwrap()
                    .is_some(),
                "secrets 应原样保留（回收失败不删凭据）"
            );
            assert!(
                store::BundleStore::new().get("up-guard").unwrap().is_some(),
                "bundles.json 登记应原样保留"
            );
            assert!(
                crate::platform::paths::bundles_root()
                    .join("up-guard/mcp/manifest.json")
                    .is_file(),
                "包目录应原样保留在 bundles_root"
            );
            assert!(
                recycle_bin::RecycleBin::new().list().unwrap().is_empty(),
                "不得产生孤儿清单条目"
            );
            // install 期间 resolve_secret_placeholder 灌进进程 env 的占位变量手动清理
            // （with_temp_home 只恢复固定几个，本用例因卸载中止不会走 secrets 删除）。
            // SAFETY: ENV_LOCK held by with_temp_home for the whole closure;
            // removing this resolver-seeded placeholder var is serialized
            // with every other env-mutating test in the crate.
            unsafe { std::env::remove_var("PINVOU3_MCP_SECRET_UP_GUARD_KEY") };
        });
    }

    /// M2 并发守护：同一 Upload 包卸载成功后再次卸载（并发后到者经
    /// MARKETPLACE_TRANSACTION_LOCK 串行化后的形态）—— 不得复活 bundles.json
    /// 登记 / 供给面，返回 Ok 且回收站清单不变。
    #[test]
    fn uninstall_already_recycled_upload_package_does_not_resurrect_record() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-twice",
                "UpTwice",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install_upload(
                "up-twice",
                store::BundleSource::Upload("twice.zip".to_string()),
            )
            .unwrap();
            mgr.uninstall("up-twice").unwrap();
            assert_eq!(recycle_bin::RecycleBin::new().list().unwrap().len(), 1);

            // 并发后到者（锁串行后的第二次调用）：登记已被先到者删除并回收。
            mgr.uninstall("up-twice").unwrap();

            assert!(
                store::BundleStore::new().get("up-twice").unwrap().is_none(),
                "不得复活 bundles.json 登记"
            );
            assert!(
                !mgr.installed_ids().contains(&"up-twice".to_string()),
                "不得复活 installed.json 登记"
            );
            assert!(
                read_mcp_json()["servers"].get("up-twice").is_none(),
                "不得复活 mcp.json 供给条目"
            );
            assert_eq!(
                recycle_bin::RecycleBin::new().list().unwrap().len(),
                1,
                "不得重复回收/改写清单"
            );
        });
    }

    /// M4：list_tools 的 source 填充 —— Upload 登记 = "upload"（卸载进回收站），
    /// Preset 登记（市场预置/手写自定义 MCP 迁移）= "preset"（卸载保留目录），
    /// 无记录的内置市场条目 = "builtin"。前端据此区分卸载文案，不再把自定义 MCP
    /// 卸载谎报为「已移入回收站」。
    #[test]
    fn list_tools_fills_source_from_bundle_records() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "up-src",
                "UpSrc",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            write_tool_manifest_fixture(
                "custom-src",
                "CustomSrc",
                r#""mcp_tools":[],"command":"python","args":["server.py"]"#,
            );
            let mgr = MarketplaceManager::new();
            mgr.install_upload("up-src", store::BundleSource::Upload("src.zip".to_string()))
                .unwrap();
            // 无 plugin.json 的自定义包：install 镜像登记为 Preset
            mgr.install("custom-src", &std::collections::HashMap::new())
                .unwrap();

            let tools = mgr.list_tools();
            let source_of = |id: &str| tools.iter().find(|t| t.id == id).map(|t| t.source.as_str());
            assert_eq!(source_of("up-src"), Some("upload"), "Upload 登记 → upload");
            assert_eq!(
                source_of("custom-src"),
                Some("preset"),
                "Preset 登记（自定义迁移 MCP）→ preset"
            );
            assert_eq!(
                source_of("obsidian"),
                Some("builtin"),
                "无记录的内置市场条目 → builtin"
            );
            // exportable 与 export_installed_plugin 的拒绝口径一致：预置目录包
            // 不可导出（zip 无法重新导入），上传包 / 迁移登记的手写自定义 MCP 可导出。
            let exportable_of = |id: &str| tools.iter().find(|t| t.id == id).map(|t| t.exportable);
            assert!(!exportable_of("obsidian").unwrap(), "预置目录包 → 不可导出");
            assert!(exportable_of("up-src").unwrap(), "上传包 → 可导出");
            assert!(
                exportable_of("custom-src").unwrap(),
                "迁移登记的手写自定义 MCP → 可导出"
            );

            // serde 契约：字段名 `source`，取值为三值字符串。
            let value =
                serde_json::to_value(tools.iter().find(|t| t.id == "up-src").unwrap()).unwrap();
            assert_eq!(value["source"], serde_json::json!("upload"));
            assert_eq!(value["exportable"], serde_json::json!(true));
        });
    }

    /// M4 兼容：旧数据缺 source 字段时反序列化默认 "builtin"（前端按非上传
    /// 处理 —— 宁可少提示「移入回收站」，不说谎）。
    #[test]
    fn tool_info_source_defaults_to_builtin_when_absent() {
        let info: MarketplaceToolInfo = serde_json::from_str(
            r#"{"id":"x","name":"n","description":"d","version":"1","installed":false}"#,
        )
        .unwrap();
        assert_eq!(info.source, "builtin");
        assert!(
            info.exportable,
            "旧数据缺 exportable 字段时默认可导出（与导入/回收站导出通道既有行为一致）"
        );
    }

    /// One fault-parameterized credential-store fake for the
    /// reconcile/resync/bearer-fault tests: every fault is opt-in, so each
    /// test states only the fault it pins (a defaulted field means the inner
    /// store answers unchanged). The fault message texts are part of the
    /// pinned semantics — the install/resync errors below match on them.
    struct FaultCredentialStore {
        inner: MemoryCredentialStore,
        /// `get` faults with "keyring unavailable (simulated)" while this flag
        /// is set — cleared mid-test to model the transiently locked keyring
        /// healing (an always-set flag is a persistent fault).
        fail_reads: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
        /// `get` faults with the same message for references whose account
        /// starts with this prefix (the mid-rebuild per-tool fault).
        fail_reads_prefix: Option<&'static str>,
        /// `get` faults with "fallback store read failed (simulated)" on every
        /// read — a REAL fault under the active file fallback, never
        /// tolerable as an undeterminable miss.
        fallback_read_fault: bool,
        /// `set` faults with "fallback store write failed (simulated)" for
        /// exactly these values (an isolated write fault on one rebind).
        fail_write_values: &'static [&'static str],
        /// `os_keyring_unreachable` reports this flag's value (the
        /// file-fallback classification); `None` keeps the trait default,
        /// false.
        keyring_unreachable: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    }

    impl Default for FaultCredentialStore {
        fn default() -> Self {
            Self {
                inner: MemoryCredentialStore::default(),
                fail_reads: None,
                fail_reads_prefix: None,
                fallback_read_fault: false,
                fail_write_values: &[],
                keyring_unreachable: None,
            }
        }
    }

    impl FaultCredentialStore {
        /// A flag that is never cleared: models a fault the test never heals.
        fn always_flag() -> std::sync::Arc<std::sync::atomic::AtomicBool> {
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))
        }
    }

    impl CredentialStore for FaultCredentialStore {
        fn get(&self, reference: &CredentialReference) -> Result<Option<String>, CredentialError> {
            if let Some(flag) = &self.fail_reads {
                if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    return Err(CredentialError::new("keyring unavailable (simulated)"));
                }
            }
            if let Some(prefix) = self.fail_reads_prefix {
                if reference.account.starts_with(prefix) {
                    return Err(CredentialError::new("keyring unavailable (simulated)"));
                }
            }
            if self.fallback_read_fault {
                return Err(CredentialError::new(
                    "fallback store read failed (simulated)",
                ));
            }
            self.inner.get(reference)
        }
        fn set(&self, reference: &CredentialReference, value: &str) -> Result<(), CredentialError> {
            if self.fail_write_values.contains(&value) {
                return Err(CredentialError::new(
                    "fallback store write failed (simulated)",
                ));
            }
            self.inner.set(reference, value)
        }
        fn delete(&self, reference: &CredentialReference) -> Result<(), CredentialError> {
            self.inner.delete(reference)
        }
        fn os_keyring_unreachable(&self, _reference: &CredentialReference) -> bool {
            self.keyring_unreachable
                .as_ref()
                .map(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
                .unwrap_or(false)
        }
    }

    /// A credential-store read failure during a restore must NOT be degraded
    /// into a success action backed by an entry without its credential wiring:
    /// the restore is skipped (and retried on the next startup), and once the
    /// store recovers the same startup reconcile restores the full entry
    /// including the wiring. Baking the transient fault in would be permanent —
    /// healthy entries are never re-examined.
    #[test]
    fn restore_retries_on_credential_store_failure_and_heals_next_startup() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "st-x",
                "st-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"st-remote","url":"https://st.example.com/mcp"}],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"ST_KEY","provider":"st","required":true}]"#,
            );
            write_installed_ids(&["st-x".to_string()]);
            let fail_reads = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                fail_reads: Some(fail_reads.clone()),
                ..Default::default()
            });
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("st-x", "header", "ST_KEY"),
                    "stored-token",
                )
                .unwrap();

            // Phase 1: locked keyring at startup — the tool is skipped with a
            // note, zero writes (mcp.json may not even exist yet).
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("remote entry reconciliation skipped")
                    && actions[0].contains("inaccessible"),
                "a store failure must surface as a skip note: {actions:?}"
            );
            let servers = std::fs::read_to_string(paths::mcp_config_path())
                .ok()
                .and_then(|content| serde_json::from_str::<serde_json::Value>(&content).ok())
                .and_then(|mcp| mcp["servers"].as_object().cloned())
                .unwrap_or_default();
            assert!(
                !servers.contains_key("st-remote"),
                "a store failure must not write an unwired entry: {servers:?}"
            );

            // Phase 2: the keyring recovered — the next startup heals the entry
            // with its credential wiring.
            fail_reads.store(false, std::sync::atomic::Ordering::SeqCst);
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'st-x': restored missing remote entry 'st-remote'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["st-remote"];
            assert_eq!(
                entry["bearer_token_env_var"],
                serde_json::Value::String(mcp_secret_env_var("ST_KEY")),
                "the healed store must yield full credential wiring: {entry}"
            );
        });
    }

    /// A local tool whose secret lives in a secret `config_fields` entry
    /// (target `env`) must get that channel re-derived from the credential
    /// store on a startup rebuild — it is the last channel without store
    /// re-derivation, and the rebuild's empty user config would otherwise
    /// silently drop the wiring.
    #[test]
    fn reconcile_restores_secret_config_field_from_credential_store() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cfe-x",
                "cfe-x",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"CFE_API_KEY","label":"key","required":true,"target":"env","secret":true}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("cfe-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["cfe-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("cfe-x", "env", "CFE_API_KEY"),
                    "stored-env-token",
                )
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'cfe-x': restored missing mcp.json entry".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["cfe-x"];
            assert_eq!(
                entry["env"]["CFE_API_KEY"],
                serde_json::Value::String("${PINVOU3_MCP_SECRET_CFE_API_KEY}".to_string()),
                "the secret config_field channel must be re-derived from the store: {entry}"
            );

            // Idempotent: the second run writes nothing.
            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// An unparseable mcp.json must not be reset by the reconcile's own
    /// writers: the file is backed up, every entry is left untouched, and the
    /// outcome lands in the action list. Resetting here would destroy custom
    /// entries and preserved user fields — the exact parse-failure drift this
    /// reconcile exists to heal.
    #[test]
    fn reconcile_unparseable_mcp_json_is_backed_up_and_untouched() {
        with_temp_home(|| {
            write_local_tool_fixture("corrupt-x", false);
            write_local_tool_fixture("corrupt-y", false);
            write_installed_ids(&["corrupt-x".to_string(), "corrupt-y".to_string()]);
            let mcp_path = seed_corrupt_mcp_json();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions.len(),
                1,
                "one boot-level note, not one note per tool: {actions:?}"
            );
            assert!(
                actions[0].contains("mcp.json is unparseable") && actions[0].contains("backed up"),
                "{actions:?}"
            );

            // The corrupt file survives byte-for-byte and a backup copy exists;
            // nothing may be written onto a reset skeleton.
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                CORRUPT_MCP_JSON.as_bytes()
            );
            let backup = quarantine_backups(&mcp_path, ".corrupt.")
                .into_iter()
                .next()
                .expect("a corrupt-file backup must exist");
            assert_eq!(std::fs::read(&backup).unwrap(), CORRUPT_MCP_JSON.as_bytes());
        });
    }

    /// A local manifest with an empty command can never launch (the healthy
    /// check requires a non-empty command), so the rebuild must refuse instead
    /// of rewriting the identical dead entry on every startup.
    #[test]
    fn reconcile_refuses_empty_manifest_command() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "empty-x",
                "empty-x",
                r#""mcp_tools":[],"command":"","args":[]"#,
            );
            write_installed_ids(&["empty-x".to_string()]);
            seed_mcp_json(serde_json::json!({ "empty-x": { "command": "" } }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("not rebuilt")
                    && actions[0].contains("manifest command is empty"),
                "{actions:?}"
            );
            // Convergence: the dead entry is left untouched, not rewritten.
            let mcp_path = paths::mcp_config_path();
            let before = std::fs::read(&mcp_path).unwrap();
            assert_eq!(manager.reconcile_installed_mcp_entries().unwrap().len(), 1);
            assert_eq!(std::fs::read(&mcp_path).unwrap(), before);
        });
    }

    /// The probe-fallback regression: when the OS keyring is unreachable at
    /// startup, a stored credential reads as a plain miss through the file
    /// fallback. Classifying that miss as "absent" would write an unwired
    /// entry that no later startup repairs (the remote matcher ignores
    /// credential fields); it must skip the restore instead, and the next
    /// startup — keyring reachable again — heals the entry with full wiring.
    #[test]
    fn restore_retries_while_os_keyring_falls_back_and_heals_when_reachable() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "fb-x",
                "fb-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"fb-remote","url":"https://fb.example.com/mcp"}],
                    "secret_headers":[{"header":"Authorization","scheme":"Bearer","source_key":"FB_KEY","provider":"fb","required":true}]"#,
            );
            write_installed_ids(&["fb-x".to_string()]);
            let fallback_active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                keyring_unreachable: Some(fallback_active.clone()),
                ..Default::default()
            });

            // Phase 1: keyring unreachable at startup — the credential lives
            // in the OS keyring, so the file fallback reads a plain miss.
            // The tool must be skipped with a note, zero writes (mcp.json may
            // not even exist yet).
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("reconciliation skipped"),
                "the fallback miss must fail the restore as a store error: {actions:?}"
            );
            assert!(
                !paths::mcp_config_path().exists(),
                "no unwired entry may be written while the keyring is unreachable"
            );

            // Phase 2: keyring reachable again (the credential is readable
            // through it) — the entry is restored with its full wiring.
            fallback_active.store(false, std::sync::atomic::Ordering::SeqCst);
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("fb-x", "header", "FB_KEY"),
                    "stored-token",
                )
                .unwrap();
            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'fb-x': restored missing remote entry 'fb-remote'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["fb-remote"];
            assert_eq!(
                entry["bearer_token_env_var"],
                serde_json::Value::String(mcp_secret_env_var("FB_KEY")),
                "the healed keyring must yield full credential wiring: {entry}"
            );
        });
    }

    /// An uninstall must refuse to rewrite an unparseable mcp.json: the boot
    /// retired-tool cleanup and the Python-repair downgrade both route through
    /// `uninstall`, and a reset there would destroy the file before (cleanup)
    /// or despite (downgrade) the reconcile's backup — the exact data loss the
    /// corrupt-file contract exists to prevent. The uninstall rolls back
    /// instead and the bytes survive untouched.
    #[test]
    fn uninstall_refuses_to_reset_a_corrupt_mcp_json() {
        with_temp_home(|| {
            write_local_tool_fixture("corrupt-u", false);
            write_installed_ids(&["corrupt-u".to_string()]);
            let mcp_path = seed_corrupt_mcp_json();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let error = manager.uninstall("corrupt-u").unwrap_err();
            assert!(
                error.contains("mcp.json is unparseable"),
                "the uninstall must refuse with an actionable error: {error}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                CORRUPT_MCP_JSON.as_bytes(),
                "the uninstall must not touch the corrupt file"
            );
            let installed: Vec<String> = serde_json::from_str(
                &std::fs::read_to_string(
                    paths::pinvou3_home()
                        .join("marketplace")
                        .join("installed.json"),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(
                installed,
                vec!["corrupt-u".to_string()],
                "the rolled-back uninstall must leave the registry unchanged"
            );
        });
    }

    /// The UI install writer must refuse an unparseable mcp.json the same way:
    /// an install that silently reset the file would destroy custom entries
    /// during exactly the window the timeline note tells the user to fix it.
    #[test]
    fn install_writer_refuses_to_reset_a_corrupt_mcp_json() {
        with_temp_home(|| {
            write_local_tool_fixture("corrupt-i", false);
            let mcp_path = seed_corrupt_mcp_json();

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let manifest = manager.load_manifest("corrupt-i").unwrap();
            let error = manager
                .add_to_mcp_json(
                    &manifest,
                    &std::collections::HashMap::new(),
                    &mcp_catalog::package_mcp_dir("corrupt-i"),
                    None,
                )
                .unwrap_err();
            assert!(
                error.contains("mcp.json is unparseable"),
                "the install writer must refuse with an actionable error: {error}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                CORRUPT_MCP_JSON.as_bytes(),
                "the install writer must not touch the corrupt file"
            );
        });
    }

    /// A rebuild re-derives env from the manifest and the credential store;
    /// install-time (or hand-edited) env values outside those sources are
    /// gone. The success note must say so — naming keys, never values —
    /// instead of reporting an unqualified success.
    #[test]
    fn rebuild_notes_dropped_install_time_env_keys() {
        with_temp_home(|| {
            write_local_tool_fixture("env-x", false);
            write_installed_ids(&["env-x".to_string()]);
            // A nonexistent target under the test home stays nonexistent on
            // every platform, so dead-target handling is identical on Windows.
            let dead_command = paths::pinvou3_home().join("x").join("w.py");
            seed_mcp_json(serde_json::json!({
                "env-x": {
                    "command": dead_command,
                    "args": [],
                    "env": {"MY_INSTALL_TIME_VAR": "install-input", "KEEP_MANIFEST_VAR": "m"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("rebuilt mcp.json entry")
                    && actions[0].contains("MY_INSTALL_TIME_VAR")
                    && actions[0].contains("not preserved"),
                "the rebuild note must disclose the dropped env key: {actions:?}"
            );
            assert!(
                !actions[0].contains("install-input"),
                "the note must never carry the dropped value: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["env-x"];
            assert!(
                entry["env"].get("MY_INSTALL_TIME_VAR").is_none(),
                "the dropped key must actually be gone: {entry}"
            );
        });
    }

    /// An OPTIONAL secret config field (the qcc shape) with no stored
    /// credential is a legitimate outcome, not a degraded restore: the note
    /// must not send an OAuth-only user hunting for a key they never needed
    /// — and under the fallback it would be a claim that cannot be verified
    /// either way.
    #[test]
    fn restore_does_not_note_absent_optional_config_field_credentials() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-note",
                "opt-note",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"opt-note-remote","url":"https://opt-note.example.com/mcp"}],
                    "config_fields":[
                        {"key":"OPT_NOTE_API_KEY","label":"k","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["opt-note".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'opt-note': restored missing remote entry 'opt-note-remote'".to_string()
                ],
                "an absent optional credential is not a degraded restore: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["opt-note-remote"];
            assert!(
                entry.get("bearer_token_env_var").is_none(),
                "the absent optional key leaves no auth wiring: {entry}"
            );
        });
    }

    /// Legacy remote manifests (sensitive `manifest.env` key, no secret
    /// channels) must install the env-var NAME wiring the engine resolves at
    /// request time (`bearer_token_env_var`) — not a literal `${...}`
    /// placeholder in `headers`, which the engine sends as-is and never
    /// expands.
    #[test]
    fn legacy_remote_env_key_installs_bearer_env_var_not_literal_header() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "lg-x",
                "lg-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"lg-remote","url":"https://lg.example.com/mcp"}],
                    "env":{"VENDOR_API_KEY":"placeholder-in-manifest"}"#,
            );
            write_installed_ids(&["lg-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'lg-x': restored missing remote entry 'lg-remote'".to_string()]
            );
            let entry = &read_mcp_json()["servers"]["lg-remote"];
            assert_eq!(
                entry["bearer_token_env_var"],
                serde_json::Value::String(mcp_secret_env_var("VENDOR_API_KEY")),
                "the legacy channel must land in the resolved bearer env var: {entry}"
            );
            assert!(
                entry.get("headers").is_none(),
                "no literal ${{}} placeholder may be written into headers: {entry}"
            );
        });
    }

    /// The restart rehydration (`sync_secret_values`) clears and rebuilds the
    /// in-process registry from `manifest_secret_targets` alone. A legacy
    /// remote manifest's credential is stored under the Bearer target, so the
    /// sensitive-by-name `manifest.env` key must be enumerated there —
    /// otherwise the wiring installed by the reconcile dies at the first
    /// restart (entry keeps `bearer_token_env_var`, nothing resolves it:
    /// silent 401s).
    #[test]
    fn legacy_remote_env_key_survives_secret_values_resync() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "lg-rs",
                "lg-rs",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"lg-rs-remote","url":"https://lg-rs.example.com/mcp"}],
                    "env":{"VENDOR_API_KEY":"placeholder-in-manifest"}"#,
            );
            write_installed_ids(&["lg-rs".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager.reconcile_installed_mcp_entries().unwrap();
            let env_var = mcp_secret_env_var("VENDOR_API_KEY");
            // The assert messages below deliberately carry no registry dump:
            // formatting secret-registry contents into the failure log is
            // exactly the cleartext-logging pattern CodeQL flags (high).
            assert!(
                snapshot_secret_values().contains_key(&env_var),
                "the reconcile must register the legacy secret"
            );

            // The boot runs this right after the reconcile (bridge.rs); it
            // must re-add what it wipes, not leave the registry empty. Plant a
            // registry entry no enumeration produces: the wipe half
            // (`values.clear()`) has to evict it, so a deleted `clear()` can
            // no longer survive this test as a silent no-op.
            let stale_canary = "PINVOU3_MCP_SECRET_STALE_RESYNC_CANARY".to_string();
            store_secret_value(stale_canary.clone(), "stale".to_string());
            manager.sync_secret_values().unwrap();
            assert!(
                !snapshot_secret_values().contains_key(&stale_canary),
                "the wipe half must evict entries the rebuild no longer derives"
            );
            assert_eq!(
                snapshot_secret_values().get(&env_var).map(String::as_str),
                Some("placeholder-in-manifest"),
                "the legacy secret must survive the restart rehydration"
            );
        });
    }

    /// Local legacy-only manifests keep their credential under the "env"
    /// target; the same rehydration must cover that channel (latent since the
    /// registry moved out of the process env).
    #[test]
    fn legacy_local_env_key_survives_secret_values_resync() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "lg-loc",
                "lg-loc",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "env":{"LOCAL_API_KEY":"legacy-manifest-value"}"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("lg-loc").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["lg-loc".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager.reconcile_installed_mcp_entries().unwrap();
            let env_var = mcp_secret_env_var("LOCAL_API_KEY");
            assert_eq!(
                snapshot_secret_values().get(&env_var).map(String::as_str),
                Some("legacy-manifest-value"),
                "the reconcile must register the local legacy secret"
            );

            manager.sync_secret_values().unwrap();
            assert_eq!(
                snapshot_secret_values().get(&env_var).map(String::as_str),
                Some("legacy-manifest-value"),
                "the local legacy secret must survive the restart rehydration"
            );
        });
    }

    /// Round-4 review F2 (pre-existing, fixed alongside MAJOR-1c): the same
    /// `manifest_secret_targets` widening feeds `sync_secret_values`, so a
    /// wired `${PINVOU3_MCP_SECRET_MY_API_KEY}` on a sensitive-named
    /// non-secret config field is rehydrated after a restart instead of
    /// being wiped by the clear-and-rebuild (silent auth loss). Red on the
    /// pre-fix tree.
    #[test]
    fn sync_rehydrates_sensitive_named_config_field_credential() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "syn-x",
                "SynX",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"MY_API_KEY","label":"key","required":true,"target":"env","secret":false}
                    ]"#,
            );
            let store = MemoryCredentialStore::default();
            let value = secret_value("syn");
            store
                .set(
                    &mcp_secret_reference("syn-x", "env", "MY_API_KEY"),
                    &value.clone(),
                )
                .unwrap();
            write_installed_ids(&["syn-x".to_string()]);
            let manager = MarketplaceManager::with_store(store);

            manager.sync_secret_values().unwrap();
            let env_var = mcp_secret_env_var("MY_API_KEY");
            assert_eq!(
                snapshot_secret_values().get(&env_var).map(String::as_str),
                Some(value.as_str()),
                "the sensitive-named field's credential must survive the restart rehydration"
            );
        });
    }

    /// Round-25 minor 10 (review #455; the pin was explicitly requested last
    /// round) / round-26 minor 2: an unreadable `installed.json` must NOT
    /// clear the in-process secret registry — every `${ENV}` placeholder
    /// would stay unresolved for the whole process lifetime after a
    /// transient permissions hiccup. The keep-previous branch (round-13 m4)
    /// returns Ok with the registry untouched; reverting it to the swallowing
    /// read (`installed_ids()` → empty on error → `values.clear()` rebuild of
    /// nothing) fails this pin.
    // architecture-guard: allow-target-cfg -- the unix regression needs an
    // unreadable (0o000) installed.json fixture; test-only inline
    // cfg(unix)+PermissionsExt (same exemption precedent as store.rs /
    // scope.rs, review #455); a read() probe guards against running as root.
    #[cfg(unix)]
    #[test]
    fn secret_values_resync_unreadable_registry_keeps_previous() {
        use std::os::unix::fs::PermissionsExt;
        with_temp_home(|| {
            let installed_path = write_installed_json_raw(br#"["keep-reg"]"#);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            // Seed the "previous registry" directly: the pin's subject is the
            // keep-previous branch on the unreadable read, not the derivation
            // (the sibling resync pins cover the rebuild legs).
            let env_var = mcp_secret_env_var("KEEP_API_KEY");
            store_secret_value(env_var.clone(), "previous-registry-value".to_string());
            assert!(
                snapshot_secret_values().contains_key(&env_var),
                "precondition: the previous registry holds the secret"
            );

            // Now make installed.json unreadable and resync: the previous
            // registry must survive untouched. The root probe skips loudly
            // when mode bits have no effect.
            if !file_unreadable_or_skip(
                &installed_path,
                "secret_values_resync_unreadable_registry_keeps_previous",
            ) {
                return;
            }

            manager.sync_secret_values().unwrap();
            assert_eq!(
                snapshot_secret_values().get(&env_var).map(String::as_str),
                Some("previous-registry-value"),
                "the keep-previous branch must leave the registry intact on an unreadable registry (a reverted swallow would clear it)"
            );

            std::fs::set_permissions(&installed_path, std::fs::Permissions::from_mode(0o644))
                .unwrap();
        });
    }

    /// Round-30 MAJOR (review #455): the keyring-fault twin of the pin above —
    /// a mid-REBUILD credential-store fault must keep the previous registry
    /// intact, not a half-rebuilt one. Under the old clear-then-rebuild form
    /// `values.clear()` ran BEFORE the fallible loop: a fault on the second
    /// tool left the first tool repopulated, the second missing, and every
    /// previous entry gone, while the only production caller (the bridge
    /// boot) swallows the error — unresolved `${ENV}` placeholders for the
    /// whole process lifetime. The build-then-swap form discards the partial
    /// rebuild wholesale on any Err.
    #[test]
    fn secret_values_resync_keyring_fault_keeps_previous_registry() {
        with_temp_home(|| {
            for (tool, key) in [("fault-a", "FAULT_A_KEY"), ("fault-b", "FAULT_B_KEY")] {
                write_tool_manifest_fixture(
                    tool,
                    tool,
                    &format!(
                        r#""mcp_tools":[],"command":"python","args":["server.py"],"secret_env":[{{"key":"{key}","provider":"test","required":true}}]"#
                    ),
                );
            }
            write_installed_ids(&["fault-a".to_string(), "fault-b".to_string()]);
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                fail_reads_prefix: Some("mcp:fault-b:"),
                ..Default::default()
            });
            // fault-a's credential is stored and readable; fault-b's reads fault.
            manager
                .credential_store
                .set(
                    &mcp_secret_reference("fault-a", "env", "FAULT_A_KEY"),
                    "fault-a-value",
                )
                .unwrap();

            // Seed the "previous registry" with an unrelated entry.
            let keep_var = mcp_secret_env_var("KEEP_API_KEY");
            store_secret_value(keep_var.clone(), "previous-registry-value".to_string());

            let err = manager.sync_secret_values().unwrap_err();
            assert!(
                err.contains("fault-b"),
                "the fault must be reported for the second tool: {err}"
            );

            // The previous registry entry survives the failed rebuild...
            assert_eq!(
                snapshot_secret_values().get(&keep_var).map(String::as_str),
                Some("previous-registry-value"),
                "a faulting rebuild must keep the previous registry intact (clear-then-rebuild would lose it)"
            );
            // ...and the partial rebuild is discarded wholesale: fault-a's
            // freshly scanned value never landed.
            let a_var = mcp_secret_env_var("FAULT_A_KEY");
            assert!(
                !snapshot_secret_values().contains_key(&a_var),
                "the discarded rebuild must not leave a half-rebuilt registry"
            );
        });
    }

    /// Uninstalling (or permanently downgrading) a tool with sensitive-by-name
    /// legacy env keys must delete the credential the enumeration now covers —
    /// before the dual-target enumeration these store entries were orphaned
    /// forever and a recycle/restore silently kept working with stale auth.
    /// Covers both targets the writers use, plus the registry entry.
    #[test]
    fn uninstall_deletes_legacy_env_credentials() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "lg-del",
                "lg-del",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"lg-del-remote","url":"https://lg-del.example.com/mcp"}],
                    "env":{"LEGACY_API_KEY":"legacy-value"}"#,
            );
            write_installed_ids(&["lg-del".to_string()]);
            let store = MemoryCredentialStore::default();
            let manager = MarketplaceManager::with_store(store.clone());

            manager.reconcile_installed_mcp_entries().unwrap();
            let env_var = mcp_secret_env_var("LEGACY_API_KEY");
            assert!(
                store
                    .get(&mcp_secret_reference("lg-del", "header", "LEGACY_API_KEY"))
                    .unwrap()
                    .is_some(),
                "precondition: the remote legacy channel stores under the Bearer target"
            );
            // The remote reconcile never writes the "env" target for this key,
            // so seed it the way a local-channel writer would: without this,
            // the env-target deletion assertion below could never fail and
            // would pin nothing.
            store
                .set(
                    &mcp_secret_reference("lg-del", "env", "LEGACY_API_KEY"),
                    "legacy-value",
                )
                .unwrap();
            assert!(snapshot_secret_values().contains_key(&env_var));

            manager.uninstall("lg-del").unwrap();

            assert_eq!(
                store
                    .get(&mcp_secret_reference("lg-del", "header", "LEGACY_API_KEY"))
                    .unwrap(),
                None,
                "uninstall must delete the previously-orphaned legacy credential"
            );
            assert_eq!(
                store
                    .get(&mcp_secret_reference("lg-del", "env", "LEGACY_API_KEY"))
                    .unwrap(),
                None,
                "the seeded env-target credential must be deleted too, not only the Bearer one"
            );
            assert!(
                !snapshot_secret_values().contains_key(&env_var),
                "the registry entry must go with the store entry"
            );
        });
    }

    /// qcc introduced the first OPTIONAL (required: false) secret config
    /// field. Under the file-backed fallback a store miss is
    /// "undeterminable", and for a required field that fails closed — but an
    /// optional field must treat it the same as absent: OAuth carries the
    /// auth and an install must not block on an unreachable keyring (this
    /// regressed the keyring-less Linux rust-test job).
    #[test]
    fn optional_bearer_config_field_installs_without_a_keyring() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-bearer",
                "opt-bearer",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"opt-bearer-remote","url":"https://opt.example.com/mcp"}],
                    "config_fields":[
                    {"key":"OPT_BEARER_API_KEY","label":"k","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                keyring_unreachable: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            });

            manager
                .install("opt-bearer", &std::collections::HashMap::new())
                .unwrap();

            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["opt-bearer-remote"],
                serde_json::json!({"url": "https://opt.example.com/mcp"}),
                "the optional-secret tool must install on a keyring-less host, unwired"
            );
        });
    }

    /// The required-field counterpart keeps the fail-closed classification:
    /// an undeterminable credential store must fail the install instead of
    /// baking a permanently unwired entry.
    #[test]
    fn required_bearer_config_field_still_fails_closed_without_a_keyring() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "req-bearer",
                "req-bearer",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"req-bearer-remote","url":"https://req.example.com/mcp"}],
                    "config_fields":[
                    {"key":"REQ_BEARER_API_KEY","label":"k","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                keyring_unreachable: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            });

            let error = manager
                .install("req-bearer", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(
                error.contains("OS keyring is unreachable"),
                "the required field must keep the fail-closed classification: {error}"
            );
            assert!(
                !paths::mcp_config_path().exists(),
                "no unwired entry may be written by the failed install"
            );
        });
    }

    /// With the OS keyring believed HEALTHY, a store error on an optional
    /// field is a real fault, not an undeterminable miss: the install keeps
    /// the required arm's fail-closed discipline instead of baking a
    /// transiently failing store into a permanently unwired entry (healthy
    /// entries are never re-examined by the reconcile, so nothing would ever
    /// repair it). Only the fallback-active classification is tolerated.
    #[test]
    fn optional_bearer_config_field_fails_closed_on_a_real_store_error() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-err",
                "opt-err",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"opt-err-remote","url":"https://opt-err.example.com/mcp"}],
                    "config_fields":[
                    {"key":"OPT_ERR_API_KEY","label":"k","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                fail_reads: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            });

            let error = manager
                .install("opt-err", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(
                error.contains("keyring unavailable"),
                "the real store fault must fail the install, not be swallowed: {error}"
            );
            assert!(
                !paths::mcp_config_path().exists(),
                "no unwired entry may be written by the failed install"
            );
        });
    }

    /// A read fault under the active file fallback is a real store fault, not
    /// an undeterminable miss: the read answered with an error, so there is
    /// no ambiguity to tolerate. The optional field must fail the install
    /// like the required arm — swallowing it as "absent" would bake a
    /// permanently unwired entry that later startups never repair (healthy
    /// entries are never re-examined by the reconcile).
    #[test]
    fn optional_bearer_config_field_fails_closed_on_a_fallback_read_fault() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-rfail",
                "opt-rfail",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"opt-rfail-remote","url":"https://opt-rfail.example.com/mcp"}],
                    "config_fields":[
                    {"key":"OPT_RFAIL_API_KEY","label":"k","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                fallback_read_fault: true,
                keyring_unreachable: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            });

            let error = manager
                .install("opt-rfail", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(
                error.contains("fallback store read failed"),
                "a real read fault under the fallback must fail the install, not be tolerated as an absent credential: {error}"
            );
            assert!(
                !paths::mcp_config_path().exists(),
                "no unwired entry may be written by the failed install"
            );
        });
    }

    /// A write fault under the active file fallback (here: the legacy
    /// plaintext rebind inside the resolve) is a real store fault — the value
    /// was available, only the persist failed. Tolerating it would silently
    /// drop the credential and bake a permanently unwired entry instead of
    /// failing the install for a retry. `ALPHA_TOKEN` resolves and persists
    /// fine so the env-keys sweep does not fail the install first: only the
    /// optional config-field arm ever sees this write fault.
    #[test]
    fn optional_bearer_config_field_fails_closed_on_a_fallback_write_fault() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-wfail",
                "opt-wfail",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"opt-wfail-remote","url":"https://opt-wfail.example.com/mcp"}],
                    "env":{"ALPHA_TOKEN":"alpha-v1","OPT_WFAIL_API_KEY":"legacy-plain"},
                    "config_fields":[
                    {"key":"OPT_WFAIL_API_KEY","label":"k","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                fail_write_values: &["legacy-plain"],
                keyring_unreachable: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            });

            let error = manager
                .install("opt-wfail", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(
                error.contains("fallback store write failed"),
                "a real write fault under the fallback must fail the install, not silently drop the credential: {error}"
            );
            assert!(
                !paths::mcp_config_path().exists(),
                "no unwired entry may be written by the failed install"
            );
        });
    }

    /// A cleared dialog input arrives as an empty (or whitespace) string, not
    /// an omitted key: it must take the same "not provided" path as no input
    /// at all — re-derive from the store, tolerate absence — instead of
    /// failing the install as a missing credential.
    #[test]
    fn optional_bearer_config_field_treats_a_cleared_input_as_absent() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-empty",
                "opt-empty",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"opt-empty-remote","url":"https://opt-empty.example.com/mcp"}],
                    "config_fields":[
                    {"key":"OPT_EMPTY_API_KEY","label":"k","required":false,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager
                .install(
                    "opt-empty",
                    &std::iter::once(("OPT_EMPTY_API_KEY".to_string(), "   ".to_string()))
                        .collect(),
                )
                .unwrap();

            let mcp = read_mcp_json();
            assert_eq!(
                mcp["servers"]["opt-empty-remote"],
                serde_json::json!({"url": "https://opt-empty.example.com/mcp"}),
                "a cleared input must install unwired, exactly like no input"
            );
        });
    }

    /// Round-32 minor 8 (review #455): the rebuild's warn-skip arm treats an
    /// EMPTY stored value exactly like a miss when the OS keyring is
    /// unreachable — the resolve-side doctrine classifies `Some("")` and
    /// `None` identically, so both shapes skip with a warn instead of one of
    /// them staying silent; the skip never aborts the rebuild (the healthy
    /// sibling still lands). The round-31 pins fault the other arms (real
    /// read fault / write fault); this pins the Ok-but-unusable arm itself.
    #[test]
    fn rebuild_skips_empty_and_missing_values_under_unreachable_keyring() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "empty-kr",
                "empty-kr",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"empty-kr-remote","url":"https://empty-kr.example.com/mcp"}],
                    "secret_env":[
                    {"key":"EMPTY_KR_KEY","provider":"builtin","required":true},
                    {"key":"MISS_KR_KEY","provider":"builtin","required":true},
                    {"key":"GOOD_KR_KEY","provider":"builtin","required":true}
                    ]"#,
            );
            write_installed_ids(&["empty-kr".to_string()]);
            let store = FaultCredentialStore {
                keyring_unreachable: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            };
            // The two shapes the arm must treat identically: an empty stored
            // value and a plain miss (GOOD lands normally). Whitespace-only
            // counts as empty by the same trim rule the happy arm applies.
            store
                .set(
                    &mcp_secret_reference("empty-kr", "env", "EMPTY_KR_KEY"),
                    "   ",
                )
                .unwrap();
            store
                .set(
                    &mcp_secret_reference("empty-kr", "env", "GOOD_KR_KEY"),
                    "good-value",
                )
                .unwrap();
            let manager = MarketplaceManager::with_store(store);

            manager.sync_secret_values().unwrap();
            assert!(
                !snapshot_secret_values().contains_key(&mcp_secret_env_var("EMPTY_KR_KEY")),
                "an empty stored value under an unreachable keyring must be skipped, not materialized"
            );
            assert!(
                !snapshot_secret_values().contains_key(&mcp_secret_env_var("MISS_KR_KEY")),
                "a plain miss under an unreachable keyring must be skipped the same way"
            );
            assert_eq!(
                snapshot_secret_values()
                    .get(&mcp_secret_env_var("GOOD_KR_KEY"))
                    .map(String::as_str),
                Some("good-value"),
                "the skips must not abort the rebuild: the healthy sibling still lands"
            );
        });
    }

    /// A non-secret install-time env config field is dropped by the startup
    /// rebuild just like a secret one (the rebuild has no user input), so the
    /// honesty note must name it too — the note's reproducible set must match
    /// what the rebuild actually re-derives.
    #[test]
    fn rebuild_note_names_dropped_non_secret_config_field() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cf-x",
                "cf-x",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"REGION","label":"region","required":false,"target":"env","secret":false}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("cf-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["cf-x".to_string()]);
            let dead_command = paths::pinvou3_home().join("x").join("w.py");
            seed_mcp_json(serde_json::json!({
                "cf-x": {
                    "command": dead_command,
                    "args": [],
                    "env": {"REGION": "us-east-1"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("rebuilt mcp.json entry") && actions[0].contains("REGION"),
                "the rebuild note must disclose the dropped non-secret config field: {actions:?}"
            );
            assert!(
                !actions[0].contains("us-east-1"),
                "the note must never carry the dropped value: {actions:?}"
            );
        });
    }

    /// A UI install in the corrupt window must fail with the actionable
    /// refusal (backup + fix-or-remove guidance — the same message every
    /// writer refuses with) instead of the plaintext migration's bare parse
    /// error, and must leave mcp.json and installed.json untouched.
    #[test]
    fn install_refuses_a_corrupt_mcp_json_with_the_actionable_error() {
        with_temp_home(|| {
            write_installed_ids(&["existing".to_string()]);
            let mcp_path = seed_corrupt_mcp_json();
            write_tool_manifest_fixture(
                "corrupt-install",
                "CI",
                r#""mcp_tools":[],"command":"node","args":["server.js"]"#,
            );

            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let error = manager
                .install("corrupt-install", &std::collections::HashMap::new())
                .unwrap_err();
            assert!(
                error.contains("mcp.json is unparseable") && error.contains("fix or remove it"),
                "install must surface the actionable refusal, not a bare parse error: {error}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                CORRUPT_MCP_JSON.as_bytes(),
                "the refused install must not touch the corrupt file"
            );
            let backup = quarantine_backups(&mcp_path, ".corrupt.")
                .into_iter()
                .next()
                .unwrap_or_else(|| panic!("the refusal must mint a corrupt-file backup"));
            assert_eq!(
                std::fs::read(&backup).unwrap(),
                CORRUPT_MCP_JSON.as_bytes(),
                "the backup must hold the original bytes"
            );
            // Platforms without POSIX modes return None (privacy is
            // ACL-expressed there) — nothing bit-level to assert.
            if let Some(mode) = crate::platform::filesystem::permission_bits(&backup).unwrap() {
                assert_eq!(
                    mode, 0o600,
                    "the backup may hold pre-migration plaintext credentials and must stay owner-only"
                );
            }
            assert_eq!(
                manager.installed_ids(),
                vec!["existing".to_string()],
                "the refused install must not touch the registry"
            );
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    /// Two distinct corrupt contents minted within the same second must both
    /// survive: the nanosecond suffix makes every real write a fresh name, and
    /// idempotence stays with the identical-bytes dedup. A second-granularity
    /// suffix would overwrite the first copy with the second content — this
    /// pins the naming contract so that regression cannot return silently.
    #[test]
    fn backup_keeps_distinct_corrupt_contents_within_the_same_second() {
        with_temp_home(|| {
            let target = paths::mcp_config_path();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            let first = r#"{"servers":{"a":1}"#;
            let second = CORRUPT_MCP_JSON;
            backup_corrupt_json_file(&target, "mcp.json.corrupt", first);
            backup_corrupt_json_file(&target, "mcp.json.corrupt", second);

            let backup_bytes: Vec<Vec<u8>> = quarantine_backups(&target, ".corrupt.")
                .iter()
                .map(|path| std::fs::read(path).unwrap())
                .collect();
            assert_eq!(
                backup_bytes.len(),
                2,
                "two distinct corrupt contents in one second must mint two backups"
            );
            assert!(
                backup_bytes.iter().any(|bytes| bytes == first.as_bytes())
                    && backup_bytes.iter().any(|bytes| bytes == second.as_bytes()),
                "both corrupt contents must survive verbatim"
            );
        });
    }

    /// The Python-repair downgrade is the third boot writer of the corrupt-file
    /// guarantee (cleanup and the reconcile's own gate are the other two): on a
    /// corrupt mcp.json the downgrade's write is refused, the transaction rolls
    /// back, the note says so, and every byte survives.
    #[test]
    fn downgrade_on_a_corrupt_mcp_json_rolls_back_and_preserves_bytes() {
        with_temp_home(|| {
            let (python, version) = test_python();
            write_locked_python_tool("invalid-lock-corrupt", "invalid_lock_fixture", &version);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mut invalid = manager.load_manifest("invalid-lock-corrupt").unwrap();
            invalid.python_dependencies.as_mut().unwrap().schema_version = 999;
            MarketplaceManager::<MemoryCredentialStore>::trust_dependency_manifest_for_test(
                invalid,
            );
            write_installed_ids(&["invalid-lock-corrupt".to_string()]);
            store::plant_installed_record("invalid-lock-corrupt", store::BundleSource::Preset);
            let mcp_path = seed_corrupt_mcp_json();
            let installed_before = manager_installed_bytes();

            let errors = manager
                .repair_installed_python_tools_with_python(&python)
                .unwrap();
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains("downgrade failed and was rolled back")),
                "the downgrade must report its rollback: {errors:?}"
            );
            assert!(
                errors
                    .iter()
                    .any(|error| error.contains("mcp.json is unparseable")),
                "the rollback must be the corrupt-file refusal, not an unrelated failure: {errors:?}"
            );
            assert_eq!(
                std::fs::read(&mcp_path).unwrap(),
                CORRUPT_MCP_JSON.as_bytes(),
                "the corrupt file must survive the refused downgrade"
            );
            assert_eq!(manager_installed_bytes(), installed_before);
            assert!(!marketplace_transaction_journal().exists());
        });
    }

    /// #515/#521 cross-process contention on the mcp.json WRITE path: while a
    /// foreign fd holds the `mcp.lock` OS lock, the removal must not land
    /// first; after the release the write lands with its full content.
    #[test]
    fn cross_process_lock_blocks_mcp_write_until_release() {
        with_temp_home(|| {
            let mcp_path = seed_mcp_json(serde_json::json!({
                "weather": {"command": "python", "args": ["s.py"]},
                "kept": {"command": "node", "args": ["k.js"]}
            }));
            let lock_path = file_lock::lock_path_for(&mcp_path);
            let worker = file_lock::with_foreign_write_lock(&lock_path, || {
                let worker = std::thread::spawn(move || {
                    MarketplaceManager::with_store(MemoryCredentialStore::default())
                        .remove_from_mcp_json("weather")
                        .expect("removal should succeed once the foreign lock is released");
                });
                // Handshake: wait until the worker holds the mcp.json
                // in-process mutex — with the foreign lock held, it is now
                // parked on (or just failed) the OS-lock acquisition (#517
                // test shape).
                file_lock::wait_until_process_mutex_parked(&lock_path, "mcp.json");
                // The rewrite must not land while the peer holds the lock.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while std::time::Instant::now() < deadline {
                    let content = std::fs::read_to_string(&mcp_path).unwrap();
                    assert!(
                        content.contains("\"weather\""),
                        "mcp.json rewritten while the lock was still held — serialization is broken: {content}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                worker
            });
            worker
                .join()
                .expect("worker should finish once the foreign lock is released");
            let mcp: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
            assert!(
                mcp["servers"].get("weather").is_none(),
                "the entry must be gone after the lock is released: {mcp}"
            );
            assert!(
                mcp["servers"].get("kept").is_some(),
                "the sibling entry must survive: {mcp}"
            );
        });
    }

    /// #521 cross-process contention on the mcp.json secret-MIGRATION write
    /// path (`migrate_mcp_plaintext_secrets` → whole-file placeholder
    /// rewrite): while a foreign fd holds the `mcp.lock` OS lock, the
    /// migration rewrite must not land; after the release the placeholder
    /// form lands and the sibling entry survives.
    #[test]
    fn cross_process_lock_blocks_mcp_secret_migration_write_until_release() {
        with_temp_home(|| {
            let mcp_path = seed_mcp_json(serde_json::json!({
                "weather": {"command": "python", "args": ["s.py"], "env": {"AMAP_KEY": "legacy-plain-secret"}},
                "kept": {"command": "node", "args": ["k.js"]}
            }));
            let lock_path = file_lock::lock_path_for(&mcp_path);
            let worker = file_lock::with_foreign_write_lock(&lock_path, || {
                let worker = std::thread::spawn(move || {
                    MarketplaceManager::with_store(MemoryCredentialStore::default())
                        .migrate_mcp_plaintext_secrets()
                        .expect("migration should succeed once the foreign lock is released");
                });
                // Handshake: wait until the worker holds the mcp.json
                // in-process mutex — with the foreign lock held, it is now
                // parked on (or just failed) the OS-lock acquisition (#517
                // test shape).
                file_lock::wait_until_process_mutex_parked(&lock_path, "mcp.json");
                // The plaintext secret must still be on disk while the peer
                // holds the lock — the migration rewrite may not land first.
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                while std::time::Instant::now() < deadline {
                    let content = std::fs::read_to_string(&mcp_path).unwrap();
                    assert!(
                        content.contains("legacy-plain-secret"),
                        "mcp.json rewritten while the lock was still held — serialization is broken: {content}"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                worker
            });
            worker
                .join()
                .expect("worker should finish once the foreign lock is released");
            let mcp: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(&mcp_path).unwrap()).unwrap();
            assert_eq!(
                mcp["servers"]["weather"]["env"]["AMAP_KEY"],
                serde_json::Value::String(super::secrets::mcp_secret_placeholder("AMAP_KEY")),
                "the plaintext secret must be migrated to the placeholder form: {mcp}"
            );
            assert!(
                mcp["servers"].get("kept").is_some(),
                "the sibling entry must survive: {mcp}"
            );
        });
    }

    /// #515/#521 cross-process contention on the mcp.json READ path: while a
    /// peer holds the OS lock, the unparseability probe must degrade promptly
    /// to the unlocked, never-persisting view (bounded) instead of blocking —
    /// and a missing mcp.json stays missing.
    #[test]
    fn cross_process_lock_contention_degrades_mcp_probe_read_without_persist() {
        with_temp_home(|| {
            let mcp_path = paths::mcp_config_path();
            let lock_path = file_lock::lock_path_for(&mcp_path);
            let reader = file_lock::with_foreign_write_lock(&lock_path, || {
                let (done_tx, done_rx) = std::sync::mpsc::channel();
                let reader = std::thread::spawn(move || {
                    let got = connectors::mcp_json_unparseable();
                    done_tx.send(got).expect("reader should send its result");
                });
                // A contended read must return promptly. recv_timeout doubles as
                // the regression assertion: a blocking read hangs here and fails
                // the test with a bounded, diagnosable timeout.
                let got = done_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .expect("contended probe must degrade instead of blocking on the peer's lock");
                assert!(
                    !got,
                    "a missing mcp.json reads as parseable under contention"
                );
                assert!(
                    !mcp_path.exists(),
                    "a contended probe must not persist (create) mcp.json"
                );
                reader
            });
            reader.join().expect("reader thread should finish");
        });
    }

    /// The gap scan consults only auth-wiring values: a manifest-authored
    /// string that embeds the secret env-var name (the `url` path suffix
    /// here) is data no writer puts a secret name into, so it cannot mask
    /// the required key's gap — the keyless restore is disabled and names
    /// the key.
    #[test]
    fn reconcile_disables_keyless_restore_when_manifest_url_embeds_secret_name() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "mask-u",
                "mask-u",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"mask-remote-u","url":"https://mask.example.com/mcp/PINVOU3_MCP_SECRET_CLOAK_KEY"}],
                    "config_fields":[
                    {"key":"CLOAK_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["mask-u".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'mask-u': restored missing remote entry 'mask-remote-u'; no stored \
                      credential for CLOAK_KEY — an entry without its credential cannot \
                      authenticate, so it was restored disabled; reinstall the tool to \
                      re-enter it and enable"
                        .to_string()
                ],
                "a url-embedded secret name must not mask the required key: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["mask-remote-u"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a name embedded in manifest-authored data cannot authenticate the entry: \
                 {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A manifest's own `secret_headers[].header` NAME is entry data, not
    /// wiring: naming a header after another key's env var cannot serve that
    /// key — the store-resolved channel stays wired (A_SRC) while B_KEY's
    /// gap is named and the entry is disabled.
    #[test]
    fn reconcile_names_gap_behind_secret_named_header() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "mask-h",
                "mask-h",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"mask-remote-h","url":"https://mask.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"X-PINVOU3_MCP_SECRET_B_KEY","scheme":"","source_key":"A_SRC","provider":"p","required":true},
                    {"header":"X-B","scheme":"","source_key":"B_KEY","provider":"p","required":true}
                    ]"#,
            );
            write_installed_ids(&["mask-h".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(&mcp_secret_reference("mask-h", "header", "A_SRC"), "t1")
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("B_KEY") && !actions[0].contains("A_SRC"),
                "only the genuinely missing key is named: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["mask-remote-h"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a header NAME that embeds another key's env var is not wiring: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The engine deserializes `env_http_headers` as an alias of
    /// `env_headers` (a config copied from another tool keeps working), so a
    /// foreign alias value is hand auth the rule cannot judge — the entry is
    /// left exactly as the user wrote it.
    #[test]
    fn reconcile_leaves_alias_wired_foreign_entry_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "al-x",
                "al-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"al-remote-x","url":"https://al.example.com/mcp"}],
                    "config_fields":[
                    {"key":"PROBE_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["al-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "al-remote-x": {
                    "url": "https://al.example.com/mcp",
                    "env_http_headers": {"X-Api-Key": "MY_OWN_VAR"}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "alias-spelled hand wiring must not be disabled: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["al-remote-x"];
            assert!(
                entry.get("disabled").is_none(),
                "the engine serves env_http_headers — a wired entry stays enabled: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The remote channel is judged SLOT-BOUND: the engine resolves each
    /// `env_headers`/`env_http_headers` entry's value under THAT entry's
    /// header name, so a manifest-namespace name parked under a header the
    /// manifest never declares (`X-Key` for a Bearer manifest) is sent
    /// where the server does not read it — it wires nothing and masks
    /// nothing. (The alias KEY itself is still served: the foreign-alias
    /// test stays enabled because its value is hand auth.) The entry is
    /// disabled and the gap named, like any other keyless entry.
    #[test]
    fn reconcile_disables_alias_value_under_undeclared_header() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "al-w",
                "al-w",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"al-remote-w","url":"https://al.example.com/mcp"}],
                    "config_fields":[
                    {"key":"MAIN_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ],
                    "env":{"Y1_API_KEY":""}"#,
            );
            write_installed_ids(&["al-w".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "al-remote-w": {
                    "url": "https://al.example.com/mcp",
                    "env_http_headers": {"X-Key": mcp_secret_env_var("MAIN_KEY")}
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'al-w': disabled remote entry 'al-remote-w' — required credential \
                      MAIN_KEY has no auth wiring; reinstall the tool to re-enter it and enable"
                        .to_string()
                ],
                "an undeclared header slot must not count as wiring: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["al-remote-w"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "wiring the server never reads cannot authenticate the entry: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A preserved `disabled: true` survives even a fully-wired rebuild:
    /// the flag a keyless restore wrote is byte-identical to a user's hand
    /// stop in mcp.json, the file carries no mark to tell them apart, and a
    /// repair is not a user request to re-enable — so the rebuild keeps the
    /// flag and the note discloses it. The wired path back is an explicit
    /// user action: the store card's Configure reinstall (fresh-install
    /// form, no preserved fields) or the engine toggle.
    #[test]
    fn reconcile_rebuild_fully_wired_keeps_preserved_disabled_flag() {
        with_temp_home(|| {
            write_local_tool_fixture("reclr-x", true);
            write_installed_ids(&["reclr-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            // Boot 1: the keyless restore writes the entry disabled.
            let boot1 = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                boot1.iter().any(|a| a.contains("written disabled")),
                "{boot1:?}"
            );
            assert_eq!(
                read_mcp_json()["servers"]["reclr-x"]["disabled"],
                serde_json::Value::Bool(true),
                "setup: the keyless restore must be disabled"
            );
            // The credential re-enters the store out of band; the entry's
            // recorded target goes stale (python bump, home move) while the
            // package script still exists — the dead-target repair trigger.
            manager
                .credential_store
                .set(&mcp_secret_reference("reclr-x", "env", "AMAP_KEY"), "k1")
                .unwrap();
            let mut stale = read_mcp_json()["servers"]["reclr-x"].clone();
            stale["args"] = serde_json::json!([dead_target_fixture("stale-server.py")]);
            let mcp_path = seed_mcp_json(serde_json::json!({ "reclr-x": stale }));

            let boot2 = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(boot2.len(), 1, "{boot2:?}");
            assert!(
                boot2[0].contains("rebuilt") && boot2[0].contains("kept"),
                "the rebuild must disclose that the preserved flag stands: {boot2:?}"
            );
            let entry = &read_mcp_json()["servers"]["reclr-x"];
            assert_eq!(
                entry["env"]["AMAP_KEY"],
                serde_json::Value::String(format!("${{{}}}", mcp_secret_env_var("AMAP_KEY"))),
                "the rebuilt entry must still be fully wired: {entry}"
            );
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the preserved flag is kept even though every credential resolves: \
                 {entry}"
            );
            assert!(
                entry.get("enabled").is_none(),
                "the rebuild must not invent an enabled stamp beside the kept flag: \
                 {entry}"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The rebuild judges the FINAL entry form: a preserved hand-added
    /// `url` makes the rebuilt entry a hybrid the engine launches remotely,
    /// so the required `secret_headers` channel counts even though the
    /// manifest has no local secret channels — the keyless rebuild is
    /// disabled.
    #[test]
    fn reconcile_rebuild_judges_final_hybrid_form() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "hyb-r",
                "hyb-r",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "secret_headers":[
                    {"header":"X-Key","scheme":"","source_key":"H_KEY","provider":"p","required":true}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("hyb-r").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["hyb-r".to_string()]);
            // A hand edit added `url`; the recorded script target went stale.
            seed_mcp_json(serde_json::json!({
                "hyb-r": {
                    "command": "python3",
                    "args": [dead_target_fixture("stale-server.py")],
                    "url": "https://hyb.example.com/mcp"
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("written disabled") && actions[0].contains("H_KEY"),
                "the final hybrid form must be judged by its remote channel: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["hyb-r"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the engine launches the URL — the unwired remote channel disables: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The documented local asymmetry: a HEALTHY local entry whose required
    /// secret env is missing stays enabled — the rule is enforced only where
    /// this path already writes (a dead/malformed rebuild), never on the
    /// healthy pass, and never by touching the credential store.
    #[test]
    fn reconcile_keeps_healthy_local_entry_missing_secret_untouched() {
        with_temp_home(|| {
            write_local_tool_fixture("asym-x", true);
            write_installed_ids(&["asym-x".to_string()]);
            let script = mcp_catalog::package_mcp_dir("asym-x")
                .join("server.py")
                .to_string_lossy()
                .into_owned();
            let mcp_path = seed_mcp_json(serde_json::json!({
                "asym-x": {"command": paths::python_command(), "args": [script]}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a healthy local entry must never be rewritten for a missing secret: \
                 {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["asym-x"];
            assert!(
                entry.get("disabled").is_none() && entry.get("env").is_none(),
                "the healthy pass is zero-writes even when the credential is gone: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Round-4 review MAJOR-1 (comment 5594553635): the import/upload path
    /// installs with an empty user_config, so an omitted REQUIRED secret
    /// `config_fields` key must fail the install loud — silently skipping it
    /// landed the entry enabled-unwired (the exact state the credential rule
    /// exists to prevent), and unlike the remote analog nothing ever healed
    /// it. Probe-proven on the pre-fix tree; this pin is red on it.
    #[test]
    fn install_upload_refuses_local_required_secret_config_field() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cfg-i",
                "CfgI",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"X_API_KEY","label":"key","required":true,"target":"env","secret":true}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("cfg-i").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let error = manager
                .install_upload(
                    "cfg-i",
                    store::BundleSource::Upload("cfg-i.zip".to_string()),
                )
                .unwrap_err();
            assert!(
                error.contains("X_API_KEY") && error.contains("missing secret"),
                "the refusal must name the missing required key: {error}"
            );
            assert!(
                !crate::platform::paths::mcp_config_path().exists(),
                "a refused first install must not leave an mcp.json at all"
            );
        });
    }

    /// The startup counterpart of the refusal above: with every legacy key
    /// unresolvable, the reconcile-time builder must NOT refuse — the
    /// unwired declarative entry is what falls through to the restore's gap
    /// scan, which lands the promised `disabled: true` entry with the note
    /// naming the keys. An unconditional refusal aborted the whole restore
    /// before any write and repeated on every startup. Store faults still
    /// refuse in both modes (the builder's `Err` arm is untouched); the
    /// direct-install refusal keeps its own test above.
    #[test]
    fn reconcile_restores_legacy_env_tool_without_resolvable_credential() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "leg-r",
                "LegR",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"leg-r-remote","url":"https://leg-r.example.com/mcp"}],
                    "env":{"AAA_API_KEY":"","ZZZ_API_KEY":""}"#,
            );
            write_installed_ids(&["leg-r".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            let note = &actions[0];
            assert!(
                note.contains("restored missing remote entry 'leg-r-remote'")
                    && note.contains("AAA_API_KEY")
                    && note.contains("ZZZ_API_KEY")
                    && note.contains("restored disabled"),
                "the degrade note must name every missing legacy key and the disable: \
                 {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["leg-r-remote"];
            assert_eq!(entry["url"], "https://leg-r.example.com/mcp");
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a keyless legacy entry must not be restored enabled: {entry}"
            );
            assert!(
                entry.get("bearer_token_env_var").is_none()
                    && entry.get("env_headers").is_none()
                    && entry.get("headers").is_none(),
                "no credential wiring may be invented when no legacy key resolves: {entry}"
            );

            // Idempotent: the disabled declarative restore matches the manifest
            // on the second run, which writes nothing.
            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The green counterpart: the same required secret config field provided
    /// through the store card's config dialog wires the entry exactly like
    /// the other secret channels — the refusal is only for omitted keys.
    #[test]
    fn install_wires_local_required_secret_config_field_when_input_provides_it() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cfg-w",
                "CfgW",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"X_API_KEY","label":"key","required":true,"target":"env","secret":true}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("cfg-w").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mut config = std::collections::HashMap::new();
            config.insert("X_API_KEY".to_string(), secret_value("t1").clone());

            manager
                .install("cfg-w", &config)
                .expect("a provided required key must install");
            let entry = &read_mcp_json()["servers"]["cfg-w"];
            assert_eq!(
                entry["env"]["X_API_KEY"], "${PINVOU3_MCP_SECRET_X_API_KEY}",
                "the provided key must be wired as the store placeholder: {entry}"
            );
        });
    }

    /// Round-4 review MINOR (inert-text masking): a manifest plain `env`
    /// value that merely MENTIONS a required key's env-var name — no
    /// `${...}` placeholder, so the engine expands nothing — must not mask
    /// that key's credential gap. Without the placeholder-exact local scan
    /// this restores enabled with the gap suppressed.
    #[test]
    fn restore_ignores_inert_env_text_sharing_a_secret_name() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "inert-x",
                "InertX",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "env":{"NOTE":"see PINVOU3_MCP_SECRET_BARE_KEY"},
                    "secret_env":[{"key":"BARE_KEY","provider":"p","required":true}]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("inert-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["inert-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("BARE_KEY"),
                "the inert mention must not mask the gap: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["inert-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the keyless entry must still be written disabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The deliberate boundary the placeholder-exact scan keeps: a plain
    /// `env` value that COMPOSES the placeholder (`x${NAME}y`) is real
    /// wiring — the engine's env expansion resolves that token, and an
    /// absent credential fails the spawn loudly naming the variable. The
    /// static oracle therefore spares the entry; this pins that sparing so
    /// tightening the scan later cannot silently break composed manifests
    /// (a placeholder's name is always `}`-terminated, so the exact-token
    /// scan is strictly tighter than the remote boundary check, never
    /// looser).
    #[test]
    fn restore_placeholder_composition_in_plain_env_still_wires() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "comp-x",
                "CompX",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "env":{"NOTE":"x${PINVOU3_MCP_SECRET_COMP_KEY}y"},
                    "secret_env":[{"key":"COMP_KEY","provider":"p","required":true}]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("comp-x").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            write_installed_ids(&["comp-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                !actions[0].contains("written disabled"),
                "a composed placeholder is live wiring and must not disable: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["comp-x"];
            assert!(
                entry.get("disabled").is_none(),
                "the composed entry stays enabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Converged-state precedence over resolvability: an existing
    /// `disabled: true` entry is never probed against the store, so a key
    /// that re-enters out of band cannot re-enable it — only the reinstall
    /// writer does (the toggle's re-enable is the user's own write).
    #[test]
    fn reconcile_keeps_disabled_entry_disabled_when_credential_reenters() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "cnv-x",
                "cnv-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"cnv-remote-x","url":"https://cnv.example.com/mcp"}],
                    "config_fields":[
                    {"key":"LOST_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["cnv-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "cnv-remote-x": {"url": "https://cnv.example.com/mcp", "disabled": true}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(&mcp_secret_reference("cnv-x", "bearer", "LOST_KEY"), "k1")
                .unwrap();

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a converged disabled entry must not be re-judged against the store: \
                 {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["cnv-remote-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "only the reinstall writer re-enables: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Realign and the credential rule land in the same pass: an entry whose
    /// manifest-derived url drifted AND whose auth wiring is gone is
    /// realigned and disabled in one write, with both disclosures.
    #[test]
    fn reconcile_disables_after_realign_in_same_pass() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "rg-x",
                "rg-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"rg-remote-x","url":"https://new.example.com/mcp"}],
                    "config_fields":[
                    {"key":"RG_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["rg-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "rg-remote-x": {"url": "https://old.example.com/mcp"}
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            let note = &actions[0];
            let realign = note.find("realigned");
            let disable = note.find("disabled remote entry");
            assert!(
                realign.is_some()
                    && disable.is_some()
                    && realign.unwrap() < disable.unwrap()
                    && note.contains("RG_KEY"),
                "realign first, then the credential flip naming the key: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["rg-remote-x"];
            assert_eq!(entry["url"], "https://new.example.com/mcp");
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the gap is judged on the post-realign entry: {entry}"
            );
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// Exemptions are judged per server, not per manifest: one restore pass
    /// restores the OAuth-declared server enabled and its non-OAuth sibling
    /// — whose required secret is gone — disabled, each note naming its own
    /// outcome.
    #[test]
    fn reconcile_restores_mixed_manifest_per_server() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "mix-y",
                "mix-y",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[
                    {"name":"mix-oauth-y","url":"https://oauth.example.com/mcp",
                     "scopes":["mcp:tools"],"oauth_resource":"https://oauth.example.com/mcp"},
                    {"name":"mix-key-y","url":"https://key.example.com/mcp"}
                    ],
                    "config_fields":[
                    {"key":"MIX_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["mix-y".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            let note = &actions[0];
            assert!(
                note.contains("restored missing remote entry 'mix-oauth-y'"),
                "the OAuth server restores with the bare note: {actions:?}"
            );
            assert!(
                note.contains("restored missing remote entry 'mix-key-y'")
                    && note.contains("MIX_KEY")
                    && note.contains("restored disabled"),
                "the non-OAuth sibling is disabled naming its key: {actions:?}"
            );
            let servers = read_mcp_json()["servers"].clone();
            assert!(
                servers["mix-oauth-y"].get("disabled").is_none(),
                "the OAuth exemption is per server: {servers}"
            );
            assert_eq!(
                servers["mix-key-y"]["disabled"],
                serde_json::Value::Bool(true),
                "the keyless sibling must not boot enabled: {servers}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The engine's own disable stamp in its toggle shape: the /mcp toggle
    /// and the runtime API write `enabled: false` AND `disabled: true`
    /// together (only doctor-fix writes `enabled: false` alone) —
    /// `is_enabled()` refuses both, so the converged entry is never
    /// re-judged or rewritten.
    #[test]
    fn reconcile_leaves_engine_toggled_entry_untouched() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "tg-x",
                "tg-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"tg-remote-x","url":"https://tg.example.com/mcp"}],
                    "config_fields":[
                    {"key":"TG_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["tg-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "tg-remote-x": {
                    "url": "https://tg.example.com/mcp",
                    "enabled": false,
                    "disabled": true
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "an engine-toggled entry is another writer's converged state: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["tg-remote-x"];
            assert_eq!(entry["enabled"], serde_json::Value::Bool(false));
            assert_eq!(entry["disabled"], serde_json::Value::Bool(true));
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A whitespace-only `bearer_token_env_var` wires nothing (the host
    /// resolver cannot resolve it), so it must not mask the legacy channel's
    /// gap — the entry is disabled naming the key.
    #[test]
    fn reconcile_names_legacy_gap_behind_whitespace_bearer_env_var() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "ws-x",
                "ws-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"ws-remote-x","url":"https://ws.example.com/mcp"}],
                    "env":{"WS_API_KEY":""}"#,
            );
            write_installed_ids(&["ws-x".to_string()]);
            let mcp_path = seed_mcp_json(serde_json::json!({
                "ws-remote-x": {
                    "url": "https://ws.example.com/mcp",
                    "bearer_token_env_var": "   "
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("disabled") && actions[0].contains("WS_API_KEY"),
                "whitespace wiring must not mask the legacy gap: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["ws-remote-x"];
            assert_eq!(entry["disabled"], serde_json::Value::Bool(true), "{entry}");

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The remote channel is slot-bound: a value carrying the manifest's own
    /// env-var name parked under a header the manifest never declares is
    /// sent where the server does not read it (the engine resolves each
    /// `env_headers` entry's value under THAT entry's header name), so it
    /// wires nothing — the keyless entry is migrated to `disabled: true`
    /// with the gap named, and the converged file is never rewritten.
    #[test]
    fn reconcile_disables_wiring_parked_under_a_foreign_slot() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "slot-p",
                "slot-p",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"slot-remote","url":"https://slot.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"Authorization","scheme":"Bearer","source_key":"K","provider":"demo"}
                    ]"#,
            );
            write_installed_ids(&["slot-p".to_string()]);
            seed_mcp_json(serde_json::json!({
                "slot-remote": {
                    "url": "https://slot.example.com/mcp",
                    "env_headers": { "X-Sentinel": mcp_secret_env_var("K") }
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'slot-p': disabled remote entry 'slot-remote' — required credential \
                      K has no auth wiring; reinstall the tool to re-enter it and enable"
                        .to_string()
                ],
                "a value under an undeclared header must not mask the gap: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["slot-remote"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the entry cannot authenticate the declared Authorization channel: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The slot binding covers the custom-header leg too: a manifest-namespace
    /// value parked under a header the manifest does not declare (`X-Other`
    /// for an `X-Api-Key` channel) is sent where the server does not read it —
    /// it wires nothing and masks nothing, like the bearer-leg twin above.
    #[test]
    fn reconcile_disables_value_under_undeclared_custom_header_slot() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "slot-c",
                "slot-c",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"slot-remote-c","url":"https://slot-c.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"X-Api-Key","scheme":"","source_key":"K","provider":"demo"}
                    ]"#,
            );
            write_installed_ids(&["slot-c".to_string()]);
            seed_mcp_json(serde_json::json!({
                "slot-remote-c": {
                    "url": "https://slot-c.example.com/mcp",
                    "env_headers": { "X-Other": mcp_secret_env_var("K") }
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'slot-c': disabled remote entry 'slot-remote-c' — required credential \
                      K has no auth wiring; reinstall the tool to re-enter it and enable"
                        .to_string()
                ],
                "a value under an undeclared custom header must not mask the gap: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["slot-remote-c"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the entry cannot authenticate the declared X-Api-Key channel: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A blank hand header wires nothing on any channel (the same doctrine
    /// `remote_entry_has_auth_wiring` applies), so it is neither hand auth
    /// nor wiring: the keyless entry is disabled like its bare sibling.
    #[test]
    fn reconcile_ignores_blank_foreign_header_when_judging_gap() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "blk-h",
                "blk-h",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"blk-remote","url":"https://blk.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"Authorization","scheme":"Bearer","source_key":"BK","provider":"demo"}
                    ]"#,
            );
            write_installed_ids(&["blk-h".to_string()]);
            seed_mcp_json(serde_json::json!({
                "blk-remote": {
                    "url": "https://blk.example.com/mcp",
                    "headers": { "X-Blank": "" }
                }
            }));
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("BK") && actions[0].contains("disabled"),
                "a blank foreign header must not exempt the entry: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["blk-remote"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a blank header authenticates nothing: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The writer preempts the bearer slot when the same source_key is also
    /// declared on an Authorization secret_headers entry (the historical
    /// Tencent Docs shape: raw-token auth must not gain a Bearer prefix), so
    /// a restore's `env_headers.Authorization` wiring IS that required
    /// bearer field's wiring — the entry is restored enabled, not disabled
    /// by a slot demand the writer never fills.
    #[test]
    fn reconcile_restores_preempted_bearer_field_by_its_raw_authorization_header() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "preempt-r",
                "Preempt",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"preempt-remote","url":"https://preempt.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"Authorization","scheme":"","source_key":"RAW_TOKEN","provider":"p","required":true}],
                    "config_fields":[
                    {"key":"RAW_TOKEN","label":"Token","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            write_installed_ids(&["preempt-r".to_string()]);
            let store = MemoryCredentialStore::default();
            let secret = secret_value("preempt-r");
            store
                .set(
                    &mcp_secret_reference("preempt-r", "header", "RAW_TOKEN"),
                    &secret,
                )
                .unwrap();
            let manager = MarketplaceManager::with_store(store);

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec![
                    "tool 'preempt-r': restored missing remote entry 'preempt-remote'".to_string()
                ],
                "the raw Authorization header wires the preempted key: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["preempt-remote"];
            assert_eq!(
                entry["env_headers"]["Authorization"],
                mcp_secret_env_var("RAW_TOKEN"),
                "the writer's raw-header form: {entry}"
            );
            assert!(
                entry.get("bearer_token_env_var").is_none(),
                "the preempted slot stays unfilled: {entry}"
            );
            assert!(
                entry.get("disabled").is_none(),
                "a writer-shaped, fully wired entry must not be disabled: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A successful install of the preempted shape followed by reconciliation
    /// converges: the install writer's `env_headers.Authorization` is judged
    /// as the key's wiring, so the entry is never disabled — reconfiguring
    /// re-emits the same valid raw header, so a slot demand here would create
    /// an install → disable → reinstall flapping loop with no exit.
    #[test]
    fn reconcile_keeps_installed_raw_authorization_entry_enabled() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "preempt-i",
                "Preempt",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"preempt-remote-i","url":"https://preempt-i.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"Authorization","scheme":"","source_key":"RAW_TOKEN","provider":"p","required":true}],
                    "config_fields":[
                    {"key":"RAW_TOKEN","label":"Token","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            let store = MemoryCredentialStore::default();
            let secret = secret_value("preempt-i");
            store
                .set(
                    &mcp_secret_reference("preempt-i", "header", "RAW_TOKEN"),
                    &secret,
                )
                .unwrap();
            let manager = MarketplaceManager::with_store(store);
            let mut user_config = std::collections::HashMap::new();
            user_config.insert("RAW_TOKEN".to_string(), secret.clone());
            manager.install("preempt-i", &user_config).unwrap();
            assert!(
                read_mcp_json()["servers"]["preempt-remote-i"]
                    .get("bearer_token_env_var")
                    .is_none(),
                "the install writes the raw-header form"
            );

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions.is_empty(),
                "a freshly installed, fully wired entry must converge: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["preempt-remote-i"];
            assert_eq!(
                entry["env_headers"]["Authorization"],
                mcp_secret_env_var("RAW_TOKEN"),
                "the entry is left exactly as installed: {entry}"
            );
            assert!(
                entry.get("disabled").is_none(),
                "no startup pass may flip the installed form: {entry}"
            );

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// The remote twin of the local required-field refusal: the import/upload
    /// path installs with an empty config and no dialog, so a REQUIRED secret
    /// bearer config field whose credential is absent must refuse the
    /// install loud — silence would land the entry enabled-unwired, the
    /// state the credential rule exists to prevent.
    #[test]
    fn install_upload_refuses_remote_required_secret_bearer_config_field() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "rem-r",
                "rem-r",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"rem-remote-r","url":"https://rem.example.com/mcp"}],
                    "config_fields":[
                    {"key":"RB_KEY","label":"key","required":true,"target":"bearer","secret":true}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let error = manager
                .install_upload(
                    "rem-r",
                    store::BundleSource::Upload("rem-r.zip".to_string()),
                )
                .unwrap_err();
            assert!(
                error.contains("RB_KEY") && error.contains("missing secret"),
                "the refusal must name the missing required key: {error}"
            );
            assert!(
                !crate::platform::paths::mcp_config_path().exists(),
                "a refused first install must not leave an mcp.json at all"
            );
        });
    }

    /// An OPTIONAL secret config field the user deliberately left empty (the
    /// config dialog invites exactly that) installs without the wiring in
    /// every mode — the store dialog gates only required fields, the gap
    /// scan excludes optional channels, and the store fallback still serves
    /// a re-install over a configured tool.
    #[test]
    fn install_upload_skips_optional_secret_config_field() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-i",
                "opt-i",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"OPT_API_KEY","label":"key","required":false,"target":"env","secret":true}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("opt-i").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager
                .install_upload(
                    "opt-i",
                    store::BundleSource::Upload("opt-i.zip".to_string()),
                )
                .unwrap_or_else(|error| {
                    panic!("an omitted OPTIONAL key must not fail the install: {error}")
                });
            let entry = &read_mcp_json()["servers"]["opt-i"];
            assert!(
                entry.get("env").is_none(),
                "the skipped optional key must not invent wiring: {entry}"
            );
            assert!(
                entry.get("disabled").is_none(),
                "an optional channel's absence is not a credential gap: {entry}"
            );
        });
    }

    /// A preserved engine-toggle stamp (`enabled: false` + `disabled: true`)
    /// is another writer's converged state: even a fully-wired rebuild keeps
    /// the pair intact, and the note discloses the kept flag instead of a
    /// clearing that no longer happens (the entry still boots for nobody).
    #[test]
    fn reconcile_rebuild_keeps_engine_disabled_stamp_pair() {
        with_temp_home(|| {
            write_local_tool_fixture("stamp-x", true);
            write_installed_ids(&["stamp-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            // Boot 1: the keyless restore writes the entry disabled.
            let boot1 = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                boot1.iter().any(|a| a.contains("written disabled")),
                "{boot1:?}"
            );
            // The key re-enters out of band; the recorded target goes stale
            // (the dead-target repair trigger) while the user's disable —
            // the toggle's both-flags stamp — stands.
            manager
                .credential_store
                .set(&mcp_secret_reference("stamp-x", "env", "AMAP_KEY"), "k1")
                .unwrap();
            let mut stale = read_mcp_json()["servers"]["stamp-x"].clone();
            stale["args"] = serde_json::json!([dead_target_fixture("stale-server.py")]);
            stale["enabled"] = serde_json::Value::Bool(false);
            stale["disabled"] = serde_json::Value::Bool(true);
            let mcp_path = seed_mcp_json(serde_json::json!({ "stamp-x": stale }));

            let boot2 = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(boot2.len(), 1, "{boot2:?}");
            assert!(
                boot2[0].contains("rebuilt")
                    && boot2[0].contains("kept")
                    && !boot2[0].contains("cleared"),
                "a converged stamp must be kept and disclosed, never cleared: {boot2:?}"
            );
            let entry = &read_mcp_json()["servers"]["stamp-x"];
            assert_eq!(
                entry["env"]["AMAP_KEY"],
                serde_json::Value::String(format!("${{{}}}", mcp_secret_env_var("AMAP_KEY"))),
                "the rebuilt entry must be fully wired: {entry}"
            );
            assert_eq!(
                entry["enabled"],
                serde_json::Value::Bool(false),
                "the preserved enabled flag is another writer's state: {entry}"
            );
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "the stamp pair stays converged: {entry}"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A user's bare `disabled: true` — the engine's valid hand-edit stop
    /// (`is_enabled` is `enabled && !disabled`, an omitted `enabled`
    /// defaulting to true) — survives a dead-target repair of a
    /// credential-free tool: the file carries no mark separating that hand
    /// stop from the app's own earlier auto-disable, and a repair is not a
    /// user request to re-enable. Main's repair preserves the same input.
    #[test]
    fn reconcile_repair_keeps_a_disabled_only_entry_disabled() {
        with_temp_home(|| {
            write_local_tool_fixture("keepd-x", false);
            write_installed_ids(&["keepd-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mcp_path = seed_mcp_json(serde_json::json!({
                "keepd-x": {
                    "command": "python3",
                    "args": [dead_target_fixture("stale-server.py")],
                    "disabled": true
                }
            }));

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(actions.len(), 1, "{actions:?}");
            assert!(
                actions[0].contains("rebuilt") && actions[0].contains("kept"),
                "the note must disclose that the preserved disable stands: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["keepd-x"];
            assert_eq!(
                entry["disabled"],
                serde_json::Value::Bool(true),
                "a user's explicit disable must survive repair: {entry}"
            );
            assert!(
                entry.get("enabled").is_none(),
                "the repair must not invent an enabled stamp beside it: {entry}"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    // ===== Round-6 review fix pins (comment 5607809034) =====

    /// A typed-then-cleared OPTIONAL env secret config field (the dialog
    /// submits the cleared field as an empty string) must take the same
    /// omitted path as a never-typed key: its absence is legitimate, and
    /// treating the blank as "a credential the user gave" fails the whole
    /// install with "missing secret". The remote bearer arm has guarded
    /// this exact hazard since round 5; the local arm now does too.
    #[test]
    fn install_treats_a_cleared_optional_env_secret_input_as_absent() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "opt-blank-f",
                "OptBlankF",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "config_fields":[
                    {"key":"OPT_API_KEY","label":"key","required":false,"target":"env","secret":true}
                    ]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("opt-blank-f").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            let mut config = std::collections::HashMap::new();
            config.insert("OPT_API_KEY".to_string(), "".to_string());

            manager
                .install("opt-blank-f", &config)
                .unwrap_or_else(|error| {
                    panic!("a CLEARED optional key must not fail the install: {error}")
                });
            let entry = &read_mcp_json()["servers"]["opt-blank-f"];
            assert!(
                entry.get("env").is_none() || entry["env"].get("OPT_API_KEY").is_none(),
                "the cleared optional key must not invent wiring: {entry}"
            );
        });
    }

    /// The legacy remote channel is existential and its wiring choice must
    /// be DETERMINATE: with every sensitive legacy key resolvable, the
    /// sorted-first key is wired, not whichever `manifest.env`'s HashMap
    /// happens to yield.
    #[test]
    fn install_wires_the_sorted_first_resolving_legacy_key() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "leg-s",
                "LegS",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"leg-s-remote","url":"https://leg-s.example.com/mcp"}],
                    "env":{"ZZZ_API_KEY":"tok-zzz","AAA_API_KEY":"tok-aaa"}"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager
                .install_upload(
                    "leg-s",
                    store::BundleSource::Upload("leg-s.zip".to_string()),
                )
                .expect("a resolvable legacy key must serve the install");
            let entry = &read_mcp_json()["servers"]["leg-s-remote"];
            assert_eq!(
                entry["bearer_token_env_var"],
                mcp_secret_env_var("AAA_API_KEY"),
                "the sorted-first resolvable key must be wired: {entry}"
            );
        });
    }

    /// With mixed resolvability the install must skip the dead key and wire
    /// the resolving one — the same existential judgment the gap scan
    /// applies at startup. Under the order-dependent writer this install
    /// failed whenever the unresolvable key was iterated first.
    #[test]
    fn install_skips_unresolvable_legacy_key_when_another_resolves() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "leg-m",
                "LegM",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"leg-m-remote","url":"https://leg-m.example.com/mcp"}],
                    "env":{"AAA_API_KEY":"","ZZZ_API_KEY":"tok-zzz"}"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager
                .install_upload(
                    "leg-m",
                    store::BundleSource::Upload("leg-m.zip".to_string()),
                )
                .unwrap_or_else(|error| {
                    panic!("one resolvable legacy key must serve the install: {error}")
                });
            let entry = &read_mcp_json()["servers"]["leg-m-remote"];
            assert_eq!(
                entry["bearer_token_env_var"],
                mcp_secret_env_var("ZZZ_API_KEY"),
                "the resolving key must be wired: {entry}"
            );
        });
    }

    /// The fail-loud contract survives the existential rewrite: when NO
    /// legacy key resolves, a direct install still refuses, naming every
    /// missing key (sorted, so the message is deterministic).
    #[test]
    fn install_still_refuses_when_no_legacy_key_resolves() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "leg-n",
                "LegN",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"leg-n-remote","url":"https://leg-n.example.com/mcp"}],
                    "env":{"AAA_API_KEY":"","ZZZ_API_KEY":""}"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let error = manager
                .install_upload(
                    "leg-n",
                    store::BundleSource::Upload("leg-n.zip".to_string()),
                )
                .unwrap_err();
            assert!(
                error.contains("missing secret AAA_API_KEY, ZZZ_API_KEY"),
                "the refusal must name every missing legacy key in sorted order: {error}"
            );
            assert!(
                !crate::platform::paths::mcp_config_path().exists(),
                "a refused first install must not leave an mcp.json at all"
            );
        });
    }

    /// Two secret_headers declaring the SAME header for DIFFERENT source
    /// keys can never be represented — one env-var slot serves one header —
    /// and the writer's former silent overwrite landed a colliding entry
    /// that the credential rule disabled at the very next startup, with a
    /// reinstall fix that never converged. The install now refuses loud,
    /// mirroring the Bearer arm's conflicting-name refusal.
    #[test]
    fn install_refuses_duplicate_custom_secret_headers() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "dup-h",
                "DupH",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"dup-h-remote","url":"https://dup-h.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"X-Api-Key","scheme":"","source_key":"K1","provider":"p"},
                    {"header":"X-Api-Key","scheme":"","source_key":"K2","provider":"p"}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(&mcp_secret_reference("dup-h", "header", "K1"), "t1")
                .unwrap();
            manager
                .credential_store
                .set(&mcp_secret_reference("dup-h", "header", "K2"), "t2")
                .unwrap();

            let error = manager
                .install_upload(
                    "dup-h",
                    store::BundleSource::Upload("dup-h.zip".to_string()),
                )
                .unwrap_err();
            assert!(
                error.contains("multiple secrets for header 'X-Api-Key'"),
                "the refusal must name the contested header: {error}"
            );
            assert!(
                !crate::platform::paths::mcp_config_path().exists(),
                "a refused first install must not leave an mcp.json at all"
            );
        });
    }

    /// A blank secret-header NAME is refused at install instead of landing
    /// `env_headers[""]` — a slot no engine request can send and the
    /// slot-bound oracle would count as wiring, i.e. an installed entry
    /// that can never authenticate.
    #[test]
    fn install_refuses_blank_secret_header_name() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "blank-h",
                "BlankH",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"blank-h-remote","url":"https://blank-h.example.com/mcp"}],
                    "secret_headers":[
                    {"header":" ","scheme":"","source_key":"K1","provider":"p"}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());
            manager
                .credential_store
                .set(&mcp_secret_reference("blank-h", "header", "K1"), "t1")
                .unwrap();

            let error = manager
                .install_upload(
                    "blank-h",
                    store::BundleSource::Upload("blank-h.zip".to_string()),
                )
                .unwrap_err();
            assert!(
                error.contains("header name is blank"),
                "the refusal must state the blank header name: {error}"
            );
            assert!(
                !crate::platform::paths::mcp_config_path().exists(),
                "a refused first install must not leave an mcp.json at all"
            );
        });
    }

    /// An OPTIONAL secret_env channel whose key is absent installs without
    /// the wiring — the same doctrine the config-field arms apply. Under
    /// the required-blind resolver this install failed loud.
    #[test]
    fn install_skips_absent_optional_secret_env() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "ose-i",
                "OseI",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"OPT_SE_KEY","provider":"p","required":false}]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("ose-i").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager
                .install_upload(
                    "ose-i",
                    store::BundleSource::Upload("ose-i.zip".to_string()),
                )
                .unwrap_or_else(|error| {
                    panic!("an absent OPTIONAL secret_env key must not fail the install: {error}")
                });
            let entry = &read_mcp_json()["servers"]["ose-i"];
            assert!(
                entry.get("env").is_none() || entry["env"].get("OPT_SE_KEY").is_none(),
                "the skipped optional channel must not invent wiring: {entry}"
            );
        });
    }

    /// Same doctrine for an OPTIONAL secret_headers channel on the remote
    /// side: absent key, install succeeds, no auth wiring invented.
    #[test]
    fn install_skips_absent_optional_secret_header() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "osh-i",
                "OshI",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"osh-remote","url":"https://osh.example.com/mcp"}],
                    "secret_headers":[
                    {"header":"Authorization","scheme":"Bearer","source_key":"OPT_SH_KEY","provider":"p","required":false}
                    ]"#,
            );
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            manager
                .install_upload(
                    "osh-i",
                    store::BundleSource::Upload("osh-i.zip".to_string()),
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "an absent OPTIONAL secret_headers key must not fail the install: {error}"
                    )
                });
            let entry = &read_mcp_json()["servers"]["osh-remote"];
            assert!(
                entry.get("bearer_token_env_var").is_none() && entry.get("env_headers").is_none(),
                "the skipped optional channel must not invent wiring: {entry}"
            );
        });
    }

    /// An OPTIONAL channel tolerates exactly one store error at install —
    /// [`SecretResolveError::UndeterminableMiss`], the keyring-less-host
    /// case where absence cannot be proven — matching the config-field
    /// arms. A real fault still fails the build.
    #[test]
    fn install_tolerates_undeterminable_miss_for_optional_secret_env() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "ose-u",
                "OseU",
                r#""mcp_tools":[],"command":"python","args":["server.py"],
                    "secret_env":[{"key":"OPT_U_KEY","provider":"p","required":false}]"#,
            );
            std::fs::write(
                mcp_catalog::package_mcp_dir("ose-u").join("server.py"),
                "print('fixture')\n",
            )
            .unwrap();
            let manager = MarketplaceManager::with_store(FaultCredentialStore {
                keyring_unreachable: Some(FaultCredentialStore::always_flag()),
                ..Default::default()
            });

            manager
                .install_upload(
                    "ose-u",
                    store::BundleSource::Upload("ose-u.zip".to_string()),
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "an undeterminable miss on an OPTIONAL channel must not block the \
                            install on a keyring-less host: {error}"
                    )
                });
        });
    }

    /// A servers-map key holding a non-object value is PRESENT, not missing:
    /// the heal overwrites the malformed shape and the note must say so.
    #[test]
    fn reconcile_replaces_malformed_remote_entry_with_truthful_note() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "rp-x",
                "rp-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"rp-remote","url":"https://rp.example.com/mcp"}]"#,
            );
            seed_mcp_json(serde_json::json!({ "rp-remote": "hand-garbage" }));
            write_installed_ids(&["rp-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert_eq!(
                actions,
                vec!["tool 'rp-x': replaced malformed remote entry 'rp-remote'".to_string()],
                "the note must not claim the entry was missing: {actions:?}"
            );
            let entry = &read_mcp_json()["servers"]["rp-remote"];
            assert_eq!(entry["url"], "https://rp.example.com/mcp", "{entry}");

            let mcp_path = paths::mcp_config_path();
            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }

    /// A parseable mcp.json that merely LACKS the servers map is healed
    /// instead of failing every tool's reconcile on every boot; the heal
    /// inserts an empty map (destroying nothing) and other top-level keys
    /// survive. A `servers` key present but not an object stays refused.
    #[test]
    fn reconcile_heals_mcp_json_missing_servers_map() {
        with_temp_home(|| {
            write_tool_manifest_fixture(
                "heal-x",
                "heal-x",
                r#""mcp_tools":[],"command":"","args":[],
                    "servers":[{"name":"heal-remote","url":"https://heal.example.com/mcp"}]"#,
            );
            let mcp_path = paths::mcp_config_path();
            std::fs::create_dir_all(mcp_path.parent().unwrap()).unwrap();
            std::fs::write(&mcp_path, "{\n  \"other_config\": true\n}\n").unwrap();
            write_installed_ids(&["heal-x".to_string()]);
            let manager = MarketplaceManager::with_store(MemoryCredentialStore::default());

            let actions = manager.reconcile_installed_mcp_entries().unwrap();
            assert!(
                actions
                    .iter()
                    .any(|a| a.contains("restored missing remote entry 'heal-remote'")),
                "the restore must proceed on the healed file: {actions:?}"
            );
            let healed = read_mcp_json();
            assert_eq!(
                healed["servers"]["heal-remote"]["url"], "https://heal.example.com/mcp",
                "{healed}"
            );
            assert_eq!(
                healed["other_config"], true,
                "the heal must not destroy unrelated top-level keys: {healed}"
            );

            assert_reconcile_idempotent(&manager, &mcp_path);
        });
    }
}
