// architecture-guard: allow-target-cfg -- this file carries FIVE cfg(unix)-gated fault-injection regression tests (the purge rewrite-fault and unclassified-refusal regressions, the locked-precheck oversized/corrupt-sidecar refusals, and the recheck-after-lock reread-error propagation); each gates on unix-only PermissionExt/from_mode chmod fault injection (one also on unix-only symlink): those APIs do not exist on Windows and no platform selection leaks into shared code.
//! 代码模式「改动随对话回退」的对话侧：把 transcript 截断到第 N 个用户 turn 末尾。
//!
//! 设计文档 `docs/code-mode-改动随对话回退-设计.md` §4：
//! - 定位口径与 `code_checkpoints::count_user_turns`、底座 `EditLastTurn` 同源，
//!   都读底座 era 列表 [`deepseek_tui::user_turn_prompt_indices`]（该列表的
//!   Editable 分类曾以单消息谓词 [`deepseek_tui::is_user_turn_prompt`] 表述，
//!   现以 era 列表为准）：tool_result 与运行时内部信封同样以
//!   `role = "user"` 落盘，按 role 定位会切在工具往返中间。
//! - 被截段落写入 sidecar `_rewound_turns.json`（纯数据备份，UI 不暴露 redo）。
//! - 本方法是 [`super::transcript::looks_like_truncating_overwrite`] 守卫的显式
//!   放行路径：守卫只拦 `update_messages` 这一通用入口，回退走这里的专用方法、
//!   不经过它，既有守卫对其他调用方的保护不变。
//! - revision：截断后 `transcript_revision` 自然变化，任何持有旧 revision 的
//!   通用写入路径都无法凭旧快照覆盖回退结果（远程控制编辑不得覆盖回退结果），
//!   无需额外处理。

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use deepseek_tui::models::Message;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use super::SessionStore;
use super::transcript::transcript_revision;
use super::validators::validate_session_id;

/// Dedicated mutex for `_rewound_turns.json`: the read-modify-writes of all
/// three parties (truncate/restore/purge) over the whole sidecar map are
/// serialized through it. Historical semantics correction: the delete path
/// now also holds `scheduled_mutation` (the delete-serialization fix in
/// store.rs); this lock is acyclic relative to it and points the same
/// direction, kept as belt-and-braces — it also covers the boot-time
/// `purge_all_scheduled_side_maps` caller that runs without
/// `scheduled_mutation`. Leaf lock: only the cross-process file lock below
/// is taken while it is held.
///
/// Hold discipline (r11 review M5): truncate and restore scope this guard
/// to their map read-modify-write ONLY — never across the transcript
/// persist. The persist runs the retention sweep, and a sweep that deletes
/// sessions reaches `purge_rewound_turns_backups`, which re-enters this
/// same non-reentrant mutex: a function-wide guard would deadlock the
/// sweeper with itself while holding `scheduled_mutation` (the whole
/// process's session writes hang). Purge additionally degrades on
/// in-process contention (`try_lock` + skip), so a skipped holder can
/// never wedge the delete/retention caller either.
static REWIND_BACKUP_LOCK: Mutex<()> = Mutex::new(());

/// Cross-process exclusion for `_rewound_turns.json` (round-41 review M2).
/// `REWIND_BACKUP_LOCK` is process-local, but the product CLI
/// (`pinvou code checkpoints rewind/undo`) is a second writer process on
/// the same whole-map sidecar: two interleaved load→mutate→persist runs
/// each commit their own snapshot and silently drop the peer's record —
/// and that record is the sole retention of the truncated turns
/// (「备份是被截对话唯一的留存，不能裸截」). The flock on the sibling
/// `.json.lock` file serializes the RMW across processes and is
/// kernel-released when a holder dies — the same discipline as the
/// settings transaction lock. Two acquisition disciplines coexist
/// (limits-audit review P2 added the second): inside a sidecar RMW it is
/// taken while `REWIND_BACKUP_LOCK` is already held (leaf lock, unchanged),
/// and as the rewind orchestration's operation-level admission token
/// (`rewind_to_turn`, [`SessionStore::truncate_to_user_turn`], and the undo
/// direction's `undo_last_rewind` /
/// [`SessionStore::restore_rewound_turns`]) it is taken
/// BEFORE any
/// in-process lock and held across precheck → restore → truncate (forward)
/// and precheck → code restore → transcript restore (undo), so a
/// concurrent second rewind is refused at the precheck entry — before any
/// irreversible change — instead of after the workspace restore. Stale
/// checkpoint reconciliation and abandoned-branch invalidation run their
/// checkpoint-index RMW under the per-ledger index lock while the admission
/// guard is held, but defer their slow external git `update-ref`/`gc`
/// cleanup until after the admission guard drops, so a 120 s git subprocess
/// cannot park unrelated rewinds/undos past the admission wait. Only
/// `restore_checkpoint`'s workspace-restore git commands (precheck → landing
/// exclusion) intentionally run under admission, bounded by
/// [`REWIND_ADMISSION_LOCK_WAIT`]. The two orders cannot cycle into an
/// unbounded deadlock: the admission holder's later in-process acquisitions
/// only meet peers whose own flock wait is bounded
/// ([`REWIND_BACKUP_LOCK_WAIT`]) or who degrade on `try_lock` (purge and
/// retention). `pub` (re-exported from `features::sessions`) so the desktop
/// orchestration command and the product CLI — a separate crate, whose
/// rewind/undo entries take the same admission before their first
/// irreversible change — can both acquire the same lock. The RMW cost is pinned by the
/// byte budgets below: at a full 32 MiB map one round trip is a ~32 MiB
/// parse plus a serialize and an atomic write — tens-to-hundreds of
/// milliseconds under both locks, not the millisecond scale of the
/// pre-budget sidecar — so sidecar RMW waiters queue under the bounded
/// [`REWIND_BACKUP_LOCK_WAIT`] rather than sampling a negligible hold.
///
/// The sidecar RMW wait is BOUNDED ([`REWIND_BACKUP_LOCK_WAIT`], the same
/// wedged-peer hazard the purge path already degrades around with
/// [`try_lock_rewound_turns_file`]): sidecar RMW critical sections are short
/// (load → mutate → atomic write), whereas orchestrator admission holders also
/// run workspace restore under admission and therefore use
/// [`lock_rewind_admission`] with [`REWIND_ADMISSION_LOCK_WAIT`].
const REWIND_BACKUP_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Operation-level admission wait budget for full rewind/undo orchestration:
/// workspace restore (git subprocesses) runs under admission by design to keep
/// precheck → landing atomic and exclude concurrent writers on the worktree, so
/// peer waiters must tolerate a slow restore rather than time out at the 10 s
/// sidecar-RMW bound. Deferred `update-ref`/`gc` ref cleanup stays OUTSIDE
/// admission so its 120 s git subprocess budget never inflates this hold.
pub const REWIND_ADMISSION_LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

/// Sidecar RMW flock (10 s bound): short load → mutate → atomic write sections
/// and the self-locking public truncate/restore variants.
pub fn lock_rewound_turns_file() -> Result<std::fs::File> {
    lock_rewound_turns_file_with_wait(REWIND_BACKUP_LOCK_WAIT, false)
}

/// Operation-level rewind admission flock (180 s bound, same `.json.lock`
/// inode): orchestrator `rewind`/`undo` and destructive session deletion take
/// this before any irreversible change and hold it across workspace restore and
/// transcript truncate/restore.
pub fn lock_rewind_admission() -> Result<std::fs::File> {
    lock_rewound_turns_file_with_wait(REWIND_ADMISSION_LOCK_WAIT, true)
}

pub(crate) fn lock_rewound_turns_file_with_wait(
    wait: std::time::Duration,
    admission: bool,
) -> Result<std::fs::File> {
    let path = rewound_turns_path().with_extension("json.lock");
    let open_context = if admission {
        "打开回退准入锁失败"
    } else {
        "打开回退备份锁失败"
    };
    let file = open_lock_file().with_context(|| format!("{open_context}: {}", path.display()))?;
    // Bounded acquire (same shape as prefs::try_lock_settings_file_bounded):
    // normal contention resolves within the 25 ms poll cadence; the deadline
    // surfaces an explicit timeout error instead of hanging callers forever.
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    if admission {
                        bail!(
                            "等待回退准入锁超时（{} 秒）：另一回退/反悔写方可能正在执行工作区恢复或截断，已中止本次操作（请稍后重试）: {}",
                            wait.as_secs(),
                            path.display()
                        );
                    }
                    bail!(
                        "等待回退备份锁超时（{} 秒）：另一写方长期持有（可能已挂起），已中止本次操作: {}",
                        wait.as_secs(),
                        path.display()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(error)) => {
                let lock_context = if admission {
                    "锁定回退准入锁失败"
                } else {
                    "锁定回退备份失败"
                };
                return Err(error).with_context(|| format!("{lock_context}: {}", path.display()));
            }
        }
    }
}

/// Path-compute → create_dir_all → open scaffold shared by the two lock
/// twins above and below (they differ only in bounded-wait vs `try_lock`):
/// the create_dir_all + open half now comes from the shared platform helper
/// [`crate::platform::filesystem::open_lock_file_with_dirs`]. The waiting
/// twin wraps any failure — including the `create_dir_all` step — in its
/// `打开回退备份锁失败` context; the try twin degrades to `None`.
fn open_lock_file() -> std::io::Result<std::fs::File> {
    crate::platform::filesystem::open_lock_file_with_dirs(
        &rewound_turns_path().with_extension("json.lock"),
    )
}

/// Outcome of a non-blocking rewind flock attempt. `Contended` is the
/// expected "another writer (or this process's admission holder) owns the
/// lock" case that best-effort callers may skip; `Error` means the lock path
/// itself is unusable (open/lock failure), which must be reported instead of
/// being silently collapsed into "contended" (that used to permanently disable
/// retention deletions on a broken/unopenable lock path).
pub(crate) enum TryLockRewind {
    Acquired(std::fs::File),
    Contended,
    Error(std::io::Error),
}

/// Tri-state non-blocking attempt on the same `.json.lock` inode.
pub(crate) fn try_lock_rewound_turns_file_tri_state() -> TryLockRewind {
    let file = match open_lock_file() {
        Ok(file) => file,
        Err(error) => return TryLockRewind::Error(error),
    };
    match file.try_lock() {
        Ok(()) => TryLockRewind::Acquired(file),
        Err(std::fs::TryLockError::WouldBlock) => TryLockRewind::Contended,
        Err(std::fs::TryLockError::Error(error)) => TryLockRewind::Error(error),
    }
}

/// Non-blocking twin of [`lock_rewound_turns_file`] for callers that must
/// degrade instead of wait: `None` means the lock is held (or the lock file
/// could not be opened) and the caller skips with a note. Round-42 review:
/// the purge path promised exactly this best-effort semantics but used the
/// blocking acquire — a peer wedged while holding the flock would hang the
/// delete/retention caller forever instead of skipping.
pub(super) fn try_lock_rewound_turns_file() -> Option<std::fs::File> {
    match try_lock_rewound_turns_file_tri_state() {
        TryLockRewind::Acquired(file) => Some(file),
        TryLockRewind::Contended | TryLockRewind::Error(_) => None,
    }
}

/// Non-blocking admission acquisition: `Some(file)` on acquire, `None` on
/// contention or an open/lock error. Production sweepers must use
/// [`try_lock_rewind_admission_tri_state`] so their skip log can tell a held
/// lock from a broken lock path; this collapsing twin stays for the
/// lock-behavior tests that only need the two-way `Option` shape.
#[cfg(test)]
pub(crate) fn try_lock_rewind_admission() -> Option<std::fs::File> {
    match try_lock_rewind_admission_tri_state() {
        TryLockRewind::Acquired(file) => Some(file),
        TryLockRewind::Contended | TryLockRewind::Error(_) => None,
    }
}

/// Tri-state twin of [`try_lock_rewind_admission`], same shape as
/// [`try_lock_rewound_turns_file_tri_state`]: the skip-log of a best-effort
/// sweeper can then distinguish "rewind admission held" (`Contended`) from
/// "rewind admission lock unavailable" (`Error`) instead of collapsing a
/// broken lock path into perpetual-looking contention.
pub(crate) fn try_lock_rewind_admission_tri_state() -> TryLockRewind {
    try_lock_rewound_turns_file_tri_state()
}

/// sidecar 文件名（与 `_session_models.json` 等并列在 sessions 根下）。
const REWOUND_TURNS_FILE: &str = "_rewound_turns.json";
/// 每个会话保留的回退备份条数上限（与 checkpoint LRU 上限一致），超出裁掉最老，
/// 防止反复回退把 sidecar 写到无限大。`pub(super)` 供 tests.rs 的封顶行为测试
/// 直接引用（与 retention 上限的常量驱动测试同一模式），不是对外接口。
pub(super) const MAX_REWIND_BACKUPS_PER_SESSION: usize = 100;

/// 单条回退备份记录的序列化字节上限（r11 review M6）。条数上限不约束单条
/// 大小：`removed_messages` 是被截 transcript 尾部的整体，一条巨型尾巴就能把
/// 单条记录顶到数十 MiB。超限在动任何磁盘状态之前如实拒绝（与「备份写失败
/// 则中止截断」同一失败类，transcript 未落盘）：回退是会话级反悔操作，不是
/// 大批量数据搬运；更大的裁剪请走会话删除/分叉。
pub(crate) const MAX_REWIND_RECORD_BYTES: usize = 8 * 1024 * 1024;

/// `_rewound_turns.json` 全文件字节预算（r11 review M6）。条数上限 × 会话数
/// 仍不约束总量：100 条 × 多 MiB 尾 × 上千会话可以把 sidecar 顶到数百 MiB，
/// 而 retention 清理在存量达到/超过保留上限时每次都会整文件反序列化一遍
/// （purge 路径；未超限的保存会在 purge 入口按空删除集提前返回，不产生
/// 该成本——r12 review 把这句从「每次普通保存」收敛为真实触发条件），
/// 解析成本因此被乘进每条消息保存并在两个锁内串行。全局预算在唯一增长点
/// （truncate 的 RMW）按「最老记录先淘汰」收紧到预算内（刚写入的记录受
/// 保护，备份是被截对话唯一留存），把 sidecar 总量与其每次解析成本都钉死
/// 在常数上。淘汰只发生在 truncate 追加点；restore/purge 只缩小 map。
pub(crate) const MAX_REWIND_TURNS_MAP_BYTES: usize = 32 * 1024 * 1024;

/// Extra headroom over [`MAX_REWIND_TURNS_MAP_BYTES`] for the bounded sidecar
/// read: a map written at the budget still parses (the budget is measured on
/// the pretty JSON form) and may carry a small amount of wrapper/formatting
/// slack from an older writer, so the read cap is deliberately slightly above
/// the budget. Files past this cap are quarantined as unusable rather than
/// rejected forever (see [`load_rewound_turns_map_with`]).
const REWIND_SIDECAR_READ_SLACK_BYTES: usize = 4096;
const REWIND_SIDECAR_READ_CAP: u64 =
    MAX_REWIND_TURNS_MAP_BYTES as u64 + REWIND_SIDECAR_READ_SLACK_BYTES as u64;

/// 底座 compaction 摘要标记。底座现行标记是 `COMPACTION_SUMMARY_MARKER`
/// （首句 "Another language model started to solve this problem"，随摘要检查点
/// 以 `Role::User` 历史消息进入对话历史并单独存于 `compaction_summary_prompt`，
/// 稳定 system 前缀不携带检查点——底座 `core/engine.rs`
/// `commit_compaction_checkpoint` 与 `compaction.rs`
/// `compaction_checkpoint_message`），定义在底座
/// `CodeWhale/crates/tui/src/history_recognition.rs`；
/// 本字面量是底座 v0.9.6 前的旧格式标记（`LEGACY_COMPACTION_SUMMARY_MARKER`），
/// 现仅命中旧格式会话——现行格式的会话回退后不再触发压缩残留提示，只是不提示，
/// 不影响回退正确性，可接受。
const COMPACTION_SUMMARY_MARKER: &str = "Conversation Summary (Auto-Generated)";

/// 持久化的 system_prompt 是否含 compaction 摘要（截断不会触碰 system_prompt，
/// 压缩摘要残留因此随回退一起保留，前端据此提示）。
fn system_prompt_has_compaction_summary(system_prompt: Option<&String>) -> bool {
    system_prompt.is_some_and(|text| text.contains(COMPACTION_SUMMARY_MARKER))
}

