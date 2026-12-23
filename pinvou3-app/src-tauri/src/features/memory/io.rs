//! 实体存储读写：5 个 JSONL store（recent_work / current_focus / recent_activity /
//! pending / never）+ 2 个目录 store（work_context / preferences）+ profile 单文件。
//!
//! 抽离自 `mod.rs`。每个 store 的 load/upsert/archive/delete/normalize/compact/write
//! 逻辑保持原样；`pub` 入口对外不变，`*_unlocked` helper 在本模块内复用，过期归档与
//! 确认物化等跨 store 检查也集中在此。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{DateTime, Duration, Utc};
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::Value;

use crate::platform::{paths, prefs::UserPrefs};

use super::types::{
    CURRENT_FOCUS_ACTIVE_MAX_STORED, CURRENT_FOCUS_DEFAULT_TTL_DAYS, MemoryProfile,
    MemorySuggestion, MemoryTextPatch, MemoryWriteEvent, NEVER_MEMORY_MAX_STORED, NeverMemoryItem,
    PENDING_MEMORY_ACTIVE_MAX_STORED, PENDING_MEMORY_RESOLVED_MAX_STORED, PENDING_STATUS_CONFIRMED,
    PENDING_STATUS_IGNORED, PENDING_STATUS_PENDING, PROFILE_VERSION, PendingMemoryItem,
    PreferenceFile, ProfilePatch, RECENT_ACTIVITY_ACTIVE_MAX_STORED,
    RECENT_ACTIVITY_DEFAULT_TTL_DAYS, RECENT_WORK_ACTIVE_MAX_STORED,
    RECENT_WORK_ARCHIVED_MAX_STORED, RECENT_WORK_DEFAULT_TTL_DAYS, RecentWorkItem, RecentWorkPatch,
    RuntimeMemorySnapshot, TIMED_MEMORY_ARCHIVED_MAX_STORED, TIMED_MEMORY_MAX_TTL_DAYS,
    TimedMemoryItem, TopicMigrationJournal, TopicMutation, TopicRead, TopicReconciliation,
    TurnMemoryCapture, WorkContextFile, looks_like_profile_preference_text,
    newest_never_memory_cmp, newest_pending_memory_cmp, normalize_preference_topic,
    normalize_profile_label, normalize_timed_memory_kind, normalize_timed_memory_topic,
    normalize_work_context_topic, profile_label_would_be_wiped,
};
use super::util::{
    clean_candidate_sentence, clean_id, clean_scalar, clean_text, contains_memory_block_marker,
    file_lifecycle_lock, invalid_data, json_lines_are_valid, looks_sensitive,
    looks_sensitive_or_task_like, parse_time, read_text_recovering, read_text_recovering_unlocked,
    recover_directory_json_files_unlocked, stable_id_from_text, stable_id_with_prefix,
    write_json_atomic, write_json_atomic_unlocked, write_text_atomic,
};

pub(super) fn write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// `cleanup_warning` 会随成功负载进入手机可读的命令响应
/// （`update_memory_preference` / `update_work_context_memory` /
/// `get_memory_overview` 均在 Web 访问策略内），因此警告里的宿主路径必须
/// 脱敏：存储根前缀折叠为 `~/.pinvou3`，文件名与错误文本保留，桌面端诊断
/// 不受影响，绝对路径不跨 relay。同一策略也用于随成功负载出站的
/// `snapshot_path` / `runtime_path` 展示字段（内容仅作展示，无回读消费方）。
/// Round-5 复审:委托平台共享的 `redact_storage_prefix`(remote_control
/// 管理器同一实现),不再维护第三份平行脱敏实现。
pub(crate) fn display_redacted(path: &Path) -> String {
    paths::redact_storage_prefix(&path.display().to_string())
}

/// Stored-text caps per store, shared by the write path (which re-cleans every
/// incoming text) and by organize validation (which must validate against the
/// same cap so a passing action is not silently truncated when stored).
///
/// `WORK_CONTEXT_TEXT_MAX_CHARS` is re-exported from `features::memory` for
/// the CLI's `memory add` verification: comparing against a locally
/// duplicated cap would re-create the false `memory_add_not_materialized`
/// failure the shared normalization fixed if the cap ever changes.
pub const PREFERENCE_TEXT_MAX_CHARS: usize = 120;
pub const WORK_CONTEXT_TEXT_MAX_CHARS: usize = 160;
pub const TIMED_TEXT_MAX_CHARS: usize = 180;

/// The pending-queue content cap applied by `pending_item_from_suggestion`.
/// `pub` + re-exported from `features::memory` for the CLI's add/never
/// lanes: they must measure the submitted text against the cap the store
/// really applies, so a local literal would silently mis-report the
/// truncation disclosure whenever the cap changes.
pub const PENDING_CONTENT_MAX_CHARS: usize = 120;

/// The never-store reason cap `never_pending_memory` applies via
/// `clean_text(reason, NEVER_REASON_MAX_CHARS)`; re-exported for the CLI's
/// `pending never` truncation disclosure for the same reason.
pub const NEVER_REASON_MAX_CHARS: usize = 80;

pub(super) fn turn_capture_store() -> &'static Mutex<BTreeMap<String, TurnMemoryCapture>> {
    static STORE: OnceLock<Mutex<BTreeMap<String, TurnMemoryCapture>>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub fn profile_path() -> PathBuf {
    paths::user_memory_profile()
}

pub fn runtime_prompt_path(session_id: &str) -> PathBuf {
    paths::user_memory_runtime_prompt(session_id)
}

pub fn recent_work_path() -> PathBuf {
    paths::user_memory_recent_work()
}

pub fn work_context_dir() -> PathBuf {
    paths::user_memory_work_context_dir()
}

pub fn current_focus_path() -> PathBuf {
    paths::user_memory_current_focus()
}

pub fn recent_activity_path() -> PathBuf {
    paths::user_memory_recent_activity()
}

pub fn snapshot_path() -> PathBuf {
    paths::user_memory_snapshot()
}

// Internal-only path accessors: no command path or integration test reaches
// them through the crate root, so they stay crate-private.
pub(crate) fn organize_history_path() -> PathBuf {
    paths::user_memory_organize_history()
}

pub(crate) fn pending_memory_path() -> PathBuf {
    paths::user_memory_pending()
}

/// Cross-process single-flight lock for the organize pass. The in-process
/// `organize::ORGANIZE_IN_FLIGHT` guard only serializes runs inside one
/// process; the GUI (manual button / scheduled task) and a CLI
/// `pinvou memory organize` in another process could still interleave their
/// destructive apply phases, each acting on its own up-to-75-second-old
/// snapshot, which the apply phase's re-check cannot repair. The lock file
/// lives in the per-user memory directory — the same home as
/// `organize_history.json` and the store files — so every entry point of the
/// same user competes for one lock.
pub(crate) fn organize_lock_path() -> PathBuf {
    paths::user_memory_dir().join(".organize.lock")
}

/// Cross-surface busy marker: carried in the anyhow message
/// `organize_memory_with_llm` fails with while `.organize.lock` is held, so
/// the CLI (`pinvou memory organize`) can map the feature-layer lock
/// contention onto its documented `memory_organize_busy` refusal by value
/// instead of a duplicated literal. `pub` (not `pub(crate)`) exactly for
/// that consumer; the GUI and the scheduled lane never match on the text
/// (a scheduled organize records the busy failure as an ordinary failed
/// run, with the message preserved in the run record).
pub const ORGANIZE_LOCK_BUSY: &str = "another organize pass is already running";

/// Try-acquire the cross-process organize pass lock
/// ([`organize_lock_path`]). Uses the OS advisory file lock through the
/// std-stabilized `File::try_lock` (flock on Unix, LockFileEx on Windows)
/// — the same class of primitive the install locks use — no new
/// dependency, no unsafe guard construction. The returned file handle IS
/// the guard: holding it for the scope of the pass covers every exit path
/// — early errors, cancellation, success — with no manual release. No
/// explicit `unlock()`: the OS advisory lock is bound to the file
/// descriptor and the kernel releases it when the handle drops (closes),
/// the same discipline the settings transaction lock documents. The lock
/// file itself is never deleted: only the OS lock on an open handle
/// decides, so a file left behind by a crashed process never blocks the
/// next pass. Try semantics: a second pass while one is in flight fails
/// immediately with [`ORGANIZE_LOCK_BUSY`] on `WouldBlock` instead of
/// queueing behind the running pass's up to 75-second LLM call.
pub(crate) fn try_lock_organize_pass() -> io::Result<std::fs::File> {
    let file = crate::platform::filesystem::open_lock_file_with_dirs(&organize_lock_path())?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            ORGANIZE_LOCK_BUSY,
        )),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

pub(crate) fn never_memory_path() -> PathBuf {
    paths::user_memory_never()
}

pub fn record_turn_user(session_id: &str, user: &str) {
    let session_id = clean_id(session_id);
    if session_id.is_empty() {
        return;
    }
    let mut store = turn_capture_store().lock();
    store.insert(
        session_id,
        TurnMemoryCapture {
            user: clean_text(user, 4000),
            assistant: String::new(),
            ..TurnMemoryCapture::default()
        },
    );
}

pub fn append_turn_assistant(session_id: &str, delta: &str) {
    let session_id = clean_id(session_id);
    if session_id.is_empty() || delta.is_empty() {
        return;
    }
    let mut store = turn_capture_store().lock();
    let capture = store.entry(session_id).or_default();
    capture.assistant.push_str(delta);
    if capture.assistant.chars().count() > 4000 {
        capture.assistant = capture.assistant.chars().take(4000).collect();
    }
}

pub fn record_turn_tool_start(session_id: &str, name: &str, input: &Value) {
    let session_id = clean_id(session_id);
    if session_id.is_empty() {
        return;
    }
    let mut store = turn_capture_store().lock();
    let capture = store.entry(session_id).or_default();
    let summary = summarize_tool_start(name, input);
    if !summary.is_empty() && capture.tool_summaries.len() < 12 {
        capture.tool_summaries.push(summary);
    }
}

fn json_field_string(input: &Value, key: &str, max_chars: usize) -> String {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(|s| clean_text(s, max_chars))
        .unwrap_or_default()
}

pub(super) fn summarize_tool_start(name: &str, input: &Value) -> String {
    let name = clean_text(name, 80);
    if is_delivery_tool(&name, input) {
        let path = json_field_string(input, "path", 220);
        let file_path = json_field_string(input, "file_path", 220);
        let filename = json_field_string(input, "filename", 220);
        let title = json_field_string(input, "title", 120);
        let description = json_field_string(input, "description", 180);
        let target = if !path.is_empty() {
            path
        } else if !file_path.is_empty() {
            file_path
        } else {
            filename
        };
        let mut parts = vec![format!("tool_start name={name}")];
        if !target.is_empty() {
            parts.push(format!("path={target}"));
        }
        if !title.is_empty() {
            parts.push(format!("title={title}"));
        }
        if !description.is_empty() {
            parts.push(format!("description={description}"));
        }
        return clean_text(&parts.join(" "), 600);
    }
    clean_text(&format!("tool_start name={name} input={input}"), 600)
}

pub fn record_turn_tool_complete(session_id: &str, name: &str, input: &Value, success: bool) {
    let session_id = clean_id(session_id);
    if session_id.is_empty() {
        return;
    }
    let mut store = turn_capture_store().lock();
    let capture = store.entry(session_id).or_default();
    if success && is_delivery_tool(name, input) {
        capture.delivery_complete = true;
    }
    let summary = clean_text(
        &format!(
            "tool_complete name={} success={}",
            clean_text(name, 80),
            success
        ),
        200,
    );
    if !summary.is_empty() && capture.tool_summaries.len() < 12 {
        capture.tool_summaries.push(summary);
    }
}

