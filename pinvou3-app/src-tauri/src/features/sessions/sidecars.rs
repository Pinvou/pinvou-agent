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
use std::sync::OnceLock;

/// Process-wide latch so the shapeless-entry diagnostic prints once instead
/// of once per parse (the parse runs on every durable read and RMW).
static SHAPELESS_ENTRY_WARNED: OnceLock<std::sync::atomic::AtomicBool> = OnceLock::new();

use super::SessionStore;
use crate::platform::prefs::ModelSelectionRef;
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

/// Per-session model binding: typed selection (legacy plain-string values
/// deserialize via `ModelSelectionRef`'s compat layer).
type StoredModelBinding = ModelSelectionRef;

/// Durable `_session_models.json` content, split into what this build can
/// decode and what it must carry through untouched.
#[derive(Debug, Default)]
struct SessionModelsFile {
    /// Every entry this build resolved to a [`ModelSelectionRef`].
    decoded: HashMap<String, StoredModelBinding>,
    /// Entries whose on-disk shape must be written back verbatim: an unknown
    /// `source` (the closed-source `ACCOUNT_PLATFORM`, see
    /// `platform/prefs/mod.rs`), or a shape carrying no saved-model id at
    /// all. Rewriting them as `LOCAL_CONFIG` would downgrade their
    /// provenance, and dropping them would lose the binding.
    preserved: serde_json::Map<String, serde_json::Value>,
    /// At least one entry was a legacy bare saved-model id, so the file is
    /// not in the shape this build writes and a load-time rewrite normalizes
    /// it (the pre-existing migration).
    needs_normalization: bool,
}

/// Decode one `_session_models.json` value.
///
/// Two shapes must survive here instead of failing the whole file: the
/// legacy bare saved-model id, and a tagged object whose `source` this build
/// does not know. A whole-file `HashMap<String, ModelSelectionRef>` decode
/// turns either into a parse error, and the mutation loader answers a parse
/// error by quarantining the file — taking every other session's binding
/// with it, unrecoverably. An object with no `saved_model_id` is left
/// undecoded rather than guessed at, and preserved verbatim by the writer.
fn decode_model_binding(value: &serde_json::Value) -> Option<StoredModelBinding> {
    match value {
        serde_json::Value::String(saved_model_id) => {
            Some(ModelSelectionRef::local(saved_model_id.clone()))
        }
        serde_json::Value::Object(fields) => fields
            .get("saved_model_id")
            .and_then(serde_json::Value::as_str)
            .map(ModelSelectionRef::local),
        _ => None,
    }
}

/// Parse `_session_models.json` leniently, entry by entry. Only content
/// that is not a JSON object is an error, which keeps the
/// quarantine-then-refuse contract for real corruption.
fn parse_session_models(content: &str) -> Result<SessionModelsFile, serde_json::Error> {
    let serde_json::Value::Object(entries) = serde_json::from_str::<serde_json::Value>(content)?
    else {
        return Err(serde::de::Error::custom(format!(
            "{SESSION_MODELS_FILE} is not a JSON object"
        )));
    };
    let mut parsed = SessionModelsFile::default();
    for (id, entry) in entries {
        let canonical = matches!(
            &entry,
            serde_json::Value::Object(fields)
                if fields.get("source").and_then(serde_json::Value::as_str)
                    == Some("LOCAL_CONFIG")
        );
        match decode_model_binding(&entry) {
            Some(selection) => {
                if matches!(&entry, serde_json::Value::String(_)) {
                    parsed.needs_normalization = true;
                } else if !canonical {
                    // 未知 source：解出 id 供本构建使用，但磁盘形状原样保留，
                    // 不把来源降级写成 LOCAL_CONFIG。
                    parsed.preserved.insert(id.clone(), entry);
                }
                parsed.decoded.insert(id, selection);
            }
            None => {
                // parse_session_models runs on every durable read and every
                // mutation RMW, so this diagnostic must not re-print per
                // call: one line per process is enough to notice a
                // shapeless entry, the file itself keeps it verbatim.
                if !SHAPELESS_ENTRY_WARNED
                    .get_or_init(|| std::sync::atomic::AtomicBool::new(false))
                    .swap(true, std::sync::atomic::Ordering::Relaxed)
                {
                    eprintln!(
                        "[sessions] {SESSION_MODELS_FILE}: entry kept verbatim, \
                         no saved_model_id to decode (further occurrences silenced)"
                    );
                }
                parsed.preserved.insert(id, entry);
            }
        }
    }
    Ok(parsed)
}

