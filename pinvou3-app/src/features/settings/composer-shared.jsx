// 输入框共享组件:模型选择器/工具菜单/技能菜单/产物 HTML 缩放预览。原生于
// SettingsView.jsx,但 ChatView(启动视图)与 CodexAcpView 也静态引用——只要
// 留在 SettingsView.jsx 里,SettingsView(3389 行)就永远进不了独立懒加载
// chunk。抽到本模块后 SettingsView 可整体懒加载,共享件随主 chunk 常驻。
// 组件实现与 SettingsView.jsx 原版逐字节一致。
import { useCallback, useEffect, useReducer, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Check, ChevronDown, Cpu, Plus, Store, Users, Wrench, X } from '../../components/icons.jsx';
import { ComposerPopover } from '../../components/ComposerPopover.jsx';
import { Toggle } from '../../components/Toggle.jsx';
import { bridge, useBridgeState } from '../../hooks/useBridge.js';
import { visibleUserModels } from '../../shared/model-options.js';
import { can } from '../../shared/platform.js';
import { buildComposerToolMenuState, createToggleWriteGate, TOGGLE_WRITE_KEY_PROJECT_SKILLS } from './composer-tool-menu-logic.js';
import { invokeTauri } from '../../platform/tauri/client.js';
import {
  ARTIFACT_PREVIEW_REQUEST_SIZE,
  artifactPreviewContentSizeFromMessage,
  artifactPreviewExternalUrlFromMessage,
  artifactPreviewFrameWheelFromMessage,
  buildArtifactPreviewDocument,
} from '../artifacts/artifact-preview-navigation.js';
import {
  groupModelsForSelector, selectorMainLabel, selectorSubLabel,
  normalizeStoredReasoningEffort,
} from './model-catalog.js';
import { parseSaveRefusal, refusalCopyFor } from './save-refusal-logic.js';
import { ReasoningTierPicker, useModelReasoningTierState } from './local-server-tiers.jsx';
import { StatusChip } from './StatusChip.jsx';

