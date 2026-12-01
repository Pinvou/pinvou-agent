//! pinvou3-app 与 CodeWhale Engine 的桥接层。
//!
//! 职责：
//!  1. 通过 [`Pinvou3Bridge`] 把 `~/.pinvou3/settings.json` 翻译成
//!     [`EngineConfig`](deepseek_tui::core::engine::EngineConfig) / [`DtConfig`](deepseek_tui::config::Config)，然后 `spawn_engine`，存到 Tauri State
//!  2. 后台 task 持续读 `EngineHandle::rx_event`，转译成 Tauri 事件
//!     （`chat:delta` / `chat:reasoning_start` / `chat:reasoning_delta` /
//!     `chat:reasoning_done` / `chat:tool_start` / `chat:tool_end` / `chat:done`
//!     / `chat:plan_ready`）
//!  3. 暴露 `send_reserved_user_message()` 给 `commands::chat` 调用
//!
//! 所有配置决策（model / paths / locale / allow_shell ...）都在 bridge 里，
//! 这一层只做 "boot engine + 转发事件"。Engine 自管 session 状态，多轮对话
//! 在同一个 EngineHandle 内自然累积。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use anyhow::{Context, Result};
use deepseek_tui::AppMode;
use deepseek_tui::core::engine::{EngineHandle, spawn_engine};
use deepseek_tui::core::events::{Event, TurnOutcomeStatus};
use deepseek_tui::core::ops::Op;
use deepseek_tui::models::Message;
use deepseek_tui::tools::shell::{SharedShellManager, new_shared_shell_manager};
use deepseek_tui::tools::user_input::UserInputResponse;
use parking_lot::Mutex;
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::broadcast;

use crate::features::assistant::engine_pool::TURN_GATE_AWAIT_TIMEOUT;
use crate::features::assistant::engine_pool::turn_tool_restrict::TurnToolRestrict;
pub(crate) use crate::features::assistant::engine_support::EngineTurnSignal;
use crate::features::assistant::engine_support::{
    TurnCompletionTracker, apply_scheduled_turn_policy, maybe_notify_task_completed,
    persist_successful_tool_artifact, scheduled_tool_should_auto_approve,
};
use crate::features::assistant::expert_roster::{
    ExpertRosterSnapshot, cleanup_legacy_expert_projection,
};
use crate::features::assistant::platform::bridge::{Pinvou3Bridge, persisted_provider_route};
use crate::features::assistant::turn_shell_tasks::TurnShellTaskRegistry;
use crate::features::sessions::{
    ChatEngineState, ScheduledEngineState, ScheduledRunProfile, ScheduledTokenAccounting,
    SessionStore, transcript_revision,
};
use crate::features::sessions::{SerializableMode, SessionModeState};

/// Unattended turns must finish or report a blocker without waiting for a user.
const SCHEDULED_TURN_REMINDER: &str = "本轮为无人值守自动执行，只完成用户给定的任务，不改写、替换或扩展任务目标。\n\
有安全默认且在已有授权范围内时直接推进；不要发起等待用户回答或确认的操作。\n\
缺少关键条件或授权时，说明阻塞、已完成部分和未执行事项，然后结束本轮；不猜测缺失事实或声称已经完成。";

/// 单个 session 的 engine wrapper(handle + 该 session 绑定的 bridge)。
///
/// 多引擎并发模型下,`EnginePool` 为每个 session
/// 持有一个 `AppEngine`(经 `spawn_for_session` 创建);
/// L1 headless harness 经 [`spawn_headless`](Self::spawn_headless) 单独用一个。
/// Clone 廉价(EngineHandle 内部 Arc)。
#[derive(Clone)]
pub struct AppEngine {
    pub handle: EngineHandle,
    pub bridge: Pinvou3Bridge,
    /// 本 engine 绑定的 session id（多引擎并发下 per-session 一个 AppEngine）；
    /// 发送 op 构造按它取会话策略。headless harness 无 session 概念,置空。
    pub(crate) session_id: String,
    pub(crate) workspace: PathBuf,
    /// 启动本引擎时会话是否处于多智能体模式。开关切换会先回收旧引擎，
    /// 因而该值在一个引擎实例的生命周期内保持稳定。
    multi_agent_enabled: bool,
    pub(crate) turn_events: broadcast::Sender<EngineTurnSignal>,
    pub(crate) scheduled_unattended: Arc<AtomicBool>,
    pub(crate) scheduled_run_engine: bool,
    turn_lifecycle: Arc<TurnLifecycle>,
    turn_shell_tasks: Option<TurnShellTaskRegistry>,
    scheduled_disallowed_tools: Vec<String>,
    /// Reclaim retires queued transcript writers before aborting the forwarder.
    pub(crate) transcript_writer_active: Arc<AtomicBool>,
}

#[derive(Debug, Default)]
struct TurnLifecycleState {
    active: bool,
    submitted: bool,
    turn_id: Option<String>,
    terminal_emitted: bool,
    terminal_closing: bool,
    reclaimed: bool,
    admission_emitted: bool,
    next_reservation_id: u64,
    /// 单调递增的轮次身份（turn generation）。每次 turn 从 idle 变 active
    /// 时自增（[`reserve`](TurnLifecycle::reserve) / [`on_submitted`] /
    /// [`on_started_transition`] 的 newly_active 分支），用于把 cancel 请求
    /// 绑定到发起时刻的轮次：cancel 在取 `turn_lock` 前后比对 epoch，不匹配
    /// 说明目标轮已结束（新一轮已 reserve），当前请求必须 no-op，避免跨轮
    /// 误取消随后启动的新 turn。
    ///
    /// 不能复用 `next_reservation_id`：`on_submitted`（定时任务路径）与
    /// `on_started_transition`（stale TurnStarted）激活 turn 时都不碰它，
    /// 会让定时 turn 的 generation 恒为旧值。
    ///
    /// [`on_submitted`]: TurnLifecycle::on_submitted
    /// [`on_started_transition`]: TurnLifecycle::on_started_transition
    turn_epoch: u64,
    active_reservation_id: Option<u64>,
    transcript_rules: Vec<TranscriptSanitizationRule>,
    /// 用户在 turn 已提交但尚未收到 `TurnStarted` 时请求了取消。
    ///
    /// At every new-turn entry the CodeWhale engine unconditionally calls
    /// `install_turn_cancel_token()` (before `TurnStarted`), swapping the
    /// shared slot for a fresh token bound to the new turn's identity. A
    /// `cancel_current()` landing inside that window has its cancel signal
    /// dropped by the swap.
    ///
    /// 此标记由 [`arm_pending_cancel`] 在 cancel 路径设置（仅当 turn 尚未
    /// started），由事件转发器在收到 `TurnStarted` 后通过
    /// [`take_pending_cancel`] atomically takes it and replays the cancel
    /// turn-bound (`EngineHandle::cancel_turn(turn_id, …)`) with the stored
    /// mode — by then the engine has already installed this turn's bound
    /// token, so the replay
    /// fires exactly the named turn's own token, and the foundation drops it
    /// wholesale if the slot has already moved on to a newer turn (issue
    /// #254). The mode must be saved together with the flag: a replay that
    /// falls back to the mode-less `cancel()` (hard-coded StopDropInbox)
    /// would make a ⚡ (InterruptKeepInbox) interrupt in the
    /// submit→TurnStarted window wrongly clear un-injected queued steers.
    ///
    /// The arming-time [`turn_epoch`] is recorded for provenance: the arming
    /// site still validates it, so a queued-later concurrent cancel (C2)
    /// resuming onto a newer lifecycle can never arm its stale pending onto
    /// that new turn. It does not gate consumption — an unrelated
    /// autonomous lifecycle inside the target's submit→TurnStarted window
    /// legitimately advances the epoch before the target's own echo arrives
    /// — because the correlation token below is the consumption gate.
    ///
    /// The replay is additionally bound to the submission correlation token
    /// recorded at submit time (see [`Self::submission_id`]): the forwarder
    /// only consumes the replay when the arriving `TurnStarted` echoes the
    /// same token, so a runtime self-started follow-up whose `TurnStarted`
    /// overtakes the submitted turn's (the two events are indistinguishable
    /// by epoch alone) can neither consume nor be killed by the replay
    /// (issue #254 review round).
    ///
    /// [`arm_pending_cancel`]: TurnLifecycle::arm_pending_cancel_and_cancel
    /// [`take_pending_cancel`]: TurnLifecycle::take_pending_cancel
    /// [`turn_epoch`]: TurnLifecycleState::turn_epoch
    pending_cancel: Option<(u64, deepseek_tui::core::engine::CancelMode, Option<String>)>,
    /// The host-supplied submission correlation token stamped on the op
    /// submitted for the active turn (`Op::SendMessage` /
    /// `Op::EditLastTurn::submission_id`). Set at submit time, cleared on
    /// reserve; it stays `Some` for the whole active turn (starting does
    /// not clear it). The submit→`TurnStarted` window the pending replay
    /// guards is enforced by the `turn_id.is_none()` arm guard, not by
    /// this field's lifetime: arming stores the token and the forwarder
    /// matches the event echo against it.
    submission_id: Option<String>,
}

/// The durable, user-visible meaning of a submitted engine operation.
///
/// `EditLast` deliberately differs from append: the engine truncates the last
/// user message and every message after it before adding the replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TranscriptOperation {
    Append,
    EditLast,
}

impl TranscriptOperation {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Append => "append",
            Self::EditLast => "edit_last",
        }
    }
}

#[derive(Debug, Clone)]
struct TranscriptSanitizationRule {
    reservation_id: u64,
    submitted: bool,
    actual_user_content: String,
    display_message: Message,
    display_content: String,
    operation: TranscriptOperation,
    baseline_revision: Option<String>,
    admission_metadata: Option<TurnAdmissionMetadata>,
    superseded: Option<Box<TranscriptSanitizationRule>>,
}

#[derive(Debug, Clone)]
struct ReservedTranscript {
    operation: TranscriptOperation,
    display_message: Message,
    display_content: String,
    baseline_revision: Option<String>,
}

/// Extra fields carried only by semantic admissions such as accepting a plan.
/// Ordinary chat and edit admissions intentionally leave this absent so their
/// wire payload stays unchanged.
#[derive(Debug, Clone)]
pub(crate) struct TurnAdmissionMetadata {
    action: &'static str,
    plan_id: String,
    mode: SerializableMode,
    mode_state: SessionModeState,
}

impl TurnAdmissionMetadata {
    pub(crate) fn accept_plan(plan_id: String, mode_state: SessionModeState) -> Self {
        Self {
            action: "accept_plan",
            plan_id,
            // The flat `mode` is what remote/relay consumers read
            // (`user_payload` emits it as `payload["mode"]`); it must carry
            // the accepted session's actual mode, not the historical Yolo
            // sentinel. The frontend reads the truthful `mode_state` either
            // way, so the stale hard-code only lied to non-frontend readers.
            mode: mode_state.mode,
            mode_state,
        }
    }
}

#[derive(Debug, Clone)]
struct TurnAdmission {
    content: String,
    operation: TranscriptOperation,
    base_transcript_revision: Option<String>,
    metadata: Option<TurnAdmissionMetadata>,
}

impl TurnAdmission {
    fn user_payload(&self, session_id: &str) -> serde_json::Value {
        let mut payload = json!({
            "session_id": session_id,
            "content": self.content,
            "operation": self.operation.as_str(),
            "base_transcript_revision": self.base_transcript_revision,
        });
        if let Some(metadata) = self.metadata.as_ref() {
            payload["action"] = json!(metadata.action);
            payload["plan_id"] = json!(metadata.plan_id);
            payload["mode"] = json!(metadata.mode);
            payload["mode_state"] = json!(metadata.mode_state);
        }
        payload
    }
}

#[derive(Debug, Clone)]
struct TranscriptFallback {
    operation: TranscriptOperation,
    display_message: Message,
    baseline_revision: String,
}

/// RAII admission for one session turn.
///
/// Creating the reservation atomically marks the session busy. Dropping it
/// before the engine operation is accepted rolls that state back, including
/// any transcript sanitization rule prepared for the operation. Once
/// `mark_submitted` is called, the authoritative engine terminal event owns
/// lifecycle completion.
///
/// The reservation is bound to the session-scoped lifecycle, not to any one
/// engine: engine reclaim (idle reap, model-change rebuild) leaves an
/// unsubmitted reservation valid so its pending send can respawn a fresh
/// engine and submit to it.
pub(crate) struct TurnReservation {
    lifecycle: Arc<TurnLifecycle>,
    reservation_id: u64,
    generation: u64,
    base_transcript_revision: Option<String>,
    transcript: Option<ReservedTranscript>,
    admission_metadata: Option<TurnAdmissionMetadata>,
    submitted: bool,
}

impl TurnReservation {
    fn new(lifecycle: Arc<TurnLifecycle>, reservation_id: u64, generation: u64) -> Self {
        Self {
            lifecycle,
            reservation_id,
            generation,
            base_transcript_revision: None,
            transcript: None,
            admission_metadata: None,
            submitted: false,
        }
    }

    pub(crate) fn set_base_transcript_revision(&mut self, revision: String) {
        self.base_transcript_revision = Some(revision);
    }

    pub(crate) fn base_transcript_revision(&self) -> Option<&str> {
        self.base_transcript_revision.as_deref()
    }

    /// Stable identity of the reserved session turn. Unlike transcript indices,
    /// this survives persistence compaction and is unique for the session.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    pub(crate) fn set_transcript(
        &mut self,
        operation: TranscriptOperation,
        display_message: Message,
    ) -> Result<()> {
        if self.submitted {
            anyhow::bail!("turn reservation was already submitted");
        }
        if display_message.role != "user" {
            anyhow::bail!("display transcript message must have role=user");
        }
        let display_content = match display_message.content.first() {
            Some(deepseek_tui::models::ContentBlock::Text { text, .. }) => text.clone(),
            _ => anyhow::bail!("display transcript message must start with text content"),
        };
        self.transcript = Some(ReservedTranscript {
            operation,
            display_message,
            display_content,
            baseline_revision: None,
        });
        Ok(())
    }

    pub(crate) fn set_transcript_with_baseline(
        &mut self,
        operation: TranscriptOperation,
        display_message: Message,
        baseline_revision: String,
    ) -> Result<()> {
        self.set_transcript(operation, display_message)?;
        if let Some(transcript) = self.transcript.as_mut() {
            transcript.baseline_revision = Some(baseline_revision);
        }
        Ok(())
    }

    pub(crate) fn set_admission_metadata(&mut self, metadata: TurnAdmissionMetadata) -> Result<()> {
        if self.submitted {
            anyhow::bail!("turn reservation was already submitted");
        }
        self.admission_metadata = Some(metadata);
        Ok(())
    }

    fn belongs_to(&self, lifecycle: &Arc<TurnLifecycle>) -> bool {
        Arc::ptr_eq(&self.lifecycle, lifecycle)
    }

    pub(crate) fn ensure_active(&self) -> Result<()> {
        self.lifecycle
            .ensure_reservation_active(self.reservation_id)
    }

    fn prepare_actual_user_content(&self, actual_user_content: String) -> Result<()> {
        let Some(transcript) = self.transcript.as_ref() else {
            return Ok(());
        };
        self.lifecycle.install_transcript_rule(
            self.reservation_id,
            actual_user_content,
            transcript.display_message.clone(),
            transcript.display_content.clone(),
            transcript.operation,
            transcript.baseline_revision.clone(),
            self.admission_metadata.clone(),
        )
    }

    fn mark_submitted(mut self, submission_id: Option<String>) {
        self.lifecycle
            .mark_reservation_submitted(self.reservation_id, submission_id);
        self.submitted = true;
    }
}

impl Drop for TurnReservation {
    fn drop(&mut self) {
        if !self.submitted {
            self.lifecycle.on_reservation_failed(self.reservation_id);
        }
    }
}

/// The submission correlation token carried by a host-submitted turn op
/// (`None` for op kinds that start no correlated turn). Recorded into the
/// lifecycle at submit time so the armed pending replay can be matched
/// against the `TurnStarted` echo (issue #254).
fn op_submission_id(op: &Op) -> Option<String> {
    match op {
        Op::SendMessage { submission_id, .. } | Op::EditLastTurn { submission_id, .. } => {
            submission_id.clone()
        }
        _ => None,
    }
}

/// Same-source turn identity captured under the lifecycle state lock and
/// handed to the cancel closure by
/// [`TurnLifecycle::arm_pending_cancel_and_cancel`]. The closure runs inside
/// that same critical section, so the snapshot cannot interleave with a turn
/// switch (epoch from one turn, turn id from another) and cannot go stale
/// between snapshot and dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnIdentity {
    pub(crate) epoch: u64,
    /// Turn id observed by the forwarder via `TurnStarted`. `None` covers
    /// both the submit→TurnStarted window and the terminal-closing window
    /// (where the claim already took the id into the terminal payload).
    pub(crate) turn_id: Option<String>,
    /// Terminal-closing window (`terminal_closing`): the target turn already
    /// ended. Same shape as reserved-but-unstarted `(epoch, None)` but the
    /// opposite meaning — neither may fire a token (issue #254), and the
    /// discriminator keeps the two documented apart in the dispatch.
    pub(crate) closing: bool,
}

/// What the cancel closure may do to the engine for a given identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TurnBoundCancelAction {
    /// The engine slot names the target turn: cancel exactly that turn via
    /// the foundation's turn-bound `cancel_turn`. If the slot has already
    /// moved on, the foundation skips wholesale — the target turn is over and
    /// the newer turn is not this stop's object.
    BoundTurn(String),
    /// Reserved but not yet observed as started (submit→TurnStarted window).
    /// The slot can hold anything: the previous turn's dead token, this
    /// turn's freshly installed token, or — when a delayed forwarder has not
    /// yet observed this turn's lifecycle — a runtime self-started follow-up
    /// turn's live token (issue #254). The app cannot tell those apart, so
    /// no token may fire here: the stop publishes its disposition only, and
    /// the genuinely pending target is cancelled by the forwarder's
    /// turn-bound `pending_cancel` replay once its `TurnStarted` is observed
    /// (the replay is armed in the same critical section that produced this
    /// verdict, and the foundation's identity check drops the replay if the
    /// slot has since moved on).
    Unbound,
    /// Terminal closing (or the defensive no-identity case): the target turn
    /// already ended, so there is nothing legitimate to cancel while the slot
    /// may hold a self-started follow-up's live token — publish the stop
    /// disposition (drop parked steers, latch the cancel reason) and never
    /// fire (issue #254).
    DispositionOnly,
}

/// Map a same-source identity snapshot to the cancel closure's verdict.
/// Pure function so every interleaving can be exhaustively unit-tested; the
/// actual firing goes through [`TurnBoundCancelOps`].
pub(crate) fn turn_bound_cancel_action(identity: Option<&TurnIdentity>) -> TurnBoundCancelAction {
    match identity {
        Some(TurnIdentity {
            turn_id: Some(turn_id),
            closing: false,
            ..
        }) => TurnBoundCancelAction::BoundTurn(turn_id.clone()),
        // Reserved but unstarted: never fire blind — the replay carries the
        // cancel (see the Unbound docs).
        Some(TurnIdentity { closing: false, .. }) => TurnBoundCancelAction::Unbound,
        // Terminal closing / no identity: disposition only, never fire.
        Some(TurnIdentity { closing: true, .. }) | None => TurnBoundCancelAction::DispositionOnly,
    }
}

/// Engine-facing operations the turn-bound stop dispatch needs. `AppEngine`
/// implements it with the foundation's turn-bound entries; the wiring tests
/// implement it against a fake of the foundation slot contract so the shared
/// dispatch itself is exercised (issue #254 review round).
pub(crate) trait TurnBoundCancelOps {
    /// Cancel exactly `turn_id` while it still holds the engine slot
    /// (foundation `cancel_turn`). `false` = the slot moved on: the
    /// foundation cancelled nothing and published no disposition — the target
    /// turn is already gone, which is the arbitration working as designed.
    fn cancel_bound_turn(
        &self,
        turn_id: &str,
        mode: deepseek_tui::core::engine::CancelMode,
    ) -> bool;

    /// Publish the stop disposition (drop parked steers, latch the cancel
    /// reason) without firing any token (foundation
    /// `publish_stop_disposition`).
    fn publish_stop_disposition_only(&self, mode: deepseek_tui::core::engine::CancelMode);
}

impl TurnBoundCancelOps for AppEngine {
    fn cancel_bound_turn(
        &self,
        turn_id: &str,
        mode: deepseek_tui::core::engine::CancelMode,
    ) -> bool {
        self.cancel_turn_with_mode(turn_id, mode)
    }

    fn publish_stop_disposition_only(&self, mode: deepseek_tui::core::engine::CancelMode) {
        self.publish_stop_disposition(mode)
    }
}

/// Dispatch a stop onto the engine according to the identity snapshot.
/// Shared verbatim by `EnginePool::cancel`'s production closure and the
/// wiring tests so the two cannot drift (issue #254 review round).
///
/// The no-fire invariant: whenever the identity cannot prove the slot still
/// belongs to the intended target — unobserved submit→TurnStarted window,
/// terminal closing, or no identity at all — only the disposition is
/// published. A delayed forwarder means the slot may already hold a runtime
/// self-started follow-up turn's live token, and firing it would resurrect
/// exactly the #254 wrong-turn cancellation this dispatch exists to close.
pub(crate) fn dispatch_turn_bound_cancel<E: TurnBoundCancelOps + ?Sized>(
    engine: &E,
    identity: Option<&TurnIdentity>,
    mode: deepseek_tui::core::engine::CancelMode,
) {
    match turn_bound_cancel_action(identity) {
        TurnBoundCancelAction::BoundTurn(turn_id) => {
            engine.cancel_bound_turn(&turn_id, mode);
        }
        // Unbound and terminal closing converge on purpose: neither identity
        // proves what the slot holds, so neither may fire a token.
        TurnBoundCancelAction::Unbound | TurnBoundCancelAction::DispositionOnly => {
            engine.publish_stop_disposition_only(mode);
        }
    }
}

/// A remote deadline is not the user's session-wide Stop action. Never latch
/// a disposition on an unobserved/replaced slot, or cancel unrelated children.
/// The foundation settles the exact cancelled turn's owned child mailbox.
pub(crate) fn dispatch_remote_turn_cancel<E: TurnBoundCancelOps + ?Sized>(
    engine: &E,
    identity: Option<&TurnIdentity>,
    mode: deepseek_tui::core::engine::CancelMode,
) {
    if let TurnBoundCancelAction::BoundTurn(turn_id) = turn_bound_cancel_action(identity) {
        engine.cancel_bound_turn(&turn_id, mode);
    }
}

/// Session-scoped turn state shared by the command path and the event
/// forwarder. Every terminal path competes here, so the frontend receives
/// exactly one `chat:done` for a submitted turn.
#[derive(Debug, Default)]
pub(crate) struct TurnLifecycle {
    state: Mutex<TurnLifecycleState>,
    emission: Mutex<()>,
    /// 最近一次 turn 终态收口时刻（UNIX ms）：所有终态路径（forwarder 的
    /// TurnComplete、cancel 的未提交认领、回收收口）都经
    /// [`finish_terminal_emission`](Self::finish_terminal_emission) 重开闸门，
    /// 在此统一刷新。EnginePool 空闲回收把它与 turn 提交时钟取较新者判定空闲
    /// ——超过空闲阈值的长 turn 刚结束时不能立刻被判为可回收。
    last_terminal_epoch_ms: AtomicU64,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct EmittedTerminal {
    turn_id: Option<String>,
}

#[derive(Debug)]
struct TerminalTransition {
    terminal: EmittedTerminal,
    admission: Option<TurnAdmission>,
    fallback: Option<TranscriptFallback>,
}

#[derive(Debug)]
struct StartedTransition {
    admission: Option<TurnAdmission>,
    /// 本次 Started 是否把轮次从空闲翻成活跃（去重：一轮内的重复 Started
    /// 不再重复宣告）。
    newly_active: bool,
}

pub(crate) fn emit_chat_terminal(
    app: &AppHandle,
    session_id: &str,
    generation: u64,
    status: TurnOutcomeStatus,
    error: Option<String>,
    shell_cleanup_failed: bool,
    operation_rejected: bool,
) {
    // turn 终态兜底清空挂起的输入请求（取消/中断时可能没有对应 tool_end）。
    crate::features::assistant::pending_user_input::clear_session(session_id);
    // Approval cards are the same: in an interrupted turn the engine-side approvals were dropped with the turn,
    // so the pending registry is swept as a fallback and leftover cards must not survive across turns.
    // **The detached-worker approval exception**: its approval id is the key to a subagent oneshot (detached
    // workers deliberately outlive the parent turn and may be sitting in `WaitingForUser` right now), so a silent
    // drop = permanently stranding the worker — deny each of them deterministically (see the split variant docs).
    // Grants/denials are session-level memory that **survives across turns** ("allow for this session" semantics;
    // the TUI also clears only on session/workspace switch) — they are removed at session deletion via clear_session in the lib.rs session-cleanup handler.
    let child_approval_ids =
        crate::features::assistant::pending_approvals::clear_pending_returning_child_ids(
            session_id,
        );
    if !child_approval_ids.is_empty() {
        deny_child_approvals_after_terminal(app, session_id, child_approval_ids);
    }
    let payload = json!({
        "session_id": session_id,
        // Turn identity: terminal events must carry the generation so the
        // frontend's waitForChatDone matches exactly "the turn that was
        // cancelled", preventing late/mismatched chat:done events from
        // unlocking the wait early.
        "generation": generation,
        "status": format!("{status:?}"),
        "error": error,
        "shell_cleanup_failed": shell_cleanup_failed,
        "operation_rejected": operation_rejected,
    });
    crate::features::sessions::diagnostics::record_backend(
        "chat_done_emitting",
        json!({
            "session_id": session_id,
            "terminal_status": format!("{status:?}"),
            "terminal_error_present": error.is_some(),
            "shell_cleanup_failed": shell_cleanup_failed,
            "operation_rejected": operation_rejected,
        }),
    );
    let _ = app.emit("chat:done", payload.clone());
    crate::features::remote_control::forward_app_event(app, "chat:done", payload);
}

/// Canonical opening of an engine pinned-context drift delta (`<context_update>`
/// user-role message). Must stay byte-identical to the base writer
/// (`CodeWhale/crates/tui/src/prefix_cache.rs`, the `out = String::from(...)`
/// inside the context_update composition) and to the frontend matcher
/// (`pinvou3-app/src/shared/bridge-messages.js` `isContextUpdateRuntimeMessage`
/// prefix array). All three spell the literal independently because the base
/// composes it inline; `context_update_message_text` pins this copy with a
/// unit test and the frontend matcher is pinned in the bridge harness tests.
const CONTEXT_UPDATE_MESSAGE_PREFIX: &str = "<context_update>\nSession context changed since it was pinned; the pinned system prompt is unchanged. Delta (+ added, - removed):\n";

/// Mirror of the frontend matcher: a user-role message whose joined Text
/// blocks (same join the replay rawText rebuild uses) carry the canonical
/// `<context_update>` shape. The engine appends exactly one such message per
/// pinned-context drift delta; every other runtime user-role message carries
/// non-authoritative provenance and does not match.
fn context_update_message_text(message: &Message) -> bool {
    if message.role != deepseek_tui::models::Role::User {
        return false;
    }
    // 预筛（r7 perf minor，r9 收紧为双边缘必要条件）：规范化后的全文必以
    // 前缀首字符 '<' 开头、以收尾 '>' 结束（`trim` 只剥空白），两个必要
    // 条件沿各块的边缘字符即可判定——绝大多数用户消息在此零分配拒绝，
    // 免掉每个 persist 对整份转写的全文拷贝（r9 finding：原实现无条件
    // join 所有 Text 块后才 contains 预筛，10 MB 粘贴 × 每 turn 数十次
    // persist 的 memcpy 白付）。只有两侧都通过的消息才拼接全文做精确
    // 匹配，拼接语义（含跨块分裂的标记）保持不变。
    let text_blocks: Vec<&str> = message
        .content
        .iter()
        .filter_map(|block| match block {
            deepseek_tui::models::ContentBlock::Text {
                text: block_text, ..
            } => Some(block_text.as_str()),
            _ => None,
        })
        .collect();
    let first_non_ws = text_blocks
        .iter()
        .find_map(|text| text.chars().find(|ch| !ch.is_whitespace()));
    if first_non_ws != Some('<') {
        return false;
    }
    let last_non_ws = text_blocks
        .iter()
        .rev()
        .find_map(|text| text.chars().rev().find(|ch| !ch.is_whitespace()));
    if last_non_ws != Some('>') {
        return false;
    }
    let mut text = String::new();
    for block_text in &text_blocks {
        text.push_str(block_text);
    }
    if !text.contains("<context_update>") {
        return false;
    }
    let normalized = text.trim().replace("\r\n", "\n");
    normalized.starts_with(CONTEXT_UPDATE_MESSAGE_PREFIX)
        && normalized.ends_with("\n</context_update>")
}

/// Count of era-boundary `<context_update>` drift deltas currently in the
/// transcript. The frontend counts these on the replay path; the live
/// admission-shaped channel does not announce them in practice (a drift
/// delta produces no `chat:user_message`), so the committed-transcript
/// event carries the authoritative cumulative total and the entry-table
/// counter resyncs against it after every commit — the committed count is
/// authoritative regardless of what the live channel did (r8 wording: the
/// frontend keeps a defensive admission-shaped increment for the shape, so
/// "never" overstated one side of the contract).
pub(crate) fn count_context_updates(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|m| context_update_message_text(m))
        .count()
}