pub(super) fn is_delivery_tool(name: &str, input: &Value) -> bool {
    let name = name.trim();
    name == "write_file"
        || name == "edit_file"
        || (name.eq_ignore_ascii_case("File")
            && input
                .get("action")
                .and_then(Value::as_str)
                .is_some_and(|action| matches!(action, "write" | "edit" | "patch")))
        || name == "present_artifact"
        || name.ends_with("present_artifact")
}

pub fn take_turn_capture(session_id: &str) -> Option<TurnMemoryCapture> {
    let session_id = clean_id(session_id);
    if session_id.is_empty() {
        return None;
    }
    let mut store = turn_capture_store().lock();
    let capture = store.remove(&session_id)?;
    if capture.user.trim().is_empty() {
        return None;
    }
    Some(capture)
}

/// 中断/会话回收时丢弃该 session 的进行中 turn capture，避免进程级 store 永久驻留。
/// 与 take_turn_capture 的区别：不构建返回值、不触发记忆复盘（中断轮不应复盘）。
pub fn discard_turn_capture(session_id: &str) {
    let session_id = clean_id(session_id);
    if session_id.is_empty() {
        return;
    }
    turn_capture_store().lock().remove(&session_id);
}

pub fn load_profile() -> io::Result<MemoryProfile> {
    let path = profile_path();
    match read_text_recovering(&path, |raw| {
        serde_json::from_str::<MemoryProfile>(raw).is_ok()
    }) {
        Ok(raw) => {
            let mut profile: MemoryProfile = serde_json::from_str(&raw).map_err(invalid_data)?;
            profile.normalize();
            Ok(profile)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(MemoryProfile {
            version: PROFILE_VERSION,
            ..MemoryProfile::default()
        }),
        Err(err) => Err(err),
    }
}

/// round-12 M-E：`<pinvou_user_memory>` 边界在**所有**内容写入位的统一
/// 门。round-11 把门放在候选入口（`pending_item_from_suggestion`），但
/// render.rs 会把下列字段的存储文本原样插进模型可见块——任何绕过 enqueue
/// 的写入（老版本遗留队列行、非 Pinvou 进程直写、编辑 lane、confirm 物
/// 化）都是持久化的跨会话注入。CLI 侧同名守卫（`memory_marker_refused`）
/// 自 add/update/confirm 起就存在；这里让 app 侧的每条写入 lane 与之对齐。
fn refuse_memory_block_marker(field: &'static str, content: &str) -> io::Result<()> {
    if contains_memory_block_marker(content) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{field} contains a prompt-block marker"),
        ));
    }
    Ok(())
}

pub fn update_profile(patch: ProfilePatch) -> io::Result<MemoryProfile> {
    let _guard = write_lock().lock();
    // The stored wipe-shaped check runs under the same write lock as the
    // write-back (r15 review): the surfaces' lock-free pre-check left a
    // check-then-act window where a hand-edited or legacy wipe-shaped
    // label could still be silently emptied by a patch touching only
    // another field. The auto-write path (`llm_review`) reaches
    // update_profile without any surface pre-check, so this is also that
    // lane's only guard. Read errors fall through to load_profile's own
    // error path, as before.
    if let Ok(stored) = stored_wipe_shaped_identity_labels() {
        for topic in stored {
            let patch_sets_label = match topic {
                "call_name" => patch.call_name.is_some(),
                "assistant_alias" => patch.assistant_alias.is_some(),
                _ => true,
            };
            if !patch_sets_label {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "memory_profile_label_rejected:stored: the stored {topic} label does not \
                         survive the profile normalization and would be silently emptied by \
                         this update; nothing was written — supply a shorter label, clear \
                         the field, or fix the stored value by hand first"
                    ),
                ));
            }
        }
    }
    let mut profile = load_profile()?;
    if let Some(value) = patch.call_name {
        // 身份字段由 normalize 的 12 字符帽兜底（标记名 18 字符放不进），
        // 仍显式拒绝以保持单一边界规则。
        refuse_memory_block_marker("profile identity", &value)?;
        profile.identity.call_name = value;
    }
    if let Some(value) = patch.assistant_alias {
        refuse_memory_block_marker("profile identity", &value)?;
        profile.identity.assistant_alias = value;
    }
    if let Some(value) = patch.language {
        refuse_memory_block_marker("profile conventions", &value)?;
        profile.conventions.language = value;
    }
    if let Some(value) = patch.doc_standard {
        refuse_memory_block_marker("profile conventions", &value)?;
        profile.conventions.doc_standard = value;
    }
    if let Some(value) = patch.number_usage {
        refuse_memory_block_marker("profile conventions", &value)?;
        profile.conventions.number_usage = value;
    }
    if let Some(values) = patch.style_notes {
        for value in &values {
            refuse_memory_block_marker("profile conventions", value)?;
        }
        profile.conventions.style_notes = values;
    }
    profile.updated_at = Utc::now().to_rfc3339();
    profile.normalize();
    let path = profile_path();
    write_json_atomic(&path, &profile)?;
    Ok(profile)
}

/// The identity labels whose STORED value (read raw, before any
/// `normalize`) would be emptied by normalization. `load_profile`
/// normalizes on read, so by the time `update_profile` applies a patch the
/// stored value is already gone in memory and a patch that only touches
/// `language` would persist the emptied label behind a success payload.
/// The surface guards (app command + CLI) call this before writing and
/// refuse with the same `memory_profile_label_rejected` contract — a patch
/// that sets the label itself is judged by the same rule on its own value
/// and needs no stored check (r5 review). `update_profile` itself runs
/// this check under the profile write lock immediately before the
/// write-back (r15 review) — the lock-free surface pre-check left a
/// check-then-act window, and the auto-write path (`llm_review`) has no
/// surface pre-check at all; the surfaces keep their pre-checks for an
/// early refusal with surface-appropriate advice.
pub fn stored_wipe_shaped_identity_labels() -> io::Result<Vec<&'static str>> {
    let path = profile_path();
    let raw = match read_text_recovering(&path, |raw| {
        serde_json::from_str::<serde_json::Value>(raw).is_ok()
    }) {
        Ok(raw) => raw,
        // No file (or unreadable/invalid): nothing stored to destroy —
        // update_profile's own error path owns those cases.
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let value: serde_json::Value = serde_json::from_str(&raw).map_err(invalid_data)?;
    let mut wiped = Vec::new();
    for (topic, key) in [
        ("call_name", "call_name"),
        ("assistant_alias", "assistant_alias"),
    ] {
        if let Some(label) = value
            .get("identity")
            .and_then(|identity| identity.get(key))
            .and_then(|v| v.as_str())
        {
            if profile_label_would_be_wiped(label, topic) {
                wiped.push(topic);
            }
        }
    }
    Ok(wiped)
}

// round-13 F-51（B2 审）：改 pub(super)——全量写 profile 的入口此前在
// facade 上裸露（无 marker 门），任何未来调用方都会继承旁路。树内唯一
// 调用方是下方 clear_profile（写默认值），CLI 的 profile set 走的是
// 带门的 update_profile。
pub(super) fn save_profile(profile: &MemoryProfile) -> io::Result<()> {
    let _guard = write_lock().lock();
    let mut normalized = profile.clone();
    normalized.normalize();
    let path = profile_path();
    write_json_atomic(&path, &normalized)
}

pub fn clear_profile() -> io::Result<MemoryProfile> {
    let profile = MemoryProfile {
        version: PROFILE_VERSION,
        updated_at: Utc::now().to_rfc3339(),
        ..MemoryProfile::default()
    };
    save_profile(&profile)?;
    Ok(profile)
}

pub fn load_recent_work() -> io::Result<Vec<RecentWorkItem>> {
    load_jsonl_recovering(&recent_work_path(), |item| {
        normalize_recent_work(item);
        !item.id.is_empty() && !item.title.is_empty()
    })
}

pub fn upsert_recent_work(patch: RecentWorkPatch) -> io::Result<RecentWorkItem> {
    let _guard = write_lock().lock();
    upsert_recent_work_unlocked(patch)
}

pub(super) fn upsert_recent_work_unlocked(patch: RecentWorkPatch) -> io::Result<RecentWorkItem> {
    let now = Utc::now();
    let now_s = now.to_rfc3339();
    let ttl_days = patch
        .ttl_days
        .unwrap_or(RECENT_WORK_DEFAULT_TTL_DAYS)
        .clamp(1, 90);
    let mut items = load_recent_work()?;
    let title = clean_text(&patch.title, 50);
    if title.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "recent work title is empty",
        ));
    }
    refuse_memory_block_marker("recent work title", &title)?;
    if let Some(summary) = patch.summary.as_deref() {
        refuse_memory_block_marker("recent work summary", &clean_text(summary, 80))?;
    }
    let id = patch
        .id
        .map(|s| clean_id(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| stable_id_from_text(&title));

    let mut item = if let Some(existing) = items.iter_mut().find(|item| item.id == id) {
        existing.title = title;
        existing.summary = patch
            .summary
            .as_deref()
            .map(|s| clean_text(s, 80))
            .unwrap_or_default();
        existing.source = patch
            .source
            .as_deref()
            .map(|s| clean_text(s, 40))
            .unwrap_or_default();
        existing.status = "active".to_string();
        existing.updated_at = now_s.clone();
        existing.last_hit = now_s.clone();
        existing.expires_at = (now + Duration::days(ttl_days)).to_rfc3339();
        existing.clone()
    } else {
        let item = RecentWorkItem {
            id,
            title,
            summary: patch
                .summary
                .as_deref()
                .map(|s| clean_text(s, 80))
                .unwrap_or_default(),
            status: "active".to_string(),
            source: patch
                .source
                .as_deref()
                .map(|s| clean_text(s, 40))
                .unwrap_or_default(),
            created_at: now_s.clone(),
            updated_at: now_s.clone(),
            last_hit: now_s.clone(),
            expires_at: (now + Duration::days(ttl_days)).to_rfc3339(),
        };
        items.push(item.clone());
        item
    };
    normalize_recent_work(&mut item);
    write_recent_work_unlocked(&items)?;
    Ok(item)
}

/// Archive `id` wherever it appears: the legacy recent-work store and both
/// timed stores (`current_focus`, `recent_activity`). Returns whether any
/// item changed, so an id that is absent or already archived everywhere
/// reports `false`. Note the archived buckets are cap-compacted on every
/// write (oldest `last_hit` first), so with a full bucket the row just
/// archived can itself be evicted: `true` says the flip happened, not that
/// the row is still stored. A write fault partway through can leave the
/// stores written earlier already flipped; the operation is idempotent, so
/// retrying after the fault archives only the remainder.
pub fn archive_recent_work(id: &str) -> io::Result<bool> {
    let _guard = write_lock().lock();
    let id = clean_id(id);
    let now = Utc::now().to_rfc3339();
    let mut items = load_recent_work()?;
    let mut archived_work = false;
    for item in &mut items {
        if item.id == id && item.status != "archived" {
            item.status = "archived".to_string();
            item.updated_at = now.clone();
            archived_work = true;
        }
    }
    if archived_work {
        write_recent_work_unlocked(&items)?;
    }
    // Unconditional fan-out: a match in one store must not short-circuit the
    // others, or an id shared by the legacy store and a timed store would
    // stay active in the latter.
    let archived_focus = archive_timed_memory_unlocked("current_focus", &id)?;
    let archived_activity = archive_timed_memory_unlocked("recent_activity", &id)?;
    Ok(archived_work || archived_focus || archived_activity)
}

