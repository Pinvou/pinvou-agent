import { useEffect, useRef, useState } from 'react';
import { FileTypeIcon } from '../../components/files/FileTypeIcon.jsx';
import { Edit2, ExternalLink, FolderOpen, Maximize2, Minimize2, XCircle } from '../../components/icons.jsx';
import { bridge } from '../../hooks/useBridge.js';
import { formatLocalDateTime } from '../../shared/date-utils.js';
import { formatBytes } from '../../shared/format-number.js';
import { can, isWeb } from '../../shared/platform.js';
import { OFFICE_HTML_STYLE } from '../../shared/artifact-utils.js';
import { ScaledHtmlPreview } from '../settings/composer-shared.jsx';
import { cardBtnCls } from '../../shared/card-buttons.mjs';
import { useConversationSecondClock } from '../../hooks/useConversationSecondClock.js';
import { DESIGN_MESSAGE_TYPES, buildDesignRuntimeScript } from './design-runtime.js';
import { artifactPreviewInstallRuntimeMessage } from './artifact-preview-navigation.js';
import { DesignInspectorPanel } from './DesignInspectorPanel.jsx';
import { EditableMarkdownPreview } from './EditableMarkdownPreview.jsx';
import { peekRestorableMarkdownDraft, peekRestorableMarkdownDraftHtml } from './markdown-draft-cache.mjs';
import { isOwnedByCurrentEditor } from './markdown-callback-ownership.mjs';
import { mapMarkdownReloadResult } from './markdown-reload-result.mjs';
import { loadArtifactPreview } from './artifact-preview.js';
import { localizedVisualWarning, visualWarningNeedsDependencyCheck } from './visual-warning.js';

// Draft-cache reconciliation baseline for the Markdown preview (round-31
// review P1): while a confirmed write is still waiting for its save-side
// metadata, pv.text is the pre-save body and a render-time peek against it
// would evict records whose baseline is the just-confirmed content; the
// confirmed-save mirror (mdConfirmedSave) carries the confirmed disk truth
// until a real delivery (onSaved/onReloaded) or a fresh selection load
// supersedes it. Pure so the render-time call stays rule-clean.
const markdownPeekBaseline = (confirmedSave, selPath, pvText) => {
  if (confirmedSave && confirmedSave.path === selPath) return confirmedSave.text;
  return pvText || '';
};

