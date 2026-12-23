//! Project-layer commands: cross-store composition and session-existence
//! checks live here; `features::projects` itself does not depend on
//! sessions/codex_acp (dependency-direction constraint).
//!
//! Exposed: list/create/update/delete/move, plus the directory rebind
//! (`rebind_workspace_root`) with its fences (active-turn rejection, busy
//! recheck, idle-gated runtime eviction, baseline recapture).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::features::codex_acp::{
    AcpPool, CodexWorkspaceKind, RebindWorkspacePrefixOutcome, SessionAgentStore,
};

/// Wall-clock deadline for the post-rebind baseline recapture drain
/// (limits-audit EA6a-5, closing the gap documented on the eviction-tail
/// budget below). Baselines are documented best-effort/self-healing: a
/// stale/absent baseline is re-detected by `baseline_is_current` on the next
/// consumer and recaptured there. When the deadline expires the drain is
/// abandoned — in-flight recaptures detach to finish on the blocking pool
/// (their results are unobserved) — and the abandonment is logged with the
/// count so the run never claims work it did not do. The rebind pipeline
/// itself is untouched; only the gate-hold time is bounded.
const REBIND_BASELINE_DRAIN_DEADLINE: Duration = Duration::from_secs(60);

/// Wall-clock budget for the whole idle-gated runtime reclaim tail of a rebind
/// (review #463 round-10 T13). The tail walks every rebound, failed and to-lane
/// retry candidate; each pool call is individually bounded, but a contended pool
/// still charges its bound once per candidate — up to ~6s for a single candidate
/// (the ACP lane's REBIND_ACP_LOCK_TIMEOUT plus the engine lane's two
/// REBIND_EVICT_GATE_TIMEOUT waits). The deadline is checked only BETWEEN
/// candidates, so one in-flight candidate can overrun the budget: a concurrent
/// rebind can be refused REBIND_IN_PROGRESS for up to ~16s in the worst case
/// (review #463 round-13) — a figure that covers ONLY this eviction tail
/// (round-24 review M4; the realistic tail ceiling is ~20s with the ≤5s
/// shell-finalize join, perf minor 10). The PRE-TAIL phases hold the same
/// process-wide gate with no deadline: the metadata loop still has no
/// per-candidate bound, and while the baseline drain is now bounded by
/// REBIND_BASELINE_DRAIN_DEADLINE (60s, abandon-and-continue — see that
/// constant), a large run (hundreds of sessions, multi-MB transcripts, big
/// destination baselines) can still hold the gate for minutes through the
/// metadata loop. Ten seconds is far above the normal tail cost (idle
/// sessions are reclaimed without waiting) and far below a user-visible hang.
const REBIND_EVICT_TAIL_BUDGET: Duration = Duration::from_secs(10);

/// Root replacement with member expulsion — the GUI update lane's §9.9
/// flow: normalize the new set, enumerate sessions under REMOVED roots in
/// both binding stores (checked twins — a read failure aborts before
/// anything moves), and land through `update_project_and_expel`. The
/// enumeration window (user-triggered edit's own milliseconds) is
/// documented rather than fenced; the next ensure/edit of
/// the project re-enumerates, so it is documented rather than fenced.
pub fn replace_project_roots_and_expel(
    store: &ProjectStore,
    sessions: &SessionStore,
    agents: &SessionAgentStore,
    project_id: &str,
    name: Option<String>,
    roots: Vec<PathBuf>,
) -> Result<Project, String> {
    let normalized = ProjectStore::normalize_roots(&roots)
        .map_err(|e| format!("update_project({project_id}): {e:#}"))?;
    let previous_roots = store.get(project_id).map(|project| project.roots);
    let removed = previous_roots
        .map(|previous| removed_roots(&previous, &normalized))
        .unwrap_or_default();
    let mut expel_candidates: Vec<(String, PathBuf)> = Vec::new();
    for root in &removed {
        // Same enumeration as delete_project: sessions under the removed roots in both
        // binding stores; ids with existing assignment entries are skipped on the store side
        // per the tier-① semantics. Narrowing-edit exception: sessions still inside the new
        // roots' territory are not evicted (workspace_covered_by_roots). The cwd is sent
        // along with the id: inside the same transaction the store decides, via the
        // post-edit tier-② resolution, whether to record an explicit move-out — a session
        // still resolving into any project (including shared roots another project still
        // references) gets no tombstone; a blanket move-out would only silently break up
        // projects this edit never touched (review #484 round-11 M4).
        for (session_id, path) in agents
            .try_sessions_under_workspace(root)
            .map_err(|error| {
                format!(
                    "update_project({project_id}): the code-session directory became unreadable ({}); nothing was moved — retry",
                    error.kind()
                )
            })?
        {
            if !workspace_covered_by_roots(&path, &normalized) {
                expel_candidates.push((session_id, path));
            }
        }
    }
    // Round-21 #13 + should-fix 8: the checked form, one walk for ALL removed
    // roots — the comment above used to promise "scan failures must be reported" while the
    // per-root loop called the LOSSY scan (a transient sessions-root failure
    // silently under-enumerated, `removed` recomputed empty on every retry,
    // and the missed move-out was permanent — the "root removed, member
    // revived" class), and each removed root re-walked the whole sessions
    // directory. Fail the command on a read failure (mirroring the rebind
    // lane's to-lane scan — nothing has moved yet, a retry re-enumerates
    // cleanly) and match against any removed root in a single walk. The
    // agents-store scan above stays per-root: it is NOT free — each call
    // runs one read_dir over the code-session directory plus per-orphan
    // sidecar reads and per-match owner stats (the #463 M6 orphan coverage,
    // by design) — but at mutation-path scale (an edit/delete with at most
    // a handful of removed/project roots and the session-retention cap) the cost
    // is ~1ms per root, not the full per-root sessions-directory re-walk
    // the plain lane had; batching it would add a multi-root API for no
    // observable gain (round-24 M2 comment-honesty fix).
    for (session_id, path) in sessions
        .try_workspace_bindings_under_any(&removed)
        .map_err(|error| {
            format!(
                "update_project({project_id}): the sessions directory became unreadable ({}); nothing was moved — retry",
                error.kind()
            )
        })?
    {
        if !workspace_covered_by_roots(&path, &normalized) {
            expel_candidates.push((session_id, path));
        }
    }
    expel_candidates.sort();
    expel_candidates.dedup();
    store
        .update_project_and_expel(project_id, name, normalized, &expel_candidates)
        .map_err(|e| format!("update_project({project_id}): {e:#}"))
}

use crate::features::projects::{
    DeleteProjectReport, EnsureFolderOutcome, MoveSessionOutcome, Project, ProjectStore,
    RebindRootsError, SessionAssignments, removed_roots, workspace_covered_by_roots,
};
use crate::features::sessions::{RebindBindingsOutcome, SessionStore};

use super::sessions::ensure_chat_session;

/// Project-channel memory (§9.2/§9.3): records the creation-time chosen root as the project's
/// remembered primary folder and explicitly assigns the session to the chosen project (tier-1,
/// overriding tier-2 nested grouping — otherwise a folder nested under a wide project root is
/// adopted by the wide project with the smaller position, violating the "join only under the
/// same primary root, otherwise create a new one" decision). Call only after session creation
/// has fully settled; write failures never affect the creation result. Shared by the chat/codex
/// creation lanes. Round-35 M3 (truth-in-advertising): the two sub-writes have DIFFERENT retry
/// stories — a failed `set_last_primary_root` is retried on the next create in that folder,
/// but a failed `move_session_to_project` is per-session and never retried, leaving that one
/// session to tier-2 adoption. The outcome separates them: `Written` (broadcast
/// projects:list_changed — see the desktop regression below) vs
/// `AssignmentFailed` (the caller surfaces the degraded tier-2 fallback to
/// the UI; a refresh alone would silently mis-file the session) vs
/// `NotApplicable` (no project/cwd pair — nothing was recorded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectChoiceRecord {
    NotApplicable,
    Written,
    AssignmentFailed,
}
pub(crate) fn record_project_choice(
    projects: &ProjectStore,
    session_id: &str,
    project_id: Option<&str>,
    cwd: Option<&Path>,
) -> ProjectChoiceRecord {
    let Some((project_id, cwd)) = project_id.zip(cwd) else {
        return ProjectChoiceRecord::NotApplicable;
    };
    // Log hygiene (CodeQL cleartext-logging, same convention as the
    // rebind lanes): the error chain can embed the user's absolute path
    // (the store's "primary root must be one of the project roots"
    // bail), so only the failure site is logged. The primary-root write
    // retries on the next create; the assignment write below does not.
    if projects.set_last_primary_root(project_id, cwd).is_err() {
        eprintln!(
            "[projects] create channel: record last_primary_root failed (retried on the next create)"
        );
    }
    if projects
        .move_session_to_project(session_id, Some(project_id), None)
        .is_err()
    {
        // Round-35 M3: per-session and never retried — surface it instead
        // of swallowing, or the session silently lands in tier-2 grouping
        // while the UI believes the explicit assignment succeeded.
        eprintln!(
            "[projects] create channel: record project assignment failed (session falls back to tier-2 adoption)"
        );
        return ProjectChoiceRecord::AssignmentFailed;
    }
    ProjectChoiceRecord::Written
}

/// Project events are only emitted locally: the projects domain is
/// desktop-only per the bridge contract and is not forwarded until
/// remote-control officially supports project lists (review #447 finding 11:
/// do not forward before a consumer exists). The actual rejection point is
/// the `policy.events` gate (publish_event_inner in remote_control/manager),
/// logged via `forward_local_event`; `RUST_FORWARDED_EVENTS` only dedupes
/// echoes from Frontend sources and is unrelated to this decision (review
/// #463 minor: a previous comment attributed this incorrectly).
fn emit_project_event(app: &AppHandle, event: &str, action: &str) {
    let _ = app.emit(event, serde_json::json!({ "action": action }));
}

/// List-refresh broadcast after the create lanes (chat/codex) write a tier-1 assignment: the
/// store write bypasses the command layer, so without this broadcast the frontend's
/// projectsList.assignments lingers until the next project event, and the sidebar groups the
/// new session by the stale snapshot into whatever wide project tier-2 hits.
pub(crate) fn emit_create_channel_assignment_event(app: &AppHandle) {
    emit_project_event(app, "projects:list_changed", "create_channel_assigned");
}

/// Round-35 M3: the per-session tier-1 assignment write failed (never
/// retried — the session falls back to tier-2 adoption). A distinct reason
/// instead of the plain refresh: the frontend can surface the degradation
/// instead of believing the explicit assignment landed.
pub(crate) fn emit_create_channel_assignment_degraded(app: &AppHandle) {
    emit_project_event(
        app,
        "projects:list_changed",
        "create_channel_assignment_degraded",
    );
}

/// Wire shape of a project root: path + availability (whether the root is
/// still on disk). `available` drives the sidebar's "Folder unavailable ·
/// Rebind" badge — main.jsx's unavailableRoots filter reads exactly this
/// field, and without it every healthy root classifies as unavailable and
/// the badge renders unconditionally (review #463 round-14 R3; main #566
/// removed the field before this PR's badge UI landed, and its "the
/// frontend never reads it" rationale stopped being true at that point).
/// The listing path therefore stats each root once with `is_dir()`; roots number in the
/// single digits, so the cost is negligible.
#[derive(Debug, Clone, Serialize)]
pub struct ProjectRootStatus {
    pub path: PathBuf,
    pub available: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProjectListItem {
    pub id: String,
    pub name: String,
    pub roots: Vec<ProjectRootStatus>,
    pub position: i64,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
    /// `Some("folder")` = a project auto-materialized from a folder; None = manually created.
    /// Data provenance only — takes no part in grouping decisions or delete semantics.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// The project's remembered primary folder (§9.3: the default cwd when creating a session
    /// from the project entry); None = not recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_primary_root: Option<PathBuf>,
    /// 显式归属的会话数;自动归组的成员数由前端分组解析计算(Phase 1)。
    pub assigned_session_count: usize,
}

impl ProjectListItem {
    fn from_project(project: &Project, assigned_session_count: usize) -> Self {
        Self {
            id: project.id.clone(),
            name: project.name.clone(),
            roots: project
                .roots
                .iter()
                .map(|path| ProjectRootStatus {
                    path: path.clone(),
                    available: path.is_dir(),
                })
                .collect(),
            position: project.position,
            created_at: project.created_at,
            updated_at: project.updated_at,
            origin: project.origin.clone(),
            last_primary_root: project.last_primary_root.clone(),
            assigned_session_count,
        }
    }
}

/// list_projects 响应:项目列表 + 全量归属映射(前端三层分组解析的原料,
/// null 归属 = 显式移出)。
#[derive(Debug, Clone, Serialize)]
pub struct ProjectListResponse {
    pub projects: Vec<ProjectListItem>,
    pub assignments: SessionAssignments,
    /// Anti-materialization exclusion list (§3, display form; folded keys are already reverse-
    /// resolved at the store layer — the management panel displays and undoes entries from it).
    pub never_materialize_roots: Vec<String>,
}

/// 项目列表,按 position 有序,含每个 root 的可用性、显式成员数与归属映射。
#[tauri::command]
pub async fn list_projects(store: State<'_, ProjectStore>) -> Result<ProjectListResponse, String> {
    // Round-19 minor 3: the per-project count used to rescan the whole
    // assignments table (and take the read lock) once per project —
    // O(projects × assignments) per listing. One pass over the snapshot
    // builds the id→count map the same `explicit_assignments_of` semantics
    // count from (`Some(project_id)` entries only).
    let assignments = store.assignments_snapshot();
    let mut assigned_counts: HashMap<&str, usize> = HashMap::new();
    for assigned in assignments.values() {
        if let Some(project_id) = assigned.as_deref() {
            *assigned_counts.entry(project_id).or_default() += 1;
        }
    }
    let projects = store
        .list()
        .iter()
        .map(|project| {
            let count = assigned_counts
                .get(project.id.as_str())
                .copied()
                .unwrap_or(0);
            ProjectListItem::from_project(project, count)
        })
        .collect();
    Ok(ProjectListResponse {
        projects,
        assignments,
        never_materialize_roots: store.never_materialize_display_roots(),
    })
}

/// Creates a project. roots may be empty (a pure-label project); when non-empty, each root
/// goes through absoluteness / intra-set invariant validation (dedup/nesting; cross-project
/// overlap is ruled legal by §9.9 and is out of scope here).
#[tauri::command]
pub async fn create_project(
    name: String,
    roots: Option<Vec<PathBuf>>,
    app: AppHandle,
    store: State<'_, ProjectStore>,
) -> Result<ProjectListItem, String> {
    // Root-accepting writer: refuses to commit into an in-flight rebind, which
    // would otherwise re-add a `from`-prefixed root after the rebind's snapshot
    // (review #464 round-6 finding 6). The fence is released when the write is
    // done, not when the command returns.
    let _fence = store.rebind_fence()?;
    let project = store
        .create_project(name, roots.unwrap_or_default())
        .map_err(|e| format!("create_project: {e:#}"))?;
    drop(_fence);
    emit_project_event(&app, "projects:list_changed", "created");
    Ok(ProjectListItem::from_project(&project, 0))
}

/// The rebind-fence predicate for `update_project` (the condition of review #484 round-14
/// MAJOR 1, extracted in round-19 minor 8): both payload shapes that can change
/// translation-domain state must be fenced — the roots replacement and the standalone
/// primary-root patch (the frontend's setPrimaryRoot sends only lastPrimaryRoot, so fencing
/// on roots.is_some() alone missed the shape everybody sends). A pure rename cannot re-add a
/// from-prefixed root and stays fence-free. Extracted as a pure function for mutation
/// resistance: drop either arm and the fence predicate's per-arm tests go red immediately
/// (same pattern as `align_probe_busy`).
fn update_requires_rebind_fence(
    roots: Option<&Vec<PathBuf>>,
    last_primary_root: Option<&Path>,
) -> bool {
    roots.is_some() || last_primary_root.is_some()
}

/// 更新项目:名称与 roots 均为可选补丁,None 保持不变。
#[tauri::command]
pub async fn update_project(
    project_id: String,
    name: Option<String>,
    roots: Option<Vec<PathBuf>>,
    last_primary_root: Option<PathBuf>,
    app: AppHandle,
    store: State<'_, ProjectStore>,
    sessions: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
) -> Result<ProjectListItem, String> {
    // Gated whenever translation-domain state can change: the roots
    // replacement AND the standalone primary-root patch (review #484
    // round-14 MAJOR 1 — the frontend's setPrimaryRoot sends only
    // lastPrimaryRoot, so gating on `roots.is_some()` left the shape
    // everybody sends unfenced while fencing a shape nobody sends). A pure
    // rename cannot re-add a from-prefixed root and stays fence-free.
    let _fence = if update_requires_rebind_fence(roots.as_ref(), last_primary_root.as_deref()) {
        Some(store.rebind_fence()?)
    } else {
        None
    };
    let project = match roots {
        Some(roots) => replace_project_roots_and_expel(
            &store,
            &sessions,
            acp_pool.agents(),
            &project_id,
            name,
            roots,
        )?,
        // Round-19 minor 4: the pure-primary patch (the setPrimaryRoot
        // shape) used to run a no-op `update_project(None, None)` FIRST —
        // which stamps `updated_at` and persists, then
        // `set_last_primary_root` persists again, and when the membership
        // check rejects, the spurious bump has already landed (visible in
        // list_projects). With no rename and no roots payload there is
        // nothing to write here: fetch the current record instead.
        None => match name {
            Some(name) => store
                .update_project(&project_id, Some(name), None)
                .map_err(|e| format!("update_project({project_id}): {e:#}"))?,
            None => store
                .get(&project_id)
                .ok_or_else(|| format!("update_project({project_id}): project not found"))?,
        },
    };
    // Remembered primary folder (§9.2): explicit patch; must be a member of roots (store-validated).
    // Inside the fence (review #484 round-13 minor 2, gate widened by
    // round-14 MAJOR 1 to cover this standalone patch): last_primary_root
    // memory is translated by the rebind, so committing it unfenced would
    // let it land under a stale `from` spelling. The guard drops at scope
    // end.
    let project = match last_primary_root {
        Some(root) => match store.set_last_primary_root(&project_id, &root) {
            Ok(updated) => updated,
            Err(e) => {
                // The roots replacement (when present) already persisted: the
                // frontend must observe it even though the command fails, so
                // the event goes out before the error does (review #484
                // MINOR — a half-committed write must not leave a stale
                // sidebar).
                emit_project_event(&app, "projects:list_changed", "updated");
                return Err(format!("update_project({project_id}) primary root: {e}"));
            }
        },
        None => project,
    };
    let count = store.assigned_session_ids(&project_id).len();
    emit_project_event(&app, "projects:list_changed", "updated");
    Ok(ProjectListItem::from_project(&project, count))
}

/// Deletes a project: members are always written as explicit move-outs (tombstones, which
/// stay ungrouped and are not revived by the folder's next auto-materialization); sessions
/// themselves are never deleted. Returns the affected session ids, but the current frontend
/// discards the return value (no consumer in handleDeleteProject) — the field is reserved
/// on the protocol surface for a future prompt feature.
#[tauri::command]
pub async fn delete_project(
    project_id: String,
    app: AppHandle,
    store: State<'_, ProjectStore>,
    sessions: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
) -> Result<DeleteProjectReport, String> {
    // Same rebind fence as the sibling root-accepting writers (review #484
    // round-13 minor 2): the delete's tombstone writes are translation-domain
    // state, and committing them mid-rebind lets pre-translation spellings
    // escape. Fail-fast: a concurrent rebind answers REBIND_IN_PROGRESS.
    let _fence = store.rebind_fence()?;
    // Enumerate the auto-grouped members: sessions under any of the project's roots in both
    // binding stores. Ids with existing assignment entries are skipped on the store side per
    // the tier-① semantics (explicitly assigned elsewhere / already moved out is not a member).
    let roots = store
        .get(&project_id)
        .map(|project| project.roots.clone())
        .unwrap_or_default();
    let mut expel_session_ids = Vec::new();
    for root in &roots {
        // Per-root scan of the agents store — same cost shape as the expel
        // lane's (read_dir over the code-session directory + orphan sidecar
        // stats per root; NOT an in-memory-only read — round-24 M2
        // comment-honesty fix), acceptable at delete-path scale.
        for (session_id, _) in acp_pool
            .agents()
            .try_sessions_under_workspace(root)
            .map_err(|error| {
                format!(
                    "delete_project({project_id}): the code-session directory became unreadable ({}); nothing was deleted — retry",
                    error.kind()
                )
            })?
        {
            expel_session_ids.push(session_id);
        }
    }
    // Round-21 #13 + should-fix 8 (same rationale as the expel lane): the
    // checked form and a single sessions-directory walk matching any project
    // root — a transient read failure fails the delete instead of silently
    // under-enumerating members the next folder materialization would
    // revive. The SF7 enumeration-window residual is documented at the
    // helper.
    for (session_id, _) in sessions
        .try_workspace_bindings_under_any(&roots)
        .map_err(|error| {
            format!(
                "delete_project({project_id}): the sessions directory became unreadable ({}); nothing was deleted — retry",
                error.kind()
            )
        })?
    {
        expel_session_ids.push(session_id);
    }
    let report = store
        .delete_project(&project_id, &expel_session_ids)
        .map_err(|e| format!("delete_project({project_id}): {e:#}"))?;
    emit_project_event(&app, "projects:list_changed", "deleted");
    Ok(report)
}

/// 移动会话归属(纯归档操作,运行中的会话同样允许)。
/// `project_id = None` 表示显式移出;`add_workspace_root = true` 时把该会话
/// 绑定的项目目录顺带加为目标 root——临时会话没有项目目录,该组合报错。
/// 物理层(工作目录绑定)永不触碰。
#[tauri::command]
pub async fn move_session_to_project(
    session_id: String,
    project_id: Option<String>,
    add_workspace_root: Option<bool>,
    app: AppHandle,
    store: State<'_, ProjectStore>,
    sessions: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
) -> Result<MoveSessionOutcome, String> {
    // 先确认会话真实存在:session_kind 现在对未知 id 硬失败（classify 拒绝，
    // round-3 c632e6091 起），单靠它无法区分「不存在」与「损坏」,因此像
    // set_session_pinned 一样补一次真实 load。scheduled-run 的拒绝是归属域自身的产品决策(归属表只收
    // chat 会话)——兄弟元数据命令(delete/rename/pin)并不拒绝
    // scheduled-run,此处不与它们同口径。
    // Aux conversations are anchored to their main session (round-34
    // minor 3): admitting them into the assignments table would create the
    // ghost-entry class the sibling metadata guards prevent.
    if crate::features::sessions::is_aux_session_id(&session_id) {
        return Err(
            "move_session_to_project: auxiliary conversations are managed through their main session"
                .to_string(),
        );
    }
    // ensure_chat_session 的每条错误已自带 `{action}: ` 前缀（含 classify
    // 失败），这里不再包一层同名前缀——此前渲染成
    // "move_session_to_project: move_session_to_project: …"（round-11 审）。
    ensure_chat_session(&sessions, &session_id, "move_session_to_project")?;
    sessions
        .load(&session_id)
        .map_err(|e| format!("move_session_to_project({session_id}): {e:#}"))?;
    // The rebind fence is taken only when this command can touch directories
    // (`add_workspace_root`: detection + adding a root): a pure assignment
    // move writes no roots, so fencing it would reject a harmless move for
    // the whole rebind — the same rationale as update_project's rename path
    // (review #464 follow-up minor 9). When taken, the fence comes FIRST,
    // before the workspace detection below: a rebind starting and completing
    // inside the detection window would otherwise let this command commit a
    // stale `from`-prefixed root — exactly the broken-link state the fence
    // exists to prevent (review #464 round-7 B3). Root-accepting writer under
    // the same fence: `add_workspace_root` adds a directory to a project and
    // the store re-validates overlap, so committing mid-rebind can both
    // re-add a `from`-prefixed root and bind a session under `from` after the
    // rebind's candidate snapshot (review #464 round-6 finding 6).
    let _fence = if add_workspace_root.unwrap_or(false) {
        Some(store.rebind_fence()?)
    } else {
        None
    };
    let workspace_root = if add_workspace_root.unwrap_or(false) {
        if project_id.is_none() {
            return Err(
                "move_session_to_project: add_workspace_root requires project_id".to_string(),
            );
        }
        // Unified workspace probing (cross-mode fusion): code/ACP sessions
        // resolve via the agent record; plain bound sessions fall back to the
        // dual-root signal — execution root != ledger root ⇒ bound, with the
        // execution root as the bound directory (#445 binding semantics).
        // Both absence modes — an agent record that exists but is not
        // project-shaped (e.g. temporary) and a missing record (Err) — fall
        // through to the same fallback, never letting Ok(Temporary)
        // short-circuit into an error (review #452 finding 4).
        let detected = match acp_pool.workspace_info(&session_id) {
            Ok(info) if info.workspace_kind == CodexWorkspaceKind::Project => {
                Some(PathBuf::from(info.workspace_path))
            }
            _ => sessions
                .session_roots(&session_id)
                .ok()
                // The bound flag is the authoritative verdict: never
                // substitute a ledger != execution path comparison for it
                // (documented contract of SessionRoots::bound; review #464
                // MINOR 7).
                .filter(|roots| roots.bound)
                .map(|roots| roots.execution),
        };
        match detected {
            Some(path) => Some(path),
            None => {
                return Err(format!(
                    "move_session_to_project({session_id}): session has no project folder to add"
                ));
            }
        }
    } else {
        None
    };
    // Root-accepting writer under the SAME fence acquired above (review #464
    // round-6 finding 6): `add_workspace_root` adds a directory to a project
    // and the store re-validates the intra-set invariants, so committing mid-rebind can both
    // re-add a `from`-prefixed root and bind a session under `from` after the
    // rebind's candidate snapshot. One acquisition only: the RAII token is not
    // re-entrant, and a shadowed second `rebind_fence()` here would reject
    // against the still-held first one, failing the command unconditionally
    // (review #484 B-followup).
    let outcome = store
        .move_session_to_project(
            &session_id,
            project_id.as_deref(),
            workspace_root.as_deref(),
        )
        .map_err(|e| format!("move_session_to_project({session_id}): {e:#}"))?;
    drop(_fence);
    emit_project_event(&app, "projects:list_changed", "moved");
    Ok(outcome)
}

/// Auto-materialization of folder projects (Codex-client-style adoption): roots are aggregated
/// by the frontend from the session list's workspace values (client-driven, same as Codex
/// `project/import` being initiated by the desktop). Idempotent: already-anchored roots are
/// reused / conflicts are reported per root; the list-changed broadcast fires only when
/// something was newly created.
#[tauri::command]
pub async fn ensure_folder_projects(
    roots: Vec<PathBuf>,
    app: AppHandle,
    store: State<'_, ProjectStore>,
) -> Result<Vec<EnsureFolderOutcome>, String> {
    // Same fence as its sibling root-accepting writers: materializing a
    // project mid-rebind could re-add a `from`-prefixed root after the
    // rebind's candidate snapshot (review #484 round-3 minor).
    let _fence = store.rebind_fence()?;
    let outcomes = store
        .ensure_folder_roots(&roots)
        .map_err(|e| format!("ensure_folder_projects: {e:#}"))?;
    if outcomes
        .iter()
        .any(|outcome| matches!(outcome, EnsureFolderOutcome::Created { .. }))
    {
        emit_project_event(&app, "projects:list_changed", "folder_ensured");
    }
    Ok(outcomes)
}

/// Anti-materialization exclusion list (§3): `never = true` means "no longer auto-create a
/// project for this folder"; `false` undoes it. Visible, undoable, idempotent; it only
/// affects future auto-materialization — existing projects are unaffected. Returns the
/// updated exclusion list; the panel/sidebar refresh via projects:list_changed.
#[tauri::command]
pub async fn projects_set_never_materialize(
    root: PathBuf,
    never: bool,
    app: AppHandle,
    store: State<'_, ProjectStore>,
) -> Result<Vec<String>, String> {
    // Same rebind fence as the sibling root-accepting writers (review #484
    // round-13 minor 2): the exclusion list is translated by the rebind, so
    // the write must not commit between the rebind's candidate snapshot and
    // its translation.
    let _fence = store.rebind_fence()?;
    let roots = store
        .set_never_materialize(&root, never)
        .map_err(|e| format!("projects_set_never_materialize: {e:#}"))?;
    emit_project_event(&app, "projects:list_changed", "never_materialize_changed");
    Ok(roots)
}

/// Result report of `align_session_to_project`. When applied=false, reason distinguishes
/// `no_project` (no assignment), `no_change` (the keychain already matches the project), and
/// `write_skipped` (the binding store wrote nothing: agent record gone / sidecar unreadable,
/// disk unchanged).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlignOutcome {
    pub session_id: String,
    /// Post-alignment keychain snapshot (current snapshot if unchanged): primary slot = session cwd.
    pub roots: Vec<PathBuf>,
    pub applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Both stores were written but the live-engine push (SyncSession or the session load
    /// preceding it) failed, or the pre-push recheck found a turn that had opened outside the
    /// fence window (see the command doc): the engine's current incarnation keeps the old
    /// root set — a wider set when the alignment narrowed the keychain, i.e. the over-grant
    /// direction, which must surface instead of staying silent (review #484 round-9 N2 /
    /// round-11 M1). The next spawn/resume backfills the same snapshot from the binding
    /// store and converges.
    #[serde(default, skip_serializing_if = "align_push_not_failed")]
    pub live_push_failed: bool,
    /// Both stores were written, but a durable copy behind the index failed to
    /// converge (review #484 round-10 M2; round-34 minor 9 wording — the flag
    /// covers BOTH lanes): the native lane's `code-session.json` sidecar
    /// rewrite OR the ACP lane's `acp-state.json` convergence patch. The index
    /// holds the narrowed post-align keychain while the failing artifact
    /// lingers on the wider pre-align root set — on index loss,
    /// `restore_missing_code_session_record` / the ACP recovery read would
    /// resurrect the wider set; the over-grant direction must surface. The
    /// next successful align/rebind rewrite converges.
    #[serde(default, skip_serializing_if = "align_sidecar_not_stale")]
    pub sidecar_stale: bool,
}

/// `skip_serializing_if` needs an `&bool` predicate (`std::ops::Not::not` takes its argument
/// by value — signature mismatch).
fn align_push_not_failed(live_push_failed: &bool) -> bool {
    !*live_push_failed
}

/// `skip_serializing_if` needs an `&bool` predicate (same as `align_push_not_failed`).
fn align_sidecar_not_stale(sidecar_stale: &bool) -> bool {
    !*sidecar_stale
}

/// Composite predicate for the align command's two busy probes (review #484 round-18 M2): busy
/// if any input is true. Extracted as a pure function for mutation-resistant tests — a fence
/// that misses an input (most typically `compaction_busy`: manual compaction holds no turn
/// reservation and blinds all three turn-side probes) turns the unit test red immediately.
fn align_probe_busy(
    acp_busy: bool,
    engine_busy: bool,
    scheduled_busy: bool,
    compaction_busy: bool,
) -> bool {
    acp_busy || engine_busy || scheduled_busy || compaction_busy
}

/// Align to project (§6/§9.7 explicit action): replaces the session's keychain snapshot with
/// ALL of its project's roots **at this moment** — primary slot = the session's own cwd (the
/// door never changes, §9.2); extra roots = the project roots minus the cwd, order preserved.
/// Project resolution follows the frontend rule: explicit assignment first, and on multiple
/// tier-② hits the smallest position wins (resolve_session_project).
///
/// Dual-store write (agent record / plain-binding sidecar, the same dual write as rebind);
/// live engines are pushed via `Op::SyncSession`, effective next turn. Fences: active turns
/// (ACP prompt / native turn / scheduled round) and the manual-compaction window (compaction
/// holds no turn reservation, review #484 round-18 M2) are rejected with the typed
/// ALIGN_BUSY; that busy probe covers only the probe moment — the push leg re-checks once
/// after the `handle_for` await, and a turn that opened outside the window downgrades the
/// push to `live_push_failed` (a transcript snapshot must not enter a busy engine, review
/// #484 round-11 M1); an in-progress rebind is refused by the rebind gate (reading
/// project.roots and writing must stay inside the same rebind timeline, or the untranslated
/// from-spelled roots would be written back into the just-translated session keychain);
/// temporary/scheduled sessions without a bound workspace get ALIGN_NO_WORKSPACE.
/// Idempotent: when the keychain already matches exactly, returns applied=false,
/// reason=no_change.
///
/// The two gates' deliberate divergence (round-19 minor 7 cross-reference, pin:
/// `align_persists_a_project_ancestor_root_by_design`; delivery pin
/// `compose_delivers_a_project_backed_ancestor_root`):`create_session`
/// intake (sessions::validators) hard-rejects "an extra root that is an ancestor of the
/// primary root" — that is privilege widening declared by the caller; align instead swaps the
/// project's **entire** root set into the keychain — project roots may by design cover a
/// member session's cwd (the §9.7 declaration semantics), so the `[cwd, ancestor]` shape is
/// deliberately allowed here — the ancestor is vouched for by the project's existence, not
/// by the caller's say-so.
/// Round-46 M5: the kernel's typed markers (`ALIGN_BUSY` /
/// `ALIGN_NO_WORKSPACE`) are classified by prefix in the frontend
/// (`startsWith`), so the generic command prefix must not bury them —
/// marker errors render verbatim, everything else keeps the context
/// prefix. The command-shell busy arm above was already returned
/// unwrapped; this closes the asymmetry for the kernel legs.
fn render_align_error(e: anyhow::Error) -> String {
    let rendered = format!("{e:#}");
    // Round-48 minor 1: several kernel legs already render with this
    // command's prefix (retention-purge, aux guard, store reads); prefixing
    // those again double-prefixes the user-facing message.
    if rendered.starts_with("ALIGN_") || rendered.starts_with("align_session_to_project: ") {
        rendered
    } else {
        format!("align_session_to_project: {rendered}")
    }
}

#[tauri::command]
pub async fn align_session_to_project(
    session_id: String,
    app: AppHandle,
    store: State<'_, ProjectStore>,
    sessions: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
    engines: State<'_, crate::features::assistant::engine_pool::EnginePool>,
) -> Result<AlignOutcome, String> {
    // Same fence as its sibling root-accepting writers: align snapshots
    // project.roots into the binding stores, so committing mid-rebind would
    // read the still-untranslated `from`-spelled roots (the rebind's project
    // lane runs last) and overwrite the just-translated session keychains
    // with dead prefixes (review #484 round-6 finding; same hazard class as
    // the round-1 M3 fixes).
    let _fence = store.rebind_fence()?;
    // Active-turn fence (same rule as the rebind gate): any running prompt/turn/scheduled
    // round is rejected outright. The manual-compaction window counts as busy too (review
    // #484 round-18 M2): compact_now only enqueues Op::CompactContext and holds no turn
    // reservation, so all three turn-side probes go blind while a compaction runs, and the
    // push leg's SyncSession would wholesale-overwrite session.messages with the
    // pre-compaction disk snapshot, silently rolling back the manual compaction the user
    // just ran.
    // Round-29 M3: the ACP half goes through the BOUNDED
    // `rebind_blocking_sessions` — `is_turn_active` waits on the pool's
    // sessions lock without a bound, and holding the process-wide fence
    // across that await made every fenced writer app-wide fail with a
    // misleading REBIND_IN_PROGRESS for the duration of one cold spawn's
    // handshake (the accessor's own doc forbids exactly this). `None` = the
    // state could not be read in time: refuse with the typed busy marker
    // rather than guess.
    let acp_blocking = acp_pool
        .rebind_blocking_sessions(std::slice::from_ref(&session_id))
        .await;
    if acp_blocking.is_none() {
        return Err(
            "ALIGN_BUSY: the session's agent runtime state could not be read in time; retry in a moment"
                .to_string(),
        );
    }
    let busy = align_probe_busy(
        acp_blocking.is_some_and(|ids| ids.iter().any(|id| id == &session_id)),
        engines.is_turn_active(&session_id),
        engines.is_scheduled_turn_running(&session_id),
        engines.is_compaction_in_flight(&session_id),
    );
    // Round-11 R1 (review #484 round-11): the keychain writer now takes the
    // cross-process section lock (it polls up to SECTION_LOCK_TIMEOUT), so
    // the whole decide-and-persist kernel must join on a blocking worker —
    // running it inline on the async executor stalls every task on the
    // runtime for the duration of the lock wait (the round-49
    // `on_blocking_labeled` convention every other index mutator follows).
    // The store handles are Arc clones, so the kernel sees the same state.
    let mut outcome = {
        let projects = store.inner().clone();
        let sessions_store = sessions.inner().clone();
        let agents = acp_pool.agents().clone();
        let align_session_id = session_id.clone();
        crate::features::codex_acp::on_blocking_labeled("align_session_to_project", move || {
            align_session_keychain(
                &align_session_id,
                AlignStores {
                    projects: &projects,
                    sessions: &sessions_store,
                    agents: &agents,
                },
                busy,
            )
            .map_err(|e| anyhow::anyhow!(e))
        })
        .await
        .map_err(render_align_error)?
    };
    // Released after the read+write pair, before the engine-push awaits: a
    // concurrent rebind must not wait on live-engine I/O (sibling pattern).
    drop(_fence);
    if !outcome.applied {
        // Nothing was written (no_project / no_change / write_skipped): no live-engine push
        // and no event — the running state must not diverge from disk (review #484 B3).
        return Ok(outcome);
    }

    // Push the new root set to the live engine (effective next turn); a push failure does
    // not block — the next spawn/resume backfills the same snapshot from the binding store.
    // But the failure must surface with the outcome (live_push_failed): on a narrowing
    // alignment the live engine keeps the older, wider root set — the over-grant direction
    // must not be silent (review #484 round-9 N2).
    if let Some(engine) = engines.handle_for(&session_id).await {
        // Re-check once after handle_for's await (sibling pattern,
        // engine_pool stop backstop): a turn whose reserve gate opened after
        // the pre-align probe but whose SendMessage entered the engine
        // mailbox before this SyncSession would complete and persist, then
        // be wholesale-replaced by the stale pre-turn snapshot below —
        // silent transcript loss is strictly worse than the over-grant the
        // live_push_failed outcome exists to surface (review #484
        // round-10/11 M1). The manual-compaction window is counted here too
        // (review #484 round-18 M2): a compaction enqueued between the two
        // probes holds no turn reservation, and the stale pre-compaction
        // snapshot below would silently roll it back. Degraded to
        // live_push_failed: the disk alignment stands and the next
        // spawn/resume converges.
        // Round-29 M3: bounded accessor here too — the fence is already
        // released at this point, but the same unbounded-wait hazard applies
        // to the command's own latency; an unreadable state degrades to
        // live_push_failed (the disclosed over-grant-visible outcome) rather
        // than stalling the await chain.
        let acp_blocking_now = acp_pool
            .rebind_blocking_sessions(std::slice::from_ref(&session_id))
            .await;
        let acp_state_unreadable = acp_blocking_now.is_none();
        let busy_now = align_probe_busy(
            acp_blocking_now.is_some_and(|ids| ids.iter().any(|id| id == &session_id)),
            engines.is_turn_active(&session_id),
            engines.is_scheduled_turn_running(&session_id),
            engines.is_compaction_in_flight(&session_id),
        );
        if busy_now || acp_state_unreadable {
            outcome.live_push_failed = true;
        } else {
            match sessions.load(&session_id) {
                Ok(saved) => {
                    if let Err(error) = engine
                        .sync_session(session_id.clone(), saved.messages)
                        .await
                    {
                        eprintln!(
                            "[projects] align_session_to_project: push roots to live engine failed: {error:#}"
                        );
                        outcome.live_push_failed = true;
                    }
                }
                Err(error) => {
                    // CodeQL cleartext-logging (review #463 round 7, same
                    // convention as the rebind lane below): the error context
                    // embeds the session id (sessions/<id>.json paths), so only
                    // the root cause — which never carries paths or ids — is
                    // logged.
                    eprintln!(
                        "[projects] align_session_to_project: load session for live push failed: {}",
                        error.root_cause()
                    );
                    outcome.live_push_failed = true;
                }
            }
        }
    }
    // List-surface refresh: workspace_roots ships with list_sessions / the code session
    // list; the chat lane refetches via the bridge layer's existing session:list_changed
    // subscription (the code lane calls refreshSessions itself at the frontend align site).
    super::sessions::emit_session_event(&app, "session:list_changed", &session_id, "aligned");
    Ok(outcome)
}

/// The three stores `align_session_to_project` depends on (extracted so command-level tests bypass
/// Tauri State/AppHandle).
pub(crate) struct AlignStores<'a> {
    pub projects: &'a ProjectStore,
    pub sessions: &'a SessionStore,
    pub agents: &'a SessionAgentStore,
}

