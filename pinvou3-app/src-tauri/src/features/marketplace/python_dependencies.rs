//! On-demand installer for locked MCP Python dependencies.
//!
//! Each manifest carries a complete wheel lock per target platform (URL + SHA-256).
//! The installer never invokes the system pip: verified wheels are unpacked into
//! `~/.pinvou3/marketplace/python-envs/<lock-hash>`; identical locks reuse the environment, different locks stay isolated, and the download cache is shared by wheel content hash.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
#[cfg(test)]
use sha2::{Digest, Sha256};

use crate::platform::download::ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT;
use crate::platform::hashing::sha256_file;

/// Per-wheel download cap. Integrity is guaranteed by the sha256 pin, so this
/// bound only has to stop runaway downloads / bomb-like payloads. Legitimate
/// ML-stack wheels (torch CPU ~200 MB, nvidia cu12 >500 MB) exceed the former
/// 64 MiB, so the cap follows real dependency sizes.
const MAX_WHEEL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Cumulative extraction cap for the whole Python environment (overflow-safe
/// checked-add in `extract_wheel`); a torch/numpy stack legitimately exceeds
/// the former 512 MiB. The per-wheel entry count (MAX_WHEEL_ENTRIES) still
/// guards the bomb shape independently. Disclosed trust gap: the running
/// total adds the zip DECLARED entry.size() before the copy, so understated
/// headers can exceed the cap mid-copy; the sha256 pin on the wheel keeps
/// the payload publisher-controlled, which is what makes that acceptable.
const MAX_ENVIRONMENT_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_WHEEL_ENTRIES: usize = 50_000;
const PYTHON_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// Whole wheel-lane wall-clock budget (1800 s, matching the pip lane's
/// `PIP_INSTALL_TOTAL_BUDGET`). Every wheel's `download_verified_blocking` call
/// (connect, headers, body chunks and candidate retries) is clamped to the
/// remaining lane budget via `wheel_download_budget`, and `lane_deadline` is
/// re-checked before each wheel's local extraction starts. Extraction itself
/// is local work bounded by the 4 GiB `MAX_ENVIRONMENT_BYTES` checked-add cap
/// and is not interrupted mid-copy, and post-install Python verification is
/// bounded by `PYTHON_PROBE_TIMEOUT`; the lane never multiplies the network
/// timeout by wheel count times candidate count.
const WHEEL_PREP_TOTAL_BUDGET: Duration = Duration::from_secs(1800);
/// Smallest useful per-wheel download budget: a sub-second remainder would
/// spawn a doomed candidate request that immediately times out and blames the
/// source URLs; treat it as lane-budget exhaustion instead.
const WHEEL_DOWNLOAD_MIN_BUDGET: Duration = Duration::from_secs(1);
const COMPLETE_MARKER: &str = "environment.json";
/// Automatic retry cooldown after a failed startup-repair download. Without it, offline
/// or blocked machines replay the whole serial download timeout chain on the setup path at every startup, stalling engine pool init.
const REPAIR_RETRY_COOLDOWN_SECS: u64 = 600;
static INSTALL_LOCK: Mutex<()> = Mutex::new(());
/// Environment keys prepared by an install/repair that has not yet committed its
/// registration. The old `InstalledPythonEnvironment` held [`INSTALL_LOCK`] until
/// registration, which would invert the lock order once dependency resolution
/// moved outside the marketplace write transaction (uninstall holds the write
/// transaction and then takes `INSTALL_LOCK` in `prune_unused`). A pending key
/// protects the environment from prune without holding any mutex across the
/// marketplace lock acquisition.
static PENDING_ENVIRONMENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static PENDING_MARKER_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Shared non-fatal error text when prune defers because another install or
/// prune currently holds a serialization lock. Callers log and continue.
const PRUNE_BUSY_ERROR: &str =
    "Python environment lane lock busy; prune deferred to the next uninstall/repair";

/// Guards one prepared-but-not-yet-registered environment against prune. Two
/// layers protect it:
/// - Process-local: an entry in `PENDING_ENVIRONMENTS`.
/// - Cross-process: an on-disk `.pending-<key>-<pid>-<unique>` marker file in
///   `environments_root()` written BEFORE `ensure_installed` releases the
///   env-lane lock, so a peer process's `prune_unused` (in another GUI/CLI)
///   also skips `<key>` until this process exits (or drops the reservation).
///   Marker filenames are unique per reservation so dropping one reservation
///   never removes a second reservation's marker for the same key.
///
/// `Drop` never acquires any lock other than the leaf `PENDING_ENVIRONMENTS`
/// mutex, and releases that mutex before removing the marker file.
#[derive(Debug)]
struct PendingEnvironmentReservation {
    environment_key: String,
    marker_path: PathBuf,
}

impl PendingEnvironmentReservation {
    /// Creates the process-local entry and the on-disk marker. Marker creation
    /// failure is returned to the caller: without the cross-process marker a
    /// peer process's `prune_unused` could reclaim the prepared environment
    /// before registration, so preparation must refuse instead of releasing
    /// the env-lane lock with only process-local protection.
    fn new(environment_key: &str) -> Result<Self, String> {
        let process_id = std::process::id();
        let nanos = unique_suffix();
        let sequence = PENDING_MARKER_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let marker_name =
            format!(".pending-{environment_key}-{process_id}-{nanos:016x}{sequence:016x}");
        let marker_path = environments_root().join(marker_name);
        fs::create_dir_all(environments_root())
            .and_then(|()| {
                let mut file = File::create(&marker_path)?;
                file.write_all(environment_key.as_bytes())
            })
            .map_err(|error| {
                let _ = fs::remove_file(&marker_path);
                let message = format!(
                    "failed to write pending Python environment marker {}: {error}",
                    marker_path.display()
                );
                log::warn!("[marketplace] {message}");
                message
            })?;
        PENDING_ENVIRONMENTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(environment_key.to_string());
        Ok(Self {
            environment_key: environment_key.to_string(),
            marker_path,
        })
    }
}

impl Drop for PendingEnvironmentReservation {
    fn drop(&mut self) {
        {
            let mut pending = PENDING_ENVIRONMENTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(index) = pending.iter().position(|key| key == &self.environment_key) {
                pending.remove(index);
            }
        }
        // A failed unlink would leave an own-PID marker whose key is no longer
        // in PENDING_ENVIRONMENTS; collect_live_pending_environment_keys treats
        // that as stale and reclaims it, but retry briefly and log so a
        // persistent failure is visible instead of silently pinning nothing.
        for attempt in 0..3 {
            match std::fs::remove_file(&self.marker_path) {
                Ok(()) => break,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) if attempt == 2 => log::warn!(
                    "[marketplace] failed to remove pending Python environment marker {}: {error}",
                    self.marker_path.display()
                ),
                Err(_) => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        }
    }
}

/// Parses `.pending-<key>-<pid>-<unique>` into `(key, pid)`. Only exact
/// 64-char lowercase sha256 keys and non-zero decimal PIDs are accepted.
fn parse_pending_environment_marker(name: &str) -> Option<(&str, u32)> {
    let rest = name.strip_prefix(".pending-")?;
    let (key, tail) = rest.split_once('-')?;
    if !is_sha256(key) {
        return None;
    }
    let (pid_text, unique) = tail.split_once('-')?;
    if unique.is_empty() || !unique.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return None;
    }
    let pid = pid_text.parse::<u32>().ok().filter(|pid| *pid != 0)?;
    Some((key, pid))
}