const ArtifactTileIcon = ({ name, tileCls = 'w-9 h-9 rounded-[10px]', glyphCls = 'w-5 h-5' }) => {
      return (
        <span className={`shrink-0 inline-flex items-center justify-center bg-black/[0.04] dark:bg-white/[0.08] ${tileCls}`}>
          <FileTypeIcon name={name} className={glyphCls} />
        </span>
      );
    };
    // kind(后端分类) → 人话类型名;不在表里则回退扩展名大写。
    const apKindLabel = (t, kind, name) => {
      const m = t.apKinds && t.apKinds[kind];
      if (m) return m;
      const ext = ((name || '').split('.').pop() || '').toUpperCase();
      return ext || (kind || 'FILE');
    };
    const normalizeArtifactPath = (path) => String(path || '').replaceAll('\\', '/').toLowerCase();
    const sameArtifactPath = (left, right) => {
      const a = normalizeArtifactPath(left);
      const b = normalizeArtifactPath(right);
      return !!a && !!b && a === b;
    };
    const changeMatchesSession = (change, bs) => {
      if (!change || !change.sessionId || !bs?.activeSessionId) return true;
      return change.sessionId === bs.activeSessionId;
    };
    const HTML_ZOOM_OPTIONS = [
      { key: 'fit', labelKey: 'zoomFit' },
      { key: 'actual', labelKey: 'zoomActual' },
    ];
    const clampHtmlScale = (value) => Math.max(0.1, Math.min(3, Number(value) || 1));

    // Stable empty-array default: an inline [] is a new reference on every render, which makes memoized children re-render repeatedly.
    const EMPTY_DESIGN_CHANGES = [];

    // eslint-disable-next-line sonarjs/cognitive-complexity -- unified preview/design workbench panel: every state-machine branch maps to a preview kind or a design runtime event; splitting would sever the pv/sel linkage
    const ArtifactsPanel = ({ bs, t, onClose, onGotoSettings, isFullscreen = false, onToggleFullscreen, preferredArtifactPath, onPreviewArtifact, designCommand, selectedDesignElement, designChanges = EMPTY_DESIGN_CHANGES, onDesignElementSelected, onDesignChangeApplied, onDesignMutation, onDesignApplyChange, onDesignClearChanges, onDesignAiSubmit, designAiState, onDesignAiStateChange }) => {
      const uiA = t.uiArtifacts;
      // Visual editing (design workbench) is now a manual in-panel toggle:
      // no longer triggered by the session lane — any HTML artifact can
      // enter "edit mode" once fullscreen.
      const [designEditMode, setDesignEditMode] = useState(false);
      const canOpenContainingFolder = can('externalSystemOpen');
      const canDownloadArtifacts = can('artifactDownload');
      // 下载/打开入口的平台口径:Web 需能力位,桌面恒可用(与 meta footer、
      // 兜底卡的既有内联条件一致,抽出来给全屏头部复用)。
      const downloadSupported = !isWeb || canDownloadArtifacts;
      const artifacts = (bs && bs.artifacts) || [];
      const activeSessionId = bs && bs.activeSessionId;
      const initialPreviewArtifact = preferredArtifactPath
        ? artifacts.find((a) => sameArtifactPath(a.path, preferredArtifactPath))
        : artifacts[artifacts.length - 1] || null;
      const initialSelectedArtifact = initialPreviewArtifact || artifacts[artifacts.length - 1] || null;
      const [tab, setTab] = useState(initialSelectedArtifact ? 'preview' : 'list');     // 'list' | 'preview'
      const [sel, setSel] = useState(initialSelectedArtifact ? { ...initialSelectedArtifact, sessionId: initialSelectedArtifact.sessionId || activeSessionId } : null);        // 选中的 artifact { path, basename }
      const [pv, setPv] = useState(initialSelectedArtifact ? { loading: true } : {});            // 预览态
      const [infos, setInfos] = useState({});      // path → { size, kind, modified }(列表行元信息)
      const [externalUpdateBlocked, setExternalUpdateBlocked] = useState(/** @type {false|'removed'|'modified'|'read_failed'} */ (false));
      const [htmlZoomMode, setHtmlZoomMode] = useState('fit');
      const [htmlScale, setHtmlScale] = useState(1);
      const [htmlCustomScale, setHtmlCustomScale] = useState(1);
      const [htmlZoomMenuOpen, setHtmlZoomMenuOpen] = useState(false);
      const [artifactMenuOpen, setArtifactMenuOpen] = useState(false);
      const fullscreenDownloadReady = isFullscreen && tab === 'preview' && sel && downloadSupported;
      const showDesignWorkbench = isFullscreen && designEditMode && pv.kind === 'html';
      const mdPreviewRef = useRef(null);
      const designFrameRef = useRef(null);
      const designRuntimeScriptRef = useRef(null);
      const designAiTimerRef = useRef(null);
      const designChangesRef = useRef(designChanges);
      // eslint-disable-next-line react-hooks/refs -- latest-ref sync: read only in callbacks/events (publishing design changes); render output does not depend on it
      designChangesRef.current = designChanges;
      // 当前选中文件的实时引用：重读/保存在途结果的提交点用它核对「发起方
      // 是否仍是当前选择」——异步等待结束后 effect/回调闭包里的 sel 已可能
      // 过期（2026-11-28 评审 P2-①）。
      const selRef = useRef(sel);
      // eslint-disable-next-line react-hooks/refs -- latest-ref sync: read only in async save/reload callbacks to re-verify the originating selection; render output does not depend on it
      selRef.current = sel;
      // Markdown 编辑器会话号（2026-11-28 评审 P2-① 第三轮）：每次装载预览
      // （preview() 触发 loading 重挂）自增一次。会话号在编辑器挂载期间稳
      // 定——普通重渲染不改号（useImperativeHandle 会随渲染重建句柄对象，
      // ref 对象判据因此失真）；同文件重开与换文件都开新会话。保存/重读的
      // 提交点用它区分「同一会话的迟到结果」与「新会话」。
      const mdEditorSessionRef = useRef(1);
      // 命中当前 Markdown 预览的最新磁盘更新通知序号（2026-11-28 评审 P2）：
      // 命中当前文件的通知都推进序号——更新（无论是否真的发起了新一轮读取，
      // 编辑器脏稿会让重读在入口早退、不推进代际）与删除（删除分支不发起新
      // 读取，登记后直接呈现警告/占位）。在途重读的提交点据此核对「等待窗口
      // 内有无更新的文件通知」，使已取得旧正文、还在等元信息的读取过期作废，
      // 不再用旧正文覆盖磁盘更新、清掉较新的横幅。
      const mdNotifySeqRef = useRef(0);
      // Write-confirmation mirror (round-31 review P1): the editor's write
      // confirmation lands the content on disk BEFORE the save-side metadata
      // wait delivers a preview back-fill, so between the two the panel's
      // pv.text is still the pre-save body. The render-time draft peek
      // reconciles record baselines against that stale text and would evict
      // records whose baseline is the just-confirmed content (a draft typed
      // during the wait dies at the next panel redraw). The editor delivers
      // the confirmed content here (onWriteConfirmed); the peek reconciles
      // against the mirror until a real delivery (onSaved/onReloaded) or a
      // fresh selection load supersedes it. State, not a ref: the render-time
      // reconciliation reads it (refs must not be accessed during render).
      const [mdConfirmedSave, setMdConfirmedSave] = useState(null);

      const currentZoomOption = HTML_ZOOM_OPTIONS.find((option) => option.key === htmlZoomMode) || HTML_ZOOM_OPTIONS[0];
      const setPresetZoomMode = (mode) => {
        setHtmlZoomMode(mode);
        setHtmlZoomMenuOpen(false);
      };
      const adjustHtmlCustomScale = (delta) => {
        const next = clampHtmlScale((htmlZoomMode === 'custom' ? htmlCustomScale : htmlScale) + delta);
        setHtmlCustomScale(next);
        setHtmlZoomMode('custom');
      };
      const handleHtmlCustomScaleChange = (scale) => {
        setHtmlCustomScale(clampHtmlScale(scale));
        setHtmlZoomMode('custom');
      };
      const designAiText = designAiState.text || '';
      const designAiStatus = designAiState.status || 'idle';
      const designAiLastPrompt = designAiState.lastPrompt || '';
      const designAiPendingPath = designAiState.pendingPath || '';
      const designAiStartedAt = Number(designAiState.startedAt || 0);
      // 1s tick: only while a design AI request is in flight (sending/running); the baseline syncs on mount/activation.
      const designAiNow = useConversationSecondClock(designAiStatus === 'sending' || designAiStatus === 'running');
      const designAiElapsedSec = designAiStartedAt > 0 ? Math.max(0, Math.round((designAiNow - designAiStartedAt) / 1000)) : 0;
      const setDesignAiStatePatch = (patchOrUpdater) => {
        const apply = (prev) => {
          const base = prev || { text: '', status: 'idle', lastPrompt: '', pendingPath: '', startedAt: 0 };
          const patch = typeof patchOrUpdater === 'function' ? patchOrUpdater(base) : patchOrUpdater;
          return { ...base, ...patch };
        };
        onDesignAiStateChange(apply);
      };
      const describeDesignAiActivity = () => {
        if (designAiStatus === 'updated') return uiA.aiRefreshed;
        if (designAiStatus === 'no-update') return uiA.aiCanContinue;
        if (designAiStatus === 'cancelled') return '';
        if (bs?.thinking?.active && bs.thinking.phase === 'tool' && bs.thinking.toolName) {
          return uiA.aiCallingTool(bs.thinking.toolName);
        }
        if (bs?.thinking?.active) return uiA.aiThinking;
        if (bs?.busy) return uiA.aiWaitingModel;
        if (designAiStatus === 'sending') return uiA.aiSent;
        return '';
      };
      const designAiStatusTitle = (() => {
        const suffix = (designAiStatus === 'sending' || designAiStatus === 'running') && designAiStartedAt ? ` · ${designAiElapsedSec}s` : '';
        if (designAiStatus === 'updated') return uiA.aiUpdated;
        if (designAiStatus === 'no-update') return uiA.aiNoUpdate;
        if (designAiStatus === 'cancelled') return uiA.aiStopped;
        return uiA.aiAdjusting(suffix);
      })();
      const designAiActivity = describeDesignAiActivity();
      const designAiStatusDetail = [designAiLastPrompt, designAiActivity].filter(Boolean).join(' · ');
      const submitDesignAiText = (event) => {
        event.preventDefault();
        const text = designAiText.trim();
        if (!text || !onDesignAiSubmit) return;
        onDesignAiSubmit(text);
        setDesignAiStatePatch({
          text: '',
          lastPrompt: text,
          pendingPath: sel && sel.path || '',
          status: bs && bs.busy ? 'running' : 'sending',
          startedAt: Date.now(),
        });
      };
      const resetDesignAiStatusSoon = (delay = 2200) => {
        if (designAiTimerRef.current) window.clearTimeout(designAiTimerRef.current);
        designAiTimerRef.current = window.setTimeout(() => {
          setDesignAiStatePatch({ status: 'idle', lastPrompt: '', pendingPath: '', startedAt: 0 });
        }, delay);
      };
      const cancelDesignAi = () => {
        if (bridge.chat && bridge.chat.cancelGeneration) bridge.chat.cancelGeneration().catch(() => {});
        setDesignAiStatePatch({ status: 'cancelled', startedAt: 0 });
        resetDesignAiStatusSoon(1400);
      };

      function destroyDesignRuntime() {
        const frame = designFrameRef.current;
        if (!frame || !frame.contentWindow) return;
        try {
          frame.contentWindow.postMessage({ type: DESIGN_MESSAGE_TYPES.DESTROY }, '*');
        } catch {
          // ignore
        }
      }

      function postDesignCommand(message) {
        const frame = designFrameRef.current;
        if (!frame || !frame.contentWindow || !message) return false;
        try {
          frame.contentWindow.postMessage(message, '*');
          return true;
        } catch {
          return false;
        }
      }

      function replayDesignChanges() {
        designChangesRef.current
          .filter((change) => change && change.status !== 'failed' && change.selector)
          .forEach((change) => {
            postDesignCommand({
              type: DESIGN_MESSAGE_TYPES.APPLY_CHANGE,
              payload: {
                selector: change.selector,
                changeId: change.id,
                changeType: change.type,
                property: change.property,
                oldValue: change.oldValue,
                value: change.newValue,
              },
            });
          });
      }

      function injectDesignRuntime(frame) {
        designFrameRef.current = frame || null;
        if (!showDesignWorkbench || !frame || !frame.contentWindow) return;
        try {
          if (!designRuntimeScriptRef.current) designRuntimeScriptRef.current = buildDesignRuntimeScript();
          // sandbox 收紧后（allow-scripts，无 allow-same-origin）父窗口不能再
          // contentWindow.eval 注入：经帧内 bootstrap 的安装中继在本帧内 eval。
          // 帧本就允许脚本执行，runtime 与页面自身脚本同权限，无提权；安装失败
          // 经 design runtime 的错误通道回报（onMessage 监听器已有 ERROR 分支）。
          frame.contentWindow.postMessage(
            artifactPreviewInstallRuntimeMessage(designRuntimeScriptRef.current),
            '*',
          );
        } catch (error) {
          console.warn('[pinvou3][artifacts] design runtime inject failed', error);
        }
      }

      const handlePreviewFrameLoad = (frame) => {
        injectDesignRuntime(frame);
      };

      // Exit-edit-mode boundary: destroy the iframe runtime and reset the
      // AI-adjustment state and the selected element (the main session's
      // generation is not cancelled — AI file edits may continue, just
      // without visual editing). If the selected element is not cleared, the
      // composer placeholder stays stuck on "adjust selected element".
      function exitDesignEditMode() {
        destroyDesignRuntime();
        setDesignEditMode(false);
        setDesignAiStatePatch({ status: 'idle', lastPrompt: '', pendingPath: '', startedAt: 0 });
        if (onDesignElementSelected) onDesignElementSelected(null);
      }

      useEffect(() => {
        if (!showDesignWorkbench) {
          destroyDesignRuntime();
          return;
        }
        injectDesignRuntime(designFrameRef.current);
        // eslint-disable-next-line react-hooks/exhaustive-deps -- re-inject only when the preview document identity changes; depending on the inject function itself would break that trigger timing
      }, [showDesignWorkbench, tab, pv.kind, pv.text, pv.visual && pv.visual.html]);

      // Auto-exit edit mode on artifact switch / tab switch: record the scope
      // on entering edit mode, and exit as soon as the scope changes
      // (including a different artifact). Leaving fullscreen unmounts this
      // panel instead of reaching this effect; ChatView resets the selected
      // element on that path.
      const designEditScopeKey = sel && sel.path ? `${tab}:${sel.path}` : null;
      const designEditEnteredScopeRef = useRef(null);
      useEffect(() => {
        if (!designEditMode) return;
        if (tab !== 'preview' || designEditEnteredScopeRef.current !== designEditScopeKey) {
          exitDesignEditMode();
        }
        // eslint-disable-next-line react-hooks/exhaustive-deps -- reset only on scope switches; designEditMode itself is set by user action
      }, [designEditScopeKey]);

      useEffect(() => {
        if (!showDesignWorkbench || !designCommand || !designCommand.seq) return;
        if (designCommand.kind === 'apply') {
          const ok = postDesignCommand({
            type: DESIGN_MESSAGE_TYPES.APPLY_CHANGE,
            payload: designCommand.payload,
          });
          if (!ok && onDesignChangeApplied) {
            onDesignChangeApplied({ changeId: designCommand.payload && designCommand.payload.changeId, ok: false, error: 'design runtime is not ready' });
          }
        } else if (designCommand.kind === 'clear') {
          postDesignCommand({ type: DESIGN_MESSAGE_TYPES.CLEAR_CHANGES });
        }
        // eslint-disable-next-line react-hooks/exhaustive-deps -- trigger once per command sequence number; the designCommand object/callback is a new reference on every render
      }, [showDesignWorkbench, designCommand && designCommand.seq]);

      useEffect(() => {
        const onMessage = (event) => {
          const data = event && event.data;
          if (!data || data.source !== 'pinvou-design-runtime') return;
          // 来源校验不设豁免（r8）：`designFrameRef.current &&` 形态在安装尚未
          // 登记（designFrameRef 为 null，例如仅文件预览弹层在屏）时放行任意
          // 窗口的同标记消息，伪造的选中元素/变更记录会直接喂进 design 工作台
          // ——帧未登记就不存在合法的帧内来源，一律拒绝。
          if (!designFrameRef.current || event.source !== designFrameRef.current.contentWindow) return;
          if (data.type === DESIGN_MESSAGE_TYPES.READY) {
            replayDesignChanges();
          } else if (data.type === DESIGN_MESSAGE_TYPES.ELEMENT_SELECTED) {
            const element = data.payload && data.payload.element;
            if (onDesignElementSelected) onDesignElementSelected(element || null);
          } else if (data.type === DESIGN_MESSAGE_TYPES.ERROR) {
            console.warn('[pinvou3][artifacts] design runtime error', data.payload && data.payload.error);
          } else if (data.type === DESIGN_MESSAGE_TYPES.CHANGE_APPLIED) {
            if (onDesignChangeApplied) onDesignChangeApplied(data.payload || {});
          } else if (data.type === DESIGN_MESSAGE_TYPES.ELEMENT_MUTATED && onDesignMutation) onDesignMutation(data.payload || {});
        };
        window.addEventListener('message', onMessage);
        return () => {
          window.removeEventListener('message', onMessage);
          destroyDesignRuntime();
        };
        // eslint-disable-next-line react-hooks/exhaustive-deps -- the event listener only needs to mount once; callbacks are forwarded via ref/params, and adding them as deps would repeatedly rebind and replay design changes
      }, [onDesignElementSelected, onDesignMutation]);

      async function flushMarkdownPreview() {
        if (tab !== 'preview' || pv.kind !== 'md' || !mdPreviewRef.current) return true;
        return mdPreviewRef.current.flush();
      }

      function hasDirtyMarkdownPreview() {
        return tab === 'preview' && pv.kind === 'md' && !!mdPreviewRef.current?.hasDirty();
      }

      // 重读结果 → 横幅(2026-11-27 评审 P2-2):成功清横幅、编辑冲突呈现
      // 「外部更新未应用」、读取故障呈现重试入口;'stale'(等待窗口内已
      // 切换文件)保持横幅原状。映射逐值比较,禁止真值短路。
      function applyMarkdownReloadOutcome(result) {
        const outcome = mapMarkdownReloadResult(result);
        if (outcome === 'keep') return;
        setExternalUpdateBlocked(outcome === 'clear' ? false : outcome);
      }

      // 进面板 / artifacts 变化 → 批量拉元信息(给列表行的「最后修改」+ 类型)
      const pathsKey = artifacts.map((a) => a.path).join('|');
      useEffect(() => {
        let cancelled = false;
        (async () => {
          const entries = await Promise.all(artifacts.map(async (a) => {
            try { return [a.path, await bridge.artifacts.artifactInfo(a.path)]; }
            catch { return [a.path, null]; }
          }));
          if (cancelled) return;
          const m = {};
          entries.forEach(([p, i]) => { if (i) m[p] = i; });
          setInfos(m);
        })();
        return () => { cancelled = true; };
        // eslint-disable-next-line react-hooks/exhaustive-deps -- pathsKey is a stable digest of artifacts; depending on the artifacts array directly would refetch on every reference change
      }, [pathsKey, activeSessionId]);

      // 切 session(artifacts 整批换了)→ 选中文件已不在新列表 → 清预览、退回列表。
      // 路径含 session id,故「不在列表」可靠区分换 session vs 同 session 内新增文件。
      // Round-16 review P1: web relative paths do NOT embed the session, so a
      // same relative path in the NEW session must not keep the old session's
      // selection alive — the mounted editor would keep reading/writing the
      // old file identity while the panel shows the other workspace. On web a
      // selection only survives when it belongs to the active session; the
      // flush below persists the draft through the owning session before the
      // editor unmounts (same contract as the path-mismatch branch).
      const selectedSessionStale = !!(sel && isWeb && sel.sessionId && activeSessionId
        && sel.sessionId !== activeSessionId);
      useEffect(() => {
        if (selectedSessionStale) {
          let cancelled = false;
          (async () => {
            const ok = await flushMarkdownPreview();
            if (cancelled || !ok) return;
            setSel(null); setPv({}); setTab('list');
          })();
          return () => { cancelled = true; };
        }
        if (sel && artifacts.every((a) => a.path !== sel.path)) {
          const change = bs && bs.artifactChange;
          if (
            changeMatchesSession(change, bs) &&
            change?.event === 'removed' &&
            sameArtifactPath(change.path, sel.path)
          ) {
            if (hasDirtyMarkdownPreview()) {
              // eslint-disable-next-line react-hooks/set-state-in-effect -- deleted externally while local unsaved edits exist: synchronously flag the interception so dirty data is not overwritten
              setExternalUpdateBlocked('removed');
              setTab('preview');
              return;
            }
            setPv({ missing: true, info: null });
            setTab('preview');
            setExternalUpdateBlocked(false);
            return;
          }
          let cancelled = false;
          (async () => {
            const ok = await flushMarkdownPreview();
            if (cancelled || !ok) return;
            setSel(null); setPv({}); setTab('list');
          })();
          return () => { cancelled = true; };
        }
        // eslint-disable-next-line react-hooks/exhaustive-deps -- trigger on the pathsKey + session digest; depending on closure functions like flush/hasDirty would change the trigger frequency
      }, [pathsKey, activeSessionId]);

      async function preview(a, options = {}) {
        const ok = options.skipFlush ? true : await flushMarkdownPreview();
        if (!ok) return;
        const selected = { ...a, sessionId: a.sessionId || activeSessionId };
        setSel(selected);
        onPreviewArtifact?.(selected);
        setTab('preview');
        // 每次装载预览都是新编辑器会话（P2-① 第三轮）：编辑器随 loading
        // 重挂，同文件重开与换文件都换会话；旧会话的在途回调在提交点作废。
        mdEditorSessionRef.current += 1;
        setPv({ loading: true });
        setExternalUpdateBlocked(false);
      }

      useEffect(() => {
        if (!sel || !sel.path || !pv.loading) return;
        let cancelled = false;
        (async () => {
          // Owning-session binding (round-16 review P1): read the selected
          // file through the session it was selected from, so a same relative
          // path in another session can never resolve this preview to the
          // other workspace (bridge default: active session).
          const result = await loadArtifactPreview(sel.path, isWeb ? (sel.sessionId || activeSessionId) : undefined, { includeInfo: true, includeJson: true, isCancelled: () => cancelled });
          if (!cancelled) {
            // A fresh selection load brings its own disk truth (round-31
            // review P1): a stale confirmation mirror from a previous
            // selection must not reconcile the new file's records.
            setMdConfirmedSave(null);
            setPv(result);
          }
        })();
        return () => { cancelled = true; };
        // eslint-disable-next-line react-hooks/exhaustive-deps -- load once on the selected-path + loading edge only; unrelated deps like artifacts would trigger duplicate fetches
      }, [sel && sel.path, pv.loading]);

      useEffect(() => {
        if (pv.loading || artifacts.length === 0) return;
        const preferred = preferredArtifactPath
          ? artifacts.find((a) => sameArtifactPath(a.path, preferredArtifactPath))
          : null;
        const fallback = artifacts[artifacts.length - 1] || null;
        const target = preferred || (sel ? null : fallback);
        if (!target) return;
        if (sel && sameArtifactPath(sel.path, target.path)) return;
        // eslint-disable-next-line react-hooks/set-state-in-effect -- auto-select the newest artifact when entering the panel; a one-off sync of the external list into local selection state
        preview(target, { skipFlush: !sel });
        // eslint-disable-next-line react-hooks/exhaustive-deps -- auto-select only needs evaluating on candidate-set/selected-path change edges; depending on the preview function would retrigger it repeatedly
      }, [preferredArtifactPath, pathsKey, activeSessionId, sel && sel.path, pv.loading]);

      // 提取复杂依赖表达式（react-hooks/exhaustive-deps）：依赖语义不变。
      const artifactMenuSelPath = sel && sel.path;
      useEffect(() => {
        // eslint-disable-next-line react-hooks/set-state-in-effect -- synchronously collapse the menu on selection/tab switch; no cascading render risk
        setArtifactMenuOpen(false);
      }, [artifactMenuSelPath, tab]);

      async function handleTabSelect(key) {
        if (key === tab) return;
        const ok = await flushMarkdownPreview();
        if (!ok) return;
        setTab(key);
      }

      // 纯导航动作（退出全屏 / 关闭面板）不得被 flush 的落定口径挡住
      // （PR #940 审查 L08 P0）：保存持续失败时（例如 10MiB 大小拒绝——本
      // 面板的 fullscreenDownloadReady 入口就是以这种持续失败为前提），
      // saveNow 恒返回 false，全屏面板的唯一退出路径（本 toggle 与关闭按钮）
      // 若仍要求落定，用户会被困在整屏 portal 里只能重启应用。
      // 因此导航前仍尽力 flush 一次（把能落盘的内容落盘），但 flush 的结果
      // ——包括失败与异常——一律不阻断导航。未落定的草稿不会因此丢失：
      // saveNow 在写入前已按路径登记草稿缓存（rememberMarkdownDraft），重挂
      // 面板会按路径恢复；卸载后的迟到结算由 editorMountedRef +
      // mayDiscardMarkdownDraft 挡住，不会按路径清掉新实例的新稿。
      // 破坏性动作（切换产物 preview、切换标签 handleTabSelect、换 session
      // 丢弃选中）不受本函数影响，仍严格等待落定才交出控制权——它们会销毁
      // 当前编辑上下文，必须先确知草稿已落盘。
      async function navigateAfterBestEffortFlush(navigate) {
        try {
          await flushMarkdownPreview();
        } catch {
          // 保存通道异常同样不得阻断导航：用户必须始终能离开全屏。
        }
        navigate();
      }

      async function handleClose() {
        await navigateAfterBestEffortFlush(() => onClose?.());
      }

      // 布局切换（侧栏↔全屏）即卸载重挂面板与编辑器（2026-11-28 评审 P2-②
      // 第三轮）：旧实例的在途保存若拖到新实例装载、用户续写之后才结算，
      // 按路径清缓存就会清掉新稿——该风险由编辑器侧的 editorMountedRef 核对
      // 承担（mayDiscardMarkdownDraft 要求本实例仍是活动编辑器），不再由这里
      // 的落定闸门承担：闸门只会把持续保存失败的用户困在全屏里。
      // ChatView 的 onToggleFullscreen 按布尔直设目标态，等待窗口内的重复
      // 点击是幂等的。
      async function handleToggleFullscreen() {
        await navigateAfterBestEffortFlush(() => onToggleFullscreen?.());
      }

      // 编辑器保存/重读成功 → 更新预览与元信息（2026-11-27 评审 P2-2）。
      // 2026-11-28 评审 P2-① 第三轮：提交前核对会话号 + 原始路径两把钥匙。
      // 旧口径只按归一化路径核对——同文件重开后旧编辑器的迟到回调仍被当成
      // 当前结果（改正文、mtime 并清掉当前横幅）；大小写敏感文件系统上两份
      // 仅大小写不同的文件也会互相认账。会话核对同时修正 ref 对象判据的误伤：
      // 普通重渲染不再被误判成换了实例，首次失败横幅与重试入口得以保留。
      function updateMarkdownPreview(text, info, forPath, forSession) {
        if (!isOwnedByCurrentEditor({ callbackSession: forSession, liveSession: mdEditorSessionRef.current, callbackPath: forPath, livePath: selRef.current?.path })) return;
        // A delivered disk truth supersedes the confirmation mirror (round-31
        // review P1): from here the preview text itself is the reconciliation
        // baseline again.
        setMdConfirmedSave(null);
        setPv((prev) => ({ ...prev, text, info: info || prev.info }));
        setExternalUpdateBlocked(false);
        if (selRef.current?.path && info) {
          setInfos((prev) => ({ ...prev, [selRef.current.path]: info }));
        }
      }

      // Write-confirmation mirror intake (round-31 review P1): the editor
      // delivers the just-confirmed content synchronously at write
      // confirmation, before the save-side metadata wait. Ownership uses the
      // same two keys as the save/reload deliveries.
      function confirmMarkdownPreview(text, forPath, forSession) {
        if (!isOwnedByCurrentEditor({ callbackSession: forSession, liveSession: mdEditorSessionRef.current, callbackPath: forPath, livePath: selRef.current?.path })) return;
        setMdConfirmedSave({ path: forPath, text });
      }

      useEffect(() => {
        const change = bs && bs.artifactChange;
        if (!change?.seq || !sel || tab !== 'preview') return;
        if (!changeMatchesSession(change, bs)) return;
        if (!sameArtifactPath(change.path, sel.path)) return;
        if (['sending', 'running', 'refreshing'].includes(designAiStatus)) {
          // The state lives in ChatView (onDesignAiStateChange); synchronously flip it when a disk change arrives, avoiding a stale status indicator.
          setDesignAiStatePatch({ status: 'updated', startedAt: 0 });
          resetDesignAiStatusSoon();
        }
        if (change.event === 'removed') {
          // 登记通知序号（2026-11-28 评审 P2 删除分支）：删除通知与更新通知
          // 同权推进——先使该文件的在途读取失效，再处理删除分支。删除不发起新
          // 一轮读取（本分支登记后即早退），若不推进序号，较早拿到旧正文、
          // 还在等元信息的读取对删除不可见：用户把脏稿撤销回旧基线后旧读取
          // 照常提交，删除前正文被当成当前已保存内容，并把刚呈现的删除警告
          // 清掉。脏稿保护（保留编辑器 + 删除警告）在此之后原样执行。
          mdNotifySeqRef.current = change.seq;
          if (hasDirtyMarkdownPreview()) {
            // eslint-disable-next-line react-hooks/set-state-in-effect -- deleted externally while local unsaved edits exist: synchronously flag the interception so dirty data is not overwritten
            setExternalUpdateBlocked('removed');
            return;
          }
          setPv({ missing: true, info: null });
          setExternalUpdateBlocked(false);
          return;
        }
        let cancelled = false;
        (async () => {
          if (pv.kind === 'md' && mdPreviewRef.current) {
            // 登记通知序号（2026-11-28 评审 P2）：先于本轮重读推进——即使
            // 下面这次重读因脏稿在入口早退（没有读取、不推进代际），通知
            // 本身也已使更早 in-flight 读取的正文过期。
            mdNotifySeqRef.current = change.seq;
            // 2026-11-28 评审 P2-①：提交重读结果前核对「编辑器会话」与
            // 「当前选择」。等待窗口内切换产物会卸载重挂编辑器，在途的旧
            // 重读若照常回调，就会把旧产物正文（或其横幅）投给新产物名下的
            // 预览；会话已开新（含同文件重开、已卸载）或选中文件已变时，
            // 本轮结果整体作废。普通重渲染不改会话号——首次失败横幅与
            // 重试入口不会被等待窗口内的重渲染误伤。
            const reloadedPath = sel?.path;
            const session = mdEditorSessionRef.current;
            const result = await mdPreviewRef.current.reloadFromDisk({ force: false });
            if (cancelled || mdEditorSessionRef.current !== session) return;
            if (selRef.current?.path !== reloadedPath) return;
            // 2026-11-27 评审 P2：读取故障（'read_failed'）与编辑冲突（false）
            // 分开呈现——干净编辑器的重读失败不是「未保存编辑冲突」；
            // 'read_failed' 是真值字符串，必须经逐值映射，不能真假短路。
            applyMarkdownReloadOutcome(result);
            return;
          }
          // round-12 L14-3：base 的取消守卫在 race-cluster 重构中从非-md
          // 分支脱落——effect 清理（新 seq 或卸载）后的 stale 续体仍会带
          // 旧选择触发父级 preview 回调。恢复同向守卫（md 分支的三重守卫
          // 语义在这里的轻量对应）。
          if (cancelled) return;
          if (sel) await preview(sel);
        })();
        return () => { cancelled = true; };
        // eslint-disable-next-line react-hooks/exhaustive-deps -- trigger only on the artifactChange.seq edge; other deps would re-evaluate the preview refresh on every render
      }, [bs?.artifactChange?.seq]);

      useEffect(() => {
        if (designAiStatus === 'sending' && bs && bs.busy) {
          // The state lives in ChatView (onDesignAiStateChange); synchronously advance the AI state machine sending→running on the busy edge.
          setDesignAiStatePatch((current) => ({ status: 'running', startedAt: current.startedAt || Date.now() }));
        }
        if ((designAiStatus === 'sending' || designAiStatus === 'running') && bs && !bs.busy) {
          if (designAiTimerRef.current) window.clearTimeout(designAiTimerRef.current);
          designAiTimerRef.current = window.setTimeout(() => {
            setDesignAiStatePatch((current) => {
              if (current.status !== 'sending' && current.status !== 'running') return {};
              return { status: designAiPendingPath ? 'no-update' : 'idle', startedAt: 0 };
            });
            if (designAiPendingPath) resetDesignAiStatusSoon(2600);
          }, 3500);
        }
        // eslint-disable-next-line react-hooks/exhaustive-deps -- the state machine is driven by busy/status edges; adding function deps would rebuild the timer repeatedly
      }, [bs && bs.busy, designAiStatus, designAiPendingPath]);

      useEffect(() => () => {
        if (designAiTimerRef.current) window.clearTimeout(designAiTimerRef.current);
      }, []);

      const muted = 'text-[#757575] dark:text-[#8E8E8E]';
      // VisualResult 的原始 warning 文案是中文，不渲染原始串：已知
      // warning_code 渲染三语文案；转换失败（LibreOffice 路径）额外给出
      // 依赖安装入口。
      const dependencyCheckButton = (vis) => (
        visualWarningNeedsDependencyCheck(vis) && onGotoSettings
          ? <button type="button" onClick={onGotoSettings} className={`px-2 py-1 rounded-full font-medium bg-black/5 hover:bg-black/10 text-[#1F1F1F] dark:bg-white/10 dark:hover:bg-white/20 dark:text-[#E3E3E3]`}>{t.depGoInstall || t.depInstallBtn}</button>
          : null
      );
      const visualWarningLabel = (vis) => localizedVisualWarning(vis, t.artifactPreview);
      const tabBtn = (key, label) => {
        const active = tab === key;
        const disabled = key === 'preview' && !sel;
        return (
          <button type="button" key={key} disabled={disabled}
            onClick={() => !disabled && handleTabSelect(key)}
            className={`px-4 py-1.5 rounded-full text-[13px] font-medium transition-colors
              ${active ? 'bg-[#E8EDF2] text-[#1F1F1F] dark:bg-[#333537] dark:text-[#E3E3E3]'
                : disabled ? 'text-[#BDC1C6] dark:text-[#5F6368] cursor-not-allowed'
                : 'text-[#444746] hover:bg-[#F0F4F9] dark:text-[#C4C7C5] dark:hover:bg-[#282A2C]'}`}>
            {label}
          </button>
        );
      };
      const renderArtifactSwitcher = () => {
        if (tab !== 'preview' || !sel) {
          return (
            <div className={`flex items-center gap-1 rounded-full p-0.5 bg-[#F0F4F9] dark:bg-[#141517]`}>
              {tabBtn('list', t.apTabList)}
              {tabBtn('preview', t.apTabPreview)}
            </div>
          );
        }
        const info = infos[sel.path];
        return (
          <div className="relative min-w-0">
            <button
              type="button"
              data-testid="artifact-switcher-button"
              onClick={() => setArtifactMenuOpen((open) => !open)}
              className={`flex h-9 max-w-[360px] items-center gap-2 rounded-full border px-3 text-left text-[13px] font-semibold shadow-sm transition-colors border-black/[0.06] bg-white text-[#1D1D1F] hover:bg-[#F5F5F7] dark:border-white/10 dark:bg-[#2C2C2E] dark:text-[#F5F5F7] dark:hover:bg-[#3A3A3C]`}
              aria-haspopup="menu"
              aria-expanded={artifactMenuOpen ? 'true' : 'false'}
              title={sel.basename}
            >
              <ArtifactTileIcon name={sel.basename} tileCls="w-6 h-6 rounded-[8px]" glyphCls="w-3.5 h-3.5" />
              <span className="min-w-0 truncate">{sel.basename}</span>
              {artifacts.length > 1 && <span className={`shrink-0 rounded-full px-1.5 py-0.5 text-[11px] bg-[#F2F2F7] text-[#6E6E73] dark:bg-white/10 dark:text-[#D1D1D6]`}>{artifacts.length}</span>}
              <span className={`shrink-0 text-[10px] text-[#85858B] dark:text-[#A1A1AA]`}>▼</span>
            </button>
            {artifactMenuOpen && (
              <div
                data-testid="artifact-switcher-menu"
                role="menu"
                className={`absolute left-0 top-11 z-40 w-[320px] max-w-[calc(100vw-48px)] rounded-[18px] border p-1.5 shadow-2xl backdrop-blur-2xl border-black/10 bg-white/95 text-[#1D1D1F] dark:border-white/10 dark:bg-[#2C2C2E]/95 dark:text-[#F5F5F7]`}
              >
                <div className={`px-3 pb-1 pt-1 text-[11px] font-medium text-[#636366] dark:text-[#A1A1AA]`}>
                  {uiA.switchArtifact}
                </div>
                {artifacts.map((a) => {
                  const itemInfo = infos[a.path];
                  const active = sel && sameArtifactPath(sel.path, a.path);
                  return (
                    // biome-ignore lint/a11y/useFocusableInteractive: menu-item container; the keyboard path is handled by the inner real button (artifact-switcher-item)
                    <div
                      key={a.path}
                      role="menuitem"
                      className={`group flex w-full items-center gap-1 rounded-[12px] transition-colors ${
                        active
                          ? 'bg-[#E5F0FF] dark:bg-[#0A84FF]/[0.24]'
                          : 'hover:bg-black/[0.05] dark:hover:bg-white/10'
                      }`}
                      title={a.path}
                    >
                      <button
                        type="button"
                        data-testid="artifact-switcher-item"
                        onClick={() => { setArtifactMenuOpen(false); preview(a); }}
                        className="flex min-w-0 flex-1 items-center gap-2 rounded-[12px] px-2.5 py-2 text-left"
                      >
                        <ArtifactTileIcon name={a.basename} tileCls="w-8 h-8 rounded-[10px]" glyphCls="w-4 h-4" />
                        <span className="min-w-0 flex-1">
                          <span className={`block truncate text-[13px] font-medium text-[#1D1D1F] dark:text-[#F5F5F7]`}>{a.basename}</span>
                          <span className={`block truncate text-[11px] text-[#636366] ${active ? 'dark:text-[#D1D1D6]' : 'dark:text-[#A1A1AA] dark:group-hover:text-[#D1D1D6]'}`}>
                            {itemInfo ? formatLocalDateTime(itemInfo.modified * 1000, '') : '—'}
                          </span>
                        </span>
                        {active && <span className="shrink-0 text-[12px] text-[#007AFF] dark:text-[#64B5F6]">✓</span>}
                      </button>
                      {canOpenContainingFolder && (
                        <button
                          type="button"
                          title={t.apBtnLocate}
                          onClick={(event) => { event.preventDefault(); event.stopPropagation(); bridge.artifacts.openContainingFolder(a.path); }}
                          className={`mr-1 flex h-7 w-7 shrink-0 items-center justify-center rounded-full opacity-0 transition-opacity group-hover:opacity-100 group-focus-within:opacity-100 hover:bg-white text-[#6E6E73] dark:hover:bg-white/10 dark:text-[#D1D1D6]`}
                        >
                          <FolderOpen size={14} />
                        </button>
                      )}
                    </div>
                  );
                })}
                {info && (
                  <div className={`mt-1 border-t px-3 pt-2 text-[11px] border-black/10 text-[#636366] dark:border-white/10 dark:text-[#A1A1AA]`}>
                    {uiA.currentMtime(formatLocalDateTime(info.modified * 1000, ''))}
                  </div>
                )}
              </div>
            )}
          </div>
        );
      };

      // ── 预览内容区(按 kind / visual.mode 渲染)──
      const renderContent = () => {
        if (pv.loading) return <div className={`text-[13px] ${muted}`}>{t.apConverting}</div>;
        if (pv.missing) return <div className={`text-[13px] ${muted}`}>{t.apMissing}</div>;
        // Web 稳定码命中时用共享 i18n 本地化指引(artifactPreview.*),裸码不再直显;
        // 其它错误维持原有 `读取失败: ${e}` 兜底。
        if (pv.error) return <div className={`text-[13px] text-[#C5221F] dark:text-[#F28B82]`}>{(pv.errorCode && t.artifactPreview?.[pv.errorCode]) || t.apReadFail(pv.error)}</div>;
        if (pv.kind === 'md') {
          // 全屏↔侧栏是 ChatView 的双实例条件渲染,切换即卸载重挂本面板与
          // 编辑器;持续保存失败(如大小拒绝)时卸载兜底保存救不回草稿。
          // 优先采用编辑器登记的未落盘草稿(markdown-draft-cache 模块缓存,
          // 基线与当前磁盘一致才可恢复),没有或已落盘时回落磁盘读取结果。
          // Session scope (PR #940 round-6 review P1): web artifact paths are
          // workspace-relative, so the lookup must be limited to this session,
          // or same-named relative paths would delete/restore drafts across
          // sessions. Desktop paths are globally unique (relative forms
          // included, unified by the tracker's rel→abs rekey contract), so the
          // unscoped key stays consistent across editor/tracker/peek.
          const draftScope = sel && isWeb ? (sel.sessionId || activeSessionId) : undefined;
          // Reconciliation baseline (round-31 review P1): while a confirmed
          // write is still waiting for its save-side metadata, pv.text is the
          // pre-save body and would evict records whose baseline is the
          // just-confirmed content; the mirror carries the confirmed disk
          // truth until a delivery or a fresh load supersedes it.
          const peekBaseline = markdownPeekBaseline(mdConfirmedSave, sel.path, pv.text);
          const unsavedDraft = sel ? peekRestorableMarkdownDraft(sel.path, peekBaseline, draftScope) : undefined;
          // 转换器超时/不可用时上一实例登记的未投影 DOM 状态(与草稿同一基线
          // 对账;普通草稿记录无此半边,返回 undefined)。
          const unsavedDraftHtml = sel ? peekRestorableMarkdownDraftHtml(sel.path, peekBaseline, draftScope) : undefined;
          const mdInitialText = unsavedDraft ?? (pv.text || '');
          // 2026-11-28 评审 P2-①（第四轮）：发起时固定身份。旧写法在回调执
          // 行时才读 mdEditorSessionRef.current——等待元信息期间同路径重开
          // （切换菜单重选当前项）会重挂编辑器并推进会话号，旧编辑器迟到的
          // 保存/重读结果执行时读到的已是新会话号，归属核对自我认证通过，
          // 旧结果仍会覆盖当前预览基线与元信息，并清掉读取失败/重试横幅。
          // 闭包改为携带发起时固定下来的会话号与路径：会话号在编辑器挂载
          // 期间稳定，普通重渲染（不改会话号）的合法结果照常通过。
          const mdEditorPath = sel.path;
          const mdEditorSession = mdEditorSessionRef.current;
          return (
            <div className="flex flex-col gap-2">
              {externalUpdateBlocked && (
                <div className={`rounded-lg px-3 py-2 text-[12px] bg-[#FFF7E0] text-[#8A5A00] dark:bg-[#3A2F16] dark:text-[#FDD663]`}>
                  {externalUpdateBlocked === 'removed'
                    ? t.apMdExternalRemovalBlocked
                    : externalUpdateBlocked === 'read_failed'
                      ? t.apMdExternalReloadFailed
                      : t.apMdExternalUpdateBlocked}
                  {externalUpdateBlocked === 'read_failed' && (
                    <button
                      type="button"
                      className="ml-2 underline hover:opacity-80"
                      onClick={() => {
                        (async () => {
                          if (!mdPreviewRef.current) return;
                          const reloadedPath = sel?.path;
                          const session = mdEditorSessionRef.current;
                          // force：读取失败期间落地的未保存编辑只挡「应用」，
                          // 不该挡「重试读取」——否则重试被入口脏检查拒绝、
                          // 读故障横幅被冲突提示顶掉（2026-11-28 评审 P2-⑤）；
                          // 读成功但草稿已脏时控制器仍以冲突（false）收场。
                          const result = await mdPreviewRef.current.reloadFromDisk({ force: true });
                          // 同 P2-① 第三轮：等待窗口内同文件重开/换文件（新
                          // 会话）或选择已变后，旧结果不投给当前预览。
                          if (mdEditorSessionRef.current !== session) return;
                          if (selRef.current?.path !== reloadedPath) return;
                          applyMarkdownReloadOutcome(result);
                        })();
                      }}
                    >{t.apMdReloadRetry}</button>
                  )}
                </div>
              )}
              <EditableMarkdownPreview
                ref={mdPreviewRef}
                artifact={sel}
                initialText={mdInitialText}
                initialSavedText={pv.text || ''}
                initialPendingHtml={unsavedDraftHtml}
                initialInfo={pv.info}
                notifySeqRef={mdNotifySeqRef}
                t={t}
                onSaved={(text, info) => updateMarkdownPreview(text, info, mdEditorPath, mdEditorSession)}
                onReloaded={(text, info) => updateMarkdownPreview(text, info, mdEditorPath, mdEditorSession)}
                onWriteConfirmed={(text) => confirmMarkdownPreview(text, mdEditorPath, mdEditorSession)}
              />
            </div>
          );
        }
        if (pv.kind === 'html') {
          // 方角 + 不裁剪:WebKitGTK 对「会内部滚动的 iframe」做任何 border-radius 裁剪
          // (含外层 overflow-hidden)都会在边缘留黑色梳齿残影。去掉圆角是唯一彻底解。
          return (
            <ScaledHtmlPreview
              html={pv.text || ''}
              title={(sel && sel.path) || t.apTabPreview}
              onFrameLoad={handlePreviewFrameLoad}
              onOpenExternal={(url) => bridge.artifacts.openUserExternalUrl(url)}
              zoomMode={showDesignWorkbench ? htmlZoomMode : 'auto-width'}
              customScale={htmlCustomScale}
              onScaleChange={setHtmlScale}
              onCustomScaleChange={handleHtmlCustomScaleChange}
            />
          );
        }
        // includeJson re-kinds a parseable .json result from 'text' to 'json' (see
        // artifact-preview.js), so both must land here — same as FilePreviewModal.
        if (pv.kind === 'text' || pv.kind === 'json') {
          return <pre className={`text-[12px] whitespace-pre-wrap break-words font-mono text-[#444746] dark:text-[#C4C7C5]`}>{pv.text}</pre>;
        }
        // 可视化结果
        const vis = pv.visual;
        if (vis && vis.mode === 'html') {
          return (
            <div className="flex flex-col gap-2 h-full">
              {visualWarningLabel(vis) && <div className={`flex items-center gap-2 text-[12px] text-[#E37400] dark:text-[#FDD663]`}><span>⚠️ {visualWarningLabel(vis)}</span>{dependencyCheckButton(vis)}</div>}
              <iframe sandbox="allow-same-origin" className="w-full flex-1 min-h-[480px] border-0 block bg-white"
                title={(sel && sel.path) || t.apTabPreview}
                data-testid="artifact-html-preview-frame"
                srcDoc={(vis.html || '') + OFFICE_HTML_STYLE} />
            </div>
          );
        }
        if (vis && vis.mode === 'images') {
          return (
            <div className="flex flex-col items-center gap-3">
              {visualWarningLabel(vis) && <div className={`self-start flex items-center gap-2 text-[12px] text-[#E37400] dark:text-[#FDD663]`}><span>⚠️ {visualWarningLabel(vis)}</span>{dependencyCheckButton(vis)}</div>}
              {(vis.images || []).map((src, i) => (
                <img key={i} src={src} className="max-w-full h-auto rounded-lg shadow-sm" alt={`page-${i + 1}`} />
              ))}
            </div>
          );
        }
        // 统一兜底卡(unsupported / 转换失败 / binary)
        return (
          <div className={`flex flex-col items-center justify-center text-center gap-3 py-10 ${muted}`}>
            {sel
              ? <ArtifactTileIcon name={sel.basename} tileCls="w-14 h-14 rounded-[16px]" glyphCls="w-7 h-7" />
              : <FileTypeIcon kind="other" className="h-11 w-11" />}
            <span className={`text-[14px] font-medium text-[#1F1F1F] dark:text-[#E3E3E3]`}>{sel && sel.basename}</span>
            <p className="text-[13px] max-w-[360px]">{(vis && visualWarningLabel(vis)) || t.apUnsupported}</p>
            {vis && dependencyCheckButton(vis)}
            {(!isWeb || canDownloadArtifacts) && (
              <button type="button" onClick={() => sel && bridge.artifacts.openArtifactExternal(sel.path, sel.sessionId)} className={cardBtnCls('primary')}>
                {t.apBtnOpen}
              </button>
            )}
          </div>
        );
      };

      return (
        <div className="relative w-full h-full">
          <div className="relative h-full flex flex-col bg-white dark:bg-[#1E1F20] w-full border-l border-black/10 dark:border-white/10">
            {/* header + tabs */}
            <div className={`flex items-center justify-between px-3 py-2.5 border-b border-black/10 dark:border-white/10`}>
              {renderArtifactSwitcher()}
              <div className="flex items-center gap-1.5">
                {isFullscreen && tab === 'preview' && pv.kind === 'html' && (
                  <button type="button"
                    onClick={() => {
                      if (designEditMode) {
                        exitDesignEditMode();
                      } else {
                        designEditEnteredScopeRef.current = designEditScopeKey;
                        setDesignEditMode(true);
                      }
                    }}
                    data-testid="artifact-edit-mode-toggle"
                    aria-pressed={designEditMode}
                    aria-label={designEditMode ? uiA.fsExitEdit : uiA.fsEnterEdit}
                    title={designEditMode ? uiA.fsExitEdit : uiA.fsEnterEdit}
                    className={`h-8 rounded-full inline-flex items-center gap-1.5 px-3 text-[13px] font-semibold transition-colors shadow-sm ${
                      designEditMode
                        ? 'bg-[#007AFF] text-white hover:bg-[#0066D6]'
                        : 'bg-[#F2F2F7] text-[#1D1D1F] hover:bg-[#E5E5EA] ring-1 ring-black/[0.04] dark:bg-white/10 dark:text-[#F5F5F7] dark:hover:bg-white/15 dark:ring-white/10'
                    }`}>
                    <Edit2 size={15} />
                    <span>{designEditMode ? uiA.fsExitEditShort : uiA.fsEditMode}</span>
                  </button>
                )}
                {/* 全屏视图此前没有就地打开/下载入口(侧栏 meta footer 仅
                    !isFullscreen 渲染):持续保存失败(如大小拒绝)时,用户在
                    全屏里也应能就地取用磁盘上已保存的版本(2026-11-27 评审)。 */}
                {fullscreenDownloadReady && (
                  <button type="button"
                    onClick={() => bridge.artifacts.openArtifactExternal(sel.path, sel.sessionId)}
                    data-testid="artifact-fullscreen-download"
                    aria-label={t.apBtnOpen}
                    title={t.apBtnOpen}
                    className={`w-8 h-8 rounded-full flex items-center justify-center hover:bg-[#F0F4F9] text-[#444746] dark:hover:bg-[#333537] dark:text-[#C4C7C5]`}>
                    <ExternalLink size={17} />
                  </button>
                )}
                {onToggleFullscreen && (
                  <button type="button"
                    onClick={handleToggleFullscreen}
                    data-testid="artifact-fullscreen-toggle"
                    aria-label={isFullscreen ? uiA.fsExitFullBack : uiA.fsEnterPreview}
                    title={isFullscreen ? uiA.fsExit : uiA.fsEnter}
                    className={`w-8 h-8 rounded-full flex items-center justify-center hover:bg-[#F0F4F9] text-[#444746] dark:hover:bg-[#333537] dark:text-[#C4C7C5]`}>
                    {isFullscreen ? <Minimize2 size={17} /> : <Maximize2 size={17} />}
                  </button>
                )}
                <button type="button"
                  onClick={handleClose}
                  data-testid="artifact-close"
                  aria-label={uiA.closePreviewAria}
                  title={uiA.closePreviewTitle}
                  className={`w-8 h-8 rounded-full flex items-center justify-center hover:bg-[#F0F4F9] text-[#444746] dark:hover:bg-[#333537] dark:text-[#C4C7C5]`}>
                  <XCircle size={18} />
                </button>
              </div>
            </div>

            {/* body */}
            <div className="flex-1 min-h-0 flex flex-col">
              {tab === 'list' ? (
                <div className="flex-1 overflow-y-auto custom-scrollbar p-2">
                  {artifacts.length === 0 ? (
                    <div className={`p-4 text-[13px] ${muted}`}>{t.apEmpty}</div>
                  ) : artifacts.map((a) => {
                    const info = infos[a.path];
                    return (
                      // The list row has multiple nested layouts and inline buttons; a
                      // <button type="button"> would break existing styles, so keep the div keyboard-usable.
                      // biome-ignore lint/a11y/useSemanticElements: the list row has multiple nested layouts and inline buttons; a button would break existing styles
                      <div key={a.path} role="button" tabIndex={0} onClick={() => preview(a)}
                        onKeyDown={(e) => {
                          // The row hosts a real <button> (locate folder): ignore
                          // keys bubbled from it, or preventDefault here would
                          // swallow its native Enter/Space activation and
                          // preview the artifact instead.
                          if (e.target !== e.currentTarget) return;
                          if (e.key === 'Enter' || e.key === ' ') {
                            e.preventDefault();
                            preview(a);
                          }
                        }}
                        className={`group flex items-center gap-3 px-3 py-2.5 rounded-xl cursor-pointer
                          ${sel && sel.path === a.path ? 'bg-[#E8EDF2] dark:bg-[#333537]' : 'hover:bg-[#F0F4F9] dark:hover:bg-[#282A2C]'}`}>
                        <ArtifactTileIcon name={a.basename} />
                        <div className="flex-1 min-w-0">
                          <div className={`text-[14px] truncate text-[#1F1F1F] dark:text-[#E3E3E3]`} title={a.path}>{a.basename}</div>
                          <div className={`text-[12px] truncate ${muted}`}>
                            {t.apLastMod} {info ? formatLocalDateTime(info.modified * 1000, '') : '—'}
                          </div>
                        </div>
                        {canOpenContainingFolder && <button type="button" title={t.apBtnLocate} onClick={(e) => { e.stopPropagation(); bridge.artifacts.openContainingFolder(a.path); }}
                          className={`opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 w-8 h-8 rounded-full flex items-center justify-center hover:bg-white text-[#444746] dark:hover:bg-[#1E1F20] dark:text-[#C4C7C5]`}><FolderOpen size={16} /></button>
                        }
                      </div>
                    );
                  })}
                </div>
              ) : sel ? (
                <>
                  {/* preview content */}
                  <div className={`flex-1 min-h-0 flex min-w-0 ${showDesignWorkbench ? 'flex-row' : 'flex-col xl:flex-row'}`}>
                    <div className="relative flex-1 overflow-y-auto custom-scrollbar p-4 min-w-0" data-testid="artifact-preview-content">
                      {renderContent()}
                      {showDesignWorkbench && pv.kind === 'html' && (
                        <div data-testid="artifact-html-zoom-controls" className={`absolute bottom-4 right-4 z-20 flex items-center gap-1 rounded-full border p-1 text-[12px] shadow-lg backdrop-blur-2xl border-black/10 bg-white/95 text-[#1F1F1F] dark:border-white/10 dark:bg-[#1E1F20]/95 dark:text-[#E3E3E3]`}>
                          <div className="relative">
                            <button
                              type="button"
                              data-testid="artifact-html-zoom-mode"
                              onClick={() => setHtmlZoomMenuOpen((open) => !open)}
                              className={`h-8 rounded-full px-3 font-semibold transition-colors bg-[#007AFF] text-white hover:bg-[#006EE6] dark:bg-[#0A84FF] dark:hover:bg-[#409CFF]`}
                              aria-haspopup="menu"
                              aria-expanded={htmlZoomMenuOpen ? 'true' : 'false'}
                            >
                              {htmlZoomMode === 'custom' ? uiA.zoomCustom : uiA[currentZoomOption.labelKey]}
                              <span className="ml-1 text-[10px] opacity-80">▼</span>
                            </button>
                            {htmlZoomMenuOpen && (
                              <div
                                data-testid="artifact-html-zoom-menu"
                                className={`absolute bottom-10 left-0 min-w-[128px] rounded-[14px] border p-1.5 text-[13px] shadow-xl border-black/10 bg-white text-[#1D1D1F] dark:border-white/10 dark:bg-[#2C2C2E] dark:text-[#F5F5F7]`}
                              >
                                {HTML_ZOOM_OPTIONS.map((option) => (
                                  <button
                                    key={option.key}
                                    type="button"
                                    data-testid={`artifact-html-zoom-${option.key}`}
                                    onClick={() => setPresetZoomMode(option.key)}
                                    className={`flex h-9 w-full items-center justify-between rounded-[10px] px-3 text-left font-medium transition-colors ${
                                      htmlZoomMode === option.key
                                        ? 'bg-[#E5F0FF] text-[#0057D9] dark:bg-[#0A84FF]/25 dark:text-[#F5F5F7]'
                                        : 'hover:bg-black/[0.05] dark:hover:bg-white/10'
                                    }`}
                                  >
                                    <span>{uiA[option.labelKey]}</span>
                                    {htmlZoomMode === option.key && <span className="text-[12px]">✓</span>}
                                  </button>
                                ))}
                              </div>
                            )}
                          </div>
                          <span data-testid="artifact-html-zoom-scale" className={`min-w-[42px] px-2 text-center font-medium text-[#1D1D1F] dark:text-[#F5F5F7]`}>{Math.round(htmlScale * 100)}%</span>
                          <button
                            type="button"
                            data-testid="artifact-html-zoom-out"
                            onClick={() => adjustHtmlCustomScale(-0.1)}
                            className={`h-8 w-8 rounded-full text-[17px] font-semibold transition-colors hover:bg-black/5 dark:hover:bg-white/10`}
                            aria-label={uiA.zoomOut}
                            title={uiA.zoomOut}
                          >
                            -
                          </button>
                          <button
                            type="button"
                            data-testid="artifact-html-zoom-in"
                            onClick={() => adjustHtmlCustomScale(0.1)}
                            className={`h-8 w-8 rounded-full text-[17px] font-semibold transition-colors hover:bg-black/5 dark:hover:bg-white/10`}
                            aria-label={uiA.zoomIn}
                            title={uiA.zoomIn}
                          >
                            +
                          </button>
                        </div>
                      )}
                      {showDesignWorkbench && (
                        <div
                          aria-hidden="true"
                          className="pointer-events-none absolute inset-x-0 bottom-0 z-20 h-32 bg-gradient-to-t from-black/45 via-black/[0.16] to-transparent"
                        />
                      )}
                      {showDesignWorkbench && (
                        <form
                          data-testid="artifact-design-ai-composer"
                          onSubmit={submitDesignAiText}
                          className={`absolute bottom-16 left-1/2 z-30 flex min-h-11 -translate-x-1/2 items-center gap-2 rounded-[22px] border px-2.5 py-1.5 shadow-[0_14px_38px_rgba(0,0,0,.24)] backdrop-blur-2xl border-white/80 bg-white/[0.96] text-[#1D1D1F] dark:border-white/15 dark:bg-[#1C1C1E]/95 dark:text-[#F5F5F7]`}
                          style={{ width: 'min(520px, calc(100% - 260px))' }}
                        >
                          {designAiStatus === 'idle' ? (
                            <>
                              <input
                                value={designAiText}
                                onChange={(event) => setDesignAiStatePatch({ text: event.target.value })}
                                data-testid="artifact-design-ai-input"
                                placeholder={selectedDesignElement ? uiA.aiPhElement : uiA.aiPhDesign}
                                className={`min-w-0 flex-1 bg-transparent text-[13px] outline-none placeholder:text-[#6E6E73] dark:placeholder:text-[#C7C7CC]`}
                              />
                              <button
                                type="submit"
                                data-testid="artifact-design-ai-send"
                                disabled={!designAiText.trim()}
                                className={`h-8 rounded-full px-3 text-[12px] font-semibold transition-colors ${
                                  designAiText.trim()
                                    ? 'bg-[#007AFF] text-white shadow-sm hover:bg-[#006EE6]'
                                    : 'bg-[#E5E5EA] text-[#8E8E93] dark:bg-white/[0.14] dark:text-[#C7C7CC]'
                                }`}
                              >
                                {uiA.send}
                              </button>
                            </>
                          ) : (
                            <>
                              <div className="flex min-w-0 flex-1 items-center gap-2" data-testid="artifact-design-ai-status">
                                <div className="flex min-w-0 flex-1 flex-col justify-center">
                                  <div className="flex items-center gap-2 text-[13px] font-semibold leading-5">
                                  {(designAiStatus === 'sending' || designAiStatus === 'running') && <span className="h-2 w-2 animate-pulse rounded-full bg-[#007AFF]" />}
                                  <span>{designAiStatusTitle}</span>
                                  </div>
                                  {designAiStatusDetail && (
                                    <div className={`truncate text-[11px] leading-4 text-[#6E6E73] dark:text-[#C7C7CC]`}>
                                      {designAiStatusDetail}
                                    </div>
                                  )}
                                </div>
                                {(designAiStatus === 'updated' || designAiStatus === 'no-update') && (
                                  <div className={`shrink-0 rounded-full px-2 py-1 text-[11px] font-medium bg-[#F2F2F7] text-[#6E6E73] dark:bg-white/10 dark:text-[#D1D1D6]`}>
                                    {designAiStatus === 'updated' ? uiA.previewRefreshed : uiA.canContinue}
                                  </div>
                                )}
                              </div>
                              {(designAiStatus === 'sending' || designAiStatus === 'running') && (
                                <button
                                  type="button"
                                  data-testid="artifact-design-ai-stop"
                                  onClick={cancelDesignAi}
                                  className={`h-7 shrink-0 rounded-full px-2.5 text-[12px] font-semibold transition-colors bg-[#F2F2F7] text-[#1D1D1F] hover:bg-[#E5E5EA] dark:bg-white dark:text-[#1D1D1F] dark:hover:bg-[#F2F2F7]`}
                                >
                                  {uiA.stop}
                                </button>
                              )}
                            </>
                          )}
                        </form>
                      )}
                    </div>
                    {showDesignWorkbench && (
                      <div
                        className={`w-[300px] shrink-0 overflow-hidden border-l border-black/10 bg-white dark:border-white/10 dark:bg-[#1E1F20]`}
                        data-testid="artifact-design-inspector-host">
                        <DesignInspectorPanel
                          t={t}
                          selectedElement={selectedDesignElement}
                          changes={designChanges}
                          onApplyChange={onDesignApplyChange}
                          onClearChanges={onDesignClearChanges}
                        />
                      </div>
                    )}
                  </div>
                  {/* meta footer */}
                  {!isFullscreen && <div className={`shrink-0 border-t px-4 py-3 border-black/10 bg-[#F8FAFD] dark:border-white/10 dark:bg-[#1A1B1D]`} data-testid="artifact-meta-footer">
                    <div className={`text-[14px] font-medium truncate text-[#1F1F1F] dark:text-[#E3E3E3]`}>{sel.basename}</div>
                    <div className={`mt-0.5 text-[12px] ${muted}`}>
                      {apKindLabel(t, pv.info && pv.info.kind, sel.basename)}
                      {pv.info && pv.info.size ? ' · ' + formatBytes(pv.info.size, { missing: '' }) : ''}
                    </div>
                    <div className={`mt-1.5 text-[12px] flex gap-2 ${muted}`}>
                      <span className="shrink-0">{t.apLocLabel}</span>
                      <span className="break-all">{sel.path}</span>
                    </div>
                    {pv.info && pv.info.modified ? (
                      <div className={`mt-0.5 text-[12px] flex gap-2 ${muted}`}>
                        <span className="shrink-0">{t.apMtimeLabel}</span>
                        <span>{formatLocalDateTime(pv.info.modified * 1000, '')}</span>
                      </div>
                    ) : null}
                    <div className="mt-3 flex items-center gap-2">
                      {(!isWeb || canDownloadArtifacts) && (
                        <button type="button" onClick={() => bridge.artifacts.openArtifactExternal(sel.path, sel.sessionId)}
                          className={`flex-1 flex items-center justify-center gap-1.5 ${cardBtnCls('primary')}`}>
                          <ExternalLink size={15} /> {t.apBtnOpen}
                        </button>
                      )}
                      {canOpenContainingFolder && (
                        <button type="button" onClick={() => bridge.artifacts.openContainingFolder(sel.path)}
                          className={`flex-1 flex items-center justify-center gap-1.5 ${cardBtnCls()}`}>
                          <FolderOpen size={15} /> {t.apBtnLocate}
                        </button>
                      )}
                    </div>
                  </div>}
                </>
              ) : (
                <div className={`flex-1 flex items-center justify-center text-[13px] ${muted}`}>{t.apPreviewHint}</div>
              )}
            </div>
          </div>
        </div>
      );
    };

export { ArtifactsPanel };

