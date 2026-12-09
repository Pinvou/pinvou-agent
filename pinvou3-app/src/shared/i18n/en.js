import { trayLabels } from './tray/en.js';
// English UI dictionary. Loaded lazily via ensureLanguage("en"). Must cover every zh
// leaf key — enforced by the parity assertion in tests/ui_language_coverage.test.mjs.
// ja falls back to en via the spread inside i18n/ja.js, so a missing en key breaks both.
// The i18n.js aggregate shim and Node contract tests (ui_language_coverage) statically import all three;
// the split only affects browser chunks.

/* eslint-disable sonarjs/no-nested-template-literals, sonarjs/no-unenclosed-multiline-block -- compact i18n dictionary: nested templates mirror the copy structure one-to-one; credential field names are false-positive secrets */
import { browserEn } from './browser.js';

const conversationEn = {
  completed:'Completed', failed:'Failed', interrupted:'Interrupted', cancelled:'Cancelled', limitReached:'Limit reached', processing:'Processing', processingActive:'Processing',
  waitingPermission:'Waiting for permission', waitingInput:'Waiting for your input', waitingInputShort:'Waiting for input',
  goLatest:label=>`${label}. Go to latest message`,
  elapsed:milliseconds=>{ const seconds=Math.max(0,Math.floor(milliseconds/1000)); if(seconds<60)return `${seconds}s`; const minutes=Math.floor(seconds/60); const remaining=seconds%60; return remaining?`${minutes}m ${remaining}s`:`${minutes}m`; },
  segments:count=>`${count} commands`, running:'Running', executionFailed:'Execution failed', executionFinished:'Finished',
  command:'Command', workingDirectory:'Working directory', output:'Output', webContent:'Web content', iwencaiNews:'iWenCai News', webSearch:'Web search', search:'Search', textContent:'Text', webPage:'Web page', shellCommand:'Terminal command',
  results:count=>`${count} results`, recognizedResults:count=>`${count} results found`, returnedResults:'Results returned', inProgress:'In progress',
  searchCompacted:'Search results were passed to the Agent; no stable entries could be extracted from the compacted result.',
  resultSummaryOnly:'Only recognizable result summaries are shown to reduce context usage.', collapseRaw:'Hide raw data', viewRaw:'View raw data', rawData:'Raw data',
  requestFailed:'Request failed', returned:'Returned', contentTruncated:'Content truncated', contentPreview:'Content preview',
  responseTruncated:'The response exceeded the fetch limit. The Agent received the truncated content.',
  fileChange:'File change', tool:'Tool', arguments:'Arguments', result:'Result', executing:'Executing', executionSteps:'Execution steps',
  items:count=>`${count} items`, failedItems:count=>`${count} failed`, thinking:'Thinking', thoughtCompleted:'Thinking complete', plan:'Plan',
  permissionRequest:agent=>`${agent} requests permission`, protectedOperation:'Run a protected operation', operationArguments:'Operation arguments',
  allowOnce:'Allow once', allowSession:'Allow for this session', reject:'Reject', handled:'Handled', expired:'This request has expired',
  usage:(input,output)=>`Input ${input} · Output ${output}`, contextUsage:(used,size)=>`Context ${used} / ${size}`,
  attachment:'Attachment', operations:(count,failedCount)=>`${count} operations${failedCount?` · ${failedCount} failed`:''}`, copyReply:'Copy response', copyReplySuccess:'Copied', copyReplyFailed:'Copy failed',
  exportReply:'Export', exportReplyTitle:'Export response', exportMarkdown:'Markdown document', exportMarkdownHint:'Default; preserves source formatting', exportHtml:'HTML document', exportHtmlHint:'Best for viewing in a browser', exportSuccess:'Exported', exportFailed:'Export failed', exportTooLarge:'The response exceeds the export size limit',
  shareReply:'Share', shareReplyTitle:'Share response', shareSystem:'System share', shareSystemHint:'Choose an installed communication app', shareApps:'Copy content and open app', shareSuccess:'Shared', shareCopiedOpen:app=>`Content copied. Tried to open ${app}; paste there to send.`, shareCopiedWeb:app=>`Content copied. Open ${app} and paste to send.`, shareFailed:'Share failed', shareUnavailable:'System share is unavailable; content was copied', shareTargets:{wechat:'WeChat',wecom:'WeCom',feishu:'Feishu',dingtalk:'DingTalk',qq:'QQ'},
  technicalDetails:'Technical details',
};

const codexEn = {
  unknownDirectory:'Unknown directory', temporaryWorkspace:'Temporary workspace', projectMissing:'Original project directory no longer exists',
  applyingConfig:'Applying configuration…', stop:'Stop', workspace:'Workspace', workspaceTitle:'View Agent workspace files and changes',
  branches:'Branches', branchTooltip:'View and switch Git branches',
  branchSwitchDirtyConfirm:(branch, count)=>`The workspace has ${count} uncommitted change(s). Choose how to switch to "${branch}":`,
  branchSwitchCancel:'Cancel',
  branchSwitchCarry:'Carry changes', branchSwitchCarryHint:'Carry changes over to the target branch; if they conflict, the switch fails and your changes stay untouched',
  branchSwitchStash:'Stash and switch', branchSwitchStashHint:'Stash changes first (git stash -u) and restore them automatically after switching; the stash is kept if the restore conflicts',
  branchSwitchCommit:'Commit and switch', branchSwitchCommitHint:'Commit all changes (including untracked files) on the current branch, then switch',
  branchSwitchCommitPlaceholder:'Commit message (required)',
  branchSwitchCommitPrompt:(branch)=>`Commit all uncommitted changes on the current branch, then switch to "${branch}":`,
  branchSwitchBusyError:'The Agent is running. Wait for the current task to finish before switching branches',
  recreatePrefix:'The original project directory no longer exists. ', recreate:'Recreate session',
  welcomeTitle:'Use a coding Agent for coding tasks',
  activeHint:'Tool calls, reasoning, plans, and permission requests are shown with their original ACP semantics, separate from Pinvou work-session messages.',
  nativeActiveHint:'Tool calls, reasoning, and confirmations are shown with Pinvou Engine semantics, on the same engine lane as work sessions.',
  draftHint:'Start typing to create a temporary session, or choose a project directory from the lower-left corner of the composer.',
  nativeDraftHint:'Start typing to create a temporary session, or choose a project directory from the lower-left corner so Pinvou works directly in it.',
  attentionLatest:'A request needs attention. Go to latest', latest:'Go to latest', removeReference:path=>`Remove workspace reference ${path}`,
  model:'Model', permissionMode:'Permission mode', sessionModeTitle:'Session mode reported by the ACP Agent',
  relayNoModelHint:'The active relay provider has no model configured: official models will not work through it. Set a model for this provider in Settings first.',
  configLabels:{ mode:'Permission mode', collaboration_mode:'Collaboration mode', model:'Model', reasoning_effort:'Reasoning effort', 'fast-mode':'Fast mode' },
  agentCommands:'Agent commands',
  placeholder:'Ask the coding Agent to edit code, run commands, or explain the repository…', temporarySession:'Temporary session', untitledSession:'Untitled code session',
  chooseProject:'Choose project directory', chooseProjectDesc:'Let the Agent work directly in a real project',
  temporarySessionDesc:'Use an isolated directory managed by Pinvou', recentProjects:'Recent projects',
  nativeBlockedNotice:'A dangerous command was blocked and not executed',
  rewindChip:n=>n>0?`Rewind to turn ${n}`:'Rewind to before turn 1',
  rewindChipConversationOnly:n=>n>0?`Rewind conversation to turn ${n}`:'Clear conversation only',
  rewindDialogTitle:'Confirm rewind',
  rewindChangesToUndo:'Code changes to undo', rewindConversationLabel:'Conversation',
  rewindConversationTarget:n=>n>0?`The conversation will be truncated to the end of turn ${n}; later turns are removed`:'The entire conversation will be cleared',
  rewindConversationOnlyNote:'No code snapshot is available for this turn; only the conversation is rewound and your code stays unchanged.',
  rewindPreRestoreNote:'The current code state is saved as a rollback point first, so you can rewind again to undo this.',
  rewindNoChanges:'No file changes after this point',
  rewindAdded:count=>`${count} added`, rewindModified:count=>`${count} modified`, rewindDeleted:count=>`${count} deleted`, rewindOther:count=>`${count} other`,
  rewindStatus:{added:'Added',modified:'Modified',deleted:'Deleted',renamed:'Renamed',copied:'Copied',gitlink:'Nested repo (not rewound)',other:'Other'},
  rewindMoreFiles:count=>`${count} more file(s)`,
  rewindLoading:'Loading changes…', rewindPreviewFailed:'Failed to load the change preview',
  rewindConfirm:'Rewind', rewindCancel:'Cancel', rewindBusy:'Rewinding…',
  rewindInFlightBusy:'Another session still has a rewind or undo in progress; please wait for it to finish.',
  rewindRetryReload:'Retry reload', rewindReloadRetryNote:'The operation took effect, but reloading the session failed. Retrying only reloads the session; it does not repeat the operation.',
  rewindNoticeRestored:n=>n>0?`Rewound to the end of turn ${n}: code and conversation restored. The pre-rewind code state was saved as a rollback point, so you can undo this.`:'Rewound to before turn 1: code and conversation restored. The pre-rewind code state was saved as a rollback point, so you can undo this.',
  rewindNoticeDegraded:'Conversation rewound; the code snapshot for that point is unavailable (possibly evicted), so the code was not changed.',
  rewindNoticeConversationOnly:'Conversation rewound; the code was not changed.',
  rewindNoticeCompaction:'Note: this session went through conversation compaction, so the model context may still contain earlier summaries after the rewind.',
  rewindUndo:'Undo rewind', rewindUndoTitle:'Confirm undo rewind',
  rewindUndoBody:n=>`This restores the code to its pre-rewind state and brings back the ${n} truncated turn(s) of conversation.`,
  rewindUndoBodyConversationOnly:n=>`That rewind only truncated the conversation (your code was not changed); this brings back the ${n} truncated turn(s) of conversation and leaves the code as is.`,
  rewindUndoConfirm:'Undo rewind', rewindUndoBusy:'Undoing…',
  rewindUndoDone:'Rewind undone: code and conversation are back to their pre-rewind state.',
  compactStart:'Compacting context', compactDone:'Context compacted', compactFail:'Context compaction failed', compactCancel:'Context compaction canceled',
  nativeToolGateDecision:(tool,decision,reason,risk,agent)=>`Permission gate ${decision === 'allowed' ? 'allowed' : decision === 'denied' ? 'denied' : 'could not review'} ${tool || 'tool'}${agent ? ` for agent ${agent}` : ''}${risk ? ` · risk ${risk}` : ''}${reason ? ` · ${reason}` : ''}`,
  nativeCompactInactive:'The session engine is not running yet. Send a message before compacting the context',
  nativeUsageTitle:(used,pct)=>`Context used: ${used}${pct == null ? '' : ` (${pct}%)`}. Click to compact now and free up session memory`,
  nativeMemory:'Memory', nativeMemoryTitle:'Memories active in this session',
  // Native-lane Plan approval card: status/failure copy mirrors the bridge BT table.
  nativePlanApproved:'✅ Approved', nativePlanDiscarded:'🚪 Plan discarded',
  nativePlanSuperseded:'📜 Superseded by a newer plan', nativePlanHistorical:'📜 Past plan',
  nativePlanAcceptFailed:'⚠️ accept_plan failed: ', nativePlanDiscardFailed:'⚠️ discard_plan failed: ',
  addAttachment:'Add attachment', commandsAvailable:'Commands reported by the Agent', commandsAfterSession:'Agent commands sync after a session is created',
  connectedSuffix:'connected', notReadySuffix:'not ready',
  notSet:'Not set', choiceTitle:'The Agent needs your choice', submit:'Submit', cancel:'Cancel', submitted:'Submitted', canceled:'Canceled', inputExpired:'This input request has expired',
  checking:'Checking ACP Agents…', bridgeUnavailable:'Codex ACP Bridge unavailable',
  viewLoading:'Loading code mode…', viewLoadFailed:'Failed to load code mode, possibly due to an unstable network connection.', viewRetry:'Retry',
  bridgeRepair:'Repair or reinstall Pinvou. In development, run npm run prepare:codex-bridge.',
  cliMissing:agent=>`${agent} CLI not detected`, cliOutdated:(version,minVersion)=>`Detected old version ${version} (requires ≥ ${minVersion})`,
  cliUpdateAvailable:(agent,version,latest)=>`${agent} is ${version || 'unknown'}; the latest official version is ${latest || 'unknown'}. Upgrading is recommended`,
  cliUpdateRequired:(agent,version,latest)=>latest?`${agent} is ${version || 'unknown'} and must be upgraded to ${latest}`:`${agent}${version ? ` ${version}` : ''} must be upgraded before you can continue`,
  packageManagerUpgradeHint:source=>source==='brew'?'This version was installed via Homebrew and will be upgraded with the same package manager—no second copy will be installed':source==='npm'?'This version was installed via npm and will be upgraded with the same package manager—no second copy will be installed':'It will be upgraded with the corresponding package manager, without installing a second copy',
  upgrade:'Upgrade', declineUpgrade:'Not now',
  officialScriptHint:agent=>`Run the official ${agent} install script (no administrator rights required)`, confirmInstall:'Install', installing:'Installing…',
  manualInstallHint:agent=>`Install the ${agent} CLI manually, then choose "Check again"`, manageAgentOnDesktop:agent=>`Install, upgrade, or authorize ${agent} on the target desktop, then check again here`,
  waitingAgentLogin:agent=>`Waiting for ${agent} authorization`, agentNotLoggedIn:agent=>`${agent} is not signed in`,
  finishAgentAuth:agent=>`Complete ${agent} authorization in the browser; Pinvou will connect automatically`,
  agentLoginHint:agent=>`Authorize with your ${agent} account`,
  deviceCode:code=>`Device code: ${code}`, authorizationCodePlaceholder:'Paste the Claude authorization code from your browser',
  submitAuthorizationCode:'Submit authorization code', loginRequiredBeforeSend:'Sign in to the Agent before sending a message',
  openingAuth:'Opening the Agent authorization page…',
  reopenAuth:'Reopen authorization page', waitAuth:'Waiting for authorization…', authorize:'Authorize',
  chooseProjectDialog:'Choose project directory', addAttachmentDialog:'Add attachments',
  attachmentsParsing:'Attachments are still being parsed. Please wait', sessionSyncing:'ACP session configuration is still syncing. Please wait',
  operationFailed:'ACP Agent operation failed. Please retry', showRawErrors:true,
  recheck:'Check again', setupRequired:'Agent is not ready',
  setupHints:{ kimi_cli_missing:'Install the Kimi Code CLI first', kimi_auth_required:'Authorize with your Kimi account using the device code', claude_cli_missing:'Install the Claude Code CLI first and make sure claude is on PATH (on macOS: brew install --cask claude-code)', claude_auth_required:'Authorize with your Claude account in the browser, or set ANTHROPIC_API_KEY' },
  accountAndService:'Account and service status',
  accountAuthorized:'Account authorized', accountNotAuthorized:'Account not authorized', serviceAbnormal:'Service issue',
  switchAccount:'Switch account', switchAccountAffectsSessions:'The new account applies to every session using this Agent',
  entitlementUnavailable:agent=>`${agent} membership is unavailable`,
  quotaUnavailable:agent=>`${agent} quota is exhausted`,
  authorizationExpired:agent=>`${agent} authorization expired`,
  serviceUnavailable:agent=>`${agent} is temporarily unavailable`,
  accountRecoveryHint:'This account may be expired or out of quota. Switch accounts to continue; existing sessions and messages are preserved.',
  serviceRecoveryHint:'Check the service again. If the issue continues, retry later or switch accounts.',
  errorDetails:'View error details', dismissNotice:'Dismiss',
  agentUnresponsive:agent=>`${agent} has stopped responding`,
  agentStderr:agent=>`${agent} reported a problem`,
  agentStallHint:'No new events in this turn yet. You can keep waiting, or press Stop to settle it.',
  agentStallCancelHint:'The agent is still unresponsive, so Stop was requested automatically. Waiting for it to settle.',
  agentStallSettledHint:'The agent stopped responding for too long, so this turn was settled as interrupted. You can send again or continue.',
  agentCancelTimeoutHint:'Stop was not acknowledged by the agent, so this turn was settled as interrupted.',
  agentStderrHint:'Agent adapter error shown with sensitive details redacted; the original is recorded only in the session log.',
  agentStderrNoDetailHint:'The agent adapter reported a problem; raw details remain available only in the desktop session log.',
  agentRestarted:agent=>`${agent} session restarted`,
  agentStallRestartHint:'The same session stopped responding repeatedly, so your next message will continue in a fresh agent session; whether the earlier conversation comes along depends on that agent\'s resume support, and we will tell you which one happened after the switch.',
  agentRestartHint:'The previous agent session stopped responding repeatedly, so a fresh one took over; the conversation history is kept, and any unfinished turn needs to be sent again.',
  agentRestartFreshHint:'The previous agent session stopped responding repeatedly, so a fresh one took over. This agent could not restore the earlier conversation, so please restate the context you need; any unfinished turn needs to be sent again.',
  runtimeSources:{ system:'System CLI', override:'Custom CLI', bundled:'Bundled bridge', legacy_bundled:'Bundled Codex' },
};

const acpProvidersEn = {
  sectionDesc:'Configure third-party relay providers (API URL, model, and key) and switch between them or back to official login with one click. Switching affects every entry point that uses this CLI on this machine (terminal, IDE plugins).',
  agentCodex:'Codex', agentClaude:'Claude Code', agentKimi:'Kimi',
  official:'Official login', current:'Active', external:'External relay config detected', externalDesc:'The config file contains a relay configuration that cannot be attributed to a current provider; it may have been written by an external tool or manually. App switching will not overwrite it.', keyOk:'Key saved', keyNone:'No key', notEnabled:'Not enabled',
  switch:'Switch', switchOk:'Switched', restoredOfficial:'Official login restored', restoreOfficial:'Switch to official', deleted:'Deleted', uninstallDone:'Uninstalled', currentOverriddenByEnv:'Switched · overridden by env', effectiveTitle:'Effective config (from CLI config file)', noAnthropicEndpointWarning:'This provider has no Anthropic-compatible endpoint. Claude Code only supports the Anthropic protocol. Confirm the endpoint works or use another relay.', wireResponses:'Responses',
  edit:'Edit', delete:'Delete', addProvider:'Add provider',
  providerName:'Name', providerNamePlaceholder:'e.g. My relay', providerOther:'Other',
  presetAnthropic:'Anthropic Official', presetOpenai:'OpenAI Official', presetMoonshot:'Moonshot Kimi', presetKimiCode:'Kimi Code', presetDeepseek:'DeepSeek', presetZhipu:'Zhipu GLM', presetQwen:'Tongyi Qwen', presetDoubao:'Doubao', presetMinimax:'MiniMax', presetXai:'xAI Grok', presetOpenrouter:'OpenRouter', presetSiliconflow:'SiliconFlow', presetGroq:'Groq',
  baseUrl:'Base URL', baseUrlPlaceholder:'https://api.example.com/v1',
  wireApi:'Wire protocol', wireAnthropic:'Anthropic-compatible', wireOpenai:'OpenAI-compatible', wireKimi:'Kimi native',
  model:'Model', modelPlaceholder:'e.g. claude-sonnet-4-5 / gpt-5.2', modelOptional:'Optional',
  modelSlotsTitle:'Fine-grained models (opus / sonnet / haiku / fable / subagent)', modelSlotsHint:'Auto-filled from the model above; edit individually if needed. All are required — empty slots fall back to official traffic.', modelSlotsRequired:'All five fine-grained model slots are required',
  slot_opus:'Opus slot', slot_sonnet:'Sonnet slot', slot_haiku:'Haiku slot', slot_fable:'Fable slot', slot_subagent:'Subagent',
  secretSet:'Set (value hidden)',
  contextWindow:'Context window', contextWindowPlaceholder:'e.g. 200000 / 1048576', contextWindowHint:'Leave empty for the CLI default (200000). A wrong value truncates conversations early—when in doubt, leave it empty.', contextWindowInvalid:'Context window must be a positive integer',
  apiKey:'API Key', apiKeyPlaceholder:'Enter API Key', apiKeyHint:'A saved key is required to switch',
  showKey:'Show', hideKey:'Hide',
  thirdPartyWarning:'Pinvou never uploads your API Key.',
  cancel:'Cancel', save:'Save', saving:'Saving…',
  deleteTitle:'Delete provider?', deleteDesc:name=>`This removes ${name} and its saved key. If it is active, official login will be restored automatically.`, deleteConfirm:'Delete',
  deleteKeyConfirm:'Clearing the API Key field will delete the saved key. Continue?', apiKeyEmptyConfirm:'No API key entered: switching to this provider later requires a saved key. Save anyway?',
  empty:'No providers yet', emptyHint:'Add a third-party relay, then switch to it with one click.',
  export:'Export', import:'Import',
  exportWarningTitle:'The export file contains plaintext keys', exportWarningDesc:'The export file contains API keys in plaintext. Keep it safe and do not share it. Select the text to copy it manually.', selectAll:'Select all',
  importWarningTitle:'The import file may contain plaintext keys', importWarningDesc:'Make sure the JSON comes from a trusted source: it may contain API keys in plaintext. Do not forward it to others after importing.',
  importDone:p=>`Import finished: ${p.imported} added${p.idConflicts?`, ${p.idConflicts} id conflicts regenerated`:''}${p.skipped?`, ${p.skipped} invalid entries skipped`:''}`,
  envConflictTitle:'Environment variable override detected', envConflictDesc:'These environment variables are set and take precedence over config files: switching providers or restoring official login may not take effect.',
  cliSection:'CLI status', version:'Version', authenticated:'Authenticated', notAuthenticated:'Not authenticated', notInstalled:'Not installed',
  install:'Install', installing:'Installing…', cancelInstall:'Cancel install', installCancelled:'Install cancelled', update:'Update', uninstall:'Uninstall', recheck:'Check again',
  installCmd:'Command', installLatest:'Latest output', phaseChecking:'Checking…', phaseInstalling:'Installing…', phaseDone:'Done', phaseFailed:'Failed', phaseCancelled:'Cancelled',
  rechecking:'Checking again…',
  login:'Log in', logout:'Log out', loggedOut:'Logged out', logoutRelayDisabled:'A relay is active. Switch back to official login before logging out.', loginWaiting:'Finish signing in from your browser…', openLoginUrl:'Open sign-in link', loginCodePlaceholder:'Paste the authorization code', submitCode:'Submit',
  uninstallTitle:'Uninstall {agent}?', uninstallDesc:'The CLI will be uninstalled according to its install source (brew / npm / official script). Uninstall is blocked while sessions are running.',
  uninstallCleanup:'Also delete config files, saved providers, and keys', uninstallCleanupHint:'Unchecked by default; deletion cannot be undone',
  uninstallBusy:'Uninstalling…', loading:'Loading…', loadFailed:'Failed to load', retry:'Retry', configUnreadable:'Config file unreadable', configUnreadableDesc:'The CLI config file for this agent cannot be parsed. Switching is blocked to avoid overwriting your config; fix or remove the file and try again.',
  sessionProvider:'Session provider', sessionProviderDesc:'Provider pinned to this session; defaults to the global setting', sessionOfficial:'Follow global',
  faultManage:'Manage providers',
};

