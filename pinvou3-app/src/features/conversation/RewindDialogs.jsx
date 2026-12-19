// 回退确认弹窗（工作模式 + 原生 code 共用）：从 RewindChip.jsx 拆出的重弹窗层，
// 经 ChatView 的 React.lazy 懒加载——弹窗只在用户点击回退入口后才需要，
// 其压缩体积不占启动主入口预算（预算现为 vite.config 的
// MAIN_ENTRY_BUDGET_BYTES 486_000/128_000；评审 r11 时为 500KB 且随后被
// #586 增量叠爆，历史称谓勿再引用）。行为与拆分前逐字一致。

import { useState } from 'react';
import { ModalShell } from '../../components/ModalShell.jsx';
import { rewindUndoBodyText, summarizeCheckpointChanges } from './checkpoints.js';

function ChangeSummary({ summary, copy }) {
  if (!summary.total) {
    return <span className="text-gray-400">{copy.rewindNoChanges}</span>;
  }
  const parts = [];
  if (summary.added) parts.push(copy.rewindAdded(summary.added));
  if (summary.modified) parts.push(copy.rewindModified(summary.modified));
  if (summary.deleted) parts.push(copy.rewindDeleted(summary.deleted));
  const rest = summary.renamed + summary.copied + summary.other;
  if (rest) parts.push(copy.rewindOther(rest));
  return <span>{parts.join(' · ')}</span>;
}

// 初始渲染有界：后端 changes 列表刻意不设总量上限（一轮可能脚手架出数万乃至
// 20 万条目的工作区），一次性挂载全部行会冻结 webview。上方的摘要计数始终覆盖
// 全量清单；「另有 N 个文件」原地展开，既保住初始渲染的界内成本，也让每一行的
// diff 路径都可触达（旧的 8 行硬截断使尾部路径永远不可见，同样不可接受）。
// 展开本身也分批：一次点击只追加一批行——初始有界只挡住了首屏，展开那一击
// 一次性挂载整份清单同样能冻结 webview（r5 review）。
const REWIND_FILE_LIST_INITIAL_ROWS = 100;
const REWIND_FILE_LIST_EXPAND_STEP = 200;

function ChangeFileList({ changes, copy }) {
  // 窗口随清单重置：预览刷新换了一份 changes 时，复用挂载的组件会继承上
  // 一次的展开量，新清单从旧批大小起显（r16 审 NIT）。渲染期条件重置是
  // React 认可的派生状态模式（重渲染先于提交、丢弃中间帧），也避开
  // effect-setState 的级联渲染 lint。
  const [windowState, setWindowState] = useState({
    changes,
    count: REWIND_FILE_LIST_INITIAL_ROWS,
  });
  if (windowState.changes !== changes) {
    setWindowState({ changes, count: REWIND_FILE_LIST_INITIAL_ROWS });
  }
  const visibleCount = windowState.changes === changes
    ? windowState.count
    : REWIND_FILE_LIST_INITIAL_ROWS;
  if (!changes.length) return null;
  const visible = changes.slice(0, visibleCount);
  const hidden = changes.length - visible.length;
  return (
    <div className="mt-2 max-h-44 overflow-y-auto custom-scrollbar rounded-xl border border-black/[0.05] dark:border-white/[0.07]">
      {visible.map((change, index) => (
        <div key={`${change.path || 'file'}-${index}`}
          className="flex items-center gap-2 border-b border-black/[0.04] px-2.5 py-1.5 text-[11px] last:border-b-0 dark:border-white/[0.05]">
          <span className="shrink-0 rounded-md bg-black/[0.05] px-1.5 py-0.5 text-[10px] text-gray-500 dark:bg-white/[0.08] dark:text-gray-400">
            {copy.rewindStatus[change.status] || copy.rewindStatus.other}
          </span>
          <span className="min-w-0 flex-1 truncate font-mono text-gray-600 dark:text-gray-300" title={change.path}>
            {change.path}
          </span>
        </div>
      ))}
      {hidden > 0 && (
        <button
          type="button"
          data-testid="rewind-more-files"
          onClick={() => setWindowState((state) => ({ ...state, count: state.count + REWIND_FILE_LIST_EXPAND_STEP }))}
          className="w-full px-2.5 py-1.5 text-left text-[11px] text-blue-600 hover:bg-black/[0.03] hover:text-blue-700 dark:text-blue-300 dark:hover:bg-white/[0.04]"
        >
          {copy.rewindMoreFiles(hidden)}
        </button>
      )}
    </div>
  );
}

