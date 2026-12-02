export const desktopBridgeApi = {
  lifecycle: ['init'],
  state: ['get', 'getMany', 'subscribe', 'subscribeMany'],
  // loadPlatformCapabilities (sync merge, D2 bridge.js MERGE-3WAY): the
  // semantic capability probe over get_platform_capabilities (open Rust
  // lib.rs commands::runtime::get_platform_capabilities) — desktop-only, the
  // web host keeps no such facade entry.
  platform: ['loadPlatformCapabilities', 'refreshConnectorAuthGates'],
  // interruptAndSend / steer (sync merge, D2 chat.js MERGE-3WAY): the A-form
  // interrupt-and-steer chain lands in the desktop chat facade; the web lane
  // carries no steering (bridge/steer resolution hooks are desktop-only).
  chat: ['cancelGeneration', 'cancelShellTask', 'editQueued', 'getComposerDraft', 'interruptAndSend', 'interruptAndSendQueued', 'prefillComposer', 'prioritizeQueued', 'removeQueued', 'restoreTaskDraft', 'retryFirstTurn', 'sendMessage', 'sendMessageToSession', 'setComposerDraft', 'steer'],
  auxChat: ['ensure', 'reset', 'send', 'snapshot'],
  voice: ['abandonVoiceResult', 'appendVoiceText', 'beginVoiceSubmission', 'cancelVoiceAsrSetup', 'cancelVoiceInput', 'clearVoiceInput', 'closeVoiceAsrSetup', 'completeVoiceSubmission', 'dismissVoiceInput', 'getVoiceOperationId', 'hasVoiceSubmissionPending', 'installVoiceAsr', 'setVoiceShortcutEnabled', 'startVoiceInput', 'syncVoiceShortcutRecording'],
  // cancelKbModel follows the checkDependencies shape: the JS facade exists on
  // both hosts, but the Rust kb_model_cancel command stays off the web
  // access-policy (denied-and-caught; see web_access_contract's anti-pin).
  knowledge: ['cancelKbModel', 'downloadKbModel', 'kbModelStatus', 'listCollections', 'loadKnowledgeEmbedderAfterFirstFrame', 'mountCollection', 'mountRemoteCollection', 'removeCollection', 'removeRemoteCollection', 'setCollectionEnabled', 'setRemoteCollectionEnabled', 'unmountCollection'],
  scheduled: ['createScheduledTask', 'deleteScheduledTask', 'dismissScheduledTaskError', 'exitScheduledRunChat', 'loadScheduledTaskRecentRuns', 'loadScheduledTasks', 'openScheduledRunChat', 'pauseScheduledTask', 'refreshScheduledTaskData', 'resumeScheduledTask', 'runScheduledTaskNow', 'selectScheduledTask', 'startScheduledTaskChat', 'updateScheduledTask'],
  sessions: ['archiveSession', 'boundDraftMode', 'createNewSession', 'deleteSession', 'exportSessionArchive', 'getSessionWorkspaceBinding', 'materializeSession', 'onSessionDeleted', 'pickDraftWorkspace', 'rememberDraftWorkspaceRecent', 'renameSession', 'restoreArchivedSession', 'setDraftWorkspace', 'switchToSession', 'toggleSessionPinned'],
  monitor: ['clearMonitorStats', 'startMonitorPolling', 'stopMonitorPolling'],

  settings: ['listBuiltinFeatures', 'saveSearchSettings', 'saveSearchSettingsAndRestart', 'saveSettings', 'setBuiltinFeatureEnabled', 'setGlobalShortcutConfig', 'setSelectedPet'],
  feedback: ['submitFeedback'],
  vllm: ['discoverLocalVllm'],
  multiAgent: ['listSubagentTranscripts', 'readSubagentTranscript'],
  // reloadSavedModels (round-1 review M9): post-batch refresh twin of the
  // saveModel reload tail — one loader burst after a confirmed add-all batch
  // whose rows were saved with { deferRefresh: true }. Lane-agnostic: both
  // bridges reload exactly what their own saveModel chain reloads.
  models: ['deleteModel', 'getImageInputCapability', 'loadSessionModel', 'probeEndpointModels', 'probeLocalServerKind', 'readLastSuccessfulModelsEvidence', 'readModelsReadGeneration', 'readPublishedModelsEvidence', 'reloadSavedModels', 'revealModelApiKey', 'saveModel', 'setActiveModel', 'switchModel', 'testImageInputCapability', 'testModelConnection'],
  interaction: ['acceptPlan', 'cancelUserInput', 'compactNow', 'confirmCodeYolo', 'decideApproval', 'discardPlan', 'dismissPinvouReview', 'editLastTurn', 'exitPlanToYolo', 'getCodePermissionPrefs', 'getPendingApprovals', 'inspectPinvou', 'planStuckGo', 'planStuckGoAuto', 'planStuckReplan', 'refreshModeDefaults', 'resolvePinvouReview', 'setAskOnGuardrail', 'setDraftMode', 'setModeLane', 'setMultiAgentMode', 'setPlanModeNext', 'setSessionMode', 'submitUserInput', 'summonPinvou', 'syncModeState', 'toggleSuperPerm'],
  rendering: ['renderMarkdown'],
  remoteControl: ['refreshRemoteControlQr', 'refreshRemoteControlStatus', 'revokeRemoteHostWorkspace', 'startRemoteControl', 'stopRemoteControl'],
  artifacts: ['artifactInfo', 'downloadArtifact', 'listDeliverableIndex', 'openArtifactExternal', 'openContainingFolder', 'openScheduledTaskFolder', 'openUserExternalUrl', 'readArtifactImageB64', 'readArtifactText', 'readArtifactThumbnail', 'renderArtifactVisual', 'revealSessionFolder', 'writeArtifactText'],
  attachments: ['addAttachmentByPath', 'addPasteImage', 'addPasteImageFromClipboard', 'notifyPasteRejected', 'openConversationAttachment', 'pickAndAttach', 'removeAttachment', 'resolveConversationAttachment', 'revealConversationAttachment', 'uploadDeviceFiles'],
  files: [
    'pickFeedbackFiles',
    'pickFiles',
    'pickFolders',
    'pickManageFolder',
    'pickRebindFolder',
    'pickWorkspaceFolder',
  ],
  personas: ['createPersona', 'deletePersona', 'equipPersona', 'getPersonas', 'loadPersonas', 'postCardCreatorIntro', 'readPersonaBody', 'unequipPersona', 'updatePersona'],
  memory: ['confirmMemoryCandidate', 'deleteMemoryItem', 'ignoreMemoryCandidate', 'loadMemoryOverview', 'loadOrganizeHistory', 'neverMemoryCandidate', 'organizeMemory', 'saveMemoryProfilePatch', 'updateMemoryItem'],
  updater: ['cancelUpdate', 'checkForUpdate', 'downloadAndInstallUpdate', 'restartApp'],
  dependencies: ['checkDependencies', 'installDependencies'],
  projects: ['alignSessionToProject', 'createProject', 'deleteProject', 'ensureFolderProjects', 'loadProjects', 'moveSessionToProject', 'rebindWorkspaceRoot', 'renameProject', 'setNeverMaterialize', 'setPrimaryRoot', 'updateProjectRoots'],
  // Computer use drives the local machine: the desktop backend exposes it, the
  // web surface carries only rejecting stubs (the RPC allowlist excludes the
  // commands entirely, same policy as browser:*).
  computerUse: ['confirm', 'deny', 'grant', 'permissionStatus', 'refreshStatus', 'requestPermissions', 'revoke', 'setEnabled', 'setVirtualDisplayPreference', 'stop'],
};