export const dictEn = {
  tray: trayLabels,
  ...browserEn,
        langTag: 'en',
        acpAgent: 'ACP Agent',
        newChat: 'New chat', currentChat: 'Current chat', searchChats: 'Search chats', scheduledPlans: 'Scheduled tasks', monitor: 'Status', multiAgentDesktopOnly: 'This swarm conversation is currently available only in the desktop app.', toolStore: 'Plugin Center', cardPool: 'Card Deck', recent: 'History',   sidebarTaskList: 'Tasks', sidebarTaskFilter: 'Filter', sidebarTaskFilterAll: 'All', sidebarTaskFilterPinned: 'Pinned', sidebarTaskFilterCode: 'Projects', sidebarTaskFilterCodeSessions: 'Code sessions', sidebarTaskFilterScheduled: 'Scheduled tasks', sidebarTaskSort: 'Sort', sidebarTaskSortPinnedFirst: 'Pinned first', sidebarTaskSortRecent: 'Recent', sidebarTaskEmpty: 'No tasks', sidebarViewAll: 'View all', sidebarSection: 'Task list', sidebarDateGrouping: 'Group by date', sidebarDateGroupingDesc: 'Group tasks by date; today stays expanded', chatSection: 'Chat', chatStreamingAnimation: 'Streaming fade-in', chatStreamingAnimationDesc: 'Fade in new content as AI responses stream in', sidebarNavExpand: 'Expand navigation', sidebarNavCollapse: 'Collapse navigation', sidebarCollapseAll: 'Collapse', sidebarExpandAll: 'Expand', sidebarTaskStyle: 'Style', sidebarResize: 'Drag to resize the sidebar; double-click to reset', settings: 'Settings', tearoffTitle: 'Detached',  mobileMore: 'More',
        archiveSession: 'Archive', archiveConfirmTitle: 'Archive this task?', archiveConfirmMessage: 'This task will leave the sidebar.', archiveConfirmDetail: 'The conversation and artifacts stay saved, and can be restored on the chat manager page.', archiveConfirmAction: 'Archive',
        archiveSuccess: 'Archived', archiveSuccessView: 'View',
        exportSessionArchive: 'Export session log', exportSessionDone: path => `Session log exported to ${path}`, exportSessionFailed: 'Failed to export the session log', unknownError: 'Unknown error',
        sessionBatchFailed: n => `${n} task operation${n === 1 ? '' : 's'} failed. Please retry.`,
   
        archivedDeleteTitle: 'Delete archived task?', archivedDeleteMessage: 'This permanently deletes the task and its contents. This cannot be undone.', archivedDeleteAction: 'Delete',
        knowledge: 'Knowledge', remoteKnowledge: 'Shared Knowledge',
        remoteKbHeroTitle: 'Shared knowledge',       
        remoteKbDesc: 'Create shared knowledge on this device, or join your team’s existing library.', remoteKbRefresh: 'Refresh', remoteKbConnectTitle: 'Join shared knowledge',  remoteKbDeviceName: 'Enter your name', remoteKbConnect: 'Connect', remoteKbConnected: 'Joined shared knowledge', remoteKbServers: 'Shared knowledge', remoteKbNoServers: 'No shared knowledge yet', remoteKbReady: 'Available', remoteKbNotReady: 'Search unavailable', remoteKbOffline: 'Offline', remoteKbManage: 'Manage', remoteKbReadOnly: 'Read only',  remoteKbShowTrash: 'Show trash', remoteKbDisconnect: 'Disconnect', remoteKbRemoveConfirm: 'Disconnecting removes this connection and all chat attachments on this device. Continue?', remoteKbCollections: 'Shared collections', remoteKbCollectionName: 'New collection name', remoteKbCreate: 'Create', remoteKbCollectionCreated: 'Collection created', remoteKbNoCollections: 'No collections yet', remoteKbDocuments: 'documents', remoteKbChunks: 'chunks', remoteKbRestore: 'Restore', remoteKbTrash: 'Move to trash', remoteKbTrashConfirm: 'Move this collection to trash? Its documents remain recoverable.', remoteKbFiles: 'Documents', remoteKbUpload: 'Upload files',  remoteKbNoDocuments: 'No documents in this collection', remoteKbStatusPending: 'Processing', remoteKbStatusReady: 'Available', remoteKbStatusFailed: 'Processing failed', remoteKbStatusUnknown: 'Unknown status', remoteKbDownload: 'Download original', remoteKbDownloaded: 'File downloaded', remoteKbTestSearch: 'Test search', remoteKbSearchPlaceholder: 'Enter a question or keywords', remoteKbSearch: 'Search', remoteKbDesktopOnly: 'Shared knowledge requires the PINVOU desktop app.',
        remoteKbAddServer: 'Join shared knowledge',  remoteKbNewCollection: 'New collection', remoteKbCancel: 'Cancel', remoteKbClose: 'Close', remoteKbCollapse: 'Hide', remoteKbDone: 'Done', remoteKbUploading: 'Processing…', remoteKbUploadTitle: 'Upload documents', remoteKbStartUpload: 'Upload', remoteKbRetryFailed: 'Retry failed', remoteKbUploadingFile: 'Uploading', remoteKbUploadDone: 'Done', remoteKbUploadPendingIndex: 'Processing', remoteKbUploadStillIndexing: 'Still processing', remoteKbUploadIndexFailed: 'Processing failed', remoteKbUploadFailed: 'Upload failed', remoteKbUploadSuccess: '{count} documents uploaded',  remoteKbUploadRefreshFailed: 'Could not refresh the list: {error}', remoteKbUploadPartial: 'Partial index', remoteKbUploadExistingPartial: 'Already exists, partial index', remoteKbFileName: 'Name', remoteKbStatus: 'Status', remoteKbSize: 'Size',
        remoteKbReplace: 'Update document', remoteKbReplaced: 'Document updated', remoteKbReplacedPartial: 'Document updated, but some content could not be read; the index is partial', remoteKbLoadMoreDocuments: 'Load more', remoteKbLoadingMoreDocuments: 'Loading…',
        remoteKbNearby: 'Nearby shared knowledge', remoteKbDiscovering: 'Securely checking nearby shared knowledge…', remoteKbNearbyEmpty: 'No available LAN knowledge servers found', remoteKbManualConnect: 'Connect manually', remoteKbVerify: 'Check identity', remoteKbVerifyIdentityDesc: 'Compare this code with “Service and maintenance” on the host. Request access only when the codes match exactly.', remoteKbIdentityCode: 'Service identity code', remoteKbConfirmIdentity: 'Codes match — request access', remoteKbBack: 'Back', remoteKbLan: 'LAN', remoteKbTailnet: 'Tailscale', remoteKbHostIdentity: 'Service identity', remoteKbHostIdentityDesc: 'When a new device connects for the first time, compare this code on both devices.', remoteKbPublishLocal: 'Publish local collection', remoteKbPublishDesc: 'Copy the selected collection and its source documents. Local and shared copies remain independent.', remoteKbPublishChoose: 'Choose a local collection', remoteKbPublishContinue: 'Prepare', remoteKbPublishEmpty: 'This local collection has no documents yet', remoteKbNoLocalCollections: 'No local collections are available to publish',
        remoteKbJoinSource: 'Share link or private address', remoteKbJoinSourcePlaceholder: 'Paste a share link or enter 192.168.1.20:3210', remoteKbJoinHint: 'Supports LAN addresses, Tailscale 100.x addresses, and *.ts.net:port. Private direct connections require identity verification first.',  remoteKbJoinRequested: 'Join request sent', remoteKbPendingTitle: 'Waiting for approval', remoteKbPendingDesc: 'PINVOU joins automatically after owner approval.', remoteKbCancelRequest: 'Cancel', remoteKbOwner: 'Owner', remoteKbGovern: 'Manage', remoteKbGovernTitle: 'Sharing and members', remoteKbPeopleTab: 'People and invites', remoteKbServiceTab: 'Service and maintenance',
        remoteKbShareTitle: 'Invite your team', remoteKbShareDesc: 'Share links are valid for 24 hours by default and can accept multiple requests.', remoteKbCreateShare: 'Create link', remoteKbAutoApproveRead: 'Auto-approve read-only requests while this link is active', remoteKbCopy: 'Copy link', remoteKbLinkCopied: 'Share link copied', remoteKbRecoveryCopied: 'Recovery code copied', remoteKbCopyFailed: 'Copy failed. Select the text and copy it manually.',  remoteKbRequestsTitle: 'Join requests', remoteKbNoRequests: 'No pending requests', remoteKbApproveRead: 'Read only', remoteKbApproveManage: 'Manage', remoteKbReject: 'Reject', remoteKbStopShare: 'Stop', remoteKbAutoReadShort: 'Auto read-only', remoteKbMembersTitle: 'Members', remoteKbThisDevice: 'This device', remoteKbRevoked: 'Revoked', remoteKbRestoreAccess: 'Restore', remoteKbRevokeAccess: 'Revoke', remoteKbMemberAccess: 'Member access', remoteKbRemoveMember: 'Remove member “{name}”', remoteKbRemoveMemberAction: 'Remove member', remoteKbRemoveMemberConfirm: 'Permanently remove “{name}”?',
        remoteKbPromoteOwner: 'Make owner', remoteKbDemoteOwner: 'Remove owner', remoteKbPromoteOwnerConfirm: 'Make “{name}” an owner? They can manage sharing and members.', remoteKbDemoteOwnerConfirm: 'Remove owner access from “{name}”?', remoteKbModelTitle: 'Semantic search model', remoteKbModelReady: 'Available', remoteKbModelMissing: 'Not downloaded', remoteKbModelDownloading: 'Downloading; this continues after PINVOU closes', remoteKbDownloadModel: 'Download', remoteKbModelDownloadingAction: 'Downloading', remoteKbPermanentDelete: 'Delete permanently', remoteKbPermanentDeleteConfirm: 'Permanently delete “{name}”? This cannot be undone.',
        remoteKbOtherNetwork: 'Other network address (optional)', remoteKbOtherNetworkPlaceholder: 'For example, 100.64.12.34:3210 or cube.ts.net:3210',
        remoteKbCreateHost: 'Create shared knowledge', remoteKbHostCreated: 'Shared knowledge created', remoteKbReconnectHost: 'Reconnect this host', remoteKbHostReconnected: 'Local owner access restored', remoteKbUpgradeHost: 'Upgrade service', remoteKbHostUpgraded: 'Shared knowledge service upgraded', remoteKbClientOutdatedTitle: 'Update PINVOU first', remoteKbClientOutdatedDesc: 'PINVOU {appVersion} is older than the host service {serviceVersion}. Service downgrade is blocked to protect your data.', remoteKbHostProgressCreateTitle: 'Creating shared knowledge', remoteKbHostProgressReconnectTitle: 'Restoring the local connection', remoteKbHostProgressUpgradeTitle: 'Upgrading shared knowledge', remoteKbHostProgressPrepare: 'Preparing installation files', remoteKbHostProgressInstall: 'Waiting for system approval and installing the service', remoteKbHostProgressConnect: 'Connecting to the local service', remoteKbHostProgressComplete: 'Complete', remoteKbHostProgressFailed: 'Operation did not finish', remoteKbHostProgressHint: 'Approve the system prompt if it appears. This usually takes less than a minute.', remoteKbHostProgressRetry: 'Retry', remoteKbNoLanEndpoint: 'No team-accessible LAN address was found. Connect this computer to the LAN and retry.', remoteKbHostSettings: 'Host settings', remoteKbHostSettingsDesc: 'Back up, restore, or manage this computer\'s host service.', remoteKbDangerZone: 'Stop or delete', remoteKbDangerZoneDesc: 'Stopping hosting keeps existing data. Deleting the service and data cannot be undone.', remoteKbBackup: 'Create backup', remoteKbRestoreBackup: 'Restore backup', remoteKbRecoveryTitle: 'Save recovery code', remoteKbRecoveryDesc: 'The backup is encrypted. Restoring on this computer needs no code; moving to another host requires this code. Store it separately from the backup.', remoteKbCopyRecovery: 'Copy recovery code', remoteKbRestoreTitle: 'Restore shared knowledge', remoteKbRestoreDesc: 'Leave the recovery code blank to restore on this host, or enter it to migrate to this host.', remoteKbRecoveryPlaceholder: 'Paste the recovery code for migration (leave blank on this host)', remoteKbSameHostMode: 'A same-host restore keeps the current service identity and members, and restores knowledge content only.', remoteKbMigrationMode: 'Migration imports knowledge content under a new service identity. Existing members must join again.', remoteKbRestoreAction: 'Restore', remoteKbRestoreConfirm: 'Restore knowledge content on this host? Current content will be replaced while the service identity and members stay unchanged.', remoteKbMigrateConfirm: 'Migrate this backup to the current host? Current content will be replaced and a new service identity and owner will be created.', remoteKbRestored: 'Shared knowledge restored', remoteKbMigrated: 'Shared knowledge migrated to this host', remoteKbRemoveHost: 'Stop hosting', remoteKbDeleteHost: 'Delete service and data', remoteKbRemoveHostConfirm: 'Stop the shared knowledge service on this computer? Existing data will be kept for a later reinstall.', remoteKbDeleteHostConfirm: 'Permanently delete the shared knowledge service and all data on this computer? This cannot be undone.', remoteKbHostRemoved: 'Shared knowledge hosting stopped; data was kept', remoteKbHostDeleted: 'Shared knowledge service and data deleted',
        outputs: 'Outputs',
        kbMount: 'Knowledge', kbMountTitle: 'Manage collections attached to this chat', kbMountPick: 'Pick a collection', kbMountNone: 'No collections yet — create or connect one in Knowledge', kbMountRemove: 'Remove all', kbMountRemoveOne: 'Remove this collection', kbMountEnable: 'Enable', kbMountDisable: 'Disable', kbMountEnabled: 'Enabled', kbMountDisabled: 'Disabled', kbMountCount: n => `${n} knowledge bases`,  kbMountNoModel: 'Install the embedding model first (Knowledge → Local Knowledge) to attach a local collection', kbMountNotReady: 'The embedding model is still loading or failed to load, so collections cannot be attached yet',
        modeYolo: 'YOLO', modePlan: 'Plan', modeSwitchTitle: 'Switch mode', modeYoloDesc: 'Act directly', modePlanDesc: 'Plan first, then execute',
        modeYoloConfirmTitle: 'Switch to YOLO mode?', modeYoloConfirmBody: 'In this mode the model reads and writes your project directory fully automatically and can run shell commands, without step-by-step approvals.', modeYoloConfirmHint: 'Remembered globally once confirmed — you will not be asked again.', modeYoloConfirmOk: 'Confirm', modeYoloConfirmCancel: 'Cancel',
 
        kbRescan: 'Rescan', kbScanning: 'Scanning',  kbScanNow: 'Scan this PC',
  
 
        kbSearchPlaceholder: 'Try: pdf from last week, videos over 10mb', 
 kbNoResults: 'No matching files', kbScanningHint: 'Indexing… scanned',
        kbEmptyHint: 'No index yet. Scan this PC to instantly search all files and find duplicates.',
 
  
        kbOpen: 'Open', kbOpenFolder: 'Open folder',
  
        kbSubFiles: 'Local Files', kbSubKb: 'Local Knowledge', kbSubRemote: 'Shared Knowledge', kbSubOutput: 'Outputs',
        kbOutSub: 'Everything you and PINVOU have made, all in one place.',
 kbOutSearchList: 'Search by name / source chat',
        kbOutCatAll: 'All', kbOutCatWeb: 'Web', kbOutCatDoc: 'Docs', kbOutCatImg: 'Poster', kbOutCatPpt: 'PPT',
 
        kbOutGroupToday: 'Today', kbOutGroupWeek: 'This week',  kbOutGroupCount: (n) => `${n} outputs`,
        kbOutMonthLabel: (y, m) => `${y}-${String(m).padStart(2, '0')}`, kbOutGroupUnknown: 'Unknown time',
    kbOutColActions: 'Actions',
        kbOutTodayPrefix: 'Today', kbOutWeekdays: ['Sun','Mon','Tue','Wed','Thu','Fri','Sat'],
  kbOutContinue: 'Continue', kbOutNewProject: 'New project', kbOutGallery: 'Gallery', kbOutList: 'List',  kbOutOpenFolder: 'Open folder',
        kbOutEmpty: 'No outputs yet', kbOutEmptyHint: 'Chat with PINVOU — things you make together will appear here.',
        kbOutSkippedNotice: (n) => `${n} session record${n === 1 ? '' : 's'} too large or unreadable — their outputs are not listed`,
        kbOutScanError: 'The deliverables index could not be read just now', kbOutRetry: 'Retry',
        kbOutContinuePrefill: (name) => `Continue refining "${name}"`, kbOutRequirementLabel: 'My request:', 
        kbCatAll: 'All', kbCatDoc: 'Docs', kbCatSheet: 'Sheets', kbCatPpt: 'Slides', kbCatPdf: 'PDF', kbCatImg: 'Images', kbCatZip: 'Archives',
 kbAddToKb: 'Add to knowledge', kbAdd: 'Add', kbAddFiles: 'Add files', kbAddFolder: 'Add folder', kbIndexing: 'Parsing',
        kbBrowseByType: 'Browse by type',      kbAllFiles: 'All files',  kbColName: 'Name',  kbColSize: 'Size', kbColTime: 'Modified',   kbCollUnit: 'knowledge bases', kbColColl: 'Knowledge base', kbStatus: 'Status',
        kbBannerTitle: 'AI Knowledge · Build your own knowledge base', kbNewColl: 'New collection', kbEditColl: 'Edit collection', kbSave: 'Save',
        kbStep1: 'Pick local files', kbStep2: 'AI parse & index', kbStep3: 'Cited in chat',
        kbMyColls: 'My collections', kbNoColls: 'No collections yet. Click "New collection" to start.', kbNoCollsShort: 'No collections yet — create one first.',
        kbDocs: 'docs', kbUncat: 'Uncategorized', kbCollFiles: 'Files in knowledge', kbBlocks: 'blocks', kbSkipped: 'skipped',
        kbStReady: 'Ready', kbStIndexing: 'Parsing', kbStPending: 'Pending',
        kbImportInterrupted: 'Unfinished import found', kbImportInterruptedHint: 'Progress from the previous run was saved. Continue from the unfinished file or chunk.', kbResumeImport: 'Continue import', kbCancelImport: 'Cancel task',
        kbImportProgress: 'File progress', kbCurrentFile: 'Current file:', kbChunkProgress: 'Chunk progress', kbFailedFiles: 'Failed files', kbRetryFile: 'Retry', kbImportErrors: 'failed', kbImportDoneWithErrors: 'Import finished with errors',
        kbResumeImportFailed: 'Failed to continue import', kbCancelImportFailed: 'Failed to cancel import', kbRetryImportFailed: 'Failed to retry file',
        kbLoadMoreFailedFiles: 'Load more failed files', kbLoadingFailedFiles: 'Loading…', kbLoadFailedFilesFailed: 'Failed to load failed files',
        kbDeleteColl: 'Delete collection', kbRemove: 'Remove', kbCollEmpty: 'No documents yet. Click "Add files".', kbNoCollFiles: 'No files in any knowledge base yet', kbAllColls: 'All', kbDelCollConfirm: 'Delete collection "{n}"?', kbDelCollWarn: 'Only removes the index for its {c} documents. Your original files on disk are NOT deleted.', kbDelete: 'Delete', kbRemoveDocConfirm: 'Remove "{n}" from the knowledge base?', kbRemoveDocWarn: 'Only deletes its index here. Your original file on disk is not affected.', kbRemoveFailed: 'Could not remove document', kbCollSaveFailed: 'Could not save collection', kbCollDeleteFailed: 'Could not delete collection',
          kbCollNamePh: 'Collection name', kbCollCatPh: 'Category (optional)', kbCancel: 'Cancel', kbCreate: 'Create',
        kbEmbedOn: 'Semantic search on', kbEmbedOff: 'Semantic search off · full-text only', kbEmbedUnsupported: 'Local embedding models are not supported on this platform',
        kbEmbedWebTitle: 'Local embedding models are set up in the desktop app', kbEmbedWebDesc: 'The web client cannot download or deploy local models. Install the model in the paired desktop app to use semantic retrieval here.',
        kbModelTitle: 'Embedding model not installed', kbModelDesc: 'Vectorizing and semantic search rely on a local embedding model. Download and deploy it to start building knowledge bases the AI can answer from.',
        kbModelLoadingTitle: 'Loading embedding model', kbModelLoadingDesc: 'Local semantic search is initializing. Knowledge bases will become available automatically when it finishes.', kbModelFailedTitle: 'Embedding model failed to load', kbModelFailedDesc: 'Retry loading first. If the local files are incomplete or damaged, download and repair the model.',
        kbModelPkgName: 'PINVOU Embedding Model', kbModelPkgSub: 'Multilingual vector model · int8 quantized · CPU-only, fully local',
        kbModelChipDownload: '~{n} MB download', kbModelChipInstalled: '~{n} MB when installed', kbModelChipOffline: 'Fully offline', kbModelChipLang: 'Chinese / multilingual',
        kbModelItem1: 'bge-m3 multilingual vector model (int8 ONNX)', kbModelItem2: 'Tokenizer & model config files', kbModelItem3: 'CPU inference, no network or GPU',
        kbModelDownloadBtn: 'Download & deploy', kbModelFoot: 'Install once, then offline · keep using other features while it downloads',
        kbModelRetryBtn: 'Retry loading', kbModelRepairBtn: 'Download & repair', kbModelLoading: 'Loading model…',
        kbModelNotLoadedTitle: 'Model installed · not loaded yet', kbModelNotLoadedDesc: 'The embedding model is on this device but has not been loaded into memory yet (nothing needed semantic search yet; an interrupted install also stops here). Load it now, or just import files — loading starts automatically.', kbModelLoadNowBtn: 'Load now',
        kbModelStageDownload: 'Downloading model files…', kbModelStageVerify: 'Verifying…', kbModelStagePrepare: 'Preparing model…', kbModelStageDone: 'Done', kbModelCancelBtn: 'Cancel download', kbModelCancelling: 'Cancelling…', kbModelCancelled: 'Download cancelled',
        sysStatus: 'System Status',  gpu: 'GPU', gpuUnavail: 'Unavailable', 
        vram: 'VRAM Usage', core: 'Core Usage', temp: 'Temp', power: 'Power', unifiedMem: 'Unified Memory',
        ram: 'System RAM',
        ctx: 'Context Length',  queue: 'Task Queue', ttft: 'TTFT', tps: 'TPS (Generation Speed)',          app: 'App Service',
        curVer: 'App Version',  uptime: 'Uptime', runningMemory: 'Active Memory', temporaryMemory: 'Temporary Memory', localProcessor: 'Local Compute', processorLoad: 'Processor Load', graphicsLoad: 'Graphics Load', sharedMemory: 'Shared Memory', deviceTemp: 'Device Temp', currentModel: 'Current Model', localRunning: 'Local', remoteService: 'Remote', available: 'Available', unavailable: 'Unavailable', historyReuse: 'Reuse Rate',  modelReadAmount: 'Model Reads', modelOutputAmount: 'Model Outputs', modelReadHint: 'More input means slower responses and higher usage', modelOutputHint: 'More output means longer replies and higher usage', resetCount: 'Reset Count', contextHint: 'Conversation range kept in memory', queueHint: 'Running / waiting', ttftHint: 'Wait before the first word', tpsHint: 'Reply output speed', reuseHint: 'Higher is faster and saves tokens', totalMemory: 'Total Memory',
        light: 'Light', dark: 'Dark', followSystem: 'Follow System',


  
















        modelPresetLocalVllm: 'Local model (default)',
        modelPresetDeepseek: 'DeepSeek',
        modelPresetKimi: 'Kimi',
        modelPresetOpenaiCompatible: 'OpenAI Compatible',
        modelPresetOpenaiResponses: 'OpenAI Responses Compatible',
        modelPresetOpenai: 'OpenAI',
        modelPresetAnthropic: 'Anthropic Claude',
        modelPresetGemini: 'Google Gemini',
        modelPresetXai: 'xAI Grok',
        modelPresetQwen: 'Tongyi Qianwen',
        modelPresetDoubao: 'Doubao',
        modelPresetMinimax: 'MiniMax',
        modelPresetGlm: 'Zhipu GLM',
        modelPresetMimo: 'Xiaomi MiMo',

        customBaseUrl: 'API Base URL',
        modelContextWindow: 'Context Window (tokens)',


        clearSearch: 'Clear search', clearInput: 'Clear input', sendMsg: 'Send', apiKeyGateTitle: 'API Key required', apiKeyGateDesc: 'The current model is a cloud model. Configure an API Key to start chatting.', apiKeyGateBtn: 'Configure',

        detectingLocalVllm: 'Detecting…',


        setActiveModel: 'Set Default',
        modelFormAddTitle: 'Add Model', modelFormEditTitle: 'Edit Model', modelDisplayName: 'Display Name',
        testConnection: 'Test Connection', testingConn: 'Testing…', modelSaveBtn: 'Save', manageModels: 'Manage models…',
 modelSwitchBusy: 'Busy generating, cannot switch', modelNonePick: 'Select model', 
        modelGroupPreset: 'Presets', modelGroupCustom: 'Custom',
        thinkingDepth: 'Thinking depth', thinkingDepthTiers: { off: 'Off', low: 'Low', medium: 'Medium', high: 'High', max: 'Max' },
        saveModelFailed: 'Failed to save thinking depth. Please try again',



        uiRemote: {
          title:'Mobile Remote Control', desc:'Enable Access starts the remote link; local folder access is a separate, individually revocable grant. Share the link only with people you trust.', browser:'Browser connection', stop:'Stop', close:'Close', qrAlt:'Remote control QR code', qrHint:'Scan with your phone or copy the link below', link:'Remote control link', linkHint:'The QR code and link are identical and remain valid after restart. Refreshing or stopping access revokes the old link immediately.', generating:'Generating remote control link…', notStarted:'Remote control is not enabled.', copy:'Copy Link', refresh:'Refresh QR Code', enable:'Enable Access', allowWorkspace:'Allow Local Folders', workspaceAllowed:'Local folder access is allowed for this link', revokeWorkspace:'Revoke Folder Access', registerHints:{ rotate_credentials:'Web access rejected this desktop\u2019s credentials. Rotate Web access on the desktop to mint a fresh link.', rotate_recover_config:'The saved Web access configuration is unusable. Rotate Web access on the desktop to recover.', update_desktop:'The relay expects a newer protocol. Update this desktop app \u2014 and a self-hosted relay, if you run one \u2014 to the latest version to restore Web access.' }, revocationHints:{ deferred_full_queue:'Local stop completed, but the previous credentials\u2019 remote revocation intent had nowhere to land (revocation queue full): that old link stays joinable on the other side until relay expiry or manual cleanup. Rotating again only queues the CURRENT credentials\u2019 revocation — it cannot record the already-dropped intent. Clean up the old authorization manually (or wait for relay expiry).' }, refreshTitle:'Refresh QR code?', refreshDesc:'The old QR code and link will become invalid immediately, and the current browser will disconnect. Scan the new QR code or copy the new link to reconnect. Any local folder access already granted carries over to the new link.', refreshing:'Refreshing…', updated:'Remote control status updated.',           status:{ idle:['Not enabled','Enable access to create a persistent remote control link.'], starting:['Starting','Creating the remote control connection.'], connecting_relay:['Connecting','Connecting to the relay…'], waiting_web_client:['Waiting for browser','Paste the link into a browser on your phone or computer.'], web_client_connected:['Browser connected','A browser is connected to this desktop.'], web_client_disconnected:['Browser disconnected','The link remains valid and can reconnect at any time.'], revoked:['Link revoked','Enable remote control again.'], stopped:['Stopped','Open this panel to enable access again.'], error:['Connection error','Remote control is temporarily unavailable. Try again.'] },
        },
        uiMonitor: { bridgeNotReady:'Bridge not ready', readFailed:'Read failed', reading:'Loading', unverified:'Unverified', authFailed:'Authentication failed', bridgeError:'Monitor bridge is not ready. Open this page in the Tauri app window.', activity:'Activity' },

        uiSettings: { common:'Common', system:'System', general:'General', model:'Models', search:'Search', memory:'Memory', community:'User Community', permissions:'Permissions & Environment', update:'Updates', help:'Help & Feedback', appearance:'Appearance', language:'Interface Language', languageDesc:'Change the app display language', theme:'Theme', themeDesc:'Follow the system, or choose light / dark', notifications:'Notifications', taskNotice:'Task Completion Alerts', taskNoticeDesc:'Show a system notification when a task finishes', inputNotice:'Input Needed Alerts', inputNoticeDesc:'Show a system notification when the task is waiting for your reply; muted while task completion alerts are off', sessionsSection:'Sessions', importSessionsArchive:'Import session backups', importSessionsDesc:'Pick a session archive (.tar.xz) or a session record (.json) to restore them into the session list; sessions with the same id are skipped', importingSessions:'Importing…', importSessionsDone:(imported, skipped, failed, artifactsFailed) => `Imported ${imported} session${imported === 1 ? '' : 's'}, skipped ${skipped} (already existed), ${failed} failed${artifactsFailed ? `, ${artifactsFailed} imported with missing artifacts (delete the session and import again to retry)` : ''}`, importSessionsFailed:'Failed to import sessions', voiceShortcuts:'Voice Shortcuts', voiceShortcutEnable:'Enable Alt voice shortcut', voiceShortcutEnableDesc:'Alt starts voice input. When the input box already has text, Alt edits the current text. Off by default.', voiceShortcutHelp:'View Alt voice shortcut guide', voiceShortcutUnsupportedDesc:'The global Alt shortcut is only supported on Windows. On this platform, Alt voice input works while the app window is focused.', voicePostprocess:'Smart organize', voicePostprocessDesc:'Sends the recognized text — together with any existing input-box draft — to your configured model service to fix errors and organize it into structured input. When off, only on-device rule-based fixes are applied.', voiceShortcutWebDesc:'In the browser, Alt voice input works inside the app window. The global shortcut is unavailable, and only plain transcription is provided — no smart organize or voice editing.', globalShortcuts:'Global Shortcut', globalShortcutEnable:'Enable global shortcut', globalShortcutEnableDesc:'Press the shortcut anytime to bring the window to the front, even while Pinvou runs in the background. Off by default.', globalShortcutAccelerator:'Key combination', globalShortcutPlaceholder:'e.g. Ctrl/Cmd+Alt+P', globalShortcutInvalid:'Invalid shortcut format; use at least one modifier plus a key.', globalShortcutConflict:'The shortcut could not be applied; the combination may already be in use by another app.', globalShortcutUnsupportedDesc:'Global shortcuts are not supported in this desktop environment (for example, a Wayland session).', globalShortcutSaveFailed:'Failed to save the shortcut settings; try again.', desktopAssistant:'Desktop Assistant', pet:'Desktop Companion', petDesc:'Show a persistent companion on the desktop', version:'Version', currentVersion:'Current Version', releaseNotes:'Release Notes', noReleaseNotes:'No release notes', downloading:p=>`Downloading update ${p}%`, installingUpdate:'Installing update…', installerStarted:'Installer Started', cancelDownload:'Cancel Download', providers:'ACP' },
        uiSettingsDetail: { modelSection:'Models', settingsLoadFailed:'Failed to load settings', addModel:'Add model', envManaged:'Model settings managed by environment variables remain visible here, but must be changed in the environment.', localModel:'Local model', defaultTag:'Default', edit:'Edit', delete:'Delete', noModels:'No models', localDefaultName:'Local Qwen3.6', searchList:'Search sources', setDefault:'Set as default', addSearch:'Add search source', searchDescriptions:{ bing:'Built-in search', metaso:'Chinese search service', bocha:'Search service', baidu:'Qianfan AI Search', tavily:'International search service' }, searchSourceHint:'Built-in search works without a key; if the selected service fails, searches fall back to it automatically. Adding a Chinese search service improves long Chinese-language queries.', memoryTypes:{ preference:'Long-term preference', work_context:'Work context', current_focus:'Current focus', recent_activity:'Recent activity' }, memoryDetail:'Memory details', content:'Content', editTitle:label=>`Edit ${label}`, userCallName:'Your name', assistantNickname:'Assistant nickname', callNameDesc:'How the assistant addresses you', assistantNameDesc:'How you address the assistant', unnamedMemory:'Untitled memory', view:'View', enableMemory:'Enable memory', enableMemoryDesc:'PINVOU remembers names, preferences, work context, and recent activity', profile:'Profile', notSet:'Not set', longMemory:'Long-term memory', shortMemory:'Short-term memory', noLongMemory:'No long-term memories', noShortMemory:'No short-term memories', system:'System', advancedPermission:'Advanced execution permission', advancedPermissionDesc:'Allow the assistant to run advanced commands such as environment configuration', missing:'Missing', installMissing:'Install missing dependencies', feedbackTitle:'Submit an issue or suggestion', feedbackDesc:'Attach images or videos; a privacy notice is shown before submission', submitFeedback:'Submit feedback', editSearch:'Edit search source', apiKeyPlaceholder:'Enter API Key', hide:'Hide', show:'Show', cancel:'Cancel', save:'Save', restartSearchTitle:'Restart to apply search settings?', restartLanguageTitle:'Restart to apply language settings?', restartSearchDesc:'Restart the app before the assistant can use the updated search source or credentials.', restartLanguageDesc:'The interface language changed. Restart to also update the assistant response language.', later:'Later', restartNow:'Restart now', deleteModelTitle:'Delete model?', deleteModelDesc:'This removes the model configuration and its saved credentials.', deleteModel:'Delete model', deleteSearchTitle:'Delete search source?', deleteSearchDesc:name=>`This removes ${name} and its saved credentials.`, deleteSearch:'Delete search source', addSearchDesc:'Choose a search source, then enter the required credentials', closeSettings:'Close settings', chooseModelDesc:'Choose a model, then enter the required credentials', collapse:'Collapse', change:'Change', customModel:'Custom model', localModelName:name=>name ? `Local ${name}` : 'Local model', apiKeyReadFailed:'Failed to read API Key', localModelId:'Local model ID', modelId:'Model ID', modelIdPlaceholder:'Enter model ID', customModelTitle:provider=>`Custom ${provider} model`, customModelDesc:'Enter a model ID manually', customLocalDesc:'Enter the model ID exposed by the local service', customCompatibleDesc:'Enter the model ID and service URL manually', modelDescriptions:{            } },

        uiPetSettings: { choose:'Choose a companion', placeholder:'Coming soon', preparing:'Preparing animation', animationFailed:'Animation failed to load', coverFailed:'Cover failed to load', retry:'Retry', pets:{ lingling:{name:'Lingling',description:'Star-patterned tail, always lively'}, langlang:{name:'Langlang',description:'Black outfit and glasses, calmly by your side'}, 'ace-taffy':{name:'Ace Taffy',description:'Pink hair and crown, cheering you on'} } },
        uiScheduled: { title:'Scheduled Tasks', newTask:'New Task', templates:'Recommended Templates', myTasks:'My Tasks', loading:'Loading scheduled tasks…', empty:'No matching scheduled tasks', view:n=>`View scheduled task: ${n}`, useTemplate:n=>`Use ${n} template`, running:'Task is running', unread:'Unviewed run conversation', navUnreadAria:'Scheduled tasks have unviewed run conversations', closeError:'Dismiss error', deleteTitle:'Delete scheduled task?', deleteDescription:n=>`“${n}” will stop running and be removed from the task list. Previous run history will be kept.`, cancel:'Cancel', delete:'Delete', save:'Save', filterAll:'All', filterActive:'Enabled', filterPaused:'Paused', active:'Active', paused:'Paused', enabled:'Enabled', unknown:'Unknown', notScheduled:'Not scheduled', noSchedule:'No schedule', waitingDispatch:'Waiting to run', soon:'Starting soon', nextRun:(time,remaining)=>`Next: ${time} (${remaining})`, date:(month,day)=>`${month}/${day} `, daysAfter:(days,hours)=>`in ${days}d${hours ? ` ${hours}h` : ''}`, hoursAfter:(hours,minutes)=>`in ${hours}h${minutes ? ` ${minutes}m` : ''}`, minutesAfter:(minutes,seconds)=>`in ${minutes}m ${seconds}s`, secondsAfter:seconds=>`in ${seconds}s`, runStatus:{ queued:'Queued', running:'Running', completed:'Completed', failed:'Failed', canceled:'Canceled' }, weekdays:[['Monday','Mon'],['Tuesday','Tue'],['Wednesday','Wed'],['Thursday','Thu'],['Friday','Fri'],['Saturday','Sat'],['Sunday','Sun']], hourCount:n=>`${n} hour${n === 1 ? '' : 's'}`, choose:'Choose', currentModel:'Current model', reselectModel:n=>`Choose another model · ${n}`, repeatOptions:{ workdays:'Weekdays', daily:'Daily', weekly:'Weekly', hourly:'Hourly', cron:'Custom', once:'Once' }, repeat:'Repeat', interval:'Interval', dateLabel:'Days', startTime:'Start time', time:'Time', chooseRepeat:'Choose repeat frequency', chooseInterval:'Choose hourly interval', chooseDate:'Choose run days', chooseStartTime:'Choose start time', chooseRunTime:'Choose run time', setStart:'Set start', cronExpr:'CRON expression', cronExprAria:'Edit CRON expression', cronExprHint:'Standard 5-field cron: minute hour day month weekday, e.g. 30 9 1 * * (monthly on the 1st at 09:30); the minute must be a fixed value', cronExprInvalid:'Invalid expression: 5 fields, fixed minute 0-59, in-range values in the other fields, and a day the listed months actually have', createFromTemplate:'Create from template', closeCreate:'Close new task', taskName:'Task name', taskNamePlaceholder:'For example: Daily data backup', taskPrompt:'Instructions', taskPromptPlaceholder:'Describe what should be done on each run…', saveTask:'Save task', editTask:'Edit task', closeDetail:'Close task details', taskNameAria:'Scheduled task name', taskPromptAria:'Scheduled task instructions', aiModel:'AI model', chooseModel:'Choose scheduled task model', runningStatus:'Status', nextExecution:'Next run', enableTask:'Enable task', runNow:'Run now', openFolder:'Open folder', runHistory:'Run history', records:n=>`${n} record${n === 1 ? '' : 's'}`, noRecords:'No records', openRun:'Open run conversation', noOpenRun:'This run has no conversation to open', openRunLabel:s=>`Open run: ${s}`, viewRunResult:'Open the conversation to view results', noRunSession:'No conversation available', noRunHistory:'No run history yet', saveState:{ saving:'Saving…', saved:'Saved', invalid:'Name and instructions are required', error:'Save failed' }, pause:n=>`Pause ${n}`, resume:n=>`Resume ${n}`, templateMap:{ 'daily-brief':{name:'Daily Briefing',schedule:'Daily at 8:00',description:'Summarize important news, industry updates, and connected workplace announcements',prompt:'Summarize important news and industry updates from the past 24 hours with sources and links; when Lark or WeCom is connected, include company announcements. Do not scan user directories; save results to the task workspace.'}, 'follow-up-monitor':{name:'Follow-up Monitor',schedule:'Weekdays at 9:00',description:'Review overdue and upcoming items, highlighting risks and next steps',prompt:'Summarize overdue, due-today, and upcoming (next 3 workdays) items from connected Lark or WeCom, with risks and next steps by priority. Query and organize only — do not send, approve, or modify; do not scan user directories.'}, 'weekly-review':{name:'Weekly Review',schedule:'Friday at 16:00',description:'Create a structured weekly report from this week’s workplace activity',prompt:'Create a weekly report from this week’s calendar, to-dos, and workplace messages in connected Lark or WeCom, covering progress, carry-over items, risks, and next week’s plan. Do not scan user directories or send automatically.'}, 'memory-organize':{name:'Memory Organizer',schedule:'Weekdays at 9:30',description:'Keep long-term memory tidy on a schedule: merge duplicates, prune stale items, fix wording',prompt:'Periodically organize my long-term memory: merge duplicate entries, remove outdated or invalid items, and fix vague wording so memory stays concise and accurate. This task runs automatically without opening a conversation; it only organizes memory and does not send messages or make other changes.'} }, noDeliveryTarget:'Delivery target record unavailable', targetSession:'Delivery target session', deliveredTo:id=>`Delivered to session ${id}` },
        uiChat: { installedReady:'Installed · enabled on your first question', welcomeOptInFailed:'Failed to enable the tool; this question runs without it. Retry from the composer tools list', sceneModes:{ personalWorkbench:'Personal workbench', documentWriting:'Document writing', poster:'Poster', dataVisualization:'Data visualization', pptDesign:'PPT design', clear:label=>`Clear ${label}` }, askMe:'Try asking', naturalQuestion:'Ask in natural language.', backRuns:'Back to scheduled task run history', scheduledRun:'Scheduled task run', runRecords:'Run history', asrUnavailable:'Speech recognition is not installed. Install it in the desktop app and try again.', gotIt:'Got it', asrDownloadTitle:'Download speech recognition model', asrEnableTitle:'Enable local speech recognition', asrRuntimeMissing:'The local speech runtime is missing. Repair or reinstall the app; models can only be downloaded when the runtime is present.', asrReadyNotice:'Voice model is ready. Click the mic to start recording.', asrFirstUse:(size,ffmpeg)=>`First use requires a speech recognition download (${size}${ffmpeg ? ' + ffmpeg' : ''}). The model and recognition run on this device and audio never leaves it; with smart organize enabled, the recognized text (plus any existing input-box draft) is sent to your configured model service for correction and organizing.`, sizeModelOnly:'about 254 MB', sizeFull:'about 174–254 MB', asrStages:{ ffmpeg:'Installing ffmpeg (a system authorization dialog may appear)…', verify:'Verifying model integrity…', cancelling:'Canceling download…', done:'Done', cancelled:'Canceled', failed:'Download failed. Try again.', preparing:'Preparing…' }, downloadingModel:p=>`Downloading model ${p}`, cancelling:'Canceling…', cancelDownload:'Cancel download', cancel:'Cancel', repairInstall:'Repair installation', downloadModel:'Download model', install:'Install', recordedRecent:'Recent activity recorded', viewMemory:'View it in Memory', memoryUpdated:'Memory updated', processed:'Processed', candidate:'Memory suggestion', remember:'Remember', ignoreOnce:'Ignore this time', neverAsk:'Do not ask again', memoryMeta:{ current_focus:{label:'Current focus',prompt:'I can remember this current focus',hint:'I’ll use it to understand the work you are currently advancing.',notice:'Future chats can refer to this recent item.'}, recent_activity:{label:'Recent activity',prompt:'I can remember this recent activity',hint:'I’ll use it to understand what you just completed.',notice:'Future chats can refer to this completed work.'}, work_context:{label:'Work context',prompt:'I can remember this work context',hint:'I’ll use it to understand your longer-term work context.',notice:'Future chats can refer to this long-term context.'}, profile:{label:'Name',prompt:'I can remember this name',hint:'I’ll use this name when talking with you.',notice:'Future chats will use this name.'}, preference:{label:'Preference',prompt:'I can remember this preference',hint:'I’ll adjust future responses using this preference.',notice:'Future chats can refer to this preference.'} } },
        uiChatExtra: { transferRevision:type=>`Pinvou · ${type} · Revision handoff`, draftingScheduled:'⏰ Preparing scheduled task draft…' },
        uiToolStore: { title:'Plugin Center', search:'Search connectors, skills, and plugins', installedOnly:'Installed only', results:'Search Results', back:'Back to Plugin Center', modePlain:'Plain', modeCode:'Code', modeVisibilityHint:'Configure plugin visibility per session mode', manageVisibility:'Manage Visibility', doneManagingVisibility:'Done', guide:{ title:'Plugin Guide', close:'Close', dragTitle:'Drag to install', dragDesc:'Drag a standard skill, a single .md, an MCP server, or a Pinvou plugin .zip directly into this window to import it, or click "Upload" in the top-right to choose a file.', typesTitle:'Supported forms', types:['Standard skill (SKILL.md folder)','Single .md skill file','MCP server','Pinvou plugin package (recommended)'], formatsNote:'Standard skills, .md, MCP, and Pinvou plugin packages are all importable; the Pinvou plugin package is just the recommended standard form, and the rest are auto-normalized.', dragHintShort:'Drag in a package to add a custom plugin', introTitle:'What is a Pinvou plugin package', introDesc:'One package = one card = one switch. Pack skills, MCP servers (or their combinations) into a zip; on import the type is auto-detected from content, validated, and registered, then toggled and uninstalled uniformly in the store and at runtime.', specTitle:'Plugin package spec', specDesc:'See the "Plugin Package Spec" for the full rules: zip layout, plugin.json (schema v1), mcp manifest.json, SKILL.md, icons, and naming safety.', downloadSpec:'Download spec (Markdown)', downloadHint:'Download and share with third-party package authors; the desktop app opens a save dialog.' } },
        artifactPreview: { download:'↓ Download', openExternal:'↗ Open externally', loading:'Loading…', fileMissing:'File does not exist or has been deleted', readFailed:e=>`Read failed: ${e}`, imageReadFailed:e=>`Image read failed: ${e}`, previewUnsupported:'Preview is not supported for this type', visualWarningTruncatedPages:'Long document: only the first 30 pages are rendered', visualWarningConvertFailed:'This file cannot be previewed visually (conversion failed or a renderer component is missing)', downloadArtifact:'↓ Download artifact', openExternalArtifact:'↗ Open externally' },
        uiToolDetails: { tools:{
          ima:{ title:'Tencent ima', subtitle:'Manage ima notes and knowledge bases through OpenAPI', latency:'Cloud', desc:'Connect the Tencent ima OpenAPI Skill to search, read, create, and append notes, or search and browse knowledge bases and import web pages or content. Credentials stay on this device.', configTitle:'Connect Tencent ima', configDescription:'Credentials stay on this device and are used only to enable the IMA OpenAPI Skill.', configDocLabel:'Get Client ID / API Key', welcomeQueries:['Search my ima knowledge bases','List my ima notes','Create an ima note from this content','Find the product plan in my ima knowledge base'] },
          tmeet:{ title:'Tencent Meeting', subtitle:'Manage meetings, recordings, minutes, and attendance reports as yourself', type:'CLI + Official Skill', latency:'Cloud', desc:'Connect the official Tencent Meeting CLI and skill to create, query, update, and cancel meetings, and access attendance reports, recordings, transcripts, and AI minutes. Connecting opens the authorization page for QR-code sign-in.', welcomeQueries:['Create a Tencent Meeting for me','Show my Tencent Meeting recordings','Show the latest AI meeting minutes','List the attendees of this Tencent Meeting'] },
        } },
        uiPet: { waiting:'Input needed', failed:'Needs attention', review:'Ready to review', running:'Working', sendFailed:'Send failed', noMain:'Cannot connect to the main window', scheduledDone:'Scheduled task complete', done:'Completed', reply:'Reply', collapseReply:'Collapse reply', expandReply:'Expand reply', collapse:'Collapse', expand:'Expand', replyPlaceholder:'Type a reply…', sendReply:'Send reply', back:'Back to PINVOU', ready:n=>`${n} is ready`, backHint:'Click to return to PINVOU', drag:n=>`Click to return to PINVOU; drag ${n} to move`, openScheduled:n=>`Open the latest run of scheduled task ${n}`, closeScheduled:'Dismiss scheduled task completion', openChat:n=>`Open ${n} chat`, closeNotice:n=>`Dismiss ${n} notification`, replyTo:n=>`Reply to ${n}`, expandActivities:n=>`Expand ${n} activities`, collapseActivities:'Collapse activity cards', expandActivity:'Expand activities', collapseActivity:'Collapse activities', loadFailed:'Companion failed to load', retry:'Click to retry', hide:'Hide Companion', resize:'Resize companion', resizeTitle:'Drag to resize the companion' },
        uiWebConnection: { idle:['Preparing remote control','Initializing browser connection…'], connecting:['Connecting to desktop','Interrupted connections retry automatically; unconfirmed actions are not repeated.'], desktop_offline:['Desktop is offline','Keep this page open; it will reconnect when the desktop returns.'], credentials_missing:['Incomplete link','Enable remote control on the desktop and paste the complete link.'], denied:['Access denied','The link is invalid or was refreshed. Copy a new link from the desktop.'], revoked:['Access stopped','The desktop stopped this remote control link.'], replaced:['Taken over by another browser','Only one active browser is allowed. Refresh this page to take over again.'], incompatible_desktop:['Desktop version incompatible','Update the desktop app, then reopen this link.'], error:['Connection error','Remote control will keep trying to reconnect.'] },
        uiConversation: conversationEn,
        uiComputerUse: {
          settingsSection:'Computer use',
          settingsToggle:'Computer use (allow the agent to see and control your screen)',
          settingsHint:'When enabled, the agent can take screenshots and control your mouse and keyboard, which carries a risk of unintended actions. The agent asks for your consent again before the first control of each session, and consequential actions need per-action confirmation.',
          platformUnsupportedHint:'Computer use is not available on this platform: there is no computer-use backend for this operating system.',
          settingsStoppedHint:'Computer use is stopped. Turn it off and back on to resume agent control.',
          settingsVirtualToggle:'Prefer isolated virtual display',
          settingsVirtualHint:'When possible, the agent works in an isolated virtual display that never shows on your screen, instead of driving your real desktop.',
          virtualStateReady:'Isolated display available — the agent works in an isolated display; your mouse and keyboard stay yours.',
          virtualStateActive:'A session is active in an isolated virtual display.',
          virtualStateUnavailableLead:'No isolated display available on this system:',
          virtualStateDisabled:'Off — the agent uses your real screen.',
          virtualStatePhysicalLive:'A session is currently using your real screen.',
          virtualStatePhysicalNextVirtual:'New sessions will use the isolated display.',
          virtualNoteWindows:'On Windows the virtual display is a headless session: some apps may render with reduced fidelity inside it (fonts, GPU effects). Apps launched through a system broker can open a real window on your screen and keep running, the headless desktop shares your clipboard with your real one, and its apps are stopped only when the session is fully closed. Keyboard input inside it is message-level: shell-managed shortcuts like Alt+Tab and typed dialog keys like Enter/Tab do not fire.',
          virtualNoteMacos:'Running an isolated virtual display on macOS is experimental: apps the agent opens start in your session and are moved into the display best-effort (the front window only) — without the Accessibility permission their windows can stay visible on your desktop, an app whose window cannot be found is left on your desktop undrivable, and they keep running after the session ends. In the rare case the display joins a mirror set, its captures can include your desktop and agent content can be visible on your screen until it is undone. Placing the display beside your others may move your main display to the top-left corner for the rest of the login session (it stays put when another display already sits there), and the applied placement is always verified overlap-free. It shares this account\'s clipboard with your real one (the pasteboard is per login session, not per display): what the agent copies or cuts inside an opened app reaches your real clipboard, and what you hold on yours reaches the session\'s apps. The display is created and placed as soon as the agent first acts in the session — screenshots need no confirmation dialog, and input actions create it before the consent dialog is answered — so the placement can apply even if you deny the session\'s grant, and it lasts for the rest of the login session. Screen Recording is shared with the normal capture path (recent macOS asks to re-confirm it periodically). Pressing Stop does not close the apps opened in the display, and if this app exits while a click or drag is mid-gesture, that press may stay held in the target app. macOS may show a Screen Mirroring prompt for the new display: the session waits briefly for you to choose "Extend" for it under Control Center → Screen Mirroring (or System Settings → Displays if the choice was remembered); if the prompt is missed, a new session raises it again. Concurrent sessions share a pool of at most four virtual display identities — quitting this app releases all of them — and a refused start recovers by starting a new session.',
          virtualNoteLinux:'Virtual displays run on a local Xvfb server. A rare app that speaks raw Wayland directly (outside the common toolkits) could still show its window on your screen. Pressing Stop ends its opened apps immediately as a group — unsaved work in them is lost.',
          virtualNoteUnknownPlatform:'This platform\'s isolation limits could not be verified, so the note for its virtual-display stack is unavailable — the isolated display may have limits that are not listed here.',
          permTitle:'macOS system permissions',
          permScreenRecording:'Screen Recording (screenshots)',
          permAccessibility:'Accessibility (mouse & keyboard control)',
          permGranted:'granted',
          permNotGranted:'not granted',
          permRequest:'Open system permission dialogs',
          permRestartHint:'The system applies a grant only to a newly launched process: after granting, fully quit and reopen the app.',
          bannerTitle:'Agent is controlling your computer',
          bannerTitleVirtual:'Agent is working in an isolated virtual display',
          bannerNote:'The agent can see your screen and move the mouse and keyboard. You can stop it at any time.',
          bannerNoteVirtual:'The agent can see and operate an isolated virtual display; your own mouse and keyboard stay unaffected.',
          bannerStop:'Stop control',
          grantTitle:'The agent requests control of your computer',
          grantTitleVirtual:'The agent requests an isolated virtual display',
          grantDesc:'If you allow it, the agent can see your screen and operate the mouse and keyboard for this session. Only allow this if you trust the current task; consequential actions ask for confirmation one by one — screening is best-effort, and an action whose target the app cannot read still runs without one.',
          grantDescVirtual:'If you allow it, the agent works inside an isolated virtual display that never shows on your screen; your own desktop, mouse and keyboard stay untouched for this session. Inside that display there are no per-action confirmations (its apps cannot be screened), and apps the agent launches there run with your account\'s normal file, network, audio and camera access. Only allow this if you trust the current task.',
          grantMacCaveat:'On this Mac, apps the agent opens start in your session first and are moved into the display best-effort (the front window only); without the Accessibility permission their windows can stay visible on your desktop, an app whose window cannot be found is left on your desktop undrivable, and apps opened there keep running after the session ends. In the rare case the display joins a mirror set, its captures can include your desktop and agent content can be visible on your screen until it is undone. Placing the display beside your others may move your main display to the top-left corner for the rest of the login session (it stays put when another display already sits there), and the applied placement is always verified overlap-free. The display also shares this account\'s clipboard with your real one (the pasteboard is per login session, not per display): what the agent copies or cuts inside an opened app reaches your real clipboard, and what you hold on yours reaches the session\'s apps. Creating and placing the display happens as soon as the agent first acts in the session — a screenshot needs no dialog, and an input action creates it before this dialog is answered — so the placement can apply even if you deny this request, and it lasts for the rest of the login session. Pressing Stop does not close the apps opened in the display, and if this app exits while a click or drag is mid-gesture, that press may stay held in the target app. macOS may show a Screen Mirroring prompt for the new display: the session waits briefly for you to choose "Extend" for it under Control Center → Screen Mirroring (or System Settings → Displays if the choice was remembered); if the prompt is missed, a new session raises it again. Concurrent sessions share a pool of at most four virtual display identities — quitting this app releases all of them — and a refused start recovers by starting a new session.',
          grantLinuxCaveat:'On Linux, a rare app that speaks raw Wayland directly (outside the common toolkits) could still show its window on your screen. Pressing Stop ends its opened apps immediately as a group, without a grace period — unsaved work in them is lost.',
          grantWindowsCaveat:'On Windows, apps that launch through a system broker (for example a store-app stub) can open their real window on your screen and keep running after the session ends. The headless desktop also shares your clipboard with your real one, and pressing Stop does not close its apps — they end only when the session is fully closed. Keyboard input there is message-level too: shell-managed shortcuts (like Alt+Tab) and dialog keys (like Enter/Tab) do not fire.',
          grantUnknownPlatformCaveat:'This platform\'s isolation limits could not be verified — an app the agent opens there may appear on your screen.',
          grantAllow:'Allow control for this session',
          grantDeny:'Deny',
          confirmTitle:'Confirm this action',
          confirmActionLabel:'Action',
          unreadableTarget:'(no readable target)',
          confirmElementLabel:'Target element',
          confirmTargetVirtual:'Target: isolated virtual display',
          confirmTargetPhysical:'Target: your screen',
          confirmOnce:'Allow this once',
          confirmDeny:'Deny',
          fullTextWarning:'The agent will type exactly this text.',
          textTooLongToPreview:'The text is too long to preview in full.',
          buttonName:{ left:'Left', right:'Right', middle:'Middle' },
          confirmClick1:'click', confirmClick2:'double-click', confirmClick3:'triple-click',
          confirmClick:(button, verb)=>`${button} ${verb}`,
          confirmClickAt:(button, verb, point)=>`${button} ${verb} at ${point}`,
          confirmTypeCount:count=>count===1?`Type ${count} character`:`Type ${count} characters`,
          confirmKeyChord:chord=>`Press ${chord}`,
          confirmHoldKey:(chord, ms)=>`Hold ${chord} for ${ms} ms`,
          confirmKeyChordMasked:(chord, count)=>chord?(count===1?`Press ${chord} + ${count} masked character`:`Press ${chord} + ${count} masked characters`):(count===1?`Press ${count} masked character`:`Press ${count} masked characters`),
          confirmHoldKeyMasked:(chord, count, ms)=>chord?(count===1?`Hold ${chord} + ${count} masked character for ${ms} ms`:`Hold ${chord} + ${count} masked characters for ${ms} ms`):(count===1?`Hold ${count} masked character for ${ms} ms`:`Hold ${count} masked characters for ${ms} ms`),
          confirmDrag:(from, to)=>`Drag from ${from} to ${to}`,
          confirmMouseDown:button=>`Press and hold the ${button} mouse button`,
          confirmMouseUp:button=>`Release the ${button} mouse button`,
          screenshotCaption:'Screenshot',
          screenshotLoading:'Loading screenshot…',
          actionFailed:e=>`Action failed: ${e}`,
        },
        uiMultiAgent: {
          toggleLabel:'Swarm Mode',
          toggleHint:'Let this conversation delegate to subagents (swarm collaboration); while on, the subagent cap in advanced settings is ignored; turning it off recycles the engine and cancels any subagents still running',
          spawnedAgentsRow:count=>`Pinvou spawned ${count} agent${count === 1 ? '' : 's'}`,
          spawnedAgentsRowHint:'Click to view the subagent list',
          runningAgentsTitle:'Running agents',
          runningAgentsCount:count=>`${count} running`,
          runningAgentsCollapse:'Collapse running agents', runningAgentsExpand:'Expand running agents',
          drawerTitle:role=>`Subagent · ${role}`, close:'Close', loadingTranscript:'Loading conversation…',
          emptyTranscript:'No saved conversation yet. The subagent may have just started.',
          panelResize:'Resize panel', panelResizeHint:'Drag to resize; double-click to reset',
          agentCard:{ working:'Working', completed:'Completed', failed:'Failed', spawnFailed:'Dispatch failed', interrupted:'Interrupted', cancelled:'Cancelled' },
          agentsListTitle:'Subagents', agentsEmpty:'No subagents have been dispatched in this conversation yet.', backToAgents:'Back to subagent list',
          agentsListSummary:(roots,total)=>roots === total ? `${total} total` : `${roots} direct · ${total} total`,
          childAgentCount:count=>`${count} child${count === 1 ? '' : 'ren'}`, expandChildren:name=>`Expand children of ${name}`, collapseChildren:name=>`Collapse children of ${name}`,
          coordinationRow:action=>`Coordination · ${action}`,
          roleCards:{ scout:'Research expert', manager:'Planning expert', builder:'Execution expert', reviewer:'Review expert', general:'General-purpose agent' },
          blockedTag:'Blocked', pendingTag:'Queued',
          agentPending:'This subagent is queued or starting; no conversation has been recorded yet.',
          agentNoTranscript:error=>error ? `The subagent ended before creating a conversation record: ${error}` : 'The subagent ended without creating a conversation record.',
          showEarlierTranscript:count=>`Show ${count} earlier execution item${count === 1 ? '' : 's'}`,
          listReadFailed:'⚠️ Failed to read the subagent list; retrying automatically…',
          webActionHint:'Swarm conversations are read-only on the web; perform this action on desktop.',
          transcriptReadFailed:'⚠️ Failed to read the conversation; retrying automatically…',
        },
        uiAuxChat: {
          openLabel:'Auxiliary chat',
          panelTitle:'Auxiliary chat',
          landingHint:'This conversation is independent of the main task: questions and answers here do not affect the main task’s execution or context.',
          emptyState:'Nothing here yet. Ask the auxiliary session a question to start a separate discussion.',
          inputPlaceholder:'Type a question. Enter to send, Shift+Enter for a new line',
          send:'Send',
          busyHint:'The auxiliary session is replying; please wait…',
          bindingHint:'Preparing the auxiliary session…',
          sendingHint:'Sending…',
          newTopic:'New topic',
          newTopicConfirm:'Click again to confirm: discard this auxiliary conversation and start over',
          newTopicConfirmShort:'Tap again to confirm',
          sendFailed:'Failed to send. Please try again.',
          ensureFailed:'Failed to start the auxiliary session. Start a new topic or try again later.',
          discardFailed:'Failed to restart the auxiliary chat; the previous transcript may have been discarded. Switch tasks or reopen the panel to reload it, or retry “New topic”.',
          close:'Close',
          quoteAction:'Quote to auxiliary chat',
          quoteChipCount:count=>`${count} quoted ${count === 1 ? 'selection' : 'selections'}`,
          quoteRemove:'Remove this quote',
          quoteLimitSingle:'A selection can contain at most 8,000 characters',
          quoteLimitCount:'At most 8 selections can be quoted at once',
          quoteLimitTotal:'Quoted selections cannot exceed 16,000 characters in total',
          quoteDuplicate:'This selection is already quoted and will not be added again',
        },
        uiHomeMode: { work:'Work', code:'Code', providerSettings:'Provider settings' },
        uiAttachments: { parsing:'Parsing', failed:'Failed', remove:name=>`Remove attachment ${name}`, dropRelease:'Drop to attach', dropWebTitle:'Add anything', dropWebHint:'Drop any file here to add it to the conversation', fileTooLarge:'The file exceeds the 50 MB attachment limit and cannot be added', archiveTooManyEntries:'The archive contains more than 50 entries and cannot be added', archiveExpandedTooLarge:'The archive expands beyond 100 MB and cannot be added', archiveUnsafeEntry:'The archive contains unsafe links or paths and cannot be added' },
        uiCodex: codexEn,
        uiAcpProviders: acpProvidersEn,
        uiProjects: { convertToProject:'Convert to project', projectNamePlaceholder:'Project name', renameProject:'Rename project', deleteProject:'Delete project', deleteConfirmLabel:'Delete this project?', deleteProjectHint:'Conversations are kept and return to ungrouped', moveToProject:'Move to project…', moveToUngrouped:'Move to ungrouped', alreadyUngrouped:'Already ungrouped', folderUnavailable:'Folder unavailable', rebindFolder:'Rebind', moveConfirmTitle:'Move conversation into this project?', moveConfirmBody:(project, folder)=>`The conversation moves into "${project}". Its folder ${folder} stays outside the project; only this conversation is filed.`, moveConfirm:'Move', searchPlaceholder:'Search projects', noProjects:'No projects yet', currentProject:'Current project', movedNotice:'Conversation moved', movedNoticeWithFolder:folder=>`Conversation moved; folder ${folder} joined the project (this conversation's access is unchanged)`, noMatchProject:'No matching projects', opFailed:'Project operation failed' , manageFolders:'Manage folders', newSessionHere:'New conversation', rebindTitle:'Rebind project folder', rebindConfirm:'Move and rebind', rebindSessionsHint:()=>'Every session under this folder will switch to the new directory', rebindSuccess:n=>`Rebound ${n} session(s)`, rebindUpToDate:'No sessions needed rebinding', rebindOldExistsWarn:'The original folder still exists; the two locations will point to different directories. Continue anyway?', rebindPartial:(ok, failed)=>`Rebound ${ok} sessions; ${failed} failed - retry the rest`, rebindBusyAfter:n=>`${n} sessions started a new turn during the rebind; if they misbehave, retry once when idle`  , rebindCarryoverPending:n=>`${n} session(s) were moved but their runtime could not be switched yet; retry once when idle`, rebindRetryRemaining:'Retry remaining', rebindFailedSessions:'Failed sessions', rebindInProgress:'Another folder rebind is already in progress' , rebindBusyHint:'Those sessions are still running a turn. Wait for them to go idle, then retry', rebindToRoot:'That destination is the filesystem root. Pick an ordinary folder instead', rebindToNested:'The two folders cannot sit inside one another', rebindToUnusable:'That destination folder cannot be used. Pick another one', rebindRootsConflict:'That folder would nest with the project’s own folders. Pick one outside the project’s existing folders' , rebindRootsPersist:'Could not save the rebind to disk. Check free space and permissions, then retry' , rebindRuntimeStarting:'An agent process is starting up; session state could not be checked yet. Retry in a moment' , rebindLegacyTableUnsynced:'Nothing was moved: the session records could not be synced. Make the folder writable and retry' , rebindLegacyTableCorrupt:'Nothing was moved: the legacy session table is corrupt. Repair or remove it, then retry', rebindRootsExpand:'Show all unavailable folders', rebindRootsCollapse:'Show only the first unavailable folder', },
        uiKeychain: { accessibleFolders:n=>`${n} accessible folder${n === 1 ? '' : 's'}`, accessibleFoldersRecorded:n=>`${n} folder${n === 1 ? '' : 's'} recorded (only the primary takes effect for now)`, primaryBadge:'Primary', unknownDirectory:'Unknown directory', alignAction:'Align to project', alignActionDesc:"Update this conversation's accessible folders to the project's current set (takes effect next turn)", alignActionDescRecorded:"Update this conversation's recorded folder set (additional roots do not reach external agents yet; only the primary takes effect)", alignDone:'Aligned to project', alignNoChange:'Already up to date', alignNoProject:'This session is not part of a project with folders to align', alignNoWorkspace:'Temporary sessions have no bound workspace to align', alignBusy:'Retry after the current turn finishes', alignWriteSkipped:'The disk was left unchanged (the write did not land); the live session was not interrupted - you can retry the align', alignPushDeferred:'Aligned to the project; the running engine keeps the previous folder set until it restarts', alignSidecarStale:'Aligned, but this session\'s on-disk copy could not be updated; if the index is ever lost, the pre-align folder set may briefly come back', alignFailed:'Align failed' },
        uiManageFolders: { title:'Manage folders', renameHint:'Click to rename the project', emptyRoots:'This project has no folders (label-only project)', primaryBadge:'Primary', setPrimaryHint:'Make primary folder', removeAction:'Remove', removeConfirm:'Remove', removeConfirmBody:'In-flight conversations keep access to this folder until they end, and the folder stays in their keychain across restarts until the session is deleted; future new conversations will not get it. Explicitly filed sessions stay where they are; auto-grouped sessions move to ungrouped; if the folder is also referenced by another project, its sessions stay grouped under that project.', removePrimaryBlocked:'This is the primary folder: make another folder primary first, then remove it.', addAction:'Add folder…', addDuplicate:'This folder is already in the project', addNested:'That folder sits inside, or contains, a folder this project already has; nested folders are not allowed in one project', addNoticeRestricted:"New conversations in this project will be able to access this folder", addNoticeVisibility:'The model will know this folder belongs to the project for new conversations', addNoticeRestrictedRecorded:"New conversations in this project will record this folder (additional roots aren't delivered to third-party agents yet; only the primary takes effect)", addNoticeVisibilityRecorded:'This folder will be recorded with new conversations in this project (only the primary reaches the agent for now)', exclusionSection:'Folders excluded from auto-projects', neverMaterializeAction:'Stop auto-project', neverMaterializeHint:'Add this folder to the exclusion list: no project is auto-materialized for it again (this project and existing sessions are unaffected)', revokeExclusion:'Revoke', exclusionDone:'Exclusion list updated' },
        uiWorkspacePicker: { title:'Choose workspace', searchPlaceholder:'Search projects or paths', empty:'No projects yet — browse a folder or start a temporary chat', noMatch:'No matching projects', multiRootSummary:(n, primary)=>`${n} folders · primary: ${primary}`, primaryRootBadge:'Primary', noticeRestricted:n=>`This conversation will be able to access ${n} folder${n === 1 ? '' : 's'}`, noticeVisibility:n=>n === 1 ? 'The model will know this folder belongs to this conversation' : `The model will know these ${n} folders belong to this conversation`, noticeRestrictedRecorded:n=>`${n} folder${n === 1 ? '' : 's'} will be recorded (only the primary takes effect for now)`, noticeVisibilityRecorded:n=>n === 1 ? 'This folder will be recorded with the conversation (only the primary takes effect for now)' : `These ${n} folders will be recorded with the conversation (only the primary takes effect for now)`, temporary:'Temporary chat', temporaryDesc:'No directory binding', browse:'Browse for another folder…', browseDesc:'Start a new conversation anchored at the picked folder', excludedTitle:'Auto-project is off for this folder', excludedBody:name=>`"${name}" is on the exclusion list: no project is auto-materialized for it. A wider project may still auto-file sessions started under it by root match. You can still start a plain folder conversation with it.`, excludedProceed:'Start with this folder anyway', unknownDirectory:'Unknown directory', assignmentDegradedNotice:'The folder was recorded, but the explicit project assignment could not be saved — the conversation will be grouped automatically for now' },
        uiCodexWorkspace: { changes:{added:'Added',modified:'Modified',deleted:'Deleted',renamed:'Renamed',copied:'Copied',conflict:'Conflict',untracked:'Untracked',unknown:'File'}, origins:{session:'This session',preexisting:'Existed before session',preexisting_modified:'Existed before session · modified in this session',unknown:'Source not recorded'}, addedPath:path=>`Added ${path}`, addPath:path=>`Add ${path} to conversation`, added:'Added to conversation', add:'Add to conversation',  copyPath:'Copy relative path', reveal:'Show in file manager', open:'Open with system application', reading:'Reading…', noDiff:'No text diff to display', unsupported:'This file does not support embedded preview.', openHint:'You can open it with a system application.', truncated:'Content is too large; only the beginning is shown.', title:'Workspace', temporary:'Temporary workspace', refresh:'Refresh workspace', close:'Close workspace', files:'Files', changed:'Changes', search:'Search files', noFiles:'No matching files', noBaseline:'This older session has no creation baseline, so changes made by this session cannot be determined.', branch:'Branch', staged:'Staged', noChanges:'No workspace changes', copyContent:'Copy content', copied:'Copied', closeViewer:'Close preview', loadFailed:'Failed to load file', resizeWidth:'Resize viewer width', resizeHeight:'Resize viewer height', resizeCorner:'Resize viewer; double-click to restore default', fontDecrease:'Decrease font size', fontIncrease:'Increase font size', openInNewWindow:'Open in code reader', diffSuffix:'(diff)', readerTitle:'Code Reader', readerEmpty:'Choose "Open in code reader" from a workspace file preview; files accumulate here as tabs.', closeTab:'Close tab', noSessionChanges:'Once a session is created, changes made by the session will be listed here.' },

        checkUpdate: 'Check for Updates', checking: 'Checking…', upToDate: 'Up to date', updateCheckFailed: 'Check failed', updateInstallFailed: 'Update failed',
        newVersionFound: 'New version available', updateNotes: 'Release Notes',
        downloadInstall: 'Download & Install', downloading: 'Downloading…', installing: 'Installing…',
        downloadInstallRestart: 'Update & Restart',
        cancel: 'Cancel', cancelling: 'Cancelling…',
        updateComplete: 'Update complete, restart to apply', restartNow: 'Restart Now',
        updateInstallerStarted: 'Installer started, the app will close automatically',

        depCheckTitle: 'Dependency Check', depChecking: 'Checking…', depRecheck: 'Check again',
        depAllOk: 'All dependencies ready', depMissingSuffix: ' dependency(ies) missing (those features will be unavailable)',
        depInstalling: 'Installing…', depInstallBtn: 'Install', depGoInstall: 'Install', depInstallNote: 'Installs missing deps via elevated apt (needs network or an apt source)', depInstallNoteWindows: 'Downloads missing models; installs LibreOffice through elevated winget (requires network)', depInstallNoteMac: 'Installs missing deps via Homebrew (needs network; install Homebrew first from brew.sh if missing)',
        dep_pdf: 'PDF text extraction', dep_office_modern: 'Office docs (docx)', dep_office_legacy: 'Legacy Office / slides & sheets',
        dep_ocr: 'Image / scanned-PDF OCR', dep_archive: 'Archives (zip/rar/7z)', dep_email: 'Email (.eml / .msg)', dep_voice_asr: 'Local speech recognition',
        dep_voice_asr_model: 'Speech recognition model (SenseVoice q8)', dep_knowledge_embedding_model: 'Knowledge embedding model (bge-m3)',
        depHint_email_manual: 'Manual install required: run `sudo cpan -i Email::Outlook::Message` in Terminal (no Homebrew formula). See https://metacpan.org/pod/Email::Outlook::Message',
        communityQrAlt: 'Pinvou QQ group QR code', communityChannelTag: 'Chinese QQ community', communityGroupName: 'pinvou-agent official community (QQ)',
        communityQrHint: 'Scan with mobile QQ to join, or copy the group ID to search manually.',
        communityGroupLabel: 'Group ID', communityCopyGroup: 'Copy group ID', communityCopied: 'Group ID copied',
        communityDiscussions: 'GitHub Discussions',
        communitySupportNotice: 'The QQ group is a community space, not an official support or ticket channel. Continue to submit reproducible issues through feedback, and never post suspected vulnerabilities in the group.',
        feedbackDesc: 'Send issues or suggestions with screenshots or short videos.',
 feedbackDialogTitle: 'Send feedback', feedbackType: 'Type',
        feedbackIssue: 'Issue', feedbackSuggestion: 'Suggestion',
        feedbackSubject: 'Title', feedbackSubjectPh: 'Short summary (optional)',
        feedbackBody: 'Details', feedbackBodyPh: 'Describe what happened, what you expected, or your suggestion',
        feedbackAttachments: 'Attachments', feedbackAddAttachment: 'Add image or video', feedbackNoAttachments: 'No attachments',
        feedbackAttachmentHint: 'Supports png, jpg, jpeg, gif, webp, mp4, mov, webm; up to 5 files.',
        feedbackPrivacy: 'This sends your text, selected files, and non-sensitive app context. Chats and keys are not attached automatically.',
        feedbackSubmit: 'Submit', feedbackSubmitting: 'Submitting…', feedbackSubmitted: 'Feedback submitted. Thank you.',
        feedbackRetry: 'Retry', feedbackCloseConfirm: 'Feedback draft has not been submitted. Close it?', feedbackCloseAnyway: 'Close anyway',
        feedbackBodyRequired: 'Please enter feedback details.', feedbackUnsupportedFile: 'Unsupported attachment format.',
        feedbackTooManyFiles: 'You can attach up to 5 files.', feedbackPickUnavailable: 'File picker is unavailable.',
        chatGreeting: 'Hi — what would you like to work on today?', artifacts: 'Artifacts', placeholder: 'Ask PINVOU or enter a command', disclaimer: 'PINVOU may display inaccurate info, so double-check.', ctxUsage: 'Context',
        compactNowTip: 'Compact the context to free up session memory', compactingNow: 'Compacting…',
        chatInputLimitReached: n => `The ${n}-character limit has been reached.`,
        searchPlaceholder: 'Search chats', searchNoResults: 'No matching chats', searchDateAll: 'All',
        searchBatchManage: 'Select', searchBatchDone: 'Done', searchSelectAll: 'Select all', searchSelectedCount: n => `${n} selected`,
        searchArchivedEntry: 'Archived', searchArchivedEmpty: 'No archived chats', searchRestore: 'Restore', searchArchivedAt: d => `Archived ${d}`, searchPanelChats: 'Chats',
        // —— Card Pool (cp*) ——



  

        cpNewCard: 'New Card', cpNewCardTitle: 'Create a custom card manually',
        cpLoading: 'Loading card deck…', cpLoadError: 'Failed to load card deck',
        cpMyCards: 'My Cards', cpDept: 'Department', 
        cpSearchPh: 'Search experts: name / description / department',
        cpNoMatch: 'No matching experts — try widening the filters',
 cpBadgeUser: 'Custom', cpNoDesc: '(no description)',
        cpEdit: '✎ Edit',  
        cpUnequip: 'Remove', 
        cpShowMore: n => `Show more (${n})`,
        cpCurrentChat: 'current chat',
        cpToastDeleted: n => `Deleted: ${n}`, cpToastDelFailed: 'Delete failed',
        cpToastUnequipped: n => `Removed: ${n}`,
        cpToastEquipped: (target, n) => `Equipped to "${target}": ${n}`,
        cpToastSaved: n => `Saved: ${n}`, cpToastCreated: n => `Created: ${n}`,
        cpSavedTitle: 'Saved to card deck', cpSavedDesc: n => `"${n}" added to your cards`, cpSavedLater: 'Not now', cpSavedView: 'View',
        cpFullBody: 'Full persona (injected once when equipped)',
        cpBodyLoading: 'Loading persona body…', cpBodyLoadFailed: '(failed to load body)',

        cpAll: 'All', cpEquipShort: 'Equip', cpDetailUnequip: 'Unequip', cpReqPh: 'Required', cpMarkdownHint: 'Markdown supported', cpDelThisConfirm: 'Confirm delete',
        cpEmptyHint: 'Try another search term, or tap + to create a new card.', cpMenuEdit: 'Edit',
        cpAICreate: 'AI Card', bnrTitleHi: 'Generate an expert card in one tap', bnrStart: 'Start →', bnrStep1: 'Describe', bnrStep2: 'AI generates', bnrStep3: 'Add to pool',
        chooserRecommend: 'Recommended', chooserAIDesc: 'Describe what you need; AI generates the card', chooserManualTitle: 'Manual', chooserManualDesc: 'Fill in name and persona yourself',
        bnrFaces: [['Product','Product design'],['ML Engineer','AI models'],['Growth','Growth ops'],['UI Designer','Interface'],['Data Analyst','Insights']],
        cpEditCard: 'Edit Card',
        cpFieldName: 'Name',  cpFieldDescPh: 'Shown on the card — 15 characters or fewer',
        cpFieldBody: 'Persona Body', 

        cpBodyPh: '# Role\n\nYou are a ...\n\n## Core Duties\n- ...\n\n## Workflow\n1. ...\n\n## Key Rules\n- ...',
        cpErrName: 'Card name is required', cpErrBody: 'Persona body is required',
        cpErrSave: e => `Save failed: ${e}`,
 cpDelete: 'Delete', cpCancel: 'Cancel', cpDeleteThis: 'Delete card',
        cpSaving: 'Saving…', cpSaveEdit: 'Save Changes', cpCreate: 'Create Card',
 
        cpLanyardSwap: 'Click to switch expert', cpLanyardRemove: 'Remove',
 cpDraftSaved: 'Saved', cpDraftSavedTitle: 'A custom card with this name already exists',
        cpDraftView: 'View / Save', cpDraftViewTitle: 'View full content and save to card deck',
        cpDesigning: '🃏 Designing card…',
        cpIntroTitle: 'What kind of expert card do you want? Just tell me what you need.',
        cpEquipBubbleSys: 'System',
        cpEquipBubbleTitle: n => `Boss equipped an expert card for you: ${n}`,
        cpDescLabel: 'Description',
        cpEquipBubbleNote: "Full capability profile injected — the AI will handle following tasks with this expert's methodology.",
        cpTargetMarkTitle: 'Equip target · experts picked in the card deck are injected into this chat',
        riGenerating: 'Generating…', riDelQ: 'Delete?', riDelConfirm: 'Confirm delete', riRename: 'Rename', riPin: 'Pin', riUnpin: 'Unpin', riOpenFolder: 'Open folder', riAwaitingInput: 'Awaiting your input', riMore: 'More', riViewWorkspace: 'View workspace',
        // —— Chat & global chrome ——
        appTitle: 'PINVOU AI Assistant', winMin: 'Minimize', winMax: 'Maximize', winClose: 'Close',
        sidebarCollapse: 'Collapse sidebar', sidebarExpand: 'Expand sidebar',

        queuedTag: 'Queued', queuedCancel: 'Remove', queuedPrioritize: 'Make next', queuedEdit: 'Edit queued message',
        queuedSave: 'Save', queuedEditCancel: 'Cancel editing', queuedActionFailed: 'The action did not complete; the queued message was left unchanged. Try again later.', queuedEmpty: 'Message cannot be empty', queuedEditInterrupted: 'The queued message left the queue before this edit was saved; the modified text was discarded',
        queueMsg: 'Send to chat', queueMsgTip: 'While generating: text goes into this turn when possible (otherwise queued); attachments always queue',
        interruptMsg: 'Interrupt & send', interruptMsgTip: 'Cancel current AI task and send immediately',
        attachParsing: 'Parsing…', attachFailed: 'Failed', attachProtectedLocation: 'File location is protected', attachAdd: 'Attach file',
        attachFromDevice: 'Upload from this device', attachFromHost: 'Choose from desktop instance', attachUploading: pct => `Uploading ${pct}%`,
        attachmentOpen: 'Open with default app', attachmentDownload: 'Download attachment', attachmentCopyAddress: 'Copy address',
        attachmentCopyName: 'Copy filename', attachmentReveal: 'Show in file manager',
        voiceStart: 'Voice input', voiceStop: 'Stop recording', voiceCancel: 'Cancel voice input', voiceCancelShort: 'Cancel', voiceRetry: 'Retry', voiceRetryAgain: 'Try again',
        voiceRequesting: 'Requesting microphone permission…', voiceRecording: 'Recording, press again to stop', voiceTranscribing: 'Transcribing voice…', voiceStopHint: 'Press Alt (Option) again to stop',
        voicePostprocessing: 'Polishing voice text…', voiceTaskPostprocessing: 'Rewriting voice task…',
        voiceCompleted: 'Voice text added',  voiceClose: 'Close voice notice', voiceGotoDeps: 'Open dependency check',
  voiceInputFailed: 'Voice input failed',
        voiceEmptyResultTitle: 'No speech detected', voiceEmptyResultHint: 'Move closer to the microphone, or try again in a quieter place.',
 
        voiceEditPostprocessing: 'Editing current input…',  
        voiceEditPreviewTitle: 'Voice edit preview',
        voiceEditOriginal: 'Original', voiceEditResult: 'Edited', voiceEditApply: 'Apply edit',
        voiceEditApplyAndSend: 'Apply and send', voiceEditCancel: 'Cancel edit',
        voiceIntroTitle: 'Use voice input two ways',
        voiceIntroClose: 'Close voice shortcut intro',
        voiceIntroShortcutLabel: 'Shortcut',
        voiceIntroComboLabel: 'With text',
        voiceIntroModeLabel: 'Mode',
        voiceIntroDictationMode: 'Voice input',
        voiceIntroDictationSteps: ['Press Alt to start recording', 'Press Alt again to stop', 'The transcript is inserted into the input box for editing'],
        voiceIntroTaskMode: 'Voice edit',
        voiceIntroTaskSteps: ['Press Alt when the input box has text', 'Press Alt again to stop recording', 'Review the edited text, then send it when ready (needs Smart Organize on; with it off the gesture stays dictation)'],
        voiceIntroTaskExampleLabel: 'Example edit',
        voiceIntroTaskExample: '"Turn this into three concise bullets and make the tone more formal."',
        voiceIntroGotIt: 'Not now, continue voice',
        voiceIntroDone: 'Got it',
        voiceIntroStart: 'Got it, start voice input',
        voiceIntroEnable: 'Enable and continue',
        voiceShortcutEnableTitle: 'Enable voice shortcuts',
        composerTools: 'Tools', composerModelLabel: name => `Model: ${name}`,  composerConnected: 'Connected',     composerManageTools: 'Manage tools',
 composerModeNone: 'No skills available',
        composerBuiltinAuto: 'Built-in · Auto', composerSkillInUse: 'In use', composerSkillAllDisabled: 'All skills for this session type are off — enable them above',  composerReadonlySwitch: 'Controlled by mode, cannot be toggled manually',
        composerProjectSkills: 'Project skills', composerProjectSkillsDesc: 'Scan built-in project skills', composerProjectSkillsWarning: 'Project skill files may contain malicious instructions (prompt injection) — enable only for trusted projects', composerProjectSkillsHelpTitle: 'About project skills', composerProjectSkillsHelpBody: 'When enabled, code sessions bound to a project scan the project\'s convention skill directories, and the model can load and use those skills.', composerProjectSkillsHelpDirsLabel: 'Scanned directories (highest priority first)', composerProjectSkillsHelpDirs: '.agents/skills\n.pinvou/skills\nskills\n.opencode/skills\n.claude/skills\n.cursor/skills\n.codewhale/skills',
        resend: 'Resend', editResend: 'Edit & resend', messageSending: 'Sending…', messageAccepted: 'Sent', messageFailed: 'Send failed', messageOutcomeUnknown: 'Send status is unknown. Check the conversation list.', selectAllMsg: 'Select all', copyMsg: 'Copy', pasteMsg: 'Paste', copied: 'Copied', backToBottom: 'Back to bottom',
        artifactLabel: 'Artifact', 
        toolRunning: 'Running...', toolDone: 'Done', toolFailed: 'Failed', shellCancelFailed: 'Cancel failed',
        tsDone: 'completed', tsInProgress: 'in progress', tsPending: 'pending', tsLine: 'L',
        receiptNote: '⋯ Long output — showing the beginning only', receiptEmpty: '(long output, not expanded)',
        listDirCount: n => `${n} entries`,
        grepHits: n => `${n} matches`, grepFiles: n => ` · ${n} files searched`, grepTruncated: ' · truncated',
        shellStdoutTrunc: ' · stdout truncated',
        todoProgress: pct => `Progress ${pct}%`,
        planReady: '✨ Plan ready', planEmpty: '(empty plan)', planLabel: '📋 Plan', planTodos: '✅ Todos',
        planNext: 'Next:', planGo: '✅ Do it', planEdit: '✏️ Revise', planDrop: '🚪 Never mind', planRevisePrefill: 'Revise the plan: ',

        stuckPlanPre: '⚠️ In Plan mode the AI called', stuckPlanPost: 'but the whitelist blocked it. Plan mode is discussion-only. Two ways out:',
        handled: 'Handled',
        stuckReplan: '📋 Ask AI to re-plan',  stuckGo: 'Just do it (skip planning)',
        // Pinvou review card. 品/悟 glyphs are brand marks, kept; surrounding text follows language.
        pvLoadingPin: 'Pinvou 品 · Review', pvLoadingWu: 'Pinvou 悟 · Explore',
        pvLoadingPinSub: 'Checking point by point, hunting for issues', pvLoadingWuSub: 'Comparing completeness dimensions, finding gaps',
        pvLoadingHint: isLocal => isLocal ? 'Local model is thinking, usually 5–30s, hang tight…' : 'The model is thinking; reasoning models can take a few minutes, hang tight…',
        pvFail: 'Failed: ', pvSkipped: 'Skipped', pvPerspective: ' view', pvAlsoInvolves: 'also covers',
        pvVerdictPass: '✓ Passed, ready to ship', pvFramework: 'Completeness framework', pvDims: ' dims', pvSuggest: 'Suggest ', pvNeedsVerify: 'Needs check',
        pvActAdopt: 'Adopt', pvActAsk: 'Have AI ask me', pvActVerify: 'Have AI verify', pvActConfirmed: "It's fine",
        pvActModify: 'Have AI fix', pvActAccept: 'Accept as is', pvActFill: 'Fill in', pvActSkip: 'Skip for now',
        pvHandToAi: n => `Hand to AI (${n})`, pvSkip: 'Skip', pvSkipTitle: 'Skip this review card for now',
        pvBtnPinTitle: '品 · Review: surface risks, omissions, and drift from your intent — fix each via AI or accept as is',
        pvBtnWuTitle: '悟 · Explore: a domain expert lists dimensions and ideas the artifact could still add; add picks in one click',
        pvBtnPinLabel: '品 · Review', pvBtnWuLabel: '悟 · Explore',
        cbTitle: '🛑 Blocked a dangerous operation', cbWant: 'The AI wants to run:', cbWhy: 'Why it was blocked',
        cbNote: "This built-in safety guard is always on. The AI is never allowed to do this; if you really want it, run it yourself.",
        cbTechShow: 'Technical details', cbTechHide: 'Hide technical details', cbCmdUnknown: '(unknown command)',
        rsRoot: 'Tried to delete the system root — would destroy the entire system',
        rsHome: 'Tried to delete your home directory — almost all personal files live there, unrecoverable',
        rsRecursive: 'Recursively deletes a whole folder and everything inside it, unrecoverable',
        rsForce: 'Force delete — skips the trash, unrecoverable',
        rsForkbomb: 'Would instantly exhaust system resources and freeze the machine',
        rsOverwrite: 'Would overwrite disk data directly',
        rsFormat: 'Would format the disk — all data gone',
        rsDefault: 'This command could damage your files or system',
        uiqTitle: 'Pinvou needs your input',
   uiSubmit: 'Submit',
        uiSubmitted: '✓ Submitted', uiCancelled: '✕ Cancelled', uiSubmitting: 'Submitting…', uiSubmitFailed: e => `⚠️ Submit failed: ${e}`,
        apEmpty: 'No artifacts yet',   
 apMissing: 'File missing or deleted', apReadFail: e => `Read failed: ${e}`,
  
        apTabList: 'Artifacts', apTabPreview: 'Preview', apPreviewHint: 'Pick a file in the Artifacts tab to preview',
        apBtnOpen: 'Open', apBtnLocate: 'Show in folder', apLocLabel: 'Location', apMtimeLabel: 'Modified', apLastMod: 'Modified',
        apConverting: 'Generating preview…',  apUnsupported: 'Inline preview not available for this type; use Open below',
        apKinds: { md:'Markdown', html:'HTML document', image:'Image', pdf:'PDF document', docx:'Office document', xlsx:'Spreadsheet', legacy_office:'Office document', text:'Text file', binary:'File' },
        apMdSaving: 'Saving...', apMdDirty: 'Unsaved', apMdSaveFailed: 'Save failed',
        apMdExternalUpdateBlocked: 'The file changed externally. Your unsaved edits were kept and not overwritten.',
        apMdExternalRemovalBlocked: 'The file was deleted externally. Your unsaved edits remain in this editor; copy them or restore the original file before leaving.',
        apMdAiEdit: 'AI edit', apMdAiInstructionPlaceholder: 'How should AI edit this?',
        apMdComposerReplaceConfirm: 'This will fill the chat input with the AI edit instruction. Any existing draft may be replaced. Continue?',
        apMdAiPrompt: ({ path, selectedText, instruction, fence = '```' }) => `Please edit the selected content in this Markdown artifact.\n\nFile path: ${path}\n\nSelected content:\n${fence}markdown\n${selectedText}\n${fence}\n\nEdit request:\n${instruction}`,
        depts: { academic:'Academic', design:'Design', engineering:'Engineering', finance:'Finance', 'game-development':'Game Dev', gis:'GIS', hr:'HR', legal:'Legal', marketing:'Marketing', 'paid-media':'Paid Media', product:'Product', 'project-management':'Project Mgmt', sales:'Sales', security:'Security', 'spatial-computing':'Spatial Computing', specialized:'Specialized', 'supply-chain':'Supply Chain', support:'Support', testing:'Testing', tool:'Tools' }
};