/// Returns environment keys protected by on-disk pending markers whose owner
/// PID is still alive. An own-PID marker counts as live only while its key is
/// still registered in the local `PENDING_ENVIRONMENTS` set: a marker left by
/// a failed unlink after its reservation dropped is stale and must not pin the
/// environment for the rest of the process lifetime (PID reuse for a peer
/// marker has the same transient false-positive window; the marker is removed
/// once that PID dies). Stale marker files are removed best-effort so they
/// never block GC permanently. Only regular files are considered; directories
/// and symlinks with a marker-shaped name are never removed here.
fn collect_live_pending_environment_keys(environment_root: &Path) -> HashSet<String> {
    let own_pid = std::process::id();
    let local_pending: HashSet<String> = PENDING_ENVIRONMENTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .cloned()
        .collect();
    let mut keys = HashSet::new();
    if let Ok(entries) = fs::read_dir(environment_root) {
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some((key, pid)) = parse_pending_environment_marker(&name) else {
                continue;
            };
            let live = if pid == own_pid {
                local_pending.contains(key)
            } else {
                crate::platform::os::process_alive(pid)
            };
            if live {
                keys.insert(key.to_string());
            } else {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    keys
}

/// Lock file for cross-process serialization of Python environment staging,
/// install finalization and prune. Lives OUTSIDE `environments_root()` so no
/// prune/cleanup scan ever treats it as an environment artifact.
fn python_envs_lane_lock_path() -> PathBuf {
    crate::platform::paths::pinvou3_home()
        .join("marketplace")
        .join(".python-envs.lock")
}

fn is_env_lane_lock_contention(error: &io::Error) -> bool {
    // Some(33) is Windows ERROR_LOCK_VIOLATION, which can surface from a
    // non-blocking LockFileEx race instead of ErrorKind::WouldBlock.
    error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(33)
}

/// Blocking env-lane lock (in-process per-path mutex → OS flock), modeled on
/// `file_lock::with_file_lock`. Closure form keeps the `fd_lock` guard and its
/// backing file together on this stack.
fn with_env_lane_lock_blocking<F, R>(f: F) -> Result<R, String>
where
    F: FnOnce() -> Result<R, String>,
{
    let lock_path = python_envs_lane_lock_path();
    let process_mutex = super::file_lock::process_mutex_for(&lock_path);
    let _process_guard = process_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = super::file_lock::open_lock_file(&lock_path)?;
    let mut lock = fd_lock::RwLock::new(file);
    let _os_guard = super::file_lock::lock_write_with_transient_retry!(&mut lock)
        .map_err(|error| format!("lock {}: {error}", lock_path.display()))?;
    f()
}

/// Non-blocking env-lane lock for `prune_unused`: returns `Ok(None)` without
/// running `f` when either the in-process mutex or the OS file lock is held by
/// another thread/process. Fail-closed on lock open/lock errors (`Err`), and
/// never runs `f` unlocked.
fn try_with_env_lane_lock<F, R>(f: F) -> Result<Option<R>, String>
where
    F: FnOnce() -> R,
{
    let lock_path = python_envs_lane_lock_path();
    let process_mutex = super::file_lock::process_mutex_for(&lock_path);
    let _process_guard = match process_mutex.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    let file = super::file_lock::open_lock_file(&lock_path)?;
    let mut lock = fd_lock::RwLock::new(file);
    match lock.try_write() {
        Ok(_os_guard) => Ok(Some(f())),
        Err(error) if is_env_lane_lock_contention(&error) => Ok(None),
        Err(error) => Err(format!("lock {}: {error}", lock_path.display())),
    }
}
#[cfg(test)]
static FAIL_NEXT_DOWNLOAD: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
#[cfg(test)]
static FAIL_NEXT_PRUNE_REMOVAL: Mutex<Option<PathBuf>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn fail_next_download_for_test() -> super::FailpointResetGuard {
    super::arm_failpoint(&FAIL_NEXT_DOWNLOAD)
}

#[cfg(test)]
pub(crate) fn take_pending_download_failure_for_test() -> bool {
    FAIL_NEXT_DOWNLOAD.swap(false, std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn pending_download_failure_for_test() -> bool {
    FAIL_NEXT_DOWNLOAD.load(std::sync::atomic::Ordering::SeqCst)
}

#[cfg(test)]
pub(crate) fn fail_next_prune_removal_for_test(path: PathBuf) {
    *FAIL_NEXT_PRUNE_REMOVAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path);
}

#[cfg(test)]
pub(crate) fn repair_cooldown_path_for_test() -> PathBuf {
    repair_cooldown_path()
}

#[cfg(test)]
pub(crate) fn environments_root_for_test() -> PathBuf {
    environments_root()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PythonDependencyLock {
    pub schema_version: u32,
    pub targets: Vec<PythonDependencyTarget>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PythonDependencyTarget {
    /// Matches `paths::connector_platform_dir`, e.g. `windows-x64`.
    pub platform: String,
    /// Must match the running interpreter's major.minor, e.g. `3.13`.
    pub python: String,
    #[serde(default)]
    pub imports: Vec<String>,
    pub wheels: Vec<PythonWheel>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct PythonWheel {
    pub name: String,
    pub version: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Debug)]
pub(super) struct InstalledPythonEnvironment {
    pub site_packages: PathBuf,
    pub python_command: String,
    /// Held from environment readiness until Marketplace finishes the mcp.json and
    /// installed.json registration, so a concurrent uninstall cannot prune the not-yet-referenced environment.
    _reservation: PendingEnvironmentReservation,
}

/// Installs and returns the isolated environment when the lock has a target for the current platform; returns `None` when it does not, and the caller
/// takes the legacy platform compatibility path. An invalid lock or a failed install must error — never degrade silently to unverified pip.
///
/// `respect_retry_cooldown`: startup repair passes `true` — after a download failure the
/// environment enters a cooldown so offline or blocked machines do not replay download timeouts on every startup; explicit UI installs pass `false` and user
/// retries stay unrestricted. Once the environment exists both paths take the marker fast path and the cooldown no longer applies.
///
/// Lock order (never reversed): env-lane lock (in-process mutex → OS flock) →
/// `INSTALL_LOCK` → leaf `PENDING_ENVIRONMENTS`. This function NEVER acquires
/// `MarketplaceWriteTxn` while holding the env-lane lock or `INSTALL_LOCK`; it
/// holds the env-lane lock across staging, download, destination rename and
/// `PendingEnvironmentReservation` marker creation, and releases it only after
/// the on-disk pending marker exists. That makes concurrent `ensure_installed`
/// calls (same or different processes) serialize on destination replacement
/// and keeps `prune_unused` from racing cleanup/finalization.
pub(super) fn ensure_installed(
    lock: &PythonDependencyLock,
    python_command: &str,
    respect_retry_cooldown: bool,
) -> Result<Option<InstalledPythonEnvironment>, String> {
    validate_lock(lock)?;
    let Some(target) = target_for_current_platform(lock) else {
        return Ok(None);
    };

    with_env_lane_lock_blocking(|| {
        let _install_guard = INSTALL_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ensure_installed_with_env_lane(target, python_command, respect_retry_cooldown)
    })
}

fn ensure_installed_with_env_lane(
    target: &PythonDependencyTarget,
    python_command: &str,
    respect_retry_cooldown: bool,
) -> Result<Option<InstalledPythonEnvironment>, String> {
    let environment_key = environment_key(target)?;
    let environment_root = environments_root();
    if let Err(error) = cleanup_stale_install_artifacts(&environment_root, &wheel_cache_root()) {
        log::warn!("[marketplace] recover stale Python dependency artifacts failed: {error}");
    }
    let destination = environment_root.join(&environment_key);
    let site_packages = destination.join("site-packages");

    if marker_matches(&destination, &environment_key)
        && verify_environment(python_command, target, &site_packages).is_ok()
    {
        return Ok(Some(InstalledPythonEnvironment {
            site_packages,
            python_command: python_command.to_string(),
            _reservation: PendingEnvironmentReservation::new(&environment_key)?,
        }));
    }

    if respect_retry_cooldown {
        if let Some(remaining) = repair_cooldown_remaining(&environment_key) {
            return Err(format!(
                "MCP Python dependency download is in the automatic retry cooldown (last startup repair failed), about {remaining} s remaining"
            ));
        }
    }

    fs::create_dir_all(&environment_root)
        .map_err(|e| format!("failed to create the MCP Python environment directory: {e}"))?;
    let cache_root = wheel_cache_root();
    fs::create_dir_all(&cache_root)
        .map_err(|e| format!("failed to create the Python wheel cache: {e}"))?;

    let staging = environment_root.join(format!(
        ".installing-{}-{}",
        std::process::id(),
        unique_suffix()
    ));
    let _ = safe_remove_dir(&staging, &environment_root);
    fs::create_dir_all(staging.join("site-packages"))
        .map_err(|e| format!("failed to create the Python dependency staging directory: {e}"))?;

    let result: Result<(), String> = (|| {
        let mut extracted_bytes = 0_u64;
        // All wheel downloads share one lane deadline. Before each wheel,
        // `wheel_download_budget` re-checks the remaining budget (enforcing a
        // 1 s minimum) and clamps that wheel's whole `download_verified_blocking`
        // call (headers and body chunks across all candidates) to it. Local
        // extraction is bounded by size caps and pre-checked against the lane
        // deadline before it starts (it is not interrupted mid-copy). Budget
        // exhaustion cleans staging and records the retry cooldown below.
        let lane_deadline = std::time::Instant::now() + WHEEL_PREP_TOTAL_BUDGET;
        for wheel in &target.wheels {
            let Some(download_budget) =
                wheel_download_budget(lane_deadline, std::time::Instant::now())
            else {
                return Err(format!(
                    "wheel lane budget of {}s exhausted",
                    WHEEL_PREP_TOTAL_BUDGET.as_secs()
                ));
            };
            validate_wheel(wheel, target)?;
            let cached = cache_root.join(format!("{}.whl", wheel.sha256));
            ensure_cached(wheel, &cached, download_budget)?;
            if std::time::Instant::now() >= lane_deadline {
                return Err(format!(
                    "wheel lane budget of {}s exhausted before extracting {}",
                    WHEEL_PREP_TOTAL_BUDGET.as_secs(),
                    wheel.name
                ));
            }
            extract_wheel(&cached, &staging, &mut extracted_bytes)?;
        }
        verify_environment(python_command, target, &staging.join("site-packages"))?;
        write_marker(&staging, &environment_key, target)?;

        replace_environment_directory(&staging, &destination, &environment_root)?;
        Ok(())
    })();

    if let Err(error) = result {
        let _ = safe_remove_dir(&staging, &environment_root);
        record_repair_cooldown(&environment_key);
        return Err(error);
    }
    clear_repair_cooldown(&environment_key);
    Ok(Some(InstalledPythonEnvironment {
        site_packages: destination.join("site-packages"),
        python_command: python_command.to_string(),
        _reservation: PendingEnvironmentReservation::new(&environment_key)?,
    }))
}

/// Removes isolated environments and wheel caches no longer referenced by any installed MCP. When files are held by a running MCP,
/// the caller logs the error and retries on the next uninstall.
///
/// Removes environments and wheel caches not referenced by `active_locks`,
/// local pending reservations, or live cross-process pending markers.
///
/// Fully non-blocking and fail-closed on lock contention: prune typically runs
/// inside a caller-held `MarketplaceWriteTxn`, while `ensure_installed` holds
/// the env-lane lock and `INSTALL_LOCK` across the whole download lane.
///
/// Global lock order (acyclic):
/// `MarketplaceWriteTxn` (callers only; never acquired here) → non-blocking
/// env-lane try-lock (in-process mutex → OS flock) → non-blocking `INSTALL_LOCK`
/// `try_lock` → `PENDING_ENVIRONMENTS` (leaf mutex only, never held across lock
/// acquisitions or file I/O). Because prune NEVER blocks on either env-lane or
/// `INSTALL_LOCK` — returning `"Python environment lane lock busy; prune
/// deferred to the next uninstall/repair"` on contention before deleting
/// anything — holding
/// `MarketplaceWriteTxn` cannot form an ABBA cycle with `ensure_installed`,
/// which never takes `MarketplaceWriteTxn` under env-lane/`INSTALL_LOCK`.
/// Both call sites (`uninstall` tail and startup repair tail) log and continue
/// on any prune `Err`, and the next uninstall/repair retries the prune.
pub(super) fn prune_unused(active_locks: &[PythonDependencyLock]) -> Result<(), String> {
    match try_with_env_lane_lock(|| prune_unused_with_env_lane(active_locks)) {
        Ok(Some(result)) => result,
        Ok(None) => Err(PRUNE_BUSY_ERROR.to_string()),
        Err(error) => Err(error),
    }
}

fn prune_unused_with_env_lane(active_locks: &[PythonDependencyLock]) -> Result<(), String> {
    let _guard = match INSTALL_LOCK.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::WouldBlock) => {
            return Err(PRUNE_BUSY_ERROR.to_string());
        }
        // Match `.lock()` poison recovery semantics: take the inner data.
        Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
    };
    let mut environment_keys = HashSet::new();
    let mut wheel_hashes = HashSet::new();
    for lock in active_locks {
        validate_lock(lock)?;
        let Some(target) = target_for_current_platform(lock) else {
            continue;
        };
        environment_keys.insert(environment_key(target)?);
        wheel_hashes.extend(target.wheels.iter().map(|wheel| wheel.sha256.clone()));
    }

    // Leaf mutex: cloned and released immediately before filesystem scans.
    let local_pending_environments = {
        PENDING_ENVIRONMENTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    };
    let environment_root = environments_root();
    let mut protected_environment_keys: HashSet<String> =
        local_pending_environments.into_iter().collect();
    protected_environment_keys.extend(collect_live_pending_environment_keys(&environment_root));
    let cache_root = wheel_cache_root();
    let mut cleanup_errors = Vec::new();
    if let Err(error) = cleanup_stale_install_artifacts(&environment_root, &cache_root) {
        cleanup_errors.push(error);
    }
    if let Ok(entries) = fs::read_dir(&environment_root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Only sha256-named directories are candidates: `.pending-*` marker
            // files and non-sha names are never removed here.
            if entry.path().is_dir()
                && is_sha256(&name)
                && !environment_keys.contains(&name)
                && !protected_environment_keys.contains(&name)
            {
                if let Err(error) = remove_prunable_dir(&entry.path(), &environment_root) {
                    cleanup_errors.push(error);
                }
            }
        }
    }

    if let Ok(entries) = fs::read_dir(&cache_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            if path.extension().and_then(|value| value.to_str()) == Some("whl")
                && is_sha256(stem)
                && !wheel_hashes.contains(stem)
            {
                if let Err(error) = remove_prunable_file(&path) {
                    cleanup_errors.push(error);
                }
            }
        }
    }
    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(cleanup_errors.join("; "))
    }
}

pub(super) fn validate_lock(lock: &PythonDependencyLock) -> Result<(), String> {
    if lock.schema_version != 1 {
        return Err(format!(
            "unsupported MCP Python dependency lock version: {}",
            lock.schema_version
        ));
    }
    let mut platforms = HashSet::new();
    for target in &lock.targets {
        if target.platform.trim().is_empty() || target.python.trim().is_empty() {
            return Err("MCP Python dependency lock is missing platform or python".to_string());
        }
        if !platforms.insert(&target.platform) {
            return Err(format!(
                "MCP Python dependency lock has duplicate platforms: {}",
                target.platform
            ));
        }
        if target.wheels.is_empty() {
            return Err(format!(
                "MCP Python dependency lock platform {} has no wheels",
                target.platform
            ));
        }
        if target.imports.is_empty() {
            return Err(format!(
                "MCP Python dependency lock platform {} declares no imports to verify",
                target.platform
            ));
        }
        for wheel in &target.wheels {
            validate_wheel(wheel, target)?;
        }
    }
    Ok(())
}

fn target_for_current_platform(lock: &PythonDependencyLock) -> Option<&PythonDependencyTarget> {
    let platform = crate::platform::paths::connector_platform_dir(
        std::env::consts::OS,
        std::env::consts::ARCH,
    )?;
    target_for_platform(lock, platform)
}

fn target_for_platform<'a>(
    lock: &'a PythonDependencyLock,
    platform: &str,
) -> Option<&'a PythonDependencyTarget> {
    lock.targets
        .iter()
        .find(|target| target.platform == platform)
}

fn validate_wheel(wheel: &PythonWheel, target: &PythonDependencyTarget) -> Result<(), String> {
    if wheel.name.trim().is_empty() || wheel.version.trim().is_empty() {
        return Err("Python wheel is missing name or version".to_string());
    }
    if !wheel.filename.ends_with(".whl")
        || wheel.filename.contains('/')
        || wheel.filename.contains('\\')
    {
        return Err(format!("invalid Python wheel filename: {}", wheel.filename));
    }
    if !is_sha256(&wheel.sha256) {
        return Err(format!("invalid Python wheel SHA-256: {}", wheel.name));
    }
    let url = reqwest::Url::parse(&wheel.url)
        .map_err(|e| format!("invalid Python wheel download URL: {e}"))?;
    if url.scheme() != "https" || !is_official_wheel_host(&url) {
        return Err(format!(
            "Python wheel '{}' must come from the trusted HTTPS host",
            wheel.name
        ));
    }
    if url.path_segments().and_then(Iterator::last) != Some(wheel.filename.as_str()) {
        return Err(format!(
            "Python wheel '{}' filename does not match its download URL",
            wheel.name
        ));
    }
    if !wheel_matches_target(&wheel.filename, target) {
        return Err(format!(
            "Python wheel '{}' is incompatible with the locked target {} (Python {})",
            wheel.name, target.platform, target.python
        ));
    }
    Ok(())
}

