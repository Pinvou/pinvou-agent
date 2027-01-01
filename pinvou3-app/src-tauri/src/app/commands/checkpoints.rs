//! 代码会话 checkpoint 命令：turn 边界快照的查询、差异预览与回滚。
//!
//! 快照本体在 `features/code_checkpoints`（影子 git 仓库，数据落账本根）；本文件
//! 只做传输边界：原生代码会话校验、两个根解析、忙碌门与错误文案。仅品悟原生
//! code 会话可用（`SessionStore::is_code_session` 命中），ACP 会话与其余会话
//! 类型如实拒绝（设计 §11：ACP 不做）。

use super::prelude::*;
use crate::features::code_checkpoints as checkpoints;
use checkpoints::{CheckpointDiff, CheckpointKind, CheckpointMeta};

/// 解析原生代码会话的两个根：账本根（checkpoint 数据落点）+ 执行根（快照对象）。
/// 非原生代码会话、会话不存在、根不可用都如实报错，不静默降级。
fn resolve_code_session_roots(
    session_id: &str,
    store: &SessionStore,
) -> Result<(std::path::PathBuf, std::path::PathBuf), String> {
    if !store.is_code_session(session_id) {
        return Err("仅原生代码会话支持检查点".to_string());
    }
    let roots = store
        .session_roots(session_id)
        .map_err(|error| format!("解析会话根失败: {error:#}"))?;
    Ok((roots.ledger, roots.execution))
}

/// `restore_checkpoint` returns a stable `CHECKPOINT_BUSY` marker on lock-wait
/// timeout so the frontend can localize a "try restoring again later" prompt
/// (other errors keep `context` and error chain details).
const CHECKPOINT_BUSY_MARKER: &str = "CHECKPOINT_BUSY";

fn map_restore_busy_error(error: anyhow::Error, context: &str) -> String {
    if error.is::<checkpoints::CheckpointWorkspaceBusy>() {
        CHECKPOINT_BUSY_MARKER.to_string()
    } else {
        format!("{context}: {error:#}")
    }
}

fn map_diff_busy_error(error: anyhow::Error) -> String {
    map_restore_busy_error(error, "读取检查点差异失败")
}

/// Turn snapshot capture result mapping (not a `cfg`-gated pure function, so
/// unit tests can pin the busy arm directly instead of it being silently
/// swallowed into `Ok(None)`):
/// - `Ok(Some(meta))` → returns the snapshot id;
/// - `Ok(None)` → skipped on purpose (over the volume budget, etc.), returns
///   `Ok(None)`;
/// - `Err` holding `CheckpointWorkspaceBusy` (bounded lock-wait timeout on
///   Windows) → returns **`Err`**, stating explicitly that this turn runs
///   without fallback snapshot protection; it must not be silently downgraded
///   to `Ok(None)` like an ordinary snapshot failure;
/// - other `Err` → returns `Ok(None)`, downgraded by the caller through the
///   existing alias/ordinary-failure leveled logging.
fn map_turn_snapshot_result(
    result: anyhow::Result<Option<CheckpointMeta>>,
) -> Result<Option<String>, String> {
    match result {
        Ok(Some(meta)) => Ok(Some(meta.id)),
        Ok(None) => Ok(None),
        Err(error) if error.is::<checkpoints::CheckpointWorkspaceBusy>() => Err(format!(
            "检查点工作区锁等待超时（有界重试已耗尽），本轮未能创建回退快照，将无快照保护运行（请稍后重试或避免同时运行 diff/CLI 检查点命令）: {error}"
        )),
        Err(_) => Ok(None),
    }
}

/// Turn 开始前的影子 git checkpoint 前奏，`chat` 与 `accept_plan`（均发送真实
/// 用户消息，与底座 era 计数 `count_user_turns` 同口径）共用。流程：执行根体积门 →
/// turn number counting → `create_checkpoint` → tiered failure handling:
/// over-budget skips and git alias/ordinary snapshot failures keep the design
/// §5 degradation semantics (log, do not block the turn);
/// `CheckpointWorkspaceBusy` produces an explicit `Err` via
/// [`map_turn_snapshot_result`] and is reported loudly with `log::error!`
/// (no longer silently swallowed on the ordinary-failure `warn!` path).
/// Returns the snapshot id registered for this turn (or `None`);
/// `chat.rs`/`interaction.rs` call sites receive that value under the
/// `Option<String>` contract, and on send failure invalidate exactly the
/// "not yet alive" snapshot by id (review M5).
pub(super) async fn create_turn_checkpoint(
    store: &SessionStore,
    session_id: &str,
    ledger: std::path::PathBuf,
    execution: std::path::PathBuf,
    label: String,
    caller: &str,
) -> Option<String> {
    let store_count = store.clone();
    let sid_count = session_id.to_string();
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        // 执行根体积门（对齐底座 snapshot 机制）：超过 2GB 的目录不做快照——
        // 全量 add -A 的 IO 与影子仓库存储都不划算，该轮如实没有回退入口
        // （返回 None 表示主动跳过，与快照失败区分）。
        if !checkpoints::execution_root_within_snapshot_budget(&execution, &ledger) {
            return Ok(None);
        }
        // turn 序号用底座 era 口径计数（count_user_turns /
        // user_turn_prompt_indices；tool_result 不计入），
        // 计数失败（会话加载失败等）登记 None，前端按顺序兜底对齐。会话 JSON
        // 读取是阻塞 IO，与快照同驻 spawn_blocking。
        // 已知残留（mixed vintage）：turn 序号在落账时按**当时**的计数口径
        // 盖戳且不随加载重算——本 PR 之前落账的旧戳按单消息口径计数，此后
        // 按 era 口径计数。含「用户粘贴的压缩摘要头」的 post-provenance
        // 历史里旧戳比 era 位置低一档：目标点查不到快照时退化为「仅回退
        // 对话」（conversationOnly），undo 计数对不上时 fail-closed 禁用——
        // 失败方向安全，但该场景的重放/回退体验有损；根治是快照重算或序号
        // 下发，见 fork.rs 模块文档的残留清单。
        //
        // 第三条失败臂（review r2，同一残留家族）：前端跳过粘贴头轮次、
        // 后端 era 计数包含它 → 检索表 first-wins 会把「点按粘贴头之后的
        // 轮次」解析到**粘贴头那轮的快照**——恢复的代码与对话内部一致
        // （同一边界），但比点击点早一轮：被静默丢弃的那轮可能含助手文件
        // 编辑。此臂不 fail-closed、也不报错，只能靠这份文字披露；根治同上
        // （后端下发序号后三臂同时消失）。
        let turn_number = store_count
            .load(&sid_count)
            .map(|session| checkpoints::count_user_turns(&session.messages) + 1)
            .ok();
        checkpoints::create_checkpoint(
            &ledger,
            &execution,
            turn_number,
            checkpoints::CheckpointKind::Turn,
            &label,
        )
        .map(Some)
    })
    .await;
    match snapshot {
        Ok(result @ Err(_)) => {
            if let Err(error) = &result {
                // Lock-wait timeouts are mapped by map_turn_snapshot_result
                // into an explicit Err reported via error! below; non-busy
                // failures keep the existing alias/ordinary leveled logging.
                if !error.is::<checkpoints::CheckpointWorkspaceBusy>() {
                    if format!("{error:#}").contains("alias") {
                        log::error!(
                            "[pinvou3][{caller}] checkpoint failed (git alias conflict, session has no rewind entries) sid={session_id}: {error:#}"
                        );
                    } else {
                        log::warn!(
                            "[pinvou3][{caller}] checkpoint failed sid={session_id}: {error:#}"
                        )
                    }
                }
            }
            match map_turn_snapshot_result(result) {
                Ok(id) => id,
                Err(busy_error) => {
                    // Explicit error object plus error-level logging (users
                    // and operators can see in the logs that this turn ran
                    // without snapshot protection; we do not return a
                    // non-Option type here to avoid breaking the unchanged
                    // chat/accept_plan call-site signature contract).
                    log::error!(
                        "[pinvou3][{caller}] checkpoint busy failure surfaced sid={session_id}: {busy_error}"
                    );
                    None
                }
            }
        }
        Ok(Ok(Some(meta))) => Some(meta.id),
        Ok(Ok(None)) => {
            log::info!(
                "[pinvou3][{caller}] checkpoint skipped sid={session_id}: execution root over snapshot size budget or not fully readable (see earlier checkpoint estimate log)"
            );
            None
        }
        Err(error) => {
            log::warn!("[pinvou3][{caller}] checkpoint task failed sid={session_id}: {error}");
            None
        }
    }
}

/// Invalidate "unsent" snapshots (any pre-send early exit; exact delete by id so
/// leftovers cannot steal the same-numbered turn's first-wins alignment anchor on
/// retry — review M5). Shared by `chat` send failure and each `accept_plan` early exit.
pub(super) async fn drop_unsent_turn_checkpoint(
    ledger: Option<std::path::PathBuf>,
    snapshot_id: Option<String>,
    session_id: &str,
    caller: &str,
) {
    if let (Some(ledger), Some(snapshot_id)) = (ledger, snapshot_id) {
        let sid = session_id.to_string();
        let caller = caller.to_string();
        let _ = tauri::async_runtime::spawn_blocking(move || {
            if let Err(error) =
                crate::features::code_checkpoints::drop_checkpoint(&ledger, &snapshot_id)
            {
                log::warn!(
                    "[pinvou3][{caller}] drop unsent-turn checkpoint failed sid={sid}: {error:#}"
                );
            }
        })
        .await;
    }
}