// null = 被撤销的那次回退是仅对话降级（文件未动过），撤销也只还原对话，
// 文案必须如实、不得承诺恢复文件。


// Shared shell for the two rewind dialogs (confirm / undo-confirm), built on
// the shared ModalShell (portal to <body>, focus capture/restore,
// Escape to close disabled while busy, backdrop button disabled along with
// busy so an in-flight rewind cannot be dismissed by clicking away). The
// identical title line, error line and cancel/confirm footer live here too;
// testids derive from `testid` (…-title / …-cancel / …-ok) so both dialogs
// keep their existing hooks.
function RewindDialogShell({
  testid, isDark, busy, okDisabled = false, title, error, okLabel, copy, onCancel, onConfirm, children,
}) {
  return (
    <ModalShell
      testid={testid}
      zIndexClass="z-50"
      backdropLabel={copy.rewindCancel}
      backdropClass="absolute inset-0 cursor-default bg-black/30 backdrop-blur-[2px]"
      panelClass={`w-full max-w-[440px] rounded-2xl border p-4 shadow-xl backdrop-blur-xl outline-none ${
        isDark ? 'border-white/10 bg-[#202124]/95' : 'border-black/[0.08] bg-white/95'
      }`}
      busy={busy}
      labelledBy={`${testid}-title`}
      title={(
        <div id={`${testid}-title`} className={`text-[14px] font-semibold ${isDark ? 'text-[#E3E3E3]' : 'text-[#1F1F1F]'}`}>
          {title}
        </div>
      )}
      error={error}
      footer={(
        <div className="mt-4 flex items-center justify-end gap-2">
          <button
            type="button"
            data-testid={`${testid}-cancel`}
            className="rounded-xl px-3 py-1.5 text-[12px] font-medium transition-colors bg-black/[0.06] hover:bg-black/10 disabled:cursor-not-allowed disabled:opacity-45 dark:bg-white/10 dark:hover:bg-white/15"
            disabled={busy}
            onClick={onCancel}
          >{copy.rewindCancel}</button>
          <button
            type="button"
            data-testid={`${testid}-ok`}
            className="rounded-xl px-3 py-1.5 text-[12px] font-medium text-white transition-colors bg-blue-600 hover:bg-blue-700 disabled:cursor-not-allowed disabled:opacity-45"
            disabled={busy || okDisabled}
            onClick={onConfirm}
          >{okLabel}</button>
        </div>
      )}
      onCancel={onCancel}
    >
      {children}
    </ModalShell>
  );
}

// 工作模式「回退范围」选择项：checkbox 默认勾选（推荐值 = 双层回退）；取消
// 勾选时展示「文件保持不动」的中性说明。仅在有快照的边界渲染（无快照边界恒为
// 仅对话回退，选择项无法兑现文件恢复的承诺）。
function RewindScopeToggle({ includeWorkspace, onToggle, busy, copy }) {
  return (
    <div className="mt-3">
      <label
        data-testid="rewind-scope-toggle"
        className="flex cursor-pointer select-none items-start gap-2"
      >
        <input
          type="checkbox"
          checked={includeWorkspace}
          disabled={busy}
          onChange={event => onToggle(event.target.checked)}
          className="mt-0.5 h-3.5 w-3.5 shrink-0 accent-blue-600 disabled:cursor-not-allowed disabled:opacity-45"
        />
        <span className="text-[12px] leading-5 text-[#444746] dark:text-[#C4C7C5]">
          {copy.rewindScopeWorkspace}
        </span>
      </label>
      {includeWorkspace ? null : (
        <div className="mt-1.5 text-[11px] leading-5 text-gray-400">
          {copy.rewindScopeWorkspaceOffNote}
        </div>
      )}
    </div>
  );
}

