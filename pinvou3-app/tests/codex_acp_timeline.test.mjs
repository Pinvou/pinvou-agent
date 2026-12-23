#!/usr/bin/env node
import assert from 'node:assert/strict';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const source = path.join(root, 'src', 'features', 'codex', 'acp-state.js');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-codex-acp-'));
const moduleDir = path.join(temp, 'features', 'codex');
const conversationDir = path.join(temp, 'features', 'conversation');
const sharedDir = path.join(temp, 'shared');
mkdirSync(moduleDir, { recursive: true });
mkdirSync(conversationDir, { recursive: true });
mkdirSync(sharedDir, { recursive: true });
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
const modulePath = path.join(moduleDir, 'acp-state.js');
copyFileSync(source, modulePath);
for (const file of ['conversation-model.js', 'deepseek-conversation.js', 'model-recovery.js']) {
  copyFileSync(
    path.join(root, 'src', 'features', 'conversation', file),
    path.join(conversationDir, file),
  );
}
copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(sharedDir, 'i18n.js'));
cpSync(path.join(root, 'src', 'shared', 'i18n'), path.join(sharedDir, 'i18n'), { recursive: true });
copyFileSync(
  path.join(root, 'src', 'shared', 'shell-tools.mjs'),
  path.join(sharedDir, 'shell-tools.mjs'),
);
copyFileSync(
  path.join(root, 'src', 'shared', 'path-utils.js'),
  path.join(sharedDir, 'path-utils.js'),
);

const event = (seq, type, data, turnId = 'turn-1') => ({
  version: 1,
  sessionId: 'session-1',
  turnId,
  seq,
  timestamp: `2026-07-23T00:00:0${Math.min(seq, 9)}Z`,
  event: { type, data },
});