dictEn.uiToolDetails.flow = {
  incomplete:name=>`${name} connection incomplete`, connected:name=>`${name} connected`, connecting:name=>`Connecting ${name}`,
  cancel:'Cancel', extracting:pct=>`Extracting ${pct}%`, elapsed:seconds=>`${seconds}s elapsed`, installStarting:'Online install: starting…', browserOpened:'Browser sign-in page opened',
  browserHint:'Confirm the sign-in in your browser. Reopen the page if it did not appear.', reopen:'Reopen', qrAlt:name=>`${name} QR code`,
  authorizeStep:'Step 2 of 2: scan to authorize', registerStep:'Step 1 of 2: scan to register the app',
  scanLogin:name=>`Sign in to ${name}`, scanHint:name=>`Scan with the ${name} app and confirm`, userCode:'Verification code',
  openBrowser:'Open in browser ↗', connectionIncomplete:'Connection incomplete', close:'Close', retry:'Retry',
};

dictEn.uiToolDetails.actions = { connectedTmeet:'Tencent Meeting connected', enabled:'Connected. Tool switches are enabled by default; manage them in the composer tools list', disconnectedTmeet:'Tencent Meeting disconnected', connectingIma:'Connecting Tencent ima', validatingIma:'Validating OpenAPI credentials…', connectedIma:'Tencent ima connected', imaEnabled:'IMA connected. Tool switches are off by default; turn this on in the composer tools list.', imaFailed:'IMA connection failed', imaSkillsFailed:err=>`IMA connection did not complete: the skills were installed but persisting their default-off consent state failed, so this connection was rolled back (reconnect required); after reconnecting, switch the skills off in the composer tools list if they come up enabled: ${err}`, disconnectedIma:'Tencent ima disconnected', operationFailed:'Operation failed. Please retry' };