/// 一次回退被截段落的备份记录（追加进 `_rewound_turns.json`）。
///
/// The optional fields skip serializing at their defaults (PR #1025 review
/// P2): every legacy entry passes through a read-modify-write PRETTY rewrite
/// on each purge/consume/append of the shared map, and re-adding the default
/// fields to hundreds of surviving legacy records used to grow the file past
/// the bounded read allowance — the next read then quarantined the ENTIRE
/// map, making every unrelated Undo record unreadable. Absent-on-disk
/// deserializes back to the same defaults, so behavior is unchanged; a
/// recorded zero prefix stays distinguishable from missing legacy evidence
/// through its non-empty `truncatedRevision` (see
/// `should_reconcile_stale_turn`). `originalRevision` is deliberately NOT
/// skipped: older readers without the serde default fail the whole map on a
/// missing field (round-7 review P2).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RewoundTurnsRecord {
    /// 截断时间（RFC3339）。
    pub rewound_at: String,
    /// 截断前 transcript 的 revision（恢复线索 + 调试锚点）。业务逻辑虽不再读取，
    /// 但旧版 reader（无 serde default）要求该字段：缺失会让整个 sidecar map 反序列化
    /// 失败并被整体隔离（round-7 review P2——同一 `~/.pinvou3` 下新版 app + 旧版 CLI
    /// 并存即触发），因此必须继续随记录落盘，旧值经 read-modify-write 原样保留。
    pub original_revision: String,
    /// 截断后保留的用户 turn 数（即「回退到第 N 轮」的 N）。
    pub kept_turns: u32,
    /// 本次回退在代码侧强制的 PreRestore checkpoint id（undo 的代码恢复目标，
    /// 精确绑定到本次回退——不能用「最新 PreRestore」兜底：其它回退/反悔产生的
    /// 回滚点会被误配，把代码恢复到与本次回退无关的状态）。降级（仅回退对话、
    /// 代码未动）为 None，undo 时只恢复对话。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_restore_checkpoint_id: Option<String>,
    /// 截断后 transcript 的 revision。undo 复核条件：当前 revision 必须精确等于
    /// 它——turn 数相等只是弱代理（回退后编辑第 N 轮的 assistant 回复不改 turn
    /// 数），revision 精确匹配才能保证被截段落接续的尾部未被改动。旧记录无此
    /// 字段（空串），跳过本校验、退回 turn 数弱代理。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub truncated_revision: String,
    /// Number of kept prefix messages at truncation time (`messages[..cut]`).
    /// Durable stale-reconcile prefix evidence: unlike `truncated_revision`,
    /// which is invalidated by any post-truncation edit or new turn, the kept
    /// prefix length survives suffix growth so reconciliation can still verify
    /// `current_messages[..kept_message_count]` against `truncated_revision`.
    /// Legacy records lack this field and deserialize as `0`; a RECORDED zero
    /// (truncation to an empty prefix) carries its non-empty
    /// `truncated_revision` instead, which is what distinguishes it from
    /// missing legacy evidence in the stale reconciler.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub kept_message_count: usize,
    /// 被截掉的消息：第 N+1 个用户 turn prompt 起，含其后的 assistant/tool_result。
    pub removed_messages: Vec<Message>,
}

/// `skip_serializing_if` predicate for the default-zero legacy field.
fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

/// `truncate_to_user_turn` 的结果摘要，供编排命令回填返回值。
#[derive(Debug, Clone)]
pub struct TruncateToTurnOutcome {
    /// 被截掉的用户 turn 数（= 截断前 turn 数 - N）。
    pub rewound_turns: u32,
    /// 持久化的 system_prompt 是否含 compaction 摘要残留（截断不触碰
    /// system_prompt；前端据此提示「回退到的位置之前发生过上下文压缩」）。
    pub had_compaction: bool,
}

fn rewound_turns_path() -> PathBuf {
    crate::platform::paths::sessions_root().join(REWOUND_TURNS_FILE)
}

/// Who is responsible for the cross-process flock when a corrupt sidecar
/// needs quarantining. Round-42 review: the unlocked READ paths
/// (`latest_rewound_turns_record`/`rewound_turns_records`) used to rename
/// without the lock, so a rename racing a lock-holding writer could move
/// the writer's freshly rebuilt map (the reader had parsed stale corrupt
/// bytes) into `corrupt-*` — hiding the newest undo records and resetting
/// the next RMW to empty.
#[derive(Clone, Copy)]
enum RewindLoadMode {
    /// The caller already holds `lock_rewound_turns_file()` (truncate /
    /// restore / purge): the rename cannot race a peer, quarantine directly.
    CallerHoldsLock,
    /// Unlocked read path: take the lock only for the quarantine, and
    /// re-read under it first — a writer that rebuilt the file since our
    /// read wins, and the reader returns the FRESH map instead of
    /// quarantining the peer's good bytes. A held lock means a writer is
    /// mid-RMW: leave the file alone entirely (the writer owns its fate).
    TryLockAndRecheck,
}

fn load_rewound_turns_map() -> Result<HashMap<String, Vec<RewoundTurnsRecord>>> {
    load_rewound_turns_map_with(RewindLoadMode::CallerHoldsLock)
}

/// The unlocked-read variant: see [`RewindLoadMode::TryLockAndRecheck`].
fn load_rewound_turns_map_for_read() -> Result<HashMap<String, Vec<RewoundTurnsRecord>>> {
    load_rewound_turns_map_with(RewindLoadMode::TryLockAndRecheck)
}

/// Result of one bounded sidecar read. `Oversized` is a distinct state from
/// an I/O refusal: it is routed through quarantine/repair like corruption so
/// an over-cap file can never globally lock out rewind/undo.
enum RewoundSidecarRead {
    Missing,
    Bytes(Vec<u8>),
    Oversized,
}

fn read_rewound_sidecar_bytes(path: &std::path::Path) -> Result<RewoundSidecarRead> {
    // Hardened private-data reader: O_NOFOLLOW (no symlink target is ever
    // followed), O_NONBLOCK (a planted FIFO cannot block the open), and the
    // post-open regular-file gate. The cap bounds the allocation before serde
    // parses anything.
    match crate::platform::filesystem::read_private_data_file_bytes_within(
        path,
        REWIND_SIDECAR_READ_CAP,
    ) {
        Ok(bytes) => Ok(RewoundSidecarRead::Bytes(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(RewoundSidecarRead::Missing),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            // InvalidData is returned both for an over-cap regular file and
            // for a non-regular path refused by the hardening gate. Only a
            // regular file at the path is an oversize sidecar eligible for
            // quarantine/repair; a FIFO/symlink/directory refusal stays a hard
            // error so the hardening is never weakened into a quarantine
            // rename of a hostile entry.
            match std::fs::symlink_metadata(path) {
                Ok(metadata) if metadata.file_type().is_file() => Ok(RewoundSidecarRead::Oversized),
                Ok(_) => Err(anyhow::Error::new(error)
                    .context(format!("读取回退备份失败: {}", path.display()))),
                Err(stat_error) if stat_error.kind() == ErrorKind::NotFound => {
                    Ok(RewoundSidecarRead::Missing)
                }
                Err(_) => Err(anyhow::Error::new(error)
                    .context(format!("读取回退备份失败: {}", path.display()))),
            }
        }
        Err(error) => Err(error).with_context(|| format!("读取回退备份失败: {}", path.display())),
    }
}

fn load_rewound_turns_map_with(
    mode: RewindLoadMode,
) -> Result<HashMap<String, Vec<RewoundTurnsRecord>>> {
    let path = rewound_turns_path();
    match read_rewound_sidecar_bytes(&path)? {
        RewoundSidecarRead::Missing => Ok(HashMap::new()),
        RewoundSidecarRead::Bytes(bytes) => match serde_json::from_slice(&bytes) {
            Ok(map) => Ok(map),
            Err(parse_error) => {
                // A corrupt sidecar must not globally lock out rewind/undo:
                // quarantine it by rename (preserving the scene for manual
                // recovery) and continue with an empty map — the cost is that
                // existing backup records for that session are no longer
                // visible (the undo entry disappears), which is preferable to
                // failing the whole feature.
                match mode {
                    RewindLoadMode::CallerHoldsLock => quarantine_and_continue(&path, parse_error),
                    RewindLoadMode::TryLockAndRecheck => match try_lock_rewound_turns_file() {
                        Some(_lock) => recheck_after_lock(&path, Some(parse_error)),
                        None => {
                            // Round-48 review: `try_lock_rewound_turns_file`
                            // answers None both for "a writer holds the lock"
                            // and for "the lock file itself cannot be opened
                            // here" (read-only sessions dir) — say so instead
                            // of asserting a writer exists. Either way the
                            // degrade is the same: leave the file alone,
                            // answer empty for this read.
                            eprintln!(
                                "[sessions] 回退备份损坏，但跨进程锁不可用（写方持有或本进程无法打开锁文件）——不动文件，按空继续（写方负责隔离或重建）: {parse_error:#}"
                            );
                            Ok(HashMap::new())
                        }
                    },
                }
            }
        },
        RewoundSidecarRead::Oversized => match mode {
            RewindLoadMode::CallerHoldsLock => quarantine_oversized_and_continue(&path),
            RewindLoadMode::TryLockAndRecheck => match try_lock_rewound_turns_file() {
                Some(_lock) => recheck_after_lock(&path, None),
                None => {
                    eprintln!(
                        "[sessions] 回退备份超过读取上限（{} 字节），但跨进程锁不可用（写方持有或本进程无法打开锁文件）——不动文件，按空继续（写方负责隔离或重建）",
                        REWIND_SIDECAR_READ_CAP
                    );
                    Ok(HashMap::new())
                }
            },
        },
    }
}

/// Re-read under the quarantine lock: our earlier read may have raced a peer
/// writer that already rebuilt the file (return its fresh map), or a peer that
/// legitimately deleted it (a missing file is an empty map, never a quarantine
/// attempt). If the file is still unusable, quarantine it with the original
/// reason (`None` means the original read was over-cap).
fn recheck_after_lock(
    path: &std::path::Path,
    original_parse_error: Option<serde_json::Error>,
) -> Result<HashMap<String, Vec<RewoundTurnsRecord>>> {
    match read_rewound_sidecar_bytes(path) {
        Ok(RewoundSidecarRead::Missing) => {
            eprintln!("[sessions] 回退备份已在读取后被删除，按空继续");
            Ok(HashMap::new())
        }
        Ok(RewoundSidecarRead::Bytes(fresh)) => {
            match serde_json::from_slice::<HashMap<String, Vec<RewoundTurnsRecord>>>(&fresh) {
                Ok(fresh_map) => {
                    eprintln!("[sessions] 回退备份曾在读取后被并发写方重建，按新内容继续");
                    Ok(fresh_map)
                }
                Err(still_corrupt) => {
                    quarantine_and_continue(path, original_parse_error.unwrap_or(still_corrupt))
                }
            }
        }
        Ok(RewoundSidecarRead::Oversized) => quarantine_oversized_and_continue(path),
        Err(reread_error) => {
            // Unclassified re-read failure (permission refusal, I/O error,
            // symlink/non-regular refusal): never rename or quarantine the
            // current entry on an unclassified error — propagate unchanged.
            Err(reread_error)
        }
    }
}

/// Quarantine an over-cap `_rewound_turns.json` (evidence preserved) and
/// continue from an empty map, matching the corrupt-sidecar guarantee: a huge
/// sidecar must never globally lock out rewind/undo/purge. The next truncate
/// rebuilds the file; purge simply leaves no active file (the deleted
/// session's entries are discarded with the unusable sidecar). Returns the
/// actionable budget/read-cap refusal only when the file cannot be moved
/// aside — repair is impossible in that state.
fn quarantine_oversized_and_continue(
    path: &std::path::Path,
) -> Result<HashMap<String, Vec<RewoundTurnsRecord>>> {
    match crate::platform::filesystem::quarantine_corrupt_file(path) {
        Ok(quarantine) => {
            eprintln!(
                "[sessions] oversized rewind backup (over {} byte read cap) quarantined as {}; continuing empty",
                REWIND_SIDECAR_READ_CAP,
                quarantine.display()
            );
            Ok(HashMap::new())
        }
        Err(error) => {
            eprintln!("[sessions] failed to quarantine the oversized rewind backup: {error:#}");
            Err(anyhow::anyhow!(
                "回退备份预算不足：回退备份超过 {} 字节读取上限（read cap）且无法隔离: {}: {error:#}",
                REWIND_SIDECAR_READ_CAP,
                path.display()
            ))
        }
    }
}

/// Shared tail of both load modes ([`RewindLoadMode::CallerHoldsLock`] and
/// the re-read-under-lock `TryLockAndRecheck` arm, which were byte-identical):
/// isolate the corrupt sidecar under `corrupt-*`（保留现场供人工恢复）and
/// answer an empty map. Both messages are part of the observable behavior
/// and are pinned verbatim here; see the mode enum for who holds the
/// cross-process flock during the rename.
fn quarantine_and_continue(
    path: &std::path::Path,
    parse_error: serde_json::Error,
) -> Result<HashMap<String, Vec<RewoundTurnsRecord>>> {
    // platform's nanosecond unique-name quarantine primitive
    // (`stem.corrupt-<timestamp>.<nanos>`): a same-second second corruption
    // would overwrite the first forensic copy (rename silently replaces the
    // existing target) — same shape as code_checkpoints' corruption
    // isolation.
    match crate::platform::filesystem::quarantine_corrupt_file(path) {
        Ok(quarantine) => {
            eprintln!(
                "[sessions] corrupt rewind backup quarantined as {}; continuing empty: {parse_error:#}",
                quarantine.display()
            );
            Ok(HashMap::new())
        }
        Err(error) => {
            // Mirror the oversized path: without a successful rename the
            // corrupt evidence stays at the active path, so continuing empty
            // would let precheck pass and make landing fail only after the
            // workspace restore (or overwrite the evidence). Refuse instead.
            eprintln!("[sessions] failed to quarantine the corrupt rewind backup: {error:#}");
            Err(anyhow::anyhow!(
                "回退备份损坏且无法隔离: {}: {parse_error:#}: {error:#}",
                path.display()
            ))
        }
    }
}

fn persist_rewound_turns_map(map: &HashMap<String, Vec<RewoundTurnsRecord>>) -> Result<()> {
    let path = rewound_turns_path();
    if map.values().all(|records| records.is_empty()) {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(error).with_context(|| format!("清理回退备份失败: {}", path.display()))
            }
        };
    }
    let payload = serde_json::to_vec_pretty(map).context("序列化回退备份失败")?;
    // Readability gate on EVERY rewrite (PR #1025 review P2): the bounded
    // sidecar reader caps the file at the map budget plus a small slack, and
    // a rewrite past that cap makes the NEXT read quarantine the entire map —
    // every unrelated Undo record becomes unreadable. The truncate append
    // point enforces the strict budget, but the shrinking rewrites (purge,
    // undo consumption) can still GROW bytes through side-map churn on
    // near-budget files, so each write re-checks the read cap and refuses
    // (keeping the current file and its records) instead of landing an
    // unreadable map. A refused shrink keeps an entry the caller meant to
    // remove — the documented orphaned-entry worst case, retried by the next
    // rewrite — never a data loss.
    if payload.len() as u64 > REWIND_SIDECAR_READ_CAP {
        bail!(
            "回退备份重写后约 {} MiB，超过 {} MiB 可读上限，已放弃写盘（现有备份保持原样）",
            payload.len().div_ceil(1024 * 1024),
            REWIND_SIDECAR_READ_CAP / (1024 * 1024),
        );
    }
    crate::platform::filesystem::atomic_write_private(&path, &payload)
        .with_context(|| format!("写入回退备份失败: {}", path.display()))
}

/// 一条记录按落盘口径（pretty JSON）的序列化长度：预算计量与实际写出同为
/// pretty 口径，淘汰扣减方向不会漂移。注意嵌套记录独立序列化时每行比它在
/// map 里少两层缩进，扣减因此略微低估单条占比——淘汰会略微多淘汰几条，
/// 最终 map 严格不超预算（偏安全方向）；「同一口径」指 pretty 与 pretty，
/// 不是逐字节相等（r14 review 澄清）。
fn rewound_record_serialized_len(record: &RewoundTurnsRecord) -> usize {
    serde_json::to_vec_pretty(record)
        .map(|bytes| bytes.len())
        .unwrap_or(usize::MAX)
}

/// 回收已删除会话的孤儿备份记录（limits-audit review P2，删除会话配额泄漏）：
/// purge 在删除提交之后被 flock 竞争跳过时（两个 try_lock 任一失败即跳过），
/// 记录永无下一次删除来清理；预算执行的淘汰池从不核对 key 存活性，死会话的
/// 最后一条（≤ 8 MiB）被永久钉死，最终把每次合法回退都顶成预算拒绝——而
/// 占预算的会话已不存在，错误指引不可执行。本函数在 sidecar RMW 的同一把
/// `REWIND_BACKUP_LOCK` + 跨进程 flock 窗口内、预算执行之前按
/// [`SessionStore::durable_session_record_is_absent`]（fail-closed：非法 id
/// 与 corrupt JSON 视为存在，review #463 语义）回收——JSON 不在即不可能再
/// undo（restore 首步 load 即失败），记录是纯预算死重。返回是否有变化（由
/// 调用方随本次写盘落盘，自愈；预检投影只消费回收结果，不落盘）。
fn reclaim_orphan_rewound_entries(
    map: &mut HashMap<String, Vec<RewoundTurnsRecord>>,
    is_absent: &dyn Fn(&str) -> bool,
) -> bool {
    let before = map.len();
    map.retain(|id, _| !is_absent(id));
    let changed = map.len() != before;
    if changed {
        // Session ids are identifiers, not diagnostics: the count alone
        // carries the diagnosis (CodeQL log-hygiene convention).
        eprintln!(
            "[sessions] reclaimed {} confirmed-orphan rewind backup entries from the sidecar",
            before - map.len()
        );
    }
    changed
}