fn resolve_topic_authorities<T: Clone>(
    records: Vec<(PathBuf, T)>,
    topic: impl Fn(&T) -> &str,
    id: impl Fn(&T) -> &str,
) -> (Vec<T>, Vec<String>) {
    let mut grouped = BTreeMap::<String, Vec<(PathBuf, T)>>::new();
    for (path, item) in records {
        grouped
            .entry(topic(&item).to_string())
            .or_default()
            .push((path, item));
    }
    let mut authorities = Vec::new();
    let mut cleanup_failures = Vec::new();
    for (_, mut group) in grouped {
        group.sort_by_key(|(path, item)| {
            let canonical = path.file_name().and_then(|value| value.to_str())
                == Some(format!("{}.json", id(item)).as_str());
            let modified = fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok();
            (canonical, modified, path.clone())
        });
        // Groups are built by or_default().push, so each has at least one
        // record; skip empty groups defensively.
        let Some((authority_path, authority)) = group.pop() else {
            continue;
        };
        for (duplicate, _) in group {
            // A duplicate that cannot be removed right now (e.g. an open
            // handle on Windows) must not fail the whole load: keep it on
            // disk so the next read retries, and surface a cleanup warning
            // instead of a hard error — mirroring the soft handling in
            // reconcile_topic_migration_journals_unlocked.
            if let Err(error) = fs::remove_file(&duplicate) {
                cleanup_failures.push(format!("{}: {error}", display_redacted(&duplicate)));
            }
        }
        debug_assert!(authority_path.is_file());
        authorities.push(authority);
    }
    (authorities, cleanup_failures)
}

pub fn load_work_context() -> io::Result<Vec<WorkContextFile>> {
    load_work_context_with_cleanup().map(|result| result.value)
}

pub fn load_work_context_with_cleanup() -> io::Result<TopicRead<Vec<WorkContextFile>>> {
    let _lifecycle = file_lifecycle_lock().lock();
    load_work_context_with_cleanup_unlocked()
}

fn load_work_context_unlocked() -> io::Result<Vec<WorkContextFile>> {
    load_work_context_with_cleanup_unlocked().map(|result| result.value)
}

fn load_work_context_with_cleanup_unlocked() -> io::Result<TopicRead<Vec<WorkContextFile>>> {
    let dir = work_context_dir();
    recover_directory_json_files_unlocked::<WorkContextFile>(&dir)?;
    let reconciliation = reconcile_topic_migration_journals_unlocked::<WorkContextFile>(&dir)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(TopicRead {
                value: Vec::new(),
                cleanup_warning: reconciliation.cleanup_warning,
            });
        }
        Err(err) => return Err(err),
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if reconciliation.hidden_files.contains(&path) {
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let raw = read_text_recovering_unlocked(&path, &|raw| {
            serde_json::from_str::<WorkContextFile>(raw).is_ok()
        })?;
        let mut item = serde_json::from_str::<WorkContextFile>(&raw).map_err(invalid_data)?;
        normalize_work_context(&mut item);
        if !item.topic.is_empty() && !item.text.is_empty() {
            records.push((path, item));
        }
    }
    let (value, authority_cleanup_failures) =
        resolve_topic_authorities(records, |item| &item.topic, |item| &item.id);
    let mut cleanup_parts = Vec::new();
    if let Some(base) = reconciliation.cleanup_warning {
        cleanup_parts.push(base);
    }
    cleanup_parts.extend(authority_cleanup_failures);
    Ok(TopicRead {
        value,
        cleanup_warning: (!cleanup_parts.is_empty()).then(|| cleanup_parts.join("; ")),
    })
}

pub(super) fn upsert_work_context_unlocked(
    suggestion: &MemorySuggestion,
    confidence: f32,
) -> io::Result<WorkContextFile> {
    let now = Utc::now().to_rfc3339();
    let topic = normalize_work_context_topic(&suggestion.topic);
    let id = stable_id_with_prefix("ctx", &topic);
    let mut item = WorkContextFile {
        id: id.clone(),
        kind: "work_context".to_string(),
        topic,
        text: clean_candidate_sentence(&suggestion.content, WORK_CONTEXT_TEXT_MAX_CHARS),
        source: clean_text(&suggestion.source, 40),
        confidence,
        created_at: now.clone(),
        updated_at: now,
    };
    normalize_work_context(&mut item);
    if item.text.is_empty() || looks_sensitive(&item.text) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "work context is empty or sensitive",
        ));
    }
    let dir = work_context_dir();
    fs::create_dir_all(&dir)?;
    write_json_atomic(&dir.join(format!("{id}.json")), &item)?;
    Ok(item)
}

pub(super) fn upsert_work_context_locked(
    suggestion: &MemorySuggestion,
    confidence: f32,
) -> io::Result<WorkContextFile> {
    let _guard = write_lock().lock();
    upsert_work_context_unlocked(suggestion, confidence)
}

fn commit_topic_migration_unlocked<T>(
    new_path: &Path,
    value: &T,
    stale_paths: &[PathBuf],
    validate: impl Fn(&T) -> bool,
) -> io::Result<TopicMutation<T>>
where
    T: Clone + Serialize + serde::de::DeserializeOwned,
{
    let journal_path = topic_migration_journal_path(new_path)?;
    commit_topic_migration_unlocked_with(
        &journal_path,
        new_path,
        value,
        stale_paths,
        validate,
        write_json_atomic_unlocked,
        |path| fs::remove_file(path),
    )
}

pub(super) fn commit_topic_migration_unlocked_with<T, W, R>(
    journal_path: &Path,
    new_path: &Path,
    value: &T,
    stale_paths: &[PathBuf],
    validate: impl Fn(&T) -> bool,
    write: W,
    mut remove: R,
) -> io::Result<TopicMutation<T>>
where
    T: Clone + Serialize + serde::de::DeserializeOwned,
    W: FnOnce(&Path, &T) -> io::Result<()>,
    R: FnMut(&Path) -> io::Result<()>,
{
    let authority_file = new_path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid authority filename"))?
        .to_string();
    let stale_files = stale_paths
        .iter()
        .filter_map(|path| path.file_name().and_then(|value| value.to_str()))
        .map(str::to_string)
        .collect::<Vec<_>>();
    let authority_json = serde_json::to_string_pretty(value).map_err(invalid_data)? + "\n";
    let journal = TopicMigrationJournal {
        authority_file,
        authority_hash: stable_id_with_prefix("authority", &authority_json),
        stale_files,
    };
    write_topic_migration_journal_unlocked(journal_path, &journal)?;
    write(new_path, value)?;
    // Round-14 复审:提交后复读同样走有界原语(刚写出的文件常态远小于
    // 上限;并发追加越界按坏档处理)。
    let raw = crate::platform::filesystem::read_private_data_file(new_path)?;
    let committed = serde_json::from_str::<T>(&raw).map_err(invalid_data)?;
    if !validate(&committed) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "new memory topic authority failed post-commit validation",
        ));
    }

    let mut cleanup_failures = Vec::new();
    for stale in stale_paths {
        if stale == new_path || !stale.exists() {
            continue;
        }
        if let Err(error) = remove(stale) {
            cleanup_failures.push(format!("{}: {error}", display_redacted(&stale)));
        }
    }
    if cleanup_failures.is_empty() {
        if let Err(error) = remove(journal_path) {
            cleanup_failures.push(format!("{}: {error}", display_redacted(&journal_path)));
        }
    }
    Ok(TopicMutation {
        value: value.clone(),
        cleanup_warning: (!cleanup_failures.is_empty()).then(|| cleanup_failures.join("; ")),
    })
}

pub(super) fn topic_migration_journal_path(new_path: &Path) -> io::Result<PathBuf> {
    let parent = new_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "topic path has no parent"))?;
    let name = new_path
        .file_stem()
        .and_then(|value| value.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid topic filename"))?;
    Ok(parent.join(format!(".topic-migration-{name}.journal")))
}

fn write_topic_migration_journal_unlocked(
    journal_path: &Path,
    journal: &TopicMigrationJournal,
) -> io::Result<()> {
    use std::io::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    static JOURNAL_SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let parent = journal_path.parent().unwrap_or_else(|| Path::new("."));
    let sequence = JOURNAL_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let staging = parent.join(format!(
        ".topic-journal-stage-{}-{sequence}.bin",
        std::process::id()
    ));
    let backup = parent.join(format!(
        ".topic-journal-backup-{}-{sequence}.bin",
        std::process::id()
    ));
    let result = (|| -> io::Result<()> {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staging)?;
        serde_json::to_writer_pretty(&mut file, journal).map_err(invalid_data)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        match crate::platform::filesystem::replace_file_atomically(&staging, journal_path, &backup)
        {
            Ok(crate::platform::filesystem::ReplaceState::Committed) => Ok(()),
            Ok(state) => Err(io::Error::other(format!(
                "unexpected journal replacement state: {state:?}"
            ))),
            Err(error) => Err(error.into_io_error()),
        }
    })();
    if result.is_err() {
        // The new authority is not written until the journal succeeds, so
        // these staging paths can never be required to recover user data.
        let _ = fs::remove_file(staging);
        let _ = fs::remove_file(backup);
    }
    result
}

pub(super) fn reconcile_topic_migration_journals_unlocked<T: serde::de::DeserializeOwned>(
    dir: &Path,
) -> io::Result<TopicReconciliation> {
    reconcile_topic_migration_journals_unlocked_with::<T, _>(dir, |path: &Path| {
        fs::remove_file(path)
    })
}

/// 回流必要支撑（community #876）：移除动作注入缝（同 commit 车道的
/// `commit_topic_migration_unlocked_with`），让 journal 移除失败这个脱敏点
/// 能被跨平台确定性测试直接驱动，而不必依赖平台特定语义。函数体保持
/// Official 现状的语义不变。
pub(super) fn reconcile_topic_migration_journals_unlocked_with<T, F>(
    dir: &Path,
    remove_file: F,
) -> io::Result<TopicReconciliation>
where
    T: serde::de::DeserializeOwned,
    F: Fn(&Path) -> io::Result<()>,
{
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(TopicReconciliation::default());
        }
        Err(error) => return Err(error),
    };
    let mut hidden_files = BTreeSet::new();
    let mut cleanup_failures = Vec::new();
    for entry in entries {
        let journal_path = entry?.path();
        let Some(name) = journal_path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        if !name.starts_with(".topic-migration-") || !name.ends_with(".journal") {
            continue;
        }
        // Round-14 复审:journal 是存储目录内可被外部种植的文件,整读走
        // 共享有界原语(常规文件门 + 16 MiB 上限);超界/非常规文件按
        // 坏档同路隔离,不再无界读入。
        let journal = match crate::platform::filesystem::read_private_data_file(&journal_path)
            .and_then(|raw| {
                serde_json::from_str::<TopicMigrationJournal>(&raw).map_err(invalid_data)
            }) {
            Ok(journal) => journal,
            Err(_) => {
                // An unparsable journal (truncated write or disk corruption)
                // must not permanently block loading preferences / work
                // context. Quarantine it so the next read stops tripping over
                // it while keeping the bytes for diagnosis.
                quarantine_unparsable_journal(&journal_path);
                continue;
            }
        };
        if !is_plain_filename(&journal.authority_file)
            || journal
                .stale_files
                .iter()
                .any(|name| !is_plain_filename(name))
        {
            quarantine_unparsable_journal(&journal_path);
            continue;
        }
        let authority = dir.join(&journal.authority_file);
        // Round-14 复审:权威校验复读与 journal 同批收口。
        let authority_valid = crate::platform::filesystem::read_private_data_file(&authority)
            .is_ok_and(|raw| {
                serde_json::from_str::<T>(&raw).is_ok()
                    && stable_id_with_prefix("authority", &raw) == journal.authority_hash
            });
        if !authority_valid {
            remove_file(&journal_path)?;
            continue;
        }
        let mut journal_cleanup_pending = false;
        for stale_name in &journal.stale_files {
            let stale = dir.join(stale_name);
            if stale == authority || !stale.exists() {
                continue;
            }
            if let Err(error) = remove_file(&stale) {
                journal_cleanup_pending = true;
                hidden_files.insert(stale.clone());
                cleanup_failures.push(format!("{}: {error}", display_redacted(&stale)));
            }
        }
        if !journal_cleanup_pending {
            if let Err(error) = remove_file(&journal_path) {
                cleanup_failures.push(format!("{}: {error}", display_redacted(&journal_path)));
            }
        }
    }
    Ok(TopicReconciliation {
        hidden_files,
        cleanup_warning: (!cleanup_failures.is_empty()).then(|| cleanup_failures.join("; ")),
    })
}

