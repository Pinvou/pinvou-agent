//! Best-effort per-turn timing + token usage events.
//!
//! This intentionally stays outside SavedSession/messages so timing telemetry
//! never changes model context, session schema, or artifact behavior.
//!
//! 2026-07 升级:`assistant_done` 事件追加 `usage`(input/output/cache tokens)字段,
//! 作为内部诊断数据源。老 session 的旧事件无 usage 字段,反序列化按缺失处理
//! (`Option`),Timeline API 对老 session 也安全返回。

#[cfg(any(feature = "benchmark-hooks", test))]
use std::collections::HashSet;
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use chrono::Utc;

use crate::features::sessions::SessionStore;
use serde::{Deserialize, Serialize};
use serde_json::json;

static TURN_SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_TURNS: OnceLock<Mutex<HashMap<String, VecDeque<ActiveTurnTiming>>>> = OnceLock::new();
#[cfg(any(feature = "benchmark-hooks", test))]
static EVAL_OBSERVATION_SESSIONS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// Fixed-schema, content-free breakdown of one Engine acquisition.
///
/// These numbers are stored in the existing local timing sidecar so cold and
/// warm startup can be compared without sending diagnostics elsewhere. Keep
/// this schema numeric and bounded: session content, paths, model names and
/// raw errors must never be added here.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct EngineAcquireTiming {
    pub kind: &'static str,
    pub total_ms: u64,
    pub runtime_lock_ms: u64,
    pub prepare_model_ms: u64,
    pub reclaim_ms: u64,
    pub finalize_bridge_ms: u64,
    pub tool_setup_ms: u64,
    pub materialize_skills_ms: u64,
    pub spawn_engine_ms: u64,
    pub load_session_ms: u64,
    pub sync_session_ms: u64,
}

#[derive(Debug)]
struct ActiveTurnTiming {
    turn_id: String,
    engine_acquire: Option<EngineAcquireTiming>,
    engine_ready_timestamp: Option<i64>,
    first_output_timestamp: Option<i64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    recorded_first_events: HashSet<&'static str>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    tool_calls: u64,
    #[cfg(any(feature = "benchmark-hooks", test))]
    tool_failures: u64,
}

impl ActiveTurnTiming {
    fn new(turn_id: String) -> Self {
        Self {
            turn_id,
            engine_acquire: None,
            engine_ready_timestamp: None,
            first_output_timestamp: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            recorded_first_events: HashSet::new(),
            #[cfg(any(feature = "benchmark-hooks", test))]
            tool_calls: 0,
            #[cfg(any(feature = "benchmark-hooks", test))]
            tool_failures: 0,
        }
    }
}

/// 防止诊断命令吞入异常增长的 sidecar。当前每轮最多记录六条生命周期事件，
/// 32 MiB 仍足以覆盖大量对话；超限时明确报错，不返回会被误解为空会话的假结果。
const MAX_TIMING_FILE_BYTES: u64 = 32 * 1024 * 1024;

fn active_turns() -> &'static Mutex<HashMap<String, VecDeque<ActiveTurnTiming>>> {
    ACTIVE_TURNS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(any(feature = "benchmark-hooks", test))]
fn eval_observation_sessions() -> &'static Mutex<HashSet<String>> {
    EVAL_OBSERVATION_SESSIONS.get_or_init(|| Mutex::new(HashSet::new()))
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub(crate) fn register_eval_observation(session_id: &str) {
    if let Ok(mut sessions) = eval_observation_sessions().lock() {
        sessions.insert(session_id.to_string());
    }
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub(crate) fn unregister_eval_observation(session_id: &str) {
    if let Ok(mut sessions) = eval_observation_sessions().lock() {
        sessions.remove(session_id);
    }
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub(crate) fn eval_observation_enabled(session_id: &str) -> bool {
    eval_observation_sessions()
        .lock()
        .is_ok_and(|sessions| sessions.contains(session_id))
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn new_turn_id(session_id: &str) -> String {
    let seq = TURN_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("turn_{}_{}", now_ms(), seq)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        + "_"
        + &session_id.chars().take(8).collect::<String>()
}

fn append_event(session_id: &str, entry: serde_json::Value) {
    let path = crate::platform::paths::session_timing_events(session_id);
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            eprintln!("[timing] create dir failed ({}): {e}", parent.display());
            return;
        }
    }
    let mut line = entry.to_string();
    line.push('\n');
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(line.as_bytes()));
    if let Err(e) = result {
        eprintln!("[timing] append failed ({}): {e}", path.display());
    }
}

/// 单轮 token usage 快照(随 `assistant_done` 落盘)。
///
/// 记录上游 `deepseek_tui::models::Usage` 中当前诊断需要的主要 token 字段。
/// 老 session 的旧事件缺这些字段时按 0 读取(见 `read_timeline`)。这里不做金额
/// 换算,也不宣称覆盖 provider 的全部计费维度。
///
/// - `input_tokens` / `output_tokens`:基础输入输出(u32 升 u64)。
/// - `cache_hit_tokens` / `cache_miss_tokens`:Anthropic 风格 prompt cache 命中 /
///   未命中(u32 升 u64)。非 Anthropic provider 全为 0。
/// - `cache_write_tokens`:`cache_creation_input_tokens`,按 cache-write 计费
///   (具体费率由 provider 决定)。
/// - `reasoning_tokens`:推理 token。
/// - `context_window`: context window for the active route. Hydration uses it as the usage
///   denominator; legacy events default to zero and omit the percentage.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct TurnUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_tokens: u64,
    pub cache_miss_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub context_window: u64,
}

pub fn start_turn(session_id: &str) -> String {
    let turn_id = new_turn_id(session_id);
    if let Ok(mut map) = active_turns().lock() {
        map.entry(session_id.to_string())
            .or_default()
            .push_back(ActiveTurnTiming::new(turn_id.clone()));
    }
    append_event(
        session_id,
        json!({
            "event": "user_start",
            "session_id": session_id,
            "turn_id": turn_id.clone(),
            "timestamp": now_ms(),
            "ts": Utc::now().to_rfc3339(),
        }),
    );
    turn_id
}

/// On session deletion, clear its residual unpaired turn queues (map keys
/// accumulate per session id and would grow unbounded over the app lifetime
/// without this).
pub fn clear_session(session_id: &str) {
    if let Ok(mut map) = active_turns().lock() {
        map.remove(session_id);
    }
}

/// Test probe: whether this session still has unpaired turn-queue entries (for deletion-path regression assertions).
#[cfg(test)]
pub(crate) fn has_queued_active_turn(session_id: &str) -> bool {
    active_turns()
        .lock()
        .map(|map| map.contains_key(session_id))
        .unwrap_or(false)
}

/// Test probe: queue length for this session (1 means exactly the single
/// in-flight turn; admission-race tests assert a rejected submit leaves it
/// at 1 rather than enqueueing a ghost second entry).
#[cfg(test)]
pub(crate) fn has_extra_queued_turns(session_id: &str) -> bool {
    active_turns()
        .lock()
        .map(|map| map.get(session_id).is_some_and(|queue| queue.len() > 1))
        .unwrap_or(false)
}

/// 旧调用点(无 usage):落盘不带 usage 字段,reader API 反序列化为 None。
/// 保留是为了不强迫所有调用点同步升级(app/commands 各命令的 send_error 兜底等)。
pub fn finish_turn(session_id: &str, status: &str, error: Option<&str>) {
    finish_turn_with_usage(session_id, status, error, None);
}

/// 是否有未收口的在途回合（start_turn 已登记、finish_turn 未弹出）。
/// 用于跨会话安全守卫（如禁止在同工作区会话运行中切换 Git 分支）。
pub fn has_active_turn(session_id: &str) -> bool {
    active_turns()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session_id)
        .is_some_and(|queue| !queue.is_empty())
}

/// Records post-compaction context usage without creating a turn.
///
/// Manual and automatic compaction do not call `start_turn`, and `TurnComplete` carries zero
/// usage for this path. The standalone snapshot lets hydration restore the compacted estimate
/// without changing turn statistics.
pub fn record_context_snapshot(session_id: &str, input_tokens: u64, context_window: u64) {
    if input_tokens == 0 {
        return;
    }
    append_event(
        session_id,
        json!({
            "event": "context_snapshot",
            "session_id": session_id,
            "turn_id": format!("context-snapshot-{}", now_ms()),
            "timestamp": now_ms(),
            "ts": Utc::now().to_rfc3339(),
            "usage": {
                "input_tokens": input_tokens,
                "context_window": context_window,
            },
        }),
    );
}

