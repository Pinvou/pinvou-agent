use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex as SyncMutex, Weak};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Weekday;
use deepseek_tui::automation_manager::{
    AutomationManager, AutomationRecord, AutomationRunRecord, AutomationRunStatus,
    AutomationSchedule, AutomationSchedulerConfig, AutomationStatus, CreateAutomationRequest,
    SharedAutomationManager, UpdateAutomationRequest, reconcile_run_statuses_shared,
    run_now_shared, spawn_scheduler,
};
use deepseek_tui::task_manager::{
    SharedTaskManager, TaskExecutionLimits, TaskManager, TaskManagerConfig, TaskStatus,
};
use parking_lot::Mutex as ParkingMutex;
use tokio_util::sync::CancellationToken;

use crate::features::assistant::engine_pool::EnginePool;
use crate::features::assistant::platform::bridge::Pinvou3Bridge;
use crate::features::scheduled::executor::{
    ScheduledChatExecutor, ScheduledPrefsGate, scheduled_prefs_gate,
};
use crate::features::sessions::{SessionStore, is_not_found_error};
use crate::platform::prefs::UserPrefs;

const DELETE_CANCEL_TIMEOUT: Duration = Duration::from_secs(15);
const SCHEDULED_RETENTION_INTERVAL: Duration = Duration::from_secs(15);
// Terminal-run retention per automation. The retention sweep deletes the run
// record AND its whole conversation session (prune_scheduled_history →
// pool.delete_scheduled_run), so this cap is the automation's history horizon:
// an hourly task previously lost everything after ~2 days. Keep generous —
// losing recall of past runs is the costlier failure, not disk.
const MAX_TERMINAL_RUNS_PER_AUTOMATION: usize = 500;
const SCHEDULED_RUN_READ_STATE_SCHEMA_VERSION: u32 = 2;
const SCHEDULED_MODEL_BINDING_SCHEMA_VERSION: u32 = 1;
const SCHEDULED_TASK_KIND_SCHEMA_VERSION: u32 = 1;
const SCHEDULED_TASK_UI_METADATA_SCHEMA_VERSION: u32 = 1;
// Starts at 2: v1 was a full-task snapshot format that only existed during
// development of this feature and was never released; the v1→v2 migration
// strips the legacy overbroad snapshot fields.
const SCHEDULED_HISTORY_ARCHIVE_SCHEMA_VERSION: u32 = 2;
const SCHEDULED_EXECUTION_MODE: &str = "yolo";
/// App-side memory-organization kind; ordinary chat has no sidecar entry.
pub(crate) const SCHEDULED_TASK_KIND_MEMORY_ORGANIZE: &str = "memory_organize";
/// Scheduled-message kind: each fire delivers the task's prompt into the
/// stored target session (steer / new turn) instead of starting a new
/// conversation. Same execution family, different run body.
pub(crate) const SCHEDULED_TASK_KIND_SESSION_MESSAGE: &str = "session_message";
/// Message body cap for scheduled messages — same bound as the messaging
/// channel (a delivered message becomes a user turn in the target session).
/// Enforced at create and update; the executor re-checks it as a belt before
/// every delivery.
pub(crate) use super::SCHEDULED_MESSAGE_MAX_CHARS;
const SCHEDULED_WALL_TIME: Duration = Duration::from_secs(30 * 60);
// Pinvou's embedded Engine does not currently project every model delta/tool
// heartbeat into TaskExecutionEvent. An idle deadline shorter than the hard
// wall clock can therefore cancel healthy local-model inference. Keep idle
// strictly beyond the wall ceiling: wall_time remains the authoritative
// unattended-run bound while cancellation still uses a short grace period.
const SCHEDULED_IDLE_PROGRESS: Duration = Duration::from_secs(31 * 60);
const SCHEDULED_CANCEL_GRACE: Duration = Duration::from_secs(5);
const SCHEDULED_PERSIST_DEBOUNCE: Duration = Duration::from_millis(250);
// Aggregate human-wait bound, mirroring the engine default (24h). This surface
// has no decision-delivery channel, so the cap is what eventually releases a
// worker parked on a prompt nobody can answer instead of waiting forever.
const SCHEDULED_HUMAN_WAIT_CAP: Duration = Duration::from_secs(24 * 60 * 60);

fn scheduled_execution_limits() -> TaskExecutionLimits {
    TaskExecutionLimits {
        wall_time: SCHEDULED_WALL_TIME,
        idle_progress: SCHEDULED_IDLE_PROGRESS,
        cancel_grace: SCHEDULED_CANCEL_GRACE,
        persist_debounce: SCHEDULED_PERSIST_DEBOUNCE,
        human_wait_cap: SCHEDULED_HUMAN_WAIT_CAP,
    }
}

#[path = "creation_requests.rs"]
pub(crate) mod creation_requests;
#[path = "stores.rs"]
mod stores;

// The executor-facing kind lookup type is produced by the store and consumed by
// the executor; re-export it at the feature boundary so both can name it.
use stores::*;
pub(crate) use stores::{ScheduledTaskKindLookup, ScheduledTaskKindStore};

/// The step that deletes one scheduled-run conversation. Extracted into a trait
/// purely for injectability: EnginePool needs a live WebView AppHandle and cannot
/// be constructed in unit tests, yet the deletion cascade's correctness must be
/// tested.
#[async_trait::async_trait]
pub(crate) trait ScheduledConversationDeleter: Send + Sync {
    async fn delete_scheduled_conversation(
        &self,
        session_id: &str,
        expected_task_id: &str,
    ) -> Result<()>;
}

#[async_trait::async_trait]
impl ScheduledConversationDeleter for EnginePool {
    async fn delete_scheduled_conversation(
        &self,
        session_id: &str,
        expected_task_id: &str,
    ) -> Result<()> {
        self.delete_scheduled_run(session_id, expected_task_id)
            .await
    }
}

