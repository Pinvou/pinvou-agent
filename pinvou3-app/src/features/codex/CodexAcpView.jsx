import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { isImeComposing } from '../../shared/ime-guard.mjs';
import { useAutoResizeTextarea } from '../../hooks/useAutoResizeTextarea.js';
import {
  Brain, Check, ChevronDown, FileText, FolderOpen, GitBranch, MessageSquare, Monitor, Paperclip,
  RefreshCw, Send, Sparkles, StopCircle, Upload, User,
} from '../../components/icons.jsx';
import { AcpAgentLogo } from './AcpAgentLogo.jsx';
import { CodexWorkspacePanel } from './CodexWorkspacePanel.jsx';
import { SubagentTranscriptPanel } from '../multiagent/SubagentTranscriptPanel.jsx';
import { AuxChatPanel } from '../aux-chat/AuxChatPanel.jsx';
import { AuxQuoteSelection } from '../aux-chat/AuxQuoteSelection.jsx';
import { ViewErrorBoundary } from '../../shared/ViewErrorBoundary.jsx';
import { RunningAgentsOverlay } from '../multiagent/RunningAgentsOverlay.jsx';
import {
  refreshAcpAgentCatalog,
  startSerialStatusPolling,
  useAcpAgentStatus,
} from './runtimeStatus.js';
import {
  classifyAcpServiceFailure,
  isAcpAuthenticationFailure,
  latestAgentRuntimeNotice,
} from './runtimeNoticeState.js';
import {
  AgentRuntimeNotice,
  AgentServiceFailureNotice,
  RuntimeNotice,
  runtimeSourceLabel,
} from './AcpRuntimeNotices.jsx';
import { acpErrorMessage } from './acpErrors.js';
import {
  cancelPendingAcpAttachments,
  isPendingAcpAttachment,
  runAcpAttachmentTask,
} from './acp-attachment-lifecycle.js';
import {
  createAcpSessionOperationTracker,
  removeAcpDraftItems,
  transferAcpDraftItems,
} from './acp-session-operation.js';
import { ComposerPopover, useOutsidePointerClose } from '../../components/ComposerPopover.jsx';
import {
  appendAcpEvent,
  buildElicitationContent,
  createAcpEventSeqTracker,
  createAcpGapResyncScheduler,
  mergeAcpTimelineSnapshot,
  updateAcpAttachmentDraft,
  resolveAcpSessionControls,
} from './acp-state.js';
import { createAcpTimelineProjector } from './acp-timeline-projector.js';
import { timelineDisplayError } from '../conversation/deepseek-conversation.js';
import {
  applyNativeChatEvent,
  appendLocalUserMessage,
  appendNativeSystemItem,
  clearNativeLaneAuthoritativeReload,
  createNativeLane,
  loadNativeSessionLaneSnapshot,
  markNativeLaneAuthoritativeReload,
  nativeModelServiceContext,
  projectNativeLane,
  replayNativePendingApprovals,
  removeLocalUserMessage,
} from './code-native-lane.js';
import {
  CODE_MODE_FALLBACK,
  nativeModeFallback,
  needsYoloConfirmation,
  resolveNativeModeValue,
} from './code-permission-state.js';
import { classifySwitchFailure } from './mode-switch-receipt.js';
import {
  canApplyNativeControlsRefresh,
  claimNativeControlsRefreshId,
  finalizePreparedSessionCreation,
  resolveNativeModelId,
} from './native-session-handoff.js';
import {
  checkpointRefreshKey,
  reloadSessionAfterRewind,
  rewindEntriesByTurnId,
  rewindNoticeText,
  rewindUndoAvailable,
  useSessionCheckpoints,
} from './checkpoints.js';
import {
  RewindChip,
  RewindConfirmDialog,
  RewindUndoChip,
  RewindUndoConfirmDialog,
} from './RewindChip.jsx';
import { ModalShell } from '../../components/ModalShell.jsx';
import {
  ConversationMarkdown,
  ConversationStatusBadge,
  ConversationTimeline,
  LiveConversationActivityIndicator,
} from '../conversation/ConversationTimeline.jsx';
import { shouldVirtualizeConversationTurns } from '../conversation/conversation-virtualization.js';
import {
  transitionConversationScrollState,
  useConversationBottomFollower,
} from '../conversation/conversation-scroll.js';
import { ComposerModelSelector, ComposerToolMenu } from '../settings/composer-shared.jsx';
import {
  COMPOSER_ICON_BUTTON_CLASS,
  ComposerKbSelector,
  ComposerModeChip,
} from '../chat/composer-controls.jsx';
import {
  VoiceComposerButton,
  VoiceEditPreview,
  VoiceComposerPillLayer,
  VoiceComposerStatus,
} from '../voice-composer/VoiceComposerControls.jsx';
import {
  isVoiceActive,
  isVoiceBusy,
  normalizeVoiceMode,
} from '../voice-composer/voice-ui-policy.mjs';
import { useComposerVoiceInput } from '../voice-composer/useComposerVoiceInput.js';
import { visibleUserModels } from '../../shared/model-options.js';
import { formatCompactCount } from '../../shared/format-number.js';
import { pathBasename } from '../../shared/path-utils.js';
import { selectorMainLabel } from '../settings/model-catalog.js';
import {
  captureConversationScrollPosition,
  isFetchTool,
  isSearchTool,
  restoreConversationScrollPosition,
} from '../conversation/conversation-model.js';
import { QuestionChoiceCard } from '../conversation/QuestionChoiceCard.jsx';
import { hasRichTextSelection } from '../conversation/rich-text-selection.js';
import { buildUserInputAnswers, normalizeElicitationQuestions, normalizeUserInputQuestions } from '../../shared/user-input-shared.js';
import {
  PlanLayer,
  ToolCard,
  cardBoxCls,
} from '../tools/tool-renderers.jsx';
import { cardBtnCls } from '../../shared/card-buttons.mjs';
import { YoloConfirmCard } from '../../shared/yolo-confirm-card.jsx';
import { notifyChatRoundCommitted } from '../tools/tool-events.js';
import { AttachmentChips } from '../attachments/AttachmentChips.jsx';
import { formatAttachmentLimitError } from '../attachments/attachment-limit-errors.js';
import {
  collectClipboardImages,
  pasteEventNeedsClipboardFallback,
  pasteImageClipboardFallbackAvailable,
  readPasteImageAsBytes,
} from '../attachments/paste-image.js';
import { ComposerAttachmentDropOverlay } from '../attachments/ComposerAttachmentDropOverlay.jsx';
import { HomeModeSwitcher } from '../conversation/HomeModeSwitcher.jsx';
import { bridge } from '../../hooks/useBridge.js';
import { describeKeychain, workspaceNoticeTone } from '../projects/workspacePickerState.js';
import { interpretFolderEnsureOutcomes } from '../projects/folderEnsure.js';
import { consumePickerRequest } from './picker-request.js';
import {
  invokeTauri,
  listenTauri,
  openTauriDialog,
} from '../../platform/tauri/client.js';
import {
  cancelAcpSession,
  checkoutAcpWorkspaceBranch,
  createAcpSession,
  discardAcpAttachment,
  getAcpSessionInfo,
  ingestAcpAttachmentPath,
  loadAcpPendingElicitations,
  loadAcpPendingPermissions,
  loadAcpTimeline,
  listAcpSessions,
  listAcpWorkspaceBranches,
  openAcpExternalUrl,
  pickAcpWorkspace,
  respondAcpElicitation,
  respondAcpPermission,
  setAcpConfigOption,
  setAcpMode,
  setAcpModel,
  submitAcpPrompt,
  uploadAcpDeviceAttachment,
  alignAcpSession,
  ensureFolderProjects,
} from './acpClient.js';
import { WorkspaceKeychainChip } from '../projects/WorkspaceKeychainChip.jsx';
import { resolveSessionProjectId } from '../projects/projectGrouping.js';
import { can, canInvoke, isWeb, onPlatformConnectionChange } from '../../shared/platform.js';
import {
  forgetWorkspace,
  loadRecentWorkspaces,
  rememberWorkspace,
  workspaceName,
} from '../../shared/workspace-recents.js';
const invoke = invokeTauri;
const DRAFT_ATTACHMENT_KEY = '__codex_draft__';

// 草稿配置快照缓存已抽到 ./acp-draft-controls.js（供设置页共用，避免与
// SettingsView 的循环引用）。
import {
  consumeAcpModelsProbePending,
  loadDraftControlsCache,
  rememberDraftControls,
} from './acp-draft-controls.js';
const AGENT_SELECTION_KEY = 'pinvou_codex_agent_selection';
// Constant collection used only for membership checks: Set.has replaces array .includes (biome prefer-set-has).
const CODE_AGENT_IDS = new Set(['pinvou', 'codex', 'claude', 'kimi']);
// Stable empty turns for the draft empty state: an inline [] would invalidate any useMemo depending on its reference on every render.
/** @type {{ id: string, status: string }[]} */
const EMPTY_CONVERSATION_TURNS = [];
// Same idea: the sessions default must be a stable reference; an inline [] is a fresh array on every render.
const EMPTY_SESSIONS = [];

