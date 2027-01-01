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

/// Turn 开始前的影子 git checkpoint 前奏，`chat` 与 `accept_plan`（均发送真实
/// 用户消息，与底座 era 计数 `count_user_turns` 同口径）共用。流程：执行根体积门 →
/// turn 序号计数 → `create_checkpoint` → 失败/alias 冲突按级别记日志。失败/
/// 超预算不阻断 turn（设计 §5 降级语义）。返回本轮成功登记的快照 id；发送
/// 失败时调用方按 id 精确作废「未成活」快照（评审 M5，见各自 Err 分支）。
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
        Ok(Ok(Some(meta))) => Some(meta.id),
        Ok(Ok(None)) => {
            log::info!(
                "[pinvou3][{caller}] checkpoint skipped sid={session_id}: execution root over snapshot size budget or not fully readable (see earlier checkpoint estimate log)"
            );
            None
        }
        Ok(Err(error)) => {
            // git alias 冲突（大小写不敏感目录下 Makefile/makefile 共存）会让
            // 该会话每轮快照都失败、永久没有回退入口——error 级显式上报，
            // 不静默 warn（评审 M1）。
            if format!("{error:#}").contains("alias") {
                log::error!(
                    "[pinvou3][{caller}] checkpoint failed (git alias conflict, session has no rewind entries) sid={session_id}: {error:#}"
                );
            } else {
                log::warn!("[pinvou3][{caller}] checkpoint failed sid={session_id}: {error:#}")
            }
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

/// Command-layer response for `checkpoint_diff`: the feature-layer diff plus
/// the execution root's generation at read time (PR #1025 review P2).
/// `rewind_to_turn` uses that generation as the preview-freshness credential:
/// any same-root turn reserved after the preview — including a peer turn that
/// started and finished entirely inside the rewind admission-wait window,
/// which the in-flight busy gate cannot see — advances the generation and
/// makes this rewind refused, so the caller re-fetches a fresh preview.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointDiffView {
    #[serde(flatten)]
    pub diff: CheckpointDiff,
    /// The execution root's turn-reservation generation at diff read time
    /// (`None` when the execution root cannot be resolved — the rewind side
    /// likewise treats an unresolvable root as carrying no credential).
    pub root_generation: Option<u64>,
}