fn transcript_committed_payload(
    session_id: &str,
    revision: &str,
    context_updates_total: usize,
) -> serde_json::Value {
    json!({
        "session_id": session_id,
        "transcript_revision": revision,
        "context_updates_total": context_updates_total,
    })
}

/// Deterministic denial of detached-worker approvals at the parent turn's terminal state (id source: see
/// `clear_pending_returning_child_ids`). Engine live → the deny routes through the base
/// `route_child_approval_decision` to the subagent oneshot; the worker receives the denial and
/// finishes up on its own. Engine already reaped (handle_for has no live entry) → the oneshot settles as
/// `Unavailable` when the receiver drops, likewise without stranding. Detached task: the terminal emission must not be blocked by engine I/O
/// (chat:done must land first, then the frontend gate reopens).
fn deny_child_approvals_after_terminal(
    app: &AppHandle,
    session_id: &str,
    child_approval_ids: Vec<String>,
) {
    let denied_count = child_approval_ids.len();
    let app = app.clone();
    let session_id = session_id.to_string();
    tokio::spawn(async move {
        let pool = app.state::<crate::features::assistant::engine_pool::EnginePool>();
        let Some(engine) = pool.handle_for(&session_id).await else {
            eprintln!(
                "[pinvou3-app] turn terminal: {denied_count} detached-worker approval(s) left \
                 pending while the engine is already reclaimed; their workers resolve to \
                 Unavailable via the dropped oneshot receivers"
            );
            return;
        };
        for approval_id in child_approval_ids {
            if let Err(error) = engine.handle.deny_tool_call(approval_id).await {
                eprintln!(
                    "[pinvou3-app] detached-worker approval deny after terminal failed: {error:#}"
                );
            }
        }
    });
}

pub(crate) fn emit_transcript_committed(
    app: &AppHandle,
    session_id: &str,
    revision: String,
    persistence_origin: &str,
    message_count: usize,
    context_updates_total: usize,
) {
    crate::features::sessions::diagnostics::record_backend(
        "transcript_committed_emitting",
        json!({
            "session_id": session_id,
            "transcript_revision": revision,
            "persistence_origin": if persistence_origin.is_empty() { "unknown" } else { persistence_origin },
            "message_count": message_count,
            "context_updates_total": context_updates_total,
        }),
    );
    let payload = transcript_committed_payload(session_id, &revision, context_updates_total);
    let _ = app.emit("chat:transcript_committed", payload.clone());
    crate::features::remote_control::forward_app_event(app, "chat:transcript_committed", payload);
    // 提交发布即替换内容落盘:清除该会话已 admitted 条目的「待替换锚点」
    // 标志(2026-11-26 review 指控 2)。清除只影响 behavior 已绑定的条目——
    // 绑定即引擎 TurnStarted 已到、gate 由本轮持有,此窗口内的提交必然包含
    // 替换内容;刚登记未绑定的新条目不受上一轮收尾保存的影响。
    crate::features::assistant::timing::clear_admitted_anchor_pending_replacement(session_id);
}

fn emit_turn_started(app: &AppHandle, session_id: &str) {
    let started_payload = json!({ "session_id": session_id });
    let _ = app.emit("chat:turn_started", started_payload.clone());
    crate::features::remote_control::forward_app_event(app, "chat:turn_started", started_payload);
    #[cfg(feature = "benchmark-hooks")]
    if crate::features::assistant::timing::eval_observation_enabled(session_id) {
        crate::features::assistant::timing::record_milestone(session_id, "turn_started");
    }
}

fn emit_turn_admission(app: &AppHandle, session_id: &str, admission: TurnAdmission) {
    let user_payload = admission.user_payload(session_id);
    let _ = app.emit("chat:user_message", user_payload.clone());
    crate::features::remote_control::forward_app_event(app, "chat:user_message", user_payload);
    emit_turn_started(app, session_id);
}

impl TurnLifecycle {
    /// 该 session 当前是否有进行中的 turn（reserve 占用或终态收口未完成）。
    pub(crate) fn is_active(&self) -> bool {
        let state = self.state.lock();
        state.active || state.terminal_closing
    }

    /// 当前活动轮的 turn generation（epoch），供 cancel 请求绑定发起时刻的
    /// 轮次身份。与 [`is_active`](Self::is_active) 同口径：turn 活动期间
    /// （`active` 或终态发送临界区 `terminal_closing`）返回 `Some(epoch)`，
    /// 空闲返回 `None`。cancel 在取 `turn_lock` 前后各读一次，不匹配则 no-op。
    pub(crate) fn current_turn_generation(&self) -> Option<u64> {
        let state = self.state.lock();
        if state.active || state.terminal_closing {
            Some(state.turn_epoch)
        } else {
            None
        }
    }

    /// 当前轮的引擎 turn id(TurnStarted 到达时的 behavior 身份)快照,认领前
    /// 调用:reclaim 终态按同一 id 精确收口 timing 注册条目,避免并发登记窗口
    /// 里队尾属于更晚登记的轮次(2026-11-26 review 指控 3)。认领路径会把
    /// `state.turn_id` 置空,所以必须在 `claim_reclaimed_with_admission` 之前
    /// 捕获。TurnStarted 未到的轮次返回 None,收口回退队尾。
    pub(crate) fn active_engine_turn_id(&self) -> Option<String> {
        let state = self.state.lock();
        state.turn_id.clone()
    }

    pub(crate) fn current_runtime_turn_generation(&self) -> Option<u64> {
        let state = self.state.lock();
        if state.active && !state.terminal_closing {
            Some(state.turn_epoch)
        } else {
            None
        }
    }

    /// Match and publish a bounded turn-local observation atomically. The
    /// callback may take the timing-map lock but cannot re-enter this lifecycle.
    pub(crate) fn with_current_turn_generation(
        &self,
        generation: u64,
        callback: &mut dyn FnMut(),
    ) -> bool {
        let state = self.state.lock();
        if generation == 0
            || !(state.active || state.terminal_closing)
            || state.turn_epoch != generation
        {
            return false;
        }
        callback();
        true
    }

    /// Run a synchronous side effect only for this still-active generation.
    /// The callback must not re-enter this lifecycle or await. Holding the
    /// state lock prevents a forwarder-created successor between validation
    /// and capturing the old turn's shell scope.
    pub(crate) fn with_active_generation<T>(
        &self,
        generation: u64,
        action: impl FnOnce() -> T,
    ) -> Option<T> {
        let state = self.state.lock();
        if state.turn_epoch != generation || (!state.active && !state.terminal_closing) {
            return None;
        }
        Some(action())
    }

    /// 当前活动轮是否已提交（`SendMessage` 已入队 / `TurnStarted` 已抵达）。
    /// 供 cancel 阶段二在 generation mismatch（新轮已 reserve）时判断新轮是否
    /// 已经真正开始：仅 reserve 未 send 时，engine 里仍是旧轮遗留的子代理，
    /// 补发级联取消（CancelSubAgents）不会误杀新轮刚启动的子代理（reviewer 点 9）。
    pub(crate) fn is_current_turn_submitted(&self) -> bool {
        let state = self.state.lock();
        state.active && state.submitted
    }

    /// Whether the reserve gate for the "target turn" has reopened (terminal
    /// closed, slot released). Used by `cancel` to assemble
    /// `CancelOutcome.terminal` (M-6).
    ///
    /// Criteria:
    /// - Currently idle (`!active && !terminal_closing`) ⇒ gate open. In the
    ///   authoritative terminal path, reopening (`finish_terminal_emission`)
    ///   and emitting `chat:done` complete inside the same synchronous block
    ///   (finish before emit, no await in between), so observing an open gate
    ///   ⇒ `chat:done` was already emitted; the sole exception is the silent
    ///   reclaim of `invalidate_unsubmitted_reservation` (that turn has no
    ///   terminal event to wait for anyway). In both cases the frontend need
    ///   not wait for an event.
    /// - Gate still held but `turn_epoch != target` ⇒ a new turn has been
    ///   reserved. A `reserve` can only succeed after the old turn's
    ///   `finish_terminal_emission` reopened the gate, so the target turn's
    ///   terminal has likewise finished closing. Treating this as open is
    ///   mandatory: otherwise the frontend waits for an already
    ///   emitted-and-certainly-missed `chat:done` until timeout, then hits
    ///   the new turn's reserve.
    /// - Gate still held and `turn_epoch == target` ⇒ the target turn is
    ///   still running, or its terminal is closing (the critical section
    ///   between claim and finish); the gate is not open, return false.
    ///
    /// `terminal_emitted` cannot replace this criterion: between the claim
    /// setting `terminal_emitted` and `finish_terminal_emission` reopening
    /// the gate, the forwarder has several `spawn_blocking` persistence
    /// awaits; inside that window the gate is still closed, and a cancel
    /// reporting terminal=true from it would let the frontend skip the wait
    /// and hit `session_turn_in_progress` on a direct reserve.
    pub(crate) fn is_reserve_gate_open_for(&self, target: Option<u64>) -> bool {
        let state = self.state.lock();
        if !state.active && !state.terminal_closing {
            return true;
        }
        target.is_some_and(|epoch| state.turn_epoch != epoch)
    }

    pub(crate) fn reserve(self: &Arc<Self>) -> Result<TurnReservation> {
        let (reservation_id, generation) = {
            let mut state = self.state.lock();
            if state.active || state.terminal_closing {
                anyhow::bail!("session_turn_in_progress");
            }
            state.next_reservation_id = state.next_reservation_id.wrapping_add(1).max(1);
            let reservation_id = state.next_reservation_id;
            state.turn_epoch = state.turn_epoch.wrapping_add(1).max(1);
            state.active = true;
            state.submitted = false;
            state.turn_id = None;
            state.terminal_emitted = false;
            state.terminal_closing = false;
            state.reclaimed = false;
            state.admission_emitted = false;
            state.active_reservation_id = Some(reservation_id);
            state.pending_cancel = None;
            state.submission_id = None;
            (reservation_id, state.turn_epoch)
        };
        crate::features::connectors::visibility::turn_submitted();
        Ok(TurnReservation::new(
            self.clone(),
            reservation_id,
            generation,
        ))
    }

    fn install_transcript_rule(
        &self,
        reservation_id: u64,
        actual_user_content: String,
        display_message: Message,
        display_content: String,
        operation: TranscriptOperation,
        baseline_revision: Option<String>,
        admission_metadata: Option<TurnAdmissionMetadata>,
    ) -> Result<()> {
        let mut state = self.state.lock();
        if !state.active || state.active_reservation_id != Some(reservation_id) {
            anyhow::bail!("turn reservation invalidated or no longer active");
        }
        state
            .transcript_rules
            .retain(|rule| rule.reservation_id != reservation_id);
        let superseded = if operation == TranscriptOperation::EditLast {
            state.transcript_rules.pop().map(Box::new)
        } else {
            None
        };
        state.transcript_rules.push(TranscriptSanitizationRule {
            reservation_id,
            submitted: false,
            actual_user_content,
            display_message,
            display_content,
            operation,
            baseline_revision,
            admission_metadata,
            superseded,
        });
        Ok(())
    }

    /// Prune transcript rules that can no longer match an engine snapshot,
    /// keeping only the current in-flight reservation's rule (a defensive
    /// backstop; well-formed call sites never see concurrent in-flight
    /// turns). Two call sites: after a successful `SyncSession` rebuild —
    /// the hydrated history is the forwarder-sanitized one, the raw prompts
    /// in the persisted transcript were replaced by display messages, and
    /// stale rules can no longer match the new engine's snapshot; and after
    /// engine reclaim — the engine transcript is destroyed with it, removing
    /// the only live carrier of the raw prompts. Each rule holds both the
    /// full raw prompt and the display copy, so residency only accumulates
    /// linearly with turns (long sessions can reach tens of MB).
    pub(crate) fn prune_stale_transcript_rules(&self) {
        let mut state = self.state.lock();
        let keep = state.active_reservation_id;
        state
            .transcript_rules
            .retain(|rule| Some(rule.reservation_id) == keep);
    }

    fn ensure_reservation_active(&self, reservation_id: u64) -> Result<()> {
        let state = self.state.lock();
        if state.active
            && !state.reclaimed
            && !state.terminal_emitted
            && state.active_reservation_id == Some(reservation_id)
        {
            Ok(())
        } else {
            anyhow::bail!("turn reservation invalidated or no longer active")
        }
    }

    fn mark_reservation_submitted(&self, reservation_id: u64, submission_id: Option<String>) {
        let mut state = self.state.lock();
        if let Some(rule) = state
            .transcript_rules
            .iter_mut()
            .find(|rule| rule.reservation_id == reservation_id)
        {
            rule.submitted = true;
        }
        if state.active && state.active_reservation_id == Some(reservation_id) {
            state.submitted = true;
            state.submission_id = submission_id;
        }
    }

    fn on_reservation_failed(&self, reservation_id: u64) {
        let mut state = self.state.lock();
        if let Some(index) = state
            .transcript_rules
            .iter()
            .position(|rule| rule.reservation_id == reservation_id)
        {
            // A real TurnStarted can race ahead of EngineHandle::send returning.
            // In that case the forwarder, not the command future, has already
            // transferred ownership to the engine. Preserve the durable rule.
            if state.transcript_rules[index].submitted {
                return;
            }
            let failed = state.transcript_rules.remove(index);
            if let Some(superseded) = failed.superseded {
                state.transcript_rules.insert(index, *superseded);
            }
        }
        if state.active_reservation_id != Some(reservation_id)
            || state.submitted
            || state.turn_id.is_some()
            || state.terminal_emitted
        {
            return;
        }
        state.active = false;
        state.submitted = false;
        state.active_reservation_id = None;
        drop(state);
        crate::features::connectors::visibility::turn_finished();
    }

    /// Replace every engine-only user prompt registered during this engine's
    /// lifetime with its UI display message. Rules intentionally survive turn
    /// completion because later `SessionUpdated` snapshots still contain the
    /// raw prompts from all earlier turns until the engine is rebuilt.
    ///
    /// After the rules run, mid-turn steer injections are the only remaining
    /// external-user messages still carrying the engine-baked trailing
    /// `<turn_meta>` block (`inject_steer` adds it for the model wire; there
    /// is no admission rule because a steer never goes through the chat
    /// command path). Strip that block so the persisted transcript holds the
    /// same display copy as admissions: model-facing metadata never reaches
    /// disk, and a rebuilt engine no longer replays stale date/workspace
    /// envelopes inside historical steer text. Runtime-owned user turns
    /// (sub-agent handoff, shell completion, memory recall) keep their block:
    /// it carries the `Input provenance` line the display layer needs to
    /// recognize them as internal.
    fn sanitize_messages(&self, mut messages: Vec<Message>) -> (Vec<Message>, bool) {
        let state = self.state.lock();
        let active_reservation_id = state.active_reservation_id;
        let mut active_rule_matched = false;
        for rule in state.transcript_rules.iter().rev() {
            let Some(index) = messages.iter().rposition(|message| {
                message.role == "user"
                    && matches!(
                        message.content.first(),
                        Some(deepseek_tui::models::ContentBlock::Text { text, .. })
                            if text == &rule.actual_user_content
                    )
            }) else {
                continue;
            };
            messages[index] = rule.display_message.clone();
            if active_reservation_id == Some(rule.reservation_id) {
                active_rule_matched = true;
            }
        }
        drop(state);
        for message in messages.iter_mut() {
            Self::strip_external_turn_meta_tail(message);
        }
        (messages, active_rule_matched)
    }

    /// Strip a trailing engine-baked `<turn_meta>` block from an external-user
    /// message, turning it into the same display copy admissions persist as.
    /// Only the trailing envelope is removed; a leading block (legacy shape)
    /// stays, and envelopes carrying an `Input provenance` line mark
    /// runtime-owned turns and must survive for internal-message detection.
    fn strip_external_turn_meta_tail(message: &mut Message) {
        if message.role != "user" || message.content.len() < 2 {
            return;
        }
        let is_display_copy_tail = match message.content.last() {
            Some(deepseek_tui::models::ContentBlock::Text { text, .. }) => {
                let trimmed = text.trim();
                trimmed.starts_with("<turn_meta>")
                    && trimmed.ends_with("</turn_meta>")
                    && !trimmed.contains("Input provenance:")
            }
            _ => false,
        };
        if is_display_copy_tail {
            message.content.pop();
        }
    }

    fn active_transcript_fallback(&self) -> Option<TranscriptFallback> {
        let state = self.state.lock();
        Self::active_transcript_fallback_locked(&state)
    }

    fn active_transcript_fallback_locked(state: &TurnLifecycleState) -> Option<TranscriptFallback> {
        let active = state.active_reservation_id?;
        let rule = state
            .transcript_rules
            .iter()
            .find(|rule| rule.reservation_id == active)?;
        Some(TranscriptFallback {
            operation: rule.operation,
            display_message: rule.display_message.clone(),
            baseline_revision: rule.baseline_revision.clone()?,
        })
    }

    fn take_admission_locked(state: &mut TurnLifecycleState) -> Option<TurnAdmission> {
        if state.admission_emitted {
            return None;
        }
        let active_reservation_id = state.active_reservation_id?;
        let rule = state
            .transcript_rules
            .iter()
            .find(|rule| rule.reservation_id == active_reservation_id)?;
        let admission = TurnAdmission {
            content: rule.display_content.clone(),
            operation: rule.operation,
            base_transcript_revision: rule.baseline_revision.clone(),
            metadata: rule.admission_metadata.clone(),
        };
        state.admission_emitted = true;
        Some(admission)
    }

    fn remove_unsubmitted_rule_locked(state: &mut TurnLifecycleState, reservation_id: u64) {
        let Some(index) = state
            .transcript_rules
            .iter()
            .position(|rule| rule.reservation_id == reservation_id && !rule.submitted)
        else {
            return;
        };
        let invalidated = state.transcript_rules.remove(index);
        if let Some(superseded) = invalidated.superseded {
            state.transcript_rules.insert(index, *superseded);
        }
    }

    pub(crate) fn on_submitted(&self, submission_id: Option<String>) -> bool {
        let mut state = self.state.lock();
        if !state.active && !state.terminal_closing {
            state.turn_epoch = state.turn_epoch.wrapping_add(1).max(1);
            state.active = true;
            state.submitted = true;
            state.turn_id = None;
            state.terminal_emitted = false;
            state.reclaimed = false;
            state.admission_emitted = false;
            state.active_reservation_id = None;
            state.submission_id = submission_id;
            // pending_cancel is intentionally left untouched: consumption is
            // echo-gated, so a stale arm can never fire onto this new turn;
            // reserve() (or the next arm) clears it.
            crate::features::connectors::visibility::turn_submitted();
            true
        } else {
            false
        }
    }

    fn on_submission_failed(&self, activated: bool) {
        if !activated {
            return;
        }
        let mut state = self.state.lock();
        if state.turn_id.is_none() && !state.terminal_emitted {
            state.active = false;
            state.submitted = false;
            state.active_reservation_id = None;
            drop(state);
            crate::features::connectors::visibility::turn_finished();
        }
    }

    fn on_started_transition(&self, turn_id: String) -> Option<StartedTransition> {
        let mut state = self.state.lock();
        if state.reclaimed || state.terminal_closing {
            return None;
        }
        let newly_active = !state.active;
        if newly_active {
            state.admission_emitted = false;
            // forwarder 收到 stale/repeat TurnStarted 时可能从 idle 激活 turn
            // （reserve/on_submitted 之外的第三个 active 入口）。同样推进 epoch
            // 保证 cancel generation 严格单调，覆盖该边缘路径。
            state.turn_epoch = state.turn_epoch.wrapping_add(1).max(1);
        }
        state.active = true;
        state.submitted = true;
        state.turn_id = Some(turn_id);
        state.terminal_emitted = false;
        if let Some(reservation_id) = state.active_reservation_id {
            if let Some(rule) = state
                .transcript_rules
                .iter_mut()
                .find(|rule| rule.reservation_id == reservation_id)
            {
                rule.submitted = true;
            }
        }
        let transition = StartedTransition {
            admission: Self::take_admission_locked(&mut state),
            newly_active,
        };
        drop(state);
        if newly_active {
            crate::features::connectors::visibility::turn_submitted();
        }
        Some(transition)
    }

    #[cfg(test)]
    pub(crate) fn on_started(&self, turn_id: String) {
        let _ = self.on_started_transition(turn_id);
    }

    fn emit_started_admission(&self, app: &AppHandle, session_id: &str, turn_id: String) -> bool {
        let _emission = self.emission.lock();
        let Some(transition) = self.on_started_transition(turn_id) else {
            return false;
        };
        if let Some(admission) = transition.admission {
            emit_turn_admission(app, session_id, admission);
        } else if transition.newly_active {
            // 底座自启的续跑轮（如子智能体完成后的父模型汇总轮）没有外部
            // admission：不发 user_message，但 turn_started 必须照发——否则
            // 界面显示空闲、停止按钮缺席、再发消息撞"已有运行中轮次"，且与
            // "停止级联取消"的既定语义冲突（复核 P1）。
            emit_turn_started(app, session_id);
        }
        true
    }

    fn claim_terminal_transition(&self) -> Option<TerminalTransition> {
        let transition = {
            let mut state = self.state.lock();
            if !state.active || !state.submitted || state.terminal_emitted {
                return None;
            }
            let admission = Self::take_admission_locked(&mut state);
            let fallback = Self::active_transcript_fallback_locked(&state);
            state.terminal_emitted = true;
            state.terminal_closing = true;
            state.active = false;
            state.submitted = false;
            state.active_reservation_id = None;
            TerminalTransition {
                terminal: EmittedTerminal {
                    turn_id: state.turn_id.take(),
                },
                admission,
                fallback,
            }
        };
        crate::features::connectors::visibility::turn_finished();
        Some(transition)
    }

    /// Reclaim a lifecycle after an engine disappears. Only a submitted
    /// operation is claimed as a user-visible interrupted terminal. A
    /// reservation which never reached the engine mailbox stays valid: the
    /// lifecycle is session-scoped and survives engine replacement, so the
    /// pending send respawns a fresh engine (lazy spawn) and submits to it
    /// instead of failing with an invalidated reservation (#352).
    fn claim_reclaimed_transition(&self) -> Option<TerminalTransition> {
        let transition = {
            let mut state = self.state.lock();
            if !state.active || state.terminal_emitted || !state.submitted {
                return None;
            }
            let admission = Self::take_admission_locked(&mut state);
            let fallback = Self::active_transcript_fallback_locked(&state);
            state.reclaimed = true;
            state.terminal_emitted = true;
            state.terminal_closing = true;
            state.active = false;
            state.submitted = false;
            state.active_reservation_id = None;
            Some(TerminalTransition {
                terminal: EmittedTerminal {
                    turn_id: state.turn_id.take(),
                },
                admission,
                fallback,
            })
        };
        crate::features::connectors::visibility::turn_finished();
        transition
    }

    #[cfg(test)]
    pub(crate) fn claim_terminal(&self) -> Option<EmittedTerminal> {
        self.claim_terminal_transition()
            .map(|transition| transition.terminal)
    }

    /// 测试专用：认领一个未提交 turn 的终态并立即重开闸门，等价于
    /// `emit_unsubmitted_interrupted_terminal_for_epoch` with the epoch check, the
    /// timing release (`claim_unsubmitted_and_release_timing`) and the `chat:done`
    /// side effect removed, letting cross-module tests (engine_pool's cancel
    /// concurrency tests) drive turn finalization without an AppHandle. No terminal
    /// signals are emitted — these tests only care about lifecycle turn transitions, not emit verification.
    #[cfg(test)]
    pub(crate) fn finish_unsubmitted_once(&self) -> bool {
        if self.claim_unsubmitted_terminal() {
            self.finish_terminal_emission();
            true
        } else {
            false
        }
    }

    fn claim_terminal_with_admission(
        &self,
        app: &AppHandle,
        session_id: &str,
    ) -> Option<EmittedTerminal> {
        let _emission = self.emission.lock();
        let transition = self.claim_terminal_transition()?;
        if let Some(admission) = transition.admission {
            emit_turn_admission(app, session_id, admission);
        }
        Some(transition.terminal)
    }

    #[cfg(test)]
    pub(crate) fn finish_once(&self, emit: impl FnOnce()) -> Option<EmittedTerminal> {
        let emitted = self.claim_terminal()?;
        emit();
        self.finish_terminal_emission();
        Some(emitted)
    }

    /// Crate-visible so the engine-pool wiring tests can drive the closing
    /// window end to end. Production callers: the authoritative forwarder
    /// path (engine's own child module), the reclaim terminal, and the
    /// unsubmitted claim entry (`finish_unsubmitted_with`) — each reopens
    /// the gate before its `chat:done` goes out.
    pub(crate) fn finish_terminal_emission(&self) {
        self.state.lock().terminal_closing = false;
        self.last_terminal_epoch_ms.store(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            Ordering::Release,
        );
    }

    /// 最近一次 turn 终态收口时刻（UNIX ms；从未收口为 0）。供 EnginePool
    /// 空闲回收与 turn 提交时钟取较新者判定真实空闲时长。
    pub(crate) fn last_terminal_epoch_ms(&self) -> u64 {
        self.last_terminal_epoch_ms.load(Ordering::Acquire)
    }

    fn claim_reclaimed_with_admission(
        &self,
        app: &AppHandle,
        session_id: &str,
    ) -> Option<TerminalTransition> {
        let _emission = self.emission.lock();
        let transition = self.claim_reclaimed_transition()?;
        if let Some(admission) = transition.admission.clone() {
            emit_turn_admission(app, session_id, admission);
        }
        Some(transition)
    }

    /// Test-only: drives the authoritative reclaim-claim path so cross-module
    /// tests (engine_pool's model-update rebuild scenario, which has no
    /// `AppHandle`) can verify that a reclaim neither claims a turn nor
    /// invalidates an unsubmitted reservation. Returns whether a submitted
    /// turn was claimed.
    #[cfg(test)]
    pub(crate) fn claim_reclaimed_once(&self) -> bool {
        self.claim_reclaimed_transition().is_some()
    }

    pub(crate) fn invalidate_unsubmitted_reservation(&self) -> bool {
        let _emission = self.emission.lock();
        let mut state = self.state.lock();
        if !state.active || state.submitted || state.terminal_emitted {
            return false;
        }
        state.reclaimed = true;
        if let Some(reservation_id) = state.active_reservation_id.take() {
            Self::remove_unsubmitted_rule_locked(&mut state, reservation_id);
        }
        state.active = false;
        state.turn_id = None;
        drop(state);
        crate::features::connectors::visibility::turn_finished();
        true
    }

    /// 原子认领一个尚未提交给 Engine 的 reservation，并在终态发出期间关闭
    /// admission 闸门，避免上一轮迟到的 `chat:done` 清掉新一轮 busy 状态。
    pub(crate) fn claim_unsubmitted_terminal(&self) -> bool {
        self.claim_unsubmitted_terminal_impl(None)
    }

