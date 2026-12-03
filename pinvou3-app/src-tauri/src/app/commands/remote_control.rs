use base64::Engine as _;
use serde::Serialize;
use serde_json::Value;
use std::fs::OpenOptions;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, State, Webview};

use crate::features::assistant::engine_pool::EnginePool;
use crate::features::codex_acp::workspace::{
    WorkspaceChanges, WorkspaceDiff, WorkspaceEntry, WorkspaceListing, WorkspacePreview,
};
use crate::features::codex_acp::{
    AcpEventEnvelope, AcpPool, AgentBackend, CodexAcpPendingElicitation, CodexAcpPendingPermission,
    CodexAcpSessionInfo, project_acp_elicitation_request_for_web,
    project_acp_permission_request_for_web, project_acp_value_for_web,
};
use crate::features::remote_control::{MAX_TRANSFER_CHUNK_BYTES, file_access, manager};
use crate::features::remote_control::{
    RemoteControlManager, WebAccessInfo, WebAccessStatus, WebAccessStopOutcome,
};
use crate::features::sessions::SessionStore;
use crate::platform::prefs::UserPrefs;

const MAX_WEB_ARTIFACT_RPC_BYTES: usize = 2 * 1024 * 1024;
const WEB_SESSION_SERIALIZATION_HEADROOM: usize = 1024 * 1024;
const DEFAULT_WEB_ACP_TIMELINE_PAGE_EVENTS: usize = 128;
const MAX_WEB_ACP_TIMELINE_PAGE_EVENTS: usize = 256;
// Keep ample room for the RPC envelope below manager::MAX_RPC_RESPONSE_BYTES.
const MAX_WEB_ACP_TIMELINE_PAGE_BYTES: usize = 1024 * 1024;
const MAX_WEB_ACP_TIMELINE_EVENT_BYTES: usize = MAX_WEB_ACP_TIMELINE_PAGE_BYTES;

fn web_acp_agent_id(agent_id: Option<String>) -> Result<String, String> {
    let backend = AgentBackend::parse(agent_id.as_deref().or(Some("codex")))
        .map_err(|error| format!("Unsupported Web ACP agent: {error:#}"))?;
    backend
        .agent_id()
        .map(str::to_owned)
        .ok_or_else(|| "Web code sessions support ACP agents only".to_string())
}

/// Stable error-code operations for `web_access_*` ACP commands. The wire
/// format `web_acp_{operation}_failed` is consumed by `acpErrors.js`;
/// `stable_web_error_codes_are_locked` pins the full list in Rust so a
/// rename fails on the Rust side instead of only in source-text regexes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebAcpOperation {
    SessionCreate,
    Cancel,
    Prompt,
    Timeline,
    SessionInfo,
    SetModel,
    SetMode,
    SetConfigOption,
    PendingPermissions,
    RespondPermission,
    PendingElicitations,
    RespondElicitation,
    ListSessions,
    ListAgents,
    AgentStatus,
}

impl WebAcpOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::SessionCreate => "session_create",
            Self::Cancel => "cancel",
            Self::Prompt => "prompt",
            Self::Timeline => "timeline",
            Self::SessionInfo => "session_info",
            Self::SetModel => "set_model",
            Self::SetMode => "set_mode",
            Self::SetConfigOption => "set_config_option",
            Self::PendingPermissions => "pending_permissions",
            Self::RespondPermission => "respond_permission",
            Self::PendingElicitations => "pending_elicitations",
            Self::RespondElicitation => "respond_elicitation",
            Self::ListSessions => "list_sessions",
            Self::ListAgents => "list_agents",
            Self::AgentStatus => "agent_status",
        }
    }
}

/// Stable error-code operations for `web_access_*` workspace commands, wire
/// format `web_workspace_{operation}_failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WebWorkspaceOperation {
    Listing,
    Search,
    Preview,
    Changes,
    Diff,
}

impl WebWorkspaceOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::Listing => "listing",
            Self::Search => "search",
            Self::Preview => "preview",
            Self::Changes => "changes",
            Self::Diff => "diff",
        }
    }
}

/// Stable error-code operations for generic `web_access_*` session commands,
/// wire format `web_session_{operation}_failed`. Native errors from the
/// session store may embed host paths; folding them keeps Relay responses
/// controlled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WebSessionOperation {
    ListSessions,
    ListArchivedSessions,
    CreateSession,
    Chat,
    LoadSessionChunk,
    GetOrCreateAuxSession,
    DiscardAuxSession,
    ResetAuxSession,
    ListHostFiles,
    IngestFile,
    ReadConversationAttachmentChunk,
    ReadArtifactChunk,
    ArtifactAccess,
}

impl WebSessionOperation {
    fn as_str(self) -> &'static str {
        match self {
            Self::ListSessions => "list_sessions",
            Self::ListArchivedSessions => "list_archived_sessions",
            Self::CreateSession => "create_session",
            Self::Chat => "chat",
            Self::LoadSessionChunk => "load_session_chunk",
            Self::GetOrCreateAuxSession => "get_or_create_aux_session",
            Self::DiscardAuxSession => "discard_aux_session",
            Self::ResetAuxSession => "reset_aux_session",
            Self::ListHostFiles => "list_host_files",
            Self::IngestFile => "ingest_file",
            Self::ReadConversationAttachmentChunk => "read_conversation_attachment_chunk",
            Self::ReadArtifactChunk => "read_artifact_chunk",
            Self::ArtifactAccess => "artifact_access",
        }
    }
}

/// Shared implementation of the three `web_*_result` folders: the log keeps
/// only the group label + operation name + underlying error, while the
/// outbound wire code is fixed at `{prefix}_{operation}_failed`, never
/// leaking host paths or other underlying error detail.
/// `stable_web_error_codes_are_locked` pins every wire code.
fn web_operation_result<T, E: std::fmt::Display>(
    log_label: &str,
    prefix: &str,
    operation: &'static str,
    result: Result<T, E>,
) -> Result<T, String> {
    result.map_err(|error| {
        log::warn!("[remote_control] {log_label} {operation} failed: {error:#}");
        format!("{prefix}_{operation}_failed")
    })
}

pub(super) fn web_session_result<T, E: std::fmt::Display>(
    operation: WebSessionOperation,
    result: Result<T, E>,
) -> Result<T, String> {
    result.map_err(|error| {
        // 原生链（store 链内嵌宿主路径）在折叠前先落桌面日志，浏览器只收稳定码。
        log::warn!(
            "[remote_control] Web session {} failed: {error:#}",
            operation.as_str()
        );
        format!("web_session_{}_failed", operation.as_str())
    })
}

/// Fold an already-materialized native error into its stable
/// `web_session_{operation}_failed` wire code. Companion to
/// [`web_session_result`] for call sites that hold the error outside a
/// `Result` (e.g. after combining a rollback failure): the raw chain is
/// desktop-log-only, the browser receives the code. Mirrors the
/// `web_*_result` helpers' log-and-format shape directly — the helper
/// only ever receives `Err`, and `unwrap_err` is denied in production code.
fn fold_web_session_error(operation: WebSessionOperation, error: String) -> String {
    log::warn!(
        "[remote_control] Web session {} failed: {error}",
        operation.as_str()
    );
    format!("web_session_{}_failed", operation.as_str())
}

/// Chat failures fold to `web_session_chat_failed`, EXCEPT turn-gate busy
/// refusals: the engine bails with the bare `session_turn_in_progress` chain
/// (engine.rs), and the phone classifies that transient condition by code to
/// drive its remote-turn reconciliation (`includes("session_turn_in_progress")`)
/// and to show the right copy. Folding it into the generic chat code would
/// make a losing admission race indistinguishable from a hard failure, so it
/// keeps a dedicated stable code whose suffix preserves the classifier
/// substring; the raw chain stays desktop-log-only like every other fold.
/// Round-7 review: the judgment anchors on the reservation-segment prefix,
/// not a whole-chain substring — the caller-controllable session id charset
/// permits legitimate ids like `session_turn_in_progress`, which the load/
/// rollback segments would embed into the text; whole-chain substring
/// matching would misreport a hard failure as a retryable busy refusal. Busy
/// refusals enter the chain only via the `reserve Web chat turn: ` segment
/// (the engine bails only that one bare marker).
fn fold_web_chat_error(error: String) -> String {
    // 发送前图片能力拒绝(chat.rs 的 IMAGE_INPUT_UNSUPPORTED_ERROR /
    // IMAGE_INPUT_UNKNOWN_ERROR)是本仓自有的稳定码+三语指引文案,不是
    // 不可信原生链——不含宿主路径,透传是安全的。Web 前端
    // (platform/web/bridge.js displayTurnError)按 `image_input_unsupported`
    // 前缀 + 「能力未知」分流为两档本地化指引;折叠成 web_session_chat_failed
    // 会让手机端只看到通用失败而丢掉指引(round-14 评审 P3)。
    if error.starts_with("image_input_unsupported") {
        return error;
    }
    if error.contains("reserve Web chat turn: session_turn_in_progress") {
        log::warn!("[remote_control] Web session chat refused: turn already in progress");
        return "web_session_turn_in_progress".to_string();
    }
    fold_web_session_error(WebSessionOperation::Chat, error)
}

// 源码钉（round-14 评审 P3）：图片能力拒绝透传臂必须在 busy 臂之前存在——
// 删除透传臂后此钉即红（锁定测试的透传断言同守）。
// 注意：`fold_web_chat_error` 的生产体以 `image_input_unsupported` 前缀开头
// 判定，锁定测试断言 UNSUPPORTED/UNKNOWN 原文透传。
const IMAGE_PASSTHROUGH_ARM: &str = "if error.starts_with(\"image_input_unsupported\")";

fn web_workspace_result<T, E: std::fmt::Display>(
    operation: WebWorkspaceOperation,
    result: Result<T, E>,
) -> Result<T, String> {
    result.map_err(|error| {
        log::warn!(
            "[remote_control] Web workspace {} failed: {error:#}",
            operation.as_str()
        );
        format!("web_workspace_{}_failed", operation.as_str())
    })
}

fn web_acp_result<T, E: std::fmt::Display>(
    operation: WebAcpOperation,
    result: Result<T, E>,
) -> Result<T, String> {
    result.map_err(|error| {
        log::warn!(
            "[remote_control] Web ACP {} failed: {error:#}",
            operation.as_str()
        );
        format!("web_acp_{}_failed", operation.as_str())
    })
}

/// The Web access bridge answers only to the main desktop WebView: browser
/// tab child WebViews (agent-browser-*) and auxiliary windows (reader, pet,
/// detached shells) are rejected even if their content could reach IPC.
fn is_main_webview_label(label: &str) -> bool {
    label == "main"
}

/// The caller handle is injected as a `Webview`, not a `WebviewWindow`: the
/// main window hosts browser-tab child WebViews (agent-browser-*), and
/// Tauri's single-WebView `WebviewWindow` injection fails once any tab
/// exists, which used to take the whole bridge down while tabs were open.
fn require_main_webview(webview: &Webview) -> Result<(), String> {
    if is_main_webview_label(webview.label()) {
        Ok(())
    } else {
        Err("Web access bridge is restricted to the main desktop WebView".to_string())
    }
}

