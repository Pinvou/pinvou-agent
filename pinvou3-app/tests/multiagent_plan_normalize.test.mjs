/** 多智能体（会话内主动委派，ADR-0006）薄层契约：桥、专家卡、只读面板与取消级联。 */
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';
import {
  isTranscriptChunk,
  mergeTranscriptMessages,
  startSubagentTranscriptPolling,
  startTranscriptPolling,
} from '../src/features/multiagent/runState.mjs';
import {
  fileChangeStat,
  projectSubagentTranscript,
  resolveSubagentIdentity,
  resolveSubagentPresentation,
  subagentAncestorIds,
  subagentObjectiveName,
  splitSubagentTitle,
  subagentOrdinalLabel,
  subagentRoleOrdinals,
  visibleSubagentTreeRows,
  windowSubagentTranscript,
} from '../src/features/multiagent/subagent-conversation.mjs';
import {
  captureConversationScrollPosition,
  expertDelegationText,
  isExpertDelegationCall,
  presentConversationItems,
  restoreConversationScrollPosition,
} from '../src/features/conversation/conversation-model.js';

const here = path.dirname(fileURLToPath(import.meta.url));
const read = (...parts) => fs.readFileSync(path.join(here, '..', ...parts), 'utf8');
const source = read('src', 'platform', 'tauri', 'bridge', 'multiagent.js');
const panelSource = read('src', 'features', 'multiagent', 'SubagentTranscriptPanel.jsx');
const toolRenderersSource = read('src', 'features', 'tools', 'tool-renderers.jsx');
const subagentPanelEventSource = read('src', 'features', 'multiagent', 'subagent-panel-event.mjs');
const timelineSource = read('src', 'features', 'conversation', 'ConversationTimeline.jsx');
const chatViewSource = read('src', 'features', 'chat', 'ChatView.jsx');
const commandSource = read('src-tauri', 'src', 'app', 'commands', 'multiagent.rs');
const memoryCommandSource = read('src-tauri', 'src', 'app', 'commands', 'memory.rs');
const interactionCommandSource = read('src-tauri', 'src', 'app', 'commands', 'interaction.rs');
const interactionBridgeSource = read('src', 'platform', 'tauri', 'bridge', 'interaction.js');
const settingsSource = read('src', 'features', 'settings', 'composer-shared.jsx');
const i18nSource = ['zh', 'en', 'ja'].map((l) => read('src', 'shared', 'i18n', `${l}.js`)).join('\n'); // 拆分后三语在 i18n/ 目录
const poolSource = read('src-tauri', 'src', 'features', 'assistant', 'engine_pool.rs');
// wave3 起多智能体状态注释随 SessionModeState 迁至 sessions 特性域
// （core/mode_state.rs 只剩跨层协议类型），契约断言跟随定义位置。
const modeStateSource = read('src-tauri', 'src', 'features', 'sessions', 'mode_state.rs');
const rosterSource = read('src-tauri', 'src', 'features', 'assistant', 'expert_roster.rs');
const personasSource = read('src-tauri', 'src', 'features', 'personas', 'mod.rs');
test('多智能体第一阶段只在桌面宿主开放', () => {
  const platform = read('src', 'shared', 'platform.js');
  const bootstrap = read('src', 'platform', 'web', 'bootstrap.js');
  const webBridge = read('src', 'platform', 'web', 'bridge.js');
  const policy = JSON.parse(read('src', 'platform', 'web', 'access-policy.json'));

  assert.match(platform, /\bmultiAgent:\s*true\b/, '桌面默认能力必须显式开放');
  assert.doesNotMatch(bootstrap, /\bmultiAgent\s*:\s*true\b/, 'Web capability 不得提前开放');

  for (const command of [
    'set_multi_agent_mode',
    'list_subagent_transcripts',
    'read_subagent_transcript',
  ]) {
    assert.equal(policy.allowed_commands.includes(command), false, `${command} 必须保持桌面专属`);
    assert.equal(webBridge.includes(command), false, `Web bridge 不得代理 ${command}`);
  }
});

