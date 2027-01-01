//! Sidecar persistence for per-session auxiliary state.
//!
//! The durable `SavedSession` cannot grow new fields without changing the
//! upstream schema, so JSON sidecars under `~/.pinvou3/sessions/` capture
//! cross-restart runtime state that must survive a process bounce:
//!
//! - `_session_models.json` — session_id -> SavedModel.id override.
//! - `_pinned_sessions.json` — pinned conversation id list with timestamps.
//! - `_hidden_sessions.json` — collapsed conversation id list with timestamps.
//!
//! The mode and multi-agent sidecars live beside these and are implemented
//! in [`super::mode_state`] (`_session_mode_states.json`, with the legacy
//! `_code_mode_states.json` migrated on load, and `_multi_agent.json`; the
//! tri-mode waves added `_session_auto_modes.json` and
//! `_ask_on_guardrail.json`), so seven durable sidecar files exist in total
//! across the two modules. The
//! per-session MODE is durable: every session write persists its own entry
//! and reopening restores its own last mode. Only interaction state that
//! must reset on a bounce stays in memory — the pending Plan ticket and
//! claim-in-flight, persona, and the mounted knowledge collection
//! (see [`super::mode_state`]).

use std::collections::HashMap;
use std::io::ErrorKind;

use super::SessionStore;
use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::RwLock;

const SESSION_MODELS_FILE: &str = "_session_models.json";
const PINNED_SESSIONS_FILE: &str = "_pinned_sessions.json";
const HIDDEN_SESSIONS_FILE: &str = "_hidden_sessions.json";

/// Roll an in-memory sidecar cache back to the durable state after a failed
/// persist: the file is the cross-process truth, and a refused/failed persist
/// must not leave this process's snapshot claiming a state the file does not
/// hold (shared contract of `set_session_model_id` / `set_pinned` / `set_hidden`).
fn restore_cached_entry(
    cache: &RwLock<HashMap<String, String>>,
    id: &str,
    previous: Option<String>,
) {
    let mut map = cache.write();
    match previous {
        Some(previous) => {
            map.insert(id.to_string(), previous);
        }
        None => {
            map.remove(id);
        }
    }
}

