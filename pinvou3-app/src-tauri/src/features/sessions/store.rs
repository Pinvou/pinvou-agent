//! Session store CRUD and lifecycle.
//!
//! [`SessionStore`] is the central facade value: every field is `Arc`-wrapped
//! so the whole store clones cheaply into Tauri State and is shared across
//! background tasks. The struct definition itself lives in [`super`] (the
//! facade), while this module owns the conversational CRUD and engine-state
//! persistence entry points. Retention, mode state, sidecars, and the
//! scheduled-profile registry are split into their own sibling modules.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(test)]
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use deepseek_tui::models::Message;
use deepseek_tui::session_manager::{
    SavedSession, SessionManager, SessionMetadata, create_saved_session_with_id_and_mode,
};
use parking_lot::{Mutex, RwLock};

use crate::platform::paths;
use crate::platform::prefs::ModelSelectionRef;

use super::scheduled::ChatEngineState;
use super::transcript::{looks_like_truncating_overwrite, transcript_revision};
use super::validators::{
    chat_session_file, generate_session_id, persisted_system_prompt, validate_session_id,
};
use super::{
    CodeSessionPredicate, ExecutionRootResolver, SessionDeletedHook, SessionKind,
    SessionPurgedHook, SessionRoots, SessionStore, session_roots_for,
};
use crate::core::mode_state::SerializableMode;
use crate::platform::prefs::UserPrefs;

#[cfg(test)]
static POST_RECORD_DELETE_FAULTS: LazyLock<Mutex<HashMap<String, ErrorKind>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
static PRE_RECORD_DELETE_FAULTS: LazyLock<Mutex<HashMap<String, ErrorKind>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Test-only candidate queue for wiring pins: when non-empty,
/// `generate_unused_session_id_with` draws candidates from here instead of
/// the caller's generator, so tests can drive the collision/exhaustion path
/// through every wired call site (fork / create_new via the convenience
/// wrapper, sched- via its prefixed closure). Same `#[cfg(test)]`-hook
/// idiom as `PRE_RECORD_DELETE_FAULTS`; the queue is a process global, so
/// every test whose store can allocate ids must hold
/// `platform::paths::tests::ENV_LOCK` for its whole run (see the wiring
/// pins in features/sessions/tests.rs).
#[cfg(test)]
static TEST_GENERATED_ID_QUEUE: LazyLock<Mutex<Vec<String>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

/// Queue candidates for the next `generate_unused_session_id_with` calls;
/// draw order is preserved.
#[cfg(test)]
pub(crate) fn push_generated_id_candidates_for_test(candidates: &[&str]) {
    TEST_GENERATED_ID_QUEUE
        .lock()
        .extend(candidates.iter().map(|candidate| (*candidate).to_string()));
}

#[cfg(test)]
fn take_generated_id_queue_for_test() -> std::collections::VecDeque<String> {
    std::mem::take(&mut *TEST_GENERATED_ID_QUEUE.lock()).into()
}

/// Panic-safety drain for wiring-pin tests: leftovers would poison the next
/// queued allocation, so tests drop a guard that clears the queue.
#[cfg(test)]
pub(crate) fn clear_generated_id_queue_for_test() {
    TEST_GENERATED_ID_QUEUE.lock().clear();
}

/// Cap on the number of ordinary chat sessions retained on disk before the
/// oldest is evicted by [`super::retention::SessionStore::enforce_session_retention_locked`].
pub(crate) const MAX_SESSIONS_PER_KIND: usize = 500;

/// The aux conversation's internal default title (Chinese constant): aux
/// sessions never enter the regular session list, so this title is only used
/// in the detail view and the on-disk record, and does not switch with the UI
/// language.
pub(crate) const AUX_SESSION_TITLE: &str = "辅助对话";

/// Id prefix minted by the headless `agent run` path (the fresh ids are
/// `agentic_{pid}_{unix_millis}_{counter}`; retention keys on the prefix
/// only).
///
/// Retention keys the headless budget on it, so the prefix is a durable
/// contract between the runner and the sweep rather than a formatting detail;
/// `features::assistant::product_runtime::agentic_task::fresh_session_id`
/// builds ids from it and a unit test pins the two together.
pub(crate) const HEADLESS_SESSION_PREFIX: &str = "agentic_";

/// Cap on retained headless `agent run` sessions, counted and evicted
/// independently of the chat budget.
///
/// A CLI invocation must never be a destructive operation on the desktop
/// user's conversations: sharing one budget meant each default-keep run
/// evicted the oldest GUI chat (with its workspace and checkpoints), and the
/// only notice went to a stderr the desktop user never reads. Sized like the
/// chat budget — a headless batch is exactly the workload that benefits from
/// keeping recent runs inspectable.
pub(crate) const MAX_HEADLESS_SESSIONS: usize = 500;

/// Placeholder title for a fresh chat session. One of the trilingual
/// sentinels in the frontend's `DEFAULT_CHAT_TITLES`: the sidebar localizes
/// it per UI language and the first send triggers the auto-rename. Headless
/// sessions persist by default and surface in the GUI history, so they carry
/// the same sentinel — an eval-internal label would leak untranslated into
/// every UI language, and because the command layer's auto-rename triggers on
/// exactly this value it would also freeze an adopted session's title forever.
///
/// It doubles as the agentic runner's adoption marker: a session still wearing
/// the sentinel is untouched factory state that a failed run may delete, while
/// any other title means a GUI user renamed it (or their first send triggered
/// the auto-rename) and now owns it.
pub(crate) const NEW_CHAT_TITLE: &str = "新对话";

/// Marker file the code-session feature writes inside a session's directory
/// (`sessions/<id>/code-session.json`). Named here because the probe below
/// lives here; the writer and the format stay owned by that feature.
const CODE_SESSION_MARKER_FILE: &str = "code-session.json";

impl SessionStore {
    /// Repair persisted tool histories only at process boot, before any
    /// session engine can own an in-flight tool call. Runtime reads use the
    /// snapshot API and must never infer a crash from a dangling `tool_use`.
    fn recover_interrupted_tool_histories_locked(&self) -> Result<usize> {
        let sessions = self
            .list_sessions_cached()
            .context("list sessions for tool history recovery")?
            .as_ref()
            .clone();
        let mut recovered = 0usize;
        for metadata in sessions {
            let recovery = match self.manager.recover_session_for_resume(&metadata.id) {
                Ok(recovery) => recovery,
                Err(error) => {
                    eprintln!(
                        "[sessions] skip tool history recovery for {}: {error}",
                        metadata.id
                    );
                    continue;
                }
            };
            if !recovery.changed {
                continue;
            }
            if let Err(error) = self.save_session_atomic(&recovery.session) {
                eprintln!(
                    "[sessions] persist tool history recovery for {} failed: {error:#}",
                    metadata.id
                );
                continue;
            }
            recovered = recovered.saturating_add(1);
            eprintln!(
                "[sessions] recovered interrupted tool history for {}: repaired={} duplicate={} orphan={}",
                metadata.id,
                recovery.repaired_call_count,
                recovery.duplicate_result_count,
                recovery.orphan_result_count,
            );
        }
        Ok(recovered)
    }

    /// Open `~/.pinvou3/sessions/` without inferring that a live tool call
    /// crashed. This constructor is safe for secondary stores opened while the
    /// application process is already running.
    pub fn boot() -> Result<Self> {
        Self::boot_inner(false)
    }

    /// Open the process-owned session store and recover tool histories left
    /// incomplete by a previous process, before any Engine is started.
    ///
    /// This is the ONLY production boot path, and the one place the legacy
    /// binding-table migration belongs: the rebind crash-window contract
    /// ("the legacy table is rewritten before the sidecars, so the next boot
    /// heals forward") is only true if the boot migration actually runs here —
    /// with the convergence missing, the first rebind would silently drop
    /// legacy-table-only entries (round-8 review B1). Secondary stores opened
    /// later via [`Self::boot`] must not repeat it.
    pub fn boot_for_process_startup() -> Result<Self> {
        // Order constraint (review #455): this boot creates sessions/
        // directory entries (a first-boot self-write trace), so the
        // disabled_bundles migration verdict must complete before it —
        // lib.rs `startup_order_contract` pins the order via source-position
        // assertions.
        let store = Self::boot_inner(true)?;
        store.migrate_legacy_session_workspaces();
        Ok(store)
    }

    fn boot_inner(recover_interrupted_tools: bool) -> Result<Self> {
        Self::boot_inner_with(
            paths::scheduled_tasks_root(),
            recover_interrupted_tools,
            false,
        )
    }

    /// Test-only boot over an isolated root; production boot paths are
    /// [`Self::boot`] / [`Self::boot_for_process_startup`].
    #[cfg(test)]
    pub(crate) fn boot_at_test_dir(root: &std::path::Path) -> Result<Self> {
        Self::from_paths(
            root.join("sessions"),
            root.join("scheduled-run-profiles.json"),
            root.join("scheduled"),
        )
    }

    /// Test-only boot over an isolated scheduled root (all callers are
    /// `cfg(test)`). NOTE the deliberate divergence from
    /// [`Self::boot_for_process_startup`]: the test path converges the
    /// legacy binding table inside `boot_inner_with` (before retention);
    /// the production path runs retention inside the shared boot and only
    /// migrates after it returns (self-healing — the migration skips ids
    /// whose record is gone and keeps the legacy file). The round-7 "this
    /// mirrors production" claim was wrong about the production side.
    #[cfg(test)]
    pub(crate) fn boot_with_scheduled_root(scheduled_root: PathBuf) -> Result<Self> {
        Self::boot_inner_with(scheduled_root, false, true)
    }

    /// Shared boot sequence: open the store over the ordinary sessions root
    /// with the given scheduled root, load the five sidecar maps, then —
    /// optionally after repairing interrupted tool histories — enforce
    /// retention and purge scheduled side maps.
    ///
    /// `migrate_legacy` converges the intermediate legacy global binding table
    /// before any consumer reads a binding: this is the "next boot" half of
    /// the rebind crash-window contract (the legacy table is rewritten before
    /// the sidecars move, so a boot heals forward — review #464 round-6
    /// finding 5). Only boot paths that may run before the startup migration
    /// in [`Self::boot_for_process_startup`] set it; plain [`Self::boot`]
    /// must not repeat the migration.
    fn boot_inner_with(
        scheduled_root: PathBuf,
        recover_interrupted_tools: bool,
        migrate_legacy: bool,
    ) -> Result<Self> {
        let store = Self::from_paths(
            paths::sessions_root(),
            paths::scheduled_run_profiles_path(),
            scheduled_root,
        )?;
        // Sidecars historically load later in the Tauri setup hook. Loading
        // them here too lets reconciliation discard scheduled-only runtime
        // state immediately instead of resurrecting it after stale profiles
        // have already been removed.
        store.load_multi_agent_flags();
        store.load_session_models();
        store.load_pinned_sessions();
        store.load_hidden_sessions();
        store.load_session_mode_states();
        store.load_ask_on_guardrail_overrides();
        // Legacy of the pre-redesign aux mapping (round-30 B8): the main→aux
        // association is now derived from the id itself (`aux-{parent_id}`),
        // so the sidecar is dead state — remove it instead of leaving it
        // behind forever. Best-effort; a leftover file is inert either way.
        // Converge the intermediate legacy global binding table before any
        // consumer reads a binding: this is the "next boot" half of the rebind
        // crash-window contract (the legacy table is rewritten before the
        // sidecars move, so a boot heals forward — review #464 round-6
        // finding 5).
        if migrate_legacy {
            store.migrate_legacy_session_workspaces();
        }
        store.remove_legacy_aux_sessions_sidecar();
        {
            let _mutation = store.scheduled_mutation.lock();
            if recover_interrupted_tools {
                store.recover_interrupted_tool_histories_locked()?;
            }
            store.enforce_session_retention_locked()?;
        }
        store.purge_all_scheduled_side_maps();
        Ok(store)
    }