    /// 带目标 epoch 的原子认领：在 lifecycle state 锁内**同时**校验
    /// `turn_epoch == target` 并认领，二者之间不存在可插入轮次切换的窗口。
    ///
    /// 供 cancel 阶段二使用（`reserve_turn` 不取 `turn_lock`，generation 检查
    /// 与认领若分离，另一 worker 可在检查通过后结束旧轮并 reserve 新轮，
    /// 无 epoch 校验的认领会把新轮 reservation 误认领为 Interrupted）：
    /// epoch 不匹配时返回 `false` 且不产生任何副作用，调用方必须整体 no-op。
    pub(crate) fn claim_unsubmitted_terminal_for_epoch(&self, target: u64) -> bool {
        self.claim_unsubmitted_terminal_impl(Some(target))
    }

    fn claim_unsubmitted_terminal_impl(&self, expected_epoch: Option<u64>) -> bool {
        let _emission = self.emission.lock();
        let mut state = self.state.lock();
        if expected_epoch.is_some_and(|epoch| state.turn_epoch != epoch) {
            // 轮次已切换（目标轮已结束、新轮已 reserve）：不得认领新轮。
            return false;
        }
        if !state.active || state.submitted || state.terminal_emitted {
            return false;
        }
        state.reclaimed = true;
        if let Some(reservation_id) = state.active_reservation_id.take() {
            Self::remove_unsubmitted_rule_locked(&mut state, reservation_id);
        }
        state.active = false;
        state.submitted = false;
        state.turn_id = None;
        state.terminal_emitted = true;
        state.terminal_closing = true;
        drop(state);
        crate::features::connectors::visibility::turn_finished();
        true
    }

    /// 带目标 epoch 的未提交认领 + 补发 `chat:done`：认领在 state 锁内与
    /// `turn_epoch == target` 校验原子完成，目标轮已结束（新轮已 reserve）时
    /// 返回 `false` 且无副作用，避免把新轮 reservation 误认领为 Interrupted。
    /// timing 注册的收口见 [`Self::claim_unsubmitted_and_release_timing`]。
    ///
    /// **Emit-last**: the gate is reopened before emitting the terminal
    /// (P0-B: chat:done ⇒ slot released), so when `chat:done` arrives the
    /// reserve gate is already open and the frontend's interruptAndSend needs
    /// no fixed sleep to cover the window. The generation is the target (the
    /// epoch of the turn the cancel was initiated against; the claim check
    /// already guarantees they match).
    pub(crate) fn emit_unsubmitted_interrupted_terminal_for_epoch(
        &self,
        app: &AppHandle,
        session_id: &str,
        target: u64,
    ) -> bool {
        self.finish_unsubmitted_with(session_id, target, || {
            emit_chat_terminal(
                app,
                session_id,
                target,
                TurnOutcomeStatus::Interrupted,
                None,
                false,
                false,
            );
        })
    }

    /// [`Self::emit_unsubmitted_interrupted_terminal_for_epoch`] 的主体,事件
    /// 下发由调用方注入:认领 → 收口 timing 登记 → 重开闸门 → 发终态。
    /// 生产入口只负责把 `chat:done` 接上;时序本身不依赖 `AppHandle`,单测直接
    /// 驱动这一层(此前只有收口 seam 有测试,入口里的接线没有)。
    fn finish_unsubmitted_with(
        &self,
        session_id: &str,
        target: u64,
        emit_terminal: impl FnOnce(),
    ) -> bool {
        if !self.claim_unsubmitted_and_release_timing(session_id, target) {
            return false;
        }
        // 时间线必须先于 chat:done 落盘,理由同正常终态路径(前端收到终态后
        // 会重读权威时间线,先 emit 后写会读到旧快照漏掉终态)。
        self.finish_terminal_emission();
        emit_terminal();
        true
    }

    /// 带目标 epoch 的未提交认领 + 收口 timing 注册(不发终态)。
    ///
    /// 被认领的轮次从未提交给 engine,forwarder 不会替它写终态;发送方的
    /// future 若被丢弃,这里是它唯一的收口点。不收口则 ACTIVE_TURNS 残留死
    /// 条目,`has_active_turn` 恒真——死条目会让读取接口把这条无终态记录当成
    /// 在飞轮次打上 live 标记,晚到的查看方会把这个已被打断的轮次徽成
    /// 「处理中」;同工作区的 Git 分支切换守卫也会被死轮次卡住。
    ///
    /// 落盘用 `send_error` 而非 `Interrupted`:这条消息没有进会话记录,前端
    /// 没有与它对应的可见 Turn(`send_error` 记录正是因此被投影丢弃);写成
    /// 可见的 `Interrupted` 会在重载后的查看方上按位置错配到前一轮,把已经
    /// 完成的前一轮徽成「已中断」。认领先于发送方登记时这里没有条目可收,
    /// 由发送方随后的失败分支落同款终态。发送方若还在跑,它稍后的收口按
    /// timing id 只取自己那一轮(`timing::finish_turn_by_id`):已被这里收掉时
    /// 是 no-op,也不会碰此后新一轮的登记。
    pub(crate) fn claim_unsubmitted_and_release_timing(
        &self,
        session_id: &str,
        target: u64,
    ) -> bool {
        if !self.claim_unsubmitted_terminal_for_epoch(target) {
            return false;
        }
        // 生命周期认领已按 epoch 原子完成;timing 侧条目登记后由发送方绑定
        // 同一 epoch(`bind_turn_epoch`),按 epoch 精确收口,不再按会话弹队尾
        // ——晚登记的后续轮次不会被这次取消顺手抹掉(2026-11-26 review 指控 3)。
        crate::features::assistant::timing::finish_turn_by_epoch(
            session_id,
            target,
            "send_error",
            None,
        );
        true
    }

    /// Marks a cancel issued after the turn was submitted but before `TurnStarted` arrived.
    ///
    /// The marker is set only when the turn is active, already `submitted`,
    /// and its `turn_id` is still `None` (`TurnStarted` not yet arrived),
    /// and `turn_epoch == epoch` (still the turn the cancel was issued for),
    /// recording `pending_cancel = Some((epoch, mode, submission_id))`:
    /// - Must be `submitted`: an unsubmitted reservation (message not yet enqueued
    ///   to the engine) is handled by the cancel path's unsubmitted-claim terminal
    ///   (`emit_unsubmitted_interrupted_terminal_for_epoch`), which immediately
    ///   emits `chat:done` to invalidate the reservation instead of leaving it
    ///   pending — otherwise, while an idle engine still exists, cancel would not
    ///   emit a terminal state and the reservation would stay valid; the original
    ///   chat future would go on submitting as usual and the frontend busy flag
    ///   could not reset between the cancel and TurnStarted.
    /// - A set `turn_id` means the forwarder already consumed `TurnStarted`:
    ///   the cancel closure dispatches turn-bound under that identity and
    ///   hits exactly this turn's own token, with no replay needed.
    /// - The arming-time `turn_epoch` must still equal the lifecycle's: of
    ///   concurrent cancel requests (C1/C2), the later-queued C2 resumes
    ///   under the state lock onto the *current* lifecycle. The cancel path
    ///   already compares epochs around `turn_lock` (see
    ///   [`current_turn_generation`]); passing the **current** epoch here
    ///   re-anchors the arm so the pending can only ever be armed for the
    ///   targeted turn and never leaks onto a newer turn's `TurnStarted`
    ///   (the forwarder replays only after an exact submission-token echo
    ///   match via `take_pending_cancel`; the arming epoch does not gate
    ///   consumption).
    ///
    /// **Dispatch**: the `cancel` closure runs while the state lock is
    /// still held and receives the same-lock [`TurnIdentity`] snapshot; the
    /// verdict itself lives in `turn_bound_cancel_action` /
    /// `dispatch_turn_bound_cancel` — a slot match cancels via
    /// `cancel_turn_with_mode`, while the unobserved submit→`TurnStarted`
    /// window and the terminal-closing window converge on
    /// disposition-only and never fire (issue #254); the genuinely pending
    /// target is delivered by the forwarder's `pending_cancel` replay once
    /// its `TurnStarted` is processed.
    ///
    /// **Return value**: `false` means `state.turn_epoch != epoch` —
    /// between the caller's generation re-check and the arm, another worker
    /// ended the target turn and started a new one (`reserve_turn` takes no
    /// `turn_lock`, so the switch can land mid-cancel). The caller must
    /// treat `false` as a wholesale no-op: the closure does not run, and
    /// any follow-up cascade must be re-arbitrated against the new
    /// lifecycle instead of fired blind.
    ///
    /// Epoch-matching but otherwise unusual states (not submitted / already
    /// started / terminal closing) still return `true` with the closure
    /// run; the closure's own identity snapshot decides bound vs
    /// disposition-only, so the stop can never fire a token the targeted
    /// turn does not own.
    ///
    /// [`current_turn_generation`]: Self::current_turn_generation
    /// [`take_pending_cancel`]: Self::take_pending_cancel
    ///
    /// 在 lifecycle state 锁内原子完成「epoch 校验 + arm pending + 同步取消」。
    ///
    /// The closure runs inside this critical section on purpose (reviewer
    /// point 8): arm-then-cancel as two separate locked steps left a window
    /// where another worker could finish the old turn's terminal close plus
    /// a new reserve/send in between, and the resumed stale cancel would
    /// hit the new turn's active token. Holding the state lock across both
    /// makes that insertion impossible: `reserve_turn` needs the same lock.
    ///
    /// **idle 守卫**（G2/epoch-0 哨兵）：`turn_epoch` 从 1 起自增，但 fresh
    /// 会话（从未有过 turn）初始为 0。此时发起 cancel 快照 `target = None`，
    /// 调用方以 `target.unwrap_or(0)` 传入后，`turn_epoch != epoch` 校验（0 != 0
    /// 不成立）会通过——若 engine 已为「即将启动的定时轮」在场（`run_scheduled_turn`
    /// 的 spawn→submit 窗口），执行 `cancel_current` 会命中该新 token，取消信号
    /// 与 `reset_cancel_token` 竞速、结果不确定（定时轮被意外取消或停止丢失）。
    /// 因此 epoch 匹配后仍需 `state.active || state.terminal_closing` 才执行
    /// `cancel` 闭包：空闲（无活跃轮）时跳过取消（幂等 no-op），但返回 `true`
    /// 让调用方继续（级联取消仍由调用方按 armed 路径执行，只取消 engine 遗留
    /// 子代理、不取消尚未启动的轮）。
    ///
    /// Lock order: this method holds the lifecycle state lock while
    /// running the `cancel` closure; the closure's foundation entries take
    /// the engine slot lock (no reverse dependency — the forwarder also
    /// takes the state lock before the slot lock when it consumes the
    /// pending), so no deadlock. The closure must be synchronous and must
    /// not panic (a panic would poison the mutex) or re-acquire this
    /// lifecycle's state lock.
    ///
    /// `cancel` receives the same-lock [`TurnIdentity`] snapshot
    /// (epoch + observed turn id + closing) so the turn-bound dispatch can
    /// never act on a stale cross-turn view — see
    /// `dispatch_turn_bound_cancel` (issue #254 review round).
    ///
    /// Epoch mismatch returns `false` and does **not** run the closure —
    /// the caller must treat it as a wholesale no-op; every matching path
    /// arms (when the submitted-and-unobserved precondition holds) and runs
    /// the closure before returning `true`.
    ///
    /// pending records `(epoch, mode, submission_id)`: on replay the
    /// forwarder re-runs the cancel turn-bound
    /// (`EngineHandle::cancel_turn(turn_id, …)`) with the steer disposition
    /// mode (`InterruptKeepInbox`/`StopDropInbox`) the caller passed at
    /// arming time, not the mode-less `cancel()` (hard-coded StopDropInbox)
    /// — otherwise ⚡'s keepInbox semantics would be lost on the replay
    /// path. The turn-bound form also means a replay can never fire a token
    /// the named turn does not own: if the slot has already moved on (a
    /// runtime self-started follow-up turn), the foundation skips the replay
    /// wholesale, issue #254.
    ///
    /// `submission_id` carries the correlation token of the submission the
    /// pending was armed for (see [`TurnLifecycleState::submission_id`]):
    /// the forwarder consumes the replay only when the arriving
    /// `TurnStarted` echoes the same token, so an overtaking self-started
    /// turn's `TurnStarted` (no token) can neither consume the replay nor
    /// redirect its cancel onto itself (issue #254 review round).
    ///
    /// [`arm_pending_cancel`]: Self::arm_pending_cancel_and_cancel
    pub(crate) fn arm_pending_cancel_and_cancel<F>(
        &self,
        epoch: u64,
        mode: deepseek_tui::core::engine::CancelMode,
        cancel: F,
    ) -> bool
    where
        F: FnOnce(Option<TurnIdentity>),
    {
        let mut state = self.state.lock();
        if state.turn_epoch != epoch {
            // 轮次已切换（目标轮已结束、新轮已 reserve）：不 arm、不取消。
            return false;
        }
        if !state.active && !state.terminal_closing {
            // idle（无活跃轮、非终态收口期）：target 快照为 None 时以 0 哨兵
            // 传入，epoch 校验通过但并无可取消的轮。执行 cancel 会命中「即将
            // 启动的定时轮」的新 token（G2）。跳过取消闭包、不 arm（idle 也
            // 不满足 submitted 前置），但返回 true：调用方按 armed 路径继续，
            // 级联取消只清 engine 遗留子代理，不误伤尚未启动的轮。
            return true;
        }
        // Same-source identity snapshot for the closure, taken under this
        // same state lock immediately before the dispatch (issue #254
        // review round): the closure runs inside the critical section, so
        // the verdict can never act on a stale cross-turn view. In
        // particular, a `TurnStarted` that arrived while the cancel was
        // still awaiting shows up here as a known turn id and is cancelled
        // bound; an unobserved id keeps the stop to disposition-only with
        // the replay armed below as the delivery path.
        let identity = Some(TurnIdentity {
            epoch: state.turn_epoch,
            turn_id: state.turn_id.clone(),
            closing: state.terminal_closing,
        });
        if state.submitted && state.turn_id.is_none() && state.active {
            if state.submission_id.is_none() {
                // A replay armed without a submission id can never be
                // delivered: take_pending_cancel matches only the armed id
                // against the arriving TurnStarted echo, and every runtime
                // self-start echoes None. All host-submitted op paths mint
                // an id today; if one ever stops doing so, this warning is
                // the loud signal instead of a silently dead stop button
                // (issue #254).
                log::warn!(
                    "[turn_lifecycle] pending cancel armed without a submission id; the stop replay can never be delivered"
                );
            }
            state.pending_cancel = Some((epoch, mode, state.submission_id.clone()));
        }
        // 持锁执行同步取消：reserve_turn 需要同一把 state 锁，无法在
        // 「校验/arm」与「取消」之间插入轮次切换，旧 cancel 不可能命中新轮。
        cancel(identity);
        true
    }

    /// 原子取出并清除 `pending_cancel` 标记。
    ///
    /// Called by the event forwarder after `TurnStarted` arrives: the
    /// engine has by then already installed this turn's bound token (the
    /// install runs before `TurnStarted`).
    /// The turn-bound replay (`EngineHandle::cancel_turn(turn_id, …)`) fires
    /// exactly the named turn's own token, and is dropped wholesale if the
    /// slot has already moved on to a newer turn (issue #254).
    ///
    /// The record is consumed only when the arriving event echoes the
    /// submission correlation token recorded at arming time. The host app
    /// stamps every host submission with a unique token at op construction,
    /// and the foundation echoes it back verbatim
    /// on that turn's `TurnStarted`, while runtime self-started turns
    /// (sub-agent completion / shell wake / goal continuation) stay
    /// untagged, so a matching echo identifies exactly the submitted turn
    /// the stop was armed for. The arming-time epoch is deliberately not
    /// part of the gate: an unrelated autonomous turn can run its full
    /// start→terminal lifecycle inside the target's submit→TurnStarted
    /// window, and the target's own start then looks newly-active and
    /// advances the epoch — gating on it would reject the matching echo and
    /// silently lose the user's stop (issue #254 review round). A stale
    /// replay cannot reach a foreign turn through this gate: only the armed
    /// submission's own echo matches, and the replay still fires turn-bound,
    /// so a slot that has moved on is dropped wholesale by the foundation
    /// identity check.
    ///
    /// A non-matching event consumes nothing and clears nothing: the replay
    /// stays armed but can only ever be consumed by the armed submission's
    /// own echo. A `reserve()` wholesale-clears it and the next arm
    /// overwrites it; on scheduled paths that skip reservation it can stay
    /// armed but inert across consecutive turns — un-firable by
    /// construction, so no cancel ever leaks across turns. A replay armed
    /// without
    /// a recorded id matches no echo at all (including `None`) and can never
    /// be delivered — every host-submitted path must carry a submission id,
    /// and the arming site warns loudly when one does not (see
    /// [`TurnLifecycle::arm_pending_cancel_and_cancel`]).
    pub(crate) fn take_pending_cancel(
        &self,
        event_submission_id: Option<&str>,
    ) -> Option<(u64, deepseek_tui::core::engine::CancelMode)> {
        let mut state = self.state.lock();
        let matched = match &state.pending_cancel {
            Some((epoch, mode, Some(armed_submission)))
                if Some(armed_submission.as_str()) == event_submission_id =>
            {
                Some((*epoch, *mode))
            }
            _ => None,
        };
        if matched.is_some() {
            state.pending_cancel = None;
        }
        matched
    }
}

/// Joins a side-effect `spawn_blocking` task under a budget and detaches it
/// on timeout (the dropped join handle lets it finish in the background).
/// Returns `None` when the task outlived `budget`. Used for the reclaimed
/// turn's fallback persistence (issue #525): reclaim runs inside the session
/// turn gate, and a disk-stalled save must not extend the gate hold — the
/// same reasoning as #483's shell-reclaim finalize bound. The caller presets
/// the terminal to `Failed` on `None`: an unverified persistence must not be
/// reported as clean, even though the detached save can still land later.
/// This is the single bounded-join core of the assistant lane: the pool's
/// [`crate::features::assistant::engine_pool::bounded_join_while_holding_turn_gate`]
/// is a thin adapter over it.
pub(super) async fn bounded_join_detached_on_timeout<T>(
    what: &str,
    budget: std::time::Duration,
    task: tokio::task::JoinHandle<T>,
) -> Option<Result<T, tokio::task::JoinError>> {
    match tokio::time::timeout(budget, task).await {
        Ok(joined) => Some(joined),
        Err(_) => {
            eprintln!(
                "[pinvou3-app] {what} did not settle within {budget:?}; letting it finish in the background (issue #525)"
            );
            None
        }
    }
}

async fn finish_reclaimed_lifecycle_turn(
    lifecycle: &TurnLifecycle,
    app: &AppHandle,
    store: &SessionStore,
    session_id: &str,
    status: TurnOutcomeStatus,
    error: Option<String>,
    shell_cleanup_failed: bool,
    operation_rejected: bool,
) -> Option<EmittedTerminal> {
    // timing 收口的身份必须在认领前捕获:认领路径把 state.turn_id 置空。
    let timing_behavior_turn_id = lifecycle.active_engine_turn_id();
    let transition = lifecycle.claim_reclaimed_with_admission(app, session_id)?;
    let mut terminal_status = status;
    let mut terminal_error = error;
    if let Some(fallback) = transition.fallback.filter(|_| !operation_rejected) {
        let store_for_save = store.clone();
        let session_for_save = session_id.to_string();
        let persistence = tokio::task::spawn_blocking(move || {
            store_for_save.persist_admitted_chat_display(
                &session_for_save,
                &fallback.baseline_revision,
                fallback.display_message,
                fallback.operation == TranscriptOperation::EditLast,
            )
        });
        let saved = bounded_join_detached_on_timeout(
            "reclaimed transcript persistence",
            TURN_GATE_AWAIT_TIMEOUT,
            persistence,
        )
        .await;
        match saved {
            Some(Ok(Ok(saved))) => match transcript_revision(&saved.messages) {
                Ok(revision) => {
                    emit_transcript_committed(
                        app,
                        session_id,
                        revision,
                        "reclaimed_fallback",
                        saved.messages.len(),
                        count_context_updates(&saved.messages),
                    );
                }
                Err(revision_error) => {
                    terminal_status = TurnOutcomeStatus::Failed;
                    terminal_error = Some(format!(
                        "Reclaimed transcript revision failed: {revision_error:#}"
                    ));
                }
            },
            Some(Ok(Err(save_error))) => {
                terminal_status = TurnOutcomeStatus::Failed;
                terminal_error = Some(format!(
                    "Reclaimed transcript persistence failed: {save_error:#}"
                ));
            }
            Some(Err(join_error)) => {
                terminal_status = TurnOutcomeStatus::Failed;
                terminal_error = Some(format!(
                    "Reclaimed transcript persistence task failed: {join_error}"
                ));
            }
            None => {
                // The detached save may still land later, but the emitted
                // terminal must not claim a persistence it did not see
                // settle — the honest preset is Failed, mirroring the
                // conservative cleanup_failed preset of the shell reclaim.
                terminal_status = TurnOutcomeStatus::Failed;
                terminal_error = Some(format!(
                    "Reclaimed transcript persistence timed out after {TURN_GATE_AWAIT_TIMEOUT:?}"
                ));
            }
        }
    }
    // 时间线必须先于 chat:done 落盘。前端收到终态后会重新读取权威时间线；
    // 若先 emit 再写文件，后台/恢复会话会读到旧快照并漏掉完成状态与耗时。
    // 按 TurnStarted 绑定的 behavior id 精确收口(认领前已捕获):并发登记窗口
    // 里队尾可能属于更晚登记的轮次,按会话弹队尾会把终态记错条目
    // (2026-11-26 review 指控 3);TurnStarted 未到的轮次回退队尾。
    let status_text = format!("{terminal_status:?}");
    crate::features::assistant::timing::finish_turn_by_behavior(
        session_id,
        timing_behavior_turn_id.as_deref(),
        &status_text,
        terminal_error.as_deref(),
        None,
    );
    // P0-B: reopen the gate before emitting the terminal — by the time
    // chat:done arrives the slot is released and the frontend's
    // interruptAndSend no longer needs a fixed sleep to cover the window. The
    // generation must be read before finish (afterwards
    // current_turn_generation returns to None) and is sent in the payload for
    // the frontend's per-turn matching.
    let generation = lifecycle.current_turn_generation().unwrap_or(0);
    lifecycle.finish_terminal_emission();
    emit_chat_terminal(
        app,
        session_id,
        generation,
        terminal_status,
        terminal_error,
        shell_cleanup_failed,
        operation_rejected,
    );
    Some(transition.terminal)
}

/// Bounds the reserved-submit op send (issue #525, the submit-side residual
/// of #255/#483): the caller holds the session turn gate across this send,
/// and a wedged engine (ops channel full, never drained) never grants it
/// capacity — one in-flight submit would then wedge evict/delete behind the
/// same gate, the exact hole #483 closed on the cancel side. On timeout the
/// send future is dropped, which fails the reservation cleanly through its
/// `Drop` (rolling back the prepared transcript rule) and lets the prepared
/// shell scope abandon itself; the gate stays responsive for
/// evict/delete/reclaim. A timed-out send was never enqueued (tokio's
/// bounded `reserve`/`send` is cancel-safe), so the turn verifiably never
/// started and the surfaced failure is truthful.
#[derive(Debug)]
pub(crate) struct TurnSubmissionTimeout;

impl std::fmt::Display for TurnSubmissionTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the engine did not accept the submitted turn within {TURN_GATE_AWAIT_TIMEOUT:?}; the turn was not started, please retry"
        )
    }
}

impl std::error::Error for TurnSubmissionTimeout {}

async fn bounded_reserved_submit_send<Fut>(send: Fut) -> Result<()>
where
    Fut: Future<Output = Result<()>>,
{
    match tokio::time::timeout(TURN_GATE_AWAIT_TIMEOUT, send).await {
        Ok(result) => result,
        Err(_) => {
            eprintln!(
                "[pinvou3-app] reserved turn submit did not settle within {TURN_GATE_AWAIT_TIMEOUT:?}; the engine may be wedged - failing the turn instead of holding the gate (issue #525)"
            );
            Err(TurnSubmissionTimeout.into())
        }
    }
}

/// Tools denied on an unattended scheduled-run turn (evals never receive
/// this list — they are bounded by the EvalTurnPolicy allowlist instead).
/// One automation run owns exactly one engine turn; goal tools can
/// enqueue autonomous continuation turns after TurnComplete, and the
/// scheduled-task write tools would let the run mutate the task family
/// recursively (review R4-M1). This channel — not the typed Ask rules — is
/// the deterministic recursion shield: the engine consults ask rules for
/// `exec_shell` and the file tools only, and mutating MCP tools resolve to
/// silent Allow under the current full-auto approval (contract §9). Applied
/// only to the unattended turn. Lifetime differs by family (round-15
/// wording): the scheduled family's pre/post-turn evict respawns a fresh
/// engine with the ordinary catalog, while the session-creation delivery's
/// engine keeps the list until the first send through the shared seams —
/// the two attended seams and both relay tail-calls (messaging + the
/// scheduled family's deliver_session_message; round-31 minor 3) —
/// re-shapes the same engine (see `EnginePool::watcher_shielded_sessions`).
pub(crate) fn unattended_disallowed_tools(disallowed: &[String]) -> Vec<String> {
    let mut list = disallowed.to_vec();
    for tool in [
        "create_goal",
        "update_goal",
        "request_user_input",
        crate::features::assistant::platform::bridge::SCHEDULED_TASK_CREATE_TOOL,
        crate::features::assistant::platform::bridge::SCHEDULED_TASK_UPDATE_TOOL,
        crate::features::assistant::platform::bridge::SCHEDULED_TASK_DELETE_TOOL,
        // Round-9 M2(a) (#628): the send tool is the messaging-indirection
        // bypass — an unattended run injecting a turn into ANY plain session
        // gives that turn the ordinary catalog (the shield does not cross
        // sessions), and its from_session is optional/unauthenticated, so
        // the target-side layers never see an unattended sender. An
        // unattended run has no business starting turns elsewhere.
        crate::features::assistant::platform::bridge::MESSAGING_SEND_TOOL,
        // Round-30 REQUIRED-2 (#628): the registry launchers are a THIRD
        // unattended channel — both ride the app allowlist (sched- engines
        // keep it), auto-approval Allows them, and the foundation's
        // full-access hold list names only start_mcp_server, so
        // start_registry_mcp_server launched a user-cached registry
        // candidate whose mcp_<name>_* tools joined the SAME turn under
        // identities this name-keyed shield cannot see. The deny list is
        // the PR's own mechanism; the hold-list addition is tracked
        // upstream per the fork boundary.
        "registry_sync",
        "start_registry_mcp_server",
        crate::features::assistant::platform::bridge::SESSION_CREATE_TOOL,
        // Round-21 M1 (#657): the delegation-shed closure. The `agent` tool
        // takes a model-supplied `inherit_disallowed_tools=false` that sheds
        // preference denies in the child — an injected opening instruction on
        // a watcher-created (plain-id, subagents-default-on) session could
        // delegate the shield away and recurse through this named tool. The
        // scheduled family already disables subagents at spawn (round-8 M1),
        // so the deny is redundant-but-harmless there; for the
        // session-creation delivery it is the deterministic closure.
        "agent",
    ] {
        if !list.iter().any(|blocked| blocked == tool) {
            list.push(tool.to_string());
        }
    }
    list
}