// 分支显示/切换 pill：会话 header 与草稿 header（已选项目目录、未开会话）共用。
// 非 git 工作区或 detached HEAD（current 为空）时隐藏；web 端由调用方不渲染。
function BranchSelector({ copy, branches, disabled, busy, menuOpen, onToggle, onSelect, triggerRef, panelRef }) {
  if (!branches?.git || !branches.current) return null;
  return (
    <div className="relative shrink-0">
      <button
        type="button"
        ref={triggerRef}
        data-testid="codex-branch-selector"
        onClick={onToggle}
        disabled={disabled}
        className="h-8 max-w-[200px] px-2.5 rounded-lg inline-flex items-center gap-1.5 text-[13px] font-medium bg-blue-500/10 text-blue-600 dark:text-blue-300 hover:bg-blue-500/20 dark:hover:bg-blue-400/20 disabled:opacity-50"
        title={busy ? copy.branchSwitchBusyError : copy.branchTooltip}
      >
        <GitBranch size={13} className="shrink-0" />
        <span className="truncate">{branches.current}</span>
        <ChevronDown size={12} className="shrink-0" />
      </button>
      {menuOpen && (
        <div ref={panelRef} className="absolute z-40 top-9 right-0 w-[240px] max-w-[calc(100vw-32px)] rounded-2xl border border-black/[0.08] dark:border-white/10 bg-white/95 dark:bg-[#202124]/95 backdrop-blur-xl shadow-xl p-2">
          <div className="px-3 pb-1 text-[10px] uppercase tracking-wider text-gray-400">{copy.branches}</div>
          <div className="max-h-64 overflow-y-auto custom-scrollbar">
            {branches.branches.map(name => (
              <button
                key={name}
                type="button"
                title={name}
                onClick={() => onSelect(name)}
                className="w-full rounded-lg px-3 py-2 flex items-center gap-2 text-left hover:bg-black/[0.04] dark:hover:bg-white/[0.06]"
              >
                <GitBranch size={13} className={`shrink-0 ${name === branches.current ? 'text-blue-500' : 'text-gray-400'}`} />
                <span className={`truncate text-[13px] ${name === branches.current ? 'font-semibold text-blue-600 dark:text-blue-300' : ''}`}>{name}</span>
                {name === branches.current && <Check size={13} className="ml-auto shrink-0 text-blue-500" />}
              </button>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}

// 工作区面板开关 pill：会话 header 与草稿 header（已选项目目录、未开会话）共用，
// 标记/类名完全一致；差异仅两处——草稿 header 保留 codex-workspace-toggle 测试
// 锚点（testId），变更计数徽标只出现在会话 header（changeCount 传 undefined 即
// 不渲染徽标，与原草稿 header 的静态标记一致）。
function WorkspacePanelToggle({ testId, active, changeCount, onToggle, copy }) {
  return (
    <button
      type="button"
      data-testid={testId}
      onClick={onToggle}
      className={`h-8 px-2.5 rounded-lg inline-flex items-center gap-1.5 text-[11px] transition-colors ${
        active
          ? 'bg-blue-500/10 text-blue-600 dark:text-blue-300'
          : 'text-gray-500 dark:text-gray-400 hover:bg-black/[0.04] dark:hover:bg-white/[0.06]'
      }`}
      title={copy.workspaceTitle}
    >
      <FolderOpen size={14} />
      <span>{copy.workspace}</span>
      {changeCount > 0 && (
        <span className="min-w-4 h-4 px-1 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-300 inline-flex items-center justify-center text-[9px] font-medium">
          {changeCount > 99 ? '99+' : changeCount}
        </span>
      )}
    </button>
  );
}

// Branch-switch dialog shell: same pattern as RewindConfirmDialog / the shared
// YoloConfirmCard — portal to <body> (the composer container's backdrop-blur
// becomes the containing block for fixed descendants), focus capture/restore,
// Escape to close (disabled while busy). The backdrop is a button disabled
// along with busy: while a switch is in flight, clicking the blank area must
// not hide the dialog into the background. Mounted only while the dialog is
// open (conditional rendering at the call site).
function BranchDialogShell({ copy, busy, testid, labelledBy, initialFocusRef, onCancel, children }) {
  return (
    <ModalShell
      testid={testid}
      zIndexClass="z-[120]"
      backdropLabel={copy.branchSwitchCancel}
      backdropClass="absolute inset-0 cursor-default bg-black/45 backdrop-blur-[14px] animate-in fade-in duration-200"
      panelClass="w-[min(400px,calc(100vw-24px))] rounded-[24px] p-6 bg-white text-[#1F1F1F] outline-none dark:bg-[#1E1F20] dark:text-[#E8EAED]"
      busy={busy}
      initialFocusRef={initialFocusRef}
      labelledBy={labelledBy}
      onCancel={onCancel}
    >
      {children}
    </ModalShell>
  );
}

// 记住用户上次在 code 界面选择的 agent：重开界面/重启应用后沿用，直到用户再次切换。
function loadAgentSelection() {
  try {
    const value = localStorage.getItem(AGENT_SELECTION_KEY);
    return value && CODE_AGENT_IDS.has(value) ? value : null;
  } catch {
    return null;
  }
}

function initialDraftAgentSelection() {
  const saved = loadAgentSelection();
  if (isWeb) return saved && saved !== 'pinvou' ? saved : 'codex';
  return saved || 'pinvou';
}

function saveAgentSelection(agentId) {
  if (!agentId) return;
  try {
    localStorage.setItem(AGENT_SELECTION_KEY, agentId);
  } catch {
    // 写不进去仅影响下次打开界面的默认值，本次会话不受影响。
  }
}

function configChoices(option) {
  const raw = option && option.options;
  if (!Array.isArray(raw)) return [];
  if (raw.every(item => item && Array.isArray(item.options))) {
    return raw.flatMap(group => group.options || []);
  }
  return raw;
}

function configLabel(option, copy) {
  const labels = copy?.configLabels || {};
  switch (option && option.id) {
    case 'mode': return labels.mode || '';
    case 'collaboration_mode': return labels.collaboration_mode || '';
    case 'model': return labels.model || '';
    case 'reasoning_effort': return labels.reasoning_effort || '';
    case 'fast-mode': return labels['fast-mode'] || '';
    default: return option && option.name || '';
  }
}

function CodexComposerConfigSelect({
  id,
  label,
  value,
  choices,
  onChange,
  disabled = false,
  title,
  unsetLabel,
  testId,
}) {
  const [open, setOpen] = useState(false);
  const triggerRef = useRef(null);
  const selected = choices.find(choice => String(choice.value) === String(value));
  const selectedLabel = selected && (selected.name || selected.value) || value || unsetLabel;
  const pick = (choiceValue) => {
    setOpen(false);
    if (String(choiceValue) !== String(value)) onChange(choiceValue);
  };
  return (
    <div className="relative min-w-0" data-testid={testId || `codex-config-${id}`}>
      <button
        ref={triggerRef}
        type="button"
        title={title || `${label}：${selectedLabel}`}
        aria-label={label}
        aria-expanded={open}
        disabled={disabled}
        onClick={() => setOpen(current => !current)}
        className={`inline-flex h-8 min-w-0 max-w-[220px] items-center gap-1.5 overflow-hidden rounded-xl border px-2.5 transition-all ${
          disabled
            ? 'cursor-default opacity-50'
            : 'cursor-pointer hover:-translate-y-px hover:shadow-sm focus-within:border-[#007AFF]/45 focus-within:ring-2 focus-within:ring-[#007AFF]/10'
        } border-black/[0.07] bg-black/[0.025] text-[#1F1F1F] dark:border-white/[0.09] dark:bg-white/[0.055] dark:text-[#E8EAED]`}
      >
        <span className="pointer-events-none shrink-0 text-[10px] font-medium text-gray-400 dark:text-gray-500">
          {label}
        </span>
        <span className="pointer-events-none min-w-0 truncate text-[11px] font-semibold">
          {selectedLabel}
        </span>
        <ChevronDown
          size={12}
          aria-hidden="true"
          className={`pointer-events-none ml-auto shrink-0 text-gray-400 transition-transform ${open ? 'rotate-180' : ''}`}
        />
      </button>
      <ComposerPopover
        open={open}
        onClose={() => setOpen(false)}
        triggerRef={triggerRef}
        compact={false}
        desktopClassName="absolute bottom-full left-0 mb-2 z-50 max-h-72 w-56 overflow-y-auto custom-scrollbar rounded-2xl border border-black/5 bg-white/95 p-1.5 shadow-xl backdrop-blur-xl dark:border-white/10 dark:bg-[#1E1E20]/95"
      >
        {choices.map(choice => {
          const isSelected = String(choice.value) === String(value);
          return (
            <button
              key={choice.value}
              type="button"
              onClick={() => pick(choice.value)}
              className="group w-full flex items-center justify-between gap-2.5 rounded-xl px-3 py-2.5 text-[13px] text-gray-700 transition-colors hover:bg-[#007AFF] hover:text-white dark:text-gray-200"
            >
              <span className="min-w-0 truncate">{choice.name || choice.value}</span>
              <span className="flex shrink-0 items-center gap-1.5">
                {/* 槽位/别名标签：Claude 的 5 个选项显示名相同（同为槽位映射的
                    模型名），用别名标签区分，避免「五个一样的模型」 */}
                {choice.tag && choice.tag !== choice.name && (
                  <span className="rounded-md bg-black/[0.05] px-1.5 py-0.5 font-mono text-[10px] text-gray-500 group-hover:bg-white/20 group-hover:text-white dark:bg-white/[0.08] dark:text-gray-400">
                    {choice.tag}
                  </span>
                )}
                {isSelected && <Check size={15} className="shrink-0 text-[#007AFF] group-hover:text-white" />}
              </span>
            </button>
          );
        })}
      </ComposerPopover>
    </div>
  );
}

// The 1Hz clock used to live in CodexAcpView top-level state (re-rendering
// the whole 4000+ line view every second while busy); it now sinks into
// ConversationTimeline's LiveConversationActivityIndicator: only the running
// indicator that actually shows "elapsed" owns a clock, so each tick
// re-renders just that small subtree.

function ElicitationCard({ elicitation, pending, onRespond, responding, copy, conversationCopy }) {
  const request = elicitation.request || {};
  // Schema → question mapping (companion other-answer folding, choice/custom-reply pin)
  // lives in shared/user-input-shared.js next to the request_user_input normalization.
  const questions = normalizeElicitationQuestions(
    request.requestedSchema,
    (conversationCopy && conversationCopy.otherPlaceholder) || '',
  );
  const actionable = !!pending && !elicitation.resolved;

  function submit(groups) {
    // content 用无原型对象构造（见 buildElicitationContent）：answerKey 为
    // constructor/toString/__proto__ 时普通 {} 会命中 Object.prototype，字段在
    // JSON 序列化时静默丢失。
    const content = buildElicitationContent(groups);
    onRespond(elicitation.elicitationId, 'accept', content);
  }

  return (
    <QuestionChoiceCard
      title={copy.choiceTitle}
      description={request.message && request.message !== 'Input requested' ? request.message : ''}
      questions={questions}
      resolved={!actionable}
      submitting={responding}
      submitLabel={copy.submit}
      cancelLabel={copy.cancel}
      otherAnswerLabel={conversationCopy && conversationCopy.otherAnswer}
      inputPlaceholder={conversationCopy && conversationCopy.inputPlaceholder}
      statusText={actionable
        ? ''
        : elicitation.resolved
          ? (elicitation.action === 'accept' ? copy.submitted : copy.canceled)
          : copy.inputExpired}
      onSubmit={submit}
      onCancel={actionable
        ? () => onRespond(elicitation.elicitationId, 'cancel', {})
        : undefined}
    />
  );
}

// 原生（品悟 Engine）会话的选择确认卡：chat:user_input_required → submit_user_input。
// 选项归一化与自定义回复钉死与主聊天 UserInputCard 共用（shared/user-input-shared.js），
// 但提交走显式 sessionId，不依赖 bridge 全局 activeSession。
const NATIVE_CHAT_EVENTS = [
  'chat:user_message',
  'chat:turn_started',
  'chat:reasoning_start',
  'chat:reasoning_delta',
  'chat:reasoning_done',
  'chat:delta',
  'chat:tool_start',
  'chat:tool_delta',
  'chat:tool_end',
  'chat:shell_task_status',
  'chat:compaction',
  'chat:tool_gate_decision',
  'chat:usage',
  'chat:memory',
  'chat:user_input_required',
  'chat:plan_snapshot',
  'chat:plan_ready',
  // discard_plan 后端广播（多端/远端 discard 回声）：把匹配的 active 方案卡幂等
  // 冻结为 discarded。处理逻辑在 code-native-lane.js（applyNativeChatEvent 的
  // chat:plan_resolved 分支，与 bridge chat-events.js plan_resolved 对齐）。
  'chat:plan_resolved',
  // tri-mode approval surface: card pops (idempotent dedup by approvalId), guardrail hard-deny
  // notices, authoritative mode broadcasts (mode_changed goes through refreshNativeControls in the subscription callback; nothing visual changes in the lane).
  'chat:approval_required',
  'chat:approval_resolved',
  'chat:guardrail_denied',
  'chat:mode_changed',
  'chat:transient_error',
  'chat:done',
];

function NativeUserInputCard({ item, responding, onSubmitAnswers, onCancelInput, copy, conversationCopy }) {
  const questions = normalizeUserInputQuestions(item.questions);
  const actionable = !item.resolved;

  function submit(groups) {
    const answers = buildUserInputAnswers(groups, conversationCopy && conversationCopy.otherAnswer);
    onSubmitAnswers(item.toolCallId, answers);
  }

  return (
    <QuestionChoiceCard
      title={copy.choiceTitle}
      questions={questions}
      initialAnswers={item.restoredAnswers || []}
      resolved={!actionable}
      submitting={responding}
      submitLabel={copy.submit}
      cancelLabel={copy.cancel}
      otherPlaceholder={conversationCopy && conversationCopy.otherAnswer}
      otherAnswerLabel={conversationCopy && conversationCopy.otherAnswer}
      inputPlaceholder={conversationCopy && conversationCopy.inputPlaceholder}
      statusText={actionable
        ? ''
        : (item.cardState === 'cancelled' ? copy.canceled : copy.submitted)}
      onSubmit={submit}
      onCancel={actionable ? () => onCancelInput(item.toolCallId) : undefined}
    />
  );
}

// The native lane's tri-mode approval card: structure mirrors the main chat ApprovalCard (tool-renderers.jsx);
// decisions go through decide_approval with an explicit sessionId, never the bridge's global activeSession.
// The lane is pure data and holds no copy: terminal states are stored as cardState (allowed / allowed_session /
// denied / cancelled — shared by the turn-terminal sweep and cross-surface convergence echoes), mapped here by
// key to localized copy (statusKey copy = uiCodex); buttons/titles reuse the root-level t.approval*.
const NATIVE_APPROVAL_STATUS_COPY = {
  allowed: 'nativeApprovalAllowed',
  allowed_session: 'nativeApprovalAllowedSession',
  denied: 'nativeApprovalDenied',
  cancelled: 'nativeApprovalCancelled',
};

// chat:guardrail_denied's stable reason keys → short localized copy (uiCodex). Unknown keys pass through verbatim.
function nativeGuardrailReasonText(reason, copy) {
  const key = String(reason || '');
  if (key === 'session_denied') return copy.nativeGuardrailDeniedSession;
  if (key === 'plan_mode') return copy.nativeGuardrailDeniedPlan;
  if (key === 'guardrail_ask_off') return copy.nativeGuardrailDeniedAskOff;
  return key;
}

// Input view: small, shallow objects → key: value lines; otherwise the whole JSON is truncated
// (the same rule as the main chat ApprovalCard's approvalInputView — both sites keep render semantics identical).
function nativeApprovalInputView(input) {
  if (input == null) return null;
  // full = the full original text (review P2: the native approval card must also allow viewing the full longer input).
  if (typeof input === 'string') {
    if (input.length > 400) {
      return { pre: `${input.slice(0, 400)}…`, full: input };
    }
    return { pre: input };
  }
  if (typeof input !== 'object') return { pre: String(input) };
  const keys = Object.keys(input);
  if (keys.length > 0 && keys.length <= 6 && keys.every((key) => {
    const value = input[key];
    if (value == null || typeof value === 'object') return false;
    return String(value).length <= 80 && key.length <= 40;
  })) {
    return { lines: keys.map(key => [key, String(input[key])]) };
  }
  let text;
  try { text = JSON.stringify(input, null, 2) || String(input); } catch { text = String(input); }
  if (text.length > 400) {
    return { pre: `${text.slice(0, 400)}…`, full: text };
  }
  return { pre: text };
}

function NativeApprovalCard({ item, responding, t, copy, onDecide }) {
  const done = !!item.resolved;
  // Per-card latch (round-16 review): `responding` is lane-wide, so with two
  // pending approvals the first decision's finally cleared the shared slot
  // and re-enabled the second card's buttons mid-flight — a click then
  // passed the disabled check but was silently swallowed by decideNativeApproval's
  // card.submitting guard. Reading the per-card latch keeps each in-flight
  // card disabled on its own (the chat lane reads item.submitting the same
  // way) and makes the submitting status row actually reachable.
  const submitting = !done && (!!responding || !!item.submitting);
  // Unknown outcome (host P2): the backend dropped the pending entry after
  // the engine's ack+settle windows expired; the card must stop inviting a
  // re-decision (a fresh click can only fail). resolved stays false, so a
  // late authoritative resolution event still reconciles the card.
  const unknownOutcome = !done && !submitting && item.cardState === 'unknown';
  // Status row never renders empty (round-19 review minor 14): submitting
  // mirrors the main-lane card's feedback, an unmapped terminal cardState
  // surfaces the raw token instead of a blank line.
  const statusText = done
    ? (copy[NATIVE_APPROVAL_STATUS_COPY[item.cardState]] || String(item.cardState || ''))
    : unknownOutcome
      ? (copy.nativeApprovalOutcomeUnknown || '')
      : submitting ? (t.approvalSubmitting || '') : '';
  const inputView = nativeApprovalInputView(item.input);
  return (
    <div className={cardBoxCls('border-[#E37400]/20 dark:border-[#FDD663]/30')}>
      <div className={`text-[14px] font-semibold mb-2 text-[#1F1F1F] dark:text-[#E3E3E3]`}>
        {t.approvalTitle}{' '}
        <code className={`px-1.5 py-0.5 rounded text-[12px] font-mono bg-black/10 dark:bg-white/10`}>{item.toolName || t.uiToolRender.toolUnknown}</code>
      </div>
      {item.description ? (
        <div className={`text-[13px] leading-relaxed mb-1.5 text-[#444746] dark:text-[#C4C7C5]`}>{item.description}</div>
      ) : null}
      {item.intentSummary ? (
        <div className={`text-[12px] leading-relaxed mb-1.5 text-[#757575] dark:text-[#8E8E8E]`}>
          <span className="font-medium">{t.approvalIntent}: </span>{item.intentSummary}
        </div>
      ) : null}
      {inputView ? (
        inputView.lines ? (
          <div className={`text-[12px] font-mono rounded-lg p-2 mb-1 overflow-x-auto bg-white dark:bg-[#131314] text-[#1F1F1F] dark:text-[#E3E3E3] space-y-0.5`}>
            {inputView.lines.map(([key, value]) => (
              <div key={key}><span className="text-[#0B57D0] dark:text-[#8AB4F8]">{key}</span>: {value}</div>
            ))}
          </div>
        ) : (
          <pre className={`text-[12px] font-mono rounded-lg p-2 mb-1 overflow-x-auto whitespace-pre-wrap break-all bg-white dark:bg-[#131314] text-[#1F1F1F] dark:text-[#E3E3E3]`}>{inputView.pre}</pre>
        )
      ) : null}
      {inputView && inputView.full ? (
        <details className="mb-1">
          <summary className="text-[12px] cursor-pointer select-none text-[#0B57D0] dark:text-[#8AB4F8]">{copy.nativeApprovalShowFullInput}</summary>
          <pre className={`text-[12px] font-mono rounded-lg p-2 mt-1 overflow-x-auto whitespace-pre-wrap break-all bg-white dark:bg-[#131314] text-[#1F1F1F] dark:text-[#E3E3E3]`}>{inputView.full}</pre>
        </details>
      ) : null}
      <div className={`h-px my-2.5 bg-black/10 dark:bg-white/10`}></div>
      {done || unknownOutcome ? (
        <div className={`text-[13px] font-medium text-[#444746] dark:text-[#C4C7C5]`}>{statusText}</div>
      ) : (
        <div className="flex items-center gap-2 flex-wrap">
          <button type="button" className={cardBtnCls('primary') + ' disabled:opacity-40 disabled:cursor-not-allowed'} disabled={submitting} onClick={() => onDecide('allow')}>{t.approvalAllow}</button>
          <button type="button" className={cardBtnCls() + ' disabled:opacity-40 disabled:cursor-not-allowed'} disabled={submitting} onClick={() => onDecide('allow_for_session')}>{t.approvalAllowSession}</button>
          <button type="button" className={cardBtnCls('danger') + ' disabled:opacity-40 disabled:cursor-not-allowed'} disabled={submitting} onClick={() => onDecide('deny')}>{t.approvalDeny}</button>
        </div>
      )}
    </div>
  );
}

// 原生车道的 Plan 方案审批卡：结构镜像主聊天 PlanCard（tool-renderers.jsx），
// 批准/放弃走显式 sessionId 的 accept_plan / discard_plan，不经 bridge 全局 activeSession。
// lane 是纯数据不持文案：终态存 statusKey，这里映射三语（copy = uiCodex）。
const NATIVE_PLAN_STATUS_COPY = {
  approved: 'nativePlanApproved',
  discarded: 'nativePlanDiscarded',
  superseded: 'nativePlanSuperseded',
  historical: 'nativePlanHistorical',
};

function NativePlanCard({ item, theme, t, copy, modePlan, busy, onAccept, onDiscard }) {
  const isDark = theme === 'dark';
  const active = item.cardState === 'active' && !item.resolved && !!item.planId;
  const statusText = copy[NATIVE_PLAN_STATUS_COPY[item.statusKey]] || '';
  return (
    <div className={cardBoxCls('border-[#0B57D0]/20 dark:border-[#A8C7FA]/30')}>
      <div className={`text-[14px] font-semibold mb-3 ${isDark ? 'text-[#E3E3E3]' : 'text-[#1F1F1F]'}`}>{t.planReady}</div>
      {(item.plan || item.todos)
        ? <>
            <PlanLayer label={t.planLabel} explanation={item.plan && item.plan.explanation} items={item.plan && item.plan.items} field="step" />
            <PlanLayer label={t.planTodos} items={item.todos && item.todos.items} field="content" />
          </>
        : <div className={`text-[13px] ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>{t.planEmpty}</div>}
      <div className={`h-px my-3 ${isDark ? 'bg-white/10' : 'bg-black/10'}`}></div>
      {active ? (
        <div className="flex items-center gap-2 flex-wrap">
          <span className={`text-[13px] mr-1 ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>{t.planNext}</span>
          <button
            type="button"
            data-testid="native-plan-accept"
            className={cardBtnCls('primary')}
            disabled={busy || !modePlan}
            onClick={() => onAccept(item)}
          >{t.planGo}</button>
          <button
            type="button"
            data-testid="native-plan-discard"
            className={cardBtnCls()}
            onClick={() => onDiscard(item)}
          >{t.planDrop}</button>
        </div>
      ) : (
        <div className={`text-[13px] font-medium ${isDark ? 'text-[#93D5A6]' : 'text-[#137333]'}`}>{statusText}</div>
      )}
    </div>
  );
}

// Typed align-error markers → localized copy (ALIGN_BUSY/ALIGN_NO_WORKSPACE
// are thrown as-is by acpClient; everything else is the generic failure).
// Extracted so the align handler stays under the cognitive-complexity cap
// (chat-lane parity, review #484 round-19 minor 11).
function alignErrorCopy(message, uiKeychain) {
  if (message.startsWith('ALIGN_BUSY')) return uiKeychain.alignBusy;
  if (message.startsWith('ALIGN_NO_WORKSPACE')) return uiKeychain.alignNoWorkspace;
  return uiKeychain.alignFailed;
}
// eslint-disable-next-line sonarjs/cognitive-complexity -- ACP code main view: session/event/draft/attachment/scroll lifecycles share one set of ref+state; refactoring is high-risk
export function CodexAcpView({
  theme,
  t,
  sessions = EMPTY_SESSIONS,
  activeId = null,
  draftEpoch = 0,
  onActiveSessionChange,
  onSessionsChange,
  onSwitchHomeMode,
  onOpenSettingsSection,
  bs = null,
  onGotoTools,
  onGotoModelSettings,
  onGotoSettings,
  fixedSession = false,
  // The "choose workspace" picker (§2) delivers its result through here:
  // { epoch, path, projectId, roots }; path=null = temporary session.
  // onOpenWorkspacePicker opens the picker (held by the host, main.jsx).
  onOpenWorkspacePicker,
  workspacePickerRequest = null,
  // Consumption acknowledgement (review #484 M1): the host clears the request
  // once the view has applied it, so a remount can never replay a stale one.
  onWorkspacePickerRequestConsumed,
  // Toast channel for the align action's result feedback (§9.7).
  onNotify,
  // The host (main.jsx) mirrors the lane's effective mode so sidebar surfaces
  // opened while the codex lane is active (manage-folders panel) show the
  // same mode-aware copy as the lane itself.
  onLaneModeChange,
  // The host mirrors whether the lane's current agent receives only the
  // primary root (third-party ACP, §6 stage-gate), so host-side grant
  // notices (sidebar project-row "+") use the recorded-only copy too.
  onLaneDeliveryChange,
}) {
  const codexCopy = t.uiCodex;
  const [agents, setAgents] = useState(null); // null=加载中，[] 才允许回退当前 Agent。
  const [draftAgentId, setDraftAgentId] = useState(initialDraftAgentSelection);
  const [status, setStatus] = useState(null);
  const [events, setEvents] = useState([]);
  const [pending, setPending] = useState([]);
  const [pendingElicitations, setPendingElicitations] = useState([]);
  const [sessionInfo, setSessionInfo] = useState(null);
  const [sessionInfoSessionId, setSessionInfoSessionId] = useState(null);
  const [sessionLoading, setSessionLoading] = useState(false);
  const [draft, setDraft] = useState('');
  const [attachmentDrafts, setAttachmentDrafts] = useState({});
  const attachmentDraftsRef = useRef(attachmentDrafts);
  attachmentDraftsRef.current = attachmentDrafts;
  const [workspaceReferenceDrafts, setWorkspaceReferenceDrafts] = useState({});
  const [workspaceOpen, setWorkspaceOpen] = useState(false);
  const [workspaceDockActive, setWorkspaceDockActive] = useState(false);
  const [workspaceDockActivation, setWorkspaceDockActivation] = useState(0);
  const [subagentPanel, setSubagentPanel] = useState(null);
  const [workspaceChangeCount, setWorkspaceChangeCount] = useState(0);
  const [localConfigApplying, setConfigApplying] = useState('');
  const acpConfigOperationTrackerRef = useRef(null);
  if (!acpConfigOperationTrackerRef.current) {
    acpConfigOperationTrackerRef.current = createAcpSessionOperationTracker(activeId);
  }
  // init-once above guarantees non-null; the cast only restores that for tsc.
  const acpConfigOperationTracker = /** @type {ReturnType<typeof createAcpSessionOperationTracker>} */ (acpConfigOperationTrackerRef.current);
  const [acpConfigOperation, setAcpConfigOperation] = useState(null);
  const activeAcpConfigOperation = acpConfigOperationTracker.isCurrent(acpConfigOperation)
    && acpConfigOperation?.sessionId === activeId
    ? acpConfigOperation
    : null;
  const configApplying = localConfigApplying || activeAcpConfigOperation?.key || '';
  const acpSendOperationTrackerRef = useRef(null);
  if (!acpSendOperationTrackerRef.current) {
    acpSendOperationTrackerRef.current = createAcpSessionOperationTracker(
      activeId || DRAFT_ATTACHMENT_KEY,
    );
  }
  // init-once above guarantees non-null; the cast only restores that for tsc.
  const acpSendOperationTracker = /** @type {ReturnType<typeof createAcpSessionOperationTracker>} */ (acpSendOperationTrackerRef.current);
  const [acpSendOperation, setAcpSendOperation] = useState(null);
  const activeAcpSendOperation = acpSendOperationTracker.isCurrent(acpSendOperation)
    && acpSendOperation?.sessionId === (activeId || DRAFT_ATTACHMENT_KEY)
    ? acpSendOperation
    : null;
  const [localWorking, setWorking] = useState(false);
  const working = localWorking || Boolean(activeAcpSendOperation);
  const [runtimeOperations, setRuntimeOperations] = useState({});
  const [runtimeErrors, setRuntimeErrors] = useState({});
  const [error, setError] = useState('');
  const showError = (nextError) => {
    console.error('Codex operation failed:', nextError);
    setError(acpErrorMessage(nextError, codexCopy, { allowRaw: isWeb ? false : undefined }));
  };
  const [respondingSessionId, setRespondingSessionId] = useState(null);
  const responding = Boolean(activeId && respondingSessionId === activeId);
  const [commandOpen, setCommandOpen] = useState(false);
  const [attachmentMenuOpen, setAttachmentMenuOpen] = useState(false);
  const [workspaceMenuOpen, setWorkspaceMenuOpen] = useState(false);
  const [accountMenuOpen, setAccountMenuOpen] = useState(false);
  const [memoryOpen, setMemoryOpen] = useState(false);
  // 分支显示/切换（仅桌面端）：branches = { git, current, branches[] }，null 表示未加载。
  const [workspaceBranches, setWorkspaceBranches] = useState(null);
  const [branchMenuOpen, setBranchMenuOpen] = useState(false);
  const [branchBusy, setBranchBusy] = useState(false);
  // 脏工作区切换前的待确认分支名（自绘确认弹窗，Tauri WebView2 下 window.confirm 不弹）。
  const [pendingBranchSwitch, setPendingBranchSwitch] = useState(null);
  const [branchSwitchDirtyCount, setBranchSwitchDirtyCount] = useState(0);
  // 第二步「提交后切换」弹窗：待提交后切换的目标分支。
  const [commitBranchSwitch, setCommitBranchSwitch] = useState(null);
  const [branchCommitMessage, setBranchCommitMessage] = useState('');
  // 提交信息输入框：作为弹窗的初始焦点（autoFocus 会被 BranchDialogShell
  // 挂载后的容器焦点夺取覆盖，无法真正落焦）。
  const branchCommitInputRef = useRef(null);
  const [workspaceRefreshTick, setWorkspaceRefreshTick] = useState(0);
  // 这四个 composer 弹层不能用 `fixed inset-0` 关闭层：composer 容器的 backdrop-blur
  // 会成为 fixed 后代的包含块，使关闭层只覆盖输入框区域、外点失效。统一用
  // document 级 pointerdown 外点检测（见 ComposerPopover.jsx）。
  const commandMenuPanelRef = useRef(null);
  const commandMenuTriggerRef = useRef(null);
  const workspaceMenuPanelRef = useRef(null);
  const workspaceMenuTriggerRef = useRef(null);
  const memoryPanelRef = useRef(null);
  const memoryTriggerRef = useRef(null);
  const accountMenuPanelRef = useRef(null);
  const accountMenuTriggerRef = useRef(null);
  const branchMenuPanelRef = useRef(null);
  const branchMenuTriggerRef = useRef(null);
  useOutsidePointerClose(commandOpen, () => setCommandOpen(false), [commandMenuPanelRef, commandMenuTriggerRef]);
  useOutsidePointerClose(workspaceMenuOpen, () => setWorkspaceMenuOpen(false), [workspaceMenuPanelRef, workspaceMenuTriggerRef]);
  useOutsidePointerClose(memoryOpen, () => setMemoryOpen(false), [memoryPanelRef, memoryTriggerRef]);
  useOutsidePointerClose(accountMenuOpen, () => setAccountMenuOpen(false), [accountMenuPanelRef, accountMenuTriggerRef]);
  useOutsidePointerClose(branchMenuOpen, () => setBranchMenuOpen(false), [branchMenuPanelRef, branchMenuTriggerRef]);
  // 分支弹窗的 Escape/焦点处理由 BranchDialogShell 自带（仅挂载期间生效，
  // 关闭时 Escape 继续到达 composer 菜单）。

  async function checkoutWorkspaceBranch(branch, mode, commitMessage) {
    if ((!activeId && !branchWorkspacePath) || !branch || branchBusy) return;
    // 运行中切换分支可能导致 Agent 的后续编辑落到错误的分支上（或 checkout
    // 因文件占用失败），统一在执行层拦截；正常路径已被 UI 禁用挡住，这里
    // 覆盖的是「确认弹窗打开期间 Agent 开始运行」这类竞态。
    if (busy) {
      setError(codexCopy.branchSwitchBusyError);
      return;
    }
    // 与其他操作一致：开始前清掉上一条错误横幅。
    setError('');
    // Stale-response guard: a checkout still in flight while the user switches
    // to another session/draft workspace must not write the old workspace's
    // branch data into the new view (same race class as the rewind in-flight
    // guards).
    const contextAtStart = branchContextRef.current;
    setBranchBusy(true);
    try {
      const next = await checkoutAcpWorkspaceBranch({
        sessionId: activeId || null,
        workspacePath: branchWorkspacePath,
        branch,
        mode: mode || 'carry',
        commitMessage: commitMessage || null,
      });
      if (branchContextRef.current !== contextAtStart) return;
      setWorkspaceBranches(next);
      // 分支切换后工作区内容已变化，触发工作区面板刷新更改列表。
      setWorkspaceRefreshTick(tick => tick + 1);
    } catch (err) {
      if (branchContextRef.current !== contextAtStart) return;
      showError(err);
      // Partial-success failures (e.g. a conflicting stash pop) switch the
      // branch anyway; reload so the pill does not keep showing the old name
      // until the menu is reopened.
      loadWorkspaceBranches();
    } finally {
      setBranchBusy(false);
    }
  }

  async function handleBranchSelect(branch) {
    // busy 不在此静默拦截：交给 checkoutWorkspaceBranch 统一提示「Agent 运行中」，
    // 避免菜单开着时回合开始的竞态下点击无反馈。
    if ((!activeId && !branchWorkspacePath) || !branch || branchBusy) return;
    setBranchMenuOpen(false);
    // Selecting the current branch has nothing to switch, but the menu above
    // still closes.
    if (branch === workspaceBranches?.current) return;
    // 脏工作区先确认再切换（dirtyCount 由分支扫描一并返回，草稿态同样可用）。
    const dirtyCount = workspaceBranches?.dirtyCount || 0;
    if (dirtyCount > 0) {
      setBranchSwitchDirtyCount(dirtyCount);
      setBranchCommitMessage('');
      setPendingBranchSwitch(branch);
      return;
    }
    await checkoutWorkspaceBranch(branch, 'carry');
  }
  const [dismissedFailureKey, setDismissedFailureKey] = useState('');
  const [dismissedNoticeKey, setDismissedNoticeKey] = useState('');
  const [draftWorkspacePath, setDraftWorkspacePath] = useState(null);
  // Ownership and keychain snapshot brought in by the project channel
  // (picker) (§9.3): passed down with createAcpSession at materialization;
  // beginDraft's other entries (temporary/recent directory) clear it.
  const [draftProjectBinding, setDraftProjectBinding] = useState(null);
  // 会话内用 sessionId 解析工作区；草稿态（会话未创建）直接扫描已选目录。
  const branchWorkspacePath = activeId ? null : draftWorkspacePath;
  // Branch context marker mirrored from activeId/branchWorkspacePath; checkout
  // results are only applied while the context that started them is still
  // active (see the stale-response guard in checkoutWorkspaceBranch).
  const branchContextRef = useRef('');
  // 分支数据加载序号：会话切换与菜单打开都会触发加载，晚到的旧响应按序号丢弃。
  const branchLoadSeqRef = useRef(0);
  const loadWorkspaceBranches = useCallback(() => {
    if (isWeb || (!activeId && !branchWorkspacePath)) return;
    const sequence = ++branchLoadSeqRef.current;
    listAcpWorkspaceBranches({ sessionId: activeId || null, workspacePath: branchWorkspacePath })
      .then(result => {
        if (branchLoadSeqRef.current === sequence) setWorkspaceBranches(result);
      })
      .catch(() => {
        // 失败保留现状：首载失败保持 null（pill 隐藏），刷新失败不打扰打开着的菜单。
      });
  }, [activeId, branchWorkspacePath]);
  // 会话或草稿工作区变化时加载分支（仅桌面端；非 git 工作区返回 git:false，控件自动隐藏）。
  useEffect(() => {
    /* eslint-disable react-hooks/set-state-in-effect -- 会话/草稿切换必须同步丢弃上一工作区的菜单、弹窗与分支数据，异步重载前不能显示旧工作区状态 */
    branchContextRef.current = activeId ? `session:${activeId}` : `draft:${branchWorkspacePath || ''}`;
    setBranchMenuOpen(false);
    setPendingBranchSwitch(null);
    setCommitBranchSwitch(null);
    setWorkspaceBranches(null);
    /* eslint-enable react-hooks/set-state-in-effect */
    loadWorkspaceBranches();
  }, [activeId, branchWorkspacePath, loadWorkspaceBranches]);
  // 打开分支菜单时后台重取：长会话里 Agent 每回合都可能改动文件，关闭期间的
  // 数据（尤其 dirtyCount）会过期，切换决策必须基于新鲜值。
  function toggleBranchMenu() {
    const opening = !branchMenuOpen;
    setBranchMenuOpen(opening);
    if (opening) loadWorkspaceBranches();
  }
  const [draftWorkspaceHandle, setDraftWorkspaceHandle] = useState(null);
  const [recentWorkspaces, setRecentWorkspaces] = useState(loadRecentWorkspaces);
  const [draftControlsCache, setDraftControlsCache] = useState(loadDraftControlsCache);
  const [voiceAsrPopoverOpen, setVoiceAsrPopoverOpen] = useState(false);
  const voiceAsrPopoverRef = useRef(null);
  const voiceComposerTextareaRef = useRef(null);
  // Auto-grow the composer with its content, clamped to the code page's 48-192px band;
  // the textarea keeps overflow scrolling once the clamp height is reached.
  useAutoResizeTextarea(voiceComposerTextareaRef, draft, { min: 48, max: 192 });
  // Mounted-state ref: after unmount/view switch, reject in-flight ASR/LLM callbacks from
  // writing back (the hook's isStillActive defense line).
  const composerMountedRef = useRef(true);
  useEffect(() => {
    composerMountedRef.current = true;
    return () => { composerMountedRef.current = false; };
  }, []);
  // 草稿态（会话未创建）下用户预选的配置：{ [agentId]: { model?, mode?, configs: { [id]: value } } }
  const [draftConfigSelections, setDraftConfigSelections] = useState({});
  const [showScrollBottom, setShowScrollBottom] = useState(false);
  const scroller = useRef(null);
  const conversationContentRef = useRef(null);
  const rightPanelScrollRef = useRef(null);
  const autoScrollRef = useRef(true);
  const lastScrollTopRef = useRef(0);
  const lastScrollHeightRef = useRef(0);
  const attachmentIdRef = useRef(0);
  const attachmentMenuTriggerRef = useRef(null);
  const deviceFileInputRef = useRef(null);
  const cancelledAttachmentIdsRef = useRef(new Set());
  const skipNextActiveLoadRef = useRef(null);
  const sessionLoadRequestRef = useRef(0);
  /** @type {import('react').MutableRefObject<ReturnType<typeof createAcpEventSeqTracker> | null>} */
  const acpEventSeqTrackerRef = useRef(null);
  if (!acpEventSeqTrackerRef.current) acpEventSeqTrackerRef.current = createAcpEventSeqTracker();
  /** @type {import('react').MutableRefObject<ReturnType<typeof createAcpGapResyncScheduler> | null>} */
  const acpGapResyncRef = useRef(null);
  if (!acpGapResyncRef.current) {
    acpGapResyncRef.current = createAcpGapResyncScheduler(sessionId => {
      if (activeIdRef.current !== sessionId) return;
      return resyncAcpSessionAfterGap(sessionId);
    }, {
      onAttempt: (sessionId, attempt) => console.warn(
        `[acp] live event sequence gap detected for ${sessionId}; resyncing from the authoritative timeline (attempt ${attempt})`,
      ),
      onRetry: (_sessionId, attempt, error) => console.warn(
        `[acp] timeline resync after event sequence gap failed (attempt ${attempt}); retrying with backoff`,
        error,
      ),
      onGiveUp: (_sessionId, attempt, error) => console.warn(
        `[acp] timeline resync after event sequence gap gave up after ${attempt} attempts; the gap stays unhealed until reconnect or session reopen`,
        error,
      ),
    });
  }
  const preserveDraftWorkspaceRef = useRef(false);
  const draftEpochRef = useRef(draftEpoch);
  const activeIdRef = useRef(activeId);
  const lastActiveSessionIdRef = useRef(activeId);
  if (activeId) lastActiveSessionIdRef.current = activeId;
  // The native-lane event subscription mounts once, and the friendly
  // error notice copy needs the current UI language and model config;
  // the latest values are threaded through a ref so closures never hold a
  // stale bridge state snapshot (same pattern as activeIdRef).
  // Assigned below, once the native session's own model context is known.
  const nativeEventContextRef = useRef({ language: null, modelServiceState: null });
  useLayoutEffect(() => {
    // loadSession may optimistically point this ref at a just-created session before
    // the parent commits activeId. Do not overwrite that handoff from an intermediate
    // render carrying the old prop; layout effects still update ordinary session switches
    // before async responses can commit.
    activeIdRef.current = activeId;
    acpConfigOperationTracker.switchSession(activeId);
    acpSendOperationTracker.switchSession(activeId || DRAFT_ATTACHMENT_KEY);
  }, [acpConfigOperationTracker, acpSendOperationTracker, activeId]);
  const acpModelServiceLanguage = bs && bs.settings && bs.settings.language;
  const projectAcpTimeline = useMemo(() => createAcpTimelineProjector(), []);
  const projection = useMemo(
    () => projectAcpTimeline(events, { language: acpModelServiceLanguage }),
    [events, acpModelServiceLanguage, projectAcpTimeline],
  );
  // 草稿态（!activeId）没有会话，退回使用该 agent 缓存的配置快照来预展示选项。
  const draftControlsInfo = activeId ? null : draftControlsCache[draftAgentId] || null;
  const sessionControlsInfo = sessionInfoSessionId === activeId ? sessionInfo : null;
  const controls = useMemo(
    () => resolveAcpSessionControls(sessionControlsInfo || draftControlsInfo),
    [sessionControlsInfo, draftControlsInfo],
  );
  const draftConfigSelection = draftConfigSelections[draftAgentId] || null;
  const composerControlsVisible = Boolean(sessionControlsInfo || draftControlsInfo);
  // 有会话时以会话上报为准；草稿态优先显示用户预选，其次显示缓存快照里的当前值。
  const composerModelValue = sessionControlsInfo
    ? sessionControlsInfo.current_model_id || ''
    : (draftConfigSelection && draftConfigSelection.model)
      || (draftControlsInfo && draftControlsInfo.current_model_id)
      || '';
  const composerModeValue = sessionControlsInfo
    ? controls.effectiveMode || ''
    : (draftConfigSelection && draftConfigSelection.mode) || controls.effectiveMode || '';
  // Report the lane's effective mode upward (see the prop contract above).
  useEffect(() => {
    if (onLaneModeChange) onLaneModeChange(composerModeValue || null);
  }, [composerModeValue, onLaneModeChange]);
  function composerConfigOptionValue(option) {
    if (sessionControlsInfo) return option.currentValue || '';
    const staged = draftConfigSelection && draftConfigSelection.configs
      ? draftConfigSelection.configs[option.id]
      : undefined;
    return staged === undefined ? (option.currentValue || '') : String(staged);
  }
  const availableCommands = useMemo(() => {
    const event = [...projection.global].reverse().find(item => item.event && item.event.type === 'available_commands');
    const data = event && event.event && event.event.data || {};
    const update = data.update || data;
    return Array.isArray(update.availableCommands) ? update.availableCommands : [];
  }, [projection.global]);
  const pendingByTool = useMemo(() => Object.fromEntries(pending.map(item => [item.toolCallId, item])), [pending]);
  const pendingByElicitation = useMemo(
    () => Object.fromEntries(pendingElicitations.map(item => [item.elicitationId, item])),
    [pendingElicitations],
  );
  const activeSession = useMemo(
    () => sessions.find(session => session.id === activeId) || null,
    [sessions, activeId],
  );
  const activeAgentId = activeSession?.agent_id || draftAgentId;
  // Keychain chip derivation, memoized: computing describeKeychain four times
  // per render (once per chip prop) was pure waste.
  const activeKeychain = useMemo(
    () => (activeSession ? describeKeychain(activeSession.workspace_roots) : null),
    [activeSession],
  );
  // 原生（品悟 Engine）代码会话：发消息走 chat 命令 + chat:* 事件，会话状态按
  // session 缓存在 lane Map 里（后台会话的 turn 也能继续推进，切回不丢流式内容）。
  const isNativeAgent = activeAgentId === 'pinvou';
  const nativeLanesRef = useRef(new Map());
  const [nativeLaneTick, setNativeLaneTick] = useState(0);
  const nativeSessionIdsRef = useRef(new Set());
  useEffect(() => {
    const ids = new Set(
      sessions
        .filter(session => session && session.agent_id === 'pinvou')
        .map(session => session.id),
    );
    nativeSessionIdsRef.current = ids;
    // 清理已删除会话的 lane，避免 nativeLanesRef 无界增长（只 set 不 delete）。
    for (const id of nativeLanesRef.current.keys()) {
      if (!ids.has(id)) nativeLanesRef.current.delete(id);
    }
  }, [sessions]);

  // 原生车道才加载知识库集合与 embedding 安装态；embedding 明确未装时选择器禁用。
  // 集合列表与安装态由 ComposerKbSelector 内部经 bridge.knowledge（kb_collection_list /
  // kb_model_status，全局只读、不带会话）自行加载，代码页不再重复拉取。
  function getNativeLane(sessionId) {
    let lane = nativeLanesRef.current.get(sessionId);
    if (!lane) {
      lane = createNativeLane();
      nativeLanesRef.current.set(sessionId, lane);
    }
    return lane;
  }
  const activeNativeLane = isNativeAgent && activeId
    ? nativeLanesRef.current.get(activeId) || null
    : null;
  // 原生车道的用量/压缩/记忆展示数据：直接读 lane（可变对象，靠 nativeLaneTick 重渲染）。
  // Live usage and hydration both restore context_window when available. Legacy timeline
  // records have no maximum, so the chip falls back to an input-token count only.
  const nativeTokensInput = isNativeAgent && activeNativeLane ? Number(activeNativeLane.tokens.input || 0) : 0;
  const nativeTokensMax = isNativeAgent && activeNativeLane ? Number(activeNativeLane.tokens.max || 0) : 0;
  const nativeCtxPct = nativeTokensMax > 0 ? Math.min(100, Math.round((nativeTokensInput / nativeTokensMax) * 100)) : null;
  const nativeCompacting = Boolean(isNativeAgent && activeNativeLane && activeNativeLane.compacting);
  const nativeMemoryItems = isNativeAgent && activeNativeLane && activeNativeLane.memory
    ? activeNativeLane.memory.items
    : [];
  // 原生车道底栏控件（模型/工具/知识库/模式/多智能体）的会话态：按 activeId 经 invoke 自查，
  // 不读 bridge 聊天 active 绑定（bs.currentSessionModelId/modeState/mountedCollection
  // 都绑聊天 active）。草稿态暂存 nativeDraftControls，建会话成功后再应用。
  // mode 由后端 get_mode_state 驱动（code 会话首次默认 Plan），不写死初值。
  const [nativeControls, setNativeControls] = useState({
    modelId: null,
    mountedId: null,
    mode: CODE_MODE_FALLBACK,
    multiAgent: false,
    multiAgentAvailable: false,
    askOnGuardrail: true,
  });
  const [nativeDraftControls, setNativeDraftControls] = useState({});
  // Grant-notice/picker mode source, agent-aware (review #484 round-8 m4):
  // the native selector's staged mode only describes the native agent — a
  // YOLO touched there followed by switching the draft to a third-party ACP
  // agent must not under-report that agent's notice. ACP drafts read their
  // own cached controls through composerModeValue instead.
  const laneNoticeMode = isNativeAgent
    ? (nativeDraftControls.mode || composerModeValue || null)
    // Round-13 minor 5: a native-staged YOLO must not leak into a third-party
    // ACP draft's grant notice (an agent switch does not clear the native
    // controls); an unknown posture falls through to the restricted tone,
    // which is the safe side of the §9.4 wording.
    : (composerModeValue || null);
  // Same mirror for the root-delivery state (§6 stage-gate): a third-party
  // ACP agent only ever receives the primary root on the wire. Lives below
  // isNativeAgent's declaration — the lint gate rejects use-before-declaration.
  useEffect(() => {
    if (onLaneDeliveryChange) onLaneDeliveryChange(!isNativeAgent);
  }, [isNativeAgent, onLaneDeliveryChange]);
  // First-send session creation persists draft controls before activation. Keep the
  // staged values associated with that exact session until its authoritative load
  // completes so the selector never falls back to a different global model in between.
  const nativeDraftControlsHandoffRef = useRef(null);
  // nativeControls 的会话归属：切会话后、refresh 返回前不展示上一会话的控件值。
  const nativeControlsSessionRef = useRef(null);
  // refreshNativeControls 请求序号：快速切会话时多个 get_* invoke 并发在途，
  // 后发起的请求应胜出。没有它，先发起的慢响应会晚返回并把控件值/归属 ref 覆盖
  // 成旧会话——mode chip 随即显示全局 fallback 而非新会话实测值（串台/陈旧覆盖，
  // 与聊天页 modeState epoch 修复同款竞态）。序号只对发起时仍归属当前会话的请求
  // 发放（claimNativeControlsRefreshId）：已切走的陈旧请求反正会被归属检查丢弃，
  // 占用序号反而会把当前会话在途的权威刷新顶成过期且无人补发。
  const nativeControlsRequestRef = useRef(0);
  // code 会话权限模式全局偏好（{ last_mode, yolo_confirmed }，null=未拉到）：
  // 驱动草稿态/刷新途中的默认 mode 展示，以及首次切 yolo 的一次性确认门。
  const [codePermPrefs, setCodePermPrefs] = useState(null);
  // 待确认的 yolo 切换请求（{ draft }）；非 null 时渲染确认卡。
  const [pendingYoloSwitch, setPendingYoloSwitch] = useState(null);
  // The confirmation card's generation (same contract as the chat lane's pendingChatYoloDialogGenRef,
  // added in the round-10 review): bumped once per gate open and per session switch; when the in-flight
  // confirm_code_yolo return settles, a generation mismatch invalidates the whole order — never clear a newer
  // dialog nor continue an abandoned older confirmation (M4 targeting stays safe; this narrows "casually arming an abandoned session + swallowing the new card").
  const pendingYoloDialogGenRef = useRef(0);
  const [yoloConfirmBusy, setYoloConfirmBusy] = useState(false);
  // Same-tick latch (round-13 review, same as the chat lane's chatYoloConfirmBusyRef):
  // state commits one render late — two clicks inside one commit frame both
  // pass the `yoloConfirmBusy` check and dispatch duplicate invokes. The ref
  // flips synchronously at entry and releases in finally.
  const yoloConfirmBusyRef = useRef(false);
  // 知识库集合列表与 embedding 安装态由 ComposerKbSelector 内部经 bridge.knowledge
  // （kb_collection_list / kb_model_status，全局只读、不带会话）自行加载，代码页
  // 不再重复拉取（PR #214 统一底栏控件时移除 nativeKb* 本地变量）。
  // Only the native session's authoritative controls identify its model.
  // bs belongs to the chat workspace: reuse its shared model catalog, never
  // its active/effective model or provider, which describe a different
  // session. A stale controls owner or an unloaded model yields no context
  // (the error text's own provider signal still applies). Deps are the
  // consumed references only, so streaming notifies do not re-project.
  const nativeModelServiceLanguage = bs && bs.settings && bs.settings.language;
  const nativeControlsOwner = nativeControlsSessionRef.current;
  const nativeSavedModels = bs && bs.savedModels;
  const nativeModelServiceState = useMemo(
    () => nativeModelServiceContext(activeId, nativeControlsOwner, nativeControls.modelId, nativeSavedModels),
    [activeId, nativeControlsOwner, nativeControls.modelId, nativeSavedModels],
  );
  nativeEventContextRef.current = {
    language: nativeModelServiceLanguage,
    modelServiceState: nativeModelServiceState,
  };
  const nativeProjection = useMemo(
    () => (isNativeAgent ? projectNativeLane(activeNativeLane, activeId, {
      // Same as the main chat ChatView: the timeline error card's friendly
      // copy is built in the UI language; the provider label comes from the
      // native session's own controls (nativeModelServiceState above), and a
      // provider signal in the error text itself still wins.
      language: nativeModelServiceLanguage,
      modelServiceState: nativeModelServiceState,
    }) : null),
    // nativeLaneTick 是 lane 内容变化的版本号（lane 本体是可变对象，靠 tick 触发重投影）。
    // eslint-disable-next-line react-hooks/exhaustive-deps -- tick is the version counter of the mutable lane object; it must stay in deps to trigger re-projection
    [isNativeAgent, activeNativeLane, activeId, nativeLaneTick, nativeModelServiceLanguage, nativeModelServiceState],
  );
  const visibleTurns = useMemo(
    () => (isNativeAgent
      ? (nativeProjection ? nativeProjection.turns : EMPTY_CONVERSATION_TURNS)
      : projection.turns),
    [isNativeAgent, nativeProjection, projection.turns],
  );
  const busy = isNativeAgent
    ? Boolean(activeNativeLane && activeNativeLane.busy)
    : projection.turns.some(turn => turn.status === 'running');
  // The per-second clock lives in the display subtrees (ConversationTurnView's internal
  // useConversationSecondClock, ConversationTimeline's LiveConversationActivityIndicator),
  // so busy no longer re-renders the whole view at 1Hz; no top-level `now` is passed down.
  // 「回退到第 N 轮」入口（仅原生代码车道）：checkpoint 列表 + turn 边界对齐。
  // 回退编排（rewind_to_turn）由 confirmRewind 发起；成功后走既有 loadSession
  // 重载（磁盘对话已截断、engine 已被后端回收重注水）。refreshKey 含 busy 边沿：
  // 新 turn 的快照在 turn 开始时由 Rust 写入，发送瞬间的拉取可能拿到旧列表，
  // busy→idle（turn 完成）重拉后入口变体才收敛（联调 Bug A）。ACP 车道与聊天页
  // 不渲染入口（设计 §7）。
  const rewindCheckpoints = useSessionCheckpoints({
    sessionId: activeId,
    enabled: isNativeAgent && Boolean(activeId),
    refreshKey: checkpointRefreshKey({ turnCount: visibleTurns.length, busy }),
  });
  const rewindEntries = useMemo(
    () => (isNativeAgent ? rewindEntriesByTurnId(visibleTurns, rewindCheckpoints.checkpoints) : new Map()),
    [isNativeAgent, visibleTurns, rewindCheckpoints.checkpoints],
  );
  // 待确认的回退目标（{ keepTurns, checkpoint, conversationOnly }）；非 null 时渲染确认弹窗。
  const [rewindTarget, setRewindTarget] = useState(null);
  const [rewindError, setRewindError] = useState('');
  const [rewinding, setRewinding] = useState(false);
  // 回退/撤销是全局单 flight：in-flight 按 sessionId 记账到 ref（state 只是
  // UI 镜像）。切会话的复位 effect 只清 UI 标志；旧 promise 的 finally 仅在
  // ref 仍指向本次调用时才清——否则 A 在途时切 B 发起回退，A settle 的
  // finally 会把 B 的守卫标志抹掉（评审 M2）。
  const rewindInFlightRef = useRef(null);
  const rewindUndoInFlightRef = useRef(null);
  // Arming record for the authoritative reload (review A4 P3-1): { sessionId, token } —
  // written when rewind/undo arms; if that invoke is rejected, disarm
  // compare-and-clears on this token. The global single flight (the two refs
  // above) keeps only one flow in flight at a time, so an overwrite invalidates it.
  const rewindArmTokenRef = useRef(null);
  // 「撤销回退」：入口可见性由 rewindCheckpoints.undoState（rewind_undo_state）
  // 驱动，null 不渲染。确认弹窗由本地条目副本 rewindUndoEntry 驱动（打开时快照
  // undoState）——后端可反悔状态会因 refreshKey 边沿/记录消费随时变 null，若
  // 弹窗直接挂在其上，「撤销已生效但重载失败」的重试窗口会被边沿击穿（弹窗关、
  // 错误吞、重试通道丢）。reloadFailed 重试期内弹窗与 undoState 生命周期解耦。
  const rewindUndoState = rewindCheckpoints.undoState;
  const [rewindUndoEntry, setRewindUndoEntry] = useState(null);
  const [rewindUndoError, setRewindUndoError] = useState('');
  const [rewindUndoing, setRewindUndoing] = useState(false);
  useEffect(() => {
    // 可反悔状态消失（回退后发了新轮/记录被消费）时收回弹窗；reloadFailed
    // 重试窗口豁免（弹窗由本地副本驱动，重试只补重载、不再发 undo）。
    if (!rewindUndoAvailable(rewindUndoState)) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- one-shot mirror of the undo-state lifecycle; same pattern as the session-switch reset below
      setRewindUndoEntry(current => (current && current.reloadFailed ? current : null));
    }
  }, [rewindUndoState]);
  // Equivalent to [...visibleTurns].reverse().find(status === 'running'): scan backwards for the last
  // running turn, memoized on the turns reference (both turns branches come from memoized projections,
  // and the draft empty state uses the module-level constant array), so no reversed copy is rebuilt per render.
  const activeConversationTurn = useMemo(() => {
    for (let index = visibleTurns.length - 1; index >= 0; index -= 1) {
      if (visibleTurns[index].status === 'running') return visibleTurns[index];
    }
    return null;
  }, [visibleTurns]);
  // 原生车道底栏控件的展示值（归属保护：refresh 返回前按默认/暂存显示；
  // 默认 = 全局 code_last_mode，从未用过 code 模式 → Plan 只读）。
  const nativeDraftControlsHandoff = nativeDraftControlsHandoffRef.current?.sessionId === activeId
    ? nativeDraftControlsHandoffRef.current.controls
    : null;
  const nativeModeValue = resolveNativeModeValue({
    activeId,
    controlsSessionId: nativeControlsSessionRef.current,
    controlsMode: nativeControls.mode,
    draftMode: nativeDraftControls.mode,
    handoffMode: nativeDraftControlsHandoff?.mode,
    prefs: codePermPrefs,
  });
  // Per-session "ask on guardrail hit" display value (tri-mode): ownership protection like mode —
  // pre-refresh returns / a previous session's controls never bleed across; draft state and mid-switch display on (backend default_true).
  const nativeAskOnGuardrail = activeId && nativeControlsSessionRef.current === activeId
    ? nativeControls.askOnGuardrail !== false
    : true;
  const nativeModelChoices = visibleUserModels((bs && bs.savedModels) || [])
    .map(model => ({ value: model.id, name: selectorMainLabel(model, t) || model.id }));
  const nativeSessionModelId = resolveNativeModelId({
    activeId,
    controlsSessionId: nativeControlsSessionRef.current,
    controlsModelId: nativeControls.modelId,
    draftModelId: nativeDraftControls.modelId,
    handoffModelId: nativeDraftControlsHandoff?.modelId,
  });
  const nativeMountedId = activeId
    ? (nativeControlsSessionRef.current === activeId
      ? nativeControls.mountedId
      : (nativeDraftControlsHandoff?.mountedId ?? null))
    : (nativeDraftControls.mountedId ?? null);
  const nativeMultiAgentSelected = activeId
    ? (nativeControlsSessionRef.current === activeId
      ? Boolean(nativeControls.multiAgent)
      : Boolean(nativeDraftControlsHandoff?.multiAgent))
    : Boolean(nativeDraftControls.multiAgent);
  // Existing sessions use the backend SessionPolicy result. A Pinvou draft is
  // known to become a native Code session, so it may stage the same control
  // before a session id exists.
  const nativeMultiAgentAvailable = activeId
    ? (nativeControlsSessionRef.current === activeId && Boolean(nativeControls.multiAgentAvailable))
    : isNativeAgent;
  const nativeMultiAgentEnabled = nativeMultiAgentAvailable && nativeMultiAgentSelected;
  const activeAgentName = activeSession?.agent_name
    || agents?.find(agent => agent.agent_id === activeAgentId)?.agent_name
    || (activeAgentId === 'pinvou' ? '品悟' : activeAgentId === 'claude' ? 'Claude Code' : activeAgentId === 'kimi' ? 'Kimi' : 'Codex');
  const activeAgentIdRef = useRef(activeAgentId);
  activeAgentIdRef.current = activeAgentId;
  const rememberScrollBeforeRightPanelChange = useCallback(() => {
    rightPanelScrollRef.current = captureConversationScrollPosition(
      scroller.current,
      autoScrollRef.current,
    );
  }, []);
  const closeSubagentPanel = useCallback(() => {
    rememberScrollBeforeRightPanelChange();
    setSubagentPanel(null);
  }, [rememberScrollBeforeRightPanelChange]);
  const toggleWorkspacePanel = useCallback(() => {
    rememberScrollBeforeRightPanelChange();
    if (workspaceOpen && workspaceDockActive) {
      setWorkspaceOpen(false);
      return;
    }
    setWorkspaceOpen(true);
    setWorkspaceDockActivation(value => value + 1);
  }, [rememberScrollBeforeRightPanelChange, workspaceDockActive, workspaceOpen]);
  const closeWorkspacePanel = useCallback(() => {
    rememberScrollBeforeRightPanelChange();
    setWorkspaceOpen(false);
  }, [rememberScrollBeforeRightPanelChange]);
  // Aux chat panel: the same persistent, Q&A-only, one-per-task conversation
  // as the work-mode task page (bridge.auxChat, restrictTools; it never
  // touches the code session's execution or context). Unlike subagentPanel:
  // it does not close when switching code sessions — the panel rebinds itself
  // by sessionId; in draft state (no activeSession) the panel hides with its
  // mount condition and restores automatically once the session is ready.
  // auxChatDockActive is the panel's real visibility in the dock (same as
  // workspaceDockActive): when covered by the workspace panel the entry
  // button does not highlight, and clicking it again brings the panel to
  // the front.
  const [auxChatPanel, setAuxChatPanel] = useState(null);
  const [auxChatDockActive, setAuxChatDockActive] = useState(false);
  const openAuxChatPanel = useCallback(() => {
    rememberScrollBeforeRightPanelChange();
    setAuxChatPanel(current => ({ openTick: (current?.openTick || 0) + 1 }));
  }, [rememberScrollBeforeRightPanelChange]);
  const closeAuxChatPanel = useCallback(() => {
    rememberScrollBeforeRightPanelChange();
    setAuxChatPanel(null);
  }, [rememberScrollBeforeRightPanelChange]);
  // When the mount condition (auxChatPanel && activeSession && isNativeAgent
  // && bridge.available && bridge.auxChat, see the panel mount point below)
  // goes away, the panel unmounts outright,
  // and RightDockPanel's onActiveChange has no unmount cleanup, so the
  // highlight would linger; reset it synchronously here when the mount
  // condition drops, and once the session is back the panel re-mounts and
  // reports its real visibility again. isNativeAgent is part of the condition:
  // switching to an external-ACP agent must unmount the panel, not leave it
  // rebound to a session the side chat must not answer on. The bridge
  // conjuncts keep the gate identical to the entry button and the sessionId
  // prop (round-25 minor consistency note).
  useEffect(() => {
    if (auxChatPanel && activeSession && isNativeAgent && bridge.available && bridge.auxChat) return;
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously reset dock highlight when the panel unmounts; one-shot mirror, same pattern as the subagent reset below
    setAuxChatDockActive(false);
  }, [auxChatPanel, activeSession, isNativeAgent]);
  useLayoutEffect(() => {
    const snapshot = rightPanelScrollRef.current;
    if (!snapshot) return;
    rightPanelScrollRef.current = null;
    const element = scroller.current;
    if (!element) return;
    restoreConversationScrollPosition(element, snapshot);
    lastScrollTopRef.current = element.scrollTop;
    lastScrollHeightRef.current = element.scrollHeight;
    if (snapshot.stickToBottom) {
      autoScrollRef.current = true;
      setShowScrollBottom(false);
    }
  }, [auxChatPanel, subagentPanel, workspaceDockActivation, workspaceOpen]);
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously collapse the subagent panel on session switch; one-shot mirror
    setSubagentPanel(null);
    setRewindTarget(null);
    setRewindError('');
    setRewindUndoEntry(null);
    setRewindUndoError('');
    // in-flight 标志一并复位：回退/撤销进行中切会话时，旧 promise 的 UI 写入
    // 已被 activeIdRef 守卫拦住，标志留着只会把新会话的入口一直禁用。
    setRewinding(false);
    setRewindUndoing(false);
  }, [activeId]);
  useEffect(() => {
    if (typeof window === 'undefined' || !isNativeAgent) return;
    const onOpen = (event) => {
      const detail = event && event.detail;
      const sessionId = detail && detail.sessionId;
      if (!detail?.agentId || !activeIdRef.current) return;
      if (sessionId && sessionId !== activeIdRef.current) return;
      rememberScrollBeforeRightPanelChange();
      setSubagentPanel(current => ({
        agentId: detail.agentId,
        selectionRequestId: (current?.selectionRequestId || 0) + 1,
      }));
    };
    window.addEventListener('pinvou:open-subagent', onOpen);
    return () => window.removeEventListener('pinvou:open-subagent', onOpen);
  }, [isNativeAgent, rememberScrollBeforeRightPanelChange]);
  const { acceptStatus, refreshStatus } = useAcpAgentStatus(activeAgentIdRef, setStatus);
  const activeStatus = status?.agent_id === activeAgentId ? status : null;
  // Runtime-source suffix in the account menu: computed once per render; the
  // JSX call sites null-check and reuse this value.
  const activeRuntimeSourceLabel = runtimeSourceLabel(activeStatus, codexCopy);
  const activeRuntimeOperation = (activeAgentId && runtimeOperations && runtimeOperations[activeAgentId]) || '';
  const activeRuntimeBusy = Boolean(activeRuntimeOperation);
  const activeRuntimeError = runtimeErrors[activeAgentId] || '';
  const serviceFailure = useMemo(() => {
    const latestCompleted = [...events]
      .reverse()
      .find(envelope => envelope?.event?.type === 'turn_completed');
    return classifyAcpServiceFailure(latestCompleted);
  }, [events]);
  const visibleServiceFailure = serviceFailure?.key === dismissedFailureKey
    ? null
    : serviceFailure;
  // Adapter stderr can appear here; always redact it before display, as for turn errors.
  const runtimeNotice = useMemo(() => {
    const notice = latestAgentRuntimeNotice(events);
    if (!notice) return null;
    return {
      ...notice,
      detail: timelineDisplayError(notice.detail, { language: acpModelServiceLanguage }) || '',
    };
  }, [events, acpModelServiceLanguage]);
  const visibleRuntimeNotice = runtimeNotice?.key === dismissedNoticeKey
    ? null
    : runtimeNotice;
  const workspaceUnavailable = Boolean(
    activeSession
      && activeSession.workspace_kind === 'project'
      && activeSession.workspace_available === false,
  );
  const attachmentKey = activeId || DRAFT_ATTACHMENT_KEY;
  // Stable identity across renders keeps composerSendBlockers' useMemo deps
  // from churning in the no-draft state.
  const attachments = useMemo(
    () => attachmentDrafts[attachmentKey] || [],
    [attachmentDrafts, attachmentKey],
  );
  const workspaceReferences = workspaceReferenceDrafts[attachmentKey] || [];
  const sessionReady = isNativeAgent
    ? (!activeId || Boolean(activeNativeLane && activeNativeLane.hydrated))
    : (!activeId || (sessionInfoSessionId === activeId && Boolean(sessionInfo)));
  const sessionSyncing = Boolean(activeId && !sessionReady && sessionLoading);
  // Unified derivation of the send-blocking factors: the send-button disabled state, the native voice send guard
  // (canSendNativeVoiceTask), and the send() guard are three entries each reading the subset they need; the predicate
  // is written only here, avoiding three-way drift (the voice channel originally missing 'uploading' attachments
  // was exactly such drift).
  // Additional per-entry rules (the button's editPreview/empty-content disabling, send's error copy, etc.) remain in their own channels.
  const composerSendBlockers = useMemo(() => ({
    busy,
    working: working || activeRuntimeBusy,
    configApplying: Boolean(configApplying),
    sessionNotReady: Boolean(activeId && !sessionReady),
    sessionSyncing,
    noSendTarget: !activeId && !draftWorkspacePath,
    workspaceUnavailable,
    pendingAttachment: attachments.some(isPendingAcpAttachment),
    authMissing: !isNativeAgent && (!activeStatus || !activeStatus.authenticated),
    setupMissing: !isNativeAgent && (!activeStatus || !activeStatus.installed || !activeStatus.authenticated),
  }), [activeId, activeRuntimeBusy, activeStatus, attachments, busy, configApplying, draftWorkspacePath, isNativeAgent, sessionReady, sessionSyncing, working, workspaceUnavailable]);
  const deviceFileUploadAvailable = can('deviceFileUpload');
  const runtimeManagementAvailable = [
    'install_acp_agent',
    'login_acp_agent',
    'switch_acp_agent_account',
  ].every(canInvoke);
  const providerManagementAvailable = [
    'list_acp_providers',
    'set_codex_acp_session_provider',
  ].every(canInvoke);

  function applySessionInfo(info, sessionId = activeIdRef.current) {
    if (sessionId !== activeIdRef.current) return info;
    setSessionInfo(info);
    setSessionInfoSessionId(sessionId || null);
    const agentId = activeAgentIdRef.current;
    const snapshot = rememberDraftControls(agentId, info);
    if (snapshot) {
      setDraftControlsCache(current => ({ ...current, [agentId]: snapshot }));
    }
    return info;
  }

  function beginAcpConfigOperation(sessionId, key) {
    const operation = acpConfigOperationTracker.begin(sessionId, key);
    setAcpConfigOperation(operation);
    return operation;
  }

  function canApplyAcpConfigOperation(operation) {
    return operation?.sessionId === activeIdRef.current
      && acpConfigOperationTracker.isCurrent(operation);
  }

  function finishAcpConfigOperation(operation) {
    if (!acpConfigOperationTracker.finish(operation)) return;
    setAcpConfigOperation(current => current?.token === operation.token ? null : current);
  }

  function beginAcpSendOperation(sessionId) {
    const operation = acpSendOperationTracker.begin(sessionId || DRAFT_ATTACHMENT_KEY, 'send');
    setAcpSendOperation(operation);
    return operation;
  }

  function canApplyAcpSendOperation(operation) {
    return operation?.sessionId === (activeIdRef.current || DRAFT_ATTACHMENT_KEY)
      && acpSendOperationTracker.isCurrent(operation);
  }

  function finishAcpSendOperation(operation) {
    if (!acpSendOperationTracker.finish(operation)) return;
    setAcpSendOperation(current => current?.token === operation.token ? null : current);
  }

  function stageDraftConfigSelection(patch) {
    setDraftConfigSelections(current => {
      const prev = current[draftAgentId] || {};
      const next = {
        model: patch.model === undefined ? prev.model : patch.model,
        mode: patch.mode === undefined ? prev.mode : patch.mode,
        configs: { ...prev.configs, ...patch.configs },
      };
      return { ...current, [draftAgentId]: next };
    });
  }

  // 首次发送创建会话后，把草稿态预选的模型/权限模式/配置应用到新会话。
  // 以新会话实际上报的 config_options 为准自适应：走 config 的项用 set_config_option，
  // 否则退回 set_model/set_mode；与当前值相同或会话未暴露的项跳过。
  async function applyDraftConfigSelections(targetId, info, staged, canReportError = () => true) {
    if (!staged) return info;
    let current = info || null;
    const currentOptionValue = (configId) => {
      const options = current && Array.isArray(current.config_options) ? current.config_options : [];
      const option = options.find(item => item && item.id === configId);
      return option ? String(option.currentValue ?? '') : null;
    };
    try {
      if (staged.model) {
        const viaConfig = currentOptionValue('model') !== null;
        const currentValue = viaConfig
          ? currentOptionValue('model')
          : String(current && current.current_model_id || '');
        if (String(staged.model) !== currentValue) {
          current = viaConfig
            ? await setAcpConfigOption(targetId, 'model', staged.model)
            : await setAcpModel(targetId, staged.model);
        }
      }
      if (staged.mode) {
        const viaConfig = currentOptionValue('mode') !== null;
        const currentValue = viaConfig
          ? currentOptionValue('mode')
          : String(current && current.modes && current.modes.currentModeId || '');
        if (String(staged.mode) !== currentValue) {
          current = viaConfig
            ? await setAcpConfigOption(targetId, 'mode', staged.mode)
            : await setAcpMode(targetId, staged.mode);
        }
      }
      for (const [configId, valueId] of Object.entries(staged.configs || {})) {
        const optionValue = currentOptionValue(configId);
        if (optionValue === null || optionValue === String(valueId)) continue;
        current = await setAcpConfigOption(targetId, configId, valueId);
      }
    } catch (err) {
      if (canReportError()) showError(err);
    }
    return current;
  }

  /// 拉取原生会话的模型/知识库/模式状态（全部 per-session 命令，显式 sessionId）。
  async function refreshNativeControls(sessionId) {
    // 发起时已不归属当前会话的刷新注定被提交前的归属检查丢弃，不得占用序号——
    // 否则它会把当前会话在途的权威刷新顶成过期且无人补发（跨会话抢占）。
    const claimed = claimNativeControlsRefreshId({
      sessionId,
      activeId: activeIdRef.current,
      latestRequestId: nativeControlsRequestRef.current,
    });
    nativeControlsRequestRef.current = claimed.latestRequestId;
    const requestId = claimed.requestId;
    const [modelId, mountedId, modeState] = await Promise.all([
      invoke('get_session_model_id', { sessionId }).catch(() => null),
      invoke('session_mounted_collection', { sessionId }).catch(() => null),
      invoke('get_mode_state', { sessionId }).catch(() => null),
    ]);
    const controls = {
      modelId: modelId || null,
      mountedId: mountedId ?? null,
      // 读取失败兜底走全局默认（首次使用 → Plan 只读），不回退写死 yolo。
      mode: (modeState && modeState.mode) || nativeModeFallback(codePermPrefs),
      // 权威读回（zhuowp 04:06Z P2 第三项）：只有会话真实物化
      // （session_present）且读取成功时才携带模式值——显示兜底与缺失会话
      // 的 resolved 默认都不是对本次切换写入的权威回读，回执判别只信这个
      // 字段；display `mode` 保持兜底语义不变。
      modeReadback: modeState && modeState.session_present ? (modeState.mode ?? null) : null,
      multiAgent: Boolean(modeState && modeState.multi_agent),
      multiAgentAvailable: Boolean(modeState && modeState.multi_agent_available),
      // Per-session "ask on guardrail hit" (tri-mode): backend default_true; on read failure / older
      // backends without the key, display on — never flip the toggle off.
      askOnGuardrail: modeState ? modeState.ask_on_guardrail !== false : true,
    };
    // 请求期间可能切换会话；旧响应不得覆盖新会话的模型/模式/多智能体展示。
    if (!canApplyNativeControlsRefresh({
      requestId,
      latestRequestId: nativeControlsRequestRef.current,
      sessionId,
      activeId: activeIdRef.current,
    })) {
      return controls;
    }
    setNativeControls(controls);
    nativeControlsSessionRef.current = sessionId;
    return controls;
  }

  /// 拉取全局 code 权限偏好（last_mode / yolo_confirmed）：草稿态默认 mode
  /// 与 yolo 一次性确认门的事实源。启动、进/出会话与每次切换后刷新。
  async function refreshCodePermPrefs() {
    const prefs = await invoke('get_code_permission_prefs').catch(() => null);
    if (prefs) setCodePermPrefs(prefs);
    return prefs;
  }

  // 启动时拉一次全局 code 权限偏好（草稿态默认 mode + yolo 确认门）。
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- fetch global permission prefs once on mount; afterwards refreshed in place by switch/confirm paths
    refreshCodePermPrefs();
    // 仅挂载拉取一次；后续由切换/确认路径就地刷新。
  }, []);

  /// 草稿态暂存的控件选择在新会话上应用；失败报错不静默（逐个应用，多智能体最后）。
  /// 任一步失败即整体失败：清空暂存并上抛，由 sendNative 外层 catch 兜住（会话已创建，
  /// 保留半份暂存会在下次创建会话时把过期的部分选择悄悄应用，形成孤儿暂存）。
  function clearNativeDraftControls(staged) {
    setNativeDraftControls(current => current === staged ? {} : current);
    if (nativeDraftControlsHandoffRef.current?.controls === staged) {
      nativeDraftControlsHandoffRef.current = null;
    }
  }

  async function persistNativeDraftControls(sessionId, staged) {
    // biome-ignore lint/suspicious/noPrototypeBuiltins: Safari 14 floor: Object.hasOwn is unavailable; this call is already the safe form
    const hasMultiAgentSelection = Object.prototype.hasOwnProperty.call(staged, 'multiAgent');
    const hasStaged = staged.modelId || staged.mountedId != null || staged.mode || hasMultiAgentSelection;
    if (!hasStaged) return false;
    try {
      if (staged.modelId) {
        await invoke('set_session_model', { sessionId, modelId: staged.modelId });
      }
      if (staged.mountedId != null) {
        await invoke('session_mount_collection', { sessionId, collectionId: staged.mountedId });
      }
      // All three staged mode directions must be applied: plan (global first-use / last_mode
      // memory), yolo (last_mode memory), and auto (tri-mode per-action approval mode) — applying
      // only some directions silently drops the others' staging (v3.5 added auto: the previous two branches missed the per-action approval mode).
      // The switch commands return { state, persist_error } (review
      // round-r8 follow-up P2): the switch IS effective, a persist_error
      // means the sidecar write failed — surface the unsaved note instead
      // of silently reporting a saved staging.
      // Only an explicitly staged mode issues a mode command: hasStaged
      // also accepts model-, collection- and multi-agent-only drafts, and
      // those control-only drafts previously issued NO mode write — a
      // catch-all final arm would overwrite the session's resolved
      // Plan/Yolo default with Auto (review round-r8 follow-up-2 P2,
      // J's execution-level repro on modelId/mountedId/multiAgent-only
      // drafts).
      const modeOutcome = staged.mode === 'plan'
        ? await invoke('set_plan_mode_next', { sessionId })
        : staged.mode === 'yolo'
        ? await invoke('exit_plan_to_yolo', { sessionId })
        : staged.mode === 'auto'
        ? await invoke('set_session_mode', { sessionId, mode: 'auto' })
        : null;
      if (modeOutcome && modeOutcome.persist_error) {
        // durabilityNotice: session creation hydrates immediately after this append,
        // and hydration wipes live-only system items — the unsaved-write fact must
        // survive the wipe (round-32 m3).
        appendNativeSystemItem(getNativeLane(sessionId), codexCopy.modePersistFailed + modeOutcome.persist_error, { durabilityNotice: true });
        // Materialization happens before any turn, so without the bump the
        // unsaved note only appears once a later lane event happens to fire
        // (round-16 review).
        setNativeLaneTick(tick => tick + 1);
      }
      if (hasMultiAgentSelection) {
        await invoke('set_multi_agent_mode', {
          sessionId,
          enabled: Boolean(staged.multiAgent),
        });
      }
    } catch (err) {
      // 会话已经创建且部分配置可能已生效：清空暂存避免未来复用过期选择，
      // 错误继续上抛，由 sendNative 的 catch 提示用户并恢复输入框文本。
      clearNativeDraftControls(staged);
      throw err;
    }
    return true;
  }

  /// switchNativeModel / mountNativeKb / unmountNativeKb 的共用骨架：草稿态暂存
  /// 到 draft controls（建会话时持久化），已物化会话则调用对应命令并刷新控件。
  /// set_session_model 会 evict 该会话 engine，lane busy 时由控件禁用兜底。
  async function applyNativeControlChange({ sessionId, draftControls, command, args }) {
    if (!sessionId) {
      setNativeDraftControls(current => ({ ...current, ...draftControls }));
      return;
    }
    setError('');
    try {
      await invoke(command, { sessionId, ...args });
      await refreshNativeControls(sessionId);
    } catch (err) { showError(err); }
  }

  async function switchNativeModel(sessionId, modelId) {
    return applyNativeControlChange({
      sessionId,
      draftControls: { modelId },
      command: 'set_session_model',
      args: { modelId },
    });
  }

  async function switchNativeMultiAgent(enabled) {
    if (!nativeMultiAgentAvailable) return;
    if (!activeId) {
      setNativeDraftControls(current => ({ ...current, multiAgent: Boolean(enabled) }));
      return;
    }
    if (busy || working) return;
    const targetSessionId = activeId;
    const previous = nativeMultiAgentEnabled;
    setError('');
    setWorking(true);
    setConfigApplying('multiagent');
    setNativeControls(current => ({ ...current, multiAgent: Boolean(enabled) }));
    try {
      await invoke('set_multi_agent_mode', { sessionId: targetSessionId, enabled: Boolean(enabled) });
      await refreshNativeControls(targetSessionId);
    } catch (err) {
      // 请求期间可能已切换会话：只有仍是目标会话时才回滚旧值，否则交给
      // 新会话自身的 refresh 覆盖，避免把上一会话的值串写进当前会话。
      if (targetSessionId === activeIdRef.current) {
        setNativeControls(current => ({ ...current, multiAgent: previous }));
      }
      showError(err);
    } finally {
      setWorking(false);
      setConfigApplying('');
    }
  }

  async function mountNativeKb(collectionId) {
    return applyNativeControlChange({
      sessionId: activeId,
      draftControls: { mountedId: collectionId },
      command: 'session_mount_collection',
      args: { collectionId },
    });
  }

  async function unmountNativeKb() {
    return applyNativeControlChange({
      sessionId: activeId,
      draftControls: { mountedId: null },
      command: 'session_unmount_collection',
      args: {},
    });
  }

  /// Plan↔Yolo 只改变后续 turn 使用的模式。正在运行的 turn 保持提交时捕获
  /// 的模式并继续流式输出，切换权限配置不应隐式取消用户的回答。
  ///
  /// 首次切 yolo 的一次性确认门（全局记忆，产品已拍板）：未确认先弹卡，
  /// 【确认】调 confirm_code_yolo 写入全局标志后按原路径切换；【取消】留在
  /// 当前 mode。确认是 UI 层语义，后端 exit_plan_to_yolo 不强制门控。
  async function switchNativeMode(target, { isPlan } = {}) {
    // The one-time Yolo confirmation gate applies to any switch into Yolo (v3.5 fix: in the old
    // two-mode era the gate only hung on plan→yolo; after tri-mode, Auto → Yolo no longer detours
    // through Plan, so the same gate must cover the direct path). Yolo→Yolo is intercepted by the chip's same-mode early return.
    // Round-31 review (zhuowp 5854578975 P2): the preference lookup below is
    // async, and a session switch inside that window both advances the dialog
    // generation and clears any card (the switch-discards-confirmation
    // contract). Capture the generation BEFORE the first await and discard an
    // invalidated result before opening a card or continuing the switch — the
    // late reply of a departed session must not reopen its discarded
    // confirmation (its confirm would still arm that departed session), the
    // same contract the confirm-save fence enforces on the confirm reply.
    const genAtEntry = pendingYoloDialogGenRef.current;
    if (target === 'yolo') {
      const prefs = await refreshCodePermPrefs();
      if (pendingYoloDialogGenRef.current !== genAtEntry) return;
      if (needsYoloConfirmation(prefs)) {
        // M4: the gate captures the originating session at entry (the chat lane's
        // pendingChatYoloSwitchSidRef contract) — the confirmation may return after a session
        // switch, so the landing must still be the session the gate popped on, never the
        // live-active at confirm time (a session that never saw the gate).
        // fromAuto pins the origin mode (the chat lane's action.via contract): the Auto→Yolo
        // direct path and the Plan→Yolo return each go back to their originating command family after confirmation, keeping the two equivalent paths from silently diverging later.
        pendingYoloDialogGenRef.current += 1;
        setPendingYoloSwitch({ draft: !activeId, sid: activeId || null, fromAuto: !isPlan });
        return;
      }
    }
    await performNativeModeSwitch(target, { isPlan });
  }

  /// Stage the draft mode choice: staged locally (applied when a session is
  /// created) + refresh the code lane global default (two-lane semantics:
  /// draft switches write the global; switches in already-materialized
  /// sessions never touch it).
  function stageDraftMode(target) {
    setNativeDraftControls(current => ({ ...current, mode: target }));
    invoke('set_mode_default', { lane: 'code', mode: target })
      .then(() => refreshCodePermPrefs())
      .catch(err => showError(err));
  }

  /// mode chip 切换的实际执行路径（不含 yolo 确认门）。
  /// `targetSessionId` explicitly pins the target session (M4: used by the gate's confirm return) —
  /// the default reads live-active, matching the old behavior; a non-current target is switched without
  /// refreshing this session's controls (the authoritative chat:mode_changed broadcast converges per session ownership on its own).
  async function performNativeModeSwitch(target, { isPlan } = {}, targetSessionId) {
    const sid = (typeof targetSessionId === 'string' && targetSessionId)
      ? targetSessionId
      : activeId;
    if (!sid) {
      // Web drafts likewise never land Auto (round-19 review M1, the same guard as ChatView's draft
      // arm): the materialization surface below blocks Auto on the web explicitly, and letting a draft
      // through would write the lane global default to auto — every future unbound session would
      // materialize into the Auto dead-end behind the web send gate. autoRowDisabled already grays
      // the menu row in all web states (including draft); this covers non-menu entries.
      if (target === 'auto' && isWeb) return;
      stageDraftMode(target);
      return;
    }
    const isActiveTarget = sid === activeId;
    // Failure-triage anchor (review item 3): the pre-dispatch mode of the
    // pinned target, captured BEFORE the invoke. The chip click path always
    // satisfies the ownership check; faces without a pinned target (the
    // gate's confirm return to a non-active session, a controls refresh not
    // yet landed) keep the conservative plain failure receipt.
    const preMode = (isActiveTarget && nativeControlsSessionRef.current === sid
      && nativeControls && nativeControls.mode) || null;
    setError('');
    try {
      // Auto (tri-mode per-action approval mode): no one-time confirmation gate (the gate is yolo-only).
      // Unified through set_session_mode.
      // Web-face parity (same as ChatView, round-14): the web has no approval-card surface, so a native
      // session's first send in Auto would be rejected by webAutoAdmissionGate — the Auto row is disabled on
      // the web (the chip row is grayed in both draft and materialized states + this fallback refuses the
      // write), avoiding routing a native session into the Auto dead-end the web face cannot serve via the
      // code page (round-19 review M1: the draft arm previously missed the guard; both arms are now aligned).
      if (target === 'auto' && isWeb) return;
      // The switch commands return { state, persist_error } (review round-r8
      // follow-up P2): the switch IS effective (the backend hot-syncs the
      // posture and broadcasts chat:mode_changed); a persist_error means the
      // sidecar write failed — surface the unsaved note while keeping the
      // effective mode, instead of discarding the outcome wholesale.
      // Explicit 'auto' guard: an unrecognized/no-op target must not fall
      // through into a mode write (review round-r8 follow-up-2 P2 — the
      // same catch-all hazard as the draft staging path).
      const switchOutcome = target === 'plan' && !isPlan
        ? await invoke('set_plan_mode_next', { sessionId: sid })
        : target === 'yolo' && isPlan
        ? await invoke('exit_plan_to_yolo', { sessionId: sid })
        // Auto → Yolo (v3.5: the old code missed this branch and Yolo clicks silently no-oped):
        // unified through set_session_mode. The confirmation gate was already applied in switchNativeMode.
        : target === 'yolo'
        ? await invoke('set_session_mode', { sessionId: sid, mode: 'yolo' })
        : target === 'auto'
        ? await invoke('set_session_mode', { sessionId: sid, mode: 'auto' })
        : null;
      if (switchOutcome && switchOutcome.persist_error) {
        appendNativeSystemItem(getNativeLane(sid), codexCopy.modePersistFailed + switchOutcome.persist_error, { durabilityNotice: true });
        setNativeLaneTick(tick => tick + 1);
      }
      if (switchOutcome && switchOutcome.ask_error) {
        appendNativeSystemItem(getNativeLane(sid), codexCopy.modeAskPersistFailed + switchOutcome.ask_error, { durabilityNotice: true });
        setNativeLaneTick(tick => tick + 1);
      }
      if (isActiveTarget) await refreshNativeControls(sid);
    } catch (err) {
      // Failure triage (review item 3, the shared handleModeSwitchFailure
      // contract): the mode commands reject in exactly two shapes — BEFORE
      // the write (ensure_mode_target_session: the session was concurrently
      // deleted between the click and the command, or a transient store read
      // failure) and AFTER it (the engine hot-sync publish). get_mode_state
      // NEVER rejects — a missing session returns a resolved default — so
      // "failed command + successful readback" alone proves nothing: the old
      // shape rendered the "switch is effective" receipt (with a
      // durabilityNotice that survives hydration) while the refreshed chip
      // itself was drawn back to the old mode. Classify on
      // preMode / requested / readback instead; ONLY a readback that left
      // the pre-dispatch mode earns the "effective but sync failed" receipt.
      // (The triage lives in its own closure: the switch dispatch above
      // already sits at the complexity gate, and a separate function owns
      // the receipt branches without changing their order or texts.)
      const renderFailureReceipt = async () => {
        try {
        // refreshNativeControls returns the controls object even when its
        // ownership check fails (reused here instead of a second IPC read).
        // The classifier consumes the AUTHORITATIVE readback only
        // (`modeReadback`: a real, materialized-session mode read) — the
        // display `mode` collapses read failures into the global-default
        // fallback and a missing session resolves a synthesized default,
        // and either substituting for the readback let a REJECTED write
        // whose fallback merely differed from the pre-switch mode earn the
        // durable "switch is effective" receipt (zhuowp 04:06Z P2, third
        // finding). A non-authoritative readback classifies 'ambiguous' —
        // the conservative plain-failure receipt.
        const refreshed = isActiveTarget ? await refreshNativeControls(sid) : null;
        const verdict = classifySwitchFailure(preMode, target, refreshed ? refreshed.modeReadback : null);
        if (verdict === 'effective') {
          appendNativeSystemItem(getNativeLane(sid), codexCopy.modeSyncFailedEffective + err, { durabilityNotice: true });
          // A standalone switch triggers no follow-up lane event, so without
          // this bump the notice sits unrendered until an unrelated event
          // (round-16 review: the tick only moves when applyNativeChatEvent
          // reports a change).
          setNativeLaneTick(tick => tick + 1);
        } else {
          // rejected (write never landed) / ambiguous (same-mode request or
          // missing readback) / unanchored (no pinned target): the plain
          // failure receipt — no "effective" claim, no durabilityNotice.
          appendNativeSystemItem(getNativeLane(sid), `${codexCopy.nativeModeSwitchFailed}${err && err.message ? err.message : err}`);
          setNativeLaneTick(tick => tick + 1);
        }
      } catch { showError(err); }
      };
      await renderFailureReceipt();
    }
  }

  /// Session-level ask-on-guardrail toggle (tri-mode): optimistic flip →
  /// set_ask_on_guardrail → refreshNativeControls authoritative re-check.
  /// On failure do NOT roll back to the value captured at request start:
  /// two opposite writes that both reject would each restore their own
  /// captured value, leaving the display at a setting neither write
  /// committed (reviewer P3). Failure takes the same refreshNativeControls
  /// authoritative re-read and converges to the backend truth; its
  /// request-id generation + ownership guard drops this stale read when the
  /// session switches or a newer authoritative refresh lands mid-flight
  /// (same generation protection as chat:mode_changed).
  async function toggleNativeAskOnGuardrail(enabled) {
    const targetSessionId = activeId;
    if (!targetSessionId) return; // draft state has no session-level toggle (follows the global default; written to the backend at materialization)
    setNativeControls(current => (nativeControlsSessionRef.current === targetSessionId
      ? { ...current, askOnGuardrail: Boolean(enabled) }
      : current));
    try {
      await invoke('set_ask_on_guardrail', { sessionId: targetSessionId, enabled: Boolean(enabled) });
      await refreshNativeControls(targetSessionId);
    } catch (err) {
      showError(err);
      await refreshNativeControls(targetSessionId);
    }
  }

  /// 确认卡【确认】：写全局 yolo 确认标志，成功后继续被中断的切换。
  async function confirmPendingYoloSwitch() {
    const pending = pendingYoloSwitch;
    if (!pending || yoloConfirmBusy || yoloConfirmBusyRef.current) return;
    // The second click of a same-tick double-click is blocked here (the ref flips synchronously, one frame before state commits).
    yoloConfirmBusyRef.current = true;
    setYoloConfirmBusy(true);
    const genAtConfirm = pendingYoloDialogGenRef.current;
    try {
      const prefs = await invoke('confirm_code_yolo');
      if (prefs) setCodePermPrefs(prefs);
      // A generation mismatch (session switched / new gate opened inside the in-flight window) invalidates
      // the whole order: do not clear the current dialog, do not continue the old confirmation (the chat lane's genAtConfirm narrowing).
      if (pendingYoloDialogGenRef.current !== genAtConfirm) return;
      setPendingYoloSwitch(null);
      if (pending.draft) {
        stageDraftMode('yolo');
      } else {
        // M4: the landing is pinned to the session captured when the gate popped — even if the confirm
        // return happens after a switch, the originating session is the one switched (live-active never saw
        // this gate card and must not be casually armed into Yolo). The origin is pinned too (the chat lane's
        // action.via contract): exit_plan_to_yolo and set_session_mode('yolo') are equivalent today; pinning
        // the Plan→Yolo return and the Auto→Yolo direct path to their originating command families keeps them from silently diverging later (drift guard).
        await performNativeModeSwitch('yolo', { isPlan: !pending.fromAuto }, pending.sid);
      }
    } catch (err) {
      showError(err);
    } finally {
      yoloConfirmBusyRef.current = false;
      setYoloConfirmBusy(false);
    }
  }

  /// Switching sessions discards the old session's yolo confirmation card (the same contract as the chat
  /// lane's [activeSessionId] effect, aligned abandon semantics): the card belongs to the session that popped
  /// the gate; left on screen after switching away it would be casually confirmed by the new session — the
  /// confirm is still pinned to the originating session by M4 (safe), but the user has abandoned that
  /// conversation, and continuing to arm it is inconsistent with the chat lane's "switch discards the card".
  /// The captured sid lives in pendingYoloSwitch; nulling it clears both. This lane's confirmation card has no separate error/generation state, so no extra reset is needed.
  useEffect(() => {
    pendingYoloDialogGenRef.current += 1;
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously close the previous session's confirm card on session switch
    setPendingYoloSwitch(null);
  }, [activeId]);

  async function refreshSessions() {
    const next = await listAcpSessions();
    const list = next || [];
    if (onSessionsChange) onSessionsChange(list);
    return list;
  }

  async function refreshAgents() {
    return refreshAcpAgentCatalog(setAgents, list => (
      isWeb || list.some(agent => agent?.agent_id === 'pinvou')
        ? list
        : [{ agent_id: 'pinvou', agent_name: '品悟' }, ...list]
    ));
  }

  // 每个 Agent 的 Provider 视图（会话级覆盖下拉与故障引导共用）。
  const [providersViews, setProvidersViews] = useState({});
  async function refreshProviders(agentId = activeAgentId) {
    if (!agentId || !providerManagementAvailable) return null;
    try {
      const next = await invoke('list_acp_providers', { agent: agentId });
      setProvidersViews(current => ({ ...current, [agentId]: next }));
      return next;
    } catch {
      return null;
    }
  }
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously write this agent's Provider view cache on the agent switch edge
    if (activeAgentId) refreshProviders(activeAgentId);
    // activeAgentId 变化时刷新一次即可；切换/回退后由调用方显式刷新。
    // eslint-disable-next-line react-hooks/exhaustive-deps -- refresh only on the agent switch edge; refreshProviders reference changes must not retrigger fetching
  }, [activeAgentId]);
  const activeProvidersView = providersViews[activeAgentId] || null;
  // Relay activation: an explicit session-level override (sessionControlsInfo
  // .provider) wins; otherwise the agent's current global provider applies.
  // The Rust side restarts an agent's sessions whenever the global provider
  // switches, so active sessions without an explicit override do follow the
  // global provider and must keep the relay filtering. Drafts have no session
  // snapshot and use the same global fallback. The kimi and codex relay
  // branches both derive from this single relayProviderId.
  const relayProviderId = (sessionControlsInfo && sessionControlsInfo.provider)
    || (activeProvidersView && activeProvidersView.currentProviderId)
    || null;
  // When the Kimi relay is active, keep only the managed pv-* entries in the model list: the writer keeps
  // the official login model table by design and the CLI reports it anyway; listing everything would make users think they are still on the official route.
  const kimiRelayActive = activeAgentId === 'kimi' && Boolean(relayProviderId);
  const relayProviderRecord = relayProviderId
    ? (((activeProvidersView && activeProvidersView.providers) || [])
        .find(provider => provider.id === relayProviderId)) || null
    : null;
  // Same for the Codex relay: the CLI's model/list exposes the official built-in models (gpt series),
  // which the relay provider does not offer — selecting one 404s. Keep only the current Provider's models
  // (a Codex model option id is the model name, with no pv- prefix, matched by name).
  const codexRelayModel = activeAgentId === 'codex' && relayProviderRecord && relayProviderRecord.model
    ? relayProviderRecord.model
    : null;
  // Codex 中转激活但 Provider 未配置模型：官方模型全量展示会让用户选中后走
  // 中转 404（复审低危 1）——列表置空并提示先回设置填写模型。
  const codexRelayNoModel = activeAgentId === 'codex' && Boolean(relayProviderRecord) && !codexRelayModel;
  const visibleFallbackModels = kimiRelayActive
    ? controls.fallbackModels.filter(model => String(model.id).startsWith('pv-'))
    : codexRelayModel
      ? controls.fallbackModels.filter(model => String(model.id) === codexRelayModel)
      : codexRelayNoModel
        ? []
        : controls.fallbackModels;
  const modelConfigChoices = option => {
    const choices = configChoices(option);
    if (kimiRelayActive) return choices.filter(choice => String(choice.value).startsWith('pv-'));
    if (codexRelayModel) return choices.filter(choice => String(choice.value) === codexRelayModel);
    if (codexRelayNoModel) return [];
    return choices;
  };
  const sessionProviderChoices = [
    { value: '__official__', name: (t.uiAcpProviders || {}).sessionOfficial || 'Official' },
    ...((activeProvidersView && activeProvidersView.providers) || [])
      .filter(provider => provider.hasCredential)
      .map(provider => ({ value: provider.id, name: provider.name })),
  ];
  const sessionProviderValue = (sessionControlsInfo && sessionControlsInfo.provider) || '__official__';
  async function changeSessionProvider(value) {
    const targetId = activeId;
    const targetAgentId = activeAgentId;
    if (!targetId || configApplying) return;
    const operation = beginAcpConfigOperation(targetId, 'provider');
    if (!operation) return;
    try {
      const next = await invoke('set_codex_acp_session_provider', {
        sessionId: targetId,
        providerId: value === '__official__' ? null : value,
      });
      if (canApplyAcpConfigOperation(operation)) applySessionInfo(next, targetId);
      refreshProviders(targetAgentId);
    } catch (err) {
      if (canApplyAcpConfigOperation(operation)) showError(err);
    } finally {
      finishAcpConfigOperation(operation);
    }
  }

  function selectDraftAgent(agentId) {
    if (activeId || !agentId) return;
    activeAgentIdRef.current = agentId;
    setDraftAgentId(agentId);
    saveAgentSelection(agentId);
    setStatus(null);
    setError('');
  }

  async function loadSession(id, options = {}) {
    const requestId = sessionLoadRequestRef.current + 1;
    sessionLoadRequestRef.current = requestId;
    activeIdRef.current = id;
    setError('');
    setSessionInfo(null);
    setSessionInfoSessionId(null);
    setSessionLoading(true);
    try {
      // 原生（品悟）会话：历史与 turn timeline 来自 SavedSession / timing_events，
      // 不走 ACP 的 timeline / pending / session_info 命令。
      if (nativeSessionIdsRef.current.has(id)) {
        const loaded = await loadNativeSessionLaneSnapshot({
          lane: getNativeLane(id),
          sessionId: id,
          language: nativeEventContextRef.current && nativeEventContextRef.current.language,
          invoke,
          isStale: () => sessionLoadRequestRef.current !== requestId,
          authoritative: options.authoritative === true,
        });
        if (loaded.stale || sessionLoadRequestRef.current !== requestId) return null;
        const lane = loaded.lane;
        // tri-mode approval-card restoration: the same "pending registry → synthetic event" approach
        // as user_input; the shared replay helper (review item 4) carries the terminal-generation
        // fence and the idempotent dedup — the decide-failure reconcile consumes the same helper so
        // restoration and reconciliation cannot drift into two implementations.
        await replayNativePendingApprovals({
          lane,
          sessionId: id,
          fetchPendingApprovals: target => invoke('get_pending_approvals', { sessionId: target }),
          // The load-scoped request guard stays here (only guards session
          // switches, not the same session's turn terminal — the helper's
          // terminal fence covers that; tombstones cover single decided ids).
          isStale: () => sessionLoadRequestRef.current !== requestId,
        });
        if (sessionLoadRequestRef.current !== requestId) return null;
        await refreshNativeControls(id);
        if (sessionLoadRequestRef.current !== requestId) return null;
        setNativeLaneTick(tick => tick + 1);
        // Surface an incomplete authoritative reload (timeline read failed —
        // the lane kept prior content and the retry arming): reloadSession-
        // AfterRewind maps this to its incomplete arm so the rewind/undo
        // flows retain the reload-only retry instead of closing the recovery
        // UI over pre-rewind content (round-35 P2-7).
        return { reloadIncomplete: loaded.timelineFetchFailed === true };
      }
      const [timeline, permissions, elicitations] = await Promise.all([
        loadAcpTimeline(id),
        loadAcpPendingPermissions(id),
        loadAcpPendingElicitations(id),
      ]);
      if (sessionLoadRequestRef.current !== requestId) return null;
      setEvents(current => mergeAcpTimelineSnapshot(timeline, current, id));
      rebaseAcpEventSeqTracker(id, timeline);
      setPending(permissions || []);
      setPendingElicitations(elicitations || []);
      const runtime = await refreshStatus(activeAgentIdRef.current);
      if (sessionLoadRequestRef.current !== requestId) return null;
      if (runtime.installed && runtime.node_supported) {
        try {
          const info = await getAcpSessionInfo(id);
          if (sessionLoadRequestRef.current !== requestId) return null;
          return applySessionInfo(info, id);
        } catch (err) {
          if (sessionLoadRequestRef.current === requestId) showError(err);
        }
      }
      return null;
    } finally {
      if (sessionLoadRequestRef.current === requestId) setSessionLoading(false);
    }
  }

  // After merging a snapshot, advance the live-seq baseline to the snapshot's
  // max seq (never regress) so refetches do not misjudge in-order live events
  // as gaps.
  function rebaseAcpEventSeqTracker(sessionId, timeline) {
    const maxSeq = (timeline || []).reduce((max, event) => Math.max(max, Number(event?.seq) || 0), 0);
    acpEventSeqTrackerRef.current?.rebase(sessionId, maxSeq);
  }

  // Disarm the authoritative re-hydration mark when a rollback/undo invoke
  // is rejected (review A16 P3-5): the backend truncation did not happen,
  // so this arming is no longer needed. Disarm follows arming ownership
  // compare-and-clear (review A4 P3-1): only the rollback/undo that minted
  // the lane's CURRENT arming may clear it — an earlier rollback whose
  // authoritative reload is still in flight (the failed-refetch window)
  // must keep its arming, or the next loadSession hydrates
  // non-authoritatively and merges stale pre-truncation lane extras back
  // over the truncated disk. Single-rollback flows behave identically
  // (their arming is the current arming and the clear succeeds). The
  // contract is owned by code-native-lane.js
  // (mark/clearNativeLaneAuthoritativeReload); the arm-before-mutation
  // ordering is unchanged. The direct field-clear line at the end of the
  // helper is a structural twin pinned by the classic_recovery_parity
  // source tripwire (the clear already reset both the flag and the
  // ownership marker; this line preserves the pinned observable contract).
  function disarmNativeLaneAuthoritativeReload(sessionId) {
    if (!nativeSessionIdsRef.current.has(sessionId)) return;
    const lane = getNativeLane(sessionId);
    if (!lane) return;
    const record = rewindArmTokenRef.current;
    const token = record && record.sessionId === sessionId ? record.token : null;
    if (!clearNativeLaneAuthoritativeReload(lane, token)) return;
    lane.needsAuthoritativeReload = false;
  }

  // reload 前置归属检查（评审 M4）：回退/撤销在途时用户切到其它会话，
  // loadSession(原会话) 会把 activeIdRef 改回原会话、作废新会话的在途
  // 加载并冻结其流式输出。已切走则跳过重载——磁盘已是目标状态，切回时
  // loadSession 自然重注水；notice 补发走 pendingNotice 暂存。
  function guardedReload(sessionId, options = {}) {
    // Persist the authority requirement on the lane before (and even if) we
    // skip the immediate reload because the user already switched away: the
    // next loadSession for this session must still drop truncated turns.
    if (options.authoritative === true && nativeSessionIdsRef.current.has(sessionId)) {
      markNativeLaneAuthoritativeReload(getNativeLane(sessionId));
    }
    return activeIdRef.current === sessionId
      ? loadSession(sessionId, options)
      : Promise.resolve(null);
  }

  // 打开回退确认弹窗；有快照的目标懒加载 diff 预览（「将撤销的变更」摘要）。
  function openRewindDialog(entry) {
    setRewindError('');
    setRewindTarget(entry);
    if (entry.checkpoint) rewindCheckpoints.preview(entry.checkpoint.id);
  }

  // 确认回退：rewind_to_turn 编排（恢复代码 + 截断对话 + engine 回收重注水，
  // 含本会话/跨会话忙碌门）。成功后先重载再收口（联调 Bug B）：loadSession 走
  // 既有路径按磁盘截断后内容重注水，成败都强制 bump tick 兜底重投影；重载
  // 失败留在弹窗如实上屏（弹窗不在重载前关闭，错误不再被吞进不可见状态）。
  // 重载失败时回退已在后端生效：刷新 checkpoint/undo 状态让「撤销回退」入口
  // 出现（用户自救通道），并把目标标记为 reloadFailed——重试只补重载，不会
  // 对已截断的对话再发一次 rewind_to_turn（那会必败且文案令人困惑）。
  async function confirmRewind() {
    const target = rewindTarget;
    if (!target || !activeId || rewinding) return;
    // 单 flight（跨操作类型）：本会话/另一会话的回退或撤销任一在途时不静默
    // 吞点击，如实上屏（评审 M9）；两个 ref 分别记账回退与撤销，后端执行根
    // flag 对跨类型并发兜底拒绝（评审 finding：本地门也按跨类型检查，注释
    // 与行为口径一致）。
    if (rewindInFlightRef.current || rewindUndoInFlightRef.current) {
      setRewindError(codexCopy.rewindInFlightBusy);
      return;
    }
    const sessionId = activeId;
    rewindInFlightRef.current = sessionId;
    // Mark before the backend mutation: a switch-away while rewind/undo is in
    // flight must not let a later switch-back hydrate non-authoritatively.
    // Record this flow's arming token: its rejected invoke may only clear an
    // arming this flow created (A4 P3-1 ownership).
    if (nativeSessionIdsRef.current.has(sessionId)) {
      const armToken = markNativeLaneAuthoritativeReload(getNativeLane(sessionId));
      rewindArmTokenRef.current = { sessionId, token: armToken };
    }
    setRewinding(true);
    setRewindError('');
    try {
      let result = null;
      if (!target.reloadFailed) {
        try {
          result = await invoke('rewind_to_turn', {
            sessionId,
            keepTurns: target.keepTurns,
            conversationOnly: target.conversationOnly,
          });
        } catch (invokeError) {
          // The backend truncation did not happen: disarm this flow's own
          // arming via ownership compare-and-clear (only when the current
          // arming belongs to this flow), then rethrow (the success path's
          // arm-before-mutation ordering and the in-flight switch-away
          // fail-safe stay unchanged).
          disarmNativeLaneAuthoritativeReload(sessionId);
          throw invokeError;
        }
      }
      const { error: reloadError, incomplete: reloadIncomplete } = await reloadSessionAfterRewind({
        // Rewind/undo truncate the transcript: reload is authoritative and
        // must drop prior timeline extras instead of merging them back.
        reload: () => guardedReload(sessionId, { authoritative: true }),
        bumpTick: () => setNativeLaneTick(tick => tick + 1),
      });
      // 跨会话竞态：await 期间会话被程序化切换（remote control）时，UI 收口
      // 动作只认原会话；重载/状态刷新已由上面的调用按 sessionId 定向完成。
      // 已知取舍：若重载失败且暂存了 pendingNotice，此早退（或用户切会话触发
      // 的 [activeId] 复位）会丢弃补发——回到该会话时时间线按磁盘重注水，仅
      // 少一条内联提示；undo 侧有 refresh 重查 rewind_undo_state 的自愈兜底，
      // rewind 的 notice 无等价物（仅写内存 lane，不落盘）。而「重载失败+用户
      // 取消重试」路径不补发是有意的：彼时屏上仍是截断前的陈旧时间线，补发
      // 「已回退」反而误导。
      if (activeIdRef.current !== sessionId) return;
      // Incomplete reload (the authoritative reload's timeline read failed:
      // the lane keeps the prior content and the retry arming — round-35
      // P2-7): handled with the same semantics as reloadError — the dialog
      // keeps the reload-only retry and surfaces the incomplete reason
      // honestly; the success-path dialog close and notice replay must not
      // run, otherwise the recovery UI closes while the screen still shows
      // pre-rewind content.
      if (reloadIncomplete) {
        setRewindTarget({
          ...target,
          reloadFailed: true,
          pendingNotice: result
            ? rewindNoticeText(codexCopy, result, target.keepTurns)
            : (target.pendingNotice ?? null),
        });
        setRewindError(codexCopy.rewindReloadIncomplete);
        rewindCheckpoints.refresh();
        return;
      }
      if (reloadError) {
        // 回退已在后端生效：把成功结果随目标暂存（pendingNotice），重试只补
        // 重载、成功后补发提示——避免整条流走完时间线却没有「已回退」确认项。
        // 重试再失败时保留既有暂存（result 为 null 的重试路径不得覆盖）。
        setRewindTarget({
          ...target,
          reloadFailed: true,
          pendingNotice: result
            ? rewindNoticeText(codexCopy, result, target.keepTurns)
            : (target.pendingNotice ?? null),
        });
        setRewindError(reloadError);
        rewindCheckpoints.refresh();
        return;
      }
      setRewindTarget(null);
      const notice = result
        ? rewindNoticeText(codexCopy, result, target.keepTurns)
        : target.pendingNotice;
      if (notice) {
        appendNativeSystemItem(getNativeLane(sessionId), notice);
        setNativeLaneTick(tick => tick + 1);
      }
      // 入口可用性随新时间线重算（refreshKey 的 turns/busy 变化通常已触发，此处兜底）。
      rewindCheckpoints.refresh();
    } catch (err) {
      setRewindError(String(err && err.message ? err.message : err));
    } finally {
      // 仅当 in-flight 记账仍指向本次调用才清除：切会话后旧 promise 的
      // finally 不得抹掉新会话（或新调用）的守卫标志（评审 M2）。
      if (rewindInFlightRef.current === sessionId) {
        rewindInFlightRef.current = null;
        setRewinding(false);
      }
    }
  }

  // 撤销回退：undo_last_rewind（恢复代码到绑定回滚点（仅对话降级则跳过）+
  // 对话从备份还原 + engine 重建）；成功后复用 reloadSessionAfterRewind 重载编排
  // （与回退后同语义：先重载、成败都 bumpTick、成功才关弹窗），失败错误留在弹窗
  // 上屏。弹窗状态走本地副本 rewindUndoEntry：重载失败时撤销已在后端生效（记录
  // 已消费，undoState 随后收敛为 null），把 entry 标记 reloadFailed 留在屏上——
  // 重试只补重载，不会再发一次必败的 undo_last_rewind。
  async function confirmRewindUndo() {
    const entry = rewindUndoEntry;
    if (!entry || !activeId || rewindUndoing) return;
    // 与 confirmRewind 同款跨类型单 flight：回退/撤销任一在途时如实上屏（评审 M9）。
    if (rewindUndoInFlightRef.current || rewindInFlightRef.current) {
      setRewindUndoError(codexCopy.rewindInFlightBusy);
      return;
    }
    const sessionId = activeId;
    const reloadOnly = Boolean(entry.reloadFailed);
    rewindUndoInFlightRef.current = sessionId;
    if (nativeSessionIdsRef.current.has(sessionId)) {
      // Same arm-time token capture as confirmRewind (A4 P3-1 ownership).
      const armToken = markNativeLaneAuthoritativeReload(getNativeLane(sessionId));
      rewindArmTokenRef.current = { sessionId, token: armToken };
    }
    setRewindUndoing(true);
    setRewindUndoError('');
    try {
      if (!reloadOnly) {
        try {
          await invoke('undo_last_rewind', { sessionId });
        } catch (invokeError) {
          // The backend truncation/restore did not happen: disarm via
          // ownership compare-and-clear (same treatment as confirmRewind).
          disarmNativeLaneAuthoritativeReload(sessionId);
          throw invokeError;
        }
      }
      const { error: reloadError, incomplete: reloadIncomplete } = await reloadSessionAfterRewind({
        // Rewind/undo truncate the transcript: reload is authoritative and
        // must drop prior timeline extras instead of merging them back.
        reload: () => guardedReload(sessionId, { authoritative: true }),
        bumpTick: () => setNativeLaneTick(tick => tick + 1),
      });
      // 跨会话竞态：await 期间会话被程序化切换时不再写原会话的 UI 状态。
      if (activeIdRef.current !== sessionId) return;
      // Incomplete reload (the authoritative reload's timeline read failed —
      // round-35 P2-7): handled with the same semantics as reloadError —
      // the entry is flagged reloadFailed and stays on screen (the retry
      // only reloads) and the incomplete reason is surfaced honestly; the
      // dialog must not be closed nor the undo-done notice replayed.
      if (reloadIncomplete) {
        setRewindUndoEntry({ ...entry, reloadFailed: true });
        setRewindUndoError(codexCopy.rewindReloadIncomplete);
        rewindCheckpoints.refresh();
        return;
      }
      if (reloadError) {
        setRewindUndoEntry({ ...entry, reloadFailed: true });
        setRewindUndoError(reloadError);
        // 与回退侧对齐：刷新让 undoState 收敛（记录已消费 → null），用户取消
        // 弹窗后「撤销回退」入口不会以陈旧状态残留。弹窗由本地 entry 驱动，
        // 不受 undoState 收敛影响（复位 effect 豁免 reloadFailed 条目）。
        rewindCheckpoints.refresh();
        return;
      }
      setRewindUndoEntry(null);
      appendNativeSystemItem(getNativeLane(sessionId), codexCopy.rewindUndoDone);
      setNativeLaneTick(tick => tick + 1);
      // refresh 连带重查 rewind_undo_state：撤销后不可再反悔，入口随之消失。
      rewindCheckpoints.refresh();
    } catch (err) {
      setRewindUndoError(String(err && err.message ? err.message : err));
    } finally {
      // 与 confirmRewind 同款：in-flight 记账仍指向本次调用才清除。
      if (rewindUndoInFlightRef.current === sessionId) {
        rewindUndoInFlightRef.current = null;
        setRewindUndoing(false);
      }
    }
  }

  // Self-healing for envelope-seq gaps in the web live stream: after the
  // watchdog skips a stalled predecessor, the missing permission/terminal
  // envelopes are not re-delivered within the connection. On a detected gap,
  // debounce-refetch the authoritative timeline and pending state and merge
  // (merge is idempotent for out-of-order/duplicate arrivals), without
  // touching the loading spinner or cancelling an in-flight session-switch
  // load. A failed refetch retries with bounded exponential backoff so a
  // single transient failure cannot permanently disable healing for that gap.
  async function resyncAcpSessionAfterGap(sessionId) {
    const [timeline, permissions, elicitations] = await Promise.all([
      loadAcpTimeline(sessionId),
      loadAcpPendingPermissions(sessionId),
      loadAcpPendingElicitations(sessionId),
    ]);
    if (activeIdRef.current !== sessionId) return;
    setEvents(current => mergeAcpTimelineSnapshot(timeline, current, sessionId));
    rebaseAcpEventSeqTracker(sessionId, timeline);
    setPending(permissions || []);
    setPendingElicitations(elicitations || []);
  }

  async function createSession({ shouldActivate = () => true, prepareSession = null } = {}) {
    const requestedWorkspacePath = draftWorkspacePath;
    const requestedWorkspaceHandle = draftWorkspaceHandle;
    const requestedAgentId = draftAgentId;
    setError('');
    setWorkspaceMenuOpen(false);
    // Capture the keychain/project ownership synchronously (re-picking during
    // the await does not affect this creation).
    const requestedProjectBinding = draftProjectBinding;
    const metadata = await createAcpSession({
      workspacePath: requestedWorkspacePath,
      workspaceHandle: requestedWorkspaceHandle,
      agentId: requestedAgentId,
      workspaceRoots: requestedProjectBinding ? requestedProjectBinding.roots : null,
      projectId: requestedProjectBinding ? requestedProjectBinding.projectId : null,
    });
    // loadSession 用 nativeSessionIdsRef 判定分流；新会话先登记，避免它读到旧 prop。
    if (requestedAgentId === 'pinvou') nativeSessionIdsRef.current.add(metadata.id);
    if (requestedWorkspacePath) setRecentWorkspaces(rememberWorkspace(requestedWorkspacePath));
    setDraftWorkspaceHandle(current => (
      current === requestedWorkspaceHandle ? null : current
    ));
    // The staged project binding is consumed by this creation too: clear it
    // unless a re-pick during the await replaced it (same conditional-clear
    // idiom as the handle above) — otherwise the stale binding would ride the
    // next temporary creation and the payload would claim roots the session
    // was never granted (review #484 round-5 M4).
    setDraftProjectBinding(current => (
      current === requestedProjectBinding ? null : current
    ));
    await refreshSessions();
    // Persist native controls before the first load. If persistence fails after the
    // backend session exists, still activate and load it before surfacing the error;
    // the restored composer can then retry in that session instead of creating another.
    return finalizePreparedSessionCreation({
      sessionId: metadata.id,
      prepareSession,
      shouldActivate,
      activateSession: sessionId => {
        skipNextActiveLoadRef.current = sessionId;
        if (onActiveSessionChange) onActiveSessionChange(sessionId);
      },
      loadSession,
      loadInactiveSessionInfo: requestedAgentId === 'pinvou'
        ? null
        : getAcpSessionInfo,
    });
  }

  function beginDraft(
    workspacePath = null,
    { clearComposer = false, workspaceHandle = null } = {},
  ) {
    preserveDraftWorkspaceRef.current = true;
    setWorkspaceMenuOpen(false);
    setDraftWorkspacePath(workspacePath);
    setDraftWorkspaceHandle(workspaceHandle);
    setDraftProjectBinding(null);
    // 选定项目工作区即默认展开工作区面板（无会话也可浏览文件）；临时会话无路径可浏览。
    setWorkspaceOpen(Boolean(workspacePath) && !isWeb);
    if (clearComposer) {
      setDraft('');
      const keysToClear = /** @type {string[]} */ ([
        DRAFT_ATTACHMENT_KEY,
        activeId || lastActiveSessionIdRef.current,
      ].filter(Boolean));
      keysToClear.forEach(key => {
        const attachmentsToClear = attachmentDraftsRef.current[key] || [];
        cancelPendingAcpAttachments(attachmentsToClear, cancelledAttachmentIdsRef.current);
        attachmentsToClear.forEach(attachment => {
          if (attachment.result) discardAcpAttachment(attachment.result).catch(() => {});
        });
      });
      setAttachmentDrafts(current => {
        const next = { ...current };
        keysToClear.forEach(key => { delete next[key]; });
        return next;
      });
      setWorkspaceReferenceDrafts(current => {
        const next = { ...current };
        keysToClear.forEach(key => { delete next[key]; });
        return next;
      });
    } else if (activeId) {
      // The composer moves to the new draft. Browser attachment handles are
      // one-shot resources, so retaining a second owner on the old session
      // would let a consumed handle reappear when the user switches back.
      setAttachmentDrafts(current => transferAcpDraftItems(
        current,
        activeId,
        DRAFT_ATTACHMENT_KEY,
        current[activeId] || [],
        attachment => attachment.id,
      ));
      setWorkspaceReferenceDrafts(current => transferAcpDraftItems(
        current,
        activeId,
        DRAFT_ATTACHMENT_KEY,
        current[activeId] || [],
        reference => reference,
      ));
    }
    setEvents([]);
    setPending([]);
    setPendingElicitations([]);
    sessionLoadRequestRef.current += 1;
    setSessionInfo(null);
    setSessionInfoSessionId(null);
    setSessionLoading(false);
    setError('');
    if (onActiveSessionChange) onActiveSessionChange(null);
  }

  // Picker result landing: project/folder channels → beginDraft(path) with the
  // ownership and keychain staged; temporary session → beginDraft(null). The
  // effect depends on epoch, so re-delivering the same choice still applies.
  const pickerRequestEpochRef = useRef(0);
  useEffect(() => {
    const request = consumePickerRequest(workspacePickerRequest, pickerRequestEpochRef.current);
    if (!request) return;
    pickerRequestEpochRef.current = request.epoch;
    const { path, projectId, roots } = request;
    // beginDraft first (it clears the old staged binding internally), then set
    // the target values — the later write wins within the same batch.
    beginDraft(path || null, { clearComposer: false });
    setDraftProjectBinding(projectId ? { projectId, roots: roots || [] } : null);
    // Acknowledge consumption: the host clears the request object, so a later
    // remount (this ref resets to 0) cannot replay it (review #484 M1).
    if (onWorkspacePickerRequestConsumed) onWorkspacePickerRequestConsumed();
    // eslint-disable-next-line react-hooks/exhaustive-deps -- beginDraft is a stable local function; the effect is driven by the request epoch only
  }, [workspacePickerRequest]);

  function recreateUnavailableWorkspaceSession() {
    if (activeSession && activeSession.workspace_path) {
      setRecentWorkspaces(forgetWorkspace(activeSession.workspace_path));
    }
    beginDraft(null);
    setWorkspaceMenuOpen(true);
  }

  async function chooseProjectDraft(defaultPath = null) {
    const selected = await pickAcpWorkspace({
      title: codexCopy.chooseProjectDialog,
      defaultPath,
    });
    if (selected?.path) {
      setRecentWorkspaces(rememberWorkspace(selected.path));
      beginDraft(selected.path, { workspaceHandle: selected.workspaceHandle });
    }
  }

  // Recents channel (§9.9 folder-channel parity, desktop): a recents pick is
  // the same explicit folder choice as the picker's browse channel, so it
  // runs the same ensure (anchor reuse / materialize) and stages the anchored
  // project id as the draft binding — without it the created session has no
  // tier-1 assignment and tier-2 nested grouping adopts it into a broader
  // project whose root covers the folder (e.g. a Desktop-rooted project).
  async function chooseRecentDraft(path) {
    if (isWeb) {
      await chooseProjectDraft(path);
      return;
    }
    let interpreted;
    try {
      interpreted = interpretFolderEnsureOutcomes(await ensureFolderProjects([path]));
    } catch (error) {
      // IPC-level failure: same promise as the browse channel — the draft
      // still lands at the picked folder, as a plain one.
      console.warn('ensure folder project failed', error);
      beginDraft(path);
      return;
    }
    if (!interpreted.materialized && interpreted.failed) {
      // A backend refusal (nesting conflict etc.) is not the exclusion list:
      // landing a plain draft would let tier-2 adopt the session into a
      // broader project — surface the failure instead.
      throw new Error(t.uiProjects.opFailed);
    }
    // Excluded folders (no outcome) land plain with a null binding.
    beginDraft(path);
    setDraftProjectBinding(interpreted.projectId ? { projectId: interpreted.projectId, roots: [path] } : null);
  }

  function updateAttachments(sessionId, update) {
    if (!sessionId) return;
    setAttachmentDrafts(current => {
      const previous = current[sessionId] || [];
      const next = typeof update === 'function' ? update(previous) : update;
      return { ...current, [sessionId]: next };
    });
  }

  async function addAttachmentByPath(path, sessionId = attachmentKey) {
    if (!path || !sessionId) return;
    const id = `codex-attachment-${++attachmentIdRef.current}`;
    cancelledAttachmentIdsRef.current.delete(id);
    const basename = pathBasename(path, { collapseTrailing: true, fallback: String(path) });
    updateAttachments(sessionId, current => [
      ...current,
      { id, basename, status: 'parsing', result: null, error: null },
    ]);
    await runAcpAttachmentTask({
      id,
      cancelledIds: cancelledAttachmentIdsRef.current,
      load: () => ingestAcpAttachmentPath(path),
      discard: discardAcpAttachment,
      onReady: result => setAttachmentDrafts(current => updateAcpAttachmentDraft(
        current,
        id,
        attachment => ({
          ...attachment, basename: result.basename || basename, status: 'ready', result,
        }),
      )),
      onError: err => setAttachmentDrafts(current => updateAcpAttachmentDraft(
        current,
        id,
        attachment => ({ ...attachment, status: 'error', error: String(err) }),
      )),
    });
  }

  async function pickAttachments() {
    setAttachmentMenuOpen(false);
    const selected = await openTauriDialog({
      multiple: true,
      directory: false,
      title: codexCopy.addAttachmentDialog,
    });
    const paths = Array.isArray(selected) ? selected : selected ? [selected] : [];
    await Promise.all(paths.map(path => addAttachmentByPath(path, attachmentKey)));
  }

  function removeAttachment(id) {
    const removed = attachments.find(attachment => attachment.id === id);
    if (isPendingAcpAttachment(removed)) cancelledAttachmentIdsRef.current.add(id);
    else cancelledAttachmentIdsRef.current.delete(id);
    updateAttachments(attachmentKey, current => current.filter(attachment => attachment.id !== id));
    if (removed?.result) discardAcpAttachment(removed.result).catch(() => {});
  }

  async function uploadDeviceFiles(files, sessionId = attachmentKey) {
    // callers pass a FileList (input.files); WebKit's FileList has no Symbol.iterator, so spreading throws TypeError.
    // eslint-disable-next-line unicorn/prefer-spread -- FileList is not iterable on any Safari/WKWebView version
    const selected = Array.from(files || []).filter(Boolean);
    for (const file of selected) {
      const id = `codex-attachment-${++attachmentIdRef.current}`;
      cancelledAttachmentIdsRef.current.delete(id);
      updateAttachments(sessionId, current => [
        ...current,
        {
          id,
          basename: file.name,
          status: 'uploading',
          progress: 0,
          result: null,
          error: null,
        },
      ]);
      await runAcpAttachmentTask({
        id,
        cancelledIds: cancelledAttachmentIdsRef.current,
        load: () => uploadAcpDeviceAttachment(file, {
          isCancelled: () => cancelledAttachmentIdsRef.current.has(id),
          onProgress: progress => setAttachmentDrafts(current => updateAcpAttachmentDraft(
            current, id, attachment => ({ ...attachment, progress }),
          )),
        }),
        discard: discardAcpAttachment,
        onReady: result => setAttachmentDrafts(current => updateAcpAttachmentDraft(
          current,
          id,
          attachment => ({
            ...attachment,
            basename: result.basename || file.name,
            status: 'ready',
            progress: 100,
            result,
          }),
        )),
        onError: err => {
          if (err?.code === 'device_upload_cancelled') return;
          // Desktop integrity failures arrive as a stable wire code in
          // message (transfer.rs); map to the current-language copy instead
          // of passing the raw error through.
          const uploadErrorText = String(err?.message || '');
          // The three web_attachment_* size-limit codes are already mapped by
          // formatAttachmentLimitError above, in both the plain-string and
          // {message: code} shapes; listing them here again would duplicate
          // the shared formatter and tip this handler over the complexity
          // lint (sonarjs/cognitive-complexity, enforced by npm run lint:ui).
          const attachmentLimitError = formatAttachmentLimitError(err, t.uiAttachments);
          const displayError = attachmentLimitError || (err?.code === 'device_upload_empty'
              ? t.uiAttachments.deviceUploadEmpty(file.name)
              : err?.code === 'device_upload_unavailable'
                ? t.uiAttachments.deviceUploadUnavailable
                : err?.code === 'device_upload_invalid'
                  ? t.uiAttachments.deviceUploadInvalid(file.name)
                  : uploadErrorText === 'web_attachment_digest_invalid'
                    ? t.uiAttachments.deviceUploadDigestInvalid
                    : uploadErrorText === 'web_attachment_integrity_mismatch'
                      ? t.uiAttachments.deviceUploadIntegrityMismatch
                      : t.uiAttachments.deviceUploadFailed(file.name));
          setAttachmentDrafts(current => updateAcpAttachmentDraft(current, id, attachment => ({
            ...attachment, status: 'error', error: displayError,
          })));
        },
      });
    }
  }

  function chooseDeviceAttachments() {
    setAttachmentMenuOpen(false);
    deviceFileInputRef.current?.click();
  }

  function handleDeviceFilesChosen(event) {
    const files = event.target.files;
    if (files?.length) uploadDeviceFiles(files).catch(showError);
    event.target.value = '';
  }

  function addWorkspaceReference(relativePath) {
    if (!relativePath || !attachmentKey) return;
    setWorkspaceReferenceDrafts(current => {
      const previous = current[attachmentKey] || [];
      if (previous.includes(relativePath)) return current;
      return { ...current, [attachmentKey]: [...previous, relativePath] };
    });
  }

  function removeWorkspaceReference(relativePath) {
    setWorkspaceReferenceDrafts(current => ({
      ...current,
      [attachmentKey]: (current[attachmentKey] || []).filter(path => path !== relativePath),
    }));
  }

  // ── Voice input (shared composer UI: bridge.voice one-shot recording → local ASR → write back / direct-send into the code page draft).
  const nativeVoiceInput = (bs && bs.voiceInput) || { status: 'idle' };
  const nativeVoiceMode = normalizeVoiceMode(nativeVoiceInput.mode);
  const nativeVoiceActive = isVoiceActive(nativeVoiceInput);
  const nativeVoiceBusy = isVoiceBusy(nativeVoiceInput);
  const nativeVoiceDisabled = !bridge.available || nativeVoiceBusy || working || activeRuntimeBusy;
  const nativeVoiceCanInstallAsr = can('localModelSetup') && can('dependencyInstall');
  const nativeVoiceAsrSetup = (bs && bs.voiceAsrSetup) || { open: false };
  const nativeVoiceAsrBusy = !!(nativeVoiceAsrSetup.installing || nativeVoiceAsrSetup.cancelling);

  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- close the install popover when busy state clears; mirrors ChatView pattern
    if (!nativeVoiceAsrBusy) setVoiceAsrPopoverOpen(false);
  }, [nativeVoiceAsrBusy]);

  // Outside-click close for the ASR progress popover is handled inside VoiceComposerButton
  // via useOutsidePointerClose (passed in via onCloseAsrPopover); the view no longer attaches
  // duplicate listeners.

  // Return focus to the composer input after recording ends / writeback completes (leaving
  // any of the four active states).
  const nativeVoiceWasActiveRef = useRef(false);
  useEffect(() => {
    const wasActive = nativeVoiceWasActiveRef.current;
    nativeVoiceWasActiveRef.current = nativeVoiceActive;
    if (wasActive && !nativeVoiceActive && voiceComposerTextareaRef.current) {
      voiceComposerTextareaRef.current.focus();
    }
  }, [nativeVoiceActive]);

  function canSendNativeVoiceTask(outgoing) {
    if (!String(outgoing || '').trim()) return false;
    if (composerSendBlockers.busy || composerSendBlockers.working
      || composerSendBlockers.workspaceUnavailable || composerSendBlockers.sessionSyncing) return false;
    if (composerSendBlockers.noSendTarget) return false;
    // Pending (parsing/uploading) attachments are deliberately NOT gated here:
    // this hook's gate path has no failure feedback, so blocking here would
    // report a fake "task sent" success. Fall through to send(), which shows
    // the inline attachments error and fails the voice task for real.
    if (composerSendBlockers.sessionNotReady) return false;
    if (composerSendBlockers.authMissing) return false;
    return true;
  }

  const nativeVoice = useComposerVoiceInput({
    targetId: 'codex-composer',
    ownerKind: 'codex',
    bridge,
    voiceInput: nativeVoiceInput,
    voiceBusy: nativeVoiceBusy || working || activeRuntimeBusy,
    workspaceId: draftWorkspacePath || activeId || 'temporary',
    sessionId: activeId || null,
    getDraft: () => draft,
    setDraft,
    appendDraft: bridge.voice.appendVoiceText,
    isStillActive: () => composerMountedRef.current,
    resolveMode: (mode, context) => {
      if (mode === 'dictation' && context && context.source !== 'button'
        && String(context.draft || '').trim()) {
        return 'edit';
      }
      return mode;
    },
    canStart: () => !busy && !working && !activeRuntimeBusy,
    canSendTask: canSendNativeVoiceTask,
    sendTask: async (outgoing, context) => send(outgoing, { voiceOperationId: context?.operationId }),
  });
  const handleNativeVoiceTrigger = nativeVoice.triggerVoice;

  function handleNativeVoiceCancel() {
    nativeVoice.cancelVoice();
  }
  function handleNativeVoiceClose() {
    // Dismiss without ending the unsent operation (an in-flight recording
    // still cancels); closeVoice would abandon it.
    nativeVoice.dismissVoice();
  }

  // 离开代码页（切模式/视图，组件卸载）时可靠取消进行中的语音输入：
  // bridge.voice 的写回守卫只绑定聊天侧 activeSessionId，代码页不物化聊天会话，
  // 若不取消，转写结果可能写回已卸载组件（草稿态 null→null 时守卫还会放行并
  // 显示「已完成」，但文本已丢失）。卸载前取消让「录音中切走」变成显式取消。
  const nativeVoiceInputRef = useRef(nativeVoiceInput);
  nativeVoiceInputRef.current = nativeVoiceInput;
  useEffect(() => {
    return () => {
      const voice = nativeVoiceInputRef.current;
      if (voice && isVoiceActive(voice) && bridge.available) {
        bridge.voice.cancelVoiceInput();
      }
    };
  }, []);

  function handlePaste(event) {
    // WebKit-safe filter + image File extraction shared with the chat paste path;
    // whether to swallow the event is decided here (single preventDefault below).
    const images = collectClipboardImages(event);
    if (!images.length) {
      // Linux WebKitGTK surfaces an image clipboard as an empty clipboardData
      // (swallowing the text part too); the native layer reads the clipboard
      // instead, mirroring the chat paste path. Browsers hand images over
      // through clipboardData items, so web keeps the device-upload path.
      if (deviceFileUploadAvailable) return;
      if (!pasteImageClipboardFallbackAvailable(bs && bs.platformCapabilities)) return;
      if (!pasteEventNeedsClipboardFallback(event)) return;
      event.preventDefault();
      // 直连 invoke 与既有 save_paste_image 用法一致；语义对齐 chat 侧的
      // bridge.attachments.addPasteImageFromClipboard（command 返回 null = 无图
      // 像，静默维持「无内容可贴」）。fulfiller 内保持非 async：附件入列失败
      // 单独 .catch，避免 .then 第二参覆盖不到而成为 unhandled rejection。
      invoke('paste_clipboard_image').then((path) => {
        if (!path) return;
        addAttachmentByPath(path, attachmentKey).catch(showError);
      }, (err) => {
        const limitError = formatAttachmentLimitError(err, t.uiAttachments);
        if (limitError) {
          console.error('Codex clipboard paste failed:', err);
          setError(limitError);
        } else {
          showError(err);
        }
      });
      return;
    }
    if (!deviceFileUploadAvailable && !canInvoke('save_paste_image')) return;
    event.preventDefault();
    images.forEach(file => {
      if (deviceFileUploadAvailable) {
        uploadDeviceFiles([file]).catch(showError);
        return;
      }
      // Safari 14 has no Blob#arrayBuffer; the paste-image bridge path keeps FileReader-based reading
      readPasteImageAsBytes(file).then(async ({ bytes, ext }) => {
        try {
          const path = await invoke('save_paste_image', {
            filename: `paste-${Date.now()}.${ext}`,
            bytes,
          });
          await addAttachmentByPath(path, attachmentKey);
        } catch (err) {
          const limitError = formatAttachmentLimitError(err, t.uiAttachments);
          if (limitError) {
            console.error('Codex paste attachment failed:', err);
            setError(limitError);
          } else {
            showError(err);
          }
        }
      }, (readError) => {
        // Oversized pastes are rejected by the shared reader's size pre-check with the
        // device_upload_too_large code before any byte is read — surface the shared
        // localized limit copy instead of dropping them. Plain read failures keep the
        // former behavior: diagnostic log only.
        const limitError = formatAttachmentLimitError(readError, t.uiAttachments);
        if (limitError) {
          console.error('Codex paste image rejected:', readError);
          setError(limitError);
        } else {
          console.error('Codex paste image read failed:', readError);
        }
      });
    });
  }

  useEffect(() => {
    let disposed = false;
    let unlisten = null;
    Promise.all([refreshAgents(), refreshSessions()]).catch(nextError => {
      if (!disposed) showError(nextError);
    });
    listenTauri('acp:event', message => {
      if (disposed) return;
      const incoming = message.payload;
      // Live seq continuity check runs before merging: after the watchdog
      // skips a stalled predecessor, later events still arrive in order, and
      // appendAcpEvent alone would silently keep the hole; on a detected gap,
      // debounce-refetch the authoritative timeline to self-heal.
      if (incoming && acpEventSeqTrackerRef.current?.note(incoming.sessionId, incoming.seq) === 'gap'
          && incoming.sessionId === activeIdRef.current) {
        acpGapResyncRef.current?.schedule(incoming.sessionId);
      }
      setEvents(current => incoming && incoming.sessionId === activeIdRef.current ? appendAcpEvent(current, incoming) : current);
      if (incoming && incoming.sessionId === activeIdRef.current) {
        const type = incoming.event && incoming.event.type;
        const data = incoming.event && incoming.event.data || {};
        if (type === 'permission_requested') {
          setPending(current => [...current.filter(item => item.toolCallId !== data.toolCallId), {
            sessionId: incoming.sessionId, toolCallId: data.toolCallId, request: data.request,
          }]);
        } else if (type === 'elicitation_requested') {
          setPendingElicitations(current => [
            ...current.filter(item => item.elicitationId !== data.elicitationId),
            {
              sessionId: incoming.sessionId,
              elicitationId: data.elicitationId,
              request: data.request,
            },
          ]);
        } else if (type === 'elicitation_resolved') {
          setPendingElicitations(current => current.filter(
            item => item.elicitationId !== data.elicitationId,
          ));
        } else if (type === 'permission_resolved' || type === 'turn_completed') {
          if (type === 'permission_resolved') setPending(current => current.filter(item => item.toolCallId !== data.toolCallId));
          refreshSessions().catch(() => {});
        } else if (type === 'runtime_ready') {
          getAcpSessionInfo(incoming.sessionId)
            .then(info => applySessionInfo(info, incoming.sessionId))
            .catch(() => {});
        }
      }
    }).then(fn => {
      if (disposed) fn();
      else unlisten = fn;
    }).catch(nextError => {
      if (!disposed) showError(nextError);
    });
    return () => {
      disposed = true;
      acpGapResyncRef.current?.cancel();
      if (unlisten) unlisten();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- ACP event subscription mounts once; depending on refresh functions would repeatedly unbind/resubscribe
  }, []);

  useEffect(() => () => {
    const pendingAttachments = Object.values(attachmentDraftsRef.current).flat();
    cancelPendingAcpAttachments(pendingAttachments, cancelledAttachmentIdsRef.current);
    pendingAttachments.forEach(attachment => {
      if (attachment.result) discardAcpAttachment(attachment.result).catch(() => {});
    });
  }, []);

  useEffect(() => onPlatformConnectionChange((connection) => {
    if (connection?.status !== 'connected') return;
    Promise.all([refreshAgents(), refreshSessions()]).catch(error => {
      console.warn('[acp] refresh after remote reconnect failed', error);
    });
    const sessionId = activeIdRef.current;
    if (sessionId) {
      loadSession(sessionId).catch(error => {
        console.warn('[acp] restore authoritative session after reconnect failed', error);
      });
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- remote reconnect callback: subscription mounts only once; depending on refresh functions would repeatedly unbind/resubscribe
  }), []);

  // 原生（品悟）会话的 engine 事件：按 session 推进对应 lane，仅当前会话 bump 渲染；
  // turn 边界顺手刷新会话列表（标题/时间戳），与 acp:event 的 turn_completed 处理对齐。
  // Note: nativeLaneTick is a view-wide version counter — lane is a mutable
  // ref object, and beyond the timeline projection, the memory popover /
  // bottom-bar controls (reading lane fields directly) and the auto-scroll
  // effect below all rely on this bump. Confining "re-render the
  // whole view per token" to a per-lane subscription component would require
  // sinking visibleTurns and all of its callbacks (respond/renderNativeItem/
  // pendingByTool/the rewind family etc.) into a child — a contract surface
  // too wide for the risk this item justifies; the timeline already has the
  // ConversationTurn deep compare as a backstop, so unchanged turns do not
  // re-render.
  useEffect(() => {
    let disposed = false;
    let unlisteners = [];
    Promise.all(NATIVE_CHAT_EVENTS.map(name => listenTauri(name, message => {
      const payload = (message && message.payload) || {};
      const sessionId = payload.session_id;
      if (!sessionId || !nativeSessionIdsRef.current.has(sessionId)) return;
      const lane = getNativeLane(sessionId);
      const eventContext = nativeEventContextRef.current;
      // Background lanes must not inherit the foreground session's model or
      // provider. Their explicit error evidence remains sufficient; the
      // owning model context applies once that session is opened.
      const changed = applyNativeChatEvent(lane, name, payload, {
        language: eventContext.language,
        modelServiceState: sessionId === activeIdRef.current ? eventContext.modelServiceState : null,
      });
      if (name === 'chat:turn_started' || name === 'chat:done') {
        refreshSessions().catch(() => {});
      }
      if (name === 'chat:mode_changed' && sessionId === activeIdRef.current) {
        // Authoritative mode broadcast (fired by both local and remote switches): the lane holds no mode
        // display of its own; the footer chip's mode/askOnGuardrail is refreshed authoritatively via
        // refreshNativeControls (internal request sequence + session ownership guard, the same path as a regular refresh).
        // A failed re-read is tolerated here (no retry machinery): the next loadSession / lane event re-converges the chip authoritatively.
        refreshNativeControls(sessionId).catch(() => {});
      }
      if (changed && sessionId === activeIdRef.current) {
        setNativeLaneTick(tick => tick + 1);
      }
    }))).then(fns => {
      if (disposed) fns.forEach(fn => { fn(); });
      else unlisteners = fns;
    }).catch(error => console.warn('[codex] native chat events unavailable', error));
    return () => {
      disposed = true;
      unlisteners.forEach(fn => { fn(); });
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- native event subscription mounts once; depending on refresh functions would repeatedly unbind/resubscribe
  }, []);

  useEffect(() => {
    // In draft, read the selected agent's status on demand: switching agents
    // forces a fresh probe (the CLI may have been installed/upgraded outside
    // the app, and the cache would keep a stale not-installed verdict).
    // Sessions with an id are covered by loadSession; skip here to avoid
    // running the CLI/auth probes twice concurrently. Native (pinvou)
    // sessions have no ACP state machine; skip get_acp_agent_status (the
    // backend rejects non-ACP agents).
    if (activeAgentId === 'pinvou') {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- native sessions have no ACP state machine; synchronously clear the status display
      setStatus(null);
      return;
    }
    if (activeId) return;
    refreshStatus(activeAgentId, true).catch(showError);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- probe only on agent/session switch edges; refreshStatus/showError reference changes must not retrigger probing
  }, [activeAgentId, activeId]);

  useEffect(() => {
    const latest = events[events.length - 1];
    if (!isAcpAuthenticationFailure(latest)) return;
    refreshStatus(activeAgentId).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps -- re-check auth only on the event-sequence edge; refreshStatus reference changes must not retrigger probing
  }, [events.length, activeAgentId]);

  // 一次性模型探针：切换/删除 Provider（或恢复官方）后设置页会写探针标记。
  // 草稿态（!activeId）本来不连接 ACP，这里破例主动连接一次，用新 Provider
  // 的真实 session/new 上报覆盖 reseed 的占位快照，之后恢复懒加载。标记先清
  // 再探（一次性、防重入）；失败静默，保留占位快照不影响使用。
  useEffect(() => {
    if (activeId || isNativeAgent) return;
    if (!activeStatus?.installed || !activeStatus?.authenticated) return;
    if (!consumeAcpModelsProbePending(draftAgentId)) return;
    let alive = true;
    invoke('probe_acp_agent_models', { agent: draftAgentId })
      .then(info => {
        if (!alive || !info) return;
        const snapshot = rememberDraftControls(draftAgentId, info);
        if (snapshot) {
          setDraftControlsCache(current => ({ ...current, [draftAgentId]: snapshot }));
        }
      })
      .catch(() => {});
    return () => { alive = false; };
  }, [activeId, isNativeAgent, draftAgentId, activeStatus?.installed, activeStatus?.authenticated]);

  useEffect(() => {
    if (!activeId) {
      activeIdRef.current = null;
      sessionLoadRequestRef.current += 1;
      if (preserveDraftWorkspaceRef.current) preserveDraftWorkspaceRef.current = false;
      else {
        setDraftWorkspacePath(null);
        // The binding travels with the staged path: resetting the draft but
        // keeping it would let a stale project binding leak into the next
        // temporary creation's payload (review #484 round-5 M4).
        setDraftProjectBinding(null);
      }
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously reset events/pending/session info when returning to draft; one-shot mirror
      setEvents([]);
      setPending([]);
      setPendingElicitations([]);
      setSessionInfo(null);
      setSessionInfoSessionId(null);
      setSessionLoading(false);
      return;
    }
    if (skipNextActiveLoadRef.current === activeId) {
      skipNextActiveLoadRef.current = null;
      return;
    }
    loadSession(activeId).catch(showError);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- load only on the session switch edge; loadSession/showError reference changes must not retrigger loading
  }, [activeId]);

  useEffect(() => {
    if (draftEpochRef.current === draftEpoch) return;
    draftEpochRef.current = draftEpoch;
    beginDraft(null, { clearComposer: true });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- reset only on the draft-epoch edge; beginDraft reference changes must not re-clear the draft
  }, [draftEpoch]);

  useEffect(() => {
    if (!activeStatus?.login_in_progress) return;
    const stopPolling = startSerialStatusPolling(() => refreshStatus(activeAgentId), 750, 750);
    return () => { void stopPolling(); };
    // eslint-disable-next-line react-hooks/exhaustive-deps -- poll only on the login-in-progress edge; refreshStatus reference changes must not restart the poll chain
  }, [activeAgentId, activeStatus?.login_in_progress]);

  // 切会话/回草稿时关掉记忆弹层（徽标内容按新会话 lane 自动切换）。
  useEffect(() => {
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously close the memory popover on session switch; one-shot mirror
    setMemoryOpen(false);
  }, [activeId]);

  useEffect(() => {
    const element = scroller.current;
    if (!element) return;
    const onScroll = () => {
      const transition = transitionConversationScrollState({
        scrollElement: element,
        following: autoScrollRef.current,
        previousScrollTop: lastScrollTopRef.current,
        previousScrollHeight: lastScrollHeightRef.current,
      });
      lastScrollTopRef.current = transition.scrollTop;
      lastScrollHeightRef.current = transition.scrollHeight;
      autoScrollRef.current = transition.following;
      const shouldShow = !autoScrollRef.current
        && element.scrollHeight > element.clientHeight + 4;
      setShowScrollBottom(current => current === shouldShow ? current : shouldShow);
    };
    onScroll();
    element.addEventListener('scroll', onScroll, { passive: true });
    return () => element.removeEventListener('scroll', onScroll);
  }, []);

  useEffect(() => {
    const element = scroller.current;
    if (!element) return;
    if (hasRichTextSelection(element)) return;
    if (autoScrollRef.current) {
      element.scrollTop = element.scrollHeight;
      setShowScrollBottom(false);
      return;
    }
    const shouldShow = element.scrollHeight > element.clientHeight + 4;
    setShowScrollBottom(current => current === shouldShow ? current : shouldShow);
  }, [events.length, visibleTurns.length, nativeLaneTick]);

  useEffect(() => {
    autoScrollRef.current = true;
    lastScrollTopRef.current = 0;
    // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously hide the scroll-to-bottom button when a session switch resets the scroll baseline
    setShowScrollBottom(false);
    const frame = window.requestAnimationFrame(() => {
      const element = scroller.current;
      if (element) {
        element.scrollTop = element.scrollHeight;
        lastScrollTopRef.current = element.scrollTop;
        lastScrollHeightRef.current = element.scrollHeight;
      }
    });
    return () => window.cancelAnimationFrame(frame);
  }, [activeId]);

  // Shared ChatView/CodexAcpView bottom-follower wiring. The codex content
  // element is statically mounted (no conditional timeline wrapper), so
  // `hasMessages` is constant true and the effect re-runs only on session
  // switch — the same [activeId] dependency the inline effect had.
  useConversationBottomFollower({
    scrollRef: scroller,
    contentRef: conversationContentRef,
    autoScrollRef,
    lastScrollTopRef,
    lastScrollHeightRef,
    setShowScrollBottom,
    activeSessionId: activeId,
    hasMessages: true,
  });

  function scrollConversationToBottom() {
    const element = scroller.current;
    if (!element) return;
    autoScrollRef.current = true;
    setShowScrollBottom(false);
    // Smooth gliding through a virtualized document mounts and unmounts
    // rows for its whole duration while estimates go stale; jump instead
    // (same decision as the overflowAnchor gate below).
    const virtualized = shouldVirtualizeConversationTurns(visibleTurns.length, scroller);
    element.scrollTo({ top: element.scrollHeight, behavior: virtualized ? 'auto' : 'smooth' });
  }

  function beginRuntimeOperation(agentId, operation) {
    setRuntimeOperations(current => ({ ...current, [agentId]: operation }));
    setRuntimeErrors(current => ({ ...current, [agentId]: '' }));
  }

  function finishRuntimeOperation(agentId, operation) {
    setRuntimeOperations(current => {
      if (current[agentId] !== operation) return current;
      const next = { ...current };
      delete next[agentId];
      return next;
    });
  }

  function showRuntimeError(agentId, nextError) {
    console.error(`${agentId} runtime operation failed:`, nextError);
    const message = !isWeb && codexCopy.showRawErrors
      ? String(nextError)
      : codexCopy.operationFailed;
    setRuntimeErrors(current => ({ ...current, [agentId]: message }));
  }

  async function install(actionOverride = null) {
    const agentId = activeAgentId;
    beginRuntimeOperation(agentId, 'install');
    setError('');
    const stopPolling = startSerialStatusPolling(() => refreshStatus(agentId));
    try {
      const payload = { agent: agentId };
      if (typeof actionOverride === 'string' && actionOverride) payload.action = actionOverride;
      const next = await invoke('install_acp_agent', payload);
      acceptStatus(agentId, next);
    }
    catch (err) { showRuntimeError(agentId, err); }
    finally {
      await stopPolling();
      await refreshStatus(agentId).catch(() => {});
      finishRuntimeOperation(agentId, 'install');
    }
  }

  async function login() {
    const agentId = activeAgentId;
    beginRuntimeOperation(agentId, 'login');
    setError('');
    try {
      const next = await invoke('login_acp_agent', { agentId });
      acceptStatus(agentId, next);
    }
    catch (err) { showRuntimeError(agentId, err); }
    finally { finishRuntimeOperation(agentId, 'login'); }
  }

  async function switchAccount() {
    const agentId = activeAgentId;
    setAccountMenuOpen(false);
    if (serviceFailure?.key) setDismissedFailureKey(serviceFailure.key);
    beginRuntimeOperation(agentId, 'switch-account');
    setError('');
    try {
      const next = await invoke('switch_acp_agent_account', { agentId });
      acceptStatus(agentId, next);
    } catch (err) {
      showRuntimeError(agentId, err);
    } finally {
      finishRuntimeOperation(agentId, 'switch-account');
    }
  }

  async function openLogin() {
    const agentId = activeAgentId;
    setRuntimeErrors(current => ({ ...current, [agentId]: '' }));
    try { await invoke('open_acp_agent_login_url', { agentId }); }
    catch (err) { showRuntimeError(agentId, err); }
  }

  async function submitLoginCode(code) {
    const agentId = activeAgentId;
    setRuntimeErrors(current => ({ ...current, [agentId]: '' }));
    try {
      await invoke('submit_acp_agent_login_code', { agentId, code });
      await refreshStatus(agentId);
    } catch (err) {
      showRuntimeError(agentId, err);
    }
  }

  /// send 与 sendNative 共用的草稿交接/收尾管线：把发送操作绑定到当前（或即将
  /// 创建的）会话，首次物化会话时转移草稿附件/工作区引用，随后执行调用方差异
  /// 部分（materializeDraft：建会话后的准备；sendBody：实际发送），最后统一收尾
  /// （updateAttachments 过滤 + removeAcpDraftItems）与 catch 分流（仍持有操作
  /// → 上屏错误并恢复输入框；已切会话 → 只记日志不吞错）与 finally。
  async function runAcpSendPipeline({
    message,
    readyAttachments,
    attachmentsAtSend,
    workspaceReferencesAtSend,
    prepareSession,
    materializeDraft,
    sendBody,
    draftFailureCleanup,
    backgroundErrorLabel,
    voiceOperationId,
  }) {
    let targetId = activeId;
    const materializingDraft = !targetId;
    let operation = beginAcpSendOperation(targetId);
    if (!operation) return false;
    setError('');
    try {
      if (!targetId) {
        // Park before materialization too: a cancel during createSession
        // must wait for the admission result instead of recording
        // voice_cancelled for a message that is then delivered (begin is
        // idempotent; the begin after creation binds the created session).
        if (voiceOperationId && bridge.voice && typeof bridge.voice.beginVoiceSubmission === 'function') {
          bridge.voice.beginVoiceSubmission(voiceOperationId);
        }
        const created = await createSession({
          shouldActivate: () => canApplyAcpSendOperation(operation),
          prepareSession,
        });
        targetId = created.id;
        // First-turn materialization: the voice operation's submission gate
        // binds to the really created session (shared voice bookkeeping; ACP
        // itself never reports a chat task attempt).
        if (voiceOperationId && bridge.voice && typeof bridge.voice.beginVoiceSubmission === 'function') {
          bridge.voice.beginVoiceSubmission(voiceOperationId, targetId);
        }
        if (created.activated && activeIdRef.current === targetId) {
          acpSendOperationTracker.switchSession(targetId);
          operation = beginAcpSendOperation(targetId);
        }
        if (materializeDraft) await materializeDraft({ created, targetId, operation });
        setAttachmentDrafts(current => transferAcpDraftItems(
          current,
          DRAFT_ATTACHMENT_KEY,
          targetId,
          attachmentsAtSend,
          attachment => attachment.id,
        ));
        setWorkspaceReferenceDrafts(current => transferAcpDraftItems(
          current,
          DRAFT_ATTACHMENT_KEY,
          targetId,
          workspaceReferencesAtSend,
          reference => reference,
        ));
      } else if (voiceOperationId && bridge.voice && typeof bridge.voice.beginVoiceSubmission === 'function') {
        // Existing-session send: park the operation before dispatch too, so a
        // cancel during the in-flight send waits for the admission result
        // instead of recording voice_cancelled for a message that was
        // delivered (same contract as the first-turn branch above).
        bridge.voice.beginVoiceSubmission(voiceOperationId, targetId);
      }
      await sendBody({ targetId, operation });
      updateAttachments(targetId, current => current.filter(
        attachment => readyAttachments.every(ready => ready.id !== attachment.id),
      ));
      setWorkspaceReferenceDrafts(current => removeAcpDraftItems(
        current,
        targetId,
        workspaceReferencesAtSend,
        reference => reference,
      ));
      // A dispatched ACP send ends its voice operation; without this the
      // accepted record would sit pending forever (leaking its audio chunks).
      if (voiceOperationId && bridge.voice?.completeVoiceSubmission) {
        bridge.voice.completeVoiceSubmission(voiceOperationId, targetId, true);
      }
      // Voice sendTask treats === false as failure: a real acceptance must explicitly report success.
      return true;
    } catch (err) {
      if (materializingDraft && draftFailureCleanup) draftFailureCleanup();
      // A failed ACP send un-parks its voice operation and keeps the
      // retryable association (same contract as the chat lane's rejections).
      if (voiceOperationId && bridge.voice?.completeVoiceSubmission) {
        bridge.voice.completeVoiceSubmission(voiceOperationId, targetId || null, false);
      }
      if (canApplyAcpSendOperation(operation)) {
        showError(err);
        setDraft(message);
      } else {
        // The user switched sessions before this send failed. The draft
        // belongs to the original session, so keep the new session's UI
        // untouched, but never swallow the failure silently.
        console.error(`[codex] background ${backgroundErrorLabel} send failed`, err);
      }
      return false;
    } finally {
      finishAcpSendOperation(operation);
    }
  }

  async function send(messageOverride, sendOptions) {
    const hasMessageOverride = typeof messageOverride === 'string';
    if (!hasMessageOverride && nativeVoice && nativeVoice.editPreview) {
      return nativeVoice.applyVoiceEditPreview({ send: true });
    }
    const message = String(hasMessageOverride ? messageOverride : draft).trim();
    const attachmentsAtSend = attachments;
    const readyAttachments = attachments.filter(attachment => (
      attachment.status === 'ready' && attachment.result
    ));
    const workspaceReferencesAtSend = workspaceReferences;
    const draftAgentAtSend = draftAgentId;
    const draftConfigAtSend = draftConfigSelections[draftAgentAtSend];
    const voiceOperationId = sendOptions && sendOptions.voiceOperationId;
    if ((!message && !readyAttachments.length && !workspaceReferences.length)
      || composerSendBlockers.busy || composerSendBlockers.working || composerSendBlockers.configApplying) return false;
    if (composerSendBlockers.authMissing) {
      setError(codexCopy.loginRequiredBeforeSend);
      return false;
    }
    if (composerSendBlockers.pendingAttachment) {
      setError(codexCopy.attachmentsParsing);
      return false;
    }
    if (composerSendBlockers.workspaceUnavailable) return false;
    if (composerSendBlockers.sessionNotReady) return false;
    if (isNativeAgent) {
      return sendNative(message, readyAttachments, voiceOperationId);
    }
    return runAcpSendPipeline({
      message,
      readyAttachments,
      attachmentsAtSend,
      workspaceReferencesAtSend,
      backgroundErrorLabel: 'ACP',
      voiceOperationId,
      materializeDraft: async ({ created, targetId, operation }) => {
        const appliedInfo = await applyDraftConfigSelections(
          targetId,
          created.info,
          draftConfigAtSend,
          () => canApplyAcpSendOperation(operation),
        );
        if (appliedInfo && appliedInfo !== created.info) applySessionInfo(appliedInfo, targetId);
        setDraftConfigSelections(current => {
          if (current[draftAgentAtSend] !== draftConfigAtSend) return current;
          const next = { ...current };
          delete next[draftAgentAtSend];
          return next;
        });
      },
      sendBody: async ({ targetId, operation }) => {
        if (canApplyAcpSendOperation(operation)) {
          autoScrollRef.current = true;
          setShowScrollBottom(false);
          setDraft('');
        }
        await submitAcpPrompt({
          sessionId: targetId,
          message,
          attachments: readyAttachments.map(attachment => attachment.result),
          workspaceReferences: workspaceReferencesAtSend,
        });
      },
    });
  }

  /// 原生（品悟 Engine）发送：草稿态先建会话（强制临时工作区），随后走 chat 命令；
  /// 用户气泡乐观插入 lane，chat 命令同步失败（空消息 / turn 占用等）时回滚。
  async function sendNative(message, readyAttachments, voiceOperationId) {
    const attachmentsAtSend = attachments;
    const workspaceReferencesAtSend = workspaceReferences;
    const nativeDraftControlsAtSend = nativeDraftControls;
    return runAcpSendPipeline({
      message,
      readyAttachments,
      attachmentsAtSend,
      workspaceReferencesAtSend,
      backgroundErrorLabel: 'native',
      voiceOperationId,
      prepareSession: async sessionId => {
        const prepared = await persistNativeDraftControls(
          sessionId,
          nativeDraftControlsAtSend,
        );
        if (prepared) {
          nativeDraftControlsHandoffRef.current = {
            sessionId,
            controls: nativeDraftControlsAtSend,
          };
        }
      },
      materializeDraft: async ({ created }) => {
        // Activation invalidates the draft-scoped operation token. Report preparation
        // failures only after rebinding to the created session so the visible error path
        // remains current and the user's message is restored for retry in this session.
        if (created.preparationError) throw created.preparationError;
        // prepareSession has already persisted the draft controls before loadSession,
        // and the authoritative load now owns the displayed values. Clear only after
        // that handoff completes so the selected model label remains stable.
        clearNativeDraftControls(nativeDraftControlsAtSend);
      },
      sendBody: async ({ targetId, operation }) => {
        const referenceMentions = workspaceReferencesAtSend.map(path => `@${path}`).join(' ');
        const referencePrefix = workspaceReferencesAtSend.length
          ? `${referenceMentions}\n\n`
          : '';
        const attachmentLead = message ? '\n' : '';
        const displayText = message + (readyAttachments.length
          ? `${attachmentLead}📎 ${readyAttachments.map(attachment => attachment.basename).join(', ')}`
          : '');
        const lane = getNativeLane(targetId);
        const optimisticId = appendLocalUserMessage(lane, displayText);
        setNativeLaneTick(tick => tick + 1);
        if (canApplyAcpSendOperation(operation)) {
          autoScrollRef.current = true;
          setShowScrollBottom(false);
          setDraft('');
        }
        try {
          await invoke('chat', {
            message: referencePrefix + message,
            attachments: readyAttachments.map(attachment => attachment.result),
            sessionId: targetId,
            // 逐轮工具白名单入口（R-2）：参数链路对 code 会话已贯通（后端 op
            // allowed_tools 按此生效），本期恒 false 不限制；S-1 安全分化落地时
            // 按 SessionPolicy 逐轮驱动（docs/code-mode-解耦与权限持久化-改动说明.md）。
            restrictTools: false,
          });
          // 发送成功 = 新一轮已受理：code scope 未提交的「打开」转正锁死。
          notifyChatRoundCommitted('code');
        } catch (sendError) {
          removeLocalUserMessage(lane, optimisticId);
          setNativeLaneTick(tick => tick + 1);
          throw sendError;
        }
      },
      draftFailureCleanup: () => clearNativeDraftControls(nativeDraftControlsAtSend),
    });
  }

  async function cancel() {
    if (!activeId) return;
    if (isNativeAgent) {
      await invoke('cancel_generation', { sessionId: activeId }).catch(showError);
      return;
    }
    await cancelAcpSession(activeId).catch(showError);
  }

  /// 原生会话的选择确认卡提交/取消：chat:user_input_required → submit_user_input /
  /// cancel_user_input（显式 sessionId，不经过 bridge 全局 activeSession）。
  async function respondNativeInput(toolCallId, answers) {
    if (!activeId) return;
    // entry 捕获 sid：invoke 挂起期间用户切到别的原生会话时，await 后重新读
    // activeId 会把 restoredAnswers 写进（或找不到卡而漏写）错误 lane——与 bridge
    // submitUserInput 的 sid 捕获同一约定。
    const sid = activeId;
    setRespondingSessionId(sid); setError('');
    try {
      await invoke('submit_user_input', { toolCallId, answers, sessionId: sid });
      markNativeInputResolved(sid, toolCallId, 'submitted', answers);
    } catch (err) {
      if (sid === activeIdRef.current) showError(err);
    } finally {
      setRespondingSessionId(current => current === sid ? null : current);
    }
  }

  async function cancelNativeInput(toolCallId) {
    if (!activeId) return;
    const sid = activeId;
    setRespondingSessionId(sid); setError('');
    try {
      await invoke('cancel_user_input', { toolCallId, sessionId: sid });
      markNativeInputResolved(sid, toolCallId, 'cancelled');
    } catch (err) {
      if (sid === activeIdRef.current) showError(err);
    } finally {
      setRespondingSessionId(current => current === sid ? null : current);
    }
  }

  function markNativeInputResolved(sessionId, toolCallId, cardState, answers) {
    const lane = getNativeLane(sessionId);
    // 无条件按 type + toolCallId 定位：chat:tool_end（applyNativeChatEvent 同样按
    // !item.resolved 查找）可能先于 invoke 返回把卡置为 resolved，若这里仍要求
    // !item.resolved 会因竞态漏写 restoredAnswers，重挂载时历史卡丢失选中态。
    const card = [...lane.items].reverse().find(item => (
      item && item.type === 'user_input' && item.toolCallId === toolCallId
    ));
    if (card) {
      card.resolved = true;
      card.cardState = cardState;
      // 提交后立即记住答案：即使不切会话、仅组件重挂载，历史卡也能恢复选中态。
      if (cardState === 'submitted' && Array.isArray(answers) && answers.length) {
        card.restoredAnswers = answers;
      }
    }
    setNativeLaneTick(tick => tick + 1);
  }

  // The native lane's tri-mode approval-card decision: semantics mirror respondNativeInput — sid captured at
  // entry (a session switch during the await must not write the terminal state into the wrong lane); success
  // writes the terminal state per the decision (a successful decide_approval broadcasts chat:approval_resolved
  // for other surfaces to converge; this lane's card settles in place from the return, a replayed same-id echo
  // is a no-op on a decided card); failure only notifies — the backend restored the registry entry untouched, and the card stays active and retryable.
  async function decideNativeApproval(approvalId, decision) {
    if (!activeId || !approvalId) return;
    const sid = activeId;
    // In-flight re-entry guard (the same pattern as interaction.js decideApproval's card.submitting):
    // `responding` is React state and commits one frame late — a double-click inside the same commit
    // frame passes the disabled check twice and dispatches two decide_approval calls. Set submitting
    // synchronously on the lane card object, refuse re-entry before the await, release in finally.
    const card = getNativeLane(sid).items.find(item => (
      item && item.type === 'approval' && item.approvalId === approvalId
    ));
    if (card) {
      // resolved refuses re-entry too (round-10 review, same as the chat lane's decideApproval):
      // in the window where the card has already settled in place (local settle / resolved echo /
      // done sweep) but the button has not yet unmounted with the next frame, re-entry would only
      // dispatch a redundant decide_approval the backend must reject and flash an error notice.
      if (card.submitting || card.resolved) return;
      card.submitting = true;
      // The visual half must not depend on memo-comparator identity: bump the tick so the in-place submitting flag reliably renders the disabled/Submitting row (round-32 n).
      setNativeLaneTick(tick => tick + 1);
    }
    setRespondingSessionId(sid); setError('');
    try {
      await invoke('decide_approval', { sessionId: sid, approvalId, decision });
      markNativeApprovalResolved(sid, approvalId, decision);
    } catch (err) {
      // Round-13 review (parity with the main lane's decideApproval): the
      // failure is recorded on the ORIGINATING lane regardless of which
      // session is now active — gating the only feedback on
      // `sid === activeIdRef.current` dropped a failed interaction entirely
      // when the user switched away mid-decision. The toast still fires when
      // the user is watching this lane.
      appendNativeSystemItem(getNativeLane(sid), `${codexCopy.nativeApprovalDecisionFailed}${err && err.message ? err.message : err}`);
      // The failure notice must be visible immediately: in an idle session
      // no follow-up lane event fires, so without the bump the card just
      // stays clickable with no feedback (round-16 review).
      setNativeLaneTick(tick => tick + 1);
      if (sid === activeIdRef.current) showError(err);
      // Reconcile (review item 4): a reload/hydration landing inside the
      // decision window wiped the lane (hydrate rebuilds from SavedSession
      // and approval cards are live-only), while the deterministic-refusal
      // arm has meanwhile put the registry entry back WITHOUT any broadcast
      // — the retryable card is backend-present but UI-invisible until the
      // next loadSession. Re-run the same snapshot replay the restoration
      // path uses (one shared helper, no drift): idempotent via the
      // approvalId dedup + decided-id tombstones; the terminal fence guards
      // a mid-window turn terminal. No reload → the card is present → dedup
      // no-op; the unknown-outcome arm dropped the entry → empty fetch →
      // nothing resurrected; deterministic refusal → the card returns. The
      // backend restore precedes the command Err, so this fetch observes the
      // final registry state.
      const restored = await replayNativePendingApprovals({
        lane: getNativeLane(sid),
        sessionId: sid,
        fetchPendingApprovals: target => invoke('get_pending_approvals', { sessionId: target }),
      });
      if (restored) setNativeLaneTick(tick => tick + 1);
    } finally {
      if (card) card.submitting = false;
      setRespondingSessionId(current => current === sid ? null : current);
    }
  }

  function markNativeApprovalResolved(sessionId, approvalId, decision) {
    const lane = getNativeLane(sessionId);
    const card = lane.items.find(item => (
      item && item.type === 'approval' && item.approvalId === approvalId
    ));
    if (card) {
      card.resolved = true;
      card.cardState = decision === 'deny' ? 'denied'
        : decision === 'allow_for_session' ? 'allowed_session'
        : 'allowed';
    }
    setNativeLaneTick(tick => tick + 1);
  }

  // 原生车道手动压缩：直接调 compact_now 命令（与 work 侧共享同一条命令）——调完后，
  // 进行中/结果由 chat:compaction 系统项呈现（compactStart/compactDone/compactFail）；
  // invoke 本身失败按 work 侧同款补一条 compactFail 系统提示项。
  async function compactNativeSession() {
    const sid = activeId;
    if (!sid || !isNativeAgent) return;
    const lane = getNativeLane(sid);
    if (lane.busy || lane.compacting) return;
    setError('');
    try {
      await invoke('compact_now', { sessionId: sid });
    } catch (err) {
      const rawError = String(err && err.message ? err.message : err || '');
      const detail = rawError.includes('session_engine_not_running')
        ? codexCopy.nativeCompactInactive
        : rawError;
      appendNativeSystemItem(lane, `${codexCopy.compactFail}: ${detail}`);
      setNativeLaneTick(tick => tick + 1);
    }
  }

  // 记忆条目的类型标签：复用设置页 memoryTypes 三语；profile 类对应设置页"个人资料"。
  function nativeMemoryKindLabel(kind) {
    const detail = t.uiSettingsDetail || {};
    if (kind === 'profile') return detail.profile || kind;
    return (detail.memoryTypes && detail.memoryTypes[kind]) || kind || codexCopy.nativeMemory;
  }

  // 原生车道方案卡【批准】：语义镜像 bridge interaction.acceptPlan——乐观置卡 +
  // 用户回声（display_message 与按钮同文），accept_plan 失败按 plan_not_active 分流回滚。
  async function acceptNativePlan(card) {
    const sid = activeId;
    if (!sid || !isNativeAgent || busy) return;
    const lane = getNativeLane(sid);
    const planId = String(card.planId || '').trim();
    const stillActionable = Boolean(planId) && lane.items.some(item => (
      item === card && item.cardState === 'active' && !item.resolved
    ));
    if (!stillActionable) return;
    setError('');
    card.cardState = 'approved';
    card.resolved = true;
    card.statusKey = 'approved';
    const echoText = t.planGo;
    const echoId = appendLocalUserMessage(lane, echoText);
    setNativeLaneTick(tick => tick + 1);
    try {
      await invoke('accept_plan', {
        sessionId: sid,
        planId,
        planMarkdown: card.planMarkdown || '',
        displayMessage: echoText,
      });
      // 接受方案 = 新一轮已受理：code scope 未提交的「打开」转正锁死。
      notifyChatRoundCommitted('code');
    } catch (err) {
      const errorText = String(err && err.message ? err.message : err || '');
      const planNotActive = errorText.includes('plan_not_active');
      if (planNotActive) {
        card.cardState = 'frozen';
        card.resolved = true;
        card.statusKey = 'historical';
      } else {
        card.cardState = 'active';
        card.resolved = false;
        card.statusKey = '';
      }
      removeLocalUserMessage(lane, echoId);
      appendNativeSystemItem(lane, `${codexCopy.nativePlanAcceptFailed}${errorText}`);
      setNativeLaneTick(tick => tick + 1);
      refreshNativeControls(sid).catch(() => {});
      return;
    }
    // accept_plan 已把会话切到 Yolo：同步底栏 mode chip。
    refreshNativeControls(sid).catch(() => {});
  }

  // 原生车道方案卡【放弃】：语义镜像 bridge interaction.discardPlan——只关卡片不动
  // mode（放弃方案 ≠ 退出 Plan）；失败按 plan_not_active 分流恢复/冻结。
  async function discardNativePlan(card) {
    const sid = activeId;
    if (!sid || !isNativeAgent) return;
    const lane = getNativeLane(sid);
    const planId = String(card.planId || '').trim();
    if (!planId || card.resolved || card.cardState !== 'active') return;
    setError('');
    card.cardState = 'frozen';
    card.resolved = true;
    card.statusKey = 'discarded';
    setNativeLaneTick(tick => tick + 1);
    try {
      await invoke('discard_plan', { sessionId: sid, planId });
    } catch (err) {
      const errorText = String(err && err.message ? err.message : err || '');
      const planNotActive = errorText.includes('plan_not_active');
      if (planNotActive) {
        card.statusKey = 'historical';
        refreshNativeControls(sid).catch(() => {});
      } else {
        card.cardState = 'active';
        card.resolved = false;
        card.statusKey = '';
      }
      appendNativeSystemItem(lane, `${codexCopy.nativePlanDiscardFailed}${errorText}`);
      setNativeLaneTick(tick => tick + 1);
    }
  }

  // 原生（品悟）车道 deepseek 投影项渲染：agent_message 用 lane 保存的原始 markdown；
  // user_input 走选择确认卡；plan_card 走方案审批卡；careful_blocked 是拦截提示
  // （无需交互）；system 是引擎透传提示。reasoning / tool_group 由 ConversationTimeline 默认渲染。
  function renderNativeItem(item) {
    if (item.type === 'agent_message' && item.legacyItem) {
      return (
        <ConversationMarkdown
          text={item.legacyItem.text}
          streaming={item.status === 'in_progress'}
          copy={t.uiConversation}
          onOpenExternal={(url) => openAcpExternalUrl(url).catch(showError)}
          onOpenResource={isWeb ? undefined : openWorkspaceResource}
        />
      );
    }
    if (item.type === 'plan' && item.extensionType === 'plan_card' && item.legacyItem) {
      return (
        <NativePlanCard
          item={item.legacyItem}
          theme={theme}
          t={t}
          copy={codexCopy}
          modePlan={nativeModeValue === 'plan'}
          busy={busy}
          onAccept={card => acceptNativePlan(card).catch(showError)}
          onDiscard={card => discardNativePlan(card).catch(showError)}
        />
      );
    }
    if (item.type === 'user_input' && item.legacyItem) {
      return (
        <NativeUserInputCard
          item={item.legacyItem}
          responding={responding}
          onSubmitAnswers={respondNativeInput}
          onCancelInput={cancelNativeInput}
          copy={codexCopy}
          conversationCopy={t.uiConversation}
        />
      );
    }
    if (item.extensionType === 'approval' && item.legacyItem) {
      return (
        <NativeApprovalCard
          item={item.legacyItem}
          responding={responding}
          t={t}
          copy={codexCopy}
          onDecide={(decision) => decideNativeApproval(item.legacyItem.approvalId, decision).catch(showError)}
        />
      );
    }
    if (item.type === 'permission' && item.extensionType === 'careful_blocked') {
      return (
        <div className="rounded-xl border border-red-500/20 bg-red-500/[0.06] px-3 py-2 text-[12px] text-red-600 dark:text-red-300">
          {codexCopy.nativeBlockedNotice}
        </div>
      );
    }
    if (item.type === 'system_notice' && item.legacyItem) {
      const legacy = item.legacyItem;
      if (legacy.compactPhase) {
        const label = {
          start: codexCopy.compactStart,
          fail: codexCopy.compactFail,
          cancel: codexCopy.compactCancel,
        }[legacy.compactPhase] || codexCopy.compactDone;
        return (
          <div className="px-1 text-[11px] text-gray-400">
            {label}{legacy.text ? ` · ${legacy.text}` : ''}
          </div>
        );
      }
      if (legacy.toolGateDecision) {
        const hasStructuredAuditDetails = ['toolName', 'reason', 'risk']
          .some(key => Object.prototype.hasOwnProperty.call(legacy, key));
        if (!hasStructuredAuditDetails && legacy.text) {
          return <div className="px-1 text-[11px] text-gray-400">{legacy.text}</div>;
        }
        return (
          <div className="px-1 text-[11px] text-gray-400">
            {codexCopy.nativeToolGateDecision(
              legacy.toolName,
              legacy.decision,
              legacy.reason,
              legacy.risk,
              legacy.agentId,
            )}
          </div>
        );
      }
      if (legacy.guardrailDenied) {
        // tri-mode guardrail hard deny (no card): localized copy mapped from the stable reason key; unknown keys pass through verbatim.
        return (
          <div className="px-1 text-[11px] text-gray-400">
            {codexCopy.nativeGuardrailDenied}{legacy.toolName ? `: ${legacy.toolName} — ` : ': '}
            {nativeGuardrailReasonText(legacy.reason, codexCopy)}
          </div>
        );
      }
      return <div className="px-1 text-[11px] text-gray-400">{legacy.text}</div>;
    }
    // ConversationTimeline only falls through to its DefaultItem renderer when
    // renderItem yields undefined — no return statement here (an explicit null
    // would suppress the default rendering of unhandled types such as
    // reasoning and tool_group).
  }

  async function openWorkspaceResource(resourcePath) {
    if (!activeId || !resourcePath) return;
    try {
      await invoke('open_codex_workspace_resource', {
        sessionId: activeId,
        resourcePath: String(resourcePath),
      });
    } catch (err) {
      showError(err);
    }
  }

  async function respond(toolCallId, optionId) {
    const request = pending.find(item => item.toolCallId === toolCallId);
    const targetId = request?.sessionId || activeId;
    if (!targetId || targetId !== activeIdRef.current) return;
    setRespondingSessionId(targetId); setError('');
    try {
      await respondAcpPermission({ sessionId: targetId, toolCallId, optionId });
      setPending(current => current.filter(item => (
        item.sessionId !== targetId || item.toolCallId !== toolCallId
      )));
    } catch (err) {
      if (targetId === activeIdRef.current) showError(err);
    }
    finally {
      setRespondingSessionId(current => current === targetId ? null : current);
    }
  }

  async function respondElicitation(elicitationId, action, content) {
    const request = pendingElicitations.find(item => item.elicitationId === elicitationId);
    const targetId = request?.sessionId || activeId;
    if (!targetId || targetId !== activeIdRef.current) return;
    setRespondingSessionId(targetId); setError('');
    try {
      await respondAcpElicitation({ sessionId: targetId, elicitationId, action, content });
      setPendingElicitations(current => current.filter(
        item => item.sessionId !== targetId || item.elicitationId !== elicitationId,
      ));
    } catch (err) {
      if (targetId === activeIdRef.current) showError(err);
    }
    finally {
      setRespondingSessionId(current => current === targetId ? null : current);
    }
  }

  /// changeModel / changeConfig / changeMode 的共用骨架：guard 与草稿暂存由调用方
  /// 表达（三者各自校验的字段与暂存形状不同），这里统一认领 config 操作（key 命名
  /// 占用的配置槽，供「配置应用中」UI 显示）、执行 setter，并仅当操作仍是当前持有
  /// 时投影权威 session info；错误也只对当前持有者上屏。
  async function applyAcpConfigChange(key, setter) {
    const targetId = activeId;
    const operation = beginAcpConfigOperation(targetId, key);
    if (!operation) return;
    setError('');
    try {
      const next = await setter(targetId);
      if (canApplyAcpConfigOperation(operation)) applySessionInfo(next, targetId);
    } catch (err) {
      if (canApplyAcpConfigOperation(operation)) showError(err);
    } finally {
      finishAcpConfigOperation(operation);
    }
  }

  async function changeModel(modelId) {
    if (!modelId || activeRuntimeBusy || configApplying) return;
    if (!activeId) {
      stageDraftConfigSelection({ model: modelId });
      return;
    }
    await applyAcpConfigChange('model', targetId => setAcpModel(targetId, modelId));
  }

  async function changeConfig(configId, valueId) {
    if (activeRuntimeBusy || configApplying) return;
    if (!activeId) {
      stageDraftConfigSelection({ configs: { [configId]: valueId } });
      return;
    }
    await applyAcpConfigChange(configId, targetId => setAcpConfigOption(targetId, configId, valueId));
  }

  async function changeMode(modeId) {
    if (!modeId || activeRuntimeBusy || configApplying) return;
    if (!activeId) {
      stageDraftConfigSelection({ mode: modeId });
      return;
    }
    await applyAcpConfigChange('mode', targetId => setAcpMode(targetId, modeId));
  }

  // Align to project (§9.7): the session keychain is replaced by the owning
  // project's full root set at that moment; typed rejections map to copy by
  // marker and any other failure gets the generic toast; on success the
  // session list refreshes (the chip's roots update with the list).
  async function alignKeychainToProject() {
    if (!activeId) return;
    try {
      const outcome = await alignAcpSession(activeId);
      if (outcome && outcome.applied) {
        await refreshSessions().catch(() => {});
        // live_push_failed: written, but the live engine kept the previous
        // (possibly wider) root set — surface it (review #484 round-9 N2).
        // Round-10 M2: a failed sidecar rewrite (index committed, disk copy
        // stale) must surface like the other over-grant windows, not toast as
        // a plain success.
        if (onNotify) {
          onNotify(outcome.sidecar_stale
            ? t.uiKeychain.alignSidecarStale
            : (outcome.live_push_failed ? t.uiKeychain.alignPushDeferred : t.uiKeychain.alignDone));
        }
      } else if (outcome && outcome.reason === 'no_change' && onNotify) {
        onNotify(t.uiKeychain.alignNoChange);
      } else if (outcome && outcome.reason === 'write_skipped' && onNotify) {
        // Nothing failed and nothing was written (the binding store had no
        // readable record) — surfacing it beats silence either way.
        onNotify(t.uiKeychain.alignWriteSkipped);
      } else if (outcome && outcome.reason === 'no_project' && onNotify) {
        onNotify(t.uiKeychain.alignNoProject);
      } else if (onNotify) {
        // Any other non-applied outcome is unexpected; surface it instead of
        // failing silently (chat lane parity, review #484 m2).
        onNotify(t.uiKeychain.alignFailed);
      }
    } catch (error) {
      const message = String((error && error.message) || error || '');
      // Typed markers map to copy (ALIGN_BUSY/ALIGN_NO_WORKSPACE are thrown
      // as-is by acpClient); unexpected failures get the generic toast
      // (chat lane parity, review #484 m2).
      if (onNotify) {
        onNotify(alignErrorCopy(message, t.uiKeychain));
      } else {
        showError(error);
      }
    }
  }

  return (
    <div className={`relative h-full min-h-0 flex flex-col ${theme === 'dark' ? 'text-[#E3E3E3]' : 'text-[#1F1F1F]'}`}>
        <ComposerAttachmentDropOverlay enabled={deviceFileUploadAvailable || (!isWeb && canInvoke('ingest_draft_file_chunk'))} onFiles={files => uploadDeviceFiles(files, attachmentKey)} dark={theme === 'dark'} variant={isWeb ? 'web' : 'desktop'} copy={t.uiAttachments} />
        {activeSession && (
        <header className="h-14 shrink-0 px-5 flex items-center gap-3 border-b border-black/[0.05] dark:border-white/[0.06]">
          <div className="w-8 h-8 rounded-xl bg-black/[0.04] dark:bg-white/[0.08] flex items-center justify-center"><AcpAgentLogo agentId={activeAgentId} className="h-5 w-5" title={activeAgentName} /></div>
          <div className="min-w-0 flex-1">
            <div className="text-[14px] font-semibold">{activeSession.title || 'Codex'}</div>
            <div className={`text-[10px] ${activeSession.workspace_kind === 'project' && activeSession.workspace_available !== false ? '' : 'truncate'} ${activeSession && !activeSession.workspace_available ? 'text-red-500' : 'text-gray-400'}`}
              title={activeSession && activeSession.workspace_path}>
              {activeAgentName + ' · '}
              {/* Keychain chip (§6): project sessions show the primary
                  directory + N and offer "align to project" (§9.7); temporary
                  sessions / unavailable directories keep the original text
                  line. No truncate on the chip branch: its overflow:hidden
                  would clip the chip's pop-up panel (review #484 M2). */}
              {activeSession.workspace_kind === 'project' && activeSession.workspace_available !== false ? (
                <WorkspaceKeychainChip
                  key={activeSession.id}
                  copy={t.uiKeychain}
                  // Round-26 MAJOR 3: this mount sits in the page header at
                  // the viewport top — the panel must open DOWN.
                  panelDirection="down"
                  primary={(activeKeychain && activeKeychain.primary) || activeSession.workspace_path}
                  additionalCount={activeKeychain && activeKeychain.primary
                    ? activeKeychain.additional
                    : 0}
                  roots={activeKeychain && activeKeychain.primary
                    ? activeKeychain.roots
                    : [activeSession.workspace_path]}
                  // Third-party ACP sessions sit behind the §6 stage-gate:
                  // additional roots are recorded, only the primary is
                  // delivered — the chip copy must not promise access.
                  deliveryLimited={!isNativeAgent}
                  // Consistency with the chat lane (review #484 round-10 m7):
                  // gate the align entry on the desktop capability, not the
                  // raw isWeb flag, so the two lanes cannot drift if the
                  // capability and the platform kind ever diverge.
                  canAlign={can('desktopChrome') && typeof alignAcpSession === 'function' && !!resolveSessionProjectId(
                    { id: activeId, workspaceKind: 'project', workspacePath: activeSession.workspace_path },
                    (bs && bs.projectsList && bs.projectsList.projects) || [],
                    (bs && bs.projectsList && bs.projectsList.assignments) || {},
                  )}
                  busy={busy}
                  onAlign={alignKeychainToProject}
                />
              ) : (
                activeSession.workspace_kind === 'project' ? activeSession.workspace_path : codexCopy.temporaryWorkspace
              )}
              {activeSession.workspace_available ? '' : ' · ' + codexCopy.projectMissing}
            </div>
          </div>
          {configApplying && <span className="text-[10px] text-blue-500 animate-pulse">{codexCopy.applyingConfig}</span>}
          {!isWeb && (
            <BranchSelector
              copy={codexCopy}
              branches={workspaceBranches}
              disabled={branchBusy || busy}
              busy={busy}
              menuOpen={branchMenuOpen}
              onToggle={toggleBranchMenu}
              onSelect={name => handleBranchSelect(name).catch(showError)}
              triggerRef={branchMenuTriggerRef}
              panelRef={branchMenuPanelRef}
            />
          )}
          {busy && <ConversationStatusBadge status="running" copy={t.uiConversation} />}
          {isNativeAgent && nativeMultiAgentAvailable && activeId && (
            <RunningAgentsOverlay
              sessionId={activeId}
              theme={theme}
              t={t}
              swarmOn={nativeMultiAgentEnabled}
            />
          )}
          {/* Aux chat answers on Pinvou's internal engine, so the entry is
              native-agent-only: on an external-ACP task the side chat would
              silently answer on the default model while the panel copy
              implies the task's own assistant (round-18 must-land; the quote
              popover and the panel mount suppress on external ACP for the
              same reason). */}
          {activeSession && isNativeAgent && bridge.available && bridge.auxChat && (
            <button
              type="button"
              data-testid="aux-chat-open"
              aria-label={t.uiAuxChat.openLabel}
              title={t.uiAuxChat.openLabel}
              onClick={openAuxChatPanel}
              className={`h-8 px-2.5 rounded-lg inline-flex items-center gap-1.5 text-[11px] transition-colors ${
                auxChatPanel && auxChatDockActive
                  ? 'bg-blue-500/10 text-blue-600 dark:text-blue-300'
                  : 'text-gray-500 dark:text-gray-400 hover:bg-black/[0.04] dark:hover:bg-white/[0.06]'
              }`}
            >
              <MessageSquare size={14} />
              <span>{t.uiAuxChat.openLabel}</span>
            </button>
          )}
          <WorkspacePanelToggle
            active={workspaceOpen && workspaceDockActive}
            changeCount={workspaceChangeCount}
            onToggle={toggleWorkspacePanel}
            copy={codexCopy}
          />
        </header>
        )}
        {!isWeb && !activeSession && draftWorkspacePath && (
        <header className="h-14 shrink-0 px-5 flex items-center justify-end gap-3 border-b border-black/[0.05] dark:border-white/[0.06]">
          <BranchSelector
            copy={codexCopy}
            branches={workspaceBranches}
            disabled={branchBusy}
            busy={false}
            menuOpen={branchMenuOpen}
            onToggle={toggleBranchMenu}
            onSelect={name => handleBranchSelect(name).catch(showError)}
            triggerRef={branchMenuTriggerRef}
            panelRef={branchMenuPanelRef}
          />
          <WorkspacePanelToggle
            testId="codex-workspace-toggle"
            active={workspaceOpen && workspaceDockActive}
            onToggle={toggleWorkspacePanel}
            copy={codexCopy}
          />
        </header>
        )}

        <div className="flex-1 min-h-0 flex">
        <div className="relative min-w-0 flex-1 min-h-0 flex flex-col">
        <div ref={scroller} className="flex-1 min-h-0 overflow-y-auto custom-scrollbar" style={{
          // Must match the timeline's own virtualization decision: anchoring off
          // only while absolute virtual rows own the positioning.
          overflowAnchor: shouldVirtualizeConversationTurns(visibleTurns.length, scroller) ? 'none' : undefined,
        }}>
          {/* relative: the AuxQuoteSelection chip is absolutely positioned inside this column, clamped to its rect. */}
          <div ref={conversationContentRef} className="relative w-full max-w-[920px] min-h-full mx-auto px-6 py-6 flex flex-col gap-7">
            {workspaceUnavailable ? (
              <div
                data-testid="codex-workspace-unavailable"
                className="rounded-xl bg-red-500/[0.08] px-3 py-2 text-[12px] text-red-700 dark:text-red-300"
              >
                {fixedSession ? codexCopy.projectMissing : (
                  <>
                    {codexCopy.recreatePrefix}
                    <button
                      type="button"
                      data-testid="codex-recreate-session"
                      onClick={recreateUnavailableWorkspaceSession}
                      className="font-medium underline underline-offset-2 hover:text-red-700 dark:hover:text-red-200"
                    >
                      {codexCopy.recreate}
                    </button>
                  </>
                )}
              </div>
            ) : isNativeAgent ? (
              // 原生（品悟）会话没有 ACP 登录/安装状态机；错误由 chat:done 事件内联展示。
              null
            ) : (
              <>
                <RuntimeNotice
                  status={activeStatus}
                  working={working || activeRuntimeBusy}
                  managementAvailable={runtimeManagementAvailable}
                  operation={activeRuntimeOperation}
                  error={activeRuntimeError || error}
                  onInstall={install}
                  onLogin={login}
                  onOpenLogin={openLogin}
                  onSubmitLoginCode={submitLoginCode}
                  onRefresh={() => refreshStatus(activeAgentId, true)}
                  resetKey={draftEpoch}
                  suppressAdvisoryUpgrade={Boolean(activeId)}
                  copy={codexCopy}
                />
                {activeStatus?.authenticated && (
                  <AgentServiceFailureNotice
                    failure={visibleServiceFailure}
                    agentName={activeAgentName}
                    working={working || activeRuntimeBusy}
                    managementAvailable={runtimeManagementAvailable}
                    onSwitchAccount={switchAccount}
                    onManageProviders={
                      providerManagementAvailable && onOpenSettingsSection
                        ? () => onOpenSettingsSection('providers')
                        : null
                    }
                    onDismiss={() => setDismissedFailureKey(serviceFailure?.key || '')}
                    copy={codexCopy}
                    providerCopy={t.uiAcpProviders}
                  />
                )}
                <AgentRuntimeNotice
                  notice={visibleRuntimeNotice}
                  agentName={activeAgentName}
                  onDismiss={() => setDismissedNoticeKey(runtimeNotice?.key || '')}
                  copy={codexCopy}
                />
              </>
            )}
            {!visibleTurns.length && (
              <div className="flex min-h-[320px] flex-1 flex-col items-center justify-center text-center">
                <div className="w-14 h-14 rounded-2xl bg-black/[0.04] dark:bg-white/[0.08] flex items-center justify-center shadow-lg"><AcpAgentLogo agentId={activeAgentId} className="h-8 w-8" title={activeAgentName} /></div>
                <div className="mt-5 text-[20px] font-semibold">
                  {codexCopy.welcomeTitle}
                </div>
                <div className="mt-2 max-w-md text-[13px] leading-6 text-gray-500 dark:text-gray-400">
                  {activeSession
                    ? (isNativeAgent ? codexCopy.nativeActiveHint : codexCopy.activeHint)
                    : isNativeAgent
                      ? codexCopy.nativeDraftHint
                      : codexCopy.draftHint}
                </div>
              </div>
            )}
            {visibleTurns.length > 0 && (
                  <ConversationTimeline
                    turns={visibleTurns}
                    sessionId={activeId}
                    scrollElementRef={scroller}
                    busy={busy}
                    turnGapPx={28}
                    followOutputRef={autoScrollRef}
                    renderBeforeTurn={turn => isNativeAgent && rewindEntries.has(turn.id) ? (
                      // 原生车道 turn 边界回退入口：turn N+1 前的 chip =「回退到第 N 轮」；
                      // 无快照的边界为「仅回退对话」变体（rewindEntriesByTurnId 判定）。
                      <RewindChip
                        entry={rewindEntries.get(turn.id)}
                        disabled={busy || rewinding || rewindUndoing}
                        copy={codexCopy}
                        onOpen={openRewindDialog}
                      />
                    ) : null}
                      copy={t.uiConversation}
                      pendingByTool={pendingByTool}
                      onRespond={respond}
                      responding={responding}
                      assistantAvatar={(
                        <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center text-[#1F1F1F] dark:text-[#E3E3E3]">
                          <AcpAgentLogo agentId={activeAgentId} className="h-5 w-5" title={activeAgentName} />
                        </div>
                      )}
                      renderItem={isNativeAgent
                        ? (item) => renderNativeItem(item)
                        : (item) => item.type === 'elicitation'
                          ? (
                              <ElicitationCard
                                elicitation={item.elicitation}
                                pending={pendingByElicitation[item.elicitation.elicitationId]}
                                onRespond={respondElicitation}
                                responding={responding}
                                copy={codexCopy}
                                conversationCopy={t.uiConversation}
                              />
                            )
                          : undefined}
                      renderToolItem={isNativeAgent
                        ? (item) => item.legacyItem
                          && !isSearchTool(item.tool)
                          && !isFetchTool(item.tool)
                          ? (
                              <ToolCard
                                item={{ ...item.legacyItem, sessionId: activeId }}
                                sessionId={activeId}
                                // The codex native host has no subagent list
                                // view: its `pinvou:open-subagent` handler only
                                // accepts a concrete agentId, so the null-
                                // agentId count-row click would be a no-op. The
                                // transcript entry point is the header-mounted
                                // RunningAgentsOverlay instead, whose entries
                                // carry a concrete agentId the handler accepts.
                                spawnRowInteractive={false}
                                theme={theme}
                                t={t}
                                variant="timeline"
                              />
                            )
                          : undefined
                        : undefined}
                      agentLabel={activeAgentName}
                      onOpenExternal={(url) => openAcpExternalUrl(url).catch(showError)}
                      onOpenResource={isWeb ? undefined : openWorkspaceResource}
                  />
                )}
            {isNativeAgent && rewindUndoAvailable(rewindUndoState) && (
              // 「撤销回退」入口：渲染在时间线末尾（回退成功的内联提示其后），
              // 与 RewindChip 同门控（仅原生代码车道）；undoState 为 null 即消失。
              <RewindUndoChip
                state={rewindUndoState}
                disabled={busy || rewinding || rewindUndoing}
                copy={codexCopy}
                onOpen={(state) => { setRewindUndoError(''); setRewindUndoEntry({ ...state, reloadFailed: false }); }}
              />
            )}
            {/* Selection quotes: select text in the code-lane conversation
                timeline → stage it as a quote of this session's aux chat and
                open the panel. Availability matches the header aux-chat
                entry: external ACP sessions get no quote popover (the aux
                chat answers on Pinvou's internal engine, see the entry
                comment; the round-18 boundary previously landed on the entry
                button only, and the quote selection and panel mount could
                bypass it). */}
            <AuxQuoteSelection
              containerRef={conversationContentRef}
              sessionId={activeSession && isNativeAgent && bridge.available && bridge.auxChat ? activeSession.id : null}
              copy={t.uiAuxChat}
              onQuote={openAuxChatPanel}
            />
          </div>
        </div>

        <div className={`relative shrink-0 px-6 pt-2 ${activeId ? 'pb-5' : 'pb-[60px]'}`}>
          {showScrollBottom && (
            <div className="pointer-events-none absolute inset-x-0 bottom-full z-20 flex justify-center pb-2">
              <button
                type="button"
                onClick={scrollConversationToBottom}
                aria-label={pending.length || pendingElicitations.length ? codexCopy.attentionLatest : codexCopy.latest}
                title={pending.length || pendingElicitations.length ? codexCopy.attentionLatest : codexCopy.latest}
                className={`pointer-events-auto w-9 h-9 rounded-full flex items-center justify-center shadow-lg backdrop-blur transition-all hover:-translate-y-0.5 active:translate-y-0 border ${
                  pending.length || pendingElicitations.length
                    ? 'bg-amber-500/95 text-white border-amber-400'
                    : 'bg-white/95 dark:bg-[#2B2C2F]/95 text-[#1F1F1F] dark:text-[#E3E3E3] border-black/10 dark:border-white/10'
                }`}
              >
                <ChevronDown size={15} />
              </button>
            </div>
          )}
          <div className={`w-full mx-auto ${activeId ? 'max-w-[920px]' : 'max-w-[800px]'}`}>
            {!activeId && (
              <HomeModeSwitcher
                mode="code"
                codeSupported
                codeAgent={activeAgentId}
                codeAgents={agents}
                codeAgentsLoading={agents === null}
                onCodeAgentChange={selectDraftAgent}
                onManageProviders={
                  providerManagementAvailable && onOpenSettingsSection
                    ? () => onOpenSettingsSection('providers')
                    : null
                }
                isDark={theme === 'dark'}
                onChange={onSwitchHomeMode}
                copy={t.uiHomeMode}
              />
            )}
            {sessionSyncing && !isNativeAgent && (
              <div data-testid="acp-session-loading" className="mb-2 flex items-center gap-2 px-3 text-[11px] text-blue-600 dark:text-blue-300">
                <span className="h-3 w-3 shrink-0 animate-spin rounded-full border-2 border-blue-500/20 border-t-blue-500" />
                <span>{codexCopy.sessionSyncing}</span>
              </div>
            )}
            {error && <div className="mb-2 px-3 text-[11px] text-red-500 break-words">{error}</div>}
            <VoiceComposerStatus
              voiceInput={nativeVoiceInput}
              voiceMode={nativeVoiceMode}
              copy={t}
              chatCopy={t.uiChat}
              dark={theme === 'dark'}
              voiceAsrReadyNotice={false}
              canInstallLocalAsr={nativeVoiceCanInstallAsr}
              onGotoSettings={onGotoSettings}
              onRetry={() => handleNativeVoiceTrigger(nativeVoiceMode, { source: 'button' })}
              onCancel={handleNativeVoiceCancel}
              onClose={handleNativeVoiceClose}
            />
            <div className="relative rounded-[24px] border border-black/[0.08] dark:border-white/10 bg-white/85 dark:bg-[#1B1C1E]/90 backdrop-blur-xl shadow-lg px-4 pt-3 pb-2.5 focus-within:border-blue-400/50">
              <VoiceComposerPillLayer
                voiceInput={nativeVoiceInput}
                voiceMode={nativeVoiceMode}
                copy={t}
                onCancel={handleNativeVoiceCancel}
                onConfirm={() => handleNativeVoiceTrigger(nativeVoiceMode)}
              />
              <VoiceEditPreview
                preview={nativeVoice.editPreview}
                copy={t}
                onApply={() => nativeVoice.applyVoiceEditPreview()}
                onApplyAndSend={() => nativeVoice.applyVoiceEditPreview({ send: true })}
                onCancel={nativeVoice.cancelVoiceEditPreview}
              />
              <LiveConversationActivityIndicator
                turn={activeConversationTurn}
                onRequestAttention={scrollConversationToBottom}
                className="mb-0.5"
                copy={t.uiConversation}
              />
              <AttachmentChips
                attachments={attachments}
                onRemove={removeAttachment}
                dark={theme === 'dark'}
                parsingLabel={t.uiAttachments.parsing}
                uploadingLabel={t.uiAttachments.uploading}
                failedLabel={t.uiAttachments.failed}
                removeLabel={t.uiAttachments.remove}
                className="mb-2"
                formatError={value => (
                  formatAttachmentLimitError(value, t.uiAttachments) || String(value || '')
                )}
              />
              {workspaceReferences.length > 0 && (
                <div className="mb-2 flex flex-wrap items-center gap-1.5">
                  {workspaceReferences.map(path => (
                    <span
                      key={path}
                      title={path}
                      className="max-w-[260px] h-7 pl-2.5 pr-1 rounded-lg inline-flex items-center gap-1.5 bg-blue-500/[0.08] text-blue-700 dark:text-blue-300 text-[10px]"
                    >
                      <FileText size={12} className="shrink-0" />
                      <span className="truncate">@{path}</span>
                      <button
                        type="button"
                        onClick={() => removeWorkspaceReference(path)}
                        className="w-5 h-5 rounded-md flex items-center justify-center hover:bg-blue-500/10"
                        aria-label={codexCopy.removeReference(path)}
                      >
                        ×
                      </button>
                    </span>
                  ))}
                </div>
              )}
              {commandOpen && availableCommands.length > 0 && (
                <div ref={commandMenuPanelRef} className="absolute z-40 left-0 right-0 bottom-full mb-2 max-h-72 overflow-y-auto rounded-2xl border border-black/[0.08] dark:border-white/10 bg-white/95 dark:bg-[#202124]/95 backdrop-blur-xl shadow-xl p-2">
                  <div className="px-2 py-1 text-[10px] uppercase tracking-wider text-gray-400">{codexCopy.agentCommands}</div>
                  {availableCommands.map(command => (
                    <button key={command.name} type="button"
                      onClick={() => { setDraft(`/${command.name}${command.input ? ' ' : ''}`); setCommandOpen(false); }}
                      className="w-full rounded-xl px-3 py-2 text-left hover:bg-black/[0.04] dark:hover:bg-white/[0.06]">
                      <span className="block text-[12px] font-semibold">/{command.name}</span>
                      <span className="block mt-0.5 text-[11px] text-gray-400">{command.description}</span>
                    </button>
                  ))}
                </div>
              )}
              <textarea ref={voiceComposerTextareaRef} value={draft} onChange={event => {
                const value = event.target.value;
                // Emptying the composer abandons this page's pending voice result —
                // in-flight through the bridge's live voice state, completed-but-
                // adoptable through the operation registry ('codex' owner, as booked
                // at start) — so the transcription can neither land in the cleared
                // draft (terminal operations skip the write-back) nor be adopted by
                // an unrelated later send.
                if (!value.trim() && bridge.voice && typeof bridge.voice.abandonVoiceResult === 'function') {
                  const pendingOperationId = (nativeVoiceActive && nativeVoiceInput.operationId)
                    || (typeof bridge.voice.getVoiceOperationId === 'function'
                      ? bridge.voice.getVoiceOperationId(activeId || null, 'codex')
                      : null);
                  if (pendingOperationId) bridge.voice.abandonVoiceResult(pendingOperationId);
                }
                setDraft(value);
              }}
                onPaste={handlePaste}
                onKeyDown={event => {
                  if (nativeVoice.editPreview) {
                    if (event.key === 'Escape') {
                      event.preventDefault();
                      nativeVoice.cancelVoiceEditPreview();
                      return;
                    }
                    if (event.key === 'Enter' && !event.shiftKey && !isImeComposing(event)) {
                      event.preventDefault();
                      nativeVoice.applyVoiceEditPreview({ send: event.ctrlKey || event.metaKey });
                      return;
                    }
                  }
                  // 输入法合成期间(例如中文输入法敲回车确认候选词)不要触发发送,
                  // 否则一次回车会既上屏又发送。与 ChatView / PetWindow 保持一致。
                  if (event.key === 'Enter' && !event.shiftKey && !isImeComposing(event)) {
                    event.preventDefault();
                    if (!sessionSyncing) send();
                  }
                }}
                placeholder={codexCopy.placeholder}
                rows={1} className="w-full min-h-[48px] max-h-48 overflow-y-auto resize-none bg-transparent outline-none text-[15px] leading-6 placeholder:text-gray-400" />
              {/* Work-mode parity (ChatView composer footer): the left controls
                  group carries flex-1 so it absorbs the free space and the
                  voice/send cluster packs against the right edge; without it
                  justify-between scatters the mic midway between the controls
                  and the send button. */}
              <div data-testid="codex-composer-footer" className="flex items-center justify-between gap-2 mt-1">
                <div className="flex min-w-0 flex-1 flex-wrap items-center gap-2 text-[10px] text-gray-400">
                  {!activeId && (
                    <div className="relative min-w-0">
                      <button
                        type="button"
                        ref={workspaceMenuTriggerRef}
                        data-testid="codex-workspace-selector"
                        onClick={() => setWorkspaceMenuOpen(value => !value)}
                        className="h-7 max-w-[180px] rounded-lg px-2 inline-flex items-center gap-1.5 text-[11px] text-gray-500 dark:text-gray-400 hover:bg-black/[0.05] dark:hover:bg-white/[0.07]"
                        title={draftWorkspacePath || codexCopy.temporarySession}
                      >
                        {draftWorkspacePath
                          ? <FolderOpen size={13} className="shrink-0" />
                          : <Sparkles size={13} className="shrink-0 text-emerald-500" />}
                        <span className="truncate">
                          {draftWorkspacePath ? workspaceName(draftWorkspacePath, codexCopy.unknownDirectory) : codexCopy.temporarySession}
                        </span>
                        <ChevronDown size={12} className="shrink-0" />
                      </button>
                      {workspaceMenuOpen && (
                        <div ref={workspaceMenuPanelRef} className="absolute z-40 bottom-9 left-0 w-[280px] max-w-[calc(100vw-32px)] rounded-2xl border border-black/[0.08] dark:border-white/10 bg-white/95 dark:bg-[#202124]/95 backdrop-blur-xl shadow-xl p-2">
                            <button type="button" onClick={() => (isWeb || !onOpenWorkspacePicker) ? chooseProjectDraft().catch(showError) : onOpenWorkspacePicker({ lane: 'codex', mode: laneNoticeMode, deliveryLimited: !isNativeAgent })}
                              className="w-full rounded-xl px-3 py-2.5 flex items-center gap-3 text-left hover:bg-black/[0.04] dark:hover:bg-white/[0.06]">
                              <FolderOpen size={16} className="text-blue-500 shrink-0" />
                              <span><span className="block text-[12px] font-semibold">{codexCopy.chooseProject}</span><span className="block text-[10px] text-gray-400 mt-0.5">{codexCopy.chooseProjectDesc}</span></span>
                            </button>
                            <button type="button" onClick={() => beginDraft(null)}
                              className="w-full rounded-xl px-3 py-2.5 flex items-center gap-3 text-left hover:bg-black/[0.04] dark:hover:bg-white/[0.06]">
                              <Sparkles size={16} className="text-emerald-500 shrink-0" />
                              <span><span className="block text-[12px] font-semibold">{codexCopy.temporarySession}</span><span className="block text-[10px] text-gray-400 mt-0.5">{codexCopy.temporarySessionDesc}</span></span>
                            </button>
                            {recentWorkspaces.length > 0 && (
                              <div className="mt-1 pt-2 border-t border-black/[0.05] dark:border-white/[0.06]">
                                <div className="px-3 pb-1 text-[10px] uppercase tracking-wider text-gray-400">{codexCopy.recentProjects}</div>
                                {/* Grant-notice parity (§9.4, the same shape as the chat lane's
    ComposerWorkspaceSelector): a recents pick grants the folder directly
    (single root), so the mode-aware notice sits on the recents section. The
    mode mirrors the picker entry above (native draft staging first, then the
    lane's reported effective mode). No recorded variant here: a single root
    is the cwd/primary and is delivered to a third-party ACP agent too, so
    "recorded only" would be false at n=1 (review #484 round-9 N3). */}
                                <div className="px-3 pb-1 text-[10px] text-gray-400">
                                  {workspaceNoticeTone(laneNoticeMode) === 'restricted'
                                    ? t.uiWorkspacePicker.noticeRestricted(1)
                                    : t.uiWorkspacePicker.noticeVisibility(1)}
                                </div>
                                {recentWorkspaces.map(path => (
                                  <button key={path} type="button" title={path}
                                    onClick={() => { chooseRecentDraft(path).catch(showError); }}
                                    className="w-full rounded-lg px-3 py-1.5 flex items-center gap-2 text-left hover:bg-black/[0.04] dark:hover:bg-white/[0.06]">
                                    <FolderOpen size={13} className="shrink-0 text-gray-400" />
                                    <span className="truncate text-[11px]">{workspaceName(path, codexCopy.unknownDirectory)}</span>
                                  </button>
                                ))}
                              </div>
                            )}
                        </div>
                      )}
                    </div>
                  )}
                  <div className="relative">
                    <button
                      ref={attachmentMenuTriggerRef}
                      type="button"
                      onClick={() => {
                        if (deviceFileUploadAvailable) setAttachmentMenuOpen(value => !value);
                        else pickAttachments().catch(showError);
                      }}
                      className={COMPOSER_ICON_BUTTON_CLASS}
                      title={codexCopy.addAttachment}
                      aria-label={codexCopy.addAttachment}
                    >
                      <Paperclip size={18} />
                    </button>
                    <input
                      ref={deviceFileInputRef}
                      type="file"
                      multiple
                      className="hidden"
                      data-testid="codex-device-file-input"
                      onChange={handleDeviceFilesChosen}
                    />
                    <ComposerPopover
                      open={deviceFileUploadAvailable && attachmentMenuOpen}
                      onClose={() => setAttachmentMenuOpen(false)}
                      triggerRef={attachmentMenuTriggerRef}
                      compact={false}
                      desktopClassName="absolute bottom-full left-0 mb-2 z-50 w-56 rounded-2xl border border-black/5 bg-white/95 p-1.5 shadow-xl backdrop-blur-xl dark:border-white/10 dark:bg-[#1E1E20]/95"
                    >
                      <button
                        type="button"
                        onClick={chooseDeviceAttachments}
                        className="group flex w-full items-center gap-2.5 rounded-xl px-3 py-2.5 text-[13px] text-gray-700 transition-colors hover:bg-[#007AFF] hover:text-white dark:text-gray-200"
                      >
                        <Upload size={15} className="shrink-0 text-gray-400 group-hover:text-white/90" />
                        {t.attachFromDevice}
                      </button>
                      <button
                        type="button"
                        onClick={() => pickAttachments().catch(showError)}
                        className="group flex w-full items-center gap-2.5 rounded-xl px-3 py-2.5 text-[13px] text-gray-700 transition-colors hover:bg-[#007AFF] hover:text-white dark:text-gray-200"
                      >
                        <Monitor size={15} className="shrink-0 text-gray-400 group-hover:text-white/90" />
                        {t.attachFromHost}
                      </button>
                    </ComposerPopover>
                  </div>
                                    {/* The slash-command menu depends on ACP's available_commands_update; the
                      native lane bypasses ACP so commands never arrive. Hide the button on the
                      native lane to avoid a control that is permanently disabled with a
                      misleading tooltip. */}
                  {!isNativeAgent && (
                    <button type="button" ref={commandMenuTriggerRef} onClick={() => setCommandOpen(value => !value)}
                      disabled={!availableCommands.length}
                      className={`h-7 px-2 rounded-lg text-[11px] font-mono hover:bg-black/[0.05] dark:hover:bg-white/[0.07] ${
                        // 父容器是 text-gray-400，可用态必须显式加深，否则与禁用态肉眼无差别。
                        availableCommands.length
                          ? 'font-semibold text-gray-900 dark:text-gray-100'
                          : 'opacity-40'
                      }`}
                      title={availableCommands.length ? codexCopy.commandsAvailable : codexCopy.commandsAfterSession}>/</button>
                  )}
                  {isNativeAgent && (
                    // Native (Pinvou) lane bottom-bar controls: share the
                    // same composer controls as the work page
                    // (ComposerModeChip / ComposerModelSelector /
                    // ComposerKbSelector, with explicit session-state-driven
                    // props bypassing the bridge chat-active binding);
                    // behavior unchanged (direct per-session commands, draft
                    // staging, busy disabling, ownership guard). Plan note:
                    // the native lane is wired to plan_snapshot/plan_ready,
                    // so after switching to Plan the proposal renders as an
                    // approval card.
                    <div data-testid="native-composer-controls" className="flex min-w-0 flex-wrap items-center gap-2">
                      <ComposerModeChip
                        t={t}
                        bs={bs}
                        mode={nativeModeValue}
                        busy={busy || working}
                        onSwitch={switchNativeMode}
                        askOnGuardrail={nativeAskOnGuardrail}
                        askToggleDisabled={!activeId}
                        onToggleAskOnGuardrail={toggleNativeAskOnGuardrail}
                        autoRowDisabled={!!isWeb}
                      />
                      {nativeModelChoices.length > 0 && (
                        <ComposerModelSelector
                          t={t}
                          bs={bs}
                          onGotoSettings={onGotoModelSettings}
                          sessionId={activeId}
                          sessionModelId={nativeSessionModelId}
                          busy={busy || working}
                          onSwitchModel={(sessionId, modelId) => switchNativeModel(sessionId, String(modelId))}
                          multiAgentEnabled={nativeMultiAgentEnabled}
                          multiAgentAvailable={nativeMultiAgentAvailable}
                          onToggleMultiAgent={switchNativeMultiAgent}
                        />
                      )}
                      <ComposerToolMenu
                        t={t}
                        onGotoTools={onGotoTools}
                        compact={false}
                        activeSkill={null}
                        triggerVariant="pill"
                        triggerTestId="native-tools"
                        scope="code"
                        activeSessionId={activeId}
                      />
                      <ComposerKbSelector
                        t={t}
                        bs={bs}
                        mountedId={nativeMountedId}
                        onMount={mountNativeKb}
                        onUnmount={unmountNativeKb}
                      />
                      {activeId && nativeTokensInput > 0 && (
                        // The usage chip is also the manual-compaction action. Its background
                        // shows the percentage while the tooltip carries the full description.
                        <button
                          type="button"
                          data-testid="native-usage-chip"
                          onClick={() => compactNativeSession().catch(showError)}
                          disabled={busy || working || nativeCompacting}
                          title={codexCopy.nativeUsageTitle(formatCompactCount(nativeTokensInput), nativeCtxPct)}
                          aria-label={codexCopy.nativeUsageTitle(formatCompactCount(nativeTokensInput), nativeCtxPct)}
                          className="relative inline-flex h-8 items-center gap-1.5 overflow-hidden rounded-xl border border-black/[0.07] bg-black/[0.025] px-2.5 text-[11px] font-semibold text-[#1F1F1F] transition-all hover:-translate-y-px hover:shadow-sm disabled:cursor-default disabled:opacity-50 dark:border-white/[0.09] dark:bg-white/[0.055] dark:text-[#E8EAED]"
                        >
                          {nativeCtxPct != null && (
                            <span
                              aria-hidden="true"
                              className="absolute inset-y-0 left-0 bg-blue-500/15 dark:bg-blue-400/20"
                              style={{ width: `${nativeCtxPct}%` }}
                            />
                          )}
                          <span className="relative">{nativeCompacting ? codexCopy.compactStart : formatCompactCount(nativeTokensInput)}</span>
                        </button>
                      )}
                      {nativeMemoryItems.length > 0 && (
                        // 记忆轻量展示：条数徽标 + 点击弹层列出本会话注入的记忆条目
                        // （不照搬 work 的完整记忆面板；无条目时不占位）。
                        <div className="relative min-w-0">
                          <button
                            type="button"
                            ref={memoryTriggerRef}
                            data-testid="native-memory-badge"
                            onClick={() => setMemoryOpen(value => !value)}
                            title={codexCopy.nativeMemoryTitle}
                            aria-label={codexCopy.nativeMemoryTitle}
                            aria-expanded={memoryOpen}
                            className="inline-flex h-8 items-center gap-1.5 rounded-xl border border-black/[0.07] bg-black/[0.025] px-2.5 text-[11px] font-semibold text-[#1F1F1F] transition-all hover:-translate-y-px hover:shadow-sm dark:border-white/[0.09] dark:bg-white/[0.055] dark:text-[#E8EAED]"
                          >
                            <Brain size={13} className="shrink-0 text-gray-400" />
                            {`${codexCopy.nativeMemory} ${nativeMemoryItems.length}`}
                          </button>
                          {memoryOpen && (
                            <div ref={memoryPanelRef} data-testid="native-memory-panel" className="absolute bottom-full left-0 z-40 mb-2 max-h-72 w-[320px] max-w-[calc(100vw-32px)] overflow-y-auto rounded-2xl border border-black/[0.08] bg-white/95 p-2 shadow-xl backdrop-blur-xl dark:border-white/10 dark:bg-[#202124]/95">
                              <div className="px-2 py-1 text-[10px] uppercase tracking-wider text-gray-400">{codexCopy.nativeMemoryTitle}</div>
                              {nativeMemoryItems.map((item, index) => (
                                <div key={item.id || `memory-${index}`} className="rounded-xl px-3 py-2">
                                  <span className="block text-[10px] font-medium text-gray-400">{nativeMemoryKindLabel(item.kind)}</span>
                                  <span className="mt-0.5 block text-[12px] text-gray-700 dark:text-gray-200">{item.text}</span>
                                </div>
                              ))}
                            </div>
                          )}
                        </div>
                      )}
                    </div>
                  )}
                  {!isNativeAgent && (
                  <div className="relative min-w-0">
                    <button
                      type="button"
                      ref={accountMenuTriggerRef}
                      data-testid="acp-account-menu-trigger"
                      onClick={() => setAccountMenuOpen(value => !value)}
                      className="inline-flex h-7 min-w-0 max-w-[260px] items-center gap-1.5 rounded-lg px-2 text-[10px] text-gray-400 hover:bg-black/[0.05] dark:hover:bg-white/[0.07]"
                      title={codexCopy.accountAndService}
                    >
                      <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                        visibleServiceFailure
                          ? 'bg-red-500'
                          : activeStatus?.installed && activeStatus?.authenticated
                            ? 'bg-emerald-500'
                            : 'bg-gray-400'
                      }`} />
                      <span className="hidden min-w-0 truncate sm:inline">
                        {activeStatus?.installed && activeStatus?.authenticated
                          ? `${activeAgentName} ${visibleServiceFailure ? codexCopy.serviceAbnormal : codexCopy.connectedSuffix}`
                          : `${activeAgentName} ${codexCopy.notReadySuffix}`}
                      </span>
                      <ChevronDown size={11} className="shrink-0" />
                    </button>
                    {accountMenuOpen && (
                      <div
                        ref={accountMenuPanelRef}
                        data-testid="acp-account-menu"
                        className="absolute bottom-9 left-0 z-40 w-[300px] max-w-[calc(100vw-32px)] rounded-2xl border border-black/[0.08] bg-white/95 p-2 shadow-xl backdrop-blur-xl dark:border-white/10 dark:bg-[#202124]/95"
                      >
                          <div className="flex items-center gap-3 px-3 py-2.5">
                            <div className="flex h-9 w-9 shrink-0 items-center justify-center rounded-xl bg-black/[0.04] dark:bg-white/[0.07]">
                              <AcpAgentLogo agentId={activeAgentId} className="h-5 w-5" title={activeAgentName} />
                            </div>
                            <div className="min-w-0 flex-1">
                              <div className="truncate text-[12px] font-semibold">{activeAgentName}</div>
                              <div className={`mt-0.5 text-[10px] ${visibleServiceFailure ? 'text-red-500' : 'text-gray-400'}`}>
                                {visibleServiceFailure
                                  ? codexCopy.serviceAbnormal
                                  : activeStatus?.authenticated
                                    ? codexCopy.accountAuthorized
                                    : codexCopy.accountNotAuthorized}
                                {activeRuntimeSourceLabel ? ` · ${activeRuntimeSourceLabel}` : ''}
                              </div>
                            </div>
                          </div>
                          <div className="mt-1 border-t border-black/[0.05] pt-1 dark:border-white/[0.06]">
                            {runtimeManagementAvailable ? (
                              <button
                                type="button"
                                onClick={switchAccount}
                                disabled={working || activeRuntimeBusy || activeStatus?.login_in_progress}
                                className="flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-left text-[12px] font-medium hover:bg-black/[0.04] disabled:opacity-40 dark:hover:bg-white/[0.06]"
                              >
                                <User size={15} className="text-blue-500" />
                                <span className="min-w-0">
                                  <span className="block">{codexCopy.switchAccount}</span>
                                  <span className="mt-0.5 block text-[10px] font-normal text-gray-400">{codexCopy.switchAccountAffectsSessions}</span>
                                </span>
                              </button>
                            ) : (
                              <div className="px-3 py-2 text-[10px] leading-4 text-gray-400">
                                {codexCopy.manageAgentOnDesktop(activeAgentName)}
                              </div>
                            )}
                            <button
                              type="button"
                              onClick={() => {
                                setAccountMenuOpen(false);
                                refreshStatus(activeAgentId, true).catch(showError);
                              }}
                              className="flex w-full items-center gap-2.5 rounded-xl px-3 py-2 text-left text-[12px] hover:bg-black/[0.04] dark:hover:bg-white/[0.06]"
                            >
                              <RefreshCw size={15} className="text-gray-400" />
                              {codexCopy.recheck}
                            </button>
                          </div>
                      </div>
                    )}
                  </div>
                  )}
                  {composerControlsVisible && !isNativeAgent && (
                    <div data-testid="codex-composer-configs" className="flex flex-wrap items-center gap-2">
                      {codexRelayNoModel && (
                        <span className="text-[11px] opacity-60">{codexCopy.relayNoModelHint}</span>
                      )}
                      {visibleFallbackModels.length > 0 && (
                        <CodexComposerConfigSelect
                          id="model"
                          label={codexCopy.model}
                          value={composerModelValue}
                          choices={visibleFallbackModels.map(model => ({
                            value: model.id,
                            name: model.name || model.id,
                            // 别名标签仅 Claude 需要（其五个选项显示名同为槽位映射值）；
                            // kimi/codex 的 id 与 name 语义不同，加标签反而是噪音
                            tag: activeAgentId === 'claude' ? model.id : undefined,
                          }))}
                          onChange={changeModel}
                          disabled={busy || working || activeRuntimeBusy || Boolean(configApplying)}
                          unsetLabel={codexCopy.notSet}
                        />
                      )}
                      {controls.fallbackModes && controls.fallbackModes.availableModes && (
                        <CodexComposerConfigSelect
                          id="mode"
                          label={codexCopy.permissionMode}
                          value={composerModeValue}
                          choices={controls.fallbackModes.availableModes.map(item => ({
                            value: item.id,
                            name: item.name || item.id,
                          }))}
                          onChange={changeMode}
                          disabled={busy || working || activeRuntimeBusy || Boolean(configApplying)}
                          title={codexCopy.sessionModeTitle}
                          unsetLabel={codexCopy.notSet}
                        />
                      )}
                      {controls.configOptions.map(option => (
                        <CodexComposerConfigSelect
                          key={option.id}
                          id={option.id}
                          label={configLabel(option, codexCopy)}
                          value={composerConfigOptionValue(option)}
                          choices={option.id === 'model'
                            // 模型走 config 通道时仅 Claude 用别名值作标签（其显示名可能全相同）；
                            // kimi 中转激活时经 modelConfigChoices 过滤掉官方模型
                            ? modelConfigChoices(option).map(choice => ({
                                ...choice,
                                tag: activeAgentId === 'claude' ? choice.value : undefined,
                              }))
                            : configChoices(option)}
                          onChange={value => changeConfig(option.id, value)}
                          disabled={busy || working || activeRuntimeBusy || Boolean(configApplying)}
                          title={option.description || option.name}
                          unsetLabel={codexCopy.notSet}
                        />
                      ))}
                      {/* 会话级 Provider 覆盖仅 Codex 生效（spawn 时按会话注入
                          OPENAI_API_KEY）；Claude/Kimi 的 CLI 配置是进程级的，
                          无法按会话隔离，不展示该选项避免误导。 */}
                      {providerManagementAvailable && activeAgentId === 'codex' && Boolean(activeId) && sessionProviderChoices.length > 1 && (
                        <CodexComposerConfigSelect
                          id="provider"
                          label={(t.uiAcpProviders || {}).sessionProvider || 'Provider'}
                          value={sessionProviderValue}
                          choices={sessionProviderChoices}
                          onChange={changeSessionProvider}
                          disabled={busy || working || activeRuntimeBusy || Boolean(configApplying)}
                          title={(t.uiAcpProviders || {}).sessionProviderDesc || ''}
                          unsetLabel={(t.uiAcpProviders || {}).sessionOfficial || 'Official'}
                        />
                      )}
                    </div>
                  )}
                </div>
                {busy ? (
                  <button type="button" onClick={cancel} aria-label={codexCopy.stop} title={codexCopy.stop} className="w-9 h-9 rounded-full flex items-center justify-center bg-red-500/10 text-red-500 hover:bg-red-500/15"><StopCircle size={18} /></button>
                ) : (
                  <div className="flex items-center gap-1">
                    <VoiceComposerButton
                      refProp={voiceAsrPopoverRef}
                      voiceInput={nativeVoiceInput}
                      voiceMode={nativeVoiceMode}
                      voiceAsrSetup={nativeVoiceAsrSetup}
                      voiceAsrPopoverOpen={voiceAsrPopoverOpen}
                      copy={t}
                      disabled={nativeVoiceDisabled}
                      testId="codex-voice-input"
                      onClick={() => handleNativeVoiceTrigger('dictation', { source: 'button' })}
                      onToggleAsrPopover={() => setVoiceAsrPopoverOpen(open => !open)}
                      onCloseAsrPopover={() => setVoiceAsrPopoverOpen(false)}
                      onCancelAsr={() => {
                        // Close the popover first to show a terminal state, then best-effort cancel
                        // the install; a failed cancel still leaves no unresponsive popover.
                        setVoiceAsrPopoverOpen(false);
                        if (bridge.available && bridge.voice.cancelVoiceAsrSetup) {
                          bridge.voice.cancelVoiceAsrSetup();
                        }
                      }}
                    />
                    {/* While a voice rewrite preview is open, disable the primary send: sending is
                        funneled into the preview card (apply and send), so buttons based on draft
                        cannot send the raw text or double-send during the preview. */}
                    <button type="button" onClick={() => send()} disabled={!!nativeVoice.editPreview || composerSendBlockers.sessionNotReady || (!draft.trim() && attachments.every(attachment => attachment.status !== 'ready') && !workspaceReferences.length) || composerSendBlockers.working || composerSendBlockers.configApplying || composerSendBlockers.setupMissing}
                      className="w-9 h-9 rounded-full flex items-center justify-center bg-[#007AFF] text-white shadow-sm hover:bg-[#006EE6] disabled:bg-black/[0.06] dark:disabled:bg-white/10 disabled:text-gray-400 disabled:shadow-none">
                      <Send size={16} />
                    </button>
                  </div>
                )}
              </div>
            </div>
          </div>
        </div>
        </div>
        {pendingYoloSwitch && (
          // 首次切 yolo 的一次性确认卡（全局记忆）；确认后继续切换，取消留在 Plan。
          // 必须挂在输入框容器外：该容器带 backdrop-blur-xl，会按 Filter Effects L2
          // 成为 fixed 后代的包含块，把全屏模态锁进输入框条内（fixed inset-0 相对它解析）。
          <YoloConfirmCard
            theme={theme}
            copy={{
              title: t.modeYoloConfirmTitle,
              body: t.modeYoloConfirmBody,
              hint: isWeb ? t.modeYoloConfirmHintWeb : t.modeYoloConfirmHint,
              ok: t.modeYoloConfirmOk,
              cancel: t.modeYoloConfirmCancel,
            }}
            busy={yoloConfirmBusy}
            onConfirm={confirmPendingYoloSwitch}
            onCancel={() => {
              // Symmetric with the chat lane's cancel invalidation: bump the
              // generation so a confirm already awaiting its save round-trip
              // is discarded instead of proceeding after the user cancelled
              // (sub-frame window between the busy commit and the disabled
              // re-render).
              pendingYoloDialogGenRef.current += 1;
              setPendingYoloSwitch(null);
            }}
          />
        )}
        {rewindTarget && (
          // 「回退到第 N 轮」确认弹窗：变更摘要（懒加载 diff）+ 对话截断位置 +
          // 错误如实上屏；确认后 confirmRewind 走 rewind_to_turn 编排。
          <RewindConfirmDialog
            entry={rewindTarget}
            previewState={rewindTarget.checkpoint
              ? rewindCheckpoints.previews[rewindTarget.checkpoint.id]
              : null}
            error={rewindError}
            busy={rewinding}
            theme={theme}
            copy={codexCopy}
            onCancel={() => { if (!rewinding) setRewindTarget(null); }}
            onConfirm={confirmRewind}
          />
        )}
        {rewindUndoEntry && (
          // 「撤销回退」轻量确认：说明将恢复代码（有绑定回滚点时）与被截掉的
          // N 轮对话；reloadFailed 时降级为「重试加载」语义。本地副本驱动，
          // 与 undoState 生命周期解耦（见状态声明处注释）。
          <RewindUndoConfirmDialog
            state={rewindUndoEntry}
            error={rewindUndoError}
            busy={rewindUndoing}
            theme={theme}
            copy={codexCopy}
            onCancel={() => { if (!rewindUndoing) setRewindUndoEntry(null); }}
            onConfirm={confirmRewindUndo}
          />
        )}
        {pendingBranchSwitch && (
          // 脏工作区分支切换：操作选项弹窗（自绘，Tauri WebView2 下 window.confirm 不弹）。
          <BranchDialogShell
            copy={codexCopy}
            busy={branchBusy}
            testid="codex-branch-switch-confirm"
            labelledBy="codex-branch-switch-confirm-title"
            onCancel={() => setPendingBranchSwitch(null)}
          >
            <p id="codex-branch-switch-confirm-title" className="text-[13px] leading-relaxed opacity-85">
              {codexCopy.branchSwitchDirtyConfirm(pendingBranchSwitch, branchSwitchDirtyCount)}
            </p>
            <div className="mt-4 flex flex-col gap-1.5">
              {[
                { testid: 'codex-branch-switch-carry', label: codexCopy.branchSwitchCarry, hint: codexCopy.branchSwitchCarryHint,
                  onClick: () => {
                    const branch = pendingBranchSwitch;
                    setPendingBranchSwitch(null);
                    checkoutWorkspaceBranch(branch, 'carry');
                  } },
                { testid: 'codex-branch-switch-stash', label: codexCopy.branchSwitchStash, hint: codexCopy.branchSwitchStashHint,
                  onClick: () => {
                    const branch = pendingBranchSwitch;
                    setPendingBranchSwitch(null);
                    checkoutWorkspaceBranch(branch, 'stash');
                  } },
                { testid: 'codex-branch-switch-commit', label: codexCopy.branchSwitchCommit, hint: codexCopy.branchSwitchCommitHint,
                  onClick: () => {
                    // 进入第二步：提交信息弹窗。
                    setCommitBranchSwitch(pendingBranchSwitch);
                    setPendingBranchSwitch(null);
                  } },
              ].map(option => (
                <button
                  key={option.testid}
                  type="button"
                  data-testid={option.testid}
                  onClick={option.onClick}
                  disabled={branchBusy}
                  className="w-full rounded-xl px-3 py-2.5 text-left hover:bg-black/[0.04] dark:hover:bg-white/[0.06] disabled:opacity-50"
                >
                  <span className="block text-[13px] font-semibold">{option.label}</span>
                  <span className="block text-[11px] text-gray-400 mt-0.5 leading-relaxed">{option.hint}</span>
                </button>
              ))}
            </div>
            <div className="mt-4 flex justify-end">
              <button
                type="button"
                onClick={() => setPendingBranchSwitch(null)}
                disabled={branchBusy}
                className="h-9 px-4 rounded-full text-[13px] font-semibold border border-black/[0.08] dark:border-white/[0.12] disabled:opacity-50"
              >
                {codexCopy.branchSwitchCancel}
              </button>
            </div>
          </BranchDialogShell>
        )}
        {commitBranchSwitch && (
          // 第二步：提交信息弹窗（「提交后切换」）。
          <BranchDialogShell
            copy={codexCopy}
            busy={branchBusy}
            testid="codex-branch-commit-dialog"
            labelledBy="codex-branch-commit-dialog-title"
            initialFocusRef={branchCommitInputRef}
            onCancel={() => setCommitBranchSwitch(null)}
          >
            <p id="codex-branch-commit-dialog-title" className="text-[13px] leading-relaxed opacity-85">
              {codexCopy.branchSwitchCommitPrompt(commitBranchSwitch)}
            </p>
            <textarea
              ref={branchCommitInputRef}
              data-testid="codex-branch-switch-commit-message"
              value={branchCommitMessage}
              onChange={event => setBranchCommitMessage(event.target.value)}
              onKeyDown={event => {
                // 多行输入：Enter 换行，Ctrl/Cmd+Enter 提交；输入法合成期间不触发。
                if (event.key === 'Enter' && (event.ctrlKey || event.metaKey)
                    && !isImeComposing(event) && branchCommitMessage.trim() && !branchBusy) {
                  const branch = commitBranchSwitch;
                  const message = branchCommitMessage.trim();
                  setCommitBranchSwitch(null);
                  checkoutWorkspaceBranch(branch, 'commit', message);
                }
              }}
              placeholder={codexCopy.branchSwitchCommitPlaceholder}
              rows={4}
              className="mt-4 w-full px-3 py-2 rounded-xl text-[13px] leading-relaxed resize-none bg-black/[0.04] dark:bg-white/[0.06] outline-none border border-transparent focus:border-[#007AFF]/60 placeholder:text-gray-400"
            />
            <div className="mt-5 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setCommitBranchSwitch(null)}
                disabled={branchBusy}
                className="h-9 px-4 rounded-full text-[13px] font-semibold border border-black/[0.08] dark:border-white/[0.12] disabled:opacity-50"
              >
                {codexCopy.branchSwitchCancel}
              </button>
              <button
                type="button"
                data-testid="codex-branch-switch-commit-ok"
                onClick={() => {
                  const branch = commitBranchSwitch;
                  const message = branchCommitMessage.trim();
                  setCommitBranchSwitch(null);
                  checkoutWorkspaceBranch(branch, 'commit', message);
                }}
                disabled={branchBusy || !branchCommitMessage.trim()}
                className="h-9 px-4 rounded-full text-white text-[13px] font-semibold bg-[#007AFF] disabled:opacity-50"
              >
                {codexCopy.branchSwitchCommit}
              </button>
            </div>
          </BranchDialogShell>
        )}
        {(activeSession || (!isWeb && draftWorkspacePath)) && (
          <CodexWorkspacePanel
            session={activeSession}
            workspacePath={activeSession ? '' : (draftWorkspacePath || '')}
            visible={workspaceOpen}
            activationKey={workspaceDockActivation}
            onActiveChange={setWorkspaceDockActive}
            onClose={closeWorkspacePanel}
            references={workspaceReferences}
            onAddReference={addWorkspaceReference}
            refreshToken={(isNativeAgent ? nativeLaneTick : events.length) + workspaceRefreshTick}
            onChangeCount={setWorkspaceChangeCount}
            copy={t.uiCodexWorkspace}
          />
        )}
        {subagentPanel && activeSession && isNativeAgent && (
          <SubagentTranscriptPanel
            sessionId={activeSession.id}
            initialAgentId={subagentPanel.agentId}
            selectionRequestId={subagentPanel.selectionRequestId}
            t={t}
            language={nativeModelServiceLanguage}
            modelServiceState={nativeModelServiceState}
            onClose={closeSubagentPanel}
          />
        )}
        {auxChatPanel && activeSession && isNativeAgent && bridge.available && bridge.auxChat && (
          <ViewErrorBoundary t={t} variant="panel">
            <AuxChatPanel
              sessionId={activeSession.id}
              activationKey={auxChatPanel.openTick}
              onActiveChange={setAuxChatDockActive}
              t={t}
              theme={theme}
              onClose={closeAuxChatPanel}
            />
          </ViewErrorBoundary>
        )}
        </div>
    </div>
  );
}
