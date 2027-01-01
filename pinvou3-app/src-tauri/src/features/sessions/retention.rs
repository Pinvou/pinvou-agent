//! Retention policy and scheduled-profile reconciliation for the session store.
//!
//! The retention surface owns three responsibilities that must stay together:
//!
//! 1. The Wave 1 persist-then-reconcile helpers
//!    ([`SessionStore::persist_then_reconcile`] /
//!    [`SessionStore::persist_then_reconcile_with`] /
//!    [`SessionStore::reconcile_retention`]) that collapse the shared
//!    "atomic save followed by best-effort retention cleanup" tail previously
//!    inlined by 13 public methods.
//! 2. [`SessionStore::enforce_session_retention_locked`], which keeps ordinary
//!    and scheduled histories in one directory without letting one class
//!    consume the other's retention budget.
//! 3. The scheduled-profile registry load / save / reconcile machinery that
//!    retention depends on, plus the runtime-sidecar purges.

use std::io::ErrorKind;
#[cfg(feature = "benchmark-hooks")]
use std::sync::Arc;
#[cfg(test)]
use std::{collections::HashMap, sync::LazyLock};

use anyhow::{Context, Result};
#[cfg(feature = "benchmark-hooks")]
use parking_lot::Mutex;

use super::SessionStore;
use super::scheduled::{SCHEDULED_PROFILE_SCHEMA_VERSION, ScheduledProfileRegistry};
use super::scheduled::{ScheduledEngineState, ScheduledRunProfile, ScheduledTokenAccounting};
use super::store::{HEADLESS_SESSION_PREFIX, MAX_HEADLESS_SESSIONS, MAX_SESSIONS_PER_KIND};
use super::validators::validate_session_id;
use super::validators::{
    chat_session_file, scheduled_session_file, validate_scheduled_session_id,
    validate_scheduled_task_id, validate_scheduled_workspace_path,
};
use super::validators::{generate_session_id, persisted_system_prompt};
use anyhow::bail;
use chrono::Utc;
use deepseek_tui::artifacts::{ArtifactKind, ArtifactRecord};
use deepseek_tui::session_manager::create_saved_session_with_id_and_mode;
use deepseek_tui::session_manager::{SavedSession, SessionMetadata};
use std::path::PathBuf;

/// Minimum interval between two retention sweeps started from the SAVE path
/// (`persist_then_reconcile*` over a record that already existed).
///
/// Every persist invalidates the list cache, so the sweep that follows it is a
/// guaranteed cache miss: a full `list_sessions()` directory scan plus the
/// orphan pass's `read_dir`, all under the store write lock, on every message.
/// That cost is linear in the retained session count, and PR #847 raised the
/// caps 10x (50 -> 500 per bucket) without re-bounding the sweep, so each
/// transcript persist now pays roughly 10x the I/O it used to.
///
/// A persist that UPDATES a record cannot change the session population the
/// budgets count, so the sweep it triggers is amortization work rather than
/// correctness work: throttling it changes only how OFTEN the sweep runs, never
/// which session it evicts. Persists that ADD a record (create / fork / import
/// / scheduled create), the boot sweep, and every explicit
/// [`SessionStore::reconcile_retention`] call stay unthrottled, so the state
/// "more sessions on disk than the caps allow" can still only be entered
/// through a path that sweeps immediately. Same shape as the fork-side
/// save-path janitor throttle (see `docs/fork-modifications.md`).
///
/// The window is measured in awake time: `Instant` excludes system suspend on
/// macOS/Linux, so a suspended machine stretches the wall-clock gap before
/// the next update-persist sweep. The direction is conservative — only
/// population-neutral persists are delayed, and every add-record persist,
/// the boot sweep, and every explicit reconcile stay immediate.
pub(crate) const RETENTION_SWEEP_MIN_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(60);

/// Outcome of one [`SessionStore::enforce_session_retention_locked`] pass.
/// `SkippedAdmission` means the destructive deletion pass was skipped because
/// the non-blocking rewind admission flock was held (peer or self under an
/// in-flight rewind); scheduled-profile reconciliation still ran, and the
/// save-path throttle caller restores its stamp so a later persist retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RetentionSweepOutcome {
    Ran,
    SkippedAdmission,
}

/// Absolute lifetime total from the spawn-time durable base plus the
/// engine-cumulative usage accumulated since that spawn. The single encoding
/// shared by `persist_scheduled_engine_state` and
/// `persist_scheduled_token_total`; the result replaces the stored value.
fn scheduled_lifetime_total(base_total_tokens: u64, engine_total_tokens: u64) -> u64 {
    base_total_tokens.saturating_add(engine_total_tokens)
}

#[cfg(test)]
pub(super) static SCHEDULED_RUNTIME_DELETE_FAULTS: LazyLock<
    parking_lot::Mutex<HashMap<String, ErrorKind>>,
> = LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

/// Eviction record the store hands the headless retention observer: the
/// newest window of evicted session ids plus the total eviction count. The
/// ids are windowed because a long-lived process that never arms an observer
/// must not grow the record without bound; the total is what the runner's
/// warning reports, so trimming the window never under-reports real data
/// loss.
#[cfg(feature = "benchmark-hooks")]
#[derive(Default)]
pub(crate) struct RetentionEvictionRecord {
    pub(crate) ids: Vec<String>,
    pub(crate) total: usize,
}

#[cfg(feature = "benchmark-hooks")]
impl RetentionEvictionRecord {
    /// Record one sweep's deletions.
    fn record(&mut self, evicted: &[String]) {
        self.total += evicted.len();
        self.extend_ids(evicted.iter().cloned());
    }

    /// Merge a buffered record into an installed one (flush-on-arm). The
    /// totals add — merging must not lose evictions the buffer trimmed away.
    /// The ids append after the target's: the only production target is the
    /// freshly created arm record, so the surviving window stays in eviction
    /// order; a merge into a record that already holds newer evictions would
    /// keep the appended (older) ids at the window's tail instead — the
    /// total, which is all the warning reads, is unaffected.
    fn merge(&mut self, other: RetentionEvictionRecord) {
        self.total += other.total;
        self.extend_ids(other.ids.into_iter());
    }

    fn extend_ids(&mut self, add: impl Iterator<Item = String>) {
        const RETENTION_EVICTION_IDS_WINDOW: usize = 256;
        self.ids.extend(add);
        let overflow = self.ids.len().saturating_sub(RETENTION_EVICTION_IDS_WINDOW);
        self.ids.drain(0..overflow);
    }
}

#[cfg(all(test, feature = "benchmark-hooks"))]
mod eviction_record_tests {
    use super::RetentionEvictionRecord;

    /// The id window is a hard 256 newest-kept bound, but the total survives
    /// every trim: the runner's warning reports `total`, so a trimmed record
    /// must still carry the full data loss — through incremental `record`
    /// calls, a single bulk sweep, and a `merge` of a buffer that had already
    /// trimmed its own ids.
    #[test]
    fn ids_window_at_256_while_the_total_survives_every_trim() {
        let mut incremental = RetentionEvictionRecord::default();
        for index in 0..300 {
            incremental.record(&[format!("id_{index:04}")]);
        }
        assert_eq!(incremental.total, 300);
        assert_eq!(incremental.ids.len(), 256);
        assert_eq!(
            incremental.ids.first().unwrap(),
            "id_0044",
            "oldest trimmed"
        );
        assert_eq!(incremental.ids.last().unwrap(), "id_0299", "newest kept");

        let mut bulk = RetentionEvictionRecord::default();
        bulk.record(
            &(0..300)
                .map(|index| format!("bulk_{index:04}"))
                .collect::<Vec<_>>(),
        );
        assert_eq!(bulk.total, 300);
        assert_eq!(bulk.ids.len(), 256);
        assert_eq!(bulk.ids.first().unwrap(), "bulk_0044");

        let mut merged = RetentionEvictionRecord::default();
        merged.merge(incremental);
        assert_eq!(merged.total, 300, "merge must carry the trimmed-away count");
        assert_eq!(merged.ids.len(), 256);
        assert_eq!(merged.ids.last().unwrap(), "id_0299");
    }
}

/// Shared fabrication for tool-output artifact records appended by the
/// transcript writers in [`super::store`] and this module: same
/// `p3art_<session>_<index>` / `p3_<index>` id scheme, same `"write_file"`
/// tool name, byte size probed best-effort from disk.
pub(super) fn fabricated_tool_output_record(
    id: &str,
    index: usize,
    path: PathBuf,
) -> ArtifactRecord {
    let byte_size = std::fs::metadata(&path)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    ArtifactRecord {
        id: format!("p3art_{id}_{index}"),
        kind: ArtifactKind::ToolOutput,
        session_id: id.to_string(),
        tool_call_id: format!("p3_{index}"),
        tool_name: "write_file".to_string(),
        created_at: Utc::now(),
        byte_size,
        preview: String::new(),
        storage_path: path,
    }
}

impl SessionStore {
    /// The durable record path for `id` (`<sessions_dir>/<id>.json`). Shared by
    /// [`Self::save_session_atomic`] and the save-path sweep gate below, so the
    /// gate's "did this persist add a record" probe and the write itself can
    /// never disagree about which file the persist touched.
    fn session_record_path(&self, id: &str) -> PathBuf {
        self.manager.sessions_dir().join(format!("{id}.json"))
    }