/// Persist the decoded bindings plus every entry whose shape must survive
/// untouched, sorted by id so a rewrite is deterministic. An empty result
/// deletes the file, matching the save path's "empty map removes the file".
fn write_session_models_file(
    file: &std::path::Path,
    decoded: &HashMap<String, StoredModelBinding>,
    preserved: &serde_json::Map<String, serde_json::Value>,
) -> Result<()> {
    let mut ids: Vec<&String> = decoded.keys().chain(preserved.keys()).collect();
    ids.sort();
    ids.dedup();
    let mut out = serde_json::Map::new();
    for id in ids {
        let entry = if let Some(raw) = preserved.get(id) {
            raw.clone()
        } else if let Some(selection) = decoded.get(id) {
            serde_json::to_value(selection).context("serialize per-session model bindings")?
        } else {
            continue;
        };
        out.insert(id.clone(), entry);
    }
    if out.is_empty() {
        return match std::fs::remove_file(file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(anyhow::Error::new(error).context(format!("remove {}", file.display())))
            }
        };
    }
    let json = serde_json::to_string_pretty(&serde_json::Value::Object(out))
        .context("serialize per-session model bindings")?;
    crate::platform::filesystem::atomic_write_private(file, json.as_bytes())
        .with_context(|| format!("persist {SESSION_MODELS_FILE} failed"))
}

/// Read-modify-write `_session_models.json` through the lenient parse: a
/// legacy bare string or an unknown `source` keeps its binding instead of
/// quarantining the whole file, and only real corruption is refused.
fn mutate_session_models_file_at<F>(file: &std::path::Path, mutate: F) -> Result<()>
where
    F: FnOnce(
        &mut HashMap<String, StoredModelBinding>,
        &mut serde_json::Map<String, serde_json::Value>,
    ) -> bool,
{
    let mut parsed = if file.exists() {
        let content =
            std::fs::read_to_string(file).with_context(|| format!("read {SESSION_MODELS_FILE}"))?;
        parse_session_models(&content).map_err(|error| {
            // Quarantine-then-refuse, same contract as `mutate_json_file`:
            // only content that is not a JSON object reaches here now.
            let note = match crate::platform::filesystem::quarantine_corrupt_file(file) {
                Ok(quarantine) => {
                    format!("; corrupt bytes quarantined at {}", quarantine.display())
                }
                Err(quarantine_error) => format!("; quarantining failed ({quarantine_error})"),
            };
            anyhow::Error::new(error).context(format!("parse {SESSION_MODELS_FILE}{note}"))
        })?
    } else {
        SessionModelsFile::default()
    };
    // Snapshot before the mutation: a binding this mutation changes must
    // lose its verbatim shape (and a removed one must leave the file), while
    // everything else keeps the shape another build wrote. Callers removing
    // specific ids also strip shapeless `preserved` entries for those ids
    // explicitly, since a shapeless entry never appears in `decoded` and the
    // `None == None` retain check below would otherwise keep it forever.
    let before = parsed.decoded.clone();
    if !mutate(&mut parsed.decoded, &mut parsed.preserved) {
        return Ok(());
    }
    parsed
        .preserved
        .retain(|id, _| parsed.decoded.get(id) == before.get(id));
    write_session_models_file(file, &parsed.decoded, &parsed.preserved)
}