dictEn.uiToolDetails.tmeetSteps = [{key:'runtime',label:'Prepare runtime',sub:'Use the app-provided Node runtime'},{key:'cli',label:'Install connector',sub:'tmeet · about 40 seconds on first use'},{key:'qr',label:'Sign in',sub:'Tencent Meeting authorization page'}];

// Retained for parity with the private implementation this tree aligns with; it has
// no consumer in the public tree (the flow card always renders localized copy).
dictEn.uiToolDetails.showRawErrors = false;

Object.assign(dictEn.uiToolDetails.tools, {
  'app-automations':{ title:'Scheduled Tasks', subtitle:'Manage desktop tasks; clarify ambiguous targets', latency:'Local', desc:'Create and inspect tasks, or change their name, model and paused state in desktop Operate/Yolo chats. Delete directly when the intended task is clear; ask the user when names or references are ambiguous. No task-definition backup or undo. Submit prompt/schedule replacements in the Scheduled Tasks panel. Review outcomes in result cards and the panel. Unattended runs disable delegation. The app must remain running. Plan and CLI are unsupported. Local tools. Disable by adding scheduled-task-automation to disabled_builtin_features in settings.json and restarting (no settings toggle yet).', welcomeQueries:['Create an AI news digest task every day at 8:30','Remind me once on June 1st at 9:30','Pause the morning brief','List existing tasks'] },
  'session-reader':{ title:'Session Reader', subtitle:'Reads other local sessions; sends messages; creates sessions', latency:'Local', desc:'Lets AI read other Pinvou session histories on this device in paged, read-only form — after you @-reference a session in the composer, AI fetches its contents on demand — and deliver a message into another session as a sender card — and create new sessions from a required-sender, budget-gated request (installed by default; reads local session files only, no network, nothing uploaded; write operations run without a per-operation confirmation dialog; deliveries and creations are audited). Built-in plugins cannot be uninstalled; session reading and session creation can be turned off via the builtin feature switches.', welcomeQueries:['Summarize the session I referenced','Where did my last session leave off'] },
  weather:{ title:'Amap Weather', subtitle:'Real-time weather and multi-day forecasts from Amap', desc:'Query real-time weather and multi-day forecasts for cities nationwide through the Amap Web Service API. Enter your own Amap Web Service API Key; the key is written only to this device\u2019s system credentials.', configTitle:'Amap Weather Key', configDescription:'The Key is stored only in this device\u2019s credentials and is not written to mcp.json.', configDocLabel:'Create a Web Service Key', configFields:[{key:'AMAP_KEY', label:'API Key', helpText:'Choose the \u201CWeb Service\u201D type.', placeholder:'Paste your Amap Web Service Key'}], welcomeQueries:['Weather in Hangzhou today','Will it rain in Beijing this week','What to wear in Shanghai tomorrow'] },
  iwencai:{ title:'iWenCai', subtitle:'A-share quotes, financials, screening, macro, and news', desc:'Provides 12 financial query tools based on the official iWenCai API. Enter your own iWenCai API Key; the key is written only to this device\u2019s system credentials.', configTitle:'iWenCai Key', configDescription:'The Key is stored only in this device\u2019s credentials and is not written to mcp.json.', configDocLabel:'Open iWenCai SkillHub', configFields:[{key:'IWENCAI_API_KEY', label:'API Key', helpText:'Open any official Skill and copy it from \u201CInstallation\u201D.', placeholder:'Paste your IWENCAI_API_KEY'}], welcomeQueries:['Latest Moutai share price','How is the market doing today','Bank stocks with P/E below 10','Recent rate-cut news'] },
  card3:{ title:'QQ Mail API', subtitle:'Smart email sending/receiving and thread summarization', desc:'Provides standard interfaces for sending, receiving, searching, and organizing email. Combined with an LLM, you can read mail in natural language, summarize long threads, and automatically archive and manage folders.' },
  card5:{ title:'Lexiang Docs Connector', subtitle:'Full-text search across enterprise knowledge docs', desc:'Search, create, and manage documents in Lexiang knowledge bases through the API. Supports batch Markdown import, tag-based organization, and real-time subscriptions to team document updates.' },
  'tencent-docs':{ title:'Tencent Docs MCP', subtitle:'Official remote MCP: read/write online docs, sheets, and slides with collaboration', latency:'Cloud', desc:'Connect the official Tencent Docs remote MCP (general docs plus PPT/Word/Excel precision-editing services): create, read, and edit online documents, spreadsheets, slides, mind maps, and smart sheets under your own account; manage knowledge-base spaces and files; clip web pages and upload local files to the cloud. The official skill (scenario routing + tool API reference) is set up automatically at install time. Requires your Tencent Docs personal token (scan a QR code with QQ/WeChat on the official page); the token is written only to this device\u2019s system credentials.', configTitle:'Connect Tencent Docs', configDescription:'The token is stored only in this device\u2019s system credentials, never written to mcp.json, and never enters conversations.', configDocLabel:'Get a Tencent Docs token', configFields:[{key:'TENCENT_DOCS_TOKEN', label:'Personal token', helpText:'Open the authorization page, sign in by scanning a QR code with QQ or WeChat, and copy the token. Do not add a Bearer prefix.', placeholder:'Paste your Tencent Docs personal token'}], welcomeQueries:['List my recent Tencent Docs','Turn this weekly report into a Tencent smart document','Create an online spreadsheet to track expenses','Read and analyze this Tencent Docs spreadsheet'] },
  'wecom-bot':{ title:'WeCom Group Bot', subtitle:'Push messages and notifications to WeCom group chats', latency:'Cloud', desc:'Connect the official WeCom group-bot webhook (message push API): let AI push text (with @mentions), Markdown, news cards, images, and files to the bound group chat. Enter your own group-bot webhook key; the key is written only to this device\u2019s system credentials. Data goes through WeCom servers (optional online feature, opt-in).', configTitle:'WeCom Group Bot Key', configDescription:'The Key is stored only in this device\u2019s credentials and is not written to mcp.json.', configDocUrl:'https://developer.work.weixin.qq.com/document/path/91770', configDocLabel:'Open the official group-bot docs', configFields:[{key:'WECOM_BOT_KEY', label:'Webhook Key', helpText:'In a WeCom group, tap \u201C\u2026\u201D (top right) \u2192 Group Bots \u2192 Add a bot, then copy its webhook URL.', placeholder:'Paste the bot key or the full webhook URL'}], welcomeQueries:['Push today\u2019s weather bulletin to my group','Format this weekly report as Markdown and send it to the WeCom group','@everyone: don\u2019t forget the 3 p.m. meeting','Send this file to the WeCom group'] },
  feishu:{ title:'Feishu (Lark)', subtitle:'Manage Feishu docs, calendars, Bases, spreadsheets, and messages as yourself', type:'CLI + Official Skill', latency:'Cloud', desc:'Connect the official Feishu CLI and official domain skills (MIT): let AI read and write cloud docs, view and edit calendars, work with Bases and spreadsheets, send and receive messages, and manage knowledge bases and tasks as yourself. Click \u201CConnect Feishu\u201D to authorize in the browser with one click\u2014no key required. Data goes through the Feishu cloud OpenAPI (optional online feature, opt-in).', welcomeQueries:['Read a Feishu doc and make a PPT for me','Summarize my Feishu docs','Check my Feishu calendar today','Show my Feishu to-do tasks'] },
  wecom:{ title:'WeCom', subtitle:'Manage WeCom messages, mail, docs, meetings, and schedules as yourself', type:'CLI + Official Skill', latency:'Cloud', desc:'Connect the official WeCom CLI (@wecom/cli, MIT) and official domain skills: let AI send and receive messages and mail, read and write docs, smart sheets, spreadsheets, and smart pages, manage Drive files, create presentations, create and query meetings and schedules, manage to-dos, and look up contacts as yourself. Click \u201CConnect\u201D and authorize by scanning a QR code with the WeCom app\u2014no key required. Data goes through the WeCom cloud (optional online feature, opt-in).', welcomeQueries:['Turn this content into a WeCom smart doc','Read the content of one of my WeCom docs','Create a new sub-sheet in a WeCom smart sheet','Query data in a WeCom smart sheet'] },
  dingtalk:{ title:'DingTalk', subtitle:'Manage DingTalk docs, calendars, sheets, and messages as yourself', type:'CLI + Official Skill', latency:'Cloud', desc:'Connect the official DingTalk Workspace CLI (dws, Apache-2.0) and official skills: let AI read and write DingTalk docs, view and edit calendars, work with AI sheets and online sheets, send and receive group messages, and handle to-dos, approvals, logs, and mail as yourself. Click \u201CConnect\u201D and authorize by scanning a QR code with the DingTalk app\u2014no key required.', welcomeQueries:['Read my DingTalk docs','Check my DingTalk schedule today','Query data in a DingTalk AI sheet','Show my DingTalk to-dos'] },
  card11:{ title:'TAPD Agile R&D', subtitle:'Automated tracking of defects and iterations', desc:'A core R&D management tool. Lets AI query project iteration progress, automatically break down requirement items, and update defect status, digitizing the full R&D lifecycle from requirements to release.' },
  card12:{ title:'CNB Cloud-Native Pipeline', subtitle:'Code repositories and CI/CD orchestration', desc:'Brings cloud-native development capabilities to the model. Use natural language to search code repositories, file issues, review PRs, and trigger and monitor pipeline deployments.' },
  qcc:{ title:'Qichacha', subtitle:'Authorized queries of business registration data', latency:'Cloud', desc:'Connect the qcc-company remote MCP from the Qichacha agent data platform. Clicking \u201CConnect\u201D authorizes with your Qichacha account via OAuth by default; you may optionally paste a Qichacha API Key instead\u2014it is stored only in this device\u2019s system credentials.', configTitle:'Qichacha API Key (optional)', configDescription:'The API Key is stored only in this device\u2019s system credentials and is never written to mcp.json. Leave it empty to connect with OAuth.', configFields:[{key:'QCC_API_KEY', label:'Qichacha API Key', helpText:'Optional. OAuth is the default; fill this in only for API-key access.', placeholder:'Paste your Qichacha API Key (optional)'}], welcomeQueries:['Look up Huawei\u2019s business registration info','Tencent\u2019s business registration details','BYD\u2019s outbound investments','Alibaba\u2019s shareholder structure'] },
  'patsnap-search':{ title:'Patsnap Patents & Literature', subtitle:'Unified global patent and paper search, with detail retrieval by publication number', latency:'Cloud', desc:'Connect the Patsnap remote MCP to run unified searches across global patent and literature databases, with natural-language, semantic, and keyword search plus multi-dimensional filtering, and pull Markdown details by patent publication number or result URL. You need to enter a Patsnap API Key; the key is written only to this device\u2019s system credentials, and mcp.json stores only an environment-variable placeholder.', configTitle:'Enter your Patsnap API Key', configDescription:'The API Key is stored only in this device\u2019s system credentials and is never written to mcp.json in plain text; it is sent in the Authorization header when connecting to Patsnap services.', configDocLabel:'How to get an API Key', configFields:[{key:'PATSNAP_API_KEY', label:'Patsnap API Key', helpText:'Get it from the Patsnap open platform or the MCP/API credentials provided by your enterprise administrator.', placeholder:'Paste your Patsnap API Key'}], welcomeQueries:['Search patents and papers on solid-state battery electrolytes','Find core CRISPR delivery-system patents and literature from the past five years','Get patent details for publication CN109123456A','Analyze CATL\u2019s patent layout in sodium-ion batteries'] },
  'canva-mcp':{ title:'Canva', subtitle:'Poster, presentation, cover, and brand template design', latency:'Cloud', desc:'Connect the Canva remote MCP. Generate and edit posters, presentations, Xiaohongshu covers, brand templates, and more with natural language; clicking \u201CConnect\u201D opens the browser to authorize with your Canva account\u2014no API Key required. Design instructions, assets, folders, and brand template content are sent to the Canva remote MCP service.', welcomeQueries:['Generate a product launch poster','Make a three-page product intro presentation','Design a Xiaohongshu cover','Create an event promo image from a brand template'] },
  obsidian:{ title:'Obsidian Knowledge Base', subtitle:'Search and manage local Obsidian notes; read and write your personal knowledge', desc:'Connect your local Obsidian vault to the model. Supports full-text search, reading, creating, editing, renaming (with automatic wikilink fixing), and deletion\u2014so AI can build on and maintain the knowledge you have accumulated. The currently open vault is detected automatically; no manual setup. Notes stay on this device and so does the model; your knowledge and compute never leave the device.', welcomeQueries:['Search my notes','Create a note to record today\u2019s ideas','What documents are in my knowledge base?','Summarize my notes'] },
  'yuandian-mcp':{ title:'Huayu Yuandian Legal Data', subtitle:'Laws and regulations, case documents, and corporate judicial risk queries', latency:'Cloud', desc:'Connect the Huayu Yuandian open platform remote MCP. Search legal data such as laws and regulations, adjudicated cases, and corporate judicial risks; clicking \u201CConnect\u201D opens the browser to authorize with your Yuandian account\u2014no API Key required.', welcomeQueries:['Search cases about labor contract termination','Look up regulations on corporate equity liability','Analyze a company\u2019s judicial risks','Find recent adjudication viewpoints'] },
  pptx:{ title:'PPT Generation', subtitle:'Editable PowerPoint generated locally, with theme templates, real charts, and covers', latency:'Local', desc:'Say \u201Cmake a PPT / report\u201D and the AI drafts an outline for your confirmation, then picks a theme (9 available) and generates an editable .pptx\u2014real charts, with a cover thumbnail, fully local and your data never leaves the device. The first install downloads the python-pptx dependency (requires network).', welcomeQueries:['Make a Q2 quarterly report PPT','Make a product intro PPT','Make a project proposal presentation','Make a company intro PPT'] },
  gongwen:{ title:'Official Document Writing', subtitle:'Party/government official documents as GB/T 9704-compliant .docx', latency:'Local', desc:'Say \u201Cwrite a notice / draft an opinion\u201D and the AI writes the content following the document-type structure and fixed phrasing, then the renderer applies the national standard format for party/government documents (FangZheng XiaoBiaoSong title, FangSong_GB2312 body, standard margins, red header and red separator line) to produce a .docx\u2014fully local, your data never leaves the device. Works best with the \u201COfficial Document Writing\u201D skill. The first install downloads the python-docx dependency (requires network).', welcomeQueries:['Draft a notice on issuing management measures','Write an implementation opinion on strengthening certain work','Draft a meeting notice','Write a situation report'] },
});