/// Durable write for the pinned / hidden sidecars: both files carry the same
/// shape (an array of `{ id, <ts_key> }` objects sorted by id) and the same
/// "empty map deletes the file" semantics. Persisted through tmp+rename:
/// these files are the cross-process truth for their consumers (the pinned
/// map gates the retention sweep), and a plain truncating write would let a
/// concurrent reader in another process observe an empty or partial file.
fn write_timestamped_id_map(
    file: &std::path::Path,
    entries: &HashMap<String, String>,
    file_name: &str,
    ts_key: &str,
) -> Result<()> {
    if entries.is_empty() {
        return match std::fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(anyhow::Error::new(error).context(format!("remove {}", file.display())))
            }
        };
    }
    let mut out: Vec<_> = entries
        .iter()
        .map(|(id, timestamp)| {
            serde_json::json!({
                "id": id,
                (ts_key): timestamp,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        a.get("id")
            .and_then(|v| v.as_str())
            .cmp(&b.get("id").and_then(|v| v.as_str()))
    });
    let json =
        serde_json::to_string_pretty(&out).context(format!("serialize {file_name} failed"))?;
    crate::platform::filesystem::atomic_write_private(file, json.as_bytes())
        .with_context(|| format!("persist {file_name} failed"))
}

/// Whole-map save of the pinned / hidden sidecars: writes exactly the given
/// map. Only boot fixtures and tests should reach for this — production
/// mutation paths must go through [`apply_timestamped_id_mutation_locked`], because
/// the in-memory maps are boot-time snapshots and a wholesale write would
/// revert concurrent changes persisted by another process.
#[cfg(test)]
fn save_timestamped_id_map(map: &HashMap<String, String>, file_name: &str, ts_key: &str) {
    let file = crate::platform::paths::sessions_root().join(file_name);
    if let Err(error) = write_timestamped_id_map(&file, map, file_name, ts_key) {
        eprintln!("[sessions] persist {file_name} failed: {error:#}");
    }
}

/// Apply id-level upserts/removes directly to a pinned/hidden sidecar file,
/// leaving every entry this process never touched exactly as another process
/// wrote it. The in-memory maps are boot-time snapshots plus this process's
/// own changes, so rewriting them wholesale onto the shared store silently
/// reverts what a concurrent GUI/headless process persisted after this one
/// booted: a headless retention purge would erase a pin the GUI just added,
/// and a GUI save would resurrect an id the headless process just evicted.
/// The file stays the cross-process truth; the in-memory map is only this
/// process's read cache.
///
/// The `_locked` suffix is the caller contract shared with the other sidecar
/// mutators (see `multi_agent_flags_io`): the durable read-modify-write must
/// run under the store's per-file io mutex (`pinned_sessions_io` /
/// `hidden_sessions_io`), or two concurrent mutators' RMWs interleave and
/// the later write lands over the earlier one's change (a purge erasing a
/// fresh pin, or a pin resurrecting an evicted id).
///
/// Residual risk the io mutexes cannot close: this is still a
/// load→mutate→rename of the whole file, and the mutexes are per process.
/// If another process's RMW completes while THIS process is preempted
/// between its own load and its rename, this rename commits a snapshot
/// that predates the other process's already-confirmed write — that
/// write is silently reverted even though its caller returned `Ok(())`
/// (a GUI pin the user was shown as confirmed, say). The next retention
/// sweep consults the durable file, no longer sees the reverted pin, and
/// can evict the session the user believes is pinned keep-forever —
/// unrecoverable, and the sharpest edge of the disclosed cross-process
/// last-writer-wins regime (same class as the record-delete races
/// disclosed at `store.rs`: no flock). Closing it needs a cross-process
/// lock on the sidecar files; tracked as a follow-up.
fn apply_timestamped_id_mutation_locked(
    file_name: &str,
    ts_key: &str,
    label: &str,
    upserts: &[(&str, String)],
    removes: &[&str],
) -> Result<()> {
    let file = crate::platform::paths::sessions_root().join(file_name);
    let mut entries = load_timestamped_id_map_for_mutation(file_name, ts_key, label)?;
    let mut changed = false;
    for (id, timestamp) in upserts {
        if entries.get(*id).map(String::as_str) != Some(timestamp.as_str()) {
            entries.insert((*id).to_string(), timestamp.clone());
            changed = true;
        }
    }
    for id in removes {
        changed |= entries.remove(*id).is_some();
    }
    if !changed {
        return Ok(());
    }
    write_timestamped_id_map(&file, &entries, file_name, ts_key)
}

impl SessionStore {
    /// Retention-purge half of [`Self::set_pinned`]: drops the given ids from
    /// the durable pin file without rewriting entries it does not own.
    pub(crate) fn purge_pinned_ids(&self, ids: &[&str]) -> Result<()> {
        let _io = self.pinned_sessions_io.lock();
        apply_timestamped_id_mutation_locked(
            PINNED_SESSIONS_FILE,
            "pinned_at",
            "load_pinned_sessions",
            &[],
            ids,
        )
    }

    /// Retention-purge half of [`Self::set_hidden`].
    pub(crate) fn purge_hidden_ids(&self, ids: &[&str]) -> Result<()> {
        let _io = self.hidden_sessions_io.lock();
        apply_timestamped_id_mutation_locked(
            HIDDEN_SESSIONS_FILE,
            "hidden_at",
            "load_hidden_sessions",
            &[],
            ids,
        )
    }
}

/// Read-modify-write a plain `HashMap<String, T>` sidecar file (the
/// per-session model / mode maps): applies `mutate` to the durable content
/// and persists only when it reports a change. Like
/// [`apply_timestamped_id_mutation_locked`], this keeps entries written by other
/// processes after this one booted instead of reverting them with a stale
/// whole-map snapshot.
pub(crate) fn mutate_json_map_file<T, F>(file_name: &str, mutate: F) -> Result<()>
where
    T: serde::Serialize + serde::de::DeserializeOwned,
    F: FnOnce(&mut HashMap<String, T>) -> bool,
{
    mutate_json_file(file_name, mutate, |entries| entries.is_empty())
}

/// Same read-modify-write contract as [`mutate_json_map_file`] for the plain
/// id-list sidecar (`_multi_agent.json`): applies `mutate` to the durable
/// content and persists only when it reports a change.
pub(crate) fn mutate_json_list_file<F>(file_name: &str, mutate: F) -> Result<()>
where
    F: FnOnce(&mut Vec<String>) -> bool,
{
    mutate_json_file(file_name, mutate, |entries| entries.is_empty())
}

/// Shared core of [`mutate_json_map_file`] / [`mutate_json_list_file`]: read
/// the durable content (quarantine-then-refuse on corruption), apply `mutate`,
/// and persist only on a reported change (empty container deletes the file,
/// pretty JSON via `atomic_write_private`).
/// Round-9 minor: the shared tri-mode map's absence is normally authoritative
/// (the mutation path removes the file when its last entry goes away), but a
/// quarantined parse failure ALSO removes it — that absence is unknown state,
/// not a statement any writer made. `durable_mode_entry` consults this flag so
/// a post-quarantine NotFound falls back to the in-memory cache instead of
/// inventing an absence a headless Plan run would then "repair" by clearing
/// the session's durable mode (a widening when the resolved default is Yolo).
/// Process-level and one-way, same fault discipline as the pin reader's
/// absent-vs-unknown distinction: a stale boot map can only over-protect
/// until the next restart. Another process's quarantine is invisible here —
/// single-user desktop, accepted residual.
pub(crate) static SHARED_MODE_MAP_QUARANTINED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub(crate) fn shared_mode_map_file_name() -> &'static str {
    "_session_mode_states.json"
}