/// Clone: the creation-request watcher (features/scheduled/creation_requests)
/// runs on a clone of the state while the panel-facing managed state stays the
/// original. All heavy handles are Arc-shared; the two scheduler JoinHandles
/// live in `Arc<SyncMutex<Option<_>>>` slots (EnginePool idle-reaper pattern),
/// and the watcher guard sits in its own slot (`creation_watch`).
///
/// Drop semantics, stated precisely (round-11 MAJOR-1 note): Drop runs on
/// EVERY dropped clone — it cancels the shared scheduler token and aborts
/// the scheduler/retention handles — which is safe ONLY while the clone
/// inventory stays exactly {the managed state, the watcher task}, whose
/// drops coincide. A third clone would let its drop tear down the
/// scheduler for everyone (the engine_pool idle-reaper rule: a clone whose
/// dropping would stop the sweep must not exist).
#[derive(Clone)]
pub struct ScheduledTaskState {
    automations: SharedAutomationManager,
    task_manager: Option<SharedTaskManager>,
    sessions: SessionStore,
    read_state: ScheduledRunReadStore,
    model_bindings: ScheduledTaskModelBindingStore,
    task_kinds: ScheduledTaskKindStore,
    ui_metadata: ScheduledTaskUiMetadataStore,
    history_archive: ScheduledHistoryArchiveStore,
    operation_locks: Arc<ParkingMutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>>,
    pool: Option<EnginePool>,
    fallback_model: String,
    scheduler_cancel: Option<CancellationToken>,
    scheduler_handle: Arc<SyncMutex<Option<tokio::task::JoinHandle<()>>>>,
    retention_handle: Arc<SyncMutex<Option<tokio::task::JoinHandle<()>>>>,
    creation_watch: Arc<SyncMutex<Option<creation_requests::CreationWatchGuard>>>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledTaskDto {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub rrule: String,
    pub schedule_label: String,
    pub status: String,
    pub next_run_at: Option<String>,
    pub last_run_at: Option<String>,
    pub model: Option<String>,
    pub model_id: Option<String>,
    /// Task kind; None = ordinary chat task, `memory_organize` = app-side memory
    /// organize run, `session_message` = recurring delivery into a session.
    pub kind: Option<String>,
    /// `session_message` delivery target (None for every other kind).
    pub target_session: Option<String>,
    pub has_unread_runs: bool,
    pub is_running: bool,
    pub pinned: bool,
    pub pinned_at: Option<String>,
}

/// The deletion receipt and the task detail each historically had a wrapper/alias
/// type; serde(flatten) makes them wire-identical to [`ScheduledTaskDto`] (the
/// deletion receipt was always the flattened task fields anyway). The app/commands
/// passthrough macros still reference both aliases by name, so they remain as pure
/// type aliases — no separate wrapper structs anymore.
pub type DeletedScheduledTaskDto = ScheduledTaskDto;

pub type ScheduledTaskDetailDto = ScheduledTaskDto;

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateScheduledTaskInput {
    pub name: String,
    pub prompt: String,
    pub rrule: String,
    #[serde(default)]
    pub cwds: Vec<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    /// Task kind; only None (ordinary chat task) or "memory_organize" is accepted.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub allow_shell: Option<bool>,
    #[serde(default)]
    pub trust_mode: Option<bool>,
    #[serde(default)]
    pub auto_approve: Option<bool>,
    #[serde(default)]
    pub paused: Option<bool>,
    /// Scheduled-message mode: when present, the task delivers `prompt` into
    /// this session at each fire instead of starting new conversations. Its
    /// presence decides the kind (`session_message`); the panel has no way to
    /// set it yet, so an absent field keeps every existing caller unchanged.
    #[serde(default)]
    pub target_session: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateScheduledTaskInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub rrule: Option<String>,
    #[serde(default)]
    pub cwds: Option<Vec<String>>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub allow_shell: Option<bool>,
    #[serde(default)]
    pub trust_mode: Option<bool>,
    #[serde(default)]
    pub auto_approve: Option<bool>,
    #[serde(default)]
    pub paused: Option<bool>,
    /// See [`CreateScheduledTaskInput::target_session`]. Only applied when
    /// the task already is a `session_message` task (the kind is a one-time
    /// creation property).
    #[serde(default)]
    pub target_session: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledRunDto {
    pub id: String,
    pub automation_id: String,
    pub session_id: Option<String>,
    pub scheduled_for: String,
    pub status: String,
    pub created_at: String,
    pub ended_at: Option<String>,
    pub thread_id: Option<String>,
    pub error: Option<String>,
    pub unread: bool,
    pub session_title: Option<String>,
    pub pinned: bool,
    pub pinned_at: Option<String>,
    pub archived: bool,
    pub task_name: Option<String>,
    pub task_model: Option<String>,
    /// Review round-4 M3 / round-6 M-1: for a session-message run, carries
    /// the delivered target's BARE session id — the panel composes the
    /// localized sentence — so the completed row says what happened
    /// instead of the disabled "No conversation available".
    pub delivered_target: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledRunViewedDto {
    pub automation_id: String,
    pub run_id: String,
    pub has_unread_runs: bool,
}

const SCHEDULED_TASK_CHAT_PROMPT: &str = r#"我想创建一个 Pinvou 定时任务。请通过提问帮我确定方案，回复保持简短，不要长篇解释。

这是一个纯对话收集流程。不要调用任何工具，不要写文件，不要读写 ~/.pinvou3，也不要手动创建 automations JSON。信息完整后只输出给前端解析的任务参数，前端会通过 create_scheduled_task 创建并打开任务详情，不再要求用户二次确认。

严禁使用 schtasks、Windows Task Scheduler、任务计划程序、cron、crontab、systemd timer 或任何系统级计划任务。错误做法：使用 schtasks 创建 Windows 任务。正确做法：返回 scheduled-task-draft JSON，由 Pinvou 前端调用 create_scheduled_task。

请一次只问我一个问题，并依次确认这些信息：
1. 任务要做什么。
2. 什么时候运行。支持每 N 小时（可指定起始时间）、每天指定时间、每周指定星期和时间、每月指定日期和时间，以及一次性定时（在指定时刻运行一次后自动结束，适合“明天 9 点提醒我一次”这类需求）。一次性定时的 AT 只用本地时刻 YYYY-MM-DDTHH:MM，不要带 Z 或时区偏移后缀。如果用户指定的一次性时刻已经过去，必须先和用户确认改成未来的时刻，不要输出草稿。草稿不支持分钟级频率（不要输出分钟级草稿）；如果用户要求“每 5 分钟”等分钟级频率，必须询问用户改成每 N 小时、每天指定时间、每周指定时间或每月指定日期，不要输出草稿。

每次运行创建独立对话；同一个定时任务的所有运行对话共享该任务的专属工作间，不同任务互不共享。产物仍归属各次运行对话。不需要询问工作目录或权限设置。

整理草稿时，请把时间转换成 rrule：
- 每 6 小时一次，从 08:30 起算：FREQ=HOURLY;INTERVAL=6;BYHOUR=8;BYMINUTE=30
- 每天 08:30：FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR=8;BYMINUTE=30
- 每周一、三 09:30：FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30
- 每月 1 日 09:30：FREQ=CRON;EXPR=30 9 1 * *
- 2027-06-01 09:30 运行一次：FREQ=ONCE;AT=2027-06-01T09:30

每月固定日期等自定义计划用 CRON 表达：FREQ=CRON;EXPR=<标准 5 字段 cron 表达式>，五个字段依次是 分 时 日 月 周，用空格分隔；分钟字段必须是固定值（不支持分钟级频率），其余字段支持 *、列表、区间和步进；rrule 只允许 FREQ 和 EXPR 两个字段。

当信息足够时，请直接给出最终任务参数，并使用下面这种完整代码块格式：
```scheduled-task-draft
{
  "name": "AI 招聘情报晨报",
  "prompt": "检索并汇总...",
  "rrule": "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR=8;BYMINUTE=30",
  "paused": false
}
```
输出代码块后不要继续提问，也不要假装自己调用了创建命令；前端会负责创建任务。"#;

pub(crate) fn scheduled_automation_root() -> std::path::PathBuf {
    crate::platform::paths::pinvou3_home().join("automations")
}

/// Mirror CodeWhale's `ensure_safe_storage_id`: exactly one `Normal` path
/// component. This keeps legacy/Unicode automation ids cleanable while
/// rejecting traversal, absolute paths, and nested components.
fn is_single_normal_storage_id(id: &str) -> bool {
    let mut components = std::path::Path::new(id).components();
    matches!(components.next(), Some(std::path::Component::Normal(_)))
        && components.next().is_none()
}

/// Merge engine-archived runs into the parent history list, keeping the first
/// copy of each run id.
fn merge_archived_runs(
    mut runs: Vec<AutomationRunRecord>,
    archived: Vec<AutomationRunRecord>,
) -> Vec<AutomationRunRecord> {
    let mut seen: HashSet<String> = runs.iter().map(|run| run.id.clone()).collect();
    for run in archived {
        if seen.insert(run.id.clone()) {
            runs.push(run);
        }
    }
    runs
}

fn scheduled_model_bindings_path() -> std::path::PathBuf {
    scheduled_automation_root().join("model-bindings.json")
}

fn scheduled_task_kinds_path() -> std::path::PathBuf {
    scheduled_automation_root().join("task-kinds.json")
}

fn scheduled_task_ui_metadata_path() -> std::path::PathBuf {
    scheduled_automation_root().join("task-ui-metadata.json")
}

fn scheduled_history_archive_path() -> std::path::PathBuf {
    scheduled_automation_root().join("history-archive.json")
}

fn scheduled_task_data_root() -> std::path::PathBuf {
    crate::platform::paths::pinvou3_home().join("tasks")
}

impl ScheduledTaskState {
    pub async fn boot_runtime(
        bridge: &Pinvou3Bridge,
        pool: EnginePool,
        sessions: SessionStore,
        app: &tauri::AppHandle,
    ) -> Result<Self> {
        creation_requests::prepare_request_directories()
            .context("prepare scheduled request directories")?;
        sessions.reconcile_scheduled_profiles()?;
        let read_state =
            ScheduledRunReadStore::open(crate::platform::paths::scheduled_run_read_state_path())?;
        let model_bindings = ScheduledTaskModelBindingStore::open(scheduled_model_bindings_path())?;
        let task_kinds = ScheduledTaskKindStore::open(scheduled_task_kinds_path())?;
        let ui_metadata = ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path())?;
        let history_archive = ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())?;
        let fallback_model = default_automation_model(Some(bridge));
        let manager = AutomationManager::open(scheduled_automation_root())?;
        let allow_shell = bridge.allow_shell();
        let automations = Arc::new(tokio::sync::Mutex::new(manager));
        let task_cfg = TaskManagerConfig {
            data_dir: scheduled_task_data_root(),
            worker_count: 1,
            default_workspace: crate::platform::paths::scheduled_tasks_root(),
            default_model: fallback_model.clone(),
            default_mode: SCHEDULED_EXECUTION_MODE.to_string(),
            allow_shell,
            trust_mode: true,
            execution_limits: scheduled_execution_limits(),
            // No decision-delivery channel reaches this surface's task journal
            // (same taxonomy as the engine's own automation host; only hosts
            // that serve decisions, like the runtime API, opt in), so a prompt
            // here keeps the wall-clock contract instead of arming a
            // human-wait window.
            human_waits_answerable: false,
        };
        let executor = Arc::new(ScheduledChatExecutor::from_services(
            sessions.clone(),
            pool.clone(),
            {
                let model_bindings = model_bindings.clone();
                Arc::new(move |automation_id: &str, model: &str| {
                    model_bindings.model_id_for(automation_id, model)
                })
            },
            Some((automations.clone(), task_kinds.clone())),
        ));
        let task_manager = TaskManager::start_with_executor(task_cfg, executor).await?;
        {
            let manager = automations.lock().await;
            ensure_all_automation_workspaces(&manager)?;
        }
        reconcile_run_statuses_shared(&automations, &task_manager).await?;
        let cancel = CancellationToken::new();
        let scheduler_handle = spawn_scheduler(
            automations.clone(),
            task_manager.clone(),
            cancel.clone(),
            AutomationSchedulerConfig::default(),
        );
        let retention_handle = spawn_scheduled_retention(
            automations.clone(),
            task_manager.clone(),
            pool.clone(),
            read_state.clone(),
            cancel.clone(),
        );
        let mut state = Self {
            automations,
            task_manager: Some(task_manager),
            sessions,
            read_state,
            model_bindings,
            task_kinds,
            ui_metadata,
            history_archive,
            operation_locks: Arc::new(ParkingMutex::new(HashMap::new())),
            pool: Some(pool),
            fallback_model,
            scheduler_cancel: Some(cancel),
            scheduler_handle: Arc::new(SyncMutex::new(Some(scheduler_handle))),
            retention_handle: Arc::new(SyncMutex::new(Some(retention_handle))),
            creation_watch: Arc::new(SyncMutex::new(None)),
        };
        // Spool draining for conversation-created scheduled tasks
        // (features/scheduled/creation_requests): started once with the runtime,
        // with a lifetime tied to the state (cancelled on Drop).
        state.start_creation_watcher(app.clone());
        Ok(state)
    }

    fn operation_lock(&self, id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = self.operation_locks.lock();
        locks.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        locks.insert(id.to_string(), Arc::downgrade(&lock));
        lock
    }

    async fn lock_operation(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        self.operation_lock(id).lock_owned().await
    }

    async fn create_task(
        &self,
        input: CreateScheduledTaskInput,
    ) -> Result<ScheduledTaskDto, String> {
        // Degraded-settings gate (round-10): the created task persists
        // prefs-derived fields (the active/fallback model and allow_shell,
        // whose default is TRUE — the unsafe direction), and the persisting
        // read this replaces quarantined a corrupt settings.json behind what
        // looked like a normal create. The read-only probe refuses first, so
        // no persistence, quarantine, or defaulted preference can happen;
        // every later read on this path sees a healthy store. A missing
        // settings file is a legitimate first-run and proceeds on defaults.
        let ScheduledPrefsGate::Healthy(prefs) = scheduled_prefs_gate() else {
            return Err(
                "settings read degraded: the existing settings file could not be read or parsed; refusing the create so the task cannot run against silently defaulted preferences (fix or remove settings.json, then retry)"
                    .to_string(),
            );
        };
        let manager = self.automations.lock().await;
        let requested_paused = input.paused.unwrap_or(false);
        let requested_model_id = input.model_id.clone();
        let requires_model_binding = requested_model_id.is_some();
        // The kind is validated before any persistence/normalization; junk values are
        // rejected outright (same style as the mode check).
        let mut requested_kind = canonical_scheduled_kind(input.kind.clone())?;
        // Scheduled-message mode is derived from the target's presence (the tool
        // surface expresses it that way; panel target creation is unsupported): a target means the run body
        // is "deliver the prompt into that session", not a new conversation.
        let requested_target =
            canonical_message_target(&self.sessions, input.target_session.as_deref())?;
        if requested_target.is_some() {
            if requested_kind.is_some() {
                return Err("an explicit kind cannot be combined with target_session".to_string());
            }
            let prompt_chars = input.prompt.trim().chars().count();
            if prompt_chars > SCHEDULED_MESSAGE_MAX_CHARS {
                return Err(format!(
                    "prompt exceeds the {SCHEDULED_MESSAGE_MAX_CHARS} character limit"
                ));
            }
            requested_kind = Some(SCHEDULED_TASK_KIND_SESSION_MESSAGE.to_string());
        }
        // Memory organize tasks follow the same rule as the settings-page manual entry:
        // refuse creation while memory is disabled (off by default, force-off for en-ja),
        // or the task is created fine but every run logs a "memory disabled" failure.
        if requested_kind.as_deref() == Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
            && !crate::features::memory::memory_enabled()
        {
            return Err("memory organize tasks require memory to be enabled".to_string());
        }
        let mut request = build_create_request(
            input,
            current_automation_model(&self.fallback_model),
            // From the gate's snapshot, not a second persisting load: one
            // read per create, and a store that degraded between the gate
            // and here cannot flip the persisted toggle to the default.
            Pinvou3Bridge::allow_shell_for_prefs(&prefs),
        )?;
        // Publish scheduling only after workspace/binding/kind are committed.
        // A crash before that boundary leaves an inert paused record.
        request.status = Some(AutomationStatus::Paused);
        let created = manager.create_automation(request).map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to create scheduled task: {err}"
            ))
        })?;
        let created_id = created.id.clone();
        let created = match ensure_automation_workspace(&manager, created) {
            Ok(created) => created,
            Err(error) => {
                if let Err(rollback) = manager.delete_automation(&created_id) {
                    log::warn!(
                        "[scheduled] create workspace rollback failed; record remains paused: {rollback:#}"
                    );
                }
                return Err(crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to create scheduled task workspace: {error:#}"
                )));
            }
        };
        if let Err(error) =
            self.model_bindings
                .set(&created.id, requested_model_id, created.model.clone())
        {
            if requires_model_binding {
                let _ = manager.delete_automation(&created.id);
                return Err(crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to save scheduled task model binding: {error:#}"
                )));
            }
            log::warn!(
                "Created scheduled task {}, but failed to save its model binding: {error:#}",
                created.id
            );
        }
        if let Some(kind) = requested_kind {
            let saved = match requested_target.as_deref() {
                // The session_message kind carries its delivery target in the
                // same sidecar entry (one write, one rollback path).
                Some(target) if kind == SCHEDULED_TASK_KIND_SESSION_MESSAGE => self
                    .task_kinds
                    .set_kind_with_target(&created.id, &kind, target)
                    .map(|_| ()),
                _ => self.task_kinds.set_kind(&created.id, Some(kind)),
            };
            if let Err(error) = saved {
                // Roll back the just-created automation so no kind-less task lingers;
                // a failed rollback must stay diagnosable in the logs. The workspace
                // directory created moments ago is removed best-effort as well — a
                // leftover empty dir is harmless, but keeping the rollback complete
                // avoids litter per failed create.
                if let Err(delete_error) = manager.delete_automation(&created.id) {
                    log::warn!(
                        "Failed to roll back scheduled task {} after its kind could not be saved: {delete_error:#}",
                        created.id
                    );
                }
                let _ = std::fs::remove_dir_all(scheduled_task_internal_workspace(&created.id));
                return Err(crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to save scheduled task kind: {error:#}"
                )));
            }
        }
        let created = if requested_paused {
            created
        } else {
            match manager.resume_automation(&created.id) {
                Ok(active) => active,
                Err(error) => {
                    if let Err(rollback) = manager.delete_automation(&created.id) {
                        log::warn!("[scheduled] create activation rollback failed: {rollback:#}");
                    }
                    return Err(crate::platform::paths::redact_storage_prefix(&format!(
                        "Failed to activate scheduled task: {error:#}"
                    )));
                }
            }
        };
        Ok(map_scheduled_task_with_run_state(
            created,
            false,
            false,
            &self.model_bindings,
            &self.task_kinds,
            &self.ui_metadata,
        ))
    }

    async fn update_task(
        &self,
        id: String,
        mut input: UpdateScheduledTaskInput,
    ) -> Result<ScheduledTaskDto, String> {
        let _operation = self.lock_operation(&id).await;
        let manager = self.automations.lock().await;
        // This read is mandatory before any mutation and is also the rollback
        // baseline for a target-store failure. Unreadable records never proceed.
        let previous = manager.get_automation(&id).map_err(|err| {
            if is_not_found_error(&err) {
                format!("scheduled task not found: {id}")
            } else {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to update scheduled task '{id}': {err:#}"
                ))
            }
        })?;
        if input.model_id.is_some() && input.model.is_none() && previous.model.is_none() {
            input.model = Some(self.fallback_model.clone());
        }
        let current_kind = self
            .task_kinds
            .checked_kind_lookup_for(&id)
            .map_err(|error| crate::platform::paths::redact_storage_prefix(&error.to_string()))?;
        let requested_model_update = input.model.clone();
        let requested_model_id = input.model_id.clone();
        let requires_model_binding = requested_model_id.is_some();
        // The shared message-body cap also guards the panel/update path: a
        // session-message task must never persist a body the delivery belt
        // would then reject on every fire (same bound as create).
        if let Some(prompt) = input.prompt.as_deref().map(str::trim) {
            if !matches!(current_kind, ScheduledTaskKindLookup::Chat)
                && prompt.chars().count() > SCHEDULED_MESSAGE_MAX_CHARS
            {
                return Err(format!(
                    "prompt exceeds the {SCHEDULED_MESSAGE_MAX_CHARS} character limit"
                ));
            }
        }
        // The kind is a one-time creation property, so a target change is only
        // meaningful for an existing session_message task; a chat/memory task
        // cannot be converted into one (and vice versa) through an update.
        // Validate the retarget up front but persist it only after the
        // automation update succeeded — writing the sidecar first would let a
        // later validation failure (invalid rrule/mode, IO) leave the old
        // prompt firing into the new session.
        let retarget = match input.target_session.as_deref() {
            Some(target) => {
                if !matches!(current_kind, ScheduledTaskKindLookup::SessionMessage { .. }) {
                    return Err(
                        "only scheduled-message tasks can change their target session".to_string(),
                    );
                }
                Some(
                    canonical_message_target(&self.sessions, Some(target))?
                        .ok_or_else(|| "target session cannot be empty".to_string())?,
                )
            }
            None => None,
        };
        // The shared manager lock spans the definition and target writes.
        // Executor dispatch snapshots acquire the same lock before reading both.
        let restore_definition = || {
            // Restore all mutable definition fields if a later sidecar/workspace
            // write fails. An empty model clears an originally absent model.
            manager.update_automation(
                &id,
                UpdateAutomationRequest {
                    name: Some(previous.name.clone()),
                    prompt: Some(previous.prompt.clone()),
                    rrule: Some(previous.rrule.clone()),
                    model: Some(previous.model.clone().unwrap_or_default()),
                    status: Some(previous.status),
                    ..Default::default()
                },
            )
        };
        let updated = manager
            .update_automation(&id, build_update_request(input)?)
            .map_err(|err| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to update scheduled task '{id}': {err}"
                ))
            })?;
        let updated = match ensure_automation_workspace(&manager, updated) {
            Ok(updated) => updated,
            Err(error) => {
                if let Err(rollback) = restore_definition() {
                    log::warn!(
                        "Failed to restore scheduled task {id} after a workspace-save failure: {rollback:#}"
                    );
                }
                return Err(crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to update scheduled task workspace '{id}': {error:#}"
                )));
            }
        };
        if let Some(target) = retarget {
            if let Err(error) = self.task_kinds.set_kind_with_target(
                &id,
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                &target,
            ) {
                if let Err(rollback) = restore_definition() {
                    log::warn!(
                        "Failed to restore scheduled task {id} after a target-save failure: {rollback:#}"
                    );
                }
                return Err(crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to save scheduled task target: {error:#}"
                )));
            }
        }
        if requested_model_update.is_some() || requested_model_id.is_some() {
            if let Err(error) =
                self.model_bindings
                    .set(&id, requested_model_id, updated.model.clone())
            {
                if requires_model_binding {
                    // The binding store restores its own in-memory snapshot
                    // on persist failure. Do not write an older binding again:
                    // that redundant rollback could clobber a concurrent CLI
                    // rebind. The state that IS half-applied on this path —
                    // the already persisted name/prompt/rrule AND, when the
                    // update carried one, the retargeted target_session —
                    // remains applied and retriable as a whole (round-13
                    // minor 9: the generic binding error does not enumerate
                    // these already-persisted fields).
                    return Err(crate::platform::paths::redact_storage_prefix(&format!(
                        "Failed to save scheduled task model binding: {error:#}"
                    )));
                }
                log::warn!(
                    "Updated scheduled task {id}, but failed to save its model binding: {error:#}"
                );
            }
        }
        map_scheduled_task_from_manager(
            &manager,
            updated,
            &self.sessions,
            &self.read_state,
            &self.model_bindings,
            &self.task_kinds,
            &self.ui_metadata,
            None,
        )
        .map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to read scheduled task runs for '{id}': {err}"
            ))
        })
    }

    async fn pause_task(&self, id: String) -> Result<ScheduledTaskDto, String> {
        let _operation = self.lock_operation(&id).await;
        let manager = self.automations.lock().await;
        let updated = manager.pause_automation(&id).map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to pause scheduled task '{id}': {err}"
            ))
        })?;
        map_scheduled_task_from_manager(
            &manager,
            updated,
            &self.sessions,
            &self.read_state,
            &self.model_bindings,
            &self.task_kinds,
            &self.ui_metadata,
            None,
        )
        .map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to read scheduled task runs for '{id}': {err}"
            ))
        })
    }

    async fn resume_task(&self, id: String) -> Result<ScheduledTaskDto, String> {
        let _operation = self.lock_operation(&id).await;
        let manager = self.automations.lock().await;
        let updated = manager.resume_automation(&id).map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to resume scheduled task '{id}': {err}"
            ))
        })?;
        let updated = ensure_automation_workspace(&manager, updated).map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to resume scheduled task workspace '{id}': {err:#}"
            ))
        })?;
        map_scheduled_task_from_manager(
            &manager,
            updated,
            &self.sessions,
            &self.read_state,
            &self.model_bindings,
            &self.task_kinds,
            &self.ui_metadata,
            None,
        )
        .map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to read scheduled task runs for '{id}': {err}"
            ))
        })
    }

    async fn set_task_pinned(&self, id: String, pinned: bool) -> Result<ScheduledTaskDto, String> {
        let _operation = self.lock_operation(&id).await;
        let manager = self.automations.lock().await;
        let current = manager
            .get_automation(&id)
            .map_err(|_| "定时任务不存在或已被删除".to_string())?;
        self.ui_metadata.set_pinned(&id, pinned).map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to update scheduled task pin state '{id}': {err:#}"
            ))
        })?;
        map_scheduled_task_from_manager(
            &manager,
            current,
            &self.sessions,
            &self.read_state,
            &self.model_bindings,
            &self.task_kinds,
            &self.ui_metadata,
            None,
        )
        .map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to read scheduled task runs for '{id}': {err}"
            ))
        })
    }

    async fn delete_task(&self, id: String) -> Result<DeletedScheduledTaskDto, String> {
        // Keep the per-automation gate for the complete destructive workflow. A
        // cancellation-style outer timeout could release the gate midway through
        // the archive-then-delete sequence, allowing update/run-now into partial state.
        let _operation = self.lock_operation(&id).await;
        self.delete_task_inner(&id).await.map_err(|error| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to delete scheduled task '{id}': {error:#}"
            ))
        })
    }

    async fn run_task_now(&self, id: String) -> Result<ScheduledRunDto, String> {
        let _operation = self.lock_operation(&id).await;
        let task_manager = self
            .task_manager
            .as_ref()
            .ok_or_else(|| "Scheduled task runtime is unavailable".to_string())?;
        {
            let manager = self.automations.lock().await;
            let current = manager.get_automation(&id).map_err(|err| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to run scheduled task '{id}': {err}"
                ))
            })?;
            ensure_automation_workspace(&manager, current).map_err(|err| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to prepare scheduled task workspace '{id}': {err:#}"
                ))
            })?;
        }
        let run = run_now_shared(&self.automations, &id, task_manager)
            .await
            .map_err(|err| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to run scheduled task '{id}': {err}"
                ))
            })?;
        let session_titles = scheduled_session_titles(&self.sessions).map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to list scheduled conversations: {err:#}"
            ))
        })?;
        Ok(map_scheduled_run(
            run,
            &self.sessions,
            &self.read_state,
            &session_titles,
        ))
    }

    async fn mark_run_viewed(
        &self,
        automation_id: String,
        run_id: String,
    ) -> Result<ScheduledRunViewedDto, String> {
        let runs =
            {
                let manager = self.automations.lock().await;
                match manager.get_automation(&automation_id) {
                    Ok(_) => manager.list_runs(&automation_id, None).map_err(|err| {
                        crate::platform::paths::redact_storage_prefix(&format!(
                            "Failed to list scheduled task runs for '{automation_id}': {err}"
                        ))
                    })?,
                    Err(active_error) => self.history_archive.runs_for(&automation_id).ok_or_else(
                        || {
                            crate::platform::paths::redact_storage_prefix(&format!(
                                "Failed to read scheduled task '{automation_id}': {active_error}"
                            ))
                        },
                    )?,
                }
            };
        let run = runs.iter().find(|run| run.id == run_id).ok_or_else(|| {
            format!("Scheduled run '{run_id}' does not belong to task '{automation_id}'")
        })?;
        ensure_scheduled_run_can_be_marked_viewed(run, &self.sessions)
            .map_err(|err| crate::platform::paths::redact_storage_prefix(&err.to_string()))?;
        compact_viewed_runs(&self.read_state, &automation_id, &runs);
        self.read_state
            .mark_viewed(&automation_id, &run_id)
            .map_err(|err| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to mark scheduled run '{run_id}' as viewed: {err}"
                ))
            })?;
        Ok(ScheduledRunViewedDto {
            automation_id,
            run_id,
            has_unread_runs: has_unread_scheduled_runs(&runs, &self.sessions, &self.read_state),
        })
    }

    /// Deletes one scheduled run record (commands::delete_session dispatches
    /// ScheduledRun here). Also removes that run's Session, Run, and base Task; the
    /// scheduled task definition, the shared workspace, and other runs are kept.
    pub(crate) async fn delete_run_for_session(&self, session_id: &str) -> Result<(), String> {
        let pool = self
            .pool
            .as_ref()
            .ok_or_else(|| "Scheduled task runtime is unavailable".to_string())?;
        self.delete_run_for_session_with(session_id, pool).await
    }

    /// The deletion cascade itself, with the conversation-deletion step injected by
    /// the caller. EnginePool needs a live WebView AppHandle to construct; with the
    /// step injected, the cascade itself (which run is deleted, what is kept) becomes
    /// testable. The real implementation's turn gate + evict semantics for that step
    /// are guaranteed by engine_pool's own tests.
    async fn delete_run_for_session_with(
        &self,
        session_id: &str,
        deleter: &dyn ScheduledConversationDeleter,
    ) -> Result<(), String> {
        let profile = self
            .sessions
            .scheduled_profile(session_id)
            .ok_or_else(|| format!("Scheduled run session '{session_id}' does not exist"))?;
        let automation_id = profile.task_id;
        let _operation = self.lock_operation(&automation_id).await;
        self.reconcile_runs()
            .await
            .map_err(|err| format!("Failed to reconcile scheduled runs: {err:#}"))?;

        // A crash can leave a session whose profile exists but whose run is not yet
        // ThreadLinked; the session must still be deletable then — the base already
        // expresses "no run" as Ok(empty), so a read failure must propagate: treating
        // a read failure as "no run" would delete the Session but leave Run/Task
        // behind, and owned_session_id would return None from then on, making the
        // residue invisible.
        let archived_run = self.history_archive.find_run(&automation_id, session_id);
        let active_run = {
            let manager = self.automations.lock().await;
            match manager.get_automation(&automation_id) {
                Ok(_) => manager
                    .list_runs(&automation_id, None)
                    .map_err(|err| {
                        format!("Failed to list runs for scheduled task '{automation_id}': {err}")
                    })?
                    .into_iter()
                    .find(|run| run.thread_id.as_deref() == Some(session_id)),
                Err(_) if archived_run.is_some() => None,
                Err(error) => {
                    return Err(format!(
                        "Failed to read scheduled task '{automation_id}': {error}"
                    ));
                }
            }
        };
        if active_run
            .as_ref()
            .or(archived_run.as_ref())
            .is_some_and(|run| {
                matches!(
                    run.status,
                    AutomationRunStatus::Queued | AutomationRunStatus::Running
                )
            })
        {
            return Err("正在运行的定时任务记录不能删除".to_string());
        }

        if let Some(run) = active_run {
            // Keep the foundation's established active-run cascade order. Its
            // task/run deletion API owns the active record and remains unchanged.
            deleter
                .delete_scheduled_conversation(session_id, &automation_id)
                .await
                .map_err(|err| format!("Failed to delete scheduled conversation: {err:#}"))?;
            let task_manager = self
                .task_manager
                .as_ref()
                .ok_or_else(|| "Scheduled task runtime is unavailable".to_string())?;
            let remaining = {
                let manager = self.automations.lock().await;
                manager
                    .delete_terminal_run(&run, task_manager)
                    .await
                    .map_err(|err| {
                        format!("Failed to delete scheduled run '{}': {err:#}", run.id)
                    })?;
                manager.list_runs(&automation_id, None).map_err(|err| {
                    format!("Failed to reload scheduled task runs after deletion: {err}")
                })?
            };
            compact_viewed_runs(&self.read_state, &automation_id, &remaining);
        } else if let Some(run) = archived_run {
            // Archived history is app-owned. Commit its removal before deleting
            // the conversation so an archive write failure cannot strand a
            // visible run whose session has already disappeared.
            let removal = self
                .history_archive
                .remove_run(&automation_id, &run.id)
                .map_err(|err| {
                    format!(
                        "Failed to delete archived scheduled run '{}': {err:#}",
                        run.id
                    )
                })?
                .ok_or_else(|| {
                    format!(
                        "Archived scheduled run '{}' changed before deletion",
                        run.id
                    )
                })?;
            if let Err(delete_error) = deleter
                .delete_scheduled_conversation(session_id, &automation_id)
                .await
            {
                if let Err(rollback_error) =
                    self.history_archive.restore_task(removal.archived_task)
                {
                    return Err(format!(
                        "Failed to delete scheduled conversation: {delete_error:#}; additionally failed to restore archived scheduled run '{}': {rollback_error:#}",
                        run.id
                    ));
                }
                return Err(format!(
                    "Failed to delete scheduled conversation: {delete_error:#}"
                ));
            }
            compact_viewed_runs(&self.read_state, &automation_id, &removal.remaining_runs);
        } else {
            // A crash may leave a scheduled profile before its run is linked.
            deleter
                .delete_scheduled_conversation(session_id, &automation_id)
                .await
                .map_err(|err| format!("Failed to delete scheduled conversation: {err:#}"))?;
        }
        Ok(())
    }

    async fn delete_task_inner(&self, id: &str) -> Result<DeletedScheduledTaskDto> {
        let mut idempotent_dto: Option<ScheduledTaskDto> = None;
        let original_status = {
            let manager = self.automations.lock().await;
            match manager.get_automation(id) {
                Ok(original) => {
                    manager
                        .pause_automation(id)
                        .with_context(|| format!("pause automation {id}"))?;
                    Some(original.status)
                }
                Err(error)
                    if error.chain().any(|cause| {
                        cause
                            .downcast_ref::<std::io::Error>()
                            .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                    }) =>
                {
                    // Ensure-absent is idempotent, including a crash after the
                    // original delete. Do not turn IO/parse failures into success.
                    let archived = self
                        .history_archive
                        .archived_tasks()
                        .into_iter()
                        .find(|entry| entry.task.id == id);
                    idempotent_dto = Some(ScheduledTaskDto {
                        id: id.to_string(),
                        name: archived
                            .as_ref()
                            .map(|entry| entry.task.name.clone())
                            .unwrap_or_default(),
                        prompt: String::new(),
                        rrule: String::new(),
                        schedule_label: String::new(),
                        status: "deleted".to_string(),
                        next_run_at: None,
                        last_run_at: None,
                        model: archived.and_then(|entry| entry.task.model),
                        model_id: None,
                        kind: None,
                        target_session: None,
                        has_unread_runs: false,
                        is_running: false,
                        pinned: false,
                        pinned_at: None,
                    });
                    None
                }
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("read automation {id} before deletion"));
                }
            }
        };
        let Some(original_status) = original_status else {
            // A crash between the committed engine delete and its
            // duplicate-archive cleanup leaves `<root>/archive/<id>/` behind;
            // retry the absorb/removal on the idempotent path.
            self.cleanup_engine_automation_archive(id, None).await;
            return idempotent_dto.with_context(|| {
                format!("idempotent DTO missing after automation {id} was already absent")
            });
        };

        let result = async {
            self.reconcile_runs().await?;
            let runs = {
                let manager = self.automations.lock().await;
                manager.list_runs(id, None)?
            };
            self.cancel_active_run_tasks(&runs).await?;
            self.reconcile_runs().await?;

            let (task_snapshot, runs) = {
                let manager = self.automations.lock().await;
                let task_snapshot = manager.get_automation(id)?;
                let live_runs = manager.list_runs(id, None)?;
                // A failed earlier `delete_automation` can already have moved
                // terminal runs into the engine's secondary archive while the
                // definition remained. Merge those before archiving so a retry
                // cannot overwrite the parent history with an empty live list.
                let engine_archived_runs = manager.list_archived_runs(id).with_context(|| {
                    format!("read engine archived runs for scheduled task {id}")
                })?;
                let runs = merge_archived_runs(live_runs, engine_archived_runs);
                (task_snapshot, runs)
            };
            let history_snapshot = ArchivedScheduledTaskSnapshot::from(&task_snapshot);
            self.history_archive
                .archive_task(history_snapshot.clone(), runs)
                .with_context(|| format!("archive scheduled task history {id}"))?;

            let deleted = {
                let manager = self.automations.lock().await;
                match manager.delete_automation(id) {
                    Ok(deleted) => deleted,
                    Err(error) if manager.get_automation(id).is_err() => {
                        log::warn!(
                            "Scheduled task {id} definition was removed but run-directory cleanup failed; using the durable history archive: {error:#}"
                        );
                        task_snapshot
                    }
                    Err(error) => {
                        drop(manager);
                        self.history_archive
                            .remove(id)
                            .with_context(|| format!("roll back scheduled history archive {id}"))?;
                        return Err(error).with_context(|| format!("delete automation {id}"));
                    }
                }
            };
            self.cleanup_engine_automation_archive(id, Some(history_snapshot))
                .await;
            if let Err(error) = self.model_bindings.remove(id) {
                log::warn!(
                    "Deleted scheduled task {id}, but failed to remove its model binding: {error:#}"
                );
            }
            if let Err(error) = self.ui_metadata.remove(id) {
                log::warn!(
                    "Deleted scheduled task {id}, but failed to remove its UI metadata: {error:#}"
                );
            }
            // Build the DTO before clearing the kind: the delete receipt keeps the kind so
            // the frontend can render the template marker.
            let deleted = map_scheduled_task_with_run_state(
                deleted,
                false,
                false,
                &self.model_bindings,
                &self.task_kinds,
                &self.ui_metadata,
            );
            if let Err(error) = self.task_kinds.remove(id) {
                log::warn!(
                    "Deleted scheduled task {id}, but failed to remove its kind: {error:#}"
                );
            }
            Ok(deleted)
        }
        .await;

        match result {
            Ok(deleted) => Ok(deleted),
            Err(error) => {
                if let Err(restore_error) = self
                    .restore_task_status_if_present(id, original_status)
                    .await
                {
                    return Err(error.context(format!(
                        "additionally failed to restore automation {id} after failed deletion: {restore_error:#}"
                    )));
                }
                Err(error)
            }
        }
    }

    /// Absorb any terminal runs that CodeWhale archived into
    /// `<automations root>/archive/<id>/` and remove that duplicate directory
    /// after the parent has committed its own `history-archive.json` entry.
    ///
    /// Archive contract and lock ordering (the pinned CodeWhale head exposes
    /// no foundation-owned archive-removal API):
    /// - `AutomationManager::delete_automation` writes terminal runs under
    ///   `<root>/archive/<id>/` while holding its `.mutation.lock`, removes
    ///   the live runs and definition, then releases the lock.
    /// - After the definition is gone, the parent calls
    ///   `list_archived_runs` (which takes the same foundation mutation lock),
    ///   merges any runs missing from the parent history archive, and only
    ///   then removes the duplicate directory. The parent's per-task operation
    ///   lock covers the whole delete workflow.
    /// - Removal is best-effort cleanup outside `.mutation.lock`; it is
    ///   skipped whenever the parent archive lacks the runs or the snapshot,
    ///   so an unclean crash cannot discard history.
    async fn cleanup_engine_automation_archive(
        &self,
        id: &str,
        fallback_snapshot: Option<ArchivedScheduledTaskSnapshot>,
    ) {
        if !is_single_normal_storage_id(id) {
            return;
        }
        let archive_dir = scheduled_automation_root().join("archive").join(id);
        match std::fs::symlink_metadata(&archive_dir) {
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                log::warn!(
                    "Deleted scheduled task {id}, but could not inspect its engine archive {}: {error}",
                    archive_dir.display()
                );
                return;
            }
        }
        let engine_runs = {
            let manager = self.automations.lock().await;
            match manager.list_archived_runs(id) {
                Ok(runs) => runs,
                Err(error) => {
                    log::warn!(
                        "Deleted scheduled task {id}, but failed to read its engine archive before cleanup: {error:#}"
                    );
                    return;
                }
            }
        };
        let parent_entry = self
            .history_archive
            .archived_tasks()
            .into_iter()
            .find(|entry| entry.task.id == id);
        let Some(snapshot) =
            fallback_snapshot.or_else(|| parent_entry.as_ref().map(|entry| entry.task.clone()))
        else {
            // Without a parent snapshot, removing the engine archive could
            // discard the only copy of the runs. Keep it for recovery.
            log::warn!(
                "Deleted scheduled task {id}, but the parent history archive has no entry for it; keeping the engine archive at {}",
                archive_dir.display()
            );
            return;
        };
        let existing_runs = self.history_archive.runs_for(id).unwrap_or_default();
        let existing_run_count = existing_runs.len();
        let merged_runs = merge_archived_runs(existing_runs, engine_runs);
        if merged_runs.len() != existing_run_count
            && let Err(error) = self
                .history_archive
                .archive_task(snapshot, merged_runs)
                .with_context(|| format!("absorb engine archived runs for scheduled task {id}"))
        {
            log::warn!(
                "Deleted scheduled task {id}, but failed to merge its engine archive into the parent history archive; keeping {} in place: {error:#}",
                archive_dir.display()
            );
            return;
        }
        if let Err(error) = Self::remove_engine_automation_archive(id) {
            log::warn!(
                "Deleted scheduled task {id}, but failed to remove its engine archive {}: {error:#}",
                archive_dir.display()
            );
        }
    }

    /// Remove CodeWhale's duplicate `<automations root>/archive/<id>/`
    /// directory after its runs have been absorbed into the parent archive.
    fn remove_engine_automation_archive(id: &str) -> Result<()> {
        if !is_single_normal_storage_id(id) {
            return Ok(());
        }
        let dir = scheduled_automation_root().join("archive").join(id);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn restore_task_status_if_present(
        &self,
        id: &str,
        original_status: AutomationStatus,
    ) -> Result<()> {
        let manager = self.automations.lock().await;
        let Ok(current) = manager.get_automation(id) else {
            // delete_automation removes the definition before cleaning its run
            // directory. A missing definition is therefore a committed delete,
            // and must never be recreated by compensation.
            return Ok(());
        };
        if current.status == original_status {
            return Ok(());
        }
        match original_status {
            AutomationStatus::Active => manager.resume_automation(id)?,
            AutomationStatus::Paused => manager.pause_automation(id)?,
        };
        Ok(())
    }

    async fn reconcile_runs(&self) -> Result<()> {
        let Some(task_manager) = &self.task_manager else {
            return Ok(());
        };
        reconcile_run_statuses_shared(&self.automations, task_manager).await?;
        Ok(())
    }

    async fn cancel_active_run_tasks(&self, runs: &[AutomationRunRecord]) -> Result<()> {
        let active = runs.iter().filter(|run| {
            matches!(
                run.status,
                AutomationRunStatus::Queued | AutomationRunStatus::Running
            )
        });
        let Some(task_manager) = &self.task_manager else {
            if active.count() == 0 {
                return Ok(());
            }
            bail!("task manager is unavailable while automation runs are active");
        };

        for run in active {
            let task_id = run
                .task_id
                .as_deref()
                .with_context(|| format!("active automation run {} has no task id", run.id))?;
            task_manager
                .cancel_task(task_id)
                .await
                .with_context(|| format!("cancel task {task_id}"))?;
            wait_for_task_terminal(task_manager, task_id, DELETE_CANCEL_TIMEOUT).await?;
        }
        Ok(())
    }
}