fn is_plain_filename(value: &str) -> bool {
    !value.is_empty()
        && Path::new(value).components().count() == 1
        && matches!(
            Path::new(value).components().next(),
            Some(std::path::Component::Normal(_))
        )
}

fn quarantine_unparsable_journal(journal_path: &Path) {
    // The shared helper's sub-second name keeps earlier evidence: a bare
    // `{name}.corrupt-{pid}` is renamed over by a second corruption in the
    // same process (and fails outright on Windows, where the target exists).
    if let Err(error) = crate::platform::filesystem::quarantine_corrupt_file(journal_path) {
        // Rename can fail if the file is momentarily locked (e.g. Windows);
        // the journal then stays in place and is skipped again on the next
        // read without blocking the load.
        let _ = error;
    }
}

/// Topic-migration stale-file scan shared by the preferences and work-context
/// directory stores: every `*.json` in `dir` other than the new authority
/// whose normalized topic equals the old or the new topic is stale and must
/// be removed once the new authority commits.
fn topic_stale_paths_unlocked<T, N, Topic>(
    dir: &Path,
    new_path: &Path,
    old_topic: &str,
    new_topic: &str,
    normalize: N,
    topic_of: Topic,
) -> io::Result<Vec<PathBuf>>
where
    T: serde::de::DeserializeOwned,
    N: Fn(&str) -> String,
    Topic: Fn(&T) -> &str,
{
    let mut stale = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(stale),
        Err(error) => return Err(error),
    };
    for entry in entries {
        let path = entry?.path();
        if path == new_path || path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let same_topic = crate::platform::filesystem::read_private_data_file(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<T>(&raw).ok())
            .map(|item| {
                let topic = normalize(topic_of(&item));
                topic == old_topic || topic == new_topic
            })
            .unwrap_or(false);
        if same_topic {
            stale.push(path);
        }
    }
    Ok(stale)
}

fn work_context_stale_paths_unlocked(
    dir: &Path,
    new_path: &Path,
    old_topic: &str,
    new_topic: &str,
) -> io::Result<Vec<PathBuf>> {
    topic_stale_paths_unlocked::<WorkContextFile, _, _>(
        dir,
        new_path,
        old_topic,
        new_topic,
        normalize_work_context_topic,
        |item: &WorkContextFile| item.topic.as_str(),
    )
}

pub fn update_work_context(
    id: &str,
    patch: MemoryTextPatch,
) -> io::Result<Option<TopicMutation<WorkContextFile>>> {
    let _guard = write_lock().lock();
    update_work_context_unlocked(id, patch)
}

/// Caller must hold [`write_lock`]: the read-modify-write against the work
/// context directory is only atomic together with the other mutation entry
/// points (organize's apply phase re-checks and mutates under one held lock).
pub(super) fn update_work_context_unlocked(
    id: &str,
    patch: MemoryTextPatch,
) -> io::Result<Option<TopicMutation<WorkContextFile>>> {
    let _lifecycle = file_lifecycle_lock().lock();
    let id = clean_id(id);
    if id.is_empty() {
        return Ok(None);
    }
    let items = load_work_context_unlocked()?;
    let Some(existing) = items
        .into_iter()
        .find(|item| clean_id(&item.id) == id || clean_id(&item.topic) == id)
    else {
        return Ok(None);
    };
    let topic = patch
        .topic
        .as_deref()
        .map(normalize_work_context_topic)
        .unwrap_or_else(|| existing.topic.clone());
    let text = patch
        .text
        .as_deref()
        .map(|s| clean_candidate_sentence(s, WORK_CONTEXT_TEXT_MAX_CHARS))
        .unwrap_or_else(|| existing.text.clone());
    refuse_memory_block_marker("work context", &text)?;
    if text.is_empty() || looks_sensitive(&text) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "work context is empty or sensitive",
        ));
    }
    let new_id = stable_id_with_prefix("ctx", &topic);
    let mut updated = existing.clone();
    updated.id = new_id.clone();
    updated.topic = topic;
    updated.text = text;
    updated.updated_at = Utc::now().to_rfc3339();
    normalize_work_context(&mut updated);
    let dir = work_context_dir();
    fs::create_dir_all(&dir)?;
    let new_path = dir.join(format!("{new_id}.json"));
    let mut stale_paths =
        work_context_stale_paths_unlocked(&dir, &new_path, &existing.topic, &updated.topic)?;
    // Round-11 复审 minor:existing.id 来自磁盘上的记录文件(clean_scalar
    // 不限字符集),拼进清理路径前必须是单分量普通文件名——种植的
    // `"id": "../x"` 会让清理臂 remove 到存储目录之外。非普通文件名的旧
    // 记录跳过清理(新记录照常落盘,孤儿文件等待手工清理)。
    if is_plain_filename(&existing.id) {
        let old_path = dir.join(format!("{}.json", existing.id));
        if old_path != new_path && old_path.exists() && !stale_paths.contains(&old_path) {
            stale_paths.push(old_path);
        }
    }
    let mutation =
        commit_topic_migration_unlocked(&new_path, &updated, &stale_paths, |committed| {
            committed.id == updated.id
                && committed.topic == updated.topic
                && committed.text == updated.text
        })?;
    Ok(Some(mutation))
}

pub fn delete_work_context(id: &str) -> io::Result<bool> {
    let _guard = write_lock().lock();
    delete_work_context_unlocked(id)
}

/// Caller must hold [`write_lock`] (see [`update_work_context_unlocked`]).
pub(super) fn delete_work_context_unlocked(id: &str) -> io::Result<bool> {
    let id = clean_id(id);
    if id.is_empty() {
        return Ok(false);
    }
    let dir = work_context_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let matched_by_file = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(clean_id)
            .map(|file_id| file_id == id)
            .unwrap_or(false);
        let matched_by_body = crate::platform::filesystem::read_private_data_file(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<WorkContextFile>(&raw).ok())
            .map(|item| clean_id(&item.id) == id || clean_id(&item.topic) == id)
            .unwrap_or(false);
        if matched_by_file || matched_by_body {
            fs::remove_file(path)?;
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn load_current_focus() -> io::Result<Vec<TimedMemoryItem>> {
    load_timed_memory_file(&current_focus_path(), "current_focus")
}

pub fn load_recent_activity() -> io::Result<Vec<TimedMemoryItem>> {
    load_timed_memory_file(&recent_activity_path(), "recent_activity")
}

pub(super) fn upsert_timed_memory_unlocked(
    kind: &str,
    _topic: &str,
    content: &str,
    source: &str,
    ttl_days: Option<i64>,
) -> io::Result<TimedMemoryItem> {
    // `_topic` is inert: the stored topic is always
    // `normalize_timed_memory_topic(kind)`'s single canonical bucket
    // regardless of the input value.
    let kind = normalize_timed_memory_kind(kind);
    let now = Utc::now();
    let now_s = now.to_rfc3339();
    let default_ttl = if kind == "recent_activity" {
        RECENT_ACTIVITY_DEFAULT_TTL_DAYS
    } else {
        CURRENT_FOCUS_DEFAULT_TTL_DAYS
    };
    let ttl_days = ttl_days
        .unwrap_or(default_ttl)
        .clamp(1, TIMED_MEMORY_MAX_TTL_DAYS);
    let text = clean_candidate_sentence(content, TIMED_TEXT_MAX_CHARS);
    if text.is_empty() || looks_sensitive(&text) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "timed memory is empty or sensitive",
        ));
    }
    let topic = normalize_timed_memory_topic(&kind);
    let path = timed_memory_path(&kind);
    let mut items = load_timed_memory_file(&path, &kind)?;
    let id = stable_id_with_prefix(
        if kind == "recent_activity" {
            "act"
        } else {
            "focus"
        },
        &format!("{kind}:{topic}:{text}"),
    );
    let item = if let Some(existing) = items.iter_mut().find(|item| {
        item.id == id
            || timed_memory_text_key(&item.text) == timed_memory_text_key(&text)
            || (item.status == "active"
                && item.kind == kind
                && normalize_timed_memory_topic(&kind) == topic
                && timed_memory_texts_are_related(&item.text, &text))
    }) {
        existing.kind = kind.clone();
        existing.topic = topic.clone();
        existing.text = text.clone();
        existing.source = clean_text(source, 40);
        existing.status = "active".to_string();
        existing.updated_at = now_s.clone();
        existing.last_hit = now_s.clone();
        existing.ttl_days = ttl_days;
        existing.clone()
    } else {
        let item = TimedMemoryItem {
            id,
            kind: kind.clone(),
            topic,
            text,
            source: clean_text(source, 40),
            created_at: now_s.clone(),
            updated_at: now_s.clone(),
            last_hit: now_s.clone(),
            ttl_days,
            status: "active".to_string(),
        };
        items.push(item.clone());
        item
    };
    write_timed_memory_file(&path, &items, &kind)?;
    Ok(item)
}

pub(super) fn upsert_timed_memory_locked(
    kind: &str,
    topic: &str,
    content: &str,
    source: &str,
    ttl_days: Option<i64>,
) -> io::Result<TimedMemoryItem> {
    let _guard = write_lock().lock();
    upsert_timed_memory_unlocked(kind, topic, content, source, ttl_days)
}

pub fn update_timed_memory(
    kind: &str,
    id: &str,
    patch: MemoryTextPatch,
) -> io::Result<Option<TimedMemoryItem>> {
    let _guard = write_lock().lock();
    update_timed_memory_unlocked(kind, id, patch, false)
}

/// Caller must hold [`write_lock`]: the read-modify-write against the timed
/// store is only atomic together with the other mutation entry points
/// (organize's apply phase re-checks and mutates under one held lock).
///
/// With `require_active` the variant refuses items whose current status is no
/// longer `active` (organize-scoped update): an item may be expired or
/// archived while the organize pass works from its pre-LLM-call snapshot, and
/// honoring the patch anyway would silently revive it and reset its TTL clock.
/// Returns `Ok(None)` when the id matches no item, or no active item.
pub(super) fn update_timed_memory_unlocked(
    kind: &str,
    id: &str,
    patch: MemoryTextPatch,
    require_active: bool,
) -> io::Result<Option<TimedMemoryItem>> {
    let kind = normalize_timed_memory_kind(kind);
    let id = clean_id(id);
    if id.is_empty() {
        return Ok(None);
    }
    let path = timed_memory_path(&kind);
    let mut items = load_timed_memory_file(&path, &kind)?;
    let Some(item) = items.iter_mut().find(|item| clean_id(&item.id) == id) else {
        return Ok(None);
    };
    if require_active && item.status != "active" {
        return Ok(None);
    }
    if patch.topic.is_some() {
        item.topic = normalize_timed_memory_topic(&kind);
    }
    if let Some(text) = patch.text.as_deref() {
        let text = clean_candidate_sentence(text, TIMED_TEXT_MAX_CHARS);
        refuse_memory_block_marker("timed memory", &text)?;
        if text.is_empty() || looks_sensitive(&text) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "timed memory is empty or sensitive",
            ));
        }
        item.text = text;
    }
    item.updated_at = Utc::now().to_rfc3339();
    item.last_hit = item.updated_at.clone();
    item.status = "active".to_string();
    let updated = item.clone();
    write_timed_memory_file(&path, &items, &kind)?;
    Ok(Some(updated))
}

