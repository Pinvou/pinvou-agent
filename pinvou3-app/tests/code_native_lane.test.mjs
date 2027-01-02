#!/usr/bin/env node
// code-native-lane.js 的纯逻辑回归：chat:* 事件推进、SavedSession hydration、投影。
// 风格对齐 deepseek_conversation_timeline.test.mjs：把模块复制到临时 type:module 目录再导入。
import assert from 'node:assert/strict';
import { cpSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { runInNewContext } from 'node:vm';

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.join(here, '..');
const temp = mkdtempSync(path.join(tmpdir(), 'pinvou3-code-native-lane-'));
writeFileSync(path.join(temp, 'package.json'), '{"type":"module"}\n');
mkdirSync(path.join(temp, 'features', 'conversation'), { recursive: true });
mkdirSync(path.join(temp, 'features', 'codex'), { recursive: true });
mkdirSync(path.join(temp, 'features', 'multiagent'), { recursive: true });
mkdirSync(path.join(temp, 'shared'), { recursive: true });
for (const file of ['conversation-model.js', 'deepseek-conversation.js', 'model-recovery.js']) {
  copyFileSync(path.join(root, 'src', 'features', 'conversation', file), path.join(temp, 'features', 'conversation', file));
}
copyFileSync(path.join(root, 'src', 'features', 'codex', 'code-native-lane.js'), path.join(temp, 'features', 'codex', 'code-native-lane.js'));
copyFileSync(path.join(root, 'src', 'features', 'codex', 'acp-state.js'), path.join(temp, 'features', 'codex', 'acp-state.js'));
copyFileSync(path.join(root, 'src', 'features', 'multiagent', 'spawn-aggregation.mjs'), path.join(temp, 'features', 'multiagent', 'spawn-aggregation.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'internal-message.mjs'), path.join(temp, 'shared', 'internal-message.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'shell-tools.mjs'), path.join(temp, 'shared', 'shell-tools.mjs'));
copyFileSync(path.join(root, 'src', 'shared', 'path-utils.js'), path.join(temp, 'shared', 'path-utils.js'));

copyFileSync(path.join(root, 'src', 'shared', 'i18n.js'), path.join(temp, 'shared', 'i18n.js'));
cpSync(path.join(root, 'src', 'shared', 'i18n'), path.join(temp, 'shared', 'i18n'), { recursive: true });
for (const file of ['memory-refusal.js', 'memory-refusal.mjs']) {
  copyFileSync(path.join(root, 'src', 'shared', file), path.join(temp, 'shared', file));
}

try {
  const {
    applyNativeChatEvent,
    appendLocalUserMessage,
    appendNativeSystemItem,
    composeNativePlanMarkdown,
    createNativeLane,
    hydrateNativeLane,
    loadNativeSessionLaneSnapshot,
    parseNativePlanSnapshot,
    projectNativeLane,
    removeLocalUserMessage,
  } = await import(`${pathToFileURL(path.join(temp, 'features', 'codex', 'code-native-lane.js')).href}?t=${Date.now()}`);
  const {
    isCompactionCheckpointBlocks,
    isGeneratedCompactionCheckpointBlocks,
    isInternalRuntimeUserMessage,
    isInternalUserMessage,
  } = await import(`${pathToFileURL(path.join(temp, 'shared', 'internal-message.mjs')).href}?t=${Date.now()}`);
  const classicContext = { window: {} };
  runInNewContext(readFileSync(path.join(root, 'src', 'shared', 'bridge-messages.js'), 'utf8'), classicContext);
  const classicMessages = classicContext.window.PinvouBridgeMessages;
  const literalTagBeforeTrailingProvenance = [
    'internal runtime body quotes an earlier literal tag:',
    '<turn_meta>',
    'literal example only',
    '</turn_meta>',
    'internal payload continues',
    '<turn_meta>',
    'Input provenance: runtime (non-authoritative)',
    '</turn_meta>',
  ].join('\n');
  const ordinaryLiteralTagMention = [
    'Please explain this literal metadata example:',
    '<turn_meta>',
    'Input provenance: runtime (non-authoritative)',
    '</turn_meta>',
    'This trailing sentence is ordinary user text.',
  ].join('\n');
  assert.equal(isInternalRuntimeUserMessage(literalTagBeforeTrailingProvenance), true,
    'ESM classifier must use the final trailing turn_meta provenance');
  assert.equal(classicMessages.isInternalRuntimeUserMessage(literalTagBeforeTrailingProvenance), true,
    'classic classifier must agree on the final trailing turn_meta provenance');
  assert.equal(isInternalRuntimeUserMessage(ordinaryLiteralTagMention), false,
    'ESM classifier must preserve a literal tag mention followed by user text');
  assert.equal(classicMessages.isInternalRuntimeUserMessage(ordinaryLiteralTagMention), false,
    'classic classifier must preserve the same literal tag mention');
  assert.equal(isInternalUserMessage([{ type: 'text', text: ordinaryLiteralTagMention }]), false,
    'ordinary user text must remain displayable at message level');
  assert.equal(classicMessages.isInternalUserMessage([{ type: 'text', text: ordinaryLiteralTagMention }]), false,
    'classic message-level classifier must agree that ordinary text is visible');

  // CodeWhale compaction checkpoint: the summary is committed into history as
  // role=user with an engine-written provenance block. Both classifiers must
  // agree on the structural reading (CodeWhale history_recognition.rs): only
  // the stamped form is engine-written beyond doubt, so only it is internal.
  const checkpointSummaryText = [
    'Another language model started to solve this problem and produced a summary of its thinking process.',
    '',
    '## Task',
    'Keep the compaction fixture short.',
  ].join('\n');
  const checkpointProvenanceText = '<!-- codewhale.compaction-checkpoint.v1 -->';
  const stampedCheckpointBlocks = [
    { type: 'text', text: checkpointSummaryText },
    { type: 'text', text: checkpointProvenanceText },
  ];
  const checkpointParity = [
    ['stamped carrier reads as the generated checkpoint', stampedCheckpointBlocks,
      { loose: true, generated: true, internal: true }],
    ['bare header (pasted handoff or pre-stamp carrier) stays user content', [{ type: 'text', text: checkpointSummaryText }],
      { loose: true, generated: false, internal: false }],
    ['pre-v0.9.6 legacy summary marker is a loose checkpoint', [{ type: 'text', text: 'Conversation Summary (Auto-Generated)\nolder carrier' }],
      { loose: true, generated: false, internal: false }],
    ['forged provenance block is not a checkpoint', [
      { type: 'text', text: checkpointSummaryText },
      { type: 'text', text: `${checkpointProvenanceText} (pasted)` },
    ], { loose: false, generated: false, internal: false }],
    ['extra block after the provenance is not a checkpoint', [...stampedCheckpointBlocks, { type: 'text', text: 'one more block' }],
      { loose: false, generated: false, internal: false }],
    ['non-text leading block is not a checkpoint', [{ type: 'image', source: { type: 'base64', data: 'x' } }, ...stampedCheckpointBlocks],
      { loose: false, generated: false, internal: false }],
    ['cache-control-stamped text block is not a checkpoint (the foundation requires cache_control: None)', [
      { type: 'text', text: checkpointSummaryText, cache_control: { type: 'ephemeral' } },
      { type: 'text', text: checkpointProvenanceText },
    ], { loose: false, generated: false, internal: false }],
    ['header quoted mid-text is not a checkpoint', [{ type: 'text', text: `Please explain the phrase: ${checkpointSummaryText}` }],
      { loose: false, generated: false, internal: false }],
  ];
  for (const [label, blocks, expected] of checkpointParity) {
    assert.equal(isCompactionCheckpointBlocks(blocks), expected.loose, `ESM loose predicate: ${label}`);
    assert.equal(isGeneratedCompactionCheckpointBlocks(blocks), expected.generated, `ESM generated predicate: ${label}`);
    assert.equal(isInternalUserMessage(blocks), expected.internal, `ESM message classifier: ${label}`);
    assert.equal(classicMessages.isCompactionCheckpointBlocks(blocks), expected.loose, `classic loose predicate: ${label}`);
    assert.equal(classicMessages.isGeneratedCompactionCheckpointBlocks(blocks), expected.generated, `classic generated predicate: ${label}`);
    assert.equal(classicMessages.isInternalUserMessage(blocks), expected.internal, `classic message classifier: ${label}`);
  }

  const { ensureLanguage } = await import(pathToFileURL(path.join(temp, 'shared', 'i18n.js')).href);
  await ensureLanguage('en');
  for (const [status, error, settled] of [['Interrupted', null, 'cancelled'], ['Failed', 'network failure', 'stopped'], ['Completed', null, 'recovered']]) {
    const waiting = createNativeLane();
    appendLocalUserMessage(waiting, 'native recovery probe');
    applyNativeChatEvent(waiting, 'chat:turn_started', { turn_id: 'recovery-turn' });
    const options = { language: 'en' };
    applyNativeChatEvent(waiting, 'chat:transient_error', { error: 'Rate limit exceeded: fixture', model_recovery: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000, operation_id: 'recovery-call' } }, options);
    assert.ok(waiting.items.some(item => item.modelRecovery?.state === 'waiting'));
    applyNativeChatEvent(waiting, 'chat:done', { status, error }, options);
    const receiptItem = waiting.items.find(item => item.modelRecovery);
    assert.equal(receiptItem.modelRecovery.state, settled);
    assert.ok(!JSON.stringify(projectNativeLane(waiting, 'recovery-session', options)).includes('Next attempt'));
  }

  // ── 发送 + 流式回合 ─────────────────────────────────────────────
  const lane = createNativeLane();
  appendLocalUserMessage(lane, '修复登录页样式');
  assert.equal(lane.busy, true, '乐观插入后即 busy');
  assert.equal(lane.timeline.filter(event => event.event === 'user_start').length, 1);

  // turn_started 不重复记录起点（60 秒内复用乐观插入的 user_start）。
  applyNativeChatEvent(lane, 'chat:turn_started', { session_id: 's1', turn_id: 't1' });
  assert.equal(lane.timeline.filter(event => event.event === 'user_start').length, 1);

  applyNativeChatEvent(lane, 'chat:reasoning_start', { session_id: 's1' });
  applyNativeChatEvent(lane, 'chat:reasoning_delta', { session_id: 's1', text: '先看代码' });
  applyNativeChatEvent(lane, 'chat:reasoning_done', { session_id: 's1' });
  applyNativeChatEvent(lane, 'chat:delta', { session_id: 's1', text: '好的，' });
  applyNativeChatEvent(lane, 'chat:delta', { session_id: 's1', text: '我来处理' });
  applyNativeChatEvent(lane, 'chat:tool_start', { session_id: 's1', id: 'call-1', name: 'exec_shell', args: { command: 'ls' } });
  assert.equal(lane.thinking.phase, 'tool');
  applyNativeChatEvent(lane, 'chat:tool_end', { session_id: 's1', id: 'call-1', success: true, output: 'a.txt' });
  applyNativeChatEvent(lane, 'chat:usage', { session_id: 's1', input_tokens: 1234, context_window: 64000 });
  applyNativeChatEvent(lane, 'chat:done', { session_id: 's1', status: 'Completed' });

  assert.equal(lane.busy, false, 'done 后结束 busy');
  assert.equal(lane.tokens.input, 1234);
  assert.equal(lane.tokens.max, 64000, 'chat:usage writes context_window to tokens.max');
  // Missing context_window preserves the previous maximum.
  applyNativeChatEvent(lane, 'chat:usage', { session_id: 's1', input_tokens: 2000 });
  assert.equal(lane.tokens.input, 2000);
  assert.equal(lane.tokens.max, 64000, 'missing context_window preserves the previous maximum');
  // 逐请求占用口径（context_input_tokens：最后一次父请求的 reported input）
  // 优先于累计口径 input_tokens（turn 内多请求求和，工具轮会超真实占用）；
  // 字段缺失时回落累计口径（旧引擎/降级远端不变）。
  applyNativeChatEvent(lane, 'chat:usage', { session_id: 's1', input_tokens: 90000, context_input_tokens: 2100 });
  assert.equal(lane.tokens.input, 2100, 'context_input_tokens takes precedence over the cumulative aggregate');
  applyNativeChatEvent(lane, 'chat:usage', { session_id: 's1', input_tokens: 2200, context_input_tokens: null });
  assert.equal(lane.tokens.input, 2200, 'null context_input_tokens falls back to the aggregate');
  const projection = projectNativeLane(lane, 's1');
  assert.equal(projection.turns.length, 1, '单 user 回合聚成一个 turn');
  const [turn] = projection.turns;
  assert.equal(turn.userText, '修复登录页样式');
  assert.equal(turn.status, 'Completed');
  const assistantItems = turn.items.filter(item => item.type === 'agent_message');
  assert.equal(assistantItems[0].legacyItem.text, '好的，我来处理', 'delta 累积成完整文本');
  const toolItems = turn.items.filter(item => item.type === 'command_execution');
  assert.equal(toolItems.length, 1, 'exec_shell 归类为 command_execution');
  assert.equal(toolItems[0].status, 'completed');
  const reasoningItems = turn.items.filter(item => item.type === 'reasoning');
  assert.equal(reasoningItems[0].text, '先看代码');

  // ── agent 启动失败：tool_end 的完成态与成功态必须分别保留 ────────────
  const failedAgentLane = createNativeLane();
  applyNativeChatEvent(failedAgentLane, 'chat:tool_start', {
    session_id: 'agent-live',
    id: 'agent-call-failed',
    name: 'agent',
    args: { action: 'start', prompt: '「国际AI新闻采集」只读调研' },
  });
  applyNativeChatEvent(failedAgentLane, 'chat:tool_end', {
    session_id: 'agent-live',
    id: 'agent-call-failed',
    name: 'agent',
    success: false,
    output: 'Error: write-scope contention with agent_6282bd07',
  });
  const failedAgentLive = failedAgentLane.items.find(item => item.toolId === 'agent-call-failed');
  assert.equal(failedAgentLive.state, 'done', 'tool 调用已收口，不应残留执行中');
  assert.equal(failedAgentLive.success, false, '失败事实必须独立于完成态保留');

  // ── 产品专家模式关闭时，底座裸 agent 仍是事实委派 ────────────────
  // 底座允许省略 action/profile（缺省 action=start）。这类调用不能因为
  // Pinvou 专家名册未开启而折进普通工具组，否则卡片与 transcript 入口会消失。
  const bareAgentLane = createNativeLane();
  appendLocalUserMessage(bareAgentLane, '向子智能体问你好');
  applyNativeChatEvent(bareAgentLane, 'chat:tool_start', {
    session_id: 'bare-agent-session',
    id: 'bare-agent-call',
    name: 'agent',
    args: { prompt: '向子智能体问你好' },
  });
  applyNativeChatEvent(bareAgentLane, 'chat:tool_end', {
    session_id: 'bare-agent-session',
    id: 'bare-agent-call',
    name: 'agent',
    success: true,
    output: '{"agent_id":"agent_1234"}',
  });
  applyNativeChatEvent(bareAgentLane, 'chat:done', {
    session_id: 'bare-agent-session',
    status: 'Completed',
  });
  const bareAgentTurn = projectNativeLane(bareAgentLane, 'bare-agent-session').turns[0];
  const bareAgentPresentation = bareAgentTurn.presentation.find(
    item => item.legacyItem?.toolId === 'bare-agent-call',
  );
  assert.equal(bareAgentPresentation?.type, 'tool', '裸 agent spawn 必须保持为一等子智能体卡');
  assert.equal(
    bareAgentTurn.presentation.some(item => (
      item.type === 'tool_group'
      && item.items.some(child => child.legacyItem?.toolId === 'bare-agent-call')
    )),
    false,
    '裸 agent spawn 不得折入默认收起的普通工具组',
  );

  // ── 选择确认卡：请求 → 提交后 tool_end 收口 ─────────────────────
  const lane2 = createNativeLane();
  applyNativeChatEvent(lane2, 'chat:tool_start', { session_id: 's2', id: 'call-9', name: 'request_user_input', args: {} });
  assert.equal(lane2.items.some(item => item.type === 'tool'), false, 'request_user_input 不出工具卡');
  applyNativeChatEvent(lane2, 'chat:user_input_required', {
    session_id: 's2',
    id: 'call-9',
    questions: [{ id: 'q1', header: '方案', question: '选哪个？', options: [{ label: 'A' }, { label: 'B' }] }],
  });
  const card = lane2.items.find(item => item.type === 'user_input');
  assert.equal(card.resolved, false);
  assert.equal(lane2.items.filter(item => item.type === 'user_input').length, 1);
  // 重复事件不重复出卡。
  applyNativeChatEvent(lane2, 'chat:user_input_required', { session_id: 's2', id: 'call-9', questions: [{ id: 'q1' }] });
  assert.equal(lane2.items.filter(item => item.type === 'user_input').length, 1);
  applyNativeChatEvent(lane2, 'chat:tool_end', { session_id: 's2', id: 'call-9', success: true, output: '' });
  assert.equal(card.resolved, true);
  assert.equal(card.cardState, 'submitted');
  // 已收口（resolved）的卡片再收到同 id 事件（历史快照误标后 pending 恢复）→
  // 重置为 active，让用户仍能选择（对应「切回显示已提交无法选择」的修复）。
  applyNativeChatEvent(lane2, 'chat:user_input_required', { session_id: 's2', id: 'call-9', questions: [{ id: 'q1' }] });
  assert.equal(card.resolved, false, '误标/历史快照卡片被 pending 恢复重置为 active');
  assert.equal(card.cardState, 'active');

  // ── 发送失败回滚 ────────────────────────────────────────────────
  const lane3 = createNativeLane();
  const rollbackId = appendLocalUserMessage(lane3, '这条发不出去');
  removeLocalUserMessage(lane3, rollbackId);
  assert.equal(lane3.items.length, 0);
  assert.equal(lane3.timeline.length, 0, 'user_start 一并回滚');
  assert.equal(lane3.busy, false);

  // ── hydration：SavedSession messages → items ────────────────────
  const lane4 = createNativeLane();
  hydrateNativeLane(lane4, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '写个脚本' }] },
      {
        role: 'assistant',
        content: [
          { type: 'thinking', thinking: '先想目录结构' },
          { type: 'text', text: '好的' },
          { type: 'tool_use', id: 'c1', name: 'write_file', input: { path: 'a.sh' } },
        ],
      },
      { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'c1', content: 'ok' }] },
      { role: 'assistant', content: [{ type: 'text', text: '已完成' }] },
      {
        role: 'assistant',
        content: [{ type: 'tool_use', id: 'c2', name: 'request_user_input', input: { questions: [{ id: 'q', header: 'H' }] } }],
      },
      { role: 'user', content: [{ type: 'tool_result', tool_use_id: 'c2', content: 'answers', is_error: false }] },
    ],
  }, [
    { turn_id: 't1', event: 'user_start', timestamp: 1000 },
    { turn_id: 't1', event: 'assistant_done', timestamp: 2000, status: 'Completed', usage: { input_tokens: 10, output_tokens: 5, context_window: 64000 } },
    // Hydration must prefer the unpaired compaction snapshot over the older completed turn.
    { turn_id: 'context-snapshot-3000', event: 'context_snapshot', timestamp: 3000, usage: { input_tokens: 4, context_window: 64000 } },
  ]);
  assert.equal(lane4.hydrated, true);
  assert.equal(lane4.busy, false, '无 live 痕迹时 hydration 不恢复 busy');
  assert.equal(lane4.tokens.input, 4, 'hydration restores the latest context snapshot');
  assert.equal(lane4.tokens.max, 64000, 'hydration restores the context-window denominator');
  // Adjacent text blocks are separate markdown blocks: hydration joins them
  // with a blank line so a table after prose still parses, and a textless
  // block renders nothing instead of the literal string "undefined".
  const laneJoin = createNativeLane();
  hydrateNativeLane(laneJoin, {
    messages: [
      { role: 'assistant', content: [{ type: 'text', text: 'Summary:' }, { type: 'text', text: '| a | b |\n|---|---|' }] },
      { role: 'assistant', content: [{ type: 'text' }] },
    ],
  }, []);
  assert.deepEqual(
    laneJoin.items.filter(item => item.type === 'assistant').map(item => item.text),
    ['Summary:\n\n| a | b |\n|---|---|'],
  );
  // A live chat:usage that landed before hydration finished is newer than the on-disk
  // snapshot; hydration must not roll it back.
  const lane4live = createNativeLane();
  applyNativeChatEvent(lane4live, 'chat:usage', { session_id: 's4live', input_tokens: 5000, context_window: 64000 });
  hydrateNativeLane(lane4live, { messages: [] }, [
    { turn_id: 't1', event: 'assistant_done', timestamp: 2000, status: 'Completed', usage: { input_tokens: 10, context_window: 64000 } },
  ]);
  assert.equal(lane4live.tokens.input, 5000, 'hydration keeps live usage over the stale snapshot');
  const hydrated = projectNativeLane(lane4, 's4');
  assert.equal(hydrated.turns.length, 1);
  assert.equal(hydrated.turns[0].status, 'Completed', 'timeline 事件驱动回合状态');
  const hydratedTool = lane4.items.find(item => item.type === 'tool' && item.toolId === 'c1');
  assert.equal(hydratedTool.state, 'done');
  assert.equal(hydratedTool.output, 'ok');
  assert.equal(hydratedTool.success, true);
  const hydratedInput = lane4.items.find(item => item.type === 'user_input');
  assert.equal(hydratedInput.resolved, true, '历史 request_user_input 还原为已处理卡');

  // ── hydrate 还原用户已选答案：单选 + 多选（multi_select 不塌缩）────
  const lane4d = createNativeLane();
  hydrateNativeLane(lane4d, {
    messages: [
      {
        role: 'assistant',
        content: [{
          type: 'tool_use', id: 'c3', name: 'request_user_input',
          input: { questions: [
            { id: 'q1', header: '语言', question: '用什么语言？', options: [{ label: 'Python', description: '' }, { label: 'Go', description: '' }], multi_select: false },
            { id: 'q2', header: '技能', question: '擅长哪些？', options: [{ label: '前端', description: '' }, { label: '后端', description: '' }, { label: '运维', description: '' }], multi_select: true },
          ] },
        }],
      },
      {
        role: 'user',
        content: [{
          type: 'tool_result', tool_use_id: 'c3', is_error: false,
          content: JSON.stringify({ answers: [
            { id: 'q1', label: 'Python', value: 'Python' },
            { id: 'q2', label: '前端', value: '前端' },
            { id: 'q2', label: '运维', value: '运维' },
          ] }),
        }],
      },
    ],
  }, []);
  const restoredInput = lane4d.items.find(item => item.type === 'user_input');
  assert.equal(restoredInput.resolved, true);
  assert.deepEqual(
    restoredInput.restoredAnswers,
    [
      { id: 'q1', label: 'Python', value: 'Python' },
      { id: 'q2', label: '前端', value: '前端' },
      { id: 'q2', label: '运维', value: '运维' },
    ],
    '单选/多选答案按 id 全量还原，multi_select 不塌缩为最后一项',
  );

  // ── hydrate 特殊 question id（constructor/toString/__proto__）不抛错 ──
  // question id 后端仅校验非空，这些保留属性名是合法输入；parseNativeUserAnswers
  // 用 Object.create(null) 分组后不得命中 Object.prototype（复核 P1）。
  for (const specialId of ['constructor', 'toString', '__proto__']) {
    const lane4s = createNativeLane();
    hydrateNativeLane(lane4s, {
      messages: [
        {
          role: 'assistant',
          content: [{
            type: 'tool_use', id: 'cs', name: 'request_user_input',
            input: { questions: [{ id: specialId, header: '选择', question: '选？', options: [{ label: 'A', description: '' }] }] },
          }],
        },
        {
          role: 'user',
          content: [{
            type: 'tool_result', tool_use_id: 'cs', is_error: false,
            content: JSON.stringify({ answers: [{ id: specialId, label: 'A', value: 'A' }] }),
          }],
        },
      ],
    }, []);
    const restoredSpecial = lane4s.items.find(item => item.type === 'user_input');
    assert.equal(restoredSpecial.resolved, true, `特殊 id "${specialId}" hydrate 不得抛错`);
    assert.deepEqual(
      restoredSpecial.restoredAnswers,
      [{ id: specialId, label: 'A', value: 'A' }],
      `特殊 id "${specialId}" 答案按 id 还原`,
    );
  }

  const hydratedReasoning = lane4.items.find(item => item.type === 'reasoning');
  assert.equal(hydratedReasoning.text, '先想目录结构');
  assert.equal(
    lane4.items.filter(item => item.type === 'assistant').map(item => item.text).join('|'),
    '好的|已完成',
  );

  const failedAgentHydratedLane = createNativeLane();
  hydrateNativeLane(failedAgentHydratedLane, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '采集 AI 新闻' }] },
      {
        role: 'assistant',
        content: [{
          type: 'tool_use',
          id: 'agent-call-hydrated-failed',
          name: 'agent',
          input: { action: 'start', prompt: '「国际AI新闻采集」只读调研' },
        }],
      },
      {
        role: 'user',
        content: [{
          type: 'tool_result',
          tool_use_id: 'agent-call-hydrated-failed',
          content: 'Error: write-scope contention with agent_6282bd07',
          is_error: true,
        }],
      },
    ],
  }, []);
  const failedAgentHydrated = failedAgentHydratedLane.items.find(
    item => item.toolId === 'agent-call-hydrated-failed',
  );
  assert.equal(failedAgentHydrated.state, 'done', '重开会话后失败工具卡仍是已收口状态');
  assert.equal(failedAgentHydrated.success, false, '重开会话后必须恢复 is_error 事实');

  // ── 切回正在跑的会话：hydration 保留 live busy ──────────────────
  applyNativeChatEvent(lane4, 'chat:turn_started', { session_id: 's4', turn_id: 't2' });
  assert.equal(lane4.busy, true);
  hydrateNativeLane(lane4, { messages: [] }, []);
  assert.equal(lane4.busy, true, '已有 live turn 时 hydration 不得清 busy');

  // ── hydration + live：内部运行时信封不上屏（对齐 bridge 过滤）─────
  const laneEnvelope = createNativeLane();
  const contextUpdateText = [
    '<context_update>',
    'Session context changed since it was pinned; the pinned system prompt is unchanged. Delta (+ added, - removed):',
    '- ## Skills',
    '- visual-design context from runtime',
    '</context_update>',
  ].join('\n');
  hydrateNativeLane(laneEnvelope, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '真实用户提问' }] },
      {
        role: 'user',
        content: [
          { type: 'text', text: [
            '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
            'This is an internal runtime event, not user input.',
            'child completion summary',
            '<codewhale:subagent.done>{"agent_id":"a1","status":"completed"}</codewhale:subagent.done>',
            '</codewhale:runtime_event>',
          ].join('\n') },
          { type: 'text', text: '<turn_meta>\nInput provenance: subagent_handoff (non-authoritative)\n</turn_meta>' },
        ],
      },
      {
        role: 'user',
        content: [
          { type: 'text', text: [
            '<codewhale:runtime_event kind="background_shell_completion" visibility="internal">',
            'internal shell completion payload',
            '</codewhale:runtime_event>',
          ].join('\n') },
          { type: 'text', text: '<turn_meta>\nInput provenance: shell_completion (non-authoritative)\n</turn_meta>' },
        ],
      },
      { role: 'user', content: [{ type: 'text', text: contextUpdateText }] },
      { role: 'user', content: [{ type: 'text', text: literalTagBeforeTrailingProvenance }] },
      { role: 'user', content: [
        { type: 'text', text: contextUpdateText },
        { type: 'text', text: '<turn_meta_unchanged />' },
        { type: 'text', text: 'code multi-block real user note' },
      ] },
      { role: 'user', content: [{ type: 'text', text: 'Explain the ordinary <context_update> tag.' }] },
      { role: 'user', content: [{ type: 'text', text: ordinaryLiteralTagMention }] },
      { role: 'assistant', content: [{ type: 'text', text: '父智能体汇总' }] },
    ],
  }, []);
  assert.ok(laneEnvelope.items.some(item => item.type === 'user' && item.text.includes('真实用户提问')),
    '真实用户消息仍渲染');
  assert.ok(!laneEnvelope.items.some(item => item.type === 'user' && item.text.includes('child completion summary')),
    'hydrate 必须隐藏 subagent 交接信封');
  assert.ok(!laneEnvelope.items.some(item => item.type === 'user' && item.text.includes('internal shell completion payload')),
    'hydrate 必须隐藏 shell 完成信封');
  assert.ok(!JSON.stringify(laneEnvelope.items).includes('codewhale:runtime_event'),
    'hydrate 内部信封 XML 不得进入 lane 展示');
  assert.ok(!JSON.stringify(laneEnvelope.items).includes('visual-design context from runtime'),
    'hydrate must hide canonical context updates');
  assert.ok(!JSON.stringify(laneEnvelope.items).includes('internal payload continues'),
    'hydrate must hide runtime content whose final turn_meta carries provenance');
  assert.ok(JSON.stringify(laneEnvelope.items).includes('code multi-block real user note'),
    'hydrate must retain ordinary text beside a canonical context update block');
  assert.ok(JSON.stringify(laneEnvelope.items).includes('Explain the ordinary <context_update> tag.'),
    'hydrate must retain an ordinary mention of the context-update tag');
  assert.ok(JSON.stringify(laneEnvelope.items).includes('This trailing sentence is ordinary user text.'),
    'hydrate must retain ordinary text after a literal turn_meta tag mention');

  // live 实时路径同样不上屏。
  const laneLiveEnvelope = createNativeLane();
  const liveChanged = applyNativeChatEvent(laneLiveEnvelope, 'chat:user_message', {
    session_id: 's-env',
    content: [
      '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
      'live child completion',
      '</codewhale:runtime_event>',
    ].join('\n'),
  });
  assert.equal(liveChanged, false, 'live 内部信封不产生可视变化');
  assert.equal(laneLiveEnvelope.items.some(item => item.type === 'user'), false,
    'live 内部信封不得 push 用户气泡');
  const liveContextChanged = applyNativeChatEvent(laneLiveEnvelope, 'chat:user_message', {
    session_id: 's-env',
    content: contextUpdateText,
  });
  assert.equal(liveContextChanged, false, 'live canonical context update must not create a visible change');
  const quotedContextChanged = applyNativeChatEvent(laneLiveEnvelope, 'chat:user_message', {
    session_id: 's-env',
    content: contextUpdateText + '\nPlease explain this literal context update.',
  });
  assert.equal(quotedContextChanged, true, 'quoted context update with user text must remain visible');
  assert.ok(JSON.stringify(laneLiveEnvelope.items).includes('Please explain this literal context update.'),
    'quoted context update must remain in the lane presentation');
  const trailingProvenanceChanged = applyNativeChatEvent(laneLiveEnvelope, 'chat:user_message', {
    session_id: 's-env',
    content: literalTagBeforeTrailingProvenance,
  });
  assert.equal(trailingProvenanceChanged, false,
    'live runtime content must use the final trailing turn_meta provenance');

  // hydrate 仅-provenance（无信封）遗留形态：白名单必须单独兜住。
  const laneProvenanceOnly = createNativeLane();
  hydrateNativeLane(laneProvenanceOnly, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '真实任务正文' }] },
      { role: 'user', content: [
        { type: 'text', text: '<turn_meta>\nInput provenance: shell_completion (non-authoritative)\n</turn_meta>' },
      ] },
      { role: 'assistant', content: [{ type: 'text', text: '父汇总' }] },
    ],
  }, []);
  assert.ok(laneProvenanceOnly.items.some(item => item.type === 'user' && item.text.includes('真实任务正文')),
    '真实任务正文仍渲染');
  assert.ok(!JSON.stringify(laneProvenanceOnly.items).includes('shell_completion'),
    '仅-provenance 内部消息不得进入 lane 展示');

  // ── hydration：CodeWhale 压缩检查点不是用户输入 ───────────────────
  // 底座把摘要以 role=user 提交进历史（带出处戳的载体）。重放不得把它渲染成
  // 用户气泡，而是在原位还原一条系统项（文案由渲染层按 compactPhase 取三语）；
  // 用户粘贴的摘要头（无戳、与旧版裸载体无法区分）仍是用户消息。
  const laneCheckpoint = createNativeLane();
  const bareHeaderHandoff = `${checkpointSummaryText}\n\nPlease continue from this pasted handoff.`;
  hydrateNativeLane(laneCheckpoint, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '修复登录页样式' }] },
      { role: 'assistant', content: [{ type: 'text', text: '第一步完成' }] },
      { role: 'user', content: stampedCheckpointBlocks },
      { role: 'assistant', content: [{ type: 'text', text: '压缩后继续' }] },
      { role: 'user', content: [{ type: 'text', text: bareHeaderHandoff }] },
      { role: 'assistant', content: [{ type: 'text', text: '接着做' }] },
    ],
  }, []);
  assert.deepEqual(
    laneCheckpoint.items.filter(item => item.type === 'user').map(item => item.text),
    ['修复登录页样式', bareHeaderHandoff],
    'stamped 载体不得成为用户气泡；粘贴的摘要头照旧是用户消息',
  );
  const checkpointNotices = laneCheckpoint.items.filter(item => item.type === 'system' && item.compactPhase === 'checkpoint');
  assert.equal(checkpointNotices.length, 1, '检查点原位还原恰好一条系统项');
  assert.equal(laneCheckpoint.items.indexOf(checkpointNotices[0]), 2, '系统项落在检查点在历史中的位置');
  assert.equal(checkpointNotices[0].text, '', '历史标记没有引擎统计文案可附');
  assert.equal(checkpointNotices[0].compactId, undefined, '历史标记不是实时压缩请求，不得被实时 start/cancel 对账逻辑认领');
  const checkpointProjection = projectNativeLane(laneCheckpoint, 's-checkpoint');
  assert.deepEqual(checkpointProjection.turns.map(turn => turn.userText),
    ['修复登录页样式', bareHeaderHandoff], '检查点不切出假轮次，投影后仍是两个用户 turn');
  assert.ok(checkpointProjection.turns[0].items.some(item => item.type === 'system_notice'
    && item.legacyItem && item.legacyItem.compactPhase === 'checkpoint'),
  '系统项进入前一轮的条目流，由 CodexAcpView 按 compactPhase 渲染');

  // ── hydration：request_user_input 的 tool_use 无 tool_result ──────
  // 快照可能落在 turn 进行中（底座 add_session_message 每次落盘）：此时
  // tool_use 尚无对应 tool_result，不能按历史恢复为 submitted（会误标并挡住
  // pending 恢复的 active 卡）——应跳过，由 chat:user_input_required 恢复。
  const lane4b = createNativeLane();
  hydrateNativeLane(lane4b, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '继续跑' }] },
      {
        role: 'assistant',
        content: [{ type: 'tool_use', id: 'c9', name: 'request_user_input', input: { questions: [{ id: 'q', header: 'H' }] } }],
      },
    ],
  }, []);
  assert.equal(lane4b.items.some(item => item.type === 'user_input'), false, '无 tool_result 的挂起提问不按历史恢复');
  // 随后 pending 恢复（get_pending_user_inputs → chat:user_input_required）出 active 卡。
  applyNativeChatEvent(lane4b, 'chat:user_input_required', {
    session_id: 's4b',
    id: 'c9',
    questions: [{ id: 'q', header: 'H', question: '选？', options: [{ label: 'A' }] }],
  });
  const pendingCard = lane4b.items.find(item => item.type === 'user_input');
  assert.equal(!!pendingCard, true);
  assert.equal(pendingCard.resolved, false);
  assert.equal(pendingCard.cardState, 'active');

  // ── remount 恢复的 active 卡超时/收口：tool_end 用 payload.name 兜底 ──
  // 恢复路径（pending → chat:user_input_required）没经过 tool_start，toolMeta
  // 缺失；tool_end 处理器若只看 toolMeta 会落入普通工具分支、卡片不收口。
  // 回归：300s 超时（success=false）后卡片进入 cancelled 终态。
  applyNativeChatEvent(lane4b, 'chat:tool_end', {
    session_id: 's4b',
    id: 'c9',
    name: 'request_user_input',
    success: false,
    output: '',
  });
  assert.equal(pendingCard.resolved, true, 'toolMeta 缺失时靠 payload.name 识别 request_user_input 收口');
  assert.equal(pendingCard.cardState, 'cancelled', '超时收口为 cancelled 终态');
  // 正常提交（success=true）同理进入 submitted 终态。
  const lane4c = createNativeLane();
  applyNativeChatEvent(lane4c, 'chat:user_input_required', {
    session_id: 's4c',
    id: 'c10',
    questions: [{ id: 'q', header: 'H', question: '选？', options: [{ label: 'A' }] }],
  });
  const pendingCard2 = lane4c.items.find(item => item.type === 'user_input');
  applyNativeChatEvent(lane4c, 'chat:tool_end', {
    session_id: 's4c',
    id: 'c10',
    name: 'request_user_input',
    success: true,
    output: 'A',
  });
  assert.equal(pendingCard2.resolved, true);
  assert.equal(pendingCard2.cardState, 'submitted', '提交收口为 submitted 终态');

  // ── 远端用户消息（遥控端发送）：去重本地乐观气泡 ────────────────
  const lane5 = createNativeLane();
  appendLocalUserMessage(lane5, '本地一句\n📎 a.png');
  // 生产回声带持久化展示修饰（chat.rs display_chat_message 的
  // "message\n\n📎 [names]" 完整形态经 engine.rs 原样回放）：30 秒窗口内
  // 仍按本地气泡去重（窗口分支，文本分支对不上）。
  applyNativeChatEvent(lane5, 'chat:user_message', { session_id: 's5', content: '本地一句\n\n📎 ["a.png"]' });
  assert.equal(lane5.items.filter(item => item.type === 'user').length, 1, '发送后 30 秒内的生产装饰回声按本地气泡去重');
  applyNativeChatEvent(lane5, 'chat:user_message', { session_id: 's5', content: '手机端来的' });
  assert.equal(lane5.items.filter(item => item.type === 'user').length, 2);

  // 窗口外（>30s）的同形回声是第二条气泡：窗口分支确实是有界窗口，
  // 与文本分支可区分（纯文本回声靠文本分支在窗口外仍会去重）。
  const idLateEcho = appendLocalUserMessage(lane5, '第二句\n📎 b.png');
  lane5.items.find(item => item.id === idLateEcho).localEchoTs = Date.now() - 31_000;
  applyNativeChatEvent(lane5, 'chat:user_message', { session_id: 's5', content: '第二句\n\n📎 ["b.png"]' });
  const lane5Users = lane5.items.filter(item => item.type === 'user');
  assert.equal(lane5Users.length, 4, '超过 30 秒窗口的装饰回声不并入本地气泡');
  assert.equal(lane5Users[3].text, '第二句\n\n📎 ["b.png"]', '窗口外的回声按回声文本独立成泡');

  // Text-branch dedup outside the 30s window: an echo whose text matches the
  // local user bubble still dedupes when localEchoTs is past the 30s window,
  // isolating the `lastUser.text === content` conjunct.
  const lane5StartsBefore = lane5.timeline.filter(event => event.event === 'user_start').length;
  const idLateTextEcho = appendLocalUserMessage(lane5, 'late matching plain text echo');
  lane5.items.find(item => item.id === idLateTextEcho).localEchoTs = Date.now() - 31_000;
  const lane5EpochBeforeEcho = lane5.eventEpoch;
  const lateTextChanged = applyNativeChatEvent(lane5, 'chat:user_message', {
    session_id: 's5',
    content: 'late matching plain text echo',
  });
  assert.equal(lateTextChanged, false,
    'matching text echo outside the 30s window must dedupe via the text branch');
  const lane5UsersAfterTextEcho = lane5.items.filter(item => item.type === 'user');
  assert.equal(lane5UsersAfterTextEcho.length, 5,
    'matching text echo outside the 30s window must not append a duplicate user bubble');
  assert.equal(lane5UsersAfterTextEcho[4].text, 'late matching plain text echo');
  assert.equal(lane5UsersAfterTextEcho[4].localEchoTs, undefined,
    'text-branch dedup clears localEchoTs on the matched bubble');
  assert.equal(lane5.timeline.filter(event => event.event === 'user_start').length, lane5StartsBefore + 1,
    'text-branch dedup must not record a duplicate user_start');
  assert.equal(lane5.eventEpoch, lane5EpochBeforeEcho,
    'text-branch dedup early return must not move eventEpoch');

  // ── 后台 shell 任务终态：工具卡更新为最终状态并合并输出尾段 ──────
  const lane6 = createNativeLane();
  applyNativeChatEvent(lane6, 'chat:tool_start', { session_id: 's6', id: 'call-sh', name: 'exec_shell', args: { command: 'npm test' } });
  applyNativeChatEvent(lane6, 'chat:shell_task_status', {
    session_id: 's6',
    tool_id: 'call-sh',
    task_id: 'task-1',
    status: 'Completed',
    exit_code: 0,
    stdout_tail: 'ok tail',
    stderr_tail: '',
  });
  const shellItem = lane6.items.find(item => item.toolId === 'call-sh');
  assert.equal(shellItem.state, 'done');
  assert.equal(shellItem.success, true);
  assert.equal(shellItem.exitCode, 0);
  assert.equal(shellItem.output, 'ok tail');
  applyNativeChatEvent(lane6, 'chat:tool_start', { session_id: 's6', id: 'call-sh2', name: 'exec_shell', args: { command: 'make' } });
  applyNativeChatEvent(lane6, 'chat:shell_task_status', {
    session_id: 's6',
    tool_id: 'call-sh2',
    task_id: 'task-2',
    status: 'Failed',
    exit_code: 2,
    stdout_tail: 'out',
    stderr_tail: 'boom',
  });
  const failedShell = lane6.items.find(item => item.toolId === 'call-sh2');
  assert.equal(failedShell.state, 'failed');
  assert.equal(failedShell.success, false);
  assert.equal(failedShell.output, 'out\n[STDERR] boom');
  // 未知 tool_id 的状态推送不产生变化。
  assert.equal(
    applyNativeChatEvent(lane6, 'chat:shell_task_status', { session_id: 's6', tool_id: 'ghost', task_id: 't', status: 'Completed' }),
    false,
  );

  // ── compaction：渲染为系统提示项 ─────────────────────────────────
  const lane7 = createNativeLane();
  applyNativeChatEvent(lane7, 'chat:compaction', { session_id: 's7', phase: 'start', message: 'auto compact' });
  applyNativeChatEvent(lane7, 'chat:compaction', { session_id: 's7', phase: 'done', message: '12 → 8' });
  const notices = lane7.items.filter(item => item.type === 'system');
  assert.equal(notices.length, 2);
  assert.equal(notices[0].compactPhase, 'start');
  assert.equal(notices[1].compactPhase, 'done');
  assert.equal(notices[1].text, '12 → 8');

  applyNativeChatEvent(lane7, 'chat:tool_gate_decision', {
    session_id: 's7',
    tool_id: 'gate-tool-1',
    tool_name: 'bash',
    agent_id: 'agent-reviewer',
    decision: 'denied',
    risk: 'high',
    reason: 'outside delegated scope',
  });
  const gateNotice = lane7.items.at(-1);
  assert.equal(gateNotice.type, 'system');
  assert.equal(gateNotice.toolGateDecision, true);
  assert.equal(gateNotice.toolName, 'bash');
  assert.equal(gateNotice.decision, 'denied');
  assert.equal(gateNotice.agentId, 'agent-reviewer');
  assert.equal(gateNotice.reason, 'outside delegated scope');

  hydrateNativeLane(lane7, { messages: [] }, []);
  const replayedGateNotices = lane7.items.filter(item => item.toolGateDecision);
  assert.equal(replayedGateNotices.length, 1, 'SavedSession rehydrate must retain the live tool-gate audit');
  assert.equal(replayedGateNotices[0].toolId, 'gate-tool-1');
  assert.equal(replayedGateNotices[0].risk, 'high');

  // round-10 补钉：guardrail 硬拒通告与 tool-gate 同享 live-only 保留（round-9
  // 引入的 `|| item.guardrailDenied` 分支此前无任何测试，删掉该分支全套保持
  // 绿——审计丢失回归不可见）。
  applyNativeChatEvent(lane7, 'chat:guardrail_denied', {
    session_id: 's7',
    tool_name: 'write_file',
    reason: 'guardrail_ask_off',
  });
  const guardrailNotice = lane7.items.at(-1);
  assert.equal(guardrailNotice.type, 'system');
  assert.equal(guardrailNotice.guardrailDenied, true);
  assert.equal(guardrailNotice.toolName, 'write_file');
  assert.equal(guardrailNotice.reason, 'guardrail_ask_off');
  hydrateNativeLane(lane7, { messages: [] }, []);
  const replayedGuardrail = lane7.items.filter(item => item.guardrailDenied);
  assert.equal(replayedGuardrail.length, 1,
    'SavedSession rehydrate must retain the live guardrail hard-deny audit (round-9 preserve)');
  assert.equal(replayedGuardrail[0].toolName, 'write_file');
  assert.equal(replayedGuardrail[0].reason, 'guardrail_ask_off');
  // 两条 live 审计项并存时同时保留。
  const bothPreserved = lane7.items.filter(item => item.toolGateDecision || item.guardrailDenied);
  assert.equal(bothPreserved.length, 2, 'gate + guardrail audit items survive the same rehydrate');

  // A completed compaction refreshes usage without waiting for the next chat:usage event.
  const lane7b = createNativeLane();
  lane7b.tokens = { input: 98000, max: 262144 };
  applyNativeChatEvent(lane7b, 'chat:compaction', { session_id: 's7b', phase: 'done', message: 'done', post_tokens: 12000 });
  assert.equal(lane7b.tokens.input, 12000, 'compaction refreshes input with the estimate');
  assert.equal(lane7b.tokens.max, 262144, 'compaction preserves the maximum');
  // Start and events without post_tokens leave usage unchanged.
  applyNativeChatEvent(lane7b, 'chat:compaction', { session_id: 's7b', phase: 'start' });
  assert.equal(lane7b.tokens.input, 12000);

  // ── Plan 审批：snapshot → ready → 覆盖/批准 ─────────────────────
  const planSnap = {
    explanation: '先改配置再跑测试',
    items: [{ step: '改配置', status: 'pending' }, { step: '跑测试', status: 'pending' }],
  };
  const todosSnap = { items: [{ content: '子任务 A', status: 'in_progress' }] };

  const lane8 = createNativeLane();
  appendLocalUserMessage(lane8, '帮我重构登录模块');
  applyNativeChatEvent(lane8, 'chat:user_message', { session_id: 's8', content: '帮我重构登录模块' });
  // plan_snapshot：只带本次改的那份，另一份保留。
  assert.equal(applyNativeChatEvent(lane8, 'chat:plan_snapshot', { session_id: 's8', plan_snapshot: planSnap, todos_snapshot: null }), true);
  assert.equal(lane8.planSnapshot.plan, planSnap);
  assert.equal(lane8.planSnapshot.todos, null);
  applyNativeChatEvent(lane8, 'chat:plan_snapshot', { session_id: 's8', plan_snapshot: null, todos_snapshot: todosSnap });
  assert.equal(lane8.planSnapshot.todos, todosSnap);
  assert.equal(lane8.planSnapshot.plan, planSnap);
  // plan_ready：弹 active 审批卡，planMarkdown 对齐 bridge composePlanMarkdown。
  assert.equal(applyNativeChatEvent(lane8, 'chat:plan_ready', {
    session_id: 's8', plan_id: 'plan-1', plan_snapshot: planSnap, todos_snapshot: todosSnap,
  }), true);
  const card1 = lane8.items.find(item => item.type === 'plan_card');
  assert.equal(card1.cardState, 'active');
  assert.equal(card1.resolved, false);
  assert.equal(card1.planId, 'plan-1');
  assert.equal(card1.plan.explanation, '先改配置再跑测试');
  assert.match(card1.planMarkdown, /\*\*方案：\*\*/);
  assert.match(card1.planMarkdown, /1\. ○ 改配置/);
  assert.match(card1.planMarkdown, /\*\*细分待办：\*\*/);
  assert.match(card1.planMarkdown, /1\. ◎ 子任务 A/);
  // 同 plan_id 重复 ready 不再出卡。
  assert.equal(applyNativeChatEvent(lane8, 'chat:plan_ready', {
    session_id: 's8', plan_id: 'plan-1', plan_snapshot: planSnap, todos_snapshot: null,
  }), false);
  assert.equal(lane8.items.filter(item => item.type === 'plan_card').length, 1);
  // 新方案 → 旧卡冻结为 superseded，新卡 active。
  applyNativeChatEvent(lane8, 'chat:plan_ready', {
    session_id: 's8', plan_id: 'plan-2', plan_snapshot: planSnap, todos_snapshot: null,
  });
  assert.equal(card1.cardState, 'frozen');
  assert.equal(card1.resolved, true);
  assert.equal(card1.statusKey, 'superseded');
  const card2 = lane8.items.find(item => item.type === 'plan_card' && item.planId === 'plan-2');
  assert.equal(card2.cardState, 'active');
  // turn 终态不清理方案卡（work 语义：审批与回合生命周期解耦）。
  applyNativeChatEvent(lane8, 'chat:done', { session_id: 's8', status: 'Completed' });
  assert.equal(lane8.busy, false);
  assert.equal(card2.cardState, 'active');
  // 投影：plan_card → type 'plan' + extensionType 区分（渲染层据此出审批卡）。
  const planTurn = projectNativeLane(lane8, 's8').turns[0];
  const projectedPlans = planTurn.items.filter(item => item.type === 'plan');
  assert.equal(projectedPlans.length, 2);
  assert.equal(projectedPlans[0].extensionType, 'plan_card');
  // 远端批准回声（action=accept_plan）：命中卡片置 approved，消息照常入列。
  assert.equal(applyNativeChatEvent(lane8, 'chat:user_message', {
    session_id: 's8', content: '✅ 就这么干', action: 'accept_plan', plan_id: 'plan-2',
  }), true);
  assert.equal(card2.cardState, 'approved');
  assert.equal(card2.resolved, true);
  assert.equal(card2.statusKey, 'approved');
  assert.equal(lane8.items.filter(item => item.type === 'user').length, 2);
  assert.equal(lane8.busy, true, '批准后进入执行回合');
  // plan_id 不命中不批卡。
  const lane8b = createNativeLane();
  applyNativeChatEvent(lane8b, 'chat:plan_ready', { session_id: 's8b', plan_id: 'plan-9', plan_snapshot: planSnap, todos_snapshot: null });
  applyNativeChatEvent(lane8b, 'chat:user_message', { session_id: 's8b', content: '✅ 就这么干', action: 'accept_plan', plan_id: 'plan-other' });
  const orphanCard = lane8b.items.find(item => item.type === 'plan_card');
  assert.equal(orphanCard.cardState, 'active', 'plan_id 不匹配不误批');
  // 无 plan_id 的 ready（历史快照重放）→ 只读历史卡。
  const lane10 = createNativeLane();
  applyNativeChatEvent(lane10, 'chat:plan_ready', { session_id: 's10', plan_snapshot: planSnap, todos_snapshot: null });
  const legacyCard = lane10.items.find(item => item.type === 'plan_card');
  assert.equal(legacyCard.cardState, 'frozen');
  assert.equal(legacyCard.resolved, true);
  assert.equal(legacyCard.statusKey, 'historical');
  // composeNativePlanMarkdown 空快照兜底。
  assert.equal(composeNativePlanMarkdown({ plan: null, todos: null }), '（plan 为空）');
  // 系统提示项（accept/discard 失败路径）。
  appendNativeSystemItem(lane10, '⚠️ accept_plan 失败: boom');
  assert.equal(lane10.items[lane10.items.length - 1].type, 'system');

  // ── hydration：plan 工具还原只读历史方案卡，不还原工具卡 ──────────
  const lane9 = createNativeLane();
  hydrateNativeLane(lane9, {
    messages: [
      { role: 'user', content: [{ type: 'text', text: '出个方案' }] },
      {
        role: 'assistant',
        content: [
          { type: 'text', text: '好的，方案如下' },
          { type: 'tool_use', id: 'p1', name: 'update_plan', input: planSnap },
          { type: 'tool_use', id: 'p2', name: 'checklist_write', input: {} },
        ],
      },
      {
        role: 'user',
        content: [
          { type: 'tool_result', tool_use_id: 'p1', content: `Plan updated:\n${JSON.stringify(planSnap)}` },
          { type: 'tool_result', tool_use_id: 'p2', content: `Checklist updated:\n${JSON.stringify(todosSnap)}` },
        ],
      },
    ],
  }, []);
  const historical = lane9.items.find(item => item.type === 'plan_card');
  assert.equal(historical.cardState, 'frozen');
  assert.equal(historical.resolved, true);
  assert.equal(historical.statusKey, 'historical');
  assert.equal(historical.planId, null, 'hydrate 降级为只读历史卡（与 work 冷启动对齐）');
  assert.equal(historical.plan.explanation, '先改配置再跑测试');
  assert.equal(historical.todos.items.length, 1);
  assert.equal(
    lane9.items.some(item => item.type === 'tool' && (item.toolId === 'p1' || item.toolId === 'p2')),
    false,
    'plan 工具不还原工具卡',
  );
  assert.match(historical.planMarkdown, /\*\*方案：\*\*/);
  assert.deepEqual(lane9.planSnapshot, { plan: null, todos: null }, 'hydration 清空 live 快照');

  // ── hydration：live active 方案卡（如切走前的待审批卡）必须无条件存活 ──
  // 对照 P2-3：此前 plan_card 只在 changed-since-baseline 通道被保留，
  // captureNativeLaneLiveBaseline 之前就存在的 active 卡会被 lane.items=[ ] 清掉。
  const preservedPlanSnap = { explanation: '先改配置再跑测试', items: [{ step: '改配置', status: 'pending' }] };
  const planPreserveLane = createNativeLane();
  planPreserveLane.items.push({ id: 1, type: 'user', text: 'plan turn' });
  applyNativeChatEvent(planPreserveLane, 'chat:plan_ready', {
    session_id: 'plan-preserve', plan_id: 'plan-live-1', plan_snapshot: preservedPlanSnap, todos_snapshot: null,
  }, { language: 'en' });
  assert.equal(planPreserveLane.items.filter(item => item.type === 'plan_card' && item.planId === 'plan-live-1').length, 1,
    'precondition: live active plan card exists before hydration');
  hydrateNativeLane(planPreserveLane, { messages: [
    { role: 'user', content: [{ type: 'text', text: 'plan turn' }] },
    { role: 'assistant', content: [{ type: 'tool_use', id: 'tu-nr', name: 'update_plan', input: {} }] },
  ] }, [], { language: 'en', busy: true });
  const preservedCards = planPreserveLane.items.filter(item => item.type === 'plan_card');
  assert.equal(preservedCards.length, 1, 'pre-baseline active card survives hydration (no persisted tool_result)');
  assert.equal(preservedCards[0].planId, 'plan-live-1');
  assert.equal(preservedCards[0].cardState, 'active');
  assert.equal(preservedCards[0].resolved, false, 'buttons fields intact: renderer requires cardState active && !resolved && planId');

  // 磁盘同时有冻结历史卡（tool_result 已落）→ 只剩 active 一张（frozen 被抑制）。
  const planSuppressLane = createNativeLane();
  planSuppressLane.items.push({ id: 1, type: 'user', text: 'plan turn' });
  applyNativeChatEvent(planSuppressLane, 'chat:plan_ready', {
    session_id: 'plan-suppress', plan_id: 'plan-live-2', plan_snapshot: preservedPlanSnap, todos_snapshot: null,
  }, { language: 'en' });
  hydrateNativeLane(planSuppressLane, { messages: [
    { role: 'user', content: [{ type: 'text', text: 'plan turn' }] },
    { role: 'assistant', content: [
      { type: 'tool_use', id: 'tu-fr', name: 'update_plan', input: {} },
      { type: 'tool_result', tool_use_id: 'tu-fr', content: `Plan updated:\n${JSON.stringify(preservedPlanSnap)}` },
    ] },
  ] }, [], { language: 'en', busy: true });
  const suppressedCards = planSuppressLane.items.filter(item => item.type === 'plan_card');
  assert.equal(suppressedCards.length, 1, 'exactly one plan card: the surviving active one');
  assert.equal(suppressedCards[0].cardState, 'active', 'the frozen historical duplicate is suppressed');
  assert.equal(suppressedCards[0].planId, 'plan-live-2');

  // parseNativePlanSnapshot 边界：无换行 / 坏 JSON / blocks 数组。
  assert.equal(parseNativePlanSnapshot('no-newline'), null);
  assert.equal(parseNativePlanSnapshot('bad\n{json'), null);
  assert.equal(
    parseNativePlanSnapshot([{ type: 'text', text: `Plan updated:\n${JSON.stringify(planSnap)}` }]).explanation,
    '先改配置再跑测试',
  );

  // ── chat:memory：注入记忆快照存入 lane（不归一化字段被丢弃、空文本过滤）──
  const lane11 = createNativeLane();
  assert.equal(lane11.memory, null, '未收到事件前无记忆快照');
  assert.equal(applyNativeChatEvent(lane11, 'chat:memory', {
    session_id: 's11',
    runtime_path: '/tmp/mem.md',
    items: [
      { id: 'profile.call_name', kind: 'profile', text: '称呼：欣哥' },
      { id: 'preference.1', kind: 'preference', text: '先给结论' },
      { id: 'preference.2', kind: 'preference', text: '' },
      'garbage',
    ],
  }), true);
  assert.equal(lane11.memory.runtimePath, '/tmp/mem.md');
  assert.equal(lane11.memory.items.length, 2, '空文本与非对象条目被过滤');
  assert.deepEqual(lane11.memory.items[0], { id: 'profile.call_name', kind: 'profile', text: '称呼：欣哥' });
  assert.equal(typeof lane11.memory.updatedAt, 'number');
  // 空快照（记忆全局关闭时后端也发射）同样落 lane，渲染层据此不显示徽标。
  applyNativeChatEvent(lane11, 'chat:memory', { session_id: 's11', runtime_path: '', items: [] });
  assert.equal(lane11.memory.items.length, 0);
  // 记忆快照是会话级 live 状态：hydration 重载消息不清空（磁盘无对应物）。
  applyNativeChatEvent(lane11, 'chat:memory', {
    session_id: 's11', runtime_path: '/tmp/mem.md', items: [{ id: 'p', kind: 'profile', text: '称呼：欣哥' }],
  });
  hydrateNativeLane(lane11, { messages: [] }, []);
  assert.equal(lane11.memory.items.length, 1, 'hydration 保留记忆快照');

  // ── compaction 进行中标记：start 置位、done/fail/cancel 复位（用于禁用压缩入口）──
  const lane12 = createNativeLane();
  assert.equal(lane12.compacting, false);
  applyNativeChatEvent(lane12, 'chat:compaction', { session_id: 's12', phase: 'start' });
  assert.equal(lane12.compacting, true);
  applyNativeChatEvent(lane12, 'chat:compaction', { session_id: 's12', phase: 'done', message: '12 → 8' });
  assert.equal(lane12.compacting, false);
  applyNativeChatEvent(lane12, 'chat:compaction', { session_id: 's12', phase: 'start' });
  applyNativeChatEvent(lane12, 'chat:compaction', { session_id: 's12', phase: 'fail', message: 'boom' });
  assert.equal(lane12.compacting, false, 'fail 同样复位');
  applyNativeChatEvent(lane12, 'chat:compaction', { session_id: 's12', phase: 'start' });
  applyNativeChatEvent(lane12, 'chat:compaction', { session_id: 's12', phase: 'cancel', message: 'interrupted' });
  assert.equal(lane12.compacting, false, 'cancel 是终态并复位进行中标记');
  assert.equal(lane12.items.at(-1).compactPhase, 'cancel');

  // ── lane13: chat:plan_resolved 远端回声（多端/远端 discard 同步）─────────
  // 本地 discardNativePlan 已乐观冻结;plan_resolved 是后端广播,保证另一端 active 卡
  // 同步冻结。对齐 bridge chat-events.js plan_resolved。
  const lane13 = createNativeLane();
  appendLocalUserMessage(lane13, '审视下方案');
  applyNativeChatEvent(lane13, 'chat:plan_ready', {
    session_id: 's13', plan_id: 'plan-r', plan_snapshot: planSnap, todos_snapshot: null,
  });
  const resCard = lane13.items.find(item => item.type === 'plan_card');
  assert.equal(resCard.cardState, 'active');
  assert.equal(resCard.resolved, false);
  // plan_resolved 命中 active 卡 → 幂等冻结为 discarded。
  assert.equal(applyNativeChatEvent(lane13, 'chat:plan_resolved', {
    session_id: 's13', plan_id: 'plan-r', action: 'discard_plan',
  }), true);
  assert.equal(resCard.cardState, 'frozen');
  assert.equal(resCard.resolved, true);
  assert.equal(resCard.statusKey, 'discarded');
  // 缺 plan_id 直接跳过。
  assert.equal(applyNativeChatEvent(lane13, 'chat:plan_resolved', { session_id: 's13' }), false);
  // 已 resolved 的卡再次收到同 plan_id 不再变化（幂等）。
  assert.equal(applyNativeChatEvent(lane13, 'chat:plan_resolved', {
    session_id: 's13', plan_id: 'plan-r',
  }), false);

  // -- lane14: unified model-service error bubble
  // (classification/redaction/terminal upgrade/language). The helper is
  // attached to globalThis as a classic script, matching how the browser
  // index.html loads it.
  const vm = await import('node:vm');
  const helperSandbox = { window: {}, Date };
  vm.runInNewContext(
    readFileSync(path.join(root, 'src', 'shared', 'model-service-errors.js'), 'utf8'),
    helperSandbox,
    { filename: 'model-service-errors.js' },
  );
  globalThis.PinvouModelServiceErrors = helperSandbox.window.PinvouModelServiceErrors;
  const lane14 = createNativeLane();
  appendLocalUserMessage(lane14, '帮我总结这份报告');
  // Transient: a model-service error is taken over, the bubble carries
  // friendly (recoverable) wording, not the bare string.
  applyNativeChatEvent(lane14, 'chat:transient_error', {
    session_id: 's14',
    error: 'SSE stream request failed: HTTP 402 insufficient balance',
  }, { language: 'en', modelServiceState: null });
  const transientItem = lane14.items.find(item => item.type === 'system');
  assert.ok(transientItem, 'model service transient error must surface a notice');
  assert.match(transientItem.text, /keep retrying/);
  assert.equal(transientItem.userError.kind, 'billing');
  assert.equal(transientItem.legacyConversationOnly, undefined);
  assert.doesNotMatch(transientItem.text, /SSE stream request failed/, 'raw protocol error must not leak into the bubble');
  // Done: the same-identity bubble upgrades in place to terminal wording
  // and flips to legacyConversationOnly (the timeline card takes over).
  applyNativeChatEvent(lane14, 'chat:done', {
    session_id: 's14',
    status: 'Failed',
    error: 'SSE stream request failed: HTTP 402 insufficient balance',
  }, { language: 'en', modelServiceState: null });
  const systemItems14 = lane14.items.filter(item => item.type === 'system');
  assert.equal(systemItems14.length, 1, 'terminal must upgrade the transient bubble, not add a second one');
  assert.match(systemItems14[0].text, /so this reply stopped/);
  assert.equal(systemItems14[0].legacyConversationOnly, true);
  // Non-model errors keep the bare-string fallback.
  const lane15 = createNativeLane();
  applyNativeChatEvent(lane15, 'chat:done', {
    session_id: 's15',
    status: 'Failed',
    error: 'ssh: connect to host github.com port 22: Connection refused',
  }, { language: 'en', modelServiceState: null });
  const fallbackItem = lane15.items.find(item => item.type === 'system');
  assert.match(fallbackItem.text, /ssh: connect to host github\.com port 22/, 'local tool errors keep the raw fallback');
  assert.equal(fallbackItem.userError, undefined);
  assert.equal(
    fallbackItem.legacyConversationOnly,
    undefined,
    'without an open user_start recordTurnCompleted writes no timeline record, so the bare terminal bubble must stay visible',
  );
  // Projection filter (B2): once a terminal-upgraded item is flagged
  // legacyConversationOnly, projectNativeLane must hide the bubble via
  // conversationItemsForMode and keep only the timeline error card —
  // otherwise the same error shows twice (live bubble + card) while a
  // restart leaves only the card.
  const nativeProjection14 = projectNativeLane(lane14, 's14', { language: 'en' });
  const projectedErrorTurns = nativeProjection14.turns.filter(turn => turn.userError);
  assert.equal(projectedErrorTurns.length, 1, 'timeline error card must survive projection');
  let projectedSystemNotices = 0;
  for (const turn of nativeProjection14.turns) {
    for (const item of turn.items || []) {
      if (item.type === 'system_notice') projectedSystemNotices += 1;
    }
  }
  assert.equal(projectedSystemNotices, 0, 'terminal-upgraded bubble must be hidden from the projection');
  // Turn scoping (M3): a same-identity error in a new turn must create a
  // new item, never fold into the previous turn's stale one (the bridge
  // clears turnErrorNotice items on send, but the native lane keeps its
  // history, so dedup must be turn-scoped).
  const lane17 = createNativeLane();
  applyNativeChatEvent(lane17, 'chat:user_message', { session_id: 's17', content: '第一问' });
  applyNativeChatEvent(lane17, 'chat:done', {
    session_id: 's17', status: 'Failed', error: 'SSE stream request failed: HTTP 402 detail-one',
  }, { language: 'en', modelServiceState: null });
  assert.equal(lane17.items.filter(item => item.userError).length, 1);
  applyNativeChatEvent(lane17, 'chat:user_message', { session_id: 's17', content: '第二问' });
  applyNativeChatEvent(lane17, 'chat:transient_error', {
    session_id: 's17', error: 'SSE stream request failed: HTTP 402 detail-two',
  }, { language: 'en', modelServiceState: null });
  const crossTurnItems = lane17.items.filter(item => item.userError);
  assert.equal(crossTurnItems.length, 2, 'same-kind error in a new turn must create its own item');
  assert.equal(crossTurnItems[1].legacyConversationOnly, undefined, 'new turn transient item must stay visible');
  // Bare-string fallback for non-model errors: done and a same-text
  // transient collapse into one item hidden in place as terminal (aligned
  // with the bridge chat:done fallback) — never two same-text bubbles
  // (M4).
  const lane18 = createNativeLane();
  appendLocalUserMessage(lane18, '跑一下脚本');
  applyNativeChatEvent(lane18, 'chat:transient_error', {
    session_id: 's18', error: 'idle timeout after 120s',
  }, { language: 'en', modelServiceState: null });
  applyNativeChatEvent(lane18, 'chat:done', {
    session_id: 's18', status: 'Failed', error: 'idle timeout after 120s',
  }, { language: 'en', modelServiceState: null });
  const bareItems18 = lane18.items.filter(item => item.type === 'system');
  assert.equal(bareItems18.length, 1, 'same-text transient+done bare fallback must collapse into one item');
  assert.equal(bareItems18[0].legacyConversationOnly, true, 'collapsed bare fallback must hide the bubble');
  // Silent-swallow regression: when done arrives without an open
  // user_start (recordTurnCompleted writes no timeline record), the
  // model-service terminal bubble must stay visible and must not be
  // handed to a timeline card that does not exist.
  const lane19 = createNativeLane();
  applyNativeChatEvent(lane19, 'chat:done', {
    session_id: 's19',
    status: 'Failed',
    error: 'SSE stream request failed: HTTP 402 insufficient balance',
  }, { language: 'en', modelServiceState: null });
  const orphanTerminal = lane19.items.find(item => item.userError);
  assert.ok(orphanTerminal, 'terminal model-service error must still surface a notice');
  assert.equal(
    orphanTerminal.legacyConversationOnly,
    undefined,
    'terminal bubble must stay visible when no timeline record was written',
  );
  // Transient/done sequence with different identities: transient
  // (network) vs done (billing) differ in text/technical detail; when the
  // terminal arrives with an error-bearing timeline record, every
  // model-service transient bubble of the turn hides together, while the
  // previous turn's visible bubble must be untouched (turn scoping).
  const lane20 = createNativeLane();
  applyNativeChatEvent(lane20, 'chat:user_message', { session_id: 's20', content: '第一问' });
  applyNativeChatEvent(lane20, 'chat:transient_error', {
    session_id: 's20', error: 'SSE stream idle timeout after 30s — no data received',
  }, { language: 'en', modelServiceState: null });
  applyNativeChatEvent(lane20, 'chat:done', { session_id: 's20', status: 'Completed' });
  // Successful terminal: the transient "will keep retrying" claim is
  // stale once the turn has recovered; hide it uniformly, matching
  // bridge settleModelServiceErrorNotices — it must not outlive the
  // recovery it described.
  const settledTurnNotice = lane20.items.find(item => item.userError);
  assert.equal(settledTurnNotice.legacyConversationOnly, true, 'successful done must settle the same-turn transient claim');
  applyNativeChatEvent(lane20, 'chat:user_message', { session_id: 's20', content: '第二问' });
  applyNativeChatEvent(lane20, 'chat:transient_error', {
    session_id: 's20', error: 'SSE stream idle timeout after 30s — no data received',
  }, { language: 'en', modelServiceState: null });
  applyNativeChatEvent(lane20, 'chat:done', {
    session_id: 's20', status: 'Failed', error: 'SSE stream request failed: HTTP 402 insufficient balance',
  }, { language: 'en', modelServiceState: null });
  const turn2Notices = lane20.items.filter(item => item.userError && item !== settledTurnNotice);
  assert.equal(turn2Notices.length, 2, 'different-identity terminal error adds its own notice');
  assert.ok(
    turn2Notices.every(item => item.legacyConversationOnly === true),
    'terminal takeover must hide all same-turn model-service transient bubbles',
  );
  assert.equal(
    settledTurnNotice.legacyConversationOnly,
    true,
    'terminal takeover must not resurrect the settled previous-turn bubble',
  );
  // Fake keys are built by concatenation to avoid triggering GitHub push
  // protection's secret-pattern scan (synthetic values).
  const FAKE_PROJ_KEY = 'sk-proj-' + 'abcdefghijklmnop1234567890';
  const FAKE_ANTHROPIC_KEY = 'sk-ant-api03-T3Blbk' + 'FJ1234567890abcdef';
  // "Incorrect API key provided" (OpenAI's real wording) must be taken
  // over by the strong keyword list into a friendly card, and the key
  // must not appear on any display surface.
  const lane21 = createNativeLane();
  applyNativeChatEvent(lane21, 'chat:done', {
    session_id: 's21',
    status: 'Failed',
    error: 'Incorrect API key provided: ' + FAKE_PROJ_KEY + '.',
  }, { language: 'en', modelServiceState: null });
  const incorrectKeyItem = lane21.items.find(item => item.type === 'system');
  assert.ok(incorrectKeyItem, 'incorrect-api-key error must surface a notice');
  assert.equal(incorrectKeyItem.userError.kind, 'auth');
  assert.doesNotMatch(
    lane21.items.map(item => item.text || '').join('\n'),
    new RegExp(FAKE_PROJ_KEY),
    'the key must not leak into any displayed text',
  );
  // Bare-string fallbacks must be redacted first: gateway/provider
  // bodies the gate missed must not reach the screen with credentials.
  // Transient and done fallbacks share one redacted text so done's
  // same-text dedup hits the transient item.
  const lane22 = createNativeLane();
  const leaked = 'request failed: {"api_key":"' + FAKE_ANTHROPIC_KEY + '"}';
  applyNativeChatEvent(lane22, 'chat:transient_error', { session_id: 's22', error: leaked }, { language: 'en' });
  applyNativeChatEvent(lane22, 'chat:done', { session_id: 's22', status: 'Failed', error: leaked }, { language: 'en' });
  const lane22Notices = lane22.items.filter(item => item.type === 'system');
  assert.equal(lane22Notices.length, 1, 'same redacted text must deduplicate between transient and done fallbacks');
  assert.doesNotMatch(lane22Notices[0].text, /sk-ant-api03/, 'proxy JSON echoes must not leak keys');
  // Two turns in the same millisecond: turn_id must carry a per-lane
  // sequence to stay unique, otherwise the second user_start is mistaken
  // for a completed turn and the terminal record plus error card break
  // entirely (defect reproduced in round A6).
  const lane23 = createNativeLane();
  const frozenNow = 1788022152694;
  const originalNow = Date.now;
  Date.now = () => frozenNow;
  try {
    appendLocalUserMessage(lane23, '回合一');
    appendLocalUserMessage(lane23, '回合二');
  } finally {
    Date.now = originalNow;
  }
  const starts23 = lane23.timeline.filter(event => event.event === 'user_start');
  assert.equal(starts23.length, 2);
  assert.notEqual(starts23[0].turn_id, starts23[1].turn_id, 'same-millisecond turns must get distinct ids');
  applyNativeChatEvent(lane23, 'chat:done', {
    session_id: 's23', status: 'Failed', error: 'SSE stream request failed: HTTP 402 insufficient balance',
  }, { language: 'en', modelServiceState: null });
  const done23 = lane23.timeline.filter(event => event.event === 'assistant_done');
  assert.equal(done23.length, 1, 'terminal record must pair with the second (open) turn');
  assert.equal(done23[0].turn_id, starts23[1].turn_id);

  // With the helper missing (classic script not loaded), fall back to
  // the bare string without throwing.
  delete globalThis.PinvouModelServiceErrors;
  const lane16 = createNativeLane();
  applyNativeChatEvent(lane16, 'chat:transient_error', {
    session_id: 's16',
    error: 'SSE stream request failed: HTTP 402 insufficient balance',
  }, { language: 'en', modelServiceState: null });
  assert.match(lane16.items.find(item => item.type === 'system').text, /SSE stream request failed/);

  // ── Swarm rework: projectNativeLane annotates its projection input, so the
  // native code lane renders one aggregated count row instead of one
  // degenerate "spawned 1 agent" row per spawn call.
  const swarmLane = createNativeLane();
  applyNativeChatEvent(swarmLane, 'chat:turn_started', { session_id: 'swarm-1', turn_id: 'tw1' });
  applyNativeChatEvent(swarmLane, 'chat:tool_start', { session_id: 'swarm-1', id: 'ag1', name: 'agent', args: { action: 'start', prompt: 'task one' } });
  applyNativeChatEvent(swarmLane, 'chat:tool_end', { session_id: 'swarm-1', id: 'ag1', success: true, output: JSON.stringify({ agent_id: 'agent_1' }) });
  applyNativeChatEvent(swarmLane, 'chat:tool_start', { session_id: 'swarm-1', id: 'ag2', name: 'agent', args: { action: 'start', prompt: 'task two' } });
  applyNativeChatEvent(swarmLane, 'chat:tool_end', { session_id: 'swarm-1', id: 'ag2', success: false, output: 'spawn failed' });
  const swarmProjection = projectNativeLane(swarmLane, 'swarm-1');
  const swarmDelegation = swarmProjection.turns
    .flatMap(turn => turn.items)
    .filter(item => item.legacyItem && item.legacyItem.spawnGroup !== undefined || item.legacyItem && item.legacyItem.spawnGroupHidden);
  assert.equal(swarmDelegation.length, 2, 'both spawn calls are projected with their annotation');
  const swarmFirst = swarmDelegation.find(item => item.legacyItem.spawnGroup);
  assert.equal(swarmFirst.legacyItem.spawnGroup.count, 2, 'consecutive spawns aggregate into one group of 2');
  assert.equal(swarmFirst.legacyItem.spawnGroup.failed, 1, 'the failed spawn counts toward failed');
  assert.equal(swarmDelegation.filter(item => item.legacyItem.spawnGroupHidden).length, 1, 'the second spawn is hidden');
  assert.ok(!('spawnGroup' in swarmLane.items.find(item => item.toolId === 'ag1')), 'annotation never mutates the lane items');

  // ── Swarm rework: a stop or an error mid-spawn never delivers
  // chat:tool_end, so chat:done must settle the unpaired tool card like the
  // replay sweep does — otherwise the count row's running count stays > 0
  // and the pulse never stops until the lane is rehydrated.
  const swarmStopLane = createNativeLane();
  applyNativeChatEvent(swarmStopLane, 'chat:turn_started', { session_id: 'swarm-stop-1', turn_id: 'tws1' });
  applyNativeChatEvent(swarmStopLane, 'chat:tool_start', { session_id: 'swarm-stop-1', id: 'ag-s1', name: 'agent', args: { action: 'start', prompt: 'long task' } });
  applyNativeChatEvent(swarmStopLane, 'chat:done', { session_id: 'swarm-stop-1', status: 'Interrupted' });
  const stoppedCard = swarmStopLane.items.find(item => item.toolId === 'ag-s1');
  assert.equal(stoppedCard.state, 'done', 'a stop mid-spawn must settle the unpaired tool card');
  assert.equal(stoppedCard.success, false, 'the settled card counts as a failed dispatch');
  const stopProjection = projectNativeLane(swarmStopLane, 'swarm-stop-1');
  const stopGroup = stopProjection.turns
    .flatMap(turn => turn.items)
    .find(item => item.legacyItem && item.legacyItem.spawnGroup);
  assert.ok(stopGroup, 'the settled spawn still projects as a count row');
  assert.equal(stopGroup.legacyItem.spawnGroup.running, 0, 'running count drops to 0 so the pulse stops');
  assert.equal(stopGroup.legacyItem.spawnGroup.failed, 1, 'the interrupted dispatch shows as failed × 1');
  // Happy-path turns are untouched by the sweep: every tool already settled
  // via tool_end keeps its real success value.
  const swarmHappyLane = createNativeLane();
  applyNativeChatEvent(swarmHappyLane, 'chat:tool_start', { session_id: 'swarm-ok-1', id: 'ag-ok1', name: 'exec_shell', args: { command: 'ls' } });
  applyNativeChatEvent(swarmHappyLane, 'chat:tool_end', { session_id: 'swarm-ok-1', id: 'ag-ok1', success: true, output: 'a.txt' });
  applyNativeChatEvent(swarmHappyLane, 'chat:done', { session_id: 'swarm-ok-1', status: 'Completed' });
  const happyCard = swarmHappyLane.items.find(item => item.toolId === 'ag-ok1');
  assert.equal(happyCard.state, 'done');
  assert.equal(happyCard.success, true, 'the sweep must not downgrade an already-settled tool');

  // Root completion cannot hide a detached child's still-current wait when
  // there is no new child event until the long server minimum expires.
  const detachedLane = createNativeLane();
  appendLocalUserMessage(detachedLane, 'start an independent child');
  const detachedReceipt = { agent_id: 'detached-child', operation_id: 'detached-call', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000000000 };
  applyNativeChatEvent(detachedLane, 'chat:transient_error', { model_recovery: detachedReceipt }, { language: 'en' });
  applyNativeChatEvent(detachedLane, 'chat:done', { status: 'Completed' }, { language: 'en' });
  const detachedNotice = detachedLane.items.find(item => item.modelRecovery);
  assert.equal(detachedNotice.modelRecovery.state, 'waiting');
  assert.ok(!detachedNotice.legacyConversationOnly);
  assert.ok(JSON.stringify(projectNativeLane(detachedLane, 'detached-session')).includes('Next attempt'));
  // Switching away and back rehydrates the cached lane from a disk snapshot
  // without child-only notices. Preserve the live wait, without claiming a turn.
  const unrelatedLane = createNativeLane();
  hydrateNativeLane(unrelatedLane, { messages: [] }, []);
  assert.equal(unrelatedLane.items.some(item => item.modelRecovery), false);
  for (let reload = 0; reload < 2; reload += 1) {
    hydrateNativeLane(detachedLane, { messages: [] }, []);
    assert.equal(detachedLane.busy, false);
    const waiting = detachedLane.items.filter(item => item.modelRecovery);
    assert.equal(waiting.length, 1, 'repeated hydration must not duplicate a child wait');
    assert.equal(waiting[0].modelRecovery.agent_id, detachedReceipt.agent_id);
    assert.equal(waiting[0].modelRecovery.operation_id, detachedReceipt.operation_id);
    assert.ok(JSON.stringify(projectNativeLane(detachedLane, 'detached-session')).includes('Next attempt'));
  }
  applyNativeChatEvent(detachedLane, 'chat:transient_error', { model_recovery: { ...detachedReceipt, operation_id: 'unrelated-call', state: 'stopped' } }, { language: 'en' });
  assert.ok(JSON.stringify(projectNativeLane(detachedLane, 'detached-session')).includes('Next attempt'));
  applyNativeChatEvent(detachedLane, 'chat:transient_error', { model_recovery: { ...detachedReceipt, state: 'recovered' } }, { language: 'en' });
  assert.ok(!JSON.stringify(projectNativeLane(detachedLane, 'detached-session')).includes('Next attempt'));
  hydrateNativeLane(detachedLane, { messages: [] }, []);
  assert.ok(!JSON.stringify(projectNativeLane(detachedLane, 'detached-session')).includes('Next attempt'), 'hydration must not revive a recovered child');

  const liveParentLane = createNativeLane();
  appendLocalUserMessage(liveParentLane, 'parent still running');
  applyNativeChatEvent(liveParentLane, 'chat:transient_error', { model_recovery: detachedReceipt }, { language: 'en' });
  hydrateNativeLane(liveParentLane, { messages: [] }, []);
  assert.equal(liveParentLane.busy, true, 'keeping a child wait must preserve the existing foreground state');
  assert.equal(liveParentLane.items.filter(item => item.modelRecovery).length, 1);

  // Off-turn child recovery belongs to its agent/operation across later user turns.
  const lateChildLane = createNativeLane();
  appendLocalUserMessage(lateChildLane, 'parent prompt');
  applyNativeChatEvent(lateChildLane, 'chat:done', { status: 'Completed' });
  const lateChild = { agent_id: 'late-child', operation_id: 'late-operation', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000 };
  applyNativeChatEvent(lateChildLane, 'chat:transient_error', { model_recovery: lateChild }, { language: 'en' });
  appendLocalUserMessage(lateChildLane, 'unrelated new turn');
  applyNativeChatEvent(lateChildLane, 'chat:transient_error', { model_recovery: { ...lateChild, state: 'cancelled', next_retry_at_ms: null } }, { language: 'en' });
  const childNotices = lateChildLane.items.filter(item => item.modelRecovery);
  assert.equal(childNotices.length, 1);
  assert.equal(childNotices[0].modelRecovery.state, 'cancelled');
  assert.ok(!JSON.stringify(projectNativeLane(lateChildLane, 'late-child-session')).includes('Next attempt'));

  // Subscription manifest invariant: NATIVE_CHAT_EVENTS must map one-to-one
  // onto every chat:* branch of applyNativeChatEvent. A manifest entry
  // missing for an existing handler means a backend broadcast never reaches
  // the code that knows how to render it (chat:plan_resolved once failed
  // silently this way: the handler, the backend broadcast and the unit tests
  // all existed — only the manifest entry was missing).
  const laneSource = readFileSync(path.join(root, 'src', 'features', 'codex', 'code-native-lane.js'), 'utf8');
  const acpViewSource = readFileSync(path.join(root, 'src', 'features', 'codex', 'CodexAcpView.jsx'), 'utf8');
  // The class is [^']+ (not [a-z_]+) so a digit/hyphen/uppercase-named event
  // cannot slip past BOTH sides at once — with a restrictive class shared by
  // the two regexes, such a name is invisible on the handler side and the
  // manifest side simultaneously and the drift escapes the pin. A stray
  // quoted 'chat:...' string inside the manifest slice makes the two sets
  // diverge and fails loudly, so manifest-side over-capture is safe; the
  // handler regex only matches `case '…':` labels, so handler-side strays
  // (comments, call arguments) stay invisible on that side alone.
  const handledEvents = [...laneSource.matchAll(/case '(chat:[^']+)':/g)].map(match => match[1]);
  const listStart = acpViewSource.indexOf('const NATIVE_CHAT_EVENTS = [');
  const listEnd = acpViewSource.indexOf('];', listStart);
  assert.ok(listStart >= 0 && listEnd > listStart, 'NATIVE_CHAT_EVENTS must stay declared in CodexAcpView');
  const listedEvents = [...acpViewSource.slice(listStart, listEnd).matchAll(/'(chat:[^']+)'/g)].map(match => match[1]);
  assert.ok(handledEvents.length >= 20, 'the native lane must keep handling the full chat event set');
  assert.deepEqual(
    [...new Set(handledEvents)].sort(), // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic order of string arrays matches assertion expectations
    [...new Set(listedEvents)].sort(), // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic order of string arrays matches assertion expectations
    'every applyNativeChatEvent branch needs a NATIVE_CHAT_EVENTS entry (and vice versa)',
  );
  // The dedup in the set comparison above would mask duplicates: one extra
  // manifest entry = Promise.all subscribing to the same event twice (double
  // delivery per card), one extra branch = the same event handled twice. Each
  // side must be duplicate-free on its own.
  assert.equal(new Set(listedEvents).size, listedEvents.length,
    'NATIVE_CHAT_EVENTS must not carry a duplicate entry (a duplicate double-subscribes the event)');
  assert.equal(new Set(handledEvents).size, handledEvents.length,
    'applyNativeChatEvent must not carry a duplicate chat:* branch');