/// The active model configured in the user's saved prefs, if any; both model
/// selectors below layer their own fallbacks on top of this read. Round-10:
/// this sits on the boot path (`boot_runtime`'s fallback model) and on the
/// create path, so it must be the read-only probe — the persisting `load()`
/// would quarantine a corrupt settings.json with no user action. A degraded
/// store folds to `None` here, which is disclosed-but-harmless enrichment
/// loss for the MODEL only: the fallback chain (bridge model /
/// "default-model") supplies a name every task also persists at create time,
/// and the persisted task keeps its own model thereafter. Unlike the shell
/// toggle, no unsafe default exists in this direction — the unsafe read
/// (allow_shell) refuses through the create gate and the fire gate instead.
fn prefs_model() -> Option<String> {
    UserPrefs::load_for_validation()
        .and_then(|prefs| prefs.active_model().map(|model| model.model.clone()))
}

fn default_automation_model(bridge: Option<&Pinvou3Bridge>) -> String {
    prefs_model()
        .or_else(|| bridge.map(Pinvou3Bridge::model))
        .unwrap_or_else(|| "default-model".to_string())
}

/// The model new automation runs resolve to right now: the saved active
/// model, else the caller's already-computed fallback.
fn current_automation_model(fallback: &str) -> String {
    prefs_model().unwrap_or_else(|| fallback.to_string())
}

/// Injectable core of session-ownership detection: `session_exists` decides whether
/// thread_id still points at a live session — the live path queries the SessionStore,
/// the snapshot path queries the already-extracted session-title table; beyond that,
/// the two paths are semantically identical.
fn owned_session_id_with(
    record: &AutomationRunRecord,
    sessions: &SessionStore,
    session_exists: &dyn Fn(&str) -> bool,
) -> Option<String> {
    let thread_id = record.thread_id.as_deref()?;
    sessions
        .scheduled_profile(thread_id)
        .filter(|profile| profile.task_id == record.automation_id && session_exists(thread_id))
        .map(|_| thread_id.to_string())
}

fn owned_session_id(record: &AutomationRunRecord, sessions: &SessionStore) -> Option<String> {
    owned_session_id_with(record, sessions, &|thread_id| {
        sessions.scheduled_session_exists(thread_id)
    })
}

fn owned_session_id_from_snapshot(
    record: &AutomationRunRecord,
    sessions: &SessionStore,
    session_titles: &HashMap<String, String>,
) -> Option<String> {
    owned_session_id_with(record, sessions, &|thread_id| {
        session_titles.contains_key(thread_id)
    })
}

fn ensure_scheduled_run_is_viewable(
    record: &AutomationRunRecord,
    sessions: &SessionStore,
) -> Result<()> {
    if owned_session_id(record, sessions).is_none() {
        bail!(
            "Scheduled run '{}' has no valid conversation to mark as viewed",
            record.id
        );
    }
    Ok(())
}

fn ensure_scheduled_run_can_be_marked_viewed(
    record: &AutomationRunRecord,
    sessions: &SessionStore,
) -> Result<()> {
    if !matches!(record.status, AutomationRunStatus::Completed) {
        bail!(
            "Scheduled run '{}' is not completed and cannot be marked viewed",
            record.id
        );
    }
    ensure_scheduled_run_is_viewable(record, sessions)
}

async fn wait_for_task_terminal(
    task_manager: &SharedTaskManager,
    task_id: &str,
    timeout: Duration,
) -> Result<()> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let task = task_manager.get_task(task_id).await?;
        if matches!(
            task.status,
            TaskStatus::Completed | TaskStatus::Failed | TaskStatus::Canceled
        ) {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            bail!("timed out waiting for task {task_id} to stop");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl Drop for ScheduledTaskState {
    fn drop(&mut self) {
        if let Some(cancel) = &self.scheduler_cancel {
            cancel.cancel();
        }
        if let Some(handle) = self
            .scheduler_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
        if let Some(handle) = self
            .retention_handle
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
        // CreationWatchGuard's own Drop cancels the token (the spawned task
        // cooperatively stops at the next await; it is cancelled, not aborted).
        self.creation_watch
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }
}

fn spawn_scheduled_retention(
    automations: SharedAutomationManager,
    task_manager: SharedTaskManager,
    pool: EnginePool,
    read_state: ScheduledRunReadStore,
    cancel: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            if cancel.is_cancelled() {
                break;
            }
            if let Err(error) =
                prune_scheduled_history(&automations, &task_manager, &pool, &read_state).await
            {
                log::warn!("Scheduled history retention failed: {error:#}");
            }
            tokio::select! {
                _ = cancel.cancelled() => break,
                _ = tokio::time::sleep(SCHEDULED_RETENTION_INTERVAL) => {}
            }
        }
    })
}

async fn prune_scheduled_history(
    automations: &SharedAutomationManager,
    task_manager: &SharedTaskManager,
    pool: &EnginePool,
    read_state: &ScheduledRunReadStore,
) -> Result<()> {
    let candidates = {
        let manager = automations.lock().await;
        manager.terminal_run_prune_candidates(MAX_TERMINAL_RUNS_PER_AUTOMATION)?
    };

    let mut changed_automations = HashSet::new();
    for run in candidates {
        if let Some(session_id) = run.thread_id.as_deref() {
            // The pool waits on the same per-session turn gate as interactive
            // follow-ups, so retention cannot tear down a streaming response.
            if let Err(error) = pool
                .delete_scheduled_run(session_id, &run.automation_id)
                .await
            {
                log::warn!(
                    "Unable to delete retained scheduled session {session_id} for run {}: {error:#}",
                    run.id
                );
                continue;
            }
        }
        let manager = automations.lock().await;
        match manager.delete_terminal_run(&run, task_manager).await {
            Ok(true) => {
                changed_automations.insert(run.automation_id.clone());
            }
            Ok(false) => {}
            Err(error) => log::warn!(
                "Unable to delete retained scheduled run {}: {error:#}",
                run.id
            ),
        }
    }
    for automation_id in changed_automations {
        let remaining = {
            let manager = automations.lock().await;
            manager.list_runs(&automation_id, None)?
        };
        compact_viewed_runs(read_state, &automation_id, &remaining);
    }
    Ok(())
}

fn map_scheduled_task_with_run_state(
    record: AutomationRecord,
    has_unread_runs: bool,
    is_running: bool,
    model_bindings: &ScheduledTaskModelBindingStore,
    task_kinds: &ScheduledTaskKindStore,
    ui_metadata: &ScheduledTaskUiMetadataStore,
) -> ScheduledTaskDto {
    let model_id = record
        .model
        .as_deref()
        .and_then(|model| model_bindings.model_id_for(&record.id, model));
    let (kind, target_session) = match task_kinds.kind_lookup_for(&record.id) {
        ScheduledTaskKindLookup::MemoryOrganize => {
            (Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE.to_string()), None)
        }
        ScheduledTaskKindLookup::SessionMessage { target_session } => (
            Some(SCHEDULED_TASK_KIND_SESSION_MESSAGE.to_string()),
            Some(target_session),
        ),
        ScheduledTaskKindLookup::Chat | ScheduledTaskKindLookup::Unsupported(_) => (None, None),
    };
    let (pinned, pinned_at) = ui_metadata.metadata_for(&record.id);
    ScheduledTaskDto {
        id: record.id,
        name: record.name,
        prompt: record.prompt,
        rrule: record.rrule.clone(),
        schedule_label: humanize_rrule(&record.rrule),
        status: automation_status_label(&record.status),
        next_run_at: record.next_run_at.map(|value| value.to_rfc3339()),
        last_run_at: record.last_run_at.map(|value| value.to_rfc3339()),
        model: record.model,
        model_id,
        kind,
        target_session,
        has_unread_runs,
        is_running,
        pinned,
        pinned_at,
    }
}

fn scheduled_task_internal_workspace(id: &str) -> PathBuf {
    crate::platform::paths::scheduled_task_workspace_dir(id)
}

fn ensure_automation_workspace(
    manager: &AutomationManager,
    record: AutomationRecord,
) -> Result<AutomationRecord> {
    let workspace = scheduled_task_internal_workspace(&record.id);
    std::fs::create_dir_all(&workspace)
        .with_context(|| format!("create scheduled task workspace {}", workspace.display()))?;
    if record.cwds.len() == 1 && record.cwds.first() == Some(&workspace) {
        return Ok(record);
    }
    manager
        .update_automation(
            &record.id,
            UpdateAutomationRequest {
                cwds: Some(vec![workspace]),
                ..UpdateAutomationRequest::default()
            },
        )
        .with_context(|| format!("persist scheduled task workspace for {}", record.id))
}

fn ensure_all_automation_workspaces(manager: &AutomationManager) -> Result<()> {
    for record in manager.list_automations()? {
        ensure_automation_workspace(manager, record)?;
    }
    Ok(())
}

fn scheduled_run_is_unread_with(
    record: &AutomationRunRecord,
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
    session_exists: &dyn Fn(&str) -> bool,
) -> bool {
    let Some(session_id) = owned_session_id_with(record, sessions, session_exists) else {
        return false;
    };
    matches!(record.status, AutomationRunStatus::Completed)
        && !sessions.is_hidden(&session_id)
        && !read_state.is_viewed(&record.automation_id, &record.id)
}

/// Test-only convenience wrapper over [`scheduled_run_is_unread_with`] using
/// the live `SessionStore` existence probe.
#[cfg(test)]
fn scheduled_run_is_unread(
    record: &AutomationRunRecord,
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
) -> bool {
    scheduled_run_is_unread_with(record, sessions, read_state, &|thread_id| {
        sessions.scheduled_session_exists(thread_id)
    })
}

/// Differs from [`has_unread_scheduled_runs_from_snapshot`] only in the data source
/// for session existence (live SessionStore query vs injected closure against the
/// snapshot); the core judgment is shared.
fn has_unread_scheduled_runs_with(
    records: &[AutomationRunRecord],
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
    session_exists: &dyn Fn(&str) -> bool,
) -> bool {
    records
        .iter()
        .any(|record| scheduled_run_is_unread_with(record, sessions, read_state, session_exists))
}

fn has_unread_scheduled_runs(
    records: &[AutomationRunRecord],
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
) -> bool {
    has_unread_scheduled_runs_with(records, sessions, read_state, &|thread_id| {
        sessions.scheduled_session_exists(thread_id)
    })
}

fn has_unread_scheduled_runs_from_snapshot(
    records: &[AutomationRunRecord],
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
    session_titles: &HashMap<String, String>,
) -> bool {
    has_unread_scheduled_runs_with(records, sessions, read_state, &|thread_id| {
        session_titles.contains_key(thread_id)
    })
}

fn has_running_scheduled_runs(records: &[AutomationRunRecord]) -> bool {
    records.iter().any(|record| {
        matches!(
            record.status,
            AutomationRunStatus::Queued | AutomationRunStatus::Running
        )
    })
}

fn compact_viewed_runs(
    read_state: &ScheduledRunReadStore,
    automation_id: &str,
    records: &[AutomationRunRecord],
) {
    let current_run_ids = records
        .iter()
        .map(|record| record.id.clone())
        .collect::<HashSet<_>>();
    if let Err(error) = read_state.compact(automation_id, &current_run_ids) {
        log::warn!(
            "Unable to compact viewed-run state for scheduled task {automation_id}: {error:#}"
        );
    }
}

fn map_scheduled_task_from_manager(
    manager: &AutomationManager,
    record: AutomationRecord,
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
    model_bindings: &ScheduledTaskModelBindingStore,
    task_kinds: &ScheduledTaskKindStore,
    ui_metadata: &ScheduledTaskUiMetadataStore,
    session_titles: Option<&HashMap<String, String>>,
) -> Result<ScheduledTaskDto> {
    let runs = manager.list_runs(&record.id, None)?;
    compact_viewed_runs(read_state, &record.id, &runs);
    let owned_session_titles;
    let session_titles = match session_titles {
        Some(snapshot) => snapshot,
        None => {
            owned_session_titles = scheduled_session_titles(sessions)?;
            &owned_session_titles
        }
    };
    let has_unread_runs =
        has_unread_scheduled_runs_from_snapshot(&runs, sessions, read_state, session_titles);
    let is_running = has_running_scheduled_runs(&runs);
    Ok(map_scheduled_task_with_run_state(
        record,
        has_unread_runs,
        is_running,
        model_bindings,
        task_kinds,
        ui_metadata,
    ))
}

fn map_scheduled_run(
    record: AutomationRunRecord,
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
    session_titles: &HashMap<String, String>,
) -> ScheduledRunDto {
    map_scheduled_run_with_task(
        record,
        sessions,
        read_state,
        session_titles,
        None,
        None,
        None,
    )
}

/// Review round-4 M3 / round-5 M-B / round-6 M-1: a completed
/// session-message run's summary names the delivered target as the BARE
/// session id — the panel composes the localized sentence around it
/// (`uiScheduled.deliveredTo`). The round-5 shape pre-composed English
/// here ("delivered to session <id>") while the panel composed again,
/// rendering "delivered to session delivered to session X" (and leaking
/// backend English into the zh/ja UI) on every completed delivery row.
fn delivery_result_summary(
    task_kinds: &ScheduledTaskKindStore,
    automation_id: &str,
    record: &AutomationRunRecord,
    result_summary: Option<&str>,
) -> Option<String> {
    if !matches!(record.status, AutomationRunStatus::Completed)
        || task_kinds.target_session_for(automation_id).is_none()
    {
        return None;
    }
    // This fact belongs to the completed task, not the mutable target sidecar.
    // Missing/pruned legacy task results stay unknown rather than mislabeled.
    super::message::delivered_target(result_summary?).map(str::to_string)
}

async fn recorded_delivery_target(
    task_manager: Option<&SharedTaskManager>,
    task_kinds: &ScheduledTaskKindStore,
    record: &AutomationRunRecord,
) -> Option<String> {
    if !matches!(record.status, AutomationRunStatus::Completed)
        || task_kinds
            .target_session_for(&record.automation_id)
            .is_none()
    {
        return None;
    }
    let task_id = record.task_id.as_deref()?;
    let task = task_manager?.get_task(task_id).await.ok()?;
    if task.id != task_id || task.status != TaskStatus::Completed {
        return None;
    }
    delivery_result_summary(
        task_kinds,
        &record.automation_id,
        record,
        task.result_summary.as_deref(),
    )
}

fn map_scheduled_run_with_task(
    record: AutomationRunRecord,
    sessions: &SessionStore,
    read_state: &ScheduledRunReadStore,
    session_titles: &HashMap<String, String>,
    task_name: Option<String>,
    task_model: Option<String>,
    delivered_target: Option<String>,
) -> ScheduledRunDto {
    let session_id = owned_session_id_from_snapshot(&record, sessions, session_titles);
    let session_title = session_id
        .as_deref()
        .and_then(|id| session_titles.get(id).cloned())
        .filter(|title| title != "Scheduled run");
    let pinned = session_id
        .as_deref()
        .is_some_and(|id| sessions.is_pinned(id));
    let pinned_at = session_id.as_deref().and_then(|id| sessions.pinned_at(id));
    let archived = session_id
        .as_deref()
        .is_some_and(|id| sessions.is_hidden(id));
    let unread = matches!(record.status, AutomationRunStatus::Completed)
        && session_id.is_some()
        && !archived
        && !read_state.is_viewed(&record.automation_id, &record.id);
    ScheduledRunDto {
        id: record.id.clone(),
        automation_id: record.automation_id.clone(),
        session_id,
        scheduled_for: record.scheduled_for.to_rfc3339(),
        status: automation_run_status_label(&record.status),
        created_at: record.created_at.to_rfc3339(),
        ended_at: record.ended_at.map(|value| value.to_rfc3339()),
        thread_id: record.thread_id,
        // Round-27 review m3: old run records persisted before the fold discipline
        // landed still carry raw `<home>/...` text in their error field and would
        // leave verbatim through the success-path DTO — fold with the same primitive
        // on read (idempotent; already-folded text passes through unchanged).
        error: record
            .error
            .map(|error| crate::platform::paths::redact_storage_prefix(&error)),
        unread,
        session_title,
        pinned,
        pinned_at,
        archived,
        task_name,
        task_model,
        delivered_target,
    }
}

fn scheduled_session_titles(sessions: &SessionStore) -> Result<HashMap<String, String>> {
    Ok(sessions
        .list_scheduled()?
        .into_iter()
        .map(|metadata| (metadata.id, metadata.title))
        .collect())
}

fn paused_to_status(paused: bool) -> AutomationStatus {
    if paused {
        AutomationStatus::Paused
    } else {
        AutomationStatus::Active
    }
}

fn build_create_request(
    input: CreateScheduledTaskInput,
    default_model: String,
    allow_shell: bool,
) -> Result<CreateAutomationRequest, String> {
    // Legacy clients may still send these fields. Read and intentionally
    // discard them so they cannot become task-level execution policy.
    let _ = (
        &input.cwds,
        input.allow_shell,
        input.trust_mode,
        input.auto_approve,
    );
    let model = input
        .model
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(default_model);
    canonical_scheduled_mode(input.mode)?;
    // The workspace is assigned automatically from automation_id; clients cannot
    // supply or override the path.
    let status = paused_to_status(input.paused.unwrap_or(false));
    Ok(CreateAutomationRequest {
        name: input.name,
        prompt: input.prompt,
        rrule: input.rrule,
        cwds: Vec::new(),
        model: Some(model),
        // Pinvou's exact saved-model id is persisted in model-bindings.json
        // after AutomationManager allocates the id. These CodeWhale fields
        // address its provider registry and are not interchangeable with that id.
        model_provider: None,
        model_provider_id: None,
        mode: Some(SCHEDULED_EXECUTION_MODE.to_string()),
        // Permissions are not a scheduled-task user setting; the input fields are kept
        // only for legacy-call compatibility. Consistent with ordinary chat Yolo:
        // shell follows the global toggle, trust and auto-approve are on.
        allow_shell: Some(allow_shell),
        trust_mode: Some(true),
        // Non-bypassable approvals (rlm_eval/hook ask) are still intercepted by force_prompt.
        auto_approve: Some(true),
        delivery_mode: None,
        status: Some(status),
    })
}

fn build_update_request(
    input: UpdateScheduledTaskInput,
) -> Result<UpdateAutomationRequest, String> {
    let _ = (
        &input.cwds,
        input.allow_shell,
        input.trust_mode,
        input.auto_approve,
    );
    // The kind is a one-time property decided at creation: the update contract has no
    // kind (UpdateScheduledTaskInput lacks the field, and serde silently drops an extra
    // "kind" in the JSON), so the sidecar is never rewritten.
    canonical_scheduled_mode(input.mode)?;
    let status = input.paused.map(paused_to_status);
    Ok(UpdateAutomationRequest {
        name: input.name,
        prompt: input.prompt,
        rrule: input.rrule,
        // The directory concept was removed; cwds no longer accept updates (see build_create_request).
        cwds: None,
        model: input.model,
        // Exact Pinvou model selection is updated atomically in the companion
        // model binding store after this Automation record is saved.
        model_provider: None,
        model_provider_id: None,
        mode: Some(SCHEDULED_EXECUTION_MODE.to_string()),
        // Permissions no longer accept task-level updates.
        allow_shell: None,
        trust_mode: None,
        // Constantly YOLO; update requests may not change it (see build_create_request).
        auto_approve: None,
        delivery_mode: None,
        status,
    })
}

/// Scheduled tasks always run as YOLO (see `SCHEDULED_EXECUTION_MODE`; any `mode` in
/// create/update requests is unconditionally overridden downstream to that value), so
/// this function only validates input: empty/missing or explicit `"yolo"` passes,
/// everything else is rejected. The historical `agent`/`plan` acceptance arms were
/// meaningless — the downstream override to yolo silently discarded the user's input;
/// an explicit error is better.
fn canonical_scheduled_mode(mode: Option<String>) -> Result<(), String> {
    match mode.as_deref().map(str::trim) {
        None | Some("") | Some(SCHEDULED_EXECUTION_MODE) => Ok(()),
        Some(other) => Err(format!(
            "Scheduled tasks always run in '{SCHEDULED_EXECUTION_MODE}' mode, got '{other}'"
        )),
    }
}

/// Delivery-target validation for the `session_message` kind (None = not a
/// scheduled message). The target must be an existing ordinary session:
/// charset discipline keeps storage paths safe, isolated prefixes are
/// rejected because waking an unattended session on a schedule is the
/// recursion direction, and existence is probed so a typo fails at creation
/// instead of failing every future run. The executor re-checks isolation
/// before each delivery (the spool/store is not trusted).
fn canonical_message_target(
    sessions: &SessionStore,
    target: Option<&str>,
) -> Result<Option<String>, String> {
    // Absent = an ordinary task (the kind-derivation matrix's only silent
    // arm used to be here); an EXPLICIT blank is a client bug and errors
    // instead of silently downgrading to an ordinary task (review round-3
    // domain minor).
    let Some(raw) = target else {
        return Ok(None);
    };
    let target = raw.trim();
    if target.is_empty() {
        return Err("target_session cannot be blank: pass the session's id, or omit the field for an ordinary task".to_string());
    }
    super::message::validate_target_identity(target)
        .map_err(|error| format!("invalid target_session: {error}"))?;
    ensure_exact_message_target_exists(sessions, target)?;
    // Review round-4 B1 (creation arm) / round-5 M-A disposition: code/ACP
    // sessions load fine as native records, so the existence probe alone
    // would accept them — and every later fire would fail the executor's
    // delivery gate. Same sidecar-disk source (and the same narrower-than-
    // messaging parity delta) as the executor gate's comment states.
    let agents = crate::features::codex_acp::SessionAgentStore::load().map_err(|_| {
        "target_session could not be checked: session agent index unavailable".to_string()
    })?;
    if agents.backend(target).is_acp() || agents.is_code_session(target) {
        return Err(format!(
            "target_session {target} is an ACP/code session; deliver through the independent code page, not scheduled messages"
        ));
    }
    Ok(Some(target.to_string()))
}

/// Match the actual directory entry, not the host filesystem's case folding.
/// Only existence is needed here; loading a complete transcript is unnecessary.
pub(crate) fn ensure_exact_message_target_exists(
    sessions: &SessionStore,
    target: &str,
) -> Result<(), String> {
    let filename = format!("{target}.json");
    let entries = std::fs::read_dir(sessions.manager.sessions_dir())
        .map_err(|error| format!("target_session could not be checked: {error}"))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| format!("target_session could not be checked: {error}"))?;
        if entry.file_name() == std::ffi::OsStr::new(&filename)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            return Ok(());
        }
    }
    Err(format!("target_session not found: {target}"))
}

/// Kind allow-list: missing means an ordinary chat task; `memory_organize` is
/// the only explicitly nameable kind. A `session_message` task is created by
/// passing `target_session` (the kind is implied, never named) so the kind
/// and its delivery target cannot drift apart. Same style as
/// [`canonical_scheduled_mode`]: exact match after trimming, everything else
/// is rejected.
fn canonical_scheduled_kind(kind: Option<String>) -> Result<Option<String>, String> {
    let Some(kind) = kind else {
        return Ok(None);
    };
    let kind = kind.trim();
    match kind {
        SCHEDULED_TASK_KIND_MEMORY_ORGANIZE => Ok(Some(kind.to_string())),
        SCHEDULED_TASK_KIND_SESSION_MESSAGE => Err(
            "pass target_session to create a scheduled-message task; the kind itself is implied"
                .to_string(),
        ),
        _ => Err(format!(
            "Unsupported scheduled task kind '{kind}'; supported: 'memory_organize', or pass target_session for a scheduled-message task"
        )),
    }
}

fn automation_status_label(status: &deepseek_tui::automation_manager::AutomationStatus) -> String {
    match status {
        deepseek_tui::automation_manager::AutomationStatus::Active => "active",
        deepseek_tui::automation_manager::AutomationStatus::Paused => "paused",
    }
    .to_string()
}

fn automation_run_status_label(
    status: &deepseek_tui::automation_manager::AutomationRunStatus,
) -> String {
    match status {
        deepseek_tui::automation_manager::AutomationRunStatus::Queued => "queued",
        deepseek_tui::automation_manager::AutomationRunStatus::Running => "running",
        deepseek_tui::automation_manager::AutomationRunStatus::Completed => "completed",
        deepseek_tui::automation_manager::AutomationRunStatus::Failed => "failed",
        deepseek_tui::automation_manager::AutomationRunStatus::Canceled => "canceled",
    }
    .to_string()
}