// Built-in plugins read-only section (docs/builtin-toolset-contract.md §3.1):
// section title / read-only badge / audit field labels / security level copy /
// data-access scope copy. Unknown dataAccess scope keys fall back to the raw key
// on the card and are not enumerated here.
dictEn.uiBuiltinPlugins = {
  sectionTitle:'Built-in Plugins',
  kindLabel:'Type',
  pageIntro:'Plugins shipped with the app and updated together with it. This page only shows what they can do and what data they access — they cannot be uninstalled or turned off here.',
  readonlyBadge:'Built-in · Always on', readonlyModeBadge:'Built-in · Mode-controlled',
  toolsLabel:'Tools',
  securityLabel:'Security level',
  versionLabel:'Version',
  versionNote:'Updates with the app',
  dataAccessLabel:'Data access',
  levels:{ L0:'Read-only: modifies no state; content is marked untrusted', L1:'Write: produces user-visible side effects (e.g. send messages, create tasks)', L2:'Destructive: irreversible delete/overwrite; requires explicit authorization' },
  dataAccess:{ 'sessions.read':'Local session store (read-only)', 'sessions.write':'Send messages into, and create, other local sessions (write)', 'automations.read':'Local scheduled task list (read-only)', 'automations.write':'Create, update, and delete local scheduled tasks (write)' },
};