// ── Post-1.0.4 recovery notice hydration/live surfaces ─────────────────────
{
  const foregroundWaiting = { operation_id: 'fg-wait-1', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000 };
  const liveLane = createNativeLane();
  appendLocalUserMessage(liveLane, 'foreground turn');
  applyNativeChatEvent(liveLane, 'chat:transient_error', { model_recovery: foregroundWaiting }, { language: 'en' });
  hydrateNativeLane(liveLane, { messages: [{ role: 'user', content: [{ type: 'text', text: 'foreground turn' }] }] }, []);
  const preserved = liveLane.items.filter(item => item.modelRecovery && item.modelRecovery.operation_id === 'fg-wait-1');
  assert.equal(preserved.length, 1, 'foreground waiting notice must survive hydration');
  assert.equal(preserved[0].modelRecovery.state, 'waiting');

  const timedLane = createNativeLane();
  const timedT0 = Date.now() - 60_000;
  hydrateNativeLane(timedLane, { messages: [{ role: 'user', content: [{ type: 'text', text: 'persisted' }] }] }, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: timedT0 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: timedT0 + 1, model_recovery: foregroundWaiting },
  ], { language: 'en', busy: true });
  assert.equal(timedLane.items.filter(item => item.modelRecovery?.operation_id === 'fg-wait-1').length, 1, 'persisted waiting row reloads on live turn reload');
  hydrateNativeLane(timedLane, { messages: [{ role: 'user', content: [{ type: 'text', text: 'persisted' }] }] }, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: timedT0 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: timedT0 + 1, model_recovery: foregroundWaiting },
  ], { language: 'en', busy: true });
  assert.equal(timedLane.items.filter(item => item.modelRecovery?.operation_id === 'fg-wait-1').length, 1, 'repeated hydration must not duplicate a persisted wait');

  const closedLane = createNativeLane();
  // busy:true makes the closure assertion discriminating: a live turn reload
  // would fail-open keep an open waiting row, so only timeline closure (not
  // idle liveness) can explain the dropped row here (mirrors the busy matrix
  // fixtures below).
  hydrateNativeLane(closedLane, { messages: [{ role: 'user', content: [{ type: 'text', text: 'closed' }] }] }, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: foregroundWaiting },
    { turn_id: 'turn-1', event: 'assistant_done', timestamp: 1002, status: 'Completed', error: null },
  ], { language: 'en', busy: true });
  assert.equal(closedLane.items.some(item => item.modelRecovery?.operation_id === 'fg-wait-1'), false, 'a closed turn must not resurrect its waiting row');

  // Interrupted recovery terminal must project one error surface (the
  // timeline error card), not the recovery notice plus a generic error card.
  const helperSandbox2 = { window: {}, Date };
  runInNewContext(
    readFileSync(path.join(root, 'src', 'shared', 'model-service-errors.js'), 'utf8'),
    helperSandbox2,
    { filename: 'model-service-errors.js' },
  );
  globalThis.PinvouModelServiceErrors = helperSandbox2.window.PinvouModelServiceErrors;
  const interruptedLane = createNativeLane();
  appendLocalUserMessage(interruptedLane, 'rate limited turn');
  const interruptedReceipt = { operation_id: 'fg-int-1', state: 'interrupted', attempt: 3, max_attempts: 20, next_retry_at_ms: 1900000000000 };
  applyNativeChatEvent(interruptedLane, 'chat:transient_error', { error: 'Rate limit exceeded: fixture', model_recovery: interruptedReceipt }, { language: 'en' });
  applyNativeChatEvent(interruptedLane, 'chat:done', { status: 'Interrupted', error: 'Rate limit exceeded: fixture' }, { language: 'en' });
  const interruptedProjection = projectNativeLane(interruptedLane, 'interrupted-session', { language: 'en' });
  const interruptedTurn = interruptedProjection.turns.find(turn => turn.userError && turn.userError.recoveryOperationId === 'fg-int-1');
  assert.ok(interruptedTurn, 'projected turn must adopt the interrupted recovery operation id');
  assert.ok(interruptedTurn.userError.message.includes('3/20'), interruptedTurn.userError.message);
  const visibleInterruptedNotices = interruptedTurn.presentation.filter(item => item.legacyItem && item.legacyItem.modelRecovery);
  assert.equal(visibleInterruptedNotices.length, 0, 'the recovery notice must not duplicate the timeline error card');
}