pub(crate) fn shared_mode_map_quarantined() -> bool {
    SHARED_MODE_MAP_QUARANTINED.load(std::sync::atomic::Ordering::Acquire)
}

fn mutate_json_file<C, F>(file_name: &str, mutate: F, is_empty: impl Fn(&C) -> bool) -> Result<()>
where
    C: Default + serde::Serialize + serde::de::DeserializeOwned,
    F: FnOnce(&mut C) -> bool,
{
    let file = crate::platform::paths::sessions_root().join(file_name);
    let mut entries: C = if file.exists() {
        let content =
            std::fs::read_to_string(&file).with_context(|| format!("read {file_name}"))?;
        serde_json::from_str(&content).map_err(|error| {
            // Quarantine-then-refuse (same contract as the timestamped-map
            // mutation loader): this mutation fails, the evidence survives,
            // and the next mutation starts from "absent" instead of staying
            // bricked by the corrupt bytes.
            let note = match crate::platform::filesystem::quarantine_corrupt_file(&file) {
                Ok(quarantine) => {
                    if file_name == shared_mode_map_file_name() {
                        SHARED_MODE_MAP_QUARANTINED
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                    format!("; corrupt bytes quarantined at {}", quarantine.display())
                }
                Err(quarantine_error) => format!("; quarantining failed ({quarantine_error})"),
            };
            anyhow::Error::new(error).context(format!("parse {file_name}{note}"))
        })?
    } else {
        C::default()
    };
    if !mutate(&mut entries) {
        return Ok(());
    }
    if is_empty(&entries) {
        return match std::fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(anyhow::Error::new(error).context(format!("remove {}", file.display())))
            }
        };
    }
    let json =
        serde_json::to_string_pretty(&entries).context(format!("serialize {file_name} failed"))?;
    crate::platform::filesystem::atomic_write_private(&file, json.as_bytes())
        .with_context(|| format!("persist {file_name} failed"))
}

/// Id-level mutation of `_session_models.json` (the per-session model
/// override map): upserts when `model_id` is `Some`, removes when `None`.
pub(crate) fn apply_session_model_mutation(id: &str, model_id: Option<&str>) -> Result<()> {
    mutate_json_map_file(SESSION_MODELS_FILE, |entries| match model_id {
        Some(mid) => entries.insert(id.to_string(), mid.to_string()).as_deref() != Some(mid),
        None => entries.remove(id).is_some(),
    })
    .context("persist per-session model bindings")
}

/// Batched remove half for `_session_models.json`: retention purges evict N
/// sessions at once, so the durable file is re-read and rewritten once for
/// the whole batch instead of once per id (mirroring the batched mode-map
/// mutation). The `_locked` suffix is the caller contract: the durable RMW
/// must run under the store's `session_models_io` mutex, or it interleaves
/// with `set_session_model_id`'s own RMW and the later write lands over the
/// earlier one's change.
pub(crate) fn remove_session_models_locked(ids: &[&str]) -> Result<()> {
    mutate_json_map_file::<String, _>(SESSION_MODELS_FILE, |entries| {
        let mut changed = false;
        for id in ids {
            changed |= entries.remove(*id).is_some();
        }
        changed
    })
}