#[tauri::command]
pub async fn checkpoint_diff(
    session_id: String,
    checkpoint_id: String,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<CheckpointDiffView, String> {
    let (ledger, execution) = resolve_code_session_roots(&session_id, &store)?;
    // The generation is sampled BEFORE the busy gates (PR #1025 review
    // 6585027595 P2): the pre-fix order checked idleness first, so a peer
    // turn reserving in that gap incremented the generation, wrote files
    // after the diff was taken and finished before the user confirmed — the
    // rewind then saw an idle root and the SAME generation on both sides, and
    // a preview that never reflected the peer's writes passed the freshness
    // credential. Sampling first puts that peer inside the bracketed interval
    // below; a peer starting after the sample remains the rewind-time
    // generation comparison's job (rewind_preview_is_fresh).
    let root_generation = pool.execution_root_generation(&execution);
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
    // The blocking diff owns the root paths; the interval's second sample
    // needs the execution root after the join, so keep a clone.
    let execution_after = execution.clone();
    let diff = tauri::async_runtime::spawn_blocking(move || {
        // `false`: the webview renders only the `changes` list (RewindChip);
        // generating the unified diff here would cost a full `git diff` per
        // preview open for bytes nothing reads. The patch surface is the
        // CLI's, whose caller passes `true`.
        checkpoints::diff_checkpoint(&ledger, &execution, &checkpoint_id, false)
            .map_err(|error| format!("读取检查点差异失败: {error:#}"))
    })
    .await
    .map_err(|error| format!("读取检查点差异任务失败: {error}"))??;
    // Stable preview interval: a same-root turn reserved anywhere between the
    // first sample and this second read (after the blocking diff) makes the
    // diff a race snapshot rather than a settled preview. Fail the preview
    // instead of handing out a credential over a moving tree; the caller
    // retries and the dialog re-fetches.
    let generation_after_diff = pool.execution_root_generation(&execution_after);
    if !preview_interval_is_stable(root_generation, generation_after_diff) {
        return Err(
            "项目目录在预览期间发生了变化（例如其它会话写入了同一目录），变更预览可能不完整；请稍后重试以获取完整预览"
                .to_string(),
        );
    }
    Ok(CheckpointDiffView {
        diff,
        root_generation: Some(root_generation),
    })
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
/// turn N+1's Turn snapshot; entries are in ascending creation order; a
/// missing snapshot errors as-is.
///
/// A healthy ledger holds at most one Turn entry per turn number
/// (invalidation removes the entry and deletes its ref rather than flagging
/// it), so two same-number entries can only come from an interrupted
/// invalidation — the truncation was committed but entry cleanup was
/// interrupted, and the stale-reconciliation evidence cannot distinguish
/// "never truncated" (old and new first-turn content are identical). In that
/// window first-wins would select the old abandoned-branch snapshot and
/// restore a workspace unrelated to the current conversation branch, so an
/// ambiguous match is refused outright (PR #1025 review P2): no code is
/// touched, the error is reported as-is, and the user either rewinds the
/// conversation only or retries (the next reconciliation resolves the
/// resolvable duplicates).
#[derive(Debug)]
struct RewindPlan {
    checkpoint: Option<CheckpointMeta>,
    degraded: bool,
}

/// Round-34 P1-1 pure core of the preview-freshness gate: the confirmed
/// preview is fresh iff the rewind carries no credential (`None` — older
/// callers, conversation-only flows and unresolvable roots skip the check)
/// or it matches the PRE-reservation root generation captured inside
/// `establish_execution_root_rewind`'s critical section. That capture
/// excludes the rewind's own reservation, so a quiet rewind passes, only
/// genuinely intervening same-root work (any reservation granted after the
/// preview, even a turn that already finished) mismatches, and after a
/// refusal a refreshed preview taken at the advanced generation lets the
/// reconfirmation succeed.
fn rewind_preview_is_fresh(
    preview_root_generation: Option<u64>,
    pre_reservation_root_generation: u64,
) -> bool {
    preview_root_generation.is_none_or(|preview| preview == pre_reservation_root_generation)
}

/// PR #1025 review 6585027595 P2 pure core of the stable-preview-interval
/// check: the preview credential is only trustworthy when no same-root turn
/// was reserved anywhere between the first sample (taken before the activity
/// checks) and the second sample (taken after the blocking diff).
fn preview_interval_is_stable(before: u64, after: u64) -> bool {
    before == after
}

/// PR #1025 review 6585027595 P1 pure core of the preview-identity gate: a
/// code-restoring rewind may only apply the checkpoint the user actually
/// previewed. The frontend previews the FIRST same-turn snapshot
/// (checkpoints.js first-wins over the ascending list) while the rewind's
/// stale reconciliation runs BEFORE the plan resolution and can invalidate
/// exactly that snapshot — the plan then resolves a DIFFERENT same-turn
/// snapshot with an UNCHANGED generation, so the generation credential alone
/// cannot catch it and restoring would apply content the user never saw.
/// `plan.checkpoint` is None for conversation-only and degraded rewinds —
/// nothing is restored, so there is nothing to compare. An absent previewed
/// id fails closed (mirroring the generation credential's stance: a missing
/// credential must not skip the check), and any id other than the resolved
/// restore target refuses so the caller re-opens the confirm dialog with a
/// fresh preview.
fn confirmed_preview_matches_plan(
    preview_checkpoint_id: Option<&str>,
    plan: &RewindPlan,
) -> Result<(), String> {
    let Some(checkpoint) = plan.checkpoint.as_ref() else {
        return Ok(());
    };
    if preview_checkpoint_id != Some(checkpoint.id.as_str()) {
        return Err(format!(
            "确认的预览与本次回退将恢复的检查点不一致（预览: {}，将恢复: {}）：预览之后该轮的快照被重新对账，为避免恢复未预览到的内容已中止回退；请重新打开确认弹窗刷新预览后再次确认",
            preview_checkpoint_id.unwrap_or("未提供"),
            checkpoint.id
        ));
    }
    Ok(())
}

fn resolve_rewind_plan(
    entries: Vec<CheckpointMeta>,
    keep_turns: u32,
    conversation_only: bool,
) -> Result<RewindPlan, String> {
    // conversation_only 优先：调用方明确仅回退对话（前端「无可用快照」变体），
    // 即便快照存在也绝不动代码——用户确认弹窗上看到的是「代码保持不变」。
    // Conversation-only rewinds never touch code: a same-number duplicate is
    // not a restore ambiguity and needs no refusal.
    if conversation_only {
        return Ok(RewindPlan {
            checkpoint: None,
            degraded: true,
        });
    }
    // Round-34 P1-2: target selection lives in the shared feature layer
    // (resolve_rewind_turn_snapshot) so the GUI and CLI orchestrators cannot
    // drift — a same-number duplicate (interrupted invalidation) refuses
    // instead of first-wins restoring the abandoned branch's snapshot.
    match checkpoints::resolve_rewind_turn_snapshot(&entries, keep_turns) {
        checkpoints::RewindTurnSnapshot::Exact(checkpoint) => Ok(RewindPlan {
            checkpoint: Some(checkpoint),
            degraded: false,
        }),
        checkpoints::RewindTurnSnapshot::Ambiguous => Err(format!(
            "第 {} 轮存在多个候选快照（历史作废未完成的异常状态），为避免恢复出被遗弃分支的代码已中止回退；仅回退对话请使用 conversation_only，重试一次回退通常可完成快照和解",
            keep_turns + 1
        )),
        checkpoints::RewindTurnSnapshot::Missing => Err(format!(
            "第 {} 轮的检查点不存在（可能已被淘汰或当时快照失败）；仅回退对话请使用 conversation_only",
            keep_turns + 1
        )),
    }
}

/// Newest matching prior rewind record's bound PreRestore id (if any) now
/// lives in the shared feature layer as
/// [`checkpoints::matching_prior_retry_bound_id`] (PR #1025 review 6585027595
/// P2): the file-local copy could not skip records binding the
/// already-restored tree, so a repeated post-restore failure's record
/// answered the precheck and refused the carried original binding.
///
/// Round-34 P2-5: persist the retry binding evidence after a post-restore
/// failure. A rewind that restored the workspace and then failed before the
/// truncation's own record write (the post-restore index reread, or the
/// retry-binding resolution) used to leave no sidecar record: the restore's
/// PreRestore (a snapshot of the ORIGINAL tree) stayed live but unbound, and
/// the retry bound its own fresh PreRestore (a snapshot of the
/// ALREADY-RESTORED tree), so Undo returned to the rewound tree and the
/// original workspace was unreachable. With the restore's captured PreRestore
/// id plus the untruncated revision and requested keep_turns, the pending
/// record gives the retry exactly the matching keys it needs to rebind the
/// original target. No revision evidence or no restore → nothing to bind.
fn persist_retry_binding_evidence(
    store: &SessionStore,
    session_id: &str,
    keep_turns: u32,
    restored: Option<&checkpoints::CheckpointMeta>,
    current_revision: Option<&str>,
) {
    let (Some(checkpoint), Some(revision)) = (restored, current_revision) else {
        return;
    };
    if let Err(error) =
        store.record_pending_rewind_binding(session_id, keep_turns, &checkpoint.id, revision)
    {
        eprintln!(
            "[checkpoints] failed to record the retry rewind binding (rollback point {}): {error:#}",
            checkpoint.id
        );
    }
}

/// Finish deferred checkpoint ref cleanups off the async worker, after the
/// broad admission guard has been released (slow git subprocesses must not
/// sit inside admission or on a Tokio worker).
async fn finish_deferred_checkpoint_cleanups(cleanups: Vec<checkpoints::CheckpointRefCleanup>) {
    if cleanups.is_empty() {
        return;
    }
    let cleanup_task = tauri::async_runtime::spawn_blocking(move || {
        for cleanup in cleanups {
            cleanup.finish();
        }
    })
    .await;
    if let Err(error) = cleanup_task {
        eprintln!("[checkpoints] checkpoint ref cleanup task failed (best-effort): {error}");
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

/// Invalidates the truncated conversation branch's Turn checkpoints after a
/// successful rewind (design-review P0 fix; mechanism in
/// [`checkpoints::invalidate_turn_checkpoints_after_deferred`]).
///
/// Timing: after both restore and transcript truncation succeed. The index RMW
/// completes synchronously in this function (fast, under the per-ledger lock);
/// the slow git ref deletion + gc is returned as
/// [`checkpoints::CheckpointRefCleanup`] and executed by the orchestrating
/// command after the broad admission flock is released. Cleanup-only: failures
/// are logged truthfully and never fail the whole rewind (restore and
/// truncation already took effect; invalidation only prevents old-branch
/// snapshots from shadowing the new branch).
/// (The standalone restore_checkpoint IPC command was removed; only rewind/undo
/// orchestration calls this.)
fn invalidate_abandoned_turn_checkpoints(
    ledger: &std::path::Path,
    keep_turns: u32,
) -> Option<checkpoints::CheckpointRefCleanup> {
    match checkpoints::invalidate_turn_checkpoints_after_deferred(ledger, keep_turns) {
        Ok((_, cleanup)) => Some(cleanup),
        Err(error) => {
            eprintln!(
                "[checkpoints] 作废被截分支 checkpoint 失败（回退已生效，仅清理未做）: {error:#}"
            );
            None
        }
    }
}

/// 回退到第 `keep_turns` 轮末尾：恢复第 N+1 轮 checkpoint + 对话截断到第 N 轮
/// + 回收 engine（下次发送走既有 lazy respawn + `Op::SyncSession` 用截断后的
/// messages 重新注水）。编排顺序按设计 §4。
///
/// `preview_root_generation` is the per-root generation the confirmed diff
/// preview was taken at (`checkpoint_diff` returns it; PR #1025 review P2).
/// The restore is refused when any same-root turn was reserved between the
/// preview and this rewind — including a peer turn that ran entirely inside
/// the admission-wait window, which the in-flight busy check cannot see —
/// so the caller re-opens the confirm dialog with a fresh preview instead of
/// restoring over changes the user never saw. `None` (older callers,
/// conversation-only) skips the check.
///
/// `preview_checkpoint_id` names the checkpoint the confirmed preview was
/// taken of (PR #1025 review 6585027595 P1): the stale reconciliation below
/// runs BEFORE the plan resolution and can invalidate exactly the previewed
/// snapshot, leaving a DIFFERENT same-turn snapshot with an unchanged
/// generation. The identity gate refuses any mismatch (or a missing id for a
/// code-restoring rewind) so the caller re-confirms a fresh preview instead
/// of restoring content the user never saw.
#[tauri::command]
pub async fn rewind_to_turn(
    session_id: String,
    keep_turns: u32,
    conversation_only: bool,
    preview_root_generation: Option<u64>,
    preview_checkpoint_id: Option<String>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<RewindToTurnResult, String> {
    let (ledger, execution) = resolve_code_session_roots(&session_id, &store)?;
    // 本会话忙碌门：先做廉价只读检查给出友好文案。
    if pool.is_turn_active(&session_id) {
        return Err("会话正在执行，请先停止当前任务再回退".to_string());
    }

    // Operation-level rewind admission lock: acquired BEFORE reserving the
    // turn or flagging the execution root as rewinding, so a waiter parked on
    // the cross-process flock holds no pool reservation and no root rewind
    // flag (a slow rewind on an unrelated project would otherwise block sends
    // with "project directory is rewinding" before any local mutation ran).
    // Held until truncation + abandoned-branch index RMW complete (workspace
    // restore is also under admission, paired with the 180 s admission wait
    // budget; slow ref/gc cleanup is deferred until after the admission flock
    // is released).
    let admission = tauri::async_runtime::spawn_blocking(move || {
        crate::features::sessions::lock_rewind_admission()
            .map_err(|error| format!("回退准入锁获取失败，已中止回退: {error:#}"))
    })
    .await
    .map_err(|error| format!("回退准入锁任务失败: {error}"))??;

    // Same-session busy gate: atomic slot reservation; the reservation is
    // held until orchestration ends (Drop auto-returns the slot on
    // uncommitted paths; any early error is released via RAII).
    // Round-34 P1-1: the slot is reserved WITHOUT the root gate — the
    // rewinding refusal, this rewind's own generation bump and the flag set
    // happen atomically in `establish_execution_root_rewind` right below.
    // The pre-fix order (gated reserve_turn → post-reservation generation
    // re-read → flag set) handed the freshness gate the rewind's OWN bumped
    // generation, so a quiet previewed rewind rejected itself even with no
    // competing activity (including the fresh-root zero case) and every
    // refresh repeated the failure.
    let reservation = pool
        .reserve_turn_without_root_gate(&session_id)
        .map_err(|error| format!("预约会话 turn 失败（会话忙碌？）: {error:#}"))?;
    // Round-34 P1-1: refuse / capture / bump / set in ONE critical section
    // on the same cell lock reserve_turn uses. The returned pre-bump
    // generation is the preview-freshness base: any same-root peer turn
    // reserved after the user's diff preview was taken (and even one that
    // started AND finished entirely inside the admission-wait window above,
    // which the in-flight busy check below cannot see) advanced the
    // generation before our lock, so it is inside the capture and mismatches
    // the preview at the freshness gate before any file is touched; this
    // rewind's own reservation is excluded from it, and a peer reserving
    // after establishment is refused by the flag inside reserve_turn.
    let (pre_reservation_root_generation, _root_guard) =
        pool.establish_execution_root_rewind(&execution)?;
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

    // Locate the checkpoint + precheck truncation feasibility. Must run before
    // restore: restoring code first and only then finding the transcript has
    // nothing to truncate leaves the inconsistent "code rewound, chat
    // untouched" state.
    // Stale Turn reconciliation uses the CURRENT messages against each
    // record's kept-prefix evidence (kept_message_count + truncated_revision),
    // so it survives post-truncation transcript growth/edits. The closure
    // returns `cleanups` on both precheck success and failure; their slow
    // ref/gc work is finished outside the admission guard by the outer scope.
    let store_snapshot = store.inner().clone();
    let ledger_snapshot = ledger.clone();
    let session_id_snapshot = session_id.clone();
    let pre_join = tauri::async_runtime::spawn_blocking(move || {
        let mut cleanups = Vec::new();
        let pre_result: Result<_, String> = (|| {
            let session = store_snapshot
                .load(&session_id_snapshot)
                .map_err(|error| format!("读取会话失败: {error:#}"))?;
            let total_turns = checkpoints::count_user_turns(&session.messages);
            let current_revision =
                crate::features::sessions::transcript_revision(&session.messages)
                    .map_err(|error| {
                        eprintln!(
                            "[checkpoints] 计算对话 revision 失败，跳过重试回退绑定: {error:#}"
                        );
                        error
                    })
                    .ok();
            // Admission is already held: use the caller-holds-lock reader so a
            // corrupt/oversized sidecar is surfaced (and quarantined under the
            // held lock) instead of self-conflicting in TryLockAndRecheck.
            // Fail-closed on a read error (PR #1025 review P2): an unreadable
            // backup history must not read as "empty history" — a retry after
            // an interrupted rewind (code restored, truncation not committed)
            // binds its Undo target through these records, and proceeding
            // without them would bind the fresh PreRestore (the already-
            // restored tree) and lose the original workspace target. Nothing
            // has been mutated at this point, so refusing is free.
            let prev_records = store_snapshot
                .rewound_turns_records_under_admission(&session_id_snapshot)
                .map_err(|error| {
                    format!("读取回退备份记录失败，已中止回退（尚未改动任何文件）: {error:#}")
                })?;
            cleanups = checkpoints::reconcile_stale_turn_checkpoints_deferred(
                &ledger_snapshot,
                &prev_records,
                &session.messages,
                total_turns,
            );
            let entries = checkpoints::list_checkpoints(&ledger_snapshot)
                .map_err(|error| format!("读取检查点列表失败: {error:#}"))?;
            Ok((entries, total_turns, current_revision, prev_records))
        })();
        (pre_result, cleanups)
    })
    .await;
    let (pre_result, stale_cleanups) = match pre_join {
        Ok(pair) => pair,
        Err(error) => (Err(format!("回退预检任务失败: {error}")), Vec::new()),
    };
    let mut deferred_cleanups = stale_cleanups;
    let store_work = store.inner().clone();
    let session_id_work = session_id.clone();
    let ledger_work = ledger.clone();
    let execution_work = execution.clone();
    let (execution_result, restore_cleanups): (
        Result<
            (
                RewindToTurnResult,
                Option<checkpoints::CheckpointRefCleanup>,
                std::fs::File,
            ),
            String,
        >,
        Vec<checkpoints::CheckpointRefCleanup>,
    ) = {
        let mut restore_cleanups: Vec<checkpoints::CheckpointRefCleanup> = Vec::new();
        let inner: Result<
            (
                RewindToTurnResult,
                Option<checkpoints::CheckpointRefCleanup>,
                std::fs::File,
            ),
            String,
        > = {
            let restore_cleanups_ref = &mut restore_cleanups;
            async move {
                let (entries, total_turns, current_revision, prev_records) = pre_result?;
                if keep_turns >= total_turns {
                    return Err(format!(
                        "会话当前只有 {total_turns} 轮，无法回退到第 {keep_turns} 轮末尾"
                    ));
                }
                let plan = resolve_rewind_plan(entries.clone(), keep_turns, conversation_only)?;

                // Preview identity gate (PR #1025 review 6585027595 P1): the
                // resolved restore target must be the checkpoint the user
                // confirmed a preview of. The stale reconciliation above may
                // have invalidated that snapshot, leaving another same-turn
                // snapshot with an unchanged generation — the generation
                // credential cannot see that, this comparison can.
                confirmed_preview_matches_plan(preview_checkpoint_id.as_deref(), &plan)?;
                // The restore target's commit: the evidence key for the retry
                // binding's carry filter below (records binding this tree are
                // the already-restored state a repeated failure appended).
                let target_commit =
                    plan.checkpoint.as_ref().map(|checkpoint| checkpoint.commit.clone());

                // Preview freshness gate (PR #1025 review P2; base capture
                // fixed in round-34 P1-1): a code restore may only apply over
                // the workspace the user actually saw. The comparison uses
                // the PRE-reservation generation captured inside
                // establish_execution_root_rewind's critical section — the
                // rewind's own reservation is excluded (P1-1) — so any
                // same-root turn reserved after the confirmed preview (peer
                // turn, scheduled run — even one that finished inside the
                // admission-wait window) mismatches; refuse before touching
                // files and let the caller re-confirm a fresh preview.
                // conversation_only never restores code, so there is nothing
                // to invalidate.
                if plan.checkpoint.is_some()
                    && !rewind_preview_is_fresh(
                        preview_root_generation,
                        pre_reservation_root_generation,
                    )
                {
                    return Err(
                        "项目目录在预览之后发生了变化（例如其它会话写入了同一目录），为避免覆盖未预览到的改动已中止回退；请刷新预览后重新确认"
                            .to_string(),
                    );
                }

                // Backup admission precheck (review P2, orchestration order):
                // before restoring the workspace, run the full backup admission
                // under the same rules as the truncation landing site
                // (per-record cap + global budget headroom). Previously
                // "restore code first, then discover the over-limit refusal"
                // left the workspace rewound, chat untouched, no Undo entry,
                // and a retry that necessarily reproduced the same refusal — a
                // deadlock shape. The precheck makes the refusal happen before
                // any irreversible change.
                // The precheck-to-landing window is closed by the admission
                // flock held above (no writer can rewrite the sidecar in
                // between), and the authoritative check at the landing site
                // remains defense in depth (same rules, same refusal
                // semantics).
                let store_precheck = store_work.clone();
                let session_id_precheck = session_id_work.clone();
                let (precheck_result, admission) =
                    tauri::async_runtime::spawn_blocking(move || {
                        let result = store_precheck.precheck_rewind_truncate_locked(
                            &session_id_precheck,
                            keep_turns,
                            &admission,
                        );
                        (result, admission)
                    })
                    .await
                    .map_err(|error| format!("回退预检任务失败: {error}"))?;
                precheck_result
                    .map_err(|error| format!("回退备份预检失败，已中止回退: {error:#}"))?;

                // Retry PreRestore binding precheck: if a prior uncommitted
                // rewind for the same keep_turns bound P1 and P1 is no longer
                // live in the pre-restore index, fail BEFORE restoring the
                // workspace (code untouched; no restored-then-refused state).
                // A still-live P1 is pinned through the restore's automatic
                // PreRestore eviction via `preserve_p1`. Both lookups receive
                // the ledger and the rewind target commit so records binding
                // the already-restored tree (repeated post-restore failures)
                // are skipped and the original binding is carried
                // (PR #1025 review 6585027595 P2).
                let preserve_p1 = checkpoints::matching_retry_pre_restore_id(
                    &prev_records,
                    keep_turns,
                    current_revision.as_deref(),
                    &entries,
                    &ledger_work,
                    target_commit.as_deref(),
                );
                if let Some(checkpoint) = plan.checkpoint.as_ref() {
                    if let Some(bound_id) = checkpoints::matching_prior_retry_bound_id(
                        &prev_records,
                        keep_turns,
                        current_revision.as_deref(),
                        &entries,
                        &ledger_work,
                        target_commit.as_deref(),
                    ) {
                        if preserve_p1.as_deref() != Some(bound_id) {
                            return Err(format!(
                                "上一次未完成回退绑定的回滚点 {bound_id} 已不在检查点索引中，已中止回退（代码未回退）；若只需截断对话，请使用仅回退对话（conversation_only）。目标检查点: {}",
                                checkpoint.id
                            ));
                        }
                    }
                }

                // 1) Restore code (forces a PreRestore internally, aborts on
                //    failure); degraded mode skips this step. Eviction
                //    ref/sweep/gc cleanup is returned deferred and finished
                //    after the admission guard drops.
                let mut restored_checkpoint = None;
                if let Some(checkpoint) = plan.checkpoint {
                    let ledger_restore = ledger_work.clone();
                    let execution_restore = execution_work.clone();
                    let checkpoint_id = checkpoint.id.clone();
                    let preserve: Vec<String> = preserve_p1.iter().cloned().collect();
                    let (undo, cleanup) = tauri::async_runtime::spawn_blocking(move || {
                        let preserve_refs: Vec<&str> =
                            preserve.iter().map(String::as_str).collect();
                        let (undo, cleanup) =
                            checkpoints::restore_checkpoint_preserving_deferred(
                                &ledger_restore,
                                &execution_restore,
                                &checkpoint_id,
                                &preserve_refs,
                            )
                            .map_err(|error| format!("回滚检查点失败: {error:#}"))?;
                        Ok::<_, String>((undo, cleanup))
                    })
                    .await
                    .map_err(|error| format!("回滚检查点任务失败: {error}"))??;
                    restored_checkpoint = Some(undo);
                    restore_cleanups_ref.extend(cleanup);
                }
                // 2) Truncate the conversation (backing up the truncated span
                //    into `_rewound_turns.json` first, aborting if the backup
                //    fails; the record binds the step 1 PreRestore id for
                //    exact undo pairing). Blocking IO is moved off the async
                //    worker (session JSON read + sidecar write + persist).
                // Retry binding: if a previous rewind with the same keep_turns
                // already restored code to P1 but failed before the transcript
                // truncation (the current revision still equals its
                // original_revision), this restore's new PreRestore P2 is the
                // post-restore tree, so it must rebind P1 for undo to return
                // to the original code W0 — but only when the fresh P2 tree
                // still matches the restored target tree (positive evidence
                // the workspace was not edited between the failed attempt and
                // this retry); otherwise bind P2. Check against post-restore
                // live entries.
                let ledger_retry_entries = ledger_work.clone();
                let undo_commit = restored_checkpoint
                    .as_ref()
                    .map(|checkpoint| checkpoint.commit.clone());
                // Partial-success disclosure (PR #1025 review P2): this index
                // read runs AFTER `restore_checkpoint_preserving_deferred`
                // has already rewritten the workspace. The error must keep
                // the original recovery reference — the PreRestore id the
                // restore just committed (it stays a live ledger entry) — and
                // state plainly that files changed while the conversation did
                // not, instead of returning a bare read error that reads as
                // "nothing happened".
                let undo_disclosure_id = restored_checkpoint
                    .as_ref()
                    .map(|checkpoint| checkpoint.id.clone());
                // A clone rides into the closure: the original `target_commit`
                // stays alive for the binding resolvers' carry filter below
                // (PR #1025 review 6585027595 P2).
                let reread_target_commit = target_commit.clone();
                let reread_join = tauri::async_runtime::spawn_blocking(move || {
                    let live_entries = checkpoints::list_checkpoints(&ledger_retry_entries)
                        .map_err(|error| match undo_disclosure_id.as_ref() {
                            Some(checkpoint_id) => format!(
                                "代码已回退（原代码保存在回滚点 {checkpoint_id}），但读取检查点索引失败: {error:#}；对话未截断。请直接重试回退以完成截断"
                            ),
                            None => format!("读取回滚检查点列表失败: {error:#}"),
                        })?;
                    let matches = match (undo_commit.as_deref(), reread_target_commit.as_deref()) {
                        (Some(undo_commit), Some(target_commit)) => {
                            checkpoints::checkpoint_trees_match(
                                &ledger_retry_entries,
                                undo_commit,
                                target_commit,
                            )
                        }
                        _ => false,
                    };
                    Ok::<_, String>((live_entries, matches))
                })
                .await
                .map_err(|error| format!("读取回滚检查点列表任务失败: {error}"));
                let (live_entries, workspace_matches_target) = match reread_join {
                    Ok(Ok(pair)) => pair,
                    Ok(Err(error)) => {
                        // Round-34 P2-5: the restore already rewrote the
                        // workspace, so this failure must leave the retry
                        // binding evidence — without it the retry binds its
                        // own fresh PreRestore (the already-restored tree)
                        // and Undo can no longer reach the original tree.
                        let store_evidence = store_work.clone();
                        let session_id_evidence = session_id_work.clone();
                        persist_retry_binding_evidence(
                            &store_evidence,
                            &session_id_evidence,
                            keep_turns,
                            restored_checkpoint.as_ref(),
                            current_revision.as_deref(),
                        );
                        return Err(error);
                    }
                    Err(error) => return Err(error),
                };
                let store_truncate = store_work.clone();
                let session_id_truncate = session_id_work.clone();
                let default_pre_restore_id = restored_checkpoint
                    .as_ref()
                    .map(|checkpoint| checkpoint.id.clone());
                let pre_restore_id = match checkpoints::resolve_retry_pre_restore_id(
                    &prev_records,
                    keep_turns,
                    current_revision.as_deref(),
                    &live_entries,
                    default_pre_restore_id,
                    workspace_matches_target,
                    &ledger_work,
                    target_commit.as_deref(),
                ) {
                    Ok(id) => id,
                    Err(error) => {
                        // Round-34 P2-5: same binding-evidence duty as the
                        // reread failure above — the workspace is already
                        // restored, so the retry must be able to rebind the
                        // original rollback target.
                        let store_evidence = store_work.clone();
                        let session_id_evidence = session_id_work.clone();
                        persist_retry_binding_evidence(
                            &store_evidence,
                            &session_id_evidence,
                            keep_turns,
                            restored_checkpoint.as_ref(),
                            current_revision.as_deref(),
                        );
                        return Err(match &restored_checkpoint {
                            // Code was already restored: disclose it and the fresh
                            // PreRestore id (mirroring the truncate-failure wording)
                            // instead of implying nothing irreversible happened.
                            Some(checkpoint) => format!(
                                "代码已回退（原代码保存在回滚点 {}），但重试回退绑定失败: {error:#}。请直接重试回退以完成截断；应用内没有单独恢复代码的入口",
                                checkpoint.id
                            ),
                            None => format!("重试回退回滚点绑定失败，已中止截断: {error:#}"),
                        });
                    }
                };
                // The admission lock is already held (acquired before stale
                // reconciliation and precheck), so truncation uses the locked
                // variant with the guard passed in — no duplicate flock inside
                // (a second descriptor in the same process would always
                // conflict). The guard returns to this coroutine and is held
                // until abandoned-branch index invalidation completes (fast
                // RMW under the per-ledger lock); slow git cleanup runs after
                // the guard is released.
                let (truncate_result, admission) =
                    tauri::async_runtime::spawn_blocking(move || {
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
                let outcome = truncate_result.map_err(|error| match &restored_checkpoint {
                    // Code was rewound but the conversation was not truncated:
                    // the backup was not written → no undo record exists, so
                    // "undo rewind" is unavailable; the standalone restore
                    // entry was removed. The only available self-recovery is
                    // retrying the rewind (restore is idempotent; the retry
                    // redoes restore and truncation); the rollback-point id is
                    // reported truthfully only as a lead.
                    Some(checkpoint) => format!(
                        "代码已回退（原代码保存在回滚点 {}），但截断对话失败: {error:#}。请直接重试回退以完成截断；应用内没有单独恢复代码的入口",
                        checkpoint.id
                    ),
                    None => format!("截断对话失败: {error:#}"),
                })?;
                // 2.5) Invalidate the truncated conversation branch's Turn
                //    checkpoints (P0 fix: turn numbers are reused by newly
                //    created turns; keeping an old-branch snapshot would anchor
                //    first-wins alignment to the abandoned branch). Degraded
                //    mode also invalidates — the conversation is already
                //    truncated, so turn reuse is independent of whether code
                //    was restored. The index RMW completes synchronously under
                //    the per-ledger lock; slow git subprocesses + gc are left
                //    to the outer scope after the broad admission flock is
                //    released.
                let ledger_invalidate = ledger_work.clone();
                let invalidate_cleanup = tauri::async_runtime::spawn_blocking(move || {
                    invalidate_abandoned_turn_checkpoints(&ledger_invalidate, keep_turns)
                })
                .await
                .map_err(|error| format!("作废被截分支检查点任务失败: {error}"))?;
                Ok((
                    RewindToTurnResult {
                        restored_checkpoint,
                        rewound_turns: outcome.rewound_turns,
                        degraded: plan.degraded,
                        had_compaction: outcome.had_compaction,
                    },
                    invalidate_cleanup,
                    admission,
                ))
            }
            .await
        };
        (inner, restore_cleanups)
    };
    let (result, admission) = match execution_result {
        Ok((result, cleanup, admission)) => {
            deferred_cleanups.extend(cleanup);
            (Ok(result), Some(admission))
        }
        Err(error) => (Err(error), None),
    };
    deferred_cleanups.extend(restore_cleanups);
    if let Some(admission) = admission {
        // The broad admission flock is released before the slow git
        // update-ref/gc: index RMW is already serialized by the per-ledger
        // lock, so running cleanups after release no longer drags unrelated
        // rewinds/undos past the 180 s admission wait (on the Err branch the
        // admission already dropped when the async block ended).
        drop(admission);
    }
    finish_deferred_checkpoint_cleanups(deferred_cleanups).await;
    let result = result?;
    // 3) 回收 engine 实例（复用删除会话的回收路径：cancel + Shutdown + abort
    //    forwarder）；下次发送时 get_or_spawn 未命中 → lazy respawn → 用截断后
    //    的磁盘历史 SyncSession 注水（engine_pool.rs 既有链路，设计 §4.2）。
    pool.evict(&session_id).await;
    drop(reservation);
    Ok(result)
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
    resolve_rewind_undo_state_with(store, ledger, session_id, false)
}

/// [`resolve_rewind_undo_state`] for callers that already hold the rewind
/// admission flock: uses the caller-holds-lock reader so a corrupt/oversized
/// sidecar is surfaced (and quarantined under the held lock) instead of
/// self-conflicting in `TryLockAndRecheck`.
fn resolve_rewind_undo_state_under_admission(
    store: &SessionStore,
    ledger: &std::path::Path,
    session_id: &str,
) -> Result<Option<RewindUndoInfo>, String> {
    resolve_rewind_undo_state_with(store, ledger, session_id, true)
}

fn resolve_rewind_undo_state_with(
    store: &SessionStore,
    ledger: &std::path::Path,
    session_id: &str,
    under_admission: bool,
) -> Result<Option<RewindUndoInfo>, String> {
    let record = if under_admission {
        store.latest_rewound_turns_record_under_admission(session_id)
    } else {
        store.latest_rewound_turns_record(session_id)
    }
    .map_err(|error| format!("读取回退备份失败: {error:#}"))?;
    let Some(record) = record else {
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
    // 忙碌门与 rewind_to_turn 同款：先廉价只读检查给出友好文案。
    if pool.is_turn_active(&session_id) {
        return Err("会话正在执行，请先停止当前任务再反悔".to_string());
    }

    // Operation-level rewind admission lock (same order as forward rewind,
    // 180 s admission wait budget): acquired BEFORE reserving the turn or
    // flagging the execution root, so a waiter parked on the flock holds no
    // reservation/root rewind flag. It is acquired BEFORE the undoability
    // precheck and any workspace/conversation change; the guard is held across
    // precheck → restore code → restore conversation. The old order was
    // "restore code first, then let restore_rewound_turns internally take
    // scheduled_mutation → backup lock → flock": the sidecar flock is global,
    // so an overlapping writer from a different execution root (a CLI
    // rewinding another session is a real contender the command's
    // execution-root mutex cannot see) could make the conversation restore
    // fail after the short bounded wait — code undone, conversation not
    // undone, while the wait also held the scheduled_mutation that forward
    // rewind needs. With the admission lock first: admission failure
    // (including timeout) happens before any irreversible change and no
    // in-process lock is held during the wait; the hold shape matches forward
    // rewind's "admission → restore → truncate", with no lock-order inversion
    // in either direction. The longer hold makes purge's try_lock skip more
    // often (orphan entries self-heal through growth-point collection) — the
    // same disclosure as rewind_to_turn.
    let admission = tauri::async_runtime::spawn_blocking(move || {
        crate::features::sessions::lock_rewind_admission()
            .map_err(|error| format!("回退准入锁获取失败，已中止反悔: {error:#}"))
    })
    .await
    .map_err(|error| format!("反悔准入锁任务失败: {error}"))??;

    // 本会话原子占位 + 同执行根跨会话拒绝（admission 之后；任何早期错误经
    // RAII 释放）。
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

    // 预检先于 restore：可反悔条件全部满足才动代码，把「代码已反悔、对话未
    // 反悔」的窗口压到最小（restore_rewound_turns_locked 落盘前还会在
    // mutation 锁内复核 turn 数 + revision 双条件）。预检在准入锁持有期内
    // 运行：无写方能在预检与恢复之间改写 sidecar 的最新记录。准入已持有，
    // 读取走 caller-holds-lock 变体（损坏/超大 sidecar 如实暴露并在持锁下隔离）。
    let store_probe = store.inner().clone();
    let ledger_probe = ledger.clone();
    let session_id_probe = session_id.clone();
    let undo_info = tauri::async_runtime::spawn_blocking(move || {
        resolve_rewind_undo_state_under_admission(&store_probe, &ledger_probe, &session_id_probe)
    })
    .await
    .map_err(|error| format!("反悔预检任务失败: {error}"))??
    .ok_or_else(|| "没有可反悔的回退（未回退过，或回退后已产生新轮次）".to_string())?;

    // 1) 恢复代码到本次回退绑定的 PreRestore（仅对话降级的回退无绑定，跳过
    //    本步——degraded 语义承诺绝不动代码）。对称语义：restore 内部会再打
    //    一次 PreRestore（内容为回退后的状态），「反悔的反悔」仍可恢复；该新
    //    回滚点不影响本 undo 的目标选择（绑定 id 已在 undo_info 里，重试不漂移）。
    //    Slow eviction ref/sweep/gc cleanup is returned deferred and finished
    //    after the admission guard drops (also on later errors).
    let mut deferred_cleanups = Vec::new();
    if let Some(checkpoint_id) = undo_info.checkpoint_id.clone() {
        let ledger_restore = ledger.clone();
        let execution_restore = execution.clone();
        let (_, cleanup) = tauri::async_runtime::spawn_blocking(move || {
            checkpoints::restore_checkpoint_preserving_deferred(
                &ledger_restore,
                &execution_restore,
                &checkpoint_id,
                &[],
            )
            .map_err(|error| format!("恢复回滚点失败: {error:#}"))
        })
        .await
        .map_err(|error| format!("恢复回滚点任务失败: {error}"))??;
        deferred_cleanups.extend(cleanup);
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
    let transcript_join = tauri::async_runtime::spawn_blocking(move || {
        let result = store_restore.restore_rewound_turns_locked(&session_id_restore, &admission);
        (result, admission)
    })
    .await;
    let (restore_result, admission, join_error) = match transcript_join {
        Ok((result, guard)) => (Some(result), Some(guard), None),
        Err(error) => (None, None, Some(format!("恢复对话任务失败: {error}"))),
    };
    drop(admission);
    finish_deferred_checkpoint_cleanups(deferred_cleanups).await;
    if let Some(error) = join_error {
        return Err(error);
    }
    let Some(restore_result) = restore_result else {
        // Unreachable: join failure already early-returned above with the
        // guard still owned by the failed task, so `restore_result` can only
        // be None together with `join_error`. Defensively fail closed instead
        // of panicking (clippy::expect_used is a warn that the production
        // leg's -D warnings hard gate would fail on).
        return Err("恢复对话任务失败: join 结果缺失".to_string());
    };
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
    // Message came from the commands prelude while save_session_messages was
    // alive; the prelude re-export died with it, so the test helpers import
    // it directly.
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

    /// "Rewind to turn N" locates turn N+1's Turn snapshot (exactly one per
    /// turn number); a PreRestore snapshot must not match even when its turn
    /// lines up.
    #[test]
    fn rewind_plan_locates_first_created_turn_checkpoint() {
        let entries = vec![
            meta("c1-1", Some(1), CheckpointKind::Turn),
            // 防御：PreRestore 不带 turn（实际数据 turn=None），即便带也不得命中。
            meta("c9-9", Some(2), CheckpointKind::PreRestore),
            meta("c2-2", Some(2), CheckpointKind::Turn),
        ];
        // Rewinding to turn 1 restores the turn 2 snapshot.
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

    /// PR #1025 review P2: two Turn snapshots with the same turn number mean
    /// an interrupted historical invalidation (in a healthy ledger
    /// invalidation removes the entry, so at most one per number; two
    /// same-number entries mean the truncation was committed but cleanup was
    /// interrupted, and the reconciliation evidence cannot distinguish
    /// "never truncated" — e.g. the new first turn has the same content as
    /// the old one). first-wins would then select the old abandoned-branch
    /// snapshot and restore a workspace unrelated to the current branch, so a
    /// restore ambiguity must be refused; conversation-only never touches
    /// code, is not a restore ambiguity, and degrades as usual.
    #[test]
    fn rewind_plan_refuses_an_ambiguous_duplicate_turn_entry() {
        let entries = || {
            vec![
                meta("c-old-1", Some(1), CheckpointKind::Turn),
                meta("c-new-1", Some(1), CheckpointKind::Turn),
            ]
        };
        let error = resolve_rewind_plan(entries(), 0, false).expect_err("must refuse");
        assert!(
            error.contains("多个候选快照"),
            "错误需说明同号候选歧义: {error}"
        );

        // conversation_only never restores code: the duplicate stays harmless.
        let plan = resolve_rewind_plan(entries(), 0, true).expect("degraded plan");
        assert!(plan.degraded);
        assert!(plan.checkpoint.is_none());

        // Adjacent old/new same-number entries are refused the same way
        // (append order does not change the outcome).
        let reversed = vec![
            meta("c-new-1", Some(1), CheckpointKind::Turn),
            meta("c-old-1", Some(1), CheckpointKind::Turn),
        ];
        let error = resolve_rewind_plan(reversed, 0, false).expect_err("must refuse");
        assert!(
            error.contains("多个候选快照"),
            "错误需说明同号候选歧义: {error}"
        );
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

    /// Round-34 P1-1: the freshness gate must compare the confirmed preview
    /// against the PRE-reservation root generation. The rewind's own turn
    /// reservation advances the root generation (reserve_turn's bump), so
    /// the former post-reservation re-read handed the gate the rewind's OWN
    /// bumped value and made every quiet previewed rewind reject itself —
    /// including the fresh-root zero case — with the rejection repeating on
    /// every refresh. Scenarios pinned here: quiet success (the preview
    /// matches the pre-reservation capture, including generation zero);
    /// intervening same-root work (any post-preview reservation — even a
    /// turn that already finished — mismatches and must refuse); successful
    /// reconfirmation (a refreshed preview taken at the advanced generation
    /// matches the next rewind's capture); and no credential (`None` —
    /// older callers, conversation-only, unresolvable root) stays fresh.
    #[test]
    fn rewind_preview_freshness_excludes_the_rewind_own_reservation() {
        // Quiet success on a fresh root: the preview read 0 before any
        // reservation ever touched the root; the rewind's own bump to 1 must
        // not participate in the comparison.
        assert!(rewind_preview_is_fresh(Some(0), 0));
        // Quiet success after prior activity: preview read 5, no peer since.
        assert!(rewind_preview_is_fresh(Some(5), 5));
        // Intervening work: a peer reserved after the preview (root advanced
        // 5 → 6), even if that turn already finished — refuse.
        assert!(!rewind_preview_is_fresh(Some(5), 6));
        // Same shape at the zero boundary: preview 0, peer bumped to 1.
        assert!(!rewind_preview_is_fresh(Some(0), 1));
        // Successful reconfirmation: the refreshed preview reads the
        // advanced generation and the next rewind's capture matches it.
        assert!(rewind_preview_is_fresh(Some(6), 6));
        // No credential: the check is skipped entirely.
        assert!(rewind_preview_is_fresh(None, 7));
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
        if let Some(cleanup) = invalidate_abandoned_turn_checkpoints(&ledger, 1) {
            cleanup.finish();
        }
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
        let end = source[start..]
            .find("pub struct RewindUndoInfo")
            .expect("rewind_to_turn body end marker");
        let region = &source[start..start + end];
        let precheck = region
            .find("precheck_rewind_truncate_locked(")
            .expect("the backup admission precheck must stay wired in rewind_to_turn");
        let restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the restore step must stay present");
        assert!(
            precheck < restore,
            "the precheck must run before any workspace restore (orchestration order is the fix)"
        );
    }
    /// limits-audit review P2: the precheck-then-refused race is closed by
    /// holding the cross-process rewind flock as an operation-level admission
    /// token — acquired BEFORE the turn reservation, root rewind flag, stale
    /// reconciliation and precheck, passed into the locked truncate variant,
    /// and released only after the truncate returns. Moving the acquisition
    /// after the precheck (or dropping the guard before the truncate) re-opens
    /// the window where a concurrent writer consumes the budget between
    /// projection and landing, restoring the restored-then-refused deadlock and
    /// the retry's polluted PreRestore binding; acquiring it after the
    /// reservation/root flag keeps sends blocked on an unrelated slow rewind.
    /// Same source-scan shape as the precheck pin above; the region is the
    /// `rewind_to_turn` production body, so test code cannot satisfy it.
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
            .find("crate::features::sessions::lock_rewind_admission(")
            .expect("rewind_to_turn must take the operation-level admission flock itself");
        let reserve = region
            .find("reserve_turn_without_root_gate(&session_id)")
            .expect("the turn slot reservation must stay wired (P1-1: the root gate moved into establish_execution_root_rewind)");
        let root_rewind = region
            .find("establish_execution_root_rewind(&execution)")
            .expect("the execution-root rewind flag must stay wired");
        let reconcile = region
            .find("rewound_turns_records_under_admission(&session_id_snapshot)")
            .expect("stale turn snapshot reconciliation must use the locked reader");
        let reconcile_call = region
            .find("reconcile_stale_turn_checkpoints_deferred(")
            .expect("the shared stale-turn reconciler must stay wired");
        let precheck = region
            .find("precheck_rewind_truncate_locked(")
            .expect("the backup admission precheck must stay wired");
        let preserve = region
            .find("matching_retry_pre_restore_id(")
            .expect("the pre-restore retry binding decision must stay wired");
        let restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the restore step must stay present");
        let workspace_match = region
            .find("checkpoint_trees_match(")
            .expect("the post-restore workspace tree match evidence must stay wired");
        let resolver = region
            .find("resolve_retry_pre_restore_id(")
            .expect("the retry pre-restore resolver must stay wired");
        let truncate = region
            .find("truncate_to_user_turn_locked(")
            .expect("the truncate must go through the locked variant that receives the held guard");
        let guard_arg = {
            let tail = &region[truncate..];
            truncate
                + tail
                    .find("&admission,")
                    .expect("the locked truncate must receive the held admission guard")
        };
        let invalidate = region
            .find("invalidate_abandoned_turn_checkpoints(&ledger_invalidate, keep_turns)")
            .expect("abandoned-branch invalidation must stay wired");
        let drop_guard = region
            .find("drop(admission);")
            .expect("the admission guard must be released at a deterministic point");
        let finish = region
            .find("finish_deferred_checkpoint_cleanups(deferred_cleanups)")
            .expect("slow checkpoint ref cleanup must finish outside the admission guard");
        assert!(
            flock < reserve
                && reserve < root_rewind
                && root_rewind < reconcile
                && reconcile < reconcile_call
                && reconcile_call < precheck
                && precheck < preserve
                && preserve < restore
                && restore < workspace_match
                && workspace_match < resolver
                && resolver < truncate,
            "admission must be acquired BEFORE reservation/root flag, stale reconciliation, precheck, retry binding, restore, and truncate (no workspace/transcript mutation may precede admission)"
        );
        assert!(
            guard_arg < drop_guard && truncate < invalidate && invalidate < drop_guard,
            "the admission guard must cover the locked truncate AND the abandoned-branch index invalidation, released only after both"
        );
        assert!(
            drop_guard < finish,
            "slow git ref/gc cleanup must run AFTER the broad admission guard is released (holding it across 120s git subprocesses parks admission waiters)"
        );
        assert!(
            region.contains("但重试回退绑定失败"),
            "a post-restore retry-binding failure must disclose that the code was already restored (mirroring the truncate-failure wording)"
        );
        assert!(
            region.contains("&preserve_refs"),
            "the pre-restore P1 must be passed into the deferred restore's preserve set"
        );
        assert!(
            region.contains("&session.messages"),
            "stale reconciliation must receive the current messages (kept-prefix evidence)"
        );
        assert!(
            region.contains("workspace_matches_target"),
            "the retry resolver must receive the post-restore workspace tree-match evidence"
        );
        assert!(
            !region.contains("checkpoints::restore_checkpoint("),
            "rewind must use the deferred restore variant (synchronous eviction cleanup must not run inside admission)"
        );
        assert_eq!(
            region.matches("lock_rewind_admission(").count(),
            1,
            "rewind_to_turn must acquire the admission flock exactly once"
        );
        assert!(
            !region.contains("lock_rewound_turns_file("),
            "rewind_to_turn must use the 180s operation admission lock, not the 10s sidecar RMW lock"
        );
        // Round-34 P1-1: the freshness gate must compare the confirmed
        // preview against the PRE-reservation generation captured inside
        // establish_execution_root_rewind's critical section — the rewind's
        // own reservation advances the root generation, so re-reading the
        // generation AFTER that reservation (the pre-fix shape) made every
        // quiet previewed rewind reject itself. The freshness decision must
        // go through the shared pure helper, and the region must not
        // re-read the generation after the reservation at all.
        let freshness = region
            .find("rewind_preview_is_fresh(")
            .expect("the preview-freshness gate must stay wired");
        assert!(
            root_rewind < freshness,
            "the freshness gate must run after establishment captured the pre-reservation base"
        );
        assert!(
            !region.contains("execution_root_generation(&execution)"),
            "rewind_to_turn must not re-read the root generation after its own reservation (P1-1: it must use the pre-reservation capture from establish_execution_root_rewind)"
        );
        // Round-34 P2-5: BOTH post-restore failure arms (the index reread and
        // the retry-binding resolution) must persist the retry binding
        // evidence. Without it, an attempt that restored the workspace and
        // then failed there left no sidecar record — the restore's PreRestore
        // (a snapshot of the ORIGINAL tree) stayed live but unbound, and the
        // retry bound its own fresh PreRestore (the ALREADY-RESTORED tree),
        // making Undo restore the rewound tree instead of the original.
        assert_eq!(
            region.matches("persist_retry_binding_evidence(").count(),
            2,
            "both post-restore failure arms must persist the retry binding evidence (P2-5)"
        );
        let evidence_first = region
            .find("persist_retry_binding_evidence(")
            .expect("the evidence persistence must be present");
        assert!(
            restore < evidence_first,
            "the evidence persistence must sit in the post-restore failure path"
        );
        // The helper itself must route through the store's pending-binding
        // writer (checked at file scope: the helper lives outside the
        // rewind_to_turn region).
        let helper_start = source
            .find("fn persist_retry_binding_evidence(")
            .expect("the shared evidence helper must exist");
        let helper_region = &source[helper_start..helper_start + 1200];
        assert!(
            helper_region.contains("record_pending_rewind_binding("),
            "the evidence must go through the store's pending-binding writer"
        );
    }

    /// PR #1025 review 6585027595 P1 (preview identity): the confirmed
    /// checkpoint can differ from the previewed one. The frontend previews
    /// the FIRST same-turn snapshot (checkpoints.js first-wins over the
    /// ascending list) while the rewind's stale reconciliation runs BEFORE
    /// the plan resolution and can invalidate exactly that snapshot — leaving
    /// the later one to `resolve_rewind_plan` with an UNCHANGED root
    /// generation, so the generation credential alone passes while the
    /// restore applies a snapshot the user never saw (notes.md differing
    /// between the two snapshots is silently reverted). The confirm
    /// credential must carry the previewed CHECKPOINT ID as well, and the
    /// orchestrator must refuse when the resolved restore target differs.
    #[test]
    fn rewind_confirm_requires_the_previewed_checkpoint_identity() {
        let source = include_str!("checkpoints.rs").replace("\r\n", "\n");
        let start = source
            .find("pub async fn rewind_to_turn")
            .expect("rewind_to_turn must exist");
        let end = source[start..]
            .find("pub struct RewindUndoInfo")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let resolve = region
            .find("let plan = resolve_rewind_plan(")
            .expect("the plan resolution must stay wired");
        let identity = region.find("confirmed_preview_matches_plan(").expect(
            "the preview-identity gate must be wired into rewind_to_turn: the confirm \
                 credential must name the checkpoint the user actually previewed",
        );
        let restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the restore step must stay present");
        assert!(
            resolve < identity && identity < restore,
            "the preview-identity gate must run after the plan resolves and \
             BEFORE any code is restored"
        );
        // The pure core must fail closed when no id was previewed (an older
        // caller or a missing credential must not skip the identity check
        // the way a missing generation once skipped the freshness gate).
        let helper = source
            .find("fn confirmed_preview_matches_plan(")
            .expect("the pure preview-identity core must exist");
        let helper_region = &source[helper..helper + 1600];
        assert!(
            helper_region.contains("preview_checkpoint_id") && helper_region.contains("None"),
            "the identity core must fail closed on an absent previewed id"
        );
    }

    /// PR #1025 review 6585027595 P2 (preview sampling order): checkpoint_diff
    /// used to check idleness BEFORE reading the generation. A peer turn
    /// reserving in that gap incremented the generation, wrote files after
    /// the diff was taken and finished before the user confirmed — the rewind
    /// then saw an idle root and the SAME generation on both sides, so the
    /// preview was treated as fresh although it never reflected the peer's
    /// writes. The generation must be sampled BEFORE the activity checks and
    /// re-sampled after the blocking diff: a stable bracketing interval
    /// proves no same-root reservation occurred anywhere between the sample
    /// and the diff. (A peer starting AFTER the sample is the separate
    /// rewind-time generation comparison — rewind_preview_is_fresh — and is
    /// deliberately not covered here.)
    #[test]
    fn checkpoint_diff_samples_the_generation_before_the_activity_checks() {
        let source = include_str!("checkpoints.rs").replace("\r\n", "\n");
        let start = source
            .find("pub async fn checkpoint_diff")
            .expect("checkpoint_diff must exist");
        let end = source[start..]
            .find("#[derive(Debug, Clone, Serialize)]")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let sample = region
            .find("execution_root_generation(&execution)")
            .expect("the preview's generation must be sampled");
        let busy = region
            .find("pool.is_turn_active(&session_id)")
            .expect("the same-session soft busy gate must stay wired");
        let peer = region
            .find("reject_if_peer_busy(")
            .expect("the cross-session soft busy gate must stay wired");
        assert!(
            sample < busy && sample < peer,
            "the generation must be sampled BEFORE the activity checks: a peer \
             reserving between the checks and the sample used to escape the \
             preview's freshness credential entirely (P2)"
        );
        assert_eq!(
            region
                .matches("execution_root_generation(&execution")
                .count(),
            2,
            "the preview interval must be bracketed by two samples: a second \
             read after the blocking diff proves no same-root reservation \
             happened while the diff ran"
        );
        let stability = region
            .find("preview_interval_is_stable(")
            .expect("the stable preview interval must be validated through the pure core");
        assert!(
            peer < stability,
            "the stability check must run after the activity checks (it \
             covers the whole sampling interval)"
        );
    }

    /// PR #1025 review 6585027595 P2 (repeat post-restore failures): each
    /// failed retry appends another pending binding record whose fresh
    /// PreRestore snapshots the ALREADY-RESTORED tree. The rewind
    /// orchestrator must feed the ledger and the rewind TARGET commit into
    /// every binding resolver so records binding that tree are skipped and
    /// the ORIGINAL binding is carried; the file-local newest-match copy of
    /// the early-refusal lookup must be gone (it would answer P2 and refuse
    /// the carried chain).
    #[test]
    fn rewind_binding_resolvers_receive_the_target_tree_evidence() {
        let source = include_str!("checkpoints.rs").replace("\r\n", "\n");
        let start = source
            .find("pub async fn rewind_to_turn")
            .expect("rewind_to_turn must exist");
        let end = source[start..]
            .find("pub struct RewindUndoInfo")
            .expect("the region end marker must exist");
        let region = &source[start..start + end];
        let window_after = |needle: &str| -> String {
            let at = region
                .find(needle)
                .unwrap_or_else(|| panic!("{needle} must stay wired"));
            region[at..at + 420].to_string()
        };
        for needle in [
            "checkpoints::matching_retry_pre_restore_id(",
            "checkpoints::matching_prior_retry_bound_id(",
            "checkpoints::resolve_retry_pre_restore_id(",
        ] {
            let arguments = window_after(needle);
            assert!(
                arguments.contains("&ledger_work") && arguments.contains("target_commit"),
                "{needle} must receive the ledger root and the rewind target \
                 commit: without them a repeated failure's record binding the \
                 already-restored tree shadows the original binding (P2)"
            );
        }
        // The needle is split so this assertion's own source text does not
        // contain the literal it searches for (include_str! reads the whole
        // file, tests included).
        let local_fn_needle = concat!("fn matching_prior_retry_bound_id", "(");
        assert!(
            !source.contains(local_fn_needle),
            "the file-local newest-match lookup must be gone: it cannot skip \
             records binding the already-restored tree, so the early-refusal \
             check would answer the repeated failure's id and refuse the \
             carried original (P2)"
        );
    }

    /// Pure cores of the two preview gates (PR #1025 review 6585027595): the
    /// stable-interval check and the preview-identity check, both fail-closed.
    #[test]
    fn preview_gate_pure_cores_fail_closed() {
        assert!(preview_interval_is_stable(7, 7));
        assert!(!preview_interval_is_stable(7, 8));
        assert!(!preview_interval_is_stable(0, 0 + 1));

        let plan_checkpoint = RewindPlan {
            checkpoint: Some(checkpoints::CheckpointMeta {
                id: "c12-42".to_string(),
                turn: Some(2),
                kind: checkpoints::CheckpointKind::Turn,
                label: String::new(),
                commit: "abc123".to_string(),
                created_at: 42,
            }),
            degraded: false,
        };
        assert!(confirmed_preview_matches_plan(Some("c12-42"), &plan_checkpoint).is_ok());
        let missing_id_error = confirmed_preview_matches_plan(None, &plan_checkpoint).expect_err(
            "an absent previewed id must fail closed for a code-restoring rewind (a missing \
                 credential must not skip the identity check)",
        );
        assert!(missing_id_error.contains("c12-42"));
        let mismatch_error = confirmed_preview_matches_plan(Some("c12-7"), &plan_checkpoint)
            .expect_err("a different checkpoint id must refuse");
        assert!(mismatch_error.contains("c12-7") && mismatch_error.contains("c12-42"));

        // Conversation-only and degraded rewinds restore no code: nothing to
        // compare, no refusal even without an id.
        let plan_conversation_only = RewindPlan {
            checkpoint: None,
            degraded: true,
        };
        assert!(confirmed_preview_matches_plan(None, &plan_conversation_only).is_ok());
        assert!(confirmed_preview_matches_plan(Some("c12-42"), &plan_conversation_only).is_ok());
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
    /// admission flock → turn reservation → root rewind flag → undoability
    /// precheck (locked reader) → deferred code restore → locked transcript
    /// restore, guard released only after that restore returns, deferred
    /// cleanup finished after the guard drops, and the self-locking public
    /// restore variant must stay gone.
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
            .find("crate::features::sessions::lock_rewind_admission(")
            .expect("undo_last_rewind must take the operation-level admission flock itself");
        let reserve = region
            .find("reserve_turn(&session_id)")
            .expect("the turn reservation must stay wired");
        let root_rewind = region
            .find("begin_execution_root_rewind(&execution)")
            .expect("the execution-root rewind flag must stay wired");
        let precheck = region
            .find("resolve_rewind_undo_state_under_admission(&store_probe")
            .expect("the undoability precheck must use the locked reader while admission is held");
        let code_restore = region
            .find("checkpoints::restore_checkpoint_preserving_deferred(")
            .expect("the working-tree restore step must stay present");
        let transcript_restore = region
            .find("restore_rewound_turns_locked(")
            .expect("the transcript restore must go through the locked variant that receives the held guard");
        let guard_arg = {
            let tail = &region[transcript_restore..];
            transcript_restore
                + tail
                    .find("&admission)")
                    .expect("the locked restore must receive the held admission guard")
        };
        let drop_guard = region
            .find("drop(admission);")
            .expect("the admission guard must be released at a deterministic point");
        let finish = region
            .find("finish_deferred_checkpoint_cleanups(deferred_cleanups)")
            .expect("slow checkpoint ref cleanup must finish outside the admission guard");
        assert!(
            flock < reserve
                && reserve < root_rewind
                && root_rewind < precheck
                && precheck < code_restore
                && code_restore < transcript_restore,
            "admission must precede reservation/root flag, precheck, and both restores (no workspace or transcript mutation may precede admission; fail closed with the tree untouched)"
        );
        assert!(
            guard_arg < drop_guard && transcript_restore < drop_guard && drop_guard < finish,
            "the admission guard must be released only AFTER the transcript restore returns, and deferred cleanup must finish after release"
        );
        assert!(
            !region.contains("restore_rewound_turns("),
            "undo must not call the self-locking public restore (it would re-acquire the held flock = self-timeout)"
        );
        assert!(
            !region.contains("checkpoints::restore_checkpoint("),
            "undo must use the deferred restore variant (eviction cleanup must not run inside admission)"
        );
        assert_eq!(
            region.matches("lock_rewind_admission(").count(),
            1,
            "undo_last_rewind must acquire the admission flock exactly once"
        );
        assert!(
            !region.contains("lock_rewound_turns_file("),
            "undo_last_rewind must use the 180s operation admission lock, not the 10s sidecar RMW lock"
        );
    }

    /// Newest matching prior retry record's bound id is selected, skipping
    /// records for other keep counts/revisions and unbound (degraded) records.
    /// The lookup lives in the shared feature layer now (it carries the
    /// target-tree skip there); the carry filter is inert here (no target
    /// commit passed), so this pins the desktop wiring's matching semantics.
    #[test]
    fn prior_retry_bound_id_matches_keep_turns_and_original_revision() {
        let record = |kept_turns: u32, original_revision: &str, bound: Option<&str>| {
            crate::features::sessions::RewoundTurnsRecord {
                rewound_at: "2026-08-21T10:00:00Z".into(),
                original_revision: original_revision.into(),
                kept_turns,
                pre_restore_checkpoint_id: bound.map(str::to_string),
                truncated_revision: String::new(),
                removed_messages: Vec::new(),
                kept_message_count: 2,
            }
        };
        let records = vec![
            record(1, "rev-1", Some("p1-old")),
            record(2, "rev-2", Some("p2-other")),
            record(1, "rev-1", None),
            record(1, "rev-1", Some("p1-new")),
        ];
        let unused_ledger = std::path::Path::new("/unused-by-inert-target-filter");
        assert_eq!(
            checkpoints::matching_prior_retry_bound_id(
                &records,
                1,
                Some("rev-1"),
                &[],
                unused_ledger,
                None,
            ),
            Some("p1-new")
        );
        assert_eq!(
            checkpoints::matching_prior_retry_bound_id(
                &records,
                1,
                Some("rev-x"),
                &[],
                unused_ledger,
                None,
            ),
            None
        );
        assert_eq!(
            checkpoints::matching_prior_retry_bound_id(
                &records,
                2,
                Some("rev-2"),
                &[],
                unused_ledger,
                None,
            ),
            Some("p2-other")
        );
        assert_eq!(
            checkpoints::matching_prior_retry_bound_id(&records, 1, None, &[], unused_ledger, None,),
            None
        );
    }

    /// Undo's precheck runs while admission is held, so it must use the
    /// caller-holds-lock reader; the unlocked query path keeps the
    /// try-lock-and-recheck reader.
    #[test]
    fn undo_probe_uses_locked_reader_under_admission() {
        let source = include_str!("checkpoints.rs");
        let start = source
            .find("fn resolve_rewind_undo_state_with(")
            .expect("resolve_rewind_undo_state_with must exist");
        let end = source[start..]
            .find("fn rewind_undo_state_inner")
            .expect("resolve_rewind_undo_state_with body end marker");
        let region = &source[start..start + end];
        assert!(
            region.contains("latest_rewound_turns_record_under_admission(session_id)"),
            "undo probe must use the caller-holds-lock reader"
        );
        assert!(
            region.contains("latest_rewound_turns_record(session_id)"),
            "the unlocked query path must keep its try-lock reader"
        );
    }
}
