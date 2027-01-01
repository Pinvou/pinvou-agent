import { forwardRef, useCallback, useEffect, useImperativeHandle, useRef, useState, useSyncExternalStore } from 'react';
import { Check, Sparkles, X } from '../../components/icons.jsx';
import { bridge } from '../../hooks/useBridge.js';
import { isImeComposing } from '../../shared/ime-guard.mjs';
import { createTurndownService } from '../../shared/turndown-factory.js';
import { getSyntaxHighlightVersion, subscribeSyntaxHighlight } from '../../shared/syntax-highlighter.js';
import { artifactErrorCode, artifactErrorText } from '../../shared/artifact-utils.js';
import { isWeb } from '../../shared/platform.js';
import { discardMarkdownDraft, peekMarkdownDraftRecord, rebaseMarkdownDraftBaseline, rememberMarkdownDraft, rememberPendingHtmlDraft } from './markdown-draft-cache.mjs';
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
  // Baseline text the panel just read from disk: the save baseline must come
  // from disk, not from the draft — a restored unsaved draft must stay
  // "dirty" so the close/switch flush actually persists it (review
  // 2026-11-27 P2-3). Falls back to initialText when absent (same semantics
  // as the old mount).
  initialSavedText,
  // Unprojected contenteditable state registered by the previous instance
  // before unmount (review P2 follow-up: when the lazy converter times out or
  // is unavailable, saveNow can only register the raw DOM — on remount it is
  // put back verbatim with the unprojected mark set, and the existing
  // projection callback back-fills once the converter is ready). Consumed
  // only at file-switch edges, like initialText.
  initialPendingHtml,
  initialInfo,
  // Sequence slot of the latest disk-update notification hitting the current
  // file (a panel-level useRef, review 2026-11-28 P2): the reload controller
  // checks at commit points whether a newer file notification arrived inside
  // the wait windows — including notifications that could not start a new
  // read because of a dirty draft. The controller skips this check when
  // absent.
  notifySeqRef,
  t,
  onSaved,
  onReloaded,
  // Write-confirmation mirror (round-31 review P1): the panel's render-time
  // draft reconciliation compares record baselines against its preview text,
  // which stays at the pre-save body until the settlement delivers — a panel
  // redraw inside the metadata wait would evict records whose baseline is the
  // just-confirmed content. The panel mirrors the content delivered here and
  // reconciles against it until a real delivery or a fresh load supersedes.
  onWriteConfirmed,
}, ref) {
  const rootRef = useRef(null);
  const editableRef = useRef(null);
  const overlayRef = useRef(null);
  const latestDraftRef = useRef(initialText || '');
  const lastSavedRef = useRef(initialText || '');
  // Currently mounted artifact path: the reload controller's "current file"
  // check uses it so stale content is not applied after a file switch inside
  // an async wait window (review 2026-11-27 P2-4).
  const artifactPathRef = useRef(artifact?.path || null);
  // Draft-cache identity (PR #940 round-6 review): `draftScopeRef` scopes the
  // cache key to the owning session for workspace-relative WEB paths (two web
  // sessions can hold the same relative path; the desktop keys stay path-only
  // so the tracker's rel→abs rekey contract keeps working); `draftOwnerRef`
  // is a per-instance token so the settlement's cache handoff can prove a
  // cached successor record was produced by THIS instance (owner-checked CAS).
  const draftScopeRef = useRef(isWeb && artifact?.sessionId ? artifact.sessionId : null);
  const draftOwnerRef = useRef({});
  // Draft text at the moment a write was rejected (F3): the autosave effect
  // must not re-arm from the saveState flip alone — the error stays until the
  // draft actually changes again.
  const saveErrorDraftRef = useRef(null);
  // Reload generation slot + save version (review 2026-11-28 P2-①②, second
  // round): both live as long as the editor instance — the panel creates a
  // new reload callback on every render and the editor rebuilds its
  // controller accordingly, so the slots live in refs; all controllers across
  // re-renders share one generation, and an older read that started earlier
  // can never displace an already-adopted newer result. The save version
  // advances whenever the save baseline advances (save commit, file-switch
  // remount), letting the controller verify before applying whether a save
  // happened inside either wait window (so a late reload cannot pull just
  // saved content back off the screen).
  const reloadGenerationRef = useRef(0);
  const savedVersionRef = useRef(0);
  // Whether this instance is still the active mounted editor (review
  // 2026-11-28 P2-②, third round): the unmount fallback save and in-flight
  // save settlements can land after the component unmounts; clearing the
  // cache by path at that point would wipe the new draft the new editor is
  // continuing to write. Cache cleanup on save settlement is conditioned on
  // this among other things.
  const editorMountedRef = useRef(true);
  const savingPromiseRef = useRef(null);
  // Write-in-flight mark (CR 6102416659 P2): the window where a save write has
  // been issued but not yet confirmed (outcome unknown). Inside this window
  // the disk may already hold the result of this write while the editor does
  // not know yet (the save version only advances on confirmation), and
  // undoing edits can bring the draft back to baseline so the dirty check
  // passes — a reload committed now (including retries forced from the
  // read-failure banner) would paint the written content back over the editor,
  // and the subsequent write-confirmation settlement would then clear the
  // draft cache under the "draft settled" rule, replacing the undone content
  // in both editor state and cache. Cleared on confirmation (including
  // failure); reloads after confirmation are handled by the save-version
  // check, and adoption semantics for reloads between write confirmation and
  // save settlement are defined by the save settlement's delivery check, not
  // by this mark.
  const writeInFlightRef = useRef(false);
  // Submitted-snapshot slot (round-16 review P2): the content handed to the
  // in-flight write. Both the queued-retry decision and the rejection's
  // error-hold snapshot must reference THIS snapshot rather than the live
  // draft — the draft can advance (or be undone back to the baseline) inside
  // the write window while only the older snapshot was submitted. Overwritten
  // by the next submission; reads are only meaningful while a queued retry
  // settles against the promise that carried it.
  const submittedSaveRef = useRef(null);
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

  // Back-projection of unprojected DOM → markdown, shared by the ready
  // callback and the restore-completion retry (review P2 follow-up
  // @3d092e9f4). Called inside the applying window of a mount reset/restore,
  // it skips projection and returns false — the caller must then keep
  // pendingDomEditRef set (projection did not happen; clearing it would make
  // saveNow take the "clean" branch and falsely report saved, hasDirty would
  // report clean, and the restored DOM edits would later be overwritten by a
  // disk refresh with the cache invalidated). Returns true = projection
  // happened and the mark is cleared.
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
      discardMarkdownDraft(artifactPathRef.current, draftScopeRef.current);
      setSaveState('idle');
    } else {
      rememberMarkdownDraft(artifactPathRef.current, projected, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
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
      // When projection was skipped (the applying window of a mount
      // reset/restore), keep the unprojected mark — the restore-completion
      // rAF retry or the next saveNow takes over (review P2: clearing the
      // mark unconditionally would make restored DOM edits falsely report
      // saved on the refs-equal branch). Back-fill the projection before
      // publishing turndownRef; a throw during projection is reset by the
      // catch, leaving no half-initialized state.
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
    // The save baseline takes the disk content the panel just read
    // (initialSavedText), not the draft: initialText may carry a draft that
    // was never persisted last time (restored via peekRestorableMarkdownDraft),
    // and writing it into "last saved value" too would make the close check
    // falsely report saved (review 2026-11-27 P2-3). Restored draft differing
    // from the disk baseline → present as unsaved right away.
    const saved = typeof initialSavedText === 'string' ? initialSavedText : text;
    latestDraftRef.current = text;
    lastSavedRef.current = saved;
    artifactPathRef.current = artifact?.path || null;
    draftScopeRef.current = isWeb && artifact?.sessionId ? artifact.sessionId : null;
    saveErrorDraftRef.current = null;
    // Switching files switches the "current selection" (P2-① second round):
    // advancing the generation invalidates in-flight reads under the old
    // selection; rebuilding the save baseline also advances the save version
    // (P2-② second round), so a reload started before the remount is
    // invalidated as stale at the commit point even if its path check
    // happens to pass.
    reloadGenerationRef.current += 1;
    savedVersionRef.current += 1;
    pendingDomEditRef.current = false;
    setDraft(text);
    // Register only unsaved content: pure disk text (initialText===saved)
    // stays out of the cache so external updates made while the panel is
    // closed are not clobbered by a stale record. While restoring pendingHtml,
    // no ordinary draft is registered — that would overwrite the existing
    // pendingHtml half and turn the unprojected DOM into stale text.
    if (text !== saved && typeof initialPendingHtml !== 'string') {
      rememberMarkdownDraft(artifact?.path, text, saved, draftOwnerRef.current, draftScopeRef.current);
    }
    setSaveState(text === saved ? 'idle' : 'dirty');
    setErrorText('');
    setSelectionUi(null);
    setAiInputOpen(false);
    setAiInstruction('');
    applyMarkdownToDom(text);
    // Put the unprojected DOM state registered by the previous instance back
    // verbatim (review P2 follow-up): when the converter timed out or failed,
    // saveNow could only register the raw HTML — the DOM now holds unprojected
    // edits, and setting the mark keeps hasDirty/saveNow/the projection
    // callback honest; the draft state is still the disk baseline, presented
    // explicitly as dirty. Once the converter is ready, the existing
    // projection callback projects the DOM into the draft and upgrades the
    // cache record to an ordinary draft.
    if (typeof initialPendingHtml === 'string' && editableRef.current) {
      applyingHtmlRef.current = true;
      editableRef.current.innerHTML = initialPendingHtml;
      requestAnimationFrame(() => {
        applyingHtmlRef.current = false;
        // Back-fill the projection as soon as the restore completes (review
        // P2 follow-up): if the ready callback skipped projection inside the
        // applying window (mark kept), do it here with the same semantics
        // when the converter is ready by now; otherwise leave it to the ready
        // callback/saveNow.
        if (turndownRef.current) projectPendingDomEdit(turndownRef.current);
      });
      pendingDomEditRef.current = true;
      setSaveState('dirty');
    }
    // initialSavedText refreshes with the preview, like initialInfo; remount
    // happens only on file switches.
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

  // saveNow's fallback for unprojected edits: returns the projected markdown
  // when projection works ('' is a legitimate empty-document projection);
  // when projection is impossible or throws, registers the raw DOM HTML into
  // the recovery cache and returns null, on which the caller returns false
  // and never writes to disk.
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
      rememberPendingHtmlDraft(artifactPathRef.current, el.innerHTML, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
      return null;
    }
    return projected;
  }, [markdownFromDom]);

  const saveNow = useCallback(async () => {
    try {
      if (!artifact?.path) return true;
      if (!bridge.artifacts.writeArtifactText) return false;
      // Fallback/recursive retries after unmount no longer write to disk or
      // touch the shared cache: the same path may already belong to a new
      // editor.
      if (!editorMountedRef.current) return false;

      if (savingPromiseRef.current) {
        pendingSaveRef.current = true;
        await savingPromiseRef.current;
        if (!editorMountedRef.current) return false;
        if (pendingSaveRef.current) {
          pendingSaveRef.current = false;
          // Retry only content the settled write did not cover (round-16
          // review P2): the autosave timer recreated by the 'saving'
          // transition queues with no new snapshot, and after a rejection the
          // old blind retry resubmitted the identical failed snapshot. A
          // rejection with no fresh edit holds the error (same contract as
          // the autosave effect); a fresh edit (draft differs from the
          // submitted snapshot) still retries.
          if (latestDraftRef.current !== submittedSaveRef.current) return saveNow();
          return latestDraftRef.current === lastSavedRef.current && !pendingDomEditRef.current;
        }
        return latestDraftRef.current === lastSavedRef.current && !pendingDomEditRef.current;
      }

      // Cold-load window (review P2): when input already happened and the
      // lazy converter is still loading, the edits exist only in the DOM —
      // projection and the draft cache have not happened. Returning false
      // right away would defeat the best-effort flush of Close/fullscreen and
      // unmount the editor, losing input that existed only in the old
      // instance. Bounded-wait once for the converter: the ready callback
      // back-fills the projection and registers the draft cache against the
      // disk baseline, then the regular save path runs (even if the write
      // still fails, the cache is recoverable); on timeout, fall through to
      // the branch below that honestly reports false instead of trapping the
      // user in a wait (same policy as fullscreen exit not gating on it).
      if (pendingDomEditRef.current && !turndownRef.current && turndownReadyRef.current) {
        await waitTurndownReady(turndownReadyRef.current);
      }
      if (!editorMountedRef.current) return false;

      let content = latestDraftRef.current;
      if (pendingDomEditRef.current) {
        // Unprojected DOM edits are handled independently of whether the refs
        // look dirty: when typing continues on an already-dirty draft,
        // latestDraftRef still holds the old snapshot, and writing it to disk
        // directly would write the old draft back and destroy pendingHtml.
        content = projectPendingDomForSave();
        if (content == null) return false;
        pendingDomEditRef.current = false;
        latestDraftRef.current = content;
        setDraft(content);
        if (content === lastSavedRef.current) {
          discardMarkdownDraft(artifact.path, draftScopeRef.current);
          setSaveState('idle');
          return true;
        }
      } else if (content === lastSavedRef.current) {
        return true;
      } else if (!editableRef.current) {
        return false;
      }
      // Register this commit's content and the disk baseline before writing:
      // if the write fails (e.g. size rejection), the remounted panel can
      // still recover the real draft; on success the cache is cleared under
      // the "current draft was indeed saved" rule.
      rememberMarkdownDraft(artifact?.path, content, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);

      setSaveState('saving');
      setErrorText('');
      // The in-flight window opens as soon as the write is issued (same
      // synchronous section as the write call in the IIFE below, so commit
      // points never see the intermediate state "write issued, mark not set").
      writeInFlightRef.current = true;
      submittedSaveRef.current = content;
      // Round-16 review P1: file operations are bound to the OWNING session,
      // not the globally active one. Web workspace-relative paths resolve
      // through the session (bridge default: active session), so a write
      // issued here after the user switched sessions would land in the other
      // session's workspace file. The web bridge ignores the argument on
      // desktop (native commands take no session), so passing it unconditionally
      // is inert there.
      const artifactSession = draftScopeRef.current;
      const promise = (async () => {
        await bridge.artifacts.writeArtifactText(artifact.path, content, artifactSession);
        // Write confirmation: the in-flight window closes. In the same
        // synchronous section as the baseline/version advances right below —
        // reload commit points see either "in flight + old version" or
        // "settled + new version", never the un-advanced intermediate state
        // after confirmation.
        writeInFlightRef.current = false;
        // Advance the save baseline and version on write confirmation without
        // waiting for save-side metadata (review 2026-11-28 P2-② fourth
        // round): the disk content is settled at this moment; metadata only
        // affects display (mtime/size) and takes no part in save semantics.
        // The old ordering advanced after artifactInfo — when the two sides'
        // metadata returned out of order (the reload side first), the
        // reload's commit check still saw the old version; if the user had by
        // then edited the draft back to the old baseline, the dirty check
        // passed too, the old body was adopted and replaced the visible
        // content, and the subsequent save settlement re-registered it as a
        // draft to save (rebase). After advancing early, no matter in which
        // order the two sides' metadata returns, any reload whose wait window
        // overlaps this commit is invalidated as stale.
        const expectedBaseline = lastSavedRef.current;
        lastSavedRef.current = content;
        // Save version advance (P2-② second round): if this commit happens
        // inside either reload wait window, the body it read is stale, and
        // the controller verifies the save version before applying and
        // discards it.
        savedVersionRef.current += 1;
        // Rebase the cached successor's baseline at write confirmation, BEFORE
        // the metadata wait (round-16 review P1): from this instant the disk
        // holds `content`, and a panel remount that reads the cache while this
        // settlement still awaits artifactInfo would reconcile the successor's
        // still-old baseline against the new disk body and evict the successor
        // as an "external disk update". Owner-checked baseline-only CAS: only
        // the record this instance registered is touched, and the settlement
        // below still decides the final keep/discard plan (the same CAS there
        // becomes an idempotent no-op).
        rebaseMarkdownDraftBaseline(artifact?.path, expectedBaseline, content, draftOwnerRef.current, draftScopeRef.current);
        // Round-31 review P1 (preserve the current successor on confirmation):
        // the undo-to-baseline path DISCARDS the record at input time, so the
        // rebase above can face a missing entry — and neither the unmount
        // fallback (writeInFlightRef is already false from this synchronous
        // section on) nor the late settlement rebase can recreate a missing
        // record. Re-register the current successor against the just-confirmed
        // baseline when this write did not cover it. Owner-safe: a record a
        // NEWER instance registered under the same path is never overwritten,
        // and an unprojected-DOM record keeps its own baseline-only CAS (the
        // pendingHtml shape must not be replaced by a plain text record).
        if (latestDraftRef.current !== content && !pendingDomEditRef.current) {
          const existing = peekMarkdownDraftRecord(artifact?.path, draftScopeRef.current);
          const existingRecord = existing && existing.record;
          if (!existingRecord || (existingRecord.owner === draftOwnerRef.current && existingRecord.pendingHtml === undefined)) {
            rememberMarkdownDraft(artifact?.path, latestDraftRef.current, content, draftOwnerRef.current, draftScopeRef.current);
          }
        }
        // Hand the confirmed baseline to the panel BEFORE the metadata wait
        // (round-31 review P1): the panel's render-time cache reconciliation
        // compares record baselines against its preview text, which is still
        // the pre-save body until the settlement delivers. The panel mirrors
        // this content and reconciles against it until a real delivery or a
        // fresh selection load supersedes it.
        onWriteConfirmed?.(content);
        // Reload generation snapshot (review 2026-11-28, sixth round P2):
        // pinned at the same point as the version advance to record "the
        // reload progress this write is aware of". Every reload started after
        // this point carries newer disk content (on successful adoption it
        // takes over the editor baseline and the panel; on failure it presents
        // a retry entry), and the save settlement yields to it accordingly —
        // the snapshot must be taken before awaiting artifactInfo so reloads
        // started inside the wait window are recognized.
        const reloadGenAtWrite = reloadGenerationRef.current;
        let info = initialInfo || null;
        try { info = await bridge.artifacts.artifactInfo(artifact.path, artifactSession); } catch { /* no-op by design; see surrounding context */ }
        // Confirm the save outcome (review 2026-11-28 P2-③; sixth-round
        // tightening of the reference and delivery): what was persisted is
        // the snapshot taken when the save started; new input inside the
        // write wait window (draft advancement, including input existing only
        // as unprojected editor content) must be preserved as-is. The settled
        // check references the active saved baseline (same rule as flush)
        // rather than comparing verbatim against this snapshot — if a reload
        // inside the wait window adopted newer disk content, the baseline
        // advanced with it, the snapshot is no longer the disk truth, and it
        // must not be reported as "unsaved" on that basis; when a reload
        // started in the same window, the panel and cache are handed to the
        // reload side to settle too.
        const domPending = pendingDomEditRef.current;
        const plan = settleMarkdownSaveOutcome({
          draftAdvanced: latestDraftRef.current !== lastSavedRef.current,
          domPending,
          reloadedSinceWrite: reloadGenerationRef.current !== reloadGenAtWrite,
        });
        // Clear the cache only when this write really saved the "current"
        // draft and this editor is still the active mounted instance
        // (review 2026-11-27 P2-3; review 2026-11-28 P2-② third round: a
        // late settlement after unmount must not wipe, by path, the new draft
        // the new editor is continuing — layout switches mount two instances,
        // and the new draft may already be cached under the same path; if the
        // old record we left behind is stale, peek's baseline reconciliation
        // evicts it on its own).
        if (mayDiscardMarkdownDraft({ draftSettled: plan.draftSettled, editorMounted: editorMountedRef.current })) {
          discardMarkdownDraft(artifact?.path, draftScopeRef.current);
        } else if (plan.rebaseDraft && editorMountedRef.current) {
          // New input arrived during the write window: advance the cache baseline
          // to the content just persisted, so reopen reconciliation does not
          // misjudge it as an external disk update and discard the draft
          // (plan.rebaseDraft already implies no newer reload). Unprojected DOM
          // input is held as pendingHtml in the cache while latestDraftRef is
          // still the old draft — do only an expected-baseline CAS baseline-only
          // update; never call rememberMarkdownDraft to overwrite
          // text/pendingHtml.
          if (domPending) {
            rebaseMarkdownDraftBaseline(artifact?.path, expectedBaseline, content, draftOwnerRef.current, draftScopeRef.current);
          } else {
            rememberMarkdownDraft(artifact?.path, latestDraftRef.current, content, draftOwnerRef.current, draftScopeRef.current);
          }
        } else if (plan.rebaseDraft && !editorMountedRef.current) {
          // Late-save handoff (PR #940 round-6 review P1): the write confirmed
          // after this instance unmounted (navigate away inside the write
          // window). The disk advanced to `content`, but nothing else can
          // advance the cached successor draft — this instance typed it before
          // unmounting (or registered it in the unmount fallback), and its
          // baseline still points at the outdated disk text, so the next
          // reopen reconciliation would delete the newer edits as "external
          // disk update". Hand the successor draft a fresh baseline with the
          // owner-checked CAS: only the record this instance registered is
          // touched, and only while its baseline still matches — a newer
          // instance's record under the same path is never rewritten by this
          // stale settlement (it carries a different owner token; the CAS
          // refuses).
          rebaseMarkdownDraftBaseline(artifact?.path, expectedBaseline, content, draftOwnerRef.current, draftScopeRef.current);
        }
        setSaveState(plan.saveState);
        if (plan.redraw) {
          // Save succeeded means draft==saved: run a lazy-language replay
          // right away. If the just-saved content contains lazily registered
          // fences appearing for the first time, registration may only have
          // completed after the save; the syntaxVersion-bump replay effect
          // requires latestDraftRef==lastSavedRef, which holds exactly now,
          // so projecting directly is idempotent and matches that effect's
          // semantics. The operand is the current settled draft, not this
          // snapshot: if a reload adopted newer content after write
          // confirmation, replaying the old snapshot would dial the editor
          // body back to the old saved result.
          applyMarkdownToDomRef.current?.(latestDraftRef.current);
        }
        if (plan.deliverToPanel) {
          // Panel back-fill (body, metadata, banner) is delivered only when
          // "no new reload has started since write confirmation": a newer
          // reload has already (or is about to) deliver the disk truth to the
          // panel, or present it as a read-failure banner — an older receipt
          // back-filling unconditionally would undo its result and clear the
          // retry entry (review 2026-11-28, sixth round P2).
          onSaved?.(content, info);
        }
        return true;
      })().catch((e) => {
        // A failed write closes the in-flight window too: nothing reached the
        // disk, the disk still holds the readable old baseline, and reloads
        // need not yield to this failed write (an exception inside the
        // settlement also lands here; the mark is already cleared by then, so
        // setting it back to false is a no-op).
        writeInFlightRef.current = false;
        setSaveState('error');
        // F3 (PR #940 round-6 review): remember the failing snapshot so the
        // autosave effect can tell a saveState flip (this rejection) from a
        // real new edit — the error must stay until the draft changes again,
        // not re-arm one write per tick. Round-16 review P2: the snapshot is
        // the SUBMITTED content, not the live draft — a rejection landing
        // after newer input (D2 typed while only D1 was submitted) must not
        // mark D2 as the rejected draft, or the hold below would freeze the
        // newer edit until yet another input.
        saveErrorDraftRef.current = content;
        // Round-14 review: keep the error classification — Web bridge
        // rejections are standard Error objects; normalize to the message
        // before stringifying, since an `Error: ` prefix breaks stable-code
        // matching.
        setErrorText(artifactErrorText(e));
        return false;
      });

      savingPromiseRef.current = promise;
      const ok = await promise;
      savingPromiseRef.current = null;
      if (pendingSaveRef.current) {
        pendingSaveRef.current = false;
        // Same submitted-snapshot guard as the in-flight branch above
        // (round-16 review P2): a queued timer with no fresh edit must not
        // resubmit an identical rejected snapshot.
        if (latestDraftRef.current !== submittedSaveRef.current) return saveNow();
        return ok;
      }
      return ok;
    } catch {
      // saveNow is called bare by onBlur/unmount-fallback callers: any
      // exception is contained internally as false; an unhandled Promise
      // rejection must never escape outward.
      return false;
    }
  }, [artifact?.path, initialInfo, onSaved, onWriteConfirmed, projectPendingDomForSave]);

  useEffect(() => {
    saveNowRef.current = saveNow;
  }, [saveNow]);

  // The reload flow is delegated to markdown-reload-controller (review
  // 2026-11-27 P2-2/4): after both async waits (read text, fetch metadata)
  // finish and before replacing content, the controller checks the current
  // file (artifactPathRef), the current draft (including input existing only
  // in the editor's unprojected DOM), and the save version, so input that
  // landed while covered and save commits inside the wait windows are never
  // overwritten by a reload result; concurrent reloads are constrained by a
  // generation token — an older read that started earlier and finished later
  // must not displace an already-adopted result (review 2026-11-28 P2-②).
  // The generation slot is owned by this editor instance
  // (reloadGenerationRef): the panel creates a new reload callback on every
  // render and the controller is rebuilt with it, so the shared slot keeps
  // the generation continuous across re-renders (P2-① second round); read
  // failures are always surfaced to the panel as 'read_failed' with a retry
  // entry instead of branching into the "save failed" state, and unsaved
  // edits keep their own dirty state (review 2026-11-28 P2-⑤). For the
  // return contract and banner mapping see markdown-reload-result.mjs.
  // The first argument of useCallback must be an inline function expression
  // (react-compiler manual memoization validation), so the factory call moved
  // into the arrow body and runs per invocation: all controller state lives
  // in stable slots owned by the editor/panel (generationRef/notifySeqRef
  // etc.) and the factory already ran on every render, so deferring creation
  // to call time changes no observable behavior.
  const reloadFromDisk = useCallback((...args) => createMarkdownReload({
    // Owning-session binding (round-16 review P1): the reload read must hit
    // the same workspace the editor saves into, not the globally active one.
    readText: (path) => bridge.artifacts.readArtifactText(path, draftScopeRef.current),
    fetchInfo: (path) => bridge.artifacts.artifactInfo(path, draftScopeRef.current),
    snapshot: () => ({
      path: artifactPathRef.current,
      canRead: !!bridge.artifacts.readArtifactText,
      domPending: pendingDomEditRef.current,
      dirty: latestDraftRef.current !== lastSavedRef.current,
      // Save version (P2-② second round): a save commit inside the window →
      // the body it read is stale.
      savedVersion: savedVersionRef.current,
      // Write in flight (CR 6102416659 P2): an unconfirmed save write inside
      // the window → the disk may already hold that write's result while the
      // editor does not know yet (undoing edits would pass the dirty check);
      // the commit point yields as 'stale', and after write confirmation the
      // save-version check takes over.
      writeInFlight: !!writeInFlightRef.current,
    }),
    fallbackInfo: initialInfo || null,
    generationRef: reloadGenerationRef,
    // File-notification sequence slot (review 2026-11-28 P2): a newer disk
    // notification appeared inside the window (including ones that could not
    // start a read because of a dirty draft) → the body it read is stale and
    // the commit point invalidates it as 'stale'.
    notifySeqRef,
    adopt: (text, info) => {
      latestDraftRef.current = text;
      lastSavedRef.current = text;
      setDraft(text);
      setSaveState('saved');
      setErrorText('');
      saveErrorDraftRef.current = null;
      applyMarkdownToDom(text);
      onReloaded?.(text, info);
    },
  })(...args), [applyMarkdownToDom, initialInfo, notifySeqRef, onReloaded]);

  useImperativeHandle(ref, () => ({
    // flush (the fallback save before close/switch) return-value semantics
    // (review 2026-11-28 P2-③ second round): saveNow's write only guarantees
    // that the snapshot from the moment it was initiated reached the disk;
    // if typing continued inside the write wait window, the latest draft did
    // not reach the disk, and returning the write's success as-is would let
    // the caller keep closing/switching with unsaved content. Report success
    // only when the settlement check (reusing the save-confirmation plan)
    // passes; otherwise the editor stays open presenting the unsaved state.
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
    // saveState is a dependency too: a save settlement can leave
    // draft !== lastSaved without any draft change — undoing to the previous
    // text while a write is pending makes the write confirm over the restored
    // text (lastSavedRef advances past it) and settle as 'dirty' while the
    // draft state value never changes. Watching only [draft] would leave the
    // restored text dirty with no autosave scheduled; watching saveState
    // re-arms the timer when that settlement lands (the clean early-return
    // and the in-flight saveNow branch keep redundant reruns harmless).
    if (draft === lastSavedRef.current) return;
    // F3 (PR #940 round-6 review): a rejected write settles with the baseline
    // unchanged and saveState 'error' — rerunning the schedule from that flip
    // alone would re-arm autosave forever (one write per tick, timer still
    // armed afterwards). Keep the error until the draft actually changes
    // again (a new edit re-runs this effect through setDraft and re-arms);
    // the undo settlement lands saveState 'dirty' and still re-arms here.
    if (saveState === 'error' && draft === saveErrorDraftRef.current) return;
    setSaveState('dirty');
    // Call via saveNowRef (round-4 m-24): onSaved is an inline arrow the
    // parent rebuilds on every render, so saveNow gets a new identity each
    // render too; putting it in the deps would let the parent's consecutive
    // renders keep resetting this 1000ms timer, starving autosave down to the
    // unmount fallback. saveNowRef is synced to the latest instance at :332,
    // so reading the ref here is enough and the deps keep only draft.
    const timer = setTimeout(() => { if (saveNowRef.current) saveNowRef.current(); }, 1000);
    return () => clearTimeout(timer);
  }, [draft, saveState]);

  useEffect(() => () => {
    // No disk writes after unmount (the same path may already belong to a
    // newly mounted editor instance; this instance's draft entered the cache
    // at the start of handleInput/saveNow). If the unprojected DOM is still
    // reachable, register only the raw HTML for recovery, without
    // overwriting an existing ordinary draft or writing to disk.
    if (pendingDomEditRef.current && editableRef.current) {
      rememberPendingHtmlDraft(artifactPathRef.current, editableRef.current.innerHTML, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
      return;
    }
    // Track the pending successor even when it equals the previous baseline
    // (round-16 review P1): an in-flight write is about to advance the disk
    // past lastSavedRef, and its confirmation-time rebase reconciles the
    // cached successor it was registered against. The undo-to-baseline case
    // DISCARDS the record at input time, so navigating away inside the write
    // window left nothing for the handoff CAS to rebase — the settled disk
    // body (D1) won over the user's undo (B0) on reopen. Register the
    // equal-to-baseline text here while this instance's write is still
    // unconfirmed; if the write fails, the record's baseline still equals the
    // disk and peek's reconciliation treats it as clean (no phantom draft).
    if (writeInFlightRef.current && latestDraftRef.current === lastSavedRef.current) {
      rememberMarkdownDraft(artifactPathRef.current, latestDraftRef.current, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
    }
  }, []);

  // Mount/unmount boundary (P2-② third round): the unmount fallback save's
  // settlement lands after the component unmounts, and editorMountedRef is
  // how settlement points decide "is this instance still the active editor".
  // Reset to true in setup, compatible with StrictMode's simulated
  // unmount/replay.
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
      // Register the raw DOM synchronously: in an external unmount without
      // flush, editableRef is already detached by the time the passive
      // cleanup runs — this input cannot wait for saveNow to be preserved
      // for the first time.
      const pendingEl = editableRef.current;
      if (pendingEl) rememberPendingHtmlDraft(artifact?.path, pendingEl.innerHTML, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
      try {
        loadTurndown();
      } catch { /* load failure settles internally; pendingHtml/unprojected mark already kept below */ }
      return;
    }
    let next;
    try {
      next = markdownFromDom();
    } catch {
      next = null;
    }
    if (next == null) {
      // turndown threw or the DOM is temporarily unavailable: never throw a
      // synchronous exception out of an input event; register the raw DOM
      // into the recovery cache and keep the unprojected mark so a later
      // saveNow/reopen can still take over.
      const el = editableRef.current;
      if (el) {
        pendingDomEditRef.current = true;
        rememberPendingHtmlDraft(artifact?.path, el.innerHTML, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
        setDraft((prev) => (prev === lastSavedRef.current ? `${prev}\u200B` : prev));
      }
      return;
    }
    pendingDomEditRef.current = false;
    latestDraftRef.current = next;
    // Register the unsaved draft together with the current disk baseline: the
    // remounted panel reconciles against the disk with it (review 2026-11-27
    // P2-3). A net-zero edit (typing then undoing back to the baseline) goes
    // through the cache module's "clean preview is not registered" invariant —
    // discard the existing record instead of registering over it: the
    // record's baseline still matches the disk, and keeping it would treat
    // the pre-undo content as a recoverable draft, silently swallowing the
    // user's undo on remount.
    if (next === lastSavedRef.current) {
      discardMarkdownDraft(artifact?.path, draftScopeRef.current);
      setSaveState('idle');
    } else {
      rememberMarkdownDraft(artifact?.path, next, lastSavedRef.current, draftOwnerRef.current, draftScopeRef.current);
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
  // When a Web stable code (e.g. web_artifact_edit_too_large) matches, render
  // the shared i18n localized guidance instead of the bare code; desktop
  // original text/unknown codes keep the `状态: ${errorText}` fallback.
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