#[tauri::command]
pub fn web_access_enable(
    allow_host_workspace: Option<bool>,
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<WebAccessInfo, String> {
    require_main_webview(&webview)?;
    manager.start(allow_host_workspace.unwrap_or(false))
}

#[tauri::command]
pub fn web_access_disable(
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<WebAccessStopOutcome, String> {
    // 停链与启用同口径:辅助 WebView(code-reader/宠物等)里的脚本不得
    // 静默切断用户的远程链接。
    require_main_webview(&webview)?;
    manager.stop_current()
}

/// Same caliber as enable/revoke: the status payload carries a pairing URL
/// containing an access_token fragment and rotation rewrites credentials — both
/// belong only to the main WebView's settings entrance; auxiliary WebViews such as
/// reader/pet must not trigger or poll it.
#[tauri::command]
pub fn web_access_status(
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<WebAccessStatus, String> {
    require_main_webview(&webview)?;
    Ok(manager.status())
}

#[tauri::command]
pub fn web_access_rotate(
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<WebAccessInfo, String> {
    require_main_webview(&webview)?;
    manager.refresh()
}

/// Desktop-only consent surface: take back the host-folder authorization
/// without stopping the link. The phone can never flip consent — this command
/// is main-WebView-gated like `web_access_enable` and absent from the Web
/// access policy.
#[tauri::command]
pub fn web_access_revoke_host_workspace(
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<WebAccessInfo, String> {
    require_main_webview(&webview)?;
    manager.revoke_host_workspace()
}

/// Desktop-only readiness handshake. It is intentionally absent from the Web
/// command allowlist.
#[tauri::command]
pub fn web_access_bridge_ready(
    generation: String,
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<(), String> {
    require_main_webview(&webview)?;
    manager.mark_frontend_ready(generation)
}

/// Persist the dispatch ACK before the desktop WebView invokes any command.
/// This command is desktop-only and intentionally absent from the Web policy.
#[tauri::command]
pub fn web_access_rpc_begin(
    request_id: String,
    generation: String,
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<bool, String> {
    require_main_webview(&webview)?;
    manager.begin_rpc(&request_id, &generation)
}

/// Complete an allowlisted RPC previously emitted to the authoritative
/// desktop WebView as `web_access:rpc_request`.
#[tauri::command]
pub fn web_access_rpc_respond(
    request_id: String,
    generation: String,
    ok: bool,
    result: Option<Value>,
    error: Option<String>,
    error_code: Option<String>,
    error_category: Option<String>,
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<(), String> {
    require_main_webview(&webview)?;
    manager.complete_rpc(
        &request_id,
        &generation,
        ok,
        result,
        error,
        error_code,
        error_category,
    )
}

/// Publish a subscribed application event that is only observable in the
/// desktop WebView layer. Engine and watcher events continue to use
/// `forward_app_event` directly and are de-duplicated by source.
#[tauri::command]
pub fn web_access_publish_event(
    event: String,
    payload: Value,
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<(), String> {
    require_main_webview(&webview)?;
    manager.publish_frontend_event(&event, payload)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebHostFileListing {
    #[serde(flatten)]
    listing: file_access::HostFileListing,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_handle: Option<String>,
}

/// Browse the desktop host filesystem for the WebUI file picker. Directory
/// mode may request an opaque workspace capability for the validated current
/// directory; native host paths are never accepted by ACP Web RPCs.
///
/// Errors fold to the stable `web_session_list_host_files_failed` wire code
/// (round-21 review M3): list_host_files' error arms carry desktop-absolute paths —
/// with `path` absent the default enumerates `$HOME`, and the canonicalization arm
/// echoes the resolved desktop path — a bare `?` would pass these details through
/// bridge/relay to the phone side. (Round-22 review MAJOR-1: the grant-minting arm
/// in the same command body carries paths too — `issue_web_workspace_grant`'s
/// validate_browsable_path canonicalization arm, the directory validation arm, and
/// the identity-collection arm all carry `path.display()`/canonical spellings;
/// TOCTOU (the directory deleted/swapped between listing and minting) or a Windows
/// identity-collection failure both hit them — they must fold the same way as this
/// command's enumeration arm.) Both legs' raw chains land only in desktop logs
/// (web_operation_result's log::warn).
#[tauri::command]
pub fn web_access_list_host_files(
    path: Option<String>,
    issue_workspace_handle: Option<bool>,
    webview: Webview,
    manager: State<'_, RemoteControlManager>,
) -> Result<WebHostFileListing, String> {
    // 手机侧文件选择器经 Web RPC 调度,由主 WebView 的 bridge invoke(标签
    // 即 main,放行);此 gate 拦截的是桌面辅助 WebView 直接 invoke 浏览
    // $HOME 的路径。
    require_main_webview(&webview)?;
    let listing = web_session_result(
        WebSessionOperation::ListHostFiles,
        file_access::list_host_files(path),
    )?;
    let workspace_handle = issue_workspace_handle
        .unwrap_or(false)
        .then(|| {
            web_session_result(
                WebSessionOperation::ListHostFiles,
                manager.issue_web_workspace_grant(&listing.path),
            )
        })
        .transpose()?;
    Ok(WebHostFileListing {
        listing,
        workspace_handle,
    })
}

#[tauri::command]
pub async fn web_access_list_sessions(
    store: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
    projects: State<'_, crate::features::projects::ProjectStore>,
) -> Result<Vec<super::sessions::SessionListItem>, String> {
    let mut sessions = web_session_result(
        WebSessionOperation::ListSessions,
        super::sessions::list_sessions(store, acp_pool, projects).await,
    )?;
    super::sessions::project_session_list_for_web(&mut sessions);
    Ok(sessions)
}

#[tauri::command]
pub async fn web_access_list_archived_sessions(
    store: State<'_, SessionStore>,
) -> Result<Vec<super::sessions::HiddenSessionListItem>, String> {
    let mut sessions = web_session_result(
        WebSessionOperation::ListArchivedSessions,
        super::sessions::list_archived_sessions(store).await,
    )?;
    for session in &mut sessions {
        session.metadata = super::codex::redact_session_metadata_for_web(session.metadata.clone());
    }
    Ok(sessions)
}

/// WebUI navigation owns an independent selected Session. These wrappers
/// intentionally never mutate the desktop process-wide `SessionStore.active`
/// pointer used by the native window.
#[tauri::command]
pub async fn web_access_create_session(
    app: AppHandle,
    store: State<'_, SessionStore>,
    pool: State<'_, EnginePool>,
    projects: State<'_, crate::features::projects::ProjectStore>,
) -> Result<WebSessionMetadata, String> {
    let metadata = web_session_result(
        WebSessionOperation::CreateSession,
        // Web-side P1 has only temporary / single-root sessions (§9.8): no
        // keychain, no project-memory writes.
        super::sessions::create_session(Some(false), None, None, None, app, store, pool, projects)
            .await,
    )?;
    let transcript_revision = web_session_result(
        WebSessionOperation::CreateSession,
        crate::features::sessions::transcript_revision(&[])
            .map_err(|error| format!("create empty transcript revision: {error:#}")),
    )?;
    Ok(WebSessionMetadata::project(metadata, transcript_revision))
}

/// Preserve the native `SessionMetadata` response shape while adding the
/// browser-only optimistic-concurrency token.
#[derive(Debug, Serialize)]
pub struct WebSessionMetadata {
    #[serde(flatten)]
    metadata: deepseek_tui::session_manager::SessionMetadata,
    transcript_revision: String,
}

impl WebSessionMetadata {
    fn project(
        metadata: deepseek_tui::session_manager::SessionMetadata,
        transcript_revision: String,
    ) -> Self {
        Self {
            metadata: super::codex::redact_session_metadata_for_web(metadata),
            transcript_revision,
        }
    }
}

/// Browser projection of a saved chat. Keep this allowlist explicit so newly
/// added desktop-only SavedSession fields cannot cross the Relay by default.
#[derive(Serialize)]
struct WebSavedSession<'a> {
    metadata: deepseek_tui::session_manager::SessionMetadata,
    messages: &'a [deepseek_tui::models::Message],
    artifacts: Vec<deepseek_tui::artifacts::ArtifactRecord>,
    transcript_revision: &'a str,
}

impl<'a> WebSavedSession<'a> {
    fn project(
        session: &'a deepseek_tui::session_manager::SavedSession,
        artifact_roots: &[PathBuf],
        transcript_revision: &'a str,
    ) -> Self {
        Self {
            metadata: super::codex::redact_session_metadata_for_web(session.metadata.clone()),
            messages: &session.messages,
            artifacts: session
                .artifacts
                .iter()
                .filter_map(|artifact| {
                    let storage_path = if artifact.storage_path.is_absolute()
                        || is_absolute_host_path(&artifact.storage_path.to_string_lossy())
                    {
                        artifact_roots.iter().find_map(|root| {
                            web_artifact_storage_path(&artifact.storage_path, root)
                        })?
                    } else {
                        safe_relative_web_path(&artifact.storage_path.to_string_lossy())?
                    };
                    let mut projected = artifact.clone();
                    projected.storage_path = storage_path;
                    Some(projected)
                })
                .collect(),
            transcript_revision,
        }
    }
}

fn is_absolute_host_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    Path::new(path).is_absolute()
        // `Path::is_absolute` follows the build host's syntax. A POSIX path
        // received from a saved cross-platform Session is therefore not
        // absolute on Windows unless we recognize its leading slash here.
        || path.starts_with('/')
        || path.starts_with("\\\\")
        || path.starts_with("//")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

fn normalized_host_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    let normalized = if normalized
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("//?/UNC/"))
    {
        format!("//{}", &normalized[8..])
    } else if let Some(stripped) = normalized.strip_prefix("//?/") {
        stripped.to_string()
    } else {
        normalized
    };
    if normalized == "/" {
        normalized
    } else {
        normalized.trim_end_matches('/').to_string()
    }
}

fn safe_relative_web_path(path: &str) -> Option<PathBuf> {
    if path.is_empty() || is_absolute_host_path(path) {
        return None;
    }
    let normalized = path.replace('\\', "/");
    let mut components = Vec::new();
    for component in normalized.split('/') {
        match component {
            "" | "." => {}
            ".." => return None,
            component => components.push(component),
        }
    }
    (!components.is_empty()).then(|| PathBuf::from(components.join("/")))
}

fn web_artifact_storage_path(storage_path: &Path, workspace: &Path) -> Option<PathBuf> {
    let storage_path = storage_path.to_string_lossy();
    if !is_absolute_host_path(&storage_path) {
        return safe_relative_web_path(&storage_path);
    }

    let workspace = workspace.to_string_lossy();
    if !is_absolute_host_path(&workspace) {
        return None;
    }
    let storage_path = normalized_host_path(&storage_path);
    let workspace = normalized_host_path(&workspace);
    let prefix = if workspace == "/" {
        "/".to_string()
    } else {
        format!("{workspace}/")
    };
    let windows_style = workspace.starts_with("//")
        || workspace
            .as_bytes()
            .get(1)
            .is_some_and(|separator| *separator == b':');
    let prefix_matches = storage_path.get(..prefix.len()).is_some_and(|candidate| {
        if windows_style {
            candidate.eq_ignore_ascii_case(&prefix)
        } else {
            candidate == prefix
        }
    });
    // Legacy absolute records are useful to WebUI only when they can be
    // represented by the same session-scoped relative artifact authority.
    prefix_matches
        .then(|| &storage_path[prefix.len()..])
        .and_then(safe_relative_web_path)
}

#[derive(Debug, Serialize)]
pub struct SessionDataChunk {
    pub download_id: String,
    pub offset: u64,
    pub total: u64,
    pub data_base64: String,
    pub eof: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcript_revision: Option<String>,
}

/// Serialize a Session on the desktop and transfer it in bounded chunks. A
/// full SavedSession can exceed Relay's frame ceiling after a long history.
///
/// Every error path folds into the stable `web_session_load_session_chunk_failed`
/// code: the native chain (store errors embed host paths, e.g. the sessions
/// directory) goes to the desktop log only.
#[tauri::command]
pub async fn web_access_load_session_chunk(
    id: String,
    download_id: Option<String>,
    requested_download_id: Option<String>,
    offset: u64,
    limit: Option<usize>,
    manager: State<'_, RemoteControlManager>,
    store: State<'_, SessionStore>,
) -> Result<SessionDataChunk, String> {
    web_session_result(
        WebSessionOperation::LoadSessionChunk,
        load_session_chunk_inner(
            id,
            download_id,
            requested_download_id,
            offset,
            limit,
            manager,
            store,
        )
        .await,
    )
}

async fn load_session_chunk_inner(
    id: String,
    download_id: Option<String>,
    requested_download_id: Option<String>,
    offset: u64,
    limit: Option<usize>,
    manager: State<'_, RemoteControlManager>,
    store: State<'_, SessionStore>,
) -> Result<SessionDataChunk, String> {
    let started = std::time::Instant::now();
    crate::features::sessions::validate_session_id(&id)
        .map_err(|error| format!("invalid Session id: {error:#}"))?;
    let limit = limit.unwrap_or(manager::MAX_SESSION_CHUNK_BYTES);
    if limit == 0 || limit > manager::MAX_SESSION_CHUNK_BYTES {
        return Err(format!(
            "Session chunk limit must be between 1 and {}",
            manager::MAX_SESSION_CHUNK_BYTES
        ));
    }
    let offset = usize::try_from(offset).map_err(|_| "Session offset is too large".to_string())?;
    let (download_id, transcript_revision) = match download_id {
        Some(download_id) if !download_id.trim().is_empty() => (download_id, None),
        _ => {
            if offset != 0 {
                return Err("Session download id is required after the first chunk".into());
            }
            let persisted_size = store
                .persisted_size(&id)
                .map_err(|error| format!("inspect Session {id}: {error:#}"))?;
            let persisted_size = usize::try_from(persisted_size)
                .map_err(|_| "Session payload is too large for this platform".to_string())?;
            let reserved_bytes = persisted_size
                .checked_add(WEB_SESSION_SERIALIZATION_HEADROOM)
                .ok_or_else(|| "Session payload size overflow".to_string())?;
            let reservation = manager.begin_web_session_download(
                &id,
                requested_download_id.as_deref(),
                reserved_bytes,
            )?;
            let output_file = reservation.try_clone_writer()?;
            let store = store.inner().clone();
            let session_id = id.clone();
            let revision = tokio::task::spawn_blocking(move || -> Result<String, String> {
                let saved = store
                    .load(&session_id)
                    .map_err(|error| format!("load Session {session_id}: {error:#}"))?;
                let revision = crate::features::sessions::transcript_revision(&saved.messages)
                    .map_err(|error| {
                        format!("compute Session {session_id} transcript revision: {error:#}")
                    })?;
                let artifact_roots = [
                    store
                        .ledger_root(&session_id)
                        .map_err(|error| format!("resolve Session workspace ledger: {error:#}"))?,
                    crate::platform::paths::session_artifacts_dir(&session_id),
                ];
                let mut writer = BufWriter::new(output_file);
                serde_json::to_writer(
                    &mut writer,
                    &WebSavedSession::project(&saved, &artifact_roots, &revision),
                )
                .map_err(|error| format!("serialize Session {session_id}: {error}"))?;
                writer
                    .flush()
                    .map_err(|error| format!("flush serialized Session {session_id}: {error}"))?;
                Ok(revision)
            })
            .await
            .map_err(|error| format!("prepare Session {id} download task: {error}"))??;
            (reservation.commit()?, Some(revision))
        }
    };
    let chunk = manager.read_web_session_download(&download_id, &id, offset, limit)?;
    if offset == 0 || chunk.eof {
        crate::features::sessions::diagnostics::record_backend(
            "web_session_chunk_served",
            serde_json::json!({
                "session_id": id,
                "download_id": download_id,
                "offset": offset,
                "chunk_bytes": chunk.data.len(),
                "total_bytes": chunk.total,
                "eof": chunk.eof,
                "transcript_revision": transcript_revision,
                "elapsed_ms": started.elapsed().as_millis(),
            }),
        );
    }
    Ok(SessionDataChunk {
        download_id,
        offset: offset as u64,
        total: chunk.total as u64,
        data_base64: base64::engine::general_purpose::STANDARD.encode(chunk.data),
        eof: chunk.eof,
        transcript_revision,
    })
}

/// The cancel gate re-uses the mint-side ownership rule
/// (`manager::is_owned_session_download_id`, the same validator
/// `begin_web_session_download` issues ids through). The former hand-rolled
/// check here was laxer (no `download_` prefix, 8-char floor) — behaviorally
/// nil since `cancel_web_session_download` is a keyed lookup, but two rules
/// for one token class is drift waiting to happen.
fn ensure_owned_session_download_id(download_id: &str) -> Result<(), String> {
    if manager::is_owned_session_download_id(download_id) {
        return Ok(());
    }
    Err("invalid Session download id".into())
}

/// Idempotently release a browser Session download that did not reach EOF.
/// This is a separate bounded command because a dropped Relay connection can
/// leave the desktop-side temporary file alive after the browser has stopped
/// requesting chunks.
#[tauri::command]
pub fn web_access_cancel_session_download(
    id: String,
    download_id: String,
    manager: State<'_, RemoteControlManager>,
) -> Result<bool, String> {
    crate::features::sessions::validate_session_id(&id)
        .map_err(|error| format!("invalid Session id: {error:#}"))?;
    ensure_owned_session_download_id(&download_id)?;
    manager.cancel_web_session_download(&download_id, &id)
}

/// Parse a desktop-host file without returning its extracted markdown to the
/// browser. The opaque handle is resolved only by `web_access_chat`.
///
/// Errors fold to the stable `web_session_ingest_file_failed` wire code
/// (round-22 review MAJOR-2): ingest_file's validation arms carry canonicalized
/// desktop-absolute paths (`path {} is not a file`/`is not readable` echo the
/// resolved spelling; a symlink alias resolves to its real target), and a bare `?`
/// would pass these details — Chinese originals included — through bridge/relay
/// onto the phone side's attachment chip. The raw chain lands only in desktop logs.
///
/// Round-23 review addendum (consumer side): the folded code falls through the ACP
/// channel's controlled-error regex to generic failure copy; the web chat attachment
/// chip also renders generic failure copy — the desktop chat's specific copy for
/// sensitive-path refusals deliberately does not cross the relay (privacy-positive);
/// consumers do not special-case it.
#[tauri::command]
pub async fn web_access_ingest_file(
    path: String,
    manager: State<'_, RemoteControlManager>,
) -> Result<manager::WebAttachmentSummary, String> {
    let result = web_session_result(
        WebSessionOperation::IngestFile,
        super::files::ingest_file(path).await,
    )?;
    manager.cache_web_attachment(result)
}

/// Receive one bounded chunk of a browser-device file. Relay only forwards the
/// chunk frames; on the final `commit` the bytes land in a short-lived staging
/// directory, run through the shared ingest pipeline, and come back as the same
/// opaque `WebAttachmentSummary` the host-file flow returns. Nothing survives
/// past attachment consumption, eviction, or endpoint teardown.
///
/// Round-23 review addendum: this command's append arm and the ingest-side cache
/// arm (manager text) still egress as original single-language (zh) text — the same
/// disease class as the round-22-disclosed tasks.rs CRUD family (static path-free
/// copy predating this chain), handled in the established follow-up lane and not
/// smuggled into this chain. Round-24 review correction: the tasks.rs family's
/// "path-free" characterization only holds for the CRUD members' static copy — the
/// same family's runs-listing command (list_scheduled_task_runs) had an error chain
/// carrying `<home>/...` absolute paths, folded in this chain in round-24 (see
/// tasks.rs's list_scheduled_task_runs_arms_fold_storage_prefixes); the CRUD
/// members remained disclosed per-lane, with whether their error chains carry
/// paths subject to follow-up audit rather than a blanket "path-free". Round-25
/// review correction: runs-listing was not the only leaking member — the same lane
/// (non-CRUD read/write lane) commands list_scheduled_tasks / read_scheduled_task /
/// list_scheduled_runs carried the same batch of automation-chain paths, folded in
/// this chain in round-25 (see tasks.rs's
/// scheduled_read_list_commands_arms_fold_storage_prefixes). Round-27 review
/// executed round-25's disclosed "follow-up audit" and confirmed the CRUD/mutation
/// members (create/update/delete/pause/resume/pin/run-now/mark-viewed) also carry
/// absolute paths through the same carriers (ensure_*_workspace's
/// workspace.display(), automation_manager's save/delete/read path.display(), the
/// kind sidecar's path.display()) — in round-27 this chain folded all eight
/// members' exits (see tasks.rs's
/// scheduled_crud_commands_arms_fold_storage_prefixes). The tasks.rs family is now
/// folded on every lane; the only residual is the attachment upload/cache arms'
/// static path-free copy.
#[tauri::command]
pub async fn web_access_upload_attachment_chunk(
    upload_id: String,
    file_name: String,
    offset: usize,
    total: usize,
    data_base64: String,
    commit: bool,
    sha256: Option<String>,
    manager: State<'_, RemoteControlManager>,
) -> Result<Option<manager::WebAttachmentSummary>, String> {
    // Base64 decode + 256 KiB chunk cap intentionally mirrors the desktop
    // draft-upload command in app/commands/files.rs, but with its own cap
    // constant (MAX_TRANSFER_CHUNK_BYTES) and wire copy; the flows enforce
    // their caps in different layers and are not unified.
    let data = base64::engine::general_purpose::STANDARD
        .decode(data_base64)
        .map_err(|error| format!("decode attachment upload chunk: {error}"))?;
    if data.len() > MAX_TRANSFER_CHUNK_BYTES {
        return Err("attachment upload chunk exceeds 256 KiB".into());
    }
    let Some((file_name, bytes)) = manager.append_web_attachment_upload(
        &upload_id,
        &file_name,
        offset,
        total,
        &data,
        commit,
        sha256.as_deref(),
    )?
    else {
        return Ok(None);
    };
    let staging_dir = manager::web_attachment_uploads_base().join(format!(
        "{}{}",
        manager::WEB_ATTACHMENT_UPLOAD_DIR_PREFIX,
        crate::features::remote_control::short_token(24)
    ));
    let ingest_dir = staging_dir.clone();
    let ingested = tokio::task::spawn_blocking(move || -> Result<_, String> {
        std::fs::create_dir_all(&ingest_dir)
            .map_err(|error| format!("create attachment upload dir: {error}"))?;
        let path = ingest_dir
            .join(crate::features::files::file_ingest::sanitize_upload_filename(&file_name));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("write uploaded attachment: {error}"))?;
        file.write_all(&bytes)
            .map_err(|error| format!("write uploaded attachment: {error}"))?;
        crate::features::files::file_ingest::ingest_attachment(&path)
    })
    .await
    .map_err(|error| format!("ingest uploaded attachment task: {error}"))
    .and_then(std::convert::identity);
    ingested
        .and_then(|result| manager.cache_web_attachment_from_upload(result, staging_dir.clone()))
        .map(Some)
        .inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&staging_dir);
        })
}

/// Cancel an in-progress browser-device upload and release its desktop buffer.
/// Idempotent so a late cancel after commit or expiry stays silent.
#[tauri::command]
pub fn web_access_abort_attachment_upload(
    upload_id: String,
    manager: State<'_, RemoteControlManager>,
) -> Result<(), String> {
    manager.abort_web_attachment_upload(&upload_id);
    Ok(())
}

/// Release a parsed attachment after the browser removes its chip. If a chat
/// turn already reserved the handle, cleanup is deferred until that turn
/// finishes so the engine keeps a stable source path.
#[tauri::command]
pub fn web_access_discard_attachment(
    handle: String,
    manager: State<'_, RemoteControlManager>,
) -> Result<(), String> {
    manager.discard_web_attachment(&handle)
}

/// Read a bounded chunk from an attachment already referenced by a saved
/// conversation message. The browser never receives or supplies a host path.
/// Both the resolver (session-store chains embed host paths) and the chunk
/// reader (open/stat errors embed the resolved absolute path) fold into the
/// stable `web_session_read_conversation_attachment_chunk_failed` code; the
/// raw chains are desktop-log-only.
#[tauri::command]
pub async fn web_access_read_conversation_attachment_chunk(
    session_id: String,
    message_index: usize,
    attachment_index: usize,
    basename: String,
    display_text: String,
    offset: u64,
    limit: Option<usize>,
    store: State<'_, SessionStore>,
) -> Result<file_access::ArtifactChunk, String> {
    let chunk = async {
        let path = super::files::resolve_conversation_attachment_path(
            &store,
            &session_id,
            message_index,
            attachment_index,
            &basename,
            &display_text,
        )?;
        file_access::read_resolved_file_chunk(&path, offset, limit)
    }
    .await;
    web_session_result(WebSessionOperation::ReadConversationAttachmentChunk, chunk)
}

/// Materialize a draft Web conversation and admit its first turn as one
/// idempotent RPC. The Relay request ledger guarantees that reconnecting with
/// the same client_request_id cannot create or submit the turn twice.
///
/// Every failure path folds into the stable `web_session_create_session_failed`
/// / `web_session_chat_failed` codes: the native chains (store errors embed
/// host paths, attachment-handle refusals are raw manager text) go to the
/// desktop log only.
#[tauri::command]
pub async fn web_access_create_session_and_chat(
    message: String,
    attachment_handles: Option<Vec<String>>,
    restrict_tools: Option<bool>,
    title_text: Option<String>,
    manager: State<'_, RemoteControlManager>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
    app: AppHandle,
) -> Result<WebSessionMetadata, String> {
    web_access_first_turn(
        message,
        attachment_handles,
        restrict_tools,
        title_text,
        None,
        &manager,
        &pool,
        &store,
        &app,
    )
    .await
}

/// The separate command advertises saved-model support through capability
/// negotiation. Older hosts cannot silently ignore the selected model.
#[tauri::command]
pub async fn web_access_create_session_and_chat_with_model(
    message: String,
    attachment_handles: Option<Vec<String>>,
    restrict_tools: Option<bool>,
    title_text: Option<String>,
    model_id: String,
    manager: State<'_, RemoteControlManager>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
    app: AppHandle,
) -> Result<WebSessionMetadata, String> {
    web_access_first_turn(
        message,
        attachment_handles,
        restrict_tools,
        title_text,
        Some(&model_id),
        &manager,
        &pool,
        &store,
        &app,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn web_access_first_turn(
    message: String,
    attachment_handles: Option<Vec<String>>,
    restrict_tools: Option<bool>,
    title_text: Option<String>,
    local_model_id: Option<&str>,
    manager: &RemoteControlManager,
    pool: &EnginePool,
    store: &SessionStore,
    app: &AppHandle,
) -> Result<WebSessionMetadata, String> {
    let transcript_revision = web_session_result(
        WebSessionOperation::CreateSession,
        crate::features::sessions::transcript_revision(&[])
            .map_err(|error| format!("create empty transcript revision: {error:#}")),
    )?;
    // 本 PR 的标题回填需要 mut：捕获 metadata 后仍会补读会话回填 title。
    let mut metadata = if let Some(id) = local_model_id {
        let prefs = UserPrefs::load();
        // 模型选择发生在任何 turn 预留之前：这里的失败是硬失败，不得经
        // fold_web_chat_error 误判成 `web_session_turn_in_progress`（否则
        // model_id 这类调用方可控字符串就能把硬失败伪装成忙拒绝，驱动对
        // 从未准入 turn 的远端和解）。与同函数其余 pre-admission 腿一致，
        // 走 create_session 稳定码折叠，原生链只落桌面日志。
        let model = web_session_result(
            WebSessionOperation::CreateSession,
            super::settings::require_local_model_selection(prefs.model_by_id(id), id)
                .map_err(|error| format!("select local model: {error:#}")),
        )?;
        // The explicit binding is persisted before the session is discoverable.
        web_session_result(
            WebSessionOperation::CreateSession,
            store
                .create_new(
                    model.model.clone(),
                    Some(model.id.clone()),
                    pool.bridge.workspace.clone(),
                )
                .map_err(|error| format!("create session with selected model: {error:#}")),
        )?
        .metadata
    } else {
        web_session_result(
            WebSessionOperation::CreateSession,
            super::sessions::create_session_record(false, store, pool, None),
        )?
    };
    let session_id = metadata.id.clone();

    if let Err(error) = web_access_chat_for_session(
        message,
        attachment_handles,
        session_id.clone(),
        restrict_tools,
        title_text,
        manager,
        pool,
        store,
        app,
    )
    .await
    {
        if local_model_id.is_some() {
            // The bound record may have been discovered by another client
            // through a concurrent history read. Keep it on admission failure.
            super::sessions::emit_session_event(
                app,
                "session:list_changed",
                &session_id,
                "created",
            );
            // 与 rollback 分支同一条折叠不变量：原生链（store 链内嵌宿主路径、
            // 附件句柄 zh 原文）只落桌面日志，浏览器只收稳定码；busy 拒绝经
            // fold_web_chat_error 的专用臂保留 `web_session_turn_in_progress`。
            return Err(fold_web_chat_error(error));
        }
        // Roll back through the gated, aux-aware pool delete (the same path
        // delete_session uses): a bare store.delete would leave an aux engine
        // bound to this session running as a handle-less orphan, and would
        // skip the turn gate (round-13 M-B).
        let rollback = pool
            .delete_chat_session(&session_id)
            .await
            .map_err(|rollback_error| format!("rollback Session {session_id}: {rollback_error:#}"));
        // The chat may have already run (possibly past start_turn):
        // process-level residual keys such as the timing queue / pending
        // user input are cleaned uniformly by the SessionPurgedHook fired
        // from store.delete, matching the delete_session command.
        let chat_error = match rollback {
            Ok(()) => error,
            Err(rollback_error) => format!("{error}; {rollback_error}"),
        };
        return Err(fold_web_chat_error(chat_error));
    }

    super::sessions::emit_session_event(app, "session:list_changed", &session_id, "created");
    // 成功回执必须携带写题后的标题（round-14 评审 P2）：chat 内部的首条
    // 自动题名发生在上方捕获 metadata 之后，回执携带写题前的默认名会让远端
    // 侧栏把正确题名重新显示回默认。仅回填标题——其余字段捕获后未变，也
    // 不引入 list 路径之外的 redaction（脱敏）差异。
    // 补读失败不得转换为失败回执（2026-11-27 评审 P2）：此刻消息已受理、附件已
    // 结算、会话已建，返回 Err 会让浏览器按新 request id 重试并造成重复受理。
    // 回执退回捕获时的元数据（默认名），题名由既有同步（列表刷新 / chat:done
    // 对账 / persist 自动命名门）补齐。
    metadata.title = match store.load(&session_id) {
        Ok(session) => session.metadata.title,
        Err(_) => metadata.title,
    };
    Ok(WebSessionMetadata::project(metadata, transcript_revision))
}

/// Web-safe chat entry point: Session routing is mandatory and attachment
/// contents never cross Relay in either direction. Every failure path folds
/// into the stable `web_session_chat_failed` code (turn-gate busy refusals
/// keep their own `web_session_turn_in_progress` code — see
/// [`fold_web_chat_error`]) — store-load errors embed host paths,
/// turn-reservation refusals carry raw chains, and the attachment-handle
/// refusals are manager-side raw text — so the combined native chain is
/// desktop-log-only.
#[tauri::command]
pub async fn web_access_chat(
    message: String,
    attachment_handles: Option<Vec<String>>,
    session_id: String,
    restrict_tools: Option<bool>,
    title_text: Option<String>,
    manager: State<'_, RemoteControlManager>,
    pool: State<'_, EnginePool>,
    store: State<'_, SessionStore>,
    app: AppHandle,
) -> Result<(), String> {
    let outcome = web_access_chat_for_session(
        message,
        attachment_handles,
        session_id,
        restrict_tools,
        title_text,
        &manager,
        &pool,
        &store,
        &app,
    )
    .await;
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => Err(fold_web_chat_error(format!("{error:#}"))),
    }
}

/// Create a Web code Session from either a private temporary workspace or a
/// one-shot capability minted by the host-file picker. The browser never gets
/// to submit a native workspace path to this command.
#[tauri::command]
pub async fn web_access_create_codex_acp_session(
    workspace_handle: Option<String>,
    agent_id: Option<String>,
    manager: State<'_, RemoteControlManager>,
    store: State<'_, SessionStore>,
    pool: State<'_, EnginePool>,
    acp_pool: State<'_, AcpPool>,
    projects: State<'_, crate::features::projects::ProjectStore>,
) -> Result<deepseek_tui::session_manager::SessionMetadata, String> {
    let outcome = async {
        // Validate before consuming the one-shot workspace grant. A malformed
        // or desktop-only request must not burn a capability that the user selected.
        let agent_id = web_acp_agent_id(agent_id)?;
        let workspace_reservation = workspace_handle
            .as_deref()
            .map(|handle| manager.reserve_web_workspace_grant(handle))
            .transpose()?;
        let workspace_path = workspace_reservation
            .as_ref()
            .map(|reservation| reservation.path().to_path_buf());
        let result = {
            let verify_workspace = |path: &Path| {
                workspace_reservation
                    .as_ref()
                    .ok_or_else(|| "Web workspace authorization is missing".to_string())?
                    .verify_bound_path(path)?;
                // The user may have revoked authorization between reserve and bind:
                // re-check the flag at bind time so a reservation made before the
                // revocation cannot complete binding inside the TTL window.
                manager.require_host_workspace_authorized()
            };
            let workspace_verifier = workspace_reservation
                .as_ref()
                .map(|_| &verify_workspace as &(dyn Fn(&Path) -> Result<(), String> + Send + Sync));
            super::codex::create_codex_acp_session_with_workspace_binding(
                workspace_path,
                Some(agent_id),
                // Web workspace authorization channel: single root (the
                // authorized directory itself), no project-memory writes.
                None,
                None,
                store,
                pool,
                acp_pool,
                projects,
                workspace_verifier,
                // Web lane: no Tauri app handle — and project_id is None
                // here anyway (NotApplicable, nothing to broadcast).
                None,
            )
            .await
        };
        let metadata = match result {
            Ok(metadata) => metadata,
            Err(error) => {
                if workspace_reservation
                    .map(|reservation| manager.restore_web_workspace_grant(reservation))
                    .is_some_and(|restored| !restored)
                {
                    log::warn!("[remote_control] failed to restore Web workspace authorization after Session creation failure");
                }
                return Err(error);
            }
        };
        Ok(super::codex::redact_session_metadata_for_web(metadata))
    }
    .await;
    web_acp_result(WebAcpOperation::SessionCreate, outcome)
}

/// Session-bound Web workspace reads. Draft browsing is intentionally owned
/// by the host picker; once a code Session exists, its validated Session id is
/// the only authority used to resolve the workspace root.
#[tauri::command]
pub async fn web_access_list_codex_workspace(
    session_id: String,
    relative_path: Option<String>,
    acp_pool: State<'_, AcpPool>,
) -> Result<WorkspaceListing, String> {
    let result =
        super::codex::list_codex_workspace(Some(session_id), relative_path, None, acp_pool).await;
    web_workspace_result(WebWorkspaceOperation::Listing, result)
}

#[tauri::command]
pub async fn web_access_search_codex_workspace(
    session_id: String,
    query: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Vec<WorkspaceEntry>, String> {
    let result =
        super::codex::search_codex_workspace(Some(session_id), query, None, acp_pool).await;
    web_workspace_result(WebWorkspaceOperation::Search, result)
}

#[tauri::command]
pub async fn web_access_preview_codex_workspace_file(
    session_id: String,
    relative_path: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<WorkspacePreview, String> {
    let result =
        super::codex::preview_codex_workspace_file(Some(session_id), relative_path, None, acp_pool)
            .await;
    web_workspace_result(WebWorkspaceOperation::Preview, result)
}

#[tauri::command]
pub async fn web_access_get_codex_workspace_changes(
    session_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<WorkspaceChanges, String> {
    let result = super::codex::get_codex_workspace_changes(session_id, acp_pool).await;
    web_workspace_result(WebWorkspaceOperation::Changes, result)
}

#[tauri::command]
pub async fn web_access_get_codex_workspace_diff(
    session_id: String,
    relative_path: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<WorkspaceDiff, String> {
    let result = super::codex::get_codex_workspace_diff(session_id, relative_path, acp_pool).await;
    web_workspace_result(WebWorkspaceOperation::Diff, result)
}

#[tauri::command]
pub async fn web_access_cancel_codex_acp(
    session_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<(), String> {
    let result = super::codex::cancel_codex_acp(session_id, acp_pool).await;
    web_acp_result(WebAcpOperation::Cancel, result)
}

/// Web-safe ACP prompt entry point. Browser and host-picked attachments are
/// represented only by one-shot opaque handles; native paths and parsed
/// contents never cross Relay. The underlying ACP command remains the single
/// implementation of title, workspace-reference, and turn semantics.
#[tauri::command]
pub async fn web_access_codex_acp_prompt(
    session_id: String,
    message: String,
    attachment_handles: Option<Vec<String>>,
    workspace_references: Option<Vec<String>>,
    manager: State<'_, RemoteControlManager>,
    store: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
) -> Result<(), String> {
    let outcome = async {
        crate::features::sessions::validate_session_id(&session_id)
            .map_err(|error| format!("invalid ACP Session id: {error:#}"))?;
        store
            .load(&session_id)
            .map_err(|error| format!("load ACP Session {session_id}: {error:#}"))?;
        if !acp_pool.is_acp(&session_id) {
            return Err("当前会话不是 ACP 会话".to_string());
        }

        let attachment_handles = attachment_handles.unwrap_or_default();
        let (attachment_reservation, attachments) =
            manager.reserve_web_attachments(&attachment_handles)?;
        let staged = stage_uploaded_attachments(attachments, &session_id, &store);
        let (attachments, staged_sources) = match staged {
            Ok(staged) => staged,
            Err(error) => {
                if let Err(release_error) = manager.finish_web_attachment_reservation(
                    &attachment_reservation,
                    &attachment_handles,
                    false,
                ) {
                    // A failed release leaves the reservation handle parked
                    // ("already in use" on every later reserve) — the browser
                    // must see why its retry will fail; raw chains here are
                    // desktop-log-only (no host paths in this error).
                    log::warn!(
                        "[remote_control] failed to release web attachments after staging failure: {release_error}"
                    );
                }
                return Err(error);
            }
        };
        let result = super::codex::codex_acp_prompt_with_attachments(
            session_id,
            message,
            attachments,
            workspace_references.unwrap_or_default(),
            &store,
            &acp_pool,
        )
        .await;
        if result.is_err() {
            cleanup_staged_attachment_sources(&staged_sources);
        }
        let consume = result.is_ok();
        // The engine already accepted the turn: a failed release must never
        // mask the submission outcome with a false failure (the browser would
        // submit again). Only a failed non-consumed run surfaces the release
        // error alongside the original failure.
        if let Err(error) = manager.finish_web_attachment_reservation(
            &attachment_reservation,
            &attachment_handles,
            consume,
        ) {
            if consume {
                // The turn already went through; a parked reservation handle
                // would fail every later reserve with "already in use", so
                // the operator needs the release failure in the log even
                // though the submission outcome must stay a success.
                log::warn!("[remote_control] accepted-turn attachment release failed: {error}");
            } else {
                return Err(format!(
                    "{}; additionally failed to release attachments: {error}",
                    result
                        .as_ref()
                        .err()
                        .cloned()
                        .unwrap_or_else(|| "ACP prompt submission failed".to_string())
                ));
            }
        }
        result
    }
    .await;
    web_acp_result(WebAcpOperation::Prompt, outcome)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebAcpTimelinePage {
    events: Vec<AcpEventEnvelope>,
    next_after_seq: Option<u64>,
    next_cursor: Option<u64>,
    has_more: bool,
}

/// Return one bounded page of the authoritative ACP timeline after projecting
/// out desktop-only adapter metadata and credential-bearing diagnostic fields.
#[tauri::command]
pub async fn web_access_get_codex_acp_timeline(
    session_id: String,
    after_seq: Option<u64>,
    after_cursor: Option<u64>,
    limit: Option<usize>,
    acp_pool: State<'_, AcpPool>,
) -> Result<WebAcpTimelinePage, String> {
    let outcome = (|| async {
        let limit = limit.unwrap_or(DEFAULT_WEB_ACP_TIMELINE_PAGE_EVENTS);
        if limit == 0 || limit > MAX_WEB_ACP_TIMELINE_PAGE_EVENTS {
            return Err(format!(
                "Web ACP timeline page limit must be between 1 and {MAX_WEB_ACP_TIMELINE_PAGE_EVENTS}"
            ));
        }
        let page = acp_pool
            .web_timeline_page(
                &session_id,
                after_seq.unwrap_or(0),
                after_cursor,
                limit,
                MAX_WEB_ACP_TIMELINE_PAGE_BYTES,
                MAX_WEB_ACP_TIMELINE_EVENT_BYTES,
            )
            .await
            .map_err(|error| format!("{error:#}"))?;
        Ok(WebAcpTimelinePage {
            next_after_seq: page.events.last().map(|event| event.seq),
            next_cursor: page.next_cursor,
            has_more: page.has_more,
            events: page.events,
        })
    })();
    web_acp_result(WebAcpOperation::Timeline, outcome.await)
}

fn project_acp_pending_permission_for_web(
    mut pending: CodexAcpPendingPermission,
) -> CodexAcpPendingPermission {
    pending.request = project_acp_permission_request_for_web(pending.request);
    pending
}

fn project_acp_pending_elicitation_for_web(
    mut pending: CodexAcpPendingElicitation,
) -> CodexAcpPendingElicitation {
    pending.request = project_acp_elicitation_request_for_web(pending.request);
    pending
}

fn project_acp_session_info_for_web(mut info: CodexAcpSessionInfo) -> anyhow::Result<Value> {
    info.pending_permissions = info
        .pending_permissions
        .into_iter()
        .map(project_acp_pending_permission_for_web)
        .collect();
    info.pending_elicitations = info
        .pending_elicitations
        .into_iter()
        .map(project_acp_pending_elicitation_for_web)
        .collect();
    Ok(project_acp_value_for_web(serde_json::to_value(info)?))
}

#[tauri::command]
pub async fn web_access_get_codex_acp_session_info(
    session_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Value, String> {
    let outcome = acp_pool
        .session_info(&session_id)
        .await
        .and_then(project_acp_session_info_for_web);
    web_acp_result(WebAcpOperation::SessionInfo, outcome)
}

#[tauri::command]
pub async fn web_access_set_codex_acp_model(
    session_id: String,
    model_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Value, String> {
    let outcome = acp_pool.set_model(&session_id, &model_id).await;
    let outcome = outcome.and_then(project_acp_session_info_for_web);
    web_acp_result(WebAcpOperation::SetModel, outcome)
}

#[tauri::command]
pub async fn web_access_set_codex_acp_mode(
    session_id: String,
    mode_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Value, String> {
    let outcome = acp_pool
        .set_mode(&session_id, &mode_id)
        .await
        .and_then(project_acp_session_info_for_web);
    web_acp_result(WebAcpOperation::SetMode, outcome)
}

#[tauri::command]
pub async fn web_access_set_codex_acp_config_option(
    session_id: String,
    config_id: String,
    value_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Value, String> {
    let outcome = acp_pool
        .set_config_option(&session_id, &config_id, &value_id)
        .await
        .and_then(project_acp_session_info_for_web);
    web_acp_result(WebAcpOperation::SetConfigOption, outcome)
}

#[tauri::command]
pub async fn web_access_get_codex_acp_pending_permissions(
    session_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Vec<CodexAcpPendingPermission>, String> {
    let outcome = async {
        if !acp_pool.is_acp(&session_id) {
            return Err("当前会话不是 ACP 会话".to_string());
        }
        Ok(acp_pool
            .pending_permissions_for(&session_id)
            .await
            .into_iter()
            .map(project_acp_pending_permission_for_web)
            .collect())
    }
    .await;
    web_acp_result(WebAcpOperation::PendingPermissions, outcome)
}

#[tauri::command]
pub async fn web_access_respond_codex_acp_permission(
    session_id: String,
    tool_call_id: String,
    option_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<(), String> {
    let outcome = acp_pool
        .respond_permission(&session_id, &tool_call_id, &option_id)
        .await;
    web_acp_result(WebAcpOperation::RespondPermission, outcome)
}

#[tauri::command]
pub async fn web_access_get_codex_acp_pending_elicitations(
    session_id: String,
    acp_pool: State<'_, AcpPool>,
) -> Result<Vec<CodexAcpPendingElicitation>, String> {
    let outcome = async {
        if !acp_pool.is_acp(&session_id) {
            return Err("当前会话不是 ACP 会话".to_string());
        }
        Ok(acp_pool
            .pending_elicitations_for(&session_id)
            .await
            .into_iter()
            .map(project_acp_pending_elicitation_for_web)
            .collect())
    }
    .await;
    web_acp_result(WebAcpOperation::PendingElicitations, outcome)
}

#[tauri::command]
pub async fn web_access_respond_codex_acp_elicitation(
    session_id: String,
    elicitation_id: String,
    action: String,
    content: Value,
    acp_pool: State<'_, AcpPool>,
) -> Result<(), String> {
    let outcome = acp_pool
        .respond_elicitation(&session_id, &elicitation_id, &action, content)
        .await;
    web_acp_result(WebAcpOperation::RespondElicitation, outcome)
}

fn project_acp_status_for_web(
    mut status: crate::features::codex_acp::CodexAcpStatus,
) -> crate::features::codex_acp::CodexAcpStatus {
    status.login_url = None;
    status.login_code = None;
    status.error = None;
    // Install command lines and output may contain internal mirror sources or
    // host paths, so they are desktop-only; the install outcome's error field
    // is an error chain too and is stripped alongside `error`.
    status.install_command = None;
    status.install_latest_line = None;
    status.install_finished = None;
    status
}

#[tauri::command]
pub async fn web_access_list_codex_acp_sessions(
    store: State<'_, SessionStore>,
    acp_pool: State<'_, AcpPool>,
    projects: State<'_, crate::features::projects::ProjectStore>,
) -> Result<Vec<crate::app::commands::codex::CodexAcpSessionListItem>, String> {
    let outcome = super::codex::list_codex_acp_sessions_for_web(&store, &acp_pool, &projects).await;
    web_acp_result(WebAcpOperation::ListSessions, outcome)
}

#[tauri::command]
pub async fn web_access_list_acp_agents()
-> Result<Vec<crate::features::codex_acp::AcpAgentDescriptor>, String> {
    let outcome = super::codex::list_acp_agents_for_pool().await;
    web_acp_result(WebAcpOperation::ListAgents, outcome)
}

#[tauri::command]
pub async fn web_access_get_acp_agent_status(
    agent_id: String,
    recheck: Option<bool>,
    acp_pool: State<'_, AcpPool>,
) -> Result<crate::features::codex_acp::CodexAcpStatus, String> {
    let outcome = super::codex::get_acp_agent_status_for_pool(agent_id, recheck, &acp_pool)
        .await
        .map(project_acp_status_for_web);
    web_acp_result(WebAcpOperation::AgentStatus, outcome)
}

async fn web_access_chat_for_session(
    message: String,
    attachment_handles: Option<Vec<String>>,
    session_id: String,
    restrict_tools: Option<bool>,
    title_text: Option<String>,
    manager: &RemoteControlManager,
    pool: &EnginePool,
    store: &SessionStore,
    app: &AppHandle,
) -> Result<(), String> {
    // Round-8 复审:拒绝串不回显原始 id——校验错误的根因串内嵌未过字符集
    // 校验的原文,理论上可拼出 `reserve Web chat turn: …` 忙锚点,经下方
    // fold 把桌面主 WebView 路径的硬失败伪装成忙碌。中继侧 preflight 已用
    // 稳定码先行拒绝非法 id,这里保留稳定前缀、丢弃原文即可。
    crate::features::sessions::validate_session_id(&session_id)
        .map_err(|_| "invalid Session id".to_string())?;
    ensure_web_chat_session_supported(store.mode_state(&session_id).multi_agent)?;
    store
        .load(&session_id)
        .map_err(|error| format!("load Session {session_id}: {error:#}"))?;
    // Admit the turn before resolving any opaque attachment handles. This
    // guarantees that a competing desktop/Web submission cannot consume the
    // browser's one-shot attachment reservation or other per-turn state.
    let turn_reservation = pool
        .reserve_turn(&session_id)
        .map_err(|error| format!("reserve Web chat turn: {error:#}"))?;
    let attachment_handles = attachment_handles.unwrap_or_default();
    let (attachment_reservation, attachments) =
        manager.reserve_web_attachments(&attachment_handles)?;
    let staged = stage_uploaded_attachments(attachments, &session_id, store);
    let (attachments, staged_sources) = match staged {
        Ok(staged) => staged,
        Err(error) => {
            if let Err(release_error) = manager.finish_web_attachment_reservation(
                &attachment_reservation,
                &attachment_handles,
                false,
            ) {
                // See the twin site above: a failed release parks the
                // reservation handle; surface it on the desktop log.
                log::warn!(
                    "[remote_control] failed to release web attachments after staging failure: {release_error}"
                );
            }
            return Err(error);
        }
    };
    let result = super::chat::chat_with_reservation(
        message,
        Some(attachments),
        session_id,
        restrict_tools,
        // Web scene/scheduled-guide sends wrap the composer text exactly like
        // the desktop bridge (#2806 re-review): the bridge hands over the
        // unwrapped original so first-send auto-titling records what the user
        // actually typed. Plain sends pass None and fall through to the body.
        title_text,
        turn_reservation,
        pool,
        store,
        app,
    )
    .await;
    if result.is_err() {
        cleanup_staged_attachment_sources(&staged_sources);
    }
    let consume = result.is_ok();
    if let Err(error) = manager.finish_web_attachment_reservation(
        &attachment_reservation,
        &attachment_handles,
        consume,
    ) {
        if consume {
            // The engine already accepted the turn. Never report a false
            // failure that could cause the browser to submit it again; the
            // parked handle would fail every later reserve, so log it.
            log::warn!("[remote_control] accepted-turn attachment release failed: {error}");
        } else {
            return Err(format!(
                "{}; additionally failed to release attachments: {error}",
                result
                    .as_ref()
                    .err()
                    .cloned()
                    .unwrap_or_else(|| "chat submission failed".to_string())
            ));
        }
    }
    result
}

/// The web side may only continue sessions without multi-agent mode. The web UI has
/// no expert cards/read-only panels; letting it through would let the browser spawn
/// sub-agents it can neither see nor stop.
fn ensure_web_chat_session_supported(multi_agent: bool) -> Result<(), String> {
    if multi_agent {
        return Err(
            "multi-agent sessions are desktop-only; continue them in the desktop app".to_string(),
        );
    }
    Ok(())
}

/// Attachments uploaded from the browser land in a short-lived staging directory.
/// The engine re-reads the file via `IngestResult.path` (images are copied into the
/// workspace; overlong texts inject the path for `read_file`), so before handing the
/// path to the engine it is copied into that session's workspace and the path is
/// rewritten — the staging directory's cleanup then never races the later reads.
/// Desktop host-file attachment paths are kept as-is.
fn stage_uploaded_attachments(
    mut attachments: Vec<crate::features::files::file_ingest::IngestResult>,
    session_id: &str,
    store: &SessionStore,
) -> Result<
    (
        Vec<crate::features::files::file_ingest::IngestResult>,
        Vec<std::path::PathBuf>,
    ),
    String,
> {
    let uploads_base = manager::web_attachment_uploads_base();
    if attachments
        .iter()
        .all(|attachment| !std::path::Path::new(&attachment.path).starts_with(&uploads_base))
    {
        return Ok((attachments, Vec::new()));
    }
    let workspace = store
        .ledger_root(session_id)
        .map_err(|error| format!("resolve attachment workspace: {error:#}"))?;
    let mut staged_sources = Vec::new();
    for attachment in &mut attachments {
        if !std::path::Path::new(&attachment.path).starts_with(&uploads_base) {
            continue;
        }
        let Some(staged) = super::attachments::stage_remote_attachment_source(
            &attachment.path,
            &attachment.basename,
            &workspace,
        ) else {
            cleanup_staged_attachment_sources(&staged_sources);
            return Err(format!(
                "stage uploaded attachment failed: {}",
                attachment.basename
            ));
        };
        attachment.path = staged.to_string_lossy().into_owned();
        staged_sources.push(staged);
    }
    Ok((attachments, staged_sources))
}

fn cleanup_staged_attachment_sources(paths: &[std::path::PathBuf]) {
    for path in paths {
        if let Err(error) = std::fs::remove_file(path) {
            if error.kind() != std::io::ErrorKind::NotFound {
                eprintln!(
                    "[web-access] cleanup rejected staged attachment {} failed: {error}",
                    path.display()
                );
            }
        }
    }
}

/// Base64 keeps the 20-second web-lane WAV (~853 KB) comfortably below the
/// 1 MiB RPC request precheck (and the 2 MiB relay inbound frame cap).
/// The desktop command (`transcribe_voice_audio`) also takes a base64 payload;
/// after decoding and the size check here, it reuses that byte-level
/// recognition path directly.
#[tauri::command]
pub async fn web_access_transcribe_voice_audio(
    audio_base64: String,
    session_id: Option<String>,
    store: State<'_, SessionStore>,
) -> Result<super::voice::VoiceTranscriptionResponse, super::voice::VoiceCommandError> {
    if let Some(session_id) = session_id.as_deref() {
        crate::features::sessions::validate_session_id(session_id).map_err(|error| {
            super::voice::VoiceCommandError::new(
                "session_mismatch",
                "context_mismatch",
                "transcribing",
                format!("invalid Session id: {error:#}"),
            )
        })?;
        // The `code` field drives the browser's trilingual copy (the voice flow
        // maps it by code and demotes `message` to diagnostics), but `message`
        // still crosses Relay verbatim: keep store chains (which embed host
        // paths) in the desktop log and carry a short path-free summary only.
        store.load(session_id).map_err(|error| {
            log::warn!("[remote_control] Web voice Session {session_id} load failed: {error:#}");
            super::voice::VoiceCommandError::new(
                "session_load_failed",
                "context_mismatch",
                "transcribing",
                format!("load Session {session_id} failed"),
            )
        })?;
    }
    let audio_bytes = base64::engine::general_purpose::STANDARD
        .decode(audio_base64)
        .map_err(|error| {
            super::voice::VoiceCommandError::new(
                "audio_invalid",
                "recording_failed",
                "transcribing",
                format!("decode remote-control voice audio: {error}"),
            )
        })?;
    if audio_bytes.len() > 1024 * 1024 {
        return Err(super::voice::VoiceCommandError::new(
            "recording_too_long",
            "recording_failed",
            "transcribing",
            "remote-control voice audio exceeds 1 MiB",
        ));
    }
    // The local command has switched to a base64 payload (a `audio_bytes` JSON
    // number array costs too much over IPC); decoding and the size check
    // already happened above, so go straight to the decoded path.
    super::voice::transcribe_voice_audio_bytes(audio_bytes).await
}

/// Read a bounded chunk from a Session-owned artifact. The resolver rejects
/// files outside that Session's isolated workspace/artifact authority. The
/// native chains (store errors embed host paths, open/stat errors embed the
/// resolved absolute path) fold into the stable
/// `web_session_read_artifact_chunk_failed` code; the raw detail is
/// desktop-log-only.
#[tauri::command]
pub fn web_access_read_artifact_chunk(
    path: String,
    session_id: String,
    offset: u64,
    limit: Option<usize>,
    store: State<'_, SessionStore>,
) -> Result<file_access::ArtifactChunk, String> {
    web_session_result(
        WebSessionOperation::ReadArtifactChunk,
        file_access::read_artifact_chunk(&store, &path, &session_id, offset, limit),
    )
}

/// Merge only settings that remain visible and meaningful in WebUI. Hidden
/// desktop authority (shell, model bootstrap, pet, notifications, theme and
/// language) always stays sourced from the current desktop preferences.
#[tauri::command]
pub async fn web_access_update_settings(
    patch: super::settings::WebSettingsPatch,
) -> Result<UserPrefs, String> {
    // Round-51 review: the settings transaction holds the cross-process
    // settings.json.lock across keychain I/O — join the blocking body on a
    // spawn_blocking worker like the desktop settings commands.
    super::settings::join_blocking("web_access_update_settings", move || {
        super::settings::persist_web_settings(patch)
    })
    .await
}

fn scoped_artifact_path(
    store: &SessionStore,
    session_id: &str,
    path: &str,
) -> Result<String, String> {
    web_session_result(
        WebSessionOperation::ArtifactAccess,
        file_access::resolve_session_artifact_path(store, session_id, path)
            .map(|resolved| resolved.to_string_lossy().into_owned()),
    )
}

/// Shared fold for the artifact read/write family (ArtifactAccess): impl-level
/// errors embed absolute host paths (`read_artifact_text({path}): {e}` etc.) and are
/// uniformly folded to the stable wire code; the raw chain lands only in desktop logs.
fn web_artifact_access<T>(result: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    web_session_result(WebSessionOperation::ArtifactAccess, result())
}

/// Artifact preview size guards fold into stable codes the browser can map
/// to trilingual copy: the stat error carries the resolved absolute host
/// path, and the raw zh refusals would leak as unmapped text on the phone.
/// The native detail stays in the desktop log only.
fn ensure_web_artifact_file_size(path: &str, max_bytes: u64) -> Result<(), String> {
    let size = std::fs::metadata(path)
        .map_err(|error| {
            log::warn!("[remote_control] stat Web artifact {path} failed: {error}");
            "web_artifact_read_failed".to_string()
        })?
        .len();
    if size > max_bytes {
        return Err("web_artifact_too_large".to_string());
    }
    Ok(())
}

fn ensure_web_artifact_response<T: Serialize>(value: T) -> Result<T, String> {
    let size = serde_json::to_vec(&value)
        .map_err(|error| {
            log::warn!("[remote_control] serialize Web artifact preview failed: {error}");
            "web_artifact_read_failed".to_string()
        })?
        .len();
    if size > MAX_WEB_ARTIFACT_RPC_BYTES {
        return Err("web_artifact_preview_too_large".to_string());
    }
    Ok(value)
}

#[tauri::command]
pub fn web_access_artifact_info(
    path: String,
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<super::artifacts::ArtifactInfo, String> {
    let resolved = scoped_artifact_path(&store, &session_id, &path)?;
    web_artifact_access(|| super::artifacts::artifact_info_impl(&resolved))
}

#[tauri::command]
pub fn web_access_read_artifact_text(
    path: String,
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<String, String> {
    let resolved = scoped_artifact_path(&store, &session_id, &path)?;
    ensure_web_artifact_file_size(&resolved, MAX_WEB_ARTIFACT_RPC_BYTES as u64)?;
    ensure_web_artifact_response(web_artifact_access(|| {
        super::artifacts::read_artifact_text_impl(&resolved)
    })?)
}

#[tauri::command]
pub fn web_access_write_artifact_text(
    path: String,
    content: String,
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<(), String> {
    if content.len() > MAX_WEB_ARTIFACT_RPC_BYTES {
        return Err("web_artifact_edit_too_large".to_string());
    }
    let resolved = scoped_artifact_path(&store, &session_id, &path)?;
    web_artifact_access(|| super::artifacts::write_artifact_text_impl(&resolved, &content))
}

#[tauri::command]
pub async fn web_access_read_artifact_image_b64(
    path: String,
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<String, String> {
    let resolved = scoped_artifact_path(&store, &session_id, &path)?;
    // Base64 expands by roughly 4/3, leaving ample room below Relay's 4 MiB
    // frame ceiling for the surrounding RPC envelope.
    ensure_web_artifact_file_size(&resolved, 1_500_000)?;
    let value = super::artifacts::read_artifact_image_b64(resolved)
        .await
        .map_err(|error| fold_web_session_error(WebSessionOperation::ArtifactAccess, error))?;
    ensure_web_artifact_response(value)
}

#[tauri::command]
pub async fn web_access_read_artifact_thumbnail(
    path: String,
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<Option<String>, String> {
    let resolved = scoped_artifact_path(&store, &session_id, &path)?;
    let value = super::artifacts::read_artifact_thumbnail(resolved)
        .await
        .map_err(|error| fold_web_session_error(WebSessionOperation::ArtifactAccess, error))?;
    ensure_web_artifact_response(value)
}

#[tauri::command]
pub async fn web_access_render_artifact_visual(
    path: String,
    session_id: String,
    store: State<'_, SessionStore>,
) -> Result<super::artifacts::VisualResult, String> {
    let resolved = scoped_artifact_path(&store, &session_id, &path)?;
    let value = super::artifacts::render_artifact_visual(resolved)
        .await
        .map_err(|error| fold_web_session_error(WebSessionOperation::ArtifactAccess, error))?;
    ensure_web_artifact_response(value)
}

#[cfg(test)]
mod tests {
    use super::{
        IMAGE_PASSTHROUGH_ARM, WebAcpOperation, WebSavedSession, WebSessionMetadata,
        WebSessionOperation, WebWorkspaceOperation, ensure_owned_session_download_id,
        ensure_web_artifact_file_size, ensure_web_artifact_response,
        ensure_web_chat_session_supported, fold_web_chat_error, fold_web_session_error,
        is_main_webview_label, web_acp_agent_id, web_acp_result, web_artifact_storage_path,
        web_session_result, web_workspace_result,
    };
    use deepseek_tui::session_manager::{SavedSession, create_saved_session};
    use serde_json::{Value, json};
    use std::path::Path;

    #[test]
    fn cancel_download_gate_uses_the_mint_side_ownership_rule() {
        // The gate must accept exactly what `begin_web_session_download` mints
        // (`download_` prefix + ≥1 body char, ≤128, opaque alphabet) and
        // reject the shapes the old hand-rolled command gate still let
        // through (bare alnum id without the prefix, prefix-only id).
        assert!(ensure_owned_session_download_id("download_abc123").is_ok());
        assert!(ensure_owned_session_download_id("download_AbC-1_xY9").is_ok());
        assert!(ensure_owned_session_download_id("abc12345").is_err());
        assert!(ensure_owned_session_download_id("download_").is_err());
        assert!(ensure_owned_session_download_id("dl_abc123").is_err());
        let long_id = format!("download_{}", "a".repeat(119));
        assert!(ensure_owned_session_download_id(&long_id).is_ok());
        assert!(
            ensure_owned_session_download_id(&format!("{long_id}x")).is_err(),
            "ids beyond the mint-side 128-char ceiling must be refused"
        );
    }

    /// Round-9 review minor: folding must happen at the command boundary —
    /// helper-level tests (driving fold_* directly) cannot see the wiring, and
    /// unwiring any command body's fold would let the raw error chain (host paths /
    /// Chinese originals) cross the relay verbatim while the helper tests stay green.
    /// Per this PR's gate-pin convention, the fold wiring of the command bodies below
    /// is pinned as source contracts (new web-allowlisted command bodies should
    /// register here).
    #[test]
    fn web_command_bodies_fold_errors_at_the_boundary() {
        let source = include_str!("remote_control.rs");
        for (fn_name, marker) in [
            (
                "pub fn web_access_list_host_files(",
                // Round-22 review MAJOR-1: both legs of the command body (enumeration
                // + grant minting) must go through the same fold — removing either
                // leg's web_session_result wiring turns this pin red (the wiring
                // rollback was previously invisible to every suite; mutant executed).
                "WebSessionOperation::ListHostFiles",
            ),
            (
                "pub async fn web_access_ingest_file(",
                // Round-22 review MAJOR-2: same-family sibling — the validation arm
                // echoes canonical desktop paths, and its fold wiring is pin-protected the same way.
                "WebSessionOperation::IngestFile",
            ),
            ("pub async fn web_access_chat(", "fold_web_chat_error("),
            (
                // 本树的 create_session_and_chat 是薄委托(下游 first_turn
                // 共享体持折叠),折叠接线钉在其委托体上——语义不变:
                // 解除 first_turn 的折叠仍会让本命令把原生链过继电器。
                "async fn web_access_first_turn(",
                "fold_web_chat_error(",
            ),
            ("pub fn web_access_artifact_info(", "web_artifact_access("),
            (
                "pub fn web_access_read_artifact_text(",
                // The inner web_artifact_access is the credential fence; when pinning
                // the outer ensure_web_artifact_response, deleting the inner layer kept
                // every suite green (Round-10 review minor).
                "web_artifact_access(",
            ),
            (
                "pub fn web_access_write_artifact_text(",
                "web_artifact_access(",
            ),
            (
                "pub async fn web_access_read_artifact_image_b64(",
                "fold_web_session_error(",
            ),
            (
                "pub async fn web_access_read_artifact_thumbnail(",
                "fold_web_session_error(",
            ),
            (
                "pub async fn web_access_render_artifact_visual(",
                "fold_web_session_error(",
            ),
        ] {
            let start = source
                .find(fn_name)
                .unwrap_or_else(|| panic!("{fn_name} must exist"));
            let body = &source[start..];
            let end = [
                "\n#[tauri::command]",
                "\n#[cfg(test)]",
                "\npub async fn ",
                "\npub fn ",
                "\nfn ",
            ]
            .iter()
            .filter_map(|delimiter| body.find(delimiter))
            .min()
            .unwrap_or_else(|| panic!("{fn_name} body must be terminated"));
            let body = &body[..end];
            assert!(
                body.contains(marker),
                "{fn_name} must fold its errors at the command boundary ({marker})"
            );
        }
        // Round-22 review MAJOR-1 hardening: list_host_files' line-level marker
        // appears in both legs (enumeration + grant minting), and contains is blind
        // to a single-leg rollback (round-22 review's mutation A — rolling back one
        // leg only — stayed green as-is). Both legs' web_session_result wiring is
        // pinned by count: deleting either leg drops the count to 1.
        // Round-23 review: pure comment lines are filtered before counting, and the
        // terminator table gains `#[tauri::command]`/`fn ` — same table as the
        // sibling loop — because the compensating mutation "single-leg rollback +
        // a comment mention of `web_session_result(` inside the window" previously
        // stayed green (the comment padded the count back to 2; the line-level marker
        // pin is unaffected since it asserts the wiring's existence, not a count).
        // (Line-start filtering caliber: mentions in trailing `//` comments and block
        // comments can still shield it — a disclosed residual.)
        {
            let start = source
                .find("pub fn web_access_list_host_files(")
                .expect("web_access_list_host_files must exist");
            let body = &source[start..];
            let end = [
                "\n#[tauri::command]",
                "\n#[cfg(test)]",
                "\npub async fn ",
                "\npub fn ",
                "\nfn ",
            ]
            .iter()
            .filter_map(|delimiter| body.find(delimiter))
            .min()
            .expect("web_access_list_host_files body must be terminated");
            let counted = crate::platform::test_support::comment_filtered(&body[..end]);
            let leg_folds = counted.matches("web_session_result(").count();
            assert_eq!(
                leg_folds, 2,
                "both legs of web_access_list_host_files (the listing and the \
                 grant mint) must fold through web_session_result; a single-leg \
                 revert previously kept every suite green (executed mutant)"
            );
        }
    }

    /// Issue #840: the gated bridge commands must inject a `Webview` (whose
    /// handle survives a multi-webview main window) instead of a
    /// `WebviewWindow` — once a browser-tab child WebView is attached to the
    /// main window, Tauri's single-WebView `WebviewWindow` injection fails
    /// and every gated bridge command errors before its body runs. Each
    /// command body must also keep the main-WebView caller gate so
    /// browser-tab child WebViews stay isolated from the bridge, and the
    /// gate itself must accept exactly the `main` label.
    #[test]
    fn web_access_bridge_commands_inject_a_webview_and_gate_on_the_main_label() {
        let source = include_str!("remote_control.rs");
        for fn_name in [
            "pub fn web_access_enable(",
            "pub fn web_access_disable(",
            "pub fn web_access_status(",
            "pub fn web_access_rotate(",
            "pub fn web_access_revoke_host_workspace(",
            "pub fn web_access_bridge_ready(",
            "pub fn web_access_rpc_begin(",
            "pub fn web_access_rpc_respond(",
            "pub fn web_access_publish_event(",
        ] {
            let start = source
                .find(fn_name)
                .unwrap_or_else(|| panic!("{fn_name} must exist"));
            let body = &source[start..];
            let end = [
                "\n#[tauri::command]",
                "\n#[cfg(test)]",
                "\npub async fn ",
                "\npub fn ",
                "\nfn ",
            ]
            .iter()
            .filter_map(|delimiter| body.find(delimiter))
            .min()
            .unwrap_or_else(|| panic!("{fn_name} body must be terminated"));
            let body = &body[..end];
            // Positive pin: the injected handle must be a plain `Webview`
            // (a `webview: WebviewWindow,` fallback would fail argument
            // injection while a browser-tab child WebView exists).
            assert!(
                body.contains("webview: Webview,"),
                "{fn_name} must inject a plain Webview handle"
            );
            assert!(
                body.contains("require_main_webview(&webview)?;"),
                "{fn_name} must keep the main-WebView caller gate"
            );
        }
        for label in [
            "agent-browser-0123abcdef",
            "code-reader",
            "pet",
            "detached-notes-abc",
        ] {
            assert!(
                !is_main_webview_label(label),
                "auxiliary WebView label {label:?} must not reach the Web access bridge"
            );
        }
        assert!(is_main_webview_label("main"));
    }

    #[test]
    fn chat_busy_classifier_anchor_matches_its_producer() {
        // Round-10 review minor: the busy classifier anchors on the reservation
        // segment, a prefix introduced exclusively by reserve_turn's map_err —
        // rewriting the producer's wording or reverting the classifier to a bare
        // `session_turn_in_progress` substring match would silently fold a hard
        // failure into a retryable busy on the phone (reconciliation deadlock) while
        // the string-literal tests stay green. Producer and anchor are pinned
        // together here.
        let source = include_str!("remote_control.rs");
        assert!(
            source.contains("format!(\"reserve Web chat turn: {error:#}\")"),
            "the producer must stamp the reservation segment the classifier anchors on"
        );
        assert!(
            source.contains("contains(\"reserve Web chat turn: session_turn_in_progress\")"),
            "the classifier must anchor on the reservation segment, not the bare marker"
        );
    }

    #[test]
    fn busy_producer_bail_stays_bare_in_the_engine() {
        // Round-12 review P3: the other end of the busy anchor — engine.rs's
        // `anyhow::bail!("session_turn_in_progress")` must stay bare. That error
        // string gets the reservation prefix from reserve_turn's map_err and is then
        // recognized whole-segment by the classifier above; wrapping it in
        // `.context(...)` or rewriting the copy here would break the classifier's
        // match, folding the busy refusal into a generic chat failure and deadlocking
        // the phone's remote-turn reconciliation (same failure direction as above —
        // the consumer-side pin cannot see producer-side regressions).
        let source = include_str!("../../features/assistant/engine.rs");
        assert_eq!(
            source
                .matches("anyhow::bail!(\"session_turn_in_progress\")")
                .count(),
            2,
            "the bare busy bail shape must stay (a rewrite here breaks the busy classifier)"
        );
    }

    #[test]
    fn stable_web_error_codes_are_locked() {
        // `acpErrors.js` treats every code below as a controlled Web failure;
        // `web_access_contract.test.mjs` additionally pins the mapping from
        // each web_access_* command to its operation. Renaming an operation
        // must change this list and the JS regex in the same PR.
        // Source pin (round-14 review P3): the image-capability passthrough
        // arm must stay the FIRST branch of fold_web_chat_error; deleting it
        // turns both model-capability refusals into the generic chat code and
        // the phone loses the actionable guidance.
        assert_eq!(
            IMAGE_PASSTHROUGH_ARM,
            "if error.starts_with(\"image_input_unsupported\")",
        );
        let fold_source = include_str!("remote_control.rs");
        let passthrough_at = fold_source
            .find(IMAGE_PASSTHROUGH_ARM)
            .expect("image passthrough arm must exist in fold_web_chat_error");
        let busy_at = fold_source
            .find("reserve Web chat turn: session_turn_in_progress")
            .expect("busy marker must exist");
        assert!(
            passthrough_at < busy_at,
            "image passthrough arm must be checked before the busy arm",
        );
        let acp_codes: Vec<String> = [
            WebAcpOperation::SessionCreate,
            WebAcpOperation::Cancel,
            WebAcpOperation::Prompt,
            WebAcpOperation::Timeline,
            WebAcpOperation::SessionInfo,
            WebAcpOperation::SetModel,
            WebAcpOperation::SetMode,
            WebAcpOperation::SetConfigOption,
            WebAcpOperation::PendingPermissions,
            WebAcpOperation::RespondPermission,
            WebAcpOperation::PendingElicitations,
            WebAcpOperation::RespondElicitation,
            WebAcpOperation::ListSessions,
            WebAcpOperation::ListAgents,
            WebAcpOperation::AgentStatus,
        ]
        .iter()
        .map(|operation| format!("web_acp_{}_failed", operation.as_str()))
        .collect();
        let expected_acp = [
            "web_acp_session_create_failed",
            "web_acp_cancel_failed",
            "web_acp_prompt_failed",
            "web_acp_timeline_failed",
            "web_acp_session_info_failed",
            "web_acp_set_model_failed",
            "web_acp_set_mode_failed",
            "web_acp_set_config_option_failed",
            "web_acp_pending_permissions_failed",
            "web_acp_respond_permission_failed",
            "web_acp_pending_elicitations_failed",
            "web_acp_respond_elicitation_failed",
            "web_acp_list_sessions_failed",
            "web_acp_list_agents_failed",
            "web_acp_agent_status_failed",
        ];
        assert_eq!(acp_codes, expected_acp);

        let workspace_codes: Vec<String> = [
            WebWorkspaceOperation::Listing,
            WebWorkspaceOperation::Search,
            WebWorkspaceOperation::Preview,
            WebWorkspaceOperation::Changes,
            WebWorkspaceOperation::Diff,
        ]
        .iter()
        .map(|operation| format!("web_workspace_{}_failed", operation.as_str()))
        .collect();
        assert_eq!(
            workspace_codes,
            [
                "web_workspace_listing_failed",
                "web_workspace_search_failed",
                "web_workspace_preview_failed",
                "web_workspace_changes_failed",
                "web_workspace_diff_failed",
            ]
        );

        // The mapping helper itself must keep the wire format stable and must
        // never leak host details from the underlying native error.
        let error: Result<(), &str> = Err("host detail /Users/alice/.pinvou3 must not cross");
        assert_eq!(
            web_acp_result(WebAcpOperation::Timeline, error).unwrap_err(),
            "web_acp_timeline_failed"
        );
        let error: Result<(), &str> = Err("host detail C:\\Users\\alice must not cross");
        assert_eq!(
            web_workspace_result(WebWorkspaceOperation::Diff, error).unwrap_err(),
            "web_workspace_diff_failed"
        );
        assert_eq!(
            web_session_result(WebSessionOperation::ListSessions, error).unwrap_err(),
            "web_session_list_sessions_failed"
        );
        assert_eq!(
            web_session_result(WebSessionOperation::ListArchivedSessions, error).unwrap_err(),
            "web_session_list_archived_sessions_failed"
        );
        assert_eq!(
            web_session_result(WebSessionOperation::CreateSession, error).unwrap_err(),
            "web_session_create_session_failed"
        );
        assert_eq!(
            web_session_result(WebSessionOperation::LoadSessionChunk, error).unwrap_err(),
            "web_session_load_session_chunk_failed"
        );
        // Chat admission (web_access_chat / web_access_create_session_and_chat)
        // folds the whole native chain — store-load host paths, turn-gate
        // refusals, attachment-handle refusals — into one stable code.
        assert_eq!(
            web_session_result(WebSessionOperation::Chat, error).unwrap_err(),
            "web_session_chat_failed"
        );
        // The dedicated turn-gate busy code (fold_web_chat_error) is part of
        // the locked wire surface: the phone's classifier and trilingual copy
        // key on it. Round-7: the busy marker is only honored inside the
        // reservation segment (`reserve Web chat turn: ` prefix — the engine's
        // only producer of the marker); a caller-influenced session id spelled
        // `session_turn_in_progress` must fold to the generic chat code, not
        // the retryable busy code.
        assert_eq!(
            fold_web_chat_error("reserve Web chat turn: session_turn_in_progress".to_string()),
            "web_session_turn_in_progress"
        );
        assert_eq!(
            fold_web_chat_error(
                "load Session session_turn_in_progress: no such session".to_string()
            ),
            "web_session_chat_failed"
        );
        // round-14 评审 P3：两类图片能力拒绝是自有稳定码+三语指引，原样透传
        // （UNKNOWN 与 UNSUPPORTED 都以 image_input_unsupported 前缀分流）；
        // 非图片错误不得搭车透传。
        assert_eq!(
            fold_web_chat_error(
                crate::app::commands::chat::IMAGE_INPUT_UNSUPPORTED_ERROR.to_string()
            ),
            crate::app::commands::chat::IMAGE_INPUT_UNSUPPORTED_ERROR,
        );
        assert_eq!(
            fold_web_chat_error(crate::app::commands::chat::IMAGE_INPUT_UNKNOWN_ERROR.to_string()),
            crate::app::commands::chat::IMAGE_INPUT_UNKNOWN_ERROR,
        );
        assert_eq!(
            fold_web_chat_error("image_input_unsupported: forged tail".to_string()),
            "image_input_unsupported: forged tail",
            "同前缀的自有稳定码族按契约整体透传（前端再按两档分流）"
        );
        assert_eq!(
            web_session_result(WebSessionOperation::ReadConversationAttachmentChunk, error)
                .unwrap_err(),
            "web_session_read_conversation_attachment_chunk_failed"
        );
        assert_eq!(
            web_session_result(WebSessionOperation::ReadArtifactChunk, error).unwrap_err(),
            "web_session_read_artifact_chunk_failed"
        );
        // The artifact preview/edit family folds scope-resolution and impl
        // errors (which embed absolute host paths) through ArtifactAccess.
        assert_eq!(
            web_session_result(WebSessionOperation::ArtifactAccess, error).unwrap_err(),
            "web_session_artifact_access_failed"
        );
        // Round-30 B7: the two aux commands are web-allowlisted; their chains
        // fold into stable codes too, never leaking host paths across Relay.
        assert_eq!(
            web_session_result(WebSessionOperation::GetOrCreateAuxSession, error).unwrap_err(),
            "web_session_get_or_create_aux_session_failed"
        );
        // M6: the atomic reset is web-allowlisted through the same funnel.
        assert_eq!(
            web_session_result(WebSessionOperation::ResetAuxSession, error).unwrap_err(),
            "web_session_reset_aux_session_failed"
        );
        // Round-21 review M3: the phone file picker's browse lane carries
        // desktop-absolute paths in its native error arms (the $HOME default
        // when `path` is absent, and the canonicalized-path arm of
        // validate_browsable_path) — it folds through the same funnel; the
        // raw chain is desktop-log-only.
        assert_eq!(
            web_session_result(WebSessionOperation::ListHostFiles, error).unwrap_err(),
            "web_session_list_host_files_failed"
        );
        // Round-22 review MAJOR-2: the picker's attach lane is the sibling of
        // the browse lane above — its validation arms echo the canonicalized
        // desktop path (and a symlink alias resolves to its real target), so
        // it folds through the same funnel; the raw chain is desktop-log-only.
        assert_eq!(
            web_session_result(WebSessionOperation::IngestFile, error).unwrap_err(),
            "web_session_ingest_file_failed"
        );
    }

    fn saved_session_with_private_paths(
        workspace: &str,
        context_target: &str,
        artifact_paths: &[&str],
    ) -> SavedSession {
        let session = create_saved_session(&[], "test-model", Path::new(workspace), 0, None);
        let mut value = serde_json::to_value(session).expect("serialize SavedSession fixture");
        value["context_references"] = json!([{
            "message_index": 0,
            "reference": {
                "kind": "file",
                "source": "at_mention",
                "badge": "file",
                "label": "main.rs",
                "target": context_target,
                "included": true,
                "expanded": false
            }
        }]);
        value["artifacts"] = Value::Array(
            artifact_paths
                .iter()
                .enumerate()
                .map(|(index, path)| {
                    json!({
                        "id": format!("artifact-{index}"),
                        "kind": "tool_output",
                        "session_id": value["metadata"]["id"],
                        "tool_call_id": format!("tool-call-{index}"),
                        "tool_name": "write_file",
                        "created_at": "2026-08-19T00:00:00Z",
                        "byte_size": 1,
                        "preview": "artifact",
                        "storage_path": path
                    })
                })
                .collect(),
        );
        serde_json::from_value(value).expect("deserialize SavedSession fixture")
    }

    fn assert_value_does_not_contain(value: &Value, private_path: &str) {
        match value {
            Value::String(value) => assert!(
                !value.contains(private_path),
                "serialized Web session exposed private path {private_path}: {value}"
            ),
            Value::Array(values) => values
                .iter()
                .for_each(|value| assert_value_does_not_contain(value, private_path)),
            Value::Object(values) => values
                .values()
                .for_each(|value| assert_value_does_not_contain(value, private_path)),
            _ => {}
        }
    }

    #[test]
    fn web_chat_rejects_desktop_only_multiagent_sessions() {
        assert!(ensure_web_chat_session_supported(false).is_ok());
        // Ordinary sessions with the desktop multi-agent toggle on are refused too: the web can neither see nor stop the sub-agents.
        assert!(ensure_web_chat_session_supported(true).is_err());
    }

    /// web_access_chat_for_session's session gates (validate_session_id →
    /// multi_agent rejection → store.load existence) do not go through
    /// list(). Auxiliary conversations (`aux-` prefixed) are filtered out of
    /// the ordinary session list by store.list(), but all three gates pass
    /// for them naturally — the WebUI auxChat domain (auxChatSend →
    /// web_access_chat) is not hit by the visibility filtering.
    #[test]
    fn web_chat_preflight_accepts_aux_sessions() {
        let _g = crate::platform::paths::tests::ENV_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let root = std::env::temp_dir().join(format!(
            "pinvou3-web-aux-preflight-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let previous = std::env::var("PINVOU3_HOME").ok();
        // SAFETY: platform::paths::tests::ENV_LOCK is held; env writes are
        // serialized in-process.
        unsafe { std::env::set_var("PINVOU3_HOME", &root) };
        let store = crate::features::sessions::SessionStore::boot_with_scheduled_root(
            root.join("scheduled"),
        )
        .expect("session store");
        let main = store
            .create_new("model".to_string(), None, root.clone())
            .expect("create main session");
        let aux = store
            .create_aux_session(&main.metadata.id)
            .expect("create aux session");

        // Precondition: list isolation holds — the aux session is not in the
        // ordinary session list.
        assert!(
            !store
                .list()
                .expect("list sessions")
                .iter()
                .any(|metadata| metadata.id == aux.id),
            "aux sessions must stay out of the ordinary chat list"
        );
        // web_access_chat_for_session's three session gates each pass:
        crate::features::sessions::validate_session_id(&aux.id).expect("aux id charset");
        ensure_web_chat_session_supported(store.mode_state(&aux.id).multi_agent).expect(
            "fresh aux sessions default to single-agent mode, and the flag cannot be \
                     flipped on them at all: set_multi_agent_mode rejects aux- ids \
                     (round-32 minor 20), so the aux tool-surface invariant \
                     (scoped read-only at most, ADR-0024) rests on that refusal \
                     plus the spawn pin and the per-turn gate",
        );
        store.load(&aux.id).expect("aux session loads by id");

        match previous {
            // SAFETY: platform::paths::tests::ENV_LOCK is held; env writes are
            // serialized in-process.
            Some(value) => unsafe { std::env::set_var("PINVOU3_HOME", value) },
            // SAFETY: platform::paths::tests::ENV_LOCK is held; env writes are
            // serialized in-process.
            None => unsafe { std::env::remove_var("PINVOU3_HOME") },
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn web_code_sessions_accept_only_acp_agents() {
        assert_eq!(web_acp_agent_id(None).unwrap(), "codex");
        assert_eq!(web_acp_agent_id(Some("claude".into())).unwrap(), "claude");
        assert_eq!(web_acp_agent_id(Some("kimi-acp".into())).unwrap(), "kimi");
        assert!(web_acp_agent_id(Some("pinvou".into())).is_err());
        assert!(web_acp_agent_id(Some("deepseek".into())).is_err());
    }

    #[test]
    fn web_workspace_errors_do_not_expose_host_paths() {
        for private_path in [
            r#"C:\Users\alice\secret-project"#,
            r#"\\server\private\project"#,
            "/Users/alice/secret-project",
            "/home/alice/secret-project",
        ] {
            let error = web_workspace_result::<(), _>(
                WebWorkspaceOperation::Preview,
                Err(format!("workspace unavailable: {private_path}")),
            )
            .unwrap_err();
            assert_eq!(error, "web_workspace_preview_failed");
            assert!(!error.contains(private_path));

            for (operation, code) in [
                (WebAcpOperation::Timeline, "timeline"),
                (WebAcpOperation::SessionCreate, "session_create"),
                (WebAcpOperation::Prompt, "prompt"),
                (WebAcpOperation::SessionInfo, "session_info"),
                (WebAcpOperation::SetModel, "set_model"),
                (WebAcpOperation::SetMode, "set_mode"),
                (WebAcpOperation::SetConfigOption, "set_config_option"),
                (WebAcpOperation::PendingPermissions, "pending_permissions"),
                (WebAcpOperation::PendingElicitations, "pending_elicitations"),
                (WebAcpOperation::RespondPermission, "respond_permission"),
                (WebAcpOperation::RespondElicitation, "respond_elicitation"),
                (WebAcpOperation::ListSessions, "list_sessions"),
                (WebAcpOperation::ListAgents, "list_agents"),
                (WebAcpOperation::AgentStatus, "agent_status"),
                (WebAcpOperation::Cancel, "cancel"),
            ] {
                let acp_error = web_acp_result::<(), _>(
                    operation,
                    Err(format!("ACP unavailable: {private_path}")),
                )
                .unwrap_err();
                assert_eq!(acp_error, format!("web_acp_{code}_failed"));
                assert!(!acp_error.contains(private_path));
            }
        }
    }

    /// The chat admission fold (`web_access_chat` /
    /// `web_access_create_session_and_chat`) must reduce arbitrary native
    /// chains — multi-line anyhow chains, store errors embedding host paths,
    /// zh attachment-handle refusals — to the bare stable code.
    #[test]
    fn web_chat_errors_do_not_expose_host_paths_or_raw_chains() {
        for private_path in [
            "/Users/alice/.pinvou3/sessions/aux-x/session.json",
            "/home/alice/.pinvou3/sessions/aux-x",
            r"C:\Users\alice\.pinvou3\sessions",
        ] {
            let folded = fold_web_session_error(
                WebSessionOperation::Chat,
                format!("load Session aux-x: failed to read {private_path}: os error 2"),
            );
            assert_eq!(folded, "web_session_chat_failed");
            assert!(
                !folded.contains('/'),
                "folded chat error leaked a path: {folded}"
            );
            assert!(
                !folded.contains('\\'),
                "folded chat error leaked a path: {folded}"
            );
            assert!(
                !folded.contains("os error"),
                "folded chat error kept the raw chain: {folded}"
            );

            let chained = fold_web_session_error(
                WebSessionOperation::Chat,
                format!(
                    "reserve Web chat turn: session_turn_in_progress\ncaused by {private_path}"
                ),
            );
            assert_eq!(chained, "web_session_chat_failed");
            assert!(!chained.contains(private_path));
            assert!(
                !chained.contains('\n'),
                "folded chat error kept a multi-line chain"
            );
        }
        // The attachment-handle refusals originate as raw manager-side text
        // (manager/mod.rs owns those strings); the command-boundary fold
        // still reduces them to the stable code.
        let handle_refusal = fold_web_session_error(
            WebSessionOperation::Chat,
            "远程控制附件句柄不存在或已过期：webatt_abc123".to_string(),
        );
        assert_eq!(handle_refusal, "web_session_chat_failed");
        assert!(!handle_refusal.contains("webatt_abc123"));
    }

    /// The chat fold must keep the turn-gate busy refusal distinguishable:
    /// the phone classifies `session_turn_in_progress` by code substring to
    /// drive its remote-turn reconciliation and pick the right copy. The
    /// dedicated code's suffix therefore preserves that substring, and every
    /// other chat failure still folds to the generic code.
    #[test]
    fn web_chat_busy_refusals_keep_their_stable_code() {
        let busy = fold_web_chat_error(
            "reserve Web chat turn: session_turn_in_progress\ncaused by /Users/alice/.pinvou3/secret"
                .to_string(),
        );
        assert_eq!(busy, "web_session_turn_in_progress");
        assert!(
            !busy.contains("/Users/alice"),
            "busy fold leaked the raw chain: {busy}"
        );
        assert!(
            !busy.contains('\n'),
            "busy fold kept a multi-line chain: {busy}"
        );
        // The phone-side classifier is a substring match; the dedicated code
        // must keep matching it so the reconciliation path stays wired.
        assert!(busy.contains("session_turn_in_progress"));

        for other in [
            "load Session aux-x: failed to read /Users/alice/.pinvou3/sessions/x: os error 2",
            "远程控制附件句柄不存在或已过期：webatt_abc123",
        ] {
            let folded = fold_web_chat_error(other.to_string());
            assert_eq!(
                folded, "web_session_chat_failed",
                "non-busy chains must fold to the generic code"
            );
            assert!(!folded.contains("session_turn_in_progress"));
        }
    }

    /// The Web artifact size guards must fold both failure classes — the
    /// stat error (its message embeds the resolved absolute host path) and
    /// the oversize refusal — into stable codes, so no host path or raw
    /// zh-only copy reaches the browser.
    #[test]
    fn web_artifact_size_errors_fold_to_stable_codes() {
        let missing = std::env::temp_dir().join(format!(
            "pinvou3-artifact-stat-missing-{}",
            uuid::Uuid::new_v4()
        ));
        let stat_error = ensure_web_artifact_file_size(&missing.to_string_lossy(), 1024)
            .expect_err("stat of a missing artifact must fail");
        assert_eq!(stat_error, "web_artifact_read_failed");
        assert!(
            !stat_error.contains('/'),
            "stat fold leaked a path segment: {stat_error}"
        );

        let existing = std::env::temp_dir().join(format!(
            "pinvou3-artifact-size-guard-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&existing, b"artifact").expect("write size-guard fixture");
        assert!(ensure_web_artifact_file_size(&existing.to_string_lossy(), 1024).is_ok());
        assert_eq!(
            ensure_web_artifact_file_size(&existing.to_string_lossy(), 1).expect_err("oversize"),
            "web_artifact_too_large"
        );
        let _ = std::fs::remove_file(&existing);

        assert_eq!(
            ensure_web_artifact_response("preview body").expect("small preview"),
            "preview body"
        );
        let oversized = "x".repeat(super::MAX_WEB_ARTIFACT_RPC_BYTES + 1);
        assert_eq!(
            ensure_web_artifact_response(oversized).expect_err("oversized preview"),
            "web_artifact_preview_too_large"
        );
    }

    #[test]
    fn web_saved_session_projects_only_browser_fields_and_safe_artifact_paths() {
        let fixtures = [
            (
                "/Users/alice/secret-project",
                "/Users/alice/secret-project/src/main.rs",
                "/Users/alice/secret-project/artifacts/report.md",
                "/Users/alice/.pinvou3/sessions/session-id/artifacts/chart.png",
                "/Users/alice/.pinvou3/sessions/session-id/artifacts",
                "/Users/alice/outside.txt",
            ),
            (
                r#"C:\Users\alice\secret-project"#,
                r#"C:\Users\alice\secret-project\src\main.rs"#,
                r#"C:\Users\alice\secret-project\artifacts\report.md"#,
                r#"C:\Users\alice\.pinvou3\sessions\session-id\artifacts\chart.png"#,
                r#"C:\Users\alice\.pinvou3\sessions\session-id\artifacts"#,
                r#"C:\Users\alice\outside.txt"#,
            ),
        ];

        for (
            workspace,
            context_target,
            in_workspace_artifact,
            private_artifact,
            private_artifact_root,
            outside_artifact,
        ) in fixtures
        {
            let session = saved_session_with_private_paths(
                workspace,
                context_target,
                &[
                    in_workspace_artifact,
                    private_artifact,
                    outside_artifact,
                    "artifacts/existing.txt",
                    "../escape.txt",
                ],
            );
            let projected = serde_json::to_value(WebSavedSession::project(
                &session,
                &[
                    Path::new(workspace).to_path_buf(),
                    Path::new(private_artifact_root).to_path_buf(),
                ],
                "revision",
            ))
            .expect("serialize projected Web session");

            let mut keys = projected
                .as_object()
                .expect("Web session object")
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>();
            keys.sort_unstable();
            assert_eq!(
                keys,
                ["artifacts", "messages", "metadata", "transcript_revision"]
            );
            assert_eq!(projected["metadata"]["workspace"], "secret-project");
            assert_eq!(projected["artifacts"].as_array().unwrap().len(), 3);
            assert_eq!(
                projected["artifacts"][0]["storage_path"],
                "artifacts/report.md"
            );
            assert_eq!(projected["artifacts"][1]["storage_path"], "chart.png");
            assert_eq!(
                projected["artifacts"][2]["storage_path"],
                "artifacts/existing.txt"
            );
            assert_value_does_not_contain(&projected, workspace);
            assert_value_does_not_contain(&projected, context_target);
            assert_value_does_not_contain(&projected, private_artifact_root);
            assert_value_does_not_contain(&projected, outside_artifact);
        }
    }

    #[test]
    fn web_artifact_projection_normalizes_windows_verbatim_paths() {
        for (workspace, storage_path, expected) in [
            (
                r#"C:\Users\alice\secret-project"#,
                r#"\\?\C:\Users\alice\secret-project\artifacts\report.md"#,
                "artifacts/report.md",
            ),
            (
                r#"\\?\C:\Users\alice\secret-project"#,
                r#"C:\Users\alice\secret-project\artifacts\report.md"#,
                "artifacts/report.md",
            ),
            (
                r#"\\server\private\secret-project"#,
                r#"\\?\UNC\server\private\secret-project\artifacts\report.md"#,
                "artifacts/report.md",
            ),
        ] {
            assert_eq!(
                web_artifact_storage_path(Path::new(storage_path), Path::new(workspace)),
                Some(expected.into())
            );
        }
        assert_eq!(
            web_artifact_storage_path(
                Path::new(r#"\\?\UNC\other\private\secret-project\artifacts\report.md"#),
                Path::new(r#"\\server\private\secret-project"#),
            ),
            None,
            "a verbatim UNC path from another authority must fail closed"
        );
    }

    #[test]
    fn web_session_metadata_redacts_workspace_paths() {
        for workspace in [
            "/Users/alice/secret-project",
            r#"C:\Users\alice\secret-project"#,
        ] {
            let session = create_saved_session(&[], "test-model", Path::new(workspace), 0, None);
            let projected = serde_json::to_value(WebSessionMetadata::project(
                session.metadata,
                "revision".into(),
            ))
            .expect("serialize projected Web metadata");
            assert_eq!(projected["workspace"], "secret-project");
            assert_value_does_not_contain(&projected, workspace);
        }
    }
}
