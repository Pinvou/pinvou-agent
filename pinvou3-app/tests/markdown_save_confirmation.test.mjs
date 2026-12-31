// 保存确认计划的行为测试。
//
// 旧实现的保存成功路径无条件 setSaveState('saved') 并按落盘快照重绘编辑区：
// 写入等待窗口内敲入的新草稿被旧文本从 DOM 里抹掉，继续输入的下一次投影
// 又会覆盖缓存里的新草稿。planMarkdownSaveConfirmation 把确认时点的处置
// 抽成纯函数，这里的用例证明：新编辑内容与未保存状态必须原样保留。
// flush（关闭/切换前的兜底保存）的返回值沿用同一落定
// 口径——只有最新草稿（含未投影输入）确实已在磁盘时才能报告成功。
// 保存收尾撤销较新重读：收尾交付核对
// settleMarkdownSaveOutcome——写入确认之后启动的重读若已（或即将）更新
// 编辑器基线与面板，收尾不得回填面板/缓存，落定口径改以活动已保存基线
// 为参照。
import { test } from 'node:test';
import assert from 'node:assert/strict';

import {
  isMarkdownFlushSettled,
  mayDiscardMarkdownDraft,
  planMarkdownSaveConfirmation,
  settleMarkdownSaveOutcome,
} from '../src/features/artifacts/markdown-save-confirmation.mjs';

test('a save that settled the current draft clears the cache, redraws and reports saved', () => {
  // 写入确实覆盖了「当前」草稿且无未投影输入：既有行为保持——清缓存、
  // 重绘（顺带完成懒语言重放）、呈现「已保存」。
  const plan = planMarkdownSaveConfirmation({ draftAdvanced: false, domPending: false });
  assert.equal(plan.draftSettled, true);
  assert.equal(plan.rebaseDraft, false);
  assert.equal(plan.redraw, true);
  assert.equal(plan.saveState, 'saved');
});

test('a save completing after the draft advanced keeps the new input unsaved', () => {
  // 旧代码红：写入窗口内的新草稿曾被 setSaveState('saved') 与旧文本重绘
  // 一起抹掉，下一次投影随之覆盖缓存里的新草稿。
  const plan = planMarkdownSaveConfirmation({ draftAdvanced: true, domPending: false });
  assert.equal(plan.draftSettled, false, 'the in-flight draft must stay in the cache');
  assert.equal(plan.rebaseDraft, true, 'the cached draft must be rebased onto the saved content');
  assert.equal(plan.redraw, false, 'redrawing the saved snapshot would wipe the new input');
  assert.equal(plan.saveState, 'dirty', 'the editor must not report saved while input is unsaved');
});

test('unprojected editor-only input also blocks the redraw and the saved state', () => {
  // Unprojected input stays dirty and undrawn, but the cache baseline must still
  // advance via CAS (text/pendingHtml preserved) so reopen at the new disk
  // baseline keeps pendingHtml instead of deleting a stale-baseline record.
  const plan = planMarkdownSaveConfirmation({ draftAdvanced: false, domPending: true });
  assert.equal(plan.draftSettled, false);
  assert.equal(plan.rebaseDraft, true, 'unprojected input needs baseline-only rebase to avoid stale-baseline loss');
  assert.equal(plan.redraw, false);
  assert.equal(plan.saveState, 'dirty');
  const outcome = settleMarkdownSaveOutcome({ draftAdvanced: false, domPending: true, reloadedSinceWrite: false });
  assert.equal(outcome.rebaseDraft, true);
  assert.equal(outcome.draftSettled, false);
  assert.equal(outcome.redraw, false);
});

test('draft advance and unprojected input together still keep the draft and the dirty state', () => {
  const plan = planMarkdownSaveConfirmation({ draftAdvanced: true, domPending: true });
  assert.equal(plan.draftSettled, false);
  assert.equal(plan.rebaseDraft, true);
  assert.equal(plan.redraw, false);
  assert.equal(plan.saveState, 'dirty');
});