fn is_every_day(days: &[Weekday]) -> bool {
    let all_days = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
        Weekday::Sat,
        Weekday::Sun,
    ];
    days.len() == all_days.len() && all_days.iter().all(|day| days.contains(day))
}

fn is_every_workday(days: &[Weekday]) -> bool {
    let workdays = [
        Weekday::Mon,
        Weekday::Tue,
        Weekday::Wed,
        Weekday::Thu,
        Weekday::Fri,
    ];
    days.len() == workdays.len() && workdays.iter().all(|day| days.contains(day))
}

fn weekday_label(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "周一",
        Weekday::Tue => "周二",
        Weekday::Wed => "周三",
        Weekday::Thu => "周四",
        Weekday::Fri => "周五",
        Weekday::Sat => "周六",
        Weekday::Sun => "周日",
    }
}

/// 每月 label for the canonical monthly cron shape (fixed minute, hour and
/// day-of-month with wildcard month and day-of-week); every other CRON
/// expression stays custom — the expression itself is shown instead of the
/// raw `FREQ=CRON;EXPR=…` rrule string (issue #821).
fn humanize_cron_expr(expr: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() == 5 && fields[3] == "*" && fields[4] == "*" {
        let (Ok(minute), Ok(hour), Ok(day)) = (
            fields[0].parse::<u32>(),
            fields[1].parse::<u32>(),
            fields[2].parse::<u32>(),
        ) else {
            return format!("自定义 CRON（{expr}）");
        };
        if minute <= 59 && hour <= 23 && (1..=31).contains(&day) {
            return format!("每月 {day} 日 {hour:02}:{minute:02}");
        }
    }
    format!("自定义 CRON（{expr}）")
}

fn humanize_rrule(rrule: &str) -> String {
    match AutomationSchedule::parse_rrule(rrule) {
        Ok(AutomationSchedule::Hourly {
            interval_hours,
            byday,
            anchor_hour,
            anchor_minute,
        }) => {
            let mut hourly = if interval_hours == 1 {
                "每小时".to_string()
            } else {
                format!("每 {interval_hours} 小时")
            };
            if let Some(hour) = anchor_hour {
                hourly.push_str(&format!(
                    " · {hour:02}:{:02} 起",
                    anchor_minute.unwrap_or(0)
                ));
            } else if let Some(minute) = anchor_minute {
                hourly.push_str(&format!(" · 第 {minute:02} 分"));
            }
            match byday {
                Some(days) if !days.is_empty() => {
                    let labels = if is_every_workday(&days) {
                        "工作日".to_string()
                    } else {
                        days.into_iter()
                            .map(weekday_label)
                            .collect::<Vec<_>>()
                            .join("、")
                    };
                    format!("{labels} {hourly}")
                }
                _ => hourly,
            }
        }
        Ok(AutomationSchedule::Weekly {
            byday,
            byhour,
            byminute,
        }) if is_every_day(&byday) => format!("每天 {byhour:02}:{byminute:02}"),
        Ok(AutomationSchedule::Weekly {
            byday,
            byhour,
            byminute,
        }) if is_every_workday(&byday) => format!("工作日 {byhour:02}:{byminute:02}"),
        Ok(AutomationSchedule::Weekly {
            byday,
            byhour,
            byminute,
        }) => {
            let days = byday
                .into_iter()
                .map(weekday_label)
                .collect::<Vec<_>>()
                .join("、");
            format!("{days} {byhour:02}:{byminute:02}")
        }
        Ok(AutomationSchedule::Once { at }) => format!(
            "一次性 {}",
            at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M")
        ),
        Ok(AutomationSchedule::Cron { expr }) => humanize_cron_expr(&expr),
        Err(_) => rrule.to_string(),
    }
}
/// Round-25 review MAJOR-1: this command shares the web allowlist with
/// `read_scheduled_task` and `list_scheduled_runs` (the bridge invokes it directly
/// via bridge-shared-helpers), and the inner automation chain carries `<home>/...`
/// absolute paths (automation_manager's read/parse/display context and
/// ensure_*_workspace's workspace context) that surface verbatim through
/// `{err:#}`. round-24 folded only the runs-listing member; all exits of the three
/// commands in the same lane (the non-CRUD read/write lane) now fold before leaving.
/// Round-27 review audited the CRUD/mutation lane that round-25 disclosed as a
/// "follow-up audit item" and confirmed it as a live leak (eight members such as
/// create/update/resume/run-now surfacing absolute paths through the same carriers);
/// this commit folds all exits of those eight members the same way, with the fold
/// counts pinned by `scheduled_crud_commands_arms_fold_storage_prefixes`.
pub async fn list_scheduled_tasks(
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<Vec<ScheduledTaskDto>, String> {
    state.reconcile_runs().await.map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to reconcile scheduled task runs: {err}"
        ))
    })?;
    let manager = state.automations.lock().await;
    ensure_all_automation_workspaces(&manager).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to prepare scheduled task workspaces: {err:#}"
        ))
    })?;
    let records = manager.list_automations().map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to list scheduled tasks: {err}"
        ))
    })?;
    let current_ids = records
        .iter()
        .map(|record| record.id.clone())
        .collect::<HashSet<_>>();
    // The listing above is a snapshot: a CLI task landing between it and the
    // compact merge would be retain-deleted (the kind loss silently
    // downgrades the task to an unattended chat run), so liveness for
    // unlisted ids is confirmed against the definitions still on disk — the
    // foundation re-reads each def per `get_automation`, which is exactly
    // the freshness compact's deletion oracle needs. A miss must be
    // distinguished from an error (round-36 review): `get_automation` also
    // fails on read I/O, a parse failure, or a newer schema — collapsing
    // those into "not live" would delete a kind record whose definition
    // still exists, the unsafe direction this oracle exists to prevent.
    // Walk the wrapped chain: a NotFound source is a genuine miss, every
    // other error lingers — fail closed, the same direction as the
    // scanner's walk-error veto.
    let is_live = |id: &str| match manager.get_automation(id) {
        Ok(_) => true,
        Err(error) => !is_not_found_error(&error),
    };
    if let Err(error) = state.model_bindings.compact(&current_ids, is_live) {
        log::warn!("Unable to compact scheduled model bindings: {error:#}");
    }
    if let Err(error) = state.task_kinds.compact(&current_ids, is_live) {
        log::warn!("Unable to compact scheduled task kinds: {error:#}");
    }
    if let Err(error) = state.ui_metadata.compact(&current_ids, is_live) {
        log::warn!("Unable to compact scheduled task UI metadata: {error:#}");
    }
    let session_titles = scheduled_session_titles(&state.sessions).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to list scheduled conversations: {err:#}"
        ))
    })?;
    records
        .into_iter()
        .map(|record| {
            map_scheduled_task_from_manager(
                &manager,
                record,
                &state.sessions,
                &state.read_state,
                &state.model_bindings,
                &state.task_kinds,
                &state.ui_metadata,
                Some(&session_titles),
            )
        })
        .collect::<Result<Vec<_>>>()
        .map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to read scheduled task runs: {err}"
            ))
        })
}
/// Round-25 review MAJOR-1 (same-lane folding; see `list_scheduled_tasks` docs for the discipline).
pub async fn read_scheduled_task(
    id: String,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledTaskDetailDto, String> {
    let manager = state.automations.lock().await;
    let record = manager.get_automation(&id).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to read scheduled task '{id}': {err}"
        ))
    })?;
    let record = ensure_automation_workspace(&manager, record).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to prepare scheduled task workspace '{id}': {err:#}"
        ))
    })?;
    let session_titles = scheduled_session_titles(&state.sessions).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to list scheduled conversations: {err:#}"
        ))
    })?;
    map_scheduled_task_from_manager(
        &manager,
        record,
        &state.sessions,
        &state.read_state,
        &state.model_bindings,
        &state.task_kinds,
        &state.ui_metadata,
        Some(&session_titles),
    )
    .map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to read scheduled task runs for '{id}': {err}"
        ))
    })
}
/// Round-24 review MAJOR-2: this command is on the web allowlist (the bridge
/// invokes it directly via bridge-shared-helpers), and the inner chain carries
/// `<home>/...` absolute paths — the automation chain's
/// `Failed to read {dir.display()}` context and read_run_file's read/parse path
/// context surfaced verbatim through `{err:#}` and reached the phone side bare via
/// bridge/relay (same defect as round-22 MAJOR-3's five session commands). All exits
/// now fold before leaving; non-path details (kind/id/counts) are kept. The source
/// pin lives in this file's test module:
/// list_scheduled_task_runs_arms_fold_storage_prefixes.
pub async fn list_scheduled_task_runs(
    id: String,
    limit: Option<usize>,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<Vec<ScheduledRunDto>, String> {
    state.reconcile_runs().await.map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to reconcile scheduled task runs: {err}"
        ))
    })?;
    let manager = state.automations.lock().await;
    let record = manager.get_automation(&id).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to read scheduled task '{id}': {err}"
        ))
    })?;
    let record = ensure_automation_workspace(&manager, record).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to prepare scheduled task workspace '{id}': {err:#}"
        ))
    })?;
    let records = manager.list_runs(&id, limit).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to list scheduled task runs for '{id}': {err}"
        ))
    })?;
    if limit.is_none() {
        compact_viewed_runs(&state.read_state, &id, &records);
    }
    let session_titles = scheduled_session_titles(&state.sessions).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to list scheduled conversations: {err:#}"
        ))
    })?;
    let task_name = record.name;
    let task_model = record.model;
    drop(manager);
    let mut output = Vec::with_capacity(records.len());
    for record in records {
        let summary =
            recorded_delivery_target(state.task_manager.as_ref(), &state.task_kinds, &record).await;
        output.push(map_scheduled_run_with_task(
            record,
            &state.sessions,
            &state.read_state,
            &session_titles,
            Some(task_name.clone()),
            task_model.clone(),
            summary,
        ));
    }
    Ok(output)
}