/// 收尾本轮并把 usage 落进 `assistant_done` 事件。
///
/// `usage: Option<TurnUsage>` —— None 时(老路径 / 失败兜底)不写 usage 字段,
/// reader API 按缺失处理。Some 时写入 6 个 token 计数。
pub fn finish_turn_with_usage(
    session_id: &str,
    status: &str,
    error: Option<&str>,
    usage: Option<TurnUsage>,
) {
    finish_turn_internal(
        session_id,
        status,
        error,
        usage,
        #[cfg(any(feature = "benchmark-hooks", test))]
        None,
        #[cfg(any(feature = "benchmark-hooks", test))]
        false,
    );
}

/// Engine 为本轮构建的授权工具目录摘要。
///
/// 这是进入每一步动态激活前的目录，不等同于某次模型请求实际携带的工具集合。
/// 只记录数量、序列化字节数和 SHA-256，不持久化完整工具 Schema。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg(any(feature = "benchmark-hooks", test))]
pub struct ToolCatalogSummary {
    pub catalog_count: u64,
    pub catalog_bytes: u64,
    pub catalog_sha256: String,
}

#[cfg(any(feature = "benchmark-hooks", test))]
impl ToolCatalogSummary {
    pub fn from_serialized_catalog(catalog_count: usize, catalog_json: &[u8]) -> Self {
        Self {
            catalog_count: catalog_count as u64,
            catalog_bytes: catalog_json.len() as u64,
            catalog_sha256: crate::platform::hashing::sha256_hex(catalog_json),
        }
    }
}

/// 记录带授权工具目录摘要的 turn 终态。
#[cfg(any(feature = "benchmark-hooks", test))]
pub fn finish_turn_with_observation(
    session_id: &str,
    status: &str,
    error: Option<&str>,
    usage: Option<TurnUsage>,
    authorized_tool_catalog: Option<ToolCatalogSummary>,
) {
    finish_turn_internal(
        session_id,
        status,
        error,
        usage,
        authorized_tool_catalog,
        true,
    );
}

fn finish_turn_internal(
    session_id: &str,
    status: &str,
    error: Option<&str>,
    usage: Option<TurnUsage>,
    #[cfg(any(feature = "benchmark-hooks", test))] authorized_tool_catalog: Option<
        ToolCatalogSummary,
    >,
    #[cfg(any(feature = "benchmark-hooks", test))] include_observation: bool,
) {
    // Only one turn per session is in flight at a time (turn-lock
    // serialization), so the finishing turn is always the last one queued;
    // take from the tail. Earlier entries can only be stale ids left by the
    // "canceled before submit" path (start_turn followed by
    // emit_unsubmitted_interrupted_terminal_for_epoch, no assistant_done) — popping
    // FIFO would attribute assistant_done to the stale turn and leave the
    // real id stuck in the queue forever. Clear the whole queue here;
    // stale turns produce no terminal event.
    let active_turn = active_turns().lock().ok().and_then(|mut map| {
        let id = map.get_mut(session_id)?.pop_back();
        map.remove(session_id);
        id
    });

    let Some(active_turn) = active_turn else {
        return;
    };

    let mut entry = json!({
        "event": "assistant_done",
        "session_id": session_id,
        "turn_id": active_turn.turn_id,
        "timestamp": now_ms(),
        "ts": Utc::now().to_rfc3339(),
        "status": status,
        "error": error,
    });
    if let Some(engine_acquire) = active_turn.engine_acquire {
        entry["engine_startup"] = json!({
            "engine_ready_timestamp": active_turn.engine_ready_timestamp,
            "first_output_timestamp": active_turn.first_output_timestamp,
            "engine_acquire": engine_acquire,
        });
    }
    if let Some(u) = usage {
        entry["usage"] = json!({
            "input_tokens": u.input_tokens,
            "output_tokens": u.output_tokens,
            "cache_hit_tokens": u.cache_hit_tokens,
            "cache_miss_tokens": u.cache_miss_tokens,
            "cache_write_tokens": u.cache_write_tokens,
            "reasoning_tokens": u.reasoning_tokens,
            "context_window": u.context_window,
        });
    }
    #[cfg(any(feature = "benchmark-hooks", test))]
    if include_observation {
        entry["tool_calls"] = json!(active_turn.tool_calls);
        entry["tool_failures"] = json!(active_turn.tool_failures);
        if let Some(catalog) = authorized_tool_catalog {
            entry["authorized_tool_catalog"] = serde_json::to_value(catalog).unwrap_or_default();
        }
    }
    append_event(session_id, entry);
}

#[cfg(any(feature = "benchmark-hooks", test))]
fn record_first_event(session_id: &str, event: &'static str, tool_name: Option<&str>) {
    // Take the tail: consistent with finish_turn_internal's tail-pop
    // semantics — earlier entries are stale turns left by "canceled before
    // submit"; observation events must land on the truly in-flight turn.
    let turn_id = active_turns().lock().ok().and_then(|mut map| {
        let active = map.get_mut(session_id)?.back_mut()?;
        active
            .recorded_first_events
            .insert(event)
            .then(|| active.turn_id.clone())
    });
    let Some(turn_id) = turn_id else {
        return;
    };
    append_event(
        session_id,
        json!({
            "event": event,
            "session_id": session_id,
            "turn_id": turn_id,
            "timestamp": now_ms(),
            "ts": Utc::now().to_rfc3339(),
            "tool_name": tool_name,
        }),
    );
}