/// Shared load core for the pinned / hidden sidecars. `None` = nothing to load
/// (missing / unreadable file or invalid shape, the latter logged with
/// `label` so the historical per-file diagnostics stay unchanged). Bare string
/// entries are re-stamped with the current time, matching the legacy format
/// that stored a plain id list.
fn load_timestamped_id_map(
    file_name: &str,
    ts_key: &str,
    label: &str,
) -> Option<HashMap<String, String>> {
    let file = crate::platform::paths::sessions_root().join(file_name);
    if !file.exists() {
        return None;
    }
    let content = match std::fs::read_to_string(&file) {
        Ok(c) => c,
        // The exists() gate above passed: an unreadable existing sidecar
        // must say so (silent skips are undebuggable, round-24 review
        // L06-F3). Fail direction unchanged (treated as absent).
        Err(e) => {
            eprintln!(
                "[sessions] {label} sidecar read failed ({}): {e}",
                file.display()
            );
            return None;
        }
    };
    parse_timestamped_id_map(&content, ts_key, label)
}

/// Parse half of [`load_timestamped_id_map`], shared with the mutation-path
/// loader so both sides agree on the accepted shapes.
fn parse_timestamped_id_map(
    content: &str,
    ts_key: &str,
    label: &str,
) -> Option<HashMap<String, String>> {
    match serde_json::from_str::<serde_json::Value>(content) {
        Ok(serde_json::Value::Array(items)) => {
            let mut parsed = HashMap::new();
            for item in items {
                match item {
                    serde_json::Value::String(id) => {
                        parsed.insert(id, Utc::now().to_rfc3339());
                    }
                    serde_json::Value::Object(mut obj) => {
                        let id = obj
                            .remove("id")
                            .and_then(|v| v.as_str().map(str::to_string));
                        let timestamp = obj
                            .remove(ts_key)
                            .and_then(|v| v.as_str().map(str::to_string))
                            .unwrap_or_else(|| Utc::now().to_rfc3339());
                        if let Some(id) = id {
                            parsed.insert(id, timestamp);
                        }
                    }
                    _ => {}
                }
            }
            if parsed.is_empty() {
                // A zero-id map — including the literal `[]` — is treated as
                // corrupt, not "no pins": reading it as empty would refuse
                // the mutation path's protection and silently widen the
                // retention eviction set on the sweep path. The save path
                // never writes `[]` (an empty map deletes the file), so a
                // `[]` on disk means a hand edit or a foreign writer; the
                // refusal quarantines it once and the next mutation rebuilds.
                eprintln!("[sessions] {label} failed: array carries no usable ids");
                return None;
            }
            Some(parsed)
        }
        Ok(_) => {
            eprintln!("[sessions] {label} failed: invalid shape");
            None
        }
        Err(e) => {
            eprintln!("[sessions] {label} failed: {e}");
            None
        }
    }
}

/// Mutation-path loader for the pinned / hidden sidecars. Unlike
/// [`load_timestamped_id_map`] — which degrades a torn/unreadable file to
/// `None` so retention sweeps can fall back to the boot-time map — a mutation
/// must distinguish "file absent" (start empty) from "file present but
/// unreadable/corrupt" (refuse): proceeding from an empty map and saving
/// would durably destroy every entry the file still holds, and the next sweep
/// would then enforce the narrowed file.
fn load_timestamped_id_map_for_mutation(
    file_name: &str,
    ts_key: &str,
    label: &str,
) -> Result<HashMap<String, String>> {
    let file = crate::platform::paths::sessions_root().join(file_name);
    if !file.exists() {
        return Ok(HashMap::new());
    }
    let content =
        std::fs::read_to_string(&file).with_context(|| format!("read {file_name} for mutation"))?;
    parse_timestamped_id_map(&content, ts_key, label)
        .ok_or_else(|| quarantine_corrupt_sidecar(&file, file_name))
}

