#!/usr/bin/env node
import assert from 'node:assert/strict';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import vm from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-deepseek-conversation-'));
const conversationDir = path.join(temp, 'features', 'conversation');
const sharedDir = path.join(temp, 'shared');
mkdirSync(conversationDir, { recursive: true });
mkdirSync(sharedDir, { recursive: true });
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
for (const file of ['conversation-model.js', 'deepseek-conversation.js', 'model-recovery.js']) {
  copyFileSync(
    path.join(root, 'src', 'features', 'conversation', file),
    path.join(conversationDir, file),
  );
}
copyFileSync(
  path.join(root, 'src', 'shared', 'shell-tools.mjs'),
  path.join(sharedDir, 'shell-tools.mjs'),
);
copyFileSync(
  path.join(root, 'src', 'shared', 'path-utils.js'),
  path.join(sharedDir, 'path-utils.js'),
);
vm.runInThisContext(
  readFileSync(path.join(root, 'src', 'shared', 'model-service-errors.js'), 'utf8'),
  { filename: 'model-service-errors.js' },
);

copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(temp, 'shared', 'i18n.js'));
cpSync(path.join(root, 'src', 'shared', 'i18n'), path.join(temp, 'shared', 'i18n'), { recursive: true });
for (const file of ['memory-refusal.js', 'memory-refusal.mjs']) {
  copyFileSync(path.join(root, 'src', 'shared', file), path.join(temp, 'shared', file));
}