/// Record Engine readiness once for the currently admitted turn. Calls made
/// outside a turn (for example an eval prepare step) intentionally stay out of
/// the interactive startup sample.
pub fn record_engine_ready(session_id: &str, timing: EngineAcquireTiming) {
    if let Ok(mut map) = active_turns().lock()
        && let Some(active) = map.get_mut(session_id).and_then(VecDeque::back_mut)
        && active.engine_acquire.is_none()
    {
        active.engine_acquire = Some(timing);
        active.engine_ready_timestamp = Some(now_ms());
    }
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_engine_turn_started(session_id: &str) {
    record_first_event(session_id, "engine_turn_started", None);
}

/// Capture the first user-visible text delta for startup diagnostics. Empty
/// deltas are intentionally excluded from this production metric.
pub fn record_first_output(session_id: &str) {
    if let Ok(mut map) = active_turns().lock()
        && let Some(active) = map.get_mut(session_id).and_then(VecDeque::back_mut)
        && active.first_output_timestamp.is_none()
    {
        active.first_output_timestamp = Some(now_ms());
    }
}

/// Preserve the benchmark milestone's historical "first MessageDelta event"
/// semantics, including an empty delta.
#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_first_message_delta(session_id: &str) {
    record_first_event(session_id, "first_message_delta", None);
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_tool_started(session_id: &str, tool_name: &str) {
    if let Ok(mut map) = active_turns().lock() {
        if let Some(active) = map.get_mut(session_id).and_then(VecDeque::back_mut) {
            active.tool_calls = active.tool_calls.saturating_add(1);
        }
    }
    record_first_event(session_id, "first_tool_call_started", Some(tool_name));
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_tool_completed(session_id: &str, tool_name: &str, success: bool) {
    if !success {
        if let Ok(mut map) = active_turns().lock() {
            if let Some(active) = map.get_mut(session_id).and_then(VecDeque::back_mut) {
                active.tool_failures = active.tool_failures.saturating_add(1);
            }
        }
    }
    record_first_event(session_id, "first_tool_call_completed", Some(tool_name));
}

/// Record an additional milestone without consuming the active turn id.
#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_milestone(session_id: &str, milestone: &str) {
    record_milestone_meta(session_id, milestone, serde_json::Value::Null);
}

/// Record an additional milestone with bounded structured metadata.
#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_milestone_meta(session_id: &str, milestone: &str, meta: serde_json::Value) {
    let turn_id = active_turns().lock().ok().and_then(|map| {
        map.get(session_id)
            .and_then(|queue| queue.back())
            .map(|active| active.turn_id.clone())
    });
    let Some(turn_id) = turn_id else { return };
    let mut entry = json!({
        "event": milestone,
        "session_id": session_id,
        "turn_id": turn_id,
        "timestamp": now_ms(),
        "ts": Utc::now().to_rfc3339(),
    });
    if let (Some(target), Some(source)) = (entry.as_object_mut(), meta.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    append_event(session_id, entry);
}

fn append_recovery_event(store: &SessionStore, session_id: &str, entry: serde_json::Value) {
    // Deletion takes this gate before removing the durable record and its sidecars.
    let _mutation = store.scheduled_mutation.lock();
    if store.chat_session_record_present(session_id) == Some(true) {
        append_event(session_id, entry);
    }
}

/// The foreground turn group that would own a foreground recovery receipt
/// admitted at this instant (the newest active turn queued for the session).
/// Callers that enqueue persistence asynchronously capture this at admission
/// time so a later terminal `finish_turn` (which pops the active queue) or a
/// newer turn cannot drop or re-attribute an already-admitted receipt.
pub fn current_foreground_turn_id(session_id: &str) -> Option<String> {
    active_turns().lock().ok().and_then(|map| {
        map.get(session_id)
            .and_then(|q| q.back())
            .map(|t| t.turn_id.clone())
    })
}

/// Persist content-free recovery receipts beside the existing resumable transcript.
/// Legacy synchronous entry point: foreground receipts fall back to the
/// then-current active turn lookup.
pub fn record_model_recovery(
    store: &SessionStore,
    session_id: &str,
    receipt: &deepseek_tui::core::events::RecoveryReceipt,
) {
    let foreground_turn_id = if receipt.agent_id.is_none() {
        current_foreground_turn_id(session_id)
    } else {
        None
    };
    record_model_recovery_with_group(store, session_id, receipt, foreground_turn_id.as_deref());
}

/// Same as [`record_model_recovery`], but a foreground receipt uses the
/// `admitted_turn_id` captured when the persistence job was admitted verbatim,
/// never consulting the then-current active-turn map. This keeps FIFO-persisted
/// receipts attributed to the turn that owned them even when the forwarder's
/// terminal handling has since popped/advanced the active queue, and prevents
/// an admission-time `None` group from attaching to a later turn at write time.
/// When `admitted_turn_id` is `None` for a foreground receipt, nothing is
/// appended. Child receipts always use their stable `agent:<id>` group.
pub fn record_model_recovery_with_group(
    store: &SessionStore,
    session_id: &str,
    receipt: &deepseek_tui::core::events::RecoveryReceipt,
    admitted_turn_id: Option<&str>,
) {
    // Background/off-turn children own a stable observation group, independent
    // of whichever foreground user turn happens to be active when they report.
    let turn_id = if let Some(agent_id) = receipt.agent_id.as_ref() {
        format!("agent:{agent_id}")
    } else {
        let Some(admitted_turn_id) = admitted_turn_id else {
            return;
        };
        admitted_turn_id.to_string()
    };
    append_recovery_event(
        store,
        session_id,
        json!({ "event": "model_recovery", "session_id": session_id, "turn_id": turn_id,
        "timestamp": now_ms(), "ts": Utc::now().to_rfc3339(), "model_recovery": receipt }),
    );
}

/// Persist typed child termination without copying progress text or task content.
pub fn record_agent_recovery_terminal(
    store: &SessionStore,
    session_id: &str,
    agent_id: &str,
    status: &str,
) {
    append_recovery_event(
        store,
        session_id,
        json!({
            "event": "model_recovery_terminal", "session_id": session_id,
            "turn_id": format!("agent:{agent_id}"), "agent_id": agent_id,
            "timestamp": now_ms(), "ts": Utc::now().to_rfc3339(), "status": status,
        }),
    );
}

/// 解析后的 timeline 事件。一个 turn 的生命周期事件按同一 turn_id 关联。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimelineEvent {
    pub turn_id: String,
    pub event: String,  // "user_start" | "assistant_done" | "context_snapshot"
    pub timestamp: i64, // ms epoch
    pub ts: String,     // RFC3339
    pub status: Option<String>, // assistant_done only
    pub error: Option<String>, // assistant_done only
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_recovery: Option<deepseek_tui::core::events::RecoveryReceipt>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub usage: Option<TurnUsage>, // assistant_done / context_snapshot(老事件为 None)
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub tool_name: Option<String>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_id: Option<String>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub tool_calls: Option<u64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub tool_failures: Option<u64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    pub authorized_tool_catalog: Option<ToolCatalogSummary>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_duration_ms: Option<u64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[cfg(any(feature = "benchmark-hooks", test))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

/// 读取 session 的全部 timeline 事件,按 timestamp 升序。
///
/// 文件不存在 / 解析失败的行被静默跳过(append-only jsonl 的单行损坏不应让整个 timeline 崩)。
/// 空文件 / 文件不存在 → 空向量。
pub fn read_timeline(session_id: &str) -> std::io::Result<Vec<TimelineEvent>> {
    let path = crate::platform::paths::session_timing_events(session_id);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let file_len = file.metadata()?.len();
    if file_len > MAX_TIMING_FILE_BYTES {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            format!("timing sidecar too large: {file_len} bytes (limit {MAX_TIMING_FILE_BYTES})"),
        ));
    }

    let mut reader = BufReader::new(file);
    let mut events = Vec::new();
    let mut line = String::new();
    let mut bytes_read = 0_u64;
    loop {
        line.clear();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        bytes_read = bytes_read.saturating_add(read as u64);
        // 文件可能在 metadata 后继续增长,读取过程中再守一次上限。
        if bytes_read > MAX_TIMING_FILE_BYTES {
            return Err(std::io::Error::new(
                ErrorKind::InvalidData,
                format!("timing sidecar grew beyond {MAX_TIMING_FILE_BYTES} bytes while reading"),
            ));
        }
        if let Some(event) = parse_timeline_line(&line) {
            events.push(event);
        }
    }
    events.sort_by_key(|e| e.timestamp);
    Ok(events)
}