#[tauri::command]
pub async fn list_checkpoints(
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<Vec<CheckpointMeta>, String> {
    // 列表只读账本根索引，不触碰执行根（执行根被删的历史会话仍可查看/清理认知）。
    if !store.is_code_session(&session_id) {
        return Err("仅原生代码会话支持检查点".to_string());
    }
    let ledger = store
        .session_roots(&session_id)
        .map_err(|error| format!("解析会话根失败: {error:#}"))?
        .ledger;
    tauri::async_runtime::spawn_blocking(move || {
        checkpoints::list_checkpoints(&ledger)
            .map_err(|error| format!("读取检查点列表失败: {error:#}"))
    })
    .await
    .map_err(|error| format!("读取检查点列表任务失败: {error}"))?
}

#[tauri::command]
pub async fn checkpoint_diff(
    session_id: String,
    checkpoint_id: String,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<CheckpointDiff, String> {
    let (ledger, execution) = resolve_code_session_roots(&session_id, &store)?;
    // 软忙碌门：diff 会先 add -A 写影子 index，turn 进行中会与引擎写文件及
    // create_checkpoint 抢同一 index.lock（偶发失败或抓到写了一半的中间态），
    // 如实拒绝让前端稍后重试（确认弹窗只在空闲时可开，竞态窗口在点击之后）。
    if pool.is_turn_active(&session_id) {
        return Err("会话正在执行，请稍后再读取变更预览".to_string());
    }
    // 跨会话软门：同执行根的其它会话在跑时，本 diff 的 add -A 会读到对方
    // 引擎写了一半的文件（影子仓库按会话分目录，peer 间不共享 index.lock——
    // 门的理由是共享执行根的中间态，不是锁竞争）。
    reject_if_peer_busy(
        &store,
        &pool,
        &session_id,
        &execution,
        "请稍后再读取变更预览",
    )
    .await?;
    tauri::async_runtime::spawn_blocking(move || {
        // `false`: the webview renders only the `changes` list (RewindChip);
        // generating the unified diff here would cost a full `git diff` per
        // preview open for bytes nothing reads. The patch surface is the
        // CLI's, whose caller passes `true`.
        checkpoints::diff_checkpoint(&ledger, &execution, &checkpoint_id, false)
            .map_err(map_diff_busy_error)
    })
    .await
    .map_err(|error| format!("读取检查点差异任务失败: {error}"))?
}

/// `rewind_to_turn` 的编排结果（设计 §4：供前端刷新与提示）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindToTurnResult {
    /// 恢复代码时自动打的 PreRestore 回滚点（与 feature 层
    /// `checkpoints::restore_checkpoint` 返回值同语义，
    /// 供「已回退、可反悔」提示）；降级（仅回退对话）时为 None。注：undo 的绑定
    /// 载体是 sidecar 记录（`RewoundTurnsRecord.pre_restore_checkpoint_id`），本
    /// 返回值仅作展示，不参与反悔链路。
    pub restored_checkpoint: Option<CheckpointMeta>,
    /// 被截掉的用户 turn 数。
    pub rewound_turns: u32,
    /// true = 本次只截断了对话、代码未回退（调用方选择 conversation_only，通常
    /// 因目标 turn 的 checkpoint 不存在——LRU 淘汰/当时快照失败），前端文案必须明示。
    pub degraded: bool,
    /// true = 持久化的 system_prompt 含 compaction 摘要残留（截断不触碰
    /// system_prompt；前端据此提示「回退位置之前发生过上下文压缩」）。
    pub had_compaction: bool,
}

/// 回退计划：`conversation_only=true` 时恒为仅对话降级（绝不动代码）；否则定位
/// turn N+1 的 Turn 快照，entries 按创建顺序升序，`find` 命中即同 turn 先创建者；
/// 快照不存在时如实报错。
#[derive(Debug)]
struct RewindPlan {
    checkpoint: Option<CheckpointMeta>,
    degraded: bool,
}

fn resolve_rewind_plan(
    entries: Vec<CheckpointMeta>,
    keep_turns: u32,
    conversation_only: bool,
) -> Result<RewindPlan, String> {
    // 「回退到第 N 轮」= 恢复第 N+1 轮写入之前的快照；N=0 = 恢复第 1 轮快照。
    let target_turn = keep_turns + 1;
    let checkpoint = entries
        .into_iter()
        .find(|entry| entry.kind == CheckpointKind::Turn && entry.turn == Some(target_turn));
    // conversation_only 优先：调用方明确仅回退对话（前端「无可用快照」变体），
    // 即便快照存在也绝不动代码——用户确认弹窗上看到的是「代码保持不变」。
    if conversation_only {
        return Ok(RewindPlan {
            checkpoint: None,
            degraded: true,
        });
    }
    match checkpoint {
        Some(checkpoint) => Ok(RewindPlan {
            checkpoint: Some(checkpoint),
            degraded: false,
        }),
        None => Err(format!(
            "第 {target_turn} 轮的检查点不存在（可能已被淘汰或当时快照失败）；仅回退对话请使用 conversation_only"
        )),
    }
}

fn normalize_root(path: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// 跨会话忙碌门的 async 包装（diff / rewind / undo 三处共用的 4 个 State clone +
/// spawn_blocking + map_err 编排）：在阻塞线程上执行
/// [`busy_peer_on_same_execution_root`]，任一同执行根 peer 在跑时返回带上下文
/// 的错误（`action` 为各调用方的动作文案，如「请先停止该会话再回退」）。
async fn reject_if_peer_busy(
    store: &SessionStore,
    pool: &EnginePool,
    session_id: &str,
    execution: &std::path::Path,
    action: &str,
) -> Result<(), String> {
    let store_gate = store.clone();
    let session_id_gate = session_id.to_string();
    let execution_gate = execution.to_path_buf();
    let pool_gate = pool.clone();
    if let Some(busy) = tauri::async_runtime::spawn_blocking(move || {
        busy_peer_on_same_execution_root(&store_gate, &session_id_gate, &execution_gate, |id| {
            pool_gate.is_turn_active(id) || pool_gate.is_scheduled_turn_running(id)
        })
    })
    .await
    .map_err(|error| format!("跨会话忙碌检查任务失败: {error}"))??
    {
        return Err(format!(
            "会话「{busy}」绑定同一项目目录且正在执行，{action}"
        ));
    }
    Ok(())
}

/// 跨会话忙碌门（设计 §6 防线二）：枚举全部会话（`list_sessions_cached`，含
/// scheduled 的 sched- 前缀会话——`store.list()` 会把它们滤掉，那是确定性
/// 漏判），找出 execution 根相同的其它会话，任一 `is_busy` 即返回其展示名
/// （标题，空则 id）。调用方的 is_busy 应覆盖 `is_turn_active` 与
/// `is_scheduled_turn_running`（scheduled 轮的 spawn→submit 窗口）。
///
/// 调用方必须先在 `begin_execution_root_rewind` 置位互斥 flag 再调本函数：
/// 在途 peer 由本函数复查拦下，新 peer 由 flag 门在预约侧拦下（两侧在同一把
/// flag 锁上做 check-and-act，消除 check-then-act 竞态）。
///
/// 已知盲区：ACP 会话的 turn 不经 EnginePool（外部 agent 进程），在途写文件
/// 无法被本门感知；设计文档如实记录。
///
/// 性能取舍：全量读会话元数据与历史面板同价；根解析失败（如目录被删）的
/// 会话无从比较执行根，跳过。
fn busy_peer_on_same_execution_root(
    store: &SessionStore,
    session_id: &str,
    execution_root: &std::path::Path,
    is_busy: impl Fn(&str) -> bool,
) -> Result<Option<String>, String> {
    let target = normalize_root(execution_root);
    let sessions = store
        .list_sessions_cached()
        .map_err(|error| format!("枚举会话失败: {error:#}"))?;
    for metadata in sessions.iter() {
        if metadata.id == session_id {
            continue;
        }
        // Aux side-chat sessions have no writer surface by construction
        // (PR #433; ADR-0024 leaves them at most one scoped READ-only tool):
        // they can never write files, so the gate's premise — a peer engine
        // leaving half-written files in the shared execution root — is
        // structurally false for them. In production the exclusion is defense-in-depth:
        // `SessionStore::session_roots` resolves an aux id to its private
        // `sessions/aux-<id>/workspace` (no codex record, no workspace-binding
        // sidecar is ever written for aux), so an aux root can never equal
        // the parent's. The skip keeps the gate correct against any future
        // resolver change that would surface a shared root for aux records.
        if crate::features::sessions::is_aux_session_id(&metadata.id) {
            continue;
        }
        let roots = match store.session_roots(&metadata.id) {
            Ok(roots) => roots,
            // 根解析失败的会话（如目录被删）无从比较执行根，跳过。
            Err(_) => continue,
        };
        if normalize_root(&roots.execution) == target && is_busy(&metadata.id) {
            let label = if metadata.title.is_empty() {
                metadata.id.clone()
            } else {
                metadata.title.clone()
            };
            return Ok(Some(label));
        }
    }
    Ok(None)
}

/// 回退成功后作废被截对话分支的 Turn checkpoint（设计审阅 P0 修复，机制见
/// [`checkpoints::invalidate_turn_checkpoints_after`]）。
///
/// 时机：restore + 对话截断都成功之后。清理性质——失败只如实记日志，不让整个
/// 回退失败（恢复与截断已生效，作废只是防止旧分支快照遮蔽新分支）。
/// （独立的 restore_checkpoint IPC 命令已移除，此处仅 rewind/undo 编排调用。）
fn invalidate_abandoned_turn_checkpoints(ledger: &std::path::Path, keep_turns: u32) {
    match checkpoints::invalidate_turn_checkpoints_after(ledger, keep_turns) {
        Ok(_) => {}
        Err(error) => eprintln!(
            "[checkpoints] 作废被截分支 checkpoint 失败（回退已生效，仅清理未做）: {error:#}"
        ),
    }
}

/// 回退到第 `keep_turns` 轮末尾：恢复第 N+1 轮 checkpoint + 对话截断到第 N 轮
/// + 回收 engine（下次发送走既有 lazy respawn + `Op::SyncSession` 用截断后的
/// messages 重新注水）。编排顺序按设计 §4。
#[tauri::command]
pub async fn rewind_to_turn(
    session_id: String,
    keep_turns: u32,
    conversation_only: bool,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<RewindToTurnResult, String> {
    let (ledger, execution) = resolve_code_session_roots(&session_id, &store)?;
    // 本会话忙碌门：先快速检查给出友好文案，再原子占位；
    // 预约持有到编排结束（未提交，Drop 自动归还 slot）。
    if pool.is_turn_active(&session_id) {
        return Err("会话正在执行，请先停止当前任务再回退".to_string());
    }
    let reservation = pool
        .reserve_turn(&session_id)
        .map_err(|error| format!("预约会话 turn 失败（会话忙碌？）: {error:#}"))?;
    // 执行根互斥：check-and-set 置位后同根会话的新 turn 预约（含 scheduled）
    // 全部被拒；另一个回退已在飞时如实拒绝（胜者优先，败者不持 Guard）。
    let _root_guard = pool.begin_execution_root_rewind(&execution)?;
    // 跨会话忙碌门：恢复单位是执行根，同根其它会话在跑时回退会撤销它正在写的
    // 文件，如实拒绝并告知哪个会话在忙。全量枚举（含 scheduled）是阻塞 IO，
    // 移出 async worker。
    reject_if_peer_busy(
        &store,
        &pool,
        &session_id,
        &execution,
        "请先停止该会话再回退",
    )
    .await?;

    // 定位 checkpoint + 截断可行性预检。必须在 restore 之前：先恢复代码才发现
    // 对话无可截内容，会留下「代码已回退、对话未动」的不一致状态。
    let store_snapshot = store.inner().clone();
    let ledger_snapshot = ledger.clone();
    let session_id_snapshot = session_id.clone();
    let (entries, total_turns) = tauri::async_runtime::spawn_blocking(move || {
        // 陈旧 Turn 快照和解（评审 finding）：历史回退的作废步骤失败或进程在
        // 截断落盘后、作废前崩溃时，被截分支的 Turn 快照会残留，并在 first-wins
        // 下抢占新分支同号 turn 的对齐锚（再次回退静默恢复出被弃分支的代码）。
        // sidecar 备份先于截断落盘，其记录是可靠凭据：`turn > kept_turns` 且
        // 创建于该次回退之前的快照必属被弃分支（新分支同号快照创建于回退后）。
        // On Windows a lock conflict aborts the precheck and asks the user to
        // retry manually later, so stale anchors that have not been cleaned up
        // are never used; other failures keep the log-and-degrade path.
        match store_snapshot.rewound_turns_records(&session_id_snapshot) {
            Ok(records) => {
                for record in records {
                    let cutoff = match chrono::DateTime::parse_from_rfc3339(&record.rewound_at) {
                        Ok(moment) => moment.timestamp(),
                        Err(error) => {
                            eprintln!(
                                "[checkpoints] 回退备份时间戳无法解析，跳过该条和解（{}）: {error:#}",
                                record.rewound_at
                            );
                            continue;
                        }
                    };
                    if let Err(error) = checkpoints::invalidate_stale_turn_checkpoints(
                        &ledger_snapshot,
                        record.kept_turns,
                        cutoff,
                    ) {
                        if error.is::<checkpoints::CheckpointWorkspaceBusy>() {
                            return Err(CHECKPOINT_BUSY_MARKER.to_string());
                        }
                        eprintln!("[checkpoints] 陈旧 checkpoint 和解失败（仅清理未做）: {error:#}");
                    }
                }
            }
            Err(error) => {
                eprintln!("[checkpoints] 读取回退备份记录失败（仅和解未做）: {error:#}");
            }
        }
        let entries = checkpoints::list_checkpoints(&ledger_snapshot)
            .map_err(|error| format!("读取检查点列表失败: {error:#}"))?;
        let session = store_snapshot
            .load(&session_id_snapshot)
            .map_err(|error| format!("读取会话失败: {error:#}"))?;
        Ok::<_, String>((entries, checkpoints::count_user_turns(&session.messages)))
    })
    .await
    .map_err(|error| format!("回退预检任务失败: {error}"))??;
    if keep_turns >= total_turns {
        return Err(format!(
            "会话当前只有 {total_turns} 轮，无法回退到第 {keep_turns} 轮末尾"
        ));
    }
    let plan = resolve_rewind_plan(entries, keep_turns, conversation_only)?;

    // 操作级回退准入锁（limits-audit review P2，预检-落点竞态）：在预检之前
    // 取跨进程 rewind 备份 flock，guard 持有跨 预检→恢复→截断 全程、截断返回
    // 后释放。预检-落点窗口由此闭合——并发第二回退在预检入口被 10s 有界等待
    // 顶回，发生在任何不可逆变更之前，「工作区已恢复却被拒 → 无绑定 Undo →
    // 重试绑定被恢复态污染」两个形态同时消失。持有期变长使 purge 的
    // try_lock 更易跳过，跳过留下的孤儿条目由截断/预检增长点的孤儿回收
    // 自愈（见 sessions::rewind 的回收路径）——同一 PR 落地。
    let admission = tauri::async_runtime::spawn_blocking(move || {
        crate::features::sessions::lock_rewound_turns_file()
            .map_err(|error| format!("回退准入锁获取失败，已中止回退: {error:#}"))
    })
    .await
    .map_err(|error| format!("回退准入锁任务失败: {error}"))??;

    // 备份准入预检（review P2，编排次序）：恢复工作区之前按截断落点的同一
    // 口径跑全部备份准入（单条上限 + 全局预算余量）。先前「先恢复代码、
    // 后发现超限被拒」会留下工作区已回滚、对话未动、无 Undo 条目、且重试
    // 必然复现同一拒绝的死锁形态——预检让拒绝发生在任何不可逆变更之前。
    // 预检-落点窗口由上方持有的准入 flock 闭合（无写方能在此期间改写
    // sidecar），落点处的权威检查保持为纵深防御（同口径，拒绝语义一致）。
    {
        let store_precheck = store.inner().clone();
        let session_id_precheck = session_id.clone();
        tauri::async_runtime::spawn_blocking(move || {
            store_precheck
                .precheck_rewind_truncate(&session_id_precheck, keep_turns)
                .map_err(|error| format!("回退备份预检失败，已中止回退: {error:#}"))
        })
        .await
        .map_err(|error| format!("回退预检任务失败: {error}"))??;
    }

    // 1) 恢复代码（内部强制 PreRestore，失败则中止）；降级模式跳过本步。
    let mut restored_checkpoint = None;
    if let Some(checkpoint) = plan.checkpoint {
        let ledger_restore = ledger.clone();
        let execution_restore = execution.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            checkpoints::restore_checkpoint(&ledger_restore, &execution_restore, &checkpoint.id)
                .map_err(|error| map_restore_busy_error(error, "回滚检查点失败"))
        })
        .await
        .map_err(|error| format!("回滚检查点任务失败: {error}"))??;
        // Preserved-files receipt for the restore: clean used to physically
        // delete these files (CR allegation A); they are now staged and put
        // back. Logs record only the count — per-path printing would leak the
        // storage locations of secret files into stderr logs in cleartext
        // (CodeQL rust/cleartext-logging); on successful return keep_dir has
        // already been removed, and the full path list lives only in the
        // in-memory outcome and is never persisted; the frontend wire shape
        // is unchanged.
        if !outcome.preserved_secrets.is_empty() {
            eprintln!(
                "[checkpoints] 本次回退保留了 {} 个被排除的敏感文件（已原样放回）",
                outcome.preserved_secrets.len()
            );
        }
        restored_checkpoint = Some(outcome.undo);
    }
    // 2) 截断对话（被截段落先备份进 `_rewound_turns.json`，备份失败则中止；
    //    记录绑定步骤 1 的 PreRestore id，供 undo 精确配对）。阻塞 IO 移出
    //    async worker（会话 JSON 读 + sidecar 写 + 持久化）。
    //    注：pre_restore_id 的真实接线（restored_checkpoint.id → 记录）无单元
    //    测试锚定（State/EnginePool 无法单测构造，测试均为手工镜像编排），
    //    改动此处时需人工核对 undo 绑定链路。
    let store_truncate = store.inner().clone();
    let session_id_truncate = session_id.clone();
    let pre_restore_id = restored_checkpoint
        .as_ref()
        .map(|checkpoint| checkpoint.id.clone());
    // 准入锁已持有（预检之前取得），截断走 locked 变体传入 guard——内部
    // 不再重复取 flock（同进程第二个描述符必冲突）。guard 所有权随闭包
    // 进出：截断返回（成功或失败）即把 guard 带回本协程释放，作废/回收
    // 步骤不再占用跨进程写方窗口。
    let (truncate_result, admission) = tauri::async_runtime::spawn_blocking(move || {
        let result = store_truncate.truncate_to_user_turn_locked(
            &session_id_truncate,
            keep_turns,
            pre_restore_id,
            &admission,
        );
        (result, admission)
    })
    .await
    .map_err(|error| format!("截断对话任务失败: {error}"))?;
    drop(admission);
    let outcome = truncate_result.map_err(|error| match &restored_checkpoint {
        // 代码已回退而对话未截断：备份未写成 → undo 记录不存在，「撤销回退」
        // 不可用；独立的 restore 入口已移除。可执行的自救只有重试回退（恢复
        // 幂等，重试会重做恢复与截断）；回滚点 id 仅作排查线索如实给出。
        Some(checkpoint) => format!(
            "代码已回退（原代码保存在回滚点 {}），但截断对话失败: {error:#}。请直接重试回退以完成截断；应用内没有单独恢复代码的入口",
            checkpoint.id
        ),
        None => format!("截断对话失败: {error:#}"),
    })?;
    // 2.5) 作废被截对话分支的 Turn checkpoint（P0 修复：turn 序号会被重新创作
    //    复用，留着旧分支快照会让 first-wins 对齐锚到被遗弃分支）。降级模式同样
    //    要作废——对话已截断，turn 复用问题与是否恢复代码无关。git 子进程 +
    //    gc 是阻塞 IO，移出 async worker。
    let ledger_invalidate = ledger.clone();
    tauri::async_runtime::spawn_blocking(move || {
        invalidate_abandoned_turn_checkpoints(&ledger_invalidate, keep_turns);
    })
    .await
    .map_err(|error| format!("作废被截分支检查点任务失败: {error}"))?;
    // 3) 回收 engine 实例（复用删除会话的回收路径：cancel + Shutdown + abort
    //    forwarder）；下次发送时 get_or_spawn 未命中 → lazy respawn → 用截断后
    //    的磁盘历史 SyncSession 注水（engine_pool.rs 既有链路，设计 §4.2）。
    pool.evict(&session_id).await;
    drop(reservation);
    Ok(RewindToTurnResult {
        restored_checkpoint,
        rewound_turns: outcome.rewound_turns,
        degraded: plan.degraded,
        had_compaction: outcome.had_compaction,
    })
}

/// `rewind_undo_state` 的返回：可反悔所需的全部信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RewindUndoInfo {
    /// 本次回退强制的 PreRestore checkpoint id（反悔 = 恢复到它，精确绑定自
    /// sidecar 记录，不用「最新 PreRestore」兜底——其它回退/反悔产生的回滚点
    /// 会被误配）。None = 本次回退是仅对话降级，代码未动，反悔只还原对话，
    /// 前端文案必须相应调整（不得再承诺恢复代码）。
    pub checkpoint_id: Option<String>,
    /// 当时回退保留的用户 turn 数。
    pub kept_turns: u32,
    /// 被截掉的用户 turn 数（供文案「将恢复 N 轮」）。
    pub rewound_turns: u32,
    /// 回退时间（RFC3339）。
    pub rewound_at: String,
}