// 会话中「打开」是未提交态：新一轮对话发出前允许改回（误开可撤销），发出后
// 该工具/技能才真正进入上下文并按「只增不减」锁死。挂模块级按 scope 存，
// 菜单组件随切页重建时不丢未提交态；发送方通过 pinvou:chat-round-committed
// 事件提交（见 tool-events.js / bridge doSendFor、acceptPlan、editLastTurn）。
const pendingToolEnables = new Map(); // scope -> { ids: Set<string>, projectSkills: boolean }
function pendingEnablesFor(scope) {
  const key = scope === 'code' ? 'code' : 'plain';
  let entry = pendingToolEnables.get(key);
  if (!entry) {
    entry = { ids: new Set(), projectSkills: false };
    pendingToolEnables.set(key, entry);
  }
  return entry;
}
// 转正（清空 pending）必须在模块级完成：受理事件可能在菜单组件已随切页卸载时
// 到达（会话 busy 时排队的消息在用户切走后 flush、后台定向发送等），挂在组件
// effect 里会漏清，重挂载后 pending 悬空、已进上下文的工具仍显示可关。本监听
// 在模块加载时注册、先于任何组件监听执行；在场组件（ComposerToolMenu 内）另
// 订阅同一事件 bump 重渲染，重渲染读到的必是已清空的 pending。
window.addEventListener('pinvou:chat-round-committed', (event) => {
  const committedScope = event && event.detail && event.detail.scope;
  const pending = pendingToolEnables.get(committedScope === 'code' ? 'code' : 'plain');
  if (!pending || (!pending.ids.size && !pending.projectSkills)) return;
  pending.ids.clear();
  pending.projectSkills = false;
});

    // 输入框底栏:模型选择器(iOS 化;darkMode:'class' 故用 dark: 变体)。
    // 可选“显式会话态驱动”props（代码模块原生车道用）：sessionId/sessionModelId/
    // busy/onSwitchModel 传入时绕开 bridge 聊天 active 绑定；不传走原 bs/bridge 路径。
    const ComposerModelSelector = ({
      t,
      bs,
      onGotoSettings,
      compact,
      sessionId: sessionIdProp,
      sessionModelId: sessionModelIdProp,
      busy: busyProp,
      onSwitchModel,
      multiAgentEnabled: multiAgentEnabledProp,
      multiAgentAvailable: multiAgentAvailableProp,
      onToggleMultiAgent,
      // eslint-disable-next-line sonarjs/cognitive-complexity -- the composer selector aggregates model/menu/multi-agent branches; splitting needs a dedicated design like the SettingsView suppression
    }) => {
      const [open, setOpen] = useState(false);
      const triggerRef = useRef(null);
      const canManageModels = can('modelManagement');
      const canSwitchModels = can('sessionModelSwitch');
      // Model EDITS (the thinking-depth save below) ride the save_model
      // command, which the Web policy does not expose: a Web session allows
      // SWITCHING the session model (set_session_model) but never SAVING one
      // (platform/web bootstrap.js: sessionModelSwitch true,
      // modelManagement false). Offering the tier picker there used to end
      // in the untagged generic fallback ("…please try again") — retry
      // advice that can never succeed in that session (round-1014 review
      // P2). Gate the edit on the same capability the settings editor uses;
      // switching below stays untouched.
      const canPersistModelEdits = can('modelManagement');
      // 多智能体模式 = 模型列表下方的会话级开关（ADR-0006）。状态权威在
      // 后端 mode_state，这里只读 bs 镜像；翻转后 bridge 回写权威状态。
      // 可用性由调用方以 multiAgentAvailable 显式传入（定时会话在后端被
      // swarm_mode_available 排除：引擎永远按普通配置装配，开关必须隐藏）。
      const canMultiAgent = can('multiAgent') && multiAgentAvailableProp !== false;
      const multiAgentOn = multiAgentEnabledProp === undefined
        ? !!(bs && bs.modeState && bs.modeState.multiAgent)
        : Boolean(multiAgentEnabledProp);
      const multiAgentCopy = (t && t.uiMultiAgent) || {};
      // 防重入（复核点名）：后端事务完成前再点会带着旧状态重复提交，
      // 其中一次名册推送失败的回滚还会覆盖另一次已开启的状态。切换期间
      // 禁用按钮；bridge 侧另有 in-flight 丢弃兜底（双入口防线）。
      const [multiAgentBusy, setMultiAgentBusy] = useState(false);
      // 揭幕动效只在用户点击开启这一刻播放：会话切换/重启同步出现的
      // 开启态、弹层关了再开，都不重播揭幕（真机点名），但光晕持续漂移
      // （真机点名"动画不能停"，挂在常态类上）。触发源是点击处理器而
      // 不是状态上升沿；点击关闭或弹层关闭时清掉标记，避免误续播。
      const [multiAgentRevealing, setMultiAgentRevealing] = useState(false);
      useEffect(() => {
        if (!open) setMultiAgentRevealing(false); // eslint-disable-line react-hooks/set-state-in-effect -- clear the reveal flag when the popup closes so reopening doesn't wrongly resume playback
      }, [open]);
      async function toggleMultiAgent() {
        if (multiAgentBusy || busy) return;
        if (!onToggleMultiAgent
          && !(bridge.available && bridge.interaction && bridge.interaction.setMultiAgentMode)) return;
        setMultiAgentRevealing(!multiAgentOn);
        setMultiAgentBusy(true);
        try {
          if (onToggleMultiAgent) await onToggleMultiAgent(!multiAgentOn);
          else await bridge.interaction.setMultiAgentMode(!multiAgentOn);
        } finally {
          setMultiAgentBusy(false);
        }
      }
      const savedModels = visibleUserModels((bs && bs.savedModels) || []);
      const activeSessionId = sessionIdProp === undefined ? (bs ? bs.activeSessionId : null) : sessionIdProp;
      const activeModelId = bs && bs.activeModelId;
      const currentSessionModelId = sessionModelIdProp === undefined ? (bs && bs.currentSessionModelId) : sessionModelIdProp;
      const busy = busyProp === undefined ? (bs ? bs.busy : false) : busyProp;
      const effectiveId = currentSessionModelId || activeModelId;
      const current = savedModels.find(m => m.id === effectiveId);
      // 本地/私网 openai_compatible 端点：探测服务类型，按探测结果下发真实档位
      // (vllm → four tiers, ollama → off/high, lmstudio/generic → unsupported hint). Credentials are saved values
      // that do not change per keystroke, so no debounce is needed (only the form entry needs 400ms, see the hook comment).
      // 探测+档位+高亮映射的共享胶水在 useModelReasoningTierState（与设置页模型表单同一份）。
      const currentBaseUrl = current ? (current.base_url || '') : '';
      // 存量档位（可能保存过底座归一前的旧值，如 deepseek 的 medium）先归一到
      // 档位表内等价档位，再交给 hook 做高亮回落。
      const reasoningEffortValue = current ? normalizeStoredReasoningEffort(current, current.reasoning_effort) : null;
      const {
        isLocalCompatible,
        probePending: currentProbePending,
        reasoningEffortTiers,
        noControlThinking: currentNoControlThinking,
        reasoningEffortDisplay,
      } = useModelReasoningTierState({
        model: current,
        storedEffort: reasoningEffortValue,
        baseUrl: currentBaseUrl,
        modelId: current ? current.id : null,
      });
      const [effortSaveError, setEffortSaveError] = useState('');
      // The effort-save-failure message (effortSaveError) must not track the
      // selected model: the bridge refreshes the model list BEFORE the
      // refusal lands (the quarantine refusal's recovery refresh), and if
      // that refresh drops the session's model the reasoning controls
      // vanish wholesale, taking the message anchored inside them with
      // them (review P2). The "are the controls rendered" decision is
      // pinned here so both render branches below share it: with the
      // controls present the message keeps its original spot (inside the
      // controls block); with them gone (selected model dropped / empty
      // list) it degrades onto a standalone branch in the popover, keeping
      // the refusal explanation and its recovery guidance always reachable.
      const reasoningControlsVisible = !!current
        && (reasoningEffortTiers.length > 0 || isLocalCompatible || currentNoControlThinking);
      function setReasoningEffortForCurrent(tier) {
        if (!current) return;
        // Behavioral half of the Web gate (the disabled pills are the
        // visible half): where saving models is unsupported the save must
        // never be attempted, so no fallback can offer a retry that cannot
        // work.
        if (!canPersistModelEdits) return;
        if (tier === reasoningEffortValue) return;
        setEffortSaveError('');
        const next = { ...current, reasoning_effort: tier };
        if (!bridge.available) { setOpen(false); return; }
        // Close the popover only on success; a failure keeps it open so
        // effortSaveError stays reachable (an error rendered inside a
        // closed popover is unreachable).
        // Explicit edit intent (review P2): this mutates the selected
        // EXISTING model — without editIntent both bridges send false and
        // the native writer treats it as an Add: when the selected A was
        // removed and its identity recreated as B, an Add would hit the
        // occupied-identity refusal naming B (#982: the keyless add used to
        // resolve onto B idempotently; it is now a surfaced refusal, and
        // nothing lands on B either way — round-8 comment correction: the
        // former "editIntent is what keeps the edit landing on B at all" was
        // false, the edit lane refuses with the removed-record message and
        // the editor stays open) — and with no identity match an Add can
        // even recreate the deleted A. editIntent is what routes the save
        // into that accurate refusal instead.
        bridge.models.saveModel(next, { editIntent: true })
          .then(() => { setOpen(false); setEffortSaveError(''); })
          .catch((error) => {
            // Normalize FIRST, null-safe like the SettingsView siblings:
            // the shared parseSaveRefusal probes a string `.message` and
            // degrades everything else to the empty string (never a
            // '[object Object]'/'undefined' literal, kept floor-true). The
            // Tauri lane rejects with a plain STRING (the Rust command
            // returns Result<(), String>), so probing error.message saw
            // undefined and the backend's real refusal text (e.g. the
            // occupied-identity "already exists" message the edit-intent
            // lane surfaces) could never render — only the generic floor
            // did.
            // The save_model command then prefixes classified refusals with
            // a `[refusal:<code>]` token (see save-refusal-logic.js): a
            // rejection carries at most that token plus English log prose,
            // and Tauri's invoke rejects PLAIN strings (documented in the
            // web bridge), so an unclassified failure string like
            // "save_model: save settings failed: …" would surface the
            // internal command prefix verbatim in the composer. Only a
            // classified code (via the localized copy it selects) drives
            // this path; every unclassified rejection falls back to the
            // localized generic copy, and the raw detail stays in the log
            // where it belongs.
            const { code } = parseSaveRefusal(error);
            // refusalCopyFor reads `.modelSaveRefusals` off its argument, so
            // it takes the uiSettingsDetail CONTAINER, not the map itself
            // (a bare map resolves nothing and silently renders English).
            const refusalCopy = t.uiSettingsDetail;
            setEffortSaveError(refusalCopyFor(refusalCopy, code) || t.saveModelFailed);
          });
      }
      // An empty list used to return null outright (no model to select, the
      // selector hidden); but before a save refusal arrives the bridge may
      // have just refreshed the list to empty (the quarantine refusal's
      // recovery refresh), and returning null then would wipe the localized
      // refusal message that was just set — keep rendering so the message
      // stays visible through the standalone branch below (review P2).
      // With no error the original behavior holds: the selector stays
      // hidden as before.
      if (!savedModels.length && !effortSaveError) return null;
      function pick(id) {
        setOpen(false);
        setEffortSaveError('');
        if (id === effectiveId) return;
        if (onSwitchModel) { onSwitchModel(activeSessionId, id); return; }
        if (bridge.available) bridge.models.switchModel(activeSessionId, id);
      }
      return (
        <div className="relative min-w-0">
          {/* data-testid pins the empty-list null gate for the smoke: the chat
              selector renders nothing while the saved list is empty (a failed
              saved-list read empties it), and must come back with the rows. */}
          <button type="button" ref={triggerRef} data-testid="composer-model-selector" onClick={() => { if (!busy && canSwitchModels) setOpen(o => !o); }} disabled={busy || !canSwitchModels}
            title={(current ? selectorMainLabel(current, t) : t.modelNonePick) + (busy ? ' · ' + t.modelSwitchBusy : '')}
            className={`relative shrink-0 flex items-center justify-center ${multiAgentOn ? 'text-[#6d28d9] dark:text-[#c4b5fd]' : 'text-gray-700 dark:text-gray-200'} transition-colors border disabled:opacity-50 ${compact ? 'w-9 h-9 rounded-full bg-transparent hover:bg-black/5 dark:hover:bg-white/10 border-transparent' : 'h-8 gap-1.5 rounded-[12px] px-2.5 text-[12px] font-semibold min-w-0 max-w-full bg-black/[0.045] dark:bg-white/[0.055] hover:bg-black/[0.07] dark:hover:bg-white/[0.09] border-black/[0.045] dark:border-white/[0.06]'}`}>
            {compact ? (
              <>
                <Cpu size={18} className="opacity-80" />
                <span className="absolute top-1 right-1 w-1.5 h-1.5 rounded-full bg-[#34C759] ring-2 ring-white dark:ring-[#161618]"></span>
              </>
            ) : (
              <>
                <span className="w-1.5 h-1.5 shrink-0 rounded-full bg-[#34C759]"></span>
                <span className="max-w-[116px] truncate">{t.composerModelLabel(current ? selectorMainLabel(current, t) : t.modelNonePick)}</span>
                <ChevronDown size={13} className="opacity-50 shrink-0" />
              </>
            )}
          </button>
          <ComposerPopover open={open && canSwitchModels} onClose={() => setOpen(false)} triggerRef={triggerRef} compact={compact}
            desktopClassName="absolute bottom-full left-0 mb-2 z-50 w-64 max-h-[340px] overflow-y-auto bg-white dark:bg-[#1E1E20] border border-black/5 dark:border-white/10 rounded-2xl shadow-xl p-1.5">
                {(() => {
                  const { preset, custom } = groupModelsForSelector(savedModels);
                  const renderGroup = (label, items, withDivider) => items.length > 0 && (
                    <>
                      {withDivider && <div className="h-px bg-black/5 dark:bg-white/10 my-1.5 mx-2" />}
                      <div className="px-3 pt-1.5 pb-1 text-[11px] font-semibold text-gray-400 dark:text-gray-500">{label}</div>
                      {items.map(m => (
                        <button type="button" key={m.id} onClick={() => pick(m.id)}
                          className="w-full flex items-center justify-between gap-2 px-3 py-2 text-left rounded-xl transition-colors group hover:bg-[#007AFF] hover:text-white">
                          <span className="flex items-center gap-2.5 min-w-0">
                            <Cpu size={15} className="shrink-0 text-gray-400 group-hover:text-white/90" />
                            <span className="min-w-0">
                              <span className="block text-[13px] truncate text-gray-700 dark:text-gray-200 group-hover:text-white">{selectorMainLabel(m, t)}</span>
                              <span className="block text-[11px] truncate text-gray-400 dark:text-gray-500 group-hover:text-white/80">{selectorSubLabel(m, t)}</span>
                            </span>
                          </span>
                          {m.id === effectiveId && <Check size={15} className="shrink-0 text-[#007AFF] group-hover:text-white" />}
                        </button>
                      ))}
                    </>
                  );
                  return (
                    <>
                      {renderGroup(t.modelGroupPreset, preset, false)}
                      {renderGroup(t.modelGroupCustom, custom, preset.length > 0)}
                    </>
                  );
                })()}
                {reasoningControlsVisible && (
                  <>
                    <div className="h-px bg-black/5 dark:bg-white/10 my-1.5 mx-2" />
                    <div className="px-3 pt-1 pb-1">
                      <div className="text-[11px] font-semibold text-gray-400 dark:text-gray-500 mb-1.5">{t.thinkingDepth}</div>
                      <ReasoningTierPicker
                        t={t}
                        variant="composer"
                        tiers={reasoningEffortTiers}
                        selected={reasoningEffortDisplay}
                        onSelect={setReasoningEffortForCurrent}
                        pending={currentProbePending}
                        noControlThinking={currentNoControlThinking}
                        disabled={!canPersistModelEdits}
                      />
                      {!canPersistModelEdits && (
                        <div className="mt-1.5 text-[11px] leading-4 text-gray-400 dark:text-gray-500" data-testid="composer-effort-desktop-only">{t.thinkingDepthDesktopOnly}</div>
                      )}
                      {effortSaveError && (
                        <div className="mt-1.5 text-[11px] leading-4 text-[#FF3B30] dark:text-[#FF6B6B]" data-testid="composer-effort-save-error">{effortSaveError}</div>
                      )}
                    </div>
                  </>
                )}
                {!reasoningControlsVisible && effortSaveError && (
                  <div className="px-3 pt-1 pb-1">
                    <div className="mt-1.5 text-[11px] leading-4 text-[#FF3B30] dark:text-[#FF6B6B]" data-testid="composer-effort-save-error">{effortSaveError}</div>
                  </div>
                )}
                {canMultiAgent && (
                  <>
                    <div className="h-px bg-black/5 dark:bg-white/10 my-1.5 mx-2" />
                    <button type="button" data-testid="multiagent-toggle" onClick={toggleMultiAgent}
                      disabled={multiAgentBusy || busy}
                      title={multiAgentCopy.toggleHint || ''}
                      onAnimationEnd={(event) => {
                        if (event.animationName === 'pinvou-ultra-reveal') setMultiAgentRevealing(false);
                      }}
                      className={`w-full flex items-center justify-between px-3 py-2.5 text-[13px] rounded-xl ${
                        multiAgentOn
                          ? 'pinvou-ultra-row'
                          : 'text-gray-700 dark:text-gray-200 hover:bg-black/[0.045] dark:hover:bg-white/[0.07]'
                      } ${multiAgentRevealing ? 'pinvou-ultra-row-reveal' : ''}`}>
                      <span className="flex items-center gap-2.5 min-w-0">
                        <Users size={15} className={`shrink-0 ${multiAgentOn ? 'text-current' : 'text-gray-400'}`} />
                        <span className={`truncate ${multiAgentOn ? 'font-medium' : ''}`}>{multiAgentCopy.toggleLabel || ''}</span>
                      </span>
                      <span aria-hidden="true" className={`relative shrink-0 w-8 h-[18px] rounded-full transition-colors ${multiAgentOn ? 'bg-white/30' : 'bg-black/20 dark:bg-white/25'}`}>
                        <span className={`absolute top-[2px] left-0 w-[14px] h-[14px] rounded-full bg-white shadow transition-transform ${multiAgentOn ? 'translate-x-[16px]' : 'translate-x-[2px]'}`} />
                      </span>
                    </button>
                  </>
                )}
                {canManageModels && (
                  <>
                    <div className="h-px bg-black/5 dark:bg-white/10 my-1.5 mx-2" />
                    <button type="button" onClick={() => { setOpen(false); if (onGotoSettings) onGotoSettings(); }}
                      className="w-full flex items-center gap-2.5 px-3 py-2.5 text-[13px] text-gray-700 dark:text-gray-200 hover:bg-[#007AFF] hover:text-white rounded-xl transition-colors group">
                      <Plus size={15} className="text-gray-400 group-hover:text-white/90" />
                      {t.manageModels}
                    </button>
                  </>
                )}
          </ComposerPopover>
        </div>
      );
    };

    // 产物 HTML 预览：测内容自然尺寸，比面板宽就整体等比缩小铺满（只缩不放）。
    // 治"固定尺寸 banner 在窄预览面板里溢出、出滚动条、只露一角"。响应式整页缩放比≈1、不受影响。
    const clampPreviewScale = value => Math.max(0.1, Math.min(3, Number(value) || 1));
    const ScaledHtmlPreview = ({ html, title, onFrameLoad, onOpenExternal, zoomMode = 'auto-width', customScale = 1, onScaleChange, onCustomScaleChange }) => {
      const wrapRef = useRef(null);
      const frameRef = useRef(null);
      const naturalRef = useRef(null); // 当前 html 的内容自然尺寸缓存(在面板参考宽度下测得)
      const openRelayLastAtRef = useRef(0); // 外链打开中继的限速时钟（见消息监听器）
      const [box, setBox] = useState(null); // { w, h, scale }
      const [ready, setReady] = useState(false);
      const managedZoom = zoomMode !== 'auto-width';
      const canvasW = managedZoom ? 1440 : null;
      const measure = useCallback(() => {
        try {
          const wrap = wrapRef.current;
          if (!wrap) return;
          const panelW = wrap.clientWidth;
          const panelH = wrap.clientHeight;
          // 内容自然尺寸只在面板参考宽度下测量一次并缓存；后续仅依据面板尺寸重算缩放。
          // 若把「已按自然宽度撑开的 iframe 视口」每次再喂回测量，弹层里的 vw/vh 与
          // 溢出内容（如 right:-120px 的绝对定位元素）会让 scrollWidth/scrollHeight 随 iframe
          // 被撑大而继续放大，触发 ResizeObserver 无限反馈 → 预览无限放大。
          //
          // sandbox 收紧后（allow-scripts，无 allow-same-origin）帧是跨源的，
          // contentDocument 不可读：自然尺寸由帧内 bootstrap 自报
          // （artifact-preview-navigation.js reportSize），只在首条非空上报时
          // 写入缓存，空测量/后续上报不再改写，保持同一防反馈语义。
          const nat = naturalRef.current;
          if (!nat) return;
          const w = managedZoom ? Math.max(canvasW, nat.w || 0) : nat.w;
          const h = nat.h;
          let scale = 1;
          if (zoomMode === 'fit') {
            const widthScale = w > 0 && panelW > 0 ? panelW / w : 1;
            const heightScale = h > 0 && panelH > 0 ? panelH / h : 1;
            scale = Math.min(widthScale, heightScale);
          } else if (zoomMode === 'custom') {
            scale = clampPreviewScale(customScale);
          } else if (zoomMode === 'fit-width' || zoomMode === 'auto-width') {
            scale = (w > panelW && w > 0) ? panelW / w : 1;
          }
          scale = clampPreviewScale(scale);
          const nextBox = { w, h, scale, panelW, panelH };
          setBox(prev => (
            prev &&
            Math.abs(prev.w - nextBox.w) < 0.5 &&
            Math.abs(prev.h - nextBox.h) < 0.5 &&
            Math.abs(prev.scale - nextBox.scale) < 0.001 &&
            Math.abs(prev.panelW - nextBox.panelW) < 0.5 &&
            Math.abs(prev.panelH - nextBox.panelH) < 0.5
              ? prev
              : nextBox
          ));
          if (onScaleChange) onScaleChange(scale);
        } catch { /* not ready/cross-origin; ignore */ }
      }, [managedZoom, canvasW, zoomMode, customScale, onScaleChange]);
      useEffect(() => { setReady(false); setBox(null); naturalRef.current = null; }, [html]); // eslint-disable-line react-hooks/set-state-in-effect -- an html switch means a different artifact; synchronously clear measurement state
      // 这两个 effect 刻意沿用参数列表而不是 measure 身份：今天唯一的
      // onScaleChange 是稳定 setter（ArtifactsPanel 的 setHtmlScale），identity
      // 驱动并不会多跑；真正每渲染换身份的是 onCustomScaleChange（不进 measure
      // 依赖）。若将来调用方改传 inline onScaleChange，identity 驱动会让它们
      // 每渲染重跑（重挂 observer/re-measure），churn 大于收益。消息监听器
      // 一侧才需要 identity 驱动（见下）。
      // eslint-disable-next-line react-hooks/exhaustive-deps -- measure is an in-component closure; re-measure only when the zoom parameters change
      useEffect(() => { measure(); }, [zoomMode, customScale]);
      useEffect(() => {
        if (!wrapRef.current || typeof ResizeObserver === 'undefined') return;
        const ro = new ResizeObserver(() => measure());
        ro.observe(wrapRef.current);
        return () => ro.disconnect();
      // eslint-disable-next-line react-hooks/exhaustive-deps -- measure is an in-component closure; rebuild the observer only when the zoom parameters change
      }, [zoomMode, customScale]);
      const applyWheelZoom = useCallback(deltaY => {
        const base = box ? box.scale : customScale;
        const next = clampPreviewScale(base + (deltaY < 0 ? 0.1 : -0.1));
        if (onCustomScaleChange) onCustomScaleChange(next);
      }, [box, customScale, onCustomScaleChange]);
      const handleWheel = event => {
        if (!managedZoom || !event.ctrlKey) return;
        event.preventDefault();
        event.stopPropagation();
        applyWheelZoom(event.deltaY);
      };
      useEffect(() => {
        const handlePreviewMessage = event => {
          const frameWindow = frameRef.current && frameRef.current.contentWindow;
          if (!frameWindow || event.source !== frameWindow) return;
          const data = event.data;
          // 帧内自报的内容自然尺寸：首个非空上报写入缓存（防反馈语义见 measure）。
          const size = artifactPreviewContentSizeFromMessage(data);
          if (size) {
            if (!naturalRef.current) {
              naturalRef.current = size;
              measure();
            }
            return;
          }
          // ctrl+滚轮转发：sandbox 收紧后无法把 wheel 监听挂进帧文档，
          // 帧内 bootstrap 将 ctrl 滚轮转回父窗口的受控缩放。
          const deltaY = artifactPreviewFrameWheelFromMessage(data);
          if (deltaY != null) {
            if (managedZoom) applyWheelZoom(deltaY);
            return;
          }
          const url = artifactPreviewExternalUrlFromMessage(data);
          if (url && onOpenExternal) {
            // 打开中继限速（r8）：外链由后端直接 spawn 系统浏览器打开，没有
            // 弹窗拦截器兜底——恶意页面可在循环里 postMessage 刷开浏览器。
            // 帧侧的点击门槛父窗口无法校验（合成 click 与真实 click 不可分），
            // 限速是父窗口侧唯一可执行的节制：同组件 1.5s 内只放行一次。
            const now = Date.now();
            if (now - openRelayLastAtRef.current >= 1500) {
              openRelayLastAtRef.current = now;
              onOpenExternal(url);
            }
          }
        };
        window.addEventListener('message', handlePreviewMessage);
        return () => window.removeEventListener('message', handlePreviewMessage);
      // applyWheelZoom/measure 是 useCallback 化的组件内闭包：列入依赖让
      // 监听器闭包始终新鲜（zoomMode/customScale 变化 → applyWheelZoom/
      // measure 身份变化 → 重挂）。此前只依赖 onOpenExternal，注释称
      // 「mounts once / forwards via refs」并不成立——stable onOpenExternal
      // 的调用方一旦切换 zoomMode，ctrl+滚轮转发与缩放步进就会用到过期
      // 闭包（重挂成本与既有调用点的每渲染重挂相同）。
      }, [onOpenExternal, managedZoom, applyWheelZoom, measure]);
      const scaled = box && box.scale !== 1;
      const scaledW = box ? Math.max(1, Math.ceil(box.w * box.scale)) : 0;
      const scaledH = box ? Math.max(1, Math.ceil(box.h * box.scale)) : 0;
      const stageStyle = box
        ? {
          minWidth: Math.max(box.panelW || 0, scaledW || box.w) + 'px',
          minHeight: Math.max(box.panelH || 0, scaledH || box.h) + 'px',
          display: 'flex',
          justifyContent: (zoomMode === 'fit' || zoomMode === 'custom') && scaledW <= (box.panelW || 0) ? 'center' : 'flex-start',
          alignItems: (zoomMode === 'fit' || zoomMode === 'custom') && scaledH <= (box.panelH || 0) ? 'center' : 'flex-start',
        }
        : { minWidth: '100%', minHeight: '100%' };
      const frameStyle = () => {
        // color-scheme is driven by the themed CSS class on the iframe (below),
        // not pinned to dark here — a pinned dark scheme renders unstyled
        // documents light-on-dark even in the light theme.
        if (box && scaled) {
          return { position: 'absolute', left: 0, top: 0, width: box.w + 'px', height: box.h + 'px', transform: 'scale(' + box.scale + ')', transformOrigin: 'top left' };
        }
        if (managedZoom && box) return { width: box.w + 'px', height: box.h + 'px', minHeight: '480px' };
        return { width: '100%', height: '100%', minHeight: '480px' };
      };
      const wrapStyle = managedZoom
        ? { minHeight: 0, height: '100%', overflow: zoomMode === 'fit' ? 'hidden' : 'auto' }
        : (scaled ? { height: scaledH } : { minHeight: 480, height: '100%' });
      return (
        <div ref={wrapRef} data-testid="artifact-html-preview-scroll" onWheel={handleWheel} className="relative w-full bg-white dark:bg-[#15171a]" style={wrapStyle}>
          {!ready && <div className="h-[480px] bg-white dark:bg-[#15171a]"></div>}
          <div data-testid="artifact-html-preview-stage" style={managedZoom ? stageStyle : (box && scaled ? { width: scaledW + 'px', height: scaledH + 'px', position: 'relative' } : { width: '100%', height: '100%' })}>
            <div style={box && scaled ? { width: scaledW + 'px', height: scaledH + 'px', position: 'relative', flex: '0 0 auto' } : (managedZoom && box ? { width: box.w + 'px', height: box.h + 'px', flex: '0 0 auto' } : { width: '100%', height: '100%' })}>
              {/* allow-scripts only: 导入的产物是第三方可控输入，allow-same-origin 会让
                  srcdoc 脚本共享主窗口源并直达 window.parent.__TAURI__。测量/缩放/
                  design runtime 均走 postMessage 通道（见上方消息监听与
                  artifact-preview-navigation.js bootstrap）。 */}
              <iframe ref={frameRef} sandbox="allow-scripts" title={title || 'Artifact preview'} data-testid="artifact-html-preview-frame" onLoad={() => {
                try {
                  const fw = frameRef.current && frameRef.current.contentWindow;
                  if (fw) fw.postMessage({ type: ARTIFACT_PREVIEW_REQUEST_SIZE }, '*');
                } catch { /* frame not ready */ }
                if (onFrameLoad) { onFrameLoad(frameRef.current); }
                setTimeout(() => setReady(true), 80);
              }}
                className={`border-0 block bg-white dark:bg-[#15171a] [color-scheme:light] dark:[color-scheme:dark] transition-opacity duration-300 ${ready ? 'opacity-100' : 'opacity-0 absolute pointer-events-none'}`}
                data-zoom-mode={zoomMode}
                data-zoom-scale={box ? String(box.scale) : ''}
                style={frameStyle()}
                srcDoc={buildArtifactPreviewDocument(html)} />
            </div>
          </div>
        </div>
      );
    };

    // CLI 连接器（飞书/企微/钉钉/腾讯会议）共用一份配置表：探测命令（固定
    // `<key>_skills_state`）与菜单行标题 key 都由它派生，避免四份手写拷贝漂移。
    const COMPOSER_CONNECTORS = [
      { key: 'feishu', titleKey: 'serviceFeishu' },
      { key: 'wecom', titleKey: 'serviceWecom' },
      { key: 'dingtalk', titleKey: 'serviceDingtalk' },
      { key: 'tmeet', titleKey: 'serviceTmeet' },
    ];
    const initialConnectorStates = () => Object.fromEntries(
      COMPOSER_CONNECTORS.map(({ key }) => [key, { on: false, enabled: true }]),
    );

    // 输入框底栏:工具菜单(只展示已装工具 + 跳工具商店;无会话级开关——后端无此概念)。
    // 可选触发器变体：triggerVariant='pill' 时触发器渲染为代码页配置组同款 pill
    //（triggerTestId 覆盖默认 testid），下拉内容不变；不传变体时聊天页外观逐字节不变。
    const ComposerToolMenu = ({ t, onGotoTools, compact, activeSkill, triggerVariant, triggerTestId, scope, activeSessionId: activeSessionIdProp }) => {
      const [open, setOpen] = useState(false);
      const triggerRef = useRef(null);
      const canMutateToolStore = can('toolStoreMutations');
      // 只增不减：有活动会话时只阻隔「关闭」——已进入上下文的工具撤不回。
      // 「打开」是未提交态：发送新一轮对话前可改回（误开可撤销），新一轮
      // 被后端受理（pinvou:chat-round-committed）后才真正进入上下文并锁死。
      const sessionsState = useBridgeState(['sessions']);
      // scope='code'（原生代码车道）时由调用方传入该车道的活动会话 id——显式会话态
      // 驱动，绕开 bridge 聊天 active 绑定（二轮评审：code 门控不得读聊天域
      // activeSessionId）；plain 缺省沿用聊天侧。
      const hasActiveSession = scope === 'code'
        ? !!activeSessionIdProp
        : !!(sessionsState && sessionsState.activeSessionId);
      // 无权限才全局禁用；会话中的「关闭」阻隔是逐行判断（只有已开 = enabled 才禁）。
      const toolSwitchDisabled = !canMutateToolStore;
      // scope: 'code' = 原生代码会话(独立开关,默认全关),缺省 = 普通会话(plain)。
      const toolScope = scope === 'code' ? 'code' : 'plain';
      const [marketplaceTools, setMarketplaceTools] = useState([]);
      const [marketplaceSkills, setMarketplaceSkills] = useState([]);
      const [disabled, setDisabled] = useState(() => new Set()); // 被关掉的包 id(开关 off，按 scope 持久)
      const [hidden, setHidden] = useState(() => new Set()); // 被不可见的包 id(可见性预过滤，按 scope 持久)
      const [projectSkillsEnabled, setProjectSkillsEnabled] = useState(false); // 项目级 skills(仅 code scope 生效)
      const [projectSkillsHelp, setProjectSkillsHelp] = useState(false); // 项目技能帮助弹窗(功能说明+扫描目录)
      // Persistence-failure line for the tool-menu toggles/project-skills: the
      // backend propagates governance-write failures to the command boundary;
      // roll back the optimistic state here and show it (cleared before the next
      // toggle attempt), never report it as success.
      const [toggleError, setToggleError] = useState('');
      // Governance write generation gate (see createToggleWriteGate): per control,
      // only the latest write's completion may apply rollback/error reporting; a
      // late stale failure must not overwrite a newer completion's optimistic state.
      /** @type {import('react').MutableRefObject<ReturnType<typeof createToggleWriteGate> | null>} */
      const writeGateRef = useRef(null);
      if (writeGateRef.current === null) writeGateRef.current = createToggleWriteGate();
      // init-once above guarantees non-null; the alias cast only restores that for tsc.
      const writeGate = /** @type {ReturnType<typeof createToggleWriteGate>} */ (writeGateRef.current);
      // CLI 连接器连接/技能状态：key → { on: 是否已连接, enabled: 技能是否启用(未手动停用) }。
      const [connectorStates, setConnectorStates] = useState(initialConnectorStates);
      // Round-38 刷新序号门（round-2 review m9）：连接/开关会在授权写入落定后
      // 触发工具刷新，快速连续操作可能背靠背发起多次读取。桌面端 invoke 应答
      // 有序，按 key 的 setState 本就按服务次序落盘；此序号门额外覆盖不保序
      // 的传输（web 桥）：只允许最新一次刷新提交。
      const refreshSeqRef = useRef(0);
      async function refreshToolsMenu(isAlive) {
        const seq = ++refreshSeqRef.current;
        const isCurrent = () => isAlive() && seq === refreshSeqRef.current;
        try {
          const list = await invokeTauri('list_marketplace_tools');
          if (isCurrent()) setMarketplaceTools(Array.isArray(list) ? list : []);
        } catch { /* ignore */ }
        try {
          const skills = await invokeTauri('list_marketplace_skills');
          if (isCurrent()) setMarketplaceSkills(Array.isArray(skills) ? skills : []);
        } catch { /* ignore */ }
        try {
          const dis = await invokeTauri('get_disabled_connectors', { scope: toolScope });
          if (isCurrent()) setDisabled(new Set(dis || []));
        } catch { /* ignore */ }
        try {
          const hid = await invokeTauri('get_bundle_visibility', { scope: toolScope });
          if (isCurrent()) setHidden(new Set(hid || []));
        } catch { /* ignore */ }
        try {
          const proj = await invokeTauri('get_project_skills_enabled');
          if (isCurrent()) setProjectSkillsEnabled(!!proj);
        } catch { /* ignore */ }
        // 逐 CLI 连接器探测连接/技能启用态（`<key>_skills_state`）：顺序 await，
        // 与原先四段展开实现一致；单个失败不影响其余连接器。
        for (const { key } of COMPOSER_CONNECTORS) {
          try {
            const state = await invokeTauri(`${key}_skills_state`);
            if (isCurrent()) {
              setConnectorStates(prev => ({
                ...prev,
                [key]: { on: !!(state && state.connected), enabled: !state || state.enabled !== false },
              }));
            }
          } catch { /* ignore */ }
        }
      }
      useEffect(() => {
        let alive = true;
        const isAlive = () => alive;
        const onChanged = () => refreshToolsMenu(isAlive);
        refreshToolsMenu(isAlive); // eslint-disable-line react-hooks/set-state-in-effect -- fetch the tools menu on mount; refreshToolsMenu is async and its setState happens after the await
        window.addEventListener('pinvou:tools-changed', onChanged);
        return () => { alive = false; window.removeEventListener('pinvou:tools-changed', onChanged); };
      // eslint-disable-next-line react-hooks/exhaustive-deps -- fetch once on mount; refreshToolsMenu is an in-component closure and tool changes refresh via events
      }, []);
      // 新一轮对话已被后端受理 → 本 scope 未提交的「打开」已由文件头的模块级
      // 监听清空（组件不在场也清）。此处仅 bump 版本号触发重渲染刷新开关禁用
      // 态；模块级监听先注册先执行，保证先清后刷。
      const [, bumpPendingVersion] = useReducer(c => c + 1, 0);
      useEffect(() => {
        const onCommitted = (event) => {
          const committedScope = event && event.detail && event.detail.scope;
          if ((committedScope === 'code' ? 'code' : 'plain') !== toolScope) return;
          bumpPendingVersion();
        };
        window.addEventListener('pinvou:chat-round-committed', onCommitted);
        return () => window.removeEventListener('pinvou:chat-round-committed', onCommitted);
      }, [toolScope]);
      // 项目技能帮助弹窗 Esc 关闭（与项目其他 modal 惯例一致，仅弹窗打开时挂监听）
      useEffect(() => {
        if (!projectSkillsHelp) return;
        const onKey = event => { if (event.key === 'Escape') setProjectSkillsHelp(false); };
        window.addEventListener('keydown', onKey);
        return () => window.removeEventListener('keydown', onKey);
      }, [projectSkillsHelp]);
      function toggleTool(id, enabled) {
        // 只增不减：会话中允许「打开」（enabled=false），只阻隔「关闭」（enabled=true）；
        // 但本会话内刚打开、尚未随新一轮对话进入上下文的（pending）允许改回。
        const pending = pendingEnablesFor(toolScope);
        if (toolSwitchDisabled || (hasActiveSession && enabled && !pending.ids.has(id))) return;
        // scope 收敛后：工具/技能/CLI 开关统一为包 id 单一禁用集（后端
        // disabled_bundles.json），技能行 id 即包 id，不再带 `skill:` 前缀。
        setToggleError('');
        const next = new Set(disabled);
        next.has(id) ? next.delete(id) : next.add(id);
        setDisabled(next);
        // 记录/撤销未提交的「打开」：发送新一轮后由 pinvou:chat-round-committed 转正锁死。
        const wasPending = pending.ids.has(id);
        if (enabled) pending.ids.delete(id); else pending.ids.add(id);
        // 按 scope 持久:落盘 + 广播给所有在跑引擎,关一次该 scope 所有新对话/新窗口都继承。
        // If persistence fails the backend has already propagated the error to the
        // command boundary: roll back the optimistic set and the pending record and
        // show the failure; do not swallow it and leave the switch in a false-success
        // state.
        if (bridge.available) {
          const generation = writeGate.begin(id);
          invokeTauri('set_disabled_connectors',
            { connectorIds: [...next], scope: toolScope, toggledIds: [id] })
            .catch((error) => {
              // Only the control's latest write may roll back or report: with rapid
              // toggles an earlier write can fail after a newer write succeeded
              // (out-of-order completion); on a generation mismatch skip entirely —
              // the control's outcome belongs to its latest write. A current-
              // generation failure rolls back to backend truth (re-read the
              // disabled/visibility/project-skills tri-state) instead of replaying
              // the local snapshot; the pending uncommitted "on" is inverted by
              // pre-toggle membership. bumpPendingVersion recomputes the
              // pending-dependent row locks immediately instead of waiting for
              // the backend-truth refetch to land (or for an unrelated render);
              // the optimistic switch itself is only corrected when the
              // refetch succeeds.
              if (!writeGate.isCurrent(id, generation)) return;
              refreshToolsMenu(() => true);
              if (wasPending) pending.ids.add(id); else pending.ids.delete(id);
              bumpPendingVersion();
              const copy = t && t.uiToolStore && t.uiToolStore.operationFailedWith;
              setToggleError(copy ? copy(String(error)) : String(error));
            });
        }
      }
      function toggleProjectSkills() {
        // 与 toggleTool 同一规则：pending 的「打开」在发送新一轮前可改回。
        const pending = pendingEnablesFor(toolScope);
        if (toolSwitchDisabled || (hasActiveSession && projectSkillsEnabled && !pending.projectSkills)) return;
        setToggleError('');
        const next = !projectSkillsEnabled;
        setProjectSkillsEnabled(next);
        const wasPending = pending.projectSkills;
        pending.projectSkills = next;
        if (bridge.available) {
          // Rollback on persistence failure mirrors toggleTool: a user governance
          // write must not stay in a false-success state; the generation gate
          // likewise lets only the control's latest write failure apply.
          const generation = writeGate.begin(TOGGLE_WRITE_KEY_PROJECT_SKILLS);
          invokeTauri('set_project_skills_enabled', { enabled: next }).catch((error) => {
            if (!writeGate.isCurrent(TOGGLE_WRITE_KEY_PROJECT_SKILLS, generation)) return;
            refreshToolsMenu(() => true);
            pending.projectSkills = wasPending;
            bumpPendingVersion();
            const copy = t && t.uiToolStore && t.uiToolStore.operationFailedWith;
            setToggleError(copy ? copy(String(error)) : String(error));
          });
        }
      }
      const menuState = buildComposerToolMenuState({
        marketplaceTools,
        marketplaceSkills,
        disabledIds: [...disabled],
        hiddenIds: [...hidden],
        activeSkill,
        scope: toolScope,
        serviceStates: COMPOSER_CONNECTORS.map(({ key, titleKey }) => ({
          id: key,
          title: t.uiSettingsView[titleKey],
          connected: connectorStates[key].on,
          enabled: connectorStates[key].enabled,
        })),
      });
      const { connectedServices, toolRows, skillRows, enabledCount, allSkillsDisabled } = menuState;
      // 内置技能名称由 composer-tool-menu-logic.js 数据提供，在 UI 边界按当前语言覆盖
      const localizedSkillRows = skillRows.map(row => (row.kind === 'builtin-skill' && row.skillId === 'visual-design')
        ? { ...row, title: t.uiSettingsView.visualDesignSkillName }
        : row);
      // Dot-pill status chip（已连接/内置标识）：实现统一在 StatusChip.jsx（与
      // SettingsView 的 Tag、ProvidersSection 的 badge 共用一份）。
      const statusBadge = (label, tone = 'green') => <StatusChip variant="dot" tone={tone}>{label}</StatusChip>;
      const switchRow = (row) => {
        // 未提交的「打开」（pending）不锁：发送新一轮前允许改回。
        const rowDisabled = toolSwitchDisabled
          || (hasActiveSession && row.enabled && !pendingEnablesFor(toolScope).ids.has(row.id));
        return (
        <div key={row.id} className="flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl font-medium">
          <span className="min-w-0 flex items-center gap-1.5">
            <span className="block text-[13px] text-gray-700 dark:text-gray-200 truncate">{row.title}</span>
            {row.kind === 'service' && statusBadge(t.composerConnected, 'green')}
          </span>
          <Toggle checked={row.enabled} onChange={() => toggleTool(row.id, row.enabled)} aria-label={row.id} disabled={rowDisabled} size="sm" />
        </div>
        );
      };
      // 权限只读开关：显示开关状态（受静态表控制），但不可手动切换；保留「内置」标识。
      // （composer-tool-menu-logic.js 的行只会是 switchable:true 或 readonly:true 二选一，
      // 无第三形态。）
      const readonlySwitchRow = (row) => (
        <div key={row.id} className="flex items-center justify-between gap-2 px-3 py-2.5 rounded-xl font-medium">
          <span className="min-w-0 flex items-center gap-1.5">
            <span className="block text-[13px] text-gray-700 dark:text-gray-200 truncate">{row.title}</span>
            {statusBadge(row.active ? t.composerSkillInUse : t.composerBuiltinAuto, row.active ? 'green' : 'blue')}
          </span>
          <button type="button" disabled aria-label={row.id} title={t.composerReadonlySwitch}
            className={`relative inline-flex h-5 w-[34px] shrink-0 items-center rounded-full transition-colors cursor-not-allowed bg-[#34C759]/60`}>
            <span className="inline-block h-4 w-4 rounded-full bg-white shadow translate-x-[16px]" />
          </button>
        </div>
      );
      return (
        <div className="relative shrink-0">
          {triggerVariant === 'pill' ? (
            <button
              ref={triggerRef}
              type="button"
              data-testid={triggerTestId || 'composer-tool-menu-trigger'}
              onClick={() => setOpen(o => !o)}
              title={t.composerTools}
              aria-expanded={open}
              className="inline-flex h-8 min-w-0 max-w-[220px] items-center gap-1.5 overflow-hidden rounded-xl border px-2.5 transition-all cursor-pointer hover:-translate-y-px hover:shadow-sm focus-within:border-[#007AFF]/45 focus-within:ring-2 focus-within:ring-[#007AFF]/10 border-black/[0.07] bg-black/[0.025] text-[#1F1F1F] dark:border-white/[0.09] dark:bg-white/[0.055] dark:text-[#E8EAED]"
            >
              <span className="pointer-events-none min-w-0 truncate text-[11px] font-semibold">
                {t.composerTools}
              </span>
              {enabledCount > 0 && (
                <span className="min-w-4 h-4 rounded-full bg-[#007AFF] px-1 text-center text-[10px] font-bold leading-4 text-white shrink-0">{enabledCount}</span>
              )}
              <ChevronDown
                size={12}
                aria-hidden="true"
                className={`pointer-events-none ml-auto shrink-0 text-gray-400 transition-transform ${open ? 'rotate-180' : ''}`}
              />
            </button>
          ) : (
          <button type="button" ref={triggerRef} data-testid={triggerTestId || 'composer-tool-menu-trigger'} onClick={() => setOpen(o => !o)} title={t.composerTools}
            className={`relative shrink-0 flex items-center justify-center text-gray-700 dark:text-gray-200 transition-colors border ${compact ? 'w-9 h-9 rounded-full bg-transparent hover:bg-black/5 dark:hover:bg-white/10 border-transparent' : 'h-8 gap-1.5 rounded-[12px] px-2.5 text-[12px] font-semibold whitespace-nowrap bg-black/[0.045] dark:bg-white/[0.055] hover:bg-black/[0.07] dark:hover:bg-white/[0.09] border-black/[0.045] dark:border-white/[0.06]'}`}>
            <Wrench size={compact ? 18 : 13} className="opacity-80" />
            {!compact && t.composerTools}
            {enabledCount > 0 && (compact
              ? <span className="absolute -top-1 -right-1 min-w-[16px] h-4 px-1 text-[10px] leading-4 text-center font-bold bg-[#007AFF] text-white rounded-full">{enabledCount}</span>
              : <span className="min-w-4 h-4 rounded-full bg-[#007AFF] px-1 text-center text-[10px] font-bold leading-4 text-white shrink-0">{enabledCount}</span>)}
            {!compact && <ChevronDown size={13} className="opacity-50 shrink-0" />}
          </button>
          )}
          <ComposerPopover open={open} onClose={() => setOpen(false)} triggerRef={triggerRef} compact={compact}
            menuProps={{ 'data-testid': 'composer-tool-menu' }}
            desktopClassName="absolute bottom-full left-0 mb-2 w-72 max-h-[420px] z-50 overflow-y-auto custom-scrollbar bg-white dark:bg-[#1E1E20] border border-black/5 dark:border-white/10 rounded-2xl shadow-xl p-1.5">
                {toggleError && (
                  <div className="px-3 py-1.5 text-[11px] leading-4 text-[#FF3B30] dark:text-[#FF6B6B]" data-testid="composer-tool-menu-error">{toggleError}</div>
                )}
                {connectedServices.map(switchRow)}
                {toolRows.map(switchRow)}
                {localizedSkillRows.length === 0 ? (
                  (connectedServices.length === 0 && toolRows.length === 0) ? (
                    <div className="px-3 py-2 text-[13px] text-gray-400 dark:text-gray-500">{t.composerModeNone}</div>
                  ) : null
                ) : (
                  <>
                    {localizedSkillRows.map(row => row.switchable
                      ? switchRow(row)
                      : readonlySwitchRow(row))}
                    {/* 该 scope 全部技能被关：空态提示（组合目录为空 → 模型看不到任何技能） */}
                    {allSkillsDisabled && (
                      <div className="px-3 pt-1 pb-1 text-[11px] text-gray-400 dark:text-gray-500">{t.composerSkillAllDisabled}</div>
                    )}
                  </>
                )}
                {toolScope === 'code' && (
                  <>
                    <div className="h-px bg-black/5 dark:bg-white/10 my-1.5 mx-2" />
                    <div className="px-3 py-2">
                      <div className="flex items-center justify-between gap-2">
                        <span className="min-w-0">
                          <span className="block text-[13px] text-gray-700 dark:text-gray-200 truncate">
                            {t.composerProjectSkills}
                            <button type="button" onClick={() => setProjectSkillsHelp(true)} aria-label={t.composerProjectSkillsHelpTitle}
                              className="inline-flex items-center justify-center w-[15px] h-[15px] ml-1 rounded-full text-[10px] font-semibold leading-none text-gray-400 dark:text-gray-500 hover:text-gray-600 dark:hover:text-gray-300 hover:bg-black/5 dark:hover:bg-white/10 align-middle">?</button>
                          </span>
                          <span className="block text-[10px] text-gray-400 dark:text-gray-500">{t.composerProjectSkillsDesc}</span>
                        </span>
                        <Toggle checked={projectSkillsEnabled} onChange={toggleProjectSkills} aria-label="project-skills" disabled={toolSwitchDisabled || (hasActiveSession && projectSkillsEnabled && !pendingEnablesFor(toolScope).projectSkills)} size="sm" />
                      </div>
                      {projectSkillsEnabled && (
                        <div className="mt-1.5 text-[11px] leading-snug text-amber-600 dark:text-amber-400">{t.composerProjectSkillsWarning}</div>
                      )}
                    </div>
                  </>
                )}
                <div className="h-px bg-black/5 dark:bg-white/10 my-1.5 mx-2" />
                <button type="button" onClick={() => { setOpen(false); if (onGotoTools) onGotoTools(); }}
                  className="w-full flex items-center gap-2.5 px-3 py-2.5 text-[13px] text-gray-700 dark:text-gray-200 hover:bg-[#007AFF] hover:text-white rounded-xl transition-colors group">
                  <Store size={15} className="text-gray-400 group-hover:text-white/90" />
                  {t.composerManageTools}
                </button>
          </ComposerPopover>
          {projectSkillsHelp && createPortal(
            // biome-ignore lint/a11y/useKeyWithClickEvents: background click-to-close layer; the keyboard path is covered by the dialog's top-right close button
            // biome-ignore lint/a11y/noStaticElementInteractions: background click-to-close layer; non-interactive container
            <div className="fixed inset-0 z-[90] flex items-center justify-center p-4 bg-black/45" onClick={() => setProjectSkillsHelp(false)}>
              {/* biome-ignore lint/a11y/useKeyWithClickEvents: click-bubbling stop layer; keyboard events don't need bubbling here */}
              {/* biome-ignore lint/a11y/noStaticElementInteractions: click-bubbling stop layer; non-interactive container */}
              <div onClick={e => e.stopPropagation()} className="relative w-full max-w-[380px] rounded-[22px] shadow-2xl p-5 bg-white text-[#1F1F1F] dark:bg-[#1E1F20] dark:text-[#E3E3E3]">
                <div className="flex items-start justify-between gap-3 mb-4">
                  <div className="text-[16px] font-semibold">{t.composerProjectSkillsHelpTitle}</div>
                  <button type="button" onClick={() => setProjectSkillsHelp(false)} className="w-8 h-8 rounded-full flex items-center justify-center hover:bg-black/5 dark:hover:bg-white/10"><X size={17} /></button>
                </div>
                <div className="text-[12px] leading-relaxed text-[#5F6368] dark:text-[#AEB4BC]">{t.composerProjectSkillsHelpBody}</div>
                <div className="mt-3 text-[12px] font-medium">{t.composerProjectSkillsHelpDirsLabel}</div>
                <div className="mt-1.5 rounded-[14px] border p-3 border-black/10 bg-[#F8F9FA] dark:border-white/10 dark:bg-white/[0.035]">
                  {String(t.composerProjectSkillsHelpDirs).split('\n').map((dir, i) => (
                    <div key={dir} className="flex items-center gap-2 text-[11px] font-mono text-gray-600 dark:text-gray-300 py-0.5">
                      <span className="text-[10px] text-gray-400 dark:text-gray-500">{i + 1}</span>{dir}
                    </div>
                  ))}
                </div>
                <div className="mt-3 text-[11px] leading-snug text-amber-600 dark:text-amber-400">{t.composerProjectSkillsWarning}</div>
              </div>
            </div>,
            document.body
          )}
        </div>
      );
    };

export { ComposerModelSelector, ScaledHtmlPreview, ComposerToolMenu };