fn parse_timeline_line(line: &str) -> Option<TimelineEvent> {
    if line.trim().is_empty() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(line).ok()?;
    let turn_id = v.get("turn_id")?.as_str()?.trim();
    if turn_id.is_empty() {
        return None;
    }
    let event = v.get("event")?.as_str()?;
    // A context snapshot has no paired user_start, and turn pairing only
    // reads (user_start, assistant_done) records, so snapshots cannot affect
    // turn totals.
    let is_base_event = matches!(
        event,
        "user_start"
            | "assistant_done"
            | "context_snapshot"
            | "model_recovery"
            | "model_recovery_terminal"
    );
    #[cfg(any(feature = "benchmark-hooks", test))]
    let is_observation_event = matches!(
        event,
        "engine_turn_started"
            | "first_message_delta"
            | "first_tool_call_started"
            | "first_tool_call_completed"
            | "turn_started"
            | "first_delta"
            | "tool_call_started"
            | "tool_call_completed"
            | "model_request_metric"
    );
    #[cfg(not(any(feature = "benchmark-hooks", test)))]
    let is_observation_event = false;
    if !is_base_event && !is_observation_event {
        return None;
    }
    let timestamp = v.get("timestamp")?.as_i64()?;
    let ts = v.get("ts")?.as_str()?.trim();
    if ts.is_empty() {
        return None;
    }
    let usage = v
        .get("usage")
        .and_then(serde_json::Value::as_object)
        .map(|u| TurnUsage {
            input_tokens: u.get("input_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
            output_tokens: u.get("output_tokens").and_then(|x| x.as_u64()).unwrap_or(0),
            cache_hit_tokens: u
                .get("cache_hit_tokens")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            cache_miss_tokens: u
                .get("cache_miss_tokens")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            cache_write_tokens: u
                .get("cache_write_tokens")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            reasoning_tokens: u
                .get("reasoning_tokens")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
            context_window: u
                .get("context_window")
                .and_then(|x| x.as_u64())
                .unwrap_or(0),
        });
    Some(TimelineEvent {
        agent_id: v
            .get("agent_id")
            .and_then(|id| id.as_str())
            .map(str::to_owned),
        turn_id: turn_id.to_string(),
        event: event.to_string(),
        timestamp,
        ts: ts.to_string(),
        status: v.get("status").and_then(|x| x.as_str()).map(str::to_string),
        error: v
            .get("error")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        model_recovery: v
            .get("model_recovery")
            .and_then(|value| serde_json::from_value(value.clone()).ok()),
        usage,
        #[cfg(any(feature = "benchmark-hooks", test))]
        tool_name: v
            .get("tool_name")
            .and_then(|x| x.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        #[cfg(any(feature = "benchmark-hooks", test))]
        tool_id: v
            .get("tool_id")
            .and_then(|value| value.as_str())
            .map(str::to_string),
        #[cfg(any(feature = "benchmark-hooks", test))]
        tool_calls: v.get("tool_calls").and_then(|x| x.as_u64()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        tool_failures: v.get("tool_failures").and_then(|x| x.as_u64()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        authorized_tool_catalog: v
            .get("authorized_tool_catalog")
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        elapsed_ms: v.get("elapsed_ms").and_then(|x| x.as_u64()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        request_duration_ms: v.get("request_duration_ms").and_then(|x| x.as_u64()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        ttft_ms: v.get("ttft_ms").and_then(|x| x.as_u64()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        input_tokens: v.get("input_tokens").and_then(|x| x.as_u64()),
        #[cfg(any(feature = "benchmark-hooks", test))]
        output_tokens: v.get("output_tokens").and_then(|x| x.as_u64()),
    })
}

/// session 级聚合统计,供内部诊断入口使用。
#[derive(Debug, Clone, Default, Serialize)]
pub struct SessionTimelineStats {
    pub turn_count: usize,
    pub total_input_tokens: u64,
    pub total_output_tokens: u64,
    pub total_cache_hit_tokens: u64,
    pub total_cache_miss_tokens: u64,
    pub total_cache_write_tokens: u64,
    pub total_reasoning_tokens: u64,
    /// 首个有 user_start 的 turn 的首个事件时间(产线上即该轮的
    /// user_start 写入时刻)。
    pub first_turn_ts: Option<String>,
    /// 最后一个有 user_start 的 turn 的最后一个事件时间——已收口时是
    /// 该轮 assistant_done(即结束时刻),不是该轮的开始时刻;两侧口径
    /// 因此不对称(首=开始,末=结束)。末轮未收口(崩溃/截断/提交前取消,
    /// 见 incomplete_turns)时,该值是这轮 user_start 的时刻。
    pub last_turn_ts: Option<String>,
    pub completed_turns: usize,
    pub failed_turns: usize,
    /// 用户主动 Ctrl-C / 超时中断的轮次(engine TurnOutcomeStatus::Interrupted、
    /// ACP Cancelled 映射、调度取消兜底均落此桶)。
    /// 官方树曾把该终态落进 `_ => {}` 静默丢弃(见 [F2] 测试注释);本仓曾在
    /// #562(3612d08b7)按死代码移除聚合,现随官方同步恢复并补齐分桶。
    pub interrupted_turns: usize,
    /// ACP 会话因 MaxTokens / MaxTurnRequests 上限收口的轮次(codex_acp 落盘
    /// "LimitReached"):既非失败也非中断,单独成桶避免落进 unknown。
    pub limit_reached_turns: usize,
    /// ACP 会话模型拒绝(StopReason::Refusal → "Refused")收口的轮次。
    pub refused_turns: usize,
    /// 有 user_start 但没有 assistant_done 的轮次:进程退出、文件尾部截断、
    /// 提交前取消(start_turn 后走 unsubmitted-interrupt 通道,不落终态)、
    /// 或 user_start 之后的写盘失败,都落在这里。
    pub incomplete_turns: usize,
    /// assistant_done 存在,但状态不是当前已知枚举(含缺失 status 的脏数据)。
    /// 单独暴露,避免静默制造差值。
    pub unknown_status_turns: usize,
}

/// 聚合 session timeline 为单个 stats 对象。
///
/// 算法:遍历 read_timeline(),按 turn_id 配对 (user_start, assistant_done),
/// 每个有 user_start 的 turn 算一个(未收口的轮计入 incomplete_turns,
/// 不是只有配齐两半才计数)。token / 状态从 assistant_done 取(ACP 收口与
/// send_error 兜底不写 usage,token 计 0;引擎正常链路的失败轮可能携带
/// usage 并计入)。
/// 孤儿 assistant_done(无 user_start,多来自 user_start
/// 写盘失败)不配对:不计 turn_count、不入任何分桶或 token 总和。
pub fn compute_stats(session_id: &str) -> std::io::Result<SessionTimelineStats> {
    let events = read_timeline(session_id)?;
    let mut stats = SessionTimelineStats::default();
    // 按 turn_id 索引;一个 turn 由 user_start + assistant_done 组成。
    // 键借用 events,避免逐事件克隆 turn_id(克隆件在去重后即被丢弃)。
    let mut by_turn: HashMap<&str, (Option<&TimelineEvent>, Option<&TimelineEvent>)> =
        HashMap::new();
    for e in &events {
        // 只为两种配对事件建 entry:context_snapshot 等其余事件
        // (context-snapshot-<ms> 独立 id)不会留下 (None, None) 空位。
        if e.event == "assistant_done" {
            by_turn.entry(e.turn_id.as_str()).or_default().1 = Some(e);
        } else if e.event == "user_start" {
            by_turn.entry(e.turn_id.as_str()).or_default().0 = Some(e);
        }
    }
    stats.turn_count = by_turn
        .values()
        .filter(|(start, _)| start.is_some())
        .count();
    stats.first_turn_ts = events
        .iter()
        .find(|event| {
            by_turn
                .get(event.turn_id.as_str())
                .is_some_and(|pair| pair.0.is_some())
        })
        .map(|event| event.ts.clone());
    stats.last_turn_ts = events
        .iter()
        .rev()
        .find(|event| {
            by_turn
                .get(event.turn_id.as_str())
                .is_some_and(|pair| pair.0.is_some())
        })
        .map(|event| event.ts.clone());
    for (start, done) in by_turn.values() {
        if start.is_none() {
            continue;
        }
        let Some(d) = done else {
            stats.incomplete_turns += 1;
            continue;
        };
        if let Some(u) = &d.usage {
            stats.total_input_tokens = stats.total_input_tokens.saturating_add(u.input_tokens);
            stats.total_output_tokens = stats.total_output_tokens.saturating_add(u.output_tokens);
            stats.total_cache_hit_tokens = stats
                .total_cache_hit_tokens
                .saturating_add(u.cache_hit_tokens);
            stats.total_cache_miss_tokens = stats
                .total_cache_miss_tokens
                .saturating_add(u.cache_miss_tokens);
            stats.total_cache_write_tokens = stats
                .total_cache_write_tokens
                .saturating_add(u.cache_write_tokens);
            stats.total_reasoning_tokens = stats
                .total_reasoning_tokens
                .saturating_add(u.reasoning_tokens);
        }
        match d.status.as_deref() {
            Some(s) if s.eq_ignore_ascii_case("Completed") => stats.completed_turns += 1,
            Some(s) if s.eq_ignore_ascii_case("Failed") || s.eq_ignore_ascii_case("send_error") => {
                stats.failed_turns += 1;
            }
            Some(s) if s.eq_ignore_ascii_case("Interrupted") => stats.interrupted_turns += 1,
            Some(s) if s.eq_ignore_ascii_case("LimitReached") => stats.limit_reached_turns += 1,
            Some(s) if s.eq_ignore_ascii_case("Refused") => stats.refused_turns += 1,
            _ => stats.unknown_status_turns += 1,
        }
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::paths::tests::ENV_LOCK;

    fn create_recovery_fixture() -> (SessionStore, String) {
        let home = crate::platform::paths::pinvou3_home();
        let store = SessionStore::boot_with_scheduled_root(home.join("scheduled")).unwrap();
        let session = store.create_new("fixture".into(), None, home).unwrap();
        (store, session.metadata.id)
    }

    #[test]
    fn model_recovery_off_turn_child_has_durable_independent_ownership() {
        crate::platform::test_support::with_temp_home("model-recovery-off-turn", || {
            let (store, id) = create_recovery_fixture();
            let sid = id.as_str();
            let receipt = deepseek_tui::core::events::RecoveryReceipt {
                agent_id: Some("child-fixture".into()),
                operation_id: Some("child-operation".into()),
                turn_id: None,
                attempt: 2,
                max_attempts: 20,
                next_retry_at_ms: Some(1900000000000),
                state: "waiting".into(),
            };
            record_model_recovery(&store, sid, &receipt);
            let unrelated = start_turn(sid);
            record_model_recovery(&store, sid, &receipt);
            record_agent_recovery_terminal(&store, sid, "child-fixture", "cancelled");
            let events = read_timeline(sid).unwrap();
            let observed: Vec<_> = events
                .iter()
                .filter(|e| e.event.starts_with("model_recovery"))
                .collect();
            assert_eq!(observed.len(), 3);
            assert!(
                observed
                    .iter()
                    .all(|e| e.turn_id == "agent:child-fixture" && e.turn_id != unrelated)
            );
            assert_eq!(
                observed[0]
                    .model_recovery
                    .as_ref()
                    .unwrap()
                    .operation_id
                    .as_deref(),
                Some("child-operation")
            );
            assert_eq!(observed[2].agent_id.as_deref(), Some("child-fixture"));
            assert_eq!(observed[2].status.as_deref(), Some("cancelled"));
            clear_session(sid);
        });
    }

    #[test]
    fn model_recovery_roundtrips_on_current_timing_turn() {
        crate::platform::test_support::with_temp_home("model-recovery-timing", || {
            let (store, id) = create_recovery_fixture();
            let sid = id.as_str();
            let stale = start_turn(sid);
            let current = start_turn(sid);
            let receipt = deepseek_tui::core::events::RecoveryReceipt {
                agent_id: None,
                operation_id: Some("operation-fixture".into()),
                turn_id: Some("engine-fixture".into()),
                attempt: 3,
                max_attempts: 20,
                next_retry_at_ms: Some(1900000000000),
                state: "interrupted".into(),
            };
            record_model_recovery(&store, sid, &receipt);
            finish_turn(sid, "Interrupted", Some("Rate limit exceeded: fixture"));
            let events = read_timeline(sid).unwrap();
            let recovery = events
                .iter()
                .find(|event| event.event == "model_recovery")
                .expect("production reader retains receipt");
            assert_eq!(recovery.turn_id, current);
            assert_ne!(recovery.turn_id, stale);
            let payload = serde_json::to_value(&events).unwrap();
            let recovery = payload
                .as_array()
                .unwrap()
                .iter()
                .find(|event| event["event"] == "model_recovery")
                .unwrap();
            assert_eq!(recovery["model_recovery"]["attempt"], 3);
            assert_eq!(
                recovery["model_recovery"]["next_retry_at_ms"],
                1900000000000_i64
            );
            clear_session(sid);
        });
    }

    #[test]
    fn model_recovery_group_captured_at_admission_survives_terminal_finish() {
        crate::platform::test_support::with_temp_home("model-recovery-admitted-group", || {
            let (store, id) = create_recovery_fixture();
            let sid = id.as_str();
            let admitted = start_turn(sid);
            let receipt = deepseek_tui::core::events::RecoveryReceipt {
                agent_id: None,
                operation_id: Some("operation-admitted".into()),
                turn_id: None,
                attempt: 1,
                max_attempts: 20,
                next_retry_at_ms: None,
                state: "waiting".into(),
            };
            // Admission point: the active turn queue owns the foreground group.
            let captured = current_foreground_turn_id(sid);
            assert_eq!(captured.as_deref(), Some(admitted.as_str()));
            // The forwarder terminal handling pops/finishes the active turn
            // before the persistence writer drains the admitted job.
            finish_turn(sid, "Interrupted", Some("fixture terminal"));
            record_model_recovery_with_group(&store, sid, &receipt, captured.as_deref());
            let events = read_timeline(sid).unwrap();
            let recovery = events
                .iter()
                .find(|event| event.event == "model_recovery")
                .expect("admitted foreground receipt must persist under its captured group");
            assert_eq!(
                recovery.turn_id, admitted,
                "the admitted foreground group must survive the terminal finish (legacy lookup would drop it)"
            );
            clear_session(sid);
        });
    }

    #[test]
    fn model_recovery_with_none_admitted_group_skips_foreground_row() {
        crate::platform::test_support::with_temp_home("model-recovery-none-group", || {
            let (store, id) = create_recovery_fixture();
            let sid = id.as_str();
            let _first = start_turn(sid);
            let foreground = deepseek_tui::core::events::RecoveryReceipt {
                agent_id: None,
                operation_id: Some("fg-none-group".into()),
                turn_id: None,
                attempt: 1,
                max_attempts: 20,
                next_retry_at_ms: None,
                state: "interrupted".into(),
            };
            record_model_recovery_with_group(&store, sid, &foreground, None);
            let turn_b = start_turn(sid);
            record_model_recovery_with_group(&store, sid, &foreground, None);
            let child = deepseek_tui::core::events::RecoveryReceipt {
                agent_id: Some("child-none-group".into()),
                operation_id: Some("child-none-group".into()),
                ..foreground.clone()
            };
            record_model_recovery_with_group(&store, sid, &child, None);
            let rows: Vec<_> = read_timeline(sid)
                .unwrap()
                .into_iter()
                .filter(|e| e.event == "model_recovery")
                .collect();
            assert_eq!(
                rows.len(),
                1,
                "only the child receipt may persist when admitted_turn_id is None: {rows:?}"
            );
            assert_eq!(rows[0].turn_id, "agent:child-none-group");
            assert!(rows.iter().all(|row| row.turn_id != turn_b));
            clear_session(sid);
        });
    }

    #[test]
    fn record_model_recovery_legacy_lookup_uses_current_active_turn() {
        crate::platform::test_support::with_temp_home("model-recovery-legacy-active", || {
            let (store, id) = create_recovery_fixture();
            let sid = id.as_str();
            let active = start_turn(sid);
            let receipt = deepseek_tui::core::events::RecoveryReceipt {
                agent_id: None,
                operation_id: Some("fg-legacy-active".into()),
                turn_id: Some("engine-turn".into()),
                attempt: 2,
                max_attempts: 20,
                next_retry_at_ms: Some(1900000000000),
                state: "waiting".into(),
            };
            record_model_recovery(&store, sid, &receipt);
            let row = read_timeline(sid)
                .unwrap()
                .into_iter()
                .find(|e| e.event == "model_recovery")
                .expect("legacy record_model_recovery must persist under active turn");
            assert_eq!(row.turn_id, active);
            clear_session(sid);
        });
    }

    #[test]
    fn recovery_events_respect_session_deletion() {
        crate::platform::test_support::with_temp_home("model-recovery-delete", || {
            let (store, id) = create_recovery_fixture();
            record_agent_recovery_terminal(&store, &id, "child-fixture", "cancelled");
            assert_eq!(read_timeline(&id).unwrap().len(), 1);

            store.delete(&id).unwrap();
            record_agent_recovery_terminal(&store, &id, "child-fixture", "cancelled");
            let path = crate::platform::paths::session_timing_events(&id);
            assert!(!path.parent().unwrap().exists());
            assert!(read_timeline(&id).unwrap().is_empty());
        });
    }

    #[test]
    fn timing_events_append_and_pair_turn_id() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-a";
        let turn_id = start_turn(sid);
        finish_turn(sid, "completed", None);

        let content =
            std::fs::read_to_string(crate::platform::paths::session_timing_events(sid)).unwrap();
        let lines: Vec<_> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        let start: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        let done: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(start["event"], "user_start");
        assert_eq!(done["event"], "assistant_done");
        assert_eq!(start["turn_id"].as_str(), Some(turn_id.as_str()));
        assert_eq!(done["turn_id"].as_str(), Some(turn_id.as_str()));
        // 老路径(无 usage):事件里不应有 usage 字段
        assert!(done.get("usage").is_none() || done["usage"].is_null());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn context_snapshot_roundtrips_as_its_own_event_kind() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-snapshot-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-snapshot";
        start_turn(sid);
        finish_turn_with_usage(
            sid,
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 1000,
                context_window: 64_000,
                ..Default::default()
            }),
        );
        record_context_snapshot(sid, 120, 64_000);
        // A zero-valued snapshot carries no useful state and is not persisted.
        record_context_snapshot(sid, 0, 64_000);

        let timeline = read_timeline(sid).unwrap();
        let snapshots: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "context_snapshot")
            .collect();
        assert_eq!(snapshots.len(), 1);
        let usage = snapshots[0].usage.expect("snapshot usage recorded");
        assert_eq!(usage.input_tokens, 120);
        assert_eq!(usage.context_window, 64_000);

        // The snapshot must roundtrip as its own event kind: turn pairing only
        // reads user_start/assistant_done, so it can never count as a turn.
        assert_eq!(
            snapshots[0].event, "context_snapshot",
            "snapshot must not be parsed as a turn record"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_handles_missing_file() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe {
            std::env::set_var(
                "PINVOU3_HOME",
                std::env::temp_dir().join(format!("nonexistent-{}", now_ms())),
            )
        };
        let timeline = read_timeline("never-existed").unwrap();
        assert!(timeline.is_empty());
    }

    /// ADR-0024 read-surface register: the aux-id timeline read is exercised
    /// (the aux panel's hydration/send re-reads it by id, plus the desktop
    /// `chat:done` authoritative refresh — never through the sidebar lists
    /// that exclude aux ids) but not load-bearing for rendering (the
    /// hydration path try/catches to empty, the chat:done refresh keeps the
    /// local projection on failure, and the aux panel does not project
    /// timelineEvents) — the normative point is that `read_timeline` (and
    /// the `get_session_timeline` command on top of it, pinned in
    /// `app/commands/timeline.rs` tests) must keep reading `aux-<parent>`
    /// ids: grow no id-class rejection on this read surface.
    #[test]
    fn read_timeline_reads_aux_ids_for_panel_hydration() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-aux-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // The derived aux id form (aux-<parent>) must roundtrip through the
        // timing sidecar path resolution and the reader without rejection.
        let sid = "aux-l5cz0m8xq2k1b";
        start_turn(sid);
        finish_turn(sid, "Completed", None);

        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2, "aux timing events must stay readable");
        assert_eq!(timeline[0].event, "user_start");
        assert_eq!(timeline[1].event, "assistant_done");

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_skips_corrupt_lines() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-corrupt-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-corrupt";
        start_turn(sid);
        // 注入一行坏 JSON
        let path = crate::platform::paths::session_timing_events(sid);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| f.write_all(b"this is not json\n"))
            .unwrap();
        finish_turn(sid, "completed", None);

        // 应该跳过坏行,只拿到 2 条事件
        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_skips_events_without_required_identity() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-bad-identity-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-bad-identity";
        start_turn(sid);
        finish_turn(sid, "Completed", None);
        let path = crate::platform::paths::session_timing_events(sid);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut file| {
                file.write_all(
                    br#"{"event":"user_start","timestamp":1,"ts":"1970-01-01T00:00:00Z"}
{"turn_id":"missing-event","timestamp":2,"ts":"1970-01-01T00:00:00Z"}
{"event":"unknown","turn_id":"unknown-event","timestamp":3,"ts":"1970-01-01T00:00:00Z"}
"#,
                )
            })
            .unwrap();

        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2);
        // 注入的 user_start 缺 turn_id / 事件名未知,均被整条跳过。
        assert!(
            timeline
                .iter()
                .all(|e| e.turn_id != "missing-event" && e.turn_id != "unknown-event")
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_surfaces_io_errors_instead_of_empty_data() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-io-error-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let path = crate::platform::paths::session_timing_events("session-io-error");
        std::fs::create_dir_all(&path).unwrap();
        assert!(read_timeline("session-io-error").is_err());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_rejects_oversized_sidecar() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-too-large-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let path = crate::platform::paths::session_timing_events("session-too-large");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let file = std::fs::File::create(&path).unwrap();
        file.set_len(MAX_TIMING_FILE_BYTES + 1).unwrap();
        let error = read_timeline("session-too-large").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidData);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn compute_stats_aggregates_usage_and_status() {
        // locked_env snapshots PINVOU3_HOME before the fixture overwrites
        // it and restores that value on scope exit (panic paths included)
        // while the lock is still held - a hand-rolled lock + set_var with
        // no restore leaked the deleted temp root into every later
        // env-participating test (review JensenChen28 2026-11-16 P3).
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-stats-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-stats";
        // 2 个 completed turn + 1 个 failed turn
        for _ in 0..2 {
            start_turn(sid);
            finish_turn_with_usage(
                sid,
                "Completed",
                None,
                Some(TurnUsage {
                    input_tokens: 1000,
                    output_tokens: 200,
                    cache_hit_tokens: 500,
                    cache_miss_tokens: 500,
                    cache_write_tokens: 300,
                    reasoning_tokens: 50,
                    ..Default::default()
                }),
            );
        }
        start_turn(sid);
        finish_turn_with_usage(sid, "Failed", Some("oops"), None);

        let stats = compute_stats(sid).unwrap();
        assert_eq!(stats.turn_count, 3);
        assert_eq!(stats.completed_turns, 2);
        assert_eq!(stats.failed_turns, 1);
        assert_eq!(stats.total_input_tokens, 2000);
        assert_eq!(stats.total_output_tokens, 400);
        assert_eq!(stats.total_cache_hit_tokens, 1000);
        assert_eq!(stats.total_cache_miss_tokens, 1000);
        assert_eq!(stats.total_cache_write_tokens, 600);
        assert_eq!(stats.total_reasoning_tokens, 100);
        assert!(stats.first_turn_ts.is_some());
        assert!(stats.last_turn_ts.is_some());
        // 两侧口径:首=首个 user_start,末=最后收口的 assistant_done,
        // 同 offset RFC3339 字典序即时间序(同毫秒并发轮允许相等)。
        assert!(stats.first_turn_ts.clone().unwrap() <= stats.last_turn_ts.clone().unwrap());

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// [F2] 官方树曾把 Interrupted 终态落进 `_ => {}` 静默丢弃,导致
    /// completed+failed 与 turn_count 对不上;该叙事随官方同步带回归本仓
    /// (#562/3612d08b7 曾把整个聚合按死代码移除,本 PR 恢复)。验证全部
    /// 终态桶(含 Interrupted)都被分类,且大小写不敏感(产线写入
    /// PascalCase,脏数据可能是 lowercase)。
    #[test]
    fn compute_stats_counts_interrupted_terminal_state() {
        // locked_env snapshots PINVOU3_HOME before the fixture overwrites
        // it and restores that value on scope exit (panic paths included)
        // while the lock is still held - a hand-rolled lock + set_var with
        // no restore leaked the deleted temp root into every later
        // env-participating test (review JensenChen28 2026-11-16 P3).
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-interrupted-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-interrupted";
        // 1 completed + 1 failed + 2 interrupted(一个 PascalCase 一个 lowercase,
        // 验证 eq_ignore_ascii_case 写法不再漏变体)
        start_turn(sid);
        finish_turn_with_usage(sid, "Completed", None, None);
        start_turn(sid);
        finish_turn_with_usage(sid, "Failed", Some("err"), None);
        start_turn(sid);
        finish_turn_with_usage(sid, "Interrupted", Some("ctrl-c"), None);
        start_turn(sid);
        finish_turn_with_usage(sid, "interrupted", None, None);

        let stats = compute_stats(sid).unwrap();
        assert_eq!(stats.turn_count, 4);
        assert_eq!(stats.completed_turns, 1);
        assert_eq!(stats.failed_turns, 1);
        assert_eq!(stats.interrupted_turns, 2);
        // 全部终态桶加 incomplete/unknown 必须等于 turn_count——产线还可能
        // 写 LimitReached/Refused/send_error/脏状态,单看三个终态会对不上。
        assert_eq!(
            stats.completed_turns
                + stats.failed_turns
                + stats.interrupted_turns
                + stats.limit_reached_turns
                + stats.refused_turns
                + stats.incomplete_turns
                + stats.unknown_status_turns,
            stats.turn_count
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 缺失 session(sidecar 不存在)返回全零 stats,而不是报错——
    /// 2026-07 之前的老 session 没有侧车文件,诊断入口按零值展示。
    /// (随 #562 移除的 compute_stats_on_missing_session_is_default 恢复。)
    #[test]
    fn compute_stats_on_missing_session_is_default() {
        // locked_env restores the previous value on scope exit (panic
        // paths included) while the lock is still held - the hand-rolled
        // set_var leaked the non-existent root into later tests (review
        // JensenChen28 2026-11-16 P3).
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe {
            std::env::set_var(
                "PINVOU3_HOME",
                std::env::temp_dir().join(format!("nope-{}", now_ms())),
            )
        };
        let stats = compute_stats("does-not-exist").unwrap();
        assert_eq!(stats.turn_count, 0);
        assert_eq!(stats.total_input_tokens, 0);
        assert_eq!(stats.completed_turns, 0);
        assert!(stats.first_turn_ts.is_none());
        assert!(stats.last_turn_ts.is_none());
    }

    /// 真实产线写出的边缘终态全部归位:send_error 归 failed、未知状态归
    /// unknown、未收口 turn 归 incomplete、ACP 的 LimitReached/Refused 归
    /// 各自的桶。(随 #562 移除的 compute_stats_classifies_real_terminal_edges
    /// 恢复,并补上 ACP 两个状态——此前它们会静默落进 unknown。)
    /// 每个终态都同时给一个非产线大小写的变体(completed/failed/
    /// limitreached/refused),防止局部改回大小写敏感匹配的突变存活。
    #[test]
    fn compute_stats_classifies_real_terminal_edges() {
        // locked_env snapshots PINVOU3_HOME before the fixture overwrites
        // it and restores that value on scope exit (panic paths included)
        // while the lock is still held - a hand-rolled lock + set_var with
        // no restore leaked the deleted temp root into every later
        // env-participating test (review JensenChen28 2026-11-16 P3).
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-terminal-edges-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-terminal-edges";
        start_turn(sid);
        finish_turn(sid, "send_error", Some("engine unavailable"));
        start_turn(sid);
        finish_turn(sid, "FutureStatus", None);
        start_turn(sid);
        finish_turn(sid, "LimitReached", None);
        start_turn(sid);
        finish_turn(sid, "refused", None);
        start_turn(sid);
        finish_turn(sid, "Refused", None);
        start_turn(sid);
        finish_turn(sid, "limitreached", None);
        start_turn(sid);
        finish_turn(sid, "failed", None);
        start_turn(sid);
        finish_turn(sid, "completed", None);
        start_turn(sid);

        let stats = compute_stats(sid).unwrap();
        assert_eq!(stats.turn_count, 9);
        assert_eq!(stats.completed_turns, 1);
        assert_eq!(stats.failed_turns, 2);
        assert_eq!(stats.limit_reached_turns, 2);
        assert_eq!(stats.refused_turns, 2);
        assert_eq!(stats.incomplete_turns, 1);
        assert_eq!(stats.unknown_status_turns, 1);
        // 未知状态与未收口也计入分区——七桶之和必须等于 turn_count
        assert_eq!(
            stats.completed_turns
                + stats.failed_turns
                + stats.interrupted_turns
                + stats.limit_reached_turns
                + stats.refused_turns
                + stats.incomplete_turns
                + stats.unknown_status_turns,
            stats.turn_count
        );

        // 清掉进程内 ACTIVE_TURNS 的未完成记录,避免影响同进程后续测试
        // (clear_session 只清内存队列,不写 sidecar 事件)。
        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 孤儿 assistant_done(同 turn_id 无 user_start,多来自 user_start
    /// 写盘失败或截断)不得计入 turn_count、任何终态分桶或 token 总和。
    /// 此前套件没有这种夹具:turn_count 改成 by_turn.len()、去掉
    /// start.is_none() 跳过的突变都是绿的。
    #[test]
    fn compute_stats_excludes_orphan_assistant_done() {
        // locked_env snapshots PINVOU3_HOME before the fixture overwrites
        // it and restores that value on scope exit (panic paths included)
        // while the lock is still held - a hand-rolled lock + set_var with
        // no restore leaked the deleted temp root into every later
        // env-participating test (review JensenChen28 2026-11-16 P3).
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-orphan-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-orphan-done";
        start_turn(sid);
        finish_turn_with_usage(
            sid,
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 11,
                ..Default::default()
            }),
        );
        // 直接注入一条无 user_start 的 assistant_done(孤儿 done)。
        let path = crate::platform::paths::session_timing_events(sid);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| {
                f.write_all(
                    br#"{"event":"assistant_done","turn_id":"orphan_done_probe","timestamp":1767225600000,"ts":"2026-01-01T00:00:00+00:00","status":"Completed","usage":{"input_tokens":999}}
"#,
                )
            })
            .unwrap();

        let stats = compute_stats(sid).unwrap();
        assert_eq!(stats.turn_count, 1, "孤儿 done 不得计入 turn_count");
        assert_eq!(stats.completed_turns, 1);
        assert_eq!(
            stats.total_input_tokens, 11,
            "孤儿 done 的 usage 不得计入总和"
        );
        assert_eq!(stats.incomplete_turns + stats.unknown_status_turns, 0);
        assert_eq!(
            stats.completed_turns
                + stats.failed_turns
                + stats.interrupted_turns
                + stats.limit_reached_turns
                + stats.refused_turns
                + stats.incomplete_turns
                + stats.unknown_status_turns,
            stats.turn_count
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 首末时间戳口径按值钉死(round-3 M2 突变实证:去掉 .rev()、退化成
    /// events.first()/events.last() 的突变此前全绿——既有测试只断言
    /// is_some / first <= last,且孤儿夹具的 2026-01-01 时间戳排在真实事件
    /// 之前,无法暴露泄漏)。用带头尾带外事件的裸 JSONL 夹具:头部孤儿
    /// done、尾部 context_snapshot、尾部孤儿 done 都不是配对轮事件,
    /// first 必须是首个真实轮的 user_start;last 在末轮已收口时是该轮
    /// assistant_done,未收口时是该轮 user_start。
    #[test]
    fn compute_stats_first_last_ts_semantics() {
        // locked_env snapshots PINVOU3_HOME before the fixture overwrites
        // it and restores that value on scope exit (panic paths included)
        // while the lock is still held - a hand-rolled lock + set_var with
        // no restore leaked the deleted temp root into every later
        // env-participating test (review JensenChen28 2026-11-16 P3).
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-ts-semantics-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // 末轮已收口:头孤儿 done(T0)→ 轮A(T1,T2)→ 轮B(T3,T4)
        // → 尾部 context_snapshot(T5)→ 尾孤儿 done(T6)。
        let settled = "session-ts-settled";
        let settled_lines = r#"{"event":"assistant_done","turn_id":"orphan_head","timestamp":1000,"ts":"2026-02-01T00:00:00+00:00","status":"Completed"}
{"event":"user_start","turn_id":"turn_a","timestamp":2000,"ts":"2026-02-01T00:00:01+00:00"}
{"event":"assistant_done","turn_id":"turn_a","timestamp":3000,"ts":"2026-02-01T00:00:02+00:00","status":"Completed"}
{"event":"user_start","turn_id":"turn_b","timestamp":4000,"ts":"2026-02-01T00:00:03+00:00"}
{"event":"assistant_done","turn_id":"turn_b","timestamp":5000,"ts":"2026-02-01T00:00:04+00:00","status":"Completed"}
{"event":"context_snapshot","turn_id":"context-snapshot-42","timestamp":6000,"ts":"2026-02-01T00:00:05+00:00"}
{"event":"assistant_done","turn_id":"orphan_tail","timestamp":7000,"ts":"2026-02-01T00:00:06+00:00","status":"Completed"}
"#;
        let settled_path = crate::platform::paths::session_timing_events(settled);
        std::fs::create_dir_all(settled_path.parent().unwrap()).unwrap();
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&settled_path)
            .and_then(|mut f| f.write_all(settled_lines.as_bytes()))
            .unwrap();
        let stats = compute_stats(settled).unwrap();
        assert_eq!(stats.turn_count, 2);
        assert_eq!(stats.completed_turns, 2);
        assert_eq!(
            stats.first_turn_ts.as_deref(),
            Some("2026-02-01T00:00:01+00:00"),
            "first 必须是首个真实轮的 user_start,头孤儿/带外事件不得当选"
        );
        assert_eq!(
            stats.last_turn_ts.as_deref(),
            Some("2026-02-01T00:00:04+00:00"),
            "末轮已收口时 last 必须是该轮 assistant_done,尾部带外事件不得当选"
        );

        // 末轮未收口:同上,再加一轮只有 user_start(T7)→ 尾孤儿 done(T8)。
        let unsettled = "session-ts-unsettled";
        let unsettled_lines = format!(
            "{settled_lines}{{\"event\":\"user_start\",\"turn_id\":\"turn_c\",\"timestamp\":8000,\"ts\":\"2026-02-01T00:00:07+00:00\"}}\n{{\"event\":\"assistant_done\",\"turn_id\":\"orphan_tail2\",\"timestamp\":9000,\"ts\":\"2026-02-01T00:00:08+00:00\",\"status\":\"Completed\"}}\n"
        );
        let unsettled_path = crate::platform::paths::session_timing_events(unsettled);
        std::fs::create_dir_all(unsettled_path.parent().unwrap()).unwrap();
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&unsettled_path)
            .and_then(|mut f| f.write_all(unsettled_lines.as_bytes()))
            .unwrap();
        let stats = compute_stats(unsettled).unwrap();
        assert_eq!(stats.turn_count, 3);
        assert_eq!(stats.completed_turns, 2);
        assert_eq!(stats.incomplete_turns, 1);
        assert_eq!(
            stats.first_turn_ts.as_deref(),
            Some("2026-02-01T00:00:01+00:00")
        );
        assert_eq!(
            stats.last_turn_ts.as_deref(),
            Some("2026-02-01T00:00:07+00:00"),
            "末轮未收口时 last 必须是该轮 user_start,尾孤儿 done 不得当选"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// [F4] 缺 timestamp / 类型错的脏事件之前 unwrap_or(0) 变成 1970-01-01,
    /// 污染 first_turn_ts / last_turn_ts。验证现在被整条跳过:
    /// turn_count 不被多算、first/last 不被 1970 污染。
    #[test]
    fn read_timeline_skips_events_with_missing_or_bad_timestamp() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-badts-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-badts";
        // 一条正常 turn
        start_turn(sid);
        finish_turn(sid, "completed", None);

        // 注入两条脏事件:一条完全缺 timestamp,一条 timestamp 类型错(string 而非 int)
        let path = crate::platform::paths::session_timing_events(sid);
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .and_then(|mut f| {
                f.write_all(
                    br#"{"event":"user_start","turn_id":"bad1","ts":"2099-01-01T00:00:00Z"}
{"event":"assistant_done","turn_id":"bad2","timestamp":"not-a-number","ts":"2099-01-01T00:00:00Z"}
"#,
                )
            })
            .unwrap();

        let timeline = read_timeline(sid).unwrap();
        // 只剩 2 条正常事件;2 条脏事件被跳过
        assert_eq!(timeline.len(), 2, "dirty-timestamp events must be skipped");
        // 没有任何事件的 timestamp 是 0(1970)
        assert!(
            timeline.iter().all(|e| e.timestamp > 0),
            "no event should fall back to 1970"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Earlier entries in the queue can only be stale ids left by the
    /// "canceled before submit" path (no terminal recorded). Start two
    /// turns in a row to simulate stale residue, then finish: the terminal
    /// must be attributed to the last queued turn, and once the queue is
    /// cleared a further finish records nothing — a FIFO pop would
    /// attribute assistant_done to the stale turn while the real id stays
    /// stuck in the queue, mis-attributing later turns.
    #[test]
    fn finish_turn_attributes_terminal_to_newest_queued_turn() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-tail-pop-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-tail-pop";
        let stale = start_turn(sid);
        let live = start_turn(sid);
        finish_turn(sid, "Completed", None);

        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(
            done[0].turn_id, live,
            "terminal must be attributed to the newest queued turn"
        );
        assert_ne!(done[0].turn_id, stale);

        // The queue has been fully cleared: another finish must not record a terminal event.
        finish_turn(sid, "Completed", None);
        assert_eq!(
            read_timeline(sid)
                .unwrap()
                .iter()
                .filter(|e| e.event == "assistant_done")
                .count(),
            1,
            "finish on an emptied queue must be a no-op"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// After clear_session removes a session's residual unpaired queues, a
    /// late finish must not record events to that session's sidecar;
    /// repeated clears are idempotent.
    #[test]
    fn clear_session_empties_queue_and_silences_late_finish() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-clear-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: the caller's test holds platform::paths::tests::ENV_LOCK throughout; env writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-clear";
        start_turn(sid);
        clear_session(sid);
        finish_turn(sid, "Completed", None);

        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 1);
        assert_eq!(timeline[0].event, "user_start");

        clear_session(sid);
        finish_turn(sid, "Completed", None);
        assert_eq!(read_timeline(sid).unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Full chain for TurnUsage: persisting all fields and reading them back.
    /// [F3] verifies the forward-compat field set (cache_write_tokens /
    /// reasoning_tokens) keeps every field, while also covering the basic
    /// fields (input/output/cache_hit/cache_miss).
    #[test]
    fn finish_turn_with_usage_records_all_usage_fields() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-extended-usage-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-extended-usage";
        start_turn(sid);
        finish_turn_with_usage(
            sid,
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 100,
                output_tokens: 50,
                cache_hit_tokens: 30,
                cache_miss_tokens: 20,
                cache_write_tokens: 80,
                reasoning_tokens: 500,
                context_window: 128_000,
            }),
        );

        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2);
        let done = timeline
            .iter()
            .find(|e| e.event == "assistant_done")
            .expect("has assistant_done");
        let u = done.usage.expect("usage recorded");
        assert_eq!(u.input_tokens, 100);
        assert_eq!(u.output_tokens, 50);
        assert_eq!(u.cache_hit_tokens, 30);
        assert_eq!(u.cache_miss_tokens, 20);
        assert_eq!(u.cache_write_tokens, 80);
        assert_eq!(u.reasoning_tokens, 500);
        assert_eq!(u.context_window, 128_000);

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Two queued turns: after two consecutive start_turn calls enqueue on
    /// the same session, one observation finish consumes a single turn.
    /// The forwarder previously double-finished (usage variant +
    /// observation variant), popping twice and corrupting the second
    /// turn's assistant_done; that call site has since converged to a
    /// single observation finish, and this test pins the "one finish
    /// consumes one active turn" semantics. (The finish_turn wrapper shares
    /// finish_turn_internal, so this observation-variant test pins tail-pop
    /// for both entry points.)
    /// Attribution follows the tail-pop semantics (finish_turn_internal):
    /// under the single-flight guarantee the in-flight turn is the last one
    /// queued, and earlier entries are stale turns left by "canceled before
    /// submit" — the terminal lands on second, the whole queue is cleared,
    /// stale first produces no terminal event, and later finishes are
    /// no-ops.
    #[test]
    fn single_observation_finish_tail_pops_latest_turn_and_clears_queue() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-queued-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: this test holds platform::paths::tests::ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-queued";
        let first = start_turn(sid);
        let second = start_turn(sid);
        assert_ne!(first, second);

        // 模拟当前 forwarder 的单次 observation 收尾(带 usage 与目录摘要)。
        finish_turn_with_observation(
            sid,
            "Completed",
            None,
            Some(TurnUsage::default()),
            Some(ToolCatalogSummary::from_serialized_catalog(1, b"[{}]")),
        );

        let timeline = read_timeline(sid).unwrap();
        let done_events: Vec<_> = timeline
            .iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(done_events.len(), 1, "exactly one turn must be finished");
        // Tail-pop attribution: the terminal lands on the last-queued
        // second (the in-flight turn under single flight); stale first
        // produces no terminal event.
        assert_eq!(done_events[0].turn_id, second);
        // observation 字段随该次收尾落盘,不因重复收尾丢失。
        assert_eq!(done_events[0].tool_calls, Some(0));
        assert!(done_events[0].authorized_tool_catalog.is_some());

        // The queue has been fully cleared: later finishes are no-ops and must not record terminal events.
        finish_turn_with_observation(sid, "Completed", None, None, None);
        let timeline = read_timeline(sid).unwrap();
        let done_events: Vec<_> = timeline
            .iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(
            done_events.len(),
            1,
            "finish on an emptied queue is a no-op"
        );
        assert!(
            !timeline
                .iter()
                .any(|event| event.turn_id == first && event.event == "assistant_done"),
            "stale unsubmitted-cancel residue must not receive a terminal"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn engine_startup_observation_is_folded_into_existing_terminal_write() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-engine-startup-timing-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: this test holds platform::paths::tests::ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "engine-startup-observation";
        start_turn(sid);
        record_engine_ready(
            sid,
            EngineAcquireTiming {
                kind: "cold",
                total_ms: 321,
                runtime_lock_ms: 1,
                prepare_model_ms: 2,
                reclaim_ms: 0,
                finalize_bridge_ms: 3,
                tool_setup_ms: 4,
                materialize_skills_ms: 5,
                spawn_engine_ms: 300,
                load_session_ms: 2,
                sync_session_ms: 4,
            },
        );
        record_engine_ready(
            sid,
            EngineAcquireTiming {
                kind: "reused",
                total_ms: 1,
                runtime_lock_ms: 1,
                prepare_model_ms: 0,
                reclaim_ms: 0,
                finalize_bridge_ms: 0,
                tool_setup_ms: 0,
                materialize_skills_ms: 0,
                spawn_engine_ms: 0,
                load_session_ms: 0,
                sync_session_ms: 0,
            },
        );
        record_first_output(sid);
        record_first_message_delta(sid);
        finish_turn(sid, "Completed", None);

        let raw = std::fs::read_to_string(crate::platform::paths::session_timing_events(sid))
            .expect("timing sidecar");
        let events = raw
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            events.len(),
            3,
            "test builds also retain the eval first-delta row"
        );
        let terminal = events
            .iter()
            .find(|event| event["event"] == "assistant_done")
            .expect("terminal event");
        assert_eq!(terminal["engine_startup"]["engine_acquire"]["kind"], "cold");
        assert_eq!(
            terminal["engine_startup"]["engine_acquire"]["total_ms"],
            321
        );
        assert!(terminal["engine_startup"]["engine_ready_timestamp"].is_i64());
        assert!(terminal["engine_startup"]["first_output_timestamp"].is_i64());
        assert!(
            !raw.contains("workspace") && !raw.contains("model_name"),
            "fixed schema must not grow content-bearing fields"
        );

        // SAFETY: ENV_LOCK held by _guard (first statement of this test); env
        // writes are serialized in-process.
        unsafe { std::env::remove_var("PINVOU3_HOME") };
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn records_first_turn_phases_and_terminal_authorized_catalog() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-phases-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: this test holds platform::paths::tests::ENV_LOCK; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-phases";
        start_turn(sid);
        record_engine_turn_started(sid);
        record_engine_turn_started(sid);
        record_first_message_delta(sid);
        record_first_message_delta(sid);
        record_tool_started(sid, "tool_search");
        record_tool_completed(sid, "tool_search", true);
        record_tool_started(sid, "mcp_weather_get_weather");
        record_tool_completed(sid, "mcp_weather_get_weather", false);

        let catalog_json = br#"[{"name":"request_user_input"},{"name":"tool_search"}]"#;
        let catalog = ToolCatalogSummary::from_serialized_catalog(2, catalog_json);
        finish_turn_with_observation(
            sid,
            "Completed",
            None,
            Some(TurnUsage::default()),
            Some(catalog.clone()),
        );

        let timeline = read_timeline(sid).unwrap();
        let events = timeline
            .iter()
            .map(|event| event.event.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            events,
            vec![
                "user_start",
                "engine_turn_started",
                "first_message_delta",
                "first_tool_call_started",
                "first_tool_call_completed",
                "assistant_done",
            ]
        );

        let first_tool = timeline
            .iter()
            .find(|event| event.event == "first_tool_call_started")
            .expect("first tool phase");
        assert_eq!(first_tool.tool_name.as_deref(), Some("tool_search"));

        let done = timeline
            .iter()
            .find(|event| event.event == "assistant_done")
            .expect("assistant_done");
        assert_eq!(done.tool_calls, Some(2));
        assert_eq!(done.tool_failures, Some(1));
        assert_eq!(done.authorized_tool_catalog.as_ref(), Some(&catalog));
        assert_eq!(catalog.catalog_count, 2);
        assert_eq!(catalog.catalog_bytes, catalog_json.len() as u64);
        assert_eq!(catalog.catalog_sha256.len(), 64);

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 分支切换等破坏性操作的跨会话守卫依据：start_turn 登记后视为在途，
    /// finish_turn 收口后放行。
    #[test]
    fn has_active_turn_reflects_in_flight_sessions() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-active-turn-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // edition 2024 起 set_var 为 unsafe。
        // SAFETY: ENV_LOCK held by _guard (first statement of this test); env
        // writes are serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-active-turn-guard";
        assert!(!has_active_turn(sid));
        start_turn(sid);
        assert!(has_active_turn(sid));
        finish_turn(sid, "completed", None);
        assert!(!has_active_turn(sid));

        let _ = std::fs::remove_dir_all(tmp);
    }
}
