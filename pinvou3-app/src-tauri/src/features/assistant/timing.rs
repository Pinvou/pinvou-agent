//! Best-effort per-turn timing + token usage events.
//!
//! This intentionally stays outside SavedSession/messages so timing telemetry
//! never changes model context, session schema, or artifact behavior.
//!
//! 2026-07 升级:`assistant_done` 事件追加 `usage`(input/output/cache tokens)字段,
//! 作为内部诊断数据源。老 session 的旧事件无 usage 字段,反序列化按缺失处理
//! (`Option`),Timeline API 对老 session 也安全返回。

use std::collections::{HashMap, HashSet, VecDeque};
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
    engine_turn_started_timestamp: Option<i64>,
    first_output_timestamp: Option<i64>,
    /// 本轮用户消息在会话记录(SavedSession.messages)里的下标,由发送方在
    /// 登记后绑定(见 `bind_turn_message_index`)。读取接口用它把 live 记录
    /// 锚到前端同下标的 Turn 上,不靠记录条数做位置配对。
    message_index: Option<u64>,
    /// 发送方预约的轮次 epoch(`TurnReservation::generation`,登记时即冻结)。
    /// 未提交认领(`claim_unsubmitted_terminal_for_epoch`)按 epoch 原子认领
    /// 生命周期,但 timing 注册表此前没有 epoch 字段——认领后的 timing 收口
    /// 只能按会话弹队尾,晚登记的条目会被错收(见 `finish_turn_by_epoch`)。
    /// 绑定后认领按 epoch 精确取条目,两级身份闭合。
    epoch: Option<u64>,
    /// 提交回传的关联令牌(`Op::SendMessage`/`Op::EditLastTurn` 的
    /// `submission_id`,引擎侧在 submit 时按 epoch/登记 id 反向绑定)。引擎
    /// `TurnStarted` 回声同一令牌,终态收口按令牌精确认领登记条目——不再看
    /// 队尾。自主轮次(令牌 None)不绑任何条目,其终态也不会错记到别的登记上
    /// (2026-11-26 review 指控 3)。
    submission_id: Option<String>,
    /// 编辑重发通道的锚点语义:该下标指向被替换的那条消息,而替换内容要等
    /// 引擎 admission 落盘后才进入会话记录。置位期间(登记→替换落盘),冷加载
    /// 读取方的内容快照仍是旧问题,锚点若照常配对会把旧问答套上新轮次的
    /// running 状态(2026-11-26 review 指控 2)。发送方在替换落盘后清除
    /// (`clear_admitted_anchor_pending_replacement`),读取接口随 live 标记带出,前端
    /// 对置位的记录不参与锚点/位置配对。
    anchor_pending_replacement: bool,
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
            engine_turn_started_timestamp: None,
            first_output_timestamp: None,
            message_index: None,
            epoch: None,
            submission_id: None,
            anchor_pending_replacement: false,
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
    start_turn_registered(session_id, None, false)
}

/// 编辑重发通道的登记入口:注册条目在 `user_start` 行落盘前就带上待替换标志。
///
/// 一次发布带完整状态(2026-11-27 review 指控 5):「先登记、后补标志」的两步
/// 写法留下一个读取窗口——行已可读而注册条目还没有标志,普通冷读会看到带锚点
/// 的开行却看不到待替换标记,把旧问答套上新轮次的 running 状态。注册条目先于
/// 落盘创建,读到行就一定读到标志。
pub fn start_turn_with_pending_replacement(
    session_id: &str,
    anchor_pending_replacement: bool,
) -> String {
    start_turn_registered(session_id, None, anchor_pending_replacement)
}