impl AppEngine {
    /// 为指定 session spawn 一个**独立** engine:绑定该 session 专属的 workspace +
    /// instructions(spawn 时由 [`build_engine_config_for_session`] 固化进 config,
    /// 不再靠 `Op::SyncSession` 动态切),并启一个带 `session_id` 的 event forwarder。
    /// 返回 `(engine, forwarder_handle)`,[`EnginePool`] 回收 session 时 abort forwarder。
    ///
    /// 调用方(EnginePool)负责复用同一份已 boot 的 `bridge`,避免每个 session 重 boot
    /// (boot 会写盘 / 设 env)。
    ///
    /// [`build_engine_config_for_session`]: crate::features::assistant::platform::bridge::Pinvou3Bridge::build_engine_config_for_session
    /// [`EnginePool`]: crate::features::assistant::engine_pool::EnginePool
    pub(crate) fn spawn_for_session(
        app: AppHandle,
        store: SessionStore,
        bridge: Pinvou3Bridge,
        session_id: &str,
        extra_tools: Vec<std::sync::Arc<dyn deepseek_tui::tools::spec::ToolSpec>>,
        disallowed: Vec<String>,
        turn_lifecycle: Arc<TurnLifecycle>,
        shell_manager: SharedShellManager,
        turn_shell_tasks: TurnShellTaskRegistry,
        steer_id_generation: u64,
        scheduled_unattended_spawn: bool,
    ) -> Result<(Self, tauri::async_runtime::JoinHandle<()>)> {
        // Instructions 走 Inline，不写入远端工作区。所有会话共享产品工具面；
        // 子智能体仍由 CodeWhale 的通用角色与运行时策略进一步收窄。
        let scheduled_profile = store.scheduled_profile(session_id);
        let scheduled_base_total_tokens = if scheduled_profile.is_some() {
            // base 读取与两条 persist 写入路径走同一 `scheduled_mutation` 门
            // （load_for_engine_spawn）：裸读会与在途 TurnComplete 落盘交错，
            // 新 incarnation 先读后写时把旧引擎最后几轮的累计永久少记
            // （docs/scheduled-token-accounting.md 的 re-spawn reload 契约）。
            Some(
                store
                    .load_for_engine_spawn(session_id)?
                    .metadata
                    .total_tokens,
            )
        } else {
            None
        };
        // 多智能体开关（ADR-0006）：会话开着开关时装配专家名册。
        // Tri-mode safety: one mode_state read feeds both the swarm switch
        // and the safety-profile derivation threaded into the spawn config
        // (the pool's post-spawn arming separately syncs the live posture).
        // An UNATTENDED spawn always composes the Full profile — a scheduled
        // run AND a windowless host alike: the stored mode is an interactive
        // posture, and deriving Floor from a stored Yolo would drop the
        // sensitive-face mechanical gate (credential destroy/exfil/
        // persistence) for exactly the runs nobody watches — see
        // `SafetyRuleProfile::for_engine_lane`. The windowless marker makes
        // the headless/agentic boot lanes (`run_windowless_host`) unattended
        // too: no window means no card consumer (round-9 P1).
        let mode_state = store.mode_state(session_id);
        let safety_profile =
            crate::features::assistant::safety_deny_rules::SafetyRuleProfile::for_engine_lane(
                mode_state.mode,
                scheduled_unattended_spawn
                    || crate::features::assistant::windowless_host::is_windowless_host(),
            );
        let multi_agent_enabled = scheduled_profile.is_none()
            && bridge.multi_agent_mode_available(session_id)
            && mode_state.multi_agent;
        let roots = if scheduled_profile.is_some() {
            // 定时任务保留既有 profile/fallback 解析；其 ledger 可能是用户选择的
            // automation workspace，下面不会对它执行任何旧投影删除。
            store
                .session_roots(session_id)
                .unwrap_or_else(|_| bridge.session_roots(session_id))
        } else {
            // 普通会话的 roots 是 destructive migration 的权限边界：必须由
            // SessionStore 校验 session id 并成功解析，禁止用相同的字符串 join
            // fallback 掩盖非法 id 后再进入清理。
            store
                .session_roots(session_id)
                .with_context(|| format!("resolve managed session roots for {session_id}"))?
        };
        // Comparison baseline for identity capture (capture_workspace_identity below): it is exactly these roots
        // that derive engine_config.workspace, and the protocol uses them to check whether the roots were
        // rebind-switched inside the capture window (the clone is taken before the owning move).
        let identity_expected_roots = roots.clone();
        if scheduled_profile.is_none() {
            // 仅对可证明由 Pinvou 管理的 session ledger 做旧投影迁移。定时任务
            // 的 execution/ledger 可以是用户选择的自动化工作区，绝不能按文件名
            // 删除其中的项目 profile。
            let managed_ledger = crate::platform::paths::session_workspace_dir(session_id);
            if roots.ledger != managed_ledger {
                anyhow::bail!(
                    "refusing legacy expert cleanup outside managed session ledger: {}",
                    roots.ledger.display()
                );
            }
            cleanup_legacy_expert_projection(
                &managed_ledger,
                &crate::platform::paths::sessions_root(),
            )
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("clean legacy expert projection for {session_id}"))?;
        }
        // 启动配置的 fleet_roster 与传给 spawn_engine 的 DtConfig 必须来自同一
        // 次专家池读取；否则专家恰好在两次构造之间变更时，首轮就会出现名册
        // 与 spawn-time route 不一致。
        let expert_snapshot = multi_agent_enabled.then(ExpertRosterSnapshot::capture);
        // expert_snapshot and multi_agent_enabled share one source (the `then`
        // above is driven directly by that boolean), so dispatch on roster
        // presence instead of re-asserting the same invariant twice between
        // the bool and the Option.
        let mut engine_config = match expert_snapshot.as_deref() {
            Some(snapshot) => {
                // Multi-agent surface: assemble the expert roster and the
                // dedicated resource caps; the tool surface stays identical to
                // a plain session, which inherits none of these limits. The
                // swarm switch and the session's multi_agent switch share one
                // source (the mode_state just read above).
                bridge.build_engine_config_for_multi_agent_with_profile(
                    session_id,
                    roots,
                    snapshot,
                    multi_agent_enabled,
                    safety_profile,
                )
            }
            None => bridge.build_engine_config_for_session_roots_with_profile(
                session_id,
                roots,
                safety_profile,
            ),
        };
        if engine_config
            .features
            .enabled(deepseek_tui::features::Feature::Mcp)
            && let Some(profile) = bridge
                .resolve_work_mode_mcp_fallback(session_id, &engine_config.mcp_config_path)
                .map_err(anyhow::Error::msg)?
        {
            engine_config.mcp_config_path = profile;
        }
        if scheduled_unattended_spawn {
            engine_config.subagents_enabled = false;
        }
        engine_config.runtime_services.shell_manager = Some(shell_manager.clone());
        // Agentic RAG:给该 session 的 engine 注入 kb_search + kb_open_source(都持
        // session_id,execute 时只访问该会话挂载的知识集)。工具常驻所有会话,挂没挂集由
        // 运行时判断。
        engine_config.extra_tools.0.extend(extra_tools);
        // 工具门控:连接器开关禁用 +(知识库为空时)隐藏 kb_search/kb_open_source。compute 返回
        // **完整**列表(已含连接器禁用),直接覆盖 build_engine_config 设的「连接器-only」初值,
        // 让新会话天生正确——空知识库就看不到知识工具,不会宣称能本地检索。
        //
        // 该列表来自 compute_disallowed_tools；多智能体会话不改写它，
        // 工具面与普通会话保持一致。
        // One automation run owns exactly one engine turn. Apply the
        // unattended deny list only to that turn; the scheduled family's
        // pre/post-turn evict respawns a fresh engine with the ordinary
        // catalog (the session-creation delivery instead re-shapes the
        // same engine at the attended seams).
        let scheduled_disallowed_tools = unattended_disallowed_tools(&disallowed);
        engine_config.disallowed_tools = if disallowed.is_empty() {
            None
        } else {
            Some(disallowed)
        };
        let dt_config = match expert_snapshot.as_deref() {
            Some(snapshot) => bridge.build_multi_agent_dt_config(snapshot),
            None => bridge.build_dt_config(),
        };
        eprintln!(
            "[pinvou3-app] spawn_engine session={} model={} workspace={} instructions={}",
            session_id,
            engine_config.model,
            engine_config.workspace.display(),
            format_instructions(&engine_config.instructions),
        );