// ── Review follow-up: closure, child exclusion, identity and live race ──────
{
  const foregroundReceipt = {
    operation_id: 'review-fg-1', state: 'waiting', attempt: 2, max_attempts: 20,
    next_retry_at_ms: 1900000000000,
  };
  const persistedUser = { messages: [{ role: 'user', content: [{ type: 'text', text: 'turn' }] }] };

  // Non-waiting follow-up and terminal closure must not reload a waiting row.
  for (const closingEvents of [
    [{ turn_id: 'turn-1', event: 'model_recovery', timestamp: 1002,
      model_recovery: { ...foregroundReceipt, state: 'cancelled' } }],
    [{ turn_id: 'turn-1', event: 'model_recovery_terminal', timestamp: 1002, agent_id: 'child-x' }],
  ]) {
    const lane = createNativeLane();
    hydrateNativeLane(lane, persistedUser, [
      { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
      { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: foregroundReceipt },
      ...closingEvents,
    ], { language: 'en', busy: true });
    if (closingEvents[0].event === 'model_recovery_terminal') {
      // Terminal for a different child agent does not close a foreground wait.
      assert.equal(lane.items.filter(item => item.modelRecovery?.operation_id === 'review-fg-1').length, 1);
      assert.equal(lane.items.some(item => item.modelRecovery?.agent_id), false,
        'persisted child agent rows must never enter foreground items');
    } else {
      assert.equal(lane.items.some(item => item.modelRecovery?.operation_id === 'review-fg-1'), false,
        'a non-waiting follow-up closes the persisted wait');
    }
  }

  // Persisted child waiting rows stay out of foreground items; a live child
  // wait is still settled by a fetched model_recovery_terminal.
  const childPersisted = createNativeLane();
  hydrateNativeLane(childPersisted, persistedUser, [
    { turn_id: 'agent:child-c', event: 'model_recovery', timestamp: 1001,
      model_recovery: { ...foregroundReceipt, agent_id: 'child-c', operation_id: 'child-op' } },
  ], { language: 'en', busy: true });
  assert.equal(childPersisted.items.some(item => item.modelRecovery), false,
    'persisted child waits never materialize as foreground items, even for a live turn');
  const liveChild = createNativeLane();
  applyNativeChatEvent(liveChild, 'chat:transient_error', {
    model_recovery: { ...foregroundReceipt, agent_id: 'child-live', operation_id: 'child-live-op' },
  }, { language: 'en' });
  hydrateNativeLane(liveChild, persistedUser, [
    { turn_id: 'agent:child-live', event: 'model_recovery', timestamp: 1001,
      model_recovery: { ...foregroundReceipt, agent_id: 'child-live', operation_id: 'child-live-op' } },
    { turn_id: 'agent:child-live', event: 'model_recovery_terminal', timestamp: 1002, agent_id: 'child-live' },
  ], { language: 'en' });
  assert.equal(liveChild.items.some(item => item.modelRecovery?.agent_id === 'child-live'), false,
    'fetched terminal must drop a stale live child waiting notice');

  // A later user_start supersedes an abandoned foreground wait from an older turn.
  const abandoned = createNativeLane();
  hydrateNativeLane(abandoned, persistedUser, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: foregroundReceipt },
    { turn_id: 'turn-2', event: 'user_start', timestamp: 2000 },
  ], { language: 'en', busy: true });
  assert.equal(abandoned.items.some(item => item.modelRecovery?.operation_id === 'review-fg-1'), false,
    'abandoned foreground wait must not attach to a later turn');
  const superseded = createNativeLane();
  const currentReceipt = { ...foregroundReceipt, operation_id: 'review-fg-current' };
  hydrateNativeLane(superseded, persistedUser, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: foregroundReceipt },
    { turn_id: 'turn-2', event: 'user_start', timestamp: 2000 },
    { turn_id: 'turn-2', event: 'model_recovery', timestamp: 2001, model_recovery: currentReceipt },
  ], { language: 'en', busy: true });
  const supersededRows = superseded.items.filter(item => item.modelRecovery);
  assert.equal(supersededRows.length, 1);
  assert.equal(supersededRows[0].modelRecovery.operation_id, 'review-fg-current');

  // Stale live waiting notice closed by the fetched timeline is dropped.
  const staleLive = createNativeLane();
  applyNativeChatEvent(staleLive, 'chat:transient_error', { model_recovery: foregroundReceipt }, { language: 'en' });
  hydrateNativeLane(staleLive, persistedUser, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: foregroundReceipt },
    { turn_id: 'turn-1', event: 'assistant_done', timestamp: 1002, status: 'Completed', error: null },
  ], { language: 'en' });
  assert.equal(staleLive.items.some(item => item.modelRecovery?.operation_id === 'review-fg-1'), false,
    'authoritatively closed live notice must be reconciled away');

  // Missing operation_id on one retry lineage: sequential attempts on the same
  // owning turn are retry heartbeats of ONE lineage, so attempt 2 supersedes
  // attempt 1 in a single waiting card instead of stranding attempt 1. Repeated
  // hydration stays idempotent; equal-content receipts on different turns still
  // stay separate (covered below). On one foreground owning turn a single
  // retry loop materializes one bubble even across mixed op/no-op forms.
  const missingOp = createNativeLane();
  const noOpAttempt1 = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000000000 };
  const noOpAttempt2 = { ...noOpAttempt1, attempt: 2 };
  const missingTimeline = [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: noOpAttempt1 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1002, model_recovery: noOpAttempt2 },
  ];
  hydrateNativeLane(missingOp, persistedUser, missingTimeline, { language: 'en', busy: true });
  assert.deepEqual(missingOp.items
    .filter(item => item.modelRecovery)
    .map(item => item.modelRecovery.attempt), [2], 'one no-op lineage restores one latest-attempt card');
  hydrateNativeLane(missingOp, persistedUser, missingTimeline, { language: 'en', busy: true });
  assert.equal(missingOp.items.filter(item => item.modelRecovery).length, 1);
  assert.equal(missingOp.items.find(item => item.modelRecovery).modelRecovery.attempt, 2);

  const liveNullOp = createNativeLane();
  appendLocalUserMessage(liveNullOp, 'null op turn');
  applyNativeChatEvent(liveNullOp, 'chat:transient_error', { model_recovery: noOpAttempt2 }, { language: 'en' });
  hydrateNativeLane(liveNullOp, persistedUser, [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001,
      model_recovery: { ...noOpAttempt2, operation_id: 'persisted-op-2' } },
  ], { language: 'en' });
  const nullOpRows = liveNullOp.items.filter(item => item.modelRecovery);
  assert.equal(nullOpRows.length, 1, 'one foreground retry loop merges mixed null-op and op receipts into one bubble');
  assert.ok(nullOpRows.every(item => item.modelRecovery.attempt === 2));

  // Missing operation_id across distinct owning turns: equal-content receipts
  // must both survive the hydration merge (the owning turn id is part of the
  // fallback dedup key; a content-only key drops the second turn's history).
  {
    const sameReceipt = { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000 };
    const multiTurn = createNativeLane();
    hydrateNativeLane(multiTurn, persistedUser, [
      { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
      { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: sameReceipt },
      { turn_id: 'turn-2', event: 'user_start', timestamp: 2000 },
      { turn_id: 'turn-2', event: 'model_recovery', timestamp: 2001, model_recovery: sameReceipt },
    ], { language: 'en', busy: true });
    // The first hydration's fetched timeline already carries the turn-2
    // recovery row; the second (partial) hydrate must keep both turns'
    // receipts instead of collapsing equal-content rows across turns.
    const priorRow = multiTurn.timeline.find(event => event.event === 'model_recovery' && event.turn_id === 'turn-2');
    assert.ok(priorRow, 'precondition: turn-2 recovery row exists');
    hydrateNativeLane(multiTurn, persistedUser, [
      { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
      { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: sameReceipt },
      { turn_id: 'turn-2', event: 'user_start', timestamp: 2000 },
    ], { language: 'en', busy: true });
    const rows = multiTurn.timeline.filter(event => event.event === 'model_recovery' && event.model_recovery?.state === 'waiting');
    assert.equal(rows.length, 2, 'equal-content missing-operation receipts on distinct turns must both survive');
    assert.deepEqual(rows.map(row => row.turn_id).sort((left, right) => left.localeCompare(right)), ['turn-1', 'turn-2']);
  }

  // Live events raced with loadSession are merged rather than overwritten.
  // Realistic clock: backend snapshot and local events share t0-era timestamps,
  // with local ui_native_* outer turn_id differing from backend turn_* timing id.
  {
    const persisted = { messages: [{ role: 'user', content: [{ type: 'text', text: 'live waiting turn' }] }] };
    const liveWaitReceipt = {
      operation_id: 'race-wait-1', state: 'waiting', attempt: 2, max_attempts: 20,
      next_retry_at_ms: Date.now() + 120_000,
    };
    const raceWaiting = createNativeLane();
    appendLocalUserMessage(raceWaiting, 'live waiting turn');
    applyNativeChatEvent(raceWaiting, 'chat:transient_error', { model_recovery: liveWaitReceipt }, { language: 'en' });
    const liveRecoveryRow = raceWaiting.timeline.find(event => event.event === 'model_recovery');
    assert.equal(liveRecoveryRow.ts, new Date(liveRecoveryRow.timestamp).toISOString(),
      'native local recovery row must carry ts');
    const snapshotTimeline = [
      { turn_id: 'turn_backend_wait', event: 'user_start', timestamp: liveRecoveryRow.timestamp - 50 },
      { turn_id: 'turn_backend_wait', event: 'model_recovery', timestamp: liveRecoveryRow.timestamp - 20, model_recovery: { ...liveWaitReceipt, attempt: 1 } },
    ];
    hydrateNativeLane(raceWaiting, persisted, snapshotTimeline, { language: 'en' });
    assert.ok(raceWaiting.timeline.some(event => event.event === 'model_recovery'
      && event.model_recovery.operation_id === 'race-wait-1'), 'raced live recovery event must survive hydration');
    const starts = raceWaiting.timeline.filter(event => event.event === 'user_start');
    assert.equal(starts.length, 1, 'local and backend user_start pair into one turn, not parallel turn records');
    assert.equal(starts[0].turn_id, 'turn_backend_wait');
    assert.ok(raceWaiting.timeline.filter(event => event.event === 'model_recovery')
      .every(event => event.turn_id === 'turn_backend_wait'), 'surviving local recovery rows bind to owning timing turn_id');
    const mergedRaceWaits = raceWaiting.items.filter(item => item.modelRecovery?.operation_id === 'race-wait-1'
      && item.modelRecovery.state === 'waiting');
    assert.equal(mergedRaceWaits.length, 1, 'live and persisted waits merge to one item');
    assert.equal(mergedRaceWaits[0].modelRecovery.attempt, 2,
      'merged recovery item must carry the live attempt 2, not the stale persisted attempt 1');
    assert.equal(mergedRaceWaits[0].modelRecovery.next_retry_at_ms, liveWaitReceipt.next_retry_at_ms,
      'merged recovery item must keep the live attempt retry deadline');
    assert.ok(mergedRaceWaits[0].text.includes('2/20'),
      `merged recovery item copy must reflect live attempt 2, got: ${mergedRaceWaits[0].text}`);

    // Mixed-form companion: when the lagging persisted snapshot carries an
    // op-less attempt-1 row (not pre-folded by analyzeRecoveryTimeline), the
    // placements merge (preferCandidateReceipt / preferNewerRecoveryReceipt)
    // itself chooses live attempt 2 over stale persisted attempt 1.
    const liveMixedReceipt = {
      operation_id: 'race-wait-mixed', state: 'waiting', attempt: 2, max_attempts: 20,
      next_retry_at_ms: Date.now() + 150_000,
    };
    const raceMixed = createNativeLane();
    appendLocalUserMessage(raceMixed, 'live mixed waiting turn');
    applyNativeChatEvent(raceMixed, 'chat:transient_error', { model_recovery: liveMixedReceipt }, { language: 'en' });
    const liveMixedRow = raceMixed.timeline.find(event => event.event === 'model_recovery');
    hydrateNativeLane(raceMixed, {
      messages: [{ role: 'user', content: [{ type: 'text', text: 'live mixed waiting turn' }] }],
    }, [
      { turn_id: 'turn_backend_mixed', event: 'user_start', timestamp: liveMixedRow.timestamp - 50 },
      {
        turn_id: 'turn_backend_mixed',
        event: 'model_recovery',
        timestamp: liveMixedRow.timestamp + 20,
        model_recovery: {
          state: 'waiting', attempt: 1, max_attempts: 20,
          next_retry_at_ms: liveMixedReceipt.next_retry_at_ms - 15_000,
        },
      },
    ], { language: 'en' });
    const mergedMixedWaits = raceMixed.items.filter(item => item.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly);
    assert.equal(mergedMixedWaits.length, 1, 'mixed-form live attempt 2 and persisted op-less attempt 1 merge to one item');
    assert.equal(mergedMixedWaits[0].modelRecovery.attempt, 2,
      'mixed-form merge must pick live attempt 2 over stale persisted attempt 1');
    assert.equal(mergedMixedWaits[0].modelRecovery.operation_id, 'race-wait-mixed',
      'mixed-form merge must preserve the live operation_id');
    assert.equal(mergedMixedWaits[0].modelRecovery.next_retry_at_ms, liveMixedReceipt.next_retry_at_ms,
      'mixed-form merge must keep the live attempt deadline');
  }

  // Fetched snapshot has only waiting for operation X, while local lane raced to
  // interrupted + chat:done(Interrupted): both timeline rows survive, outer
  // turn_id rebinds to backend turn, and only one collapsed rate_limit card shows.
  {
    const t0 = Date.now() - 60_000;
    const waitingReceipt = {
      operation_id: 'race-int-1', state: 'waiting', attempt: 1, max_attempts: 20,
      next_retry_at_ms: t0 + 30_000,
    };
    const interruptedReceipt = {
      ...waitingReceipt, state: 'interrupted', attempt: 3, next_retry_at_ms: t0 + 90_000,
    };
    const raceInterrupted = createNativeLane();
    appendLocalUserMessage(raceInterrupted, 'live interrupted turn');
    applyNativeChatEvent(raceInterrupted, 'chat:transient_error', {
      error: 'Rate limit exceeded: fixture', model_recovery: waitingReceipt,
    }, { language: 'en' });
    applyNativeChatEvent(raceInterrupted, 'chat:transient_error', {
      error: 'Rate limit exceeded: fixture', model_recovery: interruptedReceipt,
    }, { language: 'en' });
    const localInterruptedRow = [...raceInterrupted.timeline].reverse()
      .find(event => event.event === 'model_recovery' && event.model_recovery.state === 'interrupted');
    assert.equal(localInterruptedRow.turn_id.startsWith('ui_native_'), true);
    const snapshotTimeline = [
      { turn_id: 'turn_backend_int', event: 'user_start', timestamp: t0 + 10 },
      { turn_id: 'turn_backend_int', event: 'model_recovery', timestamp: t0 + 20, model_recovery: waitingReceipt },
    ];
    hydrateNativeLane(raceInterrupted, {
      messages: [{ role: 'user', content: [{ type: 'text', text: 'live interrupted turn' }] }],
    }, snapshotTimeline, { language: 'en', busy: true });
    const recoveryRows = raceInterrupted.timeline
      .filter(event => event.event === 'model_recovery' && event.model_recovery?.operation_id === 'race-int-1');
    assert.deepEqual(recoveryRows.map(row => row.model_recovery.state).sort((a, b) => a.localeCompare(b)), ['interrupted', 'waiting'],
      'content-key merge keeps both waiting and later interrupted rows for one operation_id');
    assert.ok(recoveryRows.every(row => row.turn_id === 'turn_backend_int'),
      'local interrupted row rebinds from ui_native_* to owning backend timing turn_id');
    assert.equal(raceInterrupted.items.filter(item => item.modelRecovery).length, 0,
      'interrupted notices come solely from collapsed timeline card, never a preserved bubble');
    applyNativeChatEvent(raceInterrupted, 'chat:done', {
      status: 'Interrupted', error: 'Rate limit exceeded: fixture',
    }, { language: 'en' });
    const raceProjection = projectNativeLane(raceInterrupted, 'race-session', { language: 'en' });
    assert.equal(raceProjection.turns.length, 1);
    const raceTurn = raceProjection.turns[0];
    assert.equal(raceTurn.userError?.recoveryOperationId, 'race-int-1');
    assert.equal(raceTurn.userError?.kind, 'rate_limit');
    assert.equal(raceTurn.presentation.filter(item => item.type === 'system_notice').length, 0,
      'no leftover recovery system_notice bubble alongside the collapsed card');
    assert.equal(raceProjection.turns.flatMap(turn => turn.items).filter(item => item.type === 'system_notice').length, 0,
      'projectNativeLane items list also has no duplicate error/notice bubble');
  }
}

// ── Verified review regressions: merge, multi-turn, liveness, identity ──────
{
  const t0 = Date.now() - 60_000;
  const deadline = t0 + 90_000;
  const userMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });
  const asstMsg = text => ({ role: 'assistant', content: [{ type: 'text', text }] });

  // Higher attempt / later retry deadline replaces older live attempt for same op.
  {
    const lane = createNativeLane();
    lane.items.push({ id: 1, type: 'user', text: 'newer attempt' });
    lane.items.push({
      id: 2, type: 'system', turnErrorNotice: true, text: 'stale live attempt 1',
      modelRecovery: { operation_id: 'op-newer', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline },
    });
    lane.timeline.push(
      { turn_id: 'ui_native_newer', event: 'user_start', timestamp: t0 + 1, ui_turn_index: 0 },
      { turn_id: 'ui_native_newer', event: 'model_recovery', timestamp: t0 + 2, model_recovery: {
        operation_id: 'op-newer', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline,
      } },
    );
    hydrateNativeLane(lane, { messages: [userMsg('newer attempt')] }, [
      { turn_id: 'turn_newer', event: 'user_start', timestamp: t0 + 10 },
      { turn_id: 'turn_newer', event: 'model_recovery', timestamp: t0 + 20, model_recovery: {
        operation_id: 'op-newer', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline + 30_000,
      } },
    ], { language: 'en', busy: true });
    const rows = lane.items.filter(item => item.modelRecovery?.operation_id === 'op-newer');
    assert.equal(rows.length, 1, 'same identity live + persisted dedupes to one notice');
    assert.equal(rows[0].modelRecovery.attempt, 2, 'higher persisted attempt wins over stale live attempt');
  }

  // Multi-turn rehydrate: turn 1 Interrupted rate-limit card stays on turn 1;
  // turn 2 Completed has no turn-1 notice and turn pairing stays 2 clean records.
  {
    const lane = createNativeLane();
    appendLocalUserMessage(lane, 'turn one prompt');
    const r1Wait = { operation_id: 'multi-t1-op', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline };
    const r1Int = { ...r1Wait, state: 'interrupted', attempt: 2 };
    applyNativeChatEvent(lane, 'chat:transient_error', { error: 'Rate limit exceeded: fixture', model_recovery: r1Wait }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:transient_error', { error: 'Rate limit exceeded: fixture', model_recovery: r1Int }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:done', { status: 'Interrupted', error: 'Rate limit exceeded: fixture' }, { language: 'en' });
    appendLocalUserMessage(lane, 'turn two prompt');
    applyNativeChatEvent(lane, 'chat:delta', { text: 'answer two' }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:done', { status: 'Completed' }, { language: 'en' });

    const starts = lane.timeline.filter(event => event.event === 'user_start');
    const dones = lane.timeline.filter(event => event.event === 'assistant_done');
    const intRow = lane.timeline.find(event => event.event === 'model_recovery' && event.model_recovery.state === 'interrupted');
    const fetched = [
      { turn_id: 'turn_be_1', event: 'user_start', timestamp: starts[0].timestamp + 2 },
      { turn_id: 'turn_be_1', event: 'model_recovery', timestamp: intRow.timestamp - 1, model_recovery: r1Wait },
      { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: Math.max(dones[0].timestamp, intRow.timestamp + 1), status: 'Interrupted', error: 'Rate limit exceeded: fixture' },
      { turn_id: 'turn_be_2', event: 'user_start', timestamp: starts[1].timestamp + 2 },
      { turn_id: 'turn_be_2', event: 'assistant_done', timestamp: dones[1].timestamp + 2, status: 'Completed', error: null },
    ];
    hydrateNativeLane(lane, {
      messages: [userMsg('turn one prompt'), asstMsg('partial'), userMsg('turn two prompt'), asstMsg('answer two')],
    }, fetched, { language: 'en', busy: false });
    assert.deepEqual(lane.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
      ['turn_be_1', 'turn_be_2'], 'backend user_start pairs replace duplicate local ui_native_* user_starts');
    assert.deepEqual(lane.timeline.filter(event => event.event === 'assistant_done').map(event => event.turn_id),
      ['turn_be_1', 'turn_be_2'], 'no parallel local assistant_done turn records after rehydrate');
    assert.equal(lane.timeline.find(event => event.event === 'model_recovery'
      && event.model_recovery?.operation_id === 'multi-t1-op' && event.model_recovery.state === 'interrupted').turn_id,
    'turn_be_1', 'local interrupted row attaches to turn 1 backend turn_id');

    const projection = projectNativeLane(lane, 'multi-session', { language: 'en' });
    assert.equal(projection.turns.length, 2);
    assert.equal(projection.turns[0].userError?.recoveryOperationId, 'multi-t1-op');
    assert.equal(projection.turns[0].userError?.kind, 'rate_limit');
    assert.equal(projection.turns[1].status, 'Completed');
    assert.equal(projection.turns[1].userError, null);
    assert.equal(projection.turns[1].presentation.filter(item => item.type === 'system_notice').length, 0,
      'turn 2 Completed has no stray turn-1 recovery notice');
    assert.equal(lane.items.filter(item => item.modelRecovery).length, 0, 'closed/interrupted items are not reinserted');
  }

  // Cold reopen after crash/force-quit (busy=false): unclosed user_start + waiting
  // never materializes a Stop bubble; subsequent completed turn stays clean too.
  {
    const crashReceipt = { operation_id: 'crash-op', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline };
    const crashRows = [
      { turn_id: 'turn_crash', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn_crash', event: 'model_recovery', timestamp: t0 + 10, model_recovery: crashReceipt },
    ];
    for (const busyOption of [false, undefined]) {
      const cold = createNativeLane();
      const opts = busyOption === undefined ? { language: 'en' } : { language: 'en', busy: busyOption };
      hydrateNativeLane(cold, { messages: [userMsg('crashed turn')] }, crashRows, opts);
      assert.equal(cold.items.filter(item => item.modelRecovery).length, 0,
        `cold reopen (busy=${String(busyOption)}) must not resurrect dead waiting bubble`);
      applyNativeChatEvent(cold, 'chat:user_message', { session_id: 'crash-s', content: 'new turn after reopen' }, { language: 'en' });
      applyNativeChatEvent(cold, 'chat:done', { session_id: 'crash-s', status: 'Completed' }, { language: 'en' });
      assert.equal(cold.items.filter(item => item.modelRecovery && item.modelRecovery.state === 'waiting').length, 0,
        'subsequent completed turn still has no resurrected waiting bubble');
    }
  }

  // Webview reload of still-running turn (busy=true): persisted unclosed waiting
  // is restored once, placed in its owning turn, and idempotent on re-hydration.
  {
    const liveTurnRows = [
      { turn_id: 'turn_done_1', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn_done_1', event: 'assistant_done', timestamp: t0 + 500, status: 'Completed' },
      { turn_id: 'turn_live_2', event: 'user_start', timestamp: t0 + 1000 },
      { turn_id: 'turn_live_2', event: 'model_recovery', timestamp: t0 + 1100, model_recovery: {
        operation_id: 'live-reload-op', state: 'waiting', attempt: 3, max_attempts: 20, next_retry_at_ms: deadline,
      } },
    ];
    const saved = { messages: [userMsg('done first'), asstMsg('done answer'), userMsg('still running second')] };
    const lane = createNativeLane();
    hydrateNativeLane(lane, saved, liveTurnRows, { language: 'en', busy: true });
    for (let pass = 0; pass < 2; pass += 1) {
      const notices = lane.items.filter(item => item.modelRecovery?.operation_id === 'live-reload-op');
      assert.equal(notices.length, 1, 'still-running reload restores waiting bubble exactly once (idempotent)');
      assert.equal(notices[0].type, 'system');
      assert.equal(notices[0].turnErrorNotice, true);
      assert.equal(notices[0].modelRecovery.state, 'waiting');
      assert.ok(notices[0].text, 'notice text comes from recoveryNotice i18n');
      const userIndices = lane.items.map((item, index) => (item.type === 'user' ? index : -1)).filter(index => index >= 0);
      const noticeIndex = lane.items.indexOf(notices[0]);
      assert.ok(noticeIndex > userIndices[1], 'notice placed inside its owning turn 2 slice, after turn 2 user bubble');
      hydrateNativeLane(lane, saved, liveTurnRows, { language: 'en', busy: true });
    }

    // Non-last turn placement: a live child wait attached to turn 1 stays before turn 2 user message.
    const childLane = createNativeLane();
    childLane.items.push({ id: 1, type: 'user', text: 'first user' });
    childLane.items.push({
      id: 2, type: 'system', turnErrorNotice: true, text: 'child wait',
      modelRecovery: { agent_id: 'child-place', operation_id: 'child-place-op', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline },
    });
    childLane.items.push({ id: 3, type: 'user', text: 'second user' });
    hydrateNativeLane(childLane, { messages: [userMsg('first user'), userMsg('second user')] }, [
      { turn_id: 'turn_a', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn_b', event: 'user_start', timestamp: t0 + 5000 },
    ], { language: 'en', busy: false });
    const childNoticeIdx = childLane.items.findIndex(item => item.modelRecovery?.operation_id === 'child-place-op');
    const secondUserIdx = childLane.items.findIndex(item => item.type === 'user' && item.text === 'second user');
    assert.ok(childNoticeIdx > 0 && childNoticeIdx < secondUserIdx,
      'preserved notice for turn 1 is inserted inside turn 1 slice, never after later turn messages');
  }

  // Non-preserved cancelled prior item (and cross-turn attempt fallback) never
  // suppresses a persisted open waiting receipt for a new live turn.
  {
    const lane = createNativeLane();
    lane.busy = false;
    lane.items.push({ id: 1, type: 'user', text: 'turn one' });
    lane.items.push({
      id: 2, type: 'system', turnErrorNotice: true, text: 'old cancelled',
      modelRecovery: { operation_id: 'new-open-op', state: 'cancelled', attempt: 1, max_attempts: 20, next_retry_at_ms: null },
    });
    lane.items.push({ id: 3, type: 'user', text: 'turn two' });
    hydrateNativeLane(lane, { messages: [userMsg('turn one'), userMsg('turn two')] }, [
      { turn_id: 'turn_old', event: 'user_start', timestamp: t0 },
      { turn_id: 'turn_old', event: 'assistant_done', timestamp: t0 + 200, status: 'Interrupted' },
      { turn_id: 'turn_new', event: 'user_start', timestamp: t0 + 1000 },
      { turn_id: 'turn_new', event: 'model_recovery', timestamp: t0 + 1010, model_recovery: {
        operation_id: 'new-open-op', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline,
      } },
    ], { language: 'en', busy: true });
    const openRows = lane.items.filter(item => item.modelRecovery?.operation_id === 'new-open-op');
    assert.equal(openRows.length, 1, 'cancelled prior item does not suppress persisted open waiting for new turn');
    assert.equal(openRows[0].modelRecovery.state, 'waiting');
    const secondUserIdx = lane.items.findIndex(item => item.type === 'user' && item.text === 'turn two');
    assert.ok(lane.items.indexOf(openRows[0]) > secondUserIdx, 'open waiting attaches to its owning turn 2');
  }

  // Live lane settlement: new user turn supersedes prior foreground waiting
  // (child waits survive), and foreground interrupted does not linger on Completed.
  {
    const lane = createNativeLane();
    appendLocalUserMessage(lane, 'first turn');
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: {
      operation_id: 'prior-wait', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline,
    } }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: {
      agent_id: 'child-live-keep', operation_id: 'child-keep-op', state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: deadline,
    } }, { language: 'en' });
    appendLocalUserMessage(lane, 'second turn supersedes wait');
    const priorFg = lane.items.find(item => item.modelRecovery?.operation_id === 'prior-wait');
    assert.notEqual(priorFg.modelRecovery.state, 'waiting', 'prior foreground wait settled to non-waiting on new turn');
    assert.equal(lane.items.find(item => item.modelRecovery?.operation_id === 'child-keep-op').modelRecovery.state, 'waiting',
      'child waiting is not settled by unrelated new foreground user turn');

    applyNativeChatEvent(lane, 'chat:transient_error', {
      error: 'Rate limit exceeded: fixture',
      model_recovery: { operation_id: 'aux-int-op', state: 'interrupted', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline },
    }, { language: 'en' });
    assert.ok(lane.items.some(item => item.modelRecovery?.operation_id === 'aux-int-op' && !item.legacyConversationOnly));
    applyNativeChatEvent(lane, 'chat:done', { status: 'Completed' }, { language: 'en' });
    const turn = projectNativeLane(lane, 'completed-session', { language: 'en' }).turns.at(-1);
    assert.equal(turn.status, 'Completed');
    assert.equal(turn.userError, null);
    assert.equal(turn.presentation.filter(item => item.legacyItem?.modelRecovery && !item.legacyItem.modelRecovery.agent_id).length, 0,
      'Completed turn hides lingering foreground interrupted bubble');
  }
}