/// The "decide and persist" kernel of the align command: the command shell owns the
/// active-turn probe (`busy`), the live-engine push and the event emission; here we only
/// read the stores, write the two binding stores, and report `applied` honestly.
///
/// Difference from rebind (what the busy recheck covers): rebind's recheck targets the window
/// where "a turn opening between the fence and the multi-file migration executes against the
/// old directory"; align's **store-write leg** is an atomic single-record/sidecar rewrite
/// that never moves the session's own cwd (the keychain only swaps extra roots — §9.2, the
/// door never changes), so a turn started inside the fence window still executes on the same
/// cwd, the new root set takes effect next turn via SyncSession, and a retry has no value —
/// hence no recheck after the write. The **engine-push leg** differs: a transcript snapshot
/// entering a busy engine would wholesale-overwrite concurrently completed turns, so the
/// command shell re-checks once after the `handle_for` await, downgrading to
/// `live_push_failed` once busy (review #484 round-11 M1). The push reaches only the native
/// engine: a live third-party ACP process does not receive it (its keychain is a host-side
/// projection; §6 stage-gate discloses its delivery semantics), and the next spawn/resume
/// backfills the same snapshot from the binding store (review #484 round-13 M3 wording fix).
pub(crate) fn align_session_keychain(
    session_id: &str,
    stores: AlignStores<'_>,
    busy: bool,
) -> Result<AlignOutcome, String> {
    // Owner gate (round-31 MAJOR 1, the round-30 MAJOR-2 contract for the
    // sweep applied to its sibling writer here): a retention purge deletes
    // the SavedSession record and session directory but leaves the index
    // record alive — aligning such a ghost would rewrite it, resurrect the
    // purged `sessions/<id>/` directory via the sidecar write's
    // create_dir_all, and emit session:list_changed for a dead id ("dead
    // ids are never reported, hence never evented"). The plain lane cannot
    // hit this (its binding read falls to unbound first), so the gate is
    // scoped to the agent-bound path the way the sweep's is.
    if stores.agents.get(session_id).workspace_kind == CodexWorkspaceKind::Project
        && !stores.agents.binding_owner_exists(session_id)
    {
        return Err(format!(
            "align_session_to_project: session {session_id} no longer exists (retention-purged)"
        ));
    }
    // Aux guard (round-21 should-fix 3, mirroring move_session_to_project):
    // an aux conversation has no keychain of its own — without this guard it
    // fell through to the misleading ALIGN_NO_WORKSPACE copy below.
    if crate::features::sessions::is_aux_session_id(session_id) {
        return Err(
            "align_session_to_project: auxiliary conversations are managed through their main session"
                .to_string(),
        );
    }
    // Bound/cwd resolution (review #484 M1): a project-shaped agent record —
    // native code OR ACP — carries the authoritative binding, so the agent
    // lane takes cwd straight from the record. The plain-lane resolver
    // (lib.rs) only covers native code sessions (`code_project_workspace`)
    // plus the plain binding sidecar; an ACP project session has mode=Plain
    // and no sidecar, so routing it through `session_roots` would always read
    // as unbound and align could never succeed for ACP.
    let agent_record = stores.agents.get(session_id);
    let agent_workspace = if agent_record.workspace_kind == CodexWorkspaceKind::Project {
        agent_record.workspace_path.clone()
    } else {
        None
    };
    let (agent_bound, cwd) = match agent_workspace {
        Some(path) => (true, path),
        None => {
            let session_roots = stores
                .sessions
                .session_roots(session_id)
                .map_err(|e| format!("align_session_to_project: {e:#}"))?;
            if !session_roots.bound {
                return Err(
                    "ALIGN_NO_WORKSPACE: session has no bound workspace (temporary sessions cannot align)"
                        .to_string(),
                );
            }
            (false, session_roots.execution)
        }
    };

    // Current snapshot: the agent record (code/ACP) or the plain-binding sidecar.
    let current = if agent_bound {
        stores.agents.session_workspace_roots(session_id)
    } else {
        stores.sessions.session_workspace_roots(session_id)
    };
    if !agent_bound
        && stores
            .sessions
            .session_workspace_binding(session_id)
            .is_none()
    {
        return Err(
            "ALIGN_NO_WORKSPACE: session has no bound workspace (temporary sessions cannot align)"
                .to_string(),
        );
    }

    let Some(project) = stores.projects.resolve_session_project(session_id, &cwd) else {
        return Ok(AlignOutcome {
            session_id: session_id.to_string(),
            roots: current,
            applied: false,
            reason: Some("no_project".to_string()),
            live_push_failed: false,
            sidecar_stale: false,
        });
    };
    let next = ProjectStore::keychain_for_workspace(&cwd, &project.roots);
    // Round-40 (zhuowp P2 + Jensen follow-up): the ancestors align is
    // granting — computed BEFORE the no_change gate so the gate can also
    // require the recorded provenance to be converged.
    let explicit_ancestors: Vec<std::path::PathBuf> = next
        .iter()
        .skip(1)
        .filter(|root| {
            let root_lexical = crate::features::sessions::lexical_normalize(root);
            root_lexical != cwd && cwd.starts_with(&root_lexical)
        })
        .cloned()
        .collect();
    // Round-10 m3: a legacy empty snapshot is semantically [cwd] — the base
    // normalizes empty to the cwd — so aligning it must report no_change
    // instead of rewriting the sidecar, pushing the live engine, and firing
    // session:list_changed for zero grant difference.
    let same = (current.len() == next.len()
        && current.iter().zip(next.iter()).all(|(a, b)| a == b))
        || (current.is_empty()
            && next.len() == 1
            && next[0] == ProjectStore::keychain_for_workspace(&cwd, &[])[0]);
    // Round-40 (Jensen follow-up on the provenance fix): a snapshot aligned
    // BEFORE the provenance field existed reads current == next and used to
    // take the no_change exit without ever writing the provenance — the
    // granted ancestor then dropped at delivery after the backing project
    // mutated, the exact regression the fix exists to close. Convergence
    // before no_change, the same discipline as the round-26 MAJOR-2 stale
    // sidecar below: when the recorded provenance differs from the computed
    // grants, fall through to the write path.
    let recorded_provenance = if agent_bound {
        stores.agents.session_explicit_ancestor_roots(session_id)
    } else {
        stores.sessions.session_explicit_ancestor_roots(session_id)
    };
    let provenance_converged = recorded_provenance == explicit_ancestors;
    let stale_native_sidecar = if agent_bound && same {
        match stores.agents.code_sidecar_workspace_roots(session_id) {
            Some(sidecar_roots) if !sidecar_roots.is_empty() => {
                !(sidecar_roots.len() == next.len()
                    && sidecar_roots.iter().zip(next.iter()).all(|(a, b)| a == b))
            }
            // Round-29 M1: the ACP twin. `code_sidecar_workspace_roots` is
            // None for every ACP session (no code-session sidecar — removed
            // at set_acp_workspace), so the ACP lane's stale artifact, the
            // acp-state.json workspace.roots patch that failed as
            // state_committed=false, never healed: the retry read
            // current == next from the index and returned no_change while
            // the durable copy kept the wider pre-align set (an index loss
            // resurrects it). Compare the acp-state roots the same way; on
            // mismatch fall through to the write path, which re-runs the
            // convergence patch and reports the honest outcome.
            _ if stores.agents.get(session_id).backend.is_acp() => {
                match stores.agents.acp_state_workspace_roots(session_id) {
                    Some(state_roots) if !state_roots.is_empty() => {
                        !(state_roots.len() == next.len()
                            && state_roots.iter().zip(next.iter()).all(|(a, b)| a == b))
                    }
                    // Round-31 minor 7: an EXISTING state file whose roots
                    // are empty while the target is multi-root is also a
                    // divergent durable copy (a failed convergence can leave
                    // exactly this); heal it through the write path. Only a
                    // MISSING file stays false — its creation is the spawn
                    // lane's ownership, not the align retry's.
                    Some(_) => next.len() > 1,
                    None => false,
                }
            }
            _ => false,
        }
    } else {
        false
    };
    if same && provenance_converged && !stale_native_sidecar {
        return Ok(AlignOutcome {
            session_id: session_id.to_string(),
            roots: next,
            applied: false,
            reason: Some("no_change".to_string()),
            live_push_failed: false,
            sidecar_stale: false,
        });
    }

    if busy {
        return Err(
            "ALIGN_BUSY: an active turn is in progress, retry when the session is idle".to_string(),
        );
    }

    // Dual-store write: the agent record (native code sessions also rewrite their sidecar) /
    // the plain sidecar. applied=false = the store wrote nothing (agent record gone / sidecar
    // unreadable): do not claim applied — the command layer skips the live-engine push and
    // events on it (review #484 B3). A sidecar rewrite failure on the agent lane is no longer
    // swallowed (review #484 round-10 M2): the index is committed while the sidecar lingers
    // on the old root set, and an index-loss recovery would resurrect it in the over-grant
    // direction — surfaced via outcome.sidecar_stale.
    let (written, sidecar_stale) = if agent_bound {
        let write = stores
            .agents
            .set_session_workspace_roots_with_explicit_ancestors(
                session_id,
                next.clone(),
                explicit_ancestors.clone(),
            )
            .map_err(|e| format!("align_session_to_project: {e:#}"))?;
        (
            write.applied,
            // Round-13 M3: a failed acp-state.json convergence on the ACP lane
            // surfaces through the same over-grant flag as a failed native
            // sidecar rewrite — the durable ACP copy keeps the wider pre-align
            // set either way.
            write.sidecar_committed == Some(false) || write.state_committed == Some(false),
        )
    } else {
        let written = stores
            .sessions
            .set_session_workspace_roots_with_explicit_ancestors(
                session_id,
                next.clone(),
                explicit_ancestors.clone(),
            )
            .map_err(|e| format!("align_session_to_project: {e:#}"))?;
        (written, false)
    };
    if !written {
        return Ok(AlignOutcome {
            session_id: session_id.to_string(),
            roots: current,
            applied: false,
            reason: Some("write_skipped".to_string()),
            live_push_failed: false,
            sidecar_stale: false,
        });
    }
    Ok(AlignOutcome {
        session_id: session_id.to_string(),
        roots: next,
        applied: true,
        reason: None,
        live_push_failed: false,
        sidecar_stale,
    })
}

/// Result report of rebind_workspace_root: per-session outcomes + affected
/// projects. Rebind is idempotent and failures can be retried directly (the
/// candidate snapshot includes retry items "already under to but metadata
/// not synced"; the succeeded parts rerun as no-ops).
#[derive(Debug, Clone, Default, Serialize)]
pub struct RebindWorkspaceReport {
    pub rebound_session_ids: Vec<String>,
    pub failed_session_ids: Vec<String>,
    pub affected_project_ids: Vec<String>,
    /// Sessions found in an active turn by the post-migration recheck or
    /// skipped by the idle-gated eviction: their bindings moved, but a turn
    /// may still execute against the old directory. The frontend keeps the
    /// dialog open on a non-empty list (also when nothing failed) and its
    /// retry feeds these ids back as `previous_post_busy_session_ids`, so the
    /// next run can tell a carryover post-busy session (moved by an earlier
    /// run, runtime still resident with the old cwd — must be reclaimed and,
    /// when busy again, honestly reported again) apart from a healthy
    /// to-lane session (nothing ever moved — must stay unreported). Closing
    /// the dialog instead would leave the instruction with no entry point,
    /// because the unavailable-root badge disappears once the root moved
    /// (review #463 M2 + round-8 MAJOR-2 + F-Major).
    #[serde(default)]
    pub post_busy_session_ids: Vec<String>,
}

/// `from` validation: empty, relative, and filesystem-root paths are
/// rejected. An empty prefix matches every record under folded-key matching
/// (a full rewrite), a root `from` with confirm-existing relocates
/// everything, and a relative `from` diverges the storage lanes (the
/// projects lane absolutizes it through ancestor resolution while the codex
/// lane folds it raw) — none of these is a rebind (review #463 minor). Not
/// reachable from the UI (the frontend always passes a stored project root),
/// so the copy stays backend prose.
fn validate_rebind_from(from: &Path) -> Result<(), String> {
    if from.as_os_str().is_empty() || !from.is_absolute() || from.parent().is_none() {
        return Err(format!(
            "rebind_workspace_root: from must be an absolute, non-root directory, got {}",
            from.display()
        ));
    }
    Ok(())
}

/// `to` = filesystem root (Unix `/`, Windows drive root — both have no
/// parent) is rejected: translating every binding onto the filesystem root
/// is a mass relocation, not a rebind (review #463 minor). Existence and
/// directory-ness are checked separately by the destination validation at
/// the command head. Carries a stable marker because the folder picker can
/// land here, and the message must not be Chinese-only for en/ja users
/// (review #463 round-8 M4).
fn validate_rebind_to(to: &Path) -> Result<(), String> {
    if to.parent().is_none() {
        return Err("REBIND_TO_ROOT: the destination cannot be a filesystem root".to_string());
    }
    Ok(())
}

/// `to` must not sit inside `from` (equality is handled by the caller
/// first): rebind translates by prefix, and a target inside the old
/// directory deepens on every rerun (/a/x → /a/x/new/x → …), breaking
/// idempotency (review #451 finding 6). Compared on folded keys so case /
/// separator differences cannot evade it, through the shared component
/// predicate (review #463 round-8 elegance). Reachable from the picker
/// (choosing a subfolder of the old folder), hence the typed marker (M4).
fn reject_nested_rebind_target(from: &Path, to_display: &Path) -> Result<(), String> {
    let from_key = crate::platform::os::filesystem_path_identity_key(
        &crate::platform::os::platform_compat_path(&from.to_string_lossy()).to_string_lossy(),
    );
    let to_display_str =
        crate::platform::os::filesystem_path_identity_key(&to_display.to_string_lossy());
    if crate::platform::os::path_identity_is_same_or_nested(
        to_display_str.trim_end_matches('/'),
        from_key.trim_end_matches('/'),
    ) {
        return Err(
            "REBIND_TO_NESTED: the destination cannot sit inside the original folder".to_string(),
        );
    }
    // Mirror geometry (review #463 round-17 MAJOR-2): `from` strictly inside
    // `to`. Reachable through the supported strong-confirm flow — the old
    // root is required to exist only up to `require_confirm_existing`, and a
    // root recreated between badge and pick (or a Windows traverse-ACL shape
    // where `is_dir(from)` fails while `from/B` resolves) admits it. Fatal
    // there: the metadata's `rebind_target_path` has a to-arm but the plain
    // and codex lane scans do not, so a binding at `from/sub` deepens one
    // level per rerun (`from/B/sub` → `from/B/B/sub`) and no rerun converges
    // — while run 1 is even false-failed by the plain fence rescan in this
    // geometry. Equality is already handled above (same-or-nested includes
    // it), so this arm fires only for the strict mirror. Same typed marker:
    // the trilingual copy stays direction-neutral.
    if crate::platform::os::path_identity_is_same_or_nested(
        from_key.trim_end_matches('/'),
        to_display_str.trim_end_matches('/'),
    ) {
        return Err(
            "REBIND_TO_NESTED: the original folder cannot sit inside the destination".to_string(),
        );
    }
    Ok(())
}

/// Old directory still on disk = not a broken-link scenario, so an explicit
/// strong confirmation is required. The error carries a stable marker
/// prefix; the frontend escalates to a strong warning by prefix and never
/// matches human copy (finding 11).
fn require_confirm_existing(from: &Path, confirm_existing: Option<bool>) -> Result<(), String> {
    if from.is_dir() && !confirm_existing.unwrap_or(false) {
        // Marker hygiene (round-8 should-fix 2): the tail after the marker is
        // diagnostics prose and crosses logs / the web bridge — keep it
        // English, like the other six markers.
        return Err(
            "REBIND_OLD_ROOT_EXISTS: original folder still exists; confirm in the dialog to proceed"
                .to_string(),
        );
    }
    Ok(())
}