/// 全局预算执行（r11 review M6，只在 truncate 追加点调用）：把 map 收紧到
/// `budget` 字节内。淘汰次序：各会话 vec 只追加（push 在尾部），队首即该
/// 会话最老记录，全局取 `rewound_at` 最小者（RFC3339 UTC，字典序 == 时间序）。
/// 每个会话的最后一条（含刚写入的新备份）永不淘汰——那是该会话唯一的
/// Undo 凭据；受单条上限约束单条必然 ≤ `MAX_REWIND_RECORD_BYTES` < 预算。
/// 淘汰完所有可淘汰记录仍超预算 ⇒ Err（调用方在写任何持久状态之前如实
/// 拒绝）。成功时返回淘汰条数。
fn enforce_rewound_map_budget(
    map: &mut HashMap<String, Vec<RewoundTurnsRecord>>,
    budget: usize,
) -> anyhow::Result<usize> {
    // 计量失败（serde 只在非有限浮点上失败，实践不可达）时大声跳过而不是
    // 静默按 0 处理——0 会让预算看似恒满足，本轮淘汰静默失效（r12 review）。
    let mut total: usize = match serde_json::to_vec_pretty(&*map) {
        Ok(bytes) => bytes.len(),
        Err(error) => {
            eprintln!("[sessions] rewind map budget skipped (serialize failed): {error:#}");
            return Ok(0);
        }
    };
    // 淘汰政策收紧（review P2，回收记录保全）：任何会话的最后一条备份都是
    // 它唯一的 Undo 凭据——先前「全局最老先淘汰」会把别的会话仅有的恢复
    // 记录在本轮回退提交之前挤掉，且 sidecar 落盘先于 transcript 持久化，
    // 若后者失败，别会话的记录已经没了而本次回退又未提交。现在只有持有
    // 多条记录的会话可供淘汰（各留最后一条）；淘汰后仍超预算 ⇒ 返回
    // Err，调用方在写任何持久状态之前如实拒绝本次回退。
    let mut evicted = 0usize;
    while total > budget {
        let oldest = map
            .iter()
            .filter(|(_id, records)| records.len() > 1)
            .min_by(|a, b| a.1[0].rewound_at.cmp(&b.1[0].rewound_at).then(a.0.cmp(b.0)))
            .map(|(id, _)| id.clone());
        let Some(id) = oldest else {
            break;
        };
        let Some(records) = map.get_mut(&id) else {
            break;
        };
        let Some(record) = records.first() else {
            break;
        };
        total -= rewound_record_serialized_len(record).min(total);
        records.remove(0);
        evicted += 1;
        if records.is_empty() {
            map.remove(&id);
        }
    }
    if total > budget {
        bail!(
            "回退备份预算不足：即使淘汰所有可淘汰的旧备份（各会话最后一条保留），仍需 {} 字节 > {} 字节预算，已中止回退（transcript 未改动）；请删除或分叉旧会话释放备份预算",
            total,
            budget
        );
    }
    Ok(evicted)
}

/// Append a backup record and enforce the per-session cap by dropping the
/// oldest entries from the front, shared by the precheck projection and the
/// authoritative truncate RMW so both apply the exact same cap boundary.
fn append_rewound_record_capped(records: &mut Vec<RewoundTurnsRecord>, record: RewoundTurnsRecord) {
    records.push(record);
    if records.len() > MAX_REWIND_BACKUPS_PER_SESSION {
        let overflow = records.len() - MAX_REWIND_BACKUPS_PER_SESSION;
        records.drain(..overflow);
    }
}

/// 从某会话的记录队列尾部弹出「正是本次反悔消费掉的那条」（r11 review M5）：
/// restore 的两段式持锁把消费动作挪到了 transcript 持久化之后，跨进程的
/// CLI 写方可能在两段之间追加新记录——无匹配就整段不动（消费挂起为孤儿
/// 记录，文档化的最坏情形），不得误删对方的最新备份。匹配是复合的
/// （r12 review）：RFC3339 字符串相等在粗时钟/NTP 步进下可能碰撞，只比
/// `rewound_at` 会把跨进程写方同刻写入的另一条记录误当本次的消费掉；再比
/// `kept_turns` 与 `truncated_revision` 只收紧接受面（误配降级为孤儿，
/// 不会更糟），也不会漏配本次记录——restore 上半段已重新校验当前 turn 数
/// 与 revision 仍与待消费记录一致。
fn pop_matching_rewound_record(
    records: &mut Vec<RewoundTurnsRecord>,
    rewound_at: &str,
    kept_turns: u32,
    truncated_revision: &str,
) -> bool {
    match records.last() {
        Some(last)
            if last.rewound_at == rewound_at
                && last.kept_turns == kept_turns
                && last.truncated_revision == truncated_revision =>
        {
            records.pop();
            true
        }
        _ => false,
    }
}

impl SessionStore {
    /// 截断到第 `keep_turns` 个用户 turn 末尾：第 N+1 个用户 turn prompt 即截断点，
    /// 保留其前的全部消息（含第 N 轮的 assistant/tool_result）。N=0 = 全部截断
    /// （回退到第一轮之前）；N ≥ 当前 turn 数时如实报错（无可截内容，调用方不得
    /// 把「回退到当前状态」当成功）。
    ///
    /// 被截段落在落盘前先备份进 `_rewound_turns.json`；备份写失败则中止截断
    /// （备份是被截对话唯一的留存，不能裸截）。
    ///
    /// `pre_restore_checkpoint_id`：编排命令在恢复代码步骤拿到的本次回退专属
    /// 备份准入预检（review P2，编排次序）：按 truncate_to_user_turn 的同一构造
    /// 口径构建临时记录，跑同一组准入检查（单条上限 + 全局预算余量，含「各
    /// 会话最后一条保留」后的可淘汰量），不修改 transcript 或追加备份记录。
    /// The only disk side effect is the locked loader's own sidecar quarantine
    /// (rename to `corrupt-*` / oversize refusal) when the sidecar is unusable;
    /// precheck therefore refuses exactly the states landing would refuse.
    /// Orchestrating commands call it before restoring the workspace, so the
    /// "over-limit refusal" happens before any irreversible change and the
    /// deadlock shape "workspace rewound, truncation refused, no Undo entry,
    /// retry necessarily reproduces the same refusal" no longer occurs.
    /// Unlocked precheck path (uses `TryLockAndRecheck` for sidecar reads).
    /// Orchestrating commands that already hold the 180s operation admission
    /// flock (`lock_rewind_admission`) must call [`Self::precheck_rewind_truncate_locked`]
    /// instead: under the held flock a second-fd `try_lock` on the same inode
    /// always returns `None`, which would swallow oversized/corrupt sidecars as
    /// an empty map and skip the landing's quarantine/refusal rules.
    pub fn precheck_rewind_truncate(&self, id: &str, keep_turns: u32) -> Result<()> {
        self.precheck_rewind_truncate_impl(id, keep_turns, false)
    }

    /// Locked precheck for orchestrators already holding the rewind admission
    /// flock (`lock_rewind_admission`). Uses the same `CallerHoldsLock` sidecar
    /// loader (quarantine + unquarantinable corrupt/oversize refusal) as
    /// [`Self::truncate_to_user_turn_locked`] so precheck never passes a sidecar
    /// state on which the landing then fails after workspace restore. Passing
    /// `_admission` ties the call lifetime to the held guard without re-locking.
    pub fn precheck_rewind_truncate_locked(
        &self,
        id: &str,
        keep_turns: u32,
        _admission: &std::fs::File,
    ) -> Result<()> {
        self.precheck_rewind_truncate_impl(id, keep_turns, true)
    }

    fn precheck_rewind_truncate_impl(
        &self,
        id: &str,
        keep_turns: u32,
        caller_holds_flock: bool,
    ) -> Result<()> {
        validate_session_id(id)?;
        let session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for turn rewind precheck"))?;
        let turn_prompt_indices: Vec<usize> =
            deepseek_tui::user_turn_prompt_indices(&session.messages);
        let total_turns = turn_prompt_indices.len() as u32;
        if keep_turns >= total_turns {
            bail!("会话当前只有 {total_turns} 轮，无法回退到第 {keep_turns} 轮末尾（无可截内容）");
        }
        let cut = turn_prompt_indices[keep_turns as usize];
        let original_revision = transcript_revision(&session.messages)?;
        let truncated_revision = transcript_revision(&session.messages[..cut])?;
        // 预留最终记录的完整尺寸（review P2）：两个编排器都在恢复工作区之后
        // 把真实 PreRestore checkpoint id 以 Some 传入 truncate——预检若按
        // None 序列化，测得的长度偏短，一条接近 8 MiB 上限的记录会在预检
        // 通过后于权威落点超限，重新制造「工作区已改、对话未动、无 Undo、
        // 重试必然复现」的死锁形态。checkpoint id 的合法上界是 64 个 ASCII
        // 字符（code_checkpoints::validate_checkpoint_id），按上界预留：
        // 预检的拒绝边界 ≥ 权威落点的边界（宁严勿松）。
        let record = RewoundTurnsRecord {
            rewound_at: Utc::now().to_rfc3339(),
            original_revision,
            kept_turns: keep_turns,
            pre_restore_checkpoint_id: Some("P".repeat(64)),
            truncated_revision,
            kept_message_count: cut,
            removed_messages: session.messages[cut..].to_vec(),
        };
        let record_len = rewound_record_serialized_len(&record);
        if record_len == usize::MAX {
            bail!("回退备份序列化失败，已中止回退（transcript 未改动）");
        }
        if record_len > MAX_REWIND_RECORD_BYTES {
            bail!(
                "被截段落的回退备份序列化后约 {} MiB，超过 {} MiB 单条上限，已中止回退（transcript 未改动）；更大的裁剪请删除或分叉会话",
                record_len.div_ceil(1024 * 1024),
                MAX_REWIND_RECORD_BYTES / (1024 * 1024),
            );
        }
        // 预算余量改投影法（review P2）：`当前总量 + record_len` 的算术
        // 会低估最终准入——记录是嵌在 map 的 key/array 结构里序列化的
        // （缩进 + 包装字节），一个四会话各自单记录 + 多文本块尾部的集合
        // 可以在预检算术下恰好过线而投影 map 实测超限 359 字节，淘汰面
        // 为零（每会话仅最后一条）——拒绝发生在恢复工作区之后，死锁形态
        // 复活。这里直接构造投影 map（当前备份 + 新记录），在其上运行与
        // 权威落点同一的 `enforce_rewound_map_budget`：Err 即该拒绝的
        // 精确复现，预检提前如实报错。
        let mut projected = if caller_holds_flock {
            // Caller already holds the admission flock: second-fd try_lock on
            // the same inode would always return None and silently read an
            // oversized/corrupt sidecar as an empty map, hiding the landing's
            // quarantine refusal. Run the exact landing loader instead.
            let _backup_guard = REWIND_BACKUP_LOCK.lock();
            load_rewound_turns_map()?
        } else {
            load_rewound_turns_map_for_read()?
        };
        // 预检同回收（limits-audit review P2）：否则预检会比可自愈的权威
        // 落点更严——purge 被跳过的死会话条目在权威落点已被清掉，预检却
        // 仍然按超预算拒绝，回退被卡在第一步。仅投影消费，不落盘（权威
        // 落点的回收随本次写盘落盘）。
        reclaim_orphan_rewound_entries(&mut projected, &|candidate| {
            self.durable_session_record_is_absent(candidate)
        });
        append_rewound_record_capped(projected.entry(id.to_string()).or_default(), record);
        enforce_rewound_map_budget(&mut projected, MAX_REWIND_TURNS_MAP_BYTES).context(
            "回退备份预算不足：投影入簿超限，已中止回退（transcript 未改动）；请删除或分叉旧会话释放备份预算",
        )?;
        Ok(())
    }

    /// 回滚点（降级回退传 None），随记录落盘，供 undo 精确配对。
    ///
    /// The public path takes the cross-process flock itself as the
    /// operation-level admission token (limits-audit review P2) and delegates to
    /// [`Self::truncate_to_user_turn_locked`]; orchestrating commands already
    /// hold that admission lock (acquired before precheck) and call the locked
    /// variant with the guard directly, so both share one implementation. Lock
    /// order: flock → `scheduled_mutation` → `REWIND_BACKUP_LOCK`, identical to
    /// the undo path and public delete; purge/retention degrade with a
    /// non-blocking `try_lock` and never hold an inner lock waiting back on the
    /// flock (see the `lock_rewound_turns_file` docs; crate-internal symbol, not
    /// linked in public docs — rustdoc::private_intra_doc_links is a hard gate
    /// under -D warnings).
    pub fn truncate_to_user_turn(
        &self,
        id: &str,
        keep_turns: u32,
        pre_restore_checkpoint_id: Option<String>,
    ) -> Result<TruncateToTurnOutcome> {
        let admission = lock_rewound_turns_file()?;
        self.truncate_to_user_turn_locked(id, keep_turns, pre_restore_checkpoint_id, &admission)
    }

    /// [`Self::truncate_to_user_turn`] 的共享主体：`admission` 是调用方已
    /// 持有的操作级跨进程 flock（limits-audit review P2）。本方法内部不再
    /// 重复取该 flock——同一进程第二个 open file description 的 flock 必
    /// 冲突，重复取锁等于自我 10s 超时——sidecar RMW 段仅保留进程内
    /// `REWIND_BACKUP_LOCK`。截断落点的权威预算检查保持不变：操作级准入
    /// 锁闭合了预检-落点窗口（无写方能在此期间改写 sidecar），该检查成为
    /// 纵深防御。
    pub fn truncate_to_user_turn_locked(
        &self,
        id: &str,
        keep_turns: u32,
        pre_restore_checkpoint_id: Option<String>,
        _admission: &std::fs::File,
    ) -> Result<TruncateToTurnOutcome> {
        let _mutation = self.scheduled_mutation.lock();
        if self.is_scheduled_session(id)? {
            bail!("Cannot rewind scheduled-run session '{id}'");
        }
        validate_session_id(id)?;
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for turn rewind"))?;

        // 与 code_checkpoints::count_user_turns 同一口径（其内部同为底座 era
        // 形 user_turn_prompt_indices），保证「第 N 轮」在快照、截断、UI 三处
        // 口径一致。era 口径比单消息 is_user_turn_prompt 多计入 post-provenance
        // 历史里粘贴的压缩摘要头 turn——底座文档明确 host turn 编号应统一读
        // 这一个列表（fork 分叉同一口径）。
        let turn_prompt_indices: Vec<usize> =
            deepseek_tui::user_turn_prompt_indices(&session.messages);
        let total_turns = turn_prompt_indices.len() as u32;
        if keep_turns >= total_turns {
            bail!("会话当前只有 {total_turns} 轮，无法回退到第 {keep_turns} 轮末尾（无可截内容）");
        }
        // turn_prompt_indices[keep_turns] 即第 N+1 个用户 turn prompt 的下标。
        let cut = turn_prompt_indices[keep_turns as usize];
        // Compatibility field (see RewoundTurnsRecord::original_revision):
        // recomputed per rewind and written for older readers even though
        // this build never reads it back.
        let original_revision = transcript_revision(&session.messages)?;
        let removed_messages: Vec<Message> = session.messages.split_off(cut);
        let kept_message_count = session.messages.len();
        // New revision after truncation (undo re-check condition; the same data is counted only once).
        let truncated_revision = transcript_revision(&session.messages)?;

        // 先备份后落盘：备份失败时磁盘上的 transcript 尚未被修改。sidecar 的
        // read-modify-write 经 REWIND_BACKUP_LOCK 与 purge/restore 串行（评审 M8）。
        let record = RewoundTurnsRecord {
            rewound_at: Utc::now().to_rfc3339(),
            original_revision,
            kept_turns: keep_turns,
            pre_restore_checkpoint_id,
            truncated_revision,
            kept_message_count,
            removed_messages,
        };
        // 单条字节上限（r11 review M6）：在动任何磁盘状态之前如实拒绝。此处
        // 快照仅在内存中被 split_off，transcript 尚未落盘，与「备份写失败则
        // 中止截断」同一失败类——编排命令对 truncate 报错的处理路径原样适用。
        let record_len = rewound_record_serialized_len(&record);
        if record_len == usize::MAX {
            // 计量失败（实践不可达）：如实报错，不拿 usize::MAX 折算出荒谬
            // 的 MiB 数字（r12 review）。
            bail!("回退备份序列化失败，已中止回退（transcript 未改动）");
        }
        if record_len > MAX_REWIND_RECORD_BYTES {
            bail!(
                "被截段落的回退备份序列化后约 {} MiB，超过 {} MiB 单条上限，已中止回退（transcript 未改动）；更大的裁剪请删除或分叉会话",
                record_len.div_ceil(1024 * 1024),
                MAX_REWIND_RECORD_BYTES / (1024 * 1024),
            );
        }
        {
            let _backup_guard = REWIND_BACKUP_LOCK.lock();
            // 跨进程 flock 由调用方的 `admission` guard 持有（见本方法文
            // 档）：此处再取必然与同进程已持描述符冲突，故不再取。
            let mut backups = load_rewound_turns_map()?;
            // 孤儿回收（limits-audit review P2）：唯一增长点、同一锁窗口内
            // 按 durable_session_record_is_absent 清掉 purge 被跳过留下的
            // 死会话条目；回收随本次写盘自然落盘（自愈）。
            reclaim_orphan_rewound_entries(&mut backups, &|candidate| {
                self.durable_session_record_is_absent(candidate)
            });
            append_rewound_record_capped(backups.entry(id.to_string()).or_default(), record);
            // 全局字节预算（r11 review M6）：执行在唯一增长点；各会话最后
            // 一条备份永不淘汰（review P2，回收记录保全），淘汰后仍超预算
            // 则整体拒绝——此处 transcript 仍未落盘，「transcript 未改动」
            // 语义保持。
            enforce_rewound_map_budget(&mut backups, MAX_REWIND_TURNS_MAP_BYTES)
                .context("回退备份预算不足，已中止截断")?;
            persist_rewound_turns_map(&backups).context("回退备份写入失败，已中止截断")?;
        }

        session.metadata.message_count = session.messages.len();
        session.metadata.updated_at = Utc::now();
        let had_compaction = system_prompt_has_compaction_summary(session.system_prompt.as_ref());
        // 显式放行路径：直接持久化截断结果，不走 update_messages，
        // 因此不触发 looks_like_truncating_overwrite；
        // 该守卫对其它调用方的保护保持不变。
        self.persist_then_reconcile(&session, "turn rewind truncation")?;
        Ok(TruncateToTurnOutcome {
            rewound_turns: total_turns - keep_turns,
            had_compaction,
        })
    }

