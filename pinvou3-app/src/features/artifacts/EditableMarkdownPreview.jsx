import { forwardRef, useCallback, useEffect, useImperativeHandle, useRef, useState, useSyncExternalStore } from 'react';
import { Check, Sparkles, X } from '../../components/icons.jsx';
import { bridge } from '../../hooks/useBridge.js';
import { isImeComposing } from '../../shared/ime-guard.mjs';
import { createTurndownService } from '../../shared/turndown-factory.js';
import { getSyntaxHighlightVersion, subscribeSyntaxHighlight } from '../../shared/syntax-highlighter.js';
import { artifactErrorCode, artifactErrorText } from '../../shared/artifact-utils.js';
import { discardMarkdownDraft, rebaseMarkdownDraftBaseline, rememberMarkdownDraft, rememberPendingHtmlDraft } from './markdown-draft-cache.mjs';
import { waitTurndownReady } from './markdown-turndown-wait.mjs';
import { createMarkdownReload } from './markdown-reload-controller.mjs';
import { isMarkdownFlushSettled, mayDiscardMarkdownDraft, settleMarkdownSaveOutcome } from './markdown-save-confirmation.mjs';

const markdownFenceFor = (text) => {
  const runs = String(text || '').match(/`{3,}/g) || [];
  const max = runs.reduce((n, run) => Math.max(n, run.length), 2);
  return '`'.repeat(max + 1);
};

const buildAiPrompt = ({ t, artifact, selectedText, instruction }) => {
  const fence = markdownFenceFor(selectedText);
  return t.apMdAiPrompt({
    path: artifact.path,
    selectedText,
    instruction,
    fence,
  });
};

const statusText = (t, state) => {
  if (state === 'dirty') return t.apMdDirty || '';
  if (state === 'saving') return t.apMdSaving || '';
  if (state === 'error') return t.apMdSaveFailed || '';
  return '';
};

const EditableMarkdownPreview = forwardRef(function EditableMarkdownPreview({
  artifact,
  initialText,
  // 面板刚从磁盘读出的基线文本:保存基线必须来自磁盘,而不是草稿——恢复的
  // 未保存草稿要保持「脏」,关闭/切换时的 flush 才会真正落盘(2026-11-27
  // 评审 P2-3)。未提供时回落 initialText(与旧挂载语义一致)。
  initialSavedText,
  // 上一实例卸载前登记的未投影 contenteditable 状态(审阅 P2 跟进:懒转换
  // 器超时/不可用时 saveNow 只能登记原始 DOM——重挂时按原样放回并置未投
  // 影标记,转换器就绪后由既有投影回调补投影)。与 initialText 一样只在换
  // 文件边缘消费。
  initialPendingHtml,
  initialInfo,
  // 命中当前文件的最新磁盘更新通知序号槽(面板的 useRef,2026-11-28 评审
  // P2):重读控制器在提交点核对等待窗口内有无更新的文件通知——含因脏稿
  // 未能发起新一轮读取的通知。未提供时控制器跳过该核对。
  notifySeqRef,
  t,
  onSaved,
  onReloaded,
}, ref) {
  const rootRef = useRef(null);
  const editableRef = useRef(null);
  const overlayRef = useRef(null);
  const latestDraftRef = useRef(initialText || '');
  const lastSavedRef = useRef(initialText || '');
  // 当前挂载的 artifact 路径:重读控制器的「当前文件」核对用它,避免
  // 异步等待窗口内切换文件后旧内容仍被应用(2026-11-27 评审 P2-4)。
  const artifactPathRef = useRef(artifact?.path || null);
  // 重读代际槽 + 保存版本号(2026-11-28 评审 P2-①② 第二轮):两者都随编辑
  // 器实例存续——面板每次渲染都会创建新的重读回调,编辑器随之重建控制器,
  // 槽放在 ref 里,跨重渲的所有控制器共享同一代际,先开始的旧读取无法顶掉
  // 已采用的新结果;保存基线每次推进(保存提交、换文件重挂)时推进版本号,
  // 供控制器在应用前核对两个等待窗口内是否发生过保存(防止迟到的重读把
  // 刚保存的内容从界面上撤回)。
  const reloadGenerationRef = useRef(0);
  const savedVersionRef = useRef(0);
  // 本实例是否仍是挂载中的活动编辑器（2026-11-28 评审 P2-② 第三轮）：卸载
  // 兜底保存与在途保存的结算都可能拖到组件卸载之后，此刻按路径清缓存会
  // 清掉新编辑器续写的新稿；保存结算的缓存清退以它为前提之一。
  const editorMountedRef = useRef(true);
  const savingPromiseRef = useRef(null);
  // 写入在飞标记（CR 6102416659 P2）：保存写入已发出、尚未确认（成败未知）
  // 的窗口。这个窗口里磁盘内容可能已是本次写入落盘的结果而编辑器尚不知情
  // （保存版本要在确认时才推进），撤回编辑又能让草稿回到基线、脏检查通过
  // ——重读（含读故障横幅 force 发起的重试）此时提交会把写入内容盖回编辑
  // 区，随后的写入确认结算再按「草稿已落定」清掉草稿缓存，撤回内容从编辑
  // 状态与缓存中双双被替换。确认（含失败）即解除；确认之后的重读由保存版
  // 本核对接管，写入确认与保存收尾之间的重读采用语义仍由保存收尾交付核对
  // 定义，不纳入本标记。
  const writeInFlightRef = useRef(false);
  /** @type {import('react').MutableRefObject<(() => Promise<boolean>) | null>} */
  const saveNowRef = useRef(null);
  const pendingSaveRef = useRef(false);
  const applyingHtmlRef = useRef(false);
  // turndown 就绪前用户敲进 contentEditable 的编辑只存在于 DOM,尚未投影进
  // latestDraftRef(见 handleInput 早退分支)。此标志让懒语言重放 effect 跳过
  // (refs 相等不代表 DOM 无编辑,重放会抹掉这段输入),并让 dirty 状态/保存
  // 调度不至于把窗口内的编辑误判为「干净」。
  const pendingDomEditRef = useRef(false);
  const turndownRef = useRef(null);
  const turndownReadyRef = useRef(null);
  // applyMarkdownToDom 定义在下方;懒语言重放 effect 声明在其前,经 ref 取用。
  /** @type {import('react').MutableRefObject<((markdown: string) => void) | null>} */
  const applyMarkdownToDomRef = useRef(null);

  const [draft, setDraft] = useState(initialText || '');
  const [saveState, setSaveState] = useState('idle');
  const [errorText, setErrorText] = useState('');
  const [selectionUi, setSelectionUi] = useState(null);
  const [aiInputOpen, setAiInputOpen] = useState(false);
  const [aiInstruction, setAiInstruction] = useState('');
  // 懒语言注册完成后 bump 版本号:仅在没有未保存编辑时把当前草稿重新渲染进
  // DOM 恢复高亮;有编辑时不重放,避免覆盖 DOM 里尚未投影的修改。除 refs 相等
  // 外还须查 pendingDomEditRef:投影未就绪窗口内 refs 恒相等,但 DOM 里可能
  // 已有未投影的用户输入,此刻重放会把它抹掉。
  const syntaxVersion = useSyncExternalStore(subscribeSyntaxHighlight, getSyntaxHighlightVersion);
  useEffect(() => {
    if (!pendingDomEditRef.current && latestDraftRef.current === lastSavedRef.current) {
      applyMarkdownToDomRef.current?.(latestDraftRef.current);
    }
  }, [syntaxVersion]);

  // 未投影 DOM → markdown 的补投影,就绪回调与还原完成重试共用(审阅 P2
  // 跟进 @3d092e9f4)。挂载重置/还原的 applying 窗口内调用会跳过投影并返回
  // false——调用方此时必须保留 pendingDomEditRef(投影没有发生,清掉它会让
  // saveNow 走「干净」分支误报已保存、hasDirty 报干净,还原的 DOM 编辑随后
  // 被磁盘刷新盖掉且缓存作废)。返回 true = 投影已发生,标记已清。
  const projectPendingDomEdit = useCallback((instance) => {
    const el = editableRef.current;
    if (!el || applyingHtmlRef.current || !instance) return false;
    let projected;
    try {
      projected = instance.turndown(el.innerHTML).trim();
    } catch {
      return false;
    }
    pendingDomEditRef.current = false;
    latestDraftRef.current = projected;
    // Unconditionally sync the React draft: within the cold window the draft
    // state may carry the \u200B dirty marker dialed in by handleInput while
    // latestDraftRef is unchanged, so even a net-zero projection must put the
    // real projected value back.
    setDraft(projected);
    // Net-zero cleanup when the projection result equals the on-disk baseline
    // (a restored draft was edited back to saved content) (review P2 follow-up
    // @754e5c983): same net-zero invariant as regular input — stale
    // pendingHtml/draft records left in the cache must be invalidated with it,
    // otherwise reopening the panel would restore edits that were already
    // abandoned. When the post-projection edit is still unsaved, register it
    // in the draft cache (with the disk baseline): if the panel then unmounts
    // and the fallback save fails, a remounted panel can still recover this
    // input that exists only in the DOM.
    if (projected === lastSavedRef.current) {
      discardMarkdownDraft(artifactPathRef.current);
      setSaveState('idle');
    } else {
      rememberMarkdownDraft(artifactPathRef.current, projected, lastSavedRef.current);
    }
    return true;
  }, []);

  // turndown 就绪前 handleInput 不做 DOM→Markdown 投影,这段编辑只留在 DOM 里;
  // 就绪回调补一次投影,避免 blur/unmount 保存时丢失。加载失败(如动态 import
  // 异常)清掉状态并吞掉错误,由下次输入触发重试,不产生 unhandled rejection。
  const loadTurndown = useCallback(() => {
    if (turndownRef.current || turndownReadyRef.current) return;
    let readyInstance = null;
    turndownReadyRef.current = Promise.resolve().then(() => createTurndownService()).then((instance) => {
      // 投影被跳过(挂载重置/还原的 applying 窗口)时保留未投影标记——由
      // 还原完成的 rAF 重试或下一次 saveNow 接管(审阅 P2:无条件清标记会
      // 让还原的 DOM 编辑在 refs 相等分支被误报已保存)。先补投影再发布
      // turndownRef,投影阶段抛错由 catch 复位,不留半初始化状态。
      projectPendingDomEdit(instance);
      readyInstance = instance;
      turndownRef.current = instance;
      return instance;
    }).catch(() => {
      if (readyInstance && turndownRef.current === readyInstance) turndownRef.current = null;
      turndownReadyRef.current = null;
      return null;
    });
  }, [projectPendingDomEdit]);

  // 挂载即后台预热,编辑开始时通常已就绪;失败时由 handleInput 重试。
  useEffect(() => {
    loadTurndown();
    return () => { turndownReadyRef.current = null; };
  }, [loadTurndown]);

  const applyMarkdownToDom = useCallback((markdown) => {
    const el = editableRef.current;
    if (!el) return;
    applyingHtmlRef.current = true;
    el.innerHTML = bridge.rendering.renderMarkdown(markdown || '');
    requestAnimationFrame(() => {
      applyingHtmlRef.current = false;
    });
  }, []);
  applyMarkdownToDomRef.current = applyMarkdownToDom;

  useEffect(() => {
    const text = initialText || '';
    // 保存基线取面板刚读出的磁盘内容(initialSavedText),而不是草稿:
    // initialText 可能携带上次未落盘的草稿(peekRestorableMarkdownDraft
    // 恢复),把它同时写进「上次保存值」会让关闭检查误报已保存(2026-11-27
    // 评审 P2-3)。恢复的草稿与磁盘基线不等 → 直接呈现未保存态。
    const saved = typeof initialSavedText === 'string' ? initialSavedText : text;
    latestDraftRef.current = text;
    lastSavedRef.current = saved;
    artifactPathRef.current = artifact?.path || null;
    // 换文件即换「当前选择」(P2-① 第二轮):推进代际作废旧选择名下的在途
    // 读取;保存基线重建同时推进保存版本(P2-② 第二轮),早于重挂启动的重读
    // 即使路径核对侥幸通过,也会在提交点按过期作废。
    reloadGenerationRef.current += 1;
    savedVersionRef.current += 1;
    pendingDomEditRef.current = false;
    setDraft(text);
    // 只登记未保存内容:纯磁盘文本(initialText===saved)不进缓存,面板
    // 关闭期间的外部更新才不会被旧记录盖掉。还原 pendingHtml 时不登记普通
    // 草稿,避免覆盖已有 pendingHtml 半边、把未投影 DOM 变成 stale text。
    if (text !== saved && typeof initialPendingHtml !== 'string') {
      rememberMarkdownDraft(artifact?.path, text, saved);
    }
    setSaveState(text === saved ? 'idle' : 'dirty');
    setErrorText('');
    setSelectionUi(null);
    setAiInputOpen(false);
    setAiInstruction('');
    applyMarkdownToDom(text);
    // 上一实例登记的未投影 DOM 状态原样放回(审阅 P2 跟进):转换器超时/
    // 失败时 saveNow 只能登记原始 HTML——此刻 DOM 已含未投影编辑,置标记
    // 让 hasDirty/saveNow/投影回调保持诚实;draft 状态仍是磁盘基线,显式
    // 呈现脏态。转换器就绪后由既有投影回调把 DOM 投影成 draft 并升级缓存
    // 记录为普通草稿。
    if (typeof initialPendingHtml === 'string' && editableRef.current) {
      applyingHtmlRef.current = true;
      editableRef.current.innerHTML = initialPendingHtml;
      requestAnimationFrame(() => {
        applyingHtmlRef.current = false;
        // 还原完成即补投影(审阅 P2 跟进):就绪回调若在 applying 窗口内
        // 跳过投影(标记被保留),此刻转换器已就绪的话由这里以同一语义补
        // 一次;仍未就绪则留给就绪回调/saveNow。
        if (turndownRef.current) projectPendingDomEdit(turndownRef.current);
      });
      pendingDomEditRef.current = true;
      setSaveState('dirty');
    }
    // initialSavedText 与 initialInfo 一样随预览刷新;只在换文件时重挂。
    // eslint-disable-next-line react-hooks/exhaustive-deps -- reset wholesale only on artifact path edges; initialText changes under the same path must not wipe user edits
  }, [artifact?.path, applyMarkdownToDom]);

  // 输入是高频事件,turndown 未就绪时不做 DOM→Markdown 投影(编辑暂存于 DOM,
  // 由 loadTurndown 的就绪回调补投影),就绪后恢复逐键同步。声明在 saveNow 之前
  // (saveNow 的未投影编辑兜底也用它)。
  const markdownFromDom = useCallback(() => {
    const el = editableRef.current;
    const instance = turndownRef.current;
    if (!el || !instance) return null;
    return instance.turndown(el.innerHTML).trim();
  }, []);

  // saveNow 的未投影编辑兜底:能投影则返回投影后的 markdown(空串 '' 是合法
  // 的空文档投影);无法投影/投影抛错时把原始 DOM HTML 登记进恢复缓存并返回
  // null,调用方据此返回 false 且绝不写盘。
  const projectPendingDomForSave = useCallback(() => {
    const el = editableRef.current;
    if (!el) return null;
    let projected = null;
    if (turndownRef.current) {
      try {
        projected = markdownFromDom();
      } catch {
        projected = null;
      }
    }
    if (projected == null) {
      rememberPendingHtmlDraft(artifactPathRef.current, el.innerHTML, lastSavedRef.current);
      return null;
    }
    return projected;
  }, [markdownFromDom]);

  const saveNow = useCallback(async () => {
    try {
      if (!artifact?.path) return true;
      if (!bridge.artifacts.writeArtifactText) return false;
      // 卸载后的兜底/递归重试不再写盘或改共享缓存:同路径可能已由新编辑器接管。
      if (!editorMountedRef.current) return false;

      if (savingPromiseRef.current) {
        pendingSaveRef.current = true;
        await savingPromiseRef.current;
        if (!editorMountedRef.current) return false;
        if (pendingSaveRef.current) {
          pendingSaveRef.current = false;
          return saveNow();
        }
        return latestDraftRef.current === lastSavedRef.current && !pendingDomEditRef.current;
      }

      // 冷加载窗口(审阅 P2):输入已发生而懒转换器仍在加载时,编辑只存在于
      // DOM,投影与草稿缓存都未发生;此刻直接返回 false 会让 Close/全屏的尽力
      // flush 落空并卸载编辑器,只存在于旧实例的输入丢失。界限等待一次转换器
      // 就绪:就绪回调会补投影并按磁盘基线登记草稿缓存,随后走常规保存路径
      // (即使写入仍失败,缓存已可恢复);超时则继续走下方如实报告 false 的分
      // 支,不把用户困在等待里(与全屏退出不困守闸门同一口径)。
      if (pendingDomEditRef.current && !turndownRef.current && turndownReadyRef.current) {
        await waitTurndownReady(turndownReadyRef.current);
      }
      if (!editorMountedRef.current) return false;

      let content = latestDraftRef.current;
      if (pendingDomEditRef.current) {
        // 未投影 DOM 编辑独立于 refs 是否已脏处理:已脏草稿上继续输入时
        // latestDraftRef 仍是旧快照,直接落盘会把旧稿写回磁盘并毁掉 pendingHtml。
        content = projectPendingDomForSave();
        if (content == null) return false;
        pendingDomEditRef.current = false;
        latestDraftRef.current = content;
        setDraft(content);
        if (content === lastSavedRef.current) {
          discardMarkdownDraft(artifact.path);
          setSaveState('idle');
          return true;
        }
      } else if (content === lastSavedRef.current) {
        return true;
      } else if (!editableRef.current) {
        return false;
      }
      // 写入前登记本次提交内容与磁盘基线:写入失败(如大小拒绝)时,重挂面板
      // 仍能恢复真实草稿;成功路径随后按「确已保存当前草稿」口径清缓存。
      rememberMarkdownDraft(artifact?.path, content, lastSavedRef.current);

      setSaveState('saving');
      setErrorText('');
      // 写入发出即开启在飞窗口（与下方 IIFE 的写入调用同一同步段,提交点不会
      // 看到「写入已发出、标记未置位」的中间态）。
      writeInFlightRef.current = true;
      const promise = (async () => {
        await bridge.artifacts.writeArtifactText(artifact.path, content);
        // 写入确认：在飞窗口闭合。与紧随的基线/版本推进在同一同步段——重读
        // 提交点要么看到「在飞 + 旧版本」,要么看到「已结算 + 新版本」,不会
        // 看到确认后未推进的中间态。
        writeInFlightRef.current = false;
        // 写入确认即推进保存基线与版本,不等保存侧元信息(2026-11-28 评审
        // P2-② 第四轮):磁盘内容此刻已经落定,元信息只影响展示(mtime/size),
        // 不参与保存语义。旧口径把推进放在 artifactInfo 之后——两侧元信息
        // 倒序返回(重读侧先返回)时,重读的提交核对看到的仍是旧版本号;用户
        // 此时已把草稿编辑回旧基线的话,脏检查同样通过,旧正文被采用替换可见
        // 内容,并被随后的保存结算当作待保存草稿续记(rebase)。提前推进后,
        // 无论两侧元信息以何种顺序返回,等待窗口内发生过本次提交的重读都按
        // 过期作废。
        const expectedBaseline = lastSavedRef.current;
        lastSavedRef.current = content;
        // 保存版本推进(P2-② 第二轮):重读的两个等待窗口内若发生本次提交,
        // 其读到的正文已过期,控制器会在应用前核对保存版本并作废。
        savedVersionRef.current += 1;
        // 重读代际快照(2026-11-28 评审 第六轮 P2):与版本推进同点固定「本轮
        // 写入已知悉的重读进度」。此后启动的每一轮重读都带着更新的磁盘内容
        // (成功采用会接管编辑器基线与面板,失败呈现重试入口),保存收尾据此
        // 让位——快照必须先于 artifactInfo 等待,等待窗口内启动的重读才能
        // 被识别。
        const reloadGenAtWrite = reloadGenerationRef.current;
        let info = initialInfo || null;
        try { info = await bridge.artifacts.artifactInfo(artifact.path); } catch { /* no-op by design; see surrounding context */ }
        // 确认保存结果(2026-11-28 评审 P2-③;第六轮收紧参照与交付):落盘的
        // 是发起保存那一刻的快照,写入等待窗口内的新输入(草稿推进,含仅存
        // 于编辑区的未投影输入)必须原样保留。落定口径以活动已保存基线为
        // 参照(与 flush 同口径)而不是与本次快照逐字比较——等待窗口内重读
        // 若已采用更新的磁盘内容,基线随之推进,快照不再是磁盘真相,不得据
        // 此误报「未保存」;同窗口启动过重读时,面板与缓存也交由重读侧收尾。
        const domPending = pendingDomEditRef.current;
        const plan = settleMarkdownSaveOutcome({
          draftAdvanced: latestDraftRef.current !== lastSavedRef.current,
          domPending,
          reloadedSinceWrite: reloadGenerationRef.current !== reloadGenAtWrite,
        });
        // 仅当这次写入确实保存了「当前」草稿，且本编辑器仍是挂载中的活动
        // 实例，才清缓存（2026-11-27 评审 P2-3；2026-11-28 评审 P2-② 第三
        // 轮：卸载后的迟到结算不得按路径清掉新编辑器续写的新稿——布局切换
        // 是双实例重挂，新稿可能已按同一路径入缓存；自己留下的旧记录若已
        // 过期，peek 的基线对账自会淘汰）。
        if (mayDiscardMarkdownDraft({ draftSettled: plan.draftSettled, editorMounted: editorMountedRef.current })) {
          discardMarkdownDraft(artifact?.path);
        } else if (plan.rebaseDraft && editorMountedRef.current) {
          // New input arrived during the write window: advance the cache baseline
          // to the content just persisted, so reopen reconciliation does not
          // misjudge it as an external disk update and discard the draft
          // (plan.rebaseDraft already implies no newer reload, and an unmounted
          // instance must not write to the cache). Unprojected DOM input is held
          // as pendingHtml in the cache while latestDraftRef is still the old
          // draft — do only an expected-baseline CAS baseline-only update; never
          // call rememberMarkdownDraft to overwrite text/pendingHtml.
          if (domPending) {
            rebaseMarkdownDraftBaseline(artifact?.path, expectedBaseline, content);
          } else {
            rememberMarkdownDraft(artifact?.path, latestDraftRef.current, content);
          }
        }
        setSaveState(plan.saveState);
        if (plan.redraw) {
          // 保存成功即草稿==已保存:立即补一次懒语言重放。刚保存的内容若含
          // 首次出现的懒语言围栏,注册可能在保存后才完成;syntaxVersion bump
          // 的重放 effect 依赖 latestDraftRef==lastSavedRef,此刻两者恰好相等,
          // 直接投影幂等且与该 effect 同语义。对象取当前落定草稿而不是本次
          // 快照:写入确认后重读若已采用新内容,重放旧快照会把编辑区正文拨
          // 回旧保存结果。
          applyMarkdownToDomRef.current?.(latestDraftRef.current);
        }
        if (plan.deliverToPanel) {
          // 面板回填(正文、元信息、横幅)只在「写入确认以来没有新重读启动」
          // 时交付:较新的重读已(或即将)把磁盘真相投给面板,或以读取故障横幅
          // 呈现——旧回执无条件回填会撤销其结果并清掉重试入口(2026-11-28
          // 评审 第六轮 P2)。
          onSaved?.(content, info);
        }
        return true;
      })().catch((e) => {
        // 写入失败同样闭合在飞窗口：写入未落盘，磁盘仍是可读的旧基线，重读
        // 不必为这次失败的写入让位（结算中的异常也会落到这里，标记此刻已
        // 解除，重复置回 false 无副作用）。
        writeInFlightRef.current = false;
        setSaveState('error');
        // round-14 评审：保留错误分类——Web 桥拒绝是标准 Error 对象,先归一化
        // 取 message 再转字符串,`Error: ` 前缀会让稳定码匹配失配。
        setErrorText(artifactErrorText(e));
        return false;
      });

      savingPromiseRef.current = promise;
      const ok = await promise;
      savingPromiseRef.current = null;
      if (pendingSaveRef.current) {
        pendingSaveRef.current = false;
        return saveNow();
      }
      return ok;
    } catch {
      // saveNow 供 onBlur/卸载兜底等裸调用方直接调用:任何异常都内部收敛为
      // false,绝不向外抛出未处理的 Promise rejection。
      return false;
    }
  }, [artifact?.path, initialInfo, onSaved, projectPendingDomForSave]);

  useEffect(() => {
    saveNowRef.current = saveNow;
  }, [saveNow]);

  // 重读流程委托给 markdown-reload-controller(2026-11-27 评审 P2-2/4):
  // 两个异步等待(读文本、取元信息)都结束后、替换内容前,由控制器核对
  // 当前文件(artifactPathRef)、当前草稿(含仅存于编辑区的未投影输入)与
  // 保存版本,覆盖期间落地的输入和等待窗口内的保存提交绝不被重读结果
  // 覆盖;并发重读由代际令牌约束,先开始、后完成的旧读取不得覆盖已采用
  // 结果(2026-11-28 评审 P2-②)。代际槽由本编辑器实例持有
  // (reloadGenerationRef):面板每次渲染都会创建新的重读回调、控制器随之
  // 重建,共享的槽保证跨重渲的代际连续(P2-① 第二轮);读取故障一律按
  // 'read_failed' 交面板呈现重试入口,不再分流「保存失败」态,未保存编辑
  // 保持自身脏状态(2026-11-28 评审 P2-⑤)。返回契约与横幅映射见
  // markdown-reload-result.mjs。
  // useCallback 首参必须是内联函数表达式(react-compiler manual memoization
  // 校验),工厂调用移入箭头体内按调用时创建:控制器全部状态都在编辑器/面板
  // 持有的稳定槽(generationRef/notifySeqRef 等)里,工厂本就每次渲染都会执行,
  // 创建时机推迟到调用不改变任何可观察行为。
  const reloadFromDisk = useCallback((...args) => createMarkdownReload({
    readText: (path) => bridge.artifacts.readArtifactText(path),
    fetchInfo: (path) => bridge.artifacts.artifactInfo(path),
    snapshot: () => ({
      path: artifactPathRef.current,
      canRead: !!bridge.artifacts.readArtifactText,
      domPending: pendingDomEditRef.current,
      dirty: latestDraftRef.current !== lastSavedRef.current,
      // 保存版本(P2-② 第二轮):窗口内发生保存提交 → 读到的正文已过期。
      savedVersion: savedVersionRef.current,
      // 写入在飞(CR 6102416659 P2):窗口内有未确认的保存写入 → 磁盘内容
      // 可能已是该写入落盘的结果而编辑器尚不知情(撤回编辑会让脏检查通过),
      // 提交点按 'stale' 让位,写入确认后由保存版本核对接管。
      writeInFlight: !!writeInFlightRef.current,
    }),
    fallbackInfo: initialInfo || null,
    generationRef: reloadGenerationRef,
    // 文件通知序号槽(2026-11-28 评审 P2):窗口内出现过更新的磁盘通知
    // (含因脏稿未发起读取的)→ 读到的正文已过期,提交点按 'stale' 作废。
    notifySeqRef,
    adopt: (text, info) => {
      latestDraftRef.current = text;
      lastSavedRef.current = text;
      setDraft(text);
      setSaveState('saved');
      setErrorText('');
      applyMarkdownToDom(text);
      onReloaded?.(text, info);
    },
  })(...args), [applyMarkdownToDom, initialInfo, notifySeqRef, onReloaded]);

  useImperativeHandle(ref, () => ({
    // flush(关闭/切换前的兜底保存)返回值语义(2026-11-28 评审 P2-③ 第二
    // 轮):saveNow 的写入只保证「发起那一刻」的快照落盘;写入等待窗口内
    // 继续输入时最新草稿并未落盘,原样返回写入成功会让调用方带着未保存
    // 内容继续关闭/切换。只有落定核对(复用保存确认计划)通过才报告成功,
    // 否则编辑器保持打开呈现未保存状态。
    flush: async () => isMarkdownFlushSettled({
      saveOk: await saveNow(),
      draftAdvanced: latestDraftRef.current !== lastSavedRef.current,
      domPending: pendingDomEditRef.current,
    }),
    // 外部删除保护(ArtifactsPanel)也要看见未投影的 DOM 编辑。
    hasDirty: () => pendingDomEditRef.current || latestDraftRef.current !== lastSavedRef.current,
    reloadFromDisk,
  }), [saveNow, reloadFromDisk]);

  useEffect(() => {
    // pendingDomEditRef 置位时 draft 已被拨动(见 handleInput),与 refs 相等的
    // 情形互斥;真正的防抖保存仍以 draft 为准。
    if (draft === lastSavedRef.current) return;
    setSaveState('dirty');
    // 经 saveNowRef 调用(round-4 m-24)：onSaved 是父组件每渲染新建的内联箭头,
    // saveNow 因此每次渲染都换新引用;若把它放进依赖,父组件的连续渲染会不断
    // 重置这把 1000ms 定时器,自动保存被饿死到卸载兜底。saveNowRef 已在
    // :332 同步到最新实例,这里读 ref 即可,依赖只留 draft。
    const timer = setTimeout(() => { if (saveNowRef.current) saveNowRef.current(); }, 1000);
    return () => clearTimeout(timer);
  }, [draft]);

  useEffect(() => () => {
    // 卸载后不再触发写盘(同路径可能已交给新挂载的编辑器实例;本实例草稿在
    // handleInput/saveNow 起始已入缓存)。若未投影 DOM 仍在可及处,仅补登
    // 原始 HTML 供恢复,不覆盖已有普通草稿或写盘。
    if (pendingDomEditRef.current && editableRef.current) {
      rememberPendingHtmlDraft(artifactPathRef.current, editableRef.current.innerHTML, lastSavedRef.current);
    }
  }, []);

  // 挂载/卸载边界（P2-② 第三轮）：卸载兜底保存的结算在组件卸载后落定，
  // editorMountedRef 是结算点判断「本实例是否仍是活动编辑器」的依据。
  // setup 里复位为 true，兼容 StrictMode 的模拟卸载重放。
  useEffect(() => {
    editorMountedRef.current = true;
    return () => { editorMountedRef.current = false; };
  }, []);

  const handleInput = useCallback(() => {
    if (applyingHtmlRef.current) return;
    if (!turndownRef.current) {
      // 预热未完成或此前失败:触发(重)加载,就绪回调会把 DOM 里的编辑补进草稿。
      // 先记下「DOM 有未投影编辑」:该标志挡住懒语言重放 effect(防止重放抹掉
      // 这段输入),并驱动下方保存 effect 立即标 dirty——否则窗口内关面板时
      // flush 因 refs 相等短路,这段输入会被静默丢弃。
      pendingDomEditRef.current = true;
      setDraft((prev) => (prev === lastSavedRef.current ? `${prev}\u200B` : prev));
      // 同步登记原始 DOM:未经 flush 的外部卸载里 passive cleanup 运行时
      // editableRef 已 detach,不能等到 saveNow 才第一次保留这段输入。
      const pendingEl = editableRef.current;
      if (pendingEl) rememberPendingHtmlDraft(artifact?.path, pendingEl.innerHTML, lastSavedRef.current);
      try {
        loadTurndown();
      } catch { /* 加载失败内部结算;下方已保留 pendingHtml/未投影标记 */ }
      return;
    }
    let next;
    try {
      next = markdownFromDom();
    } catch {
      next = null;
    }
    if (next == null) {
      // turndown 转换抛错或 DOM 暂缺:绝不向输入事件抛同步异常;把原始 DOM
      // 登记进恢复缓存并保留未投影标记,后续 saveNow/重开仍可接管。
      const el = editableRef.current;
      if (el) {
        pendingDomEditRef.current = true;
        rememberPendingHtmlDraft(artifact?.path, el.innerHTML, lastSavedRef.current);
        setDraft((prev) => (prev === lastSavedRef.current ? `${prev}\u200B` : prev));
      }
      return;
    }
    pendingDomEditRef.current = false;
    latestDraftRef.current = next;
    // 登记未保存草稿,并带上当前磁盘基线:重挂面板用它与磁盘对账
    // (2026-11-27 评审 P2-3)。净零编辑(打字后又撤销回基线)走缓存模块的
    // 「干净预览不登记」不变式——删除既有记录而不是照登记:记录的基线仍与
    // 磁盘吻合,留着会把撤销前的内容当可恢复草稿,重挂时把用户的撤销吞掉。
    if (next === lastSavedRef.current) {
      discardMarkdownDraft(artifact?.path);
      setSaveState('idle');
    } else {
      rememberMarkdownDraft(artifact?.path, next, lastSavedRef.current);
    }
    setDraft(next);
    if (!aiInputOpen) setSelectionUi(null);
  }, [aiInputOpen, artifact?.path, loadTurndown, markdownFromDom]);

  const handlePaste = useCallback((e) => {
    const text = e.clipboardData?.getData('text/plain');
    if (text == null) return;
    e.preventDefault();
    const inserted = document.execCommand?.('insertText', false, text);
    if (!inserted) {
      const sel = window.getSelection?.();
      if (sel && sel.rangeCount > 0) {
        const range = sel.getRangeAt(0);
        range.deleteContents();
        const node = document.createTextNode(text);
        range.insertNode(node);
        range.setStartAfter(node);
        range.setEndAfter(node);
        sel.removeAllRanges();
        sel.addRange(range);
      }
    }
    handleInput();
  }, [handleInput]);

  const clearTextSelection = useCallback(() => {
    window.getSelection?.()?.removeAllRanges();
  }, []);

  const clearAiUi = useCallback(({ clearSelection = true } = {}) => {
    setSelectionUi(null);
    setAiInputOpen(false);
    setAiInstruction('');
    if (clearSelection) clearTextSelection();
  }, [clearTextSelection]);

  const updateSelection = useCallback(() => {
    if (aiInputOpen) return;
    const root = editableRef.current;
    const sel = window.getSelection?.();
    if (!root || !sel || sel.rangeCount === 0 || sel.isCollapsed) {
      setSelectionUi(null);
      return;
    }
    if (!root.contains(sel.anchorNode) || !root.contains(sel.focusNode)) {
      setSelectionUi(null);
      return;
    }
    const selectedText = sel.toString();
    if (!selectedText.trim()) {
      setSelectionUi(null);
      return;
    }
    const range = sel.getRangeAt(0);
    // eslint-disable-next-line unicorn/prefer-spread -- DOMRectList is not iterable on any Safari/WKWebView version
    const rects = Array.from(range.getClientRects()).filter((r) => r.width || r.height);
    const rect = rects[rects.length - 1] || range.getBoundingClientRect();
    if (!rect || (!rect.width && !rect.height)) {
      setSelectionUi(null);
      return;
    }
    const panelRect = rootRef.current?.getBoundingClientRect();
    const bounds = panelRect && panelRect.width > 0
      ? panelRect
      : { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
    const pad = 12;
    const buttonWidth = 132;
    const inputWidth = 316;
    const overlayHeight = 52;
    const clamp = (value, min, max) => Math.min(max, Math.max(min, value));
    const minX = bounds.left + pad;
    const maxButtonX = Math.max(minX, bounds.right - buttonWidth - pad);
    const maxInputX = Math.max(minX, bounds.right - inputWidth - pad);
    const minY = bounds.top + pad;
    const maxY = Math.max(minY, bounds.bottom - overlayHeight - pad);
    const buttonX = clamp(rect.right + 8, minX, maxButtonX);
    const inputX = clamp(rect.right - inputWidth, minX, maxInputX);
    const y = clamp(rect.bottom + 8, minY, maxY);
    setSelectionUi({ selectedText, buttonX, inputX, y });
  }, [aiInputOpen]);

  useEffect(() => {
    const handler = () => updateSelection();
    document.addEventListener('selectionchange', handler);
    return () => document.removeEventListener('selectionchange', handler);
  }, [updateSelection]);

  useEffect(() => {
    if (!aiInputOpen) return;
    const handler = (e) => {
      const overlay = overlayRef.current;
      if (overlay && overlay.contains(e.target)) return;
      clearAiUi();
    };
    document.addEventListener('pointerdown', handler, true);
    return () => document.removeEventListener('pointerdown', handler, true);
  }, [aiInputOpen, clearAiUi]);

  const openAiInput = useCallback((e) => {
    e.preventDefault();
    e.stopPropagation();
    setAiInputOpen(true);
    setTimeout(() => {
      const input = document.querySelector('#md-selection-ai-input');
      if (input) input.focus();
    }, 0);
  }, []);

  const submitAiEdit = useCallback(async () => {
    if (!selectionUi?.selectedText || !artifact?.path) return;
    const instruction = aiInstruction.trim();
    if (!instruction) return;
    const ok = await saveNow();
    if (!ok) return;
    const confirmText = t.apMdComposerReplaceConfirm || '';
    if (typeof window !== 'undefined' && !window.confirm(confirmText)) return;
    bridge.chat.prefillComposer?.(buildAiPrompt({
      t,
      artifact,
      selectedText: selectionUi.selectedText,
      instruction,
    }));
    clearAiUi();
  }, [aiInstruction, artifact, clearAiUi, saveNow, selectionUi, t]);

  const status = statusText(t, saveState);
  const showStatus = ['dirty', 'saving', 'error'].includes(saveState);
  // Web 稳定码(如 web_artifact_edit_too_large)命中时渲染共享 i18n 本地化
  // 指引,裸码不再直显;桌面原文/未知码维持 `状态: ${errorText}` 兜底。
  const errorCodeLabel = saveState === 'error' && t?.artifactPreview?.[artifactErrorCode(errorText)];

  return (
    <div ref={rootRef} className="relative min-h-[420px]">
      {showStatus ? (
        <div className={`absolute right-2 top-2 z-20 rounded-full border px-3 py-1 text-[12px] shadow-sm ${saveState === 'error'
          ? 'border-[#F4C7C3] bg-[#FCE8E6] text-[#C5221F] dark:border-[#5F2120] dark:bg-[#2B1716] dark:text-[#F28B82]'
          : 'border-black/10 bg-white text-[#5F6368] dark:border-white/10 dark:bg-[#202124] dark:text-[#C4C7C5]'}`}>
          {status}{errorText ? `: ${errorCodeLabel || errorText}` : ''}
        </div>
      ) : null}

      {/* biome-ignore lint/a11y/noStaticElementInteractions: contentEditable rich-text editing area, natively focusable and typeable; events are editor-internal machinery */}
      <div
        ref={editableRef}
        contentEditable
        suppressContentEditableWarning
        spellCheck={false}
        onInput={handleInput}
        onPaste={handlePaste}
        onBlur={() => { saveNow(); }}
        onMouseUp={updateSelection}
        onKeyUp={updateSelection}
        className="msg-md light-code dark-code min-h-[420px] rounded-lg px-1 py-1 text-[14px] leading-relaxed outline-none focus:ring-2 focus:ring-[#A8C7FA]/60 text-[#1F1F1F] dark:text-[#E3E3E3]"
      />

      {selectionUi ? (
        <div
          ref={overlayRef}
          className="fixed z-[90]"
          style={{ left: aiInputOpen ? selectionUi.inputX : selectionUi.buttonX, top: selectionUi.y }}
        >
          {aiInputOpen ? (
            <div className="w-[316px] max-w-[calc(100vw-24px)] h-11 rounded-[22px] border shadow-[0_12px_32px_rgba(0,0,0,0.18)] flex items-center gap-1.5 px-2.5 border-black/10 bg-white dark:border-white/10 dark:bg-[#1C1C1E]">
              <input
                id="md-selection-ai-input"
                name="pinvou-md-ai-instruction"
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="off"
                spellCheck={false}
                value={aiInstruction}
                onChange={(e) => setAiInstruction(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && !isImeComposing(e)) submitAiEdit();
                  if (e.key === 'Escape') clearAiUi();
                }}
                placeholder={t.apMdAiInstructionPlaceholder}
                className="min-w-0 flex-1 bg-transparent outline-none text-[13px] leading-5 text-[#1C1C1E] placeholder:text-[#8E8E93] dark:text-[#F2F2F7]"
              />
              <button type="button" onClick={submitAiEdit}
                className="shrink-0 w-8 h-8 rounded-full inline-flex items-center justify-center transition-colors bg-[#007AFF] text-white hover:bg-[#006EE6] dark:bg-[#0A84FF] dark:hover:bg-[#409CFF]">
                <Check size={17} />
              </button>
              <button type="button" onClick={clearAiUi}
                className="shrink-0 w-7 h-7 rounded-full inline-flex items-center justify-center transition-colors text-[#6E6E73] hover:bg-black/5 dark:text-[#D1D1D6] dark:hover:bg-white/10">
                <X size={14} />
              </button>
            </div>
          ) : (
            <button type="button" onMouseDown={openAiInput}
              className="h-9 rounded-full border px-3 shadow-[0_8px_24px_rgba(0,0,0,0.16)] inline-flex items-center gap-1.5 text-[13px] font-medium transition-transform duration-150 ease-out hover:scale-[1.02] active:scale-[0.98] border-black/10 bg-white text-[#1C1C1E] dark:border-white/10 dark:bg-[#1C1C1E] dark:text-[#F2F2F7]">
              <Sparkles size={15} /> {t.apMdAiEdit}
            </button>
          )}
        </div>
      ) : null}
    </div>
  );
});

export { EditableMarkdownPreview };