        let workspace = engine_config.workspace.clone();
        // This instance's emitting identity (directory + workspace generation) must form **one consistent snapshot**
        // (reviews JensenChen28 5768924092 and zhuowp 5768948485 P2-a round 2; the single identity boundary is
        // zhuowp 5780927743 P2): `capture_workspace_identity` puts the two generation reads and the roots resolution
        // (the closure below, the SessionStore read path) inside **one pending_approvals store-lock critical section**,
        // mutually exclusive with the rebind publication fence
        // (projects.rs via `commit_rebind_publication`, same lock order) —
        // the capture either sees the complete pre-commit state (old root + old generation) or the complete post-commit state
        // (new root + new generation + grants cleared); the two-step commit's intermediate state (new root published,
        // approval memory not yet invalidated) is unobservable, and instances started inside the window have no old-directory grants left to reuse. Inside the closure,
        // `roots != identity_expected_roots` (resolved above, the same roots fed into
        // engine_config.workspace) or a before/after generation mismatch → invalidate the round and retry;
        // retries exhausted → fail-closed refusal of this spawn (covering the accomplished drift of "the rebind landed entirely
        // between the resolution above and this capture"; the residual disclosure lives in that function's doc). The closure
        // may only walk SessionStore/bridge read paths (downstream of the lock order) and must not call back into
        // pending_approvals lock-taking functions (std Mutex is not reentrant). The value travels to the
        // forwarder with the spawn, and the async body does not read it live again (see the forwarder-side parameter and source
        // pin); the forwarder capture point is pinned to this wiring shape by the helper's pin.
        let (_, instance_workspace_generation) =
            crate::features::assistant::pending_approvals::capture_workspace_identity(
                session_id,
                &Some(identity_expected_roots),
                || {
                    if scheduled_profile.is_some() {
                        // The same scheduled branch as the roots resolution above: a store-resolution failure falls
                        // back to the bridge with the same yardstick; a legitimate fallback must not be misjudged as tearing.
                        Some(
                            store
                                .session_roots(session_id)
                                .unwrap_or_else(|_| bridge.session_roots(session_id)),
                        )
                    } else {
                        // Plain Session: a failed store validation = the session ledger vanished
                        // mid-spawn; the None-vs-expected mismatch is refused by the protocol as
                        // tearing (fail-closed), without introducing a panic.
                        store.session_roots(session_id).ok()
                    }
                },
            )
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("capture consistent workspace identity for {session_id}"))?;
        let handle = spawn_engine(engine_config, &dt_config);
        // Record the provider route this spawn resolved onto the session
        // record. These two fields are not wire-inert diagnostics: the
        // foundation's CLI resume path (`resolve_exec_resume_route`) reads
        // them when no `--provider` is passed, so this stamp is what keeps a
        // later resume on the route the spawn actually rode. The foundation's
        // create path stamps the engine default ("deepseek") into every new
        // record, which misleads diagnosis when the session rides another
        // vendor's route. The canonical (kind, exact id) pair comes from
        // `persisted_provider_route` (kind resolved via `dt_config`) so the
        // record stays resolvable by the foundation's fail-closed identity
        // resolver even when a shared-home CLI record already carries an
        // exact id naming the previous route. Fail-soft by contract: a stamp
        // failure must never break or abort the spawn.
        if let Some(provider) = dt_config
            .provider
            .as_deref()
            .map(str::trim)
            .filter(|provider| !provider.is_empty())
        {
            let (kind, provider_id) = persisted_provider_route(&dt_config, provider);
            if let Err(error) =
                store.stamp_resolved_provider(session_id, &kind, provider_id.as_deref())
            {
                // eprintln, not log: the headless host installs no logger, so
                // stderr is this file's diagnostic channel (the dominant
                // existing pattern here).
                eprintln!(
                    "[pinvou3-app] session {session_id} resolved-provider stamp failed: {error:#}"
                );
            }
        }
        let (turn_events, _) = broadcast::channel(32);
        let scheduled_unattended = Arc::new(AtomicBool::new(false));
        let transcript_writer_active = Arc::new(AtomicBool::new(true));
        let forwarder = spawn_event_forwarder(
            app,
            handle.clone(),
            store,
            bridge.clone(),
            workspace.clone(),
            instance_workspace_generation,
            session_id.to_string(),
            turn_events.clone(),
            scheduled_profile,
            scheduled_base_total_tokens,
            scheduled_unattended.clone(),
            turn_lifecycle.clone(),
            shell_manager,
            turn_shell_tasks.clone(),
            steer_id_generation,
            transcript_writer_active.clone(),
        );

        Ok((
            Self {
                handle,
                bridge,
                session_id: session_id.to_string(),
                workspace,
                multi_agent_enabled,
                turn_events,
                scheduled_unattended,
                scheduled_run_engine: scheduled_unattended_spawn,
                turn_lifecycle,
                turn_shell_tasks: Some(turn_shell_tasks),
                scheduled_disallowed_tools,
                transcript_writer_active,
            },
            forwarder,
        ))
    }

    /// 测试入口(L1 harness 用):用预先 boot 好的 bridge spawn 一个 engine,
    /// **不启 Tauri event forwarder** (不需要 AppHandle / SessionStore),
    /// 调用方自己消费 `engine.handle.rx_event` 拿到 ToolCallStarted /
    /// ToolCallComplete / TurnComplete 做断言。
    ///
    /// 不复用 `spawn_for_session` 是因为它强依赖 Tauri AppHandle (`spawn_event_forwarder`
    /// 里 `app.emit(...)`),测试场景没有 webview/event 系统跑不起来。
    /// Headless entry for the L1 dialog integration harness (tests/l1_dialog_harness);
    /// production builds have no caller, hence the allow.
    #[allow(dead_code)]
    pub async fn spawn_headless(bridge: Pinvou3Bridge) -> Result<Self> {
        let mut engine_config = bridge.build_engine_config();
        // The headless engine carries the same hard-deny ruleset as real
        // sessions (scope gate + safety fallback, see `scope_deny_ruleset`);
        // a bare `build_engine_config` leaves the empty default execpolicy
        // engine.
        engine_config.exec_policy_engine =
            codewhale_execpolicy::ExecPolicyEngine::with_rulesets(vec![
                bridge.scope_deny_ruleset(""),
            ]);
        let scheduled_disallowed_tools = engine_config.disallowed_tools.clone().unwrap_or_default();
        let workspace = engine_config.workspace.clone();
        engine_config.runtime_services.shell_manager =
            Some(new_shared_shell_manager(workspace.clone()));
        let dt_config = bridge.build_dt_config();
        let handle = spawn_engine(engine_config, &dt_config);
        let (turn_events, _) = broadcast::channel(1);
        Ok(Self {
            handle,
            bridge,
            session_id: String::new(),
            workspace,
            multi_agent_enabled: false,
            turn_events,
            scheduled_unattended: Arc::new(AtomicBool::new(false)),
            scheduled_run_engine: false,
            turn_lifecycle: Arc::new(TurnLifecycle::default()),
            turn_shell_tasks: None,
            scheduled_disallowed_tools,
            transcript_writer_active: Arc::new(AtomicBool::new(true)),
        })
    }

    #[cfg(test)]
    pub(crate) fn bind_test_session(&mut self, session_id: &str, lifecycle: Arc<TurnLifecycle>) {
        self.session_id = session_id.to_owned();
        self.turn_lifecycle = lifecycle;
    }

    /// Turn submission for headless harnesses (L1 integration harness, live
    /// tests). Mirrors the production path: reserve the turn slot first, then
    /// submit through `Self::send_reserved_user_message`, the same shape as
    /// `EnginePool::send_user_message`. Production session turns call the
    /// reservation API through `EnginePool` instead; the reservation types are
    /// `pub(crate)`, so the integration-test process goes through this wrapper.
    /// No `#[cfg(test)]`: integration tests link this library as an external
    /// crate and cannot see `cfg(test)` items.
    ///
    /// `mode` is supplied by the caller from the session's mode_state in the
    /// SessionStore and injected into `Op::SendMessage`; the base switches the
    /// tool allowlist + sandbox by mode, and the bridge prepends the
    /// multi-agent `<system-reminder>` envelope to the user content (M1
    /// weak-model hardening).
    #[allow(dead_code)] // headless harnesses are the only callers; no production caller
    pub async fn send_headless_user_message(
        &self,
        content: String,
        mode: SerializableMode,
        persona_reminder: Option<String>,
        restrict_tools: bool,
    ) -> Result<()> {
        let approval =
            crate::features::assistant::platform::bridge::TurnApprovalPosture::from_serialized_mode(
                mode,
            );
        self.send_reserved_user_message_impl(
            content,
            mode.to_app_mode(),
            approval,
            persona_reminder,
            restrict_tools,
        )
        .await
    }

    /// Historical AppMode-level entry kept for the forced-restrict wrapper's
    /// closure shape; posture arrives resolved (tri-mode safety).
    #[allow(dead_code)]
    async fn send_reserved_user_message_impl(
        &self,
        content: String,
        mode: AppMode,
        approval: crate::features::assistant::platform::bridge::TurnApprovalPosture,
        persona_reminder: Option<String>,
        restrict_tools: bool,
    ) -> Result<()> {
        let reservation = self.turn_lifecycle.reserve()?;
        let expert_snapshot = self.multi_agent_enabled.then(ExpertRosterSnapshot::capture);
        // 候选行必须与快照同源（同一次 capture 产出），对齐
        // commands::multiagent::prepare_delegation_turn 的计算；
        // 带快照却传空候选会让该轮静默退化为名册兜底提示。注意：这里的
        // 匹配输入是 `content` 本身——生产路径用 `MatchSource` 把「匹配看
        // 原文、发送看组装稿」钉成编译期约束，本测试入口没有那层类型
        // 保护，调用方必须传用户原文，传组装稿会复现「注入文本抬升无关
        // 专家卡得分」的旧缺陷。
        let expert_candidates = expert_snapshot
            .as_ref()
            .map(|snapshot| snapshot.available_role_lines(&content))
            .unwrap_or_default();
        // The per-turn restriction crosses this seam as the pool's
        // `TurnToolRestrict` token, not the caller's `bool` (main #596 added
        // this wrapper against the pre-token signature; the rebase union
        // adapted it). Minting here keeps the wrapper's public `bool`
        // signature for the external harnesses while the last-mile policy —
        // and the aux scoped-tool reminder merge, a no-op for headless ids —
        // stays in the one place it is enforced.
        super::engine_pool::forward_forced_turn_restrict(
            &self.session_id,
            false,
            restrict_tools,
            persona_reminder,
            |restrict_tools, persona_reminder| {
                self.send_reserved_user_message(
                    content,
                    mode,
                    approval,
                    persona_reminder,
                    restrict_tools,
                    expert_snapshot,
                    expert_candidates,
                    reservation,
                )
            },
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn send_reserved_user_message(
        &self,
        content: String,
        mode: AppMode,
        approval: crate::features::assistant::platform::bridge::TurnApprovalPosture,
        persona_reminder: Option<String>,
        // Proof token, not the caller's `bool`: only the pool's policy
        // (`turn_restrict_tools`) can mint it (PR #433 review S2(b)). The value
        // is re-checked against THIS engine's session id, so a bogus token can
        // never un-restrict an aux session.
        restrict_tools: TurnToolRestrict,
        expert_snapshot: Option<std::sync::Arc<ExpertRosterSnapshot>>,
        expert_candidates: Vec<String>,
        reservation: TurnReservation,
    ) -> Result<()> {
        let op = self.build_interactive_send_message_op(
            content,
            mode,
            approval,
            persona_reminder,
            restrict_tools.restricts_tools_for(&self.session_id),
            expert_snapshot,
            expert_candidates,
        )?;
        self.send_reserved_turn_op(op, reservation).await
    }

    #[cfg(any(feature = "benchmark-hooks", test))]
    pub(crate) async fn send_reserved_eval_message(
        &self,
        content: String,
        policy: &crate::features::assistant::product_runtime::eval_tool_policy::EvalTurnPolicy,
        reservation: TurnReservation,
    ) -> Result<()> {
        let op = self
            .bridge
            .build_eval_send_message_op(&self.session_id, content, policy)?;
        self.send_reserved_turn_op(op, reservation).await
    }

    fn build_interactive_send_message_op(
        &self,
        content: String,
        mode: AppMode,
        approval: crate::features::assistant::platform::bridge::TurnApprovalPosture,
        persona_reminder: Option<String>,
        restrict_tools: bool,
        expert_snapshot: Option<std::sync::Arc<ExpertRosterSnapshot>>,
        expert_candidates: Vec<String>,
    ) -> Result<Op> {
        if self.multi_agent_enabled {
            let snapshot = expert_snapshot
                .as_deref()
                .context("multi-agent turn is missing its expert roster snapshot")?;
            self.bridge.build_multi_agent_send_message_op(
                &self.session_id,
                content,
                mode,
                approval,
                persona_reminder,
                restrict_tools,
                &self.workspace,
                snapshot,
                &expert_candidates,
            )
        } else {
            // 普通会话不吃候选行：候选只随多智能体快照同源产生。误传与快照
            // 误传同等对待（hard-error），保持消息与普通对话逐字一致的不变式。
            validate_ordinary_turn_has_no_expert_material(
                expert_snapshot.is_some(),
                expert_candidates.len(),
            )?;
            self.bridge.build_send_message_op(
                &self.session_id,
                content,
                mode,
                approval,
                persona_reminder,
                restrict_tools,
            )
        }
    }

    /// Round-9 M6 (session-creation): a watcher-dispatched turn is
    /// UNATTENDED — nobody is watching the session the tool created, so an
    /// injected opening message must not be able to recursively create
    /// sessions/goals/task-writes. Push the engine's shield list (the same
    /// `unattended_disallowed_tools` composition the scheduled turn sends
    /// below) BEFORE the delivered turn op reaches this engine. Lifetime
    /// (round-13 wording, both relays named per round-31 minor 3): the
    /// list persists on this engine until it is recycled OR the first
    /// subsequent send through the shared seams — the two attended seams
    /// (`send_reserved_user_message` / `edit_last_turn_reserved`) plus both
    /// relay tail-calls — restores
    /// the ordinary catalog — the pool marks the session when the delivered
    /// turn's submission succeeds and those seams clear the mark and
    /// re-shape the catalog (see `EnginePool::watcher_shielded_sessions`).
    /// "The seams" includes the #627-disclosed cross-session relay
    /// tail-call, whose sender is unauthenticated — the shield is
    /// fail-closed against interactive silence, not against relays. Until
    /// that first send, a user who opens the session inherits the shield —
    /// disclosed in the session-creation design doc; the scheduled family
    /// never goes interactive so persistence is exactly right there.
    pub(crate) async fn apply_unattended_shield(&self) -> Result<()> {
        self.handle
            .send(Op::SetDisallowedTools {
                tools: Some(self.scheduled_disallowed_tools.clone()),
            })
            .await
    }

    /// Submit the initial prompt for one scheduled run using the immutable
    /// policy captured when its hidden session was created.
    ///
    /// `timing_turn_id` 是本轮发送方在 engine_pool 里登记的 timing id:计划
    /// 发送没有预约(无 epoch),提交令牌按登记 id 直绑进条目,让引擎
    /// `TurnStarted` 的回声仍能沿令牌精确绑定引擎身份(与有预约的发送同一
    /// 链路,2026-11-26 review 指控 3 二轮)。绑定在 submit 前完成,无抢跑窗口。
    pub(crate) async fn send_scheduled_message(
        &self,
        content: String,
        profile: &ScheduledRunProfile,
        timing_turn_id: &str,
    ) -> Result<()> {
        let op = self.profiled_send_op(content, profile)?;
        if let Some(token) = op_submission_id(&op).as_deref() {
            crate::features::assistant::timing::bind_turn_submission_id(
                &self.session_id,
                timing_turn_id,
                token,
            );
        }
        self.handle
            .send(Op::SetDisallowedTools {
                tools: Some(self.scheduled_disallowed_tools.clone()),
            })
            .await?;
        self.send_turn_op(op).await
    }

    fn profiled_send_op(&self, content: String, profile: &ScheduledRunProfile) -> Result<Op> {
        // Scheduled runs are unattended: the profile's own
        // apply_scheduled_turn_policy overrides the approval fields right
        // below, so the pre-override posture stays the historical
        // (true, Auto) — nothing can answer a card mid-run regardless.
        let mut op = self.bridge.build_send_message_op(
            &self.session_id,
            content,
            profile.execution_mode().to_app_mode(),
            crate::features::assistant::platform::bridge::TurnApprovalPosture {
                auto_approve: true,
                approval_mode: deepseek_tui::ApprovalMode::Auto,
            },
            Some(SCHEDULED_TURN_REMINDER.to_string()),
            false,
        )?;
        let route = self
            .bridge
            .resolve_runtime_route_for_model(&profile.model)?;
        let compaction = self.bridge.compaction_config_for_model(&profile.model);
        apply_scheduled_turn_policy(&mut op, profile, route, compaction)?;
        Ok(op)
    }

    pub(crate) fn subscribe_turns(&self) -> broadcast::Receiver<EngineTurnSignal> {
        self.turn_events.subscribe()
    }

    /// 取消当前正在生成的回复（点⏹️停止按钮）。
    /// 同步触发 cancel_token，engine turn loop 会立即跳出并发 TurnComplete 事件。
    pub fn cancel_current(&self) {
        self.handle.cancel();
    }

    /// Cancel the current turn and atomically publish the disposition of
    /// un-injected steers (r10 foundation `cancel_with_mode`):
    /// `InterruptKeepInbox` = interrupt (⚡), un-injected steers are kept for
    /// the next turn; `StopDropInbox` = stop (⏹), un-injected steers are
    /// cleared with one `SteerDropped` each. The disposition and the cancel
    /// token are published within a single handle operation — no race window
    /// like the old two-step write.
    pub fn cancel_current_with_mode(&self, mode: deepseek_tui::core::engine::CancelMode) {
        self.handle
            .cancel_with_mode(deepseek_tui::core::engine::CancelReason::User, mode);
    }

    /// Cancel only the turn that still owns the engine slot under `turn_id`
    /// (foundation r13+ turn-bound cancel). Returns `false` when the slot has
    /// already moved on — typically because the engine self-started a
    /// follow-up turn (idle sub-agent completion / background shell wake /
    /// goal continuation) whose token was swapped in before the app observed
    /// its `TurnStarted`; the old turn's stop must never hit that newer turn
    /// (issue #254). On `false` the foundation publishes no steer disposition
    /// and no cancel reason either.
    pub(crate) fn cancel_turn_with_mode(
        &self,
        turn_id: &str,
        mode: deepseek_tui::core::engine::CancelMode,
    ) -> bool {
        self.handle.cancel_turn(
            turn_id,
            deepseek_tui::core::engine::CancelReason::User,
            mode,
        )
    }

    /// Publish the stop disposition only (drop parked steers, latch the
    /// cancel reason) and never fire any cancel token (foundation r13+
    /// disposition-only entry). Used for stops whose target turn has already
    /// ended, and for identities that cannot prove what the slot holds: the
    /// steer-loss contract must be preserved, but the slot may hold a
    /// self-started follow-up turn's live token and any fire would replay
    /// issue #254.
    pub(crate) fn publish_stop_disposition(&self, mode: deepseek_tui::core::engine::CancelMode) {
        self.handle
            .publish_stop_disposition(deepseek_tui::core::engine::CancelReason::User, mode);
    }

    async fn send_turn_op(&self, op: Op) -> Result<()> {
        let submission_id = op_submission_id(&op);
        let activated = self.turn_lifecycle.on_submitted(submission_id);
        if !activated {
            anyhow::bail!("session_turn_in_progress");
        }
        let shell_scope = match self.turn_shell_tasks.as_ref() {
            Some(registry) => match registry.prepare_submission().await {
                Ok(scope) => Some(scope),
                Err(error) => {
                    self.turn_lifecycle.on_submission_failed(activated);
                    return Err(error).context("prepare root-turn shell scope");
                }
            },
            None => None,
        };
        match self.handle.send(op).await {
            Ok(()) => {
                if let Some(scope) = shell_scope {
                    scope.commit();
                }
                Ok(())
            }
            Err(error) => {
                self.turn_lifecycle.on_submission_failed(activated);
                Err(error)
            }
        }
    }

    async fn send_reserved_turn_op(&self, op: Op, reservation: TurnReservation) -> Result<()> {
        if !reservation.belongs_to(&self.turn_lifecycle) {
            anyhow::bail!("turn reservation belongs to a different session");
        }
        reservation.ensure_active()?;
        let submission_id = op_submission_id(&op);
        let actual_user_content = match &op {
            Op::SendMessage { content, .. } => content.clone(),
            Op::EditLastTurn {
                new_message,
                submission_id: _,
            } => new_message.clone(),
            _ => anyhow::bail!("reserved turn requires a user-message operation"),
        };
        reservation.prepare_actual_user_content(actual_user_content)?;
        // 提交令牌沿预约 epoch 反向绑进 timing 登记(发送方在登记后绑定同一
        // epoch):此后引擎 TurnStarted 回声该令牌时,forwarder 能把引擎轮 id
        // 精确绑到这条登记上,终态与 usage 按身份认领,不再依赖队尾(2026-11-26
        // review 指控 3 二轮)。绑定发生在 submit 之前,TurnStarted 不可能抢跑。
        if let Some(token) = submission_id.as_deref() {
            crate::features::assistant::timing::bind_turn_submission_for_epoch(
                &self.session_id,
                reservation.generation(),
                token,
            );
        }
        let shell_scope = match self.turn_shell_tasks.as_ref() {
            Some(registry) => Some(
                registry
                    .prepare_submission()
                    .await
                    .context("prepare reserved root-turn shell scope")?,
            ),
            None => None,
        };
        match bounded_reserved_submit_send(self.handle.send(op)).await {
            Ok(()) => {
                if let Some(scope) = shell_scope {
                    scope.commit();
                }
                reservation.mark_submitted(submission_id);
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    pub(crate) async fn finish_reclaimed_turn(
        &self,
        app: &AppHandle,
        store: &SessionStore,
        session_id: &str,
        shell_cleanup_failed: bool,
    ) -> bool {
        let terminal = finish_reclaimed_lifecycle_turn(
            &self.turn_lifecycle,
            app,
            store,
            session_id,
            TurnOutcomeStatus::Interrupted,
            None,
            shell_cleanup_failed,
            false,
        )
        .await;
        let Some(terminal) = terminal else {
            return false;
        };
        // 回收/中断不经过 TurnComplete：清掉 self_metrics 打点与 memory turn capture，
        // 避免中断轮在进程级 map 里永久驻留。仅在确实认领到轮次时清理——未提交
        // reservation 保持有效，它的轮次会在重建后的引擎上正常完成，不能提前清理。
        if let Some(m) = app
            .try_state::<crate::features::monitor::MonitorState>()
            .map(|s| s.self_metrics())
        {
            m.on_turn_aborted(session_id);
        }
        crate::features::memory::discard_turn_capture(session_id);
        match terminal {
            EmittedTerminal {
                turn_id: Some(turn_id),
            } => {
                let _ = self.turn_events.send(EngineTurnSignal::Terminal {
                    turn_id,
                    status: TurnOutcomeStatus::Interrupted,
                    error: None,
                });
                true
            }
            EmittedTerminal { turn_id: None } => true,
        }
    }

    /// 编辑/重发最后一轮 user 消息（点 ✏️ 编辑或 🔄 重发按钮）。
    /// 上游 [`Op::EditLastTurn`] 行为：砍掉 session 末尾最近的 user 消息及之后
    /// 所有消息，然后用 `new_message` 当成新 user 消息重新发送。
    /// 命令路径统一走 [`Self::edit_last_turn_reserved`]（turn 预约内提交，
    /// 避免与重建/回收竞态）。
    pub(crate) async fn edit_last_turn_reserved(
        &self,
        new_message: String,
        reservation: TurnReservation,
    ) -> Result<()> {
        self.send_reserved_turn_op(
            Op::EditLastTurn {
                new_message,
                submission_id: Some(self.bridge.next_submission_id()),
            },
            reservation,
        )
        .await
    }

    /// 手动触发上下文压缩（用户点 token 进度条 → 立即压缩）。
    /// 自动压缩由上游 CompactionConfig.enabled 控制（pinvou3 走默认 = on）。
    pub async fn compact_now(&self) -> Result<()> {
        let model = self.bridge.model();
        let route = if self.multi_agent_enabled {
            let snapshot = ExpertRosterSnapshot::capture();
            self.bridge
                .resolve_multi_agent_runtime_route_for_model(&model, &snapshot)?
        } else {
            self.bridge.resolve_runtime_route_for_model(&model)?
        };
        self.handle
            .send(Op::CompactContext {
                id: format!("compact-{}", uuid::Uuid::new_v4()),
                route: Box::new(route),
                compaction: Box::new(self.bridge.compaction_config_for_model(&model)),
            })
            .await?;
        Ok(())
    }

    /// 提交 request_user_input 工具的用户选择（前端选择气泡点击后调用）。
    /// 底座 `EngineHandle::submit_user_input` 把答案放回 rx_user_input channel,
    /// engine 的 await_user_input loop 收到后把 UserInputResponse 转成 ToolResult。
    pub async fn submit_user_input(
        &self,
        tool_call_id: String,
        response: UserInputResponse,
    ) -> Result<()> {
        self.handle
            .submit_user_input(tool_call_id, response)
            .await?;
        Ok(())
    }

    /// 取消 request_user_input(前端 ✕ 按钮或对话切换时调用)。
    pub async fn cancel_user_input(&self, tool_call_id: String) -> Result<()> {
        self.handle.cancel_user_input(tool_call_id).await?;
        Ok(())
    }

    /// Queue a remote preference only while this exact turn is still running.
    /// The foundation send has a single bounded-mpsc await and no post-send
    /// await: Pending means no capacity was acquired and dropping it is safe.
    /// Ready proves mailbox acceptance, not that a model/tool has executed.
    pub(crate) fn try_remote_user_input(
        &self,
        generation: u64,
        id: &str,
        response: Option<UserInputResponse>,
        check_budget: impl FnOnce() -> std::result::Result<(), String>,
    ) -> std::result::Result<(), String> {
        use futures_util::FutureExt as _;
        let state = self.turn_lifecycle.state.lock();
        if generation == 0
            || state.turn_epoch != generation
            || !state.active
            || state.terminal_closing
            || self.handle.is_cancelled()
        {
            return Err("user_input_stale".into());
        }
        check_budget()?;
        let send = async {
            match response {
                Some(response) => self.handle.submit_user_input(id.to_owned(), response).await,
                None => self.handle.cancel_user_input(id.to_owned()).await,
            }
        };
        send.now_or_never()
            .ok_or_else(|| "user_input_busy".to_owned())?
            .map_err(|_| "user_input_unavailable".to_owned())
    }

    /// 切换 engine 内部 session 状态：替换 messages + 切到 session-specific
    /// workspace。
    ///
    /// C 方案(P-no-disk): 不再传 `system_prompt` — `EngineConfig.instructions`
    /// 是内存 inline,底座 refresh_system_prompt 自动从中重拼 + 完整替换
    /// `{{PINVOU3_WORKSPACE}}` 占位符。原先 sync 时重写 disk + 传 SystemPrompt::Text
    /// 都是 disk-API-限制的副作用,现在彻底走掉。
    pub async fn sync_session(&self, session_id: String, messages: Vec<Message>) -> Result<()> {
        // Round-31 minor 9: aux exclusion parity with the spawn lane's pin
        // (bridge.rs) — a stray aux-id snapshot must not reach a live aux
        // engine through the hydration/align push either; all in-repo
        // writers are aux-guarded, this is the backstop the bridge comment
        // has claimed all along.
        let roots =
            sync_session_workspace_roots(&session_id, |id| self.bridge.session_workspace_roots(id));
        let op = Self::sync_session_op(
            &session_id,
            messages,
            self.bridge.model(),
            self.workspace.clone(),
            // Restore-path keychain backfill (§6): the full roots locked at
            // creation are not lost across session restarts; no snapshot
            // (legacy/temporary sessions) = empty = single root, the base normalizes by cwd.
            roots,
        );
        self.handle.send(op).await?;
        Ok(())
    }

    /// Queue mandatory identity/history in a fresh mailbox before publication.
    /// (fork send 门：发布前冷同步走 try_send，不阻塞不丢令牌；调用点
    /// engine_pool 的 PreparedRuntimeModel 供给链依赖本入口。)
    pub(crate) fn try_sync_new_session(
        &self,
        session_id: String,
        messages: Vec<Message>,
    ) -> Result<()> {
        let roots =
            sync_session_workspace_roots(&session_id, |id| self.bridge.session_workspace_roots(id));
        let op = Self::sync_session_op(
            &session_id,
            messages,
            self.bridge.model(),
            self.workspace.clone(),
            // SyncSession replaces the foundation's roots even immediately
            // after spawn. Carry the same frozen keychain as the awaited sync;
            // an empty legacy/aux snapshot still normalizes to the primary root.
            roots,
        );
        self.handle.try_send(op)
    }

    /// Payload construction for `sync_session` (review #484 round-13 M4 extracted
    /// & pinned): the only channel by which the keychain backfill enters the base —
    /// deleting/altering field names, serde shapes, or the backfill behavior fails
    /// compilation or turns tests red. EngineHandle is not constructible across
    /// crates, so pin at the payload layer; call sites pass the bridge-resolved
    /// snapshot through unchanged.
    pub(crate) fn sync_session_op(
        session_id: &str,
        messages: Vec<Message>,
        model: String,
        workspace: std::path::PathBuf,
        workspace_roots: Vec<std::path::PathBuf>,
    ) -> Op {
        Op::SyncSession {
            session_id: Some(session_id.to_string()),
            messages,
            system_prompt: None,
            system_prompt_override: false,
            model,
            workspace,
            workspace_roots,
            mode: AppMode::Agent,
        }
    }
}

fn sync_session_workspace_roots(
    session_id: &str,
    resolve: impl FnOnce(&str) -> Vec<std::path::PathBuf>,
) -> Vec<std::path::PathBuf> {
    if crate::features::sessions::is_aux_session_id(session_id) {
        Vec::new()
    } else {
        resolve(session_id)
    }
}

fn format_instructions(sources: &[deepseek_tui::prompts::InstructionSource]) -> String {
    use deepseek_tui::prompts::InstructionSource;
    if sources.is_empty() {
        "none".to_string()
    } else {
        sources
            .iter()
            .map(|s| match s {
                InstructionSource::File(p) => p.display().to_string(),
                InstructionSource::Inline { name, .. } => format!("inline:{name}"),
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

/// Per-turn 状态：跟踪本 turn 是否调过 plan 类工具 + 最后一次 snapshot。
/// 底座两层 plan 结构：
///   - `update_plan`         → strategy 层（`plan_snapshot`）
///   - `checklist_write` / `todo_write` → leaf task 层（`todos_snapshot`）
/// 任一调过 + 会话处于 Plan 模式（`SerializableMode::Plan`）→ TurnComplete 时
/// emit `chat:plan_ready`（PlanPhase 已移除，触发判据为 forwarder 的
/// `plan_used && state.mode == Plan`）。
#[derive(Default)]
struct TurnPlanTracker {
    plan_tool_used: bool,
    /// `update_plan` 最近一次结果 JSON：`{ explanation, items: [{step, status}] }`
    /// 上游 `UpdatePlanTool::execute` 返回 "Plan updated: ...\n<json>"，截 \n 后 parse。
    last_plan_snapshot: Option<serde_json::Value>,
    /// `todo_write` / `checklist_write` 最近一次结果 JSON：
    /// `{ items: [{id, content, status}], completion_pct, in_progress_id }`
    /// 上游 `TodoWriteTool::execute` 返回 "Todo list updated (...)\n<json>"。
    last_todos_snapshot: Option<serde_json::Value>,
}

fn tool_call_result_parts(
    result: std::result::Result<
        deepseek_tui::tools::spec::ToolResult,
        deepseek_tui::tools::spec::ToolError,
    >,
) -> (String, bool, Option<serde_json::Value>) {
    match result {
        Ok(result) => (result.content, result.success, result.metadata),
        Err(error) => (format!("{error:#}"), false, None),
    }
}

#[path = "forwarder.rs"]
mod forwarder;
pub(crate) use forwarder::spawn_event_forwarder;

#[cfg(test)]
mod tool_result_projection_tests {
    use super::tool_call_result_parts;

    #[test]
    fn unsuccessful_tool_result_is_not_promoted_to_success() {
        let (output, success, metadata) = tool_call_result_parts(Ok(
            deepseek_tui::tools::spec::ToolResult::error("interrupted"),
        ));
        assert_eq!(output, "interrupted");
        assert!(!success, "chat:tool_end must preserve ToolResult.success");
        assert!(metadata.is_none());
    }
}

#[cfg(test)]
mod turn_lifecycle_tests {
    const TEST_SUBMISSION: &str = "sub-test";
    use super::{
        EmittedTerminal, TranscriptOperation, TurnAdmissionMetadata, TurnBoundCancelAction,
        TurnIdentity, TurnLifecycle, turn_bound_cancel_action,
    };
    use crate::features::sessions::{SerializableMode, SessionModeState};
    use deepseek_tui::models::{ContentBlock, Message};
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn message(role: &str, text: &str) -> Message {
        Message {
            role: role.into(),
            content: vec![ContentBlock::Text {
                text: text.to_string(),
                cache_control: None,
            }],
        }
    }

    fn engine_user(text: &str) -> Message {
        Message {
            role: deepseek_tui::models::Role::User,
            content: vec![
                ContentBlock::Text {
                    text: text.to_string(),
                    cache_control: None,
                },
                ContentBlock::Text {
                    text: "<turn_meta>private</turn_meta>".to_string(),
                    cache_control: None,
                },
            ],
        }
    }

    #[test]
    fn reclaim_and_natural_completion_emit_exactly_once_per_turn() {
        let lifecycle = TurnLifecycle::default();
        let emitted = Cell::new(0_u8);

        assert_eq!(lifecycle.finish_once(|| emitted.set(99)), None);
        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        lifecycle.on_started("turn-1".to_string());
        assert_eq!(
            lifecycle.finish_once(|| emitted.set(emitted.get() + 1)),
            Some(EmittedTerminal {
                turn_id: Some("turn-1".to_string())
            })
        );
        assert_eq!(lifecycle.finish_once(|| emitted.set(99)), None);
        assert_eq!(emitted.get(), 1);

        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        lifecycle.on_started("turn-2".to_string());
        assert!(
            lifecycle
                .finish_once(|| emitted.set(emitted.get() + 1))
                .is_some()
        );
        assert_eq!(emitted.get(), 2);
    }

    #[test]
    fn failed_submission_and_idle_cancel_do_not_fake_a_terminal() {
        let lifecycle = TurnLifecycle::default();
        let activated = lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        lifecycle.on_submission_failed(activated);
        assert_eq!(lifecycle.finish_once(|| panic!("must remain idle")), None);
    }

    #[test]
    fn invalidate_unsubmitted_reservation_returns_true_only_for_reserved_unsubmitted() {
        // 修复 2 的核心依赖：cancel 在 engine 未 spawn（reservation 仍处于
        // reserved 未 submitted 阶段）时调用 invalidate，必须返回 true 让调用方
        // 据此补发 chat:done 终态（否则前端 busy 永不复位）。
        let lifecycle = Arc::new(TurnLifecycle::default());

        // reserve → active=true, submitted=false → invalidate 返回 true。
        // 必须把 reservation 绑定到变量并保持存活到 invalidate 之后，否则 Drop
        // 会先触发 on_reservation_failed 把 active 复位。
        let reservation = lifecycle.reserve().expect("reserve");
        assert!(lifecycle.invalidate_unsubmitted_reservation());
        // invalidate 已收尾，标记 reservation submitted 以免 Drop 二次清理。
        reservation.mark_submitted(None);

        // reserve → on_started_transition（引擎真正接手，设 submitted=true）
        // → invalidate 必须返回 false：engine 已在跑，cancel 应走 cancel_current
        // 路径（TurnComplete 终态），不能再由 invalidate 补发，否则会双发 chat:done。
        let reservation2 = lifecycle.reserve().expect("reserve again");
        assert!(
            lifecycle
                .on_started_transition("turn-submitted".to_string())
                .is_some()
        );
        assert!(!lifecycle.invalidate_unsubmitted_reservation());
        reservation2.mark_submitted(None);
    }

    #[test]
    fn claim_unsubmitted_terminal_blocks_reserve_until_emission_finishes() {
        // 跨轮竞态回归（见 claim_unsubmitted_terminal 的文档注释）：cancel 在
        // engine 未 spawn 时补发 chat:done，必须在「认领 → 发终态」之间关闸，
        // 否则新一轮 reserve 可抢先成功，迟到的 chat:done 会清掉新一轮 busy。
        // 这里直接断言闸门语义：claim 成功后、finish 前 reserve 必须被拒；
        // finish 后（终态已发完）才允许下一轮 reserve。
        let lifecycle = Arc::new(TurnLifecycle::default());

        let reservation = lifecycle.reserve().expect("reserve");
        // claim 成功 = 进入「终态发送中」临界区。
        assert!(lifecycle.claim_unsubmitted_terminal());
        reservation.mark_submitted(None);

        // 关键不变量：终态尚未发完（terminal_closing=true）时，下一轮 reserve
        // 必须失败——否则上一轮迟到的 chat:done 会污染新一轮 busy 状态。
        assert!(
            lifecycle.reserve().is_err(),
            "reserve must be rejected while terminal emission is in flight"
        );

        // 终态发完，闸门重开，下一轮可正常 reserve。
        lifecycle.finish_terminal_emission();
        assert!(lifecycle.reserve().is_ok());

        // 已 submitted 的 turn 不能再被 claim（engine 已接手，走 cancel_current 路径）。
        let reservation2 = lifecycle.reserve().expect("reserve");
        assert!(
            lifecycle
                .on_started_transition("turn-submitted".to_string())
                .is_some()
        );
        assert!(!lifecycle.claim_unsubmitted_terminal());
        reservation2.mark_submitted(None);
    }

    #[test]
    fn reserve_gate_stays_closed_between_claim_and_finish() {
        // M-6 core window: between the claim (terminal_emitted set,
        // terminal_closing closing the gate) and finish_terminal_emission
        // (reopening), the forwarder has several spawn_blocking persistence
        // awaits. Inside this window the gate must still read closed for the
        // target epoch (terminal=false, frontend waits for chat:done);
        // otherwise the frontend would skip the wait and hit
        // session_turn_in_progress on a direct reserve.
        let lifecycle = Arc::new(TurnLifecycle::default());
        let reservation = lifecycle.reserve().expect("reserve");
        let epoch = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.mark_reservation_submitted(
            reservation.reservation_id,
            Some(TEST_SUBMISSION.to_string()),
        );
        reservation.mark_submitted(None);

        // Running turn: gate closed.
        assert!(!lifecycle.is_reserve_gate_open_for(Some(epoch)));

        // Claim set but finish not yet run (simulating the persistence
        // await window): gate still closed.
        assert!(lifecycle.claim_terminal().is_some());
        assert!(
            !lifecycle.is_reserve_gate_open_for(Some(epoch)),
            "claimed but not finished: gate must still be closed for the target epoch"
        );

        // finish reopens the gate (in the authoritative path chat:done and
        // the reopening share one synchronous block, finish before emit) ⇒
        // observing an open gate means chat:done was already emitted;
        // terminal=true is safe.
        lifecycle.finish_terminal_emission();
        assert!(lifecycle.is_reserve_gate_open_for(Some(epoch)));
    }

    #[test]
    fn reserve_gate_open_for_superseded_epoch_once_new_turn_reserved() {
        // M-6 epoch-mismatch case: a new turn's reserve can only succeed
        // after the old turn's finish_terminal_emission reopened the gate, so
        // "new turn active with epoch != target" implies the target turn's
        // terminal finished closing; terminal=true is both safe and mandatory
        // (otherwise the frontend waits for an already emitted-and-missed
        // chat:done until timeout, then hits the new turn's reserve).
        let lifecycle = Arc::new(TurnLifecycle::default());
        let reservation = lifecycle.reserve().expect("reserve");
        let old_epoch = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.mark_reservation_submitted(
            reservation.reservation_id,
            Some(TEST_SUBMISSION.to_string()),
        );
        reservation.mark_submitted(None);

        // Old turn's terminal fully closed (claim → finish, i.e. chat:done
        // already emitted).
        assert!(lifecycle.claim_terminal().is_some());
        lifecycle.finish_terminal_emission();

        // New turn reserved successfully (only possible after the old turn
        // reopened the gate).
        let reservation2 = lifecycle.reserve().expect("new reserve");
        let new_epoch = lifecycle.current_turn_generation().expect("new epoch");
        assert_ne!(new_epoch, old_epoch);
        assert!(
            lifecycle.is_reserve_gate_open_for(Some(old_epoch)),
            "new epoch active implies the old turn terminal fully closed"
        );
        // The gate for the new turn's own epoch is still closed (the new
        // turn is running, terminal not yet closed).
        assert!(!lifecycle.is_reserve_gate_open_for(Some(new_epoch)));
        reservation2.mark_submitted(None);
    }

    #[test]
    fn reserve_gate_is_open_when_idle() {
        // Idle (no running turn, no terminal-closing critical section) ⇒
        // gate open: either the old turn's chat:done was already emitted, or
        // that turn never had a terminal event to wait for (the invalidate
        // silent-reclaim path); the frontend need not wait in either case.
        let lifecycle = TurnLifecycle::default();
        assert!(lifecycle.is_reserve_gate_open_for(None));
        assert!(lifecycle.is_reserve_gate_open_for(Some(1)));
    }

    #[test]
    fn arm_pending_cancel_requires_submitted_reservation() {
        // 空闲 engine + 未提交 reservation 窗口的回归：会话保留上一轮的空闲
        // engine 时，cancel 第二阶段若按「engine 是否存在」分流会错误走 pending
        // 分支。arm_pending_cancel 必须显式要求 submitted——只有消息确实已入队
        // engine、需要防 reset_cancel_token 覆盖时才 arm；未提交 reservation 应由
        // cancel goes through the unsubmitted-claim terminal path (emit_unsubmitted_interrupted_terminal_for_epoch)
        // which immediately emits chat:done to invalidate it, instead of hanging it as pending.
        let lifecycle = Arc::new(TurnLifecycle::default());

        // reserve 后 active=true 但 submitted=false → arm 不得置位。
        let reservation = lifecycle.reserve().expect("reserve");
        let epoch = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "must not arm pending_cancel for an unsubmitted reservation"
        );

        // 走真实 send 路径：handle.send 成功后 mark_submitted → submitted=true。
        lifecycle.mark_reservation_submitted(
            reservation.reservation_id,
            Some(TEST_SUBMISSION.to_string()),
        );
        // 已 submitted + active + turn_id=None（TurnStarted 未抵达）→ arm 置位。
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_some(),
            "pending_cancel must be armed after submission, before TurnStarted"
        );
        // 消费 reservation 避免 Drop 副作用。
        reservation.mark_submitted(None);
    }

    #[test]
    fn claim_unsubmitted_terminal_invalidates_reservation() {
        // 修复的核心闭环：空闲 engine 存在时，cancel 对未提交 reservation 走认领
        // 终态路径，认领后该 reservation 必须失效——后续 send 的 ensure_active
        // 失败、消息不再提交给 engine，前端 busy 因补发的 chat:done 复位。
        let lifecycle = Arc::new(TurnLifecycle::default());
        let reservation = lifecycle.reserve().expect("reserve");
        assert!(reservation.ensure_active().is_ok());

        assert!(lifecycle.claim_unsubmitted_terminal());
        assert!(reservation.ensure_active().is_err());
        assert!(
            lifecycle.reserve().is_err(),
            "terminal emission must keep admission closed"
        );
        // 防 Drop 二次清理：claim 已收尾，标记 submitted 阻止 on_reservation_failed。
        reservation.mark_submitted(None);

        lifecycle.finish_terminal_emission();
        assert!(lifecycle.reserve().is_ok());
    }

    #[test]
    fn pending_cancel_is_armed_only_before_turn_started_and_consumed_once() {
        // reset_cancel_token 竞态修复的核心不变量：
        // 1. arm 仅在「active、已 submitted、且 turn_id=None（TurnStarted 未抵达）」
        //    时置标记（submitted 前置见 arm_pending_cancel_requires_submitted_reservation）；
        // 2. take 原子取出并清除（防跨轮泄漏）；
        // 3. 已 started 的 turn 不 arm（cancel_current 直接命中活跃 token）。
        let lifecycle = Arc::new(TurnLifecycle::default());

        // --- 场景 A：submit 后、TurnStarted 前 arm → take 返回 Some ---
        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        let epoch_a = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch_a,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_some(),
            "pending_cancel must be armed before TurnStarted"
        );
        // take 已消费，再次取返回 None。
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "pending_cancel must be consumed exactly once"
        );

        // --- 场景 B：TurnStarted 后 arm → 不置标记 ---
        lifecycle.on_started("turn-1".to_string());
        let epoch_b = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch_b,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "must not arm pending_cancel after TurnStarted"
        );

        // 清理：结束当前 turn。
        assert!(lifecycle.finish_once(|| {}).is_some());
    }

    #[test]
    fn pending_cancel_armed_without_submission_id_is_never_consumed() {
        // Pins the None-arm trap: a replay armed with a None submission id
        // is consumable by no echo at all — not even a None echo (otherwise
        // the #254 self-start overtake window would reopen). Every
        // host-submitted path mints an id today, so the state is
        // unreachable; if a future path ever stops minting, the arming-site
        // warning fires loudly. This test locks the degraded behavior in:
        // the stop no longer mis-fires (no token is fired), it just goes
        // undelivered.
        let lifecycle = Arc::new(TurnLifecycle::default());
        lifecycle.on_submitted(None);
        let epoch = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );
        assert!(
            lifecycle.take_pending_cancel(None).is_none(),
            "a None-armed replay must never be consumed, not even by a None echo"
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some("sub-other-turn"))
                .is_none(),
            "a None-armed replay must not match a foreign echo"
        );
        // Wrap up: end the current turn (a leftover pending is cleared
        // wholesale by reserve, so it never dangles).
        assert!(lifecycle.finish_once(|| {}).is_some());
    }

    #[test]
    fn arm_pending_cancel_reports_epoch_mismatch_and_arms_current() {
        // reviewer 点 6 的原子边界：arm 在 state 锁内校验 turn_epoch == epoch。
        // 轮次已切换 → 返回 false 且不置 pending（调用方必须跳过取消副作用）；
        // epoch 匹配 → 返回 true 并正常 arm（submitted 未 started 时置 pending）。
        let lifecycle = Arc::new(TurnLifecycle::default());

        // turn1：on_submitted 激活（active+submitted+epoch=1，turn_id=None）。
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        let target = lifecycle
            .current_turn_generation()
            .expect("turn1 active epoch");

        // 轮次切换：turn1 终态 → turn2 reserve + 提交（epoch=2）。
        assert!(lifecycle.finish_once(|| {}).is_some());
        let reservation2 = lifecycle.reserve().expect("turn2 reserve");
        lifecycle.mark_reservation_submitted(
            reservation2.reservation_id,
            Some(TEST_SUBMISSION.to_string()),
        );
        let epoch2 = lifecycle
            .current_turn_generation()
            .expect("turn2 active epoch");
        assert_eq!(epoch2, target + 1, "turn2 must bump the epoch past target");

        // stale target：拒绝 + pending 不落到新轮。
        assert!(!lifecycle.arm_pending_cancel_and_cancel(
            target,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {}
        ));
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "rejected arm must not set pending on the new turn"
        );

        // 当前 epoch：接受 + pending 置位（turn2 仍 submitted 未 started）。
        assert!(lifecycle.arm_pending_cancel_and_cancel(
            epoch2,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {}
        ));
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_some(),
            "accepted arm must set pending for the current turn"
        );

        // 防 Drop 副作用。
        reservation2.mark_submitted(None);
    }

    #[test]
    fn generation_guard_holds_state_lock_and_rejects_a_successor() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let old = lifecycle.reserve().unwrap();
        let old_generation = old.generation();
        assert_eq!(
            lifecycle.with_active_generation(old_generation, || {
                assert!(lifecycle.state.try_lock().is_none());
                "captured under lock"
            }),
            Some("captured under lock")
        );
        drop(old);
        let successor = lifecycle.reserve().unwrap();
        assert!(
            lifecycle
                .with_active_generation(old_generation, || panic!("must not cancel new scope"))
                .is_none()
        );
        assert!(successor.ensure_active().is_ok());
    }

    #[test]
    fn arm_pending_cancel_and_cancel_holds_state_lock_through_cancel() {
        // reviewer 点 8 的确定性回归：epoch 校验/arm 与取消副作用必须在同一
        // lifecycle state 锁临界区内原子完成。若 arm 后释放锁、再单独执行
        // cancel_current，两条同步调用之间没有 await 也不构成原子性保证——
        // 另一 worker 可在该窗口内收口旧轮、reserve/发送新轮并
        // reset_cancel_token，恢复后旧 cancel 命中新轮活跃 token。
        //
        // 编排：cancel 闭包（持锁）进入后阻塞，期间另一线程尝试 reserve——
        // 必须被 state 锁挡住；放行 cancel 后 reserve 才得以完成。若实现把
        // cancel 放在锁外，reserve 会在 cancel 完成前成功，断言失败。
        let lifecycle = Arc::new(TurnLifecycle::default());
        // turn1：on_submitted 激活（active+submitted+epoch=1），cancel 目标轮。
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        let target = lifecycle.current_turn_generation().expect("turn1 epoch");

        let (entered_tx, entered_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();

        // cancel 线程：arm_pending_cancel_and_cancel 持锁执行 cancel 闭包，
        // 闭包通知「已进入临界区」后阻塞，模拟取消副作用执行中。
        let lc_for_cancel = lifecycle.clone();
        let cancel_thread = std::thread::spawn(move || {
            let ok = lc_for_cancel.arm_pending_cancel_and_cancel(
                target,
                deepseek_tui::core::engine::CancelMode::StopDropInbox,
                |_identity: Option<TurnIdentity>| {
                    entered_tx.send(()).expect("entered");
                    release_rx.recv().expect("release");
                },
            );
            assert!(ok, "epoch must match when the cancel side effect runs");
        });

        // 等 cancel 进入临界区（已持 state 锁）。
        entered_rx.recv().expect("cancel entered");

        // 另一 worker 尝试 reserve 新轮：应被 state 锁阻塞，直到 cancel 完成。
        let (reserve_done_tx, reserve_done_rx) = std::sync::mpsc::channel::<()>();
        let lc_for_reserve = lifecycle.clone();
        let reserve_thread = std::thread::spawn(move || {
            let _ = lc_for_reserve.reserve();
            reserve_done_tx.send(()).expect("reserve done");
        });

        // 确定性断言：cancel 持锁期间 reserve 不能完成。
        assert!(
            reserve_done_rx
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err(),
            "reserve must be blocked while the cancel side effect holds the state lock"
        );

        // 放行 cancel → reserve 随后完成。
        release_tx.send(()).expect("release cancel");
        cancel_thread.join().expect("cancel thread joins");
        reserve_thread.join().expect("reserve thread joins");
        assert!(
            reserve_done_rx
                .recv_timeout(std::time::Duration::from_secs(1))
                .is_ok(),
            "reserve must complete after the cancel side effect releases the state lock"
        );
    }

    #[test]
    fn arm_pending_cancel_and_cancel_skips_cancel_on_stale_epoch() {
        // reviewer 点 6 + 8：epoch 不匹配（轮次已切换）时，cancel 闭包不得
        // 执行——stale 的取消不能落到新轮已 reset_cancel_token 的活跃 token 上。
        let lifecycle = Arc::new(TurnLifecycle::default());
        // turn1：on_submitted 激活（epoch=1）。
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        let target = lifecycle.current_turn_generation().expect("turn1 epoch");

        // 轮次切换：turn1 终态 → turn2 reserve + 提交（epoch=2）。
        assert!(lifecycle.finish_once(|| {}).is_some());
        let reservation2 = lifecycle.reserve().expect("turn2 reserve");
        lifecycle.mark_reservation_submitted(
            reservation2.reservation_id,
            Some(TEST_SUBMISSION.to_string()),
        );
        let epoch2 = lifecycle
            .current_turn_generation()
            .expect("turn2 active epoch");
        assert_eq!(epoch2, target + 1, "turn2 must bump the epoch past target");

        // 用发起时快照 target 组合 arm+cancel：epoch 不匹配 → 返回 false 且
        // cancel 闭包不执行（若误执行，探针会置位）。
        let cancel_ran = Arc::new(AtomicBool::new(false));
        let probe = cancel_ran.clone();
        assert!(
            !lifecycle.arm_pending_cancel_and_cancel(
                target,
                deepseek_tui::core::engine::CancelMode::StopDropInbox,
                move |_identity: Option<TurnIdentity>| {
                    probe.store(true, Ordering::Release);
                }
            ),
            "stale epoch must be rejected and the cancel closure skipped"
        );
        assert!(
            !cancel_ran.load(Ordering::Acquire),
            "cancel closure must not run when the epoch no longer matches"
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "stale cancel must not bind pending to the new turn"
        );

        // 防 Drop 副作用。
        reservation2.mark_submitted(None);
    }

    #[test]
    fn arm_pending_cancel_and_cancel_skips_cancel_when_idle_epoch_zero() {
        // G2/epoch-0 哨兵守卫：fresh 会话（从未有过 turn，turn_epoch==0）时
        // 发起 cancel，调用方以 target.unwrap_or(0) 传入 0，`turn_epoch != 0`
        // 校验会通过（0 == 0）。若 engine 已为「即将启动的定时轮」在场
        // （run_scheduled_turn 的 spawn→submit 窗口），执行 cancel 闭包会命中
        // 该新 token，取消信号与 reset_cancel_token 竞速、结果不确定。
        // idle 守卫必须跳过取消闭包（返回 true 但不执行），且不 arm pending。
        let lifecycle = Arc::new(TurnLifecycle::default());
        // fresh 会话：Default 的 TurnLifecycleState.turn_epoch == 0、active == false。
        assert_eq!(
            lifecycle.current_turn_generation(),
            None,
            "idle fresh session"
        );

        let cancel_ran = Arc::new(AtomicBool::new(false));
        let probe = cancel_ran.clone();
        // target=None 时调用方以 0 哨兵传入；epoch 匹配（0==0）但 idle →
        // 不执行 cancel 闭包、返回 true（调用方按 armed 路径继续，只清遗留
        // 子代理，不误伤尚未启动的定时轮）。
        assert!(
            lifecycle.arm_pending_cancel_and_cancel(
                0,
                deepseek_tui::core::engine::CancelMode::StopDropInbox,
                move |_identity: Option<TurnIdentity>| {
                    probe.store(true, Ordering::Release);
                }
            ),
            "idle must report success so the caller can continue (cascade only)"
        );
        assert!(
            !cancel_ran.load(Ordering::Acquire),
            "cancel closure must not run on an idle fresh session (epoch-0 sentinel)"
        );
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "idle must not arm pending_cancel"
        );
    }

    #[test]
    fn arm_pending_cancel_and_cancel_passes_the_same_lock_identity_to_the_closure() {
        // issue #254 review round: the turn-bound dispatch must see the
        // identity of the turn that holds the state lock at dispatch time —
        // not a snapshot taken earlier outside the lock (a `TurnStarted`
        // that lands between an outer snapshot and the closure would be
        // missed by an Unbound verdict and the stop would be lost). The
        // closure receives the same-lock identity in every lifecycle state.
        let lifecycle = Arc::new(TurnLifecycle::default());

        // Reserved + submitted, TurnStarted not yet observed: the closure
        // sees (epoch, None, not closing) — the Unbound verdict whose
        // pending replay is armed in the same critical section.
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        let epoch = lifecycle.current_turn_generation().expect("active epoch");
        let mut seen: Option<TurnIdentity> = None;
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |identity| seen = identity,
        );
        let unbound = seen.expect("identity passed to the closure");
        assert_eq!(unbound.epoch, epoch);
        assert_eq!(
            unbound.turn_id, None,
            "reserved turn has not observed TurnStarted"
        );
        assert!(!unbound.closing, "reserved-but-unstarted is not closing");

        // TurnStarted observed: the same epoch now carries the turn id, so
        // the dispatch binds the cancel to that id instead of relying on the
        // stale outer view.
        lifecycle.on_started("turn-1".to_string());
        let mut started_seen: Option<TurnIdentity> = None;
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |identity| started_seen = identity,
        );
        let started = started_seen.expect("identity passed to the closure");
        assert_eq!(started.epoch, epoch, "TurnStarted keeps the reserved epoch");
        assert_eq!(started.turn_id.as_deref(), Some("turn-1"));
        assert!(!started.closing);

        // Terminal closing: the claim took the turn id into the terminal
        // payload; the closing bit is what keeps this shape distinguishable
        // from reserved-but-unstarted — both must never fire a token
        // (issue #254).
        lifecycle.claim_terminal().expect("claim terminal");
        let mut closing_seen: Option<TurnIdentity> = None;
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |identity| closing_seen = identity,
        );
        let closing = closing_seen.expect("identity passed to the closure");
        assert_eq!(closing.epoch, epoch);
        assert_eq!(
            closing.turn_id, None,
            "terminal claim takes the turn_id into the terminal payload"
        );
        assert!(
            closing.closing,
            "terminal closing must carry the discriminator"
        );
    }

    #[test]
    fn turn_bound_cancel_action_covers_every_identity_interleaving() {
        // issue #254 verdict exhaustion: identity → cancel closure action.
        // Slot names the target turn: turn-bound cancel.
        assert_eq!(
            turn_bound_cancel_action(Some(&TurnIdentity {
                epoch: 3,
                turn_id: Some("turn-3".to_string()),
                closing: false,
            })),
            TurnBoundCancelAction::BoundTurn("turn-3".to_string()),
        );
        // Reserved but unstarted (submit→TurnStarted window): never fire —
        // the slot can already hold a self-started follow-up turn's live
        // token when the forwarder is delayed; the stop publishes its
        // disposition and the turn-bound pending_cancel replay carries the
        // cancel.
        assert_eq!(
            turn_bound_cancel_action(Some(&TurnIdentity {
                epoch: 3,
                turn_id: None,
                closing: false,
            })),
            TurnBoundCancelAction::Unbound,
        );
        // Terminal closing: disposition only, never fire — the slot can hold
        // a self-started follow-up turn's live token (#254 residual shape).
        assert_eq!(
            turn_bound_cancel_action(Some(&TurnIdentity {
                epoch: 3,
                turn_id: None,
                closing: true,
            })),
            TurnBoundCancelAction::DispositionOnly,
        );
        // Defensive None (the closure only runs under active||closing, so
        // this is unreachable in production): same as closing — prefer not
        // firing.
        assert_eq!(
            turn_bound_cancel_action(None),
            TurnBoundCancelAction::DispositionOnly,
        );
    }

    #[test]
    fn claim_unsubmitted_terminal_for_epoch_rejects_stale_target() {
        // reviewer 点 7 的原子边界：未提交认领必须在 state 锁内与
        // turn_epoch == target 同时校验。generation 检查与认领分离时，
        // reserve_turn（不取 turn_lock）可在两者之间完成切轮，无 epoch 校验
        // 的认领会把新轮 reservation 误认领为 Interrupted、清掉新轮 busy。
        let lifecycle = Arc::new(TurnLifecycle::default());

        // turn1：reserve 未提交（epoch=1），cancel 阶段二走认领路径。
        let reservation1 = lifecycle.reserve().expect("turn1 reserve");
        let target = lifecycle
            .current_turn_generation()
            .expect("turn1 active epoch");
        assert_eq!(target, 1);

        // 模拟「generation 检查通过后、认领前」另一 worker 切轮：
        // turn1 终态（未提交认领路径）→ turn2 reserve（epoch=2，未提交）。
        assert!(lifecycle.finish_unsubmitted_once());
        let reservation2 = lifecycle.reserve().expect("turn2 reserve");
        assert_eq!(
            lifecycle.current_turn_generation(),
            Some(target + 1),
            "turn2 must bump the epoch past target"
        );

        // stale target 认领被拒：返回 false 且无副作用，turn2 完好。
        assert!(
            !lifecycle.claim_unsubmitted_terminal_for_epoch(target),
            "claim with a stale target must no-op"
        );
        assert!(
            reservation2.ensure_active().is_ok(),
            "new turn unsubmitted reservation must survive a stale claim"
        );

        // 当前 epoch 认领成功：原子校验通过后正常认领，turn2 被失效。
        assert!(lifecycle.claim_unsubmitted_terminal_for_epoch(target + 1));
        assert!(
            reservation2.ensure_active().is_err(),
            "claimed reservation must be invalidated"
        );
        lifecycle.finish_terminal_emission();

        // 防 Drop 副作用：turn1/turn2 均已认领终态（reservation 幂等）。
        drop(reservation1);
        drop(reservation2);
    }

    /// 未提交认领必须收口 timing 注册（round-2 评审）：被认领的轮次从未提交给
    /// engine，没有 forwarder 替它写终态，不收口则注册表残留死条目——晚到的
    /// 查看方会把这个已被打断的轮次徽成「处理中」。落盘形态是 send_error（前端
    /// 不投影），不能是可见的 Interrupted：这条消息没有进会话记录，可见终态
    /// 会在重载后的查看方上按位置错配到前一轮。stale epoch 的认领不碰 timing。
    #[test]
    fn claiming_an_unsubmitted_turn_releases_its_timing_entry_as_send_error() {
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-unsubmitted-claim-timing-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        use crate::features::assistant::timing;
        let sid = "unsubmitted-claim-releases-timing";
        let lifecycle = Arc::new(TurnLifecycle::default());

        // 已登记、尚未提交的轮次：start_turn 已跑，发送方还卡在提交之前。
        let reservation = lifecycle.reserve().expect("reserve");
        let target = lifecycle.current_turn_generation().expect("active epoch");
        timing::start_turn(sid);
        assert!(
            timing::has_active_turn(sid),
            "precondition: turn registered"
        );

        // stale epoch：整体 no-op，timing 不受影响。
        assert!(!lifecycle.claim_unsubmitted_and_release_timing(sid, target + 1));
        assert!(
            timing::has_active_turn(sid),
            "a stale claim must not release timing"
        );
        assert_eq!(
            timing::read_timeline(sid).unwrap().len(),
            1,
            "a stale claim must not write a terminal"
        );

        assert!(lifecycle.claim_unsubmitted_and_release_timing(sid, target));
        assert!(
            !timing::has_active_turn(sid),
            "the claim must release the timing entry: no forwarder will finish this turn"
        );
        let timeline = timing::read_timeline(sid).unwrap();
        assert_eq!(timeline.len(), 2);
        assert_eq!(timeline[1].event, "assistant_done");
        assert_eq!(
            timeline[1].turn_id, timeline[0].turn_id,
            "the terminal must pair with the claimed turn"
        );
        assert_eq!(
            timeline[1].status.as_deref(),
            Some("send_error"),
            "an unsubmitted message has no visible Turn: its terminal must stay hidden"
        );

        // 发送方若还在跑，它稍后的收口落在空队列上：不再写第二条终态。
        timing::finish_turn(sid, "send_error", Some("reservation reclaimed"));
        assert_eq!(timing::read_timeline(sid).unwrap().len(), 2);

        lifecycle.finish_terminal_emission();
        drop(reservation);

        let _ = std::fs::remove_dir_all(tmp);
    }

    /// 生产入口的时序本身（round-3 评审补钉）：认领 → 收口 timing → 先重开
    /// 闸门 → 再发终态。此前只有收口 seam 有用例，入口改回「只认领、不收口」
    /// 全套照绿。两步顺序都是用户可见的：终态先于收口落盘，前端收到
    /// chat:done 后的重读会漏掉终态；终态先于闸门重开发出，interruptAndSend
    /// 会撞上 session_turn_in_progress。
    #[test]
    fn unsubmitted_terminal_is_emitted_after_the_timing_release_and_the_gate_reopen() {
        let (_env_guard, _env_restore) =
            crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-unsubmitted-terminal-order-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: ENV_LOCK held via _env_guard.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };

        use crate::features::assistant::timing;
        let sid = "unsubmitted-terminal-order";
        let lifecycle = Arc::new(TurnLifecycle::default());
        let reservation = lifecycle.reserve().expect("reserve");
        let target = lifecycle.current_turn_generation().expect("active epoch");
        timing::start_turn(sid);
        let mut emitted = Vec::new();
        let mut gate_open_at_emit = None;

        // stale epoch：整体 no-op——timing 不动、闸门仍关、不发终态。
        assert!(
            !lifecycle.finish_unsubmitted_with(sid, target + 1, || {
                gate_open_at_emit = Some(lifecycle.is_reserve_gate_open_for(Some(target + 1)));
                emitted.push("chat:done".to_string());
            }),
            "a stale claim must be a no-op"
        );
        assert!(
            timing::has_active_turn(sid),
            "a stale claim must leave the timing entry alone"
        );
        assert_eq!(
            timing::read_timeline(sid).unwrap().len(),
            1,
            "a stale claim must not write a terminal"
        );
        assert!(
            !lifecycle.is_reserve_gate_open_for(Some(target)),
            "a stale claim must leave the gate held"
        );
        assert!(
            emitted.is_empty() && gate_open_at_emit.is_none(),
            "a stale claim must emit nothing"
        );

        assert!(lifecycle.finish_unsubmitted_with(sid, target, || {
            // 终态发出这一刻：前端收到 chat:done 就重读权威时间线,并可能紧接
            // 着发下一轮（interruptAndSend）。
            gate_open_at_emit = Some(lifecycle.is_reserve_gate_open_for(Some(target)));
            let on_disk = timing::read_timeline(sid).unwrap();
            emitted.push(
                on_disk
                    .last()
                    .and_then(|event| event.status.clone())
                    .unwrap_or_else(|| "no terminal on disk".to_string()),
            );
        }));
        assert_eq!(
            emitted,
            ["send_error"],
            "the timing terminal must be on disk before the terminal event goes out"
        );
        assert_eq!(
            gate_open_at_emit,
            Some(true),
            "Emit-last: the reserve gate must be open before chat:done is emitted"
        );
        assert!(!timing::has_active_turn(sid));

        // 已认领过：再次收口是 no-op，不补发第二个终态。
        assert!(
            !lifecycle
                .finish_unsubmitted_with(sid, target, || { emitted.push("again".to_string()) })
        );
        assert_eq!(emitted, ["send_error"]);

        drop(reservation);
        let _ = std::fs::remove_dir_all(tmp);
    }

    #[test]
    fn pending_cancel_survives_until_turn_started_consumes_it() {
        // 端到端时序模拟：cancel 在 submit 后、TurnStarted 前 arm →
        // TurnStarted 抵达时 take 消费标记并触发重新 cancel。
        let lifecycle = Arc::new(TurnLifecycle::default());

        // submit（op 入队，turn_lock 已释放，但 Engine 尚未 dequeue）。
        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));

        // cancel 路径：arm_pending_cancel（turn_id 仍为 None → 置标记）。
        let epoch = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );

        // Engine 执行 reset_cancel_token + 发 TurnStarted → 转发器先
        // on_started_transition（设 turn_id），再 take_pending_cancel。
        // 同一轮内 on_started 不 bump epoch（active 已 true），take 仍匹配。
        lifecycle.on_started("turn-reset".to_string());
        let pending = lifecycle.take_pending_cancel(Some(TEST_SUBMISSION));
        assert!(
            pending.is_some(),
            "pending_cancel must survive until TurnStarted consumes it"
        );

        // 消费后标记清除，下一轮不受影响。
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none()
        );
        assert!(lifecycle.finish_once(|| {}).is_some());
    }

    #[test]
    fn pending_cancel_round_trips_steering_mode_for_replay() {
        // Disposition-mode regression for the replay path: a pending_cancel
        // armed by ⚡ with InterruptKeepInbox must take the same mode back out
        // on the forwarder — a replay degrading into the mode-less cancel()
        // (hard-coded StopDropInbox) would make an interrupt in the
        // submit→TurnStarted window wrongly clear un-injected queued steers
        // (PR #308 fifth review round MAJOR).
        let lifecycle = Arc::new(TurnLifecycle::default());
        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        let epoch = lifecycle.current_turn_generation().expect("active epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch,
            deepseek_tui::core::engine::CancelMode::InterruptKeepInbox,
            |_identity: Option<TurnIdentity>| {},
        );
        lifecycle.on_started("turn-zap".to_string());
        assert_eq!(
            lifecycle.take_pending_cancel(Some(TEST_SUBMISSION)),
            Some((
                epoch,
                deepseek_tui::core::engine::CancelMode::InterruptKeepInbox
            )),
            "pending_cancel replay must carry the arming-time CancelMode, not a hardcoded stop-drop"
        );
        assert!(lifecycle.finish_once(|| {}).is_some());
    }

    #[test]
    fn turn_epoch_advances_on_every_admission_path_and_survives_terminal() {
        // turn_epoch 是 cancel generation 的身份来源，必须在三个 active 入口
        // （reserve / on_submitted / on_started_transition newly_active）都单调
        // 自增，且与 is_active() 同口径：终态发送临界区（terminal_closing）内
        // 仍是本轮 epoch，finish 后才回 None。
        let lifecycle = Arc::new(TurnLifecycle::default());

        // 空闲 → None。
        assert_eq!(lifecycle.current_turn_generation(), None);

        // reserve 推进到 epoch=1（reserve 后未 submitted，走未提交认领终态）。
        let reservation = lifecycle.reserve().expect("reserve");
        assert_eq!(lifecycle.current_turn_generation(), Some(1));

        // 结束本轮（claim_unsubmitted 进入 terminal_closing 临界区，epoch 仍是 1）。
        // claim 成功后 reservation 失效（ensure_active 失败），无需 mark_submitted。
        assert!(lifecycle.claim_unsubmitted_terminal());
        assert_eq!(
            lifecycle.current_turn_generation(),
            Some(1),
            "terminal_closing 临界区内 generation 仍是本轮 epoch"
        );
        // finish 释放闸门后回到空闲 → None。
        lifecycle.finish_terminal_emission();
        drop(reservation);
        assert_eq!(lifecycle.current_turn_generation(), None);

        // finish 释放闸门后回到空闲 → None。
        assert_eq!(lifecycle.current_turn_generation(), None);

        // on_submitted（定时任务路径，非 reservation）推进到 epoch=2。
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        assert_eq!(lifecycle.current_turn_generation(), Some(2));
        assert!(lifecycle.finish_once(|| {}).is_some());

        // on_started_transition 从 idle 激活（newly_active 分支）推进到 epoch=3。
        assert!(
            lifecycle
                .on_started_transition("turn-stale".to_string())
                .is_some()
        );
        assert_eq!(lifecycle.current_turn_generation(), Some(3));
        assert!(lifecycle.finish_once(|| {}).is_some());
    }

    #[test]
    fn pending_cancel_tied_to_epoch_is_dropped_after_turn_change() {
        // Core regression for reviewer point 4: concurrent cancel request
        // C2 armed pending_cancel on the old turn and resumes onto what has
        // become a new turn. The take below passes the stale arm's own
        // token — the exact-echo gate alone would still match it, so the
        // None outcome comes solely from reserve()'s wholesale clear of the
        // stale pending_cancel: no consumption, no replay.
        let lifecycle = Arc::new(TurnLifecycle::default());

        // 旧轮：submit（epoch=1），arm pending_cancel 绑定到 epoch=1。
        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        let epoch_old = lifecycle.current_turn_generation().expect("old epoch");
        lifecycle.arm_pending_cancel_and_cancel(
            epoch_old,
            deepseek_tui::core::engine::CancelMode::StopDropInbox,
            |_identity: Option<TurnIdentity>| {},
        );

        // 结束旧轮，新一轮 reserve（epoch=2）。
        assert!(lifecycle.finish_once(|| {}).is_some());
        let _reservation = lifecycle.reserve().expect("new turn");
        let epoch_new = lifecycle.current_turn_generation().expect("new epoch");
        assert_ne!(epoch_old, epoch_new);

        // After the new turn's TurnStarted, the forwarder takes
        // pending_cancel by echo token: reserve() has already wholesale-
        // cleared C2's stale pending, so no cancel is replayed.
        assert!(
            lifecycle
                .take_pending_cancel(Some(TEST_SUBMISSION))
                .is_none(),
            "stale pending_cancel bound to a previous epoch must be dropped, not replayed onto the new turn"
        );
    }

    #[test]
    fn concurrent_submission_is_rejected_until_the_active_turn_finishes() {
        let lifecycle = TurnLifecycle::default();
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        assert!(!lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
        assert!(lifecycle.finish_once(|| {}).is_some());
        assert!(lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string())));
    }

    #[test]
    fn terminal_side_effects_run_only_for_the_path_that_claimed_the_turn() {
        let lifecycle = TurnLifecycle::default();
        let effects = Cell::new(0_u8);
        lifecycle.on_submitted(Some(TEST_SUBMISSION.to_string()));
        lifecycle.on_started("turn-claim".to_string());

        if lifecycle.claim_terminal().is_some() {
            effects.set(effects.get() + 1);
        }
        if lifecycle.claim_terminal().is_some() {
            effects.set(effects.get() + 10);
        }

        assert_eq!(effects.get(), 1);
    }

    #[test]
    fn concurrent_rejection_happens_before_one_shot_state_is_consumed() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let first = lifecycle.reserve().expect("first admission");
        let mut one_shot = Some("skill body".to_string());

        let rejected = lifecycle.reserve();
        assert!(
            rejected
                .as_ref()
                .is_err_and(|error| error.to_string().contains("session_turn_in_progress"))
        );
        assert_eq!(one_shot.as_deref(), Some("skill body"));

        let consumed_after_admission = one_shot.take();
        assert_eq!(consumed_after_admission.as_deref(), Some("skill body"));
        drop(first);
        assert!(lifecycle.reserve().is_ok(), "drop restores admission");
    }

    #[test]
    fn real_turn_started_claims_admission_and_preserves_the_rule_if_command_lags() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let mut reservation = lifecycle.reserve().expect("reserve");
        reservation.set_base_transcript_revision("revision-before".to_string());
        reservation
            .set_transcript_with_baseline(
                TranscriptOperation::Append,
                message("user", "visible prompt"),
                "revision-before".to_string(),
            )
            .expect("display transcript");
        reservation
            .prepare_actual_user_content("<private>injected</private>".to_string())
            .expect("actual prompt");

        // The engine can publish TurnStarted before EngineHandle::send returns
        // to the command future. That event is authoritative submission.
        let started = lifecycle
            .on_started_transition("turn-fast".to_string())
            .expect("started transition");
        let payload = started
            .admission
            .expect("admission")
            .user_payload("session-1");
        assert_eq!(payload["content"], "visible prompt");
        assert_eq!(payload["operation"], "append");
        assert_eq!(payload["base_transcript_revision"], "revision-before");

        // Simulate cancellation of the command future before its local guard
        // can call mark_submitted. The forwarder-owned rule must survive.
        drop(reservation);
        let (sanitized, matched) =
            lifecycle.sanitize_messages(vec![engine_user("<private>injected</private>")]);
        assert!(matched);
        assert_eq!(sanitized, vec![message("user", "visible prompt")]);
        assert!(lifecycle.claim_terminal().is_some());
    }

    #[test]
    fn reclaim_preserves_unsubmitted_reservation_across_engine_removal() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let mut reservation = lifecycle.reserve().expect("reserve");
        reservation
            .set_transcript(
                TranscriptOperation::Append,
                message("user", "never submitted"),
            )
            .expect("display transcript");
        reservation
            .prepare_actual_user_content("private unsent prompt".to_string())
            .expect("actual prompt");

        // 引擎回收（idle reap / 模型变更重建）不得认领终态，也不得作废未提交
        // reservation：lifecycle 是 session 级，发送方会在重建后的引擎上提交。
        assert!(lifecycle.claim_reclaimed_transition().is_none());
        assert_eq!(lifecycle.claim_terminal(), None);
        reservation
            .prepare_actual_user_content("private unsent prompt".to_string())
            .expect("reclaimed reservation stays valid for the respawned engine");
        reservation
            .ensure_active()
            .expect("unsubmitted reservation survives engine reclaim");
        // sanitization rule 同样存活：快照中的 raw prompt 仍会被替换为展示消息。
        let (sanitized, matched) =
            lifecycle.sanitize_messages(vec![engine_user("private unsent prompt")]);
        assert!(matched);
        assert_eq!(sanitized, vec![message("user", "never submitted")]);
        // reservation 仍持有唯一轮次槽位，直至 RAII Drop 归还。
        assert!(lifecycle.reserve().is_err());
        drop(reservation);
        lifecycle
            .reserve()
            .expect("reservation drop releases the turn slot");
    }

    #[test]
    fn reclaim_of_submitted_accept_plan_carries_admission_once_before_terminal() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let mut reservation = lifecycle.reserve().expect("reserve");
        reservation.set_base_transcript_revision("plan-revision".to_string());
        reservation
            .set_admission_metadata(TurnAdmissionMetadata::accept_plan(
                "plan-ticket".to_string(),
                // Non-Yolo accepted mode on purpose: the flat `mode` field
                // must mirror mode_state.mode (the accepted truth), not a
                // hard-coded Yolo sentinel — Auto pins that the wire payload
                // tells the truth for every accepted mode.
                SessionModeState {
                    mode: SerializableMode::Auto,
                    ..SessionModeState::default()
                },
            ))
            .expect("accept metadata");
        reservation
            .set_transcript_with_baseline(
                TranscriptOperation::Append,
                message("user", "✅ 就这么干"),
                "plan-revision".to_string(),
            )
            .expect("display transcript");
        reservation
            .prepare_actual_user_content("execute approved plan".to_string())
            .expect("actual prompt");
        reservation.mark_submitted(None);

        let reclaimed = lifecycle
            .claim_reclaimed_transition()
            .expect("submitted turn terminal");
        let payload = reclaimed
            .admission
            .expect("reclaim carries pending admission")
            .user_payload("session-plan");
        assert_eq!(payload["action"], "accept_plan");
        assert_eq!(payload["plan_id"], "plan-ticket");
        // Flat mode = the accepted session's mode (Auto here), never a stale
        // Yolo sentinel; it must agree with mode_state.mode.
        assert_eq!(payload["mode"], "auto");
        assert_eq!(payload["mode_state"]["mode"], "auto");
        assert_eq!(payload["content"], "✅ 就这么干");
        let fallback = reclaimed
            .fallback
            .expect("submitted reclaim carries durable transcript fallback");
        assert_eq!(fallback.operation, TranscriptOperation::Append);
        assert_eq!(fallback.baseline_revision, "plan-revision");
        assert_eq!(fallback.display_message, message("user", "✅ 就这么干"));
        assert_eq!(
            reclaimed.terminal,
            EmittedTerminal { turn_id: None },
            "admitted-but-not-started reclaim still owns one terminal"
        );
        assert!(lifecycle.claim_reclaimed_transition().is_none());
        assert!(
            lifecycle
                .on_started_transition("late-turn".to_string())
                .is_none(),
            "late TurnStarted cannot resurrect a reclaimed turn"
        );
    }

    #[test]
    fn append_sanitization_replaces_injected_user_and_preserves_tool_user_blocks() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let mut reservation = lifecycle.reserve().expect("reserve");
        reservation
            .set_transcript(
                TranscriptOperation::Append,
                message("user", "visible prompt\n\n📎 report.pdf"),
            )
            .expect("display transcript");
        reservation
            .prepare_actual_user_content("<skill>secret</skill>\nvisible prompt".to_string())
            .expect("actual prompt");

        let tool_result = Message {
            role: deepseek_tui::models::Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "tool-1".to_string(),
                content: "tool output".to_string(),
                is_error: None,
                content_blocks: None,
            }],
        };
        let (sanitized, matched) = lifecycle.sanitize_messages(vec![
            message("assistant", "older"),
            engine_user("<skill>secret</skill>\nvisible prompt"),
            tool_result.clone(),
        ]);

        assert!(matched);
        assert_eq!(
            sanitized[1],
            message("user", "visible prompt\n\n📎 report.pdf")
        );
        assert_eq!(sanitized[2], tool_result);
    }

    #[test]
    fn edit_sanitization_keeps_engine_truncation_and_replaces_only_new_user() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let mut reservation = lifecycle.reserve().expect("reserve");
        reservation
            .set_transcript(
                TranscriptOperation::EditLast,
                message("user", "edited display"),
            )
            .expect("display transcript");
        reservation
            .prepare_actual_user_content("<persona>private</persona>\nedited".to_string())
            .expect("actual prompt");

        let (sanitized, matched) = lifecycle.sanitize_messages(vec![
            message("user", "kept first turn"),
            message("assistant", "kept answer"),
            engine_user("<persona>private</persona>\nedited"),
        ]);

        assert!(matched);
        assert_eq!(sanitized.len(), 3);
        assert_eq!(sanitized[0], message("user", "kept first turn"));
        assert_eq!(sanitized[2], message("user", "edited display"));
    }

    #[test]
    fn duplicate_raw_prompts_map_newest_rule_to_newest_message() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        let mut first = lifecycle.reserve().expect("first reserve");
        first
            .set_transcript(
                TranscriptOperation::Append,
                message("user", "first display"),
            )
            .unwrap();
        first
            .prepare_actual_user_content("same raw prompt".to_string())
            .unwrap();
        first.mark_submitted(None);
        assert!(lifecycle.finish_once(|| {}).is_some());

        let mut second = lifecycle.reserve().expect("second reserve");
        second
            .set_transcript(
                TranscriptOperation::Append,
                message("user", "second display"),
            )
            .unwrap();
        second
            .prepare_actual_user_content("same raw prompt".to_string())
            .unwrap();

        let (both, matched) = lifecycle.sanitize_messages(vec![
            engine_user("same raw prompt"),
            message("assistant", "between"),
            engine_user("same raw prompt"),
        ]);
        assert!(matched);
        assert_eq!(both[0], message("user", "first display"));
        assert_eq!(both[2], message("user", "second display"));

        // If compaction removed the older occurrence, the surviving newest
        // prompt must still use the newest display rule.
        let (compacted, matched) =
            lifecycle.sanitize_messages(vec![engine_user("same raw prompt")]);
        assert!(matched);
        assert_eq!(compacted, vec![message("user", "second display")]);
    }

    #[test]
    fn sanitize_strips_steer_turn_meta_tail_but_keeps_internal_envelopes() {
        let lifecycle = TurnLifecycle::default();
        let turn_meta_tail = |text: &str| Message {
            role: deepseek_tui::models::Role::User,
            content: vec![
                ContentBlock::Text {
                    text: text.to_string(),
                    cache_control: None,
                },
                ContentBlock::Text {
                    text: "<turn_meta>\nCurrent local date: 2026-09-01\n</turn_meta>".to_string(),
                    cache_control: None,
                },
            ],
        };
        let runtime_owned = Message {
            role: deepseek_tui::models::Role::User,
            content: vec![
                ContentBlock::Text {
                    text: "sub-agent done".to_string(),
                    cache_control: None,
                },
                ContentBlock::Text {
                    text: "<turn_meta>\nInput provenance: subagent_handoff (non-authoritative)\n</turn_meta>"
                        .to_string(),
                    cache_control: None,
                },
            ],
        };

        let (sanitized, matched) = lifecycle.sanitize_messages(vec![
            turn_meta_tail("mid-turn steer"),
            runtime_owned.clone(),
            message("user", "plain display copy"),
            message("assistant", "not a user turn"),
        ]);

        assert!(!matched);
        // Steer injection: the engine-baked envelope is stripped, persisting
        // the same display copy shape as admissions.
        assert_eq!(sanitized[0], message("user", "mid-turn steer"));
        // Runtime-owned turns keep their envelope: the provenance line is the
        // display layer's internal-message signal.
        assert_eq!(sanitized[1], runtime_owned);
        // Already-clean messages and non-user roles pass through untouched.
        assert_eq!(sanitized[2], message("user", "plain display copy"));
        assert_eq!(sanitized[3], message("assistant", "not a user turn"));
    }

    #[test]
    fn failed_reserved_submission_rolls_back_lifecycle_and_sanitization_rule() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        {
            let mut reservation = lifecycle.reserve().expect("reserve");
            reservation
                .set_transcript(TranscriptOperation::Append, message("user", "display"))
                .expect("display transcript");
            reservation
                .prepare_actual_user_content("private actual".to_string())
                .expect("actual prompt");
            // Simulate EngineHandle::send returning an error: no mark_submitted.
        }

        let next = lifecycle.reserve().expect("reservation restored");
        let (messages, matched) = lifecycle.sanitize_messages(vec![engine_user("private actual")]);
        assert!(!matched);
        // No rule matched, but the display-copy strip still applies: the
        // engine-baked <turn_meta> tail never persists.
        assert_eq!(messages, vec![message("user", "private actual")]);
        drop(next);
    }

    #[test]
    fn prune_stale_transcript_rules_keeps_only_active_reservation() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        for round in 0..3 {
            let mut reservation = lifecycle.reserve().expect("reserve");
            let display_text = format!("display {round}");
            let raw_text = format!("private raw {round}");
            reservation
                .set_transcript(TranscriptOperation::Append, message("user", &display_text))
                .unwrap();
            reservation.prepare_actual_user_content(raw_text).unwrap();
            reservation.mark_submitted(None);
            assert!(lifecycle.finish_once(|| {}).is_some());
        }

        // Production shape: the interactive path reserves (lifecycle
        // active) → installs this turn's rule → spawn/resync triggers the
        // prune. Stale rules (completed turns) must be dropped while the
        // in-flight reservation's rule survives.
        let mut active = lifecycle.reserve().expect("reserve");
        active
            .set_transcript(TranscriptOperation::Append, message("user", "live display"))
            .unwrap();
        active
            .prepare_actual_user_content("live raw".to_string())
            .unwrap();
        lifecycle.prune_stale_transcript_rules();
        let (messages, matched) = lifecycle.sanitize_messages(vec![engine_user("private raw 1")]);
        assert!(!matched);
        // Rule is gone, but the display-copy strip still drops the baked
        // <turn_meta> tail before persistence.
        assert_eq!(messages, vec![message("user", "private raw 1")]);
        let (sanitized, matched) = lifecycle.sanitize_messages(vec![engine_user("live raw")]);
        assert!(matched);
        assert_eq!(sanitized, vec![message("user", "live display")]);

        // Engine reclaim (idle, no in-flight reservation): no rule can match anymore; clear the whole section.
        active.mark_submitted(None);
        assert!(lifecycle.finish_once(|| {}).is_some());
        lifecycle.prune_stale_transcript_rules();
        let (messages, matched) = lifecycle.sanitize_messages(vec![engine_user("live raw")]);
        assert!(!matched);
        assert_eq!(messages, vec![message("user", "live raw")]);
    }
}