/// Mirrors the packaging gate (`Test-PythonWheelTarget` in resolve-runtime.ps1): a
/// wheel's interpreter/ABI/platform tags must be compatible with the locked target so
/// a self-consistent but wrong-platform URL fails validation instead of failing later
/// at the post-install import probe.
fn wheel_matches_target(filename: &str, target: &PythonDependencyTarget) -> bool {
    if target.platform != "windows-x64" {
        // The packaging gate defines tag rules for the windows-x64 target only; other
        // platforms have no tag contract to check yet.
        return true;
    }
    let Some((major, minor)) = python_version_digits(&target.python) else {
        return false;
    };
    let target_python_tag = format!("cp{major}{minor}");
    let Some((python_tags, abi_tags, platform_tags)) =
        split_wheel_tags(filename.strip_suffix(".whl").unwrap_or(filename))
    else {
        return false;
    };
    let is_tag = |tag: &str| {
        !tag.is_empty()
            && tag
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    };
    python_tags.split('.').any(|python_tag| {
        abi_tags.split('.').any(|abi_tag| {
            platform_tags.split('.').any(|platform_tag| {
                if !is_tag(python_tag) || !is_tag(abi_tag) || !is_tag(platform_tag) {
                    return false;
                }
                let pure = abi_tag == "none"
                    && (python_tag == target_python_tag
                        || is_compatible_pure_tag(python_tag, major, minor));
                let exact = python_tag == target_python_tag && abi_tag == target_python_tag;
                let stable = abi_tag == "abi3"
                    && interpreter_tag_version(python_tag, "cp").is_some_and(
                        |(tag_major, tag_minor)| {
                            tag_major == major
                                && (tag_major > 3 || tag_minor >= 2)
                                && tag_minor <= minor
                        },
                    );
                if platform_tag == "win_amd64" {
                    exact || stable || pure
                } else {
                    platform_tag == "any" && pure
                }
            })
        })
    })
}

/// Splits the trailing `-{python}-{abi}-{platform}` tag block off a wheel filename
/// stem; at least one distribution/version segment must precede the tags.
fn split_wheel_tags(stem: &str) -> Option<(&str, &str, &str)> {
    let mut segments = stem.rsplitn(4, '-');
    let platform_tags = segments.next()?;
    let abi_tags = segments.next()?;
    let python_tags = segments.next()?;
    if segments.next().is_none() {
        return None;
    }
    Some((python_tags, abi_tags, platform_tags))
}

/// `cp313`/`py39`-style interpreter tags encode a single-digit major followed by the
/// minor digits, matching `Get-PythonInterpreterTagVersion` in resolve-runtime.ps1.
fn interpreter_tag_version(tag: &str, prefix: &str) -> Option<(u32, u32)> {
    let digits = tag.strip_prefix(prefix)?;
    if digits.len() < 2 || !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((digits[..1].parse().ok()?, digits[1..].parse().ok()?))
}

fn is_compatible_pure_tag(tag: &str, major: u32, minor: u32) -> bool {
    tag == format!("py{major}")
        || interpreter_tag_version(tag, "py")
            .is_some_and(|(tag_major, tag_minor)| tag_major == major && tag_minor <= minor)
}

fn python_version_digits(python: &str) -> Option<(u32, u32)> {
    let (major, minor) = python.split_once('.')?;
    if !major.chars().all(|c| c.is_ascii_digit()) || !minor.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Trust source for lock manifest URLs: the PyPI official CDN only. Manifest
/// validation (validate_wheel) gates on this; the Tsinghua TUNA mirror is only
/// a candidate derived at download time (see [`is_allowed_wheel_host`]) and
/// must not be written into a lock directly.
fn is_official_wheel_host(url: &reqwest::Url) -> bool {
    matches!(url.host_str(), Some("files.pythonhosted.org"))
}

/// Wheel sources trusted by the download path: the PyPI official CDN and its
/// CN mirror (Tsinghua TUNA, identical path structure). Used to gate download
/// candidates and redirects; bytes always pass the sha256 pin from the
/// manifest.
fn is_allowed_wheel_host(url: &reqwest::Url) -> bool {
    matches!(
        url.host_str(),
        Some("files.pythonhosted.org") | Some("pypi.tuna.tsinghua.edu.cn")
    )
}

/// files.pythonhosted.org and the Tsinghua TUNA mirror share the
/// `/packages/...` path structure, so only the host needs replacing; other
/// URLs derive no mirror (returns `None`).
fn pythonhosted_mirror_url(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if parsed.host_str() != Some("files.pythonhosted.org") {
        return None;
    }
    // Path only: official CDN wheel URLs carry no query/fragment; even if one
    // appears it does not become a mirror candidate (bytes from both sources
    // pass the same sha256 pin, a missing query only affects the cache hit,
    // not integrity), and the official candidate still carries the original
    // query as fallback.
    Some(format!(
        "https://pypi.tuna.tsinghua.edu.cn{}",
        parsed.path()
    ))
}

/// Wheel download URLs tried in order: the CN mirror first (CN networks often
/// cannot reach the PyPI official CDN or are extremely slow), with the
/// official source as fallback. Bytes from both sources pass the same sha256
/// pin; if the mirror is tampered with, verification intercepts it and the
/// next candidate is tried.
fn wheel_download_urls(wheel: &PythonWheel) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(mirror) = pythonhosted_mirror_url(&wheel.url) {
        urls.push(mirror);
    }
    urls.push(wheel.url.clone());
    urls
}

fn environment_key(target: &PythonDependencyTarget) -> Result<String, String> {
    let serialized = serde_json::to_vec(target)
        .map_err(|e| format!("failed to serialize MCP Python dependency lock: {e}"))?;
    Ok(crate::platform::hashing::sha256_hex(&serialized))
}

fn environments_root() -> PathBuf {
    crate::platform::paths::pinvou3_home()
        .join("marketplace")
        .join("python-envs")
}

fn wheel_cache_root() -> PathBuf {
    crate::platform::paths::pinvou3_home()
        .join("cache")
        .join("python-wheels")
}

fn repair_cooldown_path() -> PathBuf {
    crate::platform::paths::pinvou3_home()
        .join("marketplace")
        .join("python-repair-cooldown.json")
}

/// Retry cooldown markers: environment key -> last automatic repair failure in Unix seconds. Corrupt or unreadable state is treated as empty:
/// the cooldown only gates when an automatic retry may run and never escalates into an install failure.
fn read_repair_cooldown() -> std::collections::HashMap<String, u64> {
    match fs::read_to_string(repair_cooldown_path()) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_else(|error| {
            log::warn!("[marketplace] ignoring invalid Python repair cooldown state: {error}");
            std::collections::HashMap::new()
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            std::collections::HashMap::new()
        }
        Err(error) => {
            log::warn!("[marketplace] failed to read Python repair cooldown state: {error}");
            std::collections::HashMap::new()
        }
    }
}

fn write_repair_cooldown(entries: &std::collections::HashMap<String, u64>) {
    let path = repair_cooldown_path();
    if entries.is_empty() {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                log::warn!("[marketplace] failed to clear Python repair cooldown state: {error}")
            }
        }
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match serde_json::to_vec(entries) {
        Ok(bytes) => {
            if let Err(error) = crate::platform::filesystem::atomic_write_private(&path, &bytes) {
                log::warn!("[marketplace] failed to persist Python repair cooldown state: {error}");
            }
        }
        Err(error) => {
            log::warn!("[marketplace] failed to serialize Python repair cooldown state: {error}")
        }
    }
}

fn repair_cooldown_remaining(environment_key: &str) -> Option<u64> {
    let failed_at = *read_repair_cooldown().get(environment_key)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    (failed_at + REPAIR_RETRY_COOLDOWN_SECS).checked_sub(now)
}

fn record_repair_cooldown(environment_key: &str) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let mut entries = read_repair_cooldown();
    entries.insert(environment_key.to_string(), now);
    write_repair_cooldown(&entries);
}

fn clear_repair_cooldown(environment_key: &str) {
    let mut entries = read_repair_cooldown();
    if entries.remove(environment_key).is_some() {
        write_repair_cooldown(&entries);
    }
}

/// The legacy pip fallback has no per-platform environment, so key its cooldown
/// on the whole lock payload instead of a single target.
fn fallback_cooldown_key(lock: &PythonDependencyLock) -> Result<String, String> {
    let serialized = serde_json::to_vec(lock)
        .map_err(|e| format!("failed to serialize MCP Python dependency lock: {e}"))?;
    Ok(crate::platform::hashing::sha256_hex(&serialized))
}

/// Cooldown plumbing for the legacy pip fallback taken when the lock has no
/// target for the current platform (non-Windows). Same semantics as the wheel
/// path: automatic startup repair defers, explicit installs stay unrestricted
/// and clear the marker on success.
pub(super) fn pip_fallback_cooldown_remaining(lock: &PythonDependencyLock) -> Option<u64> {
    repair_cooldown_remaining(&fallback_cooldown_key(lock).ok()?)
}

pub(super) fn record_pip_fallback_cooldown(lock: &PythonDependencyLock) {
    if let Ok(key) = fallback_cooldown_key(lock) {
        record_repair_cooldown(&key);
    }
}

pub(super) fn clear_pip_fallback_cooldown(lock: &PythonDependencyLock) {
    if let Ok(key) = fallback_cooldown_key(lock) {
        clear_repair_cooldown(&key);
    }
}

fn marker_matches(environment: &Path, expected_key: &str) -> bool {
    let Ok(content) = fs::read_to_string(environment.join(COMPLETE_MARKER)) else {
        return false;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&content) else {
        return false;
    };
    value
        .get("environment_key")
        .and_then(|value| value.as_str())
        == Some(expected_key)
        && environment.join("site-packages").is_dir()
}

fn write_marker(
    environment: &Path,
    environment_key: &str,
    target: &PythonDependencyTarget,
) -> Result<(), String> {
    let marker = serde_json::json!({
        "schema_version": 1,
        "environment_key": environment_key,
        "platform": target.platform,
        "python": target.python,
        "wheels": target.wheels,
    });
    let json = serde_json::to_vec_pretty(&marker)
        .map_err(|e| format!("failed to serialize the Python environment marker: {e}"))?;
    let mut file = File::create(environment.join(COMPLETE_MARKER))
        .map_err(|e| format!("failed to create the Python environment marker: {e}"))?;
    file.write_all(&json)
        .and_then(|()| file.sync_all())
        .map_err(|e| format!("failed to write the Python environment marker: {e}"))
}

/// Budget for one wheel's `download_verified_blocking` call: the lane's
/// remaining duration clamped to [`ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT`], or
/// `None` when the lane deadline has passed or less than
/// [`WHEEL_DOWNLOAD_MIN_BUDGET`] (1 s) remains (avoiding doomed sub-second
/// candidate requests that blame healthy sources). Pure helper mirroring the
/// pip lane's `pip_attempt_budget`; `download_verified_blocking` enforces the
/// returned duration as an absolute deadline checked before every body chunk
/// and candidate step. Each reqwest blocking header/read window is additionally
/// capped by the shared 60 s idle ceiling, so after the cutoff at most one bounded
/// idle window (<= 60 s) plus local write/sync tail can still run rather than a
/// fresh full remaining budget per read. Local extract/verify after the download
/// is bounded separately by size caps and `PYTHON_PROBE_TIMEOUT`.
fn wheel_download_budget(
    lane_deadline: std::time::Instant,
    now: std::time::Instant,
) -> Option<Duration> {
    let remaining = lane_deadline.saturating_duration_since(now);
    if remaining < WHEEL_DOWNLOAD_MIN_BUDGET {
        return None;
    }
    Some(remaining.min(ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT))
}