/// Quarantine a corrupt sidecar file aside (platform helper: sub-second-
/// unique name, bytes preserved verbatim) and return the refusal error. The
/// current mutation fails, but the next one starts from "absent" instead of
/// being bricked by the corrupt bytes until someone deletes the file by
/// hand — the same quarantine-then-rebuild contract as the marketplace
/// consent file, without silently destroying the evidence.
fn quarantine_corrupt_sidecar(file: &std::path::Path, label: &str) -> anyhow::Error {
    let quarantined = crate::platform::filesystem::quarantine_corrupt_file(file)
        .map(|path| format!("; corrupt bytes quarantined at {}", path.display()))
        .unwrap_or_else(|error| format!("; quarantining failed ({error})"));
    anyhow::anyhow!(
        "{label} is unreadable or corrupt; refusing the id-level mutation to \
         protect the surviving entries{quarantined}"
    )
}

impl SessionStore {
    /// Fallback tail shared by both model-id readers: a session without an
    /// explicit override falls back to its scheduled profile's model, if any.
    fn scheduled_profile_model_id(&self, id: &str) -> Option<String> {
        self.scheduled_profile(id)
            .and_then(|profile| profile.model_id)
    }

    pub fn session_model_id(&self, id: &str) -> Option<String> {
        self.session_model_override(id)
            .or_else(|| self.scheduled_profile_model_id(id))
    }

    /// `session_model_id` resolved against the durable `_session_models.json`
    /// instead of the boot-time cache.
    ///
    /// This — not [`Self::session_model_id`]'s cache read — is what a failed
    /// run's model-pin restore must put back. The cache is this process's view
    /// from startup, so against a live GUI it goes stale the moment the user
    /// re-pins a model, and the restore would then write that stale value back
    /// over the newer pin — the same divergence [`Self::durable_mode_entry`]
    /// exists to prevent for modes, and with the same fallback shape: a parse
    /// or read failure falls to the cache (a stale answer still beats
    /// inventing an absence), while an absent file is authoritative because
    /// the save path removes the file exactly when the map empties.
    pub fn durable_session_model_id(&self, id: &str) -> Option<String> {
        let file = crate::platform::paths::sessions_root().join(SESSION_MODELS_FILE);
        let durable = match std::fs::read_to_string(&file) {
            Ok(content) => serde_json::from_str::<HashMap<String, String>>(&content)
                .ok()
                .and_then(|entries| entries.get(id).cloned()),
            // Absent is authoritative — the mutation path removes the file
            // when its last entry goes away.
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => self.session_models.read().get(id).cloned(),
        };
        durable.or_else(|| self.scheduled_profile_model_id(id))
    }

    pub fn session_model_override(&self, id: &str) -> Option<String> {
        self.session_models.read().get(id).cloned()
    }

    pub fn set_session_model_id(&self, id: &str, model_id: Option<String>) -> Result<()> {
        // Same io-mutex contract as the pin/hidden sidecars: the cache write
        // guard serializes this method against itself, but the retention
        // purge's batch removal RMWs the same file without this method's
        // cache guard — the file mutex is what keeps the two RMWs from
        // interleaving.
        let _io = self.session_models_io.lock();
        // The cache write guard is scoped to the switch, not held across the
        // durable RMW below (which reads the file, serializes, fsyncs and
        // renames). `session_model_override` is read on the chat send path, so
        // holding it across an fsync parks every send behind disk latency —
        // and it buys nothing: `session_models_io`, already held, is what
        // serializes this method against itself and against the purge.
        // Matches the scoping `set_pinned` / `set_hidden` already use.
        let (previous, desired) = {
            let mut models = self.session_models.write();
            let previous = models.get(id).cloned();
            match model_id {
                Some(mid) => {
                    models.insert(id.to_string(), mid);
                }
                None => {
                    models.remove(id);
                }
            }
            (previous, models.get(id).cloned())
        };
        if let Err(error) = apply_session_model_mutation(id, desired.as_deref()) {
            restore_cached_entry(&self.session_models, id, previous);
            return Err(error);
        }
        Ok(())
    }