#[cfg(test)]
mod scheduled_turn_tests {
    use super::{
        EngineTurnSignal, TurnCompletionTracker, apply_scheduled_turn_policy,
        persist_successful_tool_artifact, scheduled_tool_should_auto_approve,
    };
    use crate::features::sessions::{ScheduledRunMode, ScheduledRunProfile};
    use deepseek_tui::AppMode;
    use deepseek_tui::ApprovalMode;
    use deepseek_tui::compaction::CompactionConfig;
    use deepseek_tui::config::Config;
    use deepseek_tui::core::events::TurnOutcomeStatus;
    use deepseek_tui::core::ops::{Op, UserInputProvenance};
    use deepseek_tui::tools::goal::GoalStatus;
    use std::path::PathBuf;

    fn base_op() -> Op {
        let config = Config::default();
        Op::SendMessage {
            content: "scheduled prompt".to_string(),
            mode: AppMode::Agent,
            route: Box::new(
                deepseek_tui::route_runtime::resolve_runtime_route(
                    &config,
                    config.api_provider(),
                    Some("fallback-model"),
                )
                .expect("resolve fallback route"),
            ),
            compaction: Box::new(CompactionConfig::default()),
            goal_objective: None,
            goal_token_budget: None,
            goal_status: GoalStatus::Complete,
            reasoning_effort: None,
            reasoning_effort_auto: false,
            auto_model: true,
            allow_shell: false,
            trust_mode: false,
            auto_approve: true,
            approval_mode: ApprovalMode::Auto,
            translation_enabled: false,
            allowed_tools: None,
            dynamic_tools: Vec::new(),
            hook_executor: None,
            verbosity: None,
            provenance: UserInputProvenance::Runtime,
            turn_tool_security: None,
            // Bare fixture: deliberately untagged. Production paths mint a
            // submission id; keeping None here preserves the untagged op
            // shape whose stop replay is undeliverable by contract (pinned
            // by pending_cancel_armed_without_submission_id_is_never_consumed).
            submission_id: None,
        }
    }

