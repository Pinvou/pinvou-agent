use super::prelude::*;
use crate::features::assistant::engine::TurnAdmissionMetadata;
use crate::features::assistant::engine_pool::user_display_message;

/// 手动触发上下文压缩。用户点 token 进度条 → 立即压缩当前对话历史。
/// 触发后 engine 会发 CompactionStarted / Completed / Failed 事件，
/// 通过 chat:compaction 系列 event 通知前端。
#[tauri::command]
pub async fn compact_now(
    session_id: Option<String>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<(), String> {
    let sid = require_active_sid(session_id, &store)?;
    pool.compact_now(&sid)
        .await
        .map_err(|e| format!("compact_now: {e:#}"))
}

// ===================== 阶段 D: Plan / YOLO 双模式 =====================

/// 查询当前 session 的 mode 状态（前端启动 / 切换 session 时拉一次）。
#[derive(Serialize)]
pub struct SessionModeStateView {
    #[serde(flatten)]
    state: SessionModeState,
    /// Whether the product-level multi-agent mode is available for this session.
    /// This is resolved by SessionPolicy instead of inferred by the frontend.
    /// Swarm-regime scope (scheduled sessions excluded) so the toggle hides
    /// where the engine would never honor the lifted caps.
    multi_agent_available: bool,
}

#[tauri::command]
pub async fn get_mode_state(
    session_id: String,
    store: State<'_, SessionStore>,
    pool: State<'_, EnginePool>,
) -> Result<SessionModeStateView, String> {
    Ok(SessionModeStateView {
        state: store.mode_state(&session_id),
        multi_agent_available: pool.swarm_mode_available(&session_id),
    })
}

/// code 会话权限模式的全局偏好：新建 code 会话的默认 mode（`last_mode`，
/// None = 首次使用 → Plan）与 yolo 一次性确认标志。前端 code 页启动/进草稿时拉取。
#[tauri::command]
pub async fn get_code_permission_prefs(
    store: State<'_, SessionStore>,
) -> Result<crate::platform::prefs::CodePermissionPrefs, String> {
    Ok(store.code_permission_prefs())
}

/// 用户在 code 页确认卡【确认】切 yolo：全局记住，之后任何会话 Plan↔yolo
/// 切换不再弹卡。确认是 UI 层语义（与 VS Code 同款），后端不在
/// `exit_plan_to_yolo` 强制门控。
#[tauri::command]
pub async fn confirm_code_yolo(
    store: State<'_, SessionStore>,
) -> Result<crate::platform::prefs::CodePermissionPrefs, String> {
    // Round-54 audit A5: the settings transaction holds the cross-process
    // settings.json.lock across keychain I/O (a CLI `models` command parked
    // at a keychain prompt can hold it for minutes) — join it on a blocking
    // worker instead of parking this runtime worker, like the settings
    // family.
    let store = store.inner().clone();
    super::settings::join_blocking("confirm_code_yolo", move || store.confirm_code_yolo()).await
}

/// The per-lane (work/code) global default modes. Fetched at startup / on
/// entering the draft state to drive the draft-state chip; None = the lane
/// was never explicitly chosen (defaults code→plan, work→yolo).
#[tauri::command]
pub async fn get_mode_defaults(
    store: State<'_, SessionStore>,
) -> Result<crate::core::mode_state::ModeDefaultsView, String> {
    Ok(store.mode_defaults())
}

/// Explicit draft-state mode switch: writes the matching lane's global
/// default (new sessions follow it as their default). Switches inside
/// already-materialized sessions do not go through here
/// (`set_plan_mode_next`/`exit_plan_to_yolo` write only per-session
/// records) — two-lane semantics: drafts write the global, sessions write
/// their own record.
#[tauri::command]
pub async fn set_mode_default(
    lane: String,
    mode: SerializableMode,
    store: State<'_, SessionStore>,
) -> Result<crate::core::mode_state::ModeDefaultsView, String> {
    let lane = crate::core::mode_state::ModeLane::parse(&lane)?;
    // Round-54 audit A5: same blocking-worker join as confirm_code_yolo —
    // the draft-state switch persists through the settings transaction.
    let store = store.inner().clone();
    super::settings::join_blocking("set_mode_default", move || {
        store.set_mode_default(lane, mode);
        Ok(store.mode_defaults())
    })
    .await
}

// ===================== 卡片池: 专家面具 =====================

/// 列出全部专家卡的**摘要**（不含 body，~200 卡）。前端进卡片池拉一次缓存。
/// Side B: body 太大（~6K 字/张），不随 list 下发，加持/详情时按需取。

/// 用户在 composer chip 选 Plan：设 mode=Plan。
/// 下一条 chat 消息带 mode=Plan 发送，底座自动切只读工具集 + ReadOnly sandbox。
#[tauri::command]
pub async fn set_plan_mode_next(
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<SessionModeState, String> {
    store
        .set_mode(&session_id, SerializableMode::Plan)
        .map_err(|error| format!("set_plan_mode_next({session_id}): {error:#}"))?;
    Ok(store.mode_state(&session_id))
}

/// 用户在 composer chip 选 Yolo（从 Plan 退回）：mode 切 Yolo。
/// 对话历史天然保留，AI 在 YOLO 下能看到之前讨论的 context。
#[tauri::command]
pub async fn exit_plan_to_yolo(
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<SessionModeState, String> {
    store
        .set_mode(&session_id, SerializableMode::Yolo)
        .map_err(|error| format!("exit_plan_to_yolo({session_id}): {error:#}"))?;
    Ok(store.mode_state(&session_id))
}

// ===================== 多智能体模式开关（ADR-0006） =====================

/// 模型列表下方的会话级开关。开启：装配专家名册，并让下一次发送按多智能体
/// 资源边界重建引擎；关闭：让下一次发送恢复普通对话的底座资源配置。切换时
/// 回收空闲旧引擎，避免旧 hook / 深度 / 并发配置泄漏到新模式；正在生成时拒绝
/// 切换。工具面不随开关变化——与主线完全一致：`workflow` 保持可用（蜂群契约
/// 不教学不推荐），裸 `agent` 本就对所有会话可用。
#[tauri::command]
pub async fn set_multi_agent_mode(
    session_id: String,
    enabled: bool,
    store: State<'_, SessionStore>,
    pool: State<'_, EnginePool>,
) -> Result<SessionModeState, String> {
    // 持久化开关并回收旧引擎之前先过两道门：id 形状校验（避免非法 id
    // 逃逸会话边界）+ 会话确实存在（防 IPC 直调给不存在的 id 造孤儿状态）。
    crate::features::sessions::validate_session_id(&session_id)
        .map_err(|error| format!("set_multi_agent_mode: {error:#}"))?;
    // Aux = scoped Q&A engine (ADR-0006 round-32 minor 20, upgraded by
    // ADR-0024 to at-most-one-scoped-read-tool): explicit rejection, same
    // stance as the sibling metadata commands.
    if crate::features::sessions::is_aux_session_id(&session_id) {
        return Err(
            "set_multi_agent_mode: auxiliary conversations do not take multi-agent mode".into(),
        );
    }
    store
        .load(&session_id)
        .map_err(|error| format!("set_multi_agent_mode({session_id}): 会话不存在: {error:#}"))?;
    // EngineConfig 的深度、并发、准入上限不能完整热切；同时 SendMessage 会覆盖
    // engine 级 hook。内存名册装配、状态持久化与旧引擎回收必须和发送共用同一个
    // lifecycle + turn gate，避免切换/发送竞态。关闭也必须回收，否则普通对话
    // 会继续背着多智能体限制。生成中 reserve 会直接拒绝，不会打断当前回复。
    pool.reconfigure_multi_agent_mode(&session_id, enabled)
        .await
        .map_err(|error| format!("set_multi_agent_mode({session_id}): {error:#}"))?;
    Ok(store.mode_state(&session_id))
}

/// `accept_plan` 切 Yolo 后注入的执行指令文本。抽成函数供单测钉契约:
/// 必须裹住方案全文 + 带明确"立即执行"信号,否则切了 Yolo 但 AI 收到空指令不知道干嘛。
pub(super) fn accept_plan_instruction(plan_markdown: &str) -> String {
    format!("用户已批准方案,立即开始执行。方案:\n\n{plan_markdown}")
}

/// 用户点 plan_card [✅ 就这么干]：接受 plan，切 YOLO 执行(对齐底座 accept-yolo)。
/// 流程：
///   1. 设 mode=Yolo
///   2. 用 plan_markdown 作为指令前缀发一条 user message 触发执行(底座共享 PlanState 仍在)
/// 前端在调用前应在消息流追加 user 气泡显示「✅ 就这么干」让用户感知。
#[tauri::command]
pub async fn accept_plan(
    session_id: String,
    plan_id: String,
    plan_markdown: String,
    display_message: Option<String>,
    store: State<'_, SessionStore>,
    pool: State<'_, EnginePool>,
) -> Result<SessionModeState, String> {
    let mut reservation = pool
        .reserve_turn(&session_id)
        .map_err(|error| format!("reserve accept_plan turn: {error:#}"))?;
    // 与 chat.rs 同款的 turn 快照前奏：accept_plan 发送真实用户消息（
    // 与底座 era 计数 count_user_turns 同口径），切 YOLO 执行恰是最高风险的一轮——
    // 缺快照会让其编辑只能连同前一轮一起回退（评审 M6）。失败/超预算如实记
    // 日志不阻断 turn（设计 §5 降级语义）；发送失败按 id 作废「未成活」快照。
    // Computed BEFORE the snapshot so the checkpoint label quotes this turn's
    // actual display content; the literal below is only the no-display-message
    // fallback. That fallback is fixed zh persisted as ledger fidelity data
    // (historical fidelity with the pre-cleanup surface) and printed verbatim
    // by the CLI — localizing it is a consumer-side decision, not a label-side
    // one (PR #602).
    let display_content = display_message
        .map(|message| message.trim().to_string())
        .filter(|message| !message.is_empty())
        .unwrap_or_else(|| "✅ 就这么干".to_string());
    let mut created_snapshot_id: Option<String> = None;
    let mut checkpoint_ledger_root = None;
    if store.is_code_session(&session_id) {
        let roots = store
            .session_roots(&session_id)
            .map_err(|error| format!("解析会话根失败: {error:#}"))?;
        checkpoint_ledger_root = Some(roots.ledger.clone());
        let store_count = store.inner().clone();
        let sid_count = session_id.clone();
        let checkpoint_ledger = roots.ledger.clone();
        let checkpoint_execution = roots.execution.clone();
        let label = display_content.clone();
        let snapshot = tauri::async_runtime::spawn_blocking(move || {
            if !crate::features::code_checkpoints::execution_root_within_snapshot_budget(
                &checkpoint_execution,
                &checkpoint_ledger,
            ) {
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
                .map(|session| {
                    crate::features::code_checkpoints::count_user_turns(&session.messages) + 1
                })
                .ok();
            crate::features::code_checkpoints::create_checkpoint(
                &checkpoint_ledger,
                &checkpoint_execution,
                turn_number,
                crate::features::code_checkpoints::CheckpointKind::Turn,
                &label,
            )
            .map(Some)
        })
        .await;
        created_snapshot_id = match snapshot {
            Ok(Ok(Some(meta))) => Some(meta.id),
            Ok(Ok(None)) => {
                log::info!(
                    "[pinvou3][accept_plan] checkpoint skipped sid={session_id}: execution root over snapshot size budget or not fully readable (see earlier checkpoint estimate log)"
                );
                None
            }
            Ok(Err(error)) => {
                // git alias 冲突：与 chat.rs 同款 error 级显式上报（评审 M1）。
                if format!("{error:#}").contains("alias") {
                    log::error!(
                        "[pinvou3][accept_plan] checkpoint failed (git alias conflict, session has no rewind entries) sid={session_id}: {error:#}"
                    );
                } else {
                    log::warn!(
                        "[pinvou3][accept_plan] checkpoint failed sid={session_id}: {error:#}"
                    );
                }
                None
            }
            Err(error) => {
                log::warn!(
                    "[pinvou3][accept_plan] checkpoint task failed sid={session_id}: {error}"
                );
                None
            }
        };
    }
    let plan_claim = match store.claim_pending_plan(&session_id, &plan_id) {
        Ok(claim) => claim,
        Err(error) => {
            super::checkpoints::drop_unsent_turn_checkpoint(
                checkpoint_ledger_root.clone(),
                created_snapshot_id.clone(),
                &session_id,
                "accept_plan",
            )
            .await;
            return Err(format!("accept_plan({session_id}): {error:#}"));
        }
    };
    let accepted_mode_state = plan_claim.accepted_state().clone();
    if let Err(error) = reservation.set_admission_metadata(TurnAdmissionMetadata::accept_plan(
        plan_id.clone(),
        accepted_mode_state.clone(),
    )) {
        super::checkpoints::drop_unsent_turn_checkpoint(
            checkpoint_ledger_root.clone(),
            created_snapshot_id.clone(),
            &session_id,
            "accept_plan",
        )
        .await;
        return Err(format!("prepare accept_plan admission: {error:#}"));
    }
    // 候选专家只从计划正文（plan_markdown）匹配，不加 accept 前缀——与快照同源；
    // 实际发送内容仍是包装后的 accept 指令。蜂群契约在 spawn 级 instructions，
    // 这里不再改写消息内容。
    let prepared_delegation = super::multiagent::prepare_delegation_turn(
        pool.inner(),
        &session_id,
        accepted_mode_state.multi_agent,
        accept_plan_instruction(&plan_markdown),
        super::multiagent::MatchSource(&plan_markdown),
    );
    // 接受计划是一条追加发送的用户消息:落在会话记录末尾,该下标作为在飞轮次的锚点。
    let timing_turn_id = super::sessions::start_turn_anchored_async(
        store.inner().clone(),
        session_id.clone(),
        |messages| Some(messages.len()),
        false,
    )
    .await;
    // 预约 epoch 冻结在 reserve 时刻(reserve 在登记之前,见上方 reserve_turn
    // 早退),紧跟登记绑定、不跨 await:未提交认领按同一 epoch 精确收口本条目,
    // 提交令牌也按同一 epoch 反向绑定(与 chat.rs / memory.rs 同一口径,
    // 2026-11-26 review 指控 3 二轮:接受计划的路径此前漏绑,收口只能落队尾)。
    crate::features::assistant::timing::bind_turn_epoch(
        &session_id,
        &timing_turn_id,
        reservation.generation(),
    );
    if let Err(error) = pool
        .send_reserved_user_message(
            &session_id,
            prepared_delegation.content,
            user_display_message(display_content),
            SerializableMode::Yolo.to_app_mode(),
            false,
            prepared_delegation.expert_snapshot,
            prepared_delegation.expert_candidates,
            reservation,
        )
        .await
    {
        crate::features::assistant::timing::finish_turn_by_id(
            &session_id,
            &timing_turn_id,
            "send_error",
            Some(&format!("{error:#}")),
        );
        // 发送失败：作废「未成活」快照（与 chat.rs 同款，按 id 精确删除）。
        super::checkpoints::drop_unsent_turn_checkpoint(
            checkpoint_ledger_root,
            created_snapshot_id,
            &session_id,
            "accept_plan",
        )
        .await;
        let rollback = plan_claim.rollback();
        return Err(match rollback {
            Ok(()) => format!("accept_plan send_user_message: {error:#}"),
            Err(rollback_error) => format!(
                "accept_plan send_user_message: {error:#}; restore plan claim failed: {rollback_error:#}"
            ),
        });
    }
    // Round-54 audit A5, round-1 correction: commit runs
    // finish_pending_plan_claim plus the accepted-mode persist — a
    // `_session_mode_states.json` sidecar RMW under a std Mutex, NOT the
    // settings transaction (the audit's "plan accept" label pointed here,
    // but this file's settings-transaction callers are confirm_code_yolo
    // and set_mode_default above). Still joined on a blocking worker: the
    // sidecar RMW is file I/O and need not park this runtime worker.
    // Log-only on a failed join: the turn is already submitted, and
    // persist_accepted_yolo_mode's own write-failure arm has the same
    // tolerance.
    let joined = tauri::async_runtime::spawn_blocking(move || plan_claim.commit()).await;
    if let Err(error) = joined {
        eprintln!("[sessions] accept_plan commit join failed: {error}");
    }
    Ok(accepted_mode_state)
}

/// 超级权限开关：当前用户能否跑 sudo 免密。
/// 源真相 = `/etc/sudoers.d/pinvou3` 是否存在；前端启动时调一次同步 UI 状态。
#[tauri::command]
pub async fn get_super_permission_status() -> Result<bool, String> {
    Ok(crate::platform::super_permission::is_enabled())
}

/// 切换超级权限。开启时 pkexec 弹系统密码框写 sudoers，关闭时 pkexec 删文件。
/// After toggling, rebuild and hot-refresh the execpolicy ruleset of every
/// running engine (sudo hard-deny is added/removed with the toggle); the
/// session's sudo guidance state is injected live by the per-turn reminder
/// (the static prompt renders only at spawn and is not hot-refreshed).
/// Returns the real effective state (unchanged when pkexec fails/is cancelled).
///
/// Holds the process-wide [`crate::platform::super_permission::TOGGLE_LOCK`]
/// for the whole sequence: pkexec write/remove → `refresh_permission_rulesets`
/// rebuild + broadcast (the rebuild re-reads the sudo state from disk inside
/// `safety_deny_rules`) → the effective-state read-back for the return
/// value. All of it runs serialized as one unit, so concurrent toggles no
/// longer interleave and the sudo hard-deny ruleset is never rebuilt from a
/// snapshot older than the toggle itself (the toggle-vs-toggle
/// stale-snapshot window registered in safety_deny_rules is closed;
/// the connector/marketplace-vs-toggle refresh windows remain registered
/// there as transient residues — this lock does not cover them).
/// Toggling is a low-frequency user action, so holding the lock across the
/// slow pkexec call is acceptable; the lock is held only here, the guard is
/// scoped to the function, and an early pkexec error return releases it
/// automatically without blocking other Tauri commands. The pkexec wait
/// itself runs on the blocking pool (it blocks on the polkit dialog for as
/// long as the user takes), so it does not park an async worker thread.
#[tauri::command]
pub async fn set_super_permission(
    enabled: bool,
    pool: State<'_, EnginePool>,
) -> Result<bool, String> {
    let _toggle_guard = crate::platform::super_permission::TOGGLE_LOCK.lock().await;
    let toggle_result = if enabled {
        tokio::task::spawn_blocking(crate::platform::super_permission::enable)
    } else {
        tokio::task::spawn_blocking(crate::platform::super_permission::disable)
    };
    toggle_result
        .await
        .map_err(|e| format!("super-permission toggle task failed: {e}"))??;
    // refresh_all_instructions is a deliberate no-op today (engine_pool.rs):
    // the static prompt renders once at engine spawn and the sudo guidance
    // state is not part of the static segment — it is injected live by the
    // per-turn reminder (super_permission::turn_reminder), so the toggle takes
    // effect on the next turn. Keep this call as a hook point: if instructions
    // hot-refresh is ever restored, the toggle sequence is the right trigger.
    pool.refresh_all_instructions().await;
    // sudo hard-deny rules are added/removed with the toggle state (deny sudo
    // while off / allow while on): recompute and hot-refresh the execpolicy
    // ruleset of every running engine so it applies from the next turn. Same
    // channel as the connector/skill toggles.
    pool.refresh_permission_rulesets().await;
    Ok(crate::platform::super_permission::is_enabled())
}

// 修法 D 删除了 revise_plan 命令.
// 用户点 [✏️ 改改] 时前端走 CodeWhale 底座做法:不切 phase, 仅 input 预填"修订方案:"前缀.
// phase 保持 Ready, 下一条 chat 触发的 Ready reminder 已包含"用户发新消息=隐式修订"语义.

#[cfg(test)]
mod accept_plan_timing_tests {
    /// 接受计划的登记必须紧跟预约 epoch 绑定(2026-11-26 review 指控 3 二轮):
    /// 该路径此前漏绑,未提交认领与提交令牌都只能落队尾——并发登记窗口里
    /// 队尾可能属于别的轮次。绑定必须位于登记之后、发送 await 之前。
    #[test]
    fn accept_plan_binds_the_reservation_epoch_right_after_registration() {
        let source = include_str!("interaction.rs");
        let start = source
            .find("pub async fn accept_plan(")
            .expect("accept_plan must exist");
        let body = &source[start..];
        let end = [
            "\n#[tauri::command]",
            "\n#[cfg(test)]",
            "\npub async fn ",
            "\npub fn ",
        ]
        .iter()
        .filter_map(|delimiter| body.find(delimiter))
        .min()
        .map_or(body.len(), |offset| offset);
        let counted = crate::platform::test_support::comment_filtered(&body[..end]);
        let register_at = counted
            .find("super::sessions::start_turn_anchored_async(")
            .expect("accept_plan must register through start_turn_anchored");
        let bind_at = counted[register_at..]
            .find("crate::features::assistant::timing::bind_turn_epoch(")
            .expect("accept_plan must bind the reservation epoch right after registering");
        assert!(
            counted[register_at + bind_at..]
                .find("reservation.generation()")
                .is_some(),
            "the binding must carry the frozen reservation epoch"
        );
        // Both offsets absolute: the register call spans several lines (the
        // async variant awaits the blocking-pool transcript read), so a
        // relative comparison would degenerate.
        let bind_abs = register_at + bind_at;
        let send_abs = bind_abs
            + counted[bind_abs..]
                .find(".send_reserved_user_message(")
                .expect("accept_plan must submit through the reserved send");
        assert!(
            register_at < bind_abs && bind_abs < send_abs,
            "the epoch binding must precede the reserved send (no await in between)"
        );
    }
}

/// 用户点 plan_card [🚪 算了]：放弃这个方案,但**留在当前模式**(Plan 不踢回 Yolo)。
/// "算了"= 这个方案不要了,不等于退出规划态;要换模式用户自己点 chip。
/// 与 accept_plan(切 Yolo 执行) / exit_plan_to_yolo(切 Yolo 直接干) 区别:discard 只关卡片、不动 mode。
#[tauri::command]
pub async fn discard_plan(
    session_id: String,
    plan_id: String,
    store: State<'_, SessionStore>,
    app: AppHandle,
) -> Result<SessionModeState, String> {
    // 不动 mode——放弃方案 ≠ 退出 Plan;仅回传当前状态供前端刷新卡片。
    let mode_state = store
        .discard_pending_plan(&session_id, &plan_id)
        .map_err(|error| format!("discard_plan({session_id}): {error:#}"))?;
    let payload = serde_json::json!({
        "session_id": session_id,
        "plan_id": plan_id,
        "action": "discard_plan",
        "mode_state": mode_state,
    });
    let _ = app.emit("chat:plan_resolved", payload.clone());
    crate::features::remote_control::forward_app_event(&app, "chat:plan_resolved", payload);
    Ok(mode_state)
}

// ===================== request_user_input 工具气泡 =====================

/// 前端选择气泡点击后调用：把用户选择回传给 engine,解锁 await_user_input。
/// answers 数组里每项 { id, label, value } 对应底座 `UserInputAnswer`。
#[tauri::command]
pub async fn submit_user_input(
    tool_call_id: String,
    answers: Vec<UserInputAnswer>,
    session_id: Option<String>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<(), String> {
    let sid = require_active_sid(session_id, &store)?;
    let response = UserInputResponse { answers };
    pool.submit_user_input(&sid, tool_call_id, response)
        .await
        .map_err(|e| format!("submit_user_input: {e:#}"))
}

/// 前端 ✕ 按钮 / 切换 session 时调用：取消 request_user_input。
/// engine 把工具结果置为 "User input cancelled" error,LLM 收到后会继续 turn。
#[tauri::command]
pub async fn cancel_user_input(
    tool_call_id: String,
    session_id: Option<String>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<(), String> {
    let sid = require_active_sid(session_id, &store)?;
    pool.cancel_user_input(&sid, tool_call_id)
        .await
        .map_err(|e| format!("cancel_user_input: {e:#}"))
}

/// 会话当前的挂起输入请求与 turn 状态。
///
/// 代码页（CodexAcpView）的会话 lane 随组件卸载销毁，`chat:user_input_required`
/// 事件不重发；remount 加载会话时调本命令还原确认卡并恢复 busy 展示。
#[derive(serde::Serialize)]
pub struct PendingUserInputState {
    pub busy: bool,
    pub pending: Vec<crate::features::assistant::pending_user_input::PendingUserInput>,
}

#[tauri::command]
pub async fn get_pending_user_inputs(
    session_id: String,
    pool: State<'_, EnginePool>,
) -> Result<PendingUserInputState, String> {
    Ok(PendingUserInputState {
        busy: pool.is_turn_active(&session_id),
        pending: crate::features::assistant::pending_user_input::list(&session_id),
    })
}

// ===================== Pinvou v4 召唤式检阅 =====================

/// Boss 主动召唤 Pinvou 检阅当前 session 的工作（设计 `docs/品悟v4-召唤式评审设计.md` §1）。
/// 取该 session 全部 messages → 投影/全喂 → 单次独立 LLM 审查 → 返回 personas/issues。
/// 纯召唤、不替 Boss 决策；自动触发已彻底移除。
#[tauri::command]
pub async fn summon_pinvou(
    session_id: Option<String>,
    focus: Option<String>,
    mode: Option<String>,
    store: State<'_, SessionStore>,
    pool: State<'_, EnginePool>,
) -> Result<crate::features::review::PinvouReview, String> {
    let sid = require_active_sid(session_id, &store)?;
    let session = store
        .load(&sid)
        .map_err(|e| format!("summon_pinvou load({sid}): {e:#}"))?;
    let bridge = pool
        .fresh_bridge_for(&sid)
        .await
        .map_err(|e| format!("summon_pinvou prepare bridge({sid}): {e:#}"))?;
    let workspace = store
        .ledger_root(&sid)
        .map_err(|error| format!("resolve ledger root for {sid}: {error:#}"))?;
    crate::features::review::summon(
        &bridge,
        &session.messages,
        &workspace,
        &sid,
        focus.as_deref(),
        mode.as_deref(),
    )
    .await
    .map_err(|e| format!("summon_pinvou: {e:#}"))
}