pub fn delete_timed_memory(kind: &str, id: &str) -> io::Result<bool> {
    let _guard = write_lock().lock();
    delete_timed_memory_unlocked(kind, id)
}

/// Caller must hold [`write_lock`] (see [`update_timed_memory_unlocked`]).
pub(super) fn delete_timed_memory_unlocked(kind: &str, id: &str) -> io::Result<bool> {
    let kind = normalize_timed_memory_kind(kind);
    let id = clean_id(id);
    if id.is_empty() {
        return Ok(false);
    }
    let path = timed_memory_path(&kind);
    let mut items = load_timed_memory_file(&path, &kind)?;
    let before = items.len();
    items.retain(|item| clean_id(&item.id) != id);
    if items.len() == before {
        return Ok(false);
    }
    write_timed_memory_file(&path, &items, &kind)?;
    Ok(true)
}

/// Archive every active row of one timed store (`current_focus` /
/// `recent_activity`): the organize flow archives expired items while the
/// legacy recent-work sweep archives an id across all stores at once.
/// Caller must hold [`write_lock`] (same invariant as
/// [`delete_timed_memory_unlocked`]).
pub(super) fn archive_timed_memory_unlocked(kind: &str, id: &str) -> io::Result<bool> {
    let kind = normalize_timed_memory_kind(kind);
    let id = clean_id(id);
    let path = timed_memory_path(&kind);
    let now = Utc::now().to_rfc3339();
    let mut items = load_timed_memory_file(&path, &kind)?;
    let mut changed = false;
    for item in &mut items {
        if item.id == id && item.status != "archived" {
            item.status = "archived".to_string();
            item.updated_at = now.clone();
            changed = true;
        }
    }
    if changed {
        write_timed_memory_file(&path, &items, &kind)?;
    }
    Ok(changed)
}

fn load_timed_memory_file(path: &std::path::Path, kind: &str) -> io::Result<Vec<TimedMemoryItem>> {
    let items = load_jsonl_recovering(path, |item: &mut TimedMemoryItem| {
        item.kind = normalize_timed_memory_kind(if item.kind.is_empty() {
            kind
        } else {
            &item.kind
        });
        normalize_timed_memory(item);
        !item.id.is_empty() && !item.text.is_empty()
    })?;
    Ok(dedupe_timed_memory_items(items))
}

/// Shared JSONL store writer: serialize each item as one compact JSON line
/// and atomically replace the store file. Items whose id or key field is
/// empty are dropped instead of written (same rule every store applied
/// inline before this helper was extracted).
fn write_jsonl_store<T: Serialize>(
    path: &Path,
    items: Vec<T>,
    nonempty_fields: impl Fn(&T) -> (&str, &str),
) -> io::Result<()> {
    let mut lines = String::new();
    for item in &items {
        let (id, key) = nonempty_fields(item);
        if id.is_empty() || key.is_empty() {
            continue;
        }
        lines.push_str(&serde_json::to_string(item).map_err(invalid_data)?);
        lines.push('\n');
    }
    write_text_atomic(path, &lines)
}

/// Shared JSONL store loader: read with recovery, then parse/normalize/filter
/// each line. `normalize_and_validate` normalizes one item in place and
/// returns whether it stays valid (id and key field non-empty); invalid lines
/// are dropped. The per-store read-recover/parse loops differed only in item
/// type and this closure, so they all route through here.
fn load_jsonl_recovering<T: serde::de::DeserializeOwned>(
    path: &Path,
    mut normalize_and_validate: impl FnMut(&mut T) -> bool,
) -> io::Result<Vec<T>> {
    let raw = match read_text_recovering(path, json_lines_are_valid::<T>) {
        Ok(raw) => raw,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut out = Vec::new();
    for line in raw.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Ok(mut item) = serde_json::from_str::<T>(line) else {
            continue;
        };
        if normalize_and_validate(&mut item) {
            out.push(item);
        }
    }
    Ok(out)
}

/// Shared two-bucket compaction skeleton behind the JSONL store writers:
/// normalize-and-keep each item, sort most-recent-first, then keep at most
/// `active_limit` items matching `is_active` and at most `overflow_limit` of
/// the remainder, active bucket first. Single-bucket stores (never) pass an
/// always-false `is_active` and an active limit of 0.
fn compact_two_buckets<T>(
    items: Vec<T>,
    mut normalize_and_keep: impl FnMut(&mut T) -> bool,
    sort: impl Fn(&T, &T) -> std::cmp::Ordering,
    is_active: impl Fn(&T) -> bool,
    active_limit: usize,
    overflow_limit: usize,
) -> Vec<T> {
    let mut normalized: Vec<T> = items
        .into_iter()
        .filter_map(|mut item| normalize_and_keep(&mut item).then_some(item))
        .collect();
    normalized.sort_by(sort);
    let mut active = Vec::new();
    let mut overflow = Vec::new();
    for item in normalized {
        if is_active(&item) {
            if active.len() < active_limit {
                active.push(item);
            }
        } else if overflow.len() < overflow_limit {
            overflow.push(item);
        }
    }
    active.extend(overflow);
    active
}

pub(super) fn write_timed_memory_file(
    path: &std::path::Path,
    items: &[TimedMemoryItem],
    kind: &str,
) -> io::Result<()> {
    let mut normalized = items.to_vec();
    for item in &mut normalized {
        item.kind = normalize_timed_memory_kind(if item.kind.is_empty() {
            kind
        } else {
            &item.kind
        });
        normalize_timed_memory(item);
    }
    normalized = dedupe_timed_memory_items(normalized);
    normalized = compact_timed_memory_items(normalized, kind);
    write_jsonl_store(path, normalized, |item| (&item.id, &item.text))
}

/// Caller must hold [`write_lock`]: organize's apply phase runs this in the
/// same critical section as its mutations so no writer can slip between the
/// re-check and the rewrite.
pub(super) fn compact_timed_memory_store_unlocked(kind: &str) -> io::Result<()> {
    let kind = normalize_timed_memory_kind(kind);
    let path = timed_memory_path(&kind);
    let items = load_timed_memory_file(&path, &kind)?;
    write_timed_memory_file(&path, &items, &kind)
}

fn compact_timed_memory_items(items: Vec<TimedMemoryItem>, kind: &str) -> Vec<TimedMemoryItem> {
    let kind = normalize_timed_memory_kind(kind);
    let active_limit = if kind == "recent_activity" {
        RECENT_ACTIVITY_ACTIVE_MAX_STORED
    } else {
        CURRENT_FOCUS_ACTIVE_MAX_STORED
    };
    // write_timed_memory_file already normalized + deduped in the previous
    // step; this only does the two-bucket truncation.
    compact_two_buckets(
        items,
        |_| true,
        |a, b| {
            parse_time(&b.last_hit)
                .cmp(&parse_time(&a.last_hit))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        },
        |item| item.status == "active",
        active_limit,
        TIMED_MEMORY_ARCHIVED_MAX_STORED,
    )
}

fn dedupe_timed_memory_items(mut items: Vec<TimedMemoryItem>) -> Vec<TimedMemoryItem> {
    items.sort_by(|a, b| {
        parse_time(&b.last_hit)
            .cmp(&parse_time(&a.last_hit))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    let mut out: Vec<TimedMemoryItem> = Vec::new();
    'items: for item in items {
        for existing in &out {
            if existing.kind == item.kind
                && existing.topic == item.topic
                && existing.status == "active"
                && item.status == "active"
                && (timed_memory_text_key(&existing.text) == timed_memory_text_key(&item.text)
                    || timed_memory_texts_are_related(&existing.text, &item.text))
            {
                continue 'items;
            }
        }
        out.push(item);
    }
    out
}

pub fn load_pending_memory() -> io::Result<Vec<PendingMemoryItem>> {
    load_jsonl_recovering(&pending_memory_path(), |item| {
        normalize_pending_memory(item);
        !item.id.is_empty() && !item.content.is_empty()
    })
}

pub fn enqueue_memory_candidate(suggestion: MemorySuggestion) -> io::Result<PendingMemoryItem> {
    let _guard = write_lock().lock();
    let mut item = pending_item_from_suggestion(suggestion)?;
    if blocked_by_never_memory_unlocked(&item.content)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "memory candidate is blocked by user preference",
        ));
    }
    let now = Utc::now().to_rfc3339();
    let mut items = load_pending_memory()?;
    let item_content_key = pending_content_key(&item);
    if let Some(existing) = items.iter_mut().find(|existing| existing.id == item.id) {
        if existing.status != PENDING_STATUS_CONFIRMED
            || !confirmed_pending_memory_is_materialized(existing)
        {
            existing.seen_count = existing.seen_count.saturating_add(1);
            existing.status = PENDING_STATUS_PENDING.to_string();
            if !item.topic.is_empty() {
                existing.topic = item.topic.clone();
            }
            if !item.source.is_empty() {
                existing.source = item.source.clone();
            }
            existing.content = item.content.clone();
            existing.updated_at = now;
            let updated = existing.clone();
            write_pending_memory_unlocked(&items)?;
            return Ok(updated);
        }
        return Ok(existing.clone());
    }
    if let Some(existing) = items.iter_mut().find(|existing| {
        existing.status == PENDING_STATUS_PENDING
            && pending_content_key(existing) == item_content_key
    }) {
        existing.seen_count = existing.seen_count.saturating_add(1);
        existing.status = PENDING_STATUS_PENDING.to_string();
        if existing.topic.is_empty() && !item.topic.is_empty() {
            existing.topic = item.topic.clone();
        }
        if existing.source.is_empty() && !item.source.is_empty() {
            existing.source = item.source.clone();
        }
        existing.updated_at = now;
        let updated = existing.clone();
        write_pending_memory_unlocked(&items)?;
        return Ok(updated);
    }
    item.created_at = now.clone();
    item.updated_at = now;
    items.push(item.clone());
    write_pending_memory_unlocked(&items)?;
    Ok(item)
}

/// Whether a confirmed pending item actually landed in its target store.
/// The confirm path marks the item confirmed even when the profile-shaped
/// preference skip in `write_preference_unlocked` deliberately wrote
/// nothing; surfacing the helper lets the CLI report that no-op honestly
/// instead of printing success (the GUI review pipeline has its own
/// post-confirm view).
pub fn confirmed_pending_memory_is_materialized(item: &PendingMemoryItem) -> bool {
    if item.status != PENDING_STATUS_CONFIRMED {
        return false;
    }
    match item.kind.as_str() {
        "profile" if item.topic == "call_name" => load_profile()
            .map(|profile| {
                profile.identity.call_name == normalize_profile_label(&item.content, "call_name")
            })
            .unwrap_or(false),
        "profile" if item.topic == "assistant_alias" => load_profile()
            .map(|profile| {
                profile.identity.assistant_alias
                    == normalize_profile_label(&item.content, "assistant_alias")
            })
            .unwrap_or(false),
        "preference" => {
            let topic = normalize_preference_topic(&item.topic);
            list_preferences()
                .map(|prefs| {
                    prefs.iter().any(|pref| {
                        normalize_preference_topic(&pref.topic) == topic
                            && pref.text == item.content
                    })
                })
                .unwrap_or(false)
        }
        "work_context" => {
            let topic = normalize_work_context_topic(&item.topic);
            load_work_context()
                .map(|items| {
                    items.iter().any(|ctx| {
                        normalize_work_context_topic(&ctx.topic) == topic
                            && memory_texts_cover_same_fact(&ctx.text, &item.content)
                    })
                })
                .unwrap_or(false)
        }
        "current_focus" | "recent_activity" => {
            let loader = if item.kind == "recent_activity" {
                load_recent_activity
            } else {
                load_current_focus
            };
            loader()
                .map(|items| {
                    items.iter().any(|memory| {
                        memory.status == "active"
                            && memory_texts_cover_same_fact(&memory.text, &item.content)
                    })
                })
                .unwrap_or(false)
        }
        _ => false,
    }
}