// Generic built-in feature degradation copy (docs/builtin-toolset-contract.md
// §3.3 hook): reused by future feature settings pages for the "feature turned
// off" fallback.

dictEn.uiBuiltinFeatures = { disabledNotice:'This built-in feature is turned off; its entry points and capabilities are disabled.' };

Object.assign(dictEn.uiCodexWorkspace, { showRawErrors:false, operationFailed:'Workspace operation failed. Please retry' });

dictEn.uiComponents = { openNavigation:'Open navigation' };

dictEn.uiToolRender = {
  running: 'Running', done: 'Done', failed: 'Failed',
  other: 'Other', toolUnknown: '(unknown)',
};

dictEn.uiChatView = {
  placeholderSceneAdjust:'Describe how you want to adjust the selected element',
  placeholderSceneDataViz:'Paste data or describe metrics to generate a visualization dashboard',
  placeholderScenePoster:'Describe the visual poster you want to generate or adjust',
  placeholderScenePpt:'Describe the PPT topic you want to generate or the changes to make',
  placeholderPersonalWorkbench:'Choose a template, then edit the full prompt',
  placeholderWorkDocument:'Describe the document topic, type, sender/recipient, and key requirements',
  agentName:'品悟',
  designEditGroup:'Edit',
  designElementFallback:'element',
  designAdjustSelected:(label, raw)=>`Adjust the currently selected ${label}: ${raw}`,
};

dictEn.uiMainApp = { petSummon:'Summon Companion', closeNavigation:'Close navigation', superPermFailed:'Unable to enable advanced execution permission', searchSaveFailed:'Failed to save search settings. Please try again', petSessionMissing:'Target session does not exist', petTaskStartFailed:'Task failed to start', detachedSessionMissing:'The target Coding session does not exist or was deleted', detachedSessionLoadFailed:'Failed to load the Coding session. Close this window and try again', panelLoadFailed:err=>`Panel failed to load: ${err}`, viewLoadFailed:'Failed to load this page. Check your network and try again', viewReload:'Reload' };

dictEn.uiToolCommon = {
  open: 'Open', coverAlt: 'Cover',
  pinAriaLabel: 'Smart review', wuAriaLabel: 'Deep check',
  diffCollapse: 'Collapse', diffExpand: 'Expand full diff', diffCollapseAria: 'Collapse diff',
  today: 'Today', tomorrow: 'Tomorrow', dayAfterTomorrow: 'Day after tomorrow', dayN: n => `Day ${n}`,
  weatherFallback: 'Weather', currentCity: 'Current city',
  forecastToday: "Today's forecast", forecastTomorrow: "Tomorrow's forecast",
  humidity: 'Humidity', wind: 'Wind', windLevel: w => `Level ${w}`,
  tempHigh: 'High', tempLow: 'Low',
  stockOpen: 'Open', stockHigh: 'High', stockLow: 'Low',
  builtinEnabled: 'Built-in · Mode-controlled', comingSoon: 'Coming soon',
  disconnect: 'Disconnect', uninstall: 'Uninstall', reauthorize: 'Reauthorize',
  connect: 'Connect', configure: 'Configure', install: 'Install', update: 'Update',
  repair: 'Repair', editDisplay: 'Edit',
};

dictEn.uiChatScenes = {
  documentWriting: {
label: 'Document writing',
preparing: 'Preparing document writing capability...',
ready: 'Document writing enabled, starting generation',
failure: 'Document writing capability could not be prepared. Please try again later.',
  },
  dataVisualization: {
label: 'Data visualization',
preparing: 'Preparing data visualization capability...',
ready: 'Data visualization enabled, starting generation',
failure: 'Data visualization capability could not be prepared. Please try again later.',
  },
  pptDesign: {
label: 'PPT design',
preparing: 'Preparing PPT generation capability...',
ready: 'PPT generation enabled, starting generation',
failure: 'PPT generation capability could not be prepared. Please try again later.',
  },
  missingCapabilities: (ids) => `Missing capabilities: ${ids}`, switchedOffPacks: (ids) => `These tools are currently switched off — enable them in the composer tools list and retry: ${ids}`, notAppliedPacks: (ids) => `These packs are not active yet — they may still be installing. Please retry: ${ids}`,
  attachmentPrompt: 'Continue based on the attached content.',
  // Display names for personal-workbench template chips. The zh `title` in
  // personal-workbench-scene.js stays canonical (draft matching + message meta);
  // rendering resolves the localized name by template id.
  workbenchTemplates: {
    'life-log': 'Life Log',
    'personal-ledger': 'Personal Ledger',
    'study-plan': 'Study Plan',
    'task-board': 'Task Board',
    'job-tracker': 'Job Tracker',
    'travel-planner': 'Travel Planner',
    'fitness-checkin': 'Fitness Check-in',
  },
};

Object.assign(dictEn.uiScheduled, {
  createFromChat: 'Create with AI Chat',
  chooseHour: 'Select hour',
  chooseMinute: 'Select minute',
  daySeparator: ', ',
});

dictEn.uiKnowledge = {
  downloadOutput: 'Download output',
  filePathLabel: 'File path: ',
};

Object.assign(dictEn.uiConversation, {
  retryReply: 'Regenerate',
  forkTurn: 'Fork from here', forkTurnTip: 'Create a lossless new session branch ending at this turn', forkFailed: 'Failed to fork the session', forkSwitchFailed: 'Branch saved, but switching to it failed', unknownError: 'Unknown error',
  callingTool: name => `Calling ${name}`,
  copyCode: 'Copy code',
  inputPlaceholder: 'Enter a value',
  otherAnswer: 'Other',
  otherPlaceholder: 'Other',
});

Object.assign(dictEn.uiPet, {
  activityThinking: 'Thinking…',
  activityProcessing: 'Processing…',
  activityUsingTool: n => `Using ${n}`,
  activityCallingTool: 'Calling a tool…',
  activityContinuing: 'Continuing…',
  activityInputNeeded: 'Your input is needed',
  activityTaskFailed: 'The task ran into a problem',
  activityTaskDone: 'Task completed',
  activityStartFailed: 'The task could not be started',
  activityTitleFallback: 'Current task',
  loadFailedRetry: (a, b) => `${a}, ${b}`,
});

dictEn.uiPlatformMisc = {
  htmlLang: 'en',
  appTitle: 'PINVOU AI Assistant',
  petTitle: 'PINVOU Desktop Companion',
  hostFilePicker: {
pickFolderTitle: 'Choose a folder on the desktop', pickFileTitle: 'Choose files on the desktop',
close: 'Close', goUp: 'Up one level', loadingPath: 'Reading desktop folder…', loading: 'Loading…',
cancel: 'Cancel', chooseThisFolder: 'Choose this folder', choose: 'Choose',
currentFolder: path => `Current folder: ${path}`, selectedCount: n => `${n} selected`,
thisComputer: 'This PC', home: 'Home', emptyFolder: 'Nothing to select in this folder',
loadFailed: err => `Failed to read: ${err}`, workspaceNotAuthorized: 'Allow remote access to local folders on the desktop first', alreadyOpen: 'A file picker is already open',
listingFailed: 'Listing desktop files failed. Please try again.',
  },
  webClientErrors: {
stateNotReady: 'Remote control state is not ready; desktop events cannot be processed yet',
unnegotiatedEvent: event => `The desktop sent an unnegotiated remote control event: ${event}`,
rpcFailed: 'Remote call failed',
incompatibleDesktop: 'The desktop version does not support remote control. Update the desktop app first.',
unsupportedCommand: command => `The current desktop does not support this remote control command: ${command}`,
commandNotAllowed: command => `Remote control does not allow invoking ${command}`,
invalidRequestId: 'Invalid remote call request ID',
requestInFlight: 'A remote call request is already in progress',
invokeTimeout: command => `Remote call timed out: ${command}`,
  },
};

dictEn.uiSettingsView = {
  memoryDeleteConfirm: 'This memory will no longer be used after deletion. Delete it?',
  memoryTimeSaved: 'Saved',
  memoryTimeToday: 'Updated today',
  memoryTimeDaysAgo: n => (n === 1 ? 'Updated 1 day ago' : `Updated ${n} days ago`),
  memoryTimeDate: (month, day) => `Updated ${month}/${day}`,
  memoryOrganize: 'Organize with AI',
  memoryOrganizeDesc: 'Merge duplicates and prune stale entries to keep long-term memory concise and accurate',
  memoryOrganizing: 'Organizing',
  memoryOrganizeNoChange: 'Memory is already tidy; nothing was changed this time',
  memoryOrganizeSummary: (merged, updated, deleted) => `Merged ${merged}, updated ${updated}, deleted ${deleted}`,
  memoryOrganizeFailed: reason => `Failed to organize memory: ${reason}`,
  memoryLastOrganized: time => `Last organized: ${time}`,
  visualDesignSkillName: 'Visual Design',
  serviceFeishu: 'Feishu (Lark)',
  serviceWecom: 'WeCom',
  serviceDingtalk: 'DingTalk',
  serviceTmeet: 'Tencent Meeting',
  detectFailed: 'Detection failed',
  modelLabel: 'Model',
  codingPlanModelIdPlaceholder: 'e.g. glm-5',
  searchProviderMetaso: 'Metaso',
  searchProviderBocha: 'Bocha',
  searchProviderBaidu: 'Baidu',
};

dictEn.uiArtifacts = {
  zoomFit:'Fit window', zoomActual:'Actual size', zoomCustom:'Custom', zoomOut:'Zoom out', zoomIn:'Zoom in',
  switchArtifact:'Switch artifact', currentMtime:time=>`Last modified ${time}`,
  closePreviewAria:'Close artifact preview', closePreviewTitle:'Close preview',
  fsExitEdit:'Exit edit mode and return to side preview', fsEnterEdit:'Enter edit mode: enlarge preview and edit selected elements',
  fsExitFullBack:'Exit fullscreen and return to side preview', fsEnterPreview:'Show artifact preview fullscreen', fsExit:'Exit fullscreen', fsEnter:'Fullscreen',
  fsExitEditShort:'Exit edit', fsEditMode:'Edit mode',
  aiRefreshed:'Artifact refreshed', aiCanContinue:'You can keep describing changes', aiCallingTool:name=>`Calling tool ${name}`,
  aiThinking:'Thinking', aiWaitingModel:'Waiting for the model', aiSent:'Sent, waiting to be processed',
  aiUpdated:'Updated', aiNoUpdate:'No update', aiStopped:'Stopped', aiAdjusting:suffix=>`Adjusting${suffix}`,
  aiPhElement:'Describe how to adjust the selected element', aiPhDesign:'Describe how to adjust this design',
  send:'Send', previewRefreshed:'Preview refreshed', canContinue:'Keep describing', stop:'Stop',
  diTypes:{ element:'Element', graphic:'Graphic', button:'Button', link:'Link', input:'Input control', text:'Text', card:'Card', container:'Container' },
  diNoSelection:'Nothing selected', diSelected:type=>`Selected ${type}`,
  diFontSystem:'System default', diFontCustom:'Custom font', diFont:'Font',
  diFontYaHei:'Microsoft YaHei', diFontPingFang:'PingFang SC', diFontSimSun:'SimSun', diFontSimHei:'SimHei', diFontKaiTi:'KaiTi', diFontFangSong:'FangSong', diFontSourceHanSans:'Source Han Sans SC', diFontSourceHanSerif:'Source Han Serif SC',
  diPickColor:color=>`Pick color ${color}`, diClear:'Clear', diDone:'Done',
  diChangeFallback:'Design change', diSelectHint:'Select an element in the preview', diCollapseDetails:'Hide details', diViewDetails:'View details',
  diChangeGroupEdit:'Edit', diChangeGroupTextEdit:'Text edit', diChangeGroupResize:'Resize', diChangeGroupMove:'Move', diChangeTypeText:'Text',
  diClearChanges:'Clear changes', diNoLocation:'No location info',
  diSecCommon:'Common edits', diText:'Text', diFontSize:'Font size', diFontWeight:'Font weight', diAlign:'Align',
  diOptDefault:'Default', diAlignLeft:'Left', diOptCenter:'Center', diAlignRight:'Right', diAlignJustify:'Justify', diTextColor:'Text color',
  diSecAppearance:'Appearance', diBgColor:'Background', diBorderColor:'Border color', diRadius:'Corner radius', diOpacity:'Opacity', diBgImage:'Background image',
  diSecSize:'Size', diWidth:'Width', diHeight:'Height',
  diSecAdvanced:'Advanced styles', diCollapse:'Collapse', diExpand:'Expand',
  diLineHeight:'Line height', diLetterSpacing:'Letter spacing', diBgSize:'Background size', diBgSizePlaceholder:'cover / contain', diBgPosition:'Background position',
  diRepeat:'Repeat', diRepeatNone:'No repeat', diRepeatX:'Repeat horizontally', diRepeatY:'Repeat vertically',
  diMinWidth:'Min width', diMaxWidth:'Max width', diMinHeight:'Min height', diMaxHeight:'Max height',
  diMarginTop:'Margin top', diMarginRight:'Margin right', diMarginBottom:'Margin bottom', diMarginLeft:'Margin left',
  diPaddingTop:'Padding top', diPaddingRight:'Padding right', diPaddingBottom:'Padding bottom', diPaddingLeft:'Padding left',
  diGap:'Gap', diRowGap:'Row gap', diColumnGap:'Column gap',
  diDisplay:'Display', diDisplayBlock:'Block', diDisplayFlex:'Flex', diDisplayGrid:'Grid', diDisplayInline:'Inline', diDisplayInlineBlock:'Inline-block', diOptHidden:'Hidden',
  diDirection:'Direction', diDirRow:'Row', diDirRowReverse:'Row reverse', diDirColumn:'Column', diDirColumnReverse:'Column reverse',
  diJustify:'Justify content', diOptStart:'Start', diOptEnd:'End', diJustifyBetween:'Space between', diJustifyAround:'Space around',
  diAlignItems:'Align items', diStretch:'Stretch',
  diOverflow:'Overflow', diOptVisible:'Visible', diOverflowClip:'Clip', diOverflowScroll:'Scroll', diOptAuto:'Auto',
  diPosition:'Position', diPosRelative:'Relative', diPosAbsolute:'Absolute', diPosFixed:'Fixed', diPosSticky:'Sticky',
  diTop:'Top', diRight:'Right', diBottom:'Bottom', diLeft:'Left', diZIndex:'Z-index',
  diVisibility:'Visibility', diVisCollapse:'Collapse', diCursor:'Cursor',
  diChangesLog:n=>`Design changes: ${n}`, diEmpty:'empty',
};