try {
  const {
    appendAcpEvent,
    buildElicitationContent,
    createAcpEventSeqTracker,
    createAcpGapResyncScheduler,
    mergeAcpTimelineSnapshot,
    projectAcpTimeline,
    resolveAcpSessionControls,
    updateAcpAttachmentDraft,
  } = await import(`${pathToFileURL(modulePath).href}?t=${Date.now()}`);
  const {
    commandExecutionDetails,
    collectToolWorkspaceResources,
    stripTerminalControlSequences,
    toolWorkspaceResources,
    workspaceMarkdownResource,
  } = await import(`${pathToFileURL(path.join(conversationDir, 'conversation-model.js')).href}?t=${Date.now()}`);
  const movedAttachment = { id: 'attachment-1', status: 'uploading' };
  const movedDrafts = updateAcpAttachmentDraft(
    { draft: [movedAttachment] },
    movedAttachment.id,
    attachment => ({ ...attachment, status: 'ready' }),
  );
  assert.equal(movedDrafts.draft[0].status, 'ready');
  assert.equal(updateAcpAttachmentDraft(movedDrafts, 'missing', () => null), movedDrafts);
  const events = [
    event(1, 'user_message', {
      content: [{ type: 'text', text: '修改 README' }],
      attachments: [{ name: 'README.md', kind: 'text', size: 1024 }],
    }),
    event(2, 'turn_started', { status: 'running' }),
    event(3, 'agent_thought_chunk', { update: { content: { type: 'text', text: '先检查文件。' } } }),
    event(4, 'tool_call', { update: {
      toolCallId: 'tool-1', title: '读取 README', kind: 'read', status: 'in_progress',
      rawInput: { path: 'README.md' },
    } }),
    event(5, 'tool_call_update', { update: {
      toolCallId: 'tool-1', status: 'completed', rawOutput: { text: '# PINVOU' },
    } }),
    event(6, 'permission_requested', { toolCallId: 'tool-2', request: {
      toolCall: { toolCallId: 'tool-2', title: '写入 README' },
      options: [{ optionId: 'allow-once', name: '允许一次', kind: 'allow_once' }],
    } }),
    event(7, 'permission_resolved', { toolCallId: 'tool-2', optionId: 'allow-once', outcome: 'selected' }),
    event(8, 'elicitation_requested', { elicitationId: 'input-1', request: {
      mode: 'form',
      message: '请选择实现方式',
      requestedSchema: {
        type: 'object',
        properties: {
          stack: { type: 'string', title: '技术栈', oneOf: [{ const: '原生', title: '原生' }] },
        },
        required: ['stack'],
      },
    } }),
    event(9, 'elicitation_resolved', { elicitationId: 'input-1', action: 'accept' }),
    event(10, 'agent_message_chunk', { update: { content: { type: 'text', text: '已经完成' } } }),
    event(11, 'agent_message_chunk', { update: { content: { type: 'text', text: '修改。' } } }),
    event(13, 'usage', { update: { used: 120, size: 1000 } }),
    event(12, 'turn_completed', { status: 'Completed', error: null }),
  ];

  const projected = projectAcpTimeline([events[4], ...events, events[4]]);
  assert.equal(projected.turns.length, 1);
  const turn = projected.turns[0];
  assert.equal(turn.userText, '修改 README');
  assert.deepEqual(turn.userAttachments, [{ name: 'README.md', kind: 'text', size: 1024 }]);
  assert.equal(turn.thoughtText, '先检查文件。');
  assert.equal(turn.assistantText, '已经完成修改。');
  assert.equal(turn.tools.length, 1, 'tool updates must be merged in place');
  assert.equal(turn.tools[0].status, 'completed');
  assert.deepEqual(turn.tools[0].rawInput, { path: 'README.md' });
  assert.deepEqual(turn.tools[0].rawOutput, { text: '# PINVOU' });
  assert.equal(turn.permissions[0].resolved, true);
  assert.equal(turn.elicitations[0].resolved, true);
  assert.equal(turn.elicitations[0].action, 'accept');
  assert.equal(turn.waitingInput, false);
  assert.equal(turn.status, 'Completed');
  assert.equal(turn.usage.used, 120);
  assert.deepEqual(
    turn.blocks.map(block => block.type),
    ['thought', 'tool', 'permission', 'elicitation', 'message'],
  );
  assert.equal(turn.blocks[1].tool.status, 'completed', 'tool block must update in its original position');
  assert.deepEqual(
    turn.items.map(item => item.type),
    ['reasoning', 'tool', 'permission', 'elicitation', 'agent_message'],
    'ACP blocks must normalize to Codex Turn Items',
  );
  assert.deepEqual(
    turn.presentation.map(item => item.type),
    ['reasoning', 'tool_group', 'permission', 'elicitation', 'agent_message'],
    'operation items must be grouped only in the presentation layer',
  );
  assert.equal(turn.operationCount, 1);
  assert.equal(turn.failedOperationCount, 0);
  assert.equal(turn.items[0].status, 'completed', 'reasoning must close when the next item starts');
  assert.equal(turn.items[2].status, 'completed', 'resolved permission must be terminal');
  assert.equal(turn.items[3].status, 'completed', 'resolved elicitation must be terminal');

  const pendingInputTurn = projectAcpTimeline([
    event(14, 'turn_started', { status: 'running' }, 'turn-input'),
    event(15, 'elicitation_requested', {
      elicitationId: 'input-pending',
      request: { mode: 'form', requestedSchema: { type: 'object', properties: {} } },
    }, 'turn-input'),
  ]).turns[0];
  assert.equal(pendingInputTurn.waitingInput, true);
  assert.equal(pendingInputTurn.items[0].status, 'waiting');

  const interruptedTurn = projectAcpTimeline([
    event(16, 'turn_started', { status: 'running' }, 'turn-interrupted'),
    event(17, 'tool_call', { update: {
      toolCallId: 'tool-interrupted',
      title: '执行长任务',
      kind: 'execute',
      status: 'in_progress',
    } }, 'turn-interrupted'),
    event(18, 'permission_requested', {
      toolCallId: 'permission-interrupted',
      request: { options: [] },
    }, 'turn-interrupted'),
    event(19, 'elicitation_requested', {
      elicitationId: 'input-interrupted',
      request: { mode: 'form', requestedSchema: { type: 'object', properties: {} } },
    }, 'turn-interrupted'),
    event(20, 'turn_completed', {
      status: 'Interrupted',
      error: null,
      recoveryReason: 'application_restarted',
    }, 'turn-interrupted'),
  ]).turns[0];
  assert.equal(interruptedTurn.status, 'Interrupted');
  assert.equal(interruptedTurn.waitingInput, false);
  assert.deepEqual(
    interruptedTurn.items.map(item => item.status),
    ['cancelled', 'cancelled', 'cancelled'],
    'terminal recovery must not leave tool, permission, or input items visually running',
  );

  // ACP turn errors must be routed through
  // PinvouModelServiceErrors.redactTechnicalDetail before display: raw
  // agent-CLI output may carry gateway bodies or credentials (#445 R3).
  const redactCalls = [];
  globalThis.PinvouModelServiceErrors = {
    redactTechnicalDetail(text, lang) {
      redactCalls.push([text, lang]);
      return `redacted(${text})`;
    },
  };
  try {
    const errorTurn = projectAcpTimeline([
      event(30, 'user_message', { content: [{ type: 'text', text: 'hi' }] }, 'turn-error'),
      event(31, 'turn_started', { status: 'running' }, 'turn-error'),
      event(32, 'turn_completed', {
        status: 'Failed',
        error: 'Authorization: Bearer sk-secret-token',
      }, 'turn-error'),
    ], { language: 'zh' }).turns[0];
    assert.deepEqual(
      redactCalls,
      [['Authorization: Bearer sk-secret-token', 'zh']],
      'turn_completed errors must pass through redactTechnicalDetail with the caller language',
    );
    assert.equal(errorTurn.error, 'redacted(Authorization: Bearer sk-secret-token)');
    // Missing helper (classic script absent) degrades to the pre-redaction behavior.
    delete globalThis.PinvouModelServiceErrors;
    const degradedTurn = projectAcpTimeline([
      event(33, 'turn_completed', { status: 'Failed', error: 'plain error' }, 'turn-error-2'),
    ]).turns[0];
    assert.equal(degradedTurn.error, 'plain error');
  } finally {
    delete globalThis.PinvouModelServiceErrors;
  }

  const commandEvents = [
    event(20, 'user_message', { content: [{ type: 'text', text: '检查 PR' }] }, 'turn-command'),
    event(21, 'turn_started', { status: 'running' }, 'turn-command'),
    event(22, 'agent_thought_chunk', { update: { content: { type: 'text', text: '先检查状态。' } } }, 'turn-command'),
    event(23, 'tool_call', { update: {
      toolCallId: 'command-1',
      title: 'gh pr view 219',
      kind: 'execute',
      status: 'in_progress',
      rawInput: {
        command: 'gh pr view 219\ngit worktree list --porcelain',
        cwd: '/workspace/pinvou3',
      },
    } }, 'turn-command'),
    event(24, 'tool_call_update', { update: {
      toolCallId: 'command-1',
      status: 'completed',
      rawOutput: {
        // eslint-disable-next-line no-useless-escape -- the escapes are the data payload simulating terminal output
        formatted_output: '\u001b[31mUnknown JSON field: \"baseRefOid\"\u001b[0m\n'
          + '\u001b]8;;https://example.com\u0007worktree /workspace/pinvou3\u001b]8;;\u0007\n',
        exit_code: 0,
      },
    } }, 'turn-command'),
    event(25, 'turn_completed', { status: 'Completed', error: null }, 'turn-command'),
  ];
  const commandTurn = projectAcpTimeline(commandEvents).turns[0];
  assert.deepEqual(commandTurn.items.map(item => item.type), ['reasoning', 'command_execution']);
  const command = commandExecutionDetails(commandTurn.items[1].tool);
  assert.equal(command.cwd, '/workspace/pinvou3');
  assert.equal(command.exitCode, 0);
  assert.equal(command.commandCount, 2);
  assert.equal(commandTurn.operationCount, 1);
  assert.equal(commandTurn.failedOperationCount, 0);
  assert.ok(command.output.includes('Unknown JSON field'));
  assert.equal(
    command.output,
    // eslint-disable-next-line no-useless-escape -- the escapes are the data payload simulating terminal output
    'Unknown JSON field: \"baseRefOid\"\nworktree /workspace/pinvou3\n',
    'command output must not render ANSI colors or OSC hyperlinks as garbage',
  );

  // Raw ACP tool rows carry title/kind/rawInput and no tool.name. A shell call
  // missing kind must still normalize to a command execution row, account for
  // its nonzero exit code, and not fabricate a name for non-alias titles.
  const rawShellEvents = [
    event(40, 'user_message', { content: [{ type: 'text', text: '跑测试' }] }, 'turn-raw-shell'),
    event(41, 'turn_started', { status: 'running' }, 'turn-raw-shell'),
    event(42, 'tool_call', { update: {
      toolCallId: 'raw-shell-title',
      title: 'Bash',
      status: 'completed',
      rawInput: { command: 'npm test' },
      rawOutput: { exit_code: 2, formatted_output: 'failed' },
    } }, 'turn-raw-shell'),
    event(43, 'tool_call', { update: {
      toolCallId: 'raw-shell-command',
      title: 'Run project checks',
      status: 'completed',
      rawInput: { command: 'npm run lint' },
      rawOutput: { exit_code: 0 },
    } }, 'turn-raw-shell'),
    event(44, 'turn_completed', { status: 'Completed', error: null }, 'turn-raw-shell'),
  ];
  const rawShellTurn = projectAcpTimeline(rawShellEvents).turns[0];
  assert.deepEqual(rawShellTurn.items.map(item => item.type), ['command_execution', 'command_execution']);
  const [shellByTitle, shellByCommand] = rawShellTurn.items;
  assert.equal(shellByTitle.tool.kind, 'execute');
  assert.equal(shellByTitle.tool.name, 'Bash');
  assert.equal(shellByTitle.tool.title, 'Bash');
  assert.equal(commandExecutionDetails(shellByTitle.tool).command, 'npm test');
  assert.equal(commandExecutionDetails(shellByTitle.tool).exitCode, 2);
  assert.equal(shellByCommand.tool.kind, 'execute');
  assert.equal(Object.hasOwn(shellByCommand.tool, 'name'), false, 'non-alias title must not fabricate tool.name');
  assert.equal(commandExecutionDetails(shellByCommand.tool).command, 'npm run lint');
  assert.equal(rawShellTurn.operationCount, 2);
  assert.equal(rawShellTurn.failedOperationCount, 1, 'raw shell rows must account for nonzero exit codes');

  assert.equal(workspaceMarkdownResource('docs/report.md'), 'docs/report.md');
  assert.equal(workspaceMarkdownResource('file:///workspace/report.md'), 'file:///workspace/report.md');
  assert.equal(workspaceMarkdownResource('https://example.com/report.md'), '');
  assert.deepEqual(toolWorkspaceResources({
    locations: [{ path: '/workspace/docs/report.md' }],
    content: [
      { type: 'content', content: { type: 'resource_link', name: '/workspace/docs/diagram.svg', uri: '/workspace/docs/diagram.svg' } },
      { type: 'diff', path: '/workspace/docs/generated.svg' },
    ],
  }), [
    { path: '/workspace/docs/report.md', name: 'report.md' },
    { path: '/workspace/docs/diagram.svg', name: 'diagram.svg' },
    { path: '/workspace/docs/generated.svg', name: 'generated.svg' },
  ]);
  assert.deepEqual(collectToolWorkspaceResources([
    { tool: { locations: [{ path: '/workspace/docs/report.md' }] } },
    { tool: { locations: [{ path: '/workspace/docs/report.md' }, { path: '/workspace/docs/diagram.svg' }] } },
  ]), [
    { path: '/workspace/docs/report.md', name: 'report.md' },
    { path: '/workspace/docs/diagram.svg', name: 'diagram.svg' },
  ]);
  assert.equal(
    stripTerminalControlSequences('\u009b32m✓ passed\u009b0m'),
    '✓ passed',
    '8-bit CSI sequences must also be stripped',
  );

  assert.equal(appendAcpEvent(events, events[0]).length, events.length, 'duplicate seq must be ignored');
  assert.equal(appendAcpEvent(events.slice(0, 2), events[2]).length, 3);

  // After the watchdog skips a stalled predecessor, the web live stream shows
  // an envelope-seq hole: the tracker must report 'gap' so the view layer can
  // refetch the authoritative timeline; reconnect replay (duplicate delivery
  // of older seqs) and session isolation must not misreport.
  const seqTracker = createAcpEventSeqTracker();
  assert.equal(seqTracker.note('session-1', 0), 'ignored', 'non-positive seq carries no ordering signal');
  assert.equal(seqTracker.note('', 3), 'ignored', 'a missing session id carries no ordering signal');
  assert.equal(seqTracker.note('session-1', 1), 'ok', 'first observed envelope sets the baseline');
  assert.equal(seqTracker.note('session-1', 2), 'ok', 'in-order successor is not a gap');
  assert.equal(
    seqTracker.note('session-1', 5),
    'gap',
    'a live event after a skipped predecessor (seq 3/4 never delivered) must be flagged',
  );
  assert.equal(seqTracker.note('session-1', 6), 'ok', 'stream stays continuous after the gap');
  assert.equal(seqTracker.note('session-1', 6), 'duplicate', 'reconnect replay must not retrigger a resync');
  assert.equal(seqTracker.note('session-1', 4), 'duplicate', 'late replayed predecessors stay ignored');
  assert.equal(seqTracker.note('session-2', 9), 'ok', 'other sessions track an independent baseline');
  seqTracker.rebase('session-2', 12);
  assert.equal(seqTracker.note('session-2', 13), 'ok', 'snapshot rebase advances the baseline without a gap');
  seqTracker.rebase('session-1', 2);
  assert.equal(seqTracker.note('session-1', 7), 'ok', 'rebase never regresses a live-advanced baseline');

  // A transient resync failure must not permanently disable healing: note()
  // advances its baseline before reporting 'gap', so later live envelopes
  // look continuous and never retrigger on their own. The scheduler retries
  // a failed resync with exponential backoff until an attempt succeeds or
  // the attempt budget is exhausted.
  {
    const timers = [];
    const useFakeTimers = () => ({
      setTimeout: (fn, delay) => {
        timers.push({ fn, delay });
        return timers.length;
      },
      clearTimeout: (id) => {
        const pending = timers[id - 1];
        if (pending) pending.fn = null;
      },
    });
    const attemptLog = [];
    const retryLog = [];
    const giveUpLog = [];
    const makeScheduler = attempts => createAcpGapResyncScheduler(
      async sessionId => {
        attemptLog.push(sessionId);
        if (attemptLog.length < attempts) throw new Error('transient network failure');
      },
      {
        maxAttempts: 5,
        baseDelayMs: 800,
        maxDelayMs: 3200,
        onRetry: (sessionId, attempt, error) => retryLog.push([sessionId, attempt, error.message]),
        onGiveUp: (sessionId, attempt, error) => giveUpLog.push([sessionId, attempt, error.message]),
        ...useFakeTimers(),
      },
    );
    const fireNext = () => {
      const pending = timers.find(entry => entry.fn);
      assert.ok(pending, 'a timer must be pending when the scheduler expects to fire');
      const fn = pending.fn;
      pending.fn = null;
      fn();
      return Promise.resolve();
    };
    const fireLatest = () => {
      const pending = timers.filter(entry => entry.fn).pop();
      assert.ok(pending, 'a timer must be pending when the scheduler expects to fire');
      const fn = pending.fn;
      pending.fn = null;
      fn();
      return Promise.resolve();
    };

    // Heal on the second attempt: the first resync fails, the retry lands.
    const healing = makeScheduler(2);
    healing.schedule('session-1');
    assert.equal(timers[0].delay, 800, 'the first attempt is debounced by the base delay');
    await fireNext();
    assert.deepEqual(attemptLog, ['session-1'], 'the debounced timer fires one resync attempt');
    await Promise.resolve();
    assert.deepEqual(retryLog, [['session-1', 1, 'transient network failure']],
      'a failed attempt schedules a backoff retry instead of giving up');
    const backoff = timers.find(entry => entry.fn);
    assert.equal(backoff.delay, 1600, 'the retry delay doubles after the first failure');
    await fireNext();
    await Promise.resolve();
    assert.deepEqual(attemptLog, ['session-1', 'session-1'],
      'the retry attempt runs and succeeds, healing the gap');
    assert.deepEqual(giveUpLog, [], 'no give-up once an attempt succeeds');

    // Exhaust the budget: five consecutive failures stop rescheduling, and a
    // later gap report starts a fresh cycle with the base delay again.
    const givingUp = makeScheduler(Infinity);
    givingUp.schedule('session-2');
    const delays = [];
    for (let i = 0; i < 5; i += 1) {
      const pending = timers.find(entry => entry.fn);
      assert.ok(pending, `attempt ${i + 1} must have a pending timer`);
      delays.push(pending.delay);
      await fireNext();
      await Promise.resolve();
      await Promise.resolve();
    }
    assert.deepEqual(delays, [800, 1600, 3200, 3200, 3200],
      'backoff doubles per failure and is capped at maxDelayMs');
    assert.equal(attemptLog.length, 7, 'five failing attempts plus the two healing attempts above');
    assert.deepEqual(giveUpLog, [['session-2', 5, 'transient network failure']],
      'the scheduler gives up only after the attempt budget is exhausted');
    assert.ok(!timers.some(entry => entry.fn), 'no timer remains after giving up');
    givingUp.schedule('session-2');
    const fresh = timers.find(entry => entry.fn);
    assert.equal(fresh.delay, 800, 'a fresh gap report after exhaustion restarts at the base delay');
    givingUp.cancel();

    // A burst of gap reports collapses into one attempt, and cancel() drops
    // the pending attempt entirely.
    const debounced = makeScheduler(Infinity);
    debounced.schedule('session-3');
    debounced.schedule('session-3');
    debounced.schedule('session-3');
    assert.equal(attemptLog.filter(id => id === 'session-3').length, 0, 'nothing fires before the debounce window');
    const liveTimers = () => timers.filter(entry => entry.fn);
    assert.equal(liveTimers().length, 1,
      'a burst of gap reports collapses into a single pending timer');
    fireLatest();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(attemptLog.filter(id => id === 'session-3').length, 1,
      'the collapsed timer fires a single resync attempt');
    debounced.schedule('session-3');
    assert.equal(liveTimers().length, 1, 'a rescheduled attempt is pending');
    debounced.cancel();
    assert.equal(liveTimers().length, 0, 'cancel() drops the pending attempt');

    // A schedule() that supersedes an in-flight attempt must invalidate it: a
    // late rejection of the old attempt must neither cancel the superseding
    // pending repair nor schedule a retry of its own, and the new session's
    // gap still heals when its attempt runs.
    {
      const supersedeAttempts = [];
      const supersedeRetries = [];
      const supersedeGiveUps = [];
      let rejectInFlight = null;
      const superseded = createAcpGapResyncScheduler(
        sessionId => {
          supersedeAttempts.push(sessionId);
          return new Promise((resolve, reject) => { rejectInFlight = reject; });
        },
        {
          maxAttempts: 5,
          baseDelayMs: 800,
          maxDelayMs: 3200,
          onRetry: (sessionId, attempt, error) => supersedeRetries.push([sessionId, attempt, error.message]),
          onGiveUp: (sessionId, attempt, error) => supersedeGiveUps.push([sessionId, attempt, error.message]),
          ...useFakeTimers(),
        },
      );
      superseded.schedule('session-a');
      fireLatest();
      await Promise.resolve();
      assert.deepEqual(supersedeAttempts, ['session-a'], 'the first attempt is in flight');
      superseded.schedule('session-b');
      assert.equal(liveTimers().length, 1, 'the superseding schedule installs its own pending attempt');
      rejectInFlight(new Error('transient network failure'));
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(liveTimers().length, 1,
        'a stale in-flight rejection must not cancel the superseding attempt');
      assert.deepEqual(supersedeRetries, [],
        'a stale in-flight rejection must not schedule a retry for the old session');
      assert.deepEqual(supersedeGiveUps, [],
        'a stale in-flight rejection must not report a give-up');
      fireLatest();
      await Promise.resolve();
      assert.deepEqual(supersedeAttempts, ['session-a', 'session-b'],
        'the superseding attempt still runs and heals its own gap');
    }

    // cancel() while an attempt is in flight must invalidate it: a late
    // rejection must not schedule a retry after the unmount cleanup ran.
    {
      const cancelRetries = [];
      const cancelGiveUps = [];
      let rejectInFlight = null;
      const cancelled = createAcpGapResyncScheduler(
        () => new Promise((resolve, reject) => { rejectInFlight = reject; }),
        {
          maxAttempts: 5,
          baseDelayMs: 800,
          maxDelayMs: 3200,
          onRetry: (sessionId, attempt, error) => cancelRetries.push([sessionId, attempt, error.message]),
          onGiveUp: (sessionId, attempt, error) => cancelGiveUps.push([sessionId, attempt, error.message]),
          ...useFakeTimers(),
        },
      );
      cancelled.schedule('session-c');
      fireLatest();
      await Promise.resolve();
      cancelled.cancel();
      rejectInFlight(new Error('transient network failure'));
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(liveTimers().length, 0,
        'a rejection landing after cancel() must not schedule a retry');
      assert.deepEqual(cancelRetries, [], 'no retry is reported after cancel()');
      assert.deepEqual(cancelGiveUps, [], 'no give-up is reported after cancel()');
    }
  }

  const liveAfterSnapshot = event(14, 'agent_message_chunk', {
    update: { content: { type: 'text', text: '重连期间到达' } },
  });
  const otherSessionEvent = { ...event(99, 'turn_started', {}, 'other'), sessionId: 'session-2' };
  assert.deepEqual(
    mergeAcpTimelineSnapshot(events.slice(0, 2), [otherSessionEvent, liveAfterSnapshot], 'session-1')
      .map(item => item.seq),
    [1, 2, 14],
    'a paged snapshot must merge live events without retaining another Session',
  );

  const controls = resolveAcpSessionControls({
    models: [{ id: 'legacy-model' }],
    modes: { currentModeId: 'agent-full-access', availableModes: [{ id: 'agent-full-access' }] },
    config_options: [
      { id: 'model', type: 'select', currentValue: 'gpt-5.6-sol', options: [] },
      { id: 'mode', type: 'select', currentValue: 'agent', options: [] },
      { id: 'collaboration_mode', type: 'select', currentValue: 'default', options: [] },
    ],
  });
  assert.deepEqual(controls.fallbackModels, [], 'config model must replace the legacy model selector');
  assert.equal(controls.fallbackModes, null, 'config mode must replace the legacy mode selector');
  assert.equal(controls.effectiveMode, 'agent', 'config mode must be the canonical observed mode');
  assert.deepEqual(
    controls.configOptions.map(option => option.id),
    ['model', 'mode', 'collaboration_mode'],
    'collaboration remains a separate control',
  );

  const legacyControls = resolveAcpSessionControls({
    models: [{ id: 'legacy-model' }],
    modes: { currentModeId: 'read-only', availableModes: [{ id: 'read-only' }] },
  });
  assert.equal(legacyControls.fallbackModels.length, 1);
  assert.equal(legacyControls.fallbackModes.currentModeId, 'read-only');
  assert.equal(legacyControls.effectiveMode, 'read-only');

  const chatView = readFileSync(path.join(root, 'src', 'features', 'chat', 'ChatView.jsx'), 'utf8');
  assert.ok(!chatView.includes('ComposerAgentSelector'), 'DeepSeek composer must not expose backend switching');
  assert.ok(!chatView.includes('sessionAgentBackend'), 'DeepSeek ChatView must not branch on Codex state');

  const main = readFileSync(path.join(root, 'src', 'app', 'main.jsx'), 'utf8');
  const detachedShell = readFileSync(path.join(root, 'src', 'app', 'DetachedShell.jsx'), 'utf8');
  const lazyCodexView = readFileSync(
    path.join(root, 'src', 'features', 'codex', 'LazyCodexAcpView.jsx'),
    'utf8',
  );
  const i18n = ['zh', 'en', 'ja'].map((l) => readFileSync(path.join(root, 'src', 'shared', 'i18n', `${l}.js`), 'utf8')).join('\n'); // 拆分后三语在 i18n/ 目录
  const sessionListPipeline = readFileSync(path.join(root, 'src', 'shared', 'session-list-pipeline.js'), 'utf8');
  const navigationComponents = readFileSync(path.join(root, 'src', 'components', 'layout', 'NavigationComponents.jsx'), 'utf8');
  assert.ok(main.includes("currentView === 'codex'"));
  assert.ok(
    main.includes("from '../features/codex/LazyCodexAcpView.jsx'") && main.includes('<CodexAcpView'),
    'the main window must render the codex view through the LazyCodexAcpView wrapper (retryable error boundary)',
  );
  assert.doesNotMatch(
    main,
    /VIEW_LOADERS\.codex\(\)\.then/,
    'the main window must not bypass the wrapper with a direct lazy import of CodexAcpView',
  );
  assert.match(
    lazyCodexView,
    /import\('\.\/CodexAcpView\.jsx'\)/,
    'the ACP workspace must stay out of the initial WebUI bundle',
  );
  assert.match(
    lazyCodexView,
    /extends React\.Component[\s\S]*?getDerivedStateFromError[\s\S]*?componentDidCatch/,
    'the lazy ACP workspace must sit behind an error boundary that logs failures',
  );
  assert.ok(
    detachedShell.includes("../features/codex/LazyCodexAcpView.jsx")
      && !detachedShell.includes("from '../features/codex/CodexAcpView.jsx'"),
    'detached windows must not restore a static import of the lazy ACP workspace',
  );
  assert.match(
    lazyCodexView,
    /<Suspense fallback=\{\([\s\S]*?t\.uiCodex\.viewLoading[\s\S]*?<Workspace/,
    'the lazy ACP workspace must render a dedicated loading state',
  );
  assert.ok(main.includes('codexAcpSupported &&'), 'Codex entry must stay platform capability-gated');
  assert.ok(main.includes(".concat(codexHistory)") || main.includes("...codexHistory,"),
    'Codex sessions must share the global recent-session list');
  assert.ok(main.includes("taskKind: 'codex'") && main.includes("testId: 'codex-sidebar-item'"),
    'global sessions must visually identify Codex records');
  assert.ok(main.includes("useState('pinned_first')"),
    'pinned sessions float first by default; unpinned work and code sessions still mix by recent update time');
  assert.match(
    main,
    /if \(type === 'turn_started'\) \{[\s\S]*?refreshCodexSessions\(\)\.catch\(\(\) => \{\}\);[\s\S]*?\} else if \(type === 'turn_completed'\)/,
    'an accepted ACP turn must refresh the shared recent-session list while it is still running',
  );
  assert.ok(main.includes("{ id: 'code', label: t.sidebarTaskFilterCodeSessions }")
    && sessionListPipeline.includes("if (tabId === 'code') return sessions.filter((chat) => chat.taskKind === 'codex');")
    && main.includes('filterSessionsByTab(allSidebarTasks, taskListFilter)')
    && i18n.includes("sidebarTaskFilterCodeSessions: '代码会话'")
    && i18n.includes("sidebarTaskFilterCodeSessions: 'Code sessions'")
    && i18n.includes("sidebarTaskFilterCodeSessions: 'コードセッション'")
    && main.includes("{t.sidebarTaskFilterCode}")
    && i18n.includes("sidebarTaskFilterCode: '项目'")
    && i18n.includes("sidebarTaskFilterCode: 'Projects'")
    && i18n.includes("sidebarTaskFilterCode: 'プロジェクト'"),
  'the code-only filter keeps the Code sessions label and the taskKind filter in every '
    + 'supported locale, while the second pill carries the project-view label '
    + '(项目/Projects/プロジェクト): Codex sessions plus workspace-bound work sessions');
  assert.ok(main.includes('leadingIcon: <PinvouLogo')
    && main.includes('<AcpAgentLogo agentId={session.agent_id} className="h-[18px] w-[18px]"')
    && main.includes('<Clock size={18} />'),
  'work, Codex, and scheduled sessions must expose equally sized type icons');
  assert.ok(navigationComponents.includes('group flex h-8 items-center')
    && navigationComponents.includes('flex h-5 w-5 shrink-0 items-center justify-center'),
  'all recent-session rows and their icon canvases must keep a consistent size');
  // Rows are single-line: no per-item subtitle rendering anywhere, and no
  // producer feeds one — the code-session folder annotation is gone (the
  // project-view group header carries it) and the scheduled status · time
  // string rides the right date slot instead of a second line.
  assert.ok(!navigationComponents.includes('chat.subtitle')
    && !main.includes('subtitle: session.workspace_kind')
    && !main.includes("date: ''"),
  'sidebar rows must stay single-line: no subtitle rendering and no subtitle producers');
  assert.ok(main.includes('date: `${scheduledRunLabel(run.status)} · ${formatSessionDate(run.scheduledFor || run.createdAt, language)}`'),
  'scheduled runs must surface status · time through the right date slot');
  // The date slot is the only carrier of the scheduled 状态·时间 string since
  // #854 folded the subtitle into it — and the old subtitle had no narrow
  // -viewport gate, so max-sm-hiding this slot made run status and time
  // undiscoverable on touch (no hover to swap the buttons back out). The
  // slot stays visible everywhere, truncates under a width cap so it cannot
  // crowd the title out of the 32px row, and the desktop hover swap to the
  // pin/more buttons is unchanged.
  assert.ok(navigationComponents.includes('text-[11px] mr-4 min-w-0 max-w-[45%] truncate opacity-60')
    && !navigationComponents.includes('whitespace-nowrap group-hover:hidden group-focus-within:hidden max-sm:hidden')
    && navigationComponents.includes('group-hover:hidden group-focus-within:hidden'),
  'the date slot must stay visible on narrow viewports, truncate under a width cap, and keep the hover swap');
  // Scoped negative (review follow-up): the exact-tail check above misses a
  // partial re-add of max-sm:hidden elsewhere in the class string. Pin the
  // slot span itself — whatever carries the width cap must never carry the
  // narrow-hidden gate, because run status · time rides this slot.
  {
    const slotMatch = navigationComponents.match(/className="[^"]*max-w-\[45%\][^"]*"/);
    assert.ok(slotMatch, 'the date slot span must stay identifiable by its width cap');
    assert.ok(
      !slotMatch[0].includes('max-sm:hidden'),
      'the date slot span must not be narrow-hidden (run status · time rides it)',
    );
  }
  assert.ok(!main.includes("w-[280px] bg-[#1E1F20]")
    && main.includes("activeTheme === 'light'")
    && main.includes("? 'bg-[#F0F4F9]'")
    && main.includes(": (isSidebarOpen ? 'bg-[#1E1F20]' : 'bg-[#131314]')"),
  'the sidebar must choose one theme background instead of emitting conflicting light and dark classes');
  assert.ok(!/<NavItem[\s\S]{0,180}label="Codex"/.test(main),
    'Codex must not occupy a standalone primary-navigation tab');

  const chatCommands = readFileSync(path.join(root, 'src-tauri', 'src', 'app', 'commands', 'chat.rs'), 'utf8');
  const codexCommands = readFileSync(path.join(root, 'src-tauri', 'src', 'app', 'commands', 'codex.rs'), 'utf8');
  assert.ok(chatCommands.includes('ACP 代码会话必须通过独立代码页面发送'));
  assert.ok(codexCommands.includes('pub async fn codex_acp_prompt'));
  assert.ok(codexCommands.includes('pub async fn set_codex_acp_mode'));
  assert.ok(codexCommands.includes('pub async fn get_codex_acp_pending_elicitations'));
  assert.ok(codexCommands.includes('pub async fn respond_codex_acp_elicitation'));
  assert.ok(codexCommands.includes('list_codex_acp_sessions'));
  assert.ok(codexCommands.includes('workspace_path: Option<String>'), 'Codex creation must accept an explicit project directory');
  assert.ok(codexCommands.includes('agent_id: Option<String>')
    && codexCommands.includes('let bind_session_id')
    && codexCommands.indexOf('let bind_session_id')
      < codexCommands.search(/set_acp_workspace\(\s*&bind_session_id,\s*backend,/),
  'code-session creation must bind the selected ACP Agent for the lifetime of the session '
    + '(the binding now joins on a blocking worker; pin the moved id chain by ordering — '
    + "indexOf('let bind_session_id') must precede its set_acp_workspace(&bind_session_id, backend, use)");
  assert.ok(codexCommands.includes('or(Some("pinvou"))'),
    'code-session creation without an explicit agent must default to the built-in Pinwu backend');
  assert.ok(codexCommands.includes('pub async fn login_acp_agent')
    && codexCommands.includes('pub fn open_acp_agent_login_url')
    && codexCommands.includes('pub async fn submit_acp_agent_login_code'),
  'all ACP Agents must expose the hosted login flow, including Claude authorization-code input');
  assert.ok(codexCommands.includes('validate_codex_project_workspace'), 'project workspace must be validated before session creation');

  const runtime = readFileSync(path.join(root, 'src-tauri', 'src', 'features', 'codex_acp', 'mod.rs'), 'utf8');
  // Wave 2 把登录态探测拆到 login.rs、Kimi 内省拆到 introspect.rs；auth/login 相关
  // 断言需读对应子模块。
  const loginMod = readFileSync(path.join(root, 'src-tauri', 'src', 'features', 'codex_acp', 'login.rs'), 'utf8');
  const introspectMod = readFileSync(path.join(root, 'src-tauri', 'src', 'features', 'codex_acp', 'introspect.rs'), 'utf8');
  const operationGate = readFileSync(path.join(root, 'src-tauri', 'src', 'features', 'codex_acp', 'operation_gate.rs'), 'utf8');
  // PR #339 round 9 folds the activity persistence into `admit_prompt_turn`
  // (operation_gate.rs) so a touch failure cannot leak a registered timing
  // turn; the touch itself still runs inside `AcpPool::send_message`, before
  // the timing registration and the spawned prompt task.
  assert.ok(/self\.session_store\s+\.touch_activity\(session_id\)/.test(runtime)
    && /admit_prompt_turn\(&runtime\.busy, &runtime\.configuring, session_id, \|\|/s.test(runtime)
    && operationGate.includes('fn admit_prompt_turn')
    && /if let Err\(error\) = touch_activity\(\) \{\s*busy\.store\(false, Ordering::Release\);/s.test(operationGate)
    && /touch_activity\(\)[\s\S]*timing::start_turn\(session_id\)/.test(operationGate),
    'an accepted ACP turn must persist the session activity timestamp before it starts');
  assert.ok(runtime.includes('interrupt_orphaned_turns("application_restarted")')
    && runtime.includes('cancel_without_active_prompt')
    && runtime.includes('runtime.busy.load(Ordering::Acquire)'),
  'app restart and stale stop must close orphaned ACP turns without cancelling an idle runtime');
  // session/load is bounded by ACP_SESSION_LOAD_TIMEOUT: the load await sits
  // inside tokio::time::timeout. Pinned with a whitespace- and comma-tolerant
  // regex: trailing commas are tolerated after every argument and after both
  // closing parens, so every rustfmt reflow shape matches — one-arg-per-line
  // inside `new`, the whole call on one line, and `send_request`'s argument
  // broken onto its own line with a trailing comma (r5 review; the string-
  // includes pin this replaces was layout-shaped and desynced from the code
  // it guards when the load-session block got reflowed onto one line as part
  // of commit e92afbb39f's ~114-line reflow of this file, turning this suite
  // red with no behavior change on the Rust side).
  assert.ok(
    /tokio::time::timeout\(\s*ACP_SESSION_LOAD_TIMEOUT,\s*connection\s*\.send_request\(\s*LoadSessionRequest::new\(\s*saved_id\.clone\(\),?\s*workspace\.clone\(\),?\s*\),?\s*\)\s*\.block_task\(\)\s*,?\s*\)/.test(runtime),
    'the saved-session load await must stay wrapped in the ACP_SESSION_LOAD_TIMEOUT bound',
  );
  // The bound VALUES are part of the shipped contract (docs/multi-agent-acp.md
  // documents 120s/120s/30s); pin the literals so a silent 120→60 or 30→10
  // revert turns red — the wrap regex above pins the shape, not the numbers.
  assert.ok(
    /const ACP_SESSION_LOAD_TIMEOUT:\s*std::time::Duration\s*=\s*std::time::Duration::from_secs\(120\)/.test(runtime),
    'ACP session/load bound must stay at 120s',
  );
  assert.ok(
    /const ACP_SESSION_NEW_TIMEOUT:\s*std::time::Duration\s*=\s*std::time::Duration::from_secs\(120\)/.test(runtime),
    'ACP session/new bound must stay at 120s',
  );
  assert.ok(
    /const ACP_CONFIG_REQUEST_TIMEOUT:\s*std::time::Duration\s*=\s*std::time::Duration::from_secs\(30\)/.test(runtime),
    'ACP config/mode request bound must stay at 30s',
  );
  assert.ok(
    /NewSessionRequest::new\(\s*workspace\s*\)/.test(runtime),
    'a missing saved session must rebuild through session/new on the same workspace',
  );
  // The session/new and config/mode WRAPS join the load pin (r9 review):
  // removing either `tokio::time::timeout(...)` wrap compiles and leaves
  // every const-literal pin above green — the constants stay referenced by
  // their own timeout messages — so the wiring itself needs pins. Mutation
  // evidence: the session/new wrap was removed, the suite stayed green.
  assert.ok(
    /tokio::time::timeout\(\s*ACP_SESSION_NEW_TIMEOUT,\s*connection\s*\.send_request\(\s*NewSessionRequest::new\(\s*workspace\s*\),?\s*\)\s*\.block_task\(\)\s*,?\s*\)/.test(runtime),
    'the fresh session/new await must stay wrapped in the ACP_SESSION_NEW_TIMEOUT bound',
  );
  assert.ok(
    /tokio::time::timeout\(\s*ACP_CONFIG_REQUEST_TIMEOUT,\s*connection\s*\.send_request\(\s*SetSessionConfigOptionRequest::new\(/.test(runtime),
    'set_config_option must stay wrapped in the ACP_CONFIG_REQUEST_TIMEOUT bound',
  );
  assert.ok(
    /tokio::time::timeout\(\s*ACP_CONFIG_REQUEST_TIMEOUT,\s*connection\s*\.send_request\(\s*SetSessionModeRequest::new\(/.test(runtime),
    'set_mode must stay wrapped in the ACP_CONFIG_REQUEST_TIMEOUT bound',
  );
  assert.ok(runtime.includes('会话绑定的项目目录已不可用'), 'missing projects must not silently fall back');
  assert.ok(runtime.includes('apply_saved_mode('), 'saved Full Access mode must be restored after new/load');
  // 合并后（D4 4010：A 重构替代 B 的 cancel_runtime_pending_cards 抽取），
  // account switching（restart_agent_sessions）改为内联结算对：仍必须经由
  // REMOVED runtime 自己的 bridge 把 permissions 与 elicitations 两条取消路径
  // 都送到（cancelled 结果落 timeline），语义与 B 的 helper 转发一致。
  assert.ok(runtime.includes('cancel_pending_permissions_with_bridge(&session_id, Some(&runtime.bridge))')
    && runtime.includes('cancel_pending_elicitations_with_bridge(&session_id, Some(&runtime.bridge))')
    && runtime.includes('"outcome": "cancelled"'),
  'account switching must persist permission cancellation through the removed runtime bridge');
  assert.ok(runtime.includes('cancel_pending_elicitations_with_bridge(&session_id, Some(&runtime.bridge))')
    && runtime.includes('"action": "cancel"'),
  'account switching must persist elicitation cancellation through the removed runtime bridge');
  assert.ok(runtime.includes('AgentBackend::ClaudeAcp')
    && runtime.includes('AgentBackend::KimiAcp')
    && runtime.includes('command.arg("acp")')
    && runtime.includes('CLAUDE_ACP_PACKAGE'),
  'the shared ACP runtime must launch Claude through its adapter and Kimi through kimi acp');
  assert.ok(loginMod.includes('cli_status_success(claude, &["auth", "status"])')
    && introspectMod.includes('kimi_authenticated')
    && runtime.includes('run_agent_login')
    && loginMod.includes('capture_agent_login_output')
    && runtime.includes('submit_agent_login_code'),
  'ACP auth status and hosted login must be driven by the real Agent CLIs instead of credential-file existence alone');
  assert.ok(!runtime.includes('runtime.prompt(content, mode_id)'), 'prompt must not overwrite acknowledged config with local UI mode');

  const codexView = readFileSync(path.join(root, 'src', 'features', 'codex', 'CodexAcpView.jsx'), 'utf8');
  const runtimeNotices = readFileSync(path.join(root, 'src', 'features', 'codex', 'AcpRuntimeNotices.jsx'), 'utf8');
  const acpClient = readFileSync(path.join(root, 'src', 'features', 'codex', 'acpClient.js'), 'utf8');
  const runtimeNoticeState = readFileSync(
    path.join(root, 'src', 'features', 'codex', 'runtimeNoticeState.js'),
    'utf8',
  );
  const codexWorkspace = readFileSync(path.join(root, 'src', 'features', 'codex', 'CodexWorkspacePanel.jsx'), 'utf8');
  const auxChatPanelView = readFileSync(path.join(root, 'src', 'features', 'aux-chat', 'AuxChatPanel.jsx'), 'utf8');
  const runtimeStatus = readFileSync(path.join(root, 'src', 'features', 'codex', 'runtimeStatus.js'), 'utf8');
  const resizableSidePanel = readFileSync(path.join(root, 'src', 'components', 'layout', 'ResizableSidePanel.jsx'), 'utf8');
  const rightDock = readFileSync(path.join(root, 'src', 'components', 'layout', 'RightDock.jsx'), 'utf8');
  const homeModeSwitcher = readFileSync(path.join(root, 'src', 'features', 'conversation', 'HomeModeSwitcher.jsx'), 'utf8');
  const iosControls = readFileSync(path.join(root, 'src', 'components', 'IosControls.jsx'), 'utf8');
  const codexLogo = readFileSync(path.join(root, 'src', 'components', 'CodexLogo.jsx'), 'utf8');
  const monoLogo = readFileSync(path.join(root, 'src', 'components', 'MonoLogo.jsx'), 'utf8');
  const pinvouLogo = readFileSync(path.join(root, 'src', 'components', 'PinvouLogo.jsx'), 'utf8');
  const conversationView = readFileSync(path.join(root, 'src', 'features', 'conversation', 'ConversationTimeline.jsx'), 'utf8');
  const baseStyles = readFileSync(path.join(root, 'src', 'styles', 'base.css'), 'utf8');
  const boundedPermissionOptionClass = 'max-w-full min-w-0 whitespace-normal break-all';
  // The permission-card option wrapping contract is now carried solely by the shared timeline implementation.
  assert.ok(conversationView.includes(boundedPermissionOptionClass),
  'long ACP permission option labels must wrap inside the shared permission card');

  // The permission card's only implementation is ConversationTimeline (the legacy codex
  // PermissionCard was removed along with the old timeline); the i18n copy contract is pinned to the shared implementation.
  assert.ok(conversationView.includes('c.permissionRequest(')
    && conversationView.includes('c.protectedOperation')
    && conversationView.includes('c.allowOnce')
    && conversationView.includes('c.handled'),
  'the shared ACP permission card must use the zh/en/ja conversation copy');
  assert.ok(conversationView.includes('function runningToolLabel(item, copy)')
    && conversationView.includes("return copy.shellCommand;")
    && !conversationView.includes('runningItem.tool.name || runningItem.tool.title')
    && conversationView.includes('data-testid="conversation-tool-group-summary"')
    && conversationView.includes('min-w-0 flex-1 truncate'),
  'running tool groups must use bounded semantic labels instead of rendering raw command titles');
  const boundedLongTextClass = 'whitespace-pre-wrap break-words [overflow-wrap:anywhere]';
  // The long-text bounding contract is now carried solely by the shared timeline implementation (the legacy codex transcript component was removed).
  assert.ok(conversationView.includes(boundedLongTextClass)
    && conversationView.includes('max-h-80 max-w-full overflow-auto whitespace-pre'),
  'reasoning, plan, permission, and terminal content must stay within the shared timeline');
  assert.ok(codexView.includes("open_codex_workspace_resource")
    && conversationView.includes('onOpenResource={onOpenResource}')
    && codexWorkspace.includes("const loadedDirectories = ['', ...expanded]")
    && codexWorkspace.includes("document.visibilityState !== 'visible'")
    && codexWorkspace.includes("sessionId && tab === 'changes'"),
  'ACP workspace resources must open in the preview and event refreshes must reload expanded directories');
  assert.ok(codexView.includes('workspacePath'), 'selected project directory must reach the Tauri command');
  assert.ok(acpClient.includes("directory: true")
    && codexView.includes('pickAcpWorkspace'),
  'new code sessions must expose the platform-specific directory picker');
  assert.ok(codexView.includes('const requestedWorkspaceHandle = draftWorkspaceHandle')
    && codexView.includes('workspaceHandle: requestedWorkspaceHandle')
    && acpClient.includes("invokeTauri('create_codex_acp_session', {")
    // Single-entry picker: the desktop creation payload also carries the
    // keychain snapshot and project ownership (§6/§9.3).
    && acpClient.includes('workspaceRoots: workspaceRoots && workspaceRoots.length ? workspaceRoots : null')
    && acpClient.includes('projectId: projectId || null')
    && acpClient.includes("invokeRequiredWebCommand('web_access_create_codex_acp_session'"),
  'selected project directories must use native paths on desktop and opaque grants on Web');
  assert.ok(!codexView.includes('data-testid="acp-agent-selector"')
    && codexView.includes('onCodeAgentChange={selectDraftAgent}')
    && codexView.includes('const requestedAgentId = draftAgentId')
    && codexView.includes('agentId: requestedAgentId')
    && runtimeStatus.includes('listAcpAgents()'),
  'the top code tabs must be the only Agent selector and bind the selected Agent on first send');
  assert.ok(codexView.includes("const AGENT_SELECTION_KEY = 'pinvou_codex_agent_selection'")
    && codexView.includes("if (isWeb) return saved && saved !== 'pinvou' ? saved : 'codex'")
    && codexView.includes('useState(initialDraftAgentSelection)')
    && codexView.includes('saveAgentSelection(agentId)'),
  'desktop drafts must keep the native default while Web clamps the default to an ACP agent');
  assert.ok(codexView.includes("invoke('login_acp_agent'")
    && codexView.includes("invoke('open_acp_agent_login_url'")
    && codexView.includes("invoke('submit_acp_agent_login_code'")
    && runtimeNotices.includes('status.login_code')
    && runtimeNotices.includes('status.login_input_required')
    && !runtimeNotices.includes("status.agent_id === 'claude'")
    // 合并后（D2 4728：CodexAcpView 采纳 A 的 304+190 行加固）composerSendBlockers
    // 聚合对象被内联门槛替代：canSend 的未认证返回 false 与 send() 的
    // loginRequiredBeforeSend 报错分支承担同一拦截语义。
    && codexView.includes('if (!isNativeAgent && !activeStatus?.authenticated) return false;')
    && codexView.includes('if (!isNativeAgent && !activeStatus?.authenticated) {')
    && codexView.includes('isAcpAuthenticationFailure(latest)'),
  'the code page must host browser/device-code login, block unauthenticated prompts, and refresh after token expiry');
  assert.ok(codexView.includes('codexCopy.temporarySession'), 'temporary sessions must remain an explicit choice');
  assert.ok(codexView.includes('DRAFT_ATTACHMENT_KEY')
    && codexView.includes('const created = await createSession({')
    && codexView.includes('workspacePath: requestedWorkspacePath')
    && codexView.includes('workspaceHandle: requestedWorkspaceHandle'),
  'the code home must keep a temporary draft and create its Codex session only on first send');
  assert.ok(!codexView.includes('createSession(null)'),
  'the native (pinvou) first-send path must also forward the selected draft workspace');
  assert.ok(codexView.includes('!activeId && (')
    && codexView.includes('data-testid="codex-workspace-selector"')
    && codexView.includes('codexCopy.recentProjects'),
  'only the draft composer must expose temporary, directory picker, and recent-project choices');
  assert.ok(codexView.includes('data-testid="codex-workspace-unavailable"')
    && codexView.includes('codexCopy.projectMissing')
    && codexView.includes('data-testid="codex-recreate-session"')
    && codexView.includes('recreateUnavailableWorkspaceSession')
    && codexView.includes('beginDraft(null)')
    && codexView.includes('setWorkspaceMenuOpen(true)'),
  'missing project sessions must keep their history and offer a link into the existing new-session workspace menu');
  const composerFooterIndex = codexView.indexOf('data-testid="codex-composer-footer"');
  const workspaceSelectorIndex = codexView.indexOf('data-testid="codex-workspace-selector"');
  const attachmentButtonIndex = codexView.indexOf('title={codexCopy.addAttachment}', composerFooterIndex);
  assert.ok(composerFooterIndex >= 0
    && workspaceSelectorIndex > composerFooterIndex
    && attachmentButtonIndex > workspaceSelectorIndex,
  'the draft workspace selector must live in the composer footer before the attachment control');
  const accountTriggerIndex = codexView.indexOf('data-testid="acp-account-menu-trigger"');
  const composerConfigsIndex = codexView.indexOf('data-testid="codex-composer-configs"');
  assert.ok(accountTriggerIndex > composerFooterIndex
    && composerConfigsIndex > accountTriggerIndex,
  'Codex session controls must live in the composer footer right of the connection status');
  assert.ok(codexView.includes('composerControlsVisible && !isNativeAgent && (')
    && codexView.includes('data-testid="codex-composer-configs"')
    && !codexView.includes('创建后同步'),
  'Codex controls must render from the session report or, in draft, the cached agent snapshot');
  const draftControlsModule = readFileSync(
    path.join(root, 'src', 'features', 'codex', 'acp-draft-controls.js'),
    'utf8'
  );
  assert.ok(draftControlsModule.includes('pinvou_codex_draft_controls')
    && codexView.includes('acp-draft-controls.js')
    && codexView.includes('resolveAcpSessionControls(sessionControlsInfo || draftControlsInfo)')
    && codexView.includes('stageDraftConfigSelection')
    && /applyDraftConfigSelections\(\s*targetId,\s*created\.info,\s*draftConfigAtSend,/.test(codexView),
  'the draft composer must prefill model, mode and config controls from the agent cache and apply staged choices on first send');
  assert.ok(codexView.includes('function CodexComposerConfigSelect')
    && codexView.includes('data-testid={testId || `codex-config-${id}`}')
    && codexView.includes('<ComposerPopover')
    && codexView.includes('focus-within:ring-2 focus-within:ring-[#007AFF]/10'),
  'Codex session controls must use the unified visual selector with the app-styled ComposerPopover menu');
  assert.ok(!codexView.includes('<aside'),
    'Codex must use the app-wide session sidebar instead of rendering a second sidebar');
  assert.ok(homeModeSwitcher.includes("labelKey: 'work'") && homeModeSwitcher.includes("labelKey: 'code'")
    && homeModeSwitcher.includes("selectedAgentId || 'codex'"),
  'the home composer must expose Work/Code modes and the current Codex code agent');
  assert.ok(homeModeSwitcher.includes("key: 'work'") && homeModeSwitcher.includes("key: 'code'")
    && homeModeSwitcher.includes("testId: 'home-mode-work'")
    && homeModeSwitcher.includes("testId: 'home-mode-code'")
    && !homeModeSwitcher.includes("key: 'design'")
    && !homeModeSwitcher.includes('HOME_DESIGN_MODE_ENABLED'),
  'the home mode entry must keep only Work/Code segments after the design lane merged into work');
  assert.ok(homeModeSwitcher.includes('function normalizeCodeAgents(codeAgents, selectedAgentId)')
    && homeModeSwitcher.includes("agent?.agent_id || agent?.id")
    && homeModeSwitcher.includes("agent?.agent_name || agent?.display_name || agent?.name")
    && homeModeSwitcher.includes('onCodeAgentChange ? codeAgents : undefined')
    && codexView.includes('codeAgents={agents}')
    && !homeModeSwitcher.includes('CODE_AGENT_OPTIONS'),
  'the code home must derive its ACP Agent selector from the target desktop inventory without a frontend whitelist');
  assert.ok(homeModeSwitcher.includes('prominent')
    && iosControls.includes('if (compact)')
    && iosControls.includes("const heightClass = prominent ? 'h-10' : 'h-9'")
    && iosControls.includes('transition-transform duration-200 ease-out'),
  'the home mode switcher must keep the PR #16 sliding segmented-control treatment');
  assert.ok(main.includes('function handleSwitchHomeMode(mode)')
    && main.includes("mode === 'code' && codexAcpSupported")
    && main.includes('setCodexDraftEpoch(value => value + 1)')
    && main.includes("setCurrentView('codex')"),
  'selecting Codex must continue to enter the existing Codex draft page');
  const acpAgentLogo = readFileSync(path.join(root, 'src', 'features', 'codex', 'AcpAgentLogo.jsx'), 'utf8');
  // Contract (updated after the design lane merged into work): the Work
  // entry returns to ChatView work mode; switching back from the code page
  // keeps the original work session (no forced createNewSession — that
  // would create a new plain session and clobber the user's chosen Plan
  // with Yolo); a new session is created only in the draft state.
  assert.match(main,
    /else if \(mode === 'work'\) \{[\s\S]*?savePinvouModeState\(\{ mode: 'work' \}[^;]*;[\s\S]*?createNewSession\(\);[\s\S]*?setCurrentView\('chat'\)/,
    'selecting Work from the shared mode entry must return to ChatView work mode');
  assert.ok(
    main.includes("if (bridge.available && !bs?.activeSessionId) bridge.sessions.createNewSession();"),
    'switching back from code to work keeps the original work session; only the draft state creates a new one (null-safe against an unavailable bridge)');
  assert.ok(
    main.includes("createPinvouModeScopeKey(bs.activeSessionId)"),
    'the pinvou mode is saved under the session scope when switching back to work so ChatView can read it after mounting');
  assert.ok(codexLogo.includes("brand-icons/openai.svg")
    && acpAgentLogo.includes('<CodexLogo')
    && acpAgentLogo.includes("brand-icons/claude.png")
    && acpAgentLogo.includes("alt={title || 'Claude Code'}")
    && acpAgentLogo.includes("brand-icons/kimi-code.png")
    && acpAgentLogo.includes("alt={title || 'Kimi'}")
    && main.includes('<AcpAgentLogo')
    && codexView.includes('<AcpAgentLogo'),
  'ACP sessions must keep the Codex mark and expose distinct Claude/Kimi identities');
  // Mode-distinct Pinvou identity: work lanes keep the blue brand mark
  // (PinvouLogo), while the code-mode pinvou agent renders the same PNG as a
  // monochrome bg-current mask (black in light theme, white in dark) — the
  // same trick CodexLogo uses — so the two modes stay distinguishable.
  assert.ok(acpAgentLogo.includes('PinvouMonoLogo')
    && acpAgentLogo.includes("resolveAppAssetUrl('assets/brand/brand-blue.png')")
    && monoLogo.includes('bg-current')
    && !acpAgentLogo.includes('<PinvouLogo'),
  'the code-mode pinvou agent must use the monochrome brand mask instead of the blue work-mode PinvouLogo');
  assert.ok(pinvouLogo.includes("resolveAppAssetUrl('assets/brand/brand-blue.png')")
    && chatView.includes('assistantAvatar={(')
    && chatView.includes('<PinvouLogo className="h-5 w-5" title={chatViewCopy.agentName}')
    && codexView.includes('<AcpAgentLogo agentId={activeAgentId} className="h-5 w-5"'),
  'assistant avatars must use the Pinvou and selected ACP Agent identity marks');
  // Copy fallback has been consolidated into dict.zh.uiConversation (ConversationTimeline references
  // it via copy keys); assert that the key is consumed in the timeline and the zh entry exists.
  const conversationZhDict = readFileSync(path.join(root, 'src', 'shared', 'i18n', 'zh.js'), 'utf8');
  assert.ok(conversationView.includes('c.thinking') && conversationZhDict.includes("thinking:'思考中'"),
    'running reasoning must expose a timer label');
  assert.ok(conversationView.includes('c.executionSteps') && conversationZhDict.includes("executionSteps:'执行步骤'"),
    'tool items must use a compact presentation group');
  assert.ok(!codexView.includes("useState(state === 'failed')"),
    'failed operation details must stay collapsed until the user opens them');
  assert.ok(!codexView.includes('useState(running || failed)'),
    'operation groups must not expand automatically for running or failed items');
  assert.ok(!codexView.includes("if (state === 'running') setOpen(true)"),
    'running operation details must not interrupt the conversation by auto-expanding');
  assert.ok(!codexView.includes('if (running) setOpen(true)'),
    'running operation groups must remain compact by default');
  assert.ok(runtimeNoticeState.includes("HTTP\\s*402")
    && runtimeNoticeState.includes("kind = 'entitlement'")
    && runtimeNotices.includes('data-testid="acp-service-failure"'),
  'membership HTTP 402 failures must become a recoverable service card instead of a bare error');
  assert.ok(codexView.includes("invoke('switch_acp_agent_account'")
    && codexView.includes('data-testid="acp-account-menu-trigger"')
    && codexView.includes('data-testid="acp-account-menu"')
    && codexView.includes('switchAccountAffectsSessions'),
  'every ACP Agent must expose an account menu and a force account-switch action');
  assert.ok(codexView.includes('const transition = transitionConversationScrollState({')
    && codexView.includes('autoScrollRef.current = transition.following')
    && codexView.includes('if (autoScrollRef.current)')
    && codexView.includes('scrollConversationToBottom')
    && codexView.includes('codexCopy.latest')
    && codexView.includes('bottom-full')
    && !codexView.includes('bottom-[106px]'),
  'Codex streaming must pause auto-follow and place the return action above, not over, the composer');
  // Bottom following is wired through the shared useConversationBottomFollower
  // hook (its shrink/async-layout behavior is pinned by
  // conversation_scroll_follow.test.mjs); the codex view must consume it with
  // its own scroll/content refs.
  assert.ok(codexView.includes('useConversationBottomFollower({')
    && codexView.includes('scrollRef: scroller')
    && codexView.includes('contentRef: conversationContentRef'),
  'Codex streaming must retain bottom following across content shrink and asynchronous layout changes');
  assert.ok(!codexView.includes('<JsonBlock'), 'raw ACP JSON must not leak into normal command UI');
  assert.ok(codexView.includes('await submitAcpPrompt({')
    && codexView.includes('attachments: readyAttachments.map(attachment => attachment.result)')
    && codexView.includes('workspaceReferences')
    && acpClient.includes("invokeTauri('web_access_codex_acp_prompt'"),
  'Codex prompts must keep external attachments and workspace references as separate inputs');
  assert.ok(!codexView.includes('if (activeId && !sessionInfo)')
    && !codexView.includes('throw new Error(codexCopy.sessionSyncing)')
    && !codexView.includes('targetInfo')
    && !codexView.includes('(activeId && !sessionInfo) ||'),
  'Codex prompts must let the backend initialize or restore the ACP session instead of blocking forever on stale UI state');
  assert.ok(codexView.includes('<CodexWorkspacePanel')
    && codexView.includes('copy={t.uiCodexWorkspace}')
    && codexWorkspace.includes('copy.files')
    && codexWorkspace.includes('copy.changed'),
  'active Codex sessions must expose a right-side Files/Changes workspace panel');
  assert.ok(codexWorkspace.includes('<RightDockPanel')
    && codexWorkspace.includes('panelId="codex-workspace"')
    && rightDock.includes('storageKey="pinvou_right_dock_ratio"')
    && rightDock.includes("'pinvou_codex_workspace_ratio'")
    && rightDock.includes("'pinvou_codex_workspace_width'")
    && rightDock.includes('<ResizableSidePanel')
    && resizableSidePanel.includes('onPointerDown={startResize}')
    && resizableSidePanel.includes('onDoubleClick={resetRatio}')
    && resizableSidePanel.includes("document.body.style.cursor = 'col-resize'"),
  'the shared right dock must preserve persisted drag resizing and double-click reset for Codex workspace');
  const workspaceToggleBlock = codexView.slice(
    codexView.indexOf('const toggleWorkspacePanel'),
    codexView.indexOf('const closeWorkspacePanel'),
  );
  const subagentOpenBlock = codexView.slice(
    codexView.indexOf("const onOpen = (event) => {", codexView.indexOf("pinvou:open-subagent") - 800),
    codexView.indexOf("window.addEventListener('pinvou:open-subagent'"),
  );
  assert.ok(codexView.includes('{(activeSession || (!isWeb && draftWorkspacePath)) && (')
    && !codexView.includes('{!subagentPanel && (')
    && codexWorkspace.includes('visible={visible}')
    && codexWorkspace.includes('activationKey={activationKey}')
    && codexWorkspace.includes('onActiveChange={onActiveChange}')
    && codexView.includes('activationKey={workspaceDockActivation}')
    && codexView.includes('onActiveChange={setWorkspaceDockActive}')
    && !workspaceToggleBlock.includes('setSubagentPanel(null)')
    && !subagentOpenBlock.includes('setWorkspaceOpen(false)'),
  'Codex workspace and subagent panels must remain mounted independently and delegate visibility to Right Dock');
  assert.ok(codexView.includes('if (workspaceOpen && workspaceDockActive)')
    && codexView.includes('setWorkspaceDockActivation(value => value + 1)')
    && codexView.includes('[auxChatPanel, subagentPanel, workspaceDockActivation, workspaceOpen]'),
  'an already-open hidden workspace must reactivate without remounting and preserve conversation scroll');
  const openAuxChatStart = codexView.indexOf('const openAuxChatPanel');
  const openAuxChatEnd = codexView.indexOf('const closeAuxChatPanel');
  // Anchor-resolution guard (round-32 review minor 17, same vacuous-slice
  // class right_dock_occlusion_gate pins): a renamed anchor would make
  // indexOf return -1 and the slice run to near-EOF.
  assert.ok(
    openAuxChatStart >= 0 && openAuxChatEnd > openAuxChatStart,
    'open/close aux-chat anchors must resolve (a vacuous slice would pass on unrelated copies)',
  );
  const openAuxChatBlock = codexView.slice(openAuxChatStart, openAuxChatEnd);
  assert.ok(codexView.includes("import { AuxChatPanel } from '../aux-chat/AuxChatPanel.jsx';")
    && codexView.includes('{auxChatPanel && activeSession && isNativeAgent && bridge.available && bridge.auxChat && (')
    && !codexView.includes('{auxChatPanel && activeSession && (')
    && codexView.includes('activeSession && isNativeAgent && bridge.available && bridge.auxChat ? activeSession.id : null')
    && codexView.includes('activationKey={auxChatPanel.openTick}')
    && codexView.includes('onActiveChange={setAuxChatDockActive}')
    && openAuxChatBlock.includes('rememberScrollBeforeRightPanelChange()')
    && codexView.includes('auxChatPanel && auxChatDockActive')
    && auxChatPanelView.includes('panelId="aux-chat"')
    && auxChatPanelView.includes('onActiveChange={onActiveChange}'),
  'the code-mode aux chat must reuse the shared Right Dock panel, remember scroll on open, keep its entry highlight tied to real dock visibility, and gate the panel mount and the quote selection on isNativeAgent like the entry button (external-ACP tasks must never reach the aux session)');

  // The right-dock activate/hide fallback semantics exercised here are pinned
  // with strictly stronger assertions by side_panel_layout.test.mjs ("Right
  // Dock has one physical host..." covers the full snapshot and the hide
  // fallback; its occlusion test pins activate's auto-mount).
  assert.ok(codexWorkspace.includes('listAcpWorkspace({')
    && codexWorkspace.includes('previewAcpWorkspaceFile({')
    && codexWorkspace.includes('loadAcpWorkspaceChanges({')
    && codexWorkspace.includes('loadAcpWorkspaceDiff({'),
  'the workspace panel must use scoped file, preview, and read-only change commands');
  assert.ok(!codexWorkspace.includes('discard') && !codexWorkspace.includes('stage_codex'),
    'the first workspace panel must not expose destructive discard or staging actions');
  assert.ok(codexView.includes('function ElicitationCard'),
    'Codex request_user_input must have a first-class conversation item');
  assert.ok(codexView.includes('<QuestionChoiceCard'),
    'Codex and DeepSeek must share the same choice-card presentation');
  assert.ok(codexView.includes('loadAcpPendingElicitations(id)'),
    'pending Codex input requests must recover when a session is reopened');
  assert.ok(codexView.includes('respondAcpElicitation({ sessionId: targetId, elicitationId, action, content })'),
    'Codex input answers must be returned through the ACP request');
  assert.ok(conversationView.includes('className={`codex-markdown'), 'conversation Markdown must keep the isolated Codex style scope');
  assert.ok(codexView.includes('<ConversationTimeline') && codexView.includes('scrollElementRef={scroller}'),
    'Codex must render through the shared virtualizable timeline by default');
  assert.ok(codexView.includes('shouldVirtualizeConversationTurns(visibleTurns.length, scroller)'),
    'native scroll anchoring must stay enabled while the Codex timeline is in normal flow');
  assert.ok(codexView.includes('<LiveConversationActivityIndicator')
    && codexView.includes('turn={activeConversationTurn}')
    && conversationView.includes("if (!turn || turn.status !== 'running') return null"),
  'Codex must show the shared composer timer only while the active turn is running');
  assert.ok(codexView.includes('data-testid="acp-session-loading"')
    && codexView.includes('const [sessionLoading, setSessionLoading] = useState(false)')
    // 合并后（D2 4728 采纳 A 加固）：composerSendBlockers 聚合被内联的
    // sessionReady/sessionSyncing 派生与各发送门槛替代，语义一致。
    && codexView.includes('const sessionSyncing = Boolean(activeId && !sessionReady && sessionLoading);')
    && codexView.includes('if (activeId && !sessionReady) return false;')
    && codexView.includes('!sessionReady ||')
    // round-7 审 T-6:disabled 的 editPreview 前缀合取项原先由基础钉携带,
    // 重锚时被丢——去掉它,语音任务编辑预览期间发送按钮会重新可用。
    && codexView.includes('disabled={!!nativeVoice.editPreview || !sessionReady ||')
    && !codexView.includes('setError(codexCopy.sessionSyncing)')
    && !codexView.includes('throw new Error(codexCopy.sessionSyncing)'),
  'ACP session restoration must show a loading state and suppress sending without reporting a red error');
  assert.ok(codexView.includes('const activeStatus = status?.agent_id === activeAgentId ? status : null')
    && codexView.includes('status={activeStatus}')
    && runtimeStatus.includes('requestSeqRef.current[agentId] !== sequence')
    && runtimeStatus.includes('agentId !== activeAgentIdRef.current')
    && codexView.includes('[activeAgentId, activeStatus?.login_in_progress]'),
  'switching ACP sessions must never render or keep polling the previous Agent status');
  assert.ok(codexView.includes('<ConversationMarkdown')
    && codexView.includes('openAcpExternalUrl(url)'),
  'both unified and fallback Codex messages must route links through the host opener');
  assert.ok(baseStyles.includes('.codex-markdown ul { list-style:disc outside; }'),
    'Codex unordered lists must retain bullets after Tailwind preflight');
  assert.ok(baseStyles.includes('.codex-markdown ol { list-style:decimal outside; }'),
    'Codex ordered lists must retain numbering after Tailwind preflight');

  // 原生（品悟）车道底栏控件契约：仅 isNativeAgent 渲染、与工作/设计页共用同一套
  // 共享 composer 控件（ComposerModeChip / ComposerModelSelector / ComposerKbSelector，
  // 显式会话态驱动 props 绕开 bridge 聊天 active 绑定）、直调 per-session 命令、
  // 并带与 ChatView 同款的语音输入按钮（bridge.voice 写回 draft）。
  const composerControls = readFileSync(path.join(root, 'src', 'features', 'chat', 'composer-controls.jsx'), 'utf8');
  assert.ok(codexView.includes('data-testid="native-composer-controls"')
    && codexView.includes('{isNativeAgent && (')
    && codexView.includes('<ComposerModeChip')
    && codexView.includes('<ComposerModelSelector')
    && codexView.includes('<ComposerKbSelector')
    && codexView.includes('<ComposerToolMenu')
    && codexView.includes('multiAgentEnabled={nativeMultiAgentEnabled}')
    && codexView.includes('multiAgentAvailable={nativeMultiAgentAvailable}')
    && codexView.includes('onToggleMultiAgent={switchNativeMultiAgent}')
    && codexView.includes('triggerTestId="native-tools"')
    && codexView.includes('scope="code"')
    && codexView.includes('mountedId={nativeMountedId}')
    && codexView.includes('<VoiceComposerButton')
    && codexView.includes('testId="codex-voice-input"'),
  'the native lane must mount the shared composer controls (work lane style) plus the voice input button behind the native-agent gate');
  assert.ok(codexView.includes('renderToolItem={isNativeAgent')
    && !codexView.includes('renderToolItem={isNativeAgent && nativeMultiAgentEnabled')
    && codexView.includes('{subagentPanel && activeSession && isNativeAgent && (')
    && !codexView.includes('{subagentPanel && activeSession && isNativeAgent && nativeMultiAgentEnabled && (')
    && (codexView.includes("if (typeof window === 'undefined' || !isNativeAgent) return undefined;") || codexView.includes("if (typeof window === 'undefined' || !isNativeAgent) return;"))
    && codexView.includes('<SubagentTranscriptPanel')
    && codexView.includes("window.addEventListener('pinvou:open-subagent'")
    && codexView.includes('<ToolCard'),
  'the native lane must always expose factual delegated-agent cards and transcripts; product mode only controls the Pinvou roster and reminder');
  const interactionCommands = readFileSync(
    path.join(root, 'src-tauri', 'src', 'app', 'commands', 'interaction.rs'),
    'utf8',
  );
  assert.ok(interactionCommands.includes('multi_agent_available: pool.swarm_mode_available(&session_id)')
    && codexView.includes('multiAgentAvailable: Boolean(modeState && modeState.multi_agent_available)'),
  'the native multi-agent control must consume the backend SessionPolicy availability instead of a literal UI capability');
  // 语音输入生命周期契约：bridge.voice 的写回守卫只绑定聊天侧 activeSessionId，
  // 代码页卸载（切模式/视图）前必须取消进行中的录音/转写，否则识别结果可能写回
  // 已卸载组件（草稿态 null→null 时守卫放行并显示「已完成」但文本丢失）。
  assert.ok(codexView.includes('nativeVoiceInputRef = useRef(nativeVoiceInput)')
    && codexView.includes('bridge.voice.cancelVoiceInput()')
    && (codexView.includes("voice.status === 'requesting_permission'")
      || codexView.includes("'requesting_permission', 'recording', 'transcribing'")
      || codexView.includes('isVoiceActive(voice)')),
  'the code page must cancel an in-flight voice input before unmount so results cannot be written back to a detached composer');
  // 语音失败提示条须带 ChatView 同款「去依赖体检」入口（recognition_failed + 本地
  // ASR 可安装 + onGotoSettings 时渲染 voiceGotoDeps 按钮）。
  const voiceNoticeSource = readFileSync(path.join(root, 'src', 'features', 'voice-composer', 'VoiceNoticeBar.jsx'), 'utf8');
  assert.ok(codexView.includes("can('localModelSetup') && can('dependencyInstall')")
    && codexView.includes('<VoiceComposerStatus')
    && codexView.includes('canInstallLocalAsr={nativeVoiceCanInstallAsr}')
    && voiceNoticeSource.includes("voiceInput.category === 'recognition_failed'")
    && voiceNoticeSource.includes('copy.voiceGotoDeps'),
  'the code page voice notice must offer the dependency-check shortcut on recognition failure like ChatView');
  assert.ok(codexView.includes('useComposerVoiceInput({')
    && codexView.includes('function canSendNativeVoiceTask(outgoing)')
    && codexView.includes("if (!String(outgoing || '').trim()) return false;")
    // 合并后（D2 4728 采纳 A）：composerSendBlockers 聚合拆成内联门槛
    // （busy/working/activeRuntimeBusy + workspaceUnavailable/sessionSyncing、
    // noSendTarget → !activeId && !draftWorkspacePath），语义逐项等价。
    && codexView.includes('if (busy || working || activeRuntimeBusy || workspaceUnavailable || sessionSyncing) return false;')
    && codexView.includes('if (!activeId && !draftWorkspacePath) return false;')
    && codexView.includes('if (activeId && !sessionReady) return false;')
    && !/pendingAttachment/.test((codexView.match(/function canSendNativeVoiceTask\(outgoing\) \{[\s\S]*?\n {2}\}/) || [''])[0])
    && codexView.includes("sendTask: async (outgoing, context) => send(outgoing, { voiceOperationId: context?.operationId })"),
  'Codex voice task mode must go through the shared hook, code-lane risk gate, and real send result before reporting success; pending attachments must reach send() so the failure is reported instead of faking success');
  // plain（非 native）车道仍走自绘 CodexComposerConfigSelect 配置组，不随 native 车道
  // 迁移到共享组件；共享 config select 保留 ACP testid 契约。
  assert.ok(codexView.includes('data-testid="codex-composer-configs"')
    && codexView.includes('{composerControlsVisible && !isNativeAgent && (')
    && codexView.includes('function CodexComposerConfigSelect')
    && codexView.includes('data-testid={testId || `codex-config-${id}`}'),
  'the plain lane must keep its self-drawn config select group while the shared config select keeps the ACP testid contract');
  // switchNativeModel / mountNativeKb / unmountNativeKb share the
  // per-session command routing: mount/unmount still go through
  // applyNativeControlChange (invoke(command, { sessionId, ...args }) with the
  // command as an explicit call-site argument), while the model switch now
  // routes through persistNativeSessionModelRef（native-session-handoff.js 的
  // ref 校验 + set_session_model 直调，与建会话 handoff 共用同一持久化入口;
  // 修复合并损伤后切换路径改走该校验助手，命令不再是 helper 的字符串实参，
  // 故锚点随之重锚到两处显式 sessionId 调用点）。
  const nativeSessionHandoff = readFileSync(
    path.join(root, 'src', 'features', 'codex', 'native-session-handoff.js'),
    'utf8',
  );
  assert.ok(codexView.includes("invoke('get_session_model_id'")
    && codexView.includes("invoke('set_session_model'")
    && codexView.includes("invoke('session_mounted_collection'")
    && codexView.includes('persistNativeSessionModelRef(invoke, sessionId, staged.modelRef)')
    && codexView.includes('persistNativeSessionModelRef(invoke, sessionId, modelRef)')
    && codexView.includes("command: 'session_mount_collection'")
    && codexView.includes("command: 'session_unmount_collection'")
    && codexView.includes('await invoke(command, { sessionId, ...args })')
    && codexView.includes("invoke('get_mode_state'")
    && codexView.includes("invoke('set_plan_mode_next'")
    && codexView.includes("invoke('exit_plan_to_yolo'")
    && codexView.includes("invoke('set_multi_agent_mode'")
    // 模型切换直调点移入助手后，set_session_model + 显式 sessionId 的契约
    // 在助手体内锚定（LOCAL_CONFIG ref 校验通过后携带会话 id 直调）。
    && nativeSessionHandoff.includes("invoke('set_session_model', { sessionId, modelId: ref.saved_model_id })"),
  'native composer controls must switch via per-session commands with an explicit sessionId');
  assert.ok(!codexView.includes('bridge.models.')
    && !codexView.includes('bridge.knowledge.')
    && !codexView.includes('bridge.interaction.')
    && !codexView.includes('bridge.chat.'),
  'the code lane must never call bridge chat-active-bound methods for composer controls');
  const nativeDraftApplyStart = codexView.indexOf('async function persistNativeDraftControls(');
  const nativeDraftMultiAgent = codexView.indexOf("invoke('set_multi_agent_mode'", nativeDraftApplyStart);
  const nativeCreateStart = codexView.indexOf('async function createSession({');
  const nativeCreateFinalize = codexView.indexOf('return finalizePreparedSessionCreation({', nativeCreateStart);
  const nativeCreatePrepare = codexView.indexOf('prepareSession,', nativeCreateFinalize);
  const nativeCreateLoad = codexView.indexOf('loadSession,', nativeCreateFinalize);
  // sendNative persists its staged controls through the shared send pipeline
  // (runAcpSendPipeline owns the createSession call); the clear must only run
  // after the persist+handoff inside sendNative's materializeDraft step.
  const nativeSendStart = codexView.indexOf('async function sendNative');
  const nativeSendPipelineStart = codexView.indexOf('async function runAcpSendPipeline({');
  const nativeSendPipelineCreate = codexView.indexOf('const created = await createSession({', nativeSendPipelineStart);
  const nativeSendPrepare = codexView.indexOf('prepareSession: async sessionId => {', nativeSendStart);
  const nativeSendApply = codexView.indexOf('const prepared = await persistNativeDraftControls(', nativeSendPrepare);
  const nativeSendClear = codexView.indexOf('clearNativeDraftControls(nativeDraftControlsAtSend)', nativeSendApply);
  assert.ok(codexView.includes('nativeDraftControls')
    && nativeDraftApplyStart >= 0
    && nativeDraftMultiAgent > nativeDraftApplyStart
    && nativeCreateFinalize > nativeCreateStart
    && nativeCreatePrepare > nativeCreateFinalize
    && nativeCreatePrepare < nativeCreateLoad
    && nativeSendStart >= 0
    && nativeSendPrepare > nativeSendStart
    && nativeSendApply > nativeSendPrepare
    && nativeSendClear > nativeSendApply
    && nativeSendPipelineCreate > nativeSendPipelineStart,
  'draft-state control selections, including multi-agent mode, must be persisted before the first session load and cleared only after handoff');
  assert.ok(
    codexView.includes('nativeDraftControlsHandoffRef.current?.sessionId === activeId')
      && codexView.includes('handoffModelId: nativeDraftControlsHandoff?.modelId')
      && nativeSendApply < codexView.indexOf("await invoke('chat'", nativeSendApply),
    'a newly created native session must retain its selected model during the activation handoff and before its first turn',
  );
  assert.ok(codexView.includes('nativeControlsSessionRef.current === activeId'),
  'session control state must be scoped to its owning session to avoid cross-session flashes');
  assert.ok(codexView.includes('canApplyNativeControlsRefresh({')
    && codexView.includes('latestRequestId: nativeControlsRequestRef.current')
    && codexView.includes('activeId: activeIdRef.current'),
  'an async control refresh from the previous native session must not overwrite the newly selected session');
  assert.ok(codexView.includes('claimNativeControlsRefreshId({')
    && codexView.indexOf('claimNativeControlsRefreshId({')
      < codexView.indexOf('canApplyNativeControlsRefresh({'),
  'a refresh aimed at a stale session must not claim a sequence number and supersede the active session refresh');
  assert.ok(chatView.includes("from './composer-controls.jsx'")
    && !chatView.includes('const ComposerKbSelector = ')
    && !chatView.includes('const ComposerModeChip = ')
    && composerControls.includes('export { COMPOSER_ICON_BUTTON_CLASS, ComposerKbSelector, ComposerModeChip }'),
  'ChatView must consume the extracted composer controls module');
  assert.ok(composerControls.includes('mountedIdProp !== undefined')
    // 合并后 ComposerModeChip 的解构直接绑定 mode: modeProp / busy: busyProp；
    // 修复合并损伤的 lint 清理又把两个三元翻回 fallback 在前的负形态
    // （== null / === undefined，语义等价），锚点随之重锚。
    && composerControls.includes('mode: modeProp, busy: busyProp, askOnGuardrail: askOnGuardrailProp')
    && composerControls.includes('const ms = modeProp == null ? ((bs && bs.modeState) || { mode: \'auto\' }) : { mode: modeProp };')
    && composerControls.includes('const busy = busyProp === undefined ? (bs && bs.busy) : busyProp;')
    && composerControls.includes('isTauriAvailable() && !explicitMountState')
    && composerControls.includes("if (collection.source === 'remote') {")
    && composerControls.includes('if (onMount) onMount(collection.id);')
    && composerControls.includes('if (onUnmount) onUnmount();')
    && composerControls.includes('if (!onSwitch) return;')
    && composerControls.includes('onSwitch(target, { isPlan, busy });')
    && !composerControls.includes('bridge.interaction.setPlanModeNext')
    && !composerControls.includes('bridge.interaction.exitPlanToYolo'),
  'extracted controls must keep explicit Code mounts local while dispatching only through the gate-owning onSwitch (the old bridge fallback bypassed the ChatView Yolo gate — #445 R9 parity, review 5812242993)');
  // 等值守卫：点击已激活模式必须早退，避免代码车道 onSwitch 路径每次点击都触发
  // 冗余 refreshNativeControls（3 次 invoke）；ChatView bridge 路径同样受益。
  // tri-mode：三档（yolo/auto/plan）后早退收敛为单比较 target === activeMode。
  assert.ok(composerControls.includes('if (target === activeMode) return;'),
  'ComposerModeChip must early-return when the clicked mode equals the active mode');
  const sharedModeSwitch = composerControls.slice(
    composerControls.indexOf('function switchTo(target)'),
    composerControls.indexOf('const optCls'),
  );
  const nativeModeSwitch = codexView.slice(
    codexView.indexOf('async function performNativeModeSwitch'),
    codexView.indexOf('async function confirmPendingYoloSwitch'),
  );
  assert.ok(
    !sharedModeSwitch.includes('cancelGeneration')
      && !nativeModeSwitch.includes("invoke('cancel_generation'"),
    'switching Plan to YOLO while a turn is running must not cancel the in-flight response',
  );

  // ── buildElicitationContent：保留属性 answerKey 不被 Object.prototype 吞掉 ──
  // requestedSchema 的 property key 后端仅校验非空，constructor/toString/__proto__ 是合法输入。
  // 普通 {} 会让 __proto__ 赋值触发 setter（字段在 JSON 序列化时静默丢失）、constructor/toString
  // 读/写命中 Object.prototype；无原型对象构造应保留全部字段。
  {
    const groups = [
      { questionId: 'constructor', answerKey: 'constructor', otherAnswerKey: null, multiSelect: false, answers: [{ label: 'A', value: 'A', other: false }] },
      { questionId: 'toString', answerKey: 'toString', otherAnswerKey: null, multiSelect: false, answers: [{ label: 'B', value: 'B', other: false }] },
      { questionId: '__proto__', answerKey: '__proto__', otherAnswerKey: null, multiSelect: false, answers: [{ label: 'X', value: 'X', other: false }] },
    ];
    const content = buildElicitationContent(groups);
    assert.equal(Object.prototype.hasOwnProperty.call(content, 'constructor'), true, 'constructor 作为 own property 保留');
    assert.equal(Object.prototype.hasOwnProperty.call(content, 'toString'), true, 'toString 作为 own property 保留');
    assert.equal(Object.prototype.hasOwnProperty.call(content, '__proto__'), true, '__proto__ 作为 own property 保留（普通 {} 会丢）');
    assert.equal(content['constructor'], 'A');
    assert.equal(content['toString'], 'B');
    assert.equal(content['__proto__'], 'X');
    assert.equal(JSON.stringify(content), '{"constructor":"A","toString":"B","__proto__":"X"}', 'JSON 序列化不得静默丢失保留键');
    assert.equal(Array.isArray(Object.getPrototypeOf(content)), false, 'content 保持无原型对象，不得被 __proto__ 赋值改原型');
  }

  // ── buildElicitationContent：无 otherAnswerKey 的自定义答案回落主 answerKey ──
  // 自定义回复框已在 normalizeElicitationQuestions 钉死（枚举题即使没有 agent 生成的
  // other 伴随字段也展示），该回落分支成为可达路径：自定义文本必须仍被提交，不能静默丢弃。
  {
    const content = buildElicitationContent([
      { questionId: 'q1', answerKey: 'q1', otherAnswerKey: null, multiSelect: false, answers: [{ label: '其他', value: '我自己写的内容', other: true }] },
      { questionId: 'q2', answerKey: 'q2', otherAnswerKey: null, multiSelect: true, answers: [{ label: 'A', value: 'a', other: false }, { label: '其他', value: '补充', other: true }] },
    ]);
    assert.equal(content.q1, '我自己写的内容', '单选无伴随字段时自定义文本回落主 answerKey');
    assert.deepEqual(content.q2, ['a', '补充'], '多选混入自定义文本时数组保留全部答案');

    // 特殊 answerKey + 无伴随字段的自定义答案：文本作为 own property 落在保留键上，不得丢。
    const special = buildElicitationContent([
      { questionId: 'q', answerKey: '__proto__', otherAnswerKey: null, multiSelect: false, answers: [{ label: '其他', value: 'x', other: true }] },
    ]);
    assert.equal(Object.prototype.hasOwnProperty.call(special, '__proto__'), true, '自定义答案回落保留键不得被 __proto__ setter 吞掉');
    assert.equal(special['__proto__'], 'x');
  }

  // ── M-E journal probe semantics lock: transport-level (endpoint active),
  // not subscriber-level ──
  // #336 changes the acp:event projection+journal gate from "a browser
  // subscriber exists" to "a remote endpoint is active": during a disconnect
  // window (endpoint up, browser temporarily away) events must still be
  // journaled so reconnect replay can backfill; reverting to the subscriber
  // semantics would silently reopen that disconnect window and drop events.
  // Three places are locked: the manager probe looks only at the endpoint;
  // the event-side projection gate uses the transport probe; the AppEventBus
  // wiring must not fall back to subscriber semantics.
  {
    const managerMod = readFileSync(
      path.join(root, 'src-tauri', 'src', 'features', 'remote_control', 'manager', 'mod.rs'),
      'utf8',
    );
    const eventsRs = readFileSync(
      path.join(root, 'src-tauri', 'src', 'features', 'codex_acp', 'events.rs'),
      'utf8',
    );
    const libRs = readFileSync(path.join(root, 'src-tauri', 'src', 'lib.rs'), 'utf8');
    assert.match(managerMod, /pub\(crate\) fn has_active_web_transport\(&self\) -> bool \{\s*self\.inner\.lock\(\)\.endpoint\.is_some\(\)/,
      'the journal gate must be endpoint-activeness (endpoint.is_some), not a live subscriber');
    assert.match(eventsRs, /has_active_app_event_transport\(&self\.app\)/,
      'the ACP projection gate must consult the transport probe');
    assert.doesNotMatch(eventsRs, /has_active_app_event_subscriber/,
      'the ACP event path must not regress to subscriber-based journal gating');
    assert.match(libRs, /has_active_web_transport\(\)/,
      'the AppEventBus transport probe must stay wired to the remote-control endpoint');
  }

  console.log('codex_acp_timeline: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