    pub(crate) fn save_session_atomic(&self, session: &SavedSession) -> Result<PathBuf> {
        validate_session_id(&session.metadata.id)?;
        let path = self.session_record_path(&session.metadata.id);
        let payload = serde_json::to_vec_pretty(session).context("serialize saved session")?;
        crate::platform::filesystem::atomic_write_private(&path, &payload)
            // Boundary fold at the formation point (R2 SHOULD-2): this reason
            // rides fork/create_new/import/aux command wrappers straight into
            // toasts, so every caller's failure leaves with the storage
            // prefix (OS user name) folded, exactly like the import
            // boundary's fail closures.
            .with_context(|| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "write session {}",
                    path.display()
                ))
            })?;
        // Once the session JSON hits disk the list snapshot is stale (title /
        // updated_at / new session may all have changed)
        self.invalidate_list_cache();
        Ok(path)
    }

    /// Install the headless retention-eviction observer (see the field docs
    /// and `record_retention_evictions`); returns the previously installed
    /// one. The headless runner is single-flight per store, so a `Some`
    /// previous value means the caller armed twice without disarming.
    #[cfg(feature = "benchmark-hooks")]
    pub(crate) fn set_retention_eviction_observer(
        &self,
        observer: Option<Arc<Mutex<RetentionEvictionRecord>>>,
    ) -> Option<Arc<Mutex<RetentionEvictionRecord>>> {
        let previous = std::mem::replace(&mut *self.retention_eviction_observer.lock(), observer);
        // Flush evictions recorded before the observer existed: the headless
        // host boots its store (and runs the boot-time retention sweep)
        // before `run_agentic_task` arms the observer, so without this the
        // boot sweep's deletions would be silently dropped and the run's
        // warning would under-report real data loss. A disarm request
        // (None) installs nothing and keeps the buffer for the next arm.
        // The slot is cloned out before the buffer is locked, so the merge
        // runs outside the slot's critical section and no future code path
        // holding a contents/pending guard can invert the lock order.
        let installed = self.retention_eviction_observer.lock().clone();
        if let Some(installed) = installed {
            let pending = std::mem::take(&mut *self.pending_retention_evictions.lock());
            installed.lock().merge(pending);
        }
        previous
    }

    /// Disarm and hand back the installed observer, if any.
    #[cfg(feature = "benchmark-hooks")]
    pub(crate) fn take_retention_eviction_observer(
        &self,
    ) -> Option<Arc<Mutex<RetentionEvictionRecord>>> {
        self.retention_eviction_observer.lock().take()
    }

    /// Forward the headless-budget sessions this sweep actually deleted to
    /// the installed headless observer, so the runner's warning keys on the
    /// eviction event itself rather than on the turn's final outcome (a run
    /// that fails after its prepare-time save must still surface the
    /// eviction, and a run that failed before saving must stay silent). Only
    /// headless-budget deletions are forwarded: the observer exists to warn
    /// the headless operator about headless retention pressure, and a
    /// chat-budget eviction by the same sweep is the chat budget's own
    /// enforcement (it can only fire when the chat bucket was already over
    /// its cap — e.g. a caller-provided session id without the
    /// [`HEADLESS_SESSION_PREFIX`] counting against it). No observer
    /// installed (every GUI process) buffers the headless ids for a later
    /// arming instead (bounded; the GUI never arms, so it stays scratch).
    ///
    /// The slot read and the buffer write are not one atomic step: a sweep
    /// interleaved with an arm can strand its batch in the buffer until the
    /// next arm — delayed, never lost or doubled. The runner is single-flight
    /// per store and the boot sweep precedes the first arm, so production
    /// never interleaves them.
    #[cfg(feature = "benchmark-hooks")]
    fn record_retention_evictions(&self, evicted: &[String]) {
        let headless: Vec<String> = evicted
            .iter()
            .filter(|id| id.starts_with(HEADLESS_SESSION_PREFIX))
            .cloned()
            .collect();
        if headless.is_empty() {
            return;
        }
        if let Some(observer) = self.retention_eviction_observer.lock().clone() {
            observer.lock().record(&headless);
        } else {
            // No observer yet (the GUI never installs one; the headless run
            // arms it only after the store booted): buffer the headless ids
            // so the boot-time sweep's deletions surface once the runner
            // arms (set_retention_eviction_observer flushes this buffer
            // into the fresh observer). The record windows its ids but
            // keeps the total, so even a buffer that outlives the process
            // still reports the true count on flush.
            self.pending_retention_evictions.lock().record(&headless);
        }
    }

    /// Round-17 MAJOR 1 (#657), round-18 MAJOR 1 parity fix: whether the
    /// plain-chat budget is already at cap — the gate a tool-driven creator
    /// consults BEFORE `create_new`, so an unattended loop can never push
    /// the count past the cap and evict a pre-existing conversation (with
    /// its workspace and checkpoints) as a side effect of a save. This is
    /// the headless carve-out's own lesson (`MAX_HEADLESS_SESSIONS`): a
    /// model-paced batch must not be a destructive operation on GUI data.
    /// The count mirrors the sweep's enumeration EXACTLY — the sweep skips
    /// pinned sessions BEFORE counting (they occupy neither the cap nor
    /// eviction), so the gate excludes them too: allowed ⇒ unpinned ≤ cap-1
    /// ⇒ the create lands ≤ cap ⇒ the sweep's `*count > cap` never fires.
    /// A listing failure is fail-closed (cannot count ⇒ refuse). Unknown
    /// pin state takes the CONSERVATIVE arm here: the fallback counts pinned
    /// sessions in (they are not exempted when the pin state is unknown), so
    /// the gate can over-refuse — never under-refuse. (The sweep itself
    /// evicts nothing on unknown pin state, so this over-refusal is the only
    /// cost; an `is_some_and`-style "allow when unknown" would be the wrong
    /// fix for a future reader.)
    pub(crate) fn plain_chat_budget_full(&self) -> Result<bool> {
        // Unknown keep-forever / archive state: the sweep's own fail-safe
        // direction is no evictions at all, so the create cannot be the
        // evictor. Archived sessions mirror the sweep's exemption exactly
        // (PR #1025 review P1): they count against neither the cap nor
        // eviction, so the gate must exclude them the same way.
        let pinned = self.durable_pinned_sessions().unwrap_or_default();
        let hidden = self.durable_hidden_sessions().unwrap_or_default();
        let plain = self
            .list_sessions_cached()
            .map(|sessions| {
                sessions
                    .iter()
                    .filter(|metadata| {
                        !pinned.contains(&metadata.id)
                            && !hidden.contains(&metadata.id)
                            && !super::validators::is_sched_session_id(&metadata.id)
                            && !super::validators::is_aux_session_id(&metadata.id)
                            && !metadata.id.starts_with(HEADLESS_SESSION_PREFIX)
                    })
                    .count()
            })
            .context("list sessions for the chat-budget gate")?;
        Ok(plain >= MAX_SESSIONS_PER_KIND)
    }

    /// Round-34 P2-6 (PR #1025 review): whether un-archiving `id` is safe
    /// against the retention cap. The restored record re-enters the counted
    /// population carrying its archived-era activity age — restoring is not a
    /// transcript write, so nothing refreshes its `updated_at` — and the next
    /// store-open boot sweep (every CLI command opens one) or the next desktop
    /// reconciliation resolves capacity on the OLDEST effectively-ranked
    /// records of the record's own category.
    ///
    /// PR #1025 review 6585027595 P1-1: the gate must use the sweep's CATEGORY
    /// budgets and refuse when the restore cannot be promised safe. Three
    /// pre-fix holes shared one admission shape — comparing the restored
    /// record's MAIN timestamp against the oldest counted record:
    /// - the sweep ranks candidates by the NEWER of the main record and its
    ///   auxiliary pair, so a record "younger than the oldest" by main
    ///   timestamp could still rank LAST in the effective ordering and be
    ///   evicted (the CLI restore even reconciles immediately and returns
    ///   success with `retention_evicted`);
    /// - the counted population ignored the headless budget entirely, so an
    ///   `agentic_` record was admitted against an empty chat budget while
    ///   its own budget was full;
    /// - the "not the oldest" exception cannot be honored statelessly across
    ///   TWO restores: each at-cap restore drifts the population over the cap
    ///   without refreshing any age, so the second restore's sweep victim is
    ///   the FIRST restored chat.
    /// Within the category cap no eviction can occur at all, so the restore
    /// is safe; over the cap the gate declines and the caller keeps the
    /// archive (the durable protection) while the user resolves the capacity
    /// explicitly. Unsafe or undecidable → callers must decline.
    ///
    /// Caller contract: `id` is still hidden (the gate runs BEFORE
    /// `set_hidden(id, false)`), so `id` itself is not part of the counted
    /// population below.
    pub fn restore_from_archive_is_safe(&self, id: &str) -> Result<bool> {
        let (pinned, hidden) = match (
            self.durable_pinned_sessions(),
            self.durable_hidden_sessions(),
        ) {
            (Some(pinned), Some(hidden)) => (pinned, hidden),
            // Unknown exemption sets: the sweep itself refuses to evict, but
            // the RESTORE decision must fail closed too — declining keeps the
            // archive, which is never the destructive direction.
            _ => return Ok(false),
        };
        // A pinned record keeps its exemption through the restore (archiving
        // clears the pin, and a restored half-landed archive stays pinned):
        // the sweep skips it before any budget, so the restore is safe
        // whatever the counted population looks like.
        if pinned.contains(id) {
            return Ok(true);
        }
        let sessions = self
            .list_sessions_cached()
            .context("list sessions for the restore-capacity gate")?;
        let Some(_restored) = sessions.iter().find(|metadata| metadata.id == id) else {
            // Listing blind spot (round-33 MAJOR-7): a record the cache cannot
            // see must not be waved through.
            return Ok(false);
        };
        // Scheduled and auxiliary records are excluded from the sweep's
        // candidates entirely — they consume no budget, so restoring one can
        // never cause an eviction.
        if super::validators::is_sched_session_id(id) || super::validators::is_aux_session_id(id) {
            return Ok(true);
        }
        // The record's own category decides its fate (the sweep's budget
        // split): an `agentic_` record competes for the headless quota, any
        // other record for the chat budget.
        let restored_is_headless = id.starts_with(HEADLESS_SESSION_PREFIX);
        let mut chat_count = 0usize;
        let mut headless_count = 0usize;
        for metadata in sessions.iter() {
            // The restored record is still hidden here and not yet part of
            // the counted population.
            if metadata.id == id {
                continue;
            }
            // Same population the sweep counts (mirrors
            // `plain_chat_budget_full`): pins and archives are exempt, and
            // scheduled/aux records live outside both budgets.
            if pinned.contains(&metadata.id)
                || hidden.contains(&metadata.id)
                || super::validators::is_sched_session_id(&metadata.id)
                || super::validators::is_aux_session_id(&metadata.id)
            {
                continue;
            }
            if metadata.id.starts_with(HEADLESS_SESSION_PREFIX) {
                headless_count += 1;
            } else {
                chat_count += 1;
            }
        }
        let (counted, cap) = if restored_is_headless {
            (headless_count, MAX_HEADLESS_SESSIONS)
        } else {
            (chat_count, MAX_SESSIONS_PER_KIND)
        };
        // Strict budget check: within the cap the sweep evicts nothing, so
        // the restored record can never become a victim — now or after any
        // number of later restores. Over the cap the gate declines instead of
        // trying to prove some OTHER record is the sweep's victim: the
        // effective ranking (aux-pair freshness, quota split, and the drift a
        // second restore introduces) is not decidable from a main-timestamp
        // comparison, and the conservative arm keeps the archive.
        Ok(counted + 1 <= cap)
    }

    /// Returns the sweep outcome, the ids the destructive pass committed (in
    /// eviction order), and the first reconciliation error — the ids are
    /// published INDEPENDENTLY of the error (PR #1025 review P2): a sweep that
    /// evicts B and then hits a cleanup fault must still let the caller
    /// notify B's open view, and `Err` variants cannot carry payloads. Callers
    /// that own a user-visible surface must relay every committed removal (not
    /// just their own mutated id) to their consumers; see
    /// [`Self::reconcile_retention`].
    pub(crate) fn enforce_session_retention_locked(
        &self,
    ) -> (RetentionSweepOutcome, Vec<String>, Option<anyhow::Error>) {
        let sessions = match self.list_sessions_cached() {
            Ok(sessions) => sessions.as_ref().clone(),
            Err(error) => {
                return (
                    RetentionSweepOutcome::Ran,
                    Vec::new(),
                    Some(anyhow::Error::new(error).context("list sessions for retention")),
                );
            }
        };
        let (mut pinned, mut hidden) = {
            // Keep-forever fail-safe (#504): consulted before anything destructive
            // below — the orphan-aux reclaim included, which is a destructive
            // delete in its own right. Unknown pin state ⇒ no evictions at all.
            let Some(pinned) = self.durable_pinned_sessions() else {
                // stderr, not `log::warn!`: the sweep's operator is the headless
                // CLI process, which installs no logger — a log-framework line
                // would never reach it, defeating the fail-safe's own notice.
                eprintln!(
                    "[sessions] retention sweep skipped: the keep-forever set is unknown \
                     (the pin file is unusable, or absent after an earlier fault such as a \
                     quarantine), so evicting could delete pinned sessions"
                );
                return (RetentionSweepOutcome::Ran, Vec::new(), None);
            };
            // Archive-keeps fail-safe (PR #1025 review P1): the archive surfaces
            // promise the conversation stays restorable, so an archived session
            // must be exempt from eviction exactly like a pinned one. Unknown
            // hidden state ⇒ no evictions at all (the same fail-closed arm:
            // evicting on an unknown exemption set could delete an archive the
            // user was promised is restorable).
            let Some(hidden) = self.durable_hidden_sessions() else {
                eprintln!(
                    "[sessions] retention sweep skipped: the archived (hidden) set is unknown \
                     (the hidden file is unusable, or absent after an earlier fault such as a \
                     quarantine), so evicting could delete archived sessions"
                );
                return (RetentionSweepOutcome::Ran, Vec::new(), None);
            };
            (pinned, hidden)
        };
        // Rewind admission exclusion for destructive deletions: deleting a
        // session removes its checkpoint shadow repo and unlinks the held
        // per-ledger `index.json.lock`. Never BLOCK on this flock here — this
        // sweep also runs inside `persist_then_reconcile` while rewind itself
        // holds admission (a blocking acquire would self-timeout). Contention
        // (a peer holds admission, or this process already holds it under an
        // in-flight rewind) skips ONLY the deletion pass; scheduled-profile
        // reconciliation still runs and the caller can retry deletions on a
        // later sweep. A lock-open/lock error is distinct from contention: it
        // still skips deletions (fail-safe) and reconciles profiles, but is
        // returned as an error instead of being silently folded into "ok".
        let (rewind_admission_guard, admission_error) =
            match super::rewind::try_lock_rewound_turns_file_tri_state() {
                super::rewind::TryLockRewind::Acquired(guard) => (Some(guard), None),
                super::rewind::TryLockRewind::Contended => (None, None),
                super::rewind::TryLockRewind::Error(error) => {
                    eprintln!(
                        "[sessions] retention deletions skipped: rewind admission lock is unusable: {error:#}"
                    );
                    (
                        None,
                        Some(anyhow::Error::new(error).context(
                            "acquire rewind admission lock for retention; deletions skipped",
                        )),
                    )
                }
            };
        let admission_skipped = rewind_admission_guard.is_none();
        let (deleted_ids, delete_error) = match rewind_admission_guard {
            Some(rewind_admission_guard) => self.delete_retention_victims_locked(
                &sessions,
                &mut pinned,
                &mut hidden,
                rewind_admission_guard,
            ),
            None => (Vec::new(), None),
        };
        if !deleted_ids.is_empty() {
            // Sessions deleted by the retention policy stale the list snapshot;
            // partial failures (JSON already removed, Err bubbling early)
            // stale it just the same — we must not honor only the Ok branch,
            // otherwise a ghost entry lingers until the next arbitrary write.
            self.invalidate_list_cache();
        }
        #[cfg(feature = "benchmark-hooks")]
        self.record_retention_evictions(&deleted_ids);
        self.purge_session_side_maps(&deleted_ids);
        let reconcile_error = self.reconcile_scheduled_profiles_locked().err();
        let outcome = if admission_skipped {
            RetentionSweepOutcome::SkippedAdmission
        } else {
            RetentionSweepOutcome::Ran
        };
        let mut errors = [delete_error, reconcile_error, admission_error]
            .into_iter()
            .flatten();
        let error = match (errors.next(), errors.next()) {
            (None, _) => None,
            (Some(single), None) => Some(single),
            (Some(first), Some(second)) => {
                let mut message = format!(
                    "{first:#}; scheduled profile reconciliation / admission also failed: {second:#}"
                );
                for rest in errors {
                    message.push_str(&format!("; {rest:#}"));
                }
                Some(anyhow::anyhow!(message))
            }
        };
        (outcome, deleted_ids, error)
    }

    /// Destructive half of [`Self::enforce_session_retention_locked`], run only
    /// while the caller holds the rewind admission guard. Returns the deleted
    /// ids and the first delete error. The guard is dropped when this helper
    /// returns, so the caller's side-map purges never self-contend on it.
    fn delete_retention_victims_locked(
        &self,
        sessions: &[SessionMetadata],
        pinned: &mut std::collections::HashSet<String>,
        hidden: &mut std::collections::HashSet<String>,
        rewind_admission_guard: std::fs::File,
    ) -> (Vec<String>, Option<anyhow::Error>) {
        // Aux records ride the same snapshot for the pair-liveness ordering
        // below — the one derived-id (round-30 B8) consumer that needs
        // `updated_at`; the orphan reclaim reads the raw directory instead
        // (see below), and the eviction cascade probes each record directly.
        let aux_freshness: std::collections::HashMap<&str, chrono::DateTime<chrono::Utc>> =
            sessions
                .iter()
                .filter(|metadata| super::validators::is_aux_session_id(&metadata.id))
                .map(|metadata| (metadata.id.as_str(), metadata.updated_at))
                .collect();
        let mut deleted_ids = Vec::new();
        let mut delete_error = None;
        // Orphan reclaim ("aux records die with their main", the derived-id
        // half): an aux record whose main record is genuinely gone can only
        // arise from an out-of-band main deletion, an interrupted cascade —
        // the aux-first eviction commits the aux delete and aborts the main
        // on a post-record fault, and the delete path's cascade has the same
        // window (see the eviction leg below) — or a benign ensure-vs-delete
        // race. No in-band path orphans an aux on its happy path, but
        // "all-or-nothing" only holds before the aux record commits.
        // Reclaim it here; the boot sweep is what collects it after a crash.
        // Identity comes from the FILENAME, never from parsing the record
        // (round-31 M3): the metadata listing silently drops any record it
        // cannot read (truncated, momentarily unopenable), so an orphan pass
        // driven off that listing would leave exactly those records
        // unreclaimable — invisible to every list, exempt from the budget,
        // still holding the user's side-chat text. NotFound-only: a
        // transient stat fault on the main record counts as "unknown", and
        // unknown is never "absent" in a destructive path.
        let aux_record_ids: Vec<String> = (match std::fs::read_dir(self.manager.sessions_dir())
            .context("scan session records for orphan aux reclaim")
        {
            Ok(entries) => entries,
            Err(error) => return (Vec::new(), Some(error)),
        })
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let name = entry.file_name();
            let id = name.to_str()?.strip_suffix(".json")?;
            // Only the exact lowercase prefix a derived id carries is
            // classified; a case-variant alias file is not a record this
            // pass can classify, so it is left alone.
            id.starts_with("aux-").then(|| id.to_string())
        })
        .collect();
        for aux_id in aux_record_ids {
            // `get(4..)` instead of slicing: ids reach here from filenames,
            // and a multibyte char at the boundary must not panic (the
            // is_aux_session_id boundary argument).
            let Some(main_id) = aux_id.get(4..) else {
                continue;
            };
            if !self.durable_session_record_is_absent(main_id) {
                continue;
            }
            let (committed, result) = self.delete_session_record(&aux_id);
            if committed {
                // Push even when the result is an error: a partial commit
                // (record gone, workspace cleanup failed) must still purge the
                // record's side maps and invalidate the list snapshot.
                deleted_ids.push(aux_id.clone());
            }
            if let Err(error) = result {
                // NotFound: the record was already gone (benign). InvalidInput:
                // a charset-invalid id the validated delete API can never
                // address — the file stays quarantined on disk, invisible to
                // every store entry point. That must not fail the sweep, and
                // the upstream message embeds the raw id, so it must not enter
                // the boot-log-reachable chain either (round-20 minor-8).
                if error.kind() != ErrorKind::NotFound
                    && error.kind() != ErrorKind::InvalidInput
                    && delete_error.is_none()
                {
                    // No raw ids in log-reachable chains (the cleartext-logging
                    // stance): this context ends up in the boot eprintln
                    // through `{error:#}`, so the step identifies the failure
                    // and the id stays out.
                    delete_error = Some(
                        anyhow::anyhow!(error).context("delete the orphan aux session record"),
                    );
                }
            }
        }
        // Liveness protection (round-26 MAJOR-1): an aux turn refreshes only
        // the aux record's `updated_at` — the main record is never touched by
        // aux activity, so ordering victims by the main record alone would let
        // a user's own aux send evict the very main session whose side chat is
        // in active use (the aux turn's save triggers this sweep). Order
        // eviction candidates by max(main.updated_at, aux.updated_at): activity
        // on either half of the pair keeps the pair alive, restoring the
        // pre-aux invariant "in use ⇒ not evicted".
        // Stable sort: pairs without aux activity keep the snapshot's
        // main-`updated_at` descending order, so behavior is unchanged where
        // no aux session exists. The ordering key is PRECOMPUTED once per
        // candidate (round-34 MAJOR-1): `sort_by_key` re-evaluates the key
        // for both arguments of every comparison, so the blind-spot stat
        // below — one per freshness-map miss — would otherwise cost up to
        // two `fs::metadata` syscalls per comparison (O(n log n) stats per
        // sweep, under the store write lock, on every transcript persist).
        let mut candidates: Vec<(&SessionMetadata, chrono::DateTime<chrono::Utc>)> = sessions
            .iter()
            // Scheduled sessions own additional records outside sessions/.
            // Generic chat cleanup must not delete only the transcript and
            // strand the other half of their history.
            // The lifecycle of an auxiliary conversation (aux-) is owned by the
            // main session's cascade/discard (same precedent as sched-): it is
            // never an eviction candidate and does not consume the retention
            // budget of visible sessions.
            .filter(|metadata| {
                !super::validators::is_sched_session_id(&metadata.id)
                    && !super::validators::is_aux_session_id(&metadata.id)
            })
            .map(|metadata| {
                let aux_id = Self::aux_session_id_for(&metadata.id);
                let aux_at = match aux_freshness.get(aux_id.as_str()).copied() {
                    Some(aux_at) => Some(aux_at),
                    // Listing blind spot (round-33 MAJOR-7): the snapshot
                    // silently drops a record it cannot read, so an in-use
                    // pair whose aux momentarily fails to parse would sort
                    // by the stale main `updated_at` alone, drift past the
                    // line, and the fail-closed delete-side probe — which
                    // does NOT trust the listing — would cascade-evict the
                    // live pair. A freshness-map miss stats the record
                    // directly: a real mtime feeds the same max(), so an
                    // alive-but-unparseable record still protects its pair.
                    // A stat that cannot read the record at all (NotFound
                    // or any other fault) degrades this ordering leg to the
                    // main timestamp alone — the round-31 M3 contract (an
                    // unreadable stale aux is still reclaimable by the
                    // cascade) lives on the delete-side probe, which stays
                    // the fail-closed authority.
                    None => match std::fs::metadata(
                        self.manager.sessions_dir().join(format!("{aux_id}.json")),
                    ) {
                        Ok(stat) => stat.modified().ok().map(chrono::DateTime::from),
                        Err(_) => None,
                    },
                };
                let key = match aux_at {
                    Some(aux_at) => std::cmp::max(metadata.updated_at, aux_at),
                    None => metadata.updated_at,
                };
                (metadata, key)
            })
            .collect();
        candidates.sort_by_key(|(_, key)| std::cmp::Reverse(*key));
        let mut chat_count = 0usize;
        let mut headless_count = 0usize;
        for (metadata, _) in candidates {
            // Pinned sessions are the user's explicit "keep forever" mark: they
            // count against neither the cap nor eviction. The initial set came
            // from the durable pin file (fail-closed above); a pinned session
            // is skipped before it can consume any budget slot.
            if pinned.contains(&metadata.id) {
                continue;
            }
            // Archived sessions carry the same keep promise (PR #1025 review
            // P1): every archive surface — the confirm dialog, the success
            // toast's View action, all three locales — promises the
            // conversation "stays saved and can be restored", and the archived
            // list's only removal is its own explicit destructive-confirm
            // delete. Retention must therefore exempt them from both the cap
            // and eviction, exactly like pins; otherwise archiving an
            // over-cap conversation silently destroys the record the
            // confirmation just promised to keep (including bulk archive,
            // where the evictions happen behind a generic success toast).
            // Skipped before counting, same slot-shape as the pin carve-out.
            if hidden.contains(&metadata.id) {
                continue;
            }
            // Headless `agent run` sessions get their own budget instead of
            // competing for the GUI chat budget.
            //
            // Sharing it made every default-keep headless run permanently
            // consume one of the user's session-retention slots and evict their oldest
            // conversation — transcript, workspace, artifacts and checkpoints
            // — with the only notice going to the headless process's stderr,
            // which the desktop user never sees. Fifty runs erased the whole
            // history. Separate budgets keep the feature's promise (the runs
            // persist and are visible) without making a CLI invocation a
            // destructive operation on GUI data. Same shape as the `sched-`
            // carve-out above: an id prefix that identifies a non-chat origin.
            let (count, cap) = if metadata.id.starts_with(HEADLESS_SESSION_PREFIX) {
                (&mut headless_count, MAX_HEADLESS_SESSIONS)
            } else {
                (&mut chat_count, MAX_SESSIONS_PER_KIND)
            };
            *count += 1;
            if *count > cap {
                // Re-consult the durable pin file immediately before each
                // delete: a pin landing mid-sweep (the GUI user pinning the
                // oldest session while a headless batch sweeps) must protect
                // it — the snapshot taken at sweep start predates it. The
                // read is a tiny JSON file against an fsync'd record delete.
                // Every successful read is unioned into the exemption set, so
                // the set only grows over the sweep's life: when a later
                // re-read fails (file broken or quarantined away), the
                // fallback — the boot map, when the boot load succeeded — is
                // staler than what earlier re-reads already saw, and evicting
                // a session a re-read protected would be the exact loss this
                // fail-safe exists to prevent. Over-protecting a pin the GUI
                // removed mid-sweep costs one sweep of delay, not data.
                // Residual window: a pin that lands AFTER this re-read but
                // before the delete below is not seen by either (no
                // cross-process lock exists); that pin is then swept along
                // with its session — inherent to the lock-free design and
                // closed only by flock.
                match self.durable_pinned_sessions() {
                    Some(fresh) => {
                        pinned.extend(fresh);
                        if pinned.contains(&metadata.id) {
                            continue;
                        }
                    }
                    None => {
                        // The pin file's state became unknown MID-sweep
                        // (unreadable, or absent after a fault) and the
                        // boot-time load had failed the same way, so the
                        // keep-forever set is unknown. Skipping the delete is
                        // the fail-safe direction, but the operator must not
                        // see a silently truncated sweep — the initial-read
                        // failure warns on stderr, so this arm must too.
                        // `break` stops the sweep (every later over-cap
                        // delete would hit the same unknown-state read)
                        // without failing it: deletions already committed
                        // stay committed.
                        eprintln!(
                            "[sessions] retention sweep stopped early: the pin file's state \
                             became unknown mid-sweep, so the keep-forever set is unknown and \
                             no further sessions were evicted"
                        );
                        break;
                    }
                }
                // Same fresh re-consult for the archive exemption (PR #1025
                // review P1): an archive landing mid-sweep must exempt its
                // session from this sweep's over-cap delete, with the same
                // union-only-grows and unknown-stops-sweep discipline.
                match self.durable_hidden_sessions() {
                    Some(fresh) => {
                        hidden.extend(fresh);
                        if hidden.contains(&metadata.id) {
                            continue;
                        }
                    }
                    None => {
                        eprintln!(
                            "[sessions] retention sweep stopped early: the hidden file's state \
                             became unknown mid-sweep, so the archived set is unknown and \
                             no further sessions were evicted"
                        );
                        break;
                    }
                }
                let id = metadata.id.clone();
                // Evicting a main session cascade-evicts its aux session,
                // all-or-nothing (round-30 D7): the aux record is deleted
                // FIRST, and a failed aux delete aborts the main eviction —
                // a visible main whose side chat was destroyed while its
                // record stayed would silently lose the pair's other half.
                // Presence comes from the fail-closed derived-id probe
                // (`SessionStore::aux_session_id`), never from the listing
                // snapshot (round-31 M3): the metadata listing silently
                // drops records it cannot read, so gating on the snapshot
                // would evict the main while stranding an unreadable
                // `aux-<main>.json` — invisible to every list, exempt from
                // the budget, and missed by the orphan pass's own former
                // snapshot source. The probe counts only a genuine NotFound
                // as absent, so a transient stat fault reads as "present"
                // and the pair stays together. The store layer cannot reach
                // the pool (dependency direction), so deleting the aux
                // record here reclaims no engine and emits no
                // session:deleted — a still running aux engine is reclaimed
                // by id as a fallback by the pool's idle-eviction sweep.
                if let Some(aux_id) = self.aux_session_id(&id) {
                    let (aux_committed, aux_result) = self.delete_session_record(&aux_id);
                    if aux_committed {
                        // Push even on a partial commit (record gone, cleanup
                        // error): the record's side maps must still be purged.
                        deleted_ids.push(aux_id.clone());
                    }
                    match aux_result {
                        Ok(()) => {}
                        Err(error) if error.kind() == ErrorKind::NotFound => {}
                        Err(error) => {
                            if delete_error.is_none() {
                                delete_error = Some(
                                    anyhow::anyhow!(error)
                                        .context("delete the evicted session's aux record"),
                                );
                            }
                            // Abort this pair's eviction: the main record
                            // stays (all-or-nothing). If the aux deletion had
                            // already partially committed, the error still
                            // surfaces and the next sweep evicts the main
                            // alone — proceeding now would hide the failure.
                            continue;
                        }
                    }
                }
                let (committed, result) = self.delete_session_record(&id);
                if committed {
                    deleted_ids.push(id.clone());
                }
                if let Err(error) = result {
                    if error.kind() != ErrorKind::NotFound && delete_error.is_none() {
                        delete_error = Some(
                            anyhow::anyhow!(error).context(format!("delete retained session {id}")),
                        );
                    }
                }
            }
        }
        // All `delete_session_record` calls above are done under the admission
        // guard. Drop the guard BEFORE side-map purges (and hooks) so their own
        // non-blocking `try_lock` on the sidecar flock is not self-contended by
        // this held guard on a second file description.
        drop(rewind_admission_guard);
        (deleted_ids, delete_error)
    }

    pub(crate) fn persist_then_reconcile(
        &self,
        session: &SavedSession,
        event: &'static str,
    ) -> Result<PathBuf> {
        self.persist_then_reconcile_with(session, || event.to_string(), event)
    }

    pub(crate) fn persist_then_reconcile_with(
        &self,
        session: &SavedSession,
        save_context: impl FnOnce() -> String,
        event: &'static str,
    ) -> Result<PathBuf> {
        self.persist_then_reconcile_impl(session, save_context, event, true)
    }

    /// Retention-free persist (review #463 round-18 MAJOR-4): an in-place
    /// metadata rewrite never creates or removes a session, so the post-persist
    /// retention reconciliation — which re-reads every on-disk session JSON's
    /// 64 KB prefix — is pure amplification for the rebind's bulk loop
    /// (O(affected × on-disk sessions) full-directory rescans, all while the
    /// process-wide rebind gate is held). The session population the policy
    /// reasons about is unchanged by such a write, and the next arbitrary
    /// save reconciles as usual.
    pub(crate) fn persist_in_place(
        &self,
        session: &SavedSession,
        event: &'static str,
    ) -> Result<PathBuf> {
        self.persist_then_reconcile_impl(session, || format!("{event} in place"), event, false)
    }

    fn persist_then_reconcile_impl(
        &self,
        session: &SavedSession,
        save_context: impl FnOnce() -> String,
        event: &'static str,
        reconcile_retention: bool,
    ) -> Result<PathBuf> {
        // Probe BEFORE the write: a persist that ADDS a record changes the
        // session population the retention budgets count, so it must always
        // sweep; only an update of an existing record may be throttled. An
        // unreadable path reads as "new" — the safe direction, since it only
        // costs one extra sweep. Validation runs first so a record with an
        // invalid id fails here rather than statting a record path built
        // from an unvalidated id (save_session_atomic validates again).
        validate_session_id(&session.metadata.id)?;
        let record_is_new = !self.session_record_path(&session.metadata.id).exists();
        let path = self
            .save_session_atomic(session)
            .with_context(save_context)?;
        if reconcile_retention && self.claim_save_path_retention_sweep(record_is_new) {
            let (outcome, evicted_ids, error) = self.enforce_session_retention_locked();
            if outcome == RetentionSweepOutcome::SkippedAdmission {
                // The throttle was claimed (stamp taken) but admission
                // contention skipped every deletion; restore the "due"
                // state so the next persist retries instead of waiting a
                // full interval with deletion disabled.
                self.mark_retention_reconciliation_due();
            }
            if let Some(error) = error {
                eprintln!("[sessions] retention reconciliation failed after {event}: {error:#}");
            }
            if !evicted_ids.is_empty() {
                // The save path owns no event surface, but committed removals
                // must stay observable somewhere (PR #1025 review P2): count
                // them even when the sweep then failed on a later victim.
                // Count only — the cleartext-logging stance keeps raw session
                // ids out of stderr-reachable chains.
                eprintln!(
                    "[sessions] retention evicted {} session(s) after {event}",
                    evicted_ids.len(),
                );
            }
        }
        Ok(path)
    }

    /// Mark the next ordinary save-path persist as due to reconcile
    /// retention, discarding the throttle stamp.
    ///
    /// Unpinning a session puts it back into the population the retention
    /// budgets count (pinned records are exempted before counting), which
    /// can push the counted history over a cap without any record being
    /// added. The save-path gate's fast path only knows about record
    /// additions, so it would otherwise skip the sweep inside
    /// [`RETENTION_SWEEP_MIN_INTERVAL`]. Called after a durable, successful
    /// unpin (a failed pin persist rolls back and must not touch the
    /// throttle), and by the save path when a claimed sweep was skipped
    /// because the rewind admission flock was contended
    /// ([`RetentionSweepOutcome::SkippedAdmission`]) so a later persist retries.
    pub(crate) fn mark_retention_reconciliation_due(&self) {
        *self.last_retention_sweep_at.lock() = None;
    }

    /// Claim the save-path retention sweep: `true` when the caller must run
    /// [`Self::enforce_session_retention_locked`] now, `false` when the
    /// previous save-path sweep started less than [`RETENTION_SWEEP_MIN_INTERVAL`]
    /// ago and this persist may skip it.
    ///
    /// The stamp is taken under one lock together with the comparison, so two
    /// concurrent persists cannot both pass the gate. A persist that adds a
    /// record (`record_is_new`) always passes and re-stamps: it is the only
    /// save-path event that can push the store over a cap, so it never waits.
    /// The stamp is taken whether or not the sweep itself then succeeds, so a
    /// sweep that fails on a listing or delete fault cannot turn every persist
    /// into a full-directory rescan (a broken/unknown pin file is a no-op
    /// `Ok`, not a sweep failure). The sole exception is admission contention,
    /// where the sweep deleted nothing and the caller resets the stamp so the
    /// next persist retries.
    fn claim_save_path_retention_sweep(&self, record_is_new: bool) -> bool {
        let mut last = self.last_retention_sweep_at.lock();
        let now = std::time::Instant::now();
        let throttled =
            last.is_some_and(|at| now.saturating_duration_since(at) < RETENTION_SWEEP_MIN_INTERVAL);
        if throttled && !record_is_new {
            return false;
        }
        *last = Some(now);
        true
    }

    /// Pretend the last save-path sweep ran just past
    /// [`RETENTION_SWEEP_MIN_INTERVAL`] ago, so the next update persist is
    /// due without the test sleeping for a minute.
    #[cfg(test)]
    pub(crate) fn backdate_last_retention_sweep_for_test(&self) {
        *self.last_retention_sweep_at.lock() = std::time::Instant::now()
            .checked_sub(RETENTION_SWEEP_MIN_INTERVAL + std::time::Duration::from_secs(1));
    }

    /// Forget the last save-path sweep, so the next persist is due.
    #[cfg(test)]
    pub(crate) fn clear_last_retention_sweep_for_test(&self) {
        *self.last_retention_sweep_at.lock() = None;
    }

    /// Stamp the last save-path sweep at an exact hardcoded age, so a test
    /// can pin the interval's VALUE behaviorally (`backdate_last_retention_
    /// sweep_for_test` derives its offset from the constant, which lets a
    /// value change pass every behavioral test).
    #[cfg(test)]
    pub(crate) fn stamp_last_retention_sweep_for_test(&self, age: std::time::Duration) {
        *self.last_retention_sweep_at.lock() = std::time::Instant::now().checked_sub(age);
    }

    /// Reconcile retention immediately, bypassing the save-path throttle.
    ///
    /// Callers must hold `scheduled_mutation` when they are not already inside
    /// a store mutation (the public entry points that run a sweep after their
    /// own mutation do); this helper itself is lock-free and is called from
    /// both locked and unlocked paths (`create_scheduled_run` already holds
    /// the guard). Failures are reported to stderr and do not fail the caller:
    /// the caller's own mutation is already durable at this point.
    ///
    /// Returns the ids the destructive pass committed, in eviction order
    /// (empty on a skipped or failed pass): a sweep triggered by one session's
    /// mutation can evict a DIFFERENT session, and callers that own a
    /// user-visible surface must notify their consumers of every committed
    /// removal, not just the mutated id (PR #1025 review P2: the GUI's
    /// list-changed event names only the changed conversation, so the
    /// unnotified removal kept the evicted conversation's view and buffer
    /// alive in the mounted UI).
    pub fn reconcile_retention(&self, event: &'static str) -> Vec<String> {
        let (_outcome, evicted_ids, error) = self.enforce_session_retention_locked();
        if let Some(error) = error {
            // The sweep's committed removals are published above regardless:
            // an error after a committed eviction must not un-notify the
            // evicted conversations' open views (PR #1025 review P2).
            eprintln!("[sessions] retention reconciliation failed after {event}: {error:#}");
        }
        evicted_ids
    }

    /// Reconcile retention immediately on freshly read metadata, for callers
    /// whose own mutation only changed an exemption (`set_pinned` unpin,
    /// `set_hidden` archive) rather than adding/removing a record: both the
    /// GUI command layer and the CLI's `sessions unpin` / `sessions archive`
    /// call this before returning.
    ///
    /// The eviction order sorts by `updated_at`, and this store's list cache
    /// can hold its boot-time snapshot: a desktop activity save for an
    /// existing record between this process's boot and this reconciliation
    /// refreshes that record's `updated_at` on disk while leaving the
    /// filename set unchanged, so neither cache invalidation trigger (this
    /// process's own writes; foreign creates/deletes) fires. Sweeping on the
    /// stale snapshot would evict a recently active record instead of the
    /// actual oldest one. Dropping the cache here forces one fresh scan for
    /// this destructive pass; the save-path throttle is untouched.
    ///
    /// The destructive sweep is serialized through `scheduled_mutation` with
    /// every other in-process persist/delete: without it a concurrent save
    /// that loaded its snapshot before the sweep's delete could rename a stale
    /// transcript back over the deletion and resurrect a session the sweep
    /// just evicted. Callers must not already hold `scheduled_mutation`
    /// (non-reentrant); no current caller does.
    ///
    /// Returns the ids the sweep committed, in eviction order (see
    /// [`Self::reconcile_retention`]): a caller that changed one session's
    /// exemption must still notify its surface of a DIFFERENT session's
    /// removal committed by the same sweep.
    pub fn reconcile_retention_with_fresh_metadata(&self, event: &'static str) -> Vec<String> {
        let _mutation = self.scheduled_mutation.lock();
        self.invalidate_list_cache();
        self.reconcile_retention(event)
    }

    pub fn reconcile_scheduled_profiles(&self) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        self.reconcile_scheduled_profiles_locked()
    }

    pub(crate) fn reconcile_scheduled_profiles_locked(&self) -> Result<()> {
        let stale_ids: Vec<String> = self
            .scheduled_profiles
            .read()
            .keys()
            .filter(|id| scheduled_session_file(&self.manager, id).is_ok_and(|path| !path.exists()))
            .cloned()
            .collect();

        let mut removed = Vec::new();
        for id in stale_ids {
            // The transcript is already absent. Notify before fallible
            // sidecar cleanup so downstream process-local resources cannot be
            // stranded if that cleanup needs a later reconciliation retry.
            self.notify_session_deleted(&id);
            self.remove_scheduled_runtime_dir(&id)?;
            removed.push(id);
        }
        {
            let mut profiles = self.scheduled_profiles.write();
            for id in &removed {
                profiles.remove(id);
            }
        }
        if !removed.is_empty() {
            self.save_scheduled_profiles()?;
        }
        // A `sched-*` JSON without a profile is deliberately retained. It can
        // arise if the process dies between the two atomic commits, and keeping
        // the transcript is safer than treating an incomplete transaction as
        // permission to delete user history. The id prefix keeps it out of the
        // ordinary chat list until it can be recovered or removed explicitly.
        self.purge_session_side_maps(&removed);
        Ok(())
    }

    pub(crate) fn purge_session_side_maps(&self, ids: &[String]) {
        self.purge_session_side_maps_inner(ids, true);
    }

    /// Side-map purge for a caller (`delete_locked`) that already runs the
    /// caller-holds-flock rewind sidecar purge itself right afterwards.
    pub(crate) fn purge_session_side_maps_without_rewind(&self, ids: &[String]) {
        self.purge_session_side_maps_inner(ids, false);
    }

    fn purge_session_side_maps_inner(&self, ids: &[String], purge_rewind_sidecar: bool) {
        if ids.is_empty() {
            return;
        }
        let contains = |candidate: &str| ids.iter().any(|id| id == candidate);

        // Purges persist as id-level removals against the durable sidecar
        // files (not whole-map rewrites of the boot-time maps): a headless
        // batch sharing a PINVOU3_HOME with the GUI must not revert pins,
        // modes, or flags the GUI persisted after this process booted.
        {
            let mut modes = self.mode_states.write();
            modes.retain(|id, _| !contains(id.as_str()));
        }
        // Purge flags against the DURABLE file with the full eviction set,
        // same reasoning as the pin purge below: a flag another process
        // persisted after boot is invisible to the in-memory map. The
        // mutation no-ops (no disk write) when nothing actually changes, so
        // the unconditional call costs only a file read. A surviving ghost id
        // would resurrect the switch state after restart, and the
        // workspace-rebuild linkage would act on it.
        // Lane-neutral name (round-20 review minor): this eviction set feeds
        // the multi-agent flag purge below AND the ask-on-guardrail durable
        // purge further down — a multi-agent-specific name invited a future
        // refactor to narrow or delete it and silently change the ask purge's
        // eviction set.
        let eviction_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        // Each io guard is scoped to its own mutation: the purge hooks at the
        // end of this function must fire with every store-side lock released
        // (the store.rs contract on notify_session_purged) — a future hook
        // that touches any sidecar writer would otherwise self-deadlock on
        // the non-reentrant in-process mutexes.
        {
            let _io = self.multi_agent_flags_io.lock();
            if let Err(error) = Self::apply_multi_agent_mutation_locked(&[], &eviction_refs) {
                eprintln!(
                    "[sessions] update _multi_agent.json after retention purge failed: {error:#}"
                );
            }
        }

        {
            let mut modes = self.session_mode_states.write();
            modes.retain(|id, _| !contains(id.as_str()));
        }
        // Purge modes against the DURABLE file with the full eviction set —
        // NOT just the ids this process's boot-time map knows. The boot-time
        // ghost sweep added with the tri-mode sidecars cleans orphaned ids at
        // startup, but this purge remains load-bearing for post-boot writes:
        // a mode another process (or a later in-run writer) persisted after
        // boot would otherwise survive its session's eviction forever and
        // re-arm on id reuse: a recycled `agentic_{pid}_{counter}` id would
        // reopen in the ghost mode instead of the default.
        {
            let _modes_io = self.session_mode_states_io.lock();
            if let Err(error) = Self::apply_session_mode_mutation_locked(&[], ids) {
                eprintln!(
                    "[sessions] update _session_mode_states.json after retention purge failed: {error:#}"
                );
            }
        }

        // Same ghost-id reasoning for the ask-on-guardrail overrides: a dead
        // session's toggle surviving eviction would (a) accumulate forever
        // and (b) silently re-arm a RECYCLED id via the seeding point
        // (`ask_on_guardrail_seed` consults this map/sidecar at mint).
        // Durable file purge covers toggles another process persisted after
        // boot, same as the mode purge above.
        {
            let mut overrides = self.ask_on_guardrail_overrides.write();
            overrides.retain(|id, _| !contains(id.as_str()));
        }
        {
            let _modes_io = self.session_mode_states_io.lock();
            if let Err(error) = Self::apply_ask_on_guardrail_mutation_locked(&[], &eviction_refs) {
                eprintln!(
                    "[sessions] update _ask_on_guardrail.json after retention/delete purge failed: {error:#}"
                );
            }
        }

        // Working-directory binding: clear the in-memory cache and best-effort
        // delete the per-session sidecar file. The normal session-deletion path
        // already removes it; this covers leftovers of a partially failed
        // deletion. For unbound ids it is a pure NotFound probe with negligible
        // cost.
        for id in ids {
            self.session_workspaces.write().remove(id.as_str());
            if validate_session_id(id).is_ok() {
                self.remove_workspace_sidecar_file(id);
            }
        }

        {
            // In-memory cache only: the durable batch removal below is a
            // single read-modify-write for the whole eviction set.
            let mut models = self.session_models.write();
            models.retain(|id, _| !contains(id.as_str()));
        }
        // One durable-file RMW for the whole batch instead of one per id
        // (mirroring the batched mode-map mutation above).
        let model_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        // Same per-file io-mutex contract as the multi-agent purge above: a
        // concurrent set_session_model_id RMWs the same file. Scoped to this
        // mutation — see the io-guard note at the top of this function.
        {
            let _models_io = self.session_models_io.lock();
            if let Err(error) = super::sidecars::remove_session_models_locked(&model_refs) {
                eprintln!(
                    "[sessions] update _session_models.json after retention purge failed: {error:#}"
                );
            }
        }

        {
            let mut active = self.active.write();
            if active.as_deref().is_some_and(contains) {
                *active = None;
            }
        }

        {
            let mut pins = self.pinned_sessions.write();
            pins.retain(|id, _| !contains(id.as_str()));
        }
        // Purge pins against the DURABLE file with the full eviction set, not
        // just the ids this process's boot-time map knows: a pin another
        // process persisted after boot is invisible to the in-memory map, and
        // leaving it behind would let the evicted id survive as a ghost pin
        // that re-arms the retention exemption on id reuse. The mutation
        // removes only ids actually present and refuses a torn file instead
        // of rewriting it (see apply_timestamped_id_mutation_locked), so the
        // boot-map fallback that narrows the eviction set stays intact.
        let all_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        if let Err(error) = self.purge_pinned_ids(&all_refs) {
            eprintln!(
                "[sessions] update _pinned_sessions.json after retention purge failed: {error:#}"
            );
        }

        {
            let mut hidden = self.hidden_sessions.write();
            hidden.retain(|id, _| !contains(id.as_str()));
        }
        // Same durable-file reasoning as the pin purge above: a hidden entry
        // written by another process after boot must not survive eviction.
        if let Err(error) = self.purge_hidden_ids(&all_refs) {
            eprintln!(
                "[sessions] update _hidden_sessions.json after retention purge failed: {error:#}"
            );
        }

        // Keys of process-level turn-state maps (timing/pending_user_input)
        // accumulate per session id and are cleaned by the purge hook
        // registered by the app composition root (see SessionPurgedHook;
        // this module must not depend on the assistant feature directly).
        // Otherwise residual unpaired turn queues grow unbounded over the
        // app lifetime, and a late finish would rebuild an orphan timing
        // sidecar outside the deleted session's directory.
        for id in ids {
            self.notify_session_purged(id);
        }
        // Rewind-backup sidecars are cleaned up with the session as well
        // (best-effort; see the implementation comment there).
        if purge_rewind_sidecar {
            Self::purge_rewound_turns_backups(ids);
        }
    }

    pub(crate) fn purge_all_scheduled_side_maps(&self) {
        let live_ids = self
            .scheduled_profiles
            .read()
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let is_stale_scheduled_id =
            |id: &&String| id.starts_with("sched-") && !live_ids.contains(id.as_str());
        let mut ids = Vec::new();
        ids.extend(
            self.mode_states
                .read()
                .keys()
                .filter(is_stale_scheduled_id)
                .cloned(),
        );
        ids.extend(
            self.session_models
                .read()
                .keys()
                .filter(is_stale_scheduled_id)
                .cloned(),
        );
        ids.extend(
            self.pinned_sessions
                .read()
                .keys()
                .filter(is_stale_scheduled_id)
                .cloned(),
        );
        ids.extend(
            self.hidden_sessions
                .read()
                .keys()
                .filter(is_stale_scheduled_id)
                .cloned(),
        );
        // Round-20 (review minor): collect from the ask-on-guardrail
        // overrides map as well — a stale `sched-*` toggle that lives in no
        // other in-memory map was invisible to this sweep (the boot ghost
        // sweep covered it, but that sweep early-returns on an unreadable
        // ask file, so this was the only belt-and-suspenders gap).
        ids.extend(
            self.ask_on_guardrail_overrides
                .read()
                .keys()
                .filter(is_stale_scheduled_id)
                .cloned(),
        );
        ids.sort();
        ids.dedup();
        self.purge_session_side_maps(&ids);
    }

    pub(crate) fn is_scheduled_session(&self, id: &str) -> Result<bool> {
        if self.scheduled_profiles.read().contains_key(id) {
            return Ok(true);
        }
        // The prefix leg is alias-defeating (round-36 minor 2): on a
        // case-insensitive filesystem a hand-copied `SCHED-<id>.json` IS the
        // automation's record file, so an exact `sched-` prefix here would
        // let a case-variant alias skip every gate built on this predicate
        // (the delete refusal among them).
        if !super::validators::is_sched_session_id(id) {
            return Ok(false);
        }
        Ok(scheduled_session_file(&self.manager, id)?.exists())
    }

    pub(crate) fn load_scheduled_profiles(&self) -> Result<()> {
        if !self.scheduled_profiles_path.exists() {
            return Ok(());
        }
        let raw =
            std::fs::read_to_string(self.scheduled_profiles_path.as_ref()).with_context(|| {
                format!(
                    "read scheduled profiles {}",
                    self.scheduled_profiles_path.display()
                )
            })?;
        let registry: ScheduledProfileRegistry =
            serde_json::from_str(&raw).context("parse scheduled session profiles")?;
        if registry.schema_version != SCHEDULED_PROFILE_SCHEMA_VERSION {
            bail!(
                "Scheduled profile schema v{} does not match supported v{}",
                registry.schema_version,
                SCHEDULED_PROFILE_SCHEMA_VERSION
            );
        }
        for (id, profile) in &registry.sessions {
            validate_scheduled_session_id(id)?;
            validate_scheduled_workspace_path(&self.scheduled_root, &profile.workspace)
                .with_context(|| format!("validate scheduled profile workspace for {id}"))?;
            std::fs::create_dir_all(&profile.workspace).with_context(|| {
                format!(
                    "create scheduled task workspace {}",
                    profile.workspace.display()
                )
            })?;
        }
        *self.scheduled_profiles.write() = registry.sessions;
        Ok(())
    }

    pub(crate) fn save_scheduled_profiles(&self) -> Result<()> {
        if let Some(parent) = self.scheduled_profiles_path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create scheduled profile dir {}", parent.display()))?;
        }
        let registry = ScheduledProfileRegistry {
            schema_version: SCHEDULED_PROFILE_SCHEMA_VERSION,
            sessions: self.scheduled_profiles.read().clone(),
        };
        let payload =
            serde_json::to_vec_pretty(&registry).context("serialize scheduled profiles")?;
        crate::platform::filesystem::atomic_write_private(
            self.scheduled_profiles_path.as_ref(),
            &payload,
        )
        .with_context(|| {
            format!(
                "write scheduled profiles {}",
                self.scheduled_profiles_path.display()
            )
        })
    }

    pub(crate) fn remove_scheduled_runtime_dir(&self, id: &str) -> Result<()> {
        validate_scheduled_session_id(id)?;
        if !self.scheduled_profiles.read().contains_key(id)
            && chat_session_file(&self.manager, id)?.exists()
        {
            bail!("Refusing to remove runtime data for ordinary chat session '{id}'");
        }
        let runtime_dir = self.manager.sessions_dir().join(id);
        #[cfg(test)]
        if let Some(kind) = SCHEDULED_RUNTIME_DELETE_FAULTS.lock().remove(id) {
            return Err(std::io::Error::new(
                kind,
                "injected scheduled runtime directory cleanup failure",
            ))
            .with_context(|| format!("remove scheduled runtime dir {}", runtime_dir.display()));
        }
        if runtime_dir.exists() {
            std::fs::remove_dir_all(&runtime_dir).with_context(|| {
                format!("remove scheduled runtime dir {}", runtime_dir.display())
            })?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn inject_scheduled_runtime_delete_fault(
        &self,
        id: &str,
        kind: ErrorKind,
    ) -> Result<()> {
        validate_scheduled_session_id(id)?;
        SCHEDULED_RUNTIME_DELETE_FAULTS
            .lock()
            .insert(id.to_string(), kind);
        Ok(())
    }

    pub(crate) fn scheduled_workspace_for_task(&self, task_id: &str) -> Result<PathBuf> {
        validate_scheduled_task_id(task_id)?;
        Ok(self.scheduled_root.join(task_id).join("workspace"))
    }

    pub fn list_scheduled(&self) -> Result<Vec<SessionMetadata>> {
        let mut out = self
            .list_sessions_cached()
            .context("list_sessions failed")?
            .as_ref()
            .clone();
        out.retain(|metadata| metadata.id.starts_with("sched-"));
        out.sort_by_key(|b| std::cmp::Reverse(b.updated_at));
        Ok(out)
    }

    pub fn scheduled_profile(&self, id: &str) -> Option<ScheduledRunProfile> {
        self.scheduled_profiles.read().get(id).cloned()
    }

    pub fn scheduled_session_exists(&self, id: &str) -> bool {
        self.scheduled_profile(id).is_some() && self.manager.load_session_snapshot(id).is_ok()
    }

    pub fn persist_scheduled_engine_state(
        &self,
        id: &str,
        state: ScheduledEngineState,
    ) -> Result<SavedSession> {
        let _mutation = self.scheduled_mutation.lock();
        let profile = self
            .scheduled_profiles
            .read()
            .get(id)
            .cloned()
            .with_context(|| format!("Session '{id}' is not a scheduled-run session"))?;
        validate_scheduled_session_id(id)?;

        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load scheduled session {id} for engine persistence"))?;
        match state.token_accounting {
            // load→persist never touches total_tokens; that IS the preserve.
            ScheduledTokenAccounting::PreservePersisted => {}
            ScheduledTokenAccounting::EngineCumulative {
                base_total_tokens,
                engine_total_tokens,
            } => {
                session.metadata.total_tokens =
                    scheduled_lifetime_total(base_total_tokens, engine_total_tokens);
            }
        }
        let mode_label = state.mode.as_label();

        session.metadata.updated_at = Utc::now();
        session.metadata.message_count = state.messages.len();
        session.metadata.model = state.model;
        session.metadata.workspace = profile.workspace;
        session.metadata.mode = Some(mode_label.to_string());
        session.messages = state.messages;
        session.system_prompt = persisted_system_prompt(state.system_prompt.as_ref());

        self.persist_then_reconcile_with(
            &session,
            || format!("persist scheduled engine state for {id}"),
            "committed engine state save",
        )?;
        Ok(session)
    }

    pub fn persist_scheduled_token_total(
        &self,
        id: &str,
        base_total_tokens: u64,
        engine_total_tokens: u64,
    ) -> Result<SavedSession> {
        let _mutation = self.scheduled_mutation.lock();
        if !self.scheduled_profiles.read().contains_key(id) {
            bail!("Session '{id}' is not a scheduled-run session");
        }
        validate_scheduled_session_id(id)?;

        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load scheduled session {id} for token persistence"))?;
        session.metadata.updated_at = Utc::now();
        session.metadata.total_tokens =
            scheduled_lifetime_total(base_total_tokens, engine_total_tokens);

        self.persist_then_reconcile_with(
            &session,
            || format!("persist scheduled token total for {id}"),
            "committed token save",
        )?;
        Ok(session)
    }

    pub fn create_scheduled_run(&self, mut profile: ScheduledRunProfile) -> Result<SavedSession> {
        if profile.task_id.trim().is_empty() {
            bail!("Scheduled run task id is required");
        }
        if profile.model.trim().is_empty() {
            bail!("Scheduled run model is required");
        }

        let _mutation = self.scheduled_mutation.lock();
        // Allocate the id before any side effect: id exhaustion is a
        // fallible step, and running it first keeps the loud-failure path
        // free of an orphan empty task-workspace dir (the workspace is
        // reused idempotently, but leaving one behind on a pure allocation
        // error is still an avoidable error-state side effect).
        let id =
            self.generate_unused_session_id_with(|| format!("sched-{}", generate_session_id()))?;
        // Each run creates its own conversation; all conversations of the same
        // automation share the task workspace.
        // workspace is derived only from the stable task_id (automation_id);
        // a caller-supplied path is never accepted.
        profile.workspace = self.scheduled_workspace_for_task(&profile.task_id)?;
        std::fs::create_dir_all(&profile.workspace).with_context(|| {
            format!(
                "create scheduled task workspace {}",
                profile.workspace.display()
            )
        })?;
        let mode = profile.mode.as_label();
        let mut session = create_saved_session_with_id_and_mode(
            id.clone(),
            &[],
            &profile.model,
            &profile.workspace,
            0,
            None,
            Some(mode),
        );
        session.metadata.title = "Scheduled run".to_string();
        self.save_session_atomic(&session)
            .context("save new scheduled session")?;

        self.scheduled_profiles
            .write()
            .insert(id.clone(), profile.clone());
        if let Err(err) = self.save_scheduled_profiles() {
            self.scheduled_profiles.write().remove(&id);
            // The rollback delete is itself an on-disk change: invalidate the
            // list cache so a concurrent reader cannot rescan sched-*.json
            // right between the save invalidation and the rollback delete and
            // backfill with the generation of that moment, stranding the
            // rolled-back ghost session in the cache.
            self.invalidate_list_cache();
            let (_, rollback_result) = self.delete_session_record(&id);
            if let Err(rollback_error) = rollback_result {
                return Err(anyhow::anyhow!(
                    "save scheduled session profile: {err:#}; rollback scheduled session {id} also failed: {rollback_error}"
                ));
            }
            return Err(err).context("save scheduled session profile");
        }
        self.reconcile_retention("committed create");
        Ok(session)
    }

    pub fn delete_scheduled_run(&self, id: &str, expected_task_id: &str) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        let Some(profile) = self.scheduled_profile(id) else {
            // Idempotent retry: the durable profile may already be gone while
            // a process-local consumer still owns resources for this id. An
            // orphan `sched-*.json` without a profile is deliberately retained
            // (see reconcile_scheduled_profiles_locked), so only an actually
            // absent transcript is a durable deletion lifecycle event.
            let record_path = scheduled_session_file(&self.manager, id)?;
            match std::fs::metadata(&record_path) {
                Ok(_) => return Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "inspect scheduled session record before idempotent delete {}",
                            record_path.display()
                        )
                    });
                }
            }

            self.notify_session_deleted(id);
            self.scheduled_profiles.write().remove(id);
            self.purge_session_side_maps(&[id.to_string()]);
            self.invalidate_list_cache();

            let runtime_cleanup = self.remove_scheduled_runtime_dir(id);
            let profile_persist = self.save_scheduled_profiles();
            return match (runtime_cleanup, profile_persist) {
                (Ok(()), Ok(())) => Ok(()),
                (runtime_cleanup, profile_persist) => {
                    let mut failures = Vec::new();
                    if let Err(error) = runtime_cleanup {
                        failures.push(format!("runtime cleanup: {error:#}"));
                    }
                    if let Err(error) = profile_persist {
                        failures.push(format!("profile persistence: {error:#}"));
                    }
                    Err(anyhow::anyhow!(
                        "idempotent scheduled session delete {id} completed with cleanup errors: {}",
                        failures.join("; ")
                    ))
                }
            };
        };
        if profile.task_id != expected_task_id {
            bail!(
                "Scheduled session task ownership mismatch: expected {expected_task_id}, found {}",
                profile.task_id
            );
        }

        // As in store.delete, deleting the durable JSON can commit before a
        // later directory cleanup reports an error. Once committed, remove
        // every scheduled/store side map even while preserving that error for
        // the caller.
        self.invalidate_list_cache();
        let (committed, delete_result) = self.delete_session_record(id);
        let delete_error = match delete_result {
            Ok(()) => None,
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(err) if committed => Some(err),
            Err(err) => {
                return Err(err).with_context(|| format!("delete scheduled session {id}"));
            }
        };

        if committed {
            self.scheduled_profiles.write().remove(id);
            self.purge_session_side_maps(&[id.to_string()]);
        }
        self.invalidate_list_cache();
        let runtime_cleanup = self.remove_scheduled_runtime_dir(id);
        let profile_persist = if committed {
            match self.save_scheduled_profiles() {
                Ok(()) => Ok(()),
                Err(error) => {
                    // Keep ownership metadata in memory when its durable removal
                    // did not commit. A same-process retry must be able to persist
                    // the removal instead of treating the missing transcript as a
                    // fully completed idempotent delete.
                    self.scheduled_profiles
                        .write()
                        .insert(id.to_string(), profile.clone());
                    Err(error)
                }
            }
        } else {
            Ok(())
        };

        match (delete_error, runtime_cleanup, profile_persist) {
            (None, Ok(()), Ok(())) => Ok(()),
            (Some(error), Ok(()), Ok(())) => {
                Err(error).with_context(|| format!("delete scheduled session {id}"))
            }
            (delete_error, runtime_cleanup, profile_persist) => {
                let mut failures = Vec::new();
                if let Some(error) = delete_error {
                    failures.push(format!("durable record cleanup: {error}"));
                }
                if let Err(error) = runtime_cleanup {
                    failures.push(format!("runtime cleanup: {error:#}"));
                }
                if let Err(error) = profile_persist {
                    failures.push(format!("profile persistence: {error:#}"));
                }
                Err(anyhow::anyhow!(
                    "delete scheduled session {id} completed with cleanup errors: {}",
                    failures.join("; ")
                ))
            }
        }
    }

    pub(crate) fn append_scheduled_artifact_path(&self, id: &str, path: PathBuf) -> Result<()> {
        let _mutation = self.scheduled_mutation.lock();
        if !self.scheduled_profiles.read().contains_key(id) {
            bail!("Session '{id}' is not a scheduled-run session");
        }
        validate_scheduled_session_id(id)?;
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load scheduled session {id} for artifact append"))?;
        if session
            .artifacts
            .iter()
            .any(|artifact| artifact.storage_path == path)
        {
            return Ok(());
        }
        let index = session.artifacts.len();
        session
            .artifacts
            .push(fabricated_tool_output_record(id, index, path));
        session.metadata.updated_at = Utc::now();
        self.persist_then_reconcile_with(
            &session,
            || format!("persist scheduled artifact for {id}"),
            "committed artifact append",
        )?;
        Ok(())
    }
}