dictEn.uiSessionMention = { menuTitle:'Reference a session', menuEmpty:'No matching sessions', dropHint:'Drop to reference this session', chipRemove:name=>`Remove reference ${name}`, cardJump:label=>`Open session: ${label}`, cardUnavailable:'Session deleted', cardDisabled:'Feature off', disabledNotice:'Session mention is turned off; references are not sent with the message' };
dictEn.uiSessionMessage = { from:name=>`From session: ${name}`, fromUnknown:'From another session', jump:name=>`Open session: ${name}`, unavailable:'Session deleted' };

// app-automations scheduled-task tool card (tool-renderers.jsx create card).
dictEn.uiScheduledTaskTool = { listLabel:'list', duplicateNote:'Repeated request: the result above reflects this request key.', created:'Scheduled task created', updated:'Scheduled task updated', deleted:'Scheduled task deleted', deletedNote:'Run history is archived and the task no longer schedules.', pending:'Request submitted; the app has not confirmed the result yet — check the Scheduled Tasks panel', promptLabel:'Prompt', limitSuffix:n=>` · limit ${n}`, nameQuote:n=>`“${n}”`, mismatchNote:'This idempotency key was already processed with a DIFFERENT payload; the fields you just sent were not applied.',updatedName:'Renamed to' };

Object.assign(dictEn.uiAttachments, { uploading:pct=>`Uploading ${pct}%`,  deviceUploadEmpty:name=>`${name} is empty and cannot be attached`, deviceUploadUnavailable:'Uploading from this device is currently unavailable', deviceUploadInvalid:name=>`${name} is not a valid attachment`, deviceUploadFailed:name=>`${name} could not be uploaded. Try again.`, deviceUploadDigestInvalid:'The attachment integrity digest was invalid. Try again', deviceUploadIntegrityMismatch:'The attachment content was corrupted in transit. Upload it again', deviceUploadCacheFull:'Upload buffer is full: a large attachment is still uploading. Wait for it to finish, then retry', deviceParsedTooLarge:'The parsed attachment exceeds the 32 MB remote-desktop cache limit and cannot be added', deviceCacheFull:'Too many attachments are cached on the remote desktop. Remove one, then retry' });

Object.assign(dictEn.uiToolStore, {
  toolNames:{ feishu:'Feishu', wecom:'WeCom', dingtalk:'DingTalk', tmeet:'Tencent Meeting' },
  connectTitle:name=>`Connect ${name}`,
  wecomScanHint:'Scan with the WeCom app', wecomQrAlt:'WeCom sign-in QR code', waitingAuth:'Waiting for authorization…', openInBrowser:'Open in browser',
  connected:'Connected', installed:'Installed', keyRequired:'Key required', localLatency:'Local',
  cancel:'Cancel', ok:'Got it', newChat:'New Chat',
  installHint:'Tool switches are off by default; turn new tools on in the composer tools list to use them', removeHint:'Removed; new conversations will no longer load this tool', firstUseOnlineInstall:'The first connection downloads and verifies the official CLI',
  configTitle:name=>`Configure ${name}`, configConnect:'Connect', configInstall:'Install', configDocDefault:'View setup guide',
  obsidianGuide:{
not_installed:{ title:'Obsidian required', body:'"Obsidian Vault" works together with Obsidian. It is not installed yet—install Obsidian and create a vault to connect.', primary:'Download Obsidian', retry:'I have installed it—check again' },
no_vault:{ title:'No vault yet', body:'Obsidian was detected, but no vault has been created yet. Create a vault in Obsidian, then connect.', primary:null, retry:'I have created one—check again' },
vault_missing:{ title:'Vault folder missing', body:'The previous vault folder could not be found. Reopen it in Obsidian or create a new vault, then connect.', primary:null, retry:'Check again' },
desktopHint:'Install Obsidian on the desktop and create a vault first, then check again here.',
  },
  connectedTool:name=>`${name} connected`, disconnectedTool:name=>`${name} disconnected`,
  connectedQuoted:name=>`${name} connected`, installedQuoted:name=>`${name} installed`, uninstalledQuoted:name=>`${name} uninstalled`,
  validatedToolsDiscovered:tools=>`Validated — tools discovered: ${tools.join(', ')}`,
  connectedBanner:name=>`${name} connected · tool switches are enabled by default; manage them in the composer tools list`,
  connectedBannerIma:'Tencent ima connected · tool switches are off by default; enable it in the composer tools list',
  uploadedSkill:'User-uploaded skill',
  oauthBrowserTimeout:'No browser authorization callback received. Confirm whether authorization finished, or try again later.',
  stoppingAuth:'Stopping the browser authorization wait…', authWaitCancelled:'Stopped waiting for browser authorization; you can authorize again later.', cancelFailed:'Cancel failed—retry available; the authorization wait is still running.',
  oauthConfigError:'OAuth configuration error', oauthNoServerName:name=>`"${name}" does not declare an MCP server name, so authorization cannot start.`,
  connectingTool:name=>`Connecting ${name}`, installingTool:name=>`Installing ${name}`,
  writingMcpConfig:'Writing MCP configuration…', validatingApiKey:'Validating the API key and remote tools…', downloadingDeps:'The first install downloads dependencies—please wait…',
  waitingBrowserAuth:'Waiting for browser authorization to complete.', browserOpenedWaiting:'Browser opened; waiting for authorization…',
  operationFailedWith:e=>`Operation failed: ${e}`,
  importingSkill:'Importing plugin package…', validatingSkillPackage:'Validating and extracting', importFailedWith:e=>`Import failed: ${e}`,
  editDisplayTitle:name=>`Edit display info for "${name}"`, displayNameLabel:'Display name', displayNamePlaceholder:'Leave empty to fall back to the default name',
  displayDescriptionLabel:'Display description', displayDescriptionPlaceholder:'Leave empty to fall back to the default description',
  editDisplayHint:'Only changes how the card looks; the package id and contents are untouched. Single-skill packages sync the description into SKILL.md (clearing restores the original).',
  editDisplaySave:'Save', editDisplaySaved:'Display settings saved',
  uploadSkillPackage:'Upload Plugin Package', dropSkillZipHere:'Drop to import a plugin package (zip) or skill file (.md)', zipTooLarge:mb=>`File exceeds the ${mb}MiB limit`, visibilityLoadFailed:'Failed to load visibility settings. Please retry (saved settings are unchanged).',
  updatedQuoted:name=>`"${name}" updated`, updateSkillTitle:name=>`Update "${name}"`,
  updateSkillOverwriteHint:'This overwrites the skill with the latest store version. Your local changes to it will be lost.',
  notConnectedYet:name=>`"${name}" is not connected yet.`,
  openBrowserFailed:"Couldn't open the browser—please retry",
  mini:{ scan:'Scan pending', install:pct=>`Installing ${pct}%`, extract:pct=>`Extracting ${pct}%`, connecting:'Connecting', title:'Tap to view progress' },
  feishuSteps:[
{ key:'runtime', label:'Prepare runtime', sub:'Use the app-provided Node runtime' },
{ key:'cli', label:'Install connector', sub:'lark-cli · about 40 seconds on first use' },
{ key:'connect', label:'Connect & authorize', sub:'Create app identity' },
{ key:'qr', label:'Scan to sign in', sub:'Scan with the Feishu app' },
  ],
  wecomSteps:[
{ key:'runtime', label:'Prepare runtime', sub:'Use the app-provided Node runtime' },
{ key:'cli', label:'Install connector', sub:'wecom-cli · about 40 seconds on first use' },
{ key:'qr', label:'Scan to sign in', sub:'Scan with the WeCom app' },
  ],
  dingtalkSteps:[
{ key:'runtime', label:'Prepare runtime', sub:'Use the app-provided Node runtime' },
{ key:'cli', label:'Install connector', sub:'dws · about 40 seconds on first use' },
{ key:'qr', label:'Scan to sign in', sub:'Scan with the DingTalk app' },
  ],
  // Connector flow-card failures, keyed by the error code the backend attaches (or the failed step's fallback code).
  connectorErrors:{
    runtime_prepare_failed:'Failed to prepare the connector runtime. Try again.',
    cli_install_failed:'Failed to install the connector. Check your network and try again.',
    auth_start_failed:'Unable to start sign-in. Try again.',
    registration_failed:'App registration was not completed. Reconnect and try again.',
    auth_failed:'Sign-in authorization was not completed. Reconnect and try again.',
    consent_persist_failed:'Authorization completed, but persisting the default-off consent failed. Turn the connector off in the composer tools list, then reconnect.',
    connect_consent_persist_failed:'Authorization completed, but persisting the connector’s enabled state failed. Nothing was exposed — reconnect to try again.',
    connect_consent_commit_incomplete:'Authorization completed, but finalizing the connector’s enabled state failed. It stays enabled, but a concurrent operation could still withdraw it — reconnect to secure it.',
    skills_enable_failed:'Authorization completed, but enabling the skill failed. Try again.',
    cli_data_access_disabled:'Your organization has not enabled CLI data access for DingTalk. Ask your organization admin to enable “Allow members to access their personal data via CLI” in the DingTalk open-platform developer settings, then sign in again.',
    unknown:'Connection failed. Try again later.',
  },
  emptyNoMatch:'No matching tools found', emptyNoInstalled:'No tools installed yet', emptyNoTools:'No tools found',
  emptyNoMatchHint:'Try a different keyword, or check the spelling.', emptyNoInstalledHint:'Install connectors or skills from the store and they will appear here.', emptyNoInstalledHintReadonly:'No tools or skills installed on the desktop yet.',
  emptyNoToolsHint:'Try another search term or check the API documentation.',
  detailInterfaceType:'Interface Type', detailOfficialSupport:'Official support', detailVersion:'Version', detailStableRelease:'Stable release', detailLatency:'Avg Latency', detailGlobalAccel:'Global acceleration',
  aboutTitle:'About',
  oauthOutcome:{
connectedTitle:name=>`Connected to ${name}`, timeoutTitle:name=>`${name} authorization timed out`, cancelledTitle:name=>`${name} authorization cancelled`,
serviceErrorTitle:name=>`${name} authorization service error`, failedTitle:name=>`${name} authorization failed`,
tokenMissing:'The authorization flow returned success, but no OAuth token was detected locally; the tool will not be enabled. Please authorize again.', incomplete:'Authorization incomplete—please reconnect.',
  },
});

Object.assign(dictEn.uiChatView, { memStatusRemembered:'Remembered', memStatusArchived:'Archived', memStatusDeleted:'Deleted', memStatusArchivedNotice:'Memory archived', memStatusDeletedNotice:'Memory deleted' });

Object.assign(dictEn.uiToolStore, { storeData: {
  skills: {
'government-writing': { title:'Official Document Writing', subtitle:'Statutory document types like notices and opinions, with phrasing templates, hierarchical numbering, and self-checks', desc:'Draft standardized party and government official documents (notices, opinions, …): built-in document-type skeletons, a fixed phrasing library, hierarchical numbering, and ledger-style self-checks produce structured official content. Pair with the "Official Document Writing" plugin in the Plugin Center to export GB/T 9704-compliant .docx directly.', latency:'Local' },
pptx: { title:'PPT Generation', subtitle:'Generate editable PowerPoint locally, with theme templates, real charts, and covers', desc:'Generate editable PowerPoint locally: theme templates, real charts, and covers included—enter a topic to quickly produce a structured presentation.', latency:'Local' },
visualizer: { title:'Data Visualization', subtitle:'Chart.js dashboards / chart analysis / HTML visualization', desc:'Turn structured data, table summaries, and business metrics into HTML visualization dashboards that match the Pinvou host experience. Chart.js, accessible canvas, custom legends, and flat colors by default, delivered as .html artifact cards.', latency:'Local' },
'package-author': { title:'Plugin Package Standardization', subtitle:'Standardize skills/MCP/functions into an uploadable plugin package', desc:'Turn scattered skills (SKILL.md), MCP servers, or their combinations into a standard plugin package the Pinvou store can import: add plugin.json, mcp/manifest.json, SKILL.md frontmatter, generate an icon, validate naming and layout, then output a directory or zip.', latency:'Local' },
'skill-author': { title:'Skill Creation', subtitle:'Turn a one-line description into a proper SKILL.md skill', desc:'Turn a user\'s one-line description into a usable skill (SKILL.md directory): generate the name/description/instructions, and validate naming and structure. When a deliverable uploadable package is wanted, it can continue with the "Plugin Package Standardization" rules to add plugin.json and an icon, export a standard package, then ask the user whether to install.', latency:'Local' },
'tencent-docs-skill': { title:'Tencent Docs', subtitle:'Create, edit, and manage online docs / sheets / slides / smart sheets', desc:'Official Tencent Docs MCP skill (v1.0.41 adaptation): pair with the "Tencent Docs MCP" connector in the Plugin Center. Ships the official category routing (smart docs / Word / Excel / PPT / mind maps / flowcharts / smart sheets) and the full tool API reference. The token is written by the connector into this device\'s system credentials.', latency:'Cloud' },
'visual-design': { title:'Visual Design', subtitle:'Design-system-grade webpages / banners / posters / resumes', desc:'Built-in automatic skill: the model loads it on demand to produce webpages, banners, posters, resumes, and more with design-system-grade aesthetics. No installation needed—always available.', version:'Built-in', latency:'Local' },
  },
  categories: { all:'All', collab:'Collaboration', docs:'Docs & Knowledge', dev:'Development', finance:'Financial Data', life:'Daily Life', other:'Other' },
} });

Object.assign(dictEn.uiToolStore, {
  groupByType:'By Type', groupByBusiness:'By Domain',
  typeGroups:{ bundle:'Plugin Bundles', mcp:'MCP', skill:'Skills', cli:'CLI Integrations', api:'API & Webhook', upcoming:'Coming Soon' },
  // Singular per-item badges (store cards, recycle rows); typeGroups stays plural for chips and section headers.
  typeLabels:{ bundle:'Plugin bundle', mcp:'MCP', skill:'Skill', cli:'CLI integration', api:'API & Webhook' },
  // Preset-catalogue interface-type descriptors (the static cards in tool-common.jsx), keyed by the exact data literal.
  catalogTypes:{ 'MCP Server':'MCP', 'Remote MCP':'Remote MCP', 'REST API':'REST API', 'OpenAPI Skill':'OpenAPI Skill', 'Webhook/API':'Webhook/API', 'Action Skill':'Action Skill', 'Skill':'Skill' },
  recycleBin:'Recycle Bin', recycleBinTitle:'Plugin Recycle Bin', recycleBinEmpty:'Recycle bin is empty', recycleBinEmptyHint:'Uploaded plugins you uninstall are moved here; you can restore or permanently delete them.',
  recycleBinLoadFailed:'Failed to load the recycle bin. Please retry.', recycleBinLoading:'Loading recycle bin…', recycledAt:time=>`Recycled at ${time}`,
  recycleRestore:'Restore', recycleRestoreUnavailable:'Package files are missing and cannot be restored', recyclePurge:'Delete Permanently',
  recyclePurgeTitle:name=>`Permanently delete "${name}"?`, recyclePurgeHint:'This cannot be undone. The plugin package files will be permanently removed.',
  recycleRestored:name=>`"${name}" restored`, recycleRestoredCredentials:name=>`"${name}" restored. Its credentials were removed on uninstall—please fill them in again.`, recyclePurged:name=>`"${name}" permanently deleted`,
  recycleExport:'Export', recycleExportUnavailable:'Package files are missing and cannot be exported', recycleExported:name=>`Exported as ${name}`,
  movedToRecycleBinQuoted:name=>`"${name}" uninstalled and moved to the recycle bin`,
  uninstallBusy:'Tasks or pending work may still be active. Finish or pause them, then retry uninstalling the uploaded plugin.',
  uninstallReleaseFailed:'Safe release of plugin runtime resources could not be confirmed. Uninstall was stopped. Retry shortly; if it still fails, exit the app and make sure the plugin processes have exited.',
});

Object.assign(dictEn, {
  remoteKbAddContent:'Add', remoteKbUploadFolder:'Add folders',
  remoteKbDocumentTrashConfirm:'Move “{name}” to trash?', remoteKbDocumentTrashHint:'You can restore it from “Show trash”.', remoteKbDocumentTrashed:'Moved to trash', remoteKbDocumentRestored:'Document restored',
  remoteKbUploadExisting:'Already exists', remoteKbUploadExistingIndexing:'Already exists, processing', remoteKbUploadExistingStillIndexing:'Already exists, still processing', remoteKbUploadExistingFailed:'Already exists, processing failed', remoteKbUploadExistingPartial:'Already exists, partial index',
  remoteKbUploadSuccess:'Uploaded: {count}', remoteKbUploadExistingSummary:'Already exists: {count}', remoteKbUploadPartialSummary:'Partial: {count}', remoteKbUploadProcessingSummary:'Processing: {count}', remoteKbUploadFailedSummary:'Failed: {count}',
  remoteKbFolderSummary:'{count} documents found', remoteKbFolderSkipped:'{count} skipped', remoteKbFolderEmpty:'No supported documents were found in this folder', remoteKbFolderLimitExceeded:'A folder import can contain at most 10,000 documents',
});

// Draft-state working directory selector for normal chat
// (features/chat/ComposerWorkspaceSelector.jsx), mirroring the code-mode
// draft selector copy in uiCodex.
dictEn.uiChatWorkspace = {
        pickFailed:'Directory selection failed',
  defaultWorkspace:'Default workspace', defaultWorkspaceDesc:'Use a Pinvou-managed session directory',
  chooseDirectory:'Choose directory…', chooseDirectoryDesc:'Let the Agent work directly in that directory',
  recentDirectories:'Recent', unknownDirectory:'Unknown directory',
  // One-time confirmation card for the first YOLO switch on a session bound to
  // a working directory (mirrors uiCodex modeYoloConfirm*, but says "working
  // directory" instead of "project directory", hence separate keys).
  yoloConfirmTitle:'Switch to YOLO mode?', yoloConfirmBody:'In this mode the model reads and writes your working directory fully automatically and can run shell commands, without step-by-step approvals.',
  yoloConfirmHint:'Remembered globally once confirmed — you will not be asked again.', yoloConfirmOk:'Confirm', yoloConfirmCancel:'Cancel',
};

// Session "more" menu's workspace viewer (features/projects/SessionWorkspaceDialog.jsx):
// a read-only view of the session's accessible-folder snapshot (§6 keychain;
// roots[0] = the primary folder, i.e. the creation-time cwd). Unbound sessions
// (default workspace / codex temporary) get an honest note, not a fabricated scope.
dictEn.uiSessionWorkspace = {
  title:'View workspace', scope:'Accessible folders', primary:'Primary',
  unknownFolder:'Unknown folder',
  unbound:'No folder bound: using the Pinvou-managed default session directory',
};

dictEn.uiSettingsDetail.memoryLoadFailed = 'Failed to load memory profile. Please try again.';

dictEn.uiSettingsDetail.memorySaveFailed = 'Failed to save memory profile. Please try again.';

dictEn.uiSettingsDetail.memoryDeleteFailed = 'Failed to delete memory. Please try again.';

dictEn.uiSettingsDetail.memorySourceUnavailable = 'Some memory sources are temporarily unavailable. The last successfully loaded content is preserved.';

dictEn.uiSettingsDetail.memoryRuntimeRefreshFailed = 'Memory was saved, but the current session context could not be refreshed.';

dictEn.uiSettingsDetail.memorySnapshotRefreshFailed = 'Memory was loaded, but the overview snapshot could not be refreshed.';

dictEn.uiSettingsDetail.memoryTopicCleanupRequired = 'Memory was updated. The previous topic data will be cleaned up automatically after it is released.';