try {
  const { pairDeepSeekTimeline, projectDeepSeekConversation } = await import(
    `${pathToFileURL(path.join(conversationDir, 'deepseek-conversation.js')).href}?t=${Date.now()}`
  );
  const {
    countsAsFailedOperation,
    externalMarkdownUrl,
    fetchToolDetails,
    isAgentWaitCall,
    isFetchTool,
    isNearConversationBottom,
    isOperationItemType,
    isSearchTool,
    searchToolDetails,
  } = await import(
    `${pathToFileURL(path.join(conversationDir, 'conversation-model.js')).href}?t=${Date.now()}`
  );
  const { ensureLanguage } = await import(pathToFileURL(path.join(sharedDir, 'i18n.js')).href);
  await ensureLanguage('en');
  const elapsedRetryTime = 1001;
  const interruptedRecovery = {
    state: 'interrupted', operation_id: 'foreground-operation', attempt: 3,
    max_attempts: 20, next_retry_at_ms: elapsedRetryTime,
  };
  const recoveryEvents = [
    { event: 'user_start', turn_id: 'recovery-turn', timestamp: 1000 },
    { event: 'model_recovery', turn_id: 'recovery-turn', timestamp: 1001, model_recovery: interruptedRecovery },
    { event: 'assistant_done', turn_id: 'recovery-turn', timestamp: 1002, status: 'Interrupted', error: 'Rate limit exceeded: fixture' },
  ];
  const historicalRecovery = pairDeepSeekTimeline(recoveryEvents, { language: 'en' });
  assert.equal(historicalRecovery.length, 1);
  assert.equal(historicalRecovery[0].status, 'Interrupted');
  assert.ok(historicalRecovery[0].userError.message.includes('3/20'));
  assert.ok(historicalRecovery[0].userError.message.includes('Reported retry time is unknown'));
  assert.equal(historicalRecovery[0].modelRecovery.next_retry_at_ms, elapsedRetryTime);

  const recoveryWithMalformedRow = pairDeepSeekTimeline([
    ...recoveryEvents.slice(0, 2),
    { event: 'model_recovery', turn_id: 'recovery-turn', timestamp: 1001 },
    { event: 'model_recovery', turn_id: 'recovery-turn', timestamp: 1001, model_recovery: null },
    recoveryEvents[2],
  ], { language: 'en' })[0];
  assert.equal(recoveryWithMalformedRow.modelRecovery, interruptedRecovery);
  assert.equal(recoveryWithMalformedRow.userError.recoveryOperationId, interruptedRecovery.operation_id);

  // Late-sorted or equal-timestamp-after model_recovery rows (writer timestamp taken
  // before the mutation lock) must still decorate the terminal userError.
  const lateRecoveryRecord = pairDeepSeekTimeline([
    { event: 'user_start', turn_id: 'late-recovery', timestamp: 1000 },
    { ...recoveryEvents[2], turn_id: 'late-recovery' },
    {
      event: 'model_recovery', turn_id: 'late-recovery', timestamp: 1003,
      model_recovery: { ...interruptedRecovery, operation_id: 'late-operation' },
    },
  ], { language: 'en' })[0];
  assert.equal(lateRecoveryRecord.status, 'Interrupted');
  assert.equal(lateRecoveryRecord.userError.kind, 'rate_limit');
  assert.equal(lateRecoveryRecord.userError.recoveryOperationId, 'late-operation');
  assert.equal(lateRecoveryRecord.userError.message, historicalRecovery[0].userError.message);

  const tieRecoveryRecord = pairDeepSeekTimeline([
    { event: 'user_start', turn_id: 'tie-recovery', timestamp: 1000 },
    { ...recoveryEvents[2], turn_id: 'tie-recovery' },
    {
      event: 'model_recovery', turn_id: 'tie-recovery', timestamp: 1002,
      model_recovery: { ...interruptedRecovery, operation_id: 'tie-operation' },
    },
  ], { language: 'en' })[0];
  assert.equal(tieRecoveryRecord.status, 'Interrupted');
  assert.equal(tieRecoveryRecord.userError.kind, 'rate_limit');
  assert.equal(tieRecoveryRecord.userError.recoveryOperationId, 'tie-operation');
  assert.equal(tieRecoveryRecord.userError.message, historicalRecovery[0].userError.message);

  const recoveryItems = [
    { id: 101, type: 'user', text: 'Request' },
    { id: 102, type: 'system', text: 'Foreground recovery', modelRecovery: interruptedRecovery },
    { id: 103, type: 'system', text: 'Other recovery', modelRecovery: { ...interruptedRecovery, operation_id: 'other-operation' } },
    { id: 104, type: 'system', text: 'Child recovery', modelRecovery: { ...interruptedRecovery, agent_id: 'child-agent' } },
  ];
  const projectRecovery = timelineEvents => projectDeepSeekConversation({
    chatItems: recoveryItems, timelineEvents, language: 'en',
  }).turns[0];
  const terminalProjection = projectRecovery(recoveryEvents);
  assert.match(terminalProjection.userError.message, /3\/20/);
  assert.deepEqual(terminalProjection.presentation.map(item => item.legacyItem.id), [103, 104]);
  const pendingProjection = projectRecovery(recoveryEvents.slice(0, 2));
  assert.deepEqual(pendingProjection.presentation.map(item => item.legacyItem.id), [102, 103, 104]);

  const repeatedRecovery = projectDeepSeekConversation({
    chatItems: [
      ...recoveryItems,
      { id: 105, type: 'user', text: 'Request' },
      { id: 106, type: 'system', text: 'Recovery after resending', modelRecovery: interruptedRecovery },
    ],
    timelineEvents: [
      ...recoveryEvents,
      { event: 'user_start', turn_id: 'repeated-turn', timestamp: 1010 },
      { event: 'model_recovery', turn_id: 'repeated-turn', timestamp: 1011, model_recovery: interruptedRecovery },
    ],
    language: 'en',
  });
  assert.deepEqual(repeatedRecovery.turns[0].presentation.map(item => item.legacyItem.id), [103, 104]);
  assert.deepEqual(repeatedRecovery.turns[1].presentation.map(item => item.legacyItem.id), [106]);

  const steeredRecoveryItems = [
    ...recoveryItems,
    { id: 105, type: 'user', text: 'First steer', steeredMidTurn: true },
    { id: 106, type: 'system', text: 'Same recovery during steer', modelRecovery: interruptedRecovery },
    { id: 107, type: 'system', text: 'Child recovery during steer', modelRecovery: { ...interruptedRecovery, agent_id: 'child-agent' } },
    { id: 112, type: 'system', text: 'Waiting recovery during steer', modelRecovery: { ...interruptedRecovery, state: 'waiting' } },
    { id: 108, type: 'user', text: 'Final steer', steeredMidTurn: true },
    { id: 109, type: 'system', text: 'Same recovery before terminal', modelRecovery: interruptedRecovery },
    { id: 110, type: 'user', text: 'Separate request' },
    { id: 111, type: 'system', text: 'Reused operation ID', modelRecovery: interruptedRecovery },
  ];
  const steeredRecoveryEvents = [
    ...recoveryEvents,
    { event: 'user_start', turn_id: 'separate-turn', timestamp: 1010 },
    { event: 'model_recovery', turn_id: 'separate-turn', timestamp: 1011, model_recovery: interruptedRecovery },
  ];
  const steeredRecovery = projectDeepSeekConversation({
    chatItems: steeredRecoveryItems,
    timelineEvents: steeredRecoveryEvents,
    language: 'en',
  }).turns;
  assert.match(steeredRecovery[2].userError.message, /3\/20/);
  assert.ok(!steeredRecovery[0].userError && !steeredRecovery[1].userError);
  assert.deepEqual(steeredRecovery.map(turn => turn.presentation.map(item => item.legacyItem.id)), [
    [103, 104], [107, 112], [], [111],
  ]);

  const busyAfterSteer = projectDeepSeekConversation({
    chatItems: steeredRecoveryItems,
    timelineEvents: steeredRecoveryEvents,
    busy: true,
    language: 'en',
  }).turns;
  assert.match(busyAfterSteer[0].userError.message, /3\/20/);
  assert.equal(busyAfterSteer[3].status, 'running');
  assert.deepEqual(busyAfterSteer.map(turn => turn.presentation.map(item => item.legacyItem.id)), [
    [103, 104], [107, 112], [], [111],
  ]);

  const trailingSteerWithCard = projectDeepSeekConversation({
    chatItems: steeredRecoveryItems.slice(0, -2),
    timelineEvents: recoveryEvents,
    busy: true,
    language: 'en',
  }).turns;
  assert.match(trailingSteerWithCard[0].userError.message, /3\/20/);
  assert.equal(trailingSteerWithCard[2].status, 'running');
  assert.deepEqual(trailingSteerWithCard.map(turn => turn.presentation.map(item => item.legacyItem.id)), [
    [103, 104], [107, 112], [],
  ]);

  assert.equal(externalMarkdownUrl('http://localhost:8080/'), 'http://localhost:8080/');
  assert.equal(externalMarkdownUrl('https://example.com/demo'), 'https://example.com/demo');
  assert.equal(externalMarkdownUrl('javascript:alert(1)'), '');
  assert.equal(externalMarkdownUrl('README.md'), '');
  assert.equal(isAgentWaitCall('agent', { action: 'wait' }), true);
  assert.equal(isAgentWaitCall('agents/wait', {}), true);
  assert.equal(isAgentWaitCall('agent', { action: 'status' }), false);
  assert.equal(isAgentWaitCall('agents/list', {}), false);
  assert.equal(countsAsFailedOperation({
    type: 'tool',
    status: 'failed',
    tool: { name: 'agent', rawInput: { action: 'wait' } },
  }), false, 'legacy wait failures must not become child-task failures');
  assert.equal(countsAsFailedOperation({
    type: 'tool',
    status: 'failed',
    tool: { name: 'agents/wait', rawInput: {} },
  }), false, 'canonical wait failures must have the same presentation semantics');
  assert.equal(countsAsFailedOperation({
    type: 'tool',
    status: 'failed',
    tool: { name: 'read', rawInput: {} },
  }), true, 'ordinary tool failures must remain visible');
  // Round-9 review pin: the operation-item membership set moved from three
  // inline list spellings to this shared Set — feed EVERY member through the
  // real module (file_change had zero executing coverage; dropping it from
  // the Set stayed green and would silently stop rendering file-change cards).
  for (const type of ['command_execution', 'file_change', 'tool']) {
    assert.equal(isOperationItemType(type), true, `${type} must stay an operation item type`);
  }
  assert.equal(isOperationItemType('file'), false, 'non-operation types stay out');
  assert.equal(isNearConversationBottom({ scrollHeight: 1000, scrollTop: 820, clientHeight: 100 }), true);
  assert.equal(isNearConversationBottom({ scrollHeight: 1000, scrollTop: 700, clientHeight: 100 }), false);
  const chatItems = [
    { id: 1, type: 'system', text: '会话已恢复' },
    { id: 2, type: 'user', text: '检查仓库' },
    {
      id: 10,
      type: 'reasoning',
      text: '先确认仓库状态。',
      streaming: false,
      startedAt: 1100,
      completedAt: 1400,
    },
    { id: 3, type: 'assistant', html: '<p>先看状态。</p>', streaming: false },
    {
      id: 4,
      type: 'tool',
      toolId: 'shell-1',
      name: 'bash',
      args: { command: 'git status', cwd: '/workspace/pinvou3' },
      output: 'clean',
      success: true,
      state: 'done',
    },
    {
      id: 5,
      type: 'tool',
      toolId: 'read-1',
      name: 'read',
      args: { path: 'README.md' },
      output: '读取失败',
      success: false,
      state: 'failed',
    },
    { id: 6, type: 'artifact_card', path: '/tmp/report.md', title: '报告' },
    { id: 7, type: 'user', text: '继续' },
    { id: 8, type: 'assistant', html: '', streaming: true },
    { id: 9, type: 'user_input', resolved: false, questions: [] },
  ];
  const before = structuredClone(chatItems);
  const projected = projectDeepSeekConversation({
    chatItems,
    busy: true,
    thinking: { active: true, phase: 'thinking', startedAt: 123456 },
    tokens: { input: 320, max: 4096 },
    sessionId: 'session-1',
    timelineEvents: [
      { turn_id: 'turn-old', event: 'user_start', timestamp: 1000, ts: '1970-01-01T00:00:01Z' },
      {
        turn_id: 'turn-old',
        event: 'assistant_done',
        timestamp: 4000,
        ts: '1970-01-01T00:00:04Z',
        status: 'Completed',
        usage: { input_tokens: 120, output_tokens: 30 },
      },
      { turn_id: 'turn-live', event: 'user_start', timestamp: 123456, ts: '1970-01-01T00:02:03Z' },
    ],
  });

  assert.deepEqual(chatItems, before, 'projection must never rewrite the DeepSeek chatItems fact source');
  assert.equal(projected.turns.length, 3, 'preamble and each user message must become stable turns');
  assert.equal(projected.turns[1].userText, '检查仓库');
  assert.deepEqual(
    projected.turns[1].items.map(item => item.type),
    ['reasoning', 'agent_message', 'command_execution', 'tool', 'artifact'],
  );
  assert.deepEqual(
    projected.turns[1].presentation.map(item => item.type),
    ['reasoning', 'agent_message', 'tool_group', 'artifact'],
    'consecutive operations must only be grouped in the presentation projection',
  );
  assert.equal(projected.turns[1].items[0].text, '先确认仓库状态。');
  assert.equal(projected.turns[1].items[0].status, 'completed');
  assert.equal(projected.turns[1].presentation[2].items.length, 2);
  assert.equal(projected.turns[1].operationCount, 2);
  assert.equal(projected.turns[1].failedOperationCount, 1);
  assert.equal(projected.turns[1].status, 'Completed');
  assert.equal(projected.turns[1].completedAt, 4000);
  assert.deepEqual(projected.turns[1].usage, {
    inputTokens: 120,
    outputTokens: 30,
  });
  assert.equal(projected.turns[1].items[2].legacyItem, chatItems[4], 'tool cards must retain the original item for provider rendering');
  assert.equal(projected.turns[1].items[3].tool.name, 'read', 'shared presentation must retain the provider tool name');
  assert.equal(projected.turns[2].status, 'running');
  assert.equal(projected.turns[2].startedAt, 123456);
  assert.equal(projected.turns[2].waitingPermission, false);
  assert.equal(projected.turns[2].waitingInput, true);
  assert.deepEqual(projected.turns[2].usage, { used: 320, size: 4096 });

  const waitCompatibilityProjection = projectDeepSeekConversation({
    sessionId: 'wait-compatibility',
    chatItems: [
      { id: 1, type: 'user', text: 'wait for child' },
      {
        id: 2,
        type: 'tool',
        name: 'agent',
        args: { action: 'wait', agent_id: 'agent_legacy' },
        output: 'not available yet',
        success: false,
        state: 'failed',
      },
      {
        id: 3,
        type: 'tool',
        name: 'agents/wait',
        args: { agent_id: 'agent_canonical' },
        output: 'not available yet',
        success: false,
        state: 'failed',
      },
      {
        id: 4,
        type: 'tool',
        name: 'read_file',
        args: { path: 'missing.txt' },
        output: 'missing',
        success: false,
        state: 'failed',
      },
    ],
  });
  assert.equal(waitCompatibilityProjection.turns[0].operationCount, 3);
  assert.equal(
    waitCompatibilityProjection.turns[0].failedOperationCount,
    1,
    'only the real execution failure should be counted',
  );

  const rawMarkdownProjection = projectDeepSeekConversation({
    sessionId: 'copy-contract',
    chatItems: [
      { id: 1, type: 'user', text: 'copy' },
      { id: 2, type: 'assistant', text: '## Result\n\n- item', html: '<h2>Result</h2><ul><li>item</li></ul>' },
    ],
  });
  assert.equal(rawMarkdownProjection.turns[0].items[0].text, '## Result\n\n- item');
  assert.deepEqual(
    rawMarkdownProjection.turns[0].items[0].copyOptions,
    { allowScheduledTaskDraft: false },
    'DeepSeek projection must defer canonical copy conversion until the user clicks copy',
  );

  const scheduledMarkdown = '```json\n{"name":"Daily","prompt":"Summarize","rrule":"FREQ=DAILY"}\n```';
  const ordinaryScheduledProjection = projectDeepSeekConversation({
    sessionId: 'ordinary-copy-contract',
    chatItems: [
      { id: 1, type: 'user', text: 'show schema' },
      { id: 2, type: 'assistant', text: scheduledMarkdown, html: '<pre><code>schema</code></pre>' },
    ],
  });
  assert.equal(ordinaryScheduledProjection.turns[0].items[0].text, scheduledMarkdown);
  assert.deepEqual(
    ordinaryScheduledProjection.turns[0].items[0].copyOptions,
    { allowScheduledTaskDraft: false },
  );
  const taskCreationProjection = projectDeepSeekConversation({
    sessionId: 'scheduled-copy-contract',
    allowScheduledTaskDraft: true,
    chatItems: [
      { id: 1, type: 'user', text: 'create task' },
      { id: 2, type: 'assistant', text: scheduledMarkdown, html: '<pre><code>schema</code></pre>' },
    ],
  });
  assert.equal(taskCreationProjection.turns[0].items[0].text, scheduledMarkdown);
  assert.deepEqual(
    taskCreationProjection.turns[0].items[0].copyOptions,
    { allowScheduledTaskDraft: true },
    'scheduled-task classification must remain available to the lazy copy resolver',
  );

  const history = projectDeepSeekConversation({
    chatItems,
    busy: false,
    sessionId: 'session-1',
    timelineEvents: [
      { turn_id: 'turn-live', event: 'user_start', timestamp: 123456, ts: '1970-01-01T00:02:03Z' },
      { turn_id: 'turn-live', event: 'assistant_done', timestamp: 125456, ts: '1970-01-01T00:02:05Z', status: 'Failed', error: '模型失败' },
    ],
  });
  assert.equal(history.turns[2].status, 'Failed');
  assert.equal(history.turns[2].startedAt, 123456);
  assert.equal(history.turns[2].completedAt, 125456);
  assert.equal(history.turns[2].error, '模型失败');
  assert.equal(history.turns[2].lifecycleKnown, true);

  const billingHistory = projectDeepSeekConversation({
    chatItems,
    busy: false,
    sessionId: 'session-1',
    language: 'en',
    modelServiceState: {
      currentSessionModelId: 'deepseek-main',
      savedModels: [{ id: 'deepseek-main', preset: 'deepseek', model: 'deepseek-chat' }],
    },
    timelineEvents: [
      { turn_id: 'turn-live', event: 'user_start', timestamp: 123456, ts: '1970-01-01T00:02:03Z' },
      {
        turn_id: 'turn-live',
        event: 'assistant_done',
        timestamp: 125456,
        ts: '1970-01-01T00:02:05Z',
        status: 'Failed',
        error: 'SSE stream request failed: HTTP 402 insufficient balance',
      },
    ],
  });
  assert.equal(billingHistory.turns[2].userError.kind, 'billing');
  assert.match(billingHistory.turns[2].userError.title, /DeepSeek account balance is insufficient/);

  // providerLabelFromState's language argument must be threaded through:
  // the openai_compatible default label is built in the UI language, and
  // missing it lets an en interface fall back to the Chinese "当前模型服务".
  const genericProviderHistory = projectDeepSeekConversation({
    chatItems,
    busy: false,
    sessionId: 'session-1',
    language: 'en',
    modelServiceState: {
      currentSessionModelId: 'generic-main',
      savedModels: [{ id: 'generic-main', preset: 'openai_compatible', model: 'gpt-4o' }],
    },
    timelineEvents: [
      { turn_id: 'turn-live', event: 'user_start', timestamp: 123456, ts: '1970-01-01T00:02:03Z' },
      {
        turn_id: 'turn-live',
        event: 'assistant_done',
        timestamp: 125456,
        ts: '1970-01-01T00:02:05Z',
        status: 'Failed',
        error: 'SSE stream request failed: HTTP 402 insufficient balance',
      },
    ],
  });
  assert.equal(genericProviderHistory.turns[2].userError.kind, 'billing');
  assert.doesNotMatch(
    genericProviderHistory.turns[2].userError.title,
    /当前模型服务/,
    'en cards must not fall back to the Chinese default provider label',
  );
  assert.match(genericProviderHistory.turns[2].userError.title, /current model service account balance is insufficient/);

  const localPermissionHistory = projectDeepSeekConversation({
    chatItems,
    busy: false,
    sessionId: 'session-1',
    timelineEvents: [
      { turn_id: 'turn-live', event: 'user_start', timestamp: 123456, ts: '1970-01-01T00:02:03Z' },
      {
        turn_id: 'turn-live',
        event: 'assistant_done',
        timestamp: 125456,
        ts: '1970-01-01T00:02:05Z',
        status: 'Failed',
        error: 'permission denied while reading local file',
      },
    ],
  });
  assert.equal(localPermissionHistory.turns[2].userError, null);

  const paired = pairDeepSeekTimeline([
    { turn_id: 'not-admitted', event: 'user_start', timestamp: 1, ts: '1970-01-01T00:00:00Z' },
    { turn_id: 'not-admitted', event: 'assistant_done', timestamp: 2, ts: '1970-01-01T00:00:00Z', status: 'send_error' },
    { turn_id: 'interrupted', event: 'user_start', timestamp: 3, ts: '1970-01-01T00:00:00Z' },
  ]);
  assert.equal(paired.length, 1, 'send_error timing records must not shift visible user turns');
  assert.equal(paired[0].status, 'incomplete');

  // A timeline's bare error feeds the red-text fallback: gateway/provider
  // bodies the gate missed must be redacted at the projection layer too
  // (classification may miss, credentials must not); userError cards go
  // through build(), which redacts on its own.
  // Fake keys are built by concatenation to avoid triggering GitHub push
  // protection's secret-pattern scan (synthetic values).
  const FAKE_PROJ_KEY = 'sk-proj-' + 'abcdefghijklmnop1234567890';
  const leaky = pairDeepSeekTimeline([
    { turn_id: 'leak-1', event: 'user_start', timestamp: 1 },
    {
      turn_id: 'leak-1', event: 'assistant_done', timestamp: 2, status: 'Failed',
      error: 'Incorrect API key provided: ' + FAKE_PROJ_KEY + '.',
    },
  ], { language: 'en' });
  assert.equal(leaky[0].status, 'Failed');
  assert.doesNotMatch(
    leaky[0].error,
    new RegExp(FAKE_PROJ_KEY),
    'projected raw error must be redacted',
  );
  assert.match(leaky[0].error, /\[redacted\]/);
  assert.ok(leaky[0].userError, 'gated model-service errors must still build the friendly card');
  assert.equal(leaky[0].userError.kind, 'auth');

  const emptyHistory = projectDeepSeekConversation({
    chatItems: [],
    sessionId: 'empty-session',
    timelineEvents: [
      { turn_id: 'orphan-turn', event: 'user_start', timestamp: 10, ts: '1970-01-01T00:00:00Z' },
    ],
  });
  assert.equal(
    emptyHistory.turns.length,
    0,
    'orphan timeline records must not be assigned when the restored session has no visible turns',
  );

  const search = searchToolDetails({
    name: 'web_search',
    rawInput: { query: '2026 年 AI 新闻' },
    rawOutput: '[web_search output compacted to protect context]\\n'
      + 'Snippet: {"query":"2026 年 AI 新闻","source":"bing","count":10,"results":['
      + '{"title":"第一条新闻","url":"https://example.com/one","snippet":"摘要"},'
      + '\\n[... output truncated for context ...]\\n'
      + '{"title":"第二条新闻","url":"https://example.org/two","snippet":"摘要"}]}',
  });
  assert.equal(isSearchTool({ name: 'web_search' }), true);
  assert.equal(isSearchTool({ name: 'file_search' }), false, 'file search must keep its existing file-tool renderer');
  assert.equal(search.query, '2026 年 AI 新闻');
  assert.equal(search.source, 'Bing');
  assert.equal(search.count, 10);
  assert.equal(search.compacted, true);
  assert.deepEqual(search.results, [
    { title: '第一条新闻', url: 'https://example.com/one' },
    { title: '第二条新闻', url: 'https://example.org/two' },
  ]);

  const iwencaiSearch = searchToolDetails({
    name: 'mcp_iwencai_news_search',
    rawInput: { query: 'AI 行业新闻' },
    rawOutput: '[mcp_iwencai_news_search output compacted to protect context]\\n'
      + 'Snippet: {"content":[{"type":"text","text":"{\\n'
      + '  \\"data\\": [{\\"url\\": \\"https://news.example.com/a\\", '
      + '\\"id\\": \\"1\\", \\"title\\": \\"行业新闻标题\\"}]\\n}"}]}',
  });
  assert.equal(iwencaiSearch.source, '同花顺新闻');
  assert.deepEqual(iwencaiSearch.results, [
    { title: '行业新闻标题', url: 'https://news.example.com/a' },
  ]);

  const fetched = fetchToolDetails({
    name: 'fetch_url',
    rawInput: { url: 'https://www.36kr.com/newsflashes', format: 'text' },
    rawOutput: JSON.stringify({
      url: 'https://www.36kr.com/newsflashes',
      status: 200,
      headers: { 'set-cookie': 'internal-cookie-must-not-be-primary-ui' },
      content_type: 'text/html; charset=utf-8',
      content: '快讯 融资 互联网 资本 科技 最新快讯',
      truncated: true,
    }),
  });
  assert.equal(isFetchTool({ name: 'fetch_url' }), true);
  assert.equal(isFetchTool({ name: 'read_file' }), false);
  assert.equal(fetched.target, '36kr.com/newsflashes');
  assert.equal(fetched.status, 200);
  assert.equal(fetched.contentTypeLabel, 'HTML');
  assert.equal(fetched.preview, '快讯 融资 互联网 资本 科技 最新快讯');
  assert.equal(fetched.truncated, true);

  const chatView = readFileSync(path.join(root, 'src', 'features', 'chat', 'ChatView.jsx'), 'utf8');
  const conversationView = readFileSync(path.join(root, 'src', 'features', 'conversation', 'ConversationTimeline.jsx'), 'utf8');
  const conversationScroll = readFileSync(path.join(root, 'src', 'features', 'conversation', 'conversation-scroll.js'), 'utf8');
  const questionChoiceCard = readFileSync(path.join(root, 'src', 'features', 'conversation', 'QuestionChoiceCard.jsx'), 'utf8');
  const toolRenderers = readFileSync(path.join(root, 'src', 'features', 'tools', 'tool-renderers.jsx'), 'utf8');
  const userInputShared = readFileSync(path.join(root, 'src', 'shared', 'user-input-shared.js'), 'utf8');
  // The busy block must clear userError in lockstep with error (R2 L1):
  // when a turn re-runs, a leftover userError card would show the previous
  // turn's "has stopped" wording while the turn claims to be running.
  const deepseekSource = readFileSync(path.join(root, 'src', 'features', 'conversation', 'deepseek-conversation.js'), 'utf8');
  // 2026-11-27 review 指控 3:busy 改写按通道收窄(restoredBusy 时关闭),钉
  // 随之对齐——锁步清 error/userError 的要求本身不变。
  const busyBlock = deepseekSource.slice(
    deepseekSource.indexOf('if (activeTurn && busy && restoredBusy !== true) {'),
    deepseekSource.indexOf('if (activeTurn && busy && restoredBusy !== true && tokens'),
  );
  assert.ok(
    busyBlock.includes('activeTurn.error = null') && busyBlock.includes('activeTurn.userError = null'),
    'busy re-run must clear stale userError in lockstep with error',
  );
  // Timeline error card dual theme (R3/R4 residual): the hardcoded dark
  // style jarred under the light theme.
  assert.ok(
    conversationView.includes('bg-white/85') && conversationView.includes('dark:bg-[rgba(38,38,42,0.78)]'),
    'timeline user-error card must provide a light theme alongside the dark glass style',
  );
  assert.ok(chatView.includes('<ConversationTimeline')
    && chatView.includes('scrollElementRef={scrollRef}')
    && chatView.includes('followOutputRef={autoScrollRef}')
    && chatView.includes('turnGapPx={16}'),
  'DeepSeek must render through the shared timeline by default');
  assert.ok(chatView.includes('shouldVirtualizeConversationTurns(conversationProjection.turns.length, scrollRef)'),
  'native scroll anchoring must stay enabled while the chat timeline is in normal flow');
  assert.ok(chatView.includes('data-testid="chat-artifacts-entry"')
    && chatView.includes('{activeSessionId && (')
    && chatView.includes('const artifactsVisible = Boolean(activeSessionId && artifactsOpen)')
    && chatView.includes('if (!activeSessionId) setArtifactsOpen(false)'),
  'the empty Work home must hide and close the artifacts entry until a session exists');
  assert.ok(chatView.includes('<LiveConversationActivityIndicator')
    && chatView.includes('turn={activeConversationTurn}')
    && conversationView.includes('export function LiveConversationActivityIndicator')
    && conversationView.includes("if (!turn || turn.status !== 'running') return null"),
  'the composer activity timer must be shared and visible only while a turn is active');
  assert.ok(chatView.includes('!isSearchTool(item.tool)') && chatView.includes('!isFetchTool(item.tool)'),
    'web search and fetch tools must use shared structured renderers while other DeepSeek tools retain provider cards');
  assert.ok(chatView.includes('variant="timeline"'),
    'legacy DeepSeek tool details must use the shared timeline visual shell');
  assert.ok(toolRenderers.includes('data-tool-card-variant="timeline"')
    && toolRenderers.includes('const hasLiveShellOutput = isShellExecutionTool(item.name)')
    && toolRenderers.includes('const shouldAutoExpand = hasLiveShellOutput || hasCard'),
  'timeline tool cards must auto-expand live shell output while other status changes stay compact');
  // 展开态派生腿（恢复）：本 PR 删掉了 `conversationView.includes('const expanded
  // = running || open;')` 与 `displayExpanded = hasLiveShellOutput || expanded`
  // 两条派生钉，且没有留下任何行为级替代——自动展开触发从 live-shell 放宽到
  // 含 hasCard 之后，就再没有断言说明这个放宽是有意的。这里把真实派生源码
  // （isRunning → hasCard / hasLiveShellOutput → shouldAutoExpand）整段切出来跑
  // 真值表：把 `isRunning` 条件去掉、去掉 output 判空、或把 hasCard 的
  // `state === 'done'` 放宽成任意状态，都会让下面的期望变红。
  const deriveStart = toolRenderers.indexOf("const isRunning = item.state === 'running';");
  const deriveEndMarker = 'const shouldAutoExpand = hasLiveShellOutput || hasCard;';
  const deriveEnd = toolRenderers.indexOf(deriveEndMarker, deriveStart);
  assert.ok(
    deriveStart > 0 && deriveEnd > deriveStart,
    'the tool-card expansion derivation must stay extractable from tool-renderers.jsx',
  );
  const deriveSource = toolRenderers.slice(deriveStart, deriveEnd + deriveEndMarker.length);
  // The derived value must actually drive the expansion state (otherwise the
  // derivation above could be computed and silently dropped).
  assert.ok(
    toolRenderers.includes('const [expanded, setExpanded] = useState(shouldAutoExpand);')
      && toolRenderers.includes('if (shouldAutoExpand) {')
      && toolRenderers.includes('}, [shouldAutoExpand]);'),
    'the derived auto-expand signal must seed the card expansion state and re-expand once it turns true',
  );
  const { isShellExecutionTool } = await import(
    pathToFileURL(path.join(root, 'src', 'shared', 'shell-tools.mjs')).href
  );
  const toolCommon = readFileSync(path.join(root, 'src', 'features', 'tools', 'tool-common.jsx'), 'utf8');
  assert.ok(
    toolCommon.includes("const isWeatherTool = (name) => name === 'mcp_weather_get_weather';")
      && toolCommon.includes("const isStockQuoteTool = (name) => name === 'mcp_iwencai_hithink_market_query';"),
    'the weather/stock card predicates must keep their single-source definitions',
  );
  const deriveAutoExpand = new Function('item', 'deps', `
    const {
      isWeatherTool, isStockQuoteTool, isShellExecutionTool,
      computerUseScreenshotForItem, useShellTaskCancel,
      useComputerUseToolCardEnabled, t,
    } = deps;
    ${deriveSource}
    // hasLiveShellOutput is a truthy expression, not a boolean: the card only
    // ever consumes its truthiness (useState(shouldAutoExpand) and
    // if (shouldAutoExpand)), so the truth table below is about truthiness.
    return Boolean(shouldAutoExpand);
  `);
  const autoExpand = (item, computerUseFeatureEnabled = true) => deriveAutoExpand(item, {
    isWeatherTool: (name) => name === 'mcp_weather_get_weather',
    isStockQuoteTool: (name) => name === 'mcp_iwencai_hithink_market_query',
    isShellExecutionTool,
    computerUseScreenshotForItem: (it, enabled) => (
      it && it.name === 'computer_use' && it.state === 'done' && enabled ? '/tmp/shot.png' : null
    ),
    useShellTaskCancel: () => ({ cancelling: false, cancelError: null, cancel: () => {} }),
    useComputerUseToolCardEnabled: () => computerUseFeatureEnabled,
    t: {},
  });
  assert.equal(autoExpand({ name: 'bash', state: 'running', liveOutput: 'partial' }), true, 'a running shell tool with live output expands');
  assert.equal(autoExpand({ name: 'bash', state: 'running', output: 'partial' }), true, 'a running shell tool with an output body expands');
  assert.equal(autoExpand({ name: 'bash', state: 'running' }), false, 'a running shell tool with no output yet stays compact');
  assert.equal(autoExpand({ name: 'bash', state: 'done', output: 'done' }), false, 'a finished shell tool must not auto-expand');
  assert.equal(autoExpand({ name: 'read', state: 'running', liveOutput: 'x' }), false, 'non-shell tools never auto-expand on live output');
  assert.equal(autoExpand({ name: 'mcp_weather_get_weather', state: 'done' }), true, 'a finished weather card expands directly');
  assert.equal(autoExpand({ name: 'mcp_weather_get_weather', state: 'running' }), false, 'a weather card that is not done yet stays compact');
  assert.equal(autoExpand({ name: 'mcp_iwencai_hithink_market_query', state: 'done' }), true, 'a finished stock card expands directly');
  assert.equal(autoExpand({ name: 'computer_use', state: 'done', output: '{}' }), true, 'a finished computer_use screenshot card expands');
  assert.equal(autoExpand({ name: 'computer_use', state: 'done', output: '{}' }, false), false, 'the screenshot card stays compact while the feature is disabled');
  assert.ok(toolRenderers.includes('<QuestionChoiceCard'),
    'DeepSeek request_user_input must use the shared Codex-style choice card');
  assert.ok(toolRenderers.includes('isFreeTextPlaceholderOption')
    && userInputShared.includes('allowOther: true')
    && userInputShared.includes('!isFreeTextPlaceholderOption(option)'),
  'free-text questions must not render duplicate Other placeholder choices (custom box pinned open, so the placeholder filter is unconditional)');
  assert.ok(toolRenderers.includes('otherPlaceholder={t.uiToolRender.other}'),
    'DeepSeek and Codex question cards must use the same free-text placeholder');
  assert.ok(questionChoiceCard.includes("type={question.multiSelect ? 'checkbox' : 'radio'}")
    && questionChoiceCard.includes('onClick={submit}'),
  'the shared card must expose explicit radio/checkbox choices and an explicit submit action');
  // The "view raw data" copy fallback has been consolidated into dict.zh.uiConversation.viewRaw.
  const conversationZhDict = readFileSync(path.join(root, 'src', 'shared', 'i18n', 'zh.js'), 'utf8');
  assert.ok(conversationView.includes('c.viewRaw') && conversationZhDict.includes("viewRaw:'查看原始数据'"),
    'model-facing compacted payloads must be secondary diagnostic details');
  // Steered mid-turn messages are not turn admissions: they must never
  // consume a timing record or inherit a phantom lifecycle. Live repros
  // (#308): a naturally queued steer showed an "interrupted" badge, and the
  // parked-steer resume continuation can log an orphan user_start whose
  // assistant_done attaches to the original turn id.
  const steerBadgeCases = [
    {
      label: 'one completed pair (real disk shape, no ui_turn_index)',
      timelineEvents: [
        { turn_id: 't0', event: 'user_start', timestamp: 100 },
        { turn_id: 't0', event: 'assistant_done', timestamp: 200, status: 'Completed' },
      ],
      expectedSteered: 'Completed',
    },
    {
      label: 'orphan resume user_start without its own terminal',
      timelineEvents: [
        { turn_id: 't0', event: 'user_start', timestamp: 100 },
        { turn_id: 't0', event: 'assistant_done', timestamp: 200, status: 'Completed' },
        { turn_id: 't1', event: 'user_start', timestamp: 300 },
      ],
      expectedSteered: 'Completed',
    },
    {
      label: 'genuine stop during the continuation inherits the honest interrupted terminal',
      timelineEvents: [
        { turn_id: 't0', event: 'user_start', timestamp: 100 },
        { turn_id: 't1', event: 'user_start', timestamp: 300 },
        { turn_id: 't1', event: 'assistant_done', timestamp: 400, status: 'Interrupted' },
      ],
      expectedSteered: 'Interrupted',
    },
  ];
  for (const steerCase of steerBadgeCases) {
    const steeredProjection = projectDeepSeekConversation({
      chatItems: [
        { id: 20, type: 'user', text: '总结战国七雄的兴衰历史' },
        { id: 21, type: 'assistant', text: 'seg1', html: '<p>seg1</p>' },
        { id: 22, type: 'user', text: '以秦国为主', steeredMidTurn: true },
        { id: 23, type: 'assistant', text: 'seg2', html: '<p>seg2</p>' },
      ],
      busy: false,
      thinking: null,
      sessionId: 'session-steer',
      timelineEvents: steerCase.timelineEvents,
    });
    assert.equal(steeredProjection.turns.length, 2, `steered message still renders as its own visual turn (${steerCase.label})`);
    assert.ok(
      !steeredProjection.turns[0].lifecycleKnown && !steeredProjection.turns[0].completedAt,
      `the run head carries no badge once the terminal moved to the tail (${steerCase.label})`,
    );
    assert.equal(steeredProjection.turns[1].status, steerCase.expectedSteered, `the run tail shows the engine turn's terminal (${steerCase.label})`);
  }

  // While the turn is still running, the admitted turn's user_start has no
  // assistant_done yet — and its own response segment has already finished,
  // so the queue/continuation has nothing to do with it: NO badge at all
  // (live repro: it badged "interrupted" during a steered continuation and
  // only flipped to completed at the end; "processing" was equally wrong).
  const inFlightProjection = projectDeepSeekConversation({
    chatItems: [
      { id: 30, type: 'user', text: '总结战国七雄的兴衰历史' },
      { id: 31, type: 'assistant', text: 'seg1', html: '<p>seg1</p>' },
      { id: 32, type: 'user', text: '以秦国为主', steeredMidTurn: true },
      { id: 33, type: 'assistant', text: 'seg2', html: '<p>seg2</p>', streaming: true },
    ],
    busy: true,
    thinking: { active: true, phase: 'thinking', startedAt: 123456 },
    sessionId: 'session-steer-live',
    timelineEvents: [
      // Live records carry ui_turn_index (the frontend stamps it when the
      // turn starts; authoritative refreshes backfill it within the open
      // window) — the primary matching path is what runs while busy.
      { turn_id: 't0', event: 'user_start', timestamp: 100, ui_turn_index: 0 },
    ],
  });
  assert.ok(
    !inFlightProjection.turns[0].lifecycleKnown && !inFlightProjection.turns[0].completedAt && !inFlightProjection.turns[0].error,
    'an in-flight turn renders no status footer at all while the session is busy',
  );
  assert.equal(inFlightProjection.turns[1].status, 'running', 'the trailing steered turn stays the active one');

  // Older terminals must not stick to a queue in flight: an earlier turn's
  // Completed/Interrupted belongs to that turn only — while a new engine turn
  // runs with a steered queue, its turns show nothing until their own
  // terminal (live feedback: every queue's previous turn inherited the first
  // terminal ever seen).
  const stickyProjection = projectDeepSeekConversation({
    chatItems: [
      { id: 40, type: 'user', text: '更早的问题' },
      { id: 41, type: 'assistant', text: 'done seg', html: '<p>done</p>' },
      { id: 42, type: 'user', text: '本轮问题' },
      { id: 43, type: 'assistant', text: 'seg1', html: '<p>seg1</p>' },
      { id: 44, type: 'user', text: '本轮排队', steeredMidTurn: true },
      { id: 45, type: 'assistant', text: 'seg2', html: '<p>seg2</p>', streaming: true },
    ],
    busy: true,
    thinking: { active: true, phase: 'thinking', startedAt: 123456 },
    sessionId: 'session-steer-sticky',
    timelineEvents: [
      { turn_id: 'old', event: 'user_start', timestamp: 10, ui_turn_index: 0 },
      { turn_id: 'old', event: 'assistant_done', timestamp: 20, status: 'Completed', ui_turn_index: 0 },
      { turn_id: 'now', event: 'user_start', timestamp: 100, ui_turn_index: 1 },
    ],
  });
  assert.equal(stickyProjection.turns[0].status, 'Completed', 'the earlier turn keeps its own terminal');
  assert.ok(
    !stickyProjection.turns[1].lifecycleKnown && !stickyProjection.turns[1].completedAt,
    'the running turn inherits no old terminal while busy',
  );
  assert.equal(
    stickyProjection.turns[2].status, 'running',
    'the trailing steered queue runs (no inherited old terminal badge)',
  );

  assert.ok(
    conversationView.includes('const assistantRowVisible = running || presentation.length > 0 || assistantFooterVisible;')
      && conversationView.includes('{assistantRowVisible && ('),
    'a turn with no assistant content must not render an avatar-only row (steered message sandwiched between consecutive injections)',
  );

  assert.ok(conversationView.includes('turn.userError')
    && conversationView.includes('technicalDetails')
    && conversationView.includes('turn.userError.technicalDetail'),
  'timeline terminal errors must render friendly model-service errors with optional technical details');
  assert.ok(conversationView.includes("closest('a[href]')")
    && conversationView.includes('event.preventDefault()')
    && conversationView.includes('onOpenExternal(external)'),
  'conversation markdown links must not navigate the application webview');
  assert.ok(conversationView.includes("String(tool.name || '').trim() || 'web_search'")
    && conversationView.includes("String(tool.name || '').trim() || 'fetch_url'")
    && conversationView.includes('title={toolName}'),
  'search and fetch cards must preserve their actual tool names instead of translated titles');
  assert.ok(!conversationView.includes('`搜索“${query.length') && !conversationView.includes('`抓取 ${details.target}`'),
    'search and fetch tool names must not be replaced by Chinese action phrases');
  // ToolGroup 的运行契约（round-10 审）：mount 时以 running 初始化、运行
  // 起步一次性自动展开（wasRunning 渲染期闩），此后尊重用户手动收起——
  // 不再随 running 收尾自动收起。运行中的 auto-open 闩是 ToolGroup 独有
  // 形态，pin 住它的存在；其余组仍用 useState(false) 的纯用户态。
  assert.ok(conversationView.includes('const [open, setOpen] = useState(running);')
    && conversationView.includes('const [wasRunning, setWasRunning] = useState(running);')
    && conversationView.includes('if (running && !wasRunning) {\n    setWasRunning(true);\n    setOpen(true);\n  }'),
  'tool groups must keep the full one-shot running-onset auto-expand latch body (both setWasRunning and setOpen) and honor user collapse afterwards');
  assert.ok(chatView.includes('const transition = transitionConversationScrollState({')
    && chatView.includes('autoScrollRef.current = transition.following'),
    'DeepSeek streaming must pause auto-follow while the user reads history');
  assert.ok(chatView.includes('previousScrollHeight: lastScrollHeightRef.current')
    && chatView.includes('lastScrollHeightRef.current = transition.scrollHeight'),
    'a shrink-induced scrollTop clamp must not be mistaken for the user browsing history');
  assert.ok(chatView.includes('useConversationBottomFollower({')
    && conversationScroll.includes('startConversationBottomFollower({')
    && conversationScroll.includes('isFollowing: () => autoScrollRef.current')
    && conversationScroll.includes('onMeasured: () => {'),
    'bottom-following conversations must recover after delayed layout and window visibility changes');

  console.log('deepseek_conversation_timeline: ok');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