/// 可反悔判定（undo 条件）：① sidecar 有回退备份记录（取最新）② 当前
/// `count_user_turns` == 记录的 kept_turns，且记录带 truncated_revision 时当前
/// revision 精确匹配（回退后没发过新轮次、尾部未被编辑；发了/改了就不再可
/// 反悔）③ 记录绑定的 PreRestore checkpoint 仍在 index 里（LRU 淘汰则代码侧
/// 不可反悔）；记录未绑定（仅对话降级）时本条件不涉及代码。①②不满足返回
/// None（如实不可反悔，不报错）。
fn resolve_rewind_undo_state(
    store: &SessionStore,
    ledger: &std::path::Path,
    session_id: &str,
) -> Result<Option<RewindUndoInfo>, String> {
    let Some(record) = store
        .latest_rewound_turns_record(session_id)
        .map_err(|error| format!("读取回退备份失败: {error:#}"))?
    else {
        return Ok(None);
    };
    let session = store
        .load(session_id)
        .map_err(|error| format!("读取会话失败: {error:#}"))?;
    if checkpoints::count_user_turns(&session.messages) != record.kept_turns {
        return Ok(None);
    }
    if !record.truncated_revision.is_empty() {
        let current_revision = crate::features::sessions::transcript_revision(&session.messages)
            .map_err(|error| format!("计算对话 revision 失败: {error:#}"))?;
        if current_revision != record.truncated_revision {
            return Ok(None);
        }
    }
    // 代码侧恢复目标：精确匹配记录绑定的 PreRestore（无归属的「最新一条」会
    // 在多次回退/反悔重试后错配到无关快照）。已绑定但被 LRU 淘汰则整体不可
    // 反悔（None，不渲染入口）——此时代码已回退而快照不可用，若只还原对话
    // 会制造代码/对话分叉，比如实拒绝更糟。
    let checkpoint_id = match &record.pre_restore_checkpoint_id {
        Some(bound_id) => {
            let entries = checkpoints::list_checkpoints(ledger)
                .map_err(|error| format!("读取检查点列表失败: {error:#}"))?;
            let still_there = entries
                .iter()
                .any(|entry| entry.kind == CheckpointKind::PreRestore && entry.id == *bound_id);
            if !still_there {
                return Ok(None);
            }
            Some(bound_id.clone())
        }
        None => None,
    };
    Ok(Some(RewindUndoInfo {
        checkpoint_id,
        kept_turns: record.kept_turns,
        rewound_turns: checkpoints::count_user_turns(&record.removed_messages),
        rewound_at: record.rewound_at,
    }))
}