Object.assign(dictEn.uiSettingsDetail, {
  reasoningEffort:'Thinking depth', reasoningEffortTiers:{ off:'Off', low:'Low', medium:'Medium', high:'High', max:'Max' },
  reasoningProbePending:'Detecting server type…', reasoningProbeUnsupported:'This endpoint does not support thinking-depth control',
  reasoningThinkingAlwaysOn:'This model always thinks and cannot be turned off',
  saving:'Saving', localDetectionTargets:'Detect vLLM, Ollama, LM Studio, and other local servers',
  redetect:'Check again', detect:'Detect', noRunningLocalModel:'No running local model detected', localPortLabel:'Port', localPortPlaceholder:'e.g. 8080', localPortInvalid:'Invalid port: enter a number between 1 and 65535', modelNotLoadedTag:'Not loaded', modelNotLoadedHint:'Not in memory yet; it will load automatically on first use',
  add:'Add', manualLocalModel:'Add a local model manually',
  manualLocalModelDesc:'Enter the API URL and model ID', cloudModels:'Cloud models',
  localModels:'Local models', toolCalling:'Tool calling', apiKeyRequired:'Requires API Key',
  noAuthToggleLabel:'No API key needed', noAuthHint:'For self-hosted gateways or keyless services: requests are sent without an Authorization header, and no API key is required to chat.',
  testBeforeSave:'Test whether the service is available before saving', modelContextWindowPlaceholder:'e.g. 1048576', modelContextWindowHint:'Leave empty for the system default (uncatalogued models fall back to a 128K conservative value). For a newer model, enter its official window, e.g. 1048576 for 1M.',
  addProvider:provider=>`Add ${provider}`, editProvider:provider=>`Edit ${provider}`,
  autoDetectLocalModel:'Automatically detect local models',
  codingPlanTestUnavailable:'This provider endpoint cannot be tested right now, but you can still save the configuration',
  connectionMessages:{ ok:'Connection successful; service available', auth_invalid:'Invalid API Key. Check it and try again', auth_forbidden:'This API Key does not have access', billing:'Account balance is insufficient. Add balance or switch to another model', rate_limited:'Too many requests or insufficient quota. Try again later', redirect:'The endpoint redirected; availability could not be confirmed', request_invalid:'The request format was not accepted. Check the model configuration', timeout:'Connection timed out. Check the network or whether a local service is running', tls_error:'Security certificate verification failed. Check the proxy or network environment', dns_failed:'Could not resolve the service address. Check the network', connection_refused:'Could not connect. Make sure the local model service is running', server_unavailable:'Service is temporarily unavailable. Try again later', endpoint_not_found:'Endpoint unavailable', method_not_allowed:'The endpoint does not support test requests', http_error:'Connection failed. Check the configuration and retry', unknown:'Connection failed. Try again later' },
  catalogSections:{ coding_plan:'Coding Plan', official_api:'Official APIs', aggregator:'Aggregators', custom:'Custom compatible endpoints' },
  providerCatalog:{
    local:{title:'Local Model',desc:'Default model for the local service'}, glm_coding_plan:{title:'Zhipu Coding Plan / GLM Coding Plan',configTitle:'Zhipu Coding Plan',desc:'Dedicated endpoint for coding and agent tasks'},
    tencent_coding_plan:{title:'Tencent Cloud Coding Plan',configTitle:'Tencent Cloud Coding Plan',desc:'Tencent Cloud coding-plan endpoint'},
    tencent_token_plan:{title:'Tencent Cloud Token Plan',configTitle:'Tencent Cloud Token Plan',desc:'Dedicated gateway for Tencent Cloud TokenHub Token Plan subscriptions'},
    kimi_coding_plan:{title:'Kimi Coding Plan',configTitle:'Kimi Coding Plan',desc:'Dedicated endpoint for Kimi coding tasks'},
    deepseek:{title:'DeepSeek',configTitle:'DeepSeek',desc:'Official DeepSeek API'}, kimi:{title:'Kimi China',configTitle:'Kimi',desc:'Official Moonshot API'},
    glm:{title:'Zhipu Open Platform / GLM API',configTitle:'GLM API',desc:'Standard Zhipu Open Platform API'},
    minimax:{title:'MiniMax China',configTitle:'MiniMax',desc:'Official MiniMax API'}, mimo:{title:'MiMo',desc:'Official Xiaomi MiMo API'},
    qwen:{title:'Qwen',desc:'Alibaba Cloud DashScope-compatible API'}, doubao:{title:'Doubao',desc:'Official Volcengine Ark API'},
    glm_coding_plan_global:{title:'Zhipu Coding Plan Global / GLM Coding Plan Global',configTitle:'Zhipu Coding Plan Global',desc:'Dedicated z.ai endpoint for coding and agent tasks'},
    kimi_global:{title:'Kimi Global',configTitle:'Kimi Global',desc:'Moonshot international API'},
    glm_global:{title:'Zhipu GLM API (z.ai)',configTitle:'GLM API (z.ai)',desc:'Zhipu international z.ai API'},
    minimax_global:{title:'MiniMax Global',configTitle:'MiniMax Global',desc:'MiniMax international API (keys are region-locked)'},
    qwen_token_plan:{title:'Qwen Token Plan',configTitle:'Qwen Token Plan',desc:'Dedicated gateway for Alibaba Token Plan subscriptions'},
    qwen_global:{title:'Qwen International',configTitle:'Qwen International',desc:'Alibaba Cloud Model Studio international API'},
    openai:{title:'OpenAI',configTitle:'OpenAI',desc:'Official OpenAI API'},
    anthropic:{title:'Anthropic Claude',configTitle:'Anthropic Claude',desc:'Official Anthropic API (native Messages protocol)'},
    gemini:{title:'Google Gemini',configTitle:'Google Gemini',desc:'Gemini API (OpenAI-compatible endpoint)'},
    xai:{title:'xAI Grok',configTitle:'xAI Grok',desc:'Official xAI API'},
    volcengine_coding_plan:{title:'Volcengine Ark Coding Plan',configTitle:'Volcengine Ark Coding Plan',desc:'Dedicated endpoint for the Volcengine Ark coding plan'},
    qwen_coding_plan:{title:'Qwen Coding Plan',configTitle:'Qwen Coding Plan',desc:'Dedicated Alibaba Model Studio Coding Plan endpoint'},
    openrouter:{title:'OpenRouter',configTitle:'OpenRouter',desc:'Official OpenRouter aggregator API'},
    siliconflow:{title:'SiliconFlow China',configTitle:'SiliconFlow',desc:'Official SiliconFlow China API'},
    siliconflow_global:{title:'SiliconFlow Global',configTitle:'SiliconFlow Global',desc:'SiliconFlow international API (keys are region-locked)'},
    mistral:{title:'Mistral AI',configTitle:'Mistral AI',desc:'Official Mistral API (European flagship vendor)'},
    meta:{title:'Meta Model API (Muse Spark)',configTitle:'Meta Model API',desc:'Official Meta model API'},
    together:{title:'Together AI',configTitle:'Together AI',desc:'Together AI open-model hosting platform'},
    groq:{title:'Groq',configTitle:'Groq',desc:'Groq ultra-low-latency inference platform'},
    openai_compatible:{title:'OpenAI Compatible',desc:'Custom OpenAI-compatible endpoint'},
    openai_responses:{title:'OpenAI Responses Compatible',desc:'Custom OpenAI Responses-compatible endpoint'},
  },
  imageCapability:'Image input', imageCapabilityEnabled:'Supports images', imageCapabilityDisabled:'No image support', imageCapabilityPinvou:'Handled automatically',
  visionModel:'Vision model', visionModelNone:'None', visionModelDesc:'Used to analyze images when the current model cannot see them',
  imagePrivacyDesc:'With cloud models, images are sent to the model provider you selected; with local models, images never leave this device.',
  imageCapabilityTest:'Test image input', imageCapabilityTestHint:'Send a solid-color test image to check whether the model can see images. This calls the model and may incur charges',
  imageCapabilityTestSupported:'Supports images', imageCapabilityTestUnsupported:'No image recognition',
  imageCapabilityTestUnverified:'Failed to recognize the image; reason unknown',
  imageCapabilityTestError:'Test failed. Check the connection and API Key first',
  imageCapabilityTestReply:summary=>`Model reply: ${summary}`,
  imageCapabilityTestEnableHint:'You can set image input to “Supports images” above',
  imageCapabilitySaveFailed:error=>`Save failed: ${error}`,
  visionModelProbing:'Testing image input…',
  visionModelProbeError:summary=>`This model failed the image recognition probe and cannot be used as a vision model. Check its configuration and retry${summary ? `: ${summary}` : ''}`,
});

Object.assign(dictEn.uiAttachments, {
  imageUnsupported:'The current model does not support images. Switch to an image-capable model, or configure a vision model in model settings.',
  imageUnknown:'Image input capability of the current model is unknown. If it supports images, set image input to “Supports images” in model settings; you can also configure a vision model.',
  imageCloudUpload:'Images will be sent to the model provider you selected along with your message.',
  imageCloudUploadVision:'Images will be sent to the vision model provider you configured for analysis.',
});

Object.assign(dictEn.uiSettingsDetail.modelDescriptions, {

  'Coding Plan 自动模型':'Coding Plan automatic model',
  '自动模型，智能路由':'Automatic model with smart routing',
  'Hy 套餐专属模型':'Exclusive to the Hy plan',
  'K3 长上下文模型':'K3 long-context model',
  'K3 256K 上下文，价格更低':'K3 with 256K context at a lower price',
  '上代 Opus，兼容保留':'Previous-generation Opus, kept for compatibility',
  '官方将于 2026-11-18 下线':'Will be retired on 2026-11-18',
  '高速款，官方将于 2026-11-18 下线':'High-speed tier, retires on 2026-11-18',
  '官方已转 Legacy，2026-11-18 下线':'Officially legacy; retires on 2026-11-18',
  '官方已转 Legacy，高速款 2026-11-18 下线':'Officially legacy; high-speed tier retires on 2026-11-18',
  '最新旗舰':'Latest flagship', '上代旗舰推理':'Previous-generation flagship reasoning',
  '均衡性价比':'Balanced and cost-effective', '快速高性价比':'Fast and cost-effective',
  '快速高性价比，夜间同样四折（个人版）':'Fast and cost-effective, also 40% credit cost at night (personal plan)',
  '旗舰推理与编码':'Flagship reasoning and coding', '均衡智能与成本':'Balanced intelligence and cost',
  '低成本高并发':'Low cost, high volume', '上代旗舰':'Previous-generation flagship',
  '快速经济':'Fast and economical',
  '最新 Flash，均衡高性价比':'Latest Flash, balanced and cost-effective',
  '上代旗舰推理（预览）':'Previous-generation flagship reasoning (preview)',
  '最新旗舰，复杂编码与推理':'Latest flagship, complex coding and reasoning',
  // Model catalog entries (src/features/settings/model-catalog.js items[].desc)
  '旗舰编码模型，全套餐支持':'Flagship coding model, all plans', '原生多模态编码模型，额度三倍':'Native multimodal coding model, 3x quota',
  '极速多模态，200 tokens/s':'Fast multimodal, 200 tokens/s',
  '历史模型，请求自动切换至 GLM-5.3':'Legacy model, requests auto-switch to GLM-5.3', '历史模型，自动切换至 GLM-5.3-Flash':'Legacy model, auto-switch to GLM-5.3-Flash',
  '历史模型，请求自动路由至 GLM-5.3':'Legacy model, requests auto-route to GLM-5.3', '历史模型，自动路由至 GLM-5.3-Flash':'Legacy model, auto-routes to GLM-5.3-Flash',
  'V4.1-Flash 原厂直供':'V4.1-Flash, first-party direct supply', '官方更多模型档':'Official "more models" tier',
  'MiMo 全模态轻量款':'MiMo omni-modal lightweight tier',
  '多模态高性价比':'Multimodal and cost-effective', '最新多模态高性价比':'Latest multimodal, cost-effective',
  'Kimi 最新旗舰':'Latest Kimi flagship', 'Kimi 编码模型':'Kimi coding model', 'MiniMax 最新旗舰':'Latest MiniMax flagship',
  'V4.1-Flash 主力，1M 上下文，支持图片输入':'V4.1-Flash mainline, 1M context, image input', '在售；官方确认 2026-09-14 后继续提供且计费不变':'On sale; officially continues past 2026-09-14 with billing unchanged',
  '最新旗舰，强制思考':'Latest flagship, thinking always on', '旗舰模型，1M 上下文多模态':'Flagship model, 1M context, multimodal',
  '最新旗舰，1M 上下文':'Latest flagship, 1M context',
  'Hy4 预览':'Hy4 preview',
  'Hy4 套餐模型':'Hy4 plan model',
  '上代旗舰推理（纯文本）':'Previous-generation flagship reasoning (text-only)', '上代快速款':'Previous-generation fast model',
  '正式旗舰，夜间 22:00-08:00 四折（个人版）':'GA flagship, 40% credit cost 22:00-08:00 (personal plan)',
  '轻量兼容款，支持图像输入':'Lightweight compatibility option, image input',
  '最新推荐，统一模型 ID 自动升级':'Latest recommended, auto-updating under one Model ID', '低成本低时延，效果比肩 2-1-pro':'Low cost, low latency, near 2-1-pro quality',
  '编程特化（预览），官方即将下线':'Coding-specialized (preview); retiring soon per official docs', '稳定通用，官方即将下线':'Stable general-purpose model; retiring soon per official docs', '最强旗舰':'Strongest flagship',
  '近 Astra 旗舰，编码与 Agent（默认）':'Near-Astra flagship for coding and agents (default)',
  '上代均衡旗舰':'Previous balanced flagship',
  '低价高效':'Low-cost and efficient',
  'GPT-5.6 家族旗舰，推理与编码':'GPT-5.6 family flagship, reasoning and coding',
  '最强旗舰，高难推理与长程 Agent':'Strongest flagship, hard reasoning and long-running agents',
  '新一代 Opus，对标 Fable 5.1，较 Opus 5 降本 40%':'Newest-generation Opus: at Fable 5.1 level, 40% cheaper than Opus 5',
  '新均衡款，较 Sonnet 5 快 30%+，至多省 30%':'New balanced tier: 30%+ faster than Sonnet 5, up to 30% cheaper',
  '上代旗舰，兼容保留':'Previous-generation flagship, kept for compatibility',
  '上代均衡款，兼容保留':'Previous balanced tier, kept for compatibility',
  '最新小旗舰，100K 以下请求较 4.5 降价 90%':'Latest small flagship: 90% below Haiku 4.5 for requests up to 100K tokens',
  '上代快档，200K 上下文，Azure 端 2026-11-15 下线':'Previous-generation fast tier, 200K context; retires on Azure on 2026-11-15',
  '已弃用，请求自动路由至 3.6-flash':'Deprecated; requests auto-route to 3.6-flash',
  // 2026-11-03 refresh: K3.1 Pro / K2 sunset / GA renames / new vendor groups.
  '最新旗舰，原生视觉，1M 上下文':'Latest flagship, native vision, 1M context',
  '最新旗舰高速款':'Latest flagship high-speed tier',
  '上代旗舰（当前默认），1M 上下文':'Previous-generation flagship (current default), 1M context',
  '代码场景；K2 系列已停新用户，官方拟 2026 年 12 月底下线':'Coding tasks; the K2 series closed to new users, slated to go offline end of December 2026',
  '高速代码场景；K2 系列拟 2026 年 12 月底下线':'High-speed coding tasks; the K2 series is slated to go offline end of December 2026',
  '稳定可用；K2 系列拟 2026 年 12 月底下线':'Stable release; the K2 series is slated to go offline end of December 2026',
  'K2.8 Preview，最高 1M':'K2.8 Preview, up to 1M',
  'K2.7 Code 高速款，256K':'K2.7 Code high-speed tier, 256K',
  'Kimi 编码模型（官方推荐档）':'Kimi coding model (officially recommended tier)',
  'GA 新旗舰（2026-10-19），高效多模态':'GA flagship (2026-10-19), efficient multimodal',
  '通用能力，官方将于 2026-11-17 下线':'General-purpose; retires on 2026-11-17',
  '经济款，生成略慢':'Economy tier, slightly slower generation',
  '快速响应（1017 快照）':'Fast responses (1017 snapshot)',
  '快速响应，原厂升级 1017 快照':'Fast responses, upgraded in place to the 1017 snapshot',
  '高能力模型（Pro 档）':'High-capability model (Pro tier)',
  '上代旗舰（Pro 档）':'Previous-generation flagship (Pro tier)',
  '6.1 高效款，视觉推理与计算机操作':'GPT-6.1 efficient tier, visual reasoning and computer use',
  '6.1 高效款':'GPT-6.1 efficient tier',
  '6.1 均衡旗舰':'GPT-6.1 balanced flagship',
  '已弃用，自动路由至 3.8-flash；Vertex 端 2027-01-28 下线':'Deprecated; auto-routes to 3.8-flash; retires on Vertex on 2027-01-28',
  '上代稳定 Flash；Vertex 端 2026-11-19 下线':'Previous-generation stable Flash; retires on Vertex on 2026-11-19',
  '编码特化模型':'Coding-specialized model',
  '轻量款，支持图像理解':'Lightweight tier with image understanding',
  '当前默认，1M 上下文多模态':'Current default, 1M context, multimodal',
  '上一代，仍在服务':'Previous generation, still served',
  'MiniMax GA 新旗舰':'MiniMax GA flagship',
  'MiniMax 上代旗舰':'MiniMax previous-generation flagship',
  'Claude 新一代 Opus（注意点号拼写）':'Newest-generation Claude Opus (note the dotted spelling)',
  'Gemini 最新旗舰':'Latest Gemini flagship',
  '腾讯 Hy4 预览':'Tencent Hy4 preview',
  'StepFun 预览旗舰':'StepFun preview flagship',
  '通义旗舰托管版':'Hosted Qwen flagship',
  '多模态中坚款，已弃用':'Multimodal workhorse, deprecated',
  '旗舰推理，已弃用':'Flagship reasoning, deprecated',
  'Kimi 上代旗舰':'Kimi previous-generation flagship',
  'Kimi K3.1 旗舰（套餐页 1M 名单）':'Kimi K3.1 flagship (on the plan 1M-context list)',
  'Kimi 旗舰，1M 上下文':'Kimi flagship, 1M context',
  'GLM 旗舰':'GLM flagship',
  'GLM 高速款':'GLM high-speed tier',
  '通义 1M 托管版':'Hosted Qwen, 1M context',
  '高能力模型，1M 上下文':'High-capability model, 1M context',
  '高速款，1M 上下文':'High-speed tier, 1M context',
  '最强旗舰，Agent 与计算机操作':'Strongest flagship for agents and computer use',
  '上一代版本':'Previous version',
  '开放权重推理模型':'Open-weight reasoning model',
  '开放权重轻量推理':'Open-weight lightweight reasoning',
  'Llama 旗舰档（企业套餐）':'Llama flagship tier (Enterprise plan)',
  '极速轻量档（企业套餐）':'Ultra-fast lightweight tier (Enterprise plan)',
  '旗舰，编码与 Agent 默认推荐':'Flagship, default pick for coding and agents', '上代旗舰，编码与 Agent':'Previous-generation flagship, coding and agents',
  '4.20 推理，1M 上下文':'4.20 reasoning, 1M context', '4.20 非推理，1M 上下文':'4.20 non-reasoning, 1M context',
  '快速可靠，强工具调用':'Fast and reliable, strong tool calling', '代码 Agent，256K 上下文':'Coding agent, 256K context',
  '全模态，低成本':'Full-modal, low cost', '旗舰效果，极速输出':'Flagship quality, ultra-fast output',
});

dictEn.uiSettingsDetail.customCodingPlanDesc = 'Enter a Coding Plan model ID manually';
dictEn.uiSettingsDetail.customTokenPlanDesc = 'Enter a Token Plan model ID manually';
dictEn.uiSettingsDetail.modelAlias = 'Alias';
dictEn.uiSettingsDetail.modelAliasPlaceholder = 'Optional, e.g. Daily assistant';

dictEn.uiSettingsDetail.customModelTitles = {
  glm:'Custom GLM model', qwen:'Custom Qwen model',
  openai_compatible:'Custom compatible model', openai_responses:'Custom Responses model', glm_coding_plan:'Custom GLM Coding Plan model',
  tencent_coding_plan:'Custom Tencent Cloud Coding Plan model', tencent_token_plan:'Custom Tencent Cloud Token Plan model', kimi_coding_plan:'Custom Kimi Coding Plan model',
  volcengine_coding_plan:'Custom Volcengine Ark Coding Plan model', qwen_coding_plan:'Custom Qwen Coding Plan model',
  openrouter:'Custom OpenRouter model', siliconflow:'Custom SiliconFlow model', siliconflow_global:'Custom SiliconFlow model',
  mistral:'Custom Mistral model', meta:'Custom Meta model', together:'Custom Together model', groq:'Custom Groq model',
};

// features/chat background task indicator entries (uiChat exists, merge instead of overwrite)
Object.assign(dictEn.uiChat, {
  bgTasks: 'Background Tasks',
  bgTasksRunning: n => `${n} background task${n === 1 ? '' : 's'} running`,
});
// restored: baseline catalog descriptions (referenced by the model catalog data)
Object.assign(dictEn.uiSettingsDetail.modelDescriptions, { '本地服务默认模型': 'Default model for the local service', '高能力模型': 'High-capability model', '快速响应': 'Fast responses', '代码场景': 'Coding tasks', '高性价比': 'Cost-effective', '通用能力': 'General-purpose', '兼容保留': 'Compatibility option', '轻量模型': 'Lightweight model'
});

// Endpoint model auto-discovery (spec §2.6/§2.9): fetch button + candidate
// panel, max output field, and the one-shot filled-from-endpoint notice;
// ACP-line keys ride the uiAcpProviders cluster.
Object.assign(dictEn.uiSettingsDetail, {
  fetchModelList:'Fetch model list', fetchingModelList:'Fetching model list…',
  modelListTitle:'Models at this endpoint', modelListClose:'Close', modelListFilterPlaceholder:'Filter model IDs…',
  addModelRow:'Add', addAllModels:'Add all',
  addAllConfirm:n=>`Add ${n} model${n === 1 ? '' : 's'}? Entries already saved with the same model ID and service URL are skipped automatically. Continue?`,
  addAllTruncated:n=>`Long list — only the first ${n} models will be added.`,
  addedCount:n=>`Added ${n} model${n === 1 ? '' : 's'}`,
  noModelsFound:'The endpoint returned no models',
  authRequiredHint:'The endpoint requires valid credentials (401/403). Enter an API Key and retry',
  unsupportedHint:'This endpoint does not expose a model list',
  modelMaxOutput:'Max output', modelMaxOutputPlaceholder:'e.g. 32768',
  modelMaxOutputHint:'Leave empty to declare automatically from the context tier; values beyond the process budget are clamped down.',
  factSourceEndpoint:'endpoint', factSourceCatalog:'catalog',
  filledFromEndpoint:'Filled from the endpoint probe',
  modelAlreadySaved:'Saved',
  fetchUnavailable:'This build cannot fetch model lists yet',
  modelListFilterEmpty:'No models match this filter',
  modelListTruncated:'Endpoint response or context lookups stopped early; results may be incomplete',
  modelListMoreCount:n=>`…and ${n} more — refine the filter`,
  modelListMoreCountPlain:n=>`…and ${n} more`,
});
Object.assign(dictEn.uiAcpProviders, {
  fetchModels:'Fetch models', fetchingModels:'Fetching models…',
  fetchUnavailable:'This build cannot fetch model lists yet',
});

Object.assign(dictEn.uiChat, {
  modelRecoveryWaiting: 'Model service rate limited, {attempt}/{max} attempts. Next attempt: {time}. Use Stop to cancel waiting.',
  modelRecoveryChildWaiting: 'Model service rate limited, {attempt}/{max} attempts. Next attempt: {time}. Waiting for recovery.',
  modelRecoveryInterrupted: 'Automatic rate-limit recovery ended after {attempt}/{max} attempts. Reported retry time is {time}.',
  modelRecoveryUnknownTime: 'unknown',
});

Object.assign(dictEn.uiChat, { modelRecoveryAgent: 'Subtask {agent}: ' });

Object.assign(dictEn.uiChat, { modelRecoveryChildStopped: 'Rate-limit waiting ended.', modelRecoveryCancelled: 'Rate-limit waiting cancelled.', modelRecoveryStopped: 'Rate-limit waiting ended. See this turn’s result.' });

// 2026-12-01 closed-align merge: A-only keys adopted after closed-domain strip (this file).
Object.assign(dictEn, { steerFailedLost: "Interrupt failed (turn interrupted); the message was not delivered and could not be restored — send it again", restoreArchived: "Restore to list", kbOutSearch: "Search outputs", cpu: "CPU", cpuUnavail: "CPU info unavailable", used: "Used", total: "Total", swap: "Swap Space", vllm: "Inference Engine", kv: "KV Hit Rate", tokTotal: "Total Tokens · gen/prompt", normal: "Normal", appearance: "Appearance & Language", lang: "Language", theme: "Theme", themeDesc: "Choose your color style", notifications: "Notifications", taskCompletedNotif: "Task completion alert", searchSource: "Search Source", searchKey: "API Key", modelPreset: "Model Source", modelMaxOutput: "Max Output (tokens)", credEnvOverride: "Env override", credUnavailable: "Credential unavailable", credConfigured: "Configured", credNotConfigured: "Not configured", vllmDetectFound: n => `${n} available instance${n === 1 ? '' : 's'} found`, vllmDetectNone: "No local model service found", vllmDetectError: e => `Detection failed: ${e}`, vllmDetectOffline: "Offline", vllmDetectReady: "Ready", vllmDetectBusy: "Busy", vllmDetectMismatch: "Mismatch", vllmDetectedModel: "Model", vllmDetectedContext: "Context", vllmDetectHint: "Checks only common vLLM, Ollama, and LM Studio ports on 127.0.0.1 / localhost. Remember to save after picking a candidate.", addModel: "＋ Add Model", editModel: "Edit", modelEnvLocked: f => `Locked by env vars: ${f}; settings won't apply`, versionUpdate: "Version & Update", feedbackTitle: "Help & Feedback", feedbackOpen: "Send feedback", cpTarget: "Equip Target", cpEquip: "Equip", cpFieldDesc: "One-line description", voiceTaskSent: "Voice task sent", voiceStructuredPostprocessing: "Structuring voice text…", voiceEditPreviewReady: "Voice edit ready to review", voiceEditNoChange: "Voice edit made no changes", composerMode: "Skill", apMdExternalReloadFailed: "Reading the file failed; the external update was not loaded. Current content and unsaved edits are untouched.", apMdReloadRetry: "Retry" });
Object.assign(dictEn.uiSettingsDetail, { modelSwitchFailed: "Could not switch models. Try again.", modelDeleteFailed: "Failed to delete model" });
Object.assign(dictEn.artifactPreview, { artifactTooLarge: "This artifact is too large to preview over remote control. Open the saved copy instead.", artifactPreviewTooLarge: "The rendered preview exceeds the remote-control response limit. Open the saved copy instead.", artifactEditTooLarge: "This markdown is too large to edit over remote control. Open the saved copy instead.", artifactEditTooLargeSave: "This markdown exceeds the save size limit. Open the saved copy instead.", artifactReadFailed: "The artifact could not be read on the desktop." });