pub fn confirm_pending_memory(id: &str) -> io::Result<Option<MemoryWriteEvent>> {
    let _guard = write_lock().lock();
    let id = clean_id(id);
    let now = Utc::now().to_rfc3339();
    let mut items = load_pending_memory()?;
    let Some(item) = items.iter_mut().find(|item| item.id == id) else {
        return Ok(None);
    };
    if item.status == PENDING_STATUS_CONFIRMED {
        return Ok(Some(MemoryWriteEvent {
            kind: item.kind.clone(),
            action: "confirmed".to_string(),
            id: item.id.clone(),
            text: item.content.clone(),
        }));
    }

    // round-12 M-E：物化前重查标记边界。enqueue 门（round-11）只挡得住
    // 走候选入口的新内容；队列文件是 JSONL，老版本 app、非 Pinvou 进程、
    // 手工编辑都能塞入带标记的行——CLI 的 confirm 侧守卫
    // （`memory_marker_refused`）为此存在，app 侧 confirm 必须同规则，
    // 否则 GUI 确认就成了绕过 enqueue 门的后门。
    refuse_memory_block_marker("pending memory candidate", &item.content)?;

    match item.kind.as_str() {
        "preference" => write_preference_unlocked(item)?,
        "profile" if matches!(item.topic.as_str(), "call_name" | "assistant_alias") => {
            // L3 review (round-17 fixwave): this confirm arm was the last
            // unguarded label write path. It applied the pending row's RAW
            // content to the profile and re-normalized, so a wipe-shaped
            // `item.content` (hand-edited or legacy `memory_pending.jsonl`
            // row — today's shipped creators pre-clean via
            // `clean_memory_label`) normalized to "" and the emptied label
            // was persisted behind a success payload: the silent
            // data-destruction class the incoming-value guard
            // (app/commands/memory.rs), the in-lock stored guard
            // (`update_profile`), and the CLI pre-checks all refuse. Judge
            // the content with the shared predicate BEFORE mutating the
            // profile, under the same write lock as the write-back. The
            // `return` below leaves the pending row UNCONSUMED (status and
            // `updated_at` are only rewritten after this match, and
            // `write_pending_memory_unlocked` only runs at the end), so the
            // user can dismiss the candidate instead.
            let topic = item.topic.as_str();
            if profile_label_would_be_wiped(&item.content, topic) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "memory_profile_label_rejected:candidate: the {topic} label does not \
                         survive the profile normalization (at most twelve characters after the \
                         punctuation/particle strip, no question shapes, not task-like); \
                         nothing was written and the candidate stays pending — supply a \
                         shorter label and confirm again, or dismiss the candidate instead"
                    ),
                ));
            }
            // 确认一个称呼前也检查文件里保留的另一个称呼（复审 P2）：
            // normalize() 归一化的是整份档案且 load_profile 读时即归一化——
            // 若存量对侧标签在文件里是 wipe 形（update_profile 的存量守卫
            // 所保护的历史/手改形态），确认本侧的完全合法候选仍会在整档
            // 写回时把已读时被清空的对侧静默落盘抹掉。同一写锁内复用
            // 现成的存量字段检查（原始文件读取，绕过 load_profile 的读时
            // 归一化），只看保留侧；本侧由候选值整体替换，无需查。拒绝
            // 路径保持候选 pending（与上方待定值守卫同一语义）。
            let retained_topic = if item.topic == "call_name" {
                "assistant_alias"
            } else {
                "call_name"
            };
            if let Ok(stored) = stored_wipe_shaped_identity_labels() {
                if stored.contains(&retained_topic) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "memory_profile_label_rejected:stored_retained: the stored \
                             {retained_topic} label does not survive the profile normalization \
                             and confirming this candidate rewrites the whole profile, wiping \
                             it; nothing was written and the candidate stays pending — fix the \
                             stored {retained_topic} value by hand (or via its own candidate) \
                             first"
                        ),
                    ));
                }
            }
            let mut profile = load_profile()?;
            let value = item.content.clone();
            if item.topic == "call_name" {
                profile.identity.call_name = value;
            } else {
                profile.identity.assistant_alias = value;
            }
            profile.updated_at = now.clone();
            profile.normalize();
            write_json_atomic(&profile_path(), &profile)?;
        }
        "current_focus" | "recent_activity" => {
            let _ = upsert_timed_memory_unlocked(
                &item.kind,
                &item.topic,
                &item.content,
                if item.source.is_empty() {
                    "memory_candidate"
                } else {
                    &item.source
                },
                None,
            )?;
        }
        "work_context" => {
            let _ = upsert_work_context_unlocked(
                &MemorySuggestion {
                    kind: item.kind.clone(),
                    topic: item.topic.clone(),
                    content: item.content.clone(),
                    source: if item.source.is_empty() {
                        "memory_candidate".to_string()
                    } else {
                        item.source.clone()
                    },
                },
                0.86,
            )?;
        }
        _ => write_preference_unlocked(item)?,
    }

    item.status = PENDING_STATUS_CONFIRMED.to_string();
    item.updated_at = now;
    let event = MemoryWriteEvent {
        kind: item.kind.clone(),
        action: "confirmed".to_string(),
        id: item.id.clone(),
        text: item.content.clone(),
    };
    write_pending_memory_unlocked(&items)?;
    Ok(Some(event))
}

/// Outcome of ignoring a pending candidate. `AlreadyDecided` is distinct from
/// `NotFound` so callers can report the concurrency event the decided-guard
/// exists for (the user confirmed the candidate while a run was in flight)
/// instead of a misleading "did not match any item".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingIgnoreOutcome {
    /// The candidate was marked ignored; carries the write event.
    Ignored(MemoryWriteEvent),
    /// The candidate exists but already carries the user's decision
    /// (confirmed); it is kept as-is.
    AlreadyDecided,
    /// No candidate with this id exists.
    NotFound,
}

pub fn ignore_pending_memory(id: &str) -> io::Result<PendingIgnoreOutcome> {
    let _guard = write_lock().lock();
    ignore_pending_memory_unlocked(id)
}

/// Caller must hold [`write_lock`] (same critical-section contract as the
/// other `*_unlocked` mutation cores).
pub(super) fn ignore_pending_memory_unlocked(id: &str) -> io::Result<PendingIgnoreOutcome> {
    let id = clean_id(id);
    let now = Utc::now().to_rfc3339();
    let mut items = load_pending_memory()?;
    let Some(item) = items.iter_mut().find(|item| item.id == id) else {
        return Ok(PendingIgnoreOutcome::NotFound);
    };
    // A confirmed item carries the user's decision and must not be demoted to
    // ignored — not even by an organize delete acting on a snapshot taken
    // before the user confirmed (mirror of confirm_pending_memory's decided
    // short-circuit). Already-ignored items stay idempotent.
    if item.status == PENDING_STATUS_CONFIRMED {
        return Ok(PendingIgnoreOutcome::AlreadyDecided);
    }
    item.status = PENDING_STATUS_IGNORED.to_string();
    item.updated_at = now;
    let event = MemoryWriteEvent {
        kind: item.kind.clone(),
        action: "ignored".to_string(),
        id: item.id.clone(),
        text: item.content.clone(),
    };
    write_pending_memory_unlocked(&items)?;
    Ok(PendingIgnoreOutcome::Ignored(event))
}

pub fn never_pending_memory(
    id: &str,
    reason: Option<String>,
) -> io::Result<Option<MemoryWriteEvent>> {
    let _guard = write_lock().lock();
    let id = clean_id(id);
    let mut items = load_pending_memory()?;
    let Some(item) = items.iter_mut().find(|item| item.id == id) else {
        return Ok(None);
    };
    // Deliberately *not* mirroring ignore_pending_memory's decided short-circuit.
    // That guard exists because `ignore` has an automated caller (organize delete)
    // that can act on a snapshot taken before the user confirmed. `never` has no
    // automated caller — both hosts reach it only from an explicit user click
    // (`reason: "user_selected"`) — and blacklisting the content is precisely what
    // that click asks for, confirmed or not. Short-circuiting here would return
    // Ok(None), which the command maps to the same success payload as a real write,
    // so the user would be shown "不再提示" while nothing was blacklisted.
    let now = Utc::now().to_rfc3339();
    item.status = PENDING_STATUS_IGNORED.to_string();
    item.updated_at = now.clone();

    let mut never_items = load_never_memory_unlocked()?;
    if never_items
        .iter()
        .all(|never| never.pattern != item.content)
    {
        never_items.push(NeverMemoryItem {
            id: stable_id_with_prefix("never", &item.content),
            pattern: item.content.clone(),
            reason: reason
                .as_deref()
                .map(|s| clean_text(s, NEVER_REASON_MAX_CHARS))
                .unwrap_or_default(),
            created_at: now,
        });
        write_never_memory_unlocked(&never_items)?;
    }
    let event = MemoryWriteEvent {
        kind: item.kind.clone(),
        action: "never".to_string(),
        id: item.id.clone(),
        text: item.content.clone(),
    };
    write_pending_memory_unlocked(&items)?;
    Ok(Some(event))
}

pub fn load_never_memory() -> io::Result<Vec<NeverMemoryItem>> {
    load_never_memory_unlocked()
}

pub fn refresh_recent_work_expiry() -> io::Result<usize> {
    let _guard = write_lock().lock();
    let now = Utc::now();
    Ok(refresh_recent_work_expiry_unlocked(now)?
        + refresh_timed_memory_expiry_unlocked("current_focus", now)?
        + refresh_timed_memory_expiry_unlocked("recent_activity", now)?)
}

pub(super) fn refresh_recent_work_expiry_unlocked(now: DateTime<Utc>) -> io::Result<usize> {
    let mut items = load_recent_work()?;
    let mut changed = 0usize;
    for item in &mut items {
        if item.status == "active" && recent_work_is_expired(item, now) {
            item.status = "archived".to_string();
            item.updated_at = now.to_rfc3339();
            changed += 1;
        }
    }
    if changed > 0 {
        write_recent_work_unlocked(&items)?;
    }
    Ok(changed)
}

pub(super) fn refresh_timed_memory_expiry_unlocked(
    kind: &str,
    now: DateTime<Utc>,
) -> io::Result<usize> {
    let kind = normalize_timed_memory_kind(kind);
    let path = timed_memory_path(&kind);
    let mut items = load_timed_memory_file(&path, &kind)?;
    let mut changed = 0usize;
    for item in &mut items {
        if item.status == "active" && timed_memory_is_expired(item, now) {
            item.status = "archived".to_string();
            item.updated_at = now.to_rfc3339();
            changed += 1;
        }
    }
    if changed > 0 {
        write_timed_memory_file(&path, &items, &kind)?;
    }
    Ok(changed)
}

pub fn memory_enabled() -> bool {
    UserPrefs::load().memory_enabled
}

pub(super) fn disabled_runtime_snapshot(session_id: &str) -> io::Result<RuntimeMemorySnapshot> {
    let path = runtime_prompt_path(session_id);
    write_text_atomic(&path, "")?;
    Ok(RuntimeMemorySnapshot {
        session_id: session_id.to_string(),
        runtime_path: display_redacted(&path),
        block: String::new(),
        items: Vec::new(),
    })
}

fn preference_stale_paths_unlocked(
    dir: &Path,
    new_path: &Path,
    old_topic: &str,
    new_topic: &str,
) -> io::Result<Vec<PathBuf>> {
    topic_stale_paths_unlocked::<PreferenceFile, _, _>(
        dir,
        new_path,
        old_topic,
        new_topic,
        normalize_preference_topic,
        |item: &PreferenceFile| item.topic.as_str(),
    )
}