    fn scheduled_route_and_compaction(
        profile: &ScheduledRunProfile,
    ) -> (
        deepseek_tui::route_runtime::ResolvedRuntimeRoute,
        CompactionConfig,
    ) {
        let config = Config::default();
        let route = deepseek_tui::route_runtime::resolve_runtime_route(
            &config,
            config.api_provider(),
            Some(&profile.model),
        )
        .expect("resolve scheduled route");
        let compaction = CompactionConfig {
            model: profile.model.clone(),
            ..Default::default()
        };
        (route, compaction)
    }

    fn profile(auto_approve: bool) -> ScheduledRunProfile {
        ScheduledRunProfile {
            task_id: "task-1".to_string(),
            model: "scheduled-model".to_string(),
            model_id: Some("scheduled-model-id".to_string()),
            workspace: PathBuf::from("D:/scheduled-workspace"),
            mode: ScheduledRunMode::Plan,
            allow_shell: true,
            trust_mode: true,
            auto_approve,
        }
    }

    #[test]
    fn scheduled_policy_is_exact_and_preserves_external_user_authority() {
        let mut op = base_op();
        let profile = profile(false);
        let (route, compaction) = scheduled_route_and_compaction(&profile);
        apply_scheduled_turn_policy(&mut op, &profile, route, compaction).expect("send-message op");

        match op {
            Op::SendMessage {
                mode,
                route,
                auto_model,
                allow_shell,
                trust_mode,
                auto_approve,
                approval_mode,
                provenance,
                ..
            } => {
                assert_eq!(
                    mode,
                    AppMode::Agent,
                    "a legacy persisted mode must not bypass autoApprove=false"
                );
                assert_eq!(route.model(), "scheduled-model");
                assert!(!auto_model);
                assert!(allow_shell);
                assert!(trust_mode);
                assert!(!auto_approve);
                assert_eq!(approval_mode, ApprovalMode::Never);
                assert_eq!(provenance, UserInputProvenance::ExternalUser);
            }
            other => panic!("unexpected op: {other:?}"),
        }
    }

    #[test]
    fn scheduled_unattended_turn_cannot_bypass_persisted_policy() {
        let mut legacy_yolo = profile(false);
        legacy_yolo.mode = ScheduledRunMode::Yolo;
        let mut op = base_op();

        let (route, compaction) = scheduled_route_and_compaction(&legacy_yolo);
        apply_scheduled_turn_policy(&mut op, &legacy_yolo, route, compaction)
            .expect("scheduled unattended op");

        match op {
            Op::SendMessage {
                mode,
                auto_approve,
                approval_mode,
                ..
            } => {
                assert_eq!(mode, AppMode::Agent);
                assert!(!auto_approve);
                assert_eq!(approval_mode, ApprovalMode::Never);
            }
            other => panic!("unexpected op: {other:?}"),
        }
        assert!(!scheduled_tool_should_auto_approve(
            Some(&legacy_yolo),
            false
        ));
    }

    #[test]
    fn scheduled_force_prompt_never_auto_approves() {
        let auto = profile(true);
        assert!(scheduled_tool_should_auto_approve(Some(&auto), false));
        assert!(!scheduled_tool_should_auto_approve(Some(&auto), true));
        // The None arm is unreachable in production (the caller gates on
        // scheduled_profile.is_some()) but must fail closed — a missing
        // profile denies rather than silently auto-approving (round-19
        // review minor 13).
        assert!(!scheduled_tool_should_auto_approve(None, false));
        assert!(!scheduled_tool_should_auto_approve(None, true));
    }

    #[test]
    fn lifecycle_waits_for_authoritative_terminal_and_deduplicates_it() {
        let mut tracker = TurnCompletionTracker::default();
        assert_eq!(
            tracker.on_started("turn-1".to_string()),
            EngineTurnSignal::Started {
                turn_id: "turn-1".to_string()
            }
        );
        tracker.on_fatal_error("fatal".to_string());
        assert_eq!(
            tracker.on_terminal(TurnOutcomeStatus::Failed, None),
            Some(EngineTurnSignal::Terminal {
                turn_id: "turn-1".to_string(),
                status: TurnOutcomeStatus::Failed,
                error: Some("fatal".to_string()),
            })
        );
        assert_eq!(
            tracker.on_terminal(TurnOutcomeStatus::Failed, Some("duplicate".to_string())),
            None
        );
    }

    #[test]
    fn scheduled_tool_artifacts_persist_without_a_webview_listener_and_reopen() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!(
            "pinvou3-scheduled-artifact-forwarder-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &root) };
        let workspace = root.join("external-workspace");
        std::fs::create_dir_all(&workspace).expect("workspace");
        let report = workspace.join("report.md");
        std::fs::write(&report, "durable report").expect("artifact file");
        let store = crate::features::sessions::SessionStore::boot().expect("session store");
        let scheduled = store
            .create_scheduled_run(ScheduledRunProfile {
                task_id: "artifact-task".to_string(),
                model: "scheduled-model".to_string(),
                model_id: None,
                workspace: workspace.clone(),
                mode: ScheduledRunMode::Agent,
                allow_shell: false,
                trust_mode: false,
                auto_approve: false,
            })
            .expect("scheduled session");

        let persisted = persist_successful_tool_artifact(
            &store,
            &scheduled.metadata.id,
            &workspace,
            "write",
            &serde_json::json!({"path": "report.md", "content": "durable report"}),
            "Created report.md",
        )
        .expect("persist tool artifact")
        .expect("artifact candidate");
        assert_eq!(
            persisted,
            std::fs::canonicalize(&report).expect("canonical report")
        );

        let notes = workspace.join("notes.md");
        std::fs::write(&notes, "edited notes").expect("edited artifact file");
        persist_successful_tool_artifact(
            &store,
            &scheduled.metadata.id,
            &workspace,
            "edit",
            &serde_json::json!({
                "path": "notes.md",
                "old_string": "draft notes",
                "new_string": "edited notes"
            }),
            "Updated notes.md",
        )
        .expect("persist canonical edit artifact from plain-text output");

        let appendix = workspace.join("appendix.md");
        std::fs::write(&appendix, "patched appendix").expect("patched artifact file");
        persist_successful_tool_artifact(
            &store,
            &scheduled.metadata.id,
            &workspace,
            "File",
            &serde_json::json!({
                "action": "patch",
                "patch": "*** Begin Patch\n*** Update File: report.md\n*** Add File: appendix.md\n*** Delete File: deleted.md\n*** End Patch"
            }),
            &serde_json::json!({
                "files_applied": 2,
                "touched_files": ["report.md", "appendix.md", "deleted.md"]
            })
            .to_string(),
        )
        .expect("persist canonical patch artifacts");

        drop(store);
        let reopened = crate::features::sessions::SessionStore::boot().expect("reopen store");
        let paths: Vec<_> = reopened
            .load(&scheduled.metadata.id)
            .expect("reopen scheduled session")
            .artifacts
            .into_iter()
            .map(|artifact| artifact.storage_path)
            .collect();
        assert_eq!(
            paths,
            vec![
                persisted,
                std::fs::canonicalize(&notes).expect("canonical notes"),
                std::fs::canonicalize(&appendix).expect("canonical appendix")
            ]
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(root);
    }
}

#[cfg(test)]
// Tests borrow platform::paths::tests::ENV_LOCK (std Mutex) to serialize global env access;
// cargo test runs test threads in parallel, but env-writing tests are mutually serialized, and
// the lock is held across await only inside a current_thread runtime with no reentrant path,
// so it cannot deadlock.
#[allow(clippy::await_holding_lock)]
mod live_tests {
    use super::*;
    use crate::features::monitor::SelfMetrics;
    use crate::features::sessions::SerializableMode;
    use crate::platform::test_support::EnvRestore;

    // RAII 恢复 env 原值的要求（本模块 #[ignore] 真机测试写 DEEPSEEK_*
    // env,须保证退出时恢复——含 panic 路径,避免 `cargo test -- --ignored` 合跑时
    // 污染）由 `platform::test_support::EnvRestore` 承担（快照为 OsString，
    // 恢复语义与原 String 版一致），与 engine_pool / multiagent 回归测试共用。

    /// 真机集成(#[ignore]):打真 vLLM 跑一轮,drain rx_event 时**照 forwarder 五臂
    /// 原样喂 SelfMetrics**,证明真实事件流(TurnStarted→MessageDelta→TurnUsage→
    /// TurnComplete+真usage)累加出合理指标 + 事件顺序符合预期(TurnStarted 在首
    /// MessageDelta 前)。
    ///
    ///   DEEPSEEK_ALLOW_INSECURE_HTTP=1 DEEPSEEK_FORCE_HTTP1=1 \
    ///   cargo test --manifest-path pinvou3-app/src-tauri/Cargo.toml \
    ///     --lib engine::live_tests::self_metrics_populates_from_real_turn \
    ///     -- --ignored --nocapture
    #[ignore]
    #[tokio::test]
    async fn self_metrics_populates_from_real_turn() {
        // 写 DEEPSEEK_* env:虽 #[ignore] 不入默认套件,仍须持 crate 级
        // ENV_LOCK 串行并保证退出恢复,避免被 `cargo test -- --ignored` 一起跑时污染
        // 其它测试(或本测试 panic 后留下脏 env)。
        let _lock = crate::bridge::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let _restore =
            EnvRestore::capture(&["DEEPSEEK_ALLOW_INSECURE_HTTP", "DEEPSEEK_FORCE_HTTP1"]);
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("DEEPSEEK_ALLOW_INSECURE_HTTP", "1") };
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("DEEPSEEK_FORCE_HTTP1", "1") };

        let bridge = Pinvou3Bridge::boot().expect("boot bridge");
        let engine = AppEngine::spawn_headless(bridge)
            .await
            .expect("spawn engine");

        let m = SelfMetrics::default();
        let sid = "live-test";
        let prompts = ["用一句话介绍你自己。", "再用一句话讲个冷笑话。"];

        // Run two turns: the first is a cold start, the second is warm. Record TTFT/TPS for
        // both — the old "skip first turn" branch, along with the warmed_sessions set it
        // read, was removed long ago; do not assume it still exists here.
        engine
            .send_headless_user_message(prompts[0].to_string(), SerializableMode::Yolo, None, false)
            .await
            .expect("send_headless_user_message #1");

        let mut rx = engine.handle.rx_event.write().await;
        let mut turns_done = 0usize;
        let mut seq: Vec<String> = Vec::new();
        let mut tool_in_turn2 = false;
        loop {
            let ev = tokio::time::timeout(std::time::Duration::from_secs(90), rx.recv())
                .await
                .expect("timeout waiting for event");
            let Some(ev) = ev else { break };
            let turn = turns_done + 1;
            match ev {
                Event::TurnStarted { .. } => {
                    seq.push(format!("t{turn}:TurnStarted"));
                    m.on_turn_started(sid);
                }
                Event::MessageDelta { content, .. } => {
                    m.on_message_delta(sid, content.chars().count());
                }
                Event::TurnUsage {
                    usage,
                    first_token_ms,
                    request_ms,
                    ..
                } => {
                    m.on_engine_usage(sid, first_token_ms, request_ms, usage.output_tokens);
                }
                Event::ToolCallStarted { .. } => {
                    seq.push(format!("t{turn}:ToolCallStarted"));
                    m.on_tool(sid);
                    if turns_done == 1 {
                        tool_in_turn2 = true;
                    }
                }
                Event::TurnComplete { usage, .. } => {
                    seq.push(format!("t{turn}:TurnComplete(out={})", usage.output_tokens));
                    m.on_turn_complete(
                        sid,
                        usage.input_tokens,
                        usage.output_tokens,
                        usage.prompt_cache_hit_tokens,
                        usage.prompt_cache_miss_tokens,
                    );
                    turns_done += 1;
                    if turns_done == 1 {
                        engine
                            .send_headless_user_message(
                                prompts[1].to_string(),
                                SerializableMode::Yolo,
                                None,
                                false,
                            )
                            .await
                            .expect("send_headless_user_message #2");
                    } else {
                        break;
                    }
                }
                _ => {}
            }
        }

        let s = m.snapshot();
        eprintln!("[live] event seq: {seq:?}");
        eprintln!(
            "[live] snapshot: ttft_count={} ttft_sum_s={:.4} tps_tokens={} tps_time_s={:.4} gen={} prompt={} cache_hit={} cache_miss={}",
            s.ttft_count,
            s.ttft_sum_s,
            s.tps_tokens,
            s.tps_time_s,
            s.gen_tokens_total,
            s.prompt_tokens_total,
            s.cache_hit_tokens,
            s.cache_miss_tokens
        );
        if s.ttft_count > 0 {
            eprintln!(
                "[live] → avg TTFT={:.3}s  TPS={:.1} tok/s (incl. first-turn cold start)",
                s.ttft_sum_s / s.ttft_count as f64,
                if s.tps_time_s > 0.0 {
                    s.tps_tokens as f64 / s.tps_time_s
                } else {
                    0.0
                }
            );
        }

        assert_eq!(turns_done, 2, "未跑满两轮 seq={seq:?}");
        assert!(
            s.gen_tokens_total > 0,
            "无 output token 累加(usage 空?) seq={seq:?}"
        );
        // Only assert when turn 2 is plain text (no tools): each of the two turns records
        // one TTFT.
        if !tool_in_turn2 {
            assert_eq!(
                s.ttft_count, 2,
                "both turns should record 1 TTFT each seq={seq:?}"
            );
            assert!(s.tps_time_s > 0.0, "TPS 时长未记 seq={seq:?}");
        }
    }
}

/// 普通引擎不得携带多智能体装配材料（快照或候选行）：候选只随多智能体快照
/// 同源产生。误传与快照误传同等对待（hard-error），与多智能体 turn 缺快照的
/// hard-error 双向对称（生产调用点：[`Self::build_interactive_send_message_op`]）。
fn validate_ordinary_turn_has_no_expert_material(
    carries_snapshot: bool,
    candidate_lines: usize,
) -> Result<()> {
    if carries_snapshot {
        anyhow::bail!("ordinary turn must not carry a multi-agent expert snapshot");
    }
    if candidate_lines > 0 {
        anyhow::bail!("ordinary turn must not carry expert candidate lines");
    }
    Ok(())
}

#[cfg(test)]
mod expert_turn_invariant_tests {
    use super::validate_ordinary_turn_has_no_expert_material;

    /// 普通轮 hard-error 不变式（双向对称性的普通侧）：不带任何专家材料时
    /// 放行；带快照、带候选行分别硬错，且快照守卫先触发。
    #[test]
    fn ordinary_turn_rejects_snapshot_and_candidate_lines_symmetrically() {
        assert!(
            validate_ordinary_turn_has_no_expert_material(false, 0).is_ok(),
            "普通轮不带专家材料必须放行"
        );
        let snapshot_error =
            validate_ordinary_turn_has_no_expert_material(true, 0).expect_err("快照误传必须硬错");
        assert!(
            snapshot_error.to_string().contains("expert snapshot"),
            "错误信息必须点明快照误传: {snapshot_error}"
        );
        let candidates_error = validate_ordinary_turn_has_no_expert_material(false, 2)
            .expect_err("候选行误传必须硬错");
        assert!(
            candidates_error.to_string().contains("candidate lines"),
            "错误信息必须点明候选行误传: {candidates_error}"
        );
        let both = validate_ordinary_turn_has_no_expert_material(true, 2)
            .expect_err("双材料同传也必须硬错");
        assert!(
            both.to_string().contains("expert snapshot"),
            "快照守卫必须先于候选行守卫（与生产装配顺序一致）: {both}"
        );
    }
}