test('flush reports success only when the latest draft settled on disk', () => {
  // flush 写入的是发起那一刻的快照，写入等待
  // 窗口内继续输入时最新草稿并未落盘——旧实现把 saveNow 的写入成功原样当
  // 成 flush 成功，关闭/切换会带着未保存内容继续；卸载后的兜底保存一旦再
  // 失败，用户已离开能呈现失败的编辑器。判定复用保存确认的落定口径：
  // 本轮写入确成（saveOk）且草稿未推进、无未投影输入（draftSettled）。
  assert.equal(
    isMarkdownFlushSettled({ saveOk: true, draftAdvanced: false, domPending: false }),
    true,
    'the latest draft is on disk → flush may report success',
  );
  assert.equal(
    isMarkdownFlushSettled({ saveOk: true, draftAdvanced: true, domPending: false }),
    false,
    'input landed during the write → the newest draft is NOT on disk',
  );
  assert.equal(
    isMarkdownFlushSettled({ saveOk: true, draftAdvanced: false, domPending: true }),
    false,
    'unprojected editor input exists → the newest draft is NOT on disk',
  );
  assert.equal(
    isMarkdownFlushSettled({ saveOk: true, draftAdvanced: true, domPending: true }),
    false,
  );
  assert.equal(
    isMarkdownFlushSettled({ saveOk: false, draftAdvanced: false, domPending: false }),
    false,
    'a failed write must never report flush success',
  );
  assert.equal(
    isMarkdownFlushSettled({ saveOk: false, draftAdvanced: true, domPending: false }),
    false,
  );
});

test('the cache discard is licensed only for a settled draft on a still-mounted editor', () => {
  // 旧结算口径在草稿落定时必然清缓存，不问
  // 这个编辑器是否还是该路径的活动实例——布局切换重挂后，旧实例的迟到
  // 结算会按路径清掉新实例续写的新稿；新稿保存失败后再次切换即彻底丢失。
  // 清退必须同时满足「草稿已落定」与「编辑器仍挂载」。
  assert.equal(mayDiscardMarkdownDraft({ draftSettled: true, editorMounted: true }), true);
  assert.equal(
    mayDiscardMarkdownDraft({ draftSettled: true, editorMounted: false }),
    false,
    'a late settlement from an unmounted editor must not clear the cache',
  );
  assert.equal(mayDiscardMarkdownDraft({ draftSettled: false, editorMounted: true }), false);
  assert.equal(mayDiscardMarkdownDraft({ draftSettled: false, editorMounted: false }), false);
});

// The「旧写入成功 → 新写入失败 → 再次切换」handoff scenario used to live here
// as a test. Both of its assertions were owned elsewhere — the unmounted-editor
// discard licence by the case above, and restore-on-matching-baseline by
// tests/markdown_editor_reload_logic.test.mjs ("a draft matching the unchanged
// disk baseline restores verbatim"). Mutation runs confirmed the duplication:
// with this test deleted, dropping the editorMounted conjunct still fails 1
// test, breaking the {text, baseline} pairing still fails 5, and removing the
// baseline gate still fails 1.

// ── 旧保存收尾会撤销同一 Markdown 较新重读 ──
//
// 写入确认推进保存版本之后、保存侧元信息返回之前，同文件的外部更新可以
// 先完成一轮重读：成功采用（编辑器基线与面板已随新磁盘内容更新）或读取
// 故障（面板呈现读取故障横幅与就地重试入口）。旧收尾无条件回填面板/缓存：
// 重读成功时界面误报「未保存」、面板正文与元信息退回旧保存结果、缓存基
// 线失真；重读失败时旧回执清掉重试入口。收尾结算 settleMarkdownSaveOutcome
// 把处置分成两层：编辑器自身的保存语义照常结算（落定口径改以活动已保存
// 基线为参照，与 flush 同一口径），面板回填与缓存续记以「写入确认以来没有
// 新重读启动」为交付前提。

test('a settlement with no newer reload behaves exactly like the confirmation plan', () => {
  // 常规路径保持不变：没有新重读时照常回填面板、照常按计划结算缓存。
  const settled = settleMarkdownSaveOutcome({ draftAdvanced: false, domPending: false, reloadedSinceWrite: false });
  assert.equal(settled.draftSettled, true);
  assert.equal(settled.saveState, 'saved');
  assert.equal(settled.redraw, true);
  assert.equal(settled.rebaseDraft, false);
  assert.equal(settled.deliverToPanel, true, 'the save snapshot is still the disk truth → deliver it');
  const advanced = settleMarkdownSaveOutcome({ draftAdvanced: true, domPending: false, reloadedSinceWrite: false });
  assert.equal(advanced.saveState, 'dirty');
  assert.equal(advanced.rebaseDraft, true);
  assert.equal(advanced.deliverToPanel, true);
});