/// Return every retained scheduled run with a single reconciliation and a single
/// metadata scan. The frontend uses this for the global Scheduled Runs sidebar;
/// task-detail reads keep using `list_scheduled_task_runs`.
/// Round-25 review MAJOR-1 (same-lane folding; see `list_scheduled_tasks` docs for the discipline).
pub async fn list_scheduled_runs(
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<Vec<ScheduledRunDto>, String> {
    state.reconcile_runs().await.map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to reconcile scheduled task runs: {err}"
        ))
    })?;
    let mut records = Vec::new();
    let mut active_run_keys = HashSet::new();
    {
        let manager = state.automations.lock().await;
        let automations = manager.list_automations().map_err(|err| {
            crate::platform::paths::redact_storage_prefix(&format!(
                "Failed to list scheduled tasks: {err}"
            ))
        })?;
        for automation in automations {
            let runs = manager.list_runs(&automation.id, None).map_err(|err| {
                crate::platform::paths::redact_storage_prefix(&format!(
                    "Failed to list scheduled task runs for '{}': {err}",
                    automation.id
                ))
            })?;
            active_run_keys.extend(
                runs.iter()
                    .map(|run| (run.automation_id.clone(), run.id.clone())),
            );
            records.extend(
                runs.into_iter()
                    .map(|run| (run, Some(automation.name.clone()), automation.model.clone())),
            );
        }
    }
    for archived in state.history_archive.archived_tasks() {
        records.extend(
            archived
                .runs
                .into_iter()
                .filter(|run| {
                    !active_run_keys.contains(&(run.automation_id.clone(), run.id.clone()))
                })
                .map(|run| {
                    (
                        run,
                        Some(archived.task.name.clone()),
                        archived.task.model.clone(),
                    )
                }),
        );
    }
    let mut runs_by_automation = HashMap::<String, Vec<AutomationRunRecord>>::new();
    for (run, _, _) in &records {
        runs_by_automation
            .entry(run.automation_id.clone())
            .or_default()
            .push(run.clone());
    }
    for (automation_id, runs) in runs_by_automation {
        compact_viewed_runs(&state.read_state, &automation_id, &runs);
    }
    records.sort_by_key(|(run, _, _)| std::cmp::Reverse(run.scheduled_for));
    let session_titles = scheduled_session_titles(&state.sessions).map_err(|err| {
        crate::platform::paths::redact_storage_prefix(&format!(
            "Failed to list scheduled conversations: {err:#}"
        ))
    })?;
    let mut output = Vec::with_capacity(records.len());
    for (record, task_name, task_model) in records {
        let summary =
            recorded_delivery_target(state.task_manager.as_ref(), &state.task_kinds, &record).await;
        output.push(map_scheduled_run_with_task(
            record,
            &state.sessions,
            &state.read_state,
            &session_titles,
            task_name,
            task_model,
            summary,
        ));
    }
    Ok(output)
}
pub async fn create_scheduled_task(
    input: CreateScheduledTaskInput,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledTaskDto, String> {
    state.create_task(input).await
}
pub async fn update_scheduled_task(
    id: String,
    input: UpdateScheduledTaskInput,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledTaskDto, String> {
    state.update_task(id, input).await
}
pub async fn pause_scheduled_task(
    id: String,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledTaskDto, String> {
    state.pause_task(id).await
}
pub async fn resume_scheduled_task(
    id: String,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledTaskDto, String> {
    state.resume_task(id).await
}
pub async fn set_scheduled_task_pinned(
    id: String,
    pinned: bool,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledTaskDto, String> {
    state.set_task_pinned(id, pinned).await
}
pub async fn delete_scheduled_task(
    id: String,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<DeletedScheduledTaskDto, String> {
    state.delete_task(id).await
}
pub async fn run_scheduled_task_now(
    id: String,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledRunDto, String> {
    state.run_task_now(id).await
}
pub async fn mark_scheduled_run_viewed(
    automation_id: String,
    run_id: String,
    state: tauri::State<'_, ScheduledTaskState>,
) -> Result<ScheduledRunViewedDto, String> {
    state.mark_run_viewed(automation_id, run_id).await
}
pub fn scheduled_task_chat_prompt() -> Result<String, String> {
    Ok(SCHEDULED_TASK_CHAT_PROMPT.to_string())
}

#[cfg(test)]
// Tests borrow platform::paths::tests::ENV_LOCK (std Mutex) to serialize global env access;
// cargo test runs test threads in parallel, but env-writing tests are mutually serialized, and
// the lock is held across await only inside a current_thread runtime with no reentrant path,
// so it cannot deadlock.
#[allow(clippy::await_holding_lock)]
mod tests {
    use super::*;

    /// Round-24 review MAJOR-2 source pin: every error exit of the
    /// web-allowlisted list_scheduled_task_runs must fold the storage root before
    /// leaving. The window is the command body (terminator table same as the sibling
    /// pin); fold counts are pinned — a single-arm rollback used to stay green under
    /// contains-style pins (same class as the round-22 mutation A), so pure comment
    /// lines are filtered before counting (the round-23 compensating-mutation
    /// caliber: "single-arm rollback + a comment mention of the needle inside the
    /// window" used to stay green; trailing // mentions and block-comment mentions
    /// can still shield it — a disclosed residual). New error arms must adopt the
    /// fold and update the count in the same change (enumeration residual: a new
    /// unfolded arm is invisible to this pin).
    #[test]
    fn list_scheduled_task_runs_arms_fold_storage_prefixes() {
        let source = include_str!("tasks.rs");
        let start = source
            .find("pub async fn list_scheduled_task_runs(")
            .expect("list_scheduled_task_runs must exist");
        let body = &source[start..];
        let end = [
            // This file carries no real command attributes (commands are registered at
            // the app/commands layer); the architecture guard counts attribute text in
            // files outside app with a baseline of 0 — so the terminator is split via
            // concat!, keeping the source text from matching the guard's attribute
            // scan while preserving the terminator's full semantics.
            concat!("\n#[tauri::", "command]"),
            "\n#[cfg(test)]",
            "\npub async fn ",
            "\npub fn ",
            "\nfn ",
        ]
        .iter()
        .filter_map(|delimiter| body.find(delimiter))
        .min()
        .expect("list_scheduled_task_runs body must be terminated");
        let counted = crate::platform::test_support::comment_filtered(&body[..end]);
        let folds = counted
            .matches("crate::platform::paths::redact_storage_prefix(&format!(")
            .count();
        assert_eq!(
            folds, 5,
            "every error exit of web-allowlisted list_scheduled_task_runs \
             must fold the storage root before egress; a single-arm revert \
             previously stayed green under a contains-style marker (the \
             round-22 mutation-A class)"
        );
    }

    /// Round-25 review MAJOR-1 source pin: the three read/write commands in the same
    /// lane (list_scheduled_tasks / read_scheduled_task / list_scheduled_runs) still
    /// surfaced the automation chain's absolute-path context via bare `{err:#}`.
    /// Window/terminator/comment filtering is the same set as the runs-listing pin
    /// above; per-command fold counts are pinned (5/4/4) so a single-arm rollback
    /// turns red. New error arms must adopt the fold and update the count; CRUD/
    /// mutation lane members fold the same way since round-27, counted by the
    /// dedicated pin below.
    #[test]
    fn scheduled_read_list_commands_arms_fold_storage_prefixes() {
        let source = include_str!("tasks.rs");
        for (name, expected) in [
            ("list_scheduled_tasks", 5),
            ("read_scheduled_task", 4),
            ("list_scheduled_runs", 4),
        ] {
            let finder = format!("pub async fn {name}(");
            let start = source
                .find(&finder)
                .unwrap_or_else(|| panic!("{name} must exist"));
            let body = &source[start..];
            let end = [
                concat!("\n#[tauri::", "command]"),
                "\n#[cfg(test)]",
                "\npub async fn ",
                "\npub fn ",
                "\nfn ",
            ]
            .iter()
            .filter_map(|delimiter| body.find(delimiter))
            .min()
            .unwrap_or_else(|| panic!("{name} body must be terminated"));
            let counted = crate::platform::test_support::comment_filtered(&body[..end]);
            let folds = counted
                .matches("crate::platform::paths::redact_storage_prefix(&format!(")
                .count();
            assert_eq!(
                folds, expected,
                "every error exit of web-allowlisted {name} must fold the \
                 storage root before egress; the read/list lane previously \
                 leaked automation-chain absolute paths while only the \
                 runs-listing member was folded (round-25 MAJOR-1)"
            );
        }
    }

    /// Round-27 review M1 source pin: the eight CRUD/mutation-lane members
    /// (create/update/delete/pause/resume/pin/run-now/mark-viewed) that round-25
    /// disclosed as a "follow-up audit item" were audited and confirmed as a live
    /// leak — same carriers as the read/write lane (ensure_*_workspace's
    /// workspace.display(), automation_manager's save/delete/read path.display(),
    /// the kind sidecar's path.display()), all on the web allowlist with error
    /// strings reaching the phone verbatim via complete_rpc. This commit folds every
    /// exit; this pin fixes each command's fold count per command window (the needle
    /// is the fold primitive's fully qualified prefix, compatible with both the
    /// `&format!` and `&error.to_string()` assemblies), with window/terminator/
    /// comment filtering under the same discipline as the read/write-lane pin above.
    /// New error arms must adopt the fold and update the count; a single-arm rollback
    /// turns red.
    #[test]
    fn scheduled_crud_commands_arms_fold_storage_prefixes() {
        let source = include_str!("tasks.rs");
        for (name, expected) in [
            ("create_task", 5),
            ("update_task", 7),
            ("pause_task", 2),
            ("resume_task", 3),
            ("set_task_pinned", 2),
            ("delete_task", 1),
            ("run_task_now", 4),
            ("mark_run_viewed", 4),
        ] {
            let finder = format!("    async fn {name}(");
            let start = source
                .find(&finder)
                .unwrap_or_else(|| panic!("{name} must exist"));
            let body = &source[start..];
            let end = [
                concat!("\n#[tauri::", "command]"),
                "\n#[cfg(test)]",
                "\n    async fn ",
                "\n    fn ",
                // Round-28 review MINOR-7: visibility-qualified forms of the next
                // method were previously missing from the terminator table —
                // mark_run_viewed's window spilled into pub(crate)
                // delete_run_for_session (harmless today, but a fold added inside the
                // spilled segment would count false-red, and move-one-add-another
                // shuffles would count false-green). All three pub forms added.
                "\n    pub(crate) async fn ",
                "\n    pub(crate) fn ",
                "\n    pub fn ",
                "\n}\n",
            ]
            .iter()
            .filter_map(|delimiter| body.find(delimiter))
            .min()
            .unwrap_or_else(|| panic!("{name} body must be terminated"));
            let counted = crate::platform::test_support::comment_filtered(&body[..end]);
            let folds = counted
                .matches("crate::platform::paths::redact_storage_prefix(&")
                .count();
            assert_eq!(
                folds, expected,
                "every error exit of web-allowlisted {name} must fold the \
                 storage root before egress; the CRUD/mutation lane leaked \
                 automation-chain absolute paths under a pending-verification \
                 disclosure that its own cited carriers already disproved \
                 (round-27 M1)"
            );
        }
    }
    /// The terminal-run prune seeds/asserts are cap-relative (they read the
    /// constant), so the 50→500 raise shipped without anything holding the
    /// VALUE — pin the shipped literal (r6 review, same rationale as the
    /// retention pins).
    #[test]
    fn scheduled_terminal_run_history_cap_stays_at_500() {
        assert_eq!(MAX_TERMINAL_RUNS_PER_AUTOMATION, 500);
    }

    #[test]
    fn scheduled_limits_do_not_apply_the_two_minute_foundation_idle_cutoff() {
        let limits = scheduled_execution_limits();

        assert_eq!(limits.wall_time, Duration::from_secs(30 * 60));
        assert_eq!(limits.idle_progress, Duration::from_secs(31 * 60));
        assert!(
            limits.idle_progress > limits.wall_time,
            "a healthy silent local-model turn must reach the wall deadline first"
        );
        assert_eq!(limits.cancel_grace, Duration::from_secs(5));
        assert_eq!(limits.persist_debounce, Duration::from_millis(250));
    }

    impl ScheduledTaskState {
        async fn create_for_test(
            &self,
            input: CreateScheduledTaskInput,
        ) -> Result<ScheduledTaskDto, String> {
            self.create_task(input).await
        }

        async fn update_for_test(
            &self,
            id: String,
            input: UpdateScheduledTaskInput,
        ) -> Result<ScheduledTaskDto, String> {
            self.update_task(id, input).await
        }

        async fn pause_for_test(&self, id: String) -> Result<ScheduledTaskDto, String> {
            self.pause_task(id).await
        }

        async fn resume_for_test(&self, id: String) -> Result<ScheduledTaskDto, String> {
            self.resume_task(id).await
        }

        async fn set_pinned_for_test(
            &self,
            id: String,
            pinned: bool,
        ) -> Result<ScheduledTaskDto, String> {
            self.set_task_pinned(id, pinned).await
        }

        async fn delete_for_test(&self, id: String) -> Result<DeletedScheduledTaskDto, String> {
            self.delete_task(id).await
        }
    }

    fn temp_home() -> std::path::PathBuf {
        // Mix in the in-process atomic counter to keep pure-nanosecond names from
        // colliding under high concurrency (18 tests share this helper's prefix and
        // some do not hold ENV_LOCK, so concurrent same-named directories would delete
        // each other's files).
        let dir = std::env::temp_dir().join(format!(
            "pinvou3-scheduled-tasks-test-{}-{}",
            std::process::id(),
            crate::bridge::paths::tests::unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("create temp home");
        dir
    }

    /// A `ScheduledTaskState` with no task runtime over the caller's temp
    /// `PINVOU3_HOME`: boots the session store and opens the four sidecar
    /// stores and the automation manager at their production paths. Callers
    /// hold ENV_LOCK and have already pointed `PINVOU3_HOME` at the temp dir.
    fn state_without_task_manager() -> ScheduledTaskState {
        let sessions = SessionStore::boot().expect("session store");
        sessions
            .reconcile_scheduled_profiles()
            .expect("reconcile scheduled profiles");
        ScheduledTaskState {
            automations: Arc::new(tokio::sync::Mutex::new(
                AutomationManager::open(scheduled_automation_root()).expect("automations"),
            )),
            task_manager: None,
            sessions,
            read_state: ScheduledRunReadStore::open(
                crate::platform::paths::scheduled_run_read_state_path(),
            )
            .expect("read state"),
            model_bindings: ScheduledTaskModelBindingStore::open(scheduled_model_bindings_path())
                .expect("model bindings"),
            task_kinds: ScheduledTaskKindStore::open(scheduled_task_kinds_path())
                .expect("task kinds"),
            ui_metadata: ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path())
                .expect("ui metadata"),
            history_archive: ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
                .expect("history archive"),
            operation_locks: Arc::new(ParkingMutex::new(HashMap::new())),
            pool: None,
            fallback_model: default_automation_model(None),
            scheduler_cancel: None,
            scheduler_handle: Arc::new(SyncMutex::new(None)),
            retention_handle: Arc::new(SyncMutex::new(None)),
            creation_watch: Arc::new(SyncMutex::new(None)),
        }
    }

    #[test]
    fn message_updates_refuse_unreadable_kinds_before_mutation_and_reject_bad_agent_index() {
        crate::platform::test_support::with_temp_home("message-strict-update", || {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
                let state = state_without_task_manager();
                std::fs::create_dir_all(state.sessions.manager.sessions_dir()).unwrap();
                std::fs::write(state.sessions.manager.sessions_dir().join("target001.json"), "{}").unwrap();
                let input = serde_json::json!({"name":"Message", "prompt":"original", "rrule":"FREQ=HOURLY", "paused":true, "targetSession":"target001"});
                let created = state.create_task(serde_json::from_value(input.clone()).unwrap()).await.unwrap();
                let path = scheduled_task_kinds_path();
                let valid_kinds = std::fs::read(&path).unwrap();
                let before = state.automations.lock().await.get_automation(&created.id).unwrap();
                std::fs::write(&path, "{broken").unwrap();
                let error = state.update_task(created.id.clone(), serde_json::from_value(serde_json::json!({"name":"changed", "prompt":"x".repeat(SCHEDULED_MESSAGE_MAX_CHARS + 1)})).unwrap()).await.unwrap_err();
                assert!(error.contains("metadata unavailable"), "{error}");
                let after = state.automations.lock().await.get_automation(&created.id).unwrap();
                assert_eq!(after.name, before.name);
                assert_eq!(after.prompt, before.prompt);
                std::fs::write(&path, valid_kinds).unwrap();
                let error = state.update_task(created.id.clone(), serde_json::from_value(serde_json::json!({"prompt":"x".repeat(SCHEDULED_MESSAGE_MAX_CHARS + 1)})).unwrap()).await.unwrap_err();
                assert!(error.contains("character limit"), "{error}");
                let workspace = scheduled_task_internal_workspace(&created.id);
                std::fs::remove_dir_all(&workspace).unwrap();
                std::fs::write(&workspace, "obstructed").unwrap();
                let error = state.update_task(created.id.clone(), serde_json::from_value(serde_json::json!({"name":"changed", "prompt":"changed body", "targetSession":"target001"})).unwrap()).await.unwrap_err();
                assert!(error.contains("workspace"), "{error}");
                let after = state.automations.lock().await.get_automation(&created.id).unwrap();
                assert_eq!(after.name, before.name);
                assert_eq!(after.prompt, before.prompt);
                assert_eq!(state.task_kinds.target_session_for(&created.id).as_deref(), Some("target001"));
                std::fs::write(crate::platform::paths::pinvou3_home().join("session-agents.json"), "{broken").unwrap();
                let error = state.create_task(serde_json::from_value(input).unwrap()).await.unwrap_err();
                assert!(error.contains("index unavailable"), "{error}");
                assert_eq!(state.automations.lock().await.list_automations().unwrap().len(), 1);
            });
        });
    }

    // ── VersionedJsonStore<T> shared core (three stores merged) ──────────────────
    // This group covers the pre-merge behavioral contracts: opening empty / reading
    // the current version directly / migrating an old version / quarantining corrupt
    // JSON / atomic persist; and distinguishes the Rename and LogInPlace strategies.
    #[test]
    fn versioned_json_store_open_empty_uses_default_registry() {
        let dir = temp_home();
        let path = dir.join("empty-read-state.json");
        let store = VersionedJsonStore::<ScheduledRunReadRegistry>::open(path.clone())
            .expect("open missing file");
        assert!(store.registry.read().viewed_runs.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versioned_json_store_open_current_version_passes_through() {
        let dir = temp_home();
        let path = dir.join("current.json");
        let mut registry = ScheduledRunReadRegistry::default();
        registry.viewed_runs.insert(
            "automation-1".to_string(),
            HashSet::from(["run-1".to_string()]),
        );
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&registry).expect("serialize"),
        )
        .expect("write registry");

        let store = VersionedJsonStore::<ScheduledRunReadRegistry>::open(path)
            .expect("open current-version payload");
        let guard = store.registry.read();
        assert_eq!(
            guard.viewed_runs.get("automation-1"),
            Some(&HashSet::from(["run-1".to_string()]))
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versioned_json_store_open_old_version_migrates_and_repersists() {
        let dir = temp_home();
        let path = dir.join("old-ui-metadata.json");
        // Old version (0 < current 1) with tasks kept; triggers migrate.
        let legacy = serde_json::json!({
            "schema_version": 0,
            "tasks": {
                "automation-1": {
                    "pinned": true,
                    "pinned_at": "2024-01-01T00:00:00Z",
                    "updated_at": "2024-01-01T00:00:00Z"
                }
            }
        });
        std::fs::write(&path, legacy.to_string()).expect("write legacy payload");

        let store = VersionedJsonStore::<ScheduledTaskUiMetadataRegistry>::open(path.clone())
            .expect("open old-version payload");
        let guard = store.registry.read();
        assert_eq!(
            guard.schema_version,
            SCHEDULED_TASK_UI_METADATA_SCHEMA_VERSION
        );
        assert!(guard.tasks.contains_key("automation-1"));
        drop(guard);

        // After migration the file has been re-persisted at the current version.
        let repersisted: ScheduledTaskUiMetadataRegistry =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read repersisted"))
                .expect("parse repersisted");
        assert_eq!(
            repersisted.schema_version,
            SCHEDULED_TASK_UI_METADATA_SCHEMA_VERSION
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versioned_json_store_open_corrupt_json_keeps_log_in_place_store() {
        let dir = temp_home();
        let path = dir.join("corrupt-ui-metadata.json");
        std::fs::write(&path, "{ definitely-not-json").expect("write corrupt payload");

        let store = VersionedJsonStore::<ScheduledTaskUiMetadataRegistry>::open(path.clone())
            .expect("corrupt payload must not block startup");
        assert!(store.registry.read().tasks.is_empty());
        // LogInPlace strategy: the original file is not moved away.
        assert!(
            path.exists(),
            "log-in-place store must leave the offending file untouched"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn versioned_json_store_persist_writes_atomically_and_roundtrips() {
        let dir = temp_home();
        let path = dir.join("persist-model-bindings.json");
        let store = VersionedJsonStore::<ScheduledTaskModelBindingRegistry>::open(path.clone())
            .expect("open fresh store");

        let mut registry = store.registry.read().clone();
        registry.tasks.insert(
            "automation-1".to_string(),
            ScheduledTaskModelBinding {
                model_id: "model-id-1".to_string(),
                model: "model-1".to_string(),
                updated_at: "2024-01-01T00:00:00Z".to_string(),
            },
        );
        store.persist(&registry).expect("persist registry");

        let reloaded: ScheduledTaskModelBindingRegistry =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("read persisted"))
                .expect("parse persisted");
        assert_eq!(
            reloaded
                .tasks
                .get("automation-1")
                .map(|binding| binding.model_id.clone()),
            Some("model-id-1".to_string())
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_task_kind_store_round_trips_and_normalizes_unrecognized_kinds() {
        let dir = temp_home();
        let path = dir.join("task-kinds.json");
        let store = ScheduledTaskKindStore::open(path.clone()).expect("open kind store");
        assert_eq!(store.kind_for("automation-1"), None, "empty registry");

        store
            .set_kind(
                "automation-1",
                Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE.to_string()),
            )
            .expect("set kind");
        assert_eq!(
            store.kind_for("automation-1").as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );

        let reopened = ScheduledTaskKindStore::open(path.clone()).expect("reopen kind store");
        assert_eq!(
            reopened.kind_for("automation-1").as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE),
            "kind must persist across restart"
        );

        // Unsupported kinds (legacy leftovers or hand-written) read back as an ordinary
        // chat task.
        let mut registry = reopened.registry.read().clone();
        registry.tasks.insert(
            "automation-legacy".to_string(),
            ScheduledTaskKindEntry {
                kind: "legacy_kind".to_string(),
                target_session: None,
                updated_at: "2026-01-01T00:00:00Z".to_string(),
            },
        );
        reopened.persist(&registry).expect("persist legacy kind");
        let reloaded =
            ScheduledTaskKindStore::open(path.clone()).expect("reload legacy kind store");
        assert_eq!(reloaded.kind_for("automation-legacy"), None);
        assert_eq!(
            reloaded.kind_for("automation-1").as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );
        // The executor-facing lookup distinguishes an unsupported value (fail
        // the run) from no entry at all (ordinary chat task).
        assert_eq!(
            reloaded.kind_lookup_for("automation-legacy"),
            ScheduledTaskKindLookup::Unsupported("legacy_kind".to_string()),
            "an unsupported stored kind must not degrade to a chat task"
        );
        assert_eq!(
            reloaded.kind_lookup_for("automation-1"),
            ScheduledTaskKindLookup::MemoryOrganize
        );
        assert_eq!(
            reloaded.kind_lookup_for("automation-missing"),
            ScheduledTaskKindLookup::Chat
        );

        // set_kind(None) removes the record, back to an ordinary chat task.
        reloaded.set_kind("automation-1", None).expect("clear kind");
        assert_eq!(reloaded.kind_for("automation-1"), None);
        let cleared = ScheduledTaskKindStore::open(path).expect("reopen cleared store");
        assert_eq!(cleared.kind_for("automation-1"), None);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn kind_lookup_honors_a_record_written_by_another_process_after_open() {
        // This sidecar is co-owned by the CLI (`pinvou scheduled create --kind
        // memory-organize`) and this process, while the registry is read only once in
        // open(); the infrastructure scan re-reads task definitions from disk every
        // tick. A kind written by the CLI after app startup must therefore still be
        // seen — otherwise the task would be treated as an ordinary chat task and run
        // its kind-specific prompt in an unattended full-permission Yolo session,
        // which is exactly the unsafe direction.
        let dir = temp_home();
        let path = dir.join("foreign-writer-task-kinds.json");
        let store = ScheduledTaskKindStore::open(path.clone()).expect("open kind store");
        assert_eq!(
            store.kind_lookup_for("automation-cli"),
            ScheduledTaskKindLookup::Chat,
            "nothing on disk yet"
        );

        // Written straight to the path, bypassing this handle: exactly what the
        // separate CLI process does.
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema_version": SCHEDULED_TASK_KIND_SCHEMA_VERSION,
                "tasks": {
                    "automation-cli": {
                        "kind": SCHEDULED_TASK_KIND_MEMORY_ORGANIZE,
                        "updated_at": "2026-01-01T00:00:00Z"
                    }
                }
            }))
            .expect("serialize foreign registry"),
        )
        .expect("write foreign registry");

        assert_eq!(
            store.kind_lookup_for("automation-cli"),
            ScheduledTaskKindLookup::MemoryOrganize,
            "a kind record written after open() must not degrade to a chat task"
        );
        assert_eq!(
            store.kind_lookup_for("automation-missing"),
            ScheduledTaskKindLookup::Chat,
            "an id that is absent on disk too is still an ordinary chat task"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_history_archive_migrates_legacy_full_task_to_minimal_snapshot() {
        let dir = temp_home();
        let path = dir.join("legacy-history-archive.json");
        let legacy = serde_json::json!({
            "schema_version": 1,
            "tasks": {
                "automation-1": {
                    "task": {
                        "id": "automation-1",
                        "name": "Legacy task",
                        "model": "legacy-model",
                        "prompt": "private prompt that must not survive migration",
                        "cwds": ["C:/private/workspace"],
                        "allow_shell": true,
                        "trust_mode": true
                    },
                    "runs": [],
                    "deleted_at": "2026-01-01T00:00:00Z"
                }
            }
        });
        std::fs::write(&path, legacy.to_string()).expect("write legacy archive");

        let store = ScheduledHistoryArchiveStore::open(path.clone()).expect("migrate archive");
        let archived = store.archived_tasks();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].task.id, "automation-1");
        assert_eq!(archived[0].task.name, "Legacy task");
        assert_eq!(archived[0].task.model.as_deref(), Some("legacy-model"));

        let persisted: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(&path).expect("read migrated history archive"),
        )
        .expect("parse migrated history archive");
        assert_eq!(
            persisted["schema_version"],
            SCHEDULED_HISTORY_ARCHIVE_SCHEMA_VERSION
        );
        let snapshot = &persisted["tasks"]["automation-1"]["task"];
        assert!(snapshot.get("prompt").is_none());
        assert!(snapshot.get("cwds").is_none());
        assert!(snapshot.get("allow_shell").is_none());
        assert!(snapshot.get("trust_mode").is_none());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_history_archive_skips_only_corrupt_entries_and_runs() {
        let dir = temp_home();
        let path = dir.join("partially-corrupt-history-archive.json");
        let payload = serde_json::json!({
            "schema_version": SCHEDULED_HISTORY_ARCHIVE_SCHEMA_VERSION,
            "tasks": {
                "automation-good": {
                    "task": {
                        "id": "automation-good",
                        "name": "Retained task",
                        "model": "retained-model"
                    },
                    "runs": [
                        {
                            "id": "run-good",
                            "automation_id": "automation-good",
                            "scheduled_for": "2026-01-01T00:00:00Z",
                            "status": "completed",
                            "created_at": "2026-01-01T00:00:00Z"
                        },
                        { "id": 42, "not": "a valid run" }
                    ],
                    "deleted_at": "2026-01-01T00:00:00Z"
                },
                "automation-bad": {
                    "task": { "id": 42 },
                    "runs": [],
                    "deleted_at": "2026-01-01T00:00:00Z"
                }
            }
        });
        std::fs::write(&path, payload.to_string()).expect("write partial archive");

        let store = ScheduledHistoryArchiveStore::open(path.clone())
            .expect("one corrupt entry must not quarantine the whole archive");
        let archived = store.archived_tasks();
        assert_eq!(archived.len(), 1);
        assert_eq!(archived[0].task.id, "automation-good");
        assert_eq!(archived[0].runs.len(), 1);
        assert_eq!(archived[0].runs[0].id, "run-good");
        assert!(path.exists(), "the valid archive file must remain in place");
        assert!(
            std::fs::read_dir(&dir)
                .expect("read archive directory")
                .filter_map(|entry| entry.ok())
                .all(|entry| {
                    // Both naming generations: the app's platform quarantine
                    // (.corrupt-, #817 B4) and the CLI's .invalid-.
                    let entry_file_name = entry.file_name();
                    let name = entry_file_name.to_string_lossy();
                    !name.contains(".invalid-") && !name.contains(".corrupt-")
                }),
            "partial item damage must not quarantine valid history"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_task_root_uses_pinvou_home() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        assert_eq!(scheduled_automation_root(), dir.join("automations"));
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn engine_automation_archive_removal_is_scoped_and_safe() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let automations = dir.join("automations");
        let archive = automations.join("archive").join("task-1");
        std::fs::create_dir_all(&archive).unwrap();
        std::fs::write(archive.join("run.json"), b"{}").unwrap();
        let sibling_archive = automations.join("archive").join("task-2");
        std::fs::create_dir_all(&sibling_archive).unwrap();
        std::fs::write(sibling_archive.join("run.json"), b"{}").unwrap();
        // Sentinels at the traversal targets prove the unsafe ids are rejected.
        let escaped_sibling = automations.join("outside");
        std::fs::create_dir_all(&escaped_sibling).unwrap();
        std::fs::write(escaped_sibling.join("keep.txt"), b"keep").unwrap();
        let escaped_home = dir.join("outside");
        std::fs::create_dir_all(&escaped_home).unwrap();
        std::fs::write(escaped_home.join("keep.txt"), b"keep").unwrap();

        assert!(is_single_normal_storage_id("task-1"));
        assert!(is_single_normal_storage_id("任务-é"));
        for unsafe_id in [
            "",
            "..",
            "../outside",
            "../../outside",
            "nested/task",
            "/abs",
        ] {
            assert!(
                !is_single_normal_storage_id(unsafe_id),
                "unsafe id {unsafe_id:?} must be rejected"
            );
            ScheduledTaskState::remove_engine_automation_archive(unsafe_id).unwrap();
        }
        // Non-ASCII ids are valid single components and must still be cleaned.
        let unicode_archive = automations.join("archive").join("任务-é");
        std::fs::create_dir_all(&unicode_archive).unwrap();
        std::fs::write(unicode_archive.join("run.json"), b"{}").unwrap();
        ScheduledTaskState::remove_engine_automation_archive("任务-é").unwrap();
        assert!(!unicode_archive.exists());

        ScheduledTaskState::remove_engine_automation_archive("task-1").unwrap();
        assert!(!archive.exists());
        assert!(
            sibling_archive.exists(),
            "only the named archive is removed"
        );
        assert!(automations.join("archive").exists());
        assert!(
            escaped_sibling.join("keep.txt").exists(),
            "../outside traversal target must remain untouched"
        );
        assert!(
            escaped_home.join("keep.txt").exists(),
            "../../outside traversal target must remain untouched"
        );
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn humanize_rrule_labels() {
        let cases = [
            (
                "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR,SA,SU;BYHOUR=8;BYMINUTE=30",
                "每天 08:30",
            ),
            (
                "FREQ=WEEKLY;BYDAY=MO,TU,WE,TH,FR;BYHOUR=9;BYMINUTE=0",
                "工作日 09:00",
            ),
            ("FREQ=HOURLY;INTERVAL=6", "每 6 小时"),
            (
                "FREQ=HOURLY;INTERVAL=2;BYHOUR=8;BYMINUTE=30",
                "每 2 小时 · 08:30 起",
            ),
            ("FREQ=HOURLY;INTERVAL=2;BYDAY=MO,TU", "周一、周二 每 2 小时"),
            (
                "FREQ=HOURLY;INTERVAL=2;BYDAY=MO,TU,WE,TH,FR",
                "工作日 每 2 小时",
            ),
        ];
        for (rrule, expected) in cases {
            assert_eq!(humanize_rrule(rrule), expected, "rrule: {rrule}");
        }
        // One-shot tasks must not surface the raw rrule string; show the
        // target moment in the local timezone instead.
        assert_eq!(
            humanize_rrule("FREQ=ONCE;AT=2100-01-01T09:30"),
            "一次性 2100-01-01 09:30"
        );
        // Issue #821: CRON tasks get a 每月 label for the canonical monthly
        // shape and the expression itself (not the raw FREQ=CRON;… rrule)
        // for everything else.
        assert_eq!(
            humanize_rrule("FREQ=CRON;EXPR=30 9 1 * *"),
            "每月 1 日 09:30"
        );
        assert_eq!(
            humanize_rrule("FREQ=CRON;EXPR=0 9-18 1,15 * MON-FRI"),
            "自定义 CRON（0 9-18 1,15 * MON-FRI）"
        );
        assert_eq!(
            humanize_rrule("FREQ=CRON;EXPR=05 08 31 * *"),
            "每月 31 日 08:05"
        );
    }

    // ── Cascade for deleting one scheduled run ────────────────────────────────────────
    //
    // Build a real fixture: automation + two run_now invocations, each creating a real
    // sched-* session through the executor and linking it via ThreadCreated, with the
    // base generating a real Task per run. Then delete the first run's conversation and
    // verify "this one is gone" and "everything else stays".

    /// Direct implementation of the base TaskExecutor: creates a real scheduled
    /// session and reports ThreadCreated. Never touches the engine, so no EnginePool
    /// is needed. With `hold` set, it hangs after creating the session instead of
    /// returning, producing a run that is **genuinely** stuck in Running — hand-editing
    /// the on-disk state would be written back by reconcile_runs (per the Task status)
    /// in the delete path and could not test the refusal.
    struct SessionCreatingExecutor {
        sessions: SessionStore,
        hold: Option<Arc<tokio::sync::Notify>>,
        result_text: Option<String>,
    }

    #[async_trait::async_trait]
    impl deepseek_tui::task_manager::TaskExecutor for SessionCreatingExecutor {
        async fn execute(
            &self,
            task: deepseek_tui::task_manager::ExecutionTask,
            events: tokio::sync::mpsc::Sender<deepseek_tui::task_manager::TaskExecutionEvent>,
            _cancel: CancellationToken,
        ) -> deepseek_tui::task_manager::TaskExecutionResult {
            use crate::features::sessions::{ScheduledRunMode, ScheduledRunProfile};
            let automation_id = task
                .conversation_key()
                .unwrap_or_else(|| task.id())
                .to_string();
            let session = self
                .sessions
                .create_scheduled_run(ScheduledRunProfile {
                    task_id: automation_id,
                    model: "cascade-model".to_string(),
                    model_id: None,
                    workspace: task.workspace().to_path_buf(),
                    mode: ScheduledRunMode::Yolo,
                    allow_shell: false,
                    trust_mode: true,
                    auto_approve: true,
                })
                .expect("create scheduled session");
            let _ = events
                .send(
                    deepseek_tui::task_manager::TaskExecutionEvent::ThreadCreated {
                        thread_id: session.metadata.id.clone(),
                    },
                )
                .await;
            if let Some(hold) = &self.hold {
                hold.notified().await;
            }
            deepseek_tui::task_manager::TaskExecutionResult {
                status: TaskStatus::Completed,
                result_text: self
                    .result_text
                    .clone()
                    .or_else(|| Some("cascade fixture run".to_string())),
                error: None,
                terminal_reason: deepseek_tui::task_manager::TaskTerminalReason::Completed,
            }
        }
    }

    /// The conversation-deletion step injected into delete_run_for_session_with. The
    /// production implementation is EnginePool (turn gate + evict + the same store
    /// call); only the store call is kept here.
    struct StoreConversationDeleter(SessionStore);

    #[async_trait::async_trait]
    impl ScheduledConversationDeleter for StoreConversationDeleter {
        async fn delete_scheduled_conversation(
            &self,
            session_id: &str,
            expected_task_id: &str,
        ) -> Result<()> {
            self.0.delete_scheduled_run(session_id, expected_task_id)
        }
    }

    struct FailingConversationDeleter;

    #[async_trait::async_trait]
    impl ScheduledConversationDeleter for FailingConversationDeleter {
        async fn delete_scheduled_conversation(
            &self,
            _session_id: &str,
            _expected_task_id: &str,
        ) -> Result<()> {
            bail!("injected conversation deletion failure")
        }
    }

    struct UnexpectedConversationDeleter;

    #[async_trait::async_trait]
    impl ScheduledConversationDeleter for UnexpectedConversationDeleter {
        async fn delete_scheduled_conversation(
            &self,
            _session_id: &str,
            _expected_task_id: &str,
        ) -> Result<()> {
            panic!("conversation deletion must not run before the archive commit")
        }
    }

    /// Waits until the target run has both a linked session and its status in place.
    /// `want_terminal=false` is for the holding executor: the run then stays in
    /// Running.
    ///
    /// Every round must reconcile first: a Run record's thread_id / status do not
    /// change by themselves — reconcile_run_statuses syncs them from the base Task
    /// (triggered by ScheduledTaskState::reconcile_runs on the production path).
    async fn wait_for_linked_run(
        automations: &SharedAutomationManager,
        task_manager: &SharedTaskManager,
        automation_id: &str,
        run_id: &str,
        want_terminal: bool,
    ) -> AutomationRunRecord {
        for _ in 0..400 {
            reconcile_run_statuses_shared(automations, task_manager)
                .await
                .expect("reconcile run statuses");
            let run = {
                let manager = automations.lock().await;
                manager
                    .list_runs(automation_id, None)
                    .expect("list runs")
                    .into_iter()
                    .find(|run| run.id == run_id)
            };
            if let Some(run) = run {
                let status_ready = if want_terminal {
                    matches!(run.status, AutomationRunStatus::Completed)
                } else {
                    matches!(run.status, AutomationRunStatus::Running)
                };
                if run.thread_id.is_some() && status_ready {
                    return run;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for run {run_id} (want_terminal={want_terminal})");
    }

    struct CascadeFixture {
        state: ScheduledTaskState,
        deleter: StoreConversationDeleter,
        task_manager: SharedTaskManager,
        automation_id: String,
        hold: Option<Arc<tokio::sync::Notify>>,
    }

    async fn cascade_fixture(hold: Option<Arc<tokio::sync::Notify>>) -> CascadeFixture {
        cascade_fixture_with_result(hold, None).await
    }

    async fn cascade_fixture_with_result(
        hold: Option<Arc<tokio::sync::Notify>>,
        result_text: Option<String>,
    ) -> CascadeFixture {
        let sessions = SessionStore::boot().expect("session store");
        let read_state =
            ScheduledRunReadStore::open(crate::platform::paths::scheduled_run_read_state_path())
                .expect("read state");
        let model_bindings = ScheduledTaskModelBindingStore::open(scheduled_model_bindings_path())
            .expect("model bindings");
        let task_kinds =
            ScheduledTaskKindStore::open(scheduled_task_kinds_path()).expect("task kinds");
        let ui_metadata = ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path())
            .expect("ui metadata");
        let manager = AutomationManager::open(scheduled_automation_root()).expect("automations");
        let automations: SharedAutomationManager = Arc::new(tokio::sync::Mutex::new(manager));
        let task_manager = TaskManager::start_with_executor(
            TaskManagerConfig {
                data_dir: scheduled_task_data_root(),
                worker_count: 1,
                default_workspace: crate::platform::paths::scheduled_tasks_root(),
                default_model: "cascade-model".to_string(),
                default_mode: SCHEDULED_EXECUTION_MODE.to_string(),
                allow_shell: false,
                trust_mode: true,
                execution_limits: TaskExecutionLimits::default(),
                human_waits_answerable: false,
            },
            Arc::new(SessionCreatingExecutor {
                sessions: sessions.clone(),
                hold: hold.clone(),
                result_text,
            }),
        )
        .await
        .expect("task manager");

        let automation = {
            let manager = automations.lock().await;
            let created = manager
                .create_automation(CreateAutomationRequest {
                    name: "级联删除任务".to_string(),
                    prompt: "run".to_string(),
                    rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                    cwds: Vec::new(),
                    model: Some("cascade-model".to_string()),
                    model_provider: None,
                    model_provider_id: None,
                    mode: Some(SCHEDULED_EXECUTION_MODE.to_string()),
                    allow_shell: Some(false),
                    trust_mode: Some(true),
                    auto_approve: Some(true),
                    delivery_mode: None,
                    status: Some(AutomationStatus::Paused),
                })
                .expect("create automation");
            ensure_automation_workspace(&manager, created).expect("workspace")
        };

        CascadeFixture {
            deleter: StoreConversationDeleter(sessions.clone()),
            state: ScheduledTaskState {
                automations,
                task_manager: Some(task_manager.clone()),
                sessions,
                read_state,
                model_bindings,
                task_kinds,
                ui_metadata,
                history_archive: ScheduledHistoryArchiveStore::open(
                    scheduled_history_archive_path(),
                )
                .expect("history archive"),
                operation_locks: Arc::new(ParkingMutex::new(HashMap::new())),
                pool: None,
                fallback_model: "cascade-model".to_string(),
                scheduler_cancel: None,
                scheduler_handle: Arc::new(SyncMutex::new(None)),
                retention_handle: Arc::new(SyncMutex::new(None)),
                creation_watch: Arc::new(SyncMutex::new(None)),
            },
            task_manager,
            automation_id: automation.id,
            hold,
        }
    }

    async fn run_once(fixture: &CascadeFixture) -> AutomationRunRecord {
        let queued = run_now_shared(
            &fixture.state.automations,
            &fixture.automation_id,
            &fixture.task_manager,
        )
        .await
        .expect("run now");
        wait_for_linked_run(
            &fixture.state.automations,
            &fixture.task_manager,
            &fixture.automation_id,
            &queued.id,
            fixture.hold.is_none(),
        )
        .await
    }

    #[tokio::test]
    async fn persisted_delivery_target_survives_retarget_and_missing_task_results() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: ENV_LOCK held; all environment writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let fixture =
            cascade_fixture_with_result(None, Some("delivered to session target001".to_string()))
                .await;
        fixture
            .state
            .task_kinds
            .set_kind_with_target(
                &fixture.automation_id,
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                "target001",
            )
            .unwrap();
        let run = run_once(&fixture).await;
        fixture
            .state
            .task_kinds
            .set_kind_with_target(
                &fixture.automation_id,
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                "target002",
            )
            .unwrap();
        assert_eq!(
            recorded_delivery_target(Some(&fixture.task_manager), &fixture.state.task_kinds, &run)
                .await
                .as_deref(),
            Some("target001")
        );
        assert_eq!(
            recorded_delivery_target(None, &fixture.state.task_kinds, &run).await,
            None
        );
        let mut missing = run.clone();
        missing.task_id = Some("absent-task-result".to_string());
        assert_eq!(
            recorded_delivery_target(
                Some(&fixture.task_manager),
                &fixture.state.task_kinds,
                &missing
            )
            .await,
            None
        );
        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: ENV_LOCK held.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: ENV_LOCK held.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn message_target_probe_requires_exact_directory_spelling_without_loading_transcripts() {
        crate::platform::test_support::with_temp_home("scheduled-target-exact", || {
            let sessions = SessionStore::boot_for_process_startup().unwrap();
            let root = sessions.manager.sessions_dir();
            std::fs::create_dir_all(root).unwrap();
            // Intentionally not a transcript: the probe must not load its body.
            std::fs::write(root.join("target001.json"), "not a transcript").unwrap();
            assert!(canonical_message_target(&sessions, Some("target001")).is_ok());
            assert!(
                canonical_message_target(&sessions, Some("Target001"))
                    .unwrap_err()
                    .contains("not found")
            );
            assert!(
                crate::features::scheduled::executor::ensure_deliverable_target(
                    &sessions,
                    "target001"
                )
                .is_ok()
            );
            assert!(
                crate::features::scheduled::executor::ensure_deliverable_target(
                    &sessions,
                    "Target001"
                )
                .unwrap_err()
                .to_string()
                .contains("not found")
            );
        });
    }

    /// Deleting one run = removing that run's Session + Run + base Task; the task
    /// definition, the shared workspace, and the other runs must be preserved intact.
    /// This is the only destructive path in this change.
    #[tokio::test]
    async fn deleting_one_run_removes_its_session_run_and_task_only() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let doomed = run_once(&fixture).await;
        let survivor = run_once(&fixture).await;
        let doomed_session = doomed.thread_id.clone().expect("doomed session");
        let survivor_session = survivor.thread_id.clone().expect("survivor session");
        assert_ne!(doomed_session, survivor_session, "每次运行是独立对话");
        let doomed_task = doomed.task_id.clone().expect("doomed task");
        let survivor_task = survivor.task_id.clone().expect("survivor task");
        let workspace =
            crate::platform::paths::scheduled_task_workspace_dir(&fixture.automation_id);
        assert!(workspace.is_dir(), "fixture 应已建出共享工作间");

        fixture
            .state
            .delete_run_for_session_with(&doomed_session, &fixture.deleter)
            .await
            .expect("delete the doomed run");

        // The deleted run: Session / Run / Task all disappear.
        assert!(
            !fixture
                .state
                .sessions
                .scheduled_session_exists(&doomed_session),
            "被删运行的会话必须消失"
        );
        let remaining = {
            let manager = fixture.state.automations.lock().await;
            manager
                .list_runs(&fixture.automation_id, None)
                .expect("list runs")
        };
        assert!(
            !remaining.iter().any(|run| run.id == doomed.id),
            "被删运行的 Run 记录必须消失"
        );
        assert!(
            fixture.task_manager.get_task(&doomed_task).await.is_err(),
            "被删运行的底座 Task 必须消失"
        );

        // Task definition / shared workspace / the other run: all preserved.
        {
            let manager = fixture.state.automations.lock().await;
            manager
                .get_automation(&fixture.automation_id)
                .expect("任务定义必须保留");
        }
        assert!(workspace.is_dir(), "共享工作间必须保留");
        assert!(
            remaining.iter().any(|run| run.id == survivor.id),
            "其它运行的 Run 记录必须保留"
        );
        assert!(
            fixture
                .state
                .sessions
                .scheduled_session_exists(&survivor_session),
            "其它运行的会话必须保留"
        );
        assert!(
            fixture.task_manager.get_task(&survivor_task).await.is_ok(),
            "其它运行的底座 Task 必须保留"
        );

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Queued/running records must not be deletable — the refusal happens before any
    /// destructive action.
    #[tokio::test]
    async fn deleting_task_preserves_completed_run_history_and_sessions() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let first = run_once(&fixture).await;
        let second = run_once(&fixture).await;
        let first_session = first.thread_id.clone().expect("first session");
        let second_session = second.thread_id.clone().expect("second session");

        // Seed a duplicate engine archive marker; the public delete flow must
        // remove the whole engine archive after retaining the runs in history.
        let engine_archive = scheduled_automation_root()
            .join("archive")
            .join(&fixture.automation_id);
        std::fs::create_dir_all(&engine_archive).unwrap();
        std::fs::write(engine_archive.join("stale.txt"), b"stale").unwrap();

        let deleted = fixture
            .state
            .delete_for_test(fixture.automation_id.clone())
            .await
            .expect("delete task while retaining history");
        {
            let manager = fixture.state.automations.lock().await;
            assert!(
                manager.get_automation(&fixture.automation_id).is_err(),
                "the schedule definition must be removed"
            );
        }
        assert!(
            !engine_archive.exists(),
            "committed parent delete must remove the duplicate engine archive"
        );
        assert!(
            fixture
                .state
                .sessions
                .scheduled_session_exists(&first_session),
            "the first historical conversation must be retained"
        );
        assert!(
            fixture
                .state
                .sessions
                .scheduled_session_exists(&second_session),
            "the second historical conversation must be retained"
        );
        let archived = fixture
            .state
            .history_archive
            .runs_for(&fixture.automation_id)
            .expect("archived runs");
        assert_eq!(archived.len(), 2);
        assert!(archived.iter().any(|run| run.id == first.id));
        assert!(archived.iter().any(|run| run.id == second.id));

        let reopened = ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
            .expect("reopen history archive");
        let reopened_task = reopened
            .archived_tasks()
            .into_iter()
            .find(|archived| archived.task.id == fixture.automation_id)
            .expect("persisted archived task");
        assert_eq!(reopened_task.task.name, deleted.name);
        assert_eq!(reopened_task.runs.len(), 2);

        fixture
            .state
            .mark_run_viewed(fixture.automation_id.clone(), second.id.clone())
            .await
            .expect("mark archived run viewed");
        fixture
            .state
            .delete_run_for_session_with(&first_session, &fixture.deleter)
            .await
            .expect("delete one archived run");
        assert!(
            !fixture
                .state
                .sessions
                .scheduled_session_exists(&first_session)
        );
        assert!(
            fixture
                .state
                .sessions
                .scheduled_session_exists(&second_session)
        );
        let remaining = fixture
            .state
            .history_archive
            .runs_for(&fixture.automation_id)
            .expect("remaining archived runs");
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, second.id);

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failed_delete_retry_preserves_engine_archived_runs() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let run = run_once(&fixture).await;
        let automation_id = fixture.automation_id.clone();
        let definition_path = scheduled_automation_root()
            .join("automations")
            .join(format!("{automation_id}.json"));
        let definition_bytes = std::fs::read(&definition_path).expect("read definition");
        // Reproduce the intermediate state of a delete whose engine step
        // archived terminal runs and removed the live runs, then failed to
        // remove the definition (the parent rolls its archive back on that
        // failure): only the engine archive and the definition remain.
        {
            let manager = fixture.state.automations.lock().await;
            manager
                .delete_automation(&automation_id)
                .expect("engine archive step");
        }
        let engine_archive = scheduled_automation_root()
            .join("archive")
            .join(&automation_id);
        assert!(engine_archive.exists(), "engine archive must be present");
        assert!(
            fixture
                .state
                .history_archive
                .runs_for(&automation_id)
                .is_none(),
            "parent history was rolled back after the failed first delete"
        );
        std::fs::write(&definition_path, definition_bytes).expect("restore definition");

        fixture
            .state
            .delete_for_test(automation_id.clone())
            .await
            .expect("retry delete");
        assert!(
            !engine_archive.exists(),
            "successful retry must remove the duplicate engine archive"
        );
        let archived = fixture
            .state
            .history_archive
            .runs_for(&automation_id)
            .expect("parent history after retry");
        assert!(
            archived.iter().any(|item| item.id == run.id),
            "retry must preserve terminal runs already moved to the engine archive"
        );
        let reopened = ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
            .expect("reopen history archive");
        assert!(
            reopened
                .runs_for(&automation_id)
                .expect("persisted parent history")
                .iter()
                .any(|item| item.id == run.id),
            "absorbed runs must be durable in the parent history archive"
        );

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn idempotent_delete_retry_cleans_engine_archive_when_parent_history_exists() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let run = run_once(&fixture).await;
        let automation_id = fixture.automation_id.clone();
        let snapshot = {
            let manager = fixture.state.automations.lock().await;
            manager
                .get_automation(&automation_id)
                .expect("task snapshot")
        };
        fixture
            .state
            .history_archive
            .archive_task(
                ArchivedScheduledTaskSnapshot::from(&snapshot),
                vec![run.clone()],
            )
            .expect("seed parent history");
        // Crash after the engine delete committed but before its duplicate
        // archive cleanup: definition/live runs are gone, engine archive stays.
        {
            let manager = fixture.state.automations.lock().await;
            manager
                .delete_automation(&automation_id)
                .expect("committed engine delete");
        }
        let engine_archive = scheduled_automation_root()
            .join("archive")
            .join(&automation_id);
        assert!(engine_archive.exists());

        let deleted = fixture
            .state
            .delete_for_test(automation_id.clone())
            .await
            .expect("idempotent delete retry");
        assert_eq!(deleted.name, snapshot.name);
        assert!(
            !engine_archive.exists(),
            "idempotent delete retry must finish the engine archive cleanup"
        );
        assert!(
            fixture
                .state
                .history_archive
                .runs_for(&automation_id)
                .expect("parent history survives")
                .iter()
                .any(|item| item.id == run.id)
        );

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn idempotent_delete_keeps_engine_archive_without_parent_history() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let _run = run_once(&fixture).await;
        let automation_id = fixture.automation_id.clone();
        // Simulate a foreign/CLI delete that left only the engine archive.
        {
            let manager = fixture.state.automations.lock().await;
            manager
                .delete_automation(&automation_id)
                .expect("engine delete");
        }
        let engine_archive = scheduled_automation_root()
            .join("archive")
            .join(&automation_id);
        assert!(engine_archive.exists());

        fixture
            .state
            .delete_for_test(automation_id.clone())
            .await
            .expect("idempotent delete retry");
        assert!(
            engine_archive.exists(),
            "the engine archive is the only history copy and must not be removed"
        );
        assert!(
            std::fs::read_dir(&engine_archive)
                .expect("engine archive remains readable")
                .next()
                .is_some(),
            "engine archived run files must remain intact"
        );

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn failed_task_history_archive_restores_original_active_status() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        {
            let manager = fixture.state.automations.lock().await;
            let active = manager
                .resume_automation(&fixture.automation_id)
                .expect("activate fixture task");
            assert_eq!(active.status, AutomationStatus::Active);
        }
        let archive_path = scheduled_history_archive_path();
        std::fs::create_dir_all(&archive_path).expect("block archive file with directory");

        let error = fixture
            .state
            .delete_for_test(fixture.automation_id.clone())
            .await
            .expect_err("archive persistence must fail");
        assert!(error.contains("archive scheduled task history"), "{error}");
        {
            let manager = fixture.state.automations.lock().await;
            let retained = manager
                .get_automation(&fixture.automation_id)
                .expect("failed deletion must retain task definition");
            assert_eq!(
                retained.status,
                AutomationStatus::Active,
                "compensation must restore the pre-delete scheduling status"
            );
        }
        assert!(
            fixture
                .state
                .history_archive
                .runs_for(&fixture.automation_id)
                .is_none(),
            "failed archive writes must also roll back in-memory archive state"
        );

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn archived_run_archive_write_failure_keeps_session_and_retryable_history() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let run = run_once(&fixture).await;
        let session_id = run.thread_id.clone().expect("archived run session");
        fixture
            .state
            .delete_for_test(fixture.automation_id.clone())
            .await
            .expect("archive task history");
        let archive_path = scheduled_history_archive_path();
        std::fs::remove_file(&archive_path).expect("remove writable archive file");
        std::fs::create_dir(&archive_path).expect("block archive file with directory");

        let error = fixture
            .state
            .delete_run_for_session_with(&session_id, &UnexpectedConversationDeleter)
            .await
            .expect_err("archive commit must fail before session deletion");
        assert!(
            error.contains("Failed to delete archived scheduled run"),
            "{error}"
        );
        assert!(
            fixture.state.sessions.scheduled_session_exists(&session_id),
            "archive persistence failure must leave the conversation untouched"
        );
        let retained = fixture
            .state
            .history_archive
            .runs_for(&fixture.automation_id)
            .expect("retryable archived history");
        assert!(retained.iter().any(|item| item.id == run.id));

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn archived_run_conversation_failure_rolls_back_persisted_history() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let fixture = cascade_fixture(None).await;
        let run = run_once(&fixture).await;
        let session_id = run.thread_id.clone().expect("archived run session");
        fixture
            .state
            .delete_for_test(fixture.automation_id.clone())
            .await
            .expect("archive task history");

        let error = fixture
            .state
            .delete_run_for_session_with(&session_id, &FailingConversationDeleter)
            .await
            .expect_err("injected conversation deletion must fail");
        assert!(
            error.contains("injected conversation deletion failure"),
            "{error}"
        );
        assert!(
            fixture.state.sessions.scheduled_session_exists(&session_id),
            "failed conversation deletion must retain the session"
        );
        let retained = fixture
            .state
            .history_archive
            .runs_for(&fixture.automation_id)
            .expect("rolled-back archived history");
        assert!(retained.iter().any(|item| item.id == run.id));
        let reopened = ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
            .expect("reopen rolled-back history archive");
        assert!(
            reopened
                .runs_for(&fixture.automation_id)
                .expect("persisted rolled-back history")
                .iter()
                .any(|item| item.id == run.id),
            "rollback must be durable across restart"
        );

        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn deleting_an_active_run_is_refused_before_anything_is_removed() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        // The executor holds → this run is genuinely stuck in Running, and reconcile will not move it to a terminal state.
        let hold = Arc::new(tokio::sync::Notify::new());
        let fixture = cascade_fixture(Some(hold.clone())).await;
        let run = run_once(&fixture).await;
        let session_id = run.thread_id.clone().expect("session");
        assert!(matches!(run.status, AutomationRunStatus::Running));

        let error = fixture
            .state
            .delete_run_for_session_with(&session_id, &fixture.deleter)
            .await
            .expect_err("running 记录不能删");
        assert!(
            error.contains("正在运行的定时任务记录不能删除"),
            "错误应说明原因，实际: {error}"
        );
        assert!(
            fixture.state.sessions.scheduled_session_exists(&session_id),
            "拒绝删除时会话必须原样保留"
        );
        {
            let manager = fixture.state.automations.lock().await;
            assert!(
                manager
                    .list_runs(&fixture.automation_id, None)
                    .expect("list runs")
                    .iter()
                    .any(|item| item.id == run.id),
                "拒绝删除时 Run 记录必须原样保留"
            );
        }

        hold.notify_waiters();
        fixture.task_manager.shutdown();
        drop(fixture);
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_task_chat_prompt_includes_immediate_creation_guidance() {
        let prompt = scheduled_task_chat_prompt().expect("prompt");
        assert!(prompt.contains("请一次只问我一个问题，并依次确认这些信息："));
        assert!(prompt.contains("1. 任务要做什么。"));
        assert!(prompt.contains(
            "2. 什么时候运行。支持每 N 小时（可指定起始时间）、每天指定时间、每周指定星期和时间、每月指定日期和时间，以及一次性定时（在指定时刻运行一次后自动结束"
        ));
        // One-shot moments in the past are rejected outright by the creation
        // chain, so the prompt must teach the model to confirm a new time.
        assert!(prompt.contains(
            "如果用户指定的一次性时刻已经过去，必须先和用户确认改成未来的时刻，不要输出草稿。"
        ));
        assert!(!prompt.contains("3."));
        assert!(prompt.contains("不需要询问工作目录或权限设置"));
        assert!(!prompt.contains("allowShell"));
        assert!(!prompt.contains("trustMode"));
        assert!(!prompt.contains("cwds"));
        assert!(prompt.contains("整理草稿时，请把时间转换成 rrule："));
        assert!(prompt.contains("FREQ=HOURLY;INTERVAL=6;BYHOUR=8;BYMINUTE=30"));
        assert!(prompt.contains("FREQ=WEEKLY;BYDAY=MO,WE;BYHOUR=9;BYMINUTE=30"));
        // Issue #821: 每月/CRON is a taught product shape, not silently
        // rewritten by the editor — the prompt pins the subset the gates
        // accept (fixed minute, FREQ+EXPR only).
        assert!(prompt.contains("每月指定日期和时间"));
        assert!(prompt.contains("FREQ=CRON;EXPR=30 9 1 * *"));
        assert!(prompt.contains("五个字段依次是 分 时 日 月 周"));
        assert!(prompt.contains("分钟字段必须是固定值"));
        assert!(prompt.contains("rrule 只允许 FREQ 和 EXPR 两个字段"));
        // One-shot (ONCE) scheduling: the base parser (automation_manager)
        // supports it and the creation chain (AutomationSchedule::Once) and
        // display pass it through, so the prompt must teach it; otherwise
        // "remind me once at 9 tomorrow" gets forced into a recurrence rule.
        assert!(prompt.contains("FREQ=ONCE;AT=2027-06-01T09:30"));
        // Offset-suffixed AT (RFC3339) persists a foreign wall clock that the
        // editor cannot safely rewrite; pin the local-time-only format.
        assert!(prompt.contains("不要带 Z 或时区偏移后缀"));
        assert!(prompt.contains("create_scheduled_task"));
        assert!(prompt.contains("schtasks"));
        assert!(prompt.contains("Windows Task Scheduler"));
        assert!(prompt.contains("cron"));
        assert!(prompt.contains("systemd timer"));
        assert!(prompt.contains("不支持分钟级"));
        assert!(prompt.contains("```scheduled-task-draft"));
        assert!(
            prompt.contains(
                "前端会通过 create_scheduled_task 创建并打开任务详情，不再要求用户二次确认"
            )
        );
        assert!(prompt.contains("前端会负责创建任务"));
        assert!(!prompt.contains("由用户点击确认后系统创建"));
    }

    #[tokio::test]
    async fn create_pause_delete_round_trip() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "测试计划".to_string(),
                prompt: "检查项目状态".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=6".to_string(),
                cwds: vec![dir.join("workspace").to_string_lossy().into_owned()],
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create");
        assert_eq!(created.status, "active");

        let paused = state
            .pause_for_test(created.id.clone())
            .await
            .expect("pause");
        assert_eq!(paused.status, "paused");

        let deleted = state.delete_for_test(created.id).await.expect("delete");
        assert_eq!(deleted.name, "测试计划");
        let serialized = serde_json::to_value(&deleted).expect("delete response json");
        assert_eq!(
            serialized.get("name").and_then(serde_json::Value::as_str),
            Some("测试计划")
        );
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn tasks_run_without_a_workspace_like_ordinary_chats() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();

        // A task without cwds is a first-class citizen and activates directly; the workspace is assigned automatically from automation_id.
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "开箱即用".to_string(),
                prompt: "汇总近期工作".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: vec!["D:/should-be-ignored".to_string()],
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create without workspace");
        assert_eq!(created.status, "active");
        let persisted = state
            .automations
            .lock()
            .await
            .get_automation(&created.id)
            .expect("persisted automation");
        assert_eq!(
            persisted.cwds,
            vec![crate::platform::paths::scheduled_task_workspace_dir(
                &created.id
            )],
            "backend must persist the internally assigned task workspace"
        );
        assert!(
            persisted.cwds[0].is_dir(),
            "internal scheduled task workspace should exist on disk"
        );

        let paused = state
            .pause_for_test(created.id.clone())
            .await
            .expect("pause");
        assert_eq!(paused.status, "paused");
        let resumed = state
            .resume_for_test(created.id.clone())
            .await
            .expect("resume must not require a workspace");
        assert_eq!(resumed.status, "active");

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn create_update_delete_scheduled_task_model_binding() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();

        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "模型绑定".to_string(),
                prompt: "检查模型绑定".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: Some("deepseek-v4-flash".to_string()),
                model_id: Some("deepseek-b".to_string()),
                mode: Some("yolo".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create model-bound task");
        assert_eq!(created.model.as_deref(), Some("deepseek-v4-flash"));
        assert_eq!(created.model_id.as_deref(), Some("deepseek-b"));
        assert_eq!(
            state
                .model_bindings
                .model_id_for(&created.id, "deepseek-v4-flash")
                .as_deref(),
            Some("deepseek-b")
        );

        let updated = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: None,
                    prompt: None,
                    rrule: None,
                    cwds: None,
                    model: Some("qwen-max".to_string()),
                    model_id: Some("qwen-prod".to_string()),
                    mode: Some("yolo".to_string()),
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: None,
                    target_session: None,
                },
            )
            .await
            .expect("update model binding");
        assert_eq!(updated.model.as_deref(), Some("qwen-max"));
        assert_eq!(updated.model_id.as_deref(), Some("qwen-prod"));
        assert!(
            state
                .model_bindings
                .model_id_for(&created.id, "deepseek-v4-flash")
                .is_none()
        );
        assert_eq!(
            state
                .model_bindings
                .model_id_for(&created.id, "qwen-max")
                .as_deref(),
            Some("qwen-prod")
        );

        state
            .delete_for_test(created.id.clone())
            .await
            .expect("delete model-bound task");
        assert!(
            state
                .model_bindings
                .model_id_for(&created.id, "qwen-max")
                .is_none()
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Full lifecycle of the `memory_organize` kind: junk kinds are rejected at creation
    /// and leave nothing persisted; a valid kind lands in the sidecar and comes back on
    /// the DTO; the update contract has no kind; the delete receipt still carries the
    /// kind and the sidecar is cleaned up.
    #[tokio::test]
    async fn memory_organize_kind_create_update_and_delete_lifecycle() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        // The lifecycle targets a user with memory enabled: turn memory on first (for the
        // creation gate, see memory_organize_task_creation_requires_memory_enabled).
        let settings = crate::platform::paths::settings_path();
        std::fs::create_dir_all(settings.parent().unwrap()).expect("settings dir");
        std::fs::write(
            &settings,
            "{\"language\":\"zh-Hans\",\"memory_enabled\":true}",
        )
        .expect("write settings");
        let state = state_without_task_manager();

        // Junk kind: the rejection error matches the mode-check style, and nothing is
        // persisted at all.
        let error = state
            .create_for_test(CreateScheduledTaskInput {
                name: "bad kind".to_string(),
                prompt: "must not persist".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: Some("summarize".to_string()),
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect_err("unknown kind must be rejected");
        assert!(error.contains("memory_organize"), "{error}");
        assert!(
            state
                .automations
                .lock()
                .await
                .list_automations()
                .expect("list")
                .is_empty(),
            "rejected kind must not leave an automation"
        );
        assert!(
            state.task_kinds.registry.read().tasks.is_empty(),
            "rejected kind must not leave a kind entry"
        );

        // Valid kind: persisted to the sidecar, DTO carries the kind.
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "整理记忆".to_string(),
                prompt: "ignored".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=24".to_string(),
                cwds: Vec::new(),
                kind: Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE.to_string()),
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create memory organize task");
        assert_eq!(
            created.kind.as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );
        assert_eq!(
            state.task_kinds.kind_for(&created.id).as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );
        let reloaded =
            ScheduledTaskKindStore::open(scheduled_task_kinds_path()).expect("reload kind store");
        assert_eq!(
            reloaded.kind_for(&created.id).as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE),
            "kind must persist across restart"
        );

        // Update contract has no kind: an extra kind in the JSON is silently dropped by
        // serde, sidecar unchanged.
        let update: UpdateScheduledTaskInput = serde_json::from_value(serde_json::json!({
            "name": "整理记忆（改名）",
            "kind": "summarize"
        }))
        .expect("update payload with a stale kind field parses");
        let updated = state
            .update_for_test(created.id.clone(), update)
            .await
            .expect("update memory organize task");
        assert_eq!(updated.name, "整理记忆（改名）");
        assert_eq!(
            updated.kind.as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE),
            "kind is immutable after creation"
        );
        assert_eq!(
            state.task_kinds.kind_for(&created.id).as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );

        // Delete receipt still carries the kind for frontend rendering; sidecar cleaned up.
        let deleted = state
            .delete_for_test(created.id.clone())
            .await
            .expect("delete memory organize task");
        assert_eq!(
            deleted.kind.as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );
        assert_eq!(state.task_kinds.kind_for(&created.id), None);

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn scheduled_task_ui_metadata_pin_unpin_and_delete_cleanup() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();

        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "置顶任务".to_string(),
                prompt: "检查置顶".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: Some("deepseek-v4-flash".to_string()),
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create task");
        assert!(!created.pinned);
        assert!(created.pinned_at.is_none());

        let pinned = state
            .set_pinned_for_test(created.id.clone(), true)
            .await
            .expect("pin task");
        assert!(pinned.pinned);
        assert!(pinned.pinned_at.is_some());
        assert_eq!(
            state.ui_metadata.metadata_for(&created.id),
            (true, pinned.pinned_at.clone())
        );

        let reloaded =
            ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path()).expect("reload");
        assert_eq!(
            reloaded.metadata_for(&created.id),
            (true, pinned.pinned_at.clone())
        );

        let unpinned = state
            .set_pinned_for_test(created.id.clone(), false)
            .await
            .expect("unpin task");
        assert!(!unpinned.pinned);
        assert!(unpinned.pinned_at.is_none());
        assert_eq!(state.ui_metadata.metadata_for(&created.id), (false, None));

        state
            .set_pinned_for_test(created.id.clone(), true)
            .await
            .expect("pin before delete");
        state
            .delete_for_test(created.id.clone())
            .await
            .expect("delete pinned task");
        assert_eq!(state.ui_metadata.metadata_for(&created.id), (false, None));

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn update_and_resume_round_trip() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();
        // Same value create_task persists: the gate snapshot's shell toggle
        // (this temp home has no settings.json, so this is the default).
        let expected_allow_shell = Pinvou3Bridge::allow_shell_for_prefs(
            &UserPrefs::load_for_validation().expect("temp-home settings are healthy"),
        );

        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "晨检".to_string(),
                prompt: "检查运行状态".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=2".to_string(),
                cwds: vec!["/tmp/workspace-a".to_string()],
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                paused: Some(true),
                target_session: None,
            })
            .await
            .expect("create");
        assert_eq!(created.status, "paused");

        let updated = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: Some("晚检".to_string()),
                    prompt: Some("检查夜间任务".to_string()),
                    rrule: Some("FREQ=HOURLY;INTERVAL=4".to_string()),
                    cwds: Some(vec!["/tmp/workspace-b".to_string()]),
                    target_session: None,
                    model: None,
                    model_id: None,
                    mode: Some("yolo".to_string()),
                    allow_shell: Some(!expected_allow_shell),
                    trust_mode: Some(false),
                    auto_approve: Some(false),
                    paused: None,
                },
            )
            .await
            .expect("update");
        assert_eq!(updated.name, "晚检");
        assert_eq!(updated.prompt, "检查夜间任务");
        assert_eq!(updated.rrule, "FREQ=HOURLY;INTERVAL=4");
        assert_eq!(updated.status, "paused");
        // Permissions/directories/mode no longer appear in the DTO; the contract is
        // anchored on the persisted automation record: directory updates are ignored,
        // the mode is always yolo, shell follows the global Yolo setting, and trust
        // plus auto-approve are always on.
        let persisted = state
            .automations
            .lock()
            .await
            .get_automation(&updated.id)
            .expect("persisted automation after update");
        assert!(
            persisted.cwds
                == vec![crate::platform::paths::scheduled_task_workspace_dir(
                    &updated.id
                )],
            "cwds updates must be ignored and the internally assigned workspace kept"
        );
        assert_eq!(persisted.mode.as_deref(), Some("yolo"));
        assert_eq!(
            persisted.allow_shell,
            Some(expected_allow_shell),
            "Shell must follow the global Yolo setting"
        );
        assert_eq!(
            persisted.trust_mode,
            Some(true),
            "scheduled Yolo must stay trusted"
        );
        assert_eq!(persisted.auto_approve, Some(true));

        let resumed = state
            .resume_for_test(created.id.clone())
            .await
            .expect("resume");
        assert_eq!(resumed.status, "active");
        assert!(resumed.next_run_at.is_some());
        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Round-10 (quarantine-on-load): creating a task on a corrupt
    /// settings.json must refuse with the family's degraded message instead
    /// of persisting silently defaulted preferences (allow_shell defaults
    /// TRUE — the unsafe direction), and the read-only gate must leave the
    /// corrupt file byte-identical with no `settings.json.corrupt-`
    /// quarantine copy and no task persisted. The corrupt file is planted
    /// AFTER the state boots: `SessionStore::boot`'s own prefs snapshot (an
    /// out-of-lane persisting read in sessions/store.rs) would otherwise
    /// quarantine the file before this lane's gate can pin its contract.
    /// Reverting the gate to the persisting load (or folding it to defaults)
    /// turns this red.
    #[tokio::test]
    async fn a_degraded_settings_store_refuses_create_without_quarantine_or_persistence() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();
        let settings = dir.join("settings.json");
        std::fs::write(&settings, "{ bad").unwrap();

        let error = state
            .create_for_test(CreateScheduledTaskInput {
                name: "晨检".to_string(),
                prompt: "检查运行状态".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=2".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(true),
                target_session: None,
            })
            .await
            .expect_err("a corrupt settings.json must refuse the create");
        assert!(
            error.contains("settings read degraded"),
            "the refusal must be the documented degraded error: {error}"
        );
        // The gate is read-only: the corrupt file stays byte-identical in
        // place, and no quarantine copy appears beside it.
        assert_eq!(
            std::fs::read(&settings).unwrap(),
            b"{ bad",
            "the read-only gate must not touch the corrupt file"
        );
        let quarantined: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.starts_with("settings.json.corrupt-"))
            .collect();
        assert!(
            quarantined.is_empty(),
            "no quarantine copy: {quarantined:?}"
        );
        // Refused before any persistence: no automation record lands.
        assert_eq!(
            state
                .automations
                .lock()
                .await
                .list_automations()
                .unwrap()
                .len(),
            0,
            "the degraded refusal must precede any task persistence"
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn task_dto_does_not_expose_legacy_source_session_binding() {
        let dir = temp_home();
        // Empty stores: the DTO must render the same as when nothing is bound
        // (kind null, no model id, not pinned).
        let model_bindings =
            ScheduledTaskModelBindingStore::open(dir.join("dto-model-bindings.json"))
                .expect("model bindings");
        let task_kinds =
            ScheduledTaskKindStore::open(dir.join("dto-task-kinds.json")).expect("task kinds");
        let ui_metadata = ScheduledTaskUiMetadataStore::open(dir.join("dto-ui-metadata.json"))
            .expect("ui metadata");
        let now = chrono::Utc::now();
        let dto = map_scheduled_task_with_run_state(
            AutomationRecord {
                schema_version: 1,
                id: "automation-1".to_string(),
                name: "daily brief".to_string(),
                prompt: "prepare it".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                model: Some("model-1".to_string()),
                model_provider: None,
                model_provider_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                delivery_mode: None,
                status: AutomationStatus::Active,
                created_at: now,
                updated_at: now,
                next_run_at: None,
                last_run_at: None,
            },
            false,
            false,
            &model_bindings,
            &task_kinds,
            &ui_metadata,
        );
        let _ = std::fs::remove_dir_all(dir);

        let value = serde_json::to_value(dto).expect("serialize task dto");
        assert!(
            value.get("sourceSessionId").is_none(),
            "base-owned automations must not expose the removed chat-session binding"
        );
        assert_eq!(
            value.get("kind"),
            Some(&serde_json::Value::Null),
            "chat tasks serialize kind as null when the kind store has no entry"
        );
        assert_eq!(
            value.get("isRunning"),
            Some(&serde_json::Value::Bool(false))
        );
    }

    /// Round-6 minor 2: the retarget rollback finally has a live pin — the
    /// failure-injection seam is the kinds sidecar itself (squatted by a
    /// directory, every persist fails with ENOTDIR/EISDIR on the atomic
    /// rename), mirroring how the model-binding path fails through its
    /// own store. Reverting the rollback's `model`/field restores to a
    /// bare None-restore (the round-4 M2 shape) turns this red.
    #[tokio::test]
    async fn retarget_rollback_fires_when_kind_persist_fails() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let sessions = SessionStore::boot_for_process_startup().expect("sessions store");
        let state = ScheduledTaskState {
            automations: Arc::new(tokio::sync::Mutex::new(
                AutomationManager::open(scheduled_automation_root()).expect("automations"),
            )),
            task_manager: None,
            sessions: sessions.clone(),
            read_state: ScheduledRunReadStore::open(
                crate::platform::paths::scheduled_run_read_state_path(),
            )
            .expect("read state"),
            model_bindings: ScheduledTaskModelBindingStore::open(scheduled_model_bindings_path())
                .expect("model bindings"),
            task_kinds: ScheduledTaskKindStore::open(scheduled_task_kinds_path())
                .expect("task kinds"),
            ui_metadata: ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path())
                .expect("ui metadata"),
            history_archive: ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
                .expect("history archive"),
            operation_locks: Arc::new(ParkingMutex::new(HashMap::new())),
            pool: None,
            fallback_model: "fallback-model".to_string(),
            scheduler_cancel: None,
            scheduler_handle: Arc::new(SyncMutex::new(None)),
            retention_handle: Arc::new(SyncMutex::new(None)),
            creation_watch: Arc::new(SyncMutex::new(None)),
        };
        for id in ["target001", "target002"] {
            std::fs::create_dir_all(crate::platform::paths::sessions_root()).unwrap();
            std::fs::write(
                crate::platform::paths::sessions_root().join(format!("{id}.json")),
                format!(
                    r#"{{"schema_version":1,"metadata":{{"id":"{id}","title":"t","created_at":"2026-09-29T00:00:00Z","updated_at":"2026-09-29T00:00:00Z","message_count":0,"total_tokens":0,"model":"test-model","workspace":"/tmp/w"}},"messages":[],"system_prompt":null}}"#
                ),
            )
            .unwrap();
        }
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "原名".to_string(),
                prompt: "问一下进展".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=6".to_string(),
                cwds: Vec::new(),
                kind: None,
                target_session: Some("target001".to_string()),
                model: None,
                model_id: None,
                mode: None,
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
            })
            .await
            .expect("create");
        // Round-12 M1: the rollback baselines are captured BEFORE the
        // failing update — the previous shape read them after the rollback
        // had already run, so both assertion operands read the same
        // post-rollback state and the model/status restore legs were
        // unpinned (deleting them kept the suite green).
        let (previous_model, previous_status, previous_prompt, previous_rrule) = {
            let manager = state.automations.lock().await;
            let before = manager
                .get_automation(&created.id)
                .expect("task still exists");
            (
                before.model.clone(),
                before.status,
                before.prompt.clone(),
                before.rrule.clone(),
            )
        };

        // Keep the mandatory pre-update registry read healthy; fail only the
        // subsequent target persist so this exercises the actual rollback.
        state
            .task_kinds
            .fail_next_persist
            .store(true, std::sync::atomic::Ordering::Release);
        // Round-7 M-B: the failing update mutates EVERY restorable field —
        // name, model, paused — so the docstring's "reverting any restore
        // leg turns this red" is actually true (the round-6 form set only
        // the name, leaving the model/status legs unpinned).
        // Round-17 m7: prompt and rrule are restorable too — set them, or
        // the rollback's prompt/rrule legs stay unexercised.
        let error = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: Some("改名后".to_string()),
                    prompt: Some("更新后的提示词".to_string()),
                    rrule: Some("FREQ=HOURLY;INTERVAL=4".to_string()),
                    cwds: None,
                    model: Some("m-9".to_string()),
                    model_id: None,
                    mode: None,
                    target_session: Some("target002".to_string()),
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: Some(true),
                },
            )
            .await
            .expect_err("the kind persist failure must surface");
        assert!(
            error.starts_with("Failed to save scheduled task target"),
            "the failure is the kind-sidecar persist, not an earlier validation: {error}"
        );
        let manager = state.automations.lock().await;
        let task = manager
            .get_automation(&created.id)
            .expect("task still exists");
        assert_eq!(task.name, "原名", "the rollback restored the name");
        assert_eq!(
            task.prompt, previous_prompt,
            "the rollback restored the prompt"
        );
        assert_eq!(
            task.rrule, previous_rrule,
            "the rollback restored the schedule"
        );
        assert_eq!(
            task.model, previous_model,
            "the rollback restored the model the failed update had changed to m-9"
        );
        assert_eq!(
            task.status, previous_status,
            "the rollback restored the status the failed update had paused"
        );

        drop(manager);

        if let Some(previous) = previous {
            // SAFETY: ENV_LOCK held.
            unsafe { std::env::set_var("PINVOU3_HOME", previous) };
        } else {
            // SAFETY: ENV_LOCK held.
            unsafe { std::env::remove_var("PINVOU3_HOME") };
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Round-17 M1: `set_kind_with_target` skipped the reload discipline
    /// every sibling mutator keeps — this sidecar is co-owned by the
    /// `pinvou` CLI, and a foreign kinds write landing after this handle's
    /// open made every persist refuse ("task-kinds changed on disk"), so a
    /// VALID create/retarget retried 3× and quarantined. The mutator now
    /// reloads first; deleting that reload turns this red.
    #[test]
    fn set_kind_with_target_survives_a_foreign_kinds_write() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let kinds = ScheduledTaskKindStore::open(scheduled_task_kinds_path()).expect("kind store");
        // The foreign writer: a second handle over the same sidecar (the
        // CLI's own view) writes a DIFFERENT automation and drops — the
        // first handle's cached version stamp is now stale.
        {
            let foreign = ScheduledTaskKindStore::open(scheduled_task_kinds_path())
                .expect("foreign kind store");
            foreign
                .set_kind_with_target(
                    "automation-cli",
                    SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                    "target009",
                )
                .expect("foreign write");
        }
        kinds
            .set_kind_with_target(
                "automation-1",
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                "target001",
            )
            .expect("a stale handle must reload past a foreign kinds write");
        match kinds.kind_lookup_for("automation-1") {
            ScheduledTaskKindLookup::SessionMessage { target_session } => {
                assert_eq!(target_session, "target001");
            }
            other => panic!("unexpected kind entry after the foreign write: {other:?}"),
        }
        match kinds.kind_lookup_for("automation-cli") {
            ScheduledTaskKindLookup::SessionMessage { target_session } => {
                assert_eq!(
                    target_session, "target009",
                    "the reload must merge the foreign write, not clobber it"
                );
            }
            other => panic!("the foreign write must survive the reload: {other:?}"),
        }
        let foreign = ScheduledTaskKindStore::open(scheduled_task_kinds_path()).unwrap();
        foreign
            .set_kind_with_target(
                "automation-1",
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                "target002",
            )
            .unwrap();
        assert_eq!(
            kinds.target_session_for("automation-1").as_deref(),
            Some("target002"),
            "a foreign retarget must refresh a cached hit"
        );
        if let Some(v) = previous {
            // SAFETY: ENV_LOCK held; env writes are serialized.
            unsafe { std::env::set_var("PINVOU3_HOME", v) };
        } else {
            // SAFETY: ENV_LOCK held; env writes are serialized.
            unsafe { std::env::remove_var("PINVOU3_HOME") };
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Round-6 M-1: the DTO's deliveredTarget carries the BARE session id —
    /// the panel composes the localized sentence around it. The round-5
    /// shape pre-composed English here and every locale rendered it
    /// doubled ("delivered to session delivered to session X" / backend
    /// English leaking into zh/ja).
    #[test]
    fn delivered_target_is_the_bare_session_id() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let kinds = ScheduledTaskKindStore::open(scheduled_task_kinds_path()).expect("kind store");
        kinds
            .set_kind_with_target(
                "automation-1",
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                "target001",
            )
            .expect("set kind");
        let now = chrono::Utc::now();
        let record = AutomationRunRecord {
            schema_version: 1,
            id: "run-1".to_string(),
            automation_id: "automation-1".to_string(),
            scheduled_for: now,
            status: AutomationRunStatus::Completed,
            created_at: now,
            started_at: None,
            ended_at: None,
            task_id: None,
            thread_id: None,
            turn_id: None,
            error: None,
        };
        assert_eq!(
            delivery_result_summary(
                &kinds,
                "automation-1",
                &record,
                Some("delivered to session target001")
            ),
            Some("target001".to_string()),
            "the summary is the bare id; the panel composes the sentence"
        );
        // Round-7 minor 5: DTO-level wiring — map_scheduled_run_with_task
        // takes three adjacent Option<String> positionals (task_name,
        // task_model, delivered_target); a positional swap compiles green.
        // This pins the summary landing in the DTO's delivered_target.
        {
            let sessions = crate::features::sessions::SessionStore::boot_for_process_startup()
                .expect("sessions store");
            let read_state = ScheduledRunReadStore::open(
                crate::platform::paths::scheduled_run_read_state_path(),
            )
            .expect("read state");
            let dto = map_scheduled_run_with_task(
                record.clone(),
                &sessions,
                &read_state,
                &std::collections::HashMap::new(),
                Some("任务名".to_string()),
                Some("模型".to_string()),
                delivery_result_summary(
                    &kinds,
                    "automation-1",
                    &record,
                    Some("delivered to session target001"),
                ),
            );
            assert_eq!(
                dto.delivered_target.as_deref(),
                Some("target001"),
                "the bare id lands in delivered_target, not a swapped slot"
            );
            assert_eq!(dto.task_name.as_deref(), Some("任务名"));
            assert_eq!(dto.task_model.as_deref(), Some("模型"));
        }

        kinds
            .set_kind_with_target(
                "automation-1",
                SCHEDULED_TASK_KIND_SESSION_MESSAGE,
                "target002",
            )
            .unwrap();
        assert_eq!(
            delivery_result_summary(
                &kinds,
                "automation-1",
                &record,
                Some("delivered to session target001")
            ),
            Some("target001".to_string()),
            "retargeting must not rewrite an older run's provenance"
        );
        assert_eq!(
            delivery_result_summary(
                &kinds,
                "automation-1",
                &record,
                Some("delivered to session target002")
            ),
            Some("target002".to_string())
        );
        assert_eq!(
            delivery_result_summary(&kinds, "automation-1", &record, None),
            None,
            "missing retained task results must not project today's target"
        );
        assert_eq!(
            delivery_result_summary(&kinds, "automation-1", &record, Some("unrelated result")),
            None
        );
        // Non-completed runs and unknown automations stay summary-less.
        let mut failed = record.clone();
        failed.status = AutomationRunStatus::Failed;
        assert_eq!(
            delivery_result_summary(
                &kinds,
                "automation-1",
                &failed,
                Some("delivered to session target001")
            ),
            None
        );
        assert_eq!(
            delivery_result_summary(
                &kinds,
                "automation-absent",
                &record,
                Some("delivered to session target001")
            ),
            None
        );

        if let Some(previous) = previous {
            // SAFETY: ENV_LOCK held.
            unsafe { std::env::set_var("PINVOU3_HOME", previous) };
        } else {
            // SAFETY: ENV_LOCK held.
            unsafe { std::env::remove_var("PINVOU3_HOME") };
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn task_running_state_is_aggregated_from_queued_or_running_runs() {
        let now = chrono::Utc::now();
        let run = |id: &str, status| AutomationRunRecord {
            schema_version: 1,
            id: id.to_string(),
            automation_id: "automation-1".to_string(),
            scheduled_for: now,
            status,
            created_at: now,
            started_at: None,
            ended_at: None,
            task_id: None,
            thread_id: None,
            turn_id: None,
            error: None,
        };

        assert!(has_running_scheduled_runs(&[run(
            "queued",
            AutomationRunStatus::Queued
        )]));
        assert!(has_running_scheduled_runs(&[run(
            "running",
            AutomationRunStatus::Running
        )]));
        assert!(!has_running_scheduled_runs(&[
            run("completed", AutomationRunStatus::Completed),
            run("failed", AutomationRunStatus::Failed),
        ]));
    }

    /// Scheduled-message targets: an existing ordinary session lands the
    /// `session_message` kind + delivery target in the sidecar and the DTO;
    /// isolated prefixes, junk ids and unknown sessions are rejected. The
    /// target session is a plain session JSON the store can load (same shape
    /// the app persists).
    #[tokio::test]
    async fn session_message_target_validation_and_persistence() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let sessions = SessionStore::boot_for_process_startup().expect("sessions store");
        let state = ScheduledTaskState {
            automations: Arc::new(tokio::sync::Mutex::new(
                AutomationManager::open(scheduled_automation_root()).expect("automations"),
            )),
            task_manager: None,
            sessions: sessions.clone(),
            read_state: ScheduledRunReadStore::open(
                crate::platform::paths::scheduled_run_read_state_path(),
            )
            .expect("read state"),
            model_bindings: ScheduledTaskModelBindingStore::open(scheduled_model_bindings_path())
                .expect("model bindings"),
            task_kinds: ScheduledTaskKindStore::open(scheduled_task_kinds_path())
                .expect("task kinds"),
            ui_metadata: ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path())
                .expect("ui metadata"),
            history_archive: ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
                .expect("history archive"),
            operation_locks: Arc::new(ParkingMutex::new(HashMap::new())),
            pool: None,
            fallback_model: "fallback-model".to_string(),
            scheduler_cancel: None,
            scheduler_handle: Arc::new(SyncMutex::new(None)),
            retention_handle: Arc::new(SyncMutex::new(None)),
            creation_watch: Arc::new(SyncMutex::new(None)),
        };
        let session_file = crate::platform::paths::sessions_root().join("target001.json");
        std::fs::create_dir_all(crate::platform::paths::sessions_root()).unwrap();
        std::fs::write(
            &session_file,
            r#"{"schema_version":1,"metadata":{"id":"target001","title":"目标","created_at":"2026-09-29T00:00:00Z","updated_at":"2026-09-29T00:00:00Z","message_count":0,"total_tokens":0,"model":"test-model","workspace":"/tmp/target-workspace"},"messages":[],"system_prompt":null}"#,
        )
        .unwrap();

        // Isolated / junk / unknown targets are rejected before anything persists.
        for (bad_target, expected) in [
            ("sched-run1", "isolated or unattended"),
            ("aux-side1", "isolated or unattended"),
            ("eval_b1", "isolated or unattended"),
            ("../escape", "invalid target_session"),
            ("a".repeat(300).as_str(), "invalid target_session"),
            ("no-such-target", "not found"),
        ] {
            let error = state
                .create_for_test(CreateScheduledTaskInput {
                    name: "定时询问".to_string(),
                    prompt: "问一下进展".to_string(),
                    rrule: "FREQ=HOURLY;INTERVAL=6".to_string(),
                    cwds: Vec::new(),
                    kind: None,
                    target_session: Some(bad_target.to_string()),
                    model: None,
                    model_id: None,
                    mode: None,
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: Some(false),
                })
                .await
                .expect_err("must reject");
            assert!(
                error.contains(expected),
                "{bad_target}: expected a '{expected}' rejection, got: {error}"
            );
        }
        assert!(
            state
                .automations
                .lock()
                .await
                .list_automations()
                .unwrap()
                .is_empty(),
            "no task may persist for a rejected target"
        );

        // A valid target lands kind + delivery target in the sidecar and DTO.
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "定时询问".to_string(),
                prompt: "问一下进展".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=6".to_string(),
                cwds: Vec::new(),
                kind: None,
                target_session: Some("target001".to_string()),
                model: None,
                model_id: None,
                mode: None,
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
            })
            .await
            .expect("create");
        assert_eq!(
            created.kind.as_deref(),
            Some(SCHEDULED_TASK_KIND_SESSION_MESSAGE)
        );
        assert_eq!(created.target_session.as_deref(), Some("target001"));

        // The kind is a one-time property: a chat task cannot gain a target.
        let chat_task = state
            .create_for_test(CreateScheduledTaskInput {
                name: "普通任务".to_string(),
                prompt: "建个对话干活".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=6".to_string(),
                cwds: Vec::new(),
                kind: None,
                target_session: None,
                model: None,
                model_id: None,
                mode: None,
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(true),
            })
            .await
            .expect("create chat task");
        let error = state
            .update_for_test(
                chat_task.id.clone(),
                UpdateScheduledTaskInput {
                    name: None,
                    prompt: None,
                    rrule: None,
                    cwds: None,
                    model: None,
                    model_id: None,
                    target_session: Some("target001".to_string()),
                    mode: None,
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: None,
                },
            )
            .await
            .expect_err("conversion must be rejected");
        assert!(error.contains("only scheduled-message tasks"), "{error}");

        // The 32k message-body cap also guards the update path: a
        // session-message task cannot persist a body the delivery belt would
        // reject on every fire (same bound as create).
        let oversized = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: None,
                    prompt: Some("x".repeat(SCHEDULED_MESSAGE_MAX_CHARS + 1)),
                    rrule: None,
                    cwds: None,
                    model: None,
                    model_id: None,
                    target_session: None,
                    mode: None,
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: None,
                },
            )
            .await
            .expect_err("oversized scheduled message must be rejected");
        assert!(oversized.contains("character limit"), "{oversized}");

        // Retargeting re-validates existence: an unknown target fails, a real
        // one lands in the sidecar and the DTO.
        let missing = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: None,
                    prompt: None,
                    rrule: None,
                    cwds: None,
                    model: None,
                    model_id: None,
                    target_session: Some("target002".to_string()),
                    mode: None,
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: None,
                },
            )
            .await
            .expect_err("unknown target must fail");
        assert!(missing.contains("not found"), "{missing}");

        std::fs::write(
            crate::platform::paths::sessions_root().join("target002.json"),
            std::fs::read_to_string(&session_file)
                .unwrap()
                .replace("target001", "target002"),
        )
        .unwrap();
        let retargeted = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: None,
                    prompt: None,
                    rrule: None,
                    cwds: None,
                    model: None,
                    model_id: None,
                    target_session: Some("target002".to_string()),
                    mode: None,
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: None,
                },
            )
            .await
            .expect("retarget");
        assert_eq!(retargeted.target_session.as_deref(), Some("target002"));

        match &previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Review round-15 R2: the kind-derivation matrix's three domain arms —
    /// an explicit kind combined with `target_session`, an explicit
    /// `session_message` kind, and an explicit blank target — must each
    /// reject at the domain before anything persists. Dropping an arm re-opens
    /// a silent-downgrade/silent-accept vector (e.g. a blank target would
    /// create an ordinary task for a client that meant a scheduled message).
    #[tokio::test]
    async fn session_message_kind_derivation_domain_arms_are_rejected() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let sessions = SessionStore::boot_for_process_startup().expect("sessions store");
        let state = ScheduledTaskState {
            automations: Arc::new(tokio::sync::Mutex::new(
                AutomationManager::open(scheduled_automation_root()).expect("automations"),
            )),
            task_manager: None,
            sessions: sessions.clone(),
            read_state: ScheduledRunReadStore::open(
                crate::platform::paths::scheduled_run_read_state_path(),
            )
            .expect("read state"),
            model_bindings: ScheduledTaskModelBindingStore::open(scheduled_model_bindings_path())
                .expect("model bindings"),
            task_kinds: ScheduledTaskKindStore::open(scheduled_task_kinds_path())
                .expect("task kinds"),
            ui_metadata: ScheduledTaskUiMetadataStore::open(scheduled_task_ui_metadata_path())
                .expect("ui metadata"),
            history_archive: ScheduledHistoryArchiveStore::open(scheduled_history_archive_path())
                .expect("history archive"),
            operation_locks: Arc::new(ParkingMutex::new(HashMap::new())),
            pool: None,
            fallback_model: "fallback-model".to_string(),
            scheduler_cancel: None,
            scheduler_handle: Arc::new(SyncMutex::new(None)),
            retention_handle: Arc::new(SyncMutex::new(None)),
            creation_watch: Arc::new(SyncMutex::new(None)),
        };
        // The mutual-exclusion arm validates the target before rejecting the
        // combination, so the ordinary target session must exist.
        let session_file = crate::platform::paths::sessions_root().join("target001.json");
        std::fs::create_dir_all(crate::platform::paths::sessions_root()).unwrap();
        std::fs::write(
            &session_file,
            r#"{"schema_version":1,"metadata":{"id":"target001","title":"目标","created_at":"2026-10-15T00:00:00Z","updated_at":"2026-10-15T00:00:00Z","message_count":0,"total_tokens":0,"model":"test-model","workspace":"/tmp/target-workspace"},"messages":[],"system_prompt":null}"#,
        )
        .unwrap();

        let input = |kind: Option<&str>, target: Option<&str>| CreateScheduledTaskInput {
            name: "派生矩阵".to_string(),
            prompt: "问一下进展".to_string(),
            rrule: "FREQ=HOURLY;INTERVAL=6".to_string(),
            cwds: Vec::new(),
            kind: kind.map(str::to_string),
            target_session: target.map(str::to_string),
            model: None,
            model_id: None,
            mode: None,
            allow_shell: None,
            trust_mode: None,
            auto_approve: None,
            paused: Some(false),
        };

        // Arm 1: an explicit kind cannot ride with a target_session — the
        // target's presence derives the kind, so the pair is contradictory.
        let error = state
            .create_for_test(input(
                Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE),
                Some("target001"),
            ))
            .await
            .expect_err("kind + target must be mutually exclusive");
        assert!(
            error.contains("an explicit kind cannot be combined with target_session"),
            "{error}"
        );

        // Arm 2: the session_message kind itself is never nameable — passing
        // the target is the only way to create one.
        let error = state
            .create_for_test(input(Some(SCHEDULED_TASK_KIND_SESSION_MESSAGE), None))
            .await
            .expect_err("explicit session_message kind must be rejected");
        assert!(
            error.contains("pass target_session to create a scheduled-message task"),
            "{error}"
        );

        // Arm 3: an explicit blank target is a client bug — it must error,
        // not silently downgrade to an ordinary task (whitespace exercises
        // the trim).
        for blank in ["", "   "] {
            let error = state
                .create_for_test(input(None, Some(blank)))
                .await
                .expect_err("blank target must be rejected");
            assert!(
                error.contains("target_session cannot be blank"),
                "{blank:?}: {error}"
            );
        }

        assert!(
            state
                .automations
                .lock()
                .await
                .list_automations()
                .unwrap()
                .is_empty(),
            "no rejected arm may persist a task"
        );

        match &previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn forkguard_create_request_persists_model_and_global_yolo_permissions() {
        let request = build_create_request(
            CreateScheduledTaskInput {
                name: "daily brief".to_string(),
                prompt: "prepare it".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                target_session: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                paused: Some(false),
            },
            "active-user-model".to_string(),
            true,
        )
        .expect("valid create request");

        assert_eq!(request.model.as_deref(), Some("active-user-model"));
        assert_eq!(request.mode.as_deref(), Some("yolo"));
        assert_eq!(request.allow_shell, Some(true));
        assert_eq!(request.trust_mode, Some(true));
        assert_eq!(request.auto_approve, Some(true));
        assert_eq!(request.model_provider, None);
        assert_eq!(request.model_provider_id, None);
        // The directory concept was removed: a task without cwds also activates directly, no longer forced to pause.
        assert_eq!(request.status, Some(AutomationStatus::Active));
        assert!(request.cwds.is_empty());
    }

    #[tokio::test]
    async fn create_rejects_noncanonical_mode_before_persisting() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();

        let error = state
            .create_for_test(CreateScheduledTaskInput {
                name: "invalid mode".to_string(),
                prompt: "must not persist".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: None,
                model_id: None,
                mode: Some("planner".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect_err("planner is not a canonical scheduled mode");
        assert!(error.contains("'yolo'"), "{error}");
        assert!(
            state
                .automations
                .lock()
                .await
                .list_automations()
                .expect("list")
                .is_empty()
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn update_rejects_noncanonical_mode_before_persisting() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "valid mode".to_string(),
                prompt: "keep valid".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: None,
                trust_mode: None,
                auto_approve: None,
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create valid task");

        let error = state
            .update_for_test(
                created.id.clone(),
                UpdateScheduledTaskInput {
                    name: None,
                    prompt: None,
                    rrule: None,
                    cwds: None,
                    model: None,
                    model_id: None,
                    mode: Some("planner".to_string()),
                    allow_shell: None,
                    trust_mode: None,
                    auto_approve: None,
                    paused: None,
                    target_session: None,
                },
            )
            .await
            .expect_err("planner is not a canonical scheduled mode");
        assert!(
            error.contains("Scheduled tasks always run in 'yolo' mode"),
            "{error}"
        );
        assert_eq!(
            state
                .automations
                .lock()
                .await
                .get_automation(&created.id)
                .expect("persisted task")
                .mode
                .as_deref(),
            Some("yolo")
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn run_dto_exposes_session_only_for_the_owning_task() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let store = SessionStore::boot().expect("open test sessions");
        let saved = store
            .create_scheduled_run(crate::features::sessions::ScheduledRunProfile {
                task_id: "automation-1".to_string(),
                model: "model-1".to_string(),
                model_id: None,
                workspace: dir.join("workspace"),
                mode: crate::features::sessions::ScheduledRunMode::Agent,
                allow_shell: false,
                trust_mode: false,
                auto_approve: false,
            })
            .expect("create scheduled session");
        let now = chrono::Utc::now();
        let read_state =
            ScheduledRunReadStore::open(crate::platform::paths::scheduled_run_read_state_path())
                .expect("open read state");
        let mut session_titles = scheduled_session_titles(&store).expect("list scheduled titles");
        let owned_run = AutomationRunRecord {
            schema_version: 1,
            id: "run-1".to_string(),
            automation_id: "automation-1".to_string(),
            scheduled_for: now,
            status: AutomationRunStatus::Completed,
            created_at: now,
            started_at: Some(now),
            ended_at: Some(now),
            task_id: Some("execution-task-1".to_string()),
            thread_id: Some(saved.metadata.id.clone()),
            turn_id: Some("turn-1".to_string()),
            error: None,
        };

        let owned = serde_json::to_value(map_scheduled_run_with_task(
            owned_run.clone(),
            &store,
            &read_state,
            &session_titles,
            None,
            None,
            None,
        ))
        .expect("serialize owned run");
        assert_eq!(
            owned.get("sessionId").and_then(serde_json::Value::as_str),
            Some(saved.metadata.id.as_str())
        );
        assert!(owned.get("completedAt").is_none());
        assert!(owned.get("outputPaths").is_none());
        assert!(owned.get("messageId").is_none());

        let mismatched = serde_json::to_value(map_scheduled_run_with_task(
            AutomationRunRecord {
                automation_id: "automation-2".to_string(),
                ..owned_run.clone()
            },
            &store,
            &read_state,
            &session_titles,
            None,
            None,
            None,
        ))
        .expect("serialize mismatched run");
        assert!(
            mismatched
                .get("sessionId")
                .is_some_and(serde_json::Value::is_null)
        );

        std::fs::remove_file(
            crate::platform::paths::sessions_root().join(format!("{}.json", saved.metadata.id)),
        )
        .expect("remove scheduled session payload");
        session_titles.remove(&saved.metadata.id);
        let missing_payload = serde_json::to_value(map_scheduled_run_with_task(
            owned_run,
            &store,
            &read_state,
            &session_titles,
            None,
            None,
            None,
        ))
        .expect("serialize run with missing session payload");
        assert!(
            missing_payload
                .get("sessionId")
                .is_some_and(serde_json::Value::is_null)
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_run_conversations_are_viewable_once_their_owned_session_exists() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };

        let sessions = SessionStore::boot().expect("open test sessions");
        let make_session = || {
            sessions
                .create_scheduled_run(crate::features::sessions::ScheduledRunProfile {
                    task_id: "automation-1".to_string(),
                    model: "model-1".to_string(),
                    model_id: None,
                    workspace: dir.join("ignored-workspace"),
                    mode: crate::features::sessions::ScheduledRunMode::Agent,
                    allow_shell: false,
                    trust_mode: false,
                    auto_approve: false,
                })
                .expect("create scheduled session")
                .metadata
                .id
        };
        let session_1 = make_session();
        let session_2 = make_session();
        let now = chrono::Utc::now();
        let make_run = |run_id: &str, task_id: &str, session_id: &str| AutomationRunRecord {
            schema_version: 1,
            id: run_id.to_string(),
            automation_id: "automation-1".to_string(),
            scheduled_for: now,
            status: AutomationRunStatus::Completed,
            created_at: now,
            started_at: Some(now),
            ended_at: Some(now),
            task_id: Some(task_id.to_string()),
            thread_id: Some(session_id.to_string()),
            turn_id: Some(format!("turn-{run_id}")),
            error: None,
        };
        let run_1 = make_run("run-1", "execution-task-1", &session_1);
        let run_2 = make_run("run-2", "execution-task-2", &session_2);
        let read_state =
            ScheduledRunReadStore::open(crate::platform::paths::scheduled_run_read_state_path())
                .expect("open read state");

        assert!(scheduled_run_is_unread(&run_1, &sessions, &read_state));
        assert!(scheduled_run_is_unread(&run_2, &sessions, &read_state));
        assert!(ensure_scheduled_run_is_viewable(&run_1, &sessions).is_ok());
        assert!(has_unread_scheduled_runs(
            &[run_1.clone(), run_2.clone()],
            &sessions,
            &read_state
        ));

        sessions.set_hidden(&session_1, true).expect("archive");
        sessions.set_hidden(&session_2, true).expect("archive");
        assert!(!scheduled_run_is_unread(&run_1, &sessions, &read_state));
        assert!(!has_unread_scheduled_runs(
            &[run_1.clone(), run_2.clone()],
            &sessions,
            &read_state
        ));
        sessions.set_hidden(&session_1, false).expect("restore");
        sessions.set_hidden(&session_2, false).expect("restore");

        read_state
            .mark_viewed("automation-1", "run-1")
            .expect("mark first viewed");
        assert!(!scheduled_run_is_unread(&run_1, &sessions, &read_state));
        assert!(scheduled_run_is_unread(&run_2, &sessions, &read_state));
        assert!(has_unread_scheduled_runs(
            &[run_1.clone(), run_2.clone()],
            &sessions,
            &read_state
        ));

        let reopened =
            ScheduledRunReadStore::open(crate::platform::paths::scheduled_run_read_state_path())
                .expect("reopen read state");
        assert!(!scheduled_run_is_unread(&run_1, &sessions, &reopened));
        assert!(scheduled_run_is_unread(&run_2, &sessions, &reopened));
        reopened
            .mark_viewed("automation-1", "run-2")
            .expect("mark second viewed");
        assert!(!has_unread_scheduled_runs(
            &[run_1.clone(), run_2.clone()],
            &sessions,
            &reopened
        ));

        let failed_run = AutomationRunRecord {
            status: AutomationRunStatus::Failed,
            ..run_1.clone()
        };
        assert!(!scheduled_run_is_unread(&failed_run, &sessions, &reopened));
        assert!(ensure_scheduled_run_is_viewable(&failed_run, &sessions).is_ok());

        let running_run = AutomationRunRecord {
            status: AutomationRunStatus::Running,
            ..run_2.clone()
        };
        assert!(ensure_scheduled_run_is_viewable(&running_run, &sessions).is_ok());

        let queued_run = AutomationRunRecord {
            status: AutomationRunStatus::Queued,
            ..run_2.clone()
        };
        assert!(ensure_scheduled_run_is_viewable(&queued_run, &sessions).is_ok());

        let missing_session_run = AutomationRunRecord {
            thread_id: Some("missing-scheduled-session".to_string()),
            ..run_2
        };
        assert!(ensure_scheduled_run_is_viewable(&missing_session_run, &sessions).is_err());

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_read_state_fail_opens_and_quarantines_invalid_payloads() {
        let dir = temp_home();

        for (name, payload) in [
            ("broken.json", "{ definitely-not-json".to_string()),
            (
                "future.json",
                serde_json::json!({
                    "schema_version": SCHEDULED_RUN_READ_STATE_SCHEMA_VERSION + 1,
                    "viewed_runs": { "automation-1": ["run-1"] }
                })
                .to_string(),
            ),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, &payload).expect("write invalid read state");
            let store = ScheduledRunReadStore::open(path.clone())
                .expect("invalid read state must not block startup");
            assert!(store.registry.read().viewed_runs.is_empty());
            assert!(!path.exists(), "invalid state should be quarantined");
            // Both naming generations: this app's platform quarantine writes
            // `.corrupt-<ts>.<nanos>` (#817 B4); the CLI's own quarantine
            // writes `.invalid-<stamp>`.
            let invalid_prefix = format!("{name}.invalid-");
            let corrupt_prefix = format!("{name}.corrupt-");
            let quarantined = std::fs::read_dir(&dir)
                .expect("read quarantine dir")
                .filter_map(Result::ok)
                .find(|entry| {
                    let entry_file_name = entry.file_name();
                    let entry_name = entry_file_name.to_string_lossy();
                    // The desktop-owned legacy-visible sentinel
                    // (`<name>.invalid-desktop`, written BEFORE the rename,
                    // empty) is a marker, not a quarantine payload; the
                    // evidence copy is `.corrupt-<ts>.<nanos>`.
                    entry_name != format!("{name}.invalid-desktop")
                        && (entry_name.starts_with(&invalid_prefix)
                            || entry_name.starts_with(&corrupt_prefix))
                })
                .expect("quarantined read-state file");
            assert_eq!(
                std::fs::read_to_string(quarantined.path()).expect("read quarantined payload"),
                payload
            );
        }

        let unreadable_path = dir.join("read-error");
        std::fs::create_dir(&unreadable_path).expect("create directory at state path");
        let store = ScheduledRunReadStore::open(unreadable_path.clone())
            .expect("read errors must not block startup");
        assert!(store.registry.read().viewed_runs.is_empty());
        assert!(
            unreadable_path.is_dir(),
            "read-error source must be preserved"
        );

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn scheduled_read_state_compacts_removed_run_ids() {
        let dir = temp_home();
        let path = dir.join("read-state.json");
        let store = ScheduledRunReadStore::open(path.clone()).expect("open read state");
        store
            .mark_viewed("automation-1", "run-retained")
            .expect("mark retained run");
        store
            .mark_viewed("automation-1", "run-pruned")
            .expect("mark pruned run");

        store
            .compact("automation-1", &HashSet::from(["run-retained".to_string()]))
            .expect("compact viewed runs");
        assert!(store.is_viewed("automation-1", "run-retained"));
        assert!(!store.is_viewed("automation-1", "run-pruned"));

        let reopened = ScheduledRunReadStore::open(path).expect("reopen compacted state");
        assert!(reopened.is_viewed("automation-1", "run-retained"));
        assert!(!reopened.is_viewed("automation-1", "run-pruned"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delete_serializes_followup_operations_and_waiters_observe_not_found() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "serialized delete".to_string(),
                prompt: "test operation lock".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create task");
        let initial_guard = state.lock_operation(&created.id).await;
        let state = Arc::new(state);

        let delete_state = Arc::clone(&state);
        let delete_id = created.id.clone();
        let delete = tokio::spawn(async move { delete_state.delete_task(delete_id).await });
        tokio::task::yield_now().await;
        let resume_state = Arc::clone(&state);
        let resume_id = created.id.clone();
        let resume = tokio::spawn(async move { resume_state.resume_task(resume_id).await });
        tokio::task::yield_now().await;
        assert!(!delete.is_finished());
        assert!(!resume.is_finished());

        drop(initial_guard);
        delete.await.expect("join delete").expect("delete task");
        let resume_error = resume
            .await
            .expect("join resume")
            .expect_err("resume after delete must observe not found");
        assert!(resume_error.contains("Failed to resume scheduled task"));

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn delete_success_is_not_reverted_by_read_state_cleanup_failure() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let mut state = state_without_task_manager();
        let created = state
            .create_for_test(CreateScheduledTaskInput {
                name: "cleanup failure".to_string(),
                prompt: "delete remains successful".to_string(),
                rrule: "FREQ=HOURLY;INTERVAL=1".to_string(),
                cwds: Vec::new(),
                kind: None,
                model: None,
                model_id: None,
                mode: Some("yolo".to_string()),
                allow_shell: Some(false),
                trust_mode: Some(false),
                auto_approve: Some(false),
                paused: Some(false),
                target_session: None,
            })
            .await
            .expect("create task");

        let blocking_parent = dir.join("read-state-parent-is-a-file");
        std::fs::write(&blocking_parent, b"not a directory").expect("write blocking parent");
        let mut registry = ScheduledRunReadRegistry::default();
        registry.viewed_runs.insert(
            created.id.clone(),
            HashSet::from(["viewed-run".to_string()]),
        );
        state.read_state =
            ScheduledRunReadStore::from_registry(blocking_parent.join("read-state.json"), registry);

        let deleted = state
            .delete_for_test(created.id.clone())
            .await
            .expect("automation deletion must remain successful");
        assert_eq!(deleted.id, created.id);
        assert!(
            state
                .automations
                .lock()
                .await
                .get_automation(&created.id)
                .is_err()
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    // Memory organize tasks follow the same rule as the settings-page manual entry:
    // refuse creation while memory is disabled (off by default, force-off for en-ja),
    // or the task is created fine but every run logs a "memory disabled" failure.
    #[tokio::test]
    async fn memory_organize_task_creation_requires_memory_enabled() {
        let _guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = temp_home();
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &dir) };
        let state = state_without_task_manager();
        let input = |kind: Option<String>| CreateScheduledTaskInput {
            name: "记忆整理".to_string(),
            prompt: "整理长期记忆".to_string(),
            rrule: "FREQ=WEEKLY;BYDAY=MO;BYHOUR=9;BYMINUTE=30".to_string(),
            cwds: vec![dir.join("workspace").to_string_lossy().into_owned()],
            kind,
            target_session: None,
            model: None,
            model_id: None,
            mode: Some("yolo".to_string()),
            allow_shell: Some(false),
            trust_mode: Some(false),
            auto_approve: Some(false),
            paused: Some(false),
        };

        // Default config (memory_enabled=false): creation is refused.
        let refused = state
            .create_for_test(input(Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE.to_string())))
            .await;
        assert!(
            refused.is_err(),
            "memory organize tasks must be refused while memory is disabled"
        );

        // With memory enabled, the same input creates successfully.
        let settings = crate::platform::paths::settings_path();
        std::fs::create_dir_all(settings.parent().unwrap()).expect("settings dir");
        std::fs::write(
            &settings,
            "{\"language\":\"zh-Hans\",\"memory_enabled\":true}",
        )
        .expect("write settings");
        let created = state
            .create_for_test(input(Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE.to_string())))
            .await
            .expect("create with memory enabled");
        assert_eq!(
            created.kind.as_deref(),
            Some(SCHEDULED_TASK_KIND_MEMORY_ORGANIZE)
        );

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
