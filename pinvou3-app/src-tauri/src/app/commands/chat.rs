use super::attachments::{
    build_message_with_attachments_in_dir, prepare_native_user_message_in_dir,
    validate_staged_attachment_basename,
};
use super::knowledge::build_kb_agentic_guide;
use super::prelude::*;
use crate::features::assistant::engine::TurnReservation;
use crate::features::assistant::engine_pool::user_display_message;
use crate::features::assistant::image_capability::{EffectiveImageCapability, ImageInputMode};

/// 图片输入不受支持的稳定错误码(设计 §9.2 Unsupported):前端按码匹配,
/// 码后为用户可操作指引。改码字符串必须同步前端匹配处
/// (platform/tauri/bridge/chat.js、platform/web/bridge.js)。
pub(crate) const IMAGE_INPUT_UNSUPPORTED_ERROR: &str = "image_input_unsupported: \
     当前模型不支持图片。请切换到支持图片的模型,或在模型设置中配置视觉模型。";

/// 能力未知(Unknown)时的拒绝文案:与"确认不支持"区分,给出显式确认的出口
/// (设计 §6.3:Unknown 不冒充支持,但允许用户手工开启)。错误码前缀相同。
pub(crate) const IMAGE_INPUT_UNKNOWN_ERROR: &str = "image_input_unsupported: \
     当前模型的图片输入能力未知。如果它支持图片,请在模型设置中将图片输入能力\
     设为“支持图片”后重试;也可以切换到支持图片的模型,或配置视觉模型。";

/// 接收用户消息并转发给 Engine。
/// 立即返回，LLM 流式输出通过 Tauri Event 异步推给前端。
///
/// `attachments` 是前端已经过 `ingest_file` 处理后的 IngestResult 数组。
/// 非图片附件拼到 message 末尾，格式：
/// ```text
/// ---
/// 用户附上了以下文件：
///
/// ### {basename} ({kind}, ~{tokens} tokens)
/// {markdown 或 警告}
/// ---
/// ```
/// 图片附件按当前模型能力路由(设计 §9.2):Native 走结构化 LocalImage 块,
/// VisionToolFallback 维持上方文本拼接 + image_analyze 硬规则,
/// Unsupported 发送前拒绝(稳定错误码 `image_input_unsupported`)。
#[tauri::command]
pub async fn chat(
    message: String,
    attachments: Option<Vec<crate::features::files::file_ingest::IngestResult>>,
    session_id: Option<String>,
    restrict_tools: Option<bool>,
    // Scene-routed sends wrap the composer text into a routing payload before
    // it reaches the engine; the bridge passes the unwrapped composer text so
    // auto-titling records what the user actually typed (#2806 re-review).
    title_text: Option<String>,
    pool: State<'_, EnginePool>,
    acp_pool: State<'_, crate::features::codex_acp::AcpPool>,
    store: State<'_, SessionStore>,
    app: AppHandle,
) -> Result<(), String> {
    let trimmed = message.trim();
    if trimmed.is_empty() && attachments.as_ref().map_or(true, |a| a.is_empty()) {
        return Err("empty message".to_string());
    }
    // 多 session 并发:消息显式路由到指定 session(前端传 session_id);兼容旧前端时
    // 回退到全局 active_id。每条消息按各自 session 取 mode/phase/skill,送到对应 engine。
    let sid = require_active_sid(session_id, &store)?;
    if acp_pool.is_acp(&sid) {
        return Err("ACP 代码会话必须通过独立代码页面发送".to_string());
    }
    // Scheduled-run sessions have no interactive chat entry: reject them here
    // with the stable error instead of the incidental store load failure that
    // reserve_turn would produce (ensure_chat_session fail-closes on unknown
    // ids too, so a forged sid cannot probe the store).
    super::sessions::ensure_chat_session(&store, &sid, "chat")?;
    let reservation = pool
        .reserve_turn(&sid)
        .map_err(|error| format!("reserve chat turn: {error:#}"))?;
    chat_with_reservation(
        message,
        attachments,
        sid,
        restrict_tools,
        title_text,
        reservation,
        &pool,
        &store,
        &app,
    )
    .await
}