pub fn update_preference(
    id: &str,
    patch: MemoryTextPatch,
) -> io::Result<Option<TopicMutation<PreferenceFile>>> {
    let _guard = write_lock().lock();
    update_preference_unlocked(id, patch)
}

/// Caller must hold [`write_lock`]: the read-modify-write against the
/// preferences directory is only atomic together with the other mutation entry
/// points (organize's apply phase re-checks and mutates under one held lock).
pub(super) fn update_preference_unlocked(
    id: &str,
    patch: MemoryTextPatch,
) -> io::Result<Option<TopicMutation<PreferenceFile>>> {
    let _lifecycle = file_lifecycle_lock().lock();
    let id = clean_id(id);
    if id.is_empty() {
        return Ok(None);
    }
    let prefs = load_preferences_unlocked()?;
    let Some(existing) = prefs.into_iter().find(|pref| clean_id(&pref.id) == id) else {
        return Ok(None);
    };
    let topic = patch
        .topic
        .as_deref()
        .map(normalize_preference_topic)
        .unwrap_or_else(|| existing.topic.clone());
    let text = patch
        .text
        .as_deref()
        .map(|s| clean_candidate_sentence(s, PREFERENCE_TEXT_MAX_CHARS))
        .unwrap_or_else(|| existing.text.clone());
    refuse_memory_block_marker("preference", &text)?;
    if text.is_empty()
        || looks_sensitive_or_task_like(&text)
        || looks_like_profile_preference_text(&text)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "preference is empty, sensitive, or not a preference",
        ));
    }
    let new_id = stable_id_with_prefix("pref", &topic);
    let updated = PreferenceFile {
        id: new_id.clone(),
        topic: topic.clone(),
        scope: if existing.scope.is_empty() {
            "unconditional".to_string()
        } else {
            existing.scope
        },
        text,
    };
    let dir = paths::user_memory_preferences_dir();
    fs::create_dir_all(&dir)?;
    let new_path = dir.join(format!("{new_id}.json"));
    let mut stale_paths =
        preference_stale_paths_unlocked(&dir, &new_path, &existing.topic, &updated.topic)?;
    // Round-11 复审 minor:与 update_work_context 同判据——磁盘载入的
    // existing.id(clean_scalar 不限字符集)拼进清理路径前必须是单分量
    // 普通文件名,否则种植的 `"id": "../x"` 会让清理臂 remove 到偏好
    // 目录之外。非普通文件名的旧记录跳过清理。
    if is_plain_filename(&existing.id) {
        let old_path = dir.join(format!("{}.json", existing.id));
        if old_path != new_path && old_path.exists() && !stale_paths.contains(&old_path) {
            stale_paths.push(old_path);
        }
    }
    let mutation =
        commit_topic_migration_unlocked(&new_path, &updated, &stale_paths, |committed| {
            committed.id == updated.id
                && committed.topic == updated.topic
                && committed.text == updated.text
        })?;
    Ok(Some(mutation))
}

pub fn delete_preference(id: &str) -> io::Result<bool> {
    let _guard = write_lock().lock();
    delete_preference_unlocked(id)
}

/// Caller must hold [`write_lock`] (see [`update_preference_unlocked`]).
pub(super) fn delete_preference_unlocked(id: &str) -> io::Result<bool> {
    let id = clean_id(id);
    if id.is_empty() {
        return Ok(false);
    }
    let dir = paths::user_memory_preferences_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let file_id = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(clean_id)
            .unwrap_or_default();
        let matched_by_file = file_id == id;
        let matched_by_body = crate::platform::filesystem::read_private_data_file(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<PreferenceFile>(&raw).ok())
            .map(|pref| clean_id(&pref.id) == id)
            .unwrap_or(false);
        if matched_by_file || matched_by_body {
            fs::remove_file(path)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// The shared preference read for both surfaces: the same self-heal-on-read
/// reconcile as the GUI command, without its `cleanup_warning` (the warning
/// surfaces through [`list_preferences_with_cleanup`], which the CLI's
/// list/doctor lanes use directly).
pub fn list_preferences() -> io::Result<Vec<PreferenceFile>> {
    list_preferences_with_cleanup().map(|result| result.value)
}

pub fn list_preferences_with_cleanup() -> io::Result<TopicRead<Vec<PreferenceFile>>> {
    let _lifecycle = file_lifecycle_lock().lock();
    load_preferences_with_cleanup_unlocked()
}

fn load_preferences_unlocked() -> io::Result<Vec<PreferenceFile>> {
    load_preferences_with_cleanup_unlocked().map(|result| result.value)
}

fn load_preferences_with_cleanup_unlocked() -> io::Result<TopicRead<Vec<PreferenceFile>>> {
    let dir = paths::user_memory_preferences_dir();
    recover_directory_json_files_unlocked::<PreferenceFile>(&dir)?;
    let reconciliation = reconcile_topic_migration_journals_unlocked::<PreferenceFile>(&dir)?;
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(TopicRead {
                value: Vec::new(),
                cleanup_warning: reconciliation.cleanup_warning,
            });
        }
        Err(err) => return Err(err),
    };
    let mut records = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if reconciliation.hidden_files.contains(&path) {
            continue;
        }
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let raw = read_text_recovering_unlocked(&path, &|raw| {
            serde_json::from_str::<PreferenceFile>(raw).is_ok()
        })?;
        let mut pref = serde_json::from_str::<PreferenceFile>(&raw).map_err(invalid_data)?;
        pref.id = clean_scalar(&pref.id);
        if pref.id.is_empty() {
            pref.id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .map(clean_scalar)
                .unwrap_or_default();
        }
        pref.topic = normalize_preference_topic(&pref.topic);
        pref.scope = clean_scalar(&pref.scope);
        pref.text = clean_scalar(&pref.text);
        if !pref.text.is_empty() && !looks_like_profile_preference_text(&pref.text) {
            records.push((path, pref));
        }
    }
    let (mut out, authority_cleanup_failures) =
        resolve_topic_authorities(records, |item| &item.topic, |item| &item.id);
    out.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.text.cmp(&b.text)));
    let mut cleanup_parts = Vec::new();
    if let Some(base) = reconciliation.cleanup_warning {
        cleanup_parts.push(base);
    }
    cleanup_parts.extend(authority_cleanup_failures);
    Ok(TopicRead {
        value: out,
        cleanup_warning: (!cleanup_parts.is_empty()).then(|| cleanup_parts.join("; ")),
    })
}

fn write_preference_unlocked(item: &PendingMemoryItem) -> io::Result<()> {
    if looks_like_profile_preference_text(&item.content) {
        return Ok(());
    }
    let topic = normalize_preference_topic(&item.topic);
    let id = stable_id_with_prefix("pref", &topic);
    let preference = PreferenceFile {
        id: id.clone(),
        topic: topic.clone(),
        scope: "unconditional".to_string(),
        text: item.content.clone(),
    };
    let dir = paths::user_memory_preferences_dir();
    fs::create_dir_all(&dir)?;
    let target = dir.join(format!("{id}.json"));
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path == target || path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let same_topic = crate::platform::filesystem::read_private_data_file(&path)
                .ok()
                .and_then(|raw| serde_json::from_str::<PreferenceFile>(&raw).ok())
                .map(|pref| normalize_preference_topic(&pref.topic) == topic)
                .unwrap_or(false);
            if same_topic {
                let _ = fs::remove_file(path);
            }
        }
    }
    write_json_atomic(&target, &preference)
}

fn blocked_by_never_memory_unlocked(content: &str) -> io::Result<bool> {
    // Compare the full final sanitized content, never a 120-char prefix: the
    // work_context and timed stores retain up to 160 / 180 chars, so a never
    // rule matching only the retained tail must still block here (callers
    // pass content already bounded by its destination store's cap). The
    // stored patterns themselves stay bounded by `load_never_memory_unlocked`.
    let content = clean_text(content, usize::MAX);
    if content.is_empty() {
        return Ok(false);
    }
    Ok(load_never_memory_unlocked()?.iter().any(|never| {
        never.pattern == content
            || (!never.pattern.is_empty()
                && (content.contains(&never.pattern) || never.pattern.contains(&content)))
    }))
}

/// Lock-acquiring entry for callers outside the write critical section
/// (review apply) that still need the full-store never guard, not just the
/// bounded prompt window.
pub(super) fn blocked_by_never_memory(content: &str) -> io::Result<bool> {
    let _guard = write_lock().lock();
    blocked_by_never_memory_unlocked(content)
}

fn load_never_memory_unlocked() -> io::Result<Vec<NeverMemoryItem>> {
    load_jsonl_recovering(&never_memory_path(), |item: &mut NeverMemoryItem| {
        item.id = clean_id(&item.id);
        item.pattern = clean_text(&item.pattern, 120);
        item.reason = clean_text(&item.reason, NEVER_REASON_MAX_CHARS);
        !item.id.is_empty() && !item.pattern.is_empty()
    })
}

pub(super) fn write_never_memory_unlocked(items: &[NeverMemoryItem]) -> io::Result<()> {
    write_jsonl_store(
        &never_memory_path(),
        compact_never_memory_items(items),
        |item| (&item.id, &item.pattern),
    )
}

fn compact_never_memory_items(items: &[NeverMemoryItem]) -> Vec<NeverMemoryItem> {
    let mut normalized: Vec<NeverMemoryItem> = items
        .iter()
        .filter_map(|item| {
            let mut item = item.clone();
            item.id = clean_id(&item.id);
            item.pattern = clean_text(&item.pattern, 120);
            item.reason = clean_text(&item.reason, NEVER_REASON_MAX_CHARS);
            (!item.id.is_empty() && !item.pattern.is_empty()).then_some(item)
        })
        .collect();
    normalized.sort_by(newest_never_memory_cmp);
    // Single-bucket store: dedupe by first-seen pattern, then truncate to
    // the capacity cap (equivalent to the old dedupe + break single pass);
    // the active bucket stays empty when reusing the two-bucket skeleton.
    let mut deduped: Vec<NeverMemoryItem> = Vec::new();
    for item in normalized {
        if !deduped
            .iter()
            .any(|existing| existing.pattern == item.pattern)
        {
            deduped.push(item);
        }
    }
    compact_two_buckets(
        deduped,
        |_| true,
        newest_never_memory_cmp,
        |_| false,
        0,
        NEVER_MEMORY_MAX_STORED,
    )
}

pub(super) fn write_recent_work_unlocked(items: &[RecentWorkItem]) -> io::Result<()> {
    write_jsonl_store(
        &recent_work_path(),
        compact_recent_work_items(items),
        |item| (&item.id, &item.title),
    )
}

fn compact_recent_work_items(items: &[RecentWorkItem]) -> Vec<RecentWorkItem> {
    compact_two_buckets(
        items.to_vec(),
        |item| {
            normalize_recent_work(item);
            !item.id.is_empty() && !item.title.is_empty()
        },
        |a, b| {
            parse_time(&b.last_hit)
                .cmp(&parse_time(&a.last_hit))
                .then_with(|| b.updated_at.cmp(&a.updated_at))
        },
        |item| item.status == "active",
        RECENT_WORK_ACTIVE_MAX_STORED,
        RECENT_WORK_ARCHIVED_MAX_STORED,
    )
}

/// Normalize a binary "active or archived" status: the recent_work and timed
/// stores each had an identical match; converge here so they cannot drift.
fn normalize_status_active_or_archived(status: &str) -> String {
    match clean_text(status, 20).as_str() {
        "active" => "active".to_string(),
        _ => "archived".to_string(),
    }
}

fn normalize_recent_work(item: &mut RecentWorkItem) {
    item.id = clean_id(&item.id);
    item.title = clean_text(&item.title, 50);
    item.summary = clean_text(&item.summary, 80);
    item.status = normalize_status_active_or_archived(&item.status);
    item.source = clean_text(&item.source, 40);
}