/// 查询侧主体（同步，便于测试）：非原生代码会话如实返回 None（不报错）。
fn rewind_undo_state_inner(
    store: &SessionStore,
    session_id: &str,
) -> Result<Option<RewindUndoInfo>, String> {
    if !store.is_code_session(session_id) {
        return Ok(None);
    }
    let ledger = store
        .session_roots(session_id)
        .map_err(|error| format!("解析会话根失败: {error:#}"))?
        .ledger;
    resolve_rewind_undo_state(store, &ledger, session_id)
}

#[tauri::command]
pub async fn rewind_undo_state(
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<Option<RewindUndoInfo>, String> {
    let store_inner = store.inner().clone();
    tauri::async_runtime::spawn_blocking(move || rewind_undo_state_inner(&store_inner, &session_id))
        .await
        .map_err(|error| format!("读取反悔状态任务失败: {error}"))?
}

/// `undo_last_rewind` 的返回。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoLastRewindResult {
    /// 恢复回 transcript 的消息条数。
    pub restored_messages: usize,
}

/// 反悔最近一次回退：恢复代码到回退时强制打的 PreRestore 快照 + 把被截对话
/// 追加回 transcript + 回收 engine（下次发送 lazy respawn + SyncSession 重注水）。
#[tauri::command]
pub async fn undo_last_rewind(
    session_id: String,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<UndoLastRewindResult, String> {
    let (ledger, execution) = resolve_code_session_roots(&session_id, &store)?;
    // 忙碌门与 rewind_to_turn 同款：本会话原子占位 + 同执行根跨会话拒绝。
    if pool.is_turn_active(&session_id) {
        return Err("会话正在执行，请先停止当前任务再反悔".to_string());
    }
    let reservation = pool
        .reserve_turn(&session_id)
        .map_err(|error| format!("预约会话 turn 失败（会话忙碌？）: {error:#}"))?;
    // 执行根互斥：与 rewind_to_turn 同款（check-and-set 置位 + 在途 peer 复查）。
    let _root_guard = pool.begin_execution_root_rewind(&execution)?;
    reject_if_peer_busy(
        &store,
        &pool,
        &session_id,
        &execution,
        "请先停止该会话再反悔",
    )
    .await?;

    // 操作级回退准入锁（limits-audit review P2，与 forward rewind 同序）：
    // 在可反悔预检与任何工作区/对话变更**之前**取跨进程 rewind 备份 flock，
    // guard 持有跨 预检→恢复代码→恢复对话 全程。旧序是「先恢复代码、后由
    // restore_rewound_turns 在内部取 scheduled_mutation → 备份锁 → flock」：
    // sidecar flock 是全局锁，不同执行根的重叠写方（CLI 回退另一会话即现实
    // 竞争者，本命令的执行根互斥管不到它）可让对话恢复在 10s 有界等待后
    // 失败——代码已反悔、对话未反悔，且等待期间还持有 forward rewind 需要
    // 的 scheduled_mutation。先取准入锁后：准入失败（含超时）发生在任何
    // 不可逆变更之前，等待期间不再持有任何进程内锁；持有期形状与 forward
    // rewind 的「准入 → 恢复 → 截断」一致，两个方向无锁序倒置。持有期变长
    // 使 purge 的 try_lock 更易跳过（孤儿条目，由增长点回收自愈）——与
    // rewind_to_turn 的披露同一口径。
    let admission = tauri::async_runtime::spawn_blocking(move || {
        crate::features::sessions::lock_rewound_turns_file()
            .map_err(|error| format!("回退准入锁获取失败，已中止反悔: {error:#}"))
    })
    .await
    .map_err(|error| format!("反悔准入锁任务失败: {error}"))??;

    // 预检先于 restore：可反悔条件全部满足才动代码，把「代码已反悔、对话未
    // 反悔」的窗口压到最小（restore_rewound_turns_locked 落盘前还会在
    // mutation 锁内复核 turn 数 + revision 双条件）。预检在准入锁持有期内
    // 运行：无写方能在预检与恢复之间改写 sidecar 的最新记录。
    let store_probe = store.inner().clone();
    let ledger_probe = ledger.clone();
    let session_id_probe = session_id.clone();
    let undo_info = tauri::async_runtime::spawn_blocking(move || {
        resolve_rewind_undo_state(&store_probe, &ledger_probe, &session_id_probe)
    })
    .await
    .map_err(|error| format!("反悔预检任务失败: {error}"))??
    .ok_or_else(|| "没有可反悔的回退（未回退过，或回退后已产生新轮次）".to_string())?;

    // 1) 恢复代码到本次回退绑定的 PreRestore（仅对话降级的回退无绑定，跳过
    //    本步——degraded 语义承诺绝不动代码）。对称语义：restore 内部会再打
    //    一次 PreRestore（内容为回退后的状态），「反悔的反悔」仍可恢复；该新
    //    回滚点不影响本 undo 的目标选择（绑定 id 已在 undo_info 里，重试不漂移）。
    if let Some(checkpoint_id) = undo_info.checkpoint_id.clone() {
        let ledger_restore = ledger.clone();
        let execution_restore = execution.clone();
        let outcome = tauri::async_runtime::spawn_blocking(move || {
            checkpoints::restore_checkpoint(&ledger_restore, &execution_restore, &checkpoint_id)
                .map_err(|error| map_restore_busy_error(error, "恢复回滚点失败"))
        })
        .await
        .map_err(|error| format!("恢复回滚点任务失败: {error}"))??;
        // Undo likewise puts the sensitive files touched by clean back
        // verbatim; the disclosure must not exist only on the rewind path
        // (round-6 review; same rationale as the CLI-side
        // preserved_secrets_note fix). Logging the count is enough — per-path
        // printing is the pattern already eliminated on the rewind side per
        // CodeQL cleartext-logging; keep_dir is removed on success and the
        // list is never persisted.
        if !outcome.preserved_secrets.is_empty() {
            eprintln!(
                "[checkpoints] 本次反悔保留了 {} 个被排除的敏感文件(已原样放回)",
                outcome.preserved_secrets.len()
            );
        }
    }
    // 2) 恢复对话：被截消息追加回 transcript 尾部并删 sidecar 记录（阻塞 IO
    //    移出 async worker）。此步失败 = 代码已反悔而对话未反悔——如实报错
    //    并留可诊断日志（含回滚点 id 供人工对齐）；记录未消费，重试仍会恢复
    //    到同一个绑定回滚点，不会因步骤 1 新打的 PreRestore 而漂移。
    //    准入锁已持有（预检之前取得），恢复走 locked 变体传入 guard——内部
    //    不再重复取 flock（同进程第二个描述符必冲突）。guard 所有权随闭包
    //    进出：恢复返回（成功或失败）即把 guard 带回本协程释放。
    let store_restore = store.inner().clone();
    let session_id_restore = session_id.clone();
    let (restore_result, admission) = tauri::async_runtime::spawn_blocking(move || {
        let result = store_restore.restore_rewound_turns_locked(&session_id_restore, &admission);
        (result, admission)
    })
    .await
    .map_err(|error| format!("恢复对话任务失败: {error}"))?;
    drop(admission);
    let restored_messages = restore_result.map_err(|error| {
        // 区分可重试与条件已破（评审 M7）：revision/turn 数不匹配（「不可反悔」）
        // 时重试必然再败，如实告知记录仍在、需人工处理，不把用户引向无效重试；
        // IO 类失败（记录未消费）才可安全重试。
        let detail = format!("{error:#}");
        let condition_broken = detail.contains("不可反悔");
        match (&undo_info.checkpoint_id, condition_broken) {
            (Some(checkpoint_id), true) => {
                eprintln!(
                    "[checkpoints] undo_last_rewind conversation restore failed (condition broken) for {session_id} after code restore to {checkpoint_id}: {detail}"
                );
                format!(
                    "代码已恢复到回滚点 {checkpoint_id}，但对话恢复失败且不可重试（{detail}）；被截对话仍保留在回退备份中，需人工处理"
                )
            }
            (Some(checkpoint_id), false) => {
                eprintln!(
                    "[checkpoints] undo_last_rewind conversation restore failed for {session_id} after code restore to {checkpoint_id}: {detail}"
                );
                format!(
                    "代码已恢复到回滚点 {checkpoint_id}，但对话恢复失败（可重试；记录未消费）: {detail}"
                )
            }
            (None, true) => format!("对话恢复失败且不可重试（{detail}）；被截对话仍保留在回退备份中，需人工处理"),
            (None, false) => format!("对话恢复失败: {detail}"),
        }
    })?;
    // 3) 回收 engine（同 rewind：下次发送 lazy respawn + SyncSession 重注水）。
    pool.evict(&session_id).await;
    drop(reservation);
    Ok(UndoLastRewindResult { restored_messages })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// P2-8b: `CheckpointWorkspaceBusy` (bounded lock-wait timeout on Windows)
    /// must map to an explicit `Err` rather than `Ok(None)`; over-budget skips
    /// and ordinary snapshot failures keep the existing degradation semantics.
    #[test]
    fn turn_snapshot_busy_is_surfaced_not_silently_none() {
        let busy: anyhow::Error = checkpoints::CheckpointWorkspaceBusy.into();
        let message = map_turn_snapshot_result(Err(busy))
            .expect_err("CheckpointWorkspaceBusy must surface as Err");
        assert!(message.contains("无快照保护"), "错误应说明后果: {message}");
        assert!(!message.contains("checkpoints/"));

        assert_eq!(map_turn_snapshot_result(Ok(None)).unwrap(), None);
        assert_eq!(
            map_turn_snapshot_result(Err(anyhow::anyhow!("git add failed"))).unwrap(),
            None,
            "非 busy 快照失败沿用既有日志降级契约（由调用方分级记日志后返回 None）"
        );
        let meta = CheckpointMeta {
            id: "c1-123".to_string(),
            turn: Some(1),
            kind: CheckpointKind::Turn,
            label: String::new(),
            commit: "0123456789abcdef0123456789abcdef01234567".to_string(),
            created_at: 1,
        };
        assert_eq!(
            map_turn_snapshot_result(Ok(Some(meta))).unwrap(),
            Some("c1-123".to_string())
        );

        assert_eq!(CHECKPOINT_BUSY_MARKER, "CHECKPOINT_BUSY");
        let restore_busy: anyhow::Error = checkpoints::CheckpointWorkspaceBusy.into();
        assert_eq!(
            map_restore_busy_error(restore_busy, "回滚检查点失败"),
            CHECKPOINT_BUSY_MARKER
        );
        assert_eq!(
            map_restore_busy_error(anyhow::anyhow!("disk full"), "回滚检查点失败"),
            "回滚检查点失败: disk full"
        );
        let source = include_str!("checkpoints.rs");
        assert_eq!(
            source
                .matches(concat!(
                    "return Err(",
                    "CHECKPOINT_BUSY_MARKER",
                    ".to_string());"
                ))
                .count(),
            1,
            "precheck busy path must return the same stable CHECKPOINT_BUSY marker"
        );
        assert!(
            !source.contains(concat!("检查点正在更新", "，请稍后再回退")),
            "Chinese-only busy copy must not be returned to the frontend"
        );
    }

    #[test]
    fn checkpoint_diff_busy_maps_to_marker_and_keeps_context() {
        let busy: anyhow::Error = checkpoints::CheckpointWorkspaceBusy.into();
        assert_eq!(map_diff_busy_error(busy), "CHECKPOINT_BUSY");
        let wrapped: anyhow::Error =
            anyhow::Error::new(checkpoints::CheckpointWorkspaceBusy).context("lock shadow repo");
        assert_eq!(map_diff_busy_error(wrapped), "CHECKPOINT_BUSY");
        assert_eq!(
            map_diff_busy_error(anyhow::anyhow!("boom")),
            "读取检查点差异失败: boom"
        );
    }

    /// The preserved-secrets disclosure stays count-only on the app side too
    /// (same as the CLI-side preserved_secrets_note, per CodeQL
    /// cleartext-logging): exactly once at each of the rewind and undo call
    /// sites, and the format strings interpolate only the count, never paths.
    /// The CLI side already has a matching pin (code.rs 6418+); this adds the
    /// app-side one — regressing to per-path printing must turn this red.
    #[test]
    fn preserved_secrets_disclosures_are_count_only_and_on_both_paths() {
        let source = include_str!("checkpoints.rs");
        // concat! splits the phrase so include_str cannot self-match here
        // (same technique as the CLI side).
        let rewind_text = concat!("本次回退保留了 {} 个被排除的敏感", "文件");
        let undo_text = concat!("本次反悔保留了 {} 个被排除的敏感", "文件");
        // Exactly one occurrence per call site: restore (rewind) and undo.
        assert_eq!(
            source.matches(rewind_text).count(),
            1,
            "rewind disclosure must stay a single count-only site"
        );
        assert_eq!(
            source.matches(undo_text).count(),
            1,
            "undo disclosure must stay a single count-only site"
        );
        // count-only: exactly two len() interpolations in the whole file (one
        // per path); regressing to per-path printing or interpolating the
        // whole list necessarily changes the count.
        assert_eq!(
            source
                .matches(concat!("preserved_secrets", ".len()"))
                .count(),
            2,
            "exactly the two disclosure sites may interpolate the count"
        );
        assert!(
            !source.contains(concat!("preserved_secrets", ":?"))
                && !source.contains(concat!("{preserved_", "secrets}")),
            "path-level or whole-list logging must not return"
        );
    }

    // Message is provided by the commands prelude re-export (the round-11
    // minor cluster re-added that re-export for the `Vec<Message>` parameter
    // of save_session_messages, and the production path sessions.rs consumes
    // it too); the test helper goes through the same entry point to stay
    // identical to production.
    use deepseek_tui::models::Message;
    // git 可用性探测与 feature 层测试共用（features/code_checkpoints 内唯一实现）。
    use checkpoints::git_available;

    fn meta(id: &str, turn: Option<u32>, kind: CheckpointKind) -> CheckpointMeta {
        CheckpointMeta {
            id: id.into(),
            turn,
            kind,
            label: String::new(),
            commit: format!("commit-{id}"),
            created_at: 0,
        }
    }

    /// 「回退到第 N 轮」= 定位 turn N+1 的 Turn 快照；同 turn 取先创建者，
    /// PreRestore 快照即使 turn 对得上也不得命中。
    #[test]
    fn rewind_plan_locates_first_created_turn_checkpoint() {
        let entries = vec![
            meta("c1-1", Some(1), CheckpointKind::Turn),
            // 防御：PreRestore 不带 turn（实际数据 turn=None），即便带也不得命中。
            meta("c9-9", Some(2), CheckpointKind::PreRestore),
            meta("c2-2", Some(2), CheckpointKind::Turn),
            meta("c3-3", Some(2), CheckpointKind::Turn),
        ];
        // 回退到第 1 轮 = 恢复 turn 2 快照，取同 turn 先创建的 c2-2。
        let plan = resolve_rewind_plan(entries, 1, false).expect("plan");
        assert!(!plan.degraded);
        assert_eq!(plan.checkpoint.expect("checkpoint").id, "c2-2");

        // N=0 = 恢复 turn 1 快照。
        let plan = resolve_rewind_plan(
            vec![
                meta("c1-1", Some(1), CheckpointKind::Turn),
                meta("c2-2", Some(2), CheckpointKind::Turn),
            ],
            0,
            false,
        )
        .expect("plan");
        assert_eq!(plan.checkpoint.expect("checkpoint").id, "c1-1");
    }

    /// 目标 turn 快照不存在：conversation_only=true 降级为仅对话回退并标记
    /// degraded；=false 如实报错。
    #[test]
    fn rewind_plan_degrades_or_errors_when_checkpoint_missing() {
        let entries = || vec![meta("c1-1", Some(1), CheckpointKind::Turn)];
        // 回退到第 5 轮 = turn 6 快照不存在（LRU 淘汰/当时快照失败）。
        let error = resolve_rewind_plan(entries(), 5, false).expect_err("must error");
        assert!(error.contains("第 6 轮"), "错误需指明缺失的 turn: {error}");

        let plan = resolve_rewind_plan(entries(), 5, true).expect("degraded plan");
        assert!(plan.degraded);
        assert!(plan.checkpoint.is_none());
    }

    /// conversation_only 严格生效：即便目标 turn 快照存在，调用方选择仅回退
    /// 对话时也绝不动代码（用户确认弹窗上看到的是「代码保持不变」）。
    #[test]
    fn rewind_plan_conversation_only_never_restores_code() {
        let entries = vec![
            meta("c1-1", Some(1), CheckpointKind::Turn),
            meta("c2-2", Some(2), CheckpointKind::Turn),
        ];
        let plan = resolve_rewind_plan(entries, 1, true).expect("degraded plan");
        assert!(plan.degraded);
        assert!(plan.checkpoint.is_none());
    }

    fn isolated_store(label: &str) -> (SessionStore, std::sync::MutexGuard<'static, ()>) {
        let guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let dir = std::env::temp_dir().join(format!(
            "pinvou3-rewind-gate-{label}-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        // SAFETY: 测试进程内由 ENV_LOCK 串行化所有 PINVOU3_HOME 改写（与
        // sessions/tests.rs 同款约定）。
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let store = SessionStore::boot().expect("boot SessionStore");
        (store, guard)
    }

    /// 同长覆写已被影子 index 暂存的执行根文件时，若写入落在一个时间戳 tick
    /// 内且 ext4 把刚释放的 inode 立刻复用，stat 与 index 缓存项完全一致，
    /// 后续 `add -A` 会信任旧 blob（新旧快照树相同 → 提交复用，新内容丢失）。
    /// 与 features/code_checkpoints 的 TestDir::write #590 加固同款：先写
    /// 兄弟临时文件（创建时旧 inode 仍在，编号必不相同）再 rename 覆盖，
    /// 与时间戳粒度和 inode 复用行为无关。
    fn rewrite_staged_file(path: &std::path::Path, content: &str) {
        let mut staging = path.as_os_str().to_os_string();
        staging.push(format!(
            ".pinvou3-new-{}",
            crate::platform::paths::tests::unique_suffix()
        ));
        let staging = std::path::PathBuf::from(staging);
        std::fs::write(&staging, content).expect("write staging file");
        std::fs::rename(&staging, path).expect("rename staging file over target");
    }

    /// 跨会话忙碌门：同执行根的其它会话忙碌 → 返回其标题；不忙碌、
    /// 不同根、自身忙碌都不拦截。非 code 会话（plain/scheduled）同根且在途
    /// 也拦截——门看的是「谁在往这个目录写文件」，不是会话类型。
    #[test]
    fn busy_gate_flags_only_busy_code_peers_on_same_root() {
        let (store, _g) = isolated_store("peer");
        let project = std::env::temp_dir().join(format!(
            "pinvou3-rewind-gate-proj-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&project).expect("project dir");
        let alice = store
            .create_new("/model".into(), None, project.clone())
            .expect("create alice");
        let bob = store
            .create_new("/model".into(), None, project.clone())
            .expect("create bob");
        let (alice_id, bob_id) = (alice.metadata.id.clone(), bob.metadata.id.clone());

        // 两个会话绑定同一项目目录（共享执行根）。
        let bound = project.clone();
        let (a, b) = (alice_id.clone(), bob_id.clone());
        store.set_execution_root_resolver(Arc::new(move |id: &str| {
            if id == a || id == b {
                Some(bound.clone())
            } else {
                None
            }
        }));

        // bob 忙碌 → 命中其标题。
        let busy_bob = bob_id.clone();
        let hit =
            busy_peer_on_same_execution_root(&store, &alice_id, &project, |id| id == busy_bob)
                .expect("gate");
        assert_eq!(hit, Some(bob.metadata.title.clone()));

        // 不忙碌 → 放行。
        let none =
            busy_peer_on_same_execution_root(&store, &alice_id, &project, |_| false).expect("gate");
        assert_eq!(none, None);

        // 自身忙碌不算（门只看其它会话）。
        let busy_alice = alice_id.clone();
        let none =
            busy_peer_on_same_execution_root(&store, &alice_id, &project, |id| id == busy_alice)
                .expect("gate");
        assert_eq!(none, None);

        // 非 code 会话（plain）同根且在途同样拦截：它会往同一目录写文件。
        let only_alice = alice_id.clone();
        store.set_code_session_predicate(Arc::new(move |id: &str| id == only_alice));
        let busy_bob = bob_id.clone();
        let hit =
            busy_peer_on_same_execution_root(&store, &alice_id, &project, |id| id == busy_bob)
                .expect("gate");
        assert_eq!(hit, Some(bob.metadata.title.clone()));
    }

    /// An aux session (aux-) is not intercepted even when bound to the same
    /// execution root and streaming an answer (PR #433 round-20 Major-1):
    /// under the scoped-read-only semantics it cannot write files into the
    /// directory, so the busy gate's premise structurally does not hold for
    /// it. Note
    /// (round-22 correction): the production root resolver always returns
    /// None for aux ids (no codex record, and no workspace binding sidecar is
    /// written), so the aux root always resolves to the private
    /// `sessions/aux-<id>/workspace`, and the same-root-as-main scenario is
    /// unreachable in production — the resolver binding below is a
    /// hypothetical configuration that production could never produce for an
    /// aux; what this test pins is the defensive exclusion itself, not a
    /// mis-lock that ever really happened.
    #[test]
    fn busy_gate_ignores_busy_aux_peers_on_same_root() {
        let (store, _g) = isolated_store("aux-peer");
        let project = std::env::temp_dir().join(format!(
            "pinvou3-rewind-gate-aux-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&project).expect("project dir");
        let main = store
            .create_new("/model".into(), None, project.clone())
            .expect("create main");
        let main_id = main.metadata.id.clone();
        let aux = store
            .get_or_create_aux_session(&main_id)
            .expect("create aux");

        // Defensive configuration: the production root resolver always returns
        // None for aux ids (see the test doc comment); here the aux is
        // explicitly given the same root as the main session, purely to pin
        // the exclusion logic itself.
        let bound = project.clone();
        let (m, x) = (main_id.clone(), aux.id.clone());
        store.set_execution_root_resolver(Arc::new(move |id: &str| {
            if id == m || id == x {
                Some(bound.clone())
            } else {
                None
            }
        }));

        // The aux session is streaming an answer (busy evaluates true) -> not intercepted.
        let busy_aux = aux.id.clone();
        let none =
            busy_peer_on_same_execution_root(&store, &main_id, &project, |id| id == busy_aux)
                .expect("gate");
        assert_eq!(none, None, "busy aux peer must not block the main session");

        // Control: a busy ordinary session on the same root still blocks (the
        // aux exclusion did not weaken existing semantics).
        let bob = store
            .create_new("/model".into(), None, project.clone())
            .expect("create bob");
        let bound2 = project.clone();
        let (m2, b2) = (main_id.clone(), bob.metadata.id.clone());
        store.set_execution_root_resolver(Arc::new(move |id: &str| {
            if id == m2 || id == b2 {
                Some(bound2.clone())
            } else {
                None
            }
        }));
        let busy_bob = bob.metadata.id.clone();
        let hit = busy_peer_on_same_execution_root(&store, &main_id, &project, |id| id == busy_bob)
            .expect("gate");
        assert_eq!(hit, Some(bob.metadata.title.clone()));
    }

    /// 不同执行根的会话忙碌不影响本根回退。
    #[test]
    fn busy_gate_ignores_peers_on_other_roots() {
        let (store, _g) = isolated_store("other-root");
        let project = std::env::temp_dir().join(format!(
            "pinvou3-rewind-gate-p1-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        let other = std::env::temp_dir().join(format!(
            "pinvou3-rewind-gate-p2-{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&project).expect("project dir");
        std::fs::create_dir_all(&other).expect("other dir");
        let alice = store
            .create_new("/model".into(), None, project.clone())
            .expect("create alice");
        let carol = store
            .create_new("/model".into(), None, other.clone())
            .expect("create carol");
        let (alice_id, carol_id) = (alice.metadata.id.clone(), carol.metadata.id.clone());

        // alice 绑 project，carol 绑 other（不同执行根）。
        let (a, c) = (alice_id.clone(), carol_id.clone());
        let (p, o) = (project.clone(), other.clone());
        store.set_execution_root_resolver(Arc::new(move |id: &str| {
            if id == a {
                Some(p.clone())
            } else if id == c {
                Some(o.clone())
            } else {
                None
            }
        }));
        let code_ids = [alice_id.clone(), carol_id.clone()];
        store.set_code_session_predicate(Arc::new(move |id: &str| {
            code_ids.iter().any(|candidate| candidate == id)
        }));

        let busy_carol = carol_id.clone();
        let none =
            busy_peer_on_same_execution_root(&store, &alice_id, &project, |id| id == busy_carol)
                .expect("gate");
        assert_eq!(none, None, "不同执行根的忙碌会话不得拦截");
    }

    /// 编排层 P0 场景：旧分支 turn 1..3 的快照在回退到第 1 轮后被作废，
    /// index 不再含 turn > keep_turns 的 Turn 条目；重新创作打同号新快照后，
    /// first-wins 对齐命中的必须是新分支快照而不是被遗弃分支的旧快照。
    #[test]
    fn rewind_invalidate_unshadows_recreated_turn_branch() {
        if !git_available() {
            return;
        }
        let suffix = format!(
            "{}-{}",
            std::process::id(),
            crate::platform::paths::tests::unique_suffix()
        );
        let ledger = std::env::temp_dir().join(format!("pinvou3-rewind-inval-ledger-{suffix}"));
        let exec = std::env::temp_dir().join(format!("pinvou3-rewind-inval-exec-{suffix}"));
        std::fs::create_dir_all(&ledger).expect("ledger dir");
        std::fs::create_dir_all(&exec).expect("exec dir");

        // 旧分支：turn 1/2/3 各打一个 Turn 快照（模拟会话进行到第 3 轮）。
        std::fs::write(exec.join("a.txt"), "0\n").expect("write");
        checkpoints::create_checkpoint(&ledger, &exec, Some(1), CheckpointKind::Turn, "t1")
            .expect("c1");
        rewrite_staged_file(&exec.join("a.txt"), "1\n");
        let old_t2 =
            checkpoints::create_checkpoint(&ledger, &exec, Some(2), CheckpointKind::Turn, "t2")
                .expect("c2");
        rewrite_staged_file(&exec.join("a.txt"), "2\n");
        checkpoints::create_checkpoint(&ledger, &exec, Some(3), CheckpointKind::Turn, "t3")
            .expect("c3");

        // 回退到第 1 轮（编排层在 restore + 截断成功后调用的正是本函数）。
        invalidate_abandoned_turn_checkpoints(&ledger, 1);
        let listed = checkpoints::list_checkpoints(&ledger).expect("list");
        assert!(
            listed
                .iter()
                .all(|entry| !(entry.kind == CheckpointKind::Turn
                    && entry.turn.is_some_and(|turn| turn > 1))),
            "回退后 index 不得残留 turn > keep_turns 的 Turn 条目: {listed:?}"
        );

        // 重新创作：新分支的 turn 2 打新快照。若旧 t2 未作废，find 会先命中它。
        std::fs::write(exec.join("a.txt"), "new-branch\n").expect("write");
        let new_t2 =
            checkpoints::create_checkpoint(&ledger, &exec, Some(2), CheckpointKind::Turn, "t2-new")
                .expect("c2 new");
        assert_ne!(old_t2.id, new_t2.id);
        let plan = resolve_rewind_plan(
            checkpoints::list_checkpoints(&ledger).expect("list"),
            1,
            false,
        )
        .expect("plan");
        assert_eq!(
            plan.checkpoint.expect("checkpoint").id,
            new_t2.id,
            "再次回退到第 1 轮必须命中新分支的 turn 2 快照"
        );

        let _ = std::fs::remove_dir_all(&ledger);
        let _ = std::fs::remove_dir_all(&exec);
    }

    // ── 回退反悔（rewind_undo_state / undo_last_rewind 编排件）──────────────

    // Message is imported once at the top of this test module; the
    // rewind-undo section only adds ContentBlock.
    use deepseek_tui::models::ContentBlock;

    fn user_msg(text: &str) -> Message {
        Message {
            role: "user".into(),
            content: vec![ContentBlock::Text {
                text: text.into(),
                cache_control: None,
            }],
        }
    }

    fn assistant_msg(text: &str) -> Message {
        Message {
            role: "assistant".into(),
            content: vec![ContentBlock::Text {
                text: text.into(),
                cache_control: None,
            }],
        }
    }

    /// 造一个带两轮对话、且已回退到第 1 轮的 code 会话；返回 (store, guard, 会话 id)。
    fn rewound_code_session(
        label: &str,
    ) -> (SessionStore, std::sync::MutexGuard<'static, ()>, String) {
        let (store, guard) = isolated_store(label);
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let code_id = id.clone();
        store.set_code_session_predicate(Arc::new(move |candidate: &str| candidate == code_id));
        store
            .update_messages(
                &id,
                vec![
                    user_msg("第一轮"),
                    assistant_msg("答一"),
                    user_msg("第二轮"),
                    assistant_msg("答二"),
                ],
            )
            .expect("seed transcript");
        store
            .truncate_to_user_turn(&id, 1, None)
            .expect("rewind to turn 1");
        (store, guard, id)
    }

    /// undo 条件①③满足但回退后发过新轮次（条件②破）→ None。
    #[test]
    fn undo_state_none_after_new_turn_since_rewind() {
        let (store, _g, id) = rewound_code_session("undo-new-turn");
        store
            .update_messages(
                &id,
                vec![
                    user_msg("第一轮"),
                    assistant_msg("答一"),
                    user_msg("新分支"),
                ],
            )
            .expect("append new turn");
        // 条件①: sidecar 有记录；条件③ 与本断言无关（ledger 无 checkpoint 也会先被
        // 条件②挡住）——直接验证 inner 返回 None。
        assert_eq!(
            rewind_undo_state_inner(&store, &id).expect("state"),
            None,
            "回退后发过新轮次必须不可反悔"
        );
    }

    /// undo 条件①破（无回退备份记录）→ None。
    #[test]
    fn undo_state_none_without_backup_record() {
        let (store, _g) = isolated_store("undo-no-record");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let code_id = id.clone();
        store.set_code_session_predicate(Arc::new(move |candidate: &str| candidate == code_id));
        store
            .update_messages(&id, vec![user_msg("第一轮"), assistant_msg("答一")])
            .expect("seed");
        assert_eq!(rewind_undo_state_inner(&store, &id).expect("state"), None);
    }

    /// 非原生代码会话 → None（不报错）。
    #[test]
    fn undo_state_none_for_non_code_session() {
        let (store, _g) = isolated_store("undo-non-code");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        // 谓词不含该会话（plain 会话）。
        store.set_code_session_predicate(Arc::new(|_: &str| false));
        assert_eq!(
            rewind_undo_state_inner(&store, &session.metadata.id).expect("state"),
            None
        );
    }

    /// undo 条件③破（记录绑定的 PreRestore 已被 LRU 淘汰）→ None；
    /// 条件齐全 → Some 且字段正确。顺带覆盖 rewind→undo 编排往返：
    /// 代码与对话都回到 rewind 前。
    #[test]
    fn undo_state_conditions_and_rewind_undo_round_trip() {
        if !git_available() {
            return;
        }
        let (store, _g) = isolated_store("undo-round-trip");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let code_id = id.clone();
        store.set_code_session_predicate(Arc::new(move |candidate: &str| candidate == code_id));
        store
            .update_messages(
                &id,
                vec![
                    user_msg("第一轮"),
                    assistant_msg("答一"),
                    user_msg("第二轮"),
                    assistant_msg("答二"),
                ],
            )
            .expect("seed transcript");
        // 该会话两根相同（未绑项目）：checkpoint 账本落会话私有目录。
        let roots = store.session_roots(&id).expect("roots");
        let ledger = roots.ledger.clone();
        let exec = roots.execution.clone();
        std::fs::create_dir_all(&ledger).expect("ledger dir");
        std::fs::write(exec.join("code.txt"), "v2\n").expect("write v2");
        // 镜像 rewind_to_turn 步骤 1：恢复代码前强制的 PreRestore（内容 = rewind 前 v2）。
        let pre_restore = checkpoints::create_checkpoint(
            &ledger,
            &exec,
            None,
            CheckpointKind::PreRestore,
            "回滚点",
        )
        .expect("pre-restore checkpoint");
        // 镜像步骤 2：截断对话，记录绑定本次回退的 PreRestore。
        store
            .truncate_to_user_turn(&id, 1, Some(pre_restore.id.clone()))
            .expect("rewind to turn 1");
        // 模拟 rewind 的代码侧结果：执行根已是回退后状态 v1。
        rewrite_staged_file(&exec.join("code.txt"), "v1\n");

        // 条件齐全 → Some，字段正确（被截 1 轮，checkpoint_id 为记录绑定的 PreRestore）。
        let info = rewind_undo_state_inner(&store, &id)
            .expect("state")
            .expect("undoable");
        assert_eq!(info.checkpoint_id.as_deref(), Some(pre_restore.id.as_str()));
        assert_eq!(info.kept_turns, 1);
        assert_eq!(info.rewound_turns, 1);
        assert!(!info.rewound_at.is_empty());

        // 编排往返（镜像 undo_last_rewind 的步骤 1/2；State/EnginePool 无法在
        // 单元测试构造，命令本体仅是这段顺序 + 忙碌门 + evict）：
        checkpoints::restore_checkpoint(&ledger, &exec, &pre_restore.id)
            .expect("restore code to pre-restore");
        let restored = store
            .restore_rewound_turns(&id)
            .expect("restore conversation");
        assert_eq!(restored, 2);
        // 代码与对话都回到 rewind 前。
        assert_eq!(
            std::fs::read_to_string(exec.join("code.txt")).expect("read"),
            "v2\n"
        );
        assert_eq!(
            store.load(&id).expect("load").messages,
            vec![
                user_msg("第一轮"),
                assistant_msg("答一"),
                user_msg("第二轮"),
                assistant_msg("答二"),
            ]
        );
        // 记录已消费 → 不再可反悔；对称语义：restore 又打了一条 PreRestore，
        // 「反悔的反悔」在代码侧仍可恢复（index 里 PreRestore 仍在）。
        assert_eq!(rewind_undo_state_inner(&store, &id).expect("state"), None);
        assert!(
            checkpoints::list_checkpoints(&ledger)
                .expect("list")
                .iter()
                .any(|entry| entry.kind == CheckpointKind::PreRestore)
        );

        let _ = std::fs::remove_dir_all(&ledger);
    }

    /// M1 回归：仅对话降级回退（无代码快照）的记录不绑定 PreRestore——undo 只
    /// 还原对话，绝不因 index 里存在其它回退留下的 PreRestore 而误动代码。
    #[test]
    fn degraded_rewind_undo_never_restores_code() {
        if !git_available() {
            return;
        }
        let (store, _g, id) = rewound_code_session("undo-degraded");
        let roots = store.session_roots(&id).expect("roots");
        let ledger = roots.ledger.clone();
        let exec = roots.execution.clone();
        std::fs::create_dir_all(&ledger).expect("ledger dir");
        std::fs::write(exec.join("code.txt"), "user-work\n").expect("write");
        // 一次更早的完整回退留下的 PreRestore（与本次降级回退无关）。
        checkpoints::create_checkpoint(
            &ledger,
            &exec,
            None,
            CheckpointKind::PreRestore,
            "无关回滚点",
        )
        .expect("unrelated pre-restore");
        std::fs::write(exec.join("code.txt"), "user-work-new\n").expect("write new");

        // 降级记录（rewound_code_session 以 None 绑定截断）：undo 状态可用但
        // checkpoint_id 必须是 None——不能错配到上面那条无关回滚点。
        let info = rewind_undo_state_inner(&store, &id)
            .expect("state")
            .expect("degraded undo available");
        assert_eq!(info.checkpoint_id, None, "降级回退的 undo 不得恢复代码");

        // undo 只追加对话：代码文件保持用户新作的内容。
        let restored = store
            .restore_rewound_turns(&id)
            .expect("restore conversation");
        assert_eq!(restored, 2);
        assert_eq!(
            std::fs::read_to_string(exec.join("code.txt")).expect("read"),
            "user-work-new\n",
            "降级回退的 undo 不得触碰代码"
        );
        let _ = std::fs::remove_dir_all(&ledger);
    }

    /// M2 回归：undo 步骤 1 会新打一条更晚的 PreRestore；undo 候选必须仍绑定
    /// 原记录里的回滚点，重试不得漂移到新快照（否则把代码恢复回已回退状态）。
    #[test]
    fn undo_target_stays_bound_after_later_pre_restore() {
        if !git_available() {
            return;
        }
        let (store, _g) = isolated_store("undo-retry");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let code_id = id.clone();
        store.set_code_session_predicate(Arc::new(move |candidate: &str| candidate == code_id));
        store
            .update_messages(
                &id,
                vec![
                    user_msg("第一轮"),
                    assistant_msg("答一"),
                    user_msg("第二轮"),
                    assistant_msg("答二"),
                ],
            )
            .expect("seed transcript");
        let roots = store.session_roots(&id).expect("roots");
        let ledger = roots.ledger.clone();
        let exec = roots.execution.clone();
        std::fs::create_dir_all(&ledger).expect("ledger dir");
        std::fs::write(exec.join("code.txt"), "v2\n").expect("write v2");
        let bound = checkpoints::create_checkpoint(
            &ledger,
            &exec,
            None,
            CheckpointKind::PreRestore,
            "回滚点",
        )
        .expect("bound pre-restore");
        store
            .truncate_to_user_turn(&id, 1, Some(bound.id.clone()))
            .expect("rewind to turn 1");
        // 模拟 undo 步骤 1 已成功、步骤 2 失败：restore 内部新打的更晚 PreRestore。
        rewrite_staged_file(&exec.join("code.txt"), "v1\n");
        let poisoned = checkpoints::create_checkpoint(
            &ledger,
            &exec,
            None,
            CheckpointKind::PreRestore,
            "undo 步骤 1 的副作用快照",
        )
        .expect("poisoning pre-restore");
        assert_ne!(bound.id, poisoned.id);

        // 重试 undo：候选仍是绑定的回滚点，不是更晚的那条。
        let info = rewind_undo_state_inner(&store, &id)
            .expect("state")
            .expect("retry undoable");
        assert_eq!(
            info.checkpoint_id.as_deref(),
            Some(bound.id.as_str()),
            "undo 目标不得漂移到 undo 自己新打的 PreRestore"
        );
        let _ = std::fs::remove_dir_all(&ledger);
    }

    /// m4 回归：回退后编辑了保留尾部的 assistant 回复（turn 数不变）→ revision
    /// 不再匹配截断时的记录，如实不可反悔（弱代理时代会错误放行）。
    #[test]
    fn undo_state_none_after_tail_edit_since_rewind() {
        let (store, _g, id) = rewound_code_session("undo-tail-edit");
        store
            .update_messages(
                &id,
                vec![user_msg("第一轮"), assistant_msg("答一（已编辑）")],
            )
            .expect("edit tail");
        assert_eq!(
            rewind_undo_state_inner(&store, &id).expect("state"),
            None,
            "回退后尾部被编辑必须不可反悔"
        );
        // restore 路径在 mutation 锁内复核，同样拒绝。错误文案锚定「不可反悔」
        // 字样——undo_last_rewind 的失败分类依赖它区分「条件已破（不可重试）」
        // 与「IO 失败（可重试）」，改文案必须先改分类逻辑（评审 nit）。
        let error = store.restore_rewound_turns(&id).expect_err("must refuse");
        assert!(
            format!("{error:#}").contains("不可反悔"),
            "条件已破的错误必须含「不可反悔」字样（undo 分类契约）: {error:#}"
        );
    }

    /// undo 条件③单独为否：记录绑定了 PreRestore 但该条目已不在 index（LRU
    /// 淘汰）→ None。独立成测试：`isolated_store` 持有进程级 ENV_LOCK 直到
    /// guard drop，同一测试内二次调用会自死锁（std::sync::Mutex 不可重入）。
    #[test]
    fn undo_state_none_without_pre_restore_checkpoint() {
        let (store, _g) = isolated_store("undo-no-prerestore");
        let session = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create");
        let id = session.metadata.id.clone();
        let code_id = id.clone();
        store.set_code_session_predicate(Arc::new(move |candidate: &str| candidate == code_id));
        store
            .update_messages(
                &id,
                vec![
                    user_msg("第一轮"),
                    assistant_msg("答一"),
                    user_msg("第二轮"),
                    assistant_msg("答二"),
                ],
            )
            .expect("seed transcript");
        // 绑定一个不存在的 checkpoint（等价于绑定后又被淘汰）。
        store
            .truncate_to_user_turn(&id, 1, Some("c999-1".into()))
            .expect("rewind to turn 1");
        let ledger = store.session_roots(&id).expect("roots").ledger;
        assert_eq!(
            resolve_rewind_undo_state(&store, &ledger, &id).expect("state"),
            None,
            "绑定的 PreRestore 不在 index 时必须不可反悔"
        );
    }

    /// 旧格式 sidecar 记录（修复前写入，无 preRestoreCheckpointId /
    /// truncatedRevision 字段）的 serde 兼容：#[serde(default)] 落 None/空串，
    /// undo 退回 turn 数弱代理、代码侧不恢复（checkpoint_id = None）。
    #[test]
    fn legacy_backup_record_without_binding_still_loads() {
        let (store, _g, id) = rewound_code_session("undo-legacy");
        // 用旧格式 JSON 覆盖 sidecar（模拟修复前的记录）。
        let session = store.load(&id).expect("load");
        let removed: Vec<Message> = vec![user_msg("第二轮"), assistant_msg("答二")];
        let legacy = serde_json::json!({
            id.clone(): [{
                "rewoundAt": "2026-08-21T10:00:00Z",
                "originalRevision": "legacy",
                "keptTurns": 1,
                "removedMessages": removed,
            }]
        });
        let sidecar = crate::platform::paths::sessions_root().join("_rewound_turns.json");
        std::fs::write(&sidecar, serde_json::to_vec_pretty(&legacy).expect("json"))
            .expect("write legacy sidecar");

        // 旧记录可读：无绑定 → 仅对话反悔；revision 校验跳过（空串哨兵）。
        let ledger = store.session_roots(&id).expect("roots").ledger;
        let info = resolve_rewind_undo_state(&store, &ledger, &id)
            .expect("state")
            .expect("legacy record undoable");
        assert_eq!(info.checkpoint_id, None, "旧记录无绑定，undo 不得恢复代码");
        let restored = store.restore_rewound_turns(&id).expect("legacy restore");
        assert_eq!(restored, 2);
        assert_eq!(
            store.load(&id).expect("load").messages.len(),
            session.messages.len() + 2
        );
    }
    /// r17 review: the backup admission precheck had no pin on either
    /// orchestrator — deleting the precheck block left the entire suite
    /// green while re-arming the restored-then-refused deadlock the
    /// precheck exists to close (the PR's own r12-M2 gap class). This pin
    /// is scoped to the `rewind_to_turn` production region, so a call in
    /// test code cannot satisfy it, and holds the orchestration order:
    /// admission must run before the workspace restore.
    #[test]
    fn rewind_precheck_stays_wired_before_the_restore() {
        let source = include_str!("checkpoints.rs");
        let start = source
            .find("pub async fn rewind_to_turn")
            .expect("rewind_to_turn must exist");
        let region = &source[start..];
        let precheck = region
            .find("precheck_rewind_truncate(&session_id_precheck, keep_turns")
            .expect("the backup admission precheck must stay wired in rewind_to_turn");
        let restore = region
            .find("checkpoints::restore_checkpoint")
            .expect("the restore step must stay present");
        assert!(
            precheck < restore,
            "the precheck must run before any workspace restore (orchestration order is the fix)"
        );
    }
    /// limits-audit review P2: the precheck-then-refused race is closed by
    /// holding the cross-process rewind flock as an operation-level admission
    /// token — acquired BEFORE the precheck, passed into the locked truncate
    /// variant, and released only after the truncate returns. Moving the
    /// acquisition after the precheck (or dropping the guard before the
    /// truncate) re-opens the window where a concurrent writer consumes the
    /// budget between projection and landing, restoring the
    /// restored-then-refused deadlock and the retry's polluted PreRestore
    /// binding. Same source-scan shape as the precheck pin above; the region
    /// is the `rewind_to_turn` production body, so test code cannot satisfy
    /// it.
    #[test]
    fn rewind_admission_lock_spans_precheck_through_truncate() {
        let source = include_str!("checkpoints.rs");
        let start = source
            .find("pub async fn rewind_to_turn")
            .expect("rewind_to_turn must exist");
        let end = source[start..]
            .find("pub struct RewindUndoInfo")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let flock = region
            .find("crate::features::sessions::lock_rewound_turns_file()")
            .expect("rewind_to_turn must take the operation-level admission flock itself");
        let precheck = region
            .find("precheck_rewind_truncate(&session_id_precheck, keep_turns")
            .expect("the backup admission precheck must stay wired");
        let truncate = region
            .find("truncate_to_user_turn_locked(")
            .expect("the truncate must go through the locked variant that receives the held guard");
        let guard_arg = region
            .find("&admission,")
            .expect("the locked truncate must receive the held admission guard");
        let drop_guard = region
            .find("drop(admission);")
            .expect("the admission guard must be released at a deterministic point");
        assert!(
            flock < precheck,
            "the admission flock must be acquired BEFORE the precheck (the whole point: the concurrent second rewind is refused before any irreversible change)"
        );
        assert!(
            guard_arg < drop_guard && truncate < drop_guard,
            "the admission guard must be released only AFTER the truncate landing (release earlier re-opens the precheck-truncate window)"
        );
    }
    /// limits-audit review P2 (undo direction): the undo orchestrator used to
    /// restore the working tree FIRST and only then enter
    /// `restore_rewound_turns`, which acquires scheduled_mutation → backup
    /// mutex → cross-process flock inside. The sidecar flock is global, so a
    /// competing rewind on a DIFFERENT execution root (beyond this command's
    /// root guard) could park the undo for the bounded wait after the code
    /// was already restored, then fail there — tree restored, transcript not,
    /// while also pinning the mutation lock forward rewind needs. The pin
    /// holds the fixed order in the `undo_last_rewind` production region:
    /// admission flock → undoability precheck → code restore → locked
    /// transcript restore, guard released only after that restore returns,
    /// and the self-locking public restore variant must stay gone.
    #[test]
    fn undo_admission_lock_spans_the_precheck_through_both_restores() {
        let source = include_str!("checkpoints.rs");
        let start = source
            .find("pub async fn undo_last_rewind")
            .expect("undo_last_rewind must exist");
        let end = source[start..]
            .find("#[cfg(test)]")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let flock = region
            .find("crate::features::sessions::lock_rewound_turns_file()")
            .expect("undo_last_rewind must take the operation-level admission flock itself");
        let precheck = region
            .find("resolve_rewind_undo_state(&store_probe")
            .expect("the undoability precheck must stay wired");
        let code_restore = region
            .find("checkpoints::restore_checkpoint")
            .expect("the working-tree restore step must stay present");
        let transcript_restore = region
            .find("restore_rewound_turns_locked(")
            .expect("the transcript restore must go through the locked variant that receives the held guard");
        let guard_arg = region
            .find("&admission)")
            .expect("the locked restore must receive the held admission guard");
        let drop_guard = region
            .find("drop(admission);")
            .expect("the admission guard must be released at a deterministic point");
        assert!(
            flock < precheck && precheck < code_restore && code_restore < transcript_restore,
            "admission must precede the precheck, and no workspace or transcript mutation may precede admission (fail closed with the tree untouched)"
        );
        assert!(
            guard_arg < drop_guard && transcript_restore < drop_guard,
            "the admission guard must be released only AFTER the transcript restore returns"
        );
        assert!(
            !region.contains("restore_rewound_turns("),
            "undo must not call the self-locking public restore (it would re-acquire the held flock = self-timeout)"
        );
    }
}