// These methods intentionally depend on desktop lifecycle or local machine
// resources. Web may omit them, but every other desktop method must exist.
export const desktopOnlyBridgeApi = {
  platform: ['loadPlatformCapabilities', 'refreshConnectorAuthGates'],
  voice: ['installVoiceAsr', 'setVoiceShortcutEnabled', 'syncVoiceShortcutRecording'],
  knowledge: ['downloadKbModel', 'loadKnowledgeEmbedderAfterFirstFrame', 'mountRemoteCollection', 'removeRemoteCollection', 'setRemoteCollectionEnabled'],
  // 多智能体开关是桌面专属操作（ADR-0006）：Web 端只读呈现。
  // tri-mode（plan/auto/yolo）安全模型：会话级守卫询问开关、审批卡决策与
  // 挂起查询、plan-stuck 的 Auto 档继续——直连 Tauri 后端命令
  // （set_ask_on_guardrail / decide_approval / get_pending_approvals），
  // Web 端无对应决策面，保持桌面专属。setSessionMode 曾随之上列
  // （评审 P2 前的「桌面专属」一刀切）：其 set_session_mode 命令本就在
  // Web access-policy 白名单内，Web 桥现在同样暴露它——Auto→Yolo 的
  // 逃生切换在 Web 必须可达（Auto 会话的发送门 otherwise 锁死浏览器
  // 用户）；进入 Auto 仍由 ChatView 的 Web 门挡住（Web 面无法决策审批卡）。
  interaction: ['decideApproval', 'getPendingApprovals', 'planStuckGoAuto', 'setAskOnGuardrail', 'setMultiAgentMode'],
  // Draft workspace selection needs the system directory dialog (TAURI.dialog)
  // and the create_session workspacePath parameter channel; the Web side has no
  // such backend, so ChatView's method-existence guard skips rendering the
  // selector.
  // Session archive export writes the local-disk tar.xz via a native save
  // dialog over ~/.pinvou3/sessions; web keeps no local session store.
  // boundDraftMode (round-11 M6) describes the posture a CHAT DRAFT takes
  // once a workspace pick binds it — the workspace channel itself is
  // desktop-only, so the web side has no such surface.
  // rememberDraftWorkspaceRecent (round-18 M3) records the single-entry
  // picker's pick into the recents list; without the desktop staging channel
  // there is nothing to record, so it rides the same desktop-only lane.
  sessions: ['exportSessionArchive', 'materializeSession', 'pickDraftWorkspace', 'rememberDraftWorkspaceRecent', 'setDraftWorkspace', 'boundDraftMode'],
  // The queued chip's zap-send goes through the foundation EnginePool and needs
  // the Tauri command channel; web has no such backend.
  chat: ['steer', 'interruptAndSend', 'interruptAndSendQueued'],
  // Clipboard-image paste fallback reads the machine the app window runs on.
  // In a web relay session that is the remote desktop, not the browser user's
  // machine — pasting must stay on the browser's own clipboardData there.
  attachments: ['addPasteImageFromClipboard'],
  // Builtin feature toggles: the registry read (list_builtin_features) is
  // lane-agnostic and web-allowed (the session-mention gate in ChatView must
  // see the host's switch state from a browser too, PR #586);
  // set_builtin_feature_enabled stays a desktop-only write channel — the
  // contract hook for future per-feature settings pages, no consumer yet.
  // saveSettingsAndRestart/saveSearchSettingsAndRestart restart the desktop
  // process in place; the web host has no restart channel.
  // setGlobalShortcutConfig registers an OS-wide key grab through the desktop
  // Rust command; a browser has no such backend (the settings section is
  // hidden behind !isWeb). list_builtin_features left this desktop-only list
  // in PR #586: the registry read is lane-agnostic now (see above); only the
  // write channel (set_builtin_feature_enabled) and the OS-wide key grab stay
  // desktop-only.
  settings: ['saveSearchSettingsAndRestart', 'setBuiltinFeatureEnabled', 'setGlobalShortcutConfig'],

  // Local vLLM discovery probes loopback services on the desktop host; the web capability bit is always false
  // and the command is not in the access-policy allowlist. Deliberate exception (round-2 review M7): the
  // single-endpoint probe_endpoint_models (one caller-supplied URL per invocation; the remote ladders stay
  // no-redirect and pinned, while the local lane may follow redirects with Bearer stripped on any host-or-port change (scheme is not compared) —
  // round-4 amendment) IS web-allowlisted for the model form's fetch-models button —
  // keyring-blind, caller-supplied key only. Its reach is disclosed (round-3 review M5 amendment) in
  // tests/web_access_contract.test.mjs: GLOBAL, not loopback-private — the command accepts any caller-supplied
  // URL and the remote ladders classify any public host (a port/service oracle with the desktop as vantage,
  // bounded only by MAX_RPC_IN_FLIGHT=32). This local discovery itself stays desktop-only.
  vllm: ['discoverLocalVllm'],
  // In-app upgrade: check/download/install/restart all depend on the local package manager; on the web
  // only the version-number read is available (the appUpdate capability bit is always false).
  updater: ['cancelUpdate', 'checkForUpdate', 'downloadAndInstallUpdate', 'restartApp'],
  // Remote control (desktop web-proxy management) depends on the web_access_* admin commands and is unavailable
  // on the web (the webAccessAdmin capability bit is always false).
  // refreshRemoteControlStatus (sync merge, D2 remote-control.js MERGE-3WAY):
  // the A-form web_access:status listener's full-refresh tail; it only reads
  // the open web_access_status command — the closed relay settings face
  // (getWebRelaySettings/setWebRelayAddress) stays stripped.
  remoteControl: ['refreshRemoteControlQr', 'refreshRemoteControlStatus', 'revokeRemoteHostWorkspace', 'startRemoteControl', 'stopRemoteControl'],
  // One-click install of missing dependencies elevates via pkexec apt and is unavailable on the web (the dependencyInstall
  // capability bit is always false). The check_dependencies command is likewise not web-allowlisted: checkDependencies
  // stays in the expected list above (the JS facade exists on both hosts), but the Rust command is policy-denied on web,
  // and the web hides the whole dependency section behind that capability bit — do not move checkDependencies into this
  // desktop-only list.
  dependencies: ['installDependencies'],
};

// 整域桌面专属：Web 端连域都不存在（区别于 platform 这类"空域仍在"）。
// 后端 remote_control 漏斗另有权威封禁。projects 是本地会话归档分组
// （~/.pinvou3/projects/projects.json），Web 端没有对应后端。
export const desktopOnlyBridgeDomains = ['multiAgent', 'projects'];

export function expectedWebBridgeApi() {
  return Object.fromEntries(
    Object.entries(desktopBridgeApi)
      .filter(([domain]) => !desktopOnlyBridgeDomains.includes(domain))
      .map(([domain, methods]) => {
        const desktopOnly = new Set(desktopOnlyBridgeApi[domain] || []);
        return [domain, methods.filter(method => !desktopOnly.has(method))];
      }),
  );
}