// ── Round-2 MAJOR: receipt identity transition keeps one analyzer lineage ───
{
  // Direct analyzer assertions: the harness copies the real model-recovery.js
  // into the temp module dir, so analyzeRecoveryTimeline is importable here.
  const { analyzeRecoveryTimeline } = await import(
    `${pathToFileURL(path.join(temp, 'features', 'conversation', 'model-recovery.js')).href}?t=${Date.now()}`
  );
  const persistedUser = { messages: [{ role: 'user', content: [{ type: 'text', text: 'lineage turn' }] }] };

  // Cold-remount mixed forms: a turn interrupted during a recovery wait
  // persists a heartbeat WITHOUT the operation id and a terminal WITH it, and
  // no assistant_done ever lands. The op transition must adopt the turn-keyed
  // entry (one lineage), not split it — otherwise the ambiguity fallback in
  // matchEntry fails and a stale "waiting, retrying" card resurrects.
  const noOpHeartbeat = { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: 1900000000000 };
  const opTerminal = { ...noOpHeartbeat, operation_id: 'lineage-op-1', state: 'recovered', next_retry_at_ms: null };
  const mixedTimeline = [
    { turn_id: 'turn-1', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1001, model_recovery: noOpHeartbeat },
    { turn_id: 'turn-1', event: 'model_recovery', timestamp: 1002, model_recovery: opTerminal },
  ];
  const lineage = analyzeRecoveryTimeline(mixedTimeline);
  assert.equal(lineage.entries.length, 1, 'op transition must adopt the turn-keyed entry, not split the lineage');
  assert.equal(lineage.isReceiptClosed(opTerminal, 'turn-1'), true, 'op-form receipt must read closed');
  assert.equal(lineage.isReceiptClosed(noOpHeartbeat, 'turn-1'), true,
    'no-op-form receipt must read closed through the adopted entry');
  assert.deepEqual(lineage.waitingForegroundReceipts(), [],
    'a recovered lineage must not restore a stale waiting card');
  const staleLane = createNativeLane();
  hydrateNativeLane(staleLane, persistedUser, mixedTimeline, { language: 'en', busy: true });
  assert.equal(staleLane.items.filter(item => item.modelRecovery).length, 0,
    'cold remount of the mixed-form lineage restores no waiting card');

  // Mirror shape: a no-op heartbeat replayed after the op-keyed identity
  // updates that entry in place (newer state wins, operation id preserved) so
  // mixed-form heartbeats do not duplicate the waiting card.
  // Cross-reference: the same adoptReceiptEntry mirror spec is asserted in
  // recovery_review_gaps.test.mjs ("Finding 2" tests), which owns the
  // analyzer-level boundaries including the 5s-window negatives; this block
  // owns the unique hydration round-trip leg below. A mirror-window change
  // must update both files.
  const opHeartbeat = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000000000, operation_id: 'mirror-op-1' };
  const lateNoOpHeartbeat = { state: 'waiting', attempt: 1, max_attempts: 20, next_retry_at_ms: 1900000000001 };
  const mirror = analyzeRecoveryTimeline([
    { turn_id: 'turn-2', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-2', event: 'model_recovery', timestamp: 1001, model_recovery: opHeartbeat },
    { turn_id: 'turn-2', event: 'model_recovery', timestamp: 1002, model_recovery: lateNoOpHeartbeat },
  ]);
  assert.equal(mirror.entries.length, 1, 'a late no-op heartbeat must merge into the op-keyed entry');
  assert.equal(mirror.entries[0].receipt.operation_id, 'mirror-op-1', 'merged entry keeps the operation identity');
  assert.equal(mirror.entries[0].receipt.next_retry_at_ms, 1900000000001, 'newer event state wins in the merge');
  assert.deepEqual(mirror.waitingForegroundReceipts().map(receipt => receipt.operation_id), ['mirror-op-1'],
    'mirror merge keeps one waiting foreground card, not duplicates');
  const mirrorLane = createNativeLane();
  hydrateNativeLane(mirrorLane, persistedUser, [
    { turn_id: 'turn-2', event: 'user_start', timestamp: 1000 },
    { turn_id: 'turn-2', event: 'model_recovery', timestamp: 1001, model_recovery: opHeartbeat },
    { turn_id: 'turn-2', event: 'model_recovery', timestamp: 1002, model_recovery: lateNoOpHeartbeat },
  ], { language: 'en', busy: true });
  assert.equal(mirrorLane.items.filter(item => item.modelRecovery).length, 1,
    'mixed-form heartbeats reload one waiting card');
}


  // ── P2-7 wiring: the live chat:transient_error upsert passes lane.timeline ──
  // so the no-match creation path can consult the shared closure analyzer
  // (model_recovery.test.mjs pins the consult itself; this probe stays for
  // wiring-side discrimination only: the wired call site must keep forwarding
  // the lane timeline). Scenario: A11 probe 5-D
  // — an episode-final lineage (waiting card, recovered terminal live, plus
  // the fetched interrupted row) loses its item-level finality across
  // hydration because hidden terminal items are dropped, so a late replayed
  // same-operation_id waiting receipt re-created a VISIBLE 'retrying' card
  // the merged timeline already marks closed.
  {
    const { upsertRecoveryNotice: upsertForProbe } = await import(
      `${pathToFileURL(path.join(temp, 'features', 'conversation', 'model-recovery.js')).href}?t=${Date.now()}`
    );
    // Capability probe: does the installed upsert consult the 6th closure
    // argument (fail-open otherwise)? At head the consult is installed, so the
    // assertion below must hold loudly; a consult regression flips the probe
    // and fails this test before the self-adapting branch could mask it.
    const closureCapable = (() => {
      const created = [];
      upsertForProbe(
        { operation_id: 'op-wiring-cap', state: 'waiting', attempt: 2, max_attempts: 5 },
        [],
        (text, meta) => created.push({ text, ...meta }),
        'en', null,
        [
          { turn_id: 'T-cap', event: 'user_start', timestamp: 1 },
          { turn_id: 'T-cap', event: 'model_recovery', timestamp: 2, model_recovery: { operation_id: 'op-wiring-cap', state: 'recovered', attempt: 1, max_attempts: 5 } },
        ],
      );
      return created.length === 0;
    })();
    assert.equal(closureCapable, true, 'upsertRecoveryNotice must accept and consult the closure timeline param');
    const t0 = Date.now() - 120_000;
    const waitDeadline = Date.now() + 120_000;
    const wiringUserMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });
    const receipt5D = (state, attempt, retryAt) => ({
      operation_id: 'op5D-wiring', state, attempt, max_attempts: 10, next_retry_at_ms: retryAt,
    });
    const lane = createNativeLane();
    appendLocalUserMessage(lane, 'q');
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: receipt5D('waiting', 1, waitDeadline) }, { language: 'en' });
    applyNativeChatEvent(lane, 'chat:done', { status: 'Completed' }, { language: 'en' }); // recovered, hidden
    hydrateNativeLane(lane, { messages: [wiringUserMsg('q')] }, [
      { turn_id: 'T5D-wiring', event: 'user_start', timestamp: t0 },
      { turn_id: 'T5D-wiring', event: 'model_recovery', timestamp: t0 + 9000, model_recovery: receipt5D('interrupted', 4, waitDeadline) },
    ], { language: 'en', busy: true });
    // Late replayed same-op waiting receipt arriving live through the wired
    // chat:transient_error upsert.
    applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: receipt5D('waiting', 4, waitDeadline + 1000) }, { language: 'en' });
    const reopenedWaits = lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly);
    if (!closureCapable) {
      // Unreachable while the capability probe assert above holds
      // (closureCapable===true there). If that assert is ever relaxed and the
      // consult regresses, this branch must fail loud: the A11 probe 5-D
      // scenario exists to prevent the fail-open card creation, never to pin
      // it as acceptable.
      assert.fail('closure consult regressed: upsert consulted without a closure timeline');
    } else {
      assert.equal(reopenedWaits.length, 0,
        'the wired upsert consults lane.timeline closure: a closed lineage never reopens as a visible card');
    }
    // Control: a brand-new lineage without closure evidence must still create
    // its card through the same wired call site (fail-open preserved).
    const freshLane = createNativeLane();
    appendLocalUserMessage(freshLane, 'q2');
    applyNativeChatEvent(freshLane, 'chat:transient_error', { model_recovery: { operation_id: 'op5D-fresh', state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: waitDeadline } }, { language: 'en' });
    assert.equal(freshLane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length, 1,
      'control: a new lineage still creates its waiting card through the wired upsert');
  }

  // ── Round-12 lane C1, reviewer P2-4: chat:tool_end's blocked-tool arm must
  // not bump the lane epoch for state the liveness detector cannot see. A
  // careful_blocked card is invisible to nativeLaneLiveStateActive, so a
  // stray blocked tool_end (ghost id: no tool item, no question card) set
  // liveChanged=true on an exactly-quiet cold lane and flipped the
  // conservative pending-fetch-failure busyOption from null to false: the
  // open persisted foreground wait was not materialized and the recovery
  // notice silently vanished (the documented bump policy says bumps fire
  // only for state the detector can see). The card push itself stays; only
  // the epoch bump is gated on a detector-visible mutation (matched tool or
  // question card).
  {
    const blockedToolEndLoad = fireBlocked => {
      const lane = createNativeLane();
      const timeline = [
        { event: 'user_start', turn_id: 't1', timestamp: 1000 },
        { event: 'assistant_done', turn_id: 't1', timestamp: 2000, status: 'Completed' },
        { event: 'user_start', turn_id: 't2', timestamp: 3000 },
        { event: 'model_recovery', turn_id: 't2', timestamp: 3100, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 3 } },
      ];
      const saved = { messages: [
        { role: 'user', content: [{ type: 'text', text: 'q1' }] },
        { role: 'assistant', content: [{ type: 'text', text: 'a1' }] },
        { role: 'user', content: [{ type: 'text', text: 'q2' }] },
      ] };
      let pendingCalls = 0;
      const invoke = cmd => {
        if (cmd === 'load_session') return Promise.resolve(saved);
        if (cmd === 'get_session_timeline') return Promise.resolve(timeline);
        if (cmd === 'get_pending_user_inputs') {
          pendingCalls += 1;
          if (pendingCalls === 1 && fireBlocked) {
            applyNativeChatEvent(lane, 'chat:tool_end', {
              id: 'r12-ghost-blocked-tool', name: 'shell',
              metadata: { safety_level: 'dangerous', blocked: true },
            }, { language: 'en' });
          }
          return Promise.reject(new Error('registry down'));
        }
        return Promise.resolve([]);
      };
      return loadNativeSessionLaneSnapshot({ lane, sessionId: 'r12-cold-blocked', language: 'en', invoke })
        .then(result => ({
          busy: result.lane.busy,
          waits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
          blockedCards: result.lane.items.filter(item => item.type === 'careful_blocked').length,
        }));
    };
    assert.deepEqual(await blockedToolEndLoad(false), { busy: true, waits: 1, blockedCards: 0 },
      'control: the cold reopen materializes the persisted foreground wait conservatively');
    assert.deepEqual(await blockedToolEndLoad(true), { busy: true, waits: 1, blockedCards: 1 },
      'a stray blocked tool_end inside the failed-pending window must not drop the persisted open wait');
    // Unit guard on the bump gate itself: a blocked-only tool_end mutates
    // nothing the detector counts, so it must not move the epoch, while the
    // card still materializes; a tool_end that settles a matched running
    // tool card keeps its bump (detector-visible state change).
    const quietLane = createNativeLane();
    const quietBefore = quietLane.eventEpoch;
    applyNativeChatEvent(quietLane, 'chat:tool_end', { id: 'r12-ghost-blocked-tool', name: 'shell', metadata: { safety_level: 'dangerous', blocked: true } }, { language: 'en' });
    assert.equal(quietLane.eventEpoch, quietBefore, 'a blocked-only tool_end must not move the liveness epoch');
    assert.equal(quietLane.items.filter(item => item.type === 'careful_blocked').length, 1,
      'the careful_blocked card itself still materializes on the blocked-only arm');
    const toolLane = createNativeLane();
    applyNativeChatEvent(toolLane, 'chat:tool_start', { id: 'r12-live-tool', name: 'shell', args: {} }, { language: 'en' });
    const liveBefore = toolLane.eventEpoch;
    applyNativeChatEvent(toolLane, 'chat:tool_end', { id: 'r12-live-tool', name: 'shell', output: 'ok', success: true, metadata: { safety_level: 'dangerous', blocked: true } }, { language: 'en' });
    assert.equal(toolLane.eventEpoch, liveBefore + 1, 'a tool_end settling a detector-visible tool card still moves the epoch');
  }

  // ── Round-12 lane C1, task 3: pin reconcileNativeSnapshotBusy's explicit
  // observed-terminal arm (`liveTerminalObserved && !liveAfterTerminal →
  // false`, both the pending-available branch and the failed-pending
  // ternary). Removing the arm kept every suite green because the
  // fall-through returns false whenever the detector is quiet — the arm only
  // bites when PRE-TERMINAL residue keeps nativeLaneLiveStateActive true
  // with no epoch movement after the terminal. The residue here is a stale
  // unpaired user_start row from a rapid-fire double send: chat:done pairs
  // only the newest open start, so the earlier one stays open past the
  // terminal. Without the arm the stale residue reconciles busy=true on a
  // turn that already finished, with nothing left to clear it; the control
  // leg (no terminal) proves the residue is genuinely detector-counted live
  // activity, so the forced idle comes from the arm itself.
  {
    const deferred2 = () => {
      let resolve;
      const promise = new Promise(done => { resolve = done; });
      return { promise, resolve: value => resolve(value) };
    };
    const observedTerminalLoad = ({ fireTerminal, failPending }) => {
      const lane = createNativeLane();
      const timelineReached = deferred2();
      const timelineReply = deferred2();
      const invoke = cmd => {
        if (cmd === 'load_session') return Promise.resolve({ messages: [] });
        if (cmd === 'get_session_timeline') {
          timelineReached.resolve();
          return timelineReply.promise.then(() => []);
        }
        if (cmd === 'get_pending_user_inputs') {
          return failPending ? Promise.reject(new Error('registry down')) : Promise.resolve({ busy: false, pending: [] });
        }
        return Promise.resolve([]);
      };
      const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'r12-terminal-arm', language: 'en', invoke });
      return timelineReached.promise.then(() => {
        applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'r12-terminal-arm', content: 'turn one' }, { language: 'en' });
        applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'r12-terminal-arm', content: 'turn two' }, { language: 'en' });
        if (fireTerminal) {
          applyNativeChatEvent(lane, 'chat:done', { session_id: 'r12-terminal-arm', status: 'Completed' }, { language: 'en' });
        }
        timelineReply.resolve();
        return run.then(result => ({
          busy: result.lane.busy,
          thinking: Boolean(result.lane.thinking && result.lane.thinking.active),
        }));
      });
    };
    assert.deepEqual(await observedTerminalLoad({ fireTerminal: false, failPending: false }), { busy: true, thinking: true },
      'control: the stale open start is detector-counted live activity without an observed terminal');
    assert.deepEqual(await observedTerminalLoad({ fireTerminal: true, failPending: false }), { busy: false, thinking: false },
      'an observed terminal with no later live activity must force the lane idle (healthy pending registry)');
    assert.deepEqual(await observedTerminalLoad({ fireTerminal: true, failPending: true }), { busy: false, thinking: false },
      'an observed terminal with no later live activity must force the lane idle (failed pending fetch)');
  }

  // ── Round-36 (zhuowp review 2027-01-01, P2-1 scenario A): a detached
  // child's wait must not change foreground liveness across an observed
  // terminal. Event-order model: two rapid-fire sends (the earlier user_start
  // stays unpaired — chat:done pairs only the newest), the observed terminal
  // fires, and THEN the child agent's waiting receipt materializes its card
  // before the timeline read returns. The child card bump moved eventEpoch
  // past lastTerminalEpoch, so liveAfterTerminal went true, the observed-
  // terminal idle arm (reconcileNativeSnapshotBusy) was bypassed, and the
  // hadLiveTurn fallback in hydrateNativeLane trusted the stale unmatched
  // start as live activity — busy was
  // restored against the registry's busy=false with no further parent
  // completion expected, disabling sending permanently. The child card is a
  // lane mutation but not foreground activity: its epoch must stay separate
  // from the foreground signal. The foreground control legs pin both sides of
  // the split: a FOREGROUND wait after the terminal is genuine retry activity
  // and keeps the conservative busy contract; no receipt at all stays idle.
  {
    const deferred2 = () => {
      let resolve;
      const promise = new Promise(done => { resolve = done; });
      return { promise, resolve: value => resolve(value) };
    };
    const waitScopeCounts = items => ({
      childWaits: items.filter(item => item?.modelRecovery?.state === 'waiting'
        && !item.legacyConversationOnly
        && item.modelRecovery.agent_id != null && item.modelRecovery.agent_id !== '').length,
      foregroundWaits: items.filter(item => item?.modelRecovery?.state === 'waiting'
        && !item.legacyConversationOnly
        && (item.modelRecovery.agent_id == null || item.modelRecovery.agent_id === '')).length,
    });
    const terminalThenReceiptLoad = (receipt, sends) => {
      const lane = createNativeLane();
      const timelineReached = deferred2();
      const timelineReply = deferred2();
      const invoke = cmd => {
        if (cmd === 'load_session') return Promise.resolve({ messages: [] });
        if (cmd === 'get_session_timeline') {
          timelineReached.resolve();
          return timelineReply.promise.then(() => []);
        }
        if (cmd === 'get_pending_user_inputs') return Promise.resolve({ busy: false, pending: [] });
        return Promise.resolve([]);
      };
      const run = loadNativeSessionLaneSnapshot({ lane, sessionId: 'r36-child-terminal', language: 'en', invoke });
      return timelineReached.promise.then(() => {
        for (let index = 0; index < sends; index += 1) {
          applyNativeChatEvent(lane, 'chat:user_message', { session_id: 'r36-child-terminal', content: `turn ${index + 1}` }, { language: 'en' });
        }
        applyNativeChatEvent(lane, 'chat:done', { session_id: 'r36-child-terminal', status: 'Completed' }, { language: 'en' });
        if (receipt) {
          applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'r36-child-terminal', model_recovery: receipt }, { language: 'en' });
        }
        timelineReply.resolve();
        return run.then(result => ({
          busy: result.lane.busy,
          thinking: Boolean(result.lane.thinking && result.lane.thinking.active),
          ...waitScopeCounts(result.lane.items),
        }));
      });
    };
    assert.deepEqual(await terminalThenReceiptLoad(null, 2), { busy: false, thinking: false, childWaits: 0, foregroundWaits: 0 },
      'control: the observed terminal still forces the lane idle with no receipt');
    assert.deepEqual(await terminalThenReceiptLoad({
      agent_id: 'child-r36a', operation_id: 'op-child-r36a', state: 'waiting',
      attempt: 1, max_attempts: 10, next_retry_at_ms: Date.now() + 120_000,
    }, 2), { busy: false, thinking: false, childWaits: 1, foregroundWaits: 0 },
      'a detached child wait after the observed terminal keeps the lane idle while its card stays visible (P2-1 scenario A)');
    // Foreground discriminator on a cleanly finished turn (a single send pairs
    // fully): a foreground wait arriving after the terminal is genuine retry
    // activity and keeps the conservative busy contract — the fix must only
    // silence the CHILD card's epoch move, never foreground activity.
    assert.deepEqual(await terminalThenReceiptLoad({
      operation_id: 'op-fg-r36a', state: 'waiting', attempt: 1, max_attempts: 10, next_retry_at_ms: Date.now() + 120_000,
    }, 1), { busy: true, thinking: true, childWaits: 0, foregroundWaits: 1 },
      'control: a foreground wait after the terminal keeps the conservative activity contract');
  }

  // ── r13 P2-2 (sealed): the mixed-form fold in mergeReducedForegroundGroups
  // had no per-arm deadline gate. A deadline-refused op-less arm (a stale
  // crashed attempt-5 ceiling, past deadline) folded into the turn's op card
  // anyway: the folded receipt won by attempt alone, the heal grafted the
  // lineage operation_id onto it, and every later live heartbeat of the real
  // wait lost the upsert match on the attempt regression — the fresh wait was
  // frozen at the stale ceiling for its whole lifetime. The fold now gates
  // each op-less arm on the analyzer's same-wait evidence (deadline
  // continuity, or an equal-attempt twin within the adoption tolerance) and
  // renders refused arms beside the op card.
  {
    const pinUserMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });
    const visibleWaits = items => items.filter(item => (
      item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly
    ));
    const staleDeadline = Date.now() - 60_000;
    const freshDeadline = Date.now() + 240_000;
    const lane = createNativeLane();
    lane.items = [
      { id: 1, type: 'user', text: 'q' },
      { id: 2, type: 'system', turnErrorNotice: true, recoveryTurnId: 'ui_1',
        modelRecovery: { state: 'waiting', attempt: 1, max_attempts: 5,
          next_retry_at_ms: freshDeadline, turn_id: 'ui_inner' },
        text: 'waiting (1/5) fresh' },
    ];
    lane.timeline = [
      { turn_id: 'ui_1', event: 'user_start', timestamp: 1000 },
    ];
    hydrateNativeLane(lane, { messages: [pinUserMsg('q')] }, [
      { turn_id: 'turn_1', event: 'user_start', timestamp: 1000 },
      { turn_id: 'turn_1', event: 'model_recovery', timestamp: 2000,
        model_recovery: { state: 'waiting', attempt: 5, max_attempts: 5,
          next_retry_at_ms: staleDeadline, turn_id: 'turn_inner_stale' } },
      { turn_id: 'turn_1', event: 'model_recovery', timestamp: 3000,
        model_recovery: { state: 'waiting', attempt: 1, max_attempts: 5,
          operation_id: 'op9', next_retry_at_ms: freshDeadline, turn_id: 'turn_inner_op' } },
    ], { busy: true, language: 'en' });
    let cards = visibleWaits(lane.items);
    assert.equal(cards.length, 2,
      `the fresh wait and the deadline-refused stale ceiling render both, got ${cards.length}`);
    const freshCard = cards.find(card => card.modelRecovery.next_retry_at_ms === freshDeadline);
    const staleCard = cards.find(card => card.modelRecovery.next_retry_at_ms === staleDeadline);
    assert.ok(freshCard, 'the fresh attempt-1 future card survives');
    assert.ok(staleCard, 'the stale attempt-5 past card stays beside it');
    assert.equal(freshCard.modelRecovery.attempt, 1, 'the fresh card keeps its live attempt');
    assert.equal(freshCard.modelRecovery.operation_id, 'op9', 'the fresh card carries the op9 lineage identity');
    assert.equal(staleCard.modelRecovery.attempt, 5, 'the stale card keeps its crashed ceiling attempt');
    assert.equal(staleCard.modelRecovery.operation_id ?? null, null,
      'the refused op-less arm must not inherit the lineage op id');
    assert.ok(freshCard.text.includes('1/5'), `the fresh copy shows its live attempt: ${freshCard.text}`);
    assert.ok(!freshCard.text.includes('unknown'), `the fresh copy carries the future deadline: ${freshCard.text}`);
    assert.ok(staleCard.text.includes('5/5'), `the stale copy shows the crashed ceiling: ${staleCard.text}`);

    // The live op9 attempt-2 heartbeat must ADVANCE the lineage card instead
    // of being refused against the stale ceiling (the freeze this fix removes).
    const heartbeat = { state: 'waiting', attempt: 2, max_attempts: 5,
      operation_id: 'op9', next_retry_at_ms: freshDeadline + 60_000 };
    applyNativeChatEvent(lane, 'chat:transient_error', { session_id: 'V1', model_recovery: heartbeat }, { language: 'en' });
    cards = visibleWaits(lane.items);
    const advanced = cards.find(card => card.modelRecovery.next_retry_at_ms === heartbeat.next_retry_at_ms);
    assert.ok(advanced, 'the op9 card accepted the live attempt-2 heartbeat');
    assert.equal(advanced.modelRecovery.attempt, 2, 'the lineage card advanced to the live attempt');
    assert.ok(cards.some(card => card.modelRecovery.next_retry_at_ms === staleDeadline
      && card.modelRecovery.attempt === 5), 'the stale ceiling card stays beside after the heartbeat');
  }

  // ── r13 P2-2 keep-side: the fold gate must not over-refuse the ordinary
  // mixed-form shape. Equal attempts whose deadlines sit within
  // adoptReceiptEntry's 5s adoption tolerance (the persisted op row and the
  // live op-less heartbeat of ONE retry loop can stamp the deadline on
  // slightly different clocks) still fold to ONE upsert-addressable card.
  {
    const visibleWaits = items => items.filter(item => (
      item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly
    ));
    const baseDeadline = Date.now() + 120_000;
    const mixLane = createNativeLane();
    mixLane.busy = true;
    applyNativeChatEvent(mixLane, 'chat:user_message', { session_id: 's', content: 'turn 2 prompt' }, { language: 'en' });
    applyNativeChatEvent(mixLane, 'chat:transient_error', { model_recovery: {
      state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: baseDeadline,
    } }, { language: 'en' });
    const mixLocalTs = mixLane.timeline.find(event => event.event === 'user_start').timestamp;
    hydrateNativeLane(mixLane, { messages: [
      { role: 'user', content: [{ type: 'text', text: 'turn 1 prompt' }] },
      { role: 'assistant', content: [{ type: 'text', text: 'turn 1 answer' }] },
      { role: 'user', content: [{ type: 'text', text: 'turn 2 prompt' }] },
    ] }, [
      { turn_id: 'turn_be_1', event: 'user_start', timestamp: mixLocalTs - 30_000 },
      { turn_id: 'turn_be_1', event: 'assistant_done', timestamp: mixLocalTs - 29_000, status: 'Completed' },
      { turn_id: 'turn_be_2', event: 'user_start', timestamp: mixLocalTs + 5 },
      { turn_id: 'turn_be_2', event: 'model_recovery', timestamp: mixLocalTs + 10, model_recovery: {
        state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: baseDeadline + 500,
        operation_id: 'fg-persisted-op',
      } },
    ], { language: 'en', busy: true });
    let cards = visibleWaits(mixLane.items);
    assert.equal(cards.length, 1,
      `the equal-attempt twin within the adoption tolerance still folds to ONE card, got ${cards.length}`);
    assert.equal(cards[0].modelRecovery.operation_id, 'fg-persisted-op',
      'the merged card keeps the op lineage identity');
    assert.equal(cards[0].modelRecovery.attempt, 2, 'the merged card carries the shared attempt');
    // The next live heartbeat of the same lineage updates the ONE card in place.
    applyNativeChatEvent(mixLane, 'chat:transient_error', { session_id: 's', model_recovery: {
      state: 'waiting', attempt: 3, max_attempts: 20, operation_id: 'fg-persisted-op',
      next_retry_at_ms: baseDeadline + 60_000,
    } }, { language: 'en' });
    cards = visibleWaits(mixLane.items);
    assert.equal(cards.length, 1, 'the live heartbeat updates the one card in place');
    assert.equal(cards[0].modelRecovery.attempt, 3, 'the heartbeat receipt wins in place');
  }

  // ── r14 L5 F4: explicit native placements pin for hasEqualAttemptDeadlineTwin
  // (consumed by mergeReducedForegroundGroups). Strict deadline continuity
  // (hasOpLessDeadlineContinuity) refuses unequal deadlines and null deadlines,
  // so every leg below isolates hasEqualAttemptDeadlineTwin directly:
  //   1) equal-attempt mixed pair within 5s (4s skew) collapses to one card,
  //   2) equal-attempt mixed pair with a missing deadline collapses via the
  //      null-deadline arm,
  //   3) equal-attempt mixed pair beyond 5s (6s skew) refuses to collapse,
  //   4) unequal attempts with a missing deadline never collapse.
  {
    const visibleWaits = items => items.filter(item => (
      item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly
    ));
    const hydrateMixedPair = ({ liveReceipt, persistedReceipt, operationId }) => {
      const lane = createNativeLane();
      lane.busy = true;
      applyNativeChatEvent(lane, 'chat:user_message', { session_id: 's-twin', content: 'twin prompt' }, { language: 'en' });
      applyNativeChatEvent(lane, 'chat:transient_error', { model_recovery: liveReceipt }, { language: 'en' });
      const localTs = lane.timeline.find(event => event.event === 'user_start').timestamp;
      hydrateNativeLane(lane, {
        messages: [{ role: 'user', content: [{ type: 'text', text: 'twin prompt' }] }],
      }, [
        { turn_id: 'turn_twin', event: 'user_start', timestamp: localTs + 5 },
        { turn_id: 'turn_twin', event: 'model_recovery', timestamp: localTs + 10, model_recovery: persistedReceipt },
      ], { language: 'en', busy: true });
      return {
        lane,
        cards: visibleWaits(lane.items).filter(item => (
          item.modelRecovery.operation_id === operationId || item.modelRecovery.operation_id == null
        )),
      };
    };

    // 1) Within 5s (4s skew): collapses to one card preserving operation_id.
    const baseDeadline = Date.now() + 120_000;
    const within5s = hydrateMixedPair({
      operationId: 'twin-op-within-5s',
      liveReceipt: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: baseDeadline },
      persistedReceipt: {
        state: 'waiting', attempt: 2, max_attempts: 20,
        next_retry_at_ms: baseDeadline + 4_000, operation_id: 'twin-op-within-5s',
      },
    });
    assert.equal(within5s.cards.length, 1,
      `equal-attempt mixed pair within 5s (4s skew) must collapse to one card, got ${within5s.cards.length}`);
    assert.equal(within5s.cards[0].modelRecovery.operation_id, 'twin-op-within-5s');
    assert.equal(within5s.cards[0].modelRecovery.attempt, 2);
    assert.equal(within5s.cards[0].modelRecovery.next_retry_at_ms, baseDeadline + 4_000);

    // 2) Missing deadline on one side: collapses via the null-deadline arm.
    const nullDeadline = hydrateMixedPair({
      operationId: 'twin-op-null-deadline',
      liveReceipt: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: baseDeadline },
      persistedReceipt: {
        state: 'waiting', attempt: 2, max_attempts: 20,
        next_retry_at_ms: null, operation_id: 'twin-op-null-deadline',
      },
    });
    assert.equal(nullDeadline.cards.length, 1,
      `equal-attempt mixed pair with missing deadline must collapse to one card, got ${nullDeadline.cards.length}`);
    assert.equal(nullDeadline.cards[0].modelRecovery.operation_id, 'twin-op-null-deadline');
    assert.equal(nullDeadline.cards[0].modelRecovery.attempt, 2);
    assert.equal(nullDeadline.cards[0].modelRecovery.next_retry_at_ms, baseDeadline);

    // 3) Beyond 5s (6s skew): refuses to collapse, rendering both cards.
    const beyond5s = hydrateMixedPair({
      operationId: 'twin-op-beyond-5s',
      liveReceipt: { state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: baseDeadline },
      persistedReceipt: {
        state: 'waiting', attempt: 2, max_attempts: 20,
        next_retry_at_ms: baseDeadline + 6_000, operation_id: 'twin-op-beyond-5s',
      },
    });
    assert.equal(beyond5s.cards.length, 2,
      `equal-attempt mixed pair beyond 5s (6s skew) must refuse to collapse, got ${beyond5s.cards.length}`);
    assert.ok(beyond5s.cards.some(card => card.modelRecovery.operation_id === 'twin-op-beyond-5s'
      && card.modelRecovery.next_retry_at_ms === baseDeadline + 6_000));
    assert.ok(beyond5s.cards.some(card => card.modelRecovery.operation_id == null
      && card.modelRecovery.next_retry_at_ms === baseDeadline));

    // 4) Attempt mismatch guard with missing deadline: unequal attempts must not collapse.
    const mismatchedAttempt = hydrateMixedPair({
      operationId: 'twin-op-attempt-mismatch',
      liveReceipt: { state: 'waiting', attempt: 3, max_attempts: 20, next_retry_at_ms: baseDeadline },
      persistedReceipt: {
        state: 'waiting', attempt: 2, max_attempts: 20,
        next_retry_at_ms: null, operation_id: 'twin-op-attempt-mismatch',
      },
    });
    assert.equal(mismatchedAttempt.cards.length, 2,
      `unequal attempts with a missing deadline must not collapse via twin arm, got ${mismatchedAttempt.cards.length}`);
  }

  // ── r13 P3: the regressive-wait guard must normalize the OWNING turn id.
  // The classifier String()-compares each row's turn_id (round-8 A16 P3-1
  // fixed the row side), but the chat:transient_error arm passed the raw
  // open start's turn_id: an all-numeric timeline (turn_id 42 as a number on
  // the start AND the settled prior row) failed the strict compare, the
  // settled lineage was invisible to the guard, and the late regressive
  // waiting replay was recorded as fresh timeline evidence plus a phantom
  // retrying card. Mirror the arm's own owningTurnId normalization (the
  // upsert scope already String()-normalizes the same id).
  {
    const regressiveReceipt = { operation_id: 'op-num-owner', state: 'waiting', attempt: 2, max_attempts: 5, next_retry_at_ms: 1900000000000 };
    const replayRowWaits = lane => lane.timeline.filter(event => (
      event.event === 'model_recovery' && event.model_recovery?.state === 'waiting'
    )).length;
    const numericOwnerLane = createNativeLane();
    numericOwnerLane.timeline.push(
      { turn_id: 42, event: 'user_start', timestamp: 1000 },
      { turn_id: 42, event: 'model_recovery', timestamp: 1010,
        model_recovery: { operation_id: 'op-num-owner', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null } },
    );
    applyNativeChatEvent(numericOwnerLane, 'chat:transient_error', { session_id: 's',
      model_recovery: regressiveReceipt }, { language: 'en' });
    assert.equal(replayRowWaits(numericOwnerLane), 0,
      'a regressive waiting replay on an all-numeric owning turn must be refused (not recorded)');
    assert.equal(numericOwnerLane.items.some(item => item?.modelRecovery?.state === 'waiting'), false,
      'no waiting card may materialize from the regressive replay on a numeric owning turn');

    // Control: the string-typed owner keeps firing the guard.
    const stringOwnerLane = createNativeLane();
    stringOwnerLane.timeline.push(
      { turn_id: '43', event: 'user_start', timestamp: 1000 },
      { turn_id: '43', event: 'model_recovery', timestamp: 1010,
        model_recovery: { operation_id: 'op-num-owner', state: 'recovered', attempt: 1, max_attempts: 5, next_retry_at_ms: null } },
    );
    applyNativeChatEvent(stringOwnerLane, 'chat:transient_error', { session_id: 's',
      model_recovery: { ...regressiveReceipt } }, { language: 'en' });
    assert.equal(replayRowWaits(stringOwnerLane), 0,
      'the string-typed owner control keeps refusing the regressive replay');
  }

  // ── r13 P3: chat:reasoning_done must bump only for DETECTOR-visible
  // drops. settlesReasoning counted non-streaming EMPTY reasoning items,
  // but nativeLaneLiveStateActive never counts non-streaming reasoning: a
  // stale finalize of an already-settled empty item (reasoning_start closed
  // by tool_start's finalizeReasoning) moved the epoch on detector-invisible
  // state, and inside a load window the resulting liveChanged=true with a
  // quiet detector flipped the conservative pending-failure busyOption false
  // and dropped the persisted open wait. The bump now gates on the
  // streaming-item finalize alone (the detector-visible loss); the
  // empty-item drop itself keeps happening, bump-free.
  {
    const reasoningSettleLane = createNativeLane();
    applyNativeChatEvent(reasoningSettleLane, 'chat:reasoning_start', { session_id: 's' }, { language: 'en' });
    // tool_start finalizes the (still empty) streaming reasoning item and
    // leaves a settled empty item behind; tool_end then settles the tool
    // card, so the lane ends quiet with exactly that item.
    applyNativeChatEvent(reasoningSettleLane, 'chat:tool_start', { id: 'r13-empty-reasoning-tool', name: 'shell', args: {} }, { language: 'en' });
    applyNativeChatEvent(reasoningSettleLane, 'chat:tool_end', { id: 'r13-empty-reasoning-tool', output: 'ok', success: true }, { language: 'en' });
    const staleEmptyItem = reasoningSettleLane.items.find(item => item?.type === 'reasoning');
    assert.ok(staleEmptyItem && !staleEmptyItem.streaming && !staleEmptyItem.text,
      'precondition: the lane holds a settled empty reasoning item');
    const quietBefore = reasoningSettleLane.eventEpoch;
    applyNativeChatEvent(reasoningSettleLane, 'chat:reasoning_done', { session_id: 's' }, { language: 'en' });
    assert.equal(reasoningSettleLane.eventEpoch, quietBefore,
      'dropping a non-streaming empty reasoning item is detector-invisible and must not move the epoch');
    assert.equal(reasoningSettleLane.items.some(item => item?.type === 'reasoning'), false,
      'the empty reasoning item is still dropped');

    // Keep-side: finalizing a STREAMING reasoning item removes live state
    // the detector counts — that bump must stay.
    const streamingLane = createNativeLane();
    applyNativeChatEvent(streamingLane, 'chat:reasoning_start', { session_id: 's' }, { language: 'en' });
    const streamingBefore = streamingLane.eventEpoch;
    applyNativeChatEvent(streamingLane, 'chat:reasoning_done', { session_id: 's' }, { language: 'en' });
    assert.equal(streamingLane.eventEpoch, streamingBefore + 1,
      'finalizing a streaming reasoning item still moves the epoch (detector-visible loss)');
  }

  // Load-window leg: the same stale finalize during a failed-pending load
  // must not flip the conservative busy and drop the persisted open wait.
  {
    const reasoningDoneLoad = fireDone => new Promise(resolveCase => {
      const lane = createNativeLane();
      applyNativeChatEvent(lane, 'chat:reasoning_start', { session_id: 's' }, { language: 'en' });
      applyNativeChatEvent(lane, 'chat:tool_start', { id: 'r13-load-reasoning-tool', name: 'shell', args: {} }, { language: 'en' });
      applyNativeChatEvent(lane, 'chat:tool_end', { id: 'r13-load-reasoning-tool', output: 'ok', success: true }, { language: 'en' });
      const timeline = [
        { event: 'user_start', turn_id: 't1', timestamp: 1000 },
        { event: 'assistant_done', turn_id: 't1', timestamp: 2000, status: 'Completed' },
        { event: 'user_start', turn_id: 't2', timestamp: 3000 },
        { event: 'model_recovery', turn_id: 't2', timestamp: 3100, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 3 } },
      ];
      const saved = { messages: [
        { role: 'user', content: [{ type: 'text', text: 'q1' }] },
        { role: 'assistant', content: [{ type: 'text', text: 'a1' }] },
        { role: 'user', content: [{ type: 'text', text: 'q2' }] },
      ] };
      let pendingCalls = 0;
      const invoke = cmd => {
        if (cmd === 'load_session') return Promise.resolve(saved);
        if (cmd === 'get_session_timeline') return Promise.resolve(timeline);
        if (cmd === 'get_pending_user_inputs') {
          pendingCalls += 1;
          if (pendingCalls === 1 && fireDone) {
            return new Promise((_resolve, reject) => {
              setTimeout(() => {
                applyNativeChatEvent(lane, 'chat:reasoning_done', { session_id: 's' }, { language: 'en' });
                reject(new Error('registry down'));
              }, 20);
            });
          }
          return Promise.reject(new Error('registry down'));
        }
        return Promise.resolve([]);
      };
      loadNativeSessionLaneSnapshot({ lane, sessionId: 'r13-reasoning-done', language: 'en', invoke })
        .then(result => resolveCase({
          pendingUnavailable: result.pendingUnavailable,
          busy: result.lane.busy,
          waits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
        }));
    });
    assert.deepEqual(await reasoningDoneLoad(false), { pendingUnavailable: true, busy: true, waits: 1 },
      'control: the cold reopen materializes the persisted foreground wait conservatively');
    assert.deepEqual(await reasoningDoneLoad(true), { pendingUnavailable: true, busy: true, waits: 1 },
      'a stale empty-reasoning finalize inside the failed-pending window must not drop the persisted open wait');
  }

  // ── r13 P3: a send armed before the loader starts must not keep
  // liveChanged=true after its in-window rollback. startOptimisticActive was
  // captured BEFORE the awaits and OR-ed unconditionally into liveChanged;
  // when the send rejected mid-load, removeLocalUserMessage restored the
  // epoch/turnSeq counters (to values the capture had already passed) and
  // cleared the undo, yet the stale capture still forced liveChanged=true —
  // with a quiet detector the conservative pending-failure busyOption
  // flipped false and the persisted foreground wait was dropped. liveChanged
  // now reads the POST-await undo state, and counters may only count as
  // activity when they ADVANCED (a rollback restore can only lower them).
  {
    const rollbackLoad = rollback => new Promise(resolveCase => {
      const lane = createNativeLane();
      const optimisticId = appendLocalUserMessage(lane, 'r13 rollback q');
      const timeline = [
        { event: 'user_start', turn_id: 't1', timestamp: 1000 },
        { event: 'assistant_done', turn_id: 't1', timestamp: 2000, status: 'Completed' },
        { event: 'user_start', turn_id: 't2', timestamp: 3000 },
        { event: 'model_recovery', turn_id: 't2', timestamp: 3100, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 3 } },
      ];
      const saved = { messages: [
        { role: 'user', content: [{ type: 'text', text: 'q1' }] },
        { role: 'assistant', content: [{ type: 'text', text: 'a1' }] },
        { role: 'user', content: [{ type: 'text', text: 'q2' }] },
      ] };
      let pendingCalls = 0;
      const invoke = cmd => {
        if (cmd === 'load_session') return Promise.resolve(saved);
        if (cmd === 'get_session_timeline') return Promise.resolve(timeline);
        if (cmd === 'get_pending_user_inputs') {
          pendingCalls += 1;
          if (pendingCalls === 1 && rollback) {
            return new Promise((_resolve, reject) => {
              setTimeout(() => {
                // The send rejects while the loader's await is parked: the
                // rollback clears the undo and restores the counters.
                removeLocalUserMessage(lane, optimisticId);
                reject(new Error('registry down'));
              }, 20);
            });
          }
          return Promise.reject(new Error('registry down'));
        }
        return Promise.resolve([]);
      };
      loadNativeSessionLaneSnapshot({ lane, sessionId: 'r13-optimistic-rollback', language: 'en', invoke })
        .then(result => resolveCase({
          pendingUnavailable: result.pendingUnavailable,
          busy: result.lane.busy,
          foregroundWaits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
        }));
    });
    assert.deepEqual(await rollbackLoad(false), { pendingUnavailable: true, busy: true, foregroundWaits: 0 },
      'control: the still-armed optimistic start keeps the lane live and supersedes the prior wait');
    assert.deepEqual(await rollbackLoad(true), { pendingUnavailable: true, busy: true, foregroundWaits: 1 },
      'an in-window send rollback restores quiet state and must not drop the persisted foreground wait');
  }

  // ── r14 L7 F3: pin the six never-bump arms promised by the liveness epoch
  // policy comment in applyNativeChatEvent (chat:usage, chat:mode_changed,
  // chat:memory, chat:shell_task_status, chat:plan_resolved,
  // chat:approval_resolved). None of their branches may move eventEpoch on a
  // quiet lane — including active state/card settlement arms — and none may
  // defeat the conservative pending-fetch-failure busy arm.
  {
    const quietProbes = [
      ['chat:usage positive', 'chat:usage',
        { session_id: 's-nb', input_tokens: 4200, context_window: 128_000 }, true],
      ['chat:usage zero no-op', 'chat:usage',
        { session_id: 's-nb', input_tokens: 0 }, false],
      ['chat:mode_changed', 'chat:mode_changed',
        { session_id: 's-nb', mode: 'plan' }, false],
      ['chat:memory populated', 'chat:memory',
        { session_id: 's-nb', runtime_path: '/tmp/mem.md', items: [{ id: 'm1', kind: 'profile', text: 'concise replies' }] }, true],
      ['chat:memory empty', 'chat:memory',
        { session_id: 's-nb', runtime_path: '', items: [] }, true],
      ['chat:shell_task_status ghost', 'chat:shell_task_status',
        { session_id: 's-nb', tool_id: 'ghost-shell', task_id: 'task-1', status: 'Completed', exit_code: 0 }, false],
      ['chat:plan_resolved ghost', 'chat:plan_resolved',
        { session_id: 's-nb', plan_id: 'ghost-plan', action: 'discard_plan' }, false],
      ['chat:approval_resolved ghost', 'chat:approval_resolved',
        { session_id: 's-nb', approval_id: 'ghost-appr', decision: 'allow' }, false],
      ['chat:approval_resolved invalid decision', 'chat:approval_resolved',
        { session_id: 's-nb', approval_id: 'ghost-appr', decision: 'bogus' }, false],
    ];
    for (const [label, eventName, payload, expectedChanged] of quietProbes) {
      const quietLane = createNativeLane();
      const epochBefore = quietLane.eventEpoch;
      const changed = applyNativeChatEvent(quietLane, eventName, payload, { language: 'en' });
      assert.equal(changed, expectedChanged, `${label}: dispatch return value must match contract`);
      assert.equal(quietLane.eventEpoch, epochBefore,
        `${label}: never-bump arm must leave eventEpoch unchanged on a quiet lane`);
    }

    // Active-mutation arms for the three item-settling handlers: even when the
    // dispatch mutates an existing card/tool item, eventEpoch must stay put.
    const shellLane = createNativeLane();
    applyNativeChatEvent(shellLane, 'chat:tool_start', { id: 'nb-tool-1', name: 'exec_shell', args: { command: 'sleep 1' } }, { language: 'en' });
    const shellEpochBefore = shellLane.eventEpoch;
    assert.equal(applyNativeChatEvent(shellLane, 'chat:shell_task_status', {
      session_id: 's-nb', tool_id: 'nb-tool-1', task_id: 'task-nb', status: 'Completed', exit_code: 0, stdout_tail: 'ok',
    }, { language: 'en' }), true, 'chat:shell_task_status active arm settles matched tool');
    assert.equal(shellLane.items.find(item => item.toolId === 'nb-tool-1')?.state, 'done');
    assert.equal(shellLane.eventEpoch, shellEpochBefore,
      'chat:shell_task_status active arm must not move eventEpoch');

    const planLane = createNativeLane();
    applyNativeChatEvent(planLane, 'chat:plan_ready', {
      session_id: 's-nb',
      plan_id: 'nb-plan-1',
      plan_snapshot: { explanation: 'step', items: [{ step: 's1', status: 'pending' }] },
      todos_snapshot: null,
    }, { language: 'en' });
    const planEpochBefore = planLane.eventEpoch;
    assert.equal(applyNativeChatEvent(planLane, 'chat:plan_resolved', {
      session_id: 's-nb', plan_id: 'nb-plan-1', action: 'discard_plan',
    }, { language: 'en' }), true, 'chat:plan_resolved active arm freezes matched plan card');
    assert.equal(planLane.items.find(item => item.planId === 'nb-plan-1')?.cardState, 'frozen');
    assert.equal(planLane.eventEpoch, planEpochBefore,
      'chat:plan_resolved active arm must not move eventEpoch');

    for (const [decision, expectedCardState, expectedResolved] of [
      ['allow', 'allowed', true],
      ['unknown', 'unknown', false],
    ]) {
      const approvalLane = createNativeLane();
      applyNativeChatEvent(approvalLane, 'chat:approval_required', {
        session_id: 's-nb', approval_id: `nb-appr-${decision}`, tool_name: 'exec_shell', description: 'run',
      }, { language: 'en' });
      const apprEpochBefore = approvalLane.eventEpoch;
      assert.equal(applyNativeChatEvent(approvalLane, 'chat:approval_resolved', {
        session_id: 's-nb', approval_id: `nb-appr-${decision}`, decision,
      }, { language: 'en' }), true, `chat:approval_resolved (${decision}) settles matched card`);
      const apprCard = approvalLane.items.find(item => item.approvalId === `nb-appr-${decision}`);
      assert.equal(apprCard?.cardState, expectedCardState);
      assert.equal(apprCard?.resolved, expectedResolved);
      assert.equal(approvalLane.eventEpoch, apprEpochBefore,
        `chat:approval_resolved (${decision}) active arm must not move eventEpoch`);
    }

    // Load-window consequence for the three never-bump arms absent from the
    // followup matrix (chat:usage, chat:mode_changed, chat:memory): none may
    // flip conservative pending-fetch-failure busy and drop the persisted wait.
    const loadWithNeverBumpEvent = eventSpec => {
      const lane = createNativeLane();
      const timeline = [
        { event: 'user_start', turn_id: 't1', timestamp: 1000 },
        { event: 'assistant_done', turn_id: 't1', timestamp: 2000, status: 'Completed' },
        { event: 'user_start', turn_id: 't2', timestamp: 3000 },
        { event: 'model_recovery', turn_id: 't2', timestamp: 3100, model_recovery: { state: 'waiting', attempt: 1, max_attempts: 3 } },
      ];
      const saved = { messages: [
        { role: 'user', content: [{ type: 'text', text: 'q1' }] },
        { role: 'assistant', content: [{ type: 'text', text: 'a1' }] },
        { role: 'user', content: [{ type: 'text', text: 'q2' }] },
      ] };
      let pendingCalls = 0;
      const invoke = cmd => {
        if (cmd === 'load_session') return Promise.resolve(saved);
        if (cmd === 'get_session_timeline') return Promise.resolve(timeline);
        if (cmd === 'get_pending_user_inputs') {
          pendingCalls += 1;
          if (pendingCalls === 1 && eventSpec) {
            applyNativeChatEvent(lane, eventSpec[0], eventSpec[1], { language: 'en' });
          }
          return Promise.reject(new Error('registry down'));
        }
        return Promise.resolve([]);
      };
      return loadNativeSessionLaneSnapshot({ lane, sessionId: 'r14-never-bump', language: 'en', invoke })
        .then(result => ({
          pendingUnavailable: result.pendingUnavailable,
          busy: result.lane.busy,
          waits: result.lane.items.filter(item => item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly).length,
        }));
    };
    assert.deepEqual(await loadWithNeverBumpEvent(null), { pendingUnavailable: true, busy: true, waits: 1 },
      'control: failed pending fetch conservatively materializes persisted open wait');
    for (const eventSpec of [
      ['chat:usage', { session_id: 'r14-never-bump', input_tokens: 900, context_window: 64_000 }],
      ['chat:mode_changed', { session_id: 'r14-never-bump', mode: 'auto' }],
      ['chat:memory', { session_id: 'r14-never-bump', runtime_path: '/tmp/m.md', items: [{ id: 'm1', kind: 'profile', text: 'note' }] }],
    ]) {
      assert.deepEqual(await loadWithNeverBumpEvent(eventSpec), { pendingUnavailable: true, busy: true, waits: 1 },
        `${eventSpec[0]} during failed-pending window must not drop the persisted open wait`);
    }
  }

  // ── r14 L5 F3: behavioral pin for settleRecoveryEvent (model-recovery.js),
  // the classic desktop/web bridges' chat:done settlement entry. Drive it with
  // realistic bridge state/payload shapes across settled outcomes, language
  // forwarding, child-wait preservation, and non-matching/defensive inputs.
  {
    const {
      recoveryNotice,
      settleRecoveryEvent,
    } = await import(
      `${pathToFileURL(path.join(temp, 'features', 'conversation', 'model-recovery.js')).href}?t=${Date.now()}`
    );
    assert.equal(globalThis.PinvouModelRecovery.settleRecoveryEvent, settleRecoveryEvent,
      'classic bridges global surface must expose settleRecoveryEvent');

    const deadline = Date.now() + 120_000;
    const baseFgReceipt = {
      operation_id: 'classic-fg-1', state: 'waiting', attempt: 2, max_attempts: 20, next_retry_at_ms: deadline,
    };
    const baseChildReceipt = {
      agent_id: 'classic-child-1', operation_id: 'classic-child-op', state: 'waiting',
      attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
    };
    const makeBridgeState = (language = 'en') => ({
      settings: { language },
      chatItems: [
        { type: 'user', text: 'classic prompt' },
        {
          type: 'system',
          turnErrorNotice: true,
          text: recoveryNotice(baseFgReceipt, language),
          modelRecovery: { ...baseFgReceipt },
        },
        {
          type: 'system',
          turnErrorNotice: true,
          text: recoveryNotice(baseChildReceipt, language),
          modelRecovery: { ...baseChildReceipt },
        },
        {
          type: 'system',
          turnErrorNotice: true,
          legacyConversationOnly: true,
          text: 'already interrupted notice',
          modelRecovery: {
            operation_id: 'classic-already-int', state: 'interrupted',
            attempt: 4, max_attempts: 20, next_retry_at_ms: null,
          },
        },
      ],
    });

    // Clean completion: foreground wait settles to recovered + hidden; child wait
    // and already-settled items stay untouched.
    const completedState = makeBridgeState('en');
    settleRecoveryEvent({ session_id: 's-classic', status: 'Completed', error: null }, completedState);
    assert.equal(completedState.chatItems[1].modelRecovery.state, 'recovered',
      'Completed without error settles foreground waiting notice to recovered');
    assert.equal(completedState.chatItems[1].legacyConversationOnly, true,
      'recovered foreground notice is hidden via legacyConversationOnly');
    assert.equal(completedState.chatItems[2].modelRecovery.state, 'waiting',
      'detached child waiting notice outlives foreground Completed');
    assert.equal(completedState.chatItems[2].legacyConversationOnly, undefined);
    assert.equal(completedState.chatItems[2].text, recoveryNotice(baseChildReceipt, 'en'));
    assert.equal(completedState.chatItems[3].modelRecovery.state, 'interrupted',
      'already non-waiting recovery item stays untouched');
    assert.equal(completedState.chatItems[3].text, 'already interrupted notice');

    // Cancelled / interrupted outcomes (including case-insensitive Canceled and
    // omitted error field): foreground settles to cancelled with updated copy.
    for (const payload of [
      { session_id: 's-classic', status: 'Interrupted', error: null },
      { session_id: 's-classic', status: 'Cancelled' },
      { session_id: 's-classic', status: 'canceled', error: '' },
    ]) {
      const cancelState = makeBridgeState('en');
      settleRecoveryEvent(payload, cancelState);
      assert.equal(cancelState.chatItems[1].modelRecovery.state, 'cancelled',
        `${payload.status} without error settles foreground waiting notice to cancelled`);
      assert.equal(cancelState.chatItems[1].legacyConversationOnly, undefined);
      assert.equal(cancelState.chatItems[1].text, recoveryNotice(cancelState.chatItems[1].modelRecovery, 'en'));
      assert.ok(!cancelState.chatItems[1].text.includes('Next attempt'),
        'cancelled notice copy must not retain Next attempt wording');
      assert.equal(cancelState.chatItems[2].modelRecovery.state, 'waiting',
        'detached child waiting notice outlives foreground cancellation');
    }

    // Failed / error-bearing completion: foreground settles to stopped.
    for (const payload of [
      { session_id: 's-classic', status: 'Failed', error: 'HTTP 502 upstream' },
      { session_id: 's-classic', status: 'Completed', error: 'trailing failure detail' },
    ]) {
      const stoppedState = makeBridgeState('en');
      settleRecoveryEvent(payload, stoppedState);
      assert.equal(stoppedState.chatItems[1].modelRecovery.state, 'stopped',
        `${payload.status} with error settles foreground waiting notice to stopped`);
      assert.equal(stoppedState.chatItems[1].legacyConversationOnly, undefined);
      assert.equal(stoppedState.chatItems[1].text, recoveryNotice(stoppedState.chatItems[1].modelRecovery, 'en'));
      assert.equal(stoppedState.chatItems[2].modelRecovery.state, 'waiting',
        'detached child waiting notice outlives foreground failure');
    }

    // Language forwarding from state.settings.language (en vs zh produce distinct copy).
    const zhState = makeBridgeState('zh');
    settleRecoveryEvent({ session_id: 's-classic', status: 'Interrupted', error: null }, zhState);
    const enState = makeBridgeState('en');
    settleRecoveryEvent({ session_id: 's-classic', status: 'Interrupted', error: null }, enState);
    assert.notEqual(zhState.chatItems[1].text, enState.chatItems[1].text,
      'settleRecoveryEvent must forward state.settings.language to recoveryNotice');
    assert.equal(zhState.chatItems[1].text, recoveryNotice(zhState.chatItems[1].modelRecovery, 'zh'));

    // Non-matching status (neither Completed nor Interrupted/Cancelled): settles
    // foreground conservatively to stopped rather than leaving waiting or recovered.
    for (const payload of [
      { session_id: 's-classic', status: '', error: null },
      { session_id: 's-classic', status: 'Running', error: null },
      {},
    ]) {
      const unknownState = makeBridgeState('en');
      settleRecoveryEvent(payload, unknownState);
      assert.equal(unknownState.chatItems[1].modelRecovery.state, 'stopped',
        `non-matching status (${JSON.stringify(payload.status)}) settles foreground wait to stopped`);
      assert.equal(unknownState.chatItems[1].legacyConversationOnly, undefined);
      assert.equal(unknownState.chatItems[2].modelRecovery.state, 'waiting');
    }

    // Defensive / missing payload & state shapes must not throw or corrupt items.
    settleRecoveryEvent();
    settleRecoveryEvent({});
    settleRecoveryEvent(undefined, { chatItems: [] });
    settleRecoveryEvent({ status: 'Completed' });
    settleRecoveryEvent({}, {});
    settleRecoveryEvent({ session_id: 's-other' }, { settings: {} });
    settleRecoveryEvent({ status: 'Completed' }, { chatItems: [], settings: {} });
    settleRecoveryEvent({ status: 'Completed' }, { chatItems: null, settings: null });
    const sparseState = { chatItems: [null, { type: 'assistant', text: 'plain reply' }] };
    settleRecoveryEvent({ status: 'Completed' }, sparseState);
    assert.deepEqual(sparseState.chatItems, [null, { type: 'assistant', text: 'plain reply' }],
      'null and non-recovery chatItems survive settleRecoveryEvent untouched');
  }

  // ── r14 L14 F4: discriminating pins for sendErrorTurnIds exclusions across
  // hydration placement, ui_turn_index alignment, and turn-id mapping.
  // A send_error ghost turn sitting between two real turns must be excluded at
  // each hydration site; discarding sendErrorTurnIds shifts recovery slice
  // placement, resurrects a settled foreground wait, misattributes an
  // Interrupted turn record, or mispairs a local turn onto the ghost.
  {
    const t0 = Date.now() - 60_000;
    const deadline = Date.now() + 120_000;
    const userMsg = text => ({ role: 'user', content: [{ type: 'text', text }] });
    const orderOf = items => items.map(item => (
      item.type === 'user'
        ? `user:${item.text}`
        : (item.modelRecovery ? `recovery:${item.modelRecovery.operation_id}` : item.type)
    ));

    // Site 1 (deriveHydrationRecoveryPlacements — laneTimeline exclusion):
    // Ghost has NO persisted bubble in saved.messages, so rebuiltUserCount (3)
    // equals visibleUserStarts.length (3) ONLY when sendErrorTurnIds excludes
    // turn_ghost. Without exclusion, alignmentStarts falls back to userStarts
    // (length 4), shifting turn_2 from slice 1 to slice 2 and pushing the
    // turn-2 recovery notice past user:turn three.
    {
      const lane2152 = createNativeLane();
      lane2152.items.push(
        { id: 1, type: 'user', text: 'turn one' },
        { id: 2, type: 'user', text: 'turn two' },
        {
          id: 3, type: 'system', turnErrorNotice: true, text: 'child wait in turn two',
          modelRecovery: {
            agent_id: 'child-2152', operation_id: 'child-2152-op', state: 'waiting',
            attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
          },
        },
      );
      lane2152.timeline.push(
        { turn_id: 'turn_1', event: 'user_start', timestamp: t0 + 2 },
        { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 202 },
      );
      hydrateNativeLane(lane2152, {
        messages: [userMsg('turn one'), userMsg('turn two'), userMsg('turn three')],
      }, [
        { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
        { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 50, status: 'Completed' },
        { turn_id: 'turn_ghost_2152', event: 'user_start', timestamp: t0 + 100 },
        { turn_id: 'turn_ghost_2152', event: 'assistant_done', timestamp: t0 + 110, status: 'send_error' },
        { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 200 },
        { turn_id: 'turn_2', event: 'assistant_done', timestamp: t0 + 250, status: 'Completed' },
        { turn_id: 'turn_3', event: 'user_start', timestamp: t0 + 300 },
      ], { language: 'en', busy: true });
      assert.deepEqual(orderOf(lane2152.items),
        ['user:turn one', 'user:turn two', 'recovery:child-2152-op', 'user:turn three'],
        'excluding laneTimeline send_error ghost keeps turn-2 recovery slice before turn three');
    }

    // Site 1 companion (deriveHydrationRecoveryPlacements — foreground hiddenPriorSettles scope check):
    // Without a persisted ghost bubble, turn_2 resolves to slice 1 (matching
    // priorUserIndex 1) so the locally cancelled foreground wait suppresses the
    // lagging disk row; discarding sendErrorTurnIds shifts turn_2 to index 2
    // (>= rebuiltUserCount 2 -> sliceIndex null) and resurrects the wait.
    {
      const lane2152Fg = createNativeLane();
      lane2152Fg.items.push(
        { id: 1, type: 'user', text: 'real turn one' },
        { id: 2, type: 'user', text: 'real turn two' },
        {
          id: 3, type: 'system', turnErrorNotice: true, legacyConversationOnly: true,
          text: 'cancelled locally',
          modelRecovery: {
            operation_id: 'fg-2152-op', state: 'cancelled', attempt: 1, max_attempts: 5, next_retry_at_ms: null,
          },
        },
      );
      lane2152Fg.timeline.push(
        { turn_id: 'ui_only_1', event: 'user_start', timestamp: t0 },
      );
      hydrateNativeLane(lane2152Fg, {
        messages: [userMsg('real turn one'), userMsg('real turn two')],
      }, [
        { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
        { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 50, status: 'Completed' },
        { turn_id: 'turn_ghost_fg', event: 'user_start', timestamp: t0 + 100 },
        { turn_id: 'turn_ghost_fg', event: 'assistant_done', timestamp: t0 + 110, status: 'send_error' },
        { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 200 },
        {
          turn_id: 'turn_2', event: 'model_recovery', timestamp: t0 + 210,
          model_recovery: {
            operation_id: 'fg-2152-op', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
          },
        },
      ], { language: 'en', busy: true });
      const visibleFgWaits = lane2152Fg.items.filter(item => (
        item?.modelRecovery?.state === 'waiting' && !item.legacyConversationOnly
      ));
      assert.equal(visibleFgWaits.length, 0,
        'excluding laneTimeline send_error ghost preserves turn-2 sliceIndex for hiddenPriorSettles');
    }

    // Site 2 (deriveHydrationRecoveryPlacements — priorTimeline exclusion):
    // Ghost sits between turn_1 and turn_2 in priorTimeline (absent from
    // fetchedTimeline and priorItems). Partial prior lane (2 users vs 3 saved
    // users) disables ordinal fallback, so priorUserSlices[1] decides placement:
    // excluding ui_ghost_2173 yields priorUserSlices = [0, 1] (turn-2 slice);
    // discarding it yields [0, null, 1] and pushes the recovery card past turn three.
    {
      const lane2173 = createNativeLane();
      lane2173.items.push(
        { id: 1, type: 'user', text: 'turn one' },
        { id: 2, type: 'user', text: 'turn two' },
        {
          id: 3, type: 'system', turnErrorNotice: true, text: 'child wait prior ghost',
          modelRecovery: {
            agent_id: 'child-2173', operation_id: 'child-2173-op', state: 'waiting',
            attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
          },
        },
      );
      lane2173.timeline.push(
        { turn_id: 'turn_1', event: 'user_start', timestamp: t0 + 2 },
        { turn_id: 'ui_ghost_2173', event: 'user_start', timestamp: t0 + 100 },
        { turn_id: 'ui_ghost_2173', event: 'assistant_done', timestamp: t0 + 110, status: 'send_error' },
        { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 202 },
      );
      hydrateNativeLane(lane2173, {
        messages: [userMsg('turn one'), userMsg('turn two'), userMsg('turn three')],
      }, [
        { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
        { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 50, status: 'Completed' },
        { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 200 },
        { turn_id: 'turn_2', event: 'assistant_done', timestamp: t0 + 250, status: 'Completed' },
        { turn_id: 'turn_3', event: 'user_start', timestamp: t0 + 300 },
      ], { language: 'en', busy: true });
      assert.deepEqual(orderOf(lane2173.items),
        ['user:turn one', 'user:turn two', 'recovery:child-2173-op', 'user:turn three'],
        'excluding priorTimeline send_error ghost keeps priorUserSlices aligned so turn-2 recovery stays before turn three');
    }

    // Site 3 (hydrateNativeLane — ui_turn_index alignment lane.timeline exclusion):
    // Ghost sits between turn_1 (Interrupted) and open turn_2 with NO persisted
    // ghost bubble. Excluding turn_ghost makes visibleMergedStarts align 1:1
    // with hydrated users (length 2) so turn_1 gets ui_turn_index=0 and turn_2
    // gets ui_turn_index=1; discarding it enters the deficit branch and deletes
    // ui_turn_index on both visible starts.
    {
      const lane3126 = createNativeLane();
      hydrateNativeLane(lane3126, {
        messages: [userMsg('first real turn'), userMsg('second real turn')],
      }, [
        { turn_id: 'turn_1', event: 'user_start', timestamp: t0 },
        { turn_id: 'turn_1', event: 'assistant_done', timestamp: t0 + 50, status: 'Interrupted', error: 'Rate limit exceeded: turn one' },
        { turn_id: 'turn_ghost_3126', event: 'user_start', timestamp: t0 + 100 },
        { turn_id: 'turn_ghost_3126', event: 'assistant_done', timestamp: t0 + 110, status: 'send_error' },
        { turn_id: 'turn_2', event: 'user_start', timestamp: t0 + 200 },
      ], { language: 'en', busy: true });
      const start3126 = id => lane3126.timeline.find(event => event.event === 'user_start' && event.turn_id === id);
      assert.equal(start3126('turn_1')?.ui_turn_index, 0,
        'excluding lane.timeline send_error ghost stamps aligned ui_turn_index=0 on turn_1');
      assert.equal(start3126('turn_2')?.ui_turn_index, 1,
        'excluding lane.timeline send_error ghost stamps aligned ui_turn_index=1 on turn_2');
      assert.equal(start3126('turn_ghost_3126')?.ui_turn_index, undefined,
        'send_error ghost itself stays unindexed');
      const turns3126 = projectNativeLane(lane3126, 'ghost-3126', { language: 'en' }).turns;
      assert.deepEqual(turns3126.map(turn => turn.userText), ['first real turn', 'second real turn']);
      assert.equal(turns3126[0].status, 'Interrupted',
        'turn 1 keeps its Interrupted terminal via aligned ui_turn_index');
      assert.ok(String(turns3126[0].error || '').includes('Rate limit exceeded: turn one'),
        'turn 1 retains its own error card');
      assert.notEqual(turns3126[1].status, 'Interrupted',
        'turn 2 must not inherit turn 1 Interrupted');
      assert.equal(turns3126[1].error, null,
        'turn 2 stays error-free');
    }

    // Site 4 (hydrateNativeLane — priorStartTextByTurnId priorTimeline exclusion):
    // Excluding ui_ghost_3137 aligns priorVisibleStarts with priorUserTexts so
    // the unpaired local start matches its hydrated bubble by text (slot 2)
    // instead of falling back to the last positional trailing slot (slot 3).
    {
      const lane3137 = createNativeLane();
      lane3137.items.push(
        { id: 1, type: 'user', text: 'other prompt' },
        { id: 2, type: 'user', text: 'target prompt' },
      );
      lane3137.timeline.push(
        { turn_id: 'ui_other_3137', event: 'user_start', timestamp: t0 + 5 },
        { turn_id: 'ui_ghost_3137', event: 'user_start', timestamp: t0 - 500_000 },
        { turn_id: 'ui_ghost_3137', event: 'assistant_done', timestamp: t0 - 499_900, status: 'send_error' },
        { turn_id: 'ui_target_3137', event: 'user_start', timestamp: t0 - 400_000 },
      );
      hydrateNativeLane(lane3137, {
        messages: [
          userMsg('fetched one'),
          userMsg('fetched two'),
          userMsg('target prompt'),
          userMsg('trailing prompt'),
        ],
      }, [
        { turn_id: 'turn_fetched_3137', event: 'user_start', timestamp: t0 },
      ], { language: 'en', busy: false });
      const targetStart = lane3137.timeline.find(event => event.event === 'user_start' && event.turn_id === 'ui_target_3137');
      assert.equal(targetStart?.ui_turn_index, 2,
        'excluding priorTimeline send_error ghost aligns priorStartTextByTurnId to slot 2 instead of positional slot 3');
    }

    // Site 5 (mapLocalTurnIdsToFetched — ghostTurnIds exclusion):
    // When a send_error ghost turn shares a foreground operation_id with the
    // real fetched turn (beyond the 5-minute timestamp pairing window), an
    // earlier clock anchor lets timestamp proximity pair the local start onto
    // the nearby ghost if op-mapping fails. Excluding the ghost leaves a unique
    // op-match target (turn_real_map); discarding it makes fetchedByOp ambiguous
    // (size 2) and lets timestamp proximity hijack ui_local_map onto turn_ghost_map.
    {
      const opMapFetched = {
        operation_id: 'op-ghost-map', state: 'waiting', attempt: 1, max_attempts: 5, next_retry_at_ms: deadline,
      };
      const opMapLocal = {
        ...opMapFetched, attempt: 2, next_retry_at_ms: deadline + 15_000,
      };
      const lane1564 = createNativeLane();
      lane1564.items.push(
        { id: 1, type: 'user', text: 'anchor turn' },
        { id: 2, type: 'user', text: 'real turn' },
        { id: 3, type: 'system', turnErrorNotice: true, text: 'waiting map', modelRecovery: { ...opMapLocal } },
      );
      lane1564.timeline.push(
        { turn_id: 'turn_anchor_map', event: 'user_start', timestamp: t0 - 1005 },
        { turn_id: 'turn_anchor_map', event: 'assistant_done', timestamp: t0 - 505, status: 'Completed' },
        { turn_id: 'ui_local_map', event: 'user_start', timestamp: t0 + 5 },
        { turn_id: 'ui_local_map', event: 'model_recovery', timestamp: t0 + 15, model_recovery: { ...opMapLocal } },
      );
      hydrateNativeLane(lane1564, {
        messages: [userMsg('anchor turn'), userMsg('real turn')],
      }, [
        { turn_id: 'turn_anchor_map', event: 'user_start', timestamp: t0 - 1000 },
        { turn_id: 'turn_anchor_map', event: 'assistant_done', timestamp: t0 - 500, status: 'Completed' },
        { turn_id: 'turn_ghost_map', event: 'user_start', timestamp: t0 },
        { turn_id: 'turn_ghost_map', event: 'model_recovery', timestamp: t0 + 10, model_recovery: { ...opMapFetched } },
        { turn_id: 'turn_ghost_map', event: 'assistant_done', timestamp: t0 + 200, status: 'send_error' },
        { turn_id: 'turn_real_map', event: 'user_start', timestamp: t0 + 400_000 },
        { turn_id: 'turn_real_map', event: 'model_recovery', timestamp: t0 + 400_010, model_recovery: { ...opMapFetched } },
      ], { language: 'en', busy: true });
      const localMapRow = lane1564.timeline.find(event => (
        event.event === 'model_recovery' && event.model_recovery?.attempt === 2
      ));
      assert.equal(localMapRow?.turn_id, 'turn_real_map',
        'excluding send_error ghost in mapLocalTurnIdsToFetched binds local recovery to turn_real_map, never turn_ghost_map');
      assert.deepEqual(lane1564.timeline.filter(event => event.event === 'user_start').map(event => event.turn_id),
        ['turn_anchor_map', 'turn_ghost_map', 'turn_real_map'],
        'ui_local_map pairs cleanly onto turn_real_map without leaving a duplicate start');
    }
  }

  console.log('code_native_lane.test.mjs: all assertions passed');
} finally {
  rmSync(temp, { recursive: true, force: true });
}