pub(super) fn normalize_work_context(item: &mut WorkContextFile) {
    item.id = clean_id(&item.id);
    item.kind = "work_context".to_string();
    item.topic = normalize_work_context_topic(&item.topic);
    item.text = clean_text(&item.text, WORK_CONTEXT_TEXT_MAX_CHARS);
    item.source = clean_text(&item.source, 40);
    if item.id.is_empty() && !item.topic.is_empty() {
        item.id = stable_id_with_prefix("ctx", &item.topic);
    }
}

fn timed_memory_path(kind: &str) -> PathBuf {
    if normalize_timed_memory_kind(kind) == "recent_activity" {
        recent_activity_path()
    } else {
        current_focus_path()
    }
}

fn normalize_timed_memory(item: &mut TimedMemoryItem) {
    item.id = clean_id(&item.id);
    item.kind = normalize_timed_memory_kind(&item.kind);
    item.topic = normalize_timed_memory_topic(&item.kind);
    item.text = clean_text(&item.text, TIMED_TEXT_MAX_CHARS);
    item.source = clean_text(&item.source, 40);
    item.status = normalize_status_active_or_archived(&item.status);
    item.ttl_days = item.ttl_days.clamp(1, TIMED_MEMORY_MAX_TTL_DAYS);
}

/// Whitespace-normalized content identity: collapse every whitespace run to
/// a single space and case-fold (the old "" join collapsed "a b" and "ab"
/// into the same key). `pending_content_key` and `timed_memory_text_key`
/// share this core so the two stores cannot drift apart on the identity
/// rule. The most aggressive merging is still backed by the bigram
/// similarity in `timed_memory_texts_are_related`.
fn normalized_content_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Content-identity key for the timed store (inputs are already capped by
/// `normalize_*`, the `clean_text` re-cap is defense in depth).
fn timed_memory_text_key(text: &str) -> String {
    normalized_content_key(&clean_text(text, 120))
}

fn timed_memory_texts_are_related(left: &str, right: &str) -> bool {
    let left = memory_similarity_bigrams(left);
    let right = memory_similarity_bigrams(right);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    let shared = left.iter().filter(|token| right.contains(token)).count();
    let smaller = left.len().min(right.len()).max(1);
    shared >= 3 && shared * 100 / smaller >= 30
}

fn memory_texts_cover_same_fact(left: &str, right: &str) -> bool {
    let left_key = timed_memory_text_key(left);
    let right_key = timed_memory_text_key(right);
    !left_key.is_empty()
        && !right_key.is_empty()
        && (left_key == right_key
            || left_key.contains(&right_key)
            || right_key.contains(&left_key)
            || timed_memory_texts_are_related(left, right))
}

fn memory_similarity_bigrams(value: &str) -> Vec<String> {
    let normalized: String = clean_text(value, 180)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(c))
        .collect();
    let chars = normalized.chars().collect::<Vec<_>>();
    if chars.len() < 2 {
        return Vec::new();
    }
    let mut out = Vec::new();
    for window in chars.windows(2) {
        let token = window.iter().collect::<String>();
        if !out.contains(&token) {
            out.push(token);
        }
    }
    out
}

fn timed_memory_is_expired(item: &TimedMemoryItem, now: DateTime<Utc>) -> bool {
    parse_time(&item.last_hit)
        .map(|last_hit| now.signed_duration_since(last_hit) > Duration::days(item.ttl_days))
        .unwrap_or(false)
}

pub(super) fn active_timed_memory(
    items: &[TimedMemoryItem],
    now: DateTime<Utc>,
) -> Vec<&TimedMemoryItem> {
    let mut active: Vec<&TimedMemoryItem> = items
        .iter()
        .filter(|item| item.status == "active" && !timed_memory_is_expired(item, now))
        .collect();
    active.sort_by(|a, b| {
        parse_time(&b.last_hit)
            .cmp(&parse_time(&a.last_hit))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    active
}

fn recent_work_is_expired(item: &RecentWorkItem, now: DateTime<Utc>) -> bool {
    // `expires_at` is written from the caller's configured `ttl_days` on upsert;
    // a hardcoded 14-day `last_hit` check on top of it used to defeat ttl_days
    // > 14 (e.g. 30-day entries expired after 14 idle days). Only legacy rows
    // with an unparseable/missing `expires_at` fall back to the default idle TTL.
    if let Some(expires_at) = parse_time(&item.expires_at) {
        return expires_at <= now;
    }
    parse_time(&item.last_hit)
        .map(|last_hit| {
            now.signed_duration_since(last_hit) > Duration::days(RECENT_WORK_DEFAULT_TTL_DAYS)
        })
        .unwrap_or(false)
}

pub(super) fn active_recent_work(
    items: &[RecentWorkItem],
    now: DateTime<Utc>,
) -> Vec<&RecentWorkItem> {
    let mut active: Vec<&RecentWorkItem> = items
        .iter()
        .filter(|item| item.status == "active" && !recent_work_is_expired(item, now))
        .collect();
    active.sort_by(|a, b| {
        parse_time(&b.last_hit)
            .cmp(&parse_time(&a.last_hit))
            .then_with(|| b.updated_at.cmp(&a.updated_at))
    });
    active
}

/// Canonical pending-candidate kind: recognized kinds pass through,
/// `recent_work` folds into `current_focus`, everything else lands in the
/// `preference` default bucket. Shared by the suggestion→candidate mapping
/// and the on-disk record normalization so the two cannot drift.
fn normalize_pending_kind(kind: &str) -> String {
    match kind {
        "profile" => "profile".to_string(),
        "work_context" => "work_context".to_string(),
        "current_focus" => "current_focus".to_string(),
        "recent_activity" => "recent_activity".to_string(),
        "recent_work" => "current_focus".to_string(),
        _ => "preference".to_string(),
    }
}

pub(super) fn pending_item_from_suggestion(
    suggestion: MemorySuggestion,
) -> io::Result<PendingMemoryItem> {
    let kind = normalize_pending_kind(clean_text(&suggestion.kind, 20).as_str());
    let mut topic = clean_text(&suggestion.topic, 40);
    if kind == "preference" {
        topic = normalize_preference_topic(&topic);
    }
    let content = clean_text(&suggestion.content, PENDING_CONTENT_MAX_CHARS);
    if content.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "memory candidate content is empty",
        ));
    }
    // round-11 审：suggest_memory 是内容入块的正式入口，必须与其他内容
    // 通道（llm_review.rs / organize.rs / CLI memory add）执行同一条
    // `<pinvou_user_memory>` 边界规则——含标记的候选一旦被用户确认落库，
    // render 会原样插进模型可见块，等于持久化的跨会话注入。在候选入口
    // 拒绝（单咽喉点），而不是在每个确认/写入分支各补一道。
    if contains_memory_block_marker(&content) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "memory candidate contains a prompt-block marker",
        ));
    }
    let invalid = if matches!(
        kind.as_str(),
        "current_focus" | "recent_activity" | "work_context"
    ) {
        looks_sensitive(&content)
    } else {
        kind != "profile" && looks_sensitive_or_task_like(&content)
    };
    if invalid {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "memory candidate looks sensitive or task-like",
        ));
    }
    let source = clean_text(&suggestion.source, 40);
    let id = stable_id_with_prefix("pending", &format!("{kind}:{topic}:{content}"));
    Ok(PendingMemoryItem {
        id,
        kind,
        topic,
        content,
        source,
        status: PENDING_STATUS_PENDING.to_string(),
        seen_count: 1,
        created_at: String::new(),
        updated_at: String::new(),
    })
}

fn normalize_pending_memory(item: &mut PendingMemoryItem) {
    item.id = clean_id(&item.id);
    item.kind = normalize_pending_kind(clean_text(&item.kind, 20).as_str());
    item.topic = clean_text(&item.topic, 40);
    item.content = clean_text(&item.content, 120);
    item.source = clean_text(&item.source, 40);
    item.status = match clean_text(&item.status, 30).as_str() {
        PENDING_STATUS_CONFIRMED => PENDING_STATUS_CONFIRMED.to_string(),
        PENDING_STATUS_IGNORED => PENDING_STATUS_IGNORED.to_string(),
        _ => PENDING_STATUS_PENDING.to_string(),
    };
}

fn pending_content_key(item: &PendingMemoryItem) -> String {
    format!("{}:{}", item.kind, normalized_content_key(&item.content))
}

pub(super) fn write_pending_memory_unlocked(items: &[PendingMemoryItem]) -> io::Result<()> {
    write_jsonl_store(
        &pending_memory_path(),
        compact_pending_memory_items(items),
        |item| (&item.id, &item.content),
    )
}

fn compact_pending_memory_items(items: &[PendingMemoryItem]) -> Vec<PendingMemoryItem> {
    compact_two_buckets(
        items.to_vec(),
        |item| {
            normalize_pending_memory(item);
            !item.id.is_empty() && !item.content.is_empty()
        },
        newest_pending_memory_cmp,
        // After normalize_pending_memory only pending/confirmed/ignored
        // remain; the observed state has no producer, and unknown values
        // land in the pending bucket as well.
        |item| item.status == PENDING_STATUS_PENDING,
        PENDING_MEMORY_ACTIVE_MAX_STORED,
        PENDING_MEMORY_RESOLVED_MAX_STORED,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_redacted_folds_storage_root_prefix() {
        crate::platform::test_support::with_temp_home("pinvou-redact-test", || {
            let home = crate::platform::paths::pinvou3_home();
            let under = home.join("user/memory/snapshot.md");
            assert_eq!(
                display_redacted(&under),
                "~/.pinvou3/user/memory/snapshot.md"
            );
            let outside = std::env::temp_dir().join("elsewhere/notes.md");
            assert_eq!(display_redacted(&outside), outside.display().to_string());
            // 相对路径原样保留(展示字段不构造相对路径,此处只钉不误伤)。
            let relative = std::path::Path::new("notes.md");
            assert_eq!(display_redacted(relative), "notes.md");
        });
    }

    #[test]
    fn recent_work_ttl_overrides_fourteen_day_last_hit_expiry() {
        crate::platform::test_support::with_temp_home("pinvou-recent-work-ttl", || {
            let now = Utc::now();
            let item = upsert_recent_work(RecentWorkPatch {
                id: Some("long-ttl".to_string()),
                title: "季度长期项目".to_string(),
                summary: None,
                source: Some("test".to_string()),
                ttl_days: Some(30),
            })
            .expect("upsert recent work");
            let expires = parse_time(&item.expires_at).expect("parse expires_at");
            assert!(
                expires > now + Duration::days(29),
                "configured 30-day ttl must drive expires_at: {item:?}"
            );

            let aged = RecentWorkItem {
                last_hit: (now - Duration::days(20)).to_rfc3339(),
                expires_at: (now + Duration::days(10)).to_rfc3339(),
                ..item
            };
            let active = active_recent_work(std::slice::from_ref(&aged), now);
            assert_eq!(
                active.len(),
                1,
                "30-day ttl entry last hit 20 days ago must stay active"
            );
        });
    }

    #[test]
    fn runtime_snapshot_payloads_carry_redacted_paths() {
        crate::platform::test_support::with_temp_home("pinvou-runtime-redact", || {
            let snapshot = disabled_runtime_snapshot("sess-redact-1").expect("disabled snapshot");
            assert!(
                !snapshot.runtime_path.contains(
                    crate::platform::paths::pinvou3_home()
                        .display()
                        .to_string()
                        .as_str()
                ),
                "runtime_path must not leak the absolute storage root: {}",
                snapshot.runtime_path
            );
            assert!(snapshot.runtime_path.starts_with("~/.pinvou3/"));
        });
    }
}