/// Complete a turn after its session was atomically reserved. Web access uses
/// this seam so attachment-handle resolution cannot race another submission.
pub(crate) async fn chat_with_reservation(
    message: String,
    attachments: Option<Vec<crate::features::files::file_ingest::IngestResult>>,
    sid: String,
    restrict_tools: Option<bool>,
    title_text: Option<String>,
    reservation: TurnReservation,
    pool: &EnginePool,
    store: &SessionStore,
    app: &AppHandle,
) -> Result<(), String> {
    if message.trim().is_empty() && attachments.as_ref().map_or(true, |a| a.is_empty()) {
        return Err("empty message".to_string());
    }
    let is_scheduled = store.scheduled_profile(&sid).is_some();
    let mode_state = store.mode_state(&sid);
    let chat_started_at = std::time::Instant::now();
    let message_len = message.len();
    let attachment_count = attachments.as_ref().map_or(0, Vec::len);
    log::info!(
        "[pinvou3][chat] request start sid={} message_len={} attachments={}",
        sid,
        message_len,
        attachment_count
    );
    let roots = store
        .session_roots(&sid)
        .map_err(|error| format!("resolve session roots for {sid}: {error:#}"))?;
    // 附件引用与落盘都走账本根（scheduled 会话 = 其 automation workspace，其余
    // 会话 = 会话私有目录），与引擎执行根解耦。
    let ledger_root = roots.ledger.clone();
    let attachment_record =
        prepare_conversation_attachment_record(attachments.as_deref().unwrap_or_default(), || {
            store
                .load(&sid)
                .map(|session| session.messages.len())
                .map_err(|error| format!("load Session {sid} for attachment references: {error:#}"))
        })?;
    if is_scheduled {
        for attachment in attachments.as_deref().unwrap_or_default() {
            validate_staged_attachment_basename(&attachment.basename).map_err(|error| {
                format!(
                    "invalid scheduled attachment basename {:?}: {error}",
                    attachment.basename
                )
            })?;
        }
    }
    let attachment_dir = if is_scheduled {
        // The scheduled engine runs in the configured project workspace, so
        // staged paths must remain relative to that same root. Isolate every
        // run under an app-named hidden directory to avoid cross-run clashes.
        format!(".pinvou3/scheduled-attachments/{sid}/attachments")
    } else {
        "attachments".to_string()
    };
    let attachments = attachments.unwrap_or_default();
    // 普通会话图片输入路由(设计 §9.2,阶段 D):仅当消息含图片附件时按当前有效
    // 模型算 Native/VisionToolFallback/Unsupported;纯文本与非图片附件行为零变化。
    // scheduled 会话不路由,保持 image_analyze 工具兜底现状(其模型由任务 profile
    // 固定,且无人值守场景无法在发送前向用户展示切换模型提示)。
    let has_images = attachments.iter().any(|a| a.kind == "image");
    // capability 仅在路由时需要一并取出:Unsupported 拒绝时据此区分
    // "确认不支持"与"能力未知",给不同用户指引(Unknown 提供显式确认出口)。
    let (image_mode, capability) = if has_images && !is_scheduled {
        let bridge = pool
            .fresh_bridge_for(&sid)
            .await
            .map_err(|error| format!("resolve image input route for {sid}: {error:#}"))?;
        (
            bridge.image_input_mode(),
            bridge.effective_image_capability(),
        )
    } else if has_images {
        (
            ImageInputMode::VisionToolFallback,
            EffectiveImageCapability::Unknown,
        )
    } else {
        (ImageInputMode::Native, EffectiveImageCapability::Unknown)
    };
    if has_images && image_mode == ImageInputMode::Unsupported {
        // 不创建 Engine turn:early return 时 reservation 随 Drop 自动释放
        // (TurnReservation::drop → on_reservation_failed 归还 turn slot),
        // 稳定错误码经 invoke Err 回传前端匹配展示。
        log::info!(
            "[pinvou3][chat] image input rejected sid={} (capability={capability:?})",
            sid
        );
        return Err(match capability {
            EffectiveImageCapability::Unknown => IMAGE_INPUT_UNKNOWN_ERROR.to_string(),
            _ => IMAGE_INPUT_UNSUPPORTED_ERROR.to_string(),
        });
    }
    // 默认标题会话用首条消息自动命名（原生代码会话与 ACP 同一语义）。
    // 命名失败不阻断发送——标题是展示层信息，正文投递才是关键路径。
    // A leading session-mention injection block is stripped before the
    // fallback branch (first_send_title_source): a refs-only + attachment
    // first send still titles after the attachment basename.
    //
    // 次序约束（2026-11-27 评审 P3，2026-11-28 复审 P3 扩展）：自动命名必须
    // 在一切 early-return 明确失败之后落笔——上方的能力拒绝、下方的图片暂存
    // （`?` 传播）都是「明确未送出」的失败点，被拒绝/失败的尝试不得消耗默认名
    // 的命名资格，否则「带图消息被拒或暂存失败 → 改正文重试成功」的会话会
    // 永久保留失败那次的题名，重试的首发正文再也写不进去。题名源先在装配前
    // 算好（message/attachments 随下方装配 move），落笔推迟到暂存成功之后。
    let title_source = super::sessions::auto_title_source(
        title_text.as_deref(),
        message.trim(),
        attachments
            .first()
            .map(|attachment| attachment.basename.as_str()),
    )
    .to_string();
    // 展示/持久化文本统一用 JSON 数组形式(前端 attachment-message.js 契约,
    // 无损表达含 ` · ` 等分隔符的合法文件名)。
    let display_content = display_chat_message(&message, &attachments);
    let raw_message = message.clone();
    // For sessions bound to a project/working directory, the persist root (the
    // session-private directory) differs from the engine cwd (the bound
    // directory), so attachment references must be absolute; unbound sessions
    // have identical roots and keep relative references. Binding is detected via
    // the explicit bound flag (same source as the engine execution root,
    // SessionStore::session_roots), not a ledger != execution path comparison
    // (see the rationale in sessions/mod.rs).
    let reference_absolute = roots.bound;
    // Native(v0.9.5 官方标记方案):图片暂存后生成 `[Attached image: <path>]`
    // 标记行,底座构建时展开为 ImageUrl 块,不注入"看不到图"硬规则;其余路径
    // 维持现有文本拼接(Fallback 含 image_analyze 硬规则提示)。两分支互斥,
    // 各自 consume message/attachments。图片暂存到引擎执行根;文本附件引用
    // 走账本根,两根不同时引用取绝对路径。
    let mut full = if has_images && image_mode == ImageInputMode::Native {
        prepare_native_user_message_in_dir(message, attachments, &roots.execution, &attachment_dir)?
    } else {
        build_message_with_attachments_in_dir(
            message,
            attachments,
            &ledger_root,
            &attachment_dir,
            reference_absolute,
        )
    };
    // 落笔点（次序约束见上方题名源注释）：图片暂存成功之后才写默认名标题，
    // 手工题名保护不变（默认名上的条件写 CAS）。
    if let Err(error) = super::sessions::apply_default_session_title(store, &sid, &title_source) {
        log::warn!("[pinvou3][chat] auto title failed for {sid}: {error}");
    }
    super::personas::unequip_persona_deleted_elsewhere(app, store, &sid);
    let pending_injections = store.take_pending_turn_injections(&sid);
    // Side B 卡片池: 加持后首条消息一次性 prepend 完整人设 body(agency-agents-zh)。
    // 之后每 turn 只靠 equip_anchor 轻锚点维持身份(EnginePool 注入),不再重灌 body。
    if let Some(body) = pending_injections.persona_body() {
        full = format!("{body}\n\n---\n\n{full}");
    }
    let memory_enabled = crate::features::memory::memory_enabled();
    match crate::features::memory::runtime_snapshot(&sid) {
        Ok(snapshot) => {
            let _ = app.emit(
                "chat:memory",
                serde_json::json!({
                    "session_id": sid.clone(),
                    "items": snapshot.items,
                    "runtime_path": snapshot.runtime_path,
                }),
            );
        }
        Err(err) => {
            eprintln!("[pinvou3-app] refresh memory runtime failed for session {sid}: {err}");
        }
    }
    // Agentic RAG:该 session 挂了知识集 → 每 turn prepend Self-RAG 自检引导,让模型自己
    // 调 kb_search 工具(engine 已注入)检索、严格基于结果作答、无依据就说不知道;需要命中
    // 附近上下文时用 kb_open_source,不直接打开二进制原文件。不再自动注入片段(注入式已
    // 废弃)。collection_name 是单行查询,直接调即可(非大查询不必 spawn)。
    //
    // 关键防线:kb_search 的可见性是 engine config.disallowed_tools 控制的,而知识库模型/
    // 索引状态可能在 engine spawn 后才变化。挂集 turn 先刷新 live engine 的工具门控;
    // 若 kb_search 当前仍不可用,不要注入“必须调用 kb_search”的提示,避免模型把提示/sudo
    // 状态当普通文本复述给用户。
    let mounted_collection_ids = store.mounted_collection_ids(&sid);
    let mounted_remote_collections = store
        .mounted_remote_collections(&sid)
        .into_iter()
        .filter(|collection| collection.enabled)
        .collect::<Vec<_>>();
    if !mounted_collection_ids.is_empty() || !mounted_remote_collections.is_empty() {
        let disallowed = pool.compute_disallowed_tools();
        let kb_search_hidden = disallowed
            .iter()
            .any(|t| t.eq_ignore_ascii_case("kb_search"));
        pool.set_disallowed_all(disallowed).await;
        if !kb_search_hidden {
            let mut collection_names = app
                .try_state::<KnowledgeService>()
                .map(|kb| {
                    mounted_collection_ids
                        .iter()
                        .filter_map(|collection_id| {
                            kb.l1().collection_name(*collection_id).ok().flatten()
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if let Some(remote) =
                app.try_state::<crate::features::remote_knowledge::RemoteKnowledgeService>()
            {
                collection_names.extend(mounted_remote_collections.iter().map(|collection| {
                    let server = remote
                        .connection(&collection.server_id)
                        .map(|connection| connection.name)
                        .unwrap_or_else(|_| collection.server_id.clone());
                    format!("{server} / #{}", collection.collection_id)
                }));
            }
            full = format!(
                "{}\n\n---\n\n{full}",
                build_kb_agentic_guide(&collection_names)
            );
        }
    }
    // 取该 session 的 mode 状态（mode + 多智能体开关）。
    // 多智能体模式（ADR-0006）：所有产生模型 turn 的入口共用同一装配——快照
    // 与候选行同源捕获；蜂群契约本体在 spawn 级 instructions，用户内容逐字透传。
    // 候选匹配只看用户原文（raw_message），不看 full 里已拼接的 persona 正文 /
    // KB 引导 / 附件引用，避免注入文本的领域词虚假抬升无关专家卡。The
    // session-mention injection block in the raw text is a machine contract,
    // not user vocabulary (its fixed English words like "read_session" would
    // spuriously hit expert n-grams), so it is stripped under the same rule
    // as titles and checkpoint labels (round-27 asto m6: the added lines are
    // English — CONTRIBUTING's comment-language rule).
    let match_source = super::sessions::strip_session_mention_block(&raw_message);
    let prepared_delegation = super::multiagent::prepare_delegation_turn(
        pool,
        &sid,
        mode_state.multi_agent,
        full,
        super::multiagent::MatchSource(match_source),
    );
    full = prepared_delegation.content;
    let mode = mode_state.mode;
    // 原生代码会话每个 turn 开始前对执行根打 checkpoint（影子 git，数据落账本根，
    // 机制见 features/code_checkpoints）。快照必须先于引擎写文件，因此在 send 前
    // 同步等待；失败不阻断 turn——如实记日志，该轮只是没有回退入口（设计 §5
    // 降级语义）。
    // created_snapshot_id 记录本轮成功登记的快照：发送失败时它是「未成活」
    // 快照——重试同号 turn 的 first-wins 对齐会锚到失败那次（内容还可能混入两次
    // 尝试之间的外部改动），发送失败路径按 id 精确作废（见下方 Err 分支；按 id
    // 也覆盖计数失败导致的 None 序号快照）。
    let mut created_snapshot_id: Option<String> = None;
    if store.is_code_session(&sid) {
        let store_count = store.clone();
        let sid_count = sid.clone();
        let checkpoint_ledger = roots.ledger.clone();
        let checkpoint_execution = roots.execution.clone();
        // The turn-checkpoint label is user-facing on the rewind surface: strip
        // the session-mention injection block the way titles/bubbles do, so a
        // refs-carrying first turn labels the checkpoint with the user's text
        // instead of the machine contract (upstream review round-10 M1). A
        // refs-only turn persists an EMPTY label by intent (round-16 m2): the
        // rewind UI keys off checkpoint counts, and an empty label beats
        // leaking the contract header.
        let checkpoint_label = super::sessions::strip_session_mention_block(&display_content)
            .trim()
            .to_string();
        let snapshot = tauri::async_runtime::spawn_blocking(move || {
            // 执行根体积门（对齐底座 snapshot 机制）：超过 2GB 的目录不做快照——
            // 全量 add -A 的 IO 与影子仓库存储都不划算，该轮如实没有回退入口
            // （返回 None 表示主动跳过，与快照失败区分）。
            if !crate::features::code_checkpoints::execution_root_within_snapshot_budget(
                &checkpoint_execution,
                &checkpoint_ledger,
            ) {
                return Ok(None);
            }
            // turn 序号用 is_user_turn_prompt 同口径计数（tool_result 不计入），
            // 计数失败（会话加载失败等）登记 None，前端按顺序兜底对齐。会话 JSON
            // 读取是阻塞 IO，与快照同驻 spawn_blocking。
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
                &checkpoint_label,
            )
            .map(Some)
        })
        .await;
        match snapshot {
            Ok(Ok(Some(meta))) => {
                created_snapshot_id = Some(meta.id);
            }
            Ok(Ok(None)) => {
                log::info!(
                    "[pinvou3][chat] checkpoint skipped sid={sid}: execution root over snapshot size budget or not fully readable (see earlier checkpoint estimate log)"
                );
            }
            Ok(Err(error)) => {
                // git alias 冲突（大小写不敏感目录下 Makefile/makefile 共存）会让
                // 该会话每轮快照都失败、永久没有回退入口——error 级显式上报，
                // 不静默 warn（评审 M1）。
                if format!("{error:#}").contains("alias") {
                    log::error!(
                        "[pinvou3][chat] checkpoint failed (git alias conflict, session has no rewind entries) sid={sid}: {error:#}"
                    );
                } else {
                    log::warn!("[pinvou3][chat] checkpoint failed sid={sid}: {error:#}")
                }
            }
            Err(error) => {
                log::warn!("[pinvou3][chat] checkpoint task failed sid={sid}: {error}")
            }
        }
    }
    let send_started_at = std::time::Instant::now();
    // 追加发送:本轮用户消息即将落在会话记录的末尾,该下标作为在飞轮次的锚点。
    let timing_turn_id = super::sessions::start_turn_anchored_async(
        store.clone(),
        sid.clone(),
        |messages| Some(messages.len()),
        false,
    )
    .await;
    // 预约的轮次 epoch 冻结在 reserve 时刻(TurnReservation::generation),紧跟
    // 登记绑定、不跨 await:未提交认领按同一 epoch 精确收口本条目,不再按会话
    // 弹队尾(2026-11-26 review 指控 3)。
    crate::features::assistant::timing::bind_turn_epoch(
        &sid,
        &timing_turn_id,
        reservation.generation(),
    );
    log::info!(
        "[pinvou3][chat] engine send start sid={} mode={:?} content_len={}",
        sid,
        mode,
        full.len()
    );
    // Tri-mode safety (S-1): the approval posture follows the session's
    // SerializableMode — Plan/Auto = per-call approvals (false, Suggest),
    // Yolo = full auto (true, Bypass).
    let approval =
        crate::features::assistant::platform::bridge::TurnApprovalPosture::from_serialized_mode(
            mode,
        );
    match pool
        .send_reserved_user_message(
            &sid,
            full,
            user_display_message(display_content.clone()),
            mode.to_app_mode(),
            approval,
            restrict_tools.unwrap_or(false),
            prepared_delegation.expert_snapshot,
            prepared_delegation.expert_candidates,
            reservation,
        )
        .await
    {
        Ok(()) => {
            pending_injections.commit();
            if let Some((message_index, attachment_references)) = attachment_record {
                if let Err(error) =
                    crate::features::files::attachment_upload::record_conversation_attachments(
                        &ledger_root,
                        &sid,
                        message_index,
                        &display_content,
                        attachment_references,
                    )
                {
                    log::warn!(
                        "[pinvou3][chat] persist attachment references failed sid={} error={}",
                        sid,
                        error
                    );
                }
            }
            if memory_enabled {
                // Long-memory records user prose, not the machine contract:
                // strip the injection block like every other user-text
                // surface (round-15 m6 — the fixed English contract words
                // must not enter the memory index as domain terms).
                crate::features::memory::record_turn_user(
                    &sid,
                    super::sessions::strip_session_mention_block(&raw_message),
                );
            }
            log::info!(
                "[pinvou3][chat] engine send ok sid={} send_elapsed_ms={} total_elapsed_ms={}",
                sid,
                send_started_at.elapsed().as_millis(),
                chat_started_at.elapsed().as_millis()
            );
            Ok(())
        }
        Err(e) => {
            // 只收自己登记的那一轮:预约可能在登记之前就已被认领作废,此后
            // 新一轮已经登记——按会话收口会把它的登记一并清掉。
            crate::features::assistant::timing::finish_turn_by_id(
                &sid,
                &timing_turn_id,
                "send_error",
                Some(&format!("{e:#}")),
            );
            // 发送失败：作废本轮「未成活」快照（按 id 精确删除），让重试的同号
            // Turn 快照成为 first-wins 对齐锚（清理性质，失败仅记日志）。
            super::checkpoints::drop_unsent_turn_checkpoint(
                Some(roots.ledger.clone()),
                created_snapshot_id,
                &sid,
                "chat",
            )
            .await;
            log::error!(
                "[pinvou3][chat] engine send failed sid={} send_elapsed_ms={} total_elapsed_ms={} error={:#}",
                sid,
                send_started_at.elapsed().as_millis(),
                chat_started_at.elapsed().as_millis(),
                e
            );
            Err(format!("send_user_message failed: {e:#}"))
        }
    }
}

/// Server-side wall-clock bound for one steer enqueue, sitting deliberately
/// BELOW the frontend's STEER_INVOKE_TIMEOUT_MS (25s,
/// platform/tauri/bridge/chat.js): a healthy engine reserves capacity
/// synchronously, so only a real wedge (an engine task alive but not draining
/// its steer channel) ever hits this, and the 5s head start lets the
/// backend's specific "nothing was enqueued" diagnosis actually win the race
/// against the frontend's generic timeout instead of being masked by it
/// (r4 review: two equal budgets launch ~simultaneously, so the backend's
/// error was mostly unreachable). Whichever side settles first, the
/// frontend's handling stays correct: the transport timeout keeps its
/// unproven-delivery recovery (degrade, no auto-resend, late-success
/// compensating withdrawal), while the backend's proven non-delivery
/// verdict degrades and auto-resends (see `steer_chat`'s failure-modes
/// note).
const STEER_CHAT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// Machine-readable prefix of the `steer_chat` timeout rejection. The frontend
/// classifies on it (`platform/tauri/bridge/chat.js` `classifySteerFailure`):
/// this verdict is PROVEN non-delivery — the timeout cancels the future at the
/// foundation's `reserve_owned()` await, before any permit or registration
/// exists — so the chip may degrade to a queued entry and auto-resend, unlike
/// the frontend's own transport timeout whose delivery state is unproven.
/// Keep the prefix and the classifier in step.
const STEER_NOT_ENQUEUED: &str = "steer_chat_not_enqueued:";

/// Mid-turn inject: while the current turn is still running, deliver a
/// user message to the next step boundary. The foundation's
/// `EngineHandle::steer` appends to session.messages automatically after
/// each tool result and before the next model call; the model sees it on
/// its next thinking pass.
///
/// Difference from `chat()`:
/// - `chat()` starts a new turn (reserve_turn → SendMessage) and is rejected
///   while turn_in_progress
/// - `steer_chat()` only enqueues into the steer channel, starts no new
///   turn, and is callable during turn_in_progress
///
/// Failure modes:
/// - session missing / engine not running → Err; the frontend takes its
///   failure-recovery path
/// - engine idle (no active turn to accept the steer) → Err; the frontend
///   takes its failure-recovery path
/// - steer channel full → the foundation's `reserve_owned().await` suspends
///   waiting for capacity (it does not error immediately); if the target
///   turn changes while waiting, it reports "steer target changed". A wedged
///   engine task that never drains is now bounded server-side too
///   (STEER_CHAT_TIMEOUT): the command settles Err with the specific
///   nothing-enqueued diagnosis (the `steer_chat_not_enqueued:` prefix,
///   `STEER_NOT_ENQUEUED` below) before the frontend's own 25s fallback has
///   given up. The timeout
///   cancels the future at the `reserve_owned()` await, i.e. BEFORE a permit
///   or registration exists — nothing was enqueued, so no `chat:steer_dropped`
///   event is owed. Because non-delivery is PROVEN, the frontend's shipped
///   reaction for this verdict (`classifySteerFailure` →
///   `backend_not_enqueued`) degrades the chip back to a queued entry and
///   auto-resends it — unlike the 25s transport timeout, whose delivery
///   state is unproven and which must NOT resend. (The older wording of this
///   note prescribed the plain failure-recovery path for this verdict; that
///   contradicted the shipped frontend and the const doc below.)
///
/// Returns the opaque steer id — the engine-generated ordinal, stamped by the
/// pool with the engine generation (`e{gen}-steer-{n}`) so ids stay
/// unambiguous across engine rebuilds; the frontend uses it to correlate
/// chat:steer_committed / chat:steer_dropped events (stamped identically by
/// the forwarder).
///
/// Rendering the user bubble does NOT go through a backend
/// chat:user_message: the local frontend converts the queued chip into a
/// bubble in place when chat:steer_committed settles (bridge/chat.js
/// settleSteerCommitted — precise control over the chip → bubble visual
/// switch, also avoiding duplication with the turn_loop drain's
/// SessionUpdated). Known limitation: it bypasses turn admission, so
/// remote/web observers do not see the steer-injected message until a full
/// reload.
#[tauri::command]
pub async fn steer_chat(
    session_id: Option<String>,
    content: String,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<String, String> {
    // Empty-content pre-check aligned with chat(): an empty steer would
    // otherwise do a full engine round-trip (allocate a permit → foundation
    // trims and drops it as empty) while the frontend has already created a
    // chip and then receives a misleading steer_dropped notice.
    if content.trim().is_empty() {
        return Err("empty steer content".to_string());
    }
    let sid = require_active_sid(session_id, &store)?;
    tokio::time::timeout(STEER_CHAT_TIMEOUT, pool.steer(&sid, content))
        .await
        .map_err(|_| {
            // Same outcome style as the foundation's own bounded failure
            // ("steer target changed while waiting for channel capacity"):
            // an Err the frontend's classifySteerFailure maps to
            // backend_not_enqueued (degrade + auto-resend), prefixed with
            // the machine token it classifies on.
            let secs = STEER_CHAT_TIMEOUT.as_secs();
            log::warn!("[pinvou3][chat] steer_chat timed out after {secs}s waiting for engine channel capacity sid={sid}");
            format!("{STEER_NOT_ENQUEUED} timed out after {secs}s waiting for engine channel capacity; nothing was enqueued")
        })?
        .map_err(|e| format!("steer_chat: {e:#}"))
}

/// Withdraw a not-yet-injected steer (the ✕ on a frontend queued chip /
/// precondition of the ⚡ zap-send).
///
/// The engine guarantees a withdrawn steer_id never enters the transcript
/// and emits one `chat:steer_dropped` when it drops it (idempotent).
///
/// Returns an explicit outcome (review P1-1): `"retired"` = the withdrawal
/// took effect and it will never inject, the frontend may safely resend
/// through another path; `"not_pending"` = committed/settled/unknown id —
/// the injection may already be done and the frontend must not resend (the
/// bubble is rendered by steer_committed). String projection of the
/// foundation's `EngineHandle::withdraw_steer` `SteerWithdrawal` enum.
///
/// Failure modes: session missing / engine not running → Err (the message
/// never entered the engine; a purely local chip removal suffices).
#[tauri::command]
pub async fn withdraw_steer(
    session_id: Option<String>,
    steer_id: String,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
) -> Result<String, String> {
    let sid = require_active_sid(session_id, &store)?;
    pool.withdraw_steer(&sid, steer_id)
        .await
        .map(str::to_string)
        .map_err(|e| format!("withdraw_steer: {e:#}"))
}

fn prepare_conversation_attachment_record(
    attachments: &[crate::features::files::file_ingest::IngestResult],
    load_message_index: impl FnOnce() -> Result<usize, String>,
) -> Result<
    Option<(
        usize,
        Vec<crate::features::files::attachment_upload::ConversationAttachmentReference>,
    )>,
    String,
> {
    if attachments.is_empty() {
        return Ok(None);
    }
    let message_index = load_message_index()?;
    let references = attachments
        .iter()
        .map(|attachment| {
            crate::features::files::attachment_upload::ConversationAttachmentReference {
                basename: attachment.basename.clone(),
                path: attachment.path.clone(),
            }
        })
        .collect();
    Ok(Some((message_index, references)))
}

fn display_chat_message(
    message: &str,
    attachments: &[crate::features::files::file_ingest::IngestResult],
) -> String {
    if attachments.is_empty() {
        return message.to_string();
    }
    // Persist a JSON array after the human-readable marker. Unlike the legacy
    // `name · name` format, this preserves every legal filename exactly.
    // The array is assembled from `Value::String` directly, so producing it is
    // infallible by construction: there is no serializer that can fail here and
    // therefore no fallback value that could misrepresent the attachment list.
    let names = serde_json::Value::Array(
        attachments
            .iter()
            .map(|attachment| serde_json::Value::String(attachment.basename.clone()))
            .collect(),
    )
    .to_string();
    if message.trim().is_empty() {
        format!("📎 {names}")
    } else {
        format!("{message}\n\n📎 {names}")
    }
}

#[cfg(test)]
mod attachment_record_tests {
    use super::{display_chat_message, prepare_conversation_attachment_record};
    use crate::features::files::file_ingest::IngestResult;

    #[test]
    fn messages_without_attachments_do_not_load_the_session_index() {
        let record = prepare_conversation_attachment_record(&[], || {
            panic!("message index must stay lazy without attachments")
        })
        .unwrap();
        assert!(record.is_none());
    }

    #[test]
    fn attachment_display_protocol_preserves_delimiter_inside_filename() {
        let attachments = vec![IngestResult {
            kind: "xlsx".into(),
            basename: "预算 · 最终.xlsx".into(),
            path: "/tmp/预算 · 最终.xlsx".into(),
            markdown: None,
            token_estimate: 0,
            byte_size: 1,
            warning: None,
        }];
        assert_eq!(
            display_chat_message("请分析", &attachments),
            "请分析\n\n📎 [\"预算 · 最终.xlsx\"]"
        );
    }
}

#[cfg(test)]
mod steer_timeout_pins {
    use super::STEER_CHAT_TIMEOUT;

    /// The 20s budget deliberately sits under the frontend's 25s transport
    /// timer so the backend's nothing-enqueued diagnosis wins that race;
    /// nothing exercises the expiry path behaviorally (a wedged pool is not
    /// fakeable in-process), so pin the literal like the rewind lock pin —
    /// a silent loosening/tightening turns red (r16 review m1: the r9
    /// sweep pinned the ACP wraps but missed this sibling).
    #[test]
    fn steer_chat_timeout_stays_at_20s() {
        assert_eq!(STEER_CHAT_TIMEOUT, std::time::Duration::from_secs(20));
    }
}