fn mutate_session_models_file<F>(mutate: F) -> Result<()>
where
    F: FnOnce(
        &mut HashMap<String, StoredModelBinding>,
        &mut serde_json::Map<String, serde_json::Value>,
    ) -> bool,
{
    let file = crate::platform::paths::sessions_root().join(SESSION_MODELS_FILE);
    mutate_session_models_file_at(&file, mutate)
}

pub(crate) fn apply_session_model_ref_mutation(
    id: &str,
    model_ref: Option<&ModelSelectionRef>,
) -> Result<()> {
    mutate_session_models_file(|entries, preserved| match model_ref {
        Some(selection) => {
            entries.insert(id.to_string(), selection.clone()).as_ref() != Some(selection)
        }
        None => {
            let removed_decoded = entries.remove(id).is_some();
            let removed_preserved = preserved.remove(id).is_some();
            removed_decoded || removed_preserved
        }
    })
    .context("persist per-session model bindings")
}

/// Retention removes only the requested bindings (decoded or shapeless
/// preserved), preserving other provenance and unrequested entries.
pub(crate) fn remove_session_models_locked(ids: &[&str]) -> Result<()> {
    mutate_session_models_file(|entries, preserved| {
        let mut changed = false;
        for id in ids {
            let removed_decoded = entries.remove(*id).is_some();
            let removed_preserved = preserved.remove(*id).is_some();
            changed |= removed_decoded || removed_preserved;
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
        self.session_model_ref(id)
            .map(|selection| selection.runtime_saved_model_id().to_string())
    }

    /// 只读取用户在对话输入栏里选择的模型，不包含定时运行创建时的模型回退。
    pub fn session_model_override(&self, id: &str) -> Option<String> {
        self.session_model_ref_override(id)
            .map(|selection| selection.runtime_saved_model_id().to_string())
    }

    /// Source-aware selection shown by the composer. Scheduled sessions fall
    /// back to the immutable local model captured by their run profile.
    pub fn session_model_ref(&self, id: &str) -> Option<ModelSelectionRef> {
        self.session_model_ref_override(id).or_else(|| {
            self.scheduled_profile_model_id(id)
                .map(ModelSelectionRef::local)
        })
    }

    pub fn session_model_ref_override(&self, id: &str) -> Option<ModelSelectionRef> {
        self.session_models.read().get(id).cloned()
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
    pub fn durable_session_model_ref(&self, id: &str) -> Option<ModelSelectionRef> {
        // The io mutex spans the writers' whole read→fsync→rename RMW
        // (`set_session_model_ref`, the retention purge's batch removal), so
        // reading without it can observe the pre-write file mid-window and
        // answer the restore with a pin the user has already replaced —
        // exactly the stale-restore divergence this reader exists to prevent.
        // Nothing under this call re-locks the mutex, so taking it here is
        // safe (see `scheduled_profile_model_id` → `scheduled_profiles.read()`).
        let _io = self.session_models_io.lock();
        let file = crate::platform::paths::sessions_root().join(SESSION_MODELS_FILE);
        let durable = match std::fs::read_to_string(&file) {
            Ok(content) => match parse_session_models(&content) {
                Ok(parsed) => parsed.decoded.get(id).cloned(),
                // A parse failure falls to the cache rather than reporting
                // an absence the file does not actually state — the same
                // fallback `durable_mode_entry` uses for its corrupt-file
                // read.
                Err(_) => self.session_models.read().get(id).cloned(),
            },
            // Absent is authoritative — the mutation path removes the file
            // when its last entry goes away.
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(_) => self.session_models.read().get(id).cloned(),
        };
        durable.or_else(|| {
            self.scheduled_profile_model_id(id)
                .map(ModelSelectionRef::local)
        })
    }

    pub fn durable_session_model_id(&self, id: &str) -> Option<String> {
        self.durable_session_model_ref(id)
            .map(|selection| selection.runtime_saved_model_id().to_string())
    }

    /// 设/清该 session 的模型 id 并落盘。`None` = 清除(回退全局默认)。
    pub fn set_session_model_id(&self, id: &str, model_id: Option<String>) -> Result<()> {
        self.set_session_model_ref(id, model_id.map(ModelSelectionRef::local))
    }

    /// Set/clear a typed session selection transactionally. `None` restores
    /// the global default for ordinary sessions.
    pub fn set_session_model_ref(
        &self,
        id: &str,
        model_ref: Option<ModelSelectionRef>,
    ) -> Result<()> {
        // Same io-mutex contract as the pin/hidden sidecars: the cache write
        // guard serializes this method against itself, but the retention
        // purge's batch removal RMWs the same file without this method's
        // cache guard — the file mutex is what keeps the two RMWs from
        // interleaving.
        let _io = self.session_models_io.lock();
        // The cache write guard is scoped to the switch, not held across the
        // durable RMW below (which reads the file, serializes, fsyncs and
        // renames). `session_model_ref_override` is read on the chat send
        // path, so
        // holding it across an fsync parks every send behind disk latency —
        // and it buys nothing: `session_models_io`, already held, is what
        // serializes this method against itself and against the purge.
        // Matches the scoping `set_pinned` / `set_hidden` already use.
        let (previous, desired) = {
            let mut models = self.session_models.write();
            let previous = models.get(id).cloned();
            match model_ref {
                Some(selection) => {
                    models.insert(id.to_string(), selection);
                }
                None => {
                    models.remove(id);
                }
            }
            (previous, models.get(id).cloned())
        };
        if let Err(error) = apply_session_model_ref_mutation(id, desired.as_ref()) {
            let mut models = self.session_models.write();
            match previous {
                Some(previous) => {
                    models.insert(id.to_string(), previous);
                }
                None => {
                    models.remove(id);
                }
            }
            return Err(error);
        }
        Ok(())
    }

    /// Whole-map save of the per-session model overrides. Boot-time format
    /// migrations and tests use this path; interactive and retention
    /// mutations use the id-level helpers so concurrent entries survive.
    // 整表覆盖会丢未知 source/畸形条目（load 侧的迁移写回特意走
    // write_session_models_file）；本文件唯一的调用方 save_session_models
    // 仅测试使用，两个面一并挂测试门（round-9 审）。
    #[cfg(test)]
    pub(crate) fn persist_session_models(
        models: &HashMap<String, ModelSelectionRef>,
    ) -> Result<()> {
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

    /// 整表覆盖保存：仅测试使用（生产写回走 write_session_models_file 的
    /// 无损形态，见 load_session_models 的迁移臂）。
    #[cfg(test)]
    pub fn save_session_models(&self) {
        let _io = self.session_models_io.lock();
        if let Err(error) = Self::persist_session_models(&self.session_models.read()) {
            eprintln!("[sessions] save_session_models failed: {error:#}");
        }
    }

    /// 启动时从磁盘恢复 per-session 模型绑定。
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
        match parse_session_models(&content) {
            Ok(SessionModelsFile {
                decoded,
                preserved,
                needs_normalization,
            }) => {
                *self.session_models.write() = decoded;
                if needs_normalization {
                    // 迁移写回必须带上无法解码/未知 source 的条目：整表覆盖
                    // （save_session_models）会把它们丢掉。
                    let _io = self.session_models_io.lock();
                    if let Err(error) =
                        write_session_models_file(&file, &self.session_models.read(), &preserved)
                    {
                        eprintln!("[sessions] save_session_models failed: {error:#}");
                    }
                }
            }
            Err(e) => eprintln!("[sessions] load_session_models failed: {e}"),
        }
    }

    // ===================== 历史对话置顶 =====================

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
        // round-11 审：与 durable_session_model_ref / durable_mode_entry 同一
        // 修复类——读者持 per-file io mutex，避免读到 set_pinned 的
        // read→fsync→rename 窗口内的改前文件。保留判定由 retention sweep
        // 消费（pin = keep-forever），读到陈旧集会让 sweep 淘汰用户刚钉的
        // 会话，丢失方向不可恢复。
        let _io = self.pinned_sessions_io.lock();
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
        if hidden {
            // Best-effort: hiding is the user's stated direction and a
            // session that stays pinned is still hidden. Its own persist
            // failure is already reported on its own channel.
            if let Err(error) = self.set_pinned(id, false) {
                eprintln!("[sessions] clearing the pin while archiving failed: {error:#}");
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
            // as `set_pinned`). The pin-clearing side effect above is
            // intentional and kept: hiding is the user's stated direction,
            // and a session that failed to hide stays unpinned either way.
            restore_cached_entry(&self.hidden_sessions, id, previous);
            return Err(error).context("persist hidden state");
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
        if let Some(hidden_sessions) =
            load_timestamped_id_map(HIDDEN_SESSIONS_FILE, "hidden_at", "load_hidden_sessions")
        {
            *self.hidden_sessions.write() = hidden_sessions;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A legacy bare saved-model id and a closed-source `ACCOUNT_PLATFORM`
    /// entry must both decode, and neither may fail the whole file: the
    /// strict `HashMap<String, ModelSelectionRef>` decode would.
    #[test]
    fn lenient_parse_keeps_legacy_strings_and_unknown_sources() {
        let content = r#"{
            "legacy": "model-a",
            "current": {"source": "LOCAL_CONFIG", "saved_model_id": "model-b"},
            "closed": {"source": "ACCOUNT_PLATFORM", "saved_model_id": "model-c"},
            "shapeless": {"source": "ACCOUNT_PLATFORM"}
        }"#;

        let parsed = parse_session_models(content).expect("no whole-file parse error");

        assert_eq!(parsed.decoded.len(), 3);
        assert_eq!(
            parsed.decoded["legacy"],
            ModelSelectionRef::local("model-a")
        );
        assert_eq!(
            parsed.decoded["current"],
            ModelSelectionRef::local("model-b")
        );
        assert_eq!(
            parsed.decoded["closed"],
            ModelSelectionRef::local("model-c")
        );
        assert!(parsed.needs_normalization);
        // 未知 source 与无 id 的条目原样保留；规范形状与裸串可被规范化。
        assert!(parsed.preserved.contains_key("closed"));
        assert!(parsed.preserved.contains_key("shapeless"));
        assert!(!parsed.preserved.contains_key("current"));
        assert!(!parsed.preserved.contains_key("legacy"));
    }

    /// The mutation path must not quarantine a file whose entries it cannot
    /// fully decode: the surviving bindings stay usable and the unknown
    /// shapes stay on disk.
    #[test]
    fn model_sidecar_mutation_preserves_instead_of_quarantining() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SESSION_MODELS_FILE);
        std::fs::write(
            &file,
            r#"{"legacy":"model-a","closed":{"source":"ACCOUNT_PLATFORM","saved_model_id":"model-c"},"shapeless":{"source":"ACCOUNT_PLATFORM"}}"#,
        )
        .unwrap();

        mutate_session_models_file_at(&file, |entries, _preserved| {
            entries
                .insert("fresh".to_string(), ModelSelectionRef::local("model-d"))
                .is_none()
        })
        .expect("a legacy / unknown-source file must not be refused");

        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(written["legacy"]["saved_model_id"], "model-a");
        assert_eq!(written["fresh"]["saved_model_id"], "model-d");
        assert_eq!(written["closed"]["source"], "ACCOUNT_PLATFORM");
        assert_eq!(written["closed"]["saved_model_id"], "model-c");
        assert_eq!(written["shapeless"]["source"], "ACCOUNT_PLATFORM");

        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names.len(),
            1,
            "the file must not be quarantined aside: {names:?}"
        );
    }

    /// Real corruption keeps the quarantine-then-refuse contract.
    #[test]
    fn corrupt_model_sidecar_still_refuses_the_mutation() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(SESSION_MODELS_FILE);
        std::fs::write(&file, "not json").unwrap();

        assert!(mutate_session_models_file_at(&file, |_, _| true).is_err());
    }
}