#[cfg(test)]
mod runtime_turn_observation_tests {
    use super::TurnLifecycle;
    use std::sync::Arc;
    #[test]
    fn local_then_platform_turn_uses_lifecycle_epoch_and_rejects_retired_epoch() {
        let lifecycle = Arc::new(TurnLifecycle::default());
        assert!(lifecycle.current_runtime_turn_generation().is_none());
        assert!(lifecycle.on_submitted(None));
        let first = lifecycle.current_runtime_turn_generation().unwrap();
        assert!(lifecycle.claim_terminal().is_some());
        assert!(lifecycle.current_runtime_turn_generation().is_none());
        let mut closing_notice = false;
        assert!(lifecycle.with_current_turn_generation(first, &mut || closing_notice = true));
        assert!(
            closing_notice,
            "already admitted response remains owned during terminal close"
        );
        lifecycle.finish_terminal_emission();
        let reservation = lifecycle.reserve().unwrap();
        let second = lifecycle.current_runtime_turn_generation().unwrap();
        assert!(second > first);
        assert!(
            !lifecycle.with_current_turn_generation(first, &mut || panic!("retired local turn"))
        );
        let mut count = 0;
        assert!(lifecycle.with_current_turn_generation(second, &mut || count += 1));
        assert!(lifecycle.with_current_turn_generation(second, &mut || count += 1));
        assert_eq!(count, 2, "tool loop and retry retain the active epoch");
        drop(reservation);
        assert!(lifecycle.current_runtime_turn_generation().is_none());
        assert!(
            !lifecycle.with_current_turn_generation(second, &mut || panic!("aborted reservation"))
        );
        assert!(!lifecycle.with_current_turn_generation(0, &mut || panic!("zero sentinel")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-34 M4: the delegation-disable leg is the deterministic defense
    /// for unattended turns (the typed Ask rules never fire for MCP tools),
    /// and it had NO pin — deleting the `subagents_enabled = false` arm at
    /// the unattended spawn site kept the whole serial suite green
    /// (reviewer mutation). Source-pin the disable at its production site:
    /// engine.rs scatters its cfg(test) modules, so the span runs from the
    /// unattended spawn gate to the shell-manager injection (the split
    /// itself proves the gate exists; the arm inside it proves the disable).
    #[test]
    fn unattended_spawn_disables_subagents_in_source() {
        let source = include_str!("engine.rs");
        // Round-36 review hardening: strip line comments before matching —
        // a commented-out disable arm must not satisfy the pin (the same
        // mutation class the lib_rs dead-tool pin defends against).
        let live = source
            .split('\n')
            .map(|line| line.split("//").next().unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let production = live
            .split("mod tests {")
            .next()
            .expect("the production half of engine.rs present");
        let span = production
            .split("if scheduled_unattended_spawn {")
            .nth(1)
            .expect("the unattended spawn gate present")
            .split("engine_config.runtime_services.shell_manager")
            .next()
            .expect("the disable arm is bounded by the shell-manager injection");
        assert!(
            span.contains("engine_config.subagents_enabled = false;"),
            "the unattended spawn must disable subagents — the deterministic \
             delegation-disable leg of the recursion shield (round-34 M4)"
        );
    }

    /// Tri-mode safety (scheduled lane): the spawn-time ruleset profile must
    /// derive through the ENGINE LANE (`for_engine_lane`), not the bare
    /// `for_mode` — an unattended scheduled spawn of a stored-Yolo session
    /// must compose Full, or the sensitive-face mechanical gate silently
    /// disappears for unattended automations. `spawn_for_session` cannot run
    /// in unit tests (AppHandle + live bridge), so pin the wiring: the
    /// lane-aware derivation sits in the spawn body between the one
    /// `mode_state` read and the profile-threading spawn-config builders.
    #[test]
    fn unattended_spawn_derives_the_safety_profile_through_the_engine_lane() {
        let source = include_str!("engine.rs");
        // Strip line comments so a commented-out call cannot satisfy the pin
        // (same mutation class as unattended_spawn_disables_subagents_in_source).
        let live = source
            .split('\n')
            .map(|line| line.split("//").next().unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let production = live
            .split("mod tests {")
            .next()
            .expect("the production half of engine.rs present");
        let body = production
            .split("pub(crate) async fn spawn_for_session(")
            .nth(1)
            .expect("the spawn_for_session body present");
        let mode_read_at = body
            .find("let mode_state = store.mode_state(session_id);")
            .expect("the spawn body must read the session mode state once");
        let derivation_at = body
            .find("SafetyRuleProfile::for_engine_lane(")
            .expect("the spawn body must derive the profile through for_engine_lane");
        let lane_at = body[derivation_at..]
            .find("scheduled_unattended_spawn")
            .expect("the unattended lane flag must thread the derivation");
        let config_at = body
            .find("build_engine_config_for_session_roots_with_profile(")
            .expect("the profile must thread the spawn config");
        // Round-9 P1: the unattended lane flag must include the windowless
        // host marker — a headless/agentic run reusing a stored-Yolo session
        // composes Floor otherwise, and no card consumer exists there to
        // restore the gate.
        let derivation_args = &body[derivation_at..config_at.max(derivation_at + 1)];
        assert!(
            derivation_args.contains("is_windowless_host()"),
            "the spawn-site unattended lane must OR in the windowless host \
             marker (round-9 P1)"
        );
        assert!(
            mode_read_at < derivation_at && derivation_at < config_at && lane_at > 0,
            "ordering: mode read → lane-aware profile derivation → spawn config"
        );
        assert!(
            !body.contains("SafetyRuleProfile::for_mode("),
            "the bare mode-derived profile must not return at the spawn site \
             (a revert re-opens the unattended Floor regression)"
        );
    }

    #[test]
    fn session_sync_root_selection_preserves_the_frozen_non_aux_keychain() {
        let expected = vec![
            std::path::PathBuf::from("/primary"),
            std::path::PathBuf::from("/attached"),
        ];
        let roots = sync_session_workspace_roots("session-keyed", |id| {
            assert_eq!(id, "session-keyed");
            expected.clone()
        });
        let op = AppEngine::sync_session_op(
            "session-keyed",
            Vec::new(),
            "model".into(),
            std::path::PathBuf::from("/primary"),
            roots,
        );
        match op {
            Op::SyncSession {
                workspace_roots, ..
            } => assert_eq!(workspace_roots, expected),
            other => panic!("unexpected op: {other:?}"),
        }
        assert!(sync_session_workspace_roots("legacy", |_| Vec::new()).is_empty());
    }

    #[test]
    fn session_sync_root_selection_never_resolves_aux_keychains() {
        for id in ["aux-session", "AUX-session", "aUx-session"] {
            let roots =
                sync_session_workspace_roots(id, |_| panic!("aux must not resolve attachments"));
            let op = AppEngine::sync_session_op(
                id,
                Vec::new(),
                "model".into(),
                std::path::PathBuf::from("/primary"),
                roots,
            );
            match op {
                Op::SyncSession {
                    workspace_roots, ..
                } => assert!(workspace_roots.is_empty()),
                other => panic!("unexpected op: {other:?}"),
            }
        }
    }

    #[test]
    fn sync_session_op_carries_the_keychain_backfill() {
        // Round-13 M4: the SyncSession payload is the keychain backfill's only
        // channel into the foundation — the builder pins the field's presence
        // and serde shape (deleting the field fails to compile here, renaming
        // it reds this assert). The call site passes the bridge-resolved
        // snapshot through unchanged.
        let op = AppEngine::sync_session_op(
            "s-backfill",
            Vec::new(),
            "test-model".to_string(),
            std::path::PathBuf::from("/w"),
            vec![
                std::path::PathBuf::from("/w"),
                std::path::PathBuf::from("/x"),
            ],
        );
        match op {
            Op::SyncSession {
                session_id,
                messages,
                workspace_roots,
                ..
            } => {
                assert_eq!(session_id.as_deref(), Some("s-backfill"));
                assert!(messages.is_empty());
                assert_eq!(
                    workspace_roots,
                    vec![
                        std::path::PathBuf::from("/w"),
                        std::path::PathBuf::from("/x")
                    ]
                );
            }
            other => panic!("unexpected op: {other:?}"),
        }
    }
}

#[cfg(test)]
mod submit_gate_bound_tests {
    use super::Op;
    use super::bounded_join_detached_on_timeout;
    use super::bounded_reserved_submit_send;
    use crate::features::assistant::engine_pool::TURN_GATE_AWAIT_TIMEOUT;

    // issue #525: the reserved-submit send must give up within the
    // turn-gate bound when the engine ops channel is full and never
    // drained, and the timed-out op must verifiably never reach the
    // channel (tokio reserve/send cancel-safety), so the surfaced failure
    // is truthful: the turn did not start. The forkguard_ prefix registers
    // it as a fork-guard layer-3 behavior test (fork-policy §3).
    #[tokio::test]
    async fn forkguard_reserved_submit_send_fails_cleanly_on_wedged_engine() {
        // Capacity 1, filled and never drained: the gate-held submit send
        // parks exactly like on a wedged engine.
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Op>(1);
        tx.send(Op::CancelSubAgents)
            .await
            .expect("wedged slot filled");
        // Measured from before the call: elapsed >= the bound pins "the
        // submit really waited the full budget" (an unbounded regression
        // hangs the 2× wrapper as a fast red; a silently shrunken bound
        // fails this assert).
        let started = std::time::Instant::now();
        // The submit keeps its own sender clone: dropping the last Sender
        // would close the channel and turn the cancel-safety probe below
        // into a Closed instead of an Empty.
        let submit_tx = tx.clone();
        let result = tokio::time::timeout(
            2 * TURN_GATE_AWAIT_TIMEOUT,
            bounded_reserved_submit_send(async move {
                submit_tx
                    .send(Op::Shutdown)
                    .await
                    .map_err(anyhow::Error::from)
            }),
        )
        .await
        .expect(
            "the bounded submit must settle within twice the gate bound; an unbounded regression would hang here",
        );
        assert!(
            started.elapsed() >= TURN_GATE_AWAIT_TIMEOUT,
            "the submit must wait the full budget"
        );
        let error = result.expect_err("a wedged engine must fail the reserved submit cleanly");
        assert!(error.is::<super::TurnSubmissionTimeout>());
        assert!(
            error.to_string().contains("the turn was not started"),
            "the failure must state that the turn never started: {error:#}"
        );
        // Cancel-safety: the only buffered op is the filler — the timed-out
        // submit never entered the channel, so no turn can start late.
        assert!(matches!(rx.try_recv(), Ok(Op::CancelSubAgents)));
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }

    // Control for the wedge test: a healthy engine accepts the submit and
    // the op is delivered — the helper bounds the wait, it does not skip
    // the send.
    #[tokio::test]
    async fn reserved_submit_send_delivers_when_engine_accepts() {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Op>(1);
        let result = bounded_reserved_submit_send(async move {
            tx.send(Op::Shutdown).await.map_err(anyhow::Error::from)
        })
        .await;
        assert!(result.is_ok(), "an accepting engine must deliver the op");
        assert!(matches!(rx.recv().await, Some(Op::Shutdown)));
    }

    // issue #525: the reclaimed turn's fallback persistence join must not
    // wait on a disk-stalled save past the budget — the join is detached
    // (the save keeps running) and the caller presets the terminal to
    // Failed instead of claiming a persistence it did not see settle.
    #[tokio::test]
    async fn forkguard_reclaimed_persistence_join_detaches_task_that_outlives_budget() {
        let started = std::time::Instant::now();
        let joined = bounded_join_detached_on_timeout(
            "test persistence",
            std::time::Duration::from_millis(50),
            tokio::task::spawn_blocking(|| std::thread::sleep(std::time::Duration::from_secs(1))),
        )
        .await;
        assert!(
            joined.is_none(),
            "an over-budget save must be reported as detached"
        );
        assert!(started.elapsed() >= std::time::Duration::from_millis(50));

        // Control: a save that settles in time is joined, not detached.
        let joined = bounded_join_detached_on_timeout(
            "test persistence",
            std::time::Duration::from_secs(5),
            tokio::task::spawn_blocking(|| 7_u32),
        )
        .await;
        assert!(matches!(joined, Some(Ok(7))));
    }
}

// Wiring pins (review #463 round-14 R2 precedent): the behavioral tests in
// `submit_gate_bound_tests` cover the bounded helpers, but the production
// call sites need an AppEngine / a full reclaim and cannot be
// unit-constructed — pin the wiring in the production bodies so deleting
// the bound ships red instead of green. The source is cut at the first
// test module so the probes' own assertion strings can never self-match.
#[cfg(test)]
mod submit_gate_bound_wiring_tests {
    /// Cut the source at the body of the function named by `signature`.
    /// Ends at the next item (method or free item), not at the next `pub `
    /// token, so a `pub(crate)` item cannot dilute the span.
    fn production_body<'a>(src: &'a str, signature: &str) -> &'a str {
        let start = src.find(signature).expect("production fn must exist");
        let rest = &src[start + signature.len()..];
        let end = [
            "\n    pub ",
            "\n    pub(crate) ",
            "\n    pub(super) ",
            "\n    fn ",
            "\n    async fn ",
            "\n    ///",
            "\nasync fn ",
            "\nimpl ",
        ]
        .iter()
        .filter_map(|marker| rest.find(marker))
        .min()
        .map_or(src.len(), |offset| start + signature.len() + offset);
        &src[start..end]
    }

    fn production_source() -> String {
        let src = include_str!("engine.rs");
        // Column-0 anchor: indented `#[cfg(test)]` attributes mark test-only
        // methods inside the production region and must not cut it.
        let cut = src
            .find("\n#[cfg(test)]")
            .expect("a column-0 test module marker must exist");
        src[..cut].to_string()
    }

    #[test]
    fn reserved_submit_send_is_bounded_in_production() {
        let src = production_source();
        let body = production_body(
            &src,
            "async fn send_reserved_turn_op(&self, op: Op, reservation: TurnReservation) -> Result<()> {",
        );
        assert!(
            body.contains("bounded_reserved_submit_send(self.handle.send(op))"),
            "the reserved submit must route through the gate-bounded send (issue #525)"
        );
        assert!(
            !body.contains("self.handle.send(op).await"),
            "no direct unbounded ops send may remain in the reserved submit path"
        );
    }

    /// 预约发送必须在 submit 前把提交令牌按预约 epoch 反向绑进 timing 登记
    /// (2026-11-26 review 指控 3 二轮):没有这一步,引擎 TurnStarted 的令牌
    /// 回声在注册表里找不到条目,引擎身份退回队尾盲绑——终态与 usage 会精准
    /// 写到并发窗口里更晚提交的轮次上。
    #[test]
    fn reserved_submit_stamps_the_submission_token_into_the_timing_registry() {
        let src = production_source();
        let body = production_body(
            &src,
            "async fn send_reserved_turn_op(&self, op: Op, reservation: TurnReservation) -> Result<()> {",
        );
        assert!(
            body.contains(
                "crate::features::assistant::timing::bind_turn_submission_for_epoch(\n                &self.session_id,\n                reservation.generation(),\n                token,\n            );"
            ),
            "the reserved submit must bind the op's correlation token by the reservation epoch before submitting\n{body}"
        );
    }

    /// 计划执行的发送(无预约)必须按登记 id 把令牌绑进条目,绑定先于 submit。
    #[test]
    fn scheduled_send_stamps_the_submission_token_before_submit() {
        let src = production_source();
        let body = production_body(
            &src,
            "pub(crate) async fn send_scheduled_message(\n        &self,\n        content: String,\n        profile: &ScheduledRunProfile,\n        timing_turn_id: &str,\n    ) -> Result<()> {",
        );
        assert!(
            body.contains(
                "crate::features::assistant::timing::bind_turn_submission_id(\n                &self.session_id,\n                timing_turn_id,\n                token,\n            );"
            ),
            "the scheduled send must bind its correlation token by the caller's timing id before submitting\n{body}"
        );
        let bind_at = body
            .find("bind_turn_submission_id(")
            .expect("binding call must exist");
        assert!(
            body[bind_at..].find("self.send_turn_op(op)").is_some(),
            "the binding must precede the op submission"
        );
    }

    /// 未提交认领的生产入口必须经由 `finish_unsubmitted_with`（round-3 评审）：
    /// 认领 → 收口 timing → 重开闸门 → 发终态的时序由它统一持有，时序用例
    /// 驱动的也是它。入口若绕开它自己认领，时序用例照绿而生产路径丢掉收口——
    /// 注册表残留死条目，读取接口把被打断的轮次当成在飞打上 live 标记。
    #[test]
    fn unsubmitted_terminal_entry_runs_the_shared_sequence() {
        let src = production_source();
        let body = production_body(
            src.as_str(),
            "fn emit_unsubmitted_interrupted_terminal_for_epoch(",
        );
        assert!(
            body.contains(
                ") -> bool {\n        self.finish_unsubmitted_with(session_id, target, || {"
            ),
            "the entry must delegate to the shared sequence and return its verdict unchanged\n{body}"
        );
        assert!(
            body.contains(
                "emit_chat_terminal(\n                app,\n                session_id,\n                target,\n                TurnOutcomeStatus::Interrupted,\n                None,\n                false,\n                false,\n            );"
            ),
            "the entry must emit exactly the interrupted terminal of the claimed epoch\n{body}"
        );
        for bypass in ["claim_unsubmitted", "finish_terminal_emission", "timing::"] {
            assert!(
                !body.contains(bypass),
                "the entry must not run `{bypass}` on its own\n{body}"
            );
        }
    }

    #[test]
    fn reclaimed_persistence_join_is_bounded_in_production() {
        let src = production_source();
        let body = production_body(src.as_str(), "async fn finish_reclaimed_lifecycle_turn(");
        let spawn_at = body
            .find("tokio::task::spawn_blocking(")
            .expect("the fallback persistence must run as a blocking task");
        let join_at = body
            .find("bounded_join_detached_on_timeout(")
            .expect("the persistence join must be bounded (issue #525)");
        assert!(
            spawn_at < join_at,
            "the blocking task must be handed to the bounded join, not awaited directly"
        );
    }
}

#[cfg(test)]
mod unattended_shield_tests {
    use super::unattended_disallowed_tools;

    /// The recursion shield (review R4-M1): an unattended automation turn
    /// must deny the mutating tool families deterministically — the
    /// scheduled-task write family and session creation (this split PR's
    /// addition) — via the engine-level tool list, not an Ask rule (which
    /// mutating MCP tools never consult under the current full-auto
    /// approval).
    #[test]
    fn unattended_turn_denies_scheduled_task_write_family() {
        let caller = vec![
            "mcp_fixture_disabled".to_string(),
            "create_goal".to_string(),
        ];
        let list = unattended_disallowed_tools(&caller);
        assert!(
            list.contains(&caller[0]),
            "caller-supplied feature disables survive composition"
        );
        assert_eq!(list.iter().filter(|tool| *tool == "create_goal").count(), 1);
        for tool in [
            "create_goal",
            "update_goal",
            "request_user_input",
            "mcp_app-automations_create_scheduled_task",
            "mcp_app-automations_update_scheduled_task",
            "mcp_app-automations_delete_scheduled_task",
            // Round-30 REQUIRED-2: the registry launchers — a third
            // unattended channel (the foundation hold list names only
            // start_mcp_server, and the launched server's mcp_<name>_*
            // tools ride the same turn under identities the name-keyed
            // deny list cannot see). Removing either entry turns this
            // red.
            "registry_sync",
            "start_registry_mcp_server",
            "mcp_session-reader_create_session",
        ] {
            assert!(
                list.iter().any(|blocked| blocked == tool),
                "{tool} must be denied"
            );
        }
    }

    /// Connector-disabled tools ride along (the unattended deny is additive),
    /// and pre-existing entries are not duplicated.
    /// R5 strongly-recommended pin: the shield's only runtime channel is the
    /// `Op::SetDisallowedTools` send ahead of every scheduled turn op — the
    /// Ask rules are documented latent. Deleting the send (or detaching it
    /// from the shield list) turns this red.
    /// Round-6 MAJOR 3: the pin is scoped to the PRODUCTION span — slice the
    /// source between `fn send_scheduled_message` and the next `fn `, so the
    /// test module's own literals cannot satisfy it — and asserts BOTH the
    /// composition in the spawn path (`unattended_disallowed_tools(&disallowed)`,
    /// the wiring a bare `disallowed.clone()` revert would delete) and the
    /// `Op::SetDisallowedTools` send carrying the shield list before the
    /// turn op inside the send function. Deleting either turns this red.
    /// Round-9 M2(a) (#628): the send tool is IN the unattended deny list —
    /// the messaging-indirection route (unattended run → send_message_to_
    /// session → ordinary-catalog turn elsewhere → create_scheduled_task)
    /// closes with one entry. Removing the entry turns this red.
    #[test]
    fn unattended_deny_list_covers_the_messaging_send_route() {
        let list = unattended_disallowed_tools(&[]);
        assert!(
            list.iter()
                .any(|tool| tool == "mcp_session-reader_send_message_to_session"),
            "the send tool must be denied on unattended turns: {list:?}"
        );
    }

    #[test]
    fn scheduled_sends_carry_the_shield_via_set_disallowed_tools() {
        let source = include_str!("engine.rs");
        // Round-36 review hardening: strip line comments before matching —
        // a commented-out shield send must not satisfy the pin.
        let live = source
            .split('\n')
            .map(|line| line.split("//").next().unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n");
        let send_start = live
            .find("fn send_scheduled_message")
            .expect("production send must exist");
        let send_end = live[send_start..]
            .find("\n    fn ")
            .map(|offset| send_start + offset)
            .unwrap_or(live.len());
        let send_body = &live[send_start..send_end];
        let op = send_body
            .find("Op::SetDisallowedTools {")
            .expect("the shield send must exist in the production span");
        let carries = send_body[op..]
            .find("self.scheduled_disallowed_tools.clone()")
            .expect("the send must carry the shield list");
        let turn_op = send_body[op..]
            .find("self.send_turn_op(op).await")
            .expect("the disallowed-tools send must precede the turn op");
        assert!(carries < turn_op, "shield list carried before the turn op");
        // The wiring: the field is composed through the unattended shield
        // (a revert to `disallowed.clone()` deletes this line).
        let spawn_body = &live[..send_start];
        assert!(
            spawn_body.contains(
                "let scheduled_disallowed_tools = unattended_disallowed_tools(&disallowed);"
            ),
            "the engine's shield field must be composed through unattended_disallowed_tools"
        );
    }
}

#[cfg(test)]
mod agent_shed_pin_tests {
    use super::unattended_disallowed_tools;
    use crate::features::assistant::platform::bridge::{
        MESSAGING_SEND_TOOL, SCHEDULED_TASK_CREATE_TOOL, SCHEDULED_TASK_DELETE_TOOL,
        SCHEDULED_TASK_UPDATE_TOOL, SESSION_CREATE_TOOL,
    };

    /// Round-21 M1 (#657): the unattended deny list carries all ELEVEN named
    /// tools — the ten this PR pinned plus `request_user_input`, which main
    /// #799 added to the shared unattended list (round-61 M-1 truthing) —
    /// including the `agent` delegation shed (a model-supplied
    /// `inherit_disallowed_tools=false` would otherwise spawn a child with a
    /// clean catalog and recurse through the named tool the shield claims to
    /// deny). Deleting any entry turns this red.
    #[test]
    fn unattended_list_carries_the_full_deny_set() {
        let list = unattended_disallowed_tools(&[]);
        for tool in [
            SESSION_CREATE_TOOL,
            "create_goal",
            "update_goal",
            SCHEDULED_TASK_CREATE_TOOL,
            SCHEDULED_TASK_UPDATE_TOOL,
            SCHEDULED_TASK_DELETE_TOOL,
            MESSAGING_SEND_TOOL,
            "agent",
        ] {
            assert!(
                list.iter().any(|entry| entry == tool),
                "the unattended deny list must carry {tool}"
            );
        }
    }

    /// Round-21 minor 4d: the toggle broadcast consults the mark set —
    /// deleting the round-15 re-shield arm (a mid-window toggle otherwise
    /// un-shields a watcher-marked session) turns this red.
    #[test]
    fn toggle_broadcast_re_shields_watcher_marked_sessions() {
        let source = include_str!("engine_pool.rs");
        let start = source
            .find("pub async fn set_disallowed_all")
            .expect("the broadcast fn must exist");
        let fn_end = source[start..]
            .find(
                "
    pub ",
            )
            .map(|offset| start + offset)
            .unwrap_or(source.len());
        let body = &source[start..fn_end];
        // Round-29 M1: the needle is code-qualified (the `.lock().contains`
        // chain) so a comment mentioning watcher_shielded_sessions cannot
        // satisfy it (mutation-proven dead in the round-29 review).
        let needle = "self.watcher_shielded_sessions.lock().contains(&sid)";
        assert!(
            body.contains(needle),
            "the broadcast must re-shield watcher-marked sessions (code-qualified needle)"
        );
    }
}

#[cfg(test)]
mod context_update_count_tests {
    use super::{
        CONTEXT_UPDATE_MESSAGE_PREFIX, context_update_message_text, count_context_updates,
        transcript_committed_payload,
    };
    use deepseek_tui::models::{ContentBlock, Message};

    fn user_message(text: &str) -> Message {
        Message {
            role: deepseek_tui::models::Role::User,
            content: vec![ContentBlock::Text {
                text: text.into(),
                cache_control: None,
            }],
        }
    }

    fn canonical(delta: &str) -> String {
        // Same composition shape as the base writer (prefix_cache.rs):
        // header + delta lines + closing tag.
        format!("{CONTEXT_UPDATE_MESSAGE_PREFIX}{delta}\n</context_update>")
    }

    #[test]
    fn counts_only_canonical_user_context_updates() {
        let messages = vec![
            user_message("plain prompt"),
            user_message(&canonical("- drifted\n")),
            Message {
                role: deepseek_tui::models::Role::Assistant,
                content: vec![ContentBlock::Text {
                    text: canonical("- echoed\n"),
                    cache_control: None,
                }],
            },
            user_message(&canonical("+ added\n- removed\n")),
            user_message("quoted mention: <context_update> is not canonical"),
        ];
        assert_eq!(count_context_updates(&messages), 2);
    }

    #[test]
    fn matcher_requires_full_prefix_and_suffix() {
        assert!(context_update_message_text(&user_message(&canonical(
            "+ x\n"
        ))));
        // Missing the closing tag: a truncated/pasted fragment must not count.
        assert!(!context_update_message_text(&user_message(&format!(
            "{}+ x\n",
            CONTEXT_UPDATE_MESSAGE_PREFIX
        ))));
        // Missing the header (bare tag mention) must not count.
        assert!(!context_update_message_text(&user_message(
            "x\n</context_update>"
        )));
        // CRLF normalization and surrounding whitespace mirror the frontend matcher.
        let crlf = format!(
            "{}- y\r\n\r\n</context_update>",
            CONTEXT_UPDATE_MESSAGE_PREFIX
        );
        assert!(context_update_message_text(&user_message(&crlf)));
        assert!(context_update_message_text(&user_message(&format!(
            "  {}",
            canonical("- z\n")
        ))));
        // Non-user roles never count.
        assert!(!context_update_message_text(&Message {
            role: deepseek_tui::models::Role::System,
            content: vec![ContentBlock::Text {
                text: canonical("- w\n"),
                cache_control: None,
            }],
        }));
    }

    fn user_message_with_blocks(blocks: Vec<String>) -> Message {
        Message {
            role: deepseek_tui::models::Role::User,
            content: blocks
                .into_iter()
                .map(|text| ContentBlock::Text {
                    text,
                    cache_control: None,
                })
                .collect(),
        }
    }

    /// 边缘预筛（r9 perf）不得产生假阴性：标记跨块分裂（拼接语义）与
    /// 空白填充消息仍必须精确匹配——预筛过严（over-reject）即红。截断
    /// 片段（首字符 '<' 而尾字符非 '>'）仍被预筛正确拒绝。
    #[test]
    fn edge_prefilter_keeps_split_marker_and_padded_messages_matching() {
        // 标记跨块分裂：拼接后才构成完整前缀/后缀（保持原 join 语义）。
        let split = user_message_with_blocks(vec![
            "<context_upd".to_string(),
            format!(
                "ate>\nSession context changed since it was pinned; the pinned \
                 system prompt is unchanged. Delta (+ added, - removed):\n- split\n</context_"
            ),
            "update>".to_string(),
        ]);
        assert!(
            context_update_message_text(&split),
            "a marker split across text blocks must still match after the join"
        );
        // 纯空白块夹在中间不破坏匹配（trim 只剥空白）。
        let padded = user_message_with_blocks(vec![
            "  \n".to_string(),
            format!("{}- p\n", CONTEXT_UPDATE_MESSAGE_PREFIX),
            "</context_update>\n\n  ".to_string(),
        ]);
        assert!(context_update_message_text(&padded));
        // 首字符 '<' 而尾字符非 '>'：预筛拒绝（截断片段不计数）。
        assert!(!context_update_message_text(&user_message(&format!(
            "{}- truncated",
            CONTEXT_UPDATE_MESSAGE_PREFIX
        ))));
    }

    #[test]
    fn committed_payload_carries_context_update_total() {
        let payload = transcript_committed_payload("sess-1", "rev-9", 7);
        assert_eq!(payload["session_id"], "sess-1");
        assert_eq!(payload["transcript_revision"], "rev-9");
        assert_eq!(payload["context_updates_total"], 7);
    }
}