fn ensure_cached(
    wheel: &PythonWheel,
    destination: &Path,
    download_budget: Duration,
) -> Result<(), String> {
    #[cfg(test)]
    if FAIL_NEXT_DOWNLOAD.swap(false, std::sync::atomic::Ordering::SeqCst) {
        return Err(format!(
            "test injection: failed to download Python dependency {}",
            wheel.name
        ));
    }
    if sha256_file(destination).is_ok_and(|actual| actual == wheel.sha256) {
        return Ok(());
    }

    let part_extension = format!("part-{}", std::process::id());
    let spec = crate::platform::download::BlockingArtifactDownload {
        user_agent: "Pinvou-Agent python-dependency-installer",
        log_tag: "marketplace",
        subject: &wheel.name,
        max_bytes: MAX_WHEEL_BYTES,
        expected_sha256: &wheel.sha256,
        part_extension: &part_extension,
        redirect_guard: wheel_redirect_guard,
    };
    let localize = |failure: &crate::platform::download::BlockingDownloadFailure| {
        localize_wheel_download_failure(failure, wheel)
    };
    match crate::platform::download::download_verified_blocking(
        &spec,
        &wheel_download_urls(wheel),
        destination,
        &localize,
        // Total deadline for this whole download call, clamped to the lane's
        // remaining budget rather than multiplying 900 s by candidates/wheels.
        download_budget,
    ) {
        Ok(_) => Ok(()),
        Err(crate::platform::download::BlockingDownloadError::ClientBuild(e)) => Err(format!(
            "failed to build the Python dependency download client: {e}"
        )),
        Err(crate::platform::download::BlockingDownloadError::Exhausted {
            failures,
            budget_reason,
        }) => Err(wheel_download_exhausted_summary(
            &wheel.name,
            &failures,
            budget_reason.as_deref(),
        )),
    }
}

fn wheel_download_exhausted_summary(
    wheel_name: &str,
    failures: &[String],
    budget_reason: Option<&str>,
) -> String {
    crate::platform::download::blocked_download_exhausted_summary(
        &format!("Python dependency {wheel_name}"),
        &format!("Python dependency {wheel_name} has no download URL"),
        failures,
        budget_reason,
    )
}

/// Redirect policy of the wheel lane (unchanged wording): refuse hops beyond
/// 10, any hop leaving HTTPS, and any hop leaving the trusted wheel hosts —
/// named at the redirect instead of letting the 3xx body fail the later
/// checksum comparison with a misleading mismatch error.
fn wheel_redirect_guard(hops: usize, url: &reqwest::Url) -> Option<String> {
    if hops >= 10 || url.scheme() != "https" || !is_allowed_wheel_host(url) {
        Some(format!(
            "Python wheel redirect left the trusted host: {url}"
        ))
    } else {
        None
    }
}

/// Wheel lane's wording for the shared skeleton's failure steps (kept
/// verbatim from the pre-#817 body).
fn localize_wheel_download_failure(
    failure: &crate::platform::download::BlockingDownloadFailure,
    wheel: &PythonWheel,
) -> String {
    use crate::platform::download::BlockingDownloadFailure as F;
    match failure {
        F::InvalidUrl(url) => format!("invalid or non-HTTPS Python wheel URL: {url}"),
        // The shared skeleton redacts userinfo from the reqwest error text
        // before handing it over (the wheel lane pre-#817 echoed the URL
        // verbatim here; mirror prefixes can carry credentials, same
        // exposure the connector lane already closed in round-40).
        F::Request(text) => format!(
            "failed to download Python dependency {}: {text}",
            wheel.name
        ),
        F::TooLarge => format!(
            "Python dependency {} exceeds the {} GiB safety limit",
            wheel.name,
            MAX_WHEEL_BYTES / (1024 * 1024 * 1024)
        ),
        F::CreatePart(e) => format!("failed to create the wheel staging file: {e}"),
        F::WritePart(e) => format!("failed to save the wheel: {e}"),
        F::ReadBody(text) => format!(
            "failed to download Python dependency {}: {text}",
            wheel.name
        ),
        F::SyncPart(e) => format!("failed to sync the wheel staging file: {e}"),
        F::HashRead(e) => format!("failed to read the wheel: {e}"),
        F::ShaMismatch { expected, actual } => format!(
            "Python dependency {} checksum mismatch (expected {expected}, got {actual})",
            wheel.name
        ),
        F::ReplaceDest(e) => format!("failed to replace the wheel cache: {e}"),
        F::Promote(e) => format!("failed to save the wheel cache: {e}"),
    }
}

/// `.part` staging -> sha256 verification -> atomic rename, wheel lane
/// wording; the mechanism lives in
/// `platform::download::persist_verified_download_with_sync` (#817 B5) and
/// this wrapper exists for the feature's injectable-reader/sync tests.
fn persist_wheel_download<R: Read>(
    reader: &mut R,
    destination: &Path,
    wheel: &PythonWheel,
) -> Result<(), String> {
    persist_wheel_download_with_sync(reader, destination, wheel, File::sync_all)
}

fn persist_wheel_download_with_sync<R, S>(
    reader: &mut R,
    destination: &Path,
    wheel: &PythonWheel,
    sync: S,
) -> Result<(), String>
where
    R: Read,
    S: FnOnce(&File) -> io::Result<()>,
{
    let part_extension = format!("part-{}", std::process::id());
    crate::platform::download::persist_verified_download_with_sync(
        reader,
        destination,
        &wheel.sha256,
        MAX_WHEEL_BYTES,
        &part_extension,
        sync,
        None,
    )
    .map_err(|failure| localize_wheel_download_failure(&failure, wheel))
}

fn extract_wheel(
    wheel_path: &Path,
    environment: &Path,
    extracted_bytes: &mut u64,
) -> Result<(), String> {
    let file = File::open(wheel_path).map_err(|e| format!("failed to open the wheel: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("failed to read the wheel: {e}"))?;
    if archive.len() > MAX_WHEEL_ENTRIES {
        return Err("Python wheel exceeds the entry count safety limit".to_string());
    }
    let site_packages = environment.join("site-packages");
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("failed to read the wheel entry: {e}"))?;
        let name = entry
            .name()
            .map_err(|e| format!("failed to read the wheel entry name: {e}"))?;
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(format!(
                "Python wheel contains a disallowed symlink: {name}"
            ));
        }
        let Some(enclosed) = entry.enclosed_name() else {
            return Err(format!("Python wheel contains an unsafe path: {name}"));
        };
        let Some(relative) = wheel_install_relative_path(&enclosed) else {
            continue;
        };
        *extracted_bytes = extracted_bytes
            .checked_add(entry.size())
            .ok_or_else(|| "Python wheel extraction size overflow".to_string())?;
        if *extracted_bytes > MAX_ENVIRONMENT_BYTES {
            return Err(format!(
                "MCP Python dependencies exceed the {} GiB extraction safety limit",
                MAX_ENVIRONMENT_BYTES / (1024 * 1024 * 1024)
            ));
        }
        let output = site_packages.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&output)
                .map_err(|e| format!("failed to create the wheel directory: {e}"))?;
            continue;
        }
        if let Some(parent) = output.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create the wheel directory: {e}"))?;
        }
        let mut output_file = File::create(&output)
            .map_err(|e| format!("failed to create the wheel file {}: {e}", output.display()))?;
        io::copy(&mut entry, &mut output_file)
            .map_err(|e| format!("failed to extract the wheel file {}: {e}", output.display()))?;
    }
    Ok(())
}

fn wheel_install_relative_path(path: &Path) -> Option<PathBuf> {
    let mut components = path.components();
    let first = components.next()?.as_os_str().to_string_lossy();
    if first.ends_with(".data") {
        let kind = components.next()?.as_os_str().to_string_lossy();
        if kind != "purelib" && kind != "platlib" {
            return None;
        }
        let rest = components.collect::<PathBuf>();
        (!rest.as_os_str().is_empty()).then_some(rest)
    } else {
        Some(path.to_path_buf())
    }
}

fn verify_environment(
    python_command: &str,
    target: &PythonDependencyTarget,
    site_packages: &Path,
) -> Result<(), String> {
    let (major, minor) = parse_python_version(&target.python)?;
    let code = "import importlib,sys; expected=(int(sys.argv[1]),int(sys.argv[2])); assert sys.version_info[:2] == expected, f'expected Python {expected[0]}.{expected[1]}, got {sys.version_info[0]}.{sys.version_info[1]}'; sys.path.insert(0,sys.argv[3]); [importlib.import_module(name) for name in sys.argv[4:]]";
    let mut command = Command::new(python_command);
    command
        .args(["-I", "-S", "-B"])
        .arg("-c")
        .arg(code)
        .arg(major.to_string())
        .arg(minor.to_string())
        .arg(site_packages)
        .args(&target.imports);
    let output = run_python_probe(command, "Pinvou Python dependency verification")?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    let detail = utf8_tail(detail, 4096);
    Err(if detail.is_empty() {
        format!(
            "MCP Python dependency verification failed (exit={})",
            output.status
        )
    } else {
        format!("MCP Python dependency verification failed: {detail}")
    })
}

fn run_python_probe(command: Command, operation: &str) -> Result<Output, String> {
    crate::platform::process::output_with_timeout_and_kill_tree(command, PYTHON_PROBE_TIMEOUT)
        .map_err(|error| format!("{operation} failed: {error}"))
}

fn parse_python_version(value: &str) -> Result<(u8, u8), String> {
    let mut parts = value.split('.');
    let major = parts
        .next()
        .and_then(|value| value.parse::<u8>().ok())
        .ok_or_else(|| format!("invalid Python version: {value}"))?;
    let minor = parts
        .next()
        .and_then(|value| value.parse::<u8>().ok())
        .ok_or_else(|| format!("invalid Python version: {value}"))?;
    if parts.next().is_some() {
        return Err(format!("invalid Python version: {value}"));
    }
    Ok((major, minor))
}

fn utf8_tail(value: &str, max_bytes: usize) -> &str {
    if value.len() <= max_bytes {
        return value;
    }
    let mut start = value.len() - max_bytes;
    while !value.is_char_boundary(start) {
        start += 1;
    }
    &value[start..]
}

/// Allocates a fresh `.installing-<pid>-<digits>` backup path, adding an
/// incrementing attempt counter to the suffix so a clock stuck at/before epoch
/// (unique_suffix() == 0) cannot spin forever on the same colliding name.
fn allocate_environment_backup_directory<F>(
    root: &Path,
    staging: &Path,
    mut next_suffix: F,
) -> Result<PathBuf, String>
where
    F: FnMut() -> u128,
{
    let mut attempt: u64 = 0;
    loop {
        let suffix = next_suffix().saturating_add(u128::from(attempt));
        let candidate = root.join(format!(".installing-{}-{suffix}", std::process::id()));
        if candidate != staging && !candidate.exists() {
            return Ok(candidate);
        }
        attempt = attempt.checked_add(1).ok_or_else(|| {
            "failed to allocate a backup path for the MCP Python environment".to_string()
        })?;
    }
}

fn replace_environment_directory(
    staging: &Path,
    destination: &Path,
    root: &Path,
) -> Result<(), String> {
    let backup = allocate_environment_backup_directory(root, staging, unique_suffix)?;

    let backed_up = destination.exists();
    if backed_up {
        fs::rename(destination, &backup)
            .map_err(|e| format!("failed to back up existing MCP Python environment: {e}"))?;
    }

    if let Err(rename_error) = fs::rename(staging, destination) {
        if backed_up {
            if let Err(restore_error) = fs::rename(&backup, destination) {
                return Err(format!(
                    "failed to finalize the MCP Python dependency install: {rename_error}; restoring previous environment also failed: {restore_error} (backup kept at {})",
                    backup.display()
                ));
            }
        }
        return Err(format!(
            "failed to finalize the MCP Python dependency install: {rename_error}"
        ));
    }

    if backed_up {
        let _ = safe_remove_dir(&backup, root);
    }
    Ok(())
}

fn safe_remove_dir(path: &Path, root: &Path) -> Result<(), String> {
    if !path.starts_with(root) || path == root {
        return Err(format!(
            "refusing to remove Python dependency directory: {}",
            path.display()
        ));
    }
    if path.exists() {
        fs::remove_dir_all(path)
            .map_err(|e| format!("failed to remove the Python dependency directory: {e}"))?;
    }
    Ok(())
}