    /// 最新一条回退备份记录（`undo_last_rewind` 的可反悔判定与恢复数据源）。
    pub fn latest_rewound_turns_record(&self, id: &str) -> Result<Option<RewoundTurnsRecord>> {
        validate_session_id(id)?;
        Ok(load_rewound_turns_map_for_read()?
            .get(id)
            .and_then(|records| records.last().cloned()))
    }

    /// All rewind backup records of the session (one data source for stale Turn
    /// snapshot reconciliation: the sidecar record is persisted before the
    /// transcript truncation, so "the record exists" only proves a truncation
    /// attempt started, not that it committed — reconciliation proceeds only
    /// when the current transcript revision matches the record's
    /// `truncated_revision`, see `code_checkpoints::should_reconcile_stale_turn`).
    pub fn rewound_turns_records(&self, id: &str) -> Result<Vec<RewoundTurnsRecord>> {
        validate_session_id(id)?;
        Ok(load_rewound_turns_map_for_read()?
            .get(id)
            .cloned()
            .unwrap_or_default())
    }

    /// [`Self::latest_rewound_turns_record`] for callers that already hold the
    /// rewind admission flock (`lock_rewind_admission`).
    ///
    /// Reads through the `CallerHoldsLock` loader (the landing/precheck
    /// discipline) instead of the unlocked `TryLockAndRecheck` variant: a
    /// second-fd `try_lock` under a held admission flock deterministically
    /// returns `None`, which would hide a corrupt/oversized sidecar behind an
    /// empty map and skip the locked-only quarantine/refusal. The caller must
    /// hold the admission rewind flock; the method does not re-acquire it
    /// (passing the guard is unnecessary — the orchestrator already scopes the
    /// call under its held guard).
    pub fn latest_rewound_turns_record_under_admission(
        &self,
        id: &str,
    ) -> Result<Option<RewoundTurnsRecord>> {
        validate_session_id(id)?;
        let _backup_guard = REWIND_BACKUP_LOCK.lock();
        Ok(load_rewound_turns_map()?
            .get(id)
            .and_then(|records| records.last().cloned()))
    }

    /// [`Self::rewound_turns_records`] for callers that already hold the rewind
    /// admission flock (`lock_rewind_admission`). Same `CallerHoldsLock`
    /// loader and ordering as [`Self::latest_rewound_turns_record_under_admission`]:
    /// loader quarantine runs against the held admission rather than being
    /// hidden by self-conflicting `try_lock`.
    pub fn rewound_turns_records_under_admission(
        &self,
        id: &str,
    ) -> Result<Vec<RewoundTurnsRecord>> {
        validate_session_id(id)?;
        let _backup_guard = REWIND_BACKUP_LOCK.lock();
        Ok(load_rewound_turns_map()?
            .get(id)
            .cloned()
            .unwrap_or_default())
    }

    /// Persist the retry PreRestore binding evidence after a post-restore
    /// failure (round-34 P2-5, PR #1025 review). A rewind attempt that
    /// restored the workspace and then failed BETWEEN the restore and the
    /// truncation's own record write — the post-restore index reread, or the
    /// retry-binding resolution — used to leave NO sidecar record: its
    /// PreRestore (a snapshot of the ORIGINAL tree W0) stayed live in the
    /// ledger but unbound, and the retry then bound its own fresh PreRestore
    /// (a snapshot of the ALREADY-RESTORED tree), so Undo restored the
    /// rewound tree instead of W0. The orchestrators call this on those
    /// failure arms with the restore's freshly captured PreRestore id; the
    /// record carries the pre-truncation `original_revision` and the
    /// requested `kept_turns` — exactly the matching keys
    /// `matching_retry_pre_restore_id` / `matching_prior_retry_bound_id` /
    /// `resolve_retry_pre_restore_id` use to rebind the original target on
    /// the retry. It carries no committed-truncation evidence (empty
    /// `truncated_revision`, no removed messages), so the stale-Turn
    /// reconciler skips it and the undo probe reads it as not-undoable until
    /// the retry's real truncation record supersedes it.
    ///
    /// Caller must hold the rewind admission flock (the locked-reader
    /// contract, same as the truncate sidecar RMW this mirrors).
    pub fn record_pending_rewind_binding(
        &self,
        id: &str,
        keep_turns: u32,
        pre_restore_checkpoint_id: &str,
        original_revision: &str,
    ) -> Result<()> {
        validate_session_id(id)?;
        let record = RewoundTurnsRecord {
            rewound_at: Utc::now().to_rfc3339(),
            original_revision: original_revision.to_string(),
            kept_turns: keep_turns,
            pre_restore_checkpoint_id: Some(pre_restore_checkpoint_id.to_string()),
            truncated_revision: String::new(),
            kept_message_count: 0,
            removed_messages: Vec::new(),
        };
        let _backup_guard = REWIND_BACKUP_LOCK.lock();
        let mut backups = load_rewound_turns_map()?;
        append_rewound_record_capped(backups.entry(id.to_string()).or_default(), record);
        // Same budget discipline as the truncate landing site: a tiny record
        // cannot make a healthy map oversized, but an already-over-budget map
        // must not grow silently.
        enforce_rewound_map_budget(&mut backups, MAX_REWIND_TURNS_MAP_BYTES)
            .context("回退备份预算不足，无法记录重试回退绑定")?;
        persist_rewound_turns_map(&backups).context("重试回退绑定记录写入失败")
    }

    /// 回退反悔：把最新备份记录的被截消息追加回 transcript 尾部并持久化，随后从
    /// sidecar 删除该条记录，返回恢复的消息条数。
    ///
    /// 与 `truncate_to_user_turn` 同级的显式专用路径：不经过 update_messages 的
    /// `looks_like_truncating_overwrite` 守卫入口，
    /// 守卫对其它调用方的保护不变。revision 语义与截断一致：恢复后
    /// `transcript_revision` 自然变化，任何凭旧 revision 的通用写入都无法覆盖
    /// 反悔结果（期望行为，远程控制编辑不得覆盖反悔结果），无需额外处理。
    ///
    /// Undoability conditions (current turn count == the record's kept_turns,
    /// and when the record carries truncated_revision the current revision
    /// matches exactly, i.e. no new turn was sent after the rewind and the tail
    /// was not edited) are re-verified under the mutation lock; if unmet, the
    /// call fails truthfully without touching disk. Callers (orchestrating
    /// commands) should run the same precheck via `resolve_rewind_undo_state`
    /// before touching code (restore checkpoint), including revision and bound
    /// snapshot verification, to shrink the "code undone, conversation not
    /// undone" window to the minimum.
    ///
    /// The public path takes the cross-process flock itself as the
    /// operation-level admission token (limits-audit review P2) and delegates to
    /// [`Self::restore_rewound_turns_locked`]; orchestrating commands (desktop
    /// `undo_last_rewind` / CLI `code checkpoints undo`) must take that same
    /// admission lock **before** restoring the workspace (same order as forward
    /// rewind) and call the locked variant with the guard directly — the old
    /// order "change files first, then queue on the lock inside
    /// restore_rewound_turns" let an overlapping writer from a different
    /// execution root push the conversation restore back after the code was
    /// already undone (especially visible under the old lock wait budget),
    /// leaving the partial state of tree undone, conversation not undone. Lock
    /// order: flock → `scheduled_mutation` → `REWIND_BACKUP_LOCK`, identical to
    /// [`Self::truncate_to_user_turn`]'s admission→RMW, with no inversion in
    /// either direction.
    pub fn restore_rewound_turns(&self, id: &str) -> Result<usize> {
        let admission = lock_rewound_turns_file()?;
        self.restore_rewound_turns_locked(id, &admission)
    }

    /// [`Self::restore_rewound_turns`] 的共享主体：`admission` 是调用方已
    /// 持有的操作级跨进程 flock（limits-audit review P2）。本方法内部不再
    /// 重复取该 flock——同一进程第二个 open file description 的 flock 必
    /// 冲突，重复取锁等于自我 10s 超时——两段 sidecar 访问仅保留进程内
    /// `REWIND_BACKUP_LOCK`。反悔条件复核与消费语义与公开路径逐字相同；
    /// 持准入锁期间无写方能改写 sidecar，两段之间的重读因此保持正确。
    pub fn restore_rewound_turns_locked(
        &self,
        id: &str,
        _admission: &std::fs::File,
    ) -> Result<usize> {
        let _mutation = self.scheduled_mutation.lock();
        if self.is_scheduled_session(id)? {
            bail!("Cannot undo rewind for scheduled-run session '{id}'");
        }
        validate_session_id(id)?;
        // 第一段（r11 review M5）：只在 map 读取时持有进程内备份锁，随后
        // 立即释放，与 truncate_to_user_turn_locked 的 RMW 作用域同一形状。
        // 跨进程 flock 由调用方的 `admission` guard 持有（见本方法文档）：
        // 此处再取必然与同进程已持描述符冲突。transcript 持久化会触发
        // retention 清理，而清理删除会话时会走到 purge_rewound_turns_backups
        // ——若把非重入的 REWIND_BACKUP_LOCK 持有跨过持久化，清理线程会与
        // 自身死锁（scheduled_mutation 被一起钉死，进程内全部会话写挂起）。
        // purge 在准入锁持有期内改用 try_lock 自降级（跳过 = 孤儿记录，
        // 文档化最坏情形，与 forward rewind 的准入持有期同一代价）。
        let record = {
            let _backup_guard = REWIND_BACKUP_LOCK.lock();
            load_rewound_turns_map()?
                .get(id)
                .and_then(|records| records.last().cloned())
                .with_context(|| format!("会话 '{id}' 没有可反悔的回退记录"))?
        };
        let mut session = self
            .manager
            .load_session_snapshot(id)
            .with_context(|| format!("load_session({id}) for rewind undo"))?;
        let current_turns = deepseek_tui::user_turn_prompt_indices(&session.messages).len() as u32;
        if current_turns != record.kept_turns {
            bail!(
                "回退后已产生新轮次（当前 {current_turns} 轮，回退时为 {} 轮），不可反悔",
                record.kept_turns
            );
        }
        // turn 数相等只是弱代理：回退后编辑第 N 轮的回复不改 turn 数，但被截段落
        // 接续的尾部已变。revision 精确匹配才放行；旧记录无此字段（空串）时退回
        // turn 数弱代理（功能发布前的开发期数据，不为之保留精确校验）。
        if !record.truncated_revision.is_empty() {
            let current_revision = transcript_revision(&session.messages)?;
            if current_revision != record.truncated_revision {
                bail!("回退后对话内容已被编辑，不可反悔");
            }
        }
        let restored = record.removed_messages.len();
        session.messages.extend(record.removed_messages);
        session.metadata.message_count = session.messages.len();
        session.metadata.updated_at = Utc::now();
        // 先持久化 transcript 再删备份记录：本步失败时记录仍在，可重试。
        self.persist_then_reconcile(&session, "rewind undo restore")?;
        // 第二段（r11 review M5）：重新取锁消费记录。map 必须重读而非复用
        // 第一段的副本——两段之间 retention 清理可能已移除本会话，跨进程 CLI
        // 写方也可能整文件重写（其快照里没有我们看到的记录）。消费按复合
        // 身份精确匹配队尾（rewound_at + kept_turns + truncated_revision，
        // 见 pop_matching_rewound_record）：不匹配就整段不动（消费挂起为
        // 孤儿记录，文档化的最坏情形），不得误删对方的最新备份。
        // 消费段的任何失败都只留孤儿数据；反悔条件②（turn 数已不等于
        // kept_turns）会自然挡住重复恢复，不算失败，如实记日志。
        // （r12 review M1：取锁/重读的 `?` 同样不得外抛——transcript 在上面
        // 一行已持久化成功，这里 Err 外抛会把「已恢复」谎报为「恢复失败
        // （可重试；记录未消费）」，而重试必然被反悔条件①挡成不可重试，
        // 与事实双重不符；与持久化失败同一处理：记日志、留孤儿，函数返回
        // 成功。）
        {
            let consume = || -> Result<()> {
                let _backup_guard = REWIND_BACKUP_LOCK.lock();
                // 跨进程 flock 由调用方的 `admission` guard 持有：此处不再取
                // （同进程第二描述符必冲突）。map 仍按既有纪律重读而非复用
                // 第一段的副本（复合身份消费的重读语义不变）——准入锁持有期
                // 内本无写方能落盘改写 sidecar，重读是纵深防御。
                let mut backups = load_rewound_turns_map()?;
                if let Some(records) = backups.get_mut(id) {
                    // 只借身份字段（removed_messages 已在上方并入 transcript，
                    // 整体借 &record 会撞上部分移动）。
                    pop_matching_rewound_record(
                        records,
                        &record.rewound_at,
                        record.kept_turns,
                        &record.truncated_revision,
                    );
                }
                if let Err(error) = persist_rewound_turns_map(&backups) {
                    // Session ids are identifiers, not diagnostics: the
                    // operation label plus the error carries the diagnosis
                    // (review CodeQL threads — keep ids out of stderr).
                    eprintln!("[sessions] remove consumed rewind backup failed: {error:#}");
                }
                Ok(())
            };
            if let Err(error) = consume() {
                eprintln!(
                    "[sessions] consume rewind backup skipped (transcript already restored; orphaned record is the documented worst case): {error:#}"
                );
            }
        }
        Ok(restored)
    }

    /// Purge a session's rewind backups when delete/retention removes the
    /// session (best-effort: a failure only leaves orphaned data and does not
    /// affect the main flow). Serialized through `REWIND_BACKUP_LOCK` like
    /// truncate/restore; the delete caller already holds
    /// `scheduled_mutation`, so this lock is the supplementary line of defense
    /// outside that window (the boot sweep).
    ///
    /// Both locks degrade instead of wait (r11 review M5): truncate/restore
    /// scope their guards to the map RMW, but nothing structurally prevents a
    /// future holder from widening again — and a blocking acquire here would
    /// deadlock the retention sweeper against a same-thread holder
    /// (non-reentrant mutex) while pinning `scheduled_mutation`. Skipping
    /// leaves orphaned records, which is this path's documented worst case
    /// (reclaimed later by the growth-point orphan sweep).
    pub(crate) fn purge_rewound_turns_backups(ids: &[String]) {
        Self::purge_rewound_turns_backups_impl(ids, false);
    }

    /// Purge for a caller that ALREADY holds the rewind admission flock
    /// (`SessionStore::delete` → `delete_locked`): cross-process exclusion is
    /// provided by that held flock, so re-attempting `try_lock` on a second
    /// file description here would always fail with `WouldBlock` in-process
    /// and wrongly skip the purge. Only the in-process `REWIND_BACKUP_LOCK`
    /// mutex still uses non-blocking `try_lock`.
    pub(crate) fn purge_rewound_turns_backups_under_admission(ids: &[String]) {
        Self::purge_rewound_turns_backups_impl(ids, true);
    }