    /// One-time boot housekeeping for the pre-redesign aux mapping sidecar
    /// (round-30 B8): `_aux_sessions.json` held the persisted main→aux table
    /// when aux ids were random; with derived ids (`aux-{parent_id}`) the
    /// association needs no persisted state, so the file is removed. Aux
    /// records minted under the old random scheme (`aux-<random>`) name no
    /// existing main session and are reclaimed by the retention sweep's
    /// orphan pass — the feature was never released, so no migration of
    /// those transcripts is provided.
    fn remove_legacy_aux_sessions_sidecar(&self) {
        let file = crate::platform::paths::sessions_root().join("_aux_sessions.json");
        match std::fs::remove_file(&file) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                eprintln!("[sessions] remove legacy aux session sidecar failed: {error}")
            }
        }
    }

    pub(crate) fn from_paths(
        sessions_dir: PathBuf,
        scheduled_profiles_path: PathBuf,
        scheduled_root: PathBuf,
    ) -> Result<Self> {
        let manager = SessionManager::new(sessions_dir.clone())
            .with_context(|| format!("SessionManager::new({}) failed", sessions_dir.display()))?;
        let prefs_snapshot = UserPrefs::load();
        // The design lane has been merged into the work lane: when legacy
        // settings.json has `mode_defaults.design` set and work is empty,
        // backfill the work in-memory mirror from the design value (a
        // one-time read fold, never written back to disk; explicit switches
        // afterwards land on work only). When work already has a value,
        // design does not override it.
        // The design field itself must round-trip verbatim through
        // whole-preferences writes: until the user explicitly writes work,
        // it is the only default value on disk — if an unrelated preferences
        // write evaporated it, a restart could never fold it back (see the
        // `ModeDefaultPrefs::design` comment).
        let mut mode_defaults_snapshot = prefs_snapshot.mode_defaults;
        if mode_defaults_snapshot.work.is_none() {
            mode_defaults_snapshot.work = mode_defaults_snapshot.design;
        }
        // Downgrade-durable overlay (review item 1): the explicit Auto lane
        // choices and an explicit ask_on_guardrail_default ride the
        // `_lane_mode_defaults.json` sidecar precisely because a pre-tri-mode
        // binary's ordinary whole-document save drops the unknown settings
        // flags (see the sidecar doc in mode_state.rs). The sidecar keys that
        // ARE present win — after such a save they are the only surviving
        // carrier of the choice; keys absent leave the settings flag as-is
        // (the hand-edited-settings scenario keeps its current behavior).
        // Boot-time only: no concurrent sidecar writer exists yet (every
        // writer runs under the settings transaction lock), and the overlay
        // must precede the mirror seeding below so every reader of this
        // store — `mode_defaults()`, `code_permission_prefs[_view]`,
        // `resolved_default_mode` — sees the overlaid values.
        let mut code_permission_snapshot = prefs_snapshot.code_permission;
        {
            let lane_defaults_overlay = SessionStore::read_lane_mode_defaults_sidecar_overlay();
            if let Some(work_auto) = lane_defaults_overlay.get("work_auto") {
                mode_defaults_snapshot.work_auto = *work_auto;
            }
            if let Some(last_mode_auto) = lane_defaults_overlay.get("last_mode_auto") {
                code_permission_snapshot.last_mode_auto = *last_mode_auto;
            }
            if let Some(ask_default) = lane_defaults_overlay.get("ask_on_guardrail_default") {
                code_permission_snapshot.ask_on_guardrail_default = *ask_default;
            }
        }
        let store = Self {
            manager: Arc::new(manager),
            scheduled_profiles: Arc::new(RwLock::new(HashMap::new())),
            scheduled_profiles_path: Arc::new(scheduled_profiles_path),
            scheduled_root: Arc::new(scheduled_root),
            scheduled_mutation: Arc::new(Mutex::new(())),
            session_import_lane: Arc::new(Mutex::new(())),
            active: Arc::new(RwLock::new(None)),
            mode_states: Arc::new(RwLock::new(HashMap::new())),
            multi_agent_flags_io: Arc::new(Mutex::new(())),
            pinned_sessions_io: Arc::new(Mutex::new(())),
            hidden_sessions_io: Arc::new(Mutex::new(())),
            session_models_io: Arc::new(Mutex::new(())),
            session_mode_states_io: Arc::new(Mutex::new(())),
            ask_on_guardrail_overrides: Arc::new(RwLock::new(HashMap::new())),
            list_cache: Arc::new(RwLock::new(None)),
            list_cache_generation: Arc::new(AtomicU64::new(0)),
            last_retention_sweep_at: Arc::new(Mutex::new(None)),
            session_models: Arc::new(RwLock::new(HashMap::new())),
            pinned_sessions: Arc::new(RwLock::new(HashMap::new())),
            pinned_sessions_loaded: Arc::new(AtomicBool::new(false)),
            hidden_sessions: Arc::new(RwLock::new(HashMap::new())),
            execution_root_resolver: Arc::new(RwLock::new(None)),
            session_workspaces: Arc::new(RwLock::new(HashMap::new())),
            code_session_predicate: Arc::new(RwLock::new(None)),
            session_mode_states: Arc::new(RwLock::new(HashMap::new())),
            code_permission: Arc::new(RwLock::new(code_permission_snapshot)),
            mode_defaults: Arc::new(RwLock::new(mode_defaults_snapshot)),
            session_purged_hooks: Arc::new(RwLock::new(Vec::new())),
            session_deleted_hooks: Arc::new(RwLock::new(Vec::new())),
            #[cfg(feature = "benchmark-hooks")]
            retention_eviction_observer: Arc::new(Mutex::new(None)),
            #[cfg(feature = "benchmark-hooks")]
            pending_retention_evictions: Arc::new(Mutex::new(
                super::RetentionEvictionRecord::default(),
            )),
        };
        store.load_scheduled_profiles()?;
        store.reconcile_scheduled_profiles_locked()?;
        Ok(store)
    }

    /// Cached read of the upstream `manager.list_sessions()`: after a full directory scan on first access, it caches
    /// `Arc<Vec<SessionMetadata>>`, and subsequent lists share the same snapshot. The invalidation point is the App-side
    /// single write path (`save_session_atomic`/`delete`), so cache-on-disk consistency presupposes that
    /// "all session JSON goes through SessionStore writes" — currently true (save/
    /// set_title/touch_activity/create_new all go through save_session_atomic).
    /// Returning an `Arc` lets callers (such as the AcpPool startup scan) consume it zero-copy.
    ///
    /// Backfill carries a generation guard: if a write occurs while a miss is scanning (the invalidation bumps the generation), that scan result is
    /// discarded and rescanned — otherwise a slow scan started before the write would overwrite the post-write snapshot with the old directory view, and a stale
    /// list (e.g. a renamed title) would persist until the next arbitrary write. Duplicate scans from concurrent misses are
    /// benign (idempotent reads), not worth adding a loading mutex.
    pub(crate) fn list_sessions_cached(&self) -> std::io::Result<Arc<Vec<SessionMetadata>>> {
        let generation_now = self.list_cache_generation.load(Ordering::Acquire);
        let foreign_now = self.sessions_dir_change_token();
        loop {
            if let Some((generation, token, cached)) = self.list_cache.read().clone() {
                if generation == generation_now && token == foreign_now {
                    return Ok(cached);
                }
                // Stale-generation entry: it can be persisted while the waiting writer has
                // not yet cleared the slot or the guard has gone stale, punching through
                // the rescan — the pre-write view must not be returned as a valid snapshot.
            }
            let generation_at_scan = self.list_cache_generation.load(Ordering::Acquire);
            let token_at_scan = self.sessions_dir_change_token();
            let fresh = Arc::new(self.manager.list_sessions()?);
            let mut slot = self.list_cache.write();
            if self.list_cache_generation.load(Ordering::Acquire) == generation_at_scan {
                // No writes during the scan: safe to backfill. The write lock
                // guarantees only one miss contender lands the entry; latecomers
                // reaching the top already hit the cache (or rescan with the
                // newer generation).
                *slot = Some((generation_at_scan, token_at_scan, Arc::clone(&fresh)));
                return Ok(fresh);
            }
            // A write occurred during the scan: discard this result and rescan. Under sustained write activity it rescans at most
            // until the next write gap — same order as the per-list live scan without a cache, so no livelock.
        }
    }

    pub(crate) fn invalidate_list_cache(&self) {
        *self.list_cache.write() = None;
        self.list_cache_generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Cheap staleness token for session records written by ANOTHER process.
    ///
    /// The generation counter above only moves on this process's own writes,
    /// which was sound while `SessionStore` was the single writer. It is not
    /// any more: a headless `agent run` sharing `PINVOU3_HOME` creates and
    /// evicts records under a live GUI, and with a generation-only guard the
    /// GUI keeps serving its boot-time snapshot indefinitely — evicted
    /// sessions stay listed and reject the click that opens them, and the
    /// run's own session never appears. Pairing the generation with the
    /// sessions directory's entry-name set makes a foreign create or delete
    /// invalidate the cache the same way a local write does.
    ///
    /// The token is the sorted set of directory entry names, not the
    /// directory's mtime: a create or delete changes the name set on every
    /// filesystem, while an mtime can stay identical when two mutations land
    /// inside one timestamp tick (CI runners and coarse-granularity mounts
    /// turned exactly that into a missed foreign delete), and delayed mtime
    /// visibility on network mounts would miss it outright. A foreign
    /// in-place rewrite of one record (an atomic temp+rename) leaves the
    /// steady-state name set unchanged and still needs the owning process's
    /// own invalidation. The cost is one getdents per call — the same order
    /// as the stat it replaces at retention-bounded directory sizes.
    /// `None` on a read failure compares equal to itself, so an unreadable
    /// directory degrades to the previous generation-only behaviour rather
    /// than rescanning on every call.
    fn sessions_dir_change_token(&self) -> Option<Vec<std::ffi::OsString>> {
        let mut names: Vec<std::ffi::OsString> = std::fs::read_dir(self.manager.sessions_dir())
            .ok()?
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .collect();
        names.sort_unstable();
        Some(names)
    }

    pub fn list(&self) -> Result<Vec<SessionMetadata>> {
        let mut out = self
            .list_sessions_cached()
            .context("list_sessions failed")?
            .as_ref()
            .clone();
        // Scheduled conversations share the durable store so detail/history can
        // load them normally, but remain owned by the Scheduled Tasks surface.
        // Multi-agent is a persistent switch on ordinary sessions, not a separate
        // session type; only scheduled sessions are isolated here — all other
        // history goes into the ordinary list.
        // Aux conversations (aux- prefix) share the durable store too, so the
        // detail view and history load normally, but they are attached to
        // their main session, opened only through the aux chat panel, and
        // never enter the regular session list.
        // In benchmark builds, evaluation sessions (eval_ prefix, including GAIA
        // private problems) do not enter user history: the normal path is cleaned
        // up by the evaluation runner, and crash leftovers must not leak private
        // problems into the session list.
        // Non-benchmark desktop builds do not keep this prefix semantics, avoiding
        // changes to the ordinary session list when the benchmark feature is absent.
        out.retain(|metadata| {
            !super::validators::is_sched_session_id(&metadata.id)
                && !super::validators::is_aux_session_id(&metadata.id)
        });
        #[cfg(feature = "benchmark-hooks")]
        out.retain(|metadata| !metadata.id.starts_with("eval_"));
        out.sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        Ok(out)
    }

    pub fn load(&self, id: &str) -> Result<SavedSession> {
        self.load_with_context(id)
    }

    /// Engine replacement must observe every already-admitted writer from
    /// the retired incarnation, including its commit notification.
    pub(crate) fn load_for_engine_spawn(&self, id: &str) -> Result<SavedSession> {
        let _mutation = self.scheduled_mutation.lock();
        self.load(id)
    }

    fn load_with_context(&self, id: &str) -> Result<SavedSession> {
        let session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id})"))?;
        // Fail closed on case-variant aliases of AUX records: on
        // case-insensitive filesystems `AUX-<suffix>.json` resolves to the
        // real `aux-…` record while case-sensitive identity tests miss the
        // mismatch, so a caller holding an alias would operate on a
        // different session than the id claims. Requiring the loaded
        // metadata id to equal the requested id makes every downstream
        // prefix/identity decision trustworthy regardless of filesystem
        // case semantics. The check is scoped to aux-prefixed ids (round-31
        // M10): the case-alias concern it covers is aux-only, and a global
        // check would change behavior for any non-aux session whose on-disk
        // metadata.id differs from its filename — previously loadable, now
        // a hard error.
        if super::validators::is_aux_session_id(id) && session.metadata.id != id {
            bail!(
                "session id mismatch: requested '{}' but record holds '{}'",
                id,
                session.metadata.id
            );
        }
        Ok(session)
    }

    /// Pack one session into a full-fidelity `.tar.xz` archive, reusing the
    /// base `deepseek_tui::session_export`. The archive contains the full
    /// context (system prompt, all turn messages, tool calls and results)
    /// plus the portable container JSON; the artifacts directory is packed
    /// by default, and `include_artifacts=false` exports the record only.
    ///
    /// Boundary: what gets packed is the bytes of the
    /// `sessions/<id>/artifacts` directory; ledger/workspace files that the
    /// artifacts panel also lists are not part of the archive — their
    /// "record" travels with `session.json`, and the file bytes themselves
    /// are not distributed with the archive.
    pub(crate) fn export_archive(
        &self,
        id: &str,
        output: &Path,
        include_artifacts: bool,
    ) -> Result<deepseek_tui::session_export::SessionArchiveSummary> {
        validate_session_id(id)?;
        let session = self.load(id)?;
        // 闭合导出→导入循环：导入侧对成员名 fail-closed（`:` 分量挡
        // Windows 盘符/ADS，`\` 归一化防改名），exporter 本身不校验
        // 文件名——凡导入必拒/必改名的文件在此处先行失败并指名，归档
        // 永不产出「导出成功、导入必拒」的产物。目录不存在（Ok(None)）
        // 即无可扫描，直接放行。记录本体字节计入同一张账本（导入侧
        // 把 session.json 也计入总量并受单成员上限）。预扫描对
        // `include_artifacts=false` 的精简导出同样生效（记录本体在两种
        // 模式下都进档案，r7 minor 5）；记录 stat 失败如实失败（load 刚
        // 成功，紧随其后的 stat 故障是异常态，折叠成 0 会低估账本）。
        // 账本口径（r8 M3）：按**档案实际携带的字节**记账——exporter 把
        // journal 长齐后的内存会话 `to_string_pretty` 成 session.json，而
        // on-disk 记录可能是无 journal 的裸导入产物：归档时 session.json
        // ≈ 消息+journal、container.json ≈ journal，实际 ≈ 3× on-disk 而
        // 账本只记 2× on-disk → 「导出成功、导入必拒」。与底座
        // `session_json`（crate 私有）同为 `to_string_pretty(&SavedSession)`
        // 确定性序列化，长度逐字节一致；stat 保留为响度检查（stat 故障即
        // 异常态，如实失败）。标题等无界字符串随记录本体的序列化长度
        // 入账；manifest.json 里的第二份元数据副本另行显式记账（见下方
        // ensure_artifacts_exportable 调用处的 manifest_metadata_bytes）。
        let record_path = self.manager.sessions_dir().join(format!("{id}.json"));
        std::fs::metadata(&record_path)
            .with_context(|| format!("stat session record {}", record_path.display()))?;
        let record_bytes = serde_json::to_string_pretty(&session)
            .map(|serialized| serialized.len() as u64)
            .map_err(|error| {
                anyhow::anyhow!("serialize session record for the export ledger: {error}")
            })?;
        let artifacts_dir = if include_artifacts {
            deepseek_tui::session_export::session_artifacts_dir(self.manager.sessions_dir(), id)?
        } else {
            None
        };
        // manifest.json 内嵌整份 SessionMetadata（底座 ArchiveManifest 的
        // session 字段克隆）：标题等无界字符串在**这份副本**里的字节不随
        // record_bytes 入账（container ≤ record 只覆盖 journal 投影）——
        // 上方「标题随序列化长度自动入账」只对记录本体成立。按同一
        // to_string_pretty 确定性序列化显式记账，>64 KiB 标题的近上限归档
        // 不再「导出成功、导入必拒」（r9 minor）。
        let manifest_metadata_bytes = serde_json::to_string_pretty(&session.metadata)
            .map(|serialized| serialized.len() as u64)
            .map_err(|error| {
                anyhow::anyhow!("serialize session metadata for the export ledger: {error}")
            })?;
        super::import::ensure_artifacts_exportable(
            artifacts_dir.as_deref(),
            record_bytes,
            manifest_metadata_bytes,
        )?;
        // write_session_archive takes the session-store ROOT since the
        // engine-side confinement rework: it derives, validates and confines
        // the artifacts dir itself (invalid ids and links under the store are
        // loud errors), and `include_artifacts` alone gates collection.
        Ok(deepseek_tui::session_export::write_session_archive(
            &session,
            Some(self.manager.sessions_dir()),
            output,
            deepseek_tui::session_export::SessionArchiveOptions {
                include_artifacts,
                ..deepseek_tui::session_export::SessionArchiveOptions::default()
            },
        )?)
    }

    pub(crate) fn persisted_size(&self, id: &str) -> Result<u64> {
        validate_session_id(id)?;
        let path = self.manager.sessions_dir().join(format!("{id}.json"));
        std::fs::metadata(&path)
            .with_context(|| format!("read Session metadata {}", path.display()))
            .map(|metadata| metadata.len())
    }

    /// Persist a whole session snapshot. Crate-internal: every durable write
    /// goes through [`Self::update_messages`] / [`Self::update_artifacts`] /
    /// the persist helpers above; direct whole-snapshot saves are reserved
    /// for the store's own create/recovery paths.
    pub(crate) fn save(&self, session: &SavedSession) -> Result<PathBuf> {
        let _mutation = self.scheduled_mutation.lock();
        // 两分支曾按 scheduled/chat 分流（闭源侧事件串不同）；本树两条腿的
        // 实际行为完全一致，收敛为单一调用（round-9 审）。
        self.persist_then_reconcile(session, "session save")
    }

    /// 会话存储根目录（`~/.pinvou3/sessions/`）。供 archive 导入这类
    /// 兄弟模块按 id 探测记录/artifacts 目录使用；字段 `manager` 保持
    /// store.rs 私有。
    pub(crate) fn sessions_dir(&self) -> PathBuf {
        self.manager.sessions_dir().to_path_buf()
    }

    /// Deleting races with the read-modify-write persist paths
    /// (`set_title`/`update_messages`/`save`): without the same
    /// `scheduled_mutation` guard, a persist that loaded its snapshot before
    /// the delete would rename a stale transcript back over the deletion and
    /// resurrect the session (sidecar entries already purged). Take the same
    /// guard the persist paths hold so the load→persist pair cannot straddle
    /// a delete. Cross-process delete races remain unguarded (no flock here,
    /// consistent with the other sidecar writers).
    pub fn delete(&self, id: &str) -> Result<()> {
        // An invalid id must fail as itself: the derived-id probe below is
        // fail-closed (an unreadable record counts as "present"), so garbage
        // input would otherwise surface as a fabricated "delete aux session"
        // cascade error naming an aux id that was never a session
        // (round-34 minor 5).
        super::validators::validate_session_id(id)?;
        let _mutation = self.scheduled_mutation.lock();
        self.delete_locked(id)
    }

    /// Locking contract of [`Self::delete`]: the caller holds
    /// `scheduled_mutation`. The internal create-rollback paths call the
    /// public [`Self::delete`], which acquires the guard — neither rollback
    /// site runs while a persist's guard is still held. The one exception is
    /// the aux cascade below: it runs inside the guard, so it calls
    /// [`Self::delete_locked`] directly.
    fn delete_locked(&self, id: &str) -> Result<()> {
        // An aux session is never a scheduled session, so this refusal guard
        // applies to cascade targets naturally and the auxiliary-conversation
        // path cannot bypass it.
        // The prefix leg is alias-defeating (round-36 minor 2): on a
        // case-insensitive filesystem a hand-copied `SCHED-<id>.json` IS the
        // automation's record file, and the exact registry check alone
        // would let `delete("SCHED-<id>")` remove it without the
        // automation-owned path.
        if super::validators::is_sched_session_id(id) || self.is_scheduled_session(id)? {
            bail!("Scheduled-run sessions are deleted through their automation");
        }
        // Auxiliary-conversation cascade: deleting a main session first
        // deletes its aux session, whose id is derived (`aux-{id}`) — see
        // [`Self::aux_session_id`], which is fail-closed: only a genuine
        // NotFound counts as "no aux", so a transient stat fault can never
        // skip the cascade. The aux id never owns an aux itself, so the
        // recursion depth is bounded at 1 by the prefix check inside
        // `aux_session_id`. A failed aux delete aborts the main delete — but
        // "abort" is not all-or-nothing once the aux record itself committed:
        // a post-record cleanup fault on the aux leg leaves the aux durably
        // gone (its deletion hook fired) while the main record survives
        // (retention.rs documents the same window for the eviction leg). The
        // state converges: on retry the derived-id probe reports no aux, the
        // cascade is skipped, and the main delete completes.
        if let Some(aux_id) = self.aux_session_id(id) {
            // The mutation guard is already held here, so the cascade leg
            // must re-enter `delete_locked`, not the public `delete` —
            // `scheduled_mutation` is not reentrant (parking_lot), and the
            // public call would deadlock on every main-with-aux delete.
            // Depth stays bounded at 1: an aux id never owns an aux.
            self.delete_locked(&aux_id)
                .with_context(|| format!("delete aux session {aux_id} of {id}"))?;
        }
        // Upstream delete_session removes the session JSON before cleaning the
        // directory: when directory cleanup fails, the JSON is already gone
        // from disk and the error propagates upward — invalidate the snapshot
        // as "a delete was attempted and disk may have changed", without
        // waiting for the unified invalidation after the match (an early Err
        // return would skip it).
        self.invalidate_list_cache();
        let (committed, delete_result) = self.delete_session_record(id);
        if committed {
            // A later workspace/artifact cleanup error does not roll back the
            // durable record removal. Purge store/process side maps now so an
            // error return cannot strand an active id, model binding or turn
            // state forever when the caller never retries.
            self.purge_session_side_maps(&[id.to_string()]);
            // The rewind-backup sidecar is likewise cleaned up with the session (best-effort; see its implementation comment).
            Self::purge_rewound_turns_backups(&[id.to_string()]);
        }
        match delete_result {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                // The session JSON may already have been removed by an earlier
                // delete or interrupted cleanup. Treat that as success, but
                // still remove an orphaned workspace/artifacts directory.
                validate_session_id(id)?;
                let session_dir = self.manager.sessions_dir().join(id);
                match std::fs::remove_dir_all(&session_dir) {
                    Ok(()) => {}
                    Err(dir_err) if dir_err.kind() == ErrorKind::NotFound => {}
                    Err(dir_err) => {
                        return Err(dir_err).with_context(|| {
                            format!("remove stale session dir {}", session_dir.display())
                        });
                    }
                }
            }
            Err(err) => return Err(err).with_context(|| format!("delete_session({id})")),
        }
        Ok(())
    }

    /// Delete the durable session record and report whether that deletion
    /// committed, independently from later workspace/artifact cleanup.
    ///
    /// `SessionManager::delete_session` removes `<id>.json` before recursively
    /// deleting `<id>/`. It can therefore return an error after the durable
    /// record is already gone. In that partial-commit state we must publish the
    /// durable-deletion hook while preserving the original cleanup error for the
    /// caller. Validation plus a direct metadata lookup makes the check
    /// fail-closed: an invalid id or an unreadable path is never interpreted as
    /// a committed deletion.
    pub(crate) fn delete_session_record(&self, id: &str) -> (bool, std::io::Result<()>) {
        let result = self.invoke_session_manager_delete(id);
        let committed = result.is_ok() || self.durable_session_record_is_absent(id);
        if committed {
            self.notify_session_deleted(id);
        }
        (committed, result)
    }

    /// Whether the session JSON is no longer on disk (an invalid id is always
    /// treated as "present", fail-closed). Besides the delete path, the
    /// rebind orphan classification also uses it: only NotFound counts — a
    /// corrupt JSON is not an orphan (review #463: a parse failure must enter
    /// the failed list as retryable, never silently skipped).
    ///
    /// `pub`: the headless CLI's `projects` rebind consumes the same orphan
    /// probe through the `features::sessions` re-export — the same
    /// crate-boundary shape as the other widened rebind halves
    /// (`workspace_binding_artifacts_exist`, `workspace_bindings_under`), so
    /// the store owns the `<sessions root>/<id>.json` layout instead of the
    /// CLI hand-mirroring it (round-39 review).
    pub fn durable_session_record_is_absent(&self, id: &str) -> bool {
        if validate_session_id(id).is_err() {
            return false;
        }
        let record = self.manager.sessions_dir().join(format!("{id}.json"));
        matches!(
            std::fs::metadata(record),
            Err(error) if error.kind() == ErrorKind::NotFound
        )
    }

    /// Wall-clock-derived candidates to probe before refusing loudly. Eight
    /// covers any realistic transient collision; on a genuinely frozen clock
    /// the candidates repeat and the allocation fails loudly by design (the
    /// scheduled-run executor records the run as failed and retryable).
    const GENERATED_ID_ATTEMPTS: usize = 8;

    /// Occupancy probe for a new session id: [`generate_session_id`] derives
    /// from wall-clock nanos, so a backward clock step (or a coarse-clock VM)
    /// can collide with an existing id, and persisting by id is an atomic
    /// replace — a collision silently swaps a live record. Availability is
    /// confirmed through the real NotFound verdict of
    /// [`Self::durable_session_record_is_absent`]: occupancy (collision) and
    /// metadata faults (EACCES/EIO) both move on to the next candidate, and
    /// exhaustion fails loudly — an unconfirmed id is never persisted.
    pub(crate) fn generate_unused_session_id(&self) -> Result<String> {
        self.generate_unused_session_id_with(generate_session_id)
    }

    /// Injectable variant of [`Self::generate_unused_session_id`]: tests
    /// drive the collision/retry path with fixed candidates, and prefixed
    /// namespaces such as `sched-` reuse the same probe discipline behind
    /// their prefix. The candidate queue hooks this variant rather than the
    /// convenience wrapper (R2 SHOULD-1): fork / create_new enter through
    /// the wrapper, the sched site through its own prefixed closure — all
    /// three wired sites consume the queue, so reverting any site to bare
    /// generation turns its wiring pin red (a sched revert previously left
    /// the whole suite byte-identically green, no signal at all).
    pub(crate) fn generate_unused_session_id_with<G: FnMut() -> String>(
        &self,
        generate: G,
    ) -> Result<String> {
        #[cfg(test)]
        {
            let queued = take_generated_id_queue_for_test();
            if !queued.is_empty() {
                // `mut` is needed only in the test build (the closure takes
                // the generator by &mut); in the lib build `generate` flows
                // straight through to inner, and a `mut` on the parameter
                // would be rejected by -D unused-mut (same cfg-gating
                // lesson as the R1 wave).
                let mut generate = generate;
                let mut candidates = queued.into_iter();
                return self.generate_unused_session_id_with_inner(move || {
                    candidates.next().unwrap_or_else(&mut generate)
                });
            }
        }
        self.generate_unused_session_id_with_inner(generate)
    }

    /// Collision/retry loop body (no test hook): each candidate passes the
    /// occupancy probe; exhaustion fails loudly — an unconfirmed id is
    /// never persisted.
    fn generate_unused_session_id_with_inner<G: FnMut() -> String>(
        &self,
        mut generate: G,
    ) -> Result<String> {
        for _ in 0..Self::GENERATED_ID_ATTEMPTS {
            let candidate = generate();
            if self.durable_session_record_is_absent(&candidate) {
                return Ok(candidate);
            }
        }
        bail!(
            "could not allocate an unused session id after {} attempts; \
             clock-derived ids keep colliding with existing records or the \
             sessions directory metadata is unreadable",
            Self::GENERATED_ID_ATTEMPTS
        )
    }

    fn invoke_session_manager_delete(&self, id: &str) -> std::io::Result<()> {
        #[cfg(test)]
        if let Some(kind) = PRE_RECORD_DELETE_FAULTS.lock().remove(id) {
            return Err(std::io::Error::new(
                kind,
                "injected failure before durable session deletion",
            ));
        }
        #[cfg(test)]
        if let Some(kind) = POST_RECORD_DELETE_FAULTS.lock().remove(id) {
            validate_session_id(id).map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, error.to_string())
            })?;
            std::fs::remove_file(self.manager.sessions_dir().join(format!("{id}.json")))?;
            return Err(std::io::Error::new(
                kind,
                "injected cleanup failure after durable session deletion",
            ));
        }
        self.manager.delete_session(id)
    }

    #[cfg(test)]
    pub(crate) fn inject_pre_record_delete_fault(&self, id: &str, kind: ErrorKind) -> Result<()> {
        validate_session_id(id)?;
        PRE_RECORD_DELETE_FAULTS.lock().insert(id.to_string(), kind);
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inject_post_record_delete_fault(&self, id: &str, kind: ErrorKind) -> Result<()> {
        validate_session_id(id)?;
        POST_RECORD_DELETE_FAULTS
            .lock()
            .insert(id.to_string(), kind);
        Ok(())
    }

    pub(crate) fn notify_session_deleted(&self, id: &str) {
        // Never execute extension code while holding the registry lock. A hook
        // may register another hook (or enter another lifecycle seam); cloning
        // the Arc list first prevents lock-order inversions and self-deadlock.
        let hooks = self.session_deleted_hooks.read().clone();
        for hook in hooks {
            hook(id);
        }
    }

    /// Durable message count for the send-path anchor (round-7 review P-1):
    /// streams the record through a bounded `BufReader` and deserializes only
    /// the metadata projection — serde skips the messages array without
    /// building `Message` values and without buffering the whole transcript
    /// in memory. Callers run this on a blocking worker, never on an async
    /// executor thread. Every in-repo writer maintains
    /// `metadata.message_count == messages.len()` (update_messages, engine
    /// persist, admitted display, fork, import all set it), so an explicit
    /// count (including `Some(0)`) matches what `load` would count.
    /// `None` = record absent/unreadable (or missing the `message_count`
    /// field); only then does the caller fall back to a full `load` (e.g. if
    /// a transient read raced a rename, the full load can still succeed).
    pub fn durable_message_count(&self, id: &str) -> Option<usize> {
        if validate_session_id(id).is_err() {
            return None;
        }
        let path = self.manager.sessions_dir().join(format!("{id}.json"));
        let file = std::fs::File::open(path).ok()?;
        #[derive(serde::Deserialize)]
        struct RecordProjection {
            metadata: RecordMetadataProjection,
        }
        #[derive(serde::Deserialize)]
        struct RecordMetadataProjection {
            #[serde(default)]
            message_count: Option<usize>,
        }
        let projection: RecordProjection =
            serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
        projection.metadata.message_count
    }

    /// Distinguish "no record on disk" from a real classification failure.
    /// A missing record makes delete idempotent (see `delete`'s
    /// NotFound-tolerant contract above); a directory or symlink at the
    /// record path or an inaccessible parent must still fail loudly, so only
    /// a clean NotFound counts as missing. Scheduled runs carry their own
    /// on-disk store and are never "missing" here.
    pub fn session_record_missing(&self, id: &str) -> Result<bool> {
        validate_session_id(id)?;
        if self.is_scheduled_session(id)? {
            return Ok(false);
        }
        let path = self.manager.sessions_dir().join(format!("{id}.json"));
        match std::fs::symlink_metadata(&path) {
            // Only a clean "not found" counts as missing; when a directory or symlink
            // (including a dangling symlink) occupies the record path, return an
            // error as promised by this function's doc (consistent with the
            // non-file handling in `session_kind`) — downstream `delete_session`
            // relies on this loud failure, and silently treating it as missing
            // would let cleanup callers bypass the guard.
            Ok(metadata) if metadata.is_file() => Ok(false),
            Ok(_) => Err(anyhow::Error::msg(format!(
                "session record path is not a regular file: {id}"
            ))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            Err(error) => {
                Err(anyhow::Error::new(error).context(format!("classify local Session {id}")))
            }
        }
    }

    pub fn session_kind(&self, id: &str) -> Result<SessionKind> {
        validate_session_id(id)?;
        if self.is_scheduled_session(id)? {
            Ok(SessionKind::ScheduledRun)
        } else {
            let path = self.manager.sessions_dir().join(format!("{id}.json"));
            if !std::fs::symlink_metadata(&path)
                .with_context(|| format!("classify local Session {id}"))?
                .is_file()
            {
                bail!("local Session record is not a file");
            }
            Ok(SessionKind::Chat)
        }
    }

    /// Whether the session directory carries the native code-session marker.
    ///
    /// Durable, host-independent counterpart of the registered code-session
    /// predicate: that predicate answers from an index the host has loaded,
    /// so a host which never registers one (the headless runner) reads every
    /// code session as an ordinary plain chat — and then resolves it to the
    /// wrong consent scope and the wrong instruction layer. The marker file
    /// is written beside the transcript precisely for index-less recovery,
    /// and both live under this store's session directory, so the probe
    /// belongs here rather than reaching across into the code-session
    /// feature (which would close a dependency cycle).
    pub fn has_code_session_marker(&self, id: &str) -> bool {
        // Validate before the join, like every other path out of this store:
        // an id such as `../outside` must not turn the probe into an escaping
        // path read.
        validate_session_id(id).is_ok()
            && self
                .manager
                .sessions_dir()
                .join(id)
                .join(CODE_SESSION_MARKER_FILE)
                .is_file()
    }

    pub fn set_execution_root_resolver(&self, resolver: ExecutionRootResolver) {
        *self.execution_root_resolver.write() = Some(resolver);
    }

    pub fn set_code_session_predicate(&self, predicate: CodeSessionPredicate) {
        *self.code_session_predicate.write() = Some(predicate);
        self.reconcile_code_default_modes();
    }

    /// Register a session-purged hook (dependency inversion, see
    /// [`SessionPurgedHook`]). The app composition root registers the
    /// timing/pending_user_input cleanup once the pool is ready; store
    /// clones share the same Arc, so injection takes effect immediately.
    pub fn register_session_purged_hook(&self, hook: SessionPurgedHook) {
        self.session_purged_hooks.write().push(hook);
    }

    /// Register a durable-session-deleted hook. Runtime hooks are intentionally
    /// not backed by an ever-growing replay log: deletions that happen during
    /// store boot are recovered by the composition root's on-disk orphan
    /// reconciliation before normal producers start.
    pub fn register_session_deleted_hook(&self, hook: SessionDeletedHook) {
        self.session_deleted_hooks.write().push(hook);
    }

    /// Notifies all registered parties after a session is deleted from the
    /// store ([`SessionStore::delete`] and deep paths without an app handle
    /// such as retention policy/scheduled cleanup). Failures are silent
    /// (hook implementations own their idempotency) and must not block the
    /// deletion path.
    ///
    /// Locking contract, stated precisely because it is narrower than "all
    /// store-side locks are released": every sidecar io mutex IS released
    /// before this fires (the purge scopes each guard for exactly that
    /// reason), but `delete` holds `scheduled_mutation` across the whole
    /// path, so a hook runs with that one held. `parking_lot::Mutex` is not
    /// reentrant, so a hook that calls back into `delete`, or into any other
    /// entry point that takes `scheduled_mutation`, self-deadlocks. Hooks
    /// must treat the store as read-only.
    pub(crate) fn notify_session_purged(&self, id: &str) {
        let hooks = self.session_purged_hooks.read().clone();
        for hook in hooks {
            hook(id);
        }
    }

    pub(crate) fn reconcile_code_default_modes(&self) {
        // Code sessions with an explicit per-session record: left for load_session_mode_states to override,
        // not handled here.
        let persisted: HashSet<String> = self.session_mode_states.read().keys().cloned().collect();
        let mut m = self.mode_states.write();
        for (id, state) in m.iter_mut() {
            if !persisted.contains(id)
                && (self.is_code_session(id) || self.session_workspace_binding(id).is_some())
            {
                if state.mode == SerializableMode::Yolo {
                    state.mode = SerializableMode::Plan;
                } else if state.implicit_startup_default && state.mode == SerializableMode::Auto {
                    // 启动装载先于本谓词注册（同一 setup 钩子，装载在前）：
                    // 无绑定 code 会话经无谓词分支把默认缓存成 Auto，重启
                    // 后会把只读 Plan 默认静默翻成可执行（zhuowp #809 P2）。
                    // 谓词就绪后按当前默认重解析；标记一次性消费，之后
                    // 用户在本次运行中的显式改档不受后续 reconcile 影响。
                    // 显式 Auto 选择落在 persisted 记录里，走不到这支。
                    state.mode = self.resolved_default_mode(id);
                    state.implicit_startup_default = false;
                }
            }
        }
    }

    pub fn session_roots(&self, id: &str) -> Result<SessionRoots> {
        // This helper is a path authority boundary, not merely a convenience
        // accessor. Validate before any join so callers can never turn a
        // Session id such as `../outside` into an escaping workspace path.
        validate_session_id(id)?;
        if let Some(profile) = self.scheduled_profile(id) {
            return Ok(SessionRoots {
                execution: profile.workspace.clone(),
                ledger: profile.workspace,
                bound: false,
            });
        }
        if self.is_scheduled_session(id)? {
            bail!("Scheduled-run session '{id}' has no persisted execution profile");
        }
        // The production-injected resolver (lib.rs) already covers both binding
        // kinds: codex_acp native code sessions' project bindings plus plain chat
        // sessions' user working-directory bindings (sidecar). The .or_else
        // fallback here is defensive and only applies when no resolver is
        // injected (tests / early startup) — bridge goes through the resolver
        // directly (bridge.rs) and never hits this fallback.
        let bound_project_root = self
            .execution_root_resolver
            .read()
            .as_ref()
            .and_then(|resolver| resolver(id))
            .or_else(|| self.session_workspace_binding(id));
        Ok(session_roots_for(id, bound_project_root))
    }

    pub fn ledger_root(&self, id: &str) -> Result<PathBuf> {
        Ok(self.session_roots(id)?.ledger)
    }

    pub fn set_title(&self, id: &str, title: String) -> Result<()> {
        // The title and transcript live in the same JSON. The Engine also writes this
        // file while a scheduled session is generating, so load / modify / save must sit under the same lock; otherwise a rename could overwrite
        // the new messages the Engine just persisted with a stale snapshot.
        let _mutation = self.scheduled_mutation.lock();
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for title update"))?;
        session.metadata.title = title;
        self.persist_then_reconcile(&session, "title update")?;
        Ok(())
    }

    /// Conditional (compare-and-set) title write: persists `title` only while
    /// the persisted title still equals `expected_title`, under the same
    /// mutation lock as [`Self::set_title`]. Returns whether the write landed.
    /// Auto-titlers (the native default naming and the bridge persist lanes)
    /// use this so a manual rename from any end that lands between their read
    /// and their write is never clobbered (2026-11-27 review P2): the check and
    /// the write share one lock window, unlike the previous
    /// load-then-check-then-set_title sequence whose default-value look at the
    /// title sat outside the write lock.
    pub fn set_title_if_current(
        &self,
        id: &str,
        expected_title: &str,
        title: String,
    ) -> Result<bool> {
        let _mutation = self.scheduled_mutation.lock();
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for conditional title update"))?;
        if session.metadata.title != expected_title {
            return Ok(false);
        }
        session.metadata.title = title;
        self.persist_then_reconcile(&session, "conditional title update")?;
        Ok(true)
    }

    /// Metadata write for directory rebind (same load→patch→persist pattern
    /// as set_title). Only the SavedSession metadata workspace field changes;
    /// messages/transcript are untouched — old paths referenced by historical
    /// turns are factual records and stay as-is. The caller (command layer)
    /// owns the active-turn fence; the lock here guards against Engine writes.
    /// The load context deliberately does not embed the session id: the
    /// command layer logs this error chain and rebind logs must not persist
    /// session ids (CodeQL cleartext-logging, review #463 round 7); the id is
    /// available to the caller at the failure site.
    pub fn set_workspace(&self, id: &str, workspace: PathBuf) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| "load_session for workspace rebind".to_string())?;
        session.metadata.workspace = workspace;
        // In-place workspace rewrite: no session created or removed, so the
        // post-persist retention rescan is skipped (round-18 MAJOR-4).
        self.persist_in_place(&session, "workspace rebind")?;
        Ok(())
    }

    /// Persist the provider route the engine spawn actually resolved onto the
    /// session record (same load→patch→persist pattern as [`Self::set_title`]).
    ///
    /// The foundation's create path
    /// (`create_saved_session_with_id_and_mode`) stamps every new record with
    /// the engine default `model_provider = "deepseek"`; the app resolves the
    /// real route only at spawn, so without this write a session riding the
    /// moonshot/zai/... wire reads back as "deepseek" and misleads diagnosis.
    ///
    /// The caller supplies the canonical `(kind, exact id)` pair for the
    /// resolved route (`bridge::persisted_provider_route`), and both fields
    /// are written together: a record created by the CodeWhale CLI in a
    /// shared home can carry a non-None `model_provider_id` naming the
    /// previous route, and rewriting only the kind would leave exactly the
    /// mismatched pair the foundation's fail-closed
    /// `resolve_persisted_provider_identity` rejects at the next resume
    /// (review #713 round 2) — even with both providers configured.
    pub fn stamp_resolved_provider(
        &self,
        id: &str,
        kind: &str,
        provider_id: Option<&str>,
    ) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for provider stamp"))?;
        session.metadata.model_provider = kind.to_string();
        session.metadata.model_provider_id = provider_id.map(str::to_string);
        // In-place metadata rewrite: no session created or removed, so the
        // post-persist retention rescan is skipped (round-18 MAJOR-4).
        self.persist_in_place(&session, "provider stamp")?;
        Ok(())
    }

    /// Artifact-path rebase for directory rebind (review #463 round-10
    /// Major 2): `SavedSession.artifacts[].storage_path` persists absolute
    /// workspace paths for deliverables, and without this pass every
    /// pre-rebind deliverable keeps rendering with the vanished root — fails
    /// to open, never healed by the frontend reconcile (its relative→absolute
    /// escape hatch is spent on an already-absolute stale entry), and dropped
    /// from the cross-session deliverables index. Same load→patch→persist
    /// pattern as [`Self::set_workspace`]; only the `storage_path` fields the
    /// caller's `translate` closure maps are rewritten, so record ids,
    /// timestamps and byte sizes survive intact. The path math lives with the
    /// caller (the command layer's `rebind_target_path`, single-sourced with
    /// the binding lanes) rather than in a sessions→codex_acp dependency.
    /// Returns the number of rebased entries; 0 persists nothing.
    ///
    /// The load context deliberately does not embed the session id (same
    /// CodeQL cleartext-logging constraint as `set_workspace`).
    pub fn rebase_workspace_artifact_paths(
        &self,
        id: &str,
        translate: &dyn Fn(&Path) -> Option<PathBuf>,
    ) -> Result<usize> {
        let _mutation = self.scheduled_mutation.lock();
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| "load_session for artifact-path rebase".to_string())?;
        let mut rebased = 0;
        for artifact in &mut session.artifacts {
            if let Some(next) = translate(&artifact.storage_path) {
                // The translate closure's `to`-side arm returns candidates
                // already under the target unchanged (retry semantics); skip
                // those so an already-converged session persists nothing.
                if next != artifact.storage_path {
                    artifact.storage_path = next;
                    rebased += 1;
                }
            }
        }
        if rebased > 0 {
            // In-place artifact-path rewrite: see persist_in_place (round-18 MAJOR-4).
            self.persist_in_place(&session, "artifact-path rebase")?;
        }
        Ok(rebased)
    }

    pub fn touch_activity(&self, id: &str) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        validate_session_id(id)?;
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for activity update"))?;
        session.metadata.updated_at = Utc::now();
        self.persist_then_reconcile(&session, "activity update")?;
        Ok(())
    }

    /// Roll back a session record a create path just persisted after a later
    /// step failed: delete through the public [`Self::delete`] (which takes
    /// the `scheduled_mutation` guard — no caller of this helper holds it) and
    /// fold a failed rollback into the returned error so the caller sees both
    /// failures. `what` names the rollback in the message; the chat paths
    /// surface the session id, the aux path keeps ids out of its wording (the
    /// command layer surfaces them and the boot log prints the chain).
    fn rollback_created_session(
        &self,
        id: &str,
        error: anyhow::Error,
        what: &str,
    ) -> anyhow::Error {
        match self.delete(id) {
            Ok(()) => error,
            Err(rollback_error) => anyhow::anyhow!("{error:#}; {what}: {rollback_error:#}"),
        }
    }

    pub fn create_new(
        &self,
        model: String,
        model_id: Option<String>,
        workspace: PathBuf,
    ) -> Result<SavedSession> {
        self.create_new_inheriting_default(model, model_id, workspace, None)
    }

    pub(crate) fn create_new_inheriting_default(
        &self,
        model: String,
        model_id: Option<String>,
        workspace: PathBuf,
        inherited_default_revision: Option<String>,
    ) -> Result<SavedSession> {
        // Probe→persist is not one atomic step here: `save` re-takes the
        // non-reentrant scheduled_mutation, so the lock cannot simply span
        // both. Two concurrent create_new calls landing on the same clock
        // tick (coarse-clock VM) can both probe absent and the later atomic
        // replace still wins — the same disclosed residual window as
        // create_aux_session ("closing that window needs a foundation-level
        // exclusive-create"). fork and the sched- namespace hold the lock
        // across probe+persist and have no such window in-process
        // (scheduled_mutation is process-local; the cross-process
        // probe→rename TOCTOU stays under the repo's disclosed no-flock
        // stance).
        let id = self.generate_unused_session_id()?;
        let mut session = create_saved_session_with_id_and_mode(
            id.clone(),
            &[],
            &model,
            &workspace,
            0,
            None,
            None,
        );
        session.metadata.title = NEW_CHAT_TITLE.to_string();
        // Per-session model: persist the sidecar first, then publish the
        // Session JSON, to avoid a write failure leaving a session that
        // appears created successfully yet falls back to another model after
        // restart.
        if let Some(mid) = model_id {
            // 开源侧无账户平台目录默认：`default_model_for_new_session_with_origin`
            // 的继承出处恒为 None，参数仅维持命令层契约；本地模型一律按
            // local 引用绑定。
            let _ = inherited_default_revision;
            let selection = ModelSelectionRef::local(mid);
            self.set_session_model_ref(&id, Some(selection))?;
        }
        if let Err(error) = self.save(&session) {
            return Err(self.rollback_created_session(
                &id,
                error,
                &format!("rollback Session {id}"),
            ));
        }
        Ok(session)
    }

    /// The aux session id of a main session, derived as `aux-{parent_id}`
    /// (round-30 B8): the main↔aux association is a pure function of the id,
    /// so "one aux per main" holds by construction and no persisted mapping
    /// exists. Parent ids are 13-char lowercase base36 and
    /// [`validate_session_id`] accepts `[A-Za-z0-9_-]`, so the derived id is
    /// always a valid session id and always carries the `aux-` prefix the
    /// aux tool-surface gates and list filters key on.
    pub(crate) fn aux_session_id_for(parent_id: &str) -> String {
        format!("aux-{parent_id}")
    }

    /// The forward query `main_id → Option<aux_id>` (round-30 B8): compute the
    /// derived id, then probe whether its record is on disk. Fail-closed —
    /// `durable_session_record_is_absent` counts only a genuine NotFound as
    /// absent, so a transient stat fault reads as "aux present" and no
    /// destructive path (delete / discard / retention eviction) can mistake
    /// "unknown" for "no aux". An aux id itself has no aux (the prefix check
    /// keeps the delete cascade's recursion depth at 1).
    pub fn aux_session_id(&self, main_id: &str) -> Option<String> {
        if super::validators::is_aux_session_id(main_id) {
            return None;
        }
        let aux_id = Self::aux_session_id_for(main_id);
        if self.durable_session_record_is_absent(&aux_id) {
            None
        } else {
            Some(aux_id)
        }
    }

    /// Creates the auxiliary conversation of `parent_id` under the derived id
    /// `aux-{parent_id}` (same prefixed-creation pattern as the `sched-`
    /// precedent): a fixed internal default title, model and workspace
    /// inherited from the main session (including the per-session model
    /// binding in `_session_models.json`). Any failed step rolls back the
    /// persisted session JSON so no orphan aux session survives.
    /// Reuse semantics (return the existing record when it loads) live in
    /// [`Self::get_or_create_aux_session`], not here. Concurrent creators
    /// converge on the same derived id and write the same content, so no
    /// creation lock is needed.
    ///
    /// Crate-visible for tests and the command layer only — outside callers
    /// must go through [`Self::get_or_create_aux_session`].
    pub(crate) fn create_aux_session(&self, parent_id: &str) -> Result<SessionMetadata> {
        // Reject aux-of-aux in the creation path itself (not only via the
        // get-or-create wrapper).
        ensure_parent_can_own_aux(parent_id)?;
        let parent = match self.load(parent_id) {
            Ok(parent) => parent,
            // A genuinely missing parent (deleted, or evicted between the
            // panel's last action and this ensure) is a different failure
            // class than a transient read fault: name it so the panel's
            // ensureFailed is recognizable instead of a generic load error.
            Err(error) if is_not_found_error(&error) => {
                bail!("the parent session no longer exists (deleted or evicted)")
            }
            Err(error) => {
                return Err(error).with_context(|| "load the parent session for aux creation");
            }
        };
        let id = Self::aux_session_id_for(parent_id);
        // Note: the copied `metadata.workspace` is record-keeping only — no
        // production reader resolves an aux session's roots from it
        // (`SessionStore::session_roots` never reads `metadata.workspace`, and
        // no workspace-binding sidecar is written for aux), so the aux
        // execution root always resolves to the private
        // `sessions/aux-<id>/workspace`. Keep it truthful for debugging, but
        // do not read it as a binding.
        let mut session = create_saved_session_with_id_and_mode(
            id.clone(),
            &[],
            &parent.metadata.model,
            &parent.metadata.workspace,
            0,
            None,
            None,
        );
        session.metadata.title = AUX_SESSION_TITLE.to_string();
        // The per-session model binding lives in the `_session_models.json`
        // sidecar, not in `metadata.model`: same order as `create_new` — write
        // the sidecar before publishing the session JSON; when a later step
        // fails and the session is rolled back, `purge_session_side_maps`
        // removes this binding along with it.
        // Concurrent-ensure narrowing (round-34 minor 1, hoisted above the
        // model-sidecar write per round-36 minor 1): a lagging ensure that
        // observed NotFound at its own entry load must not overwrite a
        // record a concurrent ensure (or a turn on it) just published at
        // the same derived path — a healthy record is reused, and a record
        // that loads with any other error fails closed exactly like the
        // entry probe (never overwrite what cannot be read). The hoist also
        // NARROWS the losing-creator window on the winner's
        // `_session_models.json` binding (round-37 MAJOR-3: a winner
        // publishing between this re-check and the sidecar write still gets
        // its binding overwritten with the parent's current choice — the
        // re-check narrows, it does not stop, so the earlier reviewer
        // wording said too much). This re-check is not an atomic create:
        // a save landing after another creator's first transcript write can
        // still clobber, and closing that residual window needs a
        // foundation-level exclusive-create — disclosed.
        match self.load(&id) {
            Ok(existing) => return Ok(existing.metadata),
            Err(error) if !is_not_found_error(&error) => {
                return Err(error).with_context(|| "re-check the aux record before create");
            }
            Err(_) => {}
        }
        if let Some(selection) = self.session_model_ref_override(parent_id) {
            self.set_session_model_ref(&id, Some(selection))?;
        }
        if let Err(error) = self.save(&session) {
            return Err(self.rollback_created_session(
                &id,
                error,
                "rollback of the aux record failed",
            ));
        }
        // The save above can trigger the retention sweep; the pair-liveness
        // ordering protects a parent whose aux record is fresh, but a
        // concurrent out-of-band delete can still commit the parent between
        // the load at entry and now. Re-check and roll the newborn record
        // back instead of leaving a dead-parent/live-aux orphan.
        // NotFound-only (round-20 minor-9, the taxonomy used everywhere else
        // in this module): only a genuinely gone parent rolls the create
        // back. A transient load fault is not an eviction — rolling back
        // there would destroy a healthy aux record and misreport the cause,
        // so it propagates as an error instead.
        let parent_evicted = match self.load(parent_id) {
            Ok(_) => false,
            Err(error) if is_not_found_error(&error) => true,
            Err(error) => {
                return Err(error)
                    .with_context(|| "re-check the parent session after aux creation");
            }
        };
        if parent_evicted {
            return Err(self.rollback_created_session(
                &id,
                anyhow::anyhow!("the parent session was evicted while creating its aux session"),
                "rollback of the aux record failed",
            ));
        }
        // Creation-time posture init (review JensenChen28 5801173510) — the
        // last statement after every rollback point above, so a rolled-back
        // create never leaves a mode record for a dead aux id. Full posture
        // semantics on [`Self::pin_aux_mode_from_parent`].
        self.pin_aux_mode_from_parent(&id, parent_id);
        Ok(session.metadata)
    }

    /// Creation/reuse-time posture init for auxiliary chat sessions (review
    /// JensenChen28 5801173510 + 5802339766): an aux id without its own
    /// mode-state record resolves through `resolved_default_mode` to the
    /// unbound-plain default Auto — the one posture the web admission gate
    /// refuses (the web face has no approval-card surface), and the aux lane
    /// has no mode control of its own (the panel never activates the
    /// session, so the parent's mode chip cannot reach it): a default aux
    /// dead-ended on its first send with no reachable recovery. The posture
    /// is the parent's current effective mode at pin time; when that is
    /// Auto (the fallback resolution, or an explicit desktop choice the web
    /// face still cannot serve), substitute the safe tier Plan — the
    /// read-only posture every face serves (the aux panel is a
    /// restrictTools question-only lane, which Plan matches). Explicit
    /// Plan/Yolo parents are inherited verbatim (Yolo is the parent's own
    /// confirmed opt-out, mirrored to its side panel).
    ///
    /// `set_mode` is the interactive lenient lane (best-effort persist,
    /// like every mode chip write): a failed sidecar write keeps the
    /// in-memory pin for this process, and — because the reuse leg of
    /// [`Self::get_or_create_aux_session`] re-pins while the durable record
    /// is still missing — the next panel open retries the write, so the
    /// persist-failure residual self-heals instead of surviving a restart
    /// as a web dead-end. The unused-result binding is the `must_use`
    /// contract only: `set_mode` is `Ok` by construction and logs persist
    /// failures itself (boot-log discipline keeps session ids off stderr).
    ///
    /// Former residual (zhuowp round-4 P2, resolved by the gitlink this PR
    /// consumes): the aux lane's reader capability
    /// (`mcp_session-reader_read_session`, the parent-history fetch) used to
    /// be classified NON-readonly by the consumed engine's MCP adapter — the
    /// child's `is_mcp_read_helper` allowlist did not know the fork's
    /// session-reader tools — so the pinned Plan posture (the only posture
    /// every face serves) rejected its calls before execution/approval and
    /// the advertised parent-history fetch was deterministically dead under
    /// the pin. Host rulesets are deny-only and could not carve an exception
    /// into that capability gate, and the pin itself cannot change without
    /// re-breaking one of the two constraints above (the web face refuses
    /// Auto; weakening Plan is not an option), so the durable fix was the
    /// child-side classification change: the fork's first-party read-only
    /// session-reader surface now sits in the child's read-helper allowlist
    /// (CodeWhale PR #157, squash `687358f7e`, consumed via `pinvou3-clean`),
    /// and the pinned Plan posture admits the scoped read again — exact-name
    /// matching keeps every other MCP tool on the same classification as
    /// before, so the general gate is not weakened.
    fn pin_aux_mode_from_parent(&self, aux_id: &str, parent_id: &str) {
        let parent_state = self.mode_state(parent_id);
        let aux_mode = match parent_state.mode {
            SerializableMode::Auto => SerializableMode::Plan,
            supported => supported,
        };
        let _ = self.set_mode(aux_id, aux_mode);
        // Round-5 review minor: the aux ask toggle follows the parent's
        // effective armed state instead of the global default, so an armed
        // parent's side panel asks like its parent (the parent's own opt-out
        // is the thing being mirrored) and a silent-deny parent's panel
        // stays silent — a global-OFF default under an armed Yolo parent
        // used to hard-deny silently in the aux while the parent raised
        // cards. An explicit aux override always wins and is never stomped;
        // the call rides the same confirmed-absent gating as the mode pin
        // above, so an existing aux choice is never re-resolved.
        self.seed_aux_ask_from_parent(aux_id, parent_state.ask_on_guardrail);
    }

    /// Confirmed-absent probe for the reuse leg of the aux mode pin (review
    /// JensenChen28 5802339766): aux records materialized by pre-tri-mode
    /// builds carry no mode-state record at all, and the web face refuses
    /// the resulting Auto resolution with no aux mode control to escape it
    /// — the only recovery this PR originally offered was the panel's
    /// restart, which deletes the old transcript. The reuse leg therefore
    /// initializes the missing record, but only on a CONFIRMED absence,
    /// with the same discipline as [`Self::durable_session_record_is_absent`]
    /// and `session_record_absent_for_sweep`: unknown is never absent in a
    /// write path. A transient sidecar fault, a parse failure, or a
    /// quarantine (a corrupt-parse quarantine also removes the file, so
    /// that absence states nothing any writer asserted — the same
    /// distinction [`Self::durable_mode_entry`] draws) all skip the init;
    /// the next panel open retries, so skipping self-heals. A durable
    /// entry — including a Yolo pin inherited from a since-switched parent
    /// — is an existing choice and is never re-resolved here.
    /// The shared durable mode map's path. Accessor, not the literal: the
    /// quarantine flag compares against `shared_mode_map_file_name()`, so a
    /// rename must move both sites together (round-10 review). `pub(crate)`
    /// so the command-layer side-effect tests can assert the durable mint
    /// surface without hardcoding the file name (round-5 review: the
    /// no-side-effect gate probe reads the durable map, not the aux-only
    /// in-memory mirror).
    pub(crate) fn shared_mode_map_file(&self) -> std::path::PathBuf {
        crate::platform::paths::sessions_root()
            .join(crate::features::sessions::sidecars::shared_mode_map_file_name())
    }

    fn durable_aux_mode_record_confirmed_absent(&self, id: &str) -> bool {
        // Single-file read, but under the same mutex as the mutators so the
        // probe cannot straddle a mutation's RMW sequence
        // (`durable_mode_entry` holds it for the same reason).
        let _io = self.session_mode_states_io.lock();
        let file = self.shared_mode_map_file();
        match std::fs::read_to_string(&file) {
            Ok(content) => match serde_json::from_str::<
                std::collections::HashMap<String, SerializableMode>,
            >(&content)
            {
                Ok(entries) => !entries.contains_key(id),
                // A parse failure is unknown state, not an absence.
                Err(_) => false,
            },
            // Absent is authoritative — the mutation path removes the file
            // when its last entry goes away — but NOT after a quarantine
            // (round-9 minor): quarantining a corrupt parse also removes the
            // file, and that absence is unknown state, not a statement any
            // writer made.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                !crate::features::sessions::sidecars::shared_mode_map_quarantined()
            }
            Err(_) => false,
        }
    }

    /// Get-or-create for the derived aux id: the record exists and loads →
    /// return it; a genuine NotFound → create it. Every other load failure
    /// propagates — with a derived id, "recreate" would overwrite the record
    /// at the same path, so an unreadable record (transient fault OR
    /// permanent corruption) must never fall into the creation leg
    /// (round-30 B4/B8). The panel surfaces the error as ensureFailed; the
    /// user's recovery for a truly dead record is an explicit discard.
    /// An auxiliary conversation must not own an aux session (aux-of-aux): an
    /// aux session is itself a Chat kind, so the command layer's
    /// `ensure_chat_session` cannot catch it — the single creation entry point
    /// must reject it explicitly.
    pub fn get_or_create_aux_session(&self, parent_id: &str) -> Result<SessionMetadata> {
        ensure_parent_can_own_aux(parent_id)?;
        let aux_id = Self::aux_session_id_for(parent_id);
        match self.load(&aux_id) {
            Ok(aux) => {
                // Legacy-compat posture init (review JensenChen28 5802339766):
                // the creation-time pin only covers aux records this binary
                // creates; a pre-tri-mode record carries no mode-state entry
                // and still dead-ends the web face on its first send. See
                // [`Self::durable_aux_mode_record_confirmed_absent`] for the
                // confirmed-absence discipline and
                // [`Self::pin_aux_mode_from_parent`] for the posture rule.
                if self.durable_aux_mode_record_confirmed_absent(&aux_id) {
                    self.pin_aux_mode_from_parent(&aux_id, parent_id);
                }
                Ok(aux.metadata)
            }
            Err(error) if is_not_found_error(&error) => self.create_aux_session(parent_id),
            Err(error) => Err(error).with_context(|| "load the aux session of this task"),
        }
    }

    pub fn update_messages(&self, id: &str, messages: Vec<Message>) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for transcript update"))?;
        if looks_like_truncating_overwrite(&session.messages, &messages) {
            anyhow::bail!(
                "refusing to overwrite {} existing messages with {} unrelated messages",
                session.messages.len(),
                messages.len()
            );
        }
        session.metadata.message_count = messages.len();
        session.metadata.updated_at = Utc::now();
        session.messages = messages;
        self.persist_then_reconcile(&session, "transcript update")?;
        Ok(())
    }

    // 本树仅测试调用（forwarder 的调用点全在 #[cfg(test)]）；生产写入走
    // update_messages/transcript 主路径。闭源 fork 控制器 lane 的存活面按
    // 测试门保留（round-9 审）。
    #[cfg(test)]
    pub fn compare_and_swap_messages(
        &self,
        id: &str,
        expected_revision: &str,
        messages: Vec<Message>,
    ) -> Result<String> {
        let _mutation = self.scheduled_mutation.lock();
        if self.is_scheduled_session(id)? {
            bail!("Cannot replace messages for scheduled-run session '{id}'");
        }
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for transcript CAS"))?;
        let current_revision = transcript_revision(&session.messages)?;
        if current_revision != expected_revision {
            // 裸错误码,不加人类可读后缀:web 桥按精确文本匹配
            // WEB_TURN_ERROR_KEYS 映射本地化文案(bridge.js),带后缀的字符串
            // 会静默脱靶、把原文直接渲染进 en/ja 界面;人读细节走 log。
            log::warn!("transcript CAS 拒绝过期修订: 会话内容已在远程控制编辑期间发生变化");
            bail!("session_revision_conflict");
        }
        if looks_like_truncating_overwrite(&session.messages, &messages) {
            bail!(
                "refusing to overwrite {} existing messages with {} unrelated messages",
                session.messages.len(),
                messages.len()
            );
        }

        let next_revision = transcript_revision(&messages)?;
        session.metadata.message_count = messages.len();
        session.metadata.updated_at = Utc::now();
        session.messages = messages;
        self.persist_then_reconcile(&session, "transcript CAS")?;
        Ok(next_revision)
    }

    pub fn update_artifacts(&self, id: &str, paths: Vec<String>) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        if self.is_scheduled_session(id)? {
            bail!("Cannot replace artifacts for scheduled-run session '{id}'");
        }
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for artifact update"))?;
        let session_id = session.metadata.id.clone();
        session.artifacts = paths
            .into_iter()
            .enumerate()
            .map(|(idx, p)| {
                super::retention::fabricated_tool_output_record(&session_id, idx, PathBuf::from(&p))
            })
            .collect();
        session.metadata.updated_at = Utc::now();
        self.persist_then_reconcile(&session, "artifact update")?;
        Ok(())
    }

    pub fn active_id(&self) -> Option<String> {
        self.active.read().clone()
    }

    pub fn set_active(&self, id: Option<String>) {
        *self.active.write() = id;
    }

    /// Persist one authoritative engine snapshot for an ordinary chat session.
    ///
    /// Takes `state` by reference so event-forwarder callers can keep the
    /// snapshot alive in an `Arc` for the terminal path without a second deep
    /// copy; the transcript clone into the durable record happens here, once
    /// per persist.
    // 生产面只有 persist_chat_engine_state_with_commit（forwarder.rs）；本
    // 无 admit 豁免的便捷形仅测试使用（round-9 审），按兄弟分类助手的口径
    // 挂测试门。
    #[cfg(test)]
    pub fn persist_chat_engine_state(
        &self,
        id: &str,
        state: &ChatEngineState,
    ) -> Result<SavedSession> {
        self.persist_chat_engine_state_with_commit(id, state, || true, |_| {})?
            .context("chat engine persistence was retired")
    }

    /// The notification runs in the same blocking transaction as the write.
    /// Aborting its async waiter cannot abandon a durable commit's marker.
    /// `admit` is checked under the mutation gate: queued writers from a
    /// retired engine cannot run after its replacement reads its baseline.
    /// Neither callback may re-enter a mutating SessionStore method.
    pub(crate) fn persist_chat_engine_state_with_commit(
        &self,
        id: &str,
        state: &ChatEngineState,
        admit: impl FnOnce() -> bool,
        committed: impl FnOnce(&SavedSession),
    ) -> Result<Option<SavedSession>> {
        let _mutation = self.scheduled_mutation.lock();
        if !admit() {
            return Ok(None);
        }
        if self.scheduled_profiles.read().contains_key(id) {
            bail!("Session '{id}' is a scheduled-run session");
        }
        validate_session_id(id)?;

        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load chat session {id} for engine persistence"))?;
        session.metadata.updated_at = Utc::now();
        session.metadata.message_count = state.messages.len();
        session.metadata.model = state.model.clone();
        session.metadata.workspace = state.workspace.clone();
        session.messages = state.messages.clone();
        session.system_prompt = persisted_system_prompt(state.system_prompt.as_ref());

        self.persist_then_reconcile_with(
            &session,
            || format!("persist chat engine state for {id}"),
            "committed engine state save",
        )?;
        committed(&session);
        Ok(Some(session))
    }

    /// Whether a durable chat record already exists for `id`. The headless
    /// runner checks this before creating a fresh session, so a recycled pid
    /// replaying the same fresh-id counter cannot silently overwrite a kept
    /// session's record.
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub(crate) fn chat_session_record_exists(&self, id: &str) -> bool {
        validate_session_id(id).is_ok()
            && chat_session_file(&self.manager, id)
                .map(|path| path.exists())
                .unwrap_or(false)
    }

    /// Three-state record probe for callers whose wrong-"absent" answer is
    /// destructive (the failed-delete backstop sweep): `Some(false)` is a
    /// CONFIRMED absence (NotFound), `Some(true)` a present record, and
    /// `None` an unreadable answer (an invalid id, an unreadable chat path,
    /// or metadata failing with anything but NotFound) the caller must
    /// treat as "keep" — fail-closed, so a future edit must not "correct"
    /// invalid ids toward `Some(false)`: that would sweep their directories
    /// (round-37 review doc fix). The plain
    /// `exists()` probe folds a permission fault or EIO into "absent", which
    /// would sweep a live session's directory under its surviving record.
    pub(crate) fn chat_session_record_present(&self, id: &str) -> Option<bool> {
        let path = validate_session_id(id)
            .ok()
            .and_then(|_| chat_session_file(&self.manager, id).ok())?;
        match std::fs::metadata(&path) {
            Ok(_) => Some(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(false),
            Err(_) => None,
        }
    }

    /// Whether the durable chat record for `id` carries any messages. The
    /// headless runner uses this to tell a zero-message stub (safe to clean
    /// up) from a ran-and-errored transcript (the only copy — keep it
    /// inspectable). An unloadable record reports `Err`: callers must treat
    /// unknown state as "keep".
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub(crate) fn chat_session_has_messages(&self, id: &str) -> Result<bool> {
        validate_session_id(id)?;
        let session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load chat session {id} for stub classification"))?;
        Ok(!session.messages.is_empty())
    }

    /// Whether the session still wears the factory title ([`NEW_CHAT_TITLE`]).
    /// A rename away from the placeholder is ownership — the adoption marker
    /// the agentic teardown decisions consult before deleting a run's own
    /// session. An unreadable record reports `Err` and is NOT proven
    /// factory-titled: callers must treat unknown state as "keep".
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub(crate) fn chat_session_factory_titled(&self, id: &str) -> Result<bool> {
        validate_session_id(id)?;
        let session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load chat session {id} for adoption classification"))?;
        Ok(session.metadata.title == NEW_CHAT_TITLE)
    }

    /// Create an empty session with a caller-provided ID, for internal runtimes that need the isolation ID determined before startup.
    ///
    /// Ordinary GUI sessions still use [`Self::create_new`]'s random ID; this does not set the active session.
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub(crate) fn create_empty_with_id(
        &self,
        id: String,
        model: String,
        model_id: Option<String>,
        workspace: PathBuf,
    ) -> Result<SavedSession> {
        // The id is caller-chosen and headless sessions persist by default,
        // so an existing record must fail loud instead of being silently
        // replaced: a recycled pid replaying the same fresh-id counter (or an
        // eval rerun against a kept session) would otherwise destroy the kept
        // transcript and inherit its pin onto the new stub.
        if self.chat_session_record_exists(&id) {
            bail!("session record {id} already exists; refusing to overwrite it");
        }
        let mut session = create_saved_session_with_id_and_mode(
            id.clone(),
            &[],
            &model,
            &workspace,
            0,
            None,
            None,
        );
        // Headless sessions persist by default and surface in the GUI history,
        // so they carry the same new-chat placeholder sentinel as GUI-created
        // sessions (an eval-internal label would leak into every UI language).
        // The stored value is the fixed zh sentinel, not a localized string:
        // localization happens at render time, where the GUI maps any of the
        // three per-language sentinels to the current UI language.
        session.metadata.title = NEW_CHAT_TITLE.to_string();
        if let Some(model_id) = model_id {
            let selection = ModelSelectionRef::local(model_id);
            self.set_session_model_ref(&id, Some(selection))?;
        }
        if let Err(error) = self.save(&session) {
            return Err(self.rollback_created_session(
                &id,
                error,
                &format!("rollback Session {id}"),
            ));
        }
        Ok(session)
    }

    pub(crate) fn persist_admitted_chat_display(
        &self,
        id: &str,
        expected_revision: &str,
        display_message: Message,
        edit_last: bool,
    ) -> Result<SavedSession> {
        let _mutation = self.scheduled_mutation.lock();
        self.persist_admitted_chat_display_locked(
            id,
            expected_revision,
            display_message,
            edit_last,
            |_| {},
        )
    }

    /// Same transaction contract as [`Self::persist_chat_engine_state_with_commit`]
    /// for the optimistic admission fallback. `committed` receives the durable
    /// state on every successful return — including the revision-mismatch
    /// no-op, which leaves the newer transcript untouched — so the caller
    /// always publishes the exact durable revision. Neither callback may
    /// re-enter a mutating SessionStore method.
    pub(crate) fn persist_admitted_chat_display_with_commit(
        &self,
        id: &str,
        expected_revision: &str,
        display_message: Message,
        edit_last: bool,
        admit: impl FnOnce() -> bool,
        committed: impl FnOnce(&SavedSession),
    ) -> Result<Option<SavedSession>> {
        let _mutation = self.scheduled_mutation.lock();
        if !admit() {
            return Ok(None);
        }
        self.persist_admitted_chat_display_locked(
            id,
            expected_revision,
            display_message,
            edit_last,
            committed,
        )
        .map(Some)
    }

    /// Body of the admitted display fallback; the caller holds
    /// `scheduled_mutation` for the whole call, including `committed`.
    fn persist_admitted_chat_display_locked(
        &self,
        id: &str,
        expected_revision: &str,
        display_message: Message,
        edit_last: bool,
        committed: impl FnOnce(&SavedSession),
    ) -> Result<SavedSession> {
        validate_session_id(id)?;
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load chat session {id} for admitted display fallback"))?;
        if transcript_revision(&session.messages)? != expected_revision {
            committed(&session);
            return Ok(session);
        }
        if edit_last {
            // Use the engine's authoritative target selection. Unsupported
            // user content is a real boundary and must not fall through to an
            // older editable prompt.
            match deepseek_tui::edit_last_turn_target(&session.messages) {
                deepseek_tui::EditLastTurnTarget::Editable(index) => {
                    session.messages.truncate(index);
                }
                deepseek_tui::EditLastTurnTarget::Unsupported => {
                    anyhow::bail!(
                        "cannot persist edit fallback: latest user content is not editable"
                    );
                }
                deepseek_tui::EditLastTurnTarget::Missing => {
                    anyhow::bail!(
                        "cannot persist edit fallback: session has no user prompt to replace"
                    );
                }
            }
        }
        session.messages.push(display_message);
        session.metadata.message_count = session.messages.len();
        session.metadata.updated_at = Utc::now();
        self.persist_then_reconcile_with(
            &session,
            || format!("persist admitted chat display for {id}"),
            "admitted display save",
        )?;
        committed(&session);
        Ok(session)
    }
}