/// Conservative stale-artifact cleanup, called only while holding BOTH the
/// env-lane lock and `INSTALL_LOCK`. Defense in depth alongside that lock: a
/// `.installing-<pid>-<suffix>` directory or `<sha>.part-<pid>` file is removed
/// ONLY when its embedded `<pid>` parses to a u32 AND
/// `process_alive(pid)` is false, so a peer process's live staging directory
/// or in-flight download is never deleted out from under it. Names whose PID
/// fails to parse (e.g. u32 overflow) are kept rather than guessed stale;
/// `.pending-*` markers and other names never match these patterns.
fn cleanup_stale_install_artifacts(
    environment_root: &Path,
    cache_root: &Path,
) -> Result<(), String> {
    let mut cleanup_errors = Vec::new();
    if let Ok(entries) = fs::read_dir(environment_root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_directory = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_directory
                && is_staging_environment_name(&name)
                && staging_process_id(&name)
                    .is_some_and(|pid| !crate::platform::os::process_alive(pid))
            {
                if let Err(error) = remove_prunable_dir(&entry.path(), environment_root) {
                    cleanup_errors.push(error);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(cache_root) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_file = entry.file_type().is_ok_and(|kind| kind.is_file());
            if is_file
                && is_partial_wheel_name(&name)
                && partial_wheel_process_id(&name)
                    .is_some_and(|pid| !crate::platform::os::process_alive(pid))
            {
                if let Err(error) = remove_prunable_file(&entry.path()) {
                    cleanup_errors.push(error);
                }
            }
        }
    }
    if cleanup_errors.is_empty() {
        Ok(())
    } else {
        Err(cleanup_errors.join("; "))
    }
}

fn is_staging_environment_name(name: &str) -> bool {
    let Some(suffix) = name.strip_prefix(".installing-") else {
        return false;
    };
    let Some((process_id, unique_id)) = suffix.split_once('-') else {
        return false;
    };
    !process_id.is_empty()
        && process_id.bytes().all(|byte| byte.is_ascii_digit())
        && !unique_id.is_empty()
        && unique_id.bytes().all(|byte| byte.is_ascii_digit())
}

fn is_partial_wheel_name(name: &str) -> bool {
    let Some((hash, process_id)) = name.split_once(".part-") else {
        return false;
    };
    is_sha256(hash)
        && !process_id.is_empty()
        && process_id.bytes().all(|byte| byte.is_ascii_digit())
}

fn staging_process_id(name: &str) -> Option<u32> {
    name.strip_prefix(".installing-")?
        .split_once('-')?
        .0
        .parse()
        .ok()
}

fn partial_wheel_process_id(name: &str) -> Option<u32> {
    name.split_once(".part-")?.1.parse().ok()
}

fn remove_prunable_dir(path: &Path, root: &Path) -> Result<(), String> {
    #[cfg(test)]
    {
        let mut fail_path = FAIL_NEXT_PRUNE_REMOVAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if fail_path.as_deref() == Some(path) {
            *fail_path = None;
            return Err(
                "test injection: failed to remove the Python dependency directory".to_string(),
            );
        }
    }
    safe_remove_dir(path, root)
}

fn remove_prunable_file(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("failed to remove the unused Python wheel: {e}"))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn unique_suffix() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    /// The download/extract error strings derive their figures from these
    /// constants (an earlier draft hardcoded "2 GiB"/"4 GiB", so a constant
    /// change would have left both strings lying silently — r6 review). Pin
    /// the shipped values so a loosening is loud on both fronts.
    #[test]
    fn python_size_caps_match_the_register() {
        assert_eq!(MAX_WHEEL_BYTES, 2 * 1024 * 1024 * 1024);
        assert_eq!(MAX_ENVIRONMENT_BYTES, 4 * 1024 * 1024 * 1024);
    }

    /// A prepared-but-not-yet-registered environment is protected from prune
    /// by its pending reservation without holding INSTALL_LOCK across the
    /// marketplace lock acquisition; dropping the reservation re-enables prune.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn pending_environment_reservation_protects_from_prune_until_drop() {
        crate::platform::test_support::with_temp_home("pinvou-python-cleanup-test", || {
            let environment_key = "c".repeat(64);
            let environment = environments_root().join(&environment_key);
            fs::create_dir_all(&environment).unwrap();
            let reservation =
                PendingEnvironmentReservation::new(&environment_key).expect("reservation");
            assert!(reservation.marker_path.is_file());
            prune_unused(&[]).unwrap();
            assert!(
                environment.is_dir(),
                "a pending reservation must keep the prepared environment from prune"
            );
            drop(reservation);
            prune_unused(&[]).unwrap();
            assert!(
                !environment.exists(),
                "dropping the reservation must let the next prune reclaim the environment"
            );
            assert_eq!(
                fs::read_dir(environments_root())
                    .map(|entries| entries
                        .flatten()
                        .filter(|entry| entry
                            .file_name()
                            .to_string_lossy()
                            .starts_with(".pending-"))
                        .count())
                    .unwrap_or(0),
                0,
                "dropping the last reservation must remove its marker file"
            );
        });
    }

    /// Distinct reservations for the same key get distinct marker files, so
    /// dropping one never deletes the other's protection.
    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn duplicate_key_reservations_have_independent_markers() {
        crate::platform::test_support::with_temp_home("pinvou-python-marker-uniqueness", || {
            let environment_key = "a".repeat(64);
            let environment = environments_root().join(&environment_key);
            fs::create_dir_all(&environment).unwrap();
            let first =
                PendingEnvironmentReservation::new(&environment_key).expect("first reservation");
            let second =
                PendingEnvironmentReservation::new(&environment_key).expect("second reservation");
            assert_ne!(first.marker_path, second.marker_path);
            drop(first);
            prune_unused(&[]).unwrap();
            assert!(
                environment.is_dir(),
                "second reservation still protects the env"
            );
            assert!(second.marker_path.is_file());
            drop(second);
            prune_unused(&[]).unwrap();
            assert!(!environment.exists());
        });
    }

    /// Marker creation failure must refuse the reservation instead of
    /// silently falling back to process-local protection only.
    #[test]
    fn pending_environment_reservation_refuses_when_marker_cannot_be_written() {
        crate::platform::test_support::with_temp_home("pinvou-python-marker-fail", || {
            let environment_key = "e".repeat(64);
            let root = environments_root();
            fs::create_dir_all(root.parent().unwrap()).unwrap();
            // A regular file where the environments directory must be makes
            // create_dir_all/create fail deterministically.
            fs::write(&root, b"not a directory").unwrap();
            let result = PendingEnvironmentReservation::new(&environment_key);
            assert!(
                result.is_err(),
                "marker failure must refuse the reservation"
            );
            assert!(
                PENDING_ENVIRONMENTS.lock().unwrap().is_empty(),
                "a refused reservation must not leave a process-local pending entry"
            );
            fs::remove_file(&root).unwrap();
        });
    }

    /// Finds a PID that is definitely not alive right now (high enough to avoid
    /// common low system daemons, verified via `process_alive`).
    fn dead_pid_for_test() -> u32 {
        let own_pid = std::process::id();
        (own_pid.saturating_add(10_000)..own_pid.saturating_add(80_000))
            .find(|pid| *pid != 0 && !crate::platform::os::process_alive(*pid))
            .expect("an unused non-zero PID must exist in the test range")
    }

    fn spawn_live_peer_process() -> std::process::Child {
        let mut command = if crate::platform::capabilities::is_windows() {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "ping", "-n", "30", "127.0.0.1"]);
            command
        } else {
            let mut command = std::process::Command::new("sleep");
            command.arg("30");
            command
        };
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn live peer process")
    }

    /// Pending-marker liveness: a live peer process's marker protects an orphan
    /// `<key>`; once that process dies the marker is cleaned and the orphan
    /// reclaimed. An own-PID marker whose key is no longer in the local
    /// `PENDING_ENVIRONMENTS` set (e.g. a failed unlink after drop) is stale
    /// and must not pin the environment for the rest of this process's life.
    /// Marker files themselves are never pruned as directories.
    #[test]
    fn cross_process_pending_marker_protects_env_only_while_owner_alive() {
        crate::platform::test_support::with_temp_home("pinvou-python-peer-marker", || {
            let environment_key = "d".repeat(64);
            let environment = environments_root().join(&environment_key);
            fs::create_dir_all(&environment).unwrap();
            assert!(PENDING_ENVIRONMENTS.lock().unwrap().is_empty());

            let mut live_child = spawn_live_peer_process();
            let live_marker = environments_root().join(format!(
                ".pending-{environment_key}-{}-peer1",
                live_child.id()
            ));
            fs::write(&live_marker, b"peer").unwrap();
            prune_unused(&[]).unwrap();
            assert!(
                environment.is_dir(),
                "a live cross-process marker must protect a non-active key from prune"
            );
            assert!(live_marker.is_file());
            live_child.kill().unwrap();
            let _ = live_child.wait();

            fs::remove_file(&live_marker).unwrap();
            let dead_pid = dead_pid_for_test();
            let stale_marker =
                environments_root().join(format!(".pending-{environment_key}-{dead_pid}-peer2"));
            fs::write(&stale_marker, b"dead peer").unwrap();

            let own_key = "e".repeat(64);
            let own_environment = environments_root().join(&own_key);
            fs::create_dir_all(&own_environment).unwrap();
            let own_stale_marker =
                environments_root().join(format!(".pending-{own_key}-{}-own", std::process::id()));
            fs::write(&own_stale_marker, b"own stale").unwrap();

            prune_unused(&[]).unwrap();
            assert!(
                !stale_marker.exists(),
                "a marker owned by a dead PID must be cleaned up"
            );
            assert!(
                !own_stale_marker.exists(),
                "an own-PID marker without a local live reservation must be cleaned up"
            );
            assert!(
                !environment.exists(),
                "once no live marker protects it, the orphan env is pruned"
            );
            assert!(
                !own_environment.exists(),
                "a stale own-PID marker must not pin its orphan environment"
            );
        });
    }

    #[test]
    fn backup_directory_allocation_advances_past_collisions_even_with_frozen_suffix() {
        let root = std::env::temp_dir().join(format!(
            "pinvou-env-backup-alloc-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let pid = std::process::id();
        let staging = root.join(format!(".installing-{pid}-0"));
        fs::create_dir_all(&staging).unwrap();
        fs::create_dir_all(root.join(format!(".installing-{pid}-1"))).unwrap();
        let allocated = allocate_environment_backup_directory(&root, &staging, || 0).unwrap();
        assert_eq!(allocated, root.join(format!(".installing-{pid}-2")));
        assert!(is_staging_environment_name(
            &allocated.file_name().unwrap().to_string_lossy()
        ));
        let _ = fs::remove_dir_all(&root);
    }

    /// Live-PID `.installing-*` staging directories and `.part-<pid>` downloads
    /// survive cleanup (both direct and under `prune_unused`); dead-PID ones
    /// are reclaimed, and unparseable-overflow PIDs are left alone.
    #[test]
    fn cleanup_stale_artifacts_respects_owner_pid_liveness() {
        crate::platform::test_support::with_temp_home("pinvou-python-staging-pid", || {
            let live_pid = std::process::id();
            assert!(crate::platform::os::process_alive(live_pid));
            let dead_pid = dead_pid_for_test();
            let environment_root = environments_root();
            let cache_root = wheel_cache_root();
            fs::create_dir_all(&environment_root).unwrap();
            fs::create_dir_all(&cache_root).unwrap();

            let live_staging = environment_root.join(format!(".installing-{live_pid}-11"));
            let dead_staging = environment_root.join(format!(".installing-{dead_pid}-22"));
            let overflow_staging = environment_root.join(".installing-99999999999999999999-33");
            fs::create_dir_all(&live_staging).unwrap();
            fs::create_dir_all(&dead_staging).unwrap();
            fs::create_dir_all(&overflow_staging).unwrap();

            let live_part = cache_root.join(format!("{}.part-{live_pid}", "a".repeat(64)));
            let dead_part = cache_root.join(format!("{}.part-{dead_pid}", "b".repeat(64)));
            fs::write(&live_part, b"live partial").unwrap();
            fs::write(&dead_part, b"dead partial").unwrap();

            cleanup_stale_install_artifacts(&environment_root, &cache_root).unwrap();
            assert!(
                live_staging.is_dir(),
                "live staging dir must never be deleted"
            );
            assert!(
                live_part.is_file(),
                "live .part download must never be deleted"
            );
            assert!(!dead_staging.exists(), "dead staging dir must be cleaned");
            assert!(!dead_part.exists(), "dead .part file must be cleaned");
            assert!(
                overflow_staging.is_dir(),
                "unparseable PID staging names must be kept conservatively"
            );

            prune_unused(&[]).unwrap();
            assert!(live_staging.is_dir());
            assert!(live_part.is_file());
        });
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::expect_used)]
    fn replace_environment_directory_swaps_and_restores_on_failure() {
        let root = std::env::temp_dir().join(format!(
            "pinvou-env-swap-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let destination = root.join("target");
        let staging = root.join("staging-new");
        fs::create_dir_all(&destination).unwrap();
        fs::write(destination.join("version.txt"), b"old").unwrap();

        // Missing staging fails the second rename and must roll back the backup.
        let missing_staging = root.join("staging-missing");
        let error = replace_environment_directory(&missing_staging, &destination, &root)
            .expect_err("missing staging must fail promotion");
        assert!(
            error.contains("failed to finalize"),
            "promotion error expected"
        );
        assert_eq!(
            fs::read_to_string(destination.join("version.txt")).unwrap(),
            "old",
            "failed promotion must restore previous destination"
        );
        assert!(is_staging_environment_name(".installing-12345-67890"));
        let leftover_backups = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".installing-"))
            .count();
        assert_eq!(leftover_backups, 0, "rollback must not leave backup dirs");

        // Success path and fresh-destination path.
        fs::create_dir_all(staging.join("site-packages")).unwrap();
        fs::write(staging.join("site-packages/new.txt"), b"new").unwrap();
        replace_environment_directory(&staging, &destination, &root).unwrap();
        assert!(!staging.exists());
        assert!(destination.join("site-packages/new.txt").is_file());
        assert!(!destination.join("version.txt").exists());

        let fresh_staging = root.join("staging-fresh");
        let fresh_destination = root.join("fresh-target");
        fs::create_dir_all(&fresh_staging).unwrap();
        fs::write(fresh_staging.join("ok.txt"), b"ok").unwrap();
        replace_environment_directory(&fresh_staging, &fresh_destination, &root).unwrap();
        assert!(fresh_destination.join("ok.txt").is_file());

        let final_leftovers = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".installing-"))
            .count();
        assert_eq!(final_leftovers, 0, "successful swaps must clean backups");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn wheel_budget_break_summary_reports_attempted_count_and_budget() {
        let summary = wheel_download_exhausted_summary(
            "pyfoo",
            &["invalid or non-HTTPS Python wheel URL: http://bad".to_string()],
            Some(
                "failed to download Python dependency pyfoo: download timed out: total timeout budget exhausted",
            ),
        );
        assert!(summary.contains("1 failed candidate(s)"));
        assert!(summary.contains("budget timeout"));
        assert!(summary.contains("timed out"));
        assert!(!summary.contains("(1 candidate source(s)"));
    }

    /// Cross-process env-lane contention: when a foreign OS write lock is held
    /// on `.python-envs.lock` (a peer GUI/CLI in `ensure_installed`), prune
    /// must defer without deleting anything and succeed once released.
    #[test]
    fn prune_unused_defers_when_env_lane_lock_is_busy() {
        crate::platform::test_support::with_temp_home("pinvou-python-env-lane-busy", || {
            let orphan = environments_root().join("9".repeat(64));
            fs::create_dir_all(&orphan).unwrap();
            let lock_path = python_envs_lane_lock_path();
            crate::features::marketplace::file_lock::with_foreign_write_lock(&lock_path, || {
                assert_eq!(try_with_env_lane_lock(|| ()), Ok(None));
                let error = prune_unused(&[]).unwrap_err();
                assert!(
                    error.contains("deferred to the next uninstall/repair"),
                    "env-lane contention must produce a busy deferral: {error}"
                );
                assert!(orphan.is_dir());
            });
            prune_unused(&[]).unwrap();
            assert!(!orphan.exists());
        });
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("injected copy failure"))
        }
    }

    fn sample_lock() -> PythonDependencyLock {
        PythonDependencyLock {
            schema_version: 1,
            targets: vec![PythonDependencyTarget {
                platform: "windows-x64".to_string(),
                python: "3.13".to_string(),
                imports: vec!["example".to_string()],
                wheels: vec![PythonWheel {
                    name: "example".to_string(),
                    version: "1.0.0".to_string(),
                    filename: "example-1.0.0-py3-none-any.whl".to_string(),
                    url: "https://files.pythonhosted.org/packages/example-1.0.0-py3-none-any.whl"
                        .to_string(),
                    sha256: "a".repeat(64),
                }],
            }],
        }
    }

    #[test]
    fn platform_target_is_explicit_and_environment_key_is_stable() {
        let lock = sample_lock();
        let target = target_for_platform(&lock, "windows-x64").unwrap();
        assert!(target_for_platform(&lock, "linux-x64").is_none());
        assert_eq!(
            environment_key(target).unwrap(),
            environment_key(target).unwrap()
        );
        assert_eq!(environment_key(target).unwrap().len(), 64);
    }

    #[test]
    fn lock_rejects_untrusted_or_unpinned_wheels() {
        let mut lock = sample_lock();
        lock.targets[0].wheels[0].url = "http://example.com/example.whl".to_string();
        assert!(
            validate_lock(&lock)
                .unwrap_err()
                .contains("trusted HTTPS host")
        );

        // Manifest URLs must still be the official CDN: TUNA is only a
        // candidate derived at download time and must not be written into a
        // lock (see is_official_wheel_host).
        let mut lock = sample_lock();
        lock.targets[0].wheels[0].url =
            "https://pypi.tuna.tsinghua.edu.cn/packages/example-1.0.0-py3-none-any.whl".to_string();
        assert!(
            validate_lock(&lock)
                .unwrap_err()
                .contains("trusted HTTPS host")
        );

        let mut lock = sample_lock();
        lock.targets[0].wheels[0].sha256 = "not-a-hash".to_string();
        assert!(validate_lock(&lock).unwrap_err().contains("SHA-256"));
    }

    /// Division of the two trust boundaries: manifest validation accepts only
    /// the official CDN; the download/redirect path additionally allows the
    /// TUNA mirror (candidates derived from pythonhosted URLs); every other
    /// host is rejected on both sides.
    #[test]
    fn manifest_validation_stays_official_only_while_download_accepts_tuna() {
        let official =
            reqwest::Url::parse("https://files.pythonhosted.org/packages/a.whl").unwrap();
        let tuna = reqwest::Url::parse("https://pypi.tuna.tsinghua.edu.cn/packages/a.whl").unwrap();
        let other = reqwest::Url::parse("https://mirror.example/a.whl").unwrap();
        assert!(is_official_wheel_host(&official));
        assert!(!is_official_wheel_host(&tuna));
        assert!(!is_official_wheel_host(&other));
        assert!(is_allowed_wheel_host(&official));
        assert!(is_allowed_wheel_host(&tuna));
        assert!(!is_allowed_wheel_host(&other));
    }

    /// Wheel download candidates: pythonhosted URLs derive a TUNA mirror and
    /// the mirror goes first; the full path (including hash directory
    /// segments) is kept as-is; non-pythonhosted URLs derive no mirror.
    #[test]
    fn wheel_download_urls_prefer_tuna_mirror_derived_from_pythonhosted() {
        let lock = sample_lock();
        let wheel = &lock.targets[0].wheels[0];
        assert_eq!(
            wheel_download_urls(wheel),
            vec![
                "https://pypi.tuna.tsinghua.edu.cn/packages/example-1.0.0-py3-none-any.whl"
                    .to_string(),
                wheel.url.clone(),
            ]
        );

        let mut external = wheel.clone();
        external.url = "https://mirror.example/whl/example.whl".to_string();
        assert_eq!(
            wheel_download_urls(&external),
            vec![external.url.clone()],
            "non-pythonhosted URLs must not derive a mirror"
        );

        let nested =
            "https://files.pythonhosted.org/packages/d0/00/abc/python_docx-1.2.0-py3-none-any.whl";
        assert_eq!(
            pythonhosted_mirror_url(nested).as_deref(),
            Some(
                "https://pypi.tuna.tsinghua.edu.cn/packages/d0/00/abc/python_docx-1.2.0-py3-none-any.whl"
            )
        );
    }

    /// The wheel redirect guard keeps the lane's exact refusal wording and
    /// policy after #817 B5 moved the loop into `platform::download`: trusted
    /// wheel hosts over HTTPS follow; untrusted hosts, plain HTTP, and hops
    /// beyond 10 are refused by name.
    #[test]
    fn wheel_redirect_guard_refuses_untrusted_hosts_and_plain_http() {
        let trusted = reqwest::Url::parse("https://files.pythonhosted.org/packages/x.whl").unwrap();
        let mirror =
            reqwest::Url::parse("https://pypi.tuna.tsinghua.edu.cn/packages/x.whl").unwrap();
        let foreign = reqwest::Url::parse("https://evil.example/x.whl").unwrap();
        let plain = reqwest::Url::parse("http://files.pythonhosted.org/x.whl").unwrap();
        assert_eq!(wheel_redirect_guard(0, &trusted), None);
        assert_eq!(wheel_redirect_guard(4, &mirror), None);
        assert_eq!(
            wheel_redirect_guard(0, &foreign).as_deref(),
            Some("Python wheel redirect left the trusted host: https://evil.example/x.whl")
        );
        assert_eq!(
            wheel_redirect_guard(10, &trusted).as_deref(),
            Some(
                "Python wheel redirect left the trusted host: https://files.pythonhosted.org/packages/x.whl"
            )
        );
        assert!(wheel_redirect_guard(0, &plain).is_some());
    }

    /// The lane's localized wording for the shared skeleton's failure steps
    /// is pinned verbatim (release builds surface these strings to the user;
    /// mirrors the connector lane's wording pin).
    #[test]
    fn wheel_download_failure_wording_is_pinned() {
        use crate::platform::download::BlockingDownloadFailure as F;
        let mut wheel = sample_lock().targets.remove(0).wheels.remove(0);
        wheel.name = "pyfoo".to_string();
        let text = |failure: &F| localize_wheel_download_failure(failure, &wheel);
        // The shared loop redacts userinfo BEFORE localize (end-to-end
        // redaction is pinned in platform::download's loop tests); localize
        // only formats.
        assert_eq!(
            text(&F::InvalidUrl("https://h/x".into())),
            "invalid or non-HTTPS Python wheel URL: https://h/x"
        );
        assert_eq!(
            text(&F::Request("boom for url (https://h/x)".into())),
            "failed to download Python dependency pyfoo: boom for url (https://h/x)"
        );
        assert_eq!(
            text(&F::TooLarge),
            "Python dependency pyfoo exceeds the 2 GiB safety limit"
        );
        assert_eq!(
            text(&F::CreatePart("denied".into())),
            "failed to create the wheel staging file: denied"
        );
        assert_eq!(
            text(&F::WritePart("denied".into())),
            "failed to save the wheel: denied"
        );
        assert_eq!(
            text(&F::ReadBody("download body read timed out: boom".into())),
            "failed to download Python dependency pyfoo: download body read timed out: boom"
        );
        assert_eq!(
            text(&F::SyncPart("denied".into())),
            "failed to sync the wheel staging file: denied"
        );
        assert_eq!(
            text(&F::HashRead("denied".into())),
            "failed to read the wheel: denied"
        );
        assert_eq!(
            text(&F::ShaMismatch {
                expected: "a".repeat(64),
                actual: "b".repeat(64),
            }),
            format!(
                "Python dependency pyfoo checksum mismatch (expected {}, got {})",
                "a".repeat(64),
                "b".repeat(64)
            )
        );
        assert_eq!(
            text(&F::ReplaceDest("denied".into())),
            "failed to replace the wheel cache: denied"
        );
        assert_eq!(
            text(&F::Promote("denied".into())),
            "failed to save the wheel cache: denied"
        );
    }

    /// The exhausted-aggregate wording is pinned end-to-end without network:
    /// the only candidate fails the HTTPS gate, so the loop exhausts with
    /// exactly one entry and never touches the destination.
    #[test]
    fn wheel_exhausted_aggregate_wording_is_pinned() {
        // Serialize with tests that hold the process-global download-failure
        // injection under ENV_LOCK (ensure_cached consumes it).
        let _env_lock = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut wheel = sample_lock().targets.remove(0).wheels.remove(0);
        wheel.name = "pyfoo".to_string();
        wheel.url = "http://insecure.example/x.whl".to_string();
        let root = std::env::temp_dir().join(format!(
            "pinvou-wheel-aggregate-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let destination = root.join("x.whl");
        let error =
            ensure_cached(&wheel, &destination, ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT).unwrap_err();
        assert_eq!(
            error,
            "Python dependency pyfoo download failed (1 failed candidate(s)): \
             invalid or non-HTTPS Python wheel URL: http://insecure.example/x.whl"
        );
        assert!(!destination.exists(), "no staging may materialize");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn lock_requires_imports_to_verify() {
        let mut lock = sample_lock();
        lock.targets[0].imports.clear();
        assert!(
            validate_lock(&lock)
                .unwrap_err()
                .contains("declares no imports"),
            "empty imports must fail validation or post-install verification is vacuous"
        );
    }

    #[test]
    fn lock_rejects_wheels_incompatible_with_target() {
        let incompatible = [
            "example-1.0.0-cp312-cp312-win_amd64.whl",
            "example-1.0.0-cp314-cp314-win_amd64.whl",
            "example-1.0.0-cp313-cp313-win_arm64.whl",
            "example-1.0.0-cp313-abi3-any.whl",
            "example-1.0.0-cp313-cp313-manylinux1_x86_64.whl",
            "example-1.0.0-CP313-cp313-win_amd64.whl",
            "example-1.0.0.whl",
            "py3-none-any.whl",
        ];
        for filename in incompatible {
            let mut lock = sample_lock();
            lock.targets[0].wheels[0].filename = filename.to_string();
            lock.targets[0].wheels[0].url =
                format!("https://files.pythonhosted.org/packages/{filename}");
            assert!(
                validate_lock(&lock).is_err(),
                "accepted incompatible wheel: {filename}"
            );
        }

        let compatible = [
            "example-1.0.0-cp313-cp313-win_amd64.whl",
            "example-1.0.0-cp313-abi3-win_amd64.whl",
            "example-1.0.0-cp312-abi3-win_amd64.whl",
            "example-1.0.0-cp39-abi3-win_amd64.whl",
            "example-1.0.0-py3-none-any.whl",
            "example-1.0.0-py313-none-any.whl",
            "example-1.0.0-py2.py3-none-any.whl",
        ];
        for filename in compatible {
            let mut lock = sample_lock();
            lock.targets[0].wheels[0].filename = filename.to_string();
            lock.targets[0].wheels[0].url =
                format!("https://files.pythonhosted.org/packages/{filename}");
            assert!(
                validate_lock(&lock).is_ok(),
                "rejected compatible wheel: {filename}"
            );
        }
    }

    /// 重试冷却只约束启动修复的自动重试（`respect_retry_cooldown=true`），
    /// UI 显式安装不受限；被延期的自动修复不得触达下载器。
    #[test]
    fn repair_cooldown_defers_auto_retry_but_not_explicit_install() {
        crate::platform::test_support::with_temp_home("pinvou-python-cleanup-test", || {
            let mut lock = sample_lock();
            lock.targets[0].platform = crate::platform::paths::connector_platform_dir(
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .unwrap()
            .to_string();
            let environment_key = environment_key(&lock.targets[0]).unwrap();
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs())
                .unwrap_or(0);
            write_repair_cooldown(&[(environment_key.clone(), now)].into_iter().collect());

            let _fail_next_download = fail_next_download_for_test();
            let deferred = ensure_installed(&lock, "python3", true).unwrap_err();
            assert!(deferred.contains("cooldown"));
            assert!(
                pending_download_failure_for_test(),
                "deferred repair must not consume or reach the downloader"
            );

            // The explicit call consumes the injected failure; bound it with a
            // watchdog so a regression that dials the real network fails fast
            // instead of stalling the suite on connect/read timeouts.
            let explicit_lock = lock.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let result = ensure_installed(&explicit_lock, "python3", false);
                let _ = tx.send(result);
            });
            let explicit = rx
                .recv_timeout(std::time::Duration::from_secs(10))
                .expect("explicit install must finish within the 10s watchdog")
                .unwrap_err();
            worker
                .join()
                .expect("explicit install worker must not panic");
            assert!(!explicit.contains("cooldown"));
            assert!(
                explicit.contains("test injection"),
                "explicit install must consume the injected download failure: {explicit}"
            );
            assert!(
                !take_pending_download_failure_for_test(),
                "explicit install consumed the injected download failure"
            );

            clear_repair_cooldown(&environment_key);
            assert!(!repair_cooldown_path().exists());
        });
    }

    #[test]
    fn wheel_extraction_installs_root_and_data_purelib_only() {
        let root = std::env::temp_dir().join(format!(
            "pinvou-python-wheel-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let wheel = root.join("example.whl");
        let mut bytes = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut bytes);
            writer
                .start_file("example/__init__.py", SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"VALUE = 1\n").unwrap();
            writer
                .start_file(
                    "example-1.0.data/purelib/shared.py",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"SHARED = True\n").unwrap();
            writer
                .start_file(
                    "example-1.0.data/scripts/ignored.exe",
                    SimpleFileOptions::default(),
                )
                .unwrap();
            writer.write_all(b"ignored").unwrap();
            writer.finish().unwrap();
        }
        fs::write(&wheel, bytes.into_inner()).unwrap();
        let environment = root.join("environment");
        fs::create_dir_all(environment.join("site-packages")).unwrap();
        let mut extracted_bytes = 0;
        extract_wheel(&wheel, &environment, &mut extracted_bytes).unwrap();

        assert!(
            environment
                .join("site-packages/example/__init__.py")
                .is_file()
        );
        assert!(environment.join("site-packages/shared.py").is_file());
        assert!(!environment.join("site-packages/ignored.exe").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn python_version_requires_major_minor() {
        assert_eq!(parse_python_version("3.13").unwrap(), (3, 13));
        assert!(parse_python_version("3").is_err());
        assert!(parse_python_version("3.13.1").is_err());
    }

    #[test]
    fn stderr_tail_preserves_utf8_boundaries() {
        let value = format!("{}结尾", "a".repeat(4095));
        let tail = utf8_tail(&value, 4096);
        assert!(tail.ends_with("结尾"));
        assert!(tail.len() <= 4096);
    }

    #[test]
    fn prune_recovers_strictly_named_staging_and_partial_artifacts_only() {
        crate::platform::test_support::with_temp_home("pinvou-python-cleanup-test", || {
            let mut active_lock = sample_lock();
            active_lock.targets[0].platform = crate::platform::paths::connector_platform_dir(
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .unwrap()
            .to_string();
            let active_key = environment_key(&active_lock.targets[0]).unwrap();
            let environment_root = environments_root();
            let cache_root = wheel_cache_root();
            fs::create_dir_all(environment_root.join(&active_key)).unwrap();
            let dead_pid = dead_pid_for_test();
            let dead_staging = format!(".installing-{dead_pid}-456");
            let dead_part = format!("{}.part-{dead_pid}", "c".repeat(64));
            fs::create_dir_all(environment_root.join(&dead_staging)).unwrap();
            fs::create_dir_all(environment_root.join(".installing-current")).unwrap();
            fs::create_dir_all(environment_root.join("notes")).unwrap();
            fs::create_dir_all(environment_root.join("b".repeat(64))).unwrap();
            fs::create_dir_all(&cache_root).unwrap();
            fs::write(
                cache_root.join(format!("{}.whl", "a".repeat(64))),
                b"active",
            )
            .unwrap();
            fs::write(cache_root.join(&dead_part), b"partial").unwrap();
            fs::write(
                cache_root.join(format!("{}.part-worker", "d".repeat(64))),
                b"unrelated",
            )
            .unwrap();
            fs::write(cache_root.join("README.txt"), b"user file").unwrap();

            prune_unused(&[active_lock]).unwrap();

            assert!(environment_root.join(&active_key).is_dir());
            assert!(!environment_root.join(&dead_staging).exists());
            assert!(environment_root.join(".installing-current").is_dir());
            assert!(environment_root.join("notes").is_dir());
            assert!(!environment_root.join("b".repeat(64)).exists());
            assert!(cache_root.join(format!("{}.whl", "a".repeat(64))).is_file());
            assert!(!cache_root.join(&dead_part).exists());
            assert!(
                cache_root
                    .join(format!("{}.part-worker", "d".repeat(64)))
                    .is_file()
            );
            assert!(cache_root.join("README.txt").is_file());
        });
    }

    /// Round-2 review regression: prune runs inside the uninstall/repair
    /// marketplace write transaction while first-time install holds
    /// `INSTALL_LOCK` across the download lane, so prune must never block on
    /// `INSTALL_LOCK`. While the lock is held on this thread, a spawned worker
    /// calling `prune_unused` must return the busy error within 5 s without
    /// touching targets. The lock guard is dropped BEFORE asserting on the
    /// channel result and before joining the worker, so even a regression to
    /// blocking `.lock()` fails via `recv_timeout` instead of hanging forever.
    #[test]
    fn prune_unused_defers_when_install_lock_is_busy() {
        crate::platform::test_support::with_temp_home("pinvou-python-prune-busy", || {
            let orphan = environments_root().join("e".repeat(64));
            fs::create_dir_all(&orphan).unwrap();

            let install_lane = INSTALL_LOCK
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (tx, rx) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                let result = prune_unused(&[]);
                let _ = tx.send(result);
            });

            let received = rx.recv_timeout(std::time::Duration::from_secs(5));
            drop(install_lane);
            let _ = worker.join();
            let busy = received
                .expect("prune must return within 5s while INSTALL_LOCK is held, not block")
                .unwrap_err();
            assert!(
                busy.contains("Python environment lane lock busy"),
                "the deferred outcome must be the distinct non-fatal busy error: {busy}"
            );
            assert!(
                orphan.is_dir(),
                "a deferred prune must not touch its targets"
            );

            prune_unused(&[]).unwrap();
            assert!(
                !orphan.exists(),
                "once the lock is free, the next prune must reclaim the orphan"
            );
        });
    }

    /// The wheel lane must have a whole-lane budget (otherwise worst-case
    /// network time is wheel count × candidate count × 900 s). The shipped
    /// value matches pip's 1800 s; budget clamping/exhaustion is a pure
    /// function pinned offline: above the per-download cap clamps to
    /// `ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT`, below it (and at least 1 s) uses the
    /// remainder, and less than 1 s (or past the deadline) returns `None` so
    /// sub-second slivers do not spawn doomed candidate requests. Loop wiring
    /// is pinned by `wheel_lane_wiring_pins_deadline_precheck_and_clamped_download_budget`.
    #[test]
    fn wheel_lane_budget_holds_shipped_value_and_clamps_downloads() {
        assert_eq!(
            WHEEL_PREP_TOTAL_BUDGET,
            std::time::Duration::from_secs(1800)
        );
        let now = std::time::Instant::now();
        assert_eq!(
            wheel_download_budget(now + std::time::Duration::from_secs(3600), now),
            Some(ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT),
            "remaining lane budget above the per-download cap must clamp to the cap"
        );
        assert_eq!(
            wheel_download_budget(now + std::time::Duration::from_secs(120), now),
            Some(std::time::Duration::from_secs(120)),
            "remaining lane budget below the per-download cap is used as-is"
        );
        assert_eq!(
            wheel_download_budget(now + std::time::Duration::from_secs(1), now),
            Some(std::time::Duration::from_secs(1)),
            "exactly one second of remaining budget is still usable"
        );
        assert_eq!(
            wheel_download_budget(now + std::time::Duration::from_millis(999), now),
            None,
            "sub-second remainders must be treated as lane budget exhaustion"
        );
        assert_eq!(
            wheel_download_budget(now, now),
            None,
            "the lane deadline having just passed must read as budget exhausted"
        );
        assert_eq!(
            wheel_download_budget(now, now + std::time::Duration::from_secs(1)),
            None
        );
    }

    /// Source wiring pin (same pattern as connectors.rs's
    /// `pip_ladder_wiring_pins_budget_precheck_terminal_arm_and_attempt_timeout`,
    /// whitespace-compacted to survive rustfmt wrapping): inside the wheel
    /// loop the remaining-budget precheck must precede validate, download and
    /// extract, and `ensure_cached` must receive the clamped `download_budget`.
    /// The download skeleton slice of `download_verified_blocking` must build
    /// per-candidate clients with the remaining-budget timeout and pass the
    /// shared `deadline` into `download_one_verified`, and the body copy must
    /// abort on `ErrorKind::TimedOut`. Pure budget unit tests stay green on
    /// mutations here; only this pin catches them offline.
    #[test]
    fn wheel_lane_wiring_pins_deadline_precheck_and_clamped_download_budget() {
        let source = include_str!("python_dependencies.rs").replace("\r\n", "\n");
        let production = &source[..source
            .find("#[cfg(test)]\nmod tests {")
            .expect("test module boundary must exist")];
        let compact =
            |text: &str| -> String { text.chars().filter(|ch| !ch.is_whitespace()).collect() };

        let deadline_at = production
            .find("let lane_deadline = std::time::Instant::now() + WHEEL_PREP_TOTAL_BUDGET;")
            .expect("lane deadline declaration must exist");
        let loop_start = production[deadline_at..]
            .find("for wheel in &target.wheels {")
            .map(|offset| deadline_at + offset)
            .expect("the wheel loop must follow the lane deadline");
        let loop_end = production[loop_start..]
            .find(r#"verify_environment(python_command, target, &staging.join("site-packages"))?;"#)
            .map(|offset| loop_start + offset)
            .expect("the wheel loop must end at the environment verification");
        let wheel_loop = compact(&production[loop_start..loop_end]);

        let budget_at = wheel_loop
            .find("wheel_download_budget(lane_deadline,std::time::Instant::now())")
            .expect("each wheel must re-check the remaining lane budget");
        let exhausted_offset = wheel_loop[budget_at..]
            .find("wheellanebudgetof{}sexhausted")
            .expect("the exhaustion branch must carry the lane-budget diagnostic");
        let exhausted_at = budget_at + exhausted_offset;
        let validate_at = wheel_loop
            .find("validate_wheel(wheel,target)?")
            .expect("each wheel must be validated inside the loop");
        let ensure_at = wheel_loop
            .find("ensure_cached(wheel,&cached,download_budget)?")
            .expect("ensure_cached must receive the clamped download budget");
        let post_ensure_deadline_at = wheel_loop
            .find("ifstd::time::Instant::now()>=lane_deadline")
            .expect("post-ensure_cached deadline check must exist before extraction");
        let extract_at = wheel_loop
            .find("extract_wheel(")
            .expect("each wheel must be extracted inside the loop");
        assert!(
            budget_at < exhausted_at
                && exhausted_at < validate_at
                && validate_at < ensure_at
                && ensure_at < post_ensure_deadline_at
                && post_ensure_deadline_at < extract_at,
            "the budget precheck must guard every wheel before validate/download/extract and the post-download deadline check must precede extraction"
        );
        assert!(
            !wheel_loop.contains("ensure_cached(wheel,&cached)?"),
            "an unclamped ensure_cached call must not remain"
        );

        // Pin only the `download_verified_blocking` function body, not the
        // whole file (which also holds async downloaders and constants).
        let dl_source = include_str!("../../platform/download.rs").replace("\r\n", "\n");
        let dl_start = dl_source
            .find("pub(crate) fn download_verified_blocking(")
            .expect("download_verified_blocking must exist");
        let dl_end = dl_source[dl_start..]
            .find("fn download_one_verified(")
            .map(|offset| dl_start + offset)
            .expect("download_one_verified must follow download_verified_blocking");
        let dl_fn_compact = compact(&dl_source[dl_start..dl_end]);
        assert!(
            dl_fn_compact.contains("total_timeout:std::time::Duration"),
            "download_verified_blocking must take total_timeout as a parameter"
        );
        assert!(
            dl_fn_compact.contains("checked_add(total_timeout)")
                && dl_fn_compact.contains("deadline.saturating_duration_since"),
            "download_verified_blocking must derive one absolute deadline from total_timeout"
        );
        assert!(
            dl_fn_compact.contains("blocking_window_timeout_with_cap(remaining,idle_cap)")
                && dl_fn_compact.contains(
                    "download_one_verified(&client,&url,spec,destination,deadline,window_timeout)"
                ),
            "each candidate's capped window timeout must be passed to the request and body copy"
        );
        assert!(
            !dl_fn_compact.contains(".timeout(ARTIFACT_DOWNLOAD_TOTAL_TIMEOUT)")
                && !dl_fn_compact.contains(".timeout(total_timeout)"),
            "the candidate loop must not apply a fixed timeout unclamped by remaining budget"
        );
        assert!(
            dl_fn_compact
                .matches("reqwest::blocking::Client::builder()")
                .count()
                == 1,
            "the candidate loop must build one blocking client, not one per candidate"
        );
        let one_start = dl_source
            .find("fn download_one_verified(")
            .expect("download_one_verified must exist");
        let one_end = dl_source[one_start..]
            .find("fn io_error_is_timeout(")
            .map(|offset| one_start + offset)
            .expect("io_error_is_timeout must follow download_one_verified");
        let one_compact = compact(&dl_source[one_start..one_end]);
        assert!(
            one_compact.contains(".get(url.clone()).timeout(window_timeout)"),
            "per-request timeout must apply the capped window timeout"
        );

        let copy_start = dl_source
            .find("fn copy_with_deadline<")
            .expect("bounded body copy helper must exist");
        let copy_end = dl_source[copy_start..]
            .find("pub(crate) fn persist_verified_download_with_sync<")
            .map(|offset| copy_start + offset)
            .expect("persist helper must follow copy_with_deadline");
        let copy_compact = compact(&dl_source[copy_start..copy_end]);
        let loop_check_at = copy_compact.find("check_deadline(deadline)");
        let read_at = copy_compact.find("reader.read(");
        assert!(
            copy_compact.contains("io::ErrorKind::TimedOut")
                && copy_compact.contains("writer.write_all(")
                && copy_compact.contains("io::ErrorKind::Interrupted")
                && loop_check_at.is_some_and(|check| read_at.is_some_and(|read| check < read)),
            "body copy loop must check the deadline before each read and retry Interrupted"
        );
    }

    #[test]
    fn partial_file_guard_cleans_copy_and_sync_failures() {
        let root = std::env::temp_dir().join(format!(
            "pinvou-python-partial-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let bytes = b"wheel fixture";
        let hash = crate::platform::encoding::hex_lower(&Sha256::digest(bytes));
        let destination = root.join(format!("{hash}.whl"));
        let partial = destination.with_extension(format!("part-{}", std::process::id()));
        let mut wheel = sample_lock().targets.remove(0).wheels.remove(0);
        wheel.sha256 = hash;

        assert!(persist_wheel_download(&mut FailingReader, &destination, &wheel).is_err());
        assert!(!partial.exists());
        assert!(!destination.exists());

        assert!(
            persist_wheel_download_with_sync(&mut Cursor::new(bytes), &destination, &wheel, |_| {
                Err(io::Error::other("injected sync failure"))
            },)
            .is_err()
        );
        assert!(!partial.exists());
        assert!(!destination.exists());

        persist_wheel_download(&mut Cursor::new(bytes), &destination, &wheel).unwrap();
        assert_eq!(fs::read(&destination).unwrap(), bytes);
        assert!(!partial.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checksum_mismatch_rejects_tampered_bytes_and_cleans_staging() {
        // If the mirror/network returns tampered bytes, the sha256 pin must
        // intercept them before anything is written to disk and clean up the
        // staging file: this directly tests the core security assertion that
        // "mirror candidates pass the same pin as the official source" (this
        // test must turn red if the actual comparison is removed).
        let root = std::env::temp_dir().join(format!(
            "pinvou-python-checksum-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        fs::create_dir_all(&root).unwrap();
        let bytes = b"tampered wheel bytes";
        let destination = root.join("tampered-wheel.whl");
        let partial = destination.with_extension(format!("part-{}", std::process::id()));
        let mut wheel = sample_lock().targets.remove(0).wheels.remove(0);
        wheel.sha256 =
            "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_string();

        let error =
            persist_wheel_download(&mut Cursor::new(bytes), &destination, &wheel).unwrap_err();
        assert!(error.contains("checksum mismatch"), "{error}");
        assert!(!partial.exists());
        assert!(!destination.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn bundled_document_mcp_manifests_have_complete_windows_locks() {
        let cases = [
            (
                include_str!("../../../../resources/mcp-servers/gongwen/manifest.json"),
                3,
                "docx",
            ),
            (
                include_str!("../../../../resources/mcp-servers/pptx/manifest.json"),
                5,
                "pptx",
            ),
        ];
        for (json, wheel_count, expected_import) in cases {
            let manifest: super::super::ToolManifest = serde_json::from_str(json).unwrap();
            let lock = manifest.python_dependencies.unwrap();
            validate_lock(&lock).unwrap();
            let target = target_for_platform(&lock, "windows-x64").unwrap();
            assert_eq!(target.python, "3.13");
            assert_eq!(target.wheels.len(), wheel_count);
            assert!(target.imports.iter().any(|name| name == expected_import));
        }
    }

    /// 手动发布前验证：使用实际 Pinvou 内置 Python 和真实 PyPI wheel 完成安装、复用与清理。
    /// 默认忽略，避免普通单测依赖网络；运行时显式提供 `PINVOU3_TEST_PYTHON`。
    #[test]
    #[ignore = "requires network and PINVOU3_TEST_PYTHON"]
    fn installs_document_locks_with_real_bundled_python() {
        if std::env::consts::OS != "windows" || std::env::consts::ARCH != "x86_64" {
            return;
        }
        let python = std::env::var("PINVOU3_TEST_PYTHON")
            .expect("PINVOU3_TEST_PYTHON must point to bundled python.exe");
        let gongwen_manifest_json =
            include_str!("../../../../resources/mcp-servers/gongwen/manifest.json");
        let manifest: super::super::ToolManifest =
            serde_json::from_str(gongwen_manifest_json).unwrap();
        let lock = manifest.python_dependencies.unwrap();
        let _environment_guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let root = std::env::temp_dir().join(format!(
            "pinvou-python-dependency-e2e-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let previous_home = std::env::var_os("PINVOU3_HOME");
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &root) };

        let first = ensure_installed(&lock, &python, false).unwrap().unwrap();
        let gongwen_site_packages = first.site_packages.clone();
        assert!(gongwen_site_packages.join("docx/__init__.py").is_file());
        drop(first);
        let second = ensure_installed(&lock, &python, false).unwrap().unwrap();
        assert_eq!(gongwen_site_packages, second.site_packages);
        drop(second);

        let app_root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let gongwen_dir = crate::platform::paths::bundle_mcp_servers_dir().join("gongwen");
        fs::create_dir_all(&gongwen_dir).unwrap();
        fs::write(gongwen_dir.join("manifest.json"), gongwen_manifest_json).unwrap();
        fs::write(
            gongwen_dir.join("server.py"),
            fs::read(app_root.join("resources/mcp-servers/gongwen/server.py")).unwrap(),
        )
        .unwrap();
        fs::write(
            gongwen_dir.join("gbt9704_styles.py"),
            fs::read(app_root.join("resources/mcp-servers/gongwen/gbt9704_styles.py")).unwrap(),
        )
        .unwrap();
        fs::write(
            crate::platform::paths::bundle_mcp_python_runner(),
            include_str!(
                "../../../resources/common/bundle/mcp-servers/python_dependency_runner.py"
            ),
        )
        .unwrap();

        let manager = super::super::MarketplaceManager::with_store(
            crate::platform::credential_store::MemoryCredentialStore::default(),
        );
        manager
            .install_with_python("gongwen", &std::collections::HashMap::new(), &python)
            .unwrap();
        let mcp: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(crate::platform::paths::mcp_config_path()).unwrap(),
        )
        .unwrap();
        let entry = &mcp["servers"]["gongwen"];
        let command = entry["command"].as_str().unwrap();
        assert_eq!(Path::new(command), Path::new(&python));
        let args = entry["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(args[0], "-I");
        assert_eq!(args[1], "-S");
        assert_eq!(args[2], "-B");
        assert_eq!(
            Path::new(args[3]),
            crate::platform::paths::bundle_mcp_python_runner()
        );
        assert_eq!(Path::new(args[4]), gongwen_site_packages);

        let mut child = Command::new(command)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(
                concat!(
                    "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n",
                    "{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\",\"params\":{}}\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "gongwen MCP failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("make_gongwen"),
            "gongwen MCP tools/list did not expose make_gongwen"
        );

        let pptx_manifest: super::super::ToolManifest = serde_json::from_str(include_str!(
            "../../../../resources/mcp-servers/pptx/manifest.json"
        ))
        .unwrap();
        let pptx_lock = pptx_manifest.python_dependencies.unwrap();
        let pptx_environment = ensure_installed(&pptx_lock, &python, false)
            .unwrap()
            .unwrap();
        let pptx_site_packages = pptx_environment.site_packages.clone();
        assert!(pptx_site_packages.join("pptx/__init__.py").is_file());
        assert_ne!(gongwen_site_packages, pptx_site_packages);
        drop(pptx_environment);

        let wheel_count = fs::read_dir(wheel_cache_root())
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry.path().extension().and_then(|value| value.to_str()) == Some("whl")
            })
            .count();
        assert_eq!(
            wheel_count, 6,
            "shared lxml/typing wheels must not be downloaded twice"
        );

        prune_unused(std::slice::from_ref(&pptx_lock)).unwrap();
        assert!(!gongwen_site_packages.exists());
        assert!(pptx_site_packages.exists());
        prune_unused(&[]).unwrap();
        assert!(!pptx_site_packages.exists());

        match previous_home {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        fs::remove_dir_all(root).unwrap();
    }
}