    fn purge_rewound_turns_backups_impl(ids: &[String], caller_holds_flock: bool) {
        if ids.is_empty() || !rewound_turns_path().exists() {
            return;
        }
        let _backup_guard = match REWIND_BACKUP_LOCK.try_lock() {
            Some(guard) => guard,
            None => {
                eprintln!(
                    "[sessions] rewind backup lock held in-process, purge skipped (orphaned records are the documented worst case)"
                );
                return;
            }
        };
        // The purge only rewrites when something changes, but the map load
        // itself must not race a concurrent whole-map persist, so the file
        // lock spans the read here (or is already held by the admission caller).
        // Purge stays best-effort: with the lock unavailable it skips with a
        // note instead of failing the caller.
        let _cross_process = if caller_holds_flock {
            None
        } else {
            match try_lock_rewound_turns_file_tri_state() {
                TryLockRewind::Acquired(guard) => Some(guard),
                TryLockRewind::Contended => {
                    eprintln!(
                        "[sessions] rewind backup lock held by another writer, purge skipped (orphaned records are the documented worst case)"
                    );
                    return;
                }
                TryLockRewind::Error(error) => {
                    eprintln!(
                        "[sessions] rewind backup lock unavailable, purge skipped (orphaned records are the documented worst case): {error}"
                    );
                    return;
                }
            }
        };
        // Best-effort cleanup contract: a failed load or rewrite leaves the
        // active sidecar in place (orphaned entries for the deleted session
        // are the documented worst case). Positive classification of an
        // unusable sidecar (corrupt JSON / over-cap) is handled INSIDE the
        // loader, which quarantines the evidence and continues from an empty
        // map — purge then rewrites an empty map. An ordinary I/O refusal
        // (permissions, transient read error, non-regular path refusal) does
        // NOT establish that valid unrelated Undo records may be discarded,
        // so this path never unlinks the shared file on an unclassified read
        // failure.
        let mut map = match load_rewound_turns_map() {
            Ok(map) => map,
            Err(error) => {
                eprintln!(
                    "[sessions] purge rewound-turns backups load failed; leaving sidecar intact (orphaned entries are the documented worst case): {error:#}"
                );
                return;
            }
        };
        let mut changed = false;
        for id in ids {
            changed |= map.remove(id).is_some();
        }
        if changed {
            if let Err(error) = persist_rewound_turns_map(&map) {
                eprintln!(
                    "[sessions] purge rewound-turns backup rewrite failed; leaving sidecar intact (orphaned entries are the documented worst case): {error:#}"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 10s wait is the r3 disclosed bound (bounded acquire of the
    /// cross-process flock); the poll-loop behavior is exercised elsewhere,
    /// but nothing pinned the VALUE — pin the literal so a silent
    /// loosening/tightening turns red (r4 review).
    #[test]
    fn rewind_backup_lock_wait_stays_at_10s() {
        assert_eq!(REWIND_BACKUP_LOCK_WAIT, std::time::Duration::from_secs(10));
    }

    /// The backup cap's seed/asserts are cap-relative (they read the
    /// constant), so nothing held the VALUE after the 20→100 raise — pin the
    /// shipped literal (r6 review, same rationale as the lock pin above).
    #[test]
    fn rewind_backup_cap_stays_at_100() {
        assert_eq!(MAX_REWIND_BACKUPS_PER_SESSION, 100);
    }

    /// The two r11 bounds are enforced with the constants at the growth
    /// point; the behavioral tests below run tiny budgets, so nothing would
    /// catch a silent revert of the shipped VALUES — pin both literals.
    #[test]
    fn rewind_record_cap_stays_at_8mib() {
        assert_eq!(MAX_REWIND_RECORD_BYTES, 8 * 1024 * 1024);
    }

    #[test]
    fn rewind_map_budget_stays_at_32mib() {
        assert_eq!(MAX_REWIND_TURNS_MAP_BYTES, 32 * 1024 * 1024);
    }

    /// A padded record whose `removed_messages` carry `pad_bytes` of text.
    fn padded_rewound_record(rewound_at: &str, pad_bytes: usize) -> RewoundTurnsRecord {
        RewoundTurnsRecord {
            rewound_at: rewound_at.to_string(),
            original_revision: String::new(),
            kept_turns: 1,
            pre_restore_checkpoint_id: None,
            truncated_revision: String::new(),
            kept_message_count: 0,
            removed_messages: vec![Message {
                role: "user".into(),
                content: vec![deepseek_tui::models::ContentBlock::Text {
                    text: "x".repeat(pad_bytes),
                    cache_control: None,
                }],
            }],
        }
    }

    /// Budget enforcement (r11 review M6): with a budget that fits nothing
    /// but the protected record, every older record is evicted
    /// oldest-first and exactly the just-written backup survives; with a
    /// generous budget nothing is touched. The mid-budget case pins the
    /// eviction ORDER: oldest-first evicts the two old sessions and stops
    /// with sess-new's front+tail intact, while any newest-first or
    /// arbitrary order leaves a different survivor set.
    #[test]
    fn rewind_map_budget_evicts_oldest_and_protects_the_new_record() {
        let mut map = HashMap::new();
        map.insert(
            "sess-old".to_string(),
            vec![padded_rewound_record("2026-01-01T00:00:00+00:00", 400)],
        );
        map.insert(
            "sess-mid".to_string(),
            vec![padded_rewound_record("2026-06-01T00:00:00+00:00", 400)],
        );
        map.insert(
            "sess-new".to_string(),
            vec![
                padded_rewound_record("2026-12-01T00:00:00+00:00", 400),
                padded_rewound_record("2026-12-02T00:00:00+00:00", 400),
            ],
        );

        // Generous budget: the map stays untouched.
        let mut generous = map.clone();
        assert_eq!(
            enforce_rewound_map_budget(&mut generous, usize::MAX).expect("fits"),
            0
        );
        assert_eq!(
            serde_json::to_vec(&generous).expect("serialize"),
            serde_json::to_vec(&map).expect("serialize"),
            "a generous budget must not evict anything"
        );

        // 回收记录保全（review P2）：sess-old 与 sess-mid 各只持一条备份——
        // 那是它们唯一的 Undo 凭据，任何预算都不得把它们挤掉。只有
        // sess-new（两条）的队首可淘汰；淘汰一条后仍超预算 ⇒ Err 溢出，
        // 调用方在写任何持久状态之前如实拒绝本次回退。
        let mut mid = map.clone();
        let overflow = enforce_rewound_map_budget(&mut mid, 1).expect_err("must overflow");
        assert!(
            format!("{overflow:#}").contains("预算不足"),
            "overflow names the budget refusal: {overflow:#}"
        );
        assert_eq!(
            mid["sess-old"].len(),
            1,
            "another session's only Undo record survives the budget"
        );
        assert_eq!(mid["sess-mid"].len(), 1, "same preservation for sess-mid");
        assert_eq!(
            mid["sess-new"].len(),
            1,
            "only the multi-record session sheds its oldest"
        );
        assert_eq!(
            mid["sess-new"][0].rewound_at, "2026-12-02T00:00:00+00:00",
            "the protected session keeps its newest backup"
        );

        // 大预算 + 多记录会话：旧政策语义（最老先淘汰）在本会话多条记录间
        // 保持——sess-new 的队首被淘汰以让位新记录，单记录会话不动。
        let mut shedding = map.clone();
        let record_bytes =
            rewound_record_serialized_len(&padded_rewound_record("0000-00-00T00:00:00+00:00", 400));
        let map_total = serde_json::to_vec_pretty(&map).expect("serialize").len();
        let evicted = enforce_rewound_map_budget(&mut shedding, map_total - record_bytes)
            .expect("fits after shedding one");
        assert_eq!(evicted, 1);
        assert_eq!(shedding.len(), 3, "single-record sessions all survive");
        assert_eq!(shedding["sess-new"].len(), 1);
    }

    /// 预检的 id 预留边界（review P2）：同一被截内容，按 None 计量的序列化
    /// 长度可在单条上限之下，而按 Some(64 字符上界 id) 计量即可越限——这正是
    /// 「预检通过、权威落点在恢复工作区之后拒绝」的临界带。预留使预检边界
    /// 严格不松于权威落点。
    #[test]
    fn precheck_admission_reserves_the_checkpoint_id_size() {
        let base_record = |id: Option<&str>, pad: usize| RewoundTurnsRecord {
            rewound_at: "2026-11-26T00:00:00+00:00".to_string(),
            original_revision: String::new(),
            kept_turns: 1,
            pre_restore_checkpoint_id: id.map(|s| s.to_string()),
            truncated_revision: String::new(),
            kept_message_count: 0,
            removed_messages: vec![Message {
                role: "user".into(),
                content: vec![deepseek_tui::models::ContentBlock::Text {
                    text: "x".repeat(pad),
                    cache_control: None,
                }],
            }],
        };
        // 确定性标定：序列化长度对 pad 线性（文本字符 1:1 进 JSON 字符串），
        // 先测零内容开销，再把 pad 精确放到「None 计量低于上限 30 字节、
        // 64 字符 id 计量越限」的临界带——不做步进搜索（±1000 步进对不上
        // ~90 字节的 id 开销窗口，会无限振荡）。
        let overhead = rewound_record_serialized_len(&base_record(None, 0));
        let pad = MAX_REWIND_RECORD_BYTES - overhead - 30;
        let none_len = rewound_record_serialized_len(&base_record(None, pad));
        let id_len = rewound_record_serialized_len(&base_record(Some(&"P".repeat(64)), pad));
        assert!(
            none_len < MAX_REWIND_RECORD_BYTES && id_len > MAX_REWIND_RECORD_BYTES,
            "the near-cap band must exist: None measures {none_len}, with-id measures {id_len}, cap {MAX_REWIND_RECORD_BYTES}"
        );
        // 64 是 checkpoint id 的合法上界（code_checkpoints
        // ::validate_checkpoint_id），预留面因此 ≥ 权威落点的真实面。
        let code = include_str!("../../features/code_checkpoints/mod.rs");
        assert!(
            code.contains("id.len() > 64"),
            "the checkpoint id length bound this reservation relies on is still 64"
        );
    }

    /// The restore consumer must pop exactly the record it consumed
    /// (matched on the full record identity): a peer that appended a newer
    /// record between the two lock windows must keep its backup.
    #[test]
    fn restore_consumption_matches_the_consumed_record_only() {
        let mut records = vec![
            padded_rewound_record("2026-01-01T00:00:00+00:00", 8),
            padded_rewound_record("2026-02-01T00:00:00+00:00", 8),
        ];
        assert!(pop_matching_rewound_record(
            &mut records,
            "2026-02-01T00:00:00+00:00",
            padded_rewound_record("2026-02-01T00:00:00+00:00", 8).kept_turns,
            padded_rewound_record("2026-02-01T00:00:00+00:00", 8)
                .truncated_revision
                .as_str()
        ));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].rewound_at, "2026-01-01T00:00:00+00:00");
        // A mismatched timestamp (peer appended/rewrote meanwhile) must not
        // remove anything.
        assert!(!pop_matching_rewound_record(
            &mut records,
            "2026-09-09T00:00:00+00:00",
            1,
            "",
        ));
        assert_eq!(records.len(), 1);
        let mut empty: Vec<RewoundTurnsRecord> = Vec::new();
        assert!(!pop_matching_rewound_record(&mut empty, "x", 1, ""));
    }

    /// The consumption match is compound (r12 review): RFC3339 strings can
    /// collide across a coarse clock / NTP step, so a peer record written in
    /// the same instant but for a different truncation must NOT be consumed
    /// — it degrades to an orphan, never to eating the peer's only backup.
    #[test]
    fn consumption_requires_full_identity_not_just_the_timestamp() {
        let mut records = vec![padded_rewound_record("2026-03-01T00:00:00+00:00", 8)];
        records[0].kept_turns = 2;
        // Same rewound_at, different kept_turns: the peer's record must
        // survive.
        assert!(!pop_matching_rewound_record(
            &mut records,
            "2026-03-01T00:00:00+00:00",
            1,
            ""
        ));
        assert_eq!(records.len(), 1, "peer record survives a timestamp tie");
        // Same rewound_at and kept_turns but a different truncated_revision
        // (the tail was edited between the two truncations): still no
        // consumption.
        records[0].kept_turns = 1;
        records[0].truncated_revision = "rev-peer".to_string();
        assert!(!pop_matching_rewound_record(
            &mut records,
            "2026-03-01T00:00:00+00:00",
            1,
            "rev-ours"
        ));
        assert_eq!(records.len(), 1);
        // Full identity match consumes.
        assert!(pop_matching_rewound_record(
            &mut records,
            "2026-03-01T00:00:00+00:00",
            1,
            "rev-peer"
        ));
        assert!(records.is_empty());
    }

    /// Wiring pins (r12 review M2): the r11 M6 bounds live at production
    /// call sites that no behavioral test reaches end-to-end (the 8 MiB
    /// fixture a public-path eviction test would need outweighs the covered
    /// risk; the refusal's public path is covered in sessions/tests.rs).
    /// Mutations proved both call sites deletable with the whole suite
    /// green, so the pins below give them the same mutation kill power as
    /// the ACP wrap pins. The slices are scoped between the enclosing
    /// `pub fn` markers — never into this test module — so these assertion
    /// strings cannot self-match.
    #[test]
    fn m6_bounds_stay_wired_at_their_production_call_sites() {
        let source = include_str!("rewind.rs");
        let scoped = |start_marker: &str, end_marker: &str| {
            let start = source
                .find(start_marker)
                .unwrap_or_else(|| panic!("{start_marker} missing from rewind.rs"));
            let end = source[start..]
                .find(end_marker)
                .map(|offset| start + offset)
                .unwrap_or_else(|| panic!("{end_marker} missing from rewind.rs"));
            source[start..end].to_string()
        };
        let truncate_body = scoped(
            "pub fn truncate_to_user_turn",
            "pub fn latest_rewound_turns_record",
        );
        assert!(
            truncate_body.contains("if record_len > MAX_REWIND_RECORD_BYTES {"),
            "truncate must keep the per-record 8 MiB refusal wired (deleting it silently unbounds the sidecar's record size)"
        );
        assert!(
            truncate_body
                .contains("enforce_rewound_map_budget(&mut backups, MAX_REWIND_TURNS_MAP_BYTES"),
            "truncate must keep the 32 MiB map budget enforcement wired (deleting it silently unbounds the sidecar's total size)"
        );
        let restore_body = scoped(
            "pub fn restore_rewound_turns",
            "pub(crate) fn purge_rewound_turns_backups",
        );
        // Whitespace-squeezed containment (rustfmt-tolerant, same lesson as
        // the ACP wrap pins): the matcher must receive the full compound
        // identity — dropping any argument changes the squeezed text.
        let squeezed: String = restore_body
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(
            squeezed.contains(
                "pop_matching_rewound_record(records,&record.rewound_at,record.kept_turns,&record.truncated_revision"
            ),
            "restore must consume via the compound identity matcher"
        );
        // The phase-2 consume block must not propagate errors out of
        // restore: the transcript is durably committed one line above, so a
        // `?` there would misreport a successful restore as a retryable
        // failure (r12 review M1). Every remaining `?;` in the region must
        // sit inside the `consume` closure (deeper indent than the block
        // body).
        let phase_two = restore_body
            .split("let consume = || -> Result<()> {")
            .nth(1)
            .expect("restore keeps the consume closure");
        let closure_end = phase_two
            .find("if let Err(error) = consume()")
            .expect("consume result must be handled, not propagated");
        for line in phase_two[..closure_end].lines() {
            if line.trim_end().ends_with("?;") {
                assert!(
                    line.starts_with("                "),
                    "phase-2 error handling must stay inside the closure (no `?` may escape restore after the transcript commit): {line:?}"
                );
            }
        }
    }

    /// Purge degrades on in-process contention (r11 review M5): while the
    /// backup mutex is held the purge must SKIP (sidecar untouched) instead
    /// of blocking — a blocking acquire here deadlocks the retention
    /// sweeper against a same-thread holder, which is exactly the shape
    /// restore's function-wide guard used to produce. After release the
    /// same call must succeed.
    #[test]
    fn purge_skips_while_the_in_process_backup_lock_is_held() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-rewind-purge-skip-test-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: locked_env holds the test ENV_LOCK; writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let path = rewound_turns_path();
        let mut seeded = HashMap::new();
        seeded.insert(
            "sess-x".to_string(),
            vec![padded_rewound_record("2026-01-01T00:00:00+00:00", 8)],
        );
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed sidecar");

        let held = REWIND_BACKUP_LOCK.lock();
        SessionStore::purge_rewound_turns_backups(&["sess-x".to_string()]);
        assert!(
            path.exists(),
            "a contended purge must skip and leave the sidecar untouched"
        );
        let still_there: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read sidecar")).expect("parse");
        assert!(
            still_there.contains_key("sess-x"),
            "record survives the skipped purge"
        );
        drop(held);

        SessionStore::purge_rewound_turns_backups(&["sess-x".to_string()]);
        assert!(
            !path.exists(),
            "uncontended purge removes the record (all-empty sidecar is deleted)"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// PR #1025 review P2: a pretty rewrite over surviving LEGACY records
    /// must keep them compact — the optional fields stay absent on disk, so a
    /// purge/consume of one small record cannot re-add ~29 bytes to each of
    /// hundreds of surviving legacy entries and push a near-budget map past
    /// the bounded read allowance (the next read used to quarantine the
    /// ENTIRE map, making every unrelated Undo record unreadable).
    #[test]
    fn purge_rewrite_keeps_surviving_legacy_records_compact() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-rewind-legacy-compact-test-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: locked_env holds the test ENV_LOCK; writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        // Legacy shape: only the fields the oldest writer produced (no
        // preRestoreCheckpointId / truncatedRevision / keptMessageCount).
        let legacy = r#"{
  "sess-keep": [
    {
      "rewoundAt": "2026-01-01T00:00:00+00:00",
      "originalRevision": "legacy-rev",
      "keptTurns": 2,
      "removedMessages": []
    }
  ],
  "sess-drop": [
    {
      "rewoundAt": "2026-01-02T00:00:00+00:00",
      "originalRevision": "legacy-rev-2",
      "keptTurns": 1,
      "removedMessages": []
    }
  ]
}"#;
        std::fs::write(&path, legacy).expect("seed legacy sidecar");

        SessionStore::purge_rewound_turns_backups(&["sess-drop".to_string()]);

        let bytes = std::fs::read(&path).expect("sidecar survives with sess-keep");
        let text = String::from_utf8(bytes).expect("utf8 rewrite");
        assert!(
            text.contains("sess-keep"),
            "the surviving legacy record stays"
        );
        assert!(
            !text.contains("keptMessageCount")
                && !text.contains("truncatedRevision")
                && !text.contains("preRestoreCheckpointId"),
            "the rewrite must keep legacy records compact (no re-added default fields):\n{text}"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// PR #1025 review P2: every rewrite re-checks the bounded read cap and
    /// refuses a payload past it — landing an unreadable map would make the
    /// next read quarantine the whole sidecar. The refusal keeps the current
    /// file (a shrinking rewrite that would over-cap keeps its stale entry:
    /// the documented orphaned-entry worst case, never a data loss).
    #[test]
    fn rewrite_refuses_a_payload_past_the_bounded_read_cap() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-rewind-read-cap-test-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: locked_env holds the test ENV_LOCK; writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let mut seeded = HashMap::new();
        seeded.insert(
            "sess-a".to_string(),
            vec![padded_rewound_record("2026-01-01T00:00:00+00:00", 8)],
        );
        let seeded_bytes = serde_json::to_vec_pretty(&seeded).expect("serialize seed");
        std::fs::write(&path, &seeded_bytes).expect("seed sidecar");

        let mut over = HashMap::new();
        over.insert(
            "sess-big".to_string(),
            vec![padded_rewound_record(
                "2026-01-02T00:00:00+00:00",
                REWIND_SIDECAR_READ_CAP as usize,
            )],
        );
        let error = persist_rewound_turns_map(&over).expect_err("over-cap rewrite must refuse");
        assert!(
            error.to_string().contains("可读上限"),
            "错误需说明可读上限: {error:#}"
        );
        assert_eq!(
            std::fs::read(&path).expect("existing sidecar untouched"),
            seeded_bytes,
            "the refusal keeps the current file and its records"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Round-41 review M2: the cross-process rewind lock is a real exclusive
    /// flock at the documented sibling path. `flock(2)` conflicts between two
    /// open file descriptions even within one process, so while the guard is
    /// held a second opener's `try_lock` must fail with `WouldBlock` —
    /// exactly what a second process's blocking acquire would meet — and
    /// dropping the guard must let the peer in.
    #[test]
    fn rewound_turns_lock_is_an_exclusive_cross_process_flock() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-rewind-lock-test-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: locked_env holds the test ENV_LOCK; writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        let guard = lock_rewound_turns_file().expect("first acquire");
        let lock_path = rewound_turns_path().with_extension("json.lock");
        assert!(
            lock_path.exists(),
            "the flock's sibling file is created: {}",
            lock_path.display()
        );

        let second = std::fs::OpenOptions::new()
            .write(true)
            .open(&lock_path)
            .expect("second opener");
        match second.try_lock() {
            // `WouldBlock` is exactly the flock conflict the held guard
            // must produce.
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(error)) => {
                panic!("unexpected lock error: {error}")
            }
            Ok(()) => panic!("the first guard must hold an exclusive flock"),
        }
        drop(guard);
        second.try_lock().expect("released guard lets the peer in");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 行为牙（limits-audit review P2）：编排命令持操作级准入 flock 直调
    /// locked 变体必须成功——locked 变体不得重复取该 flock（同进程第二个
    /// open file description 的 flock 必冲突，重复取锁 = 自我 10s 超时），
    /// 也不得与进程内 REWIND_BACKUP_LOCK 死锁。备份记录照常入 sidecar。
    #[test]
    fn locked_truncate_runs_under_a_held_admission_lock() {
        let (_lock, _env, tmp) = isolated_home();
        let admission = lock_rewound_turns_file().expect("admission flock");
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        store
            .update_messages(
                &id,
                vec![
                    test_message("user", "第一轮".into()),
                    test_message("assistant", "答一".into()),
                    test_message("user", "第二轮".into()),
                    test_message("assistant", "答二".into()),
                ],
            )
            .expect("seed");
        let outcome = store
            .truncate_to_user_turn_locked(&id, 1, None, &admission)
            .expect(
                "the locked variant must run under the held admission lock without re-acquiring it",
            );
        assert_eq!(outcome.rewound_turns, 1);
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("read")
                .is_some(),
            "the backup record landed in the sidecar while the admission flock was held"
        );
        drop(admission);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 行为牙（limits-audit review P2）：另一位写方持准入 flock 时，公开
    /// truncate（自取锁路径）必须停在准入锁上——持锁期间无法通过截断落点，
    /// 释放后同一调用成功。这正是「持准入锁的回退期间，另一位写方无法在
    /// 预检与落点之间穿过」的进程内镜像（跨进程行为由 flock 语义与上面的
    /// 独占性测试共同保证）。下界采样点（600ms）远小于 10s 有界等待——
    /// worker 若未停驻只可能已经成功，断言即红。
    #[test]
    fn public_truncate_parks_while_a_peer_holds_the_admission_lock() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        store
            .update_messages(
                &id,
                vec![
                    test_message("user", "第一轮".into()),
                    test_message("assistant", "答一".into()),
                    test_message("user", "第二轮".into()),
                    test_message("assistant", "答二".into()),
                ],
            )
            .expect("seed");
        let peer = lock_rewound_turns_file().expect("peer admission flock");
        let worker = {
            let store = store.clone();
            let id = id.clone();
            std::thread::spawn(move || store.truncate_to_user_turn(&id, 1, None))
        };
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(
            !worker.is_finished(),
            "the public truncate must be parked on the peer's admission flock (its only other exit before 10s is success, which would mean the flock was not taken)"
        );
        drop(peer);
        let outcome = worker
            .join()
            .expect("no panic")
            .expect("truncate succeeds once the peer releases the admission lock");
        assert_eq!(outcome.rewound_turns, 1);
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("read")
                .is_some(),
            "the parked truncate committed its backup after the release"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 契约钉（limits-audit review P2）：locked 变体存在、签名接受准入
    /// guard、RMW 段保留进程内 REWIND_BACKUP_LOCK，且绝不重复取跨进程
    /// flock——重复取锁是自我 10s 超时（同进程第二个 open file description
    /// 必冲突），也是编排命令持锁直调时的死锁回归。切片从 locked 变体签名
    /// 起、到下一个 pub fn 止，不含自取锁的公开包装。
    #[test]
    fn locked_truncate_variant_never_reacquires_the_flock() {
        let source = include_str!("rewind.rs");
        let start = source
            .find("pub fn truncate_to_user_turn_locked")
            .expect("the locked variant must exist");
        let end = source[start..]
            .find("pub fn latest_rewound_turns_record")
            .expect("the next public fn must exist");
        let body = &source[start..start + end];
        assert!(
            body.contains("_admission: &std::fs::File"),
            "the locked variant must receive the caller-held admission guard"
        );
        assert!(
            body.contains("REWIND_BACKUP_LOCK.lock()"),
            "the sidecar RMW segment must keep the in-process backup mutex"
        );
        assert!(
            !body.contains("lock_rewound_turns_file()"),
            "the locked variant must never re-acquire the cross-process flock (same-process second descriptor conflicts = self-timeout under the held admission lock)"
        );
    }

    /// 契约钉（limits-audit review P2，undo 方向）：restore 的 locked 变体
    /// 与 truncate 的 locked 变体同一纪律——接受调用方持有的准入 guard、保留
    /// 进程内 REWIND_BACKUP_LOCK、绝不重复取跨进程 flock（自取 = 自我 10s
    /// 超时 = 持准入锁的编排命令死锁）。切片从 locked 变体签名起到 purge
    /// 为止（覆盖两段 sidecar 访问：读取段与消费段）。
    #[test]
    fn locked_restore_variant_never_reacquires_the_flock() {
        let source = include_str!("rewind.rs");
        let start = source
            .find("pub fn restore_rewound_turns_locked")
            .expect("the locked restore variant must exist");
        let end = source[start..]
            .find("pub(crate) fn purge_rewound_turns_backups")
            .expect("the slice end marker must exist");
        let body = &source[start..start + end];
        assert!(
            body.contains("_admission: &std::fs::File"),
            "the locked restore variant must receive the caller-held admission guard"
        );
        assert!(
            body.contains("REWIND_BACKUP_LOCK.lock()"),
            "both sidecar segments must keep the in-process backup mutex"
        );
        assert!(
            !body.contains("lock_rewound_turns_file()"),
            "the locked restore variant must never re-acquire the cross-process flock (same-process second descriptor conflicts = self-timeout under the held admission lock)"
        );
    }

    /// 行为牙（limits-audit review P2，undo 方向）：编排命令持操作级准入
    /// flock 直调 restore 的 locked 变体必须成功——不得重复取该 flock，也
    /// 不得与进程内 REWIND_BACKUP_LOCK 死锁。反悔照常：消息回到截断前、
    /// 记录按复合身份消费。
    #[test]
    fn locked_restore_runs_under_a_held_admission_lock() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        store
            .update_messages(
                &id,
                vec![
                    test_message("user", "第一轮".into()),
                    test_message("assistant", "答一".into()),
                    test_message("user", "第二轮".into()),
                    test_message("assistant", "答二".into()),
                ],
            )
            .expect("seed");
        store
            .truncate_to_user_turn(&id, 1, None)
            .expect("seed the rewind backup record");
        let admission = lock_rewound_turns_file().expect("admission flock");
        let restored = store.restore_rewound_turns_locked(&id, &admission).expect(
            "the locked restore must run under the held admission lock without re-acquiring it",
        );
        assert_eq!(restored, 2);
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("read")
                .is_none(),
            "the consumed record must leave no undoable rewind behind"
        );
        drop(admission);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 行为牙（limits-audit review P2，undo 方向）：另一位写方持准入 flock
    /// 时，公开 restore（自取锁路径）必须停在准入锁上——等待期间 transcript
    /// 原样、不消费记录，释放后同一调用成功。这正是「反悔编排先取准入锁」
    /// 要消灭的形态在 store 层的镜像：旧序里这段等待发生在代码已反悔之后。
    /// 下界采样点（600ms）远小于 10s 有界等待——worker 若未停驻只可能已经
    /// 成功，断言即红。
    #[test]
    fn public_restore_parks_while_a_peer_holds_the_admission_lock() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        store
            .update_messages(
                &id,
                vec![
                    test_message("user", "第一轮".into()),
                    test_message("assistant", "答一".into()),
                    test_message("user", "第二轮".into()),
                    test_message("assistant", "答二".into()),
                ],
            )
            .expect("seed");
        store
            .truncate_to_user_turn(&id, 1, None)
            .expect("seed the rewind backup record");
        let peer = lock_rewound_turns_file().expect("peer admission flock");
        let worker = {
            let store = store.clone();
            let id = id.clone();
            std::thread::spawn(move || store.restore_rewound_turns(&id))
        };
        std::thread::sleep(std::time::Duration::from_millis(600));
        assert!(
            !worker.is_finished(),
            "the public restore must be parked on the peer's admission flock (its only other exit before 10s is success, which would mean the flock was not taken)"
        );
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("read")
                .is_some(),
            "a parked restore must not consume the record (nothing changes while waiting)"
        );
        drop(peer);
        let restored = worker
            .join()
            .expect("no panic")
            .expect("restore succeeds once the peer releases the admission lock");
        assert_eq!(restored, 2);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 隔离家目录 + 已启动 store 的测试夹具（r18 评审：precheck 的行为
    /// 牙——此前只有装配位置钉，改值/删检查全绿穿过）。返回序沿用
    /// `locked_env` 的 `(lock, env, …)` 契约：元组绑定按声明逆序 drop，
    /// `env` 因此在 `lock` 仍持有时恢复——env/lock 反序会让
    /// `EnvRestore::drop` 在锁外改 PINVOU3_HOME，另一个持锁测试装好的
    /// 家目录会被旧的恢复值覆盖（review P2：drop-order 隔离缺陷）。
    fn isolated_home() -> (
        std::sync::MutexGuard<'static, ()>,
        crate::platform::test_support::EnvRestore,
        std::path::PathBuf,
    ) {
        let (lock, env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-rewind-precheck-test-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: locked_env holds the test ENV_LOCK; writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        (lock, env, tmp)
    }

    fn test_message(role: &str, text: String) -> Message {
        Message {
            role: role.into(),
            content: vec![deepseek_tui::models::ContentBlock::Text {
                text,
                cache_control: None,
            }],
        }
    }

    /// 行为牙 A（r18 评审 MINOR-1）：预检必须复现权威落点的单条上限拒绝
    /// ——尾部超过 8 MiB 的回退在预检处如实报错、transcript 原样、不落任何
    /// 备份记录。删掉预检内的 per-record 检查会让本测试红。
    #[test]
    fn precheck_refuses_an_oversized_tail_before_any_disk_change() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        // 纯 ASCII 的超大尾部（>8 MiB），两轮对话保证 keep_turns=1 有可截面。
        let messages = vec![
            test_message("user", "第一轮".into()),
            test_message("assistant", "答一".into()),
            test_message("user", "第二轮".into()),
            test_message("assistant", "x".repeat(8_600_000)),
        ];
        store.update_messages(&id, messages.clone()).expect("seed");
        let error = store
            .precheck_rewind_truncate(&id, 1)
            .err()
            .expect("an oversized tail must be refused by the precheck");
        let detail = format!("{error:#}");
        assert!(
            detail.contains("单条上限"),
            "the precheck refusal must name the per-record cap, got: {detail}"
        );
        assert_eq!(
            store.load(&id).expect("load").messages,
            messages,
            "a refused precheck must leave the transcript byte-identical"
        );
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("read")
                .is_none(),
            "a refused precheck must not stage a backup record"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 行为牙 B（r18 评审 MINOR-1）：预算投影拒绝——侧车被五条不可淘汰的
    /// 单记录会话（每会话仅一条，淘汰只发生在多记录会话）填到预算线上，
    /// 新记录本身远低于单条上限，投影入簿仍超 32 MiB 预算 → 预检提前如实
    /// 拒绝。删掉预检内的 enforce 调用或换成算术加法都会让本测试红；控制
    /// 组（删除侧车后同一调用成功）保证只有预算逻辑能转红。
    #[test]
    fn precheck_refuses_when_the_projected_map_exceeds_the_budget() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        // Four single-record sessions fill the map: ~7.9 MB serialized each ×4
        // ≈ 31.6 MB, below the sidecar read cap (32 MiB + 4 KiB headroom), but
        // adding this ~2.5 MB new record pushes the projected map past the
        // 32 MiB budget (33_554_432); each record is itself under the 8 MiB
        // per-record cap. The sidecar must be readable within bounds so the
        // refusal genuinely happens at the projection-budget check rather than
        // at the read cap.
        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let mut seeded = HashMap::new();
        for i in 0..4usize {
            seeded.insert(
                format!("sess-fill-{i}"),
                vec![padded_rewound_record(
                    &format!("2026-01-{:02}T00:00:00+00:00", i + 1),
                    7_900_000,
                )],
            );
            // 填充会话必须是活会话（JSON 存在）：limits-audit review P2 起，
            // 预算投影前会回收已确认孤儿（JSON 不在的会话），侧车里的纯
            // 死记录会被自愈清掉，预算拒绝不再成立——本测试钉的是「活会话
            // 挤爆预算」的拒绝边界，故每个填充会话落一个真实记录文件。
            std::fs::write(
                crate::platform::paths::sessions_root().join(format!("sess-fill-{i}.json")),
                b"{}",
            )
            .expect("seed fill session record");
        }
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed sidecar");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let messages = vec![
            test_message("user", "第一轮".into()),
            test_message("assistant", "答一".into()),
            test_message("user", "第二轮".into()),
            test_message("assistant", "答二".repeat(1_000_000)),
        ];
        store.update_messages(&id, messages.clone()).expect("seed");
        let error = store
            .precheck_rewind_truncate(&id, 1)
            .err()
            .expect("a projected-over-budget precheck must be refused");
        let detail = format!("{error:#}");
        assert!(
            detail.contains("预算不足"),
            "the refusal must name the budget, got: {detail}"
        );
        assert_eq!(
            store.load(&id).expect("load").messages,
            messages,
            "a refused precheck must leave the transcript byte-identical"
        );
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("read")
                .is_none(),
            "a refused precheck must not stage a backup record"
        );
        // 控制组：侧车清空后同一调用必须成功——证明拒绝确实来自投影预算。
        std::fs::remove_file(&path).expect("remove sidecar");
        store
            .precheck_rewind_truncate(&id, 1)
            .expect("without the seeded sidecar the same precheck succeeds");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Bounded-read tooth (review fix): an oversized sidecar is quarantined
    /// at the read cap before serde allocates an unbounded map, so it can
    /// never globally lock out rewind/undo; the evidence is preserved and the
    /// next truncate rebuilds a valid sidecar.
    #[test]
    fn oversized_sidecar_is_quarantined_and_rewind_recovers() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let file = std::fs::File::create(&path).expect("create oversized sidecar");
        file.set_len(REWIND_SIDECAR_READ_CAP + 1)
            .expect("size oversized sidecar");
        drop(file);
        assert!(
            store
                .rewound_turns_records("sess-any")
                .expect("an oversized sidecar must not lock out reads")
                .is_empty(),
            "the unusable sidecar reads as empty"
        );
        assert!(
            !path.exists(),
            "the oversized sidecar must be quarantined away from the active path"
        );
        let evidence = std::fs::read_dir(crate::platform::paths::sessions_root())
            .expect("list sessions root")
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("_rewound_turns.json.corrupt-")
            });
        assert!(
            evidence,
            "quarantine evidence must be preserved beside the sidecar"
        );

        // Recovery: precheck + authoritative truncate work again and write a
        // fresh sidecar containing only the new record.
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        store
            .update_messages(
                &id,
                vec![
                    test_message("user", "第一轮".into()),
                    test_message("assistant", "答一".into()),
                    test_message("user", "第二轮".into()),
                    test_message("assistant", "答二".into()),
                ],
            )
            .expect("seed");
        store
            .precheck_rewind_truncate(&id, 1)
            .expect("precheck recovers after the oversized sidecar is quarantined");
        let outcome = store
            .truncate_to_user_turn(&id, 1, None)
            .expect("truncate recovers after the oversized sidecar is quarantined");
        assert_eq!(outcome.rewound_turns, 1);
        let persisted: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read rebuilt sidecar"))
                .expect("parse rebuilt sidecar");
        assert_eq!(persisted.get(&id).map(Vec::len), Some(1));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Purge must be able to discard an unusable oversized sidecar instead of
    /// failing with the same error on every session deletion forever.
    #[test]
    fn purge_discards_an_oversized_sidecar() {
        let (_lock, _env, tmp) = isolated_home();
        let _store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let file = std::fs::File::create(&path).expect("create oversized sidecar");
        file.set_len(REWIND_SIDECAR_READ_CAP + 1)
            .expect("size oversized sidecar");
        drop(file);
        SessionStore::purge_rewound_turns_backups(&["sess-x".to_string()]);
        assert!(
            !path.exists(),
            "purge must leave no active oversized sidecar behind"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Review P2 regression: a FAILED purge rewrite must not discard the
    /// whole shared sidecar. The map loads fine and only the removed session
    /// is filtered; the atomic writer failing leaves the valid original
    /// intact, so other sessions' Undo history must survive (the old common
    /// error arm unlinked the active path and lost unrelated records).
    #[cfg(unix)]
    #[test]
    fn purge_rewrite_failure_preserves_unrelated_undo_records() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, tmp) = isolated_home();
        let _store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let path = rewound_turns_path();
        let parent = path
            .parent()
            .expect("sessions root has a parent")
            .to_path_buf();
        std::fs::create_dir_all(&parent).expect("create sessions root");
        let mut seeded = HashMap::new();
        seeded.insert(
            "sess-doomed".to_string(),
            vec![padded_rewound_record("2026-01-01T00:00:00+00:00", 8)],
        );
        seeded.insert(
            "sess-other".to_string(),
            vec![padded_rewound_record("2026-01-01T00:01:00+00:00", 8)],
        );
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed sidecar");

        let original_mode = std::fs::metadata(&parent).unwrap().permissions().mode();
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o555))
            .expect("read-only sessions dir");
        let fault_induced = std::fs::write(parent.join(".purge-fault-probe"), b"x").is_err();
        SessionStore::purge_rewound_turns_backups(&["sess-doomed".to_string()]);
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(original_mode))
            .expect("restore permissions");
        if !fault_induced {
            eprintln!(
                "skipping purge rewrite-fault test: chmod read-only not enforced on this host"
            );
            let _ = std::fs::remove_dir_all(&tmp);
            return;
        }

        assert!(
            path.exists(),
            "a failed rewrite must leave the valid original sidecar intact"
        );
        let persisted: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read sidecar")).expect("parse");
        assert!(
            persisted.contains_key("sess-other"),
            "another session's Undo history must survive a failed purge rewrite"
        );
        assert!(
            persisted.contains_key("sess-doomed"),
            "the failed rewrite leaves the original snapshot as-is (orphaned entry is the documented worst case)"
        );
        // A later purge under a writable dir still removes the record normally.
        SessionStore::purge_rewound_turns_backups(&["sess-doomed".to_string()]);
        let persisted: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read sidecar")).expect("parse");
        assert!(
            !persisted.contains_key("sess-doomed") && persisted.contains_key("sess-other"),
            "the later healthy purge removes only the doomed session"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Review P2 regression: an UNCLASSIFIED read refusal (e.g. an
    /// unreadable sidecar whose directory is writable) must NOT unlink the
    /// shared sidecar. The old common-error arm removed the whole file on
    /// any load-or-persist error, discarding unrelated sessions' Undo
    /// records without a preserved copy; only positively classified
    /// corrupt/oversized input (quarantined inside the loader) is recovered.
    #[cfg(unix)]
    #[test]
    fn purge_unclassified_read_refusal_keeps_sidecar_intact() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, tmp) = isolated_home();
        let _store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let mut seeded = HashMap::new();
        seeded.insert(
            "sess-doomed".to_string(),
            vec![padded_rewound_record("2026-01-01T00:00:00+00:00", 8)],
        );
        seeded.insert(
            "sess-other".to_string(),
            vec![padded_rewound_record("2026-01-01T00:01:00+00:00", 8)],
        );
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed sidecar");
        let original_mode = std::fs::metadata(&path).unwrap().permissions().mode();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000))
            .expect("make sidecar unreadable");
        let fault_induced = std::fs::read(&path).is_err();
        SessionStore::purge_rewound_turns_backups(&["sess-doomed".to_string()]);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(original_mode))
            .expect("restore permissions");
        if !fault_induced {
            eprintln!(
                "skipping unclassified read-refusal test: chmod 0o000 not enforced on this host"
            );
            let _ = std::fs::remove_dir_all(&tmp);
            return;
        }
        assert!(
            path.exists(),
            "an unclassified read refusal must keep the shared sidecar intact"
        );
        let persisted: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read sidecar")).expect("parse");
        assert!(
            persisted.contains_key("sess-other"),
            "unrelated Undo records must survive an unclassified read refusal"
        );
        // Positively classified corrupt content (quarantined inside the
        // loader) still leaves no active sidecar behind.
        std::fs::write(&path, b"{not json").expect("write corrupt sidecar");
        SessionStore::purge_rewound_turns_backups(&["sess-x".to_string()]);
        assert!(
            !path.exists(),
            "corrupt sidecar is quarantined by the loader and leaves no active file"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Exact-cap boundary: the shared append helper accepts exactly
    /// MAX_REWIND_BACKUPS_PER_SESSION records and drops the oldest only on
    /// the one-over push.
    #[test]
    fn append_rewound_record_capped_keeps_exact_cap_and_drops_oldest_overflow() {
        let mut records: Vec<RewoundTurnsRecord> = (0..MAX_REWIND_BACKUPS_PER_SESSION - 1)
            .map(|i| padded_rewound_record(&format!("2026-01-01T00:00:{i:02}+00:00"), 4))
            .collect();
        let first = records[0].rewound_at.clone();
        append_rewound_record_capped(
            &mut records,
            padded_rewound_record("2026-01-01T00:01:00+00:00", 4),
        );
        assert_eq!(records.len(), MAX_REWIND_BACKUPS_PER_SESSION);
        assert_eq!(records[0].rewound_at, first, "exact cap keeps the oldest");
        append_rewound_record_capped(
            &mut records,
            padded_rewound_record("2026-01-01T00:02:00+00:00", 4),
        );
        assert_eq!(records.len(), MAX_REWIND_BACKUPS_PER_SESSION);
        assert_ne!(records[0].rewound_at, first, "overflow drops the oldest");
        assert_eq!(
            records.last().expect("newest").rewound_at,
            "2026-01-01T00:02:00+00:00"
        );
    }

    /// 行为牙（limits-audit review P2，删除会话配额泄漏）：purge 在删除提交
    /// 之后被锁竞争跳过时，死会话的备份记录成为永久孤儿并钉死全局预算（各
    /// 会话最后一条永不淘汰，且淘汰池从不核对 key 存活性）。唯一增长点的
    /// 两个预算调用点（预检投影 + truncate RMW）必须在同一锁窗口内按
    /// `durable_session_record_is_absent`（fail-closed）回收孤儿：回收后
    /// 预检与回退都成功，孤儿条目随本次写盘落盘消失（自愈），活会话记录
    /// 原样保留。修复前：孤儿钉死预算 → 预检与 truncate 双双被拒（红）。
    #[test]
    fn orphan_records_are_reclaimed_under_budget_pressure() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        // 四条死会话记录（~7.9MB ×4 ≈ 31.6MB，单条低于 8MiB 上限；对应
        // 「purge 被跳过」的删除会话——`<home>/sessions/<id>.json` 不建）
        // + 一条活会话小记录。孤儿钉死预算：新记录一入即超 32MiB。
        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let mut seeded = HashMap::new();
        for i in 0..4usize {
            seeded.insert(
                format!("sess-dead-{i}"),
                vec![padded_rewound_record(
                    &format!("2026-01-{:02}T00:00:00+00:00", i + 1),
                    7_900_000,
                )],
            );
        }
        // 活会话：真实 JSON 存在（durable_session_record_is_absent = false），
        // 其唯一 Undo 凭据不得被回收。
        let live = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create live session");
        let live_id = live.metadata.id.clone();
        seeded.insert(
            live_id.clone(),
            vec![padded_rewound_record("2026-02-01T00:00:00+00:00", 8)],
        );
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed sidecar");
        // 被回退的会话：两轮对话、尾部 ~2.2MB（预检与 truncate 的真实记录）。
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create target session");
        let id = session.metadata.id.clone();
        let messages = vec![
            test_message("user", "第一轮".into()),
            test_message("assistant", "答一".into()),
            test_message("user", "第二轮".into()),
            test_message("assistant", "x".repeat(2_200_000)),
        ];
        store.update_messages(&id, messages.clone()).expect("seed");

        // 预检投影必须先回收孤儿（否则预检比可自愈的权威落点更严，回退仍
        // 被拒在第一步）。修复前：投影超预算被拒（红）。
        store
            .precheck_rewind_truncate(&id, 1)
            .expect("the precheck must reclaim confirmed-orphan records before its projection");
        // 权威落点：RMW 段同一锁窗口内回收，回退成功；回收随本次写盘落盘。
        let outcome = store
            .truncate_to_user_turn(&id, 1, None)
            .expect("orphan reclamation must free the budget so a valid rewind succeeds");
        assert_eq!(outcome.rewound_turns, 1);

        // sidecar 落盘态 == 内存态：死会话条目消失（自愈），活会话最后一条
        // 原样保留，本次回退记录入簿。
        let persisted: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read sidecar")).expect("parse");
        for i in 0..4usize {
            assert!(
                !persisted.contains_key(&format!("sess-dead-{i}")),
                "the confirmed-orphan record must be reclaimed and not persisted"
            );
        }
        assert_eq!(
            persisted.get(&live_id).map(Vec::len),
            Some(1),
            "the live session's only Undo record must survive the reclaim"
        );
        assert_eq!(
            persisted
                .get(&live_id)
                .and_then(|records| records.first())
                .map(|record| record.rewound_at.as_str()),
            Some("2026-02-01T00:00:00+00:00"),
            "the surviving live record is byte-identical to the seed"
        );
        assert_eq!(
            persisted.get(&id).map(Vec::len),
            Some(1),
            "the just-written backup record is present"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Review fix: the precheck projection and the authoritative truncate RMW
    /// share the same per-session cap trim helper, so the projection cannot
    /// over-count records truncate will evict.
    #[test]
    fn precheck_and_truncate_share_the_per_session_cap_trim() {
        let source = include_str!("rewind.rs");
        let start = source
            .find("pub fn precheck_rewind_truncate")
            .expect("precheck must exist");
        let end = source[start..]
            .find("pub fn truncate_to_user_turn")
            .expect("precheck slice end must exist");
        let pre = &source[start..start + end];
        assert!(
            pre.contains("append_rewound_record_capped(") && !pre.contains("records.drain("),
            "the precheck projection must route through the shared cap trim"
        );
        let locked_start = source
            .find("pub fn truncate_to_user_turn_locked")
            .expect("locked truncate must exist");
        let locked_end = source[locked_start..]
            .find("pub fn latest_rewound_turns_record")
            .expect("locked truncate slice end must exist");
        let locked = &source[locked_start..locked_start + locked_end];
        assert!(
            locked.contains("append_rewound_record_capped(") && !locked.contains("records.drain("),
            "the authoritative truncate must route through the same cap trim"
        );
    }

    /// 行为牙（limits-audit review P2）：回收只动「已确认孤儿」——活会话
    /// （JSON 在）与不可判定会话（corrupt JSON、非法 id，fail-closed 视为
    /// 存在）的记录在任何情况下都不得被回收。回收面过宽会把活会话唯一的
    /// Undo 凭据静默抹掉。
    #[test]
    fn live_and_unverifiable_session_records_survive_the_reclaim() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let path = rewound_turns_path();
        std::fs::create_dir_all(path.parent().expect("sessions root has a parent"))
            .expect("create sessions root");
        let live = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create live session");
        let live_id = live.metadata.id.clone();
        let corrupt_id = "sess-corrupt".to_string();
        // corrupt JSON：文件存在（metadata 命中）→ 不算孤儿（review #463
        // 语义：解析失败不是删除）。
        std::fs::write(
            crate::platform::paths::sessions_root().join(format!("{corrupt_id}.json")),
            b"{not json",
        )
        .expect("seed corrupt session record");
        let mut seeded = HashMap::new();
        seeded.insert(
            live_id.clone(),
            vec![padded_rewound_record("2026-02-01T00:00:00+00:00", 8)],
        );
        seeded.insert(
            corrupt_id.clone(),
            vec![padded_rewound_record("2026-02-02T00:00:00+00:00", 8)],
        );
        // 非法 id（charset 拒绝）→ fail-closed 视为存在 → 记录保留。
        seeded.insert(
            "bad/id".to_string(),
            vec![padded_rewound_record("2026-02-03T00:00:00+00:00", 8)],
        );
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed sidecar");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create target session");
        let id = session.metadata.id.clone();
        store
            .update_messages(
                &id,
                vec![
                    test_message("user", "第一轮".into()),
                    test_message("assistant", "答一".into()),
                    test_message("user", "第二轮".into()),
                    test_message("assistant", "答二".into()),
                ],
            )
            .expect("seed");
        store
            .truncate_to_user_turn(&id, 1, None)
            .expect("a live-only sidecar never trips the reclaim");
        let persisted: HashMap<String, Vec<RewoundTurnsRecord>> =
            serde_json::from_slice(&std::fs::read(&path).expect("read sidecar")).expect("parse");
        assert_eq!(
            persisted.get(&live_id).map(Vec::len),
            Some(1),
            "the live session's record must survive"
        );
        assert_eq!(
            persisted.get(&corrupt_id).map(Vec::len),
            Some(1),
            "a corrupt JSON session is not a confirmed orphan (fail-closed)"
        );
        assert_eq!(
            persisted.get("bad/id").map(Vec::len),
            Some(1),
            "an invalid id must be treated as present (fail-closed)"
        );
        assert_eq!(
            persisted.get(&id).map(Vec::len),
            Some(1),
            "the just-written backup record is present"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// 契约钉（limits-audit review P2）：预检投影段与 truncate RMW 段都必须
    /// 在预算执行之前调用孤儿回收——缺任何一处，该路径要么比可自愈的权威
    /// 落点更严（预检：回退被拒在第一步），要么让孤儿继续钉死预算
    /// （truncate：自愈失效）。与 m6 接线钉同一 scoped-scan 风格。
    #[test]
    fn orphan_reclaim_is_wired_before_both_budget_enforcements() {
        let source = include_str!("rewind.rs");
        // truncate RMW 段：locked 变体 → latest_rewound_turns_record。
        let locked_start = source
            .find("pub fn truncate_to_user_turn_locked")
            .expect("the locked truncate variant must exist");
        let locked_end = source[locked_start..]
            .find("pub fn latest_rewound_turns_record")
            .expect("the locked slice end marker must exist");
        let locked = &source[locked_start..locked_start + locked_end];
        let reclaim = locked
            .find("reclaim_orphan_rewound_entries")
            .expect("the truncate RMW segment must reclaim orphan records");
        let enforce = locked
            .find("enforce_rewound_map_budget(&mut backups")
            .expect("the truncate budget enforcement must stay wired");
        assert!(
            reclaim < enforce,
            "the truncate RMW must reclaim confirmed orphans BEFORE the budget runs (reclaiming after the refusal heals nothing)"
        );
        // 预检投影段：precheck → 公开 truncate 包装。
        let pre_start = source
            .find("pub fn precheck_rewind_truncate")
            .expect("the precheck must exist");
        let pre_end = source[pre_start..]
            .find("pub fn truncate_to_user_turn")
            .expect("the precheck slice end marker must exist");
        let pre = &source[pre_start..pre_start + pre_end];
        let reclaim = pre
            .find("reclaim_orphan_rewound_entries")
            .expect("the precheck projection must reclaim orphan records");
        let enforce = pre
            .find("enforce_rewound_map_budget(&mut projected")
            .expect("the precheck budget enforcement must stay wired");
        assert!(
            reclaim < enforce,
            "the precheck projection must reclaim confirmed orphans BEFORE its budget runs (otherwise the precheck is stricter than the self-healing authoritative landing)"
        );
    }
    #[test]
    fn admission_lock_timeout_message_reports_busy_peer_and_retry() {
        assert_eq!(
            REWIND_ADMISSION_LOCK_WAIT,
            std::time::Duration::from_secs(180),
            "orchestrator admission budget must cover workspace restore holds"
        );
        let (_lock, _env, tmp) = isolated_home();
        let peer = lock_rewound_turns_file().expect("first lock holder");

        let started = std::time::Instant::now();
        let admission_err =
            lock_rewound_turns_file_with_wait(std::time::Duration::from_millis(50), true)
                .expect_err("admission wait must time out while peer holds flock");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "short injected wait budget must return promptly"
        );
        let detail = format!("{admission_err:#}");
        assert!(
            detail.contains("回退准入锁超时")
                && detail.contains("工作区恢复或截断")
                && detail.contains("请稍后重试"),
            "admission timeout must explain peer restore/truncate work and retry guidance: {detail}"
        );
        assert!(
            !detail.contains("可能已挂起"),
            "admission timeout must not assert the peer is hung without basis: {detail}"
        );

        let sidecar_err =
            lock_rewound_turns_file_with_wait(std::time::Duration::from_millis(50), false)
                .expect_err("sidecar RMW wait must also time out");
        assert!(
            format!("{sidecar_err:#}").contains("等待回退备份锁超时"),
            "10s sidecar RMW lock text stays distinct"
        );

        drop(peer);
        let admission = lock_rewind_admission().expect("acquires once peer releases");
        drop(admission);
        let _ = std::fs::remove_dir_all(&tmp);
    }
    #[cfg(unix)]
    #[test]
    fn locked_precheck_refuses_unquarantinable_oversized_sidecar_before_landing() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let messages = vec![
            test_message("user", "turn one".into()),
            test_message("assistant", "answer one".into()),
            test_message("user", "turn two".into()),
            test_message("assistant", "answer two".into()),
        ];
        store
            .update_messages(&id, messages.clone())
            .expect("seed messages");

        let sidecar = rewound_turns_path();
        let sessions_dir = sidecar.parent().expect("sessions dir").to_path_buf();
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let mut bytes = serde_json::to_vec(&serde_json::json!({})).unwrap();
        bytes.resize((REWIND_SIDECAR_READ_CAP + 1024) as usize, b' ');
        std::fs::write(&sidecar, &bytes).unwrap();

        let admission = lock_rewind_admission().expect("admission flock");
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o555))
            .expect("chmod 0o555 sessions dir");
        let fault_induced =
            std::fs::write(sessions_dir.join(".oversized-quarantine-fault-probe"), b"x").is_err();
        let precheck_err = if fault_induced {
            Some(
                store
                    .precheck_rewind_truncate_locked(&id, 1, &admission)
                    .err()
                    .map(|error| format!("{error:#}")),
            )
        } else {
            None
        };
        let landing_err = if fault_induced {
            Some(
                store
                    .truncate_to_user_turn_locked(&id, 1, None, &admission)
                    .err()
                    .map(|error| format!("{error:#}")),
            )
        } else {
            None
        };
        let reader_err = if fault_induced {
            Some(
                store
                    .rewound_turns_records_under_admission(&id)
                    .err()
                    .map(|error| format!("{error:#}")),
            )
        } else {
            None
        };
        // Restore permissions BEFORE asserting or dropping env/temp state.
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o755))
            .expect("restore sessions dir permissions");
        drop(admission);
        if !fault_induced {
            eprintln!(
                "skipping oversized quarantine-failure test: chmod read-only not enforced on this host"
            );
            let _ = std::fs::remove_dir_all(&tmp);
            return;
        }

        let precheck_msg = precheck_err
            .expect("fault_induced branch")
            .expect("locked precheck must refuse unquarantinable oversized sidecar");
        let landing_msg = landing_err
            .expect("fault_induced branch")
            .expect("landing must refuse the same sidecar");
        let reader_msg = reader_err
            .expect("fault_induced branch")
            .expect("locked reader must refuse the unquarantinable oversized sidecar");
        assert!(
            precheck_msg.contains("读取上限") || precheck_msg.contains("隔离"),
            "precheck error should name cap/quarantine refusal: {precheck_msg}"
        );
        assert!(
            landing_msg.contains("读取上限") || landing_msg.contains("隔离"),
            "landing error should name cap/quarantine refusal: {landing_msg}"
        );
        assert!(
            reader_msg.contains("读取上限") || reader_msg.contains("隔离"),
            "locked reader error should name cap/quarantine refusal: {reader_msg}"
        );
        assert!(
            sidecar.exists(),
            "failed quarantine rename must leave sidecar in place"
        );
        assert_eq!(
            store.load(&id).expect("load").messages,
            messages,
            "refused precheck and landing must leave transcript untouched"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn recheck_after_lock_propagates_reread_errors_without_quarantine_rename() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-recheck-err-test-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let target = tmp.join("real.json");
        std::fs::write(&target, br#"{"s":[]}"#).unwrap();
        let link = tmp.join("sidecar.json");
        symlink(&target, &link).unwrap();
        let parse_err =
            serde_json::from_str::<HashMap<String, Vec<RewoundTurnsRecord>>>("{").unwrap_err();

        let link_result = recheck_after_lock(&link, Some(parse_err));
        assert!(
            link_result.is_err(),
            "symlink ELOOP re-read error must propagate, not quarantine"
        );
        assert!(
            std::fs::symlink_metadata(&link).is_ok(),
            "symlink entry must remain untouched"
        );

        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o000)).unwrap();
        let chmod_err =
            serde_json::from_str::<HashMap<String, Vec<RewoundTurnsRecord>>>("{").unwrap_err();
        let perm_result = recheck_after_lock(&target, Some(chmod_err));
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            perm_result.is_err(),
            "PermissionDenied re-read error must propagate, not quarantine"
        );
        assert!(target.exists(), "file must remain at original path");

        let corrupt_files = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"))
            .count();
        assert_eq!(
            corrupt_files, 0,
            "no .corrupt-* files may be produced on read refusal"
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn non_blocking_lock_helpers_are_tri_state_and_admission_twin() {
        let (_lock, _env, tmp) = isolated_home();
        match try_lock_rewound_turns_file_tri_state() {
            TryLockRewind::Acquired(guard) => {
                match try_lock_rewound_turns_file_tri_state() {
                    TryLockRewind::Contended => {}
                    _ => panic!("second non-blocking attempt must report Contended"),
                }
                assert!(
                    try_lock_rewind_admission().is_none(),
                    "admission twin must report contention as None"
                );
                drop(guard);
            }
            _ => panic!("free lock path must Acquire"),
        }
        assert!(
            try_lock_rewind_admission().is_some(),
            "free admission must acquire via the non-blocking twin"
        );
        let guard = lock_rewound_turns_file().expect("blocking acquire");
        assert!(try_lock_rewind_admission().is_none());
        drop(guard);

        // A lock path that cannot be opened is an Error, never Contended.
        let lock_path = rewound_turns_path().with_extension("json.lock");
        std::fs::remove_file(&lock_path).expect("remove lock file");
        std::fs::create_dir_all(&lock_path).expect("plant a directory at the lock path");
        match try_lock_rewound_turns_file_tri_state() {
            TryLockRewind::Error(_) => {}
            _ => panic!("unopenable lock path must report Error"),
        }
        assert!(
            try_lock_rewind_admission().is_none(),
            "lock-path errors collapse to None for the best-effort admission twin"
        );
        std::fs::remove_dir_all(&lock_path).expect("cleanup lock path directory");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn locked_readers_use_caller_holds_lock_under_held_admission() {
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let sidecar = rewound_turns_path();
        let sessions_dir = sidecar.parent().expect("sessions dir").to_path_buf();
        std::fs::create_dir_all(&sessions_dir).unwrap();
        std::fs::write(&sidecar, b"{not json").unwrap();
        let corrupt_copies = || {
            std::fs::read_dir(&sessions_dir)
                .unwrap()
                .flatten()
                .filter(|entry| entry.file_name().to_string_lossy().contains(".corrupt-"))
                .count()
        };

        let admission = lock_rewind_admission().expect("admission flock");
        // Unlocked readers under a held admission: TryLockAndRecheck's
        // second-fd try_lock self-conflicts, so they answer empty and leave
        // the corrupt sidecar untouched (no quarantine).
        assert!(
            store
                .latest_rewound_turns_record(&id)
                .expect("unlocked read")
                .is_none()
        );
        assert!(
            store
                .rewound_turns_records(&id)
                .expect("unlocked records")
                .is_empty()
        );
        assert!(
            sidecar.exists(),
            "unlocked reader must not quarantine under a held admission flock"
        );
        assert_eq!(corrupt_copies(), 0);

        // Locked readers run the CallerHoldsLock loader: quarantine + empty.
        assert!(
            store
                .latest_rewound_turns_record_under_admission(&id)
                .expect("locked read")
                .is_none()
        );
        assert!(
            !sidecar.exists(),
            "locked reader must quarantine the corrupt sidecar"
        );
        assert_eq!(corrupt_copies(), 1, "quarantine evidence must be preserved");
        assert!(
            store
                .rewound_turns_records_under_admission(&id)
                .expect("locked records")
                .is_empty()
        );

        // Oversized sidecar under held admission: the locked reader
        // quarantines it instead of hiding it behind a self-conflicting lock.
        let mut bytes = serde_json::to_vec(&serde_json::json!({})).unwrap();
        bytes.resize((REWIND_SIDECAR_READ_CAP + 1024) as usize, b' ');
        std::fs::write(&sidecar, &bytes).unwrap();
        assert!(
            store
                .rewound_turns_records_under_admission(&id)
                .expect("locked oversized read")
                .is_empty()
        );
        assert!(
            !sidecar.exists(),
            "locked reader must quarantine an oversized sidecar"
        );
        assert_eq!(
            corrupt_copies(),
            2,
            "oversized quarantine evidence preserved"
        );

        // A valid sidecar still reads back through both locked methods.
        let mut seeded = HashMap::new();
        seeded.insert(
            id.clone(),
            vec![padded_rewound_record("2026-05-01T00:00:00+00:00", 8)],
        );
        std::fs::write(
            &sidecar,
            serde_json::to_vec_pretty(&seeded).expect("serialize seed"),
        )
        .expect("seed valid sidecar");
        let records = store
            .rewound_turns_records_under_admission(&id)
            .expect("valid locked records");
        assert_eq!(records.len(), 1);
        let latest = store
            .latest_rewound_turns_record_under_admission(&id)
            .expect("valid locked latest")
            .expect("record present");
        assert_eq!(latest.rewound_at, "2026-05-01T00:00:00+00:00");
        assert!(
            store
                .rewound_turns_records_under_admission("bad/id")
                .is_err(),
            "locked readers still validate session ids"
        );
        drop(admission);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn locked_precheck_refuses_unquarantinable_corrupt_sidecar_before_landing() {
        use std::os::unix::fs::PermissionsExt;
        let (_lock, _env, tmp) = isolated_home();
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let messages = vec![
            test_message("user", "turn one".into()),
            test_message("assistant", "answer one".into()),
            test_message("user", "turn two".into()),
            test_message("assistant", "answer two".into()),
        ];
        store
            .update_messages(&id, messages.clone())
            .expect("seed messages");

        let sidecar = rewound_turns_path();
        let sessions_dir = sidecar.parent().expect("sessions dir").to_path_buf();
        std::fs::create_dir_all(&sessions_dir).unwrap();
        std::fs::write(&sidecar, b"{not json").unwrap();

        let admission = lock_rewind_admission().expect("admission flock");
        let original_mode = std::fs::metadata(&sessions_dir)
            .unwrap()
            .permissions()
            .mode();
        std::fs::set_permissions(&sessions_dir, std::fs::Permissions::from_mode(0o555))
            .expect("chmod 0o555 sessions dir");
        let fault_induced =
            std::fs::write(sessions_dir.join(".quarantine-fault-probe"), b"x").is_err();
        let precheck_err = if fault_induced {
            Some(
                store
                    .precheck_rewind_truncate_locked(&id, 1, &admission)
                    .err()
                    .map(|error| format!("{error:#}")),
            )
        } else {
            None
        };
        let landing_err = if fault_induced {
            Some(
                store
                    .truncate_to_user_turn_locked(&id, 1, None, &admission)
                    .err()
                    .map(|error| format!("{error:#}")),
            )
        } else {
            None
        };
        let reader_err = if fault_induced {
            Some(
                store
                    .rewound_turns_records_under_admission(&id)
                    .err()
                    .map(|error| format!("{error:#}")),
            )
        } else {
            None
        };
        // Unlocked readers degrade to empty without touching the file.
        let unlocked_while_read_only = store
            .rewound_turns_records(&id)
            .expect("unlocked reader degrades to empty even under held admission");
        std::fs::set_permissions(
            &sessions_dir,
            std::fs::Permissions::from_mode(original_mode),
        )
        .expect("restore sessions dir permissions");
        if !fault_induced {
            drop(admission);
            eprintln!(
                "skipping corrupt quarantine-failure test: chmod read-only not enforced on this host"
            );
            let _ = std::fs::remove_dir_all(&tmp);
            return;
        }

        let precheck_msg = precheck_err
            .expect("fault_induced branch")
            .expect("locked precheck must refuse an unquarantinable corrupt sidecar");
        let landing_msg = landing_err
            .expect("fault_induced branch")
            .expect("landing must refuse the same corrupt sidecar");
        let reader_msg = reader_err
            .expect("fault_induced branch")
            .expect("locked reader must refuse the unquarantinable corrupt sidecar");
        assert!(
            precheck_msg.contains("隔离"),
            "precheck error should name quarantine refusal: {precheck_msg}"
        );
        assert!(
            landing_msg.contains("隔离"),
            "landing error should name quarantine refusal: {landing_msg}"
        );
        assert!(
            reader_msg.contains("隔离"),
            "locked reader error should name quarantine refusal: {reader_msg}"
        );
        assert!(
            sidecar.exists(),
            "failed quarantine rename must leave the corrupt sidecar in place"
        );
        assert!(
            unlocked_while_read_only.is_empty(),
            "unlocked reader under held admission sees an empty map (the unlocked degradation the locked reader replaces)"
        );
        assert_eq!(
            store.load(&id).expect("load").messages,
            messages,
            "refused precheck and landing must leave the transcript untouched"
        );

        // Success path: once the directory is writable, the locked loader
        // quarantines the corrupt evidence and both precheck and landing pass.
        assert!(
            store
                .rewound_turns_records_under_admission(&id)
                .expect("locked reader quarantines once writable")
                .is_empty()
        );
        assert!(
            !sidecar.exists(),
            "successful quarantine moves the corrupt sidecar away"
        );
        let evidence = std::fs::read_dir(&sessions_dir)
            .unwrap()
            .flatten()
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .contains("_rewound_turns.json.corrupt-")
            });
        assert!(
            evidence,
            "corrupt evidence must be preserved under corrupt-*"
        );
        store
            .precheck_rewind_truncate_locked(&id, 1, &admission)
            .expect("precheck passes after the corrupt sidecar is quarantined");
        store
            .truncate_to_user_turn_locked(&id, 1, None, &admission)
            .expect("landing passes after the corrupt sidecar is quarantined");
        drop(admission);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
