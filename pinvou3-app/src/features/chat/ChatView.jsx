import React, { useCallback, useEffect, useLayoutEffect, lazy as mentionLazy, useMemo, useRef, useState, Suspense as MentionSuspense, useSyncExternalStore } from 'react';
import { createPortal } from 'react-dom';
import {
  invokeObservedPanelSelection,
  isSubagentPanelPublicationCurrent,
} from './subagent-panel-publication.mjs';
import { sceneStatusKey } from './scene_status_key.js';
import { AlertTriangle, ArrowLeft, BarChart2, Brain, Briefcase, Check, ChevronDown, ChevronRight, ClipboardList, Copy, Edit2, FileText, Globe, ImageIcon, MessageSquare, Monitor, Package, Paperclip, PinIcon, Presentation, Send, Sparkles, StopCircle, Terminal, Trash2, Upload, X, Zap } from '../../components/icons.jsx';
import { bridge } from '../../hooks/useBridge.js';
import { useCopyFlash } from '../../hooks/useCopyFlash.js';
import { boundDraftNoticeMode as boundDraftNoticeModeOf } from './bound-draft-mode.js';
import { useAutoResizeTextarea } from '../../hooks/useAutoResizeTextarea.js';
import { can, canInvoke, isWeb } from '../../shared/platform.js';
import { isImeComposing } from '../../shared/ime-guard.mjs';
import { formatCompactCount } from '../../shared/format-number.js';
import { getSyntaxHighlightVersion, subscribeSyntaxHighlight } from '../../shared/syntax-highlighter.js';
import { renderMarkdown } from '../../shared/markdown-renderer.js';
import { describeKeychain, workspaceNoticeTone } from '../projects/workspacePickerState.js';
import { interpretFolderEnsureOutcomes } from '../projects/folderEnsure.js';
import { createWeakCache } from '../../shared/weak-cache.js';
import { AppIcon, DEPT_ORDER, deptLabelFor, personaText } from '../personas/persona-shared.jsx';
// 底栏选择器懒加载（r11）：composer-shared 压缩后 ~21KB；React.lazy 在首次
// 渲染即拉取 chunk（非聚焦触发），Suspense fallback 用等宽 pill 占位
// （PanelSuspense 同款），外层 ViewErrorBoundary 容纳 chunk 加载失败。
const ComposerModelSelector = React.lazy(() => import('../settings/composer-shared.jsx')
  .then(m => ({ default: m.ComposerModelSelector })));
const ComposerToolMenu = React.lazy(() => import('../settings/composer-shared.jsx')
  .then(m => ({ default: m.ComposerToolMenu })));
import { ComposerPopover, POPOVER_SURFACE, useOutsidePointerClose } from '../../components/ComposerPopover.jsx';
import { PinvouLogo } from '../../components/PinvouLogo.jsx';
import { ViewErrorBoundary } from '../../shared/ViewErrorBoundary.jsx';
import { ArtifactCard, localizeTool, tsToolsData, tsToolWelcomeData } from '../tools/tool-common.jsx';
import { RightDockPanel, useRightDockOcclusion } from '../../components/layout/RightDock.jsx';
import { ApprovalCard, CarefulBlockedCard, PlanCard, PlanStuckCard, ToolCard, UserInputCard } from '../tools/tool-renderers.jsx';
import { cardBtnCls } from '../../shared/card-buttons.mjs';
import { annotateAgentSpawnGroups } from '../multiagent/spawn-aggregation.mjs';
import { RunningAgentsOverlay } from '../multiagent/RunningAgentsOverlay.jsx';
import { ComputerUseBanner, ComputerUseDialogs } from '../computer-use/ComputerUseConsent.jsx';
import {
  ConversationTimeline,
  LiveConversationActivityIndicator,
} from '../conversation/ConversationTimeline.jsx';
import { useConversationSecondClock } from '../../hooks/useConversationSecondClock.js';
import { AuxQuoteSelection } from '../aux-chat/AuxQuoteSelection.jsx';
import { shouldVirtualizeConversationTurns } from '../conversation/conversation-virtualization.js';
import {
  codeBlockCopyLabels,
  copyCodeBlockFromButton,
  findCodeCopyButton,
} from '../conversation/code-block-copy.js';
import { commitRichTextFrame } from '../conversation/rich-text-dom.js';
import { hasRichTextSelection } from '../conversation/rich-text-selection.js';
import { HomeModeSwitcher } from '../conversation/HomeModeSwitcher.jsx';
// 工作模式回退（影子 git 快照）：共享时间线层的入口组件与编排 hook（原生
// code 车道复用同一套，见 features/conversation）。
import { rewindUndoAvailable } from '../conversation/checkpoints.js';
import { useRewindController } from '../conversation/useRewindController.js';
import { RewindChip, RewindUndoChip } from '../conversation/RewindChip.jsx';
// 回退确认弹窗懒加载（r11）：弹窗只在用户点击入口后需要，~7KB 不占启动预算。
const RewindConfirmDialog = React.lazy(() => import('../conversation/RewindDialogs.jsx')
  .then(m => ({ default: m.RewindConfirmDialog })));
const RewindUndoConfirmDialog = React.lazy(() => import('../conversation/RewindDialogs.jsx')
  .then(m => ({ default: m.RewindUndoConfirmDialog })));
import {
  conversationItemsForMode,
  projectDeepSeekConversation,
} from '../conversation/deepseek-conversation.js';
import { forkEntriesByTurnId } from './forkTurnEntries.js';
import {
  shouldForceScrollFollow,
  transitionConversationScrollState,
  useConversationBottomFollower,
} from '../conversation/conversation-scroll.js';
import {
  captureConversationScrollPosition,
  isFetchTool,
  isSearchTool,
  restoreConversationScrollPosition,
} from '../conversation/conversation-model.js';
import { AttachmentChips } from '../attachments/AttachmentChips.jsx';
import {
  collectClipboardImages,
  pasteEventNeedsClipboardFallback,
  pasteImageClipboardFallbackAvailable,
  readPasteImageAsBytes,
} from '../attachments/paste-image.js';
import { formatAttachmentLimitError } from '../attachments/attachment-limit-errors.js';
import { ComposerAttachmentDropOverlay } from '../attachments/ComposerAttachmentDropOverlay.jsx';
// #627 session messaging: block split/join helpers (static — plain functions,
// no component payload; the message card itself stays lazy via CHAT_PANEL_LOADERS).
import { buildSessionMessageBlock, splitSessionMessageBlock } from './session-message-block.js';
// Startup-budget (round-41 merge with #586): the mention controls split
// into their own chunk — the feature is flag-gated and off by default.
const SessionMentionChips = mentionLazy(() =>
  import('./SessionMentionControls.jsx').then((m) => ({ default: m.SessionMentionChips })));
const SessionMentionMenu = mentionLazy(() =>
  import('./SessionMentionControls.jsx').then((m) => ({ default: m.SessionMentionMenu })));
const SessionMentionCards = mentionLazy(() =>
  import('./SessionMentionControls.jsx').then((m) => ({ default: m.SessionMentionCards })));
import { PROJECT_SESSION_DRAG_TYPE, resolveSessionProjectId } from '../projects/projectGrouping.js';
import { classifyRebindError } from '../projects/rebindErrors.js';
import {
  buildSessionMentionBlock,
  splitSessionMentionBlock,
  sessionMentionTriggerAt,
  filterSessionMentionCandidates,
  dedupeSessionRefs,
  isSessionMentionEnabled,
  stashSessionMentionDraft,
  restoreSessionMentionDraft,
  recordDraftMaterialization,
  resolveMaterializedDraftKey,
  materializationCarry,
  clearDraftMaterialization,
  MAX_SESSION_REFS,
} from './session-mention.js';
import { ConversationAttachmentBubble } from '../attachments/ConversationAttachmentBubble.jsx';
import { splitAttachmentLine } from '../attachments/attachment-message.js';
import { CHAT_INPUT_MAX_LENGTH, constrainChatInput } from '../../shared/chat-input-limit.js';
import { deriveRunningShellTasks, tailOutputLines } from './background-tasks.js';
import { formatElapsedMs } from '../../shared/format-utils.mjs';
import { useShellTaskCancel } from './shell-task-cancel.js';
import {
  VOICE_SHORTCUT_ENABLED_KEY,
  VOICE_SHORTCUT_SETTINGS_EVENT,
  setVoiceShortcutEnabled,
  setVoiceShortcutIntroSeen,
  voiceShortcutEnabled,
  voiceShortcutIntroSeen,
} from './voice-shortcut-settings.mjs';
import { AssistantMessageActions, AssistantMessageFooter } from '../conversation/AssistantMessageActions.jsx';
// Heavy-panel laziness: ArtifactsPanel (only appears for artifact preview /
// visual editing) and SubagentTranscriptPanel (only when an expert card is
// opened) each carry a chain of dedicated dependencies (design-runtime /
// EditableMarkdownPreview / subagent-conversation etc., ~130KB of source in
// total), so conditional rendering already exists. Prefetching fires on the
// same tick as the open action, and a first open can still suspend for a
// microtask-scale window — so every mount point must pair a local Suspense
// (panel-shaped fallback) with a local ErrorBoundary, keeping the
// suspension/failure contained to the panel slot instead of bubbling to the
// app-level boundary and flashing the whole view (same approach as
// LazyCodexAcpView/WebAccessModal). Dynamic imports are centralized in this
// table (same approach as VIEW_LOADERS in app/view-loaders.js).
const CHAT_PANEL_LOADERS = Object.freeze({
  artifacts: () => import('../artifacts/ArtifactsPanel.jsx'),
  subagent: () => import('../multiagent/SubagentTranscriptPanel.jsx'),
  auxChat: () => import('../aux-chat/AuxChatPanel.jsx'),
  // Round-18: the sender card is deferred out of the main entry — its static
  // copy pushed the web main entry past the then-500 kB budget, and the lazy
  // split keeps the startup entry lean.
  // Prefetched on mount below, so delivered messages render without a
  // visible delay.
  sessionMessageCard: () => import('./SessionMessageCard.jsx'),
});
const LazyArtifactsPanel = React.lazy(() => CHAT_PANEL_LOADERS.artifacts().then((m) => ({ default: m.ArtifactsPanel })));
const LazySubagentTranscriptPanel = React.lazy(() => CHAT_PANEL_LOADERS.subagent().then((m) => ({ default: m.SubagentTranscriptPanel })));
const LazyAuxChatPanel = React.lazy(() => CHAT_PANEL_LOADERS.auxChat().then((m) => ({ default: m.AuxChatPanel })));
const LazySessionMessageCard = React.lazy(() => CHAT_PANEL_LOADERS.sessionMessageCard().then((m) => ({ default: m.SessionMessageCard })));
const prefetchChatPanel = (key) => {
  const loader = CHAT_PANEL_LOADERS[key];
  if (loader) loader().catch(() => {});
};

const reportRightDockSelectionFailure = (error) => {
  console.error('[chat] Right Dock selection failed', error);
};
// Module-level mirror of the Design AI state bar: view switches unmount ChatView, and the mirror survives
// unmounts so re-entering artifact fullscreen can restore it. Read/written only by this module (the old
// window.__PINVOU_DESIGN_AI_STATE__ global had no readers outside the module, so it is folded into a module variable).
let designAiStateSnapshot = null;
// 面板槽位级挂起 fallback:与 LazyCodexAcpView 同款容器,懒 chunk 解析的
// 微任务窗口内占住面板位置,避免挂起冒泡到应用级边界把整视图闪断成 fallback。
function PanelSuspense({ children }) {
  return (
    <React.Suspense fallback={(
      <div className="flex-1 flex items-center justify-center min-h-0 text-sm text-gray-500 dark:text-gray-300">
        …
      </div>
    )}>
      {children}
    </React.Suspense>
  );
}

import { copyClipboardText } from '../../shared/clipboard.js';
import {
  assistantItemCopyText,
  readClipboardText,
} from '../conversation/message-clipboard.js';
import { parseLooseJson } from '../conversation/structured-assistant-content.js';
import {
  createPinvouModeScopeKey,
  loadPinvouModeState,
  reducePinvouModeState,
  savePinvouModeState,
} from './pinvou-mode-state.js';
import { SceneCardGrid, TemplateCardGrid } from './scene-cards.jsx';
import { createDesignChange, createDesignChangeScopeKey, reduceScopedDesignChanges, sameDesignChange, uniqueDesignChanges } from './design-changes.js';
import { createVisualPosterMessageMeta, shouldUseVisualPosterScene } from './visual-poster-scene.js';
import {
  createDataVisualizationMessageMeta,
  createDocumentWritingMessageMeta,
  createPptDesignMessageMeta,
  shouldUseDataVisualizationScene,
  shouldUseDocumentWritingScene,
  shouldUsePptDesignScene,
} from './work-scene-routes.js';
import {
  PERSONAL_WORKBENCH_TEMPLATES,
  createPersonalWorkbenchMessageMeta,
  findPersonalWorkbenchTemplateDraft,
  getPersonalWorkbenchTemplate,
  getPersonalWorkbenchTemplateById,
  isPersonalWorkbenchTemplateDraftForTemplate,
  shouldUsePersonalWorkbenchScene,
} from './personal-workbench-scene.js';
// Publishes the scene-payload inverse (window.__PINVOU_SCENE_PAYLOAD__) for the
// bridges' history replay and remote admissions. ChatView is the static entry
// of every window that replays a conversation, so loading it guarantees the
// publisher is up before the first session opens; the bridges read the global
// lazily.
import './scene-payload.js';
import {
  DATA_VISUALIZATION_SCENE_KEY,
  DOCUMENT_WRITING_SCENE_KEY,
  PERSONAL_WORKBENCH_SCENE_KEY,
  PINVOU_SCENE_KEYS,
  PPT_DESIGN_SCENE_KEY,
  POSTER_SCENE_KEY,
  pinvouSceneTag,
} from './scene-registry.js';
import { canPrepareSceneCapabilities, prepareSceneCapabilities, requiredCapabilitiesForMeta } from './scene-capabilities.js';
import { consumeWelcomeOptIn, resolveSendCapabilityStatus, runSharedWelcomeOptIn } from './welcome-optin.js';
import { invokeTauri } from '../../platform/tauri/client.js';
import {
  COMPOSER_ICON_BUTTON_CLASS,
  COMPOSER_MENU_ENTRY_CLASS,
  ComposerKbSelector,
  ComposerModeChip,
} from './composer-controls.jsx';
import { ComposerWorkspaceSelector } from './ComposerWorkspaceSelector.jsx';
import { YoloConfirmCard } from '../../shared/yolo-confirm-card.jsx';
import { needsYoloConfirmation } from '../codex/code-permission-state.js';
import { CHAT_YOLO_GATE_UNKNOWN_BINDING, shouldShowWorkspaceBindingChip } from './chat-workspace-binding.js';
import { WorkspaceKeychainChip } from '../projects/WorkspaceKeychainChip.jsx';
import {
  VoiceComposerButton,
  VoiceEditPreview,
  VoiceComposerPillLayer,
  VoiceComposerStatus,
} from '../voice-composer/VoiceComposerControls.jsx';
import { VoiceShortcutIntroModal } from '../voice-composer/VoiceShortcutIntroModal.jsx';
import {
  isVoiceActive,
  isVoiceBusy,
  normalizeVoiceMode,
  voiceAsrProgressPercent,
} from '../voice-composer/voice-ui-policy.mjs';
import { useComposerVoiceInput } from '../voice-composer/useComposerVoiceInput.js';

const MULTI_AGENT_ENABLED = can('multiAgent');

// Computer use (screenshot + keyboard/mouse control) is a desktop-only capability: on Web
// can() is always false, so the consent banner/dialogs render not at all and tool cards
// fall back to the default card.
const COMPUTER_USE_ENABLED = can('computerUse');

// The manual compact entry's in-flight fallback bound (15 minutes),
// mirroring Rust's MAX_COMPACTION_LATCH_AGE (engine_pool.rs). See the
// compact-entry comment block inside the ChatView component for the
// mechanism and the wall-clock tradeoff. Module scope: it is a
// render-invariant constant, and keeping it inside the component would
// trip react-hooks/exhaustive-deps (the heal effect reads it while its
// dependency array has no component-local values).
const COMPACTING_FLAG_MAX_AGE_MS = 15 * 60 * 1000;

// Pre-start manual-compaction admission markers, held OUTSIDE the component
// (zhuowp round-3 P2): main.jsx renders ChatView only for the chat view, so
// opening settings unmounts it — a useState map would discard the admission
// while its queued Web RPC lives on, and the remounted view would re-enable
// the button for a second, duplicate (billed, lossy) compaction. The module
// store survives remounts; the useState mirror inside ChatView only drives
// re-renders and re-seeds from the store at mount.
const manualCompactAdmissionStore = { map: {} };

// Enter-to-submit guard (shared by the main input, queued-message edit, and in-bubble edit):
// Shift+Enter still inserts a newline; Enter during IME composition confirms the candidate text
// and must not also trigger submit — otherwise one Enter both commits and sends. Matches PetWindow.
const isPlainEnter = (e) => e.key === 'Enter' && !e.shiftKey && !isImeComposing(e);

// Chips that survive a truly-accepted send: exactly the refs the send
// serialized are consumed; chips picked during the send await were never sent
// and stay armed (mirroring the failure path's merge). When the feature gate
// suppressed the block, stale pre-toggle chips are cleared instead — they can
// never ride a send while the feature is off (round-9: the previous
// setSessionRefs([]) wiped mid-await picks on every accepted send).
// Caret-anchored commit (round-23 asto minor 6): the mention trigger token
// is end-of-text anchored, so Enter/Tab may only commit a candidate while
// the caret sits inside that trailing token — with the caret moved elsewhere
// the panel is stale for the edit position and a commit would rewrite the
// tail. An unreadable caret (no element) keeps the legacy commit behavior.
const mentionCaretInTriggerToken = (composerRef, trigger) => {
  const el = composerRef.current;
  const caret = el && typeof el.selectionStart === 'number' ? el.selectionStart : null;
  return caret === null || caret >= trigger.start;
};
const refsSurvivingAcceptance = (refsAtSend, currentRefs, featureOn) => {
  if (!featureOn) return [];
  const sentIds = new Set(refsAtSend.map((ref) => ref && ref.sessionId));
  return currentRefs.filter((ref) => ref && !sentIds.has(ref.sessionId));
};

// Single-sourced verdict/ledger tail for every send lane (round-19 M3):
// rounds 12-18 fixed this logic four times in four copies — this factory is
// the one place the acceptance/failure semantics live now; the lanes keep
// only their own glue (text restore, voice ownership, in-flight draft-key
// registration). Module-scope so the behavioral tests execute the same
// code the component runs.
const makeSettleSessionRefSend = ({ mentionDraftKeyRef, sessionMentionEnabledRef, setSessionRefs }) =>
  (refsAtSend, draftKeyAtSend, verdict) => {
    // Round-28 asto MAJOR: an entry with no bridge report behind it is the
    // scope effect's plain-navigation misrecord (any in-flight send made a
    // draft:→session: transition look like its own materialization). A
    // failure/throw with no report means no materialization EVER happened —
    // the draft is still alive, so the 'restored' arm's protection applies:
    // consume the stale entry there instead of arming the chips live in the
    // navigated session. Sound because every committed materialization
    // reports before any later failure exit (chat.js: the write precedes the
    // false/throw paths), so "no report + failure" always implies stale
    // navigation.
    if (verdict !== true && materializationCarry(draftKeyAtSend)?.reported === false) {
      verdict = 'restored';
    }
    // Settle-time feature state (round-19 minor 2): the send closures
    // capture the dispatch-time render value, but a mid-await re-enable
    // plus a fresh pick must not be wiped by the stale OFF gate.
    const featureOn = sessionMentionEnabledRef.current;
    const carry = materializationCarry(draftKeyAtSend);
    if (verdict === true) {
      // Acceptance consumes exactly the serialized set; the carry (mid-await
      // picks that followed a REAL materialization into the ledger) was
      // never sent, so they survive acceptance — kept live in the
      // materialized scope AND in its stash (round-26 asto MAJOR 1: the live
      // setter alone no-ops while the view is unmounted, and the ledger
      // clear below would then destroy the carry — the stash write rescues
      // it; mounted, the next scope cleanup overwrites the stash with the
      // live snapshot, the established pattern). Cap priority: the surviving
      // computation consumes refsAtSend first, the carry rides after. The
      // carry is filtered by the serialized ids (round-26 asto m5): a
      // mid-await re-pick of an already-sent ref must not ride the carry
      // past acceptance — exactly the serialized set is consumed, per
      // refsSurvivingAcceptance's contract. (The former
      // `carry.target === resolveMaterializedDraftKey(draftKeyAtSend)`
      // compare was tautological — both sides read the same ledger entry.)
      const sentIds = new Set(refsAtSend.map((ref) => ref && ref.sessionId));
      const carriedKept = featureOn && carry
        ? carry.carriedRefs.filter((ref) => ref && !sentIds.has(ref.sessionId))
        : [];
      const acceptanceStashKey = resolveMaterializedDraftKey(draftKeyAtSend);
      // Round-27 asto m10: with the feature OFF the merged set is empty by
      // construction, and writing it would DELETE the resolved scope's whole
      // stash — mid-await picks and pre-existing chips of a scope the user
      // may not even be looking at. OFF is a toggle, not a delete: leave the
      // stash; the live clear (refsSurvivingAcceptance → []) already keeps
      // off-state chips unsendable, and re-enable restores them.
      if (featureOn) {
        stashSessionMentionDraft(acceptanceStashKey, dedupeSessionRefs([
          ...carriedKept,
          ...refsSurvivingAcceptance(refsAtSend, dedupeSessionRefs([...carriedKept, ...restoreSessionMentionDraft(acceptanceStashKey)]), featureOn),
        ]));
      } else if (carry) {
        // Round-28 asto should-fix 1: an OFF acceptance must not DESTROY the
        // carry either — carriedKept is force-empty under the gate and the
        // ledger clear below would delete the picks outright. Park the carry
        // in the resolved scope's stash: the toggle hides the chips, it does
        // not delete them (they return on re-enable, like the stash).
        stashSessionMentionDraft(acceptanceStashKey, dedupeSessionRefs([
          ...carry.carriedRefs,
          ...restoreSessionMentionDraft(acceptanceStashKey),
        ]));
      }
      const onDispatchScope = resolveMaterializedDraftKey(mentionDraftKeyRef.current)
        === acceptanceStashKey;
      if (onDispatchScope) {
        setSessionRefs(current => {
          // Round-27 asto m1: carry-first here too — the stash write below
          // and the failure tail are carry-first, and a >5 combined set kept
          // different refs alive vs stashed between the mounted and
          // unmounted outcomes.
          const next = dedupeSessionRefs([
            ...carriedKept,
            ...refsSurvivingAcceptance(refsAtSend, current, featureOn),
          ]);
          // Round-26 asto m7: a plain accepted send with nothing surviving
          // must not schedule an extra render — return the same reference
          // when the merged set is unchanged.
          const unchanged = next.length === current.length
            && next.every((ref, index) => ref.sessionId === current[index].sessionId);
          return unchanged ? current : next;
        });
      }
      if (carry) clearDraftMaterialization(draftKeyAtSend);
      return;
    }
    let stashKey;
    let carriedRefs = [];
    if (verdict === 'restored') {
      // Aborted materialization (round-16 MAJOR-2 + rounds 19/20/22): the
      // carry returns to the still-alive draft — the ledger holds it
      // ownership-separated, so the misread target was never touched.
      stashKey = draftKeyAtSend;
      carriedRefs = carry ? carry.carriedRefs : [];
      if (mentionDraftKeyRef.current === draftKeyAtSend) {
        // Still on the aborted scope (the ordinary "restored" shape, or the
        // user navigated back to the draft): restore the snapshot live,
        // carry first (round-20 asto MAJOR-1 — stash-only would be
        // overwritten by the next scope cleanup's live snapshot).
        setSessionRefs(current => dedupeSessionRefs([...carriedRefs, ...refsAtSend, ...current]));
      }
    } else {
      // Failure / non-dispatch after a REAL materialization — including the
      // round-25 asto MAJOR 3 shape: a textful abandonToOwnSession AFTER the
      // commit resolves "restored-materialized" (text already in the
      // materialized session's buffer, draft epoch dead), so its chips route
      // here too. The snapshot restores through the ledger-resolved session
      // key, the carry merges alongside it (cap priority: the carry first —
      // it has no other recovery path; refsAtSend ride with the restored
      // text).
      stashKey = resolveMaterializedDraftKey(draftKeyAtSend);
      // (round-26 asto m5: the former `carry.target === stashKey` compare was
      // tautological — both sides read the same ledger entry — a plain
      // existence check is the honest shape.)
      carriedRefs = carry ? carry.carriedRefs : [];
    }
    // Live restore when the current scope resolves to the same key —
    // including the user having navigated BACK to the draft while the
    // mapping was still recorded (round-19 M2's discriminating race; the
    // restored arm already live-merged above, and its re-scoped stashKey
    // cannot match the mapping-resolved current). The ledger entry stays
    // live until AFTER this guard and the stash write: clearing earlier
    // would unresolve the current scope mid-race.
    if (verdict !== 'restored' && resolveMaterializedDraftKey(mentionDraftKeyRef.current) === stashKey) {
      // Carry-first priority here too (round-23 zhuowp): refsAtSend-first in
      // the live merge dropped the carry at the cap, and the next scope
      // cleanup then overwrote the (correct, carry-first) stash with the
      // live snapshot — the carry vanished after navigation.
      setSessionRefs(current => dedupeSessionRefs([...carriedRefs, ...refsAtSend, ...current]));
    }
    stashSessionMentionDraft(stashKey, dedupeSessionRefs(
      [...carriedRefs, ...refsAtSend, ...restoreSessionMentionDraft(stashKey)]));
    if (carry) clearDraftMaterialization(draftKeyAtSend);
  };

// Round-24 MAJOR (both reviewers' independent probe): the scope effect is the
// ledger's only production writer, and it can only observe a materialization
// while ChatView is MOUNTED with the draft key in its ref (a fresh mount
// starts at null and with an empty component-local pending set). A send from
// draft:N whose materialization commits while the view is unmounted (Settings
// open, send promise still running) therefore resolves its failure snapshot
// through the DEAD draft key and the chips are orphaned. The bridge reports
// the committed materialization through the caller-owned meta object; this
// helper runs in the send closure (unmount-proof) right after the await, so
// the settle tail below resolves its stash key through the ledger either way.
// The mounted scope effect's own recording wins when it already happened (it
// carries the mid-await picks read at the transition): never clobber it.
const recordSendMaterialization = (draftKey, meta) => {
  const sessionId = meta && meta.materializedSessionId;
  if (!sessionId || !draftKey || !draftKey.startsWith('draft:')) return;
  const target = `session:${sessionId}`;
  const existing = materializationCarry(draftKey);
  if (existing) {
    // Round-27 asto MAJOR 1: the mounted scope effect may have recorded the
    // NAVIGATION target — the user clicked an existing session while this
    // send's own create was still in flight, and commit-then-navigate then
    // committed the created session anyway. An existence-only guard kept
    // that stale entry and the settle armed the chips LIVE in the unrelated
    // session. A wrong-target entry is stale: re-record with the
    // bridge-reported target while PRESERVING the carriedRefs (the effect
    // read them from the draft stash before draining it — the stash is empty
    // now, so a naive overwrite would drop the mid-await picks).
    if (existing.target === target) {
      // The effect happened to record the true target: the report confirms
      // the entry (the settle's stale-navigation discriminator keys on this).
      recordDraftMaterialization(draftKey, target, existing.carriedRefs, true);
      return;
    }
    recordDraftMaterialization(draftKey, target, existing.carriedRefs, true);
    return;
  }
  // Same carry semantics as the effect at the same logical moment: whatever
  // the draft scope's stash still holds (mid-await picks while the transition
  // render is pending; nothing once the cleanup ran — the unmounted shape).
  const carried = restoreSessionMentionDraft(draftKey);
  recordDraftMaterialization(draftKey, target, carried, true);
  // Mirror the effect's post-record clear (round-25 asto minor 11): the
  // carried chips live in the ledger entry now; drain the dead draft key's
  // stash entry so nothing double-holds them.
  if (carried.length) stashSessionMentionDraft(draftKey, []);
};

// Presentation for the canonical scene registry (scene-registry.js owns the
// key order and the lane tags); this table only adds the UI label key + icon.
const SCENE_TAB_PRESENTATION = {
  [PERSONAL_WORKBENCH_SCENE_KEY]: { labelKey: 'personalWorkbench', Icon: Briefcase },
  [DOCUMENT_WRITING_SCENE_KEY]: { labelKey: 'documentWriting', Icon: FileText },
  [POSTER_SCENE_KEY]: { labelKey: 'poster', Icon: ImageIcon },
  [DATA_VISUALIZATION_SCENE_KEY]: { labelKey: 'dataVisualization', Icon: BarChart2 },
  [PPT_DESIGN_SCENE_KEY]: { labelKey: 'pptDesign', Icon: Presentation },
};
const SCENE_TABS = PINVOU_SCENE_KEYS.map((key) => ({ key, ...SCENE_TAB_PRESENTATION[key] }));

// legacy assistant 气泡由 item.text 现算 markdown(懒语言注册后恢复高亮所必需),
// 但 ChatBubble 未 memo 化:输入框每个按键、流式每个 delta、秒级 tick 都会全量
// 重渲染,长会话下每次全量重跑 marked+DOMPurify。content-visibility(#275)只省
// 浏览器合成,不省 React 渲染。item 引用稳定(bridge 会话数据),按 item 键控、
// text+syntaxVersion 未变直接复用上次结果;版本号 bump(懒语言注册)自然失效重算。
const renderLegacyMarkdownCached = createWeakCache(
  // biome-ignore lint/correctness/noUnusedFunctionParameters: createWeakCache cache-key contract — parameters are positional, not all are read
  (item, text, syntaxVersion) => renderMarkdown(text), // eslint-disable-line no-unused-vars -- syntaxVersion only keys the cache (lazy language registration invalidation); renderMarkdown needs just the text
);

// Same idea as renderLegacyMarkdownCached: every composer keystroke, streaming
// delta, and clock tick re-renders the full view, and each render of an
// assistant bubble ran three rounds of pre/code regex parsing (persona
// draft, scheduled-task draft, card-question follow-up) plus the streaming
// fold. The whole chain is a pure function of
// (html, streaming, allowScheduledTaskDraft, streamingDraftLabel), cached
// per item and reused while the tuple is unchanged; while streaming, the
// item gets a new reference per delta so the cache invalidates naturally —
// behavior unchanged.
// biome-ignore lint/correctness/noUnusedFunctionParameters: item owns the weak cache entry
function parseAssistantBubbles(item, html, streaming, allowScheduledTaskDraft, streamingDraftLabel) {
  const pd = streaming ? { draft: null, html: hideStreamingDraft(html, streamingDraftLabel) } : parsePersonaDraft(html);
  const sd = (streaming || !allowScheduledTaskDraft) ? { draft: null, html: pd.html } : parseScheduledTaskDraft(pd.html);
  const cq = streaming ? { q: null, html: sd.html } : parseCardQuestion(sd.html);
  return { pd, sd, cq };
}

const parseAssistantBubblesCached = createWeakCache(parseAssistantBubbles);

// The memory status label map depends only on the current language
// dictionary t (a module singleton); caching per t avoids rebuilding the
// same map on every render of every bubble.
const getMemoryStatusLabels = createWeakCache((t) => {
  const chatCopy = t.uiChat;
  const chatViewCopy = t.uiChatView;
  return {
    '已忽略': chatCopy.ignoreOnce,
    '不再提示': chatCopy.neverAsk,
    '已记住': chatViewCopy.memStatusRemembered,
    '已归档': chatViewCopy.memStatusArchived,
    '已删除': chatViewCopy.memStatusDeleted,
    '记忆已更新': chatCopy.memoryUpdated,
    '记忆已归档': chatViewCopy.memStatusArchivedNotice,
    '记忆已删除': chatViewCopy.memStatusDeletedNotice,
  };
});

function localizeSceneTabs(items, copy) {
  return items.map(item => ({
    ...item,
    label: copy[item.labelKey],
  }));
}

// Derived from SCENE_TABS: a projected `lane:key` scene tag maps back to the
// same tab entry, so a scene tag and its scene card can never drift apart.
function pinvouSceneDisplay(scene, copy) {
  const tab = scene
    ? SCENE_TABS.find((item) => pinvouSceneTag(item.key) === scene)
    : null;
  return tab ? { label: copy[tab.labelKey], Icon: tab.Icon } : null;
}

const openChatExternalUrl = (url) => {
  if (isWeb) {
    const opened = window.open(url, '_blank', 'noopener,noreferrer');
    if (opened) opened.opener = null;
    return;
  }
  invokeTauri('open_user_external_url', { url }).catch(() => {});
};

const ToolWelcomeCard = ({ toolId, t, onSend }) => {
      const [hovered, setHovered] = useState(null);
      // 组合包化的本地能力(pptx)已无商店连接器卡,欢迎卡数据回退 tsToolWelcomeData
      const tool = localizeTool(tsToolsData.find(item => item.backendId === toolId) || tsToolWelcomeData.find(item => item.backendId === toolId), t);
      if (!tool || !tool.welcomeQueries) return null;
      const ToolIcon = tool.icon || Sparkles;
      return (
        <div className="flex justify-start">
          <div className={`max-w-[800px] w-full rounded-[2rem] overflow-hidden border transition-all ${
            'bg-white border-slate-100 shadow-lg shadow-slate-200/30 dark:bg-[#1E1F20] dark:border-[#3A3A3C]/60'
          }`}>
            <div className={`relative p-5 border-b flex items-center gap-3.5 ${
              'bg-gradient-to-b from-blue-50/80 to-white border-slate-100 dark:bg-[#1E1F20] dark:border-[#3A3A3C]/60'
            }`}>
              <div className="bg-gradient-to-tr from-blue-600 to-indigo-500 p-2.5 rounded-xl shadow-lg shadow-blue-500/30">
                <ToolIcon size={22} className="text-white" />
              </div>
              <div>
                <div className={`text-[1.05rem] font-bold tracking-tight ${'text-slate-800 dark:text-slate-100'}`}>{tool.title}</div>
                <div className={`flex items-center text-xs mt-0.5 ${'text-slate-500 dark:text-slate-400'}`}>
                  <span className="relative flex h-2 w-2 mr-2">
                    <span className="animate-ping absolute inline-flex h-full w-full rounded-full bg-emerald-400 opacity-75"></span>
                    <span className="relative inline-flex rounded-full h-2 w-2 bg-emerald-500"></span>
                  </span>
                  {/* The install path deliberately keeps the switch off (DenyAll
                      convergence), so "Ready" would be a lie; describe it truthfully
                      and complete the opt-in on the first question (review #455 R7-M4). */}
                  {t.uiChat.installedReady}
                </div>
              </div>
            </div>
            <div className="p-5">
              <p className={`leading-relaxed text-[15px] ${'text-slate-600 dark:text-slate-300'}`}>
                {tool.desc.split('。')[0]}。{t.uiChat.naturalQuestion}
              </p>
              <div className="flex items-center my-5">
                <div className={`flex-grow h-px ${'bg-gradient-to-r from-transparent via-slate-200 to-transparent dark:bg-gradient-to-r dark:from-transparent dark:via-[#3A3A3C] dark:to-transparent'}`}></div>
                <span className={`px-4 text-[11px] uppercase tracking-wider font-semibold flex items-center gap-1.5 ${'text-slate-400 dark:text-slate-500'}`}>
                  <Sparkles size={13} />
                  <span>{t.uiChat.askMe}</span>
                </span>
                <div className={`flex-grow h-px ${'bg-gradient-to-r from-transparent via-slate-200 to-transparent dark:bg-gradient-to-r dark:from-transparent dark:via-[#3A3A3C] dark:to-transparent'}`}></div>
              </div>
              <div className="grid grid-cols-1 sm:grid-cols-2 gap-2.5">
                {tool.welcomeQueries.map((q, i) => (
                  <button type="button"
                    key={i}
                    onMouseEnter={() => setHovered(i)}
                    onMouseLeave={() => setHovered(null)}
                    onClick={() => onSend && onSend(q)}
                    className={`group relative flex items-center justify-between p-3 rounded-2xl border text-left transition-all duration-200 ${
                      hovered === i
                        ? 'border-blue-200/80 bg-blue-50/50 shadow-sm dark:border-blue-500/30 dark:bg-blue-500/10'
                        : 'border-slate-200/60 bg-slate-50/30 hover:border-blue-200 dark:border-[#3A3A3C]/50 dark:bg-[#2A2B2D]/30 dark:hover:border-[#555]'
                    }`}
                  >
                    <span className={`text-sm font-medium transition-colors ${
                      hovered === i ? 'text-blue-700 dark:text-blue-300' : 'text-slate-700 dark:text-slate-300'
                    }`}>{q}</span>
                    <ChevronRight size={15} className={`transition-all duration-200 ${
                      hovered === i ? 'text-blue-500 opacity-100 dark:text-blue-400' : 'opacity-0 -translate-x-2'
                    }`} />
                  </button>
                ))}
              </div>
            </div>
          </div>
        </div>
      );
    };

    // 输入框底栏:知识库挂载选择器(与 ComposerModelSelector/ComposerToolMenu 同款 pill,
    // class 暗色策略)。给当前对话挂一个知识集(会话级粘连),挂上后每条消息发送前后端自动
    // 检索注入相关片段(commands::chat)。草稿态选集会经 bridge.knowledge.mountCollection 先物化 session。
    // 附件入口。桌面端与旧桌面实例保持原有单入口(直开各自的文件选择器);
    // 仅当桌面实例通过能力协商声明支持浏览器上传(deviceFileUpload)时,才展开
    // "从此设备上传 / 从桌面实例选择"双入口菜单。能力在点击时评估,不依赖
    // 能力快照到达时机的渲染竞态。
    const ComposerAttachButton = ({ t, compact }) => {
      const [open, setOpen] = useState(false);
      const triggerRef = useRef(null);
      const fileInputRef = useRef(null);
      function onTriggerClick() {
        if (!bridge.available) return;
        if (can('deviceFileUpload')) setOpen(v => !v);
        else bridge.attachments.pickAndAttach();
      }
      function pickFromDevice() {
        setOpen(false);
        if (fileInputRef.current) fileInputRef.current.click();
      }
      function pickFromHost() {
        setOpen(false);
        bridge.attachments.pickAndAttach();
      }
      function onFilesChosen(event) {
        const files = event.target.files;
        if (files && files.length && bridge.available) bridge.attachments.uploadDeviceFiles(files);
        event.target.value = '';
      }
      return (
        <div className="relative">
          <button type="button" ref={triggerRef} onClick={onTriggerClick} title={t.attachAdd} className={COMPOSER_ICON_BUTTON_CLASS}>
            <Paperclip size={18} />
          </button>
          <input ref={fileInputRef} type="file" multiple className="hidden" data-testid="device-file-input" onChange={onFilesChosen} />
          <ComposerPopover open={open} onClose={() => setOpen(false)} triggerRef={triggerRef} compact={compact}
            desktopClassName={`absolute bottom-full left-0 mb-2 z-50 w-56 ${POPOVER_SURFACE}`}>
            <button type="button" onClick={pickFromDevice} className={COMPOSER_MENU_ENTRY_CLASS}>
              <Upload size={15} className="shrink-0 text-gray-400 group-hover:text-white/90" />
              {t.attachFromDevice}
            </button>
            <button type="button" onClick={pickFromHost} className={COMPOSER_MENU_ENTRY_CLASS}>
              <Monitor size={15} className="shrink-0 text-gray-400 group-hover:text-white/90" />
              {t.attachFromHost}
            </button>
          </ComposerPopover>
        </div>
      );
    };

    const SceneModeTag = ({ scene, onClear, clearLabel }) => {
      if (!scene) return null;
      const SceneIcon = scene.Icon || Sparkles;
      return (
        <div className="mb-2 flex flex-wrap justify-start gap-2 px-1" data-testid="pinvou-scene-tag">
          <div className={`inline-flex h-8 items-center gap-2 rounded-[14px] px-3 text-[13px] font-semibold shadow-sm ${
            'bg-[#F5F5F7] text-[#1D1D1F] ring-1 ring-black/[0.06] dark:bg-[#2A2B2D] dark:text-[#F5F5F7] dark:ring-white/10'
          }`}>
            <SceneIcon size={15} className="shrink-0" />
            <span>{scene.label}</span>
            {onClear && (
              <button
                type="button"
                data-testid="pinvou-scene-tag-clear"
                aria-label={clearLabel}
                title={clearLabel}
                onClick={(event) => {
                  event.preventDefault();
                  event.stopPropagation();
                  onClear();
                }}
                className={`-mr-1 flex h-5 w-5 items-center justify-center rounded-full transition-colors ${
                  'text-[#5F6368] hover:bg-black/10 hover:text-[#1D1D1F] dark:text-[#C7C7CC] dark:hover:bg-white/10 dark:hover:text-white'
                }`}
              >
                <X size={13} />
              </button>
            )}
          </div>
        </div>
      );
    };

    const ChatRightDockSwitcher = ({
      theme,
      artifactsLabel,
      browserLabel,
      artifactCount,
      browserAvailable,
      browserOpen,
      activePanelId,
      onOpenArtifacts,
      onOpenBrowser,
    }) => {
      const [menuOpen, setMenuOpen] = useState(false);
      const rootRef = useRef(null);
      // Outside-pointer close (contains guard on a document-captured pointerdown) plus Escape
      // close, via ComposerPopover's shared listener group; rootRef covers trigger button and panel.
      useOutsidePointerClose(menuOpen, () => setMenuOpen(false), [rootRef], { escape: true });
      const browserSelected = browserAvailable && (
        activePanelId === 'browser'
        || (activePanelId !== 'artifact-preview' && browserOpen)
      );
      const selectedId = browserSelected ? 'browser' : 'artifact-preview';
      const selectedLabel = browserSelected ? browserLabel : artifactsLabel;
      const SelectedIcon = browserSelected ? Globe : Package;

      const openPanel = (panelId) => {
        setMenuOpen(false);
        const select = panelId === 'browser' ? onOpenBrowser : onOpenArtifacts;
        void invokeObservedPanelSelection(select, [], reportRightDockSelectionFailure);
      };
      const triggerClass = `pointer-events-auto flex h-10 shrink-0 items-center gap-2 rounded-full border px-3 text-[14px] font-medium shadow-sm transition-colors ${
        theme === 'dark'
          ? 'border-white/10 bg-[#1E1F20] text-[#E3E3E3] hover:bg-[#333537]'
          : 'border-black/10 bg-white text-[#1F1F1F] hover:bg-[#F0F4F9]'
      }`;

      if (!browserAvailable) {
        return (
          <button
            type="button"
            data-testid="chat-artifacts-entry"
            onMouseEnter={() => prefetchChatPanel('artifacts')}
            onFocus={() => prefetchChatPanel('artifacts')}
            onClick={onOpenArtifacts}
            className={triggerClass}
          >
            <Package size={16} />
            <span className="max-sm:hidden">{artifactsLabel}</span>
            {artifactCount > 0 && (
              <span className="rounded-full bg-[#0B57D0] px-1.5 text-[11px] text-white dark:bg-[#A8C7FA] dark:text-[#062E6F]">
                {artifactCount}
              </span>
            )}
          </button>
        );
      }

      return (
        <div ref={rootRef} className="pointer-events-auto relative" data-testid="chat-right-dock-switcher">
          <button
            type="button"
            data-testid="chat-right-dock-switcher-trigger"
            aria-haspopup="menu"
            aria-expanded={menuOpen}
            title={`${artifactsLabel} / ${browserLabel}`}
            onMouseEnter={() => prefetchChatPanel('artifacts')}
            onFocus={() => prefetchChatPanel('artifacts')}
            onClick={() => setMenuOpen((open) => !open)}
            className={triggerClass}
          >
            <SelectedIcon size={16} />
            <span className="max-sm:hidden">{selectedLabel}</span>
            {!browserSelected && artifactCount > 0 && (
              <span className="rounded-full bg-[#0B57D0] px-1.5 text-[11px] text-white dark:bg-[#A8C7FA] dark:text-[#062E6F]">
                {artifactCount}
              </span>
            )}
            <ChevronDown
              size={14}
              className={`transition-transform ${menuOpen ? 'rotate-180' : ''}`}
            />
          </button>
          {menuOpen && (
            <div
              role="menu"
              className={`absolute right-0 top-full mt-2 w-44 overflow-hidden rounded-xl border p-1 shadow-xl ${
                theme === 'dark'
                  ? 'border-white/10 bg-[#252628] text-[#E8EAED]'
                  : 'border-black/10 bg-white text-[#202124]'
              }`}
            >
              {[
                { id: 'artifact-preview', label: artifactsLabel, Icon: Package, count: artifactCount },
                { id: 'browser', label: browserLabel, Icon: Globe, count: 0 },
              ].map(({ id, label, Icon, count }) => (
                <button
                  key={id}
                  type="button"
                  role="menuitemradio"
                  aria-checked={selectedId === id}
                  data-testid={`chat-right-dock-option-${id}`}
                  onClick={() => openPanel(id)}
                  className={`flex w-full items-center gap-2 rounded-lg px-3 py-2 text-left text-[13px] transition-colors ${
                    theme === 'dark' ? 'hover:bg-white/10' : 'hover:bg-black/5'
                  }`}
                >
                  <Icon size={16} className="shrink-0" />
                  <span className="min-w-0 flex-1 truncate">{label}</span>
                  {count > 0 && (
                    <span className="rounded-full bg-[#0B57D0] px-1.5 text-[10px] text-white dark:bg-[#A8C7FA] dark:text-[#062E6F]">
                      {count}
                    </span>
                  )}
                  {selectedId === id && <Check size={14} className="shrink-0" />}
                </button>
              ))}
            </div>
          )}
        </div>
      );
    };

    // 后台任务指示器（输入框上方"处理中"提示行右侧的蓝色胶囊）：仅当前会话有运行中后台 shell 任务时渲染。
    // 数据来自 bridge 轮询 reconcile 进 chatItems 的快照（terminal.js
    // applyShellSnapshots / markBackgroundToolItem），点击弹出列表可查看输出、取消任务。
    const BackgroundTaskRow = ({ task, t, chatCopy }) => {
      const { cancelling, cancelError, cancel } = useShellTaskCancel(t);
      // Timing baseline: the polling reconcile only touches the card when new output arrives, so
      // a quiet task's elapsedMs never changes; per-second movement is derived by the indicator
      // from "baseline + locally elapsed time" (one 1s clock per row, mounted only while the
      // popover is expanded). The second tick reuses ConversationTimeline's second clock (timer
      // created only while active, cleaned up on unmount). Do not fold the second tick into the
      // global chatItems reconcile — that would re-render all of ChatView every second while a
      // background task lives (why the second clock left ChatView top level; see the
      // LiveConversationActivityIndicator comment in ConversationTimeline).
      const now = useConversationSecondClock(true);
      // 服务端 elapsedMs 变化（新输出触发 reconcile）时，渲染期同步换基线
      // （React "adjust state when a prop changes" 模式）；基线时间戳直接用
      // now 状态，保证渲染纯度。
      const [elapsedBaseline, setElapsedBaseline] = useState(() => ({ elapsedMs: task.elapsedMs, at: now }));
      if (elapsedBaseline.elapsedMs !== task.elapsedMs) {
        setElapsedBaseline({ elapsedMs: task.elapsedMs, at: now });
      }
      const elapsedMs = elapsedBaseline.elapsedMs + Math.max(0, now - elapsedBaseline.at);
      const tail = tailOutputLines(task.output, 3);
      const lastLine = tailOutputLines(task.output, 1);
      return (
        <div className="px-3 py-2 hover:bg-black/[0.03] dark:hover:bg-white/[0.04]"
          data-testid="bg-task-row" data-bg-shell-task-id={task.taskId}>
          <div className="flex items-center gap-2 min-w-0">
            <span className="w-1.5 h-1.5 rounded-full bg-emerald-500 animate-pulse shrink-0" />
            <span className={`flex-1 min-w-0 truncate font-mono text-[12px] ${'text-[#1F1F1F] dark:text-[#E3E3E3]'}`} title={task.command}>{task.command}</span>
            <span className={`shrink-0 text-[11px] tabular-nums ${'text-[#85888D] dark:text-[#9AA0A6]'}`}>{formatElapsedMs(elapsedMs)}</span>
            <button type="button" data-testid="bg-cancel-shell-task" disabled={cancelling} onClick={() => cancel(task.sessionId, task.taskId)}
              aria-label={chatCopy.cancel} title={cancelling ? chatCopy.cancelling : chatCopy.cancel}
              className={`shrink-0 p-1 rounded-full disabled:opacity-50 transition-colors ${'text-[#85888D] hover:text-[#C5221F] hover:bg-black/5 dark:text-[#9AA0A6] dark:hover:text-[#F28B82] dark:hover:bg-white/10'}`}>
              <StopCircle size={14} />
            </button>
          </div>
          {lastLine && (
            <div className={`mt-0.5 pl-3.5 truncate font-mono text-[11px] ${'text-[#9AA0A6] dark:text-[#6E7276]'}`} title={tail}>{lastLine}</div>
          )}
          {cancelError && (
            <div className={`mt-1 ml-3.5 px-2 py-1 rounded-lg text-[11px] truncate ${'bg-red-50 text-[#C5221F] dark:bg-red-500/10 dark:text-[#F28B82]'}`} title={cancelError}>{cancelError}</div>
          )}
        </div>
      );
    };

    const BackgroundTasksIndicator = ({ tasks, t, chatCopy, compact }) => {
      const [open, setOpen] = useState(false);
      const [prevTaskCount, setPrevTaskCount] = useState(tasks.length);
      const triggerRef = useRef(null);
      // 任务全部结束时自动收起，避免浮层停留在空列表（渲染期间同步调整 state）。
      if (prevTaskCount !== tasks.length) {
        setPrevTaskCount(tasks.length);
        if (tasks.length === 0) setOpen(false);
      }
      if (tasks.length === 0) return null;
      return (
        <div className="relative pointer-events-auto">
          <button type="button" ref={triggerRef} data-testid="chat-bg-tasks-entry"
            onClick={() => setOpen(value => !value)}
            aria-label={chatCopy.bgTasks} title={chatCopy.bgTasks}
            className={`h-6 px-2.5 rounded-full text-[11px] font-medium flex items-center gap-1.5 whitespace-nowrap shrink-0 ${'bg-[#E8F0FE] text-[#1967D2] hover:bg-[#D2E3FC] dark:bg-[#A8C7FA] dark:text-[#062E6F] dark:hover:bg-[#8FB8F8]'}`}>
            <Terminal size={12} /> <span>{chatCopy.bgTasks}</span>
            <span className={`px-1 rounded-full text-[10px] ${'bg-white/70 dark:bg-black/15'}`}>{tasks.length}</span>
          </button>
          {/* compact 跟随其他输入框弹层的视口契约：窄屏/移动 WebUI 走 portal 锚定路径 */}
          <ComposerPopover open={open} onClose={() => setOpen(false)} triggerRef={triggerRef} compact={compact}
            desktopClassName={`absolute bottom-full left-0 mb-2 z-50 w-[360px] max-w-[calc(100vw-24px)] max-h-[420px] overflow-y-auto ${POPOVER_SURFACE}`}>
            <div className={`px-3 py-2 text-[12px] font-medium ${'text-[#85888D] dark:text-[#9AA0A6]'}`}>{chatCopy.bgTasksRunning(tasks.length)}</div>
            <div className={`divide-y ${'divide-black/5 dark:divide-white/5'}`}>
              {tasks.map(task => <BackgroundTaskRow key={task.taskId} task={task} t={t} chatCopy={chatCopy} />)}
            </div>
          </ComposerPopover>
        </div>
      );
    };

    // eslint-disable-next-line sonarjs/cognitive-complexity -- legacy main view: session/mode/artifact/browser state is highly cohesive; split refactor tracked separately
    const ChatView = ({ theme, t, bs, prefill, prefillAppend = false, focusComposerTick = 0, onPrefillConsumed, onOpenEditor, justInstalledTool, setJustInstalledTool, onGotoSettings, onGotoModelSettings, onGotoTools, onBackScheduledRun, codeModeAvailable = false, onSwitchHomeMode, browserDockAvailable = false, browserDockOpen = false, rightDockActivePanelId = null, onRightDockPanelSelectionChange, onOpenBrowserDock, onOpenWorkspacePicker, onNotify, onSwitchSession = null }) => {
      const chatCopy = t.uiChat;
      const chatViewCopy = t.uiChatView;
      const sceneCopy = chatCopy.sceneModes;
      const sceneTabs = localizeSceneTabs(SCENE_TABS, sceneCopy);
      const canInstallLocalAsr = can('localModelSetup') && can('dependencyInstall');
      const initialInput = constrainChatInput(
        bridge.available && bridge.chat && bridge.chat.getComposerDraft
          ? bridge.chat.getComposerDraft()
          : ((bs && bs.composerDraft) || '')
      );
      const [inputText, setInputTextState] = useState(initialInput.text);
      const [inputLimitReached, setInputLimitReached] = useState(initialInput.limitReached);
      const inputTextRef = useRef(initialInput.text);
      const setInputText = useCallback((valueOrUpdater) => {
        const rawValue = typeof valueOrUpdater === 'function'
          ? valueOrUpdater(inputTextRef.current)
          : valueOrUpdater;
        const constrained = constrainChatInput(rawValue);
        inputTextRef.current = constrained.text;
        setInputTextState(constrained.text);
        setInputLimitReached(constrained.limitReached);
        if (bridge.available && bridge.chat && bridge.chat.setComposerDraft) {
          bridge.chat.setComposerDraft(constrained.text);
        }
      }, []);
      const [artifactsOpen, setArtifactsOpen] = useState(false);
      const [artifactsFullscreen, setArtifactsFullscreen] = useState(false);
      const [activeArtifactPath, setActiveArtifactPath] = useState(null);
      const [artifactDockActivation, setArtifactDockActivation] = useState(0);
      const initialPinvouModeScope = createPinvouModeScopeKey(bs && bs.activeSessionId);
      const [pinvouModeState, setPinvouModeState] = useState(() => loadPinvouModeState(undefined, initialPinvouModeScope));
      const pinvouModeScopeRef = useRef(initialPinvouModeScope);
      const pinvouModeStateRef = useRef(pinvouModeState);
      const pendingModeScopeMigrationRef = useRef(null);
      const [personalWorkbenchTemplateId, setPersonalWorkbenchTemplateId] = useState(null);
      const personalWorkbenchTemplateIdRef = useRef(null);
      const [selectedDesignElement, setSelectedDesignElement] = useState(null);
      const [designChangesByScope, setDesignChangesByScope] = useState({});
      const [designCommand, setDesignCommand] = useState(null);
      const [designAiState, setDesignAiState] = useState({ text: '', status: 'idle', lastPrompt: '', pendingPath: '', startedAt: 0 });
      const [sceneCapabilityStatus, setSceneCapabilityStatus] = useState(null);
      // Round-32 minor 10 (review #455): per-toast epoch — the session key
      // above discriminates sessions/drafts, not two sends in ONE session, so
      // a stale auto-clear timeout could shorten a newer send's ready toast.
      // Each ready toast stamps the next epoch; its closer only clears the
      // exact epoch it scheduled.
      const sceneReadyToastEpochRef = useRef(0);
      const designAiSessionRef = useRef(null);
      const updateDesignAiState = useCallback((valueOrUpdater) => {
        setDesignAiState((prev) => {
          const next = typeof valueOrUpdater === 'function' ? valueOrUpdater(prev) : valueOrUpdater;
          const merged = { text: '', status: 'idle', lastPrompt: '', pendingPath: '', startedAt: 0, ...next };
          if (merged.status !== 'idle' || merged.text || merged.lastPrompt) {
            designAiStateSnapshot = merged;
          } else {
            designAiStateSnapshot = null;
          }
          return merged;
        });
      }, []);
      // Warm the deferred sender-card chunk at view entry: delivered messages
      // render it above the body, and the mount-time prefetch keeps the lazy
      // split free of visible first-render delay.
      useEffect(() => {
        prefetchChatPanel('sessionMessageCard');
      }, []);
      const scrollRef = useRef(null);
      const conversationContentRef = useRef(null);
      const autoScrollRef = useRef(true);
      const lastUserSnapLengthRef = useRef(0);
      const lastScrollTopRef = useRef(0);
      const lastScrollHeightRef = useRef(0);
      const subagentPanelScrollRef = useRef(null);
      const [showScrollBottom, setShowScrollBottom] = useState(false);
      const composerRef = useRef(null);
      const pendingVoiceAfterIntroRef = useRef(null);
      /** @type {import('react').MutableRefObject<((v: boolean) => void) | null>} */
      const voiceIntroResolveRef = useRef(null);
      const voiceAsrPopoverRef = useRef(null);
      const voiceAsrInstallWasActiveRef = useRef(false);
      const voiceAsrReadyNoticeTimerRef = useRef(null);
      const [voiceIntroOpen, setVoiceIntroOpen] = useState(false);
      const [voiceAsrPopoverOpen, setVoiceAsrPopoverOpen] = useState(false);
      const [voiceAsrReadyNotice, setVoiceAsrReadyNotice] = useState(false);
      const [voiceIntroSeenState, setVoiceIntroSeenState] = useState(() => voiceShortcutIntroSeen());
      const [voiceShortcutEnabledState, setVoiceShortcutEnabledState] = useState(() => voiceShortcutEnabled());
      const voiceShortcutEnabledRef = useRef(voiceShortcutEnabledState);
      useEffect(() => {
        voiceShortcutEnabledRef.current = voiceShortcutEnabledState;
      }, [voiceShortcutEnabledState]);
      useEffect(() => {
        function handleVoiceShortcutSettings() {
          setVoiceShortcutEnabledState(voiceShortcutEnabled());
        }
        // Detached windows (standalone window) write shortcut setting changes only to
        // localStorage, so this window never sees the CustomEvent and must sync via the
        // storage event. Same policy as the Router: only accept this feature's key.
        // event.key === null means localStorage.clear(), which says nothing about the
        // authoritative switch (Rust-side settings.json, replayed at startup); ignore it so a
        // cleared store's default-false mirror cannot overwrite the local display state.
        function handleVoiceShortcutStorage(event) {
          if (!event || event.key !== VOICE_SHORTCUT_ENABLED_KEY) return;
          handleVoiceShortcutSettings();
        }
        window.addEventListener(VOICE_SHORTCUT_SETTINGS_EVENT, handleVoiceShortcutSettings);
        window.addEventListener('storage', handleVoiceShortcutStorage);
        return () => {
          window.removeEventListener(VOICE_SHORTCUT_SETTINGS_EVENT, handleVoiceShortcutSettings);
          window.removeEventListener('storage', handleVoiceShortcutStorage);
        };
      }, []);
      useEffect(() => {
        if (!focusComposerTick) return;
        const timer = window.setTimeout(() => {
          if (composerRef.current) composerRef.current.focus();
        }, 80);
        return () => window.clearTimeout(timer);
      }, [focusComposerTick]);
      // 输入框自动增高:随内容从最小(~2行)长到上限 160px,再内部滚动(iOS 手感)。
      // 清空(发送后)inputText 变 '' → 自动缩回最小高。
      useAutoResizeTextarea(composerRef, inputText);
      // 输入框是浮动绝对定位,会随 auto-grow / 附件 / 排队 chips 变高 → 量它实际高度,
      // 动态给滚动区底部留白(= 输入框高 + 间距),保证最后几条消息永不被遮挡、也不浪费空间。
      const composerWrapRef = useRef(null);
      const [composerH, setComposerH] = useState(0);
      // 底栏响应式:输入框实际可用宽 < 阈值 → 控件收成纯图标;够宽 → 图标+文字(像 WorkBuddy)
      const [composerCompact, setComposerCompact] = useState(false);
      const COMPOSER_COMPACT_W = 660;
      useEffect(() => {
        const el = composerWrapRef.current;
        if (!el) return;
        const measure = () => { setComposerH(el.offsetHeight); setComposerCompact(el.clientWidth < COMPOSER_COMPACT_W); };
        measure();
        if (!window.ResizeObserver) return;
        const ro = new ResizeObserver(measure);
        ro.observe(el);
        return () => ro.disconnect();
      }, []);
      // Memoization keeps the reference stable: any domain change in the bs snapshot swaps in a new
      // object, but unchanged chatItems are shared by reference; without this layer the downstream
      // projection useMemo would invalidate every render in the empty state ([] literal).
      const chatItems = useMemo(() => (bs ? bs.chatItems : []), [bs]);
      const activeSessionId = bs ? bs.activeSessionId : null;
      const activeSessionIdRef = useRef(activeSessionId);
      activeSessionIdRef.current = activeSessionId;
      // ChatView 随视图切换（currentView !== 'chat'）卸载；分叉 invoke 在飞
      // 期间用户切到设置/工具 store 时，activeSessionIdRef 冻结在卸载前的值，
      // 仅凭它判断会「替用户在别的视图背后切会话」——卸载置否，自动切换
      // 只在 ChatView 仍挂载时执行。
      const chatViewMountedRef = useRef(true);
      useEffect(() => {
        chatViewMountedRef.current = true;
        return () => { chatViewMountedRef.current = false; };
      }, []);
      const computerUseCopy = t.uiComputerUse;
      const computerUseSlice = (bs && bs.computerUse) || null;
      // Fetch the authoritative computer-use state on session mount/switch: the banner and
      // consent dialogs apply only to the active session; pending requests of background
      // sessions are parked per session on the bridge side and resurface with this refresh
      // when switching back. Before issuing the IPC, refreshStatus synchronously calls
      // clearSessionRequests to drop pending dialogs left by the previous session (a pure
      // state operation), so during the async refresh window the old session's consent
      // dialogs are no longer clickable.
      useEffect(() => {
        if (!COMPUTER_USE_ENABLED || !bridge.available || !bridge.computerUse) return;
        // Leaving to the draft screen must run the session-less refresh:
        // createNewSession/leaveSessionView/applyDeletedSession all null
        // activeSessionId without touching the computer-use slice, so a
        // granted session's control banner (and any unanswered consent
        // dialog) used to stay rendered on the welcome composer — the
        // r2/r3 session-less branch fixed the state but had no production
        // caller on this transition. Switching back re-serves the real
        // state from the server truth via the mount refresh below.
        if (!activeSessionId) {
          bridge.computerUse.refreshStatus(null).catch(() => {});
          return;
        }
        bridge.computerUse.refreshStatus(activeSessionId).catch(() => {});
        // Missed-event fallback: if grant/stop events were missed by the frontend (e.g. a
        // refresh or a backgrounded window), the banner would drift from the real
        // authorization state — this periodic refreshStatus reconciles with the backend,
        // recovering missed grant/stop events so the banner realigns (a pure recovery
        // mechanism; it does not change the authorization's own lifecycle).
        // Skip polling while there is no last-known state yet (nothing has
        // published a slice) or the last known state is disabled: a null
        // slice used to still fire an empty round-trip every 30s, and a
        // disabled feature has nothing to reconcile (the mount refresh above
        // covers cold start; re-enabling goes through setEnabled, which
        // re-reads the authoritative state directly and cannot miss the
        // state flip).
        const reconciler = setInterval(() => {
          try {
            const snapshot = bridge.state.get("computerUse");
            const slice = snapshot && snapshot.computerUse;
            if (!slice || slice.enabled === false) return;
          } catch {
            /* state.get unavailable: keep polling */
          }
          bridge.computerUse.refreshStatus(activeSessionId).catch(() => {});
        }, 30_000);
        return () => clearInterval(reconciler);
      }, [activeSessionId]);
      const busy = bs ? bs.busy : false;
      // 停止按钮 single-flight:busy 在首次 cancel_generation 返回前就复位,
      // 双击会发第二个并发取消请求。cancellingSessionIds 在 invoke 完成前禁用
      // **对应 session** 的按钮（按 session 集合记录而非全局布尔或单个 sid：
      // ChatView 在切换 active session 时不 remount，全局 single-flight 会阻断
      // 新会话的停止，直到旧会话的 invoke 返回；单个 sid 无法表示多个会话
      // 并发取消——A 取消中切到 B 发起取消再切回 A，A 的标记会被 B 覆盖导致
      // 按钮误启用。Set 让各会话独立记录，配合后端 turn generation 守护，
      // 消除跨轮误取消窗口）。
      const [cancellingSessionIds, setCancellingSessionIds] = useState(() => new Set());
      const hasMessages = chatItems.length > 0;
      const attachments = (bs && bs.attachments) || [];
      const formatAttachmentError = (error) => {
        const limitError = formatAttachmentLimitError(error, t.uiAttachments);
        if (limitError) return limitError;
        const raw = String(error || '');
        if (/under sensitive system dir|crosses sensitive (dir|component)/i.test(raw)) {
          return t.attachProtectedLocation;
        }
        return '';
      };
      // 排队待发消息（当前 session 生成中时积压）。Same stability contract as
      // chatItems above: the effect reconciling an interrupted queue edit
      // depends on this array by reference.
      const queued = useMemo(() => (bs && bs.queued) || [], [bs]);
      const [queuedEdits, setQueuedEdits] = useState({});
      const [queuedActions, setQueuedActions] = useState({});
      const [queuedActionErrors, setQueuedActionErrors] = useState({});
      const queuedEditInputRef = useRef(null);
      // ChatView survives session switches. Key transient queue UI state by
      // session instead of clearing it from an effect: a slow withdrawal in
      // session A must not disable or surface an error in newly active B.
      const queuedEditCandidate = activeSessionId ? queuedEdits[activeSessionId] || null : null;
      const queuedEdit = queuedEditCandidate && queued.some(item => item && item.id === queuedEditCandidate.id)
        ? queuedEditCandidate
        : null;
      const queuedAction = activeSessionId ? queuedActions[activeSessionId] || null : null;
      const queuedActionBusy = !!(queuedAction && queuedAction.id != null);
      const queuedActionErrorState = activeSessionId ? queuedActionErrors[activeSessionId] || null : null;
      const queuedActionError = queuedActionErrorState ? queuedActionErrorState.text : '';
      const queuedEditFocusKey = queuedEdit ? `${activeSessionId}:${queuedEdit.id}` : '';
      useLayoutEffect(() => {
        if (!queuedEditFocusKey || !queuedEditInputRef.current) return;
        queuedEditInputRef.current.focus();
        queuedEditInputRef.current.select();
      }, [queuedEditFocusKey]);
      // Shared flash for queued-action notices: write the keyed notice, then auto-delete after
      // the ttl. Deletion must verify entry identity (object reference): when a newer notice was
      // written to the same session in the meantime, a stale timer must not clear it. Timers are
      // deliberately not cancelled on unmount/session switch (existing contract) — the identity
      // guard stops stale deletes.
      const flashQueuedNotice = useCallback((sessionId, notice, ttl = 5000) => {
        setQueuedActionErrors(current => ({ ...current, [sessionId]: notice }));
        window.setTimeout(() => {
          setQueuedActionErrors(current => {
            if (current[sessionId] !== notice) return current;
            const next = { ...current };
            delete next[sessionId];
            return next;
          });
        }, ttl);
      }, []);
      // The queue drains itself on turn end while an editor may be open: the
      // item is sent with its pre-edit text, so a modified draft would be
      // discarded silently. Disclose it once through the shared action-error
      // notice. A successful save or an explicit cancel removes the entry
      // while the item is still queued, so neither lands here.
      useEffect(() => {
        if (!queuedEditCandidate || !activeSessionId) return;
        if (queued.some(item => item && item.id === queuedEditCandidate.id)) return;
        const lostEntry = queuedEditCandidate;
        const lostSessionId = activeSessionId;
        // eslint-disable-next-line react-hooks/set-state-in-effect -- the queue lives in the external bridge store; when a flushed item takes an open editor with it, the stale entry must be dropped and the lost draft disclosed in the same commit
        setQueuedEdits(current => {
          if (!current[lostSessionId] || current[lostSessionId].id !== lostEntry.id) return current;
          const next = { ...current };
          delete next[lostSessionId];
          return next;
        });
        if (String(lostEntry.text || '') !== String(lostEntry.initial || '')) {
          flashQueuedNotice(lostSessionId, { queuedId: lostEntry.id, text: t.queuedEditInterrupted });
        }
      }, [queuedEditCandidate, queued, activeSessionId, t, flashQueuedNotice]);
      const ctxTokens = (bs && bs.tokens) || null; // {input, max}，chat:usage 每轮更新
      const ctxPct = ctxTokens && ctxTokens.max > 0 ? ctxTokens.input / ctxTokens.max : 0;
      // The usage readout text is its own value: the button's visible
      // content and its screen-reader name share it. The aria-label must
      // not overwrite the usage outright — screen readers previously heard
      // only the action name and lost the usage readout (the very reason
      // the control exists; round-6 review M-5) — so the composed name is
      // readout + action hint.
      const ctxUsageText = ctxTokens && ctxTokens.max > 0
        ? `${t.ctxUsage} ${ctxTokens.input > 0 ? formatCompactCount(ctxTokens.input) : '—'} / ${formatCompactCount(ctxTokens.max)} · ${Math.round(ctxPct * 100)}%`
        : '';
      // Manual compact entry: clicking the ctx usage row triggers
      // compact_now. Progress/result surface as chat:compaction system
      // items (shared with the code lane's event stream; the bridge already
      // renders compactStart/Done/Cancel). The command itself only enqueues
      // the Op and returns: a compaction requested mid-turn queues until the
      // turn ends, so both busy (the current session's turn) and
      // compactingSessions (the bridge's chat:compaction start→terminal
      // in-flight marker, the same mechanism as the code lane's
      // lane.compacting) must disable the entry — otherwise a click gives no
      // feedback before the turn ends, and a click after the button resets
      // would enqueue the compaction twice. The manual marker is kept from
      // the click until the bridge's start marker lands (see the effect
      // below; the session need not stay active), not cleared when invoke
      // returns — between enqueue and start the button must not reset, or a
      // double click would enqueue the compaction twice.
      // Both compactingSessions and the manual markers carry timestamps and
      // heal at read time after 15 minutes (the same fallback as Rust's
      // MAX_COMPACTION_LATCH_AGE, engine_pool.rs): when a terminal event is
      // lost (the engine is evicted and aborts its forwarder, or the desktop
      // restarts on the web side) the in-flight marker expires and the entry
      // is not disabled forever. The fallback reads the wall clock, not a
      // monotonic one: a clock jump or resume from sleep re-enables early
      // (a window differs from Rust's Instant semantics; re-enqueueing an
      // over-long compaction costs the same as the Rust latch expiring, and
      // that tradeoff is accepted). Markers are retained PER SESSION
      // (review 5874108926 P2): ChatView does not remount on a session
      // switch, so a single { sid, at } slot let a queue for B overwrite the
      // queue for A before A's bridge start arrived — switching back to A
      // then showed no marker and a second click could enqueue a second
      // CompactContext for A (the pool does not coalesce these), costing an
      // extra lossy summary. The map keys markers by sid and the release
      // paths remove only the matching entry.
      // Seeded from the module store (not fresh state): a remount — settings
      // round-trip re-creates this component — must inherit the still-pending
      // admission instead of re-enabling the button over a queued Web RPC
      // (zhuowp round-3 P2). The write-through wrapper keeps the store and
      // the render mirror identical on every update.
      const [manualCompactBySid, setManualCompactBySidState] = useState(manualCompactAdmissionStore.map);
      const setManualCompactBySid = (updater) => setManualCompactBySidState((current) => {
        const next = typeof updater === 'function' ? updater(current) : updater;
        manualCompactAdmissionStore.map = next;
        return next;
      });
      const compactingMap = bs && bs.compactingSessions;
      // The bridge's persistent per-session start signal (set at start,
      // survives terminals and prune-only merges, cleared with the
      // session): lets the sweep reconcile a manual marker whose start and
      // terminal coalesced before any render while ANOTHER session was
      // active (review 5874108926 follow-up) — the chatItems fallback
      // cannot, being the active session's projection only. The signal's
      // value is the bridge's monotonic compaction sequence number (NOT a
      // wall-clock time — review 5876783763: timestamp ordering of
      // persistent events breaks on same-millisecond collisions and clock
      // rollbacks), so the sweep compares sequence numbers strictly.
      const startsMap = bs && bs.compactionStarts;
      const compactionSeq = (bs && bs.compactionSeq) || 0;
      const compactingStartedAt = activeSessionId && compactingMap
        ? compactingMap[activeSessionId] : 0;
      const compactingActive = !!(compactingStartedAt && Date.now() - compactingStartedAt < COMPACTING_FLAG_MAX_AGE_MS);
      const activeManualCompact = activeSessionId ? manualCompactBySid[activeSessionId] : undefined;
      const manualCompactActive = !!(activeManualCompact
        && Date.now() - activeManualCompact.at < COMPACTING_FLAG_MAX_AGE_MS);
      const ctxCompactInFlight = compactingActive || manualCompactActive;
      useEffect(() => {
        // Reconcile EVERY pending marker on each bridge-flag / items change,
        // independent of the active session (review 5874108926 follow-up):
        // a queue for A whose start lands while B is active must release
        // A's entry — the start-item fallback cannot do that (chatItems is
        // the active session's projection, and a prune-only terminal even
        // removes A's start item), so only the global flag map reconciles
        // background sessions. Without this sweep, returning to A inside
        // the TTL window still shows "compacting" for an already-completed
        // compaction.
        // eslint-disable-next-line react-hooks/set-state-in-effect -- same shape as RightDock's stale-permit revocation: start takeover and TTL expiry must release the markers synchronously on the bridge change, or a finished compaction keeps its session's button disabled until the next unrelated render
        setManualCompactBySid(current => {
          const now = Date.now();
          let next = current;
          const drop = sid => {
            if (next === current) next = { ...current };
            delete next[sid];
          };
          for (const sid of Object.keys(current)) {
            // TTL release for every session: an entry whose terminal event
            // was lost expires here (the same bound the read-side freshness
            // check applies), instead of lingering until the session is
            // deleted or evicted.
            if (now - current[sid].at >= COMPACTING_FLAG_MAX_AGE_MS) { drop(sid); continue; }
            // A start that landed AFTER this click reconciles the marker:
            // the start signal carries the bridge's compaction sequence
            // number, and the click captured the sequence snapshot — a
            // start strictly AFTER the click has a strictly greater
            // sequence, regardless of wall-clock collisions or rollback
            // (review 5876783763). The signal survives the terminal and
            // prune-only merges, so it covers starts and terminals that
            // coalesced before any render. Any fresh start (auto or
            // manual) takes the marker over — a click landing mid-turn may
            // overlap a turn-internal auto compaction, and correlating by
            // compact id would change both byte-pinned listener bodies
            // (round-6 review M-2, recorded tradeoff).
            const startedSeq = startsMap ? startsMap[sid] : 0;
            // No explicit jump: this arm closes the loop body, so drop IS
            // skip here (an explicit continue would trip sonarjs
            // no-redundant-jump after the pre-start reconcile moved to
            // main via #833 and this arm became the loop tail).
            if (startedSeq > current[sid].seqAt) { drop(sid); }
          }
          // The ACTIVE session keeps the start-item fallback: when start and
          // the terminal arrive in the same React batch (an instantly failing
          // compaction, e.g. the provider 401s at once), the bridge flag
          // never appears in any render and the flag sweep above can never
          // see it; but start system items are an append-only projection
          // (itemIds are monotonically increasing; a prune-only merge removes
          // the start item — that residue falls back to the TTL), so the
          // post-batch snapshot still contains it — releasing on "a start
          // item newer than the click snapshot" keeps an instant failure from
          // pinning the button for a full TTL (round-6 review M-1).
          const entry = activeSessionId ? current[activeSessionId] : undefined;
          if (entry) {
            let itemTookOver = false;
            for (let i = chatItems.length - 1; i >= 0; i--) {
              const item = chatItems[i];
              if (!item || item.id <= entry.itemsAt) break; // ids are monotonic; stop past the click snapshot
              if (item.type === 'system' && item.compactPhase === 'start') { itemTookOver = true; break; }
            }
            if (itemTookOver) drop(activeSessionId);
          }
          return next;
        });
      }, [compactingMap, startsMap, manualCompactBySid, chatItems, activeSessionId]);
      // Proactive fallback heal: while the entry is disabled, schedule one
      // tick at the expiry boundary so a completely idle app still
      // re-enables the button at the 15-minute edge — otherwise, with a
      // lost terminal event, the button would wait for the next unrelated
      // notify to re-render, and a click on the disabled button produces no
      // render at all, leaving the false "compacting" state stuck. An
      // in-flight compaction is rare, the timer exists only while one is,
      // and the idle state pays zero overhead.
      const [, setCompactHealTick] = useState(0);
      useEffect(() => {
        if (!ctxCompactInFlight) return;
        const now = Date.now();
        // Only still-fresh boundaries are schedulable: an already-expired
        // bridge timestamp winning the min would fire once immediately and
        // leave the fresh marker's expiry unscheduled (zhuowp round-3 P3).
        const boundaries = [];
        if (compactingStartedAt && now - compactingStartedAt < COMPACTING_FLAG_MAX_AGE_MS) {
          boundaries.push(compactingStartedAt + COMPACTING_FLAG_MAX_AGE_MS);
        }
        if (activeManualCompact && now - activeManualCompact.at < COMPACTING_FLAG_MAX_AGE_MS) {
          boundaries.push(activeManualCompact.at + COMPACTING_FLAG_MAX_AGE_MS);
        }
        if (!boundaries.length) return;
        const healDelayMs = Math.min(...boundaries) - now;
        if (healDelayMs <= 0) return;
        const healTimer = setTimeout(() => setCompactHealTick(current => current + 1), healDelayMs);
        return () => clearTimeout(healTimer);
      }, [ctxCompactInFlight, compactingStartedAt, activeManualCompact]);
      const handleManualCompact = useCallback(async () => {
        const sid = activeSessionId;
        if (!sid || manualCompactActive || compactingActive || busy) return;
        // Snapshot the item-id upper bound and the compaction sequence at
        // click time: the releases match "a start newer than the click"
        // against them (itemIds are monotonic across the whole bridge;
        // compactionSeq is the bridge's monotonic start counter — a start
        // after the click has a strictly greater sequence, immune to
        // same-millisecond collisions and clock rollback, review
        // 5876783763).
        const maxItemId = chatItems.reduce((max, item) => ((item && item.id > max) ? item.id : max), 0);
        const seqAt = compactionSeq;
        // The entry object IS this request's admission generation: the
        // failure path clears by reference equality, so a newer request for
        // the same session (which overwrites the slot with its own object)
        // survives an older, late-arriving rejection (zhuowp round-3 P2).
        const admission = { at: Date.now(), seqAt, itemsAt: maxItemId };
        setManualCompactBySid(current => ({ ...current, [sid]: admission }));
        try {
          await invokeTauri('compact_now', { sessionId: sid });
        } catch (err) {
          const raw = String(err && err.message ? err.message : err || '');
          // The engine starts lazily; a session that never sent a message
          // after a restart has nothing to compact — same as the code lane,
          // map that error to localized guidance instead of a raw error
          // chain.
          const detail = raw.includes('session_engine_not_running') ? t.uiCodex.nativeCompactInactive : raw;
          flashQueuedNotice(sid, { text: `${t.uiCodex.compactFail}: ${detail}` });
          // A failure clears ONLY this request's admission; the success path
          // stays set until the bridge's start takes over (the effect).
          // Reference equality pins the generation: sid-keyed clearing alone
          // would let an old rejection erase a newer request's marker for
          // the same session and re-enable a second click over it
          // (zhuowp round-3 P2).
          setManualCompactBySid(current => {
            if (current[sid] !== admission) return current;
            const next = { ...current };
            delete next[sid];
            return next;
          });
        }
      }, [manualCompactActive, compactingActive, busy, activeSessionId, chatItems, compactionSeq, flashQueuedNotice, t]);
      const artifactItems = (bs && bs.artifacts) || [];
      const artifactCount = artifactItems.length;
      const latestArtifact = artifactItems[artifactItems.length - 1] || null;
      // 当前会话仍在运行的后台 shell 任务（编译、下载等），驱动输入框上方的胶囊指示器。
      // chatItems 只含当前会话条目，且由 bridge 轮询保持新鲜，直接派生即可。
      const runningShellTasks = deriveRunningShellTasks(chatItems);
      const conversationStarted = chatItems.some(item => item && item.type === 'user') || artifactCount > 0;
      const pinvouMode = pinvouModeState.mode;
      const sceneSubtab = pinvouModeState.subtab;
      const designScopeKey = createDesignChangeScopeKey(activeSessionId, activeArtifactPath);
      // eslint-disable-next-line react-hooks/exhaustive-deps -- designChanges is derived from the scope map; handleApplyDesignChange depends on its reference to read the latest design edits, so wrapping in useMemo has no behavioral benefit
      const designChanges = designChangesByScope[designScopeKey] || [];
      const visibleDesignChanges = uniqueDesignChanges(designChanges);
      const reduceCurrentDesignChanges = useCallback((action) => {
        setDesignChangesByScope((prev) => reduceScopedDesignChanges(prev, designScopeKey, action));
      }, [designScopeKey]);
      const updatePinvouModeState = useCallback((action) => {
        setPinvouModeState((prev) => {
          const next = savePinvouModeState(
            reducePinvouModeState(prev, action),
            undefined,
            pinvouModeScopeRef.current,
          );
          pinvouModeStateRef.current = next;
          return next;
        });
      }, []);
      useEffect(() => {
        const nextScope = createPinvouModeScopeKey(activeSessionId);
        if (nextScope === pinvouModeScopeRef.current) return;

        const pending = pendingModeScopeMigrationRef.current;
        if (pending && activeSessionId) {
          const lastUser = [...chatItems].reverse().find((item) => item && item.type === 'user');
          if (!lastUser) return;
          pendingModeScopeMigrationRef.current = null;
          const lastUserText = String(lastUser.text || '').trim();
          if (
            !pending.text ||
            lastUserText === pending.text ||
            lastUserText.startsWith(`${pending.text}\n\n📎 `)
          ) {
            const migrated = savePinvouModeState(pending.state, undefined, nextScope);
            pinvouModeScopeRef.current = nextScope;
            pinvouModeStateRef.current = migrated;
            setPinvouModeState(migrated);
            return;
          }
        }

        const restored = loadPinvouModeState(undefined, nextScope);
        pinvouModeScopeRef.current = nextScope;
        pinvouModeStateRef.current = restored;
        setPinvouModeState(restored);
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: re-evaluate migration only on session/message-count changes; adding chatItems would rerun on every streaming delta
      }, [activeSessionId, chatItems.length]);
      // Sync the current workspace lane to the bridge: lanes are now only
      // work/code (design was merged into work); the lane is a pure frontend
      // concept and the bridge itself never reads localStorage.
      useEffect(() => {
        if (bridge.available && bridge.interaction && bridge.interaction.setModeLane) {
          bridge.interaction.setModeLane(pinvouMode);
        }
      }, [pinvouMode]);
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously reset the locally selected element when the design scope switches or fullscreen editing ends (the fullscreen panel unmounts without running its own exit hook)
        setSelectedDesignElement(null);
      }, [designScopeKey, artifactsFullscreen]);
      const clearPersonalWorkbenchTemplateDraft = useCallback(() => {
        if (personalWorkbenchTemplateIdRef.current || findPersonalWorkbenchTemplateDraft(inputTextRef.current)) setInputText('');
        personalWorkbenchTemplateIdRef.current = null;
        setPersonalWorkbenchTemplateId(null);
      }, [setInputText]);
      const handlePinvouModeChange = useCallback((mode) => {
        updatePinvouModeState({ type: 'set-mode', mode });
      }, [updatePinvouModeState]);
      const handleHomeModeChange = useCallback((mode) => {
        if (mode === 'code') {
          if (onSwitchHomeMode) onSwitchHomeMode(mode);
          return;
        }
        handlePinvouModeChange(mode);
      }, [handlePinvouModeChange, onSwitchHomeMode]);
      const handleSubtabChange = useCallback((subtab) => {
        const nextSubtab = subtab === pinvouModeStateRef.current.subtab ? 'general' : subtab;
        if (nextSubtab !== PERSONAL_WORKBENCH_SCENE_KEY) clearPersonalWorkbenchTemplateDraft();
        updatePinvouModeState({
          type: 'set-subtab',
          subtab: nextSubtab,
        });
      }, [clearPersonalWorkbenchTemplateDraft, updatePinvouModeState]);
      const handleClearActiveScene = useCallback(() => {
        clearPersonalWorkbenchTemplateDraft();
        updatePinvouModeState({ type: 'set-subtab', subtab: 'general' });
      }, [clearPersonalWorkbenchTemplateDraft, updatePinvouModeState]);
      const handlePersonalWorkbenchTemplateSelect = useCallback((index) => {
        const template = getPersonalWorkbenchTemplate(index);
        const normalized = template ? template.id : null;
        personalWorkbenchTemplateIdRef.current = normalized;
        setPersonalWorkbenchTemplateId(normalized);
        if (template) {
          setInputText(template.prompt);
          window.requestAnimationFrame(() => {
            if (composerRef.current) {
              composerRef.current.focus();
              composerRef.current.selectionStart = composerRef.current.value.length;
              composerRef.current.selectionEnd = composerRef.current.value.length;
            }
          });
        }
      }, [setInputText]);
      const handleComposerInputChange = useCallback((value) => {
        setInputText(value);
        // Emptying the composer cancels a pending voice result: the transcription must
        // not land later in a draft the user already cleared.
        if (!String(value || '').trim() && bridge.voice && typeof bridge.voice.abandonVoiceResult === 'function') {
          bridge.voice.abandonVoiceResult();
        }
        const currentTemplate = getPersonalWorkbenchTemplateById(personalWorkbenchTemplateIdRef.current);
        if (!currentTemplate) return;
        if (!isPersonalWorkbenchTemplateDraftForTemplate(value, currentTemplate)) {
          personalWorkbenchTemplateIdRef.current = null;
          setPersonalWorkbenchTemplateId(null);
        }
      }, [setInputText]);
      // Picking an @ panel candidate: drop the trailing @token from the composer;
      // the reference lands in the chip strip (serialized into the injection block
      // on send). When the feature is off (docs/builtin-toolset-contract.md §3.3
      // layer 1) nothing can be added (the @ panel and drag-drop share this add path).
      // session-mention feature switch (the judgement source for the §3.3
      // four-layer cascade): on by default; the registry read is exposed on
      // both lanes (the web bridge proxies list_builtin_features to the same
      // desktop host), so a host-side switch-off reaches browser clients too.
      // A query failure keeps the LAST-KNOWN state (sticky after a successful
      // OFF read — never a false "disabled"; the pre-query default is
      // enabled, matching the backend's missing-state-file semantics). Switch
      // changes are broadcast via remote_control:tools_changed →
      // pinvou:tools-changed (chat-events.js); this subscription refetches to
      // hot-update the UI. Web lane: a browser that loads while the desktop
      // host is down/negotiating would otherwise keep the fail-open default
      // for the whole session — re-read once the connection reports the
      // desktop back online (round-13 minor 3; mirrors useBridge's listener).
      const [sessionMentionEnabled, setSessionMentionEnabled] = useState(true);
      // Settle-time feature state (round-19 minor 2): the send closures
      // capture the dispatch-time render value, but a mid-await re-enable
      // plus a fresh pick must not be wiped by the stale OFF gate — the
      // settle tail reads the CURRENT state through this ref.
      const sessionMentionEnabledRef = useRef(sessionMentionEnabled);
      sessionMentionEnabledRef.current = sessionMentionEnabled;
      useEffect(() => {
        let alive = true;
        // Round-27 asto m5: reads have no natural ordering — a pre-toggle
        // read resolving after a post-toggle one would reinstate stale state
        // until the next event; only the newest read may commit.
        let readSeq = 0;
        const refresh = async () => {
          if (!bridge.available || !bridge.settings || typeof bridge.settings.listBuiltinFeatures !== 'function') return;
          const mySeq = ++readSeq;
          try {
            const features = await bridge.settings.listBuiltinFeatures();
            if (alive && mySeq === readSeq) setSessionMentionEnabled(isSessionMentionEnabled(features));
          } catch { /* fail-open: keep the current enabled state */ }
        };
        const refreshOnWebConnection = (event) => {
          const detail = event && event.detail;
          if (!detail || detail.desktop_online !== false) refresh();
        };
        refresh();
        window.addEventListener('pinvou:tools-changed', refresh);
        window.addEventListener('pinvou:web-connection', refreshOnWebConnection);
        return () => {
          alive = false;
          window.removeEventListener('pinvou:tools-changed', refresh);
          window.removeEventListener('pinvou:web-connection', refreshOnWebConnection);
        };
      }, []);
      const handleRemoveMentionRef = useCallback((sessionId) => {
        setSessionRefs(current => current.filter(ref => ref.sessionId !== sessionId));
      }, []);
      // Reference-card navigation in sent messages: reuse the session switch handed down by the main frame (with view routing).
      const handleOpenMentionSession = useCallback((sessionId) => {
        const switchSession = /** @type {((id: string) => void) | null} */ (onSwitchSession);
        if (switchSession) switchSession(sessionId);
      }, [onSwitchSession]);
      // Dragging a sidebar session row (the "move to project" drag gesture, the
      // application/x-pinvou-session payload from #462) into the composer area =
      // referencing that session, reusing the same add path as the @ panel;
      // attachment drop only accepts Files (attachment-drop-controller hasFiles)
      // and a session drag carries no Files, so the two never conflict.
      const sessionDropDepthRef = useRef(0);
      const [sessionDropActive, setSessionDropActive] = useState(false);
      const isSessionRowDrag = (e) => {
        const types = (e.dataTransfer && e.dataTransfer.types) || [];
        // eslint-disable-next-line unicorn/prefer-spread -- Safari 14's dataTransfer.types is a DOMStringList (not iterable; Array.from only); Chromium's new frozen array works the same way
        return Array.from(types).includes(PROJECT_SESSION_DRAG_TYPE);
      };
      const handleComposerSessionDragEnter = (e) => {
        // When the feature is off (§3.3 layer 1), a dropped session does not land as a chip and no drop hint appears.
        // A full chip strip is equally undroppable (round-18 MAJOR-3): the
        // cap is component state known before the drop, so gate the hint
        // here instead of flashing a drop affordance the drop swallows.
        if (!isSessionRowDrag(e) || !sessionMentionEnabled) return;
        if (sessionRefs.length >= MAX_SESSION_REFS) return;
        sessionDropDepthRef.current += 1;
        setSessionDropActive(true);
      };
      const handleComposerSessionDragLeave = (e) => {
        if (!isSessionRowDrag(e)) return;
        sessionDropDepthRef.current = Math.max(0, sessionDropDepthRef.current - 1);
        if (sessionDropDepthRef.current === 0) setSessionDropActive(false);
      };
      const handleComposerSessionDragOver = (e) => {
        // Gate mirrors dragEnter (round-8 minor 3): with the feature off the
        // drop can never land, so offering the droppable cursor only to
        // no-op the drop was a false affordance. The cap gate likewise
        // keeps the cursor honest for a full strip (round-18 MAJOR-3); the
        // id-dependent cases (duplicate/self/unknown) are only decidable at
        // drop time — the drop rejects those silently by design.
        if (!isSessionRowDrag(e) || !sessionMentionEnabled) return;
        if (sessionRefs.length >= MAX_SESSION_REFS) return;
        e.preventDefault(); // allow the drop
      };
      const handleComposerSessionDrop = (e) => {
        if (!isSessionRowDrag(e)) return;
        e.preventDefault();
        sessionDropDepthRef.current = 0;
        setSessionDropActive(false);
        const sessionId = e.dataTransfer.getData(PROJECT_SESSION_DRAG_TYPE);
        if (!sessionId || sessionId === activeSessionId) return;
        // Codex/ACP sidebar rows put their session id on the same drag type
        // but never appear in bs.sessions (round-8 M4): a chip built from one
        // renders a dead "Session deleted" card that read_session can never
        // resolve. Knownness plus the choke point's own acceptance decide:
        // a pick the @ panel would never offer (isolated prefix, oversized
        // id — knownSessionMentionIds includes archived sessions) is
        // rejected here at drop time (the id is unreadable before the
        // drop); the cap is gated earlier, at dragEnter/dragOver
        // (round-18 MAJOR-3).
        if (!knownSessionMentionIds.has(sessionId)) return;
        if (sessionRefs.some(ref => ref.sessionId === sessionId)) return;
        if (sessionRefs.length >= MAX_SESSION_REFS) return;
        const title = ((((bs && bs.sessions) || []).find(s => s.id === sessionId)) || {}).title || '';
        handleSelectMentionCandidate({ sessionId, title });
      };
      const handleDesignElementSelected = useCallback((element) => {
        setSelectedDesignElement(element || null);
      }, []);
      const handleApplyDesignChange = useCallback(({ type, property, oldValue, newValue }) => {
        if (!selectedDesignElement || !selectedDesignElement.selector) return;
        if (String(oldValue == null ? '' : oldValue) === String(newValue == null ? '' : newValue)) return;
        const candidate = {
          selector: selectedDesignElement.selector,
          type,
          property,
          oldValue: oldValue == null ? '' : String(oldValue),
          newValue: newValue == null ? '' : String(newValue),
        };
        if (designChanges.some((change) => sameDesignChange(change, candidate))) return;
        const change = createDesignChange({
          element: selectedDesignElement,
          type,
          property,
          oldValue,
          newValue,
        });
        reduceCurrentDesignChanges({ type: 'add', change });
        setDesignCommand({
          seq: Date.now(),
          kind: 'apply',
          payload: {
            selector: selectedDesignElement.selector,
            changeId: change.id,
            changeType: type,
            property,
            oldValue,
            value: newValue,
          },
        });
        setSelectedDesignElement((prev) => {
          if (!prev) return prev;
          if (type === 'text') return { ...prev, text: String(newValue || '') };
          return {
            ...prev,
            computedStyle: {
              ...prev.computedStyle,
              [property]: String(newValue || ''),
            },
          };
        });
      }, [designChanges, reduceCurrentDesignChanges, selectedDesignElement]);
      const handleDesignChangeApplied = useCallback((result) => {
        if (!result || !result.changeId || result.changeId === 'clear') return;
        reduceCurrentDesignChanges({
          type: 'mark-applied',
          changeId: result.changeId,
          ok: result.ok,
          error: result.error,
        });
      }, [reduceCurrentDesignChanges]);
      const handleDesignMutation = useCallback((payload) => {
        const element = payload && payload.element;
        const changes = Array.isArray(payload && payload.changes) ? payload.changes : [];
        if (!element || !changes.length) return;
        // Math.random only generates local design-edit group ids; no security or fairness use
        const groupId = `design-group-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
        const groupLabel = payload.groupLabel || chatViewCopy.designEditGroup;
        changes.forEach((item) => {
          if (!item || String(item.oldValue == null ? '' : item.oldValue) === String(item.newValue == null ? '' : item.newValue)) return;
          const change = createDesignChange({
            element,
            type: item.type || 'style',
            property: item.property,
            oldValue: item.oldValue,
            newValue: item.newValue,
            groupId,
            groupLabel,
          });
          reduceCurrentDesignChanges({ type: 'add', change });
          reduceCurrentDesignChanges({ type: 'mark-applied', changeId: change.id, ok: true });
        });
        setSelectedDesignElement(element);
      }, [reduceCurrentDesignChanges, chatViewCopy]);
      const handleClearDesignChanges = useCallback(() => {
        setDesignCommand({ seq: Date.now(), kind: 'clear' });
        reduceCurrentDesignChanges({ type: 'clear' });
        setSelectedDesignElement(null);
      }, [reduceCurrentDesignChanges]);
      const visualPosterSceneActive = shouldUseVisualPosterScene(sceneSubtab);
      const documentWritingSceneActive = shouldUseDocumentWritingScene(sceneSubtab);
      const personalWorkbenchSceneActive = shouldUsePersonalWorkbenchScene(sceneSubtab);
      const dataVisualizationSceneActive = shouldUseDataVisualizationScene(sceneSubtab);
      const pptDesignSceneActive = shouldUsePptDesignScene(sceneSubtab);
      const activeScene = sceneSubtab === 'general'
        ? null
        : sceneTabs.find(item => item.key === sceneSubtab) || null;
      const composerPlaceholder = selectedDesignElement
        ? chatViewCopy.placeholderSceneAdjust
        : visualPosterSceneActive
          ? chatViewCopy.placeholderScenePoster
          : dataVisualizationSceneActive
            ? chatViewCopy.placeholderSceneDataViz
            : pptDesignSceneActive
              ? chatViewCopy.placeholderScenePpt
              : personalWorkbenchSceneActive
                ? chatViewCopy.placeholderPersonalWorkbench
                : documentWritingSceneActive
                  ? chatViewCopy.placeholderWorkDocument
                  : t.placeholder;
      const isScheduledTaskCreationChat = !!(bs && bs.scheduledTaskCreationSessionId && bs.activeSessionId === bs.scheduledTaskCreationSessionId);
      const scheduledRunContext = bs && bs.scheduledRunContext && bs.scheduledRunContext.sessionId === bs.activeSessionId
        ? bs.scheduledRunContext
        : null;
      // Conversation projection and derived collections. ChatView re-renders on every keystroke
      // (composer state), every streaming chunk, and every clock tick; this O(messages) group of
      // projection/filter/scan steps used to rerun in full inside the render body each time. Bridge
      // subscription snapshots share unchanged values by reference
      // (platform/tauri/bridge.js subscriptionStateValue), so memoizing on the input references
      // recomputes only when the underlying conversation data actually changes; the projection itself
      // is a read-only pure function (no in-place mutation).
      const chatThinking = bs ? bs.thinking : undefined;
      const turnTimeline = bs ? bs.turnTimeline : undefined;
      // Timeline error cards build friendly copy in the UI language and
      // derive the provider label from bridge state (providerLabelFromState
      // reads currentSessionModelId/activeModelId/savedModels/
      // effectiveModelConfig/activeProvider). bs is a whole-snapshot object
      // whose reference changes on every domain update; putting bs itself in
      // the projection memo deps would re-project the full transcript on
      // non-chat updates (updater/monitor). Same narrowing as CodexAcpView's
      // nativeModelServiceState.
      const modelServiceLanguage = bs && bs.settings && bs.settings.language;
      const chatModelServiceState = useMemo(
        () => (bs ? {
          currentSessionModelId: bs.currentSessionModelId,
          activeModelId: bs.activeModelId,
          savedModels: bs.savedModels,
          effectiveModelConfig: bs.effectiveModelConfig,
          activeProvider: bs.activeProvider,
        } : null),
        // eslint-disable-next-line react-hooks/exhaustive-deps -- track only the field references providerLabelFromState consumes, not the whole bs snapshot
        [bs && bs.currentSessionModelId, bs && bs.activeModelId, bs && bs.savedModels, bs && bs.effectiveModelConfig, bs && bs.activeProvider],
      );
      const derivedConversation = useMemo(() => {
        const visibleChatItems = chatItems.filter((item) => !(item.type === 'memory_candidate' && !item.resolved));
        const latestArtIdByPath = {};
        chatItems.forEach((item) => {
          if (item.type === 'artifact_card' && item.path) latestArtIdByPath[item.path] = item.id;
        });
        const latestArtifactIds = new Set(Object.values(latestArtIdByPath));
        // The Set is a fresh reference on every recompute; this additionally derives a value-compared
        // key (a string) for the renderItem stabilization below as a dep: the callback identity stays
        // stable while the set contents are unchanged.
        const latestArtifactIdsKey = Object.values(latestArtIdByPath).sort((left, right) => (
          left < right ? -1 : left > right ? 1 : 0
        )).join('\u0000');
        let lastUserId = null;
        for (let i = chatItems.length - 1; i >= 0; i--) { if (chatItems[i].type === 'user') { lastUserId = chatItems[i].id; break; } }
        // Swarm rework: consecutive spawn-type agent calls aggregate into one
        // count row (annotated with spawnGroup / spawnGroupHidden). Annotation
        // runs once on the projection input; the unified timeline lane reads
        // the same result through the projected items' legacyItem.
        const spawnAnnotatedItems = annotateAgentSpawnGroups(visibleChatItems);
        const conversationProjection = projectDeepSeekConversation({
          chatItems: conversationItemsForMode(spawnAnnotatedItems),
          busy,
          thinking: chatThinking,
          tokens: ctxTokens,
          sessionId: activeSessionId,
          timelineEvents: turnTimeline,
          allowScheduledTaskDraft: isScheduledTaskCreationChat,
          language: modelServiceLanguage,
          modelServiceState: chatModelServiceState,
        });
        // Equivalent to [...turns].reverse().find(turn => turn.status === 'running'):
        // scan backwards for the last running turn, skipping the full reversed copy.
        let activeConversationTurn = null;
        const turns = conversationProjection.turns;
        for (let i = turns.length - 1; i >= 0; i--) {
          if (turns[i].status === 'running') { activeConversationTurn = turns[i]; break; }
        }
        return { latestArtifactIds, latestArtifactIdsKey, lastUserId, conversationProjection, activeConversationTurn };
      }, [chatItems, busy, ctxTokens, isScheduledTaskCreationChat, chatThinking, turnTimeline, activeSessionId, modelServiceLanguage, chatModelServiceState]);
      const { latestArtifactIds, latestArtifactIdsKey, lastUserId, conversationProjection, activeConversationTurn } = derivedConversation;
      // 「从此轮分叉」入口表：turn id → keepTurns（1-based，含当前轮）。
      // 序号口径与 rewindEntriesByTurnId 一致，与 Rust fork_session 的底座
      // user_turn_prompt_indices（Editable 分类）对齐：纯图片 turn 与压缩
      // 摘要头 turn（含会话内压缩的 stamped 载体）不占序号，引擎
      // <context_update> 运行时消息经 runtimeContextUpdatesBefore 并入
      // （forkEntriesByTurnId / turnHasUserText）。turn 进行中（busy）与
      // compaction 进行中（ctxCompactInFlight——空闲会话的手动压缩整个
      // 过程 busy 都是 false，不与 busy 门重叠）整表隐藏：Rust 端忙碌门
      // 拒绝 turn 内分叉；compaction 进行中 Rust 端也显式拒绝（不占 turn
      // 预约，turn-active 探针对它失明，fork 命令另行探
      // is_compaction_in_flight——见 sessions.rs fork_session），整表隐藏
      // 与之一致，入口不以「点击必报错」的形态存在。scheduled 运行会话
      // （Rust 侧拒绝）与 web 车道（命令不在 access-policy，canInvoke 返回
      // false）同样不提供入口。
      const forkSupported = !!(
        activeSessionId
        // 大小写不敏感对齐 Rust is_sched_session_id（eq_ignore_ascii_case）：
        // 大写变体 id 在大小写不敏感文件系统上就是定时会话本体，前端入口
        // 与后端拒绝必须同口径（fork_session 命令本身仍有服务端拒绝兜底）。
        && !activeSessionId.toLowerCase().startsWith('sched-')
        && !ctxCompactInFlight
        && bridge.available
        && canInvoke('fork_session')
      );
      // in-flight 门按会话 id 记（与取消按钮的 cancellingSessionIds 同款）：
      // ChatView 不因切会话重挂载，单槽位会被并发分叉互相清掉——先分叉 A
      // 再分叉 B，A 先落盘时把 B 的标记清空，B 上的再点会绕过前端门撞上
      // Rust 预约拒绝（虚假失败 toast）。
      const [forkBusySessionIds, setForkBusySessionIds] = useState(() => new Set());
      const forkEntries = useMemo(
        () => (forkSupported ? forkEntriesByTurnId(conversationProjection.turns) : null),
        [forkSupported, conversationProjection.turns],
      );
      const handleForkTurn = useCallback(async (turnId, keepTurns) => {
        if (!forkSupported || busy || ctxCompactInFlight) return;
        const sourceSessionId = activeSessionId;
        if (forkBusySessionIds.has(sourceSessionId)) return;
        setForkBusySessionIds(prev => {
          const next = new Set(prev);
          next.add(sourceSessionId);
          return next;
        });
        try {
          const forked = await invokeTauri('fork_session', { sessionId: sourceSessionId, keepTurns });
          // 仅当用户仍停留在源会话且 ChatView 仍挂载时自动切换；分叉落盘的
          // 窗口内用户已切走/切到别的视图则不打断其导航——新分支经
          // session:list_changed 去抖进入侧栏，仍可从列表进入。切换失败不
          // 冒充 forkFailed（分支已落盘、侧栏可见），如实提示切换失败。
          // switchToSession 的失败路径 resolve(false) 而非 reject（桥接层
          // 内部消化后走 reportSessionSwitchFailure），布尔为假且用户仍在源
          // 会话时补专用提示；catch 保留兜底桥接层抛错形态（r7 minor）。
          if (forked && forked.id && chatViewMountedRef.current && activeSessionIdRef.current === sourceSessionId) {
            let switched = true;
            try {
              switched = await bridge.sessions.switchToSession(forked.id);
            } catch (switchError) {
              const switchDetail = String((switchError && switchError.message) || switchError || t.uiConversation.unknownError);
              flashQueuedNotice(sourceSessionId, { text: `${t.uiConversation.forkSwitchFailed}: ${switchDetail}` });
            }
            if (!switched && chatViewMountedRef.current && activeSessionIdRef.current === sourceSessionId) {
              flashQueuedNotice(sourceSessionId, { text: `${t.uiConversation.forkSwitchFailed}: ${t.uiConversation.unknownError}` });
            }
          }
        } catch (err) {
          // rebind 互斥拒绝（REBIND_IN_PROGRESS 等稳定 marker）走既有分类
          // 映射的 trilingual 文案，不把后端英文诊断尾巴原样亮给用户；其余
          // 错误保留原始细节（unknownError 兜底）。
          const classified = classifyRebindError(err, t);
          const detail = classified && classified.kind === 'copy'
            ? classified.message
            : String((err && err.message) || err || t.uiConversation.unknownError);
          flashQueuedNotice(sourceSessionId, { text: `${t.uiConversation.forkFailed}: ${detail}` });
        } finally {
          setForkBusySessionIds(prev => {
            const next = new Set(prev);
            next.delete(sourceSessionId);
            return next;
          });
        }
      }, [forkSupported, forkBusySessionIds, activeSessionId, busy, ctxCompactInFlight, flashQueuedNotice, t]);

      // 工作模式回退（影子 git 快照，门放宽后原生工作模式车道默认开启）：共享
      // 编排 hook（features/conversation，原生 code 车道 CodexAcpView 复用同一套）。
      // 车道门：定时相关会话（sched- 运行/定时创建向导）维持无快照无入口；ACP
      // 会话不经 chat 侧栏（list_sessions 车道过滤），无需在此判断；web 端由
      // useSessionCheckpoints 的 canInvoke 门自然关闭（桌面专属命令）。确认弹窗
      // 用 scopeSelection 变体：工作模式的「是否同时回退工作区文件」选择项默认
      // 勾选（双层回退），取消勾选走 conversation_only=true 仅截断对话。
      const isRewindLane = Boolean(activeSessionId) && !isScheduledTaskCreationChat && !scheduledRunContext;
      const {
        checkpoints: rewindCheckpoints,
        rewindEntries,
        rewindTarget, rewindError, rewinding,
        openRewindDialog, confirmRewind, cancelRewind,
        rewindUndoState, rewindUndoEntry, rewindUndoError, rewindUndoing,
        openRewindUndoDialog, confirmRewindUndo, cancelRewindUndo,
        resetForSessionSwitch: resetRewindForSessionSwitch,
      } = useRewindController({
        sessionId: activeSessionId,
        enabled: isRewindLane,
        turns: conversationProjection.turns,
        busy,
        copy: t.uiCodex,
        invoke: invokeTauri,
        // 回退后按磁盘截断后的会话重注水：bridge 的会话切换内部路径 + 强制盘载
        // （同会话 id 也重新 load_session），notify() 驱动 bs 快照更新与时间线
        // 重投影；归属检查防止在途回退把用户切走后的新会话拉回原会话。布尔合同：
        // 成功 true / 失败 false（不 reject），此处转换为异常交给共享编排的
        // reload 失败路径（错误留弹窗、可重试仅补重载）。
        reload: (sid) => {
          if (!bridge.sessions || typeof bridge.sessions.switchToSessionInternal !== 'function') {
            return Promise.reject(new Error(t.uiCodex.rewindReloadFailed));
          }
          return bridge.sessions
            .switchToSessionInternal(sid, true, 'chat-rewind', { forceDurableLoad: true })
            .then((ok) => {
              if (ok !== true) throw new Error(t.uiCodex.rewindReloadFailed);
            });
        },
        ownsSession: (id) => activeSessionIdRef.current === id,
        // r8 M1：回退在途切走、重载被跳过时失效被跳过会话的缓存 buffer——
        // 否则切回的快速路径直接复用回退前缓存，展示陈旧时间线并续写旧 buffer。
        invalidateSkippedBuffer: (sid) => {
          if (bridge.sessions && typeof bridge.sessions.invalidateSessionBuffer === 'function') {
            bridge.sessions.invalidateSessionBuffer(sid);
          }
        },
        // bs 订阅本身就是重投影驱动（switchToSessionInternal 结束时 notify），
        // 无 codex lane 那样的独立 tick 需要兜底。
        bumpTick: () => {},
        appendNotice: (sid, text) => {
          // 落在当前活动会话的系统提示条（controller 已按 ownsSession 校验）。
          if (bridge.chat && typeof bridge.chat.addSystemItem === 'function') {
            bridge.chat.addSystemItem(text);
          }
        },
      });
      // 回退/撤销弹窗与 UI busy 镜像随会话切换复位：ChatView 不按会话 remount，
      // 不复位的话切换前打开的确认弹窗会对新会话执行旧目标的回退（与 codex
      // 车道 [activeId] 复位同款；in-flight 记账 ref 由 hook 持有，归旧 promise
      // 的 finally 清理）。
      useEffect(() => {
        resetRewindForSessionSwitch();
      }, [activeSessionId, resetRewindForSessionSwitch]);

      // External entries can prefill the composer and focus its end.
      // Template/navigation entries (KnowledgeView "continue in chat",
      // scheduled-task guide, markdown preview, ...) use whole-draft
      // replacement semantics; failure recovery uses append semantics
      // (prefillAppend=true, joined with a newline) — the user may have
      // started the next message during the await and replacement would
      // clobber it (re-review #4: the two consumer classes stay separate;
      // recovery must not leak back into template entries).
      useEffect(() => {
        if (prefill) {
          const merged = (prefillAppend && inputTextRef.current)
            ? inputTextRef.current + '\n' + prefill
            : prefill;
          setInputText(merged);
          setTimeout(() => {
            if (composerRef.current) {
              composerRef.current.focus();
              composerRef.current.setSelectionRange(merged.length, merged.length);
            }
          }, 80);
          if (onPrefillConsumed) onPrefillConsumed();
        }
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: prefill/prefillAppend only when they change; setInputText is a stable callback, adding onPrefillConsumed would retrigger consumption
      }, [prefill, prefillAppend]);

      // 用户向上翻历史时暂停流式自动贴底；回到底部或发送新消息后恢复。
      // transitionConversationScrollState 只回传消费的字段（following/scrollTop/scrollHeight）。
      useEffect(() => {
        const el = scrollRef.current;
        if (!el) return;
        const onScroll = () => {
          const transition = transitionConversationScrollState({
            scrollElement: el,
            following: autoScrollRef.current,
            previousScrollTop: lastScrollTopRef.current,
            previousScrollHeight: lastScrollHeightRef.current,
          });
          lastScrollTopRef.current = transition.scrollTop;
          lastScrollHeightRef.current = transition.scrollHeight;
          autoScrollRef.current = transition.following;
          const shouldShow = !autoScrollRef.current && el.scrollHeight > el.clientHeight + 4;
          setShowScrollBottom(v => v === shouldShow ? v : shouldShow);
        };
        onScroll();
        el.addEventListener('scroll', onScroll, { passive: true });
        return () => el.removeEventListener('scroll', onScroll);
      }, []);

      function scrollChatToBottom() {
        const el = scrollRef.current;
        if (!el) return;
        autoScrollRef.current = true;
        setShowScrollBottom(false);
        // Smooth gliding through a virtualized document mounts and unmounts
        // rows for its whole duration while estimates go stale; jump instead
        // (same decision as the overflowAnchor gate above).
        const virtualized = shouldVirtualizeConversationTurns(conversationProjection.turns.length, scrollRef);
        el.scrollTo({ top: el.scrollHeight, behavior: virtualized ? 'auto' : 'smooth' });
      }

      // Auto-scroll：只在原本贴底时滚内部容器到底（绝不动外层窗口，避免浏览历史时被拉回底部）
      // Mid-turn steer: once the injected user bubble becomes the LAST item, the
      // streaming assistant item keeps growing ABOVE it — keying the follow only
      // on the last item's traits freezes live output visually until the turn
      // ends (length/last-html never change while only the streaming item
      // updates). Follow the last streaming/running item's traits as well.
      let streamingFollowHtml;
      let runningFollowOutputLength;
      for (let followIdx = chatItems.length - 1; followIdx >= 0; followIdx--) {
        const followItem = chatItems[followIdx];
        if (followItem?.streaming && streamingFollowHtml === undefined) {
          streamingFollowHtml = followItem.html;
        }
        if (followItem?.state === 'running' && runningFollowOutputLength === undefined) {
          runningFollowOutputLength = followItem.output?.length;
        }
        if (streamingFollowHtml !== undefined && runningFollowOutputLength !== undefined) break;
      }
      useEffect(() => {
        const el = scrollRef.current;
        if (!el) return;
        const lastItem = chatItems[chatItems.length - 1];
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously reset the back-to-bottom button when there are no messages
        if (!lastItem) { autoScrollRef.current = true; lastUserSnapLengthRef.current = 0; setShowScrollBottom(false); return; }
        // A mid-turn steered bubble parks a user item LAST while the turn's
        // streaming output above it keeps changing the follow traits this
        // effect depends on — the snap for it must fire once per appended
        // item, or every delta would re-force the bottom and overwrite the
        // scroll listener's "user scrolled up" state for the rest of the
        // turn (r13 review M1).
        if (hasRichTextSelection(el)) return;
        if (shouldForceScrollFollow({
          following: autoScrollRef.current,
          lastItemType: lastItem.type,
          itemCount: chatItems.length,
          lastSnapItemCount: lastUserSnapLengthRef.current,
        })) {
          lastUserSnapLengthRef.current = chatItems.length;
          el.scrollTop = el.scrollHeight;
          autoScrollRef.current = true;
          setShowScrollBottom(false);
        } else {
          const shouldShow = el.scrollHeight > el.clientHeight + 4;
          setShowScrollBottom(v => v === shouldShow ? v : shouldShow);
        }
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: narrow dep on the last message's traits; adding the whole chatItems would rescroll on every reference change
      }, [
        chatItems.length,
        // eslint-disable-next-line react-hooks/exhaustive-deps -- the last message's html is an intentionally narrow complex-expression dep
        chatItems[chatItems.length - 1]?.html,
        streamingFollowHtml,
        // eslint-disable-next-line react-hooks/exhaustive-deps -- streaming output length is an intentionally narrow conditional-expression dep
        chatItems[chatItems.length - 1]?.state === 'running'
          ? chatItems[chatItems.length - 1]?.output?.length
          : 0,
        runningFollowOutputLength,
        composerH,
      ]);

      // 切换/加载会话:无条件把新会话滚到最底部(最新消息)并复位 autoScrollRef。
      // 上面的流式 auto-scroll 复用了跨会话持久的 autoScrollRef + 不 remount 的滚动容器,
      // 若切走前在旧会话翻过历史(autoScrollRef=false),切来的新会话会命中 else 分支、停在
      // 残留 scrollTop 半空处。按 activeSessionId 单独滚底,且在流式 effect 之后声明→后跑覆盖它。
      useEffect(() => {
        const el = scrollRef.current;
        autoScrollRef.current = true;
        lastScrollTopRef.current = 0;
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously reset back-to-bottom button state on session switch
        setShowScrollBottom(false);
        if (el) {
          el.scrollTop = el.scrollHeight;
          lastScrollTopRef.current = el.scrollTop;
          lastScrollHeightRef.current = el.scrollHeight;
        }
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: precisely depend on the session id via a complex expression
      }, [bs && bs.activeSessionId]);

      // Session content can finish measuring after the active-session effect runs, especially
      // when an inactive WebView resumes or content-visibility replaces intrinsic estimates.
      // Keep following the bottom across those layout changes, but never override a user who
      // deliberately scrolled up. (Wiring shared via useConversationBottomFollower; the dep
      // pair is ChatView's original effect dep array.)
      useConversationBottomFollower({
        scrollRef,
        contentRef: conversationContentRef,
        autoScrollRef,
        lastScrollTopRef,
        lastScrollHeightRef,
        setShowScrollBottom,
        activeSessionId,
        hasMessages,
      });

      // 安装工具后新建会话 → 本地显示欢迎卡片（不发 LLM query，不浪费 token）。
      // welcomeToolId 是一次性引导态,必须跟随会话身份:只有"装完工具"(justInstalledTool 非
      // null)才显示;其余任何新建对话/切换会话(activeSessionId 变)都清掉,否则残留的工具卡会
      // 顶掉「你好」欢迎语(该 tool 无 welcomeQueries 时 ToolWelcomeCard 渲染 null → 整块空白)。
      // 设置与清空收进同一 effect,按 justInstalledTool 优先,避免多 effect 同帧竞态。
      const [welcomeToolId, setWelcomeToolId] = useState(null);
      // sendChatMessage's useCallback must not depend on welcomeToolId (avoids
      // identity-churn rebuilds); the free-input path consumes the current
      // welcome pack through this ref (review #455 R8-2).
      const welcomeToolIdRef = useRef(null);
      // Round-16 minor 13: in-flight welcome opt-in attempt ({ toolId,
      // promise } | null) shared across concurrent sends — a send arriving
      // during the first enable's await window joins it instead of no-op'ing
      // and later clearing the first send's failure banner.
      const welcomeOptInAttemptRef = useRef(null);
      const welcomeSessionKeyRef = useRef(null);
      // Web 只读判定：多智能体是桌面专属能力（ADR-0006），Web 端只读呈现。
      // modeState.multiAgent 经 get_mode_state 双端同步（开关已持久化）。
      const isMultiAgentReadOnly = !MULTI_AGENT_ENABLED
        && !!(bs && bs.modeState && bs.modeState.multiAgent);
      // Read-only mirror of the swarm mode switch: mood border color of the
      // top-right running overlay (on = purple / off = blue).
      const swarmModeOn = !!(bs && bs.modeState && bs.modeState.multiAgent);
      const artifactsVisible = Boolean(activeSessionId && artifactsOpen);
      const artifactFullscreenPublicationReady = useRightDockOcclusion(
        'artifact-fullscreen',
        artifactsVisible && artifactsFullscreen,
      );
      useEffect(() => {
        if (designAiSessionRef.current && designAiSessionRef.current !== activeSessionId) {
          updateDesignAiState({ text: '', status: 'idle', lastPrompt: '', pendingPath: '', startedAt: 0 });
          designAiStateSnapshot = null;
        }
        designAiSessionRef.current = activeSessionId || null;
      }, [activeSessionId, updateDesignAiState]);
      useEffect(() => {
        if (!artifactsFullscreen) return;
        const saved = designAiStateSnapshot;
        if (!saved || (!saved.text && !saved.lastPrompt && saved.status === 'idle')) return;
        if (!designAiState.text && !designAiState.lastPrompt && designAiState.status === 'idle') {
          // eslint-disable-next-line react-hooks/set-state-in-effect -- mirror the design AI snapshot on window back into local state when fullscreen opens
          setDesignAiState(saved);
        }
      }, [artifactsFullscreen, designAiState.text, designAiState.lastPrompt, designAiState.status]);
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously collapse the artifact panel and exit fullscreen when the session closes
        if (!activeSessionId) setArtifactsOpen(false);
        if (!activeSessionId) setArtifactsFullscreen(false);
      }, [activeSessionId]);
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously exit fullscreen when the artifact panel is not visible
        if (!artifactsVisible) setArtifactsFullscreen(false);
      }, [artifactsVisible]);
      const closeArtifactsPanel = useCallback(() => {
        setArtifactsFullscreen(false);
        setArtifactsOpen(false);
        if (browserDockOpen) {
          void invokeObservedPanelSelection(
            onRightDockPanelSelectionChange,
            ['browser', activeSessionId],
            reportRightDockSelectionFailure,
          );
        }
      }, [activeSessionId, browserDockOpen, onRightDockPanelSelectionChange]);
      // Read-only subagent transcript panel (Codex-style right column, ADR-0006).
      // It is available in every work session, including bare agents in normal chats.
      // null means closed; an empty agentId opens the list. selectionRequestId makes
      // detail -> list -> same parent card a new selection even when agentId is unchanged.
      const [subagentPanel, setSubagentPanel] = useState(null);
      const subagentPanelRequestRef = useRef(0);
      // The aux chat panel's mount state is declared early: the scroll-restore
      // useLayoutEffect below depends on it (opening/closing the panel changes
      // the right dock layout, so the main conversation scroll position must
      // be restored, same as in CodexAcpView).
      const [auxChatPanel, setAuxChatPanel] = useState(null);
      // The panel's real visibility in the dock (same mechanism as
      // CodexAcpView's auxChatDockActive): when another dock panel covers the
      // aux panel the entry pill does not highlight, and clicking it again
      // brings the panel to the front via the openTick bump.
      const [auxChatDockActive, setAuxChatDockActive] = useState(false);
      const auxChatPanelRequestRef = useRef(0);
      // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously close the sub-agent panel on session switch
      useEffect(() => { setSubagentPanel(null); }, [activeSessionId]);
      // When the mount condition drops (sched-/agentic_ session / no active
      // session / bridge or auxChat domain unavailable), the panel unmounts
      // outright and RightDockPanel's onActiveChange has no unmount cleanup,
      // so the highlight would linger; reset it here and let the re-mounted
      // panel report its real visibility again. The conjuncts mirror the
      // entry button and the mount gate exactly (round-26 minor M4).
      useEffect(() => {
        if (auxChatPanel && activeSessionId && !activeSessionId.startsWith('sched-')
          && !activeSessionId.toLowerCase().startsWith('agentic_')
          && bridge.available && bridge.auxChat) return;
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously reset dock highlight when the panel unmounts; one-shot mirror, same pattern as CodexAcpView
        setAuxChatDockActive(false);
      }, [auxChatPanel, activeSessionId]);
      // The panel stays mounted across main-session switches (it rebinds), but
      // the recorded dock-restore target must not: it was captured against the
      // PREVIOUS task's dock context, so applying it to the new task pops a
      // stale panel (the native browser webview included) over whatever the
      // user is on (round-30 D3). The subagent panel gets the same reset by
      // closing outright on the switch.
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- one-shot reset of the restore target on session switch; the subagent panel's close-on-switch is the same mirror
        setAuxChatPanel((current) => (current ? { ...current, restorePanelId: null } : current));
      }, [activeSessionId]);
      const rememberScrollBeforeSubagentPanelChange = useCallback(() => {
        subagentPanelScrollRef.current = captureConversationScrollPosition(
          scrollRef.current,
          autoScrollRef.current,
        );
      }, []);
      const closeSubagentPanel = useCallback(() => {
        const requestId = subagentPanelRequestRef.current + 1;
        subagentPanelRequestRef.current = requestId;
        const requestedSessionId = activeSessionId;
        const restorePanelId = subagentPanel?.restorePanelId || null;
        const publishClose = ({ isCurrent = () => true } = {}) => {
          if (!isSubagentPanelPublicationCurrent({
            transitionCurrent: isCurrent(),
            requestId,
            currentRequestId: subagentPanelRequestRef.current,
            sessionId: requestedSessionId,
            currentSessionId: activeSessionIdRef.current,
          })) return false;
          rememberScrollBeforeSubagentPanelChange();
          setSubagentPanel(null);
          return true;
        };
        if (browserDockOpen && restorePanelId && onRightDockPanelSelectionChange) {
          return invokeObservedPanelSelection(
            onRightDockPanelSelectionChange,
            [restorePanelId, requestedSessionId, publishClose],
            reportRightDockSelectionFailure,
          );
        }
        return publishClose();
      }, [
        activeSessionId,
        browserDockOpen,
        onRightDockPanelSelectionChange,
        rememberScrollBeforeSubagentPanelChange,
        subagentPanel,
      ]);
      useLayoutEffect(() => {
        const snapshot = subagentPanelScrollRef.current;
        if (!snapshot) return;
        subagentPanelScrollRef.current = null;
        const el = scrollRef.current;
        if (!el) return;
        restoreConversationScrollPosition(el, snapshot);
        lastScrollTopRef.current = el.scrollTop;
        lastScrollHeightRef.current = el.scrollHeight;
        if (snapshot.stickToBottom) {
          autoScrollRef.current = true;
          setShowScrollBottom(false);
        }
      }, [subagentPanel, auxChatPanel]);
      useEffect(() => {
        if (typeof window === 'undefined') return;
        const onOpen = (event) => {
          const detail = event && event.detail;
          if (detail?.sessionId && detail.sessionId !== activeSessionId) return;
          const requestedSessionId = activeSessionId;
          if (!requestedSessionId) return;
          const requestId = subagentPanelRequestRef.current + 1;
          subagentPanelRequestRef.current = requestId;
          prefetchChatPanel('subagent');
          const publishOpen = ({ isCurrent = () => true } = {}) => {
            if (!isSubagentPanelPublicationCurrent({
              transitionCurrent: isCurrent(),
              requestId,
              currentRequestId: subagentPanelRequestRef.current,
              sessionId: requestedSessionId,
              currentSessionId: activeSessionIdRef.current,
            })) return false;
            rememberScrollBeforeSubagentPanelChange();
            setSubagentPanel((current) => ({
              agentId: (detail && detail.agentId) || null,
              selectionRequestId: (current?.selectionRequestId || 0) + 1,
              // Re-selecting another agent while this panel is already active
              // must retain the dock that preceded the first open. App has
              // already moved browserPaneSelected away from `browser` by then.
              restorePanelId: current
                ? current.restorePanelId
                : browserDockOpen ? rightDockActivePanelId : null,
            }));
            return true;
          };
          if (onRightDockPanelSelectionChange) {
            void invokeObservedPanelSelection(
              onRightDockPanelSelectionChange,
              ['subagent-transcript', requestedSessionId, publishOpen],
              reportRightDockSelectionFailure,
            );
          } else {
            publishOpen();
          }
        };
        window.addEventListener('pinvou:open-subagent', onOpen);
        return () => {
          subagentPanelRequestRef.current += 1;
          window.removeEventListener('pinvou:open-subagent', onOpen);
        };
      }, [
        activeSessionId,
        browserDockOpen,
        onRightDockPanelSelectionChange,
        rememberScrollBeforeSubagentPanelChange,
        rightDockActivePanelId,
      ]);
      // Aux chat panel (an independent Q&A-only conversation in the right
      // dock, outside the sub-agent system). Unlike subagentPanel: it does
      // **not** close on main-session switch; the new sessionId is passed in
      // to rebind. Before opening/closing, record the main conversation
      // scroll position (subagentPanelScrollRef); the restore useLayoutEffect
      // above replays it uniformly, matching the aux entry behavior in
      // CodexAcpView.
      const openAuxChatPanel = useCallback(() => {
        const requestedSessionId = activeSessionId;
        if (!requestedSessionId) return;
        const requestId = auxChatPanelRequestRef.current + 1;
        auxChatPanelRequestRef.current = requestId;
        prefetchChatPanel('auxChat');
        const publishOpen = ({ isCurrent = () => true } = {}) => {
          if (!isSubagentPanelPublicationCurrent({
            transitionCurrent: isCurrent(),
            requestId,
            currentRequestId: auxChatPanelRequestRef.current,
            sessionId: requestedSessionId,
            currentSessionId: activeSessionIdRef.current,
          })) return false;
          rememberScrollBeforeSubagentPanelChange();
          setAuxChatPanel((current) => ({
            openTick: (current?.openTick || 0) + 1,
            // Remember the dock panel active at first open and jump back to
            // it on close (same pattern as the subagent panel; repeat opens
            // must keep the first record, or the restore target would be
            // overwritten by the panel itself).
            restorePanelId: current
              ? current.restorePanelId
              : browserDockOpen ? rightDockActivePanelId : null,
          }));
          return true;
        };
        if (onRightDockPanelSelectionChange) {
          void invokeObservedPanelSelection(
            onRightDockPanelSelectionChange,
            ['aux-chat', requestedSessionId, publishOpen],
            reportRightDockSelectionFailure,
          );
        } else {
          publishOpen();
        }
      }, [activeSessionId, browserDockOpen, onRightDockPanelSelectionChange, rememberScrollBeforeSubagentPanelChange, rightDockActivePanelId]);
      const closeAuxChatPanel = useCallback(() => {
        const requestId = auxChatPanelRequestRef.current + 1;
        auxChatPanelRequestRef.current = requestId;
        const requestedSessionId = activeSessionId;
        const restorePanelId = auxChatPanel?.restorePanelId || null;
        // Publish with the same currency guard as closeSubagentPanel
        // (round-26 minor M5): the dock restore below is async, so a rapid
        // close→open could settle out of order — the stale close's restore
        // would land after the open's publication and leave the dock on the
        // restore panel with the aux panel mounted but occluded. The
        // requestId/session currency check makes the stale publication inert.
        const publishClose = ({ isCurrent = () => true } = {}) => {
          if (!isSubagentPanelPublicationCurrent({
            transitionCurrent: isCurrent(),
            requestId,
            currentRequestId: auxChatPanelRequestRef.current,
            sessionId: requestedSessionId,
            currentSessionId: activeSessionIdRef.current,
          })) return false;
          rememberScrollBeforeSubagentPanelChange();
          setAuxChatPanel(null);
          return true;
        };
        if (browserDockOpen && restorePanelId && onRightDockPanelSelectionChange) {
          return invokeObservedPanelSelection(
            onRightDockPanelSelectionChange,
            [restorePanelId, requestedSessionId, publishClose],
            reportRightDockSelectionFailure,
          );
        }
        return publishClose();
      }, [activeSessionId, auxChatPanel, browserDockOpen, onRightDockPanelSelectionChange, rememberScrollBeforeSubagentPanelChange]);
      const handlePreviewArtifact = useCallback((artifact) => {
        setActiveArtifactPath(artifact && artifact.path ? artifact.path : null);
        setArtifactDockActivation((value) => value + 1);
      }, []);
      const showArtifactsPreview = useCallback((path) => {
        prefetchChatPanel('artifacts');
        if (path) setActiveArtifactPath(path);
        setArtifactsOpen(true);
        setArtifactDockActivation((value) => value + 1);
        void invokeObservedPanelSelection(
          onRightDockPanelSelectionChange,
          ['artifact-preview', activeSessionId],
          reportRightDockSelectionFailure,
        );
      }, [activeSessionId, onRightDockPanelSelectionChange]);
      const openArtifactsPreview = useCallback(() => {
        showArtifactsPreview(latestArtifact && latestArtifact.path);
      }, [latestArtifact, showArtifactsPreview]);
      useEffect(() => {
        if (typeof window === 'undefined') return;
        const onPresentArtifact = (event) => {
          const detail = event && event.detail;
          if (!detail || detail.sessionId !== activeSessionId || !detail.path) return;
          showArtifactsPreview(detail.path);
        };
        window.addEventListener('pinvou:present-artifact', onPresentArtifact);
        return () => window.removeEventListener('pinvou:present-artifact', onPresentArtifact);
      }, [activeSessionId, showArtifactsPreview]);
      const draftEpoch = bs ? bs.draftEpoch : 0;
      // Round-31 m5 (review #455): the async send-flow guards compare the
      // CURRENT draft epoch at write time; the callback closure would go
      // stale, so mirror the epoch in a ref (same pattern as
      // activeSessionIdRef above).
      // Capability preparation and first-turn materialization can outlive the
      // originating voice composer; the dispatch guard compares the live epoch
      // at await boundaries (a ref, not the render value).
      const draftEpochRef = useRef(draftEpoch);
      draftEpochRef.current = draftEpoch;
      const [sessionRefs, setSessionRefs] = useState([]);
      const [mentionDismissedToken, setMentionDismissedToken] = useState(null);
      const [mentionSelection, setMentionSelection] = useState({ token: null, index: 0 });
      // Latest committed chips for the draft-stash cleanup below (the cleanup
      // runs before the switch-time restore commits, so it must read a ref).
      const sessionRefsRef = useRef([]);
      /** @type {import('react').MutableRefObject<string | null>} */
      const mentionDraftKeyRef = useRef(null);
      // Draft keys with an in-flight send (round-15 B1/m1): the bridge
      // materializes a draft into a real session inside sendChatMessage, so
      // a draft:→session: scope transition while the key is in this set is
      // THE send's own materialization (chips follow the composer text),
      // not plain navigation (chips stay scoped to the draft). Lanes add
      // their draft key at dispatch and remove it when the send settles.
      const mentionPendingDraftSendsRef = useRef(new Set());
      useEffect(() => {
        sessionRefsRef.current = sessionRefs;
      }, [sessionRefs]);
      // 切换 session / 新建草稿会话时读取各自 working set 里的未发送内容。
      // 从设置、工具商店等页面返回时 ChatView 会重新挂载，初始 state 也从
      // 同一份内存草稿恢复。
      /* eslint-disable react-hooks/set-state-in-effect -- deliberate per-session draft restore: this effect restores the composer text and resets mention chips/dismissal/selection on session switch in one batch, not drifting out of sync via render-time derivation */
      useEffect(() => {
        const restored = bridge.available && bridge.chat && bridge.chat.getComposerDraft
          ? bridge.chat.getComposerDraft()
          : ((bs && bs.composerDraft) || '');
        setInputText(restored);
        // Mention chips are part of the per-session draft (same in-memory,
        // per-session lifetime as the composer working set): restore the refs
        // picked in this scope; the effect cleanup stashes the outgoing
        // scope's refs (and the unmounted scope's), so switching away and
        // back never silently wipes them, while refs picked in session A
        // still never leak into session B (the injection block binds to the
        // send context). The menu dismissal/keyboard selection reset on the
        // same scope change.
        const key = activeSessionId ? `session:${activeSessionId}` : `draft:${draftEpoch}`;
        // Draft materialization (draft:N → session:ID) kills the old key
        // forever — epochs are monotonic, nothing will read draft:N again.
        // The composer text moves with the working set, so the chips must
        // follow. Materialization is distinguished from plain navigation by
        // the in-flight send ledger (a send dispatched from draft:N is what
        // makes the bridge materialize it): navigation must NOT carry the
        // draft's chips into the unrelated session (round-15 m1), while
        // materialization must — and because the dispatch already cleared
        // the chips, the cleanup below stashes [] before this migration can
        // carry anything, so the supersession is ALWAYS recorded in the
        // ledger and the send lanes' settle tails resolve their stash key
        // through it (round-15 B1: a failure snapshot taken under draft:N
        // must land under the materialized session key, not a dead key).
        const previousKey = mentionDraftKeyRef.current;
        if (previousKey && previousKey !== key
          && previousKey.startsWith('draft:') && key.startsWith('session:')
          && mentionPendingDraftSendsRef.current.has(previousKey)) {
          // Round-24 MAJOR: when the send closure's unmount-proof recording
          // already took this transition (recorded.target === key), keep ITS
          // carry — it read the draft stash while the mid-await picks were
          // still in it; re-recording here would overwrite them with the
          // post-cleanup empty stash.
          const recorded = materializationCarry(previousKey);
          if (!recorded || recorded.target !== key) {
            const carried = restoreSessionMentionDraft(previousKey);
            // Ownership-separated carry (round-20 zhuowp follow-up): the
            // carried chips live in the ledger entry, NOT in the target's
            // stash — the target's own picks (and their cap slots) stay
            // untouched, and the settle tails are the only consumers.
            recordDraftMaterialization(previousKey, key, carried);
            if (carried.length) stashSessionMentionDraft(previousKey, []);
          }
        }
        mentionDraftKeyRef.current = key;
        setSessionRefs(restoreSessionMentionDraft(key));
        setMentionDismissedToken(null);
        setMentionSelection({ token: null, index: 0 });
        return () => {
          stashSessionMentionDraft(key, sessionRefsRef.current);
        };
      /* eslint-enable react-hooks/set-state-in-effect */
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: restore only on session and draft epoch; adding bs would reread the draft on every backend snapshot change, overwriting in-progress input
      }, [activeSessionId, draftEpoch, setInputText]);
      const handleSelectMentionCandidate = useCallback((candidate) => {
        if (!candidate || !sessionMentionEnabled) return;
        // A rejected pick (duplicate, isolated prefix, or over the cap) stays
        // a no-op: the typed @query is only consumed when the chip lands.
        if (dedupeSessionRefs([...sessionRefs, candidate]).length <= sessionRefs.length) return;
        setSessionRefs(current => dedupeSessionRefs([...current, candidate]));
        setMentionDismissedToken(null);
        setInputText((current) => {
          const trigger = sessionMentionTriggerAt(current);
          return trigger ? current.slice(0, trigger.start) : current;
        });
        window.requestAnimationFrame(() => {
          if (composerRef.current) {
            composerRef.current.focus();
            composerRef.current.selectionStart = composerRef.current.value.length;
            composerRef.current.selectionEnd = composerRef.current.value.length;
          }
        });
      }, [sessionMentionEnabled, sessionRefs, setInputText]);
      const voiceInput = (bs && bs.voiceInput) || { status: 'idle' };
      const voiceMode = normalizeVoiceMode(voiceInput.mode);
      const voiceActive = isVoiceActive(voiceInput);
      const voiceBusy = isVoiceBusy(voiceInput);
      const hasDraftText = inputText.trim().length > 0;
      const hasReadyAttachment = attachments.some(a => a.status === 'ready');
      // With the feature off, unsent chips no longer make the composer sendable (the send path stops injecting the block too).
      const hasSessionRefs = sessionMentionEnabled && sessionRefs.length > 0;
      // Session mention: a trailing @token in the composer drives the candidate
      // panel; after Escape the panel stays closed for the same token (a token
      // change = the user kept typing, so the panel reappears).
      // When the feature is off (§3.3 layer 1) the @ trigger yields no
      // session group / candidates.
      const mentionTrigger = sessionMentionTriggerAt(inputText, sessionMentionEnabled);
      // Round-27 asto m8: the Escape dismissal is sticky per token; once the
      // trigger itself is gone (a send cleared the composer, the text was
      // deleted), retyping the identical @token is a fresh intent — reset the
      // dismissal so the panel reopens instead of flickering closed.
      const mentionTriggerToken = mentionTrigger ? mentionTrigger.token : null;
      /* eslint-disable react-hooks/set-state-in-effect -- deliberate one-shot reset: the dismissal token is per-token sticky and only this effect observes the trigger's disappearance (send cleared the composer / text deleted), so the reset must run when that happens, not drift via render-time derivation */
      useEffect(() => {
        if (mentionTriggerToken === null && mentionDismissedToken !== null) {
          setMentionDismissedToken(null);
        }
      }, [mentionTriggerToken, mentionDismissedToken]);
      /* eslint-enable react-hooks/set-state-in-effect */
      // At the ref cap the panel does not open at all: with candidates forced
      // empty it would render a false "no matching sessions" instead of cap
      // feedback.
      const mentionMenuOpen = !!mentionTrigger && mentionTrigger.token !== mentionDismissedToken &&
        sessionRefs.length < MAX_SESSION_REFS;
      // At the ref cap the panel stays empty: a pick there could only be a
      // silent no-op, so typing @ no longer opens it (the already-maxed chips
      // strip stays the only feedback surface). Memoized (round-16 m6): the
      // scan is O(sessions) and this render body re-runs on every streaming
      // delta — keying on the inputs that actually affect it keeps the
      // closed-panel cost at the trigger check instead of a full scan.
      const mentionSessionSource = (bs && bs.sessions) || [];
      const mentionExcludeKey = `${activeSessionId || ''}|${sessionRefs.map(ref => ref.sessionId).join(',')}`;
      // Key on the PRIMITIVE token/query (round-18 m8): the trigger object
      // is fresh per render, so keying on it defeated the memo whenever a
      // trailing @token existed — exactly the streaming-delta path the memo
      // exists to protect.
      const mentionQueryKey = mentionTrigger ? `${mentionTrigger.token}::${mentionTrigger.query}` : '';
      const mentionCandidates = useMemo(() => (
        sessionRefs.length >= MAX_SESSION_REFS ? [] : filterSessionMentionCandidates(mentionSessionSource, {
          query: mentionTrigger ? mentionTrigger.query : '',
          excludeIds: [activeSessionId, ...sessionRefs.map(ref => ref.sessionId)].filter(Boolean),
          limit: 8,
        })
      // eslint-disable-next-line react-hooks/exhaustive-deps -- the exclude ids are keyed by their string form (a fresh array each render would defeat the memo); the session source is the bridge's structurally-shared snapshot
      ), [mentionQueryKey, mentionSessionSource, mentionExcludeKey, sessionRefs.length]);
      // Keyboard highlight: resets to 0 when the token changes (new trigger / kept typing); purely derived, no effect.
      const mentionIndex = mentionSelection.token === (mentionTrigger && mentionTrigger.token)
        ? Math.min(mentionSelection.index, Math.max(0, mentionCandidates.length - 1))
        : 0;
      const knownSessionMentionIds = useMemo(
        // Archived sessions are still alive and openable (the card jumps to
        // them; the switch does NOT auto-un-archive — that stays a manual
        // sidebar action), so they count as known; only a truly deleted
        // session renders the unavailable state.
        () => new Set(
          [...((bs && bs.sessions) || []), ...((bs && bs.archivedSessions) || [])]
            .map(session => session.id),
        ),
        // eslint-disable-next-line react-hooks/exhaustive-deps -- depends only on the session-list slices of the snapshot (stable references), not on other bs fields
        [bs && bs.sessions, bs && bs.archivedSessions],
      );
      const firstTurnPending = !activeSessionId && chatItems.some(item => (
        item && item.type === 'user' && !!item.deliveryState
      ));
      const canSend = !isMultiAgentReadOnly
        && !firstTurnPending
        && (hasDraftText || hasReadyAttachment || hasSessionRefs);
      const sceneCapabilityPreparing = sceneCapabilityStatus && sceneCapabilityStatus.kind === 'preparing';
      // eslint-disable-next-line sonarjs/cognitive-complexity -- scene-capability preflight and send orchestration are cohesive in a single callback; split refactor tracked separately
      const dispatchChatMessage = useCallback(async (text, voiceMeta, voiceOwner) => {
        if (!bridge.available) return false;
        // Round-29 m8 (review #455): this flow awaits IPC between status
        // writes — a slow welcome enable settling after a session switch
        // must not render its banner (or ready toast) on the wrong
        // session's composer. Capture the session at send start and let
        // only same-session writes through; the switch effect clears the
        // slot outright. Round-31 m5: the key is the FULL session identity
        // (`session:draftEpoch`, the exact key the welcome-card reset
        // builds) — drafts are both `null` for activeSessionId, so a send
        // in flight from draft D1 could otherwise still paint into fresh
        // draft D2 (a new-chat click bumps the epoch while the session id
        // stays null→null).
        const sceneStatusSession = sceneStatusKey(activeSessionIdRef.current, draftEpochRef.current);
        const sceneStatusKeyNow = () =>
          sceneStatusKey(activeSessionIdRef.current, draftEpochRef.current);
        const setSceneStatusForSession = (status) => {
          if (sceneStatusKeyNow() === sceneStatusSession) {
            setSceneCapabilityStatus(status);
          }
        };
        // Both welcome-card send paths (sample-question click / free input)
        // complete the opt-in here (review #455 R8-2; logic extracted into
        // welcome-optin.js for direct testing): failure must not block the
        // send but must stay fail-visible — banner notice + console trace
        // (review #455 R9-M4); the tool's absence is likewise visible in the reply.
        const welcomeOptIn = await runSharedWelcomeOptIn(welcomeOptInAttemptRef, {
          toolId: welcomeToolIdRef.current,
          run: () => consumeWelcomeOptIn({
            getToolId: () => welcomeToolIdRef.current,
            consume: () => {
              welcomeToolIdRef.current = null;
              setWelcomeToolId(null);
            },
            invoke: invokeTauri,
          }),
        });
        if (welcomeOptIn.failed) {
          console.warn("[pinvou3][chat-ui] welcome-card opt-in failed:", welcomeOptIn.error);
        }
        if (welcomeOptIn.blocked && welcomeOptIn.blocked.length) {
          // The welcome pack was explicitly switched off by the user: abort the
          // send with guidance (same contract as the scene blocked path,
          // round-10 Major 2) instead of sending a reply without the tool.
          setSceneStatusForSession({
            kind: 'error',
            text: t.uiChatScenes.switchedOffPacks(welcomeOptIn.blocked.join(', ')),
          });
          return false;
        }
        const outgoing = String(text || '').trim();
        // The mention injection block is a machine contract, not user body
        // text: scene template auto-detection (a startsWith match) and the
        // scene meta embedding run on the stripped body. The block itself is
        // re-prepended onto pinvouPayloadText below, so a scene send keeps
        // the read_session contract at the head of the model payload instead
        // of sandwiching it inside the scene boilerplate.
        const mentionSplit = splitSessionMentionBlock(outgoing);
        const sceneBody = mentionSplit.text.trim();
        const matchedPersonalWorkbenchDraft = findPersonalWorkbenchTemplateDraft(sceneBody);
        const templateId = personalWorkbenchTemplateIdRef.current
          || (matchedPersonalWorkbenchDraft && matchedPersonalWorkbenchDraft.template
            ? matchedPersonalWorkbenchDraft.template.id
            : null);
        const visibleOutgoing = outgoing;
        let meta;
        if (visibleOutgoing || hasReadyAttachment) {
          const scenePrompt = sceneBody || t.uiChatScenes.attachmentPrompt;
          if (visualPosterSceneActive) meta = createVisualPosterMessageMeta(scenePrompt);
          else if (documentWritingSceneActive) meta = createDocumentWritingMessageMeta(scenePrompt);
          else if (personalWorkbenchSceneActive) meta = createPersonalWorkbenchMessageMeta(scenePrompt, templateId);
          else if (dataVisualizationSceneActive) meta = createDataVisualizationMessageMeta(scenePrompt);
          else if (pptDesignSceneActive) meta = createPptDesignMessageMeta(scenePrompt);
          // Same §3.3 layer-2 gate as the other send paths: with the feature
          // off, a hand-pasted byte-valid block in a scene send is plain text —
          // it must not be re-canonicalized onto the payload head (round-9 M1).
          if (sessionMentionEnabled && meta && meta.pinvouPayloadText && mentionSplit.refs.length) {
            meta = {
              ...meta,
              // dedupe + cap: a hand-forged block in history can carry far more
              // refs than the composer allows into a live chip strip.
              pinvouPayloadText: buildSessionMentionBlock(dedupeSessionRefs(mentionSplit.refs)) + meta.pinvouPayloadText,
            };
          }
        }
        // The voice task lane hands its operation id in alongside the text; it
        // must ride on meta or the bridge's submission gate never sees it and
        // a dispatched send can never settle its operation as accepted.
        if (voiceMeta && voiceMeta.voiceOperationId != null) meta = Object.assign({}, meta, voiceMeta);
        const requirements = requiredCapabilitiesForMeta(meta);
        // The scene block resolves its status into a local; the single
        // setSceneCapabilityStatus below combines it with the welcome opt-in
        // result — an earlier welcome-error set would be batched away by any
        // later synchronous set in the same run (round-10 Major 1).
        /** @type {{ kind: string, text: string, toastEpoch: number } | null} */
        let sceneStatus = null;
        let readyAutoClear = false;
        if (requirements) {
          const sceneCopy = t.uiChatScenes[requirements.key];
          if (canPrepareSceneCapabilities({ isWebHost: isWeb, dependencyInstallAvailable: can('dependencyInstall') })) {
            setSceneStatusForSession({ kind: 'preparing', text: sceneCopy.preparing });
            try {
              const prepared = await prepareSceneCapabilities(meta, invokeTauri);
              if (!prepared.ok) {
                // Round-11 m8: the banner carries translated copy only — raw
                // backend/IPC error strings are diagnostics, traced to the
                // console instead of rendered untranslated to the user.
                if (prepared.error) {
                  console.warn('[pinvou3][chat-ui] scene capability prepare failed:', prepared.error);
                }
                // Round-16 minor 13: notApplied (installed but matched no
                // expansion entry) gets its own retry-inviting copy — the
                // missingCapabilities branch would invite a reinstall that
                // cannot help.
                const detail = prepared.blocked && prepared.blocked.length
                  ? t.uiChatScenes.switchedOffPacks(prepared.blocked.join(', '))
                  : (prepared.notApplied && prepared.notApplied.length
                    ? t.uiChatScenes.notAppliedPacks(prepared.notApplied.join(', '))
                    : (prepared.missing && prepared.missing.length
                      ? t.uiChatScenes.missingCapabilities(prepared.missing.join(', '))
                      : ''));
                // Round-13 m2: the welcome card is one-shot — if its opt-in
                // failed, a later resend never re-attempts it, so the welcome
                // failure must win over the scene failure copy here (the
                // scene preflight re-runs and resurfaces on the next send;
                // the welcome failure otherwise never surfaces at all).
                setSceneStatusForSession({
                  kind: 'error',
                  text: welcomeOptIn.failed
                    ? t.uiChat.welcomeOptInFailed
                    : (detail || sceneCopy.failure),
                });
                return false;
              }
              // Post-DenyAll, ready means installed or explicitly opted back
              // in: a pack gated off by default completes its opt-in here and
              // gets the same enabled toast (#455 R5-B3).
              if (prepared.installed || prepared.optedIn) {
                sceneReadyToastEpochRef.current += 1;
                sceneStatus = {
                  kind: 'ready',
                  text: sceneCopy.ready,
                  toastEpoch: sceneReadyToastEpochRef.current,
                };
                readyAutoClear = true;
              }
              // else: leave the local null — nothing to show.
            } catch (error) {
              // Unexpected invoke/transport failure: same rule (m8) — the raw
              // error goes to the console, the banner gets translated copy.
              // Round-13 m2: welcome failure wins here too (same rationale as
              // the prepared-not-ok branch above).
              console.warn('[pinvou3][chat-ui] scene capability prepare raised:', error);
              setSceneStatusForSession({
                kind: 'error',
                text: welcomeOptIn.failed
                  ? t.uiChat.welcomeOptInFailed
                  : sceneCopy.failure,
              });
              return false;
            }
          }
        }
        setSceneStatusForSession(resolveSendCapabilityStatus({
          welcomeFailed: welcomeOptIn.failed,
          welcomeText: t.uiChat.welcomeOptInFailed,
          sceneStatus,
        }));
        if (readyAutoClear) {
          // The session guard inside the timeout keeps this stale closer
          // from clearing a NEWER session's fresh ready toast.
          window.setTimeout(() => setSceneCapabilityStatus((current) => (
            current && current.kind === 'ready' && sceneStatus
              && current.toastEpoch === sceneStatus.toastEpoch
              && sceneStatusKeyNow() === sceneStatusSession
              ? null
              : current
          )), 1800);
        }
        if (!activeSessionId) {
          pendingModeScopeMigrationRef.current = {
            text: visibleOutgoing,
            state: pinvouModeStateRef.current,
          };
        }
        // Capability preparation can outlive the originating voice composer.
        // Do not let the bridge resolve its current active session as our owner.
        if (voiceOwner && ((activeSessionIdRef.current || null) !== voiceOwner.sessionId
          || (!voiceOwner.sessionId && Number(draftEpochRef.current || 0) !== voiceOwner.draftEpoch))) {
          // Mirror the catch path: a refused dispatch must not leave the
          // stale mode-scope migration payload installed for a later session.
          pendingModeScopeMigrationRef.current = null;
          return false;
        }
        let dispatchResult;
        // Round-25 asto MAJOR 1: on the plain (non-scene, non-voice) lane `meta`
        // is still undefined here — the scene branches above are its only
        // assignments and the voice merge never fires with a null operation id
        // — so the bridge's materialization report had nowhere to land and the
        // round-24 closure leg was dead code on the default send path. Always
        // hand the bridge a real out-param object.
        meta = meta || {};
        try {
          dispatchResult = await bridge.chat.sendMessage(visibleOutgoing, meta, voiceOwner);
        } catch (error) {
          pendingModeScopeMigrationRef.current = null;
          throw error;
        } finally {
          // Round-24 MAJOR: the bridge reports a committed draft materialization
          // on the meta object it received (out-param); meta here is built
          // locally, so hand the report back on the caller-owned object the
          // send closure holds — it records the ledger mapping the scope
          // effect would have recorded had the view stayed mounted.
          if (meta.materializedSessionId && voiceMeta) {
            voiceMeta.materializedSessionId = meta.materializedSessionId;
          }
        }
        // sendMessage resolves true only when something was actually
        // dispatched (sent / steered / queued). false marks notice-only early
        // returns (attachments still parsing, remote-turn sync block): nothing
        // was sent and the composer text was not put back, so the caller must
        // restore it — returning false routes the resolve through handleSend's
        // empty-vs-typed restore instead of silently dropping the draft
        // (#406). "restored" marks paths that already returned the text to the
        // composer (first-turn materialization abort, session switch);
        // restoring again would duplicate it. The three-state value is kept
        // as-is: the voice task lane needs to tell "restored" apart from
        // accepted, while ordinary sends treat both as not-false.
        return dispatchResult;
      }, [activeSessionId, dataVisualizationSceneActive, documentWritingSceneActive, hasReadyAttachment, personalWorkbenchSceneActive, pptDesignSceneActive, sessionMentionEnabled, t, visualPosterSceneActive]);

      const sendChatMessage = useCallback(async (text, voiceContext) => {
        const operationId = voiceContext?.operationId
          || (bridge.voice?.getVoiceOperationId
            ? bridge.voice.getVoiceOperationId(activeSessionId || null, 'chat')
            : null);
        if (operationId && bridge.voice?.beginVoiceSubmission) bridge.voice.beginVoiceSubmission(operationId);
        // Caller-owned out-param plus the dispatch-time scope key: the
        // recording below is the unmount-proof leg of the materialization
        // ledger (round-24 MAJOR) — this closure outlives the view.
        const meta = { voiceOperationId: operationId };
        const draftKeyAtDispatch = mentionDraftKeyRef.current;
        try {
          const dispatched = await dispatchChatMessage(text, meta, voiceContext?.draftOwner);
          recordSendMaterialization(draftKeyAtDispatch, meta);
          // Round-25 asto MAJOR 3: "restored" after a COMMITTED materialization
          // (the textful abandonToOwnSession window during the attachment-
          // adoption await) hands the text to the materialized session's
          // buffer — the draft epoch is dead, so the chips must route through
          // the ledger like any real-materialization non-dispatch instead of
          // staying on the restored arm's dead draft key. The meta report
          // distinguishes this from the aborted-materialization "restored"
          // (draft still alive, mapping provisional, must be cleared).
          const accepted = dispatched === 'restored' && meta.materializedSessionId
            ? 'restored-materialized' : dispatched;
          if ([false, 'restored', 'restored-materialized'].includes(accepted) && operationId
            && bridge.voice?.completeVoiceSubmission) {
            bridge.voice.completeVoiceSubmission(operationId, null, false);
          }
          // Preserve "restored"/"restored-materialized": ordinary sends must
          // not restore the text again (the bridge already placed it), while
          // voice task delivery must treat both as not accepted.
          return accepted;
        } catch (error) {
          recordSendMaterialization(draftKeyAtDispatch, meta);
          if (operationId && bridge.voice?.completeVoiceSubmission) {
            bridge.voice.completeVoiceSubmission(operationId, null, false);
          }
          throw error;
        }
      }, [activeSessionId, dispatchChatMessage]);
      // Single-sourced verdict/ledger tail for every send lane (round-19
      // M3): rounds 12-18 fixed this logic four times in four copies — this
      // is the one place the acceptance/failure semantics live now. The
      // lanes keep only their own glue (text restore, voice ownership,
      // registration of the in-flight draft key). The factory is
      // module-scope so the behavioral tests execute the same code.
      const settleSessionRefSend = useMemo(() => makeSettleSessionRefSend({
        mentionDraftKeyRef,
        sessionMentionEnabledRef,
        setSessionRefs,
      }), [setSessionRefs]);
      // Secondary send surfaces (welcome-card queries, plan-card option
      // answers) share the composer's mention semantics: picked refs ride the
      // message as the prepended injection block and are consumed once the
      // send is truly accepted — otherwise refs picked before such a send
      // would go out unreferenced yet stay armed for the next plain composer
      // send (the same bug class the design lane fixed). Never rejects: the
      // bridge surfaces failures itself (notice + restore).
      const sendWithSessionRefs = useCallback((text) => {
        const body = String(text || '');
        const refsAtSend = sessionMentionEnabled ? sessionRefs : [];
        const mentionBlock = refsAtSend.length ? buildSessionMentionBlock(refsAtSend) : '';
        const outgoingText = mentionBlock ? mentionBlock + body : body;
        const draftKeyAtSend = mentionDraftKeyRef.current;
        // Clear at dispatch, not post-await — the same two protections
        // handleSend has (round-12 R4): an unmount mid-send must not let the
        // scope cleanup stash the still-armed refs whose block already went
        // out (they would resurrect onto the next unrelated composer send),
        // and canSend staying true via hasSessionRefs must not re-dispatch
        // the same armed refs as a duplicate queued message.
        if (refsAtSend.length) setSessionRefs([]);
        if (draftKeyAtSend?.startsWith('draft:')) mentionPendingDraftSendsRef.current.add(draftKeyAtSend);
        const settlePendingDraftSend = () => {
          mentionPendingDraftSendsRef.current.delete(draftKeyAtSend);
        };
        // The verdict/ledger tail lives in the shared settle helper
        // (round-19 M3): acceptance consumes exactly the serialized set,
        // failure/"restored" re-scope through the materialization ledger
        // (an aborted materialization also rolls the mid-await carry back
        // into the draft). Never rejects.
        return Promise.resolve(sendChatMessage(outgoingText)).then((accepted) => {
          settleSessionRefSend(refsAtSend, draftKeyAtSend, accepted);
          settlePendingDraftSend();
          return accepted;
        }, (error) => {
          console.warn('[pinvou3][chat-ui] referenced send failed', error);
          settleSessionRefSend(refsAtSend, draftKeyAtSend);
          settlePendingDraftSend();
          return false;
        });
      }, [sessionMentionEnabled, sessionRefs, sendChatMessage, settleSessionRefSend]);
      // ConversationTimeline render-callback stabilization: ConversationTurn is React.memoized, so a
      // per-render callback identity would make every turn fully re-render each time. Callbacks only
      // rebuild identity when their inputs change; the latestArtifactIds Set is a fresh reference on
      // every projection recompute, so the dep is the value-stable latestArtifactIdsKey and the latest
      // set is read through a ref at render time (the callback only runs during actual rendering, by
      // which point the ref already points at the committed projection result).
      const latestArtifactIdsRef = useRef(latestArtifactIds);
      latestArtifactIdsRef.current = latestArtifactIds;
      // Detached windows intentionally own one view and pass no switcher —
      // a null onOpenSessionMention renders the cards' non-interactive state
      // instead of an announced button that does nothing (round-14 minor 2).
      const handleTimelineRenderUser = useCallback((item) => (
        <ChatBubble
          item={item}
          sessionId={activeSessionId}
          theme={theme}
          t={t}
          editable={!busy && !isMultiAgentReadOnly && item.id === lastUserId}
          conversationVariant="unified"
          onOpenSessionMention={onSwitchSession ? handleOpenMentionSession : null}
          knownSessionMentionIds={knownSessionMentionIds}
          sessionMentionDisabled={!sessionMentionEnabled}
        />
      ), [activeSessionId, busy, handleOpenMentionSession, isMultiAgentReadOnly, knownSessionMentionIds, lastUserId, onSwitchSession, sessionMentionEnabled, t, theme]);
      const handleTimelineRenderItem = useCallback((item) => {
        // reasoning items are handled by ConversationTimeline's ReasoningItem and must not be handed to
        // the legacy ChatBubble; the latter does not know the type and would return null, silently
        // swallowing real-time thinking the backend already delivered.
        if (item.type === 'reasoning') return;
        if (!item.legacyItem) return;
        return (
          <ChatBubble
            item={item.legacyItem}
            sessionId={activeSessionId}
            theme={theme}
            t={t}
            onPrefill={setInputText}
            onSend={sendWithSessionRefs}
            onOpenEditor={onOpenEditor}
            onPlanStuckGo={handlePlanStuckGo}
            isLatestArtifact={latestArtifactIdsRef.current.has(item.legacyItem.id)}
            allowScheduledTaskDraft={isScheduledTaskCreationChat} showAssistantActions={false}
          />
        );
      // eslint-disable-next-line react-hooks/exhaustive-deps -- latestArtifactIdsKey is an intentional extra dep: a content-keyed proxy for the artifact-id Set (read fresh via latestArtifactIdsRef) so the callback identity only changes when the set contents change
      }, [activeSessionId, isScheduledTaskCreationChat, latestArtifactIdsKey, onOpenEditor, sendWithSessionRefs, setInputText, t, theme, handlePlanStuckGo]);
      const handleTimelineRenderToolItem = useCallback((item) => (item.legacyItem
        && !isSearchTool(item.tool)
        && !isFetchTool(item.tool)
        ? <ToolCard
            item={item.legacyItem}
            sessionId={activeSessionId}
            t={t}
            variant="timeline"
          />
        : undefined), [activeSessionId, t]);
      const retryLastTurn = useCallback((turn) => {
        // Regenerate: re-send the last user turn verbatim. The timeline only
        // hands us the newest turn; skip while a reply is streaming.
        if (!busy && turn && turn.userText && bridge.available) {
          bridge.interaction.editLastTurn(turn.userText);
        }
      }, [busy]);
      const timelineAssistantAvatar = useMemo(() => (
        <div className="mt-1 flex h-7 w-7 shrink-0 items-center justify-center">
          <PinvouLogo className="h-5 w-5" title={chatViewCopy.agentName} />
        </div>
      ), [chatViewCopy.agentName]);
      const handleDesignAiSubmit = useCallback((text) => {
        const raw = String(text || '').trim();
        if (!raw) return;
        const elementLabel = selectedDesignElement
          // eslint-disable-next-line sonarjs/no-nested-template-literals -- inline-concatenate the first class-name segment, equivalent to extracting a local variable; keeps the existing structure
          ? `${selectedDesignElement.tagName || chatViewCopy.designElementFallback}${selectedDesignElement.className ? `.${String(selectedDesignElement.className).trim().split(/\s+/)[0]}` : ''}`
          : '';
        const scopedText = selectedDesignElement
          ? chatViewCopy.designAdjustSelected(elementLabel || chatViewCopy.designElementFallback, raw)
          : raw;
        // The design lane IS the secondary sender (round-19 M3): its former
        // hand-maintained copy of the dispatch/settle tail differed from
        // sendWithSessionRefs only in a variable name, an await, and a warn
        // tag — every fix wave had to be applied twice and drifted once.
        // Delegating keeps one source; failures inside the sender never
        // reject (its rejection arm resolves false).
        void sendWithSessionRefs(scopedText);
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: chatViewCopy only participates in copy concatenation; adding it would just rebuild the callback frequently
      }, [selectedDesignElement, sendWithSessionRefs]);
      const primaryVoiceDisabled = !bridge.available || voiceBusy;
      const voiceAsrSetup = (bs && bs.voiceAsrSetup) || { open: false };
      const voiceAsrSetupPublicationReady = useRightDockOcclusion(
        'voice-asr-setup',
        !!voiceAsrSetup.open && canInstallLocalAsr
      );
      const voiceAsrBusy = !!(voiceAsrSetup.installing || voiceAsrSetup.cancelling);
      const voiceAsrProgress = voiceAsrSetup.progress || {};
      const voiceInputRef = useRef(voiceInput);
      voiceInputRef.current = voiceInput;
      // Mounted-state ref: after unmount/view switch, reject in-flight ASR/LLM callbacks from
      // writing back (the hook's isStillActive defense line).
      const composerMountedRef = useRef(true);
      useEffect(() => {
        composerMountedRef.current = true;
        return () => { composerMountedRef.current = false; };
      }, []);
      // Return focus to the composer input after recording ends / writeback completes
      // (leaving any of the four active states).
      const voiceWasActiveRef = useRef(false);
      useEffect(() => {
        const wasActive = voiceWasActiveRef.current;
        voiceWasActiveRef.current = voiceActive;
        if (wasActive && !voiceActive && composerRef.current) {
          composerRef.current.focus();
        }
      }, [voiceActive]);
      useEffect(() => () => {
        if (voiceAsrReadyNoticeTimerRef.current) window.clearTimeout(voiceAsrReadyNoticeTimerRef.current);
        if (voiceIntroResolveRef.current) {
          voiceIntroResolveRef.current(false);
          voiceIntroResolveRef.current = null;
        }
        const voice = voiceInputRef.current;
        if (voice && isVoiceActive(voice) && bridge.available) {
          bridge.voice.cancelVoiceInput();
        }
      }, []);
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- close the install popover whenever the busy state clears; mirrors main's dialog dismiss pattern
        if (!voiceAsrBusy) setVoiceAsrPopoverOpen(false);
      }, [voiceAsrBusy]);
      // Outside-click close for the ASR progress popover is handled inside VoiceComposerButton
      // via useOutsidePointerClose (passed in via onCloseAsrPopover); the view no longer
      // attaches duplicate listeners.
      useEffect(() => {
        const sessionKey = sceneStatusKey(activeSessionId, draftEpoch);
        if (justInstalledTool) {
          // eslint-disable-next-line react-hooks/set-state-in-effect -- one-shot apply of the welcome-card state after tool install
          setWelcomeToolId(justInstalledTool);
          welcomeToolIdRef.current = justInstalledTool;
          welcomeSessionKeyRef.current = sessionKey;
          if (setJustInstalledTool) setJustInstalledTool(null);
        } else if (welcomeSessionKeyRef.current && welcomeSessionKeyRef.current !== sessionKey) {
          setWelcomeToolId(null);
          welcomeToolIdRef.current = null;
          welcomeSessionKeyRef.current = null;
          // Round-2 review: drop any in-flight opt-in attempt slot from the
          // previous session — a send in a new card-less session must never
          // join it (it would inherit the previous pack's failure banner).
          welcomeOptInAttemptRef.current = null;
        }
        // justInstalledTool stays in the deps (a one-shot directive; parent
        // rerenders do not retrigger: the effect clears it immediately via
        // setJustInstalledTool(null), and re-entry takes the else branch, which
        // only clears the card on session-key change). Deps: activeSessionId
        // (session switch) + draftEpoch (incremented per "New chat" click) — the
        // latter forces re-evaluation even when "New chat" is clicked again
        // while already in draft state (activeSessionId stays null→null);
        // otherwise a leftover tool card would displace the "Hello" greeting.
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: setJustInstalledTool is a parent one-shot directive callback; adding it would retrigger clearing on parent rerenders
      }, [justInstalledTool, activeSessionId, draftEpoch]);

      // Round-29 m8 + round-30 m8 (review #455): clear the per-send
      // scene-capability banner/toast on session switch AND on "New chat"
      // while already in draft (draftEpoch increments on the click while
      // activeSessionId stays null→null — the exact case the welcome-card
      // reset above documents), so a settled banner never bleeds into the
      // next conversation or the fresh draft. Async writers are additionally
      // suppressed by their send-start session guard inside sendChatMessage
      // (a slow welcome enable settling after the switch would otherwise
      // re-render here).
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously clear the per-send banner/toast when the session or draft epoch changes (same reset family as the design-element and back-to-bottom resets)
        setSceneCapabilityStatus(null);
      }, [activeSessionId, draftEpoch]);


      // chip 显示当前会话绑定的模型:切会话/草稿时刷新 currentSessionModelId
      useEffect(() => {
        if (bridge.available) bridge.models.loadSessionModel(activeSessionId);
      }, [activeSessionId]);

      // Workspace binding indicator for the active session: bound sessions match
      // the code mode safety posture and show a read-only chip beside the
      // composer. Queried through the bridge's sessions domain
      // (method-existence guard; the Web
      // stub returns null), cached per session; query failure/unbound → hidden.
      const [sessionWorkspaceBinding, setSessionWorkspaceBinding] = useState(null);
      const workspaceBindingCacheRef = useRef({});
      // Generation counter for the binding queries. Bumped on every cache wipe
      // (rebind invalidation) so an in-flight query that was issued before the
      // wipe cannot write its pre-rebind value back into the cache (review
      // #464 round-5 item 6, extended to resolveBindingForGate below).
      const workspaceBindingEpochRef = useRef(0);
      // Which session the live `sessionWorkspaceBinding` state belongs to. The
      // chip keeps its value across a same-session revalidation instead of
      // flipping through null (review #464 round-6 finding 8c).
      const bindingSidRef = useRef(null);
      // A folder rebind moves session bindings behind the cache's back; the
      // sessions-list refresh that follows (session:list_changed) is the
      // signal. Drop cached bindings then, so the chip and the YOLO gate
      // re-resolve instead of showing the pre-rebind directory (#464 r3 m9).
      const bindingCacheSessionsRef = useRef(null);
      const sessionsForBindingCache = bs && bs.sessions;
      useEffect(() => {
        if (bindingCacheSessionsRef.current !== sessionsForBindingCache) {
          bindingCacheSessionsRef.current = sessionsForBindingCache;
          workspaceBindingCacheRef.current = {};
          workspaceBindingEpochRef.current += 1;
        }
        if (!activeSessionId || !bridge.available || !bridge.sessions
          || typeof bridge.sessions.getSessionWorkspaceBinding !== 'function') {
          bindingSidRef.current = null;
          // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously clear the binding chip when leaving a bound session
          setSessionWorkspaceBinding(null);
          return;
        }
        const sid = activeSessionId;
        if (Object.prototype.hasOwnProperty.call(workspaceBindingCacheRef.current, sid)) {
          bindingSidRef.current = sid;
          setSessionWorkspaceBinding(workspaceBindingCacheRef.current[sid]);
          return;
        }
        // Clear synchronously only when the session actually changed: keeping
        // the old value across a session switch would briefly show the previous
        // session's directory and make the YOLO gate misjudge with a stale
        // binding. A same-session revalidation (every sessions-slice change,
        // including every chat:done) keeps the previous value until the fresh
        // query lands instead of flickering through null (review #464 round-6
        // finding 8c).
        if (bindingSidRef.current !== sid) {
          bindingSidRef.current = sid;
          setSessionWorkspaceBinding(null);
        }
        let cancelled = false;
        const epoch = workspaceBindingEpochRef.current;
        // The generation is captured separately from `cancelled`: the cleanup
        // runs per effect pass (a session switch), while a cache wipe can land
        // between a query's start and its resolution within the same pass.
        const cacheStillValid = () => workspaceBindingEpochRef.current === epoch;
        bridge.sessions.getSessionWorkspaceBinding(sid)
          .then(binding => {
            const normalized = binding || null;
            // Guard the cache write too, not just the setState: a query issued
            // just before a rebind may resolve after the invalidation wipe and
            // would otherwise re-cache the pre-rebind value (review #464
            // round-5 item 6).
            if (!cancelled && cacheStillValid()) {
              workspaceBindingCacheRef.current[sid] = normalized;
              setSessionWorkspaceBinding(normalized);
            }
          })
          // Treat query failure (e.g. old backend without the command) as unbound; never misreport.
          .catch(() => { if (!cancelled) setSessionWorkspaceBinding(null); });
        return () => { cancelled = true; };
      }, [activeSessionId, sessionsForBindingCache]);

      // One-time YOLO confirmation gate for the first switch of a session/draft
      // with a bound workspace (matching code mode): confirming writes the global
      // flag and continues the switch (for a draft, exitPlanToYolo stages the mode
      // choice); cancelling stays in Plan. Unbound drafts are gated too since
      // round-7: the lane default applies to every future session, so entering
      // full-auto there goes through the same card.
      const [pendingChatYoloSwitch, setPendingChatYoloSwitch] = useState(false);
      const [chatYoloConfirmBusy, setChatYoloConfirmBusy] = useState(false);
      // Round-9: the state flag commits one render late — the ref latch
      // (consumed in confirmChatYoloSwitch) closes the same-tick double click.
      const chatYoloConfirmBusyRef = useRef(false);
      const [chatYoloConfirmError, setChatYoloConfirmError] = useState('');
      // Target session captured when the confirm card opens: if the user switches
      // away during the confirm round-trip, exitPlanToYolo must not act on the new
      // active session.
      const pendingChatYoloSwitchSidRef = useRef(null);
      // Action to continue after the confirmation: the mode-chip switch or a
      // plan-stuck card's Go. Both must pass the same one-time YOLO gate —
      // the Go path used to call the bridge's no-arg exitPlanToYolo and
      // flipped a bound session without any card (#445 R9 MAJOR 1). Callers
      // pass their action to the gate explicitly and the gate assigns it
      // unconditionally: the old preset-then-conditional-fill shape raced a
      // gen-matched in-flight confirm — its success path nulls the ref
      // between the caller's preset and the gate's `if (!ref.current)` fill,
      // so the fill armed the NEW dialog with the bare default
      // `{ kind: 'modeChip' }` (no `via`) and that dialog's confirm fell into
      // the exitPlanToYolo branch instead of its pinned origin.
      const pendingChatYoloActionRef = useRef(null);
      // Dialog generation for the one-time confirm: bumped every time the
      // refs are (re)assigned or invalidated — gate open, cancel, and the
      // session-switch effect. An in-flight confirm captures the generation
      // before its await and discards its outcome on mismatch, so a save
      // round-trip can never consume a NEWER dialog's not-yet-confirmed
      // action (round-8 R8-1: the post-await ref re-read used to let
      // session A's confirmation dispatch session B's captured action).
      const pendingChatYoloDialogGenRef = useRef(0);
      // Binding resolution at switch time cannot rely on async state: while a query
      // is in flight a click would see null and skip the gate. Resolve synchronously
      // before the verdict (cache → bridge query) so clicks made while waiting still
      // get the authoritative binding. The sid argument is captured at click time;
      // after every await it must be compared against activeSessionIdRef.current
      // (latest rendered value) — the closure's activeSessionId is a render-time
      // constant whose self-comparison is always true, leaving a fail-open bypass
      // from unbound A to bound B.
      async function resolveBindingForGate(sid) {
        if (!sid) return null;
        // Web has no binding backend (the bridge stubs the query with null =
        // unbound), so a web session that IS bound would silently skip the
        // one-time YOLO gate. Fail closed for the GATE decision with the
        // unknown-binding sentinel (treated as bound); the chip state stays
        // untouched — web has no directory to display (round-8 should-fix 11).
        if (isWeb) return CHAT_YOLO_GATE_UNKNOWN_BINDING;
        if (sid === activeSessionIdRef.current && sessionWorkspaceBinding !== null) return sessionWorkspaceBinding;
        if (Object.prototype.hasOwnProperty.call(workspaceBindingCacheRef.current, sid)) {
          return workspaceBindingCacheRef.current[sid];
        }
        if (bridge.available && bridge.sessions && typeof bridge.sessions.getSessionWorkspaceBinding === 'function') {
          const epoch = workspaceBindingEpochRef.current;
          try {
            const binding = await bridge.sessions.getSessionWorkspaceBinding(sid);
            const normalized = binding || null;
            // The resolved value is what the gate adjudicates on, so it is
            // returned as-is; the gate itself fails closed, so a query issued
            // before a rebind can only over-protect. Both derived writes —
            // cache AND chip state — are epoch-guarded: sid-keying alone is
            // not enough, because a query issued just before a rebind can
            // resolve after the invalidation wipe and would then re-poison the
            // cache (every later reader) and overwrite the fresh chip (until
            // the next sessions-slice change) with the pre-rebind directory
            // (review #464 round-6 finding 8a; round-7 should-fix extends the
            // guard to the state write, correcting this comment's earlier
            // "always safe" claim about it).
            if (workspaceBindingEpochRef.current === epoch) {
              workspaceBindingCacheRef.current[sid] = normalized;
              if (sid === activeSessionIdRef.current) {
                bindingSidRef.current = sid;
                setSessionWorkspaceBinding(normalized);
              }
            }
            return normalized;
          } catch {
            // Transient query failure (the old backend's unknown-command error is already
            // mapped to null = unbound at the bridge layer, so it never reaches here):
            // default bound sessions to Plan and fail closed by asking once too often
            // rather than silently skipping a bound session. Return the non-null
            // sentinel meaning "treat unknown as bound"; skip the cache so the next
            // click retries.
            return CHAT_YOLO_GATE_UNKNOWN_BINDING;
          }
        }
        return null;
      }
      // Adjudicate the one-time YOLO gate for a click on `gateSid`.
      // `action` is the caller's continue-action (mode-chip origin, draft
      // lane default, or a plan-stuck card's Go), assigned to
      // pendingChatYoloActionRef unconditionally when the card opens — the
      // explicit parameter closes the preset/default-fill race documented on
      // the ref above. The draft route is expressed via `action.via ===
      // 'draftMode'` and extends the gate to the unbound draft: the lane
      // default applies to every future session, so entering full-auto there
      // must not skip the one-time confirmation (codex switchNativeMode
      // parity). Returns true when the
      // caller may proceed with its final action now (unbound, already
      // confirmed, or bridge without prefs support); false when the
      // confirmation card was opened (or the click went stale mid-await and
      // the action must be abandoned).
      async function chatYoloGateAllows(gateSid, action) {
        // Round-7 review P2: the gate is a YOLO-entry gate, not a
        // workspace-binding gate — an unbound materialized session is exactly
        // the population that can flip to full-auto without a second look,
        // and the codex lane already gates every Yolo entry. The binding
        // query stays (it refreshes the chip cache); the adjudication no
        // longer keys on it. Prefs still decide (needsYoloConfirmation is
        // false once yolo_confirmed is recorded), so this only widens who
        // gets asked, never bypasses anyone.
        // Capture the lifecycle generation BEFORE the first await (zhuowp
        // round-4 P2, native parity): the session-switch effect bumps it on
        // EVERY session change, so an A→B→A round trip leaves the captured
        // generation stale even though gateSid matches again — the sid-only
        // check would let the invalidated Auto→YOLO action dispatch.
        const genAtGate = pendingChatYoloDialogGenRef.current;
        await resolveBindingForGate(gateSid);
        // If the user switched away during the query round-trip, the
        // adjudication belongs to the session captured at click time — the
        // action must be abandoned. The generation must be unchanged too:
        // A→B→A re-matches the sid while the switch effect has already
        // discarded the click's lifecycle.
        if (gateSid !== activeSessionIdRef.current || pendingChatYoloDialogGenRef.current !== genAtGate) return false;
        if (typeof bridge.interaction.getCodePermissionPrefs === 'function') {
          const prefs = await bridge.interaction.getCodePermissionPrefs();
          // Re-check after the second await as well.
          if (gateSid !== activeSessionIdRef.current || pendingChatYoloDialogGenRef.current !== genAtGate) return false;
          if (needsYoloConfirmation(prefs)) {
            // A newly opened dialog owns the shared refs: bump the generation
            // so any confirm still awaiting its save round-trip discards.
            pendingChatYoloDialogGenRef.current += 1;
            pendingChatYoloSwitchSidRef.current = gateSid;
            // Unconditional: the action arrives as an explicit parameter (race note on the ref above).
            pendingChatYoloActionRef.current = action;
            setPendingChatYoloSwitch(true);
            return false;
          }
        }
        return true;
      }
      // Recents channel (§9.9 folder-channel parity): picking a recent
      // directory is the same explicit folder choice as the picker's browse
      // channel, so it goes through the same ensure (anchor reuse /
      // materialize) and stages the anchored project id — without it the
      // session has no tier-1 assignment and tier-2 nested grouping adopts it
      // into a broader project whose root covers the folder (e.g. a
      // Desktop-rooted project), the "group only on an exact primary-root
      // match" regression.
      async function handleSelectRecentWorkspace(path) {
        if (!path) { bridge.sessions.setDraftWorkspace(null); return; }
        if (bridge.projects && typeof bridge.projects.ensureFolderProjects === 'function') {
          let interpreted;
          try {
            interpreted = interpretFolderEnsureOutcomes(await bridge.projects.ensureFolderProjects([path]));
          } catch (error) {
            // IPC-level failure: same promise as the browse channel — the
            // conversation still starts at the picked folder, as a plain one.
            console.warn('ensure folder project failed', error);
            if (bridge.sessions.setDraftWorkspace(path) === false) {
              // The staging no-op rides an IPC failure; keep the original as
              // the cause instead of discarding it (preserve-caught-error).
              throw new Error(t.uiProjects.opFailed, { cause: error });
            }
            return;
          }
          if (!interpreted.materialized && interpreted.failed) {
            // A backend refusal (nesting conflict etc.) is not the exclusion
            // list: staging a plain folder would let tier-2 adopt it into a
            // broader project. Surface the failure (selector pickError) and
            // do not stage.
            throw new Error(t.uiProjects.opFailed);
          }
          // Excluded folders (no outcome) stage plain with projectId null.
          // The boolean return is honored on every staging site (review #484
          // round-10 m12): false = an active session owns the composer and
          // nothing was staged — surfacing beats a silently ignored pick.
          if (bridge.sessions.setDraftWorkspace(path, { projectId: interpreted.projectId, workspaceRoots: [path] }) === false) {
            throw new Error(t.uiProjects.opFailed);
          }
          return;
        }
        if (bridge.sessions.setDraftWorkspace(path) === false) {
          throw new Error(t.uiProjects.opFailed);
        }
      }
      // Grant-notice mode for the chat lane's workspace surfaces (review #484
      // round-11 M6): the notice must describe the posture the draft takes
      // ONCE the pick binds it — the bridge resolves a bound draft to the
      // code lane's default (fallback plan), matching the composer chip that
      // flips to exactly that mode when the pick lands. The snapshot still
      // shows the unbound draft's mode at notice time. Older hosts without
      // the query keep the previous snapshot read.
      // round-47 M5: the resolver body lives in features/chat/bound-draft-mode.js
      // (shared with main.jsx's chatLaneGrantMode) — one body, no drift twin.
      const boundDraftNoticeMode = () => boundDraftNoticeModeOf(bridge, bs);
      async function handleModeChipSwitch(target, { isPlan } = {}) {
        if (!bridge.available || !bridge.interaction) return;
        if (target === 'plan' && !isPlan) {
          await bridge.interaction.setPlanModeNext();
          return;
        }
        // Draft state (no materialized session): all three modes must land on the
        // lane's global default (setDraftMode accepts plan/yolo/auto) — never
        // silently swallowed: setSessionMode is a pure no-op without a sid
        // (round-2 M1), and setPlanModeNext/exitPlanToYolo's draft fallback is
        // already setDraftMode; an unbound draft's Yolo click passes the one-time
        // confirmation gate too (the codex lane's needsYoloConfirmation covers drafts; both lanes share the contract).
        if (!activeSessionId) {
          if (target !== 'auto' && target !== 'yolo') return;
          // Web drafts likewise never land Auto (review 5812242993): the materialization
          // surface below blocks Auto on the web, and letting a draft through would write
          // the lane global default to auto — every future unbound session would materialize
          // into Auto behind the web send gate (autoRowDisabled already grays the menu row in
          // both states; this guards non-menu entries). The escape hatch remains Auto→Yolo (draft-reachable).
          if (target === 'auto' && isWeb) return;
          // Pass the draft dispatch explicitly: if the gate opens its card,
          // the confirm lands setDraftMode('yolo') (the lane default), not a
          // session command that would no-op without a sid.
          if (target === 'yolo' && !(await chatYoloGateAllows(null, { kind: 'modeChip', via: 'draftMode' }))) return;
          await bridge.interaction.setDraftMode(target);
          return;
        }
        // Auto (tri-mode per-action approval mode): no one-time confirmation gate — the
        // gate only applies to yolo. The target session is captured at entry: switching
        // away during the await still switches the originating session's mode. Approval
        // cards cannot be decided in a browser on the web face (decide_approval's protocol
        // allowlist entry is forward-compat registration, not exported by the web bridge facade — round-8 L6-F1); admitting Auto would pin the session behind the web send gate
        // (webAutoSendBlocked); the Auto→Yolo escape uses the same command below, web-reachable.
        if (target === 'auto') {
          if (isWeb || typeof bridge.interaction.setSessionMode !== 'function') return;
          await bridge.interaction.setSessionMode(activeSessionId, 'auto');
          return;
        }
        if (target !== 'yolo') return;
        // The Yolo confirmation gate applies to Auto → Yolo too (v3.5 fix: in the old
        // two-mode era the `!isPlan` early return was dead code; tri-mode made it a reachable
        // swallow point — Yolo from Auto was a silent no-op, returning to full autopilot required
        // the Plan detour). Yolo→Yolo is already intercepted by the chip's target === activeMode early return.
        const gateSid = activeSessionId;
        // Post-await re-checks live inside chatYoloGateAllows: the
        // adjudication is for the session captured at click time, and the
        // final action must not follow a switch-away.
        if (gateSid !== activeSessionIdRef.current) return;
        // Pass the dispatch origin explicitly: if the gate opens its card, the
        // confirm must dispatch the SAME command family this click came from
        // (Plan→Yolo exits the plan via exit_plan_to_yolo, Auto→Yolo goes
        // through set_session_mode) instead of a fixed command — the two
        // commands are equivalent today, and pinning the origin keeps them
        // from drifting apart silently.
        if (!(await chatYoloGateAllows(gateSid, { kind: 'modeChip', via: isPlan ? 'exitPlanToYolo' : 'sessionMode' }))) return;
        // The final action targets the adjudicated sid explicitly: the ref
        // re-checks only cover this component's awaits, while the bridge's
        // no-arg exitPlanToYolo reads live-active at call time — a
        // render-phase mirror can lag the bridge store by one flush, so the
        // adjudicated session must reach the command as a parameter.
        if (isPlan) {
          // Plan return: the semantic command exit_plan_to_yolo (takes effect immediately).
          await bridge.interaction.exitPlanToYolo(gateSid);
        } else if (typeof bridge.interaction.setSessionMode === 'function') {
          // Auto → Yolo: unified set_session_mode (the backend's same hot-sync + broadcast sequence).
          await bridge.interaction.setSessionMode(gateSid, 'yolo');
        }
      }
      // Per-session "ask on guardrail hit" toggle (tri-mode): optimistic flip +
      // failure rollback both live in the bridge (interaction.setAskOnGuardrail, the
      // setMultiAgentMode pattern); this only forwards; the bridge captures sid as live-active at entry.
      async function handleToggleAskOnGuardrail(enabled) {
        if (!bridge.available || !bridge.interaction) return;
        if (typeof bridge.interaction.setAskOnGuardrail !== 'function') return;
        await bridge.interaction.setAskOnGuardrail(activeSessionId, enabled);
      }
      // The plan-stuck card's Go reaches Yolo too, so it passes the same
      // one-time gate and threads the card's session id into the bridge
      // (the bridge's no-arg form reads live-active, which is both a
      // gate bypass for a bound session and the stale-active defect).
      async function handlePlanStuckGo(itemId, targetMode) {
        if (!bridge.available || !bridge.interaction) return;
        // Continue in Auto (tri-mode): skips the Yolo confirmation gate (the gate only
        // applies to yolo), via planStuckGoAuto — the same follow-up instruction, targeting Auto instead of Yolo.
        const goAuto = targetMode === 'auto' && typeof bridge.interaction.planStuckGoAuto === 'function';
        const gateSid = activeSessionId;
        if (!gateSid) {
          if (goAuto) { await bridge.interaction.planStuckGoAuto(itemId); return; }
          await bridge.interaction.planStuckGo(itemId);
          return;
        }
        if (gateSid !== activeSessionIdRef.current) return;
        if (goAuto) { await bridge.interaction.planStuckGoAuto(itemId, gateSid); return; }
        if (!(await chatYoloGateAllows(gateSid, { kind: 'planStuckGo', itemId }))) return;
        await bridge.interaction.planStuckGo(itemId, gateSid);
      }
      async function confirmChatYoloSwitch() {
        // Round-9: the state flag commits one render late — the ref latch
        // closes the same-tick double click (set synchronously at entry,
        // cleared in the finally below alongside the state reset).
        if (chatYoloConfirmBusyRef.current) return;
        chatYoloConfirmBusyRef.current = true;
        if (chatYoloConfirmBusy) {
          // Stale-state arm (round-11 review): the previous attempt's finally
          // already released the ref synchronously and queued the state reset
          // that has not committed yet — no attempt is in flight. Release the
          // latch here; leaving it set strands the confirm button with
          // nothing left to clear it (dead until remount).
          chatYoloConfirmBusyRef.current = false;
          return;
        }
        setChatYoloConfirmBusy(true);
        setChatYoloConfirmError('');
        // Capture the dialog identity BEFORE the await: the preference save is
        // exactly the window where the user can switch sessions, cancel, or
        // open another confirm. The shared mutable refs belong to whichever
        // dialog opened last — re-reading them after the await let a stale
        // confirmation consume the newer dialog's not-yet-confirmed action
        // (round-8 R8-1): A's resolution saw the live-active guard satisfied
        // by B's own state and dispatched B's captured planStuckGo.
        const genAtConfirm = pendingChatYoloDialogGenRef.current;
        const sidAtConfirm = pendingChatYoloSwitchSidRef.current;
        const actionAtConfirm = pendingChatYoloActionRef.current;
        try {
          await bridge.interaction.confirmCodeYolo();
          if (pendingChatYoloDialogGenRef.current !== genAtConfirm) {
            // Superseded: this click's dialog is gone (session switch, cancel,
            // or a newer confirm). The global one-shot flag is already
            // written; the newer dialog re-confirms on its own click. Discard
            // without touching the shared refs, flag, or error state — they
            // belong to the newer dialog now.
            return;
          }
          setPendingChatYoloSwitch(false);
          pendingChatYoloActionRef.current = null;
          // Dispatch on the action captured when THIS card opened, targeting
          // the captured sid — never the post-await refs, never live-active.
          if (actionAtConfirm && actionAtConfirm.kind === 'planStuckGo') {
            await bridge.interaction.planStuckGo(actionAtConfirm.itemId, sidAtConfirm);
          } else if (actionAtConfirm && actionAtConfirm.via === 'sessionMode') {
            await bridge.interaction.setSessionMode(sidAtConfirm, 'yolo');
          } else if (actionAtConfirm && actionAtConfirm.via === 'draftMode') {
            await bridge.interaction.setDraftMode('yolo');
          } else {
            await bridge.interaction.exitPlanToYolo(sidAtConfirm);
          }
        } catch (e) {
          // No longer fail silently: keep the card open and show the reason inline
          // (matching the code lane; on old backends without confirmCodeYolo the user
          // must not be left without feedback). The error write is
          // generation-gated too — a superseded attempt must not paint its
          // failure onto the newer dialog.
          console.warn('confirm chat yolo switch failed', e);
          if (pendingChatYoloDialogGenRef.current === genAtConfirm) {
            setChatYoloConfirmError(String(e && e.message || e || 'error'));
          }
        } finally {
          chatYoloConfirmBusyRef.current = false;
          setChatYoloConfirmBusy(false);
        }
      }
      // Switching sessions invalidates the old session's confirm card and error
      // message.
      useEffect(() => {
        // The bump discards any confirm still awaiting its save round-trip:
        // the refs this effect nulls belonged to the previous session's
        // dialog (round-8 R8-1).
        pendingChatYoloDialogGenRef.current += 1;
        pendingChatYoloSwitchSidRef.current = null;
        pendingChatYoloActionRef.current = null;
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously close the previous session's confirm card on session switch
        setPendingChatYoloSwitch(false);
        setChatYoloConfirmError('');
      }, [activeSessionId]);

      // 普通会话选图即时警告(阶段 G):当前模型图片路由为 unsupported 时在附件区提示,
      // 仅提示不拦截,发送时后端仍按同一路径复核(chat 命令 image_input_unsupported)。
      // scheduled 会话发送时不做图片路由(固定工具兜底),这里同样不提示。
      const hasImageAttachment = attachments.some(a => !!(a && a.result && a.result.kind === 'image'));
      const isScheduledSession = !!(scheduledRunContext || isScheduledTaskCreationChat);
      const sessionModelKey = (bs && bs.currentSessionModelId) || (bs && bs.activeModelId) || '';
      const [imageInputInfo, setImageInputInfo] = useState(null);
      useEffect(() => {
        if (!hasImageAttachment || isScheduledSession || !bridge.available
          || !bridge.models || typeof bridge.models.getImageInputCapability !== 'function') {
          // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously clear the image-routing hint when preconditions are unmet
          setImageInputInfo(null);
          return;
        }
        let cancelled = false;
        bridge.models.getImageInputCapability(activeSessionId)
          .then(info => { if (!cancelled) setImageInputInfo(info || null); })
          // 查询失败(如凭据未备/旧后端无此命令)按无警告处理,绝不误报。
          .catch(() => { if (!cancelled) setImageInputInfo(null); });
        return () => { cancelled = true; };
      // eslint-disable-next-line react-hooks/exhaustive-deps -- deps reviewed manually: precisely depend on the saved model list via a complex expression
      }, [hasImageAttachment, isScheduledSession, activeSessionId, sessionModelKey, bs && bs.savedModels]);
      const imageInputWarning = imageInputInfo && imageInputInfo.image_mode === 'unsupported'
        ? (imageInputInfo.capability === 'unknown' ? t.uiAttachments.imageUnknown : t.uiAttachments.imageUnsupported)
        : '';
      // 云上传隐私提示(§11.8/§11.9):图片字节离开本机时告知去向——native 直发看主模型
      // 端点,fallback 看兜底视觉模型端点(图片实际发给视觉模型);本机 loopback 不显示
      // 任何云上传字样;查询失败或旧后端无对应字段时 fail-open 不显示。
      const imagePrivacyHint = imageInputInfo && (
        (imageInputInfo.image_mode === 'native' && imageInputInfo.is_local_endpoint === false)
        || (imageInputInfo.image_mode === 'vision_tool_fallback' && imageInputInfo.vision_is_local_endpoint === false)
      )
        ? (imageInputInfo.image_mode === 'vision_tool_fallback'
          ? t.uiAttachments.imageCloudUploadVision
          : t.uiAttachments.imageCloudUpload)
        : '';

      async function handleSend() {
        // 不再因 busy 拦截:bridge.chat.sendMessage 在生成中会把这句排队(本轮跑完自动发)。
        if (isMultiAgentReadOnly || !canSend) return;
        if (chatVoice && chatVoice.editPreview) {
          await chatVoice.applyVoiceEditPreview({ send: true });
          return;
        }
        const constrained = constrainChatInput(inputText);
        if (constrained.truncated) {
          setInputText(constrained.text);
          return;
        }
        const text = constrained.text;
        // Mention chips serialize into a prepended injection block (sessionId +
        // title + contract only, no contents). Chips survive until the send is
        // truly accepted — on failure / non-dispatch the text is restored and
        // the chips naturally stay. When the feature is off
        // (docs/builtin-toolset-contract.md §3.3 layer 2) the block is not sent;
        // blocks already present in history are untouched.
        const mentionBlock = sessionMentionEnabled ? buildSessionMentionBlock(sessionRefs) : '';
        const outgoingText = mentionBlock ? mentionBlock + text : text;
        // Clear the composer the moment the button is clicked (before the
        // await returns); on failure (reserve conflict etc.) or a notice-only
        // not-dispatched resolution (attachments still parsing, remote-turn
        // sync block — sendMessage reports false) restore the text — a message
        // is never silently lost. While busy the bridge steers into
        // the current turn (with attachments it queues locally), see
        // sendMessage. The restore replaces wholesale only when the composer is
        // empty: sendChatMessage awaits capability installs etc. and the user
        // may have started the next message meanwhile — an unconditional
        // overwrite would clobber it, so a non-empty composer degrades to an
        // append-style prefill (newline separator, re-review #4) that does not
        // interrupt typing.
        setInputText('');
        // Refs-only double-send race (round-8 M5): canSend stays true through
        // the send await via hasSessionRefs, so a second Enter inside the
        // window re-dispatched the same refs as a second, body-empty message.
        // Clear the chips at dispatch, not post-await; non-acceptance puts the
        // snapshot back (merged with any chips picked meanwhile). This also
        // fixes the unmount-mid-send resurrect (round-8 minor 2): the scope
        // cleanup stashes the post-dispatch (empty) refs instead of the
        // pre-send ones whose block already went out.
        const refsAtSend = sessionMentionEnabled ? sessionRefs : [];
        if (refsAtSend.length) setSessionRefs([]);
        // Scope guard for the chip restore below: switching sessions mid-send
        // must not wipe the target scope's freshly picked chips.
        const draftKeyAtSend = mentionDraftKeyRef.current;
        if (draftKeyAtSend?.startsWith('draft:')) mentionPendingDraftSendsRef.current.add(draftKeyAtSend);
        // The verdict/ledger tail lives in the shared settle helper
        // (round-19 M3); this lane keeps only its text-restore glue.
        try {
          const accepted = await sendChatMessage(outgoingText);
          settleSessionRefSend(refsAtSend, draftKeyAtSend, accepted);
          if (!accepted) {
            if (inputTextRef.current === '') setInputText(text);
            else if (text) bridge.chat.prefillComposer(text, true);
          }
        } catch (error) {
          // A throw is a post-dispatch failure (the aborted-materialization
          // outcome resolves "restored", never throws), so the provisional
          // ledger entry stands.
          settleSessionRefSend(refsAtSend, draftKeyAtSend);
          if (inputTextRef.current === '') setInputText(text);
          else if (text) bridge.chat.prefillComposer(text, true);
          // Swallow here: the bridge already surfaced the failure (notice +
          // restore), and the primary send paths (Enter / send button) have
          // no catch of their own — a rethrow would only produce an
          // unhandledrejection next to the visible recovery.
          console.warn("[pinvou3][chat-ui] send failed", error);
        } finally {
          mentionPendingDraftSendsRef.current.delete(draftKeyAtSend);
        }
        personalWorkbenchTemplateIdRef.current = null;
        setPersonalWorkbenchTemplateId(null);
      }

      // Zap-send a queued chip: interrupt the current generation and send
      // that queued message immediately (cancel + chat path, abandoning the
      // current AI progress). On failure the bridge restores the message to
      // the queue with a notice — nothing to do here. No local single-flight
      // needed: the bridge removes the chip first, so a double click simply
      // finds no target.
      async function handleInterruptQueued(queuedId) {
        if (isMultiAgentReadOnly) return;
        if (!bridge.chat || typeof bridge.chat.interruptAndSendQueued !== "function") {
          // Never silent (this guard's silent return is exactly the
          // historical "composer cleared but nothing happened" bug shape):
          // dead on current targets (desktop exports it; web hides the
          // button), but a missing export should be visible in diagnostics.
          console.warn("[pinvou3][chat-ui] interruptAndSendQueued unavailable on this host");
          return;
        }
        await bridge.chat.interruptAndSendQueued(activeSessionId, queuedId);
      }

      /**
       * @param {number|string} queuedId Queue item identifier.
       * @param {() => boolean|Promise<boolean>} action Session-scoped bridge operation.
       */
      async function runQueuedAction(queuedId, action) {
        if (isMultiAgentReadOnly || queuedActionBusy) return false;
        const actionSessionId = activeSessionId;
        if (!actionSessionId) return false;
        setQueuedActionErrors(current => {
          const next = { ...current };
          delete next[actionSessionId];
          return next;
        });
        setQueuedActions(current => ({ ...current, [actionSessionId]: { id: queuedId } }));
        /** @param {string} text Failure message to display. */
        const showFailure = (text) => {
          flashQueuedNotice(actionSessionId, { queuedId, text });
        };
        try {
          const completed = await action();
          if (!completed) showFailure(t.queuedActionFailed);
          return !!completed;
        } catch (error) {
          console.warn('[pinvou3][chat-ui] queued message action failed', error);
          showFailure(t.queuedActionFailed);
          return false;
        } finally {
          setQueuedActions(current => {
            if (!current[actionSessionId] || current[actionSessionId].id !== queuedId) return current;
            const next = { ...current };
            delete next[actionSessionId];
            return next;
          });
        }
      }

      /** @param {number|string} queuedId Queue item identifier. */
      function handlePrioritizeQueued(queuedId) {
        if (!bridge.chat || typeof bridge.chat.prioritizeQueued !== 'function') return;
        void runQueuedAction(queuedId, () => bridge.chat.prioritizeQueued(activeSessionId, queuedId));
      }

      /** @param {{id: number|string, attachments?: unknown[]}} item Queue item being edited. */
      async function handleSaveQueuedEdit(item) {
        if (!queuedEdit || queuedEdit.id !== item.id) return;
        const editSessionId = activeSessionId;
        if (!editSessionId) return;
        const nextText = String(queuedEdit.text || '').trim();
        const mentionRefs = Array.isArray(queuedEdit.mentionRefs) ? queuedEdit.mentionRefs : [];
        if (!nextText && !mentionRefs.length && !(item.attachments || []).length) {
          flashQueuedNotice(editSessionId, { queuedId: item.id, text: t.queuedEmpty });
          return;
        }
        if (!bridge.chat || typeof bridge.chat.editQueued !== 'function') return;
        // Rebuild the injection block from the refs parsed when the edit
        // started (same edit-resend gate as UserBubble.commit: with the
        // feature off only the body is saved, the block is never re-injected).
        const outgoing = sessionMentionEnabled && mentionRefs.length
          ? buildSessionMentionBlock(mentionRefs) + nextText
          : nextText;
        const completed = await runQueuedAction(item.id, () => (
          bridge.chat.editQueued(editSessionId, item.id, outgoing)
        ));
        if (completed) {
          setQueuedEdits(current => {
            if (!current[editSessionId] || current[editSessionId].id !== item.id) return current;
            const next = { ...current };
            delete next[editSessionId];
            return next;
          });
        }
      }

      function handleKeyDown(e) {
        if (chatVoice && chatVoice.editPreview) {
          if (e.key === 'Escape') {
            e.preventDefault();
            chatVoice.cancelVoiceEditPreview();
            return;
          }
          if (isPlainEnter(e)) {
            e.preventDefault();
            chatVoice.applyVoiceEditPreview({ send: e.ctrlKey || e.metaKey });
            return;
          }
        }
        if (mentionMenuOpen) {
          // IME composition (a CJK IME candidate window uses ArrowUp/ArrowDown/
          // Escape/Tab itself): those keys belong to the IME, so bail out before
          // any preventDefault — Enter is already covered by isPlainEnter.
          if (isImeComposing(e)) return;
          // Caret/panel desync (round-26 asto m6): the panel is text-derived
          // and can stay visibly open after the caret moved out of the
          // trailing token — sending the literal `hello @se` with the
          // candidate list on screen reads as a misfire. Consume the Enter to
          // dismiss the panel first; the next Enter sends.
          if (isPlainEnter(e) && !mentionCaretInTriggerToken(composerRef, mentionTrigger)) {
            e.preventDefault();
            setMentionDismissedToken(mentionTrigger.token);
            return;
          }
          if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
            e.preventDefault();
            const count = mentionCandidates.length;
            if (count > 0) {
              const delta = e.key === 'ArrowDown' ? 1 : -1;
              setMentionSelection({
                token: mentionTrigger.token,
                index: (mentionIndex + delta + count) % count,
              });
            }
            return;
          }
          if (e.key === 'Escape') {
            e.preventDefault();
            setMentionDismissedToken(mentionTrigger.token);
            return;
          }
          if ((isPlainEnter(e) || e.key === 'Tab') && mentionCandidates.length > 0
            && mentionCaretInTriggerToken(composerRef, mentionTrigger)) {
            e.preventDefault();
            handleSelectMentionCandidate(mentionCandidates[mentionIndex] || mentionCandidates[0]);
            return;
          }
        }
        // 输入法合成期间(例如中文输入法敲回车确认候选词上屏)不要触发发送,
        // 否则一次回车会既上屏又发送消息。与 PetWindow 处理保持一致。
        if (isPlainEnter(e)) {
          e.preventDefault();
          handleSend();
        }
      }

      async function handleCancel() {
        // single-flight:同一 session 已在取消中则忽略后续点击，避免并发
        // cancel_generation。按 session 集合记录（而非全局布尔或单个 sid）——
        // 多个会话可以同时处于取消中（取消 A 期间切到 B 发起取消，再切回 A，
        // A 的标记不能被 B 覆盖）。各自 Promise 完成时只删除对应 sid。
        if (!bridge.available || cancellingSessionIds.has(activeSessionId)) return;
        const cancellingSid = activeSessionId;
        setCancellingSessionIds(prev => new Set(prev).add(cancellingSid));
        try {
          await bridge.chat.cancelGeneration();
        } finally {
          // 只清当前 session 自己的取消标记；若期间已切到别的会话并开始了
          // 新的取消（cancellingSessionIds 里已有其他 sid），不要误清对方。
          setCancellingSessionIds(prev => {
            if (!prev.has(cancellingSid)) return prev;
            const next = new Set(prev);
            next.delete(cancellingSid);
            return next;
          });
        }
      }

      const chatVoice = useComposerVoiceInput({
        targetId: 'chat-composer',
        ownerKind: 'chat',
        bridge,
        voiceInput,
        voiceBusy,
        workspaceId: activeSessionId || 'draft',
        sessionId: activeSessionId || null,
        getDraft: () => inputText,
        setDraft: setInputText,
        appendDraft: bridge.voice.appendVoiceText,
        isStillActive: () => composerMountedRef.current,
        canStart: () => !isMultiAgentReadOnly,
        canSendTask: () => !isMultiAgentReadOnly,
        resolveMode: (mode, context) => {
          if (mode === 'dictation' && context && context.source !== 'button'
            && String(context.draft || '').trim()) {
            return 'edit';
          }
          return mode;
        },
        beforePermission: context => {
          pendingVoiceAfterIntroRef.current = null;
          return requestVoiceShortcutIntroAfterAsr(context && context.mode);
        },
        sendTask: async (outgoing, context) => {
          // Direct voice task send passes the same length gate: on overflow, truncate and write
          // back into the input box without sending (same policy as handleSend).
          const constrained = constrainChatInput(outgoing);
          if (constrained.truncated) {
            setInputText(constrained.text);
            return false;
          }
          if (context?.diagnostic?.task_send_blocked) return false;
          // Consume only the exact draft this task owns. The bridge's #406
          // restored path may then append it once without duplicating writeback.
          if (inputTextRef.current !== constrained.text) return false;
          const owner = {
            sessionId: (activeSessionIdRef && activeSessionIdRef.current) || null,
            draftEpoch: Number(draftEpoch || 0),
            operationId: context?.operationId,
            restored: false,
          };
          setInputText('');
          // Same mention semantics as handleSend: picked refs serialize into
          // the prepended injection block (suppressed when the feature is off)
          // — a voice send must not drop refs the user explicitly picked. The
          // chips clear at dispatch and go back on non-acceptance, mirroring
          // handleSend's double-send/resurrect protections.
          const refsAtSend = sessionMentionEnabled ? sessionRefs : [];
          if (refsAtSend.length) setSessionRefs([]);
          const mentionBlock = refsAtSend.length ? buildSessionMentionBlock(refsAtSend) : '';
          const outgoingText = mentionBlock ? mentionBlock + constrained.text : constrained.text;
          // Scope guard: a session switch during the await moves the draft key;
          // the new scope's chips must not be wiped by this send's cleanup.
          const draftKeyAtSend = mentionDraftKeyRef.current;
          if (draftKeyAtSend?.startsWith('draft:')) mentionPendingDraftSendsRef.current.add(draftKeyAtSend);
          // The verdict/ledger tail lives in the shared settle helper
          // (round-19 M3); this lane keeps its voice-ownership glue and
          // passes the RAW result (before the "restored"→false mapping) so
          // the aborted-materialization rollback can key on it.
          try {
            const result = await sendChatMessage(outgoingText, { ...context, draftOwner: owner });
            if (result === true) {
              // The composer was cleared before the await, so deliverVoiceTask's
              // draftUntouched check can never fire onTaskAccepted; its one
              // non-redundant duty — dropping the pinned personal-workbench
              // template so the next send re-matches — moves here. Any text the
              // user typed during the await is newer input and stays.
              personalWorkbenchTemplateIdRef.current = null;
              setPersonalWorkbenchTemplateId(null);
            }
            settleSessionRefSend(refsAtSend, draftKeyAtSend, result);
            if (result === false && bridge.chat.restoreTaskDraft) {
              bridge.chat.restoreTaskDraft(constrained.text, owner);
            }
            // Voice task delivery treats "restored" and "restored-materialized"
            // as not accepted (the text is back somewhere, not sent); ordinary
            // callers map them through to false.
            return result === 'restored' || result === 'restored-materialized' ? false : result;
          } catch (error) {
            settleSessionRefSend(refsAtSend, draftKeyAtSend);
            if (bridge.chat.restoreTaskDraft) bridge.chat.restoreTaskDraft(constrained.text, owner);
            console.warn('[voice-input] task send failed after writeback', error);
            return false;
          } finally {
            mentionPendingDraftSendsRef.current.delete(draftKeyAtSend);
          }
        },
      });
      const handleVoiceTrigger = chatVoice.triggerVoice;

      function rememberVoiceIntroSeen() {
        setVoiceIntroSeenState(true);
        setVoiceShortcutIntroSeen(true);
      }

      function shouldShowVoiceShortcutIntro(mode) {
        return normalizeVoiceMode(mode) === 'dictation'
          && !voiceIntroSeenState
          && !voiceShortcutEnabledRef.current;
      }

      function requestVoiceShortcutIntroAfterAsr(mode) {
        if (!shouldShowVoiceShortcutIntro(mode)) return Promise.resolve(true);
        if (voiceIntroResolveRef.current) return Promise.resolve(false);
        setVoiceIntroOpen(true);
        return new Promise((resolve) => {
          voiceIntroResolveRef.current = resolve;
        });
      }

      // One-click draft clear: hidden while the composer is empty, disabled while a
      // voice capture/rewrite is in flight or an edit rewrite preview is armed
      // (clearing mid-capture would race the write-back; clearing with a pending
      // preview would strand a stale card). Declared after the voice hook so the
      // preview flag is in scope.
      const canClearInput = hasDraftText && !voiceActive && !chatVoice.editPreview;
      function handleClearInput() {
        if (!canClearInput) return;
        handleComposerInputChange('');
        composerRef.current?.focus();
      }

      function resolveVoiceShortcutIntro(value) {
        const resolve = voiceIntroResolveRef.current;
        voiceIntroResolveRef.current = null;
        if (resolve) resolve(value);
      }

      function handleVoiceIntroClose() {
        rememberVoiceIntroSeen();
        setVoiceIntroOpen(false);
        resolveVoiceShortcutIntro(true);
      }

      function handleVoiceIntroToggleShortcut(enabled) {
        rememberVoiceIntroSeen();
        setVoiceShortcutEnabled(enabled);
        setVoiceShortcutEnabledState(enabled);
        setVoiceIntroOpen(false);
        resolveVoiceShortcutIntro(true);
      }

      useEffect(() => {
        const wasActive = voiceAsrInstallWasActiveRef.current;
        const ready = !!(voiceAsrSetup.status && voiceAsrSetup.status.ready);
        const done = voiceAsrProgress.stage === 'done';
        if (wasActive && !voiceAsrBusy && ready && done) {
          setVoiceAsrReadyNotice(true);
          if (voiceAsrReadyNoticeTimerRef.current) window.clearTimeout(voiceAsrReadyNoticeTimerRef.current);
          voiceAsrReadyNoticeTimerRef.current = window.setTimeout(() => {
            setVoiceAsrReadyNotice(false);
            voiceAsrReadyNoticeTimerRef.current = null;
          }, 3200);
          const pendingVoice = pendingVoiceAfterIntroRef.current;
          if (pendingVoice) {
            pendingVoiceAfterIntroRef.current = null;
            requestVoiceShortcutIntroAfterAsr(pendingVoice.mode).then((shouldContinue) => {
              if (!shouldContinue) return;
              handleVoiceTrigger(pendingVoice.mode, { source: pendingVoice.source || 'button' });
            });
          }
        }
        voiceAsrInstallWasActiveRef.current = voiceAsrBusy;
      // eslint-disable-next-line react-hooks/exhaustive-deps -- one-shot transition on install completion; handleVoiceTrigger/requestVoiceShortcutIntroAfterAsr are stable callbacks read via closure at fire time
      }, [voiceAsrBusy, voiceAsrProgress.stage, voiceAsrSetup.status]);

      function handleVoiceClick() {
        const shouldIntro = shouldShowVoiceShortcutIntro('dictation');
        if (shouldIntro) {
          pendingVoiceAfterIntroRef.current = { mode: 'dictation', source: 'button' };
        } else {
          pendingVoiceAfterIntroRef.current = null;
        }
        // triggerVoice returns false when it did not start a fresh session
        // (busy, read-only, cancelled permission request, recording stop…);
        // in those cases the stashed intent can never be consumed by the
        // intro flow and would instead fire on a much later, unrelated ASR
        // install completion. Drop it right away.
        if (!handleVoiceTrigger('dictation', { source: 'button' }) && shouldIntro) {
          pendingVoiceAfterIntroRef.current = null;
        }
      }

      function handleVoiceCancel() {
        chatVoice.cancelVoice();
      }

      function handleVoiceClose() {
        // Hiding the notice dismisses without ending the unsent operation
        // (an in-flight recording still cancels); closeVoice would abandon it.
        chatVoice.dismissVoice();
      }

      async function handlePaste(e) {
        if (isWeb) return;
        // WebKit-compatible image filtering + FileReader byte reads (incl. jpeg→jpg normalization) live in the shared module.
        const images = collectClipboardImages(e);
        if (images.length) {
          e.preventDefault();
          for (const file of images) {
            try {
              const { bytes, ext } = await readPasteImageAsBytes(file);
              if (bridge.available) {
                bridge.attachments.addPasteImage(
                  `paste-${Date.now()}.${ext}`,
                  bytes,
                  formatAttachmentError,
                );
              }
            } catch (pasteError) {
              // Per-image contract unchanged: one failed read is dropped, the rest proceed.
              // The shared reader's 50 MB size pre-check rejects oversized pastes before any
              // byte is read (device_upload_too_large code); the localized limit copy goes to
              // the same inline system-item lane the addPasteImage backend path uses for its
              // own rejections (the declared notifyPasteRejected attachments method) — a
              // silent console drop left the user with no feedback at all. Read failures
              // (non-limit) stay diagnostics-only.
              const limitCopy = formatAttachmentLimitError(pasteError, t.uiAttachments);
              if (limitCopy && bridge.available) bridge.attachments.notifyPasteRejected(limitCopy);
              else console.warn('Chat paste image rejected:', limitCopy || pasteError);
            }
          }
          return;
        }
        // Linux WebKitGTK never exposes image clipboard data through the paste event
        // (an image clipboard surfaces as an empty clipboardData, swallowing text too).
        // Swallow that shape and let the native layer read the clipboard instead;
        // text pastes keep their clipboardData and the default path stays untouched.
        if (!pasteImageClipboardFallbackAvailable(bs && bs.platformCapabilities)) return;
        if (!pasteEventNeedsClipboardFallback(e)) return;
        e.preventDefault();
        if (bridge.available) await bridge.attachments.addPasteImageFromClipboard(formatAttachmentError);
      }

      const responsiveGutterStyle = {
        paddingInline: 'clamp(16px, calc((100% - 800px) / 2), 160px)',
      };

      // The two ArtifactsPanel mounts (fullscreen portal / right Dock) share the same
      // prop list through this single source; isFullscreen and onToggleFullscreen are passed per
      // mount point: collapsed (false) in fullscreen, expanded (true) in the Dock.
      const artifactsPanelProps = {
        bs,
        t,
        onClose: closeArtifactsPanel,
        preferredArtifactPath: activeArtifactPath,
        onPreviewArtifact: handlePreviewArtifact,
        onGotoSettings,
        designCommand,
        selectedDesignElement,
        designChanges: visibleDesignChanges,
        onDesignElementSelected: handleDesignElementSelected,
        onDesignChangeApplied: handleDesignChangeApplied,
        onDesignMutation: handleDesignMutation,
        onDesignApplyChange: handleApplyDesignChange,
        onDesignClearChanges: handleClearDesignChanges,
        onDesignAiSubmit: handleDesignAiSubmit,
        designAiState,
        onDesignAiStateChange: updateDesignAiState,
      };

      return (
        <div className="flex-1 flex flex-row w-full h-full min-h-0 relative z-10 animate-in fade-in duration-300">
          <div className="flex-1 flex flex-col min-w-0 relative h-full">
            <ComposerAttachmentDropOverlay
              enabled={bridge.available && (!isWeb || can('deviceFileUpload'))}
              onFiles={files => bridge.attachments.uploadDeviceFiles(files)}
              dark={theme === 'dark'}
              variant={isWeb ? 'web' : 'desktop'}
              copy={t.uiAttachments}
            />

          {/* Top Header (浮动) */}
          <div className="absolute top-0 left-0 right-0 p-4 flex justify-between items-center z-20 pointer-events-none">
            <div className="flex items-center gap-2 min-w-0">
              {scheduledRunContext && (
                <button type="button" onClick={onBackScheduledRun}
                  data-testid="scheduled-run-back"
                  aria-label={chatCopy.backRuns}
                  title={chatCopy.backRuns}
                  className={`pointer-events-auto h-10 max-w-[520px] max-sm:max-w-[55vw] px-3 rounded-full flex items-center gap-2 border text-[14px] font-medium transition-colors ${'bg-white border-[#E3E5E8] text-[#1F1F1F] hover:bg-[#F5F5F6] shadow-sm dark:bg-[#1E1F20] dark:border-[#333537] dark:text-[#E3E3E3] dark:hover:bg-[#2B2C2F]'}`}>
                  <ArrowLeft size={16} className="shrink-0" />
                  <span className="truncate">{scheduledRunContext.taskName || chatCopy.scheduledRun}</span>
                  <span className={`shrink-0 text-[12px] max-sm:hidden ${'text-[#85888D] dark:text-[#9AA0A6]'}`}>{chatCopy.runRecords}</span>
                </button>
              )}
            </div>
            <div className="flex items-center gap-2">
              {activeSessionId && !activeSessionId.startsWith('sched-')
                && !activeSessionId.toLowerCase().startsWith('agentic_')
                && bridge.available && bridge.auxChat && (
                <button
                  type="button"
                  data-testid="aux-chat-open"
                  aria-label={t.uiAuxChat.openLabel}
                  title={t.uiAuxChat.openLabel}
                  onMouseEnter={() => prefetchChatPanel('auxChat')}
                  onFocus={() => prefetchChatPanel('auxChat')}
                  onClick={openAuxChatPanel}
                  className={`pointer-events-auto flex h-10 shrink-0 items-center gap-2 rounded-full border px-3 text-[14px] font-medium shadow-sm transition-colors ${
                    auxChatPanel && auxChatDockActive
                      ? theme === 'dark'
                        ? 'border-blue-400/30 bg-blue-500/15 text-blue-300'
                        : 'border-blue-500/20 bg-blue-500/10 text-blue-600'
                      : theme === 'dark'
                        ? 'border-white/10 bg-[#1E1F20] text-[#E3E3E3] hover:bg-[#333537]'
                        : 'border-black/10 bg-white text-[#1F1F1F] hover:bg-[#F0F4F9]'
                  }`}
                >
                  <MessageSquare size={16} />
                  <span className="max-sm:hidden">{t.uiAuxChat.openLabel}</span>
                </button>
              )}
              {activeSessionId && (
                <RunningAgentsOverlay
                  sessionId={activeSessionId}
                  theme={theme}
                  t={t}
                  swarmOn={swarmModeOn}
                />
              )}
              {activeSessionId && (
                <ChatRightDockSwitcher
                  theme={theme}
                  artifactsLabel={t.artifacts}
                  browserLabel={t.browser}
                  artifactCount={artifactCount}
                  browserAvailable={browserDockAvailable}
                  browserOpen={browserDockOpen}
                  activePanelId={rightDockActivePanelId}
                  onOpenArtifacts={openArtifactsPreview}
                  onOpenBrowser={onOpenBrowserDock}
                />
              )}
            </div>
          </div>


          {/* Main Chat Area */}
          {/* 有消息时底部留白由列表内的实体 spacer 承担，避免 WebKitGTK/Safari
              不把 overflow flex 容器的尾部 padding 完整计入 scrollHeight。
              空态不滚动，仍需 paddingBottom 让欢迎语在悬浮输入框上方居中。 */}
          <div ref={scrollRef} data-testid="chat-scroll"
            style={{
              ...responsiveGutterStyle,
              // Native scroll anchoring fights the virtualizer's absolute rows,
              // but normal-flow timelines keep it so content-visibility estimate
              // swaps stay compensated. Must match the timeline's own decision.
              overflowAnchor: shouldVirtualizeConversationTurns(conversationProjection.turns.length, scrollRef) ? 'none' : undefined,
              ...(hasMessages ? {} : { paddingBottom: (composerH ? composerH + 48 : 160) + 'px' }),
            }}
            className={`flex-1 min-h-0 min-w-0 overflow-y-auto custom-scrollbar flex flex-col pt-20 max-sm:pt-16 ${hasMessages ? 'justify-start' : 'items-center justify-center'}`}>

            {!hasMessages && !welcomeToolId && (
              /* Gemini Style Centered Empty State */
              <div className="w-full max-w-[760px] px-4 text-center mb-12 animate-in slide-in-from-bottom-4 duration-500">
                <h1 data-testid="chat-greeting" className={`${isWeb ? 'text-[28px] leading-[1.35] px-2 [text-wrap:balance] sm:text-[44px] sm:leading-normal sm:px-0' : 'text-[34px] md:text-[44px] leading-tight whitespace-normal break-words'} font-normal mb-2 ${'text-[#1F1F1F] dark:text-[#E3E3E3]'}`}>
                  {t.chatGreeting}
                </h1>
                {/* Scene entry cards: replace the scene-tab stack above the
                    input area so the composer stays clean */}
                <SceneCardGrid
                  items={sceneTabs}
                  activeKey={sceneSubtab}
                  onSelect={handleSubtabChange}
                />
                {personalWorkbenchSceneActive && (
                  <TemplateCardGrid
                    templates={PERSONAL_WORKBENCH_TEMPLATES}
                    selectedIndex={PERSONAL_WORKBENCH_TEMPLATES.findIndex(template => template.id === personalWorkbenchTemplateId)}
                    onSelect={handlePersonalWorkbenchTemplateSelect}
                    copy={t.uiChatScenes}
                  />
                )}
              </div>
            )}

            {!hasMessages && welcomeToolId && (
              <div className="max-w-[800px] w-full mx-auto mt-8">
                <ToolWelcomeCard
                  toolId={welcomeToolId}
                  t={t}
                  onSend={(q) => {
                    // Lifecycle ownership stays with sendChatMessage: its
                    // consumeWelcomeOptIn machinery consumes the one-shot
                    // welcome state at attempt start, so this handler must
                    // not pre-clear it. References picked in the composer
                    // ride welcome-card sends too; sendWithSessionRefs never
                    // rejects (its internal rejection arm surfaces failures
                    // with main's console.warn intent), so a bare call is
                    // enough (round-10 welcome-card resolution).
                    void sendWithSessionRefs(q);
                  }}
                />
              </div>
            )}

            {hasMessages && (
              // relative: the AuxQuoteSelection chip is absolutely positioned inside this column, clamped to its rect.
              <div ref={conversationContentRef} className="relative max-w-[800px] w-full min-w-0 mx-auto space-y-4">
                {/* Keep this explicit 16px value aligned with space-y-4 so
                    crossing the virtualization threshold does not change spacing. */}
                <ConversationTimeline
                    turns={conversationProjection.turns}
                    sessionId={activeSessionId}
                    scrollElementRef={scrollRef}
                    busy={busy}
                    turnGapPx={16}
                    followOutputRef={autoScrollRef}
                    onRetry={isMultiAgentReadOnly ? undefined : retryLastTurn}
                    forkEntries={(busy || ctxCompactInFlight) ? undefined : forkEntries}
                    onForkTurn={!forkSupported || isMultiAgentReadOnly ? undefined : handleForkTurn}
                    renderBeforeTurn={turn => (isRewindLane && rewindEntries.has(turn.id) ? (
                      // 工作模式 turn 边界回退入口：turn N+1 前的 chip =「回退到第 N 轮」；
                      // 无快照的边界为「仅回退对话」变体（rewindEntriesByTurnId 判定）。
                      <RewindChip
                        entry={rewindEntries.get(turn.id)}
                        disabled={busy || rewinding || rewindUndoing}
                        copy={t.uiCodex}
                        onOpen={openRewindDialog}
                      />
                    ) : null)}
                    copy={t.uiConversation}
                    agentLabel={chatViewCopy.agentName}
                    assistantAvatar={(timelineAssistantAvatar)}
                    renderUser={handleTimelineRenderUser}
                    renderItem={handleTimelineRenderItem}
                    renderToolItem={handleTimelineRenderToolItem}
                    onOpenExternal={openChatExternalUrl}
                  />
                {/* Selection quotes: select text in the main conversation
                    timeline → stage it as a quote of this task's aux chat and
                    open the panel. Availability matches the header entry
                    (sched-/agentic_ sessions have no aux chat). */}
                <AuxQuoteSelection
                  containerRef={conversationContentRef}
                  sessionId={
                    activeSessionId && !activeSessionId.startsWith('sched-')
                      && !activeSessionId.toLowerCase().startsWith('agentic_')
                      && bridge.available && bridge.auxChat
                      ? activeSessionId
                      : null
                  }
                  copy={t.uiAuxChat}
                  onQuote={openAuxChatPanel}
                />
                {/* 实体占位必须覆盖输入框和其上方渐变区，保证滚到底时最后一张卡
                    完整停在渐变之外，而不是虽然能滚到却被遮罩淡化。 */}
                {/* 「撤销回退」入口（评审 r7 M1 + r12 M2）：挂在 hasMessages 块内
                    800px 列的实体占位之前——不在 spacer 之后/之外（r12 复审证明
                    悬浮输入区 z-20 与底部渐变会完整遮挡 spacer 之后的流内子节点，
                    部分回退后时间线高于视口时唯一自救入口不可达）。放在 spacer
                    之前：滚到底时位于实体占位顶部之上（176px > 渐变顶 148px），
                    完整可见可点击。keepTurns=0 空时间线由块外副本覆盖。 */}
                {isRewindLane && rewindUndoAvailable(rewindUndoState) && hasMessages && (
                  <RewindUndoChip
                    state={rewindUndoState}
                    disabled={busy || rewinding || rewindUndoing}
                    copy={t.uiCodex}
                    onOpen={openRewindUndoDialog}
                  />
                )}
                <div data-testid="chat-bottom-spacer" aria-hidden="true" className="w-full shrink-0"
                  style={{ height: (composerH ? composerH + 64 : 176) + 'px' }} />
              </div>
            )}

            {/* 空时间线副本（评审 r7 M1）：keepTurns=0 回退 + durable 重载后时间线
                为空、仅存的内存态「已回退」pill 不持久化，块外渲染让唯一自救入口
                在空态下仍可达。 */}
            {isRewindLane && rewindUndoAvailable(rewindUndoState) && !hasMessages && (
              <RewindUndoChip
                state={rewindUndoState}
                disabled={busy || rewinding || rewindUndoing}
                copy={t.uiCodex}
                onOpen={openRewindUndoDialog}
              />
            )}

          </div>

          {/* 底部渐变蒙层:内容滚到底时在输入框上方柔和淡出(pointer-events-none 不挡滑动/点击;高度跟随输入框 auto-grow)。 */}
          <div className={`pointer-events-none absolute bottom-0 inset-x-0 z-[15] bg-gradient-to-t to-transparent from-30% via-70% ${'from-white via-white/95 dark:from-[#131314] dark:via-[#131314]/95'}`}
            style={{ height: (composerH ? composerH + 48 : 172) + 'px' }} />
          {hasMessages && showScrollBottom && (
            <div className="pointer-events-none absolute inset-x-0 z-[25] flex justify-center"
              style={{ bottom: (composerH ? composerH + 54 : 172) + 'px' }}>
              <button
                type="button"
                onClick={scrollChatToBottom}
                aria-label={t.backToBottom}
                title={t.backToBottom}
                className={`pointer-events-auto w-9 h-9 rounded-full flex items-center justify-center shadow-lg backdrop-blur transition-all hover:-translate-y-0.5 active:translate-y-0 ${
                  'bg-white/95 text-[#1F1F1F] border border-black/10 hover:bg-[#F8FAFF] dark:bg-[#2B2C2F]/95 dark:text-[#E3E3E3] dark:border-white/10 dark:hover:bg-[#34363A]'
                }`}>
                <ChevronDown size={15} />
              </button>
            </div>
          )}
          {hasMessages && chatItems.some((item) => item.type === 'memory_candidate' && !item.resolved) && (
            <div className="pointer-events-none absolute inset-x-0 z-[24]"
              style={{ ...responsiveGutterStyle, bottom: (composerH ? composerH + 28 : 148) + 'px' }}>
              <div className="max-w-[800px] w-full mx-auto flex flex-col items-end gap-3">
                {chatItems
                  .filter((item) => item.type === 'memory_candidate' && !item.resolved)
                  .slice(-2)
                  .map((item) => (
                    <div key={item.id} className="pointer-events-auto w-full flex justify-end">
                      <ChatBubble item={item} sessionId={activeSessionId} theme={theme} t={t} onPrefill={setInputText} onSend={sendWithSessionRefs} editable={false} onOpenEditor={onOpenEditor} onPlanStuckGo={handlePlanStuckGo} isLatestArtifact={false} />
                    </div>
                ))}
              </div>
            </div>
          )}
          {isRewindLane && rewindTarget && (
            // 「回退到第 N 轮」确认弹窗（工作模式变体）：回退范围选择（默认同时
            // 回退工作区文件，勾选时展示变更预览）+ 对话截断位置 + 错误如实上屏；
            // 确认后 confirmRewind 走 rewind_to_turn 编排（共享 hook）。车道门与
            // chip 一致：定时上下文激活（如定时创建向导接管当前会话）时收回弹窗。
            <React.Suspense fallback={null}>
            <ViewErrorBoundary t={t} variant="panel">
            <RewindConfirmDialog
              entry={rewindTarget}
              previewState={rewindTarget.checkpoint
                ? rewindCheckpoints.previews[rewindTarget.checkpoint.id]
                : null}
              error={rewindError}
              busy={rewinding}
              theme={theme}
              copy={t.uiCodex}
              scopeSelection
              onCancel={cancelRewind}
              onConfirm={confirmRewind}
            />
            </ViewErrorBoundary>
          </React.Suspense>
          )}
          {isRewindLane && rewindUndoEntry && (
            // 「撤销回退」轻量确认：说明将恢复文件（有绑定回滚点时）与被截掉的
            // N 轮对话；reloadFailed 时降级为「重试加载」语义。车道门同上。
            <React.Suspense fallback={null}>
            <ViewErrorBoundary t={t} variant="panel">
            <RewindUndoConfirmDialog
              state={rewindUndoEntry}
              error={rewindUndoError}
              busy={rewindUndoing}
              theme={theme}
              copy={t.uiCodex}
              onCancel={cancelRewindUndo}
              onConfirm={confirmRewindUndo}
            />
            </ViewErrorBoundary>
          </React.Suspense>
          )}
          {voiceIntroOpen && (
            <VoiceShortcutIntroModal
              isDark={theme === 'dark'}
              copy={t}
              onClose={handleVoiceIntroClose}
              onToggleShortcut={handleVoiceIntroToggleShortcut}
            />
          )}
          {COMPUTER_USE_ENABLED && (
            <ComputerUseDialogs
              slice={computerUseSlice}
              copy={computerUseCopy}
              virtualDisplayNote={(bs && bs.platformCapabilities && bs.platformCapabilities.virtualDisplayNote) || ''}
            />
          )}
          {/* Floating Input Area */}
          {/* biome-ignore lint/a11y/noStaticElementInteractions: session-row drag-drop hot zone; the keyboard-equivalent path is the composer @ mention panel */}
          <div
            ref={composerWrapRef}
            data-testid="chat-composer-wrap"
            onDragEnter={handleComposerSessionDragEnter}
            onDragLeave={handleComposerSessionDragLeave}
            onDragOver={handleComposerSessionDragOver}
            onDrop={handleComposerSessionDrop}
            className={`absolute ${isWeb ? 'bottom-2 sm:bottom-8' : 'bottom-8'} inset-x-0 z-20`}
            style={responsiveGutterStyle}
          >
            <div className="max-w-[800px] w-full mx-auto" data-testid="chat-composer-box">
              {COMPUTER_USE_ENABLED && (
                <ComputerUseBanner slice={computerUseSlice} copy={computerUseCopy} />
              )}
              {!scheduledRunContext && !conversationStarted && (
                <HomeModeSwitcher
                  mode={pinvouMode}
                  codeSupported={codeModeAvailable}
                  isDark={theme === 'dark'}
                  onChange={handleHomeModeChange}
                  copy={t.uiHomeMode}
                />
              )}
            {/* Queued-message overlay. Pin makes an item the next safe local
                send without interrupting the current response; edit preserves
                attachments and scene metadata. Engine-injected steer chips
                are mutated only after the bridge confirms their withdrawal.
                ⚡ remains the explicit interrupt-and-send action. */}
            {(queued.length > 0 || queuedActionError) && (
              <div className={`mb-2 rounded-2xl border shadow-lg backdrop-blur-xl overflow-hidden max-h-[40vh] overflow-y-auto ${'border-black/[0.06] bg-white/90 dark:border-white/10 dark:bg-[#161618]/90'}`}>
                {queued.map((q, index) => (
                  <div key={q.id}
                    title={q.unconfirmed ? t.queuedUnconfirmedHint : undefined}
                    className={`flex items-center gap-2 px-3 py-2 text-[12px] text-[#444746] dark:text-[#C4C7C5] ${index > 0 ? 'border-t border-black/[0.06] dark:border-white/10' : ''} ${q.unconfirmed ? 'bg-amber-50/70 dark:bg-amber-500/[0.06]' : ''}`}>
                    <span className="opacity-60 shrink-0">{t.queuedTag}</span>
                    {q.unconfirmed && (
                      <span data-testid={`queued-message-unconfirmed-${q.id}`}
                        className="shrink-0 rounded-full bg-amber-100 px-1.5 py-0.5 text-[10px] font-medium text-amber-700 dark:bg-amber-500/15 dark:text-amber-300">
                        {t.queuedUnconfirmed}
                      </span>
                    )}
                    {queuedEdit && queuedEdit.id === q.id ? (
                      <textarea
                        data-testid={`queued-message-edit-${q.id}`}
                        ref={queuedEditInputRef}
                        value={queuedEdit.text}
                        rows={2}
                        aria-label={t.queuedEdit}
                        onChange={(event) => setQueuedEdits(current => ({
                          ...current,
                          [activeSessionId]: { ...current[activeSessionId], text: event.target.value },
                        }))}
                        onKeyDown={(event) => {
                          if (event.key === 'Escape') {
                            setQueuedEdits(current => {
                              const next = { ...current };
                              delete next[activeSessionId];
                              return next;
                            });
                          }
                          if (isPlainEnter(event)) {
                            event.preventDefault();
                            void handleSaveQueuedEdit(q);
                          }
                        }}
                        className="flex-1 min-w-0 resize-none rounded-lg border border-black/10 bg-white/80 px-2 py-1 outline-none focus:border-blue-500 dark:border-white/15 dark:bg-white/5"
                      />
                    ) : (
                      // A queued chip shows only the body: the mention injection
                      // block (prepended at send) takes no line; a refs-only
                      // message falls back to the referenced session titles
                      // (data, not UI copy). Refs pass the shared choke point so
                      // dirty history cannot flood the chip.
                      <span className="flex-1 min-w-0 truncate">{(() => {
                        const split = splitSessionMentionBlock(q.displayText);
                        const body = split.text.trim();
                        return body || dedupeSessionRefs(split.refs).map(ref => ref.title || ref.sessionId).join(', ') || q.displayText;
                      })()}</span>
                    )}
                    {queuedEdit && queuedEdit.id === q.id ? (
                      <>
                        <button type="button" onClick={() => void handleSaveQueuedEdit(q)}
                          data-testid={`queued-message-save-${q.id}`}
                          disabled={queuedActionBusy}
                          aria-label={t.queuedSave} title={t.queuedSave}
                          className="w-6 h-6 shrink-0 rounded-full flex items-center justify-center text-emerald-600 hover:bg-emerald-500/10 disabled:opacity-40 dark:text-emerald-400">
                          <Check size={14} />
                        </button>
                        <button type="button" onClick={() => setQueuedEdits(current => {
                          const next = { ...current };
                          delete next[activeSessionId];
                          return next;
                        })}
                          disabled={queuedActionBusy}
                          aria-label={t.queuedEditCancel} title={t.queuedEditCancel}
                          className="w-6 h-6 shrink-0 rounded-full flex items-center justify-center text-[#5F6368] hover:bg-black/5 disabled:opacity-40 dark:text-[#C4C7C5] dark:hover:bg-white/10">
                          <X size={14} />
                        </button>
                      </>
                    ) : (
                      <>
                        <button type="button" onClick={() => handlePrioritizeQueued(q.id)}
                          data-testid={`queued-message-prioritize-${q.id}`}
                          disabled={queuedActionBusy || !!queuedEdit || isMultiAgentReadOnly}
                          aria-label={t.queuedPrioritize} title={t.queuedPrioritize}
                          className="w-6 h-6 shrink-0 rounded-full flex items-center justify-center text-[#5F6368] hover:bg-black/5 disabled:opacity-40 dark:text-[#C4C7C5] dark:hover:bg-white/10">
                          <PinIcon size={14} />
                        </button>
                        <button type="button" onClick={() => {
                          setQueuedActionErrors(current => {
                            const next = { ...current };
                            delete next[activeSessionId];
                            return next;
                          });
                          // Same editing contract as the UserBubble editor: the
                          // textarea holds only the body; the mention injection
                          // block is parsed out into refs and rebuilt on save,
                          // so editing never exposes (or silently drops) the
                          // JSON contract line.
                          const split = splitSessionMentionBlock(q.text);
                          const body = split.text;
                          setQueuedEdits(current => ({
                            ...current,
                            [activeSessionId]: { id: q.id, text: body, initial: body, mentionRefs: dedupeSessionRefs(split.refs) },
                          }));
                        }}
                          data-testid={`queued-message-edit-action-${q.id}`}
                          disabled={queuedActionBusy || !!queuedEdit || isMultiAgentReadOnly}
                          aria-label={t.queuedEdit} title={t.queuedEdit}
                          className="w-6 h-6 shrink-0 rounded-full flex items-center justify-center text-[#5F6368] hover:bg-black/5 disabled:opacity-40 dark:text-[#C4C7C5] dark:hover:bg-white/10">
                          <Edit2 size={14} />
                        </button>
                      </>
                    )}
                    {can('interruptSend') && (
                      <button type="button" onClick={() => handleInterruptQueued(q.id)}
                        disabled={queuedActionBusy || !!queuedEdit || isMultiAgentReadOnly}
                        aria-label={t.interruptMsg} title={t.interruptMsgTip}
                        className="w-6 h-6 shrink-0 rounded-full flex items-center justify-center transition-colors text-blue-500 dark:text-blue-400 hover:bg-blue-500/10 active:bg-blue-500/15 disabled:opacity-40">
                        <Zap size={14} />
                      </button>
                    )}
                    <button type="button" onClick={() => bridge.chat.removeQueued(q.id)}
                      disabled={queuedActionBusy || !!queuedEdit || isMultiAgentReadOnly}
                      aria-label={t.queuedCancel} title={t.queuedCancel}
                      className={`w-6 h-6 shrink-0 rounded-full flex items-center justify-center transition-colors text-[#5F6368] dark:text-[#C4C7C5] disabled:opacity-40 ${'hover:bg-[#F0F4F9] dark:hover:bg-[#333537]'}`}>
                      <X size={14} />
                    </button>
                  </div>
                ))}
                {queuedActionError && (
                  <div role="status" className="border-t border-black/[0.06] px-3 py-2 text-[11px] text-amber-700 dark:border-white/10 dark:text-amber-300">
                    {queuedActionError}
                  </div>
                )}
              </div>
            )}
            {/* 模型选择器/知识库挂载已挪进下方底栏(ComposerModelSelector/ComposerKbSelector) */}
            {/* 附件 chips */}
            <AttachmentChips
              attachments={attachments}
              onRemove={id => bridge.attachments.removeAttachment(id)}
              dark={theme === 'dark'}
              parsingLabel={t.attachParsing}
              uploadingLabel={t.attachUploading}
              failedLabel={t.attachFailed}
              removeLabel={t.uiAttachments.remove}
              formatError={formatAttachmentError}
              className="mb-2 px-2"
            />
            {sessionDropActive && (
              <div data-testid="session-mention-drop-hint"
                className="mb-2 px-3 py-2 rounded-2xl text-[12px] leading-5 bg-[#E8F0FE] text-[#1967D2] dark:bg-[#1F3A5F] dark:text-[#A8C7FA]">
                {t.uiSessionMention.dropHint}
              </div>
            )}
            <MentionSuspense fallback={null}><SessionMentionChips
              refs={sessionRefs}
              onRemove={handleRemoveMentionRef}
              copy={t.uiSessionMention}
              disabled={!sessionMentionEnabled}
              disabledNotice={t.uiSessionMention.disabledNotice}
            /></MentionSuspense>
            {imageInputWarning && (
              <div data-testid="image-capability-warning"
                className="flex items-center gap-2 mb-2 px-3 py-2 rounded-2xl text-[12px] leading-5 bg-amber-500/10 text-amber-700 dark:text-amber-300">
                <AlertTriangle size={14} className="shrink-0 text-amber-500" />
                <span className="min-w-0">{imageInputWarning}</span>
              </div>
            )}
            {imagePrivacyHint && (
              <div data-testid="image-privacy-hint"
                className="mb-2 px-3 text-[11px] leading-4 text-black/45 dark:text-white/45">
                {imagePrivacyHint}
              </div>
            )}
            <VoiceComposerStatus
              voiceInput={voiceInput}
              voiceMode={voiceMode}
              copy={t}
              chatCopy={chatCopy}
              dark={theme === 'dark'}
              voiceAsrReadyNotice={voiceAsrReadyNotice}
              canInstallLocalAsr={canInstallLocalAsr}
              onGotoSettings={onGotoSettings}
              onRetry={() => handleVoiceTrigger(voiceMode, { source: 'button' })}
              onCancel={handleVoiceCancel}
              onClose={handleVoiceClose}
            />
            {voiceAsrSetup.open && !canInstallLocalAsr && (
              <div className={`flex items-center justify-between gap-3 mb-2 px-3 py-2 rounded-2xl text-[12px] ${'bg-[#E8F0FE] text-[#174EA6] dark:bg-[#1E2B3A] dark:text-[#A8C7FA]'}`}>
                <span>{chatCopy.asrUnavailable}</span>
                <button type="button" onClick={() => { pendingVoiceAfterIntroRef.current = null; bridge.voice.closeVoiceAsrSetup(); }} className={`shrink-0 px-2 py-1 rounded-full font-medium ${'hover:bg-black/5 dark:hover:bg-white/10'}`}>{chatCopy.gotIt}</button>
              </div>
            )}
            {voiceAsrSetup.open && canInstallLocalAsr && !voiceAsrSetup.status?.installable && voiceAsrSetupPublicationReady && (() => {
              const su = voiceAsrSetup;
              const prog = su.progress || {};
              const pct = voiceAsrProgressPercent(su);
              const missing = (su.status && su.status.missing) || [];
              const needFfmpeg = missing.includes('ffmpeg');
              const needModel = missing.includes('model');
              const needEngine = missing.includes('engine') || missing.includes('runtime');
              const modelSizeText = (su.status && su.status.engine && needModel && !needFfmpeg) ? chatCopy.sizeModelOnly : chatCopy.sizeFull;
              return (
                // biome-ignore lint/a11y/useKeyWithClickEvents: background click-to-close layer; keyboard path handled by the dialog's cancel button
                // biome-ignore lint/a11y/noStaticElementInteractions: background click-to-close layer; non-interactive container
                <div data-testid="voice-asr-setup-dialog" className="fixed inset-0 z-[80] flex items-center justify-center p-4 bg-black/45"
                  onClick={() => { if (!su.installing) { pendingVoiceAfterIntroRef.current = null; bridge.voice.closeVoiceAsrSetup(); } }}>
                  {/* biome-ignore lint/a11y/useKeyWithClickEvents: click bubble-stop layer; keyboard events need no bubbling handling */}
                  {/* biome-ignore lint/a11y/noStaticElementInteractions: click bubble-stop layer; non-interactive container */}
                  <div className={`w-full max-w-[440px] rounded-[20px] shadow-2xl p-6 ${'bg-white text-[#1F1F1F] dark:bg-[#1E1F20] dark:text-[#E3E3E3]'}`}
                    onClick={e => e.stopPropagation()}>
                    <h3 className="text-[16px] font-semibold mb-2">
                      {su.installing ? chatCopy.asrDownloadTitle : chatCopy.asrEnableTitle}
                    </h3>
                    {!su.installing && (
                      <p className="text-[13px] leading-relaxed opacity-80 mb-4">
                        {needEngine
                          ? chatCopy.asrRuntimeMissing
                          : chatCopy.asrFirstUse(modelSizeText, needFfmpeg)}
                      </p>
                    )}
                    {su.installing && (
                      <div className="mb-4">
                        <div className="text-[12px] opacity-70 mb-1">
                          {prog.stage === 'model'
                            ? chatCopy.downloadingModel(pct == null ? '…' : pct + '%')
                            : (chatCopy.asrStages[prog.stage] || chatCopy.asrStages.preparing)}
                        </div>
                        <div className={`h-2 rounded-full overflow-hidden ${'bg-black/10 dark:bg-white/10'}`}>
                          <div className="h-full bg-[#0B57D0] transition-all" style={{ width: (pct == null ? 30 : pct) + '%' }} />
                        </div>
                      </div>
                    )}
                    {su.error && <div className="text-[13px] text-[#EA4335] mb-3">❌ {su.error}</div>}
                    <div className="flex items-center justify-end gap-2">
                      <button type="button" onClick={() => { pendingVoiceAfterIntroRef.current = null; bridge.voice.cancelVoiceAsrSetup?.(); }} disabled={su.cancelling}
                        className={`text-[13px] px-4 py-2 rounded-full ${'bg-[#E1E5EA] hover:bg-[#D3D9E0] dark:bg-[#333537] dark:hover:bg-[#444746]'} ${su.cancelling ? 'opacity-50' : ''}`}>
                        {su.installing ? (su.cancelling ? chatCopy.cancelling : chatCopy.cancelDownload) : chatCopy.cancel}</button>
                      {!su.installing && (
                        <button type="button" onClick={() => bridge.voice.installVoiceAsr?.()} disabled={!su.status?.installable}
                          className={`text-[13px] font-medium px-4 py-2 rounded-full ${'bg-[#0B57D0] text-white hover:bg-[#1967D2] dark:bg-[#A8C7FA] dark:text-[#041E49] dark:hover:bg-[#C2D7FB]'} ${su.status?.installable ? '' : 'opacity-50'}`}>
                          {su.status?.installable ? (needModel ? chatCopy.downloadModel : chatCopy.install) : chatCopy.repairInstall}</button>
                      )}
                    </div>
                  </div>
                </div>
              );
            })()}
            <div className="relative bg-white/80 dark:bg-[#161618]/85 backdrop-blur-2xl border border-black/[0.06] dark:border-white/10 rounded-[28px] shadow-lg focus-within:border-blue-400/50 dark:focus-within:border-blue-500/50 transition-colors px-4 pt-3 pb-2.5">
              <VoiceComposerPillLayer
                voiceInput={voiceInput}
                voiceMode={voiceMode}
                copy={t}
                onCancel={handleVoiceCancel}
                onConfirm={() => handleVoiceTrigger(voiceMode)}
              />
              {sceneCapabilityStatus && (
                <div
                  data-testid="scene-capability-status"
                  className={`mb-2 flex items-center gap-2 rounded-2xl px-3 py-2 text-[13px] ${
                    sceneCapabilityStatus.kind === 'error'
                      ? 'bg-[#FCE8E6] text-[#C5221F] dark:bg-[#3A1F1F] dark:text-[#F28B82]'
                      : sceneCapabilityStatus.kind === 'ready'
                        ? 'bg-[#E6F4EA] text-[#137333] dark:bg-[#10281D] dark:text-[#81C995]'
                        : 'bg-[#E8F0FE] text-[#174EA6] dark:bg-[#1E2B3A] dark:text-[#A8C7FA]'
                  }`}
                >
                  <span className={`h-2 w-2 shrink-0 rounded-full ${
                    sceneCapabilityStatus.kind === 'error'
                      ? 'bg-[#EA4335]'
                      : sceneCapabilityStatus.kind === 'ready'
                        ? 'bg-[#34A853]'
                        : 'bg-[#1A73E8] animate-pulse'
                  }`} />
                  {/* Round-11 m14: no truncate — blocked id lists must stay
                      fully readable (the actionable part was ellipsized). */}
                  <span className="min-w-0 break-words">{sceneCapabilityStatus.text}</span>
                </div>
              )}
              {!scheduledRunContext && !conversationStarted && activeScene && (
                <SceneModeTag
                  scene={activeScene}
                  onClear={handleClearActiveScene}
                  clearLabel={sceneCopy.clear(activeScene.label)}
                />
              )}
              <div className="flex items-center gap-2 mb-0.5">
                <LiveConversationActivityIndicator
                  turn={activeConversationTurn}
                  onRequestAttention={scrollChatToBottom}
                  copy={t.uiConversation}
                />
                {/* 后台 shell 任务胶囊：跟随"处理中"提示行，任务存续期间常驻（轮次结束后仍运行时也保留入口） */}
                <BackgroundTasksIndicator tasks={runningShellTasks} t={t} chatCopy={chatCopy} compact={composerCompact} />
              </div>
              {isMultiAgentReadOnly ? (
                <div
                  role="note"
                  data-testid="multiagent-desktop-only"
                  className="min-h-[48px] px-1 py-3 text-[13px] leading-5 text-[#5F6368] dark:text-[#9AA0A6]"
                >
                  {t.multiAgentDesktopOnly}
                </div>
              ) : (
                <>
              <VoiceEditPreview
                preview={chatVoice.editPreview}
                copy={t}
                onApply={() => chatVoice.applyVoiceEditPreview()}
                onApplyAndSend={() => chatVoice.applyVoiceEditPreview({ send: true })}
                onCancel={chatVoice.cancelVoiceEditPreview}
              />
              <div className="relative">
                <ComposerPopover
                  open={mentionMenuOpen}
                  onClose={() => setMentionDismissedToken(mentionTrigger ? mentionTrigger.token : null)}
                  triggerRef={composerRef}
                  compact={composerCompact}
                  desktopClassName={`absolute bottom-full left-0 mb-2 z-50 w-[320px] max-w-[calc(100vw-24px)] max-h-[320px] overflow-y-auto ${POPOVER_SURFACE}`}
                >
                  <MentionSuspense fallback={null}><SessionMentionMenu
                    candidates={mentionCandidates}
                    selectedIndex={mentionIndex}
                    onSelect={handleSelectMentionCandidate}
                    onHover={(index) => setMentionSelection({ token: mentionTrigger && mentionTrigger.token, index })}
                    copy={t.uiSessionMention}
                  /></MentionSuspense>
                </ComposerPopover>
              </div>
              <textarea
                ref={composerRef}
                data-testid="chat-composer-input"
                value={inputText}
                onChange={e => handleComposerInputChange(e.target.value)}
                onKeyDown={handleKeyDown}
                onPaste={handlePaste}
                maxLength={CHAT_INPUT_MAX_LENGTH}
                placeholder={composerPlaceholder}
                rows={1}
                role="combobox"
                aria-haspopup="listbox"
                aria-expanded={mentionMenuOpen}
                aria-controls="session-mention-listbox"
                aria-activedescendant={
                  mentionMenuOpen && mentionCandidates.length > 0
                    ? `session-mention-option-${mentionCandidates[mentionIndex].sessionId}`
                    : undefined
                }
                className="w-full bg-transparent resize-none outline-none text-gray-800 dark:text-gray-100 text-[16px] leading-relaxed min-h-[48px] overflow-y-auto hide-scrollbar placeholder:text-gray-400 dark:placeholder:text-gray-500"
              />
              <TextareaContextMenu inputRef={composerRef} setValue={setInputText} t={t} />
              {inputLimitReached && (
                <div role="status" aria-live="polite" data-testid="chat-input-limit-notice"
                  className={`px-1 pb-1 text-[12px] ${'text-[#C5221F] dark:text-[#F28B82]'}`}>
                  {t.chatInputLimitReached(CHAT_INPUT_MAX_LENGTH.toLocaleString())}
                </div>
              )}
              <div className="flex items-center justify-between mt-1.5 gap-2">
                <div className="flex items-center gap-1.5 min-w-0 flex-1">
                  <ComposerAttachButton t={t} compact={composerCompact} />
                  {/* Draft-mode workspace selector (matching the code mode draft
                      selector): desktop only + draft mode; the Web bridge lacks
                      sessions.setDraftWorkspace/pickDraftWorkspace and the
                      method-existence guard hides it. bs.draftWorkspacePath is
                      absent in the Web snapshot; || null covers it. */}
                  {!activeSessionId && can('desktopChrome') && bridge.sessions && typeof bridge.sessions.pickDraftWorkspace === 'function' && (
                    <ComposerWorkspaceSelector
                      copy={t.uiChatWorkspace}
                      draftWorkspacePath={(bs && bs.draftWorkspacePath) || null}
                      onPickWorkspace={() => {
                        // Single entry (§2): the in-app "choose workspace"
                        // picker; the system directory dialog is folded into the
                        // picker's "browse for another folder" channel. Hosts
                        // without the picker wired fall back to the old behavior
                        // (test stubs / old hosts). Both branches return a
                        // promise — the selector refreshes recents from the
                        // resolved path (review #484 round-6).
                        if (onOpenWorkspacePicker) {
                          onOpenWorkspacePicker({ lane: 'chat', mode: boundDraftNoticeMode() });
                          return Promise.resolve(null);
                        }
                        return bridge.sessions.pickDraftWorkspace();
                      }}
                      onSelectWorkspace={handleSelectRecentWorkspace}
                      // Grant notice parity (§9.4): the recents channel grants
                      // the picked folder directly (single root), the same
                      // notice weight as the in-app picker rows.
                      grantNotice={workspaceNoticeTone(boundDraftNoticeMode()) === 'restricted'
                        ? t.uiWorkspacePicker.noticeRestricted(1)
                        : t.uiWorkspacePicker.noticeVisibility(1)}
                    />
                  )}
                  {/* Workspace binding indicator for the active session (read-only
                      chip: directory name + full path in title); bound sessions
                      match the code mode safety posture, styled like the draft-mode
                      selector. */}
                  {shouldShowWorkspaceBindingChip({ activeSessionId, sessionBinding: sessionWorkspaceBinding }) && (() => {
                    const activeItem = ((bs && bs.sessions) || []).find(s => s.id === activeSessionId);
                    const keychain = describeKeychain(activeItem && activeItem.workspace_roots);
                    const projectsData = (bs && bs.projectsList) || {};
                    const owningProjectId = resolveSessionProjectId(
                      { id: activeSessionId, workspaceKind: 'bound', workspacePath: sessionWorkspaceBinding },
                      projectsData.projects || [],
                      projectsData.assignments || {},
                    );
                    // Align to project (§9.7): the chat lane goes through the
                    // projects bridge domain; typed ALIGN_* markers map to copy
                    // (codex lane parity). busy is the session's real turn flag.
                    const align = async () => {
                      try {
                        const outcome = await bridge.projects.alignSessionToProject(activeSessionId);
                        // live_push_failed: the stores are written but the
                        // live engine kept the previous (possibly wider) root
                        // set — over-grant must not be silent (review #484
                        // round-9 N2).
                        // Round-10 M2: surface a stale sidecar copy like the
                        // deferred live push (over-grant window, not success).
                        if (outcome && outcome.applied) onNotify && onNotify(outcome.sidecar_stale
                          ? t.uiKeychain.alignSidecarStale
                          : (outcome.live_push_failed ? t.uiKeychain.alignPushDeferred : t.uiKeychain.alignDone));
                        else if (outcome && outcome.reason === 'no_change') onNotify && onNotify(t.uiKeychain.alignNoChange);
                        else if (outcome && outcome.reason === 'write_skipped') onNotify && onNotify(t.uiKeychain.alignWriteSkipped);
                        else if (outcome && outcome.reason === 'no_project') onNotify && onNotify(t.uiKeychain.alignNoProject);
                        // Any other non-applied outcome is unexpected; surface it
                        // instead of failing silently (codex lane parity).
                        else if (onNotify) onNotify(t.uiKeychain.alignFailed);
                      } catch (error) {
                        const message = String((error && error.message) || error || '');
                        if (onNotify) {
                          onNotify(message.startsWith('ALIGN_BUSY') ? t.uiKeychain.alignBusy
                            : (message.startsWith('ALIGN_NO_WORKSPACE') ? t.uiKeychain.alignNoWorkspace : t.uiKeychain.alignFailed));
                        }
                      }
                    };
                    return (
                      <WorkspaceKeychainChip
                        key={activeSessionId}
                        copy={t.uiKeychain}
                        primary={keychain.primary || sessionWorkspaceBinding}
                        additionalCount={keychain.primary ? keychain.additional : 0}
                        roots={keychain.primary ? keychain.roots : [sessionWorkspaceBinding]}
                        canAlign={!!owningProjectId && !!bridge.projects}
                        busy={busy}
                        onAlign={align}
                      />
                    );
                  })()}
                  <ComposerModeChip t={t} bs={bs} compact={composerCompact} onSwitch={handleModeChipSwitch}
                    askOnGuardrail={bs && bs.modeState ? bs.modeState.askOnGuardrail : undefined}
                    askToggleDisabled={!activeSessionId
                      || !(bridge.interaction && typeof bridge.interaction.setAskOnGuardrail === 'function')}
                    autoRowDisabled={!!isWeb}
                    onToggleAskOnGuardrail={handleToggleAskOnGuardrail} />
                  {/* Scheduled run conversations expose no swarm toggle:
                      the backend's swarm_mode_available excludes them (the
                      engine always assembles plain config there), so the
                      entry hides up front instead of erroring on click. */}
                  <React.Suspense fallback={<span className="inline-flex h-[26px] w-16" />}>
                  <ViewErrorBoundary t={t} variant="panel">
                  <ComposerModelSelector t={t} bs={bs} onGotoSettings={onGotoModelSettings || onGotoSettings} compact={composerCompact} multiAgentAvailable={!scheduledRunContext} />
                  </ViewErrorBoundary>
                </React.Suspense>
                  <React.Suspense fallback={<span className="inline-flex h-[26px] w-16" />}>
                  <ViewErrorBoundary t={t} variant="panel">
                  <ComposerToolMenu t={t} onGotoTools={onGotoTools} compact={composerCompact} activeSkill={bs && bs.activeSkill} />
                  </ViewErrorBoundary>
                </React.Suspense>
                  <ComposerKbSelector t={t} bs={bs} compact={composerCompact} />
                </div>
                {hasDraftText && (
                  <button type="button" data-testid="chat-clear-input" onClick={handleClearInput} disabled={!canClearInput} aria-label={t.clearInput} title={t.clearInput}
                    className={`w-9 h-9 shrink-0 rounded-full flex items-center justify-center transition-colors ${
                      canClearInput
                        ? 'text-[#5F6368] hover:bg-black/5 dark:text-[#C4C7C5] dark:hover:bg-white/10'
                        : 'text-gray-400 cursor-not-allowed opacity-60'
                    }`}>
                    <Trash2 size={18} />
                  </button>
                )}
                <VoiceComposerButton
                  refProp={voiceAsrPopoverRef}
                  voiceInput={voiceInput}
                  voiceMode={voiceMode}
                  voiceAsrSetup={voiceAsrSetup}
                  voiceAsrPopoverOpen={voiceAsrPopoverOpen}
                  copy={t}
                  disabled={primaryVoiceDisabled}
                  onClick={handleVoiceClick}
                  onToggleAsrPopover={() => setVoiceAsrPopoverOpen(open => !open)}
                  onCloseAsrPopover={() => setVoiceAsrPopoverOpen(false)}
                  onCancelAsr={() => {
                    setVoiceAsrPopoverOpen(false);
                    // User abandoned the install: clear the pending voice intent so a later
                    // install completion cannot auto-resume the stale intent into a recording
                    // the user never asked for.
                    pendingVoiceAfterIntroRef.current = null;
                    bridge.voice.cancelVoiceAsrSetup?.();
                  }}
                />
                {(() => {
                  // While busy, Stop is always shown (typing mid-generation
                  // must still allow "stop but keep the draft").
                  // The send button while busy = steer into the current turn
                  // (with attachments, local queuing); zap-send moved onto the
                  // queued chips (one per entry), not the send area.
                  // While a voice rewrite preview is open, disable the primary send: sending is
                  // funneled into the preview card (apply and send), so buttons based on
                  // inputText cannot send the raw text or double-send during the preview.

                  const ready = canSend && !sceneCapabilityPreparing && !chatVoice.editPreview;
                  const isQueue = busy && ready;
                  return (
                    <div className="flex items-center gap-1">
                      {busy && (
                        <button type="button" onClick={handleCancel} disabled={cancellingSessionIds.has(activeSessionId)}
                          className="w-9 h-9 shrink-0 rounded-full flex items-center justify-center bg-black/5 dark:bg-white/10 text-[#C5221F] dark:text-[#F28B82] hover:bg-black/10 dark:hover:bg-white/20 disabled:opacity-50 disabled:cursor-not-allowed transition-colors">
                          <StopCircle size={20} />
                        </button>
                      )}
                      {(!busy || hasDraftText || hasReadyAttachment || hasSessionRefs) && (
                        <button type="button" onClick={handleSend} disabled={!ready}
                          aria-label={busy ? t.queueMsg : t.sendMsg}
                          title={busy ? (can('interruptSend') ? t.queueMsgTip : t.queueMsg) : t.sendMsg}
                          className={`w-9 h-9 shrink-0 rounded-full flex items-center justify-center transition-all ${ready ? (isQueue ? 'bg-gradient-to-b from-[#47A1FF] to-[#007AFF] text-white shadow-md ring-2 ring-amber-300 dark:ring-amber-400' : 'bg-gradient-to-b from-[#47A1FF] to-[#007AFF] text-white shadow-md hover:-translate-y-0.5 active:translate-y-0') : 'bg-black/5 dark:bg-white/10 text-gray-400 cursor-not-allowed'}`}>
                          <Send size={17} className="translate-x-[1px]" />
                        </button>
                      )}
                    </div>
                  );
                })()}
              </div>
                </>
              )}
            </div>
            {ctxTokens && ctxTokens.max > 0 && (
              <div className={`mt-1.5 px-5 text-[11px] font-mono ${
                ctxPct >= 0.9 ? 'text-[#C5221F] dark:text-[#F28B82]'
                : ctxPct >= 0.75 ? 'text-[#B06000] dark:text-[#F9AB00]'
                : 'text-[#9AA0A6] dark:text-[#5F6368]'}`}>
                <button
                  type="button"
                  data-testid="chat-ctx-compact"
                  onClick={handleManualCompact}
                  disabled={busy || ctxCompactInFlight}
                  title={ctxCompactInFlight ? t.compactingNow : t.compactNowTip}
                  aria-label={ctxCompactInFlight ? t.compactingNow : `${ctxUsageText}, ${t.compactNowTip}`}
                  className="inline-flex items-center gap-1 hover:underline underline-offset-2 disabled:opacity-50 disabled:cursor-not-allowed transition-opacity">
                  {ctxCompactInFlight ? t.compactingNow : ctxUsageText}
                </button>
              </div>
            )}
            <div className="flex items-center justify-center mt-3">
               <p data-testid="chat-disclaimer" className={`text-[12px] ${'text-[#757575] dark:text-[#8E8E8E]'}`}>{t.disclaimer}</p>
            </div>
            </div>
          </div>
          </div>{/* /对话列 */}

          {pendingChatYoloSwitch && (
            // One-time YOLO confirmation card (global memory) for the first switch of
            // a bound session/draft; confirming continues the switch, cancelling
            // stays in Plan. Mounted outside the conversation column (the card
            // portals itself to body, escaping the composer container's fixed
            // containing block from backdrop-blur — same as the code page).
            <YoloConfirmCard
              theme={theme}
              copy={{
                title: t.uiChatWorkspace.yoloConfirmTitle,
                body: t.uiChatWorkspace.yoloConfirmBody,
                hint: isWeb ? t.uiChatWorkspace.yoloConfirmHintWeb : t.uiChatWorkspace.yoloConfirmHint,
                ok: t.uiChatWorkspace.yoloConfirmOk,
                cancel: t.uiChatWorkspace.yoloConfirmCancel,
              }}
              error={chatYoloConfirmError}
              busy={chatYoloConfirmBusy}
              onConfirm={confirmChatYoloSwitch}
              onCancel={() => {
                // Cancel must dispose the pending continue action, not just
                // close the dialog — keep every invalidation point symmetric
                // so no captured planStuckGo/modeChip outlives its own dialog
                // (the gate now assigns the caller's action unconditionally on
                // open, but the confirm still captures whatever the shared ref
                // holds at click time). Same invalidation convention as the
                // session-switch effect above.
                // The generation bump also discards any confirm still
                // awaiting its save round-trip (round-8 R8-1). The stale
                // error from a failed confirm is cleared too (round-5
                // review minor): without it, cancelling after a failure and
                // re-opening the same session's card repaints the previous
                // attempt's error before any new confirm.
                pendingChatYoloDialogGenRef.current += 1;
                pendingChatYoloSwitchSidRef.current = null;
                pendingChatYoloActionRef.current = null;
                setChatYoloConfirmError('');
                setPendingChatYoloSwitch(false);
              }}
            />
          )}

          {artifactsVisible && artifactsFullscreen && artifactFullscreenPublicationReady && createPortal(
            <div
              className="fixed left-0 right-0 bottom-0 z-[1000] pointer-events-auto"
              style={{ top: can('desktopChrome') ? '36px' : 0 }}
              data-testid="artifact-fullscreen-panel">
              <ViewErrorBoundary t={t} variant="panel">
              <PanelSuspense>
              <LazyArtifactsPanel {...artifactsPanelProps} isFullscreen={true} onToggleFullscreen={() => setArtifactsFullscreen(false)} />
              </PanelSuspense>
              </ViewErrorBoundary>
            </div>,
            document.body
          )}

          {artifactsVisible && !artifactsFullscreen && (
            <RightDockPanel
              panelId="artifact-preview"
              visible={rightDockActivePanelId !== 'browser'}
              activationKey={artifactDockActivation}
              dataTestId="artifact-side-panel"
            >
              <ViewErrorBoundary t={t} variant="panel">
              <PanelSuspense>
                <LazyArtifactsPanel {...artifactsPanelProps} isFullscreen={false} onToggleFullscreen={() => setArtifactsFullscreen(true)} />
              </PanelSuspense>
              </ViewErrorBoundary>
            </RightDockPanel>
          )}
          {subagentPanel && (
            <ViewErrorBoundary t={t} variant="panel">
            <PanelSuspense>
            <LazySubagentTranscriptPanel
              sessionId={activeSessionId}
              initialAgentId={subagentPanel.agentId}
              selectionRequestId={subagentPanel.selectionRequestId}
              t={t}
              language={modelServiceLanguage}
              modelServiceState={chatModelServiceState}
              onClose={closeSubagentPanel}
            />
            </PanelSuspense>
            </ViewErrorBoundary>
          )}
          {/* sched-/agentic_ sessions have no aux chat (the entry button is
              hidden too): switching to one unmounts the panel with the mount
              condition, and switching back to a normal session re-mounts it
              and re-runs ensure automatically. The bridge conjuncts match the
              entry button exactly (round-26 minor M4): the auxChat-domain
              conjunct keeps the panel unreachable on hosts that serve no
              auxChat surface at all (a stale relay host predating the
              domain, or the unavailable-bridge pet window) even if state
              somehow lingers — the web lane itself implements the domain
              fully these days. */}
          {auxChatPanel && activeSessionId && !activeSessionId.startsWith('sched-')
            && !activeSessionId.toLowerCase().startsWith('agentic_')
            && bridge.available && bridge.auxChat && (
            <ViewErrorBoundary t={t} variant="panel">
            <PanelSuspense>
            <LazyAuxChatPanel
              sessionId={activeSessionId}
              activationKey={auxChatPanel.openTick}
              onActiveChange={setAuxChatDockActive}
              t={t}
              theme={theme}
              onClose={closeAuxChatPanel}
            />
            </PanelSuspense>
            </ViewErrorBoundary>
          )}
        </div>
      );
    };

    // ==========================================
    // Chat Bubble (message rendering)
    // ==========================================
const SelectionCopyButton = ({ hostRef, targetRef, t }) => {
      const [selCopy, setSelCopy] = useState({ visible: false, copied: false, text: '', x: 0, y: 0 });
      const hideTimerRef = useRef(null);

      const hideSelectionCopy = useCallback(() => {
        if (hideTimerRef.current) {
          clearTimeout(hideTimerRef.current);
          hideTimerRef.current = null;
        }
        setSelCopy(s => s.visible ? { ...s, visible: false, copied: false } : s);
      }, []);

      const openSelectionCopyMenu = useCallback((event) => {
        const target = targetRef.current;
        const host = hostRef.current;
        if (!target || !host || !window.getSelection) return false;
        const selection = window.getSelection();
        if (!selection || selection.rangeCount === 0) { hideSelectionCopy(); return false; }
        const text = selection.toString();
        if (!text || !text.trim()) { hideSelectionCopy(); return false; }
        if (!selection.anchorNode || !selection.focusNode) { hideSelectionCopy(); return false; }
        if (!target.contains(selection.anchorNode) || !target.contains(selection.focusNode)) {
          hideSelectionCopy();
          return false;
        }
        const hostRect = host.getBoundingClientRect();
        if (!hostRect) { hideSelectionCopy(); return false; }
        const minX = 4;
        const maxX = Math.max(minX, hostRect.width - 100);
        const x = Math.max(minX, Math.min(event.clientX - hostRect.left, maxX));
        const y = Math.max(4, event.clientY - hostRect.top + 8);
        setSelCopy({ visible: true, copied: false, text, x, y });
        return true;
      }, [hideSelectionCopy, hostRef, targetRef]);

      useEffect(() => {
        return () => {
          if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
        };
      }, []);

      useEffect(() => {
        const target = targetRef.current;
        if (!target) return;
        const onContextMenu = (e) => {
          if (openSelectionCopyMenu(e)) {
            e.preventDefault();
            e.stopPropagation();
          } else {
            hideSelectionCopy();
          }
        };
        target.addEventListener('contextmenu', onContextMenu);
        return () => {
          target.removeEventListener('contextmenu', onContextMenu);
        };
      }, [hideSelectionCopy, openSelectionCopyMenu, targetRef]);

      useEffect(() => {
        if (!selCopy.visible) return;
        const onDown = (e) => {
          if (e.target && e.target.closest && e.target.closest('[data-selection-copy-button]')) return;
          hideSelectionCopy();
        };
        const onKey = (e) => { if (e.key === 'Escape') hideSelectionCopy(); };
        document.addEventListener('mousedown', onDown, true);
        document.addEventListener('keydown', onKey, true);
        return () => {
          document.removeEventListener('mousedown', onDown, true);
          document.removeEventListener('keydown', onKey, true);
        };
      }, [hideSelectionCopy, selCopy.visible]);

      const onCopy = () => {
        copyClipboardText(selCopy.text).then(function (ok) {
          if (!ok) return;
          setSelCopy(s => ({ ...s, copied: true }));
          if (hideTimerRef.current) clearTimeout(hideTimerRef.current);
          hideTimerRef.current = setTimeout(function () {
            hideTimerRef.current = null;
            hideSelectionCopy();
          }, 900);
        });
      };

      if (!selCopy.visible) return null;
      return (
        <button
          type="button"
          data-selection-copy-button="true"
          title={selCopy.copied ? t.copied : t.copyMsg}
          onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); }}
          onClick={(e) => { e.preventDefault(); e.stopPropagation(); onCopy(); }}
          className={`absolute z-30 h-9 min-w-[92px] px-3 rounded-[10px] flex items-center justify-start gap-2 text-[13px] font-medium shadow-lg backdrop-blur transition-colors ${
            'bg-white text-[#1F1F1F] hover:bg-[#F8FAFF] border border-black/10 dark:bg-[#2B2C2F] dark:text-[#E3E3E3] dark:hover:bg-[#34363A] dark:border-white/10'
          }`}
          style={{ left: selCopy.x + 'px', top: selCopy.y + 'px' }}
        >
          {selCopy.copied ? <Check size={13} className="text-[#34C759]" /> : <Copy size={13} />}
          <span>{selCopy.copied ? t.copied : t.copyMsg}</span>
        </button>
      );
    };

const TextareaContextMenu = ({ inputRef, setValue, t }) => {
      const [menu, setMenu] = useState({ visible: false, x: 0, y: 0, canCopy: false });

      const closeMenu = useCallback(() => {
        setMenu(m => m.visible ? { ...m, visible: false } : m);
      }, []);

      const selectedText = useCallback(() => {
        const el = inputRef.current;
        if (!el) return '';
        const start = typeof el.selectionStart === 'number' ? el.selectionStart : 0;
        const end = typeof el.selectionEnd === 'number' ? el.selectionEnd : start;
        return start === end ? '' : String(el.value || '').slice(start, end);
      }, [inputRef]);

      const replaceSelection = useCallback((text) => {
        const el = inputRef.current;
        if (!el || !text) return;
        const raw = String(el.value || '');
        const start = typeof el.selectionStart === 'number' ? el.selectionStart : raw.length;
        const end = typeof el.selectionEnd === 'number' ? el.selectionEnd : start;
        const next = raw.slice(0, start) + text + raw.slice(end);
        const cursor = start + text.length;
        setValue(next);
        requestAnimationFrame(function () {
          el.focus();
          try { el.setSelectionRange(cursor, cursor); } catch { /* cursor positioning failure is ignorable */ }
        });
      }, [inputRef, setValue]);

      useEffect(() => {
        const el = inputRef.current;
        if (!el) return;
        const openMenu = (e) => {
          e.preventDefault();
          e.stopPropagation();
          const start = typeof el.selectionStart === 'number' ? el.selectionStart : 0;
          const end = typeof el.selectionEnd === 'number' ? el.selectionEnd : start;
          const menuW = 136;
          const menuH = 116;
          const x = Math.max(6, Math.min(e.clientX, window.innerWidth - menuW - 6));
          const y = Math.max(6, Math.min(e.clientY, window.innerHeight - menuH - 6));
          setMenu({ visible: true, x, y, canCopy: start !== end });
        };
        const onContextMenu = (e) => openMenu(e);
        const onMouseDown = (e) => { if (e.button === 2) openMenu(e); };
        el.addEventListener('contextmenu', onContextMenu, true);
        el.addEventListener('mousedown', onMouseDown, true);
        return () => {
          el.removeEventListener('contextmenu', onContextMenu, true);
          el.removeEventListener('mousedown', onMouseDown, true);
        };
      }, [inputRef]);

      useEffect(() => {
        if (!menu.visible) return;
        const onDown = (e) => {
          if (e.target && e.target.closest && e.target.closest('[data-textarea-context-menu]')) return;
          closeMenu();
        };
        const onKey = (e) => { if (e.key === 'Escape') closeMenu(); };
        const onScrollOrResize = () => closeMenu();
        document.addEventListener('mousedown', onDown, true);
        document.addEventListener('keydown', onKey, true);
        window.addEventListener('resize', onScrollOrResize);
        window.addEventListener('scroll', onScrollOrResize, true);
        return () => {
          document.removeEventListener('mousedown', onDown, true);
          document.removeEventListener('keydown', onKey, true);
          window.removeEventListener('resize', onScrollOrResize);
          window.removeEventListener('scroll', onScrollOrResize, true);
        };
      }, [closeMenu, menu.visible]);

      const menuItemCls = (disabled) => `w-full h-9 px-3 flex items-center gap-2 text-left text-[13px] transition-colors ${
        disabled
          ? 'text-black/30 cursor-not-allowed dark:text-white/30'
          : 'text-[#1F1F1F] hover:bg-black/[0.06] dark:text-[#E3E3E3] dark:hover:bg-white/10'
      }`;

      const selectAll = () => {
        const el = inputRef.current;
        if (!el) return;
        el.focus();
        el.select();
        closeMenu();
      };

      const copySelected = () => {
        const tx = selectedText();
        if (!tx) return;
        copyClipboardText(tx).then(function () { closeMenu(); });
      };

      const pasteText = () => {
        readClipboardText().then(function (tx) {
          replaceSelection(tx);
          closeMenu();
        });
      };

      if (!menu.visible) return null;
      return createPortal((
        // biome-ignore lint/a11y/noStaticElementInteractions: context-menu positioning container; preventDefault avoids blur; menu items are real buttons
        <div
          data-textarea-context-menu="true"
          className={`w-[136px] overflow-hidden rounded-[12px] py-1 shadow-xl backdrop-blur border ${
            'bg-white border-black/10 dark:bg-[#2B2C2F] dark:border-white/10'
          }`}
          style={{ position: 'fixed', zIndex: 9999, left: menu.x + 'px', top: menu.y + 'px' }}
          onMouseDown={(e) => { e.preventDefault(); e.stopPropagation(); }}
        >
          <button type="button" className={menuItemCls(false)} onClick={selectAll}>
            <span className="w-4 text-center text-[12px]">A</span><span>{t.selectAllMsg}</span>
          </button>
          <button type="button" disabled={!menu.canCopy} className={menuItemCls(!menu.canCopy)} onClick={copySelected}>
            <Copy size={14} /><span>{t.copyMsg}</span>
          </button>
          <button type="button" className={menuItemCls(false)} onClick={pasteText}>
            <ClipboardList size={14} /><span>{t.pasteMsg}</span>
          </button>
        </div>
      ), document.body);
    };

const UserBubble = ({ item, sessionId, editable, t, conversationVariant, onOpenSessionMention = null, knownSessionMentionIds = null, sessionMentionDisabled = false }) => {
  // The mention injection block (prepended at send, see session-mention.js) is
  // stripped into reference cards + body at render time; the editor holds the
  // body without the block and commit rebuilds it from the original refs, so
  // users cannot accidentally edit the JSON contract line. Parsed refs pass
  // the shared choke point — dirty history (e.g. thousands of refs) must not
  // blow up the cards UI or the edit-resend rebuild.
  // A delivered cross-session message (features/messaging) carries the
  // sender header block; parse it first to render the sender card above
  // the text — the body itself is then rendered verbatim (round-4 A2:
  // sender-controlled content must not feed the mention/attachment
  // parsers).
  const messageSplit = splitSessionMessageBlock(item.text);
  // A delivered body is sender-controlled content (round-4 A2): feeding it
  // into the mention/attachment parsers would render attacker-forged
  // reference cards and attachment chips as first-party UI, and an
  // edit-resend would re-serialize them into the receiver's own injection
  // block. A delivered message renders its body verbatim — no mention
  // parsing, no attachment splitting; the titler-side chaining is
  // strip-only and stays correct either way.
  const delivered = Boolean(messageSplit.sender);
  const mentionSplit = delivered
    ? { refs: [], text: messageSplit.text }
    : splitSessionMentionBlock(messageSplit.text);
  const mentionRefs = delivered ? [] : dedupeSessionRefs(mentionSplit.refs);
      const unified = conversationVariant === 'unified';
      const deliveryState = item.deliveryState || '';
      const sceneDisplay = pinvouSceneDisplay(item.pinvouScene, t.uiChat.sceneModes);
      const SceneIcon = sceneDisplay && sceneDisplay.Icon;
      const [editing, setEditing] = useState(false);
      const [val, setVal] = useState(mentionSplit.text);
      const [copied, copyToClipboard] = useCopyFlash();
      // Edit-resend keeps layer 2 of the feature gate: with the feature off
      // only the body is resent — the injection block is never re-injected.
      function commit() {
        const tx = val.trim();
        setEditing(false);
        if (!tx || !bridge.available) return;
        // Round-6 R1: a delivered message's replacement turn PRESERVES the
        // sender-header provenance — re-prepend the original header so the
        // edited turn re-parses as delivered and its body keeps rendering
        // verbatim (no parser re-arming for ANY shape: leading mention
        // blocks, attachment-marker tails, or nested sender headers are all
        // inert once the delivered branch stays engaged). Stripping shapes
        // one by one was the round-5 approach and missed two of them.
        const outgoing = !sessionMentionDisabled && mentionRefs.length
          ? buildSessionMentionBlock(mentionRefs) + tx
          : delivered && messageSplit.sender
            ? buildSessionMessageBlock(messageSplit.sender, tx)
            : tx;
        bridge.interaction.editLastTurn(outgoing);
      }
      function copyText() {
        // Copy the body for the user: strip the mention injection block (a
        // machine contract, not human-written content); useCopyFlash is the
        // upstream-unified copy feedback hook (#539 series), replacing the
        // original hand-rolled setCopied.
        /** @type {(key: string, text: string) => boolean} */ (copyToClipboard)('user-bubble', mentionSplit.text || '');
      }
      function retryDelivery() {
        if (!item.clientMessageId || !bridge.available || !bridge.chat.retryFirstTurn) return;
        bridge.chat.retryFirstTurn(item.clientMessageId);
      }
      if (editing) {
        return (
          <div className="flex justify-end min-w-0 max-w-full">
            <div className="max-w-[85%] w-full min-w-0">
              {/* biome-ignore lint/a11y/noAutofocus: focus the editor immediately on entering message-edit mode; focus is the edit intent */}
              <textarea autoFocus value={val} onChange={e => setVal(e.target.value)}
                rows={Math.min(6, Math.max(1, val.split('\n').length))}
                onKeyDown={e => { if (isPlainEnter(e)) { e.preventDefault(); commit(); } else if (e.key === 'Escape') { setEditing(false); setVal(mentionSplit.text); } }}
                className={`w-full min-w-0 max-w-full break-words [overflow-wrap:anywhere] rounded-[16px] px-4 py-2 text-[15px] outline-none ${
                  unified
                    ? 'bg-[#E9EEF6] text-[#1F1F1F] dark:bg-[#2A2B2E] dark:text-[#E3E3E3]'
                    : 'bg-[#D3E3FD] text-[#1F1F1F] dark:bg-[#004A77] dark:text-[#E3E3E3]'
                }`} />
              <div className="flex gap-2 justify-end mt-1">
                <button type="button" className={cardBtnCls()} onClick={() => { setEditing(false); setVal(mentionSplit.text); }}>{t.cpCancel}</button>
                <button type="button" className={cardBtnCls('primary')} onClick={commit}>{t.resend}</button>
              </div>
            </div>
          </div>
        );
      }
      if (item.pinvouTransfer) {
        const isWu = item.pinvouTransfer === '悟';
        const tintCls = isWu
          ? 'text-[#1967D2] dark:text-[#8AB4F8]'
          : 'text-[#7C3AED] dark:text-[#D0BCFF]';
        const tintBg = isWu
          ? 'bg-[#1A73E8]/[0.06] dark:bg-[#1A73E8]/10'
          : 'bg-[#7C3AED]/[0.07] dark:bg-[#D0BCFF]/10';
        return (
          <div className="flex justify-end min-w-0 max-w-full">
            <div className="max-w-[85%] min-w-0">
              <div className={`flex items-center justify-end gap-1 mb-1 text-[11px] font-medium ${tintCls}`}>
                <span>{isWu ? '✨' : '📋'}</span><span>{t.uiChatExtra.transferRevision(item.pinvouTransfer)}</span>
              </div>
              <div className={`min-w-0 max-w-full break-words [overflow-wrap:anywhere] px-5 py-3 rounded-[20px] text-[15px] leading-relaxed whitespace-pre-wrap ${tintBg} text-[#1F1F1F] dark:text-[#E3E3E3]`}>{item.text}</div>
            </div>
          </div>
        );
      }
      const actBtn = 'text-[#9AA0A6] hover:text-[#444746] hover:bg-black/[0.06] dark:text-[#8E8E8E] dark:hover:text-[#E3E3E3] dark:hover:bg-white/10';
      // 附件行拆出正文,附件以独立小气泡显示在正文气泡上方(纯附件消息只显示附件气泡)
      const { text: bodyText, attachments: attachmentNames } = delivered
        ? { text: mentionSplit.text, attachments: [] }
        : splitAttachmentLine(mentionSplit.text);
      return (
        <div className="flex justify-end group min-w-0 max-w-full">
          <div className="flex flex-col items-end max-w-[85%] min-w-0 max-w-full">
            {messageSplit.sender && (
              // Legacy-timeline render-item paths pass no onOpenSession: the
              // card deliberately renders its non-interactive (alive) arm
              // there instead of a dead-looking pill. Wire the callback into
              // that path only after confirming user turns reach it.
              <ViewErrorBoundary t={t} variant="panel">
                <React.Suspense fallback={null}>
                  <LazySessionMessageCard
                    sender={messageSplit.sender}
                    knownSessionIds={knownSessionMentionIds}
                    onOpenSession={onOpenSessionMention}
                    copy={t.uiSessionMessage}
                  />
                </React.Suspense>
              </ViewErrorBoundary>
            )}


            <MentionSuspense fallback={null}><SessionMentionCards
              refs={mentionRefs}
              knownSessionIds={knownSessionMentionIds}
              onOpenSession={onOpenSessionMention}
              copy={t.uiSessionMention}
              disabled={sessionMentionDisabled}
              disabledNotice={t.uiSessionMention.disabledNotice}
            /></MentionSuspense>
            {attachmentNames.length > 0 && (
              <div className={`flex max-w-full flex-wrap justify-end gap-1.5 ${bodyText ? 'mb-1.5' : ''}`}>
                {attachmentNames.map((name, index) => {
                  return (
                    <ConversationAttachmentBubble
                      key={`${name}-${index}`}
                      name={name}
                      displayText={item.text}
                      messageIndex={item.messageIndex}
                      attachmentIndex={index}
                      sessionId={sessionId}
                      copyText={copyClipboardText}
                      labels={{
                        open: t.attachmentOpen,
                        download: t.attachmentDownload,
                        copyAddress: t.attachmentCopyAddress,
                        copyName: t.attachmentCopyName,
                        reveal: t.attachmentReveal,
                      }}
                    />
                  );
                })}
              </div>
            )}
            {bodyText && <div className={`min-w-0 max-w-full break-words [overflow-wrap:anywhere] px-4 py-3 rounded-[20px] rounded-br-md text-[14px] leading-6 whitespace-pre-wrap ${
              unified
                ? 'bg-[#E9EEF6] text-[#1F1F1F] dark:bg-[#2A2B2E] dark:text-[#E3E3E3]'
                : 'bg-[#D3E3FD] text-[#1F1F1F] dark:bg-[#004A77] dark:text-[#E3E3E3]'
            }`}>
              {sceneDisplay && (
                <span
                  data-testid="user-message-scene-tag"
                  className={`mr-2 inline-flex align-middle items-center gap-1 rounded-full px-2 py-0.5 text-[12px] font-semibold leading-5 ${
                    'bg-black text-white dark:bg-black/35'
                  }`}
                >
                  {/* eslint-disable-next-line react-hooks/static-components -- SceneIcon is an existing icon component from scene metadata, not a stateful component created during render */}
                  {SceneIcon && <SceneIcon size={14} className="shrink-0" />}
                  <span>{sceneDisplay.label}</span>
                </span>
              )}
              {bodyText}
            </div>}
            {deliveryState && (
              <div data-testid={`message-delivery-${deliveryState}`} title={item.deliveryError || undefined} className={`mt-1 flex items-center gap-1.5 pr-1 text-[11px] ${
                deliveryState === 'failed' || deliveryState === 'unknown'
                  ? 'text-[#C5221F] dark:text-[#F28B82]'
                  : deliveryState === 'accepted'
                    ? 'text-[#188038] dark:text-[#81C995]'
                    : 'text-[#747775] dark:text-[#9AA0A6]'
              }`}>
                {deliveryState === 'sending' && <span className="h-1.5 w-1.5 rounded-full bg-current animate-pulse" />}
                <span>
                  {deliveryState === 'sending'
                    ? t.messageSending
                    : deliveryState === 'accepted'
                      ? t.messageAccepted
                      : deliveryState === 'unknown'
                        ? t.messageOutcomeUnknown
                        : t.messageFailed}
                </span>
                {deliveryState === 'failed' && (
                  <button type="button" onClick={retryDelivery} className="font-medium underline underline-offset-2">
                    {t.resend}
                  </button>
                )}
              </div>
            )}
            {/* iOS 风操作条：hover 气泡时下方浮现；窄屏无 hover，常显保证触屏可达。复制=所有 query；编辑重发=仅最新(editable)。 */}
            <div className="flex items-center gap-0.5 mt-1 pr-1 opacity-0 group-hover:opacity-100 max-sm:opacity-100 transition-opacity duration-150">
              <button type="button" title={copied ? t.copied : t.copyMsg} onClick={copyText}
                className={`w-7 h-7 rounded-lg flex items-center justify-center transition-colors ${actBtn}`}>
                {copied ? <Check size={14} className="text-[#34C759]" /> : <Copy size={14} />}
              </button>
              {editable && !deliveryState && (
                <button type="button" title={t.editResend} onClick={() => { setVal(mentionSplit.text); setEditing(true); }}
                  className={`w-7 h-7 rounded-lg flex items-center justify-center transition-colors ${actBtn}`}>
                  <Edit2 size={14} />
                </button>
              )}
            </div>
          </div>
        </div>
      );
    };

    // ③ 卡牌制造专家: 从助手消息渲染后的 html 里抠出 ```persona-card 草稿块 → 解析成卡。
    function htmlUnescape(s) {
      return String(s).replaceAll('&lt;','<').replaceAll('&gt;','>').replaceAll('&quot;','"').replaceAll(/&#(?:39|x27);/gi,"'").replaceAll('&amp;','&');
    }
    function highlightedCodeText(s) {
      return htmlUnescape(String(s).replaceAll(/<\/?span\b[^>]*>/gi, ''));
    }
    function asDraft(d) {
      if (!d || typeof d !== 'object' || !d.name || !d.body) return null;
      const dept = (d.dept && DEPT_ORDER.includes(d.dept)) ? d.dept : 'specialized';
      return { name: d.name, dept, emoji: d.emoji || '🃏', color: d.color || '', description: d.description || '', body: d.body };
    }
    function asScheduledTaskDraft(d) {
      if (!d || typeof d !== 'object' || !d.name || !d.prompt || !d.rrule) return null;
      return {
        name: String(d.name),
        prompt: String(d.prompt),
        rrule: String(d.rrule),
        mode: 'yolo',
        paused: !!d.paused,
      };
    }
    // 扫所有 ```代码块,任何能解析成「含 name+body 的 JSON」的就当卡牌草稿。
    // 不强求 ```persona-card 标签 —— 小模型常打 ```json 或不打标签,放宽识别更鲁棒。
    // 形状校验(name+body)避免把别的 JSON 误判成草稿。明确 persona-card 标签的优先。
    // 返回 { draft, html }:html 是把那段原始 JSON 块抹掉后的版本(用户只看友好草稿卡,不看机器载荷)。
    // Shared <pre><code> scan skeleton for the three protocol blocks (persona-card /
    // scheduled-task-draft / card-question): per block, take the code text and validate it
    // via validate(parseLooseJson(raw)); return { payload, html } with html stripped of the
    // chosen raw block. Priority: the first explicitly tagged block (tagPattern hit on the
    // <pre>/<code> attributes) wins immediately; otherwise fall back to the first parseable
    // block. With taggedOnly, only tagged blocks count — no first-block fallback (card-question's
    // existing semantics). A validate throw (non-JSON block) is treated as a skip: parseLooseJson
    // itself never throws; this catches unexpected exceptions from custom validate, matching the
    // old persona-side try/catch.
    function scanProtocolCodeBlocks(html, { tagPattern, validate, taggedOnly = false }) {
      const miss = { payload: null, html };
      if (!html) return miss;
      if (taggedOnly ? !tagPattern.test(html) : !html.includes('{')) return miss;
      const re = /<pre([^>]*)>\s*<code([^>]*)>([\s\S]*?)<\/code>\s*<\/pre>/g;
      let m; let chosen = null; let chosenPayload = null;
      // biome-ignore lint/suspicious/noAssignInExpressions: assignment doubles as the loop condition; refactoring hurts readability
      while ((m = re.exec(html))) {
        const tagged = tagPattern.test(m[1] + m[2]);
        if (taggedOnly && !tagged) continue;
        const raw = highlightedCodeText(m[3]).trim();
        if (raw.charAt(0) !== '{') continue;
        let payload = null;
        try {
          payload = validate(parseLooseJson(raw));
        } catch { /* 非 JSON 块,跳过 */ }
        if (!payload) continue;
        if (tagged) { chosen = m[0]; chosenPayload = payload; break; } // tagged block wins
        if (chosenPayload) {
          continue;
        }

        chosen = m[0]; chosenPayload = payload;
      }
      if (!chosenPayload) return miss;
      return { payload: chosenPayload, html: html.replace(chosen, '') };
    }
    function parsePersonaDraft(html) {
      const { payload, html: rest } = scanProtocolCodeBlocks(html, {
        tagPattern: /persona-card/i,
        validate: asDraft,
      });
      return { draft: payload, html: rest };
    }
    function parseScheduledTaskDraft(html) {
      const { payload, html: rest } = scanProtocolCodeBlocks(html, {
        tagPattern: /scheduled-task-draft/i,
        validate: asScheduledTaskDraft,
      });
      return { draft: payload, html: rest };
    }
    // 卡牌制造专家追问时,若问题有可选项,会输出一个 ```card-question 块 {question, options[]}。
    // 抠出来 → 渲染成可点击的 iOS 选项卡;点选项即把它作为回答发送。返回 { q, html(抹掉块) }。
    function parseCardQuestion(html) {
      const { payload, html: rest } = scanProtocolCodeBlocks(html, {
        tagPattern: /card-question/i,
        taggedOnly: true,
        validate: (d) => {
          if (!d || !d.question || !Array.isArray(d.options)) return null;
          const opts = d.options.filter(function (o) { return typeof o === 'string' && o.trim(); });
          return opts.length ? { question: String(d.question), options: opts } : null;
        },
      });
      return { q: payload, html: rest };
    }
    // 点选项时实际发送的回答:取"短标签 —— 说明"里的短标签;没分隔符就发整句。
    function optionAnswer(opt) {
      // eslint-disable-next-line sonarjs/super-linear-regex -- separator alternation is ordered longest-first; input is short option text, so backtracking is bounded and intentional
      const s = String(opt).split(/\s*(?:——|—|::|:|：|\(|（)/)[0].trim();
      return s || String(opt).trim();
    }
    // 流式中: JSON 还没闭合无法解析,把正在生成的卡牌/选项代码块折叠成占位,避免原始 JSON 一直刷屏。
    function hideStreamingDraft(html, label) {
      if (!html) return html;
      let m = /<pre[^>]*>\s*<code[^>]*(?:persona-card|card-question|scheduled-task-draft)[\s\S]*$/i.exec(html); // persona-card / card-question / scheduled-task-draft 标签块(到末尾)
      if (!m) m = /<pre[^>]*>\s*<code[^>]*>\s*\{[\s\S]*?(?:name|&quot;name|rrule|&quot;rrule)[\s\S]*$/i.exec(html); // 兜底: 以 { 开头且含 name / rrule 的块
      if (!m) return html;
      return html.slice(0, m.index) + '<div style="margin-top:.5em;opacity:.7;font-size:13px">' + (label || '…') + '</div>';
    }

    // eslint-disable-next-line sonarjs/cognitive-complexity -- legacy bubble dispatches rendering by message type; split refactor tracked separately
    const ChatBubble = React.memo(function ChatBubble({ item, sessionId, theme, onPrefill, onSend, editable, onOpenEditor, t, isLatestArtifact, allowScheduledTaskDraft, conversationVariant, showAssistantActions = true, onPlanStuckGo, onOpenSessionMention = null, knownSessionMentionIds = null, sessionMentionDisabled = false }) {
      const chatCopy = t.uiChat;
      // 后端持久化的记忆状态值是固定中文数据，仅在 UI 边界映射为当前语言；未识别值原样透传
      const memoryStatusLabels = getMemoryStatusLabels(t);
      const localizedMemoryStatus = (label) => memoryStatusLabels[label] || label;
      const assistantSelectionHostRef = useRef(null);
      const assistantSelectionTargetRef = useRef(null);
      // 懒加载语言注册完成会 bump 版本号:legacy assistant 气泡由 item.text 现算
      // markdown(见下),订阅版本号让注册后本组件重渲染,历史消息恢复高亮。
      const syntaxVersion = useSyncExternalStore(subscribeSyntaxHighlight, getSyntaxHighlightVersion);
      // The exact string the assistant bubble injects (assistant branch below)
      // plus its parsed bubbles, hoisted here so the no-deps effect below can
      // hand the stream-fade pass the html React actually compares against:
      // when the string is unchanged React skipped the write and the pass can
      // skip its whole-tree walk. Both parse calls are per-item caches (see
      // renderLegacyMarkdownCached / parseAssistantBubblesCached), so this is a
      // cache hit for renders that reach the branch and a no-op for other item
      // types.
      const assistantHtml = item.type === 'assistant'
        ? ((!item.streaming && item.text)
          ? renderLegacyMarkdownCached(item, item.text, syntaxVersion)
          : (item.html || ''))
        : null;
      const assistantDraftLabel = item.type === 'assistant'
        ? (/scheduled-task-draft/.test(assistantHtml) ? t.uiChatExtra.draftingScheduled : (t && t.cpDesigning))
        : null;
      const assistantStreaming = !!item.streaming;
      const copyLabels = codeBlockCopyLabels(t.uiConversation);
      const assistantParsed = item.type === 'assistant'
        ? parseAssistantBubblesCached(item, assistantHtml, assistantStreaming, allowScheduledTaskDraft, assistantDraftLabel)
        : null;
      // The transform is pure in this tuple. Stable policy identity lets text-
      // only deltas skip work while source/policy changes still revalidate
      // equal HTML rather than lending controls to another source block.
      const assistantSourceTransform = useCallback(html => parseAssistantBubbles(null, html, assistantStreaming,
        allowScheduledTaskDraft, assistantDraftLabel).cq.html || '',
      [assistantStreaming, allowScheduledTaskDraft, assistantDraftLabel]);
      // The first empty streaming frame has no target div. Re-run after every
      // commit so the later mount is reconciled before paint. Retain existing
      // code controls and install controls only for newly rendered blocks.
      useLayoutEffect(() => {
        if (item.type !== 'assistant') return;
        return commitRichTextFrame(assistantSelectionTargetRef.current, assistantParsed.cq.html || '', {
          streaming: assistantStreaming,
          copyLabels,
          markdownSource: assistantStreaming ? item.htmlSource : item.text,
          sourceHtmlFiltered: assistantParsed.cq.html !== assistantHtml,
          sourceHtmlTransform: assistantSourceTransform,
        });
      });

      if (item.type === 'artifact_card') return <ArtifactCard item={item} t={t} isLatest={isLatestArtifact} />;
      if (item.type === 'plan_card') return <PlanCard item={item} t={t} onPrefill={onPrefill} />;
      if (item.type === 'plan_stuck') return <PlanStuckCard item={item} t={t} onGo={onPlanStuckGo} />;
      if (item.type === 'careful_blocked') return <CarefulBlockedCard item={item} t={t} />;
      if (item.type === 'approval') return <ApprovalCard item={item} t={t} />;
      if (item.type === 'user_input') return <UserInputCard item={item} t={t} />;
      if (item.type === 'user') {
        return <UserBubble item={item} sessionId={sessionId} editable={editable} t={t} conversationVariant={conversationVariant} onOpenSessionMention={onOpenSessionMention} knownSessionMentionIds={knownSessionMentionIds} sessionMentionDisabled={sessionMentionDisabled} />;
      }

      if (item.type === 'card_creator_intro') {
        return (
          <div className="flex justify-start" style={{ fontFamily:'-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Microsoft YaHei", sans-serif' }}>
            <div className="rounded-[14px] px-4 py-3 max-w-[440px] text-[15px] font-medium" style={{ background: theme === 'dark' ? '#1C1C1E' : '#F2F2F7', color: theme === 'dark' ? '#fff' : '#000' }}>{t.cpIntroTitle}</div>
          </div>
        );
      }

      if (item.type === 'assistant') {
        if (item.streaming && !item.html) return null; // 空流式气泡交给 ThinkingBubble 表示
        // 旧会话(legacy)的 assistant 气泡由 item.text 现算 markdown:懒语言注册后
        // (ChatBubble 顶部订阅 syntaxVersion 触发重渲染)历史消息恢复高亮——若
        // 沿用冻结的 item.html,首次渲染时未注册的语言将永久纯文本。现算结果按
        // item 缓存(见 renderLegacyMarkdownCached),重渲染零解析成本。流式消息仍
        // 走 item.html(增量渲染管线);仅存 html 无 text 的旧消息无法现算,保持
        // 原样(其语言在启动核心集内,不受懒注册影响)。解析在组件顶部完成
        // (assistantParsed,供上方 effect 复用同一 html 身份),此处只取结果。
        const { pd, cq } = assistantParsed;
        const assistantCopyAvailable = !item.streaming
          && [item.text, item.html].some(value => String(value || '').trim());
        // 草稿是否已存入(按名字在已加载的卡池里找同名自制卡 → 派生"已存入",免单独持久化)
        const draftSaved = pd.draft && bridge.available && bridge.personas.getPersonas
          && bridge.personas.getPersonas().some(function(c){ return c && c.source === 'user' && c.name === pd.draft.name; });
        return (
          <div className="flex justify-start">
            <div ref={assistantSelectionHostRef} className={`relative ${cq.q ? 'w-full' : 'max-w-[95%]'} light-code dark-code`}>
              {/* biome-ignore lint/a11y/useKeyWithClickEvents: link-intercept layer; keyboard path handled by the rendered <a>'s own focus */}
              {/* biome-ignore lint/a11y/noStaticElementInteractions: static rich-text container; onClick only intercepts links to open the external browser */}
              <div
                ref={assistantSelectionTargetRef}
                className={`msg-md text-[15px] leading-relaxed ${item.streaming ? 'streaming-cursor' : ''} ${'text-[#1F1F1F] dark:text-[#E3E3E3]'}`}
                onClick={(e) => {
                  const copyButton = findCodeCopyButton(e.target);
                  if (copyButton) {
                    e.preventDefault();
                    copyCodeBlockFromButton(copyButton, { labels: copyLabels });
                    return;
                  }
                  // 聊天里的链接(如飞书授权 URL)点击 → 走系统浏览器,别导航主窗口/不可点。
                  const a = e.target && e.target.closest && e.target.closest('a[href]');
                  if (!a) return;
                  const href = a.getAttribute('href') || '';
                  if (/^https?:\/\//i.test(href)) {
                    e.preventDefault();
                    openChatExternalUrl(href);
                  }
                }}
              />
              <SelectionCopyButton hostRef={assistantSelectionHostRef} targetRef={assistantSelectionTargetRef} t={t} />
              {cq.q ? (
                <div className="mt-2 w-full" style={{ fontFamily:'-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Microsoft YaHei", sans-serif' }}>
                  <div className="text-[14px] font-medium mb-2" style={{ color: theme === 'dark' ? '#fff' : '#000' }}>{cq.q.question}</div>
                  <div className="rounded-[14px] overflow-hidden" style={{ background: theme === 'dark' ? '#1C1C1E' : '#fff', border: theme === 'dark' ? 'none' : '0.5px solid rgba(60,60,67,.12)' }}>
                    {cq.q.options.map((opt, i) => (
                      <button type="button" key={i} onClick={()=> onSend && onSend(optionAnswer(opt))}
                        className="w-full flex items-center gap-3 px-4 py-3 text-left transition-opacity active:opacity-60 hover:opacity-90"
                        style={i ? { borderTop: '0.5px solid ' + (theme === 'dark' ? 'rgba(84,84,88,.45)' : 'rgba(60,60,67,.12)') } : undefined}>
                        <span className="text-[15px] shrink-0 text-right" style={{ color: '#8E8E93', width: 15, fontVariantNumeric: 'tabular-nums' }}>{i + 1}</span>
                        <span className="text-[15px] flex-1 min-w-0" style={{ color: theme === 'dark' ? '#fff' : '#000' }}>{opt}</span>
                        <ChevronRight size={16} className="shrink-0" style={{ color: '#C7C7CC' }} />
                      </button>
                    ))}
                  </div>
                </div>
              ) : null}
              {pd.draft ? (
                <div className="mt-2 rounded-[14px] p-3 flex items-center gap-3 max-w-[460px]" style={{ background: theme === 'dark' ? '#1C1C1E' : '#F2F2F7' }}>
                  <AppIcon card={pd.draft} cls="w-11 h-11 rounded-[12px]" fb={22} />
                  <div className="min-w-0 flex-1">
                    <div className="text-[15px] font-semibold leading-snug truncate" style={{ color: theme === 'dark' ? '#fff' : '#000' }}>{pd.draft.name}</div>
                    <div className="text-[13px] truncate" style={{ color: theme === 'dark' ? 'rgba(235,235,245,.6)' : 'rgba(60,60,67,.6)' }}>{pd.draft.description || deptLabelFor(t, pd.draft.dept)}</div>
                  </div>
                  {draftSaved
                    ? <span className="shrink-0 inline-flex items-center gap-1 h-8 px-1 text-[13px] font-medium" style={{ color:'#8E8E93' }} title={t.cpDraftSavedTitle}><Check size={15} strokeWidth={2.5} style={{ color:'#34C759' }} />{t.cpDraftSaved}</span>
                    : <button type="button" onClick={()=> onOpenEditor && onOpenEditor(pd.draft)} className="shrink-0 px-4 h-8 rounded-full text-[13px] font-semibold text-white" style={{ background: theme === 'dark' ? '#0A84FF' : '#007AFF' }} title={t.cpDraftViewTitle}>{t.cpDraftView}</button>}
                </div>
              ) : null}
              {showAssistantActions && assistantCopyAvailable && <AssistantMessageFooter>
                <AssistantMessageActions
                  resolveText={() => assistantItemCopyText(item, { allowScheduledTaskDraft })}
                  copy={t.uiConversation}
                />
                {item.time && <span className={`text-[11px] ${'text-[#757575] dark:text-[#8E8E8E]'}`}>{item.time}</span>}
              </AssistantMessageFooter>}
            </div>
          </div>
        );
      }

      if (item.type === 'tool') {
        return <ToolCard item={item} sessionId={sessionId} t={t} />;
      }

      if (item.type === 'persona_equip') {
        const c = item.card || {};
        const deptLabel = deptLabelFor(t, c.dept);
        const cd = personaText(c, t);
        return (
          <div className="flex flex-col gap-1.5" style={{ fontFamily:'-apple-system, BlinkMacSystemFont, "SF Pro Text", "PingFang SC", "Microsoft YaHei", sans-serif' }}>
            <div className="text-[12px] font-medium" style={{ color: '#8E8E93' }}>{t.cpEquipBubbleSys}</div>
            <div className="rounded-[14px] p-4 max-w-[560px]" style={{ background: theme === 'dark' ? '#1C1C1E' : '#F2F2F7' }}>
              <div className="flex items-center gap-3 mb-3">
                <AppIcon card={c} cls="w-11 h-11 rounded-[12px]" fb={22} />
                <div className="text-[15px] font-semibold leading-snug" style={{ color: theme === 'dark' ? '#fff' : '#000' }}>{t.cpEquipBubbleTitle(cd.name)}</div>
              </div>
              <div className="text-[13px] space-y-1" style={{ color: theme === 'dark' ? '#C7C7CC' : '#3C3C43' }}>
                <div>{t.cpDept}: <span style={{ color: theme === 'dark' ? '#0A84FF' : '#007AFF', fontWeight: 600 }}>{deptLabel}</span></div>
                <div>{t.cpDescLabel}: {cd.description}</div>
              </div>
              <div className="text-[12px] mt-2.5" style={{ color: '#8E8E93' }}>{t.cpEquipBubbleNote}</div>
            </div>
          </div>
        );
      }
      if (item.type === 'system') {
        return (
          <div className="flex justify-center">
            {/* role=status (round-26 asto m9): system pills are outcome
                notices (steer restore/queue verdicts, upload failures) —
                announce them politely like the composer's own live regions. */}
            <div role="status" className={`text-[13px] px-4 py-1.5 rounded-full ${'bg-[#F0F4F9] text-[#757575] dark:bg-[#1E1F20] dark:text-[#8E8E8E]'}`}>
              {item.text}
            </div>
          </div>
        );
      }
      if (item.type === 'memory_notice') {
        const text = item.text || '';
        const quietNotice = item.kind === 'recent_activity' || item.kind === 'recent_work';
        const memoryKind = item.kind === 'recent_work' ? 'recent_activity' : item.kind;
        const meta = chatCopy.memoryMeta[memoryKind] || chatCopy.memoryMeta.preference;
        if (quietNotice) {
          return (
            <div className="flex justify-center">
              <div
                className="inline-flex items-center gap-1.5 max-w-[360px] px-3 py-1.5 rounded-full text-[12px] text-[#AEB4BC]"
                title={text}
                style={{ background: 'rgba(32, 34, 38, 0.54)', border: '1px solid rgba(255,255,255,0.06)' }}
              >
                <Check size={12} className="shrink-0 text-[#30D158]" />
                <span className="font-medium text-[#D5D9DE]">{chatCopy.recordedRecent}</span>
                <span className="truncate">{chatCopy.viewMemory}</span>
              </div>
            </div>
          );
        }
        return (
          <div className="flex justify-end">
            <div
              className="max-w-[420px] w-full rounded-[16px] px-4 py-3 text-[#F2F3F5]"
              style={{
                background: 'rgba(32, 34, 38, 0.86)',
                border: '1px solid rgba(255,255,255,0.08)',
                boxShadow: '0 14px 36px rgba(0,0,0,0.34)',
                backdropFilter: 'blur(16px)',
                WebkitBackdropFilter: 'blur(16px)',
              }}
            >
              <div className="flex items-center gap-2 min-w-0">
                <span className="w-7 h-7 rounded-full flex items-center justify-center shrink-0 bg-[#34C759]/[0.15] text-[#30D158]">
                  <Check size={15} />
                </span>
                <div className="min-w-0">
                  <div className="flex items-center gap-2 min-w-0">
                    <span className="text-[13px] font-semibold leading-tight">{localizedMemoryStatus(item.statusLabel) || chatCopy.memoryUpdated}</span>
                    <span className="text-[11px] px-2 py-0.5 rounded-full bg-white/[0.07] text-[#AEB4BC]">{meta.label}</span>
                  </div>
                  <div className="mt-1 text-[12px] leading-relaxed text-[#AEB4BC]">{meta.notice}</div>
                </div>
              </div>
              {text && (
                <div className="mt-3 ml-9 border-l-2 border-[#0A84FF]/70 pl-3 py-1 text-[13px] leading-relaxed break-words text-[#E8EAED]">
                  “{text}”
                </div>
              )}
            </div>
          </div>
        );
      }
      if (item.type === 'memory_candidate') {
        const resolved = !!item.resolved;
        if (resolved && (item.statusLabel === '已忽略' || item.statusLabel === '不再提示')) return null;
        const text = item.text || '';
        const memoryKind = item.kind === 'recent_work' ? 'recent_activity' : item.kind;
        const meta = chatCopy.memoryMeta[memoryKind] || chatCopy.memoryMeta.preference;
        const localizedStatus = localizedMemoryStatus(item.statusLabel);
        return (
          <div className="flex justify-end">
            <div
              data-testid="memory-candidate-card"
              data-memory-id={item.memoryId || ''}
              className={`max-w-[480px] w-full rounded-[18px] px-4 py-3.5 ${'text-[#F8FAFC] dark:text-[#F2F3F5]'}`}
              style={{
                background: 'rgba(32, 34, 38, 0.92)',
                border: '1px solid rgba(255,255,255,0.08)',
                boxShadow: '0 18px 50px rgba(0,0,0,0.45)',
                backdropFilter: 'blur(18px)',
                WebkitBackdropFilter: 'blur(18px)',
              }}
            >
              <div className="flex items-start justify-between gap-3">
                <div className="flex items-center gap-2 min-w-0">
                  <span className={`w-7 h-7 rounded-full flex items-center justify-center shrink-0 ${resolved ? 'bg-[#34C759]/[0.15] text-[#30D158]' : 'bg-[#0A84FF]/[0.16] text-[#7DBDFF]'}`}>
                    {resolved ? <Check size={15} /> : <Brain size={15} />}
                  </span>
                  <div className="min-w-0">
                    <div className="text-[13px] font-semibold leading-tight">{resolved ? (localizedStatus || chatCopy.processed) : chatCopy.candidate}</div>
                    {!resolved && <div className="text-[12px] leading-tight mt-1 text-[#AEB4BC]">{meta.prompt}</div>}
                  </div>
                </div>
                <div className="shrink-0 flex items-center gap-2">
                  <span className="text-[11px] px-2 py-1 rounded-full bg-white/[0.07] text-[#AEB4BC]">{meta.label}</span>
                  {!resolved && (
                    <button type="button"
                      className="w-6 h-6 rounded-full flex items-center justify-center text-[#8E8E93] hover:text-[#F2F3F5] hover:bg-white/[0.08] transition-colors"
                      title={chatCopy.ignoreOnce}
                      data-testid="memory-candidate-dismiss"
                      onClick={() => bridge.available && bridge.memory.ignoreMemoryCandidate && bridge.memory.ignoreMemoryCandidate(item.memoryId, item.id)}
                    >
                      <X size={13} />
                    </button>
                  )}
                </div>
              </div>
              <div className="mt-3 ml-9 border-l-2 border-[#0A84FF]/70 pl-3 py-1 text-[14px] leading-relaxed break-words text-[#F2F3F5]">
                “{text}”
              </div>
              {!resolved && <div className="mt-2 ml-9 text-[12px] leading-relaxed text-[#AEB4BC]">{meta.hint}</div>}
              {!resolved && (
                <div className="mt-3 ml-9 flex flex-wrap items-center gap-2">
                  <button type="button" data-testid="memory-candidate-confirm" className="inline-flex items-center gap-1.5 text-[13px] font-medium px-3.5 py-1.5 rounded-full bg-[#0A84FF] text-white hover:bg-[#1677D2] transition-colors" onClick={() => bridge.available && bridge.memory.confirmMemoryCandidate && bridge.memory.confirmMemoryCandidate(item.memoryId, item.id)}><Check size={14} />{chatCopy.remember}</button>
                  <button type="button" data-testid="memory-candidate-ignore" className="inline-flex items-center gap-1.5 text-[13px] px-3.5 py-1.5 rounded-full bg-white/[0.08] text-[#E8EAED] hover:bg-white/[0.12] transition-colors" onClick={() => bridge.available && bridge.memory.ignoreMemoryCandidate && bridge.memory.ignoreMemoryCandidate(item.memoryId, item.id)}><X size={14} />{chatCopy.ignoreOnce}</button>
                  <button type="button" data-testid="memory-candidate-never" className="text-[13px] px-2 py-1.5 rounded-full text-[#AEB4BC] hover:text-[#F2F3F5] hover:bg-white/[0.08] transition-colors" onClick={() => bridge.available && bridge.memory.neverMemoryCandidate && bridge.memory.neverMemoryCandidate(item.memoryId, item.id)}>{chatCopy.neverAsk}</button>
                </div>
              )}
            </div>
          </div>
        );
      }

      return null;
    });
    // ChatBubble memoization: inputText lives at the ChatView top level, so
    // every keystroke re-renders the whole view; the legacy bubble list is
    // O(n), and after memoization unchanged bubbles only pay a shallow prop
    // compare. Callbacks at call sites are stable references
    // (setInputText/sendChatMessage/onOpenEditor) and items keep stable
    // references from the bridge session data; the syntaxVersion subscription
    // lives inside the component, so the memo cannot block the re-render
    // after lazy language registration.

export { ChatView };