/// 登记一轮，并可在**同一次加锁**内带上预约 epoch。
///
/// 此前登记与 `bind_turn_epoch` 是两次加锁，中间存在一个窗口：条目已存在却
/// 没有任何身份。未提交认领落在这个窗口里时，无法区分「自己刚登记的条目」与
/// 「另一条通道的未绑定条目」（计划执行的条目从不绑 epoch），epoch 未命中臂
/// 只能二选一：要么摘走别人的条目把它记成本次的终态，要么把自己的条目留成
/// 死登记。登记即绑定消除了这个歧义——属于预约轮次的条目从存在那一刻起就
/// 可按 epoch 精确认领，未绑定的条目必然属于不绑 epoch 的通道。
pub fn start_turn_registered(
    session_id: &str,
    epoch: Option<u64>,
    anchor_pending_replacement: bool,
) -> String {
    let turn_id = new_turn_id(session_id);
    if let Ok(mut map) = active_turns().lock() {
        let mut entry = ActiveTurnTiming::new(turn_id.clone());
        entry.anchor_pending_replacement = anchor_pending_replacement;
        entry.epoch = epoch;
        map.entry(session_id.to_string())
            .or_default()
            .push_back(entry);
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

/// Bind the submission correlation token onto a registered turn by timing id.
///
/// Unreserved submissions（计划执行等无预约发送）在 submit 前用登记侧持有的
/// timing id 直绑令牌；有预约的发送走 `bind_turn_submission_for_epoch`。令牌
/// 是引擎 `TurnStarted` 的回声键，没有它 forwarder 无法判断该把引擎轮 id 绑
/// 到哪条登记上。
pub fn bind_turn_submission_id(session_id: &str, turn_id: &str, submission_id: &str) -> bool {
    if submission_id.is_empty() {
        return false;
    }
    active_turns()
        .lock()
        .ok()
        .and_then(|mut map| {
            let queue = map.get_mut(session_id)?;
            let turn = queue
                .iter_mut()
                .rev()
                .find(|turn| turn.turn_id == turn_id)?;
            turn.submission_id = Some(submission_id.to_string());
            Some(())
        })
        .is_some()
}

/// Bind the submission correlation token onto the entry carrying `epoch`.
///
/// `send_reserved_turn_op` 在 submit 前调用：预约 epoch 在登记时已由
/// `start_turn_registered` 同锁冻结进条目（生产路径不再走 test-only 的
/// `bind_turn_epoch`，round-7 审 D-5 修正过时叙述），令牌由 op 构造时铸造
/// （`op_submission_id`），在引擎 `TurnStarted` 回声之前完成链接。
pub fn bind_turn_submission_for_epoch(session_id: &str, epoch: u64, submission_id: &str) -> bool {
    if submission_id.is_empty() {
        return false;
    }
    active_turns()
        .lock()
        .ok()
        .and_then(|mut map| {
            let queue = map.get_mut(session_id)?;
            let turn = queue
                .iter_mut()
                .rev()
                .find(|turn| turn.epoch == Some(epoch))?;
            turn.submission_id = Some(submission_id.to_string());
            Some(())
        })
        .is_some()
}

/// Bind the transcript position of a registered turn's user message.
///
/// `start_turn` only knows the session, so the sender binds the index right
/// after registering the turn and before its next await. The lookup is by
/// timing id rather than queue tail: the index must belong to exactly the
/// turn that wrote the `user_start` row, so a second entry that ever sits on
/// the tail can never make the read surface anchor one turn's live flag to
/// another turn's message. Returns whether the named turn was still queued.
pub fn bind_turn_message_index(session_id: &str, turn_id: &str, message_index: usize) -> bool {
    let Some(message_index) = u64::try_from(message_index).ok() else {
        return false;
    };
    active_turns()
        .lock()
        .ok()
        .and_then(|mut map| {
            let queue = map.get_mut(session_id)?;
            let turn = queue
                .iter_mut()
                .rev()
                .find(|turn| turn.turn_id == turn_id)?;
            turn.message_index = Some(message_index);
            Some(())
        })
        .is_some()
}

/// Bind a registered turn to its sender reservation's turn epoch.
///
/// `TurnReservation::generation` freezes the epoch at reserve time, so the
/// binding carries no TOCTOU against later epoch bumps. The unsubmitted
/// claim (`claim_unsubmitted_and_release_timing`) learns the epoch only from
/// the lifecycle side; without this binding its timing close can only pop the
/// session queue tail, which mis-claims a turn registered after the cancelled
/// one (2026-11-26 review 指控 3). Same by-timing-id lookup contract as
/// `bind_turn_message_index`.
///
/// 发送路径已改为在登记时原子绑定（[`start_turn_registered`]），不再走这
/// 两步；本函数保留给登记之后才得知 epoch 的条目，timing 自身的用例也用它
/// 构造「先登记、后绑定」的对照形状。
// 生产发送路径一律经 start_turn_registered 原子绑定；本函数仅 timing 自身
// 用例构造「先登记、后绑定」对照形使用（round-9 审），按 claim_unsubmitted_
// terminal 的同一口径挂测试门。
#[cfg(test)]
pub(crate) fn bind_turn_epoch(session_id: &str, turn_id: &str, epoch: u64) -> bool {
    active_turns()
        .lock()
        .ok()
        .and_then(|mut map| {
            let queue = map.get_mut(session_id)?;
            let turn = queue
                .iter_mut()
                .rev()
                .find(|turn| turn.turn_id == turn_id)?;
            turn.epoch = Some(epoch);
            Some(())
        })
        .is_some()
}

/// Mark a registered turn's anchor as pointing at a message the transcript
/// does not contain yet (edit-resend: the anchor names the replaced entry,
/// the replacement lands only after engine admission).
///
/// Production publishes the flag atomically at registration
/// (`start_turn_with_pending_replacement` / `start_turn_anchored(..., true,
/// ...)`); this per-turn mutator has no production caller and exists for the
/// tests below. Cleared by admission via
/// `clear_admitted_anchor_pending_replacement` (round-11 审：原 doc 引用的
/// `clear_anchor_pending_replacement` 并不存在); the read face carries the
/// flag on the live row so a cold viewer does not pair the anchor against
/// its stale content snapshot.
#[cfg(any(feature = "benchmark-hooks", test))]
pub fn mark_anchor_pending_replacement(session_id: &str, turn_id: &str) -> bool {
    active_turns()
        .lock()
        .ok()
        .and_then(|mut map| {
            let queue = map.get_mut(session_id)?;
            let turn = queue
                .iter_mut()
                .rev()
                .find(|turn| turn.turn_id == turn_id)?;
            turn.anchor_pending_replacement = true;
            Some(())
        })
        .is_some()
}

/// Counterpart of `mark_anchor_pending_replacement`, called when a transcript
/// commit publishes for the session (`emit_transcript_committed`).
///
/// 清除范围同时按 `submission_id` 收窄并只取引擎 `TurnStarted` 已到达的条目
/// (登记时间戳已写入):`Some(token)` 只清该令牌绑定的条目,`None` 只清未绑令牌的
/// 条目——A 轮的提交不会清掉仍在等替换落盘的 B 轮标志。TurnStarted 未到的条目
/// 不被触碰:上一轮收尾的保存若恰好落在这个窗口发布,不会把待替换标志过早清掉。
pub fn clear_admitted_anchor_pending_replacement(session_id: &str, submission_id: Option<&str>) {
    let submission_id = submission_id.filter(|id| !id.is_empty());
    if let Ok(mut map) = active_turns().lock() {
        if let Some(queue) = map.get_mut(session_id) {
            for turn in queue.iter_mut() {
                let same_turn = match submission_id {
                    Some(submission_id) => turn.submission_id.as_deref() == Some(submission_id),
                    None => turn.submission_id.is_none(),
                };
                if same_turn && turn.engine_turn_started_timestamp.is_some() {
                    turn.anchor_pending_replacement = false;
                }
            }
        }
    }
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
/// 保留是为了不强迫所有调用点同步升级(按会话收口的调用方见
/// `finish_turn_by_id` 的说明;发送失败分支一律走那一个)。
pub fn finish_turn(session_id: &str, status: &str, error: Option<&str>) {
    finish_turn_with_usage(session_id, status, error, None);
}

/// 按 timing id 收口发送方自己登记的那一轮(发送失败分支用)。
///
/// `finish_turn` 按会话只弹队尾一条(不清空整个队列),前提是「要收的就是队尾那一
/// 轮」——forwarder 的终态、持有 turn gate 的未提交认领都满足这个前提。发送
/// 方的失败分支不满足:它的预约可能在它登记之前就已被认领作废(闸门随之
/// 重开),等它走到失败分支时新一轮可能已经登记在队列里,按会话收口会把
/// 新一轮的登记一并清掉——那一轮从此没有终态与 usage,重载后被渲染成
/// 「已中断」。按 id 只取走自己登记的那一轮,它在队列里排在哪里都一样;
/// 这一轮已经被认领路径收掉时是 no-op。
pub fn finish_turn_by_id(session_id: &str, turn_id: &str, status: &str, error: Option<&str>) {
    let Some(active_turn) = active_turns().lock().ok().and_then(|mut map| {
        let queue = map.get_mut(session_id)?;
        let index = queue.iter().rposition(|turn| turn.turn_id == turn_id)?;
        let turn = queue.remove(index)?;
        if queue.is_empty() {
            map.remove(session_id);
        }
        Some(turn)
    }) else {
        return;
    };
    append_turn_terminal(
        session_id,
        active_turn,
        status,
        error,
        None,
        #[cfg(any(feature = "benchmark-hooks", test))]
        None,
        #[cfg(any(feature = "benchmark-hooks", test))]
        false,
    );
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

/// 读取接口用的在飞轮次快照:timing id + 本轮用户消息的会话记录下标(锚点,
/// 发送方未绑定时为 None) + 编辑重发的待替换标志。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlightTurn {
    pub turn_id: String,
    pub message_index: Option<u64>,
    pub anchor_pending_replacement: bool,
}

/// 快照该 session 已登记、尚未收口的轮次(按入队顺序)。读取接口据此给
/// `user_start` 打 live 标记并带出锚点;快照与标记都按 timing id 对齐,
/// 不依赖「队尾即队里唯一一轮」的假设。
pub fn in_flight_turns(session_id: &str) -> Vec<InFlightTurn> {
    active_turns()
        .lock()
        .ok()
        .map(|map| in_flight_turns_in(&map, session_id))
        .unwrap_or_default()
}

fn in_flight_turns_in(
    map: &HashMap<String, VecDeque<ActiveTurnTiming>>,
    session_id: &str,
) -> Vec<InFlightTurn> {
    map.get(session_id)
        .map(|queue| {
            queue
                .iter()
                .map(|turn| InFlightTurn {
                    turn_id: turn.turn_id.clone(),
                    message_index: turn.message_index,
                    anchor_pending_replacement: turn.anchor_pending_replacement,
                })
                .collect()
        })
        .unwrap_or_default()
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
    let active_turn = claim_turn_tail(session_id, None, None, false);
    let Some(active_turn) = active_turn else {
        return;
    };
    append_turn_terminal(
        session_id,
        active_turn,
        status,
        error,
        usage,
        #[cfg(any(feature = "benchmark-hooks", test))]
        authorized_tool_catalog,
        #[cfg(any(feature = "benchmark-hooks", test))]
        include_observation,
    );
}

/// 终态收口的条目认领:引擎终态按提交令牌
/// (`bind_turn_submission_for_epoch` / `bind_turn_submission_id`,引擎
/// TurnComplete 原样回传——未开始的拒绝没有 TurnStarted 回声,提交令牌是
/// 该终态唯一的所有权信号,弃用它退回按队尾选择会把拒绝记到另一条登记上,
/// 2026-11-27 review 指控 6),未提交认领按发送方预约的 epoch
/// (`bind_turn_epoch`)。
///
/// **契约(round-4 m-22/F1 的身份未命中修订)**:明确的身份(提交令牌 /
/// epoch)未命中时**不摘任何条目**——包括完全未绑定的队尾。此前未命中会
/// 摘走「完全未绑定的队尾」,理由是「发送路径登记后同步绑定、不跨 await,
/// 认领插不进那个窗口」;该前提对定时通道不成立:计划执行的条目从不绑
/// epoch(`start_turn` 到 `send_scheduled_message` 绑令牌之间隔着 engine
/// spawn),同会话的交互轮在登记前被取消时,`finish_turn_by_epoch` 未命中
/// 就会摘走定时轮的条目写成 `send_error`,其真实 `TurnComplete` 终态与
/// usage 被静默丢弃。未命中的登记留给它自己的收口路径(引擎终态按提交
/// 令牌、发送失败按 id、取消认领按 epoch)。
///
/// 身份缺位的两臂保持原状:会话级收口(`finish_turn_with_observation`,无
/// 任何信号)无条件弹队尾;事件终态(`finish_turn_by_event` 在自主轮次上
/// 令牌为 None)只摘完全未绑定的队尾——绑定过的队尾一定属于别的轮次,摘掉
/// 会把自主轮的终态记到用户轮登记上。各形态都只摘除认领到的那一条,不清空
/// 整个队列。
///
/// 刻意不做幽灵回收:认领点之前的未绑定条目可能是「等 gate 的合法新登记」
/// (编辑重发在登记后才取 turn gate),扫掉会把活登记变成无终态孤儿。每个
/// 条目都有自身的收口路径(引擎终态按提交令牌、发送失败按 id、
/// 取消认领按 epoch),全部位置无关。孤儿残留:「注册与失败臂之间 future 被
/// 丢弃」的发送者会让带 epoch 条目滞留(reservation 的 Drop 只重开门不放
/// 时序,见 record_first_event 处的诚实陈述)——该 bound 条目会让
/// preferred_live_turn 的 miss 回退保持 Unresolved 直至条目消亡,其后同
/// 会话的 epochless(预约/计划)turn 渲染「已中断」;可见症状与进程崩溃
/// 孤儿一致,是文档化的诚实方向,非本函数缺陷。
fn claim_turn_tail(
    session_id: &str,
    submission_id: Option<&str>,
    epoch: Option<u64>,
    // round-4 m-22/F1：身份缺位时,true 只允许摘「完全未绑定的队尾」。事件
    // 终态(finish_turn_by_event)在自主轮次上令牌为 None,但那不等于会话级
    // 收口——它自己的登记就是未绑定的,绑定了 epoch/令牌的队尾一定属于别的
    // 轮次,摘掉会把自主轮的终态记到用户轮登记上。仅会话级收口
    // (finish_turn_with_observation,无任何信号的兜底路径)保留无条件队尾。
    // 明确身份未命中的臂不看这个开关:它一律不摘(见函数级注释)。
    unbound_tail_only: bool,
) -> Option<ActiveTurnTiming> {
    active_turns().lock().ok().and_then(|mut map| {
        let queue = map.get_mut(session_id)?;
        let explicit = submission_id
            .and_then(|submission| {
                queue
                    .iter()
                    .rposition(|turn| turn.submission_id.as_deref() == Some(submission))
            })
            .or_else(|| {
                epoch.and_then(|epoch| queue.iter().rposition(|turn| turn.epoch == Some(epoch)))
            });
        let index = match explicit {
            // 明确身份命中:只摘自己那一条。
            Some(index) => index,
            // 明确身份未命中:不摘任何条目,未绑定的队尾也不摘——它可能属于
            // 另一个通道(定时轮从不绑 epoch),摘走就是把别人的条目记成
            // 本次的终态(见函数级注释)。
            None if submission_id.is_some() || epoch.is_some() => return None,
            // 身份缺位:会话级收口无条件弹队尾;事件终态只摘完全未绑定的队尾
            // (绑定过的队尾可证明属于别的轮次,留给其自身收口路径)。
            None => {
                let tail = queue.len().checked_sub(1)?;
                if unbound_tail_only {
                    let entry = &queue[tail];
                    if entry.epoch.is_some() || entry.submission_id.is_some() {
                        return None;
                    }
                }
                tail
            }
        };
        let claimed = queue.remove(index);
        if queue.is_empty() {
            map.remove(session_id);
        }
        claimed
    })
}

/// 引擎终态按终态事件自带的身份收口(2026-11-27 review 指控 6)。
///
/// TurnComplete 原样回传提交令牌:按令牌命中 submit 时绑定
/// (`bind_turn_submission_for_epoch`)的登记,弃用令牌退回按队尾选择会把
/// 拒绝落到另一条登记上。令牌未命中时**不摘任何条目**(见
/// `claim_turn_tail` 的契约修订):未绑定的队尾可能属于另一个通道,摘走就是
/// 把别人的条目记成本次的终态。
/// 自主轮次(令牌 None)同理按 `unbound_tail_only=true` 只摘完全未绑定的
/// 队尾——事件终态不是会话级收口,绑定过的队尾属于别的轮次,不得被无信号
/// 的终态顺路收走(round-4 m-22/F1);自主轮自己的登记从不绑定,仍由此收口。
pub fn finish_turn_by_event(
    session_id: &str,
    submission_id: Option<&str>,
    status: &str,
    error: Option<&str>,
    usage: Option<TurnUsage>,
) {
    let submission_id = submission_id.filter(|id| !id.is_empty());
    let active_turn = claim_turn_tail(session_id, submission_id, None, true);
    let Some(active_turn) = active_turn else {
        return;
    };
    append_turn_terminal(
        session_id,
        active_turn,
        status,
        error,
        usage,
        #[cfg(any(feature = "benchmark-hooks", test))]
        None,
        #[cfg(any(feature = "benchmark-hooks", test))]
        false,
    );
}

/// 未提交认领的 timing 收口:按发送方预约的 epoch 精确取条目。
///
/// `claim_unsubmitted_terminal_for_epoch` 已按 epoch 原子认领生命周期;timing
/// 侧的条目在**登记时同一把锁内**就带上了发送方预约的 epoch
/// (`start_turn_registered`,`bind_turn_epoch` 仅存测试调用),这里按 epoch
/// 命中即只收那一轮。epoch 没有对应条目(认领早于登记)时**不摘任何条目**
/// (2026-11-26 review 指控 3 二轮 + round-4 m-22/F1 修订):未绑定的队尾
/// 可能属于从不绑 epoch 的定时通道,摘走会把定时轮条目写成 `send_error`,
/// 其真实终态与 usage 被静默丢弃。发送方随后的失败分支按 timing id 落同款
/// 终态,定时轮由自己的引擎终态按提交令牌收口。
pub fn finish_turn_by_epoch(session_id: &str, epoch: u64, status: &str, error: Option<&str>) {
    let active_turn = claim_turn_tail(session_id, None, Some(epoch), true);
    let Some(active_turn) = active_turn else {
        return;
    };
    append_turn_terminal(
        session_id,
        active_turn,
        status,
        error,
        None,
        #[cfg(any(feature = "benchmark-hooks", test))]
        None,
        #[cfg(any(feature = "benchmark-hooks", test))]
        false,
    );
}

/// 把一轮的终态写成 `assistant_done`:各收口函数从注册表取出登记条目之后
/// 的公共尾部。
fn append_turn_terminal(
    session_id: &str,
    active_turn: ActiveTurnTiming,
    status: &str,
    error: Option<&str>,
    usage: Option<TurnUsage>,
    #[cfg(any(feature = "benchmark-hooks", test))] authorized_tool_catalog: Option<
        ToolCatalogSummary,
    >,
    #[cfg(any(feature = "benchmark-hooks", test))] include_observation: bool,
) {
    let mut entry = json!({
        "event": "assistant_done",
        "session_id": session_id,
        "turn_id": active_turn.turn_id,
        "timestamp": now_ms(),
        "ts": Utc::now().to_rfc3339(),
        "status": status,
        "error": error,
    });
    // 锚点随终态落盘(2026-11-26 review 指控 1):live 行的锚点是传输层标记,
    // 终态一到就消失;把绑定过的下标持久化进 assistant_done,已收口记录(包括
    // 被编辑重发替换的旧尝试)在重载后仍能按锚点精确配对,不再跌进尾部对齐
    // 的位置配对把历史徽章整体错位。send_error 行同样携带(投影层丢弃该
    // 状态,无显示影响)。
    if let Some(message_index) = active_turn.message_index {
        entry["message_index"] = json!(message_index);
    }
    // 待替换标志随终态落盘(2026-11-27 review 指控 5):收口时标志仍在,说明
    // 替换从未被确认保存(编辑在替换落盘前被拒/失败)——这个锚点指向的槽位
    // 内容仍是旧问答,持久化标志让重载后的读取方继续按「不可配对」处理,旧
    // 问答的成功状态不被失败终态覆盖。成功路径不经过这里:admitted 提交发布
    // 已把注册条目的标志清掉,终态写入时没有这个键,重载后恢复锚点配对。
    if active_turn.anchor_pending_replacement {
        entry["anchor_pending_replacement"] = json!(true);
    }
    if let Some(engine_acquire) = active_turn.engine_acquire {
        entry["engine_startup"] = json!({
            "engine_ready_timestamp": active_turn.engine_ready_timestamp,
            "engine_turn_started_timestamp": active_turn.engine_turn_started_timestamp,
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
    // semantics. An earlier entry is not the turn these events belong to. It
    // is either a stale leftover no path closes today — a sender whose future
    // is lost between registering and its failure arm (the reservation's Drop
    // reopens the gate without releasing timing, and the unsubmitted claim
    // then finds nothing active to claim) — or a scheduled-channel turn
    // registered without a reservation (see finish_turn_internal).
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

/// Record the foundation's authoritative turn-start instant. CodeWhale emits
/// this after route resolution and admission, but before request assembly and
/// provider dispatch, so it separates host/command preparation from model
/// time-to-first-visible-output without guessing at internal stages.
///
/// Stamps only the entry bound to `submission_id` (`None` only stamps an
/// unbound tail): an overtaking or earlier turn's `TurnStarted` must never
/// stamp a newer turn's entry and make it look admitted.
pub fn record_engine_turn_started_at(
    session_id: &str,
    submission_id: Option<&str>,
    timestamp: i64,
) {
    let submission_id = submission_id.filter(|id| !id.is_empty());
    if let Ok(mut map) = active_turns().lock()
        && let Some(queue) = map.get_mut(session_id)
    {
        let target = match submission_id {
            Some(submission_id) => queue
                .iter_mut()
                .rev()
                .find(|turn| turn.submission_id.as_deref() == Some(submission_id)),
            None => queue
                .back_mut()
                .filter(|turn| turn.submission_id.is_none() && turn.epoch.is_none()),
        };
        if let Some(active) = target
            && active.engine_turn_started_timestamp.is_none()
        {
            active.engine_turn_started_timestamp = Some(timestamp);
        }
    }
}

#[cfg(any(feature = "benchmark-hooks", test))]
pub fn record_engine_turn_started(session_id: &str) {
    record_first_event(session_id, "engine_turn_started", None);
}

/// Capture the first user-visible text delta for startup diagnostics. Empty
/// deltas are intentionally excluded from this production metric. Bound to
/// the active turn's `submission_id` so a neighboring turn's tail is spared.
pub fn record_first_output(session_id: &str, submission_id: Option<&str>) {
    let submission_id = submission_id.filter(|id| !id.is_empty());
    if let Ok(mut map) = active_turns().lock()
        && let Some(queue) = map.get_mut(session_id)
    {
        let target = match submission_id {
            Some(submission_id) => queue
                .iter_mut()
                .rev()
                .find(|turn| turn.submission_id.as_deref() == Some(submission_id)),
            None => queue
                .back_mut()
                .filter(|turn| turn.submission_id.is_none() && turn.epoch.is_none()),
        };
        if let Some(active) = target
            && active.first_output_timestamp.is_none()
        {
            active.first_output_timestamp = Some(now_ms());
        }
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
    /// 只存在于读取接口的传输层标记,不落盘:该 user_start 尚无 assistant_done
    /// 配对,且这一轮仍在注册表里在飞(`in_flight_turns`)。区别于「进程崩溃留下的孤儿」
    /// (无终态且 turn 不活跃,前端渲染已中断);在飞轮次必须渲染成处理中,
    /// 否则 web 端整页重载 / 未亲见 turn 开始的客户端会显示假「已中断」。
    /// (2026-11-23 实证:升级 turn 进行中浏览器后台标签被卸载,回前台重载后
    /// busy=false,无终态记录被判 incomplete 徽「已中断」,turn 实际仍在跑。)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub live: bool,
    /// live 轮次的用户消息在会话记录(SavedSession.messages)中的下标,与附件
    /// 账本的 `message_index`、前端用户气泡的 `messageIndex` 是同一个键。前端
    /// 据此把记录锚到对应 Turn 上——时间线里的记录可能多于可见 Turn(编辑
    /// 重发、重试、回退都不清理 sidecar),按条数做位置配对会把记录当冗余丢掉。
    /// live 行由注册表随 `live` 标记带出;assistant_done 行自 2026-11-26 起由
    /// 收口路径持久化(2026-11-26 review 指控 1:已收口记录保留锚点),不再仅
    /// 随 live 返回;发送方未绑定下标时省略。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_index: Option<u64>,
    /// live 行由注册表推导,不落盘:live 轮次的锚点指向「将被替换的旧消息」,
    /// 替换内容尚未落盘(编辑重发的登记→admission 窗口)。冷加载读取方的内容
    /// 快照此时仍是旧问题,前端对置位记录不参与锚点/位置配对,免得把旧问答
    /// 套上新轮次的 running 状态;替换落盘后发送方清除该标志,下一次读取恢复
    /// 正常配对。assistant_done 行自 2026-11-27 起在「替换未确认保存」时由
    /// 收口路径持久化该标志(2026-11-27 review 指控 5:失败终态的锚点不得
    /// 配对旧问答),解析时采信磁盘键。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub anchor_pending_replacement: bool,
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

/// 「有效预约」在读取面的三态解析结果。
///
/// 迟登记遮蔽(2026-11-27 review 指控 6):普通取消后再次发送,已作废的旧
/// 请求可能迟于新轮登记——它的注册条目排在队列后段、行也更晚,按「最后一条
/// 开行」选 live 会让无预约的迟登记遮住仍在飞的有效轮。会话当前预约 epoch
/// (EnginePool 的 turn generation)命中的条目才是有效轮。
///
/// **语义变化(round-4 m-22/F2 的接线修复)**:此前读取面用 `Option<String>`
/// 表达解析结果,生产接线 `preferred_epoch.and_then(..)` 把「有有效预约、但
/// 注册表里没有携带该 epoch 的条目」塌缩成 `None`,`mark_live_open_turn` 随即
/// 回落「最后一条开启行」——正是 preferred 机制要击败的遮蔽规则,而那条
/// round-4 断言钉的入参组合生产路径根本产生不了。本枚举把三态钉在类型上:
/// 调用方无法再把「预约存在但未解析到条目」与「没有预约」混为一谈。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreferredLiveTurn {
    /// 调用方没有有效预约 epoch(自主轮次、池查询失败、计划执行等无预约
    /// 发送):回落既有「最后一条开启行」规则。
    Unrequested,
    /// 有效预约命中一条注册条目:只标它。
    Resolved(String),
    /// 有效预约存在,但注册表里没有携带该 epoch 的条目(发送方登记与
    /// `bind_turn_epoch` 之间的微窗口、该轮已被收口、或锁中毒):
    /// **不得**回落「最后一条开启行」——本次读取不标任何行,等下一次读取
    /// 条目就位后自然命中。
    Unresolved,
}

/// 把会话当前预约 epoch 解析成读取面的三态 preferred(见 `PreferredLiveTurn`)。
pub fn preferred_live_turn(session_id: &str, epoch: Option<u64>) -> PreferredLiveTurn {
    if epoch.is_none() {
        return PreferredLiveTurn::Unrequested;
    }
    // 锁中毒 / 会话无注册条目都属于「预约存在但解析不到条目」:宁可本次不标
    // live,也不回落遮蔽规则。
    let Ok(map) = active_turns().lock() else {
        return PreferredLiveTurn::Unresolved;
    };
    preferred_live_turn_in(&map, session_id, epoch)
}

fn preferred_live_turn_in(
    map: &HashMap<String, VecDeque<ActiveTurnTiming>>,
    session_id: &str,
    epoch: Option<u64>,
) -> PreferredLiveTurn {
    let Some(epoch) = epoch else {
        return PreferredLiveTurn::Unrequested;
    };
    let Some(queue) = map.get(session_id) else {
        return PreferredLiveTurn::Unresolved;
    };
    match queue.iter().rev().find(|turn| turn.epoch == Some(epoch)) {
        Some(turn) => PreferredLiveTurn::Resolved(turn.turn_id.clone()),
        None => {
            // round-11 审：队列里一个携带 epoch 的条目都没有时回落
            // Unrequested（末条开启行规则）。典型场景：计划执行的轮次以
            // 无 epoch 形态注册（`start_turn`），提交后读取面携带的却是
            // 提交时划定的预约 epoch——原样 Unresolved 会让「计划执行 ⇒
            // Unrequested」的分支在生产永远不可达，运行中的自动化在
            // 重载/后台恢复后永远拿不到 live 标记。队列里没有 epoch 条目，
            // 就不存在会被遮蔽的 epoch 命中；Unresolved 臂防御的两个场景
            // （发送方登记与 bind 之间的微窗口、陈旧 epoch 条目遮蔽——
            // 迟登记作废条目会把已作废轮次标成 live）都以存在 Some(_)
            // 条目为前提，防御不变。
            let any_bound = queue.iter().any(|turn| turn.epoch.is_some());
            if any_bound {
                PreferredLiveTurn::Unresolved
            } else {
                PreferredLiveTurn::Unrequested
            }
        }
    }
}

/// Snapshot `in_flight` and the tri-state `preferred` under the **same**
/// `ACTIVE_TURNS` lock. With two separate lock acquisitions, T1 closing or T2
/// registering between them could make `preferred` and `in_flight` come from
/// different states, leaving the live marker inconsistent with the in-flight
/// snapshot. Callers resolve the reservation epoch immediately before calling
/// this function (and inside `spawn_blocking`); a single lock guarantees that
/// the `id` in `Resolved(id)` appears in the returned `in_flight` snapshot.
pub fn live_turn_snapshot(
    session_id: &str,
    preferred_epoch: Option<u64>,
) -> (Vec<InFlightTurn>, PreferredLiveTurn) {
    let Ok(map) = active_turns().lock() else {
        let preferred = if preferred_epoch.is_some() {
            PreferredLiveTurn::Unresolved
        } else {
            PreferredLiveTurn::Unrequested
        };
        return (Vec::new(), preferred);
    };
    (
        in_flight_turns_in(&map, session_id),
        preferred_live_turn_in(&map, session_id, preferred_epoch),
    )
}

/// 给「仍在飞」的未闭合轮次打 live 标记:找到没有 assistant_done 配对的
/// user_start,置 `live = true` 并带出该轮的 `message_index` 锚点;其余事件
/// 不动。
///
/// 选择规则(`preferred` 三态,见 `PreferredLiveTurn`):
///
/// - `Resolved(id)`:只标该 id 的无终态开行(有效预约的轮次——迟登记的
///   作废条目不得遮住仍在飞的轮,2026-11-27 review 指控 6);该行尚未落盘
///   或已闭合时本次不标任何行。
/// - `Unresolved`(有效预约存在、且注册表里有携带 epoch 的条目但没有命中
///   该 epoch 的):**不标任何行**,绝不回落「最后一条开启行」——那正是
///   preferred 机制要击败的遮蔽规则,会把已作废的迟到登记标成 live
///   (round-4 m-22/F2)。
/// - `Unresolved` 的例外(round-11 审):注册表条目**全部**不带 epoch 时
///   (典型:计划执行的轮次以无 epoch 形态注册,而读取面携带提交时划定的
///   预约 epoch),按 `Unrequested` 回落——没有 epoch 条目就不存在会被
///   遮蔽的命中,原样不标会让「计划执行」分支在生产永远不可达。
/// - `Unrequested`(自主轮次、池查询失败、计划执行等无预约发送):回退既有
///   规则——最后一条无终态开行。
///
/// `in_flight` 是注册表快照(`in_flight_turns` 的输出)。只标记 timing id
/// 在快照里的那一条 —— 无终态且 turn 不活跃的记录是进程崩溃留下的孤儿,
/// 保持无标记,前端继续按已中断渲染;快照里有轮次在飞、但最后一条无终态
/// 记录不是它(例如该轮 user_start 写盘失败)时同样不标记,免得把一轮的
/// live 标记和锚点挂到另一轮的记录上。`events` 需已按 timestamp 升序
/// (即 `read_timeline` 的输出)。
pub fn mark_live_open_turn(
    events: &mut [TimelineEvent],
    in_flight: &[InFlightTurn],
    preferred: &PreferredLiveTurn,
) {
    let closed: HashSet<&str> = events
        .iter()
        .filter(|event| event.event == "assistant_done")
        .map(|event| event.turn_id.as_str())
        .collect();
    let open_index_by_turn_id = |turn_id: &str| -> Option<usize> {
        events.iter().position(|event| {
            event.event == "user_start"
                && event.turn_id == turn_id
                && !closed.contains(event.turn_id.as_str())
        })
    };
    // 指控 6 的首选语义(round-4 m-22/F2)：preferred 命中即只标它；预约存在
    // 但未解析到条目(登记先于 user_start 落盘的微窗口、该行写失败、或条目
    // 尚未绑定 epoch)不得回退「最后一条开启行」——那正是 preferred 机制要
    // 击败的遮蔽规则，会把已作废的迟到登记标成 live。只有完全没有预约
    // (Unrequested)的调用方保留旧回退。
    let index = match preferred {
        PreferredLiveTurn::Resolved(turn_id) => open_index_by_turn_id(turn_id),
        PreferredLiveTurn::Unresolved => None,
        PreferredLiveTurn::Unrequested => events.iter().rposition(|event| {
            event.event == "user_start" && !closed.contains(event.turn_id.as_str())
        }),
    };
    let Some(index) = index else {
        return;
    };
    let Some(turn) = in_flight
        .iter()
        .find(|turn| turn.turn_id == events[index].turn_id)
    else {
        return;
    };
    events[index].live = true;
    events[index].message_index = turn.message_index;
    events[index].anchor_pending_replacement = turn.anchor_pending_replacement;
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
        // live 是读取时由注册表推导的传输层标记,磁盘上的同名键不采信。
        // anchor_pending_replacement 分两个来源:live 行由注册表推导
        // (mark_live_open_turn 覆写);assistant_done 行自 2026-11-27 起由
        // 收口路径在「替换未确认保存」时持久化写入(指控 5:失败终态的锚点
        // 不得配对旧问答),解析时采信;user_start 行的磁盘键一律丢弃。
        // message_index 分两个来源:live 行由注册表推导
        // (mark_live_open_turn 覆写),user_start 行的磁盘键一律
        // 丢弃(伪造锚点不得影响配对);assistant_done 行自 2026-11-26 起由
        // 收口路径持久化写入(指控 1:已收口记录保留锚点),解析时采信。
        live: false,
        message_index: if event == "assistant_done" {
            v.get("message_index").and_then(|x| x.as_u64())
        } else {
            None
        },
        anchor_pending_replacement: if event == "assistant_done" {
            v.get("anchor_pending_replacement")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
        } else {
            false
        },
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
    /// 因此不对称(首=开始,末=结束)。末轮未收口(崩溃/截断/写盘失败,见
    /// incomplete_turns)时,该值是这轮 user_start 的时刻。
    pub last_turn_ts: Option<String>,
    pub completed_turns: usize,
    pub failed_turns: usize,
    /// 用户主动 Ctrl-C / 超时中断的轮次(engine TurnOutcomeStatus::Interrupted、
    /// ACP Cancelled 映射、调度取消兜底均落此桶)。
    pub interrupted_turns: usize,
    /// ACP 会话因 MaxTokens / MaxTurnRequests 上限收口的轮次(codex_acp 落盘
    /// "LimitReached"):既非失败也非中断,单独成桶避免落进 unknown。
    pub limit_reached_turns: usize,
    /// ACP 会话模型拒绝(StopReason::Refusal → "Refused")收口的轮次。
    pub refused_turns: usize,
    /// 有 user_start 但没有 assistant_done 的轮次:进程退出、文件尾部截断、
    /// 或 user_start 之后的写盘失败,都落在这里。提交前取消不在此列:认领
    /// 发生在 start_turn 之前时该轮尚未登记,之后时由认领路径(或被拒的
    /// 发送方)落 send_error 终态。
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

    /// Panic-safe guard for tests mutating `PINVOU3_HOME` / global
    /// `ACTIVE_TURNS`. Declare AFTER the `ENV_LOCK` binding so both this
    /// struct's `Drop` (removing sessions registered by the test) and its
    /// `EnvRestore` field drop run while `ENV_LOCK` is still held.
    struct TimingEnvCleanup {
        _env_restore: crate::platform::test_support::EnvRestore,
        existing_sessions: HashSet<String>,
    }

    impl TimingEnvCleanup {
        fn capture() -> Self {
            let existing_sessions = active_turns()
                .lock()
                .map(|map| map.keys().cloned().collect())
                .unwrap_or_default();
            Self {
                _env_restore: crate::platform::test_support::EnvRestore::capture(&["PINVOU3_HOME"]),
                existing_sessions,
            }
        }
    }

    impl Drop for TimingEnvCleanup {
        fn drop(&mut self) {
            if let Ok(mut map) = active_turns().lock() {
                map.retain(|session_id, _| self.existing_sessions.contains(session_id));
            }
        }
    }

    fn create_recovery_fixture() -> (SessionStore, String) {
        let home = crate::platform::paths::pinvou3_home();
        let store = SessionStore::boot_with_scheduled_root(home.join("scheduled")).unwrap();
        let session = store.create_new("fixture".into(), None, home).unwrap();
        (store, session.metadata.id)
    }

    #[test]
    fn model_recovery_off_turn_child_has_durable_independent_ownership() {
        crate::platform::test_support::with_temp_home("model-recovery-off-turn", || {
            let _timing_env = TimingEnvCleanup::capture();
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
            let _timing_env = TimingEnvCleanup::capture();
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
            let _timing_env = TimingEnvCleanup::capture();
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
            let _timing_env = TimingEnvCleanup::capture();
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
            let _timing_env = TimingEnvCleanup::capture();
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
            let _timing_env = TimingEnvCleanup::capture();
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
        let _timing_env = TimingEnvCleanup::capture();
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
    fn finish_turn_with_usage_records_usage_field() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-usage-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-usage";
        start_turn(sid);
        finish_turn_with_usage(
            sid,
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 1200,
                output_tokens: 350,
                cache_hit_tokens: 800,
                cache_miss_tokens: 400,
                ..Default::default()
            }),
        );

        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2);
        let done = timeline
            .iter()
            .find(|e| e.event == "assistant_done")
            .expect("has assistant_done");
        let u = done.usage.expect("usage recorded");
        assert_eq!(u.input_tokens, 1200);
        assert_eq!(u.output_tokens, 350);
        assert_eq!(u.cache_hit_tokens, 800);
        assert_eq!(u.cache_miss_tokens, 400);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn context_snapshot_roundtrips_without_polluting_stats() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

        // The unpaired snapshot must not affect turn or token totals.
        let stats = compute_stats(sid).unwrap();
        assert_eq!(stats.turn_count, 1);
        assert_eq!(stats.total_input_tokens, 1000);

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_handles_missing_file() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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
        let _timing_env = TimingEnvCleanup::capture();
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
        let _timing_env = TimingEnvCleanup::capture();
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
    fn compute_stats_aggregates_usage_and_status() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

    /// 缺失 session(sidecar 不存在)返回全零 stats,而不是报错——
    /// 老 session 没有侧车文件,诊断入口按零值展示。
    #[test]
    fn compute_stats_on_missing_session_is_default() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

    /// [F2] Interrupted 终态之前被 `_ => {}` 静默丢弃,导致 turn_count 与
    /// completed+failed 对不上。验证终态分桶且大小写不敏感(产线写入
    /// PascalCase,脏数据可能是 lowercase)。
    #[test]
    fn compute_stats_counts_interrupted_terminal_state() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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
        // 全部终态桶加 incomplete/unknown 必须等于 turn_count。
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

    /// 真实产线写出的边缘终态全部归位:send_error 归 failed、未知状态归
    /// unknown、未收口 turn 归 incomplete、ACP 的 LimitReached/Refused 归
    /// 各自的桶。每个终态同时覆盖非产线大小写变体。
    #[test]
    fn compute_stats_classifies_real_terminal_edges() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

        // clear_session 只清内存队列,不写 sidecar 事件。
        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_skips_events_without_required_identity() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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
        assert_eq!(compute_stats(sid).unwrap().turn_count, 1);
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
        let _timing_env = TimingEnvCleanup::capture();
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
        assert!(compute_stats("session-io-error").is_err());

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn read_timeline_rejects_oversized_sidecar() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

    /// 孤儿 assistant_done(同 turn_id 无 user_start,多来自 user_start
    /// 写盘失败或截断)不得计入 turn_count、任何终态分桶或 token 总和。
    #[test]
    fn compute_stats_excludes_orphan_assistant_done() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

    /// 首末时间戳只取有 user_start 的真实轮次,头部和尾部的孤儿事件及
    /// context_snapshot 不得影响结果;末轮未收口时使用其 user_start。
    #[test]
    fn compute_stats_first_last_ts_semantics() {
        let _env_guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-ts-semantics-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // 头孤儿 done(T0)→ 轮A(T1,T2)→ 轮B(T3,T4)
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

        // 再加一轮只有 user_start(T7)→ 尾孤儿 done(T8)。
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
        let _timing_env = TimingEnvCleanup::capture();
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

        let stats = compute_stats(sid).unwrap();
        // turn_count 不被坏事件污染(还是 1)
        assert_eq!(stats.turn_count, 1);
        // first/last 都不是 1970(脏事件 timestamp=0 排序后会变成 first)
        assert!(stats.first_turn_ts.is_some());
        assert!(stats.last_turn_ts.is_some());

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Earlier entries in the queue can only be stale ids left by the
    /// "canceled before submit" path (no terminal recorded). Start two
    /// turns in a row to simulate stale residue, then finish: the terminal
    /// must be attributed to the last queued turn. The 2026-11-26 review
    /// (指控 3) replaced the old whole-queue wipe with identity-precise
    /// claims: the stale unbound residue is now reaped explicitly with a
    /// `send_error` ghost terminal (the projector drops send_error rows, so
    /// no visible turn is fabricated), the claim itself only removes one
    /// entry, and once the queue is cleared a further finish records
    /// nothing — a FIFO pop would attribute assistant_done to the stale
    /// turn while the real id stays stuck in the queue, mis-attributing
    /// later turns.
    #[test]
    fn finish_turn_attributes_terminal_to_newest_queued_turn() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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
        // 只摘认领到的那一条:终态归最新登记;stale 残留幸存,由它自身的身份
        // 路径(取消认领按 epoch / 发送失败按 id)清理——整队清空正是
        // 2026-11-26 review 指控 3 要废除的行为。
        assert_eq!(done.len(), 1);
        assert_eq!(
            done[0].turn_id, live,
            "terminal must be attributed to the newest queued turn"
        );
        assert_ne!(done[0].turn_id, stale);
        assert!(
            has_active_turn(sid),
            "the stale residue survives the tail claim"
        );

        // 残留由它自己的身份路径收口(此处模拟发送失败分支的按 id 收口)。
        finish_turn_by_id(sid, &stale, "send_error", None);
        assert!(!has_active_turn(sid));
        assert_eq!(
            read_timeline(sid)
                .unwrap()
                .iter()
                .filter(|e| e.event == "assistant_done")
                .count(),
            2,
            "each entry closes exactly once"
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
        let _timing_env = TimingEnvCleanup::capture();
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

    /// Full chain for TurnUsage: persisting all fields, reading them back, and
    /// compute_stats accumulation. [F3] verifies the forward-compat field set
    /// (cache_write_tokens / reasoning_tokens) keeps every field, while also
    /// covering the basic fields (input/output/cache_hit/cache_miss).
    #[test]
    fn finish_turn_with_usage_records_all_usage_fields() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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

        let stats = compute_stats(sid).unwrap();
        assert_eq!(stats.total_cache_write_tokens, 80);
        assert_eq!(stats.total_reasoning_tokens, 500);

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Two queued turns: after two consecutive start_turn calls enqueue on
    /// the same session, one observation finish consumes a single turn.
    /// The forwarder previously double-finished (usage variant +
    /// observation variant), popping twice and corrupting the second
    /// turn's assistant_done; that call site has since converged to a
    /// single observation finish, and this test pins the "one finish
    /// consumes one active turn" semantics.
    /// Attribution follows the tail-pop semantics (finish_turn_internal):
    /// under the single-flight guarantee the in-flight turn is the last one
    /// queued, and earlier entries are stale turns left by "canceled before
    /// submit" — the terminal lands on second, the whole queue is cleared,
    /// stale first produces no terminal event, and later finishes are
    /// no-ops.
    #[test]
    fn single_observation_finish_tail_pops_latest_turn_and_clears_queue() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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
        // Tail-pop attribution: the terminal lands on the last-queued
        // second (the in-flight turn under single flight); the stale
        // first survives untouched (2026-11-26 review 指控 3: claims
        // remove exactly one entry, never the queue).
        assert_eq!(done_events.len(), 1, "exactly the claimed turn is finished");
        assert_eq!(done_events[0].turn_id, second);
        // observation 字段随该次收尾落盘,不因重复收尾丢失。
        assert_eq!(done_events[0].tool_calls, Some(0));
        assert!(done_events[0].authorized_tool_catalog.is_some());

        // The stale residue is closed by its own identity path (the
        // send-failure branch's by-id close), without observation fields.
        finish_turn_by_id(sid, &first, "send_error", None);
        let timeline = read_timeline(sid).unwrap();
        let done_events: Vec<_> = timeline
            .iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(done_events.len(), 2, "each entry closes exactly once");
        assert_eq!(done_events[1].turn_id, first);
        assert_eq!(done_events[1].status.as_deref(), Some("send_error"));
        assert_eq!(done_events[1].tool_calls, None, "no observation re-fire");

        // Queue drained: further session-keyed finishes are no-ops.
        finish_turn_with_observation(sid, "Completed", None, None, None);
        assert_eq!(
            read_timeline(sid)
                .unwrap()
                .iter()
                .filter(|event| event.event == "assistant_done")
                .count(),
            2,
            "finish on an emptied queue is a no-op"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn engine_startup_observation_is_folded_into_existing_terminal_write() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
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
        record_engine_turn_started_at(sid, None, 1_700_000_000_123);
        record_first_output(sid, None);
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
        assert_eq!(
            terminal["engine_startup"]["engine_turn_started_timestamp"],
            1_700_000_000_123_i64
        );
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
        let _timing_env = TimingEnvCleanup::capture();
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
        let _timing_env = TimingEnvCleanup::capture();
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

    fn sample_event(turn_id: &str, event: &str, timestamp: i64) -> TimelineEvent {
        TimelineEvent {
            turn_id: turn_id.to_string(),
            event: event.to_string(),
            timestamp,
            ts: format!("1970-01-01T00:00:{timestamp:02}Z"),
            status: None,
            error: None,
            model_recovery: None,
            agent_id: None,
            usage: None,
            live: false,
            message_index: None,
            anchor_pending_replacement: false,
            #[cfg(any(feature = "benchmark-hooks", test))]
            tool_name: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            tool_id: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            tool_calls: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            tool_failures: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            authorized_tool_catalog: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            elapsed_ms: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            request_duration_ms: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            ttft_ms: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            input_tokens: None,
            #[cfg(any(feature = "benchmark-hooks", test))]
            output_tokens: None,
        }
    }

    fn in_flight(turn_id: &str, message_index: Option<u64>) -> InFlightTurn {
        InFlightTurn {
            turn_id: turn_id.to_string(),
            message_index,
            anchor_pending_replacement: false,
        }
    }

    /// live 标记只落在最后一个无终态的 user_start 上;已闭合轮次保持无标记。
    /// 标记按 timing id 对齐注册表快照:最后一条无终态记录不在快照里
    /// (孤儿,或快照里在飞的是别的轮次)时不标记,锚点也不外借。
    #[test]
    fn mark_live_open_turn_flags_only_the_open_turn() {
        let t1 = [in_flight("t1", Some(7))];
        let mut events = vec![
            sample_event("t0", "user_start", 100),
            sample_event("t0", "assistant_done", 200),
            sample_event("t1", "user_start", 300),
            sample_event("t1", "assistant_done", 400),
        ];
        mark_live_open_turn(&mut events, &t1, &PreferredLiveTurn::Unrequested);
        assert!(
            events.iter().all(|event| !event.live),
            "fully paired turns must stay unflagged"
        );
        assert!(
            events.iter().all(|event| event.message_index.is_none()),
            "closed turns must not carry an anchor"
        );

        let mut events = vec![
            sample_event("t0", "user_start", 100),
            sample_event("t0", "assistant_done", 200),
            sample_event("t1", "user_start", 300),
        ];
        mark_live_open_turn(&mut events, &t1, &PreferredLiveTurn::Unrequested);
        assert!(events[2].live, "the open turn must be flagged");
        assert_eq!(
            events[2].message_index,
            Some(7),
            "the flag carries its own turn's anchor"
        );
        assert!(
            events[..2].iter().all(|event| !event.live),
            "closed turns must stay unflagged"
        );

        // 多个无终态 user_start(孤儿 + 在飞并存):只标最后一个。
        let mut events = vec![
            sample_event("orphan", "user_start", 50),
            sample_event("t1", "user_start", 300),
        ];
        mark_live_open_turn(&mut events, &t1, &PreferredLiveTurn::Unrequested);
        assert!(!events[0].live, "older open turns must stay unflagged");
        assert!(events[1].live);

        // 发送方没有绑定下标:仍然打 live 标记,锚点省略(前端退回位置配对)。
        let mut events = vec![sample_event("t1", "user_start", 300)];
        mark_live_open_turn(
            &mut events,
            &[in_flight("t1", None)],
            &PreferredLiveTurn::Unrequested,
        );
        assert!(events[0].live);
        assert_eq!(events[0].message_index, None);

        // 孤儿:注册表里没有在飞轮次 → 无终态记录保持无标记(已中断)。
        let mut events = vec![
            sample_event("t0", "user_start", 100),
            sample_event("t1", "user_start", 300),
        ];
        mark_live_open_turn(&mut events, &[], &PreferredLiveTurn::Unrequested);
        assert!(
            events
                .iter()
                .all(|event| !event.live && event.message_index.is_none()),
            "an orphan open turn must not be flagged live"
        );

        // 注册表里在飞的是别的轮次(这条 user_start 写盘失败,或已被取代):
        // 不得把那一轮的 live 标记和锚点挂到这条记录上。
        let mut events = vec![
            sample_event("t0", "user_start", 100),
            sample_event("t9", "user_start", 300),
        ];
        mark_live_open_turn(&mut events, &t1, &PreferredLiveTurn::Unrequested);
        assert!(
            events
                .iter()
                .all(|event| !event.live && event.message_index.is_none()),
            "a live flag must never be anchored to another turn's row"
        );

        let mut events: Vec<TimelineEvent> = Vec::new();
        mark_live_open_turn(&mut events, &t1, &PreferredLiveTurn::Unrequested);
        assert!(events.is_empty(), "empty timeline must stay empty");
    }

    /// round-4 m-22/F2(接线修复后的生产可达形状):preferred 解析结果是三态
    /// (`PreferredLiveTurn`),不再是会被 `and_then` 塌缩的 `Option`。
    ///
    /// - `Resolved` 命中 → 只标命中行;
    /// - `Resolved` 未命中(该轮 user_start 行尚未落盘 / 写盘失败)→ 什么都不标;
    /// - `Unresolved`(生产可达:会话有有效预约 epoch,但注册表里没有携带该
    ///   epoch 的条目)→ **不得**回落「最后一条开启行」——那正是 preferred
    ///   机制要击败的遮蔽规则,取消后立刻重发会把已作废的迟到登记标成 live;
    /// - `Unrequested`(自主轮次 / 池查询失败 / 计划执行)→ 保留旧回退。
    #[test]
    fn mark_live_open_turn_preferred_miss_does_not_fall_back_to_last_open_row() {
        // Resolved 但该轮的行尚未落盘，只有上一条作废开启行在场：
        // 什么都不标（等下一次读取，行落盘后自然命中 preferred）。
        let mut events = vec![sample_event("t0", "user_start", 100)];
        mark_live_open_turn(
            &mut events,
            &[in_flight("t1", Some(7))],
            &PreferredLiveTurn::Resolved("t1".to_string()),
        );
        assert!(
            events.iter().all(|event| !event.live),
            "a preferred miss must not shadow onto the stale open row"
        );

        // 生产可达的未命中：预约存在、注册表里没有携带该 epoch 的条目（发送方
        // 登记与 bind_turn_epoch 之间的微窗口，或该轮已被收口）。此前生产接线
        // 把这一态塌缩成 None 并回落遮蔽规则——作废的迟到登记会被标成 live。
        let mut events = vec![sample_event("t0", "user_start", 100)];
        mark_live_open_turn(
            &mut events,
            &[in_flight("t0", Some(5))],
            &PreferredLiveTurn::Unresolved,
        );
        assert!(
            events.iter().all(|event| !event.live),
            "an unresolved reservation must not fall back to the last open row"
        );

        // 对照：完全没有预约(Unrequested)时旧行为保留——最后一条开启行被标。
        let mut events = vec![sample_event("t0", "user_start", 100)];
        mark_live_open_turn(
            &mut events,
            &[in_flight("t0", Some(5))],
            &PreferredLiveTurn::Unrequested,
        );
        assert!(
            events[0].live,
            "an unrequested preferred keeps the legacy fallback"
        );

        // Resolved 命中:行为不变——只标命中行。
        let mut events = vec![
            sample_event("t0", "user_start", 100),
            sample_event("t1", "user_start", 300),
        ];
        mark_live_open_turn(
            &mut events,
            &[in_flight("t1", Some(7))],
            &PreferredLiveTurn::Resolved("t1".to_string()),
        );
        assert!(!events[0].live && events[1].live);
    }

    /// 注册表侧的锚点链:`in_flight_turns` 快照带出各轮自己绑定的下标,
    /// 绑定按 timing id 命中,同会话叠了第二条登记时也各归各的轮次。
    #[test]
    fn in_flight_snapshot_and_anchor_follow_the_registered_turn() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-in-flight-anchor-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-in-flight-anchor";
        assert!(in_flight_turns(sid).is_empty());

        let first = start_turn(sid);
        assert_eq!(in_flight_turns(sid), vec![in_flight(&first, None)]);

        assert!(bind_turn_message_index(sid, &first, 5));
        assert_eq!(in_flight_turns(sid), vec![in_flight(&first, Some(5))]);
        // 未登记的 timing id(已收口,或从未 start_turn)不绑定,也不新建条目。
        assert!(!bind_turn_message_index(sid, "turn-never-registered", 9));
        assert_eq!(in_flight_turns(sid), vec![in_flight(&first, Some(5))]);

        let second = start_turn(sid);
        assert!(bind_turn_message_index(sid, &second, 6));
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&first, Some(5)), in_flight(&second, Some(6))]
        );

        finish_turn(sid, "Completed", None);
        // 只摘认领到的那一条(2026-11-26 review 指控 3):tail 收口摘走 second,
        // 更早登记的 first 幸存——它的 user_start 快照原样保留。
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&first, Some(5))],
            "the tail claim must not wipe the older registration"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 磁盘 → 读取 → 标记的整条链:live 轮次的 user_start 行带出自己绑定的
    /// 下标,且这两个键只出现在读取接口的输出里,不回写 sidecar。
    #[test]
    fn read_and_mark_carries_the_anchor_of_the_in_flight_turn() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-read-anchor-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-read-anchor";
        let turn_id = start_turn(sid);
        assert!(bind_turn_message_index(sid, &turn_id, 3));

        let mut events = read_timeline(sid).unwrap();
        assert_eq!(events.len(), 1);
        assert!(
            !events[0].live,
            "read_timeline itself must stay transport-neutral"
        );
        mark_live_open_turn(
            &mut events,
            &in_flight_turns(sid),
            &PreferredLiveTurn::Unrequested,
        );
        let wire = serde_json::to_value(&events[0]).unwrap();
        assert_eq!(wire["live"], json!(true));
        assert_eq!(wire["message_index"], json!(3));

        let on_disk =
            std::fs::read_to_string(crate::platform::paths::session_timing_events(sid)).unwrap();
        assert!(
            !on_disk.contains("message_index") && !on_disk.contains("\"live\""),
            "the anchor and the live flag must never be persisted: {on_disk}"
        );

        // 注册表是进程级共享的:收掉自己登记的条目,别留给并行的用例。
        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 绑定按 timing id 命中,不认队尾(round-3 评审补钉):队里叠着第二条
    /// 登记时,给「不在队尾」的那一轮绑定必须落到它自己身上,队尾那条不动。
    /// 只认队尾的实现要么拒绝给非队尾那一轮绑定(锚点丢失,前端退回位置
    /// 配对),要么把它的下标记到队尾那一轮身上;live 标记按 timing id
    /// 对齐,不会串。
    #[test]
    fn anchor_binding_reaches_a_non_tail_entry() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-anchor-non-tail-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-anchor-non-tail";
        let first = start_turn(sid);
        let second = start_turn(sid);
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&first, None), in_flight(&second, None)]
        );

        // 非队尾的那一轮:绑定落到它自己身上。
        assert!(bind_turn_message_index(sid, &first, 4));
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&first, Some(4)), in_flight(&second, None)],
            "binding a non-tail entry must not touch the tail"
        );
        // 队尾照常。
        assert!(bind_turn_message_index(sid, &second, 9));
        // 再次绑定非队尾:覆盖它自己原来的值,仍然不碰队尾。
        assert!(bind_turn_message_index(sid, &first, 6));
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&first, Some(6)), in_flight(&second, Some(9))],
            "a re-bind must overwrite only the named turn's own anchor"
        );
        // 未登记的 id:什么都不动。
        assert!(!bind_turn_message_index(sid, "turn-never-registered", 1));
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&first, Some(6)), in_flight(&second, Some(9))]
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 发送失败按 timing id 收口(round-3 评审):只取走自己登记的那一轮。
    /// 发送方的预约可能在它登记之前就已被认领作废,此后新一轮已经登记——按
    /// 会话收口会把新一轮的登记一并清掉,那一轮从此没有终态与 usage,重载后
    /// 被渲染成「已中断」。
    #[test]
    fn finishing_by_id_leaves_a_newer_registration_in_flight() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-finish-by-id-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-finish-by-id";
        // 新一轮先登记;预约已被作废的旧发送方随后才登记(它的准备阶段更慢)。
        let newer = start_turn(sid);
        let stale = start_turn(sid);
        assert!(bind_turn_message_index(sid, &newer, 4));

        finish_turn_by_id(sid, &stale, "send_error", Some("reservation reclaimed"));
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&newer, Some(4))],
            "only the stale sender's own entry is taken; the newer turn stays in flight"
        );
        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 3);
        assert_eq!(timeline[2].event, "assistant_done");
        assert_eq!(
            timeline[2].turn_id, stale,
            "the terminal must pair with the stale sender's own turn"
        );
        assert_eq!(timeline[2].status.as_deref(), Some("send_error"));

        // 新一轮照常收口(forwarder 的按会话终态)。
        finish_turn(sid, "Completed", None);
        assert!(!has_active_turn(sid));
        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 4);
        assert_eq!(timeline[3].turn_id, newer);
        assert_eq!(timeline[3].status.as_deref(), Some("Completed"));

        // 迟到的第二次收口:那一轮已经不在了,no-op。
        finish_turn_by_id(sid, &stale, "send_error", Some("late"));
        assert_eq!(
            read_timeline(sid).unwrap().len(),
            4,
            "no second terminal for an already-closed turn"
        );

        // 队列里只剩一轮时按 id 收口:条目与键一并释放。
        let only = start_turn(sid);
        finish_turn_by_id(sid, &only, "send_error", None);
        assert!(!has_active_turn(sid));
        assert!(in_flight_turns(sid).is_empty());

        // 反过来也一样:迟到的旧发送方先登记,新一轮后登记——按 id 只收旧的
        // 那一条,不弹队尾。
        let stale_first = start_turn(sid);
        let newer_second = start_turn(sid);
        finish_turn_by_id(sid, &stale_first, "send_error", None);
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&newer_second, None)],
            "a by-id close must take the named entry, not the tail"
        );
        assert_eq!(
            read_timeline(sid).unwrap().last().unwrap().turn_id,
            stale_first
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 按会话收口(`finish_turn`)的前提是「要收的就是队尾那一轮」。定时任务
    /// 通道不经预约就登记,用户在同一 sched- 会话上的消息可能登记在它之后,
    /// 它的失败兜底必须按 timing id 只收自己那一轮(交互发送路径与
    /// product_runtime::submit 的同款钉在各自的用例里)。
    #[test]
    fn scheduled_turn_fallbacks_close_their_own_registration_by_id() {
        let source = include_str!("engine_pool.rs");
        let start = source
            .find("async fn run_scheduled_turn<")
            .expect("run_scheduled_turn must exist");
        let body = &source[start
            ..source[start..]
                .find("pub async fn cancel(&self, session_id: &str, keep_inbox: bool)")
                .map(|offset| start + offset)
                .expect("cancel follows run_scheduled_turn")];
        assert!(
            body.matches("timing::finish_turn_by_id(").count() == 2,
            "both fallback arms must close this run's registration by timing id:\n{body}"
        );
        assert!(
            body.contains("if !timing_turn_id.is_empty() {"),
            "nothing may be closed when the run failed before registering"
        );
        assert!(
            !body.contains("timing::finish_turn("),
            "the lane must not close with the session-keyed finish"
        );
    }

    /// 按 id 收口找不到那一轮(别的会话、从未登记)时什么都不写。
    #[test]
    fn finishing_by_an_unknown_id_writes_nothing() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-finish-by-unknown-id-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-finish-by-unknown-id";
        let other = "session-finish-by-unknown-id-other";
        let turn_id = start_turn(sid);

        finish_turn_by_id(other, &turn_id, "send_error", None);
        assert!(
            read_timeline(other).unwrap().is_empty(),
            "a turn id belongs to one session: another session's queue is untouched"
        );
        finish_turn_by_id(sid, "turn-never-registered", "send_error", None);
        assert_eq!(read_timeline(sid).unwrap().len(), 1);
        assert_eq!(
            in_flight_turns(sid),
            vec![in_flight(&turn_id, None)],
            "an unknown id must not disturb the registered turn"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 磁盘上的 `live` 键一律不采信(parse 恒置 false):伪造的 jsonl 行不得让
    /// 前端凭空出现「处理中」轮次,也不得把在飞标记挪到别的 Turn 上。
    /// `message_index` 键只在 assistant_done 行采信(收口路径持久化的绑定
    /// 锚点,2026-11-26 review 指控 1);user_start 行的磁盘锚点仍恒置缺省。
    /// 序化侧:live=false 与无锚点缺省省略,有值显式输出。
    #[test]
    fn live_flag_is_transport_only() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-live-flag-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-live-transport-only";
        let path = crate::platform::paths::session_timing_events(sid);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            concat!(
                r#"{"turn_id":"t0","event":"user_start","timestamp":1,"ts":"1970-01-01T00:00:01Z","live":true}"#,
                "\n",
                r#"{"turn_id":"t1","event":"user_start","timestamp":2,"ts":"1970-01-01T00:00:02Z","live":"yes"}"#,
                "\n",
                r#"{"turn_id":"t2","event":"user_start","timestamp":3,"ts":"1970-01-01T00:00:03Z","message_index":7}"#,
                "\n",
            ),
        )
        .unwrap();

        let events = read_timeline(sid).unwrap();
        assert_eq!(events.len(), 3);
        assert!(
            events.iter().all(|event| !event.live),
            "a forged on-disk live key must be discarded at parse time"
        );
        assert!(
            events.iter().all(|event| event.message_index.is_none()),
            "a forged on-disk anchor must be discarded at parse time"
        );

        let serialized = serde_json::to_string(&sample_event("t4", "user_start", 3)).unwrap();
        assert!(
            !serialized.contains("live") && !serialized.contains("message_index"),
            "live=false / no anchor must be omitted from the serialized form"
        );
        let mut flagged = sample_event("t5", "user_start", 4);
        flagged.live = true;
        flagged.message_index = Some(7);
        let serialized = serde_json::to_string(&flagged).unwrap();
        assert!(
            serialized.contains(r#""live":true"#) && serialized.contains(r#""message_index":7"#),
            "live=true and its anchor must serialize explicitly: {serialized}"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 2026-11-26 review 指控 3:未提交认领按 epoch 精确收口——只取绑定该
    /// epoch 的条目,并发登记窗口里更晚注册的轮次不受影响。
    #[test]
    fn epoch_claim_removes_only_the_bound_entry() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-epoch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-epoch-claim";
        let old = start_turn(sid);
        assert!(bind_turn_epoch(sid, &old, 1));
        let new = start_turn(sid);
        assert!(bind_turn_epoch(sid, &new, 2));

        finish_turn_by_epoch(sid, 2, "Completed", None);
        assert!(
            has_active_turn(sid),
            "the older entry must survive the epoch-2 claim"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(
            done[0].turn_id, new,
            "the epoch-2 claim finishes only its own turn"
        );

        finish_turn_by_epoch(sid, 1, "Interrupted", None);
        assert!(
            !has_active_turn(sid),
            "the epoch-1 claim finishes the older entry"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 登记即绑定:预约轮次的条目从存在那一刻起就带着 epoch,未提交认领按同一
    /// epoch 精确收口,不需要第二次加锁去补绑。登记与补绑分两步时,中间窗口里
    /// 条目没有任何身份,epoch 未命中臂无法区分「自己刚登记的条目」与「另一条
    /// 通道的未绑定条目」(计划执行从不绑 epoch),只能要么错摘要么留死登记。
    #[test]
    fn registration_carries_the_reservation_epoch_atomically() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-registered-epoch-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-registered-epoch";
        let reserved = start_turn_registered(sid, Some(7), false);
        // 另一条通道的未绑定条目排在它后面(计划执行的登记形状)。
        let unbound = start_turn(sid);

        finish_turn_by_epoch(sid, 7, "send_error", None);
        assert!(
            has_active_turn(sid),
            "an unbound entry must survive an epoch claim"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(
            done[0].turn_id, reserved,
            "the epoch claim finishes only the turn it registered"
        );
        assert_eq!(done[0].status.as_deref(), Some("send_error"));

        // 未绑定的条目留给它自己的收口路径。
        finish_turn_by_id(sid, &unbound, "Completed", None);
        assert!(!has_active_turn(sid));

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// round-4 m-22/F1：令牌缺位的事件终态(自主轮次)只允许摘完全未绑定的
    /// 队尾。此前身份缺位臂无条件弹队尾——自启动轮的 TurnComplete 会把
    /// 用户轮的绑定登记当成自己的终态收掉：用户轮丢 assistant_done/usage，
    /// 渲染成 interrupted。绑定过的队尾属于别的轮次，必须留给其自身收口。
    #[test]
    fn event_terminal_without_token_spares_bound_tails() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-event-unbound-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-event-unbound-tail";
        let user_turn = start_turn(sid);
        assert!(bind_turn_epoch(sid, &user_turn, 42));

        // 自主轮终态(令牌 None)：用户轮的绑定登记必须幸存,也不得产生终态行。
        finish_turn_by_event(sid, None, "Completed", None, None);
        assert!(
            has_active_turn(sid),
            "a token-less event terminal must not consume a bound tail"
        );
        assert!(
            read_timeline(sid)
                .unwrap()
                .iter()
                .all(|event| event.event != "assistant_done"),
            "no terminal may be appended for another turn's registration"
        );

        // 对照:自主轮自己的登记(完全未绑定)仍被令牌缺位的终态照常收走。
        let autonomous = start_turn(sid);
        let _ = &autonomous;
        finish_turn_by_event(sid, None, "Completed", None, None);
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1, "only the autonomous turn gets a terminal");
        assert_eq!(
            done[0].turn_id, autonomous,
            "the unbound tail is claimed by the token-less terminal"
        );
        assert!(
            has_active_turn(sid),
            "the bound user-turn registration must still be in flight"
        );

        // 用户轮仍由自己的 epoch 收口(时序换位也不受影响)。
        finish_turn_by_epoch(sid, 42, "Completed", None);
        assert!(!has_active_turn(sid));

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 明确身份(epoch / 提交令牌)未命中时**不摘任何条目**——包括完全未绑定
    /// 的队尾(round-4 m-22/F1 的契约修订)。
    ///
    /// 定时通道的条目从不绑 epoch(`start_turn` 到 `send_scheduled_message`
    /// 绑令牌之间隔着 engine spawn);同会话的交互轮在登记前被取消时,此前
    /// 「未命中即摘未绑定队尾」会把定时轮的条目摘走写成 `send_error`,其真实
    /// `TurnComplete` 终态与 usage 被静默丢弃。未命中的登记留给自己的收口
    /// 路径(引擎终态按提交令牌、发送失败按 id、取消认领按 epoch)。
    #[test]
    fn epoch_claim_miss_claims_nothing_and_spares_the_unbound_tail() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-epoch-fallback-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-epoch-fallback";
        let newer = start_turn(sid);
        // 队尾登记携带着自己的 epoch:异轮认领不得碰它。
        assert!(bind_turn_epoch(sid, &newer, 2));
        finish_turn_by_epoch(sid, 9, "send_error", None);
        assert!(
            has_active_turn(sid),
            "an explicit-identity miss must not claim an identified tail entry"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert!(
            done.is_empty(),
            "the foreign epoch writes no terminal anywhere"
        );
        // 条目保留后,发送方自身的按 id 收口仍然完整。
        finish_turn_by_id(sid, &newer, "send_error", None);
        assert!(!has_active_turn(sid));
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].turn_id, newer);

        // 未绑定的队尾同样不得被异轮认领摘走:它可能是从不绑 epoch 的定时轮
        // 登记,摘走就是把别人的条目记成 send_error。
        let unbound = start_turn(sid);
        assert!(bind_turn_submission_id(sid, &unbound, "sub-scheduled"));
        finish_turn_by_epoch(sid, 9, "send_error", None);
        assert!(
            has_active_turn(sid),
            "an identity miss must not claim an unbound tail entry either"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1, "no terminal may land on a foreign entry");
        // 它自己的令牌仍能精确收口,真实终态与 usage 不再被静默丢弃。
        finish_turn_by_event(
            sid,
            Some("sub-scheduled"),
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 5,
                ..Default::default()
            }),
        );
        assert!(!has_active_turn(sid));
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 2);
        assert_eq!(done[1].turn_id, unbound);
        assert_eq!(done[1].status.as_deref(), Some("Completed"));

        // 判别形状(round-6):显式身份未命中 + **完全未绑定**的队尾(无提交
        // 令牌、无 epoch)。旧契约的「未命中即摘 queue.len()-1 队尾」回退臂
        // 恰好只在这种形状下认领——上面两段在旧代码下也全绿(已识别队尾旧
        // 代码本就放过),这一段才钉住真正的行为变更:未命中的 epoch 认领必须
        // 连完全未绑定的队尾一起放过,把收口留给真实终态路径。
        let bare = start_turn(sid);
        finish_turn_by_epoch(sid, 9, "send_error", None);
        assert!(
            has_active_turn(sid),
            "an epoch miss must not claim a fully unbound tail entry (the pre-registration bind fallback did)"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 2, "the miss writes no terminal anywhere");
        // 裸条目自己的按 id 收口仍然完整。
        finish_turn_by_id(sid, &bare, "send_error", None);
        assert!(!has_active_turn(sid));
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 3);
        assert_eq!(done[2].turn_id, bare);

        // 判别形状补充(round-7):**仅绑定提交令牌**的队尾对无令牌的事件终
        // 态同样免疫。守卫臂是 `epoch.is_some() || submission_id.is_some()`
        // ——只丢掉 submission 半边仍能让上面所有段保持绿色(经验突变证
        // 实),只有这个形状钉住它:无令牌的 finish_turn_by_event 不得摘走
        // 已绑定提交令牌的队尾。
        let sub_only = start_turn(sid);
        assert!(bind_turn_submission_id(sid, &sub_only, "sub-only-bound"));
        finish_turn_by_event(sid, None, "Failed", None, None);
        assert!(
            has_active_turn(sid),
            "a token-less event terminal must not claim a submission-bound tail entry"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 3, "no terminal may land on the bound tail");
        // 它自己的令牌精确收口。
        finish_turn_by_event(
            sid,
            Some("sub-only-bound"),
            "Completed",
            None,
            Some(TurnUsage {
                input_tokens: 7,
                ..Default::default()
            }),
        );
        assert!(!has_active_turn(sid));
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 4);
        assert_eq!(done[3].turn_id, sub_only);
        assert_eq!(done[3].status.as_deref(), Some("Completed"));

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 明确身份未命中时,携带身份绑定的队尾登记保留(behavior id 概念已随
    /// 闭源遥测剥离,提交令牌/epoch 的同型守卫由 epoch_claim_miss 与
    /// token 认领用例覆盖)。
    #[test]
    fn turn_started_binding_travels_by_submission_token_only() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-submission-bind-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-submission-bind";
        let waiting = start_turn(sid);
        assert!(bind_turn_epoch(sid, &waiting, 1));
        // 按预约 epoch 绑定令牌后,引擎回声的同一令牌精确命中这条登记。
        assert!(bind_turn_submission_for_epoch(sid, 1, "sub-target"));
        finish_turn_by_event(sid, Some("sub-target"), "Completed", None, None);
        assert!(!has_active_turn(sid), "the token-bound entry is claimed");
        let done: Vec<_> = read_timeline(sid)
            .unwrap()
            .into_iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].turn_id, waiting);

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 引擎终态按提交令牌精确收口:只摘自己那一条;认领点之前「等 gate
    /// 的合法新登记」(未绑定)绝不误伤——那正是 2026-11-26 review 指控 3
    /// 要保住的轮次。
    #[test]
    fn token_claim_claims_only_its_own_entry_and_spares_waiting_registrations() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-token-claim-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-token-claim";
        let waiting = start_turn(sid);
        let bound = start_turn(sid);
        assert!(bind_turn_epoch(sid, &bound, 2));
        assert!(bind_turn_submission_for_epoch(sid, 2, "sub-bound"));

        finish_turn_by_event(sid, Some("sub-bound"), "Completed", None, None);
        assert!(
            has_active_turn(sid),
            "the waiting registration must survive"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1, "only the claimed entry is finished");
        assert_eq!(done[0].turn_id, bound);
        assert_eq!(done[0].status.as_deref(), Some("Completed"));
        assert_eq!(
            in_flight_turns(sid),
            vec![InFlightTurn {
                turn_id: waiting,
                message_index: None,
                anchor_pending_replacement: false,
            }],
            "the waiting registration keeps its queue slot untouched"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 反向钉:认领点之前的「已绑定」条目不是幽灵,绝不被扫——引擎终态
    /// 必然到达,扫掉会把活轮次变成无终态孤儿。
    #[test]
    fn tail_claim_spares_bound_entries_before_the_claim_point() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-tail-spare-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-tail-spare";
        let bound = start_turn(sid);
        assert!(bind_turn_submission_id(sid, &bound, "sub-spare"));
        let newer = start_turn(sid);

        finish_turn(sid, "Completed", None);
        assert!(
            has_active_turn(sid),
            "the bound entry must survive the tail claim"
        );
        let timeline = read_timeline(sid).unwrap();
        let done: Vec<_> = timeline
            .iter()
            .filter(|e| e.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(
            done[0].turn_id, newer,
            "the tail claim finishes only the newest"
        );

        finish_turn_by_event(sid, Some("sub-spare"), "Completed", None, None);
        assert!(!has_active_turn(sid));
        let _ = (bound, newer);
        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 待替换标志:登记侧置位 → live 行带出 → 只在引擎 TurnStarted 已到
    /// (admitted)时才被提交发布清除——上一轮收尾保存不得过早清掉新鲜标志。
    #[test]
    fn pending_replacement_flag_travels_and_clears_only_admitted() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-pending-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-pending";
        let turn = start_turn(sid);
        assert!(bind_turn_message_index(sid, &turn, 4));
        assert!(mark_anchor_pending_replacement(sid, &turn));
        assert!(bind_turn_submission_id(sid, &turn, "sub-edit"));

        let in_flight = in_flight_turns(sid);
        assert_eq!(
            in_flight,
            vec![InFlightTurn {
                turn_id: turn.clone(),
                message_index: Some(4),
                anchor_pending_replacement: true,
            }]
        );
        let mut events = read_timeline(sid).unwrap();
        mark_live_open_turn(&mut events, &in_flight, &PreferredLiveTurn::Unrequested);
        assert!(events[0].live);
        assert!(
            events[0].anchor_pending_replacement,
            "the flag travels on the live row"
        );

        // TurnStarted 未到(admitted 前):上一轮收尾保存的提交不清除。
        clear_admitted_anchor_pending_replacement(sid, Some("sub-edit"));
        assert!(
            in_flight_turns(sid)[0].anchor_pending_replacement,
            "an unbound registration must survive unrelated commits"
        );

        // 引擎 TurnStarted 到达后(admitted):本轮自己的提交清除。
        record_engine_turn_started_at(sid, Some("sub-edit"), 1_700_000_000_000);
        clear_admitted_anchor_pending_replacement(sid, Some("sub-edit"));
        assert!(
            !in_flight_turns(sid)[0].anchor_pending_replacement,
            "the admitted turn's own commit clears the flag"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 一次发布带完整待替换状态(2026-11-27 review 指控 5):编辑重发走
    /// `start_turn_with_pending_replacement`,注册条目在 user_start 行落盘前
    /// 就带标志——读到行就一定读到标志,不存在「先登记后补标志」的读取窗口;
    /// 追加发送的普通登记不带标志。
    #[test]
    fn registration_publishes_pending_replacement_atomically() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-atomic-flag-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-atomic-flag";
        let edit_turn = start_turn_with_pending_replacement(sid, true);
        assert!(
            in_flight_turns(sid)
                .iter()
                .find(|turn| turn.turn_id == edit_turn)
                .is_some_and(|turn| turn.anchor_pending_replacement),
            "the registry entry carries the flag the moment the row is readable"
        );
        let mut events = read_timeline(sid).unwrap();
        mark_live_open_turn(
            &mut events,
            &in_flight_turns(sid),
            &PreferredLiveTurn::Unrequested,
        );
        assert!(
            events
                .last()
                .is_some_and(|event| event.anchor_pending_replacement),
            "the read face sees the flag on the freshly published row"
        );

        let append_turn = start_turn(sid);
        assert!(
            !in_flight_turns(sid)
                .iter()
                .find(|turn| turn.turn_id == append_turn)
                .is_some_and(|turn| turn.anchor_pending_replacement),
            "append sends register without the flag"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 替换未确认保存时,待替换标志随终态落盘(2026-11-27 review 指控 5):
    /// 重载后的失败终态仍带标志与锚点,前端按不可配对处理,旧问答的成功
    /// 状态不被覆盖;标志已在收口前被 admitted 提交清除的成功路径,终态行
    /// 不带该键,重载后恢复锚点配对。
    #[test]
    fn terminal_persists_pending_replacement_when_replacement_never_confirmed() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-terminal-flag-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-terminal-flag";
        // 被拒的编辑:标志直到收口都没被清除(没有 admitted 提交)。
        let rejected = start_turn_with_pending_replacement(sid, true);
        assert!(bind_turn_message_index(sid, &rejected, 4));
        finish_turn_by_id(sid, &rejected, "Failed", Some("rejected"));
        let done: Vec<_> = read_timeline(sid)
            .unwrap()
            .into_iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].message_index, Some(4), "the anchor persists");
        assert!(
            done[0].anchor_pending_replacement,
            "an unconfirmed replacement keeps the flag on the closed row"
        );
        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 迟登记遮蔽(2026-11-27 review 指控 6):普通取消后再次发送,作废旧
    /// 请求迟于新轮登记——有效预约 epoch 命中的条目优先标记,迟登记的
    /// 无预约条目不再按「最后一条开行」遮住仍在飞的轮。
    #[test]
    fn preferred_live_turn_selects_the_valid_reservation_over_a_late_registration() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-late-void-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-late-void";
        // 新轮(有效预约 epoch 7)先登记;作废旧请求迟于它登记(epoch 3)。
        let working = start_turn(sid);
        assert!(bind_turn_epoch(sid, &working, 7));
        let voided = start_turn(sid);
        assert!(bind_turn_epoch(sid, &voided, 3));

        let preferred = preferred_live_turn(sid, Some(7));
        assert_eq!(
            preferred,
            PreferredLiveTurn::Resolved(working.clone()),
            "the current reservation resolves to the working turn"
        );
        assert_eq!(
            preferred_live_turn(sid, None),
            PreferredLiveTurn::Unrequested,
            "no reservation means the legacy rule keeps applying"
        );

        let mut events = read_timeline(sid).unwrap();
        mark_live_open_turn(&mut events, &in_flight_turns(sid), &preferred);
        let flagged: Vec<&str> = events
            .iter()
            .filter(|event| event.live)
            .map(|event| event.turn_id.as_str())
            .collect();
        assert_eq!(
            flagged,
            vec![working.as_str()],
            "the working turn keeps the live flag; the late void entry does not shadow it"
        );

        // 生产可达的未命中:会话有有效预约,但注册表里没有携带该 epoch 的条目
        // (发送方登记与 bind_turn_epoch 之间的微窗口,或该轮已被收口)。读取面
        // 不标任何行——不得回落「最后一条开行」把作废的迟到登记标成 live。
        let unresolved = preferred_live_turn(sid, Some(99));
        assert_eq!(unresolved, PreferredLiveTurn::Unresolved);
        let mut events = read_timeline(sid).unwrap();
        mark_live_open_turn(&mut events, &in_flight_turns(sid), &unresolved);
        assert!(
            events.iter().all(|event| !event.live),
            "an unresolved reservation must not fall back to the last open row"
        );

        // 无有效预约(自主轮次等):回落「最后一条开行」既有规则。
        let mut events = read_timeline(sid).unwrap();
        mark_live_open_turn(
            &mut events,
            &in_flight_turns(sid),
            &PreferredLiveTurn::Unrequested,
        );
        assert!(
            events.last().is_some_and(|event| event.live),
            "without a preferred epoch the legacy last-open-row rule applies"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// round-11 审：全无 epoch 条目的队列（计划执行的轮次以 `start_turn`
    /// 无 epoch 形态注册，提交后读取面携带提交时划定的预约 epoch）回落
    /// `Unrequested`——原样不标会让「计划执行」分支在生产永不可达，运行中
    /// 的自动化在重载后渲染成已中断。队列一旦存在任何 epoch 条目，未命中
    /// 仍必须 Unresolved（遮蔽防御不变）。
    #[test]
    fn scheduled_epochless_queue_falls_back_but_bound_miss_stays_unresolved() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-sched-fallback-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        // 混合队列：计划轮（无 epoch）+ 携带 epoch 的条目。未命中仍是
        // Unresolved——遮蔽防御以「存在 epoch 条目」为前提，不受影响。
        let sid_mixed = "session-sched-mixed";
        let _scheduled = start_turn(sid_mixed);
        let bound = start_turn(sid_mixed);
        assert!(bind_turn_epoch(sid_mixed, &bound, 3));
        assert_eq!(
            preferred_live_turn(sid_mixed, Some(99)),
            PreferredLiveTurn::Unresolved,
            "a miss with bound entries present must stay unresolved"
        );

        // 纯计划队列：全部条目无 epoch → 回落 Unrequested，末条开行（就是
        // 运行中的计划轮）拿到 live 标记。
        let sid_sched = "session-sched-pure";
        let scheduled = start_turn(sid_sched);
        assert_eq!(
            preferred_live_turn(sid_sched, Some(7)),
            PreferredLiveTurn::Unrequested,
            "an epochless queue must fall back to the legacy rule"
        );
        let mut events = read_timeline(sid_sched).unwrap();
        mark_live_open_turn(
            &mut events,
            &in_flight_turns(sid_sched),
            &PreferredLiveTurn::Unrequested,
        );
        let flagged: Vec<&str> = events
            .iter()
            .filter(|event| event.live)
            .map(|event| event.turn_id.as_str())
            .collect();
        assert_eq!(
            flagged,
            vec![scheduled.as_str()],
            "the running scheduled turn must receive the live flag on reload"
        );

        clear_session(sid_mixed);
        clear_session(sid_sched);
        let _ = std::fs::remove_dir_all(tmp);
    }
    /// 原样回传提交令牌,弃用令牌退回按队尾选择会把拒绝记到别的登记上;
    /// 按令牌命中 submit 时绑定的条目,另一条登记不受影响。令牌未命中时
    /// 携带身份的队尾保留给其自身收口路径(既有守卫不变)。
    #[test]
    fn not_started_rejection_claims_by_submission_token() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-sub-claim-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-sub-claim";
        let rejected = start_turn(sid);
        assert!(bind_turn_submission_id(sid, &rejected, "sub-rejected"));
        let newer = start_turn(sid);
        assert!(bind_turn_submission_id(sid, &newer, "sub-newer"));

        finish_turn_by_event(
            sid,
            Some("sub-rejected"),
            "Failed",
            Some("engine preflight"),
            None,
        );
        let done: Vec<_> = read_timeline(sid)
            .unwrap()
            .into_iter()
            .filter(|event| event.event == "assistant_done")
            .collect();
        assert_eq!(done.len(), 1, "exactly the token-matched entry is claimed");
        assert_eq!(
            done[0].turn_id, rejected,
            "the rejection lands on its own registration"
        );
        assert!(
            has_active_turn(sid),
            "the newer registration stays in flight"
        );

        // 令牌未命中:携带提交绑定的队尾不得被兜底收走。
        finish_turn_by_event(sid, Some("sub-unknown"), "Failed", None, None);
        assert!(
            !read_timeline(sid)
                .unwrap()
                .iter()
                .any(|event| event.event == "assistant_done" && event.turn_id == newer),
            "an unknown token must not claim the newer bound registration"
        );
        // 它自己的令牌仍能精确收口。
        finish_turn_by_event(sid, Some("sub-newer"), "Completed", None, None);
        assert!(!has_active_turn(sid));

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 绑定锚点随 assistant_done 持久化(指控 1):已收口记录重载后仍带锚点,
    /// user_start 行不持久化(传输层标记只在 live 行)。
    #[test]
    fn done_rows_persist_the_bound_anchor() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-done-anchor-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-done-anchor";
        let turn = start_turn(sid);
        assert!(bind_turn_message_index(sid, &turn, 4));
        finish_turn_by_id(sid, &turn, "Completed", None);

        let timeline = read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2);
        assert_eq!(
            timeline[0].message_index, None,
            "user_start rows stay unanchored"
        );
        assert_eq!(
            timeline[1].message_index,
            Some(4),
            "the done row persists the bound anchor"
        );

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// P2-6 regression: A's `TurnStarted` stamp (or an untagged self-started
    /// `TurnStarted`) arriving while edit B sits at the queue tail must not
    /// stamp B's entry, and a commit for A must not clear B's pending-replacement
    /// flag. When B then fails before its own replacement commits, the cold
    /// reload must keep B's `anchor_pending_replacement` so it never pairs
    /// against the old Q&A anchor.
    #[test]
    fn cross_turn_stamp_and_commit_preserve_failed_edit_replacement_flag() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-cross-turn-anchor-{}-{}",
            std::process::id(),
            TURN_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-cross-turn-anchor";
        let turn_a = start_turn_registered(sid, Some(101), false);
        assert!(bind_turn_message_index(sid, &turn_a, 2));
        assert!(bind_turn_submission_for_epoch(sid, 101, "sub-a"));

        let turn_b = start_turn_registered(sid, Some(102), true);
        assert!(bind_turn_message_index(sid, &turn_b, 4));
        assert!(bind_turn_submission_for_epoch(sid, 102, "sub-b"));
        assert!(
            in_flight_turns(sid)
                .iter()
                .find(|t| t.turn_id == turn_b)
                .is_some_and(|t| t.anchor_pending_replacement)
        );

        // A's TurnStarted and an untagged self-started TurnStarted both arrive
        // while B is the newest queued entry; B's own TurnStarted has not arrived.
        record_engine_turn_started_at(sid, Some("sub-a"), 1_700_000_000_100);
        record_engine_turn_started_at(sid, None, 1_700_000_000_200);
        {
            let map = active_turns().lock().unwrap();
            let queue = &map[sid];
            let a = queue.iter().find(|t| t.turn_id == turn_a).unwrap();
            let b = queue.iter().find(|t| t.turn_id == turn_b).unwrap();
            assert_eq!(a.engine_turn_started_timestamp, Some(1_700_000_000_100));
            assert_eq!(
                b.engine_turn_started_timestamp, None,
                "neither another submission's TurnStarted nor an untagged TurnStarted may stamp B"
            );
        }

        // A's transcript commit publishes while B is still unadmitted/pending.
        clear_admitted_anchor_pending_replacement(sid, Some("sub-a"));
        assert!(
            in_flight_turns(sid)
                .iter()
                .find(|t| t.turn_id == turn_b)
                .is_some_and(|t| t.anchor_pending_replacement),
            "A's commit must not clear B's pending-replacement flag"
        );

        // Even once B's own TurnStarted arrives, a commit belonging to A or an
        // untagged commit still must not clear B's bound flag.
        record_engine_turn_started_at(sid, Some("sub-b"), 1_700_000_000_300);
        clear_admitted_anchor_pending_replacement(sid, Some("sub-a"));
        clear_admitted_anchor_pending_replacement(sid, None);
        assert!(
            in_flight_turns(sid)
                .iter()
                .find(|t| t.turn_id == turn_b)
                .is_some_and(|t| t.anchor_pending_replacement)
        );

        // B fails before its replacement content ever commits.
        finish_turn_by_event(sid, Some("sub-a"), "Completed", None, None);
        finish_turn_by_event(
            sid,
            Some("sub-b"),
            "Failed",
            Some("provider failed before snapshot save"),
            None,
        );
        assert!(!has_active_turn(sid));

        let reloaded = read_timeline(sid).unwrap();
        let done_a = reloaded
            .iter()
            .find(|e| e.event == "assistant_done" && e.turn_id == turn_a)
            .expect("A assistant_done");
        assert!(!done_a.anchor_pending_replacement);
        let done_b = reloaded
            .iter()
            .find(|e| e.event == "assistant_done" && e.turn_id == turn_b)
            .expect("B assistant_done");
        assert_eq!(done_b.message_index, Some(4));
        assert!(
            done_b.anchor_pending_replacement,
            "failed B reload must keep anchor_pending_replacement so old Q&A is not paired"
        );

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// Metric-only `record_first_output` / `record_engine_turn_started_at`
    /// stamps follow `submission_id`, never a neighboring tail, and an explicit
    /// token miss stamps nothing.
    #[test]
    fn metric_stamps_follow_submission_id_and_miss_spares_tail() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-metric-sub-stamp-{}-{}",
            std::process::id(),
            TURN_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-metric-sub-stamp";
        let turn_a = start_turn_registered(sid, Some(201), false);
        assert!(bind_turn_submission_id(sid, &turn_a, "sub-m-a"));
        let turn_b = start_turn_registered(sid, Some(202), false);
        assert!(bind_turn_submission_id(sid, &turn_b, "sub-m-b"));

        record_engine_turn_started_at(sid, Some("sub-m-a"), 1_700_000_000_555);
        record_first_output(sid, Some("sub-m-a"));
        {
            let map = active_turns().lock().unwrap();
            let queue = &map[sid];
            let a = queue.iter().find(|t| t.turn_id == turn_a).unwrap();
            let b = queue.iter().find(|t| t.turn_id == turn_b).unwrap();
            assert_eq!(a.engine_turn_started_timestamp, Some(1_700_000_000_555));
            assert!(a.first_output_timestamp.is_some());
            assert_eq!(b.engine_turn_started_timestamp, None);
            assert_eq!(b.first_output_timestamp, None);
        }

        // Explicit token that is not in the queue: never fall back to B at tail.
        record_engine_turn_started_at(sid, Some("sub-m-missing"), 1_700_000_000_777);
        record_first_output(sid, Some("sub-m-missing"));
        {
            let map = active_turns().lock().unwrap();
            let queue = &map[sid];
            let b = queue.iter().find(|t| t.turn_id == turn_b).unwrap();
            assert_eq!(b.engine_turn_started_timestamp, None);
            assert_eq!(b.first_output_timestamp, None);
        }

        finish_turn_by_event(sid, Some("sub-m-b"), "Completed", None, None);
        finish_turn_by_event(sid, Some("sub-m-a"), "Completed", None, None);
        assert!(!has_active_turn(sid));
        let _ = std::fs::remove_dir_all(tmp);
    }

    /// P2-6 end-to-end pairing pin: with only `A`'s `TurnStarted` and `A`'s
    /// transcript commit arriving while edit B sits at the tail, B's failed
    /// close must still persist `anchor_pending_replacement` on reload.
    #[test]
    fn failed_edit_b_reload_pairing_survives_unrelated_turn_started_and_commit() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-failed-b-reload-{}-{}",
            std::process::id(),
            TURN_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-failed-b-reload";
        let turn_a = start_turn_registered(sid, Some(301), false);
        assert!(bind_turn_message_index(sid, &turn_a, 2));
        assert!(bind_turn_submission_for_epoch(sid, 301, "sub-a"));

        let turn_b = start_turn_registered(sid, Some(302), true);
        assert!(bind_turn_message_index(sid, &turn_b, 4));
        assert!(bind_turn_submission_for_epoch(sid, 302, "sub-b"));

        record_engine_turn_started_at(sid, Some("sub-a"), 1_700_000_000_400);
        clear_admitted_anchor_pending_replacement(sid, Some("sub-a"));

        finish_turn_by_event(sid, Some("sub-a"), "Completed", None, None);
        finish_turn_by_event(sid, Some("sub-b"), "Failed", Some("model error"), None);

        let reloaded = read_timeline(sid).unwrap();
        let done_b = reloaded
            .iter()
            .find(|e| e.event == "assistant_done" && e.turn_id == turn_b)
            .expect("B assistant_done");
        assert!(
            done_b.anchor_pending_replacement,
            "failed B reload must not pair against the old Q&A at message_index 4"
        );
        assert_eq!(done_b.message_index, Some(4));

        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn live_turn_snapshot_keeps_in_flight_and_preferred_consistent() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _timing_env = TimingEnvCleanup::capture();
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-timing-live-snapshot-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK serializes process environment changes in tests.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let sid = "session-live-turn-snapshot";
        let t1 = start_turn_registered(sid, Some(1), false);
        assert!(bind_turn_message_index(sid, &t1, 4));
        let t2 = start_turn_registered(sid, Some(2), false);
        assert!(bind_turn_message_index(sid, &t2, 6));

        let assert_pair_consistent = |in_flight: &[InFlightTurn], preferred: &PreferredLiveTurn| {
            if let PreferredLiveTurn::Resolved(id) = preferred {
                assert!(
                    in_flight.iter().any(|turn| &turn.turn_id == id),
                    "Resolved({id}) must be present in the same in_flight snapshot"
                );
            }
        };

        let (in_flight, preferred) = live_turn_snapshot(sid, Some(2));
        assert_eq!(preferred, PreferredLiveTurn::Resolved(t2.clone()));
        assert_eq!(
            in_flight
                .iter()
                .map(|t| t.turn_id.as_str())
                .collect::<Vec<_>>(),
            vec![t1.as_str(), t2.as_str()]
        );
        assert_pair_consistent(&in_flight, &preferred);

        finish_turn_by_epoch(sid, 1, "Interrupted", None);
        let (in_flight, preferred) = live_turn_snapshot(sid, Some(2));
        assert_eq!(preferred, PreferredLiveTurn::Resolved(t2.clone()));
        assert_eq!(in_flight.len(), 1);
        assert_eq!(in_flight[0].turn_id, t2);
        assert_eq!(in_flight[0].message_index, Some(6));
        assert_pair_consistent(&in_flight, &preferred);

        let mut events = read_timeline(sid).unwrap();
        mark_live_open_turn(&mut events, &in_flight, &preferred);
        let live_ids: Vec<&str> = events
            .iter()
            .filter(|event| event.live)
            .map(|event| event.turn_id.as_str())
            .collect();
        assert_eq!(live_ids, vec![t2.as_str()]);

        let (in_flight, stale_preferred) = live_turn_snapshot(sid, Some(1));
        assert_eq!(stale_preferred, PreferredLiveTurn::Unresolved);
        assert_eq!(in_flight.len(), 1);
        assert_eq!(in_flight[0].turn_id, t2);
        assert_pair_consistent(&in_flight, &stale_preferred);

        finish_turn_by_epoch(sid, 2, "Completed", None);
        let (closed_in_flight, closed_preferred) = live_turn_snapshot(sid, Some(2));
        assert!(closed_in_flight.is_empty());
        assert_eq!(closed_preferred, PreferredLiveTurn::Unresolved);
        assert_pair_consistent(&closed_in_flight, &closed_preferred);

        let (idle_in_flight, unrequested) = live_turn_snapshot(sid, None);
        assert!(idle_in_flight.is_empty());
        assert_eq!(unrequested, PreferredLiveTurn::Unrequested);

        clear_session(sid);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn live_turn_snapshot_reads_both_views_under_one_lock() {
        let source = include_str!("timing.rs");
        let start = source
            .find("pub fn live_turn_snapshot(")
            .expect("live_turn_snapshot must exist");
        let body = &source[start..];
        let end = body
            .find("\n}\n")
            .expect("live_turn_snapshot must have a closing brace")
            + 3;
        let body = crate::platform::test_support::comment_filtered(&body[..end]);
        assert_eq!(
            body.matches(".lock()").count(),
            1,
            "live_turn_snapshot must acquire ACTIVE_TURNS lock exactly once"
        );
        assert!(
            body.contains("in_flight_turns_in(&map, session_id)")
                && body.contains("preferred_live_turn_in(&map, session_id, preferred_epoch)"),
            "both views must be derived from the same locked map"
        );
        assert!(
            !body.contains("in_flight_turns(") && !body.contains("preferred_live_turn("),
            "live_turn_snapshot must not call the separately locking helpers"
        );
    }
}