test('共享界面不订阅废弃运行态，并阻止 Web 续写多智能体会话', () => {
  const main = read('src', 'app', 'main.jsx');
  const detached = read('src', 'app', 'DetachedShell.jsx');
  const tauriBridge = read('src', 'platform', 'tauri', 'bridge.js');
  const remoteCommands = read('src-tauri', 'src', 'app', 'commands', 'remote_control.rs');

  assert.doesNotMatch(
    main,
    /APP_BRIDGE_STATE_DOMAINS\s*=\s*\[[\s\S]{0,400}['"]multiAgent['"]/,
    '多智能体投影由命令与 DOM 事件提供，不得订阅已退役的空运行态',
  );
  assert.doesNotMatch(detached, /useBridgeState\(\[[\s\S]{0,300}['"]multiAgent['"]/);
  assert.doesNotMatch(tauriBridge, /activeRunId/, '旧 Workflow 运行台账状态不得残留');
  assert.match(
    chatViewSource,
    /const isMultiAgentReadOnly = !MULTI_AGENT_ENABLED\s*&& !!\(bs && bs\.modeState && bs\.modeState\.multiAgent\)/,
    'Web 只读判定看会话级开关（modeState.multiAgent 双端同步）',
  );
  assert.match(chatViewSource, /data-testid="multiagent-desktop-only"/);
  assert.match(settingsSource, /const canMultiAgent = can\('multiAgent'\)/, '开关行必须按 capability 门禁');
  assert.match(
    remoteCommands,
    /let mode_state = store\.mode_state\(&session_id\);\s*\n\s*ensure_web_chat_session_supported\(mode_state\.multi_agent\)\?;/,
    'Web 续写必须校验多智能体开关（桌面专属）',
  );
  assert.match(
    remoteCommands,
    /ensure_web_chat_posture_executable\(mode_state\.mode\)\?;/,
    'Web 续写必须校验可执行姿态（Plan/Yolo 服务端防线）',
  );
  assert.equal((i18nSource.match(/uiMultiAgent:/g) || []).length, 3, '多智能体界面必须提供中英日文案');
});

test('多智能体能力门禁与会话策略契约（multiagent_desktop_scope 独有断言回迁）', () => {
  const codex = read('src', 'features', 'codex', 'CodexAcpView.jsx');
  const settings = read('src', 'features', 'settings', 'composer-shared.jsx');
  const appRoot = read('src-tauri', 'src', 'lib.rs');
  const policy = read('src-tauri', 'src', 'features', 'assistant', 'session_policy.rs');
  const bridge = read('src-tauri', 'src', 'features', 'assistant', 'platform', 'bridge.rs');
  const engine = read('src-tauri', 'src', 'features', 'assistant', 'engine.rs');
  const builderStart = bridge.indexOf('pub(crate) fn build_engine_config_for_multi_agent');
  const builderEnd = bridge.indexOf('pub fn ', builderStart + 10);
  const multiAgentBuilder = bridge.slice(builderStart, builderEnd);

  // 产品开关不得改写普通 Engine 的 subagents_enabled（#162 复审 P1：整体关闭会
  // 误伤原生 Code 会话的底座 agent/agents/*/workflow 能力）。
  assert.doesNotMatch(
    bridge,
    /subagents_enabled\s*&=\s*self\.session_policy/,
    '不得把产品入口收缩当成禁用底座委派能力的开关',
  );
  assert.match(
    policy,
    /pub fn supports_multi_agent_mode\(&self\)[\s\S]{0,160}SessionMode::Plain \| SessionMode::Code/,
    'Work/Plain 与原生 Code 都开放 Pinvou 多智能体产品能力',
  );
  assert.match(
    bridge,
    /pub fn multi_agent_mode_available[\s\S]{0,500}!external_acp && self\.session_policy\(session_id\)\.supports_multi_agent_mode\(\)/,
    '最终能力必须同时检查产品模式与原生/外部 ACP 运行时轴',
  );
  assert.match(
    appRoot,
    /set_external_acp_session_predicate[\s\S]{0,300}acp_pool\.is_acp\(session_id\)/,
    '外部 ACP 判定必须由进程内同一份 AcpPool 注入，不能靠前端隐藏入口',
  );
  assert.match(
    bridge,
    /cfg\.workspace = roots\.execution;[\s\S]{0,120}cfg\.subagent_state_root = Some\(roots\.ledger\);/,
    '引擎执行根与 delegated-agent 状态根必须显式分离',
  );
  assert.ok(builderStart >= 0 && builderEnd > builderStart, '必须保留多智能体专用配置入口');
  assert.doesNotMatch(
    multiAgentBuilder,
    /enroll_expert_roles|roots\.ledger/,
    '多智能体配置不得再向会话 ledger 写入或从中加载专家 TOML',
  );
  assert.match(engine, /bridge\.multi_agent_mode_available\(session_id\)/);
  assert.match(
    codex,
    /nativeMultiAgentEnabled\s*=\s*nativeMultiAgentAvailable\s*&&\s*nativeMultiAgentSelected/,
    '旧状态不得绕过会话策略重新启用多智能体展示',
  );
  assert.match(settings, /multiAgentEnabled:\s*multiAgentEnabledProp/);
  assert.match(settings, /if \(onToggleMultiAgent\) await onToggleMultiAgent\(!multiAgentOn\)/);
  // The swarm count row delegates to the shared event contract
  // (subagent-panel-event.mjs); the payload shape and host/agentId guards are
  // pinned on that module.
  assert.match(
    toolRenderersSource,
    /dispatchOpenSubagent\(null, sessionId\)/,
  );
  assert.match(
    subagentPanelEventSource,
    /detail: \{ agentId, sessionId: sessionId \|\| null \}/,
  );
  // Pin the guard's code shape, not the adjacent comment wording: the intent
  // is that the host check precedes the agentId check, and that agentId=null
  // passes (it opens the panel's list state for the swarm count row) while
  // undefined does not.
  assert.match(
    subagentPanelEventSource,
    /if \(typeof window === 'undefined'(?: \|\| typeof window\.dispatchEvent !== 'function')?\) return;\s*(?:\/\/[^\n]*\n\s*)*if \(!agentId && agentId !== null\) return;/,
    'the subagent panel poll must guard on both the host and agentId; agentId=null is allowed to open the panel list state (the swarm count row entry point)',
  );
});
test('空白新对话切换多智能体后立即通知界面，且不提前物化会话', async () => {
  const root = {};
  vm.runInNewContext(read('src', 'shared', 'bridge-shared-helpers.js') + '\n' + interactionBridgeSource, { window: root, globalThis: root });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.interaction;
  const state = {
    activeSessionId: null,
    pendingDraftMultiAgent: false,
    modeState: { mode: 'yolo', multiAgent: false },
  };
  let notifyCount = 0;
  let invokeCount = 0;
  const api = factory({
    state,
    notify() { notifyCount += 1; },
    async invoke() { invokeCount += 1; return {}; },
  });

  await api.setMultiAgentMode(true);
  assert.equal(state.pendingDraftMultiAgent, true);
  assert.equal(state.modeState.multiAgent, true);
  assert.equal(notifyCount, 1, '草稿态开启后必须立即发布一次状态快照');
  assert.equal(invokeCount, 0, '开关本身不得为了反馈而提前创建后端会话');

  await api.setMultiAgentMode(false);
  assert.equal(state.pendingDraftMultiAgent, false);
  assert.equal(state.modeState.multiAgent, false);
  assert.equal(notifyCount, 2, '草稿态关闭也必须立即反馈，且前一次调用不得卡住 in-flight 闸');
  assert.equal(invokeCount, 0);
});

/** 装载 bridge 模块并取回它注册的工厂，用最小 context 跑出内部函数。 */
function loadFeature(invokeImpl) {
  const dispatched = [];
  const root = {
    dispatchEvent(event) { dispatched.push(event); return true; },
    CustomEvent: class {
      constructor(type, options) {
        this.type = type;
        this.detail = options && options.detail;
      }
    },
  };
  vm.runInNewContext(source, { window: root, globalThis: root });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.multiagent;
  const listeners = {};
  const state = { multiAgent: {} };
  const api = factory({
    state,
    notify() {},
    invoke: invokeImpl || (async () => ({})),
    listen(name, fn) { listeners[name] = fn; },
  });
  return { api, state, listeners, dispatched };
}

// ── 桥：薄层契约 ────────────────────────────────────────────────────────────

test('桥不再维护运行状态机，只暴露发起与只读投影', () => {
  const { api, listeners } = loadFeature();
  assert.deepEqual(
    Object.keys(api).sort(), // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is the assertion's expectation
    ['listSubagentTranscripts', 'readSubagentTranscript'],
    '台账/审批/运行列表与 startRun 独立入口的 API 已随 ADR-0006 退役',
  );
  assert.deepEqual(
    Object.keys(listeners).sort(), // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is the assertion's expectation
    ['multiagent:agent_complete', 'multiagent:agent_progress'],
    '只监听子智能体进展/完成，不重建运行状态机',
  );
  assert.doesNotMatch(source, /approval_required/, '审批链已退役');
  assert.doesNotMatch(source, /awaiting_approval/, '运行状态机已退役');
});

test('详情读取把 offset/revision 游标原样交给后端', async () => {
  const calls = [];
  const chunk = { messages: [], next_offset: 42, revision: 'rev-1', reset: false };
  const { api } = loadFeature(async (name, args) => {
    calls.push({ name, args });
    return chunk;
  });

  const initial = await api.readSubagentTranscript('run-1', 'agent_a');
  assert.equal(initial.next_offset, 42);
  assert.equal(calls[0].name, 'read_subagent_transcript');
  assert.equal(Object.hasOwn(calls[0].args, 'offset'), false, '首次读取不伪造游标');

  await api.readSubagentTranscript('run-1', 'agent_a', { offset: 42, revision: 'rev-1' });
  assert.equal(calls[1].args.offset, 42);
  assert.equal(calls[1].args.revision, 'rev-1');
});

test('子智能体事件由共享桥转成 DOM 事件，是否投影由会话视图决定', () => {
  const { listeners, dispatched } = loadFeature();
  listeners['multiagent:agent_progress']({
    payload: { session_id: 'chat-1', agent_id: 'agent_a1', role_id: 'scout', status: '检索中', worker_status: 'model_wait' },
  });
  listeners['multiagent:agent_complete']({
    payload: { session_id: 'wf-2', agent_id: 'agent_b2', role_id: 'builder', failed: true },
  });
  assert.equal(dispatched.length, 2, '普通会话（非 wf-）的子智能体事件同样转发');
  assert.equal(dispatched[0].type, 'pinvou:subagent-update');
  assert.equal(dispatched[0].detail.sessionId, 'chat-1');
  assert.equal(dispatched[0].detail.agentId, 'agent_a1');
  assert.equal(dispatched[0].detail.status, '检索中');
  // 结构化生命周期令牌与 worker ledger 同词表；缺失时必须是 null（旧引擎
  // payload 兼容），不能把自由文本短语冒充成令牌。
  assert.equal(dispatched[0].detail.workerStatus, 'model_wait');
  assert.equal(dispatched[1].detail.done, true);
  assert.equal(dispatched[1].detail.failed, true);
  listeners['multiagent:agent_progress']({
    payload: { session_id: 'chat-1', agent_id: 'agent_a1', status: '检索中' },
  });
  assert.equal(dispatched[2].detail.workerStatus, null, '旧 payload 无 worker_status 时回退 null');
});

test('forwarder 必须转发结构化 worker_status，展示层不得解析进展短语', () => {
  const forwarderSource = read('src-tauri', 'src', 'features', 'assistant', 'forwarder.rs');
  // AgentProgress 事件自带 activity.worker_status（底座明言 UI 不得从展示
  // 文本反推生命周期态）；漏转它会让台账令牌与实时短语互相覆盖，运行中的
  // 子智能体状态标签在“排队中/运行中”之间来回闪烁。
  const armStart = forwarderSource.indexOf('Event::AgentProgress {');
  assert.ok(armStart >= 0, 'AgentProgress 转发臂必须存在');
  const arm = forwarderSource.slice(armStart, forwarderSource.indexOf('Event::AgentProgress { .. }', armStart));
  assert.match(
    arm,
    /"worker_status": deepseek_tui::tools::subagent::agent_worker_status_name\(\s*activity\.worker_status,?\s*\)/,
    'AgentProgress 臂必须把 activity.worker_status 折成 ledger 词表令牌随 payload 下发',
  );
  // mailbox 的 ToolCallStarted 合成事件同样必须带令牌（工具执行中），且经
  // agent_worker_status_name 从枚举派生：手写 "running_tool" 字面量会在底座
  // 改词表时静默分叉。
  assert.match(
    forwarderSource,
    /MM::ToolCallStarted \{[\s\S]{0,900}agent_worker_status_name\(\s*AgentWorkerStatus::RunningTool,?\s*\)/,
    'ToolCallStarted 合成 payload 必须携带经枚举派生的 running_tool 令牌',
  );
});

// ── 停止/回收：取消级联（ADR-0006 批次 A 的行为锁） ─────────────────────────

test('停止按钮与引擎回收都级联取消子智能体', () => {
  const cancelStart = poolSource.indexOf('pub async fn cancel(');
  const cancelEnd = poolSource.indexOf('pub async fn', cancelStart + 10);
  const cancelBody = poolSource.slice(cancelStart, cancelEnd);
  assert.ok(
    cancelBody.includes('Op::CancelSubAgents'),
    '主对话「停止」按钮是子智能体唯一确定性停止入口，必须级联取消',
  );
  assert.match(
    poolSource,
    /fn shutdown_cancel_cascade_ops\(\) -> \[Op; 2\] \{\s*\[Op::CancelSubAgents, Op::Shutdown\]/,
    '回收路径先取消后关闭，顺序由同通道 FIFO 保证',
  );
});

// ── 会话级开关 + 每轮委派提醒（Rust 源结构契约） ─────────────────────────────

test('旧独立入口退役：多智能体经会话级开关 + spawn 级蜂群契约 + 每轮专家候选行', () => {
  // Swarm phase 2: the per-turn delegation-reminder composer is retired. The
  // mode contract rides spawn-level EngineConfig.instructions
  // (features/assistant/swarm.rs), and the per-turn dynamic content is only
  // the expert candidate lines, which must come from the same snapshot as the
  // fleet config.
  assert.doesNotMatch(
    commandSource,
    /delegation_reminder_with_roles|DelegationLimits|delegation_limits_for|compose_delegation_turn|SWARM_MODE_PROMPT/,
    '逐轮委派提醒组装器（含 SWARM_MODE_PROMPT）已随二期退役，不得回潮',
  );
  assert.match(commandSource, /pub\(crate\) fn prepare_delegation_turn\(/, '普通发送与方案接受必须复用同一轮装配入口');
  // 发送内容与匹配源的分离由 Rust 类型系统强制：`MatchSource` newtype 让
  // “匹配看原文、发送看组装稿”的参数次序错误直接变成编译错误。但类型只
  // 保证次序——`MatchSource(&full)` 一样能编译，所以调用位“匹配源到底是
  // 哪个字符串”仍需正则钉住；chat.rs 已在 frontend filter 里，纯 Rust 改动
  // 也能触发本文件。
  assert.match(commandSource, /snapshot\.available_role_lines\(match_source\)/, '候选提醒必须从本轮名册快照按匹配源筛选，避免提示与实际派工错位');
  // 「匹配源到底是哪根串」由 app/commands/multiagent.rs 的
  // match_source_call_sites_pass_the_unassembled_text 以 include_str! 钉在
  // rust-test（对任何 Rust 改动必跑，无路由依赖），此处不再重复。
  assert.match(rosterSource, /personas::executable_cards\(\)/, '每轮名册与候选必须一次读取可执行专家卡，不能逐张读取形成竞态');
  assert.match(personasSource, /pub fn executable_cards\(\)[\s\S]{0,900}filter\(\|card\| !card\.conversational_only\)/, '纯对话专家卡不得注册为执行型子智能体');
  assert.match(rosterSource, /if score > 0 \{/, '用户自创卡与内置卡同门槛：必须与本轮任务有文本相关性才进入候选');
  assert.match(rosterSource, /b_user\.cmp\(&a_user\)/, '用户自创卡仅在分数并列时优先，不再凭身份无条件占位');
  // 蜂群契约正文的产品签发边界（worktree 隔离、按收益判断、[BLOCKED]、
  // name=/ASCII、profile_query、去强制化、不教 schema 外字段）统一钉在
  // features/assistant/swarm.rs 的 swarm_contract_keeps_product_boundaries：
  // 它在真正随 swarm.rs 变化而触发的 rust-test job 里运行且断言更强（另钉
  // action=roster、48、type=/profile= 分工等），此处不再维护一份换行重排就
  // 误报的正则副本；每轮候选上限（8）由 expert_roster 的行为测试按真实
  // 截断结果钉住，常量字面另由 expert_roster 的
  // expert_candidate_limit_is_the_registered_product_number 钉死（行为测试
  // 只能证上限 ≤10）。
  assert.doesNotMatch(
    memoryCommandSource,
    /prepend_delegation_replay_reminder|prepare_delegation_turn/,
    '编辑重发不再拼接任何提醒或候选：契约在 spawn 级 instructions，重放只逐字重发编辑后的原文',
  );
  assert.match(
    memoryCommandSource,
    /let reservation = pool\s*\.reserve_turn\(&sid\)/,
    '编辑重发仍必须先占 turn 槽，不能与模式切换交错',
  );
  assert.match(
    memoryCommandSource,
    /user_display_message\(new_message\.clone\(\)\)[\s\S]{0,250}edit_last_turn_reserved\(&sid, new_message, display_message, reservation\)/,
    '编辑重发的模型内容与界面/落盘历史逐字同源，不受注入污染',
  );
  assert.match(
    interactionCommandSource,
    /pub async fn set_multi_agent_mode\(/,
    '开关命令在 interaction 域',
  );
  assert.match(
    interactionCommandSource,
    /validate_session_id\(&session_id\)[\s\S]{0,900}reconfigure_multi_agent_mode/,
    '任何副作用之前必须先做 id 形状校验（paths 只是 join，防 ../ 穿越）',
  );
  assert.match(
    interactionCommandSource,
    /\.load\(&session_id\)[\s\S]{0,900}reconfigure_multi_agent_mode/,
    '会话必须确实存在才允许做副作用（防孤儿目录）',
  );
  assert.match(
    interactionCommandSource,
    /reconfigure_multi_agent_mode\(&session_id, enabled\)/,
    '开关切换必须走资源策略重配入口',
  );
  assert.match(
    poolSource,
    /reconfigure_multi_agent_mode[\s\S]{0,500}\.marketplace_uninstall\s*\.reserve\(&self\.turn_lifecycles\.for_session\(session_id\)\)\?[\s\S]{0,700}turn_lock\.lock\(\)\.await[\s\S]{0,300}set_multi_agent\(session_id, enabled\)[\s\S]{0,300}evict_locked\(session_id\)/,
    '生成中拒绝切换；状态持久化与旧引擎回收必须和发送原子串行',
  );
  assert.doesNotMatch(
    poolSource,
    /Op::SetFleetRoster|enroll_expert_roles|has_expert_role_projection/,
    '专家名册由每轮 route 的 fleet.profiles 提供，不得再走会被 spawn refresh 覆盖的热推或会话写盘',
  );
  assert.match(
    commandSource,
    /PreparedDelegationTurn[\s\S]{0,300}ExpertRosterSnapshot[\s\S]{0,2200}snapshot\.available_role_lines\(match_source\)[\s\S]{0,300}expert_snapshot: Some\(snapshot\)/,
    '候选提醒与实际 route 必须持有同一个专家快照',
  );
  assert.doesNotMatch(
    rosterSource,
    /tools\.insert\("posture"/,
    '专家名册只承载身份与人设，不得另设专家级权限姿态',
  );
  assert.doesNotMatch(
    poolSource,
    /workflow_host_disallowed_tools/,
    '广播/回收不再按会话形态改写禁用列表——工具面与主线持平',
  );

  const assistantBridgeSource = read('src-tauri', 'src', 'features', 'assistant', 'platform', 'bridge.rs');
  const engineSource = read('src-tauri', 'src', 'features', 'assistant', 'engine.rs');
  assert.match(
    assistantBridgeSource,
    /MULTI_AGENT_MAX_SPAWN_DEPTH:\s*u32\s*=\s*2/,
  );
  assert.match(
    assistantBridgeSource,
    /cfg\.instructions[\s\S]{0,120}swarm_instruction_source\(\)/,
    '蜂群契约经 EngineConfig.instructions 在多智能体引擎 spawn 时注入一次（不逐轮）',
  );
  // 4/8 分档常量不再在这里钉声明：bridge.rs 的 Rust 测试按构建出的引擎配置
  // 实值钉住（max_subagents/launch_concurrency 断言），钉声明对真实上限改动
  // 不敏感（改运行时钳制、留声明，测试照样绿）。
  assert.match(
    assistantBridgeSource,
    /build_multi_agent_send_message_op[\s\S]{0,700}build_multi_agent_hook_executor/,
    'SendMessage 每轮覆盖 engine hook，因此多智能体发送路径必须重新携带深度护栏',
  );
  assert.match(
    engineSource,
    /if self\.multi_agent_enabled[\s\S]{0,500}build_multi_agent_send_message_op/,
    '只有多智能体引擎使用受限发送路径，普通对话保持底座行为',
  );
  assert.match(
    poolSource,
    /late sweep of deleted chat/,
    '普通会话删除一律延迟清扫（裸 agent 对所有会话可用，不只开关开启的）',
  );
  // The gap spans the whole spawn + SyncSession block, so code and comment
  // bytes ride along (engine cold-start phase timing is inserted between the
  // declaration and the EngineEntry insert). Keep headroom: this pins
  // "computed once at spawn and recorded", not byte distance. Distance
  // 3200 → 4800 (round-11 review: measured 3148 at origin/main → 4088 at
  // this head; the tri-mode spawn-site profile derivation widened the span —
  // still far tighter than the sibling 12,000-gap pins in this file) → 6000
  // (round-4 zhuowp review: the posture catch-up under the entries lock rides
  // in the same gap by design — the recorded value is still computed once at
  // spawn) → 9000 (round-34 M-1: the pre-lock posture snapshot + ruleset
  // composition + the refresh-epoch re-check ride in the same gap — measured
  // 8397 at this head; the recorded value is still computed once at spawn,
  // the composition only moved above the publication lock).
  assert.match(
    poolSource,
    /let spawned_at_ms = Self::now_epoch_ms\(\);[\s\S]{0,9000}spawned_at_ms,/,
    'the engine must record its epoch timestamp for transcript zombie-worker screening (computed once at spawn; the steer-id generation comes from the process-monotonic incarnation sequence, zhuowp re-review P1-2)',
  );
  assert.match(
    poolSource,
    /steer_incarnation_seq[\s\S]{0,400}fetch_add\(1, Ordering::Relaxed\)/,
    'steer-id generations must come from a process-monotonic incarnation sequence (wall-clock milliseconds collide for same-tick rebuilds, zhuowp re-review P1-2)',
  );
  assert.equal(
    (poolSource.match(/map\(\|e\| \(e\.engine\.clone\(\), e\.steer_incarnation\)\)/g) || []).length,
    3,
    'steer, withdraw_steer, and the ack-based handle_with_incarnation helper must each read the incarnation from the entry as their generation (consumption wiring: reverting to spawned_at_ms revives the same-tick collision; every site must stay locked)',
  );
  const transcriptsSource = read('src-tauri', 'src', 'features', 'multiagent', 'transcripts.rs');
  assert.match(
    transcriptsSource,
    /fn projected_worker_status\(/,
    '非终态 worker 的存活判定必须走纪元比对（引擎存在 ≠ 老 worker 还活着）',
  );
  const multiagentCommandSource2 = read('src-tauri', 'src', 'app', 'commands', 'multiagent.rs');
  assert.match(
    multiagentCommandSource2,
    /engine_epoch_ms\(&run_id\)/,
    'transcripts 命令传引擎纪元而非 handle_for 存在性',
  );
  assert.doesNotMatch(
    interactionCommandSource,
    /ensure_default_roles/,
    '不再播种旧版默认角色——专家池卡片统一投影为 exp-* profile',
  );
  assert.match(
    poolSource,
    /reconfigure_multi_agent_mode[\s\S]{0,700}if enabled && !self\.swarm_mode_available\(session_id\)[\s\S]{0,900}self\.store\.set_multi_agent\(session_id, enabled\)/,
    '开启前必须先执行能力门禁（swarm 可用性含定时会话排除）；开关只持久化会话策略，不再生成磁盘名册',
  );
  // The trailing gap spans whole helper functions, so comment bytes ride
  // along; keep headroom for comment-only churn (the English translation
  // pass alone pushed it past 9000; this pins ordering, not byte distance).
  assert.match(
    assistantBridgeSource,
    /build_multi_agent_dt_config[\s\S]{0,500}config\.fleet = Some\(snapshot\.fleet_config\(\)\.clone\(\)\)[\s\S]{0,12000}resolve_multi_agent_runtime_route_for_model/,
    '多智能体启动和每轮 route 都必须通过底座原生 fleet.profiles 注入专家',
  );
  // Same 3200 → 4800 reset as the spawn-distance pin above: the span now
  // covers the build_engine_config_for_multi_agent → _with_profile
  // indirection added by this PR's profile-aware spawn seam (measured 4088
  // at this head; the semantic chain itself is unchanged).
  assert.match(
    assistantBridgeSource,
    /build_engine_config_for_multi_agent[\s\S]{0,4800}FleetRoster::load\([\s\S]{0,160}snapshot\.fleet_config\(\)[\s\S]{0,80}&cfg\.workspace/,
    '初始名册必须把全局配置与实际 execution workspace 合并，允许项目同名 profile 按底座规则覆盖',
  );
  // Wave-2 拆分后 sessions 职责分散在 mod.rs 与 mode_state/store/retention 等
  // 子模块。契约检查的是「sessions 模块整体」的行为不变式,故拼接整个目录;
  // 未拆分时(仅 mod.rs)行为不变。
  const sessionsDir = path.join(here, '..', 'src-tauri', 'src', 'features', 'sessions');
  const sessionsSource = fs
    .readdirSync(sessionsDir)
    .filter((f) => f.endsWith('.rs'))
    .sort() // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is the assertion's expectation
    .map((f) => fs.readFileSync(path.join(sessionsDir, f), 'utf8'))
    .join('\n');
  assert.match(
    sessionsSource,
    /fn save_multi_agent_flags/,
    '开关必须持久化——Web 门禁与每轮注入都依据它，重启不能静默关闭',
  );
  assert.match(
    sessionsSource,
    /store\.load_multi_agent_flags\(\)/,
    '启动时必须恢复开关清单',
  );
  assert.match(
    sessionsSource,
    /pub fn set_multi_agent\([\s\S]{0,400}-> Result<\(\)>/,
    'set_multi_agent 必须把落盘失败向上抛（界面不得谎报开启成功）',
  );
  assert.match(
    sessionsSource,
    /pub fn save_multi_agent_flags\(&self\)[\s\S]{0,900}atomic_write_private\(&file,/,
    '开关清单落盘必须走私有 atomic_write_private 助手，进程中途退出不得留半个 JSON',
  );
  const filesystemSource = read('src-tauri', 'src', 'platform', 'filesystem.rs');
  assert.match(
    filesystemSource,
    /create_new\(true\)[\s\S]{0,600}replace_file_atomically\(/,
    '原子写助手必须先写 staging 临时文件再原子换名，任何时刻落盘的都是完整内容',
  );
  assert.match(
    sessionsSource,
    // The window spans the hoisted `resolved_default_mode` (resolved before
    // the lock, per clear_mode_and_persist's deadlock rationale) plus its
    // rationale comment, then the lock that must still wrap the whole
    // 改内存→落盘→回滚 transaction.
    /pub fn set_multi_agent\([\s\S]{0,620}multi_agent_flags_io\.lock\(\)/,
    '「改内存→落盘→回滚」整个事务必须持有互斥，回滚不得覆盖并发新状态',
  );
  assert.match(
    sessionsSource,
    /ghost cleanup/,
    '启动加载必须对账剔除幽灵 id 并重写清单',
  );
  assert.match(
    poolSource,
    /set_multi_agent\(session_id, enabled\)[\s\S]{0,300}evict_locked\(session_id\)/,
    '开关持久化成功后必须回收旧引擎，下一轮按权威状态重建，不得保留旧资源策略',
  );
  assert.match(
    sessionsSource,
    /retention purge failed/,
    '保留策略清理必须同步更新 _multi_agent.json（防幽灵 id）',
  );
  const personasCommandSource = read('src-tauri', 'src', 'app', 'commands', 'personas.rs');
  assert.doesNotMatch(
    personasCommandSource,
    /sync_expert_rosters|SetFleetRoster|enroll_expert_roles|multiagent:roster_sync_failed/,
    '专家卡 CRUD 只修改唯一真身；下一次普通多智能体 turn 重新捕获快照，不取消在跑子代理也不写历史会话',
  );
});

// ── workflow 与主线持平：不禁用、不教学（2026-08-03 复审校正） ────────────────

test('workflow 保持主线原状：不禁用；提醒不教它；快照供 worktree 检出', () => {
  // 蜂群契约不提 workflow 的边界由 Rust 单测
  // swarm_contract_keeps_product_boundaries 在运行时钉死。
  const bridgeSource = read('src-tauri', 'src', 'features', 'assistant', 'platform', 'bridge.rs');
  assert.match(
    bridgeSource,
    /pub\(crate\) fn build_engine_config_for_multi_agent\(/,
    '多智能体配置只装名册',
  );
  assert.doesNotMatch(
    bridgeSource,
    /push\(WORKFLOW_TOOL_NAME/,
    '基础配置不得追加 workflow 禁令——全局禁用是对主线的能力回退',
  );
  assert.doesNotMatch(
    poolSource,
    /deny_workflow_tool_for_chat/,
    '聊天侧禁用漏斗不得追加 workflow',
  );
});

// ── spawn 判定与折叠豁免（P2-2） ─────────────────────────────────────────────

test('只有 spawn 型 agent 调用算一次委派；协调操作不算', () => {
  assert.ok(isExpertDelegationCall('agent', { prompt: '去调研' }));
  assert.ok(isExpertDelegationCall('agent', { action: 'start', items: [{ type: 'text', text: 'x' }] }));
  assert.ok(isExpertDelegationCall('agent', { message: 'x' }));
  assert.ok(!isExpertDelegationCall('agent', { action: 'wait', agent_id: 'agent_1' }), 'wait 不是委派');
  assert.ok(!isExpertDelegationCall('agent', { action: 'status' }), 'status 不是委派');
  assert.ok(!isExpertDelegationCall('agent', { action: 'cancel', agent_id: 'agent_1' }), 'cancel 不是委派');
  assert.ok(!isExpertDelegationCall('agent', {}), '无任务正文不算派工');
  assert.ok(!isExpertDelegationCall('web_search', { prompt: 'x' }), '其它工具不受影响');
  assert.ok(!isExpertDelegationCall('agent', { items: [] }), '空 items 不是有效派工');
});

test('items 任务正文与底座同源归一，专家卡不会显示空摘要', () => {
  assert.equal(
    expertDelegationText({ items: [
      { type: 'text', text: ' 调研市场规模 ' },
      { type: 'mention', name: 'brief', path: '/tmp/brief.md' },
    ] }),
    '调研市场规模\n[mention:brief](/tmp/brief.md)',
  );
  assert.equal(expertDelegationText({ prompt: ' 直接任务 ', items: [{ type: 'text', text: 'ignored' }] }), '直接任务');
});

test('spawn 型 agent 项不折进工具组；协调操作与普通工具照常归组', () => {
  const spawn = { id: 's1', type: 'tool', tool: { name: 'agent' }, legacyItem: { args: { prompt: '去调研' } } };
  const wait = { id: 'w1', type: 'tool', tool: { name: 'agent' }, legacyItem: { args: { action: 'wait', agent_id: 'a' } } };
  const search = { id: 'q1', type: 'tool', tool: { name: 'web_search', rawInput: {} } };
  const presented = presentConversationItems([spawn, wait, search]);
  assert.equal(presented.length, 2, 'spawn 独立成项，wait+search 折成一组');
  assert.equal(presented[0], spawn, '专家卡项原样保留在组外（历史加载不再被默认折叠藏起）');
  assert.equal(presented[1].type, 'tool_group');
  assert.deepEqual(presented[1].items.map(item => item.id), ['w1', 'q1']);

  // Codex ACP 的同名外部工具没有 legacyItem，不受豁免影响。
  const codexAgent = { id: 'c1', type: 'tool', tool: { name: 'agent', rawInput: { prompt: 'x' } } };
  const codexPresented = presentConversationItems([codexAgent]);
  assert.equal(codexPresented[0].type, 'tool_group');
});

test('开关 UI 挂在模型列表下方，经 interaction 桥调后端', () => {
  assert.match(settingsSource, /data-testid="multiagent-toggle"/, '模型选择器弹层里必须有开关行');
  assert.match(settingsSource, /bridge\.interaction\.setMultiAgentMode/, '开关走 interaction 桥');
  assert.match(
    interactionBridgeSource,
    /invoke\("set_multi_agent_mode", \{ sessionId: sid, enabled: !!enabled \}\)/,
    '桥逐字传 enabled',
  );
  assert.match(
    interactionBridgeSource,
    /multiAgentToggleInFlight\.has\(flightKey\)/,
    '桥必须按会话 in-flight 丢弃重复切换（全局布尔会让 A 在途时殃及 B 的开关）',
  );
  assert.match(
    interactionBridgeSource,
    /state\.pendingDraftMultiAgent = !!enabled;/,
    '草稿态开开关只寄存意图，不得物化会话（否则左侧列表凭空多一条空对话）',
  );
  assert.doesNotMatch(
    interactionBridgeSource.slice(
      interactionBridgeSource.indexOf('async function setMultiAgentMode'),
      interactionBridgeSource.indexOf('// plan-stuck'),
    ),
    /ensureSession\(/,
    '开关本身不允许创建会话（注释提及不算，禁止的是调用）',
  );
  const sessionsBridgeSource = read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
  assert.match(
    sessionsBridgeSource,
    // 1200 (was 900): the round-18 workspace merge interleaves the draft
    // workspace/roots/projectId cleanup between the toggle consume and the
    // backend call; the contract itself is unchanged — the staged intent is
    // read-then-cleared and lands on the materialized session id.
    /pendingMultiAgent = state\.pendingDraftMultiAgent === true;[\s\S]{0,1200}set_multi_agent_mode/,
    '寄存的开关意图在首条消息物化会话时落后端',
  );
  assert.match(
    sessionsBridgeSource,
    /function switchActiveTo\(id, opts\) \{\s*\/\/[^\n]*\n {4}state\.pendingDraftMultiAgent = false;/,
    '离开草稿时未消费的寄存意图必须作废',
  );
  assert.match(
    settingsSource,
    /disabled=\{multiAgentBusy \|\| busy\}/,
    '切换期间或当前回复生成中必须禁用开关按钮',
  );
  assert.match(i18nSource, /关闭会回收引擎，并取消仍在运行的子智能体/, '中文开关文案必须如实说明关闭会取消');
  assert.match(i18nSource, /turning it off recycles the engine and cancels any subagents still running/, '英文开关文案必须如实说明关闭会取消');
  assert.match(i18nSource, /オフにするとエンジンを解放し、実行中のサブエージェントをキャンセルします/, '日文开关文案必须如实说明关闭会取消（回収は中国語「回收」の直訳で不自然なため、解放で表現）');
  assert.doesNotMatch(
    i18nSource,
    /关闭不影响在跑的子智能体|turning it off never interrupts running subagents|オフにしても実行中のサブエージェントは中断されない/,
    '不得再保留与 ADR-0006 和实际回收行为相反的旧文案',
  );
  // Round-19 minor 11: the typed ALIGN_NO_WORKSPACE marker is mapped to copy
  // in BOTH lanes (the contract comments say callers map typed markers); the
  // alignNoWorkspace key must exist in all three locales.
  assert.equal(
    (i18nSource.match(/alignNoWorkspace:/g) || []).length, 3,
    'alignNoWorkspace 文案必须三语齐备（此前 ALIGN_NO_WORKSPACE 落到通用失败文案，与 acpClient 的契约注释相悖）',
  );
  // Round-32 minor 13: the count above is distribution-insensitive (a 2+1+0
  // split across locales passes) — slice each locale's uiKeychain section
  // and require the key in every one, the workspace_picker_wiring pattern.
  for (const locale of ['zh', 'en', 'ja']) {
    const localeSource = read('src', 'shared', 'i18n', `${locale}.js`);
    const start = localeSource.indexOf('uiKeychain: {');
    const section = localeSource.slice(start, localeSource.indexOf('},', start));
    assert.ok(
      section.includes('alignNoWorkspace:'),
      `${locale} 的 uiKeychain 必须携带 alignNoWorkspace（计数式断言对 2+1+0 分布不敏感）`,
    );
  }
  const alignLanesSource = [
    read('src', 'features', 'chat', 'ChatView.jsx'),
    read('src', 'features', 'codex', 'CodexAcpView.jsx'),
  ].join('\n');
  assert.match(
    alignLanesSource,
    /startsWith\('ALIGN_NO_WORKSPACE'\)/,
    '两条车道都必须映射 ALIGN_NO_WORKSPACE 而非只映射 ALIGN_BUSY',
  );
  assert.match(
    modeStateSource,
    /关闭停止注入并回收引擎，取消仍在后台运行的/,
    'Rust 状态注释必须与关闭时的取消级联一致',
  );
  assert.match(
    interactionBridgeSource,
    /previousMultiAgent[\s\S]{0,900}invoke\("set_multi_agent_mode"/,
    '点击必须乐观翻转（名册装配与引擎同步可能耗时，等返回才翻拨杆像点了没反应），失败回滚',
  );
  assert.match(
    interactionBridgeSource,
    /catch \(invokeError\) \{[\s\S]{0,300}runOnSession\(sid, function \(\) \{/,
    '开关失败的回滚与报错必须定向回触发会话——await 期间用户可能已切走（复核 P1）',
  );
  const transcriptsSource = read('src-tauri', 'src', 'features', 'multiagent', 'transcripts.rs');
  assert.match(
    transcriptsSource,
    /pub objective: Option<String>/,
    '清单必须携带任务目标：同角色多子智能体靠它区分（复核 P1）',
  );
  assert.match(
    transcriptsSource,
    /pub has_transcript: bool/,
    '清单以 worker ledger 为主表：排队/刚启动（无 transcript）的子智能体必须可见（复核 P1）',
  );
  assert.match(
    transcriptsSource,
    /pub parent_run_id: Option<String>/,
    '清单必须携带直接父代理，不能把多级代理全部伪装成同级成员',
  );
  assert.match(
    transcriptsSource,
    /pub spawn_depth: Option<u32>/,
    '清单必须保留底座派生深度，遗留记录允许未知',
  );
  assert.match(
    transcriptsSource,
    /pub struct SubagentTranscriptChunk[\s\S]{0,260}pub next_offset: u64[\s\S]{0,160}pub revision: String[\s\S]{0,120}pub reset: bool/,
    '详情轮询必须使用可复位的字节游标，不能每 1.5 秒整读完整 transcript',
  );
  const multiagentBridgeSource = read('src', 'platform', 'tauri', 'bridge', 'multiagent.js');
  assert.match(
    multiagentBridgeSource,
    /async function listSubagentTranscripts\(runId\) \{[\s\S]{0,400}catch \(err\) \{[\s\S]{0,200}return null;/,
    'listSubagentTranscripts 读取失败必须返回 null 而不是 []——界面要能区分「没有子智能体」和「读取失败」（复核 P2）',
  );
  const panelSource = read('src', 'features', 'multiagent', 'SubagentTranscriptPanel.jsx');
  assert.match(
    panelSource,
    /listReadFailed/,
    '面板必须展示读取失败态并保留上次有效清单，不能清空',
  );
  assert.match(
    panelSource,
    /const terminalWithoutTranscript =/,
    '子智能体在建 transcript 前失败时必须直接显示 ledger 错误，不能再发必败读取',
  );
  // The fallback still shows the ledger error, redacted through the shared
  // timelineDisplayError before display.
  assert.match(panelSource, /copy\.agentNoTranscript\(\r?\n[\s\S]*?timelineDisplayError\(agent\.error, \{ language \}\)/); // \r? for CRLF checkouts
  assert.match(panelSource, /const agentResolved = !!agent/);
  assert.match(panelSource, /const transcriptUnavailable = !!\(agent && agent\.has_transcript === false\)/);
  assert.match(
    panelSource,
    /subtitle \|\| presentation\.task \|\| entry\.agent_id/,
    '清单行优先展示专家身份副标题；无任务标题时展示任务目标，遗留行回退 agent_id',
  );
  // Cancelled/interrupted endings fold into failed=true at the ledger
  // projection, but they are not dispatch failures: the list dot must use
  // the neutral color (same contract as the overlay's statusPresentation and
  // the detail badge's stopped bucket), not the red failed dot.
  assert.match(
    panelSource,
    /isNeutralEndingStatus\(entry\.status\) \? '#9AA0A6'/,
    '清单行圆点必须把 cancelled/interrupted 画成中性灰，而不是 failed 红点',
  );
  assert.match(
    transcriptsSource,
    /fn read_header_agent_id/,
    '清单轮询只读表头行认身份，正文仅"成功完成判受阻"时整读一次（复核 P2）',
  );
  assert.match(
    transcriptsSource,
    /Result<Vec<SubagentTranscriptSummary>, String>/,
    'ledger 损坏/权限错误必须如实上抛——吞成空表会把故障伪装成"没有子智能体"（复核 P2）',
  );
  const fileIngestSource2 = read('src-tauri', 'src', 'features', 'files', 'file_ingest.rs');
  assert.doesNotMatch(
    fileIngestSource2,
    /cfg!\(target_os/,
    'OS 差异必须走 platform 适配层（架构守卫 rust_target_cfg_outside_adapter）',
  );
  const engineSource = read('src-tauri', 'src', 'features', 'assistant', 'engine.rs');
  assert.match(
    engineSource,
    /fn emit_turn_started\(/,
    'turn_started 与 admission 解耦：底座自启的续跑轮也要能宣告忙碌',
  );
  assert.match(
    engineSource,
    /transition\.newly_active[\s\S]{0,400}emit_turn_started\(app, session_id\)/,
    '无 admission 的续跑轮（子智能体完成后的父汇总轮）必须发 turn_started——否则界面空闲、停止缺席、再发消息撞"已有运行中轮次"（复核 P1）',
  );
  // Wave-2 拆分后 remote_control manager 拆成 manager/ 子目录(persistence/rpc/
  // transfer 等),统一校验点与封禁表可能分布在子模块,故拼接整个目录。
  const managerDir = path.join(here, '..', 'src-tauri', 'src', 'features', 'remote_control', 'manager');
  const managerSource = fs
    .readdirSync(managerDir)
    .filter((f) => f.endsWith('.rs'))
    .sort() // eslint-disable-line unicorn/require-array-sort-compare -- lexicographic string order is the assertion's expectation
    .map((f) => fs.readFileSync(path.join(managerDir, f), 'utf8'))
    .join('\n');
  assert.match(
    managerSource,
    /MULTI_AGENT_WEB_EXECUTION_DENYLIST/,
    'Web 只读必须由后端统一封禁执行入口——编辑重发/计划裁决/澄清提交都曾绕过（复核 P1）',
  );
  assert.match(
    managerSource,
    /validate_multi_agent_session_web_scope\(app, command, session_id\)/,
    '多智能体封禁必须挂在统一校验点，不散落各命令',
  );
  assert.match(
    chatViewSource,
    /editable=\{!busy && !isMultiAgentReadOnly && item\.id === lastUserId\}/,
    'Web 只读会话不得经"编辑最后一条"绕过发送',
  );
  assert.match(
    toolRenderersSource,
    /multiAgentWebReadOnly/,
    '计划裁决等执行型卡片操作在 Web 只读会话置灰（后端漏斗为权威）',
  );
  assert.match(
    toolRenderersSource,
    /webReadOnly && !item\.resolved/,
    '澄清卡在 Web 只读会话呈现为锁定说明，不留"能点但必败"的按钮（复核 P2）',
  );
  const sessionsBridgeSource2 = read('src', 'platform', 'tauri', 'bridge', 'sessions.js');
  const rollbackStart = sessionsBridgeSource2.indexOf('catch (toggleError)');
  const rollbackEnd = sessionsBridgeSource2.indexOf('await syncModeState();', rollbackStart);
  assert.ok(rollbackStart >= 0 && rollbackEnd > rollbackStart, '定位多智能体开关失败的物化回滚分支');
  const rollback = sessionsBridgeSource2.slice(rollbackStart, rollbackEnd);
  const cleanup = rollback.indexOf('await invoke("delete_session", { id: meta.id })');
  const navigationGuard = rollback.indexOf('if (navToken !== sessionSwitchRequestToken || state.activeSessionId !== meta.id) return null;');
  const reenterDraft = rollback.indexOf('enterDraft();');
  const preserveIntent = rollback.indexOf('state.pendingDraftMultiAgent = true;');
  assert.ok(cleanup >= 0 && navigationGuard > cleanup && reenterDraft > navigationGuard && preserveIntent > reenterDraft,
    '必须先清理物化会话、确认没有真实导航，再回到同一草稿并保留多智能体意图');
  assert.match(
    rollback.slice(preserveIntent),
    /return null;/,
    '草稿开关落盘失败必须中止物化并保留意图——首条消息不得静默退化成普通对话（复核 P1）',
  );
  const chatBridgeSource2 = read('src', 'platform', 'tauri', 'bridge', 'chat.js');
  const materializationStart = chatBridgeSource2.indexOf('const materialized = await ensureSession(draftOwner);');
  const materializationEnd = chatBridgeSource2.indexOf('const sid = state.activeSessionId;', materializationStart);
  assert.ok(materializationStart >= 0 && materializationEnd > materializationStart, '定位首条消息的物化及恢复分支');
  const materialization = chatBridgeSource2.slice(materializationStart, materializationEnd);
  assert.match(
    materialization,
    /const restoredBody = stripMentionBlockForComposerRestore\(text\);\s*\n\s*if \(!restoredBody\) return "restored";\s*\n\s*return restoreTaskDraft\(restoredBody, draftOwner\) \? "restored" : false;/,
    '物化中止必须按原草稿或已创建会话恢复、剥离会话引用注入块，返回 restored 阻止调用方二次恢复（issue #406）。round-18 MAJOR-1：纯引用消息同样返回 restored——中止语义未变（草稿仍存活），调用方按该判定清除临时的草稿→会话映射，chips 留在草稿；abandonToOwnSession 保留 false（其映射是真实物化）',
    // The strip gate must come from the shared helper (round-8 minor 10),
    // not a per-lane copy.
  );
  assert.doesNotMatch(materialization, /prefillComposer\(/, '物化中止不得绕过归属校验直接向当前输入框追加');
  const personasBridgeSource = read('src', 'platform', 'tauri', 'bridge', 'personas.js');
  assert.doesNotMatch(
    personasBridgeSource,
    /multiagent:roster_sync_failed/,
    '专家卡 CRUD 不再逐会话刷新名册，前端不得保留已退役的失败事件与专用文案桥接',
  );
  const tauriBridgeSource = read('src', 'platform', 'tauri', 'bridge.js');
  assert.match(
    tauriBridgeSource,
    /multiAgent: st\.multi_agent === undefined\s*\n\s*\? !!\(state\.modeState && state\.modeState\.multiAgent\)\s*\n\s*: !!st\.multi_agent/,
    'modeState 权威写回收敛点（applyAuthoritativeModeState）必须带 multiAgent；模式事件负载不携带该字段时保留当前值（不得冲掉开关状态）',
  );
});

test('transcripts 命令仅读取会话私有的 CodeWhale 状态根', () => {
  assert.match(commandSource, /fn subagent_state_root\([\s\S]{0,100}pool: &EnginePool/);
  assert.match(
    commandSource,
    /fn subagent_state_root\([\s\S]{0,500}!pool\.multi_agent_mode_available\(session_id\)[\s\S]{0,220}pool\.session_state_root\(session_id\)/,
    'Work 与 Code 都必须从会话 ledger 读取，不得把项目目录当成 transcript 根',
  );
  assert.doesNotMatch(commandSource, /resolve_workflow_approval/, '审批命令已退役');
});

test('模型起名：任务说明第一行「」提取为子智能体显示名', () => {
  assert.deepEqual(
    splitSubagentTitle('「调研专家-AI新闻」检索过去24小时的AI要闻'),
    { name: '调研专家-AI新闻', rest: '检索过去24小时的AI要闻' },
  );
  assert.equal(splitSubagentTitle('没有起名的普通任务说明').name, null);
  assert.equal(splitSubagentTitle('「」空名不算').name, null);
  assert.equal(
    splitSubagentTitle('「这个名字实在太长了超过二十四个字符的上限所以不算数」正文').name,
    null,
    '超长不当名字，防整段说明被吞进标题',
  );
});

test('子智能体名称投影：任务标题为主、专家身份为副，旧记录及裸派逐级兜底', () => {
  const roleCards = {
    scout: '调研专家', manager: '规划专家', builder: '执行专家', reviewer: '审查专家', general: '通用执行者',
  };
  const personas = [{ id: 'market', name: '市场分析师', dept: 'market' }];
  const present = (input) => resolveSubagentPresentation({
    personas, roleCards, agentId: 'agent_12345678', ...input,
  });

  assert.equal(
    present({ role: 'exp-market', sessionName: 'ignored-model-name' }).name,
    '市场分析师',
    '没有任务标题的专家仍以真名兜底，且忽略机器 session name',
  );
  const namedExpert = present({
    role: 'exp-market',
    sessionName: 'reviewer-behavior',
    objective: '「评审-行为链路」追查完整调用链',
    ordinal: { seq: 3, count: 5 },
  });
  assert.equal(namedExpert.name, '评审-行为链路', '任务标题是同专家多实例的主标题');
  assert.equal(namedExpert.subtitle, '市场分析师', '专家池真名作为稳定身份副标题');
  assert.equal(namedExpert.task, '追查完整调用链');
  assert.equal(namedExpert.explicitName, '评审-行为链路');
  assert.doesNotMatch(namedExpert.name, /③/, '有明确任务标题时不再追加同角色序号');
  const legacyExpert = present({
    role: 'exp-market',
    sessionName: 'reviewer-behavior',
    objective: '追查完整调用链',
    ordinal: { seq: 3, count: 5 },
  });
  assert.equal(legacyExpert.name, '市场分析师 ③', '无任务标题的旧记录保留专家序号回退');
  assert.equal(legacyExpert.subtitle, null);
  assert.equal(
    present({ sessionName: 'research-ai-news', objective: '「提示词名称」任务' }).name,
    '提示词名称',
    '任务首行的界面名优先于机器 name/session_name',
  );
  assert.equal(
    present({ sessionName: 'agent_12345678', objective: '「资料核验员」任务' }).name,
    '资料核验员',
    '底座用 agent_id 回填的 session_name 是占位值，继续使用任务标题',
  );
  assert.equal(
    present({ agentType: 'explore', objective: '普通调研任务' }).name,
    '普通调研任务',
    '普通对话没起名时从模型写出的任务目标提炼名称',
  );
  assert.equal(present({ agentType: 'implementer', objective: '' }).name, '执行专家');
  assert.equal(present({ agentType: 'verifier', objective: '' }).name, '审查专家');
});

test('子智能体任务名提炼：优先结构化目标、清理标签并按字符安全截断', () => {
  assert.equal(
    subagentObjectiveName('SCOPE: 背景\nQUESTION: 深挖两个 AI 安全事件的完整时间线'),
    '深挖两个 AI 安全事件…',
  );
  assert.equal(subagentObjectiveName('  - TASK: 核查桥接字段  '), '核查桥接字段');
  assert.equal(
    subagentObjectiveName('请检查这是一个非常非常长而且需要被压缩展示的子智能体任务名称', 12),
    '检查这是一个非常非常长而…',
  );
  assert.equal(
    subagentObjectiveName('请向用户发送一句问候：“你好”。直接回复即可'),
    '向用户发送一句问候',
    '模型漏写界面名时，任务兜底也必须使用短名称',
  );
});

test('底座内置 role 别名映射成可读角色，不冒充自定义专家', () => {
  assert.equal(resolveSubagentIdentity('explorer', [], 'agent_a').roleKey, 'scout');
  assert.equal(resolveSubagentIdentity('verifier', [], 'agent_b').roleKey, 'reviewer');
  assert.equal(resolveSubagentIdentity('builder', [], 'agent_c').roleKey, 'builder');
});

test('同角色多实例：头像按实例散列，名字按登记序编号', () => {
  const list = [
    { agent_id: 'agent_aaaaaaa1', role: 'scout' },
    { agent_id: 'agent_aaaaaaa2', role: 'scout' },
    { agent_id: 'agent_aaaaaaa3', role: 'scout' },
    { agent_id: 'agent_bbbbbbb1', role: 'builder' },
  ];
  const ordinals = subagentRoleOrdinals(list);
  assert.equal(subagentOrdinalLabel(ordinals.get('agent_aaaaaaa1')), ' ①');
  assert.equal(subagentOrdinalLabel(ordinals.get('agent_aaaaaaa3')), ' ③');
  assert.equal(subagentOrdinalLabel(ordinals.get('agent_bbbbbbb1')), '', '同角色单实例不加序号');
  const first = resolveSubagentIdentity('scout', [], 'agent_aaaaaaa1');
  const second = resolveSubagentIdentity('scout', [], 'agent_aaaaaaa2');
  assert.notEqual(first.avatarKey, second.avatarKey, '同角色多实例头像必须按实例散列（四个同貌无法区分，真机点名）');
  assert.equal(
    resolveSubagentIdentity('scout', []).avatarKey,
    'wf-role-scout',
    '没有实例 id（如 spawn 尚未返回）时回退角色头像',
  );
});

test('无 role 的普通 agent 按 agent_type 分组编号', () => {
  const list = [
    { agent_id: 'agent_aaaaaaa1', agent_type: 'explore' },
    { agent_id: 'agent_aaaaaaa2', agent_type: 'explore' },
    { agent_id: 'agent_bbbbbbb1', agent_type: 'implementer' },
  ];
  const ordinals = subagentRoleOrdinals(list);
  assert.equal(subagentOrdinalLabel(ordinals.get('agent_aaaaaaa1')), ' ①');
  assert.equal(subagentOrdinalLabel(ordinals.get('agent_aaaaaaa2')), ' ②');
  assert.equal(subagentOrdinalLabel(ordinals.get('agent_bbbbbbb1')), '');
});

test('多级代理树：默认只列直属根，按父节点逐级展开并保留孤儿记录', () => {
  const list = [
    { agent_id: 'agent_root_a', parent_run_id: null, spawn_depth: 1 },
    { agent_id: 'agent_child_a', parent_run_id: 'agent_root_a', spawn_depth: 2 },
    { agent_id: 'agent_grandchild_a', parent_run_id: 'agent_child_a', spawn_depth: 3 },
    { agent_id: 'agent_root_b', parent_run_id: null, spawn_depth: 1 },
    { agent_id: 'agent_orphan', parent_run_id: 'agent_evicted', spawn_depth: 3 },
  ];
  const ids = rows => rows.map(row => row.entry.agent_id);

  const collapsed = visibleSubagentTreeRows(list, new Set());
  assert.deepEqual(ids(collapsed), ['agent_root_a', 'agent_root_b', 'agent_orphan']);
  assert.equal(collapsed[0].childCount, 1);

  const firstLevel = visibleSubagentTreeRows(list, new Set(['agent_root_a']));
  assert.deepEqual(ids(firstLevel), ['agent_root_a', 'agent_child_a', 'agent_root_b', 'agent_orphan']);
  assert.equal(firstLevel[1].depth, 1);

  const secondLevel = visibleSubagentTreeRows(
    list,
    new Set(['agent_root_a', 'agent_child_a']),
  );
  assert.deepEqual(
    ids(secondLevel),
    ['agent_root_a', 'agent_child_a', 'agent_grandchild_a', 'agent_root_b', 'agent_orphan'],
  );
  assert.equal(secondLevel[2].depth, 2);
  assert.deepEqual(
    subagentAncestorIds(list, 'agent_grandchild_a'),
    ['agent_root_a', 'agent_child_a'],
  );
});

// ── 行内专家卡（消息流内的委派可视化） ───────────────────────────────────────

test('agent 工具调用渲染成行内专家卡，点击打开只读面板', () => {
  assert.match(
    timelineSource,
    /if \(isOperationItemType\(item\.type\)\)/,
    '独立 agent 工具项不得被共享时间线丢弃',
  );
  assert.match(
    timelineSource,
    /function ToolItem[\s\S]*?const custom = renderToolItem && renderToolItem\(item\)/,
    '独立工具项与工具组必须共用产品级工具渲染器',
  );
  // Swarm rework: spawn-type delegations no longer render the expert card
  // banner directly; they go through the aggregated count row
  // (AgentSpawnCountRow). Coordination operations (status/wait/cancel) still
  // use the expert card's quiet row.
  assert.match(
    toolRenderersSource,
    /const delegation = isExpertDelegationCall\(item\.name, item\.args\);\s*if \(delegation\) \{[\s\S]{0,900}return \(\s*<AgentSpawnCountRow/,
    'spawn-type delegations render the aggregated count row behind the capability gate (Web without a multiAgent bridge falls back to the generic tool card)',
  );
  assert.match(
    toolRenderersSource,
    /if \(hidden\) return null;/,
    'non-first spawns of one aggregated sequence do not repeat the text row (the count increments in place)',
  );
  assert.match(
    toolRenderersSource,
    /return <ExpertAgentCard item=\{item\} t=\{t\} \/>;/,
    'status/wait/cancel coordination operations still use the expert card quiet single row, never posing as a new delegation',
  );
  assert.match(
    toolRenderersSource,
    /const EXPERT_CARD_ENABLED = can\('multiAgent'\)/,
    '门禁是模块级常量，一次构建内恒定（Hook 数量稳定）',
  );
  assert.match(
    toolRenderersSource,
    /pinvou:open-subagent/,
    '点击计数行经 DOM 事件通知 ChatView 打开面板',
  );
});

test('ChatView 监听打开事件并为工作会话挂载只读面板，旧运行条带已退役', () => {
  assert.match(chatViewSource, /pinvou:open-subagent/);
  // 面板已懒加载:ChatView 挂 Lazy 包装 + 打开事件预取,实体在 SubagentTranscriptPanel.jsx
  assert.match(chatViewSource, /<LazySubagentTranscriptPanel/);
  assert.match(chatViewSource, /import\('..\/multiagent\/SubagentTranscriptPanel\.jsx'\)/);
  assert.match(chatViewSource, /captureConversationScrollPosition\(/);
  assert.match(chatViewSource, /restoreConversationScrollPosition\(/);
  assert.match(
    chatViewSource,
    /selectionRequestId: \(current\?\.selectionRequestId \|\| 0\) \+ 1/,
    '重复点击同一代理卡也必须产生新的详情选择请求',
  );
  assert.match(
    panelSource,
    /\[sessionId, initialAgentId, selectionRequestId\]/,
    '详情返回列表后，相同 agentId 的新请求仍必须重新选中',
  );
  assert.doesNotMatch(chatViewSource, /MultiAgentRunStrip/, '阶段条/确认卡随台账退役');
});

test('子智能体侧栏开合后保持聊天阅读位置', () => {
  const browsing = { scrollHeight: 1000, scrollTop: 650, clientHeight: 250 };
  const browsingSnapshot = captureConversationScrollPosition(browsing, false);
  assert.deepEqual(browsingSnapshot, { stickToBottom: false, bottomGap: 100 });
  browsing.scrollHeight = 1400;
  assert.equal(restoreConversationScrollPosition(browsing, browsingSnapshot), 1050);

  const following = { scrollHeight: 1000, scrollTop: 750, clientHeight: 250 };
  const followingSnapshot = captureConversationScrollPosition(following, true);
  following.scrollHeight = 1400;
  assert.equal(restoreConversationScrollPosition(following, followingSnapshot), 1150);
});

// ── 只读面板（列表 → 详情） ─────────────────────────────────────────────────

test('面板是只读执行记录：列表→详情两级，复用共享对话时间线', () => {
  assert.match(panelSource, /<ConversationTimeline/, '必须复用共享对话时间线组件');
  assert.match(panelSource, /projectSubagentTranscript\(\{/);
  assert.match(panelSource, /startSubagentTranscriptPolling\(\{[\s\S]*agentResolved,[\s\S]*agentDone,/);
  assert.match(panelSource, /accept: isTranscriptChunk/);
  assert.match(panelSource, /transcriptCursorRef\.current/);
  assert.match(panelSource, /mergeTranscriptMessages\(current, chunk\)/);
  assert.match(panelSource, /windowSubagentTranscript\(projected, visibleTranscriptItems\)/);
  assert.match(panelSource, /copy\.showEarlierTranscript/);
  assert.match(
    panelSource,
    /active: \(list\) => !Array\.isArray\(list\)\s*\|\|\s*!list\.every\(isSettledEntry\)/,
    '清单全部终态后必须停止定时轮询；孤儿行（无 status 的未完成历史记录）不得钉住 2s 轮询',
  );
  assert.match(panelSource, /pinvou:subagent-update/, '新子智能体实时事件必须能唤醒终态清单');
  assert.match(panelSource, /listSubagentTranscripts\(sessionId\)/, '列表来自底座落盘投影');
  assert.match(panelSource, /setSelectedAgentId\(null\)/, '详情可返回列表');
  assert.match(panelSource, /visibleSubagentTreeRows/, '多级代理清单必须按父子树折叠展示');
  assert.match(panelSource, /copy\.childAgentCount/, '有下级的代理必须显示数量提示');
  assert.match(panelSource, /copy\.agentsEmpty/, '空列表有说明');
  assert.match(panelSource, /copy\.blockedTag/, '受阻标注保留（仅展示提示）');
  assert.doesNotMatch(panelSource, /fixed inset-y-0/, '面板是 flex 内嵌列，不是浮层抽屉');
  assert.doesNotMatch(panelSource, /<textarea|<input/, '只读执行记录不是第二个聊天入口');
});

// ── transcript 适配层（纯函数） ─────────────────────────────────────────────

test('transcript 适配：tool_result 载体不开新轮，结果按 id 回填', () => {
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '调研任务' }] },
      {
        role: 'assistant',
        content: [
          { type: 'thinking', thinking: '先搜索' },
          { type: 'text', text: '我来查一下。' },
          { type: 'tool_use', id: 'tu-1', name: 'web_search', input: { query: 'x' } },
        ],
      },
      {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'tu-1', content: '搜索结果' }],
      },
      { role: 'assistant', content: [{ type: 'text', text: '结论如下。' }] },
    ],
    agent: { agentId: 'a1', role: 'scout', done: true, failed: false, error: null },
  });
  assert.equal(turns.length, 1, '一个子智能体 = 一个 turn，tool_result 载体不得切轮');
  const turn = turns[0];
  assert.equal(turn.userText, '调研任务');
  assert.equal(turn.status, 'Completed');
  assert.ok(turn.lifecycleKnown);

  const reasoning = turn.items.find((item) => item.type === 'reasoning');
  assert.equal(reasoning.text, '先搜索', 'thinking 字段必须改名为 text');
  const tool = turn.items.find((item) => item.type === 'tool');
  assert.equal(tool.tool.rawOutput, '搜索结果', '结果按 tool_use_id 回填');
  assert.equal(tool.status, 'completed');
  assert.equal(turn.operationCount, 1);
  assert.ok(
    turn.presentation.some((item) => item.type === 'tool_group'),
    '工具条目要折成 tool_group 紧凑组',
  );
});

test('transcript 适配：内部运行时信封不得渲染为任务指令气泡', () => {
  const envelopeText = [
    '<codewhale:runtime_event kind="subagent_completion" visibility="internal">',
    'This is an internal runtime event, not user input.',
    'panel child completion summary',
    '<codewhale:subagent.done>{"agent_id":"agent_1a2b3c4d","status":"completed"}</codewhale:subagent.done>',
    '</codewhale:runtime_event>',
  ].join('\n');
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '真实任务指令' }] },
      { role: 'user', content: [
        { type: 'text', text: envelopeText },
        { type: 'text', text: '<turn_meta>\nInput provenance: subagent_handoff (non-authoritative)\n</turn_meta>' },
      ] },
      { role: 'assistant', content: [{ type: 'text', text: '继续执行' }] },
      { role: 'user', content: [
        { type: 'text', text: '<turn_meta>\nInput provenance: shell_completion (non-authoritative)\n</turn_meta>' },
      ] },
    ],
    agent: { agentId: 'a3', role: 'builder', done: true, failed: false, error: null },
  });
  assert.equal(turns.length, 1, '内部信封不得切出假轮次');
  assert.equal(turns[0].userText, '真实任务指令', '仅真实任务指令进入 userText');
  assert.ok(!JSON.stringify(turns[0]).includes('child completion summary'), '信封正文不得上屏');
  assert.ok(!JSON.stringify(turns[0]).includes('codewhale:runtime_event'), '信封 XML 不得进入展示');
  assert.ok(!JSON.stringify(turns[0]).includes('shell_completion'), '仅-provenance 形态同样不上屏');
});

test('transcript 适配：CodeWhale 压缩检查点不得拼进任务正文', () => {
  // 被压缩过的子智能体 transcript 里，摘要以 role=user 提交进历史（带出处戳的
  // 载体）；与内部运行时信封走同一判定（internal-message.mjs），不是任务指令。
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '真实任务指令' }] },
      { role: 'user', content: [
        { type: 'text', text: 'Another language model started to solve this problem and produced a summary of its thinking process.\n\n## Task\ncompaction summary body' },
        { type: 'text', text: '<!-- codewhale.compaction-checkpoint.v1 -->' },
      ] },
      { role: 'assistant', content: [{ type: 'text', text: '继续执行' }] },
    ],
    agent: { agentId: 'a4', role: 'builder', done: true, failed: false, error: null },
  });
  assert.equal(turns.length, 1, '检查点不得切出假轮次');
  assert.equal(turns[0].userText, '真实任务指令', '摘要不得拼进任务正文');
  assert.ok(!JSON.stringify(turns[0]).includes('compaction summary body'), '摘要正文不得上屏');
});

// Same model-service classifier as main chat: load the classic script
// so the projection's globalThis probe finds it.
vm.runInThisContext(
  read('src', 'shared', 'model-service-errors.js'),
  { filename: 'model-service-errors.js' },
);

test('transcript adaptation: model-service failure rebuilds the friendly card and redacts the raw body', () => {
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '调研任务' }] },
      { role: 'assistant', content: [{ type: 'text', text: '我来查一下。' }] },
    ],
    agent: {
      agentId: 'agent_1a2b3c4d',
      role: 'scout',
      done: true,
      failed: true,
      error: 'SSE stream request failed: HTTP 402 {"error":{"message":"Insufficient Balance","api_key":"sk-secret123"}}',
    },
    options: {
      language: 'zh-Hans',
      modelServiceState: {
        currentSessionModelId: 'm1',
        savedModels: [{ id: 'm1', provider: 'deepseek' }],
      },
    },
  });
  const turn = turns[0];
  assert.equal(turn.status, 'Failed');
  assert.ok(turn.userError, 'a gate-taken-over model service failure must rebuild the userError card');
  assert.equal(turn.userError.kind, 'billing');
  assert.doesNotMatch(turn.error, /sk-secret123/, 'the red-text fallback must be redacted before display');
  assert.doesNotMatch(turn.userError.technicalDetail || '', /sk-secret123/);
  assert.match(turn.userError.title, /DeepSeek/, 'the provider label must be derived from bridge state');
});

test('transcript adaptation: local tool errors get no friendly card, raw text redacted as fallback', () => {
  const { turns } = projectSubagentTranscript({
    messages: [{ role: 'user', content: [{ type: 'text', text: '跑本地脚本' }] }],
    agent: {
      agentId: 'agent_1a2b3c4d',
      done: true,
      failed: true,
      error: 'permission denied while reading local file /etc/hosts',
    },
    options: { language: 'en' },
  });
  const turn = turns[0];
  assert.equal(turn.userError, null, 'non-model-service errors must not be hijacked into a model service card');
  assert.ok(turn.error && turn.error.includes('permission denied'), 'the raw text is kept as the red-text fallback');
});

test('transcript adaptation: friendly card copy follows the UI language', () => {
  const { turns } = projectSubagentTranscript({
    messages: [],
    agent: {
      agentId: 'agent_1a2b3c4d',
      done: true,
      failed: true,
      error: 'SSE stream request failed: HTTP 429 rate limit exceeded',
    },
    options: { language: 'en' },
  });
  assert.equal(turns[0].userError.kind, 'rate_limit');
  assert.doesNotMatch(turns[0].userError.title, /[\u4e00-\u9fff]/, 'the en interface must not leak a Chinese title');
});

test('transcript 适配：文件工具归 file_change，终态后不留转圈条目', () => {
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '写报告' }] },
      {
        role: 'assistant',
        content: [
          { type: 'tool_use', id: 'tu-1', name: 'edit', input: { path: 'report.md' } },
          { type: 'tool_use', id: 'tu-2', name: 'bash', input: { command: 'ls' } },
        ],
      },
    ],
    agent: { agentId: 'a2', role: 'builder', done: true, failed: true, error: 'boom' },
  });
  const [turn] = turns;
  const file = turn.items.find((item) => item.type === 'file_change');
  assert.equal(file.tool.locations[0].path, 'report.md');
  const command = turn.items.find((item) => item.type === 'command_execution');
  assert.equal(command.tool.kind, 'execute');
  assert.ok(
    turn.items.every((item) => item.status !== 'in_progress'),
    'agent 已终态时不能留下永远转圈的工具条目',
  );
  assert.equal(turn.status, 'Failed');
  assert.equal(turn.error, 'boom');
});

test('transcript 适配：cancelled 终态不再渲染成红色失败（与运行中代理浮层语义一致）', () => {
  // The ledger folds every non-completed ending into failed=true, but the
  // status token still distinguishes an operator cancellation; the panel must
  // not contradict the overlay's neutral "cancelled" presentation.
  const cancelled = projectSubagentTranscript({
    messages: [{ role: 'user', content: [{ type: 'text', text: '调研' }] }],
    agent: { agentId: 'a3', role: 'scout', done: true, failed: true, status: 'cancelled' },
  }).turns[0];
  assert.equal(cancelled.status, 'Cancelled');
  assert.notEqual(cancelled.status, 'Failed');
  const interrupted = projectSubagentTranscript({
    messages: [],
    agent: { agentId: 'a4', done: true, failed: true, status: 'INTERRUPTED' },
  }).turns[0];
  assert.equal(interrupted.status, 'Interrupted', 'the token comparison is case-insensitive');
});

test('transcript 适配：v0.9.5 canonical File write/edit/patch 归 file_change，read 不算', () => {
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '写文件' }] },
      {
        role: 'assistant',
        content: [
          { type: 'tool_use', id: 'tu-1', name: 'File', input: { action: 'write', path: 'notes/a.md' } },
          { type: 'tool_use', id: 'tu-2', name: 'File', input: { action: 'read', path: 'notes/a.md' } },
          { type: 'tool_use', id: 'tu-3', name: 'Bash', input: { command: 'ls' } },
          {
            type: 'tool_use', id: 'tu-4', name: 'File', input: {
              action: 'patch',
              patch: '*** Update File: notes/a.md\n*** Add File: notes/b.md',
            },
          },
        ],
      },
    ],
    agent: { agentId: 'a3', role: 'builder', done: true, failed: false },
  });
  const [turn] = turns;
  const writes = turn.items.filter((item) => item.type === 'file_change');
  assert.equal(writes.length, 2, 'File write/patch 归 file_change，read 不算');
  assert.equal(writes[0].tool.locations[0].path, 'notes/a.md');
  assert.deepEqual(
    writes[1].tool.locations.map(location => location.path),
    ['notes/a.md', 'notes/b.md'],
  );
  const command = turn.items.find((item) => item.type === 'command_execution');
  assert.equal(command.tool.kind, 'execute');
  assert.equal(command.tool.name, 'Bash');
});

test('transcript 适配：坏消息跳过不炸，+N -M 从 unified diff 数出', () => {
  const { turns } = projectSubagentTranscript({
    messages: [null, 'garbage', { role: 'assistant' }, { role: 'assistant', content: [{ type: 'text', text: 'ok' }] }],
    agent: null,
  });
  assert.equal(turns[0].items.length, 1);
  assert.equal(turns[0].status, 'running', '没有摘要时按进行中展示');

  assert.deepEqual(
    fileChangeStat('@@ -1,3 +1,4 @@\n-old\n+new\n+more\n context\nReplaced 1 occurrence in report.md'),
    { added: 2, removed: 1 },
  );
  assert.equal(fileChangeStat('Wrote 10 bytes'), null, '没有 diff 就不硬凑统计');
  assert.equal(fileChangeStat(null), null);
});

test('长 transcript 只渲染末尾窗口，向前展开不丢完整统计', () => {
  const items = [
    { id: 'm1', type: 'agent_message', text: 'one' },
    { id: 'm2', type: 'agent_message', text: 'two' },
    { id: 't1', type: 'tool', status: 'completed', tool: { name: 'a' } },
    { id: 't2', type: 'tool', status: 'completed', tool: { name: 'b' } },
    { id: 'm3', type: 'agent_message', text: 'three' },
  ];
  const projection = {
    turns: [{ id: 'agent_a', items, presentation: items, operationCount: 2 }],
  };
  const windowed = windowSubagentTranscript(projection, 3);
  assert.equal(windowed.hiddenCount, 2);
  assert.deepEqual(windowed.view.turns[0].items.map(item => item.id), ['t1', 't2', 'm3']);
  assert.equal(windowed.view.turns[0].presentation[0].type, 'tool_group');
  assert.equal(windowed.view.turns[0].presentation[0].items.length, 2);
  assert.equal(windowed.view.turns[0].operationCount, 2, '页脚统计仍基于完整记录');

  const complete = windowSubagentTranscript(projection, 10);
  assert.equal(complete.hiddenCount, 0);
  assert.equal(complete.view, projection, '无需窗口时复用原投影');
});

test('身份解析：内置角色稳定名片，exp-* 映射真卡，无匹配原样展示', () => {
  assert.deepEqual(resolveSubagentIdentity(null, []), {
    kind: 'builtin', roleKey: 'general', avatarKey: 'wf-role-general',
  });
  assert.equal(resolveSubagentIdentity('scout', []).roleKey, 'scout');
  assert.equal(resolveSubagentIdentity('scout', []).avatarKey, 'wf-role-scout');

  const personas = [{ id: 'user-市场-1a2b', name: '市场分析师', dept: 'market' }];
  // '市'、'场' 各折成一个 '-'：user-市场-1a2b → user----1a2b（与 Rust roster 同规则）
  const expert = resolveSubagentIdentity('exp-user----1a2b', personas);
  assert.equal(expert.kind, 'expert', 'slug 折叠规则与 Rust roster 一致才能对上');
  assert.equal(expert.personaName, '市场分析师');
  assert.equal(expert.avatarKey, 'user-市场-1a2b', '专家头像用真卡 id');

  const unknown = resolveSubagentIdentity('exp-deleted-card', personas);
  assert.equal(unknown.kind, 'custom', '专家卡被删后原样展示、不冒充');
  assert.equal(unknown.avatarKey, 'wf-role-exp-deleted-card');
  assert.equal(resolveSubagentIdentity('wizard', []).name, 'wizard');
});

// ── 轮询（沿用既有回归；落盘/实时合并已收敛到 Rust transcripts::list） ─────────

test('增量 transcript chunk 追加新消息，reset 时替换旧消息', () => {
  const first = { messages: [{ id: 1 }], next_offset: 10, revision: 'r1', reset: false };
  assert.equal(isTranscriptChunk(first), true);
  assert.equal(isTranscriptChunk([{ id: 1 }]), false, '旧的整表数组不再是详情协议');
  assert.equal(isTranscriptChunk({ ...first, next_offset: -1 }), false);

  assert.deepEqual(mergeTranscriptMessages(null, first), [{ id: 1 }]);
  const current = [{ id: 1 }];
  const unchanged = mergeTranscriptMessages(
    current,
    { messages: [], next_offset: 10, revision: 'r1', reset: false },
  );
  assert.equal(unchanged, current, '没有新增消息时复用引用，避免无意义重渲染');
  assert.deepEqual(
    mergeTranscriptMessages(current, { messages: [{ id: 2 }], next_offset: 20, revision: 'r2', reset: false }),
    [{ id: 1 }, { id: 2 }],
  );
  assert.deepEqual(
    mergeTranscriptMessages(current, { messages: [{ id: 9 }], next_offset: 8, revision: 'r9', reset: true }),
    [{ id: 9 }],
    '文件被截断/替换后必须清掉旧投影',
  );
});

test('transcript 运行中串行轮询，停止后取消 timer；终态只做最后一次读取', async () => {
  const reads = [];
  let resolveRead;
  const pendingRead = new Promise((resolve) => { resolveRead = resolve; });
  const timers = [];
  const stop = startTranscriptPolling({
    read: () => { reads.push(Date.now()); return pendingRead; },
    onMessages: () => {},
    active: true,
    intervalMs: 5,
    schedule: (callback) => { timers.push(callback); return timers.length; },
    cancel: () => { timers.length = 0; },
  });
  assert.equal(reads.length, 1, '启动即读一次');
  assert.equal(timers.length, 0, '上一次未完成不排下一次');
  resolveRead([]);
  await pendingRead;
  await Promise.resolve();
  assert.equal(timers.length, 1, '完成后才排下一次');
  stop();
  assert.equal(timers.length, 0, '停止后取消 timer');

  const finalReads = [];
  startTranscriptPolling({
    read: async () => { finalReads.push(1); return []; },
    onMessages: () => {},
    active: false,
    schedule: () => { throw new Error('终态不得再排 timer'); },
    cancel: () => {},
  });
  await Promise.resolve();
  assert.equal(finalReads.length, 1, '终态只做最后一次读取');

  let dynamicSchedules = 0;
  startTranscriptPolling({
    read: async () => [{ agent_id: 'agent_done', done: true }],
    onMessages: () => {},
    active: (list) => !Array.isArray(list) || list.some((entry) => !entry.done),
    schedule: () => { dynamicSchedules += 1; return dynamicSchedules; },
    cancel: () => {},
  });
  await Promise.resolve();
  await Promise.resolve();
  assert.equal(dynamicSchedules, 0, '全部子智能体终态后停止列表轮询');
});

test('详情清单未解析或终态无 transcript 时不发起读取', async () => {
  const cases = [
    {
      name: '清单尚未解析',
      agentResolved: false,
      transcriptUnavailable: false,
      agentDone: false,
    },
    {
      name: '终态且无 transcript',
      agentResolved: true,
      transcriptUnavailable: true,
      agentDone: true,
    },
  ];

  for (const testCase of cases) {
    let reads = 0;
    const stop = startSubagentTranscriptPolling({
      bridgeAvailable: true,
      selectedAgentId: 'agent_12345678',
      agentResolved: testCase.agentResolved,
      transcriptUnavailable: testCase.transcriptUnavailable,
      agentDone: testCase.agentDone,
      read: async () => {
        reads += 1;
        return { messages: [], next_offset: 0, revision: 'r1', reset: false };
      },
      accept: isTranscriptChunk,
      onMessages: () => {},
      schedule: () => { throw new Error(`${testCase.name} 不得安排详情轮询`); },
      cancel: () => {},
    });
    await Promise.resolve();
    assert.equal(stop, undefined, `${testCase.name} 不应启动详情轮询`);
    assert.equal(reads, 0, `${testCase.name} 的详情读取次数必须为 0`);
  }
});
// ── modeState 竞态回归：陈旧读取不得覆盖权威改写（审计意见）────────
// 装载 interaction 桥的 runtime 快照，用可控 invoke 精确编排异步返回顺序。
// 场景：syncModeState 先发起 get_mode_state（将返回旧值），toggle 先落盘
// （in-flight 清空）后旧读取才返回。只靠瞬时 in-flight 集合识别不了这种
// 顺序——epoch 校验必须在场（审计 P1）。
function loadInteractionRuntime() {
  const root = {};
  vm.runInNewContext(read('src', 'shared', 'bridge-shared-helpers.js') + '\n' + interactionBridgeSource, { window: root, globalThis: root });
  const factory = root.__PINVOU_TAURI_BRIDGE_FEATURES__.interaction;
  const state = {
    activeSessionId: 'chat-a',
    modeState: { mode: 'yolo', multiAgent: false },
    pendingDraftMultiAgent: false,
    chatItems: [],
    messages: [],
    // Two lanes (design merged into work): the draft-state mode = this
    // lane's global default.
    modeDefaults: { work: null, code: null },
    modeLane: 'work',
  };
  const deferred = {};
  const calls = [];
  // 与 bridge.js 共享的 per-session epoch 表（评审 P1 收敛点）。
  const modeStateEpochs = {};
  const runtime = {
    state,
    calls,
    notifyCount: 0,
    defer(name) {
      deferred[name] = deferred[name] || {};
      deferred[name].promise = new Promise((resolve, reject) => {
        deferred[name].resolve = resolve;
        deferred[name].reject = reject;
      });
      return deferred[name];
    },
  };
  runtime.api = factory({
    state,
    notify() { runtime.notifyCount += 1; },
    bt(key) { return key; },
    addSystemItem() {},
    addAuthoritySyncNotice() {},
    addChatItem() {},
    timeStr() { return ''; },
    runSyncOnSession(sid, fn) {
      // 记录跨会话定向调用：sid !== active 时 fn 必须落在 sid 的 buffer 上，
      // 不能直接改当前显示。本 mock 简化执行 fn 但保留调用证据。
      if (sid !== state.activeSessionId) calls.push('runSyncOnSession:' + sid);
      fn();
    },
    // 评审 P1：权威写回收敛点从 bridge.js 注入（生产同构实现）。interaction
    // 模块不再自持 epoch 表，测试必须提供同一份共享表才能验证竞态语义。
    modeStateEpochs,
    bumpModeStateEpoch(sid) { if (sid) modeStateEpochs[sid] = (modeStateEpochs[sid] || 0) + 1; },
    applyAuthoritativeModeState(sid, st) {
      if (sid) modeStateEpochs[sid] = (modeStateEpochs[sid] || 0) + 1;
      if (sid !== state.activeSessionId) calls.push('runSyncOnSession:' + sid);
      state.modeState = { mode: st.mode || 'auto', multiAgent: !!st.multi_agent };
    },
    getBuffer() { return null; },
    // 与 bridge.js 同构的草稿态显示解析：当前 lane 全局默认，未绑定缺省 auto。
    currentDraftModeState() {
      const lane = state.modeLane === 'code' ? 'code' : 'work';
      const d = state.modeDefaults && state.modeDefaults[lane];
      return { mode: d || 'auto', multiAgent: false };
    },
    flushAssistantMessageToHistory() {},
    resetPendingAssistant() {},
    rerenderFromMessages() {},
    ensureSession: async () => (state.activeSessionId || 'chat-a'),
    sendMessage: async () => {},
    reconcileRemoteTurn: async () => true,
    isBusyFor() { return false; },
    markRemoteTurn() {},
    turnUsageDirty: {},
    invoke(name, args) {
      calls.push(name);
      runtime.invokeArgs = runtime.invokeArgs || {};
      runtime.invokeArgs[name] = args;
      if (name === 'set_mode_default') {
        const pending = deferred[name] && deferred[name].promise
          ? deferred[name].promise
          : Promise.resolve(state.modeDefaults || { work: null, code: null });
        // Mock backend truth: a committed default write becomes what the
        // authoritative get_mode_defaults read returns (read-authority
        // discipline, zhuowp 6345648131 P1).
        return pending.then((outcome) => {
          if (outcome && typeof outcome === 'object') state.modeDefaults = outcome;
          return outcome;
        });
      }
      if (name === 'get_mode_defaults') {
        if (deferred[name] && deferred[name].promise) return deferred[name].promise;
        return Promise.resolve(state.modeDefaults || { work: null, code: null });
      }
      if (deferred[name] && deferred[name].promise) return deferred[name].promise;
      return Promise.resolve({ mode: 'yolo', multi_agent: false });
    },
  });
  return runtime;
}

test('陈旧 get_mode_state 不得覆盖已完成 toggle：set 先落盘、旧读取后返回', async () => {
  const rt = loadInteractionRuntime();
  const get = rt.defer('get_mode_state');
  const set = rt.defer('set_multi_agent_mode');
  const syncP = rt.api.syncModeState();                    // t0: get 挂起（将返回旧值 false）
  const toggleP = rt.api.setMultiAgentMode(true);          // t1: 乐观翻转 true，set 在途
  set.resolve({ mode: 'yolo', multi_agent: true });        // t2: toggle 先落盘，finally 清空 in-flight
  await toggleP;
  get.resolve({ mode: 'yolo', multi_agent: false });       // t3: 旧 get 最后返回
  await syncP;
  assert.equal(rt.state.modeState.multiAgent, true,
    'toggle 已完成的权威值 true 不得被旧读取 false 覆盖（审计 P1 顺序）');
});

test('get_mode_state 返回时 toggle 仍在途：旧读取丢弃，乐观态保持', async () => {
  const rt = loadInteractionRuntime();
  const get = rt.defer('get_mode_state');
  const set = rt.defer('set_multi_agent_mode');
  const syncP = rt.api.syncModeState();
  const toggleP = rt.api.setMultiAgentMode(true);          // 乐观翻转 true，set 在途
  get.resolve({ mode: 'yolo', multi_agent: false });       // get 先返回（toggle 尚未落盘）
  await syncP;
  assert.equal(rt.state.modeState.multiAgent, true,
    '在途 toggle 期间的旧读取不得把乐观态覆盖回去');
  set.resolve({ mode: 'yolo', multi_agent: true });
  await toggleP;
});

test('get_mode_state 失败且期间发生 toggle：默认值不得覆盖权威改写', async () => {
  const rt = loadInteractionRuntime();
  const get = rt.defer('get_mode_state');
  const set = rt.defer('set_multi_agent_mode');
  const syncP = rt.api.syncModeState();
  const toggleP = rt.api.setMultiAgentMode(true);
  set.resolve({ mode: 'yolo', multi_agent: true });
  await toggleP;
  get.reject(new Error('backend down'));                   // get 失败（旧值本不可信）
  await syncP;
  assert.equal(rt.state.modeState.multiAgent, true,
    'get 失败也不得用 yolo/false 默认值把已完成的切换砸掉');
});

test('无权威改写时 syncModeState 正常写回后端值（epoch 不变）', async () => {
  const rt = loadInteractionRuntime();
  const get = rt.defer('get_mode_state');
  const syncP = rt.api.syncModeState();
  get.resolve({ mode: 'plan', multi_agent: true });
  await syncP;
  // 逐字段断言（vm 上下文的对象原型与主上下文不同，deepEqual 不可用）
  assert.equal(rt.state.modeState.mode, 'plan');
  assert.equal(rt.state.modeState.multiAgent, true,
    '没有发生过 toggle 的普通读取必须照常生效');
});

// ── 评审 P1 敞口回归：chip 切换（exitPlanToYolo / setPlanModeNext）的权威
// ── 写回必须作废在途 syncModeState 旧读取。此前这两个入口不 bump epoch，
// ── 「切会话触发 get 在途 → 立刻点 chip → 旧 get 返回」会把刚切的模式砸回旧值。
function enterPlanRuntime() {
  const rt = loadInteractionRuntime();
  rt.state.modeState = { mode: 'plan', multiAgent: false };
  return rt;
}

test('exitPlanToYolo 权威写回作废在途旧读取：chip 切 Yolo 不被砸回 Plan（评审 P1）', async () => {
  const rt = enterPlanRuntime();
  const get = rt.defer('get_mode_state');
  const set = rt.defer('exit_plan_to_yolo');
  const syncP = rt.api.syncModeState();                  // t0: get 挂起（将返回旧值 plan）
  const exitP = rt.api.exitPlanToYolo();                 // t1: 用户点 chip 切 Yolo，set 在途
  set.resolve({ mode: 'yolo', multi_agent: false });     // t2: set 落盘并权威写回（bump epoch）
  await exitP;
  assert.equal(rt.state.modeState.mode, 'yolo', '权威值先显示');
  get.resolve({ mode: 'plan', multi_agent: false });     // t3: 旧 get 才返回
  await syncP;
  assert.equal(rt.state.modeState.mode, 'yolo',
    'chip 切换的权威值不得被在途旧读取砸回 Plan（P1 敞口）');
});

test('setPlanModeNext 权威写回作废在途旧读取：chip 切 Plan 不被砸回 Yolo（评审 P1）', async () => {
  const rt = loadInteractionRuntime();                   // 默认 modeState=yolo
  const get = rt.defer('get_mode_state');
  const set = rt.defer('set_plan_mode_next');
  const syncP = rt.api.syncModeState();                  // t0: get 挂起（旧值 yolo）
  const planP = rt.api.setPlanModeNext();                // t1: 用户点 chip 切 Plan，set 在途
  set.resolve({ mode: 'plan', multi_agent: false });     // t2: set 落盘并权威写回
  await planP;
  assert.equal(rt.state.modeState.mode, 'plan', '权威值先显示');
  get.resolve({ mode: 'yolo', multi_agent: false });     // t3: 旧 get 才返回
  await syncP;
  assert.equal(rt.state.modeState.mode, 'plan',
    'chip 切换的权威值不得被在途旧读取砸回 Yolo（P1 敞口）');
});

// ── Two-lane semantics regression: draft switches write the global default,
//    session switches write their own record, lanes stay independent ─────
test('草稿态切 Plan：写本 lane 全局默认且不物化会话、不调 per-session 命令', async () => {
  const rt = loadInteractionRuntime();
  rt.state.activeSessionId = null; // 草稿态
  const set = rt.defer('set_mode_default');
  const p = rt.api.setPlanModeNext();
  set.resolve({ work: 'plan', code: null });
  await p;
  assert.ok(rt.calls.includes('set_mode_default'), '草稿切换必须写 lane 全局默认');
  assert.equal(rt.invokeArgs.set_mode_default.lane, 'work');
  assert.equal(rt.invokeArgs.set_mode_default.mode, 'plan');
  assert.ok(!rt.calls.includes('set_plan_mode_next'), '草稿态不得调 per-session 命令');
  assert.ok(!rt.calls.includes('create_session'), '草稿态不得物化会话');
  assert.equal(rt.state.modeDefaults.work, 'plan');
  assert.equal(rt.state.modeState.mode, 'plan', '草稿显示跟随新默认');
});

test('lane switch refreshes the draft display; a draft switch writes the current lane (work/code stay independent)', async () => {
  const rt = loadInteractionRuntime();
  rt.state.activeSessionId = null;
  rt.state.modeDefaults = { work: 'plan', code: null };
  // work → code: the draft display changes from work's default plan to the
  // code lane's unset-default fallback. Production currentDraftModeState
  // falls back to 'auto' for an unbound draft (what the backend resolves for
  // a fresh unbound plain session) — the historical mock fallback 'yolo' was
  // the worst-direction shape the round-10 review removed.
  rt.api.setModeLane('code');
  assert.equal(rt.state.modeState.mode, 'auto');
  rt.api.setModeLane('work');
  assert.equal(rt.state.modeState.mode, 'plan');
  // The historical value 'design' folds into work; there is no separate
  // design lane anymore.
  rt.api.setModeLane('design');
  assert.equal(rt.state.modeLane, 'work');
  assert.equal(rt.state.modeState.mode, 'plan');
  // Switch plan under the code lane: writes code's default, work's default
  // is untouched.
  rt.api.setModeLane('code');
  const set = rt.defer('set_mode_default');
  const p = rt.api.setDraftMode('plan');
  set.resolve({ work: 'plan', code: 'plan' });
  await p;
  assert.equal(rt.invokeArgs.set_mode_default.lane, 'code');
  assert.equal(rt.state.modeDefaults.code, 'plan');
  assert.equal(rt.state.modeDefaults.work, 'plan');
  assert.equal(rt.state.modeState.mode, 'plan');
});

test('已生成会话切 mode：只走 per-session 命令，不碰任何全局 lane 默认', async () => {
  const rt = loadInteractionRuntime(); // activeSessionId = 'chat-a'
  const set = rt.defer('set_plan_mode_next');
  const p = rt.api.setPlanModeNext();
  set.resolve({ mode: 'plan', multi_agent: false });
  await p;
  assert.ok(rt.calls.includes('set_plan_mode_next'));
  assert.ok(!rt.calls.includes('set_mode_default'), '会话切换不得写全局默认');
  assert.equal(rt.state.modeDefaults.work, null);
  assert.equal(rt.state.modeState.mode, 'plan');
});

test('refreshModeDefaults：草稿态按当前 lane 默认刷新显示', async () => {
  const rt = loadInteractionRuntime();
  rt.state.activeSessionId = null;
  rt.state.modeLane = 'code';
  const get = rt.defer('get_mode_defaults');
  const p = rt.api.refreshModeDefaults();
  get.resolve({ work: 'yolo', code: 'plan' });
  await p;
  assert.equal(rt.state.modeDefaults.code, 'plan');
  assert.equal(rt.state.modeState.mode, 'plan', 'the code lane draft shows its own global default');
});

// Tool-result carrier variants (e.g. tool_search_tool_result) are not user task instructions.
{
  const projection = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '起点' }] },
      {
        role: 'assistant',
        content: [{ type: 'tool_use', id: 'ts1', name: 'tool_search', input: {} }],
      },
      {
        role: 'user',
        content: [
          { type: 'tool_search_tool_result', tool_use_id: 'ts1', content: 'results' },
          { type: 'text', text: '<image path="/tmp/shot.png">' },
        ],
      },
    ],
    agent: { agentId: 'a1', role: 'scout', done: true, failed: false, error: null },
  });
  assert.equal(
    projection.turns[0].userText,
    '起点',
    'tool-result carrier variants must not be concatenated into task instructions',
  );
}
test('transcript 适配：共享 shell 工具集合投影为 command_execution', () => {
  const { turns } = projectSubagentTranscript({
    messages: [
      { role: 'user', content: [{ type: 'text', text: '检查终端' }] },
      {
        role: 'assistant',
        content: [
          { type: 'tool_use', id: 'tu-shell', name: 'shell', input: { command: 'ls' } },
          { type: 'tool_use', id: 'tu-wait', name: 'task_shell_wait', input: { task_id: 't1' } },
          { type: 'tool_use', id: 'tu-other', name: 'read', input: { path: 'README.md' } },
        ],
      },
    ],
    agent: { agentId: 'a-shell', role: 'builder', done: true, failed: false, error: null },
  });
  const shell = turns[0].items.find(item => item.tool && item.tool.name === 'shell');
  const wait = turns[0].items.find(item => item.tool && item.tool.name === 'task_shell_wait');
  const other = turns[0].items.find(item => item.tool && item.tool.name === 'read');
  assert.equal(shell.type, 'command_execution');
  assert.equal(shell.tool.kind, 'execute');
  assert.equal(wait.type, 'command_execution');
  assert.equal(wait.tool.kind, 'execute');
  assert.equal(other.type, 'tool');
});