/// True when `error` carries an `io::Error` of kind `NotFound` anywhere in its
/// chain — the "record is not on disk" case. Any other failure kind must be
/// treated as "unknown" rather than "absent", so transient IO errors are never
/// conflated with a missing record.
pub(crate) fn is_not_found_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == ErrorKind::NotFound)
    })
}

/// The ownership refusals shared by `create_aux_session` and
/// `get_or_create_aux_session`: an auxiliary conversation must not own another
/// aux (an aux session is itself a Chat kind, so the command layer's
/// `ensure_chat_session` cannot catch it), a scheduled session is deleted
/// through its automation rather than gaining an aux, and a headless
/// `agentic_` run is nobody's interactive parent — an aux side-chat pinned to
/// one used to fail later at spawn time (the scoped reader refusing the
/// isolated parent) instead of here at creation.
fn ensure_parent_can_own_aux(parent_id: &str) -> Result<()> {
    if super::validators::is_aux_session_id(parent_id) {
        bail!("Auxiliary session '{parent_id}' cannot own an aux session");
    }
    if super::validators::is_sched_session_id(parent_id) {
        bail!("Scheduled-run session '{parent_id}' cannot own an aux session");
    }
    if parent_id
        .to_ascii_lowercase()
        .starts_with(HEADLESS_SESSION_PREFIX)
    {
        bail!("Headless session '{parent_id}' cannot own an aux session");
    }
    Ok(())
}

/// True when `error` carries an `io::Error` of kind `InvalidData` anywhere in
/// its chain — the "record is permanently unreadable" case (truncated body, a
/// newer `schema_version` than this build supports, malformed receipts).
/// Tests use it to prove a fixture really produces the permanent-corruption
/// class (as opposed to a transient fault, which the same paths treat very
/// differently).
#[cfg(test)]
pub(super) fn is_invalid_data_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|e| e.kind() == ErrorKind::InvalidData)
    })
}

#[cfg(test)]
mod retention_cap_pins {
    use super::*;

    /// The retention sweep seeds and asserts are cap-relative (they read the
    /// constants), so the headline 50→500 raise shipped without anything
    /// holding the VALUE: a silent 500→5 drift would keep the whole suite
    /// green while evicting sessions at 1% of the audited budget (r6
    /// review). Pin the shipped values literally, like the rewind 10s pin.
    #[test]
    fn audited_session_retention_caps_match_the_register() {
        assert_eq!(MAX_SESSIONS_PER_KIND, 500);
        assert_eq!(MAX_HEADLESS_SESSIONS, 500);
    }
}