// 「将撤销的文件变更」区块的三种形态：无快照边界（固定仅对话说明）、显式排除
// 工作区（中性说明，不出预览）、双层回退（懒加载 diff 预览：计数摘要 + 文件
// 清单，错误如实上屏）。
function RewindChangesBody({ entry, previewState, filesWillRewind, isDark, copy }) {
  if (entry.conversationOnly) {
    return (
      <div className={`mt-1.5 text-[12px] leading-5 ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>
        {copy.rewindConversationOnlyNote}
      </div>
    );
  }
  if (!filesWillRewind) {
    return (
      <div className={`mt-1.5 text-[12px] leading-5 ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>
        {copy.rewindScopeWorkspaceOffNote}
      </div>
    );
  }
  const summary = previewState?.diff ? summarizeCheckpointChanges(previewState.diff.changes) : null;
  const changes = (previewState?.diff && Array.isArray(previewState.diff.changes))
    ? previewState.diff.changes
    : [];
  return (
    <div className="mt-1.5 text-[12px] leading-5">
      {previewState?.loading && <span className="text-gray-400">{copy.rewindLoading}</span>}
      {previewState?.error && (
        <span className="text-red-500">{copy.rewindPreviewFailed}: {previewState.error}</span>
      )}
      {summary && (
        <>
          <div className={isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}>
            <ChangeSummary summary={summary} copy={copy} />
          </div>
          <ChangeFileList changes={changes} copy={copy} />
          {/* 评审 M2：预览里「新增」项的真实代价是删除（恢复走 clean -fd）——
              必须在决策点点名，不能只显示为计数。 */}
          <div className="mt-1.5 text-[11px] leading-5 text-gray-400">
            {copy.rewindFilesDeleteNote}
          </div>
        </>
      )}
    </div>
  );
}

// The rewind confirm dialog shows three things (design §7): a summary of the
// changes to be reverted, where the conversation will be truncated to, and
// errors rendered truthfully (backend copy such as cross-session busy or
// restore-failure text appears as-is). Portal to <body>, same as the shared
// YoloConfirmCard: avoids the composer container's backdrop-blur becoming the
// containing block for fixed descendants.
//
// Work-mode variant (`scopeSelection`, design: rewind scope explicitly selectable):
// the changes section is prefixed with a「同时回退工作区文件」checkbox, default
// checked. Checked = double-layer rewind (files + conversation) with the change
// preview visible — the cost must be visible at the decision point because user
// manual edits interleave with agent edits in work mode. Unchecked = only the
// conversation is truncated (conversation_only=true), files stay untouched.
// Boundaries without a snapshot keep the fixed conversation-only variant: the
// checkbox would promise a file restore the backend cannot deliver, so the note
// stays as-is and no checkbox renders. onConfirm receives { includeWorkspace }
// in the scope variant (plain call otherwise) so the controller can translate
// the choice into the conversationOnly flag.
export function RewindConfirmDialog({ entry, previewState, error, busy, theme, copy, onCancel, onConfirm, scopeSelection = false }) {
  const isDark = theme === 'dark';
  // 默认勾选（推荐值）：勾选 = 双层回退。弹窗按 rewindTarget 条件挂载，每次
  // 打开重新初始化；reloadFailed 重试路径复用同一挂载，用户选择不被重置。
  const [includeWorkspace, setIncludeWorkspace] = useState(true);
  // 选择项只在有快照的工作模式边界有意义；无快照边界恒为仅对话回退。
  const scopeChoiceable = scopeSelection && !entry.conversationOnly;
  const filesWillRewind = !entry.conversationOnly && (!scopeChoiceable || includeWorkspace);
  // reloadFailed = 回退已生效、仅重载失败：预览与截断说明已执行完毕，不再展示，
  // 只保留「重试仅重新加载」的说明，确认键变为「重试加载」。
  const reloadFailed = Boolean(entry.reloadFailed);

  const confirmHandler = () => {
    if (scopeChoiceable) onConfirm({ includeWorkspace });
    else onConfirm();
  };

  // 评审 M2：双层回退的代价（diff 预览）必须在决策点可见——预览未决（未加载/
  // 加载中/失败）时禁用确认键，杜绝用户在从未看到变更摘要的情况下执行默认勾选
  // 的破坏性恢复（tracked 文件强制恢复 + 快照后新建的未忽略文件被删除）。预览
  // 失败时关闭重开弹窗即重试；取消键保持可用。
  const previewUndecided = filesWillRewind
    && !entry.conversationOnly
    && !reloadFailed
    && (!previewState || previewState.loading || previewState.error);

  return (
    <RewindDialogShell
      testid="rewind-confirm"
      isDark={isDark}
      busy={busy}
      okDisabled={previewUndecided}
      title={copy.rewindDialogTitle}
      error={error}
      okLabel={busy ? copy.rewindBusy : reloadFailed ? copy.rewindRetryReload : copy.rewindConfirm}
      copy={copy}
      onCancel={onCancel}
      onConfirm={confirmHandler}
    >
      {reloadFailed ? (
        <div className={`mt-3 text-[12px] leading-5 ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>
          {copy.rewindReloadRetryNote}
        </div>
      ) : (
        <>
          {scopeChoiceable && (
            <RewindScopeToggle
              includeWorkspace={includeWorkspace}
              onToggle={setIncludeWorkspace}
              busy={busy}
              copy={copy}
            />
          )}

          <div className="mt-3">
            <div className="text-[10px] font-medium uppercase tracking-wider text-gray-400">
              {copy.rewindChangesToUndo}
            </div>
            <RewindChangesBody
              entry={entry}
              previewState={previewState}
              filesWillRewind={filesWillRewind}
              isDark={isDark}
              copy={copy}
            />
          </div>

          <div className="mt-3">
            <div className="text-[10px] font-medium uppercase tracking-wider text-gray-400">
              {copy.rewindConversationLabel}
            </div>
            <div className={`mt-1.5 text-[12px] leading-5 ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>
              {copy.rewindConversationTarget(entry.keepTurns)}
            </div>
          </div>

          {filesWillRewind && (
            <div className="mt-3 text-[11px] leading-5 text-gray-400">{copy.rewindPreRestoreNote}</div>
          )}
        </>
      )}
    </RewindDialogShell>
  );
}

// 「撤销回退」轻量确认：说明将恢复文件与被截掉的 N 轮对话；错误（忙碌/已不可
// 反悔等后端文案）原样上屏。结构镜像 RewindConfirmDialog。
export function RewindUndoConfirmDialog({ state, error, busy, theme, copy, onCancel, onConfirm }) {
  const isDark = theme === 'dark';
  return (
    <RewindDialogShell
      testid="rewind-undo-confirm"
      isDark={isDark}
      busy={busy}
      title={copy.rewindUndoTitle}
      error={error}
      okLabel={busy ? copy.rewindUndoBusy : state.reloadFailed ? copy.rewindRetryReload : copy.rewindUndoConfirm}
      copy={copy}
      onCancel={onCancel}
      onConfirm={onConfirm}
    >
      <div className={`mt-3 text-[12px] leading-5 ${isDark ? 'text-[#C4C7C5]' : 'text-[#444746]'}`}>
        {state.reloadFailed ? copy.rewindReloadRetryNote : rewindUndoBodyText(copy, state)}
      </div>
      {/* 评审 M2：反悔窗口的失效条件（回退后发新消息/尾部被编辑即失效；回滚点
          仅保留最近 20 个）此前无处告知——在决策点如实披露。 */}
      {!state.reloadFailed && (
        <div className="mt-1.5 text-[11px] leading-5 text-gray-400">
          {copy.rewindUndoExpiryNote}
        </div>
      )}
    </RewindDialogShell>
  );
}