test('a save whose editor was taken over by an adopted reload reports saved, not dirty', () => {
  // 写入确认后重读已采用新磁盘内容（latestDraft==lastSaved==新磁盘文本）：
  // 落定口径必须以活动已保存基线为参照，而不是与本次落盘快照逐字比较——
  // 旧口径拿「草稿 ≠ 本次快照」当「有未保存输入」，界面误报「未保存」。
  const outcome = settleMarkdownSaveOutcome({
    draftAdvanced: false, // latestDraft === lastSaved（重读采用后二者一致）
    domPending: false,
    reloadedSinceWrite: true,
  });
  assert.equal(outcome.saveState, 'saved', 'the adopted disk content is saved; no false unsaved badge');
  assert.equal(outcome.draftSettled, true, 'nothing unsaved remains → the stale cache record may clear');
  assert.equal(outcome.redraw, true, 'redraw replays the current settled draft (idempotent with the adoption)');
});

test('a save superseded by a newer reload must not deliver its stale snapshot to the panel', () => {
  // 重读成功时面板正文/元信息已随新磁盘内容更新；重读失败时面板呈现读取
  // 故障横幅与就地重试入口。旧保存回执回填面板会把正文/元信息退回旧保存
  // 结果，或清掉重试入口——一律不得交付。
  for (const draftAdvanced of [false, true]) {
    const outcome = settleMarkdownSaveOutcome({ draftAdvanced, domPending: false, reloadedSinceWrite: true });
    assert.equal(outcome.deliverToPanel, false,
      `draftAdvanced=${draftAdvanced}: the panel is owned by the newer reload's outcome`);
  }
});

test('a save superseded by a newer reload must not rebase the cache onto its stale snapshot', () => {
  // 重读采用后磁盘真相已推进，旧保存快照不再是磁盘基线；此刻的续写草稿
  // 已由逐键登记按当时基线入缓存，收尾再按旧快照续记只会把基线拨回过去。
  const outcome = settleMarkdownSaveOutcome({ draftAdvanced: true, domPending: false, reloadedSinceWrite: true });
  assert.equal(outcome.rebaseDraft, false, 'the cache keeps the keystroke record with the live baseline');
});

test('the superseded settlement must differ from the legacy snapshot-referenced verdict', () => {
  // 变异负控（旧代码红）：把「写入确认后重读已采用」时序里的旧收尾决策
  // 原样内联——草稿以落盘快照为参照、缓存续记与面板回填无条件——证明它
  // 恰好产出旧实现的三重错误，而新结算逐项纠正。
  const adopted = { latestDraft: 'disk2', baseline: 'disk2', snapshot: 'draft1' };
  const legacy = (() => {
    // EditableMarkdownPreview.jsx 修复前的收尾（行 244–268 旧口径）。
    const plan = planMarkdownSaveConfirmation({ draftAdvanced: adopted.latestDraft !== adopted.snapshot, domPending: false });
    return {
      saveState: plan.saveState,
      rebase: plan.rebaseDraft ? [adopted.latestDraft, adopted.snapshot] : undefined,
      deliver: true,
    };
  })();
  assert.equal(legacy.saveState, 'dirty',
    'legacy bug 1: adopted disk content is misread as unsaved input (false unsaved badge)');
  assert.deepEqual(legacy.rebase, ['disk2', 'draft1'],
    'legacy bug 2: the cache baseline is rebased onto the stale snapshot instead of the disk truth');
  assert.equal(legacy.deliver, true,
    'legacy bug 3: the stale snapshot overwrites the panel (or clears the read-failed retry entry)');
  const settled = settleMarkdownSaveOutcome({
    draftAdvanced: adopted.latestDraft !== adopted.baseline,
    domPending: false,
    reloadedSinceWrite: true,
  });
  assert.equal(settled.saveState, 'saved');
  assert.equal(settled.rebaseDraft, false);
  assert.equal(settled.deliverToPanel, false);
});