/// Directory rebind (broken-link repair): after a project folder is
/// physically moved/deleted, every binding under the `from` prefix — project
/// roots, session workspaces (codex index / code-session sidecar / plain-chat
/// workspace-binding sidecar / SavedSession metadata), derived assignments —
/// is translated onto `to`. Unlike "move assignment" this is a physical-layer
/// write, so it carries fences:
/// - `to` must exist and be a directory (validated by
///   validate_codex_project_workspace) and must not be the filesystem root;
/// - `from` must be an absolute, non-root path;
/// - while the old directory `from` still exists, `confirm_existing = true`
///   is required (the frontend has strong-confirmed);
/// - if any affected session has an active turn (ACP prompt, native Engine
///   turn, or scheduled round) the whole rebind is rejected;
/// - project roots must not end up nesting inside one project, or the whole
///   rebind fails and rolls back (§9.9: landing on another project's
///   territory is legal, so cross-project overlap no longer aborts).
/// Historical paths in transcripts are not rewritten; the workspace baseline
/// is recaptured per session (failures are only logged). Precision (review
/// #463 round-21 SF-8): "derivable again" means a LATER run whose geometry
/// reaches the session recaptures it — a session whose baseline capture
/// fails after set_workspace succeeded, and that no rerun re-admits, keeps
/// the stale baseline until then (load_baseline self-invalidates, so
/// nothing resurrects; the residual is on record).
///
/// Write order: session bindings (codex lane, then the plain-chat binding
/// sidecars) → SavedSession metadata (+ baseline) → project roots LAST
/// (review #463 round-8 M3). The old order committed the roots first, so a
/// crash before the session lanes left roots already moved (the unavailable
/// badge — the only rebind entry — gone) with bindings still under `from`, a
/// state no retry could reach. With the roots last, an interrupted run still
/// shows the old root as unavailable and the badge reruns the remaining
/// lanes; the root rewrite itself is pre-flighted by
/// `ProjectStore::plan_rebind_roots` so an overlap conflict aborts before any
/// session binding is touched.
///
/// Storage-form invariant (review #463 m1/B1): `from` is normalized once at
/// this entry via `rebind_source_display` — project roots are stored in
/// `root_display` (canonical) form and session bindings were canonicalized
/// at bind time, while the storage lanes match in different domains (the
/// projects store resolves symlinked ancestors, the codex/session lanes fold
/// lexically). Normalizing at the entry pins every lane to one resolved form,
/// so an alias caller (macOS `/var/x` vs the stored `/private/var/x`) cannot
/// half-migrate. `rebind_workspace_root` is a public command; this
/// normalization is part of its input contract.
///
/// Known residual (review #463 round-8 minor): the codex restore/backfill
/// lane copies `workspace_path` verbatim, so a record written before the
/// canonicalization convention keeps its raw spelling and a later alias-form
/// rebind will not match it. Only records bound by the current binary are
/// covered by the invariant above.
#[tauri::command]
pub async fn rebind_workspace_root(
    from: PathBuf,
    to: PathBuf,
    confirm_existing: Option<bool>,
    // Post-busy ids from the dialog's previous run, fed back on its retry
    // (review #463 F-Major). They never widen the candidate set: only ids
    // that independently land in this run's to-lane retry population are
    // honored, so a stale or forged list cannot make an unrelated session an
    // eviction candidate or a report entry.
    previous_post_busy_session_ids: Option<Vec<String>>,
    app: AppHandle,
    store: State<'_, ProjectStore>,
    sessions: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
    engines: State<'_, crate::features::assistant::engine_pool::EnginePool>,
) -> Result<RebindWorkspaceReport, String> {
    // Concurrency fence (Minor 10): a rebind writes across three stores, so
    // concurrent calls are serialized. The token is held until the command
    // returns; Drop clears it.
    let _rebind_gate = store.begin_rebind()?;
    validate_rebind_from(&from)?;
    validate_rebind_to(&to)?;
    let to_display =
        crate::features::codex_acp::validate_codex_project_workspace(&to).map_err(|_e| {
            // Marker hygiene (review #463 round-19 SF-1): the wrapped validator's
            // bail messages are Chinese; the marker tail crosses logs and the
            // remote bridge, where the project rule requires English. The dialog
            // renders typed copy, so the static prose is all the user ever sees.
            // Round-24 minor 2: unlike every sibling arm, the cause used to be
            // discarded entirely — log the root cause (path-free per the
            // CodeQL rule) before replacing the chain with the marker.
            // Round-30 minor 7: the not-a-directory leg of the validation
            // error embeds the absolute path, so the root cause stays OUT of
            // the log entirely (the round-24 comment claimed path-free; the
            // typed marker below is all the user-facing story there is).
            eprintln!("[projects] rebind destination validation failed (path-free by rule)");
            "REBIND_TO_UNUSABLE: the destination folder cannot be used".to_string()
        })?;
    // Normalize `from` once for all three storage lanes (review #463 B1, see
    // the docblock). Resolved through the deepest existing ancestor, so a
    // vanished directory behind a symlinked ancestor (macOS /var) still
    // resolves into the stored key domain.
    let from = crate::features::projects::rebind_source_display(&from);
    // Alias-equal display forms are the same no-op (review #463 round-20
    // minor 7): the raw compare let a case-only alias destination reach the
    // folded nesting rejection and die on a misleading "inside the original
    // folder" copy for the same directory.
    if crate::platform::os::filesystem_path_identity_key(&from.to_string_lossy())
        .trim_end_matches('/')
        == crate::platform::os::filesystem_path_identity_key(&to_display.to_string_lossy())
            .trim_end_matches('/')
    {
        return Ok(RebindWorkspaceReport::default());
    }
    reject_nested_rebind_target(&from, &to_display)?;
    require_confirm_existing(&from, confirm_existing)?;
    // Root pre-flight (review #463 round-8 M3): the roots are committed last,
    // so a rewrite that cannot succeed — an intra-set nesting conflict, the
    // one failure mode §9.9 leaves (cross-project overlap is legal) — must be
    // rejected here, before any session binding has been translated. Hence
    // the typed marker so the copy is localized (round-8 M4).
    store
        .plan_rebind_roots(&from, &to_display)
        .map_err(|error| match error {
            // Same partition as the commit path (review #463 round-19 SF-6):
            // only the overlap family wears the conflict copy — the typed arm
            // owns the classification (the store classifies by the
            // single-sourced REBIND_ROOTS_CONFLICT_PREFIXES), so a wording
            // change fails the store-side pin instead of silently degrading
            // this conflict copy. Anything else falls through as a raw
            // diagnostic (shown verbatim by the dialog).
            RebindRootsError::Overlap(context) => format!("REBIND_ROOTS_CONFLICT: {context:#}"),
            // The pre-flight validates only and never persists, so `Persist`
            // is unreachable here today — the arm keeps the match exhaustive
            // (the commit path owns the REBIND_ROOTS_PERSIST marker).
            RebindRootsError::Persist(context) | RebindRootsError::Other(context) => {
                format!("rebind_workspace_root: {context:#}")
            }
        })?;

    // Affected-set snapshot (shared by the active-turn fence and the
    // metadata replay), taken BEFORE any rewrite (review #463 M1): the
    // return of rebind_workspace_prefix is only the set this run rewrote — a
    // session translated by a previous run whose set_workspace failed no
    // longer matches `from` and could never be retried without the snapshot.
    // sessions_under_workspace includes off-index orphan sidecars (M6);
    // retry candidates "already under to but metadata not synced" are folded
    // in too, so a failed rerun converges.
    let mut affected = acp_pool.agents().sessions_under_workspace(&from);
    // Plain-chat working-directory bindings (review #463 round-8 B1): a chat
    // created with a `workspace_path` carries only
    // `sessions/<id>/workspace-binding.json` (plus the in-memory cache) — no
    // codex index record and no code-session sidecar — and the execution-root
    // resolver reads its cwd from exactly that binding. Without this lane the
    // next turn would keep using the vanished folder and recreate it.
    // Round-21 SF-1: the snapshot gates the run on a READABLE sessions root —
    // a transient EACCES during a cold-cache, post-restart run would
    // otherwise translate nothing while the run reported success, and the
    // roots-last order would then remove the only re-entry. Aborting here is
    // clean: nothing has moved yet, and the retry redoes the run.
    let plain_bindings_under_from = sessions
        .try_workspace_bindings_under(&from)
        .map_err(|error| {
            format!(
                "rebind_workspace_root: the sessions directory is unreadable ({}); nothing was moved — retry once it is accessible",
                error.kind()
            )
        })?;
    for (session_id, path) in &plain_bindings_under_from {
        if !affected.iter().any(|(sid, _)| sid == session_id) {
            affected.push((session_id.clone(), path.clone()));
        }
    }
    // Post-busy sessions of a previous run land here on retry (review #463
    // M2): their metadata was already synced in run 1, so they are absent
    // from `affected` — without feeding them back as explicit eviction
    // candidates, the documented "retry once when idle" remedy would be a
    // no-op (they would never re-enter rebound_session_ids and never be
    // evicted). A known, accepted coarseness: healthy sessions created
    // directly under `to` also land here, and reclaiming their idle runtime is
    // a harmless lazy respawn (rebuilt on the next send). It is NOT the same
    // work the idle reaper does: the reaper never touches the session the user
    // has open, so this tail is the only thing that reclaims a stranded
    // runtime within a session's own lifetime.
    //
    // The two populations must stay apart in the REPORT (round-8 minor 5 +
    // F-Major): a healthy to-lane session is never reported post-busy —
    // nothing was translated for it, so "retry when idle" would be a
    // guaranteed no-op — while a carryover post-busy session of a previous
    // run (its bindings moved then, its old-cwd runtime is still resident)
    // MUST be reported again when the eviction refuses, or the dialog would
    // close claiming full success while the next turn resurrects the
    // vanished folder. The dialog feeds its previous report's post-busy ids
    // back as `previous_post_busy_session_ids`; only ids that independently
    // land in this run's to-lane retry population are honored as carryover
    // (see carryover_post_busy_candidates), so the fed-back list cannot
    // widen the eviction or report sets.
    let mut retry_evict_candidates: Vec<String> = Vec::new();
    // Captured for the stranded-index repair below (review #463 round-10
    // Major 1): the codex to-lane hits carry the sidecar-authoritative path
    // each session surfaced at, which the repair compares against the index.
    let codex_to_lane_hits = acp_pool.agents().sessions_under_workspace(&to_display);
    // Code-lane retry candidates are tracked separately, with their
    // already-translated paths, so the baseline recapture covers them too
    // (round-9 review minor 2): gating the recapture on "rewritten this run"
    // (the codex rebound set) alone left a to-lane retry candidate —
    // translated by an earlier run whose baseline recapture failed or never
    // ran — with a stale baseline forever (degraded workspace-change
    // classification). Candidates whose metadata still needs sync reach the
    // metadata loop and are recaptured there; already-synced ones never
    // enter the loop, so they are recaptured right after it — gated on
    // baseline staleness, so a healthy to-lane session with a fresh baseline
    // is skipped (round-11 review M1). Known residual (round-10 review m1):
    // an ORPHAN candidate — its durable session JSON already gone — is
    // recaptured by neither pass (the metadata loop's orphan arm continues
    // before the in-loop recapture, and the post-loop pass skips every
    // metadata_targets member). That is accepted, not an oversight: with no
    // durable session left, its baseline classifies nothing, so recapturing
    // it would only write a dangling sidecar.
    let code_lane_retry_ids: Vec<(String, PathBuf)> = codex_to_lane_hits.clone();
    for (session_id, path) in &codex_to_lane_hits {
        admit_rebind_retry_candidate(
            session_id.clone(),
            path.clone(),
            &sessions,
            &mut affected,
            &mut retry_evict_candidates,
        );
    }
    // Round-22 minor 7: the checked form — this scan runs milliseconds
    // after the snapshot's, which already proved the root readable, but a
    // transient failure here would silently miss a metadata-behind admittee
    // that no badge or prefix scan can ever reach after the roots commit.
    let to_lane_admittees = sessions
        .try_workspace_bindings_under(&to_display)
        .map_err(|error| {
            format!(
                "rebind_workspace_root: the sessions directory became unreadable ({}); nothing was moved — retry",
                error.kind()
            )
        })?;
    for (session_id, path) in to_lane_admittees {
        admit_rebind_retry_candidate(
            session_id,
            path,
            &sessions,
            &mut affected,
            &mut retry_evict_candidates,
        );
    }
    let carryover_post_busy = carryover_post_busy_candidates(
        &retry_evict_candidates,
        &previous_post_busy_session_ids.unwrap_or_default(),
    );

    // Active-turn fence: if any affected session is running a prompt/turn/
    // scheduled round, reject and let the user retry when idle. Scheduled
    // rounds are only recorded in scheduled_running_sessions; not counting
    // them would miss an in-flight round in the spawn→submit window (same
    // semantics as the rewind gate, M5).
    // Known trade-off (review #463 Minor 9, on record): the busy check reads
    // the runtime's busy/configuring flags; a flag stuck set (process died
    // without resetting) keeps rejecting until restart. On the ACP side
    // is_turn_active folds in configuring, so the config-sync window is also
    // covered by the rejection. There is deliberately no stale escape hatch,
    // to avoid reclaiming a session with an in-flight turn by mistake.
    // The ACP side is decided in ONE bounded acquisition of the pool's
    // sessions lock (restored, review #463 round-11 B2/T13): `get_or_spawn`
    // holds that lock across a whole cold spawn, so a per-session unbounded
    // wait would stall this command — and the process-wide rebind gate it
    // holds — for as long as some unrelated session takes to start,
    // multiplied by the affected count. `None` = the state could not be read
    // inside the bound: reject with a dedicated marker.
    let fenced_ids: Vec<String> = affected.iter().map(|(id, _)| id.clone()).collect();
    let acp_busy_state = acp_pool.rebind_blocking_sessions(&fenced_ids).await;
    let acp_busy_unknown = acp_busy_state.is_none();
    let acp_busy = acp_busy_state.unwrap_or_default();
    let mut busy_ids = Vec::new();
    for (session_id, _) in &affected {
        // Round-21 M2: a manual compaction in flight counts as busy for the
        // entry fence too — compaction holds no turn reservation, so the
        // turn/scheduled probes are blind to it, and the reclaim tail would
        // abort the compaction's forwarder (killing its transcript persist
        // and terminal event) while the rebind reports clean success. Align's
        // busy fence already counts this window (round-18 M2).
        if acp_busy.iter().any(|id| id == session_id)
            || engines.is_turn_active(session_id)
            || engines.is_scheduled_turn_running(session_id)
            || engines.is_compaction_in_flight(session_id)
        {
            busy_ids.push(session_id.clone());
        }
    }
    if acp_busy_unknown {
        // Round-19 R1 (the round-18 minor-3 behavior, now actually in the
        // tree): when the ACP half could not be read (an unrelated cold
        // spawn holds the pool lock), the engine-half `busy_ids` are still
        // known — a known-busy session must ride the id-bearing
        // REBIND_SESSIONS_BUSY marker rather than be discarded for the
        // vaguer starting-up copy. Only a fully empty known set falls back
        // to REBIND_RUNTIME_STARTING: the dedicated marker rather than an
        // id-less REBIND_SESSIONS_BUSY, because the frontend renders the
        // busy copy only when it has ids to list, so an empty list would
        // make this rejection completely silent — and the marker is honest
        // about what is unknown.
        if !busy_ids.is_empty() {
            return Err(format!("REBIND_SESSIONS_BUSY: {}", busy_ids.join(", ")));
        }
        return Err(
            "REBIND_RUNTIME_STARTING: an ACP runtime is starting up; retry in a moment".to_string(),
        );
    }
    if !busy_ids.is_empty() {
        // Typed marker (Minor 7): a busy rejection is the fence's normal
        // high-frequency path; the frontend maps it to i18n copy by stable
        // prefix, and only session ids follow the marker (same convention as
        // REBIND_OLD_ROOT_EXISTS).
        return Err(format!("REBIND_SESSIONS_BUSY: {}", busy_ids.join(", ")));
    }

    // Order: plain-lane plan + legacy-table sync → session bindings (index +
    // code-session sidecars) → plain-chat binding sidecars → metadata →
    // baseline → project roots LAST. Every step is idempotent; a failed retry
    // only completes the unfinished parts. The legacy-table sync goes FIRST
    // (review #463 round-13 M1): its abort copy says "nothing was moved", so
    // it must run before the codex lane persists anything — and publishing
    // the plan's translations first is also the phase order that makes every
    // later crash window heal forward (see workspace_bindings.rs). A codex
    // lane failure after a successful sync leaves table@to over sidecars@from
    // — the same state the between-phases crash window leaves — so the next
    // boot heals the plain lane forward and the retry converges the rest.
    // The metadata loop is driven by the snapshot UNION the plain lane's
    // rebound set (round-7 should-fix): entries the pre-rewrite snapshot
    // never contained but this run's plain batch just moved must get the
    // metadata.workspace replay and a report entry too, not silently wait for
    // a rerun to converge them. `rebind_target_path` returns the rebound path
    // as-is (to-prefix arm), so the same per-candidate logic serves both;
    // metadata_rebind_targets dedupes the union by session id against the
    // full snapshot (see its doc for why the codex rebound set would be the
    // wrong key).
    let plain_plan = sessions
        .plan_rebind_workspace_bindings(&from, &to_display)
        .map_err(|e| {
            // Typed markers (REBIND_LEGACY_TABLE_UNWRITABLE /
            // REBIND_LEGACY_TABLE_CORRUPT) must reach the frontend with the
            // marker as the message prefix, so the stable-prefix mapping in
            // rebindErrors.js can classify them; only untyped infrastructure
            // failures get the function prefix.
            let msg = e.to_string();
            if msg.starts_with("REBIND_") {
                msg
            } else {
                format!("rebind_workspace_root: {msg}")
            }
        })?;
    // Round-51 review: `rebind_workspace_prefix` holds the cross-process
    // section lock across the whole translation + sidecar passes — join it
    // on a blocking worker instead of parking this runtime worker (the
    // store handle is a cheap Arc-field clone, same as the round-50 codex
    // rollback conversion).
    let agents = acp_pool.agents().clone();
    let from_for_agents = from.clone();
    let to_for_agents = to_display.clone();
    let prefix_outcome = super::settings::join_blocking("rebind_workspace_root", move || {
        // Single identity boundary (review zhuowp 5780927743 P2): the codex
        // binding publish and the per-session identity advance + approval
        // memory clear share ONE approval-store critical section — the same
        // lock, in the same order, as the spawn-side identity capture
        // (pending_approvals::capture_workspace_identity). A capture racing
        // this fence can only observe the complete pre-commit state (old
        // roots + old generation + old cache) or the complete post-commit
        // state (new roots + new generation + grants cleared); the
        // "new roots published, approval memory not yet invalidated" window
        // of the previous two-step commit is unobservable, so a fresh spawn
        // in that interval can no longer slip through with a stale cached
        // grant. Lock-order audit (this round, precise): codex_acp and the
        // bridge hold no approval-store acquisitions under their locks; the
        // sessions side is ONE-directional — `SessionStore::delete` holds
        // `scheduled_mutation` across its purge hook, which acquires the
        // approval-store lock (lib.rs `pending_approvals::clear_session`).
        // The safety property is therefore "no path acquires
        // `scheduled_mutation` (or any sessions lock) while INSIDE a
        // publish/resolve closure" — verified for all three closures here
        // and in the capture (they take only `session_workspaces` /
        // codex-section / fs / read-path locks). Keep that direction
        // one-way: a closure that calls a `scheduled_mutation`-taking
        // SessionStore method would complete an AB-BA against a concurrent
        // session delete.
        // Partial publication (review 5784078802): the lane CAN fail after
        // bindings are durably published (the divergence-repair persist arm
        // rolls back only the re-keyed records, so earlier index-pass moves
        // stay effective). The typed `RebindPrefixError` carries that
        // published population, and the fence derives the moved set from
        // BOTH arms — on the failure arm the advance/clear runs INSIDE this
        // critical section, before the formatted Err returns and the rebind
        // gate unlocks. The String mapping therefore stays OUTSIDE the
        // fence: a blanket `map_err` on the publish closure would strip the
        // typed population back off the failure.
        crate::features::assistant::pending_approvals::commit_rebind_publication(
            || agents.rebind_workspace_prefix(&from_for_agents, &to_for_agents),
            |outcome| match outcome {
                Ok(outcome) => outcome
                    .affected
                    .iter()
                    .map(|(sid, _)| sid.clone())
                    .collect(),
                Err(error) => error
                    .downcast_ref::<crate::features::codex_acp::RebindPrefixError>()
                    .map(|typed| {
                        typed
                            .published_affected
                            .iter()
                            .map(|(sid, _)| sid.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        )
        .map_err(|e| format!("rebind_workspace_root: {e:#}"))
    })
    // Partial-publication arm (review 5784078802; supersedes the round-10
    // premise that every Err arm fires before any binding reaches disk):
    // a failure here has already run the identity advance/clear for the
    // published population inside the fence above, so this early return
    // cannot skip the binding-commit-point invalidation — a session moved
    // and persisted before the failure keeps no old-directory grant.
    .await?;
    // Plain-chat binding sidecars (review #463 round-8 B1): the sidecar pass
    // of the batch planned above — the legacy table already carries the
    // plan's translations, so a fault here heals forward at the next boot. A
    // sidecar whose write failed stays on disk with the old path, is reported
    // below, and the next run's `from` scan still matches it.
    // Approval-memory isolation at the identity-switch commit point (review
    // round P2, round-8 R8-2, single identity boundary per zhuowp
    // 5780927743): the binding publish is the moment a session's runtime
    // directory actually changes, so the plain lane fences the publish
    // together with the per-session identity advance + grant/denial clear in
    // one approval-store critical section — not at the metadata sync, where
    // every failure arm and the pre-sync-unknown branch would otherwise
    // leave stale pre-rebind decisions answering post-rebind requests. The
    // plain sidecar moves (plain_rebind.rebound) are this lane's
    // moved-this-run population; the codex population is fenced inside the
    // join_blocking closure above.
    // Round-13 review: the plain lane joins the codex lane's blocking-worker
    // discipline — the publish is per-session fsync'd file I/O under the
    // global approval-store mutex, and inlining it parked a runtime worker
    // AND froze the whole approval surface for the duration. The fence and
    // its critical section are unchanged; only the worker moves.
    let plain_store = sessions.inner().clone();
    let plain_rebind = super::settings::join_blocking("rebind_workspace_root_plain", move || {
        Ok::<_, String>(
            crate::features::assistant::pending_approvals::commit_rebind_publication(
                || plain_store.apply_rebind_workspace_bindings(plain_plan),
                |outcome| outcome.rebound.iter().map(|(sid, _)| sid.clone()).collect(),
            ),
        )
    })
    .await?;
    let binding_final_stale: Vec<String> = plain_rebind.failed_session_ids.clone();
    // Round-20 minor 2: plain chats whose sidecar move FAILED must not
    // capture a codex-lane baseline when their metadata sync succeeds —
    // the plain lane never reads one, and the stray file plus the wasted
    // walk contradict the gate's own comment below.
    let plain_lane_failed = binding_final_stale.clone();
    // Finally-stale sidecar list (Major 2): an orphan rewrite failure, or an
    // indexed session whose rewrite + retry passes both failed — no
    // self-healing path remains in this run (backfill only fills missing
    // sidecars, and boot restore skips sidecars while the index is intact).
    // Not reporting them would let a restore with a damaged index resurrect
    // old directories and silently undo the rebind. Stale sidecars still sit
    // under the from prefix; once counted as failed, a user rerun converges
    // them via the on-disk prefix scan. Both storage lanes contribute: the
    // codex lane's outcome plus the plain-chat bindings that failed above.
    let mut final_stale = prefix_outcome.sidecar_final_stale.clone();
    for session_id in binding_final_stale {
        if !final_stale.contains(&session_id) {
            final_stale.push(session_id);
        }
    }
    // Plain-chat lane post-pass fence (review #463 F1 — the asymmetric half
    // of round-8 minor 8): the codex lane re-scans index records still under
    // `from` after its rewrite, but nothing re-scanned the plain-chat binding
    // sidecars. A chat created+bound under `from` DURING this run
    // (create_session is not serialized by the rebind gate) was absent from
    // the pre-rewrite snapshot, so the loop above never rewrote it and the
    // run would report full success while its binding still points at the
    // vanished folder — its next turn would recreate it. Folding the re-scan
    // hits into final_stale routes them through the shared fence below:
    // reported as failed (hence also eviction candidates), and a rerun
    // converges them via the same on-disk scan.
    plain_lane_fence_rescan(&sessions, &from, &mut final_stale);
    // Codex twin of the plain-lane rescan (review #463 round-15 disclosure
    // gap): the lane's post-pass fence is a point-in-time read, so a codex
    // session created+bound under `from` between that fence and this rescan
    // was in no guard at all — the run would report success while a full
    // binding still sits under `from` (no badge once `from` vanishes, no
    // repair entry). The scan is owner-gated (round-15 SF-B), so deleted
    // sessions cannot surface as failures here either. The residual window
    // after this rescan matches the plain lane's disclosed one. Both the
    // plain lane's mid-run rescan and this twin fold through the shared
    // `fold_lane_rescan_hits` (new hits only, deduped).
    fold_lane_rescan_hits(
        acp_pool.agents().sessions_under_workspace(&from),
        &mut final_stale,
    );
    // Stranded-index repair (review #463 round-10 Major 1): a divergence
    // repair whose persist failed leaves index@intermediate-target while the
    // sidecar sits on the run's real target, and that record matches NEITHER
    // prefix scan of any rerun — the lane above returns an empty success and
    // the index keeps resurrecting the vanished folder across restarts. The
    // to-lane admission is what still reaches it: the sidecar surfaces the
    // session under `to`, the metadata mismatch admits it into `affected`,
    // and the index disagrees with both. Re-key it onto the sidecar's target
    // here, BEFORE the metadata loop — a persist failure then returns with
    // the metadata still stale, so the dialog's own retry re-admits (and
    // re-repairs) the session instead of reporting a hollow success. The
    // detection is not scoped to `affected` (round-11 B3): a strand whose
    // metadata already synced never enters `affected`, and a rerun would
    // otherwise report full success forever while the index stays at the
    // vanished intermediate target.
    let lane_moved_ids: Vec<String> = prefix_outcome
        .affected
        .iter()
        .map(|(session_id, _)| session_id.clone())
        .collect();
    let stranded: Vec<(String, PathBuf)> = detect_stranded_index_records(
        &codex_to_lane_hits,
        &lane_moved_ids,
        &prefix_outcome.sidecar_final_stale,
        |session_id| acp_pool.agents().code_project_workspace(session_id),
        |session_id| acp_pool.agents().code_sidecar_workspace(session_id),
    )
    .into_iter()
    // Belt-and-braces complement to the detector's stale-sidecar exclusion
    // (review #463 round-17 MAJOR-1): refuse any repair whose AUTHORITY
    // still sits under the run's `from`. A sidecar this run never moved is
    // the stale side by definition, and re-keying the index onto it would
    // point the resurrection-class lanes at the vanished root. Never a
    // legitimate target: with both nesting rejections in place `to` is
    // disjoint from `from`, so a translated sidecar at `to` can never fall
    // under this predicate. Such sessions are already in
    // `sidecar_final_stale` and reported failed.
    .filter(|(_, target)| !repair_target_is_backward(target, &from))
    .collect();
    let mut repaired_targets_folded: Vec<(String, PathBuf)> = Vec::new();
    if !stranded.is_empty() {
        // Round-51 review: same cross-process section-lock rationale as the
        // prefix rebind above — join on a blocking worker.
        let agents = acp_pool.agents().clone();
        let stranded_for_repair = stranded.clone();
        let repaired_ids = super::settings::join_blocking("rebind_workspace_root", move || {
            // Authority-retirement boundary at the recovery repair (review
            // 5798123981): the stranded re-key is an effective workspace
            // publication — the runtime resolver reads the index, so the
            // re-key moves the session's effective execution directory onto
            // the sidecar's target. Every effective publication retires the
            // previous workspace's approval authority, so the repair rides
            // the same publication fence (identity advance + preserve-
            // generation clear in one approval-store critical section) as the
            // codex and plain binding lanes above. Unlike the prefix lane's
            // typed failure, a persist failure here rolls back every re-key
            // (commit_index_rekeys restores all mutated records), so the
            // failure arm publishes nothing and contributes an empty set —
            // no typed population rides this error.
            crate::features::assistant::pending_approvals::commit_rebind_publication(
                || agents.repair_stranded_index_records(&stranded_for_repair),
                |outcome| match outcome {
                    Ok(repaired) => repaired.clone(),
                    Err(_) => Vec::new(),
                },
            )
            .map_err(|e| format!("rebind_workspace_root: {e:#}"))
        })
        .await?;
        // SF-C (review #463 round-15): the repair re-keys the index onto the
        // sidecar's target, but the metadata loop computes its set_workspace
        // targets from the scan-time snapshot — and the repaired session was
        // admitted as a pure eviction candidate (metadata == surfaced path),
        // so without this fold its metadata would stay divergent forever and
        // the dialog's retry could never converge it (the repaired record
        // matches neither prefix scan). Move the repaired ids into the
        // metadata sync set with the sidecar's target verbatim — it predates
        // this run's from→to geometry, so rebind_target_path cannot map it.
        // Trade-off (round-24 minor 3): the repaired ids join `affected`
        // AFTER the entry fence has already admitted the run's population —
        // a fence-hit landing exactly on a repaired id relies on the
        // serialized writes + the honest failure tail rather than a fence
        // re-check; recorded rather than re-fenced late-cycle.
        repaired_targets_folded = repaired_ids
            .into_iter()
            .filter_map(|repaired_id| {
                stranded
                    .iter()
                    .find(|(sid, _)| *sid == repaired_id)
                    .map(|(_, target)| (repaired_id, target.clone()))
            })
            .collect();
        fold_repaired_index_targets(
            &mut affected,
            &mut retry_evict_candidates,
            &repaired_targets_folded,
        );
    }
    // Code-lane baseline set: the codex lane's rebound set UNION the
    // code-lane retry candidates tracked above (round-9 review minor 2) — a
    // to-lane retry candidate an earlier run translated still owns a stale
    // baseline until it is recaptured. Only code sessions consume workspace
    // baselines (plain bound sessions get no code-lane sidecar), and the
    // recapture drain itself is staleness-gated (`baseline_is_current`
    // so a healthy to-lane session with a fresh baseline is skipped
    // (round-11 review M1).
    let code_rebound_ids: std::collections::HashSet<String> = prefix_outcome
        .affected
        .iter()
        .map(|(session_id, _)| session_id.clone())
        .chain(code_lane_retry_ids.iter().map(|(id, _)| id.clone()))
        .collect();
    let mut rebound_session_ids = Vec::new();
    let mut failed_session_ids = Vec::new();
    // Baseline recaptures deferred out of the loop (review #463 round-18
    // MAJOR-3): each recapture is a `spawn_blocking` walk of up to
    // WALK_LIMIT entries (or a SHA-256 pass over a git tree), and awaiting
    // one per session serially inside the loop held the dialog busy for tens
    // of seconds to minutes on large destinations with no progress. They are
    // best-effort and order-independent — the walk reads only the destination
    // directory the user moved the workspace to — so the loop collects them
    // and the bounded pool below drains them.
    let mut deferred_baselines: Vec<(String, PathBuf)> = Vec::new();
    // Per-session event geometry for strand-repaired sessions (review #463
    // round-20 R4): their target predates this run's from→to pair, so the
    // events must carry the id's ACTUAL (per-session from, new_path) —
    // otherwise the FE chain has no segment matching a repaired session's
    // buffered vintage and a live stale buffer durably reverts the rebase.
    let mut per_id_event_geometry: Vec<(String, PathBuf, PathBuf)> = Vec::new();
    let metadata_targets =
        metadata_rebind_targets(&affected, &prefix_outcome.affected, &plain_rebind.rebound);
    for (session_id, bound_path) in metadata_targets.iter() {
        // A session whose index the stranded repair just re-keyed carries the
        // sidecar's target verbatim (SF-C): that path predates this run's
        // from→to geometry, so the from/to translation cannot map it.
        let repaired_target = repaired_index_target(&repaired_targets_folded, session_id);
        // Round-18 MAJOR-2: an out-of-geometry target needs the session's
        // PRE-sync metadata workspace as the per-session rebase `from` — its
        // artifacts/acp-state/baseline already sit on an EARLIER run's target
        // (that is the strand shape), which the run-global from→to map cannot
        // see. Loaded once here, before set_workspace overwrites it.
        let mut per_session_from: Option<PathBuf> = None;
        let new_path = match repaired_target
            .clone()
            .or_else(|| SessionAgentStore::rebind_target_path(bound_path, &from, &to_display))
        {
            Some(path) => {
                // Round-26 MAJOR-1: the repair arm is not the only
                // metadata-behind-binding shape. A prior run can move the
                // binding lanes durably and still fail the metadata pass —
                // artifacts, acp-state and metadata all stranded on THAT
                // run's target. When a later run admits the session, the
                // binding maps through the current geometry, but the
                // stranded earlier-era artifact and acp-state paths match
                // neither prefix: translating with the run-global map
                // persists nothing, `set_workspace` moves the metadata to
                // the new target, and the run claims Rebound over dead
                // deliverable paths (the round-14 B2 resurrection class,
                // reintroduced through the multi-run path). Load the
                // pre-sync metadata for EVERY admitted session and key the
                // per-session `from` on the actual condition — metadata
                // identity ≠ the binding the scan admitted — instead of on
                // the repair arm alone.
                match sessions.load(session_id) {
                    Ok(session) => {
                        let pre_sync = session.metadata.workspace.clone();
                        if metadata_behind_binding(&pre_sync, bound_path)
                            || repaired_target.is_some()
                        {
                            per_session_from = Some(pre_sync);
                        }
                    }
                    // Round-24 minor-1 class: no silent swallow (the error
                    // chain embeds the session path — root cause only). A
                    // failed pre-sync load leaves `per_session_from` None:
                    // the global map still translates in-geometry lanes and
                    // `set_workspace` below fails honestly on the same
                    // unreadable record.
                    Err(error) => {
                        eprintln!(
                            "[projects] rebind pre-sync metadata load failed: {}",
                            error.root_cause()
                        );
                    }
                }
                Some(path)
            }
            None => {
                // No geometry maps the binding: the index and sidecar agree on
                // a path from an earlier run (a prior repair's target). The
                // binding is authoritative — sync the metadata onto it rather
                // than dropping the session from the run, but only when the
                // metadata is actually behind (otherwise this is the
                // healthy-eviction-candidate shape and `continue` is right).
                // Reachability (round-26 minor 1): every feed into
                // `metadata_rebind_targets` is provably under this run's
                // from/to/repaired geometry, so this arm is structurally
                // unreachable at this head — it stays as the late-arm
                // backstop, with its known limits on record: a repaired
                // session whose ARTIFACT rebase failed is invisible to a
                // same-geometry rerun (index == sidecar at the repair target
                // matches neither prefix scan), the shape this arm's
                // failed_session_ids push was believed to cover; and the
                // round-18 MAJOR-2 "additionally" wording described a
                // convergence this arm cannot engage. Recorded, not
                // re-fenced late-cycle.
                match sessions.load(session_id) {
                    Ok(session) => {
                        let identity = |value: &str| {
                            crate::platform::os::filesystem_path_identity_key(value)
                                .trim_end_matches('/')
                                .to_string()
                        };
                        if identity(&session.metadata.workspace.to_string_lossy())
                            != identity(&bound_path.to_string_lossy())
                        {
                            per_session_from = Some(session.metadata.workspace.clone());
                            Some(bound_path.clone())
                        } else {
                            None
                        }
                    }
                    // Round-20 minor 1: an ADMITTED session whose metadata
                    // cannot be read is reported failed like any other —
                    // silently dropping it let the run claim full success
                    // over a session this run explicitly admitted.
                    Err(_) => {
                        failed_session_ids.push(session_id.clone());
                        continue;
                    }
                }
            }
        };
        let Some(new_path) = new_path else {
            continue;
        };
        // An orphan (session JSON already gone) has no metadata to write; a
        // corrupt JSON is NOT an orphan — set_workspace's load parse failure
        // lands in failed and is retryable (review #463 minor: the orphan
        // classification accepts only NotFound, not any load error).
        // Report honesty (review #463 round-10 minor 4; wording narrowed per
        // round-24 minor 8): a session deleted mid-run must never be claimed
        // as rebound — the rebound list and the `workspace_rebound` events
        // must not carry a dead id. A dead id MAY surface transiently in the
        // failed/post-busy lists (safe direction: a false-FAILED self-heals
        // on rerun) where a lane's owner re-check races the delete; this
        // loop routes its own NotFound arms through the same ghost
        // classification instead of blanket-failing. A to-lane orphan this
        // run did nothing for (only a sidecar remains, put there by an
        // earlier run) does not claim a rebound either. Only an orphan whose
        // binding artifacts still exist AND whose binding a lane of THIS run
        // actually moved stays reportable.
        if let Some(outcome) = absent_record_outcome_if_ghost(
            &sessions,
            session_id,
            &final_stale,
            &prefix_outcome,
            &plain_rebind,
        ) {
            record_absent_record_outcome(
                outcome,
                session_id,
                &mut rebound_session_ids,
                &mut failed_session_ids,
            );
            continue;
        }
        // Deliverable-path rebase (review #463 round-10 Major 2):
        // artifacts[].storage_path persists absolute workspace paths, so
        // without this pass every pre-rebind deliverable keeps pointing at
        // the vanished root (un-openable card, dropped from the deliverables
        // index, un-healable by the frontend reconcile — its relative→
        // absolute escape hatch is spent). Deliberately BEFORE set_workspace:
        // both writes hit the same session JSON, so a failure here almost
        // certainly dooms the metadata write too, and counting the session
        // failed while its metadata is still stale is what keeps the rerun
        // convergent — the to-lane scan re-admits it (metadata ≠ binding)
        // and retries both. Running it after would strand a rebase failure
        // forever: a metadata-healthy session is never admitted again.
        // Round-21 R2: resolve and record the per-session event geometry
        // BEFORE the rebase calls — a strand-repaired session that fails the
        // artifact or acp-state step continues past the loop's tail, and its
        // failure event must still carry the geometry its (divergent-vintage)
        // buffer can match, not the run-level pair.
        if let Some(session_from) = &per_session_from {
            per_id_event_geometry.push((
                session_id.clone(),
                session_from.clone(),
                new_path.clone(),
            ));
        }
        if let Err(error) = sessions.rebase_workspace_artifact_paths(session_id, &|path: &Path| {
            per_session_from
                .as_ref()
                .and_then(|session_from| {
                    SessionAgentStore::rebind_target_path(path, session_from, &new_path)
                })
                .or_else(|| SessionAgentStore::rebind_target_path(path, &from, &to_display))
        }) {
            // Same CodeQL root-cause-only rule as set_workspace below.
            eprintln!(
                "[projects] rebind artifact-path rebase failed: {}",
                error.root_cause()
            );
            // Round-24 MAJOR 1 / minor 8: a record this run's own load no
            // longer finds is a mid-run delete, not a failed translate —
            // classify it by the loop-head ghost helper (mostly Skip: the
            // serialized delete purged the binding artifacts with the
            // record) instead of claiming a dead id as failed.
            if let Some(outcome) = absent_record_outcome_if_ghost(
                &sessions,
                session_id,
                &final_stale,
                &prefix_outcome,
                &plain_rebind,
            ) {
                record_absent_record_outcome(
                    outcome,
                    session_id,
                    &mut rebound_session_ids,
                    &mut failed_session_ids,
                );
                continue;
            }
            failed_session_ids.push(session_id.clone());
            continue;
        }
        // Post-write owner re-check (round-24 MAJOR 1, mirroring the plain
        // lane's round-18 minor-7 check): the user-side delete now holds
        // `scheduled_mutation` across the record removal (store delete_locked),
        // so it can no longer interleave inside this loop's load→save pairs —
        // but a delete landing between this save's release and the next
        // write must not sail on into acp-state translation and
        // set_workspace, either of which would re-create the deleted record
        // wholesale and turn the ghost into a live-looking rebound.
        if let Some(outcome) = absent_record_outcome_if_ghost(
            &sessions,
            session_id,
            &final_stale,
            &prefix_outcome,
            &plain_rebind,
        ) {
            record_absent_record_outcome(
                outcome,
                session_id,
                &mut rebound_session_ids,
                &mut failed_session_ids,
            );
            continue;
        }
        // acp-state workspace translation (review #463 round-14 B2): every
        // ACP spawn persists workspace.path into sessions/<id>/acp-state.json,
        // and the boot recovery reads that field BEFORE the workspace
        // baseline — an untranslated state file preempts even a successfully
        // recaptured baseline and resurrects the vanished root if the agent
        // index is later lost. Same ordering rule as the artifact rebase
        // above: it must run before set_workspace, so a failure keeps the
        // metadata stale and the rerun re-admits the session — a converged
        // metadata would strand the stale state file forever.
        if let Err(error) =
            crate::features::codex_acp::translate_acp_state_workspace(session_id, &|path: &Path| {
                per_session_from
                    .as_ref()
                    .and_then(|session_from| {
                        SessionAgentStore::rebind_target_path(path, session_from, &new_path)
                    })
                    .or_else(|| SessionAgentStore::rebind_target_path(path, &from, &to_display))
            })
        {
            // Same CodeQL root-cause-only rule as set_workspace below.
            eprintln!(
                "[projects] rebind acp-state workspace translation failed: {}",
                error.root_cause()
            );
            failed_session_ids.push(session_id.clone());
            continue;
        }
        let mut synced_this_loop = false;
        match sessions.set_workspace(session_id, new_path.clone()) {
            Ok(()) => {
                synced_this_loop = true;
                // Approval memory was already dropped at the binding-move
                // commit point above (round-8 R8-2): the identity switch
                // happened when the binding moved, not when the metadata
                // caught up, and gating the clear here would skip it on
                // every failure arm and on an unreadable pre-sync record.
                // Post-write owner re-check (round-24 MAJOR 1): a delete
                // landing between this save's lock release and the report
                // push would otherwise push a freshly dead id into the
                // rebound list and event it — the exact projects.rs report
                // contract above. The plain lane's round-18 minor-7 check,
                // mirrored. Residual tail (round-24 minor 8): a delete can
                // still land between THIS probe and the push below — the
                // window is shrunk to a single probe, not closed; the
                // contract wording above stays absolute because the same
                // probe re-runs on the rerun that the stale badge would
                // trigger.
                if let Some(outcome) = absent_record_outcome_if_ghost(
                    &sessions,
                    session_id,
                    &final_stale,
                    &prefix_outcome,
                    &plain_rebind,
                ) {
                    record_absent_record_outcome(
                        outcome,
                        session_id,
                        &mut rebound_session_ids,
                        &mut failed_session_ids,
                    );
                    continue;
                }
                // Indexed session whose sidecar failed both passes: the
                // binding moved but the authoritative sidecar still holds the
                // old path, so honestly count it as failed to trigger a user
                // rerun (Major 2).
                if final_stale.iter().any(|sid| sid == session_id) {
                    failed_session_ids.push(session_id.clone());
                } else {
                    rebound_session_ids.push(session_id.clone());
                }
            }
            Err(error) => {
                // CodeQL cleartext-logging (review #463 round 7): the error
                // chain embeds the session id (sessions/<id>.json paths), so
                // only the root cause — which never carries paths or ids —
                // is logged; the id reaches the user through the report's
                // failed list instead.
                eprintln!(
                    "[projects] rebind set_workspace failed: {}",
                    error.root_cause()
                );
                // Round-24 MAJOR 1 / minor 8: a record the load no longer
                // finds is a mid-run delete — ghost-classify it instead of
                // blanket-failing a dead id (see the rebase error arm).
                if let Some(outcome) = absent_record_outcome_if_ghost(
                    &sessions,
                    session_id,
                    &final_stale,
                    &prefix_outcome,
                    &plain_rebind,
                ) {
                    record_absent_record_outcome(
                        outcome,
                        session_id,
                        &mut rebound_session_ids,
                        &mut failed_session_ids,
                    );
                    continue;
                }
                failed_session_ids.push(session_id.clone());
            }
        }
        // Baseline recapture is gated to code sessions (#464 unify): plain
        // bound sessions do not consume workspace baselines, so no code-lane
        // sidecar is created for them. A repair-only session (round-18
        // MAJOR-2) converges onto an out-of-geometry target, so its baseline
        // must be recaptured at the repaired target verbatim too — the old
        // baseline points at the vanished intermediate root. A to-lane
        // admittee whose set_workspace just succeeded also needs it (review
        // #463 round-19 SF-2): its metadata was behind the binding from an
        // earlier interrupted run, nothing ever recaptured the baseline
        // since, and the boot-recovery fallback would keep pointing at the
        // vanished root — but only for code sessions, never for the plain
        // lane's rebound set.
        // Arm 3 is code-gated (review #463 round-21 SF-4), and so is arm 2
        // (round-14 MINOR 1): every arm-2 subject is a codex-lane session
        // (the strand repair runs on the agent store; an SF-2 admittee is
        // behind a CODE binding), while a plain chat whose metadata is
        // behind its binding also sets per_session_from — without the probe
        // it reached the tail arm and captured a
        // codex-workspace-baseline.json the plain lane never reads, the
        // exact stray-file-plus-wasted-walk this gate exists to prevent.
        let is_code_session = acp_pool
            .agents()
            .code_project_workspace(session_id)
            .is_some();
        if code_rebound_ids.contains(session_id.as_str())
            || (per_session_from.is_some() && is_code_session)
            || (synced_this_loop
                && is_code_session
                && !plain_rebind
                    .rebound
                    .iter()
                    .any(|(sid, _)| sid == session_id)
                && !plain_lane_failed.iter().any(|sid| sid == session_id))
        {
            deferred_baselines.push((session_id.clone(), new_path.clone()));
        }
    }

    // Already-synced code-lane retry candidates never entered the loop above
    // (admit_rebind_retry_candidate routed them to retry_evict_candidates),
    // so the in-loop recapture skipped them — yet an earlier run may have
    // moved their bindings while its own baseline recapture failed (round-9
    // review minor 2 residual). Queue them here at their already-translated
    // paths for the same gated drain (round-11 review M1: the walk runs only
    // when the baseline is actually stale). The metadata_targets guard also
    // keeps orphan candidates out (the loop's orphan arm took the early
    // continue before the in-loop recapture) — deliberately: an orphan has
    // no durable session left for a baseline to classify. Corrupt-record
    // (non-NotFound) retry candidates are recaptured by neither pass either;
    // equally defensible, since the loop already reports them failed and a
    // rerun retries them through the same classification (round-10 review
    // m1).
    let metadata_target_ids: std::collections::HashSet<&str> =
        metadata_targets.iter().map(|(id, _)| id.as_str()).collect();
    for (session_id, path) in &code_lane_retry_ids {
        if metadata_target_ids.contains(session_id.as_str()) {
            continue;
        }
        deferred_baselines.push((session_id.clone(), path.clone()));
    }

    // Drain the deferred baseline recaptures with bounded concurrency
    // (review #463 round-18 MAJOR-3): each is a spawn_blocking walk of up to
    // WALK_LIMIT entries (or a SHA-256 pass over a git tree); serially
    // awaiting one per rebound session stalled the dialog for tens of
    // seconds to minutes on large destinations. Best-effort and
    // order-independent — a failure is logged (root cause only, same CodeQL
    // rule) and never blocks the report. A 60s wall deadline (limits-audit
    // EA6a-5) bounds the whole drain because baselines are documented
    // best-effort/self-healing: past the deadline the drain is abandoned,
    // unrecaptured baselines are logged honestly with their count (they are
    // re-detected and recaptured by the next consumer via baseline_is_current),
    // and the rebind continues — the pipeline shape is unchanged.
    if !deferred_baselines.is_empty() {
        let deferred_total = deferred_baselines.len();
        let drain_deadline = tokio::time::Instant::now() + REBIND_BASELINE_DRAIN_DEADLINE;
        let mut observed_baselines = 0usize;
        let mut in_flight = tokio::task::JoinSet::new();
        for (baseline_session_id, baseline_root) in deferred_baselines {
            if tokio::time::Instant::now() >= drain_deadline {
                break;
            }
            in_flight.spawn_blocking(move || {
                // Staleness gate (round-11 review M1; inside the blocking
                // closure per round-12 P2-2 — the gate reads and fully
                // parses a baseline of up to WALK_LIMIT entries, and doing
                // that inline on the async executor added a serial blocking
                // read per candidate that the base drain never paid).
                // `baseline_is_current` wraps `load_baseline`, which
                // self-invalidates when the stored baseline's workspace no
                // longer matches the (canonicalized) root — so only a
                // genuinely stale or absent baseline is recaptured. A
                // healthy to-lane session with a fresh baseline keeps its
                // "changes since session start" view (and its
                // session/preexisting classification) and skips the walk —
                // the gate itself is one file read; an unreadable baseline
                // file reads as not-current and the best-effort recapture
                // rewrites it. Era-blind residual (round-13, on record):
                // the gate keys only on the root spelling, so a failed
                // intermediate recapture plus a B→A→B geometry permanently
                // preserves the era-1 baseline — defensible under the
                // session-start-reference semantics (the user returned to
                // a directory whose baseline was captured at that
                // directory's session start), which is why it is recorded
                // rather than "fixed" by era counters.
                if crate::features::codex_acp::workspace::baseline_is_current(
                    &baseline_session_id,
                    &baseline_root,
                ) {
                    return Ok(());
                }
                crate::features::codex_acp::workspace::capture_baseline(
                    &baseline_session_id,
                    &baseline_root,
                )
            });
            if in_flight.len() >= REBIND_BASELINE_RECAPTURE_CONCURRENCY {
                let remaining =
                    drain_deadline.saturating_duration_since(tokio::time::Instant::now());
                match tokio::time::timeout(remaining, in_flight.join_next()).await {
                    Ok(Some(result)) => {
                        observed_baselines += 1;
                        log_baseline_result(result);
                    }
                    Ok(None) => {}
                    Err(_) => break,
                }
            }
        }
        // Final joins, still under the same deadline: completed results keep
        // being observed; on expiry the loop breaks and the JoinSet drop
        // detaches the in-flight recaptures (a spawn_blocking closure cannot
        // be preempted, so they finish unobserved on the blocking pool).
        while !in_flight.is_empty() {
            let remaining = drain_deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, in_flight.join_next()).await {
                Ok(Some(result)) => {
                    observed_baselines += 1;
                    log_baseline_result(result);
                }
                Ok(None) => break,
                Err(_) => break,
            }
        }
        let abandoned_baselines = deferred_total - observed_baselines;
        if abandoned_baselines > 0 {
            // Honest reporting (EA6a-5): the abandoned recaptures are NOT
            // claimed as done. Baselines are self-healing — a stale/absent
            // one is re-detected by baseline_is_current on the next consumer
            // — so the rebind report itself is unchanged; only the log
            // carries the shortfall.
            eprintln!(
                "[projects] rebind baseline drain abandoned past its {}s deadline: {abandoned_baselines} of {deferred_total} baseline recapture(s) left unobserved (best-effort; self-heals on next use)",
                REBIND_BASELINE_DRAIN_DEADLINE.as_secs()
            );
        }
    }

    // Tail fence (round-9 review minor 1): a session created+bound under
    // `from` after `plain_lane_fence_rescan` above but before `rebind_roots`
    // commits was never in any snapshot, so the metadata loop never visited
    // it and the run would report full success with the badge gone (the roots
    // moved) and no retry entry. Re-run BOTH lane rescans now — the codex
    // lane's own post-rewrite rescan ran inside rebind_workspace_prefix,
    // before the metadata loop, so it has the same blind window. New hits
    // land in `final_stale` and are reported by fold_unreported_fence_hits
    // below — unless `rebind_roots` itself fails, whose early return skips
    // the fold (pre-existing residual: the retry converges the straggler,
    // and the roots stay registered under `from` so the badge survives).
    // Residual (the finding's cheap-fix scope, on record): the
    // uncovered window is everything after this rescan — the roots commit,
    // the post-busy recheck, and the eviction tail's bounded wait included —
    // so a bind landing in any of it slips through until the next rebind;
    // closing that window would require fencing bind/create for the whole
    // run.
    // Round-13 M2: both rescans are full-store walks (read_dir + per-entry
    // stat + sidecar parses) — run them on the blocking pool so even a
    // converged no-op rerun does not pay them inline on the async executor
    // (the same standard the drain's staleness gate follows, round-12
    // P2-2). The plain lane uses its lossy scan form, matching
    // `plain_lane_fence_rescan`'s mid-run twin: a read failure yields zero
    // hits for this fence (the scan drops even its cache-collected matches
    // on the non-NotFound arm and logs there) rather than failing the run —
    // lossy either way, never a false success claim.
    let tail_sessions = sessions.inner().clone();
    let tail_agents = acp_pool.agents().clone();
    let tail_from = from.clone();
    match tauri::async_runtime::spawn_blocking(move || {
        let mut hits = tail_sessions.workspace_bindings_under(&tail_from);
        hits.extend(tail_agents.sessions_under_workspace(&tail_from));
        hits
    })
    .await
    {
        Ok(tail_hits) => fold_lane_rescan_hits(tail_hits, &mut final_stale),
        Err(error) => eprintln!("[projects] rebind tail-fence rescan task failed: {error}"),
    }

    // Project roots LAST (review #463 round-8 M3): committing them earlier
    // made an interrupted run unreachable — the root would already sit at
    // `to` (available, so no badge) while the session lanes still pointed at
    // `from`. Recovery for the finally-stale stragglers this ordering can
    // strand (review #463 round-21 SF-9): re-adding the OLD path as a
    // project root re-arms the unavailable-root badge, whose rebind entry
    // then converges the remaining sessions via the on-disk prefix scan. With the roots last, a crash anywhere above still shows
    // the old root as unavailable and the badge reruns the remaining lanes
    // (every step is idempotent). The overlap invariant was pre-flighted
    // before any write and is revalidated under the write lock here.
    //
    // This retry entry exists exactly while `from` is unavailable, which is
    // also the only state in which the badge (the sole rebind entry) is
    // rendered — so the reorder restores the entry for every interrupted run
    // that the user could have started in the first place. The badge's
    // availability signal is the `available` wire field (`is_dir()` in
    // from_project, review #463 round-14 B1; dropping it badges EVERY root —
    // pinned by project_root_status_wire_carries_available). In the
    // strong-confirm path (`from` reappeared after the badge was shown, see
    // require_confirm_existing) the folder is available again and no badge is
    // rendered either way; the dialog that drove the run is still open and its
    // retry covers that window.
    //
    // Residual (review #463 round-8 MINOR-3, on record): the pre-flight reads a
    // snapshot and the commit revalidates under the write lock, so a project
    // mutation landing between the two (the rebind gate serializes rebinds
    // only) fails HERE — after the session lanes are durable. The user gets the
    // localized conflict marker and a dialog that stays open with a retry, and
    // a rerun converges once the nesting is resolved, but the per-session
    // detail of this run is not reported alongside the error — beyond the
    // ids reachable through `rebound ∪ failed`, per-session fence-hit detail
    // is dropped here (round-24 minor 1, residual on record).
    // Only a genuine nesting conflict carries the localized conflict marker
    // (round-8 review M3): persist and other infrastructure failures must
    // surface as ordinary errors, or the user is told to resolve a
    // "conflict" that no resolution fixes.
    // The session lanes above are already durable when this fails, so the
    // mark-carrying events are emitted on the error path too (review #463
    // round-C minor 1): the documented retry cannot re-admit sessions whose
    // set_workspace already succeeded (metadata == binding at `to`), so this
    // run's only chance to stamp them is here — without it a resident buffer
    // could save stale artifact paths over the rebased JSON for as long as
    // the conflict stands.
    // Round-30 MAJOR 1: the detached-root sweeps run BEFORE the project
    // roots commit — after it, `from` is unregistered from every project and
    // the unavailable-folder badge (the sole rebind entry) can never rerun
    // the remaining lanes, so a crash or a silently degraded scan past that
    // point stranded the stale spellings permanently. Pre-commit, both
    // sweeps no-op for the population the main lanes already translated
    // (binding AND roots move together there, so no `from`-prefixed root
    // remains); the stationary-binding filter is what protects the
    // lane-failed / mid-run populations from a double translation — the
    // lanes are sequential within one run, so this is population
    // partitioning, not a race. Every crash window restores the badge-retry
    // contract the rest of the command honors.
    // Round-11 R1 (review #484 round-11): the detached sweep's per-target
    // writer now takes the cross-process section lock (polling up to
    // SECTION_LOCK_TIMEOUT), so both sweeps join on ONE blocking worker —
    // inline on the async executor they would stall every task for the
    // duration of the lock waits (the round-49 `on_blocking_labeled`
    // convention).
    let (detached_index, detached_index_failed, detached_plain, detached_plain_failed) = {
        // Shadow the outer names so the sweeps' call text (pinned by
        // `detached_sweeps_precede_the_roots_commit`) stays verbatim.
        let agents = acp_pool.agents().clone();
        let sessions_store = sessions.inner().clone();
        let from = from.clone();
        let to_display = to_display.clone();
        crate::features::codex_acp::on_blocking_labeled("rebind_workspace_root", move || {
            let (index, index_failed) = agents.rebind_detached_workspace_roots(&from, &to_display);
            let (plain, plain_failed) =
                sessions_store.rebind_detached_sidecar_roots(&from, &to_display);
            anyhow::Ok((index, index_failed, plain, plain_failed))
        })
        .await
        .map_err(|e| format!("rebind_workspace_root: {e:#}"))?
    };
    for session_id in detached_index.into_iter().chain(detached_plain) {
        if !rebound_session_ids.contains(&session_id) {
            rebound_session_ids.push(session_id);
        }
    }
    for session_id in detached_index_failed
        .into_iter()
        .chain(detached_plain_failed)
    {
        if !failed_session_ids.contains(&session_id) && !rebound_session_ids.contains(&session_id) {
            failed_session_ids.push(session_id);
        }
    }

    let affected_project_ids = match store.rebind_roots(&from, &to_display) {
        Ok(ids) => ids,
        Err(error) => {
            emit_workspace_rebound_events(
                &app,
                rebound_session_ids.iter().chain(&failed_session_ids),
                &from,
                &to_display,
                &per_id_event_geometry,
            );
            let marker = match error {
                RebindRootsError::Overlap(context) => format!("REBIND_ROOTS_CONFLICT: {context:#}"),
                RebindRootsError::Persist(context) => format!("REBIND_ROOTS_PERSIST: {context:#}"),
                RebindRootsError::Other(context) => format!("rebind_workspace_root: {context:#}"),
            };
            // Carryover honesty (review #463 round-14 should-fix 1): the
            // session lanes are already durable at `to` when the roots commit
            // fails, but an Err carries no report — so the dialog's
            // post-busy carryover stays empty, and on the retry a refused
            // eviction of an already-rebound session is dropped
            // (touched_this_run == false ∧ carryover empty), closing the
            // dialog "up to date" while an old-cwd runtime stays resident.
            // Append this run's moved ids; the dialog feeds them back and
            // the backend honors only the intersection with its own retry
            // population, so the suffix can never widen the eviction set.
            return Err(append_rebound_ids_suffix(marker, &rebound_session_ids));
        }
    };

    // Post-pass fence hits that the pre-rewrite snapshot never saw (review
    // #463 round-8 MINOR-1): a session created under `from` by a concurrent
    // writer during this run is not in `affected`, so the metadata loop never
    // visited it and its `sidecar_final_stale` entry would otherwise be
    // dropped. It has no metadata to replay here, but it must still be
    // reported — otherwise the run claims success while an index record still
    // sits under `from` and a boot restore can resurrect the old path. Done
    // before the reclaim tail so these sessions are eviction candidates too.
    fold_unreported_fence_hits(&final_stale, &affected, &mut failed_session_ids);

    emit_project_event(&app, "projects:list_changed", "rebound");
    // Post-migration busy recheck (finding 5): the entry fence and the
    // multi-file migration are not mutually exclusive, so a turn may have
    // started — against the old directory — during the migration. Bindings
    // are already moved; report honestly and let the frontend suggest one
    // retry when idle. Scheduled rounds share the entry-fence semantics
    // (M5).
    // Same single bounded ACP acquisition as the entry fence (restored,
    // review #463 round-11 B2/T13); an unreadable state (`None`) is reported
    // "not busy" here, because the reclaim tail re-checks under its own bound
    // and is what actually reports a refusal — inventing post-busy ids for
    // sessions nothing was refused for would keep the dialog open on a false
    // report. The id list is rebuilt from the live `affected` rather than
    // reused from the entry fence: the two fences are evaluated
    // independently, so this recheck never trusts a list assembled before
    // the migration ran.
    let post_fence_ids: Vec<String> = affected.iter().map(|(id, _)| id.clone()).collect();
    let acp_busy_after = acp_pool
        .rebind_blocking_sessions(&post_fence_ids)
        .await
        .unwrap_or_default();
    let mut post_busy_session_ids = Vec::new();
    for (session_id, _) in &affected {
        // Round-21 M2: the manual-compaction window is counted here exactly
        // like the entry fence — a compaction that started during the
        // migration must surface as post-busy, not lose its forwarder to the
        // reclaim tail below.
        if acp_busy_after.iter().any(|id| id == session_id)
            || engines.is_turn_active(session_id)
            || engines.is_scheduled_turn_running(session_id)
            || engines.is_compaction_in_flight(session_id)
        {
            post_busy_session_ids.push(session_id.clone());
        }
    }
    // Idle-gated runtime reclaim (review #463 M1/M2 + eviction-tail TOCTOU):
    // rebind only translates stored bindings — resident processes still hold
    // the cwd captured at spawn (ACP get_or_spawn's reuse branch does not
    // compare workspaces; the native engine's runtime-model rebuild
    // key excludes the workspace), so the next turn would keep executing in
    // the vanished folder while the UI promises the new one. Both pools
    // reclaim through their idle-aware primitives: the recheck and the
    // removal are atomic, so a turn that starts after the recheck above is
    // NOT killed — the session is reported as post-busy instead. A
    // successful reclaim also resets the per-session shell state, which pins
    // its cwd at construction (M1/M2). Candidates are this run's rebound
    // sessions, the sessions it could not finish, and the fed-back retry
    // candidates (M2).
    let post_busy: std::collections::HashSet<String> =
        post_busy_session_ids.iter().cloned().collect();
    // One shared budget for the whole reclaim tail (review #463 round-10 T13):
    // a contended ACP pool would otherwise charge its per-call wait once per
    // candidate. Candidates the budget does not reach are reported exactly
    // like a refused eviction (the same touched/carryover gate below), so the
    // dialog keeps its retry instead of closing on an unverified success.
    let tail_deadline = tokio::time::Instant::now() + REBIND_EVICT_TAIL_BUDGET;
    for session_id in collect_eviction_candidates(
        &rebound_session_ids,
        &failed_session_ids,
        &retry_evict_candidates,
    ) {
        if post_busy.contains(&session_id) {
            continue;
        }
        // Out of budget = "not idle": nothing was touched, so the session must
        // not be counted as reclaimed.
        let (acp_idle, engine_idle) = if tokio::time::Instant::now() < tail_deadline {
            (
                acp_pool.evict_if_idle_for_rebind(&session_id).await,
                engines.evict_if_idle_for_rebind(&session_id).await,
            )
        } else {
            (false, false)
        };
        if !acp_idle || !engine_idle {
            // A turn started between the recheck and the eviction and the
            // pools refused to kill it. Surface the session so the user can
            // retry once it is idle again — but only when something was
            // actually translated for it (review #463 round-8 minor +
            // F-Major): THIS run's rebound/failed sessions, or a carryover
            // post-busy session a previous run moved (fed back by the
            // dialog's retry — its old-cwd runtime is still resident, so an
            // unreported refusal would close the dialog on a false full
            // success and the next turn would resurrect the vanished
            // folder). A healthy to-lane session needs nothing, so "retry
            // when idle" would be a guaranteed no-op and it stays
            // unreported; its reclaim stays best-effort here and falls back
            // to the idle reaper.
            let touched_this_run = rebound_session_ids.iter().any(|sid| sid == &session_id)
                || failed_session_ids.iter().any(|sid| sid == &session_id);
            if (touched_this_run || carryover_post_busy.contains(&session_id))
                && !post_busy_session_ids.contains(&session_id)
            {
                post_busy_session_ids.push(session_id);
            }
        }
    }
    // workspace_rebound events carry the rebind geometry and cover every
    // session whose persisted artifact paths this PR's lanes rebased —
    // rebound, failed (lanes moved; something else did not finish), and
    // post-busy (moved by this or an earlier run). Wording scoped per
    // round-26 minor 1: "dead ids are never REPORTED as rebound, hence
    // never evented as one" — the failed/post-busy chains below carry ids
    // verbatim and a mid-run delete can surface there transiently (the
    // safe, self-healing direction this file documents at the loop head).
    // The frontend marks those
    // sessions so their in-memory buffers stop re-persisting stale artifact
    // paths over the rebased JSON: a chat turn completed after the rebind
    // wholesale-saves the buffer's artifact list, and without the mark that
    // save would durably revert the backend rebase (review #463 round-B
    // Major 1). Emitted after the reclaim tail so the post-busy list is
    // final; ids already in the rebound list may repeat (the mark write is
    // idempotent).
    // Round-29 M2: stationary-binding sessions whose KEYCHAIN holds a
    // `from`-prefixed root. The migration above translates only sessions
    // whose BINDING moved (the candidate set is binding-prefix matched), so
    emit_workspace_rebound_events(
        &app,
        rebound_session_ids
            .iter()
            .chain(&failed_session_ids)
            .chain(&post_busy_session_ids),
        &from,
        &to_display,
        &per_id_event_geometry,
    );
    Ok(RebindWorkspaceReport {
        rebound_session_ids,
        failed_session_ids,
        affected_project_ids,
        post_busy_session_ids,
    })
}

/// workspace_rebound event with the rebind geometry (see the call site for
/// why failed and post-busy ids are included). Same forwarding convention
/// as `emit_session_event` applies to the session event; dead ids are never
/// reported and the re-scoped callers (round-26) event failed and post-busy
/// ids verbatim through this helper — the events mirror what the caller
/// feeds it (review #463 round-10 minor 4 scope, adjusted round-51).
fn emit_workspace_rebound_events<'a>(
    app: &AppHandle,
    session_ids: impl Iterator<Item = &'a String>,
    from: &Path,
    to: &Path,
    // Per-id geometry overrides (review #463 round-20 R4): strand-repaired
    // sessions converge onto a target from an EARLIER run's geometry, so
    // their events must carry the pair the FE chain can actually match —
    // the run-level from→to pair would leave their buffered vintages
    // unresolvable and let a live stale buffer revert the rebase durably.
    per_id_geometry: &[(String, PathBuf, PathBuf)],
) {
    for session_id in session_ids {
        let (event_from, event_to) = per_id_geometry
            .iter()
            .find(|(id, _, _)| id == session_id)
            .map(|(_, session_from, session_to)| (session_from.to_owned(), session_to.to_owned()))
            .unwrap_or_else(|| (from.to_path_buf(), to.to_path_buf()));
        let payload = serde_json::json!({
            "id": session_id,
            "action": "workspace_rebound",
            "from": event_from.display().to_string(),
            "to": event_to.display().to_string(),
        });
        let _ = app.emit("session:list_changed", payload.clone());
        crate::features::remote_control::forward_app_event(app, "session:list_changed", payload);
    }
}

/// Admits a session found under the `to` prefix into the rebind (review #463
/// M2 + round-8 B1): metadata that does not match the binding is a candidate
/// left unfinished by an earlier run, so it joins `affected` and gets its
/// metadata replayed; metadata that already matches means the session is
/// healthy from the rebind's point of view, and it becomes a pure eviction
/// candidate instead — that is how a post-busy session of a previous run
/// reaches the idle-gated reclaim tail. A session whose metadata cannot be
/// read (orphan/corrupt) is treated as a candidate too; the metadata loop
/// classifies it.
fn admit_rebind_retry_candidate(
    session_id: String,
    path: PathBuf,
    sessions: &SessionStore,
    affected: &mut Vec<(String, PathBuf)>,
    retry_evict_candidates: &mut Vec<String>,
) {
    if affected.iter().any(|(sid, _)| *sid == session_id) {
        return;
    }
    let needs_metadata_sync = match sessions.load(&session_id) {
        // Folded identity-key compare (review #463 round-14 should-fix 2):
        // a case/separator spelling drift (Windows) between the metadata and
        // the binding is the same directory — a raw != would read a healthy
        // to-lane session as needing sync, causing a spurious set_workspace
        // rewrite plus a false "rebound" report entry and event.
        Ok(session) => {
            crate::platform::os::filesystem_path_identity_key(
                &session.metadata.workspace.to_string_lossy(),
            )
            .trim_end_matches('/')
                != crate::platform::os::filesystem_path_identity_key(&path.to_string_lossy())
                    .trim_end_matches('/')
        }
        Err(_) => true,
    };
    if needs_metadata_sync {
        affected.push((session_id, path));
    } else {
        retry_evict_candidates.push(session_id);
    }
}

/// Report classification for a session whose durable record is absent (the
/// orphan branch of the rebind metadata loop; review #463 round-10 minor 4).
/// `stale` mirrors the pre-existing finally-stale rule (a lane write that did
/// not stick must be reported failed so a rerun retries it). `artifacts_exist`
/// probes both binding stores for a surviving index record / sidecar:
/// deletion removes all of them, so `false` means the session died mid-run
/// and the report plus the `workspace_rebound` event stream must stay silent
/// about it. `moved_this_run` gates the hollow success the to-lane could
/// otherwise produce: an orphan whose sidecar an EARLIER run put under `to`
/// had nothing translated by this run, so counting it rebound would claim
/// work that did not happen.
#[derive(Debug, PartialEq, Eq)]
enum AbsentRecordOutcome {
    /// Dead id or nothing done this run: no report entry, no event.
    Skip,
    /// Orphan sidecar persist failed: report failed (a rerun retries it).
    Failed,
    /// This run moved the orphan's binding: report rebound.
    Rebound,
}

fn classify_absent_record_session(
    stale: bool,
    artifacts_exist: bool,
    moved_this_run: bool,
) -> AbsentRecordOutcome {
    if !artifacts_exist {
        return AbsentRecordOutcome::Skip;
    }
    // Stale wins over moved (review #463 round-11 B4): an orphan whose
    // sidecar write failed is in `final_stale` but not `affected`, so the
    // orphan branch computes moved=false — a plain moved gate would Skip it,
    // and every rerun would repeat the silence while a stale sidecar sits
    // under the vanished `from`. Something WAS attempted for this session,
    // so the enum's own "report failed" promise applies regardless.
    if stale {
        return AbsentRecordOutcome::Failed;
    }
    if !moved_this_run {
        return AbsentRecordOutcome::Skip;
    }
    AbsentRecordOutcome::Rebound
}

/// Post-write ghost gate (round-24 MAJOR 1): re-runs the loop-head absence
/// probe and, when the record is gone, classifies the ghost with the same
/// helper and the same argument expression the loop head uses — one source
/// for the report contract, so the post-write and error-arm call sites
/// cannot drift from it. `None` = the record is still on disk; the caller
/// proceeds normally.
///
/// The classification consults the PLAIN term only
/// (`workspace_binding_artifacts_exist`: in-memory cache or sidecar file) —
/// the codex-lane `binding_artifacts_exist` was removed as caller-less dead
/// code (round-26 minor 1: the ghost helper is its only historical caller,
/// and the codex record probe it began with is `binding_owner_exists`'s
/// job, which the scan and write passes gate on directly).
fn absent_record_outcome_if_ghost(
    sessions: &SessionStore,
    session_id: &str,
    final_stale: &[String],
    prefix_outcome: &RebindWorkspacePrefixOutcome,
    plain_rebind: &RebindBindingsOutcome,
) -> Option<AbsentRecordOutcome> {
    if !sessions.durable_session_record_is_absent(session_id) {
        return None;
    }
    Some(classify_absent_record_session(
        final_stale.iter().any(|sid| sid == session_id),
        sessions.workspace_binding_artifacts_exist(session_id),
        prefix_outcome
            .affected
            .iter()
            .any(|(sid, _)| sid == session_id)
            || plain_rebind
                .rebound
                .iter()
                .any(|(sid, _)| sid == session_id),
    ))
}

/// Route a classified ghost into the report lists (Skip reports nothing —
/// a dead id or nothing done this run is neither reported nor evented).
fn record_absent_record_outcome(
    outcome: AbsentRecordOutcome,
    session_id: &str,
    rebound_session_ids: &mut Vec<String>,
    failed_session_ids: &mut Vec<String>,
) {
    match outcome {
        AbsentRecordOutcome::Skip => {}
        AbsentRecordOutcome::Failed => failed_session_ids.push(session_id.to_string()),
        AbsentRecordOutcome::Rebound => rebound_session_ids.push(session_id.to_string()),
    }
}

/// Stranded-index detection (review #463 round-10 Major 1): among the codex
/// to-lane hits, the sessions admitted into `affected` (metadata ≠ binding,
/// hence fenced) whose index record disagrees with the path the scan
/// surfaced. The comparison authority is the session's SIDECAR, read
/// directly via `sidecar_path_of` (review #463 round-14 R1): an index-arm
/// scan hit surfaces the index path itself, so comparing against the
/// surfaced value would compare the index with itself and make the
/// divergence structurally invisible. A disagreement means the index is
/// stranded and must be re-keyed onto the sidecar's path. `index_path_of`
/// is `SessionAgentStore::code_project_workspace`; only code sessions are
/// considered because the disagreement shape requires a sidecar to compare
/// against, and ACP records carry none — the round-10 divergence shape
/// (index ≠ sidecar) cannot exist for them. This does NOT claim ACP records
/// can never strand: an ACP index move whose RUN died before the metadata
/// loop, followed by a re-pick of a DIFFERENT destination, still leaves the
/// record unreachable by any prefix scan — the destination-change residual
/// documented on the dialog (RebindFolderDialog.jsx); repairing it would
/// need a persisted pending-rebind marker, the remedy already on record.
fn detect_stranded_index_records(
    to_lane_hits: &[(String, PathBuf)],
    lane_moved_ids: &[String],
    stale_sidecar_ids: &[String],
    index_path_of: impl Fn(&str) -> Option<PathBuf>,
    sidecar_path_of: impl Fn(&str) -> Option<PathBuf>,
) -> Vec<(String, PathBuf)> {
    // Deliberately NOT scoped to `affected` (review #463 round-11 B3): a
    // strand whose metadata already synced (metadata == surfaced path, e.g.
    // after a run that failed only the sidecar passes) never enters
    // `affected`, yet the damage is index ≠ sidecar and metadata is
    // irrelevant to it. Every to-lane hit whose index disagrees with the
    // authoritative path drives the re-key; a healthy record has
    // index == sidecar and is untouched.
    //
    // The authority is the SIDECAR, read directly (review #463 round-14 R1):
    // `sessions_under_workspace` surfaces index records first and skips the
    // sidecar read for those ids, so for an index-arm hit the "surfaced"
    // path IS the index path — comparing the index against it can never
    // detect the divergence (the three-run interleave: index@`to`,
    // sidecar@`to2`, reported as an empty success forever). The repair
    // target is the sidecar's path, and a missing/unreadable sidecar falls
    // back to the surfaced path (the off-index orphan arm, where surfaced
    // already is the sidecar value).
    //
    // Except the sessions THIS run's codex lane itself just moved (review
    // #463 round-12 M1): their surfaced path was captured at scan time,
    // before the lane rewrote them — comparing it against the fresh index
    // reports a false "disagreement" and the repair would re-key the index
    // BACK onto the stale captured path (for a from-inside-to rebind, onto
    // the vanished directory). Only records no writer of this run touched
    // can honestly disagree.
    //
    // Except the sessions whose SIDECAR is the stale side (review #463
    // round-17 MAJOR-1): `sidecar_final_stale` holds the sessions whose
    // sidecar rewrite failed durably — run 1 left index@`to`, sidecar@`from`
    // — so on the retry the sidecar pass fails again and the detector, if
    // unguarded, reads the STALE sidecar as authority, re-keys the index
    // onto the vanished `from`, and `fold_repaired_index_targets` then feeds
    // `from` into the metadata loop — destroying the partially-good state
    // and making even/odd retries oscillate. A sidecar this run itself
    // reported finally-stale is never a legitimate repair authority; such a
    // session is already reported failed, and the rerun converges it through
    // the ordinary lane passes once the persistent fault clears.
    //
    // The comparison folds both sides to platform identity keys (review #463
    // round-13): a case-spelling difference between the index record and the
    // surfaced sidecar path (Windows) is the same directory, and a raw
    // string compare would read it as a disagreement and trigger a
    // benign-but-noisy spurious re-key.
    fn identity_key(path: &Path) -> String {
        crate::platform::os::filesystem_path_identity_key(&path.to_string_lossy())
            .trim_end_matches('/')
            .to_string()
    }
    to_lane_hits
        .iter()
        .filter(|(session_id, _)| !lane_moved_ids.iter().any(|id| id == session_id))
        .filter(|(session_id, _)| !stale_sidecar_ids.iter().any(|id| id == session_id))
        .filter_map(|(session_id, surfaced)| {
            let authority = sidecar_path_of(session_id).unwrap_or_else(|| surfaced.clone());
            index_path_of(session_id)
                .filter(|indexed| identity_key(indexed) != identity_key(&authority))
                .map(|_| (session_id.clone(), authority))
        })
        .collect()
}

/// The stranded-repair guard's pure half (review #463 round-17 MAJOR-1):
/// an authority under the run's `from` prefix means the sidecar was never
/// translated by this run — it is the stale side, and re-keying the index
/// onto it re-points the record at the vanished root. Folded identity keys,
/// component-aware (a sibling sharing the prefix's spelling, `/alpha` vs
/// `/alphabet`, is not nested).
fn repair_target_is_backward(target: &Path, from: &Path) -> bool {
    let target_key = crate::platform::os::filesystem_path_identity_key(&target.to_string_lossy());
    let from_key = crate::platform::os::filesystem_path_identity_key(&from.to_string_lossy());
    crate::platform::os::path_identity_is_same_or_nested(
        target_key.trim_end_matches('/'),
        from_key.trim_end_matches('/'),
    )
}

/// Producer-side pin target for the carryover wire shape (review #463
/// round-17 SF-1): the marker line first, then the moved-id list on its own
/// `\nrebound-session-ids:` line, comma-joined with no trailing separator.
/// The dialog strips the suffix by the exact constant `REBOUND_IDS_SUFFIX`
/// in `rebindErrors.js` and feeds the ids back as the post-busy carryover —
/// deleting the suffix would resurrect the round-14 SF1 bug (the dialog
/// closing "up to date" while an old-cwd runtime stays resident), so both
/// halves of the format are pinned.
fn append_rebound_ids_suffix(marker: String, moved_session_ids: &[String]) -> String {
    format!(
        "{marker}\nrebound-session-ids:{}",
        moved_session_ids.join(",")
    )
}

/// Eviction candidates for the rebind tail: sessions rebound in this run,
/// sessions this run could not finish (`failed_session_ids` — their binding
/// lanes may already have moved even though the metadata write failed, so a
/// resident runtime would otherwise keep the old cwd with nothing reclaiming
/// it; review #463 round-8 MAJOR-1), plus `to`-lane sessions whose metadata is
/// already synced (post-busy sessions from a previous run — review #463 M2),
/// deduplicated, order preserved.
fn collect_eviction_candidates(
    rebound_session_ids: &[String],
    failed_session_ids: &[String],
    retry_evict_candidates: &[String],
) -> Vec<String> {
    let mut candidates = rebound_session_ids.to_vec();
    for session_id in failed_session_ids.iter().chain(retry_evict_candidates) {
        if !candidates.contains(session_id) {
            candidates.push(session_id.clone());
        }
    }
    candidates
}

/// Carryover post-busy sessions of a previous run (review #463 F-Major): the
/// dialog's retry feeds its previous report's post-busy ids back, and only
/// the intersection with THIS run's to-lane retry population is honored.
/// Honoring the raw list would let a stale or forged id mark an unrelated
/// session as reportable; intersecting keeps the fed-back list purely
/// reclassifying — every honored id is a session this run would have
/// reclaimed anyway, so the eviction set never widens. A fed-back id whose
/// metadata drifted out of sync lands in `affected` instead of the retry
/// population and is handled by the metadata loop, so it drops out of the
/// carryover set deliberately (it is no longer "already converged").
fn carryover_post_busy_candidates(
    retry_evict_candidates: &[String],
    previous_post_busy_session_ids: &[String],
) -> std::collections::HashSet<String> {
    let fed_back: std::collections::HashSet<&str> = previous_post_busy_session_ids
        .iter()
        .map(String::as_str)
        .collect();
    retry_evict_candidates
        .iter()
        .filter(|session_id| fed_back.contains(session_id.as_str()))
        .cloned()
        .collect()
}

/// Folds post-pass fence hits into the failed list (review #463 round-8
/// MINOR-1 + F1): sessions still under `from` after the rewrite that the
/// pre-rewrite snapshot never saw (created by a concurrent writer during the
/// run) have no metadata replayed by this run, but they must be reported —
/// otherwise the run claims success while a binding still sits under `from`
/// and the next turn (or a boot restore) resurrects the old path. Already
/// listed sessions (in `affected`, classified by the metadata loop, or
/// already failed) are not duplicated.
fn fold_unreported_fence_hits(
    final_stale: &[String],
    affected: &[(String, PathBuf)],
    failed_session_ids: &mut Vec<String>,
) {
    for session_id in final_stale {
        if !affected.iter().any(|(sid, _)| sid == session_id)
            && !failed_session_ids.contains(session_id)
        {
            failed_session_ids.push(session_id.clone());
        }
    }
}

/// Plain-chat lane post-pass fence (review #463 F1 — the asymmetric half of
/// round-8 minor 8): the codex lane re-scans its index records still under
/// `from` after the rewrite; this re-scan does the same for the plain-chat
/// binding sidecars. A chat created+bound under `from` during the run
/// (create_session is not serialized by the rebind gate) was not in the
/// pre-rewrite snapshot, so the rewrite loop never visited it — folding the
/// hit into `final_stale` lets the shared fence report it as failed (and the
/// eviction tail reclaim it), and a rerun converges it via the same scan.
/// A binding whose rewrite succeeded no longer matches `from` (sidecar and
/// cache both moved), and a failed rewrite is already listed, so the
/// contains-guard keeps this a pure addition of NEW hits.
fn plain_lane_fence_rescan(sessions: &SessionStore, from: &Path, final_stale: &mut Vec<String>) {
    fold_lane_rescan_hits(sessions.workspace_bindings_under(from), final_stale);
}

/// Shared fold of a lane rescan into `final_stale` (round-9 review minor 1):
/// the plain lane (`plain_lane_fence_rescan`) and the codex lane (the tail
/// fence in `rebind_workspace_root`) re-scan `from` after their rewrites and
/// must add only NEW hits — a binding whose rewrite succeeded no longer
/// matches `from`, and a failed rewrite is already listed, so the
/// contains-guard keeps this a pure addition.
fn fold_lane_rescan_hits(scan: Vec<(String, PathBuf)>, final_stale: &mut Vec<String>) {
    for (session_id, _) in scan {
        if !final_stale.contains(&session_id) {
            final_stale.push(session_id);
        }
    }
}

/// Metadata replay targets for one rebind run: the pre-rewrite snapshot
/// first (it already contains every binding under `from` visible before the
/// rewrites started — the union happens at snapshot time, projects.rs
/// `affected`), then the codex lane's rebound set ONLY for entries the
/// snapshot never contained (a session created+bound under `from` between
/// the snapshot and the codex rewrite — round-8 review M1: it was rewritten
/// but neither metadata-synced nor reported, invisible to the post-pass
/// fence because its record no longer sits under `from`), then the plain
/// batch's rebound set under the same rule. Deduplication is by session id
/// against the FULL snapshot (and the arms accumulated before each), not the
/// codex lane's rebound set: the lanes are structurally blind to each other,
/// so keying a filter on the codex outcome would run the loop body twice for
/// every plain chat — `set_workspace` twice and, worse, the id twice in
/// `rebound_session_ids` (no dedup downstream), so the dialog would claim
/// "Rebound 2N" for N plain chats (round-8 review finding 1).
/// Whether a session's pre-sync metadata sits behind the binding the scan
/// admitted (round-26 MAJOR-1): folded identity-key compare, same domain as
/// the to-lane's `needs_metadata_sync` — a case/separator spelling drift is
/// the same directory (not behind), a different target is (behind, carrying
/// an earlier era's artifact and acp-state paths).
fn metadata_behind_binding(pre_sync: &Path, bound_path: &Path) -> bool {
    crate::platform::os::filesystem_path_identity_key(&pre_sync.to_string_lossy())
        .trim_end_matches('/')
        != crate::platform::os::filesystem_path_identity_key(&bound_path.to_string_lossy())
            .trim_end_matches('/')
}

fn metadata_rebind_targets(
    affected: &[(String, PathBuf)],
    codex_rebound: &[(String, PathBuf)],
    plain_rebound: &[(String, PathBuf)],
) -> Vec<(String, PathBuf)> {
    let mut targets = affected.to_vec();
    for arm in [codex_rebound, plain_rebound] {
        for entry in arm {
            if !targets.iter().any(|(id, _)| id == &entry.0) {
                targets.push(entry.clone());
            }
        }
    }
    targets
}

/// Upper bound on concurrently running baseline recaptures after the rebind
/// metadata loop (review #463 round-18 MAJOR-3): each recapture walks up to
/// `WALK_LIMIT` entries on a blocking thread; four at a time keeps the
/// post-rebind tail bounded on large destinations without saturating the
/// blocking pool.
const REBIND_BASELINE_RECAPTURE_CONCURRENCY: usize = 4;

/// Baseline recaptures are best-effort: a failure is logged root-cause-only
/// and never fails the run. The earlier "the fingerprint is derivable again"
/// absolute is retracted (round-26 minor 1, same scope as the retraction at
/// `detect_stranded_index_records`): a failed recapture is never retried,
/// and the stale baseline remains the boot-recovery fallback for a session
/// whose acp-state workspace field is empty.
fn log_baseline_result(result: Result<Result<(), anyhow::Error>, tokio::task::JoinError>) {
    match result {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            // Same CodeQL constraint as set_workspace: the chain embeds
            // sessions/<id>/…json.tmp paths; log the root cause only.
            eprintln!(
                "[projects] rebind capture_baseline failed: {}",
                error.root_cause()
            );
        }
        Err(error) => eprintln!("[projects] rebind capture_baseline task failed: {error}"),
    }
}

/// The repaired (sidecar-target) path for a session the stranded-index
/// repair re-keyed this run, if any (review #463 round-15 SF-C).
fn repaired_index_target(repaired: &[(String, PathBuf)], session_id: &str) -> Option<PathBuf> {
    repaired
        .iter()
        .find(|(sid, _)| sid == session_id)
        .map(|(_, target)| target.clone())
}

/// Fold the stranded-index repair's re-keyed targets into the metadata sync
/// set (review #463 round-15 SF-C): repaired ids leave the eviction-only
/// retry candidates (their metadata matched the surfaced path at scan time,
/// which is exactly why the loop must still sync them onto the repaired
/// index's target) and join `affected` with the sidecar's target verbatim.
fn fold_repaired_index_targets(
    affected: &mut Vec<(String, PathBuf)>,
    retry_evict_candidates: &mut Vec<String>,
    repaired: &[(String, PathBuf)],
) {
    for (repaired_id, target) in repaired {
        retry_evict_candidates.retain(|sid| sid != repaired_id);
        if !affected.iter().any(|(sid, _)| sid == repaired_id) {
            affected.push((repaired_id.clone(), target.clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The 60s drain gate bounds how long a rebind holds the lane while
    /// in-flight recaptures settle; the abandonment path has no behavioral
    /// test (a contended pool is not fakeable in-process), so pin the
    /// literal like the rewind lock pin (r16 review m1: the added bound
    /// shipped unpinned).
    #[test]
    fn rebind_baseline_drain_deadline_stays_at_60s() {
        assert_eq!(
            REBIND_BASELINE_DRAIN_DEADLINE,
            std::time::Duration::from_secs(60)
        );
    }

    /// Wire-shape lock: the bridge's applySnapshot consumes the snapshot by
    /// the projects/assignments keys, so a serde rename would silently drop
    /// every snapshot (review finding 41).
    #[test]
    fn project_list_response_wire_keys_are_stable() {
        let value = serde_json::to_value(ProjectListResponse {
            projects: Vec::new(),
            assignments: SessionAssignments::default(),
            never_materialize_roots: Vec::new(),
        })
        .expect("serialize ProjectListResponse");
        let object = value.as_object().expect("response serializes as an object");
        assert!(object.contains_key("projects"));
        assert!(object.contains_key("assignments"));
        assert!(object.contains_key("never_materialize_roots"));
    }

    // ── Command-level tests for update_project / align_session_to_project
    //    (review #484 B3) ──

    use crate::platform::paths::tests::ENV_LOCK;

    fn unique_dir(label: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "pinvou3-projects-cmd-{label}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    /// Wire-shape locks: the CLI consumes `delete_project`'s return value
    /// and the move outcome's `project_id` verbatim; a serde rename or a
    /// dropped field would silently change that cross-process contract.
    #[test]
    fn delete_project_report_wire_keys_are_stable() {
        let value = serde_json::to_value(DeleteProjectReport {
            affected_session_ids: vec!["s1".to_string()],
        })
        .expect("serialize DeleteProjectReport");
        let object = value.as_object().expect("report serializes as an object");
        assert!(object.contains_key("affected_session_ids"));
    }

    /// Same shape as sessions/tests.rs's isolated_store: point PINVOU3_HOME
    /// at a dedicated directory inside the process-wide env lock, then boot.
    /// The home directory is deliberately not deleted (the directory must
    /// stay on disk after the guard drops, matching the lifetime of the
    /// session records under test).
    fn isolated_home_session_store() -> (SessionStore, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = unique_dir("home");
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes are serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &home) };
        let store = SessionStore::boot_with_scheduled_root(home.join("scheduled")).expect("boot");
        (store, guard)
    }

    fn project_store_in(dir: &Path) -> ProjectStore {
        ProjectStore::from_paths(dir.join("projects.json"))
    }

    /// Seed the owner marker the codex-side `binding_owner_exists` gate
    /// stats (`<agents store dir>/sessions/<id>.json`) — align and the
    /// detached sweeps both gate on it (round-30 MAJOR 2 / round-31 MAJOR 1),
    /// so agent-record fixtures need a live owner.
    fn seed_agent_owner(agents_dir: &std::path::Path, id: &str) {
        let dir = agents_dir.join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.json")), b"{}").unwrap();
    }

    fn create_plain_bound_session(
        sessions: &SessionStore,
        bound: &Path,
        roots: Vec<PathBuf>,
    ) -> String {
        let session = sessions
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create session");
        let id = session.metadata.id;
        sessions
            .bind_session_workspace_with_roots(&id, bound.to_path_buf(), roots)
            .expect("bind workspace");
        id
    }

    /// align's active-turn fence: rejects when busy and writes nothing.

    #[test]
    fn align_initial_busy_probe_pins_all_four_inputs() {
        // Round-47 M9: the initial busy probe (before the blocking worker)
        // had no site pin — the helper test covered only the pure OR logic,
        // so swapping any probe input to `false` (e.g. dropping the
        // compaction window from the INITIAL check) shipped green while
        // busy turns slipped past into the align kernel.
        let window = production_source();
        let start = window
            .find("let acp_blocking = acp_pool")
            .expect("the initial align probe block must exist");
        let block = window_upto(window, start, 1400);
        assert!(
            block.contains("let busy = align_probe_busy("),
            "the initial probe must feed align_probe_busy: {block}"
        );
        for (probe, label) in [
            (
                "rebind_blocking_sessions(std::slice::from_ref(&session_id))",
                "the acp rebind probe",
            ),
            (
                "engines.is_turn_active(&session_id)",
                "the active-turn probe",
            ),
            (
                "engines.is_scheduled_turn_running(&session_id)",
                "the scheduled-turn probe",
            ),
            (
                "engines.is_compaction_in_flight(&session_id)",
                "the compaction probe",
            ),
        ] {
            assert!(
                block.contains(probe),
                "the initial busy probe must keep {label}: {block}"
            );
        }
    }

    #[test]
    fn align_error_rendering_keeps_typed_markers_at_the_head() {
        // Round-46 M5: the frontend classifies by prefix (startsWith), so the
        // command-layer wrap must not prefix marker errors — the kernel legs
        // (ALIGN_NO_WORKSPACE / ALIGN_BUSY) ride the same wrap as generic
        // failures, and only the latter keep the command context.
        assert_eq!(
            render_align_error(anyhow::anyhow!(
                "ALIGN_BUSY: an active turn is in progress, retry when the session is idle"
            )),
            "ALIGN_BUSY: an active turn is in progress, retry when the session is idle"
        );
        assert_eq!(
            render_align_error(anyhow::anyhow!(
                "ALIGN_NO_WORKSPACE: session has no bound workspace (temporary sessions cannot align)"
            )),
            "ALIGN_NO_WORKSPACE: session has no bound workspace (temporary sessions cannot align)"
        );
        assert_eq!(
            render_align_error(anyhow::anyhow!("store read failed")),
            "align_session_to_project: store read failed"
        );
    }

    #[test]
    fn align_busy_fence_rejects_without_writing() {
        let (sessions, _g) = isolated_home_session_store();
        let project_root = unique_dir("busy-proj");
        let extra = unique_dir("busy-extra");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        let store = project_store_in(&unique_dir("busy-store"));
        store
            .create_project("p".to_string(), vec![project_root.clone(), extra.clone()])
            .expect("create project");
        // The current snapshot has only the primary root, which differs from
        // the project keychain [primary, extra] → not no_change.
        let session_id =
            create_plain_bound_session(&sessions, &project_root, vec![project_root.clone()]);
        let agents = SessionAgentStore::for_test(unique_dir("busy-agents").join("agents.json"));

        let error = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            true,
        )
        .expect_err("busy fence must reject");
        assert!(error.starts_with("ALIGN_BUSY"), "typed error: {error}");
        assert_eq!(
            sessions.session_workspace_roots(&session_id),
            vec![project_root.clone()],
            "the on-disk snapshot is unchanged after the fence rejects"
        );
        let _ = std::fs::remove_dir_all(&project_root);
        let _ = std::fs::remove_dir_all(&extra);
    }

    /// align busy fence inputs (review #484 round-18 M2): each of the four
    /// probes must alone make the fence busy. The compaction leg is the one
    /// the race fix added — manual compaction holds no turn reservation, so
    /// deleting `engines.is_compaction_in_flight(...)` from either probe (or
    /// the leg from the helper) leaves exactly this assertion red while every
    /// turn-side input still reads busy.
    #[test]
    fn align_probe_busy_counts_each_signal_alone() {
        for busy in [
            align_probe_busy(true, false, false, false),
            align_probe_busy(false, true, false, false),
            align_probe_busy(false, false, true, false),
            align_probe_busy(false, false, false, true),
        ] {
            assert!(busy, "each single busy input must trip the fence");
        }
        assert!(!align_probe_busy(false, false, false, false));
        // The exact race shape of round-18 M2: a manual compaction in flight
        // with the session otherwise fully idle must read busy, or the align
        // push rolls the compaction back with a stale disk snapshot.
        assert!(align_probe_busy(false, false, false, true));
    }

    #[test]
    fn update_fence_covers_each_translation_domain_payload_alone() {
        // Round-19 minor 8: round-14 MAJOR 1 widened the fence to the
        // standalone primary-root patch — the shape the frontend's
        // setPrimaryRoot actually sends. Deleting that arm of the
        // disjunction used to leave the whole suite green (the unfenced
        // hole it reopened); this pin is the mutation guard.
        let primary = std::path::PathBuf::from("/w");
        let roots = vec![std::path::PathBuf::from("/w/extra")];
        assert!(
            update_requires_rebind_fence(Some(&roots), None),
            "a roots replacement must be fenced"
        );
        assert!(
            update_requires_rebind_fence(None, Some(&primary)),
            "the standalone primary-root patch must be fenced (round-14 MAJOR 1)"
        );
        assert!(
            update_requires_rebind_fence(Some(&roots), Some(&primary)),
            "the combined payload must be fenced"
        );
        assert!(
            !update_requires_rebind_fence(None, None),
            "a pure rename cannot re-add a from-prefixed root and stays fence-free"
        );
    }

    /// Round-14 MAJOR 2: the store-level `state_committed = Some(false)` is
    /// only half the M3 closure — this pins the flag reaching the align
    /// OUTCOME through the kernel (deleting the
    /// `|| write.state_committed == Some(false)` leg reds here, restoring
    /// the exact swallowed-failure behavior the round-11 M8 convergence
    /// closed). The acp-state artifact is pre-created as an unwritable
    /// directory under the isolated home; spawn owns its creation, so a
    /// pre-existing-but-unusable copy is the convergence-failure shape.
    #[test]
    fn align_surfaces_a_failed_acp_state_convergence() {
        let (sessions, _g) = isolated_home_session_store();
        let project_root = unique_dir("converge-proj");
        let extra = unique_dir("converge-extra");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        let store = project_store_in(&unique_dir("converge-store"));
        store
            .create_project("p".to_string(), vec![project_root.clone(), extra.clone()])
            .expect("create project");
        let converge_agents_dir = unique_dir("converge-agents");
        let agents = SessionAgentStore::for_test(converge_agents_dir.join("agents.json"));
        seed_agent_owner(&converge_agents_dir, "s-converge");
        agents
            .set_acp_workspace(
                "s-converge",
                crate::features::codex_acp::AgentBackend::CodexAcp,
                crate::features::codex_acp::CodexWorkspaceKind::Project,
                Some(project_root.clone()),
                vec![project_root.clone()],
            )
            .expect("seed agents record");
        // The unwritable durable artifact: acp-state.json as a directory.
        let state_dir = std::env::var("PINVOU3_HOME")
            .map(|home| {
                std::path::PathBuf::from(home)
                    .join("sessions")
                    .join("s-converge")
                    .join("acp-state.json")
            })
            .expect("isolated home");
        std::fs::create_dir_all(&state_dir).unwrap();

        // CodeQL cleartext-logging hygiene (the repo convention): the
        // outcome carries session ids and user-shaped paths, so the failure
        // messages assert on fields without interpolating the struct.
        let outcome = match align_session_keychain(
            "s-converge",
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        ) {
            Ok(outcome) => outcome,
            Err(_) => panic!("align failed before reporting an outcome"),
        };
        assert!(outcome.applied);
        assert!(
            outcome.sidecar_stale,
            "the failed acp-state convergence must surface as sidecar_stale"
        );
    }

    /// Round-19 minor 7 (two-doors pin): `create_session` hard-rejects an
    /// additional root that is an ancestor of the primary
    /// (sessions::validators), while align PERSISTS `[cwd, ancestor]`
    /// keychains by declared §9.7 intent — a project root legitimately
    /// covers a member session's cwd, and alignment replaces the snapshot
    /// with the project's full root set. This pin keeps the intentional
    /// divergence visible (the align doc cross-references it); a regression
    /// that makes align silently DROP the ancestor leg goes red here.
    #[test]
    fn align_persists_a_project_ancestor_root_by_design() {
        let (sessions, _g) = isolated_home_session_store();
        let base = unique_dir("ancestor-base");
        std::fs::create_dir_all(&base).unwrap();
        let base = canonical_form(&base);
        let nested_cwd = base.join("nested");
        std::fs::create_dir_all(&nested_cwd).unwrap();
        let store = project_store_in(&unique_dir("ancestor-store"));
        store
            .create_project("p".to_string(), vec![base.clone()])
            .expect("create project whose root covers the session cwd");
        let session_id =
            create_plain_bound_session(&sessions, &nested_cwd, vec![nested_cwd.clone()]);
        let agents = SessionAgentStore::for_test(unique_dir("ancestor-agents").join("agents.json"));

        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align");
        assert!(
            outcome.applied,
            "the ancestor shape is align's declared §9.7 semantics, not an error: {outcome:?}"
        );
        assert_eq!(
            outcome.roots,
            vec![nested_cwd.clone(), base.clone()],
            "the project root lands in the additional slot even though it is an ancestor of the primary"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Round-40 (Jensen follow-up on the provenance fix): a snapshot aligned
    /// BEFORE the provenance field existed reads keychain-equal on re-align —
    /// the no_change exit used to skip the provenance write, so the granted
    /// ancestor still dropped at delivery after the backing project mutated.
    /// The gate now requires provenance convergence, and the re-align writes
    /// it through the real command path.
    #[test]
    fn align_backfills_missing_provenance_on_a_keychain_equal_snapshot() {
        let (sessions, _g) = isolated_home_session_store();
        let base = unique_dir("prov-backfill");
        std::fs::create_dir_all(&base).unwrap();
        let base = canonical_form(&base);
        let nested_cwd = base.join("nested");
        std::fs::create_dir_all(&nested_cwd).unwrap();
        let store = project_store_in(&unique_dir("prov-backfill-store"));
        let project = store
            .create_project("p".to_string(), vec![base.clone()])
            .expect("create project");
        // The PRE-FIX shape: the keychain already carries the aligned
        // ancestor, the provenance snapshot is empty (a legacy record).
        let session_id = create_plain_bound_session(
            &sessions,
            &nested_cwd,
            vec![nested_cwd.clone(), base.clone()],
        );
        let agents = SessionAgentStore::for_test(unique_dir("prov-backfill-ag").join("a.json"));

        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("re-align");
        assert!(
            outcome.applied,
            "a keychain-equal snapshot with missing provenance must WRITE, not no_change \
             (the align outcome's Debug dump is withheld here: it embeds the session id and \
             workspace paths, which must not reach cleartext test logs)"
        );
        assert_eq!(
            sessions.session_explicit_ancestor_roots(&session_id),
            vec![base.clone()],
            "the re-align backfilled the grant's provenance"
        );

        // The NEXT re-align (project still intact) is a genuine no_change —
        // provenance converged, nothing left to write.
        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("converged re-align");
        assert_eq!(
            outcome.reason.as_deref(),
            Some("no_change"),
            "with provenance converged the no_change exit returns (outcome dump withheld: \
             the align outcome embeds session identifiers)"
        );

        // The delivery consequence through the real compose: remove the root
        // from the project, the granted ancestor stays delivered.
        store
            .update_project(&project.id, Some("p".to_string()), Some(vec![]))
            .expect("remove the backing root");
        let composed = crate::compose_workspace_roots(&agents, &sessions, &store, &session_id);
        assert_eq!(
            composed,
            vec![nested_cwd.clone(), base.clone()],
            "the backfilled provenance keeps the granted ancestor delivered after the mutation: {composed:?}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    /// Plain binding channel: align writes the sidecar, preserving the
    /// binding path and bound_at.
    #[test]
    fn align_writes_plain_binding_sidecar() {
        let (sessions, _g) = isolated_home_session_store();
        let project_root = unique_dir("plain-proj");
        let extra = unique_dir("plain-extra");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        // Feed the fixture in the display (canonical) form the store persists
        // and the aligned snapshot carries: a raw temp spelling folds to a
        // different identity key where the temp root sits behind an 8.3 short
        // name (Windows runners) or a symlinked /var (macOS), so the asserted
        // spelling would diverge from the written one there.
        let project_root = canonical_form(&project_root);
        let extra = canonical_form(&extra);
        let store = project_store_in(&unique_dir("plain-store"));
        store
            .create_project("p".to_string(), vec![project_root.clone(), extra.clone()])
            .expect("create project");
        let session_id =
            create_plain_bound_session(&sessions, &project_root, vec![project_root.clone()]);
        let agents = SessionAgentStore::for_test(unique_dir("plain-agents").join("agents.json"));

        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align");
        assert!(outcome.applied);
        assert_eq!(outcome.reason, None);
        assert_eq!(
            outcome.roots,
            vec![project_root.clone(), extra.clone()],
            "primary slot = session cwd, additional roots follow the project"
        );
        assert_eq!(
            sessions.session_workspace_roots(&session_id),
            outcome.roots,
            "sidecar snapshot replaced"
        );
        assert_eq!(
            sessions.session_workspace_binding(&session_id).as_deref(),
            Some(project_root.as_path()),
            "the binding path is not rewritten by alignment (no door change)"
        );
        // Read the sidecar directly to double-check: bound_at is not lost.
        let sidecar_path = crate::platform::paths::sessions_root()
            .join(&session_id)
            .join("workspace-binding.json");
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&sidecar_path).expect("sidecar"))
                .expect("parse sidecar");
        assert!(raw.get("bound_at").is_some(), "bound_at preserved");
        let _ = std::fs::remove_dir_all(&project_root);
        let _ = std::fs::remove_dir_all(&extra);
    }

    /// Round-30 minor 1: the round-29 M1 deliverable's own pin — an ACP
    /// session whose INDEX is aligned but whose durable acp-state.json copy
    /// still holds the wider pre-align roots heals on retry (the reader
    /// distinguishes None/unparseable from Some(divergent), and the retry
    /// re-runs the convergence patch instead of returning no_change).
    #[test]
    fn align_retry_heals_a_stale_acp_state_copy() {
        let (sessions, _g) = isolated_home_session_store();
        let cwd = unique_dir("acp-heal-cwd");
        let extra = unique_dir("acp-heal-extra");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        let cwd = canonical_form(&cwd);
        let extra = canonical_form(&extra);
        let agents_dir = unique_dir("acp-heal-store");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        seed_agent_owner(&agents_dir, "acp-heal");
        agents
            .set_acp_workspace(
                "acp-heal",
                crate::features::codex_acp::AgentBackend::CodexAcp,
                CodexWorkspaceKind::Project,
                Some(cwd.clone()),
                vec![cwd.clone(), extra.clone()],
            )
            .expect("bind acp session");
        let store = project_store_in(&unique_dir("acp-heal-projects"));
        store
            .create_project("p".to_string(), vec![cwd.clone()])
            .expect("create project");

        // Simulate the failed convergence: index narrow, acp-state wide.
        agents
            .set_session_workspace_roots("acp-heal", vec![cwd.clone()])
            .expect("index commits");
        // set_session_workspace_roots converges acp-state too when it
        // exists; write the STALE wide copy directly (under the hermetic
        // PINVOU3_HOME the state-path resolver reads — not the agents dir)
        // to emulate the failed patch.
        let state_path =
            std::path::Path::new(&std::env::var("PINVOU3_HOME").expect("hermetic home"))
                .join("sessions")
                .join("acp-heal")
                .join("acp-state.json");
        std::fs::create_dir_all(state_path.parent().unwrap()).unwrap();
        std::fs::write(
            &state_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "workspace": {
                    "kind": "project",
                    "path": cwd.to_string_lossy().to_string(),
                    "roots": [
                        cwd.to_string_lossy().to_string(),
                        extra.to_string_lossy().to_string(),
                    ],
                }
            }))
            .expect("serialize stale state"),
        )
        .expect("write stale acp-state");

        let stores = || AlignStores {
            projects: &store,
            sessions: &sessions,
            agents: &agents,
        };
        let outcome = align_session_keychain("acp-heal", stores(), false).expect("heal align");
        assert!(
            outcome.applied,
            "a stale acp-state copy must heal on retry, not report no_change (outcome dump \
             withheld: the align outcome embeds session identifiers)"
        );
        let healed = agents
            .acp_state_workspace_roots("acp-heal")
            .expect("state readable after heal");
        assert_eq!(healed, vec![cwd.clone()], "the acp-state copy converged");
        let outcome = align_session_keychain("acp-heal", stores(), false).expect("second align");
        assert!(
            !outcome.applied,
            "the retry after the heal must be a genuine no_change, not another write \
             (outcome dump withheld: the align outcome embeds session identifiers)"
        );
        assert_eq!(outcome.reason.as_deref(), Some("no_change"));

        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&extra);
    }

    /// Round-33 MAJOR-2: the plain sweep's write-time behavior — a purged
    /// candidate (collected before the gate existed) is skipped, and the
    /// failed list surfaces write failures for the report.
    #[test]
    fn plain_sweep_skips_purged_candidates_and_reports_failed_writes() {
        let (sessions, _g) = isolated_home_session_store();
        let p_dir = unique_dir("plain-sw-p");
        let from = unique_dir("plain-sw-from");
        let to = unique_dir("plain-sw-to");
        for dir in [&p_dir, &from, &to] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let p_dir = canonical_form(&p_dir);
        let from = canonical_form(&from);
        let to = canonical_form(&to);
        let extra = from.join("extra");

        let live =
            create_plain_bound_session(&sessions, &p_dir, vec![p_dir.clone(), extra.clone()]);
        let purged_id =
            create_plain_bound_session(&sessions, &p_dir, vec![p_dir.clone(), extra.clone()]);
        // Purge the second session's owner record AFTER binding: the sidecar
        // candidate remains discoverable, the owner does not.
        let purged_record = std::path::Path::new(&std::env::var("PINVOU3_HOME").expect("home"))
            .join("sessions")
            .join(format!("{purged_id}.json"));
        std::fs::remove_file(&purged_record).expect("purge owner record");

        let (touched, failed) = sessions.rebind_detached_sidecar_roots(&from, &to);
        assert_eq!(touched, vec![live.clone()], "the live session translates");
        assert!(failed.is_empty(), "{failed:?}");
        assert!(
            !touched.contains(&purged_id),
            "the purged candidate is skipped at write time"
        );
        assert_eq!(
            sessions.session_workspace_roots(&live),
            vec![p_dir.clone(), to.join("extra")],
            "the live keychain converged"
        );
        for dir in [&p_dir, &from, &to] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Round-32 MAJOR 2, ghost leg: the align owner gate's refusal
    /// direction — a Project-kind record whose owner marker is gone is
    /// rejected with the typed error, nothing is written, nothing is
    /// evented. Deleting the gate reds this leg.
    #[test]
    fn align_refuses_a_retention_purged_agent_session() {
        let (sessions, _g) = isolated_home_session_store();
        let cwd = unique_dir("ghost-cwd");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd = canonical_form(&cwd);
        let agents_dir = unique_dir("ghost-agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        // NO seed_agent_owner: the record is alive, its owner is purged.
        agents
            .bind_code_native_session(
                "code-ghost-align",
                CodexWorkspaceKind::Project,
                Some(cwd.clone()),
                vec![cwd.clone()],
            )
            .expect("bind ghost");
        let store = project_store_in(&unique_dir("ghost-projects"));
        store
            .create_project("p".to_string(), vec![cwd.clone()])
            .expect("create project");

        let error = align_session_keychain(
            "code-ghost-align",
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect_err("the purged ghost must be refused");
        assert!(error.contains("no longer exists"), "typed refusal: {error}");
        assert_eq!(
            agents.session_workspace_roots("code-ghost-align"),
            vec![cwd.clone()],
            "nothing was rewritten"
        );
        let _ = std::fs::remove_dir_all(&cwd);
    }

    /// Round-29 M2: rebind translates from-prefixed KEYCHAIN roots of
    /// stationary-binding sessions too — the binding-moved candidate set
    /// used to be the only population translated, so a session bound at `P`
    /// holding a shared `/from/extra` root kept the vanished spelling
    /// forever (soft-kept at compose, re-persisted at spawn, report silent).
    /// Both sweeps pinned over their stores.
    #[test]
    fn rebind_detached_keychain_roots_translate_in_place() {
        let (sessions, _g) = isolated_home_session_store();
        let p_dir = unique_dir("detached-p");
        let from = unique_dir("detached-from");
        let to = unique_dir("detached-to");
        for dir in [&p_dir, &from, &to] {
            std::fs::create_dir_all(dir).unwrap();
        }
        // Display-domain fixtures (the sweeps match in that domain); the
        // from-prefixed extra root is a non-existent spelling under the
        // canonical from (soft-keep shape — existence is not required for
        // the suffix-cut match).
        let p_dir = canonical_form(&p_dir);
        let from = canonical_form(&from);
        let to = canonical_form(&to);
        let extra = from.join("extra");
        let extra_at_to = to.join("extra");

        // Index lane: a native code session bound at P (outside from) with
        // a from-prefixed additional root. The owner records are seeded as
        // marker files under the hermetic sessions root — the round-30
        // MAJOR-2 owner gate stats exactly that path (a retention-purged
        // ghost must not be swept).
        let agents_dir = unique_dir("detached-agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        // The codex-side owner gate stats
        // `<agents_dir>/sessions/<id>.json` (code_session_sidecar_root of
        // the store path) — seed the markers exactly there.
        let owner_records = agents_dir.join("sessions");
        std::fs::create_dir_all(&owner_records).expect("owner dir");
        for id in ["code-detached", "code-moved"] {
            std::fs::write(owner_records.join(format!("{id}.json")), b"{}")
                .expect("seed owner record");
        }
        agents
            .bind_code_native_session(
                "code-detached",
                CodexWorkspaceKind::Project,
                Some(p_dir.clone()),
                vec![p_dir.clone(), extra.clone()],
            )
            .expect("bind");
        let (touched, failed) = agents.rebind_detached_workspace_roots(&from, &to);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(
            touched,
            vec!["code-detached".to_string()],
            "the stationary-binding record with a from-prefixed root is swept"
        );
        assert_eq!(
            agents.session_workspace_roots("code-detached"),
            vec![p_dir.clone(), extra_at_to.clone()],
            "the from-prefixed keychain root translated in place"
        );

        // Plain lane: a plain session bound at P with the same shape.
        let plain_id =
            create_plain_bound_session(&sessions, &p_dir, vec![p_dir.clone(), extra.clone()]);
        let (touched, failed) = sessions.rebind_detached_sidecar_roots(&from, &to);
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(
            touched,
            vec![plain_id.clone()],
            "the stationary-binding sidecar with a from-prefixed root is swept"
        );
        assert_eq!(
            sessions.session_workspace_roots(&plain_id),
            vec![p_dir.clone(), extra_at_to.clone()],
            "the plain sidecar root translated in place"
        );

        // Round-32 MAJOR 2, ghost leg: a retention-purged stationary
        // candidate (record alive, owner marker absent) must NOT be swept —
        // rewriting it reports/events a dead id and the sidecar write
        // resurrects its directory. Deleting the owner gate now reds this.
        agents
            .bind_code_native_session(
                "code-ghost",
                CodexWorkspaceKind::Project,
                Some(p_dir.clone()),
                vec![p_dir.clone(), extra.clone()],
            )
            .expect("bind ghost");
        let ghost_roots = agents.session_workspace_roots("code-ghost");
        let (touched, _) = agents.rebind_detached_workspace_roots(&from, &to);
        assert!(
            !touched.contains(&"code-ghost".to_string()),
            "the purged ghost is never swept or reported: {touched:?}"
        );
        assert_eq!(
            agents.session_workspace_roots("code-ghost"),
            ghost_roots,
            "the ghost's roots are left untouched"
        );

        // Negative control (round-30): a session whose BINDING sits under
        // `from` (the main migration's population) must NOT be swept by
        // either detached lane — dropping the stationary filter would
        // double-translate against the ordered migration.
        agents
            .bind_code_native_session(
                "code-moved",
                CodexWorkspaceKind::Project,
                Some(from.join("moved-cwd")),
                vec![from.join("moved-cwd"), extra.clone()],
            )
            .expect("bind moved");
        let (touched, _) = agents.rebind_detached_workspace_roots(&from, &to);
        assert!(
            !touched.contains(&"code-moved".to_string()),
            "binding-moved records stay on the main migration lanes: {touched:?}"
        );

        for dir in [&p_dir, &from, &to] {
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    /// Round-26 MAJOR 2: the align retry after a failed sidecar rewrite used
    /// to read current == next from the INDEX and return no_change before any
    /// store write — the advertised retry convergence was dead code and the
    /// stale sidecar (the over-grant artifact an index loss resurrects)
    /// survived. The same-branch now compares the native sidecar and heals.
    #[test]
    fn align_retry_heals_a_stale_native_sidecar() {
        let (sessions, _g) = isolated_home_session_store();
        let cwd = unique_dir("heal-cwd");
        let extra = unique_dir("heal-extra");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        let cwd = canonical_form(&cwd);
        let extra = canonical_form(&extra);
        let agents_dir = unique_dir("heal-store");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        seed_agent_owner(&agents_dir, "code-heal");
        agents
            .bind_code_native_session(
                "code-heal",
                CodexWorkspaceKind::Project,
                Some(cwd.clone()),
                // Wider-than-project pre-align shape: what a failed rewrite
                // would have left behind in the sidecar.
                vec![cwd.clone(), extra.clone()],
            )
            .expect("bind code session");
        let store = project_store_in(&unique_dir("heal-projects"));
        store
            .create_project("p".to_string(), vec![cwd.clone()])
            .expect("create project");

        // Simulate the failed-rewrite state: the INDEX carries the aligned
        // narrow set while the SIDECAR keeps the wider pre-align roots.
        agents
            .set_session_workspace_roots("code-heal", vec![cwd.clone()])
            .expect("index commits");
        let sidecar_path = agents_dir
            .join("sessions")
            .join("code-heal")
            .join("code-session.json");
        std::fs::write(
            &sidecar_path,
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 1,
                "workspace_kind": "project",
                "workspace_path": cwd.to_string_lossy().to_string(),
                "workspace_roots": [
                    cwd.to_string_lossy().to_string(),
                    extra.to_string_lossy().to_string(),
                ],
            }))
            .expect("serialize stale sidecar"),
        )
        .expect("rewrite sidecar stale");

        let stores = || AlignStores {
            projects: &store,
            sessions: &sessions,
            agents: &agents,
        };
        let outcome = align_session_keychain("code-heal", stores(), false).expect("heal align");
        assert!(
            outcome.applied,
            "a stale native sidecar must heal on retry, not report no_change (outcome dump \
             withheld: the align outcome embeds session identifiers)"
        );
        assert!(
            !outcome.sidecar_stale,
            "the heal must converge the sidecar copy instead of leaving it stale \
             (outcome dump withheld: the align outcome embeds session identifiers)"
        );
        let healed = agents
            .code_sidecar_workspace_roots("code-heal")
            .expect("sidecar readable after heal");
        assert_eq!(healed, vec![cwd.clone()], "the sidecar converged");

        // The retry after the heal is a genuine no_change again.
        let outcome = align_session_keychain("code-heal", stores(), false).expect("second align");
        assert!(
            !outcome.applied,
            "the retry after the heal must be a genuine no_change, not another write \
             (outcome dump withheld: the align outcome embeds session identifiers)"
        );
        assert_eq!(outcome.reason.as_deref(), Some("no_change"));

        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&extra);
    }

    /// Agent (native code session) channel: align writes both the index
    /// record and the authoritative sidecar.
    #[test]
    fn align_writes_agent_record_and_code_session_sidecar() {
        let (sessions, _g) = isolated_home_session_store();
        let cwd = unique_dir("agent-cwd");
        let extra = unique_dir("agent-extra");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        // Display (canonical) fixture spelling, same convention as the plain
        // binding test above: the agent record and the aligned snapshot carry
        // the form the store persists.
        let cwd = canonical_form(&cwd);
        let extra = canonical_form(&extra);
        let agents_dir = unique_dir("agent-store");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        seed_agent_owner(&agents_dir, "code-1");
        agents
            .bind_code_native_session(
                "code-1",
                CodexWorkspaceKind::Project,
                Some(cwd.clone()),
                vec![cwd.clone()],
            )
            .expect("bind code session");
        // session_roots goes through the production-style resolver: native
        // code sessions' project binding.
        let agents_for_resolver = agents.clone();
        sessions.set_execution_root_resolver(std::sync::Arc::new(move |session_id: &str| {
            agents_for_resolver.code_project_workspace(session_id)
        }));
        let store = project_store_in(&unique_dir("agent-projects"));
        store
            .create_project("p".to_string(), vec![cwd.clone(), extra.clone()])
            .expect("create project");

        let outcome = align_session_keychain(
            "code-1",
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align");
        assert!(outcome.applied);
        assert_eq!(outcome.roots, vec![cwd.clone(), extra.clone()]);
        assert_eq!(
            agents.session_workspace_roots("code-1"),
            vec![cwd.clone(), extra.clone()],
            "index record replaced"
        );
        // The authoritative sidecar is rewritten in sync (native code
        // sessions recover from it after the auxiliary index is lost; a
        // missed write would revive the old value).
        let sidecar_path = agents_dir
            .join("sessions")
            .join("code-1")
            .join("code-session.json");
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&sidecar_path).expect("code-session sidecar"))
                .expect("parse sidecar");
        let roots = raw["workspace_roots"].as_array().expect("roots array");
        assert_eq!(roots.len(), 2, "sidecar snapshot dual-written: {raw}");
        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&extra);
        let _ = std::fs::remove_dir_all(&agents_dir);
    }

    /// Ok(false) is no longer swallowed: when the binding store writes
    /// nothing (sidecar unreadable), report applied=false /
    /// reason=write_skipped, and the command layer skips the live-engine push
    /// and the session:list_changed event accordingly (review #484 B3-2).
    #[test]
    fn align_reports_write_skipped_when_store_declines() {
        let (sessions, _g) = isolated_home_session_store();
        let project_root = unique_dir("skip-proj");
        let extra = unique_dir("skip-extra");
        std::fs::create_dir_all(&project_root).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        let store = project_store_in(&unique_dir("skip-store"));
        store
            .create_project("p".to_string(), vec![project_root.clone(), extra.clone()])
            .expect("create project");
        let session_id =
            create_plain_bound_session(&sessions, &project_root, vec![project_root.clone()]);
        // The binding path is already in the in-memory cache; corrupting the
        // on-disk sidecar makes the write side's read fail with Ok(false),
        // while the entry's binding-existence check still hits the cache.
        let sidecar_path = crate::platform::paths::sessions_root()
            .join(&session_id)
            .join("workspace-binding.json");
        std::fs::write(&sidecar_path, "not json").expect("corrupt sidecar");
        let agents = SessionAgentStore::for_test(unique_dir("skip-agents").join("agents.json"));

        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align");
        assert!(
            !outcome.applied,
            "must not claim applied when nothing was written"
        );
        assert_eq!(outcome.reason.as_deref(), Some("write_skipped"));
        let _ = std::fs::remove_dir_all(&project_root);
        let _ = std::fs::remove_dir_all(&extra);
    }

    /// AlignOutcome wire shape: reason only appears when applied=false
    /// (skip_serializing_if); no reason key when applied. live_push_failed
    /// rides the same honesty contract (review #484 round-9 N2): absent when
    /// false, present and true when the live-engine push failed.
    #[test]
    fn align_outcome_wire_shape_is_stable() {
        let applied = serde_json::to_value(AlignOutcome {
            session_id: "s1".to_string(),
            roots: vec![PathBuf::from("/a")],
            applied: true,
            reason: None,
            live_push_failed: false,
            sidecar_stale: false,
        })
        .expect("serialize");
        let object = applied.as_object().expect("object");
        for key in ["session_id", "roots", "applied"] {
            assert!(object.contains_key(key), "missing wire key {key}");
        }
        assert!(
            !object.contains_key("reason"),
            "reason only appears on failure"
        );
        assert!(
            !object.contains_key("live_push_failed"),
            "live_push_failed only appears when the push actually failed"
        );
        assert!(
            !object.contains_key("sidecar_stale"),
            "sidecar_stale only appears when the sidecar rewrite actually failed"
        );
        let push_failed = serde_json::to_value(AlignOutcome {
            session_id: "s1".to_string(),
            roots: vec![PathBuf::from("/a")],
            applied: true,
            reason: None,
            live_push_failed: true,
            sidecar_stale: false,
        })
        .expect("serialize");
        assert_eq!(push_failed["live_push_failed"], true);
        let stale_sidecar = serde_json::to_value(AlignOutcome {
            session_id: "s1".to_string(),
            roots: vec![PathBuf::from("/a")],
            applied: true,
            reason: None,
            live_push_failed: false,
            sidecar_stale: true,
        })
        .expect("serialize");
        assert_eq!(stale_sidecar["sidecar_stale"], true);
        let skipped = serde_json::to_value(AlignOutcome {
            session_id: "s1".to_string(),
            roots: Vec::new(),
            applied: false,
            reason: Some("no_change".to_string()),
            live_push_failed: false,
            sidecar_stale: false,
        })
        .expect("serialize");
        assert_eq!(skipped["reason"], "no_change");
    }

    /// B3-1: a no-op root edit whose payload spelling differs from the
    /// stored form (symlink spelling, same shape as macOS
    /// /var→/private/var) must not be misjudged as a removal — removed is
    /// computed from the normalized roots, and members are not hard-expelled.
    /// Directory symlinks on Windows need privileges; unix/macOS cover this
    /// (no cfg: the architecture guard bans platform conditional compilation
    /// outside the adapter layer).
    #[test]
    fn update_noop_roots_edit_via_symlink_does_not_expel() {
        if std::env::consts::OS == "windows" {
            return;
        }
        let (sessions, _g) = isolated_home_session_store();
        let base = unique_dir("symlink-base");
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let link = base.join("link");
        let status = std::process::Command::new("ln")
            .arg("-s")
            .arg(&real)
            .arg(&link)
            .status()
            .expect("spawn ln");
        assert!(status.success(), "ln -s must succeed on unix-likes");
        let canonical = real.canonicalize().unwrap();

        let store = project_store_in(&base.join("store"));
        let project = store
            .create_project("p".to_string(), vec![real.clone()])
            .expect("create project");
        assert_eq!(project.roots, vec![canonical.clone()]);
        let session_id = create_plain_bound_session(&sessions, &canonical, vec![canonical.clone()]);
        let agents = SessionAgentStore::for_test(base.join("agents").join("agents.json"));

        // The payload uses the symlink spelling: after normalization it lands
        // back on the stored form and removed is empty.
        let updated = replace_project_roots_and_expel(
            &store,
            &sessions,
            &agents,
            &project.id,
            None,
            vec![link.clone()],
        )
        .expect("no-op roots edit");
        assert_eq!(updated.roots, vec![canonical.clone()]);
        assert_eq!(
            store.assignment_of(&session_id),
            None,
            "a no-op edit must not write move-out entries (a misjudged removal would hard-expel auto members)"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    /// B3-2/B3-3: on root removal, auto members from both binding stores are
    /// written as explicit move-outs in the same transaction; a retry
    /// (removed already empty) is idempotent and overturns nothing.
    #[test]
    fn update_expels_members_from_both_binding_stores_atomically() {
        let (sessions, _g) = isolated_home_session_store();
        let root_a = unique_dir("expel-a");
        let root_b = unique_dir("expel-b");
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        // Display (canonical) fixture spelling: the removed-root enumeration
        // is a folded-key prefix match against the stored (canonical) roots,
        // so a raw temp spelling would not be found under the removed root on
        // hosts whose temp path folds differently (8.3 short names on Windows
        // runners, symlinked /var on macOS).
        let root_a = canonical_form(&root_a);
        let root_b = canonical_form(&root_b);
        let agents_dir = unique_dir("expel-agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        agents
            .bind_code_native_session(
                "code-under-a",
                CodexWorkspaceKind::Project,
                Some(root_a.clone()),
                vec![root_a.clone()],
            )
            .expect("bind code session");
        // The merged base's owner gate (review #463 round-15 SF-B) filters
        // ownerless index records out of every candidate scan, so this
        // PR-era fixture must register a live owner marker (the flat
        // `{sessions}/{id}.json` file the gate stats) like the store tests'
        // touch_owner_record helper does.
        let owner_marker = agents_dir.join("sessions").join("code-under-a.json");
        std::fs::create_dir_all(owner_marker.parent().unwrap()).unwrap();
        std::fs::write(&owner_marker, b"{}").unwrap();
        let plain_id = create_plain_bound_session(&sessions, &root_a, vec![root_a.clone()]);

        let store = project_store_in(&unique_dir("expel-store"));
        let project = store
            .create_project("p".to_string(), vec![root_a.clone(), root_b.clone()])
            .expect("create project");

        let updated = replace_project_roots_and_expel(
            &store,
            &sessions,
            &agents,
            &project.id,
            None,
            vec![root_b.clone()],
        )
        .expect("replace roots");
        assert_eq!(updated.roots, vec![root_b.clone()]);
        for id in [&plain_id, "code-under-a"] {
            assert_eq!(
                store.assignment_of(id),
                Some(None),
                "{id} should be written as an explicit move-out"
            );
        }
        // Retry: removed recomputes as empty, no expel in the transaction,
        // existing move-out entries untouched.
        let again = replace_project_roots_and_expel(
            &store,
            &sessions,
            &agents,
            &project.id,
            None,
            vec![root_b.clone()],
        )
        .expect("retry");
        assert_eq!(again.roots, vec![root_b.clone()]);
        assert_eq!(store.assignment_of(&plain_id), Some(None));
        let _ = std::fs::remove_dir_all(&root_a);
        let _ = std::fs::remove_dir_all(&root_b);
        let _ = std::fs::remove_dir_all(&agents_dir);
    }

    /// Round-6: a *narrowing* edit (old `[A]` → new `[A/sub]`) must not expel
    /// the members that still live under the surviving new root — the explicit
    /// move-out is the user's tier-① declaration, not a side effect of a root
    /// set edit — while members outside the narrowed territory are still
    /// expelled.
    #[test]
    fn update_narrowing_edit_keeps_members_under_the_new_root() {
        let (sessions, _g) = isolated_home_session_store();
        let root_a = unique_dir("narrow-a");
        let nested = root_a.join("sub");
        let other = root_a.join("other");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        // Display (canonical) fixture spelling, same convention as the expel
        // test above: both the removed-root prefix enumeration and the
        // covered-by-new-roots check match in the folded-key domain, so the
        // fixture binds the same form the store persists.
        let root_a = canonical_form(&root_a);
        let nested = canonical_form(&nested);
        let other = canonical_form(&other);
        let agents_dir = unique_dir("narrow-agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        // Bound directly at the nested directory: still inside the project's
        // territory after the narrowing.
        let keep_id = create_plain_bound_session(&sessions, &nested, vec![nested.clone()]);
        // Bound under A but outside the narrowed root: must be expelled.
        let expel_id = create_plain_bound_session(&sessions, &other, vec![other.clone()]);

        let store = project_store_in(&unique_dir("narrow-store"));
        let project = store
            .create_project("p".to_string(), vec![root_a.clone()])
            .expect("create project");

        let updated = replace_project_roots_and_expel(
            &store,
            &sessions,
            &agents,
            &project.id,
            None,
            vec![nested.clone()],
        )
        .expect("narrowing roots edit");
        assert_eq!(updated.roots.len(), 1);
        assert_eq!(
            store.assignment_of(&keep_id),
            None,
            "a member still under the surviving new root must not be written as an explicit move-out"
        );
        assert_eq!(
            store.assignment_of(&expel_id),
            Some(None),
            "a member outside the narrowed root must still be expelled"
        );
        let _ = std::fs::remove_dir_all(&root_a);
        let _ = std::fs::remove_dir_all(&agents_dir);
    }

    /// Round-6 wire-shape lock: roots carry per-root availability (blueprint
    /// §4). The manage panel and the sidebar's unavailable-root badges read
    /// this field; the wire previously lacked it, so every healthy folder
    /// rendered "unavailable" (review #484 round-6 blocker).
    #[test]
    fn project_root_wire_shape_reports_availability() {
        let existing = unique_dir("avail-root");
        std::fs::create_dir_all(&existing).unwrap();
        let missing = unique_dir("avail-missing");

        let store = project_store_in(&unique_dir("avail-store"));
        let project = store
            .create_project("p".to_string(), vec![existing.clone(), missing.clone()])
            .expect("create project (a missing dir is soft-kept)");
        let item = ProjectListItem::from_project(&project, 0);
        let value = serde_json::to_value(&item).expect("serialize ProjectListItem");
        let roots = value["roots"].as_array().expect("roots array");
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0]["available"], serde_json::json!(true));
        assert_eq!(roots[1]["available"], serde_json::json!(false));
        let _ = std::fs::remove_dir_all(&existing);
    }

    /// Wire-shape lock (review #463 round-14 R3): the sidebar's
    /// unavailableRoots filter (main.jsx) reads exactly the `available`
    /// field — without it, undefined classifies every healthy root as
    /// unavailable and the badge renders unconditionally. Pins the field's
    /// presence and its is_dir semantics.
    #[test]
    fn project_root_status_wire_carries_available() {
        let unique = format!("pinvou3-root-status-{}", std::process::id());
        let existing = std::env::temp_dir().join(&unique);
        std::fs::create_dir_all(&existing).expect("create existing root");
        let missing = std::env::temp_dir().join(format!("{unique}-missing"));
        let project = Project {
            id: "p1".to_string(),
            name: "P1".to_string(),
            roots: vec![existing.clone(), missing],
            position: 0,
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            origin: None,
            last_primary_root: None,
        };
        let item = ProjectListItem::from_project(&project, 0);
        let value = serde_json::to_value(&item).expect("serialize ProjectListItem");
        let roots = value["roots"].as_array().expect("roots serialize as array");
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0]["available"], serde_json::json!(true));
        assert_eq!(roots[1]["available"], serde_json::json!(false));

        let _ = std::fs::remove_dir_all(&existing);
    }

    #[test]
    fn move_session_outcome_wire_keys_are_stable() {
        let value = serde_json::to_value(MoveSessionOutcome {
            project_id: Some("p1".to_string()),
            added_root: None,
        })
        .expect("serialize MoveSessionOutcome");
        let object = value.as_object().expect("outcome serializes as an object");
        assert!(object.contains_key("project_id"));
        assert!(object.contains_key("added_root"));
    }

    #[test]
    fn rebind_from_rejects_empty_and_root() {
        assert!(
            validate_rebind_from(Path::new("")).is_err(),
            "空串是全量重写"
        );
        // Platform roots (Unix `/`, Windows drive roots) have no parent and
        // must be rejected.
        let root = std::env::temp_dir()
            .canonicalize()
            .ok()
            .and_then(|p| p.ancestors().last().map(|a| a.to_path_buf()))
            .expect("temp dir must have a root ancestor");
        assert!(
            validate_rebind_from(&root).is_err(),
            "文件系统根 {root:?} 配合 confirm-existing 是全量重安置"
        );
        let normal = std::env::temp_dir().join("pinvou3-rebind-from-check");
        assert!(validate_rebind_from(&normal).is_ok());
    }

    #[test]
    fn fold_lane_rescan_hits_adds_only_new_hits() {
        // Round-9 review minor 1: both lane rescans (the plain lane's
        // fence rescan and the codex lane's tail rescan) fold through this —
        // a session already listed (rewritten, or failed earlier) must not be
        // duplicated, so the tail rescan after the metadata loop is a pure
        // addition of newcomers.
        let mut final_stale = vec!["already-listed".to_string()];
        fold_lane_rescan_hits(
            vec![
                ("already-listed".to_string(), PathBuf::from("/from/a")),
                ("newcomer".to_string(), PathBuf::from("/from/b")),
            ],
            &mut final_stale,
        );
        assert_eq!(
            final_stale,
            vec!["already-listed".to_string(), "newcomer".to_string()]
        );
        // Idempotent: a second fold of the same scan pushes nothing.
        fold_lane_rescan_hits(
            vec![("newcomer".to_string(), PathBuf::from("/from/b"))],
            &mut final_stale,
        );
        assert_eq!(final_stale.len(), 2);
    }

    #[test]
    fn rebind_from_rejects_relative_paths() {
        // review #463 minor: a relative `from` diverges the storage lanes
        // (the projects lane absolutizes it through ancestor resolution, the
        // codex lane folds it raw), so the entry rejects it outright.
        assert!(validate_rebind_from(Path::new("relative/dir")).is_err());
        assert!(validate_rebind_from(Path::new("./also-relative")).is_err());
    }

    #[test]
    fn metadata_rebind_targets_dedupes_late_arms_against_full_snapshot() {
        // Round-8 finding 1 + M1: the snapshot already contains every binding
        // under `from` visible before the rewrites; the codex and plain arms
        // contribute ONLY entries the snapshot never contained. Deduping the
        // plain arm against the codex rebound set (structurally blind to
        // plain chats) would double-report every pure plain chat, and
        // dropping the codex arm entirely would lose the rewritten newcomer
        // (metadata never synced, id never reported).
        let affected = vec![
            ("code".to_string(), PathBuf::from("/from")),
            ("plain-in-snapshot".to_string(), PathBuf::from("/from/sub")),
        ];
        let codex_rebound = vec![
            // Created+bound between the snapshot and the codex rewrite (M1):
            // absent from the snapshot, joins with its translated path.
            ("codex-newcomer".to_string(), PathBuf::from("/from/deep")),
            // Snapshot member the codex lane rewrote: must NOT repeat.
            ("code".to_string(), PathBuf::from("/from")),
        ];
        let plain_rebound = vec![
            // Already in the snapshot: must NOT repeat (would double-report).
            ("plain-in-snapshot".to_string(), PathBuf::from("/to/sub")),
            // Created+bound during the run: absent from the snapshot, joins.
            ("midrun".to_string(), PathBuf::from("/to/midrun")),
            // Already contributed by the codex arm: the later arm must not
            // repeat it either.
            ("codex-newcomer".to_string(), PathBuf::from("/to/deep")),
        ];
        let targets = metadata_rebind_targets(&affected, &codex_rebound, &plain_rebound);
        let ids: Vec<&str> = targets.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["code", "plain-in-snapshot", "codex-newcomer", "midrun"]
        );
        // The snapshot's own path wins for duplicated ids: the loop's
        // rebind_target_path translates it, while a rebound arm's value is
        // already the `to` path (as-is arm) — keeping the snapshot entry
        // preserves the retry semantics documented for the snapshot.
        assert_eq!(
            targets.iter().find(|(id, _)| id == "plain-in-snapshot"),
            Some(&("plain-in-snapshot".to_string(), PathBuf::from("/from/sub"))),
        );
        // The codex newcomer keeps its pre-rewrite path so the loop's
        // rebind_target_path translates it (or passes it through as-is when
        // the lane already recorded the translated form).
        assert_eq!(
            targets.iter().find(|(id, _)| id == "codex-newcomer"),
            Some(&("codex-newcomer".to_string(), PathBuf::from("/from/deep"))),
        );
    }

    #[test]
    fn stranded_index_detection_admits_only_disagreeing_hits() {
        // review #463 round-10 Major 1 + round-11 B3: a to-lane hit whose
        // index record disagrees with the scan-surfaced (sidecar-
        // authoritative) path is a strand, whether or not it was admitted
        // into `affected` — a metadata-healthy strand (metadata == path,
        // never in `affected`) used to escape the repair and report full
        // success forever. Agreeing records and non-candidate records (index
        // returns None) must not be re-keyed.
        let to = PathBuf::from("/vault/beta");
        let stranded = PathBuf::from("/vault/beta/deep");
        let hits = vec![
            ("stranded".to_string(), stranded.clone()),
            ("agreeing".to_string(), to.clone()),
            ("not-code".to_string(), to.clone()),
            ("healthy".to_string(), to.clone()),
            ("metadata-synced-strand".to_string(), to.clone()),
            ("lane-moved".to_string(), to.clone()),
        ];
        let index_of = |id: &str| -> Option<PathBuf> {
            match id {
                // The strand: index at the vanished intermediate target.
                "stranded" => Some(PathBuf::from("/gone/intermediate")),
                "agreeing" => Some(to.clone()),
                // An ACP/plain record: code_project_workspace returns None.
                "not-code" => None,
                // round-11 B3: metadata already synced (never in `affected`),
                // the index still disagrees — must be repaired.
                "metadata-synced-strand" => Some(PathBuf::from("/gone/intermediate")),
                // round-12 M1: moved by this run's lane — the index now agrees
                // with the live path but disagrees with the stale capture;
                // excluded so the repair cannot resurrect it.
                "lane-moved" => Some(PathBuf::from("/gone/intermediate")),
                _ => None,
            }
        };
        // round-12 M1: a hit this run's own codex lane just moved is
        // excluded — its surfaced path is a stale scan-time capture, and
        // "repairing" it re-keys the index onto the vanished path.
        let no_sidecar = |_: &str| -> Option<PathBuf> { None };
        let detected = detect_stranded_index_records(
            &hits,
            &["lane-moved".to_string()],
            &[],
            index_of,
            no_sidecar,
        );
        assert_eq!(
            detected,
            vec![
                ("stranded".to_string(), stranded),
                ("metadata-synced-strand".to_string(), to),
            ],
            "every disagreeing to-lane hit is repaired, affected membership irrelevant"
        );
    }

    #[test]
    fn stranded_index_detection_folds_spelling_differences() {
        // review #463 round-13: the detector compares folded platform
        // identity keys, not raw strings. On Windows the raw compare read a
        // case-spelling difference between the index record and the surfaced
        // sidecar path (`C:\P\A` vs `c:\p\a`) as a disagreement and re-keyed
        // spuriously; the key fold makes spelling noise a non-strand on every
        // platform (the POSIX key is the path itself, so the case-fold arm is
        // exercised by the Windows adapter's own tests). A genuinely
        // different path must still be detected.
        let hits = vec![("s".to_string(), PathBuf::from("/vault/beta"))];
        let trailing_sep = |_: &str| -> Option<PathBuf> { Some(PathBuf::from("/vault/beta/")) };
        let no_sidecar = |_: &str| -> Option<PathBuf> { None };
        assert!(
            detect_stranded_index_records(&hits, &[], &[], trailing_sep, no_sidecar).is_empty(),
            "a spelling-only difference is the same directory, not a strand"
        );
        let genuinely_different =
            |_: &str| -> Option<PathBuf> { Some(PathBuf::from("/gone/intermediate")) };
        assert_eq!(
            detect_stranded_index_records(&hits, &[], &[], genuinely_different, no_sidecar),
            vec![("s".to_string(), PathBuf::from("/vault/beta"))],
            "a real disagreement is still re-keyed onto the surfaced path"
        );
    }

    /// Round-15 SF-D second half: the detector's call site must pass the
    /// SIDECAR accessor — swapping it for code_project_workspace is verbatim
    /// the round-14 R1 bug, and every detector test injects hand-written
    /// closures, so only a wiring probe sees the swap.
    ///
    /// Round-18 MAJOR-1 rebuilt: the probe now runs against
    /// [`production_source`] — production text only — and pins the accessor
    /// ORDER, not mere presence, so the R1 swap fails red.
    #[test]
    fn stranded_detection_is_wired_to_the_sidecar_accessor() {
        let window = production_source();
        let start = window
            .find("detect_stranded_index_records(")
            .expect("the production detector call site must exist");
        let call = window_upto(window, start, 700);
        let index_at = call
            .find("code_project_workspace")
            .expect("the index accessor must feed the detector");
        let sidecar_at = call
            .find("code_sidecar_workspace")
            .expect("the detector must compare the index against the SIDECAR (R1)");
        assert!(
            index_at < sidecar_at,
            "the sidecar accessor must be the later (authority) argument"
        );
        let stale_at = call
            .find("&prefix_outcome.sidecar_final_stale")
            .expect("the finally-stale exclusion must be wired into the detector");
        assert!(stale_at < index_at, "the exclusion precedes the accessors");
    }

    /// Production-source window for the wiring probes (review #463 round-18
    /// MAJOR-1): everything before the test module. `include_str!` embeds the
    /// WHOLE file, so an unanchored `find` matched the probe's own argument
    /// literal and the window then contained the probe's own assertion
    /// strings — the earlier versions of these two probes could never fail
    /// (the round-12 phantom-pin class). Cutting at `#[cfg(test)]` makes the
    /// window provably production text; an anchor that exists only in the
    /// tests now fails with the expect message instead of self-matching.
    /// Char-boundary-safe production window (round-29 CI follow-up): a
    /// fixed byte-length slice lands inside a multibyte comment whenever
    /// preceding edits shift offsets — `&str` slicing then panics on a
    /// non-boundary index. Snap the end down to the nearest boundary.
    fn window_upto(src: &str, start: usize, len: usize) -> &str {
        let mut end = (start + len).min(src.len());
        while !src.is_char_boundary(end) {
            end -= 1;
        }
        &src[start..end]
    }

    fn production_source() -> &'static str {
        let src = include_str!("projects.rs");
        let tests = src
            .find("#[cfg(test)]")
            .expect("the test module marker must exist");
        &src[..tests]
    }

    /// Round-24 MAJOR 1: the metadata loop's post-write ghost gate over a
    /// REAL store. The serialized user delete (store.delete holds
    /// `scheduled_mutation`) purges the binding artifacts together with the
    /// record, so a mid-run ghost classifies Skip — never Rebound, never a
    /// blanket failed — and the orphan-sidecar shapes keep the round-11 B4
    /// report semantics at every gate call site (parity with the loop head,
    /// single-sourced through the helper).
    #[test]
    fn metadata_loop_ghost_gate_classifies_over_real_store() {
        let (_lock, _env) = crate::platform::test_support::locked_env(&["PINVOU3_HOME"]);
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-ghost-gate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock after epoch")
                .as_nanos()
        ));
        // SAFETY: platform::test_support ENV_LOCK is held for the whole test
        // by the guard above.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");

        let from = tmp.join("ghost-from");
        std::fs::create_dir_all(&from).expect("create from");
        let to = tmp.join("ghost-to");
        std::fs::create_dir_all(&to).expect("create to");
        let prefix_outcome = RebindWorkspacePrefixOutcome::default();

        // A plain-bound session whose binding a lane of this run moved.
        let moved = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create moved");
        let moved_id = moved.metadata.id.clone();
        store
            .bind_session_workspace(&moved_id, from.clone())
            .expect("bind moved under from");
        let plain_rebind = RebindBindingsOutcome {
            rebound: vec![(moved_id.clone(), to.clone())],
            failed_session_ids: Vec::new(),
        };

        // A live record: the gate is transparent.
        assert_eq!(
            absent_record_outcome_if_ghost(&store, &moved_id, &[], &prefix_outcome, &plain_rebind,),
            None,
            "a live record must never be ghost-classified",
        );

        // The serialized user delete: the record and the binding artifacts
        // (cache entry + sidecar) go together — the ghost is Skip even
        // though this run moved its binding. Claiming it rebound (or
        // blanket-failing it) would violate the report contract the gate
        // exists to keep.
        store.delete(&moved_id).expect("serialized delete");
        assert!(store.durable_session_record_is_absent(&moved_id));
        assert!(
            !store.workspace_binding_artifacts_exist(&moved_id),
            "the delete must purge the binding artifacts the Skip relies on",
        );
        assert_eq!(
            absent_record_outcome_if_ghost(
                &store,
                &moved_id,
                std::slice::from_ref(&moved_id),
                &prefix_outcome,
                &plain_rebind,
            ),
            Some(AbsentRecordOutcome::Skip),
            "a mid-run delete must classify Skip, never rebound and never a dead failed",
        );

        // Orphan-sidecar shape: the record is dropped WITHOUT the delete
        // path (no artifact purge), so cache + sidecar survive — the
        // round-11 B4 semantics must hold at every gate call site too.
        let orphan = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create orphan");
        let orphan_id = orphan.metadata.id.clone();
        store
            .bind_session_workspace(&orphan_id, from.clone())
            .expect("bind orphan under from");
        let record_path = store
            .manager
            .sessions_dir()
            .join(format!("{orphan_id}.json"));
        std::fs::remove_file(&record_path).expect("drop the record only");
        assert!(store.durable_session_record_is_absent(&orphan_id));
        assert!(
            store.workspace_binding_artifacts_exist(&orphan_id),
            "cache + sidecar survive the manual record drop",
        );
        let moved_orphan = RebindBindingsOutcome {
            rebound: vec![(orphan_id.clone(), to.clone())],
            failed_session_ids: Vec::new(),
        };
        assert_eq!(
            absent_record_outcome_if_ghost(&store, &orphan_id, &[], &prefix_outcome, &moved_orphan,),
            Some(AbsentRecordOutcome::Rebound),
            "a moved-this-run orphan with live artifacts stays reportable",
        );
        assert_eq!(
            absent_record_outcome_if_ghost(
                &store,
                &orphan_id,
                std::slice::from_ref(&orphan_id),
                &prefix_outcome,
                &moved_orphan,
            ),
            Some(AbsentRecordOutcome::Failed),
            "stale wins over moved (round-11 B4)",
        );
        assert_eq!(
            absent_record_outcome_if_ghost(
                &store,
                &orphan_id,
                &[],
                &prefix_outcome,
                &RebindBindingsOutcome::default(),
            ),
            Some(AbsentRecordOutcome::Skip),
            "an orphan this run did nothing for stays silent",
        );

        // Round-24 minor 21: the codex lane records its moves in
        // `prefix_outcome.affected` (the plain lane's in `plain_rebind
        // .rebound`, covered above) — drive that disjunct too, so deleting
        // it reverts the classification to Skip and fails here.
        let mut codex_outcome = RebindWorkspacePrefixOutcome::default();
        codex_outcome.affected.push((orphan_id.clone(), to.clone()));
        assert_eq!(
            absent_record_outcome_if_ghost(
                &store,
                &orphan_id,
                &[],
                &codex_outcome,
                &RebindBindingsOutcome::default(),
            ),
            Some(AbsentRecordOutcome::Rebound),
            "a codex-lane-moved orphan with live artifacts stays reportable through the affected disjunct",
        );

        let _ = std::fs::remove_dir_all(&from);
        let _ = std::fs::remove_dir_all(&to);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Round-24 MAJOR 1 / minor 8: the metadata loop must WIRE the ghost
    /// gate at the load-bearing points — between the set_workspace save and
    /// the rebound push (a delete landing after the save must not be claimed
    /// as rebound), and in both write error arms before the blanket failed
    /// push (a NotFound load is a mid-run delete, not a failed translate).
    /// Source-level like the other command-layer probes: the command needs a
    /// live AppHandle + four managed states to drive at runtime.
    /// Round-24 minor 9: producer-side serde pin for RebindWorkspaceReport.
    /// The dialog reads the snake_case wire fields; a future `rename_all =
    /// "camelCase"` would turn a partial failure into a false "up to date"
    /// toast with every suite green. The badge and event lanes have pins;
    /// this mirrors one for the report struct itself.
    #[test]
    fn rebind_workspace_report_serializes_snake_case_wire_fields() {
        let report = RebindWorkspaceReport {
            rebound_session_ids: vec!["s1".to_string()],
            failed_session_ids: vec!["s2".to_string()],
            affected_project_ids: vec!["prj-1".to_string()],
            post_busy_session_ids: vec!["s3".to_string()],
        };
        let payload = serde_json::to_value(&report).expect("the report must serialize");
        let object = payload
            .as_object()
            .expect("the report must serialize to a JSON object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "affected_project_ids",
                "failed_session_ids",
                "post_busy_session_ids",
                "rebound_session_ids",
            ],
            "the report's wire field names drifted — the dialog reads snake_case",
        );
    }

    /// Round-26 MAJOR-1: the pre-sync metadata load must be keyed on the
    /// ACTUAL condition — the metadata sitting behind the binding the scan
    /// admitted (folded identity compare) — and must fire for every admitted
    /// session, not only on the repair arm; a run-global-only translation
    /// would claim Rebound over stranded A-era artifact/acp-state paths.
    /// Source-level like the other command-layer probes. Mutation: deleting
    /// the `metadata_behind_binding` disjunct (restoring the repair-arm-only
    /// load) fails the first assert.
    #[test]
    fn metadata_loop_loads_pre_sync_from_for_metadata_behind_binding() {
        let src = production_source();
        let some_arm = src
            .find("Round-26 MAJOR-1: the repair arm is not the only")
            .expect("the pre-sync load comment must exist in the Some arm");
        let tail = &src[some_arm..];
        let behind_gate = tail
            .find("metadata_behind_binding(&pre_sync, bound_path)")
            .expect("the per-session from must key on metadata-behind-binding");
        let repair_gate = tail
            .find("repaired_target.is_some()")
            .expect("the repair arm must keep its load");
        assert!(
            behind_gate < repair_gate,
            "the metadata-behind-binding condition must precede the repair-arm fallback"
        );
        let set_ws = src
            .find("sessions.set_workspace(session_id, new_path.clone())")
            .expect("set_workspace must exist");
        assert!(
            set_ws > some_arm,
            "the pre-sync load must run before set_workspace overwrites the metadata"
        );
        // The pure decision helper: folded identity compare.
        assert!(metadata_behind_binding(
            std::path::Path::new("/data/A"),
            std::path::Path::new("/data/B"),
        ));
        assert!(!metadata_behind_binding(
            std::path::Path::new("/data/A/"),
            std::path::Path::new("/data/A"),
        ));
        // Case-only drift folds to the same directory on Windows (the
        // platform identity-key implementation owns that behavior; not
        // asserted here to keep the file free of target-cfg exceptions).
    }

    /// Review round P2 (approval memory vs directory rebind): a true
    /// working-directory identity switch must drop the session's grant AND
    /// denial memory — the session id survives the rebind, the host-side
    /// cache keys on the session id alone, and the engine's normal-call
    /// approval keys are operation-scoped (only delegated child calls carry
    /// the `@root` binding), so a pre-rebind decision would otherwise answer
    /// a matching request executed under the moved directory. Driven through
    /// the production publication fence (`commit_rebind_publication`, the
    /// single identity boundary of review zhuowp 5780927743) with a no-op
    /// binding publish standing in for the storage passes. Mutation
    /// (negative-first): no-op'ing the clear inside the fence fails the
    /// first two asserts.
    #[test]
    fn rebind_identity_switch_clears_session_approval_memory() {
        use crate::features::assistant::pending_approvals as approvals;
        // Registry + generation are process-global: serialize against this
        // module's own probes (same lock, round-13 review).
        let _registry = approvals::test_registry_lock_for_sibling_tests();
        let rebound: Vec<String> = vec!["approval-rebind-switch".to_string()];
        approvals::clear_session("approval-rebind-switch");
        approvals::clear_session("approval-rebind-bystander");
        approvals::remember_grant("approval-rebind-switch", "shell:11:cargo build", None);
        approvals::remember_denial("approval-rebind-switch", "shell:29:rm -rf /tmp/x", None);
        approvals::remember_grant("approval-rebind-bystander", "shell:11:cargo build", None);
        assert!(approvals::session_granted(
            "approval-rebind-switch",
            "shell:11:cargo build"
        ));
        assert!(approvals::session_denied(
            "approval-rebind-switch",
            "shell:29:rm -rf /tmp/x"
        ));
        assert!(approvals::session_granted(
            "approval-rebind-bystander",
            "shell:11:cargo build"
        ));

        // The binding passes moved these sessions across directories: both
        // faces of the session-level memory must go for every rebound id,
        // and ONLY those (fail-safe: re-prompting is cheap, a stale silent
        // approval is not; other sessions' shares stay untouched).
        approvals::commit_rebind_publication(|| (), |_| rebound.clone());
        assert!(
            !approvals::session_granted("approval-rebind-switch", "shell:11:cargo build"),
            "a pre-rebind grant must not satisfy a matching post-rebind request"
        );
        assert!(
            !approvals::session_denied("approval-rebind-switch", "shell:29:rm -rf /tmp/x"),
            "a pre-rebind denial must not suppress a matching post-rebind request"
        );
        assert!(
            approvals::session_granted("approval-rebind-bystander", "shell:11:cargo build"),
            "untouched sessions keep their shares"
        );
        // Identity switch = generation boundary (review 5764675531): the
        // moved session's workspace generation advanced at the same commit
        // point, so a late old-era (None) decision write is rejected even
        // though the grant set was already cleared.
        assert_eq!(
            approvals::workspace_generation("approval-rebind-switch"),
            Some(1),
            "the binding commit must advance the moved session's workspace generation"
        );
        assert!(
            !approvals::remember_grant("approval-rebind-switch", "shell:11:cargo build", None),
            "a late old-era (None) decision write must be rejected after the advance"
        );
        assert!(
            approvals::workspace_generation("approval-rebind-bystander").is_none(),
            "sessions outside the moved set must not advance"
        );
        approvals::clear_session("approval-rebind-switch");
        approvals::clear_session("approval-rebind-bystander");
    }

    /// Scoping control for the same P2: a session whose binding did NOT move
    /// this run is simply not in the rebound set, so the fence never touches
    /// it — the same-directory keep semantics now live in the run gate
    /// (alias-equal from→to early-returns before the binding passes) plus set
    /// membership, not in a per-call identity compare.
    #[test]
    fn rebind_same_directory_commit_keeps_session_approval_memory() {
        use crate::features::assistant::pending_approvals as approvals;
        let _registry = approvals::test_registry_lock_for_sibling_tests();
        approvals::clear_session("approval-rebind-same-dir");
        approvals::remember_grant("approval-rebind-same-dir", "shell:11:cargo build", None);
        approvals::remember_denial("approval-rebind-same-dir", "shell:29:rm -rf /tmp/x", None);

        // The session is not in the moved set: nothing clears it.
        approvals::commit_rebind_publication(|| (), |_| Vec::new());
        assert!(approvals::session_granted(
            "approval-rebind-same-dir",
            "shell:11:cargo build"
        ));
        assert!(approvals::session_denied(
            "approval-rebind-same-dir",
            "shell:29:rm -rf /tmp/x"
        ));
        // Same-directory keep semantics extend to the generation: a session
        // not in the moved set never advances (review 5764675531), so its
        // no-generation decisions keep comparing equal.
        assert!(
            approvals::workspace_generation("approval-rebind-same-dir").is_none(),
            "an unmoved session must not advance its workspace generation"
        );
        approvals::clear_session("approval-rebind-same-dir");
    }

    /// Wiring pin for the same P2 (round-8 R8-2, single identity boundary
    /// per zhuowp 5780927743): BOTH binding publishes must ride the
    /// approval-store publication fence (`commit_rebind_publication`) at the
    /// BINDING-MOVE commit point — before the metadata loop — and the old
    /// metadata-success-gated clear must be gone (it skipped every failure
    /// arm and the unreadable-pre-sync branch, leaving stale pre-rebind
    /// decisions live under the new directory). Source-level like the other
    /// command-layer probes. Mutation: unwrapping either publish from its
    /// fence (or moving it after set_workspace) fails the ordering asserts;
    /// deleting a fence call fails the find.
    #[test]
    fn rebind_clears_approval_memory_at_the_binding_commit_point() {
        let src = production_source();
        let codex_lane = src
            .find("let prefix_outcome = super::settings::join_blocking(\"rebind_workspace_root\", move || {")
            .expect("the codex join_blocking lane must exist");
        let codex_fence = src
            .find("pending_approvals::commit_rebind_publication(")
            .expect("the codex binding publish must be fenced");
        let plain_fence = src
            .find("let plain_rebind = super::settings::join_blocking(\"rebind_workspace_root_plain\", move || {")
            .expect("the plain binding publish must be fenced too");
        // Round CR 5798123981: a third production fence now exists — the
        // recovery repair (stranded-index re-key) rides the same boundary;
        // its wiring is pinned separately by
        // stranded_repair_publish_rides_the_authority_retirement_fence, so
        // this pin re-anchors the plain fence on its own lane instead of
        // "last fence in the file", which the repair fence displaced.
        let codex_publish = src
            .find("agents.rebind_workspace_prefix(&from_for_agents")
            .expect("the codex publish must stay inside its fence closure");
        let plain_publish = src
            .find("|| plain_store.apply_rebind_workspace_bindings(plain_plan)")
            .expect("the plain publish must stay inside its fence closure");
        let plain_rebind_let = src
            .find("let plain_rebind =")
            .expect("the plain fence result must bind plain_rebind");
        let set_ws = src
            .find("sessions.set_workspace(session_id, new_path.clone())")
            .expect("set_workspace must exist");
        assert!(
            codex_lane < codex_fence && codex_fence < codex_publish,
            "the codex binding publish must run inside the publication fence"
        );
        assert!(
            plain_rebind_let < plain_publish,
            "the plain publish must run inside the publication fence closure"
        );
        assert!(
            codex_fence < plain_fence && plain_fence < set_ws,
            "both moved populations must fence at the binding commit point, before any metadata step can fail"
        );
        let plain_affected = src[plain_fence..]
            .find("outcome.rebound.iter().map(|(sid, _)| sid.clone()).collect()")
            .expect("the plain fence must advance/clear the plain rebound set");
        let codex_affected = src[codex_fence..plain_fence]
            .find(
                "outcome\n                    .affected\n                    .iter()\n                    .map(|(sid, _)| sid.clone())\n                    .collect()",
            )
            .expect("the codex fence must advance/clear the codex affected set");
        assert!(
            codex_fence + codex_affected > codex_publish,
            "the codex fence must derive its moved set from the publish outcome"
        );
        assert!(
            plain_fence + plain_affected > plain_publish,
            "the plain fence must derive its moved set from the publish outcome"
        );
        assert!(
            !src.contains("clear_approval_memory_on_identity_switch("),
            "the metadata-success-gated clear must be gone (it skipped failure arms and pre-sync-unknown)"
        );
        assert!(
            !src.contains("let mut pre_sync_workspace"),
            "the pre-sync snapshot for the removed clear must be gone with it"
        );
        assert!(
            !src.contains("if let Some(previous_workspace) = &pre_sync_workspace {"),
            "the Ok-arm gate for the removed clear must be gone with it"
        );
        assert!(
            !src.contains("fn clear_approval_memory_for_rebound_sessions<"),
            "the two-step helper must be gone: publishes and their identity advance/clear share one fence"
        );
    }

    /// Wiring pin for the partial-publication P2 (review 5784078802): the
    /// codex prefix lane's typed failure must ride the publication fence —
    /// the fence derives the moved set from BOTH arms (the typed
    /// `RebindPrefixError` carries the durably published population, whose
    /// advance/clear runs inside the fence's critical section before the
    /// failure returns and the rebind gate unlocks), and the String mapping
    /// sits AFTER the fence so the error reaches the caller contract
    /// un-flattened. Source-level like the other command-layer probes.
    /// Mutation: re-broadening the lane error back into a blanket `map_err`
    /// on the publish closure fails the ordering assert (the typed
    /// population would be stripped before the fence sees it); deleting the
    /// typed Err arm of the moved-set match fails the finds.
    #[test]
    fn rebind_partial_failure_arm_invalidates_before_returning() {
        let src = production_source();
        let fence = src
            .find("pending_approvals::commit_rebind_publication(")
            .expect("the codex publish must ride the publication fence");
        let body = &src[fence..];
        let err_arm = body
            .find("Err(error) => error")
            .expect("the moved set must come from the typed error arm too");
        let downcast = err_arm
            + body[err_arm..]
                .find("downcast_ref::<crate::features::codex_acp::RebindPrefixError>()")
                .expect(
                    "the fence must downcast the typed error (plain anyhow failures clear nothing)",
                );
        let _published = err_arm
            + body[err_arm..]
                .find("published_affected")
                .expect("the typed error must contribute its published population to the fence");
        let string_map = body
            .find(".map_err(|e| format!(\"rebind_workspace_root: {e:#}\"))")
            .expect("the String mapping must exist for the caller contract");
        assert!(
            err_arm < downcast && downcast < string_map,
            "the typed error must reach the fence BEFORE the String flattening (the fence clears the published population inside its critical section)"
        );
        assert!(
            !src.contains("clear_approval_memory_for_published_rebind"),
            "the post-join downcast helper must stay gone: the fence clears inside its own critical section"
        );
        assert!(
            !src.contains("let prefix_join = tauri::async_runtime::spawn_blocking(move || {"),
            "the unfenced blocking join must not come back"
        );
    }

    /// Review 5784078802 (P2), production flow: S1 (matching index+sidecar
    /// under A) is moved and durably published, THEN S2's divergence-repair
    /// persist fails and the whole codex prefix call reports Err. The
    /// command layer runs the SAME publication fence as the success path —
    /// the fence invalidates exactly the published population carried by
    /// the typed error before the failure returns — asserting S1 cannot
    /// reuse the grant remembered under A (the grant must be gone and the
    /// generation advanced, so fresh startups resolve B unfenced), while S2
    /// (whose re-key rolled back, effective binding unchanged) keeps its
    /// shares. Mutation: dropping the typed Err arm of the fence's moved-set
    /// match (mapping every Err to an empty set, the pre-fix shape) reds the
    /// S1 grant/generation asserts below.
    #[test]
    fn rebind_partial_failure_invalidates_the_published_population() {
        use crate::features::assistant::pending_approvals as approvals;
        let _registry = approvals::test_registry_lock_for_sibling_tests();
        let base = unique_dir("partial-pub");
        for dir in ["from", "to", "elsewhere"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        let from = canonical_form(&base.join("from"));
        let to = canonical_form(&base.join("to"));
        let elsewhere = canonical_form(&base.join("elsewhere"));
        let agents_dir = base.join("agents");
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));

        // S1: matching index + sidecar at A — a normal rebind member whose
        // index move the first persist commits durably.
        agents
            .bind_code_native_session(
                "partial-pub-s1",
                CodexWorkspaceKind::Project,
                Some(from.clone()),
                vec![from.clone()],
            )
            .unwrap();
        // S2: index at T (outside A), sidecar stranded at A — the
        // divergence shape the repair pass re-keys onto B.
        agents
            .bind_code_native_session(
                "partial-pub-s2",
                CodexWorkspaceKind::Project,
                Some(elsewhere.clone()),
                vec![elsewhere.clone()],
            )
            .unwrap();
        let s2_sidecar = agents_dir.join("sessions").join("partial-pub-s2");
        std::fs::create_dir_all(&s2_sidecar).unwrap();
        std::fs::write(
            s2_sidecar.join("code-session.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 2,
                "workspace_kind": "project",
                "workspace_path": from.to_string_lossy(),
                "workspace_roots": [from.to_string_lossy()],
                "explicit_ancestor_roots": [],
            }))
            .unwrap(),
        )
        .unwrap();
        seed_agent_owner(&agents_dir, "partial-pub-s1");
        seed_agent_owner(&agents_dir, "partial-pub-s2");

        // Approval memory remembered under A: S1 holds a grant, S2 a
        // bystander share that must survive (its effective binding never
        // moved). Generations start unset, mirroring a pre-rebind session.
        approvals::clear_session("partial-pub-s1");
        approvals::clear_session("partial-pub-s2");
        approvals::remember_grant("partial-pub-s1", "shell:11:cargo build", None);
        approvals::remember_grant("partial-pub-s2", "shell:11:cargo test", None);
        assert!(approvals::session_granted(
            "partial-pub-s1",
            "shell:11:cargo build"
        ));
        assert!(approvals::session_granted(
            "partial-pub-s2",
            "shell:11:cargo test"
        ));

        // The index-pass persist (first) succeeds so S1's move to B is
        // durable; the divergence-repair persist (second) fails.
        agents.inject_persist_failure_after_skips(1);

        // The production error arm — the SAME wiring as the command's codex
        // lane: the typed result rides the publication fence, whose
        // advance/clear covers the published population carried by the
        // typed error INSIDE its critical section, before the failure
        // returns and the rebind gate unlocks.
        let published = crate::features::assistant::pending_approvals::commit_rebind_publication(
            || agents.rebind_workspace_prefix(&from, &to),
            |outcome| match outcome {
                Ok(outcome) => outcome
                    .affected
                    .iter()
                    .map(|(sid, _)| sid.clone())
                    .collect(),
                Err(error) => error
                    .downcast_ref::<crate::features::codex_acp::RebindPrefixError>()
                    .map(|typed| {
                        typed
                            .published_affected
                            .iter()
                            .map(|(sid, _)| sid.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
            },
        );
        published
            .err()
            .expect("the armed divergence-repair persist failure must fail the run");

        // S1's A-era grant must not survive the identity switch: cleared,
        // generation advanced, and a late old-era (None) write rejected.
        assert!(
            !approvals::session_granted("partial-pub-s1", "shell:11:cargo build"),
            "a grant remembered under A must not answer a request after S1 durably moved to B"
        );
        assert_eq!(
            approvals::workspace_generation("partial-pub-s1"),
            Some(1),
            "the published move must advance S1's workspace generation even on the failure arm"
        );
        assert!(
            !approvals::remember_grant("partial-pub-s1", "shell:11:cargo build", None),
            "a late old-era (None) grant write must be rejected after the advance"
        );
        // S2's re-key rolled back: its effective binding (the index, at T)
        // never moved, so its share stays and no generation advanced.
        assert!(
            approvals::session_granted("partial-pub-s2", "shell:11:cargo test"),
            "a session whose re-key rolled back keeps its shares — its effective binding is unchanged"
        );
        assert_eq!(
            approvals::workspace_generation("partial-pub-s2"),
            None,
            "a session excluded from the published population must not advance"
        );
        // The durable state matches what was invalidated: S1's index move
        // survived the error, S2's index stayed at T.
        assert_eq!(
            agents.get("partial-pub-s1").workspace_path.as_deref(),
            Some(to.as_path())
        );
        assert_eq!(
            agents.get("partial-pub-s2").workspace_path.as_deref(),
            Some(elsewhere.as_path())
        );

        approvals::clear_session("partial-pub-s1");
        approvals::clear_session("partial-pub-s2");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Review 5798123981 (P2), production flow: the recovery repair — the
    /// stranded-index re-key — is an effective workspace publication. The
    /// runtime resolver reads the index, so re-keying the stranded record
    /// onto the sidecar's target moves the session's effective execution
    /// directory from the stale intermediate target (`to`) to the repaired
    /// one (`to2`), and the same authority-retirement boundary as the normal
    /// binding lanes must fire: the grant remembered in the stranded era
    /// must not answer a request served at the repaired target. Driven
    /// through the publication fence exactly as the command wires it.
    /// Mutation: deriving an empty moved set (or skipping the fence's
    /// advance/clear) keeps the `to`-era grant and the unadvanced generation,
    /// reding the asserts below; unwrapping the production repair from its
    /// fence is owned by
    /// stranded_repair_publish_rides_the_authority_retirement_fence.
    #[test]
    fn stranded_repair_publication_retires_previous_workspace_authority() {
        use crate::features::assistant::pending_approvals as approvals;
        let base = unique_dir("stranded-repair");
        for dir in ["to", "to2"] {
            std::fs::create_dir_all(base.join(dir)).unwrap();
        }
        let to = canonical_form(&base.join("to"));
        let to2 = canonical_form(&base.join("to2"));
        let agents_dir = base.join("agents");
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));

        // The strand shape, constructed directly (same as the store-level
        // recovery test): index record at the stale intermediate target `to`
        // — what the resolver serves during the strand — and the sidecar at
        // the real target `to2`. Persisted, mirroring the run-1/run-2
        // recovery history that strands the record between prefix scans.
        agents
            .bind_code_native_session(
                "stranded-repair-s1",
                CodexWorkspaceKind::Project,
                Some(to.clone()),
                vec![to.clone()],
            )
            .unwrap();
        seed_agent_owner(&agents_dir, "stranded-repair-s1");
        std::fs::write(
            agents_dir
                .join("sessions")
                .join("stranded-repair-s1")
                .join("code-session.json"),
            serde_json::to_vec_pretty(&serde_json::json!({
                "version": 2,
                "workspace_kind": "project",
                "workspace_path": to2.to_string_lossy(),
                "workspace_roots": [to2.to_string_lossy()],
                "explicit_ancestor_roots": [],
            }))
            .unwrap(),
        )
        .unwrap();

        // The stranded-era authority the CR posits: a grant (and its memory
        // companion) remembered while the session effectively served `to`,
        // with no generation recorded — run 2's fence skipped this session
        // because its divergence re-key rolled back.
        approvals::clear_session("stranded-repair-s1");
        approvals::clear_session("stranded-repair-bystander");
        approvals::remember_grant("stranded-repair-s1", "shell:11:cargo build", None);
        approvals::remember_grant("stranded-repair-bystander", "shell:11:cargo test", None);
        assert!(approvals::session_granted(
            "stranded-repair-s1",
            "shell:11:cargo build"
        ));
        assert!(
            approvals::workspace_generation("stranded-repair-s1").is_none(),
            "precondition: the strand history must have left the session unadvanced"
        );

        // The production wiring: the repair publish rides the publication
        // fence; the moved set is exactly what the repair actually re-keyed.
        let repaired = crate::features::assistant::pending_approvals::commit_rebind_publication(
            || {
                agents.repair_stranded_index_records(&[(
                    "stranded-repair-s1".to_string(),
                    to2.clone(),
                )])
            },
            |outcome| match outcome {
                Ok(repaired) => repaired.clone(),
                Err(_) => Vec::new(),
            },
        )
        .expect("the strand repair publish must succeed");
        assert_eq!(repaired, vec!["stranded-repair-s1".to_string()]);

        // The re-key is durable at the repaired target: the resolver now
        // serves `to2`, which is why the authority had to retire.
        assert_eq!(
            agents.get("stranded-repair-s1").workspace_path.as_deref(),
            Some(to2.as_path()),
            "the repair must have re-keyed the index onto the sidecar target"
        );

        // The `to`-era grant must not answer a `to2`-era request, the
        // identity advanced at the same commit point, and a late old-era
        // (None) decision write is rejected.
        assert!(
            !approvals::session_granted("stranded-repair-s1", "shell:11:cargo build"),
            "a grant remembered in the stranded era must not survive the repair publication"
        );
        assert_eq!(
            approvals::workspace_generation("stranded-repair-s1"),
            Some(1),
            "the repair publication must advance the repaired session's workspace generation"
        );
        assert!(
            !approvals::remember_grant("stranded-repair-s1", "shell:11:cargo build", None),
            "a late old-era (None) grant write must be rejected after the advance"
        );
        // A session the repair never re-keyed keeps its share.
        assert!(
            approvals::session_granted("stranded-repair-bystander", "shell:11:cargo test"),
            "untouched sessions keep their shares"
        );

        approvals::clear_session("stranded-repair-s1");
        approvals::clear_session("stranded-repair-bystander");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Wiring pin for the same review 5798123981: the recovery repair must
    /// ride the approval-store publication fence inside its blocking lane —
    /// the publish runs in the fence closure, the moved set is derived from
    /// the repair outcome (the empty rollback arm documents that a persist
    /// failure publishes nothing, unlike the prefix lane's typed error), and
    /// the String mapping stays outside the fence. Source-level like the
    /// other command-layer probes. Mutation: unwrapping the repair publish
    /// from its fence (a bare `repair_stranded_index_records` call in the
    /// blocking closure, the pre-fix shape) fails the first ordering assert;
    /// widening the failure arm to the detected strand list would fail the
    /// rollback-arm find (it would clear sessions the repair never re-keyed).
    #[test]
    fn stranded_repair_publish_rides_the_authority_retirement_fence() {
        let src = production_source();
        let lane = src
            .find("let repaired_ids = super::settings::join_blocking(\"rebind_workspace_root\", move || {")
            .expect("the stranded-repair blocking lane must exist");
        let fence = src[lane..]
            .find("pending_approvals::commit_rebind_publication(")
            .expect("the recovery repair must ride the publication fence");
        let publish = src[lane..]
            .find(".repair_stranded_index_records(&stranded_for_repair)")
            .expect("the repair publish must exist");
        let ok_arm = src[lane..]
            .find("Ok(repaired) => repaired.clone()")
            .expect("the moved set must come from the actually re-keyed ids");
        let rollback_arm = src[lane..]
            .find("Err(_) => Vec::new()")
            .expect("a rolled-back repair must publish nothing");
        let string_map = src[lane..]
            .find(".map_err(|e| format!(\"rebind_workspace_root: {e:#}\"))")
            .expect("the String mapping must stay for the caller contract");
        assert!(
            fence < publish,
            "the repair publish must run inside the fence closure"
        );
        assert!(
            fence < ok_arm && fence < rollback_arm,
            "both arms of the moved-set match must feed the fence"
        );
        assert!(
            fence < string_map,
            "the String mapping must sit after the fence (same contract as the codex lane)"
        );
    }

    /// Round-26 MAJOR-4: the eviction-tail refusal glue — a refused or
    /// timed-out reclaim becomes a post-busy report entry ONLY when this run
    /// touched the session or a carryover post-busy id feeds back — is the
    /// PR's stated core contract ("an unreported refusal would close the
    /// dialog on a false full success") and was the one unpinned link
    /// between two pinned halves. Mutation: deleting the guarded push keeps
    /// every suite green without this pin.
    #[test]
    fn eviction_tail_refusal_glue_feeds_post_busy_is_wired() {
        let src = production_source();
        let refusal = src
            .find("if !acp_idle || !engine_idle {")
            .expect("the refusal condition must exist in the eviction tail");
        let tail = &src[refusal..];
        let touched = tail
            .find("let touched_this_run = rebound_session_ids.iter().any(")
            .expect("the touched-this-run gate must exist");
        let push = tail
            .find("post_busy_session_ids.push(session_id);")
            .expect("the post-busy push must exist");
        assert!(
            touched < push,
            "the touched/carryover gate must precede the post-busy push (deleting the glue must fail here)"
        );
        assert!(
            tail.find("carryover_post_busy.contains(&session_id)")
                .is_some(),
            "the carryover feedback arm must gate the push beside touched_this_run",
        );
    }

    /// Round-23 minor 2, re-scoped round-30 minor 7 (destination-validation
    /// logging): the log still lives inside the closure and precedes the
    /// marker swap, but the cause stays OUT of it entirely — the
    /// not-a-directory leg embeds the absolute path, so the round-23 shape
    /// (`|e|` + `e.root_cause()`) violated the log-hygiene rule its own
    /// comment claimed. The static class line is the whole log now.
    #[test]
    fn destination_validation_logs_the_cause_before_the_marker() {
        let src = production_source();
        let closure = src
            .find("validate_codex_project_workspace(&to).map_err(")
            .expect("the destination-validation closure must exist");
        let tail = &src[closure..];
        let log = tail
            .find("rebind destination validation failed (path-free by rule)")
            .expect("the path-free class log must precede the marker");
        let marker = tail
            .find("REBIND_TO_UNUSABLE: the destination folder cannot be used")
            .expect("the marker must exist");
        assert!(log < marker, "the class log must precede the marker swap");
        assert!(
            !tail[..marker].contains(".root_cause()"),
            "the cause (path-carrying) must not reach the log on this arm"
        );
    }

    #[test]
    fn metadata_loop_post_write_ghost_gates_are_wired() {
        let src = production_source();
        let set_ws = src
            .find("sessions.set_workspace(session_id, new_path.clone())")
            .expect("the metadata loop's set_workspace call must exist");
        let after_set_ws = &src[set_ws..];
        let ok_gate = after_set_ws
            .find("absent_record_outcome_if_ghost(")
            .expect("the post-write ghost gate must follow set_workspace (round-24 MAJOR 1)");
        let rebound_push = after_set_ws
            .find("rebound_session_ids.push(session_id.clone())")
            .expect("the rebound push must exist");
        assert!(
            ok_gate < rebound_push,
            "the ghost gate must classify before the rebound push claims the id",
        );
        let rebase_arm = src
            .find("rebind artifact-path rebase failed")
            .expect("the rebase error arm must exist");
        let after_rebase_err = &src[rebase_arm..];
        let rebase_gate = after_rebase_err
            .find("absent_record_outcome_if_ghost(")
            .expect("the rebase error arm must ghost-classify (round-24 minor 8)");
        let rebase_failed = after_rebase_err
            .find("failed_session_ids.push(session_id.clone())")
            .expect("the rebase error arm must keep the failed classification");
        assert!(
            rebase_gate < rebase_failed,
            "the rebase arm must classify the ghost before blanket-failing",
        );
        let set_ws_err = after_set_ws
            .find("rebind set_workspace failed")
            .expect("the set_workspace error arm must exist");
        let after_set_ws_err = &after_set_ws[set_ws_err..];
        let set_ws_gate = after_set_ws_err
            .find("absent_record_outcome_if_ghost(")
            .expect("the set_workspace error arm must ghost-classify (round-24 minor 8)");
        let set_ws_failed = after_set_ws_err
            .find("failed_session_ids.push(session_id.clone())")
            .expect("the set_workspace error arm must keep the failed classification");
        assert!(
            set_ws_gate < set_ws_failed,
            "the set_workspace arm must classify the ghost before blanket-failing",
        );
    }

    #[test]
    fn repaired_index_targets_join_the_metadata_sync_set() {
        // review #463 round-15 SF-C: the repaired session was admitted as an
        // eviction-only candidate (metadata == surfaced path at scan time);
        // the fold must move it into `affected` with the sidecar's target
        // verbatim and out of retry_evict_candidates, or its metadata stays
        // divergent forever and no retry converges it. The metadata loop
        // reads the repaired target verbatim — rebind_target_path cannot map
        // a path from an earlier run's geometry.
        let mut affected = vec![];
        let mut retry_evict = vec!["s1".to_string(), "other".to_string()];
        let repaired = vec![("s1".to_string(), PathBuf::from("/vault/gamma"))];
        fold_repaired_index_targets(&mut affected, &mut retry_evict, &repaired);
        assert_eq!(
            affected,
            vec![("s1".to_string(), PathBuf::from("/vault/gamma"))],
            "the repaired session joins the metadata sync set with the sidecar target"
        );
        assert_eq!(
            retry_evict,
            vec!["other".to_string()],
            "the repaired session leaves the eviction-only candidates"
        );
        assert_eq!(
            repaired_index_target(&repaired, "s1"),
            Some(PathBuf::from("/vault/gamma")),
        );
        assert_eq!(repaired_index_target(&repaired, "other"), None);
        // rebind_target_path cannot express the repaired target: it is under
        // neither this run's `from` nor its `to` — the verbatim override in
        // the loop is load-bearing, not a nicety.
        assert_eq!(
            SessionAgentStore::rebind_target_path(
                &PathBuf::from("/vault/gamma"),
                Path::new("/gone"),
                Path::new("/vault/beta"),
            ),
            None,
        );
        // Already-affected sessions are not double-entered.
        let mut affected = vec![("s1".to_string(), PathBuf::from("/vault/beta"))];
        let mut retry_evict = vec![];
        fold_repaired_index_targets(&mut affected, &mut retry_evict, &repaired);
        assert_eq!(affected.len(), 1, "no double entry for an affected id");
    }

    #[test]
    fn stranded_index_detection_compares_the_index_against_the_sidecar() {
        // review #463 round-14 R1: `sessions_under_workspace` surfaces index
        // records first, so for an index-arm hit the surfaced path IS the
        // index path — comparing index vs surfaced compares the index with
        // itself and the strand is structurally invisible (the three-run
        // interleave: run 1 leaves index@`to`/sidecar@`from`, run 2 moves the
        // sidecar to `to2` but its index re-key persist fails, run 3's
        // to-scan surfaces the id via the index arm). The detector must read
        // the sidecar directly and re-key the index onto the SIDECAR's path.
        let to = PathBuf::from("/vault/beta");
        let to2 = PathBuf::from("/vault/gamma");
        let hits = vec![
            // Index-arm hit: surfaced == index@to; the sidecar sits at to2.
            ("index-arm-strand".to_string(), to.clone()),
            // Index-arm hit whose sidecar agrees: healthy, untouched.
            ("index-arm-healthy".to_string(), to.clone()),
            // Index-arm hit with NO sidecar: falls back to the surfaced
            // path (== index), nothing to disagree with.
            ("index-arm-no-sidecar".to_string(), to.clone()),
            // Sidecar-arm hit (off-index orphan shape): surfaced is already
            // the sidecar value; an index record that disagrees is repaired
            // onto it.
            ("sidecar-arm-strand".to_string(), to.clone()),
        ];
        let index_of = |id: &str| -> Option<PathBuf> {
            match id {
                "index-arm-strand" => Some(to.clone()),
                "index-arm-healthy" => Some(to.clone()),
                "index-arm-no-sidecar" => Some(to.clone()),
                "sidecar-arm-strand" => Some(PathBuf::from("/gone/intermediate")),
                _ => None,
            }
        };
        let sidecar_of = |id: &str| -> Option<PathBuf> {
            match id {
                "index-arm-strand" => Some(to2.clone()),
                "index-arm-healthy" => Some(to.clone()),
                "sidecar-arm-strand" => Some(to.clone()),
                _ => None,
            }
        };
        assert_eq!(
            detect_stranded_index_records(&hits, &[], &[], index_of, sidecar_of),
            vec![
                ("index-arm-strand".to_string(), to2),
                ("sidecar-arm-strand".to_string(), to),
            ],
            "an index-arm hit is compared against its sidecar and re-keyed onto it"
        );
    }

    #[test]
    fn absent_record_classification_stays_silent_for_dead_and_untouched_ids() {
        // review #463 round-10 minor 4: a session deleted mid-run (binding
        // artifacts gone with it) and a to-lane orphan this run did nothing
        // for are Skip — no report entry, no workspace_rebound event; an
        // orphan this run actually moved stays reportable, Failed when its
        // sidecar write did not stick, Rebound otherwise.
        use super::AbsentRecordOutcome::*;
        let dead = classify_absent_record_session(false, false, true);
        assert!(matches!(dead, Skip), "dead id: nothing survives to report");
        let untouched = classify_absent_record_session(false, true, false);
        assert!(
            matches!(untouched, Skip),
            "to-lane orphan: only a sidecar remains, nothing moved this run"
        );
        let rebound = classify_absent_record_session(false, true, true);
        assert!(matches!(rebound, Rebound));
        let failed = classify_absent_record_session(true, true, true);
        assert!(
            matches!(failed, Failed),
            "a lane write that did not stick is reported failed for retry"
        );
        // round-11 B4: an orphan whose sidecar write failed is in
        // `final_stale` but not `affected`, so moved=false — the old moved
        // gate Skipped it and every rerun reproduced the silence.
        let orphan_stale = classify_absent_record_session(true, true, false);
        assert!(
            matches!(orphan_stale, Failed),
            "a stale orphan sidecar reports failed even when moved is false"
        );
        let dead_stale = classify_absent_record_session(true, false, false);
        assert!(
            matches!(dead_stale, Skip),
            "deleted mid-run: artifacts gone, nothing to report even if stale"
        );
    }

    #[test]
    fn rebind_to_rejects_filesystem_root() {
        // review #463 minor: rebinding onto the filesystem root is a mass
        // relocation, not a rebind.
        let root = std::env::temp_dir()
            .canonicalize()
            .ok()
            .and_then(|p| p.ancestors().last().map(|a| a.to_path_buf()))
            .expect("temp dir must have a root ancestor");
        let error = validate_rebind_to(&root).unwrap_err();
        assert!(
            error.starts_with("REBIND_TO_ROOT"),
            "typed marker: the picker can land here and the copy is localized (round-8 M4)"
        );
        let normal = std::env::temp_dir().join("pinvou3-rebind-to-check");
        assert!(validate_rebind_to(&normal).is_ok());
    }

    #[test]
    fn eviction_candidates_merge_rebound_failed_and_retry_without_duplicates() {
        // review #463 M2 + round-8 MAJOR-1: this run's rebound sessions, the
        // ones it failed to finish, and the fed-back retry (post-busy)
        // population are all eviction candidates, deduplicated, rebound first.
        let rebound = vec!["s1".to_string(), "s2".to_string()];
        let failed = vec!["s2".to_string(), "s4".to_string()];
        let retry = vec!["s4".to_string(), "s3".to_string()];
        assert_eq!(
            collect_eviction_candidates(&rebound, &failed, &retry),
            vec![
                "s1".to_string(),
                "s2".to_string(),
                "s4".to_string(),
                "s3".to_string()
            ]
        );
        assert!(collect_eviction_candidates(&[], &[], &[]).is_empty());
        assert_eq!(
            collect_eviction_candidates(&[], &[], &["s9".to_string()]),
            vec!["s9".to_string()],
            "a pure retry run (nothing rebound) still evicts the fed-back candidates"
        );
        assert_eq!(
            collect_eviction_candidates(&[], &["s8".to_string()], &[]),
            vec!["s8".to_string()],
            "a session whose metadata write failed is still reclaimed: its binding lanes may have moved"
        );
    }

    #[test]
    fn carryover_candidates_honor_only_the_to_lane_retry_population() {
        // review #463 F-Major: the dialog's retry feeds its previous report's
        // post-busy ids back, and only ids that independently land in THIS
        // run's to-lane retry population are honored as carryover. The
        // fed-back list reclassifies reporting; it must never widen the
        // eviction or report sets.
        let retry = vec!["carryover".to_string(), "healthy".to_string()];
        let fed_back = vec!["carryover".to_string(), "forged".to_string()];
        let carryover = carryover_post_busy_candidates(&retry, &fed_back);
        assert!(
            carryover.contains("carryover"),
            "a fed-back id in the retry population is a carryover post-busy session"
        );
        assert!(
            !carryover.contains("healthy"),
            "a healthy to-lane session stays unreported even though it is an eviction candidate"
        );
        assert!(
            !carryover.contains("forged"),
            "a fed-back id outside the retry population is ignored — the list cannot widen the sets"
        );
        assert!(
            carryover_post_busy_candidates(&retry, &[]).is_empty(),
            "a first run (nothing fed back) has no carryover population"
        );
    }

    #[test]
    fn fold_unreported_fence_hits_reports_only_new_unaffected_hits() {
        // review #463 round-8 MINOR-1 + F1: a fence hit the pre-rewrite
        // snapshot never saw must be reported as failed; sessions already
        // classified by the metadata loop (in `affected`) or already failed
        // must not be duplicated.
        let affected = vec![("seen".to_string(), PathBuf::from("/from/seen"))];
        let mut failed = vec!["already-failed".to_string()];
        let final_stale = vec![
            "seen".to_string(),
            "already-failed".to_string(),
            "concurrent".to_string(),
        ];
        fold_unreported_fence_hits(&final_stale, &affected, &mut failed);
        assert_eq!(
            failed,
            vec!["already-failed".to_string(), "concurrent".to_string()],
            "only the fence hit the snapshot never saw is appended"
        );
        // Idempotent: a second fold (the dead duplicate loop this helper
        // replaced, review #463 N1) can never push anything.
        fold_unreported_fence_hits(&final_stale, &affected, &mut failed);
        assert_eq!(failed.len(), 2);
    }

    /// Isolated SessionStore for the plain-lane fence test, borrowing the
    /// process-wide env lock (same idiom as features::sessions::tests).
    fn isolated_session_store() -> (SessionStore, std::sync::MutexGuard<'static, ()>) {
        let guard = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let tmp = std::env::temp_dir().join(format!(
            "pinvou3-rebind-fence-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        // SAFETY: platform::paths::tests::ENV_LOCK held; env writes serialized.
        unsafe { std::env::set_var("PINVOU3_HOME", &tmp) };
        let store = SessionStore::boot_with_scheduled_root(tmp.join("scheduled")).expect("boot");
        (store, guard)
    }

    #[test]
    fn plain_lane_fence_rescan_reports_chat_created_during_the_run() {
        // review #463 F1 regression: a chat created+bound under `from` DURING
        // the rebind run (create_session is not serialized by the rebind
        // gate) was absent from the pre-rewrite snapshot, so the rewrite loop
        // never visited it; without the re-scan the run reported full success
        // while its binding still pointed at the vanished folder.
        let (store, _g) = isolated_session_store();
        let from =
            std::env::temp_dir().join(format!("pinvou3-rebind-fence-from-{}", std::process::id()));
        let to =
            std::env::temp_dir().join(format!("pinvou3-rebind-fence-to-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&from);
        let _ = std::fs::remove_dir_all(&to);
        std::fs::create_dir_all(from.join("nested")).expect("create from dir");
        std::fs::create_dir_all(&to).expect("create to dir");

        // Pre-rewrite snapshot population: chat A is bound under `from` and
        // the rewrite loop moves it (sidecar + cache) onto `to`.
        let chat_a = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create chat A");
        store
            .bind_session_workspace(&chat_a.metadata.id, from.join("nested"))
            .expect("bind A under from");
        let affected = vec![(chat_a.metadata.id.clone(), from.join("nested"))];
        assert!(store.rebind_workspace_binding(&chat_a.metadata.id, to.join("nested")));

        // The concurrent writer: chat B is created+bound under `from` while
        // the run is in flight — the snapshot never saw it.
        let chat_b = store
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create chat B");
        store
            .bind_session_workspace(&chat_b.metadata.id, from.join("nested"))
            .expect("bind B under from");

        let mut final_stale = Vec::new();
        plain_lane_fence_rescan(&store, &from, &mut final_stale);
        assert_eq!(
            final_stale,
            vec![chat_b.metadata.id.clone()],
            "the re-scan finds exactly the binding created during the run; the rewritten one no longer matches"
        );
        let mut failed_session_ids = Vec::new();
        fold_unreported_fence_hits(&final_stale, &affected, &mut failed_session_ids);
        assert_eq!(
            failed_session_ids,
            vec![chat_b.metadata.id.clone()],
            "the fence hit is reported as failed, so the run cannot claim full success"
        );

        let _ = std::fs::remove_dir_all(&from);
        let _ = std::fs::remove_dir_all(&to);
    }

    #[test]
    fn rebind_rejects_target_nested_inside_from() {
        let from = Path::new("/a/b");
        let nested = reject_nested_rebind_target(from, Path::new("/a/b/c")).unwrap_err();
        assert!(
            nested.starts_with("REBIND_TO_NESTED"),
            "typed marker: the picker can land here and the copy is localized (round-8 M4)"
        );
        assert!(reject_nested_rebind_target(from, Path::new("/a/b")).is_err());
        assert!(
            reject_nested_rebind_target(from, Path::new("/a/bc")).is_ok(),
            "directory boundary: a sibling prefix sharing the spelling must not match"
        );
        // `to` a strict ancestor of `from` used to be OK; since round-17
        // MAJOR-2 it is the rejected mirror geometry (see
        // rebind_rejects_from_nested_inside_target_mirror_geometry below).
        assert!(reject_nested_rebind_target(from, Path::new("/a")).is_err());
    }

    #[test]
    fn rebind_rejects_from_nested_inside_target_mirror_geometry() {
        // review #463 round-17 MAJOR-2: `from` strictly inside `to` is
        // reachable through the strong-confirm flow (the old root recreated
        // between badge and pick; Windows traverse-ACL shapes), and without
        // this rejection the lanes deepen one level per rerun
        // (`from/B/sub` → `from/B/B/sub`) and never converge. Same typed
        // marker; equality was already handled by the first arm.
        let mirror =
            reject_nested_rebind_target(Path::new("/a/b/c"), Path::new("/a/b")).unwrap_err();
        assert!(
            mirror.starts_with("REBIND_TO_NESTED"),
            "the mirror geometry lands on the same typed marker (round-8 M4)"
        );
        assert!(reject_nested_rebind_target(Path::new("/a/b"), Path::new("/a")).is_err());
        // Unrelated or sibling destinations are still fine.
        assert!(reject_nested_rebind_target(Path::new("/a/b"), Path::new("/c/d")).is_ok());
        assert!(reject_nested_rebind_target(Path::new("/a/bc"), Path::new("/a/b")).is_ok());
    }

    #[test]
    fn stranded_detection_skips_sessions_whose_sidecar_is_the_stale_side() {
        // review #463 round-17 MAJOR-1: run 1 leaves index@`to`,
        // sidecar@`from` (the sidecar rewrite failed durably); on the retry
        // the sidecar pass fails again, the session lands in
        // `sidecar_final_stale`, and an unguarded detector would read the
        // STALE sidecar as authority — re-keying the index (then the
        // metadata) BACK onto the vanished `from`, oscillating with every
        // retry. A session this run itself reported finally-stale is never a
        // repair authority.
        let to = PathBuf::from("/vault/beta");
        let from = PathBuf::from("/vault/alpha");
        let hits = vec![("stale-sidecar".to_string(), to.clone())];
        let index_of = |_: &str| -> Option<PathBuf> { Some(to.clone()) };
        let sidecar_at_from = |_: &str| -> Option<PathBuf> { Some(from.clone()) };
        assert!(
            detect_stranded_index_records(
                &hits,
                &[],
                &["stale-sidecar".to_string()],
                index_of,
                sidecar_at_from,
            )
            .is_empty(),
            "the finally-stale sidecar must never drive the repair backward",
        );
        // The exclusion is exactly the finally-stale set, not a blanket
        // carve-out: the same shape with a DIFFERENT id in the stale list
        // still repairs (the run-10 interleave, sidecar at `to2`).
        let sidecar_at_to2 = |_: &str| -> Option<PathBuf> { Some(PathBuf::from("/vault/gamma")) };
        assert_eq!(
            detect_stranded_index_records(
                &hits,
                &[],
                &["other".to_string()],
                index_of,
                sidecar_at_to2,
            ),
            vec![("stale-sidecar".to_string(), PathBuf::from("/vault/gamma"))],
        );
    }

    #[test]
    fn repair_targets_under_from_are_refused() {
        // round-17 MAJOR-1's call-site guard, pure half: an authority under
        // the run's `from` (equality included) is the stale side. Folded
        // keys, component-aware — a sibling sharing the prefix's spelling is
        // NOT nested.
        let from = Path::new("/vault/alpha");
        assert!(repair_target_is_backward(Path::new("/vault/alpha"), from));
        assert!(repair_target_is_backward(
            Path::new("/vault/alpha/sub"),
            from
        ));
        assert!(repair_target_is_backward(Path::new("/vault/alpha/"), from));
        assert!(!repair_target_is_backward(Path::new("/vault/beta"), from));
        assert!(!repair_target_is_backward(
            Path::new("/vault/alphabet"),
            from
        ));
    }

    #[test]
    fn suffix_helper_is_wired_at_the_roots_error_arm() {
        // review #463 round-20 R2: the helper pin alone is hollow —
        // reverting the sole production call site to a bare marker (the
        // round-14 SF1 bug: the dialog reports "up to date" while an
        // old-cwd runtime stays resident) left every test green. The
        // production text must carry the wrapped call, exactly once.
        let calls = production_source()
            .matches("append_rebound_ids_suffix(marker, &rebound_session_ids)")
            .count();
        assert_eq!(
            calls, 1,
            "the roots-error arm must wrap the marker with the moved-id suffix"
        );
    }

    #[test]
    fn rebound_ids_suffix_wire_shape_is_pinned_end_to_end() {
        // review #463 round-17 SF-1: the producer string had no test, so
        // deleting the suffix passed the whole suite and silently resurrected
        // the round-14 SF1 bug. Pin the exact wire shape and cross-check the
        // FE parser's strip constant.
        let error = append_rebound_ids_suffix(
            "REBIND_ROOTS_PERSIST: ctx".to_string(),
            &["s1".to_string(), "s2".to_string()],
        );
        assert_eq!(
            error, "REBIND_ROOTS_PERSIST: ctx\nrebound-session-ids:s1,s2",
            "marker line first, then the moved ids on their own line, comma-joined",
        );
        let fe = include_str!("../../../../src/features/projects/rebindErrors.js");
        assert!(
            fe.contains("'\\nrebound-session-ids:'"),
            "the FE parser's strip constant drifted from the producer format"
        );
    }

    #[test]
    fn repaired_targets_fold_is_wired_into_the_command() {
        // review #463 round-17 SF-7, rebuilt round-18 MAJOR-1: the fold's
        // call-site wiring must hold in the PRODUCTION text (the window is
        // cut before the test module, so the probe's own literals cannot
        // satisfy it) — deleting the call left every unit test green while
        // the repaired session stayed an eviction-only candidate forever.
        let window = production_source();
        let start = window
            .find("let stranded: Vec<(String, PathBuf)> = detect_stranded_index_records(")
            .expect("the production detector binding must exist");
        let span = window_upto(window, start, 4500);
        assert!(
            span.contains("fold_repaired_index_targets("),
            "the repaired targets must be folded into the metadata sync set at the call site"
        );
        assert!(
            span.contains("repair_target_is_backward(target, &from)"),
            "the backward-repair guard must sit on the repair path (round-17 MAJOR-1)"
        );
    }

    #[test]
    fn retry_admission_routes_by_metadata_sync_state() {
        // review #463 round-17 SF-2: `admit_rebind_retry_candidate` had zero
        // coverage, including the folded identity-key compare whose
        // regression to a raw `!=` would spuriously rewrite healthy to-lane
        // sessions on Windows spelling drift.
        crate::platform::test_support::with_temp_home("rebind-admit", || {
            let store = crate::features::sessions::SessionStore::boot_for_process_startup()
                .expect("boot store");
            let ws = std::env::temp_dir().join("rebind-admit-ws");
            let _ = std::fs::remove_dir_all(&ws);
            std::fs::create_dir_all(&ws).expect("create ws");
            let session = store
                .create_new("/model".into(), None, ws.clone())
                .expect("create session");

            let mut affected = Vec::new();
            let mut retry_evict = Vec::new();
            admit_rebind_retry_candidate(
                session.metadata.id.clone(),
                ws.clone(),
                &store,
                &mut affected,
                &mut retry_evict,
            );
            assert!(
                affected.is_empty() && retry_evict == vec![session.metadata.id.clone()],
                "a healthy to-lane session (metadata == binding) is an eviction candidate only"
            );

            // A trailing-separator spelling drift is the same directory
            // (folded identity key) — not a sync-worthy difference.
            let ws_sep = PathBuf::from(format!("{}{}", ws.display(), std::path::MAIN_SEPARATOR));
            let mut affected = Vec::new();
            let mut retry_evict = Vec::new();
            admit_rebind_retry_candidate(
                session.metadata.id.clone(),
                ws_sep,
                &store,
                &mut affected,
                &mut retry_evict,
            );
            assert!(
                affected.is_empty() && retry_evict.len() == 1,
                "a spelling-only drift must not demand a metadata rewrite"
            );

            // A genuinely different binding needs the metadata sync.
            let elsewhere = std::env::temp_dir().join("rebind-admit-elsewhere");
            let _ = std::fs::remove_dir_all(&elsewhere);
            std::fs::create_dir_all(&elsewhere).expect("create elsewhere");
            let mut affected = Vec::new();
            let mut retry_evict = Vec::new();
            admit_rebind_retry_candidate(
                session.metadata.id.clone(),
                elsewhere,
                &store,
                &mut affected,
                &mut retry_evict,
            );
            assert!(
                affected.len() == 1 && retry_evict.is_empty(),
                "metadata != binding admits the session into the sync set"
            );

            // A load failure (the session record is gone) conservatively
            // admits — there is nothing to compare against.
            let mut affected = Vec::new();
            let mut retry_evict = Vec::new();
            admit_rebind_retry_candidate(
                "absent-session".to_string(),
                ws,
                &store,
                &mut affected,
                &mut retry_evict,
            );
            assert!(
                affected.len() == 1 && retry_evict.is_empty(),
                "an unloadable session is admitted, never silently evicted"
            );
        });
    }

    #[test]
    fn runtime_starting_falls_back_to_busy_when_ids_are_known() {
        // review #463 round-19 R1 (superseding the round-18 minor-3 pin,
        // which matched a production COMMENT and passed while production did
        // the opposite): the arm is pinned on the executable lines — the
        // known-busy `format!` return must be an unconditional predecessor
        // of the starting-up fallback, and the fallback's guard must test
        // the known set for emptiness.
        // Source-level anchors must see the same newlines on Windows and Unix.
        let window = production_source()
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        let start = window
            .find("if acp_busy_unknown {")
            .expect("the unknown-ACP-state arm must exist");
        let arm = window_upto(&window, start, 1800);
        let busy_return_at = arm
            .find("return Err(format!(\"REBIND_SESSIONS_BUSY: {}\", busy_ids.join(\", \")))")
            .expect("known busy ids must ride the id-bearing REBIND_SESSIONS_BUSY return");
        let guard_at = arm
            .find("if !busy_ids.is_empty() {")
            .expect("the known-busy shortcut must be guarded by the known set");
        let starting_at = arm
            .find("return Err(\n            \"REBIND_RUNTIME_STARTING:")
            .expect("the empty-known-set fallback must remain");
        assert!(guard_at < busy_return_at);
        assert!(
            busy_return_at < starting_at,
            "the known-busy return must precede the starting-up fallback"
        );
    }

    #[test]
    fn align_live_push_failure_legs_pin_the_producer() {
        // Round-21 should-fix 7: `live_push_failed` had only wire-shape
        // coverage — no test drives the PRODUCTION push path (it needs a
        // live engine), so deleting any of the three producer legs (the
        // post-await busy recheck, the sync_session error, the load error)
        // shipped green while the over-grant direction went unreported.
        // Pin the executable lines on production text like the sibling
        // probes.
        let window = production_source();
        let start = window
            .find("if let Some(engine) = engines.handle_for(&session_id).await {")
            .expect("the align live-push block must exist");
        let block = window_upto(window, start, 4200);
        // Round-47 M8: first-vs-last (find/rfind) let a deleted middle leg
        // pass — pin the COUNT and anchor every leg to its producing arm so
        // deleting any one of the three reddens.
        let leg_count = block.matches("outcome.live_push_failed = true;").count();
        assert_eq!(
            leg_count, 3,
            "exactly three live-push failure legs: {block}"
        );
        for (arm, label) in [
            (
                "busy_now || acp_state_unreadable",
                "the post-await busy recheck",
            ),
            (".sync_session(session_id.clone()", "the sync_session error"),
            ("error.root_cause()", "the load error"),
        ] {
            let arm_at = block.find(arm).unwrap_or_else(|| {
                panic!("the {label} producing arm must exist in the live-push block: {block}")
            });
            let leg_at = block[arm_at..]
                .find("outcome.live_push_failed = true;")
                .unwrap_or_else(|| {
                    panic!("the {label} arm must set the flag in the same block: {block}")
                });
            assert!(
                leg_at < 600,
                "the {label} leg must sit near its producing arm (found {leg_at} chars away)"
            );
        }
        assert!(
            block.contains("is_compaction_in_flight"),
            "the post-await recheck must still count the compaction window"
        );
        assert!(
            block.contains(".sync_session(session_id.clone()"),
            "the push leg must exist in the same block"
        );
        let busy_leg = block
            .find("outcome.live_push_failed = true;")
            .expect("the busy-recheck leg must set the flag");
        let sync_leg = block
            .rfind("outcome.live_push_failed = true;")
            .expect("the last failure leg must set the flag");
        assert!(
            busy_leg < sync_leg,
            "the failure legs must all live inside the live-push block"
        );
    }

    #[test]
    fn create_channel_outcome_dispatch_pins_all_three_lanes() {
        // Round-38 minor 2: the ProjectChoiceRecord dispatch has zero
        // behavioral coverage (deleting a match arm stays green) — source
        // pin (the align-live-push precedent): every record_project_choice
        // call site must dispatch on the outcome, and AssignmentFailed must
        // emit the DEGRADED event, never the success one, on all three
        // lanes (chat, codex native, codex ACP).
        let window = production_source();
        let codex = include_str!("codex.rs");
        let sessions = include_str!("sessions.rs");
        // Round-40 M1: per-LANE counts — codex.rs carries TWO dispatch
        // sites (native + ACP); the old `>= 1` let the ACP arm regress to
        // the success event with the whole suite green (review mutation).
        let codex_arms = codex
            .matches("ProjectChoiceRecord::AssignmentFailed =>")
            .count();
        assert!(
            codex_arms >= 2,
            "codex.rs must dispatch AssignmentFailed on BOTH the native and ACP lanes (got {codex_arms})"
        );
        let chat_arms = sessions
            .matches("ProjectChoiceRecord::AssignmentFailed =>")
            .count();
        assert!(
            chat_arms >= 1,
            "the chat lane must dispatch AssignmentFailed"
        );
        // Round-49 M3: per-SITE pairing. The file-level counts above still
        // let a swap survive — swapping ONE arm's degraded emit to the
        // success event leaves the other site satisfying both counts (the
        // round-47 fix closed the arm-count half but not the pairing half).
        // Each AssignmentFailed arm's own body (the window from the arm
        // marker to the next match arm) must emit the degraded event and
        // never the success one.
        fn assignment_arm_bodies(source: &str) -> Vec<&str> {
            let marker = "ProjectChoiceRecord::AssignmentFailed =>";
            let mut bodies = Vec::new();
            let mut rest = source;
            while let Some(pos) = rest.find(marker) {
                let after = &rest[pos + marker.len()..];
                let end = after.find("ProjectChoiceRecord::").unwrap_or(after.len());
                bodies.push(&after[..end]);
                rest = &after[end..];
            }
            bodies
        }
        for (lane, source, expected_sites) in [("codex", codex, 2usize), ("chat", sessions, 1)] {
            let bodies = assignment_arm_bodies(source);
            assert!(
                bodies.len() >= expected_sites,
                "the {lane} lane must carry {expected_sites} AssignmentFailed dispatch site(s), found {}",
                bodies.len()
            );
            for (site, body) in bodies.iter().enumerate() {
                assert!(
                    body.contains("emit_create_channel_assignment_degraded"),
                    "the {lane} lane's AssignmentFailed dispatch site #{site} must emit the degraded event inside its own arm (round-49 M3 mutation window)"
                );
                assert!(
                    !body.contains("emit_create_channel_assignment_event"),
                    "the {lane} lane's AssignmentFailed dispatch site #{site} must not fire the success event"
                );
            }
        }
        // The wrapper must not fire the success event unconditionally (the
        // M2a masking shape): after the last emit_create_channel_assignment
        // call in codex.rs there is no bare `if expects_assignment` emit.
        assert!(
            !codex.contains("if expects_assignment {\n        super::projects::emit_create_channel_assignment_event"),
            "the wrapper must not mask an AssignmentFailed with the success event"
        );
        // AssignmentFailed must have SOME behavioral witness: the enum arm
        // maps to a distinct event name somewhere in production text.
        assert!(
            window.contains("create_channel_assignment_degraded")
                || codex.contains("create_channel_assignment_degraded"),
            "the degraded event name must exist in production source"
        );
    }

    #[test]
    fn detached_sweeps_precede_the_roots_commit() {
        // Round-31 minor 2 mutation pin: moving the detached-root sweeps
        // below the `rebind_roots` commit (round-30 MAJOR 1's defect) leaves
        // every behavioral suite green — the badge-retry recovery contract
        // lives purely in the ORDERING. Pin it on production text: both
        // sweep calls must appear before the commit.
        let window = production_source();
        let index_sweep = window
            .find("rebind_detached_workspace_roots(&from, &to_display)")
            .expect("the agents-lane sweep call must exist");
        let plain_sweep = window
            .find("rebind_detached_sidecar_roots(&from, &to_display)")
            .expect("the plain-lane sweep call must exist");
        let commit = window
            .find("match store.rebind_roots(&from, &to_display)")
            .expect("the roots commit must exist");
        assert!(
            index_sweep < commit && plain_sweep < commit,
            "both detached sweeps must run BEFORE the project-roots commit"
        );
    }

    #[test]
    fn rebind_busy_probes_count_the_compaction_window() {
        // Round-21 M2 mutation guard: compaction holds no turn reservation,
        // so deleting `is_compaction_in_flight` from either rebind probe
        // (entry fence or post-migration recheck) leaves every turn-side
        // assertion green while the reclaim tail aborts a live compaction's
        // forwarder. Both probes are inline loops (no shared helper to unit
        // test), so the pin runs on production text like the R1 probe above.
        let window = production_source();
        for probe_anchor in [
            "let mut busy_ids = Vec::new();",
            "let mut post_busy_session_ids = Vec::new();",
        ] {
            let start = window
                .find(probe_anchor)
                .expect("each rebind busy probe must exist");
            let probe = window_upto(window, start, 1200);
            assert!(
                probe.contains("is_compaction_in_flight(session_id)"),
                "the probe starting at `{probe_anchor}` must count the manual-compaction window"
            );
        }
    }

    #[test]
    fn persist_roots_error_maps_to_the_typed_marker() {
        // review #463 round-17 SF-6; round-20 minor 15 rebuild: the pin now
        // runs on PRODUCTION text (the uncut include_str could have matched
        // its own assertion text) and covers both arms — a Persist→Other
        // regression drops the disk-failure copy, an Overlap→Other regression
        // drops the conflict dialog.
        let window = production_source();
        assert!(
            window.contains("RebindRootsError::Persist(context) => format!(\"REBIND_ROOTS_PERSIST"),
            "the Persist arm must keep producing the typed REBIND_ROOTS_PERSIST marker"
        );
        assert!(
            window
                .contains("RebindRootsError::Overlap(context) => format!(\"REBIND_ROOTS_CONFLICT"),
            "the Overlap arm must keep producing the typed REBIND_ROOTS_CONFLICT marker"
        );
    }

    #[test]
    fn rebind_command_normalizes_from_through_source_display() {
        // Round-14 MINOR 3: the sessions-lane symlink-alias test pins the
        // normalization's behavior but invokes `rebind_source_display`
        // itself — deleting the production call site kept every test green.
        // Pin that the command normalizes `from` before any lane consumes
        // it: the first lane read of `from` (the affected-set snapshot)
        // must come after the normalization.
        let src = production_source();
        let normalize = src
            .find("let from = crate::features::projects::rebind_source_display(&from);")
            .expect("the command must normalize from through rebind_source_display");
        let first_lane_read = src
            .find("sessions_under_workspace(&from)")
            .expect("the affected-set snapshot anchor must exist");
        assert!(
            normalize < first_lane_read,
            "normalization must precede the first lane read of from"
        );
    }

    #[test]
    fn move_session_rebind_fence_is_conditional() {
        // review #464 follow-up minor 9 (round-12 pin): the rebind fence in
        // move_session_to_project must be taken ONLY when the command can
        // touch directories (add_workspace_root) — moving the fence back
        // outside the `if` would reject harmless pure-assignment moves with
        // REBIND_IN_PROGRESS again, and no behavioral test reaches it.
        let src = production_source();
        let conditional = src
            .find("let _fence = if add_workspace_root.unwrap_or(false) {")
            .expect("the fence must stay conditional on add_workspace_root");
        let fence = &src[conditional..];
        assert!(
            fence.contains("Some(store.rebind_fence()?)"),
            "the conditional branch must actually take the fence"
        );
        // Ordering (round-7 B3): the fence must come FIRST — before the
        // workspace detection below — or a rebind completing inside the
        // detection window would let this command commit a stale
        // `from`-prefixed root.
        let detection = src
            .find("let workspace_root = if add_workspace_root.unwrap_or(false) {")
            .expect("the workspace detection anchor must exist");
        assert!(
            conditional < detection,
            "the fence must be taken before the workspace detection starts"
        );
    }

    #[test]
    fn baseline_arm_three_is_code_gated() {
        // review #463 round-21 SF-4: the metadata-loop admittee arm must
        // probe the codex record before capturing a baseline — a plain
        // to-lane admittee would otherwise gain a stray
        // codex-workspace-baseline.json the plain lane never reads.
        let window = production_source();
        let arm = window[window
            .find("// Arm 3 is code-gated")
            .expect("the arm-3 gate must exist")..]
            .lines()
            .take(30)
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        assert!(
            arm.contains("code_project_workspace(session_id)"),
            "arm 3 must be gated on the codex record probe"
        );
        assert!(
            arm.contains("synced_this_loop"),
            "the gate must still require this loop's metadata sync"
        );
    }

    #[test]
    fn per_session_rebase_closures_are_wired_in_production() {
        // review #463 round-20 minor 15: the per-session rebase remained the
        // unprobed round-14-R2 shape — a hand-copied-closure test passes
        // while the production closure drifts. Both closures (artifact rebase
        // and acp-state translate) must consult the per-session from with the
        // run-global pair as the fallback.
        let window = production_source();
        let closures = window
            .matches("SessionAgentStore::rebind_target_path(path, session_from, &new_path)")
            .count();
        assert!(
            closures >= 2,
            "the artifact and acp-state rebase closures must both map through the per-session from"
        );
        let fallbacks = window
            .matches("or_else(|| SessionAgentStore::rebind_target_path(path, &from, &to_display))")
            .count();
        assert!(
            fallbacks >= 2,
            "both closures must keep the run-global pair as the fallback"
        );
    }

    #[test]
    fn entry_no_op_compares_folded_identity_keys() {
        // review #463 round-20 minor 7's pin: the entry no-op must compare
        // folded identity keys (the raw `from == to_display` compare let a
        // case-only alias destination dead-end on misleading nesting copy).
        let window = production_source();
        let folded = window
            .matches("filesystem_path_identity_key(&to_display.to_string_lossy())")
            .count();
        assert!(
            folded >= 2,
            "the entry no-op must fold both sides before comparing"
        );
    }

    #[test]
    fn rebind_requires_confirm_when_old_root_exists() {
        let dir = std::env::temp_dir().join(format!(
            "pinvou3-rebind-confirm-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let error = require_confirm_existing(&dir, None).unwrap_err();
        assert!(
            error.starts_with("REBIND_OLD_ROOT_EXISTS"),
            "稳定标记前缀:前端据此升级强警告,不匹配人类文案"
        );
        assert!(require_confirm_existing(&dir, Some(false)).is_err());
        assert!(require_confirm_existing(&dir, Some(true)).is_ok());
        let missing = dir.join("gone");
        assert!(
            require_confirm_existing(&missing, None).is_ok(),
            "断链场景(目录已不在盘上)无需确认"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// The form a binding carries in production: the command layer
    /// canonicalizes (and strips the Windows verbatim prefix) before
    /// `bind_session_workspace`. Tests that rely on prefix enumeration must
    /// bind in the same form, otherwise the folded-key match can miss the
    /// binding on hosts whose temp root sits behind a symlink (macOS
    /// /var → /private/var).
    fn canonical_form(path: &Path) -> PathBuf {
        crate::platform::os::platform_compat_path(
            &path.canonicalize().expect("canonicalize").to_string_lossy(),
        )
    }

    /// review #484 M1 regression: an ACP project session has mode=Plain and no
    /// binding sidecar, so the production execution-root resolver (lib.rs:
    /// `code_project_workspace` + plain sidecar only) reads it as unbound;
    /// align must take cwd/bound from the agent record.
    #[test]
    fn align_applies_for_acp_project_session() {
        let (sessions, _g) = isolated_home_session_store();
        let cwd = unique_dir("acp-cwd");
        let extra = unique_dir("acp-extra");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(&extra).unwrap();
        // Display (canonical) fixture spelling, same convention as the other
        // align tests: the aligned snapshot carries the store's persisted
        // form, not the raw temp spelling.
        let cwd = canonical_form(&cwd);
        let extra = canonical_form(&extra);
        let agents_dir = unique_dir("acp-agents");
        std::fs::create_dir_all(&agents_dir).unwrap();
        let agents = SessionAgentStore::for_test(agents_dir.join("session-agents.json"));
        let session = sessions
            .create_new("/model".into(), None, cwd.clone())
            .expect("create session");
        let session_id = session.metadata.id;
        seed_agent_owner(&agents_dir, &session_id);
        agents
            .set_acp_workspace(
                &session_id,
                crate::features::codex_acp::AgentBackend::CodexAcp,
                CodexWorkspaceKind::Project,
                Some(cwd.clone()),
                vec![cwd.clone()],
            )
            .expect("bind acp session");
        // The M1 premise: through session_roots this session reads as unbound
        // (no resolver injected here; even the production resolver misses ACP),
        // so a kernel gated on `session_roots.bound` fails with
        // ALIGN_NO_WORKSPACE before ever reaching the project lookup.
        assert!(
            !sessions.session_roots(&session_id).expect("roots").bound,
            "ACP project sessions read as unbound through session_roots"
        );
        let store = project_store_in(&unique_dir("acp-projects"));
        store
            .create_project("p".to_string(), vec![cwd.clone(), extra.clone()])
            .expect("create project");

        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align");
        assert!(outcome.applied, "agent lane resolves bound/cwd for ACP");
        assert_eq!(outcome.roots, vec![cwd.clone(), extra.clone()]);
        assert_eq!(
            agents.session_workspace_roots(&session_id),
            outcome.roots,
            "the agent record carries the aligned snapshot (ACP has no sidecar)"
        );

        // Idempotent: aligning again is an honest no_change, not a rewrite.
        let again = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align again");
        assert!(!again.applied);
        assert_eq!(again.reason.as_deref(), Some("no_change"));
        let _ = std::fs::remove_dir_all(&cwd);
        let _ = std::fs::remove_dir_all(&extra);
        let _ = std::fs::remove_dir_all(&agents_dir);
    }

    /// no_project outcome: an unapplied outcome reports the CURRENT snapshot
    /// and writes nothing.
    #[test]
    fn align_reports_no_project_and_keeps_the_current_snapshot() {
        let (sessions, _g) = isolated_home_session_store();
        let workspace = unique_dir("unassigned-ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let session_id = create_plain_bound_session(&sessions, &workspace, vec![workspace.clone()]);
        let store = project_store_in(&unique_dir("unassigned-store"));
        let agents =
            SessionAgentStore::for_test(unique_dir("unassigned-agents").join("agents.json"));

        let outcome = align_session_keychain(
            &session_id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect("align");
        assert!(!outcome.applied);
        assert_eq!(outcome.reason.as_deref(), Some("no_project"));
        assert_eq!(
            outcome.roots,
            vec![workspace.clone()],
            "an unapplied outcome reports the CURRENT snapshot, not a guess"
        );
        assert_eq!(
            sessions.session_workspace_roots(&session_id),
            vec![workspace.clone()],
            "nothing was written"
        );
        let _ = std::fs::remove_dir_all(&workspace);
    }

    /// A session with no bound workspace (temporary chat) is rejected with
    /// the typed marker before any store is touched.
    #[test]
    fn align_rejects_session_without_bound_workspace() {
        let (sessions, _g) = isolated_home_session_store();
        let session = sessions
            .create_new("/model".into(), None, std::env::temp_dir())
            .expect("create session");
        let store = project_store_in(&unique_dir("nows-store"));
        let agents = SessionAgentStore::for_test(unique_dir("nows-agents").join("agents.json"));
        let error = align_session_keychain(
            &session.metadata.id,
            AlignStores {
                projects: &store,
                sessions: &sessions,
                agents: &agents,
            },
            false,
        )
        .expect_err("temporary sessions cannot align");
        assert!(error.starts_with("ALIGN_NO_WORKSPACE"), "{error}");
    }

    /// review #484 M3 (command level): persist-first in the store keeps memory
    /// identical to disk after a failed attempt, so the retry recomputes the
    /// same removed set and the expulsion is not skipped forever.
    #[test]
    fn replace_project_roots_retry_after_persist_failure_still_expels() {
        let (sessions, _g) = isolated_home_session_store();
        let root = unique_dir("retry-root");
        let replacement = unique_dir("retry-replacement");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&replacement).unwrap();
        let projects_dir = unique_dir("retry-projects");
        std::fs::create_dir_all(&projects_dir).unwrap();
        let store = project_store_in(&projects_dir);
        let project = store
            .create_project("p".to_string(), vec![root.clone()])
            .expect("create project");
        let agents = SessionAgentStore::for_test(unique_dir("retry-agents").join("agents.json"));
        let session = sessions
            .create_new("/model".into(), None, root.clone())
            .expect("create session");
        let session_id = session.metadata.id;
        // Bind in the canonical form the removed-root enumeration matches on.
        sessions
            .bind_session_workspace(&session_id, canonical_form(&root))
            .expect("bind");

        // Occupy the store's final path with a NON-EMPTY directory: the
        // atomic rename onto it fails on every platform (same idiom as the
        // store-level rollback tests).
        let store_path = projects_dir.join("projects.json");
        std::fs::remove_file(&store_path).expect("remove store file");
        std::fs::create_dir_all(&store_path).expect("recreate as dir");
        std::fs::write(store_path.join("obstruction"), b"x").expect("make dir non-empty");

        replace_project_roots_and_expel(
            &store,
            &sessions,
            &agents,
            &project.id,
            None,
            vec![replacement.clone()],
        )
        .expect_err("persist failure surfaces as an error");
        assert_eq!(
            store.get(&project.id).expect("project").roots.len(),
            1,
            "memory rolled back: the old root is still there"
        );
        assert_eq!(store.assignment_of(&session_id), None);

        std::fs::remove_dir_all(&store_path).expect("clear obstruction");
        replace_project_roots_and_expel(
            &store,
            &sessions,
            &agents,
            &project.id,
            None,
            vec![replacement],
        )
        .expect("retry persists");
        assert_eq!(
            store.assignment_of(&session_id),
            Some(None),
            "the retry recomputes removed against the pre-failure roots and expels"
        );
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&projects_dir);
    }

    /// The create channel's project id is a tier-1 explicit assignment: a
    /// folder nested under a broader project's root must land in its own
    /// anchored project, not in the broader one that tier-2 nested grouping
    /// would pick by position (the "Desktop project adopts its subfolders"
    /// regression).
    #[test]
    fn record_project_choice_assigns_the_picked_project_over_nested_grouping() {
        let store = project_store_in(&unique_dir("choice-store"));
        let desktop = unique_dir("Desktop");
        let sub = desktop.join("sub");
        std::fs::create_dir_all(&sub).expect("mkdir nested");
        let broad = store
            .create_project("Desktop".into(), vec![desktop.clone()])
            .expect("broad project");
        let anchored = store
            .create_project("sub".into(), vec![sub.clone()])
            .expect("anchored project");
        assert!(
            broad.position < anchored.position,
            "the broader project is older, so tier-2 would win without the assignment"
        );
        // Precondition: without an assignment, tier-2 nested grouping adopts
        // the nested folder into the broader project.
        assert_eq!(
            store
                .resolve_session_project("s-unassigned", &sub)
                .map(|project| project.id),
            Some(broad.id.clone())
        );

        assert_eq!(
            super::record_project_choice(&store, "s1", Some(&anchored.id), Some(&sub)),
            super::ProjectChoiceRecord::Written,
            "a successful choice write reports Written so the caller broadcasts the list change"
        );

        assert_eq!(
            store
                .resolve_session_project("s1", &sub)
                .map(|project| project.id),
            Some(anchored.id.clone()),
            "the tier-1 assignment beats the broader nested match"
        );
        assert!(
            store
                .get(&anchored.id)
                .and_then(|project| project.last_primary_root)
                .is_some(),
            "the picked root is also recorded as the remembered primary"
        );
        // No project id = no assignment, no memory write, no broadcast.
        assert_eq!(
            super::record_project_choice(&store, "s2", None, Some(&sub)),
            super::ProjectChoiceRecord::NotApplicable
        );
        assert_eq!(store.assignment_of("s2"), None);
        let _ = std::fs::remove_dir_all(&desktop);
    }
}