    /// Whole-map save of the per-session model overrides. Only boot fixtures
    /// and tests should reach for this — production mutations go through
    /// [`Self::set_session_model_id`] / [`apply_session_model_mutation`] so
    /// entries persisted by another process after this one booted survive.
    #[cfg(test)]
    pub(crate) fn persist_session_models(models: &HashMap<String, String>) -> Result<()> {
        let file = crate::platform::paths::sessions_root().join(SESSION_MODELS_FILE);
        if models.is_empty() {
            return match std::fs::remove_file(&file) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error).with_context(|| format!("remove {}", file.display())),
            };
        }
        let payload =
            serde_json::to_vec_pretty(models).context("serialize per-session model bindings")?;
        crate::platform::filesystem::atomic_write_private(&file, &payload)
            .with_context(|| format!("persist per-session model bindings to {}", file.display()))
    }

    /// Test-only: whole-map rewrite without the io mutex — see
    /// [`Self::save_pinned_sessions`].
    #[cfg(test)]
    pub fn save_session_models(&self) {
        if let Err(error) = Self::persist_session_models(&self.session_models.read()) {
            eprintln!("[sessions] save_session_models failed: {error:#}");
        }
    }

    pub fn load_session_models(&self) {
        let file = crate::platform::paths::sessions_root().join(SESSION_MODELS_FILE);
        if !file.exists() {
            return;
        }
        let content = match std::fs::read_to_string(&file) {
            Ok(c) => c,
            // The exists() gate above passed: an unreadable existing
            // sidecar must say so (silent skips are undebuggable,
            // round-24 review L06-F3). Fail direction unchanged.
            Err(e) => {
                eprintln!(
                    "[sessions] load_session_models read failed ({}): {e}",
                    file.display()
                );
                return;
            }
        };
        match serde_json::from_str::<HashMap<String, String>>(&content) {
            Ok(map) => {
                *self.session_models.write() = map;
            }
            Err(e) => eprintln!("[sessions] load_session_models failed: {e}"),
        }
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned_sessions.read().contains_key(id)
    }

    pub fn pinned_at(&self, id: &str) -> Option<String> {
        self.pinned_sessions.read().get(id).cloned()
    }

    /// Pins or unpins the session, durably.
    ///
    /// Returns the persist failure rather than only logging it: the caller is
    /// a user action with an optimistic UI, and a governance write the user
    /// can see take effect and then silently revert on the next read is
    /// indistinguishable from a bug. Same contract as
    /// [`SessionStore::set_session_model_id`] and `set_mode_and_persist`.
    /// The in-memory cache is rolled back either way.
    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<()> {
        // One critical section for the cache switch, the durable id-level
        // RMW and the compensated rollback: without the io mutex two
        // concurrent mutators (or the retention purge) interleave their file
        // RMWs and the later write lands over the earlier one's change.
        let _io = self.pinned_sessions_io.lock();
        let timestamp = Utc::now().to_rfc3339();
        let previous = self.pinned_sessions.read().get(id).cloned();
        {
            let mut pins = self.pinned_sessions.write();
            if pinned {
                pins.insert(id.to_string(), timestamp.clone());
            } else {
                pins.remove(id);
            }
        }
        let (upserts, removes): (&[(&str, String)], &[&str]) = if pinned {
            (&[(id, timestamp.clone())], &[])
        } else {
            (&[], &[id])
        };
        let result = apply_timestamped_id_mutation_locked(
            PINNED_SESSIONS_FILE,
            "pinned_at",
            "load_pinned_sessions",
            upserts,
            removes,
        );
        if let Err(error) = result {
            // Roll the in-memory cache back to the durable state: the file is
            // the cross-process truth and a refused/failed persist must not
            // leave this process's snapshot claiming a state the file does
            // not hold (same contract as `set_session_model_id`).
            restore_cached_entry(&self.pinned_sessions, id, previous);
            // Session ids stay out of the context: the failing sidecar
            // file, named in the error chain, identifies the write.
            return Err(error).context("persist pin state");
        }
        // A successful unpin puts the session back into the population the
        // retention budgets count, which can push the counted history over a
        // cap with no record added. The next ordinary save must reconcile
        // even inside the sweep-throttle interval; a failed persist rolled
        // back above and leaves the throttle untouched.
        if !pinned {
            self.mark_retention_reconciliation_due();
        }
        Ok(())
    }

    /// Test-only: rewrites the whole file from this process's in-memory map
    /// without the pin io mutex — the stale-snapshot revert the id-level
    /// mutations exist to prevent. Production pin writes go through
    /// [`Self::set_pinned`].
    #[cfg(test)]
    pub fn save_pinned_sessions(&self) {
        let pins = self.pinned_sessions.read();
        save_timestamped_id_map(&pins, PINNED_SESSIONS_FILE, "pinned_at");
    }

    pub fn load_pinned_sessions(&self) {
        let file = crate::platform::paths::sessions_root().join(PINNED_SESSIONS_FILE);
        // Absent counts as loaded: the save path deletes the file exactly when
        // the map empties, so "no file" really is "no pins". Only a file that
        // is present and unusable leaves the boot map unknown rather than
        // empty — see `pinned_sessions_loaded`.
        let absent = !file.exists();
        if let Some(pins) =
            load_timestamped_id_map(PINNED_SESSIONS_FILE, "pinned_at", "load_pinned_sessions")
        {
            *self.pinned_sessions.write() = pins;
            self.pinned_sessions_loaded
                .store(true, std::sync::atomic::Ordering::Relaxed);
        } else if absent {
            self.pinned_sessions_loaded
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Durable pin protection for a retention sweep: the pin file is the
    /// cross-process truth, so the sweep re-reads it instead of trusting the
    /// map loaded at boot — a GUI pin made after this process started must
    /// still protect the session from this process's sweep.
    ///
    /// `None` means the exemption set is *unknown*: the file is absent,
    /// unreadable, or unparseable in a state this process cannot attribute
    /// to a legitimate save, and the boot-time load failed the same way, so
    /// the in-memory map is empty because of the fault rather than because
    /// there are no pins. Falling back to it there would hand the sweep an
    /// empty exemption set and delete every pinned session, so the caller
    /// must refuse to evict instead. When the boot load did succeed the map
    /// is a trustworthy subset (the file broke or was quarantined after
    /// boot) and is returned — a subset can only narrow the eviction set,
    /// never widen it.
    ///
    /// Absence deliberately gets no special case. The save path removes the
    /// file exactly when the in-memory map empties, so for a save-produced
    /// absence the fallback returns that same empty map — but quarantine is
    /// a second remover (a mutation against an unusable file moves it
    /// aside), and after a quarantine the truth is unknown, not empty.
    /// Distinguishing the producers from the outside is impossible, so
    /// absence inherits the fault discipline; the cost is that a stale boot
    /// map can over-protect a session another process legitimately unpinned
    /// until this process next mutates or restarts (the safe direction).
    /// Round-40 review: `pub` for the pinvou-cli sessions family — the CLI
    /// archive's half-landed guard must consult the DURABLE registry (a pin
    /// the desktop app wrote after the CLI booted is invisible to the
    /// in-memory cache, which is also what a failed pin-clear rolls back
    /// to), the same reader retention's sweep uses.
    pub fn durable_pinned_sessions(&self) -> Option<std::collections::HashSet<String>> {
        let file = crate::platform::paths::sessions_root().join(PINNED_SESSIONS_FILE);
        let parsed = std::fs::read_to_string(&file).ok().and_then(|content| {
            parse_timestamped_id_map(&content, "pinned_at", "load_pinned_sessions")
        });
        if let Some(pins) = parsed {
            return Some(pins.into_keys().collect());
        }
        if self
            .pinned_sessions_loaded
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Some(self.pinned_sessions.read().keys().cloned().collect());
        }
        None
    }

    pub fn is_hidden(&self, id: &str) -> bool {
        self.hidden_sessions.read().contains_key(id)
    }

    pub fn hidden_at(&self, id: &str) -> Option<String> {
        self.hidden_sessions.read().get(id).cloned()
    }

    /// Archives or un-archives the session, durably. Reports the persist
    /// failure for the same reason as [`SessionStore::set_pinned`].
    ///
    /// Round-34 P1-3 (PR #1025 review): the archive direction persists the
    /// hidden protection BEFORE clearing the pin. The pre-fix order (unpin →
    /// persist hidden) meant a hidden-index write failure left the session
    /// with NEITHER durable exemption — the pin removal had already landed
    /// while the hidden flag rolled back with the failed write — so the
    /// immediate retention reconciliation (both orchestrators run one after
    /// an archive) deleted the original conversation at the cap. Persisting
    /// protection first keeps every failure fully exempt (the pin is still
    /// on disk), making the refusal a clean retryable no-op; only after the
    /// hidden flag is durably recorded does the best-effort pin clear run,
    /// where a failed clear leaves the harmless "hidden + pinned" shape the
    /// callers' durable pin verification already reports.
    pub fn set_hidden(&self, id: &str, hidden: bool) -> Result<()> {
        // Same single-critical-section contract as `set_pinned` (its own io
        // mutex; the nested `set_pinned` below takes the pin mutex, never the
        // reverse, so the ordering is acyclic).
        let _io = self.hidden_sessions_io.lock();
        let timestamp = Utc::now().to_rfc3339();
        let previous = self.hidden_sessions.read().get(id).cloned();
        {
            let mut hidden_sessions = self.hidden_sessions.write();
            if hidden {
                hidden_sessions.insert(id.to_string(), timestamp.clone());
            } else {
                hidden_sessions.remove(id);
            }
        }
        let (upserts, removes): (&[(&str, String)], &[&str]) = if hidden {
            (&[(id, timestamp.clone())], &[])
        } else {
            (&[], &[id])
        };
        let result = apply_timestamped_id_mutation_locked(
            HIDDEN_SESSIONS_FILE,
            "hidden_at",
            "load_hidden_sessions",
            upserts,
            removes,
        );
        if let Err(error) = result {
            // Roll the hidden-cache entry back (same durable-truth contract
            // as `set_pinned`). P1-3: no side effect has run yet — the pin
            // is untouched, so the session keeps its durable pin exemption
            // and the caller's retry starts from the exact prior state.
            restore_cached_entry(&self.hidden_sessions, id, previous);
            return Err(error).context("persist hidden state");
        }
        if hidden {
            // Best-effort, AFTER the protection landed (P1-3): hiding is the
            // user's stated direction and a session that stays pinned is
            // still hidden. Its own persist failure is already reported on
            // its own channel.
            if let Err(error) = self.set_pinned(id, false) {
                eprintln!("[sessions] clearing the pin while archiving failed: {error:#}");
            }
        }
        Ok(())
    }

    /// Test-only: whole-map rewrite without the io mutex — see
    /// [`Self::save_pinned_sessions`].
    #[cfg(test)]
    pub fn save_hidden_sessions(&self) {
        let hidden_sessions = self.hidden_sessions.read();
        save_timestamped_id_map(&hidden_sessions, HIDDEN_SESSIONS_FILE, "hidden_at");
    }

    pub fn load_hidden_sessions(&self) {
        let file = crate::platform::paths::sessions_root().join(HIDDEN_SESSIONS_FILE);
        // Absent counts as loaded: the save path deletes the file exactly when
        // the map empties, so "no file" really is "no archives". Only a file
        // that is present and unusable leaves the boot map unknown rather than
        // empty — see `hidden_sessions_loaded` (same discipline as
        // `pinned_sessions_loaded` behind the retention fail-safe).
        let absent = !file.exists();
        if let Some(hidden_sessions) =
            load_timestamped_id_map(HIDDEN_SESSIONS_FILE, "hidden_at", "load_hidden_sessions")
        {
            *self.hidden_sessions.write() = hidden_sessions;
            self.hidden_sessions_loaded
                .store(true, std::sync::atomic::Ordering::Relaxed);
        } else if absent {
            self.hidden_sessions_loaded
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Durable archive protection for a retention sweep: the hidden sidecar is
    /// the cross-process truth, so the sweep re-reads it instead of trusting
    /// the map loaded at boot — an archive another process (or an earlier
    /// archive command) persisted must still exempt the session. The
    /// `Option`/boot-map fallback contract is byte-for-byte the
    /// [`Self::durable_pinned_sessions`] one: `None` means the exemption set
    /// is *unknown* and the caller must refuse to evict.
    pub fn durable_hidden_sessions(&self) -> Option<std::collections::HashSet<String>> {
        let file = crate::platform::paths::sessions_root().join(HIDDEN_SESSIONS_FILE);
        let parsed = std::fs::read_to_string(&file).ok().and_then(|content| {
            parse_timestamped_id_map(&content, "hidden_at", "load_hidden_sessions")
        });
        if let Some(hidden) = parsed {
            return Some(hidden.into_keys().collect());
        }
        if self
            .hidden_sessions_loaded
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Some(self.hidden_sessions.read().keys().cloned().collect());
        }
        None
    }
}
